#![cfg(unix)]
//! A daemon that starts lets go of what threads retired or gone while no
//! sweep ran (one a stop cut short, or the retirements and deletions the
//! store makes as it opens): a simulator only such a thread owned, still in
//! the boot River Pilot started, is shut down.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, ensure};
use river_pilot_daemon::run;

mod common;
mod simulator;

use simulator::{Machine, adb, started, until};

#[tokio::test(flavor = "multi_thread")]
async fn a_starting_daemon_lets_go_of_what_gone_threads_owned() -> Result<()> {
    // A thread this store does not have: gone while no daemon ran.
    // SAFETY: this is the only test in this binary and nothing has read the environment yet.
    let mut machine = unsafe { Machine::owned_by(&["0b0c3f5e-0000-4000-8000-000000000001"])? };
    // The emulator: a process of its own, which ends once its folder is gone.
    let mut emulator = std::process::Command::new("/bin/sh")
        .args(["-c", "while [ -d \"$0\" ]; do sleep 0.1; done"])
        .arg(machine.home.path())
        .spawn()?;
    machine.emulator_is(emulator.id())?;
    let ended = Arc::new(AtomicBool::new(false));
    let reaper = {
        let ended = Arc::clone(&ended);
        std::thread::spawn(move || {
            let _ = emulator.wait();
            ended.store(true, Ordering::SeqCst);
        })
    };
    let daemon = started(&machine.dirs).await?;
    until("shut down the gone thread's emulator", || {
        adb(&machine.log).contains("emu kill")
    })
    .await?;
    until("forget it", || !machine.record.exists()).await?;
    until("end the emulator", || ended.load(Ordering::SeqCst)).await?;
    river_pilot_harness::stop_signal::report_from_this_process(
        rustix::process::Signal::TERM.as_raw(),
    )?;
    ensure!(
        simulator::stopped(daemon).await? == run::Stopped::Done,
        "the daemon did not stop"
    );
    reaper.join().expect("the reaper");
    Ok(())
}
