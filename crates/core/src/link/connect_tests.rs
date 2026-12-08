//! Opening one connection of a link over a slow ssh: River Pilot's hello deadline
//! starts once the far end runs (`ssh::READY`), never during ssh's setup,
//! and `ConnectTimeout` comes from the user's ssh configuration.
//!
//! The deadline here is `HANDSHAKE` and each stand-in for ssh takes
//! `SETUP`, three times as long, before it runs the remote command: the
//! slow ssh of a real link (20 s against 10 s), scaled down.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use serde_json::Value;

use super::{Link, Side};
use crate::{
    app::{Events, NoopPlatform},
    link::{
        conn::Transport,
        wire::{ClientId, ControlMsg, Hello, LINK_LEVEL, Line, PROTOCOL, Role, encode},
    },
};

const HANDSHAKE: Duration = Duration::from_secs(1);
const SETUP: Duration = Duration::from_secs(3);

struct Silent;

impl Events for Silent {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

fn side() -> Side {
    Side {
        host: String::new(),
        name: String::new(),
        capabilities: Vec::new(),
        events: Arc::new(Silent),
        platform: Arc::new(NoopPlatform),
        handler: None,
        broadcast: None,
    }
}

/// A directory with a stand-in daemon (`answers`: reads the hello, says
/// its own, and stays) and one that never answers (`silent`). Both keep
/// their stdout, the connection, open until it closes.
fn far_end() -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let hello = encode(&Line::<ControlMsg>::Hello(Hello {
        role: Role::Control,
        client: ClientId::fresh(),
        protocol: PROTOCOL,
        host: "devbox".into(),
        name: "devbox".into(),
        version: String::new(),
        instance: "daemon".into(),
        capabilities: Vec::new(),
        link_level: LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
    }));
    fs_err::write(dir.path().join("hello"), format!("{hello}\n"))?;
    river_pilot_harness::fixture::executable(
        &dir.path().join("answers"),
        format!(
            "#!/bin/sh\nread -r line\ncat '{}'\nwhile read -r line; do :; done\n",
            dir.path().join("hello").display()
        ),
    )?;
    river_pilot_harness::fixture::executable(
        &dir.path().join("silent"),
        "#!/bin/sh\nwhile read -r line; do :; done\n",
    )?;
    Ok(dir)
}

/// A stand-in for ssh in `dir` that records its arguments in `dir/argv`,
/// takes `setup`, then runs `then`; `settings` answers its `ssh -G`.
fn stand_in(dir: &Path, settings: &str, setup: Duration, then: &str) -> Result<PathBuf> {
    let path = dir.join("ssh");
    river_pilot_harness::fixture::executable(
        &path,
        format!(
            "#!/bin/sh\n{settings}printf '%s\\n' \"$@\" > '{argv}'\nsleep {setup}\n{then}\n",
            argv = dir.join("argv").display(),
            setup = setup.as_secs_f32(),
        ),
    )?;
    Ok(path)
}

/// Runs the remote command, the last argument, as sshd's login shell does.
const RUN_REMOTE: &str = "for last; do :; done\nexec sh -c \"$last\"";

fn over_ssh(program: PathBuf, destination: &str, far: &str) -> Arc<Link> {
    let bridge = crate::ssh::bridge(&format!("exec '{far}'"));
    Link::with_handshake(
        "devbox".into(),
        Transport::Ssh {
            program: program.into(),
            destination: destination.into(),
            link: bridge.clone(),
            attach: bridge,
            iroh_proxy: None,
            native: false,
        },
        side(),
        HANDSHAKE,
    )
}

fn far(dir: &tempfile::TempDir, name: &str) -> String {
    dir.path().join(name).display().to_string()
}

/// An ssh that takes three times the hello deadline to set up still links:
/// the deadline starts at the bridge's `READY`. On a deadline counted from
/// ssh's start, this connection could never open.
#[tokio::test]
async fn a_link_whose_ssh_takes_longer_than_the_hello_deadline_connects() -> Result<()> {
    let dir = far_end()?;
    let ssh = stand_in(
        dir.path(),
        river_pilot_harness::fixture::SSH_SETTINGS,
        SETUP,
        RUN_REMOTE,
    )?;
    let link = over_ssh(ssh, "devbox", &far(&dir, "answers"));
    let started = Instant::now();
    let child = link.connect(Role::Control).await;
    assert!(
        child.is_ok(),
        "a slow but working ssh links: {:#}",
        child
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default()
    );
    assert!(started.elapsed() >= SETUP, "{:?}", started.elapsed());
    assert!(link.up(Role::Control));
    Ok(())
}

/// A far end that runs, says `READY`, and never answers the hello is given
/// up on `HANDSHAKE` after its `READY`, not after ssh started.
#[tokio::test]
async fn a_far_end_that_runs_and_never_answers_fails_a_deadline_after_it_started() -> Result<()> {
    let dir = far_end()?;
    let ssh = stand_in(
        dir.path(),
        river_pilot_harness::fixture::SSH_SETTINGS,
        SETUP,
        RUN_REMOTE,
    )?;
    let link = over_ssh(ssh, "devbox", &far(&dir, "silent"));
    let started = Instant::now();
    let error = link
        .connect(Role::Control)
        .await
        .expect_err("a daemon that never answers is given up on");
    let took = started.elapsed();
    assert!(
        format!("{error:#}").contains("did not answer within 1s"),
        "{error:#}"
    );
    assert!(
        took >= SETUP + HANDSHAKE,
        "the deadline counts from READY, not from ssh's start: {took:?}"
    );
    assert!(
        took < SETUP + HANDSHAKE + Duration::from_secs(5),
        "{took:?}"
    );
    Ok(())
}

/// A far end that prints no `READY`, as a bridge River Pilot did not build, is
/// waited for until it answers: its hello counts as ready.
#[tokio::test]
async fn a_far_end_that_says_no_ready_and_answers_links() -> Result<()> {
    let dir = far_end()?;
    let ssh = stand_in(
        dir.path(),
        river_pilot_harness::fixture::SSH_SETTINGS,
        SETUP,
        &format!("exec '{}'", far(&dir, "answers")),
    )?;
    let link = over_ssh(ssh, "devbox", &far(&dir, "answers"));
    let child = link.connect(Role::Control).await;
    assert!(
        child.is_ok(),
        "{:#}",
        child
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default()
    );
    Ok(())
}

/// What a login file prints before the bridge runs, a line it leaves open
/// included, neither breaks the link nor starts its deadline; `READY`
/// itself never reaches a decoder.
#[tokio::test]
async fn login_chatter_before_ready_is_passed_over() -> Result<()> {
    let dir = far_end()?;
    let ssh = stand_in(
        dir.path(),
        river_pilot_harness::fixture::SSH_SETTINGS,
        Duration::ZERO,
        &format!(
            "echo 'Last login: Thu Nov 26 20:00:00 2026'\nprintf 'Welcome!'\nsleep {}\n{RUN_REMOTE}",
            SETUP.as_secs_f32()
        ),
    )?;
    let link = over_ssh(ssh, "devbox", &far(&dir, "answers"));
    let child = link.connect(Role::Control).await;
    assert!(
        child.is_ok(),
        "{:#}",
        child
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default()
    );
    Ok(())
}

/// A local command has no ssh setup to wait out: its deadline counts from
/// its start, so a daemon there that hangs is still dialed again.
#[tokio::test]
async fn a_local_command_s_deadline_counts_from_its_start() -> Result<()> {
    let dir = far_end()?;
    let link = Link::with_handshake(
        "devbox".into(),
        Transport::Command {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!(
                    "sleep {}; exec '{}'",
                    SETUP.as_secs_f32(),
                    far(&dir, "answers")
                ),
            ],
        },
        side(),
        HANDSHAKE,
    );
    let started = Instant::now();
    let error = link
        .connect(Role::Control)
        .await
        .expect_err("a command that answers past the deadline is given up on");
    assert!(
        format!("{error:#}").contains("did not answer within 1s"),
        "{error:#}"
    );
    assert!(started.elapsed() < SETUP, "{:?}", started.elapsed());
    Ok(())
}

/// The arguments the link's ssh ran with.
fn argv(dir: &Path) -> Result<Vec<String>> {
    Ok(fs_err::read_to_string(dir.join("argv"))?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// A link passes its own `ConnectTimeout` only to a destination whose ssh
/// configuration sets none: one the user sets applies, since ssh takes a
/// command line's value over its configuration's. The stand-in answers
/// `ssh -G` with the real ssh reading `config`.
#[tokio::test]
async fn a_link_leaves_connect_timeout_to_the_user_s_ssh_configuration() -> Result<()> {
    if std::process::Command::new("ssh")
        .arg("-V")
        .output()
        .is_err()
    {
        return Ok(());
    }
    let dir = far_end()?;
    let config = dir.path().join("config");
    fs_err::write(&config, "Host slow.invalid\n  ConnectTimeout 45\n")?;
    let settings = format!(
        "for a; do if [ \"$a\" = -G ]; then exec ssh -F '{}' \"$@\"; fi; done\n",
        config.display()
    );
    let ssh = stand_in(dir.path(), &settings, Duration::ZERO, RUN_REMOTE)?;
    for (destination, expected) in [
        ("slow.invalid", None),
        (
            "other.invalid",
            Some(format!(
                "ConnectTimeout={}",
                crate::ssh::DEFAULT_CONNECT_TIMEOUT.as_secs()
            )),
        ),
    ] {
        let link = over_ssh(ssh.clone(), destination, &far(&dir, "answers"));
        let child = link.connect(Role::Control).await;
        assert!(
            child.is_ok(),
            "{:#}",
            child
                .err()
                .map(|error| format!("{error:#}"))
                .unwrap_or_default()
        );
        let args = argv(dir.path())?;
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

/// A stand-in for ssh in `dir` that never runs the remote command, as an
/// ssh still setting up: it records its pid in `dir/pids` and waits.
fn never_ready(dir: &Path) -> Result<PathBuf> {
    let path = dir.join("never-ready-ssh");
    river_pilot_harness::fixture::executable(
        &path,
        format!(
            "#!/bin/sh\n{}echo $$ >> '{}'\nexec sleep 600\n",
            river_pilot_harness::fixture::SSH_SETTINGS,
            dir.join("pids").display()
        ),
    )?;
    Ok(path)
}

/// The pids the stand-in recorded, once there are `count` of them.
async fn pids(dir: &Path, count: usize) -> Result<Vec<i32>> {
    let started = Instant::now();
    loop {
        let pids: Vec<i32> = fs_err::read_to_string(dir.join("pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect();
        if pids.len() >= count {
            return Ok(pids);
        }
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(20),
            "only {} of {count} ssh connections started",
            pids.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until process `pid` is gone, or a zombie no one reaped yet.
async fn gone(pid: i32) -> Result<()> {
    let started = Instant::now();
    loop {
        let state = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()?;
        let state = String::from_utf8_lossy(&state.stdout).trim().to_owned();
        if state.is_empty() || state.starts_with('Z') {
            return Ok(());
        }
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(5),
            "ssh {pid} still runs ({state})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A link stopped while its ssh still sets up ends at once, its ssh with
/// it: a wait without a deadline is never one nothing can end.
#[tokio::test]
async fn a_stopped_link_ends_an_ssh_still_setting_up_at_once() -> Result<()> {
    let dir = far_end()?;
    let link = over_ssh(never_ready(dir.path())?, "devbox", &far(&dir, "answers"));
    link.supervise_on(&tokio::runtime::Handle::current());
    let setting_up = pids(dir.path(), 2).await?;
    link.stop();
    tokio::time::timeout(Duration::from_secs(5), link.ended())
        .await
        .map_err(|_| anyhow::anyhow!("the stopped link's supervisors never ended"))?;
    for pid in setting_up {
        gone(pid).await?;
    }
    assert!(!link.connected());
    Ok(())
}

/// A request to reconnect replaces an ssh still setting up with a new one
/// at once, ending the old.
#[tokio::test]
async fn a_reconnect_request_replaces_an_ssh_still_setting_up() -> Result<()> {
    let dir = far_end()?;
    let link = over_ssh(never_ready(dir.path())?, "devbox", &far(&dir, "answers"));
    link.supervise_on(&tokio::runtime::Handle::current());
    let first = pids(dir.path(), 2).await?;
    link.reconnect_now();
    let all = pids(dir.path(), 4).await?;
    for pid in &first {
        gone(*pid).await?;
    }
    link.stop();
    tokio::time::timeout(Duration::from_secs(5), link.ended())
        .await
        .map_err(|_| anyhow::anyhow!("the stopped link's supervisors never ended"))?;
    for pid in all {
        gone(pid).await?;
    }
    Ok(())
}

/// A local command's connection, whose deadline runs from its start and
/// which a reconnect request waits for, still ends at once on a stop.
#[tokio::test]
async fn a_stopped_link_ends_a_local_command_still_connecting_at_once() -> Result<()> {
    let dir = far_end()?;
    let link = Link::with_handshake(
        "devbox".into(),
        Transport::Command {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!(
                    "echo $$ >> '{}'; exec sleep 600",
                    dir.path().join("pids").display()
                ),
            ],
        },
        side(),
        Duration::from_secs(60),
    );
    link.supervise_on(&tokio::runtime::Handle::current());
    let connecting = pids(dir.path(), 2).await?;
    link.stop();
    tokio::time::timeout(Duration::from_secs(5), link.ended())
        .await
        .map_err(|_| anyhow::anyhow!("the stopped link's supervisors never ended"))?;
    for pid in connecting {
        gone(pid).await?;
    }
    Ok(())
}

/// A link stopped once connected ends at once too, its ssh with it.
#[tokio::test]
async fn a_stopped_link_ends_its_connections_at_once() -> Result<()> {
    let dir = far_end()?;
    let ssh = stand_in(
        dir.path(),
        river_pilot_harness::fixture::SSH_SETTINGS,
        Duration::ZERO,
        RUN_REMOTE,
    )?;
    let link = over_ssh(ssh, "devbox", &far(&dir, "answers"));
    link.supervise_on(&tokio::runtime::Handle::current());
    let started = Instant::now();
    while !link.up(Role::Control) {
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(20),
            "the link never connected"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    link.stop();
    tokio::time::timeout(Duration::from_secs(5), link.ended())
        .await
        .map_err(|_| anyhow::anyhow!("the stopped link's supervisors never ended"))?;
    Ok(())
}
