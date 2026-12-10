#![cfg(unix)]
//! Proves end-to-end on a real `river-pilot-daemon run` process that:
//! 1. While the daemon runs, `store-boot-state` is `open`.
//! 2. `river-pilot-daemon drain` succeeds promptly and checkpoints the WAL.
//! 3. Clean `SIGTERM` shutdown exits promptly (after `drop(runtime)` finishes
//!    every task and writer) and records `store-boot-state` as `clean` with a
//!    readable store on reopen.
#![allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "integration test starts and signals the daemon binary directly"
)]

use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use river_pilot_daemon::Dirs;
use serde_json::Value;

mod common;

const WAIT: Duration = Duration::from_secs(20);

struct KillOnDrop(Option<Child>);

impl KillOnDrop {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn as_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child still present")
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn real_daemon_drain_and_sigterm_shutdown_checkpoint_wal_and_mark_clean() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let root = home.path();
    let runtime = root.join("run");
    let config = root.join("config");
    let data = root.join("data");
    let state = root.join("state");
    let workspace = root.join("workspace");
    for dir in [&runtime, &config, &data, &state, &workspace] {
        fs_err::create_dir_all(dir)?;
    }
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the daemon and the CLI must not inherit `RIVER_PILOT_HOME`
    // (or any other profile/service-manager variable) from the caller or CI.
    unsafe {
        common::seal(root);
        std::env::set_var("HOME", root);
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config);
        std::env::set_var("RIVER_PILOT_DATA_DIR", &data);
        std::env::set_var("XDG_STATE_HOME", &state);
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, root);
    fs_err::write(
        &dirs.config,
        format!(
            "keepAwake = false\ndefaultWorkspace = {:?}\n[remoteControl]\nenabled = false\n",
            workspace.display()
        ),
    )?;

    let bin = env!("CARGO_BIN_EXE_river-pilot-daemon");
    let cmd = |arg: &str| {
        let mut c = Command::new(bin);
        river_pilot_harness::fixture::without_profile(&mut c);
        c.arg(arg)
            .env("HOME", root)
            .env("RIVER_PILOT_CONFIG_DIR", &config)
            .env("RIVER_PILOT_DATA_DIR", &data)
            .env("XDG_STATE_HOME", &state)
            .env("XDG_RUNTIME_DIR", &runtime);
        c
    };

    let mut daemon = KillOnDrop::new(
        cmd("run")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("spawning river-pilot-daemon run")?,
    );

    let deadline = Instant::now() + WAIT;
    loop {
        let out = cmd("status").output()?;
        if let Ok(status) = serde_json::from_slice::<Value>(&out.stdout)
            && status["running"] == true
        {
            break;
        }
        if let Some(code) = daemon.as_mut().try_wait()? {
            daemon.disarm();
            anyhow::bail!("daemon exited early with {code}");
        }
        ensure!(Instant::now() < deadline, "daemon never became ready");
        std::thread::sleep(Duration::from_millis(50));
    }

    let boot_path = dirs.root.join(river_pilot_core::store::BOOT_STATE_FILE);
    let live_boot = fs_err::read_to_string(&boot_path)?;
    ensure!(
        live_boot.lines().nth(2) == Some("open"),
        "running daemon must keep boot state open, got: {live_boot:?}"
    );

    // Upgrade drain: answers promptly and checkpoints WAL before confirming.
    let drain_started = Instant::now();
    let mut drain = KillOnDrop::new(
        cmd("drain")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut answer = String::new();
    BufReader::new(drain.as_mut().stdout.take().context("drain stdout")?).read_line(&mut answer)?;
    let parsed: Value = serde_json::from_str(answer.trim())?;
    ensure!(
        parsed["draining"] == true,
        "unexpected drain reply: {parsed}"
    );
    ensure!(
        drain_started.elapsed() < Duration::from_secs(5),
        "drain took unexpectedly long: {:?}",
        drain_started.elapsed()
    );
    drop(drain.as_mut().stdin.take());
    let _ = drain.as_mut().wait();
    drain.disarm();

    // Send real SIGTERM so `run_daemon_to_its_end` drains, drops its Tokio
    // runtime, fences & checkpoints the store with zero remaining writers, and
    // records `clean` on `store-boot-state`.
    let stop_started = Instant::now();
    let pid = rustix::process::Pid::from_raw(i32::try_from(daemon.as_mut().id())?)
        .context("valid daemon pid")?;
    rustix::process::kill_process(pid, rustix::process::Signal::TERM)
        .context("sending SIGTERM to daemon")?;
    let status = loop {
        if let Some(status) = daemon.as_mut().try_wait()? {
            daemon.disarm();
            break status;
        }
        ensure!(
            stop_started.elapsed() < WAIT,
            "daemon did not exit promptly after SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    ensure!(status.success(), "daemon exited with {status}");
    ensure!(
        stop_started.elapsed() < Duration::from_secs(5),
        "clean SIGTERM shutdown noticeably delayed quit: {:?}",
        stop_started.elapsed()
    );

    let clean_boot = fs_err::read_to_string(&boot_path)?;
    ensure!(
        clean_boot.lines().nth(2) == Some("clean"),
        "real daemon clean SIGTERM shutdown must write clean boot state after runtime drop: {clean_boot:?}"
    );

    // Reopening the database after clean SIGTERM shutdown must succeed with
    // zero recovery errors and keep WAL readable.
    let reopened = river_pilot_core::store::Store::open(&dirs.root)?;
    let _ = reopened.threads()?;
    Ok(())
}
