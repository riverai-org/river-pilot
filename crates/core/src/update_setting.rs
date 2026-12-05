//! Settings → Privacy's automatic-update switch, kept in step with the
//! self-healing installers that would otherwise check for updates on their
//! own. The installer makes every decision itself, in one operation under
//! its own lock (`river-pilot-installer follow on|off`): it leaves a pin set by
//! hand (`disable`, as the development recipes do) as it is, sets its
//! `disabled` flag (marked as the setting's), and adds or removes its agent
//! or timer, before releasing the lock. Every installer, old or new, reads
//! that flag before it contacts anything. The daemon and the window only
//! call that operation, with each new setting and every minute, for the
//! installers they run from (`owned`): the app's when running from the app
//! bundle it records, the Linux daemon installer's when running from its
//! daemon directory. One built from source, or an isolated copy elsewhere,
//! matches neither and touches nothing, whatever its environment. An
//! installer too old for `follow` is left alone, and asked again at the
//! next pass. The window adopts a new install with updates off while the
//! setting is not known to be on, so a fresh agent never runs a check
//! first. As the daemon stops, the passes stop too (`stop`): a running
//! installer is ended rather than waited for.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};

use river_pilot_harness::environment::{Grouped, Leftovers};

use anyhow::{Context, Result, bail};
use tokio::sync::watch;
use tracing::warn;

/// What the config says: `None` until it has loaded, then whether River Pilot
/// checks for updates on its own.
static WANTED: LazyLock<watch::Sender<Option<bool>>> = LazyLock::new(|| watch::Sender::new(None));

/// Records the config's setting for whoever follows it.
pub fn set(automatic: bool) {
    WANTED.send_if_modified(|wanted| {
        let changed = *wanted != Some(automatic);
        *wanted = Some(automatic);
        changed
    });
}

/// The config's setting as it changes.
pub fn wanted() -> watch::Receiver<Option<bool>> {
    WANTED.subscribe()
}

/// How often the daemon compares the installers with the setting when
/// nothing changed.
pub const RECHECK: Duration = Duration::from_secs(60);

/// One installer this machine has: its paths, the binary that changes it,
/// and whether it is the Linux daemon's (`--daemon`).
#[derive(Clone, Debug)]
pub struct Installer {
    pub paths: river_pilot_installer::Paths,
    pub binary: PathBuf,
    pub daemon: bool,
}

/// The installers under `home` this daemon, running from `executable`,
/// keeps in step: each that is installed (its state exists) and that it
/// runs from (`owned`). The app's is looked up where its installer keeps
/// its state now (`Paths::app_in_use`: on a Mac, the folder River Pilot apps
/// shared until the app's next launch moves it out), the Linux daemon's
/// under `$HOME`. Each is changed with the installer beside `executable`,
/// of this build, else the agent's own.
pub fn installers(home: &Path, executable: &Path) -> Vec<Installer> {
    let app = river_pilot_installer::Paths::app_in_use(home.to_owned());
    let daemon = river_pilot_installer::Paths::new(home.to_owned());
    let mut targets = vec![(app, false)];
    if cfg!(target_os = "linux") {
        targets.push((daemon, true));
    }
    let bundled = executable.with_file_name(format!(
        "{}{}",
        crate::flavor::current().installer.installer_name,
        std::env::consts::EXE_SUFFIX
    ));
    targets
        .into_iter()
        .filter(|(paths, _)| paths.state().is_file())
        .filter(|(paths, daemon)| owned(paths, *daemon, executable))
        .filter_map(|(paths, daemon)| {
            let binary = Some(bundled.clone())
                .filter(|binary| binary.is_file())
                .or_else(|| Some(paths.installer()).filter(|binary| binary.is_file()))?;
            Some(Installer {
                paths,
                binary,
                daemon,
            })
        })
        .collect()
}

/// Whether the daemon running from `executable` is the one the installer
/// at `paths` serves: for the Linux daemon's (`daemon`), an executable in
/// that installer's daemon directory; for the app's, one inside the app
/// bundle its state records. Paths are compared resolved, so a link to the
/// current build counts as that build.
pub fn owned(paths: &river_pilot_installer::Paths, daemon: bool, executable: &Path) -> bool {
    let resolve = |path: &Path| fs_err::canonicalize(path).ok();
    let Some(executable) = resolve(executable) else {
        return false;
    };
    if daemon {
        return resolve(&paths.daemon_root()).is_some_and(|root| executable.starts_with(root));
    }
    let Ok(state) = river_pilot_installer::read_state(paths) else {
        return false;
    };
    let app = state.app();
    match (
        river_pilot_installer::bundle_of(&executable)
            .ok()
            .and_then(|bundle| resolve(&bundle)),
        resolve(&app),
    ) {
        (Some(running), Some(app)) => running == app,
        _ => false,
    }
}

/// Whether `binary` has `follow`. One from before has only `disable` and
/// `enable`, which would decide outside its lock and could undo a pin set
/// by hand, so it is not used.
pub fn follows(binary: &Path) -> bool {
    PASSES.follows(binary)
}

/// Stops the update-setting passes for good, as the daemon stops: no
/// installer starts from then on, and one still running gets SIGTERM, as the
/// service manager's stop would give it. The daemon's exit waits for every
/// blocking task, a pass's included, so its installer must end: one from
/// before `follow` stopped waiting for the installer's lock, which an
/// upgrade holds while it restarts this daemon, would otherwise hold the
/// exit until its wait for that lock gave up.
pub fn stop() {
    PASSES.stop();
}

/// This process's passes (`follows`, `run_binary`, `stop`).
static PASSES: Passes = Passes::new();

/// The installers update-setting passes run, each in a process group of its
/// own, noted from its start to its end, and whether the passes stopped.
pub(crate) struct Passes(parking_lot::Mutex<Running>);

struct Running {
    stopping: bool,
    /// A handle on each running installer's group (`GroupSignal`).
    groups: Vec<river_pilot_harness::environment::GroupSignal>,
}

impl Passes {
    pub(crate) const fn new() -> Self {
        Self(parking_lot::const_mutex(Running {
            stopping: false,
            groups: Vec::new(),
        }))
    }

    /// No installer starts from now on, and every one running gets SIGTERM.
    pub(crate) fn stop(&self) {
        let mut running = self.0.lock();
        running.stopping = true;
        for group in &running.groups {
            group.send(river_pilot_harness::environment::SIGTERM);
        }
    }

    fn stopping(&self) -> bool {
        self.0.lock().stopping
    }

    /// Runs `command` to its end, its group killed once it exits, unless
    /// the passes stopped: `None` then. Its group is noted under the lock
    /// `stop` takes, so it either is noted before a stop, which then signals
    /// it, or sees the stop as it starts and is signalled at once.
    fn output(&self, command: &mut Grouped) -> Option<std::io::Result<std::process::Output>> {
        if self.stopping() {
            return None;
        }
        let mut noted = None;
        let output = command.output_blocking_started(None, Leftovers::Kill, |group| {
            let mut running = self.0.lock();
            if running.stopping {
                group.send(river_pilot_harness::environment::SIGTERM);
            } else {
                running.groups.push(group);
                noted = Some(group);
            }
        });
        if let Some(group) = noted {
            self.0.lock().groups.retain(|running| *running != group);
        }
        Some(output)
    }

    pub(crate) fn follows(&self, binary: &Path) -> bool {
        let mut command = Grouped::new(binary);
        command
            .args(["supports", "follow"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        matches!(self.output(&mut command), Some(Ok(output)) if output.status.success())
    }

    /// `installer follow on|off`, with `--daemon` for the Linux daemon's
    /// installer. Stopped, it runs nothing, and one the stop ended is no
    /// failure.
    pub(crate) fn run_binary(&self, binary: &Path, automatic: bool, daemon: bool) -> Result<()> {
        let setting = if automatic { "on" } else { "off" };
        let mut command = Grouped::new(binary);
        command.args(["follow", setting]);
        if daemon {
            command.arg("--daemon");
        }
        let Some(output) = self.output(&mut command) else {
            return Ok(());
        };
        let output =
            output.with_context(|| format!("running {} follow {setting}", binary.display()))?;
        if !output.status.success() && !self.stopping() {
            bail!(
                "{} follow {setting} failed with {}: {}",
                binary.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(())
    }

    /// `run_installer` with these passes.
    pub(crate) fn run_installer(&self, installer: &Installer, automatic: bool) -> Result<()> {
        if !self.follows(&installer.binary) {
            if !self.stopping() {
                warn!(
                    installer = %installer.binary.display(),
                    "this installer is too old to follow the automatic-update setting; it will once it updates itself"
                );
            }
            return Ok(());
        }
        self.run_binary(&installer.binary, automatic, installer.daemon)
    }
}

/// The outcome of a pass: the installers it asked, and the first failure.
#[derive(Debug, Default)]
pub struct Pass {
    pub ran: Vec<PathBuf>,
    pub error: Option<anyhow::Error>,
}

/// Asks each installer to follow `automatic` through `run`, each on its
/// own; one failing never keeps the others from being asked. It decides
/// nothing: the installer does, under its lock (`follow`).
pub fn reconcile(
    installers: &[Installer],
    automatic: bool,
    run: &dyn Fn(&Installer, bool) -> Result<()>,
) -> Pass {
    let mut pass = Pass::default();
    for installer in installers {
        pass.ran.push(installer.paths.state());
        if let Err(error) = run(installer, automatic) {
            pass.error.get_or_insert(error);
        }
    }
    pass
}

/// Runs `installer follow on|off`, with `--daemon` for the Linux daemon's
/// installer, when the installer has it (`follows`); one too old is left
/// as it is, and asked again at the next pass. Once the passes stopped
/// (`stop`) it runs nothing.
pub fn run_installer(installer: &Installer, automatic: bool) -> Result<()> {
    PASSES.run_installer(installer, automatic)
}

/// `run_installer` for a binary.
pub fn run_binary(binary: &Path, automatic: bool, daemon: bool) -> Result<()> {
    PASSES.run_binary(binary, automatic, daemon)
}

/// Keeps the installers this daemon serves (`installers`, `owned`) in step
/// with the setting: at start, on every change and every `RECHECK`.
pub fn start(core: &crate::app::Core) {
    if cfg!(test)
        || std::env::var_os("RIVER_PILOT_HOME").is_some()
        || std::env::var_os(crate::instance::INSTANCE_HOME_ENV).is_some()
        || crate::instance::is_renamed()
    {
        return;
    }
    if let Ok(executable) = std::env::current_exe() {
        follow(&core.runtime(), executable);
    }
}

/// Keeps the installers the process running from `executable` serves in
/// step with the setting (`wanted`). The daemon does this for the
/// installers it runs from; the window does too, for the app's installer,
/// since on Linux it may attach to a systemd daemon that runs from no app
/// bundle. Both converge on the same setting, one change at a time under
/// the installer's lock.
pub fn follow(runtime: &tokio::runtime::Handle, executable: PathBuf) {
    if std::env::var_os("RIVER_PILOT_HOME").is_some()
        || std::env::var_os(crate::instance::INSTANCE_HOME_ENV).is_some()
        || crate::instance::is_renamed()
    {
        return;
    }
    let Some(home) = crate::machine::home_dir().map(PathBuf::from) else {
        return;
    };
    runtime.spawn(keep_in_step(
        wanted(),
        move || installers(&home, &executable),
        run_installer,
    ));
}

/// The loop `follow` runs: a pass with each new setting and every
/// `RECHECK`, over the installers `find` gives, changed with `run`.
pub(crate) async fn keep_in_step(
    mut wanted: watch::Receiver<Option<bool>>,
    find: impl Fn() -> Vec<Installer> + Clone + Send + 'static,
    run: impl Fn(&Installer, bool) -> Result<()> + Clone + Send + 'static,
) {
    loop {
        let setting = *wanted.borrow_and_update();
        if let Some(automatic) = setting {
            let (find, run) = (find.clone(), run.clone());
            let pass =
                tokio::task::spawn_blocking(move || reconcile(&find(), automatic, &run)).await;
            match pass {
                Ok(Pass {
                    error: Some(error), ..
                }) => warn!(
                    automatic,
                    error = format!("{error:#}"),
                    "asking the installers to follow the automatic-update setting; asking again in a minute"
                ),
                Ok(_) => {}
                Err(error) => warn!(%error, "the automatic-update pass did not finish"),
            }
        }
        tokio::select! {
            () = tokio::time::sleep(RECHECK) => {}
            changed = wanted.changed() => if changed.is_err() { return },
        }
    }
}
