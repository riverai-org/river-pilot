use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result, bail};
use river_pilot_core::{
    action::Actor,
    app::{Core, Install, State},
    link::{
        Role,
        serve::{self, Broadcast, Clients, Inbound},
        tail,
        wire::{self, ControlMsg, DataMsg, Hello, Line, OLDEST_PROTOCOL, PROTOCOL},
    },
    model::Status,
    peers::{self, Session},
    session::{self, ATTACH, Frame},
    store::Store,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::{broadcast, mpsc},
};

use crate::ipc::{AsyncLocalListener, AsyncLocalStream};
use tracing::{debug, error, info, warn};

use crate::Dirs;

/// Whether this process is currently running the daemon (`run_daemon`), so
/// in-process callers like `host_install::Installer` read `phone_endpoint`
/// directly instead of making a blocking Unix-socket RPC back to themselves.
static IN_DAEMON: AtomicBool = AtomicBool::new(false);

pub(crate) fn is_in_daemon() -> bool {
    IN_DAEMON.load(Ordering::Acquire)
}

struct InDaemonGuard;

impl InDaemonGuard {
    fn enter() -> Self {
        IN_DAEMON.store(true, Ordering::Release);
        Self
    }
}

impl Drop for InDaemonGuard {
    fn drop(&mut self) {
        IN_DAEMON.store(false, Ordering::Release);
    }
}

/// Each open control connection's sender and the link level it speaks.
static CONNECTED: std::sync::LazyLock<parking_lot::Mutex<Vec<(u64, String, u32)>>> =
    std::sync::LazyLock::new(Default::default);
static CONNECTIONS: AtomicU64 = AtomicU64::new(0);

/// Every client and peer linked to this daemon, in either direction, with
/// the link level each speaks.
fn clients(core: &Core) -> Vec<Value> {
    let incoming = CONNECTED
        .lock()
        .iter()
        .map(|(_, name, level)| (name.clone(), json!(level)))
        .collect::<Vec<_>>();
    let outgoing = core.state.peers.summary().into_iter().filter_map(|host| {
        let level = host["daemon"]["linkLevel"].clone();
        (!level.is_null()).then(|| (host["name"].as_str().unwrap_or("a peer").to_owned(), level))
    });
    incoming
        .into_iter()
        .chain(outgoing)
        .map(|(name, level)| json!({"name": name, "linkLevel": level}))
        .collect()
}

/// Removes its control connection from `CONNECTED` when the connection ends.
struct Connected(u64);

impl Drop for Connected {
    fn drop(&mut self) {
        CONNECTED.lock().retain(|(open, ..)| *open != self.0);
    }
}

/// The control line that drains this daemon while its connection stays open
/// (`river_pilot_core::agent::drain`).
pub const DRAIN: &str = "drain";
/// The control socket's command for the deletion of local history's record.
pub const LOCAL_HISTORY: &str = "local-history";
/// The control socket's command to go on with the deletion recorded.
pub const LOCAL_HISTORY_RETRY: &str = "local-history-retry";

/// Lines a plain control-socket command's writer holds.
const SESSION_QUEUE: usize = 32;
pub(crate) const MAX_CONTROL_LINE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_HANDSHAKE_LINE_BYTES: usize = 64 * 1024;
pub(crate) const MAX_HELD_CALLS: usize = 256;

struct SocketGuard {
    path: PathBuf,
    #[cfg(unix)]
    identity: Option<(u64, u64, i64, i64)>,
    #[cfg(target_os = "linux")]
    pinned_inode: Option<std::os::fd::OwnedFd>,
    armed: bool,
}

impl SocketGuard {
    fn capture(path: PathBuf) -> Self {
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            fs_err::symlink_metadata(&path)
                .ok()
                .map(|meta| (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
        };
        #[cfg(target_os = "linux")]
        let pinned_inode = {
            use rustix::fs::{CWD, Mode, OFlags, openat};
            openat(
                CWD,
                &path,
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .ok()
        };
        Self {
            path,
            #[cfg(unix)]
            identity,
            #[cfg(target_os = "linux")]
            pinned_inode,
            armed: true,
        }
    }

    fn unlink(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let Some((dev, ino, ctime, ctime_nsec)) = self.identity else {
                return;
            };
            if let Ok(meta) = fs_err::symlink_metadata(&self.path)
                && meta.dev() == dev
                && meta.ino() == ino
                && meta.ctime() == ctime
                && meta.ctime_nsec() == ctime_nsec
            {
                let _ = fs_err::remove_file(&self.path);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = fs_err::remove_file(&self.path);
        }
        #[cfg(target_os = "linux")]
        drop(self.pinned_inode.take());
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        self.unlink();
    }
}

/// How a daemon's [`run_daemon`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// On a signal, or staying down for another app's daemon: exit with
    /// success, which stops a supervisor's restarts.
    Done,
    /// To be started again, as deleting local history asks: exit with
    /// `river_pilot_core::local_history::RESTART_STATUS`, a failure every
    /// supervisor restarts.
    Restart,
}

impl Stopped {
    /// The status the process exits with.
    pub fn exit_code(self) -> std::process::ExitCode {
        match self {
            Self::Done => std::process::ExitCode::SUCCESS,
            Self::Restart => {
                std::process::ExitCode::from(river_pilot_core::local_history::RESTART_STATUS)
            }
        }
    }
}

/// Runs the daemon (`run_daemon`) on a runtime of its own, its threads named
/// `thread_name`, to the very end of its process: the runtime dropped, and
/// every task it ran with it, so every ssh one held is given up on, asked
/// to stop (SIGTERM); then, however the daemon ended, each one still
/// running is killed, its leader alone, never its group, which holds
/// what a shared master it made carries its connection over
/// (`kill_shared_leaders`, `Leftovers::Shared`). The kill reaches every such
/// ssh in this process, so only a daemon's own process ends with it: a
/// test's daemon run in a process of other tests' own (`run_daemon`) never
/// does.
pub fn run_daemon_to_its_end(
    dirs: &Dirs,
    isolation: river_pilot_harness::isolation::ToolIsolation,
    thread_name: &str,
) -> Result<Stopped> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name(thread_name)
        .build()
        .context("starting the tokio runtime")?;
    let mut shutdown_core: Option<Core> = None;
    let stopped = runtime.block_on(run_daemon_inner(dirs, isolation, Some(&mut shutdown_core)));
    drop(runtime);
    // Run the clean-shutdown WAL fence & checkpoint strictly AFTER
    // `drop(runtime)` has finished all Tokio tasks (which may still record
    // interrupted tool calls while stopping) so no runtime task can commit
    // after `store-boot-state` is marked `clean`.
    if stopped.is_ok()
        && let Some(core) = shutdown_core
    {
        if let Some(mut store) = core
            .state
            .store
            .try_lock_for(river_pilot_core::store::SHUTDOWN_CHECKPOINT_TIMEOUT)
        {
            store.checkpoint_for_shutdown();
        } else {
            warn!("store lock still held after runtime drop; skipping clean shutdown boot marker");
        }
    }
    river_pilot_harness::environment::kill_shared_leaders();
    stopped
}

/// Runs the daemon until the process gets SIGTERM or SIGINT, and says how it
/// stopped. Nothing on the control socket stops it: a daemon owns its
/// threads, and only its service manager ends it. Its stop is the same
/// graceful one whatever
/// asked for it: every session and tool ends before it returns. One that
/// stops on an error once it owns the data directory (its socket bound and
/// the store's lock held), while a deletion of local history is still to
/// finish, says why on that deletion's record (`local_history::note_stopped`),
/// for the window to show with Retry; one that fails before that, beside a
/// daemon that runs, touches nothing of it.
///
/// The store's lock goes to the store as it opens (`Store::open_locked`),
/// and every connection to the database holds it (`store::connect`): it
/// goes once the last has closed, on whichever runtime or thread. Tasks
/// still hold the store after this returns, and some still write to it, as
/// a session records a tool call the stop interrupted; a daemon starting
/// meanwhile waits for it to exit (`take_store`).
///
/// Its tool commands run where `isolation` says: in the user's systemd
/// manager for the daemon's own entry points
/// (`ToolIsolation::for_the_daemon`: `river-pilot-daemon run`, the app's own
/// daemon), or, for a test, in this process's own cgroup
/// (`ToolIsolation::none`, which only a test build can name), where nothing
/// reaches a user manager. Every caller says which.
pub async fn run_daemon(
    dirs: &Dirs,
    isolation: river_pilot_harness::isolation::ToolIsolation,
) -> Result<Stopped> {
    run_daemon_inner(dirs, isolation, None).await
}

async fn run_daemon_inner(
    dirs: &Dirs,
    isolation: river_pilot_harness::isolation::ToolIsolation,
    shutdown_core: Option<&mut Option<Core>>,
) -> Result<Stopped> {
    let started = Instant::now();
    fs_err::create_dir_all(&dirs.root)?;
    fs_err::create_dir_all(&dirs.state)?;
    // The executable as this daemon started, which its status reports: a
    // window decides from it whether this daemon is its own app's.
    let executable = std::env::current_exe().ok();
    if let Some(other) = another_apps_daemon(dirs, executable.as_deref()) {
        info!(
            socket = %dirs.socket.display(),
            daemon = %other.display(),
            "another app's river-pilot-daemon serves this store; staying down until this app starts again"
        );
        return Ok(Stopped::Done);
    }
    if let Some(version) = this_build_serves(dirs, executable.as_deref()) {
        // Another launcher started this same build first (the window's
        // restart loop, or launchd's agent while the window also asked):
        // the daemon the user needs is up, so exiting cleanly keeps a
        // supervisor from restarting this one against it every few seconds.
        info!(
            socket = %dirs.socket.display(),
            %version,
            "this build's river-pilot-daemon already serves this store; standing down"
        );
        return Ok(Stopped::Done);
    }
    let listener = bind(dirs)?;
    let mut socket_guard = SocketGuard::capture(dirs.socket.clone());
    let exclusive = match take_store(dirs, executable.as_deref()).await? {
        Took::Store(exclusive) => exclusive,
        Took::StayDown(other) => {
            info!(
                store = %dirs.root.display(),
                holder = %other.display(),
                "another app holds this store; staying down until this app starts again"
            );
            socket_guard.unlink();
            drop(listener);
            return Ok(Stopped::Done);
        }
    };
    // Whatever this daemon waited for, it no longer waits; nor does one an
    // earlier start left saying so, killed while it waited.
    clear_store_wait(dirs);
    let lock = river_pilot_core::store::StoreLock::new(exclusive);
    // From here this daemon owns the data directory, and only it writes the
    // deletion's record: a start that fails from here on says why on it.
    let owned: Result<Stopped> = async {
        // However this run ends from here, failed or stopped, its lock says
        // it is stopping before its socket closes: this guard goes first of
        // what the run holds, the listener after it (`Serving` does the same
        // for the socket once it accepts). A daemon starting meanwhile then
        // waits for this one rather than failing (`take_store`).
        let _stopping = StoppingOnExit(lock.clone());
        // Before this run opens what it serves: the limit on open files a
        // launcher starts a process with is too small for a host running
        // many tool commands at once (`open_files`).
        river_pilot_core::open_files::raise();
        // Settings that do not load start River Pilot closed rather than stop it
        // (`config::degrade`): the window opens and names the file to fix.
        // A deletion of local history still waits for settings that read.
        let (config, unloaded) = match river_pilot_core::config::load(&dirs.config) {
            Ok(config) => (config, None),
            Err(error) if river_pilot_core::local_history::requested(&dirs.root) => return Err(error),
            Err(error) => {
                error!(error = format!("{error:#}"), "the settings did not load; running closed");
                (river_pilot_core::config::Config::closed(), Some(error))
            }
        };
        let archive = match config.archive_directory.trim() {
            "" => dirs.root.join("archive"),
            directory => PathBuf::from(directory),
        };
        // Deleting local history, if asked for, before anything opens the store
        // or copies the Mac app's old one in.
        let history = river_pilot_core::local_history::prepare(
            &dirs.root,
            &archive,
            legacy_mac_directory().as_deref(),
        )?;
        // Held for the daemon's lifetime: a build from before the daemon cannot
        // open the original Mac store while this daemon serves the copy. Not
        // while a deletion of local history is unfinished: the old store's
        // history would come back into the new one.
        let (notice, legacy_fence) = if river_pilot_core::local_history::requested(&dirs.root) {
            (None, None)
        } else {
            adopt_legacy_mac_store(dirs)?
        };
        let legacy_fence = Arc::new(legacy_fence);
        adopt_attach_toml(dirs)?;
        let hosts = river_pilot_core::config::Hosts::load_from(&dirs.hosts)
            .with_context(|| format!("reading {}", dirs.hosts.display()))?;
        if let Some(manager) = isolation.into_manager() {
            let key = tool_slice_key(&dirs.root);
            tokio::task::spawn_blocking(move || river_pilot_harness::isolation::init(&key, manager))
                .await
                .context("the tool isolation task failed")??;
        }
        // Kept to say on the lock that this daemon is stopping, without
        // waiting on the store itself (`mark_stopping`).
        let store_lock = lock.clone();
        let mut store = Store::open_locked(&dirs.root, lock.clone())
            .with_context(|| format!("opening the River Pilot database in {}", dirs.root.display()))?;
        // This daemon holds its store: no other run on the same data, whose
        // command slices carry the same key, is left to finish with them.
        // Done before any command of this run starts, so its own slices are
        // never swept before their counts are read.
        tokio::task::spawn_blocking(river_pilot_harness::isolation::sweep_command_slices)
            .await
            .context("the tool slice sweep task failed")?;
        // Once per daemon start, off the serving path: reclaim any abandoned
        // SQLite background-verification snapshots left behind after a reboot
        // (strictly preserving active flock-locked verifiers and live handoffs).
        let _bg_verify_sweep = crate::bg_verify_sweep::spawn_startup_sweep(dirs.root.clone());
        if let Some(history) = history
            && history.finish(&mut store)?
        {
            // A full reset finished: start again, before serving, on the
            // settings a first run has, none of them read yet from what went.
            info!("full reset done; starting again for a first run");
            return Ok(Stopped::Restart);
        }
        if !config.archive_directory.trim().is_empty() {
            store.set_archive_dir(archive);
        }
        let version = std::env::current_exe()
            .ok()
            .and_then(|executable| version_of(&executable))
            .unwrap_or_else(|| format!("daemon {}", env!("CARGO_PKG_VERSION")));
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()))
            .unwrap_or_else(|| dirs.root.clone());
        // Named already when `river-pilot-daemon` started (`cli::main`); this
        // covers a daemon another binary runs.
        name_this_build();
        let install = Install {
            root: dirs.root.clone(),
            resource_dir: exe_dir,
            system_config_dir: dirs
                .config
                .parent()
                .and_then(|dir| dir.parent())
                .map(|dir| dir.to_path_buf())
                .unwrap_or_else(|| dirs.root.clone()),
            version: version.clone(),
        };
        let state = Arc::new(State::new(install, store, config, notice)?);
        let broadcast = Arc::new(Broadcast::for_daemon(tokio::runtime::Handle::current()));
        let core = Core::new(state, broadcast.clone(), broadcast.clone());
        if let Some(error) = &unloaded {
            river_pilot_core::config::degrade(&core, &dirs.config, error);
        }
        // Before any peer is dialed or linked: a shared daemon dials none and
        // refuses trusted host links.
        let initial_shared = core.state.config.lock().shared_daemon.enabled;
        core.platform.set_shared_daemon(initial_shared);
        core.state.peers.set_shared(initial_shared);
        let _in_daemon = InDaemonGuard::enter();
        match unloaded {
            Some(_) => river_pilot_core::app::start_closed(&core),
            None => {
                river_pilot_core::app::start(&core);
                // Seed `phone_endpoint`'s wanted state synchronously from
                // `connections.toml` and `iroh-hosts.toml` BEFORE dialing
                // peers so pre-existing `[[dial]]` hosts wait on the starting
                // endpoint instead of observing `Off` and tripping `ssh_fallback`.
                river_pilot_core::phones::configure(&core);
            }
        }
        // Settings → Hosts installs River Pilot on a host with this daemon's installer.
        river_pilot_core::host_install::register(&core, Arc::new(crate::host_install::Installer::new()));
        // Record this daemon's exact control socket path before dialing peers
        // so outbound `iroh-proxy` commands target this isolated socket.
        *core.state.control_socket.lock() = Some(dirs.socket.clone());
        // Register the SSH bootstrap reacher for `host_iroh_reach`.
        river_pilot_core::iroh_hosts::register_reacher(&core, Arc::new(crate::iroh_reach::Reacher));
        let host = core.state.host.clone();
        peers::dial_all(
            &core,
            broadcast.clone(),
            &hosts,
            &river_pilot_core::ssh::bridge(&crate::install::daemon_script("link")),
        );
        info!(
            %host,
            %version,
            socket = %dirs.socket.display(),
            peers = hosts.hosts.len(),
            "river-pilot-daemon running"
        );

        // SIGTERM and SIGINT, each with its sender: a stop one of this
        // daemon's own tool commands sends is refused. On Windows, also listen
        // on the per-instance Named Event signaled by `river-pilot daemon stop`.
        #[cfg(unix)]
        let mut stops = river_pilot_harness::stop_signal::listen()?;
        #[cfg(windows)]
        let mut stops = river_pilot_harness::stop_signal::listen_with_event(
            &river_pilot_installer::ipc::stop_event_name_for_path(&dirs.socket),
        )?;
        // The control socket's plain commands; `None` for a line that is none.
        let command = {
            let core = core.clone();
            let (host, version) = (host.clone(), version.clone());
            let fence = legacy_fence.clone();
            let executable = executable.clone();
            move |line: &str| match line {
                "status" => Some(status(
                    &core,
                    &host,
                    &version,
                    executable.as_deref(),
                    started,
                )),
                RETIRE_MAC_STORE => Some(Ok(retire_mac_store(&core, (*fence).as_ref()))),
                // The deletion of local history's record, this process's own
                // failures included, and going on with it after one, for the
                // window, which follows it before it links.
                LOCAL_HISTORY => Some(river_pilot_core::local_history::status(&core.state.root)),
                // Its revocations wait on other hosts: as a task, which
                // the stop ends, not on this blocking thread, which the
                // daemon's exit would wait for.
                LOCAL_HISTORY_RETRY => Some({
                    let core = core.clone();
                    let runtime = core.runtime().clone();
                    as_a_task(&runtime, async move {
                        river_pilot_core::local_history::retry(&core).await
                    })
                    .map(|()| serde_json::json!({}))
                }),
                _ => None,
            }
        };
        // Sessions run on their own runtime, with their own reactor: a pong, a
        // focus change, and every frame's write never wait for a core worker
        // that is blocked on the store.
        let sessions = SessionRuntime::start()?;
        #[cfg(unix)]
        let serving = Serving {
            listener: listener
                .into_std()
                .context("detaching the control socket")?,
            lock: store_lock.clone(),
        };
        #[cfg(windows)]
        let serving = Serving {
            listener: WinListener::Unbound(listener),
            lock: store_lock.clone(),
        };
        let mut accepting = sessions.handle().spawn(accept(
            serving,
            core.clone(),
            broadcast.clone(),
            command,
            host.as_str().into(),
            version.as_str().into(),
        ));
        // Once it serves: the threads that retired or went while no sweep ran (one a stop cut
        // short; the retirements and deletions the store makes as it opens) let go of the
        // simulators they owned. Nothing is read unless the record of them exists.
        river_pilot_core::simulator::lifecycle::threads_retired(&core);
        let stopped = loop {
            tokio::select! {
                accepted = &mut accepting => {
                    break accepted
                        .context("the session runtime failed")
                        .and_then(|accepted| accepted)
                        .and_then(|()| {
                            Err(anyhow::anyhow!("the control socket stopped accepting connections"))
                        });
                }
                stop = stops.next() => {
                    let stop = match stop {
                        Ok(stop) => stop,
                        Err(error) => break Err(error),
                    };
                    let lost = stops.lost();
                    if lost > 0 {
                        warn!(lost, "{lost} stop signals came faster than they could be read; the senders of all but the latest of each are unknown");
                    }
                    let sender = &stop.sender;
                    if !sender.stops() {
                        // A command an agent ran, signalling the parent of
                        // something it started, say, or a sender that could
                        // not be told from one: not a stop of River Pilot. The
                        // service manager's own stop ends in SIGKILL after
                        // its timeout even so.
                        warn!(
                            signal = %stop.signal,
                            sender = sender.pid,
                            command = sender.command.as_deref().unwrap_or(""),
                            scope = sender.scope.as_deref().unwrap_or(""),
                            "refusing to stop on {} from {sender}",
                            stop.signal,
                        );
                        continue;
                    }
                    info!(
                        signal = %stop.signal,
                        sender = sender.pid,
                        command = sender.command.as_deref().unwrap_or(""),
                        "stopping on {} from {sender}",
                        stop.signal,
                    );
                    break Ok(false);
                }
                () = core.state.restart.notified() => { info!("stopping to be started again"); break Ok(true); }
            }
        };
        // The first step of any stop, while the socket still answers: from
        // here this daemon is leaving, and a daemon starting meanwhile waits
        // for it rather than taking it for a healthy one (`take_store`).
        // Nothing after this goes back to serving: a restart is this process
        // exiting for its supervisor to start a new one.
        mark_stopping(&store_lock);
        // The installer an update-setting pass runs is not waited for: one
        // that waits for the installer's lock, which an upgrade holds while
        // it restarts this daemon, would hold the stop until that wait gave
        // up. For a restart too, which no group otherwise hears of.
        river_pilot_core::update_setting::stop();
        // Every link this daemon dials ends now, with any ssh still being
        // set up for it: none outlives the daemon.
        let dialed = core.state.peers.dialed();
        for link in &dialed {
            link.stop();
        }
        for link in &dialed {
            link.ended().await;
        }
        if !matches!(stopped, Ok(true)) {
            // A stop: the programs this daemon runs in groups of their own
            // (a git, a gh) get it too, as they did when they shared its
            // group, so a hung one cannot hold up what the shutdown waits
            // for; their owners reap them. After `mark_stopping`, which a
            // starting daemon reads first: this can wait on the registry's
            // lock.
            river_pilot_harness::environment::signal_live_groups(
                river_pilot_harness::environment::SIGTERM,
            );
        }
        // Phones on Iroh hear that this daemon is stopping or restarting,
        // and come back at once to the next one.
        river_pilot_core::phones::stopping().await;
        core.state.agent.shutdown();
        let settled = core.state.agent.settle_external_approvals(&core);
        river_pilot_core::process::record_stop(&core);
        // Unlink before closing the listener so a replacement daemon keeps its socket.
        socket_guard.unlink();
        drop(sessions);
        // Drain most WAL frames before returning so final shutdown checkpoint
        // after `drop(runtime)` completes in milliseconds; do not mark `clean`
        // or fence writes yet because runtime tasks shutting down during
        // `drop(runtime)` may still record interrupted tool calls.
        let pre_flush_core = core.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let store = pre_flush_core.state.store.lock();
            let _ = store
                .checkpoint_wal_passive(river_pilot_core::store::SHUTDOWN_CHECKPOINT_TIMEOUT);
        })
        .await;
        if let Some(slot) = shutdown_core {
            *slot = Some(core.clone());
        }
        let restart = match stopped {
            Ok(restart) => {
                settled?;
                restart
            }
            Err(error) => {
                if let Err(settle_error) = settled {
                    tracing::warn!(
                        error = %format!("{settle_error:#}"),
                        "settling outside-turn approvals during error shutdown"
                    );
                }
                return Err(error);
            }
        };
        Ok(if restart {
            Stopped::Restart
        } else {
            Stopped::Done
        })
    }
    .await;
    if let Err(error) = &owned {
        river_pilot_core::local_history::note_stopped(&dirs.root, error);
    }
    owned
}

/// Runs `work` to its end as a task of `runtime`, from a blocking thread of
/// it, as a control command does. A task, unlike that thread, is ended by
/// the runtime's shutdown, which the daemon's exit waits on (`cli.rs`): so
/// is the wait for it, and work that waits on another host never holds up
/// the stop.
pub(crate) fn as_a_task<T: Send + 'static>(
    runtime: &tokio::runtime::Handle,
    work: impl std::future::Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    match runtime.block_on(runtime.spawn(work)) {
        Ok(done) => done,
        Err(ended) if ended.is_cancelled() => {
            Err(ended).context("the daemon stopped before it finished")
        }
        Err(ended) => Err(ended).context("the work it ran panicked"),
    }
}

/// The control socket's command that sets aside the copied trees of the
/// Mac app's old store (`river-pilot daemon retire-mac-store`).
pub const RETIRE_MAC_STORE: &str = "retire-mac-store";

/// Sets aside the trees of the store the Mac app kept before the daemon
/// that this daemon's copy holds byte for byte, and answers with what was
/// done or `{"error": …}`. The daemon does this itself because it is the
/// one holding that directory's lock for as long as it runs.
fn retire_mac_store(core: &Core, fence: Option<&river_pilot_core::store::Exclusive>) -> Value {
    let done = || -> Result<Value> {
        let Some(fence) = fence else {
            bail!("this daemon serves no copy of a Mac store from before the daemon");
        };
        let root = &core.state.root;
        let files = &core.state.files;
        let archive = core.state.store.lock().archive_root().to_owned();
        let aside = river_pilot_core::snapshot::legacy_aside(&fence.root);
        let retired =
            river_pilot_core::snapshot::retire_legacy_store(root, fence, &aside, files, &archive)?;
        Ok(serde_json::to_value(retired)?)
    };
    done().unwrap_or_else(|error| {
        warn!(error = %format!("{error:#}"), "setting the Mac app's old store aside failed");
        json!({"error": format!("{error:#}")})
    })
}

/// An `attach.toml` from before every machine ran its own daemon names
/// the host this machine's threads live on; it becomes the first entry of
/// `hosts.toml` and the default host, and the file goes.
/// On a Mac, moves the store an app from before the daemon kept in its
/// Application Support folder into the daemon's data directory; returns a
/// notice for the window when the user must decide. Elsewhere, and with
/// `RIVER_PILOT_DATA_DIR` set, it does nothing.
/// The Mac app's store from before the daemon, where this daemon would
/// adopt it from (`adopt_legacy_mac_store`).
fn legacy_mac_directory() -> Option<PathBuf> {
    if !cfg!(target_os = "macos")
        || std::env::var_os("RIVER_PILOT_HOME").is_some()
        || std::env::var_os("RIVER_PILOT_DATA_DIR").is_some()
        || std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV).is_some()
        || river_pilot_core::config::dev_build()
        || river_pilot_core::instance::is_renamed()
    {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(river_pilot_core::snapshot::legacy_mac_directory(&home))
}

fn adopt_legacy_mac_store(
    dirs: &Dirs,
) -> Result<(Option<String>, Option<river_pilot_core::store::Exclusive>)> {
    let Some(old) = legacy_mac_directory() else {
        return Ok((None, None));
    };
    let (outcome, fence) = river_pilot_core::snapshot::adopt_legacy_store(&dirs.root, &old)?;
    let notice = match outcome {
        river_pilot_core::snapshot::LegacyStore::Notice(notice) => {
            warn!(%notice, "the Mac app's store from before the daemon was not moved");
            Some(notice)
        }
        _ => None,
    };
    Ok((notice, fence))
}

fn adopt_attach_toml(dirs: &Dirs) -> Result<()> {
    let attach = dirs.config.with_file_name("attach.toml");
    if !attach.exists() {
        return Ok(());
    }
    if !dirs.hosts.exists() {
        let text = fs_err::read_to_string(&attach)?;
        let parsed: toml::Value =
            toml::from_str(&text).with_context(|| format!("decoding {}", attach.display()))?;
        if let Some(name) = parsed["host"].as_str().filter(|name| !name.is_empty()) {
            let hosts = river_pilot_core::config::Hosts {
                default_host: name.to_owned(),
                hosts: vec![river_pilot_core::config::Host {
                    name: name.to_owned(),
                    workspace: String::new(),
                    command: Vec::new(),
                    shared: false,
                }],
            };
            hosts.save_to(&dirs.hosts)?;
            info!(host = %name, path = %dirs.hosts.display(), "attach.toml's host is the first entry of hosts.toml");
        }
    }
    fs_err::remove_file(&attach)?;
    Ok(())
}

/// The runtime every control connection runs on. Dropping it stops it
/// without waiting, which is safe from inside the daemon's own runtime.
pub(crate) struct SessionRuntime(Option<tokio::runtime::Runtime>);

impl SessionRuntime {
    pub(crate) fn start() -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("river-pilot-daemon-session")
            .enable_all()
            .build()
            .context("starting the session runtime")?;
        Ok(Self(Some(runtime)))
    }

    pub(crate) fn handle(&self) -> tokio::runtime::Handle {
        self.0
            .as_ref()
            .expect("the session runtime runs until dropped")
            .handle()
            .clone()
    }
}

impl Drop for SessionRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

#[cfg(windows)]
pub(crate) enum WinListener {
    Unbound(crate::ipc::UnboundLocalListener),
    Bound(AsyncLocalListener),
    Empty,
}

#[cfg(windows)]
impl WinListener {
    fn bind_here(&mut self) -> Result<&mut AsyncLocalListener> {
        if matches!(self, Self::Unbound(_)) {
            let Self::Unbound(unbound) = std::mem::replace(self, Self::Empty) else {
                unreachable!();
            };
            *self = Self::Bound(unbound.into_async().context("serving the control pipe")?);
        }
        match self {
            Self::Bound(listener) => Ok(listener),
            _ => bail!("control pipe listener unavailable"),
        }
    }
}

/// The control socket a daemon serves, with its store's lock: however the
/// accepting ends, the lock says this daemon is stopping before the socket
/// closes (`mark_stopping`).
pub(crate) struct Serving {
    #[cfg(unix)]
    pub(crate) listener: std::os::unix::net::UnixListener,
    #[cfg(windows)]
    pub(crate) listener: WinListener,
    pub(crate) lock: river_pilot_core::store::StoreLock,
}

impl Drop for Serving {
    /// Runs before the listener, a field, closes.
    fn drop(&mut self) {
        mark_stopping(&self.lock);
    }
}

/// Says on the store's lock that this run is stopping as it ends, failed or
/// not: what `_stopping` in `run_daemon` holds.
struct StoppingOnExit(river_pilot_core::store::StoreLock);

impl Drop for StoppingOnExit {
    fn drop(&mut self) {
        mark_stopping(&self.0);
    }
}

/// Accepts control connections and serves each on the session runtime.
/// `serving`'s own descriptor keeps the socket open until it goes, after
/// this one's copy: the lock is marked before the socket closes.
async fn accept(
    #[cfg_attr(unix, allow(unused_mut))] mut serving: Serving,
    core: Core,
    broadcast: Arc<Broadcast>,
    command: impl Fn(&str) -> Option<Result<Value>> + Clone + Send + 'static,
    host: Arc<str>,
    version: Arc<str>,
) -> Result<()> {
    #[cfg(unix)]
    let mut listener = AsyncLocalListener::from_std(
        serving
            .listener
            .try_clone()
            .context("sharing the control socket")?,
    )
    .context("serving the control socket")?;
    #[cfg(windows)]
    let listener = serving.listener.bind_here()?;
    let clients = Arc::new(Clients::default());
    let mut sessions = 0;
    loop {
        let stream = listener
            .accept()
            .await
            .context("accepting on the control socket")?;
        sessions += 1;
        let focus = Focus {
            platform: broadcast.clone(),
            session: sessions,
            revoked: Arc::default(),
            window: false,
        };
        let (core, events, command, host, version, clients) = (
            core.clone(),
            broadcast.frames.subscribe(),
            command.clone(),
            host.clone(),
            version.clone(),
            clients.clone(),
        );
        tokio::spawn(async move {
            if let Err(error) = serve(
                stream, &core, events, command, focus, &host, &version, clients,
            )
            .await
            {
                warn!(error = %format!("{error:#}"), "control connection failed");
            }
        });
    }
}

#[cfg(unix)]
pub(crate) fn bind(dirs: &Dirs) -> Result<AsyncLocalListener> {
    crate::dirs::ensure_socket_parent(&dirs.socket)?;
    crate::dirs::verify_socket_path(&dirs.socket)
        .with_context(|| format!("validating {}", dirs.socket.display()))?;
    if dirs.socket.exists() {
        if crate::dirs::connect_unix(&dirs.socket).is_ok() {
            bail!(
                "another river-pilot-daemon answers on {}; stop it first",
                dirs.socket.display()
            );
        }
        fs_err::remove_file(&dirs.socket)?;
    }
    let listener = AsyncLocalListener::bind(&dirs.socket)
        .with_context(|| format!("binding {}", dirs.socket.display()))?;
    // Only this account reaches it, whatever the umask or the directory it
    // is in; `serve` refuses another account's connection all the same.
    std::fs::set_permissions(
        &dirs.socket,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .with_context(|| format!("making {} private", dirs.socket.display()))?;
    Ok(listener)
}

#[cfg(windows)]
pub(crate) fn bind(dirs: &Dirs) -> Result<crate::ipc::UnboundLocalListener> {
    crate::dirs::ensure_socket_parent(&dirs.socket)?;
    crate::dirs::verify_socket_path(&dirs.socket)
        .with_context(|| format!("validating {}", dirs.socket.display()))?;
    // `FILE_FLAG_FIRST_PIPE_INSTANCE` inside `UnboundLocalListener::bind` atomically
    // rejects a second daemon on the same pipe without probing and causing a
    // transient disconnect on an already-bound listener, and leaves IOCP
    // association deferred until `SessionRuntime` calls `bind_here()`.
    crate::ipc::UnboundLocalListener::bind(&dirs.socket)
        .with_context(|| format!("binding {}", dirs.socket.display()))
}

/// Whether a connection from `uid` is this daemon's own account's: the
/// only one it serves. A window, a linked host's ssh session and the CLI
/// all run as the account; another account, root included, is refused
/// before anything is read, since a linked daemon is trusted with this
/// account's threads, commands and sign-ins.
#[cfg(unix)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn same_account(uid: Option<u32>) -> bool {
    uid == Some(rustix::process::geteuid().as_raw())
}

#[cfg(not(unix))]
#[allow(dead_code)]
pub(crate) fn same_account(_uid: Option<u32>) -> bool {
    true
}

/// The process at the other end of a control connection, for the log:
/// pid, executable, and command line where the platform shows them.
fn describe_peer(pid: Option<i32>) -> String {
    let Some(pid) = pid else {
        return "unknown".to_owned();
    };
    let exe = fs_err::read_link(format!("/proc/{pid}/exe"))
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let cmdline = fs_err::read(format!("/proc/{pid}/cmdline"))
        .map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .replace('\0', " ")
                .trim()
                .to_owned()
        })
        .unwrap_or_default();
    format!("pid={pid} exe={exe} cmdline={cmdline:?}")
}

/// Names this process's build (`app::BUILD` and `app::BUILD_TIMESTAMP`) from
/// the `build-id` and optional `build-timestamp` files beside its executable,
/// when present: the installer's, or a published desktop's install on a host
/// (`install::published_build`).
pub fn name_this_build() {
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    if let Some(build) = dir.as_deref().and_then(installed_build) {
        let _ = river_pilot_core::app::BUILD.set(build);
        if let Some(timestamp) = dir.as_deref().and_then(installed_build_timestamp) {
            let _ = river_pilot_core::app::BUILD_TIMESTAMP.set(timestamp);
        }
    }
}

/// The build the installer named in `dir`'s `build-id` file, if any.
pub fn installed_build(dir: &Path) -> Option<String> {
    let build = fs_err::read_to_string(dir.join("build-id")).ok()?;
    // Only an id the installer parses: one that does not names no build,
    // as a development build names none.
    let build = river_pilot_installer::BuildId::parse(build.trim()).ok()?;
    Some(build.as_str().to_owned())
}

/// The monotonic UTC Unix epoch build timestamp recorded in `dir`'s
/// `build-timestamp` file, if present and positive.
pub fn installed_build_timestamp(dir: &Path) -> Option<u64> {
    let raw = fs_err::read_to_string(dir.join("build-timestamp")).ok()?;
    raw.trim().parse::<u64>().ok().filter(|&ts| ts > 0)
}

/// The executable of the daemon from another app that answers on this
/// daemon's socket, or holds it while it opens the store (whose lock then
/// names it), when one does: that app's turn on the shared store. A daemon
/// of this app (an older build an update left running) is not one; `bind`
/// refuses to start beside it as before.
fn another_apps_daemon(dirs: &Dirs, own: Option<&Path>) -> Option<std::path::PathBuf> {
    crate::dirs::connect_unix(&dirs.socket).ok()?;
    let running = match crate::control::call(&dirs.socket, "status") {
        Ok(status) => crate::owner::running_executable(&status),
        Err(_) => crate::owner::store_holder(&dirs.root),
    };
    running.filter(|other| !owned(other, own))
}

/// The version a daemon run from `executable` reports: a hash of the file.
fn version_of(executable: &Path) -> Option<String> {
    let bytes = fs_err::read(executable).ok()?;
    Some(format!("daemon {}", &crate::ssh::sha256_hex(&bytes)[..16]))
}

/// The version of the daemon answering on this daemon's socket when it is
/// this app's and this very build (the same version as `own`, its
/// executable): one already serves what this one would. An older build of
/// this app is not one; `bind` refuses to start beside it, and launchd
/// retries this one until the window or an update replaces it.
fn this_build_serves(dirs: &Dirs, own: Option<&Path>) -> Option<String> {
    let own = own?;
    crate::dirs::connect_unix(&dirs.socket).ok()?;
    let status = crate::control::call(&dirs.socket, "status").ok()?;
    let running = crate::owner::running_executable(&status)?;
    let version = status["version"].as_str()?;
    (owned(&running, Some(own)) && version_of(own).as_deref() == Some(version))
        .then(|| version.to_owned())
}

/// Whether `other` is this app's executable (`owner::same_app`); with no
/// executable of its own to compare, this daemon claims nothing.
/// How a starting daemon came out of the store's lock.
pub(crate) enum Took {
    /// It holds the store.
    Store(river_pilot_core::store::Exclusive),
    /// Another app, which runs this executable, holds it.
    StayDown(PathBuf),
}

/// Says on the store's lock that this daemon is stopping
/// (`owner::STOPPING`).
fn mark_stopping(lock: &river_pilot_core::store::StoreLock) {
    if let Err(error) = lock.describe("river-pilot-daemon", crate::owner::STOPPING) {
        warn!(error = %format!("{error:#}"), "saying on the store's lock that this daemon is stopping");
    }
}

/// Takes the store's lock for a daemon running `executable`, never blocking
/// on the lock itself. A held lock is looked at, its text and its holder's
/// executable read anew each round, and waited on only while its holder is
/// proven to be leaving: this app's own that says on the lock it is
/// stopping (`mark_stopping`, the first step of its stop), or one the kernel
/// shows exiting (`owner::exiting`). Then this waits for that process to
/// exit (`owner::ExitWatch`), however long that takes, and looks again: the
/// lock may be free, or held by another process with a holder of its own.
/// Any other holder of this app's, a daemon serving another control socket
/// (as one started with another `XDG_RUNTIME_DIR` does) or another of its
/// commands, fails the start at once, named; so does a holder whose exit
/// has already been waited for, such as a zombie, which holds nothing, and
/// so does this process itself. A lock let go between the try and the look
/// gets one more try. Another app's holder keeps the store; any other
/// failure, to open or write the lock file, is an error with its path, at
/// once.
pub(crate) async fn take_store(dirs: &Dirs, executable: Option<&Path>) -> Result<Took> {
    use crate::owner::Holder;
    let me = std::process::id();
    // Since the first wait began, for the log when the store is taken.
    let mut began: Option<Instant> = None;
    // Processes whose exit this has seen.
    let mut exited: Vec<u32> = Vec::new();
    loop {
        if let Some(exclusive) =
            river_pilot_core::store::Exclusive::try_acquire(&dirs.root, "river-pilot-daemon")?
        {
            if let Some(began) = began {
                clear_store_wait(dirs);
                info!(
                    waited_ms = began.elapsed().as_millis() as u64,
                    "took the store once its holder let it go"
                );
            }
            return Ok(Took::Store(exclusive));
        }
        let holder = crate::owner::holder(&dirs.root);
        let leaving = match &holder {
            Holder::Running(other) | Holder::Stopping(other, _) if !owned(other, executable) => {
                return Ok(Took::StayDown(other.clone()));
            }
            Holder::Stopping(_, pid) if *pid == me => bail!(
                "{} (this process itself holds it)",
                river_pilot_core::store::Exclusive::held(&dirs.root, "river-pilot-daemon")
            ),
            Holder::Stopping(_, pid) | Holder::Exiting(pid) if !exited.contains(pid) => Some(*pid),
            _ => None,
        };
        let Some(pid) = leaving else {
            // A holder that let go, or finished exiting, while it was looked
            // at has left the store: one more try before saying who holds it.
            #[cfg(test)]
            BEFORE_RETRY.with(|hook| {
                if let Some(hook) = hook.borrow_mut().take() {
                    hook();
                }
            });
            match river_pilot_core::store::Exclusive::try_acquire(&dirs.root, "river-pilot-daemon")?
            {
                Some(exclusive) => {
                    if began.is_some() {
                        clear_store_wait(dirs);
                    }
                    return Ok(Took::Store(exclusive));
                }
                None => {
                    if began.is_some() {
                        clear_store_wait(dirs);
                    }
                    bail!(
                        "{} (not another app's: {holder})",
                        river_pilot_core::store::Exclusive::held(&dirs.root, "river-pilot-daemon")
                    )
                }
            }
        };
        // The watch first, then a look that it is still that holder leaving:
        // a process that exits, and whose pid goes to another, between the
        // look above and the watch is then never the one waited on.
        let Some(watch) = crate::owner::ExitWatch::open(pid)
            .with_context(|| format!("watching process {pid}, which holds the store, exit"))?
        else {
            exited.push(pid);
            continue;
        };
        if crate::owner::holder(&dirs.root) != holder {
            continue;
        }
        say_waiting(dirs, pid);
        began.get_or_insert_with(Instant::now);
        tokio::task::spawn_blocking(move || watch.wait())
            .await
            .context("the wait for the store's holder to exit failed")?
            .with_context(|| {
                format!("waiting for process {pid}, which holds the store, to exit")
            })?;
        exited.push(pid);
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once in `take_store`, before its one more try.
    pub(crate) static BEFORE_RETRY: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// What a daemon waiting for the store says, beside the store's lock, for a
/// window connecting meanwhile to show (`waiting_for_store`): it, the
/// process it waits on, and the words.
const STORE_WAIT: &str = "store-wait.json";

/// Says what this daemon waits for, as it waits for process `pid`, which
/// holds the store, to exit: in `STORE_WAIT` for a window connecting
/// meanwhile, and in its log, so a holder that never goes is one a person
/// can see and end.
fn say_waiting(dirs: &Dirs, pid: u32) {
    let holder = fs_err::read_to_string(dirs.root.join("store.lock")).unwrap_or_default();
    let holder = holder.trim();
    let waiting = store_wait_text(holder);
    let note = json!({
        "waiter": std::process::id(),
        "holder": pid,
        "text": waiting,
    });
    if let Err(error) = fs_err::write(dirs.root.join(STORE_WAIT), note.to_string()) {
        warn!(error = %format!("{error:#}"), "telling a window what this daemon waits for");
    }
    info!(store = %dirs.root.display(), holder, "{waiting}");
}

/// Removes what a daemon waiting for the store said.
fn clear_store_wait(dirs: &Dirs) {
    match fs_err::remove_file(dirs.root.join(STORE_WAIT)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => warn!(error = %format!("{error:#}"), "clearing what this daemon waited for"),
    }
}

/// What a daemon waiting for the store held as the lock's text `holder`
/// names it says: `Waiting for the previous River Pilot daemon (pid N) to exit`.
pub(crate) fn store_wait_text(holder: &str) -> String {
    let named = holder.split_once(", ").map_or(holder, |(named, _)| named);
    match named.strip_prefix("river-pilot-daemon ") {
        Some(pid) => format!("Waiting for the previous River Pilot daemon {pid} to exit"),
        None if named.is_empty() => {
            "Waiting for another River Pilot to let the store go".to_owned()
        }
        None => format!("Waiting for {named} to let the store go"),
    }
}

/// What a daemon starting on the store at `root` waits for, while it waits
/// for another process of this app to exit (`take_store`, `say_waiting`):
/// only while the daemon that said so still runs and the process it named
/// still holds the store, so what a daemon killed while it waited left
/// says nothing.
pub fn waiting_for_store(root: &Path) -> Option<String> {
    let note: Value =
        serde_json::from_str(&fs_err::read_to_string(root.join(STORE_WAIT)).ok()?).ok()?;
    let waiter = u32::try_from(note["waiter"].as_u64()?).ok()?;
    crate::owner::executable_of(waiter)?;
    let lock = root.join("store.lock");
    if river_pilot_core::store::lock_held(&lock) != Some(true) {
        return None;
    }
    if let Some(holder) = note["holder"].as_u64() {
        let named = crate::owner::lock_pid(&fs_err::read_to_string(&lock).ok()?)?;
        if u64::from(named) != holder {
            return None;
        }
    }
    note["text"].as_str().map(str::to_owned)
}

fn owned(other: &Path, own: Option<&Path>) -> bool {
    own.is_some_and(|own| crate::owner::same_app(other, own))
}

fn status(
    core: &Core,
    host: &str,
    version: &str,
    executable: Option<&Path>,
    started: Instant,
) -> Result<Value> {
    let threads = core.state.store.lock().threads()?;
    // A turn counts from its admission, so heal's read after a drain sees
    // one admitted just before it.
    let turns = river_pilot_core::agent::running_turns(core)?;
    let count = |status: Status| {
        threads
            .iter()
            .filter(|thread| thread.status == status)
            .count()
    };
    Ok(json!({
        "host": host,
        "name": river_pilot_core::remote_control::computer_name(),
        "version": version,
        "build": river_pilot_core::app::label(version),
        "pid": std::process::id(),
        "executable": executable,
        "uptimeSecs": started.elapsed().as_secs(),
        "threads": {
            "total": threads.len(),
            "running": count(Status::Running),
            "waiting": count(Status::Waiting),
            "turns": turns,
            "draining": core.state.agent.draining(),
        },
        "hosts": core.state.peers.summary(),
        "clients": clients(core),
    }))
}

/// One attached session's claim on the daemon's window focus.
#[derive(Clone)]
struct Focus {
    platform: Arc<Broadcast>,
    session: u64,
    /// Set once the client is gone; calls it queued before that can no
    /// longer take focus.
    revoked: Arc<AtomicBool>,
    /// The session is a window's, not a linked host's. A window's focus is
    /// also this daemon's own (`Broadcast::own_focused`), which goes on to
    /// the hosts it dials. A host's relayed focus stops here: it can never
    /// change what is relayed, so in a ring of hosts it never comes back
    /// around and takes the focus from the window it started at.
    window: bool,
}

impl Focus {
    /// Takes the focus for this session, or clears it if this session still
    /// holds it. A revoked session, or one the client already replaced,
    /// leaves focus alone. The whole check-and-change runs under the
    /// platform's focus lock, so a revoke and a focus call from the same
    /// session cannot interleave.
    fn set(&self, core: &Core, focused: bool, thread: Option<Option<String>>) {
        if self.change(focused, thread) {
            self.moved(core);
        }
    }

    /// The focus or the thread on screen changed: that thread reads as
    /// read, and a window's focus reaches every host this daemon dials.
    fn moved(&self, core: &Core) {
        river_pilot_core::badge::viewing(core);
        if self.window {
            peers::focus_changed(core);
        }
    }

    /// The client is gone: give up focus and refuse to take it again. It
    /// touches no store, so it runs the moment the client leaves; a badge
    /// update already waiting on the store then sees the window unfocused.
    /// `true` if this session held the focus.
    fn withdraw(&self) -> bool {
        self.revoked.store(true, Ordering::Relaxed);
        self.change(false, None)
    }

    /// Applies a focus change this session may make; `true` if it did.
    /// `thread` is the thread the window shows, `None` from a client that
    /// predates saying so. A window's change applies to this daemon's own
    /// focus too, which a linked host's session never holds, so a window
    /// loses focus here even while a host's relayed focus is the newer.
    fn change(&self, focused: bool, thread: Option<Option<String>>) -> bool {
        let _transition = self.platform.focus_transition.lock();
        let own = self.window && self.claims(&self.platform.own_owner, focused);
        if own {
            self.platform.set_own_focused(focused);
        }
        let shown = self.claims(&self.platform.focus_owner, focused);
        if shown {
            self.platform.set_shown(focused, thread);
        }
        own || shown
    }

    /// Whether this session may make a focus change under `owner`: gaining
    /// focus takes it unless the session is revoked; losing it needs the
    /// session to hold it.
    fn claims(&self, owner: &AtomicU64, focused: bool) -> bool {
        if focused {
            if self.revoked.load(Ordering::Relaxed) {
                return false;
            }
            owner.store(self.session, Ordering::Relaxed);
            true
        } else {
            owner.load(Ordering::Relaxed) == self.session
        }
    }
}

async fn write_json_error<W: AsyncWriteExt + Unpin>(writer: &mut W, error: impl std::fmt::Display) {
    let line = format!("{}\n", json!({ "error": error.to_string() }));
    let _ = writer.write_all(line.as_bytes()).await;
    let _ = writer.flush().await;
    let _ = writer.shutdown().await;
}

#[expect(clippy::too_many_arguments, reason = "one connection's whole context")]
async fn serve(
    stream: AsyncLocalStream,
    core: &Core,
    events: broadcast::Receiver<Arc<str>>,
    command: impl Fn(&str) -> Option<Result<Value>> + Send + 'static,
    focus: Focus,
    host: &str,
    version: &str,
    clients: Arc<Clients>,
) -> Result<()> {
    if !stream.peer_uid_matches_self().unwrap_or(false) {
        warn!("refused a control connection from another account");
        return Ok(());
    }
    let peer_pid = stream.peer_pid();
    let peer_check = tokio::task::spawn_blocking(move || {
        river_pilot_harness::external_isolation::check_control_peer(peer_pid)
    })
    .await
    .unwrap_or_else(|_| {
        Err("Control socket access is forbidden for external team processes".to_owned())
    });
    if let Err(reason) = peer_check {
        warn!(
            peer = %describe_peer(peer_pid),
            "refused a control connection from an external-team process"
        );
        let (reader, mut writer) = stream.into_split();
        // Drain at most one bounded initial line (without parsing or
        // dispatching it) with a short timeout so clients that write before
        // reading do not race into EPIPE before receiving the JSON refusal.
        let mut reader = BufReader::new(reader);
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            read_bounded_line(&mut reader, 4096),
        )
        .await;
        write_json_error(&mut writer, reason).await;
        return Ok(());
    }
    let (reader, mut writer) = stream.into_split();
    let heard_by = serve::HeardBy::default();
    let mut reader = BufReader::new(serve::Hearing::new(reader, heard_by.clone()));
    let max_first_line = river_pilot_net::endpoint::BEFORE_WELCOME_WINDOW as usize;
    let first = match read_bounded_line(&mut reader, max_first_line).await {
        Ok(Some(line)) => line,
        Ok(None) => return Ok(()),
        Err(error) => {
            warn!(
                peer = %describe_peer(peer_pid),
                error = %format!("{error:#}"),
                "refused oversized or invalid first line on control socket"
            );
            write_json_error(&mut writer, format!("{error:#}")).await;
            return Ok(());
        }
    };
    if let Some(parsed) = parse_iroh_proxy_request(&first) {
        return match parsed {
            Ok(request) => serve_iroh_proxy(core, request, reader, writer).await,
            Err(error) => {
                write_json_error(&mut writer, format!("{error:#}")).await;
                Ok(())
            }
        };
    }
    if first.starts_with(r#"{"hello":"#) {
        return serve_link(
            &first,
            reader.lines(),
            heard_by,
            writer,
            core,
            events,
            focus,
            host,
            version,
            &clients,
            peer_pid,
        )
        .await;
    }
    let (out, mut outgoing) = mpsc::channel::<Arc<str>>(SESSION_QUEUE);
    let writing = tokio::spawn(async move {
        while let Some(line) = outgoing.recv().await {
            writer.write_all(line.as_bytes()).await?;
            writer.write_all(b"\n").await?;
        }
        writer.shutdown().await?;
        Ok::<(), std::io::Error>(())
    });
    if first.trim() == ATTACH {
        warn!(peer = %describe_peer(peer_pid), "a single-stream attach from a River Pilot too old for hosts; refused");
        out.send(
            serde_json::to_string(&Frame::Event {
                event: session::REFUSED.to_owned(),
                payload: json!({"error": too_old(version, "this machine")}),
                from: None,
            })?
            .into(),
        )
        .await
        .context("the session writer is gone")?;
        drop(out);
        return writing.await?.map_err(Into::into);
    }
    if first.trim() == DRAIN {
        // The installer's heal holds this connection open from just before
        // it restarts this daemon until the restart, or until it finds a
        // turn to wait for; the drain ends the moment the connection closes,
        // also when heal dies.
        let _drain = river_pilot_core::agent::drain(core);
        info!(peer = %describe_peer(peer_pid), "draining for an upgrade");
        // Checkpoint the WAL before confirming the drain so an updater
        // restart starts with committed frames flushed to the main DB.
        let drain_core = core.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let store = drain_core.state.store.lock();
            if let Err(error) =
                store.checkpoint_wal_passive(river_pilot_core::store::SHUTDOWN_CHECKPOINT_TIMEOUT)
            {
                warn!(%error, "WAL checkpoint while draining for upgrade");
            }
        })
        .await;
        out.send(json!({ "draining": true }).to_string().into())
            .await
            .context("the drain's writer is gone")?;
        let mut discard = [0u8; 256];
        while matches!(reader.read(&mut discard).await, Ok(n) if n > 0) {}
        info!("the upgrade's drain ended");
        drop(out);
        return writing.await?.map_err(Into::into);
    }
    let answer = match first.trim() {
        "stop" => {
            warn!(peer = %describe_peer(peer_pid), "stop requested on the control socket; refused: only the service manager stops river-pilot-daemon");
            json!({"error": "river-pilot-daemon takes no stop on its control socket; stop its service (systemctl --user stop river-pilot-daemon, launchctl bootout) or send SIGTERM"})
        }
        line if line.starts_with('{') => {
            let (read_closed, write_closed) =
                serve_json_calls(core, line.to_owned(), &mut reader, &out).await?;
            drop(out);
            let write_result = writing.await?;
            return if read_closed || write_closed {
                Ok(())
            } else {
                write_result.map_err(Into::into)
            };
        }
        other => {
            let line = other.to_owned();
            // A command that fails answers `{"error": …}`, which is all a
            // top-level `error` ever means here (`control::call`), rather
            // than closing the connection unanswered as though no daemon
            // were there.
            match core
                .runtime()
                .spawn_blocking(move || command(&line))
                .await
                .context("the control command's task failed")?
            {
                Some(Ok(answer)) => answer,
                Some(Err(error)) => json!({"error": format!("{error:#}")}),
                None => {
                    json!({"error": format!("unknown control command {other:?}; use status, a call, or link")})
                }
            }
        }
    };
    out.send(answer.to_string().into()).await?;
    drop(out);
    writing.await?.map_err(Into::into)
}

/// Processes one newline-delimited JSON call session starting at `first` and
/// continuing through `lines`, forwarding replies onto `out` and returning
/// `(read_closed, write_closed)`.
///
/// One call per line is answered in order until the client closes:
/// `river-pilot` makes all of a command's calls on one connection.
/// Long-running or approval-gated calls (`host_run` and opted-in extension
/// workflows) end with the connection that asked for them: while one runs, the
/// connection is read on, its later calls held in `held`, so its closing is
/// seen; if the writer exits (`out.closed()`), the in-flight call is likewise
/// cancelled. Once either half closes, already-received ordinary calls still
/// run to completion (with replies discarded if the writer is gone), while held
/// cancel-on-disconnect calls are skipped: no one would read them.
pub(crate) async fn serve_json_calls<R: tokio::io::AsyncRead + Unpin>(
    core: &Core,
    first: String,
    reader: &mut BufReader<R>,
    out: &mpsc::Sender<Arc<str>>,
) -> Result<(bool, bool)> {
    let mut held = std::collections::VecDeque::<String>::new();
    // Keep consumed bytes across cancellation inside tokio::select!.
    let mut partial = Vec::new();
    let mut read_closed = false;
    let mut write_closed = false;
    let mut line = first;
    loop {
        if !write_closed && out.is_closed() {
            write_closed = true;
        }
        let cancel_on_eof = session::cancel_on_disconnect(&line);
        if !(cancel_on_eof && (read_closed || write_closed)) {
            let task_core = core.clone();
            let mut task = core.runtime().spawn(async move {
                session::eval_call(&task_core, &line, Actor::User, None).await
            });
            let mut completed = false;
            let mut protocol_error = false;
            while cancel_on_eof && !read_closed && !write_closed {
                tokio::select! {
                    done = &mut task => {
                        completed = true;
                        let reply = done.context("the call task failed")??;
                        if !write_closed && out.send(reply).await.is_err() {
                            write_closed = true;
                        }
                        break;
                    }
                    () = out.closed() => {
                        task.abort();
                        write_closed = true;
                    }
                    next = read_bounded_line_into(reader, &mut partial, MAX_CONTROL_LINE_BYTES) => match next {
                        Ok(Some(next)) if held.len() < MAX_HELD_CALLS => held.push_back(next),
                        Ok(Some(_)) => {
                            task.abort();
                            held.clear();
                            read_closed = true;
                            protocol_error = true;
                            if matches!(
                                out.try_send(
                                    json!({"error": format!("too many pipelined control calls (limit {MAX_HELD_CALLS})")})
                                        .to_string()
                                        .into(),
                                ),
                                Err(mpsc::error::TrySendError::Closed(_))
                            ) {
                                write_closed = true;
                            }
                        }
                        Ok(None) => {
                            task.abort();
                            read_closed = true;
                        }
                        Err(error) if error.downcast_ref::<std::io::Error>().is_some() => {
                            task.abort();
                            read_closed = true;
                        }
                        Err(error) => {
                            task.abort();
                            held.clear();
                            read_closed = true;
                            protocol_error = true;
                            if matches!(
                                out.try_send(json!({"error": format!("{error:#}")}).to_string().into()),
                                Err(mpsc::error::TrySendError::Closed(_))
                            ) {
                                write_closed = true;
                            }
                        }
                    },
                }
            }
            if !completed {
                match task.await {
                    Ok(answered) => {
                        let reply = answered?;
                        if !write_closed && !protocol_error && out.send(reply).await.is_err() {
                            write_closed = true;
                        }
                    }
                    Err(error) if error.is_cancelled() => {}
                    Err(error) => return Err(error).context("the call task failed"),
                }
            }
        }
        let next = match held.pop_front() {
            Some(next) => Some(next),
            None if read_closed => None,
            None => {
                match read_bounded_line_into(reader, &mut partial, MAX_CONTROL_LINE_BYTES).await {
                    Ok(Some(next)) => Some(next),
                    Ok(None) => {
                        read_closed = true;
                        None
                    }
                    Err(error) => {
                        if !write_closed
                            && matches!(
                                out.try_send(
                                    json!({"error": format!("{error:#}")}).to_string().into()
                                ),
                                Err(mpsc::error::TrySendError::Closed(_))
                            )
                        {
                            write_closed = true;
                        }
                        read_closed = true;
                        None
                    }
                }
            }
        };
        match next {
            Some(next) if next.starts_with('{') => line = next,
            _ => break,
        }
    }
    Ok((read_closed, write_closed))
}

/// Reads one newline-delimited line up to `max_bytes`, preserving any
/// subsequent bytes in `reader`. Rejects lines exceeding `max_bytes` before
/// allocating unbounded memory.
pub(crate) async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>> {
    let mut buf = Vec::new();
    read_bounded_line_into(reader, &mut buf, max_bytes).await
}

pub(crate) async fn read_bounded_line_into<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<Option<String>> {
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                buf.clear();
                bail!("control socket line exceeds {max_bytes} bytes");
            }
            buf.extend_from_slice(&chunk[..take]);
            reader.consume(take);
            break;
        }
        let avail = chunk.len();
        if buf.len() + avail > max_bytes {
            buf.clear();
            bail!("control socket line exceeds {max_bytes} bytes");
        }
        buf.extend_from_slice(chunk);
        reader.consume(avail);
    }
    let mut bytes = std::mem::take(buf);
    if bytes.ends_with(b"\n") {
        bytes.pop();
        if bytes.ends_with(b"\r") {
            bytes.pop();
        }
    }
    String::from_utf8(bytes)
        .context("control socket line is not valid UTF-8")
        .map(Some)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct IrohProxyRequest {
    iroh_proxy: String,
    #[serde(default)]
    host: Option<String>,
}

#[derive(serde::Deserialize)]
struct IrohProxyCheck {
    #[serde(rename = "irohProxy")]
    iroh_proxy: Option<Value>,
}

/// Checks whether `line` is a top-level `{"irohProxy": ...}` request.
/// Returns `None` for non-proxy lines (including normal session calls that may
/// mention `"irohProxy"` inside string values), `Some(Ok(req))` for a valid
/// request, or `Some(Err(...))` when a top-level `irohProxy` request contains
/// disallowed/unknown fields (such as caller-supplied relays or addrs).
fn parse_iroh_proxy_request(line: &str) -> Option<Result<IrohProxyRequest>> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') || !trimmed.contains("\"irohProxy\"") {
        return None;
    }
    let check = serde_json::from_str::<IrohProxyCheck>(trimmed).ok()?;
    check.iroh_proxy?;
    Some(
        serde_json::from_str::<IrohProxyRequest>(trimmed).context(
            "invalid irohProxy request (only `irohProxy` and optional `host` are permitted)",
        ),
    )
}

/// Bridges a local `control.sock` connection directly to a configured remote
/// host's `river-pilot/ssh/1` QUIC stream over this daemon's unified Iroh endpoint.
///
/// Refuses requests while the daemon is in shared mode or closed-start, and
/// strictly requires `request.iroh_proxy` (and optional `request.host`) to
/// match either an active in-flight `host_iroh_reach` verification for that
/// exact `(host, endpoint)` pair (served over an unpooled one-shot QUIC
/// connection so verification never pollutes `ActiveEndpoint::pool` or races
/// config-reload eviction) or a configured `[[dial]]` entry in `iroh-hosts.toml`,
/// taking relay and address hints solely from daemon-owned state.
async fn serve_iroh_proxy<R, W>(
    core: &Core,
    request: IrohProxyRequest,
    mut unix_read: R,
    mut unix_write: W,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let opened = async {
        if river_pilot_core::config::is_closed(core) {
            bail!("River Pilot is running closed; outbound Iroh proxy is disabled");
        }
        if core.state.config.lock().shared_daemon.enabled {
            bail!("This daemon is in shared mode; outbound Iroh proxy is disabled");
        }
        let endpoint = river_pilot_core::iroh_hosts::parse_endpoint_id(&request.iroh_proxy)?;
        if let Some(host) = request.host.as_deref() {
            river_pilot_core::iroh_hosts::validate_iroh_host_name(host)?;
            if let Some((relays, addrs)) =
                river_pilot_core::iroh_hosts::pending_reach_for(host, endpoint)
            {
                return river_pilot_core::phone_endpoint::open_ssh_stream_unpooled(
                    endpoint, &relays, &addrs,
                )
                .await;
            }
        }
        let loaded = tokio::task::spawn_blocking(river_pilot_core::iroh_hosts::IrohHosts::load)
            .await
            .context("reading iroh-hosts.toml for proxy")??;
        let matched = match request.host.as_deref() {
            Some(host) => {
                let matched = loaded.dial_for(host).with_context(|| {
                    format!("host {host:?} is not configured in iroh-hosts.toml [[dial]]")
                })?;
                let configured_ep =
                    river_pilot_core::iroh_hosts::parse_endpoint_id(&matched.endpoint)?;
                if configured_ep != endpoint {
                    bail!(
                        "endpoint {} does not match host {host:?} in iroh-hosts.toml",
                        endpoint.fmt_short()
                    );
                }
                matched
            }
            None => loaded.dial_for_endpoint(&endpoint).with_context(|| {
                format!(
                    "endpoint {} is not configured in iroh-hosts.toml [[dial]]",
                    endpoint.fmt_short()
                )
            })?,
        };
        let relays = river_pilot_core::iroh_hosts::parse_relay_hints(&matched.relays)?;
        let addrs = river_pilot_core::iroh_hosts::parse_addr_hints(&matched.addrs)?;
        river_pilot_core::phone_endpoint::open_ssh_stream(endpoint, &relays, &addrs).await
    }
    .await;

    let stream = match opened {
        Ok(stream) => stream,
        Err(error) => {
            write_json_error(&mut unix_write, format!("{error:#}")).await;
            return Ok(());
        }
    };

    // Scope `stream` (holding QUIC `send`/`recv` + `InFlightGuard`) inside this
    // block so ALL QUIC handles drop BEFORE `unix_write.shutdown().await`,
    // letting `endpoint.shut()` release its UDP sockets immediately.
    let write_failed = {
        let mut stream = stream;
        let mut shutdown = stream.shutdown.clone();
        let path = match &stream.path {
            Some(river_pilot_net::PathKind::Direct(_)) => "direct",
            Some(river_pilot_net::PathKind::Relay(_)) => "relayed",
            None => "unknown",
        };
        let ok_line = format!("{}\n", json!({ "ok": true, "path": path }));
        let write_ok = tokio::select! {
            biased;
            () = shutdown.wait() => Err(None),
            res = async {
                unix_write.write_all(ok_line.as_bytes()).await?;
                unix_write.flush().await
            } => res.map_err(Some),
        };
        match write_ok {
            Ok(()) => {
                let quic_send = &mut stream.send;
                let quic_recv = &mut stream.recv;
                let piping = async {
                    let unix_to_quic = async {
                        #[cfg(unix)]
                        let result = tokio::io::copy(&mut unix_read, quic_send).await;
                        #[cfg(windows)]
                        let result =
                            crate::ipc::read_framed_copy(&mut unix_read, &mut *quic_send).await;
                        match &result {
                            Ok(_) => {
                                let _ = quic_send.finish();
                            }
                            Err(_) => {
                                let _ = quic_send.reset(0u32.into());
                            }
                        }
                        result
                    };
                    let quic_to_unix = async {
                        #[cfg(unix)]
                        let result = {
                            let res = tokio::io::copy(quic_recv, &mut unix_write).await;
                            let _ = unix_write.shutdown().await;
                            res
                        };
                        #[cfg(windows)]
                        let result =
                            crate::ipc::write_framed_copy(&mut *quic_recv, &mut unix_write).await;
                        result
                    };
                    #[cfg(unix)]
                    let _ = tokio::join!(unix_to_quic, quic_to_unix);
                    #[cfg(windows)]
                    // `try_join!` preserves full-duplex half-close on clean `Ok`
                    // EOF while immediately canceling the other direction and
                    // dropping the pipe when either side errors (e.g., remote
                    // QUIC reset while local stdin sits idle).
                    let _ = tokio::try_join!(unix_to_quic, quic_to_unix);
                };
                tokio::select! {
                    biased;
                    () = shutdown.wait() => {}
                    () = piping => {}
                }
                None
            }
            Err(io_err) => io_err,
        }
    };

    let _ = unix_write.shutdown().await;
    if let Some(err) = write_failed {
        return Err(err.into());
    }
    Ok(())
}

async fn refuse(
    mut writer: tokio::io::WriteHalf<AsyncLocalStream>,
    peer_pid: Option<i32>,
    reason: String,
) -> Result<()> {
    warn!(peer = %describe_peer(peer_pid), %reason, "link connection refused");
    let refused = wire::encode(&Line::<ControlMsg>::Refused { reason });
    writer.write_all(format!("{refused}\n").as_bytes()).await?;
    Ok(())
}

/// Why a hello at `protocol` is refused: this daemon serves
/// `OLDEST_PROTOCOL` through `PROTOCOL`.
fn protocol_refusal(protocol: u32) -> Option<String> {
    (!(OLDEST_PROTOCOL..=PROTOCOL).contains(&protocol)).then(|| {
        format!(
            "this river-pilot-daemon speaks link protocols {OLDEST_PROTOCOL} to {PROTOCOL} and the client {protocol}; update the older one"
        )
    })
}

fn too_old(version: &str, which: &str) -> String {
    format!(
        "this river-pilot-daemon ({version}) serves threads from several hosts, which this River Pilot is too old to tell apart; update River Pilot on {which}"
    )
}

/// Whether `hello` comes from a window on this computer from before its
/// Simulator pane told its daemon what it shows (it names no
/// `simulator::lifecycle::LIFECYCLE_CAPABILITY`): while one is connected, no
/// simulator is shut down on its own, since it may show one. A linked daemon,
/// and a shared daemon's client on another computer, show none of this one's.
fn is_legacy_local_window(hello: &Hello, is_shared_client: bool) -> bool {
    hello.host.is_empty()
        && !is_shared_client
        && !hello
            .capabilities
            .iter()
            .any(|c| c == river_pilot_core::simulator::lifecycle::LIFECYCLE_CAPABILITY)
}

/// One connection of a split link: the first line was a `Hello` naming
/// its role, and a `host` in it means a peer daemon dialed, whose link
/// carries calls and frames both ways. Control and data each get their
/// own writer; neither waits on the other.
#[expect(clippy::too_many_arguments, reason = "one connection's whole context")]
async fn serve_link(
    first: &str,
    lines: tokio::io::Lines<BufReader<serve::Hearing<tokio::io::ReadHalf<AsyncLocalStream>>>>,
    heard_by: serve::HeardBy,
    writer: tokio::io::WriteHalf<AsyncLocalStream>,
    core: &Core,
    events: broadcast::Receiver<Arc<str>>,
    focus: Focus,
    host: &str,
    version: &str,
    clients: &Arc<Clients>,
    peer_pid: Option<i32>,
) -> Result<()> {
    let Ok(Line::Hello(hello)) = serde_json::from_str::<Line<serde::de::IgnoredAny>>(first) else {
        bail!("undecodable link hello: {first}");
    };
    let shared = core.state.config.lock().shared_daemon.enabled;
    // A daemon this one holds as a shared daemon is never linked two ways,
    // whatever its hello says.
    let pinned_shared = !hello.host.is_empty()
        && core
            .state
            .store
            .lock()
            .remembered_shared(&hello.host)
            .unwrap_or(false);
    let refusal = if let Some(refusal) = protocol_refusal(hello.protocol) {
        Some(refusal)
    } else if !hello
        .capabilities
        .iter()
        .any(|c| c == session::HOSTS_CAPABILITY)
    {
        Some(too_old(
            version,
            if hello.host.is_empty() {
                "this machine"
            } else {
                hello.name.as_str()
            },
        ))
    } else if !hello.host.is_empty() && (hello.shared || pinned_shared) {
        Some(river_pilot_core::link::wire::shared_peer_refusal(
            &hello.name,
        ))
    } else if !hello.host.is_empty()
        && shared
        && !hello
            .capabilities
            .iter()
            .any(|c| c == river_pilot_core::link::ONE_WAY_SHARED_HOST)
    {
        Some(river_pilot_core::link::wire::shared_daemon_update_refusal(
            &river_pilot_core::remote_control::computer_name(),
            &hello.name,
        ))
    } else if !hello.host.is_empty()
        && let Err(err) = river_pilot_core::link::serve::require_windows_host_peer_capability(
            cfg!(windows),
            true,
            hello
                .capabilities
                .iter()
                .any(|c| c == river_pilot_core::link::WINDOWS_PATHS),
            &hello.name,
        )
    {
        Some(format!("{err:#}"))
    } else {
        None
    };
    if let Some(reason) = refusal {
        return refuse(writer, peer_pid, reason).await;
    }
    let is_shared_client = hello.host.is_empty()
        && hello
            .capabilities
            .iter()
            .any(|c| c == river_pilot_core::link::SHARED_CLIENT);
    // A shared daemon takes a personal daemon that dials it as its client,
    // as it takes a window: one way, nothing of it taken as a peer's. Keep
    // its actor as `Actor::Peer` (never `Actor::User`) and mark both one-way
    // personal daemons and isolated `SHARED_CLIENT` windows as `shared_client`
    // so neither can invoke host-admin RPCs or escape workspace confinement.
    let one_way_peer = !hello.host.is_empty() && shared;
    let client_only = hello.host.is_empty() || shared;
    let mut inbound = if client_only {
        let mut inbound = Inbound::app();
        if one_way_peer {
            inbound.actor = Actor::Peer(hello.host.clone());
            inbound.peer_supports_windows_paths = hello
                .capabilities
                .iter()
                .any(|c| c == river_pilot_core::link::WINDOWS_PATHS);
        }
        inbound
    } else {
        let calls = clients.peer_calls(&hello.client, &hello.name);
        heard_by.set(calls.clone());
        calls.set_capabilities(&hello.capabilities);
        calls.set_instance(&hello.instance);
        calls.set_host_env(hello.os.as_deref(), hello.home.as_deref());
        let mut inbound = Inbound::peer(&hello.host, calls.clone());
        inbound.answers_on_data = hello
            .capabilities
            .iter()
            .any(|capability| capability == river_pilot_core::link::DATA_CALLS);
        let admitted = core
            .state
            .peers
            .admit(Arc::new(peers::Peer::new(
                hello.host.clone(),
                hello.name.clone(),
                calls,
            )))
            .await;
        if let Err(error) = admitted {
            return refuse(writer, peer_pid, format!("{error:#}")).await;
        }
        // Counted while it is away too: its windows may still show this
        // daemon's threads (`peers::older_hosts`).
        let remembered =
            core.state
                .store
                .lock()
                .remember_peer(&hello.host, &hello.name, &hello.capabilities);
        if let Err(error) = remembered {
            river_pilot_core::errors::internal(
                core,
                None,
                "Remembering a linked host's build failed",
                &error,
            );
        }
        inbound.on_event = Some(apply_peer_frames(core, &hello.host, focus.platform.clone()));
        inbound
    };
    // Told a call that failed inside this daemon may have run only if it
    // parks such a call (`serve::may_have_run`).
    inbound.parks = serve::parks(&hello.capabilities);
    inbound.require_simulator_probe =
        shared || serve::requires_simulator_probe(&hello.capabilities);
    inbound.peer_supports_thread_flags = hello
        .capabilities
        .iter()
        .any(|c| c == river_pilot_core::link::THREAD_FLAGS);
    inbound.peer_supported_flags = river_pilot_core::link::supported_flags(&hello.capabilities);
    inbound.shared_client = one_way_peer || is_shared_client;
    inbound.fallback_event_prefix = serve::fallback_event_prefix(&hello.capabilities);
    inbound.delta_rev = hello
        .capabilities
        .iter()
        .any(|c| c == river_pilot_core::link::DELTA_REV);
    inbound.delta_tool = hello
        .capabilities
        .iter()
        .any(|c| c == river_pilot_core::link::wire::DELTA_TOOL);
    inbound.stale_reset = hello
        .capabilities
        .iter()
        .any(|c| c == river_pilot_core::link::TRANSCRIPT_STALE_RESET);
    info!(role = ?hello.role, client = %hello.client.0, peer = %hello.host, "link connection opened");
    let reply_shared = if client_only {
        shared
    } else {
        core.state.config.lock().shared_daemon.enabled
    };
    let reply = Hello {
        role: hello.role,
        client: hello.client.clone(),
        protocol: hello.protocol,
        host: host.to_owned(),
        name: river_pilot_core::remote_control::computer_name(),
        version: version.to_owned(),
        instance: river_pilot_core::link::INSTANCE.clone(),
        // A shared daemon offers a daemon it takes as its client none of
        // what only a peer linked two ways may ask.
        capabilities: ["attachment_base64", tail::TAIL]
            .iter()
            .map(|capability| (*capability).to_owned())
            .chain(peers::dial_capabilities())
            .filter(|capability| {
                !(reply_shared
                    && !hello.host.is_empty()
                    && river_pilot_core::link::wire::PEER_ONLY_CAPABILITIES
                        .contains(&capability.as_str()))
            })
            .collect(),
        link_level: river_pilot_core::link::wire::LINK_LEVEL,
        shared: reply_shared,
        os: Some(std::env::consts::OS.to_owned()),
        home: river_pilot_core::machine::home_dir(),
    };
    let peer = (!client_only).then(|| hello.host.clone());
    let focus = Focus {
        window: hello.host.is_empty(),
        ..focus
    };
    let _legacy_stale_window =
        river_pilot_core::app::LegacyStaleWindowGuard::track_hello(core, &hello);
    let served = match reply.role {
        Role::Control => {
            let _app_conn = client_only.then(|| {
                focus
                    .platform
                    .track_app_control(hello.client.clone(), is_shared_client)
            });
            let _legacy_window = is_legacy_local_window(&hello, is_shared_client)
                .then(|| river_pilot_core::simulator::lifecycle::legacy_window(&core.state.root));
            let connection = CONNECTIONS.fetch_add(1, Ordering::Relaxed);
            let name = if hello.name.is_empty() {
                "an app"
            } else {
                &hello.name
            };
            CONNECTED
                .lock()
                .push((connection, name.to_owned(), hello.level()));
            let _connected = Connected(connection);
            let (focus_changes, mut focus_queue) =
                mpsc::unbounded_channel::<Option<(bool, Option<Option<String>>)>>();
            let leaving = focus.clone();
            let focusing = core.runtime().spawn({
                let core = core.clone();
                async move {
                    while let Some(change) = focus_queue.recv().await {
                        match change {
                            Some((focused, thread)) => focus.set(&core, focused, thread),
                            None => focus.moved(&core),
                        }
                    }
                }
            });
            if peer.is_some() {
                peers::emit_hosts(core);
            }
            let served = serve::control(
                lines,
                writer,
                reply,
                core,
                clients,
                &inbound,
                |focused, thread| {
                    let _ = focus_changes.send(Some((focused, Some(thread))));
                },
            )
            .await;
            if leaving.withdraw() {
                let _ = focus_changes.send(None);
            }
            drop(focus_changes);
            focusing.await.context("the focus task failed")?;
            served
        }
        Role::Data => {
            let _app_conn = if client_only {
                let (guard, direct) = focus
                    .platform
                    .track_app_data(hello.client.clone(), is_shared_client);
                *inbound.direct_frames.lock() = direct;
                Some(guard)
            } else {
                None
            };
            let view = core.clone();
            let selected =
                move |thread: &str| view.state.view.lock().selected.as_deref() == Some(thread);
            let feed = if peer.is_none()
                && !matches!(inbound.actor, Actor::Peer(_))
                && hello.capabilities.iter().any(|c| c == tail::TAIL)
            {
                serve::Feed::Tail {
                    turns: hello.capabilities.iter().any(|c| c == tail::TURNS),
                    skip_fork_items: hello
                        .capabilities
                        .iter()
                        .any(|c| c == river_pilot_core::link::FORK_COPY_FILTER),
                }
            } else {
                serve::Feed::Events { selected }
            };
            // Catch-up starts once this connection can carry its calls.
            let sync = || {
                if let Some(peer) = &peer {
                    peers::spawn_sync(core, peer);
                }
            };
            let served = serve::data(
                lines, writer, reply, core, clients, &inbound, events, feed, sync,
            )
            .await;
            if let Some(peer) = peer.as_ref().and_then(|peer| core.state.peers.get(peer))
                && inbound.calls.as_ref().is_some_and(|calls| {
                    let session: Arc<dyn Session> = calls.clone();
                    core.state.peers.listed(&peer.host, &session)
                })
                && !clients.data_open(&hello.client)
            {
                peer.synced.store(false, Ordering::Relaxed);
            }
            served
        }
    };
    if let Some(peer) = &peer
        && let Some(calls) = &inbound.calls
        && !calls.connected()
    {
        let session: Arc<dyn Session> = calls.clone();
        core.state.peers.unregister(peer, &session);
        peers::emit_hosts(core);
    }
    served
}

/// Lines of a peer's data connection waiting to be applied; past this the
/// replica is brought current from a fresh snapshot instead.
const PEER_FRAME_QUEUE: usize = 1024;

/// Applies the frames a peer sends up its data connection on the core
/// runtime, in order, so the session worker that reads them never waits
/// on the store. A frame that finds the queue full is dropped, and with
/// it everything still queued, which is older: the peer is resynced from
/// a fresh snapshot instead, as the broadcast does to a slow client.
fn apply_peer_frames(
    core: &Core,
    peer: &str,
    broadcast: Arc<Broadcast>,
) -> Arc<dyn Fn(DataMsg) + Send + Sync> {
    let (queue, mut frames) = mpsc::channel::<DataMsg>(PEER_FRAME_QUEUE);
    let overflowed = Arc::new(AtomicBool::new(false));
    let overflow_wake = Arc::new(tokio::sync::Notify::new());
    let (apply_core, apply_peer, dropped, wake_consumer) = (
        core.clone(),
        peer.to_owned(),
        overflowed.clone(),
        overflow_wake.clone(),
    );
    core.runtime().spawn(async move {
        const MAX_BATCH: usize = 256;
        let handle_overflow = |frames: &mut mpsc::Receiver<DataMsg>| {
            let core = apply_core.clone();
            let peer = apply_peer.clone();
            let dropped = dropped.clone();
            // Drain all queued older frames first, then clear `dropped` so an
            // overflow that raced while draining is not lost and no redundant
            // resync fires for the drained burst.
            loop {
                while frames.try_recv().is_ok() {}
                if !dropped.swap(false, Ordering::AcqRel) {
                    break;
                }
            }
            async move {
                warn!(%peer, "a peer's frames overran their queue; resyncing it");
                let _ = tokio::task::spawn_blocking(move || {
                    if let Err(error) =
                        peers::receive(&core, &peer, session::RESYNC, &Value::Null)
                    {
                        warn!(%peer, error = %format!("{error:#}"), "requesting peer resync");
                    }
                })
                .await;
            }
        };
        loop {
            if dropped.load(Ordering::Acquire) {
                handle_overflow(&mut frames).await;
                continue;
            }
            let first = tokio::select! {
                biased;
                () = wake_consumer.notified() => {
                    if dropped.load(Ordering::Acquire) {
                        handle_overflow(&mut frames).await;
                    }
                    continue;
                }
                msg = frames.recv() => match msg {
                    Some(msg) => msg,
                    None => {
                        if dropped.load(Ordering::Acquire) {
                            handle_overflow(&mut frames).await;
                        }
                        break;
                    }
                }
            };
            if dropped.load(Ordering::Acquire) {
                handle_overflow(&mut frames).await;
                continue;
            }
            let mut batch = Vec::with_capacity(16);
            batch.push(first);
            while batch.len() < MAX_BATCH {
                match frames.try_recv() {
                    Ok(msg) => batch.push(msg),
                    Err(_) => break,
                }
            }
            if dropped.load(Ordering::Acquire) {
                handle_overflow(&mut frames).await;
                continue;
            }
            let mut events: Vec<(String, Value)> = Vec::new();
            let flush_events = |events: &mut Vec<(String, Value)>| {
                let run = std::mem::take(events);
                let core = apply_core.clone();
                let peer = apply_peer.clone();
                async move {
                    if run.is_empty() {
                        return;
                    }
                    let _ = tokio::task::spawn_blocking(move || {
                        for result in peers::receive_all(&core, &peer, run) {
                            if let Err(error) = result {
                                warn!(%peer, error = %format!("{error:#}"), "applying a peer's frame");
                            }
                        }
                    })
                    .await;
                }
            };
            for msg in batch {
                match msg {
                    DataMsg::Event { name, payload } => {
                        match serde_json::from_str::<Value>(payload.get()) {
                            Ok(payload) => events.push((name, payload)),
                            Err(error) => {
                                warn!(peer = %apply_peer, %name, %error, "decoding a peer's frame");
                            }
                        }
                    }
                    DataMsg::Resync => {
                        events.push((session::RESYNC.to_owned(), Value::Null));
                    }
                    DataMsg::Platform(frame) => {
                        flush_events(&mut events).await;
                        if let Some(name) = apply_core
                            .state
                            .peers
                            .get(&apply_peer)
                            .map(|peer| peer.name.clone())
                        {
                            peers::relay_platform(&broadcast, &name, frame);
                        }
                    }
                    other => {
                        debug!(?other, "ignoring a peer's frame");
                    }
                }
            }
            flush_events(&mut events).await;
        }
    });
    Arc::new(move |msg: DataMsg| match queue.try_send(msg) {
        Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => {}
        Err(mpsc::error::TrySendError::Full(_)) => {
            overflowed.store(true, Ordering::Release);
            overflow_wake.notify_one();
        }
    })
}

/// This daemon's key in its tool commands' slices
/// (`river_pilot_harness::isolation::init`): from its data directory as resolved,
/// so the same for every run on the same data however its path is spelled,
/// and another for another daemon's.
pub(crate) fn tool_slice_key(root: &Path) -> String {
    use sha2::Digest;
    let resolved = fs_err::canonicalize(root)
        .or_else(|_| std::path::absolute(root))
        .unwrap_or_else(|_| root.to_owned());
    let digest = sha2::Sha256::digest(resolved.as_os_str().as_encoded_bytes());
    digest[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod focus_tests {
    use river_pilot_core::app::Platform as _;

    use super::*;

    fn session(platform: &Arc<Broadcast>, session: u64) -> Focus {
        Focus {
            platform: platform.clone(),
            session,
            revoked: Arc::default(),
            window: true,
        }
    }

    fn host(platform: &Arc<Broadcast>, id: u64) -> Focus {
        Focus {
            window: false,
            ..session(platform, id)
        }
    }

    /// A linked host's relayed focus counts here, for this daemon's own
    /// alerts, but never stands in for the window's own focus, which is
    /// what goes on to the hosts this daemon dials. Whichever order a
    /// window's blur and a host's focus land in, the window's own focus
    /// ends lost, and the blur is a change to relay.
    #[test]
    fn a_hosts_focus_never_stands_in_for_the_windows_own() {
        let platform = Arc::new(Broadcast::default());
        let (window, ring) = (session(&platform, 1), host(&platform, 2));
        assert!(window.change(true, None));
        assert!(platform.own_focused());

        // The window blurs, then a host's focus lands before the blur is
        // relayed.
        assert!(window.change(false, None));
        assert!(ring.change(true, None));
        assert!(platform.is_focused(), "the host's focus counts here");
        assert!(!platform.own_focused(), "the blur is what is relayed");

        // The host's focus lands first, and then the window blurs.
        assert!(window.change(true, None));
        assert!(ring.change(true, None));
        assert!(window.change(false, None), "the blur is a change to relay");
        assert!(!platform.own_focused());
        assert!(platform.is_focused(), "the host still holds the focus here");
        assert!(ring.change(false, None));
        assert!(!platform.is_focused());
        assert!(ring.change(true, None));
        assert!(
            !platform.own_focused(),
            "a host's focus never focuses the window"
        );
    }

    #[test]
    fn a_disconnected_session_cannot_take_focus_back_from_its_replacement() {
        let platform = Arc::new(Broadcast::default());
        let (old, new) = (session(&platform, 1), session(&platform, 2));
        // The old client held focus and sent another that is still queued
        // when it goes away; withdrawing clears it at once.
        assert!(old.change(true, None));
        assert!(old.withdraw());
        assert!(!platform.is_focused());
        assert!(new.change(true, None));
        // The old session's queue then drains: its focus and its final
        // release both leave the replacement alone.
        assert!(!old.change(true, None));
        assert!(!old.change(false, None));
        assert_eq!(platform.focus_owner.load(Ordering::Relaxed), 2);
        assert!(platform.is_focused());
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;

    #[test]
    fn a_daemon_serves_its_own_wire_version_and_the_one_before_it() {
        assert_eq!(protocol_refusal(PROTOCOL), None);
        if PROTOCOL > 1 {
            assert_eq!(
                protocol_refusal(PROTOCOL - 1),
                None,
                "the previous protocol"
            );
        }
        let newer = protocol_refusal(PROTOCOL + 1).unwrap();
        assert!(newer.contains("update the older one"), "{newer}");
        assert!(protocol_refusal(0).is_some());
    }

    /// A window on this computer from before the Simulator pane's lifecycle
    /// holds off automatic shutdowns while it is connected; a current window,
    /// a shared daemon's client and a linked daemon do not.
    #[test]
    fn a_window_from_before_the_simulator_lifecycle_holds_off_its_shutdowns() {
        let hello = |host: &str, capabilities: &[&str]| Hello {
            role: Role::Control,
            client: river_pilot_core::link::wire::ClientId("c1".into()),
            protocol: PROTOCOL,
            host: host.into(),
            name: String::new(),
            version: "0.0.0".into(),
            instance: String::new(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            link_level: 0,
            shared: false,
            os: None,
            home: None,
        };
        let lifecycle = river_pilot_core::simulator::lifecycle::LIFECYCLE_CAPABILITY;
        assert!(is_legacy_local_window(
            &hello("", &[session::HOSTS_CAPABILITY]),
            false
        ));
        assert!(!is_legacy_local_window(
            &hello("", &[session::HOSTS_CAPABILITY, lifecycle]),
            false
        ));
        assert!(!is_legacy_local_window(
            &hello(
                "",
                &[
                    session::HOSTS_CAPABILITY,
                    river_pilot_core::link::SHARED_CLIENT
                ]
            ),
            true
        ));
        assert!(!is_legacy_local_window(
            &hello("peer-host", &[session::HOSTS_CAPABILITY]),
            false
        ));
        // A daemon names it too, as one that answers the pane's lifecycle calls.
        assert!(river_pilot_core::peers::DIAL_CAPABILITIES.contains(&lifecycle));
    }

    /// The Hosts page tells a shared daemon's refusal from a version one by
    /// the words "shared daemon" in it (`HostsSettings.tsx`, whose test
    /// `tells a shared daemon's refusal from a version one` holds the same
    /// texts): a change of these words changes that test, not the page.
    #[test]
    fn the_shared_refusals_name_a_shared_daemon() {
        use river_pilot_core::link::wire::{
            LEGACY_SHARED_DAEMON_REFUSAL, shared_daemon_refusal, shared_daemon_update_refusal,
            shared_peer_refusal,
        };
        assert_eq!(
            shared_daemon_refusal("team-box"),
            "team-box is a shared daemon and does not accept trusted host links"
        );
        assert_eq!(
            shared_peer_refusal("team-box"),
            "team-box is a shared daemon and cannot be linked as a trusted host"
        );
        assert_eq!(
            shared_daemon_update_refusal("team-box", "my-mac"),
            "team-box is a shared daemon; update River Pilot on my-mac to connect as a one-way shared host"
        );
        // What a shared daemon from before one-way links says, which a
        // dialing daemon takes as its cue to link as a client.
        assert_eq!(
            format!("team-box{LEGACY_SHARED_DAEMON_REFUSAL}"),
            "team-box is a shared daemon; open it from Settings → Hosts → Shared daemon instead of adding a trusted host link"
        );
        for version in [
            protocol_refusal(PROTOCOL + 1).unwrap(),
            protocol_refusal(0).unwrap(),
            too_old("daemon 0123456789abcdef", "team-box"),
        ] {
            assert!(!version.contains("shared daemon"), "{version}");
        }
    }

    /// Production `apply_peer_frames` batches inbound peer frames and triggers
    /// a `RESYNC` (raising `peer.generation`) when a burst overruns
    /// `PEER_FRAME_QUEUE`, without losing the overflow signal.
    #[tokio::test(flavor = "multi_thread")]
    async fn apply_peer_frames_batches_and_recovers_from_overflow_wake() -> Result<()> {
        struct DummySession;
        impl peers::Session for DummySession {
            fn request(
                &self,
                _request: river_pilot_core::session::Request,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
            {
                Box::pin(async { anyhow::bail!("offline") })
            }
            fn connected(&self) -> bool {
                false
            }
            fn state(&self) -> Value {
                serde_json::json!({"connected": false})
            }
        }

        let root = tempfile::tempdir()?;
        let store = Store::open(&root.path().join("store.sqlite"))?;
        let install = Install {
            root: root.path().to_path_buf(),
            resource_dir: root.path().to_path_buf(),
            system_config_dir: root.path().to_path_buf(),
            version: "0.0.0".into(),
        };
        let state = Arc::new(State::new(
            install,
            store,
            river_pilot_core::config::Config::default(),
            None,
        )?);
        let broadcast = Arc::new(Broadcast::for_daemon(tokio::runtime::Handle::current()));
        let core = Core::new(state, broadcast.clone(), broadcast.clone());
        let peer_host = "peer-overflow-host".to_owned();
        let peer = Arc::new(peers::Peer::new(
            peer_host.clone(),
            "peer-vm".into(),
            Arc::new(DummySession),
        ));
        peer.synced.store(true, Ordering::Relaxed);
        core.state.peers.register(peer.clone())?;

        let on_event = apply_peer_frames(&core, &peer_host, broadcast);
        let gen_before = peer.generation.load(Ordering::Relaxed);

        // Hold `core.state.store` while flooding strictly more than
        // `PEER_FRAME_QUEUE + MAX_BATCH` frames so the channel is guaranteed to
        // fill and trip `overflowed` + `overflow_wake` under any interleaving.
        {
            let _hold = core.state.store.lock();
            for seq in 0..(PEER_FRAME_QUEUE * 2) {
                on_event(DataMsg::Event {
                    name: "river-pilot-event".into(),
                    payload: serde_json::value::to_raw_value(&serde_json::json!({
                        "kind": "status",
                        "threadId": format!("t-{seq}"),
                        "status": "idle",
                        "emitSeq": (seq + 1) as u64,
                    }))?,
                });
            }
        }

        // Wait for `apply_peer_frames` to detect overflow and issue `RESYNC`,
        // which increments `peer.generation`.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while peer.generation.load(Ordering::Relaxed) == gen_before
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            peer.generation.load(Ordering::Relaxed) > gen_before,
            "overflowing PEER_FRAME_QUEUE must wake consumer and trigger peer RESYNC"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn legacy_control_disconnect_with_open_data_link_suppresses_proactive_reconcile()
    -> Result<()> {
        struct OwnerSession {
            owner: Core,
            hub_host: String,
            items_calls: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl peers::Session for OwnerSession {
            fn request(
                &self,
                request: river_pilot_core::session::Request,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
            {
                let is_items = matches!(
                    &request,
                    river_pilot_core::session::Request::ItemsSince { .. }
                );
                let items_calls = self.items_calls.clone();
                let owner = self.owner.clone();
                let hub_host = self.hub_host.clone();
                Box::pin(async move {
                    if is_items {
                        items_calls.fetch_add(1, Ordering::SeqCst);
                    }
                    river_pilot_core::session::handle(&owner, Actor::Peer(hub_host), request).await
                })
            }
            fn connected(&self) -> bool {
                true
            }
            fn state(&self) -> Value {
                json!({
                    "state": "connected",
                    "daemon": {
                        "capabilities": [
                            river_pilot_core::link::SNAPSHOT_SINCE,
                            wire::PEER_TAIL,
                        ]
                    }
                })
            }
        }

        let hub_root = tempfile::tempdir()?;
        let owner_root = tempfile::tempdir()?;
        let make_core = |dir: &Path| -> Result<(Core, Arc<Broadcast>)> {
            let store = Store::open(&dir.join("store.sqlite"))?;
            let install = Install {
                root: dir.to_path_buf(),
                resource_dir: dir.to_path_buf(),
                system_config_dir: dir.to_path_buf(),
                version: "0.0.0".into(),
            };
            let state = Arc::new(State::new(
                install,
                store,
                river_pilot_core::config::Config::default(),
                None,
            )?);
            let broadcast = Arc::new(Broadcast::for_daemon(tokio::runtime::Handle::current()));
            Ok((
                Core::new(state, broadcast.clone(), broadcast.clone()),
                broadcast,
            ))
        };
        let (hub, broadcast) = make_core(hub_root.path())?;
        let (owner, _) = make_core(owner_root.path())?;
        let tid = "00000000-0000-4000-8000-000000000042".to_owned();
        owner.state.store.lock().create(
            &tid,
            "Legacy Data Open",
            river_pilot_core::model::Workspace {
                cwd: "/work".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        owner.state.store.lock().event(&json!({
            "threadId": tid,
            "kind": "item",
            "item": {
                "id": "seed-1",
                "threadId": tid,
                "kind": "assistant",
                "state": "complete",
                "text": "Seed"
            }
        }))?;
        let items_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peer_host = owner.state.host.clone();
        let peer = Arc::new(peers::Peer::new(
            peer_host.clone(),
            "devbox".into(),
            Arc::new(OwnerSession {
                owner: owner.clone(),
                hub_host: hub.state.host.clone(),
                items_calls: items_calls.clone(),
            }),
        ));
        hub.state.peers.admit(peer.clone()).await?;
        peers::spawn_sync(&hub, &peer_host);
        let sync_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !peer.synced() {
            assert!(
                tokio::time::Instant::now() < sync_deadline,
                "initial peer sync must finish"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let sock_path = hub_root.path().join("control.sock");
        let mut listener = AsyncLocalListener::bind(&sock_path)?;
        let clients = Arc::new(Clients::default());
        let accept_hub = hub.clone();
        let accept_broadcast = broadcast.clone();
        let accept_clients = clients.clone();
        let server = tokio::spawn(async move {
            let mut next_session = 1_u64;
            while let Ok(stream) = listener.accept().await {
                let core = accept_hub.clone();
                let events = accept_broadcast.subscribe();
                let focus = Focus {
                    platform: accept_broadcast.clone(),
                    session: next_session,
                    revoked: Arc::new(AtomicBool::new(false)),
                    window: false,
                };
                next_session += 1;
                let host = core.state.host.clone();
                let clients = accept_clients.clone();
                tokio::spawn(async move {
                    let _ = serve(
                        stream,
                        &core,
                        events,
                        |_| None,
                        focus,
                        &host,
                        "0.0.0",
                        clients,
                    )
                    .await;
                });
            }
        });

        let legacy_client = wire::ClientId::fresh();
        let connect_legacy = |role: Role| {
            let sock_path = sock_path.clone();
            let client = legacy_client.clone();
            async move {
                let mut stream = crate::ipc::AsyncLocalStream::connect(&sock_path).await?;
                let hello = Hello {
                    role,
                    client,
                    protocol: PROTOCOL,
                    host: String::new(),
                    name: "legacy-desktop".into(),
                    version: "0.0.0".into(),
                    instance: String::new(),
                    capabilities: vec![
                        session::HOSTS_CAPABILITY.into(),
                        tail::TAIL.into(),
                        river_pilot_core::link::RIVER_PILOT_EVENTS.into(),
                    ],
                    link_level: wire::LINK_LEVEL,
                    shared: false,
                    os: None,
                    home: None,
                };
                let line = match role {
                    Role::Control => serde_json::to_string(&Line::<ControlMsg>::Hello(hello))?,
                    Role::Data => serde_json::to_string(&Line::<DataMsg>::Hello(hello))?,
                };
                stream.write_all(line.as_bytes()).await?;
                stream.write_all(b"\n").await?;
                stream.flush().await?;
                let (reader, writer) = stream.into_split();
                let mut reader = BufReader::new(reader);
                let mut welcome = String::new();
                reader.read_line(&mut welcome).await?;
                assert!(
                    welcome.contains("\"hello\""),
                    "unexpected welcome: {welcome}"
                );
                Ok::<_, anyhow::Error>((reader, writer))
            }
        };

        let legacy_control = connect_legacy(Role::Control).await?;
        let legacy_data = connect_legacy(Role::Data).await?;
        let mut rx = broadcast.subscribe();
        assert_eq!(hub.state.legacy_stale_windows.load(Ordering::Acquire), 2);

        hub.state.view.lock().selected = Some(tid.clone());
        peers::selection_changed(&hub, Some(&tid));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = session::transcript_page(&hub, tid.clone(), None).await?;

        drop(legacy_control);
        let drop_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while hub.state.legacy_stale_windows.load(Ordering::Acquire) != 1 {
            assert!(
                tokio::time::Instant::now() < drop_deadline,
                "control disconnect must leave data connection's legacy guard active"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        owner.state.store.lock().event(&json!({
            "threadId": tid,
            "kind": "status",
            "status": "running",
            "turn": true
        }))?;
        owner.state.store.lock().event(&json!({
            "threadId": tid,
            "kind": "item",
            "item": {
                "id": "missed-while-data-open",
                "threadId": tid,
                "kind": "assistant",
                "state": "complete",
                "text": "Should stay deferred while legacy data link is open"
            }
        }))?;
        items_calls.store(0, Ordering::SeqCst);
        while rx.try_recv().is_ok() {}
        peers::notice(&hub, &peer_host);
        tokio::time::sleep(std::time::Duration::from_millis(1900)).await;
        assert_eq!(
            items_calls.load(Ordering::SeqCst),
            0,
            "proactive reconcile must remain suppressed while legacy data connection stays open"
        );
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !frame.contains(peers::TRANSCRIPT_STALE),
                "unexpected transcript-stale while legacy data connection is open: {frame}"
            );
        }

        drop(legacy_data);
        let data_drop_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while hub.state.legacy_stale_windows.load(Ordering::Acquire) != 0 {
            assert!(
                tokio::time::Instant::now() < data_drop_deadline,
                "closing legacy data connection must release remaining guard"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        owner.state.store.lock().event(&json!({
            "threadId": tid,
            "kind": "item",
            "item": {
                "id": "missed-after-legacy-gone",
                "threadId": tid,
                "kind": "assistant",
                "state": "complete",
                "text": "Reconciles once legacy data link closes"
            }
        }))?;
        peers::notice(&hub, &peer_host);
        let stale_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut saw_stale = false;
        while tokio::time::Instant::now() < stale_deadline {
            match tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await {
                Ok(Ok(frame)) if frame.contains(peers::TRANSCRIPT_STALE) => {
                    saw_stale = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(
            saw_stale,
            "proactive reconcile must resume once both legacy control and data links close"
        );
        server.abort();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn socket_guard_never_unlinks_replacement_daemons_newer_socket_inode() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let sock = dir.path().join("control.sock");

        let old_listener = std::os::unix::net::UnixListener::bind(&sock)?;
        let mut old_guard = SocketGuard::capture(sock.clone());
        drop(old_listener);

        fs_err::remove_file(&sock)?;
        let new_listener = std::os::unix::net::UnixListener::bind(&sock)?;
        let mut new_guard = SocketGuard::capture(sock.clone());

        old_guard.unlink();
        drop(old_guard);
        assert!(
            sock.exists(),
            "old daemon must never unlink replacement daemon's live socket"
        );
        assert!(
            std::os::unix::net::UnixStream::connect(&sock).is_ok(),
            "replacement daemon's socket must remain connectable"
        );

        new_guard.unlink();
        drop(new_listener);
        assert!(!sock.exists(), "owner guard must unlink its own socket");
        Ok(())
    }

    #[tokio::test]
    async fn read_bounded_line_enforces_limit_utf8_and_random_chunk_splits() -> Result<()> {
        let exact = b"12345\n";
        let mut reader = BufReader::new(&exact[..]);
        assert_eq!(
            read_bounded_line(&mut reader, 6).await?,
            Some("12345".to_owned())
        );
        assert_eq!(read_bounded_line(&mut reader, 6).await?, None);

        let too_big = b"123456\n";
        let mut reader = BufReader::new(&too_big[..]);
        assert!(read_bounded_line(&mut reader, 6).await.is_err());

        let bad_utf8 = [0xffu8, 0xfe, b'\n'];
        let mut reader = BufReader::new(&bad_utf8[..]);
        assert!(read_bounded_line(&mut reader, 32).await.is_err());

        struct SplitReader<'a> {
            bytes: &'a [u8],
            pos: usize,
            seed: u64,
        }
        impl tokio::io::AsyncRead for SplitReader<'_> {
            fn poll_read(
                mut self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                if self.pos >= self.bytes.len() {
                    return std::task::Poll::Ready(Ok(()));
                }
                let mut x = self.seed;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.seed = x;
                let n = (((x as usize) % 7) + 1)
                    .min(self.bytes.len() - self.pos)
                    .min(buf.remaining());
                buf.put_slice(&self.bytes[self.pos..self.pos + n]);
                self.pos += n;
                std::task::Poll::Ready(Ok(()))
            }
        }
        let wire = b"first\r\nsecond\n\xE2\x9C\x93 third";
        for s in 1u64..=16 {
            let mut reader = BufReader::new(SplitReader {
                bytes: wire,
                pos: 0,
                seed: s.wrapping_mul(0x9e37_79b9_7f4a_7c15),
            });
            assert_eq!(
                read_bounded_line(&mut reader, 64).await?,
                Some("first".to_owned())
            );
            assert_eq!(
                read_bounded_line(&mut reader, 64).await?,
                Some("second".to_owned())
            );
            assert_eq!(
                read_bounded_line(&mut reader, 64).await?,
                Some("✓ third".to_owned())
            );
            assert_eq!(read_bounded_line(&mut reader, 64).await?, None);
        }

        use std::future::Future as _;
        let (mut tx, rx) = tokio::io::duplex(64);
        let mut reader = BufReader::new(rx);
        let mut partial = Vec::new();
        tx.write_all(b"{\"id\":1,\"part\":\"he").await?;
        tx.flush().await?;
        {
            let mut fut = std::pin::pin!(read_bounded_line_into(&mut reader, &mut partial, 128));
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
        assert!(!partial.is_empty(), "prefix must be buffered across cancel");
        tx.write_all(b"llo\"}\n").await?;
        tx.flush().await?;
        drop(tx);
        assert_eq!(
            read_bounded_line_into(&mut reader, &mut partial, 128).await?,
            Some(r#"{"id":1,"part":"hello"}"#.to_owned())
        );
        assert_eq!(
            read_bounded_line_into(&mut reader, &mut partial, 128).await?,
            None
        );
        Ok(())
    }

    #[test]
    fn parse_iroh_proxy_request_handles_edge_cases() {
        assert!(parse_iroh_proxy_request(r#"{"request":"act","text":"\"irohProxy\""}"#).is_none());
        let ok = parse_iroh_proxy_request(r#"{"irohProxy":"abc123","host":"box"}"#)
            .unwrap()
            .unwrap();
        assert_eq!(ok.iroh_proxy, "abc123");
        assert_eq!(ok.host.as_deref(), Some("box"));
        assert!(
            parse_iroh_proxy_request(r#"{"irohProxy":"abc123","relays":["https://evil"]}"#)
                .unwrap()
                .is_err()
        );
        assert!(
            parse_iroh_proxy_request(r#"{"irohProxy":123}"#)
                .unwrap()
                .is_err()
        );
    }
}
