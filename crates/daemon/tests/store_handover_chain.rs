#![cfg(unix)]
//! A daemon starting waits through each stopping daemon of this app in
//! turn: when the one it waited for exits and another, also stopping, has
//! taken the store meanwhile, it waits for that one too, naming it.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use anyhow::{Result, ensure};
use river_pilot_daemon::run;

mod common;
mod handover;

#[test]
#[ignore = "a helper the test runs in a process of its own"]
fn hold_the_store_lock() {
    handover::serve();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_waits_through_a_chain_of_stopping_holders() -> Result<()> {
    // SAFETY: the only test of this binary, besides the helper, which runs
    // in a process of its own.
    let (_home, dirs, log) = unsafe { handover::machine()? };
    let lock = dirs.root.join("store.lock");
    let mut first = handover::Holder::holding(&lock, "river-pilot-daemon (pid {pid}), stopping")?;
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move {
            run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none()).await
        })
    };
    log.wait_for(&handover::waiting_for(first.pid())).await?;

    // A second stopping daemon takes the store as the first lets it go, and
    // only then does the first exit.
    let mut second = handover::Holder::start(&lock, "river-pilot-daemon (pid {pid}), stopping")?;
    first.release()?;
    second.held()?;
    let after = log.text().len();
    first.exit()?;
    log.wait_for(&handover::waiting_for(second.pid())).await?;
    ensure!(
        !daemon.is_finished(),
        "the daemon did not wait for the second"
    );
    ensure!(
        !log.text()[after..].contains("took the store"),
        "the daemon took a store the second holds"
    );

    second.exit()?;
    handover::answering(&dirs).await?;
    log.wait_for("took the store once its holder let it go")
        .await?;
    handover::stop(daemon).await
}
