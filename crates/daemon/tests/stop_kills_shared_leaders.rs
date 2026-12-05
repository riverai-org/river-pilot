#![cfg(unix)]
//! The daemon's stop reaches a program whose group may serve others
//! (`Leftovers::Shared`: an ssh, whose group holds the proxy a shared master
//! it made carries its connection over) at its leader alone: at the very end
//! of the daemon's process (`run_daemon_to_its_end`), a leader that let the
//! stop's SIGTERM go by is killed, and neither the SIGTERM nor the kill
//! reaches its group. (That the SIGTERM
//! reaches the leader is `river-pilot-process`'s to show: the kill comes too soon
//! after it for a leader's handler to say so first.)
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    io::BufRead,
    os::unix::process::ExitStatusExt,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use river_pilot_daemon::{Dirs, control};
use river_pilot_harness::environment::{Grouped, Leftovers};

mod common;

/// The test's own bound on what it waits for, never a limit of the code.
const WAIT: Duration = Duration::from_secs(20);

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_kills_a_shared_leader_deaf_to_sigterm_alone_at_its_end() -> Result<()> {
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
    // The daemon as its own process runs it: on a runtime of its own, to
    // its very end (`run_daemon_to_its_end`), here on a thread.
    let daemon = {
        let dirs = dirs.clone();
        std::thread::spawn(move || {
            river_pilot_daemon::run::run_daemon_to_its_end(
                &dirs,
                river_pilot_harness::isolation::ToolIsolation::none(),
                "test-daemon",
            )
        })
    };
    let deadline = Instant::now() + WAIT;
    while control::status(&dirs)["running"] != true {
        ensure!(Instant::now() < deadline, "the daemon never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // An ssh stand-in that lets every SIGTERM go by, with a helper in its
    // group, as an ssh's proxy is, which a SIGTERM ends: started before the
    // stand-in ignores it, since a child keeps what its parent ignores. It
    // says when both run, once it ignores SIGTERM.
    let mut command = Grouped::new("/bin/sh");
    command.arg("-c").arg(
        "sleep 300 </dev/null >/dev/null 2>&1 &\nhelper=$!\ntrap '' TERM\necho $helper\nwhile :; do wait; done",
    );
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut owned = command.spawn_owned(Leftovers::Shared)?;
    let mut said = String::new();
    std::io::BufReader::new(owned.take_stdout().expect("piped stdout")).read_line(&mut said)?;
    let helper: i32 = said.trim().parse()?;
    // The test's own way to its leader, should the daemon never end it.
    let leader = owned.signaller();
    // Its owner waits on a thread of its own, as a blocking caller would.
    let (sender, reaped) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let status = owned.wait_exited().and_then(|()| owned.reap());
        let _ = sender.send(status);
    });

    // A stop from outside: this process, which is the daemon's, stops it.
    // Reported to the daemon, not sent with kill(2) (`stop_reaches_groups`).
    river_pilot_harness::stop_signal::report_from_this_process(
        rustix::process::Signal::TERM.as_raw(),
    )?;
    let status = tokio::task::spawn_blocking(move || reaped.recv_timeout(WAIT)).await?;
    let Ok(status) = status else {
        // The daemon never ended its leader: the test ends its own
        // stand-in, leader and helper, so a failure leaves nothing.
        leader.send(rustix::process::Signal::KILL.as_raw());
        end_helper(helper);
        anyhow::bail!("the stop never ended the deaf leader");
    };
    let status = status?;
    let (ended, joined) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = ended.send(daemon.join());
    });
    tokio::task::spawn_blocking(move || joined.recv_timeout(WAIT))
        .await?
        .map_err(|_| anyhow::anyhow!("the daemon never ended"))?
        .map_err(|_| anyhow::anyhow!("the daemon's thread panicked"))??;
    let helper_runs = end_helper(helper);
    assert_eq!(
        status.signal(),
        Some(rustix::process::Signal::KILL.as_raw()),
        "{status:?}"
    );
    assert!(
        helper_runs,
        "the stop reached the group, not the leader alone"
    );
    Ok(())
}

/// Whether `helper`, the test's own, runs, not a zombie its group's kill
/// would have left for a moment; killed, once looked at, if it does.
fn end_helper(helper: i32) -> bool {
    let state = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &helper.to_string()])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default();
    let runs = !state.is_empty() && !state.starts_with('Z');
    if runs {
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_raw(helper).expect("a pid"),
            rustix::process::Signal::KILL,
        );
    }
    runs
}
