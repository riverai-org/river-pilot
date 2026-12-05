#![cfg(unix)]
//! A remote thread's host over an ssh that takes longer to set up than the
//! daemon's 10 s hello deadline: the link this daemon dials from
//! `hosts.toml` (the way every remote thread is reached) waits out ssh's
//! setup, shows the host connecting all the while, and links. The bridge it
//! runs is the daemon's own (`river_pilot_core::ssh::bridge`), through a stand-in
//! for ssh (`RIVER_PILOT_SSH`) that runs it as sshd would after its setup.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use common::run;
use river_pilot_core::{
    link::{
        Role,
        wire::{ClientId, ControlMsg, DataMsg, Hello, LINK_LEVEL, Line, PROTOCOL},
    },
    session::HOSTS_CAPABILITY,
};
use river_pilot_daemon::{Dirs, control};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
};

mod common;

const B: &str = "b-host";
/// The daemon's hello deadline (`HANDSHAKE_TIMEOUT`).
const HANDSHAKE: Duration = Duration::from_secs(10);
/// How long the stand-in for ssh takes before it runs the remote command.
const SETUP: Duration = Duration::from_secs(12);

fn hello(role: Role, client: ClientId) -> Hello {
    Hello {
        role,
        client,
        protocol: PROTOCOL,
        host: B.into(),
        name: B.into(),
        version: String::new(),
        instance: format!("{B}-instance"),
        capabilities: vec![HOSTS_CAPABILITY.to_owned()],
        link_level: LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
    }
}

/// Host B's daemon: answers each connection's hello and pongs its pings.
async fn host_b(listener: UnixListener) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(async move {
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let Some(first) = lines.next_line().await? else {
                return Ok(());
            };
            let first: Value = serde_json::from_str(&first)?;
            let theirs: Hello = serde_json::from_value(first["hello"].clone())
                .with_context(|| format!("the dialing daemon sent no hello: {first}"))?;
            let role = theirs.role;
            let answer = match role {
                Role::Control => {
                    serde_json::to_string(&Line::<ControlMsg>::Hello(hello(role, theirs.client)))?
                }
                Role::Data => {
                    serde_json::to_string(&Line::<DataMsg>::Hello(hello(role, theirs.client)))?
                }
            };
            writer.write_all(format!("{answer}\n").as_bytes()).await?;
            while let Some(line) = lines.next_line().await? {
                let seq = match role {
                    Role::Control => match serde_json::from_str::<Line<ControlMsg>>(&line) {
                        Ok(Line::Ping { seq }) => seq,
                        _ => continue,
                    },
                    Role::Data => match serde_json::from_str::<Line<DataMsg>>(&line) {
                        Ok(Line::Ping { seq }) => seq,
                        _ => continue,
                    },
                };
                let pong = match role {
                    Role::Control => serde_json::to_string(&Line::<ControlMsg>::Pong { seq })?,
                    Role::Data => serde_json::to_string(&Line::<DataMsg>::Pong { seq })?,
                };
                writer.write_all(format!("{pong}\n").as_bytes()).await?;
            }
            anyhow::Ok(())
        });
    }
}

/// Host `b` as this daemon's status lists it.
fn host_state(dirs: &Dirs) -> Option<Value> {
    control::status(dirs)["hosts"]
        .as_array()?
        .iter()
        .find(|host| host["name"] == "b" || host["id"] == B)
        .cloned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_host_whose_ssh_outlasts_the_hello_deadline_links() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    // Host B: its home, with the daemon the bridge runs, and its runtime
    // directory, where its socket listens.
    let b_home = home.path().join("b-home");
    let b_runtime = home.path().join("b-run");
    fs_err::create_dir_all(&b_runtime)?;
    let installed = b_home.join(".local/share/river-pilot/daemon/current");
    fs_err::create_dir_all(&installed)?;
    // Under Bazel the binary's path is relative to the test's runfiles.
    std::os::unix::fs::symlink(
        fs_err::canonicalize(env!("CARGO_BIN_EXE_river-pilot-daemon"))?,
        installed.join("river-pilot-daemon"),
    )?;
    let argv = home.path().join("ssh-argv");
    let ssh = home.path().join("ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            r#"#!/bin/sh
{settings}printf '%s\n' "$@" > '{argv}'
sleep {setup}
for last; do :; done
exec env -u RIVER_PILOT_DATA_DIR -u RIVER_PILOT_CONFIG_DIR -u XDG_STATE_HOME HOME='{b_home}' XDG_RUNTIME_DIR='{b_runtime}' sh -c "$last"
"#,
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            argv = argv.display(),
            setup = SETUP.as_secs(),
            b_home = b_home.display(),
            b_runtime = b_runtime.display(),
        ),
    )?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the daemon must not touch the user's directories.
    unsafe {
        common::seal(home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.path().join("data"));
        std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
        std::env::set_var("RIVER_PILOT_SSH", &ssh);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, home.path());
    fs_err::create_dir_all(&dirs.root)?;
    fs_err::write(&dirs.config, "keepAwake = false\n")?;
    let folder = river_pilot_core::config::folder(river_pilot_core::config::dev_build());
    let listener = UnixListener::bind(b_runtime.join(format!("{folder}-daemon.sock")))?;
    let b = tokio::spawn(host_b(listener));
    // An ssh host: no `command`, so the daemon dials it with `RIVER_PILOT_SSH`.
    fs_err::write(&dirs.hosts, "[[hosts]]\nname = \"b\"\n")?;

    let started = Instant::now();
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };
    let mut seen = Vec::new();
    let linked = loop {
        if let Some(host) = host_state(&dirs) {
            let state = host["state"].as_str().unwrap_or_default().to_owned();
            if seen.last() != Some(&state) {
                seen.push(state.clone());
            }
            if state == "connected" && host["id"] == B {
                break started.elapsed();
            }
        }
        ensure!(
            started.elapsed() < SETUP + Duration::from_secs(30),
            "the daemon never linked to b; its states were {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    ensure!(
        linked >= SETUP,
        "linked before ssh's setup ended: {linked:?}"
    );
    ensure!(
        linked > HANDSHAKE,
        "the setup outlasted the hello deadline: {linked:?}"
    );
    ensure!(
        seen.iter()
            .all(|state| state == "connecting" || state == "connected"),
        "a slow but working ssh reads as connecting, never as failed: {seen:?}"
    );
    // No ssh configuration here sets `ConnectTimeout`, so River Pilot's applies.
    let args = fs_err::read_to_string(&argv)?;
    ensure!(
        args.lines().any(|arg| arg
            == format!(
                "ConnectTimeout={}",
                river_pilot_core::ssh::DEFAULT_CONNECT_TIMEOUT.as_secs()
            )),
        "{args}"
    );

    daemon.abort();
    b.abort();
    Ok(())
}
