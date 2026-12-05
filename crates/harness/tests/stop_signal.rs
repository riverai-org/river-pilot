//! The stop signals a process takes over (`stop_signal`): each comes with
//! its sender as far as it can still be seen, and none is lost behind a
//! flood of others.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]
#![cfg(unix)]

use std::time::Duration;

use anyhow::Result;
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use river_pilot_harness::stop_signal;

const WAIT: Duration = Duration::from_secs(10);

/// Sends `signal` to the calling thread, whose handler runs before this
/// returns.
fn to_this_thread(signal: Signal) {
    // SAFETY: pthread_kill on the calling thread, with a valid signal.
    let sent = unsafe { nix::libc::pthread_kill(nix::libc::pthread_self(), signal as i32) };
    assert_eq!(sent, 0, "sending {signal} to this thread");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gone_sender_stops_nothing_and_a_flood_hides_no_stop() -> Result<()> {
    let mut stops = stop_signal::listen()?;

    // A sender gone, and reaped, before its stop is read, as a `pkill` or a
    // one-shot `kill` may be: it cannot be told from a tool command.
    let status = std::process::Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()?;
    assert!(status.success());
    let stop = tokio::time::timeout(WAIT, stops.next()).await??;
    assert_eq!(stop.signal, Signal::SIGTERM);
    assert!(
        matches!(stop.sender.origin, stop_signal::Origin::Unidentified(_)),
        "{:?}",
        stop.sender
    );
    assert!(!stop.sender.stops(), "{:?}", stop.sender);

    // A sender still there and no descendant, as the service manager is:
    // its stop stops.
    kill(Pid::this(), Signal::SIGINT)?;
    let stop = tokio::time::timeout(WAIT, stops.next()).await??;
    assert_eq!(stop.signal, Signal::SIGINT);
    assert!(stop.sender.stops(), "{:?}", stop.sender);

    // More SIGTERMs than the pipe holds, then one SIGINT: the SIGINT comes
    // ahead of the backlog, and the loss is counted. Each is sent to this
    // thread, whose handler runs before the call returns: sent to the
    // process, a pending one would absorb the next, and none fill the pipe.
    for _ in 0..20_000 {
        to_this_thread(Signal::SIGTERM);
    }
    to_this_thread(Signal::SIGINT);
    let mut first = Vec::new();
    for _ in 0..2 {
        first.push(tokio::time::timeout(WAIT, stops.next()).await??.signal);
    }
    assert!(first.contains(&Signal::SIGINT), "{first:?}");
    assert!(stops.lost() > 0);

    // A flood that goes on, one SIGTERM more before every read, starves no
    // SIGINT either.
    for _ in 0..20_000 {
        to_this_thread(Signal::SIGTERM);
    }
    to_this_thread(Signal::SIGINT);
    let mut read = Vec::new();
    for _ in 0..4 {
        to_this_thread(Signal::SIGTERM);
        read.push(tokio::time::timeout(WAIT, stops.next()).await??.signal);
    }
    assert!(read.contains(&Signal::SIGINT), "{read:?}");
    Ok(())
}
