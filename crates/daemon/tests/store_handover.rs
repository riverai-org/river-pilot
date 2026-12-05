#![cfg(unix)]
//! A daemon starting while another daemon of this app still holds the store
//! on its way out (its lock says it is stopping) waits for that process to
//! exit, however long that takes, and says so in its log and for a window
//! connecting meanwhile; it does not fail.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::Duration;

use anyhow::Result;
use river_pilot_daemon::run;

mod common;
mod handover;

#[test]
#[ignore = "a helper the test runs in a process of its own"]
fn hold_the_store_lock() {
    handover::serve();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_waits_for_a_stopping_daemon_of_this_app_to_exit() -> Result<()> {
    // SAFETY: the only test of this binary, besides the helper, which runs
    // in a process of its own.
    let (_home, dirs, log) = unsafe { handover::machine()? };
    // Another daemon of this app holds the store, saying it is stopping.
    let lock = dirs.root.join("store.lock");
    let previous = handover::Holder::holding(&lock, "river-pilot-daemon (pid {pid}), stopping")?;
    let pid = previous.pid();
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move {
            run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none()).await
        })
    };
    let waiting = handover::waiting_for(pid);
    log.wait_for(&waiting).await?;
    assert_eq!(
        run::waiting_for_store(&dirs.root).as_deref(),
        Some(waiting.as_str()),
        "a window connecting meanwhile is told"
    );
    // However long the holder takes: still waiting, not failed.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!daemon.is_finished(), "the daemon gave up waiting");

    previous.exit()?;
    handover::answering(&dirs).await?;
    log.wait_for("took the store once its holder let it go")
        .await?;
    assert_eq!(
        run::waiting_for_store(&dirs.root),
        None,
        "nothing waits any more"
    );
    handover::stop(daemon).await
}
