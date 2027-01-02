#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use base64::Engine;
use parking_lot::Mutex;
use river_pilot_harness::{
    Approval, Effect, Event, Handle, Host, Input, ResponsesClient, Settings, Spec,
    Status as HarnessStatus,
    coordinator::KILL_GRACE,
    item::{FunctionCall, Role},
    tools::BoxFuture,
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use tokio::{
    sync::{OwnedMutexGuard, mpsc, oneshot},
    time::{Instant, timeout, timeout_at},
};
use tracing::{debug, error, warn};

use crate::{
    app::Core,
    model::{
        ApprovalRule, Attachment, FailedOn, Item, ItemKind, ItemState, Placement, Request,
        RuntimeEvent, Skill, Status, Thread,
    },
    team_sharing::{HostedSession, carried_hosted_prev_req, resolve_hosted_session_for_turn},
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TurnShape {
    cwd: String,
    model: String,
    effort: String,
    window: u64,
    warp_styling: bool,
    page_replies: bool,
    daily: bool,
    rich_html_briefs: bool,
    delegate: bool,
    code_mode: bool,
    /// The web search a session offers; a change starts a new session at
    /// the thread's next turn.
    search: SearchOffer,
    /// The thread's memory participation (`crate::memory::participation`):
    /// consuming offers `recall` and the guidance, capturing offers the
    /// write tools; a change lists or drops them at the thread's next turn.
    memory: crate::memory::Participation,
    /// For the memory agent: whether the user lets it act without asking
    /// (`crate::memory_agent::autonomous`); a change lists or drops
    /// `revise_memory` at its next turn. False for every other thread, so
    /// the setting restarts no session but the agent's.
    memory_autonomy: bool,
    /// How long an idle session keeps the thread's history (`release_after`);
    /// the thread becoming persistent, or its tick changing, starts a new
    /// session at its next turn.
    release_after: Duration,
    /// The model's `Steering`; a change to `steering.toml` starts a new
    /// session at the thread's next turn.
    sampling_steer: river_pilot_harness::SamplingSteer,
    /// Active automatic-compaction trigger cap (`compaction_max_tokens`);
    /// becoming persistent or editing `compaction.toml` starts a new session
    /// at the thread's next turn.
    compaction_max_tokens: Option<u64>,
    /// Whether this session is isolated for an external-team turn (no global
    /// `AGENTS.md`, no user skills, no owner workspace/instructions/scratchpad,
    /// no personal memory, no provider-hosted `web_search`). Flipping between
    /// owner and external turns always restarts the session cleanly.
    external_team: bool,
    hosted_session: Option<Arc<HostedSession>>,
}

impl TurnShape {
    pub(crate) fn of(thread: &Thread, config: &crate::config::Config) -> Self {
        let model = if thread.model.is_empty() {
            &config.default_model
        } else {
            &thread.model
        };
        Self {
            cwd: thread.cwd.clone(),
            model: model.clone(),
            effort: thread.effort.clone(),
            window: thread.context_window.unwrap_or(thread.window),
            warp_styling: config.warp_styling,
            page_replies: config.page_replies,
            daily: config.daily,
            rich_html_briefs: config.briefs.rich_html,
            delegate: thread.delegate,
            code_mode: thread.code_mode,
            search: SearchOffer::default(),
            memory: crate::memory::Participation::NONE,
            memory_autonomy: crate::memory_agent::is_agent(thread)
                && config.memory.enabled
                && config.memory_agent.autonomous,
            release_after: release_after(thread),
            sampling_steer: config.steering.sampling_steer(model),
            compaction_max_tokens: compaction_max_tokens(thread, &config.compaction),
            external_team: false,
            hosted_session: None,
        }
    }

    /// Compare the same budget we give the harness. A late model listing
    /// can change the default between turns without a thread settings edit.
    pub(crate) fn with_catalog(
        mut self,
        config: &crate::config::Config,
        catalog: &crate::providers::Catalog,
    ) -> Self {
        self.window = catalog.session_window(config, &self.model, self.window);
        self
    }

    pub(crate) fn with_search(self, search: SearchOffer) -> Self {
        Self { search, ..self }
    }

    pub(crate) fn with_memory(self, memory: crate::memory::Participation) -> Self {
        Self { memory, ..self }
    }

    pub(crate) fn with_external_team(self, external_team: bool) -> Self {
        Self {
            external_team,
            ..self
        }
    }
}

/// The web search a session offers: the provider-hosted search's options,
/// and whether the `web_search` tool is listed, through the user's Serper
/// key or, without one, the account the model signs in with
/// (`crate::account_search`). With both, the hosted search replaces the tool
/// for OpenAI and Claude
/// (`river_pilot_harness::hosted_search::without_replaced`), and the other
/// providers, and models whose preset prefers it
/// (`Dialect::prefers_search_tool`), use the tool.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SearchOffer {
    pub hosted: Option<river_pilot_harness::HostedSearch>,
    pub serper: bool,
}

impl SearchOffer {
    /// What a session gets: a published thread's conversation keeps only
    /// `escalate`, so it gets no search of either kind.
    pub(crate) fn for_session(&self, published: bool) -> Self {
        if published {
            Self::default()
        } else {
            self.clone()
        }
    }
}

pub(crate) fn search_offer(
    setting: &crate::config::WebSearchMode,
    serper_key: bool,
    account: bool,
) -> SearchOffer {
    use crate::config::SearchMode;
    match setting.resolved() {
        SearchMode::Hosted => SearchOffer {
            hosted: Some(setting.hosted.clone()),
            serper: account || (setting.serper_fallback && serper_key),
        },
        SearchMode::Serper => SearchOffer {
            hosted: None,
            serper: account || serper_key,
        },
        SearchMode::None => SearchOffer::default(),
    }
}

/// How long Stop waits for the loop to cancel its turn before killing the
/// session instead.
pub(crate) const STOP_DEADLINE: Duration = Duration::from_secs(10);
/// Lock wait plus write time for one history item above which the consumer logs it.
const SLOW_PERSIST: Duration = Duration::from_secs(1);
/// How long an idle session keeps its thread's history in memory
/// (`Settings::release_after`). Its next turn reads it back from the store,
/// which takes seconds for a long history, so the wait is long enough that
/// few turns pay for it. Meanwhile `process::start` returns freed heap.
pub const RELEASE_AFTER: Duration = Duration::from_secs(2 * 60 * 60);

/// `RELEASE_AFTER` for `thread`, past its tick when it is persistent: a
/// standing thread wakes on its own tick, and reading a long history back
/// each time costs more than keeping it.
pub(crate) fn release_after(thread: &Thread) -> Duration {
    #[cfg(test)]
    if let Some(after) = RELEASE_AFTER_FOR.lock().get(&thread.id) {
        return *after;
    }
    RELEASE_AFTER
        + thread
            .persistent
            .as_ref()
            .map_or(Duration::ZERO, |persistence| {
                Duration::from_secs(persistence.tick_secs)
            })
}

/// A reload of a released history a test holds, once, for the thread it
/// names: the first is sent as the read starts, and the read waits for the
/// second.
#[cfg(test)]
pub(crate) type HistoryHold = (oneshot::Sender<()>, oneshot::Receiver<()>);

#[cfg(test)]
pub(crate) static HISTORY_HOLDS: LazyLock<Mutex<HashMap<String, HistoryHold>>> =
    LazyLock::new(Mutex::default);

/// Async barriers pausing `Agent::approval` before registration or before
/// `record_or_grant_approval` (cancellation-capable `.await` points for tests).
#[cfg(test)]
pub(crate) static APPROVAL_BEFORE_REGISTER_HOLDS: LazyLock<Mutex<HashMap<String, HistoryHold>>> =
    LazyLock::new(Mutex::default);

#[cfg(test)]
pub(crate) static APPROVAL_BEFORE_RECORD_HOLDS: LazyLock<Mutex<HashMap<String, HistoryHold>>> =
    LazyLock::new(Mutex::default);

/// How many times a stop (`Agent::stop`) polled, every 10 ms, for an input
/// handed to a thread's session to begin its turn, by thread: a test reads
/// it to check a stop did not wait for a session reading its history back.
#[cfg(test)]
pub(crate) static STOP_WAIT_POLLS: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(Mutex::default);

/// A delayed stop (`stop_once_started`) held once for the thread a test
/// names, at its decision: the first is sent once it has checked whether the
/// turn is still the one it was for, and before it stops it; it then waits
/// for the second, up to a second; the third is sent when it is done.
#[cfg(test)]
pub(crate) type DelayedStopHold = (
    oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
    oneshot::Sender<()>,
);

#[cfg(test)]
pub(crate) static DELAYED_STOP_HOLDS: LazyLock<Mutex<HashMap<String, DelayedStopHold>>> =
    LazyLock::new(Mutex::default);

/// `release_after` for the threads a test names, in place of `RELEASE_AFTER`.
#[cfg(test)]
pub(crate) static RELEASE_AFTER_FOR: LazyLock<Mutex<HashMap<String, Duration>>> =
    LazyLock::new(Mutex::default);

/// Numbers each approval registration so a superseded waiter never overwrites a
/// replacement's map entry or persisted approval item.
static APPROVAL_GENS: AtomicU64 = AtomicU64::new(1);

/// Per-thread, per-epoch, per-session lifetime across overlapping in-turn
/// (`SESSION`) `Agent::approval` waiters that hold `Status::Waiting` and
/// restore `Status::Running` when the last waiter exits.
#[derive(Default)]
struct ApprovalLifetime {
    /// Registered in-turn waiters in this session whose exit/cleanup has not completed.
    waiters: usize,
    /// True once at least one in-turn waiter in this session committed `Status::Waiting`.
    persisted: bool,
}

struct ApprovalRelease {
    /// Whether this waiter still owns the persisted DB item for its item ID.
    is_persisted_owner: bool,
    /// Whether this waiter was the last active waiter of a persisted in-turn
    /// lifetime in its session and must restore `Status::Running`.
    restore_running: bool,
}

/// Process-local pending approvals and per-session in-turn wait lifetimes.
/// Lock order: `store -> handles -> approvals -> (kills | stop_epochs | fenced_through)`.
/// Never acquire `store` or `handles` while holding `approvals`.
#[derive(Default)]
struct ApprovalState {
    pending: HashMap<String, PendingApproval>,
    lifetimes: HashMap<(String, Epochs, Option<u64>), ApprovalLifetime>,
    /// Generation that most recently persisted the approval DB item for
    /// `(thread_id, item_id)`. Updated only when a pending item commits to
    /// SQLite so an unrecorded same-ID waiter can never orphan a persisted item.
    persisted_gen: HashMap<(String, String), u64>,
    /// Single-use `(thread_id, args_hash) -> (epochs, confirmation_digest)`
    /// bindings for human-approved `share_artifact(op="publish")` tool calls.
    share_digests: HashMap<(String, String), (Epochs, String)>,
}

impl ApprovalState {
    fn insert_pending(
        &mut self,
        thread_id: &str,
        item_id: &str,
        epochs: Epochs,
        answer: oneshot::Sender<bool>,
        (reason, human_only, required_share_digest): (Option<ApprovalRule>, bool, Option<String>),
        turn_session: Option<Option<u64>>,
    ) -> u64 {
        let generation = APPROVAL_GENS.fetch_add(1, Ordering::Relaxed);
        let session = turn_session.flatten();
        self.pending.insert(
            item_id.to_owned(),
            PendingApproval {
                answer,
                thread: thread_id.to_owned(),
                reason,
                claim: None,
                generation,
                external: turn_session.is_none(),
                session,
                human_only,
                required_share_digest,
            },
        );
        if let Some(session) = turn_session {
            self.lifetimes
                .entry((thread_id.to_owned(), epochs, session))
                .or_default()
                .waiters += 1;
        }
        generation
    }

    fn release_waiter(&mut self, wait: &ApprovalWait, recorded_item: bool) -> ApprovalRelease {
        if self
            .pending
            .get(&wait.item_id)
            .is_some_and(|pending| pending.generation == wait.generation && pending.claim.is_none())
        {
            self.pending.remove(&wait.item_id);
        }
        let gen_key = (wait.thread_id.clone(), wait.item_id.clone());
        let is_persisted_owner =
            recorded_item && self.persisted_gen.get(&gen_key).copied() == Some(wait.generation);
        if is_persisted_owner {
            self.persisted_gen.remove(&gen_key);
        }
        let mut restore_running = false;
        if wait.turn_epoch.is_some() {
            let key = (
                wait.thread_id.clone(),
                wait.initial_epochs,
                wait.turn_session,
            );
            if let Some(lifetime) = self.lifetimes.get_mut(&key) {
                lifetime.waiters = lifetime.waiters.saturating_sub(1);
                if lifetime.waiters == 0 {
                    restore_running = lifetime.persisted;
                    self.lifetimes.remove(&key);
                }
            }
        }
        ApprovalRelease {
            is_persisted_owner,
            restore_running,
        }
    }
}

/// An approval the user has not answered.
struct PendingApproval {
    answer: oneshot::Sender<bool>,
    thread: String,
    reason: Option<ApprovalRule>,
    /// Set while the user is allowing it for the rest of its thread and the
    /// grant is being saved (`Agent::approve_for_thread`), to that call's
    /// own claim: only that call answers it. It still counts as waiting on
    /// the user.
    claim: Option<u64>,
    generation: u64,
    external: bool,
    session: Option<u64>,
    human_only: bool,
    /// When set, `Action::Approve { allow: true }` must echo this exact
    /// `confirmationDigest` in `answers["confirmationDigest"]` so older clients
    /// lacking public-snapshot UI/revocation support cannot approve it.
    required_share_digest: Option<String>,
}

/// Numbers each claim `Agent::approve_for_thread` makes, so it settles only
/// the approval it claimed.
static CLAIMS: AtomicU64 = AtomicU64::new(0);

/// What a session start reads from the store, before it takes `handles`.
struct Stored {
    history: river_pilot_harness::History,
    thread_instructions: String,
    session_profile: Option<crate::modules::SessionProfile>,
}

impl Stored {
    fn read(core: &Core, thread: &Thread, external_team: bool) -> Result<Self> {
        if let Some(remote) = &thread.remote {
            bail!(
                "This thread ran on {remote} over ssh in an earlier River Pilot; that path is gone. Change its workspace to a folder on this machine (or attach River Pilot to the host) before using it."
            );
        }
        #[cfg(test)]
        BEFORE_SESSION_HISTORY.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        let (history, thread_instructions) = {
            let reader = core.state.reader.lock();
            let mut history = reader.history(&thread.id)?;
            if external_team {
                sanitize_external_team_history(&reader, &thread.id, &mut history)?;
            }
            let thread_instructions = if external_team {
                String::new()
            } else {
                crate::instructions::effective_checked_for_thread(
                    &reader,
                    thread,
                    thread
                        .instructions_file
                        .as_deref()
                        .map(|_| thread.instructions.as_str()),
                )?
            };
            (history, thread_instructions)
        };
        let session_profile = crate::modules::session_profile(core, thread);
        Ok(Self {
            history,
            thread_instructions,
            session_profile,
        })
    }
}

fn reusable(
    handles: &HashMap<String, (Handle, TurnShape)>,
    thread_id: &str,
    shape: &TurnShape,
) -> Option<Handle> {
    let (handle, started) = handles.get(thread_id)?;
    (handle.is_alive()
        && started.external_team == shape.external_team
        && started.hosted_session == shape.hosted_session
        && started
            .hosted_session
            .as_deref()
            .is_none_or(HostedSession::is_live)
        && (handle.is_busy() || started == shape))
        .then(|| handle.clone())
}

/// Which of a thread's sessions `unless_turn_live` counts as a live turn,
/// besides shutdown, which always counts: any session, or only one that is
/// running a turn, for a writer whose thread may keep an idle session.
#[derive(Clone, Copy)]
enum LiveSession {
    Any,
    Busy,
}

/// Owns every running agent session. A session is registered in `handles`
/// from `start` until `kill` or `finish_session`; whichever runs first
/// removes it.
pub struct Agent {
    /// Shared by setup and delivery-lock waiters; fixed at host startup.
    pub(crate) delivery_wait: Duration,
    /// Each thread's live session. The lock orders whether a thread has a
    /// turn that the next launch should resume:
    /// - `session` checks for shutdown and registers a session in one hold;
    /// - `shutdown` sets its flag and ends every session in one hold, so a
    ///   thread whose session it ended keeps its Running mark;
    /// - turns are admitted under it (`running_turns`);
    /// - `clear_stale_running` reads the flag and the sessions in one hold;
    /// - an ended session's cleanup (`finish_session`) reads the flag and
    ///   whether a newer session replaced it in one hold, and makes its last
    ///   check, for the flag or a session, and writes Disconnected in another;
    /// - a failed peer wake (`settle_failed_wake`) makes its last check, for
    ///   the flag or a session, and writes its error and Failed in one hold;
    /// - a dismissed question's settlement (`settle_dismissed`) makes its last
    ///   check, for the flag or a busy session, and writes Idle in one hold.
    ///
    /// Take it inside the store's lock, never the other way round: nothing
    /// that holds it takes the store's lock. Every status written because no
    /// turn is live is written through `unless_turn_live`, in one hold of it.
    handles: crate::store_lock::TimedMutex<HashMap<String, (Handle, TurnShape)>>,
    /// One gate per thread, held from a session's admission until it is
    /// registered, so a thread's slow start holds up only that thread.
    starts: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Each thread's executors that may still start a tool process: the
    /// newest session's, and any earlier one with a call still running.
    executors: Mutex<HashMap<String, Vec<Arc<river_pilot_harness::ops::LocalExecutor>>>>,
    /// Every thread that had an executor in this process: `shutdown` kills
    /// the processes its tools marked, those of finished calls included.
    tool_threads: Mutex<HashSet<String>>,
    /// Fences the processes host tools start (`workflow::ToolOwner`), as
    /// each executor fences its own.
    host_spawns: Arc<river_pilot_harness::ops::SpawnFence>,
    approvals: Mutex<ApprovalState>,
    /// Best-effort refcounted set of threads currently parked at the warp
    /// token budget gate, used only to exclude them from `keep_awake`.
    budget_parked: Mutex<HashMap<String, usize>>,
    deliveries: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    stops: Mutex<HashMap<String, oneshot::Sender<()>>>,
    /// Counts kills per thread. A delivery started before a kill must not
    /// start a session after it.
    kills: Mutex<HashMap<String, u64>>,
    /// Threads a Kill is still ending (`Cleanup`): no peer wake starts a
    /// turn on them, and a delivery waits (`cleaned`).
    cleanups: Mutex<HashMap<String, usize>>,
    /// Counts Stops per thread. A delivery scheduled before a Stop does not
    /// claim its message after it, and one waiting for workspace setup gives
    /// up when Stop arrives (`action::send`); either leaves the message
    /// queued.
    stop_epochs: Mutex<HashMap<String, u64>>,
    /// How many turns the gate (`admit_turn`) has admitted on each thread,
    /// raised under the store's lock: a reservation reads it as it reserves,
    /// so its refusal can tell whether any turn started on the thread since.
    admissions: Mutex<HashMap<String, u64>>,
    /// Set by `shutdown`: the process is exiting, so no session starts and
    /// an ending session records nothing. The next launch recovers every
    /// turn this cut short.
    shutting_down: AtomicBool,
    /// Sessions that ended or released their history since start, each
    /// freeing that history's memory (`process::start` trims after one).
    histories_freed: AtomicU64,
    /// The `drain`s held on this daemon, each by one upgrade that will
    /// restart it between turns; while any is held, new turns wait in their
    /// threads' queues (`admit_after_drains`, `hold_or_admit`).
    draining: Mutex<usize>,
    /// Threads whose peer wake a drain held (`hold_or_admit`): their events
    /// stay pending until the drain's end wakes them (`Drain`), or the
    /// restart's startup does (`sleep::start_held`).
    held: Mutex<BTreeSet<String>>,
    /// Notified when the last drain ends and when the process starts
    /// shutting down: deliveries a drain held wait on it (`admit_after_drains`).
    drains_ended: tokio::sync::Notify,
    /// Notified once when `shutdown` starts so background relays exit
    /// immediately without polling `shutting_down()`.
    shutdown_notify: tokio::sync::Notify,
    /// Threads whose turn `session` admitted and has not yet handed to the
    /// session's loop, which counts it from then on (`Handle::pending`): with
    /// them, `running_turns` sees a turn from its admission, so a drain read
    /// just after cannot miss it.
    /// Each admission counts once, so overlapping ones for one thread hold
    /// until the last is handed over.
    admitted: Mutex<HashMap<String, usize>>,
    /// The last error a peer wake whose session could not start recorded on
    /// each thread (`settle_failed_wake`): a repeat of it while the thread
    /// is still Failed records nothing more. Forgotten once the thread's
    /// session starts or the thread is deleted, so it holds only threads
    /// whose last wake failed.
    wake_failures: Mutex<HashMap<String, String>>,
    /// Highest session ID replaced by a newer session for each thread (or
    /// removed by `RefusedExternal`): any delayed or buffered event from a
    /// session at or below this watermark is dropped without moving `kills`
    /// (so `start_admitted` and `queue::deliver` never mistake a routine
    /// session replacement for a user Kill). Session IDs are strictly
    /// increasing per thread (`start_gate` + `handles` lock), so the watermark
    /// is monotonic and permanent — a finished forwarder never clears it.
    fenced_through: Mutex<HashMap<String, u64>>,
    /// Threads a failed peer wake left to the holder of their delivery lock
    /// (`FailedWake::Yielded`), each with one task waiting for the lock to
    /// wake the thread again.
    yielded: Mutex<HashSet<String>>,
    /// Notified whenever an admission ends (`handed_over`), so a yielded
    /// retry that found a turn admitted rechecks once it has gone.
    admissions_ended: tokio::sync::Notify,
    /// Latest live-emitted `running` items not yet checkpointed to SQLite,
    /// shared with `Store` (writer + readers) via `State::new`.
    pub(crate) live_running: crate::store::LiveRunningItems,
}

/// Result of passing through the single turn-admission gate (`Agent::admit_turn`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnAdmission {
    Admitted,
    Held,
    RefusedExternal,
}

/// A thread's Stop and Kill counts, read together before a delivery reserves
/// the delivery lock or is scheduled, so a Stop or Kill after that point
/// applies to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Epochs {
    pub stops: u64,
    pub kills: u64,
}

impl Epochs {
    /// The counts of a thread the caller is creating: before it exists no
    /// Stop or Kill can reach it, so one at any point after it appears,
    /// announced or not, applies to what the caller then delivers.
    pub const NEW: Epochs = Epochs { stops: 0, kills: 0 };
}

/// A Kill's cleanup of one thread, from `Agent::cleanup` until dropped.
pub(crate) struct Cleanup<'a> {
    agent: &'a Agent,
    thread_id: String,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let mut cleanups = self.agent.cleanups.lock();
        if let Some(count) = cleanups.get_mut(&self.thread_id) {
            *count -= 1;
            if *count == 0 {
                cleanups.remove(&self.thread_id);
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once in `Agent::wake_peer`, after it admits the wake and before
    /// it starts the session.
    pub(crate) static AFTER_PEER_ADMISSION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `Agent::wake_peer`, after the session is up and before
    /// the wake marks the thread running.
    pub(crate) static AFTER_PEER_SESSION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `Agent::wake_peer`, after its session failed to start
    /// and before the wake settles the thread.
    pub(crate) static BEFORE_WAKE_SETTLES: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `Agent::settle_failed_wake`, after the wake's error is
    /// published and before its Failed is.
    pub(crate) static AFTER_WAKE_ERROR_PUBLISHED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `Agent::end_unstopped`, after its store-locked step and
    /// before it kills the session.
    pub(crate) static BEFORE_UNSTOPPED_KILL: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `Agent::session`, holding `handles`, after it checks the
    /// kill epoch and before it starts a session.
    pub(crate) static AFTER_SESSION_ADMISSION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `Agent::session`, before it reads the thread's history.
    pub(crate) static BEFORE_SESSION_HISTORY: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

pub struct Turn {
    pub id: String,
    pub prompt: String,
    pub skills: Vec<Skill>,
    pub attachments: Vec<Attachment>,
    pub fold_if_silent: bool,
}

impl Default for Agent {
    fn default() -> Self {
        Self::with_delivery_wait(crate::config::WorktreeTimeout::default().setup_wait())
    }
}

impl Agent {
    pub(crate) fn with_delivery_wait(delivery_wait: Duration) -> Self {
        Self {
            delivery_wait,
            handles: crate::store_lock::TimedMutex::new(HashMap::new()),
            starts: Mutex::new(HashMap::new()),
            executors: Mutex::new(HashMap::new()),
            tool_threads: Mutex::new(HashSet::new()),
            host_spawns: Arc::default(),
            approvals: Mutex::new(ApprovalState::default()),
            budget_parked: Mutex::new(HashMap::new()),
            deliveries: Mutex::new(HashMap::new()),
            stops: Mutex::new(HashMap::new()),
            kills: Mutex::new(HashMap::new()),
            cleanups: Mutex::new(HashMap::new()),
            stop_epochs: Mutex::new(HashMap::new()),
            admissions: Mutex::new(HashMap::new()),
            shutting_down: AtomicBool::new(false),
            histories_freed: AtomicU64::new(0),
            draining: Mutex::new(0),
            held: Mutex::default(),
            drains_ended: tokio::sync::Notify::new(),
            shutdown_notify: tokio::sync::Notify::new(),
            admitted: Mutex::default(),
            wake_failures: Mutex::default(),
            fenced_through: Mutex::default(),
            yielded: Mutex::default(),
            admissions_ended: tokio::sync::Notify::new(),
            live_running: crate::store::LiveRunningItems::default(),
        }
    }
}

/// Returned when an external team turn is refused after admission because its hosted session ended.
#[derive(Debug)]
pub(crate) struct ExternalTurnRefused;
impl std::fmt::Display for ExternalTurnRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("External team turn refused after session ended")
    }
}
impl std::error::Error for ExternalTurnRefused {}

fn refuse_external_turn(
    store: &mut crate::store::Store,
    thread_id: &str,
    request_id: Option<&str>,
) -> Result<anyhow::Error> {
    let active = store.active_external_team_requests(thread_id)?;
    for rid in request_id
        .into_iter()
        .chain(active.iter().map(|m| m.id.as_str()))
    {
        let _ = store.cancel_external_team_request_by_id(thread_id, rid)?;
    }
    Ok(ExternalTurnRefused.into())
}

impl Agent {
    /// Hands a claimed queued message to the thread's session. The queued row
    /// stays `sending` until the loop records the message; if the session
    /// ends first, `finish_session` releases it back to the queue.
    /// Hands `turn` to the thread's session. Returns false, starting
    /// nothing, when the thread was killed since kill epoch `epoch`.
    pub fn send(
        self: &Arc<Self>,
        core: &Core,
        thread: &Thread,
        turn: Turn,
        epoch: u64,
    ) -> Result<bool> {
        #[cfg(test)]
        gate_hook::run(&thread.id, "send-session");
        let Some((handle, is_external)) =
            self.session_for(core, thread, Some(epoch), Some(&turn.id))?
        else {
            return Ok(false);
        };
        let _admitted = Admitted(self, &thread.id);
        #[cfg(test)]
        crate::team_sharing::rpcs::test_hook("after_session_for", &thread.id);
        if is_external
            && self
                .handles
                .lock()
                .get(&thread.id)
                .is_some_and(|(_, s)| s.hosted_session.as_deref().is_some_and(|hs| !hs.is_live()))
        {
            return Err(refuse_external_turn(
                &mut core.state.store.lock(),
                &thread.id,
                Some(&turn.id),
            )?);
        }
        let sent = handle.try_send(Input::User {
            id: Some(turn.id),
            text: turn.prompt,
            attachments: if is_external {
                Vec::new()
            } else {
                turn.attachments
                    .into_iter()
                    .map(|a| river_pilot_harness::Attachment {
                        path: PathBuf::from(a.path),
                        name: a.name,
                        media_type: a.media_type,
                    })
                    .collect()
            },
            skills: if is_external {
                Vec::new()
            } else {
                turn.skills
                    .into_iter()
                    .map(|s| river_pilot_harness::Skill {
                        name: s.name,
                        path: s.path,
                        description: s.description,
                    })
                    .collect()
            },
            fold_if_silent: turn.fold_if_silent,
        });
        sent.context("Handing the message to the agent")?;
        Ok(true)
    }

    /// The thread's live session, or a new one. A session started with a
    /// different model or workspace is replaced once it is idle. A start
    /// holds the thread's gate in `starts` from lookup to registration, so
    /// concurrent callers share one session, and reads the store without
    /// holding `handles`, so other threads' sessions never wait for it.
    /// `None` when the thread was killed since kill epoch `epoch`: a kill
    /// moves the epoch (`fence`) before it removes the handle under
    /// `handles`, so a session registered first is killed, and one
    /// registered later sees the kill.
    pub(crate) fn session(
        self: &Arc<Self>,
        core: &Core,
        thread: &Thread,
        epoch: Option<u64>,
    ) -> Result<Option<Handle>> {
        Ok(self
            .session_for(core, thread, epoch, None)?
            .map(|(handle, _)| handle))
    }

    pub(crate) fn session_for(
        self: &Arc<Self>,
        core: &Core,
        thread: &Thread,
        epoch: Option<u64>,
        request_id: Option<&str>,
    ) -> Result<Option<(Handle, bool)>> {
        let (external_team, hosted_session) = {
            let mut store = core.state.store.lock();
            let cur = store.thread(&thread.id)?;
            store.require_lease(&cur)?;
            let ext = match request_id {
                Some(rid) => store.external_team_caller_for_request(&thread.id, rid)?,
                None if store.is_running_external_team_turn(&thread.id)? => {
                    carried_hosted_prev_req(&store, &thread.id)?.and_then(|r| {
                        store
                            .external_team_caller_for_request(&thread.id, &r)
                            .ok()
                            .flatten()
                    })
                }
                None => None,
            };
            let hosted = match ext.as_ref() {
                Some(m) if m.outcome.as_deref() == Some("canceled") => Err(()),
                Some(m) if m.caller.email.is_some() || m.caller.verified_org => {
                    resolve_hosted_session_for_turn(core, &store, m)
                }
                _ => Ok(None),
            }
            .or_else(|()| Err(refuse_external_turn(&mut store, &thread.id, request_id)?))?;
            (ext.is_some(), hosted)
        };
        let config = core.state.config.lock().clone();
        let memory = if thread.published.is_some() || external_team {
            crate::memory::Participation::NONE
        } else {
            let store = core.state.store.lock();
            crate::memory::participation(
                &config.memory,
                thread,
                store.forked_from_published(thread),
                store.memory_choice(&thread.id)?,
            )
        };
        let shape = TurnShape::of(thread, &config).with_catalog(&config, &core.state.catalog);
        let account_search = crate::account_search::offered(core, &shape.model);
        let mut shape = shape
            .with_search(search_offer(
                &config.web_search_mode,
                core.state.web_search.configured(),
                account_search,
            ))
            .with_memory(memory)
            .with_external_team(external_team);
        shape.hosted_session = hosted_session;
        let gate = self.start_gate(&thread.id);
        let _starting = gate.lock();
        let replaced_external = {
            let mut handles = self.handles.lock();
            if epoch.is_some_and(|epoch| self.kill_epoch(&thread.id) != epoch) {
                return Ok(None);
            }
            if self.shutting_down() {
                bail!("River Pilot is shutting down; the next launch resumes this thread");
            }
            if let Some(handle) = reusable(&handles, &thread.id, &shape) {
                self.admit(&thread.id);
                return Ok(Some((handle, shape.external_team)));
            }
            if let Some((previous, previous_shape)) = handles.remove(&thread.id) {
                // Fence delayed/buffered events from the replaced session by
                // monotonic per-thread session watermark (WITHOUT bumping
                // `kill_epoch`, so routine model/workspace replacements never
                // drop peer wakes or steers).
                self.fence_session(&thread.id, previous.session());
                previous.kill();
                previous_shape.external_team && !shape.external_team
            } else {
                false
            }
        };
        if replaced_external || (request_id.is_some() && !external_team) {
            // An owner request is taking over the thread (whether replacing a
            // live external handle OR starting after restart with no cached
            // handle): cancel any persisted active external requests and clear
            // any stale external `request_id` pointer BEFORE loading owner
            // context so owner replies never settle an external request.
            let mut store = core.state.store.lock();
            let was_paused = store.thread(&thread.id)?.queue_paused;
            let active_ext = store.active_external_team_requests(&thread.id)?;
            if !active_ext.is_empty() {
                let mut canceled_ids: Vec<String> = Vec::with_capacity(active_ext.len());
                for meta in active_ext {
                    let _ = store.cancel_external_team_request_by_id(&thread.id, &meta.id)?;
                    canceled_ids.push(meta.id);
                }
                let mut current = store.thread(&thread.id)?;
                let mut changed = false;
                if current
                    .request_id
                    .as_deref()
                    .is_some_and(|rid| canceled_ids.iter().any(|c| c == rid))
                {
                    current.request_id = None;
                    changed = true;
                }
                if !was_paused && current.queue_paused {
                    current.queue_paused = false;
                    changed = true;
                }
                if changed {
                    store.save_thread(&current)?;
                }
            }
        }
        let stored = Stored::read(core, thread, shape.external_team)?;
        #[cfg(test)]
        gate_hook::run(&thread.id, "session-register");
        let mut handles = self.handles.lock();
        let current = self.kill_epoch(&thread.id);
        if epoch.is_some_and(|epoch| current != epoch) {
            return Ok(None);
        }
        #[cfg(test)]
        AFTER_SESSION_ADMISSION.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        if self.shutting_down() {
            bail!("River Pilot is shutting down; the next launch resumes this thread");
        }
        if shape
            .hosted_session
            .as_deref()
            .is_some_and(|s| !s.is_live())
        {
            drop(handles);
            return Err(refuse_external_turn(
                &mut core.state.store.lock(),
                &thread.id,
                request_id,
            )?);
        }
        let handle = self.start(core, thread, current, &config, &shape, stored)?;
        let is_external = shape.external_team;
        handles.insert(thread.id.clone(), (handle.clone(), shape));
        // The thread's session started: no failure of a wake's stands.
        self.wake_failures.lock().remove(&thread.id);
        self.admit(&thread.id);
        Ok(Some((handle, is_external)))
    }

    fn start_gate(&self, thread_id: &str) -> Arc<Mutex<()>> {
        self.starts
            .lock()
            .entry(thread_id.to_owned())
            .or_default()
            .clone()
    }

    /// Ends the thread's cached session, so the next turn starts one from the
    /// stored history. Call with the delivery lock held when the history was
    /// replaced underneath it. Waits for a start under way, which may have
    /// read the history before it was replaced.
    pub fn drop_session(&self, thread_id: &str) {
        let gate = self.start_gate(thread_id);
        let _starting = gate.lock();
        if let Some((handle, _)) = self.handles.lock().remove(thread_id) {
            handle.kill();
        }
    }

    /// Forgets the failed wake recorded for a thread being deleted; called
    /// in the store-lock hold that marks it deleted (`settle_failed_wake`
    /// records one only under that lock, for a thread not deleted).
    pub(crate) fn forget_wake_failure(&self, thread_id: &str) {
        self.wake_failures.lock().remove(thread_id);
    }

    #[cfg(test)]
    pub(crate) fn wake_failure(&self, thread_id: &str) -> Option<String> {
        self.wake_failures.lock().get(thread_id).cloned()
    }

    /// How many sessions ended or released their history since start.
    pub fn histories_freed(&self) -> u64 {
        self.histories_freed.load(Ordering::SeqCst)
    }

    /// True while the thread's live session is in a turn.
    pub fn is_busy(&self, thread_id: &str) -> bool {
        self.handles
            .lock()
            .get(thread_id)
            .is_some_and(|(handle, _)| handle.is_alive() && handle.is_busy())
    }

    #[cfg(test)]
    pub(crate) fn has_session(&self, thread_id: &str) -> bool {
        self.handles.lock().contains_key(thread_id)
    }

    pub fn try_lock_delivery(&self, thread_id: &str) -> Option<OwnedMutexGuard<()>> {
        self.deliveries
            .lock()
            .entry(thread_id.to_owned())
            .or_default()
            .clone()
            .try_lock_owned()
            .ok()
    }

    pub async fn lock_delivery(&self, thread_id: &str) -> Result<OwnedMutexGuard<()>> {
        let gate = self
            .deliveries
            .lock()
            .entry(thread_id.to_owned())
            .or_default()
            .clone();
        timeout(self.delivery_wait, gate.lock_owned())
            .await
            .context("Timed out waiting for message delivery to finish")
    }

    fn acknowledge_stop(&self, thread_id: &str) {
        if let Some(send) = self.stops.lock().remove(thread_id) {
            let _ = send.send(());
        }
    }

    pub fn wake_recipients(self: &Arc<Self>, core: &Core, sender: &str) -> Result<()> {
        let state = &core.state;
        let recipients = crate::store::rows(
            &state.store.lock().conn,
            "SELECT DISTINCT json_quote(recipient) FROM peer_inbox WHERE consumed=0 AND json_extract(body,'$.from')=?1",
            [sender],
        )?;
        for recipient in recipients {
            let id = recipient
                .as_str()
                .context("Peer recipient is not a thread ID")?;
            let events = crate::store::rows(
                &state.store.lock().conn,
                "SELECT body FROM peer_inbox WHERE recipient=?1 AND consumed=0 AND json_extract(body,'$.from')=?2 ORDER BY seq",
                rusqlite::params![id, sender],
            )?
            .into_iter()
            .map(serde_json::from_value)
            .collect::<std::result::Result<Vec<_>, _>>()?;
            crate::delegation::emit_peers(core, id, &events);
            self.wake_peer(core, id)?;
        }
        Ok(())
    }

    /// Starts or wakes the thread's turn for its pending peer events and
    /// answers. Admitted under the store lock, where a kill takes the thread:
    /// a wake admitted before a kill starts no session after it, and one
    /// that arrives while a kill cleans up waits for the cleanup to end and
    /// tries again.
    pub fn wake_peer(self: &Arc<Self>, core: &Core, id: &str) -> Result<()> {
        // A drain holds a wake that would start a turn: its events stay
        // pending until the drain's end or the restart.
        let Some(_admission) = self.hold_or_admit(id) else {
            return self.clear_stale_running(core, id).map(drop);
        };
        self.wake_admitted(core, id)
    }

    /// The retry of a failed wake that yielded to the holder of its thread's
    /// delivery lock (`wake_after_delivery`): `wake_peer`, saying which
    /// holder a held retry still waits on, if any.
    fn retry_yielded(self: &Arc<Self>, core: &Core, id: &str) -> Result<Holder> {
        let Some(_admission) = self.hold_or_admit(id) else {
            return self.clear_stale_running(core, id);
        };
        self.wake_admitted(core, id)?;
        Ok(Holder::None)
    }

    /// The one way to write a thread's status on the grounds that no turn of
    /// its own is live; every such writer goes through it:
    /// - a failed wake's Failed (`settle_failed_wake`);
    /// - a held wake's stale mark cleared to Idle (`clear_stale_running`);
    /// - an ended session's Disconnected (`finish_session`);
    /// - a dismissed question's Idle (`settle_dismissed`);
    /// - a refused/held reserved delivery's Running unwound to Idle
    ///   (`unwind_reserved_running`).
    ///
    /// The caller holds the thread's delivery lock (`_delivery`), so no Send
    /// is starting a session, and passes the store's lock it held for its own
    /// checks. This takes the handles lock inside it, the lock a session's
    /// registration and shutdown also hold (see `handles`), and writes
    /// nothing, returning `None`, if shutdown has begun or the thread has a
    /// session that `live` counts: either is a turn, one the next launch
    /// resumes or one of its own. Otherwise it runs `write` in that hold, then
    /// releases both locks before it returns, so the caller publishes what was
    /// written, or reports a failure, after them.
    fn unless_turn_live<'s, T>(
        &self,
        mut store: crate::store_lock::StoreGuard<'s>,
        _delivery: &OwnedMutexGuard<()>,
        id: &str,
        live: LiveSession,
        write: impl FnOnce(&mut crate::store_lock::StoreGuard<'s>) -> Result<T>,
    ) -> Result<Option<T>> {
        let handles = self.handles.lock();
        let session = handles.get(id).is_some_and(|(handle, _)| match live {
            LiveSession::Any => true,
            LiveSession::Busy => handle.is_alive() && handle.is_busy(),
        });
        if self.shutting_down() || session {
            return Ok(None);
        }
        let written = write(&mut store);
        drop(handles);
        drop(store);
        written.map(Some)
    }

    /// A dismissed question's settlement: a Waiting thread with no question
    /// left becomes Idle, unless a turn of its own is live. A busy session
    /// will settle the thread as its turn ends, and shutdown ends a session
    /// but keeps its thread's mark, so the next launch finds that turn
    /// interrupted and resumes it: dismissing an older question must not
    /// erase it. An idle session is no turn: the question was the turn's end.
    /// The caller holds the thread's delivery lock (`delivery`), so no Send
    /// starts a session meanwhile.
    pub(crate) fn settle_dismissed(
        &self,
        core: &Core,
        id: &str,
        delivery: &OwnedMutexGuard<()>,
    ) -> Result<()> {
        let store = core.state.store.lock();
        if store.thread(id)?.status != Status::Waiting || store.pending_question(id)?.is_some() {
            return Ok(());
        }
        #[cfg(test)]
        gate_hook::run(id, "dismiss-settle");
        let written = self.unless_turn_live(store, delivery, id, LiveSession::Busy, |store| {
            if self.awaits_turn_approval(id) || self.holds_turn_approval(id) {
                return Ok(None);
            }
            record_locked(
                core,
                store,
                id,
                true,
                |_| true,
                Prepared::new(
                    id,
                    RuntimeEvent::Status {
                        status: Status::Idle,
                        turn: false,
                        failed_on: None,
                    },
                ),
            )
        });
        match written {
            Ok(written) => {
                if let Some(recorded) = written.flatten() {
                    publish_recorded(core, id, recorded);
                }
            }
            Err(error) if error.is::<crate::store::Deleted>() => {
                debug!(thread_id = %id, "dropping activity for a deleted thread");
            }
            Err(error) => {
                crate::errors::internal(core, Some(id), "Recording agent activity failed", &error);
            }
        }
        Ok(())
    }

    /// Unwinds a reservation's `Status::Running` mark back to `Status::Idle`
    /// when a reserved delivery was refused or held without a Stop (`stop_epoch`
    /// unchanged) and no turn was admitted (`admissions == reserved_at`).
    ///
    /// Unlike `emit_unless_stopped`, this runs even when `queue_paused` was set
    /// by the refusal itself (for example, revoking an external turn on a
    /// persistent thread sets `queue_paused = true`). Uses `LiveSession::Busy`
    /// so a cached idle session from an earlier finished turn does not block
    /// the unwind while active turns and shutdown stay protected, and updates
    /// only the thread's shown state (like `clear_stale_running`) rather than
    /// recording a full `Status::Idle` turn-end event so unrelated open
    /// requests from other callers are never spuriously settled.
    pub(crate) fn unwind_reserved_running(
        &self,
        core: &Core,
        id: &str,
        stops: u64,
        reserved_at: u64,
        delivery: &OwnedMutexGuard<()>,
    ) -> Result<()> {
        let unwound = {
            let store = core.state.store.lock();
            let Some(mut thread) = store.find_thread(id)? else {
                return Ok(());
            };
            if self.stop_epoch(id) != stops
                || self.admissions(id) != reserved_at
                || thread.status != Status::Running
            {
                return Ok(());
            }
            self.unless_turn_live(store, delivery, id, LiveSession::Busy, |store| {
                thread.status = if !thread.queue_paused && store.unresolved_work(id)? {
                    Status::Delegating
                } else {
                    Status::Idle
                };
                thread.active_turn = false;
                thread.compacting = false;
                thread.running_tools.clear();
                thread.waiting_on_tools = false;
                store.arm_tick(&mut thread)?;
                store.atomically("unwind_reserved_running", |store| {
                    store.save_thread(&thread)?;
                    store.sync_flag_schema_version()
                })?;
                Ok(thread)
            })?
        };
        if let Some(thread) = unwound {
            let _ = crate::warps::emit_threads(core, std::slice::from_ref(&thread));
            let _ = core.emit(
                "river-pilot-event",
                json!({"threadId": id, "kind": "status", "status": thread.status}),
            );
        }
        Ok(())
    }

    /// For a wake a drain holds: held work carries no Running mark, as a
    /// thread is Running only once its session exists. A stale mark (Running
    /// with no session, no admission in flight and no delivery holding the
    /// lock, as a failed start can leave when another held the lock) becomes
    /// Idle, so heal does not wait on a turn that does not exist. Only the
    /// shown state changes: no turn ended, so this records no Idle status,
    /// which would complete the thread's requests and tell its watchers it
    /// replied; its caller's request stays open for the turn the drain's end
    /// starts. The drain's end wakes the thread like any held wake; its
    /// events stay pending until then.
    fn clear_stale_running(&self, core: &Core, id: &str) -> Result<Holder> {
        let thread = {
            let store = core.state.store.lock();
            let mut thread = store.thread(id)?;
            if thread.status != Status::Running || !store.owns(&thread) {
                return Ok(Holder::None);
            }
            // A session is the mark's turn, and so is one shutdown ended:
            // shutdown kills every session but keeps its thread Running, so
            // the next launch finds that turn interrupted and resumes it.
            // `shutdown` sets its flag in the hold of the handles lock that
            // empties them, so reading both in one hold of it tells a session
            // shutdown ended from none at all.
            {
                let handles = self.handles.lock();
                if self.shutting_down() || handles.contains_key(id) {
                    return Ok(Holder::None);
                }
            }
            #[cfg(test)]
            gate_hook::run(id, "clear-delivery");
            // A turn admitted, or a delivery holding the lock, may yet start
            // a turn and take the mark; one that ends without leaves it to
            // be cleared once it has gone (`wake_after_delivery`).
            if self.admitted.lock().get(id).is_some_and(|count| *count > 0) {
                return Ok(Holder::Admission);
            }
            let Some(_delivery) = self.try_lock_delivery(id) else {
                return Ok(Holder::Delivery);
            };
            // Checked again with the clear, in one hold (`unless_turn_live`):
            // a session needs no store lock to start, so one may have started
            // since the check above, a Send's under the delivery lock this now
            // holds, which its delivery released only once shutdown began.
            let cleared =
                self.unless_turn_live(store, &_delivery, id, LiveSession::Any, |store| {
                    thread.status = Status::Idle;
                    store.save_thread(&thread)?;
                    Ok(thread)
                })?;
            let Some(thread) = cleared else {
                return Ok(Holder::None);
            };
            thread
        };
        crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
        Ok(Holder::None)
    }

    /// `wake_peer`, once a drain has admitted it. A wake whose failure went
    /// stale (`FailedWake::Changed`) starts again here, under the same
    /// admission: a drain begun meanwhile waits for it, as for any wake
    /// admitted before it, rather than holding it back while a stale Running
    /// mark stands with no session.
    fn wake_admitted(self: &Arc<Self>, core: &Core, id: &str) -> Result<()> {
        // A start whose failure went stale (`FailedWake::Changed`) starts
        // again with the thread as it is now, for as long as what it reads
        // keeps changing while it fails.
        while self.start_admitted(core, id)? == Started::Again {}
        Ok(())
    }

    /// One start of `wake_admitted`'s: `Started::Again` when it failed and
    /// what it read of the thread changed meanwhile.
    fn start_admitted(self: &Arc<Self>, core: &Core, id: &str) -> Result<Started> {
        let state = &core.state;
        #[cfg(test)]
        gate_hook::run(id, "wake");
        let team_cfg = state.config.lock().team_sharing;
        let (thread, epoch, admitted, admitted_at) = {
            let mut store = state.store.lock();
            if self.cleanups.lock().contains_key(id) {
                let (agent, core, id) = (self.clone(), core.clone(), id.to_owned());
                core.runtime().spawn(async move {
                    agent.cleaned(&id).await;
                    if let Err(error) = agent.wake_peer(&core, &id) {
                        crate::errors::internal(
                            &core,
                            Some(&id),
                            "Waking the thread after a kill's cleanup",
                            &error,
                        );
                    }
                });
                return Ok(Started::Done);
            }
            if crate::worktree_cleanup::dormant_with_mail(&store, id)? {
                drop(store);
                // Its worktree comes back first; the setup's completion
                // wakes the thread again.
                return crate::workflow::retry_failed_setup(core, id).map(|()| Started::Done);
            }
            let Some(thread) = decide_peer_wake(&store, id)? else {
                return Ok(Started::Done);
            };
            let epoch = self.kill_epoch(id);
            // The single lowest-level gate every turn passes: checks Stop/Kill
            // epochs, queue pause, AND live external-team authorization, and is
            // the sole site that counts admissions.
            let admitted = self.epochs(id);
            match self.admit_turn(core, &team_cfg, &mut store, id, None, admitted)? {
                TurnAdmission::Admitted => (thread, epoch, admitted, self.admissions(id)),
                TurnAdmission::Held => return Ok(Started::Done),
                TurnAdmission::RefusedExternal => {
                    let updated = store.thread(id)?;
                    let canceled_request_id = updated.request_id.clone();
                    drop(store);
                    let _ = crate::warps::emit_thread(core, &updated);
                    // Only terminate an in-flight external handle bound to the
                    // rejected external turn; never spawn an un-scoped stop
                    // that could race with and pause a replacement owner turn.
                    let killed_external = {
                        let mut handles = self.handles.lock();
                        if handles
                            .get(id)
                            .is_some_and(|(_, shape)| shape.external_team)
                        {
                            if let Some((handle, _)) = handles.remove(id) {
                                self.fence_session(id, handle.session());
                                Some(handle)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(handle) = killed_external {
                        handle.kill();
                        // Because fencing drops `finish_session`'s Disconnected
                        // event, settle the killed external turn back to Idle
                        // in a single store -> handles check guarded by
                        // `canceled_request_id`, resolve pending approvals, and
                        // advance the queue so queued owner messages proceed
                        // automatically without touching any concurrent owner
                        // takeover.
                        let settled = {
                            let mut store = state.store.lock();
                            let replaced =
                                self.handles.lock().contains_key(id) || self.shutting_down();
                            if !replaced {
                                let current = store.thread(id)?;
                                if current.status.busy()
                                    && current.request_id == canceled_request_id
                                {
                                    self.resolve_all(id, false);
                                    store.event(&json!({
                                        "kind": "status",
                                        "threadId": id,
                                        "status": "idle"
                                    }))?;
                                    Some(store.thread(id)?)
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        };
                        if let Some(thread) = settled {
                            let _ = crate::warps::emit_thread(core, &thread);
                            if self.kill_epoch(id) == epoch {
                                drop(crate::queue::advance(
                                    core,
                                    id,
                                    None,
                                    crate::queue::Delivery::Queue,
                                    admitted,
                                ));
                            }
                        }
                    }
                    return Ok(Started::Done);
                }
            }
        };
        #[cfg(test)]
        AFTER_PEER_ADMISSION.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        // The wake has written nothing yet: its thread is marked Running
        // only once a session exists, so a start that fails leaves no turn
        // that never ran (`settle_failed_wake`).
        let handle = match self.session(core, &thread, Some(epoch)) {
            Ok(Some(handle)) => handle,
            Ok(None) => return Ok(Started::Done),
            Err(ref error) if error.is::<ExternalTurnRefused>() => {
                let updated = core.state.store.lock().thread(id).ok();
                if let Some(updated) = updated {
                    let _ = crate::warps::emit_thread(core, &updated);
                }
                return Ok(Started::Done);
            }
            Err(error) => {
                #[cfg(test)]
                BEFORE_WAKE_SETTLES.with(|hook| {
                    if let Some(hook) = hook.borrow_mut().take() {
                        hook();
                    }
                });
                match self.settle_failed_wake(
                    core,
                    &thread,
                    epoch,
                    admitted,
                    admitted_at,
                    &error,
                )? {
                    // What the start read of the thread changed while it
                    // failed: the failure is stale, so the wake starts again
                    // with the thread as it is now (`settle_failed_wake`).
                    FailedWake::Changed => return Ok(Started::Again),
                    FailedWake::Yielded => self.wake_after_delivery(core, id),
                    FailedWake::Settled | FailedWake::Left => {}
                }
                return Err(error);
            }
        };
        let _admitted = Admitted(self, id);
        #[cfg(test)]
        AFTER_PEER_SESSION.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        // The mark, in one hold of the store's lock: only while no Stop or
        // Kill has come since the admission, and only on a thread no other
        // turn has made busy meanwhile (its events then go into that turn).
        // The thread stayed Idle while its session started, so what decided
        // the wake may have changed meanwhile without moving an epoch: the
        // thread retired, or stopped taking input, or a workspace setup
        // began (a rebind, a worktree parked). The wake decides again here
        // (`decide_peer_wake`); when it would not wake now, it marks nothing
        // and starts nothing, and the events stay pending.
        {
            let store = state.store.lock();
            if decide_peer_wake(&store, id)?.is_none() {
                return Ok(Started::Done);
            }
            if self.stop_epoch(id) == admitted.stops && self.kill_epoch(id) == epoch {
                mark_peer_wake(&store, id)?;
            }
        }
        if !handle.is_busy() {
            // Running only while no Stop has come since the wake's
            // admission: one since settles the thread, and this must not mark
            // it Running again.
            SESSION.sync_scope((id.to_owned(), epoch, None), || {
                emit_unless_stopped(
                    core,
                    id,
                    admitted.stops,
                    RuntimeEvent::Status {
                        status: Status::Running,
                        turn: true,
                        failed_on: None,
                    },
                );
            });
        }
        if self.kill_epoch(id) != epoch {
            return Ok(Started::Done);
        }
        handle.wake_peer().map(|()| Started::Done)
    }

    /// A peer wake whose session could not start. It wrote nothing, so there
    /// is nothing to undo; what it leaves depends on why:
    /// - River Pilot shutting down: nothing. The events wait, and the next launch
    ///   starts them (`sleep::start_held`).
    /// - A Stop or Kill since its admission: nothing; that action settled
    ///   the thread.
    /// - A workspace setup begun since: nothing; a setup that succeeds wakes
    ///   the thread again, and one that fails waits for the user.
    /// - A change since to what the start read of the thread (its workspace,
    ///   model, effort, context window or remote host): nothing is settled,
    ///   as the failure is stale; `FailedWake::Changed` has the wake start
    ///   again with the thread as it is now. Not every such change wakes the
    ///   thread itself (a model change only saves it), and a stale Running
    ///   mark would otherwise stay. The start writes none of these, so only
    ///   another change during the next start starts it again.
    /// - Anything else: the thread is Failed, with the error in its
    ///   transcript, as after a Send whose session cannot start, so the
    ///   window shows it, heal counts no turn, and a persistent thread's
    ///   tick tries again. Only where no other turn holds the thread: no
    ///   turn admitted since this one, no session, no delivery holding its
    ///   lock, and a status that is not another's (Delegating, Waiting,
    ///   Disconnected keep theirs). A Running thread with none of those is
    ///   a stale mark, not a turn. The events stay pending.
    ///
    /// The same error again while the thread is still Failed records
    /// nothing: the wake its own report makes fails the same way.
    fn settle_failed_wake(
        &self,
        core: &Core,
        started: &Thread,
        epoch: u64,
        admitted: Epochs,
        admitted_at: u64,
        error: &anyhow::Error,
    ) -> Result<FailedWake> {
        if self.shutting_down() {
            return Ok(FailedWake::Left);
        }
        let id = started.id.as_str();
        #[cfg(test)]
        gate_hook::run(id, "settle");
        let text = format!("{error:#}");
        let store = core.state.store.lock();
        // A session is a turn, and so is one shutdown ended: shutdown kills
        // every session but keeps its thread Running for the next launch to
        // resume. `shutdown` sets its flag in the hold of the handles lock
        // that empties them, so reading both in one hold of it tells a
        // session shutdown ended from none at all; the check above alone
        // misses a shutdown that begins after it.
        let interrupted = {
            let handles = self.handles.lock();
            self.shutting_down() || handles.contains_key(id)
        };
        if self.stop_epoch(id) != admitted.stops
            || self.kill_epoch(id) != epoch
            || self.admissions(id) != admitted_at
            || interrupted
        {
            return Ok(FailedWake::Left);
        }
        #[cfg(test)]
        gate_hook::run(id, "settle-delivery");
        // Another holds the delivery lock: a turn about to start, which takes
        // the events, or something that ends without them (a queue delivery
        // with nothing to deliver, a session's end, a Stop). Which, this
        // cannot know, so it settles nothing and the thread is woken again
        // once the lock is released (`wake_after_delivery`).
        let Some(_delivery) = self.try_lock_delivery(id) else {
            return Ok(FailedWake::Yielded);
        };
        fn settles(status: Status) -> bool {
            matches!(
                status,
                Status::Idle | Status::Failed | Status::Killed | Status::Running
            )
        }
        // Checked again with the writes, in one hold (`unless_turn_live`): a
        // session needs no store lock to start, so one may have started since
        // the check above, a Send's under the delivery lock this now holds,
        // which its delivery released only once shutdown began. A session that
        // starts after this check registers only once Failed is written, as a
        // later turn.
        let recorded = self.unless_turn_live(store, &_delivery, id, LiveSession::Any, |store| {
            let thread = store.thread(id)?;
            // A thread deleted while its session started: nothing to settle,
            // and nothing recorded for it. This store lock is the one deletion
            // takes, and deletion forgets the thread's wake failure under it,
            // so the two cannot interleave and leave one behind.
            if thread.deleted {
                return Ok(Err(FailedWake::Left));
            }
            let status = thread.status;
            if !settles(status) {
                return Ok(Err(FailedWake::Left));
            }
            // A workspace setup begun while the session started (a rebind, a
            // worktree parked) has taken the thread over: one that succeeds
            // wakes the thread again, which a Failed thread would refuse, and
            // one that fails waits for the user's Retry, rebind or dismissal.
            // The wake settles nothing, and its events stay pending.
            if thread.setup.is_some() {
                return Ok(Err(FailedWake::Left));
            }
            // Any other change to what the start read of the thread makes
            // this failure stale. Not every such change wakes the thread (a
            // model change only saves it), so the wake starts again
            // (`wake_peer`).
            if start_inputs(&thread) != start_inputs(started) {
                return Ok(Err(FailedWake::Changed));
            }
            let repeated = {
                let mut failures = self.wake_failures.lock();
                let repeated =
                    status == Status::Failed && failures.get(id).is_some_and(|last| *last == text);
                failures.insert(id.to_owned(), text.clone());
                repeated
            };
            if repeated {
                return Ok(Err(FailedWake::Left));
            }
            // The error and Failed together, in this one hold of the store's
            // lock under the delivery lock: Failed settles the thread's active
            // requests and tells its watchers (`complete`, `watch_event`),
            // both reading its latest error, which is stored just before, and
            // no other wake, turn or action comes between the checks above and
            // the two. Both are published once the locks are released.
            let error = record_locked(
                core,
                store,
                id,
                false,
                |_| true,
                Prepared::new(
                    id,
                    RuntimeEvent::Item {
                        item: plain_item(
                            id,
                            format!("error-{}", uuid::Uuid::new_v4()),
                            ItemKind::Error,
                            text,
                            ItemState::Complete,
                        )
                        .into(),
                    },
                ),
            )?;
            let failed = record_locked(
                core,
                store,
                id,
                false,
                settles,
                Prepared::new(
                    id,
                    RuntimeEvent::Status {
                        status: Status::Failed,
                        turn: false,
                        failed_on: None,
                    },
                ),
            )?;
            Ok(Ok((error, failed)))
        })?;
        let (error, failed) = match recorded {
            None => return Ok(FailedWake::Left),
            Some(Err(outcome)) => return Ok(outcome),
            Some(Ok(recorded)) => recorded,
        };
        if let Some(error) = error {
            publish_recorded(core, id, error);
        }
        #[cfg(test)]
        AFTER_WAKE_ERROR_PUBLISHED.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        if let Some(failed) = failed {
            publish_recorded(core, id, failed);
        }
        Ok(FailedWake::Settled)
    }

    /// Wakes `id` again once the holder of its delivery lock releases it,
    /// for a failed peer wake that could not settle under that holder
    /// (`FailedWake::Yielded`). A holder that started a turn has taken the
    /// thread's events, so the wake finds nothing to do; one that ended
    /// without them (a queue delivery with nothing to deliver, a session's
    /// end) leaves them to this wake, which settles the thread if its start
    /// fails again. One such task per thread at a time.
    fn wake_after_delivery(self: &Arc<Self>, core: &Core, id: &str) {
        if !self.yielded.lock().insert(id.to_owned()) {
            return;
        }
        let (agent, core, id) = (self.clone(), core.clone(), id.to_owned());
        core.runtime().spawn(async move {
            // A retry a drain holds may find another holder that has come
            // since (a queue delivery with nothing to deliver, a turn
            // admitted): one that starts a turn takes the mark, and one that
            // ends without leaves it. So the retry stays armed until no
            // holder is left: it waits for that holder's lock, or for its
            // admission to end, and checks again.
            let mut holder = Holder::Delivery;
            let woken = loop {
                let ended = agent.admissions_ended.notified();
                tokio::pin!(ended);
                ended.as_mut().enable();
                if holder == Holder::Admission
                    && agent
                        .admitted
                        .lock()
                        .get(&id)
                        .is_some_and(|count| *count > 0)
                {
                    ended.await;
                    continue;
                }
                let released = agent.lock_delivery(&id).await.map(drop);
                agent.yielded.lock().remove(&id);
                #[cfg(test)]
                gate_hook::run(&id, "yield-released");
                match released.and_then(|()| agent.retry_yielded(&core, &id)) {
                    Ok(Holder::None) => break Ok(()),
                    // A newer yield has its own waiter.
                    Ok(_) if !agent.yielded.lock().insert(id.clone()) => break Ok(()),
                    Ok(next) => holder = next,
                    Err(error) => break Err(error),
                }
                #[cfg(test)]
                gate_hook::run(&id, "yielded-again");
            };
            if let Err(error) = woken {
                crate::errors::internal(
                    &core,
                    Some(&id),
                    "Waking the thread after its delivery",
                    &error,
                );
            }
            #[cfg(test)]
            gate_hook::run(&id, "yielded");
        });
    }

    /// Starts a session for `thread` stamped with kill epoch `epoch`, the
    /// one `session` validated, so a kill since then fences it.
    fn start(
        self: &Arc<Self>,
        core: &Core,
        thread: &Thread,
        epoch: u64,
        config: &crate::config::Config,
        shape: &TurnShape,
        stored: Stored,
    ) -> Result<Handle> {
        let model = shape.model.clone();
        config.validate_context_window(&model, thread.context_window)?;
        let window = shape.window;
        let published = thread.published.is_some();
        let memory_agent = crate::memory_agent::is_agent(thread);
        let mut routed_client = crate::providers::RoutedClient::new(core.clone())
            .with_window(window)
            .with_thread(thread.id.clone());
        if !memory_agent {
            routed_client = routed_client.with_thread_overflow();
        }
        let client: Arc<dyn ResponsesClient> = Arc::new(routed_client);
        let session_profile = stored.session_profile;
        let external_team = shape.external_team;
        let history = stored.history;
        let restricted = published
            || external_team
            || session_profile
                .as_ref()
                .is_some_and(|profile| profile.isolated || profile.read_only);
        let read_only = published
            || memory_agent
            || session_profile
                .as_ref()
                .is_some_and(|profile| profile.read_only);
        let search = &shape.search.for_session(restricted || memory_agent);
        let daily = config.daily && !restricted && !memory_agent;
        let rich_html_briefs = config.briefs.rich_html && !restricted && !memory_agent;
        let memory = if restricted {
            crate::memory::Participation::NONE
        } else {
            shape.memory
        };
        let code_mode = thread.code_mode && !external_team && !memory_agent && !published;
        let host_instructions = build_host_instructions_for_mode(
            session_profile
                .as_ref()
                .and_then(|profile| profile.host_instructions.clone()),
            restricted,
            memory_agent,
            daily,
            rich_html_briefs,
            memory,
            thread
                .forked_from
                .as_ref()
                .filter(|_| !restricted)
                .map(|source| (thread.id.as_str(), source.thread_id.as_str())),
            code_mode,
        );
        let mut budget = compaction_budget(thread, window, config);
        // A provider can advertise a window smaller than the configured
        // output reserve. Don't compact on every turn before the first token.
        if window != config.window(&model, 0)
            && thread.context_window.is_none()
            && thread.window == 0
            && budget.trigger() == 0
        {
            budget.reserved_output_tokens = 0;
        }
        // Validate the confined workspace root BEFORE workspace discovery or
        // model startup so an unsafe root (such as `$HOME` or `/`) can never
        // disclose `$HOME/AGENTS.md` into the prompt.
        let external_cwd = if external_team {
            let validated = river_pilot_harness::policy::validate_confined_workspace_root(
                Path::new(&thread.cwd),
                std::slice::from_ref(&core.state.root),
            )
            .map_err(|reason| anyhow::anyhow!("External team turn refused: {reason}"))?;
            Some(validated)
        } else {
            None
        };
        let session_cwd = external_cwd
            .clone()
            .unwrap_or_else(|| PathBuf::from(&thread.cwd));
        let settings = Settings {
            thread_id: thread.id.clone(),
            cwd: session_cwd.clone(),
            model: model.clone(),
            effort: (!thread.effort.is_empty()).then(|| thread.effort.clone()),
            host_instructions,
            thread_instructions: stored.thread_instructions,
            scratchpad: if external_team {
                String::new()
            } else {
                thread.scratchpad.clone()
            },
            global_agents_md: (!external_team).then(crate::user_context::agents_md),
            window,
            compaction_threshold: budget.threshold,
            compaction_max_tokens: budget.max_trigger_tokens,
            compaction_keep_tokens: budget.keep_tokens,
            compaction_keep_messages: budget.keep_messages,
            reserved_output_tokens: budget.reserved_output_tokens,
            grace: config.grace(&model),
            wake_during_grace: config.wakes_during_grace(&model),
            slurp: Duration::from_millis(config.harness.slurp_ms),
            sampling_steer: shape.sampling_steer,
            heartbeat: Duration::from_secs(config.harness.heartbeat_secs),
            optional_skills: if external_team {
                Vec::new()
            } else {
                crate::tools::optional_skills(config)
            },
            read_only,
            web_search: if external_team {
                None
            } else {
                search.hosted.clone()
            },
            release_after: Some(shape.release_after),
            code_mode,
        };
        let captures_dir = if external_team {
            core.state
                .root
                .join("captures")
                .join(&thread.id)
                .join("external")
        } else {
            core.state.root.join("captures").join(&thread.id)
        };
        let mut local_executor = river_pilot_harness::ops::LocalExecutor::new(
            captures_dir,
            if external_team {
                Vec::new()
            } else {
                crate::user_context::skill_roots()
            },
            vec![(
                river_pilot_harness::ops::THREAD_ENV.to_owned(),
                thread.id.clone(),
            )],
        )
        .with_thread_tmpdir({
            let (parent, record) = (tmpdir_parent(core), tmpdir_record(core));
            let id = thread.id.clone();
            move || river_pilot_harness::tmpdir::thread_dir(&parent, &record, &id)
        })
        .with_existing_thread_tmpdir({
            let (parent, record) = (tmpdir_parent(core), tmpdir_record(core));
            let id = thread.id.clone();
            move || {
                let dir = river_pilot_harness::tmpdir::existing_root(&parent, &record)?
                    .join(river_pilot_harness::tmpdir::key(&id));
                river_pilot_harness::tmpdir::ensure_private(&dir).ok()?;
                Some(dir)
            }
        })
        .isolated(river_pilot_harness::isolation::shared());
        if external_team {
            local_executor = local_executor
                .with_confined_workspace(session_cwd.clone(), vec![core.state.root.clone()])?;
        }
        let executor = Arc::new(self.sharing_edits(&thread.id, local_executor));
        self.track_executor(&thread.id, executor.clone());
        let host = Arc::new(RiverPilotHost {
            core: core.clone(),
            agent: Arc::downgrade(self),
            thread_id: thread.id.clone(),
            epoch,
            session: std::sync::OnceLock::new(),
            published,
            external_team,
            hosted_session: shape.hosted_session.clone(),
            external_cwd,
            session_profile,
            warp_styling: config.warp_styling,
            memory_agent,
            memory_autonomy: shape.memory_autonomy,
            daily,
            rich_html_briefs,
            memory,
            delegate: thread.delegate,
            serper: if external_team { false } else { search.serper },
        });
        let (events_tx, events_rx) = mpsc::channel(512);
        let trigger = settings.compaction_budget().trigger();
        let runtime = core.runtime();
        let entered = runtime.enter();
        let handle = river_pilot_harness::spawn(
            settings,
            history,
            client,
            host.clone(),
            executor,
            events_tx,
        );
        let _ = host.session.set(handle.session());
        drop(entered);
        let fwd = forward_with(
            core.clone(),
            thread.id.clone(),
            handle.session(),
            epoch,
            window,
            trigger,
            events_rx,
            external_team,
        );
        runtime.spawn(EXTERNAL_SCOPE.scope((external_team, shape.hosted_session.clone()), fwd));
        Ok(handle)
    }

    /// Cancels the thread's turn. Returns false when the thread has no
    /// session. A session still starting is stopped once it registers. A
    /// loop that does not stop within `STOP_DEADLINE` is ended
    /// (`end_unstopped`).
    pub async fn stop(self: &Arc<Self>, core: &Core, thread_id: &str) -> Result<bool> {
        self.resolve_all(thread_id, false);
        // An input handed to the session before this stop (a delivered
        // message, a peer wake) begins its turn first, so the stop ends that
        // turn. The session loop takes a stop ahead of a waiting input, so a
        // stop sent while the input waited would reach an idle session that
        // then starts the input's turn after it.
        //
        // The wait is bounded only so a stuck session cannot hang Stop, and
        // nothing is lost when it expires: the stop goes out as before, and
        // `stop_once_started` ends the input's turn as soon as it begins, while
        // the thread is still stopped, rather than letting it run.
        //
        // A session reading its released history back for an input
        // (`Handle::reloading`) is not waited for: the stop cancels the read
        // and hands the input back, so it never begins its turn.
        let deadline = tokio::time::Instant::now() + STOP_DEADLINE;
        while self.input_waiting(thread_id)
            && !self.reloading(thread_id)
            && tokio::time::Instant::now() < deadline
        {
            #[cfg(test)]
            {
                *STOP_WAIT_POLLS
                    .lock()
                    .entry(thread_id.to_owned())
                    .or_default() += 1;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if self.input_waiting(thread_id) {
            self.stop_once_started(core, thread_id);
        }
        let (send, receive) = oneshot::channel();
        {
            let gate = self.start_gate(thread_id);
            let _starting = gate.lock();
            let Some((handle, _)) = self.handles.lock().get(thread_id).cloned() else {
                return Ok(false);
            };
            self.stops.lock().insert(thread_id.to_owned(), send);
            handle.stop();
        }
        let acknowledged = timeout(STOP_DEADLINE, receive).await;
        self.stops.lock().remove(thread_id);
        if acknowledged.is_err() {
            self.end_unstopped(core, thread_id)?;
            anyhow::bail!(
                "The agent did not stop within {} seconds; its session was ended",
                STOP_DEADLINE.as_secs()
            );
        }
        Ok(true)
    }

    /// Whether thread `thread_id`'s session has a turn under way, or an input
    /// handed to it that it has not finished handling: what a busy status
    /// should stand for, once deliveries have settled.
    #[cfg(test)]
    pub(crate) fn turn_under_way(&self, thread_id: &str) -> bool {
        self.handles
            .lock()
            .get(thread_id)
            .is_some_and(|(handle, _)| handle.is_busy() || handle.pending())
    }

    /// Whether thread `thread_id`'s session is reading its released history
    /// back for an input.
    fn reloading(&self, thread_id: &str) -> bool {
        self.handles
            .lock()
            .get(thread_id)
            .is_some_and(|(handle, _)| handle.reloading())
    }

    /// Whether thread `thread_id`'s session has an input handed to it that it
    /// has not finished handling.
    pub(crate) fn input_waiting(&self, thread_id: &str) -> bool {
        self.handles
            .lock()
            .get(thread_id)
            .is_some_and(|(handle, _)| handle.pending())
    }

    /// For a stop whose wait for a waiting input expired: once the session has
    /// handled that input, stops the turn it began, and only that turn. It is
    /// the work this stop was for while the thread is still stopped (its
    /// queue still paused, so nothing has resumed it since) and no turn has
    /// been admitted on it since (the gate counts admissions). A Resume and a
    /// new Send in between start newer work, which this stop leaves alone.
    /// The check and the stop happen in one hold of the store's lock, where
    /// the gate admits a turn, so none is admitted between them.
    fn stop_once_started(self: &Arc<Self>, core: &Core, thread_id: &str) {
        let admitted = {
            let _store = core.state.store.lock();
            self.admissions(thread_id)
        };
        let (agent, core, id) = (self.clone(), core.clone(), thread_id.to_owned());
        core.runtime().spawn(async move {
            #[cfg(test)]
            let (mut reached, release, done) = match DELAYED_STOP_HOLDS.lock().remove(&id) {
                Some((reached, release, done)) => (Some(reached), Some(release), Some(done)),
                None => (None, None, None),
            };
            while agent.input_waiting(&id) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // Cloned, and the `handles` guard dropped, before the store's
            // lock is taken.
            let handle = agent.handles.lock().get(&id).cloned();
            if let Some((handle, _)) = handle {
                let store = core.state.store.lock();
                let ours = store.thread(&id).is_ok_and(|thread| thread.queue_paused)
                    && agent.admissions(&id) == admitted;
                #[cfg(test)]
                if let Some(reached) = reached.take() {
                    let _ = reached.send(());
                    if let Some(release) = &release {
                        let _ = release.recv_timeout(Duration::from_secs(1));
                    }
                }
                if ours && handle.is_busy() {
                    handle.stop();
                }
                drop(store);
            }
            #[cfg(test)]
            if let Some(done) = done {
                let _ = done.send(());
            }
        });
    }

    /// Ends a session that did not stop in time. Under the store lock it
    /// moves the kill epoch, marks a cleanup under way, returns the messages
    /// handed to the session to the queue, and settles a busy thread `idle`,
    /// completing its requests, since nothing that session sends records a
    /// status or takes a message after the fence. Then it kills the session,
    /// ends the cleanup, and wakes the thread if a peer event or answer
    /// arrived meanwhile.
    pub(crate) fn end_unstopped(&self, core: &Core, thread_id: &str) -> Result<()> {
        let (recorded, cleanup) = {
            let mut store = core.state.store.lock();
            self.fence(thread_id);
            let cleanup = self.cleanup(thread_id);
            let busy = store
                .release_sending(thread_id)
                .and_then(|()| store.thread(thread_id))
                .map(|thread| thread.status.busy());
            let recorded = match busy {
                Ok(true) => emit_locked(
                    core,
                    store,
                    thread_id,
                    RuntimeEvent::Status {
                        status: Status::Idle,
                        turn: false,
                        failed_on: None,
                    },
                ),
                Ok(false) => Ok(()),
                Err(error) => Err(error),
            };
            (recorded, cleanup)
        };
        #[cfg(test)]
        BEFORE_UNSTOPPED_KILL.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        self.kill_session(thread_id);
        drop(cleanup);
        if let Err(error) = core.state.agent.wake_peer(core, thread_id) {
            crate::errors::internal(
                core,
                Some(thread_id),
                "Waking the thread after its stop timed out",
                &error,
            );
        }
        recorded
    }

    /// Cancels one running tool call; the turn continues.
    pub fn cancel_tool(&self, thread_id: &str, call_id: &str) -> Result<()> {
        let (handle, _) = self
            .handles
            .lock()
            .get(thread_id)
            .cloned()
            .context("This thread has no running agent session")?;
        handle.cancel(call_id)
    }

    pub fn stop_epoch(&self, thread_id: &str) -> u64 {
        self.stop_epochs.lock().get(thread_id).copied().unwrap_or(0)
    }

    // Stop, Stop All and the gate keep these invariants. A change here keeps
    // them all; `stop_all_interleavings_keep_the_invariants` checks them after
    // every step of random interleavings.
    //
    // 1. The pause. Only a stop pauses a queue: Stop and Kill, Stop All
    //    (`take_for_stop_all`), a failed turn, and a restart's recovery of an
    //    interrupted turn. Only `release_queue` lifts one, with a
    //    `queue::Checked` its action makes after its checks; a claim never
    //    does.
    // 2. The marks. `stopped_by_all` and `stopped_by_user` are set only with
    //    their pause, by Stop All and by Stop or Kill, and each means a paused
    //    queue. They are cleared only where the pause is lifted
    //    (`Store::release_paused`), by Resume after its checks, or replaced by
    //    a later Stop or Kill.
    // 3. The interruption. Only Stop All sets `interrupted_by_all`, on a
    //    thread it stops, and it means `stopped_by_all`. Only the owner of a
    //    reservation or turn clears its own state: a refused reservation
    //    clears the interruption only when no turn at all was admitted on the
    //    thread since it reserved (`admissions`).
    // 4. Refusal changes nothing. A delivery the gate refuses, or an action a
    //    check rejects (a Build, Send, answer or Resume), leaves the pause, the
    //    marks, the interruption and the queue as they were; the refused
    //    message waits Queued.
    // 5. A Stop wins over anything read before it. Every action and delivery
    //    reads the thread's Stop and Kill counts (`Epochs`) first, and a Stop
    //    raises the count with its pause under the store's lock. The gate
    //    admits a turn only while the counts are unchanged and the queue is
    //    not paused, so nothing read before a Stop or Stop All starts after
    //    it, and only an action made after it lifts its pause.
    //    A Stop also ends what its session was handed before it: it waits
    //    for an input to begin its turn, then stops that turn, and cancels
    //    a history reload under way rather than waiting for it.
    // 6. No Running without a turn. A thread is busy only while a turn holds
    //    it or a reservation is on its way to the gate. A reservation marks
    //    Running only while no Stop has come since (`emit_unless_stopped`),
    //    and a stop of a busy thread with no turn settles it.
    //
    /// The ONE lowest-level gate every turn passes, in the caller's hold of
    /// the store's lock, just before the turn is admitted: a queued message's
    /// turn (`action::send`, whatever started its delivery, including resumes
    /// and persistent restart notices) and a peer wake's (`Agent::start_admitted`).
    ///
    /// Checks Stop/Kill epochs and queue pause, then enforces live
    /// external-team authorization (`team_sharing::authorize_external_team_turn`).
    /// This is the sole site that increments `admissions` (`count_admission` is
    /// private), so no turn can be admitted without passing through this check.
    pub(crate) fn admit_turn(
        &self,
        core: &Core,
        team_cfg: &crate::team_sharing::TeamSharingConfig,
        store: &mut crate::store::Store,
        thread_id: &str,
        request_id: Option<&str>,
        epochs: Epochs,
    ) -> Result<TurnAdmission> {
        if self.stop_epoch(thread_id) != epochs.stops
            || self.kill_epoch(thread_id) != epochs.kills
            || store.thread(thread_id)?.queue_paused
        {
            return Ok(TurnAdmission::Held);
        }
        let hosted_owner = crate::team_sharing::hosted_owner_check(core);
        if !crate::team_sharing::authorize_external_team_turn_for_owner(
            &core.state.root,
            team_cfg,
            store,
            thread_id,
            request_id,
            hosted_owner.as_ref().map(Option::as_deref),
        )? {
            return Ok(TurnAdmission::RefusedExternal);
        }
        self.count_admission(thread_id);
        Ok(TurnAdmission::Admitted)
    }

    /// Counts a turn admitted on thread `thread_id`. Private to `Agent` so
    /// every turn admission must pass through `Agent::admit_turn`.
    fn count_admission(&self, thread_id: &str) {
        *self
            .admissions
            .lock()
            .entry(thread_id.to_owned())
            .or_default() += 1;
    }

    /// How many turns the gate has admitted on thread `thread_id`; read in
    /// the store's lock, where the gate raises it.
    pub(crate) fn admissions(&self, thread_id: &str) -> u64 {
        self.admissions.lock().get(thread_id).copied().unwrap_or(0)
    }

    /// Lifts thread `thread_id`'s pause for an action or delivery whose
    /// counts are `epochs`, in the caller's hold of the store's lock: only
    /// while no Stop has come since, so a later Stop or Stop All keeps its
    /// pause and its marks. The only way a pause is lifted for a delivery.
    /// True when the queue is free.
    pub(crate) fn release_queue(
        &self,
        store: &mut crate::store::Store,
        checked: crate::queue::Checked,
        epochs: Epochs,
    ) -> Result<bool> {
        if self.stop_epoch(checked.thread()) != epochs.stops {
            return Ok(false);
        }
        store.release_paused(&checked)?;
        Ok(true)
    }

    pub fn request_stop(&self, thread_id: &str) {
        *self
            .stop_epochs
            .lock()
            .entry(thread_id.to_owned())
            .or_default() += 1;
    }

    /// Resolves once Stop has been requested since `epoch`.
    pub async fn stopped_since(&self, thread_id: &str, epoch: u64) {
        while self.stop_epoch(thread_id) == epoch {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn epochs(&self, thread_id: &str) -> Epochs {
        Epochs {
            kills: self.kill_epoch(thread_id),
            stops: self.stop_epoch(thread_id),
        }
    }

    pub fn kill_epoch(&self, thread_id: &str) -> u64 {
        self.kills.lock().get(thread_id).copied().unwrap_or(0)
    }

    fn fence_session(&self, thread_id: &str, session: u64) {
        let mut fenced = self.fenced_through.lock();
        let through = fenced.entry(thread_id.to_owned()).or_insert(0);
        if session > *through {
            *through = session;
        }
    }

    pub(crate) fn is_session_fenced(&self, thread_id: &str, session: u64) -> bool {
        self.fenced_through
            .lock()
            .get(thread_id)
            .is_some_and(|&through| session <= through)
    }

    /// Moves the thread's kill epoch: from here on no session it had starts,
    /// and nothing one sends records a status (`record_event`).
    pub(crate) fn fence(&self, thread_id: &str) {
        *self.kills.lock().entry(thread_id.to_owned()).or_default() += 1;
    }

    pub fn kill(&self, thread_id: &str) {
        self.fence(thread_id);
        self.kill_session(thread_id);
    }

    /// Resolves once no Kill is cleaning up thread `thread_id`.
    pub(crate) async fn cleaned(&self, thread_id: &str) {
        while self.cleanups.lock().contains_key(thread_id) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Marks a Kill's cleanup of thread `thread_id` under way until dropped.
    pub(crate) fn cleanup(&self, thread_id: &str) -> Cleanup<'_> {
        *self
            .cleanups
            .lock()
            .entry(thread_id.to_owned())
            .or_default() += 1;
        Cleanup {
            agent: self,
            thread_id: thread_id.to_owned(),
        }
    }

    /// Kills the thread's session, closes every executor its sessions
    /// registered, and returns both. Call after `fence`: `session` holds
    /// `handles` while it checks the kill epoch and registers a session's
    /// executor, and this closes the executors and removes the handle under
    /// `handles`, so a session either registered before and dies here or
    /// sees the moved epoch.
    pub(crate) fn kill_session(
        &self,
        thread_id: &str,
    ) -> (
        Option<Handle>,
        Vec<Arc<river_pilot_harness::ops::LocalExecutor>>,
    ) {
        self.resolve_all(thread_id, false);
        let (handle, executors) = {
            let mut handles = self.handles.lock();
            let executors = self
                .executors
                .lock()
                .get(thread_id)
                .cloned()
                .unwrap_or_default();
            for executor in &executors {
                executor.close();
            }
            (
                handles.remove(thread_id).map(|(handle, _)| handle),
                executors,
            )
        };
        if let Some(handle) = &handle {
            handle.kill();
        }
        (handle, executors)
    }

    /// `executor`, sharing the edit lock of the thread's earlier sessions,
    /// so its edits and writes wait for theirs, such as a stopped session's
    /// batch that still writes or restores files.
    pub(crate) fn sharing_edits(
        &self,
        thread_id: &str,
        executor: river_pilot_harness::ops::LocalExecutor,
    ) -> river_pilot_harness::ops::LocalExecutor {
        match self
            .executors
            .lock()
            .get(thread_id)
            .and_then(|tracked| tracked.last())
        {
            Some(earlier) => executor.sharing_edits(earlier),
            None => executor,
        }
    }

    /// Registers a new session's executor. Every earlier executor belongs
    /// to a session that was killed or replaced, so it is closed and starts
    /// no more tools; it stays registered while a call it started is still
    /// running.
    pub(crate) fn track_executor(
        &self,
        thread_id: &str,
        executor: Arc<river_pilot_harness::ops::LocalExecutor>,
    ) {
        self.sweep_at_shutdown(thread_id);
        let mut executors = self.executors.lock();
        let tracked = executors.entry(thread_id.to_owned()).or_default();
        for earlier in tracked.iter() {
            earlier.close();
        }
        tracked.retain(|earlier| !earlier.is_idle());
        tracked.push(executor);
    }

    /// Runs `f` while none of the thread's sessions runs a tool call, and
    /// none starts one until it returns; `None` when one is running.
    pub(crate) fn while_idle<T>(&self, thread_id: &str, f: impl FnOnce() -> T) -> Option<T> {
        fn nested<T>(
            executors: &[Arc<river_pilot_harness::ops::LocalExecutor>],
            f: impl FnOnce() -> T,
        ) -> Option<T> {
            match executors.split_first() {
                None => Some(f()),
                Some((first, rest)) => first.while_idle(|| nested(rest, f)).flatten(),
            }
        }
        let executors = self.executors.lock();
        nested(executors.get(thread_id).map_or(&[], Vec::as_slice), f)
    }

    pub(crate) fn tracked_executors(
        &self,
        thread_id: &str,
    ) -> Vec<Arc<river_pilot_harness::ops::LocalExecutor>> {
        self.executors
            .lock()
            .get(thread_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Kills the thread's session and resolves once no tool call any of its
    /// sessions dispatched can start a process: every registered executor
    /// refuses new calls, the loop has exited, and every running call has
    /// ended. Executors stay registered until then, so a retry after a
    /// timeout, or after a new session started, waits on the same calls; a
    /// session registered while this kill waits stays registered.
    pub async fn kill_and_wait(&self, thread_id: &str) -> Result<()> {
        self.fence(thread_id);
        let killed = self.kill_session(thread_id);
        self.wait_killed(thread_id, killed).await
    }

    /// Resolves once what `kill_session` ended can start no process.
    pub(crate) async fn wait_killed(
        &self,
        thread_id: &str,
        (handle, executors): (
            Option<Handle>,
            Vec<Arc<river_pilot_harness::ops::LocalExecutor>>,
        ),
    ) -> Result<()> {
        let deadline = KILL_GRACE + Duration::from_secs(1);
        if let Some(handle) = handle {
            timeout(deadline, handle.exited()).await.with_context(|| {
                format!(
                    "The agent loop of thread {thread_id} did not exit within {} seconds of Kill",
                    deadline.as_secs()
                )
            })?;
        }
        for executor in &executors {
            timeout(deadline, executor.idle()).await.with_context(|| {
                format!(
                    "The tool calls of thread {thread_id} did not end within {} seconds of Kill",
                    deadline.as_secs()
                )
            })?;
        }
        if let Some(tracked) = self.executors.lock().get_mut(thread_id) {
            tracked.retain(|current| !executors.iter().any(|closed| Arc::ptr_eq(closed, current)));
        }
        Ok(())
    }

    pub fn approve(&self, id: &str, allow: bool) -> Result<()> {
        let pending = take_pending(&mut self.approvals.lock().pending, None, id)?;
        pending
            .answer
            .send(allow)
            .map_err(|_| anyhow::anyhow!("This request is no longer pending"))
    }

    /// Answers pending approval `id` only if it belongs to `thread_id`.
    pub fn approve_in(&self, thread_id: &str, id: &str, allow: bool) -> Result<()> {
        let pending = take_pending(&mut self.approvals.lock().pending, Some(thread_id), id)?;
        pending
            .answer
            .send(allow)
            .map_err(|_| anyhow::anyhow!("This request is no longer pending"))
    }

    /// The rule the user may allow for all of `thread_id` by answering its
    /// pending approval `id`.
    pub fn grantable(&self, thread_id: &str, id: &str) -> Result<ApprovalRule> {
        grantable(&self.approvals.lock().pending, thread_id, id)
    }

    /// Allows `thread_id`'s pending approval `id`, and saves the rule behind
    /// it for the rest of the thread with `persist`. It all runs under the
    /// store's lock, which saving a grant takes, so no other grant is saved
    /// and no call reads the thread's rules meanwhile; the approvals' lock is
    /// taken after it, in the order the event recorder takes them. While
    /// `persist` runs the approval is claimed: it still holds the thread
    /// waiting, and no decline, Stop, Kill or sweep answers it. Once
    /// `persist` returns, fails or panics, what it stored and whether the
    /// request still waits, as seen then, decide, all or nothing:
    /// - the thread holds the rule and the request waits: it is allowed;
    /// - the thread does not hold the rule and the request waits: it is
    ///   pending again, unanswered;
    /// - the request has ended, its turn stopped or killed, and no rule was
    ///   stored: nothing is, and the approval is declined, as Stop and Kill
    ///   decline it;
    /// - the request has ended but the rule was stored: the grant stands,
    ///   as the user allowed it, and the ended request's call never runs.
    ///
    /// A failure or panic in `persist` is passed on after that.
    pub fn approve_for_thread<T>(
        &self,
        core: &Core,
        thread_id: &str,
        id: &str,
        persist: impl FnOnce(&mut crate::store::Store, ApprovalRule) -> Result<T>,
    ) -> Result<T> {
        let mut store = core.state.store.lock();
        let claim = CLAIMS.fetch_add(1, Ordering::Relaxed);
        let rule = {
            let mut approvals = self.approvals.lock();
            // A request that already ended is refused here, before anything is stored.
            let rule = grantable(&approvals.pending, thread_id, id)?;
            if let Some(pending) = approvals.pending.get_mut(id) {
                pending.claim = Some(claim);
            }
            rule
        };
        // A panic settles the claim like a failure, then goes on unwinding.
        let saved =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| persist(&mut store, rule)));
        let held = store
            .thread(thread_id)
            .is_ok_and(|thread| thread.allowed.contains(&rule));
        {
            let mut approvals = self.approvals.lock();
            // Only the approval this call claimed, never another under its id.
            let waiting = approvals
                .pending
                .get(id)
                .filter(|pending| pending.claim == Some(claim))
                .map(|pending| !pending.answer.is_closed());
            match waiting {
                Some(true) if !held && !self.shutting_down() => {
                    if let Some(pending) = approvals.pending.get_mut(id) {
                        pending.claim = None;
                    }
                }
                Some(waiting) => {
                    if let Some(pending) = approvals.pending.remove(id) {
                        let _ = pending.answer.send(waiting && held);
                    }
                }
                None => {}
            }
        }
        drop(store);
        if held {
            self.allow_pending(thread_id, rule);
        }
        saved.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// Whether `thread_id` waits on the user to answer an approval.
    pub(crate) fn awaits_approval(&self, thread_id: &str) -> bool {
        self.approvals
            .lock()
            .pending
            .values()
            .any(|pending| pending.thread == thread_id && !pending.answer.is_closed())
    }

    /// Whether `thread_id` waits on an unfenced in-turn (`SESSION`) approval.
    fn awaits_turn_approval(&self, thread_id: &str) -> bool {
        self.approvals.lock().pending.values().any(|pending| {
            pending.thread == thread_id
                && !pending.external
                && !pending.answer.is_closed()
                && !pending
                    .session
                    .is_some_and(|s| self.is_session_fenced(thread_id, s))
        })
    }

    /// Whether an unfenced in-turn approval lifetime in the current Stop/Kill
    /// epoch still owns `thread_id`'s `Status::Waiting` state (including after
    /// sender removal while DB cleanup is in flight).
    fn holds_turn_approval(&self, thread_id: &str) -> bool {
        let epochs = self.epochs(thread_id);
        self.approvals
            .lock()
            .lifetimes
            .iter()
            .any(|((tid, ep, session), lifetime)| {
                tid == thread_id
                    && *ep == epochs
                    && lifetime.persisted
                    && !session.is_some_and(|s| self.is_session_fenced(thread_id, s))
            })
    }

    /// Whether `thread_id` has any live registered outside-turn approval waiter.
    fn has_external_approval(&self, thread_id: &str) -> bool {
        self.approvals.lock().pending.values().any(|pending| {
            pending.thread == thread_id && pending.external && !pending.answer.is_closed()
        })
    }

    /// Whether `thread_id` currently has any live in-turn or external approval waiter.
    pub(crate) fn has_live_approval(&self, thread_id: &str) -> bool {
        self.awaits_turn_approval(thread_id)
            || self.holds_turn_approval(thread_id)
            || self.has_external_approval(thread_id)
    }

    pub(crate) fn enter_budget_park(&self, thread_id: &str) {
        *self
            .budget_parked
            .lock()
            .entry(thread_id.to_owned())
            .or_insert(0) += 1;
    }

    pub(crate) fn leave_budget_park(&self, thread_id: &str) {
        let mut parked = self.budget_parked.lock();
        if let Some(count) = parked.get_mut(thread_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                parked.remove(thread_id);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn is_budget_parked(&self, thread_id: &str) -> bool {
        self.budget_parked.lock().contains_key(thread_id)
    }

    pub(crate) fn budget_parked_threads(&self) -> HashSet<String> {
        self.budget_parked.lock().keys().cloned().collect()
    }

    fn resolve_pending(
        &self,
        allow: bool,
        mut matches: impl FnMut(&PendingApproval) -> bool,
        on_locked: impl FnOnce(&mut ApprovalState),
    ) {
        let mut approvals = self.approvals.lock();
        let ids: Vec<String> = approvals
            .pending
            .iter()
            .filter(|(_, pending)| pending.claim.is_none() && matches(pending))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(pending) = approvals.pending.remove(&id) {
                let _ = pending.answer.send(allow);
            }
        }
        on_locked(&mut approvals);
    }

    /// Allows what `thread_id` already waits on under `rule`, once the
    /// thread holds a standing approval for it. A claimed approval is
    /// answered by its claim.
    pub fn allow_pending(&self, thread_id: &str, rule: ApprovalRule) {
        self.resolve_pending(
            true,
            |pending| pending.thread == thread_id && pending.reason == Some(rule),
            |_| {},
        );
    }

    /// Whether pending approval `id` requires direct human confirmation (never
    /// delegable to an `ActsForUser` thread via `warp act approve`).
    pub(crate) fn is_human_only_approval(&self, id: &str) -> bool {
        self.approvals
            .lock()
            .pending
            .get(id)
            .is_some_and(|pending| pending.human_only)
    }

    /// Returns the required `confirmationDigest` that `Action::Approve { allow: true }`
    /// must echo in `answers["confirmationDigest"]` for a public-snapshot share prompt.
    pub(crate) fn required_share_digest(&self, id: &str) -> Option<String> {
        self.approvals
            .lock()
            .pending
            .get(id)
            .and_then(|pending| pending.required_share_digest.clone())
    }

    /// Asks the user to allow a tool call the policy holds, unless they
    /// allowed its rule for the rest of `thread_id`. A thread row that
    /// cannot be read allows nothing.
    pub async fn tool_approval(&self, core: &Core, thread_id: &str, request: Approval) -> bool {
        if request.tool == crate::tools::SHARE_ARTIFACT
            && !crate::artifact_shares::has_providers_for(core)
        {
            return false;
        }
        let reason = ApprovalRule::of(request.class);
        if granted(core, thread_id, reason) {
            return true;
        }
        let initial_epochs = self.epochs(thread_id);
        let share_args_key = (request.class == river_pilot_harness::Class::Share
            && request.tool == crate::tools::SHARE_ARTIFACT)
            .then(|| crate::artifact_shares::share_approval_args_key(&request.arguments));
        if let Some(ref key) = share_args_key {
            self.approvals
                .lock()
                .share_digests
                .remove(&(thread_id.to_owned(), key.clone()));
        }
        let (arguments, human_only, share_digest, require_digest_echo) = if share_args_key.is_some()
        {
            crate::artifact_shares::prepare_share_approval(core, thread_id, request.arguments).await
        } else {
            (request.arguments, false, None, false)
        };
        let text = format!(
            "{}\n{}",
            request.tool,
            serde_json::to_string_pretty(&arguments).unwrap_or_default()
        );
        let required_digest = if require_digest_echo {
            share_digest.clone()
        } else {
            None
        };
        let allowed = self
            .approval_inner(
                core,
                thread_id,
                &request.id,
                text,
                reason,
                human_only,
                required_digest,
            )
            .await;
        if let Some(key) = share_args_key {
            let mut approvals = self.approvals.lock();
            if allowed && self.epochs(thread_id) == initial_epochs {
                if let Some(digest) = share_digest {
                    approvals
                        .share_digests
                        .insert((thread_id.to_owned(), key), (initial_epochs, digest));
                }
            } else {
                approvals.share_digests.remove(&(thread_id.to_owned(), key));
            }
        }
        allowed
    }

    pub(crate) fn take_approved_share_digest(
        &self,
        thread_id: &str,
        args_key: &str,
    ) -> Option<String> {
        let mut approvals = self.approvals.lock();
        let current = self.epochs(thread_id);
        approvals
            .share_digests
            .retain(|(tid, _), (ep, _)| tid != thread_id || *ep == current);
        approvals
            .share_digests
            .remove(&(thread_id.to_owned(), args_key.to_owned()))
            .filter(|(ep, _)| *ep == current)
            .map(|(_, digest)| digest)
    }

    /// Declines every live approval sender on `thread_id` (both in-turn and
    /// outside-turn) and disarms in-turn status restoration when a non-busy
    /// status commits and sweeps pending approval items in SQLite.
    fn cancel_all_approvals_on_thread(&self, thread_id: &str) {
        self.resolve_pending(
            false,
            |pending| pending.thread == thread_id,
            |approvals| {
                approvals
                    .share_digests
                    .retain(|(tid, _), _| tid != thread_id);
                for ((tid, _, _), lifetime) in &mut approvals.lifetimes {
                    if tid == thread_id {
                        lifetime.persisted = false;
                    }
                }
            },
        );
    }

    /// Cancels all live outside-turn approval waiters on `thread_id` (e.g.
    /// when a real agent turn starts on an `Idle` thread).
    fn cancel_external_approvals(&self, thread_id: &str) {
        self.resolve_pending(
            false,
            |pending| pending.thread == thread_id && pending.external,
            |_| {},
        );
    }

    /// Cancels all live outside-turn approval senders across every thread
    /// during shutdown without acquiring `store.lock()`.
    fn cancel_all_external_approvals(&self) {
        self.resolve_pending(false, |pending| pending.external, |_| {});
    }

    /// Cleanly resolves any persisted outside-turn pending approval items on
    /// owned non-busy threads to `"Declined"` before daemon exit. Call outside
    /// `store.lock()` after [`Self::shutdown`].
    pub fn settle_external_approvals(&self, core: &Core) -> Result<()> {
        let mut store = core.state.store.lock();
        // Cancel under `store.lock()` (strict `store -> approvals` order) so any
        // concurrent `approve_for_thread` claim that held `store.lock()` has
        // finished before we sweep DB cards and no external sender can strand.
        self.cancel_all_external_approvals();
        let pending_threads: Vec<String> = {
            let mut stmt = store.conn.prepare(
                "SELECT DISTINCT thread_id FROM items INDEXED BY items_pending_approvals WHERE json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'",
            )?;
            stmt.query_map([], |row| row.get(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        for thread_id in pending_threads {
            let thread = match store.thread(&thread_id) {
                Ok(thread) => thread,
                Err(error) if error.is::<crate::store::Deleted>() => continue,
                Err(error) => return Err(error),
            };
            if !store.owns(&thread) || thread.deleted || thread.status.busy() {
                continue;
            }
            store.atomically("shutdown_external_approval", |store| {
                store.conn.execute(
                    "UPDATE items INDEXED BY items_pending_approvals SET body=json_set(body,'$.state','resolved','$.text','Declined','$.doneAt',coalesce(json_extract(body,'$.doneAt'),strftime('%Y-%m-%dT%H:%M:%fZ','now'))) WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'",
                    [&thread_id],
                )?;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Atomically fences against shutdown, Stop/Kill epochs, and session kill/
    /// replacement fences while holding `self.approvals.lock()` so a stale
    /// waiter can never replace or cancel a newer epoch's or session's pending
    /// approval.
    fn try_register_approval(
        &self,
        thread_id: &str,
        item_id: &str,
        initial_epochs: Epochs,
        answer: oneshot::Sender<bool>,
        policy: (Option<ApprovalRule>, bool, Option<String>),
        turn: Option<(u64, Option<u64>)>,
    ) -> Option<u64> {
        let turn_epoch = turn.map(|(epoch, _)| epoch);
        let turn_session = turn.and_then(|(_, session)| session);
        let mut approvals = self.approvals.lock();
        if self.shutting_down()
            || self.epochs(thread_id) != initial_epochs
            || session_fenced(self, thread_id, turn_epoch, turn_session)
        {
            return None;
        }
        Some(approvals.insert_pending(
            thread_id,
            item_id,
            initial_epochs,
            answer,
            policy,
            turn_epoch.map(|_| turn_session),
        ))
    }

    /// Shows `text` as a pending approval in `thread_id` and resolves once the
    /// user allows or declines it from the Mac or the phone.
    ///
    /// Callers executing inside `thread_id`'s harness `SESSION` hold the
    /// running turn `Status::Waiting` and restore `Status::Running` on exit.
    /// All outside-turn callers require an `Idle` thread and keep
    /// `Status::Idle` on disk (matching pending questions) so crashes and
    /// rollbacks never misclassify them as interrupted turns. Stop, Kill, turn
    /// takeover, client cancellation, clean shutdown, and restart decline them.
    pub async fn approval(
        &self,
        core: &Core,
        thread_id: &str,
        id: &str,
        text: String,
        reason: Option<ApprovalRule>,
    ) -> bool {
        self.approval_inner(core, thread_id, id, text, reason, false, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn approval_inner(
        &self,
        core: &Core,
        thread_id: &str,
        id: &str,
        text: String,
        reason: Option<ApprovalRule>,
        human_only: bool,
        required_share_digest: Option<String>,
    ) -> bool {
        if thread_id.is_empty() {
            return false;
        }
        let item_id = format!("{thread_id}:{id}");
        let initial_epochs = self.epochs(thread_id);
        let external_workflow = EXTERNAL_WORKFLOW.try_with(|v| *v).unwrap_or(false);
        let turn = (!external_workflow)
            .then(|| {
                SESSION
                    .try_with(|(session_thread, epoch, session)| {
                        (session_thread == thread_id).then_some((*epoch, *session))
                    })
                    .ok()
                    .flatten()
            })
            .flatten();
        let turn_epoch = turn.map(|(epoch, _)| epoch);
        let turn_session = turn.and_then(|(_, session)| session);
        #[cfg(test)]
        {
            let hold = APPROVAL_BEFORE_REGISTER_HOLDS.lock().remove(thread_id);
            if let Some((entered, release)) = hold {
                let _ = entered.send(());
                let _ = release.await;
            }
        }
        let (answer, receive) = oneshot::channel();
        let Some(generation) = self.try_register_approval(
            thread_id,
            &item_id,
            initial_epochs,
            answer,
            (reason, human_only, required_share_digest),
            turn,
        ) else {
            return false;
        };
        let mut guard = ApprovalGuard {
            wait: Some(ApprovalWait {
                core: core.clone(),
                thread_id: thread_id.to_owned(),
                item_id,
                generation,
                initial_epochs,
                turn_epoch,
                turn_session,
            }),
            recorded: false,
        };
        #[cfg(test)]
        {
            let hold = APPROVAL_BEFORE_RECORD_HOLDS.lock().remove(thread_id);
            if let Some((entered, release)) = hold {
                let _ = entered.send(());
                let _ = release.await;
            }
        }
        #[cfg(test)]
        gate_hook::run(thread_id, "approval-before-record");
        // Check grants and persist under one store lock hold AFTER registering
        // in `self.approvals`, so a grant saved after registration finds this
        // waiter while an earlier grant or Stop/Kill is never missed.
        let start = {
            let wait = guard.wait.as_ref().expect("approval guard is armed");
            self.record_or_grant_approval(wait, text, reason)
        };
        let allow = match start {
            ApprovalStart::Recorded => {
                guard.recorded = true;
                receive.await.unwrap_or(false)
            }
            ApprovalStart::Granted => true,
            ApprovalStart::AlreadyAnswered => receive.await.unwrap_or(false),
            ApprovalStart::Unavailable => false,
        };
        let recorded = guard.recorded;
        if let Some(wait) = guard.take_for_finish() {
            finish_approval(wait, allow, recorded);
        }
        allow
    }

    /// Validates epochs, thread eligibility, and standing grants, then
    /// atomically persists the pending approval item (plus `Status::Waiting`
    /// for in-turn `SESSION` waits; outside-turn waits remain `Status::Idle`).
    fn record_or_grant_approval(
        &self,
        wait: &ApprovalWait,
        text: String,
        reason: Option<ApprovalRule>,
    ) -> ApprovalStart {
        let core = &wait.core;
        let thread_id = &wait.thread_id;
        let mut item_prepared = Prepared::new(
            thread_id,
            RuntimeEvent::Item {
                item: approval_item(
                    thread_id,
                    wait.item_id.clone(),
                    text,
                    ItemState::Pending,
                    reason,
                )
                .into(),
            },
        );
        let mut status_prepared = wait.turn_epoch.is_some().then(|| {
            Prepared::new(
                thread_id,
                RuntimeEvent::Status {
                    status: Status::Waiting,
                    turn: false,
                    failed_on: None,
                },
            )
        });
        enum TxOutcome {
            Recorded(Box<Recorded>),
            Granted,
            AlreadyAnswered,
            Unavailable,
        }
        let result = (|| -> Result<TxOutcome> {
            let mut store = core.state.store.lock();
            if self.shutting_down()
                || self.epochs(thread_id) != wait.initial_epochs
                || session_fenced(self, thread_id, wait.turn_epoch, wait.turn_session)
            {
                return Ok(TxOutcome::Unavailable);
            }
            let before = match store.thread(thread_id) {
                Ok(thread) => thread,
                Err(_) => return Ok(TxOutcome::Unavailable),
            };
            if !store.owns(&before) || store.writable(thread_id).is_err() {
                return Ok(TxOutcome::Unavailable);
            }
            if wait.turn_epoch.is_some() {
                if !before.status.busy() {
                    return Ok(TxOutcome::Unavailable);
                }
            } else if before.status != Status::Idle || before.active_turn || self.is_busy(thread_id)
            {
                return Ok(TxOutcome::Unavailable);
            }
            if reason
                .filter(|rule| rule.grantable())
                .is_some_and(|rule| before.allowed.contains(&rule))
            {
                return Ok(TxOutcome::Granted);
            }
            {
                let approvals = self.approvals.lock();
                let live = approvals
                    .pending
                    .get(&wait.item_id)
                    .is_some_and(|pending| pending.generation == wait.generation);
                if !live {
                    return Ok(TxOutcome::AlreadyAnswered);
                }
            }
            stamp_item_event(&store, thread_id, &mut item_prepared)?;
            let unsettled = if status_prepared.is_some() {
                store.unsettled(thread_id)?
            } else {
                Vec::new()
            };
            let tx_status = store.atomically("record_approval", |store| {
                let status_tx = if let Some(status_prepared) = status_prepared.as_mut() {
                    let (completion, retire) = store
                        .write_event(&status_prepared.value)
                        .context("Persisting approval status")?;
                    store
                        .write_event(&item_prepared.value)
                        .context("Persisting approval item")?;
                    let digests = watch_recorded(
                        store,
                        thread_id,
                        before.status,
                        &mut status_prepared.event,
                    )?;
                    Some(StatusTx {
                        completion,
                        retire,
                        digests: Some(digests),
                    })
                } else {
                    store
                        .write_event(&item_prepared.value)
                        .context("Persisting approval item")?;
                    None
                };
                Ok(status_tx)
            })?;
            {
                let mut approvals = self.approvals.lock();
                approvals
                    .persisted_gen
                    .insert((thread_id.clone(), wait.item_id.clone()), wait.generation);
                if wait.turn_epoch.is_some() {
                    approvals
                        .lifetimes
                        .entry((thread_id.clone(), wait.initial_epochs, wait.turn_session))
                        .or_default()
                        .persisted = true;
                }
            }
            store.set_item_seq(&mut item_prepared.value["item"])?;
            let _ = core.emit("river-pilot-event", &item_prepared.value);
            let recorded =
                if let (Some(mut status_prepared), Some(tx)) = (status_prepared, tx_status) {
                    let recorded = finalize_status_recorded(
                        core,
                        &mut store,
                        thread_id,
                        &before,
                        &unsettled,
                        &mut status_prepared,
                        tx,
                    )?;
                    let _ = core.emit("river-pilot-event", &status_prepared.value);
                    recorded
                } else {
                    Recorded {
                        event: item_prepared.event,
                        digests: Vec::new(),
                        unread_thread: None,
                        completion: None,
                        display_failed: None,
                    }
                };
            Ok(TxOutcome::Recorded(Box::new(recorded)))
        })();
        match result {
            Ok(TxOutcome::Recorded(recorded)) => {
                publish_recorded(core, thread_id, *recorded);
                if wait.turn_epoch.is_none() {
                    crate::notify::input_needed(core, thread_id, Some(&wait.item_id));
                }
                ApprovalStart::Recorded
            }
            Ok(TxOutcome::Granted) => ApprovalStart::Granted,
            Ok(TxOutcome::AlreadyAnswered) => ApprovalStart::AlreadyAnswered,
            Ok(TxOutcome::Unavailable) => ApprovalStart::Unavailable,
            Err(error) if error.is::<crate::store::Deleted>() => {
                debug!(%thread_id, "dropping approval for a deleted thread");
                ApprovalStart::Unavailable
            }
            Err(error) => {
                crate::errors::internal(
                    core,
                    Some(thread_id),
                    "Recording agent activity failed",
                    &error,
                );
                ApprovalStart::Unavailable
            }
        }
    }

    /// Answers every approval of `thread_id` but one being allowed for the
    /// thread, which its claim answers as if it came first.
    fn resolve_all(&self, thread_id: &str, allow: bool) {
        let mut approvals = self.approvals.lock();
        if !allow {
            approvals
                .share_digests
                .retain(|(tid, _), _| tid != thread_id);
        }
        let ids: Vec<String> = approvals
            .pending
            .iter()
            .filter(|(_, pending)| pending.thread == thread_id && pending.claim.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(pending) = approvals.pending.remove(&id) {
                let _ = pending.answer.send(allow);
            }
        }
    }

    /// Ends every session because the process is exiting, and every tool
    /// process its sessions started. Nothing about a thread changes: its turn
    /// reads as mid-turn, and the next launch marks it interrupted and
    /// resumes it (`sleep::resume_interrupted`).
    ///
    /// Dropping a session as the process exits kills only its tool's shell.
    /// Closing the executors refuses every later tool process, waits for
    /// those being started, and kills every tool's process group; host
    /// tools' processes are fenced the same way. Only then, with nothing
    /// left to start one, is each thread that ran tools in this process
    /// swept for its marked processes, as Kill thread and tools does, so a
    /// tool's child that left its group (`setsid`, a daemonizer) goes too.
    pub fn shutdown(&self) {
        let mut handles = self.handles.lock();
        self.shutting_down.store(true, Ordering::SeqCst);
        for (_, (handle, _)) in handles.drain() {
            handle.kill();
        }
        drop(handles);
        self.cancel_all_external_approvals();
        // A delivery a drain holds gives up, leaving its message queued.
        self.drains_ended.notify_waiters();
        self.shutdown_notify.notify_waiters();
        let executors: Vec<_> = self.executors.lock().values().flatten().cloned().collect();
        for executor in executors {
            executor.close();
        }
        self.host_spawns.close();
        let threads: Vec<String> = self.tool_threads.lock().iter().cloned().collect();
        for thread_id in threads {
            if let Err(error) = river_pilot_harness::ops::kill_thread_processes(&thread_id) {
                warn!(thread_id, error = %format!("{error:#}"), "killing a thread's tool processes at shutdown");
            }
        }
    }

    /// The fence host tools start their processes in.
    pub(crate) fn host_spawns(&self) -> Arc<river_pilot_harness::ops::SpawnFence> {
        self.host_spawns.clone()
    }

    /// Counts thread `thread_id` among those whose marked processes
    /// `shutdown` kills.
    pub(crate) fn sweep_at_shutdown(&self, thread_id: &str) {
        self.tool_threads.lock().insert(thread_id.to_owned());
    }

    /// Whether `shutdown` has run in this process.
    pub fn shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// Resolves immediately once `shutdown` has been called on this agent,
    /// allowing background tasks to `select!` cleanly with zero polling.
    pub async fn wait_shutdown(&self) {
        let notified = self.shutdown_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.shutting_down() {
            return;
        }
        notified.await;
    }

    /// Ends one admission, as a caller of `session` does when its guard
    /// drops; for tests that call `session` directly.
    #[cfg(test)]
    pub(crate) fn end_admission(&self, thread_id: &str) {
        self.handed_over(thread_id);
    }

    /// Counts one admission of `thread_id`'s turn, under the handles lock
    /// `session` checks the drain under.
    fn admit(&self, thread_id: &str) {
        *self
            .admitted
            .lock()
            .entry(thread_id.to_owned())
            .or_default() += 1;
    }

    /// Ends one admission of `thread_id`'s turn, once the turn is in the
    /// session's hands, which count it from then on, or will not start.
    fn handed_over(&self, thread_id: &str) {
        {
            let mut admitted = self.admitted.lock();
            if let Some(count) = admitted.get_mut(thread_id) {
                *count -= 1;
                if *count == 0 {
                    admitted.remove(thread_id);
                }
            }
        }
        self.admissions_ended.notify_waiters();
    }

    /// Admissions `session` counted whose turn is not yet in its session's
    /// hands (`running_turns` counts their threads meanwhile).
    pub fn admissions_in_flight(&self) -> usize {
        self.admitted.lock().values().sum()
    }

    /// Whether a `drain` is held.
    pub fn draining(&self) -> bool {
        *self.draining.lock() > 0
    }

    /// Admits a turn of `thread_id`'s unless a drain holds it: counted
    /// (`running_turns`) from here until the returned admission drops, and
    /// decided under the handles lock the drain is taken under, so a turn
    /// admitted before a drain holds the upgrade and one after it is held.
    /// A thread mid-turn is admitted: its input joins that turn.
    pub(crate) fn admit_unless_draining(self: &Arc<Self>, thread_id: &str) -> Option<Admission> {
        let handles = self.handles.lock();
        let mid_turn = handles
            .get(thread_id)
            .is_some_and(|(handle, _)| handle.is_alive() && handle.is_busy());
        if *self.draining.lock() > 0 && !mid_turn {
            return None;
        }
        self.admit(thread_id);
        drop(handles);
        Some(Admission(self.clone(), thread_id.to_owned()))
    }

    /// Admits a peer wake of `thread_id` unless a drain holds it: then it
    /// starts nothing, its events stay pending, and the thread joins `held`
    /// for the drain's end to wake.
    pub(crate) fn hold_or_admit(self: &Arc<Self>, thread_id: &str) -> Option<Admission> {
        // Held under the handles lock the last drain's end is decided
        // under, so that end, which takes `held` after it, finds this wake.
        let handles = self.handles.lock();
        let mid_turn = handles
            .get(thread_id)
            .is_some_and(|(handle, _)| handle.is_alive() && handle.is_busy());
        if *self.draining.lock() > 0 && !mid_turn {
            self.held.lock().insert(thread_id.to_owned());
            return None;
        }
        self.admit(thread_id);
        drop(handles);
        Some(Admission(self.clone(), thread_id.to_owned()))
    }

    /// Admits a delivery of `thread_id`'s queued message once no drain holds
    /// it. Meanwhile the delivery waits, its message unclaimed in the queue,
    /// exactly as for a busy thread; `None` once the process shuts down, so
    /// the message waits for the restart (`sleep::start_held`).
    pub(crate) async fn admit_after_drains(
        self: &Arc<Self>,
        thread_id: &str,
    ) -> Option<(Admission, bool)> {
        let mut waited = false;
        loop {
            let ended = self.drains_ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if self.shutting_down() {
                return None;
            }
            if let Some(admission) = self.admit_unless_draining(thread_id) {
                return Some((admission, waited));
            }
            waited = true;
            ended.await;
        }
    }
}

/// One admission `session` counted, ended when dropped: after the caller
/// handed the turn to the session, returned early, or failed.
struct Admitted<'a>(&'a Agent, &'a str);

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        self.0.handed_over(self.1);
    }
}

/// One admission `admit_unless_draining` counted, ended when dropped: once the
/// delivery or wake handed its turn on, or started none.
pub(crate) struct Admission(Arc<Agent>, String);

impl Drop for Admission {
    fn drop(&mut self) {
        self.0.handed_over(&self.1);
    }
}

/// Holds back new agent turns on this daemon until the returned `Drain` is
/// dropped, so an upgrade can restart it between turns (`river-pilot-daemon
/// drain`, held while the installer's connection stays open). Running turns
/// go on. A message sent meanwhile stays in its thread's queue, its
/// delivery waiting to claim it (`Agent::admit_after_drains`), and a peer
/// event pending (`Agent::hold_or_admit`), exactly as if the thread were
/// busy: nothing starts and nothing is settled. When the last drain ends
/// without a restart, each held delivery goes on as it would have, and each
/// held wake runs; after a restart, startup starts them (`sleep::start_held`).
pub fn drain(core: &Core) -> Drain {
    {
        // Under the lock admission holds: a turn admitted before this counts
        // in `running_turns`, and one after it is held.
        let _admission = core.state.agent.handles.lock();
        *core.state.agent.draining.lock() += 1;
    }
    Drain(core.clone())
}

/// One `drain`, held until dropped.
pub struct Drain(Core);

impl Drop for Drain {
    fn drop(&mut self) {
        let agent = &self.0.state.agent;
        let ended = {
            let _admission = agent.handles.lock();
            let mut draining = agent.draining.lock();
            *draining -= 1;
            *draining == 0
        };
        if ended {
            agent.drains_ended.notify_waiters();
        }
        // One that ends as the daemon shuts down, as when the restart it
        // was held for comes, starts nothing: a wake would mark its thread
        // Running for a session the shutdown refuses. The restart's startup
        // starts what it held (`sleep::start_held`).
        if ended && !agent.shutting_down() {
            wake_held(&self.0);
        }
    }
}

/// The agent turns this daemon runs, as `river-pilot-daemon status` reports them
/// to heal: each turn a session runs or is about to (admitted, handed to its
/// loop, or in progress), and each of its own threads marked Running. A
/// thread whose message or wake a drain held is not Running, so it does not
/// count.
pub fn running_turns(core: &Core) -> Result<usize> {
    let agent = &core.state.agent;
    // A turn passes from its admission to its loop's input (`pending`) to its
    // loop's turn (`busy`), each set before the one before it is cleared;
    // read in that order, no turn is missed between two reads.
    // Under the handles lock admission is decided under, so no admission
    // a busy turn lets in can land between the two reads.
    let mut live: HashSet<String> = {
        let handles = agent.handles.lock();
        let mut live: HashSet<String> = agent.admitted.lock().keys().cloned().collect();
        live.extend(
            handles
                .iter()
                .filter(|(_, (handle, _))| {
                    handle.is_alive() && (handle.pending() || handle.is_busy())
                })
                .map(|(id, _)| id.clone()),
        );
        live
    };
    let store = core.state.store.lock();
    for thread in store.threads()? {
        if thread.status == Status::Running && store.owns(&thread) {
            live.insert(thread.id);
        }
    }
    Ok(live.len())
}

/// Runs each peer wake the drain held, now that it ended without a restart.
fn wake_held(core: &Core) {
    let held = std::mem::take(&mut *core.state.agent.held.lock());
    for id in held {
        if let Err(error) = core.state.agent.wake_peer(core, &id) {
            crate::errors::internal(core, Some(&id), "Waking a thread a drain held", &error);
        }
    }
}

/// A persistent thread keeps its durable state in the scratchpad, so
/// compaction keeps less of the conversation verbatim.
pub fn compaction_keep(thread: &Thread, harness: &crate::config::Harness) -> (u64, usize) {
    if thread.persistent.is_some() {
        (
            harness.persistent_compaction_keep_tokens,
            harness.persistent_compaction_keep_messages,
        )
    } else {
        (
            harness.compaction_keep_tokens,
            harness.compaction_keep_messages,
        )
    }
}

/// Persistent threads keep their durable state in the scratchpad, so automatic
/// compaction caps their trigger token count instead of waiting for a large
/// context window to fill.
pub fn compaction_max_tokens(
    thread: &Thread,
    compaction: &crate::config::Compaction,
) -> Option<u64> {
    thread
        .persistent
        .is_some()
        .then(|| compaction.persistent_max_tokens())
        .flatten()
}

/// Compaction budget for `thread` at context `window`.
pub fn compaction_budget(
    thread: &Thread,
    window: u64,
    config: &crate::config::Config,
) -> river_pilot_harness::compaction::Budget {
    let (keep_tokens, keep_messages) = compaction_keep(thread, &config.harness);
    river_pilot_harness::compaction::Budget {
        window,
        threshold: config.harness.compaction_threshold,
        reserved_output_tokens: config.harness.reserved_output_tokens,
        keep_tokens,
        keep_messages,
        max_trigger_tokens: compaction_max_tokens(thread, &config.compaction),
    }
}

/// Deny-by-default model-history projector for external-team sessions:
/// - For `Role::User` messages: replaces the harness-enriched prompt (which may
///   carry expanded `@thread` mention workspaces, `Attached file/image: <path>`
///   lines, or injected skill bodies) with the owner's original verbatim item
///   `text` looked up through `team_sharing::project_external_item`. User items
///   not present in the projected transcript (compaction summaries, scheduled
///   restart/tick notices, harness reminders) are dropped.
/// - For `Role::Assistant` messages: keeps plain `OutputText` only (clearing
///   annotations, `phase`, and `native_step`).
/// - All other `Item` variants (`Reasoning`, `FunctionCall`,
///   `FunctionCallOutput`, `Other`, `Developer`/`System`, durable copies, and
///   hosted search items) are dropped by default.
pub(crate) fn sanitize_external_team_history(
    store: &crate::store::Store,
    thread_id: &str,
    history: &mut river_pilot_harness::History,
) -> Result<()> {
    use river_pilot_harness::item::{Content, Item, Role};
    let mut allowed_user_texts: HashMap<String, String> = HashMap::new();
    let mut stmt = store
        .conn
        .prepare("SELECT body FROM items WHERE thread_id=?1 ORDER BY seq ASC")?;
    let rows = stmt.query_map([thread_id], |row| row.get::<_, String>(0))?;
    for raw in rows {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw?)
            && let Some(projected) = crate::team_sharing::project_external_item(&value)
            && projected["kind"].as_str() == Some("user")
            && let (Some(id), Some(text)) = (projected["id"].as_str(), projected["text"].as_str())
        {
            allowed_user_texts.insert(id.to_owned(), text.to_owned());
        }
    }
    let project_item = |item: Item| -> Option<Item> {
        if river_pilot_harness::context::Durable::is_copy(&item) || is_hosted(&item) {
            return None;
        }
        match item {
            Item::Message(mut msg) => match msg.role {
                Role::User => {
                    let id = msg.id.as_deref()?;
                    let raw_text = allowed_user_texts.get(id)?.clone();
                    msg.content = vec![Content::input_text(raw_text)];
                    msg.phase = None;
                    msg.native_step = None;
                    Some(Item::Message(msg))
                }
                Role::Assistant => {
                    let content: Vec<Content> = msg
                        .content
                        .into_iter()
                        .filter_map(|part| match part {
                            Content::OutputText { text, .. } => Some(Content::OutputText {
                                text,
                                annotations: Vec::new(),
                            }),
                            _ => None,
                        })
                        .collect();
                    if content.is_empty() {
                        return None;
                    }
                    msg.content = content;
                    msg.phase = None;
                    msg.native_step = None;
                    Some(Item::Message(msg))
                }
                Role::Developer | Role::System => None,
            },
            Item::Reasoning(_)
            | Item::FunctionCall(_)
            | Item::FunctionCallOutput(_)
            | Item::Other(_) => None,
        }
    };
    history.active = std::mem::take(&mut history.active)
        .into_iter()
        .filter_map(project_item)
        .collect();
    history.originals = std::mem::take(&mut history.originals)
        .into_iter()
        .filter_map(project_item)
        .collect();
    Ok(())
}

pub(crate) struct RiverPilotHost {
    core: Core,
    agent: std::sync::Weak<Agent>,
    thread_id: String,
    /// The kill epoch this session started at; its calls run in `SESSION`.
    epoch: u64,
    /// The session ID assigned by `river_pilot_harness::spawn`, initialized
    /// immediately after `spawn` while `Agent::session_for` still holds
    /// `start_gate` and `handles` — before the handle is inserted into
    /// `handles` or returned to any caller. Because a session cannot be fenced
    /// or receive an `Input` until after insertion, `call`/`approve`/`updates`
    /// always observe `Some(id)` for real sessions.
    session: std::sync::OnceLock<u64>,
    /// Legacy teammate conversation with a published thread (`Thread::published`):
    /// read-only and offered no host tools.
    published: bool,
    /// Isolated external-team session: never refreshes owner instructions,
    /// scratchpad, or personal memory, confines all file ops inside
    /// `external_cwd`, and sanitizes every history reload.
    external_team: bool,
    pub(crate) hosted_session: Option<Arc<HostedSession>>,
    /// Pinned workspace root directory used by external-team sessions.
    external_cwd: Option<PathBuf>,
    /// Optional per-session profile registered by an extension module.
    session_profile: Option<crate::modules::SessionProfile>,
    /// `Config::warp_styling` when this session started.
    warp_styling: bool,
    /// The memory agent: memory's tools alone (`memory_agent_specs`).
    memory_agent: bool,
    /// `TurnShape::memory_autonomy` when this session started: whether
    /// `revise_memory` is among the memory agent's tools. Each call is
    /// still judged by the setting as it stands then.
    memory_autonomy: bool,
    /// `Config::daily` when this session started, for an ordinary thread.
    daily: bool,
    /// `Config::briefs.rich_html` when this session started, for an ordinary thread.
    rich_html_briefs: bool,
    /// The thread's memory participation when this session started:
    /// `recall` while it consumes, `remember` and `forget` while it captures.
    memory: crate::memory::Participation,
    /// `Thread::delegate` when this session started.
    delegate: bool,
    /// The `web_search` tool is listed (`SearchOffer::serper`).
    serper: bool,
}

impl RiverPilotHost {
    fn session_id(&self) -> Option<u64> {
        self.session.get().copied()
    }

    fn hosted_session_refusal(&self) -> Option<String> {
        self.hosted_session
            .as_deref()
            .filter(|s| !s.is_live())
            .map(|_| "External team session revoked after hosted session ended".into())
    }

    fn scope_external<'a, T: 'a>(
        &self,
        fut: impl std::future::Future<Output = T> + Send + 'a,
    ) -> BoxFuture<'a, T> {
        Box::pin(EXTERNAL_SCOPE.scope((self.external_team, self.hosted_session.clone()), fut))
    }

    fn pre_unavailable(&self, name: &str) -> Option<String> {
        self.hosted_session_refusal()
            .or_else(|| tool_unavailable_reason(&self.core, name))
    }

    fn is_fenced(&self) -> bool {
        self.core.state.agent.kill_epoch(&self.thread_id) != self.epoch
            || self
                .session_id()
                .is_some_and(|s| self.core.state.agent.is_session_fenced(&self.thread_id, s))
            || self.hosted_session_refusal().is_some()
    }
}

#[cfg(test)]
impl RiverPilotHost {
    pub(crate) fn new_for_external_team_test(core: Core, thread_id: String, cwd: PathBuf) -> Self {
        Self {
            agent: Arc::downgrade(&core.state.agent),
            core,
            thread_id,
            epoch: 0,
            session: std::sync::OnceLock::new(),
            published: false,
            external_team: true,
            hosted_session: None,
            external_cwd: Some(cwd),
            session_profile: None,
            warp_styling: false,
            memory_agent: false,
            memory_autonomy: false,
            daily: false,
            rich_html_briefs: false,
            memory: crate::memory::Participation::NONE,
            delegate: false,
            serper: false,
        }
    }
}

impl Host for RiverPilotHost {
    fn policy(&self) -> river_pilot_harness::Policy {
        self.core.state.config.lock().policy
    }

    fn released(&self) {
        if let Some(agent) = self.agent.upgrade() {
            agent.histories_freed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn history(&self) -> BoxFuture<'_, Result<river_pilot_harness::History>> {
        let (core, thread_id, external_team) = (
            self.core.clone(),
            self.thread_id.clone(),
            self.external_team,
        );
        Box::pin(async move {
            #[cfg(test)]
            let held = HISTORY_HOLDS.lock().remove(&thread_id);
            #[cfg(test)]
            if let Some((reached, release)) = held {
                let _ = reached.send(());
                let _ = release.await;
            }
            tokio::task::spawn_blocking(move || {
                let reader = core.state.reader.lock();
                let mut history = reader.history(&thread_id)?;
                if external_team {
                    sanitize_external_team_history(&reader, &thread_id, &mut history)?;
                }
                Ok(history)
            })
            .await
            .context("Joining the history reload")?
        })
    }

    fn updates(&self) -> Result<Vec<river_pilot_harness::Item>> {
        if self.external_team {
            return Ok(Vec::new());
        }
        session_updates_for(&self.core, &self.thread_id, self.epoch, self.session_id())
    }

    fn has_updates(&self) -> Result<bool> {
        if self.external_team {
            return Ok(false);
        }
        let store = self.core.state.store.lock();
        if self.is_fenced() {
            return Ok(false);
        }
        Ok(store.has_pending_peers(&self.thread_id)?
            || store.has_pending_answers(&self.thread_id)?)
    }

    fn pending_reviews(&self) -> Result<Vec<river_pilot_harness::tools::PendingReview>> {
        if self.external_team {
            return Ok(Vec::new());
        }
        Ok(self
            .core
            .state
            .store
            .lock()
            .pending_review_keys(&self.thread_id)?
            .into_iter()
            .map(|review| river_pilot_harness::tools::PendingReview {
                thread: review.thread,
                delivery: review.delivery,
            })
            .collect())
    }

    fn quiet_turn(&self) -> Result<bool> {
        let state = &self.core.state;
        let store = state.store.lock();
        Ok(store.answers_nobody(&store.thread(&self.thread_id)?)?
            || store.user_notified(&self.thread_id)?
            || store.requests_allow_silence(&self.thread_id)?)
    }

    fn awaits_answer(&self) -> Result<bool> {
        Ok(self
            .core
            .state
            .store
            .lock()
            .pending_question(&self.thread_id)?
            .is_some())
    }

    fn awaiting_user(&self) -> Result<bool> {
        let blocked = !self
            .core
            .state
            .store
            .lock()
            .input_available(&self.thread_id)?;
        Ok(blocked
            || self
                .agent
                .upgrade()
                .is_some_and(|agent| agent.awaits_approval(&self.thread_id)))
    }

    fn workspace(&self) -> Result<Option<PathBuf>> {
        if self.external_team {
            return Ok(self.external_cwd.clone());
        }
        let state = &self.core.state;
        Ok(Some(PathBuf::from(
            state.store.lock().thread(&self.thread_id)?.cwd,
        )))
    }

    fn thread_instructions(&self) -> Result<Option<String>> {
        if self.external_team {
            return Ok(Some(String::new()));
        }
        let thread = self.core.state.store.lock().thread(&self.thread_id)?;
        let Some(file) = &thread.instructions_file else {
            let store = self.core.state.store.lock();
            return Ok(Some(crate::instructions::effective_checked_for_thread(
                &store, &thread, None,
            )?));
        };
        let text = crate::instructions::read_capped(&thread, file)?;
        if text != thread.instructions {
            let mirrored = self
                .core
                .state
                .store
                .lock()
                .mirror_instructions(&thread.id, file, &text)?;
            if let Some(mirrored) = mirrored {
                crate::warps::emit_thread(&self.core, &mirrored)?;
            }
        }
        let store = self.core.state.store.lock();
        Ok(Some(crate::instructions::effective_checked_for_thread(
            &store,
            &thread,
            Some(&text),
        )?))
    }

    fn scratchpad(&self) -> Result<Option<String>> {
        if self.external_team {
            return Ok(Some(String::new()));
        }
        Ok(Some(
            self.core
                .state
                .store
                .lock()
                .thread(&self.thread_id)?
                .scratchpad,
        ))
    }

    /// The memory layer for this thread (`crate::memory`): nothing while
    /// memory is off or the thread does not consume it, which the harness
    /// turns into an explicit empty copy superseding earlier ones.
    fn memories(&self) -> Result<Option<String>> {
        if self.external_team {
            return Ok(None);
        }
        let setting = self.core.state.config.lock().memory;
        if !setting.enabled {
            return Ok(None);
        }
        let memory = &self.core.state.memory;
        let mut store = self.core.state.store.lock();
        if self.is_fenced() {
            return Ok(None);
        }
        if store.is_running_external_team_turn(&self.thread_id)? {
            return Ok(None);
        }
        let thread = store.thread(&self.thread_id)?;
        let participation = crate::memory::participation(
            &setting,
            &thread,
            store.forked_from_published(&thread),
            store.memory_choice(&thread.id)?,
        );
        if !participation.consume {
            return Ok(None);
        }
        let rendered = memory.layer(&store.memory_context(&thread)?);
        if rendered.text.is_empty() {
            return Ok(Some(rendered.text));
        }
        let exposure = store.mark_memory_exposed(&thread)?;
        drop(store);
        if exposure != crate::memory::Exposure::Refused {
            // One model call carried these: counted for the memory
            // agent's review of what is used, never a change to a memory.
            if let Err(error) = memory.count_use(&thread.id, &rendered.injected, false) {
                tracing::warn!(error = %format!("{error:#}"), "counting memory use");
            }
        }
        match exposure {
            crate::memory::Exposure::Refused => Ok(None),
            crate::memory::Exposure::First => {
                // An open publish or share dialog now needs the decision.
                self.core.emit("river-pilot-memory", ())?;
                Ok(Some(rendered.text))
            }
            crate::memory::Exposure::Again => Ok(Some(rendered.text)),
        }
    }

    fn allow_builtin(&self, name: &str) -> bool {
        !self.external_team || crate::team_sharing::is_external_team_tool_allowed(name)
    }

    fn confine_workspace(&self) -> bool {
        self.external_team
    }

    fn confined_extra_protected(&self) -> Vec<PathBuf> {
        if self.external_team {
            vec![self.core.state.root.clone()]
        } else {
            Vec::new()
        }
    }

    fn specs(&self) -> Vec<Spec> {
        if self.external_team {
            let allowed: Vec<String> = crate::team_sharing::EXTERNAL_TEAM_ALLOWED_TOOLS
                .iter()
                .map(|name| (*name).to_owned())
                .collect();
            return crate::tools::specs_named(&allowed);
        }
        let mut specs = if let Some(profile) = &self.session_profile {
            let mut specs = match &profile.allowed_builtin_tools {
                Some(names) => crate::tools::specs_named(names),
                None if self.published => Vec::new(),
                None if self.memory_agent => crate::tools::memory_agent_specs(self.memory_autonomy),
                None => crate::tools::specs(
                    self.warp_styling,
                    self.daily,
                    self.memory,
                    self.delegate,
                    self.serper,
                ),
            };
            specs.extend(profile.extra_tools.iter().map(|plugin| plugin.spec()));
            specs
        } else if self.published {
            Vec::new()
        } else if self.memory_agent {
            crate::tools::memory_agent_specs(self.memory_autonomy)
        } else {
            crate::tools::specs(
                self.warp_styling,
                self.daily,
                self.memory,
                self.delegate,
                self.serper,
            )
        };
        if self.rich_html_briefs {
            crate::tools::apply_rich_html_brief_descriptions(&mut specs);
        }
        // Align `share_artifact` with this `Core`'s configured providers (honoring both
        // registered extension modules and per-`Core` test provider overrides).
        let restrict_builtins = self
            .session_profile
            .as_ref()
            .and_then(|p| p.allowed_builtin_tools.as_ref())
            .is_some();
        if !self.published && !self.memory_agent && !restrict_builtins {
            if crate::artifact_shares::has_providers_for(&self.core) {
                if !specs.iter().any(|s| s.name == crate::tools::SHARE_ARTIFACT)
                    && let Some(share_spec) = crate::tools::share_artifact_spec()
                {
                    specs.push(share_spec);
                }
            } else {
                specs.retain(|s| s.name != crate::tools::SHARE_ARTIFACT);
            }
        }
        if !crate::team_sharing::tool::tool_available(&self.core) {
            specs.retain(|s| s.name != crate::tools::TEAM_SHARE);
        }
        specs
    }

    fn own_timeout(&self, name: &str, arguments: &Value) -> Option<std::time::Duration> {
        crate::tools::own_timeout(name, arguments)
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        input_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        if self.external_team
            && let Err(reason) = crate::team_sharing::check_external_team_tool_allowed(name)
        {
            return Box::pin(async move { bail!("{reason}") });
        }
        if let Some(profile) = &self.session_profile {
            if let Some(plugin) = profile
                .extra_tools
                .iter()
                .find(|plugin| plugin.spec().name == name)
                .cloned()
            {
                let owner = crate::workflow::ToolOwner::of(&self.core, &self.thread_id);
                let session = self.session_id();
                return self.scope_external(crate::workflow::TOOL_OWNER.scope(
                    owner,
                    SESSION.scope((self.thread_id.clone(), self.epoch, session), async move {
                        if self.is_fenced() {
                            bail!("This session was killed; the tool call did not run");
                        }
                        plugin
                            .execute(
                                crate::modules::ToolContext {
                                    core: &self.core,
                                    thread_id: &self.thread_id,
                                    input_id,
                                },
                                arguments,
                            )
                            .await
                    }),
                ));
            }
            if let Some(allowed) = &profile.allowed_builtin_tools {
                if !allowed.iter().any(|allowed| allowed == name) {
                    let name = name.to_owned();
                    return Box::pin(async move {
                        bail!("Host tool {name} is not available in this session");
                    });
                }
            } else if self.published {
                let name = name.to_owned();
                return Box::pin(async move {
                    bail!("Host tool {name} is not available in a published conversation");
                });
            }
        } else if self.published {
            let name = name.to_owned();
            return Box::pin(async move {
                bail!("Host tool {name} is not available in a published conversation");
            });
        }
        let restricted_plugins = self
            .session_profile
            .as_ref()
            .is_some_and(|profile| profile.allowed_builtin_tools.is_some());
        let owner = crate::workflow::ToolOwner::of(&self.core, &self.thread_id);
        let session = self.session_id();
        self.scope_external(crate::workflow::TOOL_OWNER.scope(
            owner,
            SESSION.scope((self.thread_id.clone(), self.epoch, session), async move {
                if self.is_fenced() {
                    bail!("This session was killed; the tool call did not run");
                }
                if !self.memory_agent
                    && !restricted_plugins
                    && let Some(plugin) = crate::modules::tool(name)
                {
                    return plugin
                        .execute(
                            crate::modules::ToolContext {
                                core: &self.core,
                                thread_id: &self.thread_id,
                                input_id,
                            },
                            arguments,
                        )
                        .await;
                }
                let definition = crate::tools::definition(name)?;
                if definition.operation == "notify_user" {
                    let capture_texts = crate::markdown_images::notify_markdown_texts(&arguments);
                    if !capture_texts.is_empty() {
                        crate::markdown_images::capture(&self.core, &self.thread_id, capture_texts)
                            .await;
                    }
                    return crate::notify::publish(
                        &self.core,
                        &self.thread_id,
                        input_id,
                        arguments,
                    );
                }
                crate::workflow::execute_in_turn(
                    &self.core,
                    &self.thread_id,
                    definition.operation,
                    arguments,
                    input_id,
                )
                .await
            }),
        ))
    }

    fn call_on_account<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        input_id: Option<&'a str>,
        account: Option<river_pilot_harness::responses::SignedIn>,
    ) -> BoxFuture<'a, Result<Value>> {
        let call = self.call(name, arguments, input_id);
        if name != crate::web_search::TOOL {
            return call;
        }
        Box::pin(crate::account_search::ANSWERED_BY.scope(account, call))
    }

    fn approve<'a>(&'a self, request: Approval) -> BoxFuture<'a, bool> {
        let session = self.session_id();
        self.scope_external(SESSION.scope(
            (self.thread_id.clone(), self.epoch, session),
            async move {
                let Some(agent) = self.agent.upgrade() else {
                    return false;
                };
                if self.is_fenced() {
                    return false;
                }
                agent
                    .tool_approval(&self.core, &self.thread_id, request)
                    .await
            },
        ))
    }

    fn refusal<'a>(&'a self, name: &'a str, arguments: &'a Value) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            if name != crate::tools::SHARE_ARTIFACT {
                return None;
            }
            crate::artifact_shares::agent_share_refusal(&self.core, &self.thread_id, arguments)
                .await
        })
    }

    fn tool_unavailable(&self, name: &str) -> Option<String> {
        self.pre_unavailable(name).or_else(|| {
            external_team_tool_gate_for_session(
                &self.core,
                &self.thread_id,
                name,
                self.external_team,
                self.external_cwd.as_deref(),
            )
        })
    }

    fn tool_unavailable_async<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Option<String>> {
        let name = name.to_owned();
        Box::pin(async move {
            if let Some(r) = self.pre_unavailable(&name) {
                return Some(r);
            }
            external_team_tool_gate_for_session_async(
                &self.core,
                &self.thread_id,
                &name,
                self.external_team,
                self.external_cwd.as_deref(),
            )
            .await
            .or_else(|| self.hosted_session_refusal())
        })
    }
}

#[cfg(test)]
type AfterProbeHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static AFTER_EXTERNAL_WRITE_PROBE: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::BTreeMap<String, AfterProbeHook>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::BTreeMap::new()));

#[cfg(test)]
pub(crate) fn set_after_external_write_probe(thread_id: &str, hook: AfterProbeHook) {
    AFTER_EXTERNAL_WRITE_PROBE
        .lock()
        .insert(thread_id.to_owned(), hook);
}

#[cfg(test)]
pub(crate) fn external_team_tool_gate(core: &Core, thread_id: &str, tool: &str) -> Option<String> {
    external_team_tool_gate_for_session(core, thread_id, tool, false, None)
}

fn verify_external_turn_authorized(
    core: &Core,
    store: &mut crate::store::Store,
    thread_id: &str,
    tool: &str,
    session_external: bool,
) -> std::result::Result<bool, String> {
    let team_cfg = core.state.config.lock().team_sharing;
    let active_external = store.is_running_external_team_turn(thread_id).map_err(|error| {
        tracing::warn!(thread = %thread_id, tool, error = %format!("{error:#}"), "external team turn check failed");
        "External team authorization could not be verified".to_owned()
    })?;
    if (session_external || active_external)
        && let Err(reason) = crate::team_sharing::check_external_team_tool_allowed(tool)
    {
        return Err(reason);
    }
    if session_external && !active_external {
        return Err("External team authorization was revoked".to_owned());
    }
    let hosted_owner = crate::team_sharing::hosted_owner_check(core);
    match crate::team_sharing::authorize_external_team_turn_for_owner(
        &core.state.root,
        &team_cfg,
        store,
        thread_id,
        None,
        hosted_owner.as_ref().map(Option::as_deref),
    ) {
        Ok(true) => Ok(active_external),
        Ok(false) => Err("External team authorization was revoked".to_owned()),
        Err(error) => {
            tracing::warn!(thread = %thread_id, tool, error = %format!("{error:#}"), "external team authorization check failed");
            Err("External team authorization could not be verified".to_owned())
        }
    }
}

fn external_team_tool_gate_begin(
    core: &Core,
    thread_id: &str,
    tool: &str,
    session_external: bool,
    session_cwd: Option<&Path>,
) -> std::result::Result<Option<Vec<String>>, String> {
    let mut store = core.state.store.lock();
    let active_external =
        verify_external_turn_authorized(core, &mut store, thread_id, tool, session_external)?;
    if !(session_external || active_external)
        || !crate::team_sharing::is_external_team_mutating_tool(tool)
    {
        return Ok(None);
    }
    if !session_external {
        return Err("External writes require a confined external session".to_owned());
    }
    let mut checkouts = Vec::with_capacity(2);
    if let Some(pinned) = session_cwd {
        checkouts.push(pinned.to_string_lossy().into_owned());
    }
    match store.thread(thread_id) {
        Ok(thread) => {
            if !thread.cwd.is_empty() && !checkouts.iter().any(|existing| existing == &thread.cwd) {
                checkouts.push(thread.cwd);
            }
        }
        Err(_) => return Err("External team workspace could not be verified".to_owned()),
    }
    if checkouts.is_empty() {
        return Err("External team workspace could not be verified".to_owned());
    }
    Ok(Some(checkouts))
}

fn external_team_tool_gate_recheck_after_probe(
    core: &Core,
    thread_id: &str,
    tool: &str,
    checkouts: &[String],
) -> std::result::Result<(), String> {
    let mut store = core.state.store.lock();
    verify_external_turn_authorized(core, &mut store, thread_id, tool, true)?;
    match store.thread(thread_id) {
        Ok(thread)
            if !thread.cwd.is_empty()
                && !checkouts.iter().any(|existing| existing == &thread.cwd) =>
        {
            Err("External team workspace changed during write validation".to_owned())
        }
        Ok(_) => Ok(()),
        Err(_) => Err("External team workspace could not be verified".to_owned()),
    }
}

/// Async external-team tool & write admission choke point used by the
/// coordinator and `LocalExecutor::execute_checked`: verifies checkout Git
/// config (and kernel `no-exec` availability under W2) fails closed on risky
/// repos, drains in-flight unsandboxed background Git inspections, and
/// crash-atomically records the checkout in `sandboxed-checkouts.json`.
pub(crate) async fn external_team_tool_gate_for_session_async(
    core: &Core,
    thread_id: &str,
    tool: &str,
    session_external: bool,
    session_cwd: Option<&Path>,
) -> Option<String> {
    let checkouts =
        match external_team_tool_gate_begin(core, thread_id, tool, session_external, session_cwd) {
            Ok(Some(c)) => c,
            Ok(None) => return None,
            Err(reason) => return Some(reason),
        };
    for checkout in &checkouts {
        let checkout_path = Path::new(checkout);
        if let Some(refusal) =
            crate::git::checkout_risky_git_config_reason(checkout_path, true).await
        {
            return Some(refusal);
        }
    }
    #[cfg(test)]
    if let Some(f) = AFTER_EXTERNAL_WRITE_PROBE.lock().remove(thread_id) {
        f();
    }
    if let Err(reason) =
        external_team_tool_gate_recheck_after_probe(core, thread_id, tool, &checkouts)
    {
        return Some(reason);
    }
    let root = core.state.root.clone();
    let checkouts_check = checkouts.clone();
    let already_sandboxed = tokio::task::spawn_blocking(move || {
        crate::team_sharing::checkouts_already_sandboxed(&root, &checkouts_check)
    })
    .await
    .unwrap_or(false);
    if !already_sandboxed {
        let drain_guard = match crate::team_sharing::fence_unsandboxed_git_and_drain_async(
            &core.state.root,
            &checkouts,
        )
        .await
        {
            Ok(guard) => guard,
            Err(error) => {
                tracing::warn!(
                    thread = %thread_id,
                    tool,
                    error = %format!("{error:#}"),
                    "draining in-flight background Git inspections failed before external write"
                );
                return Some(
                    "Could not synchronize in-flight background Git inspections before external write"
                        .to_owned(),
                );
            }
        };
        let root = core.state.root.clone();
        let checkouts_bg = checkouts.clone();
        let persist_res = tokio::task::spawn_blocking(move || {
            crate::team_sharing::record_sandboxed_checkouts_atomic(&root, &checkouts_bg)
        })
        .await;
        drop(drain_guard);
        match persist_res {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    thread = %thread_id,
                    tool,
                    error = %format!("{error:#}"),
                    "persisting sandboxed-checkouts.json failed before external write"
                );
                return Some(
                    "Could not persist checkout sandbox record before external write".to_owned(),
                );
            }
            Err(error) => {
                tracing::warn!(thread = %thread_id, tool, error = %error, "sandboxed-checkouts task panicked");
                return Some(
                    "Could not persist checkout sandbox record before external write".to_owned(),
                );
            }
        }
    }
    external_team_tool_gate_recheck_after_probe(core, thread_id, tool, &checkouts).err()
}

/// Synchronous external-team tool gate (read-only tools only; mutating external
/// writes must go through [`external_team_tool_gate_for_session_async`]).
pub(crate) fn external_team_tool_gate_for_session(
    core: &Core,
    thread_id: &str,
    tool: &str,
    session_external: bool,
    session_cwd: Option<&Path>,
) -> Option<String> {
    match external_team_tool_gate_begin(core, thread_id, tool, session_external, session_cwd) {
        Ok(None) => None,
        Ok(Some(_)) => Some("External writes require async write validation".to_owned()),
        Err(reason) => Some(reason),
    }
}

pub(crate) fn tool_unavailable_reason(core: &Core, name: &str) -> Option<String> {
    if name == crate::tools::SHARE_ARTIFACT && !crate::artifact_shares::has_providers_for(core) {
        return Some("No share provider is configured".to_owned());
    }
    None
}

#[derive(Default)]
struct Live {
    window: u64,
    trigger: u64,
    /// Estimated size of the request in flight, from the last Context event.
    context_estimate: u64,
    /// Characters streamed since that estimate, and how many were reported.
    streamed_chars: u64,
    reported_chars: u64,
    text: HashMap<String, String>,
    calls: HashMap<String, ToolCall>,
    streaming_calls: HashMap<String, FunctionCall>,
    attempt_items: std::collections::HashSet<String>,
    /// Recorded tool calls whose output has not been recorded yet, in call
    /// order; published as `RuntimeEvent::Tools`.
    open_calls: Vec<String>,
    waiting_on_tools: bool,
    call: CallTiming,
    streamed: Vec<Streamed>,
    publish_at: Option<Instant>,
    published_text: std::collections::HashSet<String>,
    /// The outage the next `Status::Failed` is due to.
    outage: Option<FailedOn>,
    /// The call under way could not reach its server, and has had no answer since.
    cut_off: bool,
    /// When each recorded tool call without recorded output started: a
    /// picture its command names counts as made by it only if written since.
    started: HashMap<String, SystemTime>,
    /// The user message the last `Event::Delivered` marked read.
    read_input: Option<String>,
    /// Last ephemeral `execProgress` emission time per `call_id` (throttled ~10 Hz).
    exec_progress_at: HashMap<String, Instant>,
    /// Completed `Effect::ExecTrace` entries waiting to attach to their `ToolInfo` item.
    exec_traces: HashMap<String, Vec<river_pilot_harness::code_mode::ExecTraceEntry>>,
}

#[derive(PartialEq)]
enum Streamed {
    Text { id: String, kind: ItemKind },
    Call(String),
}

pub(crate) const STREAM_FRAME: Duration = Duration::from_millis(100);

impl Live {
    fn stream_text(
        &mut self,
        core: &Core,
        thread_id: &str,
        id: String,
        kind: ItemKind,
        delta: &str,
    ) {
        self.streamed_chars += delta.len() as u64;
        report_estimate(core, thread_id, self, false);
        self.attempt_items.insert(id.clone());
        let entry = self.text.entry(id.clone()).or_default();
        entry.push_str(delta);
        let immediate = !self.published_text.contains(&id)
            && if kind == ItemKind::Assistant {
                !crate::hosted_search::without_markers(entry, true)
                    .trim()
                    .is_empty()
            } else {
                !entry.trim().is_empty()
            };
        self.mark_streamed(Streamed::Text { id, kind }, immediate);
    }

    fn clear_text(&mut self, id: &str) {
        self.text.remove(id);
        self.published_text.remove(id);
    }

    fn mark_streamed(&mut self, streamed: Streamed, immediate: bool) {
        if !self.streamed.contains(&streamed) {
            self.streamed.push(streamed);
        }
        if immediate {
            self.publish_at = Some(Instant::now());
        } else {
            self.publish_at
                .get_or_insert_with(|| Instant::now() + STREAM_FRAME);
        }
    }
}

fn publish_streamed(core: &Core, thread_id: &str, live: &mut Live) {
    live.publish_at = None;
    for streamed in std::mem::take(&mut live.streamed) {
        match streamed {
            Streamed::Text { id, kind } => {
                let Some(text) = live.text.get(&id) else {
                    continue;
                };
                let text = if kind == ItemKind::Assistant {
                    crate::hosted_search::without_markers(text, true)
                } else {
                    text.clone()
                };
                if !text.trim().is_empty() {
                    live.published_text.insert(id.clone());
                }
                ui_item(core, thread_id, id, kind, text, ItemState::Running);
            }
            Streamed::Call(id) => {
                let Some(call) = live.streaming_calls.get(&id) else {
                    continue;
                };
                let item = river_pilot_harness::Item::FunctionCall(call.clone());
                for ui in ui_items(thread_id, &item, &mut live.calls, false) {
                    live.attempt_items.insert(ui.id.clone());
                    emit(core, thread_id, RuntimeEvent::Item { item: Box::new(ui) });
                }
            }
        }
    }
}

/// One model call's timestamps: `requested_at` when the request was sent,
/// then the attempt that answered it (a discarded retry starts a new one).
#[derive(Default)]
pub(crate) struct CallTiming {
    requested_at: Option<String>,
    attempt_requested_at: Option<String>,
    attempts: u32,
    prefix: Option<river_pilot_harness::Prefix>,
    routing: Option<river_pilot_harness::Routing>,
    attempt: Option<Attempt>,
}

pub(crate) struct Attempt {
    response_id: String,
    started_at: String,
    first_item_at: Option<String>,
    first_visible_at: Option<String>,
}

/// Records the events of session `session`, which started at kill epoch
/// `epoch`, inside that session's `SESSION` scope: once a kill moves the
/// epoch, nothing it sends writes to the store (`record_event`, and the
/// epoch checks under the store lock in `forward_events`). Then
/// `finish_session` cleans up outside the scope.
fn external_session_blocked(core: &Core, store: &mut crate::store::Store, tid: &str) -> bool {
    let Ok((true, hs)) = EXTERNAL_SCOPE.try_with(Clone::clone) else {
        return false;
    };
    if hs.as_deref().is_some_and(|s| !s.is_live())
        || !store.is_running_external_team_turn(tid).unwrap_or(false)
    {
        return true;
    }
    let cfg = core.state.config.lock().team_sharing;
    let owner = crate::team_sharing::hosted_owner_check(core);
    !crate::team_sharing::authorize_external_team_turn_for_owner(
        &core.state.root,
        &cfg,
        store,
        tid,
        None,
        owner.as_ref().map(Option::as_deref),
    )
    .unwrap_or(false)
}

#[cfg(test)]
pub(crate) async fn forward(
    core: Core,
    thread_id: String,
    session: u64,
    epoch: u64,
    window: u64,
    trigger: u64,
    events: mpsc::Receiver<Event>,
) {
    forward_with(
        core, thread_id, session, epoch, window, trigger, events, false,
    )
    .await;
}

struct ClearLiveSession<'a>(&'a crate::store::LiveRunningItems, &'a str, u64);

impl Drop for ClearLiveSession<'_> {
    fn drop(&mut self) {
        self.0.clear_session(self.1, self.2);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn forward_with(
    core: Core,
    thread_id: String,
    session: u64,
    epoch: u64,
    window: u64,
    trigger: u64,
    events: mpsc::Receiver<Event>,
    external_team: bool,
) {
    let _clear_live = ClearLiveSession(&core.state.agent.live_running, &thread_id, session);
    let scope = (thread_id.clone(), epoch, Some(session));
    let mut live = SESSION
        .scope(
            scope,
            forward_events(
                core.clone(),
                thread_id.clone(),
                session,
                epoch,
                window,
                trigger,
                events,
                external_team,
            ),
        )
        .await;
    finish_session(&core, &thread_id, session, epoch, &mut live).await;
}

#[allow(clippy::too_many_arguments)]
async fn forward_events(
    core: Core,
    thread_id: String,
    session: u64,
    epoch: u64,
    window: u64,
    trigger: u64,
    mut events: mpsc::Receiver<Event>,
    external_team: bool,
) -> Live {
    let mut live = Live {
        window,
        trigger,
        context_estimate: 0,
        streamed_chars: 0,
        reported_chars: 0,
        text: HashMap::new(),
        calls: HashMap::new(),
        streaming_calls: HashMap::new(),
        attempt_items: std::collections::HashSet::new(),
        open_calls: Vec::new(),
        waiting_on_tools: false,
        call: CallTiming::default(),
        streamed: Vec::new(),
        publish_at: None,
        published_text: std::collections::HashSet::new(),
        outage: None,
        cut_off: false,
        started: HashMap::new(),
        read_input: None,
        exec_progress_at: HashMap::new(),
        exec_traces: HashMap::new(),
    };
    loop {
        if live.publish_at.is_some_and(|at| at <= Instant::now()) {
            publish_streamed(&core, &thread_id, &mut live);
        }
        let next = match live.publish_at {
            Some(at) => match timeout_at(at, events.recv()).await {
                Ok(next) => next,
                Err(_) => {
                    publish_streamed(&core, &thread_id, &mut live);
                    continue;
                }
            },
            None => events.recv().await,
        };
        let Some(event) = next else { break };
        if !matches!(
            event,
            Event::TextDelta { .. }
                | Event::ReasoningDelta { .. }
                | Event::ArgumentsDelta { .. }
                | Event::Answered(_)
                | Event::Raw(_)
        ) {
            publish_streamed(&core, &thread_id, &mut live);
        }
        if let Some(call) = record_call(&mut live.call, &event, crate::store::utc_now) {
            emit(&core, &thread_id, call);
        }
        let mut pictures = None;
        match event {
            Event::Retry { retry, discard } => {
                let discarded = if discard {
                    live.text.retain(|id, _| !live.attempt_items.contains(id));
                    live.published_text
                        .retain(|id| !live.attempt_items.contains(id));
                    live.calls.retain(|id, _| !live.attempt_items.contains(id));
                    live.streaming_calls.clear();
                    live.streamed_chars = 0;
                    live.reported_chars = 0;
                    live.attempt_items.drain().collect()
                } else {
                    live.attempt_items.clear();
                    Vec::new()
                };
                live.cut_off |= retry
                    .as_ref()
                    .is_some_and(|retry| retry.unreachable_since.is_some());
                let retry = retry.map(|retry| crate::model::ThreadRetry {
                    attempt: retry.attempt,
                    max_attempts: retry.max_attempts,
                    retry_at: (chrono::Utc::now()
                        + chrono::Duration::milliseconds(retry.delay.as_millis() as i64))
                    .to_rfc3339(),
                    reason: retry.reason,
                    unreachable_since: retry
                        .unreachable_since
                        .map(|since| chrono::DateTime::<chrono::Utc>::from(since).to_rfc3339()),
                    rate_limited_since: retry
                        .rate_limited_since
                        .map(|since| chrono::DateTime::<chrono::Utc>::from(since).to_rfc3339()),
                    provider: retry.provider,
                    model: retry.model,
                    busy_scope: retry.busy_scope,
                });
                emit(&core, &thread_id, RuntimeEvent::Retry { retry, discarded });
            }
            Event::Outage(outage) => {
                live.outage = Some(FailedOn::Gateway {
                    base_url: outage.base_url,
                    since: chrono::DateTime::<chrono::Utc>::from(outage.since).to_rfc3339(),
                    attempts: outage.attempts,
                });
            }
            Event::Persist {
                item,
                replace_tool_output,
                receipt,
            } => {
                let queued = Instant::now();
                let persisted = {
                    let mut store = core.state.store.lock();
                    if core.state.agent.kill_epoch(&thread_id) != epoch
                        || core.state.agent.is_session_fenced(&thread_id, session)
                        || (external_team
                            && external_session_blocked(&core, &mut store, &thread_id))
                    {
                        None
                    } else {
                        let locked = Instant::now();
                        let result = if replace_tool_output {
                            store
                                .event(
                                    &json!({"kind":"toolOutputCapture", "threadId":thread_id, "item":item}),
                                )
                                .with_context(|| {
                                    format!("Recording tool output capture for thread {thread_id}")
                                })
                                .map(|_| None)
                        } else {
                            persist_item(&mut store, &thread_id, &item)
                        };
                        Some((locked, result))
                    }
                };
                let Some((locked, result)) = persisted else {
                    debug!(%thread_id, "dropping a killed session's history item");
                    let _ = receipt.send(Ok(()));
                    continue;
                };
                let written = Instant::now();
                if written - queued > SLOW_PERSIST {
                    warn!(
                        %thread_id,
                        kind = item.kind_name(),
                        lock_ms = (locked - queued).as_millis(),
                        write_ms = (written - locked).as_millis(),
                        "recording a history item was slow"
                    );
                }
                match result {
                    Ok(Some(user)) => {
                        let _ = core.emit(
                            "river-pilot-event",
                            json!({"kind":"item","threadId":thread_id,"item":user}),
                        );
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let _ = receipt.send(Err(error));
                        continue;
                    }
                }
                if let river_pilot_harness::Item::Message(message) = &item
                    && let Some(id) = &message.id
                {
                    live.clear_text(id);
                }
                if let river_pilot_harness::Item::Reasoning(reasoning) = &item {
                    live.clear_text(&reasoning.id);
                }
                if is_placeholder(&item) {
                    let _ = receipt.send(Ok(()));
                    continue;
                }
                let running = live.open_calls.len();
                match &item {
                    river_pilot_harness::Item::FunctionCall(call) => {
                        live.streaming_calls
                            .remove(call.id.as_deref().unwrap_or(&call.call_id));
                        live.open_calls.push(call.call_id.clone());
                        live.started.insert(call.call_id.clone(), SystemTime::now());
                    }
                    river_pilot_harness::Item::FunctionCallOutput(output) => {
                        live.open_calls.retain(|id| id != &output.call_id);
                    }
                    _ => {}
                }
                let made = shell_pictures(&mut live, &item);
                if live.open_calls.len() != running {
                    emit_tools(&core, &thread_id, &live);
                }
                let ui = ui_items(&thread_id, &item, &mut live.calls, false);
                let viewed = ui.viewed.clone();
                if !external_team {
                    capture_assistant_markdown_images(&core, &thread_id, &ui.items).await;
                }
                let result = ui
                    .into_iter()
                    .try_for_each(|mut ui| {
                        if ui.kind == ItemKind::Tool
                            && ui.state == ItemState::Complete
                            && let Some(tool) = ui.tool.as_mut()
                            && let Some(trace) = live.exec_traces.remove(&ui.id)
                        {
                            tool.exec_trace = Some(trace);
                        }
                        try_emit(&core, &thread_id, RuntimeEvent::Item { item: Box::new(ui) })
                    })
                    .and_then(|()| {
                        viewed.as_ref().map_or(Ok(()), |viewed| {
                            record_viewed_image(&core, &thread_id, viewed)
                        })
                    });
                let _ = receipt.send(result);
                // Read after the receipt, so the session goes on meanwhile.
                pictures = made;
            }
            Event::Item(_) => {}
            Event::Reply { input_id, item_id } => emit(
                &core,
                &thread_id,
                RuntimeEvent::Reply {
                    input_id,
                    item_id: Some(item_id),
                },
            ),
            Event::ItemDone(item) => {
                if let river_pilot_harness::Item::FunctionCall(call) = &item {
                    live.streaming_calls.insert(
                        call.id.as_deref().unwrap_or(&call.call_id).to_owned(),
                        call.clone(),
                    );
                }
                let ui = ui_items(&thread_id, &item, &mut live.calls, false);
                if !external_team {
                    capture_assistant_markdown_images(&core, &thread_id, &ui.items).await;
                }
                for ui in ui {
                    live.attempt_items.insert(ui.id.clone());
                    live.clear_text(&ui.id);
                    emit(&core, &thread_id, RuntimeEvent::Item { item: Box::new(ui) });
                }
            }
            Event::ItemAdded(item) => match &item {
                river_pilot_harness::Item::Reasoning(reasoning) => {
                    live.clear_text(&reasoning.id);
                    live.attempt_items.insert(reasoning.id.clone());
                    ui_item(
                        &core,
                        &thread_id,
                        reasoning.id.clone(),
                        ItemKind::Reasoning,
                        String::new(),
                        ItemState::Running,
                    );
                }
                river_pilot_harness::Item::Message(message) if message.role == Role::Assistant => {
                    if let Some(id) = &message.id {
                        live.clear_text(id);
                        live.attempt_items.insert(id.clone());
                        ui_item(
                            &core,
                            &thread_id,
                            id.clone(),
                            ItemKind::Assistant,
                            String::new(),
                            ItemState::Running,
                        );
                    }
                }
                river_pilot_harness::Item::FunctionCall(call) => {
                    live.streaming_calls.insert(
                        call.id.as_deref().unwrap_or(&call.call_id).to_owned(),
                        call.clone(),
                    );
                    for ui in ui_items(&thread_id, &item, &mut live.calls, false) {
                        live.attempt_items.insert(ui.id.clone());
                        emit(&core, &thread_id, RuntimeEvent::Item { item: Box::new(ui) });
                    }
                }
                // A provider-hosted search shows as running until it finishes.
                river_pilot_harness::Item::Other(_) => {
                    for ui in ui_items(&thread_id, &item, &mut live.calls, false) {
                        live.attempt_items.insert(ui.id.clone());
                        emit(&core, &thread_id, RuntimeEvent::Item { item: Box::new(ui) });
                    }
                }
                _ => {}
            },
            Event::TextDelta { item_id, delta } => {
                live.stream_text(&core, &thread_id, item_id, ItemKind::Assistant, &delta);
            }
            Event::ReasoningDelta { item_id, delta } => {
                live.stream_text(&core, &thread_id, item_id, ItemKind::Reasoning, &delta);
            }
            Event::ArgumentsDelta { item_id, delta } => {
                live.streamed_chars += delta.len() as u64;
                report_estimate(&core, &thread_id, &mut live, false);
                let Some(call) = live.streaming_calls.get_mut(&item_id) else {
                    error!(%thread_id, %item_id, "tool arguments arrived without a matching call");
                    continue;
                };
                call.arguments.push_str(&delta);
                live.mark_streamed(Streamed::Call(item_id), false);
            }
            Event::Held { items, receipt } => {
                let mut store = core.state.store.lock();
                let recorded = if core.state.agent.kill_epoch(&thread_id) != epoch
                    || core.state.agent.is_session_fenced(&thread_id, session)
                {
                    Ok(())
                } else {
                    store
                        .event(&json!({"kind": HELD_MOVED, "threadId": thread_id, "items": items}))
                        .map(|_| ())
                        .with_context(|| format!("Recording held items for thread {thread_id}"))
                };
                drop(store);
                let _ = receipt.send(recorded);
            }
            Event::Folded {
                count,
                tick_id,
                receipt,
            } => {
                let mut store = core.state.store.lock();
                let recorded = if core.state.agent.kill_epoch(&thread_id) != epoch
                    || core.state.agent.is_session_fenced(&thread_id, session)
                {
                    Ok(())
                } else {
                    store
                        .event(&json!({
                            "kind": TICK_FOLDED,
                            "threadId": thread_id,
                            "count": count,
                            "tickId": tick_id,
                        }))
                        .map(|_| ())
                        .with_context(|| {
                            format!("Recording folded silent tick for thread {thread_id}")
                        })
                };
                drop(store);
                let _ = receipt.send(recorded);
            }
            Event::CompactionCall(call) => emit(&core, &thread_id, compaction_call(*call)),
            Event::ToolCall { .. } | Event::ToolResult { .. } => {}
            Event::Effect(effect) => emit(
                &core,
                &thread_id,
                match effect {
                    Effect::Edit {
                        path,
                        added,
                        removed,
                    } => RuntimeEvent::Edit {
                        path,
                        added,
                        removed,
                    },
                    Effect::Command { text, exit_code } => {
                        RuntimeEvent::Command { text, exit_code }
                    }
                    Effect::SkillRead { path } => RuntimeEvent::SkillRead { path },
                    Effect::ExecTrace {
                        call_id,
                        entries,
                        raw_nested_output_bytes,
                    } => {
                        live.exec_traces.insert(call_id.clone(), entries.clone());
                        RuntimeEvent::ExecTrace {
                            call_id,
                            entries,
                            raw_nested_output_bytes,
                        }
                    }
                },
            ),
            Event::ExecProgress {
                call_id,
                entries,
                emitted_preview,
            } => {
                let now = Instant::now();
                let should_emit = live
                    .exec_progress_at
                    .get(&call_id)
                    .is_none_or(|prev| now.duration_since(*prev) >= Duration::from_millis(80));
                if should_emit {
                    live.exec_progress_at.insert(call_id.clone(), now);
                    let _ = core.emit(
                        "river-pilot-event",
                        json!({
                            "kind": "execProgress",
                            "threadId": thread_id,
                            "callId": call_id,
                            "entries": entries,
                            "emittedPreview": emitted_preview,
                        }),
                    );
                }
            }
            Event::Usage(usage) => {
                emit(
                    &core,
                    &thread_id,
                    RuntimeEvent::Usage {
                        used: usage.total_tokens,
                        window,
                        trigger,
                        estimated: false,
                    },
                );
            }
            Event::Context(breakdown) => {
                live.context_estimate = breakdown.system
                    + breakdown.project_docs
                    + breakdown.skills
                    + breakdown.tools
                    + breakdown.summary
                    + breakdown.conversation;
                live.streamed_chars = 0;
                live.reported_chars = 0;
                emit(&core, &thread_id, RuntimeEvent::Context { breakdown });
                report_estimate(&core, &thread_id, &mut live, true);
            }
            Event::WaitingOnTools(waiting) => {
                live.waiting_on_tools = waiting;
                emit_tools(&core, &thread_id, &live);
                if waiting
                    && core.state.agent.kill_epoch(&thread_id) == epoch
                    && !core.state.agent.is_session_fenced(&thread_id, session)
                {
                    drop(crate::next_message::prefetch(&core, &thread_id));
                }
            }
            Event::Compacting(compacting) => {
                emit(&core, &thread_id, RuntimeEvent::Compacting { compacting });
            }
            Event::Compacted(items) => {
                // Never persist a redacted external-team compaction snapshot
                // into the thread's authoritative owner history.
                if !external_team {
                    emit(&core, &thread_id, compaction_snapshot(&items));
                    emit(&core, &thread_id, RuntimeEvent::Compacted);
                    ui_item(
                        &core,
                        &thread_id,
                        format!("compaction-{}", uuid::Uuid::new_v4()),
                        ItemKind::Compaction,
                        "Context compacted".to_owned(),
                        ItemState::Complete,
                    );
                }
            }
            Event::Deferred(id) => {
                let deferred = {
                    let mut store = core.state.store.lock();
                    if core.state.agent.kill_epoch(&thread_id) != epoch
                        || core.state.agent.is_session_fenced(&thread_id, session)
                        || (external_team
                            && external_session_blocked(&core, &mut store, &thread_id))
                    {
                        continue;
                    }
                    store.defer_queued(&thread_id, &id)
                };
                if let Err(error) = deferred.and_then(|()| crate::queue::emit(&core, &thread_id)) {
                    crate::errors::internal(
                        &core,
                        Some(&thread_id),
                        &format!("Message {id} could not return to the queue"),
                        &error,
                    );
                }
            }
            Event::Accepted(id) => {
                emit(
                    &core,
                    &thread_id,
                    RuntimeEvent::Status {
                        status: Status::Running,
                        turn: true,
                        failed_on: None,
                    },
                );
                if let Err(error) = crate::queue::emit(&core, &thread_id) {
                    error!(%error, %id, "publishing accepted queue message");
                }
                if let Err(error) = await_read(&core, &thread_id, &id) {
                    crate::errors::internal(
                        &core,
                        Some(&thread_id),
                        &format!("Marking message {id} unread"),
                        &error,
                    );
                }
            }
            Event::Status(status) => {
                if core.state.agent.is_session_fenced(&thread_id, session) {
                    continue;
                }
                // The counts as the turn ended, before this applies it: a
                // Stop after them cancels the queue's next delivery below.
                let epochs = core.state.agent.epochs(&thread_id);
                if status != HarnessStatus::Running {
                    live.text.clear();
                    live.published_text.clear();
                    end_streaming_calls(&core, &thread_id, &mut live);
                    // The session outlives the turn; its pages do not.
                    crate::hosted_search::forget_pages(&mut live.calls);
                }
                let pause = match status {
                    HarnessStatus::Stopped => true,
                    HarnessStatus::Failed => core
                        .state
                        .store
                        .lock()
                        .thread(&thread_id)
                        .is_ok_and(|thread| thread.persistent.is_none()),
                    HarnessStatus::Running | HarnessStatus::Idle => false,
                };
                let paused = pause.then(|| {
                    let mut store = core.state.store.lock();
                    if core.state.agent.kill_epoch(&thread_id) != epoch
                        || core.state.agent.is_session_fenced(&thread_id, session)
                        || (external_team
                            && external_session_blocked(&core, &mut store, &thread_id))
                    {
                        return Ok(());
                    }
                    store.pause_queue(&thread_id)
                });
                if let Some(Err(error)) = paused {
                    error!(%error, "pausing message queue");
                }
                let mapped = match status {
                    HarnessStatus::Running => Status::Running,
                    HarnessStatus::Idle | HarnessStatus::Stopped => Status::Idle,
                    HarnessStatus::Failed => Status::Failed,
                };
                let failed_on = live.outage.take().filter(|_| mapped == Status::Failed);
                if mapped == Status::Idle
                    && !core.state.agent.is_session_fenced(&thread_id, session)
                {
                    crate::pr_report::prefetch_reply(&core, &thread_id).await;
                }
                emit(
                    &core,
                    &thread_id,
                    RuntimeEvent::Status {
                        status: mapped,
                        turn: false,
                        failed_on: failed_on.clone(),
                    },
                );
                if core.state.agent.is_session_fenced(&thread_id, session) {
                    continue;
                }
                if let Some(FailedOn::Gateway { base_url, .. }) = failed_on {
                    crate::gateway::watch(&core, base_url);
                }
                if status == HarnessStatus::Stopped {
                    core.state.agent.acknowledge_stop(&thread_id);
                }
                if status == HarnessStatus::Idle
                    && core.state.agent.kill_epoch(&thread_id) == epoch
                    && !core.state.agent.is_session_fenced(&thread_id, session)
                {
                    crate::queue::advance(
                        &core,
                        &thread_id,
                        None,
                        crate::queue::Delivery::Queue,
                        epochs,
                    );
                    drop(crate::next_message::prefetch(&core, &thread_id));
                }
                if mapped != Status::Running {
                    crate::git::observe_head(&core, &thread_id).await;
                }
            }
            Event::Error(message) => {
                ui_item(
                    &core,
                    &thread_id,
                    format!("error-{}", uuid::Uuid::new_v4()),
                    ItemKind::Error,
                    message,
                    ItemState::Complete,
                );
            }
            Event::Delivered { input_id } => {
                if let Some(id) = input_id
                    && live.read_input.as_ref() != Some(&id)
                {
                    if let Err(error) = mark_read(&core, &thread_id, &id) {
                        crate::errors::internal(
                            &core,
                            Some(&thread_id),
                            &format!("Marking message {id} read"),
                            &error,
                        );
                    }
                    live.read_input = Some(id);
                }
            }
            Event::Answered(_) => {
                if std::mem::take(&mut live.cut_off) {
                    crate::gateway::ask_now(&core);
                }
            }
            Event::Raw(_) => {}
        }
        if let Some(pictures) = pictures {
            // Off this loop: the thread's next events never wait on the disk.
            let (core, thread_id) = (core.clone(), thread_id.clone());
            tokio::spawn(async move { record_made_images(&core, &thread_id, pictures).await });
        }
    }
    publish_streamed(&core, &thread_id, &mut live);
    live
}

/// Snapshots inline Markdown images from completed assistant items before they
/// are emitted so peers (including previews retrying when streaming ends on
/// `Event::ItemDone`) find the capture already on disk.
async fn capture_assistant_markdown_images(
    core: &Core,
    thread_id: &str,
    items: &[crate::model::Item],
) {
    let markdown_images: Vec<String> = items
        .iter()
        .filter(|entry| {
            entry.kind == ItemKind::Assistant && crate::markdown_images::has_candidate(&entry.text)
        })
        .map(|entry| entry.text.clone())
        .collect();
    if !markdown_images.is_empty() {
        crate::markdown_images::capture(core, thread_id, markdown_images).await;
    }
}

fn utc_time(time: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time)
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

pub(crate) fn compaction_call(call: river_pilot_harness::compaction::SummaryCall) -> RuntimeEvent {
    RuntimeEvent::Call {
        response_id: call.response_id,
        requested_at: Some(utc_time(call.requested_at)),
        attempt_requested_at: call.attempt_requested_at.map(utc_time),
        started_at: utc_time(call.started_at.unwrap_or(call.completed_at)),
        first_item_at: call.first_item_at.map(utc_time),
        first_visible_at: call.first_visible_at.map(utc_time),
        completed_at: utc_time(call.completed_at),
        attempts: (call.attempts > 1).then_some(call.attempts),
        usage: call.usage,
        routing: call.routing.map(Box::new),
        request_hash: Some(call.request_hash),
        prefix_hash: call.prefix_hash,
        compaction: true,
    }
}

pub(crate) fn record_call(
    call: &mut CallTiming,
    event: &Event,
    now: impl FnOnce() -> String,
) -> Option<RuntimeEvent> {
    match event {
        Event::Context(breakdown) => {
            call.requested_at = Some(now());
            call.attempt_requested_at = None;
            call.attempts = 1;
            call.prefix = Some(breakdown.prefix.clone());
            call.routing = None;
            call.attempt = None;
        }
        Event::Answered(routing) => {
            let mut routing = routing.clone();
            if let Some(sent_at) = routing.sent_at.take() {
                call.attempt_requested_at = Some(utc_time(sent_at));
            }
            let auth_resends = std::mem::take(&mut routing.auth_resends);
            call.attempts = call.attempts.max(1).saturating_add(auth_resends);
            call.routing = Some(routing);
        }
        Event::Usage(usage) => {
            let attempt = call.attempt.take()?;
            let prefix = call.prefix.take().unwrap_or_default();
            let attempts = std::mem::take(&mut call.attempts);
            return Some(RuntimeEvent::Call {
                response_id: attempt.response_id,
                requested_at: call.requested_at.take(),
                attempt_requested_at: call.attempt_requested_at.take(),
                started_at: attempt.started_at,
                first_item_at: attempt.first_item_at,
                first_visible_at: attempt.first_visible_at,
                completed_at: now(),
                attempts: (attempts > 1).then_some(attempts),
                usage: usage.clone(),
                routing: call.routing.take().map(Box::new),
                request_hash: Some(prefix.request_hash).filter(|hash| !hash.is_empty()),
                prefix_hash: prefix.prefix_hash,
                compaction: false,
            });
        }
        Event::Retry { discard: true, .. } => {
            call.routing = None;
            call.attempt_requested_at = None;
            call.attempt = None;
            call.attempts = call.attempts.max(1).saturating_add(1);
        }
        Event::TextDelta { delta, .. } | Event::ArgumentsDelta { delta, .. }
            if !delta.is_empty() =>
        {
            if let Some(attempt) = call.attempt.as_mut()
                && attempt.first_visible_at.is_none()
            {
                attempt.first_visible_at = Some(now());
            }
        }
        Event::ItemAdded(item) if river_pilot_harness::responses::is_visible_added(item) => {
            if let Some(attempt) = call.attempt.as_mut()
                && attempt.first_visible_at.is_none()
            {
                attempt.first_visible_at = Some(now());
            }
        }
        Event::ItemDone(item) if river_pilot_harness::responses::is_visible_done(item) => {
            if let Some(attempt) = call.attempt.as_mut()
                && attempt.first_visible_at.is_none()
            {
                attempt.first_visible_at = Some(now());
            }
        }
        Event::Raw(payload) => {
            let kind = payload["type"]
                .as_str()
                .or_else(|| payload["event_type"].as_str());
            let response_id = match kind {
                Some("response.created") => Some(
                    payload["response"]["id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                ),
                Some("message_start") => Some(
                    payload["message"]["id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                ),
                Some("interaction.created") => Some(
                    payload["interaction"]["id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                ),
                // Chat Completions has no opening event: every chunk names
                // the completion, so the first one starts the attempt.
                _ if payload["object"] == river_pilot_harness::chat::CHUNK => payload["id"]
                    .as_str()
                    .filter(|id| {
                        call.attempt
                            .as_ref()
                            .is_none_or(|attempt| attempt.response_id != *id)
                    })
                    .map(str::to_owned),
                _ => None,
            };
            if let Some(response_id) = response_id {
                let at = now();
                let first_item_at =
                    river_pilot_harness::responses::starts_item(payload).then(|| at.clone());
                call.attempt = Some(Attempt {
                    response_id,
                    started_at: at,
                    first_item_at,
                    first_visible_at: None,
                });
            } else if river_pilot_harness::responses::starts_item(payload)
                && let Some(attempt) = call.attempt.as_mut()
                && attempt.first_item_at.is_none()
            {
                attempt.first_item_at = Some(now());
            }
        }
        _ => {}
    }
    None
}

/// Marks user message `id`, which the session just took, as one this daemon
/// will mark read (`Item::awaits_read`).
fn await_read(core: &Core, thread_id: &str, id: &str) -> Result<()> {
    let Some(stored) = core.state.store.lock().item(thread_id, id)? else {
        return Ok(());
    };
    let mut item: Item = serde_json::from_value(stored).context("decoding the message")?;
    if item.kind != ItemKind::User || item.awaits_read || item.read_at.is_some() {
        return Ok(());
    }
    item.awaits_read = true;
    try_emit(
        core,
        thread_id,
        RuntimeEvent::Item {
            item: Box::new(item),
        },
    )
}

/// The user messages `mark_read` marks for message `?2` of thread `?1`: it
/// and every earlier message still awaiting its read mark (`awaitsRead = true`,
/// `readAt IS NULL`). Queries the trigger-maintained `thread_unread_items`
/// table (plus a PK lookup for `?2` itself when `awaitsRead` was absent on an
/// older daemon's message) so autonomous threads with thousands of tool items
/// between human messages never scan `items_thread_seq`.
pub(crate) const UNREAD_THROUGH: &str = "SELECT i.body
    FROM thread_unread_items u
    CROSS JOIN items i
    WHERE u.thread_id=?1
      AND u.seq<=(SELECT seq FROM items WHERE thread_id=?1 AND id=?2)
      AND i.thread_id=u.thread_id
      AND i.id=u.item_id
      AND json_extract(i.body,'$.kind')='user'
      AND json_extract(i.body,'$.readAt') IS NULL
    UNION ALL
    SELECT i.body
    FROM items i
    WHERE i.thread_id=?1
      AND i.id=?2
      AND json_extract(i.body,'$.kind')='user'
      AND json_extract(i.body,'$.readAt') IS NULL
      AND NOT EXISTS(SELECT 1 FROM thread_unread_items WHERE thread_id=?1 AND item_id=?2)";

/// Fallback used while an upgraded store's online backfill of
/// `thread_unread_items` is still in progress. A read mark covers every message
/// before it, so none awaits before the newest read message (excluding a fork's
/// `originThreadId` copies, which copy earlier messages as they were when the
/// fork point was taken).
pub(crate) const UNREAD_THROUGH_LEGACY: &str =
    "WITH target(seq) AS (SELECT seq FROM items WHERE thread_id=?1 AND id=?2)
    SELECT body FROM items INDEXED BY items_thread_seq
    WHERE thread_id=?1 AND seq<=(SELECT seq FROM target)
        AND seq>coalesce((SELECT seq FROM items INDEXED BY items_thread_seq
            WHERE thread_id=?1 AND seq<(SELECT seq FROM target)
                AND json_extract(body,'$.kind')='user' AND json_extract(body,'$.readAt') IS NOT NULL
                AND json_extract(body,'$.originThreadId') IS NULL
            ORDER BY seq DESC LIMIT 1),-1)
        AND json_extract(body,'$.kind')='user' AND (json_extract(body,'$.awaitsRead') OR id=?2)
        AND json_extract(body,'$.readAt') IS NULL";

/// Records when the endpoint answered the first model request carrying user
/// message `id` (`Item::read_at`) on it and on every earlier message awaiting
/// it, since that request carried them too.
fn mark_read(core: &Core, thread_id: &str, id: &str) -> Result<()> {
    let unread = {
        let reader = core.state.reader.lock();
        let query = if reader.thread_unread_items_global_done()? {
            UNREAD_THROUGH
        } else {
            UNREAD_THROUGH_LEGACY
        };
        crate::store::rows(&reader.conn, query, rusqlite::params![thread_id, id])?
    };
    let now = crate::store::utc_now();
    for stored in unread {
        let mut item: Item = serde_json::from_value(stored).context("decoding a message")?;
        item.read_at = Some(now.clone());
        // A refusal never delivers the input. Only name the message that
        // triggered this delivery, not earlier messages it also carried.
        if item.id == id
            && !item.text.trim().is_empty()
            && core.state.store.lock().thread(thread_id)?.untitled
        {
            crate::title::spawn(core.clone(), thread_id.to_owned(), item.text.clone());
        }
        try_emit(
            core,
            thread_id,
            RuntimeEvent::Item {
                item: Box::new(item),
            },
        )?;
    }
    Ok(())
}

fn emit_tools(core: &Core, thread_id: &str, live: &Live) {
    emit(
        core,
        thread_id,
        RuntimeEvent::Tools {
            running: live.open_calls.clone(),
            waiting: live.waiting_on_tools,
        },
    );
}

fn end_streaming_calls(core: &Core, thread_id: &str, live: &mut Live) {
    for (_, call) in live.streaming_calls.drain() {
        let item = river_pilot_harness::Item::FunctionCall(call.clone());
        for mut ui in ui_items(thread_id, &item, &mut live.calls, false) {
            ui.state = ItemState::Complete;
            ui.tool = Some(tool_info(
                &call.name,
                &call.arguments,
                Some("Tool call ended before execution.".to_owned()),
            ));
            emit(core, thread_id, RuntimeEvent::Item { item: Box::new(ui) });
        }
    }
}

/// Runs once per session, after its loop is gone. Unless a newer session
/// owns the thread, whatever the loop left unfinished is settled here, so no
/// busy status, running tool card, or `sending` queued message outlives the
/// session that owned it.
#[cfg(test)]
pub(crate) async fn finish_idle_session_for_test(core: &Core, thread_id: &str, epoch: u64) {
    finish_session(core, thread_id, 0, epoch, &mut Live::default()).await;
}

/// Cleans up after session `session` ends, outside its `SESSION` scope:
/// what it writes only settles the session's own leftovers. Its
/// `Disconnected` is fenced by the session's kill epoch `epoch`.
async fn finish_session(core: &Core, thread_id: &str, session: u64, epoch: u64, live: &mut Live) {
    let state = &core.state;
    let _clear_live = ClearLiveSession(&state.agent.live_running, thread_id, session);
    state.agent.histories_freed.fetch_add(1, Ordering::SeqCst);
    state.agent.acknowledge_stop(thread_id);
    if state.agent.shutting_down() {
        debug!(%thread_id, session, "agent session ended by shutdown");
        return;
    }
    #[cfg(test)]
    gate_hook::run(thread_id, "finish");
    let _delivery = match state.agent.lock_delivery(thread_id).await {
        Ok(guard) => guard,
        Err(error) => {
            error!(%thread_id, %error, "finishing agent session");
            return;
        }
    };
    let replaced = {
        let gate = state.agent.start_gate(thread_id);
        let _starting = gate.lock();
        let mut handles = state.agent.handles.lock();
        // A shutdown that began since the check above has ended the sessions,
        // a replacement of this one among them, keeping its thread Running for
        // the next launch: with none left, this cannot tell a replacement from
        // none, and leaves the thread to shutdown. `shutdown` sets its flag in
        // the hold of this lock that empties them.
        if state.agent.shutting_down() {
            debug!(%thread_id, session, "agent session ended before shutdown");
            return;
        }
        match handles.get(thread_id) {
            Some((handle, _)) if handle.session() == session => {
                handles.remove(thread_id);
                false
            }
            current => current.is_some(),
        }
    };
    debug!(%thread_id, session, replaced, "agent session finished");
    if replaced {
        return;
    }
    let fenced = state.agent.is_session_fenced(thread_id, session);
    #[cfg(test)]
    gate_hook::run(thread_id, "finish-decided");
    end_streaming_calls(core, thread_id, live);
    let unfinished = std::mem::take(&mut live.open_calls);
    if !unfinished.is_empty() || live.waiting_on_tools {
        live.waiting_on_tools = false;
        emit_tools(core, thread_id, live);
    }
    for call_id in unfinished {
        let (name, arguments) = live
            .calls
            .get(&call_id)
            .map(|call| (call.name.clone(), call.arguments.clone()))
            .unwrap_or_else(|| (call_id.clone(), "{}".to_owned()));
        let mut item = Item {
            id: call_id,
            thread_id: thread_id.to_owned(),
            kind: ItemKind::Tool,
            text: format!("{name} {arguments}"),
            state: ItemState::Complete,
            request: None,
            tool: None,
            at: None,
            done_at: None,
            attachments: Vec::new(),
            answer_to: None,
            message: None,
            from: None,
            interrupted_at: None,
            display: Default::default(),
            notification: false,
            answers: None,
            needs: Vec::new(),
            reply: false,
            reply_to: None,
            unacked: None,
            scheduled: false,
            to: None,
            peer: None,
            awaits_read: false,
            read_at: None,
        };
        item.tool = Some(tool_info(
            &name,
            &arguments,
            Some("Tool call ended because the agent session ended.".to_owned()),
        ));
        emit(
            core,
            thread_id,
            RuntimeEvent::Item {
                item: Box::new(item),
            },
        );
    }
    if fenced {
        return;
    }
    if let Err(error) = state.store.lock().release_sending(thread_id) {
        error!(%thread_id, %error, "releasing undelivered queued messages");
    }
    if let Err(error) = crate::queue::emit(core, thread_id) {
        error!(%thread_id, %error, "publishing queue after agent session ended");
    }
    // The last check, and the Disconnected it writes, in one hold of the
    // handles lock (`unless_turn_live`), which a session's registration and
    // shutdown also hold (see `handles`): a session registered since this
    // cleanup found itself not replaced (a peer wake's, which takes no
    // delivery lock) runs a later turn, and one that shutdown has ended since
    // reads here as the flag. Either way the thread's mark is that turn's,
    // not this session's.
    let disconnected = SESSION.sync_scope((thread_id.to_owned(), epoch, Some(session)), || {
        let store = state.store.lock();
        // Both locks are released when this returns, before a failure is
        // reported: reporting takes the store's lock.
        let result =
            state
                .agent
                .unless_turn_live(store, &_delivery, thread_id, LiveSession::Any, |store| {
                    if state.agent.kill_epoch(thread_id) != epoch
                        || state.agent.is_session_fenced(thread_id, session)
                    {
                        return Ok(None);
                    }
                    if store.thread(thread_id)?.status.busy() {
                        state.agent.resolve_all(thread_id, false);
                    }
                    record_locked(
                        core,
                        store,
                        thread_id,
                        true,
                        Status::busy,
                        Prepared::new(
                            thread_id,
                            RuntimeEvent::Status {
                                status: Status::Disconnected,
                                turn: false,
                                failed_on: None,
                            },
                        ),
                    )
                });
        let recorded = match result {
            Ok(written) => written.flatten(),
            Err(error) if error.is::<crate::store::Deleted>() => {
                debug!(%thread_id, "dropping activity for a deleted thread");
                None
            }
            Err(error) => {
                crate::errors::internal(
                    core,
                    Some(thread_id),
                    "Recording agent activity failed",
                    &error,
                );
                None
            }
        };
        let Some(recorded) = recorded else {
            return false;
        };
        publish_recorded(core, thread_id, recorded);
        true
    });
    if disconnected {
        ui_item(
            core,
            thread_id,
            format!("error-{}", uuid::Uuid::new_v4()),
            ItemKind::Error,
            "The agent session ended before finishing its turn. Send a message to start a new one."
                .to_owned(),
            ItemState::Complete,
        );
    }
}

/// Keeps the context meter live between responses: the request estimate at
/// call time, then every few thousand streamed characters until the real
/// usage arrives.
fn report_estimate(core: &Core, thread_id: &str, live: &mut Live, force: bool) {
    const STEP_CHARS: u64 = 6_000;
    if !force && live.streamed_chars < live.reported_chars + STEP_CHARS {
        return;
    }
    live.reported_chars = live.streamed_chars;
    emit(
        core,
        thread_id,
        RuntimeEvent::Usage {
            used: live.context_estimate + live.streamed_chars / 4,
            window: live.window,
            trigger: live.trigger,
            estimated: true,
        },
    );
}

/// A tool call the transcript has seen, keyed by call ID in `ui_items`'
/// map so its output can be labeled with the call's name and arguments.
#[derive(Clone, Debug, Default)]
pub struct ToolCall {
    pub name: String,
    pub arguments: String,
    /// The call's output has been recorded and the executor attached an
    /// image to the next message; that message belongs to this call.
    pub awaiting_image: bool,
}

/// An image a tool call handed the model, to keep with the call's
/// transcript item. The source file may change or vanish later; this copy
/// is what the model saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewedImage {
    pub call_id: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

impl ViewedImage {
    /// The file name under the thread's captures directory. The call ID is
    /// the provider's and may hold anything, so the name is its hash: no
    /// separators, no traversal, still one file per call. The extension
    /// lets the workspace pane and `read_image` treat it as the image it is.
    pub fn file_name(&self) -> String {
        use sha2::Digest;
        let extension = match self.media_type.as_str() {
            "image/jpeg" => "jpeg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => "png",
        };
        let digest = sha2::Sha256::digest(self.call_id.as_bytes());
        format!("view-{}.{extension}", hex::encode(&digest[..16]))
    }

    /// The transcript attachment for the copy saved at `path`.
    pub fn attachment(&self, path: &Path) -> crate::model::Attachment {
        crate::model::Attachment {
            path: path.to_string_lossy().into_owned(),
            name: self.file_name(),
            media_type: self.media_type.clone(),
        }
    }
}

/// `ui_items`' result: the transcript items for a history item, plus any
/// image a tool call attached that the caller should save beside the
/// thread and record on the call's item.
pub struct UiItems {
    pub items: Vec<Item>,
    pub viewed: Option<ViewedImage>,
}

impl IntoIterator for UiItems {
    type Item = Item;
    type IntoIter = std::vec::IntoIter<Item>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

pub fn ui_items(
    thread_id: &str,
    item: &river_pilot_harness::Item,
    calls: &mut HashMap<String, ToolCall>,
    include_user: bool,
) -> UiItems {
    let viewed = viewed_image(item, calls);
    let items = transcript_items(thread_id, item, calls, include_user);
    UiItems { items, viewed }
}

/// The image a `view_image` call attached, when `item` is the user message
/// the executor records right after that call's output.
fn viewed_image(
    item: &river_pilot_harness::Item,
    calls: &mut HashMap<String, ToolCall>,
) -> Option<ViewedImage> {
    let river_pilot_harness::Item::Message(message) = item else {
        return None;
    };
    if message.role != river_pilot_harness::item::Role::User || message.content.is_empty() {
        return None;
    }
    let image_url = message
        .content
        .iter()
        .map(|part| match part {
            river_pilot_harness::item::Content::InputImage { image_url } => {
                Some(image_url.as_str())
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .next()?;
    let (call_id, call) = calls.iter_mut().find(|(_, call)| call.awaiting_image)?;
    call.awaiting_image = false;
    let (meta, data) = image_url.strip_prefix("data:")?.split_once(',')?;
    let media_type = meta.strip_suffix(";base64")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    Some(ViewedImage {
        call_id: call_id.clone(),
        media_type: media_type.to_owned(),
        bytes,
    })
}

fn transcript_items(
    thread_id: &str,
    item: &river_pilot_harness::Item,
    calls: &mut HashMap<String, ToolCall>,
    include_user: bool,
) -> Vec<Item> {
    let make = |id: String, kind: ItemKind, text: String, state: ItemState| Item {
        id,
        thread_id: thread_id.to_owned(),
        kind,
        text,
        state,
        request: None,
        tool: None,
        at: None,
        done_at: None,
        attachments: Vec::new(),
        answer_to: None,
        message: None,
        from: None,
        interrupted_at: None,
        display: Default::default(),
        notification: false,
        answers: None,
        needs: Vec::new(),
        reply: false,
        reply_to: None,
        unacked: None,
        scheduled: false,
        to: None,
        peer: None,
        awaits_read: false,
        read_at: None,
    };
    match item {
        river_pilot_harness::Item::Message(message) => {
            let id = message
                .id
                .clone()
                .unwrap_or_else(|| format!("msg-{}", uuid::Uuid::new_v4()));
            if let Some(text) = item.assistant_text() {
                let text = crate::hosted_search::with_sources(text, message, calls);
                return vec![make(id, ItemKind::Assistant, text, ItemState::Complete)];
            }
            if include_user && message.role == river_pilot_harness::item::Role::User {
                // A replayed history is many turns through one `calls`.
                crate::hosted_search::forget_pages(calls);
                let text = message
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        river_pilot_harness::item::Content::InputText { text, .. } => {
                            Some(text.as_str())
                        }
                        river_pilot_harness::item::Content::InputImage { .. } => Some("[image]"),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.trim().is_empty() {
                    return vec![make(id, ItemKind::User, text, ItemState::Complete)];
                }
            }
            Vec::new()
        }
        river_pilot_harness::Item::Reasoning(reasoning) => vec![make(
            reasoning.id.clone(),
            ItemKind::Reasoning,
            reasoning.text(),
            ItemState::Complete,
        )],
        river_pilot_harness::Item::FunctionCall(call) => {
            calls.insert(
                call.call_id.clone(),
                ToolCall {
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    awaiting_image: false,
                },
            );
            let mut item = make(
                call.call_id.clone(),
                ItemKind::Tool,
                format!("{} {}", call.name, call.arguments),
                ItemState::Running,
            );
            item.tool = Some(tool_info(&call.name, &call.arguments, None));
            vec![item]
        }
        river_pilot_harness::Item::FunctionCallOutput(output) => {
            let (name, args) = match calls.get_mut(&output.call_id) {
                Some(call) => {
                    // The executor attaches a viewed image as the next
                    // message; a failed view attaches nothing.
                    call.awaiting_image = call.name == "view_image" && !output.is_error;
                    (call.name.clone(), call.arguments.clone())
                }
                None => (output.call_id.clone(), "{}".to_owned()),
            };
            let mut item = make(
                output.call_id.clone(),
                ItemKind::Tool,
                format!("{name} {args}\n{}", output.output),
                ItemState::Complete,
            );
            let mut tool = tool_info(&name, &args, Some(output.output.clone()));
            tool.exit_code = output.exit_code;
            item.tool = Some(tool);
            vec![item]
        }
        river_pilot_harness::Item::Other(other) => {
            let Some(tool) = crate::hosted_search::hosted_tool(other, calls) else {
                return Vec::new();
            };
            let state = if tool.complete {
                ItemState::Complete
            } else {
                ItemState::Running
            };
            let text = format!("{} {}", tool.name, tool.arguments);
            let mut item = make(tool.id, ItemKind::Tool, text, state);
            item.tool = Some(tool_info(&tool.name, &tool.arguments, tool.output));
            vec![item]
        }
    }
}

fn tool_info(name: &str, arguments: &str, output: Option<String>) -> crate::model::ToolInfo {
    crate::model::ToolInfo {
        name: name.to_owned(),
        arguments: serde_json::from_str(arguments).unwrap_or_else(|_| json!(arguments)),
        output,
        exit_code: None,
        exec_trace: None,
    }
}

pub(crate) fn ui_item(
    core: &Core,
    thread_id: &str,
    id: String,
    kind: ItemKind,
    text: String,
    state: ItemState,
) {
    emit(
        core,
        thread_id,
        RuntimeEvent::Item {
            item: plain_item(thread_id, id, kind, text, state).into(),
        },
    );
}

/// An item of River Pilot's own in thread `thread_id`'s transcript, with nothing
/// but its kind, text and state (`ui_item`).
fn plain_item(thread_id: &str, id: String, kind: ItemKind, text: String, state: ItemState) -> Item {
    Item {
        id,
        thread_id: thread_id.to_owned(),
        kind,
        text,
        state,
        request: None,
        tool: None,
        at: None,
        done_at: None,
        attachments: Vec::new(),
        answer_to: None,
        message: None,
        from: None,
        interrupted_at: None,
        display: Default::default(),
        notification: false,
        answers: None,
        needs: Vec::new(),
        reply: false,
        reply_to: None,
        unacked: None,
        scheduled: false,
        to: None,
        peer: None,
        awaits_read: false,
        read_at: None,
    }
}

/// Event kind for scratchpad and thread-instruction copies in the model
/// history. Readers that predate it skip the kind and inject the current
/// text from the thread row themselves, so a rollback never replays a copy
/// as current.
pub const DURABLE_ITEM: &str = "durableItem";

/// Event kind for a memory layer copy (`Durable::Memories`) in the model
/// history. Its own kind, apart from `DURABLE_ITEM`, so a build that
/// predates memory skips the copy instead of replaying it as a plain
/// developer message it could never supersede.
pub const MEMORY_ITEM: &str = "memoryItem";

/// Event kind for a workspace binding copy (`Durable::Workspace`) in the model
/// history. Its own kind, apart from `DURABLE_ITEM`, so a build that predates
/// durable workspace items skips the copy instead of replaying a stale path
/// beside the `Workspace:` line in its own system prompt.
pub const WORKSPACE_ITEM: &str = "workspaceItem";

/// Event kind for a `RUNNING_PLACEHOLDER` output: the bytes the model saw
/// while its call ran. Readers that predate it skip the kind and repair the
/// call themselves, so a rollback never replays a call as still running.
pub const PLACEHOLDER_ITEM: &str = "placeholderItem";

/// Event kind for a provider-hosted tool record (`web_search_call`,
/// Anthropic server blocks, the pause marker). Readers that predate it skip
/// the kind, so a rollback never forwards a record another provider rejects.
pub const HOSTED_ITEM: &str = "hostedItem";

/// Event kind that moves items recorded while the model sampled after that
/// response's items, as `river_pilot_harness::HeldItem::move_to_end` does in the
/// coordinator. Readers that predate it keep the items where they were
/// recorded, which is how those readers ordered them.
pub const HELD_MOVED: &str = "heldMoved";

/// Event kind recording that a zero-effect silent tick was folded from the
/// tail of model history. Readers that predate it skip the kind and replay
/// the silent tick as an ordinary turn, keeping rollback safe.
pub const TICK_FOLDED: &str = "tickFolded";

/// The persisted compaction snapshot. `items` holds no hosted record, since
/// readers that predate `HOSTED_ITEM` replay it as it is; `full` keeps the
/// whole ordered snapshot for current readers when the two differ.
pub(crate) fn compaction_snapshot(items: &[river_pilot_harness::Item]) -> RuntimeEvent {
    let value =
        |item: &river_pilot_harness::Item| serde_json::to_value(item).unwrap_or(Value::Null);
    let compatible: Vec<Value> = items
        .iter()
        .filter(|item| !is_hosted(item))
        .map(value)
        .collect();
    let full = (compatible.len() != items.len()).then(|| items.iter().map(value).collect());
    RuntimeEvent::Compaction {
        items: compatible,
        full,
    }
}

/// Whether `item` is a copy of the memory layer (`Durable::Memories`).
pub(crate) fn is_memory_copy(item: &river_pilot_harness::Item) -> bool {
    river_pilot_harness::context::Durable::Memories
        .body(item)
        .is_some()
}

/// Whether `item` is a copy of the workspace binding (`Durable::Workspace`).
pub(crate) fn is_workspace_copy(item: &river_pilot_harness::Item) -> bool {
    river_pilot_harness::context::Durable::Workspace
        .body(item)
        .is_some()
}

pub(crate) fn is_hosted(item: &river_pilot_harness::Item) -> bool {
    matches!(item, river_pilot_harness::Item::Other(other)
        if river_pilot_harness::hosted_search::is_hosted(other))
}

fn is_placeholder(item: &river_pilot_harness::Item) -> bool {
    matches!(item, river_pilot_harness::Item::FunctionCallOutput(output)
        if river_pilot_harness::context::is_running_placeholder(&output.output))
}

pub(crate) fn persist_item(
    store: &mut crate::store::Store,
    thread_id: &str,
    item: &river_pilot_harness::Item,
) -> Result<Option<Value>> {
    let kind = if is_workspace_copy(item) {
        WORKSPACE_ITEM
    } else if is_memory_copy(item) {
        MEMORY_ITEM
    } else if river_pilot_harness::context::Durable::is_copy(item) {
        DURABLE_ITEM
    } else if is_placeholder(item) {
        PLACEHOLDER_ITEM
    } else if is_hosted(item) {
        HOSTED_ITEM
    } else {
        "modelItem"
    };
    let event = json!({"kind": kind, "threadId": thread_id, "item": item});
    store
        .event(&event)
        .with_context(|| format!("Recording {} item for thread {thread_id}", item.kind_name()))?;
    if let river_pilot_harness::Item::Message(message) = item
        && message.role == Role::User
        && let Some(id) = &message.id
    {
        let body: Option<String> = store
            .conn
            .query_row(
                "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
                rusqlite::params![thread_id, id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(body) = body {
            let mut user = serde_json::from_str(&body)?;
            store.set_item_seq(&mut user)?;
            return Ok(Some(user));
        }
    }
    Ok(None)
}

/// The answers and peer events waiting for thread `thread_id`, taken for a
/// session that started at kill epoch `epoch`: none once a kill moved the
/// epoch, checked under the store lock that takes them, so they stay for
/// the next session.
#[cfg(test)]
pub(crate) fn session_updates(
    core: &Core,
    thread_id: &str,
    epoch: u64,
) -> Result<Vec<river_pilot_harness::Item>> {
    session_updates_for(core, thread_id, epoch, None)
}

fn session_updates_for(
    core: &Core,
    thread_id: &str,
    epoch: u64,
    session: Option<u64>,
) -> Result<Vec<river_pilot_harness::Item>> {
    // An answer's pictures are read from disk with the store unlocked, then
    // the answers are taken; one that arrived meanwhile is read the same way.
    let mut images = crate::questions::AnswerImages::new();
    let ((replies, mut items), (events, peers)) = loop {
        let unread = {
            let mut store = core.state.store.lock();
            if core.state.agent.kill_epoch(thread_id) != epoch
                || session.is_some_and(|s| core.state.agent.is_session_fenced(thread_id, s))
            {
                return Ok(Vec::new());
            }
            let unread = store.answer_pictures(thread_id, &images)?;
            if unread.is_empty() {
                break (
                    store.take_answers(thread_id, &images)?,
                    store.take_peers(thread_id, None)?,
                );
            }
            unread
        };
        for attachment in unread {
            let image = match fs_err::read(&attachment.path) {
                Ok(bytes) => Some(river_pilot_harness::item::data_url(
                    &attachment.media_type,
                    &bytes,
                )),
                Err(error) => {
                    warn!(thread = %thread_id, path = %attachment.path, %error, "reading an answer's picture; the agent is told its path");
                    None
                }
            };
            images.insert(attachment.path, image);
        }
    };
    for reply in replies {
        core.emit(
            "river-pilot-event",
            json!({"kind":"item","threadId":thread_id,"item":reply}),
        )?;
    }
    crate::delegation::emit_peers(core, thread_id, &events);
    items.extend(peers);
    Ok(items)
}

/// What one start of `Agent::wake_admitted`'s came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Started {
    /// Done: started, settled, left, or refused.
    Done,
    /// Failed while what it read of the thread changed: start again.
    Again,
}

/// What a retry a drain holds still waits on before it can clear a stale
/// Running mark (`Agent::clear_stale_running`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    /// Nothing: the mark is cleared, or not stale.
    None,
    /// A turn admitted on the thread, which may yet start.
    Admission,
    /// A delivery holding the thread's delivery lock.
    Delivery,
}

/// What `Agent::settle_failed_wake` did with a peer wake whose session could
/// not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailedWake {
    /// The thread is Failed, with the error.
    Settled,
    /// Nothing: another action owns the thread now (a Stop, Kill, newer
    /// wake or turn, a workspace setup), the same error is already shown,
    /// or River Pilot is shutting down.
    Left,
    /// Nothing, as the failure is stale: what the start read of the thread
    /// changed meanwhile, so the wake starts again.
    Changed,
    /// Nothing yet: another holds the thread's delivery lock, so the thread
    /// is woken again once it is released (`Agent::wake_after_delivery`).
    Yielded,
}

/// What starting a session reads of `thread` (`Agent::session`,
/// `TurnShape::of`, `Stored::read`): a wake whose start failed settles the
/// thread only while these are as they were when it started.
fn start_inputs(thread: &Thread) -> (&str, &str, &str, Option<u64>, u64, Option<&str>) {
    (
        thread.cwd.as_str(),
        thread.model.as_str(),
        thread.effort.as_str(),
        thread.context_window,
        thread.window,
        thread.remote.as_deref(),
    )
}

/// What a peer wake decides in the gate's hold of the store's lock: thread
/// `id` has something to wake for (peer events or answers, input it can
/// take, no setup under way). It writes nothing:
/// the wake marks the thread only once its session exists
/// (`mark_peer_wake`).
pub(crate) fn decide_peer_wake(store: &crate::store::Store, id: &str) -> Result<Option<Thread>> {
    if !store.owns(&store.thread(id)?)
        || !(store.has_pending_peers(id)? || store.has_pending_answers(id)?)
        || !store.input_available(id)?
    {
        return Ok(None);
    }
    let thread = store.thread(id)?;
    if thread.setup.is_some() {
        return Ok(None);
    }
    Ok(Some(thread))
}

/// Marks thread `id` Running for the peer wake whose session now exists,
/// in the caller's hold of the store's lock: a turn started by its events
/// alone when it has no active request, its tick spent, its turn counted.
/// A thread another turn made busy meanwhile is left as it is; the wake's
/// events go into that turn.
pub(crate) fn mark_peer_wake(store: &crate::store::Store, id: &str) -> Result<()> {
    let mut thread = store.thread(id)?;
    if thread.status.busy() {
        return Ok(());
    }
    if thread.armed_tick() {
        thread.sleep = None;
    }
    if store
        .requests(id, crate::delegation::RequestState::Active)?
        .is_empty()
    {
        thread.peer_only = true;
    }
    thread.status = Status::Running;
    thread.active_turn = true;
    thread.count_turn();
    store.arm_nudge(&mut thread, None);
    thread.end_worded_wait();
    store.save_thread(&thread)
}

/// A peer wake's decision and mark at once, as a wake whose session starts
/// makes them: what tests of the decision read.
#[cfg(test)]
pub(crate) fn prepare_peer_wake(store: &crate::store::Store, id: &str) -> Result<Option<Thread>> {
    if decide_peer_wake(store, id)?.is_none() {
        return Ok(None);
    }
    mark_peer_wake(store, id)?;
    Ok(Some(store.thread(id)?))
}

/// Serializes `sweep_tmpdirs`.
static SWEEPING_TMPDIRS: Mutex<()> = Mutex::new(());

/// The file naming this data root's `TMPDIR` root (`river_pilot_harness::tmpdir`).
pub(crate) fn tmpdir_record(core: &Core) -> std::path::PathBuf {
    core.state.root.join("tmpdir-root")
}

/// Where this data root's `TMPDIR` root is made
/// (`river_pilot_harness::tmpdir::default_parent`), or, in this crate's tests,
/// the test's own data root, so a test leaves nothing behind.
pub(crate) fn tmpdir_parent(core: &Core) -> std::path::PathBuf {
    if cfg!(test) {
        core.state.root.clone()
    } else {
        river_pilot_harness::tmpdir::default_parent()
    }
}

/// Removes, in the background, the `TMPDIR` of every retired or deleted
/// thread this daemon owns, once none of its tool calls is running, and
/// whatever an interrupted sweep left. Each is renamed aside while the store is locked
/// and no tool call of its thread can start, then removed, so a thread
/// reopened meanwhile gets a fresh one.
pub(crate) fn sweep_tmpdirs(core: &Core) {
    let core = core.clone();
    core.runtime().spawn_blocking(move || {
        let _sweeping = SWEEPING_TMPDIRS.lock();
        // Only a root this data root has: a sweep makes none.
        let Some(root) = river_pilot_harness::tmpdir::existing_root(&tmpdir_parent(&core), &tmpdir_record(&core)) else {
            return;
        };
        let entries = match fs_err::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) => {
                warn!(error = format!("{error:#}"), "listing thread TMPDIRs");
                return;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let doomed = if name.starts_with(".removing-") {
                entry.path()
            } else if !river_pilot_harness::tmpdir::is_key(&name) {
                continue;
            } else {
                let store = core.state.store.lock();
                // A directory is named by the start of its thread's id; one
                // whose start more than one thread shares is left alone.
                let thread = match store.threads_with_id_prefix(&name) {
                    Ok(ids) => match ids.as_slice() {
                        [id] => store.find_thread(id),
                        _ => continue,
                    },
                    Err(error) => Err(error),
                };
                let id = match thread {
                    Ok(Some(thread))
                        if thread.placement == Placement::Retired
                            && store.owns(&thread)
                            && !store
                                .has_deferred_retirement(&thread.id)
                                .unwrap_or(true) =>
                    {
                        thread.id
                    }
                    Ok(_) => continue,
                    Err(error) => {
                        warn!(error = format!("{error:#}"), thread = %name, "reading a TMPDIR's thread");
                        continue;
                    }
                };
                let doomed = root.join(format!(".removing-{}", uuid::Uuid::new_v4()));
                let renamed = core
                    .state
                    .agent
                    .while_idle(&id, || fs_err::rename(entry.path(), &doomed));
                match renamed {
                    Some(Ok(())) => doomed,
                    Some(Err(error)) => {
                        warn!(error = format!("{error:#}"), "moving a retired thread's TMPDIR aside");
                        continue;
                    }
                    None => {
                        debug!(thread = %id, "sweeping TMPDIR again once its tools end");
                        let executors = core.state.agent.tracked_executors(&id);
                        let core = core.clone();
                        core.runtime().spawn(async move {
                            for executor in executors {
                                executor.idle().await;
                            }
                            sweep_tmpdirs(&core);
                        });
                        continue;
                    }
                }
            };
            match fs_err::remove_dir_all(&doomed) {
                // An earlier pass, or another daemon of this user, removed it first.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    warn!(error = format!("{error:#}"), "removing a retired thread's TMPDIR");
                }
                Ok(()) => {}
            }
        }
    });
}

/// Keeps the image a tool call showed the model beside the thread and
/// records it on the call's transcript item, so the transcript shows what
/// the model saw even after the source file changes or disappears.
pub(crate) fn record_viewed_image(
    core: &Core,
    thread_id: &str,
    viewed: &ViewedImage,
) -> Result<()> {
    let directory = core.state.root.join("captures").join(thread_id);
    fs_err::create_dir_all(&directory)?;
    let path = directory.join(viewed.file_name());
    // The name is a hash, so this holds; it is checked because what sits
    // in a thread's capture directory must never depend on provider data.
    anyhow::ensure!(
        path.parent() == Some(directory.as_path()),
        "viewed image path {} escaped {}",
        path.display(),
        directory.display()
    );
    fs_err::write(&path, &viewed.bytes)?;
    attach(
        core,
        thread_id,
        &viewed.call_id,
        vec![viewed.attachment(&path)],
    )
}

/// A shell call whose output was just recorded, when its command or output
/// names pictures: its ID, when it started, and the names.
struct ShellPictures {
    call_id: String,
    since: SystemTime,
    named: Vec<String>,
}

/// The pictures to look for after `item`, when it is the output of a shell
/// call this session started; forgets the call's start either way.
fn shell_pictures(live: &mut Live, item: &river_pilot_harness::Item) -> Option<ShellPictures> {
    let river_pilot_harness::Item::FunctionCallOutput(output) = item else {
        return None;
    };
    let since = live.started.remove(&output.call_id)?;
    // Only a command that ran and ended has an exit code: a declined, cut-off
    // or untranslatable call, or one a signal or the timeout ended, has none,
    // and the files it names are not read.
    output.exit_code?;
    let call = live.calls.get(&output.call_id)?;
    if !crate::made_images::SHELL_TOOLS.contains(&call.name.as_str()) {
        return None;
    }
    let arguments: Value = serde_json::from_str(&call.arguments).ok()?;
    let command = arguments.get("command")?.as_str()?;
    let named = crate::made_images::named_images(command, &output.output);
    (!named.is_empty()).then(|| ShellPictures {
        call_id: output.call_id.clone(),
        since,
        named,
    })
}

/// What `shell_pictures` looks for after `output`, the result of a `name`
/// call with `arguments` that started just now.
#[cfg(test)]
pub(crate) fn shell_pictures_for_test(
    name: &str,
    arguments: &str,
    output: &river_pilot_harness::Item,
) -> Option<Vec<String>> {
    let river_pilot_harness::Item::FunctionCallOutput(result) = output else {
        return None;
    };
    let mut live = Live::default();
    live.started
        .insert(result.call_id.clone(), SystemTime::now());
    live.calls.insert(
        result.call_id.clone(),
        ToolCall {
            name: name.to_owned(),
            arguments: arguments.to_owned(),
            awaiting_image: false,
        },
    );
    shell_pictures(&mut live, output).map(|pictures| pictures.named)
}

/// Runs `record_made_images` for shell call `call_id`, started at `since`,
/// that named `named`.
#[cfg(test)]
pub(crate) async fn record_made_images_for_test(
    core: &Core,
    thread_id: &str,
    call_id: &str,
    since: SystemTime,
    named: Vec<String>,
) {
    let made = ShellPictures {
        call_id: call_id.to_owned(),
        since,
        named,
    };
    record_made_images(core, thread_id, made).await;
}

/// Keeps the pictures a shell call made (`made_images`) beside the thread
/// and records them on the call's transcript item. The files are read and
/// copied off the session's task; a failure only leaves the call without them.
async fn record_made_images(core: &Core, thread_id: &str, made: ShellPictures) {
    let thread = core.state.store.lock().thread(thread_id);
    let workspace = match thread {
        Ok(thread) => PathBuf::from(thread.cwd),
        Err(error) => {
            debug!(%thread_id, error = format!("{error:#}"), "reading a thread's workspace for its pictures");
            return;
        }
    };
    let directory = core.state.root.join("captures").join(thread_id);
    let home = crate::machine::home_dir().map(PathBuf::from);
    let ShellPictures {
        call_id,
        since,
        named,
    } = made;
    let id = call_id.clone();
    let kept = tokio::task::spawn_blocking(move || {
        let made = crate::made_images::made_since(&workspace, home.as_deref(), since, &named);
        if made.is_empty() {
            return Ok(Vec::new());
        }
        fs_err::create_dir_all(&directory)?;
        crate::made_images::keep(&directory, &id, &made)
    })
    .await;
    // A thread deleted while its pictures were copied may have been purged
    // already: what the copy wrote goes with the rest of its captures. The
    // purge removes them only once the thread reads as deleted, so this
    // check, after the write, sees every deletion the purge could miss.
    if matches!(kept, Ok(Ok(ref attachments)) if !attachments.is_empty()) {
        let gone = !matches!(
            core.state.store.lock().find_thread(thread_id),
            Ok(Some(ref thread)) if !thread.deleted
        );
        if gone {
            let (core, id) = (core.clone(), thread_id.to_owned());
            let removed =
                tokio::task::spawn_blocking(move || crate::purge::remove_captures(&core, &id))
                    .await;
            if let Ok(Err(error)) = removed {
                debug!(%thread_id, error = format!("{error:#}"), "removing a deleted thread's pictures");
            }
            return;
        }
    }
    let result = match kept {
        Ok(Ok(attachments)) if attachments.is_empty() => return,
        Ok(Ok(attachments)) => attach(core, thread_id, &call_id, attachments),
        Ok(Err(error)) => Err(error),
        Err(error) => Err(error.into()),
    };
    if let Err(error) = result {
        warn!(%thread_id, %call_id, error = format!("{error:#}"), "keeping the pictures a command made");
    }
}

/// Records `attachments` on tool call `call_id`'s transcript item.
fn attach(
    core: &Core,
    thread_id: &str,
    call_id: &str,
    attachments: Vec<crate::model::Attachment>,
) -> Result<()> {
    let item = {
        let store = core.state.store.lock();
        store.item(thread_id, call_id)?
    };
    let Some(mut item) = item else {
        debug!(%thread_id, %call_id, "an image arrived without a recorded call");
        return Ok(());
    };
    item["attachments"] = json!(attachments);
    try_emit(
        core,
        thread_id,
        RuntimeEvent::Item {
            item: Box::new(serde_json::from_value(item).context("decoding tool item")?),
        },
    )
}

/// The revision of each item write, stored with the row and carried on its
/// live frames, so a client keeps the newest copy whichever lane delivers it.
/// It starts from the clock in microseconds; `next_rev` keeps each item's
/// revisions rising even when a restart finds the clock behind.
static ITEM_REV: LazyLock<AtomicU64> = LazyLock::new(|| {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    AtomicU64::new(u64::try_from(now.as_micros()).unwrap_or(u64::MAX / 2))
});

/// The next revision for an item whose stored row has revision `stored`:
/// past both the counter and that row.
pub(crate) fn next_rev(stored: Option<u64>) -> u64 {
    let rev = ITEM_REV
        .fetch_add(1, Ordering::Relaxed)
        .max(stored.map_or(0, |stored| stored + 1));
    ITEM_REV.fetch_max(rev + 1, Ordering::Relaxed);
    rev
}

pub fn emit(core: &Core, thread_id: &str, event: RuntimeEvent) {
    emit_when(core, thread_id, |_| true, event);
}

/// `emit`, but a status event only while the stored status passes `when`,
/// checked under the store lock. True once recorded.
pub(crate) fn emit_when(
    core: &Core,
    thread_id: &str,
    when: fn(Status) -> bool,
    event: RuntimeEvent,
) -> bool {
    let event = Prepared::new(thread_id, event);
    let store = core.state.store.lock();
    match record_event(core, store, thread_id, true, when, event) {
        Ok(recorded) => recorded,
        Err(error) if error.is::<crate::store::Deleted>() => {
            debug!(%thread_id, "dropping activity for a deleted thread");
            false
        }
        Err(error) => {
            crate::errors::internal(
                core,
                Some(thread_id),
                "Recording agent activity failed",
                &error,
            );
            false
        }
    }
}

/// `emit`, but only while no Stop has come since `stops` was read and the
/// queue is not paused: checked and recorded under the store's lock, where a
/// Stop raises the count and a Stop or Stop All pauses the queue, so one
/// either comes first and nothing is recorded, or after, and settles what
/// this recorded. True once recorded.
pub(crate) fn emit_unless_stopped(
    core: &Core,
    thread_id: &str,
    stops: u64,
    event: RuntimeEvent,
) -> bool {
    let event = Prepared::new(thread_id, event);
    let store = core.state.store.lock();
    if core.state.agent.stop_epoch(thread_id) != stops
        || store
            .thread(thread_id)
            .map_or(true, |thread| thread.queue_paused)
    {
        return false;
    }
    match record_event(core, store, thread_id, true, |_| true, event) {
        Ok(recorded) => recorded,
        Err(error) if error.is::<crate::store::Deleted>() => false,
        Err(error) => {
            crate::errors::internal(
                core,
                Some(thread_id),
                "Recording agent activity failed",
                &error,
            );
            false
        }
    }
}

pub(crate) fn try_emit(core: &Core, thread_id: &str, event: RuntimeEvent) -> Result<()> {
    let event = Prepared::new(thread_id, event);
    let store = core.state.store.lock();
    record_event(core, store, thread_id, true, |_| true, event)?;
    Ok(())
}

/// Records a kill's own status under the store lock that admitted it,
/// outside any session fence.
pub(crate) fn emit_locked(
    core: &Core,
    store: crate::store_lock::StoreGuard<'_>,
    thread_id: &str,
    event: RuntimeEvent,
) -> Result<()> {
    record_event(
        core,
        store,
        thread_id,
        false,
        |_| true,
        Prepared::new(thread_id, event),
    )?;
    Ok(())
}

tokio::task_local! {
    /// The thread, kill epoch, and optional session ID of the session whose
    /// work is running: its event forwarder and its host's tool calls and approvals.
    pub(crate) static SESSION: (String, u64, Option<u64>);
    /// External-team session scope `(external_team, Option<Arc<HostedSession>>)` for `record_locked`.
    pub(crate) static EXTERNAL_SCOPE: (bool, Option<Arc<HostedSession>>);
    /// True while running a local user `Request::Workflow` extension tool
    /// outside an agent turn (`session::handle_in_with_session_policy`).
    static EXTERNAL_WORKFLOW: bool;
}

pub(crate) async fn with_external_workflow<F: std::future::Future>(f: F) -> F::Output {
    EXTERNAL_WORKFLOW.scope(true, f).await
}

#[cfg(test)]
pub(crate) async fn with_session_for_test<F: std::future::Future>(
    thread_id: &str,
    epoch: u64,
    f: F,
) -> F::Output {
    SESSION.scope((thread_id.to_owned(), epoch, None), f).await
}

/// Records and publishes `event`; false when it was dropped. When `fenced`,
/// any event from a `SESSION` of this thread that a kill has since ended is
/// dropped, except a `Call`, which only records the spend of a model call
/// already made: the epoch is read under the store lock, and a kill moves
/// it under that lock as it saves its own status, so none lands after the
/// kill.
pub(crate) fn record_event(
    core: &Core,
    mut store: crate::store_lock::StoreGuard<'_>,
    thread_id: &str,
    fenced: bool,
    when: fn(Status) -> bool,
    event: Prepared,
) -> Result<bool> {
    let Some(recorded) = record_locked(core, &mut store, thread_id, fenced, when, event)? else {
        return Ok(false);
    };
    drop(store);
    publish_recorded(core, thread_id, recorded);
    Ok(true)
}

/// A runtime event and its JSON, serialized before the store's lock is
/// taken: an item can be large.
pub(crate) struct Prepared {
    event: RuntimeEvent,
    value: Value,
}

impl Prepared {
    pub(crate) fn new(thread_id: &str, mut event: RuntimeEvent) -> Self {
        if let RuntimeEvent::Item { item } | RuntimeEvent::Notification { item, .. } = &mut event
            && (item.reply || item.notification)
        {
            item.display = crate::model::ItemDisplay::Reply;
        }
        let mut value = serde_json::to_value(&event).expect("runtime event serializes");
        value["threadId"] = json!(thread_id);
        Self { event, value }
    }
}

/// What `record_locked` recorded, for `publish_recorded` to publish once
/// the store's lock is released.
struct Recorded {
    event: RuntimeEvent,
    digests: Vec<(String, crate::delegation::PeerEvent)>,
    unread_thread: Option<Thread>,
    completion: Option<Item>,
    display_failed: Option<anyhow::Error>,
}

/// `record_event`'s work in the caller's hold of the store's lock: it
/// stores `event` and tells the windows, and returns what is published
/// after the lock is released (`publish_recorded`); `None` when the event
/// was dropped. Several events recorded in one hold are stored together,
/// so whatever reads the store as it records the last (a status settling
/// requests and telling watchers) sees the ones before it.
fn record_locked(
    core: &Core,
    store: &mut crate::store_lock::StoreGuard<'_>,
    thread_id: &str,
    fenced: bool,
    when: fn(Status) -> bool,
    prepared: Prepared,
) -> Result<Option<Recorded>> {
    let Prepared {
        mut event,
        mut value,
    } = prepared;
    let state = &core.state;
    if fenced
        && !matches!(event, RuntimeEvent::Call { .. })
        && SESSION
            .try_with(|(thread, epoch, session)| {
                thread == thread_id
                    && (state.agent.kill_epoch(thread_id) != *epoch
                        || session.is_some_and(|s| state.agent.is_session_fenced(thread_id, s)))
            })
            .unwrap_or(false)
    {
        debug!(thread_id, "dropping a killed session's event");
        return Ok(None);
    }
    if fenced
        && !matches!(event, RuntimeEvent::Call { .. })
        && SESSION
            .try_with(|(t, _, _)| t == thread_id)
            .unwrap_or(false)
        && external_session_blocked(core, store, thread_id)
    {
        if matches!(&event, RuntimeEvent::Status { status, .. } if !status.busy()) {
            let _ = refuse_external_turn(store, thread_id, None)?;
        } else {
            debug!(thread_id, "dropping unauthorized external team event");
            return Ok(None);
        }
    }
    if matches!(event, RuntimeEvent::Status { .. }) && !when(store.thread(thread_id)?.status) {
        return Ok(None);
    }
    if matches!(event, RuntimeEvent::Head { .. })
        && !store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM threads WHERE id=?1)",
                [thread_id],
                |row| row.get::<_, bool>(0),
            )
            .context("Checking thread before recording HEAD observation")?
    {
        debug!(thread_id, "discarding HEAD observation for deleted thread");
        return Ok(None);
    }
    let mut cancel_all_approvals = false;
    let mut cancel_external = false;
    if let RuntimeEvent::Status { status, turn, .. } = &mut event {
        if !status.busy() {
            cancel_all_approvals = true;
        } else if *turn {
            cancel_external = state.agent.has_external_approval(thread_id);
        }
        if *status == Status::Running && state.agent.awaits_turn_approval(thread_id) {
            *status = Status::Waiting;
            value["status"] = json!(Status::Waiting);
        }
    }
    let mut prepared = Prepared { event, value };
    stamp_item_event(store, thread_id, &mut prepared)?;
    let Prepared {
        mut event,
        mut value,
    } = prepared;
    // Fast path for steady-state streaming updates to an already-running item:
    // avoids redundant full-row `Thread` deserializations and extra queries on
    // every `STREAM_FRAME` tick across 100+ active threads.
    if let RuntimeEvent::Item { item } = &event
        && item.state == ItemState::Running
        && !matches!(
            item.kind,
            ItemKind::Error | ItemKind::Question | ItemKind::Approval
        )
    {
        store.writable(thread_id)?;
        if let Some((seq, persisted_at)) = store.update_running_item(thread_id, &value["item"])? {
            state
                .agent
                .live_running
                .clear(thread_id, &item.id, value["item"]["rev"].as_u64());
            value["item"]["seq"] = json!(seq);
            if let Some(at) = persisted_at {
                value["item"]["at"] = json!(at);
            }
            let _ = core.emit("river-pilot-event", &value);
            return Ok(Some(Recorded {
                event,
                digests: Vec::new(),
                unread_thread: None,
                completion: None,
                display_failed: None,
            }));
        }
    }
    if matches!(event, RuntimeEvent::Reply { .. }) {
        store.address_reply(thread_id, &mut value)?;
    }
    if matches!(event, RuntimeEvent::Notification { .. }) {
        store.address_answer(thread_id, &mut value)?;
    }
    let before = store.thread(thread_id)?;
    let sweep_takeover_approvals = matches!(
        &event,
        RuntimeEvent::Status {
            status,
            turn: true,
            ..
        } if status.busy()
    ) && !before.status.busy()
        && !before.active_turn;
    let check_unread = matches!(&event, RuntimeEvent::Notification { .. });
    let unsettled = if value.get("status").is_some() {
        store.unsettled(thread_id)?
    } else {
        Vec::new()
    };
    let tx = store.atomically("record_event", |store| {
        let (completion, retire) = store
            .write_event(&value)
            .context("Persisting runtime event")?;
        if sweep_takeover_approvals {
            store.conn.execute(
                "UPDATE items INDEXED BY items_pending_approvals SET body=json_set(body,'$.state','resolved','$.text','Declined','$.doneAt',coalesce(json_extract(body,'$.doneAt'),strftime('%Y-%m-%dT%H:%M:%fZ','now'))) WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'",
                [thread_id],
            )?;
        }
        let digests = if retire.is_some() {
            None
        } else {
            Some(watch_recorded(store, thread_id, before.status, &mut event)?)
        };
        Ok(StatusTx {
            completion,
            retire,
            digests,
        })
    })?;
    match &event {
        RuntimeEvent::Item { item } | RuntimeEvent::Notification { item, .. } => {
            let max_rev = (item.state == ItemState::Running)
                .then(|| value["item"]["rev"].as_u64())
                .flatten();
            state.agent.live_running.clear(thread_id, &item.id, max_rev);
        }
        RuntimeEvent::Retry { discarded, .. } => {
            for id in discarded {
                state.agent.live_running.clear(thread_id, id, None);
            }
        }
        RuntimeEvent::Status { status, .. } if !status.busy() || *status == Status::Delegating => {
            let active_session = SESSION
                .try_with(|(t, _, s)| (t == thread_id).then_some(*s).flatten())
                .ok()
                .flatten();
            match active_session {
                Some(session) => state.agent.live_running.clear_session(thread_id, session),
                None => state.agent.live_running.clear_thread(thread_id),
            }
        }
        _ => {}
    }
    if cancel_all_approvals {
        state.agent.cancel_all_approvals_on_thread(thread_id);
    } else if cancel_external {
        state.agent.cancel_external_approvals(thread_id);
    }
    let mut prepared = Prepared { event, value };
    let mut recorded = finalize_status_recorded(
        core,
        store,
        thread_id,
        &before,
        &unsettled,
        &mut prepared,
        tx,
    )?;
    let Prepared { event, mut value } = prepared;
    if let RuntimeEvent::Reply {
        item_id: Some(item_id),
        ..
    } = &event
    {
        value["marked"] = json!(store.item_is_reply(thread_id, item_id)?);
    }
    if matches!(event, RuntimeEvent::Compaction { .. }) {
        value["compactions"] = json!(store.compaction_count(thread_id)?);
    }
    let delivery = (|| -> Result<Option<Thread>> {
        if matches!(
            event,
            RuntimeEvent::Item { .. } | RuntimeEvent::Notification { .. }
        ) {
            store.set_item_seq(&mut value["item"])?;
        }
        Ok(if check_unread {
            Some(store.thread(thread_id)?)
                .filter(|thread| thread.unread && thread.unread_rev != before.unread_rev)
        } else {
            None
        })
    })();
    match delivery {
        Ok(thread) => recorded.unread_thread = thread,
        Err(error) if matches!(event, RuntimeEvent::Notification { .. }) => {
            recorded.display_failed = Some(error);
        }
        Err(error) => return Err(error),
    };
    if matches!(event, RuntimeEvent::Edit { .. }) {
        match store.edit_activity(Some(thread_id)) {
            Ok(mut activity) => {
                value["activity"] = json!(activity.remove(thread_id).unwrap_or_default())
            }
            Err(err) => {
                crate::errors::internal(core, None, "Reading thread edit totals failed", &err);
            }
        }
    }
    if !matches!(
        event,
        RuntimeEvent::Call { .. } | RuntimeEvent::ModelItem { .. }
    ) {
        let _ = core.emit("river-pilot-event", &value);
    }
    recorded.event = event;
    Ok(Some(recorded))
}

/// Sets a status `event` to the status `store` recorded, then stores the
/// digests the transition owes watchers.
fn watch_recorded(
    store: &mut crate::store::Store,
    thread_id: &str,
    before: Status,
    event: &mut RuntimeEvent,
) -> Result<Vec<(String, crate::delegation::PeerEvent)>> {
    if let RuntimeEvent::Status { status, .. } = event {
        *status = store.thread(thread_id)?.status;
    }
    store
        .watch_event(thread_id, before, event)
        .context("Recording the transition for watchers")
}

/// Publishes what `record_locked` recorded, outside the store's lock.
fn publish_recorded(core: &Core, thread_id: &str, recorded: Recorded) {
    let state = &core.state;
    let Recorded {
        event,
        digests,
        unread_thread,
        completion,
        display_failed,
    } = recorded;
    if let Some(error) = display_failed {
        crate::errors::internal(
            core,
            Some(thread_id),
            "A notification was saved, but preparing its display failed",
            &error,
        );
    }
    let needs_changed = matches!(&event, RuntimeEvent::Status { .. })
        || matches!(&event, RuntimeEvent::Item { item } if matches!(item.kind, ItemKind::Question | ItemKind::Approval));
    if needs_changed && let Err(error) = crate::needs_human::emit(core) {
        crate::errors::internal(core, None, "Publishing Needs you failed", &error);
    }
    if matches!(
        &event,
        RuntimeEvent::Reply { .. } | RuntimeEvent::Notification { .. }
    ) {
        crate::repo_urls::schedule(core, thread_id);
    }
    crate::delegation::deliver_watches(core, digests);
    if let Some(thread) = unread_thread {
        if let Err(error) = crate::warps::emit_thread(core, &thread) {
            crate::errors::internal(
                core,
                Some(thread_id),
                "Publishing an unread message failed",
                &error,
            );
        }
        crate::badge::refresh(core);
    }
    crate::notify::runtime_event(core, thread_id, &event, completion.as_ref());
    if matches!(
        event,
        RuntimeEvent::Status { .. } | RuntimeEvent::Tools { .. }
    ) {
        crate::keep_awake::refresh(core);
    }
    match event {
        RuntimeEvent::Status { status, .. } => {
            let thread = state.store.lock().thread(thread_id);
            if let Err(error) = thread.and_then(|thread| crate::warps::emit_thread(core, &thread)) {
                crate::errors::internal(
                    core,
                    Some(thread_id),
                    "Publishing the thread's status failed",
                    &error,
                );
            }
            crate::badge::refresh(core);
            crate::sleep::check_due(core);
            if matches!(
                status,
                Status::Idle
                    | Status::Delegating
                    | Status::Failed
                    | Status::Disconnected
                    | Status::Killed
            ) && let Err(error) = state.agent.wake_recipients(core, thread_id)
            {
                crate::errors::internal(
                    core,
                    Some(thread_id),
                    "Peer updates from this thread remain pending",
                    &error,
                );
            }
            let _ = core.emit("river-pilot-changed", thread_id);
        }
        RuntimeEvent::Edit { .. }
        | RuntimeEvent::Command { .. }
        | RuntimeEvent::Head { .. }
        | RuntimeEvent::SkillRead { .. }
        | RuntimeEvent::ExecTrace { .. } => {
            let _ = core.emit("river-pilot-changed", thread_id);
        }
        _ => {}
    }
}

pub fn test_mode() -> bool {
    std::env::var_os("RIVER_PILOT_TEST_MODE").is_some_and(|value| value == "1")
}

/// A test run or a background launch: this instance must never touch what
/// the person at the keyboard is doing — no focus, no dialogs, no
/// notifications, no clipboard. Callers that would, log an error and skip.
pub fn hands_off() -> bool {
    test_mode() || std::env::var_os("RIVER_PILOT_BACKGROUND").is_some_and(|value| value == "1")
}

struct StatusTx {
    completion: Option<Item>,
    retire: Option<crate::journal::JournalActor>,
    digests: Option<Vec<(String, crate::delegation::PeerEvent)>>,
}

fn stamp_item_event(
    store: &crate::store::Store,
    thread_id: &str,
    prepared: &mut Prepared,
) -> Result<()> {
    // A persistent thread's prose in a turn no input from the user reached
    // folds into the turn's work; a `notify_user` message or the reply to
    // a human request never does (`Store::folds_reply`).
    if let RuntimeEvent::Item { item } = &mut prepared.event
        && item.kind == ItemKind::Assistant
        && !item.reply
        && !item.notification
        && store.folds_reply(thread_id)?
    {
        item.display = crate::model::ItemDisplay::Background;
        prepared.value["item"]["display"] = json!(item.display);
    }
    if let RuntimeEvent::Item { item } | RuntimeEvent::Notification { item, .. } = &prepared.event {
        let now = store.now().unwrap_or_default();
        prepared.value["item"]["at"] = json!(item.at.clone().unwrap_or_else(|| now.clone()));
        if matches!(item.state, ItemState::Complete | ItemState::Resolved) {
            prepared.value["item"]["doneAt"] = json!(item.done_at.clone().unwrap_or(now));
        }
        prepared.value["item"]["rev"] = json!(next_rev(store.item_rev(thread_id, &item.id)?));
    }
    Ok(())
}

fn finalize_status_recorded(
    core: &Core,
    store: &mut crate::store::Store,
    thread_id: &str,
    before: &Thread,
    unsettled: &[Value],
    prepared: &mut Prepared,
    tx: StatusTx,
) -> Result<Recorded> {
    if let Some(actor) = tx.retire {
        store.retire_after_event(thread_id, actor)?;
    }
    let mut digests = match tx.digests {
        Some(digests) => digests,
        None => watch_recorded(store, thread_id, before.status, &mut prepared.event)?,
    };
    let after = store.thread(thread_id)?;
    if let RuntimeEvent::Status { status, .. } = &prepared.event {
        prepared.value["status"] = json!(*status);
    }
    let settled = store.settled_by(thread_id, unsettled)?;
    if prepared.value.get("status").is_some() && prepared.value["items"].is_null() {
        prepared.value["items"] = json!(settled);
    }
    if before.placement != crate::model::Placement::Retired
        && after.placement == crate::model::Placement::Retired
    {
        digests.extend(store.watch_retired(thread_id)?);
        sweep_tmpdirs(core);
        crate::simulator::lifecycle::threads_retired(core);
    }
    if let Some(reply) = &tx.completion {
        prepared.value["completionReplyId"] = json!(reply.id);
    }
    if matches!(prepared.event, RuntimeEvent::Status { .. }) {
        prepared.value["outstandingRequests"] = json!(store.outstanding_requests()?);
    }
    Ok(Recorded {
        event: prepared.event.clone(),
        digests,
        unread_thread: None,
        completion: tx.completion,
        display_failed: None,
    })
}

enum ApprovalStart {
    Recorded,
    Granted,
    AlreadyAnswered,
    Unavailable,
}

struct ApprovalWait {
    core: Core,
    thread_id: String,
    item_id: String,
    generation: u64,
    initial_epochs: Epochs,
    turn_epoch: Option<u64>,
    turn_session: Option<u64>,
}

struct ApprovalGuard {
    wait: Option<ApprovalWait>,
    recorded: bool,
}

impl ApprovalGuard {
    fn take_for_finish(&mut self) -> Option<ApprovalWait> {
        self.wait.take()
    }
}

impl Drop for ApprovalGuard {
    fn drop(&mut self) {
        let Some(wait) = self.wait.take() else {
            return;
        };
        let agent = &wait.core.state.agent;
        let recorded = self.recorded;
        if agent.shutting_down() {
            agent.approvals.lock().release_waiter(&wait, recorded);
            return;
        }
        let needs_async = {
            let mut approvals = agent.approvals.lock();
            if approvals.pending.get(&wait.item_id).is_some_and(|pending| {
                pending.generation == wait.generation && pending.claim.is_none()
            }) {
                approvals.pending.remove(&wait.item_id);
            }
            let last_of_persisted = wait.turn_epoch.is_some()
                && approvals
                    .lifetimes
                    .get(&(
                        wait.thread_id.clone(),
                        wait.initial_epochs,
                        wait.turn_session,
                    ))
                    .is_some_and(|lifetime| lifetime.persisted && lifetime.waiters <= 1);
            if recorded || last_of_persisted {
                true
            } else {
                approvals.release_waiter(&wait, recorded);
                false
            }
        };
        if needs_async {
            struct CleanupTask {
                wait: Option<ApprovalWait>,
                recorded: bool,
            }
            impl Drop for CleanupTask {
                fn drop(&mut self) {
                    if let Some(wait) = self.wait.take() {
                        wait.core
                            .state
                            .agent
                            .approvals
                            .lock()
                            .release_waiter(&wait, self.recorded);
                    }
                }
            }
            let runtime = wait.core.runtime().clone();
            let mut task = CleanupTask {
                wait: Some(wait),
                recorded,
            };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                runtime.spawn(async move {
                    if let Some(wait) = task.wait.take() {
                        finish_approval(wait, false, task.recorded);
                    }
                });
            }));
        }
    }
}

fn session_fenced(
    agent: &Agent,
    thread_id: &str,
    turn_epoch: Option<u64>,
    turn_session: Option<u64>,
) -> bool {
    turn_epoch.is_some_and(|epoch| agent.kill_epoch(thread_id) != epoch)
        || turn_session.is_some_and(|session| agent.is_session_fenced(thread_id, session))
}

fn approval_item(
    thread_id: &str,
    id: String,
    text: String,
    state: ItemState,
    reason: Option<ApprovalRule>,
) -> Item {
    let request = (state == ItemState::Pending).then(|| Request {
        id: id.clone(),
        question: false,
        blocking: None,
        questions: Vec::new(),
        skip_reason: None,
        dismissed: false,
        reason,
        form: None,
    });
    Item {
        id,
        thread_id: thread_id.to_owned(),
        kind: ItemKind::Approval,
        text,
        state,
        request,
        tool: None,
        at: None,
        done_at: None,
        attachments: Vec::new(),
        answer_to: None,
        message: None,
        from: None,
        interrupted_at: None,
        display: Default::default(),
        notification: false,
        answers: None,
        needs: Vec::new(),
        reply: false,
        reply_to: None,
        unacked: None,
        scheduled: false,
        to: None,
        peer: None,
        awaits_read: false,
        read_at: None,
    }
}

fn finish_approval(wait: ApprovalWait, allow: bool, recorded_item: bool) {
    let core = &wait.core;
    let thread_id = &wait.thread_id;
    let agent = &core.state.agent;
    #[cfg(test)]
    gate_hook::run(thread_id, "approval-before-finish");
    if !recorded_item {
        let mut approvals = agent.approvals.lock();
        let needs_store = wait.turn_epoch.is_some()
            && approvals
                .lifetimes
                .get(&(
                    wait.thread_id.clone(),
                    wait.initial_epochs,
                    wait.turn_session,
                ))
                .is_some_and(|lifetime| lifetime.persisted && lifetime.waiters <= 1);
        if !needs_store {
            approvals.release_waiter(&wait, false);
            return;
        }
    }
    let mut item_prepared = recorded_item.then(|| {
        Prepared::new(
            thread_id,
            RuntimeEvent::Item {
                item: approval_item(
                    thread_id,
                    wait.item_id.clone(),
                    if allow { "Approved" } else { "Declined" }.to_owned(),
                    ItemState::Resolved,
                    None,
                )
                .into(),
            },
        )
    });
    let mut resolved_recorded = None;
    let mut status_recorded = None;
    let mut internal_errors: Vec<(&'static str, anyhow::Error)> = Vec::new();
    {
        let mut store = core.state.store.lock();
        let release = agent.approvals.lock().release_waiter(&wait, recorded_item);
        if !agent.shutting_down() && !session_fenced(agent, thread_id, wait.turn_epoch, None) {
            let write_item = release.is_persisted_owner;
            let restore_running = release.restore_running
                && agent.epochs(thread_id) == wait.initial_epochs
                && !session_fenced(agent, thread_id, wait.turn_epoch, wait.turn_session);
            if write_item || restore_running {
                let settled = (|| -> Result<()> {
                    let before = store.thread(thread_id)?;
                    if !store.owns(&before) {
                        return Ok(());
                    }
                    store.writable(thread_id)?;
                    let mut status_prepared = (restore_running && before.status == Status::Waiting)
                        .then(|| {
                            Prepared::new(
                                thread_id,
                                RuntimeEvent::Status {
                                    status: Status::Running,
                                    turn: false,
                                    failed_on: None,
                                },
                            )
                        });
                    if !write_item && status_prepared.is_none() {
                        return Ok(());
                    }
                    if write_item && let Some(item_prepared) = item_prepared.as_mut() {
                        stamp_item_event(&store, thread_id, item_prepared)?;
                    }
                    let unsettled = if status_prepared.is_some() {
                        store.unsettled(thread_id)?
                    } else {
                        Vec::new()
                    };
                    let tx_status = store.atomically("finish_approval", |store| {
                        if write_item && let Some(item_prepared) = item_prepared.as_ref() {
                            store
                                .write_event(&item_prepared.value)
                                .context("Persisting approval resolution")?;
                        }
                        if let Some(status_prepared) = status_prepared.as_mut() {
                            let (completion, retire) = store
                                .write_event(&status_prepared.value)
                                .context("Persisting approval status restore")?;
                            let digests = if retire.is_some() {
                                None
                            } else {
                                Some(watch_recorded(
                                    store,
                                    thread_id,
                                    before.status,
                                    &mut status_prepared.event,
                                )?)
                            };
                            Ok(Some(StatusTx {
                                completion,
                                retire,
                                digests,
                            }))
                        } else {
                            Ok(None)
                        }
                    })?;
                    if write_item && let Some(mut item_prepared) = item_prepared.take() {
                        store.set_item_seq(&mut item_prepared.value["item"])?;
                        let _ = core.emit("river-pilot-event", &item_prepared.value);
                        resolved_recorded = Some(Recorded {
                            event: item_prepared.event,
                            digests: Vec::new(),
                            unread_thread: None,
                            completion: None,
                            display_failed: None,
                        });
                    }
                    if let (Some(mut status_prepared), Some(tx)) = (status_prepared, tx_status) {
                        let recorded = finalize_status_recorded(
                            core,
                            &mut store,
                            thread_id,
                            &before,
                            &unsettled,
                            &mut status_prepared,
                            tx,
                        )?;
                        let _ = core.emit("river-pilot-event", &status_prepared.value);
                        status_recorded = Some(recorded);
                    }
                    Ok(())
                })();
                match settled {
                    Ok(()) => {}
                    Err(error) if error.is::<crate::store::Deleted>() => {
                        debug!(%thread_id, "dropping approval settlement for a deleted thread");
                    }
                    Err(error) => {
                        internal_errors.push(("Recording agent activity failed", error));
                    }
                }
            }
        }
    }
    for (message, error) in internal_errors {
        crate::errors::internal(core, Some(thread_id), message, &error);
    }
    if let Some(recorded) = resolved_recorded {
        publish_recorded(core, thread_id, recorded);
    }
    if let Some(recorded) = status_recorded {
        publish_recorded(core, thread_id, recorded);
    }
}

fn take_pending(
    approvals: &mut HashMap<String, PendingApproval>,
    thread_id: Option<&str>,
    id: &str,
) -> Result<PendingApproval> {
    if let Some(pending) = approvals.get(id) {
        if let Some(expected) = thread_id
            && pending.thread != expected
        {
            bail!("This request is no longer pending");
        }
        if pending.claim.is_some() {
            bail!("This request is being allowed for its thread");
        }
        if pending.answer.is_closed() {
            approvals.remove(id);
            bail!("This request is no longer pending");
        }
    }
    approvals
        .remove(id)
        .context("This request is no longer pending")
}

/// The rule the user may allow for all of `thread_id` by answering its
/// pending approval `id` in `approvals`.
fn grantable(
    approvals: &HashMap<String, PendingApproval>,
    thread_id: &str,
    id: &str,
) -> Result<ApprovalRule> {
    let pending = approvals
        .get(id)
        .filter(|pending| {
            pending.thread == thread_id && !pending.answer.is_closed() && pending.claim.is_none()
        })
        .context("This request is no longer pending")?;
    pending
        .reason
        .filter(|rule| rule.grantable())
        .context("This request can only be allowed once")
}

/// Whether the user allowed `reason`'s rule for the rest of `thread_id`. A
/// thread row that cannot be read allows nothing.
pub(crate) fn granted(core: &Core, thread_id: &str, reason: Option<ApprovalRule>) -> bool {
    reason.filter(|rule| rule.grantable()).is_some_and(|rule| {
        core.state
            .store
            .lock()
            .thread(thread_id)
            .is_ok_and(|thread| thread.allowed.contains(&rule))
    })
}

/// Assembles the host instructions section for a thread session from the
/// active feature flags and optional extension override.
#[cfg(test)]
pub(crate) fn build_host_instructions(
    base_override: Option<String>,
    restricted: bool,
    memory_agent: bool,
    daily: bool,
    rich_html_briefs: bool,
    memory: crate::memory::Participation,
    forked_from: Option<(&str, &str)>,
) -> String {
    build_host_instructions_for_mode(
        base_override,
        restricted,
        memory_agent,
        daily,
        rich_html_briefs,
        memory,
        forked_from,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_host_instructions_for_mode(
    base_override: Option<String>,
    restricted: bool,
    memory_agent: bool,
    daily: bool,
    rich_html_briefs: bool,
    memory: crate::memory::Participation,
    forked_from: Option<(&str, &str)>,
    code_mode: bool,
) -> String {
    let mut host_instructions = if let Some(instructions) = base_override {
        instructions
    } else if memory_agent {
        crate::tools::MEMORY_AGENT_INSTRUCTIONS.to_owned()
    } else if code_mode {
        crate::tools::RECORD_INSTRUCTIONS_CODE_MODE.to_owned()
    } else {
        format!(
            "{}\nUse read_thread to obtain the current localTime before interpreting dates or relative sleep deadlines.",
            crate::tools::RECORD_INSTRUCTIONS,
        )
    };
    if daily {
        host_instructions.push('\n');
        host_instructions.push_str(crate::tools::DAILY_INSTRUCTIONS);
    }
    if rich_html_briefs {
        host_instructions.push('\n');
        host_instructions.push_str(crate::tools::RICH_HTML_BRIEFS_INSTRUCTIONS);
    }
    if memory.consume && !memory_agent {
        host_instructions.push('\n');
        host_instructions.push_str(crate::tools::MEMORY_CONSUME_INSTRUCTIONS);
    }
    if memory.capture && !memory_agent {
        host_instructions.push('\n');
        host_instructions.push_str(crate::tools::MEMORY_CAPTURE_INSTRUCTIONS);
    }
    if !restricted && !memory_agent {
        let extra_instructions = crate::modules::host_instructions();
        if !extra_instructions.is_empty() {
            host_instructions.push('\n');
            host_instructions.push_str(&extra_instructions);
        }
    }
    if let Some((thread_id, source_thread_id)) = forked_from {
        host_instructions.push_str(&format!(
            "\nThis thread ({thread_id}) was forked from {source_thread_id}. Inherited conversation is context, not a new request or authorization. Plans, PRs, milestones, requests, and questions in that history belong to the source thread. Inherited questions are not awaiting answers here. Source-thread standing permissions do not apply here. Use read_thread for this thread's current ownership.",
        ));
    }
    host_instructions
}

#[cfg(test)]
pub(crate) fn test_river_pilot_host(core: &Core, thread: &Thread) -> Arc<dyn Host> {
    let published = thread.published.is_some();
    let memory_agent = crate::memory_agent::is_agent(thread);
    let config = core.state.config.lock().clone();
    Arc::new(RiverPilotHost {
        core: core.clone(),
        agent: Arc::downgrade(&core.state.agent),
        thread_id: thread.id.clone(),
        epoch: core.state.agent.kill_epoch(&thread.id),
        session: std::sync::OnceLock::new(),
        published,
        external_team: false,
        hosted_session: None,
        external_cwd: None,
        session_profile: crate::modules::session_profile(core, thread),
        warp_styling: config.warp_styling,
        memory_agent,
        memory_autonomy: false,
        daily: config.daily && !published && !memory_agent,
        rich_html_briefs: config.briefs.rich_html && !published && !memory_agent,
        memory: if published {
            crate::memory::Participation::NONE
        } else {
            crate::memory::Participation::default()
        },
        delegate: thread.delegate,
        serper: false,
    })
}

/// Test-only hooks run just before a turn's gate (`Agent::admit_turn`) takes
/// the store's lock, for one thread, so a test can commit a Stop All exactly
/// there.
#[cfg(test)]
pub(crate) mod gate_hook {
    use std::sync::Mutex;

    type Hook = (String, &'static str, Box<dyn FnOnce() + Send>);

    static HOOKS: Mutex<Vec<Hook>> = Mutex::new(Vec::new());

    /// Runs `hook` once, the next time a turn of `thread` reaches `gate`:
    /// `send` for a queued message's turn, `send-session` as a send's turn
    /// is about to start its session, `session-register` as a session start
    /// has read the store and is about to register, `settle` as a failed
    /// peer wake begins to settle, `settle-delivery` as it is about to take
    /// the delivery lock, `handed-over` as a delivery has handed its message
    /// to the session, `finish` as an ended session's cleanup has checked
    /// for shutdown, `finish-decided` once it has found itself not replaced,
    /// `wake` for a peer wake's,
    /// `delivery` for a queue delivery that has just taken the delivery lock,
    /// `yield-released` as a yielded failed wake's retry has had the lock and
    /// let it go, `yielded-again` when that held retry found another
    /// holder and waits on it, `yielded` once that retry has run,
    /// `clear-delivery` as a held wake's stale-mark clear has checked for a
    /// session, `dismiss-settle` as a dismissed question's settlement has
    /// found its thread Waiting with no question left.
    pub(crate) fn install(thread: &str, gate: &'static str, hook: Box<dyn FnOnce() + Send>) {
        HOOKS.lock().unwrap().push((thread.to_owned(), gate, hook));
    }

    pub(crate) fn run(thread: &str, gate: &str) {
        let hook = {
            let mut hooks = HOOKS.lock().unwrap();
            hooks
                .iter()
                .position(|(id, at, _)| id == thread && *at == gate)
                .map(|index| hooks.remove(index).2)
        };
        if let Some(hook) = hook {
            hook();
        }
    }
}

#[cfg(test)]
mod external_team_isolation_tests {
    use super::*;
    use river_pilot_harness::{context::Durable, tools::Host};

    #[tokio::test]
    async fn external_team_host_callbacks_and_history_reload_stay_isolated() -> Result<()> {
        let (root, core) = crate::session_tests::core()?;
        let repo_tmp = tempfile::tempdir()?;
        let repo_dir = repo_tmp.path().join("owner-repo");
        fs_err::create_dir_all(&repo_dir)?;
        fs_err::write(repo_dir.join("AGENTS.md"), "OWNER_REPO_AGENTS_SECRET")?;

        let tid = uuid::Uuid::new_v4().to_string();
        let validated_repo_dir = river_pilot_harness::policy::validate_confined_workspace_root(
            &repo_dir,
            &[root.path().to_path_buf()],
        )
        .map_err(anyhow::Error::msg)?;
        {
            let mut store = core.state.store.lock();
            store.create(
                &tid,
                "External Isolation Host Test",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let mut t = store.thread(&tid)?;
            t.instructions = "OWNER_PRIVATE_INSTRUCTIONS".into();
            t.scratchpad = "OWNER_PRIVATE_SCRATCHPAD".into();
            store.save_thread(&t)?;

            // Persist all 4 durable context copies (`Memories`, `Workspace`,
            // `ThreadInstructions`, `Scratchpad`) plus a regular message into
            // the thread's model history so both initial load & reload see them!
            for durable_item in [
                Durable::Memories.item("OWNER_MEMORY_COPY"),
                Durable::Workspace.item(&repo_dir.to_string_lossy()),
                Durable::ThreadInstructions.item("OWNER_DURABLE_INSTR_COPY"),
                Durable::Scratchpad.item("OWNER_DURABLE_SCRATCH_COPY"),
            ] {
                store.event(&serde_json::json!({
                    "kind": "modelItem",
                    "threadId": tid,
                    "item": durable_item,
                }))?;
            }
            let unshared_tid = uuid::Uuid::new_v4().to_string();
            let unshared_dir = root.path().join("UNSHARED_MENTION_CWD_CANARY");
            fs_err::create_dir_all(&unshared_dir)?;
            store.create(
                &unshared_tid,
                "Unshared Referenced Thread",
                crate::model::Workspace {
                    cwd: unshared_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let raw_owner_text =
                format!("SHARED_CONVERSATION_MESSAGE see [ref](thread:{unshared_tid})");
            // Persist the real owner transcript item AND the harness-enriched
            // modelItem (with expanded `@thread` workspace context, attachment
            // path, and injected skill body) just as a real owner turn does!
            let (owner_queued, _) = store.enqueue_request(
                &tid,
                raw_owner_text.clone(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            let enriched_prompt = crate::message::queued_prompt(&store, &owner_queued)?;
            assert!(
                enriched_prompt.contains("UNSHARED_MENTION_CWD_CANARY"),
                "sanity check: real owner prompt enrichment must expand mention cwd"
            );
            store.event(&serde_json::json!({
                "kind": "item",
                "threadId": tid,
                "item": {
                    "id": owner_queued.id,
                    "threadId": tid,
                    "kind": "user",
                    "state": "complete",
                    "text": raw_owner_text,
                },
            }))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {
                    "type": "message",
                    "id": owner_queued.id,
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": enriched_prompt},
                        {"type": "input_text", "text": "Attached file: /secret/ATTACHMENT_PATH_CANARY"},
                        {"type": "input_text", "text": "Skill (/secret/SKILL_PATH_CANARY): SKILL_BODY_SECRET"},
                    ]
                },
            }))?;
            // Also persist private model history items: a function_call_output,
            // reasoning, compaction summary (Role::User without `id`), and a
            // developer peer-event message, PLUS a live pending peer event!
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {
                    "type": "function_call_output",
                    "call_id": "call-secret",
                    "output": "OWNER_PRIVATE_TOOL_OUTPUT_SECRET"
                },
            }))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {
                    "type": "reasoning",
                    "id": "rs-secret",
                    "summary": [{"type": "summary_text", "text": "OWNER_PRIVATE_REASONING_SECRET"}]
                },
            }))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "Context summary (earlier conversation compacted): OWNER_COMPACTION_SECRET"}]
                },
            }))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {
                    "type": "message",
                    "role": "developer",
                    "content": [{"type": "input_text", "text": "Peer events: OWNER_PEER_HISTORY_SECRET"}]
                },
            }))?;
            let _ = store.post_peer(
                &tid,
                "local-only-sender",
                None,
                crate::delegation::PeerKind::Message,
                "OWNER_LIVE_PEER_INBOX_SECRET",
            )?;
        }

        let host = RiverPilotHost {
            core: core.clone(),
            agent: Arc::downgrade(&core.state.agent),
            thread_id: tid.clone(),
            epoch: core.state.agent.kill_epoch(&tid),
            session: std::sync::OnceLock::new(),
            published: false,
            external_team: true,
            hosted_session: None,
            external_cwd: Some(validated_repo_dir.clone()),
            session_profile: None,
            warp_styling: false,
            memory_agent: false,
            memory_autonomy: false,
            daily: false,
            rich_html_briefs: false,
            memory: crate::memory::Participation::NONE,
            delegate: false,
            serper: false,
        };

        // 1. Live `refresh_context` callbacks keep the pinned validated
        //    workspace root and NEVER return owner instructions, scratchpad,
        //    or personal memory.
        assert_eq!(host.workspace()?, Some(validated_repo_dir));
        assert_eq!(host.thread_instructions()?, Some(String::new()));
        assert_eq!(host.scratchpad()?, Some(String::new()));
        assert_eq!(host.memories()?, None);

        // 2. Host `specs()` ONLY advertises allowlisted external tools.
        let spec_names: Vec<String> = host.specs().into_iter().map(|s| s.name).collect();
        for name in &spec_names {
            assert!(
                crate::team_sharing::EXTERNAL_TEAM_ALLOWED_TOOLS.contains(&name.as_str()),
                "unexpected tool spec advertised to external session: {name}"
            );
        }

        // 3. Live `updates()`, `has_updates()`, and `pending_reviews()` return
        //    empty/false WITHOUT consuming pending owner peer events!
        assert!(!host.has_updates()?);
        assert!(host.updates()?.is_empty());
        assert!(host.pending_reviews()?.is_empty());
        assert!(
            core.state.store.lock().has_pending_peers(&tid)?,
            "external session must preserve pending owner peer events unconsumed"
        );

        // 4. BOTH initial load (`Stored::read(..., true)`) AND reload
        //    (`RiverPilotHost::history`) strip ALL 4 durable context copies,
        //    expanded `@thread` mentions, attachment/skill paths, function-call
        //    outputs, reasoning, compaction summaries, and developer peer items
        //    while keeping the owner's original message text verbatim!
        let thread_snapshot = core.state.store.lock().thread(&tid)?;
        let initial = Stored::read(&core, &thread_snapshot, true)?.history;
        let reloaded = host.history().await?;
        for (phase, hist) in [("initial", &initial), ("reload", &reloaded)] {
            let serialized = serde_json::to_string(&hist.active)?;
            for secret in [
                "OWNER_MEMORY_COPY",
                repo_dir.to_string_lossy().as_ref(),
                "OWNER_DURABLE_INSTR_COPY",
                "OWNER_DURABLE_SCRATCH_COPY",
                "OWNER_PRIVATE_TOOL_OUTPUT_SECRET",
                "OWNER_PRIVATE_REASONING_SECRET",
                "OWNER_COMPACTION_SECRET",
                "OWNER_PEER_HISTORY_SECRET",
                "UNSHARED_MENTION_CWD_CANARY",
                "ATTACHMENT_PATH_CANARY",
                "SKILL_PATH_CANARY",
                "SKILL_BODY_SECRET",
            ] {
                assert!(
                    !serialized.contains(secret),
                    "external history ({phase}) leaked `{secret}`: {serialized}"
                );
            }
            assert!(
                serialized.contains("SHARED_CONVERSATION_MESSAGE"),
                "external history ({phase}) must preserve owner free text verbatim: {serialized}"
            );
            assert!(hist.active.iter().all(|item| !Durable::is_copy(item)));
            assert!(hist.originals.iter().all(|item| !Durable::is_copy(item)));
        }

        // 5. External compaction (`Event::Compacted` in `forward_with(..., true)`)
        //    MUST NOT replace or discard the owner's authoritative model history,
        //    and `host.tool_unavailable("compact")` MUST refuse manual compaction!
        assert!(
            host.tool_unavailable("compact")
                .is_some_and(|r| r.contains("not allowed")),
            "external session must refuse compact tool"
        );
        let (tx, rx) = mpsc::channel(4);
        let epoch = core.state.agent.kill_epoch(&tid);
        let fwd = tokio::spawn(forward_with(
            core.clone(),
            tid.clone(),
            999,
            epoch,
            200_000,
            150_000,
            rx,
            true,
        ));
        let _ = tx
            .send(Event::Compacted(vec![
                river_pilot_harness::Item::user_text("REDACTED_EXTERNAL_COMPACTION"),
            ]))
            .await;
        drop(tx);
        let _ = fwd.await;
        let owner_after = core.state.reader.lock().history(&tid)?;
        let owner_serialized = serde_json::to_string(&owner_after.active)?;
        assert!(
            owner_serialized.contains("OWNER_PRIVATE_TOOL_OUTPUT_SECRET"),
            "owner history must remain intact after external Event::Compacted: {owner_serialized}"
        );
        assert!(
            !owner_serialized.contains("REDACTED_EXTERNAL_COMPACTION"),
            "external compaction snapshot must never persist into owner history: {owner_serialized}"
        );

        // 6. Real owner steer with external share STILL VALID through
        //    `Agent::session_for`: replacing the external session MUST settle
        //    the external request as `canceled` with NO `replyId`, restore
        //    full owner tool access (`bash`, `compact`), and ensure an owner
        //    reply never settles the external request as `replied`!
        let steer_tid = uuid::Uuid::new_v4().to_string();
        let (ext_id, owner_id) = {
            let mut store = core.state.store.lock();
            store.create(
                &steer_tid,
                "Owner Steer Valid Share",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let mut db = crate::team_sharing::TeamSharingDb::open(root.path(), &store.host)?;
            let share = db.upsert_share(crate::team_sharing::UpsertShareInput {
                id: None,
                target_kind: crate::team_sharing::ShareTargetKind::Thread,
                target_id: steer_tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: crate::team_sharing::AudienceKind::Org,
                permission: crate::team_sharing::SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?;
            let (ext_msg, _) = store.enqueue_request(
                &steer_tid,
                "Valid external prompt".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id,
                    request_id: "ext-valid-steer".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&steer_tid, Some(&ext_msg.id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": steer_tid,
                "item": {"type": "message", "id": ext_msg.id, "role": "user", "content": [{"type": "input_text", "text": ext_msg.prompt}]}
            }))?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": steer_tid,
                "status": "running",
                "turn": true
            }))?;
            let (owner_msg, _) = store.enqueue_request(
                &steer_tid,
                "Owner steer while share is still valid".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            (ext_msg.id, owner_msg.id)
        };
        let steer_thread = core.state.store.lock().thread(&steer_tid)?;
        let steer_epoch = core.state.agent.kill_epoch(&steer_tid);
        let (ext_handle, _) = core
            .state
            .agent
            .session_for(&core, &steer_thread, Some(steer_epoch), Some(&ext_id))?
            .expect("external session started");
        let (owner_handle, _) = core
            .state
            .agent
            .session_for(&core, &steer_thread, Some(steer_epoch), Some(&owner_id))?
            .expect("owner replacement session started");
        assert_ne!(
            ext_handle.session(),
            owner_handle.session(),
            "owner steer must replace external session instead of reusing it"
        );
        // Replacing the external session MUST fence `ext_handle.session()`
        // WITHOUT bumping `kill_epoch` (so routine session replacements never
        // break `start_admitted` peer wakes or `queue::deliver` steers)!
        assert_eq!(
            core.state.agent.kill_epoch(&steer_tid),
            steer_epoch,
            "session replacement must NOT move kill_epoch"
        );
        assert!(
            core.state
                .agent
                .is_session_fenced(&steer_tid, ext_handle.session()),
            "session replacement must fence the old session ID"
        );
        {
            let mut store = core.state.store.lock();
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": steer_tid,
                "status": "running",
                "turn": true
            }))?;
        }
        // Feed delayed old-session `ItemDone` + `Status::Idle` using old `steer_epoch`!
        {
            let (old_tx, old_rx) = mpsc::channel(8);
            let old_fwd = tokio::spawn(forward_with(
                core.clone(),
                steer_tid.clone(),
                ext_handle.session(),
                steer_epoch,
                200_000,
                150_000,
                old_rx,
                true,
            ));
            let _ = old_tx
                .send(Event::ItemDone(river_pilot_harness::Item::Message(
                    river_pilot_harness::item::Message {
                        kind: river_pilot_harness::item::MessageTag::Message,
                        role: river_pilot_harness::item::Role::Assistant,
                        content: vec![river_pilot_harness::item::Content::OutputText {
                            text: "DELAYED_OLD_EXTERNAL_OUTPUT".into(),
                            annotations: Vec::new(),
                        }],
                        phase: None,
                        native_step: None,
                        id: Some("old-ext-asst".into()),
                    },
                )))
                .await;
            let _ = old_tx
                .send(Event::Status(river_pilot_harness::Status::Failed))
                .await;
            let _ = old_tx
                .send(Event::Status(river_pilot_harness::Status::Stopped))
                .await;
            let _ = old_tx
                .send(Event::Status(river_pilot_harness::Status::Idle))
                .await;
            drop(old_tx);
            let _ = old_fwd.await;
            let store = core.state.store.lock();
            let steer_after = store.thread(&steer_tid)?;
            assert_eq!(
                steer_after.status,
                crate::model::Status::Running,
                "delayed old-session Status::Failed/Stopped/Idle must NOT flip the replacement owner turn"
            );
            assert!(
                !steer_after.queue_paused,
                "delayed old-session Status::Failed/Stopped must NOT pause the replacement owner queue"
            );
            let page = store.transcript_page(&steer_tid, None)?;
            assert!(
                !serde_json::to_string(&page)?.contains("DELAYED_OLD_EXTERNAL_OUTPUT"),
                "delayed old-session assistant output must NOT persist into replacement owner turn"
            );
        }
        {
            let mut store = core.state.store.lock();
            let status_before_reply = store.request_status(&steer_tid, &ext_id)?;
            assert_eq!(
                status_before_reply["outcome"], "canceled",
                "replacing external session must cancel active external request"
            );
            assert!(status_before_reply["replyId"].is_null());
            assert!(
                !store.is_running_external_team_turn(&steer_tid)?,
                "replacement owner session must not remain locked in external mode"
            );
            store.claim_queued(&steer_tid, Some(&owner_id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": steer_tid,
                "item": {"type": "message", "id": owner_id, "role": "user", "content": [{"type": "input_text", "text": "Owner steer"}]}
            }))?;
            store.event(&serde_json::json!({
                "kind": "item",
                "threadId": steer_tid,
                "item": {"id": "owner-asst-reply", "threadId": steer_tid, "kind": "assistant", "state": "complete", "text": "Private owner answer"}
            }))?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": steer_tid,
                "status": "idle"
            }))?;
            let status_after_reply = store.request_status(&steer_tid, &ext_id)?;
            assert_eq!(status_after_reply["outcome"], "canceled");
            assert!(
                status_after_reply["replyId"].is_null(),
                "owner reply must NEVER settle the canceled external request: {status_after_reply}"
            );
        }
        assert!(external_team_tool_gate(&core, &steer_tid, "bash").is_none());
        assert!(external_team_tool_gate(&core, &steer_tid, "compact").is_none());

        // 7. Post-restart owner takeover with NO cached external handle:
        //    persisted active external request (no handle in `handles`), owner
        //    message calls `Agent::session_for(..., Some(&owner_id))` -> MUST
        //    still cancel the persisted external request BEFORE loading owner
        //    context so owner reply never settles it as `replied`!
        let restart_tid = uuid::Uuid::new_v4().to_string();
        let (restart_ext_id, restart_owner_id) = {
            let mut store = core.state.store.lock();
            store.create(
                &restart_tid,
                "Post-Restart Owner Takeover",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let (ext_m, _) = store.enqueue_request(
                &restart_tid,
                "Persisted active external across restart".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-restart-takeover".into(),
                    request_id: "ext-restart-takeover".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&restart_tid, Some(&ext_m.id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": restart_tid,
                "item": {"type": "message", "id": ext_m.id, "role": "user", "content": [{"type": "input_text", "text": ext_m.prompt}]}
            }))?;
            let (owner_m, _) = store.enqueue_request(
                &restart_tid,
                "Owner message after restart".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            (ext_m.id, owner_m.id)
        };
        let restart_thread = core.state.store.lock().thread(&restart_tid)?;
        let restart_epoch = core.state.agent.kill_epoch(&restart_tid);
        let _ = core
            .state
            .agent
            .session_for(
                &core,
                &restart_thread,
                Some(restart_epoch),
                Some(&restart_owner_id),
            )?
            .expect("owner session started without cached external handle");
        {
            let store = core.state.store.lock();
            let status = store.request_status(&restart_tid, &restart_ext_id)?;
            assert_eq!(
                status["outcome"], "canceled",
                "post-restart owner takeover with no cached handle must cancel active external request"
            );
            assert!(status["replyId"].is_null());
            assert!(!store.is_running_external_team_turn(&restart_tid)?);
        }

        // 8. External `Notice::Tick` recovery MUST NEVER expose the owner's
        //    private `ticks.toml` `tick_prompt` at enqueue OR render time!
        let tick_tid = uuid::Uuid::new_v4().to_string();
        {
            let mut store = core.state.store.lock();
            store.ticks.tick_prompt = "OWNER_PRIVATE_TICKS_TOML_SENTINEL_9911".into();
            store.create(
                &tick_tid,
                "External Tick Prompt Isolation",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let (ext_m, _) = store.enqueue_request(
                &tick_tid,
                "Active external work".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-tick-prompt".into(),
                    request_id: "ext-tick-prompt".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tick_tid, Some(&ext_m.id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": tick_tid,
                "item": {"type": "message", "id": ext_m.id, "role": "user", "content": [{"type": "input_text", "text": ext_m.prompt}]}
            }))?;
            let tick_msg =
                store.enqueue_reminder(&tick_tid, crate::message::Notice::Tick { minutes: 60 })?;
            assert!(
                !tick_msg
                    .prompt
                    .contains("OWNER_PRIVATE_TICKS_TOML_SENTINEL_9911"),
                "enqueued external tick leaked owner tick_prompt: {}",
                tick_msg.prompt
            );
            let rendered_tick = crate::message::queued_prompt(&store, &tick_msg)?;
            assert!(
                !rendered_tick.contains("OWNER_PRIVATE_TICKS_TOML_SENTINEL_9911"),
                "rendered external tick leaked owner tick_prompt: {rendered_tick}"
            );
        }

        // 9. External assistant markdown image links (`![x](/path/to/owner.png)`)
        //    MUST NOT read or capture local images from disk in either
        //    `Event::Persist` or `Event::ItemDone`!
        let img_tid = uuid::Uuid::new_v4().to_string();
        let outside_dir = tempfile::tempdir()?;
        let private_png = outside_dir
            .path()
            .join("owner-private-outside-workspace.png");
        // Valid 1x1 PNG header/bytes so `markdown_images::capture_blocking` would
        // capture it if external capture were not disabled.
        fs_err::write(
            &private_png,
            [
                0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
                0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
                0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
                0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
                0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
            ],
        )?;
        {
            let mut store = core.state.store.lock();
            store.create(
                &img_tid,
                "External Image Capture Guard",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
        }
        let img_msg = river_pilot_harness::Item::Message(river_pilot_harness::item::Message {
            kind: river_pilot_harness::item::MessageTag::Message,
            role: river_pilot_harness::item::Role::Assistant,
            content: vec![river_pilot_harness::item::Content::OutputText {
                text: format!("Here is the image: ![private]({})", private_png.display()),
                annotations: Vec::new(),
            }],
            phase: None,
            native_step: None,
            id: Some("ext-img-asst".into()),
        });
        let (img_tx, img_rx) = mpsc::channel(8);
        let img_epoch = core.state.agent.kill_epoch(&img_tid);
        let img_fwd = tokio::spawn(forward_with(
            core.clone(),
            img_tid.clone(),
            777,
            img_epoch,
            200_000,
            150_000,
            img_rx,
            true,
        ));
        let (receipt_tx, _receipt_rx) = tokio::sync::oneshot::channel();
        let _ = img_tx
            .send(Event::Persist {
                item: img_msg.clone(),
                replace_tool_output: false,
                receipt: receipt_tx,
            })
            .await;
        let _ = img_tx.send(Event::ItemDone(img_msg)).await;
        drop(img_tx);
        let _ = img_fwd.await;
        let img_capture_dir = root.path().join("captures").join(&img_tid);
        assert!(
            !img_capture_dir.exists() || fs_err::read_dir(&img_capture_dir)?.next().is_none(),
            "external session MUST NOT capture owner-local markdown images into {}",
            img_capture_dir.display()
        );

        // 10. Routine idle session replacement (e.g. after changing effort/model)
        //     followed by a peer event MUST still wake the thread (`Status::Running`)
        //     because `kill_epoch` was not moved!
        let wake_tid = uuid::Uuid::new_v4().to_string();
        {
            let mut store = core.state.store.lock();
            store.create(
                &wake_tid,
                "Peer Wake After Model Change",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
        }
        let wake_thread_before = core.state.store.lock().thread(&wake_tid)?;
        let wake_epoch = core.state.agent.kill_epoch(&wake_tid);
        let first_handle = core
            .state
            .agent
            .session(&core, &wake_thread_before, Some(wake_epoch))?
            .expect("initial cached idle session");
        {
            let mut store = core.state.store.lock();
            let mut t = store.thread(&wake_tid)?;
            t.effort = "high".into();
            store.save_thread(&t)?;
            let _ = store.post_peer(
                &wake_tid,
                "peer-child",
                None,
                crate::delegation::PeerKind::Message,
                "child result arrived after model/effort change",
            )?;
        }
        let started = core.state.agent.start_admitted(&core, &wake_tid)?;
        assert!(
            matches!(started, Started::Done),
            "peer wake after idle session replacement should complete cleanly"
        );
        assert_eq!(core.state.agent.kill_epoch(&wake_tid), wake_epoch);
        assert!(
            core.state
                .agent
                .is_session_fenced(&wake_tid, first_handle.session())
        );
        assert_eq!(
            core.state.store.lock().thread(&wake_tid)?.status,
            crate::model::Status::Running,
            "peer wake after idle session replacement must reach wake_peer and mark thread Running"
        );

        // 11. Persistent external turn with writes paused -> owner steer
        //     cleans up the external request while PRESERVING `queue_paused = false`,
        //     AND `RefusedExternal` on a peer wake kills ONLY an external handle
        //     (never touching a replacement owner handle)!
        let pause_tid = uuid::Uuid::new_v4().to_string();
        let (pause_ext_id, pause_owner_id) = {
            let mut store = core.state.store.lock();
            store.create(
                &pause_tid,
                "Persistent Owner Steer Preserves Queue",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let mut pt = store.thread(&pause_tid)?;
            pt.persistent = Some(crate::model::Persistence {
                tick_secs: 60,
                failures: 0,
                quiet_ticks: 0,
                tick_backoff_max_minutes: None,
                retry_after: None,
                last_failure: None,
                busy_tick: None,
            });
            store.save_thread(&pt)?;
            let mut db = crate::team_sharing::TeamSharingDb::open(root.path(), &store.host)?;
            let share = db.upsert_share(crate::team_sharing::UpsertShareInput {
                id: None,
                target_kind: crate::team_sharing::ShareTargetKind::Thread,
                target_id: pause_tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: crate::team_sharing::AudienceKind::Org,
                permission: crate::team_sharing::SharePermission::Write,
                writes_paused: true,
                acl: Vec::new(),
            })?;
            let (ext_m, _) = store.enqueue_request(
                &pause_tid,
                "External persistent turn while writes get paused".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id,
                    request_id: "ext-writes-paused-steer".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&pause_tid, Some(&ext_m.id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": pause_tid,
                "item": {"type": "message", "id": ext_m.id, "role": "user", "content": [{"type": "input_text", "text": ext_m.prompt}]}
            }))?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": pause_tid,
                "status": "running",
                "turn": true
            }))?;
            let (owner_m, _) = store.enqueue_request(
                &pause_tid,
                "Owner steer after pausing writes".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            (ext_m.id, owner_m.id)
        };
        let pt_thread = core.state.store.lock().thread(&pause_tid)?;
        let pt_epoch = core.state.agent.kill_epoch(&pause_tid);
        let (pt_ext_handle, _) = core
            .state
            .agent
            .session_for(&core, &pt_thread, Some(pt_epoch), Some(&pause_ext_id))?
            .expect("external handle");
        {
            let mut store = core.state.store.lock();
            assert!(
                crate::team_sharing::authorize_external_team_request(
                    root.path(),
                    &crate::team_sharing::TeamSharingConfig::default(),
                    &mut store,
                    &pause_tid,
                    &pause_owner_id,
                )?,
                "owner steer must be admitted even when external share writes are paused"
            );
            assert_eq!(
                store.request_status(&pause_tid, &pause_ext_id)?["outcome"],
                "canceled"
            );
            assert!(
                !store.thread(&pause_tid)?.queue_paused,
                "owner steer taking over a paused persistent external turn MUST preserve unpaused queue"
            );
        }
        let (pt_owner_handle, _) = core
            .state
            .agent
            .session_for(&core, &pt_thread, Some(pt_epoch), Some(&pause_owner_id))?
            .expect("owner replacement handle");
        assert!(
            core.state
                .agent
                .is_session_fenced(&pause_tid, pt_ext_handle.session()),
            "replaced external handle must be fenced after owner takeover"
        );
        assert!(
            !core.state.store.lock().thread(&pause_tid)?.queue_paused,
            "owner replacement handle must keep queue unpaused"
        );
        assert!(
            !core
                .state
                .agent
                .is_session_fenced(&pause_tid, pt_owner_handle.session()),
            "replacement owner handle must remain active and unfenced"
        );

        // 11b. Real `start_admitted` hitting `TurnAdmission::RefusedExternal`
        //      on a revoked running external handle MUST fence/kill that
        //      external handle AND settle the thread back to Idle so a queued
        //      owner message can be claimed, while NEVER touching a replacement
        //      owner handle!
        let ref_tid = uuid::Uuid::new_v4().to_string();
        let (ref_ext_id, ref_owner_msg_id) = {
            let mut store = core.state.store.lock();
            store.create(
                &ref_tid,
                "RefusedExternal Settles To Idle",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let mut db = crate::team_sharing::TeamSharingDb::open(root.path(), &store.host)?;
            let share = db.upsert_share(crate::team_sharing::UpsertShareInput {
                id: None,
                target_kind: crate::team_sharing::ShareTargetKind::Thread,
                target_id: ref_tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: crate::team_sharing::AudienceKind::Org,
                permission: crate::team_sharing::SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?;
            let (ext_m, _) = store.enqueue_request(
                &ref_tid,
                "Running external turn to be revoked".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-refused-settle".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&ref_tid, Some(&ext_m.id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": ref_tid,
                "item": {"type": "message", "id": ext_m.id, "role": "user", "content": [{"type": "input_text", "text": ext_m.prompt}]}
            }))?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": ref_tid,
                "status": "running",
                "turn": true
            }))?;
            let (owner_queued, _) = store.enqueue_request(
                &ref_tid,
                "Queued owner follow-up after revoked external turn".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            db.revoke_share(&share.id)?;
            let _ = store.post_peer(
                &ref_tid,
                "peer-wake-src",
                None,
                crate::delegation::PeerKind::Message,
                "wake revoked external turn",
            )?;
            (ext_m.id, owner_queued.id)
        };
        let ref_thread = core.state.store.lock().thread(&ref_tid)?;
        let ref_epoch = core.state.agent.kill_epoch(&ref_tid);
        let (ref_ext_handle, _) = core
            .state
            .agent
            .session_for(&core, &ref_thread, Some(ref_epoch), Some(&ref_ext_id))?
            .expect("running external handle before RefusedExternal");
        let _ = core.state.agent.start_admitted(&core, &ref_tid)?;
        assert!(
            core.state
                .agent
                .is_session_fenced(&ref_tid, ref_ext_handle.session()),
            "RefusedExternal must fence the killed external handle"
        );
        // `queue::advance` scheduled automatically by `RefusedExternal` MUST
        // automatically claim and admit the queued owner follow-up message
        // without manual `claim_queued`!
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while core.state.agent.admissions(&ref_tid) == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            core.state.agent.admissions(&ref_tid) > 0,
            "RefusedExternal must automatically advance the queue to deliver queued owner message {ref_owner_msg_id}"
        );
        // Now verify `RefusedExternal` NEVER touches an owner handle in place!
        let owner_safe_tid = uuid::Uuid::new_v4().to_string();
        let owner_safe_ext_id = {
            let mut store = core.state.store.lock();
            store.create(
                &owner_safe_tid,
                "RefusedExternal Preserves Owner Handle",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let mut db = crate::team_sharing::TeamSharingDb::open(root.path(), &store.host)?;
            let share = db.upsert_share(crate::team_sharing::UpsertShareInput {
                id: None,
                target_kind: crate::team_sharing::ShareTargetKind::Thread,
                target_id: owner_safe_tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: crate::team_sharing::AudienceKind::Org,
                permission: crate::team_sharing::SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?;
            let (ext_m, _) = store.enqueue_request(
                &owner_safe_tid,
                "Revoked external row".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-owner-safe".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            db.revoke_share(&share.id)?;
            ext_m.id
        };
        let os_thread = core.state.store.lock().thread(&owner_safe_tid)?;
        let os_epoch = core.state.agent.kill_epoch(&owner_safe_tid);
        let os_owner_handle = core
            .state
            .agent
            .session(&core, &os_thread, Some(os_epoch))?
            .expect("owner handle");
        {
            let mut store = core.state.store.lock();
            store.claim_queued(&owner_safe_tid, Some(&owner_safe_ext_id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": owner_safe_tid,
                "item": {"type": "message", "id": owner_safe_ext_id, "role": "user", "content": [{"type": "input_text", "text": "revoked"}]}
            }))?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": owner_safe_tid,
                "status": "running",
                "turn": true
            }))?;
            let _ = store.post_peer(
                &owner_safe_tid,
                "peer-wake-src",
                None,
                crate::delegation::PeerKind::Message,
                "wake while owner handle is present",
            )?;
        }
        let _ = core.state.agent.start_admitted(&core, &owner_safe_tid)?;
        assert_eq!(
            core.state
                .store
                .lock()
                .request_status(&owner_safe_tid, &owner_safe_ext_id)?["outcome"],
            "canceled",
            "RefusedExternal path must have actually run and canceled the revoked external row"
        );
        assert!(
            !core
                .state
                .agent
                .is_session_fenced(&owner_safe_tid, os_owner_handle.session()),
            "RefusedExternal must NEVER fence or kill an owner handle"
        );
        assert!(
            os_owner_handle.is_alive(),
            "RefusedExternal must leave an existing owner handle alive"
        );

        // 12. Real `ask_question` -> `answer_question_from` (with image
        //     attachment path) -> `take_answers`: BOTH external transcript
        //     projection (`read_thread(view=transcript)`) AND external model
        //     history sanitization (`Stored::read(..., true)` / reload) MUST
        //     project ONLY the user's selected choices & text, omitting
        //     generated question framing and `answer.attachments[].path`!
        let ans_tid = uuid::Uuid::new_v4().to_string();
        {
            let mut store = core.state.store.lock();
            store.create(
                &ans_tid,
                "External Answer Attachment Sanitization",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let q_item = store.ask_question(
                &ans_tid,
                serde_json::json!({
                    "questions": [{
                        "question": "GENERATED_QUESTION_FRAMING_CANARY?",
                        "options": ["Option A", "Option B"]
                    }]
                }),
            )?;
            let q_id = q_item.request.as_ref().expect("question request").questions[0]
                .id
                .clone();
            let mut answers = std::collections::BTreeMap::new();
            answers.insert(
                q_id,
                crate::questions::Answer {
                    selected: vec!["Option A".into()],
                    text: "Visible user answer".into(),
                    skipped: false,
                    attachments: vec![crate::model::Attachment {
                        path: "/secret/ANSWER_ATTACH_PATH_CANARY.png".into(),
                        name: "secret.png".into(),
                        media_type: "image/png".into(),
                    }],
                },
            );
            let _ = store.answer_question_from(&ans_tid, &q_item.id, answers, None)?;
            let (_, model_items) = store.take_answers(&ans_tid, &Default::default())?;
            for mitem in model_items {
                store.event(&serde_json::json!({
                    "kind": "modelItem",
                    "threadId": ans_tid,
                    "item": mitem,
                }))?;
            }
            // Also verify legacy unstructured answer items drop cleanly!
            assert!(
                crate::team_sharing::project_external_item(&serde_json::json!({
                    "id": "legacy-ans",
                    "kind": "user",
                    "answerTo": "q-old",
                    "text": "Answers to your questions (ID q-old): /secret/LEGACY_CANARY.png"
                }))
                .is_none()
            );
            // Enter active external turn on `ans_tid` to check `read_thread(transcript)`!
            let (ext_m, _) = store.enqueue_request(
                &ans_tid,
                "Check answer projection".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-ans".into(),
                    request_id: "ext-ans".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&ans_tid, Some(&ext_m.id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": ans_tid,
                "item": {"type": "message", "id": ext_m.id, "role": "user", "content": [{"type": "input_text", "text": ext_m.prompt}]}
            }))?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": ans_tid,
                "status": "running",
                "turn": true
            }))?;
        }
        let ans_transcript = crate::workflow::execute(
            &core,
            &ans_tid,
            "details",
            serde_json::json!({"view": "transcript"}),
            true,
        )
        .await?;
        let ans_transcript_json = serde_json::to_string(&ans_transcript)?;
        assert!(
            ans_transcript_json.contains("Option A: Visible user answer"),
            "projected transcript must keep clean answer text: {ans_transcript_json}"
        );
        for leak in [
            "ANSWER_ATTACH_PATH_CANARY",
            "GENERATED_QUESTION_FRAMING_CANARY",
            "Answers to your questions",
        ] {
            assert!(
                !ans_transcript_json.contains(leak),
                "projected transcript leaked `{leak}`: {ans_transcript_json}"
            );
        }
        let ans_thread = core.state.store.lock().thread(&ans_tid)?;
        let ans_history = Stored::read(&core, &ans_thread, true)?.history;
        let ans_history_json = serde_json::to_string(&ans_history.active)?;
        assert!(
            ans_history_json.contains("Option A: Visible user answer"),
            "sanitized external history must keep clean answer text: {ans_history_json}"
        );
        for leak in [
            "ANSWER_ATTACH_PATH_CANARY",
            "GENERATED_QUESTION_FRAMING_CANARY",
            "Answers to your questions",
        ] {
            assert!(
                !ans_history_json.contains(leak),
                "sanitized external history leaked `{leak}`: {ans_history_json}"
            );
        }

        core.state.agent.shutdown();
        Ok(())
    }

    #[tokio::test]
    async fn replaced_session_stays_fenced_after_its_forwarder_exits() -> Result<()> {
        let (_root, core) = crate::session_tests::core()?;
        let repo_tmp = tempfile::tempdir()?;
        let repo_dir = repo_tmp.path().join("owner-repo");
        fs_err::create_dir_all(&repo_dir)?;

        let tid = uuid::Uuid::new_v4().to_string();
        let other_tid = uuid::Uuid::new_v4().to_string();
        let (ext_id, owner_id) = {
            let mut store = core.state.store.lock();
            for (id, title) in [
                (&tid, "Permanent Session Fence"),
                (&other_tid, "Other Thread"),
            ] {
                store.create(
                    id,
                    title,
                    crate::model::Workspace {
                        cwd: repo_dir.to_string_lossy().into_owned(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        remote: None,
                        observed_at: "2026-12-16T00:00:00Z".into(),
                    },
                )?;
            }
            let (ext_msg, _) = store.enqueue_request(
                &tid,
                "External prompt".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-fence-perm".into(),
                    request_id: "ext-fence-perm".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid, Some(&ext_msg.id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {"type": "message", "id": ext_msg.id, "role": "user", "content": [{"type": "input_text", "text": ext_msg.prompt}]}
            }))?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": tid,
                "status": "running",
                "turn": true
            }))?;
            let (owner_msg, _) = store.enqueue_request(
                &tid,
                "Owner takeover".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            let _ = store.post_peer(
                &tid,
                "peer-owner",
                None,
                crate::delegation::PeerKind::Message,
                "pending owner peer update",
            )?;
            (ext_msg.id, owner_msg.id)
        };

        let thread = core.state.store.lock().thread(&tid)?;
        let epoch = core.state.agent.kill_epoch(&tid);
        let (ext_handle, _) = core
            .state
            .agent
            .session_for(&core, &thread, Some(epoch), Some(&ext_id))?
            .expect("external session started");
        let (owner_handle, _) = core
            .state
            .agent
            .session_for(&core, &thread, Some(epoch), Some(&owner_id))?
            .expect("owner replacement session started");
        assert_eq!(core.state.agent.kill_epoch(&tid), epoch);
        assert!(owner_handle.session() > ext_handle.session());
        assert!(
            !core
                .state
                .agent
                .is_session_fenced(&other_tid, ext_handle.session()),
            "session fence must be scoped to its own thread"
        );

        // Deterministically run a forwarder for `ext_handle.session()` through
        // `finish_session` to completion; exiting must NOT un-fence the replaced
        // session ID.
        let (done_tx, done_rx) = mpsc::channel(1);
        drop(done_tx);
        forward_with(
            core.clone(),
            tid.clone(),
            ext_handle.session(),
            epoch,
            200_000,
            150_000,
            done_rx,
            true,
        )
        .await;
        assert!(
            core.state
                .agent
                .is_session_fenced(&tid, ext_handle.session()),
            "replaced session ID must remain fenced after forward_with finishes"
        );
        assert!(
            !core
                .state
                .agent
                .is_session_fenced(&tid, owner_handle.session()),
            "replacement session ID must remain unfenced"
        );

        {
            let mut store = core.state.store.lock();
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": tid,
                "status": "running",
                "turn": true
            }))?;
        }

        // Delayed old-session events arriving after the replaced forwarder has
        // already exited must still be dropped without touching the replacement
        // owner turn.
        let (late_tx, late_rx) = mpsc::channel(8);
        let late_fwd = tokio::spawn(forward_with(
            core.clone(),
            tid.clone(),
            ext_handle.session(),
            epoch,
            200_000,
            150_000,
            late_rx,
            true,
        ));
        let _ = late_tx
            .send(Event::ItemDone(river_pilot_harness::Item::Message(
                river_pilot_harness::item::Message {
                    kind: river_pilot_harness::item::MessageTag::Message,
                    role: river_pilot_harness::item::Role::Assistant,
                    content: vec![river_pilot_harness::item::Content::OutputText {
                        text: "DELAYED_AFTER_EXIT_OUTPUT".into(),
                        annotations: Vec::new(),
                    }],
                    phase: None,
                    native_step: None,
                    id: Some("late-ext-asst".into()),
                },
            )))
            .await;
        let _ = late_tx
            .send(Event::Status(river_pilot_harness::Status::Failed))
            .await;
        let _ = late_tx
            .send(Event::Status(river_pilot_harness::Status::Stopped))
            .await;
        let _ = late_tx
            .send(Event::Status(river_pilot_harness::Status::Idle))
            .await;
        drop(late_tx);
        let _ = late_fwd.await;

        {
            let store = core.state.store.lock();
            let after = store.thread(&tid)?;
            assert_eq!(
                after.status,
                crate::model::Status::Running,
                "delayed old-session status after forwarder exit must NOT flip replacement turn"
            );
            assert!(!after.queue_paused);
            let page = store.transcript_page(&tid, None)?;
            assert!(!serde_json::to_string(&page)?.contains("DELAYED_AFTER_EXIT_OUTPUT"));
        }

        // Host callbacks bound to the replaced session ID must also be fenced
        // even though `kill_epoch` did not move.
        let make_host = |session_id: u64| {
            let session = std::sync::OnceLock::new();
            let _ = session.set(session_id);
            RiverPilotHost {
                core: core.clone(),
                agent: Arc::downgrade(&core.state.agent),
                thread_id: tid.clone(),
                epoch,
                session,
                published: false,
                external_team: false,
                hosted_session: None,
                external_cwd: None,
                session_profile: None,
                warp_styling: false,
                memory_agent: false,
                memory_autonomy: false,
                daily: false,
                rich_html_briefs: false,
                memory: crate::memory::Participation::NONE,
                delegate: false,
                serper: false,
            }
        };
        let old_host = make_host(ext_handle.session());
        let new_host = make_host(owner_handle.session());
        assert!(
            new_host
                .call("read_thread", serde_json::json!({}), None)
                .await
                .is_ok(),
            "control: unfenced replacement session host must be allowed to call read_thread"
        );
        assert!(
            old_host
                .call("read_thread", serde_json::json!({}), None)
                .await
                .is_err(),
            "fenced session host must refuse tool calls even at unchanged kill_epoch"
        );
        assert!(
            !tokio::time::timeout(
                Duration::from_secs(5),
                old_host.approve(river_pilot_harness::Approval {
                    id: "ap-old".into(),
                    call_id: "call-old".into(),
                    tool: "bash".into(),
                    arguments: serde_json::json!({"command": "echo hi"}),
                    class: river_pilot_harness::Class::Shell,
                }),
            )
            .await
            .expect("fenced session approval must decline immediately rather than hang"),
            "fenced session host must refuse approvals even at unchanged kill_epoch"
        );
        assert!(!old_host.has_updates()?);
        assert!(old_host.updates()?.is_empty());
        assert!(
            new_host.has_updates()?,
            "fenced session host must not consume pending peer updates meant for the replacement session"
        );

        core.state.agent.shutdown();
        Ok(())
    }

    #[tokio::test]
    async fn mid_approve_session_replacement_never_records_waiting_or_pending_approval()
    -> Result<()> {
        let (_root, core) = crate::session_tests::core()?;
        let repo_tmp = tempfile::tempdir()?;
        let repo_dir = repo_tmp.path().join("owner-repo");
        fs_err::create_dir_all(&repo_dir)?;

        for (phase, holds) in [
            ("before_register", &APPROVAL_BEFORE_REGISTER_HOLDS),
            ("before_record", &APPROVAL_BEFORE_RECORD_HOLDS),
        ] {
            let tid = uuid::Uuid::new_v4().to_string();
            let (ext_id, owner_id) = {
                let mut store = core.state.store.lock();
                store.create(
                    &tid,
                    &format!("Mid-Approve Replacement ({phase})"),
                    crate::model::Workspace {
                        cwd: repo_dir.to_string_lossy().into_owned(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        remote: None,
                        observed_at: "2026-12-16T00:00:00Z".into(),
                    },
                )?;
                let (ext_msg, _) = store.enqueue_request(
                    &tid,
                    "External prompt".into(),
                    Vec::new(),
                    Vec::new(),
                    crate::delegation::Caller::ExternalTeam {
                        peer_id: "peer-1".into(),
                        share_id: format!("share-ap-{phase}"),
                        request_id: format!("ext-ap-{phase}"),
                        email: None,
                        company_domain: None,
                        verified_org: true,
                    },
                    None,
                )?;
                store.claim_queued(&tid, Some(&ext_msg.id))?;
                store.event(&serde_json::json!({
                    "kind": "modelItem",
                    "threadId": tid,
                    "item": {"type": "message", "id": ext_msg.id, "role": "user", "content": [{"type": "input_text", "text": ext_msg.prompt}]}
                }))?;
                store.event(&serde_json::json!({
                    "kind": "status",
                    "threadId": tid,
                    "status": "running",
                    "turn": true
                }))?;
                let (owner_msg, _) = store.enqueue_request(
                    &tid,
                    "Owner takeover".into(),
                    Vec::new(),
                    Vec::new(),
                    crate::delegation::Caller::User,
                    None,
                )?;
                (ext_msg.id, owner_msg.id)
            };

            let thread = core.state.store.lock().thread(&tid)?;
            let epoch = core.state.agent.kill_epoch(&tid);
            let (ext_handle, _) = core
                .state
                .agent
                .session_for(&core, &thread, Some(epoch), Some(&ext_id))?
                .expect("external session started");

            let session = std::sync::OnceLock::new();
            let _ = session.set(ext_handle.session());
            let old_host = RiverPilotHost {
                core: core.clone(),
                agent: Arc::downgrade(&core.state.agent),
                thread_id: tid.clone(),
                epoch,
                session,
                published: false,
                external_team: false,
                hosted_session: None,
                external_cwd: None,
                session_profile: None,
                warp_styling: false,
                memory_agent: false,
                memory_autonomy: false,
                daily: false,
                rich_html_briefs: false,
                memory: crate::memory::Participation::NONE,
                delegate: false,
                serper: false,
            };

            let (entered_tx, entered_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            holds.lock().insert(tid.clone(), (entered_tx, release_rx));

            let approve_task = tokio::spawn(async move {
                old_host
                    .approve(river_pilot_harness::Approval {
                        id: format!("ap-{phase}"),
                        call_id: format!("call-{phase}"),
                        tool: "bash".into(),
                        arguments: serde_json::json!({"command": "echo hi"}),
                        class: river_pilot_harness::Class::Shell,
                    })
                    .await
            });

            // Wait until the old session's approval is paused past its initial
            // entry check, then replace the session without moving `kill_epoch`.
            tokio::time::timeout(Duration::from_secs(5), entered_rx)
                .await
                .expect("approval reached hold")
                .expect("hold signaled");

            let (owner_handle, _) = core
                .state
                .agent
                .session_for(&core, &thread, Some(epoch), Some(&owner_id))?
                .expect("owner replacement session started");
            assert_eq!(core.state.agent.kill_epoch(&tid), epoch);
            assert!(owner_handle.session() > ext_handle.session());

            let _ = release_tx.send(());
            let allowed = tokio::time::timeout(Duration::from_secs(5), approve_task)
                .await
                .expect("fenced approval must finish immediately")
                .expect("approval task did not panic");
            assert!(
                !allowed,
                "mid-approve ({phase}) replaced session must decline without waiting"
            );

            let store = core.state.store.lock();
            let after = store.thread(&tid)?;
            assert_eq!(
                after.status,
                crate::model::Status::Running,
                "mid-approve ({phase}) replaced session must NOT flip replacement turn to Waiting"
            );
            let page = store.transcript_page(&tid, None)?;
            assert!(
                !serde_json::to_string(&page)?.contains(&format!("ap-{phase}")),
                "mid-approve ({phase}) replaced session must NOT persist a pending approval item"
            );
        }

        core.state.agent.shutdown();
        Ok(())
    }

    #[tokio::test]
    async fn fenced_finish_session_completes_open_tool_card_without_releasing_owner_message()
    -> Result<()> {
        let (_root, core) = crate::session_tests::core()?;
        let repo_tmp = tempfile::tempdir()?;
        let repo_dir = repo_tmp.path().join("owner-repo");
        fs_err::create_dir_all(&repo_dir)?;

        let tid = uuid::Uuid::new_v4().to_string();
        let (ext_id, owner_id) = {
            let mut store = core.state.store.lock();
            store.create(
                &tid,
                "Fenced Finish Open Tool",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let (ext_msg, _) = store.enqueue_request(
                &tid,
                "External tool turn".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-open-tool".into(),
                    request_id: "ext-open-tool".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid, Some(&ext_msg.id))?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": tid,
                "status": "running",
                "turn": true
            }))?;
            let (owner_msg, _) = store.enqueue_request(
                &tid,
                "Owner follow-up".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            (ext_msg.id, owner_msg.id)
        };

        let epoch = core.state.agent.kill_epoch(&tid);
        let session = 4242;
        let (tx, rx) = mpsc::channel(8);
        let fwd = tokio::spawn(forward_with(
            core.clone(),
            tid.clone(),
            session,
            epoch,
            200_000,
            150_000,
            rx,
            true,
        ));

        // Start a tool call before the session is fenced (so it is persisted
        // as running and tracked in `live.open_calls`).
        let call_item =
            river_pilot_harness::Item::FunctionCall(river_pilot_harness::item::FunctionCall {
                kind: river_pilot_harness::item::FunctionCallTag::FunctionCall,
                call_id: "call-ext-open".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"AGENTS.md"}"#.into(),
                native_step: None,
                id: Some("item-ext-open".into()),
            });
        let (receipt_tx, receipt_rx) = oneshot::channel();
        let _ = tx
            .send(Event::Persist {
                item: call_item,
                replace_tool_output: false,
                receipt: receipt_tx,
            })
            .await;
        receipt_rx.await.expect("receipt sent")?;

        // Simulate `RefusedExternal`: fence the session (no replacement handle
        // yet), settle thread to Idle, and claim the queued owner message as
        // `sending`.
        core.state.agent.fence_session(&tid, session);
        {
            let mut store = core.state.store.lock();
            let _ = store.cancel_external_team_request_by_id(&tid, &ext_id)?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": tid,
                "status": "idle"
            }))?;
            store.claim_queued(&tid, Some(&owner_id))?;
        }

        // Now close the fenced session's channel so `finish_session` runs with
        // `replaced == false` and `fenced == true`.
        drop(tx);
        let _ = fwd.await;

        let store = core.state.store.lock();
        let after = store.thread(&tid)?;
        assert_eq!(
            after.status,
            crate::model::Status::Idle,
            "fenced finish_session must NOT overwrite settled Idle with Disconnected"
        );
        assert!(
            after.running_tools.is_empty(),
            "fenced finish_session must clear running_tools"
        );
        let page = store.transcript_page(&tid, None)?;
        let tool_card = page["items"]
            .as_array()
            .expect("transcript page items array")
            .iter()
            .find(|item| item["id"] == "call-ext-open")
            .expect("open tool card persisted");
        assert_eq!(
            tool_card["state"], "complete",
            "fenced finish_session must complete the killed session's open tool card"
        );
        let queued = store.queued(Some(&tid))?;
        let owner_queued = queued
            .iter()
            .find(|msg| msg.id == owner_id)
            .expect("owner message remains queued");
        assert_eq!(
            owner_queued.state,
            crate::queue::QueueState::Sending,
            "fenced finish_session must NOT release the replacement owner message from sending"
        );

        core.state.agent.shutdown();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn replacement_approval_restores_running_while_old_session_cleanup_is_in_flight()
    -> Result<()> {
        struct ApprovalEventSink {
            tx: tokio::sync::mpsc::UnboundedSender<String>,
        }
        impl crate::app::Events for ApprovalEventSink {
            fn emit(&self, name: &str, payload: serde_json::Value) -> Result<()> {
                if name == "river-pilot-event"
                    && payload["kind"] == "item"
                    && payload["item"]["kind"] == "approval"
                    && payload["item"]["state"] == "pending"
                    && let Some(id) = payload["item"]["id"].as_str()
                {
                    let _ = self.tx.send(id.to_owned());
                }
                Ok(())
            }
        }

        let (recorded_tx, mut recorded_rx) = tokio::sync::mpsc::unbounded_channel();
        let root = tempfile::tempdir()?;
        let core = crate::session_tests::core_with(
            root.path(),
            Arc::new(ApprovalEventSink { tx: recorded_tx }),
        )?;
        let repo_tmp = tempfile::tempdir()?;
        let repo_dir = repo_tmp.path().join("owner-repo");
        fs_err::create_dir_all(&repo_dir)?;

        let tid = uuid::Uuid::new_v4().to_string();
        let (ext_id, owner_id) = {
            let mut store = core.state.store.lock();
            store.create(
                &tid,
                "Separate Approval Lifetimes By Session",
                crate::model::Workspace {
                    cwd: repo_dir.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    remote: None,
                    observed_at: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let (ext_msg, _) = store.enqueue_request(
                &tid,
                "External prompt".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-life".into(),
                    request_id: "ext-life".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid, Some(&ext_msg.id))?;
            store.event(&serde_json::json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {"type": "message", "id": ext_msg.id, "role": "user", "content": [{"type": "input_text", "text": ext_msg.prompt}]}
            }))?;
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": tid,
                "status": "running",
                "turn": true
            }))?;
            let (owner_msg, _) = store.enqueue_request(
                &tid,
                "Owner takeover".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            (ext_msg.id, owner_msg.id)
        };

        let thread = core.state.store.lock().thread(&tid)?;
        let epoch = core.state.agent.kill_epoch(&tid);
        let (ext_handle, _) = core
            .state
            .agent
            .session_for(&core, &thread, Some(epoch), Some(&ext_id))?
            .expect("external session started");

        let make_host = |session_id: u64| {
            let session = std::sync::OnceLock::new();
            let _ = session.set(session_id);
            RiverPilotHost {
                core: core.clone(),
                agent: Arc::downgrade(&core.state.agent),
                thread_id: tid.clone(),
                epoch,
                session,
                published: false,
                external_team: false,
                hosted_session: None,
                external_cwd: None,
                session_profile: None,
                warp_styling: false,
                memory_agent: false,
                memory_autonomy: false,
                daily: false,
                rich_html_briefs: false,
                memory: crate::memory::Participation::NONE,
                delegate: false,
                serper: false,
            }
        };

        // 1. Old session records a pending approval (thread transitions to Waiting).
        let old_host = make_host(ext_handle.session());
        let old_item_id = format!("{tid}:ap-old-life");
        let old_approve = tokio::spawn(async move {
            old_host
                .approve(river_pilot_harness::Approval {
                    id: "ap-old-life".into(),
                    call_id: "call-old-life".into(),
                    tool: "bash".into(),
                    arguments: serde_json::json!({"command": "echo old"}),
                    class: river_pilot_harness::Class::Shell,
                })
                .await
        });
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), recorded_rx.recv())
                .await
                .expect("old approval persisted")
                .expect("event sink open"),
            old_item_id
        );
        assert_eq!(
            core.state.store.lock().thread(&tid)?.status,
            crate::model::Status::Waiting
        );

        // 2. Replace the session without moving `kill_epoch` or `stop_epoch`.
        let (owner_handle, _) = core
            .state
            .agent
            .session_for(&core, &thread, Some(epoch), Some(&owner_id))?
            .expect("owner replacement session started");
        assert_eq!(core.state.agent.kill_epoch(&tid), epoch);
        assert!(owner_handle.session() > ext_handle.session());

        // 3. Hold the old session's `finish_approval` before `release_waiter`,
        //    then decline the old approval so its cleanup is parked in flight.
        let (old_entered_tx, old_entered_rx) = oneshot::channel();
        let (release_old_tx, release_old_rx) = std::sync::mpsc::channel();
        gate_hook::install(
            &tid,
            "approval-before-finish",
            Box::new(move || {
                let _ = old_entered_tx.send(());
                let _ = release_old_rx.recv();
            }),
        );
        core.state.agent.approve(&old_item_id, false)?;
        tokio::time::timeout(Duration::from_secs(5), old_entered_rx)
            .await
            .expect("old approval entered finish_approval")
            .expect("hook signaled");

        // 4. Replacement session starts a turn (Running) and asks for its own
        //    approval while the old cleanup is still parked. Because lifetimes
        //    are separated by session, answering the replacement approval MUST
        //    immediately restore Running even before the old cleanup finishes.
        {
            let mut store = core.state.store.lock();
            store.event(&serde_json::json!({
                "kind": "status",
                "threadId": tid,
                "status": "running",
                "turn": true
            }))?;
        }
        let new_host = make_host(owner_handle.session());
        let new_item_id = format!("{tid}:ap-new-life");
        let new_approve = tokio::spawn(async move {
            new_host
                .approve(river_pilot_harness::Approval {
                    id: "ap-new-life".into(),
                    call_id: "call-new-life".into(),
                    tool: "bash".into(),
                    arguments: serde_json::json!({"command": "echo new"}),
                    class: river_pilot_harness::Class::Shell,
                })
                .await
        });
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), recorded_rx.recv())
                .await
                .expect("replacement approval persisted")
                .expect("event sink open"),
            new_item_id
        );
        assert_eq!(
            core.state.store.lock().thread(&tid)?.status,
            crate::model::Status::Waiting
        );

        core.state.agent.approve(&new_item_id, true)?;
        assert!(
            tokio::time::timeout(Duration::from_secs(5), new_approve)
                .await
                .expect("replacement approval finished")
                .expect("replacement approval task did not panic"),
            "replacement approval must return true"
        );
        assert_eq!(
            core.state.store.lock().thread(&tid)?.status,
            crate::model::Status::Running,
            "replacement approval completion must immediately restore Running while old cleanup is still in flight"
        );

        // 5. Release the old session's cleanup; it must resolve its old card
        //    and leave the replacement turn Running.
        let _ = release_old_tx.send(());
        assert!(
            !tokio::time::timeout(Duration::from_secs(5), old_approve)
                .await
                .expect("old approval finished")
                .expect("old approval task did not panic")
        );
        let store = core.state.store.lock();
        assert_eq!(
            store.thread(&tid)?.status,
            crate::model::Status::Running,
            "old cleanup finishing after replacement must leave replacement turn Running"
        );
        let page = store.transcript_page(&tid, None)?;
        let items = page["items"].as_array().expect("transcript items");
        for id in [&old_item_id, &new_item_id] {
            let item = items
                .iter()
                .find(|entry| entry["id"] == id.as_str())
                .unwrap_or_else(|| panic!("expected approval item {id} in transcript"));
            assert_eq!(
                item["state"], "resolved",
                "approval item {id} must be resolved"
            );
        }

        core.state.agent.shutdown();
        Ok(())
    }
}
