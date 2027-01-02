use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tracing::{debug, error, info};

use crate::{
    action::View,
    agent::Agent,
    config::{Config, WorktreeTimeout},
    project::Project,
    providers::ListMode,
    store::Store,
};

/// Size of `State::reader`, the shared read-only SQLite connection pool.
/// Leaves 4 headroom connections above `warps::READER_PERMITS` (4) so
/// interactive UI `tail` / `transcript_page` reads never stall behind
/// concurrent `warp wait` or agent reads.
pub(crate) const READER_POOL_SIZE: usize = 8;

pub struct State {
    /// This daemon's host id (`Store::host`), fixed when the store opens:
    /// read here, not through `store`, so a lookup never queues behind a
    /// long write.
    pub host: String,
    pub store: crate::store_lock::StoreLock,
    /// Read-only connections for large reads, so they never hold `store`.
    pub reader: crate::store_lock::Readers,
    /// Bounds concurrent `spawn_blocking` tasks in `warp wait` to the reader
    /// pool size, scoped per store so separate stores never serialize each other.
    pub wait_reader: Arc<tokio::sync::Semaphore>,
    /// Whether Needs you changed since `needs_human::emit` last listed it.
    pub needs_stale: std::sync::atomic::AtomicBool,
    pub needs_publisher: Mutex<()>,
    /// A hash of the last `river-pilot-needs-human` list sent; an identical list
    /// is not resent.
    pub needs_published: Mutex<Option<u64>>,
    /// The repository URLs `river-pilot-repo-urls` last sent; the same map is not
    /// resent.
    pub repo_urls_published: Mutex<Option<std::collections::HashMap<String, String>>>,
    /// The connection search, pruning, edit totals, backfills and replica
    /// catch-up read on. A read on it ends once the process starts shutting
    /// down (`end_reads_at_shutdown`).
    pub archive: crate::store_lock::TimedMutex<Store>,
    /// The connection every archive is written on: the archive sweep
    /// (`records::archive_changed_shared`) and an export. Rewriting one large
    /// thread's archive holds it for tens of seconds, which on `archive`
    /// stalled every read queued behind it, such as a peer's transcript
    /// read. Writers of a thread's archive, and its removal, take it in
    /// turn, so no archive is written while it is removed and none is
    /// published out of order. A read on it ends once the process starts
    /// shutting down.
    pub archiver: crate::store_lock::TimedMutex<Store>,
    pub agent: Arc<Agent>,
    pub view: Mutex<View>,
    pub allow_stale_threads: Mutex<HashSet<String>>,
    /// Process-wide fail-closed set of thread IDs locked to `no-store` in this
    /// daemon run so even a transient SQLite write error never fails open to
    /// `"allow"` on a later turn or client.
    pub(crate) no_trace_threads: Mutex<HashSet<String>>,
    /// Subset of `no_trace_threads` whose durable `lock_no_trace` write failed
    /// transiently and still needs opportunistic persistence retry. Steady-state
    /// locked threads are absent from this set so turns never take a write lock.
    pub(crate) pending_no_trace_persist: Mutex<HashSet<String>>,
    pub legacy_stale_windows: Arc<std::sync::atomic::AtomicUsize>,
    pub config: crate::store_lock::TimedMutex<Config>,
    /// Captured at startup, independent of hot-reloaded UI settings, so all
    /// commands and waiters in this process retain the same budget.
    pub worktree_timeout: WorktreeTimeout,
    #[cfg(river_pilot_chatgpt_sign_in)]
    pub chatgpt: Arc<crate::chatgpt::Session>,
    /// The configured OAuth sign-ins (`crate::oauth`).
    pub sign_ins: crate::oauth::SignIns,
    /// Signing the linked hosts in to this daemon's sign-ins, and what came
    /// of it both ways (`linked_sign_in.rs`).
    pub linked_sign_ins: Arc<crate::linked_sign_in::LinkedSignIns>,
    /// The `web_search` tool's key, client, and daily counts.
    pub web_search: crate::web_search::WebSearch,
    /// Opt-in agent memory (`crate::memory`); open whether or not it is on,
    /// since turning it off keeps the store.
    pub memory: Arc<crate::memory::Memory>,
    pub catalog: crate::providers::Catalog,
    pub api_keys: Arc<crate::api_keys::ApiKeys>,
    pub(crate) github_cli: crate::github_cli::Checks,
    /// Tab suggestions in flight and recent ones, in memory only
    /// (`crate::next_message`).
    pub(crate) previews: crate::next_message::Previews,
    pub watcher: Mutex<Option<crate::config::ConfigWatcher>>,
    pub files: crate::files::Files,
    pub shares: crate::artifact_shares::Shares,
    /// Per-`cwd` cache of workspace skill/doc discovery for `thread_context`.
    pub(crate) discovery_cache: crate::session::DiscoveryCache,
    /// Per-`cwd` cache of `workflow("workspace")` git status probes.
    pub(crate) workspace_cache: crate::workflow::WorkspaceCache,
    pub root: PathBuf,
    /// The app bundle's resources; `daemon/` holds the `river-pilot-daemon` binaries.
    pub resource_dir: PathBuf,
    /// The per-user configuration directory other apps keep their state in.
    pub system_config_dir: PathBuf,
    pub version: String,
    /// Whether every directory row was compared with its thread since
    /// this start (`projector::backfill`).
    pub directory_compared: tokio::sync::watch::Sender<bool>,
    pub refreshing_prs: Mutex<HashSet<String>>,
    /// Model endpoint base URLs a gateway probe is watching (`gateway.rs`).
    pub gateway_probes: Mutex<HashSet<String>>,
    /// Sent to make every gateway probe ask its server now (`gateway::ask_now`).
    pub gateway_ask: tokio::sync::watch::Sender<()>,
    pub launch_project: Mutex<Option<Project>>,
    pub launch_threads: Mutex<Option<Vec<String>>>,
    pub startup_error: Mutex<Option<String>>,
    /// Needs-you cards for things only the user can do (`errors::needs_you`).
    pub notices: Mutex<Vec<crate::errors::Notice>>,
    /// Serializes `river-pilot-notices` snapshot reads and emissions so a
    /// delayed withdrawal snapshot can never overwrite a newer refusal card.
    pub(crate) notices_publisher: Mutex<()>,
    /// Count of locally configured warp token budgets (`warp_budgets` rows);
    /// enables an O(1) lock-free fast path on unbudgeted hosts.
    pub(crate) active_warp_budgets: std::sync::atomic::AtomicUsize,
    /// Serializes `river-pilot-warp-budgets` snapshot emissions.
    pub(crate) warp_budgets_publisher: Mutex<()>,
    /// Per-warp wake gates releasing threads parked at the pre-call budget gate.
    pub(crate) warp_budget_waits: crate::warp_budgets::WaitGates,
    /// The files and folders River Pilot could not use, and why (`errors::startup_problem`).
    pub startup_problems: Mutex<Vec<(std::path::PathBuf, &'static str)>>,
    /// Its settings did not load, so River Pilot runs closed (`config::degrade`).
    pub settings_closed: std::sync::atomic::AtomicBool,
    /// The newest data-sharing state seen for each account (`crate::sharing`).
    pub sharing: crate::sharing::Held,
    /// The web search each signed-in account has (`crate::account_search`).
    pub account_search: crate::account_search::Known,
    /// The daemons this one is linked to (`peers.rs`).
    pub peers: crate::peers::Peers,
    /// The commands linked hosts run here (`crate::host_exec`).
    pub host_runs: crate::host_exec::Runs,
    /// Settings' checks and installs of River Pilot on hosts (`crate::host_install`).
    pub host_installs: crate::host_install::HostInstalls,
    /// One-click SSH-proven Iroh host-link reacher registered by the daemon
    /// (`crate::iroh_hosts`).
    pub host_reach: crate::iroh_hosts::HostReach,
    /// This daemon's control socket path, set by `river-pilot-daemon` at start so
    /// outbound `iroh-proxy` `ProxyCommand`s target the exact running socket.
    pub control_socket: Mutex<Option<PathBuf>>,
    /// Which host owns each replica thread (`Store::replicas`).
    pub replicas: Arc<Mutex<std::collections::HashMap<String, String>>>,
    /// Monotonic sequence stamped on this host's own emitted `river-pilot-event`
    /// frames (`Core::emit`), sampled before snapshot and catch-up reads so a
    /// syncing peer discards pre-snapshot held events without clobbering newer rows.
    pub emit_seq: std::sync::atomic::AtomicU64,
    /// Per-core phone event feed subscribed to by phone transports.
    pub phone_feed: Arc<crate::phone_feed::Feed>,
    /// Process-local watermark and snapshot cache for mobile dashboard RPCs.
    pub(crate) dashboard_cache: crate::mobile_dashboard::Cache,
    /// Asks the daemon to stop so that its supervisor starts it again, as
    /// deleting local history does (`crate::local_history`).
    pub restart: tokio::sync::Notify,
}

/// What the desktop tells the core about this installation.
/// The release build in the installer's `build-id` file beside this daemon,
/// or its app bundle's: the harness's, which every request's `User-Agent`
/// names (`river_pilot_harness::build`).
pub use river_pilot_harness::build::{BUILD, BUILD_TIMESTAMP};

/// This daemon's name for people; `version` stays the hash installs check.
pub fn label(version: &str) -> String {
    named(BUILD.get().map(String::as_str), version)
}

pub fn named(build: Option<&str>, version: &str) -> String {
    build.map_or_else(|| version.to_owned(), |build| format!("daemon {build}"))
}

pub struct Install {
    pub root: PathBuf,
    pub resource_dir: PathBuf,
    pub system_config_dir: PathBuf,
    pub version: String,
}

impl State {
    pub fn new(
        install: Install,
        mut store: Store,
        mut config: Config,
        startup_error: Option<String>,
    ) -> Result<Self> {
        // This machine's names, which reading the first time asks `hostname`:
        // now, before anything locks the store, under which no program
        // starts.
        crate::remote_control::resolve_names();
        for directory in [&install.root, &crate::config::directory()] {
            river_pilot_harness::own_credentials::keep(directory);
        }
        store.set_nudge_after_secs(config.nudge.after_secs())?;
        store.ticks = config.ticks.clone();
        store.background_replies = config.background_replies;
        rustls_provider::set_http1_only(config.http.http1_only);
        let agent = Arc::new(Agent::with_delivery_wait(
            config.worktree_timeout.setup_wait(),
        ));
        store.live_running = agent.live_running.clone();
        let mut archive = store.archive_reader()?;
        end_reads_at_shutdown(&mut archive, &agent)?;
        let mut archiver = store.archive_reader()?;
        end_reads_at_shutdown(&mut archiver, &agent)?;
        let reader = crate::store_lock::Readers::open(&store, READER_POOL_SIZE)?;
        let accounts = crate::providers::Accounts::default();
        #[cfg(river_pilot_chatgpt_sign_in)]
        let chatgpt = Arc::new(crate::chatgpt::Session::open(&install.root)?);
        #[cfg(river_pilot_chatgpt_sign_in)]
        accounts.register(crate::oauth::CHATGPT, chatgpt.clone());
        #[cfg(not(river_pilot_chatgpt_sign_in))]
        accounts.leave_out(
            crate::oauth::CHATGPT,
            crate::oauth::left_out_reason("ChatGPT"),
        );
        let sign_ins = crate::oauth::SignIns::new(&install.root, accounts.clone());
        sign_ins.configure(&config.sign_ins);
        let api_keys = Arc::new(crate::api_keys::ApiKeys::open(
            &crate::config::file(),
            accounts.clone(),
        ));
        api_keys.configure(&crate::config::file(), &config.providers);
        accounts.settle(&mut config);
        let web_search = crate::web_search::WebSearch::open(&install.root)?;
        let memory = Arc::new(crate::memory::Memory::open(
            &install.root,
            crate::memory::ceiling_bytes(config.smallest_context_window()),
        )?);
        if let Err(error) = crate::team_sharing::reconcile_host_identity(&install.root, &store.host)
        {
            tracing::warn!(
                error = %format!("{error:#}"),
                "reconciling team-sharing sidecar host identity"
            );
        }
        // Seed `harness::environment`'s shared-workspace registry synchronously
        // before any background `git`, `gh`, or `ssh` task can spawn on startup
        // (`read_sandboxed_checkouts` failure marks `environment` fail-closed).
        crate::team_sharing::seed_sandboxed_workspaces_from_conn(&install.root, &store.conn);
        let replicas = store.replicas.clone();
        let active_warp_budgets = store.warp_budgets().map(|r| r.len()).unwrap_or(0);
        let peers = crate::peers::Peers::default();
        peers.set_has_budgets(active_warp_budgets > 0);
        let initial_no_trace = match store.no_trace_threads() {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    "seeding in-memory no-trace thread set at startup"
                );
                HashSet::new()
            }
        };
        Ok(Self {
            host: store.host.clone(),
            replicas,
            emit_seq: std::sync::atomic::AtomicU64::new(0),
            phone_feed: Arc::new(crate::phone_feed::Feed::new()),
            dashboard_cache: crate::mobile_dashboard::Cache::default(),
            restart: tokio::sync::Notify::new(),
            #[cfg(river_pilot_chatgpt_sign_in)]
            chatgpt,
            sign_ins,
            linked_sign_ins: Arc::default(),
            web_search,
            memory,
            catalog: crate::providers::Catalog::new(accounts)
                .keeping_listing(install.root.join(crate::saved_listing::FILE)),
            api_keys,
            github_cli: Default::default(),
            previews: Default::default(),
            store: crate::store_lock::StoreLock::new(store)?,
            wait_reader: Arc::new(tokio::sync::Semaphore::new(crate::warps::READER_PERMITS)),
            reader,
            needs_stale: std::sync::atomic::AtomicBool::new(false),
            needs_publisher: Mutex::new(()),
            needs_published: Mutex::new(None),
            repo_urls_published: Mutex::new(None),
            archive: crate::store_lock::TimedMutex::forbidding_spawns(archive),
            archiver: crate::store_lock::TimedMutex::forbidding_spawns(archiver),
            agent,
            worktree_timeout: config.worktree_timeout,
            view: Mutex::new(View {
                record_tab: "record".to_owned(),
                ..View::default()
            }),
            allow_stale_threads: Mutex::new(HashSet::new()),
            no_trace_threads: Mutex::new(initial_no_trace),
            pending_no_trace_persist: Mutex::new(HashSet::new()),
            legacy_stale_windows: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            directory_compared: tokio::sync::watch::Sender::new(false),
            config: crate::store_lock::TimedMutex::new(config),
            watcher: Mutex::new(None),
            files: crate::files::Files::default(),
            shares: crate::artifact_shares::Shares::default(),
            discovery_cache: crate::session::DiscoveryCache::default(),
            workspace_cache: crate::workflow::WorkspaceCache::default(),
            root: install.root,
            resource_dir: install.resource_dir,
            system_config_dir: install.system_config_dir,
            version: install.version,
            refreshing_prs: Mutex::new(HashSet::new()),
            gateway_probes: Mutex::new(HashSet::new()),
            gateway_ask: tokio::sync::watch::Sender::new(()),
            launch_project: Mutex::new(None),
            launch_threads: Mutex::new(None),
            startup_error: Mutex::new(startup_error),
            notices: Mutex::new(Vec::new()),
            notices_publisher: Mutex::new(()),
            active_warp_budgets: std::sync::atomic::AtomicUsize::new(active_warp_budgets),
            warp_budgets_publisher: Mutex::new(()),
            warp_budget_waits: crate::warp_budgets::WaitGates::default(),
            startup_problems: Mutex::new(Vec::new()),
            settings_closed: std::sync::atomic::AtomicBool::new(false),
            sharing: crate::sharing::Held::default(),
            account_search: crate::account_search::Known::default(),
            peers,
            host_runs: crate::host_exec::Runs::default(),
            host_installs: crate::host_install::HostInstalls::default(),
            host_reach: crate::iroh_hosts::HostReach::default(),
            control_socket: Mutex::new(None),
        })
    }
}

pub struct LegacyStaleWindowGuard(Arc<std::sync::atomic::AtomicUsize>);

impl LegacyStaleWindowGuard {
    pub fn track(core: &Core) -> Self {
        core.state
            .legacy_stale_windows
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(core.state.legacy_stale_windows.clone())
    }

    pub fn track_hello(core: &Core, hello: &crate::link::wire::Hello) -> Option<Self> {
        let is_window = hello.host.is_empty()
            && hello
                .capabilities
                .iter()
                .any(|c| c == crate::session::HOSTS_CAPABILITY || c == crate::link::tail::TAIL);
        let rebuilds = hello
            .capabilities
            .iter()
            .any(|c| c == crate::link::TRANSCRIPT_STALE_REBUILD);
        (is_window && !rebuilds).then(|| Self::track(core))
    }
}

impl Drop for LegacyStaleWindowGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// The SQLite virtual-machine steps between two of `end_reads_at_shutdown`'s
/// checks. A check is one atomic load; a read that waits on a cold disk
/// takes far longer per step than a check costs.
const SHUTDOWN_CHECK_STEPS: std::ffi::c_int = 1_000;

/// Ends a read on `archive` with SQLite's interrupt at its next check once
/// `agent` is shutting down, whether it was under way then or starts later;
/// a read too short to reach a check finishes. A daemon's stop waits
/// for its blocking work, and the archive sweep reads a whole thread on
/// its connection: on a large multi-gigabyte store with a cold page cache,
/// one thread's read can take tens of seconds, and the stop would wait for all of
/// it. The connection only reads, so an interrupted read loses nothing: the
/// next start's first sweep archives what this one did not.
fn end_reads_at_shutdown(archive: &mut Store, agent: &Arc<Agent>) -> Result<()> {
    let agent = agent.clone();
    archive
        .conn
        .progress_handler(SHUTDOWN_CHECK_STEPS, Some(move || agent.shutting_down()))
        .context("Ending archive reads at shutdown")
}

/// Delivers named events to the user interface.
pub trait Events: Send + Sync {
    fn emit(&self, name: &str, payload: Value) -> Result<()>;

    /// An event re-emitted from a replica of `from`'s thread. A sink that
    /// forwards to peers marks it so it is never forwarded on.
    fn emit_from(&self, from: &str, name: &str, payload: Value) -> Result<()> {
        let _ = from;
        self.emit(name, payload)
    }

    /// Events that arrived together, in order; a sink that writes them may
    /// write them at once. Returns one result per event.
    fn emit_all(&self, events: Vec<(String, Value)>) -> Vec<Result<()>> {
        events
            .into_iter()
            .map(|(name, payload)| self.emit(&name, payload))
            .collect()
    }

    /// Whether `host` (a remote daemon's host ID from its Hello) is pinned as
    /// a shared daemon in local state. Checked inside both Control and Data
    /// Hello handlers before dispatching calls or starting upward forwarding.
    fn is_pinned_shared(&self, _host: &str) -> bool {
        false
    }

    /// Called synchronously when either Control or Data detects a shared
    /// remote daemon (via `Hello.shared`, remembered host-ID pin, or legacy
    /// shared refusal) so the one-way classification is persisted immediately
    /// even if the other lane never connects.
    fn on_remote_shared(&self, _host: Option<&str>) {}

    /// `host`, the daemon at the other end of a new link, said which relays it
    /// uses.
    fn on_iroh_route(&self, _host: &str, _route: &crate::link::wire::IrohRoute) {}
}

/// The desktop-only effects the core asks for.
pub trait Platform: Send + Sync {
    /// Shows a notification; a click on it opens `target`, which a daemon
    /// from before targets leaves absent.
    fn show_notification(
        &self,
        title: &str,
        body: &str,
        sound: &str,
        target: Option<&crate::notify::NotificationTarget>,
    );
    fn set_badge(&self, count: Option<i64>);
    fn keep_awake(&self, busy: bool, enabled: bool);
    fn open_url(&self, url: &str) -> Result<()>;
    /// Whether `open_url` opens a browser on this computer, where a
    /// loopback OAuth callback can reach it. A window this core owns and
    /// the desktop attached to this machine's daemon say yes; a peer
    /// daemon relaying to a desktop on another computer says no.
    fn browser_is_local(&self) -> bool {
        true
    }
    fn open_path(&self, path: &std::path::Path) -> Result<()>;
    /// The last focus change the window reported.
    fn is_focused(&self) -> bool;
    /// Whether the window is focused right now.
    fn window_focused(&self) -> bool;
    /// An attached client reporting its window's focus and the thread it
    /// shows; a platform with its own window ignores it.
    fn set_focused(&self, _focused: bool, _thread: Option<&str>) {}
    /// Whether the focused window shows `thread`. A window this core owns
    /// shows its selection; an attached client says which thread it shows,
    /// and until it does it shows none.
    fn shows(&self, _thread: &str) -> bool {
        true
    }
    /// Whether this daemon serves a shared team account; a daemon's broadcast
    /// platform uses this to suppress unsolicited URL/path opener frames even
    /// for older attached desktops.
    fn set_shared_daemon(&self, _shared: bool) {}
}

/// A platform with no desktop: notifications, badges, and the window are
/// absent and nothing can be opened.
pub struct NoopPlatform;

impl Platform for NoopPlatform {
    fn show_notification(
        &self,
        _title: &str,
        _body: &str,
        _sound: &str,
        _target: Option<&crate::notify::NotificationTarget>,
    ) {
    }

    fn set_badge(&self, _count: Option<i64>) {}

    fn keep_awake(&self, _busy: bool, _enabled: bool) {}

    fn open_url(&self, url: &str) -> Result<()> {
        anyhow::bail!("No desktop to open {url} in")
    }

    fn browser_is_local(&self) -> bool {
        false
    }

    fn open_path(&self, path: &std::path::Path) -> Result<()> {
        anyhow::bail!("No desktop to open {} in", path.display())
    }

    fn is_focused(&self) -> bool {
        false
    }

    fn window_focused(&self) -> bool {
        false
    }
}

#[derive(Clone)]
pub struct Core {
    pub state: Arc<State>,
    pub events: Arc<dyn Events>,
    pub platform: Arc<dyn Platform>,
    runtime: Handle,
}

impl Core {
    /// Binds the state to its interface and desktop. Tasks the core spawns
    /// run on the current Tokio runtime.
    pub fn new(state: Arc<State>, events: Arc<dyn Events>, platform: Arc<dyn Platform>) -> Self {
        let core = Self {
            state,
            events,
            platform,
            runtime: Handle::current(),
        };
        #[cfg(river_pilot_chatgpt_sign_in)]
        {
            core.state.catalog.seed_source_revision(
                &crate::providers::session_scope_key(crate::oauth::CHATGPT),
                core.state.chatgpt.source_revision(),
            );
            let notifier = core.events.clone();
            let weak = core.downgrade();
            let usage_epoch = Mutex::new(core.state.chatgpt.usage_epoch());
            core.state.chatgpt.set_notify(Arc::new(move || {
                let _ = notifier.emit("river-pilot-chatgpt", Value::Null);
                if let Some(core) = weak.upgrade() {
                    let status = core.state.chatgpt.status();
                    let epoch = core.state.chatgpt.usage_epoch();
                    if std::mem::replace(&mut *usage_epoch.lock(), epoch) != epoch || !status.ready
                    {
                        crate::provider_limits::phone::invalidate(&core);
                    }
                    if status.ready || status.pending || !status.signed_in {
                        crate::errors::withdraw_account(&core, crate::oauth::CHATGPT);
                    }
                    crate::providers::sync_session_source(&core, crate::oauth::CHATGPT, || {
                        core.state.chatgpt.source_revision()
                    });
                }
            }));
        }
        let mut share_sign_ins = HashMap::new();
        for (account, rev) in core.state.sign_ins.source_revisions() {
            core.state
                .catalog
                .seed_source_revision(&crate::providers::session_scope_key(&account), rev);
            if let Ok(session) = core.state.sign_ins.get(&account) {
                let ready = crate::providers::Account::ready(&session);
                crate::providers::reconcile_sharing_sign_in_with(
                    &core,
                    &account,
                    crate::provider::presets(),
                );
                share_sign_ins.insert(account, (session.epoch(), ready));
            }
        }
        let share_sign_ins = Mutex::new(share_sign_ins);
        let notifier = core.events.clone();
        let linked = core.state.linked_sign_ins.clone();
        let invalidate_limits = crate::provider_limits::phone::invalidator(&core);
        let weak = core.downgrade();
        core.state
            .sign_ins
            .set_notify(Arc::new(move |account, sign_in, ready| {
                let _ = notifier.emit(
                    "river-pilot-sign-in",
                    serde_json::json!({"account": account, "signIn": sign_in, "ready": ready}),
                );
                if let Some(core) = weak.upgrade() {
                    invalidate_limits(&core, account, sign_in, ready);
                    core.state
                        .account_search
                        .sign_in_changed(account, sign_in, ready);
                    let signed_out = match core.state.sign_ins.get(account) {
                        Ok(session) => !session.status().signed_in,
                        Err(_) => true,
                    };
                    let withdraw = ready
                        || signed_out
                        || core
                            .state
                            .sign_ins
                            .get(account)
                            .is_ok_and(|session| session.status().pending);
                    if withdraw {
                        crate::errors::withdraw_account(&core, account);
                    }
                    let sign_in_changed = {
                        let mut seen = share_sign_ins.lock();
                        match seen.get(account).copied() {
                            Some((prev_epoch, _)) if sign_in < prev_epoch => false,
                            prev => {
                                let now = (sign_in, ready);
                                seen.insert(account.to_owned(), now);
                                prev != Some(now)
                            }
                        }
                    };
                    if ready {
                        crate::providers::reconcile_sharing_sign_in_with(
                            &core,
                            account,
                            crate::provider::presets(),
                        );
                        let shares_core = core.clone();
                        core.runtime().spawn(async move {
                            crate::artifact_shares::notify_providers_changed_with_revoke_wake(
                                &shares_core,
                                sign_in_changed,
                            );
                        });
                    }
                    if core
                        .state
                        .config
                        .lock()
                        .team_sharing
                        .hosted_directory_enabled
                        && !crate::team_sharing::directories().is_empty()
                    {
                        let phones_core = core.clone();
                        core.runtime().spawn_blocking(move || {
                            crate::phones::configure(&phones_core);
                        });
                    }
                    crate::team_sharing::sync_hosted_session(&core);
                    crate::team_sharing::sync_directory_reconcile_worker(&core);
                    crate::team_sharing::on_sign_in_changed(&core);
                    let changed = crate::providers::sync_session_source(&core, account, || {
                        match core.state.sign_ins.get(account) {
                            Ok(session) => session.source_revision(),
                            Err(_) => crate::providers::SourceRevision {
                                generation: sign_in,
                                signed_in: false,
                                requires_reauth: false,
                                blocked: false,
                                account_id: None,
                            },
                        }
                    });
                    // Only when it changed: a card put away stays away while a
                    // later sign-in is cancelled or fails.
                    if let Some(epoch) = changed
                        && let Ok(session) = core.state.sign_ins.get(account)
                        && let crate::providers::Readiness::Blocked(appeal) =
                            crate::providers::Account::readiness(&session)
                    {
                        let label = session.display_name();
                        crate::providers::show_blocked(&core, account, epoch, &label, appeal);
                    }
                }
                linked.own_changed(account);
            }));
        crate::team_sharing::sync_hosted_session(&core);
        crate::artifact_shares::register_active_core(&core);
        let _ = crate::team_sharing::rpcs::sync_share_fence(&core)
            .inspect_err(|e| tracing::warn!("sync team-sharing fence: {e:#}"));
        core
    }

    pub fn emit<T: Serialize>(&self, name: &str, payload: T) -> Result<()> {
        let mut payload = serde_json::to_value(payload)
            .with_context(|| format!("Serializing the {name} event"))?;
        #[cfg(test)]
        let forward_phones = crate::phones::phone_test_owns(self);
        #[cfg(not(test))]
        let forward_phones = true;
        let from = payload["threadId"]
            .as_str()
            .and_then(|id| self.state.replicas.lock().get(id).cloned());
        if forward_phones {
            if let Some(host) = &from
                && let Some(peer) = self.state.peers.get(host)
            {
                self.state.phone_feed.remember_host_name(host, &peer.name);
            }
            self.state.phone_feed.forward_sidebar(name, &payload);
        }
        match from {
            Some(host) => {
                if forward_phones {
                    if name == "river-pilot-hosts" || name == "river-pilot-peer-synced" {
                        self.state.phone_feed.send_hosts(self);
                    }
                    self.forward_proxied_peer_event(&host, name, &payload);
                }
                self.events.emit_from(&host, name, payload)
            }
            None => {
                if name == "river-pilot-event"
                    && let Some(object) = payload.as_object_mut()
                {
                    let seq = self
                        .state
                        .emit_seq
                        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                        + 1;
                    object.insert("emitSeq".to_owned(), json!(seq));
                }
                if forward_phones {
                    self.state.phone_feed.forward(name, &payload);
                    if name == "river-pilot-hosts" || name == "river-pilot-peer-synced" {
                        self.state.phone_feed.send_hosts(self);
                    } else if name == "river-pilot-warps" && !self.state.peers.is_shared() {
                        for peer in self.state.peers.all() {
                            if peer.host != self.state.host
                                && peer.session.connected()
                                && !peer.is_shared()
                            {
                                self.state.phone_feed.forward_for_host(
                                    &peer.host,
                                    name,
                                    &payload,
                                    |_| false,
                                );
                            }
                        }
                    }
                }
                let result = self.events.emit(name, payload.clone());
                crate::modules::on_event(self, name, &payload);
                result
            }
        }
    }

    /// Emits a replicated event to local windows and its sidebar metadata
    /// to phones, without sending it back to peers.
    pub fn emit_from(&self, from: &str, name: &str, payload: Value) -> Result<()> {
        #[cfg(test)]
        let forward_phones = crate::phones::phone_test_owns(self);
        #[cfg(not(test))]
        let forward_phones = true;
        if forward_phones {
            if let Some(peer) = self.state.peers.get(from) {
                self.state.phone_feed.remember_host_name(from, &peer.name);
            }
            self.state.phone_feed.forward_sidebar(name, &payload);
            if name == "river-pilot-warps" {
                self.state.phone_feed.forward(name, &payload);
            } else if name == "river-pilot-hosts" || name == "river-pilot-peer-synced" {
                self.state.phone_feed.send_hosts(self);
            }
            self.forward_proxied_peer_event(from, name, &payload);
        }
        self.events.emit_from(from, name, payload)
    }

    fn forward_proxied_peer_event(&self, from: &str, name: &str, payload: &Value) {
        if crate::remote_control::is_proxied_personal_peer(self, from)
            && self.proxied_peer_event_allowed(from, name, payload)
        {
            let owned_by_peer = |tid: &str| {
                self.state
                    .replicas
                    .lock()
                    .get(tid)
                    .is_some_and(|owner| owner == from)
            };
            self.state
                .phone_feed
                .forward_for_host(from, name, payload, owned_by_peer);
        }
    }

    /// Checks that a `river-pilot-event` arriving via `emit_from(from, ...)`
    /// refers to a thread actually owned by `from` so foreign or unknown
    /// thread events are never forwarded under `from`'s host tag.
    fn proxied_peer_event_allowed(&self, from: &str, name: &str, payload: &Value) -> bool {
        if name != "river-pilot-event" {
            return true;
        }
        if let Some(thread_host) = payload["thread"]["host"].as_str() {
            return thread_host == from;
        }
        let Some(tid) = payload["threadId"].as_str() else {
            return false;
        };
        if self
            .state
            .replicas
            .lock()
            .get(tid)
            .is_some_and(|owner| owner == from)
        {
            return true;
        }
        // `replica_delete_thread` removes both the stored row and the `replicas`
        // entry *before* emitting a non-tombstone `threadDeleted` (e.g. when a
        // peer withdraws a thread whose flags became unsupported). Forward the
        // removal under `from` unless `tid` is locally known to belong to a
        // different host.
        if payload["kind"] == "threadDeleted" {
            if self
                .state
                .replicas
                .lock()
                .get(tid)
                .is_some_and(|owner| owner != from)
            {
                return false;
            }
            if let Ok(Some(thread)) = self.state.reader.lock().find_thread(tid) {
                return thread.host == from;
            }
            return true;
        }
        false
    }

    /// The runtime that runs the core's background tasks; `core.runtime().spawn(...)`.
    pub fn runtime(&self) -> Handle {
        self.runtime.clone()
    }

    /// This core for a callback or test double it owns and calls back into (`WeakCore`).
    pub(crate) fn downgrade(&self) -> WeakCore {
        WeakCore {
            state: Arc::downgrade(&self.state),
            events: Arc::downgrade(&self.events),
            platform: Arc::downgrade(&self.platform),
            runtime: self.runtime.clone(),
        }
    }
}

/// A core that does not keep itself alive, for a callback or test double that
/// a core owns and that calls back into a core: a sign-in notifier, its
/// `Events`, a peer session registered with it, or a hook one of those holds.
/// A `Core` there closes a reference cycle, which keeps both cores' database
/// connections and runtime handles open until the process exits.
#[derive(Clone)]
pub(crate) struct WeakCore {
    state: std::sync::Weak<State>,
    events: std::sync::Weak<dyn Events>,
    platform: std::sync::Weak<dyn Platform>,
    runtime: Handle,
}

impl WeakCore {
    /// The core, while the owner still holds it.
    pub(crate) fn upgrade(&self) -> Option<Core> {
        Some(Core {
            state: self.state.upgrade()?,
            events: self.events.upgrade()?,
            platform: self.platform.upgrade()?,
            runtime: self.runtime.clone(),
        })
    }
}

/// Starts the background work a running River Pilot keeps up: the tool slice,
/// reminders, the phones' listener, worktree setups, the config watcher,
/// archiving, snapshot pruning, and PR refreshes.
pub fn start(core: &Core) {
    // First, before anything that takes or produces work starts, so no
    // recreation work claims starts, and no thread binds into a folder an
    // interrupted removal left, until the startup sequence settles it.
    if let Err(error) = crate::worktree_cleanup::hold(core) {
        report_startup_error(core, format!("Holding worktree recreations: {error:#}"));
    }
    if let Err(error) = crate::warp_budgets::reconcile_startup(core) {
        error!(
            error = format!("{error:#}"),
            "reconciling warp token budgets at startup"
        );
    }
    crate::peers::start(core);
    crate::linked_sign_in::start(core);
    crate::sleep::start(core);
    crate::gateway::start(core);
    crate::remote_control::start(core);
    crate::modules::on_core_start(core);
    crate::artifact_shares::start(core);
    crate::keep_awake::refresh(core);
    crate::process::start(core);
    crate::account_search::start(core);
    // The Linux daemon's installer follows this host's update setting, also
    // when it was changed while the daemon was stopped.
    crate::update_setting::set(core.state.config.lock().updates.automatic);
    let skipped = core.state.config.lock().provider_headers_skipped.clone();
    crate::config::sync_provider_headers_notice(core, &skipped);
    crate::update_setting::start(core);
    if let Err(error) = crate::search::configure(core) {
        error!(error = format!("{error:#}"), "configuring search");
    }
    crate::search::start(core);
    // A proposal card whose memory was confirmed, retired, or purged while
    // the card's settlement failed or the process ended goes now.
    if let Err(error) = crate::memory::reconcile_proposals(core) {
        error!(
            error = format!("{error:#}"),
            "reconciling memory proposal cards at startup"
        );
    }
    // Cards the user marked done that a build from before Done reopened.
    if let Err(error) = core.state.store.lock().reconcile_completed_needs() {
        error!(
            error = format!("{error:#}"),
            "reconciling completed Needs-you cards"
        );
    }
    // The memory agent thread, while memory is on; first its flag, which a
    // build from before it may have saved over.
    if let Err(error) = crate::memory_agent::recover_flags(&mut core.state.store.lock()) {
        error!(
            error = format!("{error:#}"),
            "recovering the memory agent's flag"
        );
    }
    // ... then the agent follows the setting: made and running with
    // memory on, its queue held with memory off.
    if let Err(error) = crate::memory_agent::follow_setting(core) {
        error!(error = format!("{error:#}"), "the memory agent at startup");
    }
    let needs = core.clone();
    core.runtime().spawn(async move {
        crate::needs_human::publish_periodically(&needs, std::time::Duration::from_secs(30)).await;
    });
    let catalog = core.clone();
    core.runtime().spawn(async move {
        let config = catalog.state.config.lock().clone();
        match tokio::time::timeout(
            std::time::Duration::from_secs(30),
            models(&config, &catalog.state.catalog, false),
        )
        .await
        {
            Ok(Ok(result))
                if result["errors"]
                    .as_array()
                    .is_some_and(|errors| errors.is_empty()) => {}
            Ok(Ok(result)) => {
                error!(errors = %result["errors"], "listing startup model context windows")
            }
            Ok(Err(error)) => error!(
                error = format!("{error:#}"),
                "listing startup model context windows"
            ),
            Err(_) => error!("Listing startup model context windows timed out after 30 seconds"),
        }
    });
    // Before the first client connects, so none shows a Resume it will not need.
    if let Err(error) = crate::sleep::resume_interrupted(core) {
        report_startup_error(core, format!("Resuming interrupted threads: {error:#}"));
    }

    let handle = core.clone();
    core.runtime().spawn(async move {
        let worker = handle.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            let nudge_after_secs = worker.state.config.lock().nudge.after_secs();
            for (name, result) in [
                // Cleanup recovery, then setups, then waiting work.
                (
                    "Resuming worktree setups",
                    worker
                        .runtime()
                        .block_on(crate::worktree_cleanup::startup(&worker)),
                ),
                ("Starting worktree cleanup", {
                    crate::worktree_cleanup::start(&worker);
                    Ok(())
                }),
                (
                    "Finalizing expired placement undo windows",
                    crate::placement_undo::finalize_due(&worker).map(|_| ()),
                ),
                (
                    "Resuming persistent threads",
                    crate::sleep::resume_persistent(&worker),
                ),
                (
                    "Delivering answers recorded before the restart",
                    crate::sleep::deliver_pending_answers(&worker),
                ),
                (
                    "Starting work a drain held across the restart",
                    crate::sleep::start_held(&worker),
                ),
                (
                    "Releasing disabled nudge requests",
                    crate::nudge::configure(&worker, nudge_after_secs),
                ),
                ("Starting config watcher", crate::config::watch(&worker)),
            ] {
                if let Err(error) = result {
                    report_startup_error(&worker, format!("{name}: {error:#}"));
                }
            }
        })
        .await
        {
            report_startup_error(
                &handle,
                format!("Joining optional startup tasks: {error:#}"),
            );
        }
    });
    if let Err(error) = crate::store_lock::checkpoint_in_background(core) {
        report_startup_error(core, format!("Starting database checkpoints: {error:#}"));
    }
    crate::purge::spawn(core);
    crate::low_disk::start(core);
    crate::agent::sweep_tmpdirs(core);
    crate::projector::spawn(core);
    let rememberer = core.clone();
    core.runtime().spawn(async move {
        loop {
            tokio::time::sleep(crate::peers::REMEMBER_EVERY).await;
            let core = rememberer.clone();
            let remembered =
                tokio::task::spawn_blocking(move || crate::peers::remember_linked(&core))
                    .await
                    .context("Joining the linked-host record")
                    .and_then(|result| result);
            if let Err(error) = remembered {
                error!(error = format!("{error:#}"), "recording linked hosts");
            }
        }
    });
    let archiver = core.clone();
    core.runtime().spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            let core = archiver.clone();
            let written = tokio::task::spawn_blocking(move || sweep_archives(&core))
                .await
                .context("Joining archive sweep")
                .and_then(|result| result);
            match written {
                Ok(ids) if !ids.is_empty() => debug!(count = ids.len(), "archived changed threads"),
                Ok(_) => {}
                Err(error) => error!(%error, "archiving changed threads"),
            }
        }
    });
    let backfill = core.clone();
    core.runtime().spawn(async move {
        if let Err(error) = backfill_messages(&backfill).await {
            error!(
                error = format!("{error:#}"),
                "giving earlier transcript messages their type"
            );
        }
    });
    let answers_backfill = core.clone();
    core.runtime().spawn(async move {
        if let Err(error) = crate::thread_answers::backfill_background(&answers_backfill).await {
            error!(
                error = format!("{error:#}"),
                "backfilling thread answers index"
            );
        }
    });
    let online_backfill = core.clone();
    core.runtime().spawn(async move {
        if let Err(error) = backfill_online_indexes(&online_backfill).await {
            error!(
                error = format!("{error:#}"),
                "running online database backfills"
            );
        }
        // Keep repairing dirty `thread_latest_items` rows created by later item
        // deletes on the background read-only connection, never under `record_ran`'s
        // main store lock.
        const DIRTY_REPAIR_EVERY: std::time::Duration = std::time::Duration::from_secs(60);
        while !online_backfill.state.agent.shutting_down() {
            tokio::time::sleep(DIRTY_REPAIR_EVERY).await;
            if online_backfill.state.agent.shutting_down() {
                break;
            }
            if let Err(error) = repair_dirty_latest_items(&online_backfill, 32).await {
                error!(
                    error = format!("{error:#}"),
                    "repairing dirty latest-item cache rows"
                );
            }
        }
    });
    core.runtime()
        .spawn(crate::events_archive::run_in_background(core.clone()));
    let pruner = core.clone();
    core.runtime().spawn(async move {
        if let Err(error) = prune_streamed_snapshots(&pruner).await {
            error!(
                error = format!("{error:#}"),
                "pruning streamed transcript snapshots"
            );
        }
    });
    let log_pruner = core.clone();
    core.runtime().spawn(async move {
        loop {
            if let Err(error) = prune_log(&log_pruner).await {
                error!(error = format!("{error:#}"), "pruning the change log");
            }
            tokio::time::sleep(LOG_PRUNE_EVERY).await;
        }
    });
    let handle = core.clone();
    core.runtime().spawn(async move {
        let mut last_sweep: Option<std::time::Instant> = None;
        loop {
            let sweep = last_sweep.is_none_or(|at| {
                at.elapsed()
                    >= crate::needs_human::REFRESH_INTERVAL
                        .to_std()
                        .unwrap_or_default()
            });
            if sweep {
                last_sweep = Some(std::time::Instant::now());
                if let Err(error) = crate::repo_urls::refresh_all(&handle).await {
                    error!(%error, "resolving workspace repository URLs");
                }
            }
            let ids = handle.state.store.lock().pr_refresh_threads(sweep);
            let refresh_threads = async {
                match ids {
                    Ok(ids) => {
                        let results =
                            futures_util::future::join_all(ids.into_iter().map(|id| {
                                let handle = &handle;
                                async move {
                                    crate::workflow::refresh_prs_in_background(handle, &id).await
                                }
                            }))
                            .await;
                        for result in results {
                            if let Err(error) = result {
                                error!(%error, "refreshing background PR status");
                            }
                        }
                    }
                    Err(error) => error!(%error, "listing PR owners for refresh"),
                }
            };
            let (decisions, ()) = tokio::join!(
                crate::needs_human::refresh_decisions(&handle),
                refresh_threads,
            );
            if let Err(error) = decisions {
                error!(%error, "refreshing needs-you decisions");
            }
            tokio::time::sleep(
                crate::needs_human::UNKNOWN_RETRY
                    .to_std()
                    .unwrap_or_default(),
            )
            .await;
        }
    });
}

/// What a daemon whose settings did not load starts (`config::degrade`), in
/// place of `start`: the thread list and the store's checkpoints, so the
/// window can read every thread. Nothing that runs a thread, reaches a
/// host or a provider, or listens: no resume, sleep, peer,
/// gateway, phone or update. A drain held for the life of the process
/// keeps any turn asked for in its thread's queue; the restart the card
/// asks for starts it (`sleep::start_held`).
pub fn start_closed(core: &Core) {
    std::mem::forget(crate::agent::drain(core));
    if let Err(error) = crate::store_lock::checkpoint_in_background(core) {
        report_startup_error(core, format!("Starting database checkpoints: {error:#}"));
    }
    crate::projector::spawn(core);
}

pub fn report_startup_error(core: &Core, message: String) {
    error!(%message);
    append_startup_error(&mut core.state.startup_error.lock(), &message);
}

pub fn append_startup_error(startup_error: &mut Option<String>, message: &str) {
    match startup_error {
        Some(previous) => {
            previous.push('\n');
            previous.push_str(message);
        }
        None => *startup_error = Some(message.to_owned()),
    }
}

/// How to run the app's binary, as `river-pilot --help` prints it.
pub const USAGE: &str = "\
usage: river-pilot [--new-window] [<folder or file> | <river-pilot:// link>]
       river-pilot daemon <command> ...
       river-pilot cli <command> ...
       river-pilot --help

With no arguments, opens River Pilot's window. With a folder or file, opens the
window on the project that holds it; with a river-pilot:// link, at the place it
names. A window already running takes the folder or link instead.

  --new-window   opens another window of the River Pilot already running, and
                 the folder or link in it

  daemon   runs or controls this machine's daemon (`river-pilot daemon status`)
  cli      the daemon's command line, as `river-pilot daemon cli` (`river-pilot cli --help`)
";

/// What a run of the app's binary with `args` (its program name left out)
/// asks for, `cwd` resolving a relative path.
#[derive(Debug, PartialEq, Eq)]
pub enum Launch {
    /// The window, opening `project` and following `link`, each if given.
    Window {
        project: Option<PathBuf>,
        link: Option<String>,
        /// In a window of its own, where River Pilot already runs.
        new_window: bool,
    },
    /// The usage (`USAGE`).
    Help,
    /// `river-pilot daemon <args>`; `river-pilot cli …` is `river-pilot daemon cli …`.
    Daemon(Vec<String>),
    /// Arguments the binary does not take, and what to say of them: never
    /// handed to the window, whose project they would not name.
    Refused(String),
}

/// What `args` ask of the app's binary (`Launch`): a subcommand, the usage,
/// or the window with the folder or file and the `river-pilot:` link they name. A
/// folder or file must exist; a word that is none is an unknown command.
pub fn launch(args: &[String], cwd: Option<&Path>) -> Launch {
    match args.first().map(String::as_str) {
        Some("daemon") => return Launch::Daemon(args[1..].to_vec()),
        Some("cli") => return Launch::Daemon(args.to_vec()),
        Some("help") => return Launch::Help,
        _ => {}
    }
    let mut project = None;
    let mut link = None;
    let mut new_window = false;
    for (index, arg) in args.iter().enumerate() {
        match arg.as_str() {
            "-h" | "--help" => return Launch::Help,
            // The check an installer runs, answered before any of this.
            "--river-pilot-launch-check" => continue,
            // The process serial number an older macOS hands an app Finder opens.
            arg if arg.starts_with("-psn_") => continue,
            "--new-window" => new_window = true,
            arg if arg.starts_with('-') => {
                return Launch::Refused(format!("unknown option {arg:?}"));
            }
            arg if is_river_pilot_link(arg) => link = Some(arg.to_owned()),
            arg => {
                let Some(path) =
                    project_argument(std::iter::once(arg.to_owned()), cwd.map(Path::to_path_buf))
                else {
                    return Launch::Refused(format!("no such folder or file: {arg}"));
                };
                if path.exists() {
                    project = Some(path);
                } else if index == 0 && !arg.contains(['/', '\\', '.', '~', ':']) {
                    // A word where a subcommand goes: `river-pilot models`.
                    return Launch::Refused(format!("unknown command {arg:?}"));
                } else {
                    return Launch::Refused(format!("no such folder or file: {}", path.display()));
                }
            }
        }
    }
    Launch::Window {
        project,
        link,
        new_window,
    }
}

/// The project a window launch names: its last argument that is neither a
/// flag nor a `river-pilot:` link (`link_argument`), relative to `cwd`. A
/// `file:` URL, as a Linux menu entry's `%U` hands over a local folder,
/// names its path.
pub fn project_argument(
    args: impl Iterator<Item = String>,
    cwd: Option<PathBuf>,
) -> Option<PathBuf> {
    let arg = args
        .filter(|a| !a.starts_with('-') && !is_river_pilot_link(a))
        .last()?;
    let path = match reqwest::Url::parse(&arg) {
        Ok(url) if url.scheme() == "file" => url.to_file_path().ok()?,
        _ => PathBuf::from(&arg),
    };
    if path.is_absolute() {
        Some(path)
    } else {
        Some(cwd?.join(path))
    }
}

/// The scheme of the links that open a place in River Pilot:
/// `river-pilot://thread/<id>?question=<id>` (docs/daemon-and-cli.md, "Links into River Pilot").
pub const LINK_SCHEME: &str = "river-pilot";

/// Whether `arg` is a `river-pilot:` link, in any letter case, as the system
/// hands one to the window: as an argument on Linux, where the menu entry
/// registers the scheme.
pub fn is_river_pilot_link(arg: &str) -> bool {
    let scheme_name = crate::flavor::current().installer.url_scheme;
    arg.split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(scheme_name))
}

/// The last `river-pilot:` link among a launch's arguments: the one the user
/// opened last.
pub fn link_argument(args: impl Iterator<Item = String>) -> Option<String> {
    args.filter(|arg| is_river_pilot_link(arg)).last()
}

/// Every provider's chat models, each as `<provider>/<model>` with the
/// provider that lists it (`endpoint` names it too, as listing errors do),
/// the group it reads as (`group`, the id of the provider that leads it, and
/// `groupName`, `provider::group_leads`), its wire API, owner and the
/// efforts it takes, which nickname resolution takes too; `fresh` skips the
/// catalog's cache. A failed or signed-out provider's entry names its group
/// too, so one sign-in's providers failing alike read as one. `providers`
/// lists every configured provider's id in order, whether it listed
/// anything or not: what a window of another host learns this one has.
/// Every listing goes through here: a caller that asks while one that
/// serves it is in flight joins it (`Catalog::flight`).
pub async fn models(
    config: &Config,
    catalog: &crate::providers::Catalog,
    fresh: bool,
) -> Result<Value> {
    model_list(config, catalog, ListMode::requested(fresh)).await
}

/// Recheck warm rows in the background for desktop and phone pickers. Cold,
/// expired and explicitly refreshed listings still answer on this read.
pub(crate) async fn picker_models(
    config: &Config,
    catalog: &crate::providers::Catalog,
    fresh: bool,
) -> Result<Value> {
    if fresh {
        return models(config, catalog, true).await;
    }
    let list = model_list(config, catalog, catalog.picker_mode(config)).await?;
    catalog.recheck_picker(config);
    Ok(list)
}

/// Asks only `provider`, one of `config`'s, for its models again, at most once
/// a minute (`ListMode::Recheck`), and answers with its rows alone. What it
/// lists is kept for that provider, never taken for the whole list.
pub(crate) async fn recheck_provider(
    config: &Config,
    catalog: &crate::providers::Catalog,
    provider: &str,
) -> Result<Value> {
    let mut config = config.clone();
    config.providers.retain(|other| other.id == provider);
    config.supposed = true;
    model_list(&config, catalog, ListMode::Recheck).await
}

async fn model_list(
    config: &Config,
    catalog: &crate::providers::Catalog,
    mode: ListMode,
) -> Result<Value> {
    let (mut done, _) = catalog.flight(config, mode);
    let landed = done
        .wait_for(Option::is_some)
        .await
        .ok()
        .and_then(|landed| landed.clone());
    match landed.as_deref() {
        Some(Ok(models)) => {
            // A shared listing can span a settings edit. Apply overrides to
            // this caller's copy, not the result shared by both callers.
            let mut list = models.clone();
            for model in list["models"].as_array_mut().into_iter().flatten() {
                if let Some((provider, id)) = model["id"]
                    .as_str()
                    .and_then(|id| crate::provider::split(&config.providers, id))
                {
                    // Older pickers show only fast choices and don't explain the cost
                    // of other models. Keep their flag narrow in mixed-version sessions.
                    let offered =
                        crate::next_message::offered(config, &catalog.accounts, provider, id);
                    let recommended = offered && crate::next_message::fast_model(id);
                    model["nextMessage"] = recommended.into();
                    if offered && !recommended {
                        model["nextMessageCompatible"] = true.into();
                    }
                }
                if model.get("defaultContextWindow").is_some()
                    && let Some(id) = model["id"].as_str()
                    && config.configured_model(id).is_some()
                    && let Some(row) = model.as_object_mut()
                {
                    row.remove("defaultContextWindow");
                }
            }
            Ok(list)
        }
        Some(Err(error)) => Err(anyhow::anyhow!("{error}")),
        None => anyhow::bail!("the model listing stopped before it answered"),
    }
}

/// One listing of every provider, run as a catalog's flight (`models`).
pub(crate) async fn list_models(
    config: &Config,
    catalog: &crate::providers::Catalog,
    mode: ListMode,
) -> Result<Value> {
    list_models_within(config, catalog, mode, crate::providers::LISTING_TIMEOUT).await
}

/// Lists every configured provider within a single `budget`, attempting at most
/// one shared recovery refresh per unique `RequiresReauth` account (automatic
/// on non-fresh listings, explicit on `fresh` listings) in parallel with
/// healthy providers so a stalled token endpoint never delays unrelated
/// providers or exceeds the linked-host deadline.
pub(crate) async fn list_models_within(
    config: &Config,
    catalog: &crate::providers::Catalog,
    mode: ListMode,
    budget: std::time::Duration,
) -> Result<Value> {
    list_models_until(
        config,
        catalog,
        mode,
        crate::providers::Deadline::At(tokio::time::Instant::now() + budget),
    )
    .await
}

pub(crate) async fn list_models_until(
    config: &Config,
    catalog: &crate::providers::Catalog,
    mode: ListMode,
    deadline: crate::providers::Deadline,
) -> Result<Value> {
    use futures_util::FutureExt;

    let recoveries: std::collections::HashMap<
        String,
        futures_util::future::Shared<futures_util::future::BoxFuture<'_, ()>>,
    > = {
        let unique: std::collections::BTreeSet<&str> = config
            .providers
            .iter()
            .filter_map(|provider| provider.account())
            .collect();
        unique
            .into_iter()
            .filter(|_| mode != ListMode::Recheck)
            .filter_map(|name| {
                let account = catalog.accounts.get(name)?;
                (account.readiness() == crate::providers::Readiness::RequiresReauth).then(|| {
                    let recovery_deadline = deadline.clone();
                    let fut = async move {
                        let _ = recovery_deadline
                            .run(account.try_recover(mode == ListMode::Fresh))
                            .await;
                    }
                    .boxed()
                    .shared();
                    (name.to_owned(), fut)
                })
            })
            .collect()
    };

    let leads = crate::provider::group_leads(&config.providers);
    // The group a provider reads as: its lead's id and name.
    let group_of = |provider: &crate::provider::Provider| {
        let lead = leads.get(provider.id.as_str()).copied();
        let (id, name) = lead.map_or((&provider.id, provider.display_name()), |lead| {
            (&lead.id, lead.display_name())
        });
        (id.clone(), name.to_owned())
    };

    enum Outcome {
        Unavailable(String),
        Listed(Result<Vec<river_pilot_harness::ModelEntry>>),
    }

    let published = if matches!(mode, ListMode::Picker | ListMode::Cached) && recoveries.is_empty()
    {
        catalog.warm_picker(config, mode)
    } else {
        None
    };
    let warm = published.is_some();
    let sign_ins = catalog.sign_ins(config);
    let results = futures_util::future::join_all(config.providers.iter().map(|provider| {
        let recovery = provider
            .account()
            .and_then(|name| recoveries.get(name))
            .cloned();
        let listing_deadline = deadline.clone();
        async move {
            if let Some(recovery) = recovery {
                recovery.await;
            }
            if catalog.accounts.signed_out(provider) {
                let reason = catalog
                    .accounts
                    .require_ready(provider)
                    .err()
                    .map(|error| format!("{error:#}"));
                return (provider, reason.map(Outcome::Unavailable));
            }
            if warm {
                return (provider, None);
            }
            let listing = catalog
                .models_until(provider, mode, &listing_deadline)
                .await;
            (provider, Some(Outcome::Listed(listing)))
        }
    }))
    .await;

    let mut unavailable = Vec::new();
    let mut models = published.unwrap_or_default();
    let mut errors = Vec::new();
    for (provider, outcome) in results {
        let Some(outcome) = outcome else {
            continue;
        };
        let (group, group_name) = group_of(provider);
        let listing = match outcome {
            Outcome::Unavailable(reason) => {
                // A provider whose account is not signed in offers no models, and is
                // no failure: Settings shows its sign-in, and the model list says so
                // (`unavailable`).
                unavailable.push(json!({
                    "provider": provider.id,
                    "providerName": provider.display_name(),
                    "group": group,
                    "groupName": group_name,
                    "reason": reason,
                }));
                continue;
            }
            Outcome::Listed(listing) => listing,
        };
        let entries = match listing {
            Ok(entries) => entries,
            Err(error) => {
                errors.push(json!({
                    "endpoint": provider.id,
                    "provider": provider.id,
                    "providerName": provider.display_name(),
                    "group": group,
                    "groupName": group_name,
                    "error": without_key(provider, format!("{error:#}")),
                }));
                continue;
            }
        };
        for entry in chat_entries(provider, &entries) {
            let dialect = provider.dialect_for(&entry.id, entry.owned_by.as_deref());
            let mut model = json!({
                "id": format!("{}/{}", provider.id, entry.id),
                "model": entry.id,
                "provider": provider.id,
                "providerName": provider.display_name(),
                "group": group,
                "groupName": group_name,
                "endpoint": provider.id,
                "api": provider.api,
                "owner": entry.owned_by,
                "efforts": dialect.efforts,
            });
            if let Some(offer) = &entry.offer {
                model["offer"] = json!(offer);
            }
            if dialect.open_router {
                if dialect.efforts.is_empty() {
                    model["efforts"] = json!(entry.chat.efforts);
                }
                if let Some(length) = entry.chat.context_length {
                    // A single default is never persisted as a tier choice.
                    model["defaultContextWindow"] = json!(length);
                }
                if let Some(images) = entry.chat.images {
                    model["images"] = json!(images);
                }
                if let Some(tools) = entry.chat.tools {
                    model["tools"] = json!(tools);
                }
            }
            models.push(model);
        }
    }
    models.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    models.dedup_by(|a, b| a["id"] == b["id"]);
    for model in &models {
        if let Some(id) = model["id"].as_str() {
            crate::providers::log_model_windows(config, id);
        }
    }
    let failed: Vec<&str> = errors
        .iter()
        .filter_map(|error| error["provider"].as_str())
        .collect();
    // Listed across a change of account, it is no one's to keep.
    if !warm && !config.supposed && catalog.sign_ins(config) == sign_ins {
        catalog.relist(config, &models, &failed).await;
    }
    let providers: Vec<&str> = config
        .providers
        .iter()
        .map(|provider| provider.id.as_str())
        .collect();
    Ok(json!({
        "models": models,
        "errors": errors,
        "unavailable": unavailable,
        "providers": providers,
    }))
}

/// The entries of `provider`'s listing the model picker offers, each id
/// once: the one rule both the model list (`models`) and Settings' check
/// of a provider (`check_provider`) count by, so the two say the same
/// number. A model the provider's data names is always offered; a family
/// that cannot chat is not, and a dated snapshot is hidden only when the
/// model it pins is listed too.
fn chat_entries<'a>(
    provider: &'a crate::provider::Provider,
    entries: &'a [river_pilot_harness::responses::ModelEntry],
) -> impl Iterator<Item = &'a river_pilot_harness::responses::ModelEntry> {
    let ids: HashSet<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
    let mut offered = HashSet::new();
    entries.iter().filter(move |entry| {
        (provider.models.fixed.contains(&entry.id)
            || !(excluded_family(&entry.id)
                || dated_alias(&entry.id).is_some_and(|alias| ids.contains(alias))))
            && offered.insert(entry.id.as_str())
    })
}

/// Whether `actor` may check a provider (`check_provider`): one that may
/// save providers, as `Action::SetConfig` does, for a check sends a key to
/// the address its caller names.
pub fn may_check_provider(actor: &crate::action::Actor) -> bool {
    crate::action::permitted(
        actor,
        &crate::action::Action::SetConfig {
            patch: json!({"providers": []}),
        },
    )
}

/// `text` with `provider`'s key in it, should a server have echoed it in a
/// refusal, replaced: what a listing failed with is shown and kept, the key
/// never.
fn without_key(provider: &crate::provider::Provider, text: String) -> String {
    let key = provider.credential.key().ok().flatten();
    let mut reps: Vec<(&str, &str)> = key
        .as_deref()
        .into_iter()
        .map(|s| (s.trim(), "[key]"))
        .chain(provider.headers.iter().map(|(_, v)| (v.trim(), "[header]")))
        .filter(|(s, _)| !s.is_empty())
        .collect();
    if reps.is_empty() {
        return text;
    }
    reps.sort_unstable_by_key(|(v, _)| std::cmp::Reverse(v.len()));
    let split = ["models: HTTP ", "Interactions models: HTTP "]
        .into_iter()
        .find_map(|p| text.strip_prefix(p)?.find(": ").map(|i| p.len() + i + 2))
        .unwrap_or(0);
    let (mut out, mut tail) = (text[..split].to_owned(), &text[split..]);
    while !tail.is_empty() {
        if let Some((n, label)) = reps.iter().find(|(n, _)| tail.starts_with(n)) {
            out.push_str(label);
            tail = &tail[n.len()..];
        } else {
            let ch = tail.chars().next().unwrap();
            out.push(ch);
            tail = &tail[ch.len_utf8()..];
        }
    }
    out
}

/// Settings' check of a provider before it is added (`check_provider`):
/// the models `provider`, a provider as a client sends one, offers the
/// model picker, listed now (`{"models": [ids]}`), or why it could not be
/// listed (`{"error": text}`). A stored key reads as `token` to clients, so
/// such a provider is checked with the key saved under its id. Nothing is
/// saved, though a listing that answers serves the provider once it is.
pub async fn check_provider(
    config: &Config,
    catalog: &crate::providers::Catalog,
    mut provider: Value,
) -> Result<Value> {
    let object = provider
        .as_object_mut()
        .context("check_provider takes a provider")?;
    // Clients see `tokenId`/`headersId` beside stored secrets; a provider has no such fields.
    object.remove("tokenId");
    object.remove("headersId");
    if object.get("credential").and_then(Value::as_str) == Some("token") {
        let id = object.get("id").and_then(Value::as_str).unwrap_or_default();
        let Some(saved) = config.providers.iter().find(|saved| saved.id == id) else {
            return Ok(json!({"error": format!("No key is stored for {id:?}")}));
        };
        object.insert("credential".into(), saved.credential.to_string().into());
    }
    let mut provider: crate::provider::Provider =
        serde_json::from_value(provider).context("check_provider takes a provider")?;
    if provider.is_custom()
        && let Some(saved) = config
            .providers
            .iter()
            .find(|saved| saved.id == provider.id)
        && saved.is_custom()
        && !saved.headers.is_empty()
        && crate::provider::same_origin(&saved.base_url, &provider.base_url)
        && crate::provider::same_models_url(saved, &provider)
    {
        provider.headers = saved.headers.clone();
    }
    if let Err(error) = provider.validate() {
        return Ok(json!({"error": without_key(&provider, format!("{error:#}"))}));
    }
    // Nothing here logs: what the check failed with goes back to its
    // caller, the key taken out.
    Ok(match catalog.models(&provider, true).await {
        Ok(entries) => json!({
            "models": chat_entries(&provider, &entries)
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
        }),
        Err(error) => json!({"error": without_key(&provider, format!("{error:#}"))}),
    })
}

/// The model a dated snapshot pins, `None` for an id with no date suffix.
fn dated_alias(id: &str) -> Option<&str> {
    if !is_dated_snapshot(id) {
        return None;
    }
    let (alias, suffix) = id.rsplit_once('-')?;
    if suffix.len() == 8 {
        return Some(alias);
    }
    id.get(..id.len() - 11)
}

/// Whether a listed model is one to chat with: not of a family that only
/// embeds, transcribes, speaks, draws or moderates, not a dated snapshot,
/// and not an opaque deployment handle (`is_deployment_handle`).
pub fn is_chat_model(id: &str) -> bool {
    !excluded_family(id) && !is_dated_snapshot(id) && !is_deployment_handle(id)
}

/// Whether a listed id is a server's handle for a deployment rather than a
/// model's name: its first segment a short lowercase prefix and a run of at
/// least eight hex digits, letters and digits both (`dep-6b6b20bd998f`,
/// `ep-e951a2c4/model`). A listing may name one beside the model it serves.
pub fn is_deployment_handle(id: &str) -> bool {
    let first = id.split('/').next().unwrap_or_default();
    let Some((prefix, run)) = first.split_once('-') else {
        return false;
    };
    (1..=4).contains(&prefix.len())
        && prefix.bytes().all(|byte| byte.is_ascii_lowercase())
        && run.len() >= 8
        && run
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && run.bytes().any(|byte| byte.is_ascii_digit())
        && run.bytes().any(|byte| (b'a'..=b'f').contains(&byte))
}

/// Whether a model is of a family that only embeds, transcribes, speaks,
/// draws, makes music or video, or moderates: one that cannot answer a
/// text turn. Lyria makes music and Nano Banana draws. Gemini Omni is made
/// for video and takes neither system instructions nor function calls,
/// which every turn sends.
pub(crate) fn excluded_family(id: &str) -> bool {
    const EXCLUDED_FAMILIES: [&str; 15] = [
        "audio",
        "babbage",
        "dall-e",
        "davinci",
        "embedding",
        "gemini-omni",
        "image",
        "lyria",
        "moderation",
        "nano-banana",
        "realtime",
        "transcribe",
        "tts",
        "whisper",
        "search",
    ];
    EXCLUDED_FAMILIES.iter().any(|family| id.contains(family))
}

/// `gpt-5.5-2026-04-23` and `claude-haiku-4-5-20251001` are pinned snapshots of
/// a model the list already names; the picker hides them.
pub fn is_dated_snapshot(id: &str) -> bool {
    let Some((_, suffix)) = id.rsplit_once('-') else {
        return false;
    };
    if suffix.len() == 8 && suffix.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let bytes = id.as_bytes();
    bytes.len() > 11
        && bytes[bytes.len() - 11] == b'-'
        && id[bytes.len() - 10..]
            .chars()
            .enumerate()
            .all(|(index, c)| {
                if index == 4 || index == 7 {
                    c == '-'
                } else {
                    c.is_ascii_digit()
                }
            })
}

/// Timing and lock-hold summary returned by [`backfill_online_indexes`].
#[derive(Clone, Debug, Default)]
pub struct OnlineBackfillReport {
    pub log_latest_chunks: u64,
    pub log_latest_elapsed: std::time::Duration,
    pub log_latest_max_lock_hold: std::time::Duration,
    pub log_tbl_entries_chunks: u64,
    pub log_tbl_entries_elapsed: std::time::Duration,
    pub log_tbl_entries_max_lock_hold: std::time::Duration,
    pub latest_items_chunks: u64,
    pub latest_items_elapsed: std::time::Duration,
    pub latest_items_max_lock_hold: std::time::Duration,
    pub unread_items_chunks: u64,
    pub unread_items_elapsed: std::time::Duration,
    pub unread_items_max_lock_hold: std::time::Duration,
    pub thread_stats_chunks: u64,
    pub thread_stats_elapsed: std::time::Duration,
    pub thread_stats_max_lock_hold: std::time::Duration,
}

fn is_shutdown_interrupt(error: &anyhow::Error, core: &Core) -> bool {
    core.state.agent.shutting_down()
        && error
            .chain()
            .find_map(|cause| cause.downcast_ref::<rusqlite::Error>())
            .and_then(rusqlite::Error::sqlite_error_code)
            == Some(rusqlite::ErrorCode::OperationInterrupted)
}

/// Repairs up to `max_iterations` dirty `thread_latest_items` rows by scanning
/// `items_thread_seq` on the read-only `state.archive` connection (off
/// `store.lock()` and interrupted at shutdown via `end_reads_at_shutdown`) and
/// committing each replacement with an ABA-safe `(dirty, rev)` CAS under
/// `store.lock_fair`.
pub(crate) async fn repair_dirty_latest_items(
    core: &Core,
    max_iterations: usize,
) -> Result<(u64, std::time::Duration)> {
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(5);
    let mut chunks = 0_u64;
    let mut max_lock_hold = std::time::Duration::ZERO;
    for _ in 0..max_iterations {
        if core.state.agent.shutting_down() {
            break;
        }
        let worker = core.clone();
        let outcome =
            tokio::task::spawn_blocking(move || -> Result<Option<std::time::Duration>> {
                let repair = {
                    let archive = worker.state.archive.lock();
                    crate::records::read_dirty_latest_item(&archive.conn)?
                };
                let Some(repair) = repair else {
                    return Ok(None);
                };
                let mut lock_hold = std::time::Duration::ZERO;
                worker.state.store.lock_fair(|store| {
                    let held = std::time::Instant::now();
                    let res = crate::records::apply_dirty_latest_item(&mut store.conn, &repair);
                    lock_hold = held.elapsed();
                    res
                })?;
                Ok(Some(lock_hold))
            })
            .await
            .context("Joining online latest-items dirty repair")?;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) if is_shutdown_interrupt(&error, core) => break,
            Err(error) => return Err(error),
        };
        let Some(lock_hold) = outcome else {
            break;
        };
        chunks += 1;
        max_lock_hold = max_lock_hold.max(lock_hold);
        tokio::time::sleep(PAUSE).await;
    }
    Ok((chunks, max_lock_hold))
}

/// Runs one-time online backfills (`log_latest_backfill`,
/// `log_tbl_entries_backfill`, `thread_latest_items_backfill` + dirty repair, `thread_unread_items_backfill`,
/// and `thread_stats_backfill`)
/// after the store is already serving. Heavy reads for `log` and `items` run on
/// the read-only `state.archive` connection off `store.lock()`, and only tiny
/// aggregated deltas commit under `store.lock_fair` with polite pauses between
/// batches. Exits promptly when the daemon begins shutting down.
pub async fn backfill_online_indexes(core: &Core) -> Result<OnlineBackfillReport> {
    const LOG_BATCH: usize = 50_000;
    const ITEMS_BATCH: usize = 4_000;
    const ITEMS_BYTE_BUDGET: usize = 16 * 1024 * 1024;
    const STATS_BATCH: usize = 1_000;
    const READ_BUDGET: std::time::Duration = std::time::Duration::from_millis(60);
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(5);
    const STATS_PAUSE: std::time::Duration = std::time::Duration::from_millis(25);
    const MAX_DIRTY_REPAIRS_PER_PASS: usize = 64;

    let mut report = OnlineBackfillReport::default();

    // Capture upper bounds once on the read-only connection so continuous live
    // writes (already captured by triggers) cannot keep forward scans running.
    let (log_target, items_target) = {
        let worker = core.clone();
        let bounds = tokio::task::spawn_blocking(move || -> Result<(i64, i64)> {
            let archive = worker.state.archive.lock();
            let log_max: i64 =
                archive
                    .conn
                    .query_row("SELECT coalesce(max(seq), 0) FROM log", [], |row| {
                        row.get(0)
                    })?;
            let items_max: i64 =
                archive
                    .conn
                    .query_row("SELECT coalesce(max(rowid), 0) FROM items", [], |row| {
                        row.get(0)
                    })?;
            Ok((log_max, items_max))
        })
        .await
        .context("Joining online backfill target bounds")?;
        match bounds {
            Ok(bounds) => bounds,
            Err(error) if is_shutdown_interrupt(&error, core) => return Ok(report),
            Err(error) => return Err(error),
        }
    };

    // 1. Backfill `log_threads_latest` and `log_items_latest`.
    let log_started = std::time::Instant::now();
    while !core.state.agent.shutting_down() {
        let worker = core.clone();
        let outcome =
            tokio::task::spawn_blocking(move || -> Result<Option<(bool, std::time::Duration)>> {
                let chunk = {
                    let archive = worker.state.archive.lock();
                    crate::log::read_latest_backfill_chunk(
                        &archive.conn,
                        Some(log_target),
                        LOG_BATCH,
                        READ_BUDGET,
                    )?
                };
                let Some(chunk) = chunk else {
                    return Ok(None);
                };
                let mut lock_hold = std::time::Duration::ZERO;
                let done = worker.state.store.lock_fair(|store| {
                    let held = std::time::Instant::now();
                    let res = crate::log::apply_latest_backfill_chunk(&mut store.conn, &chunk);
                    lock_hold = held.elapsed();
                    res
                })?;
                Ok(Some((done, lock_hold)))
            })
            .await
            .context("Joining online log-latest backfill")?;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) if is_shutdown_interrupt(&error, core) => return Ok(report),
            Err(error) => return Err(error),
        };
        let Some((done, lock_hold)) = outcome else {
            break;
        };
        report.log_latest_chunks += 1;
        report.log_latest_max_lock_hold = report.log_latest_max_lock_hold.max(lock_hold);
        if done {
            break;
        }
        tokio::time::sleep(PAUSE).await;
    }
    if report.log_latest_chunks > 0 && !core.state.agent.shutting_down() {
        report.log_latest_elapsed = log_started.elapsed();
        info!(
            chunks = report.log_latest_chunks,
            elapsed_ms = report.log_latest_elapsed.as_millis(),
            max_lock_ms = report.log_latest_max_lock_hold.as_millis(),
            "completed online log-latest backfill"
        );
    }

    // 1b. Backfill `log_tbl_entries`.
    let tbl_entries_started = std::time::Instant::now();
    while !core.state.agent.shutting_down() {
        let worker = core.clone();
        let outcome =
            tokio::task::spawn_blocking(move || -> Result<Option<(bool, std::time::Duration)>> {
                let chunk = {
                    let archive = worker.state.archive.lock();
                    crate::log::read_tbl_entries_backfill_chunk(
                        &archive.conn,
                        Some(log_target),
                        LOG_BATCH,
                        READ_BUDGET,
                    )?
                };
                let Some(chunk) = chunk else {
                    return Ok(None);
                };
                let mut lock_hold = std::time::Duration::ZERO;
                let done = worker.state.store.lock_fair(|store| {
                    let held = std::time::Instant::now();
                    let res = crate::log::apply_tbl_entries_backfill_chunk(&mut store.conn, &chunk);
                    lock_hold = held.elapsed();
                    res
                })?;
                Ok(Some((done, lock_hold)))
            })
            .await
            .context("Joining online log_tbl_entries backfill")?;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) if is_shutdown_interrupt(&error, core) => return Ok(report),
            Err(error) => return Err(error),
        };
        let Some((done, lock_hold)) = outcome else {
            break;
        };
        report.log_tbl_entries_chunks += 1;
        report.log_tbl_entries_max_lock_hold = report.log_tbl_entries_max_lock_hold.max(lock_hold);
        if done {
            break;
        }
        tokio::time::sleep(PAUSE).await;
    }
    if report.log_tbl_entries_chunks > 0 && !core.state.agent.shutting_down() {
        report.log_tbl_entries_elapsed = tbl_entries_started.elapsed();
        info!(
            chunks = report.log_tbl_entries_chunks,
            elapsed_ms = report.log_tbl_entries_elapsed.as_millis(),
            max_lock_ms = report.log_tbl_entries_max_lock_hold.as_millis(),
            "completed online log_tbl_entries backfill"
        );
    }

    // 2. Backfill `thread_latest_items` and repair any dirty rows.
    let items_started = std::time::Instant::now();
    while !core.state.agent.shutting_down() {
        let worker = core.clone();
        let outcome =
            tokio::task::spawn_blocking(move || -> Result<Option<(bool, std::time::Duration)>> {
                let chunk = {
                    let archive = worker.state.archive.lock();
                    crate::records::read_latest_items_backfill_chunk(
                        &archive.conn,
                        Some(items_target),
                        ITEMS_BATCH,
                        ITEMS_BYTE_BUDGET,
                        READ_BUDGET,
                    )?
                };
                let Some(chunk) = chunk else {
                    return Ok(None);
                };
                let mut lock_hold = std::time::Duration::ZERO;
                let done = worker.state.store.lock_fair(|store| {
                    let held = std::time::Instant::now();
                    let res =
                        crate::records::apply_latest_items_backfill_chunk(&mut store.conn, &chunk);
                    lock_hold = held.elapsed();
                    res
                })?;
                Ok(Some((done, lock_hold)))
            })
            .await
            .context("Joining online latest-items backfill")?;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) if is_shutdown_interrupt(&error, core) => return Ok(report),
            Err(error) => return Err(error),
        };
        let Some((done, lock_hold)) = outcome else {
            break;
        };
        report.latest_items_chunks += 1;
        report.latest_items_max_lock_hold = report.latest_items_max_lock_hold.max(lock_hold);
        if done {
            break;
        }
        tokio::time::sleep(PAUSE).await;
    }
    let (dirty_chunks, dirty_max_lock) =
        repair_dirty_latest_items(core, MAX_DIRTY_REPAIRS_PER_PASS).await?;
    report.latest_items_chunks += dirty_chunks;
    report.latest_items_max_lock_hold = report.latest_items_max_lock_hold.max(dirty_max_lock);
    if report.latest_items_chunks > 0 && !core.state.agent.shutting_down() {
        report.latest_items_elapsed = items_started.elapsed();
        info!(
            chunks = report.latest_items_chunks,
            elapsed_ms = report.latest_items_elapsed.as_millis(),
            max_lock_ms = report.latest_items_max_lock_hold.as_millis(),
            "completed online latest-items backfill"
        );
    }

    // 2b. Backfill `thread_unread_items` so `mark_read` never scans `items_thread_seq`.
    let unread_started = std::time::Instant::now();
    while !core.state.agent.shutting_down() {
        let worker = core.clone();
        let outcome =
            tokio::task::spawn_blocking(move || -> Result<Option<(bool, std::time::Duration)>> {
                let chunk = {
                    let archive = worker.state.archive.lock();
                    crate::store::read_unread_items_backfill_chunk(
                        &archive.conn,
                        Some(items_target),
                        ITEMS_BATCH,
                        ITEMS_BYTE_BUDGET,
                        READ_BUDGET,
                    )?
                };
                let Some(chunk) = chunk else {
                    return Ok(None);
                };
                let mut lock_hold = std::time::Duration::ZERO;
                let done = worker.state.store.lock_fair(|store| {
                    let held = std::time::Instant::now();
                    let res =
                        crate::store::apply_unread_items_backfill_chunk(&mut store.conn, &chunk);
                    lock_hold = held.elapsed();
                    res
                })?;
                Ok(Some((done, lock_hold)))
            })
            .await
            .context("Joining online unread-items backfill")?;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) if is_shutdown_interrupt(&error, core) => return Ok(report),
            Err(error) => return Err(error),
        };
        let Some((done, lock_hold)) = outcome else {
            break;
        };
        report.unread_items_chunks += 1;
        report.unread_items_max_lock_hold = report.unread_items_max_lock_hold.max(lock_hold);
        if done {
            break;
        }
        tokio::time::sleep(PAUSE).await;
    }
    if report.unread_items_chunks > 0 && !core.state.agent.shutting_down() {
        report.unread_items_elapsed = unread_started.elapsed();
        info!(
            chunks = report.unread_items_chunks,
            elapsed_ms = report.unread_items_elapsed.as_millis(),
            max_lock_ms = report.unread_items_max_lock_hold.as_millis(),
            "completed online unread-items backfill"
        );
    }

    // 3. Drive `thread_stats_backfill` (already chunk-bounded in `records.rs`)
    // so multi-GB upgrades finish promptly instead of waiting on 60s `record_ran` ticks.
    let stats_started = std::time::Instant::now();
    while !core.state.agent.shutting_down() {
        let worker = core.clone();
        let outcome =
            tokio::task::spawn_blocking(move || -> Result<Option<(bool, std::time::Duration)>> {
                let needs_work = {
                    let archive = worker.state.archive.lock();
                    let global_done: bool =
                        rusqlite::OptionalExtension::optional(archive.conn.query_row(
                            "SELECT done FROM maintenance WHERE task=?1",
                            [crate::records::THREAD_STATS_BACKFILL],
                            |row| row.get(0),
                        ))?
                        .unwrap_or(false);
                    let has_dirty: bool = archive.conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM thread_stats WHERE dirty=1)",
                        [],
                        |row| row.get(0),
                    )?;
                    !global_done || has_dirty
                };
                if !needs_work {
                    return Ok(None);
                }
                let mut lock_hold = std::time::Duration::ZERO;
                let done = worker.state.store.lock_fair(|store| {
                    let held = std::time::Instant::now();
                    let res = store.maintain_thread_stats(STATS_BATCH);
                    lock_hold = held.elapsed();
                    res
                })?;
                Ok(Some((done, lock_hold)))
            })
            .await
            .context("Joining online thread-stats backfill")?;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) if is_shutdown_interrupt(&error, core) => return Ok(report),
            Err(error) => return Err(error),
        };
        let Some((done, lock_hold)) = outcome else {
            break;
        };
        report.thread_stats_chunks += 1;
        report.thread_stats_max_lock_hold = report.thread_stats_max_lock_hold.max(lock_hold);
        if done {
            break;
        }
        tokio::time::sleep(STATS_PAUSE).await;
    }
    if report.thread_stats_chunks > 0 && !core.state.agent.shutting_down() {
        report.thread_stats_elapsed = stats_started.elapsed();
        info!(
            chunks = report.thread_stats_chunks,
            elapsed_ms = report.thread_stats_elapsed.as_millis(),
            max_lock_ms = report.thread_stats_max_lock_hold.as_millis(),
            "completed online thread-stats backfill"
        );
    }

    Ok(report)
}

/// Flushes any pending in-memory no-trace locks before running an archive
/// sweep. Clones the pending set into a local `Vec` first so the mutex guard
/// is dropped before `ensure_no_trace_persisted` reacquires it.
pub(crate) fn sweep_archives(core: &Core) -> Result<Vec<String>> {
    let pending: Vec<String> = core
        .state
        .pending_no_trace_persist
        .lock()
        .iter()
        .cloned()
        .collect();
    for tid in pending {
        crate::fork::ensure_no_trace_persisted(core, &tid)?;
    }
    crate::records::archive_changed_shared(&core.state.archiver, &|| {
        core.state.agent.shutting_down()
    })
}

/// Gives earlier user items their `message`, a window of rows at a time,
/// so the store lock is never held long.
async fn backfill_messages(core: &Core) -> Result<()> {
    const WINDOW: i64 = 2_000;
    let Some((mut after, last)) = core.state.store.lock().message_backlog()? else {
        return Ok(());
    };
    let started = std::time::Instant::now();
    let mut filled = 0;
    loop {
        let through = (after + WINDOW).min(last);
        let worker = core.clone();
        filled += tokio::task::spawn_blocking(move || {
            worker
                .state
                .store
                .lock()
                .backfill_messages(after, through, through >= last)
        })
        .await
        .context("Joining the message backfill")?
        .with_context(|| format!("Typing messages in items ({after}, {through}]"))?;
        if through >= last {
            break;
        }
        after = through;
    }
    info!(filled, last, elapsed = ?started.elapsed(), "gave earlier transcript messages their type");
    Ok(())
}

/// How often the change log's head is dated and its old entries dropped.
const LOG_PRUNE_EVERY: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Dates the change log's head, then drops the entries older than
/// `log::KEEP`, a batch a hold of the store lock with a pause between. A
/// batch of 500 held the lock a median 1 ms on a log of 6.5 M entries
/// written by a few threads at a time, and 3.4 ms on one spread evenly
/// over 1,800 threads (`log_tests::pruning_a_large_log`).
async fn prune_log(core: &Core) -> Result<()> {
    const BATCH: i64 = 500;
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(20);
    let now = chrono::Utc::now().timestamp();
    let started = std::time::Instant::now();
    let mut dropped = 0;
    loop {
        let worker = core.clone();
        let batch = tokio::task::spawn_blocking(move || {
            worker.state.store.lock_fair(|store| {
                crate::log::mark(&store.conn, now)?;
                crate::log::prune(&store.conn, now, BATCH)
            })
        })
        .await
        .context("Joining a change log prune")??;
        if batch == 0 {
            break;
        }
        dropped += batch;
        tokio::time::sleep(PAUSE).await;
    }
    if dropped > 0 {
        debug!(
            dropped,
            ms = started.elapsed().as_millis(),
            "pruned the change log"
        );
    }
    Ok(())
}

async fn prune_streamed_snapshots(core: &Core) -> Result<()> {
    const WINDOW: i64 = 5_000;
    const BATCH_BYTES: i64 = 4 << 20;
    let Some((mut after, last)) = core.state.store.lock().streamed_snapshot_backlog()? else {
        return Ok(());
    };
    let started = std::time::Instant::now();
    let mut pruned = 0;
    while after < last {
        let through = (after + WINDOW).min(last);
        let worker = core.clone();
        pruned += tokio::task::spawn_blocking(move || -> Result<usize> {
            let state = &worker.state;
            let stale = state.archive.lock().streamed_snapshots(after, through)?;
            let mut deleted = 0;
            let mut batch = Vec::new();
            let mut bytes = 0;
            for (index, (seq, size)) in stale.iter().enumerate() {
                batch.push(*seq);
                bytes += size;
                if bytes >= BATCH_BYTES || index + 1 == stale.len() {
                    deleted += state.store.lock().delete_events(&batch)?;
                    batch.clear();
                    bytes = 0;
                }
            }
            state
                .store
                .lock()
                .record_streamed_snapshot_prune(through, false)?;
            Ok(deleted)
        })
        .await
        .context("Joining streamed snapshot prune")?
        .with_context(|| format!("Pruning streamed snapshots in events ({after}, {through}]"))?;
        debug!(
            through,
            last, pruned, "pruning streamed transcript snapshots"
        );
        after = through;
    }
    core.state
        .store
        .lock()
        .record_streamed_snapshot_prune(last, true)?;
    info!(pruned, last, elapsed = ?started.elapsed(), "pruned streamed transcript snapshots");
    Ok(())
}
