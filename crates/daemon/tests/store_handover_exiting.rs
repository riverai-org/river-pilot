#![cfg(unix)]
//! A lock that names a process which has already exited, a zombie, is never
//! waited on: a zombie has closed its files, so another process holds the
//! lock, and nothing proves that one is leaving. The start fails at once,
//! naming what it found.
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
async fn a_lock_naming_a_zombie_is_never_waited_on() -> Result<()> {
    // SAFETY: the only test of this binary, besides the helper, which runs
    // in a process of its own.
    let (_home, dirs, log) = unsafe { handover::machine()? };
    // A process that has exited and is not yet reaped.
    let mut zombie = std::process::Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()?;
    let pid = zombie.id();
    // Until it has exited, left unreaped: not merely on its way out, which
    // is a process that is exiting.
    rustix::process::waitid(
        rustix::process::WaitId::Pid(
            rustix::process::Pid::from_raw(i32::try_from(pid)?).context("its pid")?,
        ),
        rustix::process::WaitIdOptions::EXITED | rustix::process::WaitIdOptions::NOWAIT,
    )?;
    ensure!(
        river_pilot_daemon::owner::executable_of(pid).is_none(),
        "it shows no executable"
    );
    ensure!(
        river_pilot_daemon::owner::running(pid),
        "the kernel still knows it"
    );
    ensure!(
        !river_pilot_daemon::owner::exiting(pid),
        "a zombie is not exiting"
    );
    // Another process holds the lock, naming the zombie.
    let lock = dirs.root.join("store.lock");
    let _holder = handover::Holder::holding(&lock, &format!("river-pilot-daemon (pid {pid})"))?;
    let started = Instant::now();
    let error = tokio::time::timeout(
        handover::WAIT,
        run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none()),
    )
    .await
    .context("the daemon waited on a zombie")?
    .err()
    .context("the daemon started beside a holder of its store")?;
    let said = format!("{error:#}");
    ensure!(
        said.contains(&format!("{pid}, shows no executable")),
        "{said}"
    );
    ensure!(
        started.elapsed() < Duration::from_secs(5),
        "it took {:?}",
        started.elapsed()
    );
    ensure!(!log.text().contains("Waiting for"), "it waited");
    zombie.wait()?;
    Ok(())
}
