//! A stop whose sender the kernel lost. On macOS a process has one sender
//! slot, not one for each signal, and a child's exit between a stop being
//! sent and being delivered takes it: the stop's handler is given that
//! child's pid, with a child's `si_code`. The stop is then from an unknown
//! sender, refused, and never taken for that child's. Linux keeps each
//! pending signal's own sender.

#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::Duration;

use anyhow::{Result, ensure};
use nix::{
    libc,
    sys::signal::{SigSet, SigmaskHow, Signal, pthread_sigmask},
};
use river_pilot_harness::stop_signal;

const WAIT: Duration = Duration::from_secs(10);

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_exits_before_a_stop_is_delivered_is_never_taken_for_its_sender() -> Result<()>
{
    let mut stops = stop_signal::listen()?;
    // This process stops itself, the stop held on this thread: sent, not
    // delivered.
    let mut held = SigSet::empty();
    held.add(Signal::SIGTERM);
    pthread_sigmask(SigmaskHow::SIG_BLOCK, Some(&held), None)?;
    // SAFETY: pthread_kill on the calling thread, with a valid signal.
    let sent = unsafe { libc::pthread_kill(libc::pthread_self(), libc::SIGTERM) };
    ensure!(sent == 0, "sending SIGTERM to this thread: {sent}");
    // A child exits meanwhile: its exit seen, not reaped.
    let mut child = std::process::Command::new("true").spawn()?;
    let child_pid = i32::try_from(child.id())?;
    // SAFETY: an all-zero siginfo is a valid value for waitid to fill in.
    let mut seen: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: waitid on this process's own child, into `seen`.
    let waited = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id() as libc::id_t,
            &mut seen,
            libc::WEXITED | libc::WNOWAIT,
        )
    };
    ensure!(
        waited == 0,
        "waiting for the child to exit: {}",
        std::io::Error::last_os_error()
    );
    // Delivered now, on this thread, before this returns.
    pthread_sigmask(SigmaskHow::SIG_UNBLOCK, Some(&held), None)?;
    child.wait()?;

    let stop = tokio::time::timeout(WAIT, stops.next()).await??;
    ensure!(stop.signal == Signal::SIGTERM, "{stop:?}");
    ensure!(
        stop.sender.pid != child_pid,
        "the child that exited was taken for the stop's sender: {}",
        stop.sender
    );
    if cfg!(target_os = "macos") {
        // The child's exit took the sender's place.
        ensure!(
            stop.sender.pid == -1
                && !stop.sender.stops()
                && stop
                    .sender
                    .to_string()
                    .contains(&format!("child {child_pid}")),
            "{}",
            stop.sender
        );
    } else {
        ensure!(
            stop.sender.pid == i32::try_from(std::process::id())? && stop.sender.stops(),
            "{}",
            stop.sender
        );
    }
    Ok(())
}
