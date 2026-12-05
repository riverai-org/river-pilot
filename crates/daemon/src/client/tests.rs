use serde_json::json;

use std::sync::Arc;

use parking_lot::Mutex;
use river_pilot_core::session::MULTI_CALL;

use super::*;

#[test]
fn fields_take_text_json_and_files() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), "secret\n")?;
    let fields = object(&[
        "title=a=b".into(),
        "allow:=true".into(),
        "audience:=[\"@example.com\"]".into(),
        format!("token=@{}", file.path().display()),
    ])?;
    assert_eq!(
        Value::Object(fields),
        json!({"title": "a=b", "allow": true, "audience": ["@example.com"], "token": "secret"})
    );
    assert!(object(&["no-separator".into()]).is_err());
    assert!(object(&["bad:={".into()]).is_err());
    Ok(())
}

#[test]
fn a_key_names_one_request_per_thread() {
    let key = |key: &str| Key {
        key: Some(key.into()),
    };
    assert_eq!(key("k").id("request a"), key("k").id("request a"));
    assert_ne!(key("k").id("request a"), key("k").id("request b"));
    assert_ne!(key("k").id("thread"), key("j").id("thread"));
    let fresh = Key { key: None };
    assert_ne!(fresh.id("thread"), fresh.id("thread"));
    assert!(uuid::Uuid::parse_str(&key("k").id("thread")).is_ok());
}

#[test]
fn a_title_is_the_first_line_of_the_message() {
    assert_eq!(title_of("\n  Fix the build \nthen ship"), "Fix the build");
    assert_eq!(title_of(&"é".repeat(100)).chars().count(), 80);
}

/// A shell line's words, up to a comment, redirect, or pipe.
fn words(line: &str) -> Vec<String> {
    let (mut words, mut word, mut quote, mut quoted) = (Vec::new(), String::new(), None, false);
    for c in line.chars().chain([' ']) {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => word.push(c),
            None if c == '\'' || c == '"' => (quote, quoted) = (Some(c), true),
            None if c.is_whitespace() => {
                if quoted || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                quoted = false;
            }
            None => word.push(c),
        }
    }
    words
        .into_iter()
        .take_while(|word| !matches!(word.as_str(), "#" | "<" | "|"))
        .collect()
}

#[test]
fn every_command_the_skill_shows_parses() {
    let commands: Vec<&str> = SKILL
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("river-pilot "))
        .collect();
    assert!(
        commands.len() > 20,
        "the skill shows {} commands",
        commands.len()
    );
    for command in commands {
        if let Err(error) = Cli::try_parse_from(words(command)) {
            panic!("{command}: {error}");
        }
    }
}

#[test]
fn the_memory_skill_opens_with_when_to_use_it() {
    let skill = memory_skill();
    let description = SKILL
        .lines()
        .find_map(|line| line.strip_prefix("description: "))
        .expect("the skill's frontmatter has a description");
    let mut paragraphs = skill.split("\n\n");
    assert!(
        paragraphs
            .next()
            .is_some_and(|title| title.starts_with("# "))
    );
    assert_eq!(paragraphs.next(), Some(description));
    assert!(!skill.contains("\n---\n"), "no frontmatter is left");
}

/// The calls a fixture daemon read, but its pings.
type Calls = Arc<Mutex<Vec<Value>>>;

/// A daemon on a socket. It answers `ping`, listing multi-call support
/// unless `one_call`, and every other call with `answer`, recording it;
/// `None` drops the connection unanswered, `{"refuse": why}` refuses. A one-call daemon closes after
/// each answer.
fn fixture(
    one_call: bool,
    answer: impl Fn(&Value) -> Option<Value> + Send + 'static,
) -> Result<(tempfile::TempDir, Conn, Calls)> {
    fixture_with(if one_call { Peer::OneCall } else { Peer::Multi }, answer)
}

/// Stops the tests when `call` is one a daemon would refuse before it ran
/// it: a line its `Call` does not read, or a parameter an operation does
/// not take (`check_parameters`). A fixture answers whatever it is sent, so
/// without this a call the daemon refuses passes here and fails only
/// against a daemon. The fixture serves it on a thread of its own, where a
/// panic would not fail the test, so it aborts, saying why first on the
/// standard error the test harness does not capture.
fn refused_by_a_daemon(call: &Value) {
    let refused = serde_json::from_value::<river_pilot_core::session::Call>(call.clone())
        .map_err(anyhow::Error::from)
        .and_then(|call| match &call.request {
            river_pilot_core::session::Request::Backend { method, params } => {
                river_pilot_core::session::check_parameters(method, params)
            }
            _ => Ok(()),
        });
    if let Err(error) = refused {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "a client call the daemon refuses: {error:#}\n{call}"
        );
        std::process::abort();
    }
}

/// Which connections a fixture daemon keeps.
#[derive(Clone, Copy, PartialEq)]
enum Peer {
    Multi,
    MultiWithoutFlags,
    OneCall,
    /// From before `ping`: refuses it, and answers one call per connection.
    BeforePing,
}

fn fixture_with(
    peer: Peer,
    answer: impl Fn(&Value) -> Option<Value> + Send + 'static,
) -> Result<(tempfile::TempDir, Conn, Calls)> {
    serve(peer, true, answer)
}

/// A fixture daemon for the tests of the connection itself, which send
/// placeholder calls no daemon reads (`{"request": "rows"}`): it answers
/// them without holding them to what a daemon takes.
fn transport_fixture(
    peer: Peer,
    answer: impl Fn(&Value) -> Option<Value> + Send + 'static,
) -> Result<(tempfile::TempDir, Conn, Calls)> {
    serve(peer, false, answer)
}

fn serve(
    peer: Peer,
    checked: bool,
    answer: impl Fn(&Value) -> Option<Value> + Send + 'static,
) -> Result<(tempfile::TempDir, Conn, Calls)> {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket)?;
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    // Each connection is served on a thread of its own, as a daemon
    // serves them: one that stays open does not hold up the next.
    let answer = Arc::new(Mutex::new(answer));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
            let Ok(reader) = stream.try_clone() else {
                return;
            };
            let (seen, answer) = (seen.clone(), answer.clone());
            std::thread::spawn(move || {
                for line in BufReader::new(reader).lines().map_while(Result::ok) {
                    let Ok(call) = serde_json::from_str::<Value>(&line) else {
                        break;
                    };
                    let reply = match (call["request"] == "ping", peer) {
                        (true, Peer::BeforePing) => {
                            Some(json!({"id": call["id"], "error": "malformed session call"}))
                        }
                        (true, _) => {
                            let capabilities: &[&str] = match peer {
                                Peer::Multi => &[
                                    MULTI_CALL,
                                    river_pilot_core::session::MODELS_ROUTED,
                                    river_pilot_core::link::THREAD_FLAGS,
                                ],
                                Peer::MultiWithoutFlags => {
                                    &[MULTI_CALL, river_pilot_core::session::MODELS_ROUTED]
                                }
                                Peer::OneCall | Peer::BeforePing => &[],
                            };
                            Some(json!({"id": call["id"], "ok": {"capabilities": capabilities}}))
                        }
                        (false, _) => {
                            if checked {
                                refused_by_a_daemon(&call);
                            }
                            seen.lock().push(call.clone());
                            let answered = (*answer.lock())(&call);
                            answered.map(|answer| match answer.get("refuse") {
                                Some(error) => json!({"id": call["id"], "error": error}),
                                None => json!({"id": call["id"], "ok": answer}),
                            })
                        }
                    };
                    let Some(reply) = reply else { break };
                    if writeln!(stream, "{reply}").is_err()
                        || !matches!(peer, Peer::Multi | Peer::MultiWithoutFlags)
                    {
                        break;
                    }
                }
            });
        }
    });
    let target = Target {
        name: "fixture".into(),
        ssh: None,
        socket: Some(socket),
    };
    Ok((dir, Conn::new(target), calls))
}

#[test]
fn a_daemon_that_answers_one_call_per_connection_serves_every_call() -> Result<()> {
    let (_dir, mut conn, calls) =
        transport_fixture(Peer::OneCall, |call| Some(call["request"].clone()))?;
    assert_eq!(conn.call(json!({"request": "first"}))?, "first");
    assert_eq!(conn.call(json!({"request": "second"}))?, "second");
    assert_eq!(calls.lock().len(), 2);
    Ok(())
}

#[test]
fn a_daemon_from_before_ping_still_answers_each_call_once() -> Result<()> {
    let (_dir, mut conn, calls) =
        transport_fixture(Peer::BeforePing, |call| Some(call["request"].clone()))?;
    assert_eq!(conn.call(json!({"request": "snapshot"}))?, "snapshot");
    assert_eq!(conn.call(json!({"request": "rows"}))?, "rows");
    assert_eq!(calls.lock().len(), 2);
    Ok(())
}

/// A call whose answer is lost may have run: it fails rather than run
/// twice.
#[test]
fn a_call_whose_answer_is_lost_is_never_sent_again() -> Result<()> {
    for one_call in [true, false] {
        let peer = if one_call { Peer::OneCall } else { Peer::Multi };
        let (_dir, mut conn, calls) =
            transport_fixture(peer, |call| (call["request"] != "act").then(|| json!({})))?;
        conn.call(json!({"request": "rows"}))?;
        let error = conn.call(json!({"request": "act"})).unwrap_err();
        assert!(error.is::<Unavailable>(), "{error:#}");
        let acts = calls
            .lock()
            .iter()
            .filter(|call| call["request"] == "act")
            .count();
        assert_eq!(acts, 1, "one_call {one_call}");
    }
    Ok(())
}

#[test]
fn a_deadline_ends_a_call_the_daemon_never_answers() -> Result<()> {
    let (_dir, mut conn, _) = transport_fixture(Peer::Multi, |call| {
        if call["request"] == "backend" {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
        Some(json!({}))
    })?;
    conn.call(json!({"request": "rows"}))?;
    conn.deadline = Some(std::time::Instant::now() + std::time::Duration::from_millis(200));
    let started = std::time::Instant::now();
    let error = conn.call(json!({"request": "backend"})).unwrap_err();
    assert!(error.is::<conn::TimedOut>(), "{error:#}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    Ok(())
}

/// A daemon that stops reading cannot hold a call past its deadline, however
/// large the call.
#[test]
fn a_deadline_ends_a_call_the_daemon_stops_reading() -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket)?;
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut ping = String::new();
        let Ok(reader) = stream.try_clone() else {
            return;
        };
        let _ = BufReader::new(reader).read_line(&mut ping);
        let _ = writeln!(stream, "{}", json!({"ok": {"capabilities": [MULTI_CALL]}}));
        std::thread::sleep(std::time::Duration::from_secs(30));
    });
    let mut conn = Conn::new(Target {
        name: "stalled".into(),
        ssh: None,
        socket: Some(socket),
    });
    conn.deadline = Some(std::time::Instant::now() + std::time::Duration::from_millis(500));
    let started = std::time::Instant::now();
    let prompt = "x".repeat(16 << 20);
    let error = conn
        .call(json!({"request": "act", "prompt": prompt}))
        .unwrap_err();
    assert!(error.is::<conn::TimedOut>(), "{error:#}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    Ok(())
}

/// A wait's timeout bounds finding the thread's target, too.
#[test]
fn a_deadline_ends_routing_a_daemon_never_answers() -> Result<()> {
    let stall = |_: &Value| {
        std::thread::sleep(std::time::Duration::from_secs(30));
        Some(json!({}))
    };
    let (_one, first, _) = fixture(false, stall)?;
    let (_two, second, _) = fixture(false, stall)?;
    let mut river_pilot = RiverPilot {
        conns: vec![first, second],
    };
    river_pilot.bound(1);
    let started = std::time::Instant::now();
    let error = river_pilot.thread("t").map(|_| ()).unwrap_err();
    assert!(error.is::<conn::TimedOut>(), "{error:#}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    Ok(())
}

/// A target daemon named `host` and linked to `linked`, with one thread
/// in warp `w`, which it alone knows.
fn host(
    host: &'static str,
    linked: &'static str,
    warp: bool,
) -> Result<(tempfile::TempDir, Conn, Calls)> {
    fixture(false, move |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => {
                json!({"self": {"id": host, "name": host}, "hosts": [{"id": linked, "name": linked}]})
            }
            Some("state") if !warp && !call["params"]["filter"]["warp"].is_null() => {
                json!({"refuse": "Unknown warp w"})
            }
            Some("state") => json!({"threads": [{"id": format!("{host}-thread"), "host": host}]}),
            _ => json!({}),
        })
    })
}

#[test]
fn a_warp_one_target_lacks_lists_the_others_threads() -> Result<()> {
    let (_a, a, _) = host("a", "c", true)?;
    let (_b, b, _) = host("b", "d", false)?;
    let mut river_pilot = RiverPilot { conns: vec![a, b] };
    let listed = river_pilot.sidebar(json!({"filter": {"warp": "w"}}))?;
    assert_eq!(listed["threads"][0]["id"], "a-thread");
    assert_eq!(listed["threads"].as_array().map(Vec::len), Some(1));
    let (_b, b, _) = host("b", "d", false)?;
    let mut nowhere = RiverPilot { conns: vec![b] };
    let error = nowhere
        .sidebar(json!({"filter": {"warp": "w"}}))
        .unwrap_err();
    assert!(error.is::<crate::control::Refused>(), "{error:#}");
    Ok(())
}

#[test]
fn a_thread_on_a_linked_host_starts_through_the_target_linked_to_it() -> Result<()> {
    let (_a, a, _) = host("a", "c", true)?;
    let (_b, b, calls) = host("b", "d", true)?;
    let mut river_pilot = RiverPilot { conns: vec![a, b] };
    let mut input = json!({});
    river_pilot
        .host("d", &mut input)
        .workflow("t", "create", input.clone())?;
    assert_eq!(input["host"], "d");
    assert!(
        calls
            .lock()
            .iter()
            .any(|call| call["operation"] == "create")
    );
    let mut input = json!({});
    assert_eq!(river_pilot.host("a", &mut input).target.name, "fixture");
    assert!(input["host"].is_null(), "its own host needs no forward");
    Ok(())
}

/// A daemon whose thread `t` waits on the approvals `pending`.
fn approvals(pending: &'static [&'static str]) -> Result<(tempfile::TempDir, RiverPilot, Calls)> {
    let (dir, conn, calls) = fixture(false, move |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({"self": {"id": "a"}}),
            Some("state") => json!({"needsHuman": pending.iter().map(|id| {
                json!({"id": format!("item:t:{id}"), "kind": "approval", "threadId": "t", "itemId": id})
            }).collect::<Vec<_>>()}),
            _ => json!(null),
        })
    })?;
    Ok((dir, RiverPilot { conns: vec![conn] }, calls))
}

fn approved(calls: &Calls) -> Vec<Value> {
    calls
        .lock()
        .iter()
        .filter(|call| call["action"]["action"] == "approve")
        .map(|call| call["action"]["request"].clone())
        .collect()
}

#[test]
fn approve_never_guesses_among_several_approvals() -> Result<()> {
    let (_dir, mut river_pilot, calls) = approvals(&["t:a", "t:b"])?;
    let error = approve(&mut river_pilot, "t", None, false).unwrap_err();
    assert!(error.to_string().contains("t:a, t:b"), "{error:#}");
    assert!(approved(&calls).is_empty());
    approve(&mut river_pilot, "t", Some("t:b".into()), false)?;
    assert_eq!(approved(&calls), [json!("t:b")]);
    let (_dir, mut river_pilot, calls) = approvals(&["t:a"])?;
    approve(&mut river_pilot, "t", None, true)?;
    assert_eq!(approved(&calls), [json!("t:a")]);
    Ok(())
}

/// `chief --wait`'s timeout bounds finding the Chief of Staff, too.
#[test]
fn a_deadline_ends_finding_the_chief_on_a_stalled_daemon() -> Result<()> {
    let (_dir, conn, _) = fixture(false, |_| {
        std::thread::sleep(std::time::Duration::from_secs(30));
        Some(json!({}))
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    river_pilot.bound(1);
    let started = std::time::Instant::now();
    let error = river_pilot.chief().unwrap_err();
    assert!(error.is::<conn::TimedOut>(), "{error:#}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    Ok(())
}

#[test]
fn show_reads_back_through_pages_of_tool_activity() -> Result<()> {
    let (_dir, mut conn, _) = fixture(false, |call| {
        Some(match call["before"].as_i64() {
            None => {
                json!({"items": vec![json!({"kind": "tool", "text": "ran"}); 100], "before": 5})
            }
            Some(_) => {
                json!({"items": [{"id": "u", "kind": "user", "text": "Fix it"}], "before": null})
            }
        })
    })?;
    let shown = messages_of(&mut conn, "t", 10)?;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["text"], "Fix it");
    Ok(())
}

#[test]
fn exec_refuses_a_timeout_of_zero() {
    let parsed = |timeout: &str| {
        Cli::try_parse_from(["river-pilot", "exec", "--timeout", timeout, "--", "true"])
    };
    assert!(parsed("1").is_ok());
    assert!(parsed("0").is_err());
}

#[test]
fn exec_runs_one_argument_as_a_shell_line_and_several_as_a_program_and_its_arguments() {
    assert_eq!(
        command_line(&["op read x | head -1".into()]),
        "op read x | head -1"
    );
    // The shell that runs it on the other host sees each argument whole.
    let several: Vec<String> = [
        "printf",
        "%s\\n",
        "op://Vault/My item/password",
        "it's $HOME",
    ]
    .map(String::from)
    .to_vec();
    let printed = std::process::Command::new("bash")
        .args(["-c", &command_line(&several)])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(printed.stdout).unwrap(),
        "op://Vault/My item/password\nit's $HOME\n"
    );
}

#[test]
fn exec_sends_its_input_and_exits_with_the_commands_status() -> Result<()> {
    use river_pilot_core::host_exec::Ran;
    let (_dir, mut conn, calls) = fixture(false, |_| {
        Some(
            serde_json::to_value(Ran {
                exit: Some(3),
                stdout: b"out".to_vec(),
                ..Ran::default()
            })
            .unwrap(),
        )
    })?;
    let request = json!({
        "request": "host_run",
        "host": "mac-mini",
        "command": "cat",
        "stdin": river_pilot_core::host_exec::encode(b"in"),
        "timeoutSecs": 5,
    });
    assert_eq!(exec(&mut conn, request, 5)?, 3);
    let sent = calls.lock()[0].clone();
    assert_eq!(
        (sent["request"].as_str(), sent["host"].as_str()),
        (Some("host_run"), Some("mac-mini"))
    );
    let ended = |timed_out, exit, signal| {
        status(&Ran {
            timed_out,
            exit,
            signal,
            ..Ran::default()
        })
    };
    assert_eq!(ended(false, Some(0), None), 0);
    assert_eq!(ended(true, None, None), 124);
    assert_eq!(ended(false, None, Some(9)), 137);
    Ok(())
}

/// The CLI's ssh to a remote daemon passes River Pilot's `ConnectTimeout` only to
/// a destination whose ssh configuration sets none, with the shared leading
/// options (`river_pilot_core::ssh::options`); its stand-in answers `ssh -G` with
/// the real ssh reading a configuration of the test's own.
#[test]
fn the_cli_s_ssh_leaves_connect_timeout_to_the_user_s_ssh_configuration() -> Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config");
    std::fs::write(&config, "Host slow.invalid\n  ConnectTimeout 45\n")?;
    let ssh = dir.path().join("ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!("#!/bin/sh\nexec ssh -F '{}' \"$@\"\n", config.display()),
    )?;
    for (destination, expected) in [
        ("slow.invalid", None),
        (
            "other.invalid",
            Some(format!(
                "ConnectTimeout={}",
                river_pilot_core::ssh::DEFAULT_CONNECT_TIMEOUT.as_secs()
            )),
        ),
    ] {
        let command = conn::ssh_command(ssh.as_os_str(), destination);
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&args[..3], ["-T", "-o", "BatchMode=yes"], "{args:?}");
        assert_eq!(args[args.len() - 3], "--", "{args:?}");
        assert_eq!(args[args.len() - 2], destination, "{args:?}");
        let given: Vec<&String> = args
            .iter()
            .filter(|arg| arg.to_ascii_lowercase().starts_with("connecttimeout"))
            .collect();
        assert_eq!(
            given.first().map(|arg| arg.as_str()),
            expected.as_deref(),
            "{destination}: {args:?}"
        );
        assert!(given.len() <= 1, "{args:?}");
    }
    Ok(())
}

/// The CLI's ssh sends its bridge as the one command every login shell
/// reads alike (`river_pilot_core::ssh::remote`), never as `sh` text.
#[test]
fn the_cli_s_ssh_sends_its_bridge_for_any_login_shell() {
    let command = conn::ssh_command(std::ffi::OsStr::new("/nonexistent/ssh"), "box");
    let args: Vec<&std::ffi::OsStr> = command.get_args().collect();
    assert_eq!(args[args.len() - 3], std::ffi::OsStr::new("--"));
    assert_eq!(args[args.len() - 2], std::ffi::OsStr::new("box"));
    assert_eq!(
        args.last().copied(),
        Some(std::ffi::OsStr::new(&river_pilot_core::ssh::remote(
            &conn::bridge_script()
        )))
    );
}

/// `cli setup`'s wrapper passes each of its arguments, and its stdin, whole
/// to the CLI on the River Pilot machine whatever that machine's login shell,
/// which sshd runs the command through (`<shell> -c <command>`), under each
/// one installed here. Under fish an argument with a backslash, and under
/// csh one with a newline, once broke the command.
#[test]
fn the_cli_wrapper_passes_its_arguments_whole_under_every_login_shell() -> Result<()> {
    use std::io::Write;
    let root = tempfile::tempdir()?;
    let cli = root.path().join("the cli folder/river-pilot-daemon");
    fs_err::create_dir_all(cli.parent().unwrap())?;
    river_pilot_harness::fixture::executable(
        &cli,
        "#!/bin/sh\nfor argument; do printf '[%s]\\n' \"$argument\"; done\ncat\n",
    )?;
    // ssh runs its command as sshd does, through the login shell.
    let bin = root.path().join("bin");
    fs_err::create_dir_all(&bin)?;
    river_pilot_harness::fixture::executable(
        &bin.join("ssh"),
        "#!/bin/sh\nfor last; do :; done\nexec \"$RIVER_PILOT_LOGIN_SHELL\" -c \"$last\"\n",
    )?;
    let script = setup_script(
        "box",
        &format!("{} cli", crate::ssh::quote(&cli.to_string_lossy())),
    )?;
    assert!(script.contains(" -- 'box' "), "{script}");
    let arguments = [
        "it's",
        r"back\slash",
        r"two \\ backslashes",
        r"ends in \",
        "$HOME and `id` and $(id)",
        "!! and !x",
        "100% %s",
        "two\nlines",
        "",
        "\"double\" * ~ ; #",
    ];
    let mut expected = "[cli]\n".to_owned();
    for argument in arguments {
        expected.push_str(&format!("[{argument}]\n"));
    }
    expected.push_str("the input\n");
    for (name, shell) in river_pilot_harness::fixture::login_shells()? {
        let home = root.path().join(format!("home-{name}"));
        fs_err::create_dir_all(&home)?;
        let session = |program: &std::path::Path| {
            let mut command = std::process::Command::new(program);
            command
                .env_clear()
                .env("HOME", &home)
                .env("XDG_RUNTIME_DIR", &home)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("RIVER_PILOT_LOGIN_SHELL", &shell);
            command
        };
        let installed = session("/bin/sh".as_ref()).args(["-c", &script]).output()?;
        assert!(installed.status.success(), "under {name}: {installed:?}");
        let mut child = session(&home.join(".local/bin/river-pilot"))
            .args(arguments)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .expect("piped")
            .write_all(b"the input\n")?;
        let output = child.wait_with_output()?;
        assert!(output.status.success(), "under {name}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "under {name} ({}): {}",
            shell.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

/// A `Place` with nothing chosen.
fn anywhere() -> Place {
    Place {
        host: None,
        cwd: None,
        title: None,
        model: None,
        effort: None,
        worktree: false,
        branch: None,
        flags: Vec::new(),
    }
}

/// Runs `river-pilot chat` with `typed` as its input, and returns what it printed.
fn chatted(
    river_pilot: &mut RiverPilot,
    thread: Option<&str>,
    typed: &'static str,
) -> Result<String> {
    let mut printed = Vec::new();
    let code = chat::chat(
        river_pilot,
        thread.map(str::to_owned),
        &anywhere(),
        alias::Aliases::default(),
        typed.as_bytes(),
        &mut printed,
    )?;
    assert_eq!(code, 0);
    Ok(String::from_utf8(printed)?)
}

/// The fixture's calls that `matches`.
fn made(calls: &Calls, matches: impl Fn(&Value) -> bool) -> Vec<Value> {
    calls
        .lock()
        .iter()
        .filter(|call| matches(call))
        .cloned()
        .collect()
}

#[test]
fn chat_prints_the_work_a_message_started_and_nothing_twice() -> Result<()> {
    let sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["action"]["action"] == "send" {
            sent.store(true, Relaxed);
        }
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => {
                json!({"threads": [{"id": "t", "title": "Flaky test", "status": "idle", "host": "a", "model": "some-model", "effort": "high"}]})
            }
            (_, Some("request_status")) => json!({"state": "completed", "outcome": "replied"}),
            (Some("transcript_page"), _) => {
                let mut items = vec![
                    json!({"seq": 1, "kind": "assistant", "state": "complete", "text": "Earlier reply"}),
                ];
                if sent.load(Relaxed) {
                    items.extend([
                        json!({"seq": 2, "kind": "user", "state": "complete", "text": "Fix it"}),
                        json!({"seq": 3, "kind": "assistant", "state": "complete", "text": ""}),
                        json!({"seq": 4, "kind": "tool", "state": "complete", "text": "bash cargo test\nok", "tool": {"name": "bash"}}),
                        json!({"seq": 5, "kind": "assistant", "state": "complete", "text": "Fixed"}),
                        json!({"seq": 6, "kind": "tool", "state": "running", "text": "bash sleep 60", "tool": {"name": "bash"}}),
                        json!({"seq": 7, "kind": "reasoning", "state": "complete", "text": "Behind a running call"}),
                    ]);
                }
                json!({"items": items, "before": null})
            }
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(&mut river_pilot, Some("t"), "Fix it\n\n")?;
    assert!(
        printed.contains("Flaky test  (idle, mac, some-model high)"),
        "{printed}"
    );
    assert_eq!(printed.matches("Earlier reply").count(), 1, "{printed}");
    assert!(printed.contains("  · bash cargo test\n"), "{printed}");
    assert_eq!(printed.matches("Fixed").count(), 1, "{printed}");
    assert!(!printed.contains("\n\n\n"), "{printed:?}");
    assert!(!printed.contains("sleep 60"), "{printed}");
    assert!(!printed.contains("Behind a running call"), "{printed}");
    let sends = made(&calls, |call| call["action"]["action"] == "send");
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert_eq!(sends[0]["action"]["id"], "t");
    assert_eq!(sends[0]["action"]["prompt"], "Fix it");
    assert_eq!(sends[0]["action"]["delivery"], "steer");
    Ok(())
}

#[test]
fn chat_starts_a_thread_with_its_first_message() -> Result<()> {
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match call["method"].as_str() {
            Some("request_status") => json!({"state": "completed", "outcome": "replied"}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    chatted(&mut river_pilot, None, "Fix the build\nthen ship\n")?;
    let created = made(&calls, |call| call["operation"] == "create");
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(created[0]["input"]["title"], "Fix the build");
    let thread = created[0]["threadId"].clone();
    assert!(uuid::Uuid::parse_str(thread.as_str().unwrap_or_default()).is_ok());
    let sends = made(&calls, |call| call["action"]["action"] == "send");
    let prompts: Vec<&Value> = sends.iter().map(|call| &call["action"]["prompt"]).collect();
    assert_eq!(prompts, ["Fix the build", "then ship"]);
    assert!(sends.iter().all(|call| call["action"]["id"] == thread));
    Ok(())
}

#[test]
fn chat_asks_what_holds_the_thread_and_answers_the_thread_that_asked() -> Result<()> {
    // 0 a question waits, 1 an approval waits, 2 the request settled.
    let step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["operation"] == "answer_question" {
            step.store(1, Relaxed);
        }
        if call["action"]["action"] == "approve" {
            step.store(2, Relaxed);
        }
        Some(match call["method"].as_str() {
            Some("request_status") => match step.load(Relaxed) {
                0 => json!({"state": "running", "question": {
                    "id": "batch", "threadId": "child",
                    "request": {"questions": [
                        {"id": "q1", "question": "Which branch?", "options": ["main", "release"]},
                        {"id": "q2", "question": "Why?", "options": []},
                        {"id": "q3", "question": "Anything else?", "options": ["no"]},
                    ]},
                }}),
                1 => json!({"state": "running", "approval": {
                    "id": "approval-1", "threadId": "child", "text": "Push to release",
                }}),
                _ => json!({"state": "completed", "outcome": "replied"}),
            },
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(
        &mut river_pilot,
        None,
        "Ship it\n2\nIt is tested\n\nmaybe\n1\n",
    )?;
    assert!(printed.contains("Which branch?"), "{printed}");
    assert!(printed.contains("2. release"), "{printed}");
    assert!(printed.contains("Push to release"), "{printed}");
    let answered = made(&calls, |call| call["operation"] == "answer_question");
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["threadId"], "child");
    assert_eq!(
        answered[0]["input"],
        json!({"id": "batch", "answers": {
            "q1": {"selected": ["release"], "text": "", "skipped": false},
            "q2": {"selected": [], "text": "It is tested", "skipped": false},
            "q3": {"selected": [], "text": "", "skipped": true},
        }})
    );
    // `maybe` is neither choice, so the approval is asked again.
    let approved = made(&calls, |call| call["action"]["action"] == "approve");
    assert_eq!(approved.len(), 1, "{approved:?}");
    assert_eq!(
        approved[0]["action"],
        json!({"action": "approve", "id": "child", "request": "approval-1", "allow": true})
    );
    Ok(())
}

#[test]
fn chat_stops_the_running_turn_instead_of_sending_the_stop_line() -> Result<()> {
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["action"]["action"] == "stop" {
            stopped.store(true, Relaxed);
        }
        Some(match call["method"].as_str() {
            Some("request_status") if stopped.load(Relaxed) => {
                json!({"state": "completed", "outcome": "stopped"})
            }
            Some("request_status") => json!({"state": "running"}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(&mut river_pilot, None, "Run the long job\n/stop\n")?;
    assert!(printed.contains("(stopped)"), "{printed}");
    assert_eq!(
        made(&calls, |call| call["action"]["action"] == "send").len(),
        1
    );
    assert_eq!(
        made(&calls, |call| call["action"]["action"] == "stop").len(),
        1
    );
    Ok(())
}

#[test]
fn chat_leaves_a_thread_that_asks_after_the_input_ended() -> Result<()> {
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match call["method"].as_str() {
            Some("request_status") => json!({"state": "running", "question": {
                "id": "batch", "threadId": "t",
                "request": {"questions": [{"id": "q", "question": "Which?", "options": []}]},
            }}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(&mut river_pilot, None, "Run the long job\n")?;
    assert!(printed.contains("? Which?"), "{printed}");
    assert!(made(&calls, |call| call["operation"] == "answer_question").is_empty());
    assert!(made(&calls, |call| call["action"]["action"] == "stop").is_empty());
    Ok(())
}

#[test]
fn chat_writes_a_reply_out_as_it_comes_and_shows_the_reasoning_before_it() -> Result<()> {
    let pages = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, _) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        let reply = |state: &str, text: &str| json!({"seq": 2, "id": "reply", "kind": "assistant", "state": state, "text": text});
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("request_status")) if pages.load(Relaxed) < 2 => json!({"state": "running"}),
            (_, Some("request_status")) => json!({"state": "completed", "outcome": "replied"}),
            (Some("transcript_page"), _) => {
                let reply = match pages.fetch_add(1, Relaxed) {
                    0 => reply("running", "Half"),
                    1 => reply("running", "Half done"),
                    _ => reply("complete", "Half done."),
                };
                let reasoning = json!({"seq": 1, "id": "why", "kind": "reasoning", "state": "complete", "text": "Looking\n\nat the build"});
                json!({"items": [reasoning, reply], "before": null})
            }
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(&mut river_pilot, None, "Build it\n")?;
    assert!(
        printed.contains("  ~ Looking\n  ~ at the build\n\nHalf done.\n\n"),
        "{printed:?}"
    );
    assert_eq!(printed.matches("Half").count(), 1, "{printed:?}");
    assert_eq!(printed.matches("Looking").count(), 1, "{printed:?}");
    Ok(())
}

#[test]
fn chat_writes_a_reply_again_when_the_host_rewrote_it() -> Result<()> {
    let pages = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, _) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("request_status")) if pages.load(Relaxed) < 1 => json!({"state": "running"}),
            (_, Some("request_status")) => json!({"state": "completed", "outcome": "replied"}),
            (Some("transcript_page"), _) => {
                let (state, text) = match pages.fetch_add(1, Relaxed) {
                    0 => ("running", "See [1"),
                    _ => ("complete", "See the docs."),
                };
                json!({"items": [{"seq": 1, "id": "reply", "kind": "assistant", "state": state, "text": text}], "before": null})
            }
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(&mut river_pilot, None, "Where?\n")?;
    assert!(printed.contains("\n\nSee the docs.\n\n"), "{printed:?}");
    Ok(())
}

#[test]
fn a_thread_is_named_by_its_title_or_the_start_of_its_id_when_one_has_it() -> Result<()> {
    let (_dir, conn, _) = fixture(false, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({"self": {"id": "a"}}),
            Some("state") => json!({"threads": [
                {"id": "ef81-kimi", "title": "Kimi", "host": "a"},
                {"id": "ef92-opus", "title": "Review", "host": "a"},
                {"id": "0a11-opus", "title": "Review", "host": "a"},
            ]}),
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    assert_eq!(river_pilot.named("Kimi")?, "ef81-kimi");
    assert_eq!(river_pilot.named("ef9")?, "ef92-opus");
    let several = river_pilot.named("Review").unwrap_err().to_string();
    assert!(
        several.contains("ef92-opus") && several.contains("0a11-opus"),
        "{several}"
    );
    assert!(river_pilot.named("ef").is_err());
    assert!(river_pilot.named("Missing").is_err());
    // A whole id is not looked up: a retired thread has no sidebar entry.
    let retired = uuid::Uuid::new_v4().to_string();
    assert_eq!(river_pilot.named(&retired)?, retired);
    Ok(())
}

#[test]
fn chat_shows_what_the_thread_does_while_it_waits_for_a_line() -> Result<()> {
    use std::io::Write;
    // 0 at rest, 1 another client started work that waits for approval,
    // 2 the approval was answered.
    let step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stage = step.clone();
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["action"]["action"] == "approve" {
            stage.store(2, Relaxed);
        }
        let step = stage.load(Relaxed);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            // A daemon from before `waiting`: the sidebar is read.
            (_, Some("waiting")) => json!({"refuse": "Unknown backend operation: waiting"}),
            (_, Some("state")) => {
                let mut thread = json!({"id": "t", "title": "Main", "status": "idle", "host": "a"});
                if step == 1 {
                    thread["pendingApproval"] =
                        json!({"id": "approval-1", "text": "bash\n{\"command\": \"git push"});
                }
                json!({"threads": [thread]})
            }
            (Some("transcript_page"), _) => {
                let mut items = vec![
                    json!({"seq": 1, "kind": "assistant", "state": "complete", "text": "Earlier"}),
                ];
                if step > 0 {
                    items.push(json!({"seq": 2, "kind": "assistant", "state": "complete", "text": "Started from the window"}));
                    // The sidebar has only the start of its text.
                    items.push(
                        json!({"seq": 3, "id": "approval-1", "kind": "approval", "state": "pending",
                        "text": "bash\n{\"command\": \"git push --force origin main\"}"}),
                    );
                }
                json!({"items": items, "before": null})
            }
            _ => json!(null),
        })
    })?;
    // The input stays open, as a terminal's does, until the test closes it.
    let (mut typing, printed, chat) = chatting(conn, "t")?;
    // Nothing is typed: the chat is at its prompt when the work starts. A
    // count of transcript reads would not say so: while the thread has no
    // first message, the chat reads it at each look too, to find who
    // started it.
    until("the chat is at its prompt", || {
        printed.text().contains("> ")
    });
    step.store(1, std::sync::atomic::Ordering::Relaxed);
    // A look prints the work and asks the approval, which waits for a line.
    until("the approval is asked", || {
        printed.text().contains("number> ")
    });
    typing.write_all(b"1\n")?;
    until("the approval was answered", || {
        !made(&calls, |call| call["action"]["action"] == "approve").is_empty()
    });
    drop(typing);
    chat.join().expect("the chat thread")?;
    let printed = printed.text();
    assert_eq!(
        printed.matches("Started from the window").count(),
        1,
        "{printed}"
    );
    assert!(
        printed.contains("! bash\n{\"command\": \"git push --force origin main\"}"),
        "{printed}"
    );
    assert_eq!(
        made(&calls, |call| call["action"]["action"] == "approve")[0]["action"],
        json!({"action": "approve", "id": "t", "request": "approval-1", "allow": true})
    );
    assert!(made(&calls, |call| call["action"]["action"] == "send").is_empty());
    Ok(())
}

/// A daemon whose request settles at once with `reply`, while its copy of
/// the transcript has that reply only from the `late`th page read on.
fn settled_ahead(late: usize) -> Result<(tempfile::TempDir, RiverPilot, Calls)> {
    let pages = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("request_status")) => {
                json!({"state": "completed", "outcome": "replied", "reply": "The whole reply"})
            }
            (Some("transcript_page"), _) if pages.fetch_add(1, Relaxed) >= late => {
                json!({"items": [
                {"seq": 1, "id": "reply", "kind": "assistant", "state": "complete", "text": "The whole reply"},
            ], "before": null})
            }
            _ => json!({"items": [], "before": null}),
        })
    })?;
    Ok((dir, RiverPilot { conns: vec![conn] }, calls))
}

#[test]
fn chat_waits_for_a_settled_requests_reply_to_reach_the_transcript() -> Result<()> {
    // The input ends with the message, as a pipe's does: the chat leaves
    // only once the reply is printed.
    let (_dir, mut river_pilot, _) = settled_ahead(3)?;
    let printed = chatted(&mut river_pilot, None, "Do it\n")?;
    assert_eq!(printed.matches("The whole reply").count(), 1, "{printed}");
    Ok(())
}

#[test]
fn chat_prints_a_settled_requests_reply_once_when_the_transcript_stays_behind() -> Result<()> {
    // The reply reaches the transcript only after the chat stopped
    // waiting: it is printed from the request, and not again from its item.
    let (_dir, mut river_pilot, calls) = settled_ahead(usize::MAX)?;
    let printed = chatted(&mut river_pilot, None, "Do it\n")?;
    assert_eq!(printed.matches("The whole reply").count(), 1, "{printed}");
    let (_dir, mut river_pilot, _) = settled_ahead(0)?;
    drop(calls);
    let printed = chatted(&mut river_pilot, None, "Do it\n\n\n")?;
    assert_eq!(printed.matches("The whole reply").count(), 1, "{printed}");
    Ok(())
}

#[test]
fn stop_typed_at_a_question_or_an_approval_stops_the_turn_and_answers_nothing() -> Result<()> {
    for hold in ["question", "approval"] {
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (_dir, conn, calls) = fixture(false, move |call| {
            use std::sync::atomic::Ordering::Relaxed;
            if call["action"]["action"] == "stop" {
                stopped.store(true, Relaxed);
            }
            Some(match call["method"].as_str() {
                Some("request_status") if stopped.load(Relaxed) => {
                    json!({"state": "completed", "outcome": "stopped"})
                }
                Some("request_status") if hold == "question" => {
                    json!({"state": "running", "question": {
                        "id": "batch", "threadId": "child",
                        "request": {"questions": [{"id": "q", "question": "Which?", "options": ["A", "B"]}]},
                    }})
                }
                Some("request_status") => json!({"state": "running", "approval": {
                    "id": "approval-1", "threadId": "child", "text": "Push",
                }}),
                _ => json!({"items": [], "before": null}),
            })
        })?;
        let mut river_pilot = RiverPilot { conns: vec![conn] };
        let printed = chatted(&mut river_pilot, None, "Go\n/stop\n")?;
        assert!(printed.contains("(stopped)"), "{hold}: {printed}");
        // The thread that asks does work the chat's thread handed out:
        // it is stopped first, and then the chat's own.
        let stopped = made(&calls, |call| call["action"]["action"] == "stop");
        assert_eq!(stopped.len(), 2, "{hold}: {stopped:?}");
        assert_eq!(stopped[0]["action"]["id"], "child");
        assert!(made(&calls, |call| call["operation"] == "answer_question").is_empty());
        assert!(made(&calls, |call| call["action"]["action"] == "approve").is_empty());
    }
    Ok(())
}

#[test]
fn an_answer_the_question_cannot_take_is_asked_again_and_does_not_end_the_chat() -> Result<()> {
    let answers = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        let sent = answers.load(Relaxed);
        Some(
            match (call["method"].as_str(), call["operation"].as_str()) {
                // The daemon refuses the first answer it is sent.
                (_, Some("answer_question")) if answers.fetch_add(1, Relaxed) == 0 => {
                    json!({"refuse": "That answer does not fit the question"})
                }
                (Some("request_status"), _) if sent < 2 => json!({"state": "running", "question": {
                    "id": "batch", "threadId": "t",
                    "request": {"questions": [
                        {"id": "q", "question": "Which?", "options": ["A", "B"], "multiple": false},
                    ]},
                }}),
                (Some("request_status"), _) => json!({"state": "completed", "outcome": "replied"}),
                _ => json!({"items": [], "before": null}),
            },
        )
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    // Two options for a question that takes one are not sent; an option
    // named twice is chosen once.
    let printed = chatted(&mut river_pilot, None, "Go\n1, 2\n2, 2\n1\nAfter\n")?;
    assert!(
        printed.contains("This question takes one option."),
        "{printed}"
    );
    assert!(
        printed.contains("That answer does not fit the question"),
        "{printed}"
    );
    let selected: Vec<Value> = made(&calls, |call| call["operation"] == "answer_question")
        .iter()
        .map(|call| call["input"]["answers"]["q"]["selected"].clone())
        .collect();
    assert_eq!(selected, [json!(["B"]), json!(["A"])]);
    let sent = made(&calls, |call| call["action"]["action"] == "send");
    assert_eq!(
        sent.len(),
        2,
        "the chat went on after the refusal: {printed}"
    );
    Ok(())
}

/// What a chat on another thread has printed so far.
#[derive(Clone, Default)]
struct Printed(Arc<Mutex<Vec<u8>>>);

impl Printed {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock()).into_owned()
    }
}

impl std::io::Write for Printed {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs `river-pilot chat` on `thread` with an input that stays open, as a
/// terminal's does: what is written to the returned stream is typed, and
/// dropping it ends the input. What the chat prints can be read as it
/// comes, so a test types once the chat asks.
fn chatting(
    conn: Conn,
    thread: &'static str,
) -> Result<(
    std::os::unix::net::UnixStream,
    Printed,
    std::thread::JoinHandle<Result<u8>>,
)> {
    let (typing, typed) = std::os::unix::net::UnixStream::pair()?;
    let printed = Printed::default();
    let mut out = printed.clone();
    let chat = std::thread::spawn(move || {
        let mut river_pilot = RiverPilot { conns: vec![conn] };
        chat::chat(
            &mut river_pilot,
            Some(thread.into()),
            &anywhere(),
            alias::Aliases::default(),
            std::io::BufReader::new(typed),
            &mut out,
        )
    });
    Ok((typing, printed, chat))
}

/// Waits until `done`, at most twenty seconds.
fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn chat_asks_what_waits_in_work_its_thread_handed_out_while_it_waits_for_a_line() -> Result<()> {
    use std::io::Write;
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("waiting")) => json!({"refuse": "Unknown backend operation: waiting"}),
            // The thread talked with waits for nothing; a thread that
            // works for it asks.
            (_, Some("state")) => json!({"threads": [
                {"id": "t", "title": "Main", "status": "delegating", "host": "a"},
                {"id": "child", "title": "Worker", "status": "waiting", "host": "a", "parent": "t",
                 "pendingQuestion": {"id": "batch", "questions": [
                    {"id": "q", "question": "Which branch?", "options": ["main", "release"]},
                 ]}},
                {"id": "other", "title": "Other", "status": "waiting", "host": "a",
                 "pendingQuestion": {"id": "elsewhere", "questions": [{"id": "x", "question": "Not ours?"}]}},
            ]}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "t")?;
    until("the chat asks the question", || {
        printed.text().contains("? Which branch?")
    });
    typing.write_all(b"2\n")?;
    until("the question was answered", || {
        !made(&calls, |call| call["operation"] == "answer_question").is_empty()
    });
    drop(typing);
    chat.join().expect("the chat thread")?;
    let printed = printed.text();
    assert!(printed.contains("? Which branch?"), "{printed}");
    assert!(!printed.contains("Not ours?"), "{printed}");
    // The daemon is from before `waiting`: the chat says, once, what it
    // cannot see at the prompt with it.
    assert_eq!(
        printed
            .matches("This River Pilot is older than this chat")
            .count(),
        1,
        "{printed}"
    );
    let answered = made(&calls, |call| call["operation"] == "answer_question");
    assert_eq!(answered[0]["threadId"], "child");
    assert_eq!(
        answered[0]["input"],
        json!({"id": "batch", "answers": {"q": {"selected": ["release"], "text": "", "skipped": false}}})
    );
    Ok(())
}

#[test]
fn an_approval_whose_whole_text_cannot_be_read_can_only_be_denied() -> Result<()> {
    use std::io::Write;
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("waiting")) => json!({"refuse": "Unknown backend operation: waiting"}),
            (_, Some("state")) => json!({"threads": [
                {"id": "t", "title": "Main", "status": "waiting", "host": "a",
                 "pendingApproval": {"id": "approval-1", "text": "bash\n{\"command\": \"rm -rf"}},
            ]}),
            // The transcript does not have the approval's item.
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "t")?;
    until("the chat asks the approval", || {
        printed.text().contains("2. Deny")
    });
    typing.write_all(b"1\n2\n")?;
    until("the approval was answered", || {
        !made(&calls, |call| call["action"]["action"] == "approve").is_empty()
    });
    drop(typing);
    chat.join().expect("the chat thread")?;
    let printed = printed.text();
    assert!(printed.contains("could not be read here"), "{printed}");
    assert!(!printed.contains("1. Allow"), "{printed}");
    let approved = made(&calls, |call| call["action"]["action"] == "approve");
    assert_eq!(approved.len(), 1, "{approved:?}");
    assert_eq!(approved[0]["action"]["allow"], false);
    Ok(())
}

#[test]
fn a_question_stopped_at_is_asked_again_once_the_work_goes_on() -> Result<()> {
    // The question stays open across the stop; the next message resumes
    // the work, which still waits for it.
    let stops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first = Arc::new(Mutex::new(Value::Null));
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["action"]["action"] == "stop" {
            stops.fetch_add(1, Relaxed);
        }
        // The chat names each request; the first it sends is the one the
        // stop ends.
        if call["action"]["action"] == "send" && first.lock().is_null() {
            *first.lock() = call["action"]["request"].clone();
        }
        let first = first.lock().clone();
        let request = call["params"]["requestId"].clone();
        Some(
            match (call["method"].as_str(), call["operation"].as_str()) {
                (_, Some("answer_question")) => {
                    stops.store(usize::MAX, Relaxed);
                    json!(null)
                }
                (Some("request_status"), _) if stops.load(Relaxed) == usize::MAX => {
                    json!({"state": "completed", "outcome": "replied"})
                }
                // Stopped: the first request is over, the second still runs.
                (Some("request_status"), _) if stops.load(Relaxed) > 0 && request == first => {
                    json!({"state": "completed", "outcome": "stopped"})
                }
                (Some("request_status"), _) => json!({"state": "running", "question": {
                    "id": "batch", "threadId": "t",
                    "request": {"questions": [{"id": "q", "question": "Which?", "options": ["A", "B"]}]},
                }}),
                _ => json!({"items": [], "before": null}),
            },
        )
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(&mut river_pilot, None, "Go\n/stop\nGo on\n2\n")?;
    assert_eq!(printed.matches("? Which?").count(), 2, "{printed}");
    let answered = made(&calls, |call| call["operation"] == "answer_question");
    assert_eq!(answered.len(), 1, "{printed}");
    assert_eq!(
        answered[0]["input"]["answers"]["q"]["selected"],
        json!(["B"])
    );
    Ok(())
}

#[test]
fn a_reply_printed_from_its_request_is_not_printed_again_as_its_item_arrives() -> Result<()> {
    // The transcript has nothing of the reply until `/stop` is typed after
    // it was printed; then a part of it, then the whole.
    let later = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, _) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["action"]["action"] == "stop" {
            later.store(1, Relaxed);
        }
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("request_status")) => {
                json!({"state": "completed", "outcome": "replied", "reply": "The whole reply"})
            }
            (Some("transcript_page"), _) => match later.load(Relaxed) {
                0 => json!({"items": [], "before": null}),
                read => {
                    later.store(read + 1, Relaxed);
                    let (state, text) = if read == 1 {
                        ("running", "The whole")
                    } else {
                        ("complete", "The whole reply")
                    };
                    json!({"items": [{"seq": 1, "id": "reply", "kind": "assistant", "state": state, "text": text}], "before": null})
                }
            },
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(&mut river_pilot, None, "Do it\n/stop\n\n\n\n")?;
    assert_eq!(printed.matches("The whole").count(), 1, "{printed}");
    Ok(())
}

#[test]
fn chat_asks_what_waits_in_a_thread_its_thread_sent_a_request_to() -> Result<()> {
    use std::io::Write;
    // The thread that waits is no child of the thread talked with: the
    // daemon follows the open request to it, and names it.
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "t", "title": "Main", "status": "waiting", "host": "a"},
                {"id": "peer", "title": "Reviewer", "status": "waiting", "host": "a"},
            ]}),
            (_, Some("waiting")) => json!({"question": null, "approval": {
                "id": "approval-1", "threadId": "peer", "kind": "approval", "state": "pending",
                "text": "bash\n{\"command\": \"git push --force origin main\"}",
            }}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "t")?;
    until("the chat asks the approval", || {
        printed.text().contains("2. Deny")
    });
    typing.write_all(b"1\n")?;
    until("the approval was answered", || {
        !made(&calls, |call| call["action"]["action"] == "approve").is_empty()
    });
    drop(typing);
    chat.join().expect("the chat thread")?;
    let printed = printed.text();
    assert!(
        printed.contains("git push --force origin main") && printed.contains("1. Allow"),
        "{printed}"
    );
    assert_eq!(
        made(&calls, |call| call["action"]["action"] == "approve")[0]["action"],
        json!({"action": "approve", "id": "peer", "request": "approval-1", "allow": true})
    );
    assert_eq!(
        made(&calls, |call| call["method"] == "waiting")[0]["params"]["threadId"],
        "t"
    );
    assert!(made(&calls, |call| call["action"]["action"] == "send").is_empty());
    Ok(())
}

#[test]
fn chat_lists_the_threads_and_changes_to_the_one_named() -> Result<()> {
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "t-first", "title": "First", "status": "idle", "host": "a", "model": "some-model"},
                {"id": "u-other", "title": "Other", "status": "running", "host": "a", "model": "other-model"},
            ]}),
            (_, Some("request_status")) => json!({"state": "completed", "outcome": "replied"}),
            (Some("transcript_page"), _) if call["threadId"] == "u-other" => json!({"items": [
                {"seq": 9, "kind": "assistant", "state": "complete", "text": "Said in the other"},
            ], "before": null}),
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(
        &mut river_pilot,
        Some("First"),
        "/threads\n/thread Missing\nTo the first\n/thread u-\nTo the other\n",
    )?;
    assert!(printed.contains("* t-first  idle"), "{printed}");
    assert!(
        printed.contains("  u-other  running      other-model"),
        "{printed}"
    );
    assert!(
        printed.contains("No live thread has the title \"Missing\""),
        "{printed}"
    );
    assert!(
        printed.contains("Other  (running, mac, other-model)"),
        "{printed}"
    );
    assert_eq!(printed.matches("Said in the other").count(), 1, "{printed}");
    let sends: Vec<(Value, Value)> = made(&calls, |call| call["action"]["action"] == "send")
        .iter()
        .map(|call| {
            (
                call["action"]["id"].clone(),
                call["action"]["prompt"].clone(),
            )
        })
        .collect();
    assert_eq!(
        sends,
        [
            (json!("t-first"), json!("To the first")),
            (json!("u-other"), json!("To the other")),
        ]
    );
    Ok(())
}

#[test]
fn chat_starts_no_thread_for_a_command_typed_before_the_first_message() -> Result<()> {
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({"self": {"id": "a"}}),
            Some("state") => json!({"threads": []}),
            Some("request_status") => json!({"state": "completed", "outcome": "replied"}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    chatted(&mut river_pilot, None, "/threads\n/stop\n\nHello\n")?;
    let created = made(&calls, |call| call["operation"] == "create");
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(created[0]["input"]["title"], "Hello");
    assert!(made(&calls, |call| call["action"]["action"] == "stop").is_empty());
    Ok(())
}

/// How many messages a fixture daemon was sent.
fn sent(sends: &Arc<std::sync::atomic::AtomicUsize>, call: &Value) -> usize {
    use std::sync::atomic::Ordering::Relaxed;
    if call["action"]["action"] == "send" {
        sends.fetch_add(1, Relaxed);
    }
    sends.load(Relaxed)
}

#[test]
fn chat_says_when_a_thread_starts_and_when_one_it_reports_on_changes_state() -> Result<()> {
    let sends = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, _) = fixture(false, move |call| {
        let sends = sent(&sends, call);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => {
                let status = if sends < 2 { "running" } else { "idle" };
                let mut threads = vec![
                    json!({"id": "t-main", "title": "Main", "status": "idle", "host": "a"}),
                    // There before the chat, and nothing of the chat's.
                    json!({"id": "bbbbbbbb-old", "title": "Old", "status": status, "host": "a"}),
                ];
                if sends > 0 {
                    threads.push(json!({"id": "aaaaaaaa-new", "title": "Agent", "status": status, "host": "a", "parent": "t-main", "model": "some-model"}));
                    threads.push(json!({"id": "dddddddd-under", "title": "Helper", "status": "idle", "host": "a", "parent": "aaaaaaaa-new"}));
                }
                json!({"threads": threads})
            }
            (_, Some("request_status")) => json!({"state": "completed", "outcome": "replied"}),
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(
        &mut river_pilot,
        Some("Main"),
        "Go\n\n\nMore\n\n\n/threads\n",
    )?;
    assert_eq!(
        printed
            .matches("  + thread aaaaaaaa started (some-model): Agent\n")
            .count(),
        1,
        "{printed}"
    );
    assert_eq!(
        printed
            .matches("  + thread aaaaaaaa finished its turn: Agent\n")
            .count(),
        1,
        "{printed}"
    );
    assert!(!printed.contains("thread bbbbbbbb"), "{printed}");
    let listed: Vec<&str> = printed
        .lines()
        .filter(|line| line.contains("-main") || line.contains("-new") || line.contains("-under"))
        .filter(|line| !line.contains(" + thread "))
        .collect();
    assert!(
        matches!(listed.as_slice(), [main, agent, helper]
            if main.contains("* t-main") && main.ends_with(" Main")
                && agent.ends_with(" └ Agent")
                && helper.ends_with("   └ Helper")),
        "{listed:#?}"
    );
    Ok(())
}

#[test]
fn chat_prints_the_finished_work_of_a_thread_it_watches_until_told_to_stop() -> Result<()> {
    let sends = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, _) = fixture(false, move |call| {
        let sends = sent(&sends, call);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "t-main", "title": "Main", "status": "idle", "host": "a"},
                {"id": "cccccccc-w", "title": "Worker", "status": "running", "host": "a"},
            ]}),
            (_, Some("request_status")) => json!({"state": "completed", "outcome": "replied"}),
            (Some("transcript_page"), _) if call["threadId"] == "cccccccc-w" => {
                let mut items = vec![
                    json!({"seq": 1, "kind": "assistant", "state": "complete", "text": "Old work"}),
                ];
                if sends > 0 {
                    items.extend([
                        json!({"seq": 2, "kind": "tool", "state": "complete", "text": "bash make\nok"}),
                        json!({"seq": 3, "kind": "assistant", "state": "complete", "text": "Built\n\nall of it"}),
                    ]);
                }
                if sends > 1 {
                    items.push(json!({"seq": 4, "kind": "assistant", "state": "complete", "text": "Later work"}));
                } else {
                    items.push(
                        json!({"seq": 4, "kind": "assistant", "state": "running", "text": "Half"}),
                    );
                }
                json!({"items": items, "before": null})
            }
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(
        &mut river_pilot,
        Some("Main"),
        "/watch Missing\n/watch Main\n/watch Worker\nGo\n\n\n/unwatch cccc\nAgain\n\n",
    )?;
    assert!(
        printed.contains("No live thread has the title \"Missing\""),
        "{printed}"
    );
    assert!(
        printed.contains("This chat already talks with it"),
        "{printed}"
    );
    assert!(printed.contains("Watching thread cccccccc"), "{printed}");
    assert_eq!(
        printed
            .matches("  [cccccccc] · bash make\n  [cccccccc] Built\n  [cccccccc] all of it\n")
            .count(),
        1,
        "{printed}"
    );
    for unseen in ["Old work", "Half", "Later work"] {
        assert!(!printed.contains(unseen), "{unseen}: {printed}");
    }
    Ok(())
}

#[test]
fn the_sidebar_puts_each_thread_under_the_thread_it_works_for() {
    let threads = [
        json!({"id": "11111111-a", "title": "Main", "status": "delegating"}),
        json!({"id": "22222222-b", "title": "Other", "status": "idle", "pendingApproval": {"id": "p"}}),
        json!({"id": "33333333-c", "title": "Agent", "status": "running", "parent": "11111111-a"}),
        json!({"id": "44444444-d", "title": "Helper", "status": "waiting", "parent": "33333333-c", "pendingQuestion": {"id": "q"}}),
        // Its parent retired, so it is listed on its own.
        json!({"id": "55555555-e", "title": "Orphan", "status": "idle", "parent": "gone"}),
        json!({"id": "66666666-f", "title": "Broken", "status": "failed"}),
    ];
    assert_eq!(
        chat::frame(&threads),
        "6 threads, 3 working, 2 need you\n\n\
         delegating   11111111  Main\n\
         running      33333333  └ Agent\n\
         waiting      44444444    └ Helper  [asks you]\n\
         idle         22222222  Other  [waits for approval]\n\
         idle         55555555  Orphan\n\
         failed       66666666  Broken  [failed]\n"
    );
}

#[test]
fn a_thread_another_started_is_listed_under_it() -> Result<()> {
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["threadId"].as_str(), call["before"].as_i64()) {
            // Its first message is a page back, and names who sent it.
            (Some("agent"), None) => json!({"items": [
                {"seq": 9, "kind": "assistant", "text": "Done"},
            ], "before": 9}),
            (Some("agent"), Some(_)) => json!({"items": [
                {"seq": 1, "kind": "system", "text": "Welcome"},
                {"seq": 2, "kind": "user", "text": "Check the GPUs", "from": "main"},
            ], "before": null}),
            _ => json!({"items": [{"seq": 3, "kind": "user", "text": "Hello"}], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let mut origins = chat::Origins::new();
    let listed = || {
        vec![
            json!({"id": "main", "title": "Main", "status": "idle"}),
            json!({"id": "other", "title": "Other", "status": "idle"}),
            json!({"id": "agent", "title": "Agent", "status": "running"}),
        ]
    };
    let mut threads = listed();
    chat::adopt(&mut river_pilot, &mut threads, &mut origins, usize::MAX);
    assert!(
        chat::frame(&threads).ends_with(
            "idle         main  Main\n\
             running      agent  └ Agent\n\
             idle         other  Other\n"
        ),
        "{}",
        chat::frame(&threads)
    );
    // Its thread works, so the one that started it is alive too.
    assert_eq!(chat::alive(&threads), ["agent", "main"]);
    // What a thread came from is asked once.
    let asked = calls.lock().len();
    let mut again = listed();
    chat::adopt(&mut river_pilot, &mut again, &mut origins, usize::MAX);
    assert_eq!(again, threads);
    assert_eq!(calls.lock().len(), asked);
    Ok(())
}

/// A daemon with threads `a`, which works on what it is sent until
/// `finish` is set and then replies `A is done`, and `b`, at rest.
fn long_turn(
    finish: Arc<std::sync::atomic::AtomicBool>,
) -> Result<(tempfile::TempDir, Conn, Calls)> {
    let sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
    fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["action"]["action"] == "send" {
            sent.store(true, Relaxed);
        }
        let done = finish.load(Relaxed);
        let works = sent.load(Relaxed) && !done;
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "Long work", "host": "h", "status": if works { "running" } else { "idle" }},
                {"id": "b", "title": "Other", "host": "h", "status": "idle"},
            ]}),
            (_, Some("request_status")) if done => {
                json!({"state": "completed", "outcome": "replied", "reply": "A is done"})
            }
            (_, Some("request_status")) => json!({"state": "running"}),
            (Some("transcript_page"), _) if done && call["threadId"] == "a" => json!({"items": [
                {"seq": 5, "id": "reply", "kind": "assistant", "state": "complete", "text": "A is done"},
            ], "before": null}),
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })
}

#[test]
fn chat_follows_an_unfinished_turn_again_when_it_changes_back_to_its_thread() -> Result<()> {
    use std::io::Write;
    let finish = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_dir, conn, calls) = long_turn(finish.clone())?;
    let (mut typing, printed, chat) = chatting(conn, "a")?;
    let asked = |what: &str| {
        made(&calls, |call| {
            call["method"] == what || call["request"] == what
        })
        .len()
    };
    typing.write_all(b"Go\n")?;
    until("the turn is followed", || asked("request_status") > 0);
    let request =
        made(&calls, |call| call["action"]["action"] == "send")[0]["action"]["request"].clone();
    typing.write_all(b"/thread Other\n")?;
    // The chat says where it is as it opens the thread. A read of that
    // thread's transcript would not say it: while the thread has no first
    // message, the chat reads it at each look too, to find who started it.
    until("the chat is on the other thread", || {
        printed.text().contains("Other  (")
    });
    let before = asked("request_status");
    typing.write_all(b"/thread Long work\n")?;
    until("the turn is followed again", || {
        asked("request_status") > before
    });
    // The input ends while the turn still runs: the chat leaves only once
    // the reply is printed.
    drop(typing);
    finish.store(true, std::sync::atomic::Ordering::Relaxed);
    chat.join().expect("the chat thread")?;
    let printed = printed.text();
    assert_eq!(printed.matches("A is done").count(), 1, "{printed}");
    let followed = made(&calls, |call| call["method"] == "request_status");
    assert!(
        followed
            .iter()
            .all(|call| call["params"]["requestId"] == request),
        "one request is followed throughout"
    );
    assert_eq!(
        made(&calls, |call| call["action"]["action"] == "send").len(),
        1
    );
    Ok(())
}

/// Prints a reply while its request still works, then types each of
/// `away`: a `/thread` line, with the line the chat prints as it opens that
/// thread and how many times it has then printed it. Once the chat follows
/// the request again, the request settles. The reply is `A is done`;
/// `names_item` says whether the daemon names its item as the request
/// settles, and `later` replies come after it once the chat has left.
/// Returns what the chat printed.
fn reply_printed_then_away(
    away: &[(&str, &str, usize)],
    names_item: bool,
    later: usize,
) -> Result<String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    let flag = || Arc::new(AtomicBool::new(false));
    let (sent, written, gone, settled) = (flag(), flag(), flag(), flag());
    let (_dir, conn, calls) = {
        let (sent, written, gone, settled) =
            (sent.clone(), written.clone(), gone.clone(), settled.clone());
        fixture(false, move |call| {
            if call["action"]["action"] == "send" {
                sent.store(true, Relaxed);
            }
            let done = settled.load(Relaxed);
            let works = sent.load(Relaxed) && !done;
            Some(match (call["request"].as_str(), call["method"].as_str()) {
                (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
                (_, Some("state")) => json!({"threads": [
                    {"id": "a", "title": "Long work", "host": "h", "status": if works { "running" } else { "idle" }},
                    {"id": "b", "title": "Other", "host": "h", "status": "idle"},
                ]}),
                (_, Some("request_status")) if done => {
                    let mut status =
                        json!({"state": "completed", "outcome": "replied", "reply": "A is done"});
                    if names_item {
                        status["replyId"] = json!("reply");
                    }
                    status
                }
                (_, Some("request_status")) => json!({"state": "running"}),
                (Some("transcript_page"), _)
                    if written.load(Relaxed) && call["threadId"] == "a" =>
                {
                    let mut items = vec![
                        json!({"seq": 5, "id": "reply", "kind": "assistant", "state": "complete", "text": "A is done"}),
                    ];
                    if gone.load(Relaxed) {
                        items.extend((1..=later).map(|n| {
                            json!({"seq": 5 + n, "id": format!("later-{n}"), "kind": "assistant", "state": "complete", "text": format!("Later {n}")})
                        }));
                    }
                    json!({"items": items, "before": null})
                }
                (Some("transcript_page"), _) => json!({"items": [], "before": null}),
                _ => json!(null),
            })
        })?
    };
    let (mut typing, printed, chat) = chatting(conn, "a")?;
    let followed = || made(&calls, |call| call["method"] == "request_status").len();
    typing.write_all(b"Go\n")?;
    until("the turn is followed", || followed() > 0);
    // The reply prints as it is written, while its request still works.
    written.store(true, Relaxed);
    until("the reply prints", || printed.text().contains("A is done"));
    for (line, opened, times) in away {
        typing.write_all(line.as_bytes())?;
        until(opened, || printed.text().matches(opened).count() >= *times);
        gone.store(true, Relaxed);
    }
    // The chat follows the request again once it is back.
    let before = followed();
    until("the turn is followed again", || followed() > before);
    settled.store(true, Relaxed);
    drop(typing);
    chat.join().expect("the chat thread")?;
    Ok(printed.text())
}

#[test]
fn a_reply_printed_before_the_chat_left_its_thread_is_not_printed_again_as_its_request_settles()
-> Result<()> {
    // A daemon that names no item for a request's reply: the chat knows
    // the reply by its words.
    let away = [
        ("/thread Other\n", "Other  (", 1),
        ("/thread Long work\n", "Long work  (", 2),
    ];
    let printed = reply_printed_then_away(&away, false, 0)?;
    // As it came, and among the messages shown as the chat opened the
    // thread again; not once more as its request settles.
    assert_eq!(printed.matches("A is done").count(), 2, "{printed}");
    Ok(())
}

#[test]
fn a_reply_printed_before_thread_names_the_open_thread_is_not_printed_again_as_its_request_settles()
-> Result<()> {
    let away = [("/thread Long work\n", "Long work  (", 2)];
    let printed = reply_printed_then_away(&away, false, 0)?;
    assert_eq!(printed.matches("A is done").count(), 2, "{printed}");
    Ok(())
}

#[test]
fn a_reply_printed_before_the_chat_left_is_not_printed_again_once_it_is_no_longer_shown()
-> Result<()> {
    // A daemon that names the reply's item; ten replies came after it while
    // the chat was away, so the messages shown as it is back leave it out.
    let away = [
        ("/thread Other\n", "Other  (", 1),
        ("/thread Long work\n", "Long work  (", 2),
    ];
    let printed = reply_printed_then_away(&away, true, 10)?;
    assert!(printed.contains("Later 10"), "{printed}");
    assert_eq!(printed.matches("A is done").count(), 1, "{printed}");
    Ok(())
}

#[test]
fn chat_reports_on_a_thread_it_left_while_that_thread_works() -> Result<()> {
    use std::io::Write;
    let finish = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_dir, conn, calls) = long_turn(finish.clone())?;
    let (mut typing, printed, chat) = chatting(conn, "a")?;
    let looks = || made(&calls, |call| call["method"] == "state").len();
    // Both threads were talked with while at rest, so the chat already
    // holds a state for each; then the first starts to work and is left.
    typing.write_all(b"/thread Other\n/thread Long work\nGo\n")?;
    until("the turn is followed", || {
        !made(&calls, |call| call["method"] == "request_status").is_empty()
    });
    typing.write_all(b"/thread Other\n")?;
    until("the chat is on the other thread again", || {
        printed.text().matches("Other  (").count() > 1
    });
    // At the prompt, with nothing typed, it keeps looking at the thread
    // it left, and says when that one is done.
    let before = looks();
    until("the chat looks while it waits", || looks() > before + 1);
    finish.store(true, std::sync::atomic::Ordering::Relaxed);
    until("the chat says the thread it left is done", || {
        printed.text().contains("finished its turn")
    });
    drop(typing);
    chat.join().expect("the chat thread")?;
    let printed = printed.text();
    assert_eq!(
        printed
            .matches("  + thread a finished its turn: Long work\n")
            .count(),
        1,
        "{printed}"
    );
    Ok(())
}

#[test]
fn chat_takes_up_a_thread_whose_start_is_found_after_the_chat_began() -> Result<()> {
    let sends = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, _) = fixture(false, move |call| {
        let sends = sent(&sends, call);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "t-main", "title": "Main", "status": "idle", "host": "a"},
                {"id": "wwwwwwww-1", "title": "Worker", "host": "a",
                 "status": if sends < 2 { "running" } else { "idle" }},
            ]}),
            (_, Some("request_status")) => json!({"state": "completed", "outcome": "replied"}),
            // The worker is listed before it has its first message, which
            // says the main thread started it.
            (Some("transcript_page"), _) if call["threadId"] == "wwwwwwww-1" && sends > 0 => {
                json!({"items": [{"seq": 2, "kind": "user", "text": "Help", "from": "t-main"}], "before": null})
            }
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(&mut river_pilot, Some("Main"), "Go\n\nMore\n\n/threads\n")?;
    // It was there when the chat began, so it did not start since.
    assert!(!printed.contains("started"), "{printed}");
    assert_eq!(
        printed
            .matches("  + thread wwwwwwww finished its turn: Worker\n")
            .count(),
        1,
        "{printed}"
    );
    assert!(printed.contains("└ Worker"), "{printed}");
    Ok(())
}

#[test]
fn threads_with_no_first_message_do_not_keep_the_others_from_being_asked() -> Result<()> {
    // Four threads stay without a first message; the fifth has one.
    let (_dir, conn, _) = fixture(false, |call| {
        Some(match call["threadId"].as_str() {
            Some("agent") => {
                json!({"items": [{"seq": 2, "kind": "user", "text": "Help", "from": "main"}], "before": null})
            }
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let mut origins = chat::Origins::new();
    let listed = || -> Vec<Value> {
        ["e1", "e2", "e3", "e4", "main", "agent"]
            .iter()
            .map(|id| json!({"id": id, "title": id, "status": "idle"}))
            .collect()
    };
    // Four are asked a call, as a look does: the agent's turn comes.
    let mut threads = listed();
    for _ in 0..3 {
        threads = listed();
        chat::adopt(&mut river_pilot, &mut threads, &mut origins, 4);
    }
    let agent = threads.iter().find(|thread| thread["id"] == "agent");
    assert_eq!(agent.map(|agent| &agent["parent"]), Some(&json!("main")));
    Ok(())
}

#[test]
fn a_reply_printed_early_for_one_thread_does_not_hide_the_same_words_in_another() -> Result<()> {
    use std::io::Write;
    // The first thread's request settles with `Done` before its
    // transcript has it; the other thread then says `Done` too.
    let other = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let said = other.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "idle"},
                {"id": "b", "title": "Second", "host": "h", "status": "idle"},
            ]}),
            (_, Some("request_status")) => {
                json!({"state": "completed", "outcome": "replied", "reply": "Done"})
            }
            (Some("transcript_page"), _) if call["threadId"] == "b" && said.load(Relaxed) => {
                json!({"items": [
                {"seq": 7, "id": "other", "kind": "assistant", "state": "complete", "text": "Done"},
            ], "before": null})
            }
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "a")?;
    typing.write_all(b"Go\n")?;
    until("the reply is printed from its request", || {
        printed.text().contains("Done")
    });
    typing.write_all(b"/thread Second\n")?;
    // Its heading is printed once it is opened: what it says from here on
    // comes at the prompt, not with the opening.
    until("the chat is on the other thread", || {
        printed.text().contains("Second  (")
    });
    other.store(true, std::sync::atomic::Ordering::Relaxed);
    until("the other thread's reply is printed", || {
        printed.text().matches("Done").count() == 2
    });
    drop(typing);
    chat.join().expect("the chat thread")?;
    Ok(())
}

#[test]
fn a_reply_shown_when_its_thread_is_opened_again_is_no_longer_owed() -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    // 0 the first thread's request settles with `Done` before its
    // transcript has it; 1 the transcript has it; 2 another client made
    // the thread say `Done` once more.
    let step = Arc::new(AtomicUsize::new(0));
    let stage = step.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        let step = stage.load(Relaxed);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "idle"},
                {"id": "b", "title": "Second", "host": "h", "status": "idle"},
            ]}),
            (_, Some("request_status")) => {
                json!({"state": "completed", "outcome": "replied", "reply": "Done"})
            }
            (Some("transcript_page"), _) if call["threadId"] == "a" && step > 0 => {
                let mut items = vec![
                    json!({"seq": 3, "id": "one", "kind": "assistant", "state": "complete", "text": "Done"}),
                ];
                if step > 1 {
                    items.push(json!({"seq": 9, "id": "two", "kind": "assistant", "state": "complete", "text": "Done"}));
                }
                json!({"items": items, "before": null})
            }
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "a")?;
    typing.write_all(b"Go\n")?;
    until("the reply is printed from its request", || {
        printed.text().contains("Done")
    });
    typing.write_all(b"/thread Second\n")?;
    until("the chat is on the other thread", || {
        printed.text().contains("Second  (")
    });
    step.store(1, Relaxed);
    typing.write_all(b"/thread First\n")?;
    until(
        "the chat is back, and shows the reply with the thread",
        || {
            printed.text().matches("First  (").count() == 2
                && printed.text().matches("Done").count() == 2
        },
    );
    step.store(2, Relaxed);
    until("the same words said again are printed", || {
        printed.text().matches("Done").count() == 3
    });
    drop(typing);
    chat.join().expect("the chat thread")?;
    Ok(())
}

#[test]
fn what_a_daemon_can_do_is_asked_again_for_the_thread_changed_to() -> Result<()> {
    use std::io::Write;
    // The first thread's daemon is from before `waiting`; the second's
    // knows it, and names an approval in a thread its request went to.
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "idle"},
                {"id": "b", "title": "Second", "host": "h", "status": "waiting"},
            ]}),
            (_, Some("waiting")) if call["params"]["threadId"] == "a" => {
                json!({"refuse": "Unknown backend operation: waiting"})
            }
            (_, Some("waiting")) => json!({"question": null, "approval": {
                "id": "approval-1", "threadId": "peer", "kind": "approval", "state": "pending", "text": "Push",
            }}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "a")?;
    until("the chat says the first daemon is older", || {
        printed
            .text()
            .contains("This River Pilot is older than this chat")
    });
    typing.write_all(b"/thread Second\n")?;
    until("the approval the second daemon names is asked", || {
        printed.text().contains("! Push")
    });
    typing.write_all(b"2\n")?;
    until("the approval was answered", || {
        !made(&calls, |call| call["action"]["action"] == "approve").is_empty()
    });
    drop(typing);
    chat.join().expect("the chat thread")?;
    assert_eq!(
        made(&calls, |call| call["action"]["action"] == "approve")[0]["action"]["id"],
        "peer"
    );
    Ok(())
}

#[test]
fn a_thread_first_seen_as_the_chat_changes_thread_is_said_to_have_started() -> Result<()> {
    // The worker starts after the chat began, and is first listed while
    // the chat changes to a thread it has nothing to do with.
    let opened = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_dir, conn, _) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["request"] == "transcript_page" && call["threadId"] == "b" {
            opened.store(true, Relaxed);
        }
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => {
                let mut threads = vec![
                    json!({"id": "a", "title": "First", "host": "h", "status": "idle"}),
                    json!({"id": "b", "title": "Second", "host": "h", "status": "idle"}),
                ];
                if opened.load(Relaxed) {
                    // It works for the very thread the chat changes to.
                    threads.push(json!({"id": "wwwwwwww-1", "title": "Worker", "host": "h", "status": "running", "model": "some-model", "parent": "b"}));
                }
                json!({"threads": threads})
            }
            (Some("transcript_page"), _) if call["threadId"] == "wwwwwwww-1" => {
                json!({"items": [{"seq": 1, "kind": "user", "text": "Help"}], "before": null})
            }
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let printed = chatted(&mut river_pilot, Some("First"), "/thread Second\n\n\n")?;
    assert_eq!(
        printed
            .matches("  + thread wwwwwwww started (some-model): Worker\n")
            .count(),
        1,
        "{printed}"
    );
    Ok(())
}

#[test]
fn thread_typed_at_a_question_changes_thread_and_leaves_the_question_to_be_asked() -> Result<()> {
    let answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["operation"] == "answer_question" {
            answered.store(true, Relaxed);
        }
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "waiting"},
                {"id": "b", "title": "Second", "host": "h", "status": "idle"},
            ]}),
            (_, Some("request_status")) if answered.load(Relaxed) => {
                json!({"state": "completed", "outcome": "replied"})
            }
            (_, Some("request_status")) => json!({"state": "running", "question": {
                "id": "batch", "threadId": "a",
                "request": {"questions": [{"id": "q", "question": "Which?", "options": ["A", "B"]}]},
            }}),
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    // At the question: a list of the threads, which asks again; then
    // another thread; then back, where the question is asked once more.
    let printed = chatted(
        &mut river_pilot,
        Some("First"),
        "Go\n/threads\n/thread Second\n/thread First\n2\n",
    )?;
    assert!(printed.contains("Second  ("), "{printed}");
    assert_eq!(printed.matches("? Which?").count(), 2, "{printed}");
    let answers = made(&calls, |call| call["operation"] == "answer_question");
    assert_eq!(answers.len(), 1, "{printed}");
    assert_eq!(
        answers[0]["input"]["answers"]["q"]["selected"],
        json!(["B"])
    );
    assert_eq!(
        made(&calls, |call| call["action"]["action"] == "send").len(),
        1
    );
    Ok(())
}

#[test]
fn a_reply_is_known_by_its_item_not_by_words_an_earlier_reply_had_too() -> Result<()> {
    // The thread already says `Done`. The request settles with another
    // `Done`, whose item reaches the transcript three reads later.
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, _) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => {
                json!({"threads": [{"id": "t", "title": "Main", "host": "h", "status": "idle"}]})
            }
            (_, Some("request_status")) => {
                json!({"state": "completed", "outcome": "replied", "reply": "Done", "replyId": "second"})
            }
            (Some("transcript_page"), _) => {
                let mut items = vec![
                    json!({"seq": 1, "id": "first", "kind": "assistant", "state": "complete", "text": "Done"}),
                ];
                if reads.fetch_add(1, Relaxed) > 3 {
                    items.push(json!({"seq": 2, "id": "second", "kind": "assistant", "state": "complete", "text": "Done"}));
                }
                json!({"items": items, "before": null})
            }
            _ => json!(null),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    // The input ends with the message: the chat leaves once the new reply
    // is printed, after the one the thread opened with.
    let printed = chatted(&mut river_pilot, Some("t"), "Again\n")?;
    assert_eq!(printed.matches("Done").count(), 2, "{printed}");
    Ok(())
}

#[test]
fn a_thread_that_starts_while_all_rest_is_said_at_the_prompt() -> Result<()> {
    // Nothing the chat knows works, and nothing is watched or typed.
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let now = started.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => {
                let mut threads =
                    vec![json!({"id": "t", "title": "Main", "host": "h", "status": "idle"})];
                if now.load(Relaxed) {
                    threads.push(json!({"id": "nnnnnnnn-1", "title": "Newcomer", "host": "h", "status": "idle", "model": "some-model"}));
                }
                json!({"threads": threads})
            }
            (Some("transcript_page"), _) => {
                json!({"items": [{"seq": 1, "kind": "user", "text": "Hi"}], "before": null})
            }
            _ => json!(null),
        })
    })?;
    let (typing, printed, chat) = chatting(conn, "t")?;
    until("the chat is at its prompt", || {
        printed.text().ends_with("> ")
    });
    started.store(true, std::sync::atomic::Ordering::Relaxed);
    until("the chat says the thread started", || {
        printed
            .text()
            .contains("  + thread nnnnnnnn started (some-model): Newcomer")
    });
    drop(typing);
    chat.join().expect("the chat thread")?;
    Ok(())
}

#[test]
fn a_turn_left_is_followed_again_when_the_chat_comes_back_from_a_question() -> Result<()> {
    use std::io::Write;
    // The first thread works on a message; the second asks a question at
    // the prompt, where `/thread` takes the chat back to the first.
    let finish = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = finish.clone();
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        let done = done.load(Relaxed);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": if done { "idle" } else { "running" }},
                {"id": "b", "title": "Second", "host": "h", "status": "waiting"},
            ]}),
            (_, Some("waiting")) if call["params"]["threadId"] == "b" => {
                json!({"approval": null, "question": {
                    "id": "batch", "threadId": "b", "kind": "question", "state": "pending",
                    "request": {"questions": [{"id": "q", "question": "Pick one?", "options": []}]},
                }})
            }
            (_, Some("request_status")) if done => {
                json!({"state": "completed", "outcome": "replied", "reply": "A is done", "replyId": "r"})
            }
            (_, Some("request_status")) => json!({"state": "running"}),
            (Some("transcript_page"), _) if done && call["threadId"] == "a" => json!({"items": [
                {"seq": 5, "id": "r", "kind": "assistant", "state": "complete", "text": "A is done"},
            ], "before": null}),
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "a")?;
    typing.write_all(b"Go\n/thread Second\n")?;
    until(
        "the second thread's question is asked at the prompt",
        || printed.text().contains("? Pick one?"),
    );
    let followed = made(&calls, |call| call["method"] == "request_status").len();
    typing.write_all(b"/thread First\n")?;
    until("the first thread's turn is followed again", || {
        made(&calls, |call| call["method"] == "request_status").len() > followed
    });
    // The input ends while the turn runs: the chat leaves once the reply
    // is printed.
    drop(typing);
    finish.store(true, std::sync::atomic::Ordering::Relaxed);
    chat.join().expect("the chat thread")?;
    let printed = printed.text();
    assert_eq!(printed.matches("A is done").count(), 1, "{printed}");
    assert!(made(&calls, |call| call["operation"] == "answer_question").is_empty());
    Ok(())
}

/// The id of the thread `command` starts with `message`; panics when it
/// is not a message that starts one.
fn started_by(command: &screen::Command, message: &str) -> String {
    match command {
        screen::Command::Send {
            thread,
            message: sent,
            starts: true,
            ..
        } if sent == message => thread.clone(),
        other => panic!("{other:?} does not start a thread with {message:?}"),
    }
}

/// What a screen `wide` by `high` shows of `app`, a line a row.
fn screen_of(app: &screen::App, wide: u16, high: u16) -> Result<String> {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(wide, high))?;
    terminal.draw(|frame| app.draw(frame))?;
    let buffer = terminal.backend().buffer();
    Ok((0..high)
        .map(|row| {
            (0..wide)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

fn typed_on(app: &mut screen::App, keys: &str) -> Vec<screen::Command> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    keys.chars()
        .filter_map(|key| {
            let (code, modifiers) = match key {
                '\n' => (KeyCode::Enter, KeyModifiers::NONE),
                '\t' => (KeyCode::Tab, KeyModifiers::NONE),
                '↑' => (KeyCode::Up, KeyModifiers::NONE),
                '↓' => (KeyCode::Down, KeyModifiers::NONE),
                '⎋' => (KeyCode::Esc, KeyModifiers::NONE),
                // Ctrl-N and Ctrl-T.
                '⊕' => (KeyCode::Char('n'), KeyModifiers::CONTROL),
                '⊗' => (KeyCode::Char('t'), KeyModifiers::CONTROL),
                '←' => (KeyCode::Left, KeyModifiers::NONE),
                '→' => (KeyCode::Right, KeyModifiers::NONE),
                // By a word.
                '⇐' => (KeyCode::Left, KeyModifiers::ALT),
                '⇒' => (KeyCode::Right, KeyModifiers::ALT),
                '⇤' => (KeyCode::Home, KeyModifiers::NONE),
                '⇥' => (KeyCode::End, KeyModifiers::NONE),
                '⌫' => (KeyCode::Backspace, KeyModifiers::NONE),
                '⌦' => (KeyCode::Delete, KeyModifiers::NONE),
                // Ctrl-O.
                '⌃' => (KeyCode::Char('o'), KeyModifiers::CONTROL),
                // Ctrl-R.
                '↻' => (KeyCode::Char('r'), KeyModifiers::CONTROL),
                // Ctrl-J.
                '⏎' => (KeyCode::Char('j'), KeyModifiers::CONTROL),
                key => (KeyCode::Char(key), KeyModifiers::NONE),
            };
            app.key(KeyEvent::new(code, modifiers))
        })
        .collect()
}

#[test]
fn the_screen_shows_the_threads_beside_the_conversation_and_what_is_typed() -> Result<()> {
    let mut app = screen::App::new("11111111-a".into(), false);
    app.apply(screen::Update::Threads(vec![
        json!({"id": "11111111-a", "title": "Main", "status": "idle", "model": "vendor/some-model", "effort": "high", "usage": {"used": 39533, "window": 1_000_000}}),
        json!({"id": "22222222-b", "title": "Other", "status": "idle", "pendingApproval": {"id": "p"}, "model": "other-model"}),
        json!({"id": "33333333-c", "title": "Agent", "status": "running", "parent": "11111111-a"}),
        json!({"id": "44444444-d", "title": "Helper", "status": "failed", "parent": "33333333-c"}),
        json!({"id": "55555555-e", "title": "Resting", "status": "idle", "unread": true}),
        json!({"id": "66666666-f", "title": "Quiet agent", "status": "idle", "parent": "55555555-e"}),
    ]));
    app.apply(screen::Update::Opened {
        thread: "11111111-a".into(),
        items: vec![
            json!({"seq": 1, "kind": "user", "state": "complete", "text": "Fix the build"}),
            json!({"seq": 2, "kind": "reasoning", "state": "complete", "text": "Looking"}),
            json!({"seq": 3, "kind": "tool", "state": "complete", "text": "bash make\nok"}),
        ],
    });
    // A reply shows as far as it is written, and once when it is whole.
    for (state, text) in [("running", "Half"), ("complete", "Half done.")] {
        app.apply(screen::Update::Items {
            thread: "11111111-a".into(),
            items: vec![json!({"seq": 4, "kind": "assistant", "state": state, "text": text})],
        });
    }
    app.apply(screen::Update::Items {
        thread: "another".into(),
        items: vec![
            json!({"seq": 9, "kind": "assistant", "state": "complete", "text": "Elsewhere"}),
        ],
    });
    assert!(typed_on(&mut app, "next").is_empty());
    let shown = screen_of(&app, 120, 16)?;
    assert!(shown.starts_with("  River Pilot"), "{shown}");
    for expected in [
        " + new thread",
        // The mark of a thread moves while it, or one under it, works.
        " ⠋ Main",
        "   ⠋ Agent",
        "     ✗ Helper (failed)",
        " ? Other (waits for approval)",
        " ○ Resting",
        // Under a name, and beside the open thread's: its model, effort,
        // and the tokens its context holds, as far as each is known.
        "   some-model · high · 39.5k/1M",
        "   other-model",
        "Main (idle, some-model · high · 39.5k/1M)",
        "> Fix the build",
        "~ Looking",
        "· bash make",
        "Half done.",
        "❯ next",
    ] {
        assert!(shown.contains(expected), "{expected:?} in\n{shown}");
    }
    assert_eq!(shown.matches("Half").count(), 1, "{shown}");
    assert!(!shown.contains("Elsewhere"), "{shown}");
    // A name has the color of what its thread does.
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 16))?;
    terminal.draw(|frame| app.draw(frame))?;
    let buffer = terminal.backend().buffer();
    // In the sidebar, the screen's first 40 columns.
    let sidebar: Vec<String> = shown
        .lines()
        .map(|line| line.chars().take(40).collect())
        .collect();
    let color_of = |name: &str| {
        let row = sidebar
            .iter()
            .position(|line| line.contains(name))
            .unwrap_or_else(|| panic!("{name} in\n{shown}"));
        let line = &sidebar[row];
        let column = line[..line.find(name).unwrap_or_default()].chars().count();
        let cell = &buffer[(column as u16, row as u16)];
        (cell.fg, cell.modifier)
    };
    use ratatui::style::{Color, Modifier};
    // The app's name is a block of its own color over the threads.
    // The prompt is cyan for a message.
    let prompt = shown
        .lines()
        .enumerate()
        .find_map(|(row, line)| Some((row, line.find('❯')?)))
        .map(|(row, at)| {
            let column = shown.lines().nth(row).unwrap_or_default()[..at]
                .chars()
                .count();
            let cell = &buffer[(column as u16, row as u16)];
            (cell.fg, cell.modifier)
        });
    assert_eq!(prompt, Some((Color::Cyan, Modifier::BOLD)));
    assert_eq!(color_of("River Pilot"), (Color::Black, Modifier::BOLD));
    assert_eq!(buffer[(2, 0)].bg, Color::LightYellow);
    assert_eq!(
        color_of("Main").0,
        Color::Green,
        "a thread whose agent works"
    );
    assert!(
        color_of("Main").1.contains(Modifier::REVERSED),
        "the chosen thread"
    );
    assert_eq!(color_of("Agent").0, Color::Green);
    assert_eq!(color_of("Helper (failed)").0, Color::Red);
    assert_eq!(color_of("Other (waits").0, Color::Yellow);
    assert_eq!(color_of("Resting"), (Color::Reset, Modifier::BOLD));
    assert_eq!(color_of("Quiet agent"), (Color::Cyan, Modifier::empty()));
    app.spin = 1;
    let later = screen_of(&app, 120, 16)?;
    assert!(
        later.contains(" ⠙ Main") && later.contains(" ○ Resting"),
        "{later}"
    );
    Ok(())
}

#[test]
fn the_screen_sends_what_is_typed_and_moves_between_threads() {
    use screen::Command;
    let mut app = screen::App::new(String::new(), false);
    app.apply(screen::Update::Threads(vec![
        json!({"id": "a", "title": "First", "status": "idle"}),
        json!({"id": "b", "title": "Second", "status": "idle"}),
    ]));
    let mut commands = typed_on(&mut app, "\n  \nHello there\n\t\t\t\t");
    // The first message starts a thread, under an id the screen gives it.
    let started = started_by(&commands.remove(0), "Hello there");
    assert!(uuid::Uuid::parse_str(&started).is_ok(), "{started}");
    assert_eq!(
        commands,
        [
            Command::Select("a".into()),
            Command::Select("b".into()),
            // Past the last thread is a new one, then the first again.
            Command::Select(String::new()),
            Command::Select("a".into()),
        ]
    );
}

#[test]
fn the_screen_asks_each_question_of_a_batch_and_then_the_approval() -> Result<()> {
    use screen::Command;
    let (updates, news) = std::sync::mpsc::channel();
    // 0 a question waits, 1 an approval waits, 2 the request settled.
    let step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        if call["operation"] == "answer_question" {
            step.store(1, Relaxed);
        }
        if call["action"]["action"] == "approve" {
            step.store(2, Relaxed);
        }
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a"}}),
            (_, Some("state")) => {
                json!({"threads": [{"id": "t", "title": "Main", "status": "running", "host": "a"}]})
            }
            (_, Some("request_status")) => match step.load(Relaxed) {
                0 => json!({"state": "running", "question": {
                    "id": "batch", "threadId": "child",
                    "request": {"questions": [
                        {"id": "q1", "question": "Which branch?", "options": ["main", "release"], "multiple": false},
                        {"id": "q2", "question": "Why?", "options": []},
                    ]},
                }}),
                1 => {
                    json!({"state": "running", "approval": {"id": "approval-1", "threadId": "child", "text": "Push to release"}})
                }
                _ => json!({"state": "completed", "outcome": "replied"}),
            },
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let mut app = screen::App::new("t".into(), false);
    worker.obey(Command::Select("t".into()))?;
    // Each command the screen gives is obeyed, then the worker looks once.
    let mut turn = |app: &mut screen::App, keys: &str| -> Result<String> {
        for command in typed_on(app, keys) {
            worker.obey(command)?;
        }
        worker.look()?;
        for update in news.try_iter() {
            app.apply(update);
        }
        screen_of(app, 80, 16)
    };
    let shown = turn(&mut app, "Ship it\n")?;
    assert!(
        shown.contains("? Which branch?") && shown.contains("2. release"),
        "{shown}"
    );
    // Two options for a question that takes one are not taken.
    let shown = turn(&mut app, "1, 2\n")?;
    assert!(
        shown.contains("? Which branch?") && shown.contains("This question takes one option."),
        "{shown}"
    );
    let shown = turn(&mut app, "2\n")?;
    assert!(shown.contains("? Why?"), "{shown}");
    let shown = turn(&mut app, "It is tested\n")?;
    assert!(
        shown.contains("! Push to release") && shown.contains("1. Allow"),
        "{shown}"
    );
    // Neither choice: nothing is sent, and it still asks.
    let shown = turn(&mut app, "maybe\n")?;
    assert!(shown.contains("! Push to release"), "{shown}");
    let shown = turn(&mut app, "1\n")?;
    assert!(
        !shown.contains("Push to release") && shown.contains("Enter sends"),
        "{shown}"
    );
    let answered = made(&calls, |call| call["operation"] == "answer_question");
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["threadId"], "child");
    assert_eq!(
        answered[0]["input"],
        json!({"id": "batch", "answers": {
            "q1": {"selected": ["release"], "text": "", "skipped": false},
            "q2": {"selected": [], "text": "It is tested", "skipped": false},
        }})
    );
    let approved = made(&calls, |call| call["action"]["action"] == "approve");
    assert_eq!(approved.len(), 1, "{approved:?}");
    assert_eq!(
        approved[0]["action"],
        json!({"action": "approve", "id": "child", "request": "approval-1", "allow": true})
    );
    Ok(())
}

#[test]
fn the_screens_first_message_starts_a_thread_and_an_unchanged_reply_is_sent_once() -> Result<()> {
    use screen::{Command, Update};
    let (updates, news) = std::sync::mpsc::channel();
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a"}}),
            (_, Some("state")) => json!({"threads": []}),
            (_, Some("request_status")) => json!({"state": "running"}),
            (Some("transcript_page"), _) => json!({"items": [
                {"seq": 1, "kind": "user", "state": "complete", "text": "Hello"},
                {"seq": 2, "kind": "assistant", "state": "running", "text": "Hal"},
            ], "before": null}),
            _ => json!(null),
        })
    })?;
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::Send {
        thread: "11111111-2222-4333-8444-555555555555".into(),
        message: "Hello".into(),
        starts: true,
        attachments: Vec::new(),
    })?;
    let created = made(&calls, |call| call["operation"] == "create");
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(
        created[0]["threadId"],
        "11111111-2222-4333-8444-555555555555"
    );
    let sends = made(&calls, |call| call["action"]["action"] == "send");
    assert_eq!(sends[0]["action"]["id"], created[0]["threadId"]);
    for _ in 0..3 {
        worker.look()?;
    }
    let items = news
        .try_iter()
        .filter(|update| matches!(update, Update::Items { .. }))
        .count();
    assert_eq!(items, 1, "the same unfinished reply went more than once");
    Ok(())
}

#[test]
fn ctrl_j_starts_a_new_line_in_the_message_and_the_box_grows_with_it() -> Result<()> {
    use screen::Command;
    let mut app = screen::App::new("t".into(), false);
    assert!(typed_on(&mut app, "one⏎two⏎").is_empty());
    let shown = screen_of(&app, 80, 12)?;
    let rows: Vec<&str> = shown
        .lines()
        .map(|line| line.split('│').next_back().unwrap_or_default())
        .collect();
    assert_eq!(
        rows[rows.len() - 5..rows.len() - 1],
        ["❯ one", "┆ two", "┆", ""],
        "{shown}"
    );
    assert_eq!(
        typed_on(&mut app, "three\n"),
        [Command::Send {
            thread: "t".into(),
            message: "one\ntwo\nthree".into(),
            starts: false,
            attachments: Vec::new()
        }]
    );
    // More lines than the box holds: the last six show.
    assert!(typed_on(&mut app, "1⏎2⏎3⏎4⏎5⏎6⏎7⏎8").is_empty());
    let shown = screen_of(&app, 80, 16)?;
    assert!(
        !shown.contains("┆ 2") && shown.contains("┆ 3") && shown.contains("┆ 8"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn a_count_is_shown_in_at_most_four_digits() {
    let shown: Vec<String> = [0, 950, 1_000, 39_533, 99_960, 780_000, 1_000_000, 1_234_567]
        .into_iter()
        .map(screen::compact)
        .collect();
    assert_eq!(
        shown,
        ["0", "950", "1k", "39.5k", "100k", "780k", "1M", "1.2M"]
    );
}

#[test]
fn the_screen_asks_a_threads_tokens_once_until_the_thread_is_used_again() -> Result<()> {
    use screen::Update;
    let (updates, news) = std::sync::mpsc::channel();
    let used_at = Arc::new(Mutex::new("one"));
    let stamp = used_at.clone();
    let (_dir, conn, calls) = fixture(false, move |call| {
        Some(
            match (call["method"].as_str(), call["operation"].as_str()) {
                (Some("hosts"), _) => json!({"self": {"id": "a"}}),
                (Some("state"), _) => json!({"threads": [
                    {"id": "t", "title": "Main", "status": "idle", "host": "a", "lastUsedAt": *stamp.lock()},
                ]}),
                (_, Some("details")) => {
                    json!({"stats": {"usage": {"used": 1200, "window": 200_000}}})
                }
                _ => {
                    json!({"items": [{"seq": 1, "kind": "user", "text": "Hello"}], "before": null})
                }
            },
        )
    })?;
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let asked = || made(&calls, |call| call["operation"] == "details").len();
    // A look reads the sidebar again only after a while, so each is forced.
    let look = |worker: &mut screen::Worker| -> Result<Value> {
        worker.forget_look();
        worker.look()?;
        let threads = news.try_iter().find_map(|update| match update {
            Update::Threads(threads) => Some(threads),
            _ => None,
        });
        Ok(threads.context("the sidebar")?[0]["usage"].clone())
    };
    assert_eq!(look(&mut worker)?, json!({"used": 1200, "window": 200_000}));
    assert_eq!(look(&mut worker)?, json!({"used": 1200, "window": 200_000}));
    assert_eq!(asked(), 1);
    *used_at.lock() = "two";
    look(&mut worker)?;
    assert_eq!(asked(), 2);
    Ok(())
}

#[test]
fn text_wraps_at_spaces_and_inside_a_word_too_long_for_a_line() {
    assert_eq!(
        screen::wrap("one two three\n\nabcdefghij k", 7),
        ["one two", "three", "", "abcdefg", "hij k"]
    );
    assert_eq!(
        screen::wrap("日本語のテキスト", 6),
        ["日本語", "のテキ", "スト"]
    );
}

#[test]
fn a_thread_left_while_it_was_read_stays_left_and_a_message_goes_where_it_was_typed() -> Result<()>
{
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::{Command, Update};
    let mut app = screen::App::new(String::new(), false);
    app.apply(Update::Threads(vec![
        json!({"id": "a", "title": "First", "status": "idle"}),
        json!({"id": "b", "title": "Second", "status": "idle"}),
    ]));
    // First is chosen, then Second before First's items came back.
    assert_eq!(
        typed_on(&mut app, "\t\t"),
        [Command::Select("a".into()), Command::Select("b".into())]
    );
    app.apply(Update::Opened {
        thread: "a".into(),
        items: vec![
            json!({"seq": 1, "kind": "assistant", "state": "complete", "text": "Of the first"}),
        ],
    });
    app.apply(Update::Hold {
        thread: "a".into(),
        hold: None,
    });
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("Second (idle") && !shown.contains("Of the first"),
        "{shown}"
    );
    // What is entered names the thread on the screen.
    let stop = app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(stop, Some(Command::Stop(vec!["b".into()])));
    let sent = typed_on(&mut app, "Hello\n");
    assert_eq!(
        sent,
        [Command::Send {
            thread: "b".into(),
            message: "Hello".into(),
            starts: false,
            attachments: Vec::new()
        }]
    );
    // The worker is still on the first thread: the message goes to the
    // second all the same.
    let (updates, _news) = std::sync::mpsc::channel();
    let (_dir, conn, calls) = fixture(false, |_| Some(json!({"items": [], "before": null})))?;
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::Select("a".into()))?;
    for command in sent {
        worker.obey(command)?;
    }
    worker.obey(Command::Stop(vec!["b".into()]))?;
    let acted: Vec<(Value, Value)> = made(&calls, |call| call["request"] == "act")
        .iter()
        .map(|call| {
            (
                call["action"]["action"].clone(),
                call["action"]["id"].clone(),
            )
        })
        .collect();
    assert_eq!(
        acted,
        [(json!("send"), json!("b")), (json!("stop"), json!("b"))]
    );
    Ok(())
}

#[test]
fn an_approval_of_a_thread_opened_again_shows_its_whole_text_or_can_only_be_denied() -> Result<()> {
    use screen::Command;
    for whole in [true, false] {
        let (updates, news) = std::sync::mpsc::channel();
        let (_dir, conn, _) = fixture(false, move |call| {
            Some(match (call["request"].as_str(), call["method"].as_str()) {
                (_, Some("hosts")) => json!({"self": {"id": "a"}}),
                (_, Some("waiting")) => json!({"refuse": "Unknown backend operation: waiting"}),
                // The sidebar has the start of the approval's text.
                (_, Some("state")) => json!({"threads": [
                    {"id": "t", "title": "Main", "status": "waiting", "host": "a",
                     "pendingApproval": {"id": "approval-1", "text": "bash git push"}},
                ]}),
                (Some("transcript_page"), _) if whole => json!({"items": [
                    {"seq": 1, "id": "approval-1", "kind": "approval", "state": "pending",
                     "text": "bash git push --force origin main"},
                ], "before": null}),
                _ => json!({"items": [], "before": null}),
            })
        })?;
        let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
        let mut app = screen::App::new("t".into(), false);
        worker.obey(Command::Select("t".into()))?;
        worker.look()?;
        for update in news.try_iter() {
            app.apply(update);
        }
        let shown = screen_of(&app, 100, 14)?;
        if whole {
            assert!(
                shown.contains("! bash git push --force origin main") && shown.contains("1. Allow"),
                "{shown}"
            );
            assert_eq!(
                typed_on(&mut app, "1\n"),
                [Command::Approve {
                    thread: "t".into(),
                    id: "approval-1".into(),
                    allow: true,
                }]
            );
        } else {
            assert!(
                shown.contains("could not be read here") && !shown.contains("1. Allow"),
                "{shown}"
            );
            assert_eq!(
                typed_on(&mut app, "1\n2\n"),
                [Command::Approve {
                    thread: "t".into(),
                    id: "approval-1".into(),
                    allow: false,
                }]
            );
        }
    }
    Ok(())
}

#[test]
fn a_question_that_does_not_hold_its_thread_shows_and_is_answered_when_taken_up() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::Command;
    let (updates, news) = std::sync::mpsc::channel();
    let question = || json!({"id": "need-1", "questions": [{"id": "q", "question": "Ship today?", "options": ["Yes", "No"]}]});
    let (_dir, conn, _) = fixture(false, move |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a"}}),
            // A thread that acts for the user asks on Needs you and goes
            // on: nothing of it is pending in its sidebar entry.
            (_, Some("state")) => json!({
                "threads": [{"id": "t", "title": "Chief", "status": "idle", "host": "a"}],
                "needsHuman": [
                    {"id": "n", "kind": "decision", "threadId": "t", "question": question()},
                    {"id": "m", "kind": "decision", "threadId": "elsewhere", "question": question()},
                ],
            }),
            (Some("transcript_page"), _) => json!({"items": [
                {"seq": 1, "id": "need-1", "kind": "question", "state": "pending",
                 "request": {"questions": question()["questions"]}},
            ], "before": null}),
            _ => json!(null),
        })
    })?;
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let mut app = screen::App::new("t".into(), false);
    worker.obey(Command::Select("t".into()))?;
    worker.look()?;
    for update in news.try_iter() {
        app.apply(update);
    }
    // It shows, and a message is still a message.
    let shown = screen_of(&app, 100, 14)?;
    assert!(
        shown.contains("? Ship today?") && shown.contains("Ctrl-A answers"),
        "{shown}"
    );
    let control = |key| KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL);
    // Taken up and given up: Esc stops nothing.
    assert_eq!(app.key(control('a')), None);
    assert!(screen_of(&app, 100, 14)?.contains("1. Yes"));
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        None
    );
    assert_eq!(
        typed_on(&mut app, "Go on\n"),
        [Command::Send {
            thread: "t".into(),
            message: "Go on".into(),
            starts: false,
            attachments: Vec::new()
        }]
    );
    // Taken up and answered.
    assert_eq!(app.key(control('a')), None);
    assert_eq!(
        typed_on(&mut app, "1\n"),
        [Command::Answer {
            thread: "t".into(),
            id: "need-1".into(),
            answers: json!({"q": {"selected": ["Yes"], "text": "", "skipped": false}}),
        }]
    );
    Ok(())
}

#[test]
fn ctrl_w_deletes_a_word_back_to_a_space_of_any_width() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = screen::App::new("t".into(), false);
    // A no-break space, then an ideographic one.
    assert!(typed_on(&mut app, "one\u{a0}two\u{3000}three").is_empty());
    let delete = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
    app.key(delete);
    app.key(delete);
    assert_eq!(
        typed_on(&mut app, "!\n"),
        [screen::Command::Send {
            thread: "t".into(),
            message: "one\u{a0}!".into(),
            starts: false,
            attachments: Vec::new()
        }]
    );
}

#[test]
fn the_sidebar_scrolls_to_the_chosen_thread() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = screen::App::new(String::new(), false);
    app.apply(screen::Update::Threads(
        (1..=30)
            .map(|n| json!({"id": format!("t{n}"), "title": format!("Thread {n:02}"), "status": "idle"}))
            .collect(),
    ));
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("Thread 01") && !shown.contains("Thread 30"),
        "{shown}"
    );
    // The row before the first is the last thread.
    app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("Thread 30") && !shown.contains("Thread 01"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn the_screen_shows_what_waits_in_a_thread_its_thread_sent_a_request_to() -> Result<()> {
    use screen::Command;
    let (updates, news) = std::sync::mpsc::channel();
    let (_dir, conn, _) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "t", "title": "Main", "status": "waiting", "host": "a"},
            ]}),
            // The thread that waits is no child of the open thread: the
            // daemon follows the open request to it, and names it.
            (_, Some("waiting")) => json!({"question": null, "approval": {
                "id": "approval-1", "threadId": "peer", "kind": "approval", "state": "pending",
                "text": "bash git push --force origin main",
            }}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let mut app = screen::App::new("t".into(), false);
    worker.obey(Command::Select("t".into()))?;
    worker.look()?;
    for update in news.try_iter() {
        app.apply(update);
    }
    let shown = screen_of(&app, 100, 14)?;
    assert!(
        shown.contains("! bash git push --force origin main") && shown.contains("1. Allow"),
        "{shown}"
    );
    assert_eq!(
        typed_on(&mut app, "2\n"),
        [Command::Approve {
            thread: "peer".into(),
            id: "approval-1".into(),
            allow: false,
        }]
    );
    Ok(())
}

#[test]
fn what_is_entered_while_a_new_thread_starts_is_for_that_thread() -> Result<()> {
    use screen::{Command, Update};
    let mut app = screen::App::new(String::new(), false);
    app.apply(Update::Threads(vec![
        json!({"id": "a", "title": "First", "status": "idle"}),
    ]));
    // Two messages, the second before the thread is there.
    let mut commands = typed_on(&mut app, "Fix the build\nThen ship it\n");
    let thread = started_by(&commands[0], "Fix the build");
    // The thread is not known to be made yet, so this message asks for it
    // too; the daemon makes a thread once for an id.
    assert_eq!(
        commands[1],
        Command::Send {
            thread: thread.clone(),
            message: "Then ship it".into(),
            starts: true,
            attachments: Vec::new()
        }
    );
    // What was read late for a thread chosen before does not take the new
    // thread's place, and Esc stops the new thread.
    app.apply(Update::Opened {
        thread: "a".into(),
        items: vec![
            json!({"seq": 1, "kind": "assistant", "state": "complete", "text": "Of the first"}),
        ],
    });
    assert!(!screen_of(&app, 100, 12)?.contains("Of the first"));
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    commands.extend(app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    assert_eq!(commands[2], Command::Stop(vec![thread.clone()]));
    // The worker makes the thread once and sends it both messages.
    let (updates, _news) = std::sync::mpsc::channel();
    let (_dir, conn, calls) = fixture(false, |_| Some(json!({"items": [], "before": null})))?;
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    for command in commands {
        worker.obey(command)?;
    }
    let created = made(&calls, |call| call["operation"] == "create");
    assert!(
        created
            .iter()
            .all(|call| call["threadId"] == thread.as_str()),
        "{created:?}"
    );
    // Once the worker says the thread is made, a message is only sent.
    app.apply(Update::Opened {
        thread: thread.clone(),
        items: Vec::new(),
    });
    assert_eq!(
        typed_on(&mut app, "And tag it\n"),
        [Command::Send {
            thread: thread.clone(),
            message: "And tag it".into(),
            starts: false,
            attachments: Vec::new()
        }]
    );
    let sent: Vec<(Value, Value)> = made(&calls, |call| call["action"]["action"] == "send")
        .iter()
        .map(|call| {
            (
                call["action"]["id"].clone(),
                call["action"]["prompt"].clone(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            (json!(thread), json!("Fix the build")),
            (json!(thread), json!("Then ship it")),
        ]
    );
    Ok(())
}

#[test]
fn the_screen_lists_the_threads_before_a_thread_is_chosen() -> Result<()> {
    use screen::{Command, Update};
    // The daemon tells what waits only for a thread that is there.
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h"}}),
            (_, Some("state")) => {
                json!({"threads": [{"id": "a", "title": "First", "status": "idle", "host": "h"}]})
            }
            (_, Some("waiting")) => json!({"refuse": "Thread not found"}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::Select(String::new()))?;
    worker.look()?;
    let listed = news.try_iter().find_map(|update| match update {
        Update::Threads(threads) => Some(threads),
        _ => None,
    });
    assert_eq!(listed.context("the sidebar")?.len(), 1);
    assert!(made(&calls, |call| call["method"] == "waiting").is_empty());
    Ok(())
}

#[test]
fn a_question_answered_elsewhere_stops_showing_as_waiting() -> Result<()> {
    use screen::Command;
    // The question's item changes in place when it is answered.
    let answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let now = answered.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h"}}),
            (_, Some("state")) => {
                json!({"threads": [{"id": "t", "title": "Main", "status": "idle", "host": "h"}]})
            }
            (Some("transcript_page"), _) => json!({"items": [
                {"seq": 1, "id": "q", "kind": "question",
                 "state": if now.load(Relaxed) { "resolved" } else { "pending" },
                 "request": {"questions": [{"id": "x", "question": "Ship today?", "options": []}]}},
                {"seq": 2, "kind": "assistant", "state": "complete", "text": "After the question"},
            ], "before": null}),
            _ => json!(null),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let mut app = screen::App::new("t".into(), false);
    worker.obey(Command::Select("t".into()))?;
    let mut shown = |app: &mut screen::App| -> Result<ratatui::style::Color> {
        worker.look()?;
        for update in news.try_iter() {
            app.apply(update);
        }
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 12))?;
        terminal.draw(|frame| app.draw(frame))?;
        let screen = screen_of(app, 100, 12)?;
        let row = screen
            .lines()
            .position(|line| line.contains("? Ship today?"))
            .context("the question")?;
        let column = screen
            .lines()
            .nth(row)
            .unwrap_or_default()
            .find("? Ship")
            .unwrap_or_default();
        let before: usize = screen.lines().nth(row).unwrap_or_default()[..column]
            .chars()
            .count();
        Ok(terminal.backend().buffer()[(before as u16, row as u16)].fg)
    };
    assert_eq!(shown(&mut app)?, ratatui::style::Color::Yellow);
    answered.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(shown(&mut app)?, ratatui::style::Color::Reset);
    Ok(())
}

#[test]
fn a_thread_that_failed_to_start_is_started_by_the_next_message() -> Result<()> {
    use screen::Command;
    // The daemon refuses the first create, and takes the second.
    let creates = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, calls) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        Some(match call["operation"].as_str() {
            Some("create") if creates.fetch_add(1, Relaxed) == 0 => {
                json!({"refuse": "Choose a default working folder in Settings before starting a thread"})
            }
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let mut app = screen::App::new(String::new(), false);
    let mut entered = |app: &mut screen::App, keys: &str| -> Vec<String> {
        let mut failed = Vec::new();
        for command in typed_on(app, keys) {
            if let Err(error) = worker.obey(command) {
                failed.push(format!("{error:#}"));
            }
        }
        for update in news.try_iter() {
            app.apply(update);
        }
        failed
    };
    let failed = entered(&mut app, "Fix the build\n");
    assert!(failed[0].contains("default working folder"), "{failed:?}");
    assert!(made(&calls, |call| call["action"]["action"] == "send").is_empty());
    // The same thread is asked for again, and the message goes to it.
    assert!(entered(&mut app, "Fix the build\n").is_empty());
    let created: Vec<Value> = made(&calls, |call| call["operation"] == "create")
        .iter()
        .map(|call| call["threadId"].clone())
        .collect();
    assert_eq!(created.len(), 2);
    assert_eq!(created[0], created[1]);
    let sent = made(&calls, |call| call["action"]["action"] == "send");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["action"]["id"], created[0]);
    // It is made now: the next message is only sent.
    assert_eq!(
        typed_on(&mut app, "Then ship\n"),
        [Command::Send {
            thread: text(&created[0]),
            message: "Then ship".into(),
            starts: false,
            attachments: Vec::new()
        }]
    );
    Ok(())
}

#[test]
fn a_question_that_waits_long_does_not_hold_the_items_after_it_back_without_end() -> Result<()> {
    use screen::{Command, Update};
    // A question waits, and sixty items came after it.
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h"}}),
            (_, Some("state")) => {
                json!({"threads": [{"id": "t", "title": "Main", "status": "idle", "host": "h"}]})
            }
            (Some("transcript_page"), _) => {
                let mut items = vec![
                    json!({"seq": 1, "id": "q", "kind": "question", "state": "pending",
                    "request": {"questions": [{"id": "x", "question": "Ship today?", "options": []}]}}),
                ];
                items.extend((2..=61).map(|seq| json!({"seq": seq, "kind": "tool", "state": "complete", "text": format!("bash step {seq}")})));
                json!({"items": items, "before": null})
            }
            _ => json!(null),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::Select("t".into()))?;
    for _ in 0..4 {
        worker.look()?;
    }
    // The items are sent once: after that the worker is past them.
    let sent = news
        .try_iter()
        .filter(|update| matches!(update, Update::Items { .. }))
        .count();
    assert!(sent <= 1, "the items went {sent} times");
    assert!(made(&calls, |call| call["request"] == "transcript_page").len() <= 6);
    Ok(())
}

#[test]
fn what_a_daemon_can_do_is_asked_again_by_the_screen_for_the_thread_changed_to() -> Result<()> {
    use screen::{Command, Update};
    // The first thread's daemon is from before `waiting`; the second's
    // knows it, and names an approval in a thread its request went to.
    let (_dir, conn, _) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "idle"},
                {"id": "b", "title": "Second", "host": "h", "status": "waiting"},
            ]}),
            (_, Some("waiting")) if call["params"]["threadId"] == "a" => {
                json!({"refuse": "Unknown backend operation: waiting"})
            }
            (_, Some("waiting")) => json!({"question": null, "approval": {
                "id": "approval-1", "threadId": "peer", "kind": "approval", "state": "pending", "text": "Push",
            }}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let held = |worker: &mut screen::Worker, thread: &str| -> Result<bool> {
        worker.obey(Command::Select(thread.into()))?;
        worker.look()?;
        Ok(news
            .try_iter()
            .any(|update| matches!(update, Update::Hold { hold: Some(_), .. })))
    };
    assert!(!held(&mut worker, "a")?);
    assert!(held(&mut worker, "b")?);
    Ok(())
}

/// The models a fixture River Pilot offers.
fn offered() -> Vec<Value> {
    vec![
        json!({"id": "claude-opus-5-5", "owner": "anthropic",
            "efforts": ["low", "medium", "high", "xhigh"]}),
        json!({"id": "moonshotai/Kimi-K3.1-Pro", "owner": "kimi",
            "efforts": ["low", "high", "max"]}),
        json!({"id": "gemini-2.5-pro", "owner": "google",
            "efforts": ["low", "medium", "high"]}),
    ]
}

/// The update that lists `offered` for the choice made for `thread`.
fn listed(thread: &str) -> screen::Update {
    screen::Update::Models {
        thread: thread.into(),
        host: None,
        catalog: screen::Catalog::Listed(offered()),
    }
}

#[test]
fn a_new_thread_asks_for_its_model_and_effort_before_its_first_message() -> Result<()> {
    use screen::Command;
    let mut app = screen::App::new(String::new(), true);
    assert!(screen_of(&app, 100, 12)?.contains("Reading the models"));
    // Models read for another choice, made and left since, are late.
    app.apply(screen::Update::Models {
        thread: "elsewhere".into(),
        host: None,
        catalog: screen::Catalog::Listed(Vec::new()),
    });
    assert!(screen_of(&app, 100, 12)?.contains("Reading the models"));
    app.apply(listed(""));
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("Model for the new thread") && shown.contains("> claude-opus-5-5"),
        "{shown}"
    );
    // What is typed narrows the models, whatever its case; pasted text
    // does too, and the choice stays on a row.
    assert!(typed_on(&mut app, "↓↓KI").is_empty());
    app.paste("MI\n");
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("Model for the new thread: KIMI")
            && shown.contains("> moonshotai/Kimi-K3.1-Pro")
            && !shown.contains("claude-opus-5-5"),
        "{shown}"
    );
    // The model's own efforts, on high; a message is not sent meanwhile.
    assert!(typed_on(&mut app, "\n").is_empty());
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("Effort of moonshotai/Kimi-K3.1-Pro for the new thread")
            && shown.contains("  low")
            && shown.contains("> high")
            && shown.contains("  max")
            && !shown.contains("medium"),
        "{shown}"
    );
    let chosen = typed_on(&mut app, "↓\nHello\n");
    assert_eq!(
        chosen[0],
        Command::Model(Some(("moonshotai/Kimi-K3.1-Pro".into(), "max".into())))
    );
    started_by(&chosen[1], "Hello");
    // Esc leaves a new thread with the model the command was started with.
    let mut app = screen::App::new(String::new(), true);
    app.apply(listed(""));
    let kept = typed_on(&mut app, "⎋Hello\n");
    assert_eq!(kept[0], Command::Model(None));
    started_by(&kept[1], "Hello");
    Ok(())
}

#[test]
fn an_open_threads_model_changes_from_the_same_choice_and_the_message_being_written_stays()
-> Result<()> {
    use screen::Command;
    let mut app = screen::App::new("t".into(), false);
    app.apply(screen::Update::Threads(vec![
        json!({"id": "t", "title": "Main", "status": "idle"}),
    ]));
    // The models are read for the open thread, where it runs.
    assert_eq!(
        typed_on(&mut app, "Half a message⌃"),
        [Command::Models("t".into())]
    );
    app.apply(listed("t"));
    assert_eq!(
        typed_on(&mut app, "gem\n↑\n"),
        [Command::SetModel {
            thread: "t".into(),
            model: "gemini-2.5-pro".into(),
            effort: "medium".into(),
        }]
    );
    // Esc changes nothing; either way what was being written is still
    // there, and is what Enter sends.
    assert_eq!(typed_on(&mut app, "⌃xyz⎋"), [Command::Models("t".into())]);
    assert!(screen_of(&app, 100, 12)?.contains("❯ Half a message"));
    assert_eq!(
        typed_on(&mut app, "\n"),
        [Command::Send {
            thread: "t".into(),
            message: "Half a message".into(),
            starts: false,
            attachments: Vec::new()
        }]
    );
    let (updates, _news) = std::sync::mpsc::channel();
    let (_dir, conn, calls) = fixture(false, |_| Some(json!({"items": [], "before": null})))?;
    let mut place = anywhere();
    place.model = Some("flag-model".into());
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, place, updates);
    worker.obey(Command::SetModel {
        thread: "t".into(),
        model: "gemini-2.5-pro".into(),
        effort: "medium".into(),
    })?;
    assert_eq!(
        made(&calls, |call| call["action"]["action"] == "set_model")[0]["action"],
        json!({"action": "set_model", "id": "t", "model": "gemini-2.5-pro", "effort": "medium"})
    );
    // A new thread starts with the model chosen, or else the command's.
    let send = |message: &str| Command::Send {
        thread: uuid::Uuid::new_v4().to_string(),
        message: message.into(),
        starts: true,
        attachments: Vec::new(),
    };
    worker.obey(Command::Select(String::new()))?;
    worker.obey(Command::Model(Some((
        "claude-opus-5-5".into(),
        "low".into(),
    ))))?;
    worker.obey(send("Hello"))?;
    worker.obey(Command::Select(String::new()))?;
    worker.obey(Command::Model(None))?;
    worker.obey(send("Again"))?;
    let created: Vec<(Value, Value)> = made(&calls, |call| call["operation"] == "create")
        .iter()
        .map(|call| {
            (
                call["input"]["model"].clone(),
                call["input"]["effort"].clone(),
            )
        })
        .collect();
    assert_eq!(
        created,
        [
            (json!("claude-opus-5-5"), json!("low")),
            (json!("flag-model"), Value::Null),
        ]
    );
    Ok(())
}

#[test]
fn the_models_are_read_aside_and_a_listing_that_failed_says_so_and_is_read_again() -> Result<()> {
    use screen::{Catalog, Command, Update};
    // The first listing has only the providers that did not answer.
    let listings = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_dir, conn, _) = fixture(false, move |call| {
        use std::sync::atomic::Ordering::Relaxed;
        Some(match call["method"].as_str() {
            Some("models") if listings.fetch_add(1, Relaxed) == 0 => {
                json!({"models": [], "errors": ["gateway: timed out"]})
            }
            Some("models") => json!({"models": offered(), "errors": []}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let mut app = screen::App::new(String::new(), true);
    // The worker answers at once; the listing comes when it comes.
    let read = |worker: &mut screen::Worker, app: &mut screen::App, command| -> Result<()> {
        worker.obey(command)?;
        let listed = news
            .iter()
            .find(|update| matches!(update, Update::Models { .. }))
            .context("the models")?;
        app.apply(listed);
        Ok(())
    };
    // Opening a new thread reads the models for it.
    read(&mut worker, &mut app, Command::Select(String::new()))?;
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("The models could not be read: gateway: timed out")
            && shown.contains("Ctrl-R reads them again"),
        "{shown}"
    );
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let again = app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert_eq!(again, Some(Command::Models(String::new())));
    assert!(screen_of(&app, 100, 12)?.contains("Reading the models"));
    read(&mut worker, &mut app, Command::Models(String::new()))?;
    assert!(screen_of(&app, 100, 12)?.contains("> claude-opus-5-5"));
    // A daemon that offers none says so, rather than read on.
    app.apply(Update::Models {
        thread: String::new(),
        host: None,
        catalog: Catalog::Listed(Vec::new()),
    });
    assert!(screen_of(&app, 100, 12)?.contains("River Pilot offers no model here"));
    Ok(())
}

#[test]
fn the_models_are_asked_of_the_host_the_thread_runs_on_or_would_start_on() -> Result<()> {
    use screen::{Command, Update};
    // This target is linked to another host: it forwards what names that
    // host, or a thread there. As the daemon does, it finds the host of a
    // `models` call by its id, not by its name.
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => {
                json!({"self": {"id": "a", "name": "mac"}, "hosts": [{"id": "b", "name": "studio"}]})
            }
            Some("models") if call["params"]["host"] == "studio" => {
                json!({"refuse": "Host studio is not linked"})
            }
            Some("models") => json!({"models": offered(), "errors": []}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut place = anywhere();
    place.host = Some("studio".into());
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, place, updates);
    let wait = || {
        let listed = news
            .iter()
            .find(|update| matches!(update, Update::Models { .. }))
            .context("the models")?;
        ensure!(
            matches!(
                &listed,
                Update::Models {
                    catalog: screen::Catalog::Listed(_),
                    ..
                }
            ),
            "{listed:?}"
        );
        Ok(())
    };
    // For the open thread, and then for a new one on the named host.
    worker.obey(Command::Models("t".into()))?;
    wait()?;
    worker.obey(Command::Models(String::new()))?;
    wait()?;
    let asked: Vec<Value> = made(&calls, |call| call["method"] == "models")
        .iter()
        .map(|call| call["params"].clone())
        .collect();
    // The host the command named, `studio`, goes by the id of its link.
    assert_eq!(asked, [json!({"threadId": "t"}), json!({"host": "b"})]);
    Ok(())
}

#[test]
fn the_models_of_a_thread_the_daemon_asked_runs_are_asked_without_naming_it() -> Result<()> {
    use screen::{Command, Update};
    // The thread runs on the daemon asked: a daemon from before `models`
    // took a thread refuses one it is named, so the call names none.
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({"self": {"id": "a", "name": "mac"}, "hosts": []}),
            Some("thread_host") => json!("a"),
            Some("models") => json!({"models": offered(), "errors": []}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::Models("t".into()))?;
    let listed = news
        .iter()
        .find(|update| matches!(update, Update::Models { .. }))
        .context("the models")?;
    ensure!(
        matches!(
            &listed,
            Update::Models {
                catalog: screen::Catalog::Listed(_),
                ..
            }
        ),
        "{listed:?}"
    );
    let asked: Vec<Value> = made(&calls, |call| call["method"] == "models")
        .iter()
        .map(|call| call["params"].clone())
        .collect();
    assert_eq!(asked, [json!({})]);
    Ok(())
}

#[test]
fn models_that_no_target_can_be_asked_for_say_so_in_the_choice() -> Result<()> {
    use screen::{Command, Update};
    // Two targets, and neither shows the thread.
    let unknown = || fixture(false, |_| Some(json!({"refuse": "Thread not found"})));
    let ((_one, first, _), (_two, second, _)) = (unknown()?, unknown()?);
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(
        RiverPilot {
            conns: vec![first, second],
        },
        anywhere(),
        updates,
    );
    let mut app = screen::App::new("t".into(), false);
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let asked = app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    worker.obey(asked.context("Ctrl-O asks for the models")?)?;
    let failed = news
        .try_iter()
        .find(|update| matches!(update, Update::Models { .. }))
        .context("the models")?;
    assert!(
        matches!(
            &failed,
            Update::Models {
                catalog: screen::Catalog::Failed(_),
                ..
            }
        ),
        "{failed:?}"
    );
    app.apply(failed);
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("The models could not be read: No target shows thread t")
            && shown.contains("Ctrl-R reads them again"),
        "{shown}"
    );
    assert_eq!(
        Command::Models("t".into()),
        app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL))
            .context("Ctrl-R asks again")?
    );
    Ok(())
}

#[test]
fn an_older_daemon_is_not_asked_for_the_models_of_another_host() -> Result<()> {
    use screen::{Catalog, Command, Update};
    // A daemon from before it could: it would answer with its own models,
    // whatever host the call names.
    let (_dir, conn, calls) = fixture(true, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => {
                json!({"self": {"id": "a", "name": "mac"}, "hosts": [{"id": "b", "name": "studio"}]})
            }
            Some("thread_host") if call["params"]["threadId"] == "here" => json!("a"),
            Some("thread_host") => json!("b"),
            Some("models") => json!({"models": offered(), "errors": []}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let listed = |worker: &mut screen::Worker, thread: &str| -> Result<Catalog> {
        worker.obey(Command::Models(thread.into()))?;
        news.iter()
            .find_map(|update| match update {
                Update::Models { catalog, .. } => Some(catalog),
                _ => None,
            })
            .context("the models")
    };
    // A thread on the daemon's own host is its to answer for.
    assert!(matches!(listed(&mut worker, "here")?, Catalog::Listed(models) if models.len() == 3));
    // One on a host it is linked to is not, until it is updated.
    let elsewhere = listed(&mut worker, "there")?;
    assert!(
        matches!(&elsewhere, Catalog::Failed(why) if why.contains("cannot list the models of another host")),
        "{elsewhere:?}"
    );
    assert_eq!(made(&calls, |call| call["method"] == "models").len(), 1);
    Ok(())
}

#[test]
fn a_pasted_picture_goes_with_the_next_message_as_a_link_and_a_file() -> Result<()> {
    use screen::{Command, Update};
    let (updates, news) = std::sync::mpsc::channel();
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match call["request"].as_str() {
            Some("save_attachment") => json!({
                "path": format!("/data/attachments/{}", text(&call["name"])),
                "name": call["name"],
                "mediaType": call["mediaType"],
            }),
            // Where the thread runs, as a daemon names it: its host's id.
            _ if call["method"] == "thread_host" => json!("here"),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.clipboard = || Ok(b"PNG bytes".to_vec());
    let dropped = tempfile::Builder::new().suffix(" notes.txt").tempfile()?;
    std::fs::write(dropped.path(), "notes")?;
    let mut app = screen::App::new("t".into(), false);
    // Ctrl-V asks for the clipboard's picture; a dropped file's path, as a
    // terminal types it, is that file, shown as its mark at once but read
    // and kept only as the message is sent; other pasted text is text.
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut commands = Vec::new();
    commands.extend(typed_on(&mut app, "Look at "));
    commands.extend(app.key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)));
    commands.extend(app.paste(&dropped.path().to_string_lossy().replace(' ', "\\ ")));
    commands.extend(app.paste("and this"));
    assert_eq!(
        commands,
        [Command::Attach {
            thread: "t".into(),
            starts: false,
            draft: 0,
            file: None,
        }]
    );
    let name = dropped
        .path()
        .file_name()
        .context("the file's name")?
        .to_string_lossy()
        .into_owned();
    let shown = screen_of(&app, 120, 12)?;
    assert!(shown.contains("[File #1]"), "{shown}");
    assert!(
        shown.contains(&format!("{name} will be attached when you send")),
        "{shown}"
    );
    // The picture is kept at once, as the window keeps one; the file is not.
    for command in commands {
        worker.obey(command)?;
    }
    for update in news.try_iter() {
        assert!(matches!(update, Update::Attached { .. }), "{update:?}");
        app.apply(update);
    }
    let saved = made(&calls, |call| call["request"] == "save_attachment");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["mediaType"], "image/png");
    assert_eq!(
        saved[0]["bytesBase64"],
        river_pilot_core::host_exec::encode(b"PNG bytes")
    );
    // Each file stands in what is typed as a numbered mark.
    let shown = screen_of(&app, 120, 12)?;
    assert!(shown.contains("[File #1] and this[Image #2]"), "{shown}");
    // Enter reads the file and asks for it to be kept; the message waits
    // in the box until it is.
    let kept = typed_on(&mut app, "\n");
    assert_eq!(
        kept,
        [Command::KeepLater {
            thread: "t".into(),
            starts: false,
            draft: 0,
            files: vec![("[File #1]".into(), name.clone(), b"notes".to_vec())],
        }]
    );
    assert!(app.sending().is_none());
    // The message was taken as Enter was pressed: the box is free.
    let shown = screen_of(&app, 120, 12)?;
    assert!(
        shown.contains("Sending the message with its file"),
        "{shown}"
    );
    assert!(!shown.contains("❯ Look at"), "{shown}");
    for command in kept {
        worker.obey(command)?;
    }
    for update in news.try_iter() {
        app.apply(update);
    }
    let saved = made(&calls, |call| call["request"] == "save_attachment");
    assert_eq!(saved[1]["mediaType"], "text/plain");
    assert_eq!(
        saved[1]["bytesBase64"],
        river_pilot_core::host_exec::encode(b"notes")
    );
    let picture = json!({"path": "/data/attachments/pasted.png", "name": "pasted.png", "mediaType": "image/png"});
    let notes = json!({"path": format!("/data/attachments/{name}"), "name": name, "mediaType": "text/plain"});
    let sent: Vec<Command> = app.sending().into_iter().collect();
    assert_eq!(
        sent,
        [Command::Send {
            thread: "t".into(),
            message: format!(
                "Look at [{name}](</data/attachments/{name}>) and this[pasted.png](</data/attachments/pasted.png>)"
            ),
            attachments: vec![notes, picture.clone()],
            starts: false
        }]
    );
    for command in sent {
        worker.obey(command)?;
    }
    let action = &made(&calls, |call| call["action"]["action"] == "send")[0]["action"];
    assert_eq!(action["attachments"][1], picture);
    // A file kept for a thread left since is not this message's, and
    // neither is one kept for the message sent before this one.
    for (thread, draft) in [("elsewhere", 1), ("t", 0)] {
        app.apply(Update::Attached {
            thread: thread.into(),
            draft,
            file: Some(picture.clone()),
            mark: None,
        });
        assert!(!screen_of(&app, 120, 12)?.contains("[Image #"));
    }
    // A file whose mark was deleted stays out of the message.
    app.apply(Update::Attached {
        thread: "t".into(),
        draft: 1,
        file: Some(picture),
        mark: None,
    });
    assert!(screen_of(&app, 120, 12)?.contains("[Image #3]"));
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(
        typed_on(&mut app, "Never mind\n"),
        [Command::Send {
            thread: "t".into(),
            message: "Never mind".into(),
            attachments: Vec::new(),
            starts: false
        }]
    );
    Ok(())
}

#[test]
fn a_file_is_kept_on_the_host_the_daemon_says_its_thread_runs_on() -> Result<()> {
    use screen::Command;
    // The sidebar was not read since the thread was chosen: the daemon is
    // asked where the thread runs.
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("thread_host")) => json!("host-b"),
            (Some("save_attachment"), _) => {
                json!({"path": "/data/attachments/pasted.png", "name": call["name"], "mediaType": call["mediaType"]})
            }
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, _news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.clipboard = || Ok(b"PNG bytes".to_vec());
    worker.obey(Command::Attach {
        thread: "t".into(),
        starts: false,
        draft: 0,
        file: None,
    })?;
    let saved = made(&calls, |call| call["request"] == "save_attachment");
    assert_eq!(saved[0]["host"], "host-b");
    assert_eq!(
        made(&calls, |call| call["method"] == "thread_host")[0]["params"]["threadId"],
        "t"
    );
    Ok(())
}

/// A daemon that did not answer is not taken for one from before
/// `waiting`: the call is made again, and what waits in a thread a request
/// went to shows when the daemon is back.
#[test]
fn the_screen_asks_what_waits_again_after_a_daemon_that_did_not_answer() -> Result<()> {
    use screen::{Command, Update};
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = asked.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "waiting"},
            ]}),
            // The connection is lost before the first answer.
            (_, Some("waiting"))
                if counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 =>
            {
                return None;
            }
            (_, Some("waiting")) => json!({"question": null, "approval": {
                "id": "approval-1", "threadId": "peer", "kind": "approval", "state": "pending", "text": "Push",
            }}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::Select("a".into()))?;
    let lost = worker.look().expect_err("the daemon did not answer");
    assert!(lost.is::<Unavailable>(), "{lost:#}");
    std::thread::sleep(chat::LOOK);
    worker.look()?;
    assert!(
        news.try_iter()
            .any(|update| matches!(update, Update::Hold { hold: Some(_), .. }))
    );
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 2);
    Ok(())
}

/// Esc at an approval a thread asks for in work handed to it stops that
/// thread too, first: a stop of only the thread talked with would leave it
/// waiting.
#[test]
fn esc_at_what_another_thread_asks_stops_that_thread_and_the_one_talked_with() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::Command;
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "waiting"},
            ]}),
            (_, Some("waiting")) => json!({"question": null, "approval": {
                "id": "approval-1", "threadId": "peer", "kind": "approval", "state": "pending", "text": "Push",
            }}),
            (_, Some("request_status")) => {
                json!({"state": "completed", "question": null, "approval": {
                    "id": "approval-1", "threadId": "peer", "kind": "approval", "state": "pending", "text": "Push",
                }})
            }
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::Select("a".into()))?;
    worker.look()?;
    let mut app = screen::App::new("a".into(), false);
    for update in news.try_iter() {
        app.apply(update);
    }
    let stop = app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(stop, Some(Command::Stop(vec!["peer".into(), "a".into()])));
    worker.obey(stop.context("a stop")?)?;
    let stopped: Vec<Value> = made(&calls, |call| call["action"]["action"] == "stop")
        .iter()
        .map(|call| call["action"]["id"].clone())
        .collect();
    assert_eq!(stopped, [json!("peer"), json!("a")]);
    // The approval holds nothing now, though it still waits: what is
    // typed is a message to the thread talked with, not a choice.
    worker.look()?;
    for update in news.try_iter() {
        app.apply(update);
    }
    let sent = typed_on(&mut app, "1\n");
    assert_eq!(
        sent,
        [Command::Send {
            thread: "a".into(),
            message: "1".into(),
            starts: false,
            attachments: vec![]
        }]
    );
    // The message sends the work on, so the approval is asked again.
    for command in sent {
        worker.obey(command)?;
    }
    worker.look()?;
    for update in news.try_iter() {
        app.apply(update);
    }
    assert_eq!(
        typed_on(&mut app, "2\n"),
        [Command::Approve {
            thread: "peer".into(),
            id: "approval-1".into(),
            allow: false
        }]
    );
    Ok(())
}

#[test]
fn a_reply_further_back_than_what_opening_shows_is_still_printed_for_its_request() -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    // While the chat is away, the first thread settles its request with
    // `The answer` and then says a dozen things more, so the answer is not
    // among the messages opening shows.
    let finish = Arc::new(AtomicBool::new(false));
    let done = finish.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        let done = done.load(Relaxed);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "idle"},
                {"id": "b", "title": "Second", "host": "h", "status": "idle"},
            ]}),
            (_, Some("request_status")) if done => {
                json!({"state": "completed", "outcome": "replied", "reply": "The answer", "replyId": "answer"})
            }
            (_, Some("request_status")) => json!({"state": "running"}),
            (Some("transcript_page"), _) if done && call["threadId"] == "a" => {
                let mut items = vec![
                    json!({"seq": 5, "id": "answer", "kind": "assistant", "state": "complete", "text": "The answer"}),
                ];
                items.extend((6..18).map(|seq| json!({"seq": seq, "id": format!("later-{seq}"), "kind": "assistant", "state": "complete", "text": format!("Later {seq}")})));
                json!({"items": items, "before": null})
            }
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "a")?;
    typing.write_all(b"Go\n/thread Second\n")?;
    until("the chat is on the other thread", || {
        printed.text().contains("Second  (")
    });
    finish.store(true, Relaxed);
    typing.write_all(b"/thread First\n")?;
    drop(typing);
    chat.join().expect("the chat thread")?;
    let printed = printed.text();
    assert!(printed.contains("Later 17"), "{printed}");
    assert_eq!(printed.matches("The answer").count(), 1, "{printed}");
    Ok(())
}

#[test]
fn words_the_thread_said_before_are_not_taken_for_a_reply_an_older_daemon_settles() -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    // The daemon names no item for the reply. The thread said `Done`
    // before; the request left unsettled says `Done` again, later.
    let step = Arc::new(AtomicUsize::new(0));
    let stage = step.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        let step = stage.load(Relaxed);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "idle"},
                {"id": "b", "title": "Second", "host": "h", "status": "idle"},
            ]}),
            (_, Some("request_status")) if step > 0 => {
                json!({"state": "completed", "outcome": "replied", "reply": "Done"})
            }
            (_, Some("request_status")) => json!({"state": "running"}),
            (Some("transcript_page"), _) if call["threadId"] == "a" => {
                let mut items = vec![
                    json!({"seq": 1, "id": "old", "kind": "assistant", "state": "complete", "text": "Done"}),
                ];
                if step > 1 {
                    items.push(json!({"seq": 9, "id": "new", "kind": "assistant", "state": "complete", "text": "Done"}));
                }
                json!({"items": items, "before": null})
            }
            (Some("transcript_page"), _) => json!({"items": [], "before": null}),
            _ => json!(null),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "a")?;
    typing.write_all(b"Go\n/thread Second\n")?;
    until("the chat is on the other thread", || {
        printed.text().contains("Second  (")
    });
    // Back on the first thread, whose old `Done` is shown again; then
    // the request settles, and only then does its reply reach the
    // transcript.
    typing.write_all(b"/thread First\n")?;
    // The chat prints the thread's line first and reads its transcript
    // after: it is back once the old `Done` is printed a second time.
    until("the chat is back and shows the old reply again", || {
        let printed = printed.text();
        printed.matches("First  (").count() == 2 && printed.matches("Done").count() == 2
    });
    let before = printed.text().matches("Done").count();
    step.store(1, Relaxed);
    drop(typing);
    step.store(2, Relaxed);
    chat.join().expect("the chat thread")?;
    let printed = printed.text();
    assert_eq!(printed.matches("Done").count(), before + 1, "{printed}");
    Ok(())
}

/// A file for a thread whose start failed goes to the host the next try
/// makes the thread on, not to this one, where the thread could not read
/// it.
#[test]
fn a_file_for_a_thread_that_failed_to_start_is_kept_on_the_host_it_will_start_on() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::{Command, Update};
    let made_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_dir, conn, calls) = fixture(false, move |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => {
                json!({"self": {"id": "here"}, "hosts": [{"id": "far", "name": "far"}]})
            }
            // The first start fails; the next one makes the thread.
            (Some("workflow"), _) if !made_once.swap(true, std::sync::atomic::Ordering::SeqCst) => {
                json!({"refuse": "No default folder on far"})
            }
            (_, Some("thread_host")) => json!({"refuse": "No such thread"}),
            (Some("save_attachment"), _) => {
                json!({"path": "/data/attachments/pasted.png", "name": call["name"], "mediaType": call["mediaType"]})
            }
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let place = Place {
        host: Some("far".into()),
        ..anywhere()
    };
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, place, updates);
    worker.clipboard = || Ok(b"PNG bytes".to_vec());
    let mut app = screen::App::new(String::new(), false);
    let first = typed_on(&mut app, "Hello\n");
    for command in first {
        assert!(worker.obey(command).is_err(), "the start fails");
    }
    // The picture is pasted for the thread that is not made yet.
    let pasted = app
        .key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .context("a paste")?;
    assert!(
        matches!(&pasted, Command::Attach { starts: true, .. }),
        "{pasted:?}"
    );
    worker.obey(pasted)?;
    let saved = made(&calls, |call| call["request"] == "save_attachment");
    assert_eq!(saved[0]["host"], "far");
    for update in news.try_iter() {
        app.apply(update);
    }
    // The next message tries the start again, with the file.
    let again = typed_on(&mut app, " see\n");
    assert!(
        matches!(&again[..], [Command::Send { starts: true, attachments, .. }] if attachments.len() == 1),
        "{again:?}"
    );
    for command in again {
        worker.obey(command)?;
    }
    let created = made(&calls, |call| call["request"] == "workflow");
    assert_eq!(created.len(), 2);
    assert_eq!(created[1]["input"]["host"], "far");
    // A thread that is made, on a host the daemon cannot name: an error,
    // not a file kept here.
    let lost = worker.obey(Command::Attach {
        thread: "t".into(),
        starts: false,
        draft: 0,
        file: None,
    });
    assert!(lost.is_err());
    assert_eq!(
        made(&calls, |call| call["request"] == "save_attachment").len(),
        1
    );
    // The screen is told that no file is kept.
    assert!(
        news.try_iter()
            .all(|update| !matches!(update, Update::Attached { file: Some(_), .. }))
    );
    Ok(())
}

/// Enter before a file is kept does not send the message without it: the
/// message waits, and goes with the file once its mark shows. A file that
/// could not be kept is waited for no longer.
#[test]
fn a_message_waits_for_a_file_that_is_still_being_kept() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::{Command, Update};
    let mut app = screen::App::new("t".into(), false);
    typed_on(&mut app, "Look");
    let paste =
        |app: &mut screen::App| app.key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
    assert!(matches!(paste(&mut app), Some(Command::Attach { .. })));
    // The worker has not answered yet.
    assert!(typed_on(&mut app, "\n").is_empty());
    assert!(screen_of(&app, 100, 12)?.contains("still being kept"));
    app.apply(Update::Attached {
        thread: "t".into(),
        draft: 0,
        file: Some(
            json!({"path": "/data/pasted.png", "name": "pasted.png", "mediaType": "image/png"}),
        ),
        mark: None,
    });
    let sent = typed_on(&mut app, "\n");
    assert!(
        matches!(&sent[..], [Command::Send { message, attachments, .. }]
            if message.contains("Look") && message.contains("pasted.png") && attachments.len() == 1),
        "{sent:?}"
    );
    // A file that is not kept: the message goes without it.
    typed_on(&mut app, "More");
    assert!(matches!(paste(&mut app), Some(Command::Attach { .. })));
    assert!(typed_on(&mut app, "\n").is_empty());
    app.apply(Update::Attached {
        thread: "t".into(),
        draft: 1,
        file: None,
        mark: None,
    });
    let sent = typed_on(&mut app, "\n");
    assert!(
        matches!(&sent[..], [Command::Send { message, attachments, .. }]
            if message == "More" && attachments.is_empty()),
        "{sent:?}"
    );
    // The worker tells the screen of a file it could not keep.
    let (_dir, conn, _) = fixture(false, |call| {
        Some(match call["request"].as_str() {
            Some("save_attachment") => json!({"refuse": "No room"}),
            _ => json!("host-a"),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.clipboard = || Ok(b"PNG bytes".to_vec());
    let failed = worker.obey(Command::Attach {
        thread: "t".into(),
        starts: false,
        draft: 2,
        file: None,
    });
    assert!(failed.is_err());
    assert!(news.try_iter().any(|update| matches!(
        update,
        Update::Attached {
            draft: 2,
            file: None,
            ..
        }
    )));
    Ok(())
}

/// The arrows move the cursor in what is typed, by a character and by a
/// word, Home and End to the ends of its line; what is typed and deleted
/// is at the cursor, which the screen shows where it is.
#[test]
fn what_is_typed_is_edited_at_a_cursor_the_arrows_move() -> Result<()> {
    use ratatui::backend::Backend;
    use screen::Command;
    let mut app = screen::App::new("t".into(), false);
    let sent = |app: &mut screen::App, keys: &str| -> String {
        match &typed_on(app, keys)[..] {
            [Command::Send { message, .. }] => message.clone(),
            other => panic!("{keys:?}: {other:?}"),
        }
    };
    // A letter put in, one before the cursor deleted, one after it too.
    assert_eq!(sent(&mut app, "helo←l\n"), "hello");
    assert_eq!(sent(&mut app, "Xhello!←←⌫⌦\n"), "Xhel!");
    // The ends of the line, and of the line the cursor is in.
    assert_eq!(sent(&mut app, "middle⇤start ⇥ end\n"), "start middle end");
    assert_eq!(sent(&mut app, "one⏎two←←←←←⇤1: ⇥.↓\n"), "1: one.\ntwo");
    // By a word, of any width; past the ends nothing moves.
    assert_eq!(
        sent(&mut app, "ein zwei 日本⇐⇐⇐⇐und ⇒⇒⇒⇒→!\n"),
        "und ein zwei 日本!"
    );
    assert_eq!(sent(&mut app, "ab←←←←c→→→→→d\n"), "cabd");
    // The cursor shows where it is, a wide character counted as two.
    typed_on(&mut app, "日本 go←←");
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12))?;
    terminal.draw(|frame| app.draw(frame))?;
    let at = terminal.backend_mut().get_cursor_position()?;
    let shown = screen_of(&app, 60, 12)?;
    let (row, line) = shown
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains('❯') && line.ends_with("go"))
        .context("the line typed")?;
    let prompt: usize = line[..line.find('❯').context("the prompt")?]
        .chars()
        .count();
    assert_eq!(
        (at.x as usize, at.y as usize),
        (prompt + 2 + 5, row),
        "{shown}"
    );
    // A line longer than the box shows the part the cursor is in.
    let mut app = screen::App::new("t".into(), false);
    typed_on(&mut app, &format!("START {} END⇤", "x".repeat(200)));
    let shown = screen_of(&app, 60, 12)?;
    assert!(
        shown.contains("❯ START xxx") && !shown.contains("END"),
        "{shown}"
    );
    typed_on(&mut app, "⇥");
    let shown = screen_of(&app, 60, 12)?;
    assert!(
        shown.contains("xxx END") && !shown.contains("START"),
        "{shown}"
    );
    Ok(())
}

/// A line above and below what is typed, and above and below each message
/// of the user in the conversation, set them apart from the replies.
#[test]
fn lines_set_what_the_user_types_and_wrote_apart_from_the_replies() -> Result<()> {
    let mut app = screen::App::new("t".into(), false);
    app.apply(screen::Update::Opened {
        thread: "t".into(),
        items: vec![
            json!({"seq": 1, "kind": "user", "state": "complete", "text": "Fix the build"}),
            json!({"seq": 2, "kind": "assistant", "state": "complete", "text": "Done"}),
        ],
    });
    typed_on(&mut app, "next");
    let shown = screen_of(&app, 160, 14)?;
    let rows: Vec<&str> = shown
        .lines()
        .map(|line| line.split('│').next_back().unwrap_or_default())
        .collect();
    let ruled = |row: &str| !row.is_empty() && row.chars().all(|drawn| drawn == '─');
    // The line below what is typed says how text is copied.
    let below = |row: &str| row.contains("Select and copy:") && row.ends_with('─');
    let wrote = rows
        .iter()
        .position(|row| *row == "> Fix the build")
        .context("the user's message")?;
    assert!(ruled(rows[wrote - 1]) && ruled(rows[wrote + 1]), "{shown}");
    assert_eq!(rows[wrote + 3], "Done", "{shown}");
    let typed = rows
        .iter()
        .position(|row| *row == "❯ next")
        .context("what is typed")?;
    assert!(
        rows[typed - 1].contains("Enter sends")
            && rows[typed + 1].is_empty()
            && below(rows[typed + 2]),
        "{shown}"
    );
    Ok(())
}

/// Ctrl-T starts a thread on a machine chosen from this one and those
/// linked to it; Ctrl-N starts one where the command was started for.
#[test]
fn a_new_thread_starts_on_the_machine_chosen_for_it() -> Result<()> {
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({
                "self": {"id": "id-here", "name": "laptop"},
                "hosts": [{"id": "id-vm", "name": "vm-dev", "state": "connected"}],
                "config": {"hosts": [{"name": "vm-dev", "workspace": "/home/dev/code", "command": []}]},
            }),
            (_, Some("models")) => json!({"models": [{"id": "some-model"}]}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    // What is typed, obeyed by the worker, with what it says back shown.
    let mut turn = |app: &mut screen::App, keys: &str| -> Result<Vec<String>> {
        let mut given = Vec::new();
        for command in typed_on(app, keys) {
            given.push(format!("{command:?}"));
            worker.obey(command)?;
        }
        for update in news.try_iter() {
            app.apply(update);
        }
        Ok(given)
    };
    let mut app = screen::App::new("t".into(), false);
    assert_eq!(turn(&mut app, "⊗")?, ["Hosts"]);
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("New thread on which machine?")
            && shown.contains("> laptop (this machine)")
            && shown.contains("  vm-dev (connected)"),
        "{shown}"
    );
    // Esc leaves the thread talked with as it is.
    assert!(turn(&mut app, "↓⎋")?.is_empty());
    assert!(!screen_of(&app, 100, 12)?.contains("which machine"));
    // The linked machine: the thread asks for its model next, and the
    // first message starts it there.
    turn(&mut app, "⊗")?;
    assert_eq!(turn(&mut app, "↓↓\n")?, [r#"New(Some("id-vm"))"#]);
    assert!(screen_of(&app, 100, 12)?.contains("Model for the new thread"));
    turn(&mut app, "⎋")?;
    assert!(screen_of(&app, 100, 12)?.contains("New thread on vm-dev"));
    turn(&mut app, "Hello\n")?;
    let created = made(&calls, |call| call["request"] == "workflow");
    assert_eq!(created.len(), 1);
    // The machine goes by its id: two may have one name.
    assert_eq!(created[0]["input"]["host"], "id-vm");
    // In the folder the link names for that machine, as the command
    // names none.
    assert_eq!(created[0]["input"]["cwd"], "/home/dev/code");
    // This machine, by its id; and Ctrl-N, where the command was started
    // for, which names no host here.
    turn(&mut app, "⊗")?;
    assert_eq!(turn(&mut app, "\n")?, [r#"New(Some("id-here"))"#]);
    turn(&mut app, "⎋Hello\n")?;
    turn(&mut app, "⊗")?;
    assert_eq!(turn(&mut app, "↓\n⊕")?[1], "New(None)");
    let shown = screen_of(&app, 100, 12)?;
    turn(&mut app, "⎋")?;
    assert!(!screen_of(&app, 100, 12)?.contains("on vm-dev"), "{shown}");
    turn(&mut app, "Hello\n")?;
    let created = made(&calls, |call| call["request"] == "workflow");
    assert_eq!(created.len(), 3);
    assert!(created[1]["input"]["host"].is_null() && created[2]["input"]["host"].is_null());
    assert!(created[1]["input"]["cwd"].is_null() && created[2]["input"]["cwd"].is_null());
    Ok(())
}

/// A daemon from before it could list the models of a host linked to it
/// over ssh: that host is asked itself, and its models show. Its answer
/// for its own models is never taken for that host's.
#[test]
fn the_models_of_a_host_an_older_daemon_links_over_ssh_are_asked_of_that_host() -> Result<()> {
    use screen::Catalog;
    let (_dir, mac, asked_of_mac) = fixture(true, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({
                "self": {"id": "a", "name": "mac"},
                "hosts": [{"id": "b", "name": "studio"}, {"id": "c", "name": "second"}],
                "config": {"hosts": [
                    {"name": "studio", "command": []},
                    {"name": "second", "command": ["river-pilot-daemon", "attach"]},
                ]},
            }),
            Some("thread_host") => json!("b"),
            Some("models") => json!({"models": offered(), "errors": []}),
            _ => json!(null),
        })
    })?;
    let (_dir, studio, asked_of_studio) = fixture(true, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({"self": {"id": "b", "name": "studio"}, "hosts": []}),
            Some("models") => json!({"models": [{"id": "only-on-studio"}], "errors": []}),
            _ => json!(null),
        })
    })?;
    let (mac_target, studio_target) = (mac.target.clone(), studio.target.clone());
    let reached = Arc::new(Mutex::new(Vec::new()));
    let reach = |reached: &Arc<Mutex<Vec<String>>>| {
        let (reached, target) = (reached.clone(), studio_target.clone());
        move |host: &str| {
            reached.lock().push(host.to_owned());
            Some(Conn::new(target))
        }
    };
    // A new thread there, by name or by id, and a thread that runs there.
    for params in [
        json!({"host": "studio"}),
        json!({"host": "b"}),
        json!({"threadId": "t"}),
    ] {
        let listed = screen::offered(
            Conn::new(mac_target.clone()),
            params.clone(),
            reach(&reached),
        );
        assert!(
            matches!(&listed, Catalog::Listed(models) if models.len() == 1 && models[0]["id"] == "only-on-studio"),
            "{params}: {listed:?}"
        );
    }
    assert_eq!(*reached.lock(), ["studio", "studio", "studio"]);
    assert_eq!(
        made(&asked_of_studio, |call| call["method"] == "models").len(),
        3
    );
    // A host linked by a command of its own has no ssh destination.
    let listed = screen::offered(
        Conn::new(mac_target.clone()),
        json!({"host": "second"}),
        reach(&reached),
    );
    assert!(
        matches!(&listed, Catalog::Failed(why) if why.contains("update it")),
        "{listed:?}"
    );
    assert_eq!(reached.lock().len(), 3);
    // What ssh reaches by the name must be the host linked by it: here
    // it is another machine, whose models are not taken for that host's.
    let (_dir, other, asked_of_other) = fixture(true, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({"self": {"id": "z", "name": "studio"}, "hosts": []}),
            Some("models") => json!({"models": [{"id": "of-another"}], "errors": []}),
            _ => json!(null),
        })
    })?;
    let other_target = other.target.clone();
    let listed = screen::offered(
        Conn::new(mac_target.clone()),
        json!({"host": "studio"}),
        |_| Some(Conn::new(other_target)),
    );
    assert!(
        matches!(&listed, Catalog::Failed(why) if why.contains("another machine")),
        "{listed:?}"
    );
    assert!(made(&asked_of_other, |call| call["method"] == "models").is_empty());
    // Where there is no way to the host itself, the daemon's age is said.
    let listed = screen::offered(Conn::new(mac_target), json!({"host": "studio"}), |_| None);
    assert!(
        matches!(&listed, Catalog::Failed(why) if why.contains("update it")),
        "{listed:?}"
    );
    assert!(made(&asked_of_mac, |call| call["method"] == "models").is_empty());
    Ok(())
}

/// The socket of a shared ssh connection goes only in a folder short
/// enough for it: a Mac's temporary folder is too long, and ssh ends when
/// it cannot make the socket.
#[test]
fn the_folder_of_a_shared_ssh_connection_is_short_enough_for_its_socket() -> Result<()> {
    let folder = tempfile::tempdir_in("/tmp")?;
    assert!(super::conn::short_enough(folder.path()));
    let long = folder.path().join("x".repeat(60));
    std::fs::create_dir(&long)?;
    assert!(!super::conn::short_enough(&long));
    // The whole path of the socket fits the least a system takes.
    let socket = format!(
        "{}/river-pilot-ssh-{}.{}",
        "f".repeat(super::conn::CONTROL_FOLDER),
        "c".repeat(40),
        "t".repeat(16)
    );
    assert!(socket.len() < 104, "{}", socket.len());
    Ok(())
}

/// The machines are read when they are asked for, each by its id: two of
/// one name both show, told apart; a target that cannot be asked is said,
/// with the others still to choose; and the choice goes when another
/// thread is chosen.
#[test]
fn the_machines_show_by_id_with_the_targets_that_could_not_be_asked() -> Result<()> {
    let linked = Arc::new(Mutex::new(json!([
        {"id": "11111111-aaaa", "name": "dev", "state": "connected"},
        {"id": "22222222-bbbb", "name": "dev", "state": "connected"},
        {"name": "far", "state": "connecting"},
    ])));
    let now = linked.clone();
    let (_dir, conn, calls) = fixture(false, move |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => {
                json!({"self": {"id": "id-here", "name": "laptop"}, "hosts": now.lock().clone()})
            }
            Some("state") => json!({"threads": [{"id": "t", "title": "Main", "status": "idle"}]}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    // A target no daemon answers on.
    let gone = Conn::new(Target {
        name: "gone".into(),
        ssh: None,
        socket: Some(std::env::temp_dir().join(format!("no-river-pilot-{}", uuid::Uuid::new_v4()))),
    });
    let (updates, news) = std::sync::mpsc::channel();
    let river_pilot = RiverPilot {
        conns: vec![conn, gone],
    };
    let mut worker = screen::Worker::new(river_pilot, anywhere(), updates);
    let mut turn = |app: &mut screen::App, keys: &str| -> Result<Vec<String>> {
        let mut given = Vec::new();
        for command in typed_on(app, keys) {
            given.push(format!("{command:?}"));
            worker.obey(command)?;
        }
        for update in news.try_iter() {
            app.apply(update);
        }
        Ok(given)
    };
    let mut app = screen::App::new("t".into(), false);
    app.apply(screen::Update::Threads(vec![
        json!({"id": "t", "title": "Main", "status": "idle"}),
    ]));
    turn(&mut app, "⊗")?;
    let shown = screen_of(&app, 110, 14)?;
    assert!(
        shown.contains("> laptop (this machine)")
            && shown.contains("  dev 11111111 (connected)")
            && shown.contains("  dev 22222222 (connected)")
            && shown.contains("  far (connecting)")
            && shown.contains("Not read: gone:")
            && shown.contains("Ctrl-R reads the machines again."),
        "{shown}"
    );
    // The second of the two, by its id.
    assert_eq!(turn(&mut app, "↓↓\n")?, [r#"New(Some("22222222-bbbb"))"#]);
    // Read again when asked for again, and with Ctrl-R: a machine linked
    // since shows.
    *linked.lock() = json!([{"id": "33333333-cccc", "name": "new-vm", "state": "connected"}]);
    turn(&mut app, "⎋⊗")?;
    assert!(screen_of(&app, 110, 14)?.contains("  new-vm (connected)"));
    *linked.lock() = json!([{"id": "44444444-dddd", "name": "newer-vm", "state": "connected"}]);
    assert_eq!(turn(&mut app, "↻")?, ["Hosts"]);
    let shown = screen_of(&app, 110, 14)?;
    assert!(
        shown.contains("  newer-vm (connected)") && !shown.contains("new-vm ("),
        "{shown}"
    );
    assert!(made(&calls, |call| call["method"] == "hosts").len() >= 3);
    // Another thread chosen: the choice of a machine is gone with it.
    turn(&mut app, "\t")?;
    assert!(!screen_of(&app, 110, 14)?.contains("which machine"));
    Ok(())
}

/// A listing of models that ends after another machine was chosen is not
/// shown: it is of the machine left.
#[test]
fn the_models_of_a_machine_left_do_not_take_the_place_of_the_chosen_ones() -> Result<()> {
    use screen::{Catalog, Command, Update};
    let (_dir, conn, _) = fixture(false, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({"self": {"id": "id-here", "name": "laptop"}, "hosts": [
                {"id": "id-slow", "name": "slow"}, {"id": "id-fast", "name": "fast"},
            ]}),
            // The first machine answers late.
            Some("models") if call["params"]["host"] == "id-slow" => {
                std::thread::sleep(std::time::Duration::from_millis(400));
                json!({"models": [{"id": "of-slow"}], "errors": []})
            }
            Some("models") => json!({"models": [{"id": "of-fast"}], "errors": []}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::New(Some("id-slow".into())))?;
    worker.obey(Command::New(Some("id-fast".into())))?;
    std::thread::sleep(std::time::Duration::from_millis(900));
    let listed: Vec<Catalog> = news
        .try_iter()
        .filter_map(|update| match update {
            Update::Models { catalog, .. } => Some(catalog),
            _ => None,
        })
        .collect();
    assert!(
        matches!(&listed[..], [Catalog::Listed(models)] if models[0]["id"] == "of-fast"),
        "{listed:?}"
    );
    Ok(())
}

/// A reply another client started is written as it comes while the chat
/// waits for a line. What a watched thread did meanwhile does not print
/// inside that reply: it prints once the reply is whole.
#[test]
fn a_watched_threads_work_waits_for_the_end_of_a_reply_written_at_the_prompt() -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::Ordering::SeqCst;
    let phase = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let now = phase.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        let phase = now.load(SeqCst);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "t-main", "title": "Main", "status": if phase == 1 || phase == 2 { "running" } else { "idle" }, "host": "a"},
                {"id": "cccccccc-w", "title": "Worker", "status": "running", "host": "a"},
            ]}),
            (_, Some("waiting")) => json!({"question": null, "approval": null}),
            (Some("transcript_page"), _) if call["threadId"] == "cccccccc-w" => {
                let mut items = vec![
                    json!({"seq": 1, "kind": "assistant", "state": "complete", "text": "Old work"}),
                ];
                if phase > 1 {
                    items.push(json!({"seq": 2, "kind": "assistant", "state": "complete", "text": "Worker done"}));
                }
                json!({"items": items, "before": null})
            }
            // Started by another client: half of it, then all of it.
            (Some("transcript_page"), _) => match phase {
                0 => json!({"items": [], "before": null}),
                1 | 2 => json!({"items": [
                    {"seq": 1, "id": "r", "kind": "assistant", "state": "running", "text": "First part"},
                ], "before": null}),
                _ => json!({"items": [
                    {"seq": 1, "id": "r", "kind": "assistant", "state": "complete", "text": "First part and the rest"},
                ], "before": null}),
            },
            _ => json!(null),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "Main")?;
    typing.write_all(b"/watch Worker\n")?;
    until("the watch", || {
        printed.text().contains("Watching thread cccccccc")
    });
    phase.store(1, SeqCst);
    until("the start of the reply", || {
        printed.text().contains("First part")
    });
    // The worker ends its work while the reply is written. Looked at more
    // than once meanwhile, its line stays out.
    phase.store(2, SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(2300));
    assert!(
        !printed.text().contains("Worker done"),
        "{}",
        printed.text()
    );
    phase.store(3, SeqCst);
    until("the worker's line", || {
        printed.text().contains("Worker done")
    });
    let said = printed.text();
    assert!(
        said.find("and the rest") < said.find("Worker done"),
        "{said}"
    );
    drop(typing);
    assert_eq!(chat.join().expect("the chat")?, 0);
    Ok(())
}

/// A thread that was there before the chat, and is no child of the thread
/// talked with, gets a request from it: the daemon names it with what
/// waits, and the chat reports on it from then on, to its end.
#[test]
fn chat_reports_on_a_thread_a_request_of_its_thread_went_to() -> Result<()> {
    use std::sync::atomic::Ordering::SeqCst;
    let phase = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let now = phase.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        let phase = now.load(SeqCst);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "t-main", "title": "Main", "status": "idle", "host": "a"},
                {"id": "bbbbbbbb-o", "title": "Other", "host": "a",
                 "status": match phase { 0 | 1 => "idle", 2 => "running", _ => "failed" }},
                {"id": "dddddddd-u", "title": "Unrelated", "host": "a",
                 "status": if phase > 1 { "running" } else { "idle" }},
            ]}),
            // From the second phase, the other thread does a request of
            // the main one.
            (_, Some("waiting")) => json!({
                "question": null, "approval": null,
                "threads": if phase > 0 { json!(["t-main", "bbbbbbbb-o"]) } else { json!(["t-main"]) },
            }),
            (Some("transcript_page"), _) => json!({"items": [
                {"seq": 1, "id": "u", "kind": "user", "state": "complete", "text": "Hello"},
            ], "before": null}),
            _ => json!(null),
        })
    })?;
    let (typing, printed, chat) = chatting(conn, "Main")?;
    until("the prompt", || printed.text().contains("> "));
    for next in 1..=3 {
        std::thread::sleep(std::time::Duration::from_millis(1300));
        phase.store(next, SeqCst);
    }
    until("its failure", || {
        printed.text().contains("thread bbbbbbbb is failed")
    });
    let said = printed.text();
    assert!(said.contains("thread bbbbbbbb is running"), "{said}");
    assert!(!said.contains("dddddddd"), "{said}");
    drop(typing);
    assert_eq!(chat.join().expect("the chat")?, 0);
    Ok(())
}

/// A request of the thread talked with that begins and ends between two
/// looks, in a thread the chat does not report on: its end is said from
/// the request. One that was settled before the chat looked is not news.
#[test]
fn chat_says_the_end_of_a_request_that_settled_between_two_looks() -> Result<()> {
    use std::sync::atomic::Ordering::SeqCst;
    let phase = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let now = phase.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        let phase = now.load(SeqCst);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            // The other threads rest all the while, and none does work of
            // the main one when it is looked at.
            (_, Some("state")) => json!({"threads": [
                {"id": "t-main", "title": "Main", "status": "idle", "host": "a"},
                {"id": "bbbbbbbb-o", "title": "Other", "status": "idle", "host": "a"},
                {"id": "dddddddd-u", "title": "Before", "status": "idle", "host": "a"},
            ]}),
            (_, Some("waiting")) => {
                let mut requests = vec![
                    json!({"id": "old", "thread": "dddddddd-u", "state": "completed", "outcome": "replied"}),
                ];
                if phase > 0 {
                    requests.push(json!({"id": "new", "thread": "bbbbbbbb-o", "state": "completed", "outcome": "failed"}));
                }
                json!({"question": null, "approval": null, "threads": ["t-main"], "requests": requests})
            }
            (Some("transcript_page"), _) => json!({"items": [
                {"seq": 1, "id": "u", "kind": "user", "state": "complete", "text": "Hello"},
            ], "before": null}),
            _ => json!(null),
        })
    })?;
    let (typing, printed, chat) = chatting(conn, "Main")?;
    // It settles as soon as the chat has opened the thread, before the
    // chat looks at the other threads for the first time.
    until("the thread opened", || printed.text().contains("Main  ("));
    phase.store(1, SeqCst);
    until("the end of the request", || {
        printed
            .text()
            .contains("thread bbbbbbbb ended a request: failed: Other")
    });
    std::thread::sleep(std::time::Duration::from_millis(2300));
    let said = printed.text();
    assert_eq!(said.matches("thread bbbbbbbb").count(), 1, "{said}");
    assert!(!said.contains("dddddddd"), "{said}");
    drop(typing);
    assert_eq!(chat.join().expect("the chat")?, 0);
    Ok(())
}

/// A request that settles while another thread is talked with is said
/// when the chat is back on the thread that sent it.
#[test]
fn chat_says_a_request_that_settled_while_another_thread_was_talked_with() -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::Ordering::SeqCst;
    let phase = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let now = phase.clone();
    let (_dir, conn, _) = fixture(false, move |call| {
        let phase = now.load(SeqCst);
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "t-main", "title": "Main", "status": "idle", "host": "a"},
                {"id": "bbbbbbbb-o", "title": "Other", "status": "idle", "host": "a"},
                {"id": "eeeeeeee-s", "title": "Second", "status": "idle", "host": "a"},
            ]}),
            (_, Some("waiting")) if call["params"]["threadId"] == "t-main" => {
                let requests = match phase {
                    0 => json!([]),
                    _ => {
                        json!([{"id": "new", "thread": "bbbbbbbb-o", "state": "completed", "outcome": "replied"}])
                    }
                };
                json!({"question": null, "approval": null, "threads": ["t-main"], "requests": requests})
            }
            (_, Some("waiting")) => {
                json!({"question": null, "approval": null, "threads": [], "requests": []})
            }
            (Some("transcript_page"), _) => json!({"items": [
                {"seq": 1, "id": "u", "kind": "user", "state": "complete", "text": "Hello"},
            ], "before": null}),
            _ => json!(null),
        })
    })?;
    let (mut typing, printed, chat) = chatting(conn, "Main")?;
    until("the thread opened", || printed.text().contains("Main  ("));
    typing.write_all(b"/thread Second\n")?;
    until("the other thread", || printed.text().contains("Second  ("));
    // It settles while the chat is on the second thread.
    phase.store(1, SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(1300));
    assert!(
        !printed.text().contains("answered a request"),
        "{}",
        printed.text()
    );
    typing.write_all(b"/thread Main\n")?;
    until("the end of the request", || {
        printed
            .text()
            .contains("thread bbbbbbbb answered a request: Other")
    });
    drop(typing);
    assert_eq!(chat.join().expect("the chat")?, 0);
    Ok(())
}

#[test]
fn the_full_screen_leaves_when_its_worker_ends() -> Result<()> {
    let (updates, news) = std::sync::mpsc::channel();
    let mut app = screen::App::new(String::new(), false);
    updates.send(screen::Update::Threads(vec![
        json!({"id": "a", "title": "First", "status": "idle"}),
    ]))?;
    // While the worker runs, its updates are applied and the screen goes on.
    screen::take_news(&news, &mut app)?;
    assert!(screen_of(&app, 60, 8)?.contains("First"));
    // A worker that ended while the screen runs (a panic in it) ends the
    // chat, after the updates it sent first.
    updates.send(screen::Update::Threads(vec![
        json!({"id": "b", "title": "Second", "status": "idle"}),
    ]))?;
    drop(updates);
    let error = screen::take_news(&news, &mut app).unwrap_err();
    assert_eq!(format!("{error:#}"), "the chat's worker ended");
    assert!(screen_of(&app, 60, 8)?.contains("Second"));
    Ok(())
}

#[test]
fn a_panic_on_the_full_screen_still_turns_bracketed_paste_off() {
    let mut out = Vec::new();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _restore = screen::Restore {
            out: &mut out,
            screen: false,
        };
        panic!("drawing the screen failed");
    }));
    assert!(panicked.is_err());
    // `DisableBracketedPaste`, which ratatui's own panic hook does not send.
    assert!(
        String::from_utf8_lossy(&out).contains("\x1b[?2004l"),
        "{out:?}"
    );
}

/// Models asked for before another machine was chosen, and told after:
/// the screen does not take them for the machine chosen since.
#[test]
fn the_screen_takes_models_only_for_the_machine_chosen_now() -> Result<()> {
    use screen::{Catalog, Update};
    let mut app = screen::App::new("t".into(), false);
    typed_on(&mut app, "⊗");
    app.apply(Update::Hosts {
        rows: vec![
            json!({"shown": "laptop (this machine)", "name": "laptop", "host": "id-here", "here": true}),
            json!({"shown": "vm-dev (connected)", "name": "vm-dev", "host": "id-vm", "here": false}),
        ],
        failed: Vec::new(),
    });
    typed_on(&mut app, "↓\n");
    let of = |host: Option<&str>, model: &str| Update::Models {
        thread: String::new(),
        host: host.map(str::to_owned),
        catalog: Catalog::Listed(vec![json!({"id": model})]),
    };
    // Late ones: of the machine the command was started for, and of this
    // machine, which was chosen before.
    app.apply(of(None, "of-the-default"));
    app.apply(of(Some("id-here"), "of-the-laptop"));
    assert!(screen_of(&app, 100, 12)?.contains("Reading the models"));
    app.apply(of(Some("id-vm"), "of-the-vm"));
    assert!(screen_of(&app, 100, 12)?.contains("> of-the-vm"));
    // Ctrl-N: where the command was started for again.
    typed_on(&mut app, "⊕");
    app.apply(of(Some("id-vm"), "of-the-vm"));
    assert!(screen_of(&app, 100, 12)?.contains("Reading the models"));
    app.apply(of(None, "of-the-default"));
    assert!(screen_of(&app, 100, 12)?.contains("> of-the-default"));
    Ok(())
}

/// A short line of the user's own: `/alias c check` makes `/c` send the
/// message check, in the screen and in the line chat, and keeps it for
/// the next chat. The chat's own lines keep their names.
#[test]
fn a_short_line_of_the_users_own_sends_the_message_it_stands_for() -> Result<()> {
    use screen::Command;
    let folder = tempfile::tempdir()?;
    let kept = folder.path().join("config/chat-aliases.toml");
    let mut app = screen::App::new("t".into(), false);
    app.aliases = alias::Aliases::at(kept.clone())?;
    // Every chat has `/c`, which sends check; another is a message of
    // its own until it is made.
    assert!(typed_on(&mut app, "/alias\n").is_empty());
    assert!(screen_of(&app, 100, 12)?.contains("/c  check  (built in)"));
    let sent = |app: &mut screen::App, keys: &str| -> Vec<String> {
        typed_on(app, keys)
            .into_iter()
            .map(|command| match command {
                Command::Send { message, .. } => message,
                other => format!("{other:?}"),
            })
            .collect()
    };
    assert_eq!(sent(&mut app, "/c\n"), ["check"]);
    assert_eq!(sent(&mut app, "/c again\n"), ["check again"]);
    assert_eq!(sent(&mut app, "/q\n"), ["/q"]);
    assert!(sent(&mut app, "/alias c check the status of the PRs\n").is_empty());
    assert!(screen_of(&app, 100, 12)?.contains("/c now sends: check the status of the PRs"));
    assert_eq!(sent(&mut app, "/c\n"), ["check the status of the PRs"]);
    assert_eq!(
        sent(&mut app, "/c and fix them\n"),
        ["check the status of the PRs and fix them"]
    );
    // The chat's own lines stay, and a name is plain.
    for refused in [
        "/alias stop no\n",
        "/alias exit no\n",
        "/alias a/b no\n",
        "/alias d\n",
    ] {
        assert!(sent(&mut app, refused).is_empty(), "{refused}");
    }
    assert!(sent(&mut app, "/alias\n").is_empty());
    let shown = screen_of(&app, 100, 12)?;
    assert!(
        shown.contains("/c  check the status of the PRs") && !shown.contains("/d"),
        "{shown}"
    );
    assert!(typed_on(&mut app, "/exit\n").is_empty());
    assert!(app.quit, "/exit is still the chat's own line");
    // The next chat has it, the line chat too; dropped, it is a message of
    // its own again.
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match call["method"].as_str() {
            Some("request_status") => json!({"state": "completed", "reply": "Done"}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let mut printed = Vec::new();
    chat::chat(
        &mut river_pilot,
        Some("11111111-1111-4111-8111-111111111111".into()),
        &anywhere(),
        alias::Aliases::at(kept.clone())?,
        "/c\n/alias\n/unalias c\n/c\n".as_bytes(),
        &mut printed,
    )?;
    let printed = String::from_utf8(printed)?;
    assert!(
        printed.contains("/c  check the status of the PRs")
            && printed.contains("/c sends its built-in message again: check"),
        "{printed}"
    );
    let prompts: Vec<Value> = made(&calls, |call| call["action"]["action"] == "send")
        .iter()
        .map(|call| call["action"]["prompt"].clone())
        .collect();
    // Dropped, the user's own gives way to the built-in one.
    assert_eq!(
        prompts,
        [json!("check the status of the PRs"), json!("check")]
    );
    assert_eq!(
        alias::Aliases::at(kept)?.expand("/c").as_deref(),
        Some("check")
    );
    Ok(())
}

/// The short lines are a file of their own, which leaves the window's
/// `chat.toml` as it is; and two chats that each make one keep both, as
/// each change is made to what is kept then.
#[test]
fn short_lines_keep_out_of_the_windows_file_and_two_chats_keep_each_others() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let windows = folder.path().join("chat.toml");
    std::fs::write(&windows, "fontSize = 15.0\n")?;
    let kept = folder.path().join("chat-aliases.toml");
    // Two chats open before either makes a short line.
    let mut first = alias::Aliases::at(kept.clone())?;
    let mut second = alias::Aliases::at(kept.clone())?;
    let said = |aliases: &mut alias::Aliases, line: &str| aliases.command(line).unwrap_or_default();
    assert!(said(&mut first, "/alias s summarize").contains("now sends"));
    assert!(said(&mut second, "/alias r review it").contains("now sends"));
    let now = alias::Aliases::at(kept.clone())?;
    assert_eq!(now.expand("/s").as_deref(), Some("summarize"));
    assert_eq!(now.expand("/r").as_deref(), Some("review it"));
    // One dropped in the one chat stays dropped when the other makes
    // another.
    assert!(said(&mut first, "/unalias r").contains("of its own again"));
    assert!(said(&mut second, "/alias t test it").contains("now sends"));
    let now = alias::Aliases::at(kept)?;
    assert!(now.expand("/r").is_none());
    assert_eq!(now.expand("/t").as_deref(), Some("test it"));
    assert_eq!(std::fs::read_to_string(&windows)?, "fontSize = 15.0\n");
    // Nothing is left beside them but the lock.
    let mut files: Vec<String> = std::fs::read_dir(folder.path())?
        .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
        .collect();
    files.sort();
    assert_eq!(
        files,
        ["chat-aliases.toml", "chat-aliases.toml.lock", "chat.toml"]
    );
    Ok(())
}

/// `/exit` leaves the chat and changes nothing: in the screen, in the
/// line chat, and where a question or an approval asks for an answer,
/// which is then not given.
#[test]
fn exit_leaves_the_chat_and_the_threads_as_they_are() -> Result<()> {
    let mut app = screen::App::new("t".into(), false);
    assert!(typed_on(&mut app, "/exit\n").is_empty());
    assert!(app.quit);
    for hold in ["none", "question", "approval"] {
        let (_dir, conn, calls) = fixture(false, move |call| {
            Some(match (call["request"].as_str(), call["method"].as_str()) {
                (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
                (_, Some("state")) => {
                    json!({"threads": [{"id": "t", "title": "Main", "status": "idle", "host": "a"}]})
                }
                (_, Some("request_status")) if hold == "question" => {
                    json!({"state": "running", "question": {
                        "id": "batch", "threadId": "t",
                        "request": {"questions": [{"id": "q", "question": "Which?", "options": ["A", "B"]}]},
                    }})
                }
                (_, Some("request_status")) if hold == "approval" => {
                    json!({"state": "running", "approval": {
                        "id": "approval-1", "threadId": "t", "text": "Push",
                    }})
                }
                (_, Some("request_status")) => json!({"state": "completed", "outcome": "replied"}),
                _ => json!({"items": [], "before": null}),
            })
        })?;
        let mut river_pilot = RiverPilot { conns: vec![conn] };
        // At the prompt, or where the answer is asked: what is typed
        // after it is never read.
        let typed = if hold == "none" {
            "/exit\nnever sent\n"
        } else {
            "Go\n/exit\nnever sent\n"
        };
        chatted(&mut river_pilot, Some("t"), typed)?;
        let sent: Vec<Value> = made(&calls, |call| call["action"]["action"] == "send")
            .iter()
            .map(|call| call["action"]["prompt"].clone())
            .collect();
        assert_eq!(sent.len(), usize::from(hold != "none"), "{hold}: {sent:?}");
        let others = made(&calls, |call| {
            call["request"] == "act" && call["action"]["action"] != "send"
        });
        assert!(others.is_empty(), "{hold}: {others:?}");
        assert!(made(&calls, |call| call["operation"] == "answer_question").is_empty());
    }
    Ok(())
}

/// While a question or an approval asks for an answer, no file is taken:
/// not from Ctrl-V, not from a dropped path, and not one asked for before
/// the question came. A mark already typed is not sent as the answer.
#[test]
fn a_file_is_not_taken_for_an_answer_to_a_question() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::{Command, Update};
    let dropped = tempfile::NamedTempFile::new()?;
    let question = |app: &mut screen::App| -> Result<()> {
        let (_dir, conn, _) = fixture(false, |call| {
            Some(match (call["request"].as_str(), call["method"].as_str()) {
                (_, Some("hosts")) => json!({"self": {"id": "h"}}),
                (_, Some("state")) => json!({"threads": [
                    {"id": "t", "title": "Main", "host": "h", "status": "waiting"},
                ]}),
                (_, Some("waiting")) => json!({"approval": null, "question": {
                    "id": "batch", "threadId": "t",
                    "request": {"questions": [{"id": "q", "question": "Which?", "options": ["A", "B"]}]},
                }}),
                _ => json!({"items": [], "before": null}),
            })
        })?;
        let (updates, news) = std::sync::mpsc::channel();
        let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
        worker.obey(Command::Select("t".into()))?;
        worker.look()?;
        for update in news.try_iter() {
            app.apply(update);
        }
        Ok(())
    };
    let paste =
        |app: &mut screen::App| app.key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
    let picture = || Update::Attached {
        thread: "t".into(),
        draft: 0,
        file: Some(
            json!({"path": "/data/pasted.png", "name": "pasted.png", "mediaType": "image/png"}),
        ),
        mark: None,
    };
    // At the question: neither a picture nor a dropped file is asked for.
    let mut app = screen::App::new("t".into(), false);
    question(&mut app)?;
    assert!(paste(&mut app).is_none());
    assert!(app.paste(&dropped.path().to_string_lossy()).is_none());
    assert!(screen_of(&app, 100, 14)?.contains("A file goes with a message"));
    assert!(matches!(
        &typed_on(&mut app, "1\n")[..],
        [Command::Answer { .. }]
    ));
    // Asked for before the question came, kept after: no mark is typed.
    let mut app = screen::App::new("t".into(), false);
    assert!(matches!(paste(&mut app), Some(Command::Attach { .. })));
    question(&mut app)?;
    app.apply(picture());
    assert!(!screen_of(&app, 100, 14)?.contains("[Image #1]"));
    assert!(matches!(
        &typed_on(&mut app, "1\n")[..],
        [Command::Answer { .. }]
    ));
    // Kept before the question came: its mark is typed, and is no answer.
    let mut app = screen::App::new("t".into(), false);
    assert!(matches!(paste(&mut app), Some(Command::Attach { .. })));
    app.apply(picture());
    question(&mut app)?;
    assert!(typed_on(&mut app, "\n").is_empty());
    assert!(screen_of(&app, 100, 14)?.contains("A file's mark is no answer"));
    Ok(())
}

/// Two linked hosts of one name: the settings name a folder by the name,
/// so the thread on either starts with no folder from them, rather than
/// with the folder of the other.
#[test]
fn a_thread_on_one_of_two_hosts_of_one_name_takes_no_folder_from_the_settings() -> Result<()> {
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({
                "self": {"id": "id-here", "name": "laptop"},
                "hosts": [
                    {"id": "11111111-aaaa", "name": "dev"},
                    {"id": "22222222-bbbb", "name": "dev"},
                    {"id": "33333333-cccc", "name": "solo"},
                    // It linked itself to this daemon, under the name of
                    // a link of this daemon's that is not made yet.
                    {"id": "44444444-dddd", "name": "later", "inbound": true},
                ],
                "config": {"hosts": [
                    {"name": "dev", "workspace": "/home/one/code", "command": []},
                    {"name": "solo", "workspace": "/home/solo/code", "command": []},
                    {"name": "later", "workspace": "/home/later/code", "command": []},
                ]},
            }),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    for host in ["22222222-bbbb", "33333333-cccc", "44444444-dddd"] {
        let place = Place {
            host: Some(host.into()),
            ..anywhere()
        };
        place.create(&mut river_pilot, &uuid::Uuid::new_v4().to_string(), "Hello")?;
    }
    let created = made(&calls, |call| call["request"] == "workflow");
    assert_eq!(created[0]["input"]["host"], "22222222-bbbb");
    assert!(created[0]["input"]["cwd"].is_null(), "{}", created[0]);
    assert_eq!(created[1]["input"]["cwd"], "/home/solo/code");
    // The folder of the link not made yet is not that host's.
    assert!(created[2]["input"]["cwd"].is_null(), "{}", created[2]);
    Ok(())
}

/// A short line whose message has the words of a line of the chat's own
/// sends those words: `/x` for `/stop` stops nothing, and `/q` for `/exit`
/// does not leave. So it is at the prompt, while the thread works, where
/// a question asks for an answer, and in the screen.
#[test]
fn a_short_line_for_the_words_of_a_command_sends_them_and_runs_no_command() -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::Ordering::Relaxed;
    let prompts = |calls: &Calls| -> Vec<Value> {
        made(calls, |call| call["action"]["action"] == "send")
            .iter()
            .map(|call| call["action"]["prompt"].clone())
            .collect()
    };
    let stops = |calls: &Calls| made(calls, |call| call["action"]["action"] == "stop").len();
    // At the prompt, and then while the thread works.
    let finish = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_dir, conn, calls) = long_turn(finish.clone())?;
    let (mut typing, printed, chat) = chatting(conn, "Long work")?;
    typing.write_all(b"/alias x /stop\n/alias q /exit\n")?;
    until("the short lines", || {
        printed.text().matches("now sends").count() == 2
    });
    typing.write_all(b"/x\n")?;
    until("the first message", || prompts(&calls).len() == 1);
    typing.write_all(b"/q\n")?;
    until("the second message", || prompts(&calls).len() == 2);
    finish.store(true, Relaxed);
    until("the reply", || printed.text().contains("A is done"));
    assert_eq!(prompts(&calls), [json!("/stop"), json!("/exit")]);
    assert_eq!(stops(&calls), 0);
    drop(typing);
    assert_eq!(chat.join().expect("the chat")?, 0);
    // Where a question asks for an answer: the words are the answer.
    let answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (_dir, conn, calls) = fixture(false, move |call| {
        if call["operation"] == "answer_question" {
            answered.store(true, Relaxed);
        }
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "a", "name": "mac"}}),
            (_, Some("state")) => {
                json!({"threads": [{"id": "t", "title": "Main", "status": "idle", "host": "a"}]})
            }
            (_, Some("request_status")) if answered.load(Relaxed) => {
                json!({"state": "completed", "outcome": "replied"})
            }
            (_, Some("request_status")) => json!({"state": "running", "question": {
                "id": "batch", "threadId": "t",
                "request": {"questions": [{"id": "q", "question": "What now?"}]},
            }}),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    chatted(&mut river_pilot, Some("t"), "/alias x /stop\nGo\n/x\n")?;
    let answers = made(&calls, |call| call["operation"] == "answer_question");
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["input"]["answers"]["q"]["text"], "/stop");
    assert_eq!(stops(&calls), 0);
    // The screen: the words go as a message, and the chat stays.
    let mut app = screen::App::new("t".into(), false);
    assert!(typed_on(&mut app, "/alias q /exit\n").is_empty());
    let sent = typed_on(&mut app, "/q\n");
    assert!(
        matches!(&sent[..], [screen::Command::Send { message, .. }] if message == "/exit"),
        "{sent:?}"
    );
    assert!(!app.quit);
    Ok(())
}

/// A file dropped on the terminal is typed as its path, quoted or with
/// the characters a shell takes for its own escaped: a space, a
/// parenthesis, a quote. Each form names the file, which is attached.
#[test]
fn a_dropped_file_is_found_by_its_path_as_a_shell_would_read_it() -> Result<()> {
    use screen::Command;
    let folder = tempfile::tempdir()?;
    let file = folder.path().join("shot (1) of 'it' & \"more\".png");
    std::fs::write(&file, b"PNG bytes")?;
    let plain = file.to_string_lossy().into_owned();
    // Each character of a shell's own escaped, as a terminal does.
    let escaped: String = plain
        .chars()
        .flat_map(|typed| match typed {
            ' ' | '(' | ')' | '\'' | '"' | '&' => vec!['\\', typed],
            typed => vec![typed],
        })
        .collect();
    let single = format!("'{}'", plain.replace('\'', "'\\''"));
    let double = format!("\"{}\"", plain.replace('"', "\\\""));
    // Each form is that file: its mark shows, and the message sent reads
    // it, under its own name.
    for typed in [&escaped, &single, &double] {
        let mut app = screen::App::new("t".into(), false);
        assert!(app.paste(typed).is_none(), "{typed}");
        assert!(screen_of(&app, 100, 12)?.contains("[Image #1]"), "{typed}");
        let sent = typed_on(&mut app, "\n");
        assert!(
            matches!(&sent[..], [Command::KeepLater { files, .. }]
                if files.len() == 1 && files[0].1 == "shot (1) of 'it' & \"more\".png" && files[0].2 == b"PNG bytes"),
            "{typed}: {sent:?}"
        );
    }
    // Text that names no file is text.
    let mut app = screen::App::new("t".into(), false);
    assert!(app.paste("it's (not) a file").is_none());
    assert!(screen_of(&app, 100, 12)?.contains("it's (not) a file"));
    Ok(())
}

/// The picture is read when Ctrl-V is pressed, not when the worker is
/// free: another picture copied meanwhile is not the one kept. And a
/// file's name with brackets in it makes a link the window reads.
#[test]
fn a_paste_keeps_what_the_clipboard_held_at_the_key_and_links_it_as_the_window_does() -> Result<()>
{
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::{Command, Update};
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("thread_host")) => json!("host-a"),
            (Some("save_attachment"), _) => {
                json!({"path": "/data/attachments/kept", "name": call["name"], "mediaType": call["mediaType"]})
            }
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let mut app = screen::App::new("t".into(), false);
    // Two pastes, each read at its key; the worker takes them later, when
    // the clipboard holds a third picture.
    let first = app
        .key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .context("a paste")?;
    let first = screen::picked(first, Ok(b"picture A".to_vec())).expect("read");
    let second = app
        .key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .context("a paste")?;
    let second = screen::picked(second, Ok(b"picture B".to_vec())).expect("read");
    assert!(matches!(&first, Command::Keep { bytes, .. } if bytes == b"picture A"));
    worker.clipboard = || Ok(b"picture C".to_vec());
    worker.obey(first)?;
    worker.obey(second)?;
    let kept: Vec<Value> = made(&calls, |call| call["request"] == "save_attachment")
        .iter()
        .map(|call| call["bytesBase64"].clone())
        .collect();
    assert_eq!(
        kept,
        [
            json!(river_pilot_core::host_exec::encode(b"picture A")),
            json!(river_pilot_core::host_exec::encode(b"picture B")),
        ]
    );
    // A clipboard with no picture: the screen is told at once, and the
    // message waits for nothing.
    let none = app
        .key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .context("a paste")?;
    let told = screen::picked(none, Err(anyhow::anyhow!("The clipboard holds no picture")))
        .expect_err("nothing to read");
    assert!(matches!(
        &told[..],
        [Update::Attached { file: None, .. }, Update::Error(_)]
    ));
    // A message is no file: it passes as it is.
    assert_eq!(
        screen::picked(Command::Select("t".into()), Ok(Vec::new())).expect("as it is"),
        Command::Select("t".into())
    );
    // The link of a file whose name has brackets and spaces in it.
    for update in news.try_iter() {
        app.apply(update);
    }
    let mut app = screen::App::new("t".into(), false);
    app.paste("x");
    let named = app
        .key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .context("a paste")?;
    assert!(matches!(named, Command::Attach { .. }));
    app.apply(Update::Attached {
        thread: "t".into(),
        draft: 0,
        file: Some(json!({"path": "/data/attachments/kept", "name": "shot [1]  of  it.png", "mediaType": "image/png"})),
        mark: None,
    });
    let sent = typed_on(&mut app, "\n");
    assert!(
        matches!(&sent[..], [Command::Send { message, .. }]
            if message.contains("[shot 1 of it.png](</data/attachments/kept>)")),
        "{sent:?}"
    );
    Ok(())
}

/// A worker on a fixture daemon that keeps each file it is given under
/// `/data/attachments/<name>`, and the screen it tells.
fn keeping_worker() -> Result<(
    tempfile::TempDir,
    screen::Worker,
    std::sync::mpsc::Receiver<screen::Update>,
    Calls,
)> {
    let (dir, conn, calls) = fixture(false, |call| {
        Some(match call["request"].as_str() {
            Some("save_attachment") => json!({
                "path": format!("/data/attachments/{}", text(&call["name"])),
                "name": call["name"],
                "mediaType": call["mediaType"],
            }),
            _ if call["method"] == "thread_host" => json!("here"),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    Ok((dir, worker, news, calls))
}

/// A file typed as its path whose mark was deleted before the message was
/// sent is never read, and nothing of it reaches the host.
#[test]
fn a_path_whose_mark_was_deleted_is_never_read_or_kept() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::Command;
    let (_dir, mut worker, _news, calls) = keeping_worker()?;
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "private")?;
    let mut app = screen::App::new("t".into(), false);
    assert!(app.paste(&dropped.path().to_string_lossy()).is_none());
    assert!(screen_of(&app, 100, 12)?.contains("[File #1]"));
    // The mark is deleted, and the file is gone too: it is never read.
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    std::fs::remove_file(dropped.path())?;
    let sent = typed_on(&mut app, "Only words\n");
    assert_eq!(
        sent,
        [Command::Send {
            thread: "t".into(),
            message: "Only words".into(),
            starts: false,
            attachments: Vec::new(),
        }]
    );
    for command in sent {
        worker.obey(command)?;
    }
    assert!(made(&calls, |call| call["request"] == "save_attachment").is_empty());
    assert_eq!(
        made(&calls, |call| call["action"]["action"] == "send").len(),
        1
    );
    Ok(())
}

/// A file typed as its path that is gone, or cannot be read, when the
/// message is sent leaves the message in the box with the reason: none of
/// it is sent.
#[test]
fn a_path_gone_before_the_message_is_sent_keeps_the_message_with_the_reason() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::Command;
    let dropped = tempfile::NamedTempFile::new()?;
    let path = dropped.path().to_owned();
    std::fs::write(&path, "notes")?;
    let mut app = screen::App::new("t".into(), false);
    assert!(app.paste(&path.to_string_lossy()).is_none());
    assert!(typed_on(&mut app, "please").is_empty());
    std::fs::remove_file(&path)?;
    assert!(typed_on(&mut app, "\n").is_empty());
    assert!(app.sending().is_none());
    let shown = screen_of(&app, 240, 14)?;
    assert!(shown.contains("[File #1] please"), "{shown}");
    assert!(
        shown.contains(&format!("reading {}", path.display())),
        "{shown}"
    );
    assert!(shown.contains("The message was not sent"), "{shown}");
    assert!(!shown.contains("will be attached when you send"), "{shown}");
    // With the mark deleted, what is typed goes.
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert!(matches!(
        &typed_on(&mut app, "please\n")[..],
        [Command::Send { message, attachments, .. }] if message == "please" && attachments.is_empty()
    ));
    Ok(())
}

/// A file larger than an attachment can be is refused by its size before
/// it is read, and a picture before it is sent: the daemon's own limit.
#[test]
fn what_is_larger_than_an_attachment_can_be_is_refused_before_it_is_read() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::Update;
    let limit = river_pilot_core::session::ATTACHMENT_LIMIT;
    let big = tempfile::NamedTempFile::new()?;
    big.as_file().set_len(limit as u64 + 1)?;
    let mut app = screen::App::new("t".into(), false);
    assert!(app.paste(&big.path().to_string_lossy()).is_none());
    assert!(typed_on(&mut app, "\n").is_empty());
    let shown = screen_of(&app, 160, 14)?;
    assert!(
        shown.contains("is larger than the 20 MiB an attachment can be"),
        "{shown}"
    );
    // One of exactly the limit is read.
    big.as_file().set_len(limit as u64)?;
    assert!(matches!(
        &typed_on(&mut app, "\n")[..],
        [screen::Command::KeepLater { files, .. }] if files[0].2.len() == limit
    ));
    // A picture: told to the screen, not kept.
    let paste = app
        .key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .context("a paste")?;
    let told = screen::picked(paste, Ok(vec![0; limit + 1])).expect_err("too large");
    assert!(
        matches!(&told[..], [Update::Attached { file: None, .. }, Update::Error(error)]
            if error.contains("20 MiB")),
        "{told:?}"
    );
    Ok(())
}

/// A file typed as a path that the host does not keep leaves its message
/// unsent and in the box.
#[test]
fn a_path_the_host_does_not_keep_leaves_the_message_unsent() -> Result<()> {
    use screen::Command;
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match call["request"].as_str() {
            Some("save_attachment") => json!({"refuse": "No room for it"}),
            _ if call["method"] == "thread_host" => json!("here"),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "notes")?;
    let mut app = screen::App::new("t".into(), false);
    app.paste(&dropped.path().to_string_lossy());
    let kept = typed_on(&mut app, "see\n");
    assert!(matches!(&kept[..], [Command::KeepLater { .. }]), "{kept:?}");
    for command in kept {
        let refused = worker.obey(command).expect_err("not kept");
        assert!(format!("{refused:#}").contains("the message was not sent"));
    }
    for update in news.try_iter() {
        app.apply(update);
    }
    assert!(app.sending().is_none());
    assert!(screen_of(&app, 120, 12)?.contains("[File #1] see"));
    assert!(made(&calls, |call| call["action"]["action"] == "send").is_empty());
    Ok(())
}

/// The pid a stand-in clipboard program wrote, once it did.
fn written_pid(file: &std::path::Path) -> Result<i32> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(pid) = std::fs::read_to_string(file)
            && let Ok(pid) = pid.trim().parse()
        {
            return Ok(pid);
        }
        ensure!(Instant::now() < deadline, "the stand-in never started");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether the process `pid` is gone, waited for a while.
fn gone(pid: i32) -> bool {
    let pid = rustix::process::Pid::from_raw(pid).expect("a pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    while rustix::process::test_kill_process(pid).is_ok() {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// A clipboard program that never answers, as one whose clipboard owner
/// hangs, and the one that would be tried after it.
fn stuck_clipboard(
    dir: &std::path::Path,
) -> impl FnOnce(&screen::Started) -> Result<Vec<u8>> + Send + use<> {
    let stuck = format!("echo $$ > {}; exec sleep 600", dir.join("pid").display());
    let next = format!("touch {}", dir.join("next").display());
    move |started| {
        let programs: [(&str, &[&str]); 2] = [("sh", &["-c", &stuck]), ("sh", &["-c", &next])];
        Ok(screen::first_output(started, &programs)?.unwrap_or_default())
    }
}

/// A read of the clipboard waits for its program with no time limit, and
/// cancelling it ends that program, by its group, and starts no other.
#[test]
fn a_cancelled_clipboard_read_ends_its_program_and_starts_no_other() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reading = screen::Reading::start(stuck_clipboard(dir.path()));
    let pid = written_pid(&dir.path().join("pid"))?;
    std::thread::sleep(Duration::from_millis(200));
    assert!(reading.done().is_none());
    reading.cancel();
    let deadline = Instant::now() + Duration::from_secs(10);
    let read = loop {
        if let Some(read) = reading.done() {
            break read;
        }
        ensure!(Instant::now() < deadline, "the read did not end");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(format!("{:#}", read.expect_err("cancelled")).contains("cancelled"));
    assert!(gone(pid), "the clipboard program {pid} still runs");
    assert!(!dir.path().join("next").exists());
    Ok(())
}

/// While a Ctrl-V's picture is read, Esc or Ctrl-C cancels the read, and
/// does nothing else: Ctrl-C does not leave the chat. What was typed
/// meanwhile takes effect after, and the chat goes on.
#[test]
fn ctrl_c_while_the_clipboard_is_read_cancels_only_the_paste() -> Result<()> {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use screen::Command;
    let dir = tempfile::tempdir()?;
    let mut app = screen::App::new("t".into(), false);
    let attach = app
        .key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .context("a paste")?;
    let mut pasting =
        screen::Pasting::new(attach, screen::Reading::start(stuck_clipboard(dir.path())));
    let pid = written_pid(&dir.path().join("pid"))?;
    let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    for typed in "Hi".chars() {
        assert!(
            pasting
                .event(key(KeyCode::Char(typed), KeyModifiers::NONE), &mut app)
                .is_none()
        );
    }
    let meanwhile = pasting
        .event(key(KeyCode::Char('c'), KeyModifiers::CONTROL), &mut app)
        .context("cancelled")?;
    assert!(!app.quit);
    assert!(gone(pid), "the clipboard program {pid} still runs");
    assert!(screen_of(&app, 120, 12)?.contains("The paste was cancelled"));
    for event in meanwhile {
        if let Event::Key(key) = event {
            assert!(app.key(key).is_none());
        }
    }
    // The message waits for no file.
    assert_eq!(
        typed_on(&mut app, "\n"),
        [Command::Send {
            thread: "t".into(),
            message: "Hi".into(),
            starts: false,
            attachments: Vec::new(),
        }]
    );
    Ok(())
}

/// A message waiting for its files goes exactly as it was entered: what is
/// typed while its files are kept is the next message, never part of it,
/// and an Enter meanwhile does not send ahead of it.
#[test]
fn a_message_waiting_for_its_files_goes_as_it_was_entered() -> Result<()> {
    use screen::{Command, Update};
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "notes")?;
    let name = dropped
        .path()
        .file_name()
        .context("a name")?
        .to_string_lossy()
        .into_owned();
    let mut app = screen::App::new("t".into(), false);
    app.paste(&dropped.path().to_string_lossy());
    let kept = typed_on(&mut app, "see this\n");
    assert!(
        matches!(&kept[..], [Command::KeepLater { draft: 0, .. }]),
        "{kept:?}"
    );
    // Typed while the file is kept: the next message.
    assert!(typed_on(&mut app, "and more").is_empty());
    assert!(app.sending().is_none());
    // Enter meanwhile sends nothing ahead of the message waiting.
    assert!(typed_on(&mut app, "\n").is_empty());
    let shown = screen_of(&app, 160, 14)?;
    assert!(shown.contains("❯ and more"), "{shown}");
    assert!(shown.contains("still being sent with its files"), "{shown}");
    app.apply(Update::Attached {
        thread: "t".into(),
        draft: 0,
        file: Some(json!({"path": format!("/data/attachments/{name}"), "name": name, "mediaType": "text/plain"})),
        mark: Some("[File #1]".into()),
    });
    assert_eq!(
        app.sending(),
        Some(Command::Send {
            thread: "t".into(),
            message: format!("[{name}](</data/attachments/{name}>) see this"),
            starts: false,
            attachments: vec![
                json!({"path": format!("/data/attachments/{name}"), "name": name, "mediaType": "text/plain"})
            ],
        })
    );
    assert!(app.sending().is_none());
    // What was typed meanwhile is still there, and goes on its own.
    assert!(screen_of(&app, 160, 14)?.contains("❯ and more"));
    assert_eq!(
        typed_on(&mut app, "\n"),
        [Command::Send {
            thread: "t".into(),
            message: "and more".into(),
            starts: false,
            attachments: Vec::new(),
        }]
    );
    Ok(())
}

/// A file of a message waiting for them that is not kept puts the message
/// back in the box as it was entered, above what was typed since, which
/// stays; nothing is sent.
#[test]
fn a_message_whose_file_is_not_kept_comes_back_above_what_was_typed_since() -> Result<()> {
    use screen::{Command, Update};
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "notes")?;
    let mut app = screen::App::new("t".into(), false);
    app.paste(&dropped.path().to_string_lossy());
    assert!(matches!(
        &typed_on(&mut app, "see\n")[..],
        [Command::KeepLater { .. }]
    ));
    assert!(typed_on(&mut app, "later").is_empty());
    app.apply(Update::Attached {
        thread: "t".into(),
        draft: 0,
        file: None,
        mark: Some("[File #1]".into()),
    });
    app.apply(Update::Error("keeping it; the message was not sent".into()));
    assert!(app.sending().is_none());
    let shown = screen_of(&app, 160, 14)?;
    assert!(shown.contains("❯ [File #1] see"), "{shown}");
    assert!(shown.contains("later"), "{shown}");
    assert!(shown.contains("the message was not sent"), "{shown}");
    // Its file is read again as it is sent again.
    assert!(matches!(
        &typed_on(&mut app, "\n")[..],
        [Command::KeepLater { files, .. }] if files.len() == 1
    ));
    Ok(())
}

/// Once the host does not keep one file of a message, the rest are not
/// sent to it: the message will not go now.
#[test]
fn after_a_file_the_host_does_not_keep_the_rest_stay_here() -> Result<()> {
    use screen::Command;
    let (_dir, conn, calls) = fixture(false, |call| {
        Some(match call["request"].as_str() {
            Some("save_attachment") => json!({"refuse": "No room for it"}),
            _ if call["method"] == "thread_host" => json!("here"),
            _ => json!({"items": [], "before": null}),
        })
    })?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    let (first, second) = (
        tempfile::NamedTempFile::new()?,
        tempfile::NamedTempFile::new()?,
    );
    std::fs::write(first.path(), "one")?;
    std::fs::write(second.path(), "two")?;
    let mut app = screen::App::new("t".into(), false);
    app.paste(&first.path().to_string_lossy());
    app.paste(&second.path().to_string_lossy());
    let kept = typed_on(&mut app, "both\n");
    assert!(matches!(&kept[..], [Command::KeepLater { files, .. }] if files.len() == 2));
    for command in kept {
        assert!(worker.obey(command).is_err());
    }
    assert_eq!(
        made(&calls, |call| call["request"] == "save_attachment").len(),
        1
    );
    // Both are answered, so the message waits for neither.
    for update in news.try_iter() {
        app.apply(update);
    }
    assert!(screen_of(&app, 160, 14)?.contains("❯ [File #1] [File #2] both"));
    Ok(())
}

/// A path that was a file when it was pasted but is a pipe when its
/// message is sent is refused, not read: a pipe would never end.
#[cfg(target_os = "linux")]
#[test]
fn a_path_that_is_no_longer_a_file_is_refused_when_the_message_is_sent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "notes")?;
    let mut app = screen::App::new("t".into(), false);
    app.paste(&path.to_string_lossy());
    std::fs::remove_file(&path)?;
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )?;
    // Something writes into the pipe once it is opened to read, so a
    // screen that read it would get it rather than wait forever.
    let writer = {
        let path = path.clone();
        std::thread::spawn(move || -> std::io::Result<()> {
            std::io::Write::write_all(&mut std::fs::File::create(path)?, b"from a pipe")
        })
    };
    let entered = typed_on(&mut app, "see\n");
    // Let the writer go, if nothing opened the pipe: open it to read, now
    // without waiting.
    let _reader = rustix::fs::open(
        &path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )?;
    writer.join().expect("the writer")?;
    assert!(entered.is_empty(), "{entered:?}");
    let shown = screen_of(&app, 200, 14)?;
    assert!(shown.contains("is not a file"), "{shown}");
    assert!(shown.contains("❯ [File #1] see"), "{shown}");
    Ok(())
}

/// Esc takes back a message waiting for its files, as when the host never
/// answers for one: it is in the box again, unsent, with its file; a file
/// kept for it after sends nothing; it can be entered again; and threads
/// can be changed once nothing waits.
#[test]
fn esc_takes_back_a_message_waiting_for_its_files() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::{Command, Update};
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "notes")?;
    let name = dropped
        .path()
        .file_name()
        .context("a name")?
        .to_string_lossy()
        .into_owned();
    let mut app = screen::App::new("t".into(), false);
    app.apply(Update::Threads(vec![
        json!({"id": "t", "title": "First", "status": "idle"}),
        json!({"id": "u", "title": "Second", "status": "idle"}),
    ]));
    app.paste(&dropped.path().to_string_lossy());
    let kept = typed_on(&mut app, "see this\n");
    assert!(
        matches!(&kept[..], [Command::KeepLater { draft: 0, .. }]),
        "{kept:?}"
    );
    assert!(screen_of(&app, 160, 14)?.contains("Esc takes it back"));
    // Esc takes it back, and stops nothing.
    let esc = || KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.key(esc()), None);
    let shown = screen_of(&app, 160, 14)?;
    assert!(shown.contains("❯ [File #1] see this"), "{shown}");
    assert!(shown.contains("It is back in the box"), "{shown}");
    // The file kept for it after is not sent with anything.
    app.apply(Update::Attached {
        thread: "t".into(),
        draft: 0,
        file: Some(json!({"path": format!("/data/attachments/{name}"), "name": name, "mediaType": "text/plain"})),
        mark: Some("[File #1]".into()),
    });
    assert!(app.sending().is_none());
    // Entered again, the file is read and kept again, for this message.
    let again = typed_on(&mut app, "\n");
    assert!(
        matches!(&again[..], [Command::KeepLater { draft: 1, files, .. }] if files.len() == 1),
        "{again:?}"
    );
    // Taken back again, the thread can be changed.
    assert_eq!(app.key(esc()), None);
    assert_eq!(typed_on(&mut app, "\t"), [Command::Select("u".into())]);
    Ok(())
}

/// A question turned down with Esc is not asked again by a message that
/// only waits for its files: that message has sent nothing on yet, so it
/// goes once its files are kept.
#[test]
fn a_message_waiting_for_its_files_is_not_held_by_what_esc_turned_down() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::{Command, Update};
    fn held(call: &Value) -> Option<Value> {
        let approval = json!({
            "id": "approval-1", "threadId": "a", "kind": "approval", "state": "pending", "text": "Push",
        });
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "waiting"},
            ]}),
            (_, Some("waiting")) => json!({"question": null, "approval": approval}),
            (_, Some("request_status")) => {
                json!({"state": "completed", "question": null, "approval": approval})
            }
            _ => json!({"items": [], "before": null}),
        })
    }
    let (_dir, conn, _calls) = fixture(false, held)?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::Select("a".into()))?;
    worker.look()?;
    let mut app = screen::App::new("a".into(), false);
    for update in news.try_iter() {
        app.apply(update);
    }
    assert!(screen_of(&app, 120, 14)?.contains("Push"));
    // Turned down.
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Some(Command::Stop(vec!["a".into()]))
    );
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "notes")?;
    let name = dropped
        .path()
        .file_name()
        .context("a name")?
        .to_string_lossy()
        .into_owned();
    app.paste(&dropped.path().to_string_lossy());
    let kept = typed_on(&mut app, "go on\n");
    assert!(
        matches!(&kept[..], [Command::KeepLater { draft: 0, .. }]),
        "{kept:?}"
    );
    // The same approval, as a worker tells it while the file is kept.
    let (_dir, conn, _calls) = fixture(false, held)?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut again = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    again.obey(Command::Select("a".into()))?;
    again.look()?;
    let mut told = false;
    for update in news.try_iter() {
        if let Update::Hold { hold: Some(_), .. } = &update {
            told = true;
            app.apply(update);
        }
    }
    assert!(told, "the worker told the approval again");
    app.apply(Update::Attached {
        thread: "a".into(),
        draft: 0,
        file: Some(json!({"path": format!("/data/attachments/{name}"), "name": name, "mediaType": "text/plain"})),
        mark: Some("[File #1]".into()),
    });
    assert_eq!(
        app.sending(),
        Some(Command::Send {
            thread: "a".into(),
            message: format!("[{name}](</data/attachments/{name}>) go on"),
            starts: false,
            attachments: vec![
                json!({"path": format!("/data/attachments/{name}"), "name": name, "mediaType": "text/plain"})
            ],
        })
    );
    Ok(())
}

/// A pipe is opened without waiting for something to write to it, and
/// refused: one swapped in for a pasted file between its check and its
/// open cannot hold the screen.
#[cfg(target_os = "linux")]
#[test]
fn a_pipe_is_opened_without_waiting_and_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("notes.txt");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )?;
    let (done, answered) = std::sync::mpsc::channel();
    {
        let path = path.clone();
        std::thread::spawn(move || {
            let _ = done.send(
                screen::opened(&path)
                    .map(drop)
                    .map_err(|error| format!("{error:#}")),
            );
        });
    }
    // Opened without waiting, it is refused at once. An open that waited
    // would never come back by itself: past this, the test lets it go by
    // opening the pipe to write, and fails.
    let answer = answered.recv_timeout(std::time::Duration::from_secs(10));
    if answer.is_err() {
        let _ = rustix::fs::open(
            &path,
            rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        );
    }
    let refused = answer
        .context("the open waited for something to write to the pipe")?
        .expect_err("a pipe is refused");
    assert!(refused.contains("is not a file"), "{refused}");
    Ok(())
}

/// Ctrl-T while the model of a new thread is chosen, and then Esc: the
/// choice of the model is there again. A thread on the machine chosen
/// last is not left with the model of the machine before.
#[test]
fn esc_at_the_machines_is_back_at_the_choice_of_the_model() -> Result<()> {
    use screen::{Command, Update};
    let mut app = screen::App::new("t".into(), false);
    let hosts = || Update::Hosts {
        rows: vec![
            json!({"shown": "laptop (this machine)", "name": "laptop", "host": "id-here", "here": true}),
            json!({"shown": "vm-dev (connected)", "name": "vm-dev", "host": "id-vm", "here": false}),
        ],
        failed: Vec::new(),
    };
    // A model for a thread on this machine, then the other machine.
    typed_on(&mut app, "⊗");
    app.apply(hosts());
    typed_on(&mut app, "\n");
    app.apply(Update::Models {
        thread: String::new(),
        host: Some("id-here".into()),
        catalog: screen::Catalog::Listed(offered()),
    });
    typed_on(&mut app, "\n\n");
    typed_on(&mut app, "⊗");
    app.apply(hosts());
    assert_eq!(
        typed_on(&mut app, "↓\n"),
        [Command::New(Some("id-vm".into()))]
    );
    assert!(screen_of(&app, 100, 12)?.contains("Model for the new thread"));
    // The machines again, and Esc: the model of that thread is still to
    // choose, and Esc there leaves it to the machine.
    typed_on(&mut app, "⊗");
    app.apply(hosts());
    assert!(typed_on(&mut app, "⎋").is_empty());
    assert!(screen_of(&app, 100, 12)?.contains("Model for the new thread"));
    assert_eq!(typed_on(&mut app, "⎋"), [Command::Model(None)]);
    Ok(())
}

/// A path pasted with the cursor inside what is typed puts its mark there,
/// as a file kept at once does; taken back while it waits for its file,
/// the message is in the box with the cursor where it was.
#[test]
fn a_pasted_paths_mark_goes_in_at_the_cursor() -> Result<()> {
    use screen::Command;
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "notes")?;
    let mut app = screen::App::new("t".into(), false);
    typed_on(&mut app, "see this←←←←");
    app.paste(&dropped.path().to_string_lossy());
    let kept = typed_on(&mut app, "\n");
    assert!(
        matches!(&kept[..], [Command::KeepLater { draft: 0, .. }]),
        "{kept:?}"
    );
    // Taken back, with something typed since and the cursor in it.
    typed_on(&mut app, "next←←←");
    assert!(typed_on(&mut app, "⎋").is_empty());
    let shown = screen_of(&app, 160, 14)?;
    assert!(shown.contains("❯ see [File #1] this"), "{shown}");
    typed_on(&mut app, "X");
    assert!(screen_of(&app, 160, 14)?.contains("┆ nXext"));
    Ok(())
}

/// While a message waits for its files, Ctrl-N and Ctrl-T start no thread
/// elsewhere: the message goes to its thread, on the machine it was
/// entered for, and the worker stays with the screen.
#[test]
fn a_new_thread_waits_for_a_message_waiting_for_its_files() -> Result<()> {
    use screen::{Command, Update};
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "notes")?;
    let mut app = screen::App::new("t".into(), false);
    app.paste(&dropped.path().to_string_lossy());
    let kept = typed_on(&mut app, "see this\n");
    assert!(
        matches!(&kept[..], [Command::KeepLater { draft: 0, .. }]),
        "{kept:?}"
    );
    assert!(typed_on(&mut app, "⊕").is_empty(), "Ctrl-N");
    assert!(typed_on(&mut app, "⊗").is_empty(), "Ctrl-T");
    // Nothing chooses a machine: what is typed is the next message.
    assert!(typed_on(&mut app, "↓\n").is_empty());
    let shown = screen_of(&app, 160, 14)?;
    assert!(shown.contains("still being sent with its files"), "{shown}");
    assert!(!shown.contains("New thread"), "{shown}");
    // Once it is taken back, both start one again.
    assert!(typed_on(&mut app, "⎋").is_empty());
    assert_eq!(typed_on(&mut app, "⊕"), [Command::New(None)]);
    app.apply(Update::Threads(Vec::new()));
    typed_on(&mut app, "⎋");
    assert_eq!(typed_on(&mut app, "⊗"), [Command::Hosts]);
    Ok(())
}

/// A host asked over ssh for its models that does not answer in time
/// (`REACH`) leaves the model to be given with `--model`.
#[test]
fn a_host_asked_itself_that_does_not_answer_in_time_leaves_the_model_to_be_given() -> Result<()> {
    use screen::Catalog;
    let (_dir, mac, _) = fixture(true, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({
                "self": {"id": "a", "name": "mac"},
                "hosts": [{"id": "b", "name": "studio"}],
                "config": {"hosts": [{"name": "studio", "command": []}]},
            }),
            _ => json!(null),
        })
    })?;
    // It answers who it is, then takes longer for its models than the
    // chat waits.
    let (_dir, studio, _) = fixture(true, |call| {
        Some(match call["method"].as_str() {
            Some("hosts") => json!({"self": {"id": "b", "name": "studio"}, "hosts": []}),
            _ => {
                std::thread::sleep(std::time::Duration::from_secs(2));
                json!({"models": [{"id": "too-late"}], "errors": []})
            }
        })
    })?;
    let target = studio.target.clone();
    let listed = screen::offered(
        Conn::new(mac.target.clone()),
        json!({"host": "studio"}),
        |_| {
            let mut direct = Conn::new(target);
            direct.deadline =
                Some(std::time::Instant::now() + std::time::Duration::from_millis(500));
            Some(direct)
        },
    );
    assert!(
        matches!(&listed, Catalog::Failed(why) if why.contains("timed out") && why.contains("--model")),
        "{listed:?}"
    );
    Ok(())
}

/// A short line that has to wait for a file is put back as it was typed:
/// Enter again sends its message, and does not take the words it stands
/// for as a line of the chat's own. So it is when the file is kept, and
/// when it could not be.
#[test]
fn a_short_line_that_waits_for_a_file_is_still_that_short_line() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::{Command, Update};
    for kept in [true, false] {
        let mut app = screen::App::new("t".into(), false);
        assert!(typed_on(&mut app, "/alias q /exit\n").is_empty());
        let paste = app.key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
        assert!(matches!(paste, Some(Command::Attach { .. })));
        // The file is not kept yet: the line waits, as it was typed.
        assert!(typed_on(&mut app, "/q\n").is_empty());
        let shown = screen_of(&app, 100, 12)?;
        assert!(
            shown.contains("❯ /q") && shown.contains("still being kept"),
            "{shown}"
        );
        assert!(!app.quit);
        app.apply(Update::Attached {
            thread: "t".into(),
            draft: 0,
            file: kept.then(|| json!({"path": "/data/attachments/kept", "name": "pasted.png", "mediaType": "image/png"})),
            mark: None,
        });
        let sent = typed_on(&mut app, "\n");
        assert!(
            matches!(&sent[..], [Command::Send { message, .. }] if message.starts_with("/exit")),
            "{kept}: {sent:?}"
        );
        assert!(!app.quit, "{kept}");
    }
    Ok(())
}

/// A short line with a file typed as its path, waiting for that file: an
/// Enter meanwhile, and Esc taking it back, put back the short line as it
/// was typed, never the words it stands for.
#[test]
fn a_short_line_waiting_for_a_pasted_file_comes_back_as_typed() -> Result<()> {
    use screen::Command;
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "notes")?;
    let mut app = screen::App::new("t".into(), false);
    assert!(typed_on(&mut app, "/alias q look at this\n").is_empty());
    typed_on(&mut app, "/q ");
    app.paste(&dropped.path().to_string_lossy());
    let kept = typed_on(&mut app, "\n");
    assert!(matches!(&kept[..], [Command::KeepLater { .. }]), "{kept:?}");
    // A second short line while it waits stays as typed.
    assert!(typed_on(&mut app, "/q again\n").is_empty());
    let shown = screen_of(&app, 160, 14)?;
    assert!(shown.contains("❯ /q again"), "{shown}");
    assert!(!shown.contains("look at this again"), "{shown}");
    // Taken back, the waiting one is the short line as typed.
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert!(typed_on(&mut app, "⎋").is_empty());
    let shown = screen_of(&app, 160, 14)?;
    assert!(shown.contains("❯ /q [File #1]"), "{shown}");
    assert!(!shown.contains("look at this"), "{shown}");
    Ok(())
}

/// A `chat-aliases.toml` that cannot be read does not stop the chat: the
/// built-in short lines work, the chat says why once, and the file is left
/// as it is, a change being refused with the reason until it reads.
#[test]
fn short_lines_that_cannot_be_read_leave_the_chat_to_start() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let kept = folder.path().join("chat-aliases.toml");
    let broken = "[aliases]\nq = \"ship\"\nunknown = 1\n[more]\n";
    std::fs::write(&kept, broken)?;
    let mut aliases = alias::Aliases::read_or_say(kept.clone());
    let trouble = aliases.trouble().context("why they were not read")?;
    assert!(trouble.contains("chat-aliases.toml"), "{trouble}");
    assert!(aliases.trouble().is_none(), "said once");
    assert_eq!(aliases.expand("/c").as_deref(), Some("check"));
    assert_eq!(aliases.expand("/q"), None);
    let said = aliases.command("/alias z zip").context("an answer")?;
    assert!(said.contains("chat-aliases.toml"), "{said}");
    assert_eq!(std::fs::read_to_string(&kept)?, broken, "left as it is");
    // The full screen says why until a line is entered, past the thread
    // opening.
    let mut app = screen::App::new("t".into(), false);
    app.use_aliases(alias::Aliases::read_or_say(kept.clone()));
    app.apply(screen::Update::Opened {
        thread: "t".into(),
        items: Vec::new(),
    });
    let shown = screen_of(&app, 200, 14)?;
    assert!(
        shown.contains("Only the built-in short lines work"),
        "{shown}"
    );
    assert!(!typed_on(&mut app, "/c\n").is_empty(), "/c still works");
    let shown = screen_of(&app, 200, 14)?;
    assert!(
        !shown.contains("Only the built-in short lines work"),
        "{shown}"
    );
    // The line chat says it before anything else, and goes on.
    let (_dir, conn, _calls) = fixture(false, |_| Some(json!({"items": [], "before": null})))?;
    let mut printed = Vec::new();
    chat::chat(
        &mut RiverPilot { conns: vec![conn] },
        None,
        &anywhere(),
        alias::Aliases::read_or_say(kept),
        "".as_bytes(),
        &mut printed,
    )?;
    let printed = String::from_utf8(printed)?;
    assert!(
        printed.starts_with("river_pilot: ")
            && printed.contains("Only the built-in short lines work"),
        "{printed}"
    );
    Ok(())
}

/// `/unalias` of a short line that is not the user's writes nothing; and
/// one another chat removed is gone from this chat too.
#[test]
fn unalias_of_nothing_writes_nothing() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let kept = folder.path().join("chat-aliases.toml");
    let mut aliases = alias::Aliases::at(kept.clone())?;
    for line in ["/unalias", "/unalias q", "/unalias c"] {
        assert!(aliases.command(line).is_some(), "{line}");
    }
    assert_eq!(std::fs::read_dir(folder.path())?.count(), 0);
    // Another chat makes /x, this one reads it, the other removes it.
    let mut other = alias::Aliases::at(kept.clone())?;
    other.command("/alias x look").context("an answer")?;
    let mut this = alias::Aliases::at(kept)?;
    assert_eq!(this.expand("/x").as_deref(), Some("look"));
    other.command("/unalias x").context("an answer")?;
    let said = this.command("/unalias x").context("an answer")?;
    assert!(said.contains("No short line /x"), "{said}");
    assert_eq!(this.expand("/x"), None, "gone from this chat too");
    Ok(())
}

/// Esc at a question while a message waits for its files stops the turn,
/// and the message comes back to the box: kept files send nothing on.
#[test]
fn esc_at_a_question_takes_back_a_waiting_message_too() -> Result<()> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use screen::{Command, Update};
    fn held(call: &Value) -> Option<Value> {
        let approval = json!({
            "id": "approval-1", "threadId": "a", "kind": "approval", "state": "pending", "text": "Push",
        });
        Some(match (call["request"].as_str(), call["method"].as_str()) {
            (_, Some("hosts")) => json!({"self": {"id": "h"}}),
            (_, Some("state")) => json!({"threads": [
                {"id": "a", "title": "First", "host": "h", "status": "waiting"},
            ]}),
            (_, Some("waiting")) => json!({"question": null, "approval": approval}),
            (_, Some("request_status")) => {
                json!({"state": "completed", "question": null, "approval": approval})
            }
            _ => json!({"items": [], "before": null}),
        })
    }
    let dropped = tempfile::NamedTempFile::new()?;
    std::fs::write(dropped.path(), "notes")?;
    let name = dropped
        .path()
        .file_name()
        .context("a name")?
        .to_string_lossy()
        .into_owned();
    let mut app = screen::App::new("a".into(), false);
    app.paste(&dropped.path().to_string_lossy());
    let kept = typed_on(&mut app, "go on\n");
    assert!(
        matches!(&kept[..], [Command::KeepLater { draft: 0, .. }]),
        "{kept:?}"
    );
    // The approval comes while the file is kept.
    let (_dir, conn, _calls) = fixture(false, held)?;
    let (updates, news) = std::sync::mpsc::channel();
    let mut worker = screen::Worker::new(RiverPilot { conns: vec![conn] }, anywhere(), updates);
    worker.obey(Command::Select("a".into()))?;
    worker.look()?;
    for update in news.try_iter() {
        if let Update::Hold { hold: Some(_), .. } = &update {
            app.apply(update);
        }
    }
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Some(Command::Stop(vec!["a".into()]))
    );
    app.apply(Update::Attached {
        thread: "a".into(),
        draft: 0,
        file: Some(json!({"path": format!("/data/attachments/{name}"), "name": name, "mediaType": "text/plain"})),
        mark: Some("[File #1]".into()),
    });
    assert!(app.sending().is_none(), "the stopped work is not sent on");
    let shown = screen_of(&app, 160, 14)?;
    assert!(shown.contains("❯ [File #1] go on"), "{shown}");
    Ok(())
}

#[test]
fn thread_new_with_flag_rejects_pre_flags_daemon_before_create_or_send() -> Result<()> {
    let (_dir, conn, calls) = fixture_with(Peer::MultiWithoutFlags, |_call| Some(json!({})))?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let mut place = anywhere();
    place.flags = vec!["private".into()];
    let command = ThreadCommand::New {
        message: "top secret prompt".into(),
        place,
        key: Key { key: None },
        wait: Wait {
            wait: false,
            timeout: 10,
        },
    };
    let err = thread(&mut river_pilot, command, &Out { json: false }).unwrap_err();
    assert!(
        format!("{err:#}").contains("does not support thread flags"),
        "expected update error, got: {err:#}"
    );
    assert!(
        calls.lock().is_empty(),
        "must not send create or send to a pre-flags daemon: {:?}",
        *calls.lock()
    );
    Ok(())
}

#[test]
fn thread_new_with_flag_rejects_missing_flag_in_create_reply_before_send() -> Result<()> {
    let (_dir, conn, calls) = fixture_with(Peer::Multi, |call| {
        if call["operation"] == "create" {
            Some(json!({"id": call["threadId"], "title": "t"}))
        } else {
            Some(json!({}))
        }
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let mut place = anywhere();
    place.flags = vec!["private".into()];
    let command = ThreadCommand::New {
        message: "top secret prompt".into(),
        place,
        key: Key { key: None },
        wait: Wait {
            wait: false,
            timeout: 10,
        },
    };
    let err = thread(&mut river_pilot, command, &Out { json: false }).unwrap_err();
    assert!(
        format!("{err:#}").contains("without requested flag"),
        "expected missing flag error, got: {err:#}"
    );
    let recorded = calls.lock();
    assert_eq!(recorded.len(), 1, "only create should run: {recorded:?}");
    assert_eq!(recorded[0]["operation"], "create");
    assert!(
        !recorded
            .iter()
            .any(|call| call["action"]["action"] == "send"),
        "must never send sensitive prompt when requested flag is absent: {recorded:?}"
    );
    Ok(())
}

#[test]
fn thread_new_with_flag_rejects_pre_flags_linked_host_before_create_or_send() -> Result<()> {
    let (_dir, conn, calls) = fixture_with(Peer::Multi, |call| {
        if call["method"] == "hosts" {
            Some(json!({
                "self": {"id": "local", "name": "local"},
                "hosts": [{
                    "id": "peer-old",
                    "name": "old-vm",
                    "daemon": {"capabilities": ["hosts"]}
                }]
            }))
        } else {
            Some(json!({}))
        }
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let mut place = anywhere();
    place.host = Some("old-vm".into());
    place.flags = vec!["private".into()];
    let command = ThreadCommand::New {
        message: "top secret prompt".into(),
        place,
        key: Key { key: None },
        wait: Wait {
            wait: false,
            timeout: 10,
        },
    };
    let err = thread(&mut river_pilot, command, &Out { json: false }).unwrap_err();
    assert!(
        format!("{err:#}").contains("does not support thread flags"),
        "expected linked-host update error, got: {err:#}"
    );
    let recorded = calls.lock();
    assert!(
        !recorded.iter().any(|call| call["operation"] == "create"),
        "must not send create to pre-flags linked host: {recorded:?}"
    );
    assert!(
        !recorded
            .iter()
            .any(|call| call["action"]["action"] == "send"),
        "must not send prompt to pre-flags linked host: {recorded:?}"
    );
    Ok(())
}

#[test]
fn thread_new_with_flag_succeeds_when_daemon_confirms_flag() -> Result<()> {
    let (_dir, conn, calls) = fixture_with(Peer::Multi, |call| {
        if call["operation"] == "create" {
            Some(json!({"id": call["threadId"], "title": "t", "flags": ["private"]}))
        } else {
            Some(json!({"requestId": "req-1"}))
        }
    })?;
    let mut river_pilot = RiverPilot { conns: vec![conn] };
    let mut place = anywhere();
    place.flags = vec!["private".into()];
    let command = ThreadCommand::New {
        message: "top secret prompt".into(),
        place,
        key: Key { key: None },
        wait: Wait {
            wait: false,
            timeout: 10,
        },
    };
    let code = thread(&mut river_pilot, command, &Out { json: false })?;
    assert_eq!(code, 0);
    let recorded = calls.lock();
    assert!(
        recorded.iter().any(|call| call["operation"] == "create"),
        "create sent"
    );
    assert!(
        recorded
            .iter()
            .any(|call| call["action"]["action"] == "send"),
        "send runs once flag is confirmed"
    );
    Ok(())
}
