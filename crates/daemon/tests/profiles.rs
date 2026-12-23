#![cfg(unix)]
//! Four daemons on one machine: the default one, and one each with folders
//! (`XDG_*`), a profile (`RIVER_PILOT_HOME`) and a build (`RIVER_PILOT_DEV`) of its own.
//! A command one of them says to run reaches that one, typed as it is in a
//! shell that has none of these.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use river_pilot_daemon::Dirs;
use serde_json::Value;

mod common;

const DAEMON: &str = env!("CARGO_BIN_EXE_river-pilot-daemon");

/// A daemon, stopped when the test ends, however it ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What `command` writes, to stdout and then to stderr.
fn written(command: &mut Command) -> Result<String> {
    let output = command.stdin(Stdio::null()).output()?;
    let text = [output.stdout, output.stderr].concat();
    Ok(String::from_utf8_lossy(&text).into_owned())
}

#[test]
fn a_command_to_run_reaches_the_daemon_that_names_it() -> Result<()> {
    let machine = tempfile::Builder::new().tempdir_in("/tmp")?;
    let within = |name: &str| machine.path().join(name);
    let programs = Path::new(DAEMON).parent().context("target")?;
    // SAFETY: this is the only test in this binary, and nothing has read the
    // environment yet.
    unsafe {
        common::seal(machine.path());
        std::env::set_var("HOME", machine.path());
        std::env::set_var("XDG_RUNTIME_DIR", within("user-runtime"));
        for name in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
            std::env::remove_var(name);
        }
        let path = std::env::var("PATH")?;
        std::env::set_var("PATH", format!("{}:{path}", programs.display()));
    }
    common::assert_isolated(&Dirs::from_env()?, machine.path());

    // Each by the account it alone knows, what picks it, and its settings.
    let folder = river_pilot_core::config::folder(false);
    let daemons = [
        ("default", vec![], within(".config").join(folder)),
        (
            "folders",
            vec![
                ("XDG_CONFIG_HOME", within("its config")),
                ("XDG_DATA_HOME", within("its data")),
                ("XDG_STATE_HOME", within("its state")),
                ("XDG_RUNTIME_DIR", within("its-runtime")),
            ],
            within("its config").join(folder),
        ),
        (
            "profile",
            vec![("RIVER_PILOT_HOME", within("a profile"))],
            within("a profile/config"),
        ),
        (
            "dev",
            vec![("RIVER_PILOT_DEV", "1".into())],
            within(".config").join(river_pilot_core::config::folder(true)),
        ),
    ];
    fs_err::create_dir_all(within("its-runtime"))?;
    let daemon = |picked: &[(&str, PathBuf)], args: &[&str]| {
        let mut command = Command::new(DAEMON);
        command.args(args).envs(picked.iter().cloned());
        command
    };
    let mut running = Vec::new();
    for (account, picked, config) in &daemons {
        fs_err::create_dir_all(config)?;
        fs_err::write(
            config.join("config.toml"),
            format!(
                "keepAwake = false\n[signIns.{account}]\nissuer = \"https://auth.example\"\nclientId = \"test\"\n"
            ),
        )?;
        let mut run = daemon(picked, &["run"]);
        run.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        running.push(Running(run.spawn()?));
        let started = Instant::now();
        // It answers, with success, for a daemon that is not up yet too.
        let up = || -> Result<bool> {
            let status = daemon(picked, &["status"]).output()?.stdout;
            Ok(serde_json::from_slice::<Value>(&status)?["running"] == true)
        };
        while !up()? {
            ensure!(
                started.elapsed() < Duration::from_secs(60),
                "the {account} daemon never started"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    for (account, picked, _) in &daemons {
        // Its own message names the command that signs it in.
        let told = written(&mut daemon(picked, &["sign-in", "sharing", account]))?;
        let command = told.split('`').nth(1).context("no command named")?;
        ensure!(
            command.ends_with(&format!("river-pilot-daemon sign-in code {account}")),
            "{told}"
        );
        // The default one's needs nothing before it.
        ensure!(
            command.starts_with("river-pilot-daemon ") == picked.is_empty(),
            "{command}"
        );
        let status = command.replace("sign-in code", "sign-in status");
        let reached = written(Command::new("sh").args(["-c", &status]).current_dir("/"))?;
        ensure!(
            reached.trim() == format!("{account}: signed out"),
            "{status}: {reached}"
        );
        for (other, elsewhere, _) in daemons.iter().filter(|(other, ..)| other != account) {
            let answer = written(&mut daemon(elsewhere, &["sign-in", "status", account]))?;
            ensure!(answer.contains("No sign-in named"), "{other}: {answer}");
        }
    }
    Ok(())
}
