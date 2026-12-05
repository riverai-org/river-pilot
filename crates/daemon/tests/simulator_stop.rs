#![cfg(unix)]
//! A daemon that stops, as for an upgrade, shuts down no simulator River Pilot
//! booted: the record of what it booted, and for whom, outlives it. And the
//! Simulator pane's lifecycle calls reach the daemon on this computer.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use anyhow::{Result, ensure};
use river_pilot_core::simulator::lifecycle::LIFECYCLE_CAPABILITY;
use river_pilot_daemon::run;
use serde_json::json;

mod common;
mod simulator;

use simulator::{DEVICE, Machine, started};

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_stops_shuts_down_no_simulator() -> Result<()> {
    // SAFETY: this is the only test in this binary and nothing has read the environment yet.
    let machine = unsafe { Machine::new()? };
    let daemon = started(&machine.dirs).await?;
    let mut window = machine.window().await?;
    ensure!(
        window.hello["capabilities"]
            .as_array()
            .is_some_and(|list| list.iter().any(|c| c == LIFECYCLE_CAPABILITY)),
        "the daemon does not say it keeps the simulators' lifecycle: {}",
        window.hello
    );
    // The window's calls reach the record: a second window attaches to the device and detaches
    // again, which, another owner having it, only lets that window go.
    let other = format!("pane:{}", uuid::Uuid::new_v4());
    let ask = |op: &str, owner: &str, generation: u64| json!({"request": "simulator_lifecycle", "op": op, "udid": DEVICE, "owner": owner, "generation": generation});
    window.call(1, ask("attach", &other, 1)).await?;
    let attached = machine.saved("attached")?;
    ensure!(
        attached["devices"][DEVICE]["owners"]
            .as_array()
            .is_some_and(|owners| owners.iter().any(|owner| *owner == other)),
        "the attach did not reach the record: {attached}"
    );
    window.call(2, ask("detach", &other, 2)).await?;
    machine.not_shut_down("the detach")?;
    // A thread's id is not a window.
    ensure!(
        window
            .call(3, ask("attach", "0b0c3f5e-0000-4000-8000-000000000001", 3))
            .await
            .is_err(),
        "a call as a thread was taken"
    );
    drop(window);

    river_pilot_harness::stop_signal::report_from_this_process(
        rustix::process::Signal::TERM.as_raw(),
    )?;
    ensure!(
        machine
            .stopped_shutting_nothing_down(daemon, "a stopping daemon")
            .await?
            == run::Stopped::Done,
        "the daemon did not stop"
    );
    Ok(())
}
