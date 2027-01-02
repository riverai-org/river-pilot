use std::{collections::BTreeSet, sync::LazyLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub window: u64,
    #[serde(default)]
    pub context_window: Option<u64>,
    pub instructions: String,
    /// A file whose current contents are the thread's instructions, read on
    /// every model call; `instructions` is unused while it is set. Relative
    /// paths resolve from the repository root of `cwd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions_file: Option<String>,
    /// Instructions kept beside an instructions file: what the model reads
    /// is the file, then these (`instructions::composed`). Unused while no
    /// file is set.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub standing_orders: String,
    /// The agent's own durable working state, injected into every model
    /// call; `scratchpad_revision` guards concurrent edits.
    #[serde(default)]
    pub scratchpad: String,
    #[serde(default)]
    pub scratchpad_revision: u64,
    /// Counts the owner's writes from user edits (`Store::patch`,
    /// `Store::set_unread`) and the turns it starts (`Thread::count_turn`).
    /// An act reply carries the written row, so a window holds its local
    /// edit until a row at least this new arrives.
    #[serde(default)]
    pub rev: u64,
    /// Counts the moves of the thread a user made on this daemon
    /// (`Store::count_move`), on its own threads and replicas alike. A move's
    /// answer carries it, so a window holds the move until a row this new
    /// arrives. It is this daemon's own (`replica::HUB_LOCAL`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub hub_rev: u64,
    pub placement: Placement,
    pub hold: String,
    pub position: i64,
    #[serde(default)]
    pub last_used_at: String,
    /// When the user last used this thread on a model they chose: stamped
    /// on the owner when they create or import the thread, pick its model,
    /// or type to it. `None` while its model is not theirs: an agent or a
    /// teammate's conversation started the thread, an agent set its model
    /// last, or it is the memory agent. A new thread starts on the model of
    /// the thread with the newest stamp, so agents' choices never become
    /// the user's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_model_at: Option<String>,
    pub draft: String,
    pub document: String,
    pub scroll: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_anchor: Option<ScrollAnchor>,
    pub status: Status,
    /// An agent turn owns the thread: it started a turn and has not yet
    /// gone idle. Agent tool requests need one.
    #[serde(default)]
    pub active_turn: bool,
    #[serde(default)]
    pub unread: bool,
    /// Counts the times the owner raised `unread`. A read names the count it
    /// saw, so a thread raised again since stays unread. `None` from an
    /// owner before this field, or one that has not raised it since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
    /// The ssh remote a build before attachment ran this thread on. Kept so
    /// a rollback still sees it and so this build refuses to run the thread
    /// locally until the user rebinds its workspace, which clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// The title is a placeholder; the first message names the thread.
    #[serde(default)]
    pub untitled: bool,
    #[serde(default)]
    pub queue_paused: bool,
    /// The queue was paused by **Stop All Threads**, so **Resume All** may
    /// release it; a thread the user stopped one at a time is left alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped_by_all: bool,
    /// Stop All interrupted this thread mid-turn (rather than only pausing
    /// its tick), so Resume All sends it the recovery request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted_by_all: bool,
    /// The user stopped this thread's turn on its own; a later launch does
    /// not resume it, whatever status the stop left it in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped_by_user: bool,
    #[serde(default)]
    pub warp: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<ForkSource>,
    #[serde(default)]
    pub delegation: Option<Delegation>,
    #[serde(default)]
    pub peer_only: bool,
    /// No input from the user has reached the session since the thread's
    /// last turn ended: only peer events, other threads' requests and
    /// answers, safety-net ticks and restart notices (`Store::folds_reply`).
    /// Set as a turn ends; cleared as the session takes any other input.
    /// An older owner never sets it, so its turns read as the user's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background_turn: bool,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub retire_on_idle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep: Option<ThreadSleep>,
    /// A persistent thread's dated reminder (`sleep.rs`). It never blocks on
    /// open work, the armed tick in `sleep` runs alongside it, and events
    /// keep waking the thread until it fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder: Option<ThreadReminder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<ThreadRetry>,
    /// Why the last turn failed, when River Pilot can recover from it on its own
    /// (`gateway.rs`); cleared by the next status change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_on: Option<FailedOn>,
    #[serde(default)]
    pub compacting: bool,
    /// Tool calls the agent session is executing, in call order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_tools: Vec<String>,
    /// The turn is waiting only on `running_tools`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting_on_tools: bool,
    /// How the thread's sidebar row looks, set by `style_thread`.
    #[serde(default, skip_serializing_if = "crate::style::ThreadStyle::is_empty")]
    pub style: crate::style::ThreadStyle,
    /// Legacy metadata for a shared published thread; conversations forked
    /// from it are read-only children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<Publication>,
    /// Legacy metadata for a read-only conversation forked from a shared
    /// published thread (this thread's parent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<Published>,
    /// The user marked this thread as acting for them: its requests and
    /// answers carry the user's authorization within the standing order
    /// they quote. Only the user sets it (`Action::SetDelegate`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delegate: bool,
    /// Opt-in Code Mode (`exec` QuickJS subprocess + minimal RISC top-level toolset).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub code_mode: bool,
    /// Extension-owned boolean flags persisted with the thread.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub flags: BTreeSet<String>,
    /// The rules this thread's calls pass without asking. The user adds one
    /// by allowing a pending approval for the thread (`Action::Approve`)
    /// and takes it back with `Action::RevokeGrant`; nothing else writes
    /// it. A fork starts without them and retiring the thread clears them.
    #[serde(
        default,
        deserialize_with = "known_rules",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub allowed: Vec<ApprovalRule>,
    /// The thread never idles: events wake it and an armed tick in `sleep`
    /// is the safety net (`sleep.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent: Option<Persistence>,
    /// The open task this thread went idle with and the nudge that brings
    /// it back to work (`nudge.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge: Option<Nudge>,
    /// What the thread still waits for while idle, so its row does not read
    /// as finished (`waiting.rs`). Shown only: nothing wakes for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<WaitingFor>,
    /// The host id of the daemon that owns this thread: the only one that
    /// runs its agent loop. Every other daemon holds a replica it never
    /// writes except from the owner's events (`replica.rs`).
    #[serde(default)]
    pub host: String,
    /// Set when this copy gave up the lease: the thread now appends on
    /// another host and this one is read-only (`records.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<MovedTo>,
    /// Counts handoffs: each move reserves the next value, and the
    /// manifest carries it. A moved copy takes the lease back only from a
    /// manifest with a higher count (`records.rs`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub lease: u64,
    /// What `warp spawn` made this thread for; `None` is an ordinary thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// The memory agent (`crate::memory_agent`): the one standing thread
    /// that files memory proposals; its tools are memory's alone. A flag
    /// rather than a role, so a build from before it reads the thread as
    /// an ordinary one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub memory_agent: bool,
    /// Memory's own hold on the memory agent's queue while memory is off
    /// (`memory_agent::follow_setting`): beside the user's pause and
    /// Stop, which it never touches. Delivery waits while either holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub memory_hold: bool,
    /// The memory agent's dream is reading conversations
    /// (`memory_agent::dream_for_slot`): work that is no turn of the
    /// thread, shown so a window offers to stop it. True only while this
    /// process runs the analyses; cleared at startup.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dreaming: bool,
    /// The thread this one answers to (`warp report`): its `notify_user`
    /// messages reach that thread as peer events instead of the user,
    /// unless it acts for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_to: Option<String>,
    /// The delivery awaiting the parent's review: stamped whenever a
    /// delegated child's result becomes reviewable and named by
    /// `warp acknowledge` to accept exactly that result without ending the
    /// delegation. A later result stamps a new id. A `ResultReady` child
    /// with no delivery and no `acknowledged` is a result from before
    /// deliveries had ids (an older owner, or a row an older daemon saved):
    /// still awaiting review, given an id when its owner opens the store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    /// The delivery the parent accepted with `warp acknowledge` while the
    /// delegation continued: the child stays `ResultReady`, settled with
    /// nothing to review, a state every daemon schedules. An older daemon
    /// drops this field when it saves the row, so a result it completes
    /// after a rollback awaits review again. Cleared by the next result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged: Option<String>,
    /// When this persistent thread last got a restart notice; a restart
    /// within `sleep::RESTART_NOTICE_COALESCE_SECS` of it sends no new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_notice_at: Option<String>,
    /// Worktree cleanup removed this thread's worktree after its pull
    /// request merged (`crate::worktree_cleanup`), beside the failed setup
    /// whose intent recreates it. The next setup or binding clears it; an
    /// older build ignores it and shows the plain failed setup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_removed: Option<RemovedWorktree>,
    /// Durable marker set once this thread overflows from a free/trace-shared
    /// provider onto private wallet credits (either via 1-click user action
    /// or opt-in auto-overflow). Guarantees the thread never silently reverts
    /// to a trace-shared route when free rolling windows reset. An older
    /// daemon drops this field when it rewrites the thread row, though the
    /// explicit `<wallet-provider>/<model>` reference in `model` remains set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub privacy_locked: bool,
    /// Durable one-way marker set once a sharing-capable service returns a
    /// positive no-trace signal for this thread (such as `x-river-pilot-no-trace: 1`
    /// or `x-river-pilot-trace-state: no-store`), or inherited by a fork.
    /// Strictly monotonic (`false -> true`); omitted when `false` (unlocked
    /// threads omit the `x-river-pilot-trace` header).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_trace: bool,
    /// The thread was deleted: the row stays, retired and emptied, and
    /// every write to it or its rows fails with `store::Deleted`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
    /// Set only on the UI's copy (`Store::view`): closing deletes the thread
    /// without losing saved content (`Store::closable`).
    #[serde(
        default,
        skip_deserializing,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub closable: bool,
}

impl Thread {
    /// Counts a turn the owner starts (`Store::event`, `prepare_peer_wake`).
    pub fn count_turn(&mut self) {
        self.rev += 1;
    }

    /// A new turn ends the wait the thread put in words.
    pub fn end_worded_wait(&mut self) {
        let waiting = self.waiting_for.take().unwrap_or_default();
        self.waiting_for = WaitingFor {
            text: None,
            ..waiting
        }
        .some();
    }

    /// Marks the thread unread on its owner and counts the raise.
    pub fn raise_unread(&mut self) {
        self.unread = true;
        self.unread_rev = Some(self.unread_rev.unwrap_or(0) + 1);
    }
}

/// A one-shot reviewer reports to `author` and then retires itself
/// (`store.rs`); a follow-up request from `author` reactivates it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Role {
    Reviewer { author: String },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MovedTo {
    pub host: String,
    pub name: String,
    pub at: String,
    /// The handoff is reserved but not confirmed: the destination may or
    /// may not hold the thread yet (`records::move_to_host`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

impl Thread {
    /// The thread does delegated work for its parent, as opposed to being a
    /// published thread's conversation, which never awaits acceptance.
    pub fn delegated(&self) -> bool {
        self.parent.is_some() && self.published.is_none()
    }

    /// A delegated child's result becomes reviewable: the parent accepts
    /// it with `warp finish` (ending the delegation) or `warp acknowledge`
    /// naming this delivery (continuing it). Every new result gets a new
    /// id, so an acknowledgement of a superseded one is refused.
    pub fn await_review(&mut self) {
        self.delegation = Some(Delegation::ResultReady);
        self.delivery = Some(uuid::Uuid::new_v4().to_string());
        self.acknowledged = None;
    }

    /// A delegated child's result awaits its parent's review: it is
    /// `ResultReady` and the parent has not acknowledged its result.
    pub fn awaiting_review(&self) -> bool {
        self.delegation == Some(Delegation::ResultReady) && self.acknowledged.is_none()
    }

    /// A persistent thread whose safety-net tick is armed, as opposed to a
    /// `sleep_thread` deadline the agent chose.
    pub fn armed_tick(&self) -> bool {
        self.persistent.is_some() && self.sleep.as_ref().is_some_and(|sleep| sleep.tick)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Persistence {
    pub tick_secs: u64,
    /// Failed, disconnected, or killed turns since a turn last ended idle;
    /// drives the re-arm backoff.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failures: u32,
    /// Consecutive zero-tool, silent safety-net ticks; drives exponential
    /// quiet backoff (`crate::sleep::tick_interval`), resetting on any
    /// non-tick turn, tool call, or text reply.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub quiet_ticks: u32,
    /// Longest interval, in minutes, this thread's quiet ticks back off to,
    /// over `ticks.toml`'s `tickBackoffMaxMinutes`; 0 turns backoff off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick_backoff_max_minutes: Option<u64>,
    /// Earliest UTC RFC3339 timestamp to attempt the next safety-net tick
    /// after a quota-exhausted failure (from the service's `reset_at` or a
    /// cooldown floor), preventing 1m/2m/4m retry storms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<String>,
    /// The latest turn that ended failed, disconnected, or killed; kept
    /// when `failures` resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<TurnFailure>,
    /// When the safety-net tick is due (UTC RFC3339) while the thread
    /// delegates or waits on running tools. An idle thread's tick is its
    /// `sleep`; this one is kept apart so that clients and builds that read
    /// `sleep` as the thread sleeping never take a working thread for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy_tick: Option<String>,
}

impl Persistence {
    pub const fn new(tick_secs: u64) -> Self {
        Self {
            tick_secs,
            failures: 0,
            quiet_ticks: 0,
            tick_backoff_max_minutes: None,
            retry_after: None,
            last_failure: None,
            busy_tick: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct TurnFailure {
    pub at: String,
    pub reason: String,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// The first of these that is set is what the thread waits for. Every field is
/// optional, so an older reader takes a row with a kind of wait it lacks.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WaitingFor {
    /// The thread it said it waits for; ends when that one sends something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Who or what else it said it waits for; ends with its next turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The numbers of the open pull requests it drives.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prs: Vec<i64>,
}

impl WaitingFor {
    /// `None` when nothing is left to wait for.
    pub fn some(self) -> Option<Self> {
        (self != Self::default()).then_some(self)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Nudge {
    /// The open task, one line, while the thread is idle with it; empty
    /// while it works.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task: String,
    /// When the nudge prompt is due; absent while the thread works, after
    /// the last allowed nudge, or with nudging disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// Nudges sent since `request` started.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub count: u32,
    /// The request the count belongs to; a different request resets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// Consecutive failed attempts to wake this due nudge (drives exponential
    /// retry backoff; omitted when zero).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failures: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Publication {
    pub name: String,
    pub description: String,
    /// Logins or `@domain`s that may message it; empty admits the tailnet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audience: Vec<String>,
    /// Standing instructions for each conversation thread.
    #[serde(default)]
    pub instructions: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Published {
    pub agent: String,
    pub conversation: String,
    pub caller: Caller,
}

/// Who started a teammate's conversation with a published thread. The team
/// directory that set it is gone; threads it made keep it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Caller {
    pub login: String,
    /// The caller host's id.
    pub host: String,
    pub host_name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct ScrollAnchor {
    pub id: String,
    pub offset: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForkSource {
    pub thread_id: String,
    pub event_seq: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRetry {
    pub attempt: u32,
    /// Zero while the model endpoint is unreachable or rate limited: a
    /// window, not a count, bounds those retries.
    pub max_attempts: u32,
    pub retry_at: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreachable_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limited_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_busy_scope"
    )]
    pub busy_scope: Option<river_pilot_harness::BusyScope>,
}

/// Accepts unknown future `busyScope` values as `None` so older daemons can
/// read retry rows written by a newer release during rollback or sync.
fn deserialize_busy_scope<'de, D>(
    deserializer: D,
) -> Result<Option<river_pilot_harness::BusyScope>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<String> = Option::deserialize(deserializer)?;
    Ok(raw.and_then(|value| match value.as_str() {
        "account" => Some(river_pilot_harness::BusyScope::Account),
        "model" => Some(river_pilot_harness::BusyScope::Model),
        "service" => Some(river_pilot_harness::BusyScope::Service),
        _ => None,
    }))
}

/// A failure River Pilot recovers from without a human: the model endpoint at
/// `base_url` never answered between `since` and the end of the retry
/// window. The gateway probe resumes the thread once the endpoint answers.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FailedOn {
    #[serde(rename_all = "camelCase")]
    Gateway {
        base_url: String,
        since: String,
        attempts: u32,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ThreadSleep {
    pub until: String,
    pub reminder: String,
    pub pending: bool,
    /// A persistent thread's armed safety-net tick rather than a reminder.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tick: bool,
    /// Consecutive failed attempts to wake this due sleep/tick (drives
    /// exponential retry backoff; omitted when zero).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failures: u32,
    /// The interval an armed tick waits (`crate::sleep::tick_interval` when
    /// armed), which its notice reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ThreadReminder {
    pub until: String,
    pub text: String,
    /// Consecutive failed attempts to wake this due reminder (drives
    /// exponential retry backoff; omitted when zero).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failures: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Delegation {
    Working,
    ResultReady,
    Finished,
}

/// A Markdown link, which a provisional title shows as its label: a pasted
/// file's `[name](<path>)` or a thread's `[@Title](thread:<id>)`.
static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[([^\[\]\n]+)\]\((?:<[^<>\n]+>|[^\s()<>]+)\)").expect("link pattern")
});

pub fn title_from(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("New thread");
    let line = LINK.replace_all(line, "$1");
    let mut title = String::new();
    for word in line.split_whitespace() {
        if !title.is_empty() && title.len() + word.len() + 1 > 60 {
            title.push('…');
            break;
        }
        if !title.is_empty() {
            title.push(' ');
        }
        title.push_str(word);
    }
    title.trim_end_matches(['.', ':', ',']).to_owned()
}

/// The merged pull request whose worktree cleanup removed, and where the
/// thread's next turn recreates it: a fresh worktree at `path` on `branch`,
/// off the default branch of the repository whose main checkout is
/// `repository`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RemovedWorktree {
    pub pull_request: String,
    pub number: u64,
    pub branch: String,
    pub path: String,
    pub repository: String,
    /// The removal is under way: the thread is parked on it, and a startup
    /// that finds it set settles the thread (`worktree_cleanup::recover`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removing: bool,
    /// While `removing`, the removal has begun deleting the folder. Until
    /// it has, a startup gives the folder back to the thread as it is,
    /// however it was changed (`worktree_cleanup::recover`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleting: bool,
    /// While `removing`, the note the thread had before it was parked, when
    /// an earlier cleanup had already left it dormant: what a cancelled
    /// removal gives back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Box<RemovedWorktree>>,
}

/// Workspace preparation still running or failed in the background. `None`
/// means the workspace is ready.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    pub state: SetupState,
    /// Shown to the user, and on every linked host and phone: it is
    /// written without the credentials a remote URL in it can carry
    /// (`crate::credentials`).
    #[serde(serialize_with = "crate::credentials::serialize_scrubbed")]
    pub detail: String,
    /// Why a setup failed, when the cause has a specific remedy the
    /// interface can offer (`branch_deleted` → recreate the worktree off
    /// the default branch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<SetupFailure>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SetupFailure {
    /// The thread's branch is gone from `origin` (its pull request merged
    /// and the branch was deleted), so the worktree cannot be recreated
    /// from it.
    BranchDeleted,
    /// The repository's main checkout is not on this machine.
    RepositoryMissing,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SetupState {
    Preparing,
    Failed,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Placement {
    Active,
    Backlog,
    Retired,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Idle,
    Running,
    Waiting,
    Delegating,
    Failed,
    Disconnected,
    Killed,
}

impl Status {
    pub fn busy(self) -> bool {
        matches!(self, Self::Running | Self::Waiting | Self::Delegating)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub cwd: String,
    pub repository: Option<String>,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub dirty: bool,
    pub observed_at: String,
    /// The ssh remote a build before attachment observed this workspace on.
    /// Carried through saves, archives, and restores untouched so a rollback
    /// still sees it; a workspace this build observes has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ThreadActivity {
    pub edits: u64,
    pub added: u64,
    pub removed: u64,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    pub thread_id: String,
    pub kind: ItemKind,
    pub text: String,
    pub state: ItemState,
    /// Whether assistant prose breaks a working block in Updates; ignored for other kinds.
    #[serde(default)]
    pub display: ItemDisplay,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_to: Option<String>,
    /// What a user-side message is; clients render it from this, and older
    /// items have only `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<crate::message::Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Request>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<String>,
    /// The thread that sent this message, when it came from another thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The thread a final reply answers, when another thread made the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_at: Option<String>,
    /// An assistant message published with `notify_user`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notification: bool,
    /// The message the user typed while the thread was working that this
    /// `notify_user` message is the first answer to (`Store::address_answer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<crate::needs_human::DeclaredNeed>,
    /// The final reply to a human-addressed request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply: bool,
    /// User message ID this reply or notification answered, when recorded by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Whether this human-facing answer has not yet been acknowledged by the user.
    /// Absent on pre-upgrade items (treated as acknowledged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unacked: Option<bool>,
    /// A prompt River Pilot's scheduler wrote (a tick or reminder), not the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scheduled: bool,
    /// How a peer item arrived: the event kind and the request it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<PeerDelivery>,
    /// A user message whose session marks it read (`read_at`); a message an
    /// older daemon took has neither.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaits_read: bool,
    /// When the endpoint answered the first model request carrying this user
    /// message (`river_pilot_harness::Event::Delivered`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ItemDisplay {
    #[default]
    Reply,
    Background,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PeerDelivery {
    pub kind: crate::delegation::PeerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_status: Option<String>,
    /// The event is an advisory peer review (`PeerEvent::review`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfo {
    pub name: String,
    pub arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// How a shell command ended; absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Per-line nested tool execution trace for Code Mode `exec` calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_trace: Option<Vec<river_pilot_harness::code_mode::ExecTraceEntry>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ItemKind {
    System,
    User,
    Peer,
    Assistant,
    Reasoning,
    Tool,
    Error,
    Approval,
    Question,
    Compaction,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ItemState {
    Running,
    Complete,
    Pending,
    Resolved,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Request {
    pub id: String,
    pub question: bool,
    /// Whether the thread waits on the answer, which holds its requests open
    /// until the question is answered or dismissed. `None`, from a build
    /// before this field, waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<Question>,
    #[serde(
        default,
        rename = "skipReason",
        skip_serializing_if = "Option::is_none"
    )]
    pub skip_reason: Option<String>,
    /// The user resolved the question without answering it. Nothing reached
    /// the model and no turn started; `questions` carry no answers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dismissed: bool,
    /// Why an approval is asked. `None` on a question, and on an approval
    /// from a daemon before this field.
    #[serde(
        default,
        deserialize_with = "known_rule",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<ApprovalRule>,
    /// Set when `ask_question` posted its questions as one form: one
    /// Needs-you card, answered together. `None` on every other request,
    /// and on any from a build before forms, which shows the questions as a
    /// batch without the form's title or note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Form>,
}

/// A question batch asked as one form (`questions::FormInput`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Form {
    /// The form's headline, the title of its Needs-you card.
    pub title: String,
    /// What the user wrote for the whole form, recorded with the answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The setting that makes a call wait for the user's approval: the reason
/// an approval gives, and what a thread's standing approval covers.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalRule {
    /// `policy.edits` asks before a call that edits files.
    Edits,
    /// `policy.shell` asks before a shell command.
    Shell,
    /// Editing or writing inside `.git/` (or worktree git metadata), inside River Pilot config/data/state or credential directories, or at a path that cannot be resolved or checked safely.
    RestrictedEdit,
    /// Writing outside the workspace and the thread's private `TMPDIR`, opening/spawning workspaces outside this repository, or side-effecting git/forge actions (`commit`, `create_worktree`, `merge_pr`) when approvals are on.
    External,
    /// Spawning a thread on another host while `policy.shell` is `Ask`.
    RemoteSpawn,
    /// Reading outside the workspace or in sensitive directories when approvals are on.
    SensitiveRead,
    /// First-time per-device consent before an agent controls or screenshots a simulator.
    SimulatorDevice,
    /// Permission check for `install`, `launch`, and `open_url` on a simulator.
    SimulatorAction,
    /// Publishing or sharing a local artifact externally via an agent tool call.
    Share,
}

impl ApprovalRule {
    /// The rule that makes a call of `class` wait, when one can.
    pub fn of(class: river_pilot_harness::Class) -> Option<Self> {
        match class {
            river_pilot_harness::Class::Edit => Some(Self::Edits),
            river_pilot_harness::Class::Shell => Some(Self::Shell),
            river_pilot_harness::Class::RestrictedEdit => Some(Self::RestrictedEdit),
            river_pilot_harness::Class::External => Some(Self::External),
            river_pilot_harness::Class::RemoteSpawn => Some(Self::RemoteSpawn),
            river_pilot_harness::Class::SensitiveRead => Some(Self::SensitiveRead),
            river_pilot_harness::Class::Share => Some(Self::Share),
            _ => None,
        }
    }

    /// Whether the user may allow this rule for a whole thread. Per-device simulator consent
    /// is persisted globally per UDID instead; restricted edits, sensitive reads, remote spawns,
    /// and external actions always require explicit one-time approval.
    pub fn grantable(self) -> bool {
        matches!(self, Self::Edits | Self::Shell | Self::SimulatorAction)
    }
}

/// Reads a rule, taking one a newer daemon wrote and this one does not know
/// as absent, so the item still decodes.
fn known_rule<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ApprovalRule>, D::Error> {
    Ok(Option::<Value>::deserialize(deserializer)?
        .and_then(|rule| serde_json::from_value(rule).ok()))
}

/// `known_rule` for a thread's standing approvals: an unknown rule allows
/// nothing here.
fn known_rules<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ApprovalRule>, D::Error> {
    Ok(Vec::<Value>::deserialize(deserializer)?
        .into_iter()
        .filter_map(|rule| serde_json::from_value(rule).ok())
        .collect())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Question {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommendations: Vec<String>,
    /// What the user had to do or provide, as the asking thread wrote it.
    #[serde(default, rename = "blockedOn", skip_serializing_if = "Option::is_none")]
    pub blocked_on: Option<String>,
    /// The situation and proposal the user decided from, as the asking
    /// thread wrote it: the scope an answer approves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<crate::questions::Answer>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
pub struct Skill {
    pub name: String,
    pub path: String,
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub path: String,
    pub name: String,
    pub media_type: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RuntimeEvent {
    #[serde(rename_all = "camelCase")]
    Reply {
        #[serde(default)]
        input_id: Option<String>,
        #[serde(default)]
        item_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Notification {
        item: Box<Item>,
        input_id: String,
        #[serde(default)]
        priority: crate::notify::Priority,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alert_text: Option<String>,
    },
    Compacting {
        compacting: bool,
    },
    Tools {
        running: Vec<String>,
        waiting: bool,
    },
    Retry {
        retry: Option<ThreadRetry>,
        discarded: Vec<String>,
    },
    Item {
        item: Box<Item>,
    },
    #[serde(rename_all = "camelCase")]
    Status {
        status: Status,
        /// Marks the status that starts an agent turn.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        turn: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed_on: Option<FailedOn>,
    },
    Thread {
        thread: Box<Thread>,
    },
    Edit {
        path: String,
        added: u32,
        removed: u32,
    },
    Command {
        text: String,
        exit_code: Option<i32>,
    },
    Head {
        oid: String,
        subject: String,
    },
    Usage {
        used: u64,
        window: u64,
        trigger: u64,
        /// True between model responses, when `used` is a chars/4 estimate of
        /// what the next request holds (plus streamed output so far).
        #[serde(default)]
        estimated: bool,
    },
    Context {
        breakdown: river_pilot_harness::Breakdown,
    },
    Compacted,
    SkillRead {
        path: String,
    },
    #[serde(rename_all = "camelCase")]
    ExecTrace {
        call_id: String,
        entries: Vec<river_pilot_harness::code_mode::ExecTraceEntry>,
        #[serde(default)]
        raw_nested_output_bytes: u64,
    },
    #[serde(rename_all = "camelCase")]
    Call {
        response_id: String,
        /// When the request left the harness; `started_at` is the server's
        /// first stream event, so the gap between them is the prefill wait.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_at: Option<String>,
        /// When the winning HTTP attempt left the client, excluding any prior
        /// retry backoff sleep.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt_requested_at: Option<String>,
        started_at: String,
        first_item_at: Option<String>,
        /// When the first visible assistant text delta or tool call arrived on
        /// the winning attempt (after any leading reasoning/thinking block).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        first_visible_at: Option<String>,
        completed_at: String,
        /// Total attempts made before this call succeeded; omitted for
        /// first-attempt calls (`<= 1`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempts: Option<u32>,
        usage: river_pilot_harness::Usage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        routing: Option<Box<river_pilot_harness::Routing>>,
        /// `Prefix::request_hash` of the request this call answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_hash: Option<String>,
        /// `Prefix::prefix_hash` of the request this call answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix_hash: Option<String>,
        /// The call summarized history for a compaction rather than answering
        /// the thread.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        compaction: bool,
    },
    ModelItem {
        item: Value,
    },
    Compaction {
        /// What readers that predate hosted records replay: no hosted record.
        items: Vec<Value>,
        /// The full ordered snapshot, hosted records included, when it
        /// differs from `items`. Older readers ignore the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        full: Option<Vec<Value>>,
    },
}
