//! River Pilot's shared ssh options, the `READY` its remote scripts print, and the
//! command every login shell runs them by (`remote`).

use std::ffi::OsStr;

use crate::ssh::{
    DEFAULT_CONNECT_TIMEOUT, READY, SCRIPT_MARK, bridge, options, options_blocking, quote, ready,
    remote, remote_frame,
};

fn has_ssh() -> bool {
    std::process::Command::new("ssh").arg("-V").output().is_ok()
}

fn default_timeout() -> String {
    format!("ConnectTimeout={}", DEFAULT_CONNECT_TIMEOUT.as_secs())
}

/// The `ConnectTimeout` options in `options`.
fn connect_timeouts(options: &[String]) -> Vec<&str> {
    options
        .windows(2)
        .filter(|pair| {
            pair[0] == "-o" && pair[1].to_ascii_lowercase().starts_with("connecttimeout")
        })
        .map(|pair| pair[1].as_str())
        .collect()
}

/// River Pilot's `ConnectTimeout` goes only to a destination whose ssh
/// configuration sets none: a value in the configuration file, or in the
/// user's own `-o` options, applies instead, as ssh would otherwise take
/// River Pilot's command-line value over it. Both the async and blocking forms.
#[tokio::test]
async fn river_pilot_s_connect_timeout_goes_only_where_the_user_set_none() -> anyhow::Result<()> {
    if !has_ssh() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config");
    fs_err::write(
        &config,
        "Host slow.invalid\n  ConnectTimeout 45\nHost *.invalid\n  User someone\n",
    )?;
    let file = vec!["-F".to_owned(), config.display().to_string()];
    let with_option = [file.clone(), vec!["-o".into(), "ConnectTimeout=7".into()]].concat();
    for (user, destination, expected) in [
        (&file, "slow.invalid", Vec::<String>::new()),
        (&file, "other.invalid", vec![default_timeout()]),
        (&with_option, "other.invalid", Vec::new()),
    ] {
        let program = OsStr::new("ssh");
        for given in [
            options(program, user, destination).await,
            options_blocking(program, user, destination),
        ] {
            assert_eq!(&given[..3], ["-T", "-o", "BatchMode=yes"], "{given:?}");
            assert_eq!(
                connect_timeouts(&given),
                expected,
                "{destination} {user:?}: {given:?}"
            );
        }
    }
    Ok(())
}

/// An `ssh -G` that cannot run or fails leaves River Pilot's default, as before
/// River Pilot read the configuration.
#[tokio::test]
async fn an_unreadable_configuration_keeps_river_pilot_s_connect_timeout() {
    for program in ["/nonexistent/ssh", "false"] {
        let program = OsStr::new(program);
        assert_eq!(
            connect_timeouts(&options(program, &[], "box").await),
            [default_timeout()]
        );
        assert_eq!(
            connect_timeouts(&options_blocking(program, &[], "box")),
            [default_timeout()]
        );
    }
}

/// The bridge runs its script with `sh` whatever the login shell, printing
/// `READY` before anything the script prints; quotes in the script survive.
#[test]
fn the_bridge_prints_ready_before_its_script() -> anyhow::Result<()> {
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(bridge("echo 'it'\"'\"'s running'"))
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("\n{READY}\nit's running\n")
    );
    assert_eq!(quote("a'b"), r"'a'\''b'");
    Ok(())
}

/// Words a script holds, each quoted as a script quotes one (`quote`), that
/// login shells read in ways of their own: fish takes `\'` and `\\` as
/// escapes inside single quotes, csh refuses a newline in them and expands
/// `!`, and every shell has `$`, backticks and globs.
const AWKWARD: [&str; 13] = [
    "it's",
    r"back\slash",
    r"two \\ backslashes",
    r"ends in \",
    r"\'",
    "$HOME and ${HOME}",
    "!! and !$ and !x",
    "`id` and $(id)",
    "100% %s %d %%",
    "two\nlines",
    "\"double\" quotes",
    "~ * ? [a] {b,c} ; & | < > ( ) # ^",
    "tab\there",
];

/// What the login shell's environment holds for the script to see.
const PROBE: &str = "p'q\\r \\\\ $x !y `z` 100%";

/// A script with every `AWKWARD` word, the test `install::daemon_script`
/// makes for a backslash (`'\'`), what it sees of its environment and its
/// arguments, then stdin, which ssh carries to it untouched; and what it
/// prints after `READY`, given `stdin`.
fn awkward_script(stdin: &str) -> (String, String) {
    let words: Vec<String> = AWKWARD.iter().map(|word| quote(word)).collect();
    let script = format!(
        r#"ch=\\
if [ "$ch" = '\' ]; then echo 'a backslash'; fi
printf '[%s]\n' {}
printf 'probe=[%s] arguments=%s zero=%s\n' "$RIVER_PILOT_PROBE" "$#" "$0"
cat
"#,
        words.join(" ")
    );
    let mut printed = "a backslash\n".to_owned();
    for word in AWKWARD {
        printed.push_str(&format!("[{word}]\n"));
    }
    printed.push_str(&format!("probe=[{PROBE}] arguments=0 zero=sh\n{stdin}"));
    (script, printed)
}

/// sshd runs the remote command through the account's login shell,
/// `<shell> -c <command>`, whichever it is: the bridge reaches `sh` with
/// its script whole under each one installed here (fish since #558 added a
/// backslash to the link's script; csh and tcsh for any script of more
/// than one line), with the environment the session has, `$0` and no
/// arguments as before, and stdin left to the script.
#[test]
fn the_bridge_runs_its_script_whole_under_every_login_shell() -> anyhow::Result<()> {
    use std::io::Write;
    let stdin = "the link's first line\n";
    let (script, printed) = awkward_script(stdin);
    let expected = format!("\n{READY}\n{printed}");
    let command = bridge(&script);
    for (name, shell) in river_pilot_harness::fixture::login_shells()? {
        // A home of its own, so no login file of this machine's runs.
        let home = tempfile::tempdir()?;
        let mut child = std::process::Command::new(&shell)
            .arg("-c")
            .arg(&command)
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("RIVER_PILOT_PROBE", PROBE)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .expect("piped")
            .write_all(stdin.as_bytes())?;
        let output = child.wait_with_output()?;
        assert!(
            output.status.success(),
            "under {name} ({}): {output:?}",
            shell.display()
        );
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

/// The command for the login shell is `exec sh -c '<decoder>' sh
/// '<base64>'`: outside its two single-quoted words, only `exec sh -c` and
/// `sh`; inside them, printable ASCII without `'`, `\`, `!`, a backtick or a
/// newline, which every shell reads alike. The base64 is the script's,
/// after `SCRIPT_MARK`, whatever it holds.
#[test]
fn a_remote_command_holds_only_what_every_login_shell_reads_alike() -> anyhow::Result<()> {
    use base64::Engine;
    let (script, _) = awkward_script("");
    for script in [script.as_str(), "", "\u{1F6A2} ünïcode"] {
        let command = remote(script);
        assert!(
            command
                .bytes()
                .all(|byte| (b' '..=b'~').contains(&byte) && !b"\\!`".contains(&byte)),
            "{command}"
        );
        let rest = command
            .strip_prefix("exec sh -c '")
            .expect("starts with exec sh -c");
        let (decoder, rest) = rest.split_once("' sh '").expect("two quoted words");
        let encoded = rest.strip_suffix('\'').expect("ends its second word");
        assert!(
            !decoder.contains('\'') && !encoded.contains('\''),
            "{command}"
        );
        assert!(
            encoded
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte)),
            "{encoded}"
        );
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(encoded)?,
            format!("{SCRIPT_MARK}\n{script}").into_bytes()
        );
        let (before, after) = remote_frame();
        assert_eq!(command, format!("{before}{encoded}{after}"));
    }
    assert_eq!(bridge("echo hi"), remote(&ready("echo hi")));
    Ok(())
}

/// The far end decodes with whichever decoder it has, and runs only what
/// decoded to a script: an older Mac's `base64`, whose `-d` is `--debug`
/// and encodes, by its `-D`; one that refuses `-D`, as GNU's and BusyBox's
/// do, by its `-d`; `openssl` alone; and with none, it says so and exits
/// 127, as a missing command does.
#[test]
fn the_far_end_decodes_with_whichever_decoder_it_has() -> anyhow::Result<()> {
    let on_path = |name: &str| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|folder| folder.join(name))
            .find(|program| program.is_file())
    };
    let real = on_path("base64").expect("base64 is on PATH");
    let real = real.display();
    let older_mac = format!(
        "#!/bin/sh\ncase \"$1\" in -D) exec '{real}' -d;; -d) shift; exec '{real}' \"$@\";; esac\nexit 64\n"
    );
    let refuses_capital = format!(
        "#!/bin/sh\ncase \"$1\" in -d) exec '{real}' -d;; esac\necho \"base64: invalid option -- '${{1#-}}'\" >&2\nexit 1\n"
    );
    let command = remote("echo \"decoded by $0\"");
    let run = |base64: Option<&str>, openssl: bool| -> anyhow::Result<std::process::Output> {
        let bin = tempfile::tempdir()?;
        std::os::unix::fs::symlink(fs_err::canonicalize("/bin/sh")?, bin.path().join("sh"))?;
        if let Some(base64) = base64 {
            river_pilot_harness::fixture::executable(&bin.path().join("base64"), base64)?;
        }
        if openssl {
            let openssl = on_path("openssl").expect("checked");
            std::os::unix::fs::symlink(openssl, bin.path().join("openssl"))?;
        }
        Ok(std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&command)
            .env_clear()
            .env("PATH", bin.path())
            .output()?)
    };
    for base64 in [&older_mac, &refuses_capital] {
        let output = run(Some(base64), false)?;
        assert!(output.status.success(), "{base64}: {output:?}");
        assert_eq!(String::from_utf8(output.stdout)?, "decoded by sh\n");
    }
    if on_path("openssl").is_some() {
        let output = run(None, true)?;
        assert!(output.status.success(), "openssl alone: {output:?}");
        assert_eq!(String::from_utf8(output.stdout)?, "decoded by sh\n");
    } else {
        eprintln!("skipped decoding with openssl alone: openssl is not installed");
    }
    let output = run(None, false)?;
    assert_eq!(output.status.code(), Some(127), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8(output.stderr)?.contains("river-pilot: cannot decode the script here"),
        "no decoder"
    );
    Ok(())
}

#[test]
fn ssh_auth_and_host_key_classifier_matches_host_key_and_auth_errors_only() {
    let host_key_cases = [
        "Host key verification failed.",
        "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!",
        "Offending ED25519 key in /home/user/.ssh/known_hosts:12",
    ];
    let auth_cases = [
        "user@host: Permission denied (publickey,keyboard-interactive).",
        "Authentication failed.",
        "Received disconnect from 10.0.0.1: 2: Too many authentication failures",
        "No more authentication methods to try.",
        "No more authentication methods available.",
    ];
    for matching in host_key_cases {
        assert!(
            crate::ssh::is_ssh_host_key_error(matching),
            "must classify as SSH host-key error: {matching:?}"
        );
        assert!(
            !crate::ssh::is_ssh_auth_error(matching),
            "must not classify host-key error as auth error: {matching:?}"
        );
        assert!(
            crate::ssh::is_ssh_auth_or_host_key_error(matching),
            "must classify as SSH auth/host-key error: {matching:?}"
        );
    }
    for matching in auth_cases {
        assert!(
            crate::ssh::is_ssh_auth_error(matching),
            "must classify as SSH auth error: {matching:?}"
        );
        assert!(
            !crate::ssh::is_ssh_host_key_error(matching),
            "must not classify auth error as host-key error: {matching:?}"
        );
        assert!(
            crate::ssh::is_ssh_auth_or_host_key_error(matching),
            "must classify as SSH auth/host-key error: {matching:?}"
        );
    }
    for transport in [
        "iroh-proxy: remote endpoint unavailable",
        "ssh: connect to host box port 22: Connection timed out",
        "kex_exchange_identification: Connection closed by remote host",
        "Connection reset by peer",
    ] {
        assert!(
            !crate::ssh::is_ssh_auth_or_host_key_error(transport),
            "must not misclassify transport error as auth/host-key: {transport:?}"
        );
    }
}
