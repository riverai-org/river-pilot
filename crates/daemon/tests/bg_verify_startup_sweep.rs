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
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Result, bail, ensure};

fn daemon_cmd(home: &Path, runtime: &Path, data: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"));
    cmd.env_clear()
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_DATA_HOME", data)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"));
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
    let daemon = daemon_cmd(&home, &runtime, &data_home)
        .arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;

    struct KillOnDrop(Option<std::process::Child>);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    let mut daemon_guard = KillOnDrop(Some(daemon));

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut daemon_ready = false;
    while Instant::now() < deadline {
        if let Some(status) = daemon_guard.0.as_mut().unwrap().try_wait()? {
            bail!("river-pilot-daemon exited early with {status}");
        }
        if !daemon_ready {
            let out = daemon_cmd(&home, &runtime, &data_home)
                .arg("status")
                .output()?;
            if out.status.success() {
                daemon_ready = true;
            }
        }
        if daemon_ready && !prior_dead.exists() && !prior_reused.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    ensure!(daemon_ready, "river-pilot-daemon never became ready");
    ensure!(
        !prior_dead.exists()
            && !prior_dead_wal.exists()
            && !prior_dead_owner.exists()
            && !prior_dead_lock.exists(),
        "prior-boot abandoned snapshot and sidecars must be reclaimed at target startup"
    );
    ensure!(
        !prior_reused.exists() && !prior_reused_owner.exists(),
        "prior-boot snapshot with reused live PID must be reclaimed at target startup"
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

    if let Some(mut child) = daemon_guard.0.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    rustix::fs::flock(&active_lock, rustix::fs::FlockOperation::Unlock)?;
    drop(active_lock);
    Ok(())
}
