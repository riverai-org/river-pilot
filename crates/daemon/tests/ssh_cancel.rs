#![cfg(unix)]
//! A link waits out ssh's setup with no deadline of its own, so something
//! else must be able to end that wait: here, an ssh that never gets ready
//! is ended at once, and never outlives what asked for it, when its host's
//! entry changes, when a reconnect replaces it, when the host is removed,
//! and when the daemon stops. Through the daemon's own entry: `hosts.toml`,
//! `RIVER_PILOT_SSH`, and Settings' backend calls.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use common::run;
use river_pilot_daemon::{Dirs, control};
use serde_json::json;

mod common;

const WAIT: Duration = Duration::from_secs(20);
/// How soon an ended wait must have ended its ssh.
const PROMPT: Duration = Duration::from_secs(5);

/// The pids the stand-in for ssh recorded, once there are `count`.
async fn pids(file: &std::path::Path, count: usize) -> Result<Vec<i32>> {
    let started = Instant::now();
    loop {
        let pids: Vec<i32> = fs_err::read_to_string(file)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect();
        if pids.len() >= count {
            return Ok(pids);
        }
        ensure!(
            started.elapsed() < WAIT,
            "only {} of {count} ssh connections started",
            pids.len()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until every one of `pids` is gone, or a zombie no one reaped yet.
async fn gone(pids: &[i32], after: &str) -> Result<()> {
    let started = Instant::now();
    for pid in pids {
        loop {
            let state = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()?;
            let state = String::from_utf8_lossy(&state.stdout).trim().to_owned();
            if state.is_empty() || state.starts_with('Z') {
                break;
            }
            ensure!(
                started.elapsed() < PROMPT,
                "ssh {pid} still runs ({state}) {:?} after {after}",
                started.elapsed()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    Ok(())
}

fn backend(dirs: &Dirs, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
    control::session_call(
        dirs,
        json!({"request": "backend", "method": method, "params": params}),
        method,
        WAIT,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ssh_still_setting_up_ends_with_whatever_replaces_or_ends_its_link() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    let recorded = home.path().join("ssh-pids");
    let ssh = home.path().join("ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            "#!/bin/sh\n{}echo $$ >> '{}'\nexec sleep 600\n",
            river_pilot_harness::fixture::SSH_SETTINGS,
            recorded.display()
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
    fs_err::write(&dirs.hosts, "[[hosts]]\nname = \"b\"\n")?;
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };

    // Its control and data connections, both setting up.
    let first = pids(&recorded, 2).await?;

    // The host's entry changes: the link is dialed again, and the old one's
    // ssh ends.
    backend(
        &dirs,
        "add_host",
        json!({"name": "b", "workspace": "/srv/elsewhere"}),
    )?;
    gone(&first, "the host's entry changed").await?;
    let second = pids(&recorded, 4).await?[2..].to_vec();

    // Settings' Reconnect: new attempts replace the ones setting up.
    backend(&dirs, "reconnect_host", json!({"host": "b"}))?;
    gone(&second, "a reconnect").await?;
    let third = pids(&recorded, 6).await?[4..].to_vec();

    // The host is removed.
    backend(&dirs, "remove_host", json!({"host": "b"}))?;
    gone(&third, "the host was removed").await?;

    // Added again, then the daemon stops, on a SIGTERM from outside its
    // tool commands as a service manager's is.
    backend(&dirs, "add_host", json!({"name": "b"}))?;
    let fourth = pids(&recorded, 8).await?[6..].to_vec();
    // Reported to the daemon, not sent with kill(2): on macOS a child of
    // this process exiting before the signal is delivered, as the daemon's
    // programs do, takes its sender's place, and the daemon refuses a stop
    // whose sender it cannot see (`stop_signal::report_from_this_process`).
    river_pilot_harness::stop_signal::report_from_this_process(
        rustix::process::Signal::TERM.as_raw(),
    )?;
    let stopped = tokio::time::timeout(WAIT, daemon).await??;
    ensure!(stopped.is_ok(), "{stopped:?}");
    gone(&fourth, "the daemon stopped").await?;
    Ok(())
}
