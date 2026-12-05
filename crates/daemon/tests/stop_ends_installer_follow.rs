//! A daemon's stop never waits for the installer an update-setting pass
//! runs. The hourly heal holds the installer's lock while it restarts the
//! daemon, which waits for the daemon to stop; an installer from before
//! `follow` stopped waiting for that lock waits for it meanwhile, and the
//! daemon's exit, which waits for the pass's blocking task, would wait for
//! that installer: none of the three could go on until the service
//! manager's stop timeout killed the daemon. The stop ends the installer
//! instead (`update_setting::stop`).
#![cfg(target_os = "linux")]
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

mod common;
mod installer_follow;

use anyhow::{Result, ensure};
use installer_follow::{Daemon, installer_args, say};

const TEST: &str = "a_stop_never_waits_for_an_installer_that_waits_for_its_lock";

/// An installer from before `follow` stopped waiting for its lock: it has
/// `follow`, and, asked to follow, waits for the lock as `Locked::require`
/// did, however long another operation holds it.
fn installer_from_before(args: &[String]) -> i32 {
    if args == ["supports", "follow"] {
        return 0;
    }
    let home = std::env::var_os("HOME").expect("HOME");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(
            river_pilot_installer::Paths::new(home.into())
                .root
                .join("lock"),
        )
        .expect("opening the installer's lock");
    say("waiting");
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)
        .expect("waiting for the installer's lock");
    0
}

#[test]
fn a_stop_never_waits_for_an_installer_that_waits_for_its_lock() -> Result<()> {
    if let Some(args) = installer_args() {
        std::process::exit(installer_from_before(&args));
    }
    // SAFETY: this is the only test in this binary, and nothing has read
    // the environment yet.
    let daemon = unsafe { Daemon::start(TEST)? };
    ensure!(
        daemon.said.next().as_deref() == Some("waiting"),
        "the installer never waited for its lock"
    );
    daemon.stop()
}
