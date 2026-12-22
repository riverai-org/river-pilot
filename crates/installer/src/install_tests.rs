use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
};

use anyhow::{Result, bail};

use crate::{
    bundle::{self, Platform},
    decide::{Decision, Failure},
    install::{self, settle},
    state::{
        Build, BuildId, Channel, Locked, Paths, Staged, State, Transaction, mark_healthy, now,
        record_launch,
    },
};

const OLD: &str = "261001-aaaaaaaa";
/// The window of another app opened from River Pilot's install path.
const OTHER_WINDOW: u32 = 999;
const NEW: &str = "261002-bbbbbbbb";

/// What the new build does when the installer launches it.
#[derive(Clone, Copy, PartialEq)]
enum Behavior {
    Healthy,
    Crashes,
    NeverStarts,
    FailsLaunchCheck,
    /// Another app is dragged over River Pilot as the new build starts.
    ReplacedByAnotherApp,
    /// Another app is dragged over River Pilot while an install checks the
    /// build it was given.
    ReplacedDuringVerification,
    /// Another app is dragged over River Pilot and opened while River Pilot quits for
    /// an update.
    ReplacedWhileQuitting,
    /// Another app is dragged over River Pilot while the new build's launch is
    /// checked.
    ReplacedDuringLaunchCheck,
}

struct Fake {
    paths: Paths,
    behavior: Behavior,
    alive: RefCell<Vec<u32>>,
    launches: Cell<u32>,
    /// launchd effects the installer asked for, recorded and never done:
    /// a test must never reach the machine's real daemon agent.
    daemon_effects: RefCell<Vec<String>>,
    /// A copy of the older store reported as running.
    migrating: RefCell<Option<String>>,
}

impl Fake {
    fn new(paths: &Paths, behavior: Behavior) -> Self {
        Self {
            paths: paths.clone(),
            behavior,
            alive: RefCell::new(Vec::new()),
            launches: Cell::new(0),
            daemon_effects: RefCell::new(Vec::new()),
            migrating: RefCell::new(None),
        }
    }
}

impl Platform for Fake {
    fn verify_signature(&self, bundle: &Path) -> Result<()> {
        if self.behavior == Behavior::ReplacedDuringVerification {
            let app = crate::state::read(&self.paths)?.app();
            if bundle != app && bundle::foreign(&app).is_none() {
                fs_err::remove_dir_all(&app)?;
                write_foreign_bundle(&app);
            }
        }
        Ok(())
    }

    fn running(&self, _app: &Path) -> Result<Vec<u32>> {
        Ok(self.alive.borrow().clone())
    }

    fn launch(&self, app: &Path) -> Result<()> {
        self.launches.set(self.launches.get() + 1);
        let build = bundle::build(app)?;
        let pid = 1000 + self.launches.get();
        if self.behavior == Behavior::ReplacedByAnotherApp && build.as_str() != OLD {
            fs_err::remove_dir_all(app)?;
            write_foreign_bundle(app);
            return Ok(());
        }
        if build.as_str() == OLD || self.behavior == Behavior::Healthy {
            record_launch(&self.paths, &build, pid)?;
            mark_healthy(&self.paths, &build, pid)?;
            self.alive.borrow_mut().push(pid);
        } else if self.behavior == Behavior::Crashes {
            record_launch(&self.paths, &build, pid)?;
        }
        Ok(())
    }

    fn launch_check(&self, app: &Path) -> Result<()> {
        if self.behavior == Behavior::ReplacedDuringLaunchCheck {
            fs_err::remove_dir_all(app)?;
            write_foreign_bundle(app);
        }
        if self.behavior == Behavior::FailsLaunchCheck {
            bail!("dyld: Library not loaded");
        }
        Ok(())
    }

    fn alive(&self, pid: u32, app: &Path) -> bool {
        if self.behavior == Behavior::ReplacedWhileQuitting && bundle::foreign(app).is_none() {
            fs_err::remove_dir_all(app).unwrap();
            write_foreign_bundle(app);
            self.alive.borrow_mut().push(OTHER_WINDOW);
        }
        self.alive.borrow().contains(&pid)
    }

    fn kill(&self, pid: u32) {
        self.alive.borrow_mut().retain(|alive| *alive != pid);
    }

    fn ensure_daemon_agent(&self, _paths: &Paths, app: &Path) -> Result<()> {
        self.daemon_effects
            .borrow_mut()
            .push(format!("ensure {}", app.display()));
        Ok(())
    }

    fn start_daemon_agent(&self, paths: &Paths, app: &Path) -> Result<()> {
        self.ensure_daemon_agent(paths, app)?;
        self.daemon_effects.borrow_mut().push("kickstart".into());
        Ok(())
    }

    fn migrating(&self, _paths: &Paths) -> Option<String> {
        self.migrating.borrow().clone()
    }

    fn ensure_installer_agent(&self, _paths: &Paths) -> Result<()> {
        self.daemon_effects
            .borrow_mut()
            .push("ensure installer agent".into());
        Ok(())
    }

    fn remove_installer_agent(&self, _paths: &Paths) -> Result<()> {
        self.daemon_effects
            .borrow_mut()
            .push("remove installer agent".into());
        Ok(())
    }
}

impl crate::stale::Manager for Fake {
    /// The real `plutil`, which only reads the test's own files.
    fn plist(&self, file: &Path) -> Result<serde_json::Value> {
        crate::agent::read_plist(file)
    }

    fn unload(&self, label: &str, _file: &Path, _command: &crate::stale::Command) -> Result<()> {
        self.daemon_effects
            .borrow_mut()
            .push(format!("unload {label}"));
        Ok(())
    }
}

/// The machine's real process table (`System::running`/`alive`) for tests
/// about PID identity, with a kill that panics and every launchd effect
/// recorded instead of performed: no test may reach the machine's agents.
struct RealProcesses {
    effects: RefCell<Vec<String>>,
}

impl Platform for RealProcesses {
    fn verify_signature(&self, _bundle: &Path) -> Result<()> {
        Ok(())
    }

    fn running(&self, app: &Path) -> Result<Vec<u32>> {
        bundle::System.running(app)
    }

    fn launch(&self, _app: &Path) -> Result<()> {
        bail!("tests never launch the app")
    }

    fn launch_check(&self, _app: &Path) -> Result<()> {
        Ok(())
    }

    fn alive(&self, pid: u32, app: &Path) -> bool {
        bundle::System.alive(pid, app)
    }

    fn kill(&self, pid: u32) {
        panic!(
            "a test asked to kill pid {pid}: the installer mistook a reused pid for River Pilot"
        );
    }

    fn ensure_daemon_agent(&self, _paths: &Paths, app: &Path) -> Result<()> {
        self.effects
            .borrow_mut()
            .push(format!("ensure {}", app.display()));
        Ok(())
    }

    fn start_daemon_agent(&self, paths: &Paths, app: &Path) -> Result<()> {
        self.ensure_daemon_agent(paths, app)?;
        self.effects.borrow_mut().push("kickstart".into());
        Ok(())
    }

    fn migrating(&self, _paths: &Paths) -> Option<String> {
        None
    }

    fn ensure_installer_agent(&self, _paths: &Paths) -> Result<()> {
        self.effects
            .borrow_mut()
            .push("ensure installer agent".into());
        Ok(())
    }

    fn remove_installer_agent(&self, _paths: &Paths) -> Result<()> {
        self.effects
            .borrow_mut()
            .push("remove installer agent".into());
        Ok(())
    }
}

impl crate::stale::Manager for RealProcesses {
    /// The real `plutil`, which only reads the test's own files.
    fn plist(&self, file: &Path) -> Result<serde_json::Value> {
        crate::agent::read_plist(file)
    }

    fn unload(&self, label: &str, _file: &Path, _command: &crate::stale::Command) -> Result<()> {
        self.effects.borrow_mut().push(format!("unload {label}"));
        Ok(())
    }
}

fn build(id: &str) -> Build {
    Build {
        id: BuildId::parse(id).unwrap(),
        channel: Channel::Release,
    }
}

fn write_bundle(path: &Path, id: &str) {
    fs_err::create_dir_all(path.join("Contents/MacOS")).unwrap();
    fs_err::write(path.join("Contents/MacOS/river-pilot"), id).unwrap();
    fs_err::write(path.join("Contents/MacOS/river-pilot-installer"), "").unwrap();
    fs_err::write(
        path.join("Contents/Info.plist"),
        format!(
            "<dict><key>CFBundleIdentifier</key><string>{}</string>\
             <key>RiverPilotBuildID</key><string>{id}</string>\
             <key>RiverPilotVersion</key><string>0.0.0+{id}</string></dict>",
            bundle::BUNDLE_ID
        ),
    )
    .unwrap();
}

/// An installed old build with the new build staged in the installer's slot.
fn setup() -> (tempfile::TempDir, Paths, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    // The app's own paths, as the app and its installer use them.
    let paths = Paths::app(root.path().join("home"));
    let app = root.path().join("Applications/River Pilot.app");
    write_bundle(&app, OLD);
    write_bundle(&paths.staging(&app), NEW);
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    locked
        .save(&State {
            app: Some(app.clone()),
            installed: Some(build(OLD)),
            staged: Some(Staged {
                build: build(NEW),
                notes: None,
                directory: None,
                over: Some(BuildId::parse(OLD).unwrap()),
            }),
            ..State::default()
        })
        .unwrap();
    (root, paths, app)
}

fn state(paths: &Paths) -> State {
    crate::state::read(paths).unwrap()
}

fn running_build(app: &Path) -> String {
    fs_err::read_to_string(app.join("Contents/MacOS/river-pilot")).unwrap()
}

fn apply(paths: &Paths, fake: &Fake) -> Result<Decision> {
    let mut ready = false;
    let result = install::apply(paths, fake, 1, &BuildId::parse(NEW).unwrap(), &mut || {
        ready = true;
    });
    assert!(ready || result.is_err());
    result
}

#[test]
fn a_healthy_update_is_kept() {
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::Healthy);
    assert_eq!(apply(&paths, &fake).unwrap(), Decision::Commit);
    assert_eq!(running_build(&app), NEW);
    let state = state(&paths);
    assert_eq!(state.installed, Some(build(NEW)));
    assert_eq!(state.transaction, None);
    assert_eq!(state.staged, None);
    assert_eq!(fake.launches.get(), 1);
}

#[test]
fn an_update_that_crashes_is_rolled_back_and_the_old_build_relaunched() {
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::Crashes);
    assert_eq!(
        apply(&paths, &fake).unwrap(),
        Decision::Rollback(Failure::Crashed)
    );
    assert_eq!(running_build(&app), OLD);
    let state = state(&paths);
    assert_eq!(state.installed, Some(build(OLD)));
    assert_eq!(state.rejected, vec![BuildId::parse(NEW).unwrap()]);
    assert!(state.error.unwrap().contains("restored"));
    assert_eq!(fake.launches.get(), 2);
}

#[test]
fn an_update_whose_executable_cannot_load_never_replaces_the_app() {
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::FailsLaunchCheck);
    assert!(apply(&paths, &fake).is_err());
    assert_eq!(running_build(&app), OLD);
    assert_eq!(state(&paths).rejected, vec![BuildId::parse(NEW).unwrap()]);
    assert_eq!(fake.launches.get(), 0);
}

#[test]
fn a_build_without_health_checks_is_installed_without_waiting_for_them() {
    let (_root, paths, app) = setup();
    fs_err::remove_file(
        paths
            .staging(&app)
            .join("Contents/MacOS/river-pilot-installer"),
    )
    .unwrap();
    let fake = Fake::new(&paths, Behavior::NeverStarts);
    assert_eq!(apply(&paths, &fake).unwrap(), Decision::Commit);
    assert_eq!(running_build(&app), NEW);
    assert_eq!(state(&paths).installed, Some(build(NEW)));
    assert_eq!(fake.launches.get(), 1);
}

#[test]
fn an_app_with_unreadable_metadata_is_replaced() {
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::Healthy);
    fs_err::remove_file(app.join("Contents/Info.plist")).unwrap();
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    assert!(
        install::activate(&locked, &mut state, &fake, false)
            .unwrap()
            .is_none()
    );
    assert_eq!(running_build(&app), NEW);
    assert_eq!(locked.load().unwrap().installed, Some(build(NEW)));
}

#[test]
fn a_reused_pid_running_something_else_is_never_killed() {
    let (_root, paths, app) = setup();
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    state.transaction = Some(Transaction {
        from: build(OLD),
        to: build(NEW),
        supervised: false,
        swapped_at: now(),
    });
    bundle::swap(&paths.staging(&app), &app).unwrap();
    let new = BuildId::parse(NEW).unwrap();
    record_launch(&paths, &new, std::process::id()).unwrap();
    record_launch(&paths, &new, std::process::id()).unwrap();
    // This test process holds the recorded pid, is alive, and is not River Pilot:
    // the real process table must say so, and the rollback must not kill
    // it (the wrapper panics if asked). launchd effects are recorded,
    // never performed.
    let platform = RealProcesses {
        effects: RefCell::new(Vec::new()),
    };
    let decision = settle(&locked, &mut state, &paths, &platform).unwrap();
    assert_eq!(decision, Some(Decision::Rollback(Failure::Crashed)));
    assert_eq!(running_build(&app), OLD);
    assert!(
        platform.effects.borrow().iter().any(|e| e == "kickstart"),
        "the rollback asked to restart the daemon: {:?}",
        platform.effects.borrow()
    );
}

/// A copy whose name has accents is seen running, or its update would be
/// taken for one that crashed. An app opened from Finder has no locale.
#[test]
fn a_running_app_with_accents_in_its_name_is_alive() {
    const CHILD: &str = "RIVER_PILOT_TEST_NO_LOCALE";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("install_tests::a_running_app_with_accents_in_its_name_is_alive")
            .env_clear()
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let ran = String::from_utf8_lossy(&output.stdout).contains("1 passed");
        assert!(ran, "{output:?}");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("River Pilot Café 日本.app");
    let executable = bundle::executable(&app);
    fs_err::create_dir_all(executable.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/bin/sleep", &executable).unwrap();
    let mut running = std::process::Command::new(&executable)
        .arg("30")
        .spawn()
        .unwrap();
    let alive = bundle::System.alive(running.id(), &app);
    let found = bundle::System.running(&app);
    running.kill().unwrap();
    running.wait().unwrap();
    assert!(alive);
    assert_eq!(found.unwrap(), [running.id()]);
}

#[test]
fn a_restart_of_a_different_build_than_reviewed_changes_nothing() {
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::Healthy);
    let mut ready = false;
    let other = BuildId::parse("261003-cccccccc").unwrap();
    assert!(install::apply(&paths, &fake, 1, &other, &mut || ready = true).is_err());
    assert!(!ready);
    assert_eq!(running_build(&app), OLD);
}

/// The installer can die at any point. Each case is the disk state at one
/// crash point; the next installer run must leave a launchable app.
#[test]
fn every_crash_point_recovers_to_a_launchable_app() {
    for (name, swapped, launches, healthy, expected) in [
        ("before the swap", false, 0, false, Some(Decision::Abandon)),
        ("after the swap", true, 0, false, Some(Decision::Wait)),
        ("after one crash", true, 1, false, Some(Decision::Wait)),
        (
            "after repeated crashes",
            true,
            2,
            false,
            Some(Decision::Rollback(Failure::Crashed)),
        ),
        (
            "after a healthy launch",
            true,
            1,
            true,
            Some(Decision::Commit),
        ),
    ] {
        let (_root, paths, app) = setup();
        let fake = Fake::new(&paths, Behavior::Healthy);
        let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
        let mut state = locked.load().unwrap();
        state.transaction = Some(Transaction {
            from: build(OLD),
            to: build(NEW),
            supervised: false,
            swapped_at: now(),
        });
        locked.save(&state).unwrap();
        if swapped {
            bundle::swap(&paths.staging(&app), &app).unwrap();
        }
        let new = BuildId::parse(NEW).unwrap();
        for launch in 0..launches {
            record_launch(&paths, &new, 50 + launch).unwrap();
        }
        if healthy {
            mark_healthy(&paths, &new, 50 + launches - 1).unwrap();
        }
        let decision = settle(&locked, &mut state, &paths, &fake).unwrap();
        assert_eq!(decision, expected, "{name}");
        let installed = running_build(&app);
        match decision {
            Some(Decision::Commit | Decision::Wait) => assert_eq!(installed, NEW, "{name}"),
            _ => assert_eq!(installed, OLD, "{name}"),
        }
        let saved = locked.load().unwrap();
        assert_eq!(
            saved.transaction.is_some(),
            decision == Some(Decision::Wait),
            "{name}"
        );
    }
}

#[test]
fn a_missing_app_is_reported_for_reinstallation() {
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::NeverStarts);
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    state.transaction = Some(Transaction {
        from: build(OLD),
        to: build(NEW),
        supervised: true,
        swapped_at: now(),
    });
    fs_err::remove_dir_all(&app).unwrap();
    assert_eq!(
        settle(&locked, &mut state, &paths, &fake).unwrap(),
        Some(Decision::Missing)
    );
    assert_eq!(locked.load().unwrap().transaction, None);
}

#[test]
fn state_written_by_a_newer_installer_survives_an_older_one() {
    let (_root, paths, _app) = setup();
    let mut text: serde_json::Value =
        serde_json::from_str(&fs_err::read_to_string(paths.state()).unwrap()).unwrap();
    text["future_field"] = serde_json::json!({"kept": true});
    fs_err::write(paths.state(), text.to_string()).unwrap();
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    let state = locked.load().unwrap();
    locked.save(&state).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs_err::read_to_string(paths.state()).unwrap()).unwrap();
    assert_eq!(saved["future_field"]["kept"], true);
}

#[test]
fn corrupt_state_is_set_aside_instead_of_blocking_updates() {
    let (_root, paths, _app) = setup();
    fs_err::write(paths.state(), "{not json").unwrap();
    let state = crate::state::read(&paths).unwrap();
    assert_eq!(state.staged, None);
    assert!(fs_err::read_dir(&paths.root).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("corrupt")
    }));
}

/// An unsupervised activation of NEW, swapped in `age` seconds ago, that
/// nothing has launched: what the hourly heal leaves behind when it
/// activates a build while no River Pilot is open and nobody opens it after.
fn unlaunched_activation(paths: &Paths, app: &Path, age: u64) -> Transaction {
    bundle::swap(&paths.staging(app), app).unwrap();
    let locked = Locked::require(paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    let transaction = Transaction {
        from: build(OLD),
        to: build(NEW),
        supervised: false,
        swapped_at: crate::state::now() - age,
    };
    state.transaction = Some(transaction.clone());
    locked.save(&state).unwrap();
    transaction
}

const NEWER: &str = "261003-cccccccc";

#[test]
fn an_unlaunched_activation_waits_for_its_launch_however_old() {
    // Age alone never reverts: the user may simply not have opened River Pilot.
    for age in [0, 60, 7 * 24 * 60 * 60] {
        let (_root, paths, app) = setup();
        let transaction = unlaunched_activation(&paths, &app, age);
        let fake = Fake::new(&paths, Behavior::Healthy);
        let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
        let mut live = locked.load().unwrap();
        assert_eq!(
            install::settle(&locked, &mut live, &paths, &fake).unwrap(),
            Some(Decision::Wait),
            "age={age}"
        );
        assert_eq!(live.transaction, Some(transaction));
        assert_eq!(running_build(&app), NEW);
        assert!(fake.daemon_effects.borrow().is_empty());
    }
}

#[test]
fn a_newer_build_supersedes_an_unlaunched_activation_without_rejecting_it() {
    // The route that gets a newer build onto a machine whose installer
    // activated one that was never opened: the activation is reverted so
    // the newer build is staged and activated from the previous build.
    let (_root, paths, app) = setup();
    unlaunched_activation(&paths, &app, 60);
    let newer = BuildId::parse(NEWER).unwrap();
    let fake = Fake::new(&paths, Behavior::Healthy);
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    let mut live = locked.load().unwrap();
    install::supersede(&locked, &mut live, &paths, &fake, &newer).unwrap();
    assert!(live.transaction.is_none(), "the activation is gone");
    assert_eq!(
        running_build(&app),
        OLD,
        "the previous build is back at the app path"
    );
    assert_eq!(
        bundle::build(&paths.staging(&app)).unwrap().as_str(),
        NEW,
        "the never-opened build sits in the staging slot for `stage` to replace"
    );
    assert_eq!(live.installed, Some(build(OLD)));
    assert!(live.staged.is_none(), "no stale staged record survives");
    assert!(
        live.rejected.is_empty(),
        "a build nothing ran is not held against"
    );
    assert!(live.error.is_none());
    assert_eq!(fake.launches.get(), 0, "nothing was launched or killed");
    assert!(
        fake.daemon_effects.borrow().is_empty(),
        "the daemon keeps running the build the agent already named"
    );
    drop(locked);
    assert_eq!(state(&paths).transaction, None, "persisted");
}

#[test]
fn only_an_unlaunched_unsupervised_idle_activation_of_another_build_is_superseded() {
    let newer = BuildId::parse(NEWER).unwrap();
    for case in [
        "supervised",
        "launched",
        "window running",
        "store copy running",
        "same build",
        "previous build gone",
    ] {
        let (_root, paths, app) = setup();
        let mut transaction = unlaunched_activation(&paths, &app, 60);
        let fake = Fake::new(&paths, Behavior::Healthy);
        match case {
            "supervised" => {
                transaction.supervised = true;
                let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
                let mut st = locked.load().unwrap();
                st.transaction = Some(transaction.clone());
                locked.save(&st).unwrap();
            }
            "launched" => record_launch(&paths, &BuildId::parse(NEW).unwrap(), 4242).unwrap(),
            "window running" => fake.alive.borrow_mut().push(4242),
            "store copy running" => {
                *fake.migrating.borrow_mut() = Some("copying: 5 of 9 files".into())
            }
            "previous build gone" => fs_err::remove_dir_all(paths.staging(&app)).unwrap(),
            _ => {}
        }
        let target = if case == "same build" {
            BuildId::parse(NEW).unwrap()
        } else {
            newer.clone()
        };
        let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
        let mut live = locked.load().unwrap();
        install::supersede(&locked, &mut live, &paths, &fake, &target).unwrap();
        assert_eq!(
            live.transaction,
            Some(transaction),
            "{case}: left in flight"
        );
        assert_eq!(running_build(&app), NEW, "{case}: nothing was moved");
        assert!(fake.daemon_effects.borrow().is_empty(), "{case}");
    }
}

#[test]
fn no_test_double_effect_ever_reaches_launchd() {
    // The seam: every launchd effect the installer can cause goes through
    // `Platform`, which the fake records. An update that rolls back (the
    // path that restarts the daemon) records the effect instead of doing it.
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::Crashes);
    let decision = apply(&paths, &fake).unwrap();
    assert!(matches!(decision, Decision::Rollback(_)));
    assert_eq!(running_build(&app), OLD);
    let effects = fake.daemon_effects.borrow();
    assert!(
        effects.iter().any(|effect| effect.starts_with("ensure ")),
        "the rollback asked for the daemon agent: {effects:?}"
    );
    assert!(effects.contains(&"kickstart".to_owned()), "{effects:?}");
}

/// `setup`, with the app at `name` under `Applications`.
fn setup_at(name: &str) -> (tempfile::TempDir, Paths, PathBuf) {
    let (root, paths, default_app) = setup();
    let app = root.path().join("Applications").join(name);
    fs_err::rename(&default_app, &app).unwrap();
    let old_slot = paths.staging(&default_app);
    let new_slot = paths.staging(&app);
    fs_err::create_dir_all(new_slot.parent().unwrap().parent().unwrap()).unwrap();
    fs_err::rename(old_slot.parent().unwrap(), new_slot.parent().unwrap()).unwrap();
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    state.app = Some(app.clone());
    locked.save(&state).unwrap();
    (root, paths, app)
}

/// A bundle of another app: the old River Pilot beside this one, say.
fn write_foreign_bundle(path: &Path) {
    fs_err::create_dir_all(path.join("Contents/MacOS")).unwrap();
    fs_err::write(path.join("Contents/MacOS/river-pilot"), "other app").unwrap();
    fs_err::write(
        path.join("Contents/Info.plist"),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\
             <key>CFBundleIdentifier</key><string>org.example.other</string>\
             <key>RiverPilotBuildID</key><string>{OLD}</string></dict>\n</plist>\n"
        ),
    )
    .unwrap();
}

/// Every file under `root`, with its contents.
fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut directories = vec![root.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in fs_err::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
            } else {
                files.push((path.clone(), fs_err::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

/// A copy the user renamed (`River Pilot Next.app`) is adopted where it is, and
/// updated and repaired there under that name.
#[test]
fn a_renamed_app_is_adopted_updated_and_repaired_where_it_is() {
    let (root, paths, app) = setup_at("River Pilot Next.app");
    let fake = Fake::new(&paths, Behavior::Healthy);
    install::adopt(&paths, &fake, &app, None, &build(OLD).version(), false).unwrap();
    assert_eq!(state(&paths).app, Some(app.clone()));
    assert!(
        fake.daemon_effects
            .borrow()
            .contains(&format!("ensure {}", app.display())),
        "the daemon runs from the renamed app: {:?}",
        fake.daemon_effects.borrow()
    );
    assert_eq!(apply(&paths, &fake).unwrap(), Decision::Commit);
    assert_eq!(running_build(&app), NEW, "updated in place");
    let staging = paths.staging(&app);
    assert!(
        staging.starts_with(paths.staging_root()),
        "the previous build waits in the private installer staging slot: {}",
        staging.display()
    );
    assert_eq!(
        bundle::build(&staging).unwrap().as_str(),
        OLD,
        "the previous build sits in the renamed app's staging slot"
    );
    assert_ne!(
        staging,
        paths.staging(&root.path().join("Applications/River Pilot.app")),
        "the renamed app's staging slot never collides with the default app's"
    );
    let app_entries: Vec<String> = fs_err::read_dir(root.path().join("Applications"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        app_entries,
        vec!["River Pilot Next.app"],
        "no stray .update directory appears in Applications"
    );

    // A damaged copy is replaced where it is, under its name.
    write_bundle(&paths.staging(&app), NEWER);
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    let mut live = locked.load().unwrap();
    live.staged = Some(Staged {
        build: build(NEWER),
        notes: None,
        directory: None,
        // Checked over the build the state records there.
        over: live
            .installed
            .as_ref()
            .map(|installed| installed.id.clone()),
    });
    fs_err::remove_file(app.join("Contents/Info.plist")).unwrap();
    assert!(
        install::activate(&locked, &mut live, &fake, false)
            .unwrap()
            .is_none()
    );
    assert_eq!(running_build(&app), NEWER);
    assert!(!root.path().join("Applications/River Pilot.app").exists());
}

/// Another app at the install path (the old River Pilot at
/// `/Applications/River Pilot.app`) is never staged beside, swapped, repaired or
/// installed over, and its files stay exactly as they were.
#[test]
fn another_app_at_the_install_path_is_never_touched() {
    let (root, paths, app) = setup();
    fs_err::remove_dir_all(&app).unwrap();
    write_foreign_bundle(&app);
    let before = snapshot(&root.path().join("Applications"));
    let fake = Fake::new(&paths, Behavior::Healthy);

    install::heal(&paths, &fake).unwrap();
    let error = apply(&paths, &fake).unwrap_err();
    assert!(
        format!("{error:#}").contains("is another app (org.example.other)"),
        "{error:#}"
    );
    let error = install::stage(&paths, &fake, None, install::Mode::Reinstall, &mut |_| {})
        .expect_err("staging beside another app is refused");
    assert!(format!("{error:#}").contains("another app"), "{error:#}");
    let staged = root.path().join("staged/River Pilot.app");
    write_bundle(&staged, NEW);
    let error = install::install(&paths, &fake, Channel::Release, Some(&staged)).unwrap_err();
    assert!(format!("{error:#}").contains("another app"), "{error:#}");

    assert_eq!(snapshot(&root.path().join("Applications")), before);
    assert_eq!(fake.launches.get(), 0);
    assert!(fake.alive.borrow().is_empty());
    assert!(
        fake.daemon_effects.borrow().is_empty(),
        "no agent points at another app: {:?}",
        fake.daemon_effects.borrow()
    );
}

/// This app's installer state moves out of the folder every River Pilot app
/// shared when the app it names is this app, once no update is settling
/// there; another app's state there is left exactly as it is, unlocked.
#[test]
fn only_this_apps_shared_state_moves_to_its_own_folder() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let paths = Paths::app(home.clone());
    let shared = Paths::new(home);
    let fake = Fake::new(&paths, Behavior::Healthy);
    assert_ne!(paths.root, shared.root);
    let theirs = root.path().join("Applications/River Pilot.app");
    write_foreign_bundle(&theirs);
    let state = |app: &Path| {
        format!(
            "{{\"app\": {:?}, \"installed\": {{\"id\": \"{OLD}\", \"channel\": \"release\"}}}}\n",
            app.display().to_string()
        )
    };
    fs_err::create_dir_all(&shared.root).unwrap();
    fs_err::write(shared.state(), state(&theirs)).unwrap();
    fs_err::write(shared.health(), "{}").unwrap();
    let before = snapshot(&shared.root);
    assert!(!crate::state::shared_state_is_ours(&shared));
    let kept = install::adopt_shared_state(&shared, &fake).unwrap();
    assert_eq!(kept.root, paths.root, "this app goes on in its own folder");
    assert_eq!(snapshot(&shared.root), before, "another app's state stays");
    assert!(!paths.state().exists());

    let ours = root.path().join("Applications/River Pilot Next.app");
    write_bundle(&ours, OLD);
    fs_err::write(
        ours.join("Contents/Info.plist"),
        format!(
            "<dict><key>CFBundleIdentifier</key><string>{}</string>\
             <key>RiverPilotBuildID</key><string>{OLD}</string></dict>",
            bundle::BUNDLE_ID
        ),
    )
    .unwrap();
    // An update settling there waits: the state moves at the next launch.
    let settling = format!(
        "{{\"app\": {:?}, \"transaction\": {{\"from\": {{\"id\": \"{OLD}\", \"channel\": \"release\"}}, \"to\": {{\"id\": \"{NEW}\", \"channel\": \"release\"}}, \"supervised\": true, \"swapped_at\": 1}}}}\n",
        ours.display().to_string()
    );
    fs_err::write(shared.state(), &settling).unwrap();
    assert!(crate::state::shared_state_is_ours(&shared));
    assert_eq!(
        install::adopt_shared_state(&shared, &fake).unwrap().root,
        shared.root
    );
    // Until it moves, the app's installer, and the daemon keeping it in step
    // with the automatic-update setting, use the shared state.
    assert_eq!(Paths::app_in_use(paths.home.clone()).root, shared.root);
    assert_eq!(fs_err::read_to_string(shared.state()).unwrap(), settling);
    assert!(!paths.state().exists());

    fs_err::write(shared.state(), state(&ours)).unwrap();
    let moved = install::adopt_shared_state(&shared, &fake).unwrap();
    assert_eq!(moved.root, paths.root);
    assert_eq!(
        fs_err::read_to_string(paths.state()).unwrap(),
        state(&ours),
        "this app's state moved"
    );
    assert_eq!(
        *fake.daemon_effects.borrow(),
        ["remove installer agent"],
        "the agent whose older installer would write there again is unloaded, only for the move"
    );
    assert!(paths.health().is_file());
    assert!(!shared.state().exists());
    assert_eq!(crate::state::read(&paths).unwrap().app, Some(ours));
    // An operation that began on the shared folder and outlives the move
    // stops instead of writing a state there for no app of its own.
    let error = Locked::require(&shared, std::time::Duration::ZERO)
        .unwrap()
        .load()
        .unwrap_err();
    assert!(format!("{error:#}").contains("moved to"), "{error:#}");
}

/// A binary `Info.plist` (as `plutil` reads it) names another app as well
/// as an XML one does, and a record naming no identifier is not this app's.
#[test]
fn a_bundle_is_identified_from_a_binary_plist_too() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("River Pilot.app");
    write_foreign_bundle(&app);
    let plist = app.join("Contents/Info.plist");
    let status = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "binary1"])
        .arg(&plist)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(fs_err::read_to_string(&plist).is_err(), "now binary");
    assert_eq!(bundle::foreign(&app).as_deref(), Some("org.example.other"));
    fs_err::write(&plist, "<dict></dict>").unwrap();
    assert!(bundle::foreign(&app).is_some());
    fs_err::remove_file(&plist).unwrap();
    assert_eq!(
        bundle::foreign(&app),
        None,
        "no record: a damaged copy of this app"
    );
}

/// An update in flight whose install path now holds another app (put there
/// by hand) is never rolled back over: settling waits, and leaves both the
/// other app and this app's previous build where they are.
#[test]
fn an_update_in_flight_never_rolls_back_over_another_app() {
    let (root, paths, app) = setup();
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    let mut live = locked.load().unwrap();
    live.transaction = Some(Transaction {
        from: build(OLD),
        to: build(NEW),
        supervised: false,
        swapped_at: 0,
    });
    locked.save(&live).unwrap();
    fs_err::remove_dir_all(&app).unwrap();
    write_foreign_bundle(&app);
    let before = snapshot(&root.path().join("Applications"));
    let fake = Fake::new(&paths, Behavior::Healthy);
    assert_eq!(
        install::settle(&locked, &mut live, &paths, &fake).unwrap(),
        Some(Decision::Wait)
    );
    drop(locked);
    install::heal(&paths, &fake).unwrap();
    assert_eq!(snapshot(&root.path().join("Applications")), before);
    assert!(state(&paths).transaction.is_some());
    assert!(fake.daemon_effects.borrow().is_empty());
}

/// Adopting this app, run from a copy elsewhere, while an update in flight
/// still names a path another app now holds: that update is retired, this
/// copy's path is recorded, and the daemon's agent is never pointed at
/// the other app.
#[test]
fn adopt_never_points_the_daemon_at_another_app() {
    let (root, paths, app) = setup();
    let locked = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    let mut live = locked.load().unwrap();
    live.transaction = Some(Transaction {
        from: build(OLD),
        to: build(NEW),
        supervised: false,
        swapped_at: 0,
    });
    locked.save(&live).unwrap();
    drop(locked);
    fs_err::remove_dir_all(&app).unwrap();
    write_foreign_bundle(&app);
    let ours = root.path().join("Applications/River Pilot Next.app");
    write_bundle(&ours, OLD);
    let before = snapshot(&root.path().join("Applications"));
    let fake = Fake::new(&paths, Behavior::Healthy);
    install::adopt(&paths, &fake, &ours, None, &build(OLD).version(), false).unwrap();
    assert_eq!(snapshot(&root.path().join("Applications")), before);
    let effects = fake.daemon_effects.borrow();
    assert!(
        !effects
            .iter()
            .any(|effect| effect == &format!("ensure {}", app.display())),
        "{effects:?}"
    );
    assert!(
        effects.contains(&format!("ensure {}", ours.display())),
        "the daemon runs from this copy: {effects:?}"
    );
    let state = state(&paths);
    assert!(
        state.transaction.is_none(),
        "the orphaned update is retired"
    );
    assert!(
        state.staged.is_none() && state.pending.is_none(),
        "with its staged build, which sits beside the other app"
    );
    assert_eq!(state.app, Some(ours.clone()), "updates go to this copy now");
}

/// Another app dragged over River Pilot while a supervised update waits for the
/// new build to start: the supervisor stops and lets go of the installer's
/// lock, launching nothing more and swapping nothing back over that app.
#[test]
fn a_supervised_update_stops_when_another_app_replaces_river_pilot() {
    let (_root, paths, app) = setup();
    let (sender, receiver) = std::sync::mpsc::channel();
    let supervising = paths.clone();
    std::thread::spawn(move || {
        let fake = Fake::new(&supervising, Behavior::ReplacedByAnotherApp);
        let result = apply(&supervising, &fake)
            .map(|decision| format!("{decision:?}"))
            .map_err(|error| format!("{error:#}"));
        let _ = sender.send((result, fake.launches.get()));
    });
    let (result, launches) = receiver
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the supervisor never let go of the update");
    let error = result.unwrap_err();
    assert!(error.contains("another app (org.example.other)"), "{error}");
    assert_eq!(launches, 1, "nothing launched after the other app came");
    assert_eq!(bundle::foreign(&app).as_deref(), Some("org.example.other"));
    assert!(
        Locked::require(&paths, std::time::Duration::ZERO).is_ok(),
        "the installer's lock is free again"
    );
}

/// After a failed restart the installer brings River Pilot back, but never
/// another app that is now at its install path.
#[test]
fn a_failed_restart_never_relaunches_another_app() {
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::Healthy);
    install::relaunch(&paths, &fake);
    assert_eq!(fake.launches.get(), 1, "this River Pilot comes back");
    fs_err::remove_dir_all(&app).unwrap();
    write_foreign_bundle(&app);
    let fake = Fake::new(&paths, Behavior::Healthy);
    install::relaunch(&paths, &fake);
    assert_eq!(fake.launches.get(), 0, "another app is never launched");
}

/// GitHub, ordering every build given to an install after the installed
/// one; nothing is published or downloaded.
struct Newer;

impl install::Source for Newer {
    fn pointer(&self, channel: Channel) -> Result<crate::release::Pointer> {
        bail!("no {} build is published here", channel.name())
    }

    fn compare(&self, _base: &str, _head: &str) -> Result<String> {
        Ok("ahead\n".to_owned())
    }

    fn fetch(
        &self,
        _pointer: &crate::release::Pointer,
        _channel: Channel,
        _downloads: &Path,
        _report: &mut dyn FnMut(install::Event),
    ) -> Result<install::Fetched> {
        bail!("nothing is downloaded here")
    }
}

/// Another app dragged over River Pilot while an install checks the build it was
/// given: the install stops before any agent points at that app.
#[test]
fn an_install_never_points_an_agent_at_another_app_that_came_meanwhile() {
    let (root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::ReplacedDuringVerification);
    let staged = root.path().join("staged/River Pilot.app");
    write_bundle(&staged, NEW);
    let error =
        install::install_from(&paths, &fake, &Newer, Channel::Release, Some(&staged)).unwrap_err();
    assert!(format!("{error:#}").contains("another app"), "{error:#}");
    assert_eq!(bundle::foreign(&app).as_deref(), Some("org.example.other"));
    assert_eq!(fake.launches.get(), 0);
    assert!(
        fake.daemon_effects.borrow().is_empty(),
        "no agent points at another app: {:?}",
        fake.daemon_effects.borrow()
    );
}

/// Another app dragged over River Pilot and opened while River Pilot quits for an
/// update: its window is never stopped, and nothing is swapped over it.
#[test]
fn an_update_never_stops_another_apps_window() {
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::ReplacedWhileQuitting);
    let error = apply(&paths, &fake).unwrap_err();
    assert!(format!("{error:#}").contains("another app"), "{error:#}");
    assert!(
        fake.alive.borrow().contains(&OTHER_WINDOW),
        "the other app's window runs on"
    );
    assert_eq!(fake.launches.get(), 0);
    assert_eq!(bundle::foreign(&app).as_deref(), Some("org.example.other"));
}

/// Another app dragged over River Pilot while the new build's launch is checked:
/// the update never opens it.
#[test]
fn an_update_never_launches_another_app_that_came_during_its_check() {
    let (_root, paths, app) = setup();
    let fake = Fake::new(&paths, Behavior::ReplacedDuringLaunchCheck);
    let error = apply(&paths, &fake).unwrap_err();
    assert!(format!("{error:#}").contains("another app"), "{error:#}");
    assert_eq!(fake.launches.get(), 0, "nothing is opened");
    assert_eq!(bundle::foreign(&app).as_deref(), Some("org.example.other"));
}

/// A launch agent's property list running `arguments`.
fn launch_agent(label: &str, arguments: &[&str]) -> String {
    let arguments: String = arguments
        .iter()
        .map(|argument| format!("<string>{argument}</string>"))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>{arguments}</array>
	<key>KeepAlive</key>
	<true/>
</dict>
</plist>
"#
    )
}

/// The agents another app left in `home`: its daemon agent running the
/// daemon of the app at `app`, its installer agent running the shared
/// installer's heal, and two that stay whatever happens: an unrelated
/// agent and the daemon of an app at another path.
fn plant_agents(home: &Path, app: &Path, elsewhere: &Path) -> PathBuf {
    let agents = home.join("Library/LaunchAgents");
    fs_err::create_dir_all(&agents).unwrap();
    let river_pilot = bundle::executable(app);
    let installer = Paths::new(home.to_owned()).installer();
    let other = bundle::executable(elsewhere);
    for (label, arguments) in [
        (
            "org.example.river-pilot.daemon",
            vec![river_pilot.to_str().unwrap(), "daemon", "run"],
        ),
        (
            "org.example.river-pilot.installer",
            vec![installer.to_str().unwrap(), "heal"],
        ),
        ("org.example.sync", vec!["/usr/local/bin/sync"]),
        (
            "org.example.legacy.daemon",
            vec![other.to_str().unwrap(), "daemon", "run"],
        ),
    ] {
        fs_err::write(
            agents.join(format!("{label}.plist")),
            launch_agent(label, &arguments),
        )
        .unwrap();
    }
    agents
}

fn agent_files(agents: &Path) -> Vec<String> {
    let mut files: Vec<String> = fs_err::read_dir(agents)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    files
}

fn unloads(fake: &Fake) -> Vec<String> {
    fake.daemon_effects
        .borrow()
        .iter()
        .filter(|effect| effect.starts_with("unload "))
        .cloned()
        .collect()
}

/// How long a test's retirement waits for a held lock.
const WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// The older app's builds, which are never this app's.
const THEIRS: &str = "261123-e4a54851";
const THEIRS_STAGED: &str = "261124-2533a375";

/// The state an older app under another identifier kept in the shared
/// folder, naming `app`: its build installed there, a newer one staged
/// and waiting.
fn replaced_state(app: &Path) -> String {
    format!(
        r#"{{"channel": "main", "app": {:?}, "disabled": false, "installed": {{"id": "{THEIRS}", "channel": "main"}}, "staged": {{"build": {{"id": "{THEIRS_STAGED}", "channel": "main"}}, "notes": null}}, "rejected": [], "transaction": null, "pending": {{"over": "{THEIRS}", "since": 1}}, "error": null}}"#,
        app.display().to_string()
    )
}

/// This app dragged over an older River Pilot of another identifier at the same
/// path, in Finder: adoption boots out that app's agents that run this
/// app's daemon and reinstall that app here (its heal first), turns its
/// updates off by hand so a heal run by hand stops before it looks at this
/// path, never moves its state or its staged build into this app's, and
/// leaves an app at another path, and every other agent, alone.
#[test]
fn adopting_over_a_replaced_app_retires_its_agents_and_never_takes_its_state() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let paths = Paths::app(home.clone());
    let shared = Paths::new(home.clone());
    let app = root.path().join("Applications/River Pilot.app");
    write_bundle(&app, OLD);
    let elsewhere = root.path().join("Applications/River Pilot Legacy.app");
    write_foreign_bundle(&elsewhere);
    fs_err::create_dir_all(&shared.root).unwrap();
    fs_err::write(shared.state(), replaced_state(&app)).unwrap();
    fs_err::create_dir_all(shared.installer().parent().unwrap()).unwrap();
    fs_err::write(shared.installer(), "the older app's installer").unwrap();
    let agents = plant_agents(&home, &app, &elsewhere);
    assert!(crate::state::shared_state_is_replaced(&shared));
    assert!(!crate::state::shared_state_is_ours(&shared));
    assert_eq!(
        Paths::app_in_use(home.clone()).root,
        paths.root,
        "nothing of this app's runs on the older app's state"
    );

    let fake = Fake::new(&paths, Behavior::Healthy);
    install::adopt(
        &paths,
        &fake,
        &app,
        Some(Channel::Main),
        &build(OLD).version(),
        false,
    )
    .unwrap();
    assert_eq!(
        unloads(&fake),
        [
            "unload org.example.river-pilot.installer",
            "unload org.example.river-pilot.daemon"
        ],
        "the heal that would reinstall the older app first, then the second daemon"
    );
    let effects = fake.daemon_effects.borrow().clone();
    let first_own = effects
        .iter()
        .position(|effect| !effect.starts_with("unload "))
        .unwrap();
    assert_eq!(first_own, 2, "before this app's own agents: {effects:?}");
    assert_eq!(
        agent_files(&agents),
        ["org.example.legacy.daemon.plist", "org.example.sync.plist"]
    );

    let theirs = crate::state::read(&shared).unwrap();
    assert!(
        theirs.disabled && !theirs.disabled_by_setting,
        "pinned off by hand"
    );
    assert_eq!(
        theirs.extra.get("replacedBy"),
        Some(&serde_json::Value::from(bundle::BUNDLE_ID)),
        "marked as this app's pin, not the user's"
    );
    assert_eq!(
        theirs.installed.unwrap().id.as_str(),
        THEIRS,
        "otherwise as it was"
    );
    assert_eq!(theirs.staged.unwrap().build.id.as_str(), THEIRS_STAGED);
    assert_eq!(theirs.app, Some(app.clone()));

    let ours = state(&paths);
    assert_eq!(ours.app, Some(app.clone()));
    assert_eq!(ours.channel, Some(Channel::Main));
    assert_eq!(ours.installed, Some(build(OLD)));
    assert!(ours.staged.is_none() && ours.pending.is_none() && ours.transaction.is_none());
    assert!(ours.rejected.is_empty() && !ours.disabled);

    // A second launch finds nothing more to do and changes nothing.
    let before = snapshot(&shared.root);
    fake.daemon_effects.borrow_mut().clear();
    install::adopt(&paths, &fake, &app, None, &build(OLD).version(), false).unwrap();
    assert!(unloads(&fake).is_empty());
    assert_eq!(snapshot(&shared.root), before);
}

/// The older app renamed and kept at another path, taking turns with this
/// one: its state names that path, so its agents, its installer and its
/// state are left exactly as they are.
#[test]
fn an_older_app_at_another_path_keeps_its_agents_and_state() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let paths = Paths::app(home.clone());
    let shared = Paths::new(home.clone());
    let app = root.path().join("Applications/River Pilot.app");
    write_bundle(&app, OLD);
    let elsewhere = root.path().join("Applications/River Pilot Legacy.app");
    write_foreign_bundle(&elsewhere);
    fs_err::create_dir_all(&shared.root).unwrap();
    fs_err::write(shared.state(), replaced_state(&elsewhere)).unwrap();
    fs_err::create_dir_all(shared.installer().parent().unwrap()).unwrap();
    fs_err::write(shared.installer(), "the older app's installer").unwrap();
    // Its agents run its own daemon and its own heal.
    let agents = plant_agents(&home, &elsewhere, &elsewhere);
    let before = (snapshot(&shared.root), agent_files(&agents));
    assert!(!crate::state::shared_state_is_replaced(&shared));

    let fake = Fake::new(&paths, Behavior::Healthy);
    install::adopt(&paths, &fake, &app, None, &build(OLD).version(), false).unwrap();
    assert!(
        unloads(&fake).is_empty(),
        "{:?}",
        fake.daemon_effects.borrow()
    );
    assert_eq!((snapshot(&shared.root), agent_files(&agents)), before);
}

/// With only the older app's installer left and no state of its own, its
/// next heal would start from the default state, which names the default
/// path: when this app is what is there, that installer counts too.
#[test]
fn a_replaced_apps_installer_without_a_state_counts_too() {
    let root = tempfile::tempdir().unwrap();
    let shared = Paths::new(root.path().join("home"));
    let default = root.path().join("Applications/River Pilot.app");
    write_bundle(&default, OLD);
    assert!(
        !crate::state::replaced_with_default(&shared, &default),
        "no installer, no state: nothing would heal it"
    );
    fs_err::create_dir_all(shared.installer().parent().unwrap()).unwrap();
    fs_err::write(shared.installer(), "the older app's installer").unwrap();
    assert!(crate::state::replaced_with_default(&shared, &default));
    fs_err::remove_dir_all(&default).unwrap();
    write_foreign_bundle(&default);
    assert!(
        !crate::state::replaced_with_default(&shared, &default),
        "the older app still there is its own"
    );
}

/// A River Pilot of this app from before each app kept its own state, its
/// updates pinned off by hand, replaced in Finder by a newer build of the
/// same app: its state no longer records the build there, so it counts as
/// replaced, and the user's choices in it (the pin, the channel, the builds
/// rolled back) start this app's own state. Updates stay off.
#[test]
fn a_replaced_state_hands_its_users_choices_to_this_apps_own() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let paths = Paths::app(home.clone());
    let shared = Paths::new(home.clone());
    let app = root.path().join("Applications/River Pilot.app");
    write_bundle(&app, NEW);
    fs_err::create_dir_all(&shared.root).unwrap();
    fs_err::write(
        shared.state(),
        format!(
            r#"{{"channel": "main", "app": {:?}, "disabled": true, "installed": {{"id": "{OLD}", "channel": "main"}}, "rejected": ["{THEIRS}"]}}"#,
            app.display().to_string()
        ),
    )
    .unwrap();
    assert!(crate::state::shared_state_is_replaced(&shared));
    let fake = Fake::new(&paths, Behavior::Healthy);
    install::adopt(&paths, &fake, &app, None, &build(NEW).version(), false).unwrap();
    let ours = state(&paths);
    assert!(
        ours.disabled && !ours.disabled_by_setting,
        "still pinned off by hand"
    );
    assert_eq!(ours.channel, Some(Channel::Main));
    assert_eq!(ours.rejected, [BuildId::parse(THEIRS).unwrap()]);
    assert_eq!(ours.installed, Some(build(NEW)));
    let effects = fake.daemon_effects.borrow().clone();
    assert!(
        effects.contains(&"remove installer agent".to_owned())
            && !effects.contains(&"ensure installer agent".to_owned()),
        "no update is scheduled: {effects:?}"
    );
    // The pin this app left in the replaced state is not the user's: a
    // state of its own started again leaves it behind.
    fs_err::remove_file(paths.state()).unwrap();
    fs_err::write(
        shared.state(),
        replaced_state(&app).replace(
            r#""disabled": false"#,
            r#""disabled": true, "replacedBy": "ai.river.pilot""#,
        ),
    )
    .unwrap();
    install::adopt(&paths, &fake, &app, None, &build(NEW).version(), false).unwrap();
    assert!(!state(&paths).disabled);
}

/// The older app adopting its renamed copy at the very moment this app
/// looks: it holds its state's lock and names its new path before letting
/// go. This app waits for the lock and asks again under it, so that app's
/// installer agent, which now heals its own path, stays; this app's daemon
/// under that app's label goes either way.
#[test]
fn the_replaced_installer_is_judged_again_under_its_lock() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let paths = Paths::app(home.clone());
    let shared = Paths::new(home.clone());
    let app = root.path().join("Applications/River Pilot.app");
    write_bundle(&app, OLD);
    let elsewhere = root.path().join("Applications/River Pilot Legacy.app");
    write_foreign_bundle(&elsewhere);
    fs_err::create_dir_all(&shared.root).unwrap();
    fs_err::write(shared.state(), replaced_state(&app)).unwrap();
    fs_err::create_dir_all(shared.installer().parent().unwrap()).unwrap();
    fs_err::write(shared.installer(), "the older app's installer").unwrap();
    let agents = plant_agents(&home, &app, &elsewhere);
    let held = Locked::require(&shared, std::time::Duration::ZERO).unwrap();
    let (entered, waiting) = std::sync::mpsc::channel::<()>();
    let adopting = std::thread::spawn({
        let shared = shared.clone();
        let elsewhere = elsewhere.clone();
        move || {
            waiting.recv().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
            fs_err::write(shared.state(), replaced_state(&elsewhere)).unwrap();
            drop(held);
        }
    });
    let fake = Fake::new(&paths, Behavior::Healthy);
    entered.send(()).unwrap();
    install::retire_replaced(&paths, &fake, &app, WAIT);
    adopting.join().unwrap();
    assert_eq!(unloads(&fake), ["unload org.example.river-pilot.daemon"]);
    assert!(
        agents
            .join("org.example.river-pilot.installer.plist")
            .is_file()
    );
    assert!(!crate::state::read(&shared).unwrap().disabled);
    assert!(
        !paths.state().exists(),
        "nothing of that app's starts this one's"
    );

    // A lock held past the wait leaves the installer for the next launch.
    fs_err::write(shared.state(), replaced_state(&app)).unwrap();
    let held = Locked::require(&shared, std::time::Duration::ZERO).unwrap();
    assert_eq!(
        install::retire_replaced(&paths, &fake, &app, WAIT),
        install::Retired::Deferred
    );
    assert!(
        agents
            .join("org.example.river-pilot.installer.plist")
            .is_file()
    );
    drop(held);
    install::retire_replaced(&paths, &fake, &app, WAIT);
    assert!(
        !agents
            .join("org.example.river-pilot.installer.plist")
            .exists()
    );
    assert!(crate::state::read(&shared).unwrap().disabled);
}

/// Adoption while the replaced app's state is locked elsewhere past the
/// wait, or while retiring it fails: it goes no further, so this app's
/// state does not start without the user's choices and no update is
/// scheduled; once the lock is free,
/// adoption carries them over. A state of this app's that something else
/// started meanwhile (a check for updates) gets them too, merged: its own
/// channel stays, the pin by hand is added.
#[test]
fn adoption_waits_for_the_hand_over_of_the_users_choices() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let paths = Paths::app(home.clone());
    let shared = Paths::new(home.clone());
    let app = root.path().join("Applications/River Pilot.app");
    write_bundle(&app, NEW);
    fs_err::create_dir_all(&shared.root).unwrap();
    let pinned = format!(
        r#"{{"channel": "main", "app": {:?}, "disabled": true, "installed": {{"id": "{THEIRS}", "channel": "main"}}, "rejected": ["{THEIRS_STAGED}"]}}"#,
        app.display().to_string()
    );
    fs_err::write(shared.state(), &pinned).unwrap();
    let fake = Fake::new(&paths, Behavior::Healthy);
    let held = Locked::require(&shared, std::time::Duration::ZERO).unwrap();
    let error =
        install::adopt(&paths, &fake, &app, None, &build(NEW).version(), false).unwrap_err();
    assert!(format!("{error:#}").contains("busy"), "{error:#}");
    assert!(!paths.state().exists());
    assert!(
        !fake
            .daemon_effects
            .borrow()
            .contains(&"ensure installer agent".to_owned())
    );
    drop(held);
    // Nor when retiring it fails: here its lock cannot even be opened.
    let lock = shared.root.join("lock");
    fs_err::remove_file(&lock).unwrap();
    fs_err::create_dir(&lock).unwrap();
    assert_eq!(
        install::retire_replaced(&paths, &fake, &app, WAIT),
        install::Retired::Failed
    );
    let error =
        install::adopt(&paths, &fake, &app, None, &build(NEW).version(), false).unwrap_err();
    assert!(
        format!("{error:#}").contains("could not be retired"),
        "{error:#}"
    );
    assert!(!paths.state().exists());
    fs_err::remove_dir(&lock).unwrap();
    install::adopt(&paths, &fake, &app, None, &build(NEW).version(), false).unwrap();
    let ours = state(&paths);
    assert!(ours.disabled && !ours.disabled_by_setting);
    assert_eq!(ours.channel, Some(Channel::Main));
    assert_eq!(ours.rejected, [BuildId::parse(THEIRS_STAGED).unwrap()]);

    // A state of this app's started meanwhile: merged into.
    fs_err::write(
        paths.state(),
        r#"{"channel": "release", "rejected": ["261001-aaaaaaaa"]}"#,
    )
    .unwrap();
    fs_err::write(shared.state(), &pinned).unwrap();
    assert_eq!(
        install::retire_replaced(&paths, &fake, &app, WAIT),
        install::Retired::Done
    );
    let ours = state(&paths);
    assert!(
        ours.disabled && !ours.disabled_by_setting,
        "the pin is added"
    );
    assert_eq!(
        ours.channel,
        Some(Channel::Release),
        "its own channel stays"
    );
    assert_eq!(
        ours.rejected,
        [
            BuildId::parse(OLD).unwrap(),
            BuildId::parse(THEIRS_STAGED).unwrap()
        ]
    );
    // Handed over once: the replaced state is marked, and never again.
    fs_err::write(paths.state(), r#"{"channel": "release"}"#).unwrap();
    install::retire_replaced(&paths, &fake, &app, WAIT);
    assert!(!state(&paths).disabled);
}
