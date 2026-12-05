//! What the store handover tests share: a test machine of its own with a
//! daemon's log (`machine`), and a process of this test binary's own, so of
//! this app, that holds the store's lock as another daemon of the app does
//! (`Holder`). A binary that uses `Holder` declares the ignored test that
//! runs it:
//!
//! ```ignore
//! #[test]
//! #[ignore = "a helper the tests run in a process of their own"]
//! fn hold_the_store_lock() {
//!     handover::serve();
//! }
//! ```

#![allow(dead_code, reason = "each test binary uses only some of it")]

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use river_pilot_daemon::{Dirs, control, run};

/// How long a step of a handover test may take before it fails.
pub const WAIT: Duration = Duration::from_secs(20);

/// A daemon's log lines, as its tracing output.
#[derive(Clone, Default)]
pub struct Log(Arc<parking_lot::Mutex<Vec<u8>>>);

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
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock()).into_owned()
    }

    pub async fn wait_for(&self, needle: &str) -> Result<String> {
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

/// This test process as a machine of its own under a new home, with a
/// daemon's directories there and its log kept.
///
/// # Safety
///
/// As `std::env::set_var`: call it first in the only test of its binary
/// (besides `hold_the_store_lock`, which runs in a process of its own),
/// before anything reads the environment.
pub unsafe fn machine() -> Result<(tempfile::TempDir, Dirs, Log)> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    // SAFETY: the caller's; the daemon must not touch the user's
    // directories, nor reach the user manager over the session bus.
    unsafe {
        crate::common::seal(home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.path().join("data"));
        std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let dirs = Dirs::from_env()?;
    crate::common::assert_isolated(&dirs, home.path());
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
    Ok((home, dirs, log))
}

/// Waits until the daemon on `dirs` answers.
pub async fn answering(dirs: &Dirs) -> Result<()> {
    let deadline = Instant::now() + WAIT;
    while control::status(dirs)["running"] != true {
        ensure!(Instant::now() < deadline, "the daemon never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

/// Stops the daemon running as `daemon` with a SIGTERM from this process
/// itself: from outside the daemon's tools, so obeyed (a child of this
/// process would be one of its tool commands).
pub async fn stop(daemon: tokio::task::JoinHandle<Result<run::Stopped>>) -> Result<()> {
    // Reported to the daemon, not sent with kill(2): on macOS a child of
    // this process exiting before the signal is delivered, as the daemon's
    // programs do, takes its sender's place, and the daemon refuses a stop
    // whose sender it cannot see (`stop_signal::report_from_this_process`).
    river_pilot_harness::stop_signal::report_from_this_process(
        rustix::process::Signal::TERM.as_raw(),
    )?;
    let stopped = tokio::time::timeout(WAIT, daemon).await??;
    ensure!(
        stopped? == run::Stopped::Done,
        "the daemon did not stop as asked"
    );
    Ok(())
}

/// What a daemon says while it waits for the daemon of process `pid`.
pub fn waiting_for(pid: u32) -> String {
    format!("Waiting for the previous River Pilot daemon (pid {pid}) to exit")
}

/// The lock file the helper takes.
const LOCK: &str = "RIVER_PILOT_TEST_HOLD_LOCK";
/// The text it names itself with in the lock, `{pid}` its pid.
const NAME: &str = "RIVER_PILOT_TEST_HOLD_AS";
/// What it says once it holds the lock, and once it has let it go: each on
/// a line of its own, since the test runner has just printed the test's
/// name without a line end.
const HELD: &str = "river-pilot-test-lock-held";
const RELEASED: &str = "river-pilot-test-lock-released";

/// The helper itself, in its own process: takes the lock, waiting for it,
/// names itself in it, says `HELD`, then reads its standard input. `release`
/// lets the lock go and says `RELEASED`; the end of the input ends it.
pub fn serve() {
    let (Some(path), Ok(name)) = (std::env::var_os(LOCK), std::env::var(NAME)) else {
        return;
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .expect("opening the lock");
    file.lock().expect("taking the lock");
    std::fs::write(
        &path,
        format!(
            "{}\n",
            name.replace("{pid}", &std::process::id().to_string())
        ),
    )
    .expect("naming the holder");
    println!("\n{HELD}");
    let mut held = Some(file);
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim() == "release" {
            drop(held.take());
            println!("\n{RELEASED}");
        }
    }
}

/// A helper process, ended (killed) when dropped.
pub struct Holder {
    child: Child,
    said: BufReader<ChildStdout>,
    input: Option<ChildStdin>,
}

impl Holder {
    /// Starts a helper that takes the lock at `path`, waiting for it, and
    /// names itself `name` in it. `held` waits until it holds it.
    pub fn start(path: &Path, name: &str) -> Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "hold_the_store_lock",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(LOCK, path)
            .env(NAME, name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let said = BufReader::new(child.stdout.take().context("its output")?);
        let input = child.stdin.take();
        Ok(Self { child, said, input })
    }

    /// `start`, once it holds the lock.
    pub fn holding(path: &Path, name: &str) -> Result<Self> {
        let mut holder = Self::start(path, name)?;
        holder.held()?;
        Ok(holder)
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Waits until it holds the lock.
    pub fn held(&mut self) -> Result<()> {
        self.until(HELD)
    }

    /// Lets the lock go, the process still running.
    pub fn release(&mut self) -> Result<()> {
        let input = self.input.as_mut().context("its input is closed")?;
        writeln!(input, "release")?;
        input.flush()?;
        self.until(RELEASED)
    }

    /// Ends it as a process that stops does, and waits for it.
    pub fn exit(mut self) -> Result<()> {
        drop(self.input.take());
        let status = self.child.wait()?;
        ensure!(status.success(), "the holder exited with {status}");
        Ok(())
    }

    fn until(&mut self, mark: &str) -> Result<()> {
        loop {
            let mut line = String::new();
            ensure!(
                self.said.read_line(&mut line)? > 0,
                "the holder ended before it said {mark}"
            );
            if line.trim() == mark {
                return Ok(());
            }
        }
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
