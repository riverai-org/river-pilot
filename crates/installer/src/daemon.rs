use std::{
    ffi::OsStr,
    io::{BufRead, BufReader, Cursor},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use tracing::{debug, error, info, warn};

use crate::{
    daemon_release, order, process, release,
    state::{
        Activation, Build, BuildId, Channel, Locked, Paths, Previous, Staged, State, Target,
        Upgrade, Waiting,
    },
    systemd::{self, Startup},
};

const LOCK_WAIT: Duration = Duration::from_secs(120);
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
/// At most one restart under running agent turns in this long, counted from
/// the last one (`State::upgraded`); interrupted turns resume after the
/// restart. An upgrade at a moment no turn runs neither waits for it nor
/// starts it again.
const COOLDOWN: u64 = 6 * 60 * 60;
/// How early a heal may end `COOLDOWN`: the hourly heal six hours after a
/// restart checks the clock seconds before the time that restart recorded.
const COOLDOWN_SLACK: u64 = 10 * 60;
/// Interrupted-migration marker written under `Paths::root` while a daemon
/// migration has not yet committed. While present (or unreadable), or while
/// `migration-progress.json` records `phase == "needs_recovery"`, automated
/// heal/update/stage/install stay paused so recovery is never mutated.
const MIGRATION_RECOVERY_MARKER: &str = ".bridge-install-in-progress-daemon";
const MIGRATION_PROGRESS_FILE: &str = "migration-progress.json";
const NEEDS_RECOVERY_PHASE: &str = "needs_recovery";
const PAUSED_MIGRATION_RECOVERY: &str = "paused: migration recovery pending";

fn migration_recovery_marker(paths: &Paths) -> PathBuf {
    paths.root.join(MIGRATION_RECOVERY_MARKER)
}

fn migration_progress_candidates(paths: &Paths) -> Vec<PathBuf> {
    migration_progress_candidates_with_env(
        paths,
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("XDG_STATE_HOME").as_deref(),
    )
}

fn migration_progress_candidates_with_env(
    paths: &Paths,
    env_home: Option<&OsStr>,
    xdg_state_home: Option<&OsStr>,
) -> Vec<PathBuf> {
    let slug = crate::flavor::current().slug;
    let mut candidates = Vec::new();
    if let Some(parent) = paths.root.parent() {
        candidates.push(parent.join(MIGRATION_PROGRESS_FILE));
    }
    let canonical = paths
        .home
        .join(".local/state")
        .join(slug)
        .join(MIGRATION_PROGRESS_FILE);
    if !candidates.contains(&canonical) {
        candidates.push(canonical);
    }
    if let Some(xdg) = xdg_state_home.filter(|v| !v.is_empty()) {
        let xdg_dir = PathBuf::from(xdg);
        let env_home_matches = env_home.is_some_and(|h| Path::new(h) == paths.home.as_path());
        if env_home_matches || xdg_dir.starts_with(&paths.home) {
            let xdg_path = xdg_dir.join(slug).join(MIGRATION_PROGRESS_FILE);
            if !candidates.contains(&xdg_path) {
                candidates.push(xdg_path);
            }
        }
    }
    candidates
}

fn progress_file_needs_recovery(path: &Path) -> bool {
    let raw = match fs_err::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("phase").and_then(|p| p.as_str()).map(str::to_owned))
        .is_some_and(|phase| phase == NEEDS_RECOVERY_PHASE)
}

fn migration_recovery_blockers(paths: &Paths) -> Vec<PathBuf> {
    let mut blockers = Vec::new();
    let marker = migration_recovery_marker(paths);
    let marker_present = match fs_err::symlink_metadata(&marker) {
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    };
    if marker_present {
        blockers.push(marker);
    }
    for path in migration_progress_candidates(paths) {
        if progress_file_needs_recovery(&path) {
            blockers.push(path);
        }
    }
    blockers
}

fn format_recovery_blockers(blockers: &[PathBuf]) -> String {
    blockers
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn migration_recovery_pending(paths: &Paths) -> bool {
    !migration_recovery_blockers(paths).is_empty()
}
/// How long an upgrade waits for a moment no agent turn runs on the daemon
/// before it restarts the daemon under them anyway, once `COOLDOWN` allows.
const BUSY_WAIT: Duration = Duration::from_secs(30 * 60);
const BUSY_POLL: Duration = Duration::from_secs(10);
#[cfg(all(test, unix))]
pub const EXECUTABLE: &str = "river-pilot-daemon";

/// Active daemon binary name for the current distribution flavor.
fn executable() -> &'static str {
    crate::flavor::current().daemon_name
}
/// The file in a signed daemon archive that names the build it holds.
pub const BUILD_ID: &str = "build-id";
/// The optional file in a signed daemon archive carrying its monotonic UTC
/// Unix epoch build timestamp (seconds).
pub const BUILD_TIMESTAMP: &str = "build-timestamp";

/// Effects outside the daemon directory: the channel's release and systemd.
pub trait Host {
    fn published(&self, channel: Channel) -> Result<daemon_release::Release>;
    /// The verified archive bytes of `release`.
    fn fetch(
        &self,
        release: &daemon_release::Release,
        downloads: &Path,
        progress: &mut dyn FnMut(u64),
    ) -> Result<Vec<u8>>;
    fn ensure_units(&self, paths: &Paths) -> Result<()>;
    fn restart_daemon(&self) -> Result<()>;
    /// Whether the daemon stays up through its startup window.
    fn observe_daemon(&self) -> Result<Startup>;
    /// The running daemon's `river-pilot-daemon status` report.
    fn daemon_status(&self, root: &Path) -> Result<serde_json::Value> {
        #[expect(
            clippy::disallowed_methods,
            reason = "run to completion: the installed river-pilot-daemon reads its status and starts nothing"
        )]
        let mut status = Command::new(root.join("current").join(executable()));
        status.arg("status");
        let output = process::output(status, CHECK_TIMEOUT).context("river-pilot-daemon status")?;
        let status: serde_json::Value = serde_json::from_slice(&output)?;
        ensure!(
            status["running"] == true,
            "river-pilot-daemon status: {}",
            status["detail"]
        );
        Ok(status)
    }
    /// Makes the running daemon hold back new agent turns until the returned
    /// hold is dropped, through its own `river-pilot-daemon drain`, which holds the
    /// drain while its connection, and this process, stay open. A daemon
    /// too old to drain is `Drained::Unsupported`, which heal upgrades as
    /// before; any other failure is an error.
    fn drain_daemon(&self, root: &Path) -> Result<Drained> {
        // In a process group of its own, which the hold kills and reaps.
        let mut drain = river_pilot_process::Grouped::new(root.join("current").join(executable()));
        drain
            .arg("drain")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut held = HeldDrain(
            drain
                .spawn_owned(river_pilot_process::Leftovers::Kill)
                .context("starting river-pilot-daemon drain")?,
        );
        let stdout = held
            .0
            .take_stdout()
            .context("river-pilot-daemon drain's output")?;
        let (answered, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(stdout).read_line(&mut line).map(|_| line);
            let _ = answered.send(read);
        });
        let line = answer
            .recv_timeout(CHECK_TIMEOUT)
            .context("river-pilot-daemon drain did not answer")??;
        if line.trim().is_empty() {
            // No answer: the drain failed, and there is nothing more to read.
            // Its process is ended and reaped, which a live one that closed
            // its output cannot hold up. An executable from before `drain`
            // has already exited with clap's usage error, status 2, which
            // the kill leaves as it was; anything else is a failure.
            let HeldDrain(drain) = held;
            drain.signaller().send(river_pilot_process::SIGKILL);
            let status = drain.reap().context("reaping river-pilot-daemon drain")?;
            ensure!(
                status.code() == Some(2),
                "river-pilot-daemon drain failed: {status}"
            );
            return Ok(Drained::Unsupported);
        }
        let answer: serde_json::Value =
            serde_json::from_str(line.trim()).context("river-pilot-daemon drain")?;
        if answer["draining"] == true {
            return Ok(Drained::Held(Box::new(held)));
        }
        // A daemon from before `drain` names it an unknown control command.
        ensure!(
            answer["error"]
                .as_str()
                .is_some_and(|error| error.contains("unknown control command")),
            "river-pilot-daemon drain: {answer}"
        );
        Ok(Drained::Unsupported)
    }
    /// Blocks heal for `duration` between two reads of the daemon's status.
    fn pause(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
    /// The monotonic clock the busy wait is measured on.
    fn clock(&self) -> Instant {
        Instant::now()
    }
    /// Whether the daemon's unit is active and running now.
    fn daemon_running(&self) -> Result<bool> {
        systemd::running()
    }
    /// The build the daemon's running process executes, read from the
    /// build directory its executable resolves to; none while it is down.
    fn daemon_build(&self) -> Result<Option<BuildId>> {
        Ok(systemd::main_executable()?.and_then(|executable| executable_build(&executable)))
    }
    /// Checks `archive` against its updater `signature`.
    fn verify(&self, archive: &[u8], signature: &str) -> Result<()> {
        release::verify(archive, signature)
    }
    /// Extracts `archive` into a temporary directory under `root`.
    fn unpack(&self, archive: &[u8], root: &Path, build: &BuildId) -> Result<PathBuf> {
        unpack(archive, root, build)
    }
    /// The verified installer published beside `build`.
    fn fetch_installer(&self, build: &Build, downloads: &Path) -> Result<Vec<u8>>;
    /// Whether this host has an authenticated `gh` CLI capable of reading the
    /// release repository (probed only when considering promotion of a legacy
    /// helper that lacks `supports direct-https`).
    fn allow_legacy_gh_installer(&self) -> bool {
        crate::release::gh_can_read_repository()
    }
}

pub struct System;

impl Host for System {
    fn published(&self, channel: Channel) -> Result<daemon_release::Release> {
        daemon_release::published(channel)
    }

    fn fetch(
        &self,
        release: &daemon_release::Release,
        downloads: &Path,
        progress: &mut dyn FnMut(u64),
    ) -> Result<Vec<u8>> {
        daemon_release::download(release, downloads, progress)
    }

    fn fetch_installer(&self, build: &Build, downloads: &Path) -> Result<Vec<u8>> {
        daemon_release::download_installer(build, downloads)
    }

    fn ensure_units(&self, paths: &Paths) -> Result<()> {
        systemd::ensure(paths, &installer()?)
    }

    fn restart_daemon(&self) -> Result<()> {
        systemd::restart_daemon()
    }

    fn observe_daemon(&self) -> Result<Startup> {
        systemd::observe(systemd::STARTUP_WINDOW)
    }
}

/// Installs the channel's current daemon build, its `systemd --user` unit,
/// and the hourly heal timer, then (re)starts the daemon.
/// A drain heal holds on the running daemon (`Host::drain_daemon`); the
/// drain ends when it is dropped.
pub type DrainHold = Box<dyn std::any::Any>;

/// What heal's drain of the running daemon got (`Host::drain_daemon`).
pub enum Drained {
    /// The daemon drains while this lives.
    Held(DrainHold),
    /// The daemon is too old to drain: heal upgrades it as before.
    Unsupported,
}

/// A running `river-pilot-daemon drain`, which holds the drain while it runs:
/// its group is killed and reaped when it drops (`river_pilot_process::Owned`),
/// and so the drain ends.
struct HeldDrain(river_pilot_process::Owned);

pub fn install(paths: &Paths, host: &dyn Host, channel: Channel) -> Result<Build> {
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let blockers = migration_recovery_blockers(paths);
    if !blockers.is_empty() {
        let paths_list = format_recovery_blockers(&blockers);
        warn!(
            blockers = %paths_list,
            reason = PAUSED_MIGRATION_RECOVERY,
            "skipping river-pilot-daemon install while migration recovery is pending"
        );
        bail!("{PAUSED_MIGRATION_RECOVERY}; remove {paths_list} once recovery is complete");
    }
    let mut state = locked.load()?;
    state.channel = Some(channel);
    state.disabled = false;
    locked.save(&state)?;
    let mut downloading = false;
    update(paths, host, &locked, &mut state, true, &mut |received| {
        downloading = true;
        eprint!(
            "\rDownloading river-pilot-daemon… {:.1} MB",
            received as f64 / 1e6
        );
    })?;
    if downloading {
        eprintln!();
    }
    host.ensure_units(paths)?;
    restart(paths, host, &locked, &mut state)?;
    state
        .installed
        .clone()
        .context("river-pilot-daemon was not installed")
}

/// The hourly repair loop: restore the units, finish an interrupted
/// activation, replace a daemon that no longer runs, and move a running one
/// to the channel's newer build. An upgrade first waits, without the lock,
/// up to `BUSY_WAIT` for the daemon's running agent turns to end.
pub fn heal(paths: &Paths, host: &dyn Host) -> Result<()> {
    let deadline = host.clock() + BUSY_WAIT;
    let mut units = Units::Ensure;
    let mut drain_failed = false;
    loop {
        match heal_once(paths, host, deadline, units)? {
            Healed::Done => return Ok(()),
            Healed::Busy => wait_for_turns(paths, host, deadline),
            Healed::DrainFailed(error) => {
                if drain_failed {
                    debug!(
                        error,
                        "draining river-pilot-daemon failed again; the upgrade waits"
                    );
                } else {
                    warn!(
                        error,
                        "draining river-pilot-daemon failed; the upgrade waits and tries again"
                    );
                }
                drain_failed = true;
                host.pause(BUSY_POLL.min(deadline.saturating_duration_since(host.clock())));
            }
        }
        units = Units::Ensured;
    }
}

/// Whether this heal still writes the units. A retry after the busy wait
/// does not: a promotion in the first pass replaced this installer, so its
/// `current_exe` no longer names a file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Units {
    Ensure,
    Ensured,
}

#[derive(Debug, PartialEq, Eq)]
enum Healed {
    Done,
    /// An upgrade is ready but agent turns run on the daemon.
    Busy,
    /// An upgrade is ready but draining a daemon that can drain failed, so
    /// a turn may start under the restart: heal tries again after a poll.
    DrainFailed(String),
}

fn heal_once(paths: &Paths, host: &dyn Host, deadline: Instant, units: Units) -> Result<Healed> {
    let Some(locked) = Locked::acquire(paths, Duration::ZERO)? else {
        info!("another installer operation is running");
        return Ok(Healed::Done);
    };
    let blockers = migration_recovery_blockers(paths);
    if !blockers.is_empty() {
        let paths_list = format_recovery_blockers(&blockers);
        warn!(
            blockers = %paths_list,
            reason = PAUSED_MIGRATION_RECOVERY,
            "skipping river-pilot-daemon heal while migration recovery is pending"
        );
        return Ok(Healed::Done);
    }
    let mut state = locked.load()?;
    if state.disabled {
        info!("river-pilot-daemon updates are disabled");
        return Ok(Healed::Done);
    }
    if units == Units::Ensure {
        host.ensure_units(paths)?;
    }
    settle(paths, host, &locked, &mut state)?;
    if runs(&paths.daemon_root(), &state) && host.daemon_running()? {
        return upgrade(paths, host, &locked, &mut state, deadline);
    }
    update(paths, host, &locked, &mut state, false, &mut |_| {})?;
    if state.activation.is_some() {
        count_a_restart_under_turns(paths, host, &locked, &mut state)?;
        restart(paths, host, &locked, &mut state)?;
    }
    Ok(Healed::Done)
}

/// Polls the daemon until no agent turn runs on it, it stops running, or
/// `deadline` passes.
fn wait_for_turns(paths: &Paths, host: &dyn Host, deadline: Instant) {
    let root = paths.daemon_root();
    let mut logged = false;
    loop {
        let left = deadline.saturating_duration_since(host.clock());
        if left.is_zero() {
            warn!(
                bound = BUSY_WAIT.as_secs(),
                "agent turns still run on river-pilot-daemon after the busy wait; it restarts under them unless it did so in the last six hours"
            );
            return;
        }
        match host
            .daemon_status(&root)
            .map(|status| running_turns(&status))
        {
            Ok(0) => {
                info!("no agent turn runs on river-pilot-daemon; upgrading it");
                return;
            }
            Ok(running) if !logged => {
                logged = true;
                info!(
                    running,
                    left = left.as_secs(),
                    "river-pilot-daemon upgrade waits for running agent turns to end"
                );
            }
            Ok(running) => debug!(
                running,
                left = left.as_secs(),
                "river-pilot-daemon upgrade waits for running agent turns to end"
            ),
            Err(error) if !host.daemon_running().unwrap_or(false) => {
                warn!(
                    error = format!("{error:#}"),
                    "river-pilot-daemon stopped running while the upgrade waited for agent turns; repairing it"
                );
                return;
            }
            Err(error) => warn!(
                error = format!("{error:#}"),
                left = left.as_secs(),
                "river-pilot-daemon status failed while the upgrade waits for running agent turns"
            ),
        }
        host.pause(BUSY_POLL.min(deadline.saturating_duration_since(host.clock())));
    }
}

/// The agent turns this daemon runs. A daemon that reports no `turns`
/// counts its peers' running replicas too; one that reports neither, none.
fn running_turns(status: &serde_json::Value) -> u64 {
    let threads = &status["threads"];
    threads["turns"]
        .as_u64()
        .or_else(|| threads["running"].as_u64())
        .unwrap_or(0)
}

/// The clients and peers connected to the daemon, with the link level each
/// speaks; none from a daemon too old to report them.
fn clients(status: &serde_json::Value) -> Vec<(String, u64)> {
    let clients = status["clients"].as_array().into_iter().flatten();
    let named = |client: &serde_json::Value| {
        let name = client["name"].as_str().unwrap_or("a client").to_owned();
        (name, client["linkLevel"].as_u64().unwrap_or(0))
    };
    clients.map(named).collect()
}

/// Stages `build` from a signed `archive` beside `current`, never activating
/// it. Other builds go first except a running activation's rollback, so a
/// newer stage replaces the staged one. A failure is the state's `error`.
pub fn stage(
    paths: &Paths,
    host: &dyn Host,
    build: &Build,
    archive: &[u8],
    signature: &str,
) -> Result<Staged> {
    let locked = Locked::require(paths, LOCK_WAIT)?;
    let blockers = migration_recovery_blockers(paths);
    if !blockers.is_empty() {
        let paths_list = format_recovery_blockers(&blockers);
        warn!(
            blockers = %paths_list,
            reason = PAUSED_MIGRATION_RECOVERY,
            "skipping river-pilot-daemon stage while migration recovery is pending"
        );
        bail!("{PAUSED_MIGRATION_RECOVERY}; remove {paths_list} once recovery is complete");
    }
    let state = &mut locked.load()?;
    let verify = || host.verify(archive, signature);
    place(paths, host, &locked, state, build, None, archive, &verify)
}

#[expect(
    clippy::too_many_arguments,
    reason = "daemon staging verifies build identity, optional build timestamp, and archive under the held lock"
)]
fn place(
    paths: &Paths,
    host: &dyn Host,
    locked: &Locked,
    state: &mut State,
    build: &Build,
    release_timestamp: Option<u64>,
    archive: &[u8],
    verify: &dyn Fn() -> Result<()>,
) -> Result<Staged> {
    let root = paths.daemon_root();
    let current = current_build(&root);
    let current_ts = current_timestamp(&root);
    let present = |staged: &Staged| {
        let Some(directory) = staged.directory.as_deref() else {
            return false;
        };
        if !root.join(directory).join(executable()).is_file() {
            return false;
        }
        staged_matches_current_and_release(
            &root,
            directory,
            &build.id,
            release_timestamp,
            current.as_ref(),
            current_ts,
        )
    };
    if let Some(staged) = state
        .staged
        .as_mut()
        .filter(|staged| staged.build.id == build.id && present(staged))
    {
        staged.build = build.clone();
        let staged = staged.clone();
        state.error = None;
        locked.save(state)?;
        return Ok(staged);
    }
    let wanted = &build.id;
    let placed = (|| {
        if let Some(current) = &current {
            ensure!(
                *current != *wanted,
                "river-pilot-daemon {wanted} is already installed"
            );
            let older = order::is_daemon_older(
                order::BuildRef::new(current, current_ts),
                order::BuildRef::new(wanted, release_timestamp),
            );
            ensure!(
                !older,
                "river-pilot-daemon {wanted} is older than the installed {current}"
            );
        }
        verify().with_context(|| format!("Verifying river-pilot-daemon {wanted}"))?;
        let carried = archive_build_id(archive)?;
        ensure!(
            carried == *wanted,
            "the archive holds river-pilot-daemon {carried}, not {wanted}"
        );
        let archive_ts = archive_build_timestamp(archive);
        if let Some(expected_ts) = release_timestamp {
            match archive_ts {
                Some(carried_ts) => ensure!(
                    carried_ts == expected_ts,
                    "the archive carries build timestamp {carried_ts}, not {expected_ts}"
                ),
                None => bail!("the archive carries no build timestamp, expected {expected_ts}"),
            }
        }
        if let Some(current) = &current {
            let older = order::is_daemon_older(
                order::BuildRef::new(current, current_ts),
                order::BuildRef::new(wanted, archive_ts),
            );
            ensure!(
                !older,
                "river-pilot-daemon {wanted} is older than the installed {current}"
            );
        }
        fs_err::create_dir_all(&root)?;
        if state.staged.take().is_some() {
            locked.save(state)?;
        }
        clear(&root, state)?;
        let unpacked = host.unpack(archive, &root, &build.id)?;
        #[cfg(unix)]
        {
            for entry in fs_err::read_dir(&unpacked)? {
                fs_err::File::open(entry?.path())?.sync_all()?;
            }
            fs_err::File::open(&unpacked)?.sync_all()?;
        }
        #[cfg(windows)]
        {
            for entry in fs_err::read_dir(&unpacked)? {
                let path = entry?.path();
                if path.is_file() {
                    fs_err::OpenOptions::new()
                        .write(true)
                        .open(&path)?
                        .sync_all()?;
                }
            }
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "run to completion: a staged river-pilot-daemon reads its link level (`swap-check --level`) and starts nothing"
        )]
        let mut check = Command::new(unpacked.join(executable()));
        check.args(["swap-check", "--level"]);
        process::output(check, CHECK_TIMEOUT).context("river-pilot-daemon swap-check --level")?;
        let home = vacant(&root, wanted);
        fs_err::rename(&unpacked, &home)?;
        #[cfg(unix)]
        fs_err::File::open(&root)?.sync_all()?;
        let name = home.file_name().and_then(OsStr::to_str);
        Ok(name.unwrap_or_default().to_owned())
    })();
    let directory = match placed {
        Ok(directory) => directory,
        Err(mut error) => {
            let _ = fs_err::remove_dir_all(root.join(format!(".{}.tmp", build.id)));
            let mut io = error
                .chain()
                .filter_map(|c| c.downcast_ref::<std::io::Error>());
            if io.any(|io| io.kind() == std::io::ErrorKind::StorageFull) {
                error = error.context("no space left on the daemon's disk");
            }
            let message = format!("Staging river-pilot-daemon {}: {error:#}", build.id);
            error!(%message, "river-pilot-daemon stage declined");
            state.error = Some(message);
            locked.save(state)?;
            return Err(error);
        }
    };
    let staged = Staged {
        build: build.clone(),
        notes: None,
        directory: Some(directory.clone()),
        over: None,
    };
    state.staged = Some(staged.clone());
    state.error = None;
    if let Err(error) = locked.save(state) {
        let _ = fs_err::remove_dir_all(root.join(&directory));
        return Err(error);
    }
    info!(%build, %directory, "river-pilot-daemon staged");
    Ok(staged)
}

/// Finishes an interrupted activation: drops one that never moved
/// `current`, watches one whose build the daemon already runs, and restarts
/// into any other, rolling back if it fails.
fn settle(paths: &Paths, host: &dyn Host, locked: &Locked, state: &mut State) -> Result<()> {
    let pointed =
        current_directory(&paths.daemon_root()).and_then(|name| build_of(OsStr::new(&name)));
    if let Some(activation) = state
        .activation
        .take_if(|activation| pointed != Some(activation.to.id.clone()))
    {
        info!(build = %activation.to, "an interrupted river-pilot-daemon update never moved current; dropping it");
        state.installed = activation.from.map(|from| from.build);
        locked.save(state)?;
    }
    let Some(activation) = &state.activation else {
        return Ok(());
    };
    if host.daemon_build()?.as_ref() == Some(&activation.to.id) {
        info!(build = %activation.to, "river-pilot-daemon already runs an interrupted update's build; watching it instead of restarting it");
        return observe(paths, host, locked, state);
    }
    info!("finishing an interrupted river-pilot-daemon update");
    count_a_restart_under_turns(paths, host, locked, state)?;
    restart(paths, host, locked, state)
}

/// Before a restart that did not wait for a moment no turn runs (finishing
/// an interrupted update, repairing the daemon): if a turn runs on it, or
/// it runs and its status cannot be read, the restart is one under running
/// turns, and starts `COOLDOWN`'s clock, saved before the restart.
fn count_a_restart_under_turns(
    paths: &Paths,
    host: &dyn Host,
    locked: &Locked,
    state: &mut State,
) -> Result<()> {
    let under_turns = match host.daemon_status(&paths.daemon_root()) {
        Ok(status) => running_turns(&status) > 0,
        Err(_) => host.daemon_running().unwrap_or(false),
    };
    if under_turns {
        state.upgraded = Some(crate::state::now());
        locked.save(state)?;
    }
    Ok(())
}

/// Moves a running daemon to its channel's newer build: stages it, then
/// activates it at a moment no agent turn runs on the daemon. At `deadline`,
/// with turns still running, it restarts the daemon under them only if the
/// last restart under running turns was `COOLDOWN` ago or more, and
/// otherwise holds the staged build until a later heal. `state.upgrade`
/// records why it has not moved yet.
fn upgrade(
    paths: &Paths,
    host: &dyn Host,
    locked: &Locked,
    state: &mut State,
    deadline: Instant,
) -> Result<Healed> {
    let root = paths.daemon_root();
    if let Some(running) = state.promote.clone()
        && current_build(&root).as_ref() == Some(&running.id)
    {
        promote_quietly(paths, host, locked, state, &running);
    }
    let release = match host.published(state.channel.unwrap_or_default()) {
        Ok(release) => release,
        Err(error)
            if error.downcast_ref::<crate::release::AccessError>()
                == Some(&crate::release::AccessError::RateLimited) =>
        {
            debug!(
                error = format!("{error:#}"),
                "GitHub rate limit reached during daemon upgrade check; skipping quietly until next pass"
            );
            return Ok(Healed::Done);
        }
        Err(error) => return Err(error),
    };
    let id = release.build.id.clone();
    let now = crate::state::now();
    let current = current_build(&root);
    let current_ts = current_timestamp(&root);
    let newer = current.as_ref().is_none_or(|current| {
        order::is_daemon_newer(
            order::BuildRef::new(current, current_ts),
            order::BuildRef::new(&id, release.build_timestamp),
        )
    });
    let blocked = if !newer {
        Some(Waiting::Current)
    } else if state.rejected.contains(&id) {
        Some(Waiting::Rejected)
    } else if restorable(&root, state).is_none() {
        Some(Waiting::Unrestorable)
    } else {
        None
    };
    if let Some(waiting) = blocked {
        return wait(locked, state, id, waiting, now, None);
    }
    let staged = |state: &State| {
        let staged = state
            .staged
            .clone()
            .filter(|staged| staged.build.id == id)?;
        let directory = staged.directory?;
        let present = root.join(&directory).join(executable()).is_file();
        if !present {
            return None;
        }
        staged_matches_current_and_release(
            &root,
            &directory,
            &id,
            release.build_timestamp,
            current.as_ref(),
            current_ts,
        )
        .then_some((staged.build, directory))
    };
    // If a previously staged copy of `id` on disk carries a stored timestamp
    // strictly older than the currently running daemon (for example after an
    // SSH upload installed a newer same-day build while the channel metadata
    // omitted its timestamp), forget the stale stage and stay on current.
    if let Some(cached) = state.staged.as_ref().filter(|staged| staged.build.id == id)
        && let Some(directory) = cached.directory.as_deref()
        && let Some(cur) = current.as_ref()
    {
        let stored_ts = staged_timestamp(&root, directory);
        if order::is_daemon_older(
            order::BuildRef::new(cur, current_ts),
            order::BuildRef::new(&id, stored_ts),
        ) {
            state.staged = None;
            return wait(locked, state, id, Waiting::Current, now, None);
        }
    }
    if staged(state).is_none() {
        let archive = match host.fetch(&release, &paths.downloads(), &mut |_| {}) {
            Ok(archive) => archive,
            Err(error)
                if error.downcast_ref::<crate::release::AccessError>()
                    == Some(&crate::release::AccessError::RateLimited) =>
            {
                debug!(
                    error = format!("{error:#}"),
                    "GitHub rate limit reached while fetching daemon archive; skipping quietly until next pass"
                );
                return Ok(Healed::Done);
            }
            Err(error) => return Err(error),
        };
        let placed = place(
            paths,
            host,
            locked,
            state,
            &release.build,
            release.build_timestamp,
            &archive,
            &|| Ok(()),
        );
        if let Err(error) = placed {
            info!(
                error = format!("{error:#}"),
                "the published river-pilot-daemon was not staged"
            );
            return Ok(Healed::Done);
        }
    }
    let (build, directory) = staged(state).context("the staged river-pilot-daemon is gone")?;
    let probe = link_level(&root.join(&directory).join(executable()));
    let published = u64::from(release.link_level.unwrap_or(0));
    let Some(&level) = probe.as_ref().ok().filter(|level| **level <= published) else {
        info!(
            ?probe,
            published, "the staged daemon's link level holds the upgrade"
        );
        return wait(locked, state, id, Waiting::LinkLevel, now, None);
    };
    let status = host.daemon_status(&root);
    let held_by = match &status {
        Ok(status) => clients(status)
            .into_iter()
            .find(|(_, speaks)| *speaks < level),
        Err(error) => Some((format!("{error:#}"), 0)),
    };
    if let Some((name, _)) = held_by {
        info!(%name, "a connected client older than the new daemon holds the upgrade");
        wait(locked, state, id.clone(), Waiting::LinkLevel, now, None)?;
        if let Some(upgrade) = state.upgrade.as_mut() {
            upgrade.held_by = Some(name);
        }
        locked.save(state)?;
        return Ok(Healed::Done);
    }
    let busy = status.is_ok_and(|status| running_turns(&status) > 0);
    if busy && host.clock() < deadline {
        return Ok(Healed::Busy);
    }
    // Past the busy wait with turns running: a restart would interrupt
    // them, which `COOLDOWN` allows only so often.
    let until = state.upgraded.map(|at| at + COOLDOWN);
    let cooling = until.is_some_and(|until| now + COOLDOWN_SLACK < until);
    if busy && cooling {
        return wait(locked, state, id, Waiting::Cooldown, now, until);
    }
    // Heal waited for turns without draining, so new ones started as usual
    // meanwhile. Now it drains, so none starts before the restart: once that
    // read found no turn, a turn that started before the drain is the only
    // one left to wait for; at the deadline (`busy`), the restart interrupts
    // what runs, and the next launch resumes it. A daemon too old to drain
    // is upgraded as before.
    let drained = match host.drain_daemon(&root) {
        Ok(Drained::Held(hold)) => Some(hold),
        Ok(Drained::Unsupported) => None,
        // A drain that failed on a daemon that can drain may let a turn
        // start under the restart: before the deadline heal tries again.
        Err(error) if host.clock() < deadline => {
            return Ok(Healed::DrainFailed(format!("{error:#}")));
        }
        Err(_) => None,
    };
    let mut under_turns = busy;
    if !busy {
        // The read that found no turn came before the drain, or before the
        // restart for a daemon that was not drained: a turn may have started
        // since. A status read that fails here may hide one.
        let started = host
            .daemon_status(&root)
            .map_or(true, |status| running_turns(&status) > 0);
        // Drained, heal waits for it before the deadline, as for any turn.
        if drained.is_some() && started && host.clock() < deadline {
            drop(drained);
            return Ok(Healed::Busy);
        }
        if started && cooling {
            drop(drained);
            return wait(locked, state, id, Waiting::Cooldown, now, until);
        }
        under_turns = started;
    }
    state.upgrade = None;
    // A restart under running turns starts the clock, saved with the
    // activation (`flip`) before the restart, so a heal cut short in it
    // still counts it; one at a moment no turn runs leaves it alone.
    if under_turns {
        state.upgraded = Some(crate::state::now());
    }
    let previous = restorable(&root, state);
    let to = OsStr::new(&directory);
    let restarted = flip(&root, locked, state, &build, to, previous)
        .and_then(|()| restart(paths, host, locked, state));
    // The restart ended the drain with the daemon; a failed one ends it here.
    drop(drained);
    restarted?;
    if state.promote.as_ref() == Some(&build) && current_build(&root) == Some(build.id.clone()) {
        promote_quietly(paths, host, locked, state, &build);
    }
    Ok(Healed::Done)
}

/// Promotes `build`'s installer, keeping this one when that fails; the next
/// heal on the same build tries again.
fn promote_quietly(
    paths: &Paths,
    host: &dyn Host,
    locked: &Locked,
    state: &mut State,
    build: &Build,
) {
    if let Err(error) = promote_installer(paths, host, locked, state, build) {
        warn!(
            error = format!("{error:#}"),
            "kept this river-pilot-installer"
        );
    }
}

/// Replaces `Paths::installer` with the installer published beside `build`,
/// once that build's daemon stayed up. The candidate first runs `--version`
/// and `status --daemon` against a copy of this host's state, so one that
/// cannot read the state never takes the timer's path. There is no rollback:
/// a broken installer is replaced by hand with `install --daemon`.
fn promote_installer(
    paths: &Paths,
    host: &dyn Host,
    locked: &Locked,
    state: &mut State,
    build: &Build,
) -> Result<()> {
    if state.installer.as_ref() == Some(&build.id) {
        state.promote = None;
        return locked.save(state);
    }
    let bytes = host.fetch_installer(build, &paths.downloads())?;
    let target = paths.installer();
    let candidate = target.with_file_name(format!(".river-pilot-installer.{}.new", build.id));
    let promoted = write_executable(&candidate, &bytes)
        .and_then(|()| {
            check_installer(&candidate, paths, state, || {
                host.allow_legacy_gh_installer()
            })
        })
        .and_then(|()| Ok(fs_err::rename(&candidate, &target)?))
        .and_then(|()| sync_parent_dir(&target));
    if promoted.is_err() {
        let _ = fs_err::remove_file(&candidate);
    }
    promoted.with_context(|| format!("Promoting river-pilot-installer {}", build.id))?;
    info!(build = %build.id, installer = %target.display(), "promoted river-pilot-installer");
    state.installer = Some(build.id.clone());
    state.promote = None;
    locked.save(state)
}

fn sync_parent_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs_err::File::open(path.parent().context("no parent")?)?.sync_all()?;
    #[cfg(windows)]
    let _ = path;
    Ok(())
}

fn write_executable(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut file = fs_err::File::create(path)?;
    file.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    }
    file.sync_all()?;
    Ok(())
}

/// Runs `candidate` against a copy of `state` in a scratch home, and checks
/// it reports the installed build it read and left the state in place. Probes
/// `supports direct-https` first, consulting `allow_legacy_gh()` only when the
/// candidate is a pre-change helper so a same-day rollback never replaces an
/// HTTPS-capable helper on a host where `gh` is absent or unauthenticated.
fn check_installer(
    candidate: &Path,
    paths: &Paths,
    state: &State,
    allow_legacy_gh: impl FnOnce() -> bool,
) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: a staged river-pilot-installer proves it runs (`--version`) and starts nothing"
    )]
    let mut version = Command::new(candidate);
    version.arg("--version");
    let version =
        process::output(version, CHECK_TIMEOUT).context("river-pilot-installer --version")?;
    ensure!(
        !version.trim_ascii().is_empty(),
        "river-pilot-installer --version printed nothing"
    );
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: a staged river-pilot-installer proves it supports direct HTTPS"
    )]
    let mut supports = Command::new(candidate);
    supports.args(["supports", "direct-https"]);
    if process::output(supports, CHECK_TIMEOUT).is_err() && !allow_legacy_gh() {
        bail!(
            "candidate river-pilot-installer does not support direct HTTPS updates and gh is not authenticated for this repository"
        );
    }
    let home = paths
        .downloads()
        .join(format!("check-{}", std::process::id()));
    let scratch = Paths::new(home.clone());
    crate::state::write_json(&scratch.state(), state)?;
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: a staged river-pilot-installer proves it reads the installed state, starting nothing"
    )]
    let mut status = Command::new(candidate);
    status.args(["status", "--daemon"]).env("HOME", &home);
    let reported = process::output(status, CHECK_TIMEOUT);
    let kept = scratch.state().is_file();
    let _ = fs_err::remove_dir_all(&home);
    let reported: serde_json::Value =
        serde_json::from_slice(&reported.context("river-pilot-installer status --daemon")?)?;
    ensure!(
        kept,
        "river-pilot-installer status --daemon moved the state aside"
    );
    ensure!(
        reported["installed"] == serde_json::json!(state.installed),
        "river-pilot-installer status --daemon read {}",
        reported["installed"]
    );
    Ok(())
}

fn wait(
    locked: &Locked,
    state: &mut State,
    build: BuildId,
    waiting: Waiting,
    checked: u64,
    until: Option<u64>,
) -> Result<Healed> {
    info!(%build, ?waiting, until, "river-pilot-daemon upgrade waits");
    state.upgrade = Some(Upgrade {
        build,
        waiting,
        checked,
        until,
        held_by: None,
    });
    locked.save(state)?;
    Ok(Healed::Done)
}

fn link_level(executable: &Path) -> Result<u64> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: a river-pilot-daemon build reads its link level (`swap-check --level`) and starts nothing"
    )]
    let mut command = Command::new(executable);
    command.args(["swap-check", "--level"]);
    let output = process::output(command, CHECK_TIMEOUT)?;
    let level: serde_json::Value = serde_json::from_slice(&output)?;
    level["linkLevel"]
        .as_u64()
        .context("swap-check --level printed no linkLevel")
}

/// The build `current` runs, by name or by a hand-named directory's `build-id`.
fn current_build(root: &Path) -> Option<BuildId> {
    let name = current_directory(root)?;
    build_of(OsStr::new(&name)).or_else(|| {
        let carried = fs_err::read_to_string(root.join(&name).join(BUILD_ID)).ok()?;
        BuildId::parse(carried.trim()).ok()
    })
}

/// The monotonic UTC Unix epoch build timestamp of `current`, read from its
/// `build-timestamp` file; `None` for older installed daemons without one.
fn current_timestamp(root: &Path) -> Option<u64> {
    let name = current_directory(root)?;
    staged_timestamp(root, &name)
}

fn staged_timestamp(root: &Path, directory: &str) -> Option<u64> {
    let raw = fs_err::read_to_string(root.join(directory).join(BUILD_TIMESTAMP)).ok()?;
    parse_positive_timestamp(&raw)
}

/// Whether a cached staged daemon directory is still eligible for reuse against
/// the currently installed daemon and any release timestamp advertised by the
/// channel.
fn staged_matches_current_and_release(
    root: &Path,
    directory: &str,
    wanted: &BuildId,
    release_timestamp: Option<u64>,
    current: Option<&BuildId>,
    current_ts: Option<u64>,
) -> bool {
    let stored_ts = staged_timestamp(root, directory);
    if let Some(expected_ts) = release_timestamp
        && stored_ts != Some(expected_ts)
    {
        return false;
    }
    if let Some(current) = current {
        if current == wanted {
            return false;
        }
        if order::is_daemon_older(
            order::BuildRef::new(current, current_ts),
            order::BuildRef::new(wanted, stored_ts),
        ) {
            return false;
        }
    }
    true
}

fn parse_positive_timestamp(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok().filter(|&ts| ts > 0)
}

/// Whether `current` runs a build that has not been rejected; a directory
/// a client named counts when it runs.
fn runs(root: &Path, state: &State) -> bool {
    let name = current_directory(root);
    let rejected = name.and_then(|name| build_of(OsStr::new(&name)));
    !rejected.is_some_and(|id| state.rejected.contains(&id)) && check(&root.join("current")).is_ok()
}

/// What `current` runs now, as the build an activation restores.
fn restorable(root: &Path, state: &State) -> Option<Previous> {
    let directory = current_directory(root).filter(|_| runs(root, state))?;
    let id = current_build(root);
    let recorded = state
        .installed
        .clone()
        .filter(|build| id.as_ref().is_none_or(|id| &build.id == id));
    let channel = state.channel.unwrap_or_default();
    let build = recorded.or_else(|| Some(Build { id: id?, channel }))?;
    Some(Previous { build, directory })
}

/// Removes temporary and build directories but `current` and the rollback.
fn clear(root: &Path, state: &State) -> Result<()> {
    let keep = [
        current_directory(root),
        state
            .activation
            .as_ref()
            .and_then(|activation| Some(activation.from.as_ref()?.directory.clone())),
    ];
    for entry in fs_err::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(text) = name.to_str() else { continue };
        let temporary =
            text.starts_with('.') && text.ends_with(".tmp") && entry.file_type()?.is_dir();
        if (temporary || build_of(&name).is_some()) && !keep.contains(&Some(text.to_owned())) {
            fs_err::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Reads `state.json` without renaming a corrupt file aside (used by
/// `status()` while migration recovery is pending so inspection is strictly
/// read-only).
fn read_state_readonly(paths: &Paths) -> State {
    fs_err::read_to_string(paths.state())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The daemon's builds and health as one JSON object.
pub fn status(paths: &Paths, host: &dyn Host) -> Result<serde_json::Value> {
    let paused = migration_recovery_pending(paths);
    let state = if paused {
        read_state_readonly(paths)
    } else {
        crate::state::read(paths)?
    };
    let root = paths.daemon_root();
    let runs =
        !paused && current_directory(&root).is_some() && check(&root.join("current")).is_ok();
    let reason = if paused {
        Some(PAUSED_MIGRATION_RECOVERY.to_owned())
    } else {
        state.error
    };
    let healthy = !paused && state.activation.is_none() && runs && host.daemon_running()?;
    Ok(serde_json::json!({
        "installed": state.installed,
        "staged": state.staged,
        "activating": state.activation,
        "healthy": healthy,
        "rolled_back": state.rolled_back,
        "rejected": state.rejected,
        "reason": reason,
        "paused": paused,
        "current": current_build(&root),
        "frozen": state.disabled,
        "upgrade": state.upgrade,
        "next_upgrade": state.upgraded.map(|at| at + COOLDOWN),
    }))
}

/// The installer the heal timer runs: whichever one performed the install.
pub fn installer() -> Result<PathBuf> {
    std::env::current_exe().context("Locating this installer")
}

/// Restarts the daemon and keeps the activated build only once it stays up
/// through its startup window; otherwise restores the build it replaced.
fn restart(paths: &Paths, host: &dyn Host, locked: &Locked, state: &mut State) -> Result<()> {
    host.restart_daemon()?;
    observe(paths, host, locked, state)
}

/// Settles the activation on how the daemon fares through its startup
/// window: promotes the build when it stays up, and rolls it back when not.
fn observe(paths: &Paths, host: &dyn Host, locked: &Locked, state: &mut State) -> Result<()> {
    let startup = host.observe_daemon()?;
    let activation = state.activation.take();
    match (startup, activation) {
        (Startup::Running, activation) => {
            if let Some(activation) = activation {
                state.promote = Some(activation.to);
            }
            locked.save(state)
        }
        (Startup::Failed(reason), None) => {
            bail!("river-pilot-daemon {reason} after a restart")
        }
        (Startup::Failed(reason), Some(activation)) => {
            rollback(paths, host, locked, state, activation, &reason)
        }
    }
}

/// Points `current` back at the build `activation` replaced, restarts into
/// it, and refuses to install the failed build automatically again.
fn rollback(
    paths: &Paths,
    host: &dyn Host,
    locked: &Locked,
    state: &mut State,
    activation: Activation,
    reason: &str,
) -> Result<()> {
    let root = paths.daemon_root();
    if !state.rejected.contains(&activation.to.id) {
        state.rejected.push(activation.to.id.clone());
    }
    state.rolled_back = Some(activation.to.id.clone());
    let message = match &activation.from {
        Some(from) => {
            point(&root, OsStr::new(&from.directory))?;
            state.installed = Some(from.build.clone());
            format!(
                "river-pilot-daemon {} {reason}; restored {}",
                activation.to.id, from.build.id
            )
        }
        None => format!(
            "river-pilot-daemon {} {reason}, and no earlier build is installed; run `river-pilot-installer install --daemon` once a fixed build is published",
            activation.to.id
        ),
    };
    error!(%message, "river-pilot-daemon update rolled back");
    state.error = Some(message.clone());
    state.staged = None;
    locked.save(state)?;
    let Some(from) = &activation.from else {
        bail!("{message}");
    };
    host.restart_daemon()
        .with_context(|| format!("{message}; restarting {}", from.build.id))?;
    prune(&root, &[Some(OsStr::new(&from.directory))])?;
    match host.observe_daemon()? {
        Startup::Running => bail!("{message}"),
        Startup::Failed(reason) => bail!("{message}, which {reason} too"),
    }
}

/// Moves to the channel's published build unless that build is already
/// current and runs. `force` retries a build that failed its health check.
fn update(
    paths: &Paths,
    host: &dyn Host,
    locked: &Locked,
    state: &mut State,
    force: bool,
    progress: &mut dyn FnMut(u64),
) -> Result<()> {
    let blockers = migration_recovery_blockers(paths);
    if !blockers.is_empty() {
        let paths_list = format_recovery_blockers(&blockers);
        warn!(
            blockers = %paths_list,
            reason = PAUSED_MIGRATION_RECOVERY,
            "skipping river-pilot-daemon update while migration recovery is pending"
        );
        if force {
            bail!("{PAUSED_MIGRATION_RECOVERY}; remove {paths_list} once recovery is complete");
        }
        return Ok(());
    }
    let root = paths.daemon_root();
    let release = host.published(state.channel.unwrap_or_default())?;
    let published = release.build.clone();
    let installed = current_directory(&root)
        .and_then(|directory| Some((build_of(OsStr::new(&directory))?, directory)))
        .filter(|(build, _)| {
            !state.rejected.contains(build)
                && check(&root.join("current"))
                    .inspect_err(|error| {
                        error!(error = format!("{error:#}"), %build, "the installed river-pilot-daemon does not run")
                    })
                    .is_ok()
        });
    if installed.as_ref().map(|(build, _)| build) == Some(&published.id) {
        info!(build = %published, "river-pilot-daemon is current");
        if state.installed.as_ref() != Some(&published) {
            state.installed = Some(published);
            locked.save(state)?;
        }
        return Ok(());
    }
    if !force && state.rejected.contains(&published.id) {
        ensure!(
            installed.is_some(),
            "river-pilot-daemon {published} failed its health check and no earlier build runs; run `river-pilot-installer install --daemon` to retry it"
        );
        info!(build = %published, "skipping a build that failed its health check");
        return Ok(());
    }
    let previous = installed.map(|(id, directory)| Previous {
        build: state
            .installed
            .clone()
            .filter(|build| build.id == id)
            .unwrap_or(Build {
                id,
                channel: published.channel,
            }),
        directory,
    });
    activate(paths, host, locked, state, &release, previous, progress)
}

/// Downloads, unpacks, and health-checks `build` into a directory of its
/// own, then points `current` at it and keeps only that directory and
/// `previous`, which the restart restores if the build does not stay up.
/// Build directories are never modified once current; a replacement gets a
/// fresh name. A build whose executable does not run is removed and never
/// retried automatically.
fn activate(
    paths: &Paths,
    host: &dyn Host,
    locked: &Locked,
    state: &mut State,
    release: &daemon_release::Release,
    previous: Option<Previous>,
    progress: &mut dyn FnMut(u64),
) -> Result<()> {
    let build = &release.build;
    let bytes = host.fetch(release, &paths.downloads(), progress)?;
    let root = paths.daemon_root();
    let unpacked = unpack(&bytes, &root, &build.id)?;
    if let Err(error) = check(&unpacked) {
        let _ = fs_err::remove_dir_all(&unpacked);
        if !state.rejected.contains(&build.id) {
            state.rejected.push(build.id.clone());
        }
        let message = format!("river-pilot-daemon {} does not run: {error:#}", build.id);
        error!(%message, "river-pilot-daemon update rejected");
        state.error = Some(message.clone());
        locked.save(state)?;
        bail!("{message}");
    }
    let home = vacant(&root, &build.id);
    fs_err::rename(&unpacked, &home)?;
    let name = home
        .file_name()
        .with_context(|| format!("{} has no file name", home.display()))?;
    flip(&root, locked, state, build, name, previous)
}

/// Records the activation, then points `current` at `name`, keeping only
/// it and `previous`, which the restart restores if `name` does not stay up.
fn flip(
    root: &Path,
    locked: &Locked,
    state: &mut State,
    build: &Build,
    name: &OsStr,
    previous: Option<Previous>,
) -> Result<()> {
    state.installed = Some(build.clone());
    state.rejected.retain(|rejected| rejected != &build.id);
    state.activation = Some(Activation {
        to: build.clone(),
        from: previous.clone(),
    });
    state.rolled_back = None;
    state.error = None;
    state.staged = None;
    locked.save(state)?;
    point(root, name)?;
    let previous = previous.as_ref().map(|from| OsStr::new(&from.directory));
    prune(root, &[Some(name), previous])?;
    info!(%build, ?name, "river-pilot-daemon installed");
    Ok(())
}

/// Downloads the daemon `channel` publishes from its GitHub release, verified
/// against the updater key as an app update is, into `<directory>/<build>`,
/// and returns its executable. Tests use it to start the published daemon.
pub fn fetch(channel: Channel, directory: &Path) -> Result<PathBuf> {
    let pointer = release::pointer(channel)?;
    let manifest = release::manifest(&pointer, channel, Target::Daemon.platform())?;
    let bytes = release::download(&manifest, directory, &mut |_, _| {})?;
    let unpacked = unpack(&bytes, directory, &pointer.build)?;
    check(&unpacked)?;
    let home = directory.join(pointer.build.as_str());
    if home.symlink_metadata().is_ok() {
        fs_err::remove_dir_all(&home)?;
    }
    fs_err::rename(&unpacked, &home)?;
    Ok(home.join(executable()))
}

/// The build a daemon archive names in its `build-id` file. The updater
/// signature covers the whole archive, so this is as trusted as the
/// executable beside it.
pub fn archive_build_id(archive: &[u8]) -> Result<BuildId> {
    let mut archive = tar::Archive::new(GzDecoder::new(Cursor::new(archive)));
    for entry in archive
        .entries()
        .context("Reading the river-pilot-daemon archive")?
    {
        let mut entry = entry?;
        if entry.path()?.as_os_str() == BUILD_ID {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut entry, &mut text)?;
            return BuildId::parse(text.trim());
        }
    }
    bail!("The river-pilot-daemon archive carries no {BUILD_ID} file")
}

/// The optional monotonic UTC Unix epoch build timestamp a signed daemon
/// archive carries in its `build-timestamp` file (`None` for legacy archives).
pub fn archive_build_timestamp(archive: &[u8]) -> Option<u64> {
    let mut archive = tar::Archive::new(GzDecoder::new(Cursor::new(archive)));
    for entry in archive.entries().ok()? {
        let mut entry = entry.ok()?;
        if entry.path().ok()?.as_os_str() == BUILD_TIMESTAMP {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut entry, &mut text).ok()?;
            return parse_positive_timestamp(&text);
        }
    }
    None
}

/// Extracts a verified archive into `<root>/.<build>.tmp` and returns that
/// directory; the archive must carry `river-pilot-daemon` at its root.
fn unpack(bytes: &[u8], root: &Path, build: &BuildId) -> Result<PathBuf> {
    let directory = root.join(format!(".{build}.tmp"));
    if directory.symlink_metadata().is_ok() {
        fs_err::remove_dir_all(&directory)?;
    }
    fs_err::create_dir_all(&directory)?;
    tar::Archive::new(GzDecoder::new(Cursor::new(bytes)))
        .unpack(&directory)
        .with_context(|| format!("Extracting river-pilot-daemon {build}"))?;
    let daemon_exe = executable();
    ensure!(
        directory.join(daemon_exe).is_file(),
        "The {daemon_exe} {build} archive has no {daemon_exe} at its root"
    );
    Ok(directory)
}

/// Proves the executable loads and runs.
fn check(directory: &Path) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: a staged river-pilot-daemon proves it loads (`--version`) and starts nothing"
    )]
    let mut command = Command::new(directory.join(executable()));
    command.arg("--version");
    process::output(command, CHECK_TIMEOUT)?;
    Ok(())
}

/// The directory name `current` points at.
fn current_directory(root: &Path) -> Option<String> {
    let target = fs_err::read_link(root.join("current")).ok()?;
    Some(target.file_name()?.to_str()?.to_owned())
}

/// The build of the directory `executable` lies in. The kernel names a
/// replaced or deleted executable `<path> (deleted)`, which leaves the
/// directory intact.
fn executable_build(executable: &Path) -> Option<BuildId> {
    build_of(executable.parent()?.file_name()?)
}

/// Build directories are named `<build>` or `<build>.<n>`.
fn build_of(name: &OsStr) -> Option<BuildId> {
    BuildId::parse(name.to_str()?.split('.').next()?).ok()
}

/// The first unused directory name for `build` under `root`.
fn vacant(root: &Path, build: &BuildId) -> PathBuf {
    (0u32..)
        .map(|n| match n {
            0 => root.join(build.as_str()),
            n => root.join(format!("{build}.{n}")),
        })
        .find(|path| path.symlink_metadata().is_err())
        .expect("an unbounded sequence of names has a vacant one")
}

/// Atomically repoints `current` at `<root>/<name>`.
fn point(root: &Path, name: &OsStr) -> Result<()> {
    #[cfg(unix)]
    {
        let temporary = root.join(".current.tmp");
        let _ = fs_err::remove_file(&temporary);
        fs_err::os::unix::fs::symlink(name, &temporary)?;
        fs_err::rename(&temporary, root.join("current")).with_context(|| {
            format!(
                "Pointing {} at {}",
                root.join("current").display(),
                name.to_string_lossy()
            )
        })
    }
    #[cfg(windows)]
    {
        let target = root.join(name);
        let current = root.join("current");
        if current.symlink_metadata().is_ok() {
            let _ = fs_err::remove_dir(&current).or_else(|_| fs_err::remove_file(&current));
        }
        std::os::windows::fs::symlink_dir(&target, &current).with_context(|| {
            format!(
                "Pointing {} at {}",
                current.display(),
                name.to_string_lossy()
            )
        })
    }
}

/// Removes every build directory except the ones named in `keep`.
fn prune(root: &Path, keep: &[Option<&OsStr>]) -> Result<()> {
    for entry in fs_err::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if build_of(&name).is_none() || keep.contains(&Some(name.as_os_str())) {
            continue;
        }
        info!(directory = %entry.path().display(), "removing an old river-pilot-daemon build");
        fs_err::remove_dir_all(entry.path())?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    use flate2::{Compression, write::GzEncoder};

    use super::*;

    /// The build `current` points at.
    fn current(root: &Path) -> Option<BuildId> {
        build_of(OsStr::new(&current_directory(root)?))
    }

    const RUNS: &str = "#!/bin/sh\n[ \"$1\" = swap-check ] && echo '{\"linkLevel\":2}' || echo 0.0.0+261002-bbbbbbbb\n";
    const FAILS: &str = "#!/bin/sh\nexit 3\n";
    const SIGNED: &str = "signed";
    /// An installer that reports a version, advertises direct HTTPS support,
    /// and prints the state it was given.
    const CANDIDATE: &str = "#!/bin/sh\n[ \"$1\" = --version ] && echo 'river-pilot-installer 0.1.0' && exit 0\n[ \"$1\" = supports ] && [ \"$2\" = direct-https ] && exit 0\ncat \"$HOME/.local/state/river-pilot/installer/state.json\"\n";
    /// A legacy installer that reads state but does not support direct HTTPS.
    const LEGACY_CANDIDATE: &str = "#!/bin/sh\n[ \"$1\" = --version ] && echo 'river-pilot-installer 0.1.0' && exit 0\n[ \"$1\" = supports ] && exit 1\ncat \"$HOME/.local/state/river-pilot/installer/state.json\"\n";

    fn signed_with_timestamp(script: &str, carried: &str, timestamp: Option<u64>) -> Vec<u8> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut entries = vec![
            (EXECUTABLE, script.to_owned()),
            (BUILD_ID, format!("{carried}\n")),
        ];
        if let Some(ts) = timestamp {
            entries.push((BUILD_TIMESTAMP, format!("{ts}\n")));
        }
        for (name, body) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, name, body.as_bytes())
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn signed(script: &str, carried: &str) -> Vec<u8> {
        signed_with_timestamp(script, carried, None)
    }

    fn id(text: &str) -> BuildId {
        BuildId::parse(text).unwrap()
    }

    fn build(text: &str) -> Build {
        Build {
            id: id(text),
            channel: Channel::Release,
        }
    }

    fn archive(script: &str) -> Vec<u8> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_size(script.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, EXECUTABLE, script.as_bytes())
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    /// A channel publishing one build whose executable is `script`, and a
    /// systemd that counts what the installer asks of it and reports a
    /// crash loop whenever `current` is one of the `crashing` builds.
    const STATUS_TAKES: Duration = Duration::from_secs(3);

    struct Fake {
        paths: Paths,
        clients: RefCell<Vec<(String, u64)>>,
        /// The running agent turns each status read reports; the last one stays.
        turns: RefCell<Vec<u64>>,
        pauses: Cell<u32>,
        turns_at_restarts: RefCell<Vec<u64>>,
        stop_after_pauses: Cell<Option<u32>>,
        started: Instant,
        elapsed: Cell<Duration>,
        elapsed_at_restarts: RefCell<Vec<Duration>>,
        published: RefCell<Build>,
        published_timestamp: Cell<Option<u64>>,
        archive_timestamp_override: Cell<Option<Option<u64>>>,
        script: RefCell<&'static str>,
        crashing: RefCell<Vec<BuildId>>,
        fetches: Cell<u32>,
        ensures: Cell<u32>,
        restarts: Cell<u32>,
        observes: Cell<u32>,
        running: RefCell<Option<BuildId>>,
        restart_fails: Cell<bool>,
        unpacks: Cell<u32>,
        staged_while_unpacking: RefCell<Option<Staged>>,
        disk_full: Cell<bool>,
        stopped: Cell<bool>,
        installer: RefCell<&'static str>,
        /// Each drain heal took (`true`) and ended (`false`).
        drains: Rc<RefCell<Vec<bool>>>,
        /// At each pause of the busy wait, whether heal held a drain.
        drained_at_pauses: RefCell<Vec<bool>>,
        /// The daemon is too old to drain.
        drain_fails: Cell<bool>,
        drain_errs: Cell<bool>,
        /// The first status read after a drain fails.
        status_fails_after_drain: Cell<bool>,
        fail_next_status: Cell<bool>,
        /// A status read asked from this much elapsed time on reports these
        /// turns instead of `turns`, the last one staying.
        turns_from: RefCell<Option<(Duration, Vec<u64>)>>,
        /// Simulates GitHub returning an anonymous API rate limit on `published()`.
        rate_limited: Cell<bool>,
        /// Overrides `Host::allow_legacy_gh_installer` deterministically.
        allow_legacy_gh: Cell<bool>,
    }

    impl Fake {
        fn new(paths: &Paths, published: &str, script: &'static str) -> Self {
            Self {
                paths: paths.clone(),
                clients: RefCell::default(),
                turns: RefCell::new(vec![0]),
                pauses: Cell::new(0),
                turns_at_restarts: RefCell::default(),
                stop_after_pauses: Cell::new(None),
                started: Instant::now(),
                elapsed: Cell::new(Duration::ZERO),
                elapsed_at_restarts: RefCell::default(),
                published: RefCell::new(build(published)),
                published_timestamp: Cell::new(None),
                archive_timestamp_override: Cell::new(None),
                script: RefCell::new(script),
                crashing: RefCell::new(Vec::new()),
                fetches: Cell::new(0),
                ensures: Cell::new(0),
                restarts: Cell::new(0),
                observes: Cell::new(0),
                running: RefCell::new(None),
                restart_fails: Cell::new(false),
                installer: RefCell::new(CANDIDATE),
                unpacks: Cell::new(0),
                staged_while_unpacking: RefCell::new(None),
                disk_full: Cell::new(false),
                stopped: Cell::new(false),
                drains: Rc::default(),
                drained_at_pauses: RefCell::default(),
                drain_fails: Cell::new(false),
                drain_errs: Cell::new(false),
                status_fails_after_drain: Cell::new(false),
                fail_next_status: Cell::new(false),
                turns_from: RefCell::new(None),
                rate_limited: Cell::new(false),
                allow_legacy_gh: Cell::new(false),
            }
        }
    }

    /// A drain the fake daemon holds; its end is noted in `drains`.
    struct FakeDrain(Rc<RefCell<Vec<bool>>>);

    impl Drop for FakeDrain {
        fn drop(&mut self) {
            self.0.borrow_mut().push(false);
        }
    }

    impl Host for Fake {
        fn published(&self, channel: Channel) -> Result<daemon_release::Release> {
            if self.rate_limited.get() {
                return Err(anyhow::Error::new(crate::release::AccessError::RateLimited));
            }
            let build = self.published.borrow().clone();
            assert_eq!(build.channel, channel);
            Ok(daemon_release::Release::unsigned_with_timestamp(
                build,
                self.published_timestamp.get(),
            ))
        }

        fn fetch(
            &self,
            release: &daemon_release::Release,
            _downloads: &Path,
            progress: &mut dyn FnMut(u64),
        ) -> Result<Vec<u8>> {
            self.fetches.set(self.fetches.get() + 1);
            let archive_ts = self
                .archive_timestamp_override
                .get()
                .unwrap_or(release.build_timestamp);
            let bytes =
                signed_with_timestamp(&self.script.borrow(), release.build.id.as_str(), archive_ts);
            progress(bytes.len() as u64);
            Ok(bytes)
        }

        fn daemon_status(&self, _root: &Path) -> Result<serde_json::Value> {
            let asked = self.elapsed.get();
            self.elapsed.set(asked + STATUS_TAKES);
            ensure!(
                !self.stopped.get(),
                "river-pilot-daemon status: not running"
            );
            ensure!(
                !self.fail_next_status.replace(false),
                "river-pilot-daemon status: timed out"
            );
            let mut from = self.turns_from.borrow_mut();
            let mut turns = match from.as_mut() {
                Some((at, _)) if asked >= *at => {
                    std::cell::RefMut::map(from, |from| &mut from.as_mut().unwrap().1)
                }
                _ => {
                    drop(from);
                    self.turns.borrow_mut()
                }
            };
            let running = if turns.len() > 1 {
                turns.remove(0)
            } else {
                turns[0]
            };
            let clients = self.clients.borrow();
            let clients = clients
                .iter()
                .map(|(name, level)| serde_json::json!({"name": name, "linkLevel": level}));
            Ok(serde_json::json!({
                "running": true,
                "clients": clients.collect::<Vec<_>>(),
                "threads": {"running": running},
            }))
        }

        fn drain_daemon(&self, _root: &Path) -> Result<Drained> {
            self.drains.borrow_mut().push(true);
            if self.status_fails_after_drain.replace(false) {
                self.fail_next_status.set(true);
            }
            ensure!(
                !self.drain_errs.get(),
                "river-pilot-daemon drain did not answer"
            );
            if self.drain_fails.get() {
                return Ok(Drained::Unsupported);
            }
            Ok(Drained::Held(Box::new(FakeDrain(self.drains.clone()))))
        }

        fn pause(&self, duration: Duration) {
            let drains = self.drains.borrow();
            let held = drains.iter().filter(|took| **took).count()
                > drains.iter().filter(|took| !**took).count();
            self.drained_at_pauses.borrow_mut().push(held);
            drop(drains);
            self.pauses.set(self.pauses.get() + 1);
            if self.stop_after_pauses.get() == Some(self.pauses.get()) {
                self.stopped.set(true);
            }
            self.elapsed.set(self.elapsed.get() + duration);
        }

        fn clock(&self) -> Instant {
            self.started + self.elapsed.get()
        }

        fn ensure_units(&self, _paths: &Paths) -> Result<()> {
            self.ensures.set(self.ensures.get() + 1);
            Ok(())
        }

        fn restart_daemon(&self) -> Result<()> {
            if self.restart_fails.get() {
                bail!(
                    "systemctl --user restart river-pilot-daemon.service failed with exit status: 1"
                );
            }
            self.restarts.set(self.restarts.get() + 1);
            // What a status read asked now would report.
            let from = self.turns_from.borrow();
            let running = match from.as_ref() {
                Some((at, later)) if self.elapsed.get() >= *at => later[0],
                _ => self.turns.borrow()[0],
            };
            drop(from);
            self.turns_at_restarts.borrow_mut().push(running);
            self.elapsed_at_restarts
                .borrow_mut()
                .push(self.elapsed.get());
            *self.running.borrow_mut() = current(&self.paths.daemon_root());
            Ok(())
        }

        fn daemon_running(&self) -> Result<bool> {
            Ok(!self.stopped.get())
        }

        fn daemon_build(&self) -> Result<Option<BuildId>> {
            Ok(self
                .running
                .borrow()
                .clone()
                .filter(|_| !self.stopped.get()))
        }

        fn fetch_installer(&self, _build: &Build, _downloads: &Path) -> Result<Vec<u8>> {
            Ok(self.installer.borrow().as_bytes().to_vec())
        }

        fn allow_legacy_gh_installer(&self) -> bool {
            self.allow_legacy_gh.get()
        }

        fn verify(&self, _archive: &[u8], signature: &str) -> Result<()> {
            ensure!(
                signature == SIGNED,
                "The archive signature does not match the River Pilot updater key"
            );
            Ok(())
        }

        fn unpack(&self, archive: &[u8], root: &Path, build: &BuildId) -> Result<PathBuf> {
            self.unpacks.set(self.unpacks.get() + 1);
            *self.staged_while_unpacking.borrow_mut() = crate::state::read(&self.paths)?.staged;
            if self.disk_full.get() {
                fs_err::create_dir_all(root.join(format!(".{build}.tmp")))?;
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
                    .context(format!("Extracting river-pilot-daemon {build}"));
            }
            unpack(archive, root, build)
        }

        fn observe_daemon(&self) -> Result<Startup> {
            self.observes.set(self.observes.get() + 1);
            let running = current(&self.paths.daemon_root());
            Ok(match running {
                Some(build) if self.crashing.borrow().contains(&build) => Startup::Failed(
                    "is activating (auto-restart) with 3 restarts 7s after starting".to_owned(),
                ),
                _ => Startup::Running,
            })
        }
    }

    fn setup(published: &str, script: &'static str) -> (tempfile::TempDir, Paths, Fake) {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(root.path().join("home"));
        let fake = Fake::new(&paths, published, script);
        (root, paths, fake)
    }

    fn state(paths: &Paths) -> State {
        crate::state::read(paths).unwrap()
    }

    fn directories(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs_err::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn install_places_the_build_schedules_the_units_and_restarts_once() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        let installed = install(&paths, &fake, Channel::Release).unwrap();
        assert_eq!(installed, build("261002-bbbbbbbb"));
        let root = paths.daemon_root();
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        assert_eq!(directories(&root), ["261002-bbbbbbbb", "current"]);
        assert!(root.join("current").join(EXECUTABLE).is_file());
        assert_eq!(
            (fake.fetches.get(), fake.ensures.get(), fake.restarts.get()),
            (1, 1, 1)
        );
        assert_eq!(fake.observes.get(), 1);
        let state = state(&paths);
        assert_eq!(state.installed, Some(build("261002-bbbbbbbb")));
        assert_eq!(state.channel, Some(Channel::Release));
        assert_eq!(state.activation, None);
    }

    #[test]
    fn heal_leaves_a_healthy_current_build_alone() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        heal(&paths, &fake).unwrap();
        heal(&paths, &fake).unwrap();
        assert_eq!((fake.fetches.get(), fake.restarts.get()), (1, 1));
        assert_eq!(fake.ensures.get(), 3);
        assert_eq!(
            directories(&paths.daemon_root()),
            ["261002-bbbbbbbb", "current"]
        );
    }

    #[test]
    fn install_moves_to_a_new_build_and_keeps_the_previous_one() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        *fake.published.borrow_mut() = build("261003-cccccccc");
        install(&paths, &fake, Channel::Release).unwrap();
        let root = paths.daemon_root();
        assert_eq!(current(&root), Some(id("261003-cccccccc")));
        assert_eq!(
            directories(&root),
            ["261002-bbbbbbbb", "261003-cccccccc", "current"]
        );
        assert_eq!(fake.restarts.get(), 2);
        *fake.published.borrow_mut() = build("261004-dddddddd");
        install(&paths, &fake, Channel::Release).unwrap();
        assert_eq!(
            directories(&root),
            ["261003-cccccccc", "261004-dddddddd", "current"]
        );
        assert_eq!(state(&paths).installed, Some(build("261004-dddddddd")));
    }

    #[test]
    fn a_current_build_that_no_longer_runs_is_replaced_under_a_fresh_name() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        let root = paths.daemon_root();
        crate::fixture::executable(&root.join("261002-bbbbbbbb").join(EXECUTABLE), FAILS);
        heal(&paths, &fake).unwrap();
        assert_eq!(
            fs_err::read_link(root.join("current")).unwrap(),
            Path::new("261002-bbbbbbbb.1")
        );
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        assert_eq!(directories(&root), ["261002-bbbbbbbb.1", "current"]);
        assert_eq!((fake.fetches.get(), fake.restarts.get()), (2, 2));

        fs_err::remove_file(root.join("261002-bbbbbbbb.1").join(EXECUTABLE)).unwrap();
        heal(&paths, &fake).unwrap();
        assert_eq!(
            fs_err::read_link(root.join("current")).unwrap(),
            Path::new("261002-bbbbbbbb")
        );
        assert_eq!(directories(&root), ["261002-bbbbbbbb", "current"]);
        assert_eq!(fake.restarts.get(), 3);
    }

    #[test]
    fn an_activation_interrupted_before_the_restart_is_finished_by_heal() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        fake.restart_fails.set(true);
        assert!(install(&paths, &fake, Channel::Release).is_err());
        let root = paths.daemon_root();
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        assert_eq!(
            state(&paths).activation,
            Some(Activation {
                to: build("261002-bbbbbbbb"),
                from: None,
            })
        );
        assert_eq!(fake.restarts.get(), 0);

        fake.restart_fails.set(false);
        heal(&paths, &fake).unwrap();
        assert_eq!(fake.restarts.get(), 1);
        assert_eq!(fake.fetches.get(), 1);
        assert_eq!(state(&paths).activation, None);

        heal(&paths, &fake).unwrap();
        assert_eq!(fake.restarts.get(), 1);
    }

    #[test]
    fn the_running_build_is_read_from_the_executables_directory() {
        let daemon = Path::new("/home/u/.local/share/river-pilot/daemon");
        for (executable, build) in [
            (
                "261003-cccccccc/river-pilot-daemon",
                Some("261003-cccccccc"),
            ),
            (
                "261003-cccccccc.2/river-pilot-daemon",
                Some("261003-cccccccc"),
            ),
            (
                "261003-cccccccc/river-pilot-daemon (deleted)",
                Some("261003-cccccccc"),
            ),
            ("hand-built/river-pilot-daemon", None),
        ] {
            assert_eq!(
                executable_build(&daemon.join(executable)),
                build.map(id),
                "{executable}"
            );
        }
    }

    #[test]
    fn heal_keeps_a_daemon_that_already_runs_an_interrupted_update() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        *fake.published.borrow_mut() = build("261003-cccccccc");
        fake.restart_fails.set(true);
        assert!(install(&paths, &fake, Channel::Release).is_err());
        assert!(state(&paths).activation.is_some());
        *fake.running.borrow_mut() = Some(id("261003-cccccccc"));
        fake.restart_fails.set(false);
        let locked = Locked::require(&paths, Duration::ZERO).unwrap();
        let mut before = locked.load().unwrap();
        before.upgraded = Some(1);
        locked.save(&before).unwrap();
        drop(locked);
        let observes = fake.observes.get();

        heal(&paths, &fake).unwrap();
        assert_eq!(
            fake.restarts.get(),
            1,
            "heal restarted a daemon already on the target build"
        );
        assert_eq!(fake.observes.get(), observes + 1);
        let after = state(&paths);
        assert_eq!(after.activation, None);
        assert_eq!(after.installed, Some(build("261003-cccccccc")));
        assert_eq!(
            after.upgraded,
            Some(1),
            "finishing the swap restarts no clock: a restart under turns set it before"
        );
        assert_eq!(current(&paths.daemon_root()), Some(id("261003-cccccccc")));
    }

    #[test]
    fn heal_rolls_back_a_crashing_daemon_that_already_runs_an_interrupted_update() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        *fake.published.borrow_mut() = build("261003-cccccccc");
        fake.restart_fails.set(true);
        assert!(install(&paths, &fake, Channel::Release).is_err());
        *fake.running.borrow_mut() = Some(id("261003-cccccccc"));
        fake.restart_fails.set(false);
        fake.crashing.borrow_mut().push(id("261003-cccccccc"));

        assert!(heal(&paths, &fake).is_err());
        assert_eq!(current(&paths.daemon_root()), Some(id("261002-bbbbbbbb")));
        let after = state(&paths);
        assert_eq!(after.activation, None);
        assert_eq!(after.rejected, vec![id("261003-cccccccc")]);
        assert_eq!(*fake.running.borrow(), Some(id("261002-bbbbbbbb")));
    }

    #[test]
    fn a_build_that_crashes_after_starting_is_rolled_back_and_rejected() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        *fake.published.borrow_mut() = build("261003-cccccccc");
        fake.crashing.borrow_mut().push(id("261003-cccccccc"));
        let error = install(&paths, &fake, Channel::Release)
            .unwrap_err()
            .to_string();
        assert!(error.contains("261003-cccccccc"), "{error}");
        assert!(error.contains("restored 261002-bbbbbbbb"), "{error}");
        assert!(error.contains("auto-restart"), "{error}");
        let root = paths.daemon_root();
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        assert_eq!(directories(&root), ["261002-bbbbbbbb", "current"]);
        assert_eq!(fake.restarts.get(), 3);
        let after = state(&paths);
        assert_eq!(after.installed, Some(build("261002-bbbbbbbb")));
        assert_eq!(after.rejected, vec![id("261003-cccccccc")]);
        assert_eq!(after.activation, None);
        assert!(after.error.as_deref().unwrap().contains("restored"));

        heal(&paths, &fake).unwrap();
        assert_eq!((fake.fetches.get(), fake.restarts.get()), (2, 3));
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
    }

    #[test]
    fn a_first_install_that_crashes_after_starting_is_rejected_and_reported_by_heal() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        fake.crashing.borrow_mut().push(id("261002-bbbbbbbb"));
        let error = install(&paths, &fake, Channel::Release)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no earlier build"), "{error}");
        let after = state(&paths);
        assert_eq!(after.rejected, vec![id("261002-bbbbbbbb")]);
        assert_eq!(after.activation, None);
        assert_eq!(fake.restarts.get(), 1);

        let error = heal(&paths, &fake).unwrap_err().to_string();
        assert!(error.contains("no earlier build runs"), "{error}");
        assert_eq!((fake.fetches.get(), fake.restarts.get()), (1, 1));

        fake.crashing.borrow_mut().clear();
        install(&paths, &fake, Channel::Release).unwrap();
        assert_eq!(state(&paths).rejected, Vec::<BuildId>::new());
        assert_eq!(current(&paths.daemon_root()), Some(id("261002-bbbbbbbb")));
    }

    #[test]
    fn an_interrupted_activation_that_then_crashes_is_rolled_back_by_heal() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        *fake.published.borrow_mut() = build("261003-cccccccc");
        fake.restart_fails.set(true);
        assert!(install(&paths, &fake, Channel::Release).is_err());
        let root = paths.daemon_root();
        assert_eq!(current(&root), Some(id("261003-cccccccc")));
        assert_eq!(
            state(&paths).activation,
            Some(Activation {
                to: build("261003-cccccccc"),
                from: Some(Previous {
                    build: build("261002-bbbbbbbb"),
                    directory: "261002-bbbbbbbb".to_owned(),
                }),
            })
        );

        fake.restart_fails.set(false);
        fake.crashing.borrow_mut().push(id("261003-cccccccc"));
        assert!(heal(&paths, &fake).is_err());
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        assert_eq!(directories(&root), ["261002-bbbbbbbb", "current"]);
        let after = state(&paths);
        assert_eq!(after.activation, None);
        assert_eq!(after.installed, Some(build("261002-bbbbbbbb")));
        assert_eq!(after.rejected, vec![id("261003-cccccccc")]);
        assert_eq!(fake.fetches.get(), 2);
    }

    #[test]
    fn a_build_whose_executable_fails_is_rejected_and_not_retried_by_heal() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        *fake.published.borrow_mut() = build("261003-cccccccc");
        *fake.script.borrow_mut() = FAILS;
        assert!(install(&paths, &fake, Channel::Release).is_err());
        let root = paths.daemon_root();
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        assert_eq!(directories(&root), ["261002-bbbbbbbb", "current"]);
        let after = state(&paths);
        assert_eq!(after.rejected, vec![id("261003-cccccccc")]);
        assert!(after.error.unwrap().contains("does not run"));
        assert_eq!(after.installed, Some(build("261002-bbbbbbbb")));
        assert_eq!(after.activation, None);

        heal(&paths, &fake).unwrap();
        assert_eq!((fake.fetches.get(), fake.restarts.get()), (2, 1));

        *fake.script.borrow_mut() = RUNS;
        install(&paths, &fake, Channel::Release).unwrap();
        assert_eq!(current(&root), Some(id("261003-cccccccc")));
        assert_eq!(state(&paths).rejected, Vec::<BuildId>::new());
    }

    #[test]
    fn disabled_updates_stop_heal_before_it_touches_anything() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        let locked = Locked::require(&paths, Duration::ZERO).unwrap();
        let mut state = locked.load().unwrap();
        state.disabled = true;
        locked.save(&state).unwrap();
        drop(locked);
        *fake.published.borrow_mut() = build("261003-cccccccc");
        heal(&paths, &fake).unwrap();
        assert_eq!(current(&paths.daemon_root()), Some(id("261002-bbbbbbbb")));
        assert_eq!(
            (fake.fetches.get(), fake.ensures.get(), fake.restarts.get()),
            (1, 1, 1)
        );
    }

    #[test]
    fn migration_recovery_marker_pauses_heal_stage_update_and_reports_status() {
        let (root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        let initial_status = status(&paths, &fake).unwrap();
        assert_eq!(initial_status["paused"], false);
        assert_eq!(initial_status["healthy"], true);
        assert!(initial_status["reason"].is_null());

        let marker = migration_recovery_marker(&paths);
        fs_err::write(&marker, "261002-bbbbbbbb\n").unwrap();
        *fake.published.borrow_mut() = build("261003-cccccccc");

        // Assert marker alone marks even a running daemon unhealthy & paused.
        let running_paused = status(&paths, &fake).unwrap();
        assert_eq!(running_paused["paused"], true);
        assert_eq!(running_paused["healthy"], false);
        assert_eq!(running_paused["reason"], PAUSED_MIGRATION_RECOVERY);

        // Corrupt state.json while paused: neither heal nor status may rename it aside.
        let state_backup = fs_err::read_to_string(paths.state()).unwrap();
        fs_err::write(paths.state(), "{not-json").unwrap();
        let corrupt_status = status(&paths, &fake).unwrap();
        assert_eq!(corrupt_status["paused"], true);
        assert_eq!(corrupt_status["reason"], PAUSED_MIGRATION_RECOVERY);
        heal(&paths, &fake).unwrap();
        assert_eq!(fs_err::read_to_string(paths.state()).unwrap(), "{not-json");
        fs_err::write(paths.state(), &state_backup).unwrap();

        fake.stopped.set(true);
        let paused_status = status(&paths, &fake).unwrap();
        assert_eq!(paused_status["paused"], true);
        assert_eq!(paused_status["healthy"], false);
        assert_eq!(paused_status["reason"], PAUSED_MIGRATION_RECOVERY);

        // Marker present -> heal is a visible no-op changing nothing.
        heal(&paths, &fake).unwrap();
        assert_eq!(current(&paths.daemon_root()), Some(id("261002-bbbbbbbb")));
        assert_eq!(
            (fake.fetches.get(), fake.ensures.get(), fake.restarts.get()),
            (1, 1, 1)
        );

        // Marker present -> stage and install refuse with the paused reason and mutate nothing.
        let stage_err = stage(&paths, &fake, &build("261003-cccccccc"), &[], "sig").unwrap_err();
        assert!(
            format!("{stage_err:#}").contains(PAUSED_MIGRATION_RECOVERY),
            "{stage_err:#}"
        );
        let install_err = install(&paths, &fake, Channel::Release).unwrap_err();
        assert!(
            format!("{install_err:#}").contains(PAUSED_MIGRATION_RECOVERY),
            "{install_err:#}"
        );
        assert!(state(&paths).staged.is_none());
        assert_eq!(
            (fake.fetches.get(), fake.ensures.get(), fake.restarts.get()),
            (1, 1, 1)
        );

        // Marker manually removed while `migration-progress.json` still reports
        // `phase == "needs_recovery"` -> status and heal MUST stay paused!
        let progress = paths.root.parent().unwrap().join(MIGRATION_PROGRESS_FILE);
        fs_err::write(
            &progress,
            r#"{"version":1,"phase":"needs_recovery","detail":"manual recovery required"}"#,
        )
        .unwrap();
        fs_err::remove_file(&marker).unwrap();

        let status_only_paused = status(&paths, &fake).unwrap();
        assert_eq!(status_only_paused["paused"], true);
        assert_eq!(status_only_paused["healthy"], false);
        assert_eq!(status_only_paused["reason"], PAUSED_MIGRATION_RECOVERY);
        heal(&paths, &fake).unwrap();
        assert_eq!(current(&paths.daemon_root()), Some(id("261002-bbbbbbbb")));
        assert_eq!(
            (fake.fetches.get(), fake.ensures.get(), fake.restarts.get()),
            (1, 1, 1)
        );
        let stage_status_err =
            stage(&paths, &fake, &build("261003-cccccccc"), &[], "sig").unwrap_err();
        let stage_status_msg = format!("{stage_status_err:#}");
        assert!(stage_status_msg.contains(PAUSED_MIGRATION_RECOVERY));
        assert!(
            stage_status_msg.contains(&progress.display().to_string()),
            "error must name active migration-progress.json blocker: {stage_status_msg}"
        );
        assert!(
            !stage_status_msg.contains(MIGRATION_RECOVERY_MARKER),
            "error must not point at nonexistent marker when only progress file blocks: {stage_status_msg}"
        );

        // Non-recovery progress phase does not keep heal paused once marker is gone.
        fs_err::write(
            &progress,
            r#"{"version":1,"phase":"migrating_captures","percent":50}"#,
        )
        .unwrap();
        let non_recovery_status = status(&paths, &fake).unwrap();
        assert_eq!(non_recovery_status["paused"], false);

        // Unreadable `migration-progress.json` (e.g., obstructed by a directory) fails closed.
        fs_err::remove_file(&progress).unwrap();
        fs_err::create_dir_all(&progress).unwrap();
        assert_eq!(status(&paths, &fake).unwrap()["paused"], true);
        let unreadable_err =
            stage(&paths, &fake, &build("261003-cccccccc"), &[], "sig").unwrap_err();
        assert!(format!("{unreadable_err:#}").contains(&progress.display().to_string()));
        fs_err::remove_dir(&progress).unwrap();

        // Canonical `$HOME/.local/state/<slug>/migration-progress.json` pauses heal
        // independently when `paths.root.parent()` sits elsewhere (e.g., custom XDG state dir).
        let mut custom_paths = paths.clone();
        custom_paths.root = root.path().join("custom-xdg-state/installer");
        fs_err::create_dir_all(&custom_paths.root).unwrap();
        assert_ne!(
            custom_paths.root.parent().unwrap(),
            paths
                .home
                .join(".local/state")
                .join(crate::flavor::current().slug)
        );
        let canonical_progress = custom_paths
            .home
            .join(".local/state")
            .join(crate::flavor::current().slug)
            .join(MIGRATION_PROGRESS_FILE);
        fs_err::create_dir_all(canonical_progress.parent().unwrap()).unwrap();
        fs_err::write(
            &canonical_progress,
            r#"{"version":1,"phase":"needs_recovery","detail":"canonical state dir"}"#,
        )
        .unwrap();
        assert_eq!(status(&custom_paths, &fake).unwrap()["paused"], true);
        let canonical_err =
            stage(&custom_paths, &fake, &build("261003-cccccccc"), &[], "sig").unwrap_err();
        assert!(format!("{canonical_err:#}").contains(&canonical_progress.display().to_string()));
        heal(&custom_paths, &fake).unwrap();
        assert_eq!(
            (fake.fetches.get(), fake.ensures.get(), fake.restarts.get()),
            (1, 1, 1)
        );

        // Scoped `XDG_STATE_HOME`: included when inside `paths.home` or matching `HOME`,
        // ignored when pointing at an unrelated host directory.
        let scoped_xdg = custom_paths.home.join("xdg-state");
        let outside_xdg = root.path().join("outside-xdg-state");
        let scoped_candidates = migration_progress_candidates_with_env(
            &custom_paths,
            Some(OsStr::new("/unrelated-home")),
            Some(scoped_xdg.as_os_str()),
        );
        assert!(
            scoped_candidates.contains(
                &scoped_xdg
                    .join(crate::flavor::current().slug)
                    .join(MIGRATION_PROGRESS_FILE)
            )
        );
        let outside_candidates = migration_progress_candidates_with_env(
            &custom_paths,
            Some(OsStr::new("/unrelated-home")),
            Some(outside_xdg.as_os_str()),
        );
        assert!(
            !outside_candidates.contains(
                &outside_xdg
                    .join(crate::flavor::current().slug)
                    .join(MIGRATION_PROGRESS_FILE)
            )
        );
        let env_home_candidates = migration_progress_candidates_with_env(
            &custom_paths,
            Some(custom_paths.home.as_os_str()),
            Some(outside_xdg.as_os_str()),
        );
        assert!(
            env_home_candidates.contains(
                &outside_xdg
                    .join(crate::flavor::current().slug)
                    .join(MIGRATION_PROGRESS_FILE)
            )
        );

        // Both marker and `needs_recovery` status cleared after recovery -> heal resumes!
        fs_err::remove_file(&canonical_progress).unwrap();
        let resumed_status = status(&paths, &fake).unwrap();
        assert_eq!(resumed_status["paused"], false);
        assert!(resumed_status["reason"].is_null());

        heal(&paths, &fake).unwrap();
        assert_eq!(current(&paths.daemon_root()), Some(id("261003-cccccccc")));
        assert_eq!(fake.fetches.get(), 2);
        assert_eq!(fake.restarts.get(), 2);
    }

    #[test]
    fn current_swaps_atomically_between_directories() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        assert_eq!(current(root), None);
        for name in ["261001-aaaaaaaa", "261002-bbbbbbbb", "261001-aaaaaaaa.1"] {
            fs_err::create_dir_all(root.join(name)).unwrap();
            point(root, OsStr::new(name)).unwrap();
            assert_eq!(
                fs_err::read_link(root.join("current")).unwrap(),
                Path::new(name)
            );
            assert!(!root.join(".current.tmp").exists());
        }
        assert_eq!(current(root), Some(id("261001-aaaaaaaa")));
        fs_err::write(root.join(".current.tmp"), "stale").unwrap();
        point(root, OsStr::new("261002-bbbbbbbb")).unwrap();
        assert_eq!(current(root), Some(id("261002-bbbbbbbb")));
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_or_foreign_current_counts_as_nothing_installed() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        fs_err::os::unix::fs::symlink("elsewhere", root.join("current")).unwrap();
        assert_eq!(current(root), None);
        fs_err::remove_file(root.join("current")).unwrap();
        fs_err::write(root.join("current"), "a file").unwrap();
        assert_eq!(current(root), None);
    }

    #[test]
    fn an_archive_names_its_build_only_through_its_build_id_file() {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (name, body) in [(EXECUTABLE, RUNS), (BUILD_ID, "261003-cccccccc\n")] {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, name, body.as_bytes())
                .unwrap();
        }
        let carried = builder.into_inner().unwrap().finish().unwrap();
        assert_eq!(archive_build_id(&carried).unwrap(), id("261003-cccccccc"));
        let error = archive_build_id(&archive(RUNS)).unwrap_err().to_string();
        assert!(error.contains("no build-id file"), "{error}");
    }

    #[test]
    fn an_archive_without_the_daemon_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "README", std::io::empty())
            .unwrap();
        let bytes = builder.into_inner().unwrap().finish().unwrap();
        let error = unpack(&bytes, root.path(), &id("261002-bbbbbbbb"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("no river-pilot-daemon"), "{error}");
    }

    fn put(fake: &Fake, wanted: &str, carried: Option<&str>, signature: &str) -> Result<Staged> {
        let archive = carried.map_or_else(|| archive(RUNS), |carried| signed(RUNS, carried));
        stage(&fake.paths, fake, &build(wanted), &archive, signature)
    }

    fn running() -> (tempfile::TempDir, Fake) {
        let (root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        edit(&paths, |saved| {
            saved.upgraded = None;
            saved.promote = None;
        });
        (root, fake)
    }

    fn edit(paths: &Paths, change: impl FnOnce(&mut State)) {
        let locked = Locked::require(paths, Duration::ZERO).unwrap();
        let mut saved = locked.load().unwrap();
        change(&mut saved);
        locked.save(&saved).unwrap();
    }

    const NEXT: &str = "261003-cccccccc";

    #[test]
    fn a_client_stages_a_signed_build_beside_the_running_one_and_status_reports_it() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        let staged = put(&fake, NEXT, Some(NEXT), SIGNED).unwrap();
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        assert_eq!(directories(&root), ["261002-bbbbbbbb", NEXT, "current"]);
        assert_eq!(staged.directory.as_deref(), Some(NEXT));
        assert_eq!(fake.restarts.get(), 1);
        let report = status(&fake.paths, &fake).unwrap();
        assert_eq!(report["staged"]["build"]["id"], NEXT);
        assert_eq!(report["healthy"], true);
        fake.stopped.set(true);
        assert_eq!(status(&fake.paths, &fake).unwrap()["healthy"], false);
        put(&fake, "261004-dddddddd", Some("261004-dddddddd"), SIGNED).unwrap();
        let unpacking = fake.staged_while_unpacking.borrow().clone();
        assert_eq!(
            unpacking, None,
            "the replaced build is forgotten before it is removed"
        );
        let replaced = ["261002-bbbbbbbb", "261004-dddddddd", "current"];
        assert_eq!(directories(&root), replaced);
    }

    #[test]
    fn a_declined_stage_leaves_current_and_records_why() {
        let (_root, fake) = running();
        let old = "261001-aaaaaaaa";
        for (wanted, carried, signature, full, why) in [
            (NEXT, Some(NEXT), "forged", false, "signature"),
            (old, Some(old), SIGNED, false, "older than the installed"),
            (
                NEXT,
                Some(old),
                SIGNED,
                false,
                "holds river-pilot-daemon 261001-aaaaaaaa",
            ),
            (NEXT, None, SIGNED, false, "no build-id file"),
            (NEXT, Some(NEXT), SIGNED, true, "no space"),
        ] {
            fake.disk_full.set(full);
            let error = format!("{:#}", put(&fake, wanted, carried, signature).unwrap_err());
            let recorded = state(&fake.paths).error.unwrap();
            assert!(error.contains(why) && recorded.contains(why), "{error}");
            let left = ["261002-bbbbbbbb", "current"];
            assert_eq!(directories(&fake.paths.daemon_root()), left, "{why}");
            assert_eq!(state(&fake.paths).staged, None);
        }
    }

    #[test]
    fn a_stage_clears_leftovers_keeps_a_rollback_and_reuses_one_build_across_channels() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        for leftover in [
            ".261003-cccccccc.tmp",
            NEXT,
            "261001-aaaaaaaa",
            "261002-bbbbbbbb.1",
        ] {
            fs_err::create_dir_all(root.join(leftover)).unwrap();
        }
        let from = Previous {
            build: build("261001-aaaaaaaa"),
            directory: "261001-aaaaaaaa".into(),
        };
        let to = build("261002-bbbbbbbb");
        edit(&fake.paths, |state| {
            state.activation = Some(Activation {
                to,
                from: Some(from),
            })
        });
        let main = Build {
            id: id(NEXT),
            channel: Channel::Main,
        };
        stage(&fake.paths, &fake, &main, &signed(RUNS, NEXT), SIGNED).unwrap();
        let kept = ["261001-aaaaaaaa", "261002-bbbbbbbb", NEXT, "current"];
        assert_eq!(directories(&root), kept);
        put(&fake, NEXT, Some(NEXT), SIGNED).unwrap();
        assert_eq!(
            (fake.unpacks.get(), state(&fake.paths).staged.unwrap().build),
            (1, build(NEXT))
        );
        edit(&fake.paths, |state| {
            state.staged.as_mut().unwrap().directory = None
        });
        put(&fake, NEXT, Some(NEXT), SIGNED).unwrap();
        fs_err::remove_dir_all(root.join(NEXT)).unwrap();
        put(&fake, NEXT, Some(NEXT), SIGNED).unwrap();
        assert_eq!(
            fake.unpacks.get(),
            3,
            "an older installer's record, then a removed directory"
        );
        assert!(root.join(NEXT).join(EXECUTABLE).is_file());
    }

    #[test]
    fn a_rollback_forgets_the_staged_build_its_prune_removes() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        let earlier = "261001-aaaaaaaa";
        let (here, there) = (root.join("current"), root.join(earlier));
        fs_err::create_dir_all(&there).unwrap();
        let bytes = fs_err::read(here.join(EXECUTABLE)).unwrap();
        crate::fixture::executable(&there.join(EXECUTABLE), bytes);
        let from = Some(Previous {
            build: build(earlier),
            directory: earlier.into(),
        });
        let to = build("261002-bbbbbbbb");
        edit(&fake.paths, |state| {
            state.activation = Some(Activation { to, from })
        });
        put(&fake, NEXT, Some(NEXT), SIGNED).unwrap();
        fake.crashing.borrow_mut().push(id("261002-bbbbbbbb"));
        heal(&fake.paths, &fake).unwrap_err();
        assert_eq!(current(&root), Some(id(earlier)));
        assert!(!root.join(NEXT).exists());
        assert!(status(&fake.paths, &fake).unwrap()["staged"].is_null());
    }

    #[test]
    fn heal_drops_an_activation_that_never_moved_current() {
        let (_root, paths, fake) = setup("261002-bbbbbbbb", RUNS);
        install(&paths, &fake, Channel::Release).unwrap();
        let locked = Locked::require(&paths, Duration::ZERO).unwrap();
        let mut saved = locked.load().unwrap();
        let from = Previous {
            build: build("261002-bbbbbbbb"),
            directory: "261002-bbbbbbbb".into(),
        };
        saved.installed = Some(build("261003-cccccccc"));
        saved.activation = Some(Activation {
            to: build("261003-cccccccc"),
            from: Some(from),
        });
        locked.save(&saved).unwrap();
        drop(locked);
        heal(&paths, &fake).unwrap();
        let after = state(&paths);
        assert_eq!(
            (after.activation, after.installed),
            (None, Some(build("261002-bbbbbbbb")))
        );
        assert_eq!(
            fake.restarts.get(),
            1,
            "the running build was not restarted"
        );
    }

    /// Points `current` at a directory a client or a hand swap named.
    fn hand_named(root: &Path, name: &str) {
        fs_err::create_dir_all(root.join(name)).unwrap();
        let here = root.join("current").join(EXECUTABLE);
        crate::fixture::executable(
            &root.join(name).join(EXECUTABLE),
            fs_err::read(here).unwrap(),
        );
        point(root, OsStr::new(name)).unwrap();
    }

    #[test]
    fn a_vm_killed_at_any_step_of_an_activation_ends_on_a_working_build() {
        for (step, crashes, ends_on) in [
            ("after stage", false, "261002-bbbbbbbb"),
            ("mid-flip", false, "261002-bbbbbbbb"),
            ("during first start", false, NEXT),
            ("during the health check", true, "261002-bbbbbbbb"),
        ] {
            let (_root, fake) = running();
            let root = fake.paths.daemon_root();
            put(&fake, NEXT, Some(NEXT), SIGNED).unwrap();
            if step != "after stage" {
                let locked = Locked::require(&fake.paths, Duration::ZERO).unwrap();
                let mut saved = locked.load().unwrap();
                let (next, from) = (build(NEXT), restorable(&root, &saved));
                flip(&root, &locked, &mut saved, &next, OsStr::new(NEXT), from).unwrap();
                if step == "mid-flip" {
                    point(&root, OsStr::new("261002-bbbbbbbb")).unwrap();
                }
            }
            if crashes {
                fake.crashing.borrow_mut().push(id(NEXT));
            }
            let _ = heal(&fake.paths, &fake);
            assert_eq!(current(&root), Some(id(ends_on)), "{step}");
            assert!(runs(&root, &state(&fake.paths)), "{step}");
            assert!(state(&fake.paths).activation.is_none(), "{step}");
            if step == "during first start" {
                // An idle upgrade, resumed, started no clock: the next idle
                // one goes ahead.
                *fake.published.borrow_mut() = build("261004-dddddddd");
                heal(&fake.paths, &fake).unwrap();
                assert_eq!(current(&root), Some(id("261004-dddddddd")), "{step}");
            }
        }
    }

    #[test]
    fn after_the_startup_window_heal_reinstalls_from_the_release_when_current_stops_running() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        *fake.published.borrow_mut() = build(NEXT);
        heal(&fake.paths, &fake).unwrap();
        put(&fake, "261004-dddddddd", Some("261004-dddddddd"), SIGNED).unwrap();
        assert!(!root.join("261002-bbbbbbbb").exists(), "stage removed it");
        crate::fixture::executable(&root.join(NEXT).join(EXECUTABLE), FAILS);
        heal(&fake.paths, &fake).unwrap();
        let reinstalled = current_directory(&root);
        assert_eq!(reinstalled.as_deref(), Some("261003-cccccccc.1"));
        assert!(runs(&root, &state(&fake.paths)));
        let staged = state(&fake.paths).staged;
        assert!(staged.is_none() && !root.join("261004-dddddddd").exists());
    }

    #[test]
    fn heal_repairs_a_service_that_crashes_though_its_executable_runs() {
        let (_root, fake) = running();
        fake.stopped.set(true);
        *fake.published.borrow_mut() = build(NEXT);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
    }

    fn waiting(fake: &Fake) -> Waiting {
        state(&fake.paths).upgrade.unwrap().waiting
    }

    /// An upgrade at a moment no turn runs neither waits for `COOLDOWN` nor
    /// starts it: one inside the six hours since the last restart under
    /// running turns goes ahead, and leaves that time as it was.
    #[test]
    fn an_idle_moment_upgrades_inside_the_cooldown_and_leaves_its_clock_alone() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        let last = crate::state::now() - 60;
        edit(&fake.paths, |saved| saved.upgraded = Some(last));
        *fake.published.borrow_mut() = build(NEXT);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id(NEXT)));
        assert_eq!(fake.turns_at_restarts.borrow().last(), Some(&0));
        assert_eq!(state(&fake.paths).upgraded, Some(last), "the clock moved");
        // A second idle upgrade in the same hour goes ahead too.
        let later = "261004-dddddddd";
        *fake.published.borrow_mut() = build(later);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id(later)));
        assert_eq!(state(&fake.paths).upgraded, Some(last));
    }

    /// Turns that run through the whole busy wait, inside the six hours
    /// since the last restart under running turns, hold the staged build:
    /// no restart, and the next heal tries again.
    #[test]
    fn turns_through_the_busy_wait_inside_the_cooldown_hold_the_upgrade() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        let last = crate::state::now() - 60;
        edit(&fake.paths, |saved| saved.upgraded = Some(last));
        *fake.published.borrow_mut() = build(NEXT);
        *fake.turns.borrow_mut() = vec![1];
        let restarts = fake.restarts.get();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(fake.restarts.get(), restarts, "it restarted under turns");
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        let upgrade = state(&fake.paths).upgrade.unwrap();
        assert_eq!(
            (upgrade.build, upgrade.waiting, upgrade.until),
            (id(NEXT), Waiting::Cooldown, Some(last + COOLDOWN))
        );
        assert_eq!(
            state(&fake.paths).staged.map(|staged| staged.build.id),
            Some(id(NEXT)),
            "the build stays staged"
        );
        assert_eq!(state(&fake.paths).upgraded, Some(last));
        assert!(
            fake.drains.borrow().is_empty(),
            "it drained a daemon it held"
        );
        // Idle at the next heal, it upgrades.
        *fake.turns.borrow_mut() = vec![0];
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id(NEXT)));
        assert_eq!(state(&fake.paths).upgraded, Some(last));
    }

    /// Turns that run through the whole busy wait, six hours or more after
    /// the last restart under running turns (or with none recorded), are
    /// restarted under, and that restart starts the clock again.
    #[test]
    fn turns_through_the_busy_wait_after_the_cooldown_are_restarted_under() {
        for last in [None, Some(crate::state::now() - COOLDOWN - 60)] {
            let (_root, fake) = running();
            let root = fake.paths.daemon_root();
            edit(&fake.paths, |saved| saved.upgraded = last);
            *fake.published.borrow_mut() = build(NEXT);
            *fake.turns.borrow_mut() = vec![1];
            let before = crate::state::now();
            heal(&fake.paths, &fake).unwrap();
            assert_eq!(current(&root), Some(id(NEXT)), "{last:?}");
            assert_eq!(fake.turns_at_restarts.borrow().last(), Some(&1));
            let upgraded = state(&fake.paths).upgraded;
            assert!(
                upgraded.is_some_and(|at| at >= before),
                "{last:?}: the restart under turns did not start the clock: {upgraded:?}"
            );
            // The next restart under turns waits for the new clock.
            let later = "261004-dddddddd";
            *fake.published.borrow_mut() = build(later);
            heal(&fake.paths, &fake).unwrap();
            assert_eq!(current(&root), Some(id(NEXT)), "{last:?}");
            assert_eq!(waiting(&fake), Waiting::Cooldown, "{last:?}");
        }
    }

    /// The hourly heal six hours after a restart under running turns checks
    /// the clock a few seconds before the time that restart recorded, since
    /// the restart saved it after its own check: that heal still restarts.
    #[test]
    fn turns_through_the_busy_wait_seconds_short_of_the_cooldown_are_restarted_under() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        let last = crate::state::now() - COOLDOWN + 5;
        edit(&fake.paths, |saved| saved.upgraded = Some(last));
        *fake.published.borrow_mut() = build(NEXT);
        *fake.turns.borrow_mut() = vec![1];
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id(NEXT)));
        assert_eq!(fake.turns_at_restarts.borrow().last(), Some(&1));
        assert!(state(&fake.paths).upgraded.is_some_and(|at| at > last));
    }

    /// A turn that starts between heal's last idle read and its drain, at
    /// the busy wait's deadline, is a restart under a running turn: inside
    /// the cooldown it holds the upgrade and ends the drain.
    #[test]
    fn a_turn_started_before_the_drain_at_the_deadline_inside_the_cooldown_holds() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        let last = crate::state::now() - 60;
        edit(&fake.paths, |saved| saved.upgraded = Some(last));
        *fake.published.borrow_mut() = build(NEXT);
        // Busy through the busy wait; then idle at the first read past its
        // deadline, the one before the drain, and busy at the read after it.
        *fake.turns.borrow_mut() = vec![1];
        *fake.turns_from.borrow_mut() = Some((fake.elapsed.get() + BUSY_WAIT, vec![0, 1]));
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        assert_eq!(waiting(&fake), Waiting::Cooldown);
        assert_eq!(
            *fake.drains.borrow(),
            [true, false],
            "the drain was not ended"
        );
        assert_eq!(state(&fake.paths).upgraded, Some(last));
    }

    /// A turn that starts between heal's last idle read and its drain, at
    /// the busy wait's deadline, six hours or more after the last restart
    /// under running turns: heal restarts under it, and that restart starts
    /// the clock.
    #[test]
    fn a_turn_started_before_the_drain_at_the_deadline_after_the_cooldown_is_restarted_under() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        *fake.published.borrow_mut() = build(NEXT);
        *fake.turns.borrow_mut() = vec![1];
        *fake.turns_from.borrow_mut() = Some((fake.elapsed.get() + BUSY_WAIT, vec![0, 1]));
        let before = crate::state::now();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id(NEXT)));
        assert_eq!(fake.turns_at_restarts.borrow().last(), Some(&1));
        assert_eq!(*fake.drains.borrow(), [true, false]);
        let upgraded = state(&fake.paths).upgraded;
        assert!(
            upgraded.is_some_and(|at| at >= before),
            "the restart under a turn did not start the clock: {upgraded:?}"
        );
    }

    /// A daemon too old to drain is read once more before its restart: a
    /// turn that started after the idle read makes the restart one under
    /// running turns, held inside the six hours and counted after them.
    #[test]
    fn a_daemon_too_old_to_drain_counts_a_turn_started_after_the_idle_read() {
        for last in [Some(crate::state::now() - 60), None] {
            let (_root, fake) = running();
            let root = fake.paths.daemon_root();
            edit(&fake.paths, |saved| saved.upgraded = last);
            *fake.published.borrow_mut() = build(NEXT);
            fake.drain_fails.set(true);
            *fake.turns.borrow_mut() = vec![0, 1];
            let before = crate::state::now();
            heal(&fake.paths, &fake).unwrap();
            let upgraded = state(&fake.paths).upgraded;
            match last {
                Some(last) => {
                    assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
                    assert_eq!(waiting(&fake), Waiting::Cooldown);
                    assert_eq!(upgraded, Some(last));
                }
                None => {
                    assert_eq!(current(&root), Some(id(NEXT)));
                    assert_eq!(fake.turns_at_restarts.borrow().last(), Some(&1));
                    assert!(
                        upgraded.is_some_and(|at| at >= before),
                        "the restart under a turn did not start the clock: {upgraded:?}"
                    );
                }
            }
        }
    }

    /// Finishing an interrupted update restarts the daemon without waiting
    /// for a moment no turn runs: with a turn running, that restart is one
    /// under running turns and starts the clock; at an idle moment it leaves
    /// the clock alone.
    #[test]
    fn finishing_an_interrupted_update_counts_a_restart_under_running_turns() {
        for turns in [1, 0] {
            let (_root, fake) = running();
            let root = fake.paths.daemon_root();
            put(&fake, NEXT, Some(NEXT), SIGNED).unwrap();
            let locked = Locked::require(&fake.paths, Duration::ZERO).unwrap();
            let mut saved = locked.load().unwrap();
            let (next, from) = (build(NEXT), restorable(&root, &saved));
            flip(&root, &locked, &mut saved, &next, OsStr::new(NEXT), from).unwrap();
            drop(locked);
            *fake.turns.borrow_mut() = vec![turns];
            let restarts = fake.restarts.get();
            let before = crate::state::now();
            heal(&fake.paths, &fake).unwrap();
            assert_eq!(fake.restarts.get(), restarts + 1, "{turns}");
            assert_eq!(current(&root), Some(id(NEXT)), "{turns}");
            let upgraded = state(&fake.paths).upgraded;
            if turns > 0 {
                assert!(
                    upgraded.is_some_and(|at| at >= before),
                    "the restart under a turn did not start the clock: {upgraded:?}"
                );
            } else {
                assert_eq!(upgraded, None, "an idle restart started the clock");
            }
        }
    }

    /// A repair that restarts a daemon whose executable no longer runs,
    /// while the service is up, skips the busy wait: with a turn running it
    /// is a restart under running turns and starts the clock; idle, it
    /// leaves the clock alone.
    #[test]
    fn a_repair_counts_a_restart_under_running_turns() {
        for turns in [1, 0] {
            let (_root, fake) = running();
            let root = fake.paths.daemon_root();
            crate::fixture::executable(&root.join("261002-bbbbbbbb").join(EXECUTABLE), FAILS);
            *fake.turns.borrow_mut() = vec![turns];
            let restarts = fake.restarts.get();
            let before = crate::state::now();
            heal(&fake.paths, &fake).unwrap();
            assert_eq!(fake.restarts.get(), restarts + 1, "{turns}: no repair");
            assert!(runs(&root, &state(&fake.paths)), "{turns}");
            let upgraded = state(&fake.paths).upgraded;
            if turns > 0 {
                assert!(
                    upgraded.is_some_and(|at| at >= before),
                    "the repair under a turn did not start the clock: {upgraded:?}"
                );
            } else {
                assert_eq!(upgraded, None, "an idle repair started the clock");
            }
        }
    }

    /// A restart that skips the busy wait, on a daemon that runs but whose
    /// status cannot be read, may interrupt turns: it counts as one under
    /// running turns. One on a daemon that does not run does not.
    #[test]
    fn a_restart_on_an_unreadable_running_daemon_counts_as_under_turns() {
        for stopped in [false, true] {
            let (_root, fake) = running();
            let root = fake.paths.daemon_root();
            put(&fake, NEXT, Some(NEXT), SIGNED).unwrap();
            let locked = Locked::require(&fake.paths, Duration::ZERO).unwrap();
            let mut saved = locked.load().unwrap();
            let (next, from) = (build(NEXT), restorable(&root, &saved));
            flip(&root, &locked, &mut saved, &next, OsStr::new(NEXT), from).unwrap();
            drop(locked);
            fake.fail_next_status.set(true);
            fake.stopped.set(stopped);
            let before = crate::state::now();
            let _ = heal(&fake.paths, &fake);
            let upgraded = state(&fake.paths).upgraded;
            if stopped {
                assert_eq!(
                    upgraded, None,
                    "a stopped daemon's restart started the clock"
                );
            } else {
                assert!(
                    upgraded.is_some_and(|at| at >= before),
                    "an unreadable running daemon's restart did not start the clock: {upgraded:?}"
                );
            }
        }
    }

    #[test]
    fn heal_promotes_the_installer_published_beside_a_build_that_stayed_up() {
        let (_root, fake) = running();
        let installer = fake.paths.installer();
        fs_err::create_dir_all(installer.parent().unwrap()).unwrap();
        fs_err::write(&installer, "old").unwrap();
        *fake.published.borrow_mut() = build(NEXT);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(fs_err::read_to_string(&installer).unwrap(), CANDIDATE);
        assert_eq!(state(&fake.paths).installer, Some(id(NEXT)));
        fs_err::write(&installer, "kept").unwrap();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(
            fs_err::read_to_string(&installer).unwrap(),
            "kept",
            "a no-op heal promotes nothing"
        );
    }

    #[test]
    fn heal_retries_a_failed_promotion_on_the_same_build() {
        let (_root, fake) = running();
        let installer = fake.paths.installer();
        fs_err::create_dir_all(installer.parent().unwrap()).unwrap();
        fs_err::write(&installer, "old").unwrap();
        *fake.published.borrow_mut() = build(NEXT);
        *fake.installer.borrow_mut() = "#!/bin/sh\nexit 3\n";
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert_eq!(fs_err::read_to_string(&installer).unwrap(), "old");
        *fake.installer.borrow_mut() = CANDIDATE;
        const LATER: &str = "261004-dddddddd";
        edit(&fake.paths, |saved| saved.rejected.push(id(LATER)));
        *fake.published.borrow_mut() = build(LATER);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert_eq!(fs_err::read_to_string(&installer).unwrap(), CANDIDATE);
        assert_eq!(state(&fake.paths).installer, Some(id(NEXT)));
    }

    #[test]
    fn heal_keeps_the_installer_after_a_rollback_or_when_the_candidate_cannot_read_the_state() {
        for (crash, candidate) in [
            (true, CANDIDATE),
            (false, "#!/bin/sh\nexit 3\n"),
            (false, "#!/bin/sh\necho 0.1.0\n"),
        ] {
            let (_root, fake) = running();
            let installer = fake.paths.installer();
            fs_err::create_dir_all(installer.parent().unwrap()).unwrap();
            fs_err::write(&installer, "old").unwrap();
            *fake.published.borrow_mut() = build(NEXT);
            *fake.installer.borrow_mut() = candidate;
            if crash {
                fake.crashing.borrow_mut().push(id(NEXT));
            }
            assert_eq!(
                heal(&fake.paths, &fake).is_err(),
                crash,
                "a rollback is reported"
            );
            assert_eq!(
                fs_err::read_to_string(&installer).unwrap(),
                "old",
                "{candidate}"
            );
            assert_eq!(state(&fake.paths).installer, None, "{candidate}");
            let left: Vec<_> = fs_err::read_dir(installer.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(left, ["river-pilot-installer"], "{candidate}");
        }
    }

    #[test]
    fn heal_keeps_current_installer_when_rollback_candidate_lacks_direct_https_without_gh() {
        let (_root, fake) = running();
        let installer = fake.paths.installer();
        fs_err::create_dir_all(installer.parent().unwrap()).unwrap();
        fs_err::write(&installer, "https-capable-helper").unwrap();
        // Same-day rollback target carrying a legacy `gh`-dependent installer.
        const SAME_DAY_ROLLBACK: &str = "261002-cccccccc";
        *fake.published.borrow_mut() = build(SAME_DAY_ROLLBACK);
        *fake.installer.borrow_mut() = LEGACY_CANDIDATE;
        fake.allow_legacy_gh.set(false);

        heal(&fake.paths, &fake).unwrap();
        assert_eq!(
            current(&fake.paths.daemon_root()),
            Some(id(SAME_DAY_ROLLBACK)),
            "daemon rollback still succeeds"
        );
        assert_eq!(
            fs_err::read_to_string(&installer).unwrap(),
            "https-capable-helper",
            "must retain the HTTPS-capable helper when gh is absent or unauthenticated"
        );
        assert_eq!(state(&fake.paths).installer, None);

        // On a host where `gh` IS authenticated for this repository, the legacy helper still promotes.
        fake.allow_legacy_gh.set(true);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(
            fs_err::read_to_string(&installer).unwrap(),
            LEGACY_CANDIDATE
        );
        assert_eq!(state(&fake.paths).installer, Some(id(SAME_DAY_ROLLBACK)));
    }

    #[test]
    fn heal_skips_quietly_on_rate_limit_without_recording_error() {
        let (_root, fake) = running();
        fake.rate_limited.set(true);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(
            current(&fake.paths.daemon_root()),
            Some(id("261002-bbbbbbbb"))
        );
        assert_eq!(state(&fake.paths).error, None);
        assert_eq!(state(&fake.paths).failed_check, None);
    }

    #[test]
    fn heal_never_installs_a_daemon_the_published_desktop_cannot_reach() {
        for probe in ["echo '{\"linkLevel\":3}'", "exit 0"] {
            let (_root, fake) = running();
            *fake.published.borrow_mut() = build(NEXT);
            *fake.script.borrow_mut() = format!("#!/bin/sh\n{probe}\n").leak();
            heal(&fake.paths, &fake).unwrap();
            assert_eq!(
                current(&fake.paths.daemon_root()),
                Some(id("261002-bbbbbbbb"))
            );
            assert_eq!(waiting(&fake), Waiting::LinkLevel, "{probe}");
        }
    }

    #[test]
    fn the_first_auto_upgrade_of_a_hand_swapped_vm_rolls_back_to_its_hand_named_build() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        for clutter in ["staged-old", "live-older"] {
            fs_err::create_dir_all(root.join(clutter)).unwrap();
        }
        hand_named(&root, "staged-2ba924f7");
        edit(&fake.paths, |saved| *saved = State::default());
        *fake.published.borrow_mut() = build(NEXT);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(waiting(&fake), Waiting::Unrestorable);
        let hand = root.join("staged-2ba924f7");
        fs_err::write(hand.join(BUILD_ID), "261002-bbbbbbbb\n").unwrap();
        fake.crashing.borrow_mut().push(id(NEXT));
        let error = format!("{:#}", heal(&fake.paths, &fake).unwrap_err());
        assert!(error.contains("restored 261002-bbbbbbbb"), "{error}");
        assert_eq!(current_directory(&root).as_deref(), Some("staged-2ba924f7"));
        assert!(root.join("staged-old").exists() && root.join("live-older").exists());
        assert!(state(&fake.paths).upgraded.is_none(), "no cooldown");
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current_directory(&root).as_deref(), Some("staged-2ba924f7"));
        assert_eq!(waiting(&fake), Waiting::Rejected);
    }

    /// A desktop's `river-pilot daemon install` points `current` at a directory
    /// named after the binary's hash, and a published desktop's leaves its
    /// build's id beside the daemon: heal goes by that id. The build the
    /// channel publishes is current, so heal leaves the client's install
    /// alone; without the id it cannot tell, and replaces it.
    #[test]
    fn heal_goes_by_the_build_a_client_install_names_beside_its_daemon() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        hand_named(&root, "00c149c2574e3cc2");
        let client = root.join("00c149c2574e3cc2");
        fs_err::write(client.join(BUILD_ID), format!("{NEXT}\n")).unwrap();
        fs_err::write(client.join(BUILD_TIMESTAMP), "1791060000\n").unwrap();
        *fake.published.borrow_mut() = build(NEXT);
        fake.published_timestamp.set(Some(1_791_060_000));
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(waiting(&fake), Waiting::Current);
        assert_eq!(
            current_directory(&root).as_deref(),
            Some("00c149c2574e3cc2")
        );

        // An earlier same-day channel build must NOT replace a newer
        // client-installed daemon whose SSH install wrote build-timestamp,
        // even when unsigned release metadata omits build_timestamp (archive
        // timestamp check in place() still sees current via current_build()).
        const SAME_DAY_EARLIER: &str = "261003-aaaaaaaa";
        *fake.published.borrow_mut() = build(SAME_DAY_EARLIER);
        fake.published_timestamp.set(Some(1_791_050_000));
        let fetches_before = fake.fetches.get();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(waiting(&fake), Waiting::Current);
        assert_eq!(
            current_directory(&root).as_deref(),
            Some("00c149c2574e3cc2")
        );
        assert_eq!(fake.fetches.get(), fetches_before);

        // Even when unsigned mirror/release metadata omits build_timestamp,
        // heal() fetches the signed archive and place() resolves the hash-named
        // SSH-installed daemon via current_build(), refusing the same-day downgrade.
        fake.published_timestamp.set(None);
        fake.archive_timestamp_override
            .set(Some(Some(1_791_050_000)));
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(
            current_directory(&root).as_deref(),
            Some("00c149c2574e3cc2")
        );
        assert!(
            state(&fake.paths)
                .error
                .as_deref()
                .is_some_and(|e| e.contains("older than the installed")),
            "{:?}",
            state(&fake.paths).error
        );
        assert_eq!(state(&fake.paths).staged, None);
        fake.archive_timestamp_override.set(None);

        // Even when stage() is called directly with an earlier same-day signed
        // archive (no release_timestamp), place() resolves the hash-named
        // SSH-installed daemon via current_build() and refuses the downgrade.
        let earlier_archive = signed_with_timestamp(RUNS, SAME_DAY_EARLIER, Some(1_791_050_000));
        let err = stage(
            &fake.paths,
            &fake,
            &build(SAME_DAY_EARLIER),
            &earlier_archive,
            SIGNED,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("older than the installed"), "{err}");
        assert_eq!(
            current_directory(&root).as_deref(),
            Some("00c149c2574e3cc2")
        );

        // Cached staged build B from before an SSH upload of newer same-day
        // build C must NOT be reused by heal() or place() even if unsigned
        // channel metadata omits or inflates B's timestamp.
        let stale_dir = root.join(SAME_DAY_EARLIER);
        fs_err::create_dir_all(&stale_dir).unwrap();
        fs_err::write(stale_dir.join(EXECUTABLE), RUNS).unwrap();
        fs_err::write(stale_dir.join(BUILD_ID), format!("{SAME_DAY_EARLIER}\n")).unwrap();
        fs_err::write(stale_dir.join(BUILD_TIMESTAMP), "1791050000\n").unwrap();
        edit(&fake.paths, |saved| {
            saved.staged = Some(Staged {
                build: build(SAME_DAY_EARLIER),
                notes: None,
                over: None,
                directory: Some(SAME_DAY_EARLIER.to_owned()),
            });
        });
        // Case A: channel metadata omits build_timestamp.
        *fake.published.borrow_mut() = build(SAME_DAY_EARLIER);
        fake.published_timestamp.set(None);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(waiting(&fake), Waiting::Current);
        assert_eq!(
            current_directory(&root).as_deref(),
            Some("00c149c2574e3cc2")
        );
        assert_eq!(state(&fake.paths).staged, None);

        // Case B: cached stage present while channel advertises a forged newer
        // timestamp for B — reuse gate rejects the cached stage, and place()
        // refuses the mismatched/older archive.
        edit(&fake.paths, |saved| {
            saved.staged = Some(Staged {
                build: build(SAME_DAY_EARLIER),
                notes: None,
                over: None,
                directory: Some(SAME_DAY_EARLIER.to_owned()),
            });
        });
        fake.published_timestamp.set(Some(1_791_099_999));
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(waiting(&fake), Waiting::Current);
        assert_eq!(
            current_directory(&root).as_deref(),
            Some("00c149c2574e3cc2")
        );
        assert_eq!(state(&fake.paths).staged, None);

        // Case C: place() early cached return also refuses to reuse stale stage.
        edit(&fake.paths, |saved| {
            saved.staged = Some(Staged {
                build: build(SAME_DAY_EARLIER),
                notes: None,
                over: None,
                directory: Some(SAME_DAY_EARLIER.to_owned()),
            });
        });
        let err = stage(
            &fake.paths,
            &fake,
            &build(SAME_DAY_EARLIER),
            &earlier_archive,
            SIGNED,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("older than the installed"), "{err}");
        let _ = fs_err::remove_dir_all(&stale_dir);
        edit(&fake.paths, |saved| saved.staged = None);

        // Restore NEXT before verifying that removing build-id lets heal replace it.
        *fake.published.borrow_mut() = build(NEXT);
        fake.published_timestamp.set(Some(1_791_060_000));

        fs_err::remove_file(client.join(BUILD_ID)).unwrap();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id(NEXT)), "replaced by the same build");
    }

    /// A client install of a build dated later than the channel's, as a
    /// desktop on main leaves on a host whose installer follows release, is
    /// current once the build is named beside its daemon: heal never puts
    /// the channel's older build in its place, with an install recorded or
    /// none. Unnamed, heal cannot tell, and with a record it does.
    #[test]
    fn heal_never_replaces_a_client_install_of_a_later_build_with_the_channels_older_one() {
        for recorded in [true, false] {
            let (_root, fake) = running();
            let root = fake.paths.daemon_root();
            if !recorded {
                edit(&fake.paths, |saved| *saved = State::default());
            }
            hand_named(&root, "00c149c2574e3cc2");
            let client = root.join("00c149c2574e3cc2");
            fs_err::write(client.join(BUILD_ID), format!("{NEXT}\n")).unwrap();
            *fake.published.borrow_mut() = build("261002-bbbbbbbb");
            heal(&fake.paths, &fake).unwrap();
            assert_eq!(waiting(&fake), Waiting::Current, "recorded: {recorded}");
            assert_eq!(
                current_directory(&root).as_deref(),
                Some("00c149c2574e3cc2"),
                "recorded: {recorded}"
            );
            if recorded {
                fs_err::remove_file(client.join(BUILD_ID)).unwrap();
                heal(&fake.paths, &fake).unwrap();
                assert_eq!(
                    current(&root),
                    Some(id("261002-bbbbbbbb")),
                    "unnamed, the older build replaces it"
                );
            }
        }
    }

    #[test]
    fn heal_holds_an_upgrade_while_an_older_client_is_connected_and_names_it() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        *fake.published.borrow_mut() = build(NEXT);
        fake.clients.borrow_mut().push(("Mac".into(), 1));
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        let upgrade = state(&fake.paths).upgrade.unwrap();
        assert_eq!(
            (upgrade.waiting, upgrade.held_by.as_deref()),
            (Waiting::LinkLevel, Some("Mac"))
        );
        fake.clients.borrow_mut()[0].1 = 2;
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id(NEXT)));
    }

    #[test]
    fn heal_waits_for_running_agent_turns_to_end_before_it_upgrades() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        *fake.turns.borrow_mut() = vec![2, 1, 0, 1, 0];
        let ensures = fake.ensures.get();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert_eq!(fake.pauses.get(), 1);
        assert_eq!(fake.turns_at_restarts.borrow().last(), Some(&0));
        assert_eq!(fake.ensures.get() - ensures, 1, "units written once");
    }

    #[test]
    fn a_daemon_that_stops_during_the_busy_wait_is_repaired_at_once() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        *fake.turns.borrow_mut() = vec![1];
        fake.stop_after_pauses.set(Some(1));
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert_eq!(fake.pauses.get(), 1);
    }

    #[test]
    fn a_turn_that_never_ends_holds_the_upgrade_only_for_the_busy_wait() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        *fake.turns.borrow_mut() = vec![1];
        let before = fake.elapsed.get();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        let waited = *fake.elapsed_at_restarts.borrow().last().unwrap() - before;
        assert!(
            waited >= BUSY_WAIT && waited <= BUSY_WAIT + 2 * STATUS_TAKES,
            "{waited:?}"
        );
    }

    /// A turn can start between heal's last idle status read and the
    /// restart: heal drains the daemon, so none starts after it, and waits
    /// for one that started before.
    #[test]
    fn heal_drains_the_daemon_so_no_turn_starts_between_its_last_idle_read_and_the_restart() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        // Idle; then, read again after the drain, a turn that started just
        // before it; then idle again.
        *fake.turns.borrow_mut() = vec![0, 1, 0];
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert_eq!(
            fake.turns_at_restarts.borrow().last(),
            Some(&0),
            "the daemon restarts with no turn running"
        );
        assert_eq!(*fake.drains.borrow(), [true, false, true, false]);
    }

    /// A status read that fails after the drain may hide a turn: heal ends
    /// the drain and waits, rather than restart under it.
    #[test]
    fn a_status_read_that_fails_after_the_drain_holds_the_upgrade() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        fake.status_fails_after_drain.set(true);
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert_eq!(
            *fake.drains.borrow(),
            [true, false, true, false],
            "the failed read ended the drain, and heal drained again before the restart"
        );
    }

    /// Heal waits for running turns without draining the daemon, so new
    /// turns start as usual while it waits; it drains only once a read finds
    /// no turn.
    #[test]
    fn new_turns_start_as_usual_while_heal_waits_for_running_ones() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        *fake.turns.borrow_mut() = vec![1, 2, 1, 0];
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert!(fake.pauses.get() >= 1);
        assert!(
            fake.drained_at_pauses.borrow().iter().all(|held| !held),
            "no drain is held while heal waits: {:?}",
            fake.drained_at_pauses.borrow()
        );
        assert_eq!(*fake.drains.borrow(), [true, false]);
    }

    /// At the busy wait's end, heal drains and restarts the daemon under the
    /// turns still running, so no new one starts in between.
    #[test]
    fn at_the_busy_waits_end_heal_drains_and_restarts_under_running_turns() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        *fake.turns.borrow_mut() = vec![1];
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert_eq!(fake.turns_at_restarts.borrow().last(), Some(&1));
        assert!(fake.drained_at_pauses.borrow().iter().all(|held| !held));
        assert_eq!(
            *fake.drains.borrow(),
            [true, false],
            "drained only for the restart"
        );
    }

    /// A drain that fails on a daemon that can drain holds the upgrade
    /// before the deadline, as a running turn does; at the deadline heal
    /// restarts as before.
    #[test]
    fn a_failed_drain_holds_the_upgrade_until_the_deadline() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        fake.drain_errs.set(true);
        let before = fake.elapsed.get();
        let restarts = fake.restarts.get();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert!(
            fake.pauses.get() > 1,
            "heal retried the drain between pauses"
        );
        let waited = *fake.elapsed_at_restarts.borrow().last().unwrap() - before;
        assert!(
            waited >= BUSY_WAIT,
            "heal held the upgrade until the deadline: {waited:?}"
        );
        assert_eq!(
            fake.restarts.get(),
            restarts + 1,
            "the deadline restarts it once"
        );
    }

    /// An installer newer than the daemon it heals: the daemon cannot
    /// drain, so heal upgrades it as before, at once.
    #[test]
    fn heal_upgrades_a_daemon_too_old_to_drain_as_before() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        fake.drain_fails.set(true);
        *fake.turns.borrow_mut() = vec![0, 1];
        let before = fake.elapsed.get();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&fake.paths.daemon_root()), Some(id(NEXT)));
        assert_eq!(*fake.drains.borrow(), [true]);
        assert_eq!(fake.pauses.get(), 0);
        let waited = *fake.elapsed_at_restarts.borrow().last().unwrap() - before;
        assert!(waited <= 2 * STATUS_TAKES, "{waited:?}");
    }

    /// A restart that fails after a drain ends the drain, so the daemon
    /// admits turns again at once.
    #[test]
    fn a_failed_restart_after_a_drain_ends_the_drain() {
        let (_root, fake) = running();
        *fake.published.borrow_mut() = build(NEXT);
        fake.restart_fails.set(true);
        let _ = heal(&fake.paths, &fake);
        assert_eq!(fake.drains.borrow().first(), Some(&true));
        assert_eq!(fake.drains.borrow().last(), Some(&false));
    }

    /// `System.drain_daemon`, run again while the script a test just wrote is
    /// busy: a test thread that spawned a process meanwhile holds the
    /// script's write descriptor until that process execs (ETXTBSY).
    #[cfg(unix)]
    fn drain_script(root: &Path) -> Result<Drained> {
        loop {
            match System.drain_daemon(root) {
                Err(error)
                    if error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|io| io.kind() == std::io::ErrorKind::ExecutableFileBusy)
                    }) =>
                {
                    std::thread::yield_now();
                }
                drained => return drained,
            }
        }
    }

    /// `drain_daemon` runs the installed daemon's own `drain`, which holds
    /// the drain until its hold is dropped; a daemon too old to drain is
    /// told apart from a drain that failed.
    #[cfg(unix)]
    #[test]
    fn drain_holds_the_daemons_own_drain_and_tells_one_too_old_to_drain_from_a_failure() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join("current");
        std::fs::create_dir_all(&current).unwrap();
        let daemon = current.join(EXECUTABLE);
        let pid = root.path().join("pid");
        let write = |script: &str| {
            std::fs::write(&daemon, script).unwrap();
            std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        write(&format!(
            "#!/bin/sh\n[ \"$1\" = drain ] || exit 2\necho $$ > {}\necho '{{\"draining\":true}}'\nexec cat >/dev/null\n",
            pid.display()
        ));
        let alive = |pid: &str| {
            Command::new("kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        let held = drain_script(root.path()).unwrap();
        let pid = std::fs::read_to_string(&pid).unwrap();
        let pid = pid.trim();
        assert!(alive(pid), "the drain holds while its hold lives");
        drop(held);
        assert!(!alive(pid), "dropping the hold ended the drain's process");
        let unsupported = |result: Result<Drained>| matches!(result, Ok(Drained::Unsupported));
        write("#!/bin/sh\necho \"error: unrecognized subcommand '$1'\" >&2\nexit 2\n");
        assert!(
            unsupported(drain_script(root.path())),
            "an executable too old"
        );
        write("#!/bin/sh\necho '{\"error\":\"unknown control command \\\"drain\\\"\"}'\nexit 1\n");
        assert!(unsupported(drain_script(root.path())), "a daemon too old");
        write("#!/bin/sh\necho \"error: connecting to the socket\" >&2\nexit 1\n");
        assert!(drain_script(root.path()).is_err(), "a drain that failed");
        write("#!/bin/sh\necho '{\"error\":\"store is busy\"}'\nexit 1\n");
        assert!(
            drain_script(root.path()).is_err(),
            "a refusal for another reason"
        );
    }

    /// A drain that closes its output without answering and stays alive
    /// has failed: its process is ended and reaped at once, so heal goes on
    /// to its busy wait instead of waiting on it.
    #[cfg(unix)]
    #[test]
    fn a_drain_that_closes_its_output_and_stays_alive_is_ended_and_fails() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join("current");
        std::fs::create_dir_all(&current).unwrap();
        let daemon = current.join(EXECUTABLE);
        let pid = root.path().join("pid");
        std::fs::write(
            &daemon,
            format!(
                "#!/bin/sh\necho $$ > {}\nexec >&-\nexec sleep 120\n",
                pid.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        assert!(drain_script(root.path()).is_err(), "a drain that failed");
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the drain's process was ended, not waited on: {:?}",
            started.elapsed()
        );
        let pid = std::fs::read_to_string(&pid).unwrap();
        let alive = Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the drain's process is gone");
    }

    #[test]
    fn the_busy_wait_counts_turns_this_daemon_runs_and_falls_back_to_all_running() {
        let status = |threads| serde_json::json!({ "threads": threads });
        let both = status(serde_json::json!({"running": 3, "turns": 0}));
        assert_eq!(running_turns(&both), 0);
        let older = status(serde_json::json!({"running": 3}));
        assert_eq!(running_turns(&older), 3);
        assert_eq!(running_turns(&serde_json::json!({})), 0);
    }

    #[test]
    fn daemon_heal_and_stage_block_same_day_downgrade_and_allow_same_day_upgrade_by_timestamp() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        // Stamp the running 261002-bbbbbbbb build with a build-timestamp.
        fs_err::write(
            root.join("261002-bbbbbbbb").join(BUILD_TIMESTAMP),
            "1790980000\n",
        )
        .unwrap();

        // An earlier same-day build must NOT replace it during heal or stage.
        const SAME_DAY_OLDER: &str = "261002-aaaaaaaa";
        *fake.published.borrow_mut() = build(SAME_DAY_OLDER);
        fake.published_timestamp.set(Some(1_790_970_000));
        let fetches_before = fake.fetches.get();
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
        assert_eq!(waiting(&fake), Waiting::Current);
        assert_eq!(fake.fetches.get(), fetches_before);

        let older_archive = signed_with_timestamp(RUNS, SAME_DAY_OLDER, Some(1_790_970_000));
        let err = stage(
            &fake.paths,
            &fake,
            &build(SAME_DAY_OLDER),
            &older_archive,
            SIGNED,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("older than the installed"), "{err}");

        // A later same-day build upgrades cleanly and persists build-timestamp on disk.
        const SAME_DAY_NEWER: &str = "261002-cccccccc";
        *fake.published.borrow_mut() = build(SAME_DAY_NEWER);
        fake.published_timestamp.set(Some(1_790_990_000));
        heal(&fake.paths, &fake).unwrap();
        assert_eq!(current(&root), Some(id(SAME_DAY_NEWER)));
        assert_eq!(current_timestamp(&root), Some(1_790_990_000));
    }

    #[test]
    fn forged_release_timestamp_targeting_legacy_or_mismatched_daemon_archive_is_rejected() {
        let (_root, fake) = running();
        let root = fake.paths.daemon_root();
        fs_err::write(
            root.join("261002-bbbbbbbb").join(BUILD_TIMESTAMP),
            "1790980000\n",
        )
        .unwrap();

        // Untimestamped legacy signed archive paired with a forged newer release_timestamp.
        const LEGACY_SAME_DAY: &str = "261002-aaaaaaaa";
        let legacy_archive = signed_with_timestamp(RUNS, LEGACY_SAME_DAY, None);
        let locked = Locked::require(&fake.paths, Duration::ZERO).unwrap();
        let mut st = locked.load().unwrap();
        let err = place(
            &fake.paths,
            &fake,
            &locked,
            &mut st,
            &build(LEGACY_SAME_DAY),
            Some(1_790_999_999),
            &legacy_archive,
            &|| Ok(()),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("carries no build timestamp"), "{err}");
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));

        // Signed archive whose embedded timestamp disagrees with release_timestamp.
        let mismatched_archive = signed_with_timestamp(RUNS, LEGACY_SAME_DAY, Some(1_790_970_000));
        let err = place(
            &fake.paths,
            &fake,
            &locked,
            &mut st,
            &build(LEGACY_SAME_DAY),
            Some(1_790_999_999),
            &mismatched_archive,
            &|| Ok(()),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("carries build timestamp"), "{err}");
        assert_eq!(current(&root), Some(id("261002-bbbbbbbb")));
    }

    #[test]
    fn legacy_daemon_archive_reader_accepts_new_archive_with_build_timestamp_entry() {
        let new_archive = signed_with_timestamp(RUNS, "261208-2a6597da", Some(1_796_740_000));
        // Simulates a pre-change installer: reads only build-id and unpacks the
        // tarball without knowing about build-timestamp.
        assert_eq!(
            archive_build_id(&new_archive).unwrap(),
            id("261208-2a6597da")
        );
        let dir = tempfile::tempdir().unwrap();
        let unpacked = dir.path().join("unpacked");
        fs_err::create_dir_all(&unpacked).unwrap();
        tar::Archive::new(GzDecoder::new(Cursor::new(&new_archive)))
            .unpack(&unpacked)
            .unwrap();
        assert!(unpacked.join(EXECUTABLE).is_file());
        assert_eq!(
            fs_err::read_to_string(unpacked.join(BUILD_ID))
                .unwrap()
                .trim(),
            "261208-2a6597da"
        );
        assert_eq!(
            fs_err::read_to_string(unpacked.join(BUILD_TIMESTAMP))
                .unwrap()
                .trim(),
            "1796740000"
        );
    }
}
