#![cfg(unix)]
//! A terminal's Ctrl-C reaches the ssh `river-pilot cli` runs: ssh leads a group,
//! and at a terminal a session, of its own (`Leftovers::Shared`), which the
//! terminal's SIGINT no longer reaches, so the CLI passes it on to ssh
//! (`forward_interrupts`) and ends by it.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use river_pilot_daemon::Dirs;

mod common;

/// The test's own bound on what it waits for, never a limit of the code.
const WAIT: Duration = Duration::from_secs(20);

/// Running, not a zombie.
fn runs(pid: i32) -> bool {
    let state = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default();
    !state.is_empty() && !state.starts_with('Z')
}

fn pid_in(path: &Path) -> Option<i32> {
    fs_err::read_to_string(path).ok()?.trim().parse().ok()
}

#[test]
fn a_ctrl_c_at_the_terminal_reaches_the_ssh_the_cli_runs() -> Result<()> {
    let tempdir = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = fs_err::canonicalize(tempdir.path())?;
    let config_dir = home.join("config");
    fs_err::create_dir_all(&config_dir)?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the CLI must not touch the user's directories.
    unsafe {
        common::seal(&home);
        std::env::set_var("HOME", &home);
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.join("data"));
        std::env::set_var("XDG_STATE_HOME", home.join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", home.join("run"));
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, &home);
    fs_err::write(
        config_dir.join("cli.toml"),
        "[[targets]]\nname = \"x\"\nssh = \"standin.invalid\"\n",
    )?;
    // An ssh stand-in: it answers `ssh -G`, and otherwise notes its pid and
    // holds the connection open, noting a SIGINT and ending on it.
    let ssh = home.join("ssh");
    fs_err::write(
        &ssh,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = -G ] && {{ echo 'connecttimeout none'; exit 0; }}; done\nsleep 300 </dev/null >/dev/null 2>&1 &\nsleeper=$!\ntrap 'echo interrupted > \"{dir}/said\"; kill $sleeper; exit 130' INT\necho $sleeper > \"{dir}/sleeper\"\necho $$ > \"{dir}/ssh\"\nwait $sleeper\n",
            dir = home.display()
        ),
    )?;
    fs_err::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755))?;

    let log = std::fs::File::create(home.join("cli.log"))?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"));
    command
        .args(["cli", "--target", "x", "hosts"])
        .env("RIVER_PILOT_SSH", &ssh)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // With SIGINT, SIGTERM and SIGHUP at their defaults, as a terminal's
    // command has them, whatever this test's runner left them at: the CLI
    // leaves a signal ignored from its start ignored.
    river_pilot_process::default_interrupts(&mut command);
    // Typed in a terminal: the leader of a session whose controlling
    // terminal is a pty this test holds until the CLI ends.
    let terminal = river_pilot_process::in_terminal(&mut command)?;
    let mut cli = command.spawn()?;
    let cli_pid = rustix::process::Pid::from_raw(i32::try_from(cli.id())?)
        .ok_or_else(|| anyhow::anyhow!("a pid"))?;

    let deadline = Instant::now() + WAIT;
    let standin = loop {
        if let Some(pid) = pid_in(&home.join("ssh")) {
            break Some(pid);
        }
        if Instant::now() > deadline || cli.try_wait()?.is_some() {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let status = if standin.is_some() {
        // The terminal's Ctrl-C: SIGINT to its foreground group, the CLI's,
        // which leads its session.
        rustix::process::kill_process_group(cli_pid, rustix::process::Signal::INT)?;
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = cli.try_wait()? {
                break Some(status);
            }
            if Instant::now() > deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    } else {
        None
    };
    // Whatever is left of what this test started, its own, ended once it
    // looked: the CLI, then the stand-in's group, which it leads.
    if status.is_none() && cli.try_wait()?.is_none() {
        cli.kill()?;
        cli.wait()?;
    }
    let standin_ran_on = standin.is_some_and(runs);
    if let Some(pid) = standin.filter(|pid| runs(*pid))
        && let Some(pid) = rustix::process::Pid::from_raw(pid)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    if let Some(pid) = pid_in(&home.join("sleeper")).filter(|pid| runs(*pid))
        && let Some(pid) = rustix::process::Pid::from_raw(pid)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
    drop(terminal);
    let said = || fs_err::read_to_string(home.join("cli.log")).unwrap_or_default();
    ensure!(standin.is_some(), "the CLI never ran its ssh: {}", said());
    let status = status.ok_or_else(|| anyhow::anyhow!("the CLI outlived the Ctrl-C"))?;
    ensure!(
        fs_err::read_to_string(home.join("said")).is_ok_and(|said| said.contains("interrupted")),
        "the Ctrl-C never reached the ssh the CLI runs: {}",
        said()
    );
    ensure!(!standin_ran_on, "the ssh outlived the Ctrl-C");
    ensure!(
        status.signal() == Some(rustix::process::Signal::INT.as_raw()),
        "the CLI did not end by the Ctrl-C: {status:?}"
    );
    Ok(())
}
