#![cfg(unix)]
//! A daemon that stops to be started again (here to delete local history; an
//! update restarts it the same way) shuts down no simulator River Pilot booted.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use anyhow::{Result, ensure};
use river_pilot_daemon::run;
use serde_json::json;

mod common;
mod simulator;

use simulator::{Machine, started};

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_restarts_shuts_down_no_simulator() -> Result<()> {
    // SAFETY: this is the only test in this binary and nothing has read the environment yet.
    let machine = unsafe { Machine::new()? };
    let daemon = started(&machine.dirs).await?;
    let mut window = machine.window().await?;
    window
        .call(
            1,
            json!({"request": "backend", "method": "delete_local_history", "params": {"id": uuid::Uuid::new_v4().to_string()}}),
        )
        .await?;
    ensure!(
        machine
            .stopped_shutting_nothing_down(daemon, "a restarting daemon")
            .await?
            == run::Stopped::Restart,
        "the daemon did not stop to be started again"
    );
    Ok(())
}
