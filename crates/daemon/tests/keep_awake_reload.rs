#![cfg(unix)]
//! A settings change inside the keep-awake linger after an agent's turn,
//! made by hand: the config watcher reloads it on its own thread, which
//! has no Tokio runtime, and tells the daemon's sleep assertion that no
//! agent works. On macOS that thread is the FSEvents callback, where a
//! panic aborts the process: the release the linger ends in was spawned on
//! the caller's runtime, and the daemon aborted. It must apply the change
//! and go on, its assertion lingering (`keep_awake`, which says how the
//! test observes an abort, and why on Linux it is a control).
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use anyhow::{Result, ensure};

mod common;
mod keep_awake;

use keep_awake::{Daemon, Machine};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "the daemon of the test beside it, in a process of its own"]
async fn daemon() -> Result<()> {
    keep_awake::serve().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_settings_reload_inside_the_keep_awake_linger_leaves_the_daemon_running() -> Result<()> {
    // SAFETY: `daemon` runs only in a process of its own, so this is the
    // only test in this process and nothing has read the environment yet.
    let machine = unsafe { Machine::new()? };
    let mut daemon = Daemon::start(&machine)?;
    let mut link = keep_awake::after_a_turn(&machine, &mut daemon).await?;

    machine.edit("defaultEffort = \"low\"\n")?;
    if let Err(error) = link.applied_idle("low").await {
        anyhow::bail!(
            "the reload did not apply whole ({error:#}): {}",
            daemon.report()
        );
    }
    ensure!(daemon.running(), "{}", daemon.report());
    if cfg!(target_os = "macos") {
        // Still the one assertion the turn took, lingering.
        keep_awake::held(&machine, &daemon)?;
    }
    Ok(())
}
