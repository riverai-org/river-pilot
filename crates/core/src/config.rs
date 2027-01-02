#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{
    collections::{BTreeMap, BTreeSet},
    hash::{BuildHasher, RandomState},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use figment::{
    Figment,
    providers::{Env, Serialized},
};
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use serde_json::Value;
use tracing::{debug, error};

use river_pilot_harness::{Auto, Credential, HostedSearch, Policy, SamplingSteer};

use crate::{api_keys::Secrets, app::Core, keybindings::Keybindings, provider::Provider};

/// Gemini's first token often takes 10 s or more, so a 1.5 s grace re-prompts
/// it with placeholders while it would still be thinking about routine calls.
/// A floor on `harness.graceMs` for Gemini models only: a turn waits up to
/// this long for the calls a response dispatched before it calls the model
/// again with "still running" placeholders for those not yet done. The last
/// of those results, Stop, or (`Config::wakes_during_grace`) a message or peer
/// event, even one that arrived while the model was sampling, ends the wait at
/// once.
const GEMINI_GRACE_MS: u64 = 10_000;

/// The same floor for Kimi models, so routine 2–10 s commands finish before
/// the model is called again with placeholders.
const KIMI_GRACE_MS: u64 = 10_000;

/// Whether `model` (bare model id) is a Kimi model.
pub fn is_kimi(model: &str) -> bool {
    model.to_ascii_lowercase().contains("kimi")
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Config {
    /// The legacy `[keys]` table of `config.toml`, read beneath
    /// `keybindings.toml`; sent to clients as the first chord of each
    /// action they know.
    pub keys: BTreeMap<String, String>,
    /// Live shortcut table from `keybindings.toml`, sent to clients but never
    /// read from or written into `config.toml`.
    #[serde(skip_deserializing)]
    pub keybindings: Keybindings,
    pub default_model: String,
    /// A saved choice, not the automatic default older installers wrote.
    #[serde(skip)]
    pub default_model_explicit: bool,
    /// Unchosen legacy bare default stripped in memory when a distribution
    /// module overrides `CORE_DEFAULT_MODEL`, kept so `SavedListing`'s `InUse`
    /// fingerprint stays compatible with a rolled-back pre-change build.
    #[serde(skip)]
    pub legacy_default_model: Option<String>,
    pub default_effort: String,
    pub default_workspace: String,
    pub policy: Policy,
    pub notifications: Notifications,
    pub models: BTreeMap<String, ModelInfo>,
    pub review: Review,
    /// The reviewer's effort from `review-effort.toml`: sent to clients,
    /// never in `config.toml`; older builds ignore the file.
    #[serde(skip_deserializing)]
    pub review_effort: ReviewEffort,
    pub layout: Layout,
    pub editor: Editor,
    /// Chat typography lives in `chat.toml` so older strict config readers
    /// can still load `config.toml` after a rollback.
    #[serde(skip_deserializing)]
    pub chat: Chat,
    /// Chat table layout from `chat-tables.toml`: kept apart from
    /// `chat.toml`, whose readers reject unknown keys, so a rollback still
    /// reads both.
    #[serde(skip_deserializing)]
    pub chat_tables: ChatTables,
    /// Chat text direction from `chat-direction.toml`: kept apart from
    /// `chat.toml` and `config.toml`, whose readers reject unknown keys, so
    /// older builds remain readable after a rollback.
    #[serde(skip_deserializing)]
    pub chat_direction: ChatDirection,
    /// What the window's title bar shows, from `title-bar.toml`: its own
    /// file, so builds that reject unknown keys in `config.toml` still read
    /// the rest after a rollback.
    #[serde(skip_deserializing)]
    pub title_bar: TitleBar,
    /// Sidebar list preferences, from `sidebar.toml`: its own file, so builds
    /// that reject unknown keys in `config.toml` still read the rest after a
    /// rollback.
    #[serde(skip_deserializing)]
    pub sidebar: Sidebar,
    /// Optional sidebar tabs, from `sidebar-tabs.toml`: apart from
    /// `sidebar.toml`, whose readers reject unknown keys, so a rollback still
    /// reads both.
    #[serde(skip_deserializing)]
    pub sidebar_tabs: SidebarTabs,
    /// Whether persistent threads' replies to events fold into their turn's
    /// work, from `background-replies.toml`: its own file, so builds that
    /// reject unknown keys in `config.toml` still read the rest after a
    /// rollback.
    #[serde(skip_deserializing)]
    pub background_replies: BackgroundReplies,
    /// Where a web link the user opens goes, from `web-links.toml`: its own
    /// file, so builds that reject unknown keys in `config.toml` still read
    /// the rest after a rollback.
    #[serde(skip_deserializing)]
    pub web_links: WebLinks,
    /// Where a pull request link the user opens goes, from `pr-links.toml`:
    /// its own file, so builds that reject unknown keys in `config.toml` or
    /// `web-links.toml` still read the rest after a rollback.
    #[serde(skip_deserializing)]
    pub pr_links: PrLinks,
    /// Brief authoring preferences, from `briefs.toml`: its own file, so
    /// builds that reject unknown keys in `config.toml` still read the rest
    /// after a rollback.
    #[serde(skip_deserializing)]
    pub briefs: Briefs,
    /// Which widgets the window's status bar shows and where, from
    /// `status-bar.toml`: its own file, so builds that reject unknown keys in
    /// `config.toml` still read the rest after a rollback.
    #[serde(skip_deserializing)]
    pub status_bar: StatusBar,
    /// Live host setting from `web-search.toml`, sent to clients but never
    /// read from or written into `config.toml`.
    #[serde(skip_deserializing)]
    pub web_search: WebSearch,
    /// Which web search agents get, from `web-search-mode.toml`: kept apart
    /// from `web-search.toml`, whose readers reject unknown keys, so a
    /// rollback still reads both.
    #[serde(skip_deserializing)]
    pub web_search_mode: WebSearchMode,
    /// Which linked hosts may run commands here, from `host-access.toml`
    /// (`crate::host_exec`): sent to clients, never in `config.toml`, so a
    /// build from before it still reads that file after a rollback.
    #[serde(skip_deserializing)]
    pub host_access: HostAccess,
    /// Core team-sharing settings from `team-sharing.toml` (`crate::team_sharing`):
    /// off by default and stored in its own file so older strict `config.toml`
    /// readers stay rollback-safe.
    #[serde(skip)]
    pub team_sharing: crate::team_sharing::TeamSharingConfig,
    /// Whether this daemon serves a shared team account, from
    /// `shared-daemon.toml`: sent to clients, never in `config.toml`, so a
    /// build from before it still reads that file after a rollback.
    #[serde(skip_deserializing)]
    pub shared_daemon: SharedDaemon,
    /// The model Tab suggestions use, from `next-message.toml`: sent to
    /// clients, never in `config.toml`, so a build from before it still
    /// reads that file after a rollback.
    #[serde(skip_deserializing)]
    pub next_message: NextMessage,
    /// Phones that connect straight to this daemon, from `phones.toml`
    /// (`crate::phones`): sent to clients, never in `config.toml`, so a
    /// build from before it still reads that file after a rollback.
    #[serde(skip_deserializing)]
    pub phones: Phones,
    /// Phones over Iroh: whether they may connect, the relays and lookup
    /// service, and where the endpoint listens, from `connections.toml`
    /// (`crate::phones`, `river_pilot_net::settings`): sent to clients, never in
    /// `config.toml`. A build from before it reads `phones.toml` only.
    /// `None` until the file exists: on a computer that used phones before
    /// it, until the first start migrates `phones.toml`.
    #[serde(skip_deserializing)]
    pub connections: Option<river_pilot_net::settings::Connections>,
    /// While the phones' move from `phones.toml` to `connections.toml`
    /// waits (`phones.toml` there, no `connections.toml` yet), the address
    /// `phones.toml` names, empty for none; absent once phones have moved,
    /// or on a computer that never used `phones.toml`. Sent to clients,
    /// never in `config.toml`. It changes with `connections`, in the same
    /// config event.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub phones_moving: Option<String>,
    /// Whether this computer moved from `phones.toml`: the move (automatic
    /// or `phone_migrate`) wrote its `connections.toml`, and marked it so.
    /// A fresh install never reads as moved, even once an older window's
    /// "off" creates a `phones.toml`. A moved computer started with router
    /// port mapping off. Sent to clients, never in `config.toml`; it changes
    /// with `connections`, in the same config event.
    #[serde(skip_deserializing)]
    pub phones_moved: bool,
    /// Whether the build's own relays are chosen ([`HOSTED_RELAYS`]). Then
    /// `connections` says public relays, and [`crate::hosted_relays::read`] what
    /// that means here. Sent to clients, never in `config.toml`.
    #[serde(skip_deserializing)]
    pub hosted_relays: bool,
    /// Live host setting from `send-after-turn.toml`, sent to clients but
    /// never read from or written into the strict, rollback-compatible
    /// `config.toml` schema.
    #[serde(skip_deserializing)]
    pub send_after_turn: SendAfterTurn,
    /// Opt-in automatic overflow from a free/trace-shared provider to wallet
    /// credits when the source hits `429 quota_exhausted` (`provider-overflow.toml`).
    /// Always `false` by default so users are never silently charged. Sent to
    /// clients, never in `config.toml`; older builds ignore the file.
    #[serde(skip_deserializing)]
    pub auto_overflow_to_wallet: bool,
    /// Opt-in agent memory from `memory.toml` (`crate::memory`), a live
    /// setting like `send_after_turn`: sent to clients, never in
    /// `config.toml`; older builds ignore the file.
    #[serde(skip_deserializing)]
    pub memory: Memory,
    /// What the user lets the memory agent do on its own, from
    /// `memory-agent.toml`: a live setting like `send_after_turn`,
    /// sent to clients, never in `config.toml`, and in a file of its own
    /// so a build from before it reads nothing of it.
    #[serde(skip_deserializing)]
    pub memory_agent: MemoryAgent,
    /// Released clients' Enter-key setting from `composer.toml`, sent to and
    /// saved for them only; this build's composer ignores it. Remove once no
    /// supported client reads `composer.enterAction`.
    #[serde(skip_deserializing)]
    pub composer: Composer,
    pub worktrees: Worktrees,
    /// Merged-worktree cleanup from `worktree-cleanup.toml`
    /// (`crate::worktree_cleanup`): a live setting like `telemetry`, sent
    /// to clients, never in `config.toml`; older builds ignore the file.
    #[serde(skip_deserializing)]
    pub worktree_cleanup: WorktreeCleanup,
    /// Whether River Pilot checks for updates on its own, from `updates.toml`:
    /// sent to clients, never in `config.toml` (`crate::update_setting`).
    #[serde(skip_deserializing)]
    pub updates: Updates,
    /// Startup-only host setting from `worktree.toml`, never sent to clients
    /// or written into the strict, rollback-compatible `config.toml` schema.
    /// An edit applies after a daemon restart: the running daemon keeps the
    /// value it started with (`crate::app::State::worktree_timeout`).
    #[serde(skip)]
    pub worktree_timeout: WorktreeTimeout,
    /// Per-model steering from `steering.toml`, never in the strict,
    /// rollback-compatible `config.toml` schema.
    #[serde(skip)]
    pub steering: Steering,
    /// Compaction overrides from `compaction.toml`, never in the strict,
    /// rollback-compatible `config.toml` schema.
    #[serde(skip)]
    pub compaction: Compaction,
    /// Safety-net tick settings from `ticks.toml`, never in the strict,
    /// rollback-compatible `config.toml` schema.
    #[serde(skip)]
    pub ticks: Ticks,
    #[serde(skip)]
    pub http: Http,
    /// Where the per-thread JSONL archive is written; empty means
    /// `<data dir>/archive`. Point it at a synced folder to back up every
    /// thread as it happens.
    pub archive_directory: String,
    pub update_channel: Option<river_pilot_installer::Channel>,
    /// Where models run, in the order a model id with no provider is looked
    /// up (`crate::provider`).
    pub providers: Vec<Provider>,
    /// The catalog revision this snapshot was applied with. Never persisted.
    #[serde(skip)]
    pub key_generation: u64,
    /// Custom provider IDs skipped due to missing, malformed, or mismatched
    /// `origin` / `modelsOrigin` in `api-keys/provider-headers.toml`.
    #[serde(skip)]
    pub provider_headers_skipped: Vec<String>,
    /// Not the settings in use, but what they would be without an account
    /// (`crate::providers::Catalog::without`), or with one provider alone
    /// (`crate::app::recheck_provider`): what it lists is for its caller
    /// alone. Never persisted.
    #[serde(skip)]
    pub supposed: bool,
    /// Whether `providers` are the file's or the defaults, which the core
    /// settles against the accounts signed in (`crate::provider::settle`).
    #[serde(skip)]
    pub provider_source: crate::provider::Source,
    /// OAuth sign-ins providers use as `session:<account>`, by account
    /// (`crate::oauth`).
    pub sign_ins: BTreeMap<String, crate::oauth::SignInConfig>,
    pub harness: Harness,
    /// `remoteControl` from a build with the relay, which is gone: read so
    /// that build's `config.toml` still loads, otherwise ignored, and never
    /// sent to clients.
    #[serde(rename = "remoteControl", skip_serializing)]
    pub legacy_remote_control: serde::de::IgnoredAny,
    /// The `river-pilot-daemon` this River Pilot drives instead of running its own
    /// core. Empty runs everything in this process.
    /// Hold a `caffeinate -i` assertion while any agent is working.
    pub keep_awake: bool,
    /// Give agents the `style_warp` tool and list the `warp-style` skill.
    /// Applies to each thread's next turn.
    pub warp_styling: bool,
    /// Let interactive HTML previews propose replies to the open thread on
    /// click and list the optional `interactive-page` skill on each thread's
    /// next turn. Off by default.
    pub page_replies: bool,
    /// Experimental Daily (`crate::daily`): the Daily view, the `daily` tool
    /// for every thread, and chat pointers. Off keeps the data.
    pub daily: bool,
    /// The nudge a non-persistent thread gets when it goes idle with an
    /// open task (`nudge.rs`).
    pub nudge: Nudge,
    /// A tiny pigeon flies between threads' sidebar rows when one messages
    /// another. Purely visual; the frontend draws it.
    pub pigeon_post: bool,
    /// Full-text search across threads (`crate::search`).
    pub search: Search,
    /// Enable Code Mode (`exec` QuickJS subprocess + RISC top-level tool surface)
    /// by default for newly created threads (`code-mode.toml`). Sent to clients,
    /// never written into `config.toml`; older strict readers ignore the file.
    #[serde(skip_deserializing)]
    pub code_mode: bool,
}

/// What a message does to a model call that has committed nothing yet when it
/// arrives, per model: `steering.toml`'s `[models]` entries over the built-in
/// ones, resolved like `Config::model_info`. Gemini spends most of a turn in
/// long silent model calls, so a steer preempts them; every other model
/// splices.
#[derive(Clone, Debug)]
pub struct Steering {
    pub(crate) models: BTreeMap<String, SamplingSteer>,
}

impl Default for Steering {
    fn default() -> Self {
        Self {
            models: BTreeMap::from([("gemini-*".to_owned(), SamplingSteer::Preempt)]),
        }
    }
}

impl Steering {
    fn load(config_path: &Path) -> Result<Self> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct File {
            models: BTreeMap<String, SamplingSteer>,
        }
        let file: File = load_side_file(&Self::path(config_path))?;
        let mut steering = Self::default();
        steering.models.extend(file.models);
        Ok(steering)
    }

    fn path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("steering.toml")
    }

    pub fn sampling_steer(&self, model: &str) -> SamplingSteer {
        by_model(&self.models, model).copied().unwrap_or_default()
    }
}

/// Compaction overrides from `compaction.toml`. Keeping the setting outside
/// `config.toml` lets older builds ignore it on rollback instead of rejecting
/// the user's entire configuration.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Compaction {
    /// Caps automatic compaction's trigger token count on persistent threads.
    /// Off by default; `None` or `Some(0)` disables the cap.
    pub persistent_compaction_max_tokens: Option<u64>,
}

impl Compaction {
    fn path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("compaction.toml")
    }

    fn load(config_path: &Path) -> Result<Self> {
        load_side_file(&Self::path(config_path))
    }

    /// Active trigger token cap for persistent threads, or `None` when
    /// disabled (`None` or `Some(0)`).
    pub fn persistent_max_tokens(self) -> Option<u64> {
        self.persistent_compaction_max_tokens.filter(|&max| max > 0)
    }
}

/// Safety-net tick settings from `ticks.toml`. Keeping them outside
/// `config.toml` lets older builds ignore them on rollback instead of
/// rejecting the user's entire configuration.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Ticks {
    /// Longest interval, in minutes, consecutive quiet ticks back off to; 0
    /// turns backoff off. A thread's `Persistence::tick_backoff_max_minutes`
    /// overrides it.
    pub tick_backoff_max_minutes: u64,
    /// What the tick prompt asks after its fixed opening
    /// (`crate::message::TICK_PREFIX`).
    pub tick_prompt: String,
}

impl Default for Ticks {
    fn default() -> Self {
        Self {
            tick_backoff_max_minutes: 8 * 60,
            tick_prompt: crate::message::DEFAULT_TICK_PROMPT.to_owned(),
        }
    }
}

impl Ticks {
    fn path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("ticks.toml")
    }

    fn load(config_path: &Path) -> Result<Self> {
        load_side_file(&Self::path(config_path))
    }
}

/// HTTP transport overrides from `http.toml`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Http {
    pub http1_only: bool,
}

impl Http {
    fn path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("http.toml")
    }
    fn load(config_path: &Path) -> Result<Self> {
        load_side_file(&Self::path(config_path))
    }
}

/// One immutable timeout policy per host process. Keeping the setting outside
/// `config.toml` lets older builds ignore it on rollback instead of rejecting
/// the user's entire configuration.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct WorktreeTimeout {
    #[serde(deserialize_with = "WorktreeTimeout::seconds")]
    timeout_secs: u64,
}

impl Default for WorktreeTimeout {
    fn default() -> Self {
        Self { timeout_secs: 600 }
    }
}

impl WorktreeTimeout {
    fn load(config_path: &Path) -> Result<Self> {
        let path = config_path.with_file_name("worktree.toml");
        let text = match fs_err::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error.into()),
        };
        from_toml(&text, &path)
    }

    fn seconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let seconds = u64::deserialize(deserializer)?;
        if !(1..=86_400).contains(&seconds) {
            return Err(D::Error::custom(
                "timeoutSecs must be between 1 and 86400 seconds",
            ));
        }
        Ok(seconds)
    }

    pub fn command_limit(self) -> Duration {
        Duration::from_secs(self.timeout_secs)
    }

    /// Both slow commands plus ten minutes for the remaining setup work.
    /// The validated one-day bound keeps this deadline representable.
    pub fn setup_wait(self) -> Duration {
        Duration::from_secs(2 * self.timeout_secs + 600)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Nudge {
    /// Minutes an idle thread sits on an open task before the nudge prompt
    /// starts a turn; 0 disables nudging.
    pub after_minutes: f64,
}

impl Default for Nudge {
    fn default() -> Self {
        Self {
            after_minutes: 10.0,
        }
    }
}

impl Nudge {
    pub fn after_secs(&self) -> u64 {
        (self.after_minutes.max(0.0) * 60.0).round() as u64
    }
}

/// The other machines this daemon links to, from `hosts.toml` beside
/// `config.toml`. Each is a daemon this one dials over ssh, replicates,
/// and routes to; the local daemon is implicit. A daemon that cannot dial
/// this one (a VM dialing a laptop) reaches it over the link this one
/// opened.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Hosts {
    /// The `name` of the host new threads are created on; empty for this
    /// machine.
    pub default_host: String,
    pub hosts: Vec<Host>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Host {
    /// An ssh destination running `river-pilot-daemon`: an alias from
    /// `~/.ssh/config` or `user@host`. Also the display name.
    pub name: String,
    /// The folder new threads on this host start in.
    pub workspace: String,
    /// A program and its arguments whose stdio is the session, in place of
    /// ssh; for a second daemon on this machine and for tests.
    pub command: Vec<String>,
    /// A shared daemon's (`shared-daemon.toml`), linked one way: kept in
    /// `shared-hosts.toml` beside `hosts.toml`, never in it, so a build from
    /// before shared hosts, which reads only `hosts.toml`, never dials one
    /// as a trusted host after a rollback.
    #[serde(skip)]
    pub shared: bool,
}

/// Held through every read, and every read, change and write, of
/// `hosts.toml` and `shared-hosts.toml` (`Hosts::load`, `Hosts::update`),
/// so Settings' changes and a host's move to `shared-hosts.toml`
/// (`Hosts::mark_shared`) never write over one another.
pub(crate) static HOSTS_SAVES: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

impl Hosts {
    pub fn file() -> PathBuf {
        directory().join("hosts.toml")
    }

    /// `shared-hosts.toml`, beside `path`, the `hosts.toml` it goes with.
    pub fn shared_file(path: &Path) -> PathBuf {
        path.with_file_name("shared-hosts.toml")
    }

    pub fn load() -> Result<Self> {
        Self::load_at(&Self::file())
    }

    pub(crate) fn load_at(path: &Path) -> Result<Self> {
        let _saves = HOSTS_SAVES.lock();
        Self::load_from(path)
    }

    /// Reads `hosts.toml` and `shared-hosts.toml`, changes them with `edit`,
    /// and writes them back when it says they changed (its first value),
    /// with no other read or change of them in between. Answers `edit`'s
    /// second value.
    pub fn update<R>(edit: impl FnOnce(&mut Self) -> Result<(bool, R)>) -> Result<R> {
        Self::update_at(&Self::file(), edit)
    }

    /// `update`, of the `hosts.toml` at `path`.
    pub fn update_at<R>(
        path: &Path,
        edit: impl FnOnce(&mut Self) -> Result<(bool, R)>,
    ) -> Result<R> {
        let _saves = HOSTS_SAVES.lock();
        let mut hosts = Self::load_from(path)?;
        let (changed, answer) = edit(&mut hosts)?;
        if changed {
            hosts.save_to(path)?;
        }
        Ok(answer)
    }

    /// One of the two files, its hosts marked `shared` or not. A table with
    /// no name, as a hand edit may leave, is no host.
    fn load_single(path: &Path, shared: bool) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs_err::read_to_string(path)?;
        let mut hosts: Self = from_toml(&text, path)?;
        hosts.hosts.retain(|host| !host.name.trim().is_empty());
        for host in &mut hosts.hosts {
            host.shared = shared;
        }
        Ok(hosts)
    }

    /// The hosts of `hosts.toml` at `path` and of `shared-hosts.toml` beside
    /// it, as one list. A host in both is the shared one: a build from
    /// before shared hosts, which reads only `hosts.toml`, may have added it
    /// there again. (A move to `shared-hosts.toml` cut short leaves the host
    /// in neither file, which neither build dials: see `save_to`.) The
    /// default host is `hosts.toml`'s when it names one or is the newer
    /// file, else `shared-hosts.toml`'s: `save_to` writes `hosts.toml`
    /// first, so only an older build's last write of `hosts.toml` leaves it
    /// the newer, and that write's default (this machine, `""`, included)
    /// is taken.
    pub fn load_from(path: &Path) -> Result<Self> {
        let shared_path = Self::shared_file(path);
        let mut personal = Self::load_single(path, false)?;
        let shared = Self::load_single(&shared_path, true)?;
        personal
            .hosts
            .retain(|host| shared.host(&host.name).is_none());
        let personal_newer = path
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .zip(shared_path.metadata().and_then(|meta| meta.modified()).ok())
            .is_some_and(|(personal, shared)| personal > shared);
        let default_host = if !personal.default_host.is_empty() || personal_newer {
            personal.default_host
        } else {
            shared.default_host
        };
        let mut hosts = personal.hosts;
        hosts.extend(shared.hosts);
        let combined = Self {
            default_host,
            hosts,
        };
        combined.validate()?;
        Ok(combined)
    }

    fn validate(&self) -> Result<()> {
        for host in &self.hosts {
            if host.name.is_empty() {
                bail!("a host in {} has no name", Self::file().display());
            }
            if host.command.is_empty() {
                validate_ssh_destination(&host.name)?;
            }
        }
        if !self.default_host.is_empty() && self.host(&self.default_host).is_none() {
            bail!(
                "defaultHost {:?} is not one of the hosts in {}",
                self.default_host,
                Self::file().display()
            );
        }
        Ok(())
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::file())
    }

    /// Writes the personal hosts to `hosts.toml` at `path` and the shared
    /// ones to `shared-hosts.toml` beside it, the default host to the file
    /// of its host, and removes `shared-hosts.toml` when there are none.
    /// `hosts.toml` goes first, without the shared hosts: a write cut short
    /// leaves a host moving to `shared-hosts.toml` in neither file (closed:
    /// no build dials it), never in `hosts.toml`, and `shared-hosts.toml` is
    /// never older than `hosts.toml`.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            fs_err::create_dir_all(parent)?;
        }
        let (shared, personal): (Vec<Host>, Vec<Host>) =
            self.hosts.iter().cloned().partition(|host| host.shared);
        let default_shared = shared.iter().any(|host| host.name == self.default_host);
        let with_default = |hosts: Vec<Host>, here: bool| Self {
            default_host: if here {
                self.default_host.clone()
            } else {
                String::new()
            },
            hosts,
        };
        replace_file(
            path,
            &toml::to_string_pretty(&with_default(personal, !default_shared))?,
        )?;
        let shared_path = Self::shared_file(path);
        if shared.is_empty() {
            match fs_err::remove_file(&shared_path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        } else {
            replace_file(
                &shared_path,
                &toml::to_string_pretty(&with_default(shared, default_shared))?,
            )?;
        }
        Ok(())
    }

    /// Moves host `name` to `shared-hosts.toml`, out of `hosts.toml`, also
    /// out of `hosts.toml` when an older build added it there again. Whether
    /// it changed anything; a host neither file names is left alone. A link
    /// that finds its far end shared calls it (`peers::Sink`).
    pub fn mark_shared(name: &str) -> Result<bool> {
        Self::mark_shared_if(name, || true)
    }

    /// `mark_shared`, guarded by `still_valid` evaluated under `HOSTS_SAVES`
    /// so a retired link cannot re-mark a host after removal and re-addition.
    pub(crate) fn mark_shared_if(name: &str, still_valid: impl FnOnce() -> bool) -> Result<bool> {
        Self::mark_shared_at_if(&Self::file(), name, still_valid)
    }

    /// `mark_shared`, of the `hosts.toml` at `path`.
    pub fn mark_shared_at(path: &Path, name: &str) -> Result<bool> {
        Self::mark_shared_at_if(path, name, || true)
    }

    /// `mark_shared_at`, guarded by `still_valid` evaluated under `HOSTS_SAVES`.
    pub(crate) fn mark_shared_at_if(
        path: &Path,
        name: &str,
        still_valid: impl FnOnce() -> bool,
    ) -> Result<bool> {
        Self::update_at(path, |hosts| {
            if !still_valid() {
                return Ok((false, false));
            }
            let in_personal = Self::load_single(path, false)?.host(name).is_some();
            let Some(host) = hosts.hosts.iter_mut().find(|host| host.name == name) else {
                return Ok((false, false));
            };
            if host.shared && !in_personal {
                return Ok((false, false));
            }
            host.shared = true;
            Ok((true, true))
        })
    }

    pub fn host(&self, name: &str) -> Option<&Host> {
        self.hosts.iter().find(|host| host.name == name)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Worktrees {
    pub branch_prefix: String,
    pub location: WorktreeLocation,
    pub directory: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum WorktreeLocation {
    #[default]
    Adjacent,
    Managed,
    Custom,
}

impl Worktrees {
    pub fn validate(&self) -> Result<()> {
        if self.location == WorktreeLocation::Custom {
            let path = Path::new(self.directory.trim());
            ensure!(
                path.is_absolute(),
                "Choose an absolute parent directory for worktrees"
            );
            ensure!(
                !path.exists() || path.is_dir(),
                "Worktree parent is not a directory: {}",
                path.display()
            );
        } else if self.location == WorktreeLocation::Managed {
            managed_worktree_directory()?;
        }
        Ok(())
    }
}

pub fn managed_worktree_directory() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("RIVER_PILOT_HOME")
        .filter(|path| !path.is_empty())
        .or_else(|| {
            std::env::var_os(crate::instance::INSTANCE_HOME_ENV).filter(|path| !path.is_empty())
        })
    {
        let home = PathBuf::from(home);
        ensure!(
            home.is_absolute(),
            "Worktree data directory must be absolute: {}",
            home.display()
        );
        return Ok(home.join("data/worktrees"));
    }
    let data = match std::env::var_os("XDG_DATA_HOME").filter(|path| !path.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(
            crate::machine::home_dir()
                .filter(|h| !h.is_empty())
                .context("HOME is not set; cannot resolve the worktree directory")?,
        )
        .join(".local/share"),
    };
    ensure!(
        data.is_absolute(),
        "Worktree data directory must be absolute: {}",
        data.display()
    );
    Ok(data
        .join(crate::flavor::current().installer.slug)
        .join("worktrees"))
}

impl Default for Worktrees {
    fn default() -> Self {
        let user = std::env::var("USER").ok().filter(|user| !user.is_empty());
        #[cfg(windows)]
        let user = user.or_else(|| {
            std::env::var("USERNAME")
                .ok()
                .filter(|user| !user.is_empty())
        });
        Self {
            branch_prefix: user
                .map(|user| format!("{user}/"))
                .unwrap_or_else(|| "river-pilot/".to_owned()),
            location: WorktreeLocation::default(),
            directory: String::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Harness {
    pub grace_ms: u64,
    pub slurp_ms: u64,
    pub heartbeat_secs: u64,
    pub compaction_threshold: f64,
    pub compaction_keep_tokens: u64,
    pub compaction_keep_messages: usize,
    /// What compaction keeps verbatim on a persistent thread, whose
    /// scratchpad holds the durable state.
    pub persistent_compaction_keep_tokens: u64,
    pub persistent_compaction_keep_messages: usize,
    pub reserved_output_tokens: u64,
    /// How long a turn keeps retrying a model endpoint that cannot be reached
    /// (DNS, connect, TLS), answers 408, or answers 503 before any answer,
    /// before it fails; 0 retries such a request like an
    /// answered one, a few attempts over seconds.
    ///
    /// 30 by default, under the no-artificial-limits rule: the service outage
    /// of 2026-12-23 lasted 19 minutes, and a turn should ride out one like
    /// it with room to spare. Past the window the thread fails. One that never
    /// connected is resumed by the shared gateway probe once the endpoint
    /// answers, so for it the bound only moves a longer outage from each
    /// turn's retries to that one probe; one whose service kept answering
    /// 503 is retried by a message.
    pub connect_retry_minutes: f64,
}

impl Harness {
    pub fn connect_retry_window(&self) -> Duration {
        let minutes = if self.connect_retry_minutes.is_finite() {
            self.connect_retry_minutes.clamp(0.0, 24.0 * 60.0)
        } else {
            0.0
        };
        Duration::from_secs_f64(minutes * 60.0)
    }
}

impl Default for Harness {
    fn default() -> Self {
        Self {
            grace_ms: 1500,
            slurp_ms: 50,
            heartbeat_secs: 600,
            compaction_threshold: 0.8,
            compaction_keep_tokens: 20_000,
            compaction_keep_messages: 4,
            persistent_compaction_keep_tokens: 5_000,
            persistent_compaction_keep_messages: 1,
            reserved_output_tokens: 20_000,
            connect_retry_minutes: 30.0,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Search {
    /// Also index tool output, so search finds what commands printed.
    pub tool_output: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Notifications {
    pub on_idle: bool,
    pub on_waiting: bool,
    pub on_failed: bool,
    pub sound: String,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            on_idle: true,
            on_waiting: true,
            on_failed: true,
            sound: "Glass".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelInfo {
    pub context_windows: Vec<u64>,
    pub windows: BTreeMap<String, WindowOverride>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct WindowOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

impl Default for ModelInfo {
    fn default() -> Self {
        Self {
            context_windows: vec![200_000, 1_000_000],
            windows: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Layout {
    pub mirror: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Composer {
    /// What Enter does on a working thread in a released client; its
    /// Cmd+Enter does the other.
    pub enter_action: EnterAction,
}

macro_rules! impl_side_file {
    ($ty:ty, $file:literal, $label:literal) => {
        impl $ty {
            fn path(config_path: &Path) -> PathBuf {
                config_path.with_file_name($file)
            }

            fn load(config_path: &Path) -> Result<Self> {
                load_side_file(&Self::path(config_path))
            }

            fn patch(config_path: &Path, patch: Value) -> Result<()> {
                patch_side_file::<Self>(&Self::path(config_path), patch, $label)
            }
        }
    };
    (pub $ty:ty, $file:literal, $label:literal) => {
        impl $ty {
            pub fn path(config_path: &Path) -> PathBuf {
                config_path.with_file_name($file)
            }

            fn load(config_path: &Path) -> Result<Self> {
                load_side_file(&Self::path(config_path))
            }

            fn patch(config_path: &Path, patch: Value) -> Result<()> {
                patch_side_file::<Self>(&Self::path(config_path), patch, $label)
            }
        }
    };
}

impl_side_file!(Composer, "composer.toml", "composer");

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum EnterAction {
    /// Deliver into the running turn at its next model call.
    #[default]
    Steer,
    /// Wait behind the running turn.
    Queue,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct SendAfterTurn {
    /// The `send_after_turn` shortcut (Tab) sends a message that waits for
    /// the running turn to finish, instead of steering it.
    pub enabled: bool,
}

impl_side_file!(SendAfterTurn, "send-after-turn.toml", "send-after-turn");

/// Opt-in overflow preferences (`provider-overflow.toml`), kept in its own
/// file beside `config.toml` so older strict `config.toml` readers remain
/// rollback-compatible. Defaults to `false` so users are never silently
/// charged.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ProviderOverflow {
    auto_overflow_to_wallet: bool,
}

impl ProviderOverflow {
    fn path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("provider-overflow.toml")
    }

    fn load(config_path: &Path) -> Result<Self> {
        load_side_file(&Self::path(config_path))
    }

    fn patch_auto_overflow(config_path: &Path, value: Value) -> Result<()> {
        ensure!(value.is_boolean(), "autoOverflowToWallet must be a boolean");
        patch_side_file::<Self>(
            &Self::path(config_path),
            serde_json::json!({ "autoOverflowToWallet": value }),
            "provider-overflow",
        )
    }
}

/// Opt-in default for Code Mode (`code-mode.toml`), kept beside `config.toml`
/// so older strict `config.toml` readers remain rollback-compatible.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct CodeModeSetting {
    code_mode: bool,
}

impl CodeModeSetting {
    fn path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("code-mode.toml")
    }

    fn load(config_path: &Path) -> Result<Self> {
        load_side_file(&Self::path(config_path))
    }

    fn patch_code_mode(config_path: &Path, value: Value) -> Result<()> {
        ensure!(value.is_boolean(), "codeMode must be a boolean");
        patch_side_file::<Self>(
            &Self::path(config_path),
            serde_json::json!({ "codeMode": value }),
            "code-mode",
        )
    }
}

/// Whether River Pilot checks for updates on its own (Settings → Privacy), from
/// `updates.toml` beside `config.toml`. The window's update loop follows it
/// from the config it is sent, and the installers' background checks follow
/// it through `crate::update_setting`; a manual Check for updates ignores
/// it.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Updates {
    /// On unless the user turns it off.
    pub automatic: bool,
    /// Whether an older build's first-launch card asked about it. Nothing
    /// asks now; kept so an `updates.toml` that holds it still reads.
    pub asked: bool,
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            automatic: true,
            asked: false,
        }
    }
}

impl Updates {
    fn path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("updates.toml")
    }

    /// The setting: on when the file is missing, and off, with a warning,
    /// when it cannot be read, so a damaged file never overrides a choice to
    /// stop checking.
    fn load(config_path: &Path) -> Self {
        load_side_file(&Self::path(config_path)).unwrap_or_else(|error| {
            tracing::warn!(
                error = format!("{error:#}"),
                "reading updates.toml; automatic update checks stay off"
            );
            Self {
                automatic: false,
                asked: true,
            }
        })
    }

    /// Merges `patch` into the setting as `load` reads it, so a damaged
    /// file is replaced rather than refusing every change.
    fn patch(config_path: &Path, patch: Value) -> Result<()> {
        let path = Self::path(config_path);
        let current = serde_json::to_value(Self::load(config_path))?;
        let setting: Self =
            from_config(merge(current, patch)).context("update setting patch rejected")?;
        if let Some(parent) = path.parent() {
            fs_err::create_dir_all(parent)?;
        }
        replace_file(&path, &toml::to_string_pretty(&setting)?)
    }
}

/// Automatic removal of merged worktrees (`crate::worktree_cleanup`), from
/// `worktree-cleanup.toml`: sent to clients, never in `config.toml`; older
/// builds ignore the file. Off by default.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct WorktreeCleanup {
    /// Remove a thread's worktree once its pull request has merged and
    /// the threads using it have been idle for `after_hours`.
    pub merged: bool,
    /// Hours since the merge, and since the threads' last activity,
    /// before the worktree goes; 0 removes it at the next sweep.
    pub after_hours: u32,
    /// What in a worktree keeps it.
    pub keep: KeepWorktrees,
}

impl Default for WorktreeCleanup {
    fn default() -> Self {
        Self {
            merged: false,
            after_hours: 24,
            keep: KeepWorktrees::default(),
        }
    }
}

/// What in a worktree keeps it from cleanup. Removal never forces, so a
/// tracked edit or an untracked file always keeps it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum KeepWorktrees {
    /// Tracked edits and untracked files; ignored files, such as build
    /// output and `.env`, go with the worktree.
    #[default]
    UncommittedChanges,
    /// Also ignored files, except dependency caches and build output the
    /// tooling recreates.
    AnyLocalFiles,
}

impl_side_file!(WorktreeCleanup, "worktree-cleanup.toml", "worktree cleanup");

/// Opt-in agent memory (`crate::memory`): while `enabled`, threads that
/// consume memory see the user's remembered directives on every model call,
/// and the Memory view and its tools are offered. Off keeps the store intact
/// and withdraws every injection at each thread's next model call.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Memory {
    pub enabled: bool,
    /// What a thread does unless it says otherwise.
    pub defaults: MemoryDefaults,
    /// Agent-inferred memory: a dream learns new memories from the
    /// conversations it reads (`crate::memory_dream`). Off, a dream only
    /// checks the memories held. Independent of directives, and of what
    /// the memory agent may do on its own (`MemoryAgent`).
    pub inference: MemoryInference,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct MemoryDefaults {
    /// Threads see the memory layer.
    pub consume: bool,
    /// Threads' transcripts may be read when memory is formed.
    pub capture: bool,
}

impl Default for MemoryDefaults {
    fn default() -> Self {
        Self {
            consume: true,
            capture: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct MemoryInference {
    pub enabled: bool,
}

/// What the user lets the memory agent (`crate::memory_agent`) do on its
/// own. Its own file, `memory-agent.toml`: consent to this is given here
/// and nowhere else, so no setting an earlier build wrote for another
/// purpose grants it, and a build from before it ignores the file.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct MemoryAgent {
    /// The memory agent retires and supersedes memories in effect, and
    /// records notes of its own, without asking; each change is the
    /// user's to take back.
    pub autonomous: bool,
}

impl_side_file!(MemoryAgent, "memory-agent.toml", "memory agent");
impl_side_file!(Memory, "memory.toml", "memory");

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Chat {
    #[serde(deserialize_with = "deserialize_font_size")]
    pub font_size: f64,
}

impl Default for Chat {
    fn default() -> Self {
        Self { font_size: 14.0 }
    }
}

impl_side_file!(Chat, "chat.toml", "chat");

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct ChatTables {
    /// A table in an agent's reply may span the whole transcript, not only
    /// the text column; a wider one still scrolls.
    pub full_width: bool,
}

impl Default for ChatTables {
    fn default() -> Self {
        Self { full_width: true }
    }
}

impl_side_file!(ChatTables, "chat-tables.toml", "chat tables");

/// Base direction of prose and editable text in chat, never application
/// chrome. Technical runs keep LTR direction and their own bidi isolation.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct ChatDirection {
    pub mode: ChatTextDirection,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChatTextDirection {
    #[default]
    Ltr,
    Auto,
    Rtl,
}

impl_side_file!(ChatDirection, "chat-direction.toml", "chat text direction");

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct TitleBar {
    /// The open thread's warp is named ahead of its title, in the title bar
    /// and in each pane's title of a split.
    pub warp_name: bool,
}

impl Default for TitleBar {
    fn default() -> Self {
        Self { warp_name: true }
    }
}

impl_side_file!(TitleBar, "title-bar.toml", "title bar");

/// Sidebar list preferences, from `sidebar.toml`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Sidebar {
    /// Fold quiet threads unused for an hour behind an idle row once a
    /// sidebar group has more than four. On by default.
    pub fold_idle: bool,
}

impl Default for Sidebar {
    fn default() -> Self {
        Self { fold_idle: true }
    }
}

impl_side_file!(Sidebar, "sidebar.toml", "sidebar");

/// Optional sidebar tabs, from `sidebar-tabs.toml`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct SidebarTabs {
    /// An All / Needs you switch above the thread list, whose Needs you tab
    /// lists only the threads that wait on the user. Off by default.
    pub needs_you: bool,
}

impl_side_file!(SidebarTabs, "sidebar-tabs.toml", "sidebar tabs");

/// Persistent threads' replies to events, from `background-replies.toml`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct BackgroundReplies {
    /// What a persistent thread writes in a turn that took no input from
    /// the user (only peer events, other threads' requests and answers,
    /// safety-net ticks and restart notices) is recorded as background work,
    /// which every client folds into the turn's work (`Store::folds_reply`).
    /// Off by default.
    pub fold: bool,
}

impl_side_file!(
    BackgroundReplies,
    "background-replies.toml",
    "background replies"
);

/// Where a web link the user opens goes, from `web-links.toml`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct WebLinks {
    /// A web link the user opens, or **Open on GitHub**, goes to the default
    /// browser instead of a browser tab in the workspace pane. Off by default.
    pub default_browser: bool,
}

impl_side_file!(WebLinks, "web-links.toml", "web links");

/// Where a pull request link the user opens goes, from `pr-links.toml`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct PrLinks {
    /// A pull request link the user clicks goes to the default browser instead
    /// of its thread's PRs tab. Off by default.
    pub default_browser: bool,
}

impl_side_file!(PrLinks, "pr-links.toml", "pull request links");

/// Brief authoring preferences, from `briefs.toml`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Briefs {
    /// Instruct threads to write self-contained HTML briefs with inline
    /// diagrams and structured layout instead of Markdown, from each thread's
    /// next turn. Off by default.
    pub rich_html: bool,
}

impl_side_file!(Briefs, "briefs.toml", "briefs");

/// Which widgets the status bar shows on each side, from `status-bar.toml`
/// beside `config.toml`. Missing fields keep the built-in defaults; unknown
/// widget names are skipped by the client so rollback across widget additions
/// stays safe.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct StatusBar {
    /// Widgets shown on the left side, in order. Absent uses the built-in default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<Vec<String>>,
    /// Widgets shown on the right side, in order. Absent uses the built-in default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<Vec<String>>,
    /// Widget IDs hidden from whichever side includes them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hide: Vec<String>,
}

impl_side_file!(StatusBar, "status-bar.toml", "status bar");

/// A setting kept in its own TOML file beside `config.toml`, so older
/// builds, which reject unknown keys in `config.toml`, still read the rest of
/// the configuration after a rollback. A missing file is the defaults.
fn load_side_file<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    let text = match fs_err::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(T::default());
        }
        Err(error) => return Err(error.into()),
    };
    from_toml(&text, path)
}

/// Reads a file beside `config.toml`. An error never quotes it: a relay's address,
/// for one, can hold a password.
pub(crate) fn from_toml<T: serde::de::DeserializeOwned>(text: &str, path: &Path) -> Result<T> {
    let value = serde_json::to_value(parse_toml(text, path)?)?;
    from_config(value).with_context(|| format!("reading {}", path.display()))
}

/// Merges `patch` into the side file at `path` and replaces it.
fn patch_side_file<T: serde::de::DeserializeOwned + Serialize + Default>(
    path: &Path,
    patch: Value,
    what: &str,
) -> Result<()> {
    write_side_file_or_remove(path, Some(&patched_side_file::<T>(path, patch, what)?))
}

/// The text of the side file at `path` with `patch` merged in.
fn patched_side_file<T: serde::de::DeserializeOwned + Serialize + Default>(
    path: &Path,
    patch: Value,
    what: &str,
) -> Result<String> {
    let current = serde_json::to_value(load_side_file::<T>(path)?)?;
    let setting: T =
        from_config(merge(current, patch)).with_context(|| format!("{what} patch rejected"))?;
    Ok(toml::to_string_pretty(&setting)?)
}

/// Limits and endpoint for the `web_search` tool, from `web-search.toml`
/// beside `config.toml` on the host that runs the agents. The API key is
/// never here: it lives in a private file in the data directory
/// (`crate::web_search`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct WebSearch {
    /// Queries this host sends per local day, across all threads.
    pub daily_limit: u32,
    /// Queries one thread sends per local day.
    pub thread_daily_limit: u32,
    /// The Serper API base URL: https, or http to a loopback address for a
    /// local test server.
    pub base_url: String,
}

impl Default for WebSearch {
    fn default() -> Self {
        Self {
            daily_limit: 10_000,
            thread_daily_limit: 50,
            base_url: "https://google.serper.dev".to_owned(),
        }
    }
}

impl_side_file!(WebSearch, "web-search.toml", "web search");

/// Which linked hosts may run commands here (`river-pilot-daemon cli exec`), by
/// host id, from `host-access.toml`. A host not listed is off by default until
/// the user explicitly allows it in Settings → Hosts.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct HostAccess {
    pub hosts: BTreeMap<String, Access>,
}

/// Whether a linked host may run commands here, set in Settings → Hosts.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Allow,
    #[default]
    Off,
}

impl_side_file!(pub HostAccess, "host-access.toml", "host-access");

impl HostAccess {
    /// The access of the linked host `host` (its host id).
    pub fn of(&self, host: &str) -> Access {
        self.hosts.get(host).copied().unwrap_or_default()
    }
}

/// Whether this daemon serves a shared team account rather than one person,
/// from `shared-daemon.toml` beside `config.toml`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct SharedDaemon {
    pub enabled: bool,
}

impl_side_file!(pub SharedDaemon, "shared-daemon.toml", "shared-daemon");

/// The model that suggests the user's next message (Tab suggestions), from
/// `next-message.toml` beside `config.toml`. `selection` decodes it to a
/// `<provider>/<model>` reference. Empty, the default, is off:
/// nothing is read or sent for a suggestion. A reference that is not, or no
/// longer, offered (`crate::next_message::offered`) is off too, never
/// another model.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct NextMessage {
    pub model: String,
}

impl_side_file!(pub NextMessage, "next-message.toml", "next-message");

impl NextMessage {
    // Older readers reject extra fields, but a ':' cannot occur in a provider
    // id. Tag only newly selectable models inside the existing string. Older
    // builds can read the file and safely sit out, and a change or clear from
    // either build replaces the consent and its model together.
    const COMPATIBLE: &str = "compatible:";

    fn patch_selection(path: &Path, mut patch: Value) -> Result<()> {
        if let Some(Value::String(model)) = patch.get_mut("model")
            && !model.is_empty()
            && !crate::next_message::fast_model(model)
        {
            model.insert_str(0, Self::COMPATIBLE);
        }
        Self::patch(path, patch)
    }

    fn selection(path: &Path) -> Result<Self> {
        let mut setting = Self::load(path)?;
        if let Some(model) = setting.model.strip_prefix(Self::COMPATIBLE) {
            setting.model = model.to_owned();
        } else if !crate::next_message::fast_model(&setting.model) {
            // An old hand edit was never active. Leave the file untouched and
            // present the picker as off so the user can explicitly choose it.
            setting.model.clear();
        }
        Ok(setting)
    }
}

/// Phones that connect straight to this daemon, with no relay
/// (`crate::phones`), from `phones.toml`. Off by default: nothing listens
/// until `enabled` is on and `address` names where phones connect.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Phones {
    pub enabled: bool,
    /// What phones dial and this daemon listens on: an IP address, or a
    /// name. This machine's Tailscale MagicDNS name listens on its
    /// Tailscale addresses; any other name on what it resolves to.
    pub address: String,
    pub port: u16,
}

impl Default for Phones {
    fn default() -> Self {
        Self {
            enabled: false,
            address: String::new(),
            port: 8722,
        }
    }
}

impl_side_file!(pub Phones, "phones.toml", "phones");

/// `connections.toml`, beside `config.toml` ([`river_pilot_net::settings`]).
pub fn connections_path(config_path: &Path) -> PathBuf {
    config_path.with_file_name("connections.toml")
}

fn load_connections(config_path: &Path) -> Result<Option<river_pilot_net::settings::Connections>> {
    let path = connections_path(config_path);
    if !path.exists() {
        return Ok(None);
    }
    load_side_file(&path).map(Some)
}

/// Whether this computer moved from `phones.toml`: see
/// [`Config::phones_moved`]. Only a move writes the marker beside
/// `connections.toml`, so a `phones.toml` an older window creates later (its
/// "off") does not make a fresh install read as moved.
fn phones_moved(config_path: &Path) -> bool {
    moved_marker_path(config_path).exists() && connections_path(config_path).exists()
}

/// The marker the phones' move writes beside `connections.toml`.
pub const MOVED_MARKER: &str = "connections.moved";

/// Where [`MOVED_MARKER`] is, beside `config_path`.
pub fn moved_marker_path(config_path: &Path) -> PathBuf {
    config_path.with_file_name(MOVED_MARKER)
}

/// Whether the phones' move from `phones.toml` to `connections.toml`
/// waits: while `phones.toml` is there and `connections.toml` is not, with
/// phones on or off, the address `phones.toml` names (empty for none). The
/// move runs only once that address is known (`crate::phones::migrate`).
fn connections_pending(config_path: &Path) -> Result<Option<String>> {
    if connections_path(config_path).exists() || !Phones::path(config_path).exists() {
        return Ok(None);
    }
    Ok(Some(Phones::load(config_path)?.address.trim().to_owned()))
}

/// Writes `connections` as the first `connections.toml`, for the phones'
/// move from `phones.toml` (`crate::phones::migrate`), the one writer of it
/// while the move waits, and applies it. False, and nothing written, when
/// the file exists by now: the move ran, or the user has chosen since.
pub(crate) fn migrate_connections(
    core: &Core,
    make: impl FnOnce(&Phones) -> Result<Option<Value>>,
) -> Result<Option<Phones>> {
    let (path, phones) = {
        let _save = lock_saves();
        #[cfg(test)]
        if !crate::phones::phone_test_owns(core) {
            return Ok(None);
        }
        let path = file_for(core);
        if connections_path(&path).exists() {
            return Ok(None);
        }
        // What phones.toml says now, under the lock every settings write
        // takes: a change made while the move resolved its address (phones
        // turned off, say) is the one that moves, never what was read
        // before it.
        let phones = Phones::load(&path)?;
        let Some(connections) = make(&phones)? else {
            return Ok(None);
        };
        // The marker first: one without `connections.toml` reads as not
        // moved, and the next move writes both.
        replace_file(
            &moved_marker_path(&path),
            "connections.toml was moved here from phones.toml by a River Pilot update.\n",
        )?;
        patch_connections(&path, connections)?;
        (path, phones)
    };
    reload_at(core, &path);
    Ok(Some(phones))
}

/// The line of `connections.toml` that says the build's own relays are chosen.
/// A build that has none, or is from before them, reads public ones there and
/// works. [`patch_connections`] writes it and [`hosted_relays`] reads it.
///
/// Every version writes that file whole from its settings, without comments. So
/// if an older one changes the relays, and even back to public, the choice is
/// gone. Never write that file with what keeps comments (`toml_edit`, say).
pub(crate) const HOSTED_RELAYS: &str = r#"relays = "public" # River Pilot's own relays are chosen. Without this comment, the public ones are."#;

fn hosted_relays(config_path: &Path) -> bool {
    fs_err::read_to_string(connections_path(config_path))
        .is_ok_and(|text| text.lines().any(|line| line == HOSTED_RELAYS))
}

/// Merges `patch` into `connections.toml`, and is all that writes it. `"hosted"`
/// as its relays are the build's own.
pub(crate) fn patch_connections(config_path: &Path, mut patch: Value) -> Result<()> {
    let hosted = match patch.get_mut("relays") {
        Some(relays) if relays == "hosted" => {
            let offered = crate::hosted_relays::relays().is_some();
            anyhow::ensure!(offered, "This build has no relays of its own");
            *relays = "public".into();
            true
        }
        Some(_) => false,
        None => hosted_relays(config_path),
    };
    let path = connections_path(config_path);
    let mut text =
        patched_side_file::<river_pilot_net::settings::Connections>(&path, patch, "connections")?;
    if hosted {
        text = text.replace(r#"relays = "public""#, HOSTED_RELAYS);
    }
    write_side_file_or_remove(&path, Some(&text))
}

/// Writes `phones.toml` as a rollback fallback (`crate::phones::provision`)
/// from the current on-disk `connections.toml` under `PUBLISH` + `SAVES`.
/// Never writes or mirrors into `connections.toml`, so it cannot overwrite a
/// concurrent enable or turn an unset `connections.phones` (`None`) into
/// `Some(false)`. Returns `Ok(None)` if settings closed, moved, or changed.
pub(crate) fn save_phones_fallback(
    core: &Core,
    expected_listen: &river_pilot_net::settings::Listen,
    address: &str,
) -> Result<Option<u16>> {
    let _publish = lock_publish();
    if is_closed(core) {
        return Ok(None);
    }
    let path = file_for(core);
    let save = lock_saves();
    #[cfg(test)]
    if !crate::phones::phone_test_owns(core) {
        return Ok(None);
    }
    if phones_moved(&path) {
        return Ok(None);
    }
    let Some(connections) =
        load_connections(&path)?.filter(|c| c.listen == *expected_listen && c.port != 0)
    else {
        return Ok(None);
    };
    let provided = Phones {
        enabled: connections.phones_enabled(),
        address: address.to_owned(),
        port: connections.port,
    };
    let wrote = !Phones::path(&path).exists() || Phones::load(&path)? != provided;
    if wrote {
        Phones::patch(&path, serde_json::to_value(&provided)?)?;
    }
    drop(save);
    if wrote {
        let for_clients = {
            let mut config = core.state.config.lock();
            config.phones = provided;
            config.for_window(&core.state)?
        };
        core.emit("river-pilot-config", for_clients)?;
    }
    Ok(Some(connections.port))
}

/// Which web search agents get. `mode` unset is the default, provider-hosted
/// search; it stays unset so a later default reaches hosts that never chose.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct WebSearchMode {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<SearchMode>,
    /// In `hosted` mode, models whose provider hosts no search use the
    /// Serper tool while this host has its key.
    pub serper_fallback: bool,
    /// The provider-hosted search's options.
    pub hosted: HostedSearch,
}

impl Default for WebSearchMode {
    fn default() -> Self {
        Self {
            mode: None,
            serper_fallback: true,
            hosted: HostedSearch::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    /// OpenAI's and Anthropic's own search, run by the provider.
    Hosted,
    /// The `web_search` tool, through Serper with this host's key.
    Serper,
    None,
}

impl WebSearchMode {
    fn path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("web-search-mode.toml")
    }

    fn load(config_path: &Path) -> Result<Self> {
        let path = Self::path(config_path);
        let setting: Self = load_side_file(&path)?;
        setting
            .hosted
            .validate()
            .with_context(|| format!("reading {}", path.display()))?;
        Ok(setting)
    }

    fn patch(config_path: &Path, patch: Value) -> Result<()> {
        let path = Self::path(config_path);
        let current = serde_json::to_value(load_side_file::<Self>(&path)?)?;
        let setting: Self =
            from_config(merge(current, patch)).context("web search mode patch rejected")?;
        setting.hosted.validate()?;
        patch_side_file::<Self>(&path, serde_json::to_value(&setting)?, "web search mode")
    }

    /// The mode in effect: the saved one, or provider-hosted search.
    pub fn resolved(&self) -> SearchMode {
        self.mode.unwrap_or(SearchMode::Hosted)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Editor {
    #[serde(deserialize_with = "deserialize_font_size")]
    pub font_size: f64,
    #[serde(deserialize_with = "deserialize_line_height")]
    pub line_height: f64,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            font_size: 11.0,
            line_height: 1.1,
        }
    }
}

fn deserialize_font_size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !value.is_finite() || !(8.0..=32.0).contains(&value) {
        return Err(D::Error::custom(
            "fontSize must be finite and between 8 and 32",
        ));
    }
    Ok(value)
}

fn deserialize_line_height<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !value.is_finite() || !(1.0..=2.0).contains(&value) {
        return Err(D::Error::custom(
            "editor.lineHeight must be finite and between 1 and 2",
        ));
    }
    Ok(value)
}

impl Config {
    /// What River Pilot runs on when its settings did not load (`degrade`): the
    /// defaults, closed wherever a user may have chosen stricter: every edit
    /// and command asks, no provider or sign-in, shared mode (no host link,
    /// no window opens a link), no update, phone or keep-awake.
    pub fn closed() -> Self {
        Self::default().close()
    }

    /// `self`, closed as `closed` is.
    pub(crate) fn close(self) -> Self {
        let mut config = self;
        config.policy = Policy {
            edits: Auto::Ask,
            shell: Auto::Ask,
        };
        config.providers = Vec::new();
        config.sign_ins = BTreeMap::new();
        config.shared_daemon.enabled = true;
        config.team_sharing.iroh_enabled = Some(false);
        config.updates.automatic = false;
        config.phones.enabled = false;
        config.connections = None;
        config.phones_moving = None;
        config.phones_moved = false;
        config.hosted_relays = false;
        config.keep_awake = false;
        config
    }
}

pub(crate) const CORE_DEFAULT_MODEL: &str = "claude-opus-5-5";

pub(crate) fn built_in_default_model() -> &'static str {
    crate::modules::default_model().unwrap_or(CORE_DEFAULT_MODEL)
}

impl Default for Config {
    fn default() -> Self {
        Self {
            keys: Keybindings::default().legacy_keys(),
            keybindings: Keybindings::default(),
            default_model: built_in_default_model().to_owned(),
            default_model_explicit: false,
            legacy_default_model: None,
            key_generation: 0,
            provider_headers_skipped: Vec::new(),
            supposed: false,
            default_effort: "high".to_owned(),
            default_workspace: String::new(),
            policy: Policy {
                edits: Auto::Auto,
                shell: Auto::Auto,
            },
            notifications: Notifications::default(),
            models: [
                ("claude-*", 1_000_000),
                ("claude-haiku-4-5*", 200_000),
                ("claude-opus-4-5*", 200_000),
                ("claude-sonnet-4-5*", 200_000),
                ("deepseek-ai/DeepSeek-V4.1-Flash-1214", 200_000),
                ("gemini-3.8-flash", 1_000_000),
                ("gemini-4-*", 1_000_000),
                ("gemini-4-argon", 1_048_576),
                ("gemini-helium", 1_000_000),
                ("gpt-*", 272_000),
                ("gpt-5.5", 400_000),
                ("moonshotai/Kimi-K3.1-Pro", 200_000),
                ("muse-wonder-*", 1_048_576),
            ]
            .into_iter()
            .map(|(model, window)| {
                let mut context_windows = vec![window];
                if model.starts_with("gpt-")
                    || (model.starts_with("claude-") && window < 1_000_000)
                    || matches!(
                        model,
                        "deepseek-ai/DeepSeek-V4.1-Flash-1214" | "moonshotai/Kimi-K3.1-Pro"
                    )
                {
                    context_windows.push(1_000_000);
                }
                if matches!(model, "gemini-3.8-flash" | "gemini-4-*" | "gemini-helium") {
                    context_windows.push(200_000);
                }
                let windows = if model.starts_with("claude-") && window < 1_000_000 {
                    BTreeMap::from([(
                        "1000000".to_owned(),
                        WindowOverride {
                            header: Some("anthropic-beta: context-1m-2025-08-07".to_owned()),
                            model_id: None,
                        },
                    )])
                } else {
                    BTreeMap::new()
                };
                (
                    model.to_owned(),
                    ModelInfo {
                        context_windows,
                        windows,
                    },
                )
            })
            .collect(),
            review: Review::default(),
            review_effort: ReviewEffort::default(),
            layout: Layout::default(),
            editor: Editor::default(),
            chat: Chat::default(),
            chat_tables: ChatTables::default(),
            chat_direction: ChatDirection::default(),
            title_bar: TitleBar::default(),
            sidebar: Sidebar::default(),
            sidebar_tabs: SidebarTabs::default(),
            background_replies: BackgroundReplies::default(),
            web_links: WebLinks::default(),
            pr_links: PrLinks::default(),
            briefs: Briefs::default(),
            status_bar: StatusBar::default(),
            web_search: WebSearch::default(),
            web_search_mode: WebSearchMode::default(),
            host_access: HostAccess::default(),
            shared_daemon: SharedDaemon::default(),
            team_sharing: crate::team_sharing::TeamSharingConfig::default(),
            next_message: NextMessage::default(),
            phones: Phones::default(),
            connections: None,
            phones_moving: None,
            phones_moved: false,
            hosted_relays: false,
            worktrees: Worktrees::default(),
            send_after_turn: SendAfterTurn::default(),
            auto_overflow_to_wallet: false,
            memory: Memory::default(),
            memory_agent: MemoryAgent::default(),
            worktree_cleanup: WorktreeCleanup::default(),
            updates: Updates::default(),
            composer: Composer::default(),
            worktree_timeout: WorktreeTimeout::default(),
            steering: Steering::default(),
            compaction: Compaction::default(),
            ticks: Ticks::default(),
            http: Http::default(),
            archive_directory: String::new(),
            update_channel: None,
            providers: crate::provider::defaults(),
            provider_source: crate::provider::Source::Given,
            sign_ins: BTreeMap::new(),
            harness: Harness::default(),
            legacy_remote_control: serde::de::IgnoredAny,
            keep_awake: true,
            warp_styling: false,
            page_replies: false,
            daily: false,
            nudge: Nudge::default(),
            pigeon_post: false,
            search: Search::default(),
            code_mode: false,
        }
    }
}

/// What clients receive for a `token:` credential: that a key is set,
/// never the key. A save that sends it back keeps the stored key.
const TOKEN_SET: &str = "token";

/// The model endpoint tables of builds before providers. A file that still
/// has them loads without them; providers replace them.
const RETIRED_ENDPOINTS: [&str; 5] = ["openai", "codex", "anthropic", "meta", "gemini"];

/// Keys `tokenId`, `headerId` and `headersId`, which change when a stored
/// secret does but reveal nothing about it, so clients can refresh what
/// depends on it.
static TOKEN_IDS: LazyLock<RandomState> = LazyLock::new(RandomState::new);

/// What clients and the action log receive for a daemon token or a header.
const SET: &str = "set";

/// Removes every secret from a config or a config patch, by key and whatever
/// the value, failing closed on a shape it does not expect: a provider
/// `credential` other than `none` or an `env:`, `file:` or `session:`
/// reference becomes `TOKEN_SET` beside a `tokenId`; a `providers` value
/// that is not a list, or an entry that is not a table, becomes `SET`; a
/// retired endpoint table's `auth` other than such a reference, or the
/// table itself when it is not a table, becomes `SET`; an older build's
/// relay daemon `token`, or a daemon entry that is not a table, becomes
/// `SET`; a model
/// window's `header` becomes `SET` beside a `headerId`; anything but a
/// table becomes `SET`.
pub fn redact(value: &mut Value) {
    if !value.is_object() {
        *value = SET.into();
        return;
    }
    match value.get_mut("providers") {
        None | Some(Value::Null) => {}
        Some(Value::Array(providers)) => {
            for provider in providers.iter_mut() {
                let Some(provider) = provider.as_object_mut() else {
                    *provider = SET.into();
                    continue;
                };
                if provider.contains_key("headers") {
                    provider.insert("headers".to_owned(), SET.into());
                }
                let Some(credential) = provider
                    .get("credential")
                    .filter(|credential| !credential.is_null())
                else {
                    continue;
                };
                if !reference(credential) {
                    let id = format!("{:016x}", TOKEN_IDS.hash_one(credential.to_string()));
                    provider.insert("credential".to_owned(), TOKEN_SET.into());
                    provider.insert("tokenId".to_owned(), id.into());
                }
            }
        }
        Some(other) => *other = SET.into(),
    }
    for name in RETIRED_ENDPOINTS {
        match value.get_mut(name) {
            None | Some(Value::Null) => {}
            Some(Value::Object(endpoint)) => {
                if let Some(auth) = endpoint.get_mut("auth").filter(|auth| {
                    !auth.is_null()
                        && !reference(auth)
                        && !matches!(auth.as_str(), Some("tailnet" | "chatgpt"))
                }) {
                    *auth = SET.into();
                }
            }
            Some(other) => *other = SET.into(),
        }
    }
    // A patch from a build with the relay can still carry its daemons'
    // tokens.
    if let Some(daemons) = value
        .pointer_mut("/remoteControl/daemons")
        .and_then(Value::as_object_mut)
    {
        for daemon in daemons.values_mut().filter(|daemon| !daemon.is_null()) {
            if !daemon.is_object() {
                *daemon = SET.into();
            } else if let Some(token) = daemon.get_mut("token") {
                *token = SET.into();
            }
        }
    }
    for windows in value
        .get_mut("models")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|models| models.values_mut())
        .filter_map(|model| model.get_mut("windows").and_then(Value::as_object_mut))
    {
        for window in windows.values_mut().filter_map(Value::as_object_mut) {
            if let Some(header) = window.get_mut("header").filter(|header| !header.is_null()) {
                let id = format!("{:016x}", TOKEN_IDS.hash_one(header.to_string()));
                *header = SET.into();
                window.insert("headerId".to_owned(), id.into());
            }
        }
    }
}

/// Whether a credential names where its secret lives rather than holding it:
/// `none`, or an `env:`, `file:` or `session:` reference.
fn reference(credential: &Value) -> bool {
    credential
        .as_str()
        .and_then(|credential| credential.parse::<Credential>().ok())
        .is_some_and(|credential| !matches!(credential, Credential::Token(_)))
}

/// Deserializes config `value`. An error never quotes a string from `value`:
/// each one serde quotes as the value it found, before `, expected`, is
/// hidden, and the first names its field.
fn from_config<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    T::deserialize(&value).map_err(|error| {
        let mut strings = Vec::new();
        collect_strings(&value, String::new(), &mut strings);
        let mut message = error.to_string();
        let found = message.find(", expected").unwrap_or(message.len());
        let mut field = None;
        for (path, text) in strings {
            for quoted in [format!("{text:?}"), format!("`{text}`")] {
                if message.find(&quoted).is_some_and(|at| at < found) {
                    message = message.replace(&quoted, "(hidden)");
                    field.get_or_insert_with(|| path.clone());
                }
            }
        }
        match field {
            Some(field) => anyhow!("{field}: {message}"),
            None => anyhow!(message),
        }
    })
}

fn collect_strings(value: &Value, path: String, strings: &mut Vec<(String, String)>) {
    let child = |key: &dyn std::fmt::Display| match path.as_str() {
        "" => key.to_string(),
        parent => format!("{parent}.{key}"),
    };
    match value {
        Value::String(text) => strings.push((path, text.clone())),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .for_each(|(index, item)| collect_strings(item, child(&index), strings)),
        Value::Object(map) => map
            .iter()
            .for_each(|(key, item)| collect_strings(item, child(key), strings)),
        _ => {}
    }
}

impl Config {
    /// This config as windows, phones and peers receive it, `redact`ed. The
    /// daemon keeps the real values.
    pub fn for_clients(&self) -> Result<Value> {
        let mut value = serde_json::to_value(self)?;
        redact(&mut value);
        for (provider, shown) in self
            .providers
            .iter()
            .zip(value["providers"].as_array_mut().into_iter().flatten())
        {
            if !provider.headers.is_empty() {
                shown["headersId"] =
                    format!("{:016x}", TOKEN_IDS.hash_one(&provider.headers)).into();
            }
        }
        Ok(value)
    }

    /// Saved API keys keep their session handle across replacements. Give the
    /// window's existing provider cache key a new tokenId without reading the key.
    pub(crate) fn for_window(&self, state: &crate::app::State) -> Result<Value> {
        let mut value = self.for_clients()?;
        value["defaultModelExplicit"] = self.default_model_explicit.into();
        for (provider, shown) in self
            .providers
            .iter()
            .zip(value["providers"].as_array_mut().into_iter().flatten())
        {
            if let Some(account) = provider.account()
                && state.api_keys.registered(account)
            {
                let scope = crate::providers::session_scope_key(account);
                let revision = state.catalog.current_epoch(&scope);
                shown["tokenId"] = format!("{:016x}", TOKEN_IDS.hash_one((scope, revision))).into();
            }
        }
        Ok(value)
    }

    /// Defaults for a config that failed to load: every shell command and edit
    /// waits for approval, so a broken file never loosens a stricter policy.
    pub fn fail_closed() -> Self {
        Self {
            policy: Policy {
                edits: Auto::Ask,
                shell: Auto::Ask,
            },
            ..Self::default()
        }
    }

    pub fn window(&self, model: &str, override_window: u64) -> u64 {
        if override_window > 0 {
            return override_window;
        }
        self.model_info(model).context_windows[0]
    }

    /// An exact `models` key wins; otherwise the longest `prefix*` key that
    /// matches, so provider defaults cover models released after this build.
    /// A `<provider>/<model>` reference is looked up whole, then by its
    /// model id.
    pub fn model_info(&self, model: &str) -> ModelInfo {
        self.configured_model(model).cloned().unwrap_or_default()
    }

    pub(crate) fn configured_model(&self, model: &str) -> Option<&ModelInfo> {
        by_model(&self.models, model).or_else(|| {
            let (_, id) = crate::provider::split(&self.providers, model)?;
            by_model(&self.models, id)
        })
    }

    /// How long a turn waits for the calls a response dispatched before it
    /// calls `model` again with placeholders for those still running:
    /// `harness.graceMs`, and at least `GEMINI_GRACE_MS` for Gemini or
    /// `KIMI_GRACE_MS` for Kimi.
    pub fn grace(&self, model: &str) -> Duration {
        let model_id = crate::provider::split(&self.providers, model).map_or(model, |(_, id)| id);
        let grace_ms = if river_pilot_harness::interactions::is_gemini(model) {
            self.harness.grace_ms.max(GEMINI_GRACE_MS)
        } else if is_kimi(model_id) {
            self.harness.grace_ms.max(KIMI_GRACE_MS)
        } else {
            self.harness.grace_ms
        };
        Duration::from_millis(grace_ms)
    }

    /// Whether a new user message or peer wake interrupts the grace wait for
    /// `model` immediately instead of waiting for `grace` to expire.
    pub fn wakes_during_grace(&self, model: &str) -> bool {
        let model_id = crate::provider::split(&self.providers, model).map_or(model, |(_, id)| id);
        river_pilot_harness::interactions::is_gemini(model) || is_kimi(model_id)
    }

    pub fn validate_context_window(&self, model: &str, window: Option<u64>) -> Result<()> {
        if let Some(window) = window {
            let tiers = self.model_info(model).context_windows;
            ensure!(
                tiers.contains(&window),
                "Context window {window} is not supported by {model}; choose one of {tiers:?} or omit it for the default"
            );
        }
        Ok(())
    }

    /// The smallest context window any configured model may run with.
    pub fn smallest_context_window(&self) -> Option<u64> {
        self.models
            .values()
            .flat_map(|info| info.context_windows.iter().copied())
            .min()
    }

    fn validate_models(&self) -> Result<()> {
        for (model, info) in &self.models {
            ensure!(
                !info.context_windows.is_empty(),
                "models.{model}.contextWindows must not be empty"
            );
            let mut seen = std::collections::BTreeSet::new();
            for window in &info.context_windows {
                ensure!(
                    *window > 0 && seen.insert(window),
                    "models.{model}.contextWindows must contain positive, unique token counts"
                );
            }
            for (window, settings) in &info.windows {
                let count = window.parse::<u64>().with_context(|| {
                    format!("models.{model}.windows.{window} must be a token count")
                })?;
                ensure!(
                    window == &count.to_string() && info.context_windows.contains(&count),
                    "models.{model}.windows.{window} must name a contextWindows tier"
                );
                if let Some(header) = &settings.header {
                    river_pilot_harness::responses::request_header(header)
                        .with_context(|| format!("models.{model}.windows.{window}.header"))?;
                }
                if let Some(id) = &settings.model_id {
                    ensure!(
                        !id.trim().is_empty(),
                        "models.{model}.windows.{window}.modelId must not be empty"
                    );
                }
            }
        }
        Ok(())
    }
}

/// `[review]`: which model reviews a branch before its PR opens.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Review {
    /// The reviewer for `role: "reviewer"` spawns with no `model`: a listed
    /// model ID or a nickname.
    pub model: String,
}

impl Default for Review {
    fn default() -> Self {
        Self {
            model: "gpt-6-astra".to_owned(),
        }
    }
}

/// The reasoning effort a `role: "reviewer"` spawn with no `effort` gets,
/// from `review-effort.toml` beside `config.toml`: `[review]` rejects
/// unknown keys, so a key there would fail an older build's config load
/// after a rollback.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct ReviewEffort {
    /// Empty, the default, for the effort of the thread that spawns the
    /// reviewer.
    pub effort: String,
}

impl_side_file!(ReviewEffort, "review-effort.toml", "review effort");

/// The value keyed by `model` exactly, else by the longest `prefix*` key
/// that matches it.
fn by_model<'a, V>(map: &'a BTreeMap<String, V>, model: &str) -> Option<&'a V> {
    if let Some(value) = map.get(model) {
        return Some(value);
    }
    map.iter()
        .filter_map(|(key, value)| {
            let prefix = key.strip_suffix('*')?;
            model.starts_with(prefix).then_some((prefix.len(), value))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, value)| value)
}

/// The app identity of a dev build (`DEV_IDENTIFIER` in
/// `scripts/cargo-app.mjs`): its own Application Support folder and webview
/// storage, apart from the installed River Pilot's.
pub const DEV_IDENTIFIER: &str = "ai.river.pilot.dev";

/// The variable a dev build of the app sets for itself and the daemon it
/// starts.
pub const DEV_BUILD: &str = "RIVER_PILOT_DEV";

/// Whether this process belongs to a dev build of the app: one whose Tauri
/// identifier is `DEV_IDENTIFIER`, which sets `RIVER_PILOT_DEV=1` as it starts.
/// Keying on the identifier keeps the daemon and the window's own storage
/// together: a build picks the dev daemon exactly when its drafts and outbox
/// are the dev app's. A dev build keeps its data, state, config and socket
/// under `river-pilot-dev` and never runs the login daemon.
pub fn dev_build() -> bool {
    std::env::var_os(DEV_BUILD).is_some_and(|value| value == "1")
}

/// The active dev bundle identifier for this distribution flavor.
pub fn dev_identifier() -> &'static str {
    crate::flavor::current().dev_bundle_id
}

/// The folder a build keeps under each XDG base directory, derived from the
/// active distribution flavor (`river-pilot` / `river-pilot-dev` for OSS;
/// custom slugs for downstream distributions).
pub fn folder(dev: bool) -> &'static str {
    crate::flavor::current().xdg_folder(dev)
}

pub fn directory() -> PathBuf {
    overridden_directory().unwrap_or_else(|| platform_directory(folder(dev_build())))
}

/// The config directory an environment variable, an instance, or a test
/// points this process at, in place of the platform's.
pub(crate) fn overridden_directory() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("RIVER_PILOT_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(path).join("config"));
    }
    if let Some(path) = std::env::var_os("RIVER_PILOT_CONFIG_DIR") {
        return Some(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os("RIVER_PILOT_TEST_MODE")
        .filter(|v| v == "1")
        .and(std::env::var_os("RIVER_PILOT_DATA_DIR"))
    {
        return Some(PathBuf::from(path).join("config"));
    }
    if let Some(path) =
        std::env::var_os(crate::instance::INSTANCE_HOME_ENV).filter(|value| !value.is_empty())
    {
        return Some(PathBuf::from(path).join("config"));
    }
    if cfg!(test) {
        return Some(std::env::temp_dir().join(format!(
            "river-pilot-core-test-config-{}",
            std::process::id()
        )));
    }
    None
}

/// `folder` under the platform's config directory: `%APPDATA%` on Windows,
/// otherwise `$XDG_CONFIG_HOME` or `~/.config`.
pub(crate) fn platform_directory(folder: &str) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(app_data) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(app_data).join(folder);
        }
        crate::instance::home_dir()
            .join("AppData")
            .join("Roaming")
            .join(folder)
    }
    #[cfg(not(windows))]
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(path) => PathBuf::from(path).join(folder),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
            .join(".config")
            .join(folder),
    }
}

pub fn file() -> PathBuf {
    directory().join("config.toml")
}

/// Config file path for `core`. In production this is always [`file`]; under
/// `cfg(test)`, phone tests scope their own `Core`s to a per-test temporary
/// directory so tests cannot collide on `phones.toml` / `connections.toml` in
/// the process-wide test config folder.
#[cfg_attr(not(test), allow(unused_variables))]
pub(crate) fn file_for(core: &Core) -> PathBuf {
    #[cfg(test)]
    if let Some(path) = crate::phones::config_file_for_test(core) {
        return path;
    }
    file()
}

/// Settings the warp board left behind when Daily replaced it: `boards`
/// is dropped and an `open_board` shortcut becomes `open_daily`, so a
/// config written for the board still loads, and the next save from
/// Settings writes it without them.
fn retire_board_settings(file: &mut toml::Value) {
    let Some(table) = file.as_table_mut() else {
        return;
    };
    table.remove("boards");
    if let Some(keys) = table.get_mut("keys").and_then(toml::Value::as_table_mut)
        && let Some(binding) = keys.remove("open_board")
    {
        keys.entry("open_daily").or_insert(binding);
    }
}

/// Parses a config file. An error names the line and column but never quotes
/// the file, which can hold keys.
pub(crate) fn parse_toml(text: &str, path: &Path) -> Result<toml::Value> {
    toml::from_str(text).map_err(|error| {
        let before = text
            .get(..error.span().map_or(0, |span| span.start))
            .unwrap_or("");
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        // Past the syntax, its message quotes a number that is too large.
        let problem = match toml::de::DeTable::parse(text) {
            Ok(_) => "a value that can't be read, such as a number that is too large",
            Err(_) => error.message(),
        };
        anyhow!("parsing {}:{line}:{column}: {problem}", path.display())
    })
}

/// The config file as TOML, with retired settings removed; empty when absent.
fn read_file(path: &Path) -> Result<toml::Value> {
    let text = match fs_err::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let mut file = parse_toml(&text, path)?;
    retire_board_settings(&mut file);
    Ok(file)
}

/// The settings at `path`, read with nothing written: at a start, on
/// every reload the config watcher makes, and by a reset
/// (`reset_usage_identity_at`). Under the save lock, so it reads no save
/// half made.
pub fn load(path: &Path) -> Result<Config> {
    let _save = lock_saves();
    load_locked(path)
}

pub const PROVIDER_HEADERS_FILE: &str = "api-keys/provider-headers.toml";
const PROVIDER_HEADERS_SKIPPED: &str = "Custom provider headers skipped";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProviderHeadersFile {
    providers: BTreeMap<String, ProviderHeaderEntry>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct ProviderHeaderEntry {
    origin: String,
    models_origin: Option<String>,
    headers: BTreeMap<String, String>,
}

pub fn provider_headers_path(config_path: &Path) -> PathBuf {
    config_path
        .with_file_name("api-keys")
        .join("provider-headers.toml")
}

fn is_link_or_reparse(path: &Path) -> bool {
    fs_err::symlink_metadata(path).is_ok_and(|meta| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            meta.file_type().is_symlink() || (meta.file_attributes() & 0x0400) != 0
        }
        #[cfg(not(windows))]
        {
            meta.file_type().is_symlink()
        }
    })
}

fn load_provider_headers(config_path: &Path, providers: &mut [Provider]) -> Result<Vec<String>> {
    for provider in providers.iter_mut() {
        provider.headers = crate::provider::CustomHeaders::default();
    }
    let path = provider_headers_path(config_path);
    if path.parent().is_some_and(is_link_or_reparse) || is_link_or_reparse(&path) {
        bail!(
            "reading {}: refusing symlinked {PROVIDER_HEADERS_FILE}",
            path.display()
        );
    }
    // Keep `path` for `config::unloaded` without quoting raw TOML secret values.
    let file: ProviderHeadersFile = load_side_file(&path).map_err(|_| {
        anyhow!(
            "reading {}: invalid {PROVIDER_HEADERS_FILE}",
            path.display()
        )
    })?;
    let mut skipped = Vec::new();
    for (id, entry) in file.providers {
        let mut valid = BTreeMap::new();
        for (raw_name, raw_value) in entry.headers {
            let (name, _) = river_pilot_harness::auth::custom_header(&raw_name, &raw_value)
                .with_context(|| format!("reading {}: provider `{id}`", path.display()))?;
            let canonical = name.as_str().to_owned();
            ensure!(
                !valid.contains_key(&canonical),
                "reading {}: duplicate header `{canonical}` for provider `{id}`",
                path.display()
            );
            valid.insert(canonical, raw_value.trim_matches([' ', '\t']).to_owned());
        }
        let Some(provider) = providers.iter_mut().find(|p| p.id == id) else {
            tracing::warn!(provider = %id, "{PROVIDER_HEADERS_FILE} names unknown provider; ignoring");
            continue;
        };
        ensure!(
            provider.is_custom(),
            "reading {}: provider `{id}` is a built-in preset; custom headers only apply to custom providers",
            path.display()
        );
        let origin_ok = crate::provider::valid_http_origin(&entry.origin)
            && crate::provider::same_origin(&entry.origin, &provider.base_url);
        let models_ok = match (
            entry.models_origin.as_deref(),
            provider.models.url.as_deref(),
        ) {
            (Some(m), _) if !crate::provider::valid_http_origin(m) => false,
            (_, None) => true,
            (Some(m), Some(u)) => crate::provider::same_origin(m, u),
            (None, Some(u)) => crate::provider::same_origin(&entry.origin, u),
        };
        if !origin_ok || !models_ok {
            tracing::warn!(
                provider = %id,
                "{PROVIDER_HEADERS_FILE}: skipping custom headers because origin does not match provider address"
            );
            skipped.push(id);
            continue;
        }
        provider.headers = crate::provider::CustomHeaders::from_map(valid);
    }
    Ok(skipped)
}

pub(crate) fn sync_provider_headers_notice(core: &Core, skipped: &[String]) {
    crate::errors::withdraw(core, PROVIDER_HEADERS_SKIPPED);
    if skipped.is_empty() {
        return;
    }
    let text = format!(
        "Custom headers for {} in {PROVIDER_HEADERS_FILE} were skipped because the configured origin does not match the provider's address. Update {PROVIDER_HEADERS_FILE} and save it again.",
        skipped.join(", ")
    );
    crate::errors::needs_you(core, PROVIDER_HEADERS_SKIPPED, &text);
}

fn load_side_files(config: &mut Config, path: &Path) -> Result<()> {
    config.provider_headers_skipped = load_provider_headers(path, &mut config.providers)?;
    config.worktree_timeout = WorktreeTimeout::load(path)?;
    config.steering = Steering::load(path)?;
    config.compaction = Compaction::load(path)?;
    config.ticks = Ticks::load(path)?;
    config.http = Http::load(path)?;
    config.send_after_turn = SendAfterTurn::load(path)?;
    config.auto_overflow_to_wallet = ProviderOverflow::load(path)?.auto_overflow_to_wallet;
    config.code_mode = CodeModeSetting::load(path)?.code_mode;
    config.review_effort = ReviewEffort::load(path)?;
    config.memory = Memory::load(path)?;
    config.memory_agent = MemoryAgent::load(path)?;
    config.worktree_cleanup = WorktreeCleanup::load(path)?;
    config.updates = Updates::load(path);
    config.composer = Composer::load(path)?;
    config.chat = Chat::load(path)?;
    config.chat_tables = ChatTables::load(path)?;
    config.chat_direction = ChatDirection::load(path)?;
    config.title_bar = TitleBar::load(path)?;
    config.sidebar = Sidebar::load(path)?;
    config.sidebar_tabs = SidebarTabs::load(path)?;
    config.background_replies = BackgroundReplies::load(path)?;
    config.web_links = WebLinks::load(path)?;
    config.pr_links = PrLinks::load(path)?;
    config.briefs = Briefs::load(path)?;
    config.status_bar = StatusBar::load(path)?;
    config.web_search = WebSearch::load(path)?;
    config.web_search_mode = WebSearchMode::load(path)?;
    config.host_access = HostAccess::load(path)?;
    config.shared_daemon = SharedDaemon::load(path)?;
    config.team_sharing = crate::team_sharing::TeamSharingConfig::load(path)?;
    config.next_message = NextMessage::selection(path)?;
    config.phones = Phones::load(path)?;
    config.connections = load_connections(path)?;
    config.phones_moving = connections_pending(path)?;
    config.phones_moved = phones_moved(path);
    config.hosted_relays = hosted_relays(path);
    Ok(())
}

fn load_locked(path: &Path) -> Result<Config> {
    let file = read_file(path)?;
    let file = config_value(
        with_env(Figment::from(Serialized::defaults(&file))).extract()?,
        "config",
    )?;
    let mut config =
        resolve_config(file, true).with_context(|| format!("loading {}", path.display()))?;
    config.worktrees.validate()?;
    load_side_files(&mut config, path)?;
    config.keybindings = crate::keybindings::load(path, &config.keys);
    config.keys = config.keybindings.legacy_keys();
    if !config.default_workspace.is_empty() {
        config.default_workspace = workspace_directory(&config.default_workspace)?
            .to_string_lossy()
            .into_owned();
    }
    Ok(config)
}

fn config_value(value: toml::Value, path: &str) -> Result<Value> {
    match value {
        toml::Value::Float(number) => {
            ensure!(number.is_finite(), "{path} must be finite");
            Ok(serde_json::to_value(number)?)
        }
        toml::Value::Table(table) => table
            .into_iter()
            .map(|(key, value)| {
                let value = config_value(value, &format!("{path}.{key}"))?;
                Ok((key, value))
            })
            .collect::<Result<serde_json::Map<_, _>>>()
            .map(Value::Object),
        toml::Value::Array(values) => values
            .into_iter()
            .enumerate()
            .map(|(index, value)| config_value(value, &format!("{path}[{index}]")))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        value => Ok(serde_json::to_value(value)?),
    }
}

fn env_default_model_set() -> bool {
    with_env(Figment::new())
        .extract_inner::<String>("defaultModel")
        .is_ok_and(|model| !model.trim().is_empty())
}

fn resolve_config(mut settings: Value, apply_env: bool) -> Result<Config> {
    migrate_context_windows(&mut settings)?;
    take_retired_remotes(&mut settings);
    drop_retired_endpoints(&mut settings);
    drop_retired_tables(&mut settings);
    drop_retired_dialect_flags(&mut settings);
    let defaults = Config::default();
    let mut base = serde_json::to_value(&defaults)?;
    let root = base.as_object_mut().expect("config object");
    root.remove("keys");
    root.remove("keybindings");
    root.remove("sendAfterTurn");
    root.remove("autoOverflowToWallet");
    root.remove("codeMode");
    root.remove("reviewEffort");
    root.remove("memory");
    root.remove("memoryAgent");
    root.remove("worktreeCleanup");
    root.remove("updates");
    root.remove("telemetry");
    root.remove("composer");
    root.remove("chat");
    root.remove("chatDirection");
    root.remove("chatTables");
    root.remove("titleBar");
    root.remove("sidebar");
    root.remove("sidebarTabs");
    root.remove("backgroundReplies");
    root.remove("webLinks");
    root.remove("prLinks");
    root.remove("briefs");
    root.remove("statusBar");
    root.remove("webSearch");
    root.remove("webSearchMode");
    root.remove("hostAccess");
    root.remove("sharedDaemon");
    root.remove("nextMessage");
    root.remove("phones");
    root.remove("connections");
    root.remove("phonesMoving");
    root.remove("phonesMoved");
    root.remove("hostedRelays");
    if let Some(models) = settings.get_mut("models").and_then(Value::as_object_mut) {
        for (model, entry) in models {
            let mut inherited = defaults.model_info(model);
            if let Some(tiers) = entry.get("contextWindows") {
                let tiers: Vec<u64> = serde_json::from_value(tiers.clone())
                    .with_context(|| format!("models.{model}.contextWindows"))?;
                inherited
                    .windows
                    .retain(|key, _| key.parse::<u64>().is_ok_and(|tier| tiers.contains(&tier)));
            }
            *entry = merge(serde_json::to_value(inherited)?, entry.take());
            base["models"]
                .as_object_mut()
                .expect("models object")
                .remove(model);
        }
    }
    let source = if settings.get("providers").is_some() {
        crate::provider::Source::Saved
    } else {
        crate::provider::Source::Defaults
    };
    // Older installers wrote one of these two bare IDs even when nobody
    // chose a model. Settings saves a provider-qualified ID for either one.
    // Check the file before merging in the current build's default; when a
    // distribution module overrides core's built-in default, ignore unchosen
    // bare installer values in memory without rewriting `config.toml` on disk,
    // while keeping explicit Settings picks and `RIVER_PILOT_CONFIG_*` env vars.
    let explicit = settings["defaultModel"].as_str().is_some_and(|model| {
        !model.trim().is_empty() && !matches!(model, "gpt-5.5" | "claude-opus-5-5")
    });
    let env_override =
        built_in_default_model() != CORE_DEFAULT_MODEL && apply_env && env_default_model_set();
    let mut legacy_default_model = None;
    if !env_override
        && built_in_default_model() != CORE_DEFAULT_MODEL
        && let Some(model) = settings["defaultModel"].as_str()
        && (model.trim().is_empty() || matches!(model, "gpt-5.5" | "claude-opus-5-5"))
    {
        legacy_default_model = Some(model.to_owned());
        if let Some(root) = settings.as_object_mut() {
            root.remove("defaultModel");
        }
    }
    let mut config: Config = from_config(merge(base, settings))?;
    config.default_model_explicit = explicit;
    config.legacy_default_model = legacy_default_model;
    config.provider_source = source;
    config.validate_models()?;
    crate::provider::validate(&config.providers)?;
    for (account, sign_in) in &config.sign_ins {
        sign_in.validate(account)?;
    }
    Ok(config)
}

/// Drops the model endpoint tables builds before providers wrote. Their
/// settings do not carry over: providers are set up afresh in Settings.
fn drop_retired_endpoints(settings: &mut Value) {
    let Some(root) = settings.as_object_mut() else {
        return;
    };
    for name in RETIRED_ENDPOINTS {
        if root.remove(name).is_some() {
            tracing::warn!(
                "ignoring the retired [{name}] settings; configure model providers in Settings"
            );
        }
    }
}

/// Top-level keys/tables of features this build does not have: `team` (Team
/// agents), `webSearchProvider` (legacy top-level search provider setting),
/// and legacy Connectors / Executive Assistant keys (`connectors`,
/// `executiveAssistant`, `executive_assistant`, `assistant`).
/// A file that still has one loads without it, and the next save drops it.
const RETIRED_TABLES: [(&str, &str); 6] = [
    ("team", "Team agents"),
    ("webSearchProvider", "legacy web search provider"),
    ("connectors", "Connectors"),
    ("executiveAssistant", "Executive Assistant"),
    ("executive_assistant", "Executive Assistant"),
    ("assistant", "Executive Assistant"),
];

fn drop_retired_tables(settings: &mut Value) {
    let Some(root) = settings.as_object_mut() else {
        return;
    };
    for (name, feature) in RETIRED_TABLES {
        if root.remove(name).is_some() {
            tracing::warn!(
                "ignoring the retired [{name}] settings; {feature} are not part of this build"
            );
        }
    }
}

/// Dialect flags that no longer exist, by their key: `serviceErrors`, now
/// that every provider's refusals in the service error shape are read. A
/// provider that still names one loads, and the next save drops it.
const RETIRED_DIALECT_FLAGS: [&str; 1] = ["serviceErrors"];

fn drop_retired_dialect_flags(settings: &mut Value) {
    let Some(providers) = settings.get_mut("providers").and_then(Value::as_array_mut) else {
        return;
    };
    for provider in providers {
        let owners = provider
            .get_mut("ownerDialects")
            .and_then(Value::as_object_mut)
            .into_iter()
            .flat_map(|owners| owners.values_mut());
        let dialects: Vec<&mut Value> = owners.collect();
        for dialect in dialects {
            if let Some(dialect) = dialect.as_object_mut() {
                for flag in RETIRED_DIALECT_FLAGS {
                    dialect.remove(flag);
                }
            }
        }
        if let Some(dialect) = provider.get_mut("dialect").and_then(Value::as_object_mut) {
            for flag in RETIRED_DIALECT_FLAGS {
                dialect.remove(flag);
            }
        }
    }
}

/// How a retired `[remotes.<name>]` entry reached its machine. `river-pilot
/// daemon <command> <name>` still honours it, so a daemon installed by the
/// build that wrote it is reached the same way.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct RetiredRemote {
    pub destination: Option<String>,
    pub ssh_options: Vec<String>,
}

/// The retired `[remotes.<name>]` entry in `path`, with the same
/// `RIVER_PILOT_CONFIG_*` overrides `load` applies, if either still names it.
pub fn retired_remote(path: &Path, name: &str) -> Result<Option<RetiredRemote>> {
    let file = read_file(path)?;
    let mut settings = config_value(
        with_env(Figment::from(Serialized::defaults(&file))).extract()?,
        "config",
    )?;
    let Some(mut retired) = take_retired_remotes(&mut settings) else {
        return Ok(None);
    };
    let Some(entry) = retired.get_mut(name).map(Value::take) else {
        return Ok(None);
    };
    from_config(entry)
        .map(Some)
        .with_context(|| format!("remotes.{name}"))
}

/// `[remotes.<name>]` configured per-thread ssh remotes, which attachment
/// replaced. A file from that build still loads with the table set aside,
/// and a save writes it back untouched, so a rollback to that build finds
/// its remotes, ssh options, and forwarding restrictions as they were.
fn take_retired_remotes(settings: &mut Value) -> Option<Value> {
    let retired = settings.as_object_mut()?.remove("remotes")?;
    tracing::info!(
        "keeping retired [remotes] settings aside; per-thread ssh remotes were replaced by attachment"
    );
    Some(retired)
}

fn migrate_context_windows(settings: &mut Value) -> Result<()> {
    let Some(root) = settings.as_object_mut() else {
        return Ok(());
    };
    let global = root
        .remove("contextWindows")
        .map(serde_json::from_value::<Vec<u64>>)
        .transpose()
        .context("legacy contextWindows must be a list of token counts")?;
    if let Some(tiers) = &global {
        ensure!(
            tiers.iter().all(|tier| *tier > 0),
            "legacy contextWindows must contain positive token counts"
        );
    }
    let defaults = Config::default();
    let mut migrated = global.is_some();
    if global.is_some() {
        let models = root
            .entry("models")
            .or_insert_with(|| serde_json::json!({}));
        let models = models.as_object_mut().context("models must be a table")?;
        for model in defaults.models.keys().map(String::as_str).chain(["*"]) {
            models.entry(model).or_insert_with(|| serde_json::json!({}));
        }
    }
    if let Some(models) = root.get_mut("models").and_then(Value::as_object_mut) {
        for (model, entry) in models {
            let entry = entry
                .as_object_mut()
                .with_context(|| format!("models.{model} must be a table"))?;
            let legacy = entry.remove("window");
            migrated |= legacy.is_some();
            ensure!(
                legacy.is_none() || !entry.contains_key("contextWindows"),
                "models.{model} cannot set both window and contextWindows; remove window"
            );
            if entry.contains_key("contextWindows") || (legacy.is_none() && global.is_none()) {
                continue;
            }
            let inherited = defaults.model_info(model);
            let default = legacy
                .map(serde_json::from_value::<u64>)
                .transpose()
                .with_context(|| format!("models.{model}.window must be a token count"))?
                .unwrap_or(inherited.context_windows[0]);
            let fallback = global.as_deref().unwrap_or(&inherited.context_windows[1..]);
            let mut tiers = vec![default];
            for tier in fallback {
                if !tiers.contains(tier) {
                    tiers.push(*tier);
                }
            }
            entry.insert("contextWindows".to_owned(), serde_json::json!(tiers));
        }
    }
    if migrated {
        static WARNING: std::sync::Once = std::sync::Once::new();
        WARNING.call_once(|| tracing::warn!("Legacy contextWindows/models.window migrated to models.<id>.contextWindows; global tiers are fallbacks after each model's default. Save settings to persist the migration."));
    }
    Ok(())
}

/// An ssh destination must be one word that ssh cannot read as an option.
pub fn validate_ssh_destination(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && !name.starts_with('-')
            && !name.contains([':', '/', '"', '\''])
            && !name.contains(char::is_whitespace),
        "Host {name:?} must be one word, such as an ssh alias or user@host, with no ':', '/', quotes, or leading '-'"
    );
    Ok(())
}

pub fn workspace_directory(path: &str) -> Result<PathBuf> {
    let path = Path::new(path.trim());
    ensure!(
        path.is_absolute(),
        "Choose an absolute path for the default working folder"
    );
    let path = fs_err::canonicalize(path)
        .with_context(|| format!("Opening working folder {}", path.display()))?;
    ensure!(
        path.is_dir(),
        "Working folder is not a directory: {}",
        path.display()
    );
    ensure!(
        path.parent().is_some(),
        "Choose a working folder, not the filesystem root"
    );
    Ok(path)
}

fn with_env(settings: Figment) -> Figment {
    settings.merge(
        Env::prefixed("RIVER_PILOT_CONFIG_")
            .ignore(&["DIR"])
            .map(|key| env_key(key.as_str()).into())
            .lowercase(false),
    )
}

pub fn env_key(key: &str) -> String {
    key.split("__")
        .map(|segment| {
            let mut out = String::new();
            let mut upper = false;
            for c in segment.chars() {
                if c == '_' {
                    upper = true;
                } else if upper {
                    out.extend(c.to_uppercase());
                    upper = false;
                } else {
                    out.push(c.to_ascii_lowercase());
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Watches River Pilot's settings files and reloads the settings when one changes
/// (`WatchedSettings`). Folders are watched, and events matched, with their
/// links resolved: macOS reports events under a folder's resolved path
/// (`/private/var/...` for `/var/...`), and a settings folder or file that is
/// a link (a dotfile manager's) changes where it leads. A change to any path
/// or folder on the way reconciles the watcher with where the settings lead
/// now (`Follower`), from scratch.
pub fn watch(core: &Core) -> Result<()> {
    let path = file_for(core);
    let directory = path.parent().context("config directory")?.to_path_buf();
    fs_err::create_dir_all(&directory)?;
    let settings = WatchedSettings::beside(&path);
    let watching = Arc::new(parking_lot::Mutex::new(Watching::new(settings.clone())));
    let follower = Follower::start(core, &path, &watching)?;
    // Stops the follower however the rest goes: dropped here with an error,
    // or later with the watcher.
    let stopper = FollowerHandle(follower.clone());
    let folders = crate::folder_watch::FolderWatch::start(on_event(core, &watching, &follower))?;
    // A probe that cannot be made leaves the watcher running: its watches by
    // path are not known to report, and the next one made makes it again.
    #[cfg(target_os = "macos")]
    let probe = Probe::new()
        .inspect_err(
            |error| tracing::warn!(%error, "the config watcher's probe folder could not be made"),
        )
        .ok();
    let mut slot = core.state.watcher.lock();
    let watcher = slot.insert(ConfigWatcher {
        #[cfg(target_os = "macos")]
        contents: Contents {
            watcher: None,
            made: 0,
            held: BTreeSet::new(),
            kept: None,
            roots: BTreeSet::new(),
            changed: false,
            refused: BTreeMap::new(),
            probe,
            core: core.clone(),
            watching: watching.clone(),
            follower: follower.clone(),
        },
        folders,
        #[cfg(test)]
        watching: watching.clone(),
        _follower: stopper,
    });
    let mut installed = install(
        watcher,
        &BTreeMap::new(),
        &BTreeSet::new(),
        &settings.folders,
        &BTreeMap::new(),
    );
    let reports = watching.lock().record(&mut installed);
    drop(slot);
    // A folder it cannot watch is reported, and the watcher runs on: it
    // watches the rest, and that folder once it can.
    for report in reports {
        crate::errors::report(core, None, &report);
    }
    // Something on the way moved while the watcher started: reconciled as
    // any other change.
    if installed.vanished || WatchedSettings::beside(&path) != settings {
        follower.request();
    }
    Ok(())
}

/// The config watcher (`watch`): its backends, and its hold on its follower.
pub struct ConfigWatcher {
    /// On macOS, the folders that hold settings files (`WatchFor::Contents`).
    #[cfg(target_os = "macos")]
    contents: Contents,
    /// Every other folder, each through a handle of its own on the folder
    /// (`folder_watch`): on macOS those that hold no settings file
    /// (`WatchFor::Names`), through kqueue; on Linux every folder, through
    /// inotify.
    folders: crate::folder_watch::FolderWatch,
    /// What its handlers match events against, for a test to hand them one.
    #[cfg(test)]
    watching: Arc<parking_lot::Mutex<Watching>>,
    /// Dropped with the watcher, it stops the follower.
    _follower: FollowerHandle,
}

impl ConfigWatcher {
    /// Returns once the watcher's backends have handed over every event the
    /// system had queued for them before the call: those of its own folder
    /// watch (`FolderWatch::drain`), and, on macOS, FSEvents', through a file
    /// made in its own folder (`Probe::barrier`).
    #[cfg(test)]
    pub(crate) fn drain(&mut self) {
        self.folders.drain();
        #[cfg(target_os = "macos")]
        {
            let running = self.contents.running();
            if !running.is_empty()
                && let Some(probe) = &self.contents.probe
            {
                probe.barrier(&running);
            }
        }
    }

    /// Returns once its own folder watch has handed over every event the
    /// system had queued for it before the call (`FolderWatch::drain`): how
    /// many events it had handed over by then.
    #[cfg(test)]
    pub(crate) fn drain_folders(&self) -> u64 {
        self.folders.drain()
    }

    /// What asks for a barrier of its own folder watch as `drain_folders`
    /// does, without the watcher (`FolderWatch::drainer`).
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn folder_drainer(&self) -> impl Fn() -> u64 + Send + use<> {
        self.folders.drainer()
    }

    /// How many events its own folder watch has handed over.
    #[cfg(test)]
    pub(crate) fn folder_events(&self) -> u64 {
        self.folders.handed()
    }

    /// What waits, without the watcher, until a barrier of its own folder
    /// watch is asked for after now (`FolderWatch::when_asked`).
    #[cfg(test)]
    pub(crate) fn when_drain_asked(&self) -> impl FnOnce() + Send + use<> {
        self.folders.when_asked()
    }

    /// The folders it watches, as recorded.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn installed(&self) -> BTreeMap<PathBuf, Watched> {
        self.watching.lock().installed.clone()
    }

    /// On Linux: the watches inotify holds, as the kernel lists them, the
    /// watches its folder watch claims and the paths claiming them, and the
    /// folders recorded watched (`FolderWatch::held`).
    #[cfg(all(test, target_os = "linux"))]
    #[allow(clippy::type_complexity)]
    pub(crate) fn held(
        &self,
    ) -> (
        BTreeSet<i32>,
        BTreeSet<i32>,
        BTreeSet<PathBuf>,
        BTreeSet<PathBuf>,
    ) {
        let (kernel, claimed, paths) = self.folders.held();
        let installed = self.watching.lock().installed.keys().cloned().collect();
        (kernel, claimed, paths, installed)
    }

    /// On macOS: the files in the probe's folder that show a watch reports,
    /// and the folder; none without a probe.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn probe_files(&self) -> Option<(PathBuf, Vec<String>)> {
        let probe = self.contents.probe.as_ref()?;
        Some((probe.folder.clone(), probe.started_files()))
    }

    /// How many events, other than reads, its handler was handed (`seen`).
    #[cfg(test)]
    pub(crate) fn events_seen(&self) -> u64 {
        self.watching.lock().seen
    }

    /// How many FSEvents watches it has made (`Contents`): none but on
    /// macOS.
    #[cfg(test)]
    pub(crate) fn watches_made(&self) -> u64 {
        #[cfg(target_os = "macos")]
        return self.contents.made;
        #[cfg(not(target_os = "macos"))]
        0
    }

    /// What waits, without the watcher, until its follower has run every
    /// pass asked for.
    #[cfg(test)]
    pub(crate) fn when_idle(&self) -> impl FnOnce() + use<> {
        let follower = self._follower.0.clone();
        move || follower.wait_idle()
    }

    /// Hands `event` to the watcher's handlers, as a backend would.
    #[cfg(test)]
    pub(crate) fn deliver(&self, core: &Core, event: &notify::Event) {
        let follower = self._follower.0.clone();
        seen(core, &self.watching, &|| follower.request(), event);
    }

    /// Has the backend stop watching `folder` without the watcher knowing,
    /// as events lost to an overflow may leave it.
    #[cfg(test)]
    pub(crate) fn lose_watch(&mut self, folder: &Path) {
        let watch = self
            .watching
            .lock()
            .installed
            .get(folder)
            .map(|watched| watched.watch);
        if let Some(watch) = watch {
            Backend::remove(self, folder, watch);
            self.made().ok();
        }
    }
}

/// On macOS, the folders that hold settings files (`WatchFor::Contents`),
/// through FSEvents, notify's backend there, which reports what is written
/// in the files in a folder, and watches a folder by its path. Its watch is
/// made afresh for the folders asked for whenever they change
/// (`Backend::made`), never changed in place: notify unwatches a path as it
/// resolves now, so a folder become a link since it was watched would take
/// the watch of the folder it leads to with it. notify does not say whether
/// a watch's stream started, so each watch watches a folder of its own as
/// well (`Probe`), and is known to report once a file made there comes
/// through it. A folder counts as held while a watch known to report
/// holds it: the last such watch is kept until the one made since reports,
/// so a watch made that never reports drops no folder watched.
#[cfg(target_os = "macos")]
struct Contents {
    /// The last watch made, while there are folders to watch, its number,
    /// and the folders notify took for it.
    watcher: Option<notify::RecommendedWatcher>,
    made: u64,
    held: BTreeSet<PathBuf>,
    /// The last watch known to report, its number and its folders, while
    /// the one made since is not.
    kept: Option<(notify::RecommendedWatcher, u64, BTreeSet<PathBuf>)>,
    /// The folders asked for, less any a watch made could not take.
    roots: BTreeSet<PathBuf>,
    /// They changed since the last watch was made, or it could not be made.
    changed: bool,
    /// Why the system refused each folder asked for that the last watch
    /// could not take (`Backend::refusal`).
    refused: BTreeMap<PathBuf, String>,
    /// The watches' own folder, and what has come through it; none while it
    /// cannot be made, when no watch is known to report.
    probe: Option<Arc<Probe>>,
    /// What a new watch's handler needs (`on_event`).
    core: Core,
    watching: Arc<parking_lot::Mutex<Watching>>,
    follower: Arc<Follower>,
}

/// Where the config watcher's watches are held: its backends
/// (`ConfigWatcher`), or a test's double.
pub(crate) trait Backend {
    /// Starts watching `folder` for `watch`. Returns what the watch holds,
    /// when the backend watches the folder itself; none when it watches the
    /// path, and starts only once the watches added are made (`made`).
    fn add(&mut self, folder: &Path, watch: WatchFor) -> std::io::Result<Option<FolderId>>;
    /// Stops watching `folder`, watched for `watch`.
    fn remove(&mut self, folder: &Path, watch: WatchFor);
    /// Makes the watches added and removed by path since the last call.
    fn made(&mut self) -> notify::Result<()>;
    /// Whether it holds a watch of `folder` for `watch`: one asked for, which
    /// the system took, and reports.
    fn holds(&self, folder: &Path, watch: WatchFor) -> bool;
    /// Why the system refused the watch of `folder` by its path, asked for
    /// before the last `made`; none if it did not, or it does not know yet.
    fn refusal(&self, folder: &Path, watch: WatchFor) -> Option<String> {
        let _ = (folder, watch);
        None
    }
}

impl Backend for ConfigWatcher {
    fn add(&mut self, folder: &Path, watch: WatchFor) -> std::io::Result<Option<FolderId>> {
        #[cfg(target_os = "macos")]
        if watch == WatchFor::Contents {
            self.contents.changed |= self.contents.roots.insert(folder.to_path_buf());
            return Ok(None);
        }
        let _ = watch;
        self.folders.add(folder).map(Some)
    }

    fn remove(&mut self, folder: &Path, watch: WatchFor) {
        #[cfg(target_os = "macos")]
        if watch == WatchFor::Contents {
            self.contents.changed |= self.contents.roots.remove(folder);
            return;
        }
        let _ = watch;
        self.folders.remove(folder);
    }

    fn made(&mut self) -> notify::Result<()> {
        #[cfg(target_os = "macos")]
        {
            // The watch kept goes once the last one made reports.
            if self.contents.reports() {
                self.contents.kept = None;
            }
            if std::mem::take(&mut self.contents.changed) {
                return self.contents.make();
            }
        }
        Ok(())
    }

    fn holds(&self, folder: &Path, watch: WatchFor) -> bool {
        #[cfg(target_os = "macos")]
        if watch == WatchFor::Contents {
            let contents = &self.contents;
            return (contents.reports() && contents.held.contains(folder))
                || contents
                    .kept
                    .as_ref()
                    .is_some_and(|(_, _, held)| held.contains(folder));
        }
        let _ = watch;
        self.folders.holds(folder)
    }

    fn refusal(&self, folder: &Path, watch: WatchFor) -> Option<String> {
        #[cfg(target_os = "macos")]
        if watch == WatchFor::Contents {
            return self.contents.refused.get(folder).cloned();
        }
        let _ = (folder, watch);
        None
    }
}

#[cfg(target_os = "macos")]
impl Contents {
    /// Whether the last watch made is known to report.
    fn reports(&self) -> bool {
        self.watcher.is_some()
            && self
                .probe
                .as_ref()
                .is_some_and(|probe| probe.started(self.made))
    }

    /// The numbers of the watches running: the last made, and one kept.
    #[cfg(test)]
    fn running(&self) -> Vec<u64> {
        let last = self.watcher.as_ref().map(|_| self.made);
        let kept = self.kept.as_ref().map(|(_, made, _)| *made);
        last.into_iter().chain(kept).collect()
    }

    /// Makes a watch of the folders asked for, in place of the last one
    /// made, and has a file made in its own folder (`Probe::start`), which
    /// shows it reports once it comes through. The last one, if known to
    /// report, is kept until this one is; one that is not goes. A folder the
    /// watch could not take is no longer asked for, so asking for it again
    /// makes the watch again. A watch that could not be made at all leaves
    /// those there were, and what they hold, and is made again by the next
    /// pass. The probe's folder, if gone, is made again first (or a probe
    /// made anew), so a watch made can be known to report.
    fn make(&mut self) -> notify::Result<()> {
        let made = self.made + 1;
        self.probe = self
            .probe
            .take()
            .filter(|probe| probe.ensure())
            .or_else(|| Probe::new().ok());
        match self.watch_roots(made) {
            Ok((watcher, held, refused)) => {
                if self.reports()
                    && let Some(last) = self.watcher.take()
                {
                    self.kept = Some((last, self.made, std::mem::take(&mut self.held)));
                }
                self.made = made;
                self.watcher = watcher;
                self.held = held;
                self.refused = refused;
                self.roots.retain(|folder| self.held.contains(folder));
                if self.watcher.is_some()
                    && let Some(probe) = &self.probe
                    && let Err(error) = probe.start(made)
                {
                    // Not known to report, as without a probe: the next watch
                    // made makes the probe's folder again.
                    tracing::warn!(%error, "the config watcher's probe could not be started");
                }
                Ok(())
            }
            Err(error) => {
                self.changed = true;
                Err(error)
            }
        }
    }

    /// A watch numbered `made` of the folders asked for and of the probe's
    /// folder, the folders asked for that it took, and why notify refused
    /// each other one.
    #[allow(clippy::type_complexity)]
    fn watch_roots(
        &self,
        made: u64,
    ) -> notify::Result<(
        Option<notify::RecommendedWatcher>,
        BTreeSet<PathBuf>,
        BTreeMap<PathBuf, String>,
    )> {
        use notify::Watcher;
        let mut held = BTreeSet::new();
        let mut refused = BTreeMap::new();
        if self.roots.is_empty() {
            return Ok((None, held, refused));
        }
        #[cfg(test)]
        if FAIL_NEXT_CONTENTS_WATCH.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(notify::Error::generic("a watch a test failed"));
        }
        let handler = on_event(&self.core, &self.watching, &self.follower);
        let mut watcher = notify::recommended_watcher(probe_handler(
            self.probe.clone(),
            made,
            handler,
            &self.follower,
        ))?;
        let mut paths = watcher.paths_mut();
        if let Some(probe) = &self.probe {
            paths.add(&probe.folder, notify::RecursiveMode::NonRecursive)?;
        }
        for folder in &self.roots {
            #[cfg(test)]
            if REFUSE_CONTENTS_ROOT
                .lock()
                .as_ref()
                .is_some_and(|refuse| refuse(folder))
            {
                refused.insert(folder.clone(), "a test refused it".to_owned());
                continue;
            }
            match paths.add(folder, notify::RecursiveMode::NonRecursive) {
                Ok(()) => {
                    held.insert(folder.clone());
                }
                Err(error) => {
                    refused.insert(folder.clone(), format!("{error:#}"));
                }
            }
        }
        paths.commit()?;
        Ok((Some(watcher), held, refused))
    }
}

/// For a test, on macOS: the next FSEvents watch made fails to be made
/// (`Contents::make`).
#[cfg(all(test, target_os = "macos"))]
pub(crate) static FAIL_NEXT_CONTENTS_WATCH: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// For a test, on macOS: whether notify refuses a folder asked for
/// (`Contents::watch_roots`), as it refuses one it cannot convert.
#[cfg(all(test, target_os = "macos"))]
pub(crate) static REFUSE_CONTENTS_ROOT: parking_lot::Mutex<Option<Refuses>> =
    parking_lot::Mutex::new(None);

/// What a test has notify refuse (`REFUSE_CONTENTS_ROOT`).
#[cfg(all(test, target_os = "macos"))]
pub(crate) type Refuses = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// For a test, on macOS: the next probe made fails to be made
/// (`Probe::new`).
#[cfg(all(test, target_os = "macos"))]
pub(crate) static FAIL_NEXT_PROBE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// For a test, on macOS: an FSEvents watch made makes no file to show it
/// reports (`Probe::start`), as one whose stream did not start.
#[cfg(all(test, target_os = "macos"))]
pub(crate) static HOLD_PROBE_START: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// On macOS, a folder of the config watcher's own that each of its FSEvents
/// watches watches with the folders asked for (`Contents`): a file made
/// there once a watch is made (`started-<number>`) shows, as it comes
/// through that watch, that it reports, and, for a test, one made later
/// (`barrier-<number>`) that a watch it comes through has handed over every
/// event the system had for it before then. FSEvents hands a watch's
/// events over in the order they happened.
#[cfg(target_os = "macos")]
struct Probe {
    /// The folder, resolved, as FSEvents reports it.
    folder: PathBuf,
    /// Removes the folder with the watcher.
    _made: tempfile::TempDir,
    /// What has come through: the number of the last watch known to report,
    /// and the last barrier through each watch, by its number.
    through: parking_lot::Mutex<(u64, BTreeMap<u64, u64>)>,
    /// Barriers asked for.
    #[cfg(test)]
    asked: std::sync::atomic::AtomicU64,
    /// Wakes a test waiting on a barrier.
    #[cfg(test)]
    arrived: parking_lot::Condvar,
}

#[cfg(target_os = "macos")]
impl Probe {
    fn new() -> std::io::Result<Arc<Self>> {
        #[cfg(test)]
        if FAIL_NEXT_PROBE.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("a probe a test failed"));
        }
        let made = tempfile::Builder::new()
            .prefix("river-pilot-config-watch")
            .tempdir()?;
        Ok(Arc::new(Self {
            folder: fs_err::canonicalize(made.path())?,
            _made: made,
            through: parking_lot::Mutex::new((0, BTreeMap::new())),
            #[cfg(test)]
            asked: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            arrived: parking_lot::Condvar::new(),
        }))
    }

    /// Makes its folder again if it is gone (deleted while the watcher ran);
    /// false if it cannot.
    fn ensure(&self) -> bool {
        fs_err::create_dir_all(&self.folder).is_ok()
    }

    /// Makes the file that shows the watch `made` reports, in place of any
    /// other watch's.
    fn start(&self, made: u64) -> std::io::Result<()> {
        #[cfg(test)]
        if HOLD_PROBE_START.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        let name = format!("started-{made}");
        fs_err::write(self.folder.join(&name), "")?;
        for entry in fs_err::read_dir(&self.folder)?.flatten() {
            let other = entry.file_name();
            if other
                .to_str()
                .is_some_and(|other| other.starts_with("started-") && *other != name)
            {
                fs_err::remove_file(entry.path()).ok();
            }
        }
        Ok(())
    }

    /// The files in its folder that show a watch reports.
    #[cfg(test)]
    fn started_files(&self) -> Vec<String> {
        let mut files: Vec<String> = fs_err::read_dir(&self.folder)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .filter(|name| name.starts_with("started-"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    }

    /// Whether the watch `made` is known to report.
    fn started(&self, made: u64) -> bool {
        self.through.lock().0 >= made
    }
}

/// The handler of the watch `made`: an event in the probe's folder is the
/// probe's, and the watch known to report asks for a pass, which counts the
/// folders it holds; any other goes to `handler`. Without a probe, every
/// event goes to `handler`.
#[cfg(target_os = "macos")]
fn probe_handler(
    probe: Option<Arc<Probe>>,
    made: u64,
    mut handler: impl FnMut(notify::Result<notify::Event>) + Send + 'static,
    follower: &Arc<Follower>,
) -> impl FnMut(notify::Result<notify::Event>) + Send + 'static {
    let follower = follower.clone();
    move |result| {
        if let Some(probe) = &probe
            && let Ok(event) = &result
            && !event.paths.is_empty()
            && event
                .paths
                .iter()
                .all(|path| path.parent() == Some(probe.folder.as_path()))
        {
            if probe.came(made, event) {
                follower.request();
            }
            return;
        }
        handler(result);
    }
}

#[cfg(target_os = "macos")]
impl Probe {
    /// Notes what `event`, reported by the watch `made`, shows came through
    /// it: its own start file (another watch's shows nothing of this one),
    /// and a barrier. Returns whether the watch is newly known to report.
    fn came(&self, made: u64, event: &notify::Event) -> bool {
        let mut through = self.through.lock();
        let mut started = false;
        for name in event
            .paths
            .iter()
            .filter_map(|path| path.file_name()?.to_str())
        {
            if name.strip_prefix("started-").and_then(|n| n.parse().ok()) == Some(made)
                && made > through.0
            {
                through.0 = made;
                started = true;
            }
            if let Some(barrier) = name.strip_prefix("barrier-").and_then(|n| n.parse().ok()) {
                let last = through.1.entry(made).or_insert(0);
                *last = (*last).max(barrier);
            }
        }
        #[cfg(test)]
        self.arrived.notify_all();
        started
    }

    /// Returns once each of the watches `running` has handed over every
    /// event the system had for it before the call: a file made now has come
    /// through each.
    #[cfg(test)]
    fn barrier(&self, running: &[u64]) {
        let barrier = self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let path = self.folder.join(format!("barrier-{barrier}"));
        if fs_err::write(&path, "").is_err() {
            return;
        }
        let mut through = self.through.lock();
        while running
            .iter()
            .any(|made| through.1.get(made).is_none_or(|last| *last < barrier))
        {
            self.arrived.wait(&mut through);
        }
        drop(through);
        fs_err::remove_file(path).ok();
    }
}

/// The handler of one of the config watcher's backends (`seen`).
fn on_event(
    core: &Core,
    watching: &Arc<parking_lot::Mutex<Watching>>,
    follower: &Arc<Follower>,
) -> impl FnMut(notify::Result<notify::Event>) + Send + 'static {
    let (core, watching, follower) = (core.clone(), watching.clone(), follower.clone());
    move |result| match result {
        Ok(event) => seen(&core, &watching, &|| follower.request(), &event),
        Err(error) => {
            let message =
                format!("The config watcher's file system watch reported a failure: {error:#}");
            if watching.lock().reported.insert(message.clone()) {
                crate::errors::report(&core, None, &message);
            }
        }
    }
}

/// What the config watcher does with one event a backend reports: a watch
/// it says the system ended is no longer counted, any path it renames,
/// removes or makes is noted (`Watching::note_ended`), it is matched against the
/// settings as last resolved (`WatchedSettings::handle`), and a pass is
/// asked for (`request`) where a watch ended, something on the way moved, or
/// a folder the watcher could not watch is still to watch. Events the
/// system dropped (`Rescan`) leave every watch unknown: each is made again,
/// and the settings are reloaded, by a pass.
pub(crate) fn seen(
    core: &Core,
    watching: &parking_lot::Mutex<Watching>,
    request: &dyn Fn(),
    event: &notify::Event,
) {
    #[cfg(test)]
    if !matches!(event.kind, notify::EventKind::Access(_)) {
        watching.lock().seen += 1;
    }
    if event.need_rescan() {
        {
            let mut watching = watching.lock();
            watching.forget_all();
            watching.unapplied = true;
        }
        request();
        return;
    }
    // Never held across a reload or the watcher, so a pass of the follower
    // waits on neither.
    let (settings, waits, ended) = {
        let mut watching = watching.lock();
        let ended = watching.note_ended(event);
        (
            watching.settings.clone(),
            watching.waits_on_a_watch(),
            ended,
        )
    };
    let handled = settings.handle(core, event);
    if handled != Handled::Reloaded && !matches!(event.kind, notify::EventKind::Access(_)) {
        // Not reloaded for: the next pass that finds the watcher where the
        // settings lead reloads them (`after_pass`).
        watching.lock().unapplied = true;
    }
    // A reload while a folder it could watch is not watched asks a pass to
    // watch it; a folder refused, and as it was then, is not asked again.
    if ended || handled == Handled::Moved || (handled == Handled::Reloaded && waits) {
        request();
    }
}

/// What a folder is, whatever its path: its device and inode. A folder
/// replaced under the same name is another folder, to watch again.
pub(crate) type FolderId = (u64, u64);

pub(crate) fn folder_id(folder: &Path) -> Option<FolderId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs_err::metadata(folder)
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        windows_file_id(folder, true)
    }
}

#[cfg(windows)]
pub(crate) fn windows_file_id_io(path: &Path, follow: bool) -> std::io::Result<FolderId> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        GetFileInformationByHandle,
    };

    let flags = if follow {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
    };
    // Open with `access_mode(0)` (metadata-only query): succeeds even on
    // unreadable/write-only files (e.g. `telemetry.toml` with read denied) and
    // preserves the real OS error kind (`PermissionDenied` vs `NotFound`).
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(flags)
        .open(path)?;
    // SAFETY: POD Win32 struct filled by `GetFileInformationByHandle`.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), index))
}

#[cfg(windows)]
pub(crate) fn windows_file_id(path: &Path, follow: bool) -> Option<FolderId> {
    windows_file_id_io(path, follow).ok()
}

/// Queries the NTFS `ChangeTime` (100ns ticks since 1601-01-01) via
/// `GetFileInformationByHandleEx(FileBasicInfo)` — the true Windows equivalent
/// of POSIX `st_ctime`, which updates whenever ACLs, ownership, or attributes
/// change (unlike `creation_time()`).
#[cfg(windows)]
fn windows_change_time(path: &Path, follow: bool) -> Option<u64> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FileBasicInfo,
        GetFileInformationByHandleEx,
    };

    let flags = if follow {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(flags)
        .open(path)
        .ok()?;
    // SAFETY: POD Win32 struct filled by `GetFileInformationByHandleEx(FileBasicInfo)`.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 || info.ChangeTime <= 0 {
        return None;
    }
    u64::try_from(info.ChangeTime).ok()
}

/// What a path is as the system shows it (`stat`): what it is, its owner,
/// mode, file flags (`file_flags`), size and times. Their change is a change
/// that may make the system answer otherwise: take a watch it refused
/// (`Refusal`), or a write it refused (`write_owed_usage`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    id: FolderId,
    mode: u32,
    owner: (u32, u32),
    flags: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

/// For a test: the file flags a path has, where it gives some (`FILE_FLAGS`).
#[cfg(test)]
pub(crate) type FlagsFor = Box<dyn Fn(&Path) -> Option<u64>>;

#[cfg(test)]
thread_local! {
    /// For a test, on this thread: the file flags a path has, in place of
    /// what the system reports (`file_flags`), where it gives some.
    pub(crate) static FILE_FLAGS: std::cell::RefCell<Option<FlagsFor>> =
        std::cell::RefCell::new(None);
}

/// The flags of a file or folder that refuse a write whatever its mode: on
/// macOS its `st_flags` (`chflags`: user and system immutable and
/// append-only, Finder's "Locked"); on Linux its immutable and append-only
/// attributes (`chattr +i`, `+a`), as `statx` reports them where the file
/// system does; none elsewhere, or where they cannot be read.
fn file_flags(path: &Path, metadata: &std::fs::Metadata, follow: bool) -> u64 {
    #[cfg(test)]
    if let Some(flags) = FILE_FLAGS.with(|hook| hook.borrow().as_ref().and_then(|hook| hook(path)))
    {
        return flags;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (path, follow);
        u64::from(std::os::macos::fs::MetadataExt::st_flags(metadata))
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{AtFlags, StatxAttributes, StatxFlags};
        let _ = metadata;
        let how = if follow {
            AtFlags::empty()
        } else {
            AtFlags::SYMLINK_NOFOLLOW
        };
        rustix::fs::statx(rustix::fs::CWD, path, how, StatxFlags::empty()).map_or(0, |statx| {
            (statx.stx_attributes
                & statx.stx_attributes_mask
                & (StatxAttributes::IMMUTABLE | StatxAttributes::APPEND))
                .bits()
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (path, metadata, follow);
        0
    }
}

/// A path's `Look`, or why it could not be read.
pub(crate) type Stat = Result<Look, std::io::ErrorKind>;

/// `path`'s `Stat`: through a link (`follow`), or of the link itself.
pub(crate) fn stat(path: &Path, follow: bool) -> Stat {
    let metadata = if follow {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata
            .map(|metadata| Look {
                id: (metadata.dev(), metadata.ino()),
                mode: metadata.mode(),
                owner: (metadata.uid(), metadata.gid()),
                flags: file_flags(path, &metadata, follow),
                size: metadata.size(),
                modified: (metadata.mtime(), metadata.mtime_nsec()),
                changed: (metadata.ctime(), metadata.ctime_nsec()),
            })
            .map_err(|error| error.kind())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata
            .map(|metadata| {
                let id = windows_file_id(path, follow).unwrap_or((0, 0));
                let mtime = metadata.last_write_time();
                let ctime =
                    windows_change_time(path, follow).unwrap_or_else(|| metadata.creation_time());
                Look {
                    id,
                    mode: metadata.file_attributes(),
                    owner: (0, 0),
                    flags: file_flags(path, &metadata, follow),
                    size: metadata.file_size(),
                    modified: (
                        (mtime / 10_000_000) as i64,
                        ((mtime % 10_000_000) * 100) as i64,
                    ),
                    changed: (
                        (ctime / 10_000_000) as i64,
                        ((ctime % 10_000_000) * 100) as i64,
                    ),
                }
            })
            .map_err(|error| error.kind())
    }
}

/// A folder the system refused to watch, as it was then (`stat`), and why,
/// reported once. A lasting refusal (permission denied, or a path notify
/// refuses) stands while the folder is as it was: it is not asked for again,
/// which is no change of its own and costs no pass, until anything about it
/// changes (its mode, its owner, what it is). Any other (a limit the system
/// reached) is asked for again by the next pass, which the next change seen
/// asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    stat: Stat,
    error: String,
    lasting: bool,
}

impl Refusal {
    /// Whether it stands for `folder` as it is now.
    fn stands(&self, folder: &Path) -> bool {
        self.lasting && self.stat == stat(folder, true)
    }
}

/// What a folder is watched for (`WatchedSettings`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WatchFor {
    /// Its entries and what is written in them: it holds a settings file,
    /// or a file a settings file's link leads to, which an editor may write
    /// in place. On macOS through FSEvents; on Linux through inotify
    /// (`folder_watch`).
    Contents,
    /// Its entries made, removed or renamed, and itself: it holds only links,
    /// folders, or a folder not made yet, none of which changes but by name.
    /// Through kqueue on macOS, one descriptor and nothing below it, and
    /// inotify on Linux (`folder_watch`).
    Names,
}

/// A folder the settings lead through, as resolved (`WatchedSettings`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wanted {
    /// What it was when resolved; none when it was gone by then.
    pub(crate) id: Option<FolderId>,
    pub(crate) watch: WatchFor,
}

/// A folder the watcher watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Watched {
    /// The folder the watch holds.
    pub(crate) id: FolderId,
    pub(crate) watch: WatchFor,
}

/// What the config watcher answers for as last resolved, and the folders it
/// watches: shared by its event handlers and its follower.
pub(crate) struct Watching {
    settings: WatchedSettings,
    /// The folders the watcher watches, as its backends hold them: those
    /// asked for, less any it could not watch, any whose folder changed
    /// while a watch by its path was made, and any its backend has since
    /// stopped watching.
    installed: BTreeMap<PathBuf, Watched>,
    /// Paths an event renamed, removed or made since the last pass, and
    /// every folder watched after events were dropped: a folder watched at
    /// or below one may no longer be watched as recorded (a watch the system
    /// ended, a watch on a folder since moved, or a watch by path), so the
    /// next pass watches it again.
    ended: BTreeSet<PathBuf>,
    /// The settings may not be those applied: resolved again without a
    /// reload since (a pass that found them elsewhere already), or an event
    /// seen that the handler did not reload for (one seen while something on
    /// the way was elsewhere, or could not be read). The next pass that finds
    /// the watcher where they lead reloads them (`after_pass`).
    unapplied: bool,
    /// The folders the system refused to watch (`Refusal`).
    refused: BTreeMap<PathBuf, Refusal>,
    /// The last failure to make the watches by path, as reported.
    made_failure: Option<String>,
    /// The backends' own failures reported, each once.
    reported: BTreeSet<String>,
    /// For a test: how many events (not reads) its handler was handed
    /// (`seen`), which a test's barrier waits to stop changing (`settle`).
    #[cfg(test)]
    seen: u64,
}

impl Watching {
    pub(crate) fn new(settings: WatchedSettings) -> Self {
        Self {
            settings,
            installed: BTreeMap::new(),
            ended: BTreeSet::new(),
            unapplied: false,
            refused: BTreeMap::new(),
            made_failure: None,
            reported: BTreeSet::new(),
            #[cfg(test)]
            seen: 0,
        }
    }

    /// Records what a pass of `install` did, and returns the failures to
    /// report: each folder newly refused, or refused for another reason, and
    /// a failure to make the watches by path other than the last reported.
    fn record(&mut self, installed: &mut Installed) -> Vec<String> {
        self.installed = std::mem::take(&mut installed.folders);
        // A watch the system ended while the pass ran is not one, whatever
        // the pass found of it: the next pass, which its event asked for,
        // watches it again.
        let ended: Vec<PathBuf> = self
            .installed
            .keys()
            .filter(|folder| self.ended.iter().any(|path| folder.starts_with(path)))
            .cloned()
            .collect();
        for folder in ended {
            self.installed.remove(&folder);
        }
        let mut reports = std::mem::take(&mut installed.reports);
        self.refused = std::mem::take(&mut installed.refused);
        if installed.made_failure != self.made_failure {
            reports.extend(installed.made_failure.clone());
            self.made_failure = installed.made_failure.clone();
        }
        reports
    }

    /// The folders watched, as recorded.
    #[cfg(test)]
    pub(crate) fn installed(&self) -> &BTreeMap<PathBuf, Watched> {
        &self.installed
    }

    /// Whether it watches `folder` as resolving asked (`wanted`).
    fn watches(&self, folder: &Path, wanted: &Wanted) -> bool {
        wanted.id.is_some_and(|id| {
            self.installed.get(folder)
                == Some(&Watched {
                    id,
                    watch: wanted.watch,
                })
        })
    }

    /// Whether it still waits on a folder it could watch: one not watched
    /// as resolving asked, other than one the system refused that is as it
    /// was then (`Refusal`), which it would refuse again.
    fn waits_on_a_watch(&self) -> bool {
        self.settings.folders.iter().any(|(folder, wanted)| {
            !self.watches(folder, wanted)
                && !self
                    .refused
                    .get(folder)
                    .is_some_and(|refusal| refusal.stands(folder))
        })
    }

    /// Notes each path `event` renames, removes or makes at or above a
    /// folder watched or to watch, before the event's handler asks for a
    /// pass (`ended`), and stops counting at once a watch the system ended
    /// (`RemoveKind::Other`, as a backend reports one ended, or a file
    /// system unmounted). Returns whether it noted one.
    fn note_ended(&mut self, event: &notify::Event) -> bool {
        use notify::EventKind::{Create, Modify, Remove};
        use notify::event::{ModifyKind::Name, RemoveKind};
        if !matches!(event.kind, Create(_) | Remove(_) | Modify(Name(_))) {
            return false;
        }
        if event.kind == Remove(RemoveKind::Other) {
            for path in &event.paths {
                self.installed.remove(path);
            }
        }
        let mut noted = false;
        for path in &event.paths {
            let under = |folder: &PathBuf| folder.starts_with(path);
            if self.installed.keys().any(under) || self.settings.folders.keys().any(under) {
                noted |= self.ended.insert(path.clone());
            }
        }
        noted
    }

    /// Notes every folder watched as no longer known to be (`ended`).
    fn forget_all(&mut self) {
        let installed: Vec<PathBuf> = self.installed.keys().cloned().collect();
        self.ended.extend(installed);
    }
}

/// What moving the watcher to a set of folders did (`install`).
struct Installed {
    /// The folders it now watches.
    folders: BTreeMap<PathBuf, Watched>,
    /// A folder asked for was gone or replaced by then.
    vanished: bool,
    /// The folders the system refuses to watch (`Refusal`).
    refused: BTreeMap<PathBuf, Refusal>,
    /// Each folder newly refused, or refused for another reason, to report.
    reports: Vec<String>,
    /// The failure to make the watches by path, if they could not be.
    made_failure: Option<String>,
}

/// Notes in `done` that the system refused to watch `folder`, as `stat`
/// showed it before it was asked, and why (`Refusal`): reported unless it
/// was refused for that reason before (`refused`).
fn refuse(
    done: &mut Installed,
    refused: &BTreeMap<PathBuf, Refusal>,
    folder: &Path,
    stat: Stat,
    (error, lasting): (String, bool),
) {
    if refused.get(folder).map(|refusal| &refusal.error) != Some(&error) {
        done.reports.push(format!(
            "The config watcher cannot watch {} ({error}): changes there are not noticed until it can.",
            folder.display()
        ));
    }
    done.refused.insert(
        folder.to_path_buf(),
        Refusal {
            stat,
            error,
            lasting,
        },
    );
}

/// Moves `backend` from the folders `installed` to `wanted`, by what each
/// folder is and how it is watched, not its name: one replaced since it was
/// watched is watched again, as is one whose watch has `ended`. A folder
/// watched through a handle of its own is recorded as the folder that handle
/// holds. One watched by its path (FSEvents, which starts at `made`) is
/// recorded only when the backend holds it once made, and its path leads to
/// the same folder before it is watched and after; one replaced in between
/// is unwatched, and watched again by the next pass. Whatever the backend
/// does not hold once made (a watch it could not take, or one its system
/// ended meanwhile) is not recorded, and is asked for again by the next
/// pass, except a folder the system refused (`Refusal`), asked for again only
/// once something about it changed.
fn install(
    backend: &mut impl Backend,
    installed: &BTreeMap<PathBuf, Watched>,
    ended: &BTreeSet<PathBuf>,
    wanted: &BTreeMap<PathBuf, Wanted>,
    refused: &BTreeMap<PathBuf, Refusal>,
) -> Installed {
    let mut done = Installed {
        folders: installed.clone(),
        vanished: false,
        refused: BTreeMap::new(),
        reports: Vec::new(),
        made_failure: None,
    };
    for (folder, watched) in installed {
        let still = Wanted {
            id: Some(watched.id),
            watch: watched.watch,
        };
        if !ended.contains(folder) && wanted.get(folder) == Some(&still) {
            continue;
        }
        // A folder gone, another one at its path, one watched another way
        // now, or a watch ended: whatever the backend still has of it goes,
        // so it is made again from scratch.
        done.folders.remove(folder);
        backend.remove(folder, watched.watch);
    }
    let mut by_path = Vec::new();
    for (folder, want) in wanted {
        if done.folders.contains_key(folder) {
            continue;
        }
        let now = stat(folder, true);
        if let Some(refusal) = refused.get(folder)
            && refusal.lasting
            && refusal.stat == now
        {
            done.refused.insert(folder.clone(), refusal.clone());
            continue;
        }
        let before = folder_id(folder);
        #[cfg(test)]
        following_step(&Following::BeforeAdd(folder.clone()));
        match backend.add(folder, want.watch) {
            Ok(Some(id)) => {
                #[cfg(test)]
                following_step(&Following::Added(folder.clone()));
                // Replaced since the settings were resolved: resolved again,
                // they lead to the folder now there.
                done.vanished |= want.id != Some(id);
                done.folders.insert(
                    folder.clone(),
                    Watched {
                        id,
                        watch: want.watch,
                    },
                );
            }
            Ok(None) => by_path.push((folder, *want, before, now)),
            // Gone, or replaced while it was watched by its path: resolved
            // again, the settings lead elsewhere, or it is back to watch.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => done.vanished = true,
            Err(error) => {
                done.vanished |= !folder.exists();
                let lasting = error.kind() == std::io::ErrorKind::PermissionDenied;
                refuse(
                    &mut done,
                    refused,
                    folder,
                    now,
                    (error.to_string(), lasting),
                );
            }
        }
    }
    if let Err(error) = backend.made() {
        done.made_failure = Some(format!(
            "The config watcher could not watch its settings folders ({error:#}): changes there are not noticed until it can."
        ));
    }
    done.folders
        .retain(|folder, watched| backend.holds(folder, watched.watch));
    let mut replaced = false;
    for (folder, want, before, now) in by_path {
        #[cfg(test)]
        following_step(&Following::Added(folder.clone()));
        if !backend.holds(folder, want.watch) {
            if let Some(error) = backend.refusal(folder, want.watch) {
                // notify refuses a path it cannot take, for good.
                refuse(&mut done, refused, folder, now, (error, true));
            }
            done.vanished |= !folder.exists();
            continue;
        }
        match (before, folder_id(folder)) {
            (Some(before), Some(after)) if before == after => {
                done.vanished |= want.id != Some(after);
                done.folders.insert(
                    folder.clone(),
                    Watched {
                        id: after,
                        watch: want.watch,
                    },
                );
            }
            _ => {
                done.vanished = true;
                replaced = true;
                backend.remove(folder, want.watch);
            }
        }
    }
    if replaced && let Err(error) = backend.made() {
        done.made_failure = Some(format!(
            "The config watcher could not watch its settings folders ({error:#}): changes there are not noticed until it can."
        ));
    }
    done
}

/// What a pass of reconciling did (`reconcile`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pass {
    /// The watcher watches where the settings lead, and they lead there
    /// still: they are reloaded.
    Settled,
    /// The settings lead where the watcher was moved to, but it does not
    /// know yet that it watches every folder there: a watch it made is not
    /// known to report (`Contents`), or could not be made. They are reloaded
    /// if they may not be those applied. A later pass settles once the
    /// watch reports, which asks for it, or the folders to watch change; a
    /// watch that never reports is made again only when they change.
    Unconfirmed,
    /// They lead elsewhere already, or a folder to watch was gone: another
    /// pass follows.
    Again,
    /// The watcher watched where they lead already, or is gone.
    Unchanged,
}

/// One pass of reconciling the config watcher with where the settings lead
/// now (`reconcile_backend`), on the watcher's own backends.
fn reconcile(core: &Core, path: &Path, watching: &parking_lot::Mutex<Watching>) -> Pass {
    let mut slot = core.state.watcher.lock();
    let Some(watcher) = slot.as_mut() else {
        return Pass::Unchanged;
    };
    let (pass, reports) = reconcile_backend(watcher, path, watching);
    drop(slot);
    for report in reports {
        crate::errors::report(core, None, &report);
    }
    pass
}

/// One pass of reconciling `backend` with where the settings of the config
/// file at `path` lead now: they are resolved from scratch, and the folders
/// that resolving asks for are compared, by what each folder is, with those
/// watched, the ones no longer asked for unwatched and the new ones watched.
/// A folder at or below a path renamed, removed or made since the last pass
/// (`Watching::ended`) is no longer counted as watched, and is watched
/// again. The settings are then resolved once more: leading there still, the
/// pass is settled, and the settings are reloaded, so they apply only once
/// the watcher watches where they lead, and a change made there after they
/// apply is noticed, while one made during the pass is read by that reload.
/// Leading elsewhere already (a link moved meanwhile, whose own event was
/// matched against the folders watched before), or with a folder gone or
/// replaced when it asked for it, another pass follows.
pub(crate) fn reconcile_backend(
    backend: &mut impl Backend,
    path: &Path,
    watching: &parking_lot::Mutex<Watching>,
) -> (Pass, Vec<String>) {
    let next = WatchedSettings::beside(path);
    #[cfg(test)]
    following_step(&Following::Resolved);
    let (installed, ended, refused) = {
        let mut current = watching.lock();
        let noted = std::mem::take(&mut current.ended);
        if noted.is_empty() && next == current.settings && !current.waits_on_a_watch() {
            return (Pass::Unchanged, Vec::new());
        }
        // A watch ended is no longer one, before the pass makes it again.
        let ended: BTreeSet<PathBuf> = current
            .installed
            .keys()
            .filter(|folder| noted.iter().any(|path| folder.starts_with(path)))
            .cloned()
            .collect();
        let installed = current.installed.clone();
        current
            .installed
            .retain(|folder, _| !ended.contains(folder));
        // What an event is noted against from here on (`note_ended`); not
        // reloaded yet.
        current.settings = next.clone();
        current.unapplied = true;
        (installed, ended, current.refused.clone())
    };
    let mut installed = install(backend, &installed, &ended, &next.folders, &refused);
    let reports = watching.lock().record(&mut installed);
    #[cfg(test)]
    following_step(&Following::Installed);
    // Settled once it records every folder the settings lead through: one
    // not yet known to be watched (a watch not known to report, or one that
    // could not be made) is counted by a later pass, which its report or the
    // next change asks for.
    let leads = !installed.vanished && WatchedSettings::beside(path) == next;
    let settled = leads && !watching.lock().waits_on_a_watch();
    #[cfg(test)]
    {
        let (folders, names) = {
            let watching = watching.lock();
            let names = watching.installed.values();
            (
                watching
                    .installed
                    .iter()
                    .map(|(folder, watched)| (folder.clone(), watched.id))
                    .collect(),
                names
                    .filter(|watched| watched.watch == WatchFor::Names)
                    .count(),
            )
        };
        following_step(&Following::Ended {
            folders,
            names,
            settled,
        });
    }
    let pass = match (leads, settled) {
        (_, true) => Pass::Settled,
        (true, false) => Pass::Unconfirmed,
        (false, _) => Pass::Again,
    };
    (pass, reports)
}

/// What a pass does once reconciled (`reconcile`): reloads the settings
/// once the watcher watches where they lead (`Pass::Settled`), and where it
/// watches there as far as it can yet, or watched there already, if they may
/// not be those applied (`Watching::unapplied`); a pass that only asked for a
/// watch the system refuses again reloads nothing. Whatever it found, it
/// writes an off held in memory if the path takes it now
/// (`write_owed_usage`): a pass follows each change that may let it
/// through, a folder's permissions among them.
pub(crate) fn after_pass(core: &Core, pass: Pass, watching: &parking_lot::Mutex<Watching>) {
    let reload_now = {
        let mut watching = watching.lock();
        let now = match pass {
            Pass::Settled => true,
            Pass::Unconfirmed | Pass::Unchanged => watching.unapplied,
            Pass::Again => false,
        };
        if now {
            // Before the settings are read: an event seen meanwhile owes
            // another reload.
            watching.unapplied = false;
        }
        now
    };
    if reload_now {
        reload(core);
    }
}

/// The one thread that reconciles a config watcher with where the settings
/// lead (`reconcile`), for as long as the watcher lives. A change seen asks
/// for a pass, and it runs a pass while one is asked for: passes merge, one
/// running and one asked for at most, each following a change seen, never a
/// timer or a count. On a thread of its own: a backend cannot change its
/// folders from its own event handler, where a change is seen (each waits
/// for that handler to return).
struct Follower {
    core: Core,
    path: PathBuf,
    watching: Arc<parking_lot::Mutex<Watching>>,
    state: parking_lot::Mutex<FollowerState>,
    wake: parking_lot::Condvar,
    /// Wakes a test waiting for the follower to be idle (`wait_idle`).
    #[cfg(test)]
    idle: parking_lot::Condvar,
}

#[derive(Default)]
struct FollowerState {
    /// A pass is asked for.
    asked: bool,
    /// The watcher is gone.
    stopped: bool,
    /// A pass is running.
    #[cfg(test)]
    running: bool,
}

impl Follower {
    fn start(
        core: &Core,
        path: &Path,
        watching: &Arc<parking_lot::Mutex<Watching>>,
    ) -> Result<Arc<Self>> {
        let follower = Arc::new(Self {
            core: core.clone(),
            path: path.to_path_buf(),
            watching: watching.clone(),
            state: parking_lot::Mutex::new(FollowerState::default()),
            wake: parking_lot::Condvar::new(),
            #[cfg(test)]
            idle: parking_lot::Condvar::new(),
        });
        let worker = follower.clone();
        #[cfg(test)]
        following_step(&Following::Spawning);
        std::thread::Builder::new()
            .name("river-pilot-config-follow".into())
            .spawn(move || {
                let followed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    while worker.next() {
                        worker.pass();
                    }
                }));
                if followed.is_err() {
                    // A pass that panicked ends the follower, as the
                    // watcher's end does, so nothing waits on it.
                    {
                        let mut state = worker.state.lock();
                        state.stopped = true;
                        #[cfg(test)]
                        {
                            state.running = false;
                        }
                    }
                    #[cfg(test)]
                    worker.idle.notify_all();
                    error!("the config watcher stopped following its settings after an internal error");
                    crate::errors::needs_you(
                        &worker.core,
                        "Settings changes not followed",
                        "River Pilot stopped noticing changes to its settings files after an internal error. Restart River Pilot to follow them again; the details are in the daemon log.",
                    );
                }
                // The core it holds goes before the thread ends.
                drop(worker);
                #[cfg(test)]
                following_step(&Following::Exiting);
            })?;
        Ok(follower)
    }

    /// Asks for a pass.
    fn request(&self) {
        #[cfg(test)]
        following_step(&Following::Asking);
        self.state.lock().asked = true;
        self.wake.notify_one();
        #[cfg(test)]
        following_step(&Following::Asked);
    }

    /// Runs one pass (`reconcile`, `after_pass`).
    fn pass(&self) {
        let pass = reconcile(&self.core, &self.path, &self.watching);
        if pass == Pass::Again {
            self.request();
        }
        after_pass(&self.core, pass, &self.watching);
        #[cfg(test)]
        following_step(&Following::Passed);
    }

    /// Waits until a pass is asked for, and takes it; false once the watcher
    /// is gone.
    fn next(&self) -> bool {
        let mut state = self.state.lock();
        #[cfg(test)]
        {
            state.running = false;
            self.idle.notify_all();
        }
        while !state.asked && !state.stopped {
            self.wake.wait(&mut state);
        }
        if state.stopped {
            return false;
        }
        state.asked = false;
        #[cfg(test)]
        {
            state.running = true;
        }
        true
    }

    /// Waits until no pass is asked for or running, or the watcher is gone.
    #[cfg(test)]
    fn wait_idle(&self) {
        let mut state = self.state.lock();
        while (state.asked || state.running) && !state.stopped {
            self.idle.wait(&mut state);
        }
    }
}

/// The config watcher's hold on its follower: dropping it stops the
/// follower.
struct FollowerHandle(Arc<Follower>);

impl Drop for FollowerHandle {
    fn drop(&mut self) {
        self.0.state.lock().stopped = true;
        self.0.wake.notify_one();
        #[cfg(test)]
        self.0.idle.notify_all();
    }
}

/// A test's hook into the config watcher's follower (`Follower`), called at
/// each step, from whichever thread takes it.
#[cfg(test)]
pub(crate) static FOLLOWING: parking_lot::Mutex<Option<FollowingHook>> =
    parking_lot::Mutex::new(None);

/// A test's hook into the steps of the follower (`FOLLOWING`).
#[cfg(test)]
pub(crate) type FollowingHook = Arc<dyn Fn(&Following) + Send + Sync>;

/// A step of the config watcher's follower, for a test (`FOLLOWING`).
#[cfg(test)]
pub(crate) enum Following {
    /// A follower thread is about to start.
    Spawning,
    /// A follower thread ends, holding nothing.
    Exiting,
    /// A pass is about to be asked for.
    Asking,
    /// A pass was asked for.
    Asked,
    /// A pass resolved where the settings lead, and has not moved the watcher.
    Resolved,
    /// A pass is about to have a backend watch this folder.
    BeforeAdd(PathBuf),
    /// A backend has opened this folder to watch it, and has not watched it
    /// yet (`folder_watch`).
    Opened(PathBuf),
    /// On Linux, the folder watch's thread woke from its wait, and has read
    /// neither its wake nor which barriers are asked for (`folder_watch`).
    #[cfg(target_os = "linux")]
    Polled,
    /// A pass has had a backend watch this folder, and has not read what
    /// the folder is since.
    Added(PathBuf),
    /// A pass moved the watcher, and has not resolved the settings again.
    Installed,
    /// A pass ends watching `folders`, each the folder it was when watched,
    /// `names` of them for their names only (`WatchFor::Names`), the
    /// settings leading there still (`settled`) or not.
    Ended {
        folders: Vec<(PathBuf, FolderId)>,
        names: usize,
        settled: bool,
    },
    /// A pass has run, and written an owed off if it could.
    Passed,
}

#[cfg(test)]
pub(crate) fn following_step(step: &Following) {
    let hook = FOLLOWING.lock().clone();
    if let Some(hook) = hook {
        hook(step);
    }
}

/// What the config watcher answers for: every settings file, every link on
/// the way to the settings folder or to a settings file's own file, and the
/// folders all of them are in, resolved. Where a folder on the way is not
/// there yet, the nearest folder that is stands in for it. Each folder
/// watched is watched in turn from the folder it is in, and its own path is
/// answered for too: a folder renamed, removed or replaced, or the one it is
/// in, is a change to where the settings lead. A folder that holds a
/// settings file is watched for what is written in it; any other only for
/// its names (`WatchFor`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WatchedSettings {
    /// The config file they were resolved for.
    config: PathBuf,
    /// Each entry whose change is a change to the settings or to where they
    /// lead: the settings files in the settings folder, each link on the way
    /// to the settings folder, each link from a settings file and the file it
    /// leads to, and the first missing folder on the way to any of them.
    /// Their folders are resolved; the last part of each is as its folder
    /// lists it, when it is there.
    paths: BTreeSet<PathBuf>,
    /// The folders to watch, resolved, each with what it was when resolved
    /// (`FolderId`) and what it is watched for: those the paths are in, and
    /// the folder each of those is in. A change to a folder's own path is a
    /// change to where the settings lead, never to the settings.
    folders: BTreeMap<PathBuf, Wanted>,
    /// The folders that hold a path not there yet: a file made in one, under
    /// any spelling, may be it.
    absent: BTreeSet<PathBuf>,
    /// Where each settings file ends, through its links, when it is there:
    /// links that trade where they lead change no path or folder watched,
    /// but which file each setting is read from. A file replaced where it
    /// ends is a change to what is written there, which its folder's watch
    /// reports.
    ends: BTreeMap<PathBuf, Option<PathBuf>>,
}

impl WatchedSettings {
    /// The settings files of the config file at `path`, as their folder and
    /// any links in it lead now, resolved from scratch.
    pub(crate) fn beside(path: &Path) -> Self {
        let mut settings = Self {
            config: path.to_path_buf(),
            paths: BTreeSet::new(),
            folders: BTreeMap::new(),
            absent: BTreeSet::new(),
            ends: BTreeMap::new(),
        };
        let Some(directory) = path.parent() else {
            return settings;
        };
        // The settings folder, through each link to it. One that is not
        // there yet has no files to follow; its making is watched for.
        if let Some(folder) = settings.follow(directory, None) {
            settings.want(&folder, WatchFor::Contents);
            for file in [
                path.to_path_buf(),
                crate::keybindings::file(path),
                SendAfterTurn::path(path),
                ProviderOverflow::path(path),
                CodeModeSetting::path(path),
                ReviewEffort::path(path),
                Memory::path(path),
                MemoryAgent::path(path),
                WorktreeCleanup::path(path),
                Updates::path(path),
                Composer::path(path),
                Chat::path(path),
                ChatTables::path(path),
                ChatDirection::path(path),
                TitleBar::path(path),
                Sidebar::path(path),
                SidebarTabs::path(path),
                BackgroundReplies::path(path),
                WebLinks::path(path),
                PrLinks::path(path),
                Briefs::path(path),
                StatusBar::path(path),
                WebSearch::path(path),
                WebSearchMode::path(path),
                HostAccess::path(path),
                SharedDaemon::path(path),
                crate::team_sharing::TeamSharingConfig::path(path),
                NextMessage::path(path),
                Phones::path(path),
                connections_path(path),
                crate::iroh_hosts::path_beside(path),
                crate::iroh_hosts::links_path_beside(path),
                Steering::path(path),
                Compaction::path(path),
                Ticks::path(path),
                Http::path(path),
                provider_headers_path(path),
            ] {
                if let Ok(rel) = file.strip_prefix(directory) {
                    if let Some(sub) = rel.parent().filter(|p| !p.as_os_str().is_empty()) {
                        settings.follow(&folder.join(sub), None);
                    }
                    let target = folder.join(rel);
                    let end = settings.follow(&target, Some(WatchFor::Contents));
                    settings.ends.insert(target, end);
                }
            }
        }
        // Each folder is watched from the one it is in, where its renaming,
        // removal or making shows; its own watch shows them too, and the
        // folder above's own (once each, not further up).
        let held: Vec<PathBuf> = settings.folders.keys().cloned().collect();
        for folder in held {
            if let Some(above) = folder.parent() {
                settings.want(above, WatchFor::Names);
            }
        }
        for (folder, wanted) in &mut settings.folders {
            wanted.id = folder_id(folder);
        }
        settings
    }

    /// Watches `folder` for `watch`, or for its contents if anything wants
    /// them.
    fn want(&mut self, folder: &Path, watch: WatchFor) {
        let wanted = self
            .folders
            .entry(folder.to_path_buf())
            .or_insert(Wanted { id: None, watch });
        if watch == WatchFor::Contents {
            wanted.watch = WatchFor::Contents;
        }
    }

    /// Follows `path` through each link it is, recording each link, and,
    /// with `end`, the path it ends at, each with its folder, which is
    /// watched for `end` (`Names` for a link's); a path not there yet is
    /// recorded too, so its making is a change. Returns where it
    /// ends, resolved, when that is there. Each step's folder is resolved as
    /// the system does (`canonicalize`, as the settings writer resolves a
    /// link); only the last part is followed by hand, so a link there is seen
    /// as a link. A link further up (macOS's `/var`, a home folder that is a
    /// link) is resolved, and not watched for a repointing. A folder on the
    /// way that is not there is watched for from the nearest one that is.
    fn follow(&mut self, path: &Path, end: Option<WatchFor>) -> Option<PathBuf> {
        // The entries this path has led through, its own way: a loop of links
        // ends where it comes back, however it comes back, through a link
        // inside where another leads (`follow_inside`) or a folder missing on
        // the way (`missing`), as the system ends it (ELOOP). Each path is
        // followed to its own end, through links other paths lead through
        // too, so where each settings file ends is its own (`ends`).
        self.follow_through(path, end, &mut BTreeSet::new())
    }

    /// `follow`, with the entries this path has led through so far (`through`).
    fn follow_through(
        &mut self,
        path: &Path,
        end: Option<WatchFor>,
        through: &mut BTreeSet<PathBuf>,
    ) -> Option<PathBuf> {
        let mut at = path.to_path_buf();
        loop {
            let Some(name) = at.file_name().map(std::ffi::OsStr::to_os_string) else {
                // A path ending in `..` names a folder, never a link.
                return fs_err::canonicalize(&at).ok();
            };
            let Ok(folder) = fs_err::canonicalize(folder_of(&at)) else {
                self.missing(folder_of(&at), through);
                return None;
            };
            let here = folder.join(listed_name(&folder, &name));
            let link = fs_err::read_link(&here).ok();
            let there = link.is_some() || fs_err::symlink_metadata(&here).is_ok();
            if link.is_some() || end.is_some() || !there {
                if !through.insert(here.clone()) {
                    return (link.is_none() && there).then_some(here);
                }
                self.paths.insert(here.clone());
                if !there {
                    self.absent.insert(folder.clone());
                }
                // A link changes only by name; what a settings file is or
                // will be may be written in place.
                let watch = match (&link, end) {
                    (None, Some(watch)) => watch,
                    _ => WatchFor::Names,
                };
                self.want(&folder, watch);
            }
            match link {
                Some(target) => {
                    // A link inside where it leads moves the settings as
                    // much as the link itself.
                    self.follow_inside(&folder, &target, through);
                    at = folder.join(target);
                }
                None => return there.then_some(here),
            }
        }
    }

    /// Follows each link inside `target`, where a link in `folder` leads, on
    /// the way to its last part (`x` in `../x/river-pilot`): each is recorded, its
    /// folder watched for its names, and where it leads followed in turn, so
    /// repointing it is a change as repointing the link is.
    fn follow_inside(&mut self, folder: &Path, target: &Path, through: &mut BTreeSet<PathBuf>) {
        let Some(inside) = target.parent() else {
            return;
        };
        let mut on = folder.to_path_buf();
        for part in inside.components() {
            on.push(part);
            if matches!(part, std::path::Component::Normal(_))
                && fs_err::symlink_metadata(&on)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink())
            {
                self.follow_through(&on, None, through);
            }
        }
    }

    /// For `folder`, which does not resolve, follows the first folder missing
    /// on the way to it from the nearest folder that is there: its making (or
    /// where it leads, if it is a link to nothing yet) is a change, after
    /// which the settings are resolved again, one folder further.
    fn missing(&mut self, folder: &Path, through: &mut BTreeSet<PathBuf>) {
        let mut first = folder;
        while first.file_name().is_some() {
            let up = folder_of(first);
            if fs_err::canonicalize(up).is_ok() {
                self.follow_through(first, Some(WatchFor::Names), through);
                return;
            }
            first = up;
        }
    }

    /// The folders the watcher watches for these settings.
    #[cfg(test)]
    pub(crate) fn folders(&self) -> Vec<&PathBuf> {
        self.folders.keys().collect()
    }

    /// Whether `event` changes one of these paths or folders.
    #[cfg(test)]
    pub(crate) fn matches(&self, event: &notify::Event) -> bool {
        self.names(event, |path| {
            self.paths.contains(path) || self.folders.contains_key(path)
        })
    }

    /// Whether `event` changes a path `answered` answers for. A read, which
    /// Linux reports, is no change: a reload reads the settings again. The
    /// folder an event names is resolved as these paths' folders are, so a
    /// path through a link (or as macOS reports it, resolved) is compared
    /// like with like; the last part is as the system reports it, its own
    /// spelling, which these paths record too (`listed_name`).
    fn names(&self, event: &notify::Event, answered: impl Fn(&Path) -> bool) -> bool {
        !matches!(event.kind, notify::EventKind::Access(_))
            && event
                .paths
                .iter()
                .any(|path| resolved_folder(path).is_some_and(|resolved| answered(&resolved)))
    }

    /// Whether `event` makes or renames something in a folder that holds a
    /// path not there yet: under a spelling of its own (a file system that
    /// ignores case), it may be that path.
    fn beside_absent(&self, event: &notify::Event) -> bool {
        matches!(
            event.kind,
            notify::EventKind::Create(_)
                | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
        ) && event.paths.iter().any(|path| {
            fs_err::canonicalize(folder_of(path)).is_ok_and(|folder| self.absent.contains(&folder))
        })
    }

    /// What the config watcher does with one event in a folder it watches
    /// (`watch`). A change to one of these paths or folders, or something
    /// made beside a path not there yet, resolves the settings again from
    /// scratch. Leading where they did, a change to one of these paths
    /// reloads them; one to a folder alone (an entry made, removed or renamed
    /// in a folder watched for its names, which kqueue does not name) leaves
    /// them be. Leading elsewhere (a link moved, a folder made, renamed or
    /// replaced, links trading where they lead, or a file found under its own
    /// spelling), the watcher is reconciled with where they lead now
    /// (`Handled::Moved`), and they are reloaded once it watches there
    /// (`Follower`). A folder's own permissions, owner or attributes changed
    /// may let a write or a read through that was refused: a pass follows
    /// (`Handled::Moved`), which writes an off held in memory if the path
    /// takes it now (`after_pass`).
    pub(crate) fn handle(&self, core: &Core, event: &notify::Event) -> Handled {
        let named = self.names(event, |path| self.paths.contains(path));
        let folder = self.names(event, |path| self.folders.contains_key(path));
        if !named && !folder && !self.beside_absent(event) {
            return Handled::Ignored;
        }
        if folder
            && !named
            && matches!(
                event.kind,
                notify::EventKind::Modify(notify::event::ModifyKind::Metadata(_))
            )
        {
            return Handled::Moved;
        }
        if Self::beside(&self.config) != *self {
            return Handled::Moved;
        }
        if !named {
            return Handled::Ignored;
        }
        reload(core);
        Handled::Reloaded
    }
}

/// What the config watcher did with one event (`WatchedSettings::handle`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Handled {
    /// No change to the settings.
    Ignored,
    /// The settings changed, and were reloaded.
    Reloaded,
    /// Something on the way to the settings moved, or a folder on the way
    /// changed its permissions: the watcher is reconciled with where they
    /// lead now before they are reloaded, and an owed off is written if it
    /// can be (`after_pass`).
    Moved,
}

/// The folder `path` is in: `.` for a bare name.
fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// `name` as `folder` lists it, when it is there. A file system that ignores
/// case (macOS's, by default), or how a name is written in Unicode, finds an
/// entry under a spelling other than its own, as a link may give it, and the
/// system reports a change to the entry under its own: the entry is the one
/// the name finds, by its inode. An exact match is taken first, then one
/// spelled alike but for case (of hard links, which share an inode, the one
/// the name finds), then any other with the inode.
fn listed_name(folder: &Path, name: &std::ffi::OsStr) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirEntryExt, MetadataExt};
        let Ok(entry) = fs_err::symlink_metadata(folder.join(name)) else {
            return name.to_os_string();
        };
        let Ok(listing) = std::fs::read_dir(folder) else {
            return name.to_os_string();
        };
        // Hard links share an inode: the one spelled like the name, but for
        // case, is the one the name finds.
        let folded = |spelled: &std::ffi::OsStr| {
            spelled.to_string_lossy().to_lowercase() == name.to_string_lossy().to_lowercase()
        };
        let (mut alike, mut same) = (None, None);
        for listed in listing.flatten() {
            let spelled = listed.file_name();
            if spelled == name {
                return spelled;
            }
            if listed.ino() == entry.ino() {
                if alike.is_none() && folded(&spelled) {
                    alike = Some(spelled);
                } else if same.is_none() {
                    same = Some(spelled);
                }
            }
        }
        alike.or(same).unwrap_or_else(|| name.to_os_string())
    }
    #[cfg(not(unix))]
    {
        let Ok(listing) = std::fs::read_dir(folder) else {
            return name.to_os_string();
        };
        let folded = name.to_string_lossy().to_lowercase();
        let mut alike = None;
        for listed in listing.flatten() {
            let spelled = listed.file_name();
            if spelled == name {
                return spelled;
            }
            if alike.is_none() && spelled.to_string_lossy().to_lowercase() == folded {
                alike = Some(spelled);
            }
        }
        alike.unwrap_or_else(|| name.to_os_string())
    }
}

/// `path` with its folder resolved and its last part as named: an entry
/// that is a link, or is gone, is still the entry the event names.
fn resolved_folder(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    Some(fs_err::canonicalize(folder_of(path)).ok()?.join(name))
}

/// Applies the settings as they are now, for the config watcher. It writes
/// nothing (`load`), and is held to it (`WriteFree`): a reset's own
/// replacement is reloaded here, on the watcher's thread, after the reset
/// has returned, and a write through a link there would reach outside River Pilot.
///
/// It reads the file under the lock that orders every write of usage
/// analytics (`PUBLISH`), and applies what it read under it: a snapshot is
/// never older than a write made before it is applied, so an off taken from
/// the file is never taken again over a later on.
pub fn reload(core: &Core) {
    reload_at(core, &file_for(core));
}

/// `reload` of the config file at `path`.
pub(crate) fn reload_at(core: &Core, path: &Path) {
    let _write_free = WriteFree::enter();
    #[cfg(test)]
    if let Some(write) = RELOAD_WRITES.lock().take() {
        write();
    }
    let reloaded = {
        let _publish = lock_publish();
        load(path).and_then(|config| {
            #[cfg(test)]
            if let Some(read) = RELOAD_READ.lock().take() {
                read();
            }
            apply_published(core, config)
        })
    };
    match reloaded {
        Ok(()) => {
            debug!("config reloaded");
            crate::errors::withdraw(core, SETTINGS_NOT_APPLIED);
        }
        Err(err) => {
            error!(%err, "reloading config");
            crate::errors::needs_you(core, SETTINGS_NOT_APPLIED, SETTINGS_FIX);
        }
    }
}

/// The Needs-you card settings that do not load raise (`config.toml` or a
/// file beside it that `load` reads), until a reload that loads withdraws it. One card, however many saves fail: its
/// text names no error, so a later failure is the same card.
const SETTINGS_NOT_APPLIED: &str = "Settings not applied";
const SETTINGS_FIX: &str = "River Pilot could not use its settings files (config.toml or one beside it) and keeps the settings it had. Fix the file you last changed and save it again; the details are in the daemon log.";

pub fn ensure_file() -> Result<PathBuf> {
    let path = file();
    if !path.exists() {
        refuse_during_reset(&path)?;
        if let Some(parent) = path.parent() {
            fs_err::create_dir_all(parent)?;
        }
        replace_file(
            &path,
            "# River Pilot settings. Unset keys use River Pilot's defaults; see docs/settings.md in River Pilot's repository.\n",
        )?;
    }
    Ok(path)
}

pub async fn patch(core: &Core, patch: Value) -> Result<()> {
    patch_at(core, &file_for(core), patch)
}

/// `patch`'s save, of the config file at `path`: read, written and applied
/// under the lock every apply takes.
pub(crate) fn patch_at(core: &Core, path: &Path, patch: Value) -> Result<()> {
    refuse_closed_patch(core, &patch)?;
    let _publish = lock_publish();
    let save = lock_saves();
    let mut stored_api_keys = Vec::new();
    let config = match patch_locked(
        &crate::api_keys::SystemSecrets::for_config(path),
        path,
        patch,
        save,
        &mut stored_api_keys,
    ) {
        Ok(config) => config,
        Err(error) => {
            invalidate_written_api_keys(core, path, &stored_api_keys);
            return Err(error);
        }
    };
    if let Err(error) = apply_published_with(core, path, config, &stored_api_keys) {
        invalidate_written_api_keys(core, path, &stored_api_keys);
        return Err(error);
    }
    Ok(())
}

/// Like [`patch_at`], storing API keys in `secrets` and configuring `api_keys`
/// against `path`: for tests that verify the real settings API-key write path
/// without touching the OS keychain.
#[cfg(all(test, unix))]
pub(crate) fn patch_at_keeping_keys_in(
    core: &Core,
    secrets: std::sync::Arc<dyn Secrets>,
    path: &Path,
    patch: Value,
) -> Result<()> {
    refuse_closed_patch(core, &patch)?;
    let _publish = lock_publish();
    let save = lock_saves();
    let mut stored_api_keys = Vec::new();
    let config = match patch_locked(&*secrets, path, patch, save, &mut stored_api_keys) {
        Ok(config) => config,
        Err(error) => {
            invalidate_written_api_keys(core, path, &stored_api_keys);
            return Err(error);
        }
    };
    if let Err(error) =
        apply_published_with_secrets(core, path, config, &stored_api_keys, Some(&secrets))
    {
        invalidate_written_api_keys(core, path, &stored_api_keys);
        return Err(error);
    }
    Ok(())
}

/// Invalidates explicit epochs for any API-key accounts whose secrets were
/// already persisted before a later step of a settings patch failed.
fn invalidate_written_api_keys(core: &Core, path: &Path, stored_api_keys: &[String]) {
    if stored_api_keys.is_empty() {
        return;
    }
    let unique: BTreeSet<&str> = stored_api_keys.iter().map(String::as_str).collect();
    let generation = core.state.catalog.forget_keys(path, &unique);
    for account in unique {
        crate::providers::credential_changed(core, account);
    }
    // The secret store may already have committed. Tell windows the new
    // revision of the applied config, never the rejected patch.
    let applied = {
        let mut config = core.state.config.lock();
        config.key_generation = generation;
        config.for_window(&core.state)
    };
    if let Err(error) = applied.and_then(|value| core.emit("river-pilot-config", value)) {
        tracing::warn!(%error, "publishing changed key revisions after a failed settings save");
    }
}

/// Drops what the providers of sign-in `account` last listed, for a change at
/// its service to how it gets their models, which no setting or session here
/// shows.
pub(crate) fn forget_listings(core: &Core, account: &str) {
    let _publish = lock_publish();
    let accounts = BTreeSet::from([account]);
    let generation = core.state.catalog.forget_keys(&file_for(core), &accounts);
    core.state.config.lock().key_generation = generation;
}

/// `patch`, only while `holds` says the config file still holds what the
/// patch was made for (`patch_file_where`); whether it was applied.
pub async fn patch_where(
    core: &Core,
    patch: Value,
    holds: impl FnOnce(&Config) -> bool,
) -> Result<bool> {
    patch_where_sync(core, patch, holds)
}

/// Synchronous core of [`patch_where`], for callers running inside
/// `spawn_blocking`.
pub(crate) fn patch_where_sync(
    core: &Core,
    patch: Value,
    holds: impl FnOnce(&Config) -> bool,
) -> Result<bool> {
    // Read, written and applied under the lock every apply takes.
    let _publish = lock_publish();
    let path = file_for(core);
    let save = lock_saves();
    if !holds(&load_locked(&path)?) {
        return Ok(false);
    }
    let mut stored_api_keys = Vec::new();
    let config = match patch_locked(
        &crate::api_keys::SystemSecrets::for_config(&path),
        &path,
        patch,
        save,
        &mut stored_api_keys,
    ) {
        Ok(config) => config,
        Err(error) => {
            invalidate_written_api_keys(core, &path, &stored_api_keys);
            return Err(error);
        }
    };
    if let Err(error) = apply_published_with(core, &path, config, &stored_api_keys) {
        invalidate_written_api_keys(core, &path, &stored_api_keys);
        return Err(error);
    }
    Ok(true)
}

/// The patch `make` builds from the settings as the config file holds them
/// now, applied under the lock every save takes, so nothing saved between
/// reading the settings and saving is undone; `make` answering none saves
/// nothing. Whether it saved.
pub async fn patch_with(
    core: &Core,
    make: impl FnOnce(&Config) -> Result<Option<Value>>,
) -> Result<bool> {
    {
        // Read, written and applied under the lock every apply takes.
        let _publish = lock_publish();
        let path = file_for(core);
        let save = lock_saves();
        let Some(patch) = make(&load_locked(&path)?)? else {
            return Ok(false);
        };
        let mut stored_api_keys = Vec::new();
        let config = match patch_locked(
            &crate::api_keys::SystemSecrets::for_config(&path),
            &path,
            patch,
            save,
            &mut stored_api_keys,
        ) {
            Ok(config) => config,
            Err(error) => {
                invalidate_written_api_keys(core, &path, &stored_api_keys);
                return Err(error);
            }
        };
        if let Err(error) = apply_published_with(core, &path, config, &stored_api_keys) {
            invalidate_written_api_keys(core, &path, &stored_api_keys);
            return Err(error);
        }
    }
    Ok(true)
}

/// Applies `config`, read by a test before it took the lock, as a reload or
/// a change applies what it read under it: for tests that order a save and
/// its apply against another's.
#[cfg(any(test, feature = "test-support"))]
pub fn apply_for_test(core: &Core, config: Config) -> Result<()> {
    let _publish = lock_publish();
    apply_published(core, config)
}

/// Persists `hostedDirectoryEnabled` in `team-sharing.toml` and applies live.
pub(crate) fn set_hosted_directory_enabled(core: &Core, enabled: bool) -> Result<()> {
    let _publish = lock_publish();
    ensure!(!is_closed(core), "Settings are closed until restart");
    let (path, peers_shared) = (file_for(core), core.state.peers.is_shared());
    let cfg = {
        let _save = lock_saves();
        ensure!(
            !peers_shared
                && !core.state.config.lock().shared_daemon.enabled
                && !SharedDaemon::load(&path)?.enabled,
            "Team sharing is unavailable on a shared daemon"
        );
        let mut cfg = crate::team_sharing::TeamSharingConfig::load(&path)?;
        cfg.hosted_directory_enabled = enabled;
        cfg.save(&path)?;
        cfg
    };
    let mut live = core.state.config.lock();
    let had = crate::team_sharing::hosted_sharing_config_on(&live, peers_shared);
    live.team_sharing = cfg;
    let now = crate::team_sharing::hosted_sharing_config_on(&live, peers_shared);
    drop(live);
    crate::phones::configure_locked(core);
    crate::team_sharing::apply_hosted_transition(core, had, now);
    Ok(())
}

/// Applies `config` under `PUBLISH` and tells every client.
fn apply_published(core: &Core, config: Config) -> Result<()> {
    apply_published_with(core, &file_for(core), config, &[])
}

fn apply_published_with(
    core: &Core,
    config_path: &Path,
    config: Config,
    stored_api_keys: &[String],
) -> Result<()> {
    apply_published_with_secrets(core, config_path, config, stored_api_keys, None)
}

fn apply_published_with_secrets(
    core: &Core,
    config_path: &Path,
    mut config: Config,
    stored_api_keys: &[String],
    #[cfg_attr(not(all(test, unix)), allow(unused_variables))] test_secrets: Option<
        &std::sync::Arc<dyn Secrets>,
    >,
) -> Result<()> {
    let state = &core.state;
    // Closed until the restart its card asks for (`degrade`): settings
    // saved meanwhile take effect then.
    if state
        .settings_closed
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Ok(());
    }
    if !crate::agent::test_mode() {
        let initialized = state.store.lock().initialize_welcome(|| {
            Ok((!config.default_workspace.is_empty())
                .then(|| PathBuf::from(&config.default_workspace)))
        })?;
        if let Some(id) = initialized {
            crate::queue::emit(core, &id)?;
            let items = crate::store::rows(
                &state.store.lock().conn,
                "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 ORDER BY seq",
                [&id],
            )?;
            for item in items {
                core.emit(
                    "river-pilot-event",
                    serde_json::json!({"kind":"item","threadId":id,"item":item}),
                )?;
            }
        }
    }
    crate::nudge::configure(core, config.nudge.after_secs())?;
    {
        let mut store = state.store.lock();
        store.ticks = config.ticks.clone();
        store.background_replies = config.background_replies;
    }
    rustls_provider::set_http1_only(config.http.http1_only);
    state.sign_ins.configure(&config.sign_ins);
    for (account, rev) in state.sign_ins.source_revisions() {
        state
            .catalog
            .seed_source_revision(&crate::providers::session_scope_key(&account), rev);
    }
    #[cfg(all(test, unix))]
    let removed_api_keys = match test_secrets {
        Some(secrets) => {
            state
                .api_keys
                .configure_with_secrets(config_path, &config.providers, secrets)
        }
        None => state.api_keys.configure(config_path, &config.providers),
    };
    #[cfg(not(all(test, unix)))]
    let removed_api_keys = state.api_keys.configure(config_path, &config.providers);
    state.catalog.accounts.settle(&mut config);
    state.memory.set_ceiling(crate::memory::ceiling_bytes(
        config.smallest_context_window(),
    ));
    let chosen = |config: &Config| (config.connections.clone(), config.hosted_relays);
    let connections_changed = chosen(&state.config.lock()) != chosen(&config);
    let (
        providers_changed,
        cleanup_changed,
        shared_changed,
        had_hosted,
        changed_standalone_providers,
        changed_endpoint_api_keys,
        dropped_accounts,
        skipped_headers_changed,
    ) = {
        let current = state.config.lock();
        let mut changed_standalone = Vec::new();
        let mut changed_keys = Vec::new();
        for old in &current.providers {
            let still_same = config.providers.iter().any(|new| {
                new.id == old.id
                    && new.api == old.api
                    && new.base_url == old.base_url
                    && new.auth == old.auth
                    && new.credential == old.credential
                    && new.headers == old.headers
            });
            if still_same {
                continue;
            }
            if let Some(account) = old.account() {
                if account == crate::api_keys::account_for(config_path, &old.id) {
                    changed_keys.push(account.to_owned());
                }
            } else {
                changed_standalone.push(old.id.clone());
            }
        }
        for new in &config.providers {
            if let Some(account) = new.account()
                && account == crate::api_keys::account_for(config_path, &new.id)
                && !current
                    .providers
                    .iter()
                    .any(|old| old.account() == Some(account))
            {
                changed_keys.push(account.to_owned());
            }
        }
        // The accounts no provider uses any more. Their sign-ins may stay.
        let accounts = |config: &Config| -> BTreeSet<String> {
            let accounts = config.providers.iter().filter_map(Provider::account);
            accounts.map(str::to_owned).collect()
        };
        let dropped = &accounts(&current) - &accounts(&config);
        (
            current.providers != config.providers,
            current.worktree_cleanup != config.worktree_cleanup,
            current.shared_daemon.enabled != config.shared_daemon.enabled,
            crate::team_sharing::hosted_sharing_config_on(&current, state.peers.is_shared()),
            changed_standalone,
            changed_keys,
            dropped,
            current.provider_headers_skipped != config.provider_headers_skipped,
        )
    };
    crate::update_setting::set(config.updates.automatic);
    // Invalidate the old snapshot before exposing the new one. Never hold
    // state.config while resetting account epochs, backoff gates or notices.
    let changed_api_accounts: BTreeSet<&str> = stored_api_keys
        .iter()
        .chain(removed_api_keys.iter())
        .chain(changed_endpoint_api_keys.iter())
        .map(String::as_str)
        .collect();
    config.key_generation = state
        .catalog
        .forget_keys(config_path, &changed_api_accounts);
    *state.config.lock() = config.clone();
    if providers_changed {
        state.account_search.ask_now();
    }
    for account in changed_api_accounts {
        crate::providers::credential_changed(core, account);
    }
    for provider_id in changed_standalone_providers {
        crate::providers::provider_credential_changed(core, &provider_id);
    }
    for account in dropped_accounts {
        crate::providers::credential_changed(core, &account);
        crate::errors::withdraw_account(core, &account);
    }
    // The daemon's broadcast platform holds opener frames (URLs, paths) back
    // from every window but an isolated shared client while it is shared.
    core.platform
        .set_shared_daemon(config.shared_daemon.enabled);
    // Under the lock every apply takes (`lock_publish`), so shared-mode
    // changes reach the peer links in the order they were saved.
    if shared_changed {
        crate::peers::set_shared_mode(core, config.shared_daemon.enabled);
    }
    if cleanup_changed && config.worktree_cleanup.merged {
        crate::worktree_cleanup::request();
    }
    // Before the UI learns of the change, so a search it reruns already sees
    // the reindexing a new tool-output setting starts.
    crate::search::configure(core)?;
    if skipped_headers_changed {
        sync_provider_headers_notice(core, &config.provider_headers_skipped);
    }
    core.emit("river-pilot-config", config.for_window(state)?)?;
    crate::phones::configure_locked(core);
    if connections_changed {
        // The endpoint may have nothing to change, and then says nothing.
        crate::phones::changed(core);
    }
    let now_hosted =
        crate::team_sharing::hosted_sharing_config_on(&config, state.peers.is_shared());
    crate::team_sharing::apply_hosted_transition(core, had_hosted, now_hosted);
    crate::peers::reconcile_iroh_dials(core);
    crate::keep_awake::refresh(core);
    // Memory on: the memory agent thread exists from now, its queue
    // runs, and what waited unfiled is asked for. Memory off: its queue
    // pauses, so no filing turn starts against tools that would refuse
    // it, and the asks wait for memory to return.
    crate::memory_agent::follow_setting(core)?;
    Ok(())
}

/// Merges `patch` into the config file at `path` and returns the result.
pub fn patch_file(path: &Path, patch: Value) -> Result<Config> {
    let save = lock_saves();
    let mut stored_api_keys = Vec::new();
    patch_locked(
        &crate::api_keys::SystemSecrets::for_config(path),
        path,
        patch,
        save,
        &mut stored_api_keys,
    )
}

/// `patch_file`, keeping the API keys the patch brings in `secrets`: for
/// tests, which keep them in a store of their own.
#[cfg(test)]
pub(crate) fn patch_file_keeping_keys_in(
    secrets: &dyn Secrets,
    path: &Path,
    patch: Value,
) -> Result<Config> {
    let save = lock_saves();
    let mut stored_api_keys = Vec::new();
    patch_locked(secrets, path, patch, save, &mut stored_api_keys)
}

/// `patch_file`, only while `holds` says the file's settings, read under
/// the lock every save takes, are still those the patch was made for, so a
/// save made meanwhile is never overwritten by one based on what it
/// replaced. `None` when they are not, and nothing is written.
pub fn patch_file_where(
    path: &Path,
    patch: Value,
    holds: impl FnOnce(&Config) -> bool,
) -> Result<Option<Config>> {
    let save = lock_saves();
    if !holds(&load_locked(path)?) {
        return Ok(None);
    }
    let mut stored_api_keys = Vec::new();
    patch_locked(
        &crate::api_keys::SystemSecrets::for_config(path),
        path,
        patch,
        save,
        &mut stored_api_keys,
    )
    .map(Some)
}

/// `patch_with` on the config file at `path`.
pub fn patch_file_with(
    path: &Path,
    make: impl FnOnce(&Config) -> Result<Option<Value>>,
) -> Result<Option<Config>> {
    let save = lock_saves();
    let Some(patch) = make(&load_locked(path)?)? else {
        return Ok(None);
    };
    let mut stored_api_keys = Vec::new();
    patch_locked(
        &crate::api_keys::SystemSecrets::for_config(path),
        path,
        patch,
        save,
        &mut stored_api_keys,
    )
    .map(Some)
}

/// `patch_file` for a caller holding `SAVES` as `save`, keeping the API
/// keys the patch brings in `secrets`. Records every `session:` account name
/// actually written to `secrets` in `stored_api_keys` (even if a later write
/// step fails) so callers always invalidate mutated credentials' epochs.
fn patch_locked(
    secrets: &dyn Secrets,
    path: &Path,
    mut patch: Value,
    save: Held,
    stored_api_keys: &mut Vec<String>,
) -> Result<Config> {
    // While the phones' move waits for its address to resolve, nothing but
    // the move writes connections.toml: a file made from the defaults would
    // turn phones off on both paths and listen wider than the user chose.
    // Before any file is written, so a refused patch changes nothing.
    if patch.get("connections").is_some()
        && let Some(name) = connections_pending(path)?
    {
        let name = if name.is_empty() {
            "this computer's address"
        } else {
            &name
        };
        if Phones::load(path)?.enabled {
            bail!(
                "Phones are still moving to the new connection (waiting for {name} to resolve). Phones on the older app keep working."
            );
        }
        bail!(
            "Phones are still moving to the new connection (waiting for {name} to resolve). Turning phones on uses the older connection meanwhile."
        );
    }
    let shortcuts = match patch.as_object_mut().and_then(|root| root.remove("keys")) {
        Some(keys) => {
            let rollback = crate::keybindings::rollback_keys(&keys);
            let edit = crate::keybindings::patch(path, keys)?;
            if !rollback.is_empty() {
                patch["keys"] = Value::Object(rollback);
            }
            Some(edit)
        }
        None => None,
    };
    struct SideFileRollback {
        backups: Vec<(PathBuf, Option<String>)>,
        armed: bool,
    }
    impl SideFileRollback {
        fn record(&mut self, target: PathBuf) -> Result<()> {
            if self.backups.iter().any(|(existing, _)| *existing == target) {
                return Ok(());
            }
            let prev = match fs_err::read_to_string(&target) {
                Ok(text) => Some(text),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            self.backups.push((target, prev));
            Ok(())
        }
    }
    impl Drop for SideFileRollback {
        fn drop(&mut self) {
            if !self.armed {
                return;
            }
            for (target, prev) in self.backups.iter().rev() {
                match prev {
                    Some(text) => {
                        let _ = replace_file(target, text);
                    }
                    None => {
                        let _ = fs_err::remove_file(target);
                    }
                }
            }
        }
    }
    let mut side_rollback = SideFileRollback {
        backups: Vec::new(),
        armed: true,
    };
    // Ignore legacy telemetry patches from older windows without error.
    if let Some(root) = patch.as_object_mut() {
        root.remove("telemetry");
    }
    type SidePatch = (
        &'static str,
        fn(&Path) -> PathBuf,
        fn(&Path, Value) -> Result<()>,
    );
    let side_patches: &[SidePatch] = &[
        ("composer", Composer::path, Composer::patch),
        ("sendAfterTurn", SendAfterTurn::path, SendAfterTurn::patch),
        (
            "autoOverflowToWallet",
            ProviderOverflow::path,
            ProviderOverflow::patch_auto_overflow,
        ),
        (
            "codeMode",
            CodeModeSetting::path,
            CodeModeSetting::patch_code_mode,
        ),
        ("reviewEffort", ReviewEffort::path, ReviewEffort::patch),
        ("memory", Memory::path, Memory::patch),
        ("memoryAgent", MemoryAgent::path, MemoryAgent::patch),
        (
            "worktreeCleanup",
            WorktreeCleanup::path,
            WorktreeCleanup::patch,
        ),
        ("updates", Updates::path, Updates::patch),
        ("chat", Chat::path, Chat::patch),
        ("chatDirection", ChatDirection::path, ChatDirection::patch),
        ("chatTables", ChatTables::path, ChatTables::patch),
        ("titleBar", TitleBar::path, TitleBar::patch),
        ("sidebar", Sidebar::path, Sidebar::patch),
        ("sidebarTabs", SidebarTabs::path, SidebarTabs::patch),
        (
            "backgroundReplies",
            BackgroundReplies::path,
            BackgroundReplies::patch,
        ),
        ("webLinks", WebLinks::path, WebLinks::patch),
        ("prLinks", PrLinks::path, PrLinks::patch),
        ("briefs", Briefs::path, Briefs::patch),
        ("statusBar", StatusBar::path, StatusBar::patch),
        ("webSearch", WebSearch::path, WebSearch::patch),
        ("webSearchMode", WebSearchMode::path, WebSearchMode::patch),
        ("hostAccess", HostAccess::path, HostAccess::patch),
        ("sharedDaemon", SharedDaemon::path, SharedDaemon::patch),
        (
            "nextMessage",
            NextMessage::path,
            NextMessage::patch_selection,
        ),
    ];
    for &(key, file_path, apply) in side_patches {
        if let Some(setting) = patch.as_object_mut().and_then(|root| root.remove(key)) {
            side_rollback.record(file_path(path))?;
            apply(path, setting)?;
        }
    }
    if let Some(setting) = patch.as_object_mut().and_then(|root| root.remove("phones")) {
        // A window from before Iroh turns phones off in phones.toml alone:
        // once phones have moved, connections.toml takes that off too, so
        // Iroh never serves what the user turned off. Only an off: the
        // older file never turns phones, or relays, on.
        // Validate and write phones.toml first so a rejected patch never
        // mutates connections.toml.
        let mirror_off = setting.get("enabled").and_then(Value::as_bool) == Some(false)
            && connections_path(path).exists();
        side_rollback.record(Phones::path(path))?;
        Phones::patch(path, setting)?;
        if mirror_off {
            side_rollback.record(connections_path(path))?;
            patch_connections(path, serde_json::json!({"phones": false}))?;
        }
    }
    if let Some(setting) = patch
        .as_object_mut()
        .and_then(|root| root.remove("connections"))
    {
        // `phones.toml`'s switch follows, so a build from before Iroh that
        // reads only it after a rollback never turns on what the user
        // turned off here, nor what went off with no phone paired: unset is
        // off too. Validate and write connections.toml first so a rejected
        // patch never mutates phones.toml.
        let mirror_on = setting
            .get("phones")
            .and_then(|phones| match phones {
                Value::Null => Some(false),
                other => other.as_bool(),
            })
            .filter(|_| Phones::path(path).exists());
        side_rollback.record(connections_path(path))?;
        patch_connections(path, setting)?;
        if let Some(on) = mirror_on {
            side_rollback.record(Phones::path(path))?;
            Phones::patch(path, serde_json::json!({"enabled": on}))?;
        }
    }
    if patch.as_object().is_some_and(serde_json::Map::is_empty) {
        if let Some(edit) = &shortcuts {
            edit.write()?;
        }
        let loaded = load_locked(path);
        if loaded.is_ok() {
            side_rollback.armed = false;
        } else if let Some(edit) = &shortcuts {
            edit.undo();
        }
        drop(side_rollback);
        drop(save);
        return loaded;
    }
    if let Some(workspace) = patch.get("defaultWorkspace") {
        let workspace = workspace
            .as_str()
            .context("Default working folder must be a path")?;
        patch["defaultWorkspace"] = serde_json::json!(workspace_directory(workspace)?);
    }
    let staged_api_keys = stage_provider_tokens(path, &mut patch)?;
    let current = read_file(path)?;
    keep_stored_tokens(&current, &mut patch);
    let mut merged = merge(config_value(current, "config")?, patch);
    migrate_context_windows(&mut merged)?;
    let retired_remotes = take_retired_remotes(&mut merged);
    drop_retired_endpoints(&mut merged);
    drop_retired_tables(&mut merged);
    drop_retired_dialect_flags(&mut merged);
    resolve_config(merged.clone(), false)
        .context("config patch rejected")?
        .worktrees
        .validate()?;
    let overridden = config_value(
        with_env(Figment::from(Serialized::defaults(&merged))).extract()?,
        "config",
    )?;
    let mut config = resolve_config(overridden, true)
        .context("config patch rejected by environment overrides")?;
    config.worktrees.validate()?;
    load_side_files(&mut config, path)?;
    if !config.default_workspace.is_empty() {
        config.default_workspace = workspace_directory(&config.default_workspace)?
            .to_string_lossy()
            .into_owned();
    }
    if let (Some(retired), Some(root)) = (retired_remotes, merged.as_object_mut()) {
        root.insert("remotes".to_owned(), retired);
    }
    let text = toml::to_string_pretty(&merged)?;
    // Persist staged API keys only after config validation succeeds, recording
    // each attempted account BEFORE calling `api_keys::store` so even an error
    // returned after committing the secret (e.g. directory fsync failure) or
    // during file replacement / apply still invalidates its explicit epoch.
    for (id, key) in staged_api_keys {
        let account = crate::api_keys::account_for(path, &id);
        stored_api_keys.push(account);
        crate::api_keys::store(secrets, path, &id, &key)
            .with_context(|| format!("saving {}'s API key", id))?;
    }
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
    }
    if let Some(edit) = &shortcuts {
        edit.write()?;
    }
    if let Err(error) = replace_file(path, &text) {
        if let Some(edit) = &shortcuts {
            edit.undo();
        }
        return Err(error);
    }
    side_rollback.armed = false;
    drop(save);
    config.keybindings = crate::keybindings::load(path, &config.keys);
    config.keys = config.keybindings.legacy_keys();
    Ok(config)
}

/// Validates and stages raw `token:<key>` provider credentials from a config
/// patch in memory, rewriting each to its deterministic `session:<account>`
/// handle without mutating `secrets` until the full config patch validates.
fn stage_provider_tokens(path: &Path, patch: &mut Value) -> Result<Vec<(String, String)>> {
    let mut staged = Vec::new();
    for provider in patch
        .get_mut("providers")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        let Some(id) = provider.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(Credential::Token(key)) = provider
            .get("credential")
            .and_then(Value::as_str)
            .and_then(|credential| credential.parse::<Credential>().ok())
        else {
            continue;
        };
        if key.trim().is_empty() {
            bail!(
                "saving {}'s API key: Paste the API key before continuing",
                id
            );
        }
        let handle = format!("session:{}", crate::api_keys::account_for(path, id));
        staged.push((id.to_owned(), key));
        provider.insert("credential".to_owned(), handle.into());
    }
    Ok(staged)
}

/// Puts the stored key back where `patch` writes a provider's credential as
/// `TOKEN_SET` and the file holds a `token:` credential for the provider
/// with that id, so a client that writes back what it was shown keeps the
/// stored key. A client never sees `tokenId` written back.
fn keep_stored_tokens(current: &toml::Value, patch: &mut Value) {
    let stored = |id: &str| {
        current
            .get("providers")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .find(|provider| provider.get("id").and_then(toml::Value::as_str) == Some(id))
            .and_then(|provider| provider.get("credential"))
            .and_then(toml::Value::as_str)
            .filter(|credential| {
                matches!(credential.parse::<Credential>(), Ok(Credential::Token(_)))
            })
            .map(str::to_owned)
    };
    for provider in patch
        .get_mut("providers")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        provider.remove("tokenId");
        provider.remove("headersId");
        if provider.get("credential").and_then(Value::as_str) == Some(TOKEN_SET)
            && let Some(id) = provider.get("id").and_then(Value::as_str)
            && let Some(credential) = stored(id)
        {
            provider.insert("credential".to_owned(), credential.into());
        }
    }
}

/// Serializes config saves; each reads, merges, and replaces the whole file.
static SAVES: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Serializes applying settings to the daemon and telling every window
/// (`apply`). `set_usage` holds it from choosing the new version to its
/// broadcast, so usage analytics are applied and told in version order.
/// Taken before `SAVES`, never while holding it.
static PUBLISH: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// One of the settings locks, `PUBLISH` or `SAVES`, which this thread holds
/// until it drops; tests ask which this thread holds (`holds_publish`,
/// `holds_saves`).
pub(crate) struct Held {
    _guard: parking_lot::MutexGuard<'static, ()>,
    #[cfg(test)]
    publish: bool,
}

impl Held {
    #[cfg_attr(not(test), allow(unused_variables))]
    fn take(lock: &'static parking_lot::Mutex<()>, publish: bool) -> Self {
        let held = Self {
            _guard: lock.lock(),
            #[cfg(test)]
            publish,
        };
        #[cfg(test)]
        HOLDING.with(|holding| {
            let (publishing, saving) = holding.get();
            holding.set(if publish {
                (publishing + 1, saving)
            } else {
                (publishing, saving + 1)
            });
        });
        held
    }
}

#[cfg(test)]
impl Drop for Held {
    fn drop(&mut self) {
        HOLDING.with(|holding| {
            let (publishing, saving) = holding.get();
            holding.set(if self.publish {
                (publishing - 1, saving)
            } else {
                (publishing, saving - 1)
            });
        });
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread holds `PUBLISH` and `SAVES`.
    static HOLDING: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Whether this thread currently holds `PUBLISH`.
#[cfg(test)]
pub(crate) fn holds_publish() -> bool {
    HOLDING.with(|holding| holding.get().0 > 0)
}

/// Takes `PUBLISH` for this thread.
fn lock_publish() -> Held {
    Held::take(&PUBLISH, true)
}

/// Runs `f` under the lock every apply takes (`lock_publish`), so the
/// daemon's start dials its peers in order with a shared-mode change
/// being applied (`crate::peers::dial_all`).
pub(crate) fn with_apply_lock<R>(f: impl FnOnce() -> R) -> R {
    let _publish = lock_publish();
    f()
}

/// Runs `f` under both `PUBLISH` and `SAVES` (in their required lock order) so
/// test teardown never removes phone config files mid-`patch_locked`.
#[cfg(test)]
pub(crate) fn with_saves_lock<R>(f: impl FnOnce() -> R) -> R {
    let _publish = lock_publish();
    let _save = lock_saves();
    f()
}

/// Takes `SAVES` for this thread.
fn lock_saves() -> Held {
    Held::take(&SAVES, false)
}

thread_local! {
    /// How many write-free scopes are open on this thread (`WriteFree`,
    /// and `ResetScope` on the thread that resets).
    static WRITE_FREE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Tests: a write the next reload tries, as a change that made a reload
/// write would (`reload`).
#[cfg(test)]
pub(crate) static RELOAD_WRITES: parking_lot::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    parking_lot::Mutex::new(None);

/// Runs once in the next reload, between reading the file and applying it.
#[cfg(test)]
pub(crate) static RELOAD_READ: parking_lot::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    parking_lot::Mutex::new(None);

/// The settings folders a reset is writing now (`ResetScope`), for every
/// thread of the process.
static RESETTING: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

/// The settings `Config::close` sets in place of the user's, and the
/// phones' connections, which closed settings leave unset (off): while
/// River Pilot runs closed the window shows those, so a save of one would write
/// them over the user's own (a provider list is saved whole).
const CLOSED_KEYS: [&str; 8] = [
    "providers",
    "signIns",
    "policy",
    "sharedDaemon",
    "updates",
    "phones",
    "connections",
    "keepAwake",
];

/// What a change refused while River Pilot runs closed (`degrade`) says.
pub(crate) const CLOSED_REFUSAL: &str = "River Pilot could not read its settings, so this one stays as you saved it. Fix the file River Pilot names and restart River Pilot to change it.";

/// Refuses, while River Pilot runs closed (`degrade`), a save of a setting it
/// shows closed rather than as the user saved it.
fn refuse_closed_patch(core: &Core, patch: &Value) -> Result<()> {
    let closed = core
        .state
        .settings_closed
        .load(std::sync::atomic::Ordering::Relaxed);
    if closed && CLOSED_KEYS.iter().any(|key| patch.get(*key).is_some()) {
        bail!("{CLOSED_REFUSAL}");
    }
    Ok(())
}

/// Settings files that did not read at a start, so River Pilot runs closed
/// (`degrade`): no save writes over them before the restart.
static UNREADABLE: parking_lot::Mutex<Vec<(PathBuf, &'static str)>> =
    parking_lot::Mutex::new(Vec::new());

/// The path a failed load of the settings at `config` names: the longest
/// entry of the settings folder the error names, else the first path it
/// quotes (as `fs_err` does), else `config`.
pub fn unloaded(config: &Path, error: &anyhow::Error) -> PathBuf {
    let said = format!("{error:#}");
    let folder = config.parent().unwrap_or(config);
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .map(|entry| entry.path())
        .chain([provider_headers_path(config)])
        .filter(|file| said.contains(&*file.to_string_lossy()))
        .max_by_key(|file| file.as_os_str().len())
        .or_else(|| {
            said.split('`')
                .skip(1)
                .step_by(2)
                .map(PathBuf::from)
                .find(|path| path.is_absolute())
        })
        .unwrap_or_else(|| config.to_path_buf())
}

/// Whether River Pilot is running closed because its settings failed to load
/// (`degrade`). While closed, mutating side files such as `iroh-hosts.toml`
/// is refused and no Iroh endpoint starts.
pub fn is_closed(core: &Core) -> bool {
    core.state
        .settings_closed
        .load(std::sync::atomic::Ordering::Acquire)
}

/// River Pilot's settings at `config` did not load (`error`), so it runs closed
/// (`Config::closed`, `app::start_closed`) until a restart: the card names
/// what to fix, and a settings file that does not read is held, so no save
/// writes over it. Settings saved meanwhile take effect at that restart.
pub fn degrade(core: &Core, config: &Path, error: &anyhow::Error) {
    core.state
        .settings_closed
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let named = unloaded(config, error);
    let reads = fs_err::read_to_string(&named)
        .is_ok_and(|text| toml::from_str::<toml::Value>(&text).is_ok());
    let problem = if reads {
        (named, "has a setting River Pilot cannot use")
    } else {
        crate::errors::diagnose(&named)
    };
    let problem = crate::errors::list_startup_problem(core, problem);
    let settings = config.parent().unwrap_or(config);
    if !reads && (problem.0.starts_with(settings) || settings.starts_with(&problem.0)) {
        UNREADABLE.lock().push(problem);
    }
}

fn refuse_over_unreadable(path: &Path) -> Result<()> {
    let unreadable = UNREADABLE.lock();
    if let Some(held) = unreadable.iter().find(|(held, _)| path.starts_with(held)) {
        bail!(
            "{}",
            crate::errors::startup_problems_text(std::slice::from_ref(held), true)
        );
    }
    Ok(())
}

/// While it lives, this thread writes no settings through the ordinary
/// writer: a reload the config watcher started reads them and writes
/// nothing (`watch`). An ordinary write refuses (`refuse_during_reset`), and
/// a debug build stops at it, so any test that drives one catches the write.
pub(crate) struct WriteFree(());

impl WriteFree {
    pub(crate) fn enter() -> Self {
        WRITE_FREE.with(|scopes| scopes.set(scopes.get() + 1));
        Self(())
    }
}

impl Drop for WriteFree {
    fn drop(&mut self) {
        WRITE_FREE.with(|scopes| scopes.set(scopes.get() - 1));
    }
}

/// While it lives, a reset is under way: deleting local history or a full
/// reset, which write River Pilot's settings only through their own checked
/// replacement, inside the settings folder they checked
/// (`local_history`). The ordinary settings writer refuses then
/// (`refuse_during_reset`) any write on the thread that resets, and any
/// write into that settings folder from every other thread: a write that
/// follows a link could reach a file outside River Pilot. A debug build stops at
/// it, so a test that drives a reset catches any such write. Only the
/// folder under reset is held for the other threads, so a settings folder
/// of its own elsewhere (another test's) is written as ever.
pub(crate) struct ResetScope {
    _here: WriteFree,
    directory: Option<PathBuf>,
}

impl ResetScope {
    /// `directory`, the settings folder the reset writes, when it writes one.
    pub(crate) fn enter(directory: Option<&Path>) -> Self {
        let directory = directory.map(|directory| {
            fs_err::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf())
        });
        if let Some(directory) = &directory {
            RESETTING.lock().push(directory.clone());
        }
        Self {
            _here: WriteFree::enter(),
            directory,
        }
    }
}

impl Drop for ResetScope {
    fn drop(&mut self) {
        if let Some(directory) = &self.directory {
            let mut resetting = RESETTING.lock();
            if let Some(at) = resetting.iter().position(|held| held == directory) {
                resetting.swap_remove(at);
            }
        }
    }
}

/// Refuses an ordinary write of `path` on a write-free thread (`WriteFree`,
/// `ResetScope`), or into a settings folder a reset is writing, from any
/// thread (`ResetScope`); stops there in a debug build.
/// Whether a reset is writing the settings folder `path` names.
fn resetting(path: &Path) -> bool {
    let resetting = RESETTING.lock();
    if resetting.is_empty() {
        return false;
    }
    // The folder the write names, not where a link in it leads.
    let Some(directory) = path.parent() else {
        return false;
    };
    let directory = fs_err::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    resetting.contains(&directory)
}

fn refuse_during_reset(path: &Path) -> Result<()> {
    let here = WRITE_FREE.with(std::cell::Cell::get) > 0;
    if here || resetting(path) {
        debug_assert!(
            false,
            "a reset or a watcher's reload wrote {} through the ordinary writer",
            path.display()
        );
        bail!(
            "A reset writes River Pilot's settings only through its own checked replacement, and a reload writes none; refusing to write {}",
            path.display()
        );
    }
    Ok(())
}

/// Atomically writes `text` to `path` (creating its parent directory if
/// needed), or removes `path` when `text` is `None`. Refuses both while a
/// reset is under way (`ResetScope`), so side-file modules such as
/// `crate::iroh_hosts` need no filesystem exception of their own.
pub(crate) fn write_side_file_or_remove(path: &Path, text: Option<&str>) -> Result<()> {
    match text {
        Some(text) => {
            if let Some(parent) = path.parent() {
                fs_err::create_dir_all(parent)?;
            }
            replace_file(path, text)
        }
        None => {
            refuse_during_reset(path)?;
            match fs_err::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            }
        }
    }
}

/// Replaces `path`'s contents in one rename, so the config watcher never
/// reloads a truncated file and resets settings to their defaults. The
/// staging file is private to this save (`0600`). Writes through a symlink,
/// stripping group/other bits (`0o077`) and enforcing `0600` on `config.toml`
/// so a manually created `0644` config becomes `0600` when River Pilot updates it.
pub(crate) fn replace_file(path: &Path, text: &str) -> Result<()> {
    refuse_during_reset(path)?;
    refuse_over_unreadable(path)?;
    use std::io::Write;
    let target = fs_err::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let directory = target.parent().context("config file has no directory")?;
    let name = target
        .file_name()
        .context("config path has no file name")?
        .to_string_lossy();
    let staging = directory.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    let replaced = (|| -> Result<()> {
        {
            #[cfg(unix)]
            let mut staged = {
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&staging)
                    .with_context(|| format!("creating {}", staging.display()))?
            };
            #[cfg(windows)]
            let mut staged = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
                .and_then(|sec| sec.create_new_file(&staging))
                .with_context(|| format!("creating {}", staging.display()))?;
            staged.write_all(text.as_bytes())?;
            staged.sync_all()?;
            #[cfg(unix)]
            if let Ok(metadata) = fs_err::metadata(&target) {
                use std::os::unix::fs::PermissionsExt;
                let is_config_toml = path.file_name().is_some_and(|n| n == "config.toml")
                    || target.file_name().is_some_and(|n| n == "config.toml")
                    || path == file();
                let mode = if is_config_toml {
                    0o600
                } else {
                    metadata.permissions().mode() & 0o700
                };
                fs_err::set_permissions(&staging, std::fs::Permissions::from_mode(mode))?;
            }
        }
        fs_err::rename(&staging, &target)?;
        Ok(())
    })();
    if replaced.is_err() {
        fs_err::remove_file(&staging).ok();
    }
    replaced
}

/// Deep-merges `patch` into `base`; a `null` in the patch removes the key.
fn merge(base: Value, patch: Value) -> Value {
    match (base, patch) {
        (Value::Object(mut base), Value::Object(patch)) => {
            for (key, value) in patch {
                let existing = base.remove(&key).unwrap_or(Value::Null);
                if !value.is_null() {
                    base.insert(key, merge(existing, value));
                }
            }
            Value::Object(base)
        }
        (_, patch) => patch,
    }
}
