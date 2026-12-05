#![cfg(unix)]
//! The daemon logs who sent each SIGTERM or SIGINT it gets, and refuses one
//! from its own tool commands: an agent's command that signals the wrong
//! process must not stop River Pilot. A stop from anything else still stops it.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    os::unix::process::CommandExt,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use common::run;
use river_pilot_daemon::{Dirs, control};
use river_pilot_harness::{
    ops::{Executor, LocalExecutor},
    tools::Operation,
};

mod common;

const WAIT: Duration = Duration::from_secs(20);

fn alive(pid: i32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The daemon's log lines, as its tracing output.
#[derive(Clone, Default)]
struct Log(Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock()).into_owned()
    }

    async fn wait_for(&self, needle: &str) -> Result<String> {
        let deadline = Instant::now() + WAIT;
        loop {
            let text = self.text();
            if text.contains(needle) {
                return Ok(text);
            }
            ensure!(
                Instant::now() < deadline,
                "the log never said {needle:?}:\n{text}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_from_a_tool_command_is_refused_and_one_from_outside_is_obeyed() -> Result<()> {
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
    let log = Log::default();
    let writer = log.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_env_filter("river_pilot_daemon=info")
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    )?;
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };
    let deadline = Instant::now() + WAIT;
    while control::status(&dirs)["running"] != true {
        ensure!(Instant::now() < deadline, "the daemon never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // A command this process started, as a tool command is, signals it:
    // refused, and said who sent it.
    let sender = std::process::Command::new("sh")
        .args(["-c", "kill -TERM $PPID; sleep 1"])
        .spawn()?;
    let sender_pid = sender.id();
    let said = log
        .wait_for(&format!(
            "refusing to stop on SIGTERM from pid {sender_pid}"
        ))
        .await?;
    assert!(
        said.contains("kill -TERM $PPID"),
        "the refusal names the sender's command:\n{said}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        control::status(&dirs)["running"],
        true,
        "the daemon stopped on its own tool command's SIGTERM"
    );
    assert!(!daemon.is_finished());

    // An orphan a tool command left behind, its tool parent and shell gone,
    // reparented away from this process and in a process group of its own:
    // it keeps the tool's session, so its stop is refused. The tool parent
    // leads that session; on Linux the shell's parent is the tool parent's
    // keeper.
    river_pilot_harness::tool_parent::set_program(fs_err::canonicalize(env!(
        "CARGO_BIN_EXE_river-pilot-daemon"
    ))?);
    let executor = LocalExecutor::new(home.path().join("captures"), Vec::new(), Vec::new());
    let orphan_pid = home.path().join("orphan.pid");
    let parent_pid = home.path().join("parent.pid");
    let left = executor
        .execute(
            home.path(),
            "orphan",
            Operation::Shell {
                command: format!(
                    "{session} > '{parent}'; set -m; sh -c 'echo $$ > \"{orphan}.new\"; mv \"{orphan}.new\" \"{orphan}\"; sleep 1; kill -TERM {daemon}; sleep 5' >/dev/null 2>&1 & while [ ! -e '{orphan}' ]; do sleep 0.01; done; echo left",
                    parent = parent_pid.display(),
                    orphan = orphan_pid.display(),
                    daemon = std::process::id(),
                    // The session's leader, the tool parent: on Linux the
                    // parent of the shell's parent, its keeper (macOS's `ps`
                    // has no session id to ask for).
                    session = if cfg!(target_os = "linux") {
                        "ps -o ppid= -p $PPID | tr -d ' '"
                    } else {
                        "echo $PPID"
                    },
                ),
                max_output: 10_000,
                timeout_secs: 30,
            },
        )
        .await;
    assert!(left.output.contains("left"), "{}", left.output);
    let tool_parent: i32 = fs_err::read_to_string(&parent_pid)?.trim().parse()?;
    let deadline = Instant::now() + WAIT;
    while alive(tool_parent) {
        ensure!(Instant::now() < deadline, "the tool parent never left");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let orphan: i32 = fs_err::read_to_string(&orphan_pid)?.trim().parse()?;
    let said = log
        .wait_for(&format!("refusing to stop on SIGTERM from pid {orphan}"))
        .await?;
    assert!(
        said.contains(&format!("tool session {tool_parent}")),
        "the refusal names the tool's session:\n{said}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        control::status(&dirs)["running"],
        true,
        "the daemon stopped on an orphaned tool process's SIGTERM"
    );
    assert!(!daemon.is_finished());

    // Tonight's leak, in the shape it had: this daemon runs as one started
    // by another daemon's tool command, and what stops it runs under that
    // other daemon's tool parent, in its tool session, with its thread's
    // mark. None of that is this daemon's, so the stop stops it. The other
    // daemon's tool parent is this test's binary run as one, left to the
    // root of the process tree, as a daemon's tool parent is no child of
    // the daemon it stops; the command it runs sends the stop.
    std::process::Command::new("sh")
        .args([
            "-c",
            r#""$0" --river-pilot-tool-parent >/dev/null 2>&1 </dev/null &"#,
            env!("CARGO_BIN_EXE_river-pilot-daemon"),
        ])
        .env("RIVER_PILOT_TOOL_PARENT_ARGC", "3")
        .env("RIVER_PILOT_TOOL_PARENT_ARG0", "sh")
        .env("RIVER_PILOT_TOOL_PARENT_ARG1", "-c")
        .env(
            "RIVER_PILOT_TOOL_PARENT_ARG2",
            format!("sleep 0.5; kill -TERM {}; sleep 5", std::process::id()),
        )
        .env(
            river_pilot_harness::ops::THREAD_ENV,
            "another-daemons-thread",
        )
        .process_group(0)
        .status()?;
    let stopped = tokio::time::timeout(WAIT, daemon).await??;
    assert!(stopped.is_ok(), "{stopped:?}");
    let said = log.wait_for("stopping on SIGTERM from pid").await?;
    assert!(
        !said.contains(&format!("stopping on SIGTERM from pid {sender_pid}")),
        "{said}"
    );
    Ok(())
}
