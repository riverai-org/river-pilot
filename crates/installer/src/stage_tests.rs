//! A check never installs an older app build than the installed one on its
//! own (`install::stage`, `install::heal`), on macOS and Linux alike.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Result, anyhow, bail, ensure};

use crate::{
    bundle::{self, Platform},
    install::{self, Event, Fetched, Mode, Outcome, Source},
    release::Pointer,
    state::{
        Behind, Build, BuildId, Channel, GoBack, HealthLock, Locked, Paths, Staged, State,
        Transaction, mark_healthy, mark_healthy_if_current, read_health, record_launch,
    },
};

/// A main build a user installed from a DMG.
const INSTALLED: &str = "261125-eb355e68";
/// The release channel's build, from an earlier commit.
const OLDER: &str = "261120-5afec96b";
/// A later release, from a later commit.
const NEWER: &str = "261126-963df909";

fn build(id: &str, channel: Channel) -> Build {
    Build {
        id: BuildId::parse(id).unwrap(),
        channel,
    }
}

/// An app bundle of `id` on `channel`, laid out for macOS and Linux both.
/// It carries no installer, so activating it needs no launch check.
fn write_bundle(path: &Path, id: &str, channel: Channel) {
    write_bundle_with_timestamp(path, id, channel, None);
}

fn write_bundle_with_timestamp(path: &Path, id: &str, channel: Channel, timestamp: Option<u64>) {
    let version = build(id, channel).version();
    fs_err::create_dir_all(path.join("Contents/MacOS")).unwrap();
    fs_err::write(path.join("Contents/MacOS/river-pilot"), id).unwrap();
    fs_err::write(path.join("river-pilot"), id).unwrap();
    fs_err::write(path.join("river-pilot.exe"), id).unwrap();
    let ts_plist = timestamp
        .map(|ts| format!("<key>RiverPilotBuildTimestamp</key><string>{ts}</string>"))
        .unwrap_or_default();
    fs_err::write(
        path.join("Contents/Info.plist"),
        format!(
            "<dict><key>CFBundleIdentifier</key><string>{}</string>\
             <key>RiverPilotBuildID</key><string>{id}</string>\
             <key>RiverPilotVersion</key><string>{version}</string>{ts_plist}</dict>",
            bundle::BUNDLE_ID
        ),
    )
    .unwrap();
    let mut info = serde_json::json!({
        "CFBundleIdentifier": bundle::BUNDLE_ID,
        "RiverPilotBuildID": id,
        "RiverPilotVersion": version,
    });
    if let Some(ts) = timestamp {
        info["RiverPilotBuildTimestamp"] = serde_json::Value::String(ts.to_string());
    }
    fs_err::write(path.join(bundle::LINUX_INFO), info.to_string()).unwrap();
}

/// The release channels, as GitHub would answer for them.
struct Channels {
    root: PathBuf,
    published: RefCell<HashMap<Channel, (&'static str, Option<u64>)>>,
    /// GitHub's comparison status of each channel commit to the installed
    /// one's, or the error asking fails with.
    statuses: RefCell<HashMap<&'static str, Result<&'static str, &'static str>>>,
    /// GitHub's status of one commit to another, ahead of `statuses`.
    pairs: RefCell<HashMap<(&'static str, &'static str), &'static str>>,
    compared: RefCell<Vec<(String, String)>>,
    fetched: RefCell<Vec<String>>,
    /// Optional override for the timestamp embedded inside the fetched archive
    /// (defaults to `pointer.build_timestamp`), to test forged-pointer detection.
    archive_timestamp_override: Cell<Option<Option<u64>>>,
    /// Runs once while the next pointer request is under way.
    on_pointer: RefCell<Option<Box<dyn FnOnce()>>>,
    /// Runs once while the next download is under way.
    on_fetch: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl Channels {
    fn new(root: &Path) -> Self {
        Self {
            root: root.join("archives"),
            published: RefCell::default(),
            statuses: RefCell::default(),
            pairs: RefCell::default(),
            compared: RefCell::default(),
            fetched: RefCell::default(),
            archive_timestamp_override: Cell::new(None),
            on_pointer: RefCell::default(),
            on_fetch: RefCell::default(),
        }
    }

    /// `channel` publishes `id`, which GitHub orders as `status` against
    /// the installed commit.
    fn publish(
        &self,
        channel: Channel,
        id: &'static str,
        status: Result<&'static str, &'static str>,
    ) {
        self.publish_with_timestamp(channel, id, None, status);
    }

    fn publish_with_timestamp(
        &self,
        channel: Channel,
        id: &'static str,
        timestamp: Option<u64>,
        status: Result<&'static str, &'static str>,
    ) {
        self.published.borrow_mut().insert(channel, (id, timestamp));
        self.statuses.borrow_mut().insert(&id[7..], status);
    }
}

impl Source for Channels {
    fn pointer(&self, channel: Channel) -> Result<Pointer> {
        if let Some(meanwhile) = self.on_pointer.borrow_mut().take() {
            meanwhile();
        }
        let (id, build_timestamp) = *self
            .published
            .borrow()
            .get(&channel)
            .ok_or_else(|| anyhow!("no {} build", channel.name()))?;
        Ok(Pointer {
            build: BuildId::parse(id)?,
            build_timestamp,
            manifest: String::new(),
            from_cdn: false,
            github_channel_build: None,
        })
    }

    fn compare(&self, base: &str, head: &str) -> Result<String> {
        self.compared
            .borrow_mut()
            .push((base.to_owned(), head.to_owned()));
        if let Some(status) = self.pairs.borrow().get(&(base, head)) {
            return Ok(format!("{status}\n"));
        }
        match self.statuses.borrow().get(head) {
            Some(Ok(status)) => Ok(format!("{status}\n")),
            Some(Err(error)) => bail!("{error}"),
            None => bail!("nothing to compare {head} with"),
        }
    }

    fn fetch(
        &self,
        pointer: &Pointer,
        channel: Channel,
        _downloads: &Path,
        report: &mut dyn FnMut(Event),
    ) -> Result<Fetched> {
        let id = pointer.build.as_str();
        self.fetched.borrow_mut().push(id.to_owned());
        if let Some(meanwhile) = self.on_fetch.borrow_mut().take() {
            meanwhile();
        }
        report(Event::Downloading {
            received: 0,
            total: None,
        });
        let name = std::ffi::OsString::from(crate::state::staging_bundle_name());
        let source = self.root.join(id).join(&name);
        let embedded_ts = self
            .archive_timestamp_override
            .get()
            .unwrap_or(pointer.build_timestamp);
        write_bundle_with_timestamp(&source, id, channel, embedded_ts);
        let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        archive.append_dir_all(&name, &source)?;
        Ok(Fetched {
            build: build(id, channel),
            build_timestamp: pointer.build_timestamp,
            notes: None,
            archive: archive.into_inner()?.finish()?,
        })
    }
}

/// This machine: River Pilot's window runs or not, its app may fail its
/// signature check, and launches are counted, never made.
#[derive(Default)]
struct Machine {
    window: Cell<bool>,
    damaged: RefCell<Option<PathBuf>>,
    launches: Cell<u32>,
    /// How often launchd's agents were asked for or removed.
    agents: Cell<u32>,
    /// Whether every build is from before renamed copies updated themselves.
    before_copies: Cell<bool>,
}

impl Machine {
    fn touch_agents(&self) -> Result<()> {
        self.agents.set(self.agents.get() + 1);
        Ok(())
    }
}

impl crate::stale::Manager for Machine {
    fn plist(&self, file: &Path) -> Result<serde_json::Value> {
        bail!("{}: no launch agents here", file.display())
    }
    fn unload(&self, _: &str, _: &Path, _: &crate::stale::Command) -> Result<()> {
        unreachable!("no launch agent is unloaded")
    }
}

impl Platform for Machine {
    fn verify_signature(&self, bundle: &Path) -> Result<()> {
        if self.damaged.borrow().as_deref() == Some(bundle) || bundle.join("tampered").exists() {
            bail!("{} is damaged", bundle.display());
        }
        Ok(())
    }
    fn running(&self, _: &Path) -> Result<Vec<u32>> {
        Ok(if self.window.get() {
            vec![4242]
        } else {
            Vec::new()
        })
    }
    fn launch(&self, _: &Path) -> Result<()> {
        self.launches.set(self.launches.get() + 1);
        Ok(())
    }
    fn launch_check(&self, _: &Path) -> Result<()> {
        unreachable!("a bundle without an installer needs no launch check")
    }
    fn alive(&self, _: u32, _: &Path) -> bool {
        false
    }
    fn kill(&self, _: u32) {
        unreachable!("nothing is killed")
    }
    fn ensure_daemon_agent(&self, _: &Paths, _: &Path) -> Result<()> {
        self.touch_agents()
    }
    fn start_daemon_agent(&self, _: &Paths, _: &Path) -> Result<()> {
        self.touch_agents()
    }
    fn migrating(&self, _: &Paths) -> Option<String> {
        None
    }
    fn ensure_installer_agent(&self, _: &Paths) -> Result<()> {
        self.touch_agents()
    }
    fn remove_installer_agent(&self, _: &Paths) -> Result<()> {
        self.touch_agents()
    }
    fn verify_instance_updates(&self, _: &Path, build: &BuildId) -> Result<()> {
        ensure!(!self.before_copies.get(), "{build} cannot update a copy");
        Ok(())
    }
}

fn app_name() -> std::ffi::OsString {
    std::ffi::OsString::from(crate::state::staging_bundle_name())
}

fn edit(paths: &Paths, change: impl FnOnce(&mut State)) {
    let locked = Locked::require(paths, std::time::Duration::from_secs(5)).unwrap();
    let mut state = locked.load().unwrap();
    change(&mut state);
    locked.save(&state).unwrap();
}

/// Stages `id` as a check found it newer than the installed `over`, or
/// with nothing to say so (`None`), as an installer from before this
/// guard, or a go-back, staged it.
fn stage_into(paths: &Paths, app: &Path, id: &str, channel: Channel, over: Option<&str>) {
    write_bundle(&paths.staging(app), id, channel);
    edit(paths, |state| {
        state.staged = Some(Staged {
            build: build(id, channel),
            notes: None,
            directory: None,
            over: over.map(|over| BuildId::parse(over).unwrap()),
        });
    });
}

struct Setup {
    root: tempfile::TempDir,
    paths: Paths,
    app: PathBuf,
    channels: Channels,
    machine: Machine,
}

impl Setup {
    /// A user on the old app's release channel, carried over, who
    /// installed a newer main build from a DMG.
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let app = root.path().join("Applications").join(app_name());
        write_bundle(&app, INSTALLED, Channel::Main);
        Locked::require(&paths, std::time::Duration::ZERO)
            .unwrap()
            .save(&State {
                app: Some(app.clone()),
                channel: Some(Channel::Release),
                installed: Some(build(INSTALLED, Channel::Main)),
                ..State::default()
            })
            .unwrap();
        let channels = Channels::new(root.path());
        Self {
            root,
            paths,
            app,
            channels,
            machine: Machine::default(),
        }
    }

    fn state(&self) -> State {
        crate::state::read(&self.paths).unwrap()
    }

    fn app_build(&self) -> String {
        bundle::installed(&self.app).unwrap().to_string()
    }

    fn staging_build(&self) -> Option<String> {
        bundle::installed(&self.paths.staging(&self.app)).map(|id| id.to_string())
    }

    fn stage(&self, channel: Option<Channel>, mode: Mode) -> (Result<Outcome>, Vec<Event>) {
        let mut events = Vec::new();
        let outcome = install::stage_from(
            &self.paths,
            &self.machine,
            &self.channels,
            channel,
            mode,
            &mut |event| events.push(event),
        );
        (outcome, events)
    }

    fn go_back(&self, id: &str) -> Result<Outcome> {
        self.stage(None, Mode::Back(BuildId::parse(id).unwrap())).0
    }

    fn heal(&self) -> Result<()> {
        install::heal_from(&self.paths, &self.machine, &self.channels)
    }

    fn stage_by_hand(&self, id: &str, channel: Channel, over: Option<&str>) {
        stage_into(&self.paths, &self.app, id, channel, over);
    }

    fn edit(&self, change: impl FnOnce(&mut State)) {
        edit(&self.paths, change);
    }

    /// The window's Restart into `id`: `river-pilot-installer apply`.
    fn apply(&self, id: &str) -> Result<crate::decide::Decision> {
        let mut quit = false;
        let decision = install::apply(
            &self.paths,
            &self.machine,
            4242,
            &BuildId::parse(id).unwrap(),
            &mut || quit = true,
        );
        assert_eq!(
            quit,
            decision.is_ok(),
            "the window quits only for a build that is installed"
        );
        decision
    }

    fn install(&self, bundle: Option<&Path>) -> Result<Build> {
        install::install_from(
            &self.paths,
            &self.machine,
            &self.channels,
            Channel::Release,
            bundle,
        )
    }
}

/// The user's confirmation of going back to the release channel's `id`
/// from `from`.
fn confirmation(id: &str, channel: Channel, from: &str) -> GoBack {
    GoBack {
        build: build(id, channel),
        from: BuildId::parse(from).unwrap(),
    }
}

fn behind(channel: &str) -> Behind {
    Behind {
        channel: build(channel, Channel::Release),
        installed: build(INSTALLED, Channel::Main),
        checked: 0,
    }
}

fn recorded(state: &State) -> Option<Behind> {
    state.behind.clone().map(|behind| Behind {
        checked: 0,
        ..behind
    })
}

fn refused(result: Result<impl std::fmt::Debug>) -> String {
    format!("{:#}", result.expect_err("refused"))
}

#[test]
fn release_staff_on_a_main_build_stay_on_it() {
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    // An installer from before this guard had staged the older release.
    setup.stage_by_hand(OLDER, Channel::Release, None);

    setup.heal().unwrap();
    assert_eq!(setup.app_build(), INSTALLED, "heal kept the newer build");
    let state = setup.state();
    assert_eq!(recorded(&state), Some(behind(OLDER)));
    assert_eq!(state.staged, None, "the older staged build is forgotten");
    assert!(
        setup.channels.compared.borrow().is_empty(),
        "cross-day ordering requires zero GitHub /compare calls"
    );
    assert!(
        setup.channels.fetched.borrow().is_empty(),
        "nothing downloaded"
    );

    // Every later check keeps it, without asking GitHub either.
    setup.heal().unwrap();
    let (outcome, events) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert_eq!(
        events.last(),
        Some(&Event::Behind {
            build: build(OLDER, Channel::Release),
            installed: build(INSTALLED, Channel::Main),
        })
    );
    assert_eq!(setup.app_build(), INSTALLED);
    assert!(setup.channels.compared.borrow().is_empty());
    assert!(setup.channels.fetched.borrow().is_empty());
}

#[test]
fn a_newer_release_moves_them() {
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), INSTALLED);

    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), NEWER, "heal installed the newer release");
    let state = setup.state();
    assert_eq!(state.installed, Some(build(NEWER, Channel::Release)));
    assert_eq!(state.behind, None);
    assert_eq!(setup.channels.fetched.borrow().as_slice(), [NEWER]);
}

#[test]
fn heal_never_goes_back_on_its_own() {
    let setup = Setup::new();
    // Two builds that never share history are ordered by build date.
    setup
        .channels
        .publish(Channel::Release, "261124-12345678", Ok("diverged"));
    for _ in 0..3 {
        setup.heal().unwrap();
    }
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(recorded(&setup.state()), Some(behind("261124-12345678")));
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(recorded(&setup.state()), Some(behind(OLDER)));
    assert!(setup.channels.fetched.borrow().is_empty());
}

#[test]
fn a_damaged_app_is_never_repaired_with_an_older_build() {
    let setup = Setup::new();
    *setup.machine.damaged.borrow_mut() = Some(setup.app.clone());
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(setup.staging_build(), None);
    assert_eq!(recorded(&setup.state()), Some(behind(OLDER)));
    // The same build on the channel repairs it in place.
    setup
        .channels
        .publish(Channel::Release, INSTALLED, Err("not asked"));
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(setup.channels.fetched.borrow().as_slice(), [INSTALLED]);
    assert_eq!(setup.state().staged, None, "the repair was installed");
}

#[test]
fn only_a_confirmed_go_back_stages_the_older_build_and_only_restart_installs_it() {
    let setup = Setup::new();
    // Switching main → release in the update dialog checks the release
    // channel: its build is older, so the window offers to go back.
    setup.edit(|state| state.channel = Some(Channel::Main));
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    let (outcome, events) = setup.stage(Some(Channel::Release), Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert!(matches!(events.last(), Some(Event::Behind { .. })));
    assert_eq!(setup.staging_build(), None);
    assert_eq!(setup.state().go_back, None);

    // A confirmation names the build; the channel moving since refuses it.
    let error = refused(setup.go_back("261119-0badc0de"));
    assert!(
        error.contains("now publishes River Pilot 261120-5afec96b"),
        "{error}"
    );
    assert_eq!(setup.staging_build(), None);
    assert_eq!(setup.state().go_back, None);

    // Confirmed: recorded and staged, and nothing installed.
    setup.machine.window.set(true);
    let Outcome::Ready(staged) = setup.go_back(OLDER).unwrap() else {
        panic!("the go-back is staged");
    };
    assert_eq!(staged.build, build(OLDER, Channel::Release));
    assert_eq!(staged.over, None);
    assert_eq!(
        setup.state().go_back,
        Some(confirmation(OLDER, Channel::Release, INSTALLED))
    );
    assert_eq!(setup.staging_build().as_deref(), Some(OLDER));
    assert_eq!(setup.app_build(), INSTALLED);

    // Later checks keep it staged; heal never installs it, open or closed.
    let (outcome, _) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Ready(_)));
    setup.heal().unwrap();
    setup.machine.window.set(false);
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(setup.state().staged, Some(staged));

    // Restart installs it, and the confirmation is spent.
    setup.apply(OLDER).unwrap();
    assert_eq!(setup.app_build(), OLDER);
    let state = setup.state();
    assert_eq!(state.installed, Some(build(OLDER, Channel::Release)));
    assert_eq!(state.go_back, None);
    assert_eq!(setup.machine.launches.get(), 1);
    assert_eq!(setup.channels.fetched.borrow().as_slice(), [OLDER]);
}

#[test]
fn a_go_back_lapses_when_cancelled_switched_away_or_no_longer_published() {
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    let confirm = || {
        setup.go_back(OLDER).unwrap();
        assert_eq!(
            setup.state().go_back,
            Some(confirmation(OLDER, Channel::Release, INSTALLED))
        );
    };
    let lapsed = |why: &str| {
        let state = setup.state();
        assert_eq!(state.go_back, None, "{why}");
        assert_eq!(state.staged, None, "{why}");
        assert!(refused(setup.apply(OLDER)).contains("No River Pilot update is staged"));
        assert_eq!(setup.app_build(), INSTALLED);
    };
    confirm();
    install::cancel_go_back(&setup.paths).unwrap();
    lapsed("cancelled");
    confirm();
    crate::state::set_channel(&setup.paths, Channel::Main).unwrap();
    lapsed("switched to main");
    crate::state::set_channel(&setup.paths, Channel::Release).unwrap();
    confirm();
    setup
        .channels
        .publish(Channel::Release, "261121-1234abcd", Ok("behind"));
    setup.heal().unwrap();
    lapsed("the channel publishes another build");
    assert_eq!(recorded(&setup.state()), Some(behind("261121-1234abcd")));
    // A newer build staged in its place ends it.
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    confirm();
    setup.edit(|state| state.behind = None);
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    setup.machine.window.set(true);
    let (outcome, _) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Ready(_)));
    let state = setup.state();
    assert_eq!(state.go_back, None, "a newer build was staged");
    assert_eq!(
        state.staged.map(|staged| staged.build),
        Some(build(NEWER, Channel::Release))
    );
}

#[test]
fn a_go_back_is_void_once_another_build_is_installed() {
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    setup.go_back(OLDER).unwrap();
    // Another build put in place by hand: the confirmation was over the old one.
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle(&setup.app, "261127-0f0f0f0f", Channel::Main);
    assert!(refused(setup.apply(OLDER)).contains("not confirmed"));
    setup.heal().unwrap();
    let state = setup.state();
    assert_eq!(state.go_back, None);
    assert_eq!(state.staged, None);
    assert_eq!(setup.app_build(), "261127-0f0f0f0f");
}

#[test]
fn a_go_back_is_revoked_once_the_channel_moves_even_if_the_check_then_fails() {
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    setup.go_back(OLDER).unwrap();
    // Same-day untimestamped build triggers the /compare fallback so a
    // comparison error exercises revocation before ordering completes.
    setup.channels.publish(
        Channel::Release,
        "261125-963df909",
        Err("HTTP 502: Bad Gateway"),
    );
    assert!(refused(setup.stage(None, Mode::Update).0).contains("HTTP 502"));
    let state = setup.state();
    assert_eq!(state.go_back, None);
    assert_eq!(state.staged, None);
    assert!(refused(setup.apply(OLDER)).contains("No River Pilot update is staged"));
    assert_eq!(setup.app_build(), INSTALLED);
}

#[test]
fn a_check_of_the_previous_channel_never_erases_a_new_confirmation() {
    let setup = Setup::new();
    setup.edit(|state| state.channel = Some(Channel::Main));
    setup
        .channels
        .publish(Channel::Main, INSTALLED, Err("not asked"));
    // Heal has read the main channel; the user switches to release and
    // confirms going back to its older build meanwhile.
    let (paths, app) = (setup.paths.clone(), setup.app.clone());
    *setup.channels.on_pointer.borrow_mut() = Some(Box::new(move || {
        crate::state::set_channel(&paths, Channel::Release).unwrap();
        stage_into(&paths, &app, OLDER, Channel::Release, None);
        edit(&paths, |state| {
            state.go_back = Some(confirmation(OLDER, Channel::Release, INSTALLED));
        });
    }));
    setup.heal().unwrap();
    let state = setup.state();
    assert_eq!(
        state.go_back,
        Some(confirmation(OLDER, Channel::Release, INSTALLED))
    );
    assert_eq!(
        state.staged.map(|staged| staged.build),
        Some(build(OLDER, Channel::Release))
    );
}

/// Commits in the order A < B < C < D: a check judged B against the
/// installed A; meanwhile an unlaunched update C → D came in. Undoing it
/// would restore C, which nothing judged B against.
#[test]
fn a_revert_never_vouches_for_a_build_nothing_judged_against_it() {
    const C: &str = "261127-0c0c0c0c";
    const D: &str = "261128-0d0d0d0d";
    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    let (paths, app) = (setup.paths.clone(), setup.app.clone());
    *setup.channels.on_fetch.borrow_mut() = Some(Box::new(move || {
        fs_err::remove_dir_all(&app).unwrap();
        write_bundle(&app, D, Channel::Main);
        write_bundle(&paths.staging(&app), C, Channel::Main);
        edit(&paths, |state| {
            state.installed = Some(build(C, Channel::Main));
            state.transaction = Some(Transaction {
                from: build(C, Channel::Main),
                to: build(D, Channel::Main),
                supervised: false,
                swapped_at: crate::state::now(),
            });
        });
    }));
    let (outcome, _) = setup.stage(None, Mode::Update);
    assert!(refused(outcome).contains("finishing another update"));
    let state = setup.state();
    assert_eq!(state.staged, None);
    assert!(
        state.transaction.is_some(),
        "the update in flight is left alone"
    );
    assert_eq!(setup.app_build(), D);
}

/// An unlaunched update gives way to a newer build only when that build is
/// newer than the one the update replaced too.
#[test]
fn an_update_in_flight_gives_way_only_to_a_build_newer_than_what_it_replaced() {
    const N1: &str = "261125-11111111";
    const N2: &str = "261125-22222222";
    let in_flight = |pairs: &[(&'static str, &'static str, &'static str)]| {
        let setup = Setup::new();
        fs_err::remove_dir_all(&setup.app).unwrap();
        write_bundle(&setup.app, N1, Channel::Main);
        write_bundle(&setup.paths.staging(&setup.app), INSTALLED, Channel::Main);
        setup.edit(|state| {
            state.channel = Some(Channel::Main);
            state.transaction = Some(Transaction {
                from: build(INSTALLED, Channel::Main),
                to: build(N1, Channel::Main),
                supervised: false,
                swapped_at: crate::state::now(),
            });
        });
        setup.channels.publish(Channel::Main, N2, Ok("ahead"));
        for &(base, head, status) in pairs {
            setup
                .channels
                .pairs
                .borrow_mut()
                .insert((base, head), status);
        }
        setup
    };
    let setup = in_flight(&[]);
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), N2);
    assert_eq!(
        setup.channels.compared.borrow().as_slice(),
        [
            ("11111111".to_owned(), "22222222".to_owned()),
            ("eb355e68".to_owned(), "22222222".to_owned()),
        ]
    );

    // N2 is newer than N1 but older than the build N1 replaced.
    let setup = in_flight(&[("eb355e68", "22222222", "behind")]);
    assert!(refused(setup.heal()).contains("finishing another update"));
    assert_eq!(setup.app_build(), N1);
    assert!(setup.state().transaction.is_some());
}

/// An installed app whose build ID cannot be read is judged by the build
/// the state recorded installing there, never taken for no app at all.
#[test]
fn an_app_whose_build_cannot_be_read_is_judged_by_its_record() {
    let setup = Setup::new();
    let version = build(INSTALLED, Channel::Main).version();
    fs_err::write(
        setup.app.join("Contents/Info.plist"),
        format!(
            "<dict><key>CFBundleIdentifier</key><string>{}</string>\
             <key>RiverPilotVersion</key><string>{version}</string></dict>",
            bundle::BUNDLE_ID
        ),
    )
    .unwrap();
    fs_err::write(
        setup.app.join(bundle::LINUX_INFO),
        serde_json::json!({"CFBundleIdentifier": bundle::BUNDLE_ID, "RiverPilotVersion": version})
            .to_string(),
    )
    .unwrap();
    assert_eq!(bundle::installed(&setup.app), None);
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    setup.heal().unwrap();
    assert_eq!(setup.staging_build(), None, "nothing older is staged");
    assert_eq!(recorded(&setup.state()), Some(behind(OLDER)));
    assert!(
        setup.channels.compared.borrow().is_empty(),
        "cross-day ordering from state.installed requires zero /compare calls"
    );
    // Not even the record: nothing is judged, so nothing is staged.
    setup.edit(|state| {
        state.installed = None;
        state.behind = None;
    });
    assert!(refused(setup.heal()).contains("records no build"));
    assert_eq!(setup.staging_build(), None);
}

/// Every path that installs a staged build refuses one that was not found
/// newer than the installed build, unless the user confirmed going back to
/// exactly it.
#[test]
fn restart_installs_an_older_build_only_with_its_confirmation() {
    let setup = Setup::new();
    setup.stage_by_hand(OLDER, Channel::Release, None);
    let error = refused(setup.apply(OLDER));
    assert!(
        error.contains("going back to it was not confirmed"),
        "{error}"
    );
    // Found newer than another build than the installed one.
    setup.stage_by_hand(OLDER, Channel::Release, Some("261001-aaaaaaaa"));
    assert!(refused(setup.apply(OLDER)).contains("not confirmed"));
    // A confirmation for another build, or another channel, is not one.
    setup.edit(|state| {
        state.go_back = Some(confirmation("261121-1234abcd", Channel::Release, INSTALLED));
    });
    assert!(refused(setup.apply(OLDER)).contains("not confirmed"));
    setup.edit(|state| state.go_back = Some(confirmation(OLDER, Channel::Main, INSTALLED)));
    assert!(refused(setup.apply(OLDER)).contains("not confirmed"));
    // Confirmed over another installed build.
    setup.edit(|state| {
        state.go_back = Some(confirmation(OLDER, Channel::Release, "261001-aaaaaaaa"));
    });
    assert!(refused(setup.apply(OLDER)).contains("not confirmed"));
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(setup.machine.launches.get(), 0);

    setup.edit(|state| state.go_back = Some(confirmation(OLDER, Channel::Release, INSTALLED)));
    setup.apply(OLDER).unwrap();
    assert_eq!(setup.app_build(), OLDER);
}

#[test]
fn heal_installs_only_a_build_found_newer_than_the_installed_one() {
    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    // Staged by an earlier installer, with nothing to say it was checked:
    // heal checks it again before installing it.
    setup.stage_by_hand(NEWER, Channel::Release, None);
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), NEWER);
    assert_eq!(setup.channels.fetched.borrow().as_slice(), [NEWER]);
    // Heal's activation itself refuses a build nothing found newer.
    setup.stage_by_hand(OLDER, Channel::Release, None);
    let error = refused({
        let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
        let mut state = locked.load().unwrap();
        install::activate(&locked, &mut state, &setup.machine, false)
    });
    assert!(error.contains("not confirmed"), "{error}");
    assert_eq!(setup.app_build(), NEWER);
}

#[test]
fn install_by_hand_never_goes_back() {
    let setup = Setup::new();
    let bundle = setup.root.path().join("download").join(app_name());
    write_bundle(&bundle, OLDER, Channel::Release);
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    let error = refused(setup.install(Some(&bundle)));
    assert!(
        error.contains("to go back, use Check for updates"),
        "{error}"
    );
    let error = refused(setup.install(None));
    assert!(
        error.contains("to go back, use Check for updates"),
        "{error}"
    );
    assert_eq!(setup.app_build(), INSTALLED);
    assert!(setup.channels.fetched.borrow().is_empty());

    let newer = setup.root.path().join("newer").join(app_name());
    write_bundle(&newer, NEWER, Channel::Release);
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    assert_eq!(
        setup.install(Some(&newer)).unwrap(),
        build(NEWER, Channel::Release)
    );
    assert_eq!(setup.app_build(), NEWER);
}

#[test]
fn a_failed_comparison_stages_nothing_and_the_window_hears_of_it() {
    const SAME_DAY_OLDER: &str = "261125-5afec96b";
    let setup = Setup::new();
    setup.channels.publish(
        Channel::Release,
        SAME_DAY_OLDER,
        Err("HTTP 502: Bad Gateway"),
    );
    let (outcome, events) = setup.stage(None, Mode::Update);
    assert!(refused(outcome).contains("HTTP 502"));
    assert_eq!(events, [Event::Checking]);
    assert!(setup.heal().is_err());
    let state = setup.state();
    assert!(
        state
            .failed_check
            .as_deref()
            .is_some_and(|error| error.contains("HTTP 502")),
        "{:?}",
        state.failed_check
    );
    assert_eq!(state.staged, None);
    assert_eq!(state.behind, None);
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(setup.staging_build(), None);
    assert!(setup.channels.fetched.borrow().is_empty());
    // The next check that succeeds ends it.
    setup
        .channels
        .publish(Channel::Release, SAME_DAY_OLDER, Ok("behind"));
    setup.heal().unwrap();
    assert_eq!(setup.state().failed_check, None);
}

#[test]
fn different_build_dates_order_locally_even_when_compare_would_fail() {
    let setup = Setup::new();
    // An older build date is treated as older without calling /compare and
    // never auto-downgraded.
    setup.channels.publish(
        Channel::Release,
        OLDER,
        Err("GitHub API rate limit exceeded; try again later"),
    );
    let (outcome, events) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert!(matches!(events.last(), Some(Event::Behind { .. })));
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(recorded(&setup.state()), Some(behind(OLDER)));
    assert!(setup.channels.fetched.borrow().is_empty());
    assert!(setup.channels.compared.borrow().is_empty());

    // A newer build date stages and installs without calling /compare.
    setup.channels.publish(
        Channel::Release,
        NEWER,
        Err("GitHub API rate limit exceeded; try again later"),
    );
    let (outcome, _) = setup.stage(None, Mode::Update);
    let Outcome::Ready(staged) = outcome.unwrap() else {
        panic!("expected newer build date to stage");
    };
    assert_eq!(staged.build, build(NEWER, Channel::Release));
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), NEWER);
    assert_eq!(setup.state().behind, None);
    assert!(setup.channels.compared.borrow().is_empty());

    const EVEN_NEWER: &str = "261127-abcdef12";
    setup
        .channels
        .publish(Channel::Release, EVEN_NEWER, Err("HTTP 502: Bad Gateway"));
    let (outcome, _) = setup.stage(None, Mode::Update);
    let Outcome::Ready(staged) = outcome.unwrap() else {
        panic!("expected newer build date to stage without calling /compare");
    };
    assert_eq!(staged.build, build(EVEN_NEWER, Channel::Release));
    assert!(setup.channels.compared.borrow().is_empty());
}

#[test]
fn the_same_code_is_never_installed_again() {
    let setup = Setup::new();
    // The installed build itself, published on the release channel.
    setup
        .channels
        .publish(Channel::Release, INSTALLED, Err("not asked"));
    let (outcome, events) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert!(matches!(events.last(), Some(Event::Current { .. })));
    assert!(setup.channels.compared.borrow().is_empty());
    // Another build of the same commit.
    setup
        .channels
        .publish(Channel::Release, "261127-eb355e68", Ok("identical"));
    setup.heal().unwrap();
    let (outcome, events) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert!(matches!(events.last(), Some(Event::Current { .. })));
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(setup.state().behind, None);
    assert_eq!(setup.staging_build(), None);
    assert!(setup.channels.fetched.borrow().is_empty());
}

#[test]
fn a_build_installed_while_a_check_downloads_is_not_gone_back_from() {
    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    // While NEWER downloads, a still newer build is put in place by hand.
    let app = setup.app.clone();
    *setup.channels.on_fetch.borrow_mut() = Some(Box::new(move || {
        fs_err::remove_dir_all(&app).unwrap();
        write_bundle(&app, "261127-0f0f0f0f", Channel::Main);
    }));
    let (outcome, _) = setup.stage(None, Mode::Update);
    assert!(refused(outcome).contains("installed River Pilot changed during the check"));
    assert_eq!(setup.state().staged, None);
    assert_eq!(setup.app_build(), "261127-0f0f0f0f");
}

#[test]
fn a_go_back_confirmed_while_heal_checks_is_kept() {
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    // Heal has read the state; the window confirms going back meanwhile.
    let (paths, app) = (setup.paths.clone(), setup.app.clone());
    *setup.channels.on_pointer.borrow_mut() = Some(Box::new(move || {
        stage_into(&paths, &app, OLDER, Channel::Release, None);
        edit(&paths, |state| {
            state.go_back = Some(confirmation(OLDER, Channel::Release, INSTALLED));
        });
    }));
    setup.heal().unwrap();
    let state = setup.state();
    assert_eq!(
        state.go_back,
        Some(confirmation(OLDER, Channel::Release, INSTALLED))
    );
    assert_eq!(
        state.staged.map(|staged| staged.build),
        Some(build(OLDER, Channel::Release))
    );
    assert_eq!(setup.app_build(), INSTALLED);
}

/// Selecting another channel through a check, even one that then fails,
/// leaves no go-back that installs.
#[test]
fn a_check_on_another_channel_leaves_no_go_back_that_installs() {
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    setup.go_back(OLDER).unwrap();
    // The main channel cannot be read.
    assert!(setup.stage(Some(Channel::Main), Mode::Update).0.is_err());
    assert_eq!(setup.state().channel, Some(Channel::Main));
    let error = refused(setup.apply(OLDER));
    assert!(
        error.contains("not confirmed") || error.contains("No River Pilot update is staged"),
        "{error}"
    );
    assert_eq!(setup.app_build(), INSTALLED);
}

/// A newer build installed by hand, staged while the window runs, ends the
/// go-back: a later check never stages the older build again on it.
#[test]
fn a_newer_bundle_installed_by_hand_ends_the_go_back() {
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    setup.go_back(OLDER).unwrap();
    setup.machine.window.set(true);
    let newer = setup.root.path().join("newer").join(app_name());
    write_bundle(&newer, NEWER, Channel::Release);
    setup
        .channels
        .statuses
        .borrow_mut()
        .insert(&NEWER[7..], Ok("ahead"));
    assert!(refused(setup.install(Some(&newer))).contains("Quit River Pilot"));
    assert_eq!(setup.state().go_back, None);
    let (outcome, _) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert_ne!(setup.staging_build().as_deref(), Some(OLDER));
    assert!(setup.apply(OLDER).is_err());
    assert_eq!(setup.app_build(), INSTALLED);
}

/// A check that read the channel before the user confirmed going back to
/// what the channel publishes now never erases that confirmation.
#[test]
fn a_check_that_read_the_channel_earlier_never_erases_a_later_confirmation() {
    const NEWEST_OLDER: &str = "261122-2a2a2a2a";
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    let (paths, root) = (setup.paths.clone(), setup.root.path().to_owned());
    *setup.channels.on_pointer.borrow_mut() = Some(Box::new(move || {
        // A fresh check meanwhile sees the channel move on, and the user
        // confirms going back to that build.
        let fresh = Channels::new(&root.join("fresh"));
        fresh.publish(Channel::Release, NEWEST_OLDER, Ok("behind"));
        install::stage_from(
            &paths,
            &Machine::default(),
            &fresh,
            None,
            Mode::Back(BuildId::parse(NEWEST_OLDER).unwrap()),
            &mut |_| {},
        )
        .unwrap();
    }));
    // Heal's own, earlier read of the channel arrives after.
    setup.heal().unwrap();
    let state = setup.state();
    assert_eq!(
        state.go_back,
        Some(confirmation(NEWEST_OLDER, Channel::Release, INSTALLED))
    );
    assert_eq!(
        state.staged.map(|staged| staged.build),
        Some(build(NEWEST_OLDER, Channel::Release))
    );
}

/// However the state changes, by a path known today or one added later, a
/// confirmation that no longer matches it installs nothing: the gate
/// compares the staged build, the selected channel and the installed build
/// with the confirmation when it installs.
#[test]
fn the_gate_refuses_a_confirmation_the_state_no_longer_matches() {
    type Change = (&'static str, fn(&Setup));
    let changes: [Change; 3] = [
        ("another channel selected", |setup| {
            setup.edit(|state| state.channel = Some(Channel::Main));
        }),
        ("another build installed", |setup| {
            fs_err::remove_dir_all(&setup.app).unwrap();
            write_bundle(&setup.app, "261127-0f0f0f0f", Channel::Main);
        }),
        ("another build staged", |setup| {
            setup.stage_by_hand("261121-1234abcd", Channel::Release, None);
        }),
    ];
    for (change, apply_change) in changes {
        let setup = Setup::new();
        setup
            .channels
            .publish(Channel::Release, OLDER, Ok("behind"));
        setup.go_back(OLDER).unwrap();
        // Written straight into the state, past every path that clears it.
        let kept = setup.state().go_back;
        apply_change(&setup);
        setup.edit(|state| state.go_back = kept.clone());
        let staged = setup
            .state()
            .staged
            .map(|staged| staged.build.id.to_string());
        let error = refused(setup.apply(staged.as_deref().unwrap_or(OLDER)));
        assert!(error.contains("not confirmed"), "{change}: {error}");
    }
}

/// A supervised activation of NEWER (the window's Restart), swapped in with
/// no launch recorded and its launch timeout already over: the next settle
/// rolls it back.
fn overdue_activation(setup: &Setup) -> Locked {
    setup.stage_by_hand(NEWER, Channel::Release, Some(INSTALLED));
    let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    install::activate(&locked, &mut state, &setup.machine, true)
        .unwrap()
        .unwrap();
    state.transaction.as_mut().unwrap().swapped_at =
        crate::state::now() - crate::decide::LAUNCH_TIMEOUT - 1;
    locked.save(&state).unwrap();
    assert_eq!(setup.app_build(), NEWER);
    locked
}

/// The launch's record was written too late: the installer rolled NEWER
/// back first. The launch's health mark then lands and is dropped, and the
/// rolled-back state is left as it is.
#[test]
fn a_health_mark_after_a_rollback_is_dropped() {
    let setup = Setup::new();
    let locked = overdue_activation(&setup);
    let mut state = locked.load().unwrap();
    assert_eq!(
        install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap(),
        Some(crate::decide::Decision::Rollback(
            crate::decide::Failure::NeverLaunched
        ))
    );
    drop(locked);
    assert_eq!(setup.app_build(), INSTALLED);
    let rolled_back = fs_err::read(setup.paths.state()).unwrap();

    let newer = BuildId::parse(NEWER).unwrap();
    record_launch(&setup.paths, &newer, 4242).unwrap();
    assert!(!mark_healthy_if_current(&setup.paths, &setup.app, &newer, 4242).unwrap());
    assert_eq!(fs_err::read(setup.paths.state()).unwrap(), rolled_back);
    assert!(!read_health(&setup.paths).unwrap().unwrap().healthy);
    assert_eq!(setup.app_build(), INSTALLED);
}

/// A launch that marks itself before the installer settles keeps its build.
#[test]
fn a_health_mark_before_settling_keeps_the_build() {
    let setup = Setup::new();
    let locked = overdue_activation(&setup);
    let newer = BuildId::parse(NEWER).unwrap();
    record_launch(&setup.paths, &newer, 4242).unwrap();
    assert!(mark_healthy_if_current(&setup.paths, &setup.app, &newer, 4242).unwrap());
    let mut state = locked.load().unwrap();
    assert_eq!(
        install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap(),
        Some(crate::decide::Decision::Commit)
    );
    assert_eq!(setup.app_build(), NEWER);
    assert_eq!(state.installed.map(|build| build.id), Some(newer));
}

/// Only the build at the bundle marks its launch.
#[test]
fn only_the_build_in_place_marks_its_launch() {
    let setup = Setup::new();
    let installed = BuildId::parse(INSTALLED).unwrap();
    let newer = BuildId::parse(NEWER).unwrap();
    assert!(!mark_healthy_if_current(&setup.paths, &setup.app, &newer, 7).unwrap());
    assert!(!setup.paths.health().exists());
    assert!(mark_healthy_if_current(&setup.paths, &setup.app, &installed, 7).unwrap());
    drop(overdue_activation(&setup));
    assert!(
        !mark_healthy_if_current(&setup.paths, &setup.app, &installed, 7).unwrap(),
        "the installed build is no longer at the bundle"
    );
    assert!(mark_healthy_if_current(&setup.paths, &setup.app, &newer, 7).unwrap());
}

/// An activation that never settled does not keep the build put in place
/// over it from marking its launch: one installed by hand, or the previous
/// build put back. The activation never swaps either (`Missing`,
/// `Abandon`), and reads only its own build's health.
#[test]
fn a_build_in_place_over_an_unsettled_activation_marks_its_launch() {
    for (name, id, decision) in [
        ("installed by hand", OLDER, crate::decide::Decision::Missing),
        (
            "the previous build put back",
            INSTALLED,
            crate::decide::Decision::Abandon,
        ),
    ] {
        let setup = Setup::new();
        drop(overdue_activation(&setup));
        // The overdue activation of NEWER is unsettled; this build is put
        // in its place by hand.
        fs_err::remove_dir_all(&setup.app).unwrap();
        write_bundle(&setup.app, id, Channel::Release);
        let in_place = BuildId::parse(id).unwrap();
        record_launch(&setup.paths, &in_place, 4242).unwrap();
        assert!(
            mark_healthy_if_current(&setup.paths, &setup.app, &in_place, 4242).unwrap(),
            "{name}"
        );
        assert!(
            read_health(&setup.paths).unwrap().unwrap().healthy,
            "{name}"
        );
        let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
        let mut state = locked.load().unwrap();
        assert_eq!(
            install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap(),
            Some(decision),
            "{name}"
        );
        assert_eq!(setup.app_build(), id, "{name}: the build in place stays");
    }
}

/// Settling waits for a health mark in progress: a launch that holds the
/// health lock and marks itself while the settle waits is kept, not rolled
/// back for a missing launch read before its mark landed.
#[test]
fn settling_waits_for_a_health_mark_in_progress() {
    let setup = Setup::new();
    let locked = overdue_activation(&setup);
    let (held, holding) = std::sync::mpsc::channel();
    let marker = {
        let paths = setup.paths.clone();
        std::thread::spawn(move || {
            let lock = HealthLock::hold(&paths).unwrap();
            held.send(()).unwrap();
            // The settle below starts meanwhile, and waits for the lock.
            std::thread::sleep(std::time::Duration::from_millis(300));
            let newer = BuildId::parse(NEWER).unwrap();
            record_launch(&paths, &newer, 4242).unwrap();
            mark_healthy(&paths, &newer, 4242).unwrap();
            drop(lock);
        })
    };
    holding.recv().unwrap();
    let mut state = locked.load().unwrap();
    assert_eq!(
        install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap(),
        Some(crate::decide::Decision::Commit)
    );
    marker.join().unwrap();
    assert_eq!(setup.app_build(), NEWER);
}

#[test]
fn tampered_staged_bundle_is_rejected_at_activate_and_apply() {
    let setup = Setup::new();
    setup.stage_by_hand(NEWER, Channel::Release, Some(INSTALLED));
    let staging = setup.paths.staging(&setup.app);
    *setup.machine.damaged.borrow_mut() = Some(staging.clone());

    // Direct activate refuses a staged bundle whose signature fails.
    let error = refused({
        let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
        let mut state = locked.load().unwrap();
        install::activate(&locked, &mut state, &setup.machine, false)
    });
    assert!(error.contains("damaged"), "{error}");
    assert_eq!(setup.app_build(), INSTALLED);

    // apply refuses before even signalling ready when staged is tampered.
    let error = refused(setup.apply(NEWER));
    assert!(error.contains("damaged"), "{error}");
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(setup.machine.launches.get(), 0);

    // Even if tampering happens AFTER apply's pre-ready check (while the
    // app is quitting), activate re-verifies before swapping.
    *setup.machine.damaged.borrow_mut() = None;
    let mut ready_called = false;
    let error = refused(install::apply(
        &setup.paths,
        &setup.machine,
        1,
        &BuildId::parse(NEWER).unwrap(),
        &mut || {
            ready_called = true;
            *setup.machine.damaged.borrow_mut() = Some(staging.clone());
        },
    ));
    assert!(ready_called);
    assert!(error.contains("damaged"), "{error}");
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(setup.machine.launches.get(), 0);
}

#[test]
fn tampered_staging_bundle_is_rejected_at_rollback() {
    let setup = Setup::new();
    let locked = overdue_activation(&setup);
    let staging = setup.paths.staging(&setup.app);
    // Tamper with the previous build sitting in the staging slot before rollback.
    *setup.machine.damaged.borrow_mut() = Some(staging);
    let mut state = locked.load().unwrap();
    let decision = install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap();
    assert_eq!(
        decision,
        Some(crate::decide::Decision::Rollback(
            crate::decide::Failure::NeverLaunched
        ))
    );
    assert_eq!(
        setup.app_build(),
        NEWER,
        "tampered staging bundle must not be swapped back into app"
    );
    assert!(
        state.transaction.is_none(),
        "rollback must clear the transaction so the installer is never wedged"
    );
    assert!(state.staged.is_none());
    assert!(state.rejected.contains(&BuildId::parse(NEWER).unwrap()));
    assert!(
        state
            .error
            .as_deref()
            .is_some_and(|msg| msg.contains("failed signature verification")),
        "{:?}",
        state.error
    );
    drop(locked);

    // Subsequent heal recovers cleanly once a newer build is published.
    *setup.machine.damaged.borrow_mut() = None;
    let recovery = "261127-11111111";
    setup
        .channels
        .publish(Channel::Release, recovery, Ok("ahead"));
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), recovery);
}

#[test]
fn tampered_cached_staged_bundle_is_not_reused_and_is_redownloaded() {
    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    setup.stage_by_hand(NEWER, Channel::Release, Some(INSTALLED));
    let staging = setup.paths.staging(&setup.app);
    fs_err::write(staging.join("tampered"), "evil").unwrap();

    let (outcome, _) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Ready(_)));
    assert_eq!(
        setup.channels.fetched.borrow().as_slice(),
        [NEWER],
        "tampered cached staged bundle must be discarded and re-downloaded"
    );
    assert!(!staging.join("tampered").exists());
}

#[cfg(unix)]
#[test]
fn install_from_rejects_symlink_and_non_directory_bundle_path() {
    let setup = Setup::new();
    let real = setup.root.path().join("real").join(app_name());
    write_bundle(&real, NEWER, Channel::Release);
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));

    let link = setup.root.path().join("link").join(app_name());
    fs_err::create_dir_all(link.parent().unwrap()).unwrap();
    fs_err::os::unix::fs::symlink(&real, &link).unwrap();
    let error = refused(setup.install(Some(&link)));
    assert!(
        error.contains("is not a real app bundle directory"),
        "{error}"
    );
    assert_eq!(setup.app_build(), INSTALLED);
    assert!(setup.state().staged.is_none());

    let file = setup.root.path().join("plain-file");
    fs_err::write(&file, "not a bundle").unwrap();
    let error = refused(setup.install(Some(&file)));
    assert!(
        error.contains("is not a real app bundle directory"),
        "{error}"
    );
    assert_eq!(setup.app_build(), INSTALLED);
}

#[cfg(unix)]
#[test]
fn install_from_re_verifies_bundle_after_moving_to_staging_and_locks_dir_mode() {
    use std::os::unix::fs::PermissionsExt;

    let setup = Setup::new();
    let bundle = setup.root.path().join("download").join(app_name());
    write_bundle(&bundle, NEWER, Channel::Release);
    fs_err::write(bundle::installer(&bundle), "new-installer").unwrap();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));

    // Simulate tampering between the pre-move verification and moving into
    // staging: the source bundle path passes, but the staging path fails.
    let staging = setup.paths.staging(&setup.app);
    *setup.machine.damaged.borrow_mut() = Some(staging.clone());
    let error = refused(setup.install(Some(&bundle)));
    assert!(error.contains("damaged"), "{error}");
    assert_eq!(setup.app_build(), INSTALLED);
    assert!(
        !setup.paths.installer().exists(),
        "unverified installer must not be promoted"
    );
    assert!(
        !staging.exists(),
        "rejected staging bundle should be removed"
    );
    let staging_parent = staging.parent().unwrap();
    assert_eq!(
        fs_err::symlink_metadata(staging_parent)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
}

#[cfg(unix)]
#[test]
fn staging_uses_private_installer_dir_and_leaves_app_parent_clean() {
    use std::os::unix::fs::PermissionsExt;

    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    let (outcome, _) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Ready(_)));

    let staging = setup.paths.staging(&setup.app);
    assert!(staging.starts_with(setup.paths.staging_root()));
    assert_eq!(bundle::installed(&staging).unwrap().as_str(), NEWER);
    assert_eq!(
        fs_err::metadata(setup.paths.staging_root())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs_err::metadata(staging.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    let siblings: Vec<std::ffi::OsString> = fs_err::read_dir(setup.app.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        siblings,
        vec![app_name()],
        "no .update directory is created beside the app"
    );

    // Activating and committing swaps cleanly without touching the app's parent.
    let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    install::activate(&locked, &mut state, &setup.machine, true)
        .unwrap()
        .unwrap();
    let newer = BuildId::parse(NEWER).unwrap();
    record_launch(&setup.paths, &newer, 4242).unwrap();
    mark_healthy(&setup.paths, &newer, 4242).unwrap();
    assert_eq!(
        install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap(),
        Some(crate::decide::Decision::Commit)
    );
    assert_eq!(setup.app_build(), NEWER);
    let siblings_after: Vec<std::ffi::OsString> = fs_err::read_dir(setup.app.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(siblings_after, vec![app_name()]);
}

#[cfg(unix)]
#[test]
fn cross_volume_fallback_stages_swaps_and_rolls_back_in_hidden_sibling() {
    use std::os::unix::fs::PermissionsExt;

    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));

    crate::state::with_cross_device_fallback(|| {
        let (outcome, _) = setup.stage(None, Mode::Update);
        assert!(matches!(outcome.unwrap(), Outcome::Ready(_)));

        let hidden = crate::state::hidden_sibling_staging(&setup.app);
        let legacy = crate::state::legacy_staging(&setup.app);
        assert_eq!(bundle::installed(&hidden).unwrap().as_str(), NEWER);
        assert!(!setup.paths.staging_root().exists());
        assert!(!legacy.parent().unwrap().exists());
        assert!(
            hidden
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with('.'),
            "fallback slot is hidden"
        );
        assert_eq!(
            fs_err::metadata(hidden.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );

        let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
        let mut state = locked.load().unwrap();
        install::activate(&locked, &mut state, &setup.machine, true)
            .unwrap()
            .unwrap();
        assert_eq!(setup.app_build(), NEWER);
        assert_eq!(bundle::installed(&hidden).unwrap().as_str(), INSTALLED);

        // Overdue activation rolls back cleanly from the hidden sibling.
        state.transaction.as_mut().unwrap().swapped_at =
            crate::state::now() - crate::decide::LAUNCH_TIMEOUT - 1;
        locked.save(&state).unwrap();
        assert_eq!(
            install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap(),
            Some(crate::decide::Decision::Rollback(
                crate::decide::Failure::NeverLaunched
            ))
        );
        assert_eq!(setup.app_build(), INSTALLED);
    });
}

#[test]
fn rollback_and_supersede_find_previous_build_in_legacy_update_slot() {
    // Subcase A: an older installer swapped NEWER in and left INSTALLED in legacy `<app>.update`.
    let setup = Setup::new();
    let legacy = crate::state::legacy_staging(&setup.app);
    write_bundle(&legacy, INSTALLED, Channel::Main);
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle(&setup.app, NEWER, Channel::Release);
    setup.edit(|state| {
        state.transaction = Some(Transaction {
            from: build(INSTALLED, Channel::Main),
            to: build(NEWER, Channel::Release),
            supervised: true,
            swapped_at: crate::state::now() - crate::decide::LAUNCH_TIMEOUT - 1,
        });
    });
    let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    assert_eq!(
        install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap(),
        Some(crate::decide::Decision::Rollback(
            crate::decide::Failure::NeverLaunched
        ))
    );
    drop(locked);
    assert_eq!(setup.app_build(), INSTALLED);
    assert!(
        !legacy.parent().unwrap().exists(),
        "stale legacy .update directory is cleaned up after rollback settles"
    );

    // Subcase B: an older installer left an unlaunched unsupervised activation in legacy `<app>.update`.
    let setup = Setup::new();
    let legacy = crate::state::legacy_staging(&setup.app);
    const EVEN_NEWER: &str = "261127-0f0f0f0f";
    write_bundle(&legacy, INSTALLED, Channel::Main);
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle(&setup.app, NEWER, Channel::Release);
    setup.edit(|state| {
        state.transaction = Some(Transaction {
            from: build(INSTALLED, Channel::Main),
            to: build(NEWER, Channel::Release),
            supervised: false,
            swapped_at: crate::state::now() - 60,
        });
    });
    setup
        .channels
        .publish(Channel::Release, EVEN_NEWER, Ok("ahead"));
    setup
        .channels
        .pairs
        .borrow_mut()
        .insert((&INSTALLED[7..], &EVEN_NEWER[7..]), "ahead");
    let (outcome, _) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Ready(_)));
    assert_eq!(setup.app_build(), INSTALLED, "reverted from legacy slot");
    assert_eq!(
        setup.staging_build().as_deref(),
        Some(EVEN_NEWER),
        "new build staged in private slot"
    );
    assert!(
        !legacy.parent().unwrap().exists(),
        "legacy .update directory cleaned up after staging into new slot"
    );
}

#[test]
fn staged_build_from_older_installer_in_legacy_slot_applies_and_cleans_up() {
    let setup = Setup::new();
    let legacy = crate::state::legacy_staging(&setup.app);
    write_bundle(&legacy, NEWER, Channel::Release);
    setup.edit(|state| {
        state.staged = Some(Staged {
            build: build(NEWER, Channel::Release),
            notes: None,
            directory: None,
            over: Some(BuildId::parse(INSTALLED).unwrap()),
        });
    });
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));

    // Checking for updates recognizes the already-staged build in the legacy slot.
    let (outcome, _) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Ready(_)));
    assert!(
        setup.channels.fetched.borrow().is_empty(),
        "no redundant download when legacy slot already holds the build"
    );
    assert!(
        legacy.parent().unwrap().exists(),
        "legacy slot stays while it holds the staged update"
    );

    // Activating swaps from the legacy slot and preserves it while in flight.
    let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    install::activate(&locked, &mut state, &setup.machine, true)
        .unwrap()
        .unwrap();
    assert_eq!(setup.app_build(), NEWER);
    assert_eq!(bundle::installed(&legacy).unwrap().as_str(), INSTALLED);

    // Once the new build is healthy and commits, the legacy directory is removed.
    let newer = BuildId::parse(NEWER).unwrap();
    record_launch(&setup.paths, &newer, 4242).unwrap();
    mark_healthy(&setup.paths, &newer, 4242).unwrap();
    assert_eq!(
        install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap(),
        Some(crate::decide::Decision::Commit)
    );
    assert!(
        !legacy.parent().unwrap().exists(),
        "legacy .update directory is removed once the update commits"
    );
}

#[test]
fn legacy_update_slot_cleanup_only_removes_verified_safe_directories() {
    // 1. Verified own bundle (with Finder metadata) is cleaned up when channel is current.
    let setup = Setup::new();
    let legacy = crate::state::legacy_staging(&setup.app);
    let legacy_dir = legacy.parent().unwrap();
    write_bundle(&legacy, OLDER, Channel::Release);
    fs_err::write(legacy_dir.join(".DS_Store"), b"finder").unwrap();
    fs_err::write(legacy_dir.join("._RiverPilot"), b"appledouble").unwrap();
    setup
        .channels
        .publish(Channel::Main, INSTALLED, Ok("identical"));
    setup.stage(Some(Channel::Main), Mode::Update).0.unwrap();
    assert!(
        !legacy_dir.exists(),
        "stale legacy dir holding only our bundle and metadata is removed"
    );

    // 2. Empty legacy dir (left by an older `bundle::place`) is removed.
    fs_err::create_dir_all(legacy_dir).unwrap();
    setup.stage(Some(Channel::Main), Mode::Update).0.unwrap();
    assert!(!legacy_dir.exists(), "empty legacy dir is removed");

    // 3. Legacy dir with an unexpected user file is left untouched.
    write_bundle(&legacy, OLDER, Channel::Release);
    fs_err::write(legacy_dir.join("notes.txt"), b"keep").unwrap();
    setup.stage(Some(Channel::Main), Mode::Update).0.unwrap();
    assert!(
        legacy_dir.join("notes.txt").is_file(),
        "legacy dir with unexpected entry is never deleted"
    );
    fs_err::remove_dir_all(legacy_dir).unwrap();

    // 4. Legacy dir holding a foreign bundle (wrong CFBundleIdentifier) is left untouched.
    write_bundle(&legacy, OLDER, Channel::Release);
    fs_err::write(
        legacy.join("Contents/Info.plist"),
        "<dict><key>CFBundleIdentifier</key><string>org.example.other</string></dict>",
    )
    .unwrap();
    fs_err::write(
        legacy.join(bundle::LINUX_INFO),
        r#"{"CFBundleIdentifier":"org.example.other","RiverPilotBuildID":"261120-5afec96b"}"#,
    )
    .unwrap();
    setup.stage(Some(Channel::Main), Mode::Update).0.unwrap();
    assert!(
        legacy.exists(),
        "legacy dir holding another app's bundle is never deleted"
    );
    fs_err::remove_dir_all(legacy_dir).unwrap();

    // 5. Symlinked legacy path is left untouched and its target is untouched.
    #[cfg(unix)]
    {
        let target = setup.root.path().join("do-not-delete");
        write_bundle(&target.join(app_name()), OLDER, Channel::Release);
        std::os::unix::fs::symlink(&target, legacy_dir).unwrap();
        setup.stage(Some(Channel::Main), Mode::Update).0.unwrap();
        assert!(
            fs_err::symlink_metadata(legacy_dir).is_ok(),
            "symlinked legacy path is not removed"
        );
        assert!(
            target.join(app_name()).exists(),
            "symlink target is never touched"
        );
        fs_err::remove_file(legacy_dir).unwrap();
    }

    // 6. Regular file at legacy path is left untouched.
    fs_err::write(legacy_dir, b"user file").unwrap();
    setup.stage(Some(Channel::Main), Mode::Update).0.unwrap();
    assert!(
        legacy_dir.is_file(),
        "regular file at legacy path is never deleted"
    );
    fs_err::remove_file(legacy_dir).unwrap();

    // 7. Legacy dir is kept while an active transaction may need it for rollback.
    write_bundle(&legacy, OLDER, Channel::Release);
    setup.edit(|state| {
        state.transaction = Some(Transaction {
            from: build(OLDER, Channel::Release),
            to: build(INSTALLED, Channel::Main),
            supervised: false,
            swapped_at: crate::state::now(),
        });
    });
    install::adopt(
        &setup.paths,
        &setup.machine,
        &setup.app,
        None,
        &build(INSTALLED, Channel::Main).version(),
        false,
    )
    .unwrap();
    assert!(
        legacy.exists(),
        "legacy slot is never removed while an update transaction is in flight"
    );
    // Clearing the transaction lets the next adopt remove the stale legacy slot.
    setup.edit(|state| state.transaction = None);
    install::adopt(
        &setup.paths,
        &setup.machine,
        &setup.app,
        None,
        &build(INSTALLED, Channel::Main).version(),
        false,
    )
    .unwrap();
    assert!(
        !legacy_dir.exists(),
        "adopt removes stale legacy slot once no transaction depends on it"
    );
}

#[test]
fn repair_into_missing_parent_directory_places_bundle_and_removes_empty_slot() {
    let setup = Setup::new();
    let app_parent = setup.app.parent().unwrap().to_owned();
    fs_err::remove_dir_all(&app_parent).unwrap();
    assert!(!app_parent.exists());

    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    setup.heal().unwrap();

    assert_eq!(setup.app_build(), NEWER);
    assert!(
        !setup.paths.staging(&setup.app).parent().unwrap().exists(),
        "empty staging slot directory is removed after bundle::place"
    );
}

#[test]
fn cross_device_find_staged_ignores_primary_slot_and_uses_same_device_slots() {
    let setup = Setup::new();
    let primary = setup.paths.primary_staging(&setup.app);
    let legacy = crate::state::legacy_staging(&setup.app);
    let newer = BuildId::parse(NEWER).unwrap();

    // Plant NEWER in primary (cross-device) AND in legacy (same-device).
    write_bundle(&primary, NEWER, Channel::Release);
    write_bundle(&legacy, NEWER, Channel::Release);

    crate::state::with_cross_device_fallback(|| {
        assert_eq!(
            setup.paths.find_staged(&setup.app, &newer),
            Some(legacy.clone()),
            "cross-device lookup skips primary and finds same-device legacy bundle"
        );
        // Removing legacy leaves only the cross-device primary bundle, which
        // must not be returned (otherwise swap would fail with EXDEV).
        fs_err::remove_dir_all(legacy.parent().unwrap()).unwrap();
        assert_eq!(setup.paths.find_staged(&setup.app, &newer), None);
    });
}

#[cfg(unix)]
#[test]
fn rollback_persists_failed_build_rejection_even_when_swap_fails() {
    use std::os::unix::fs::PermissionsExt as _;

    let setup = Setup::new();
    let installed_id = BuildId::parse(INSTALLED).unwrap();
    let newer_id = BuildId::parse(NEWER).unwrap();
    write_bundle(&setup.app, NEWER, Channel::Release);
    let staging = setup.paths.staging(&setup.app);
    write_bundle(&staging, INSTALLED, Channel::Release);
    setup.edit(|state| {
        state.installed = Some(build(INSTALLED, Channel::Release));
        state.transaction = Some(Transaction {
            from: build(INSTALLED, Channel::Release),
            to: build(NEWER, Channel::Release),
            supervised: true,
            swapped_at: 0,
        });
    });

    // Make the app's parent directory read-only so `bundle::swap(&staging, &app)`
    // actually fails inside `rollback()` AFTER `rollback()` persists the
    // rejection of NEWER. This proves `state.rejected` is saved before the
    // swap attempt and is not lost if rollback fails mid-swap.
    let app_parent = setup.app.parent().unwrap();
    fs_err::set_permissions(app_parent, std::fs::Permissions::from_mode(0o555)).unwrap();

    let locked = Locked::require(&setup.paths, std::time::Duration::from_secs(1)).unwrap();
    let mut state = locked.load().unwrap();
    let err = install::settle(&locked, &mut state, &setup.paths, &setup.machine);
    // Restore permissions before assertions so tempdir cleanup always succeeds.
    fs_err::set_permissions(app_parent, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        err.is_err(),
        "settle must propagate the swap failure from rollback"
    );
    let persisted = locked.load().unwrap();
    assert!(
        persisted.rejected.contains(&newer_id),
        "failed build must be durably persisted in state.rejected before bundle::swap fails"
    );
    assert!(
        persisted.transaction.is_some(),
        "transaction must remain open when rollback swap fails"
    );

    // Once writable again, the next `settle()` completes the rollback and keeps
    // NEWER rejected.
    let mut state = locked.load().unwrap();
    let decision = install::settle(&locked, &mut state, &setup.paths, &setup.machine).unwrap();
    assert!(matches!(decision, Some(crate::Decision::Rollback(_))));
    assert_eq!(bundle::installed(&setup.app), Some(installed_id));
    assert!(locked.load().unwrap().rejected.contains(&newer_id));
}

#[test]
fn same_day_monotonic_timestamps_upgrade_and_block_downgrades_with_zero_compare_calls() {
    const MAIN_MID: &str = "261208-bbbbbbbb";
    const RELEASE_EARLIER: &str = "261208-aaaaaaaa";
    const MAIN_LATER: &str = "261208-cccccccc";

    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(&setup.app, MAIN_MID, Channel::Main, Some(1_796_740_000));
    setup.edit(|state| {
        state.channel = Some(Channel::Main);
        state.installed = Some(build(MAIN_MID, Channel::Main));
    });

    // Switching main -> release on the same day detects Older with 0 /compare calls.
    setup.channels.publish_with_timestamp(
        Channel::Release,
        RELEASE_EARLIER,
        Some(1_796_730_000),
        Err("compare must not be called"),
    );
    let (outcome, events) = setup.stage(Some(Channel::Release), Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert_eq!(
        events.last(),
        Some(&Event::Behind {
            build: build(RELEASE_EARLIER, Channel::Release),
            installed: build(MAIN_MID, Channel::Main),
        })
    );
    assert!(setup.channels.compared.borrow().is_empty());
    assert!(setup.channels.fetched.borrow().is_empty());

    // Explicit go-back still works with 0 /compare calls.
    let Outcome::Ready(staged) = setup.go_back(RELEASE_EARLIER).unwrap() else {
        panic!("confirmed go-back should stage");
    };
    assert_eq!(staged.build.id.as_str(), RELEASE_EARLIER);
    assert!(setup.channels.compared.borrow().is_empty());
    setup.apply(RELEASE_EARLIER).unwrap();
    assert_eq!(setup.app_build(), RELEASE_EARLIER);
    assert_eq!(bundle::build_timestamp(&setup.app), Some(1_796_730_000));

    // Same-day forward upgrade also makes 0 /compare calls.
    setup.channels.publish_with_timestamp(
        Channel::Release,
        MAIN_LATER,
        Some(1_796_750_000),
        Err("compare must not be called"),
    );
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), MAIN_LATER);
    assert_eq!(bundle::build_timestamp(&setup.app), Some(1_796_750_000));
    assert!(setup.channels.compared.borrow().is_empty());
}

#[test]
fn cross_day_upgrade_from_legacy_untimestamped_build_makes_zero_compare_calls() {
    const LEGACY_INSTALLED: &str = "261204-138e26ef";
    const SQUASHED_CHANNEL: &str = "261208-2a6597da";

    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle(&setup.app, LEGACY_INSTALLED, Channel::Release);
    setup.edit(|state| {
        state.channel = Some(Channel::Release);
        state.installed = Some(build(LEGACY_INSTALLED, Channel::Release));
    });

    setup.channels.publish_with_timestamp(
        Channel::Release,
        SQUASHED_CHANNEL,
        Some(1_796_740_000),
        Err("GitHub API rate limit exceeded"),
    );
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), SQUASHED_CHANNEL);
    assert_eq!(bundle::build_timestamp(&setup.app), Some(1_796_740_000));
    assert!(setup.channels.compared.borrow().is_empty());
}

#[test]
fn same_day_supersede_and_local_bundle_install_use_timestamps_without_compare() {
    const FROM: &str = "261208-11111111";
    const TO: &str = "261208-22222222";
    const NEXT: &str = "261208-33333333";
    const OLDER_LOCAL: &str = "261208-00000000";

    // In-flight supersede where NEXT > TO and NEXT > FROM on the same day.
    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(&setup.app, TO, Channel::Main, Some(1_796_740_000));
    write_bundle_with_timestamp(
        &setup.paths.staging(&setup.app),
        FROM,
        Channel::Main,
        Some(1_796_730_000),
    );
    setup.edit(|state| {
        state.channel = Some(Channel::Main);
        state.transaction = Some(Transaction {
            from: build(FROM, Channel::Main),
            to: build(TO, Channel::Main),
            supervised: false,
            swapped_at: crate::state::now(),
        });
    });
    setup.channels.publish_with_timestamp(
        Channel::Main,
        NEXT,
        Some(1_796_750_000),
        Err("compare must not be called"),
    );
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), NEXT);
    assert!(setup.channels.compared.borrow().is_empty());

    // In-flight supersede refuses when NEXT > TO but NEXT < FROM (rollback target).
    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(&setup.app, TO, Channel::Main, Some(1_796_730_000));
    write_bundle_with_timestamp(
        &setup.paths.staging(&setup.app),
        FROM,
        Channel::Main,
        Some(1_796_750_000),
    );
    setup.edit(|state| {
        state.channel = Some(Channel::Main);
        state.transaction = Some(Transaction {
            from: build(FROM, Channel::Main),
            to: build(TO, Channel::Main),
            supervised: false,
            swapped_at: crate::state::now(),
        });
    });
    setup.channels.publish_with_timestamp(
        Channel::Main,
        NEXT,
        Some(1_796_740_000),
        Err("compare must not be called"),
    );
    assert!(refused(setup.heal()).contains("finishing another update"));
    assert_eq!(setup.app_build(), TO);
    assert!(setup.channels.compared.borrow().is_empty());

    // Local --bundle install blocks same-day downgrade and permits same-day upgrade with 0 /compare calls.
    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(&setup.app, TO, Channel::Release, Some(1_796_740_000));
    let older_bundle = setup.root.path().join("older").join(app_name());
    write_bundle_with_timestamp(
        &older_bundle,
        OLDER_LOCAL,
        Channel::Release,
        Some(1_796_730_000),
    );
    assert!(
        refused(setup.install(Some(&older_bundle))).contains("to go back, use Check for updates")
    );
    assert_eq!(setup.app_build(), TO);
    assert!(setup.channels.compared.borrow().is_empty());

    let newer_bundle = setup.root.path().join("newer").join(app_name());
    write_bundle_with_timestamp(&newer_bundle, NEXT, Channel::Release, Some(1_796_750_000));
    assert_eq!(
        setup.install(Some(&newer_bundle)).unwrap(),
        build(NEXT, Channel::Release)
    );
    assert_eq!(setup.app_build(), NEXT);
    assert!(setup.channels.compared.borrow().is_empty());
}

#[test]
fn legacy_same_day_behind_caches_and_diverged_upgrades() {
    const SAME_DAY_OLD: &str = "261125-5afec96b";
    const SAME_DAY_SQUASH: &str = "261125-2a6597da";

    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, SAME_DAY_OLD, Ok("behind"));
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), INSTALLED);
    assert_eq!(setup.channels.compared.borrow().len(), 1);
    // Second check uses cached State::behind without calling /compare again.
    setup.heal().unwrap();
    assert_eq!(setup.channels.compared.borrow().len(), 1);

    // Diverged (e.g. HTTP 404 No common ancestor mapped to "diverged") on the
    // same day upgrades when moving from an untimestamped legacy install to a
    // timestamped build.
    setup.channels.publish_with_timestamp(
        Channel::Release,
        SAME_DAY_SQUASH,
        Some(1_795_600_000),
        Ok("diverged"),
    );
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), SAME_DAY_SQUASH);
}

#[test]
fn same_day_legacy_rollback_across_squash_requires_explicit_go_back() {
    const INSTALLED_NEW: &str = "261208-bbbbbbbb";
    const LEGACY_ROLLBACK: &str = "261208-aaaaaaaa";

    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(
        &setup.app,
        INSTALLED_NEW,
        Channel::Main,
        Some(1_796_740_000),
    );
    setup.edit(|state| {
        state.channel = Some(Channel::Main);
        state.installed = Some(build(INSTALLED_NEW, Channel::Main));
    });

    // Release points back to an untimestamped legacy build from earlier the
    // same UTC day with no common ancestor ("diverged"). Automatic checks must
    // classify it as Behind and refuse to stage without explicit Go back.
    setup
        .channels
        .publish_with_timestamp(Channel::Release, LEGACY_ROLLBACK, None, Ok("diverged"));
    let (outcome, events) = setup.stage(Some(Channel::Release), Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert_eq!(
        events.last(),
        Some(&Event::Behind {
            build: build(LEGACY_ROLLBACK, Channel::Release),
            installed: build(INSTALLED_NEW, Channel::Main),
        })
    );
    assert!(setup.channels.fetched.borrow().is_empty());
    assert_eq!(setup.app_build(), INSTALLED_NEW);
    assert_eq!(setup.staging_build(), None);

    // Background heal also keeps the newer build installed.
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), INSTALLED_NEW);
    assert!(setup.channels.fetched.borrow().is_empty());

    // Explicit "Go back" confirmation still installs the legacy build.
    let Outcome::Ready(staged) = setup.go_back(LEGACY_ROLLBACK).unwrap() else {
        panic!("confirmed go-back should stage the legacy rollback build");
    };
    assert_eq!(staged.build.id.as_str(), LEGACY_ROLLBACK);
    setup.apply(LEGACY_ROLLBACK).unwrap();
    assert_eq!(setup.app_build(), LEGACY_ROLLBACK);
}

#[test]
fn forged_or_stripped_pointer_timestamp_cannot_downgrade_signed_bundle() {
    const INSTALLED_TODAY: &str = "261208-bbbbbbbb";
    const OLDER_TODAY: &str = "261208-aaaaaaaa";

    // Case 1: pointer lies with a newer timestamp for an older signed archive.
    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(
        &setup.app,
        INSTALLED_TODAY,
        Channel::Main,
        Some(1_796_740_000),
    );
    setup.channels.publish_with_timestamp(
        Channel::Release,
        OLDER_TODAY,
        Some(1_796_799_999),
        Err("compare must not be called"),
    );
    setup
        .channels
        .archive_timestamp_override
        .set(Some(Some(1_796_730_000)));
    let err = refused(setup.stage(Some(Channel::Release), Mode::Update).0);
    assert!(err.contains("build timestamp"), "{err}");
    assert_eq!(setup.app_build(), INSTALLED_TODAY);
    assert_eq!(setup.staging_build(), None);

    // Case 2: pointer strips timestamp and /compare answers ahead, but the
    // signed archive's embedded timestamp is older than the installed bundle.
    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(
        &setup.app,
        INSTALLED_TODAY,
        Channel::Main,
        Some(1_796_740_000),
    );
    setup
        .channels
        .publish_with_timestamp(Channel::Release, OLDER_TODAY, None, Ok("ahead"));
    setup
        .channels
        .archive_timestamp_override
        .set(Some(Some(1_796_730_000)));
    let err = refused(setup.stage(Some(Channel::Release), Mode::Update).0);
    assert!(err.contains("older than the installed build"), "{err}");
    assert_eq!(setup.app_build(), INSTALLED_TODAY);
    assert_eq!(setup.staging_build(), None);

    // Case 3: pointer advertises a forged newer timestamp for a legacy
    // untimestamped signed archive (same day). Must fail closed without staging.
    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(
        &setup.app,
        INSTALLED_TODAY,
        Channel::Main,
        Some(1_796_740_000),
    );
    setup.channels.publish_with_timestamp(
        Channel::Release,
        OLDER_TODAY,
        Some(1_796_799_999),
        Err("compare must not be called"),
    );
    setup.channels.archive_timestamp_override.set(Some(None));
    let err = refused(setup.stage(Some(Channel::Release), Mode::Update).0);
    assert!(err.contains("carries no build timestamp"), "{err}");
    assert_eq!(setup.app_build(), INSTALLED_TODAY);
    assert_eq!(setup.staging_build(), None);

    // Case 4: pointer advertises a forged future timestamp for an earlier-day
    // legacy signed archive. Date ordering rejects it as Behind before download.
    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(
        &setup.app,
        INSTALLED_TODAY,
        Channel::Main,
        Some(1_796_740_000),
    );
    setup.channels.publish_with_timestamp(
        Channel::Release,
        OLDER,
        Some(1_999_999_999),
        Err("compare must not be called"),
    );
    let (outcome, events) = setup.stage(Some(Channel::Release), Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert!(matches!(events.last(), Some(Event::Behind { .. })));
    assert!(setup.channels.fetched.borrow().is_empty());

    // Case 5: after supersede reverts TO -> FROM, the post-extraction guard
    // checks against FROM's timestamp (not TO's), rejecting TO < NEXT < FROM.
    const FROM_NEWER: &str = "261208-cccccccc";
    const TO_OLDER: &str = "261208-aaaaaaaa";
    const NEXT_BETWEEN: &str = "261208-bbbbbbbb";
    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(&setup.app, TO_OLDER, Channel::Main, Some(1_796_730_000));
    write_bundle_with_timestamp(
        &setup.paths.staging(&setup.app),
        FROM_NEWER,
        Channel::Main,
        Some(1_796_750_000),
    );
    setup.edit(|state| {
        state.channel = Some(Channel::Main);
        state.transaction = Some(Transaction {
            from: build(FROM_NEWER, Channel::Main),
            to: build(TO_OLDER, Channel::Main),
            supervised: false,
            swapped_at: crate::state::now(),
        });
    });
    setup
        .channels
        .publish_with_timestamp(Channel::Main, NEXT_BETWEEN, None, Ok("ahead"));
    setup
        .channels
        .archive_timestamp_override
        .set(Some(Some(1_796_740_000)));
    let err = refused(setup.stage(None, Mode::Update).0);
    assert!(err.contains("older than the installed build"), "{err}");
    assert_eq!(setup.app_build(), FROM_NEWER);
    assert_eq!(setup.staging_build(), None);
}

#[test]
fn corrected_pointer_timestamp_invalidates_cached_behind_verdict() {
    const INSTALLED_TODAY: &str = "261208-aaaaaaaa";
    const CANDIDATE_TODAY: &str = "261208-bbbbbbbb";

    let setup = Setup::new();
    fs_err::remove_dir_all(&setup.app).unwrap();
    write_bundle_with_timestamp(
        &setup.app,
        INSTALLED_TODAY,
        Channel::Release,
        Some(1_796_740_000),
    );
    setup.edit(|state| {
        state.channel = Some(Channel::Release);
        state.installed = Some(build(INSTALLED_TODAY, Channel::Release));
    });

    // First check sees an erroneously earlier timestamp and persists State::behind.
    setup.channels.publish_with_timestamp(
        Channel::Release,
        CANDIDATE_TODAY,
        Some(1_796_730_000),
        Err("compare must not be called"),
    );
    let (outcome, events) = setup.stage(None, Mode::Update);
    assert!(matches!(outcome.unwrap(), Outcome::Current));
    assert!(matches!(events.last(), Some(Event::Behind { .. })));
    assert!(setup.state().behind.is_some());
    assert!(setup.channels.compared.borrow().is_empty());

    // Correcting the pointer's build_timestamp for the same BuildId invalidates
    // the stale Behind verdict immediately with 0 /compare calls.
    setup.channels.publish_with_timestamp(
        Channel::Release,
        CANDIDATE_TODAY,
        Some(1_796_750_000),
        Err("compare must not be called"),
    );
    setup.heal().unwrap();
    assert_eq!(setup.app_build(), CANDIDATE_TODAY);
    assert_eq!(setup.state().behind, None);
    assert!(setup.channels.compared.borrow().is_empty());
}

#[test]
fn cdn_github_only_rollback_prevents_installing_withdrawn_build_and_steady_state_skips_github() {
    struct CdnAndGitHubSource {
        inner: Channels,
        cdn_build: RefCell<String>,
        cdn_recorded_gh: RefCell<String>,
        gh_build: RefCell<String>,
        gh_calls: std::cell::Cell<usize>,
    }
    impl Source for CdnAndGitHubSource {
        fn pointer(&self, _channel: Channel) -> Result<Pointer> {
            Ok(Pointer {
                build: BuildId::parse(&self.cdn_build.borrow())?,
                build_timestamp: None,
                manifest: String::new(),
                from_cdn: true,
                github_channel_build: Some(BuildId::parse(&self.cdn_recorded_gh.borrow())?),
            })
        }
        fn github_pointer(&self, _channel: Channel) -> Result<Pointer> {
            self.gh_calls.set(self.gh_calls.get() + 1);
            Ok(Pointer {
                build: BuildId::parse(&self.gh_build.borrow())?,
                build_timestamp: None,
                manifest: String::new(),
                from_cdn: false,
                github_channel_build: None,
            })
        }
        fn compare(&self, base: &str, head: &str) -> Result<String> {
            self.inner.compare(base, head)
        }
        fn fetch(
            &self,
            pointer: &Pointer,
            channel: Channel,
            downloads: &Path,
            report: &mut dyn FnMut(Event),
        ) -> Result<Fetched> {
            self.inner.fetch(pointer, channel, downloads, report)
        }
    }

    let setup = Setup::new();
    let source = CdnAndGitHubSource {
        inner: Channels::new(setup.root.path()),
        cdn_build: RefCell::new(INSTALLED.to_owned()),
        cdn_recorded_gh: RefCell::new(INSTALLED.to_owned()),
        gh_build: RefCell::new(INSTALLED.to_owned()),
        gh_calls: std::cell::Cell::new(0),
    };

    // 1. Steady state (`cdn_build == INSTALLED`): ZERO GitHub calls.
    install::heal_from(&setup.paths, &setup.machine, &source).unwrap();
    assert_eq!(source.gh_calls.get(), 0);
    assert_eq!(setup.app_build(), INSTALLED);

    // 2. GitHub-only rollback left CDN advertising withdrawn NEWER while GitHub
    //    points back at INSTALLED: client detects divergence, ignores CDN, and
    //    never downloads or installs withdrawn NEWER.
    *source.cdn_build.borrow_mut() = NEWER.to_owned();
    *source.cdn_recorded_gh.borrow_mut() = NEWER.to_owned();
    *source.gh_build.borrow_mut() = INSTALLED.to_owned();
    source.inner.publish(Channel::Release, NEWER, Ok("ahead"));
    install::heal_from(&setup.paths, &setup.machine, &source).unwrap();
    assert_eq!(source.gh_calls.get(), 1);
    assert_eq!(setup.app_build(), INSTALLED);
    assert!(source.inner.fetched.borrow().is_empty());

    // 3. When GitHub agrees with NEWER, forward upgrade succeeds normally.
    *source.gh_build.borrow_mut() = NEWER.to_owned();
    install::heal_from(&setup.paths, &setup.machine, &source).unwrap();
    assert_eq!(setup.app_build(), NEWER);
}

#[test]
fn cdn_rollback_to_older_build_produces_identical_behind_prompt_as_github_only() {
    struct RollbackCdnSource {
        inner: Channels,
        from_cdn: bool,
    }
    impl Source for RollbackCdnSource {
        fn pointer(&self, channel: Channel) -> Result<Pointer> {
            let mut ptr = self.inner.pointer(channel)?;
            ptr.from_cdn = self.from_cdn;
            if self.from_cdn {
                ptr.github_channel_build = Some(ptr.build.clone());
            }
            Ok(ptr)
        }
        fn github_pointer(&self, channel: Channel) -> Result<Pointer> {
            self.inner.pointer(channel)
        }
        fn compare(&self, base: &str, head: &str) -> Result<String> {
            self.inner.compare(base, head)
        }
        fn fetch(
            &self,
            pointer: &Pointer,
            channel: Channel,
            downloads: &Path,
            report: &mut dyn FnMut(Event),
        ) -> Result<Fetched> {
            self.inner.fetch(pointer, channel, downloads, report)
        }
    }

    let cdn_setup = Setup::new();
    let cdn_src = RollbackCdnSource {
        inner: Channels::new(cdn_setup.root.path()),
        from_cdn: true,
    };
    cdn_src.inner.publish(Channel::Release, OLDER, Ok("behind"));
    let mut cdn_events = Vec::new();
    let cdn_outcome = install::stage_from(
        &cdn_setup.paths,
        &cdn_setup.machine,
        &cdn_src,
        None,
        Mode::Update,
        &mut |e| cdn_events.push(e),
    )
    .unwrap();

    let gh_setup = Setup::new();
    let gh_src = RollbackCdnSource {
        inner: Channels::new(gh_setup.root.path()),
        from_cdn: false,
    };
    gh_src.inner.publish(Channel::Release, OLDER, Ok("behind"));
    let mut gh_events = Vec::new();
    let gh_outcome = install::stage_from(
        &gh_setup.paths,
        &gh_setup.machine,
        &gh_src,
        None,
        Mode::Update,
        &mut |e| gh_events.push(e),
    )
    .unwrap();

    // Identical Outcome::Current, Event::Behind, State::behind, and zero forced downgrade.
    assert!(matches!(cdn_outcome, Outcome::Current));
    assert!(matches!(gh_outcome, Outcome::Current));
    assert!(matches!(cdn_events.last(), Some(Event::Behind { .. })));
    assert!(matches!(gh_events.last(), Some(Event::Behind { .. })));
    assert_eq!(
        cdn_setup.state().behind.as_ref().map(|b| &b.channel),
        gh_setup.state().behind.as_ref().map(|b| &b.channel)
    );
    assert_eq!(cdn_setup.app_build(), INSTALLED);
    assert_eq!(gh_setup.app_build(), INSTALLED);
    assert!(cdn_src.inner.fetched.borrow().is_empty());
}

/// A renamed copy of the installed app at `at`, on the profile its name
/// gives it, beside `setup`'s main app under the same home.
fn renamed_copy(setup: &Setup, at: &str) -> (Paths, PathBuf) {
    let home = setup.root.path().join("home");
    let app = setup.root.path().join(at);
    write_bundle(&app, INSTALLED, Channel::Main);
    let name = app.file_stem().unwrap();
    let profile = home.join(".local/share/river-pilot-instances").join(name);
    (Paths::instance(home, &profile, &app), app)
}

/// The window's own steps for the copy at `app`: it starts, and checks its
/// channel.
fn adopt_and_stage(setup: &Setup, paths: &Paths, app: &Path, mode: Mode) -> Result<Outcome> {
    let version = build(INSTALLED, Channel::Main).version();
    install::adopt(paths, &setup.machine, app, None, &version, false)?;
    let (machine, channels) = (&setup.machine, &setup.channels);
    install::stage_from(
        paths,
        machine,
        channels,
        Some(Channel::Release),
        mode,
        &mut |_| {},
    )
}

/// Every file under `dir`, with what it holds.
fn files(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut found = std::collections::BTreeMap::new();
    let mut folders = vec![dir.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs_err::read_dir(folder).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                found.insert(path.clone(), fs_err::read(&path).unwrap());
            }
        }
    }
    found
}

/// A renamed copy updates where it is, under its name, and leaves the main
/// app, that app's update state and the launch agents as they are.
#[test]
fn a_renamed_copy_updates_without_touching_the_main_app() {
    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    setup.stage(None, Mode::Update).0.unwrap();
    let main = || (files(&setup.app), files(&setup.paths.root));
    let before = main();

    let (paths, app) = renamed_copy(&setup, "Applications/River Pilot Test.app");
    let staged = adopt_and_stage(&setup, &paths, &app, Mode::Update).unwrap();
    assert!(matches!(staged, Outcome::Ready(_)));
    let newer = BuildId::parse(NEWER).unwrap();
    install::apply(&paths, &setup.machine, 4242, &newer, &mut || {}).unwrap();

    assert_eq!(bundle::installed(&app), Some(newer));
    assert_eq!(crate::state::read(&paths).unwrap().app, Some(app));
    assert_eq!(main(), before, "the main app and its waiting update stay");
    assert_eq!(setup.machine.agents.get(), 0, "no agent is touched");
    assert!(!paths.installer().exists(), "no installer is promoted");
}

/// The other way round: the main app updates, and a renamed copy, with the
/// update waiting for it, stays as it is.
#[test]
fn the_main_app_updates_without_touching_a_renamed_copy() {
    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    let (paths, app) = renamed_copy(&setup, "Applications/River Pilot Test.app");
    adopt_and_stage(&setup, &paths, &app, Mode::Update).unwrap();
    let copy = || (files(&app), files(&paths.root));
    let before = copy();

    let newer = BuildId::parse(NEWER).unwrap();
    setup.stage(None, Mode::Update).0.unwrap();
    install::apply(&setup.paths, &setup.machine, 4242, &newer, &mut || {}).unwrap();

    assert_eq!(bundle::installed(&setup.app), Some(newer));
    assert_eq!(copy(), before);
}

/// An update that turns out damaged is refused before it touches the copy.
#[test]
fn a_damaged_update_leaves_the_copy_as_it_was() {
    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    let (paths, app) = renamed_copy(&setup, "Applications/River Pilot Test.app");
    adopt_and_stage(&setup, &paths, &app, Mode::Update).unwrap();
    let before = files(&app);
    *setup.machine.damaged.borrow_mut() = Some(paths.staging(&app));

    let newer = BuildId::parse(NEWER).unwrap();
    let applied = install::apply(&paths, &setup.machine, 4242, &newer, &mut || {});

    assert!(format!("{:#}", applied.unwrap_err()).contains("damaged"));
    assert_eq!(files(&app), before);
    assert_eq!(crate::state::read(&paths).unwrap().transaction, None);
}

/// Two copies of one name in two folders share a profile, not an update.
#[test]
fn copies_of_one_name_in_two_folders_update_apart() {
    let setup = Setup::new();
    setup.channels.publish(Channel::Release, NEWER, Ok("ahead"));
    let (first, first_app) = renamed_copy(&setup, "Applications/River Pilot Test.app");
    let (second, second_app) = renamed_copy(&setup, "Desktop/River Pilot Test.app");
    adopt_and_stage(&setup, &first, &first_app, Mode::Update).unwrap();

    let state = crate::state::read(&second).unwrap();
    assert_eq!(state.app, Some(second_app), "never the first copy's path");
    assert_eq!(state.staged, None, "nor its staged build");
}

/// A build from before renamed copies updated themselves never reports a
/// copy's launch, so a copy is never moved to one.
#[test]
fn a_renamed_copy_never_goes_back_to_a_build_that_cannot_update_it() {
    let setup = Setup::new();
    setup
        .channels
        .publish(Channel::Release, OLDER, Ok("behind"));
    setup.machine.before_copies.set(true);
    let (paths, app) = renamed_copy(&setup, "Applications/River Pilot Test.app");
    let back = Mode::Back(BuildId::parse(OLDER).unwrap());
    let error = refused(adopt_and_stage(&setup, &paths, &app, back.clone()));
    assert!(error.contains("cannot update a copy"), "{error}");
    let state = crate::state::read(&paths).unwrap();
    assert_eq!((state.staged, state.go_back), (None, None));

    // The main app still goes back to it.
    setup.stage(None, back).0.unwrap();
}

/// A renamed copy with an update to NEWER swapped in whose installer is
/// gone.
fn unsupervised_copy(setup: &Setup) -> (Paths, PathBuf) {
    let (paths, app) = renamed_copy(setup, "Applications/River Pilot Test.app");
    write_bundle(&paths.staging(&app), INSTALLED, Channel::Main);
    write_bundle(&app, NEWER, Channel::Release);
    edit(&paths, |state| {
        state.transaction = Some(Transaction {
            from: build(INSTALLED, Channel::Main),
            to: build(NEWER, Channel::Release),
            supervised: true,
            swapped_at: 1,
        });
    });
    (paths, app)
}

/// A copy has no hourly heal, so as it starts it puts its previous build
/// back over one that crashed at its last launch.
#[test]
fn a_copy_left_on_a_crashing_build_recovers_as_it_starts() {
    let setup = Setup::new();
    let (paths, app) = unsupervised_copy(&setup);
    let old = BuildId::parse(INSTALLED).unwrap();
    let newer = BuildId::parse(NEWER).unwrap();
    let recover = |own: &BuildId| install::recover_on(&paths, &setup.machine, own).unwrap();

    assert!(!recover(&newer));
    assert_eq!(bundle::installed(&app), Some(newer.clone()), "not yet run");

    record_launch(&paths, &newer, 7).unwrap();
    let supervising = Locked::require(&paths, std::time::Duration::ZERO).unwrap();
    assert!(!recover(&newer));
    drop(supervising);

    assert!(recover(&newer));
    assert_eq!(bundle::installed(&app), Some(old.clone()));
    let state = crate::state::read(&paths).unwrap();
    assert_eq!(state.transaction, None);
    assert_eq!(state.rejected, std::slice::from_ref(&newer));
    assert_eq!(setup.machine.agents.get(), 0);

    assert!(
        recover(&newer),
        "one that started before the swap gives way"
    );
    assert!(!recover(&old), "the restored build runs");
}

/// So does one whose new build ends before it can record its launch.
#[test]
fn a_copy_whose_new_build_dies_at_once_recovers_at_the_next_start() {
    let setup = Setup::new();
    let (paths, app) = unsupervised_copy(&setup);
    let newer = BuildId::parse(NEWER).unwrap();
    let start = || install::recover_on(&paths, &setup.machine, &newer).unwrap();

    assert!(!start(), "its first start is its chance");
    assert_eq!(bundle::installed(&app), Some(newer.clone()));
    assert!(start());
    assert_eq!(bundle::installed(&app).unwrap().as_str(), INSTALLED);
    assert_eq!(
        crate::state::read(&paths).unwrap().rejected,
        std::slice::from_ref(&newer)
    );
}

/// With nothing to put back, the copy keeps the build it has: opening it
/// again would only crash again.
#[test]
fn a_copy_whose_previous_build_is_gone_or_damaged_stays_as_it_is() {
    for damaged in [false, true] {
        let setup = Setup::new();
        let (paths, app) = unsupervised_copy(&setup);
        let newer = BuildId::parse(NEWER).unwrap();
        record_launch(&paths, &newer, 7).unwrap();
        if damaged {
            *setup.machine.damaged.borrow_mut() = Some(paths.staging(&app));
        } else {
            fs_err::remove_dir_all(paths.staging(&app)).unwrap();
        }
        assert!(!install::recover_on(&paths, &setup.machine, &newer).unwrap());
        assert_eq!(bundle::installed(&app), Some(newer));
        assert_eq!(crate::state::read(&paths).unwrap().transaction, None);
    }
}

/// One that loaded is kept, however its installer ended, and whatever
/// becomes of a later launch.
#[test]
fn a_copy_that_loaded_its_new_build_keeps_it() {
    let setup = Setup::new();
    let (paths, app) = unsupervised_copy(&setup);
    let newer = BuildId::parse(NEWER).unwrap();
    record_launch(&paths, &newer, 7).unwrap();
    mark_healthy(&paths, &newer, 7).unwrap();
    for pid in [8, 9] {
        assert!(!install::recover_on(&paths, &setup.machine, &newer).unwrap());
        assert_eq!(bundle::installed(&app), Some(newer.clone()));
        record_launch(&paths, &newer, pid).unwrap();
    }
}

/// A second start waits for the first to put the previous build back, and
/// then gives way too, rather than run on with the build that crashed.
#[test]
fn a_second_start_waits_for_the_first_to_recover() {
    let setup = Setup::new();
    let (paths, app) = unsupervised_copy(&setup);
    let newer = BuildId::parse(NEWER).unwrap();
    record_launch(&paths, &newer, 7).unwrap();
    let first = crate::state::lock_start(&paths).unwrap();
    let (gave_way, second) = std::sync::mpsc::channel();
    let start = {
        let (paths, newer) = (paths.clone(), newer.clone());
        std::thread::spawn(move || {
            let result = install::recover_on(&paths, &Machine::default(), &newer);
            gave_way.send(result.unwrap()).unwrap();
        })
    };
    let early = second.recv_timeout(std::time::Duration::from_millis(300));
    assert!(early.is_err(), "it did not wait");
    write_bundle(&app, INSTALLED, Channel::Main);
    edit(&paths, |state| {
        state.transaction = None;
        state.rejected = vec![newer];
    });
    drop(first);
    assert!(second.recv().unwrap());
    start.join().unwrap();
}

/// Whatever its state says, a copy's app is the one at its own path.
#[test]
fn a_copys_state_never_names_another_app() {
    let setup = Setup::new();
    let (paths, app) = renamed_copy(&setup, "Applications/River Pilot Test.app");
    let state = State {
        app: Some(setup.app.clone()),
        ..State::default()
    };
    fs_err::create_dir_all(&paths.root).unwrap();
    crate::state::write_json(&paths.state(), &state).unwrap();
    assert_eq!(crate::state::read(&paths).unwrap().app, Some(app));
}

/// Holds a file of the app open as Windows on ARM's x64 translation service
/// holds a program that just exited: the app's folder cannot be renamed.
#[cfg(windows)]
fn hold(app: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
        .open(app.join("river-pilot.exe"))
        .unwrap();
    std::fs::rename(app, app.with_extension("aside"))
        .expect_err("a held file blocks its folder's rename");
    held
}

#[cfg(windows)]
#[test]
fn an_update_waits_for_a_program_windows_still_holds() {
    let setup = Setup::new();
    setup.stage_by_hand(NEWER, Channel::Release, Some(INSTALLED));
    let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    let held = hold(&setup.app);
    let holder = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(3));
        drop(held);
    });
    let transaction = install::activate(&locked, &mut state, &setup.machine, true).unwrap();
    holder.join().unwrap();
    assert_eq!(transaction.unwrap().to, build(NEWER, Channel::Release));
    assert_eq!(setup.app_build(), NEWER);
    assert_eq!(setup.state().error, None);
}

#[cfg(windows)]
#[test]
fn an_update_that_cannot_move_the_app_keeps_it_and_says_why() {
    let setup = Setup::new();
    setup.stage_by_hand(NEWER, Channel::Release, Some(INSTALLED));
    let locked = Locked::require(&setup.paths, std::time::Duration::ZERO).unwrap();
    let mut state = locked.load().unwrap();
    let held = hold(&setup.app);
    install::activate(&locked, &mut state, &setup.machine, true).unwrap_err();
    drop(held);
    assert_eq!(setup.app_build(), INSTALLED);
    let state = setup.state();
    assert!(state.transaction.is_none() && state.staged.is_some());
    assert!(state.error.unwrap().contains("was not installed"));
}
