//! The installer's `follow`, asked by a daemon's update-setting pass while
//! the hourly heal holds the installer's lock to restart that daemon, does
//! nothing and returns at once, rather than wait for the lock: the heal's
//! restart waits for the daemon's stop, and the daemon's exit waits for the
//! pass. The daemon then stops at once. The installer here is the real one
//! (`river_pilot_installer::main_with`), run from this test's binary.
#![cfg(target_os = "linux")]
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

mod common;
mod installer_follow;

use anyhow::{Result, ensure};
use installer_follow::{Daemon, installer_args, say};

const TEST: &str = "an_installer_asked_to_follow_never_waits_for_its_lock";

#[test]
fn an_installer_asked_to_follow_never_waits_for_its_lock() -> Result<()> {
    if let Some(args) = installer_args() {
        let follows = args.first().is_some_and(|command| command == "follow");
        let status = river_pilot_installer::main_with(args);
        if follows {
            say(&format!("ended {status}"));
        }
        std::process::exit(status);
    }
    // SAFETY: this is the only test in this binary, and nothing has read
    // the environment yet.
    let daemon = unsafe { Daemon::start(TEST)? };
    let ended = daemon.said.next();
    ensure!(
        ended.as_deref() == Some("ended 0"),
        "the installer did not return at once while another operation held its lock: {ended:?}"
    );
    daemon.stop()
}
