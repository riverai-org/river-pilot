use std::{cell::RefCell, path::Path};

use anyhow::{Result, bail};

use crate::update_setting::{Installer, follows, installers, reconcile, run_binary};

/// An installer under `home` with its `disabled` flag as given (as the
/// setting set it), and its binary when `binary`.
fn installed(paths: &river_pilot_installer::Paths, disabled: bool, binary: bool) {
    write_state(paths, disabled, disabled);
    if binary {
        fs_err::create_dir_all(paths.installer().parent().unwrap()).unwrap();
        fs_err::write(paths.installer(), "").unwrap();
    }
}

fn write_state(paths: &river_pilot_installer::Paths, disabled: bool, by_setting: bool) {
    fs_err::create_dir_all(paths.state().parent().unwrap()).unwrap();
    fs_err::write(
        paths.state(),
        serde_json::json!({ "disabled": disabled, "disabled_by_setting": by_setting }).to_string(),
    )
    .unwrap();
}

fn set_disabled(installer: &Installer, disabled: bool) {
    installed(&installer.paths, disabled, false);
}

/// An app bundle at `root`, laid out as `bundle_of` expects, with its main
/// executable and an installer beside it; returns the executable.
fn app_bundle(root: &Path) -> std::path::PathBuf {
    let executable = if cfg!(target_os = "macos") {
        root.join("River Pilot.app/Contents/MacOS/river-pilot")
    } else {
        root.join("River Pilot/river-pilot")
    };
    let directory = executable.parent().unwrap();
    fs_err::create_dir_all(directory).unwrap();
    if !cfg!(target_os = "macos") {
        fs_err::write(directory.join("bundle.json"), "{}").unwrap();
    }
    fs_err::write(&executable, "").unwrap();
    fs_err::write(directory.join("river-pilot-installer"), "").unwrap();
    executable
}

fn bundle_root(executable: &Path) -> std::path::PathBuf {
    river_pilot_installer::bundle_of(executable).unwrap()
}

/// The app's installer state, recording `app` as the installed bundle.
fn app_state(paths: &river_pilot_installer::Paths, app: &Path) {
    fs_err::create_dir_all(paths.state().parent().unwrap()).unwrap();
    fs_err::write(
        paths.state(),
        serde_json::json!({ "app": app, "disabled": false }).to_string(),
    )
    .unwrap();
}

/// The installer this daemon runs from is the one it keeps in step: the
/// app's, from inside the bundle its state records, changed with the
/// installer beside the daemon.
#[test]
fn the_daemon_keeps_in_step_the_app_it_runs_from() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let executable = app_bundle(&root.path().join("Applications"));
    assert!(
        installers(&home, &executable).is_empty(),
        "nothing installed"
    );
    let app = river_pilot_installer::Paths::app(home.clone());
    app_state(&app, &bundle_root(&executable));
    let found = installers(&home, &executable);
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].binary.clone(), found[0].daemon),
        (executable.with_file_name("river-pilot-installer"), false)
    );
    // Another copy of the app, elsewhere, is not the one installed.
    let other = app_bundle(&root.path().join("Downloads"));
    assert!(installers(&home, &other).is_empty());
}

/// A daemon built from source runs from the build tree, which no installer
/// records: it leaves every installer alone, whatever its environment.
#[test]
fn a_daemon_built_from_source_touches_no_installer() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let installed_app = app_bundle(&root.path().join("Applications"));
    app_state(
        &river_pilot_installer::Paths::app(home.clone()),
        &bundle_root(&installed_app),
    );
    let daemon = river_pilot_installer::Paths::new(home.clone());
    installed(&daemon, false, true);
    let built = root
        .path()
        .join("code/river-pilot/target/debug/river-pilot-daemon");
    fs_err::create_dir_all(built.parent().unwrap()).unwrap();
    fs_err::write(&built, "").unwrap();
    fs_err::write(built.with_file_name("river-pilot-installer"), "").unwrap();
    assert!(installers(&home, &built).is_empty());
    // Nor does an isolated copy kept in a data directory of its own.
    let isolated = home.join("e2e/river-pilot-daemon");
    fs_err::create_dir_all(isolated.parent().unwrap()).unwrap();
    fs_err::write(&isolated, "").unwrap();
    assert!(installers(&home, &isolated).is_empty());
}

/// The Linux daemon its installer put in place, run through the `current`
/// link, keeps that installer in step.
#[cfg(target_os = "linux")]
#[test]
fn the_installed_linux_daemon_keeps_its_installer_in_step() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let daemon = river_pilot_installer::Paths::new(home.clone());
    installed(&daemon, false, true);
    let build = daemon.daemon_root().join("261124-abcdef12");
    fs_err::create_dir_all(&build).unwrap();
    fs_err::write(build.join("river-pilot-daemon"), "").unwrap();
    std::os::unix::fs::symlink(&build, daemon.daemon_root().join("current")).unwrap();
    let found = installers(
        &home,
        &daemon.daemon_root().join("current/river-pilot-daemon"),
    );
    assert_eq!(found.len(), 1);
    assert!(found[0].daemon);
    assert_eq!(
        found[0].binary,
        daemon.installer(),
        "none beside the daemon"
    );
}

/// One app installer, for the tests of a pass.
fn app_installer(home: &Path) -> (river_pilot_installer::Paths, Vec<Installer>) {
    let app = river_pilot_installer::Paths::app(home.to_owned());
    installed(&app, false, true);
    let found = vec![Installer {
        paths: app.clone(),
        binary: app.installer(),
        daemon: false,
    }];
    (app, found)
}

/// Every pass asks every installer, whatever its flag: the installer
/// decides, under its lock, so nothing here can act on a stale reading.
#[test]
fn every_pass_asks_every_installer_and_decides_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (_, found) = app_installer(home.path());
    let asked = RefCell::new(Vec::new());
    let run = |_: &Installer, automatic: bool| -> Result<()> {
        asked.borrow_mut().push(automatic);
        Ok(())
    };
    for automatic in [false, false, true, true] {
        assert_eq!(reconcile(&found, automatic, &run).ran.len(), 1);
    }
    assert_eq!(*asked.borrow(), [false, false, true, true]);
}

/// One installer failing never keeps the others from being put in step.
#[test]
fn each_installer_is_tried_on_its_own() {
    let home = tempfile::tempdir().unwrap();
    let paths = [
        river_pilot_installer::Paths::app(home.path().to_owned()),
        river_pilot_installer::Paths::new(home.path().join("other")),
    ];
    let found: Vec<Installer> = paths
        .iter()
        .map(|paths| {
            installed(paths, false, true);
            Installer {
                paths: paths.clone(),
                binary: paths.installer(),
                daemon: false,
            }
        })
        .collect();
    let first = found[0].paths.state();
    let run = |installer: &Installer, automatic: bool| -> Result<()> {
        if installer.paths.state() == first {
            bail!("busy");
        }
        set_disabled(installer, !automatic);
        Ok(())
    };
    let pass = reconcile(&found, false, &run);
    assert_eq!(pass.ran.len(), 2);
    assert!(pass.error.is_some());
    assert!(
        river_pilot_installer::read_state(&found[1].paths)
            .unwrap()
            .disabled
    );
}

/// An installer, faked as a script that records how it was run. It is
/// written by a child process (`fixture::executable`): a descriptor this
/// process held open for writing would be copied into any child another
/// test starts meanwhile, until that child's exec, and running the script
/// then would fail with ETXTBSY.
fn script(dir: &Path, exit: i32) -> (std::path::PathBuf, std::path::PathBuf) {
    let script = dir.join("river-pilot-installer");
    let log = dir.join("runs");
    river_pilot_harness::fixture::executable(
        &script,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nexit {exit}\n",
            log.display()
        ),
    )
    .unwrap();
    (script, log)
}

#[test]
fn off_disables_the_installer_and_on_enables_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (binary, log) = script(dir.path(), 0);
    run_binary(&binary, false, true)?;
    run_binary(&binary, true, true)?;
    run_binary(&binary, false, false)?;
    assert_eq!(
        fs_err::read_to_string(&log)?,
        "follow off --daemon\nfollow on --daemon\nfollow off\n"
    );
    let other = tempfile::tempdir()?;
    let (failing, _) = script(other.path(), 3);
    assert!(run_binary(&failing, false, true).is_err());
    Ok(())
}

/// Only an installer with `follow` is asked: one from before would decide
/// outside its lock.
#[test]
fn only_an_installer_that_follows_is_asked() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (new, _) = script(dir.path(), 0);
    assert!(follows(&new));
    let other = tempfile::tempdir()?;
    let (old, _) = script(other.path(), 1);
    assert!(!follows(&old));
    assert!(!follows(&other.path().join("missing")));
    Ok(())
}

/// With the desktop app installed and a systemd daemon its window attaches
/// to, each process keeps in step the installer it runs from: the window
/// the app's, the daemon its own. The window follows the setting off and
/// back on without a relaunch.
#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn the_window_keeps_the_desktop_installer_in_step_beside_a_systemd_daemon() {
    use crate::update_setting::keep_in_step;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let window = app_bundle(&root.path().join("lib"));
    let desktop = river_pilot_installer::Paths::app(home.clone());
    app_state(&desktop, &bundle_root(&window));
    let daemon = river_pilot_installer::Paths::new(home.clone());
    installed(&daemon, false, true);
    let build = daemon.daemon_root().join("261124-abcdef12");
    fs_err::create_dir_all(&build).unwrap();
    fs_err::write(build.join("river-pilot-daemon"), "").unwrap();
    std::os::unix::fs::symlink(&build, daemon.daemon_root().join("current")).unwrap();
    let service = daemon.daemon_root().join("current/river-pilot-daemon");

    let states = |found: Vec<Installer>| found.iter().map(|i| i.paths.state()).collect::<Vec<_>>();
    assert_eq!(states(installers(&home, &window)), [desktop.state()]);
    assert_eq!(states(installers(&home, &service)), [daemon.state()]);

    let (wanted, receiver) = tokio::sync::watch::channel(None);
    let runs = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (find_home, find_window, log) = (home.clone(), window.clone(), runs.clone());
    tokio::spawn(keep_in_step(
        receiver,
        move || installers(&find_home, &find_window),
        move |installer: &Installer, automatic: bool| {
            log.lock().push(automatic);
            // As the installer does: its flags change, the rest stays.
            let path = installer.paths.state();
            let mut state: serde_json::Value =
                serde_json::from_str(&fs_err::read_to_string(&path).unwrap()).unwrap();
            state["disabled"] = (!automatic).into();
            state["disabled_by_setting"] = (!automatic).into();
            fs_err::write(&path, state.to_string()).unwrap();
            Ok(())
        },
    ));
    let settle = || async {
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            tokio::task::yield_now().await;
        }
    };
    settle().await;
    assert!(runs.lock().is_empty(), "nothing before the setting arrives");
    wanted.send(Some(false)).unwrap();
    settle().await;
    assert!(
        river_pilot_installer::read_state(&desktop)
            .unwrap()
            .disabled
    );
    wanted.send(Some(true)).unwrap();
    settle().await;
    assert!(
        !river_pilot_installer::read_state(&desktop)
            .unwrap()
            .disabled
    );
    assert_eq!(*runs.lock(), [false, true]);
    assert!(
        !river_pilot_installer::read_state(&daemon).unwrap().disabled,
        "not the window's"
    );
}

/// A named pipe the test reads lines from: an installer stand-in says on it
/// that it has started. The test holds a write end of its own, so reading
/// never ends early, and a stand-in's open never waits.
struct Said {
    path: std::path::PathBuf,
    lines: std::sync::mpsc::Receiver<String>,
    _writer: std::fs::File,
}

impl Said {
    fn new(dir: &Path, name: &str) -> Said {
        use std::{io::BufRead, os::unix::fs::OpenOptionsExt};
        let path = dir.join(name);
        fifo(&path);
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .unwrap();
        let writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        blocking(&reader);
        let (sender, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(reader).lines() {
                let Ok(line) = line else { return };
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        Said {
            path,
            lines,
            _writer: writer,
        }
    }

    /// The next line said, within the test's bound.
    fn next(&self) -> Option<String> {
        self.lines.recv_timeout(BOUND).ok()
    }
}

/// A named pipe whose only writer the test holds: a stand-in reading it
/// waits until the test lets go, then ends by itself.
struct Tether {
    path: std::path::PathBuf,
    writer: Option<std::fs::File>,
}

impl Tether {
    fn new(dir: &Path) -> Tether {
        use std::os::unix::fs::OpenOptionsExt;
        let path = dir.join("tether");
        fifo(&path);
        // A reader first, so the write end opens without waiting; once it
        // goes, the stand-in's own read end is the only one.
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .unwrap();
        let writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        drop(reader);
        Tether {
            path,
            writer: Some(writer),
        }
    }

    fn release(&mut self) {
        self.writer = None;
    }
}

fn fifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_path` is a valid C string.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo");
}

fn blocking(file: &std::fs::File) {
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    // SAFETY: `fd` is `file`'s, open for the calls.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
    }
}

/// The test's own bound on what it waits for, never a limit of the code.
const BOUND: std::time::Duration = std::time::Duration::from_secs(20);

/// An installer stand-in that has `follow` and, asked to follow, says so and
/// then waits, as one from before waits for the lock an upgrade holds,
/// until the test lets go of `tether`; it records how it was run, and that
/// it got to its end.
fn waiting_installer(
    dir: &Path,
    said: &Said,
    tether: &Tether,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let script = dir.join("river-pilot-installer");
    let log = dir.join("runs");
    // Written by a child process, as `script` is.
    river_pilot_harness::fixture::executable(
        &script,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\n[ \"$1\" = supports ] && exit 0\necho started > '{said}'\ncat '{tether}' > /dev/null\necho ended >> '{log}'\n",
            log = log.display(),
            said = said.path.display(),
            tether = tether.path.display(),
        ),
    )
    .unwrap();
    (script, log)
}

/// Stopped, the passes start no installer: neither the check that it has
/// `follow` nor `follow` itself runs, and nothing fails.
#[test]
fn stopped_passes_start_no_installer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (binary, log) = script(dir.path(), 0);
    let passes = crate::update_setting::Passes::new();
    passes.stop();
    assert!(!passes.follows(&binary));
    passes.run_binary(&binary, true, true)?;
    let installer = Installer {
        paths: river_pilot_installer::Paths::new(dir.path().to_owned()),
        binary: binary.clone(),
        daemon: true,
    };
    passes.run_installer(&installer, true)?;
    assert!(!log.exists(), "an installer ran after the stop");
    Ok(())
}

/// A stop ends the installer a pass is waiting for, as the daemon's stop
/// must not wait on one that waits for the installer's lock, which an
/// upgrade holds while it restarts the daemon: the pass returns, with no
/// failure, the installer and its group ended before their own end.
#[test]
fn a_stop_ends_the_installer_a_pass_waits_for() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let said = Said::new(dir.path(), "said");
    let mut tether = Tether::new(dir.path());
    let (binary, log) = waiting_installer(dir.path(), &said, &tether);
    let passes = std::sync::Arc::new(crate::update_setting::Passes::new());
    let (sender, passed) = std::sync::mpsc::channel();
    {
        let passes = passes.clone();
        std::thread::spawn(move || {
            let result = passes
                .run_binary(&binary, true, true)
                .map_err(|error| format!("{error:#}"));
            let _ = sender.send(result);
        });
    }
    assert_eq!(
        said.next().as_deref(),
        Some("started"),
        "the installer never started"
    );
    passes.stop();
    let passed = passed.recv_timeout(BOUND);
    // Whatever happened, the stand-in ends once the test lets go.
    tether.release();
    assert_eq!(
        passed.expect("the stop waited for the installer"),
        Ok(()),
        "an installer the stop ended is no failure"
    );
    assert_eq!(
        fs_err::read_to_string(&log)?,
        "follow on --daemon\n",
        "the installer was ended before its own end"
    );
    Ok(())
}
