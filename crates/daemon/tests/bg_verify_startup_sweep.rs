//! Target-only daemon startup after a reboot sweeps abandoned prior-boot
//! background SQLite verification snapshots (`.threads.sqlite.bg-verify-*`)
//! off the serving path, while strictly leaving same-boot snapshots and active
//! `flock`-locked verifiers untouched.
#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "integration test spawns the real river-pilot-daemon binary"
)]

use std::{
    io::{BufRead, BufReader},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use river_pilot_daemon::bg_verify_sweep::STARTUP_SWEEP_DONE_LOG;

fn daemon_cmd(home: &Path, runtime: &Path, data: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"));
    cmd.env_clear()
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_DATA_HOME", data)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("RIVER_PILOT_TEST_USER_RUNTIME_DIR", runtime)
        .env("RIVER_PILOT_TEST_MODE", "1");
    cmd
}

#[test]
fn target_only_daemon_startup_after_reboot_sweeps_prior_boot_snapshot_and_leaves_same_boot_and_locked()
-> Result<()> {
    // Keep socket path under Unix SUN_LEN (108 bytes).
    let base = tempfile::Builder::new().prefix("rpbg").tempdir()?;
    let home = base.path().join("h");
    let runtime = base.path().join("r");
    let data_home = base.path().join("d");
    let data_dir = data_home.join("river-pilot");
    fs_err::create_dir_all(&home)?;
    fs_err::create_dir_all(&runtime)?;
    fs_err::create_dir_all(&data_dir)?;

    let live_pid = std::process::id();

    // 1. Prior-boot abandoned snapshot (mismatched `boot_id`, dead PID) + sidecars.
    let prior_dead = data_dir.join(".threads.sqlite.bg-verify-99999999-1001");
    let prior_dead_wal = data_dir.join(".threads.sqlite.bg-verify-99999999-1001-wal");
    let prior_dead_owner = data_dir.join(".threads.sqlite.bg-verify-99999999-1001.owner");
    let prior_dead_lock = data_dir.join(".threads.sqlite.bg-verify-99999999-1001.lock");
    fs_err::write(&prior_dead, b"abandoned-post-reboot-snapshot")?;
    fs_err::write(&prior_dead_wal, b"abandoned-wal")?;
    fs_err::write(
        &prior_dead_owner,
        b"{\"creator_pid\":99999999,\"created_at\":1,\"boot_id\":\"00000000-prior-boot\"}",
    )?;
    fs_err::write(&prior_dead_lock, b"")?;

    // 2. Prior-boot snapshot whose creator PID was reused by this LIVE process!
    let prior_reused = data_dir.join(format!(".threads.sqlite.bg-verify-{live_pid}-1002"));
    let prior_reused_owner =
        data_dir.join(format!(".threads.sqlite.bg-verify-{live_pid}-1002.owner"));
    let prior_reused_lock =
        data_dir.join(format!(".threads.sqlite.bg-verify-{live_pid}-1002.lock"));
    fs_err::write(&prior_reused, b"prior-boot-reused-pid")?;
    fs_err::write(
        &prior_reused_owner,
        format!(
            "{{\"creator_pid\":{live_pid},\"created_at\":1,\"boot_id\":\"00000000-prior-boot\"}}"
        ),
    )?;

    // 3. Same-boot snapshot (current `boot_id`, even with dead PID and old timestamp) -> NEVER touched!
    let cur_boot = {
        #[cfg(target_os = "linux")]
        {
            fs_err::read_to_string("/proc/sys/kernel/random/boot_id")?
                .trim()
                .to_owned()
        }
        #[cfg(target_os = "macos")]
        {
            let out = Command::new("/usr/sbin/sysctl")
                .args(["-n", "kern.bootsessionuuid"])
                .output()?;
            String::from_utf8(out.stdout)?.trim().to_owned()
        }
    };
    let same_boot = data_dir.join(".threads.sqlite.bg-verify-99999999-2002");
    let same_boot_owner = data_dir.join(".threads.sqlite.bg-verify-99999999-2002.owner");
    fs_err::write(&same_boot, b"same-boot-snapshot")?;
    fs_err::write(
        &same_boot_owner,
        format!("{{\"creator_pid\":99999999,\"created_at\":1,\"boot_id\":\"{cur_boot}\"}}"),
    )?;

    // 4. Active verifier holding exclusive `flock` on `.lock` (even with prior `boot_id`).
    let active = data_dir.join(".threads.sqlite.bg-verify-88888888-3003");
    let active_owner = data_dir.join(".threads.sqlite.bg-verify-88888888-3003.owner");
    let active_lock_path = data_dir.join(".threads.sqlite.bg-verify-88888888-3003.lock");
    fs_err::write(&active, b"active-verifier-snapshot")?;
    fs_err::write(
        &active_owner,
        b"{\"creator_pid\":88888888,\"created_at\":1,\"boot_id\":\"00000000-prior-boot\"}",
    )?;
    let active_lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&active_lock_path)?;
    rustix::fs::flock(
        &active_lock,
        rustix::fs::FlockOperation::NonBlockingLockExclusive,
    )?;

    // Start the real target-only `river-pilot-daemon run` process (no bridge present).
    let mut daemon = daemon_cmd(&home, &runtime, &data_home)
        .arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;

    enum DaemonEvent {
        SweepDone,
        Running,
    }
    let stderr = daemon
        .stderr
        .take()
        .context("river-pilot-daemon stderr must be piped")?;
    let stderr_buf = Arc::new(Mutex::new(String::new()));
    let stderr_buf_reader = Arc::clone(&stderr_buf);
    let (event_tx, event_rx) = mpsc::channel();
    let stderr_reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
            if line.contains(STARTUP_SWEEP_DONE_LOG) {
                let _ = event_tx.send(DaemonEvent::SweepDone);
            }
            if line.contains("river-pilot-daemon running") {
                let _ = event_tx.send(DaemonEvent::Running);
            }
            if let Ok(mut buf) = stderr_buf_reader.lock() {
                buf.push_str(&line);
            }
            line.clear();
        }
    });

    struct DaemonGuard {
        child: Option<std::process::Child>,
        stderr_reader: Option<std::thread::JoinHandle<()>>,
    }
    impl DaemonGuard {
        fn stop(&mut self) {
            if let Some(mut c) = self.child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            if let Some(reader) = self.stderr_reader.take() {
                let _ = reader.join();
            }
        }
    }
    impl Drop for DaemonGuard {
        fn drop(&mut self) {
            self.stop();
        }
    }
    let mut daemon_guard = DaemonGuard {
        child: Some(daemon),
        stderr_reader: Some(stderr_reader),
    };
    let captured_stderr = || stderr_buf.lock().map(|buf| buf.clone()).unwrap_or_default();

    // Wait for BOTH the daemon control socket to become ready AND the
    // off-serving-path startup sweep task to finish its entire pass (not just
    // the base snapshot unlinks, which precede sidecar removal and later
    // entries in `sweep_prior_boot_snapshots`).
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut sweep_done = false;
    let mut daemon_running = false;
    let mut daemon_ready = false;
    let mut probe_status = false;
    while Instant::now() < deadline && !(sweep_done && daemon_ready) {
        if let Some(status) = daemon_guard.child.as_mut().unwrap().try_wait()? {
            daemon_guard.stop();
            bail!(
                "river-pilot-daemon exited early with {status}\nstderr:\n{}",
                captured_stderr()
            );
        }
        if probe_status && !daemon_ready {
            probe_status = false;
            let out = daemon_cmd(&home, &runtime, &data_home)
                .arg("status")
                .output()?;
            if out.status.success() {
                daemon_ready = true;
                continue;
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let wait = if daemon_running && !daemon_ready {
            remaining.min(Duration::from_millis(25))
        } else {
            remaining.min(Duration::from_millis(250))
        };
        match event_rx.recv_timeout(wait) {
            Ok(DaemonEvent::SweepDone) => sweep_done = true,
            Ok(DaemonEvent::Running) => {
                daemon_running = true;
                probe_status = true;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !daemon_ready {
                    probe_status = true;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // Stderr reached EOF; wait briefly for the exiting child's status.
                if let Some(status) = daemon_guard.child.as_mut().unwrap().try_wait()? {
                    daemon_guard.stop();
                    bail!(
                        "river-pilot-daemon exited early with {status}\nstderr:\n{}",
                        captured_stderr()
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    ensure!(
        daemon_ready,
        "river-pilot-daemon never became ready\nstderr:\n{}",
        captured_stderr()
    );
    ensure!(
        sweep_done,
        "startup sweep never reported completion\nstderr:\n{}",
        captured_stderr()
    );
    ensure!(
        !prior_dead.exists()
            && !prior_dead_wal.exists()
            && !prior_dead_owner.exists()
            && !prior_dead_lock.exists(),
        "prior-boot abandoned snapshot and sidecars must be reclaimed at target startup\nstderr:\n{}",
        captured_stderr()
    );
    ensure!(
        !prior_reused.exists() && !prior_reused_owner.exists() && !prior_reused_lock.exists(),
        "prior-boot snapshot with reused live PID must be reclaimed at target startup\nstderr:\n{}",
        captured_stderr()
    );
    ensure!(
        same_boot.exists() && same_boot_owner.exists(),
        "same-boot snapshot must never be touched by target startup sweep"
    );
    ensure!(
        active.exists() && active_owner.exists() && active_lock_path.exists(),
        "active flock-locked verifier snapshot must remain untouched"
    );
    ensure!(
        data_dir.join("threads.sqlite").exists(),
        "live threads.sqlite database must remain intact"
    );

    daemon_guard.stop();
    rustix::fs::flock(&active_lock, rustix::fs::FlockOperation::Unlock)?;
    drop(active_lock);
    Ok(())
}
