//! A daemon whose update-setting passes run the installer of its daemon
//! directory, in a sealed home (`common::seal`), on a runtime of its own
//! that is dropped when it stops, as its entry point's is (`cli.rs`): that
//! drop waits for every blocking task, a pass's included. The installer is
//! the test's own binary, run again with the arguments the daemon gave it
//! (`ARGS`), saying on a named pipe what it does (`SAID`).

use std::{
    io::BufRead,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use river_pilot_daemon::{Dirs, control};

use crate::common;

/// The test's own bound on what it waits for, never a limit of the code.
pub const WAIT: Duration = Duration::from_secs(20);

/// Set, with the arguments the daemon gave the installer, when the test's
/// binary runs as that installer.
pub const ARGS: &str = "RIVER_PILOT_TEST_INSTALLER_ARGS";
/// The named pipe the installer says what it does on.
pub const SAID: &str = "RIVER_PILOT_TEST_INSTALLER_SAID";

/// The arguments the daemon gave the installer, when the test's binary runs
/// as the installer.
pub fn installer_args() -> Option<Vec<String>> {
    let args = std::env::var(ARGS).ok()?;
    Some(args.split(' ').map(str::to_owned).collect())
}

/// Says `line` on the test's pipe, from the installer.
pub fn say(line: &str) {
    let said = std::env::var_os(SAID).expect("the pipe to say on");
    std::fs::write(said, format!("{line}\n")).expect("saying on the test's pipe");
}

/// The installer's lock, held as the hourly heal holds it while it
/// restarts the daemon.
fn hold_lock(paths: &river_pilot_installer::Paths) -> Result<std::fs::File> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.root.join("lock"))?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
    Ok(lock)
}

/// The sealed daemon and its installer, whose lock the test holds from
/// before the daemon starts, as the hourly heal does while it restarts it:
/// every pass of the daemon finds it held.
pub struct Daemon {
    pub said: Said,
    stopped: mpsc::Receiver<Result<(), String>>,
    _lock: std::fs::File,
    _home: tempfile::TempDir,
}

impl Daemon {
    /// Starts it, its installer the test's binary running `test` (its
    /// name), with the installer's lock held, and waits until it serves.
    ///
    /// # Safety
    ///
    /// As `std::env::set_var`: the test must be the only one in its binary,
    /// and nothing may have read the environment yet.
    pub unsafe fn start(test: &str) -> Result<Daemon> {
        let home = tempfile::Builder::new().tempdir_in("/tmp")?;
        let config_dir = home.path().join("config");
        fs_err::create_dir_all(&config_dir)?;
        let runtime = home.path().join("run");
        fs_err::create_dir_all(&runtime)?;
        // SAFETY: the caller's; the daemon must not touch the user's
        // directories, nor reach the user manager over the session bus.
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
        // Automatic updates are on by default: the passes ask the installer
        // to follow them on.
        fs_err::write(&dirs.config, "keepAwake = false\n")?;

        // The daemon's installer, installed: its state, and the daemon it
        // serves, in its daemon directory, beside this test's installer.
        let paths = river_pilot_installer::Paths::new(home.path().to_owned());
        fs_err::create_dir_all(&paths.root)?;
        fs_err::write(paths.state(), "{}")?;
        let build = paths.daemon_root().join("test");
        fs_err::create_dir_all(&build)?;
        let executable = build.join("river-pilot-daemon");
        fs_err::write(&executable, "")?;
        let said = Said::new(&home.path().join("said"))?;
        let installer = build.join("river-pilot-installer");
        fs_err::write(
            &installer,
            format!(
                "#!/bin/sh\n{ARGS}=\"$*\" {SAID}='{said}' exec '{binary}' --exact {test} --nocapture >/dev/null\n",
                said = said.path.display(),
                binary = std::env::current_exe()?.display(),
            ),
        )?;
        fs_err::set_permissions(&installer, std::fs::Permissions::from_mode(0o755))?;
        let lock = hold_lock(&paths)?;

        let (sender, stopped) = mpsc::channel();
        {
            let dirs = dirs.clone();
            std::thread::spawn(move || {
                let result = run(&dirs, executable);
                let _ = sender.send(result.map_err(|error| format!("{error:#}")));
            });
        }
        let deadline = Instant::now() + WAIT;
        while control::status(&dirs)["running"] != true {
            if let Ok(ended) = stopped.try_recv() {
                anyhow::bail!("the daemon ended before it served: {ended:?}");
            }
            ensure!(Instant::now() < deadline, "the daemon never started");
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(Daemon {
            said,
            stopped,
            _lock: lock,
            _home: home,
        })
    }

    /// Stops it from outside, as the heal's restart does through the
    /// service manager, with the lock still held: this process, which is
    /// the daemon's, signals itself. Its runtime's drop is part of the
    /// stop.
    pub fn stop(self) -> Result<()> {
        // Reported to the daemon, not sent with kill(2): on macOS a child of
        // this process exiting before the signal is delivered, as the daemon's
        // programs do, takes its sender's place, and the daemon refuses a stop
        // whose sender it cannot see (`stop_signal::report_from_this_process`).
        river_pilot_harness::stop_signal::report_from_this_process(
            rustix::process::Signal::TERM.as_raw(),
        )?;
        let stopped = self
            .stopped
            .recv_timeout(WAIT)
            .context("the daemon's stop waited for its installer")?;
        ensure!(stopped.is_ok(), "the daemon stopped with {stopped:?}");
        Ok(())
    }
}

/// The daemon on a runtime of its own, its passes for the installer beside
/// `executable`, as `update_setting::start` runs them for the one it was
/// started from; the runtime dropped once it stops.
fn run(dirs: &Dirs, executable: PathBuf) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        river_pilot_core::update_setting::follow(&tokio::runtime::Handle::current(), executable);
        common::run(dirs).await
    })?;
    drop(runtime);
    Ok(())
}

/// A named pipe the test reads lines from; it holds a write end of its own,
/// so reading never ends early and a writer's open never waits.
pub struct Said {
    path: PathBuf,
    lines: mpsc::Receiver<String>,
    _writer: std::fs::File,
}

impl Said {
    fn new(path: &Path) -> Result<Said> {
        rustix::fs::mknodat(
            rustix::fs::CWD,
            path,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )?;
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(i32::try_from(rustix::fs::OFlags::NONBLOCK.bits())?)
            .open(path)?;
        let writer = std::fs::OpenOptions::new().write(true).open(path)?;
        let flags = rustix::fs::fcntl_getfl(&reader)?;
        rustix::fs::fcntl_setfl(&reader, flags - rustix::fs::OFlags::NONBLOCK)?;
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(reader).lines() {
                let Ok(line) = line else { return };
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        Ok(Said {
            path: path.to_owned(),
            lines,
            _writer: writer,
        })
    }

    /// The next line said, within the test's bound.
    pub fn next(&self) -> Option<String> {
        self.lines.recv_timeout(WAIT).ok()
    }
}
