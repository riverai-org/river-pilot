#![cfg(unix)]
//! Only a live process is ever waited on: one of this app's that held the
//! store and was killed (SIGKILL) has let it go at once, by the kernel, and
//! a daemon starting after it takes the store without waiting.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    io::BufRead,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use river_pilot_daemon::{Dirs, control, run};

mod common;

const WAIT: Duration = Duration::from_secs(20);

/// The environment variable that turns this binary into a holder of the
/// store at its value: `holds_the_store`.
const HOLD: &str = "RIVER_PILOT_TEST_HOLD_STORE";

/// Run by `a_killed_holder_is_never_waited_on`, in a process of its own
/// (this same binary, so this app's): takes the store's lock as a daemon
/// does, says so, and holds it until killed.
#[test]
#[ignore = "a helper the test below runs in a process of its own"]
fn holds_the_store() {
    let Some(root) = std::env::var_os(HOLD) else {
        return;
    };
    let _held = river_pilot_core::store::Exclusive::acquire(
        std::path::Path::new(&root),
        "river-pilot-daemon",
    )
    .expect("taking the store's lock");
    println!("held");
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_holder_is_never_waited_on() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    // SAFETY: the helper above runs only in a process of its own, so this
    // is the only test in this process and nothing has read the environment
    // yet; the daemon must not touch the user's directories, nor reach the
    // user manager over the session bus.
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
    let log = common::capture_log("river_pilot_daemon=info")?;

    // This app's process holds the store, and is killed.
    let mut holder = std::process::Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "holds_the_store", "--nocapture"])
        .env(HOLD, &dirs.root)
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let mut said = String::new();
    let mut lines = std::io::BufReader::new(holder.stdout.take().context("its output")?);
    while !said.contains("held") {
        said.clear();
        ensure!(
            lines.read_line(&mut said)? > 0,
            "the holder never took the store"
        );
    }
    let lock_path = dirs.root.join("store.lock");
    assert_eq!(river_pilot_core::store::lock_held(&lock_path), Some(true));
    holder.kill()?;
    holder.wait()?;
    // Let go at once, by the kernel: nothing of the holder runs to do it.
    assert_eq!(river_pilot_core::store::lock_held(&lock_path), Some(false));
    // What a daemon killed while it waited for the holder left behind says
    // nothing, and the next start clears it.
    let note = dirs.root.join("store-wait.json");
    fs_err::write(
        &note,
        serde_json::json!({
            "waiter": holder.id(),
            "holder": holder.id(),
            "text": "Waiting for the previous River Pilot daemon (pid 1) to exit",
        })
        .to_string(),
    )?;
    assert_eq!(run::waiting_for_store(&dirs.root), None);

    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move {
            run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none()).await
        })
    };
    let deadline = Instant::now() + WAIT;
    while control::status(&dirs)["running"] != true {
        ensure!(Instant::now() < deadline, "the daemon never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let text = log.text();
    assert!(!text.contains("Waiting for"), "it waited:\n{text}");
    assert!(!note.exists(), "the start cleared what was left");
    // A stop from this process itself: from outside the daemon's tools, so
    // obeyed (a child of this process would be one of its tool commands).
    // Reported to the daemon, not sent with kill(2): on macOS a child of
    // this process exiting before the signal is delivered, as the daemon's
    // programs do, takes its sender's place, and the daemon refuses a stop
    // whose sender it cannot see (`stop_signal::report_from_this_process`).
    river_pilot_harness::stop_signal::report_from_this_process(
        rustix::process::Signal::TERM.as_raw(),
    )?;
    let stopped = match tokio::time::timeout(WAIT, daemon).await {
        Ok(joined) => joined??,
        Err(elapsed) => {
            // What held the stop up, for whoever reads the failure.
            eprintln!(
                "the stop took over {WAIT:?}; the daemon's log:\n{}",
                log.text()
            );
            eprintln!("{}", common::stack_sample());
            return Err(elapsed.into());
        }
    };
    assert_eq!(stopped, run::Stopped::Done);
    Ok(())
}
