//! The daemon on this machine, which the window is a client of. It owns
//! this machine's threads and links to every other host; the app only
//! opens a session with it on its control socket, starting it first when
//! nothing answers there.

use std::{
    ffi::OsString,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use river_pilot_core::{
    link::{
        Link, SHARED_CLIENT, Side, Transport,
        tail::{TAIL, TURNS},
    },
    remote_control::computer_name,
    session::HOSTS_CAPABILITY,
};
use river_pilot_daemon::Dirs;
use river_pilot_daemon::ipc::AsyncLocalStream;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    time::timeout,
};
use tracing::{info, warn};

use crate::platform::{TauriEvents, TauriPlatform};

const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How often a launch that waits on its daemon restarts the clock an
/// installer supervising an update holds it to.
const LAUNCH_TOUCH: Duration = Duration::from_secs(30);
/// How long a daemon that has been asked `status` gets to finish its
/// answer before it counts as one that has answered nothing: as long as a
/// control call waits (`river_pilot_daemon::control::call`).
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether this launch waits, past `START_TIMEOUT`, on a daemon that holds
/// the control socket and has not answered yet. The startup screen asks:
/// that wait has a living daemon behind it, and is no stall.
static STARTING: AtomicBool = AtomicBool::new(false);

/// Whether this renamed side-by-side desktop window owns the isolated daemon it
/// started (and therefore must stop it cleanly on quit so no orphan remains).
static OWNS_ISOLATED_DAEMON: AtomicBool = AtomicBool::new(false);

/// True only when `app::run()` auto-assigned an isolated profile root for this
/// renamed instance (no explicit `RIVER_PILOT_HOME`, `RIVER_PILOT_DATA_DIR`,
/// `RIVER_PILOT_CONFIG_DIR`, or `RIVER_PILOT_HUB_COMMAND` override).
static AUTO_ISOLATED_PROFILE: AtomicBool = AtomicBool::new(false);

/// Ensures [`stop_owned_daemon`] runs at most once across quit/exit/signal paths.
static STOPPING_OWNED: AtomicBool = AtomicBool::new(false);

pub fn set_auto_isolated_profile(isolated: bool) {
    AUTO_ISOLATED_PROFILE.store(isolated, Ordering::Release);
}

pub fn owns_isolated_daemon() -> bool {
    OWNS_ISOLATED_DAEMON.load(Ordering::Acquire)
}

/// Stops the isolated daemon started by this renamed side-by-side desktop
/// window, leaving the default installation's daemon completely untouched.
pub fn stop_owned_daemon() {
    if !owns_isolated_daemon() || STOPPING_OWNED.swap(true, Ordering::AcqRel) {
        return;
    }
    let dirs = match Dirs::from_env() {
        Ok(dirs) => dirs,
        Err(error) => {
            warn!(error = %format!("{error:#}"), "resolving isolated daemon directories on quit");
            return;
        }
    };
    info!(
        socket = %dirs.socket.display(),
        "stopping renamed instance's isolated river-pilot-daemon on quit"
    );
    if let Err(error) = river_pilot_daemon::control::stop(&dirs) {
        warn!(
            socket = %dirs.socket.display(),
            error = %format!("{error:#}"),
            "stopping renamed instance's isolated river-pilot-daemon"
        );
    }
}

pub fn daemon_starting() -> bool {
    STARTING.load(Ordering::Relaxed)
}

/// What the window's daemon (`Bound`), starting, waits for: another
/// process of this app, such as the daemon before it on its way out,
/// letting the store go (`river_pilot_daemon::run::waiting_for_store`). It waits
/// as long as that takes, so a window says what it waits on rather than a
/// bare "connecting". Read from the store the window is bound to, which a
/// window can share with a daemon of another profile.
pub async fn daemon_waiting() -> Option<String> {
    if client_only() {
        return None;
    }
    let root = bound().await.ok()?.root;
    tokio::task::spawn_blocking(move || river_pilot_daemon::run::waiting_for_store(&root))
        .await
        .ok()
        .flatten()
}

/// An explicitly isolated window does not own this machine's installation.
/// A stdio attachment alone can still be the ordinary local Linux window.
pub fn client_only() -> bool {
    std::env::var_os("RIVER_PILOT_CLIENT_ONLY").is_some()
}

fn command_transport(command: Option<OsString>, client_only: bool) -> Result<Option<Transport>> {
    ensure!(
        !client_only || command.is_some(),
        "RIVER_PILOT_CLIENT_ONLY requires RIVER_PILOT_HUB_COMMAND"
    );
    command
        .map(|command| {
            let command = command
                .to_str()
                .context("RIVER_PILOT_HUB_COMMAND is not UTF-8")?;
            let argv: Vec<String> = serde_json::from_str(command)
                .context("RIVER_PILOT_HUB_COMMAND is not a JSON array")?;
            ensure!(
                argv.first().is_some_and(|program| !program.is_empty()),
                "RIVER_PILOT_HUB_COMMAND must name a program"
            );
            Ok(Transport::Command { argv })
        })
        .transpose()
}

/// Opens an app session. A stdio command never starts a local daemon; only
/// the ordinary socket attachment reconciles this machine's daemon build.
pub async fn connect(events: TauriEvents, platform: TauriPlatform) -> Result<Arc<Link>> {
    let transport =
        match command_transport(std::env::var_os("RIVER_PILOT_HUB_COMMAND"), client_only())? {
            Some(transport) => transport,
            None => {
                if AUTO_ISOLATED_PROFILE.load(Ordering::Acquire) && !client_only() {
                    OWNS_ISOLATED_DAEMON.store(true, Ordering::Release);
                }
                let dirs = Dirs::from_env()?;
                let running = ensure_running(&dirs).await;
                STARTING.store(false, Ordering::Relaxed);
                running?;
                let exe = std::env::current_exe().context("finding the app's own binary")?;
                Transport::Command {
                    argv: vec![
                        exe.to_string_lossy().into_owned(),
                        "daemon".to_owned(),
                        "link".to_owned(),
                    ],
                }
            }
        };
    let capabilities = app_capabilities(client_only());
    let client = Link::start(
        computer_name(),
        transport,
        Side {
            host: String::new(),
            name: String::new(),
            capabilities,
            events: Arc::new(events),
            platform: Arc::new(platform),
            handler: None,
            broadcast: None,
        },
        tauri::async_runtime::handle().inner(),
    );
    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    while !client.connected() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(client)
}

/// What the window's hello names: what it understands, that it tells its daemon what its
/// Simulator pane shows (`simulator::lifecycle`) and supports simulator consent
/// (`simulator::permissions`), and, for a shared daemon's client, that it is one.
fn app_capabilities(client_only: bool) -> Vec<String> {
    let mut capabilities: Vec<String> = [
        HOSTS_CAPABILITY,
        TAIL,
        TURNS,
        river_pilot_core::link::DELTA_REV,
        river_pilot_core::link::wire::DELTA_TOOL,
        river_pilot_core::link::TRANSCRIPT_STALE_REBUILD,
        river_pilot_core::link::TRANSCRIPT_STALE_RESET,
        river_pilot_core::link::FORK_COPY_FILTER,
        river_pilot_core::link::RIVER_PILOT_EVENTS,
        river_pilot_core::simulator::lifecycle::LIFECYCLE_CAPABILITY,
        river_pilot_core::simulator::permissions::CONSENT_CAPABILITY,
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(window_capabilities())
    .collect();
    if client_only {
        capabilities.push(SHARED_CLIENT.to_owned());
    }
    capabilities
}

/// What the window's own code does that its daemon tailors its answers to,
/// as its hello names them: the list the window's code asks too
/// (`src/windowCapabilities.ts`), so the hello says the window does each
/// exactly when it does, such as parking an edit its host answers may have
/// run (`link::PARKS_MAY_HAVE_RUN`).
fn window_capabilities() -> Vec<String> {
    serde_json::from_str(include_str!("../../src/windowCapabilities.json"))
        .expect("windowCapabilities.json is a list of names")
}

/// The daemon this window is bound to: the control socket and data
/// directory of the daemon it links to, as the program it links through
/// resolves them in its own environment. Every history command goes to
/// this daemon, never to the default socket: a source build attached to
/// the installed daemon (the Linux launcher's `RIVER_PILOT_HUB_COMMAND`) follows
/// the installed daemon's deletion, and one on its own daemon its own.
#[derive(Clone, Debug, PartialEq)]
pub struct Bound {
    socket: std::path::PathBuf,
    root: std::path::PathBuf,
    /// The program the window links through, `link` dropped, when the
    /// environment names one: `start` starts that daemon.
    program: Option<Vec<String>>,
}

/// The window's daemon, resolved once it resolves.
static BOUND: tokio::sync::OnceCell<Bound> = tokio::sync::OnceCell::const_new();

/// How long the program the window links through gets to say where its
/// daemon is.
const DIRS_TIMEOUT: Duration = Duration::from_secs(10);

async fn bound() -> Result<Bound> {
    BOUND
        .get_or_try_init(|| {
            bound_from(std::env::var("RIVER_PILOT_HUB_COMMAND").ok(), client_only())
        })
        .await
        .cloned()
}

/// `bound` from the window's hub command and whether it is client-only. A
/// client-only window owns no daemon on this computer, even one its command
/// reaches here (a shared account on this machine): its history is not this
/// computer's to delete or restart, so nothing is asked of its program.
async fn bound_from(command: Option<String>, client_only: bool) -> Result<Bound> {
    if client_only {
        return Err(NotLocal(
            "this client-only window manages no daemon on this computer".to_owned(),
        )
        .into());
    }
    match command {
        Some(command) => {
            bound_through(
                serde_json::from_str(&command)
                    .context("RIVER_PILOT_HUB_COMMAND is not a JSON array")?,
            )
            .await
        }
        None => {
            let dirs = Dirs::from_env()?;
            Ok(Bound {
                socket: dirs.socket,
                root: dirs.root,
                program: None,
            })
        }
    }
}

/// The daemon `argv`, the window's hub command, links to: the same program
/// with `dirs` for `link`, in the same environment, says where it is. Only
/// a daemon's `link` on this computer binds the window: anything else (a
/// test's transport, a program on another machine) has no deletion of
/// this computer's history to follow.
async fn bound_through(argv: Vec<String>) -> Result<Bound> {
    let Some((last, program)) = argv.split_last() else {
        anyhow::bail!("RIVER_PILOT_HUB_COMMAND is empty");
    };
    let Some((executable, args)) = program.split_first().filter(|_| last == "link") else {
        return Err(NotLocal(format!(
            "this window links through {argv:?}, not a daemon's `link`"
        ))
        .into());
    };
    // In a process group of its own, which ends with it past the limit.
    let mut command = river_pilot_harness::environment::Grouped::new(executable);
    command
        .args(args)
        .arg("dirs")
        .env_remove(river_pilot_core::instance::INSTANCE_ID_ENV)
        .env_remove(river_pilot_core::instance::INSTANCE_NAME_ENV)
        .env_remove(river_pilot_core::instance::INSTANCE_HOME_ENV)
        .stdin(Stdio::null());
    let output = match command
        .output(
            Some(DIRS_TIMEOUT),
            river_pilot_harness::environment::Leftovers::Kill,
        )
        .await
    {
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            anyhow::bail!("{executable} dirs did not answer within {DIRS_TIMEOUT:?}")
        }
        output => output.with_context(|| format!("running {executable} dirs"))?,
    };
    anyhow::ensure!(
        output.status.success(),
        "{executable} dirs: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let dirs: serde_json::Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("{executable} dirs answered no JSON"))?;
    let path = |key: &str| {
        dirs[key]
            .as_str()
            .map(std::path::PathBuf::from)
            .with_context(|| format!("{executable} dirs named no {key}: {dirs}"))
    };
    // Only a host the daemon names is known not to be this computer.
    let host = dirs["host"]
        .as_str()
        .filter(|host| !host.is_empty())
        .with_context(|| format!("{executable} dirs named no host: {dirs}"))?;
    let here = river_pilot_core::remote_control::host_name();
    if host != here {
        return Err(NotLocal(format!(
            "this window links to a daemon on {host:?}, not on this computer ({here:?})"
        ))
        .into());
    }
    Ok(Bound {
        socket: path("socket")?,
        root: path("root")?,
        program: Some(program.to_vec()),
    })
}

/// Why a window is bound to no daemon on this computer, known for certain:
/// it links through something other than a daemon's `link`, or to a daemon
/// on another machine. Any other failure to find its daemon is not this.
#[derive(Debug)]
struct NotLocal(String);

impl std::fmt::Display for NotLocal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for NotLocal {}

/// The window's daemon on this computer from `bound`'s answer: `None` only
/// when the window is known to be bound to none here (`NotLocal`); a daemon
/// the window could not find, as when its program did not answer `dirs`,
/// fails.
fn local(bound: Result<Bound>) -> Result<Option<Bound>> {
    match bound {
        Ok(bound) => Ok(Some(bound)),
        Err(error) if error.is::<NotLocal>() => Ok(None),
        Err(error) => Err(error).context("Finding the window's daemon"),
    }
}

/// The data directory of the window's daemon where that daemon is on this
/// computer (`bound`); `None` where it is known not to be (`NotLocal`). The
/// Simulator pane asks only such a daemon to keep its simulators' lifecycle,
/// and shares its folds in that directory.
pub async fn local_daemon_root() -> Result<Option<std::path::PathBuf>> {
    Ok(local(bound().await)?.map(|bound| bound.root))
}

/// The control socket of the daemon this user's systemd unit runs: the
/// installed build's, in the runtime directory systemd gives a user service.
#[cfg(target_os = "linux")]
fn installed_socket() -> Result<std::path::PathBuf> {
    let user_runtime = std::path::PathBuf::from(format!("/run/user/{}", rustix::process::getuid()));
    let home = std::env::var_os("HOME");
    Ok(Dirs::resolve(
        |name| (name == "HOME").then(|| home.clone()).flatten(),
        &user_runtime,
        false,
    )?
    .socket)
}

#[cfg(not(target_os = "linux"))]
fn installed_socket() -> Result<std::path::PathBuf> {
    Ok(Dirs::from_env()?.socket)
}

/// Makes sure the window's daemon (`Bound`) answers again, as at launch,
/// and is safe to repeat: after deleting local history, a daemon nothing
/// supervises (one run by hand) does not start again on its own. When the
/// window's daemon is the one this user's systemd runs, its unit is
/// started, never a second supervisor beside it, whatever the socket says
/// during its restart. One the window links to through a program is
/// started by that program; nothing starts a daemon a window is not bound
/// to.
pub async fn ensure() -> Result<()> {
    let Ok(bound) = bound().await else {
        return Ok(());
    };
    if cfg!(target_os = "linux")
        && std::env::var_os("RIVER_PILOT_HOME").is_none()
        && std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV).is_none()
        && !river_pilot_core::instance::is_renamed()
        && bound.socket == installed_socket()?
    {
        use river_pilot_installer::DaemonUnit;
        match tokio::task::spawn_blocking(river_pilot_installer::systemd_daemon_unit).await? {
            DaemonUnit::Managed => {
                return tokio::task::spawn_blocking(river_pilot_installer::start_systemd_daemon)
                    .await?;
            }
            DaemonUnit::Masked => anyhow::bail!(
                "river-pilot-daemon.service is masked; unmask it (systemctl --user unmask river-pilot-daemon.service) for River Pilot's daemon to start"
            ),
            DaemonUnit::Absent => {}
        }
    }
    match &bound.program {
        Some(program) => start_through(program).await,
        None => ensure_running(&Dirs::from_env()?).await,
    }
}

/// How long a daemon the window links to through a program gets to start.
const PROGRAM_START: Duration = Duration::from_secs(60);

/// Starts the daemon `program` links to with its own `start`, which starts
/// none when one answers.
async fn start_through(program: &[String]) -> Result<()> {
    let Some((executable, args)) = program.split_first() else {
        anyhow::bail!("no program to start the daemon with");
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "detached: the configured start command, waited for, starts the daemon in a group of its own (`spawn_loop`) to outlive the window"
    )]
    let mut command = tokio::process::Command::new(executable);
    #[cfg(windows)]
    river_pilot_harness::environment::own_group(command.as_std_mut());
    command
        .args(args)
        .arg("start")
        .env_remove(river_pilot_core::instance::INSTANCE_ID_ENV)
        .env_remove(river_pilot_core::instance::INSTANCE_NAME_ENV)
        .env_remove(river_pilot_core::instance::INSTANCE_HOME_ENV)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(PROGRAM_START, command.output())
        .await
        .with_context(|| format!("{executable} start did not finish within {PROGRAM_START:?}"))?
        .with_context(|| format!("running {executable} start"))?;
    anyhow::ensure!(
        output.status.success(),
        "{executable} start: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// The record of the deletion of local history of the window's daemon
/// (`Bound`), and whether that daemon answers: its own record while it
/// answers (failures it could not write down included), its data
/// directory's otherwise, which a daemon that cannot start leaves its
/// failure in. It needs no link, so the window follows a deletion before it
/// links. A window bound to no daemon on this computer has no deletion to
/// follow: `unbound` says why, and the dialog refuses to ask.
pub async fn history_state() -> Result<serde_json::Value> {
    match bound().await {
        Ok(bound) => history_state_of(&bound.socket, &bound.root).await,
        Err(error) => Ok(serde_json::json!({
            "answers": true,
            "record": {"state": "none", "id": null, "serving": false, "failure": null},
            "unbound": format!("{error:#}"),
        })),
    }
}

async fn history_state_of(
    socket: &std::path::Path,
    root: &std::path::Path,
) -> Result<serde_json::Value> {
    let answered = river_pilot_daemon::control::call_within(
        socket,
        river_pilot_daemon::run::LOCAL_HISTORY,
        HISTORY_CALL,
    )
    .await;
    Ok(match answered {
        Ok(record) if is_record(&record) => {
            // The record is acted on only if it is of the window's daemon's
            // data directory: another daemon on that socket is not the one
            // the window links to.
            let of = record["root"].as_str().map(std::path::Path::new);
            anyhow::ensure!(
                of == Some(root),
                "the daemon on {} keeps its data in {}, not in {}, where this window's daemon does",
                socket.display(),
                of.map_or_else(
                    || "a directory it does not name".to_owned(),
                    |of| of.display().to_string()
                ),
                root.display()
            );
            serde_json::json!({ "answers": true, "record": record, "root": root })
        }
        // An older daemon, which does not know the command, or one that
        // could not read it: up, so nothing is started; the record is the
        // data directory's.
        answered => serde_json::json!({
            "answers": river_pilot_daemon::control::answered(&answered),
            "record": river_pilot_core::local_history::status(root)?,
            "root": root,
        }),
    })
}

/// How long the window waits on the daemon for the deletion's record, the
/// connection included, before it reads the data directory's.
const HISTORY_CALL: Duration = Duration::from_secs(5);

/// Whether `value` is a deletion's record (`local_history::status`), not
/// whatever else a daemon answered.
fn is_record(value: &serde_json::Value) -> bool {
    matches!(
        value["state"].as_str(),
        Some("none" | "requested" | "deleting" | "failed" | "done")
    ) && value["serving"].is_boolean()
}

/// Asks the window's daemon (`Bound`) to go on with the deletion recorded.
pub async fn history_retry() -> Result<()> {
    let bound = bound().await?;
    river_pilot_daemon::control::call_within(
        &bound.socket,
        river_pilot_daemon::run::LOCAL_HISTORY_RETRY,
        HISTORY_CALL,
    )
    .await?;
    Ok(())
}

/// The window's daemon, drained for an update's restart: no turn starts on
/// it while the drain holds (`river_pilot_core::agent::drain`), and `turns` were
/// running on it once the drain held, so a restart then interrupts only
/// those.
pub struct RestartDrain {
    /// The daemon's control socket, which `river-pilot-installer apply --drain`
    /// drains again to hold it past this window's exit.
    pub socket: std::path::PathBuf,
    /// The drain's connection: the drain holds until it closes, when this
    /// drops or the daemon exits.
    held: AsyncLocalStream,
    pub turns: u64,
}

impl RestartDrain {
    /// Counts the turns running under the drain again, failing once the
    /// drain no longer holds: the daemon closed its connection, as when it
    /// exits, or the daemon answering on the socket holds no drain, as one
    /// that replaced it would not.
    pub async fn count(&mut self) -> Result<u64> {
        let mut byte = [0; 1];
        match self.held.try_read(&mut byte) {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Ok(0) => anyhow::bail!("river-pilot-daemon stopped holding new turns; restart again"),
            Ok(_) => anyhow::bail!("river-pilot-daemon wrote to the drain unasked; restart again"),
            Err(error) => return Err(error).context("reading the drain's connection"),
        }
        let (draining, turns) = turns_at(&self.socket).await?;
        anyhow::ensure!(
            draining,
            "river-pilot-daemon stopped holding new turns; restart again"
        );
        self.turns = turns;
        Ok(turns)
    }
}

/// Whether the daemon on `socket` holds a drain, and how many turns run on
/// it, from its status.
async fn turns_at(socket: &std::path::Path) -> Result<(bool, u64)> {
    let status = river_pilot_daemon::control::call_within(socket, "status", DRAIN_CALL)
        .await
        .context("Reading the turns running on river-pilot-daemon")?;
    let threads = &status["threads"];
    let turns = threads["turns"]
        .as_u64()
        .or_else(|| threads["running"].as_u64())
        .with_context(|| format!("river-pilot-daemon's status names no running turns: {status}"))?;
    Ok((threads["draining"] == true, turns))
}

/// How long the daemon gets to answer the drain, and then the status read.
const DRAIN_CALL: Duration = Duration::from_secs(10);

/// Drains the window's daemon and counts the turns running on it under the
/// drain, as heal does before it restarts a Linux daemon. `None` when the
/// window is known to be bound to no daemon on this computer (it links to
/// another machine's), whose turns a restart here does not touch; failing
/// to find its daemon fails. Fails when the
/// window's daemon cannot be drained or counted, or is not running just
/// then, as it may be again by the restart, so a restart that waits for
/// turns never goes ahead on a guess.
pub async fn drain_for_restart() -> Result<Option<RestartDrain>> {
    let Some(bound) = local(bound().await)? else {
        return Ok(None);
    };
    drain_at(&bound.socket).await.map(Some)
}

async fn drain_at(socket: &std::path::Path) -> Result<RestartDrain> {
    let connected = timeout(
        DRAIN_CALL,
        river_pilot_daemon::dirs::connect_unix_async(socket),
    )
    .await
    .with_context(|| {
        format!("river-pilot-daemon did not accept a connection within {DRAIN_CALL:?}")
    })?;
    let mut stream = match connected {
        Ok(stream) => stream,
        // No socket, or nothing listening on it: the daemon is not running
        // now, but its supervisor may start it before the restart.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            anyhow::bail!(
                "river-pilot-daemon is not running, so its turns cannot be held for the restart; try again once it runs, or Restart in Settings → About restarts now"
            );
        }
        Err(error) => {
            return Err(error).with_context(|| format!("connecting to {}", socket.display()));
        }
    };
    let draining = timeout(DRAIN_CALL, async {
        stream
            .write_all(format!("{}\n", river_pilot_daemon::run::DRAIN).as_bytes())
            .await?;
        stream.flush().await?;
        // The daemon answers one line and then writes nothing until it
        // closes the drain, so nothing is left in this reader's buffer.
        let mut answer = String::new();
        BufReader::new(&mut stream).read_line(&mut answer).await?;
        anyhow::Ok(
            serde_json::from_str::<serde_json::Value>(answer.trim())
                .is_ok_and(|answer| answer["draining"] == true),
        )
    })
    .await
    .context("river-pilot-daemon did not answer the drain")??;
    anyhow::ensure!(
        draining,
        "river-pilot-daemon cannot hold new turns for a restart; Restart in Settings → About restarts now"
    );
    let (_, turns) = turns_at(socket).await?;
    Ok(RestartDrain {
        socket: socket.to_owned(),
        held: stream,
        turns,
    })
}

/// How many `river-pilot-config` events have arrived. A snapshot asked for before
/// the latest one may hold an older config, so it changes nothing.
static CONFIG_EVENTS: parking_lot::Mutex<u64> = parking_lot::const_mutex(0);

/// What the daemon's config says of automatic update checks; `None` until a
/// config has arrived, when the update loop checks nothing yet. The app's
/// installer follows the same value (`update::start`).
pub fn automatic_updates() -> Option<bool> {
    *river_pilot_core::update_setting::wanted().borrow()
}

/// Applies a config the daemon sent. A daemon from before the update
/// setting sends none, which is on, as it was.
fn apply(config: &serde_json::Value) {
    let automatic = config["updates"]["automatic"].as_bool().unwrap_or(true);
    river_pilot_core::update_setting::set(automatic);
}

/// Follows a `river-pilot-config` event (`Config::for_clients`).
pub fn follow_config(config: &serde_json::Value) {
    let mut events = CONFIG_EVENTS.lock();
    *events += 1;
    apply(config);
}

/// The config events seen so far, taken before asking for a snapshot.
pub fn config_events() -> u64 {
    *CONFIG_EVENTS.lock()
}

/// Follows the config of a snapshot asked for when `events` config events
/// had arrived, unless another has arrived since.
pub fn follow_snapshot_config(config: &serde_json::Value, events: u64) {
    let seen = CONFIG_EVENTS.lock();
    if *seen == events {
        apply(config);
    }
}

/// One `ensure_running` at a time in this window. The link's and the
/// history follower's start at the same moment at launch: each found no
/// daemon, each asked launchd to load the agent, and the one launchd turned
/// away ("Operation already in progress") started a second daemon under
/// the restart loop, which then held the socket while the agent's daemon
/// failed against it every ten seconds. Taken in turn, the second finds
/// the first's daemon answering.
static ENSURING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Makes sure a daemon answers on this machine's socket. On a Mac with
/// the installer's LaunchAgent, launchd keeps it alive and this only
/// kicks it; elsewhere, and in a dev build, the app starts
/// `river-pilot daemon run` from its own binary under the daemon's restart loop.
async fn ensure_running(dirs: &Dirs) -> Result<()> {
    ensure_running_with(dirs, &System, &ENSURING).await
}

/// `ensure_running`, starting daemons through `launcher`, one call at a
/// time under `one`.
async fn ensure_running_with(
    dirs: &Dirs,
    launcher: &impl Launcher,
    one: &tokio::sync::Mutex<()>,
) -> Result<()> {
    let _one = one.lock().await;
    launcher.prepare().await;
    reconcile(dirs, launcher).await
}

/// How this window gets its daemon started: through launchd's agent on a
/// Mac, otherwise under the restart loop. A seam, so a test can count the
/// starts.
trait Launcher: Sync {
    /// Once before anything else, at the first call in this window.
    async fn prepare(&self);
    /// Asks launchd to run the daemon (`launchd_start`).
    async fn launchd(&self) -> Launchd;
    /// Starts the daemon outside launchd (`start_directly`).
    async fn directly(&self, dirs: &Dirs) -> Result<()>;
}

/// The machine's own launchd and restart loop.
struct System;

/// Whether this window has looked for what an app it replaced left.
static RETIRED: AtomicBool = AtomicBool::new(false);

impl Launcher for System {
    /// On a Mac, once per launch, before any daemon is reached or started:
    /// boots out what an older River Pilot this app replaced at its path left
    /// running (`river_pilot_installer::retire_replaced_here`). Its daemon agent
    /// keeps this app's daemon running a second time, and its installer
    /// reinstalls that older app over this one.
    async fn prepare(&self) {
        if !cfg!(target_os = "macos")
            || std::env::var_os("RIVER_PILOT_HOME").is_some()
            || std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV).is_some()
            || river_pilot_core::instance::is_renamed()
            || river_pilot_core::config::dev_build()
            || river_pilot_core::agent::hands_off()
            || RETIRED.swap(true, Ordering::Relaxed)
        {
            return;
        }
        let retired = tokio::task::spawn_blocking(|| -> Result<()> {
            let executable = std::env::current_exe().context("locating the River Pilot binary")?;
            let Ok(app) = river_pilot_installer::bundle_of(&executable) else {
                return Ok(());
            };
            river_pilot_installer::retire_replaced_here(&app)
        })
        .await;
        match retired {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                warn!(error = %format!("{error:#}"), "looking for what an app this one replaced left running");
            }
            Err(error) => warn!(%error, "the task looking for a replaced app's agents failed"),
        }
    }

    async fn launchd(&self) -> Launchd {
        if cfg!(target_os = "macos") {
            launchd_start().await
        } else {
            Launchd::Unavailable
        }
    }

    async fn directly(&self, dirs: &Dirs) -> Result<()> {
        start_directly(dirs).await
    }
}

/// The reconciliation `ensure_running` runs under its lock: from the top
/// again whenever a copy of the older store has ended.
async fn reconcile(dirs: &Dirs, launcher: &impl Launcher) -> Result<()> {
    let expected = own_build();
    if let Some(progress) = legacy_migration() {
        // A daemon is copying the store from before the daemon: its socket
        // accepts but it answers nothing until the copy is done, and
        // starting or kicking another would throw the copy away. Wait for
        // the copy to end, then take it from the top: whichever daemon then
        // answers is reconciled like any other. An installer supervising an
        // update sees the same copy and does not count its time against
        // this build (`river_pilot_installer::decide`).
        info!(%progress, "a daemon is copying the Mac app's older store; waiting for it");
        wait_for_migration().await;
        info!("the copy of the older store ended");
        return Box::pin(reconcile(dirs, launcher)).await;
    }
    if answers(dirs).await {
        let status = serving_status(dirs).await;
        let running = status
            .as_ref()
            .and_then(|status| status["version"].as_str())
            .map(str::to_owned);
        match (&expected, running) {
            (Some(expected), Some(running)) if *expected != running => {
                let own = std::env::current_exe().context("finding the app's own binary")?;
                replaceable(status.as_ref(), &own, &dirs.socket)?;
                info!(%running, %expected, "the daemon runs another build of this app; replacing it with this one");
                let stopped = tokio::task::spawn_blocking({
                    let dirs = dirs.clone();
                    move || river_pilot_daemon::control::stop(&dirs)
                })
                .await;
                if let Ok(Err(error)) = stopped {
                    warn!(error = %format!("{error:#}"), "ending the restart loop under the old daemon");
                }
            }
            _ => return Ok(()),
        }
    } else {
        info!(socket = %dirs.socket.display(), "no daemon answers; starting one");
    }
    match launcher.launchd().await {
        Launchd::Started => info!("launchd runs river-pilot-daemon"),
        Launchd::Deferred => {
            // The agent was loaded and its daemon is copying the older
            // store; it serves when done. Starting another would compete
            // for the socket. Reconcile once the copy ends.
            info!(
                "the daemon launchd started is copying the Mac app's older store; waiting for it"
            );
            wait_for_migration().await;
            return Box::pin(reconcile(dirs, launcher)).await;
        }
        Launchd::Unavailable => {
            launched(dirs, START_TIMEOUT, &STARTING, launcher.directly(dirs)).await?
        }
    }
    let mut start = Start::new(START_TIMEOUT);
    let mut touched = None;
    loop {
        if legacy_migration().is_some() {
            // The daemon just started began the copy: the same wait as a
            // copy found at the outset, launch clock included, then the
            // reconciliation from the top.
            info!("the daemon started is copying the Mac app's older store; waiting for it");
            wait_for_migration().await;
            return Box::pin(reconcile(dirs, launcher)).await;
        }
        if start.answered(dirs, expected.as_deref()).await? {
            return Ok(());
        }
        waiting_on_daemon(&STARTING, start.starting, &mut touched).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Records in `starting` whether this launch waits on a daemon that
/// `holds` the socket and has answered nothing. While it does, an
/// installer supervising an update is kept from counting the wait against
/// this build, as while the older store is copied (`wait_for_migration`).
/// The wait is the user's to end: the clock runs again once the app quits.
/// This runs before the link opens, so before the build can be marked
/// healthy.
async fn waiting_on_daemon(
    starting: &AtomicBool,
    holds: bool,
    touched: &mut Option<tokio::time::Instant>,
) {
    starting.store(holds, Ordering::Relaxed);
    if holds && touched.is_none_or(|at| at.elapsed() >= LAUNCH_TOUCH) {
        *touched = Some(tokio::time::Instant::now());
        touch_launch().await;
    }
}

/// Runs `launch`, the start of a daemon outside launchd, to its end. It
/// returns only once its daemon answers, so past `timeout` this says
/// meanwhile whether a daemon holds the socket.
async fn launched(
    dirs: &Dirs,
    timeout: Duration,
    starting: &AtomicBool,
    launch: impl Future<Output = Result<()>>,
) -> Result<()> {
    tokio::pin!(launch);
    let began = tokio::time::Instant::now();
    let mut asked = Asked::default();
    let mut touched = None;
    loop {
        tokio::select! {
            result = &mut launch => return result,
            () = tokio::time::sleep(Duration::from_millis(100)) => {
                if began.elapsed() > timeout {
                    let holds = !matches!(asked.look(dirs, Asked::LOOK).await, Daemon::Absent);
                    waiting_on_daemon(starting, holds, &mut touched).await;
                }
            }
        }
    }
}

/// The wait for the daemon this launch asked to start. It ends `timeout`
/// after it began, unless a daemon then holds the socket and has answered
/// nothing: that one binds the socket before it opens its store, and a
/// large store takes longer to open than any fixed wait. It is waited for,
/// `timeout` at a time, for as long as it holds the socket.
struct Start {
    timeout: Duration,
    began: tokio::time::Instant,
    deadline: tokio::time::Instant,
    /// Whether the wait has gone past `timeout` on a daemon that holds the
    /// socket.
    starting: bool,
    asked: Asked,
    /// How long, at a deadline, a daemon gets to finish its answer.
    patience: Duration,
}

/// What a look at the control socket found there.
enum Daemon {
    /// Nothing holds the socket, or what did let go of it.
    Absent,
    /// A daemon holds the socket and has not answered.
    Silent,
    /// A daemon answers `status`, as this build.
    Serving(String),
}

/// `status`, asked of the daemon on one connection that stays open until
/// it is answered. A daemon that has bound its socket accepts nothing
/// while it opens its store, and every new connection would wait in its
/// queue, which is finite: asking over and over fills it, and a full
/// queue refuses the next look as if no daemon were there. The one
/// connection is answered when the daemon starts accepting, and is closed
/// under this end when the daemon goes away.
#[derive(Default)]
struct Asked(Option<(BufReader<AsyncLocalStream>, Vec<u8>)>);

impl Asked {
    /// How long a passing look waits for more of the answer.
    const LOOK: Duration = Duration::from_millis(20);

    /// What is on the socket, waiting up to `wait` for the answer.
    async fn look(&mut self, dirs: &Dirs, wait: Duration) -> Daemon {
        let (stream, answer) = match &mut self.0 {
            Some(asked) => asked,
            None => {
                let Ok(mut stream) =
                    river_pilot_daemon::dirs::connect_unix_async(&dirs.socket).await
                else {
                    return Daemon::Absent;
                };
                if stream.write_all(b"status\n").await.is_err() {
                    return Daemon::Absent;
                }
                self.0.insert((BufReader::new(stream), Vec::new()))
            }
        };
        // `read_until` keeps what it has read in `answer` when the wait
        // for more runs out.
        let Ok(read) = timeout(wait, stream.read_until(b'\n', answer)).await else {
            return Daemon::Silent;
        };
        let Some((_, answer)) = self.0.take() else {
            return Daemon::Absent;
        };
        // The connection closed unanswered: the daemon went away.
        if read.is_err() || !answer.ends_with(b"\n") {
            return Daemon::Absent;
        }
        match serde_json::from_slice::<serde_json::Value>(&answer) {
            Ok(status) => match status["version"].as_str() {
                Some(version) => Daemon::Serving(version.to_owned()),
                None => Daemon::Silent,
            },
            Err(_) => Daemon::Silent,
        }
    }
}

impl Start {
    fn new(timeout: Duration) -> Self {
        let began = tokio::time::Instant::now();
        Self {
            timeout,
            began,
            deadline: began + timeout,
            starting: false,
            asked: Asked::default(),
            patience: timeout.min(ANSWER_TIMEOUT),
        }
    }

    /// Whether the daemon on the socket answers as `expected` yet, or as
    /// any build when this binary cannot name its own; an error once the
    /// wait is over.
    async fn answered(&mut self, dirs: &Dirs, expected: Option<&str>) -> Result<bool> {
        let mut daemon = self.asked.look(dirs, Asked::LOOK).await;
        if let Daemon::Serving(serving) = &daemon
            && expected.is_none_or(|expected| expected == serving)
        {
            return Ok(true);
        }
        if tokio::time::Instant::now() <= self.deadline {
            return Ok(false);
        }
        // A daemon that is slow to answer is not one that has answered
        // nothing: another build, busy, would pass for this one starting.
        if matches!(daemon, Daemon::Silent) {
            daemon = self.asked.look(dirs, self.patience).await;
            if let Daemon::Serving(serving) = &daemon
                && expected.is_none_or(|expected| expected == serving)
            {
                return Ok(true);
            }
        }
        let now = tokio::time::Instant::now();
        // Another build answering is not this launch's daemon starting,
        // and a socket nothing holds has no daemon behind it.
        self.starting = matches!(daemon, Daemon::Silent);
        anyhow::ensure!(
            self.starting,
            "river-pilot-daemon did not answer on {} as this build within {}s (expected {}, got {}); see {}",
            dirs.socket.display(),
            self.began.elapsed().as_secs(),
            expected.unwrap_or("unknown"),
            match &daemon {
                Daemon::Serving(serving) => serving,
                Daemon::Silent | Daemon::Absent => "nothing",
            },
            dirs.log().display()
        );
        info!(
            waited_secs = self.began.elapsed().as_secs(),
            "the daemon holds its socket and has not answered yet; still waiting for it"
        );
        self.deadline = now + self.timeout;
        Ok(false)
    }
}

/// Waits for the daemon's copy of the older store to end. Meanwhile this
/// launch's clock is restarted every so often (`touch_launch`): an
/// installer supervising an update counts time against a launch that has
/// not loaded its update controls, and that includes an installer from
/// before store copies, which stays running across the update it drives.
/// Nothing is marked healthy here: the controls do that when they load.
async fn wait_for_migration() {
    let mut touched = tokio::time::Instant::now();
    touch_launch().await;
    while legacy_migration().is_some() {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if touched.elapsed() >= LAUNCH_TOUCH {
            touched = tokio::time::Instant::now();
            touch_launch().await;
        }
    }
}

async fn touch_launch() {
    let result = tokio::task::spawn_blocking(|| -> Result<()> {
        if river_pilot_core::agent::hands_off() || crate::update::isolated_profile() {
            return Ok(());
        }
        let executable = std::env::current_exe()?;
        let Ok(bundle) = river_pilot_installer::bundle_of(&executable) else {
            return Ok(());
        };
        let Ok(build) = river_pilot_installer::bundle_build(&bundle) else {
            return Ok(());
        };
        river_pilot_installer::touch_launch(
            &crate::update::installer_paths()?,
            &build,
            std::process::id(),
        )
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            warn!(error = %format!("{error:#}"), "restarting this launch's clock while the older store is copied");
        }
        Err(error) => warn!(%error, "the launch clock task failed"),
    }
}

/// Starts `river-pilot daemon start` from this binary, under the daemon's own
/// restart loop, for a build outside launchd's care.
async fn start_directly(dirs: &Dirs) -> Result<()> {
    let exe = std::env::current_exe().context("locating the River Pilot binary")?;
    fs_err::create_dir_all(&dirs.state)?;
    let log = fs_err::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dirs.log())?;
    #[expect(
        clippy::disallowed_methods,
        reason = "detached: `river-pilot daemon start`, waited for, starts the daemon in a group of its own (`spawn_loop`) to outlive the window"
    )]
    let mut command = tokio::process::Command::new(exe);
    #[cfg(windows)]
    river_pilot_harness::environment::own_group(command.as_std_mut());
    command
        .args(["daemon", "start"])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.into_parts().0))
        .stderr(Stdio::inherit())
        .spawn()
        .context("starting river-pilot-daemon")?
        .wait()
        .await
        .context("waiting for `river-pilot daemon start`")?;
    Ok(())
}

/// The daemon's progress copying the Mac app's store from before the daemon,
/// while it runs; the daemon answers once it is done.
pub fn legacy_migration() -> Option<serde_json::Value> {
    if client_only()
        || !cfg!(target_os = "macos")
        || std::env::var_os("RIVER_PILOT_HOME").is_some()
        || std::env::var_os("RIVER_PILOT_DATA_DIR").is_some()
        || std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV).is_some()
        || river_pilot_core::config::dev_build()
        || river_pilot_core::instance::is_renamed()
    {
        return None;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    river_pilot_core::snapshot::legacy_migration(&river_pilot_core::snapshot::legacy_mac_directory(
        &home,
    ))
}

/// The status the daemon on the socket reports, or `None` when none
/// answers.
async fn serving_status(dirs: &Dirs) -> Option<serde_json::Value> {
    let dirs = dirs.clone();
    tokio::task::spawn_blocking(move || {
        let status = river_pilot_daemon::control::status(&dirs);
        (status["running"] == true).then_some(status)
    })
    .await
    .unwrap_or(None)
}

/// Whether this window may stop the daemon that answered with `status` to
/// start its own: only when it runs from this app's bundle
/// (`owner::same_app`), an older build of this app. Another River Pilot app
/// beside this one takes turns on the same store and socket; its daemon is
/// never stopped from here, and the user quits that app first.
fn replaceable(
    status: Option<&serde_json::Value>,
    own: &std::path::Path,
    socket: &std::path::Path,
) -> Result<()> {
    let running = status.and_then(river_pilot_daemon::owner::running_executable);
    match running {
        Some(running) if river_pilot_daemon::owner::same_app(&running, own) => Ok(()),
        running => {
            let running = running.map_or_else(
                || "a River Pilot whose app could not be found".to_owned(),
                |running| running.display().to_string(),
            );
            warn!(%running, socket = %socket.display(), "another app's daemon serves this store; leaving it running");
            anyhow::bail!(
                "Another River Pilot is running ({running}). Quit it first, then open this River Pilot again."
            )
        }
    }
}

/// The version string the daemon in this binary reports, as `run.rs`
/// computes it: a hash of the executable.
fn own_build() -> Option<String> {
    let bytes = std::env::current_exe().and_then(fs_err::read).ok()?;
    Some(format!(
        "daemon {}",
        &river_pilot_daemon::ssh::sha256_hex(&bytes)[..16]
    ))
}

async fn answers(dirs: &Dirs) -> bool {
    river_pilot_daemon::dirs::connect_unix_async(&dirs.socket)
        .await
        .is_ok()
}

/// What asking launchd to run the daemon came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launchd {
    /// The agent runs the daemon from this bundle.
    Started,
    /// The agent is loaded, and its daemon is copying the older store;
    /// it was left alone and serves when the copy is done.
    Deferred,
    /// No agent here (a build outside a bundle, or launchd refused).
    Unavailable,
}

/// Writes the daemon's LaunchAgent for this app bundle if it is missing or
/// stale, and has launchd run its daemon. launchd then owns the daemon: an
/// update kicks it into the new bundle instead of leaving a loop-run daemon
/// behind. An agent launchd loads just now starts its daemon by itself
/// (`RunAtLoad`); one it already had is kickstarted. A build outside a
/// bundle (a dev run) has no agent and falls back to the restart loop, and
/// so does a bundle whose agent launchd does not have; once launchd runs
/// this app's agent, nothing else starts a daemon beside it.
async fn launchd_start() -> Launchd {
    if std::env::var_os("RIVER_PILOT_HOME").is_some()
        || std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV).is_some()
        || river_pilot_core::instance::is_renamed()
        || river_pilot_core::config::dev_build()
    {
        return Launchd::Unavailable;
    }
    let result = tokio::task::spawn_blocking(|| -> Result<Launchd> {
        use river_pilot_installer::daemon_agent::{self, Loaded};
        let executable = std::env::current_exe().context("locating the River Pilot binary")?;
        let app = river_pilot_installer::bundle_of(&executable)?;
        let paths = river_pilot_installer::Paths::from_env()?;
        let asked = (|| -> Result<Launchd> {
            let loaded = daemon_agent::ensure(&paths, &app)?;
            // `ensure` may itself have loaded the agent, whose daemon then
            // started the copy; kicking it would throw the copy away.
            if legacy_migration().is_some() {
                return Ok(Launchd::Deferred);
            }
            if loaded == Loaded::Now {
                return Ok(Launchd::Started);
            }
            match daemon_agent::kickstart() {
                Ok(()) => Ok(Launchd::Started),
                Err(_) if legacy_migration().is_some() => Ok(Launchd::Deferred),
                Err(error) => Err(error),
            }
        })();
        after_asking(asked, legacy_migration().is_some(), || {
            daemon_agent::runs(&app)
        })
    })
    .await;
    match result {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => {
            if legacy_migration().is_some() {
                return Launchd::Deferred;
            }
            warn!(error = %format!("{error:#}"), "no LaunchAgent for the daemon; starting it directly");
            Launchd::Unavailable
        }
        Err(error) => {
            warn!(%error, "the LaunchAgent task failed; starting the daemon directly");
            Launchd::Unavailable
        }
    }
}

/// What asking launchd for the daemon came to, given whether a copy of the
/// older store is under way (`migrating`) and whether launchd has this
/// app's agent running this bundle's daemon (`ours`). A failure while it
/// does (a kickstart that timed out, a bootstrap another process won) is
/// no reason to start a second daemon under the restart loop: that one and
/// the agent's would fight over the socket for as long as both run. The
/// wait for the daemon decides instead.
fn after_asking(
    asked: Result<Launchd>,
    migrating: bool,
    ours: impl FnOnce() -> bool,
) -> Result<Launchd> {
    match asked {
        Err(_) if migrating => Ok(Launchd::Deferred),
        Err(error) if ours() => {
            warn!(
                error = %format!("{error:#}"),
                "launchd has this app's daemon agent, but asking it failed; waiting for its daemon"
            );
            Ok(Launchd::Started)
        }
        asked => asked,
    }
}

#[cfg(all(test, unix))]
mod tests {
    /// The window's hello says it parks an edit its host answers may have
    /// run, by the name its daemon looks for: the window parks one
    /// (`App`'s intent queue, `windowCapabilities.ts`), so its daemon tells
    /// it when a call that failed may have run.
    #[test]
    fn the_windows_hello_says_it_parks_a_call_that_may_have_run() {
        let capabilities = super::window_capabilities();
        assert_eq!(
            capabilities,
            [river_pilot_core::link::PARKS_MAY_HAVE_RUN],
            "{capabilities:?}"
        );
        assert!(river_pilot_core::link::serve::parks(&capabilities));
    }

    /// The window's hello says it tells its daemon what its Simulator pane
    /// shows: a window that did not would be taken for one from before the
    /// lifecycle, which holds off every automatic shutdown while connected.
    #[test]
    fn app_capabilities_advertise_simulator_lifecycle() {
        for client_only in [false, true] {
            let capabilities = super::app_capabilities(client_only);
            assert!(
                capabilities
                    .iter()
                    .any(|c| c == river_pilot_core::simulator::lifecycle::LIFECYCLE_CAPABILITY),
                "{capabilities:?}"
            );
            assert!(
                capabilities
                    .iter()
                    .any(|c| c == river_pilot_core::simulator::permissions::CONSENT_CAPABILITY),
                "{capabilities:?}"
            );
            assert_eq!(
                capabilities
                    .iter()
                    .any(|c| c == river_pilot_core::link::SHARED_CLIENT),
                client_only
            );
        }
    }

    /// Only a deletion's record is read as one: an older daemon's error, or
    /// anything else, is not.
    #[test]
    fn only_a_record_is_taken_for_the_deletions() {
        use serde_json::json;
        assert!(super::is_record(
            &json!({"state": "none", "id": null, "serving": false})
        ));
        assert!(super::is_record(&json!({
            "state": "failed",
            "id": "x",
            "serving": true,
            "failure": {"message": "denied", "phase": "copied", "at": null},
        })));
        assert!(!super::is_record(
            &json!({"error": "unknown control command \"local-history\""})
        ));
        assert!(!super::is_record(
            &json!({"state": "unknown", "serving": false})
        ));
        assert!(!super::is_record(&json!({"running": true})));
    }

    use std::path::Path;

    use serde_json::json;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
        task::JoinHandle,
    };

    use super::*;

    const TIMEOUT: Duration = Duration::from_millis(100);
    const BUILD: &str = "daemon new";

    #[test]
    fn automatic_updates_follows_config_and_ignores_stale_snapshots() {
        assert_eq!(automatic_updates(), None, "unknown before any config");
        // The update setting follows config events, and a stale snapshot
        // never undoes a newer one.
        follow_config(&json!({"updates": {"automatic": false}}));
        assert_eq!(automatic_updates(), Some(false));
        let asked = config_events();
        follow_config(&json!({"updates": {"automatic": true}}));
        follow_snapshot_config(&json!({"updates": {"automatic": false}}), asked);
        assert_eq!(automatic_updates(), Some(true));
        follow_config(&json!({}));
        assert_eq!(
            automatic_updates(),
            Some(true),
            "a daemon from before the setting"
        );
    }

    #[test]
    fn a_stdio_attachment_never_selects_the_local_daemon() -> Result<()> {
        let argv = ["ssh", "-T", "shared-host", "river-pilot-daemon", "link"];
        for client_only in [false, true] {
            let transport =
                command_transport(Some(serde_json::to_string(&argv)?.into()), client_only)?;
            assert!(
                matches!(transport, Some(Transport::Command { argv: command }) if command == argv)
            );
            for invalid in ["", "null", "[]", "[\"\"]", "{\"program\":\"ssh\"}"] {
                assert!(command_transport(Some(invalid.into()), client_only).is_err());
            }
        }
        assert!(command_transport(None, false)?.is_none());
        assert!(command_transport(None, true).is_err());
        Ok(())
    }

    /// A client-only window is bound to no daemon here, so deleting history
    /// or restarting a daemon never reaches the one its command links to,
    /// and its program is never asked where that daemon is.
    #[tokio::test]
    async fn a_client_only_window_is_bound_to_no_daemon_here() -> Result<()> {
        let root = tempfile::tempdir()?;
        let ran = root.path().join("ran");
        let program = root.path().join("river-pilot-daemon");
        river_pilot_harness::fixture::executable(
            &program,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", ran.display()),
        )?;
        let command = serde_json::to_string(&[program.to_string_lossy().as_ref(), "link"])?;
        let bound = bound_from(Some(command.clone()), true).await;
        assert!(matches!(local(bound), Ok(None)));
        assert!(
            !ran.exists(),
            "a client-only window asks its program nothing"
        );
        // The same command in an ordinary window asks its program where its
        // daemon is, and fails here only because this one does not answer.
        assert!(local(bound_from(Some(command), false).await).is_err());
        assert!(ran.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_non_unicode_command_is_not_an_absent_command() {
        use std::os::unix::ffi::OsStringExt;

        for client_only in [false, true] {
            assert!(command_transport(Some(OsString::from_vec(vec![0xff])), client_only).is_err());
        }
    }

    fn dirs(root: &Path) -> Dirs {
        Dirs {
            root: root.join("data"),
            config: root.join("config.toml"),
            hosts: root.join("hosts.toml"),
            state: root.join("state"),
            socket: root.join("daemon.sock"),
        }
    }

    /// A daemon on the socket that answers `status` as `version` once
    /// `serving` is set. Until then every connection waits unanswered, as
    /// the real one's do while it opens its store; they close when the
    /// daemon is aborted.
    fn daemon(
        dirs: &Dirs,
        serving: Arc<AtomicBool>,
        version: &'static str,
    ) -> Result<JoinHandle<()>> {
        let listener = UnixListener::bind(&dirs.socket)?;
        Ok(tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                let serving = serving.clone();
                connections.spawn(async move {
                    while !serving.load(Ordering::Relaxed) {
                        tokio::time::sleep(TIMEOUT / 20).await;
                    }
                    let (reader, mut writer) = stream.into_split();
                    let mut line = String::new();
                    if BufReader::new(reader)
                        .read_line(&mut line)
                        .await
                        .is_ok_and(|read| read > 0)
                    {
                        let answer = format!("{}\n", json!({"version": version}));
                        writer.write_all(answer.as_bytes()).await.ok();
                    }
                });
            }
        }))
    }

    /// The guard on replacing the daemon: another app's daemon (by the
    /// executable it reports, or its pid's for one too old to report it)
    /// is refused; an older build of this app, in this bundle or swapped
    /// out beside it by an update, is replaced.
    #[test]
    fn only_a_daemon_of_this_app_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        let bundle = if cfg!(target_os = "macos") {
            root.path().join("Applications/River Pilot Next.app")
        } else {
            root.path().join("lib/river-pilot/River Pilot")
        };
        let own = if cfg!(target_os = "macos") {
            bundle.join("Contents/MacOS/river-pilot")
        } else {
            fs_err::create_dir_all(&bundle).unwrap();
            fs_err::write(bundle.join("bundle.json"), "{}").unwrap();
            bundle.join("river-pilot")
        };
        let socket = root.path().join("daemon.sock");
        let other = "/Applications/River Pilot.app/Contents/MacOS/river-pilot";
        let error = replaceable(
            Some(&json!({"version": "daemon old", "executable": other})),
            &own,
            &socket,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("Another River Pilot is running")
                && error.to_string().contains(other),
            "{error}"
        );
        assert!(
            replaceable(Some(&json!({"version": "daemon old"})), &own, &socket).is_err(),
            "a daemon whose app cannot be found is not replaced"
        );
        assert!(
            replaceable(None, &own, &socket).is_err(),
            "nor one that does not say"
        );
        replaceable(
            Some(&json!({"version": "daemon old", "executable": own})),
            &own,
            &socket,
        )
        .unwrap();
        let rel_exe = if cfg!(target_os = "macos") {
            "Contents/MacOS/river-pilot"
        } else {
            "river-pilot"
        };
        // Legacy visible `<app>.update` slot (upgrades from older builds).
        let swapped_legacy = river_pilot_installer::legacy_staging(&bundle).join(rel_exe);
        replaceable(
            Some(&json!({"version": "daemon old", "executable": swapped_legacy})),
            &own,
            &socket,
        )
        .unwrap();
        // Cross-volume hidden dotfile sibling `.<app>.update`.
        let swapped_hidden = river_pilot_installer::hidden_sibling_staging(&bundle).join(rel_exe);
        replaceable(
            Some(&json!({"version": "daemon old", "executable": swapped_hidden})),
            &own,
            &socket,
        )
        .unwrap();
        // New private staging slot inside installer state dir.
        if let Ok(paths) = river_pilot_installer::Paths::from_env() {
            let swapped_primary = paths.primary_staging(&bundle).join(rel_exe);
            replaceable(
                Some(&json!({"version": "daemon old", "executable": swapped_primary})),
                &own,
                &socket,
            )
            .unwrap();
            let other_bundle = if cfg!(target_os = "macos") {
                root.path().join("Applications/River Pilot.app")
            } else {
                root.path().join("lib/other/River Pilot")
            };
            let other_primary = paths.primary_staging(&other_bundle).join(rel_exe);
            assert!(
                replaceable(
                    Some(&json!({"version": "daemon old", "executable": other_primary})),
                    &own,
                    &socket,
                )
                .is_err(),
                "another app's swapped daemon in primary staging is not replaced"
            );
        }
        // A daemon too old to report its executable: its pid's is read.
        let me = std::env::current_exe().unwrap();
        replaceable(
            Some(&json!({"version": "daemon old", "pid": std::process::id()})),
            &me,
            &socket,
        )
        .unwrap();
    }

    /// Looks at the socket until the wait for `BUILD` is over, one way or
    /// the other; a wait that never ends fails the test instead of
    /// hanging it.
    async fn finish(start: &mut Start, dirs: &Dirs) -> Result<Result<()>> {
        let finished = tokio::time::timeout(TIMEOUT * 100, async {
            while !start.answered(dirs, Some(BUILD)).await? {
                tokio::time::sleep(TIMEOUT / 10).await;
            }
            Ok(())
        });
        Ok(finished.await?)
    }

    #[tokio::test]
    async fn a_daemon_that_holds_the_socket_is_waited_for_past_the_timeout() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        let serving = Arc::new(AtomicBool::new(false));
        let daemon = daemon(&dirs, serving.clone(), BUILD)?;
        let mut start = Start::new(TIMEOUT);
        let answered = tokio::time::timeout(TIMEOUT * 100, async {
            while !start.answered(&dirs, Some(BUILD)).await? {
                // It answers only once the wait has gone past its timeout.
                serving.store(start.starting, Ordering::Relaxed);
                tokio::time::sleep(TIMEOUT / 10).await;
            }
            anyhow::Ok(())
        });
        answered.await??;
        assert!(start.starting);
        assert!(start.began.elapsed() > TIMEOUT);
        daemon.abort();
        Ok(())
    }

    #[tokio::test]
    async fn the_wait_ends_once_the_daemon_lets_go_of_the_socket() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        let daemon = daemon(&dirs, Arc::default(), BUILD)?;
        let mut start = Start::new(TIMEOUT);
        let held = tokio::time::timeout(TIMEOUT * 100, async {
            while !start.starting {
                anyhow::ensure!(!start.answered(&dirs, Some(BUILD)).await?);
                tokio::time::sleep(TIMEOUT / 10).await;
            }
            Ok(())
        });
        held.await??;
        daemon.abort();
        assert!(daemon.await.is_err_and(|error| error.is_cancelled()));
        assert!(finish(&mut start, &dirs).await?.is_err());
        assert!(!start.starting);
        Ok(())
    }

    /// A start outside launchd that takes four timeouts to return: what
    /// the startup screen had been told just before it did.
    async fn told_while_launching(dirs: &Dirs) -> Result<bool> {
        let starting = AtomicBool::new(false);
        let mut told = false;
        let slow = async {
            tokio::time::sleep(TIMEOUT * 4).await;
            told = starting.load(Ordering::Relaxed);
            Ok(())
        };
        launched(dirs, TIMEOUT, &starting, slow).await?;
        Ok(told)
    }

    #[tokio::test]
    async fn a_start_outside_launchd_says_meanwhile_whether_a_daemon_holds_the_socket() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        // Nothing holds the socket: the startup screen is told of no daemon.
        assert!(!told_while_launching(&dirs).await?);
        let daemon = daemon(&dirs, Arc::default(), BUILD)?;
        assert!(told_while_launching(&dirs).await?);
        daemon.abort();
        Ok(())
    }

    /// A socket bound and accepting nothing, as the real daemon's is while
    /// it opens its store, and a wait that has gone past its timeout on it.
    async fn waited_on_a_bound_socket(
        dirs: &Dirs,
    ) -> Result<(std::os::unix::net::UnixListener, Start)> {
        let bound = std::os::unix::net::UnixListener::bind(&dirs.socket)?;
        let mut start = Start::new(TIMEOUT);
        let held = tokio::time::timeout(TIMEOUT * 100, async {
            while !start.starting {
                anyhow::ensure!(!start.answered(dirs, Some(BUILD)).await?);
                tokio::time::sleep(TIMEOUT / 10).await;
            }
            Ok(())
        });
        held.await??;
        Ok((bound, start))
    }

    #[tokio::test]
    async fn a_daemon_that_accepts_nothing_yet_is_asked_once_and_answers_that_connection()
    -> Result<()> {
        use std::io::{BufRead, Write};

        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        let (bound, mut start) = waited_on_a_bound_socket(&dirs).await?;
        for _ in 0..50 {
            assert!(!start.answered(&dirs, Some(BUILD)).await?);
            assert!(start.starting);
        }
        // The daemon starts accepting. Every look was the one connection:
        // nothing else waits in its queue.
        bound.set_nonblocking(true)?;
        let (mut asked, _) = bound.accept()?;
        assert!(
            bound
                .accept()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
        );
        asked.set_nonblocking(false)?;
        let mut line = String::new();
        std::io::BufReader::new(&asked).read_line(&mut line)?;
        assert_eq!(line, "status\n");
        asked.write_all(format!("{}\n", json!({"version": BUILD})).as_bytes())?;
        assert!(finish(&mut start, &dirs).await?.is_ok());
        Ok(())
    }

    /// A daemon on `socket` that answers every control line with `answer`,
    /// counting the lines it is asked.
    fn answering(
        socket: &Path,
        answer: serde_json::Value,
    ) -> Result<(JoinHandle<()>, Arc<std::sync::atomic::AtomicUsize>)> {
        let listener = UnixListener::bind(socket)?;
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = asked.clone();
        Ok((
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let (reader, mut writer) = stream.into_split();
                    let mut line = String::new();
                    if BufReader::new(reader)
                        .read_line(&mut line)
                        .await
                        .is_ok_and(|read| read > 0)
                    {
                        counted.fetch_add(1, Ordering::Relaxed);
                        let answer = format!("{answer}\n");
                        writer.write_all(answer.as_bytes()).await.ok();
                    }
                }
            }),
            asked,
        ))
    }

    /// A deletion that failed comes through the control socket as the
    /// daemon's record, its failure with it, for the window to offer Retry:
    /// not as the daemon refusing.
    #[tokio::test]
    async fn a_failed_record_comes_through_as_the_daemons_record() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        let record = json!({
            "state": "failed",
            "id": "mine",
            "serving": true,
            "failure": {"message": "Removing the old history: disk full", "phase": "copied", "at": "2026-11-24T12:00:00Z"},
            "root": dirs.root,
        });
        let (daemon, _) = answering(&dirs.socket, record.clone())?;
        let state = history_state_of(&dirs.socket, &dirs.root).await?;
        daemon.abort();
        assert_eq!(
            state,
            json!({"answers": true, "record": record, "root": dirs.root})
        );
        Ok(())
    }

    /// A daemon too old to know the command is up, so nothing starts
    /// another; the record is the data directory's, never its error.
    #[tokio::test]
    async fn an_older_daemon_is_up_and_the_record_is_the_data_directorys() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        let (daemon, _) = answering(
            &dirs.socket,
            json!({"error": "unknown control command \"local-history\"; use status, a call, or link"}),
        )?;
        let state = history_state_of(&dirs.socket, &dirs.root).await?;
        daemon.abort();
        assert_eq!(state["answers"], true, "{state}");
        assert_eq!(
            state["record"],
            river_pilot_core::local_history::status(&dirs.root)?
        );
        assert_eq!(state["record"]["state"], "none", "{state}");
        Ok(())
    }

    /// `bound_through`, tried again while the script it runs is busy: a
    /// process another test forks between writing that script and running
    /// it holds the script open for writing until it execs (ETXTBSY).
    async fn bound_through_written(argv: Vec<String>) -> Result<Bound> {
        for _ in 0..50 {
            match bound_through(argv.clone()).await {
                Err(error)
                    if error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|error| error.raw_os_error() == Some(26))
                    }) =>
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                answered => return answered,
            }
        }
        bound_through(argv).await
    }

    /// A stand-in for a daemon's program that, asked `dirs`, names `socket`,
    /// `root` and `host`, as the program the window links through does.
    fn program(dir: &Path, socket: &Path, root: &Path, host: &str) -> Result<String> {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("river-pilot-daemon");
        let dirs = json!({"socket": socket, "root": root, "host": host});
        fs_err::write(
            &path,
            format!("#!/bin/sh\n[ \"$1\" = dirs ] || exit 2\ncat <<'EOF'\n{dirs}\nEOF\n"),
        )?;
        fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// A source build that links to its own daemon, on a socket and data
    /// directory of its own, beside the installed daemon: the window
    /// follows its own daemon's deletion, and never asks the installed one.
    #[tokio::test]
    async fn a_source_build_follows_its_own_daemon_beside_the_installed_one() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let installed = dirs(&dir.path().join("installed"));
        let source = dirs(&dir.path().join("source"));
        for dirs in [&installed, &source] {
            fs_err::create_dir_all(dirs.socket.parent().unwrap())?;
        }
        let record = |state: &str, root: &Path| json!({"state": state, "id": "x", "serving": false, "failure": null, "root": root});
        let (installed_daemon, installed_asked) =
            answering(&installed.socket, record("failed", &installed.root))?;
        let (source_daemon, _) = answering(&source.socket, record("requested", &source.root))?;
        let bound = bound_through(vec![
            program(
                dir.path(),
                &source.socket,
                &source.root,
                &river_pilot_core::remote_control::host_name(),
            )?,
            "link".to_owned(),
        ])
        .await?;
        assert_eq!((&bound.socket, &bound.root), (&source.socket, &source.root));
        let state = history_state_of(&bound.socket, &bound.root).await?;
        assert_eq!(state["record"]["state"], "requested", "{state}");
        assert_eq!(state["root"], json!(source.root), "{state}");
        assert_eq!(installed_asked.load(Ordering::Relaxed), 0);
        installed_daemon.abort();
        source_daemon.abort();
        Ok(())
    }

    /// A record of another data directory than the window's daemon's is
    /// never acted on: the daemon on that socket is not the window's.
    #[tokio::test]
    async fn a_record_of_another_data_directory_is_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dirs = dirs(dir.path());
        let elsewhere = dir.path().join("elsewhere");
        let (daemon, _) = answering(
            &dirs.socket,
            json!({"state": "done", "id": "x", "serving": true, "failure": null, "root": elsewhere}),
        )?;
        let error = history_state_of(&dirs.socket, &dirs.root)
            .await
            .unwrap_err();
        daemon.abort();
        assert!(format!("{error:#}").contains("elsewhere"), "{error:#}");
        Ok(())
    }

    /// Only a daemon's `link` on this computer binds the window: a program
    /// on another machine, or a transport that is not a daemon's link,
    /// binds nothing, and the window follows no deletion through it.
    #[tokio::test]
    async fn only_a_daemons_link_on_this_computer_binds_the_window() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dirs = dirs(dir.path());
        let remote = program(dir.path(), &dirs.socket, &dirs.root, "another-machine")?;
        let error = bound_through_written(vec![remote.clone(), "link".to_owned()])
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("another-machine"),
            "{error:#}"
        );
        assert!(
            bound_through_written(vec![remote, "attach".to_owned()])
                .await
                .is_err()
        );
        assert!(
            bound_through_written(vec!["link".to_owned()])
                .await
                .is_err()
        );
        assert!(bound_through_written(Vec::new()).await.is_err());
        Ok(())
    }

    /// A restart that waits for turns goes on without a drain only for a
    /// window known to be bound to no daemon here (another machine's, or a
    /// transport that is not a daemon's link); one whose daemon's program
    /// fails to say where it is fails rather than skip the drain.
    #[tokio::test]
    async fn only_a_window_known_to_have_no_daemon_here_skips_the_restart_drain() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let dirs = dirs(dir.path());
        let remote = program(dir.path(), &dirs.socket, &dirs.root, "another-machine")?;
        assert!(
            local(bound_through_written(vec![remote.clone(), "link".to_owned()]).await)?.is_none()
        );
        assert!(local(bound_through_written(vec![remote, "attach".to_owned()]).await)?.is_none());
        let failing = dir.path().join("failing-daemon");
        fs_err::write(
            &failing,
            "#!/bin/sh\necho 'cannot read the config' >&2\nexit 3\n",
        )?;
        fs_err::set_permissions(&failing, std::fs::Permissions::from_mode(0o755))?;
        let failing = failing.to_string_lossy().into_owned();
        let error = local(bound_through_written(vec![failing, "link".to_owned()]).await)
            .err()
            .context("a daemon that cannot say where it is fails")?;
        assert!(
            format!("{error:#}").contains("cannot read the config"),
            "{error:#}"
        );
        assert!(local(bound_through_written(Vec::new()).await).is_err());
        // A daemon that names no host is not known to be another machine's.
        for host in [json!(null), json!(""), json!(7)] {
            let unnamed = dir
                .path()
                .join(format!("unnamed-{}", host.to_string().len()));
            fs_err::create_dir_all(&unnamed)?;
            let dirs_answer = json!({"socket": dirs.socket, "root": dirs.root, "host": host});
            let path = unnamed.join("river-pilot-daemon");
            fs_err::write(
                &path,
                format!("#!/bin/sh\ncat <<'EOF'\n{dirs_answer}\nEOF\n"),
            )?;
            fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            let program = path.to_string_lossy().into_owned();
            let error = local(bound_through_written(vec![program, "link".to_owned()]).await)
                .err()
                .with_context(|| format!("host {host} fails"))?;
            assert!(
                format!("{error:#}").contains("named no host"),
                "{host}: {error:#}"
            );
        }
        let missing = dir.path().join("missing");
        fs_err::create_dir_all(&missing)?;
        let path = missing.join("river-pilot-daemon");
        let dirs_answer = json!({"socket": dirs.socket, "root": dirs.root});
        fs_err::write(
            &path,
            format!("#!/bin/sh\ncat <<'EOF'\n{dirs_answer}\nEOF\n"),
        )?;
        fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        let program = path.to_string_lossy().into_owned();
        assert!(local(bound_through_written(vec![program, "link".to_owned()]).await).is_err());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn another_build_that_is_slow_to_answer_still_ends_the_wait() -> Result<()> {
        // Each answer takes longer than a passing look waits, so most
        // looks find the daemon silent. Varying the delay deterministically
        // exercises both a silent deadline look (finished by `patience`)
        // and an answer landing strictly inside the deadline look (47 ms
        // replies at 104 ms during the 87..107 ms look).
        for delay in [
            Asked::LOOK * 2,
            Asked::LOOK * 5 / 2 - Duration::from_millis(3),
            Asked::LOOK * 3,
            Asked::LOOK * 4,
        ] {
            let root = tempfile::tempdir()?;
            let dirs = dirs(root.path());
            let listener = UnixListener::bind(&dirs.socket)?;
            let daemon = tokio::spawn(async move {
                let mut connections = tokio::task::JoinSet::new();
                while let Ok((mut stream, _)) = listener.accept().await {
                    connections.spawn(async move {
                        tokio::time::sleep(delay).await;
                        let answer = format!("{}\n", json!({"version": "daemon old"}));
                        stream.write_all(answer.as_bytes()).await.ok();
                    });
                }
            });
            let mut start = Start::new(TIMEOUT);
            let error = finish(&mut start, &dirs).await?.unwrap_err();
            assert!(!start.starting, "{delay:?}");
            assert!(
                format!("{error:#}").contains("daemon old"),
                "{delay:?}: {error:#}"
            );
            assert!(
                start.began.elapsed() < TIMEOUT * 3,
                "{delay:?}: {:?}",
                start.began.elapsed()
            );
            daemon.abort();
            let _ = daemon.await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_daemon_that_goes_away_before_it_accepts_ends_the_wait() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        let (bound, mut start) = waited_on_a_bound_socket(&dirs).await?;
        drop(bound);
        fs_err::remove_file(&dirs.socket)?;
        assert!(finish(&mut start, &dirs).await?.is_err());
        assert!(!start.starting);
        Ok(())
    }

    #[tokio::test]
    async fn a_socket_nothing_holds_ends_the_wait_at_the_timeout() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut start = Start::new(TIMEOUT);
        assert!(finish(&mut start, &dirs(root.path())).await?.is_err());
        assert!(!start.starting);
        assert!(start.began.elapsed() > TIMEOUT);
        Ok(())
    }

    /// launchd as a test sees it: every start it is asked for is counted,
    /// and its agent's daemon binds the socket a moment later, answering as
    /// this build, as `RunAtLoad` starts one; a start outside launchd is
    /// only counted.
    struct Counting {
        dirs: Dirs,
        version: &'static str,
        launchd: std::sync::atomic::AtomicUsize,
        directly: std::sync::atomic::AtomicUsize,
        daemons: parking_lot::Mutex<Vec<JoinHandle<()>>>,
    }

    impl Launcher for Counting {
        async fn prepare(&self) {}

        async fn launchd(&self) -> Launchd {
            self.launchd.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(TIMEOUT).await;
            if let Ok(daemon) = daemon(&self.dirs, Arc::new(AtomicBool::new(true)), self.version) {
                self.daemons.lock().push(daemon);
            }
            Launchd::Started
        }

        async fn directly(&self, _dirs: &Dirs) -> Result<()> {
            self.directly.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// The link's start and the history follower's at the same moment, with
    /// no daemon yet: launchd is asked once, nothing is started beside it,
    /// and both find its daemon.
    #[tokio::test]
    async fn two_starts_at_once_ask_launchd_once_and_start_nothing_beside_it() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        let version: &'static str = Box::leak(own_build().context("this build")?.into_boxed_str());
        let launcher = Counting {
            dirs: dirs.clone(),
            version,
            launchd: Default::default(),
            directly: Default::default(),
            daemons: Default::default(),
        };
        let one = tokio::sync::Mutex::new(());
        let (link, history) = tokio::time::timeout(TIMEOUT * 100, async {
            tokio::join!(
                ensure_running_with(&dirs, &launcher, &one),
                ensure_running_with(&dirs, &launcher, &one)
            )
        })
        .await?;
        link?;
        history?;
        assert_eq!(
            launcher.launchd.load(Ordering::SeqCst),
            1,
            "launchd is asked once"
        );
        assert_eq!(
            launcher.directly.load(Ordering::SeqCst),
            0,
            "no daemon is started beside launchd's"
        );
        for daemon in launcher.daemons.lock().drain(..) {
            daemon.abort();
        }
        Ok(())
    }

    /// Once launchd has this app's agent, a failure to ask it (a kickstart
    /// that timed out, a bootstrap another process won) waits for the
    /// agent's daemon instead of starting a second one under the restart
    /// loop; without the agent, the restart loop starts it, as before.
    #[test]
    fn a_failure_with_the_agent_loaded_never_falls_back_to_the_restart_loop() {
        let failed = || {
            Err(anyhow::anyhow!(
                "Bootstrap failed: 37: Operation already in progress"
            ))
        };
        assert_eq!(
            after_asking(failed(), false, || true).unwrap(),
            Launchd::Started
        );
        assert!(after_asking(failed(), false, || false).is_err());
        assert_eq!(
            after_asking(failed(), true, || panic!("a copy is waited for first")).unwrap(),
            Launchd::Deferred
        );
        assert_eq!(
            after_asking(Ok(Launchd::Started), false, || panic!(
                "a success asks nothing"
            ))
            .unwrap(),
            Launchd::Started
        );
    }

    #[tokio::test]
    async fn another_build_answering_ends_the_wait_at_the_timeout() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        let daemon = daemon(&dirs, Arc::new(AtomicBool::new(true)), "daemon old")?;
        let mut start = Start::new(TIMEOUT);
        let error = finish(&mut start, &dirs).await?.unwrap_err();
        assert!(!start.starting);
        assert!(format!("{error:#}").contains("daemon old"), "{error:#}");
        daemon.abort();
        Ok(())
    }

    /// A daemon that drains: `drain` is answered `{"draining": true}` and
    /// held until its connection closes, which `ended` then receives;
    /// `status` is answered with `turns` running.
    fn draining_daemon(
        socket: &Path,
        drains: bool,
        turns: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<(JoinHandle<()>, tokio::sync::mpsc::UnboundedReceiver<()>)> {
        let listener = UnixListener::bind(socket)?;
        let (end, ended) = tokio::sync::mpsc::unbounded_channel();
        Ok((
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let end = end.clone();
                    let turns = turns.clone();
                    tokio::spawn(async move {
                        let (reader, mut writer) = stream.into_split();
                        let mut lines = BufReader::new(reader).lines();
                        let Ok(Some(line)) = lines.next_line().await else {
                            return;
                        };
                        let answer = match line.as_str() {
                            "drain" if drains => json!({"draining": true}),
                            "status" => json!({"threads": {
                                "turns": turns.load(Ordering::SeqCst),
                                "running": 0,
                                "draining": drains,
                            }}),
                            other => json!({"error": format!("unknown control command {other:?}")}),
                        };
                        writer
                            .write_all(format!("{answer}\n").as_bytes())
                            .await
                            .ok();
                        if line == "drain" && drains {
                            while let Ok(Some(_)) = lines.next_line().await {}
                            end.send(()).ok();
                        }
                    });
                }
            }),
            ended,
        ))
    }

    /// The drain holds while the window keeps it and ends when it drops,
    /// and the turns are read under it.
    #[tokio::test]
    async fn a_restart_drain_holds_until_dropped_and_counts_turns_under_it() -> Result<()> {
        let root = tempfile::tempdir()?;
        let socket = root.path().join("daemon.sock");
        let turns = Arc::new(std::sync::atomic::AtomicU64::new(2));
        let (daemon, mut ended) = draining_daemon(&socket, true, turns.clone())?;
        let mut drain = drain_at(&socket).await?;
        assert_eq!(drain.turns, 2);
        turns.store(0, Ordering::SeqCst);
        assert_eq!(drain.count().await?, 0, "counted again under the drain");
        assert_eq!(drain.socket, socket);
        assert!(
            tokio::time::timeout(TIMEOUT, ended.recv()).await.is_err(),
            "the drain holds while the window keeps it"
        );
        drop(drain);
        tokio::time::timeout(Duration::from_secs(5), ended.recv())
            .await
            .context("the drain ends once dropped")?;
        daemon.abort();
        Ok(())
    }

    /// The window's daemon not running just then, whose supervisor may
    /// start it before the restart, or one that cannot drain, fails the
    /// restart that waits for turns rather than guessing.
    #[tokio::test]
    async fn an_absent_daemon_or_one_that_cannot_drain_fails_the_restart() -> Result<()> {
        let root = tempfile::tempdir()?;
        let socket = root.path().join("daemon.sock");
        for (absent, why) in [(true, "no socket"), (false, "nothing listening")] {
            if !absent {
                drop(std::os::unix::net::UnixListener::bind(&socket)?);
                // A process another test forks meanwhile holds the closed
                // listener until it execs; wait until nothing listens.
                let started = std::time::Instant::now();
                while !std::os::unix::net::UnixStream::connect(&socket)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
                {
                    assert!(started.elapsed() < Duration::from_secs(5), "{why}");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            let error = drain_at(&socket).await.err().context(why)?;
            assert!(
                format!("{error:#}").contains("not running"),
                "{why}: {error:#}"
            );
        }
        fs_err::remove_file(&socket)?;
        let none = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (daemon, _ended) = draining_daemon(&socket, false, none)?;
        let error = drain_at(&socket)
            .await
            .err()
            .context("an old daemon fails")?;
        assert!(
            format!("{error:#}").contains("cannot hold new turns"),
            "{error:#}"
        );
        daemon.abort();
        Ok(())
    }

    /// A held drain whose daemon went away, replaced by another on the same
    /// socket that this window never drained, fails its next count rather
    /// than counting the replacement's turns as held.
    #[tokio::test]
    async fn a_drain_whose_daemon_was_replaced_fails_its_count() -> Result<()> {
        let root = tempfile::tempdir()?;
        let socket = root.path().join("daemon.sock");
        let zero = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (first, mut ended) = draining_daemon(&socket, true, zero)?;
        let mut drain = drain_at(&socket).await?;
        assert_eq!(drain.turns, 0);
        // The first daemon exits: its listener and the drain's connection close.
        first.abort();
        drop(drain.held.shutdown().await);
        tokio::time::timeout(Duration::from_secs(5), ended.recv())
            .await
            .ok();
        fs_err::remove_file(&socket)?;
        let busy = Arc::new(std::sync::atomic::AtomicU64::new(3));
        let (replacement, _) = draining_daemon(&socket, false, busy)?;
        let error = drain.count().await.err().context("the count fails")?;
        assert!(
            format!("{error:#}").contains("stopped holding new turns"),
            "{error:#}"
        );
        replacement.abort();
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use std::{
        os::windows::process::CommandExt as _,
        path::{Path, PathBuf},
        process::{Command, Stdio},
    };

    use anyhow::{Context, Result, bail};
    use windows_sys::Win32::System::{Console::GetConsoleWindow, Threading::DETACHED_PROCESS};

    const ROLE_ENV: &str = "RIVER_PILOT_HUB_NO_CONSOLE_ROLE";
    const EXE_ENV: &str = "RIVER_PILOT_HUB_NO_CONSOLE_EXE";
    const OUT_ENV: &str = "RIVER_PILOT_HUB_NO_CONSOLE_OUT";
    const WRAPPER_ENV: &str = "RIVER_PILOT_HUB_NO_CONSOLE_WRAPPER";
    const TEST_NAME: &str = "hub::windows_tests::start_through_spawns_without_console_window";

    fn has_console_window() -> bool {
        // SAFETY: Win32 query taking no pointers; returns NULL when no console window exists.
        unsafe { !GetConsoleWindow().is_null() }
    }

    fn read_probe(path: &Path) -> Result<bool> {
        let raw = fs_err::read_to_string(path)?;
        match raw.trim() {
            "1" => Ok(true),
            "0" => Ok(false),
            other => bail!("unexpected console probe output {other:?}"),
        }
    }

    #[tokio::test]
    async fn start_through_spawns_without_console_window() -> Result<()> {
        match std::env::var(ROLE_ENV).ok().as_deref() {
            Some("probe") => {
                let out = PathBuf::from(std::env::var_os(OUT_ENV).context("missing probe output")?);
                fs_err::write(&out, if has_console_window() { "1" } else { "0" })?;
                return Ok(());
            }
            Some("parent") => {
                assert!(
                    !has_console_window(),
                    "DETACHED_PROCESS parent should not have a console window"
                );
                let out = PathBuf::from(std::env::var_os(OUT_ENV).context("missing probe output")?);
                let wrapper =
                    PathBuf::from(std::env::var_os(WRAPPER_ENV).context("missing wrapper path")?);

                // Positive control: raw spawn without CREATE_NO_WINDOW allocates a console window.
                let control = Command::new(&wrapper)
                    .arg("start")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()?;
                assert!(
                    control.status.success(),
                    "positive control failed: {control:?}"
                );
                assert!(
                    read_probe(&out)?,
                    "expected console-less parent spawning without CREATE_NO_WINDOW to allocate a console window"
                );
                fs_err::remove_file(&out)?;

                // Production `start_through` must suppress console window allocation.
                let wrapper_str = wrapper
                    .to_str()
                    .context("wrapper path is not UTF-8")?
                    .to_owned();
                super::start_through(&[wrapper_str]).await?;
                assert!(
                    !read_probe(&out)?,
                    "hub::start_through allocated a console window on Windows"
                );
                return Ok(());
            }
            Some(other) => bail!("unexpected {ROLE_ENV}={other:?}"),
            None => {}
        }

        let dir = tempfile::tempdir()?;
        let exe = std::env::current_exe()?;
        let out = dir.path().join("probe.txt");
        let wrapper = dir.path().join("fake-starter.cmd");
        fs_err::write(
            &wrapper,
            format!(
                "@echo off\r\nset \"{ROLE_ENV}=probe\"\r\n\"%{EXE_ENV}%\" --exact {TEST_NAME} --nocapture >NUL 2>&1\r\nif not \"%ERRORLEVEL%\"==\"0\" exit /b 1\r\n"
            ),
        )?;

        let output = Command::new(&exe)
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(ROLE_ENV, "parent")
            .env(EXE_ENV, &exe)
            .env(OUT_ENV, &out)
            .env(WRAPPER_ENV, &wrapper)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(DETACHED_PROCESS)
            .output()?;
        assert!(
            output.status.success(),
            "detached parent test failed ({}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(
            !read_probe(&out)?,
            "detached parent did not leave a passing no-console probe result"
        );
        Ok(())
    }
}
