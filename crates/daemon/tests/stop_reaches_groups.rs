#![cfg(unix)]
//! The daemon's stop reaches the programs it runs in process groups of their
//! own (a git, a gh), as it did when they shared its group: a hung one gets
//! SIGTERM, ends, and its owner reaps it, so it cannot hold up the stop. It
//! says it is stopping on the store's lock before it waits on the registry
//! of live groups to pass the stop on.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    io::BufRead,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use common::run;
use river_pilot_daemon::{Dirs, control};
use river_pilot_harness::environment::{Grouped, Leftovers};

mod common;

/// The test's own bound on what it waits for, never a limit of the code.
const WAIT: Duration = Duration::from_secs(20);

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_reaches_a_hung_program_in_a_group_of_its_own() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the daemon must not touch the user's directories,
    // nor reach the user manager over the session bus.
    unsafe {
        common::seal(home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.path().join("data"));
        std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, home.path());
    fs_err::create_dir_all(&dirs.root)?;
    fs_err::write(&dirs.config, "keepAwake = false\n")?;
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };
    let deadline = Instant::now() + WAIT;
    while control::status(&dirs)["running"] != true {
        ensure!(Instant::now() < deadline, "the daemon never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // A git stand-in that hangs, as one behind an fsmonitor hook might, in
    // a group of its own as the daemon runs every git: it says when it is
    // waiting, and records the SIGTERM it gets.
    let terminated = home.path().join("terminated");
    let mut command = Grouped::new("/bin/sh");
    command
        .arg("-c")
        .arg("trap 'echo terminated > \"$TERMINATED\"; kill $sleeper; exit 143' TERM\nsleep 300 </dev/null >/dev/null 2>&1 &\nsleeper=$!\necho waiting\nwait $sleeper")
        .env("TERMINATED", &terminated);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut owned = command.spawn_owned(Leftovers::Kill)?;
    let mut said = String::new();
    std::io::BufReader::new(owned.take_stdout().expect("piped stdout")).read_line(&mut said)?;
    ensure!(said.trim() == "waiting", "the stand-in said {said:?}");
    // Its owner waits on a thread of its own, as a blocking caller would.
    let (sender, reaped) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let status = owned.wait_exited().and_then(|()| owned.reap());
        let _ = sender.send(status);
    });

    // The registry of live groups held, as an owner holds it while it
    // reaps: the stop waits for it to pass the signal on, but says it is
    // stopping on the store's lock first, where a starting daemon reads it
    // and waits for this one to leave rather than fail.
    let held = river_pilot_process::hold_live_groups();

    // A stop from outside: this process, which is the daemon's, stops it.
    // Reported to the daemon, not sent with kill(2): on macOS a child of
    // this process exiting before the signal is delivered, as the daemon's
    // programs do, takes its sender's place, and the daemon refuses a stop
    // whose sender it cannot see (`stop_signal::report_from_this_process`).
    river_pilot_harness::stop_signal::report_from_this_process(
        rustix::process::Signal::TERM.as_raw(),
    )?;
    let lock = dirs.root.join("store.lock");
    let deadline = Instant::now() + WAIT;
    loop {
        let said = fs_err::read_to_string(&lock).unwrap_or_default();
        if said.trim_end().ends_with("stopping") {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "the store's lock never said stopping while the stop waited on the live groups: {said:?}"
        );
        // On this thread, not the runtime's timer: a stop blocked on the
        // registry holds one of the runtime's threads.
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !terminated.exists(),
        "the stop reached the program while the registry was held"
    );
    drop(held);
    let status = tokio::task::spawn_blocking(move || reaped.recv_timeout(WAIT)).await?;
    let status =
        status.map_err(|_| anyhow::anyhow!("the stop never reached the hung program"))??;
    assert_eq!(status.code(), Some(143), "{status:?}");
    assert!(terminated.exists(), "the program got no SIGTERM");
    tokio::time::timeout(WAIT, daemon).await???;
    Ok(())
}
