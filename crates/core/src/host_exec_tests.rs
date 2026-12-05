//! Commands run for `river-pilot-daemon cli exec`, here and between two daemons
//! in this process: `here`'s link to `there` is `Wire`, which carries each
//! request as JSON to the other's `session::handle`, as the link does.

use std::{
    io::Read,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    config::{Access, Config},
    host_exec::{Ran, encode},
    session::{self, Request},
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn core_at(root: &Path) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_owned(),
            resource_dir: root.to_owned(),
            system_config_dir: root.to_owned(),
            version: "test".into(),
        },
        Store::open(root)?,
        Config::default(),
        None,
    )?;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Silent),
        Arc::new(NoopPlatform),
    ))
}

/// One end of a link between two daemons in this process.
struct Wire {
    /// The daemon at the other end, and this end's host id there; `None`
    /// for the end that sends nothing.
    to: Option<(Core, String)>,
    capabilities: Vec<&'static str>,
    connected: AtomicBool,
    /// Counts its connections; a reconnect bumps it.
    connection: AtomicU64,
    /// While set, a request is sent but its answer is lost, as when the
    /// connection drops mid-call.
    lose_answers: AtomicBool,
    sent: Mutex<Vec<Value>>,
}

impl crate::peers::Session for Wire {
    fn request(
        &self,
        request: Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            let Some((there, from)) = &self.to else {
                anyhow::bail!("this end sends nothing");
            };
            // As the link carries it.
            let wire = serde_json::to_value(&request)?;
            self.sent.lock().push(wire.clone());
            let request: Request = serde_json::from_value(wire)?;
            if self.lose_answers.load(Ordering::SeqCst) {
                anyhow::bail!("{}the data connection dropped", crate::link::LINK_ERROR);
            }
            let answer = session::handle(there, Actor::Peer(from.clone()), request).await?;
            Ok(serde_json::from_str(&serde_json::to_string(&answer)?)?)
        })
    }

    fn connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn connection(&self) -> u64 {
        self.connection.load(Ordering::SeqCst)
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": self.capabilities}})
    }
}

struct Pair {
    here: Core,
    there: Core,
    /// `here`'s end, to `there`.
    out: Arc<Wire>,
    /// `there`'s end, back to `here`.
    back: Arc<Wire>,
    here_id: String,
    dir: tempfile::TempDir,
    _roots: (tempfile::TempDir, tempfile::TempDir),
}

const THERE: &str = "there";

fn pair_with(capabilities: Vec<&'static str>) -> Result<Pair> {
    let (a, b) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (here, there) = (core_at(a.path())?, core_at(b.path())?);
    let here_id = here.state.store.lock().host.clone();
    let there_id = there.state.store.lock().host.clone();
    let wire = |to, capabilities| {
        Arc::new(Wire {
            to,
            capabilities,
            connected: AtomicBool::new(true),
            connection: AtomicU64::new(1),
            lose_answers: AtomicBool::new(false),
            sent: Mutex::new(Vec::new()),
        })
    };
    let out = wire(Some((there.clone(), here_id.clone())), capabilities);
    let back = wire(None, crate::peers::DIAL_CAPABILITIES.to_vec());
    here.state.peers.register(Arc::new(crate::peers::Peer::new(
        there_id,
        THERE.into(),
        out.clone(),
    )))?;
    there
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            here_id.clone(),
            "here".into(),
            back.clone(),
        )))?;
    there
        .state
        .config
        .lock()
        .host_access
        .hosts
        .insert(here_id.clone(), Access::Allow);
    Ok(Pair {
        here,
        there,
        out,
        back,
        here_id,
        dir: tempfile::tempdir()?,
        _roots: (a, b),
    })
}

fn pair() -> Result<Pair> {
    pair_with(crate::peers::DIAL_CAPABILITIES.to_vec())
}

fn host_run(host: Option<&str>, command: &str, stdin: &[u8]) -> Request {
    Request::HostRun {
        host: host.map(str::to_owned),
        id: String::new(),
        command: command.into(),
        stdin: encode(stdin),
        timeout_secs: 60,
    }
}

fn ran(answer: Value) -> Ran {
    serde_json::from_value(answer).unwrap()
}

/// A command that runs until it is killed, as the tests below run it.
struct Marking {
    command: String,
    /// Made once the command holds `held` open.
    started: PathBuf,
    /// The read end of a named pipe that every process of the command's
    /// group holds open for writing: its end is the end of them all.
    held: Held,
}

/// A named pipe's read end (`file`), and the pipe (`path`), to name what
/// still holds it open should it not end (`holders`).
struct Held {
    file: std::fs::File,
    path: PathBuf,
}

/// A command that holds a named pipe open for writing in every process of
/// its group, marks `started`, and then runs until it is killed, past the
/// bound `killed` waits: its child sleeps 30 s, and its own limit
/// (`host_run`'s) is 60 s, so a child a kill missed ends by itself then.
/// The pipe's read end is opened first, so the command's open for writing
/// never waits.
fn marking(pair: &Pair) -> Result<Marking> {
    let started = pair.dir.path().join("started");
    let fifo = pair.dir.path().join("held");
    let path = std::ffi::CString::new(fifo.as_os_str().as_bytes())?;
    // SAFETY: `path` is a valid C string, which `mkfifo` only reads.
    if unsafe { libc::mkfifo(path.as_ptr(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // Without a writer yet, only a non-blocking open returns at once.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)?;
    let command = format!(
        "exec 3>'{}'; touch '{}'; sleep 30 & wait",
        fifo.display(),
        started.display()
    );
    Ok(Marking {
        command,
        started,
        held: Held {
            file: held,
            path: fifo,
        },
    })
}

async fn appears(path: &Path) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never appeared", path.display()));
}

/// Checks that the command was killed, every process of its group, within
/// the bound `appears` waits too: they held `held` open for writing, so the
/// pipe's end is theirs. Only a kill ends the command that soon. Called
/// once it `started`, while it holds the pipe.
async fn killed(held: Held) {
    let Held { file: held, path } = held;
    // SAFETY: `held` is an open descriptor; this clears its `O_NONBLOCK`,
    // so the read below waits for the pipe's end.
    unsafe {
        let flags = libc::fcntl(held.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(held.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK);
    }
    let (ended, end) = tokio::sync::oneshot::channel();
    // A thread of its own, not the runtime's: should a process of the
    // command run on, it reads until that ends by itself, and holds up
    // nothing.
    std::thread::spawn(move || {
        let mut held = held;
        let mut rest = Vec::new();
        let _ = ended.send(held.read_to_end(&mut rest));
    });
    let Ok(read) = tokio::time::timeout(Duration::from_secs(20), end).await else {
        // Which process a kill missed, for whoever reads the failure.
        panic!(
            "the command ran on after it was stopped; still holding its pipe:\n{}",
            holders(&path)
        );
    };
    read.expect("the pipe's reader ended")
        .expect("reading the command's pipe");
}

/// What holds the named pipe `path` open, and every process of the groups
/// those holders are in, this test process aside, as `ps` shows them: a
/// test's command that ran on after it was stopped names what its kill
/// missed, and whether it was in the command's group. The holders are the
/// processes whose open files `lsof` lists by the pipe's name: macOS's
/// `lsof` lists no holder of a named pipe given by its path.
fn holders(path: &Path) -> String {
    let named = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    // SAFETY: `getuid` only reads.
    let uid = unsafe { libc::getuid() }.to_string();
    let lsof = match std::process::Command::new("lsof")
        .args(["-n", "-w", "-u", &uid, "-F", "pfn"])
        .output()
    {
        Ok(lsof) => lsof,
        Err(error) => return format!("no lsof: {error}"),
    };
    // Its fields, one a line: `p` a process, then for each of its files `f`
    // the descriptor and `n` the name.
    let own = std::process::id().to_string();
    let mut holding: Vec<(String, String)> = Vec::new();
    let mut own_listed = false;
    let (mut pid, mut fd) = (String::new(), String::new());
    for field in String::from_utf8_lossy(&lsof.stdout).lines() {
        match field.split_at_checked(1) {
            Some(("p", value)) => pid = value.to_owned(),
            Some(("f", value)) => fd = value.to_owned(),
            Some(("n", value)) if Path::new(value) == named => {
                if pid == own {
                    own_listed = true;
                } else {
                    holding.push((pid.clone(), fd.clone()));
                }
            }
            _ => {}
        }
    }
    let mut said = format!("{} (pid, descriptor):\n", named.display());
    for (pid, fd) in &holding {
        said.push_str(&format!("{pid} {fd}\n"));
    }
    if holding.is_empty() {
        // This process holds the read end while it waits, so lsof lists it
        // whenever the lookup itself worked: then every holder had ended by
        // the time it looked, a late kill, not a missed one.
        if own_listed {
            said.push_str(
                "only this test's read end: every holder ended after the bound and before this looked, so the kill came late\n",
            );
        } else {
            said.push_str(&format!(
                "lsof listed nothing by this name, not even this test's read end ({}): {}\n",
                lsof.status,
                String::from_utf8_lossy(&lsof.stderr).trim()
            ));
        }
        return said;
    }
    let pids: Vec<&str> = holding.iter().map(|(pid, _)| pid.as_str()).collect();
    let groups = std::process::Command::new("ps")
        .args(["-o", "pgid=", "-p", &pids.join(",")])
        .output()
        .map(|ps| String::from_utf8_lossy(&ps.stdout).into_owned())
        .unwrap_or_default();
    let groups: Vec<&str> = groups.split_whitespace().collect();
    let everyone = std::process::Command::new("ps")
        .args(["-axo", "pid,ppid,pgid,sess,stat,etime,command"])
        .output()
        .map(|ps| String::from_utf8_lossy(&ps.stdout).into_owned())
        .unwrap_or_default();
    said.push_str("their groups:\n");
    for (index, line) in everyone.lines().enumerate() {
        let mut columns = line.split_whitespace();
        let pid = columns.next().unwrap_or_default();
        let pgid = columns.nth(1).unwrap_or_default();
        if index == 0 || (groups.contains(&pgid) && pid != own) {
            said.push_str(line);
            said.push('\n');
        }
    }
    said
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_runs_here_with_its_input_and_output_passed_through() -> Result<()> {
    let pair = pair()?;
    let bytes: Vec<u8> = (0..=255).collect();
    let answer = session::handle(
        &pair.here,
        Actor::User,
        host_run(None, "cat; printf diagnostic >&2; exit 3", &bytes),
    )
    .await?;
    assert_eq!(
        ran(answer),
        Ran {
            exit: Some(3),
            stdout: bytes,
            stderr: b"diagnostic".to_vec(),
            ..Ran::default()
        }
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_without_a_timeout_is_refused() -> Result<()> {
    let pair = pair()?;
    let Request::HostRun {
        host,
        id,
        command,
        stdin,
        ..
    } = host_run(None, "true", b"")
    else {
        unreachable!()
    };
    let refused = session::handle(
        &pair.here,
        Actor::User,
        Request::HostRun {
            host,
            id,
            command,
            stdin,
            timeout_secs: 0,
        },
    )
    .await
    .unwrap_err();
    assert!(format!("{refused:#}").contains("timeout"), "{refused:#}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_runs_on_a_linked_host_named_by_its_name_or_id() -> Result<()> {
    let pair = pair()?;
    let there_id = pair.there.state.store.lock().host.clone();
    for host in [THERE, there_id.as_str()] {
        let answer = session::handle(
            &pair.here,
            Actor::User,
            host_run(Some(host), "cat; printf ' ran'", b"input"),
        )
        .await?;
        assert_eq!(ran(answer).stdout, b"input ran");
    }
    // Sent on with an id of its own, for the host it runs on.
    let sent = pair.out.sent.lock().clone();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|sent| sent["request"] == "host_run"
        && sent.get("host").is_none()
        && sent["id"].as_str().is_some_and(|id| !id.is_empty())));
    let error = session::handle(
        &pair.here,
        Actor::User,
        host_run(Some("elsewhere"), "true", b""),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("not linked to this host directly; linked: there"),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_two_hosts_share_runs_nothing_and_ids_still_tell_them_apart() -> Result<()> {
    let pair = pair()?;
    let there_id = pair.there.state.store.lock().host.clone();
    // A second linked host that also calls itself "there".
    let twin = Arc::new(Wire {
        to: None,
        capabilities: crate::peers::DIAL_CAPABILITIES.to_vec(),
        connected: AtomicBool::new(true),
        connection: AtomicU64::new(1),
        lose_answers: AtomicBool::new(false),
        sent: Mutex::new(Vec::new()),
    });
    pair.here
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            "twin-id".into(),
            THERE.into(),
            twin.clone(),
        )))?;
    let error = session::handle(&pair.here, Actor::User, host_run(Some(THERE), "true", b""))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("names more than one host"),
        "{error:#}"
    );
    assert!(pair.out.sent.lock().is_empty() && twin.sent.lock().is_empty());
    let answer = session::handle(
        &pair.here,
        Actor::User,
        host_run(Some(&there_id), "printf id", b""),
    )
    .await?;
    assert_eq!(ran(answer).stdout, b"id");
    // A linked host named as this one is is not taken for this one.
    let own = crate::remote_control::computer_name();
    pair.here
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            "namesake-id".into(),
            own.clone(),
            twin.clone(),
        )))?;
    let error = session::handle(&pair.here, Actor::User, host_run(Some(&own), "true", b""))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("this host"), "{error:#}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_turned_off_runs_none_of_its_commands_and_others_still_run() -> Result<()> {
    let pair = pair()?;
    // Its pipe's reader held through the checks, so a command run wrongly
    // would get as far as `started`.
    let Marking {
        command,
        started,
        held: _held,
    } = marking(&pair)?;
    pair.there
        .state
        .config
        .lock()
        .host_access
        .hosts
        .insert(pair.here_id.clone(), Access::Off);
    let error = session::handle(
        &pair.here,
        Actor::User,
        host_run(Some(THERE), &command, b""),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("it is turned off in Settings → Hosts"),
        "{error:#}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!started.exists(), "it ran nothing");
    // The refusal answered the command, so no stop follows it.
    let sent = pair.out.sent.lock().clone();
    assert!(
        sent.iter().all(|sent| sent["request"] != "host_run_stop"),
        "{sent:?}"
    );
    // Its own user still runs commands there.
    let own = session::handle(&pair.there, Actor::User, host_run(None, "printf own", b"")).await?;
    assert_eq!(ran(own).stdout, b"own");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_host_is_refused_by_default_until_explicitly_allowed() -> Result<()> {
    let pair = pair()?;
    // Clear the test pair's explicit allow so `here_id` falls back to Access::default().
    pair.there.state.config.lock().host_access.hosts.clear();
    assert_eq!(
        pair.there.state.config.lock().host_access.of(&pair.here_id),
        Access::Off
    );
    let error = session::handle(
        &pair.here,
        Actor::User,
        host_run(Some(THERE), "printf should-not-run", b""),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("it is turned off in Settings → Hosts"),
        "{error:#}"
    );
    // Explicitly allowing the host permits commands to run.
    pair.there
        .state
        .config
        .lock()
        .host_access
        .hosts
        .insert(pair.here_id.clone(), Access::Allow);
    let ok = session::handle(
        &pair.here,
        Actor::User,
        host_run(Some(THERE), "printf allowed", b""),
    )
    .await?;
    assert_eq!(ran(ok).stdout, b"allowed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn only_this_computers_user_runs_commands_and_a_linked_hosts_is_never_sent_on() -> Result<()>
{
    let pair = pair()?;
    let peer = Actor::Peer(pair.here_id.clone());
    let error = session::handle(&pair.there, peer, host_run(Some("here"), "true", b""))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("not sent on"), "{error:#}");
    for actor in [Actor::RemoteControl, Actor::Agent("thread".into())] {
        assert!(
            session::handle(&pair.here, actor, host_run(None, "true", b""))
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_the_asker_gives_up_on_is_killed_on_the_host_that_runs_it() -> Result<()> {
    let pair = pair()?;
    let Marking {
        command,
        started,
        held,
    } = marking(&pair)?;
    let here = pair.here.clone();
    let asking = tokio::spawn(async move {
        session::handle(&here, Actor::User, host_run(Some(THERE), &command, b"")).await
    });
    appears(&started).await;
    asking.abort();
    killed(held).await;
    // The stop goes out from a task of its own once the asker gave up, which
    // here, where the link runs the command in the asker's own call, may be
    // after the command was killed.
    let sent = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let sent = pair.out.sent.lock().clone();
            if sent
                .last()
                .is_some_and(|last| last["request"] == "host_run_stop")
            {
                return sent;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the asker sent the stop");
    assert_eq!(sent.last().unwrap()["id"], sent[0]["id"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_that_comes_before_its_command_keeps_it_from_running() -> Result<()> {
    let pair = pair()?;
    // Its pipe's reader held through the checks, so a command run wrongly
    // would get as far as `started`.
    let Marking {
        command,
        started,
        held: _held,
    } = marking(&pair)?;
    let peer = || Actor::Peer(pair.here_id.clone());
    session::handle(
        &pair.there,
        peer(),
        Request::HostRunStop { id: "c1".into() },
    )
    .await?;
    let request = Request::HostRun {
        host: None,
        id: "c1".into(),
        command,
        stdin: String::new(),
        timeout_secs: 60,
    };
    let error = session::handle(&pair.there, peer(), request)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("stopped the command before it started"),
        "{error:#}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!started.exists());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_ends_when_the_link_to_the_host_that_asked_drops() -> Result<()> {
    let pair = pair()?;
    let Marking {
        command,
        started,
        held,
    } = marking(&pair)?;
    let (there, from) = (pair.there.clone(), pair.here_id.clone());
    let running = tokio::spawn(async move {
        let request = Request::HostRun {
            host: None,
            id: "c1".into(),
            command,
            stdin: String::new(),
            timeout_secs: 60,
        };
        session::handle(&there, Actor::Peer(from), request).await
    });
    appears(&started).await;
    pair.back.connected.store(false, Ordering::SeqCst);
    let error = tokio::time::timeout(Duration::from_secs(10), running)
        .await??
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("link to here dropped"),
        "{error:#}"
    );
    killed(held).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_on_an_older_river_pilot_is_told_to_update_and_sent_nothing() -> Result<()> {
    let older = crate::peers::DIAL_CAPABILITIES
        .iter()
        .copied()
        .filter(|capability| *capability != crate::link::HOST_RUN)
        .collect();
    let pair = pair_with(older)?;
    let error = session::handle(&pair.here, Actor::User, host_run(Some(THERE), "true", b""))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("update River Pilot there"),
        "{error:#}"
    );
    assert!(pair.out.sent.lock().is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_ends_when_the_link_to_the_asker_drops_and_reopens_between_checks() -> Result<()>
{
    let pair = pair()?;
    let Marking {
        command,
        started,
        held,
    } = marking(&pair)?;
    let (there, from) = (pair.there.clone(), pair.here_id.clone());
    let running = tokio::spawn(async move {
        let request = Request::HostRun {
            host: None,
            id: "c1".into(),
            command,
            stdin: String::new(),
            timeout_secs: 60,
        };
        session::handle(&there, Actor::Peer(from), request).await
    });
    appears(&started).await;
    // Down and up again faster than the check: only the count shows it.
    pair.back.connection.fetch_add(1, Ordering::SeqCst);
    let error = tokio::time::timeout(Duration::from_secs(10), running)
        .await??
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("link to here dropped"),
        "{error:#}"
    );
    killed(held).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_whose_answer_was_lost_says_it_may_have_run() -> Result<()> {
    let pair = pair()?;
    pair.out.lose_answers.store(true, Ordering::SeqCst);
    let error = session::handle(&pair.here, Actor::User, host_run(Some(THERE), "true", b""))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("may have run on there; it was not sent again"),
        "{error:#}"
    );
    let sent = pair.out.sent.lock().clone();
    assert_eq!(
        sent.iter()
            .filter(|sent| sent["request"] == "host_run")
            .count(),
        1,
        "sent once"
    );
    Ok(())
}

#[tokio::test]
async fn stops_for_commands_that_never_came_do_not_pile_up() {
    let runs = crate::host_exec::Runs::default();
    runs.stop("host", "a");
    runs.age_stops(Duration::from_secs(61));
    runs.stop("host", "b");
    assert_eq!(runs.early_stops(), 1, "the expired stop was dropped");
}

#[test]
fn a_stop_travels_behind_its_command_on_the_same_connection() {
    let command = host_run(None, "true", b"");
    let stop = Request::HostRunStop { id: "c1".into() };
    assert_eq!(command.lane(), stop.lane());
}

#[tokio::test]
async fn shared_host_refuses_forwarded_host_run_on_both_client_and_server() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path())?;
    let shared_wire = Arc::new(Wire {
        to: None,
        capabilities: vec![crate::link::HOST_RUN],
        connected: AtomicBool::new(true),
        connection: AtomicU64::new(1),
        lose_answers: AtomicBool::new(false),
        sent: Mutex::new(Vec::new()),
    });

    struct SharedSession(Arc<Wire>);
    impl crate::peers::Session for SharedSession {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.0.request(request)
        }
        fn connected(&self) -> bool {
            self.0.connected()
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": self.0.capabilities, "shared": true}})
        }
        fn is_shared(&self) -> bool {
            true
        }
    }

    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "team-id".into(),
        "team@team-box".into(),
        Arc::new(SharedSession(shared_wire.clone())),
    )))?;

    let err = session::handle(
        &core,
        Actor::User,
        host_run(Some("team@team-box"), "echo hi", b""),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("shared daemon"),
        "expected shared daemon refusal, got {err:#}"
    );
    assert!(
        shared_wire.sent.lock().is_empty(),
        "forwarded host_run must never be sent to a shared daemon"
    );

    // Server-side guard: on a shared daemon, host_run is refused
    // unconditionally regardless of id (empty or non-empty) or actor.
    core.state.config.lock().shared_daemon.enabled = true;
    let forwarded = Request::HostRun {
        host: None,
        id: "forwarded-id".into(),
        command: "true".into(),
        stdin: String::new(),
        timeout_secs: 10,
    };
    let server_err = session::handle(&core, Actor::User, forwarded)
        .await
        .unwrap_err();
    assert!(
        format!("{server_err:#}").contains("shared daemon"),
        "expected server-side shared daemon refusal, got {server_err:#}"
    );
    let forwarded_self_host = Request::HostRun {
        host: Some(core.state.host.clone()),
        id: "forwarded-id-2".into(),
        command: "true".into(),
        stdin: String::new(),
        timeout_secs: 10,
    };
    let self_host_err = session::handle(&core, Actor::User, forwarded_self_host)
        .await
        .unwrap_err();
    assert!(
        format!("{self_host_err:#}").contains("shared daemon"),
        "expected server-side refusal even with explicit self host, got {self_host_err:#}"
    );
    let empty_id_err = session::handle(&core, Actor::User, host_run(None, "true", b""))
        .await
        .unwrap_err();
    assert!(
        format!("{empty_id_err:#}").contains("shared daemon"),
        "expected server-side refusal even with empty id, got {empty_id_err:#}"
    );
    let peer_err = session::handle(
        &core,
        Actor::Peer("other".into()),
        Request::HostRun {
            host: None,
            id: "peer-cmd".into(),
            command: "true".into(),
            stdin: String::new(),
            timeout_secs: 10,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{peer_err:#}").contains("shared daemon"),
        "expected server-side refusal for peer actor on shared daemon, got {peer_err:#}"
    );
    Ok(())
}
