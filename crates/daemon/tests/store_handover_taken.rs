#![cfg(unix)]
//! A daemon waits only for the process it saw stopping. When that one exits
//! and a daemon of this app that is not stopping (one serving another
//! control socket, say) has taken the store meanwhile, the start fails at
//! once, naming it, rather than waiting for a daemon that is not leaving.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use river_pilot_daemon::run;

mod common;
mod handover;

#[test]
#[ignore = "a helper the test runs in a process of its own"]
fn hold_the_store_lock() {
    handover::serve();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_healthy_daemon_that_takes_the_store_meanwhile_fails_the_start() -> Result<()> {
    // SAFETY: the only test of this binary, besides the helper, which runs
    // in a process of its own.
    let (_home, dirs, log) = unsafe { handover::machine()? };
    let lock = dirs.root.join("store.lock");
    let mut stopping =
        handover::Holder::holding(&lock, "river-pilot-daemon (pid {pid}), stopping")?;
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move {
            run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none()).await
        })
    };
    log.wait_for(&handover::waiting_for(stopping.pid())).await?;

    // A healthy daemon of this app takes the store as the stopping one lets
    // it go, and only then does the stopping one exit.
    let mut healthy = handover::Holder::start(&lock, "river-pilot-daemon (pid {pid})")?;
    stopping.release()?;
    healthy.held()?;
    let exited = Instant::now();
    stopping.exit()?;
    let error = tokio::time::timeout(handover::WAIT, daemon)
        .await
        .context("the daemon waited for a daemon that is not leaving")??
        .err()
        .context("the daemon started beside a daemon that holds the store")?;
    let said = format!("{error:#}");
    ensure!(
        said.contains(&format!(
            "is open by river-pilot-daemon (pid {})",
            healthy.pid()
        )),
        "{said}"
    );
    ensure!(said.contains("this app's, and is not stopping"), "{said}");
    ensure!(
        exited.elapsed() < Duration::from_secs(5),
        "it took {:?} to fail",
        exited.elapsed()
    );
    ensure!(
        run::waiting_for_store(&dirs.root).is_none(),
        "it no longer says it waits"
    );
    Ok(())
}
