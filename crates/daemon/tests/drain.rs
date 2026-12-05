#![cfg(unix)]
//! The drain an upgrade holds on a real daemon (`river-pilot-daemon drain`): it
//! lasts while the installer's `river-pilot-daemon drain` keeps its connection,
//! and ends the moment that process goes, however it goes, with no timer.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use common::run;
use river_pilot_daemon::Dirs;
use serde_json::Value;

mod common;

async fn until(what: &str, mut done: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !done()? {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// Whether the daemon says it drains, as `river-pilot-daemon status` reports it.
fn draining() -> Result<bool> {
    let output = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
        .arg("status")
        .output()?;
    let status: Value = serde_json::from_slice(&output.stdout)?;
    ensure!(
        status["running"] == true,
        "the daemon is not running: {status}"
    );
    Ok(status["threads"]["draining"] == true)
}

/// Starts `river-pilot-daemon drain`, as heal does, once it has answered.
fn hold() -> Result<Child> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
        .arg("drain")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut answer = String::new();
    BufReader::new(child.stdout.take().context("the drain's output")?).read_line(&mut answer)?;
    let answer: Value = serde_json::from_str(answer.trim())?;
    ensure!(
        answer["draining"] == true,
        "river-pilot-daemon drain: {answer}"
    );
    Ok(child)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drain_lasts_while_its_holder_does_and_ends_the_moment_it_goes() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let root = home.path();
    let runtime = root.join("run");
    for directory in [&runtime, &root.join("config"), &root.join("workspace")] {
        fs_err::create_dir_all(directory)?;
    }
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the daemon and the CLI must not touch the user's
    // directories.
    unsafe {
        common::seal(root);
        std::env::set_var("HOME", root);
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", root.join("config"));
        std::env::set_var("RIVER_PILOT_DATA_DIR", root.join("data"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, root);
    fs_err::write(
        &dirs.config,
        format!(
            "keepAwake = false\ndefaultWorkspace = {:?}\n[remoteControl]\nenabled = false\n",
            root.join("workspace").display()
        ),
    )?;
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };
    until("the daemon's socket", || Ok(dirs.socket.exists())).await?;
    ensure!(!draining()?, "a daemon starts undrained");

    // Heal ends its drain: it drops the process, closing its stdin.
    let mut held = hold()?;
    ensure!(draining()?, "the drain holds while its holder lives");
    drop(held.stdin.take());
    held.wait()?;
    until("the ended drain to lift", || Ok(!draining()?)).await?;

    // Heal dies mid-drain: its `river-pilot-daemon drain` goes with no warning.
    let mut held = hold()?;
    ensure!(draining()?);
    held.kill()?;
    held.wait()?;
    until("the drain of a killed holder to lift", || Ok(!draining()?)).await?;

    // Two holders, as two heals: the drain holds until the last goes.
    let mut first = hold()?;
    let mut second = hold()?;
    first.kill()?;
    first.wait()?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    ensure!(draining()?, "the second holder still drains the daemon");
    second.kill()?;
    second.wait()?;
    until("the last holder's drain to lift", || Ok(!draining()?)).await?;

    daemon.abort();
    Ok(())
}
