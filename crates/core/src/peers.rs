//! The other daemons this one is linked to. A peer is reached over the
//! session one of the two opened: this daemon dials the hosts in
//! `hosts.toml` (`link::Link`), and a daemon that dialed this one is
//! served by the daemon's own session loop. Either way the link is
//! symmetric: both ends call each other, each applies the other's events
//! to its replicas, and each syncs the other's threads when the link
//! opens. Over a link this daemon dialed to a peer that runs
//! `link::wire::PEER_TAIL` (`tails`), the copies of the peer's threads
//! follow the peer's change log (`crate::sync::replica`) instead of its
//! snapshots and broadcast, woken by its `PEER_HEAD` notices.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use crate::{
    app::{Core, Events, Platform},
    link::{self, Link, Role, serve::Broadcast},
    replica,
    session::{HOSTS_CAPABILITY, PlatformFrame, Request},
};

/// One end of a link to a peer daemon, whichever side opened it.
pub trait Session: Send + Sync {
    fn request(&self, request: Request)
    -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>>;
    fn request_requiring_flags(
        &self,
        request: Request,
        _required_flags: BTreeSet<String>,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        self.request(request)
    }
    fn connected(&self) -> bool;
    /// The link's state as `link::State` serializes it.
    fn state(&self) -> Value;
    /// The `INSTANCE` the peer daemon named at its latest hello; empty
    /// from one that names none.
    fn instance(&self) -> String {
        String::new()
    }
    /// Counts the link's control connections: it changes when the link
    /// drops and opens again, however briefly.
    fn connection(&self) -> u64 {
        0
    }
    /// Counts the link's data connections, as `connection` counts its
    /// control ones: the data half drops and opens again on its own.
    fn data_connection(&self) -> u64 {
        0
    }
    /// How long the peer that opened this link has sent nothing over it,
    /// its pings included. `None` for a link this daemon dialed, which
    /// pings the peer itself and stops being `connected` when the peer
    /// stops answering.
    fn silent_for(&self) -> Option<Duration> {
        None
    }
    /// Closes the connections the peer opened this link with. A link this
    /// daemon dialed has none to close here; `Peers::hang_up` stops it.
    fn close(&self) {}
    /// Whether a request whose `Request::lane` is data always travels on
    /// the data connection. A link a peer opened sends one there only while
    /// the peer's data connection answers calls (`link::DATA_CALLS`), and on
    /// control otherwise, so it gives no such promise.
    fn data_lane(&self) -> bool {
        false
    }
    /// Whether a request whose `Request::lane` is data travels on the data
    /// connection now: always over a link this daemon dialed, and over one
    /// a peer opened while that peer's data connection answers calls
    /// (`link::DATA_CALLS`).
    fn data_calls(&self) -> bool {
        self.data_lane()
    }
    /// How long ago a sleep first closed this link since the last catch-up
    /// asked. `None` for a link the peer opened.
    fn woke(&self) -> Option<Duration> {
        None
    }
    /// Wall-clock sleep duration detected by this link since the last
    /// completed catch-up (non-consuming). `None` for a link the peer opened.
    fn slept(&self) -> Option<Duration> {
        None
    }
    /// Whether the far end is a shared daemon this end reaches one way.
    fn is_shared(&self) -> bool {
        false
    }
}

/// A link a peer opened that has heard nothing from it for this long is
/// dead, however open its connections look. The peer pings each connection
/// every second and gives this daemon up after the same silence. Its end
/// can go away without the connection closing here, since the ssh session
/// that bridges to this daemon's socket can outlive its client.
pub const STALE_AFTER: Duration = link::CONTROL_SILENCE;

/// RAII guard holding an in-flight budget activation slot so no peer can
/// register between verifying no peers are linked and committing `warp_budgets`.
pub(crate) struct BudgetActivationGuard<'a>(&'a Peers);

impl Drop for BudgetActivationGuard<'_> {
    fn drop(&mut self) {
        let _by_host = self.0.by_host.lock();
        self.0
            .activating_budgets
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Why a host cannot be listed under a second session.
struct Conflict {
    reason: String,
    /// How much longer the listed link must stay silent to be dead; `None`
    /// for one this daemon dialed, which silence never ends.
    stale_in: Option<Duration>,
}

impl Conflict {
    fn has_budgets() -> Self {
        Self {
            reason: crate::warp_budgets::ERR_REMOVE_BUDGETS_TO_LINK.to_owned(),
            stale_in: None,
        }
    }

    fn shared() -> Self {
        Self {
            reason: crate::link::wire::shared_daemon_refusal(
                &crate::remote_control::computer_name(),
            ),
            stale_in: None,
        }
    }

    /// `peer` asks to be listed while its host is linked over `linked`,
    /// which is live.
    fn new(linked: &Peer, peer: &Peer) -> Self {
        let silent = linked.silent_for();
        let reason = match (silent.is_some(), peer.session.silent_for().is_some()) {
            (true, true) => format!(
                "{} is already linked to this daemon over a connection that is still live; remove one entry if its hosts.toml names this machine twice, or stop the other daemon that runs with its host id {}",
                peer.name, peer.host
            ),
            (false, false) => format!(
                "{} is the daemon this one already dials as {}; remove one of the two from hosts.toml",
                peer.name, linked.name
            ),
            _ => format!(
                "{} is already linked to this daemon; both ends name each other in hosts.toml, remove one entry",
                peer.name
            ),
        };
        Self {
            reason,
            stale_in: silent.map(|silent| STALE_AFTER.saturating_sub(silent)),
        }
    }
}

impl Session for Link {
    fn data_lane(&self) -> bool {
        true
    }

    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(Link::request(self, request))
    }

    fn request_requiring_flags(
        &self,
        request: Request,
        required_flags: BTreeSet<String>,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(Link::request_requiring_flags(self, request, required_flags))
    }

    fn connected(&self) -> bool {
        Link::connected(self)
    }

    fn state(&self) -> Value {
        Link::state(self)
    }

    fn instance(&self) -> String {
        Link::instance(self)
    }

    fn connection(&self) -> u64 {
        Link::connection(self)
    }

    fn data_connection(&self) -> u64 {
        Link::data_connection(self)
    }

    fn woke(&self) -> Option<Duration> {
        Link::woke(self)
    }

    fn slept(&self) -> Option<Duration> {
        Link::slept(self)
    }

    fn is_shared(&self) -> bool {
        Link::is_remote_shared(self)
    }
}

pub struct Peer {
    /// The peer daemon's host id, from its `ATTACHED` answer or its hello.
    pub host: String,
    /// What the interface calls it: the ssh destination, or the computer
    /// name a dialing peer gave.
    pub name: String,
    pub session: Arc<dyn Session>,
    /// What the peer last said needs the user, `river-pilot-needs-human` as it
    /// emitted it; the hub shows the union.
    pub needs_human: Mutex<Value>,
    pub repo_urls: Mutex<Value>,
    /// Monotonic counters bumped under `needs_human` / `repo_urls` whenever a
    /// live `river-pilot-needs-human` or `river-pilot-repo-urls` event arrives
    /// from the peer, so a buffered paged boot tail never overwrites fresher
    /// live updates that arrived between continuation pages.
    live_needs_seq: std::sync::atomic::AtomicU64,
    live_repos_seq: std::sync::atomic::AtomicU64,
    /// Set once `needs_human` / `repo_urls` holds a reconciled snapshot from
    /// this peer (even if empty), so subsequent reconnects can send content
    /// digests instead of re-downloading unchanged lists.
    has_needs: std::sync::atomic::AtomicBool,
    has_repos: std::sync::atomic::AtomicBool,
    /// The remote daemon's `instance` id as of the last completed full sync or
    /// boot, so a brief `Data` reconnect to the same running daemon can stay
    /// incremental (`full: false, checkNeeds: true`).
    full_synced_instance: Mutex<Option<String>>,
    /// When this peer transitioned out of `synced = true`, on both monotonic
    /// and wall clocks (the monotonic clock pauses during macOS sleep).
    disconnected_at: Mutex<Option<(tokio::time::Instant, Wall)>>,
    /// Clock baseline recorded when `synced` flipped to `true`, so
    /// `mark_disconnected` can measure wall-minus-monotonic sleep elapsed while
    /// synced even if connections closed with EOF before a ping tick ran.
    synced_at: Mutex<Option<(tokio::time::Instant, Wall)>>,
    /// Wall-minus-monotonic sleep measured when transitioning out of `synced`.
    slept_while_synced: Mutex<Duration>,
    /// Set once this end has the peer's threads and their items.
    pub synced: std::sync::atomic::AtomicBool,
    /// The remote daemon's `emitSeq` sampled before the last applied snapshot,
    /// so pre-snapshot thread-metadata frames arriving late after `synced = true`
    /// are dropped.
    snapshot_emit_seq: std::sync::atomic::AtomicU64,
    snapshot_open_items: std::sync::atomic::AtomicBool,
    /// Per-thread `emitSeq` fences for threads whose `items` table is caught up
    /// through that fence (from `Fetched::covers_all_changes()`, an unchanged
    /// non-retired thread skipped by partial `SnapshotSince`, or
    /// `complete_before_read`). Cleared on `start_sync`.
    pub(crate) thread_item_fences: Mutex<HashMap<String, u64>>,
    /// Live events that arrived before the catch-up computed what it must
    /// fetch; applied after it, so an item that lands early cannot hide
    /// the ones before it.
    pub held: Mutex<Held>,
    /// Held by the catch-up in progress, so two never interleave.
    pub syncing: Arc<tokio::sync::Mutex<()>>,
    /// Bumped by every resync asked for; a catch-up that finishes under an
    /// older number applies nothing it held, the next one starts clean.
    pub generation: std::sync::atomic::AtomicU64,
    /// When the next catch-up may start, after the last one ended incomplete.
    retry: Mutex<Backoff>,
    /// Threads whose transcript a reader is fetching whole from the owner;
    /// their live events wait in `held` until the fetch has landed.
    pub fetching: Mutex<std::collections::HashSet<String>>,
    pub(crate) completing: Mutex<HashMap<String, replica::Completion>>,
    pub(crate) completion_failed: Mutex<HashMap<String, std::time::Instant>>,
    /// When the peer was listed under its host. Its hello may have waited
    /// in `Peers::admit`, so its link's silence counts from here.
    listed: Mutex<tokio::time::Instant>,
    /// Over a link that tails the peer's log (`tails`): a `PEER_HEAD`
    /// notice came that no pass has read since.
    tail_dirty: std::sync::atomic::AtomicBool,
    /// A task runs the passes notices ask for (`refresh`).
    tail_running: std::sync::atomic::AtomicBool,
    /// A `refresh` pass is queued on `syncing`; a whole transcript fetch
    /// that has held `syncing` for `replica::FETCH_SLICE` lets it go first
    /// between pages (`replica::complete_from`).
    tail_waiting: std::sync::atomic::AtomicBool,
    /// When the whole transcript fetches holding `syncing` since the last
    /// log pass must let a waiting pass go first (`replica::FETCH_SLICE`),
    /// shared by every fetch of this peer's threads.
    pub(crate) fetch_slice: Mutex<Option<tokio::time::Instant>>,
    /// Monotonic counter bumped on every selection change or control reconnect,
    /// so a `confirm_selection` barrier only confirms the latest selection.
    selection_seq: std::sync::atomic::AtomicU64,
    /// The `(selection_seq, thread_id)` once the owner has answered a
    /// Control-lane ping after `ControlMsg::Focus`, guaranteeing `Clients::shows`
    /// forwards live items for `thread_id`.
    confirmed_selection: Mutex<Option<(u64, String)>>,
    /// Per thread read through (`reads_through`), the highest transcript seq
    /// among the items this daemon passed to its windows, in the owner's
    /// pages and events: a pass that names a higher one shows a gap.
    passed_seq: Mutex<HashMap<String, i64>>,
    /// The threads read through whose items changed while the window showed
    /// their running turn, so no window was told: each is told once its
    /// turn settles (`settle_read_through`).
    streamed: Mutex<HashSet<String>>,
    /// The capabilities this daemon sent in its hello to the peer at
    /// connection time, so the flag capability digest matches what the
    /// owner evaluates `CallPolicy.peer_supported_flags` from.
    pub(crate) sent_capabilities: Mutex<Vec<String>>,
}

/// Events held for a catch-up to apply after it. A streaming item carries
/// its whole text, so a newer copy replaces the one held.
///
/// Events are held only while a catch-up runs, from when it clears what
/// came before (`begin`) until it applies or drops what it held: one only
/// scheduled, or none at all (the peer's control link is down), would clear
/// them unread when it starts. The transcript fetches of `Peer::fetching`
/// hold their thread's events whether or not a catch-up runs.
///
/// Nothing limits what is held: a limit that dropped the lot and started
/// the catch-up over would, for a host that sends more while a catch-up
/// runs than the limit holds, start it over forever, and its replicas would
/// never catch up. What is held is bounded by what the host sends while one
/// catch-up or transcript fetch runs, and each ends: its calls have
/// timeouts, a fetch has `FETCH_WAIT`, and however it ends it lets go of
/// what it held (`Running`, `EndsFetch`). The room they took is given back
/// then (`drain`, `clear`, `take_thread`).
#[derive(Default)]
pub struct Held {
    events: Vec<(String, Value)>,
    /// Index in `events` of the latest running-item event per `(threadId, itemId)`,
    /// so coalescing bursts during a catch-up stays O(1) instead of O(N).
    running_slots: HashMap<(String, String), usize>,
    /// A catch-up runs, and holds the events that arrive.
    running: bool,
    /// Events dropped since the last catch-up began, while none ran.
    dropped: u64,
}

const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);

/// Longest `Data` outage treated as a brief reconnect that can stay
/// incremental (`full: false, checkNeeds: true`) when the cursor and remote
/// daemon instance are still valid.
pub(crate) const BRIEF_RECONNECT_WINDOW: Duration = Duration::from_secs(120);

/// A thread's catch-up slower than this is logged even when incremental.
const SLOW_CATCH_UP: Duration = Duration::from_secs(1);

/// The wait before a peer's next catch-up. Every catch-up that ends
/// incomplete doubles it from `RETRY_MIN` to `RETRY_MAX`; one that
/// completes clears it.
#[derive(Default)]
struct Backoff {
    delay: Duration,
    /// When the delay started, on the monotonic and the wall clock.
    since: Option<(tokio::time::Instant, Wall)>,
}

/// A reading of the wall clock, which runs on while the machine sleeps.
#[cfg(not(test))]
type Wall = std::time::SystemTime;

/// A reading of the wall clock as a test runs it: tokio's own clock, which
/// a paused test controls, so the backoff counts one clock there and not
/// also the real time a slow machine takes between two steps of the test.
/// `Peer::sleep` moves a reading back, as a machine that slept sees it.
#[cfg(test)]
type Wall = tokio::time::Instant;

#[cfg(not(test))]
fn wall_now() -> Wall {
    std::time::SystemTime::now()
}

#[cfg(test)]
fn wall_now() -> Wall {
    tokio::time::Instant::now()
}

/// The wall clock's time since `since`; none when it went back.
#[cfg(not(test))]
fn wall_since(since: Wall) -> Duration {
    since.elapsed().unwrap_or_default()
}

#[cfg(test)]
fn wall_since(since: Wall) -> Duration {
    since.elapsed()
}

impl Backoff {
    fn back_off(&mut self) -> Duration {
        self.delay = (self.delay * 2).clamp(RETRY_MIN, RETRY_MAX);
        self.since = Some((tokio::time::Instant::now(), wall_now()));
        self.delay
    }

    /// What is left of the delay. Time the machine slept counts: the
    /// monotonic clock stops during sleep on macOS, the wall clock does not.
    fn left(&self) -> Duration {
        let Some((monotonic, wall)) = self.since else {
            return Duration::ZERO;
        };
        let elapsed = monotonic.elapsed().max(wall_since(wall));
        self.delay.saturating_sub(elapsed)
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

impl Held {
    pub fn push(&mut self, event: &str, payload: &Value) {
        if event == "river-pilot-event"
            && payload["kind"] == "item"
            && payload["item"]["state"] == "running"
            && let Some(key) = Self::item_key(payload)
        {
            if let Some(&index) = self.running_slots.get(&key)
                && let Some((name, held)) = self.events.get_mut(index)
                && name == "river-pilot-event"
                && Self::item_key(held).as_ref() == Some(&key)
            {
                *held = payload.clone();
                return;
            }
            let index = self.events.len();
            self.events.push((event.to_owned(), payload.clone()));
            self.running_slots.insert(key, index);
            return;
        }
        if event == "river-pilot-event"
            && payload["kind"] == "item"
            && let Some(key) = Self::item_key(payload)
        {
            self.running_slots.remove(&key);
        }
        self.events.push((event.to_owned(), payload.clone()));
    }

    fn item_key(payload: &Value) -> Option<(String, String)> {
        Some((
            payload["threadId"].as_str()?.to_owned(),
            payload["item"]["id"].as_str()?.to_owned(),
        ))
    }

    fn rebuild_running_slots(&mut self) {
        self.running_slots.clear();
        for (index, (name, payload)) in self.events.iter().enumerate() {
            if name == "river-pilot-event"
                && payload["kind"] == "item"
                && let Some(key) = Self::item_key(payload)
            {
                if payload["item"]["state"] == "running" {
                    self.running_slots.insert(key, index);
                } else {
                    self.running_slots.remove(&key);
                }
            }
        }
    }

    /// Drops what is held, and the room it took; holds nothing more until
    /// the next catch-up `begin`s.
    pub fn clear(&mut self) {
        self.events = Vec::new();
        self.running_slots.clear();
        self.running = false;
    }

    /// A catch-up begins: what came before it is dropped, and what arrives
    /// from now on is held for it. Returns how many events arrived and were
    /// dropped while no catch-up ran.
    pub fn begin(&mut self) -> u64 {
        self.clear();
        self.running = true;
        std::mem::take(&mut self.dropped)
    }

    /// A pass over a caught-up peer's log begins: what arrives from now on
    /// is held for it, and nothing held before is dropped.
    pub fn hold(&mut self) {
        self.running = true;
    }

    /// Whether a catch-up runs and holds what arrives.
    pub fn running(&self) -> bool {
        self.running
    }

    /// Notes an event dropped because no catch-up ran to hold it.
    fn dropped(&mut self) {
        self.dropped += 1;
    }

    /// Takes every held event, in order, leaving no room behind.
    pub fn drain(&mut self) -> std::vec::IntoIter<(String, Value)> {
        self.running_slots.clear();
        std::mem::take(&mut self.events).into_iter()
    }

    /// Takes the held events about `thread_id`, in order.
    pub fn take_thread(&mut self, thread_id: &str) -> Vec<(String, Value)> {
        let taken: Vec<_> = self
            .events
            .extract_if(.., |(_, payload)| payload["threadId"] == thread_id)
            .collect();
        self.events.shrink_to_fit();
        self.rebuild_running_slots();
        taken
    }

    /// The room the held events take, in events: none once they are
    /// applied or dropped.
    pub fn capacity(&self) -> usize {
        self.events.capacity()
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

impl Peer {
    pub fn new(host: String, name: String, session: Arc<dyn Session>) -> Self {
        Self {
            host,
            name,
            session,
            needs_human: Mutex::new(json!([])),
            repo_urls: Mutex::new(json!({})),
            live_needs_seq: std::sync::atomic::AtomicU64::new(0),
            live_repos_seq: std::sync::atomic::AtomicU64::new(0),
            has_needs: std::sync::atomic::AtomicBool::new(false),
            has_repos: std::sync::atomic::AtomicBool::new(false),
            full_synced_instance: Mutex::new(None),
            disconnected_at: Mutex::new(None),
            synced_at: Mutex::new(None),
            slept_while_synced: Mutex::new(Duration::ZERO),
            synced: std::sync::atomic::AtomicBool::new(false),
            snapshot_emit_seq: std::sync::atomic::AtomicU64::new(0),
            snapshot_open_items: std::sync::atomic::AtomicBool::new(false),
            thread_item_fences: Mutex::new(HashMap::new()),
            held: Mutex::new(Held::default()),
            syncing: Arc::new(tokio::sync::Mutex::new(())),
            generation: std::sync::atomic::AtomicU64::new(0),
            retry: Mutex::new(Backoff::default()),
            fetching: Mutex::new(std::collections::HashSet::new()),
            completing: Mutex::new(HashMap::new()),
            completion_failed: Mutex::new(HashMap::new()),
            listed: Mutex::new(tokio::time::Instant::now()),
            tail_dirty: std::sync::atomic::AtomicBool::new(false),
            tail_running: std::sync::atomic::AtomicBool::new(false),
            tail_waiting: std::sync::atomic::AtomicBool::new(false),
            fetch_slice: Mutex::new(None),
            selection_seq: std::sync::atomic::AtomicU64::new(0),
            confirmed_selection: Mutex::new(None),
            passed_seq: Mutex::new(HashMap::new()),
            streamed: Mutex::new(HashSet::new()),
            sent_capabilities: Mutex::new(dial_capabilities()),
        }
    }

    /// Records a covered per-thread item fence (monotonic max), called under
    /// `self.held.lock()` when `complete_before_read` finishes.
    pub(crate) fn record_thread_item_fence(&self, thread_id: &str, fence: u64) {
        self.thread_item_fences
            .lock()
            .entry(thread_id.to_owned())
            .and_modify(|cur| *cur = (*cur).max(fence))
            .or_insert(fence);
    }

    /// Records that an item of `thread_id` with transcript seq `newest`
    /// went to this daemon's windows.
    pub(crate) fn passed(&self, thread_id: &str, newest: i64) {
        let mut passed = self.passed_seq.lock();
        match passed.get_mut(thread_id) {
            Some(seq) => *seq = (*seq).max(newest),
            None => {
                passed.insert(thread_id.to_owned(), newest);
            }
        }
    }

    /// The highest transcript seq `passed` recorded for `thread_id`.
    fn passed_through(&self, thread_id: &str) -> i64 {
        self.passed_seq
            .lock()
            .get(thread_id)
            .copied()
            .unwrap_or_default()
    }

    /// Starts a new selection epoch and clears any prior `Focus` confirmation.
    pub(crate) fn begin_selection(&self) -> u64 {
        let mut confirmed = self.confirmed_selection.lock();
        *confirmed = None;
        self.selection_seq
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            + 1
    }

    /// Marks `thread_id` confirmed for `seq` if no newer selection superseded it.
    pub(crate) fn mark_selection_confirmed(&self, thread_id: &str, seq: u64) -> bool {
        let mut confirmed = self.confirmed_selection.lock();
        if self
            .selection_seq
            .load(std::sync::atomic::Ordering::Acquire)
            != seq
        {
            return false;
        }
        *confirmed = Some((seq, thread_id.to_owned()));
        true
    }

    /// Whether `refresh()` is idle (no log-tail pass in flight and no pending
    /// `PEER_HEAD` notice waiting to run).
    #[cfg(test)]
    pub(crate) fn tail_idle(&self) -> bool {
        !self.tail_running.load(std::sync::atomic::Ordering::Acquire)
            && !self.tail_dirty.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether a log pass waits for `syncing`.
    pub(crate) fn tail_waiting(&self) -> bool {
        self.tail_waiting.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether the owner has confirmed `ControlMsg::Focus` for `thread_id`
    /// in the current selection epoch.
    pub(crate) fn selection_confirmed(&self, thread_id: &str) -> bool {
        let confirmed = self.confirmed_selection.lock();
        let current = self
            .selection_seq
            .load(std::sync::atomic::Ordering::Acquire);
        confirmed
            .as_ref()
            .is_some_and(|(seq, id)| *seq == current && id == thread_id)
    }

    /// How long the peer has sent nothing over a link it opened, since it
    /// was listed; `None` for a link this daemon dialed.
    fn silent_for(&self) -> Option<Duration> {
        let silent = self.session.silent_for()?;
        Some(silent.min(self.listed.lock().elapsed()))
    }

    pub fn synced(&self) -> bool {
        self.synced.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Moves the catch-up backoff's start back on the wall clock alone, as
    /// a machine that slept for `slept` sees it.
    #[cfg(test)]
    pub(crate) fn sleep(&self, slept: Duration) {
        if let Some((_, wall)) = &mut self.retry.lock().since {
            *wall -= slept;
        }
        if let Some((_, wall)) = &mut *self.disconnected_at.lock() {
            *wall -= slept;
        }
        if let Some((_, wall)) = &mut *self.synced_at.lock() {
            *wall -= slept;
        }
    }

    /// Marks this peer unsynced and records the disconnect start time once so
    /// repeated `data_down` notifications or retries preserve how long the
    /// link has actually been down, along with any sleep elapsed while synced.
    pub(crate) fn mark_disconnected(&self) {
        if self
            .synced
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            let slept = self
                .synced_at
                .lock()
                .map(|(monotonic, wall)| wall_since(wall).saturating_sub(monotonic.elapsed()))
                .unwrap_or_default();
            let mut slot = self.disconnected_at.lock();
            if slot.is_none() {
                *slot = Some((tokio::time::Instant::now(), wall_now()));
                *self.slept_while_synced.lock() = slept;
            }
        }
    }

    fn mark_synced_clocks(&self) {
        *self.disconnected_at.lock() = None;
        *self.slept_while_synced.lock() = Duration::ZERO;
        *self.synced_at.lock() = Some((tokio::time::Instant::now(), wall_now()));
    }

    /// Atomically snapshots `(live_needs_seq, optional per-need digest map)`
    /// under `needs_human`'s lock so a live event landing before the reply
    /// always bumps `live_needs_seq` past the returned sequence.
    fn snapshot_need_digests(&self) -> (u64, Option<std::collections::BTreeMap<String, String>>) {
        let guard = self.needs_human.lock();
        let seq = self
            .live_needs_seq
            .load(std::sync::atomic::Ordering::Acquire);
        if !self.has_needs.load(std::sync::atomic::Ordering::Acquire) {
            return (seq, None);
        }
        let mut map = std::collections::BTreeMap::new();
        if let Some(items) = guard.as_array() {
            for item in items {
                if let Some(id) = item["id"].as_str() {
                    map.insert(id.to_owned(), crate::sync::need_digest(item));
                }
            }
        }
        (seq, Some(map))
    }

    /// Atomically snapshots `(live_repos_seq, optional repos digest)` under
    /// `repo_urls`'s lock.
    fn snapshot_repos_digest(&self) -> (u64, Option<String>) {
        let guard = self.repo_urls.lock();
        let seq = self
            .live_repos_seq
            .load(std::sync::atomic::Ordering::Acquire);
        if !self.has_repos.load(std::sync::atomic::Ordering::Acquire) {
            return (seq, None);
        }
        let digest = guard.as_object().map(|map| {
            crate::sync::repos_digest(
                map.iter()
                    .filter_map(|(k, v)| Some((k.as_str(), v.as_str()?))),
            )
        });
        (seq, digest)
    }

    /// Whether a reconnect to this peer can stay incremental (`full: false,
    /// checkNeeds: true`) instead of resending all small tables and scanning
    /// all flagged threads.
    fn is_brief_reconnect(&self) -> bool {
        if !self.runs(link::wire::SYNC_DIGESTS)
            || !self.has_needs.load(std::sync::atomic::Ordering::Acquire)
            || !self.has_repos.load(std::sync::atomic::Ordering::Acquire)
        {
            return false;
        }
        let instance = self.session.instance();
        if instance.is_empty()
            || self.full_synced_instance.lock().as_deref() != Some(instance.as_str())
        {
            return false;
        }
        let slept = self
            .session
            .slept()
            .unwrap_or_default()
            .max(*self.slept_while_synced.lock());
        self.disconnected_at
            .lock()
            .is_some_and(|(monotonic, wall)| {
                monotonic
                    .elapsed()
                    .max(wall_since(wall))
                    .saturating_add(slept)
                    <= BRIEF_RECONNECT_WINDOW
            })
    }

    #[cfg(test)]
    pub(crate) fn set_listed_for_test(&self, at: tokio::time::Instant) {
        *self.listed.lock() = at;
    }

    /// Asks the peer with a bounded wait; transcript catch-up allows time for bulk transfer.
    pub async fn call(&self, request: Request) -> Result<Value> {
        self.call_requiring_flags(request, BTreeSet::new()).await
    }

    pub async fn call_requiring_flags(
        &self,
        request: Request,
        required_flags: BTreeSet<String>,
    ) -> Result<Value> {
        if !self.session.connected() {
            bail!("{}{} is offline", link::LINK_ERROR, self.name);
        }
        if !required_flags.is_empty() {
            crate::handoff::require_peer_supports_flags(self, &required_flags)?;
        }
        let Some(timeout) = request.peer_timeout() else {
            return self
                .session
                .request_requiring_flags(request, required_flags)
                .await;
        };
        match tokio::time::timeout(
            timeout,
            self.session
                .request_requiring_flags(request, required_flags),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => bail!(
                "{}{} did not answer within {}s",
                link::LINK_ERROR,
                self.name,
                timeout.as_secs()
            ),
        }
    }
}

#[cfg(test)]
type Look = Box<dyn FnOnce(&Core) + Send>;

/// Every linked peer, by host id. A dialed host is listed before its id is
/// known under `dialing`, so the interface can show it connecting.
#[derive(Default)]
pub struct Peers {
    by_host: crate::store_lock::TimedMutex<HashMap<String, Arc<Peer>>>,
    dialing: Mutex<HashMap<String, Arc<Link>>>,
    /// Uniquely remembered `host_id` for each host currently in `dialing`, so
    /// `summary()` includes `id` while migrating or awaiting an update after a
    /// local daemon restart (allowing `hostOf(thread, hosts)` to match remote
    /// replicated threads before the first handshake succeeds).
    dialing_ids: Mutex<HashMap<String, String>>,
    /// Rung when a row is queued for a peer (`outbox_changed`).
    pub outbox: tokio::sync::Notify,
    /// Rung when a peer entry is removed or replaced in `by_host` (or shared
    /// mode turns on) so an inbound `admit` waiting for an old link to finish
    /// closing wakes immediately instead of sleeping the full `STALE_AFTER`.
    unlinked: tokio::sync::Notify,
    /// What `dial_all` was given, so a host added later is dialed the same way.
    dialer: Mutex<Option<(Arc<Broadcast>, String)>>,
    /// Hosts whose daemon answered but refused the link (shared mode,
    /// identity mismatch, or duplicate-host conflict), by name, with why.
    pub refused: Mutex<HashMap<String, String>>,
    /// Looks once when a new link is about to be accepted or refused.
    #[cfg(test)]
    pub undecided: Mutex<Option<Look>>,
    /// Hosts running an older daemon from before hosts (`!understands_hosts`)
    /// that need a River Pilot update, by name, with why. Kept separate from
    /// `refused` so the UI offers Update River Pilot instead of labeling them
    /// refused.
    pub outdated: Mutex<HashMap<String, String>>,
    /// The instance this daemon names at hello; a read bounded against
    /// another is refused (`Action::SetUnread`). Tests change it to restart.
    pub instance: Instance,
    /// Each peer's `directory` and `turns` rows.
    pub rows: crate::peer_rows::Caches,
    /// Shared mode flag synchronized with `by_host` so pending inbound
    /// admissions cannot register a peer after shared mode turns on.
    shared: std::sync::atomic::AtomicBool,
    /// Active local warp token budgets flag synchronized with `by_host` so
    /// linking another computer in either direction is refused while budgets
    /// exist (lifted in PR 1b).
    has_budgets: std::sync::atomic::AtomicBool,
    /// Count of in-flight budget-activation transactions serialized against
    /// `by_host.lock()` so a peer cannot register between the check and commit.
    activating_budgets: std::sync::atomic::AtomicUsize,
    /// Hosts observed as shared daemons in the current removal epoch
    /// (including legacy refusals that report no host id and therefore write
    /// no SQLite row), keyed by destination name to removal epoch.
    pinned_shared_names: Mutex<HashMap<String, u64>>,
    /// Serializes snapshotting `summary()` with emitting `river-pilot-hosts`
    /// so a slower caller cannot publish an older host summary after a newer one.
    ///
    /// Lock order: (`config::PUBLISH` / `Link::state_emitting`) -> `hosts_emitting`
    /// -> (`Peers` maps / `Link::state` / `phone_feed` sinks & `last_hosts`).
    /// Never acquire `hosts_emitting` while holding any `Peers` map, `Link::state`,
    /// or `phone_feed` lock.
    hosts_emitting: Mutex<()>,
    /// Whether this daemon copies a tailed peer's transcript items into its
    /// own store rather than reading them through (`reads_through`).
    pub copies_items: CopiesItems,
}

/// `RIVER_PILOT_LEGACY_REPLICA_FETCH=1`, read once: this daemon copies the
/// transcript items of every peer, as daemons did before `reads_through`.
/// Delete with the copies.
static LEGACY_REPLICA_FETCH: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    std::env::var_os("RIVER_PILOT_LEGACY_REPLICA_FETCH").is_some_and(|value| value == "1")
});

#[cfg(test)]
thread_local! {
    static COPIES_IN_THIS_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Makes every daemon this test's thread makes from here on copy its
/// peers' transcript items: what a test of the copy path calls first.
#[cfg(test)]
pub(crate) fn copy_items_in_this_test() {
    COPIES_IN_THIS_TEST.set(true);
}

/// `LEGACY_REPLICA_FETCH`, unless a test of the copy path sets it.
pub struct CopiesItems(std::sync::atomic::AtomicBool);

impl Default for CopiesItems {
    fn default() -> Self {
        #[cfg(test)]
        let copies = *LEGACY_REPLICA_FETCH || COPIES_IN_THIS_TEST.get();
        #[cfg(not(test))]
        let copies = *LEGACY_REPLICA_FETCH;
        Self(std::sync::atomic::AtomicBool::new(copies))
    }
}

impl CopiesItems {
    pub fn get(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set(&self, copies: bool) {
        self.0.store(copies, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `link::INSTANCE`, unless a test restarts the daemon.
pub struct Instance(Mutex<String>);

impl Default for Instance {
    fn default() -> Self {
        Self(Mutex::new(link::INSTANCE.clone()))
    }
}

impl std::ops::Deref for Instance {
    type Target = Mutex<String>;

    fn deref(&self) -> &Mutex<String> {
        &self.0
    }
}

impl Peers {
    /// The dialed client for a host name, if this daemon dialed it.
    pub fn client(&self, name: &str) -> Option<Arc<Link>> {
        self.dialing.lock().get(name).cloned()
    }

    /// Every link this daemon dials, connected or not.
    pub fn dialed(&self) -> Vec<Arc<Link>> {
        self.dialing.lock().values().cloned().collect()
    }

    /// Starts listing `client` as the link this daemon dials `name` over,
    /// returning `false` without inserting when this daemon is in shared mode.
    /// Stops any previous link overwritten under `name` so a concurrent dial
    /// can never leak an unreferenced zombie link.
    pub(crate) fn add_dialing(&self, name: &str, client: Arc<Link>) -> bool {
        let (previous, unlinked) = {
            let mut dialing = self.dialing.lock();
            if self.shared.load(std::sync::atomic::Ordering::Acquire) {
                return false;
            }
            let previous = dialing
                .insert(name.to_owned(), client.clone())
                .filter(|old| !Arc::ptr_eq(old, &client));
            let mut unlinked = false;
            if let Some(old) = &previous {
                let mut by_host = self.by_host.lock();
                let old_session: Arc<dyn Session> = old.clone();
                let host = by_host
                    .iter()
                    .find(|(_, peer)| Arc::ptr_eq(&peer.session, &old_session))
                    .map(|(host, _)| host.clone());
                if let Some(host) = host
                    && by_host.remove(&host).is_some()
                {
                    info!(%host, "peer unlinked");
                    unlinked = true;
                }
            }
            (previous, unlinked)
        };
        if unlinked {
            self.unlinked.notify_waiters();
        }
        if let Some(old) = previous {
            old.stop();
        }
        true
    }

    /// Stops dialing `name` and forgets its link and replicas' source.
    /// `dialing` is held until the link is unlisted, so a late
    /// `register_dialed` for it either ran before or finds it gone.
    pub fn hang_up(&self, name: &str) {
        let mut dialing = self.dialing.lock();
        let client = dialing.remove(name);
        let mut unlinked = false;
        {
            let mut by_host = self.by_host.lock();
            let host = by_host
                .values()
                .find(|peer| peer.name == name)
                .map(|peer| peer.host.clone());
            if let Some(host) = host
                && by_host.remove(&host).is_some()
            {
                info!(%host, "peer unlinked");
                unlinked = true;
            }
        }
        drop(dialing);
        if unlinked {
            self.unlinked.notify_waiters();
        }
        // A refusal is the link's, which is gone: dialed again, the host is
        // asked afresh.
        self.refused.lock().remove(name);
        self.outdated.lock().remove(name);
        self.dialing_ids.lock().remove(name);
        if let Some(client) = client {
            client.stop();
        }
    }

    /// Updates shared mode atomically under the peer locks. Turning shared mode
    /// on stops every dialed link and closes every inbound peer session, and
    /// prevents any concurrent `admit` from registering afterward.
    pub fn set_shared(&self, shared: bool) {
        if !shared {
            let _by_host = self.by_host.lock();
            self.shared
                .store(false, std::sync::atomic::Ordering::Release);
            return;
        }
        let mut dialing = self.dialing.lock();
        let mut by_host = self.by_host.lock();
        self.shared
            .store(true, std::sync::atomic::Ordering::Release);
        let dialed: Vec<Arc<Link>> = dialing.drain().map(|(_, link)| link).collect();
        let peers: Vec<Arc<Peer>> = by_host.drain().map(|(_, peer)| peer).collect();
        drop(by_host);
        drop(dialing);
        self.unlinked.notify_waiters();
        self.refused.lock().clear();
        self.outdated.lock().clear();
        self.dialing_ids.lock().clear();
        for client in dialed {
            client.stop();
        }
        for peer in peers {
            peer.session.close();
            info!(host = %peer.host, "peer unlinked");
        }
    }

    pub fn is_shared(&self) -> bool {
        self.shared.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn record_shared_name(&self, name: &str, epoch: u64) {
        self.pinned_shared_names
            .lock()
            .entry(name.to_owned())
            .and_modify(|recorded| *recorded = (*recorded).max(epoch))
            .or_insert(epoch);
    }

    pub(crate) fn is_shared_name_pinned(&self, name: &str, epoch: u64) -> bool {
        self.pinned_shared_names.lock().get(name).copied() == Some(epoch)
    }

    pub(crate) fn clear_shared_name(&self, name: &str) {
        self.pinned_shared_names.lock().remove(name);
    }

    /// Lists `client` under `host` if this daemon still dials `name` over it;
    /// `false` when `hang_up` stopped dialing it first.
    pub(crate) fn register_dialed(
        &self,
        name: &str,
        client: &Arc<Link>,
        host: &str,
    ) -> Result<bool> {
        let dialing = self.dialing.lock();
        if !dialing
            .get(name)
            .is_some_and(|dialed| Arc::ptr_eq(dialed, client))
        {
            return Ok(false);
        }
        let peer = Peer::new(host.to_owned(), name.to_owned(), client.clone());
        *peer.sent_capabilities.lock() = client.side_capabilities();
        self.register(Arc::new(peer))?;
        Ok(true)
    }

    pub fn get(&self, host: &str) -> Option<Arc<Peer>> {
        self.by_host.lock().get(host).cloned()
    }

    pub(crate) fn personal_peer_host_ids(&self) -> Vec<String> {
        self.by_host
            .lock()
            .values()
            .filter(|peer| !peer.is_shared())
            .map(|peer| peer.host.clone())
            .collect()
    }

    pub(crate) fn unready_personal_peer_names(&self) -> Vec<String> {
        let by_host = self.by_host.lock();
        let connected_names: HashSet<String> = by_host
            .values()
            .filter(|peer| peer.session.connected())
            .map(|peer| peer.name.clone())
            .collect();
        let shared_names: HashSet<String> = by_host
            .values()
            .filter(|peer| peer.is_shared())
            .map(|peer| peer.name.clone())
            .collect();
        drop(by_host);
        let mut names: Vec<String> = self
            .dialing
            .lock()
            .iter()
            .filter(|(name, link)| {
                !link.is_remote_shared()
                    && !shared_names.contains(*name)
                    && !connected_names.contains(*name)
            })
            .map(|(name, _)| name.clone())
            .collect();
        names.extend(
            self.outdated
                .lock()
                .keys()
                .filter(|name| !shared_names.contains(*name))
                .cloned(),
        );
        names.sort();
        names.dedup();
        names
    }

    pub fn by_name(&self, name: &str) -> Option<Arc<Peer>> {
        self.by_host
            .lock()
            .values()
            .find(|peer| peer.name == name)
            .cloned()
    }

    pub fn all(&self) -> Vec<Arc<Peer>> {
        self.by_host.lock().values().cloned().collect()
    }

    /// The configured hosts being dialed that no session links yet.
    pub fn unlinked(&self) -> Vec<String> {
        let linked: Vec<String> = self
            .by_host
            .lock()
            .values()
            .map(|peer| peer.name.clone())
            .collect();
        // A shared daemon holds no copy of this daemon's threads, so none
        // waits on it.
        let mut names: Vec<String> = self
            .dialing
            .lock()
            .iter()
            .filter(|(name, client)| !linked.contains(name) && !client.is_remote_shared())
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names
    }

    /// Lists `peer` under its host. A host already linked over another
    /// live session is refused: two links to one host would sync twice and
    /// hold events in two places, so the second is told to go away. A link
    /// the peer opened and then left silent for `STALE_AFTER` is not live:
    /// `peer` replaces it, and the connections it still holds are closed.
    pub fn register(&self, peer: Arc<Peer>) -> Result<()> {
        self.try_register(&peer)
            .map_err(|conflict| anyhow::anyhow!(conflict.reason))
    }

    /// Lists a peer that dialed this daemon, as `register` does, once a
    /// link it conflicts with either cleanly unregisters or has had the rest
    /// of `STALE_AFTER` to be heard from. A daemon that restarted or redialed
    /// dials again within seconds, while the link its old process left open
    /// still looks live; waking on `unlinked` avoids sleeping the full
    /// `STALE_AFTER` once the old link closes, while still gating registration
    /// through `try_register` so two live links for the same daemon can never
    /// coexist.
    pub async fn admit(&self, peer: Arc<Peer>) -> Result<()> {
        let mut deadline: Option<tokio::time::Instant> = None;
        loop {
            let notified = self.unlinked.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let Err(conflict) = self.try_register(&peer) else {
                return Ok(());
            };
            let Some(wait) = conflict.stale_in else {
                bail!(conflict.reason);
            };
            let until = *deadline.get_or_insert_with(|| {
                // A hello taken, whose answer waits: the log tells it from one
                // never read.
                info!(
                    host = %peer.host,
                    name = %peer.name,
                    wait_ms = wait.as_millis() as u64,
                    "a peer's hello waits for the link its host already has to prove dead"
                );
                tokio::time::Instant::now() + wait
            });
            if tokio::time::Instant::now() >= until {
                return self.register(peer);
            }
            tokio::select! {
                () = tokio::time::sleep_until(until) => return self.register(peer),
                () = &mut notified => {}
            }
        }
    }

    fn try_register(&self, peer: &Arc<Peer>) -> Result<(), Conflict> {
        let mut by_host = self.by_host.lock();
        if self.shared.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Conflict::shared());
        }
        if self.has_budgets() {
            return Err(Conflict::has_budgets());
        }
        if let Some(linked) = by_host.get(&peer.host) {
            if Arc::ptr_eq(&linked.session, &peer.session) {
                return Ok(());
            }
            if linked.session.connected() {
                match linked.silent_for() {
                    Some(silent) if silent >= STALE_AFTER => info!(
                        host = %peer.host,
                        name = %linked.name,
                        silent_secs = silent.as_secs(),
                        "a link that went silent gives way to a new one"
                    ),
                    _ => return Err(Conflict::new(linked, peer)),
                }
            }
            linked.session.close();
        }
        info!(host = %peer.host, name = %peer.name, "peer linked");
        *peer.listed.lock() = tokio::time::Instant::now();
        let replaced = by_host.insert(peer.host.clone(), peer.clone()).is_some();
        drop(by_host);
        if replaced {
            // Wake any sibling connection of the newly linked peer that entered
            // `admit` before the previous session disconnected: the old
            // session's late `unregister` will see `!Arc::ptr_eq` and will not
            // notify `unlinked`.
            self.unlinked.notify_waiters();
        }
        Ok(())
    }

    pub(crate) fn set_has_budgets(&self, active: bool) {
        let _by_host = self.by_host.lock();
        self.has_budgets
            .store(active, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn has_budgets(&self) -> bool {
        self.has_budgets.load(std::sync::atomic::Ordering::Acquire)
            || self
                .activating_budgets
                .load(std::sync::atomic::Ordering::Acquire)
                > 0
    }

    /// Atomically verifies no peer is linked and claims an in-flight budget
    /// activation slot under `by_host.lock()`, preventing any concurrent
    /// `try_register` from succeeding before the budget transaction commits.
    pub(crate) fn begin_budget_activation(&self) -> Result<BudgetActivationGuard<'_>> {
        // Lock order matches both `summary` (`refused` -> `outdated` -> `dialing`)
        // and `register_dialed` / `hang_up` / `set_shared` (`dialing` -> `by_host`).
        let refused = self.refused.lock();
        let outdated = self.outdated.lock();
        let dialing = self.dialing.lock();
        let by_host = self.by_host.lock();
        let linked = !refused.is_empty()
            || !outdated.is_empty()
            || !dialing.is_empty()
            || !by_host.is_empty();
        anyhow::ensure!(!linked, "{}", crate::warp_budgets::ERR_LINKED_HOST);
        self.activating_budgets
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        drop(by_host);
        drop(dialing);
        drop(outdated);
        drop(refused);
        Ok(BudgetActivationGuard(self))
    }

    #[cfg(test)]
    pub(crate) fn has_linked_peer(&self) -> bool {
        // Check each map in its own statement so no two peer mutexes are ever
        // held simultaneously here.
        if !self.dialing.lock().is_empty() {
            return true;
        }
        if !self.by_host.lock().is_empty() {
            return true;
        }
        if !self.refused.lock().is_empty() {
            return true;
        }
        !self.outdated.lock().is_empty()
    }

    /// Whether `session` is the link `host` is listed under.
    pub fn listed(&self, host: &str, session: &Arc<dyn Session>) -> bool {
        self.by_host
            .lock()
            .get(host)
            .is_some_and(|peer| Arc::ptr_eq(&peer.session, session))
    }

    /// Forgets `host` if `session` is still the link it is listed under; a
    /// link that was replaced by a newer one leaves that one in place.
    pub fn unregister(&self, host: &str, session: &Arc<dyn Session>) {
        let removed = {
            let mut by_host = self.by_host.lock();
            if by_host
                .get(host)
                .is_some_and(|peer| Arc::ptr_eq(&peer.session, session))
            {
                by_host.remove(host);
                info!(%host, "peer unlinked");
                true
            } else {
                false
            }
        };
        if removed {
            self.unlinked.notify_waiters();
        }
    }

    /// Every host the interface should list: linked peers and hosts still
    /// being dialed, with each link's state.
    pub fn summary(&self) -> Vec<Value> {
        let mut hosts: Vec<Value> = self
            .by_host
            .lock()
            .values()
            .map(|peer| {
                let mut state = peer.session.state();
                state["id"] = json!(peer.host);
                state["name"] = json!(peer.name);
                state["synced"] = json!(peer.synced.load(std::sync::atomic::Ordering::Relaxed));
                if peer.is_shared() {
                    state["shared"] = json!(true);
                }
                state
            })
            .collect();
        let linked: Vec<String> = hosts
            .iter()
            .filter_map(|host| host["name"].as_str().map(str::to_owned))
            .collect();
        let linked_ids: HashSet<String> = hosts
            .iter()
            .filter_map(|host| host["id"].as_str().map(str::to_owned))
            .collect();
        let refused = self.refused.lock();
        let outdated = self.outdated.lock();
        let dialing_ids = self.dialing_ids.lock();
        for (name, client) in self.dialing.lock().iter() {
            if !linked.contains(name) {
                let mut state = client.state();
                state["name"] = json!(name);
                if state.get("id").is_none()
                    && let Some(id) = dialing_ids.get(name)
                    && !linked_ids.contains(id)
                {
                    state["id"] = json!(id);
                }
                if client.is_remote_shared() {
                    state["shared"] = json!(true);
                }
                if let Some(reason) = refused.get(name) {
                    if let Some(obj) = state.as_object_mut() {
                        obj.remove("needsUpdate");
                        obj.remove("migration");
                    }
                    state["state"] = json!("incompatible");
                    state["error"] = json!(reason);
                    state["refused"] = json!(true);
                } else if let Some(reason) = outdated.get(name) {
                    if let Some(obj) = state.as_object_mut() {
                        obj.remove("refused");
                        obj.remove("migration");
                    }
                    state["state"] = json!("incompatible");
                    state["error"] = json!(reason);
                    state["needsUpdate"] = json!(true);
                }
                hosts.push(state);
            }
        }
        hosts.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        hosts
    }
}

/// Who answers for a thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    Here,
    Peer(String),
    Unknown,
}

/// Who answers for a thread, read from an already-locked store connection.
pub(crate) fn owner_in(store: &crate::store::Store, thread_id: &str) -> Owner {
    match store.thread(thread_id) {
        Ok(thread) if store.owns(&thread) => Owner::Here,
        Ok(thread) => Owner::Peer(thread.host),
        Err(_) => Owner::Unknown,
    }
}

/// Read on a read-only connection: a request for a thread must not wait
/// behind a long write to learn where to go.
pub fn owner(core: &Core, thread_id: &str) -> Owner {
    owner_in(&core.state.reader.lock(), thread_id)
}

/// Set on a `create` reply that made the thread, which then has no items
/// yet; a replayed `create` answers with the existing thread and no flag.
pub const NEW_THREAD: &str = "newThread";

/// Every host this daemon knows as a shared daemon: as its link says while
/// it is linked, else as this store remembers it (`is_shared_host`).
pub fn shared_hosts(core: &Core) -> HashSet<String> {
    let mut hosts = core
        .state
        .store
        .lock()
        .remembered_shared_hosts()
        .unwrap_or_default();
    for peer in core.state.peers.all() {
        if peer.is_shared() {
            hosts.insert(peer.host.clone());
        } else {
            hosts.remove(&peer.host);
        }
    }
    hosts
}

/// What the user calls host `host`: its link's name, else its id.
pub(crate) fn host_name(core: &Core, host: &str) -> String {
    core.state
        .peers
        .get(host)
        .map_or_else(|| host.to_owned(), |peer| peer.name.clone())
}

/// Refuses `op` on thread `thread_id` when a shared daemon owns it: one
/// takes no peer event, report, watch or notification from this daemon.
pub fn reject_shared_thread(core: &Core, thread_id: &str, op: &str) -> Result<()> {
    if let Owner::Peer(host) = owner(core, thread_id)
        && is_shared_host(core, &host)
    {
        bail!(
            "{} is a shared daemon; {op} is disabled on shared links",
            host_name(core, &host)
        );
    }
    Ok(())
}

/// Whether `host` is a shared daemon: as its link says while it is linked,
/// else as this store remembers it (`Store::remembered_shared`), so the
/// checks hold while it is away and after a restart.
pub fn is_shared_host(core: &Core, host: &str) -> bool {
    if let Some(peer) = core.state.peers.get(host) {
        return peer.is_shared();
    }
    core.state
        .store
        .lock()
        .remembered_shared(host)
        .unwrap_or(false)
}

/// Sends `request` to the daemon that owns `host`'s threads.
pub async fn forward(core: &Core, host: &str, request: Request) -> Result<Value> {
    if let Request::Workflow { operation, .. } = &request
        && crate::artifact_shares::is_share_workflow_op(operation)
        && (!crate::artifact_shares::is_peer_share_workflow_op(operation)
            || core.state.peers.is_shared()
            || core.state.config.lock().shared_daemon.enabled
            || is_shared_host(core, host)
            || core
                .state
                .reader
                .lock()
                .remembered_shared(host)
                .unwrap_or(true))
    {
        bail!("Not available on this host");
    }
    if is_shared_host(core, host)
        && matches!(
            request,
            Request::PeerEvent { .. }
                | Request::Warp { .. }
                | Request::PeerAnswer { .. }
                | Request::ImportThread { .. }
                | Request::HandoffOffer { .. }
        )
    {
        bail!(
            "{} is a shared daemon; cross-host peer operations are disabled on shared links",
            host_name(core, host)
        );
    }
    let Some(peer) = core.state.peers.get(host) else {
        bail!(
            "{}thread's host {host} is not linked to this daemon",
            link::LINK_ERROR
        );
    };
    let request = match request {
        // An owner from before notes takes a noted answer as one with the
        // note in its text, rather than refusing it (`questions::fold_note`).
        // While the owner's builds are not known, the answer waits: the
        // window's outbox hands it over again.
        Request::Workflow {
            thread_id,
            operation,
            input: Some(mut input),
        } if operation == "answer_question" => {
            crate::questions::note_for_owner(
                &mut input,
                peer.capability(link::ANSWER_NOTE),
                &peer.name,
            )?;
            Request::Workflow {
                thread_id,
                operation,
                input: Some(input),
            }
        }
        request => request,
    };
    if let Request::Workflow { operation, .. } = &request
        && crate::artifact_shares::is_peer_share_workflow_op(operation)
    {
        if !peer.session.connected() {
            bail!("{}{} is offline", link::LINK_ERROR, peer.name);
        }
        if !peer.runs(link::PEER_ARTIFACT_SHARES)
            || (matches!(operation.as_str(), "share_preview" | "share_update")
                && !peer.runs(link::PEER_SHARE_PREVIEW))
            || (operation == "share_refresh" && !peer.runs(link::PUBLIC_ARTIFACT_SHARES))
        {
            bail!(
                "{} does not support remote artifact sharing yet; update River Pilot there",
                peer.name
            );
        }
    }
    let created = matches!(&request, Request::Workflow { operation, .. } if operation == "create");
    let forked = matches!(
        &request,
        Request::Act {
            action: crate::action::Action::ForkThread { .. }
        }
    );
    let handed = matches!(
        &request,
        Request::Act {
            action: crate::action::Action::ForkToHost { .. }
        }
    );
    let mut required_flags: BTreeSet<String> = request
        .required_thread_flags()
        .into_iter()
        .map(str::to_owned)
        .collect();
    {
        let store = core.state.store.lock();
        let mut ids: Vec<String> = Vec::new();
        // A forwarded placement command needs the same flag checks as a bare action.
        let inner = match &request {
            Request::Command { run, .. } => run.as_ref(),
            request => request,
        };
        match inner {
            Request::Warp { caller, input } => {
                ids.push(caller.clone());
                if let Some(t) = input["thread"].as_str() {
                    ids.push(t.to_owned());
                }
            }
            Request::PeerAnswer {
                caller, thread_id, ..
            } => {
                ids.push(caller.clone());
                ids.push(thread_id.clone());
            }
            Request::Act { action } => {
                if let Some(tid) = action.thread_id() {
                    ids.push(tid.to_owned());
                }
                if let crate::action::Action::CreateWarp { threads, .. } = action {
                    ids.extend(threads.iter().cloned());
                }
            }
            Request::Workflow {
                thread_id, input, ..
            } => {
                if !thread_id.is_empty() {
                    ids.push(thread_id.clone());
                }
                if let Some(inp) = input {
                    if let Some(id) = inp["id"].as_str() {
                        ids.push(id.to_owned());
                    }
                    if let Some(t) = inp["thread"].as_str() {
                        ids.push(t.to_owned());
                    }
                    if let Some(t) = inp["threadId"].as_str() {
                        ids.push(t.to_owned());
                    }
                }
            }
            _ => {}
        }
        if !ids.is_empty() {
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            required_flags.extend(crate::warps::union_local_flags(&store, &refs)?);
        }
    }
    let mut answer = peer.call_requiring_flags(request, required_flags).await?;
    if handed {
        return crate::handoff::hold(core, &answer);
    }
    if created || forked {
        let shared = is_shared_host(core, host);
        let thread: crate::model::Thread =
            serde_json::from_value(answer.clone()).context("decoding the thread its host made")?;
        if thread.host != host {
            bail!(
                "thread {} belongs to {}, expected {host}",
                thread.id,
                thread.host
            );
        }
        let mut store = core.state.store.lock();
        if shared {
            crate::replica::sanitize_shared_thread_links(&store, host, None, &mut answer)?;
        }
        answer = store.replica_receive(&answer, false)?;
    }
    crate::replica::receive_reply(core, Some(host), &mut answer)?;
    if created
        && answer[NEW_THREAD] == true
        && let Some(id) = answer["id"].as_str()
    {
        core.state.store.lock().replica_mark_complete(id)?;
    }
    Ok(answer)
}

/// The longest a window waits on one owner's search.
const SEARCH_WAIT: Duration = Duration::from_secs(10);
/// The most hits an owner lists for each of its threads.
const SEARCH_HITS: usize = 10;

/// Every host whose threads this daemon holds replicas of, and whether its
/// owner can be asked to search them (`search`): while the link carries
/// the search on its data connection (`Session::data_calls`), so its
/// answer never queues ahead of control replies.
pub fn search_hosts(core: &Core) -> Vec<Value> {
    let hosts: BTreeSet<String> = core.state.replicas.lock().values().cloned().collect();
    hosts
        .into_iter()
        .map(|host| {
            let askable = core.state.peers.get(&host).is_some_and(|peer| {
                peer.session.connected()
                    && peer.session.data_calls()
                    && peer.runs(link::SEARCH_OWNED)
            });
            json!({"host": host, "askable": askable})
        })
        .collect()
}

/// The host linked directly to this one that `host` names, by host id, or
/// by a name only it has; `None` when it names this host. A name two hosts
/// share, this one included, names neither: their ids tell them apart.
pub fn named(core: &Core, host: &str) -> Result<Option<Arc<Peer>>> {
    let own = core.state.host.clone();
    if host == own {
        return Ok(None);
    }
    let peers = core.state.peers.all();
    if let Some(peer) = peers.iter().find(|peer| peer.host == host) {
        return Ok(Some(peer.clone()));
    }
    let own_name = crate::remote_control::computer_name();
    let mut named: Vec<(String, String)> = peers
        .iter()
        .filter(|peer| peer.name.eq_ignore_ascii_case(host))
        .map(|peer| (peer.name.clone(), peer.host.clone()))
        .collect();
    if own_name.eq_ignore_ascii_case(host) {
        named.push((format!("{own_name}, this host"), own.clone()));
    }
    match named.as_slice() {
        [] => {}
        [(_, id)] if *id == own => return Ok(None),
        [(_, id)] => return Ok(peers.into_iter().find(|peer| peer.host == *id)),
        several => {
            let mut listed: Vec<String> = several
                .iter()
                .map(|(name, id)| format!("{name} ({id})"))
                .collect();
            listed.sort_unstable();
            bail!(
                "{host} names more than one host: {}; name one by its id",
                listed.join(", ")
            );
        }
    }
    let mut linked: Vec<&str> = peers.iter().map(|peer| peer.name.as_str()).collect();
    linked.sort_unstable();
    bail!(
        "{host} is not linked to this host directly; linked: {}",
        if linked.is_empty() {
            "none".to_owned()
        } else {
            linked.join(", ")
        }
    )
}

/// Runs backend call `method` on linked host `host`, whose daemon must say
/// it runs `capability`.
pub async fn backend(
    core: &Core,
    host: &str,
    capability: &str,
    method: &str,
    mut params: Value,
) -> Result<Value> {
    let Some(peer) = core.state.peers.get(host) else {
        bail!("{}{host} is not linked to this daemon", link::LINK_ERROR);
    };
    match peer.capability(capability) {
        Some(true) => {}
        Some(false) => bail!(
            "{} runs a River Pilot daemon from before {method}; update it",
            peer.name
        ),
        None => bail!("{}Not connected to {}", link::LINK_ERROR, peer.name),
    }
    if let Some(params) = params.as_object_mut() {
        params.remove("host");
    }
    peer.call(Request::Backend {
        method: method.to_owned(),
        params,
    })
    .await
}

/// Asks `host`'s owner to run the window's search over the threads it
/// owns, with at most `SEARCH_HITS` hits a thread, waiting `SEARCH_WAIT`.
pub async fn search(core: &Core, host: &str, mut params: Value) -> Result<Value> {
    let Some(peer) = core.state.peers.get(host) else {
        bail!("{}{host} is not linked to this daemon", link::LINK_ERROR);
    };
    match peer.capability(link::SEARCH_OWNED) {
        Some(true) => {}
        Some(false) => bail!("{} cannot search its own threads", peer.name),
        None => bail!("{}Not connected to {}", link::LINK_ERROR, peer.name),
    }
    if !peer.session.data_calls() {
        bail!(
            "{} answers no calls on its data connection, and a search over its link would travel on control",
            peer.name
        );
    }
    params["owned"] = json!(true);
    params["limit"] = json!(SEARCH_HITS);
    if let Some(params) = params.as_object_mut() {
        params.remove("host");
    }
    let request = Request::Backend {
        method: "search_threads".into(),
        params,
    };
    tokio::time::timeout(SEARCH_WAIT, peer.call(request))
        .await
        .map_err(|_| {
            anyhow!(
                "{}{} did not answer a search within {}s",
                link::LINK_ERROR,
                peer.name,
                SEARCH_WAIT.as_secs()
            )
        })?
}

/// Runs `action` on the host that owns `thread`, which must be a replica
/// here.
pub async fn forward_to_owner(
    core: &Core,
    thread: &str,
    action: crate::action::Action,
) -> Result<Value> {
    let Owner::Peer(host) = owner(core, thread) else {
        bail!("thread {thread} runs on this daemon");
    };
    forward(core, &host, Request::Act { action }).await
}

/// Applies a shared-mode change live: enabling shared mode drops all active
/// peer links; disabling shared mode restores outbound links from `hosts.toml`.
pub fn set_shared_mode(core: &Core, shared: bool) {
    core.state.peers.set_shared(shared);
    if !shared
        && let Some((broadcast, remote)) = core.state.peers.dialer.lock().clone()
        && let Ok(hosts) = crate::config::Hosts::load()
    {
        for host in &hosts.hosts {
            if core.state.peers.client(&host.name).is_none() {
                dial_with_shared(
                    core,
                    broadcast.clone(),
                    &host.name,
                    transport(core, host, &remote),
                    host.shared,
                );
            }
        }
    }
    emit_hosts(core);
}

/// Dials every host in `hosts.toml` and keeps each link open for the life
/// of the daemon. `remote` is the shell an ssh session runs to bridge to
/// the host's daemon. A shared daemon records its dialer but dials no peers.
pub fn dial_all(
    core: &Core,
    broadcast: Arc<Broadcast>,
    hosts: &crate::config::Hosts,
    remote: &str,
) {
    crate::config::with_apply_lock(|| {
        *core.state.peers.dialer.lock() = Some((broadcast.clone(), remote.to_owned()));
        if core.state.peers.is_shared() || core.state.peers.has_budgets() {
            return;
        }
        for host in &hosts.hosts {
            dial_with_shared(
                core,
                broadcast.clone(),
                &host.name,
                transport(core, host, remote),
                host.shared,
            );
        }
    });
}

/// How a host in `hosts.toml` is reached: `ssh` (or `RIVER_PILOT_SSH`) to its
/// name running `remote`, the bridge to its daemon's socket
/// (`crate::ssh::bridge`), with `iroh_proxy` attached and a native
/// `river-pilot/link/1` dial tried first when `iroh-hosts.toml` names a
/// `[[dial]]` route for it (and this daemon is not shared), or its own
/// command.
fn transport(core: &Core, host: &crate::config::Host, remote: &str) -> link::Transport {
    if host.command.is_empty() {
        let iroh_proxy =
            if core.state.config.lock().shared_daemon.enabled || crate::config::is_closed(core) {
                None
            } else {
                match crate::iroh_hosts::IrohHosts::load() {
                    Ok(iroh_hosts) => iroh_hosts.dial_for(&host.name).and_then(|dial| {
                        let socket = core.state.control_socket.lock().clone();
                        match crate::ssh::iroh_proxy_command(
                            &dial.endpoint,
                            &host.name,
                            socket.as_deref(),
                        ) {
                            Ok(command) => Some(link::IrohProxy {
                                endpoint: dial.endpoint.clone(),
                                command,
                                fallback_ssh: dial.fallback_ssh,
                            }),
                            Err(error) => {
                                warn!(
                                    host = %host.name,
                                    error = %format!("{error:#}"),
                                    "building iroh-proxy ProxyCommand; using direct ssh"
                                );
                                None
                            }
                        }
                    }),
                    Err(error) => {
                        warn!(
                            host = %host.name,
                            error = %format!("{error:#}"),
                            "reading iroh-hosts.toml; using direct ssh"
                        );
                        None
                    }
                }
            };
        link::Transport::Ssh {
            program: std::env::var_os("RIVER_PILOT_SSH").unwrap_or_else(|| "ssh".into()),
            destination: host.name.clone(),
            link: remote.to_owned(),
            attach: remote.to_owned(),
            // A routed host is linked natively over `river-pilot/link/1`
            // first, through `iroh_proxy` when it serves none.
            native: iroh_proxy.is_some(),
            iroh_proxy,
        }
    } else {
        link::Transport::Command {
            argv: host.command.clone(),
        }
    }
}

/// The window selected `thread`: the host that owns it is told it is
/// shown, every other dialed host that none of its threads is.
pub fn selection_changed(core: &Core, thread: Option<&str>) {
    let owner = thread.and_then(|id| core.state.store.lock().replicas.lock().get(id).cloned());
    let mut selected_peer: Option<(Arc<Peer>, u64)> = None;
    for peer in core.state.peers.all() {
        let target = thread
            .filter(|_| owner.as_deref() == Some(peer.host.as_str()))
            .map(str::to_owned);
        let seq = peer.begin_selection();
        if target.is_some() {
            selected_peer = Some((peer.clone(), seq));
        }
        let Some(client) = core.state.peers.client(&peer.name) else {
            continue;
        };
        client.select(target);
    }
    // A tailing owner sent none of the thread's items while it was not
    // shown: immediately defer `id` atomically so any immediate
    // `transcript_page` read (including from an older desktop without
    // `river-pilot-transcript-stale`) catches up even before `PEER_HEAD`
    // arrives, and issue a Control-lane ping barrier to close any
    // `ControlMsg::Focus` RTT gap.
    if let (Some(id), Some((peer, seq))) = (thread, selected_peer)
        && tails(core, &peer)
    {
        if !reads_through(core)
            && let Err(error) = defer_items(core, &peer, &[id.to_owned()])
        {
            debug!(thread = %id, error = %format!("{error:#}"), "deferring a shown thread's items");
        }
        confirm_selection(core, &peer, id.to_owned(), seq);
    }
}

/// Tells `host`, which just linked over `client`, the thread the window
/// picked before it did, if it is one of `host`'s. A selection made while
/// this runs reaches `host` through `selection_changed`; this one is sent
/// again until what it sent is still the selection, so it never leaves an
/// older one in place.
fn show_selection(core: &Core, host: &str, client: &Link) {
    let mut sent = None;
    loop {
        let selected = core.state.view.lock().selected.clone();
        if sent.as_ref() == Some(&selected) {
            return;
        }
        let owner = selected
            .as_deref()
            .and_then(|id| core.state.store.lock().replicas.lock().get(id).cloned());
        client.select(selected.clone().filter(|_| owner.as_deref() == Some(host)));
        sent = Some(selected);
    }
}

/// Confirms that the owner processed `ControlMsg::Focus` for `thread_id` by
/// issuing a Control-lane `Ping` behind it. Once answered, any items emitted
/// while `Clients::shows` was not yet set on the owner are caught up on the
/// next incremental `transcript_page` read.
fn confirm_selection(core: &Core, peer: &Arc<Peer>, thread_id: String, seq: u64) {
    if !peer.session.connected() {
        return;
    }
    let core = core.clone();
    let peer = peer.clone();
    core.runtime().clone().spawn(async move {
        let sent_at = chrono::Utc::now().to_rfc3339();
        if let Err(error) = peer.call(Request::Ping { sent_at }).await {
            debug!(
                host = %peer.host,
                thread = %thread_id,
                error = %format!("{error:#}"),
                "confirming a peer thread selection"
            );
            return;
        }
        let still_selected = core.state.view.lock().selected.as_deref() == Some(thread_id.as_str());
        if !listed(&core, &peer)
            || !still_selected
            || peer
                .selection_seq
                .load(std::sync::atomic::Ordering::Acquire)
                != seq
        {
            return;
        }
        // A page the window read before the owner heard `ControlMsg::Focus`
        // may miss the items emitted between the two: it is read again now
        // that every later item is forwarded.
        if reads_through(&core) {
            if peer.mark_selection_confirmed(&thread_id, seq) {
                emit_transcript_stale(&core, &peer.host, &[thread_id]);
            }
            return;
        }
        // Hold `peer.syncing` while deferring `thread_id` and marking the
        // selection confirmed so any in-flight pre-Focus `complete_before_read`
        // finishes first and cannot clear our post-Focus deferral.
        let syncing = peer.syncing.lock().await;
        let still_selected = core.state.view.lock().selected.as_deref() == Some(thread_id.as_str());
        if !listed(&core, &peer)
            || !still_selected
            || peer
                .selection_seq
                .load(std::sync::atomic::Ordering::Acquire)
                != seq
        {
            return;
        }
        if !peer.synced() {
            peer.mark_selection_confirmed(&thread_id, seq);
            return;
        }
        let deferred = {
            let core = core.clone();
            let peer = peer.clone();
            let id = thread_id.clone();
            tokio::task::spawn_blocking(move || {
                // If selection_changed's deferral is still pending (no pre-Focus
                // read completed yet), keep its cursor intact; otherwise a read
                // raced before Focus took effect, so defer incrementally again.
                let already_deferred = {
                    let store = core.state.store.lock();
                    !store.replica_complete(&id)?
                };
                if already_deferred {
                    Ok(())
                } else {
                    defer_items(&core, &peer, &[id])
                }
            })
            .await
        };
        let confirmed = match deferred {
            Ok(Ok(())) => peer.mark_selection_confirmed(&thread_id, seq),
            Ok(Err(error)) => {
                debug!(
                    host = %peer.host,
                    thread = %thread_id,
                    error = %format!("{error:#}"),
                    "deferring a peer thread after selection confirmed"
                );
                false
            }
            Err(error) => {
                debug!(
                    host = %peer.host,
                    thread = %thread_id,
                    error = %format!("{error:#}"),
                    "joining post-selection deferral"
                );
                false
            }
        };
        drop(syncing);
        if confirmed {
            emit_transcript_stale(&core, &peer.host, &[thread_id]);
        }
    });
}

/// The window attached here gained or lost focus: every host this daemon
/// dials hears it, linked yet or not, so the one that owns the thread on
/// screen holds that thread's alerts.
pub fn focus_changed(core: &Core) {
    for client in core.state.peers.dialed() {
        client.relay_focus();
    }
}

/// Dials one host the way `dial_all` would have; for a host added while
/// the daemon runs. A shared daemon (`shared-hosts.toml`) is linked one way.
/// Serialized under `config::with_apply_lock` so it cannot interleave with
/// `reconcile_iroh_dials` (called under the same apply lock) and leak an
/// overwritten link.
pub fn dial_host(core: &Core, host: &crate::config::Host) -> Result<()> {
    crate::config::with_apply_lock(|| dial_host_locked(core, host))
}

/// Caller must hold `config::with_apply_lock` (`PUBLISH` lock).
pub(crate) fn dial_host_locked(core: &Core, host: &crate::config::Host) -> Result<()> {
    if core.state.config.lock().shared_daemon.enabled {
        bail!("This daemon is in shared mode; outbound host links are disabled.");
    }
    if crate::warp_budgets::has_active_budgets(core) {
        bail!("{}", crate::warp_budgets::ERR_REMOVE_BUDGETS_TO_LINK);
    }
    let (broadcast, remote) = core
        .state
        .peers
        .dialer
        .lock()
        .clone()
        .context("this daemon has not started dialing peers")?;
    core.state.peers.hang_up(&host.name);
    dial_with_shared(
        core,
        broadcast,
        &host.name,
        transport(core, host, &remote),
        host.shared,
    );
    Ok(())
}

/// Reconnects `name` using its current transport settings (including any
/// updated `iroh-hosts.toml` `[[dial]]` route) if `name` is configured in
/// `hosts.toml` and this daemon is dialing peers. Returns `true` if `name`
/// was redialed.
pub fn redial_host(core: &Core, name: &str) -> Result<bool> {
    redial_host_at(core, name, &crate::config::Hosts::file())
}

pub(crate) fn redial_host_at(
    core: &Core,
    name: &str,
    hosts_path: &std::path::Path,
) -> Result<bool> {
    let redialed = crate::config::with_apply_lock(|| {
        if core.state.config.lock().shared_daemon.enabled {
            return Ok(false);
        }
        if core.state.peers.dialer.lock().is_none() {
            return Ok(false);
        }
        let hosts = crate::config::Hosts::load_at(hosts_path)?;
        let Some(host) = hosts.host(name) else {
            return Ok(false);
        };
        dial_host_locked(core, host)?;
        Ok::<_, anyhow::Error>(true)
    })?;
    if redialed {
        emit_hosts(core);
    }
    Ok(redialed)
}

/// Reconnects `name` on demand: wakes an existing link or loads and dials it
/// under `config::with_apply_lock`, serialized with `remove_host` so a
/// removed host can never be redialed into a ghost link. Returns `true` if a
/// new link was dialed.
pub(crate) fn reconnect_host(core: &Core, name: &str) -> Result<bool> {
    reconnect_host_at(core, name, &crate::config::Hosts::file())
}

pub(crate) fn reconnect_host_at(
    core: &Core,
    name: &str,
    hosts_path: &std::path::Path,
) -> Result<bool> {
    crate::config::with_apply_lock(|| {
        if core.state.config.lock().shared_daemon.enabled {
            bail!("This daemon is in shared mode; outbound host links are disabled.");
        }
        core.state.peers.refused.lock().remove(name);
        if let Some(client) = core.state.peers.client(name) {
            client.reconnect_now();
            return Ok(false);
        }
        let hosts = crate::config::Hosts::load_at(hosts_path)?;
        let host = hosts
            .hosts
            .iter()
            .find(|host| host.name == name)
            .with_context(|| format!("{name} is not a host this daemon dials"))?;
        dial_host_locked(core, host)?;
        Ok(true)
    })
}

/// Removes `name` from the hosts files, hangs up its link, and clears its
/// remembered shared pin (bumping its removal epoch) atomically under
/// `config::with_apply_lock`, preventing any concurrent `reconnect_host`,
/// `redial_host`, `reconcile_iroh_dials`, or `add_host` from interleaving.
pub(crate) fn remove_host(core: &Core, name: &str) -> Result<crate::config::Hosts> {
    remove_host_at(
        core,
        name,
        &crate::config::Hosts::file(),
        #[cfg(test)]
        || {},
    )
}

pub(crate) fn remove_host_at(
    core: &Core,
    name: &str,
    hosts_path: &std::path::Path,
    #[cfg(test)] under_apply_lock_before_delete: impl FnOnce(),
) -> Result<crate::config::Hosts> {
    crate::config::with_apply_lock(|| {
        #[cfg(test)]
        under_apply_lock_before_delete();
        let hosts = crate::config::Hosts::update_at(hosts_path, |hosts| {
            hosts.hosts.retain(|known| known.name != name);
            if hosts.default_host == name {
                hosts.default_host.clear();
            }
            Ok((true, hosts.clone()))
        })?;
        core.state.peers.hang_up(name);
        // Added again, it is decided afresh whether it is shared.
        core.state
            .store
            .lock()
            .clear_remembered_shared_by_name(name)?;
        core.state.peers.clear_shared_name(name);
        Ok(hosts)
    })
}

/// Switches any peer links currently running on `ssh_fallback` back to Iroh
/// once the local Iroh endpoint becomes `Ready`.
pub fn heal_iroh_fallbacks(core: &Core) {
    for link in core.state.peers.dialed() {
        link.heal_iroh_if_fallback();
    }
}

/// Reconciles active peer links against `iroh-hosts.toml` after a config-file
/// watcher reload: evicts stale warm pool entries and redials only hosts whose
/// `[[dial]]` endpoint or `fallbackSsh` setting actually changed.
///
/// Called from `config::apply_published` while `PUBLISH` (`with_apply_lock`) is
/// already held, so it invokes `dial_host_locked` directly without re-entering
/// the apply lock.
pub(crate) fn reconcile_iroh_dials(core: &Core) {
    if core.state.config.lock().shared_daemon.enabled || crate::config::is_closed(core) {
        return;
    }
    if core.state.peers.dialer.lock().is_none() {
        return;
    }
    let Ok(iroh_hosts) = crate::iroh_hosts::IrohHosts::load() else {
        return;
    };
    let keep: std::collections::HashSet<river_pilot_net::EndpointId> = iroh_hosts
        .dial
        .iter()
        .filter_map(|d| d.endpoint.parse().ok())
        .collect();
    crate::phone_endpoint::evict_ssh_peers_not_in(&keep);
    let Ok(hosts) = crate::config::Hosts::load() else {
        return;
    };
    let mut changed = false;
    for host in &hosts.hosts {
        if !host.command.is_empty() {
            continue;
        }
        let wanted = iroh_hosts
            .dial_for(&host.name)
            .map(|d| (d.endpoint.clone(), d.fallback_ssh));
        let current = core
            .state
            .peers
            .client(&host.name)
            .and_then(|link| link.iroh_dial_signature());
        if current != wanted && dial_host_locked(core, host).is_ok() {
            changed = true;
        }
    }
    if changed {
        emit_hosts(core);
    }
}

/// What a daemon that dials a peer can run for it: the same as it tells a
/// window (whose hello adds only wire features), so a call works in either
/// direction of a link. A slice, not a counted array, so changes that each
/// add a capability merge without a count to reconcile.
pub const DIAL_CAPABILITIES: &[&str] = &[
    link::wire::SUGGEST_NEXT_MESSAGE,
    link::wire::NEXT_MESSAGE_PREFETCH,
    HOSTS_CAPABILITY,
    // A daemon parks a call a linked host answers may have run: it passes
    // the answer on to its own client as that client is told one
    // (`serve::as_told`), and acts on it itself only once, as a linked
    // sign-in left unconfirmed until its next attempt does.
    link::PARKS_MAY_HAVE_RUN,
    link::ANSWER_RETRIES,
    link::KILL_THREAD_AND_TOOLS,
    link::REPORT_ERROR,
    link::SIDEBAR_ORDER,
    link::SIDEBAR_RAISE_ONLY,
    link::ROOT_WARP_MOVES,
    link::DISMISS_QUESTION,
    link::MEMORY,
    link::MEMORY_CONFIRM,
    link::REFRESH_MODELS,
    link::PROVIDER_OFFER,
    link::PROVIDER_REFERRAL,
    link::MODEL_AVAILABILITY,
    link::HOST_MODELS,
    link::wire::PINNED_PROVIDER,
    crate::github_cli::METHOD,
    link::CHECK_PROVIDER,
    #[cfg(river_pilot_chatgpt_sign_in)]
    link::wire::CHATGPT_USAGE,
    #[cfg(river_pilot_chatgpt_sign_in)]
    link::wire::CHATGPT_RESETS,
    link::MEMORY_AGENT,
    link::COMPLETE_NEED,
    link::PR_INDEX_PAGED,
    link::PR_PREVIEW,
    link::RESUME_OUTAGE,
    link::GITHUB_REPOSITORIES,
    link::GITHUB_COMMITS,
    link::HOME_PATHS,
    link::PATH_HASH,
    link::FILE_REMOTE_URL,
    link::RESOLVE_WORKSPACE_BASENAMES,
    link::ATTACHMENT_PREVIEW,
    link::PHONE_ATTACHMENT_PREVIEW,
    link::ATTACHMENT_SLICE,
    link::CREATE_FIRST_MESSAGE_ADVANCE,
    link::CREATE_WARP_PROJECT,
    link::CREATE_FINISHES_SETUP,
    link::MEDIA_SLICE,
    link::PDF_SLICE,
    link::MEMORY_USAGE,
    link::HUB_REV,
    link::KILL_REQUEST,
    link::PEER_AGENT_READS,
    link::DELTA_REV,
    link::wire::DELTA_TOOL,
    link::SNAPSHOT_SINCE,
    link::PROCESS_MEMORY,
    link::MEMORY_AUTONOMY,
    link::MEMORY_LEARNING,
    link::FORK_COMPLETION,
    link::DELETE_THREAD,
    link::SEARCH_OWNED,
    link::COMMAND_SET_TITLE,
    link::COMMAND_SET_PLACEMENT,
    link::PLACEMENT_UNDO,
    link::PHONE_QUEUE_AFTER_TURN,
    link::PULL,
    link::wire::TRANSCRIPT_ROWS,
    link::wire::PEER_TAIL,
    link::wire::SYNC_DIGESTS,
    link::wire::THREAD_HANDOFF,
    link::wire::THREAD_FLAGS,
    link::wire::THREAD_NO_TRACE,
    link::HOST_RUN,
    link::DATA_CALLS,
    link::KEEP_AWAKE_STATE,
    link::CLOSE_IF_UNTITLED,
    link::THREAD_DIFF,
    link::SET_PARENT,
    link::THREAD_PRS,
    link::THREAD_ANSWERS,
    link::RESOLVED_DECISIONS,
    link::APPROVE_FOR_THREAD,
    link::LINKED_SIGN_IN,
    link::REQUEST_OUTCOMES,
    link::CODE_MODE,
    link::PAGE_REPLY,
    link::CANONICAL_DOCUMENT_PATHS,
    link::RICH_HTML_BRIEFS,
    link::PEER_ANSWER,
    link::PHONE_PAIR_OFFER,
    link::PHONE_PAIR_REISSUE,
    link::PEER_ARTIFACT_SHARES,
    link::PEER_SHARE_PREVIEW,
    link::PUBLIC_ARTIFACT_SHARES,
    link::TEAM_SHARING_HUMAN_APPROVAL,
    link::TEAM_SHARING_MANAGEMENT,
    link::TEAM_SHARING_PEERS,
    link::WARP_TOKEN_BUDGETS,
    link::WINDOWS_PATHS,
    // It links to a shared daemon one way, as its client (`link::client`).
    link::ONE_WAY_SHARED_HOST,
    link::ANSWER_ATTACHMENTS,
    link::ANSWER_NOTE,
    link::RIVER_PILOT_EVENTS,
    // Answered for this computer's own app only; a linked host's ask is
    // refused.
    crate::simulator::lifecycle::LIFECYCLE_CAPABILITY,
    crate::simulator::permissions::CONSENT_CAPABILITY,
    crate::warps::WARP_STANDING_ORDERS_CAPABILITY,
];

/// What this daemon says it runs, in its hello and as it dials: every
/// capability in `DIAL_CAPABILITIES`, and the Debug inspector's
/// (`NEXT_MESSAGE_DEBUG`) in a development daemon only
/// (`next_message::debug_served`), so a release daemon never offers it.
pub fn dial_capabilities() -> Vec<String> {
    DIAL_CAPABILITIES
        .iter()
        .copied()
        .chain(crate::next_message::debug_served().then_some(crate::link::wire::NEXT_MESSAGE_DEBUG))
        .map(str::to_owned)
        .chain(
            crate::modules::supported_thread_flags()
                .into_iter()
                .map(|flag| crate::link::thread_flag_capability(&flag)),
        )
        .collect()
}

impl Peer {
    /// Whether the peer is a shared daemon this daemon reaches one way.
    pub fn is_shared(&self) -> bool {
        self.session.is_shared() || self.session.state()["daemon"]["shared"] == true
    }

    /// Whether the connected peer's daemon said, in its latest hello, that it
    /// runs `capability`; `None` while the peer is offline or its hello
    /// capabilities are not yet known on the current connection.
    pub fn capability(&self, capability: &str) -> Option<bool> {
        if !self.session.connected() {
            return None;
        }
        let state = self.session.state();
        if matches!(state.get("state").and_then(Value::as_str), Some(s) if s != "connected") {
            return None;
        }
        let capabilities = state.get("daemon")?.get("capabilities")?.as_array()?;
        Some(capabilities.iter().any(|entry| entry == capability))
    }

    /// Whether the peer's daemon said, in its latest hello, that it runs
    /// `capability`.
    pub fn runs(&self, capability: &str) -> bool {
        self.capability(capability).unwrap_or(false)
    }

    /// What the peer's daemon said, in its latest hello, that it runs.
    pub fn capabilities(&self) -> Vec<String> {
        self.session.state()["daemon"]["capabilities"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|entry| entry.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The linked hosts that have not said, in their latest hello, that they
/// run `capability`: an older daemon, or one offline since before it said.
pub fn lacking(core: &Core, capability: &str) -> Vec<String> {
    let mut names: Vec<String> = core
        .state
        .peers
        .all()
        .into_iter()
        // A shared daemon holds no copy of this daemon's threads.
        .filter(|peer| !peer.is_shared() && !peer.runs(capability))
        .map(|peer| peer.name.clone())
        .collect();
    names.sort();
    names
}

/// How long a host that linked and then went away still counts in
/// `older_hosts`.
pub const REMEMBERED_DAYS: u32 = 30;

/// How often `remember_linked` records the hosts linked now.
pub const REMEMBER_EVERY: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Records each linked host, what it says it runs and that it was there
/// now (`Store::remember_peer`), so it counts in `older_hosts` for
/// `REMEMBERED_DAYS` after it was last seen, a restart of this daemon
/// included.
pub fn remember_linked(core: &Core) -> Result<()> {
    remember_linked_with(
        core,
        #[cfg(test)]
        || {},
    )
}

pub(crate) fn remember_linked_with(
    core: &Core,
    #[cfg(test)] between_snapshot_and_write: impl FnOnce(),
) -> Result<()> {
    let epochs_before: HashMap<String, u64> = {
        let epochs = core.state.store.lock().shared_pin_epochs();
        epochs.lock().clone()
    };
    let linked: Vec<_> = core
        .state
        .peers
        .all()
        .into_iter()
        .filter(|peer| peer.session.connected())
        .map(|peer| {
            (
                peer.host.clone(),
                peer.name.clone(),
                peer.capabilities(),
                peer.is_shared(),
            )
        })
        .collect();
    #[cfg(test)]
    between_snapshot_and_write();
    let store = core.state.store.lock();
    for (host, name, capabilities, shared) in linked {
        // Skip any host explicitly removed since `linked` was snapshotted so
        // a stale `shared = true` snapshot cannot resurrect a cleared pin.
        if store.shared_pin_epoch(&name) != epochs_before.get(&name).copied().unwrap_or(0) {
            continue;
        }
        store.remember_peer_mode(&host, &name, &capabilities, shared)?;
    }
    Ok(())
}

/// The hosts that may run a build without `capability` now: linked hosts
/// that have not said they run it, configured hosts not linked since this
/// daemon started, and every host seen linked within `REMEMBERED_DAYS`, or
/// whose threads this store copied before it kept records, that is not
/// linked now on a build that runs it. One that went away may have rolled
/// back since.
pub fn older_hosts(core: &Core, capability: &str) -> Result<Vec<String>> {
    let mut names = lacking(core, capability);
    names.extend(core.state.peers.unlinked());
    let remembered = core.state.store.lock().remembered_since(REMEMBERED_DAYS)?;
    names.extend(
        remembered
            .into_iter()
            .filter(|(host, _)| {
                !core
                    .state
                    .peers
                    .get(host)
                    .is_some_and(|peer| peer.session.connected() && peer.runs(capability))
            })
            .map(|(_, name)| name),
    );
    names.sort();
    names.dedup();
    Ok(names)
}

pub fn dial(core: &Core, broadcast: Arc<Broadcast>, name: &str, transport: link::Transport) {
    dial_with_shared(core, broadcast, name, transport, false);
}

/// `dial`, for a host `shared-hosts.toml` names a shared daemon when
/// `config_shared`: such a host, or one this store remembers as one, is
/// linked one way from the first hello.
fn dial_with_shared(
    core: &Core,
    broadcast: Arc<Broadcast>,
    name: &str,
    transport: link::Transport,
    config_shared: bool,
) {
    let computer = crate::remote_control::computer_name();
    let (host_id, pinned, remembered_peer_id, pin_epochs, pin_epoch) = {
        let store = core.state.store.lock();
        let remembered = match store.remembered_shared_by_name(name) {
            Ok(remembered) => remembered,
            Err(error) => {
                // Unread, a host is taken for shared: linked one way, it
                // gets nothing it should not.
                crate::errors::internal(
                    core,
                    None,
                    "Reading whether a host is a shared daemon failed",
                    &error,
                );
                true
            }
        };
        let remembered_id = store.remembered_host_id_by_name(name).ok().flatten();
        let pin_epochs = store.shared_pin_epochs();
        let pin_epoch = store.shared_pin_epoch(name);
        (
            store.host.clone(),
            config_shared || remembered || core.state.peers.is_shared_name_pinned(name, pin_epoch),
            remembered_id,
            pin_epochs,
            pin_epoch,
        )
    };
    let sink = Arc::new(Sink {
        core: core.clone(),
        name: name.to_owned(),
        host: Mutex::new(None),
        client: Mutex::new(None),
        remembered_shared: Mutex::new(None),
        control_up: std::sync::atomic::AtomicBool::new(false),
        watches: Arc::default(),
        pin_epochs,
        pin_epoch,
    });
    let handler_core = core.clone();
    let handler_sink = sink.clone();
    let handler: link::Handler = Arc::new(move |from, request| {
        let core = handler_core.clone();
        let watches = handler_sink.watches.clone();
        let caps = handler_sink
            .client
            .lock()
            .as_ref()
            .map(|client| client.peer_capabilities())
            .unwrap_or_default();
        let peer_supports_no_trace = caps.iter().any(|cap| cap == crate::link::THREAD_NO_TRACE);
        let policy = crate::session::CallPolicy {
            require_simulator_probe: false,
            peer_supports_thread_flags: caps.iter().any(|cap| cap == crate::link::THREAD_FLAGS),
            peer_supported_flags: crate::link::supported_flags(&caps),
            peer_supports_warp_orders: caps
                .iter()
                .any(|cap| cap == crate::warps::WARP_STANDING_ORDERS_CAPABILITY),
        };
        // Called as the call's line is read (`link::answer`): registered now,
        // the hash is found by the cancel behind it on the same connection.
        let hashing = crate::files::register_hash(watches.id(), &request);
        Box::pin(async move {
            let _hashing = hashing;
            crate::session::handle_in_with_peer_no_trace(
                &core,
                crate::action::Actor::Peer(from),
                request,
                Some(&watches),
                policy,
                false,
                peer_supports_no_trace,
            )
            .await
        })
    });
    let client = Link::new(
        name.to_owned(),
        transport,
        link::Side {
            host: host_id,
            name: computer,
            capabilities: dial_capabilities(),
            events: sink.clone(),
            platform: Arc::new(Relay {
                from: name.to_owned(),
                broadcast: broadcast.clone(),
                remote_shared: std::sync::atomic::AtomicBool::new(pinned),
            }),
            handler: Some(handler),
            broadcast: Some(broadcast.frames.clone()),
        },
    );
    if pinned {
        client.pin_shared();
    }
    *sink.client.lock() = Some(client.clone());
    if core.state.peers.add_dialing(name, client.clone()) {
        // Re-check after publishing into `dialing`: paired with
        // `on_remote_shared` recording `pinned_shared_names` and `store`
        // before checking `peers.client`, an observation from a redialed link
        // (including a legacy refusal with no host id) cannot fall between
        // reading state and registering the replacement link.
        if !pinned
            && (core.state.peers.is_shared_name_pinned(name, pin_epoch)
                || core
                    .state
                    .store
                    .lock()
                    .remembered_shared_by_name(name)
                    .unwrap_or(true))
        {
            client.pin_shared();
        }
        let mut ids = core.state.peers.dialing_ids.lock();
        if let Some(id) = remembered_peer_id {
            ids.insert(name.to_owned(), id);
        } else {
            ids.remove(name);
        }
        drop(ids);
        client.supervise_on(&core.runtime());
    }
}

/// A dialed peer's desktop: what its daemon asks of a window goes to the
/// one attached here, marked with the peer so no daemon relays it twice.
/// The window's focus is read from here and told to the peer.
pub(crate) struct Relay {
    pub(crate) from: String,
    pub(crate) broadcast: Arc<Broadcast>,
    /// The peer is a shared daemon: nothing it asks opens here.
    pub(crate) remote_shared: std::sync::atomic::AtomicBool,
}

/// Sends a window request a peer's daemon made to the window attached
/// here, marked with the peer so no daemon relays it twice. A badge, a
/// sleep assertion, or an `open_path` request is never relayed from a peer,
/// and `open_url` is relayed only for valid `http`/`https` URLs.
pub fn relay_platform(broadcast: &Broadcast, from: &str, frame: PlatformFrame) {
    let from = Some(from.to_owned());
    let frame = match frame {
        PlatformFrame::Notification {
            title,
            body,
            sound,
            target,
            ..
        } => PlatformFrame::Notification {
            title,
            body,
            sound,
            from,
            target,
        },
        PlatformFrame::OpenUrl { url, .. } => {
            if let Err(error) = crate::link::serve::validate_open_url(&url) {
                warn!(
                    from = from.as_deref().unwrap_or(""),
                    url,
                    error = %format!("{error:#}"),
                    "dropping disallowed open_url from peer daemon"
                );
                return;
            }
            PlatformFrame::OpenUrl { url, from }
        }
        PlatformFrame::OpenPath { path, .. } => {
            warn!(
                from = from.as_deref().unwrap_or(""),
                path, "dropping open_path from peer daemon"
            );
            return;
        }
        PlatformFrame::Badge { .. } | PlatformFrame::KeepAwake { .. } => return,
    };
    broadcast.send(&crate::session::Frame::Platform(frame));
}

impl Platform for Relay {
    fn show_notification(
        &self,
        title: &str,
        body: &str,
        sound: &str,
        target: Option<&crate::notify::NotificationTarget>,
    ) {
        relay_platform(
            &self.broadcast,
            &self.from,
            PlatformFrame::Notification {
                title: title.to_owned(),
                body: body.to_owned(),
                sound: sound.to_owned(),
                from: None,
                target: target.cloned(),
            },
        );
    }

    fn set_badge(&self, _count: Option<i64>) {}

    fn keep_awake(&self, _busy: bool, _enabled: bool) {}

    fn open_url(&self, url: &str) -> Result<()> {
        crate::link::serve::validate_open_url(url)?;
        if self
            .remote_shared
            .load(std::sync::atomic::Ordering::Acquire)
        {
            warn!(from = %self.from, url, "dropping open_url from a shared daemon");
            return Ok(());
        }
        relay_platform(
            &self.broadcast,
            &self.from,
            PlatformFrame::OpenUrl {
                url: url.to_owned(),
                from: None,
            },
        );
        Ok(())
    }

    fn browser_is_local(&self) -> bool {
        false
    }

    fn open_path(&self, path: &std::path::Path) -> Result<()> {
        warn!(
            from = %self.from,
            path = %path.display(),
            "dropping open_path from peer daemon"
        );
        bail!("Opening local paths from a peer daemon is disabled")
    }

    /// Once shared, a peer stays shared for this link (`Link::pin_shared`).
    fn set_shared_daemon(&self, shared: bool) {
        if shared {
            self.remote_shared
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    /// The window attached here, never one whose focus a linked host
    /// relays here: that focus goes no further.
    fn is_focused(&self) -> bool {
        self.broadcast.own_focused()
    }

    fn window_focused(&self) -> bool {
        self.broadcast.own_focused()
    }
}

/// What a dialed peer's session delivers to: link state, and the peer's
/// events, applied to this daemon's replicas.
struct Sink {
    core: Core,
    name: String,
    /// The peer's host id, known once its `ATTACHED` answer arrives.
    host: Mutex<Option<String>>,
    client: Mutex<Option<Arc<Link>>>,
    /// Whether the host was last remembered as shared, for this link.
    remembered_shared: Mutex<Option<bool>>,
    control_up: std::sync::atomic::AtomicBool,
    /// Document watches the peer opened here over this link; released
    /// when the link drops, as an accepted session's are when it ends.
    watches: Arc<crate::session::Watches>,
    /// Shared-pin removal epochs from `Store`, checked without holding `store`.
    pin_epochs: Arc<Mutex<HashMap<String, u64>>>,
    /// Removal epoch for `name` when this link started; bumped only on
    /// explicit removal (`clear_remembered_shared_by_name`), never on redials.
    pin_epoch: u64,
}

impl Events for Sink {
    fn emit(&self, event: &str, payload: Value) -> Result<()> {
        match event {
            "river-pilot-attach" => {
                self.link_changed(&payload);
                Ok(())
            }
            crate::session::RESYNC => {
                if let Some(host) = self.host.lock().clone() {
                    spawn_sync(&self.core, &host);
                }
                Ok(())
            }
            _ => {
                let Some(host) = self.host.lock().clone() else {
                    return Ok(());
                };
                receive(&self.core, &host, event, &payload)
            }
        }
    }

    fn emit_all(&self, events: Vec<(String, Value)>) -> Vec<Result<()>> {
        let link_state =
            |name: &str| name == "river-pilot-attach" || name == crate::session::RESYNC;
        if events.iter().any(|(name, _)| link_state(name)) {
            return events
                .into_iter()
                .map(|(name, payload)| self.emit(&name, payload))
                .collect();
        }
        let Some(host) = self.host.lock().clone() else {
            return events.iter().map(|_| Ok(())).collect();
        };
        receive_all(&self.core, &host, events)
    }

    fn is_pinned_shared(&self, host: &str) -> bool {
        !host.is_empty()
            && self
                .core
                .state
                .store
                .lock()
                .remembered_shared(host)
                .unwrap_or(true)
    }

    /// Counts only while this is the link `host` is listed under: not from one
    /// that was refused or replaced, nor from a shared daemon.
    fn on_iroh_route(&self, host: &str, route: &link::wire::IrohRoute) {
        let Some(client) = self.client.lock().clone() else {
            return;
        };
        let session: Arc<dyn Session> = client.clone();
        crate::iroh_hosts::learn_route(&self.core, &self.name, route, || {
            !client.is_remote_shared() && self.core.state.peers.listed(host, &session)
        });
    }

    /// The far end said it is a shared daemon: remembered so at once, before
    /// anything is copied from it, and moved to `shared-hosts.toml`. A
    /// shared daemon that may not be that host (`check_shared_host_identity`)
    /// is refused on its row.
    fn on_remote_shared(&self, host: Option<&str>) {
        self.on_remote_shared_at(
            host,
            &crate::config::Hosts::file(),
            #[cfg(test)]
            || {},
            #[cfg(test)]
            || {},
        );
    }
}

#[cfg(test)]
pub(crate) fn test_on_remote_shared_at(
    core: &Core,
    name: &str,
    host: Option<&str>,
    hosts_path: &std::path::Path,
    before_store: impl FnOnce(),
    before_config: impl FnOnce(),
) {
    let (pin_epochs, pin_epoch) = {
        let store = core.state.store.lock();
        (store.shared_pin_epochs(), store.shared_pin_epoch(name))
    };
    let sink = Sink {
        core: core.clone(),
        name: name.to_owned(),
        host: Mutex::new(None),
        client: Mutex::new(core.state.peers.client(name)),
        remembered_shared: Mutex::new(None),
        control_up: std::sync::atomic::AtomicBool::new(false),
        watches: Arc::default(),
        pin_epochs,
        pin_epoch,
    };
    sink.on_remote_shared_at(host, hosts_path, before_store, before_config);
}

impl Sink {
    fn pin_epoch_current(&self) -> bool {
        self.pin_epochs.lock().get(&self.name).copied().unwrap_or(0) == self.pin_epoch
    }

    fn on_remote_shared_at(
        &self,
        host: Option<&str>,
        hosts_path: &std::path::Path,
        #[cfg(test)] before_store: impl FnOnce(),
        #[cfg(test)] before_config: impl FnOnce(),
    ) {
        if !self.pin_epoch_current() {
            return;
        }
        #[cfg(test)]
        before_store();
        if let Some(id) = host.filter(|id| !id.is_empty()) {
            let remembered = {
                let store = self.core.state.store.lock();
                if !self.pin_epoch_current() {
                    return;
                }
                store.remember_peer_mode(id, &self.name, &[], true)
            };
            match remembered {
                Ok(()) => *self.remembered_shared.lock() = Some(true),
                Err(error) => {
                    if !self
                        .client
                        .lock()
                        .as_ref()
                        .is_some_and(|client| client.is_stopped())
                    {
                        self.refuse(format!("{error:#}"));
                    }
                    return;
                }
            }
        }
        if !self.pin_epoch_current() {
            return;
        }
        // Record host-name-only observations before checking `peers.client` so
        // a legacy refusal (`host: None`) firing between `hang_up` and
        // `add_dialing` during a redial is still seen by the replacement link.
        self.core
            .state
            .peers
            .record_shared_name(&self.name, self.pin_epoch);
        // If a routine redial already swapped in a replacement link before
        // this observation reached SQLite (including legacy shared-daemon
        // refusals where `host` is `None`), propagate the pin immediately so a
        // subsequent `shared=false` hello cannot open two-way traffic.
        if let Some(current) = self.core.state.peers.client(&self.name)
            && self.pin_epoch_current()
            && !current.is_remote_shared()
        {
            current.pin_shared();
            current.restart(Role::Control);
            current.restart(Role::Data);
            emit_hosts(&self.core);
        }
        #[cfg(test)]
        before_config();
        if let Err(error) = crate::config::Hosts::mark_shared_at_if(hosts_path, &self.name, || {
            self.pin_epoch_current()
        }) {
            crate::errors::internal(
                &self.core,
                None,
                "Moving a shared host to shared-hosts.toml failed",
                &error,
            );
        }
    }
    /// Refuses this link for `reason`, shown on its row: it is stopped, and
    /// links again only when the user adds the host again.
    fn refuse(&self, reason: String) {
        tracing::error!(host = %self.name, %reason, "shared host refused");
        if let Some(client) = self.client.lock().clone() {
            if let Some(host) = self.host.lock().take() {
                let session: Arc<dyn Session> = client.clone();
                self.core.state.peers.unregister(&host, &session);
            }
            client.stop();
        }
        self.core
            .state
            .peers
            .refused
            .lock()
            .insert(self.name.clone(), reason);
        self.watches.release(&self.core);
        emit_hosts(&self.core);
    }

    fn link_changed(&self, state: &Value) {
        let stopped = self
            .client
            .lock()
            .as_ref()
            .is_some_and(|client| client.is_stopped());
        if stopped {
            self.watches.close(&self.core);
        }
        if state["refused"] == true {
            let reason = state["error"]
                .as_str()
                .unwrap_or("peer refused connection")
                .to_owned();
            tracing::error!(host = %self.name, %reason, "peer refused");
            if let Some(host) = self.host.lock().take()
                && let Some(client) = self.client.lock().clone()
            {
                let session: Arc<dyn Session> = client;
                self.core.state.peers.unregister(&host, &session);
            }
            self.core
                .state
                .peers
                .refused
                .lock()
                .insert(self.name.clone(), reason);
            self.watches.release(&self.core);
            emit_hosts(&self.core);
            return;
        }
        let connected = state["state"] == "connected";
        let understands_hosts = state["daemon"]["capabilities"]
            .as_array()
            .is_some_and(|list| list.iter().any(|entry| entry == HOSTS_CAPABILITY));
        if connected && !understands_hosts {
            let version = state["daemon"]["version"]
                .as_str()
                .unwrap_or("unknown version")
                .to_owned();
            let reason = format!(
                "{} runs a river-pilot-daemon from before hosts ({version}); update it with `river-pilot daemon install {}` and reconnect",
                self.name, self.name
            );
            tracing::error!(host = %self.name, %reason, "peer outdated");
            self.core.state.peers.refused.lock().remove(&self.name);
            self.core
                .state
                .peers
                .outdated
                .lock()
                .insert(self.name.clone(), reason);
            if let Some(client) = self.client.lock().clone() {
                client.restart(Role::Control);
            }
            self.watches.release(&self.core);
            emit_hosts(&self.core);
            return;
        }
        let upgrade_status = state.get("migration").is_some()
            || (state["state"] == "incompatible" && state["refused"] != true);
        if !stopped && (connected || upgrade_status) {
            // A host that names itself stays refused until it is accepted below:
            // this link may be refused as well.
            if !connected || state["daemon"]["host"].as_str().is_none() {
                self.core.state.peers.refused.lock().remove(&self.name);
            }
            self.core.state.peers.outdated.lock().remove(&self.name);
        }
        if !stopped
            && connected
            && let Some(id) = state["daemon"]["host"].as_str()
            && let Some(client) = self.client.lock().clone()
        {
            let shared = state["daemon"]["shared"] == true || client.is_remote_shared();
            let remembered_shared = self.core.state.store.lock().remembered_shared(id);
            // A shared daemon that may not be this host is refused.
            if shared
                && let Err(error) = self
                    .core
                    .state
                    .store
                    .lock()
                    .check_shared_host_identity(id, &self.name)
            {
                self.refuse(format!("{error:#}"));
                return;
            }
            // A host remembered as shared is linked one way, whatever its
            // daemon says now (an error reading that is taken as shared).
            if remembered_shared.as_ref().map_or(true, |shared| *shared)
                && !client.is_remote_shared()
            {
                client.pin_shared();
                client.restart(Role::Control);
                client.restart(Role::Data);
                emit_hosts(&self.core);
                return;
            }
            let capabilities: Vec<String> = state["daemon"]["capabilities"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|entry| entry.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let session: Arc<dyn Session> = client.clone();
            let listed = self.core.state.peers.listed(id, &session);
            // Remembered in its effective mode, with what it runs, as it is
            // listed and whenever that mode changes: before it is listed, so
            // nothing is copied from a shared host before it is held as one.
            if !listed || *self.remembered_shared.lock() != Some(shared) {
                let remembered = {
                    let store = self.core.state.store.lock();
                    if !self.pin_epoch_current() {
                        return;
                    }
                    store.remember_peer_mode(id, &self.name, &capabilities, shared)
                };
                match remembered {
                    Ok(()) => *self.remembered_shared.lock() = Some(shared),
                    Err(error) => {
                        crate::errors::internal(
                            &self.core,
                            None,
                            "Remembering a linked host's build failed",
                            &error,
                        );
                    }
                }
                if shared
                    && let Err(error) = crate::config::Hosts::mark_shared_if(&self.name, || {
                        self.pin_epoch_current()
                    })
                {
                    crate::errors::internal(
                        &self.core,
                        None,
                        "Moving a shared host to shared-hosts.toml failed",
                        &error,
                    );
                }
            }
            if listed {
                self.core.state.peers.refused.lock().remove(&self.name);
            } else {
                #[cfg(test)]
                if let Some(look) = self.core.state.peers.undecided.lock().take() {
                    look(&self.core);
                }
                match self
                    .core
                    .state
                    .peers
                    .register_dialed(&self.name, &client, id)
                {
                    Ok(true) => {
                        self.core.state.peers.refused.lock().remove(&self.name);
                        *self.host.lock() = Some(id.to_owned());
                        show_selection(&self.core, id, &client);
                    }
                    Ok(false) => {}
                    Err(error) => {
                        let reason = format!("{error:#}");
                        tracing::error!(host = %self.name, %reason, "peer refused");
                        self.core
                            .state
                            .peers
                            .refused
                            .lock()
                            .insert(self.name.clone(), reason);
                        client.restart(Role::Control);
                    }
                }
            }
        }
        let data_down = state["data"] != "up";
        let known = self.host.lock().clone();
        if let Some(host) = known
            && let Some(client) = self.client.lock().clone()
            && let Some(peer) = self.core.state.peers.get(&host)
            && Arc::ptr_eq(&peer.session, &(client as Arc<dyn Session>))
        {
            let control_came_up = connected
                && !self
                    .control_up
                    .swap(connected, std::sync::atomic::Ordering::Relaxed);
            if !connected {
                self.control_up
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                peer.begin_selection();
            }
            if data_down {
                peer.mark_disconnected();
            }
            if control_came_up {
                control_opened(&self.core, peer, !data_down);
            }
        }
        if !connected && !stopped {
            self.watches.release(&self.core);
        }
        emit_hosts(&self.core);
    }
}

/// This daemon's needs plus every linked peer's: what the window shows.
pub fn merged_needs(core: &Core, own: Value) -> Value {
    let host = core.state.host.clone();
    let mut all: Vec<Value> = owned_by(own.as_array().cloned().unwrap_or_default(), &host);
    for peer in core.state.peers.all() {
        if let Some(theirs) = peer.needs_human.lock().as_array() {
            all.extend(owned_by(theirs.clone(), &peer.host));
        }
    }
    Value::Array(one_item_per_pr(all))
}

/// `needs` with one item per pull request, from this daemon or any peer: the
/// first active one for each PR URL, or the first dismissed one when none is
/// active.
pub(crate) fn one_item_per_pr(needs: Vec<Value>) -> Vec<Value> {
    let pr_of = |need: &Value| {
        (need["kind"] == "pr_approval")
            .then(|| need["url"].as_str().and_then(crate::needs_human::pr_url))
            .flatten()
    };
    let active: std::collections::HashSet<String> = needs
        .iter()
        .filter(|need| need["dismissed"] != true)
        .filter_map(pr_of)
        .collect();
    let mut seen = std::collections::HashSet::new();
    needs
        .into_iter()
        .filter(|need| {
            pr_of(need).is_none_or(|url| {
                (need["dismissed"] != true || !active.contains(&url)) && seen.insert(url)
            })
        })
        .collect()
}

/// `needs` with `ownerHost` naming `host` where none is named yet, so a
/// daemon a merged list reaches can tell the sender's needs from ones it
/// relays.
fn owned_by(mut needs: Vec<Value>, host: &str) -> Vec<Value> {
    for need in &mut needs {
        if need.get("ownerHost").is_none() {
            need["ownerHost"] = json!(host);
        }
    }
    needs
}

/// The needs in `payload` that are `host`'s own: of a thread it owns, as
/// this store's copy says, or naming it as their owner where this store
/// holds no copy. Another host's needs are never taken from it.
fn filter_peer_needs(store: &crate::store::Store, host: &str, payload: &Value) -> Value {
    let theirs: Vec<Value> = payload
        .as_array()
        .map(|needs| {
            needs
                .iter()
                .filter(|need| {
                    let row = need["threadId"]
                        .as_str()
                        .and_then(|id| store.thread(id).ok());
                    match need["ownerHost"].as_str() {
                        Some(owner) => {
                            owner == host && !row.is_some_and(|thread| thread.host != host)
                        }
                        None => row.is_some_and(|thread| thread.host == host),
                    }
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    Value::Array(theirs)
}

fn merge_needs_delta(current: &Value, changed: &[Value], removed: &[String]) -> Value {
    let removed_set: HashSet<&str> = removed.iter().map(String::as_str).collect();
    let changed_ids: HashSet<&str> = changed
        .iter()
        .filter_map(|need| need["id"].as_str())
        .collect();
    let mut merged: Vec<Value> = current
        .as_array()
        .into_iter()
        .flatten()
        .filter(|need| {
            need["id"]
                .as_str()
                .is_none_or(|id| !removed_set.contains(id) && !changed_ids.contains(id))
        })
        .cloned()
        .collect();
    merged.extend(changed.iter().cloned());
    merged.sort_by(|a, b| {
        fn key(v: &Value) -> (&str, &str) {
            (
                v["since"].as_str().unwrap_or_default(),
                v["id"].as_str().unwrap_or_default(),
            )
        }
        key(a).cmp(&key(b))
    });
    Value::Array(merged)
}

fn apply_peer_needs(
    core: &Core,
    host: &str,
    payload: &Value,
    live: bool,
    expected_seq: Option<u64>,
) -> Result<()> {
    crate::needs_human::reconcile(core)?;
    let own = {
        let reader = core.state.reader.lock();
        let theirs = filter_peer_needs(&reader, host, payload);
        if let Some(peer) = core.state.peers.get(host) {
            let mut guard = peer.needs_human.lock();
            if live {
                peer.live_needs_seq
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                *guard = theirs;
                peer.has_needs
                    .store(true, std::sync::atomic::Ordering::Release);
            } else if expected_seq.is_none_or(|seq| {
                peer.live_needs_seq
                    .load(std::sync::atomic::Ordering::Acquire)
                    == seq
            }) {
                *guard = theirs;
                peer.has_needs
                    .store(true, std::sync::atomic::Ordering::Release);
            } else {
                return Ok(());
            }
        }
        reader.listed_needs(None)?
    };
    crate::needs_human::relayed(core);
    core.emit_from(
        host,
        "river-pilot-needs-human",
        merged_needs(core, json!(own)),
    )
}

fn apply_peer_needs_delta(
    core: &Core,
    host: &str,
    changed: &[Value],
    removed: &[String],
    expected_seq: Option<u64>,
) -> Result<()> {
    if changed.is_empty() && removed.is_empty() {
        if let Some(peer) = core.state.peers.get(host) {
            peer.has_needs
                .store(true, std::sync::atomic::Ordering::Release);
        }
        return Ok(());
    }
    crate::needs_human::reconcile(core)?;
    let own = {
        let reader = core.state.reader.lock();
        let theirs = filter_peer_needs(&reader, host, &Value::Array(changed.to_vec()));
        let theirs = theirs.as_array().cloned().unwrap_or_default();
        if let Some(peer) = core.state.peers.get(host) {
            let mut guard = peer.needs_human.lock();
            if expected_seq.is_none_or(|seq| {
                peer.live_needs_seq
                    .load(std::sync::atomic::Ordering::Acquire)
                    == seq
            }) {
                *guard = merge_needs_delta(&guard, &theirs, removed);
                peer.has_needs
                    .store(true, std::sync::atomic::Ordering::Release);
            } else {
                return Ok(());
            }
        }
        reader.listed_needs(None)?
    };
    crate::needs_human::relayed(core);
    core.emit_from(
        host,
        "river-pilot-needs-human",
        merged_needs(core, json!(own)),
    )
}

fn apply_peer_repo_urls(
    core: &Core,
    host: &str,
    payload: &Value,
    live: bool,
    expected_seq: Option<u64>,
) -> Result<()> {
    if let Some(peer) = core.state.peers.get(host) {
        let mut guard = peer.repo_urls.lock();
        if live {
            peer.live_repos_seq
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            *guard = payload.clone();
            peer.has_repos
                .store(true, std::sync::atomic::Ordering::Release);
        } else if expected_seq.is_none_or(|seq| {
            peer.live_repos_seq
                .load(std::sync::atomic::Ordering::Acquire)
                == seq
        }) {
            *guard = payload.clone();
            peer.has_repos
                .store(true, std::sync::atomic::Ordering::Release);
        } else {
            return Ok(());
        }
    }
    crate::repo_urls::to_windows(core)
}

/// Applies one event a linked peer sent, from either kind of session.
pub fn receive(core: &Core, host: &str, event: &str, payload: &Value) -> Result<()> {
    match event {
        "river-pilot-needs-human" => apply_peer_needs(core, host, payload, true, None),
        "river-pilot-repo-urls" => apply_peer_repo_urls(core, host, payload, true, None),
        // A shared daemon opens nothing here: no menu action, and a
        // document only of a thread it owns.
        "river-pilot-file-action" => {
            if is_shared_host(core, host) {
                warn!(%host, "dropping a menu event from a shared host");
                return Ok(());
            }
            core.emit_from(host, event, payload.clone())
        }
        "river-pilot-open-document" => {
            if is_shared_host(core, host)
                && !payload.as_str().is_some_and(|id| {
                    core.state
                        .store
                        .lock()
                        .find_thread(id)
                        .ok()
                        .flatten()
                        .is_some_and(|thread| thread.host == host)
                })
            {
                warn!(%host, "dropping an open-document event from a shared host for a thread it does not own");
                return Ok(());
            }
            core.emit_from(host, event, payload.clone())
        }
        "file-changed" | "river-pilot-changed" => core.emit_from(host, event, payload.clone()),
        crate::session::RESYNC => {
            spawn_sync(core, host);
            Ok(())
        }
        PEER_HEAD => {
            notice(core, host);
            Ok(())
        }
        // Its sign-in changed: it may need signing in again, and what it
        // serves may have changed with it.
        "river-pilot-sign-in" => {
            crate::linked_sign_in::peer_changed(core, host, payload);
            host_models_changed(core, host)
        }
        // Its ChatGPT sign-in or its settings, providers among them, changed.
        "river-pilot-config" => {
            crate::linked_sign_in::settings_changed(core, host);
            host_models_changed(core, host)
        }
        "river-pilot-chatgpt" => host_models_changed(core, host),
        crate::github_cli::EVENT => {
            crate::github_cli::peer_health(core, host, payload, true);
            Ok(())
        }
        // A peer's phones status and Needs-you notices belong to that host alone.
        "river-pilot-phones" | "river-pilot-notices" => Ok(()),
        crate::artifact_shares::EVENT => {
            if is_shared_host(core, host) {
                return Ok(());
            }
            // Stamp the authoritative sender host so a peer cannot spoof another host's event.
            let mut clean = json!({ "host": host });
            if let Some(tid) = payload["threadId"].as_str().filter(|s| !s.is_empty()) {
                clean["threadId"] = json!(tid);
            }
            if let Some(sid) = payload["shareId"].as_str().filter(|s| !s.is_empty()) {
                clean["shareId"] = json!(sid);
            }
            if let Some(pid) = payload["providerId"].as_str().filter(|s| !s.is_empty()) {
                clean["providerId"] = json!(pid);
            }
            core.emit_from(host, event, clean)
        }
        _ => {
            for effective in resolve_live_event(core, host, event, payload.clone()) {
                replica::apply(core, host, event, &effective)?;
            }
            Ok(())
        }
    }
}

/// The event a window hears when what a linked host serves may have changed
/// (`HOST_MODELS_CHANGED`): its sign-ins or settings did. A window offering
/// that host's models, or checking one of its threads' models, asks it
/// again (`link::HOST_MODELS`). It names the host alone, never what changed.
pub const HOST_MODELS_CHANGED: &str = "river-pilot-host-models";

fn host_models_changed(core: &Core, host: &str) -> Result<()> {
    core.emit_from(host, HOST_MODELS_CHANGED, json!({"host": host}))
}

/// Holds `event` for the catch-up when `host` is not synced yet or is
/// fetching the thread it is about; otherwise filters it against `host`'s
/// `snapshot_emit_seq` and per-thread `thread_item_fences`, returning the
/// payloads to apply (empty when held or wholly superseded).
fn resolve_live_event(core: &Core, host: &str, event: &str, payload: Value) -> Vec<Value> {
    let Some(peer) = core.state.peers.get(host) else {
        return vec![payload];
    };
    let mut held = peer.held.lock();
    let fetching = payload["threadId"]
        .as_str()
        .is_some_and(|thread| peer.fetching.lock().contains(thread));
    // A catch-up holds what arrives while it runs, and so does a pass over a
    // caught-up peer's log (`Held::hold`).
    if fetching || held.running() {
        held.push(event, &payload);
        return Vec::new();
    }
    if !peer.synced() {
        held.dropped();
        return Vec::new();
    }
    let snap_fence = {
        let fence = peer
            .snapshot_emit_seq
            .load(std::sync::atomic::Ordering::Acquire);
        (fence > 0).then_some(fence)
    };
    let open_items_covered = peer
        .snapshot_open_items
        .load(std::sync::atomic::Ordering::Acquire);
    let fences = peer.thread_item_fences.lock();
    filter_fenced_events(event, payload, snap_fence, &fences, open_items_covered)
}

/// Applies events that arrived from `host` together, in order, as
/// `receive` applies each: a run of runtime events is written in one
/// transaction (`replica::apply_runtime`). Returns one result per event.
pub fn receive_all(core: &Core, host: &str, events: Vec<(String, Value)>) -> Vec<Result<()>> {
    let mut results = Vec::with_capacity(events.len());
    let mut run: Vec<Value> = Vec::new();
    // Where each result of the pending run goes in `results`.
    let mut slots: Vec<usize> = Vec::new();
    let flush = |run: &mut Vec<Value>, slots: &mut Vec<usize>, results: &mut Vec<Result<()>>| {
        for (slot, result) in
            slots
                .drain(..)
                .zip(replica::apply_runtime(core, host, std::mem::take(run)))
        {
            if results[slot].is_ok() {
                results[slot] = result;
            }
        }
    };
    for (event, payload) in events {
        if event == "river-pilot-event" {
            let slot = results.len();
            results.push(Ok(()));
            for effective in resolve_live_event(core, host, &event, payload) {
                slots.push(slot);
                run.push(effective);
            }
            continue;
        }
        flush(&mut run, &mut slots, &mut results);
        results.push(receive(core, host, &event, &payload));
    }
    flush(&mut run, &mut slots, &mut results);
    results
}

/// Settles every row queued for shared daemon `host`, which takes none: a
/// peer event's sender is told it was rejected (`Store::settle_shared`),
/// and any other row is dropped. Answers how many were settled.
fn settle_shared_outbox(core: &Core, host: &str) -> Result<usize> {
    let name = host_name(core, host);
    let pending = core.state.store.lock().peer_outbox_pending(host)?;
    let mut settled = 0;
    for (id, body) in pending {
        if body["op"] == "post_peer" {
            let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
            let recipient = text(&body["recipient"]);
            let from = text(&body["event"]["from"]);
            let dropped = text(&body["event"]["id"]);
            let notice = core
                .state
                .store
                .lock()
                .settle_shared(&id, &recipient, &from, &dropped, &name)?;
            let Some(notice) = notice else {
                continue;
            };
            if let Some(notice) = notice {
                crate::delegation::emit_peers(core, &from, std::slice::from_ref(&notice));
                if let Err(error) = core.state.agent.wake_peer(core, &from) {
                    debug!(%recipient, %from, error = %format!("{error:#}"), "waking a sender whose peer event to a shared daemon was settled");
                }
            }
        } else {
            core.state.store.lock().peer_outbox_delete(&id)?;
        }
        settled += 1;
    }
    Ok(settled)
}

fn outbox_required_flags(
    store: &crate::store::Store,
    body: &Value,
) -> Result<std::collections::BTreeSet<String>> {
    let mut flags: std::collections::BTreeSet<String> = body["sourceFlags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    for id in [
        body["event"]["from"].as_str(),
        body["recipient"].as_str(),
        body["subscriber"].as_str(),
    ]
    .into_iter()
    .flatten()
    {
        for flag in crate::delegation::flags_of_row(&store.conn, id)? {
            flags.insert(flag);
        }
    }
    Ok(flags)
}

/// Ships every queued outbox row for `host` and deletes each the owner
/// acknowledged. Rows the owner refuses stay for the next pass.
pub async fn deliver_outbox(core: &Core, host: &str) -> Result<usize> {
    if is_shared_host(core, host) {
        return settle_shared_outbox(core, host);
    }
    let Some(peer) = core.state.peers.get(host) else {
        return Ok(0);
    };
    if !peer.session.connected() {
        return Ok(0);
    }
    let pending = core.state.store.lock().peer_outbox_pending(host)?;
    let mut delivered = 0;
    let mut moving = HashSet::new();
    for (id, mut body) in pending {
        if body["recipient"]
            .as_str()
            .is_some_and(|recipient| moving.contains(recipient))
        {
            continue;
        }
        let required_flags = {
            let store = core.state.store.lock();
            outbox_required_flags(&store, &body)?
        };
        if !required_flags.is_empty() {
            if crate::handoff::require_peer_supports_flags(&peer, &required_flags).is_err() {
                // Withhold private-derived outbox payloads from peers that do not
                // enforce the source/recipient flags; keep the row so unrelated
                // public rows still deliver and a later upgraded connection can take it.
                continue;
            }
            // Carry the unioned `required_flags` into `Request::PeerEvent` so the
            // transport (`Client::unsupported`) also verifies the actual connection
            // selected at write time and across any mid-flight reconnect; `call_line`
            // strips `sourceFlags` when serializing onto the wire.
            body["sourceFlags"] = json!(required_flags);
        }
        let route = (body["op"] == "post_peer").then(|| {
            let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
            (
                text(&body["recipient"]),
                text(&body["event"]["from"]),
                text(&body["event"]["id"]),
            )
        });
        match peer
            .call(Request::PeerEvent {
                id: id.clone(),
                body,
            })
            .await
        {
            Ok(answer) => {
                if answer["deleted"] == true
                    && let Some((recipient, from, dropped)) = &route
                {
                    let settled = core
                        .state
                        .store
                        .lock()
                        .settle_deleted(&id, recipient, from, dropped)?;
                    let Some(notice) = settled else {
                        continue;
                    };
                    if let Some(notice) = notice {
                        crate::delegation::emit_peers(core, from, std::slice::from_ref(&notice));
                        if let Err(error) = core.state.agent.wake_peer(core, from) {
                            debug!(%recipient, %from, error = %format!("{error:#}"), "waking a sender whose recipient was deleted");
                        }
                    }
                } else {
                    core.state.store.lock().peer_outbox_delete(&id)?;
                }
                delivered += 1;
            }
            Err(error) => {
                let text = format!("{error:#}");
                warn!(%host, %id, error = %text, "a peer did not take an outbox event; keeping it");
                if text.contains("cannot enforce thread flag")
                    || text.contains(link::wire::THREAD_FLAGS)
                {
                    continue;
                }
                if text.contains(link::LINK_ERROR) || text.contains(link::REPLAY_UNKNOWN) {
                    break;
                }
                match route {
                    Some((recipient, _, _)) => {
                        // Isolate a recipient-specific refusal (moving, missing,
                        // or rejected thread) so unrelated recipients' events
                        // and watch digests on this host still deliver.
                        moving.insert(recipient);
                    }
                    None => break,
                }
            }
        }
    }
    Ok(delivered)
}

/// Applies one outbox row a peer shipped. The event ids inside are unique
/// in the inbox, so a redelivery adds nothing and is acknowledged again.
pub async fn receive_outbox(core: &Core, id: &str, body: &Value) -> Result<Value> {
    receive_outbox_with_policy(
        core,
        &crate::action::Actor::User,
        &crate::session::CallPolicy::default(),
        id,
        body,
    )
    .await
}

pub(crate) async fn receive_outbox_with_policy(
    core: &Core,
    actor: &crate::action::Actor,
    policy: &crate::session::CallPolicy,
    id: &str,
    body: &Value,
) -> Result<Value> {
    match body["op"].as_str().unwrap_or_default() {
        "post_peer" => {
            let recipient = body["recipient"]
                .as_str()
                .context("post_peer names no recipient")?;
            let event: crate::delegation::PeerEvent =
                serde_json::from_value(body["event"].clone()).context("decoding the peer event")?;
            {
                let mut store = core.state.store.lock();
                let thread = store.thread(recipient)?;
                if !store.owns(&thread) {
                    bail!(
                        "thread {recipient} is not owned here; it lives on {}",
                        thread.host
                    );
                }
                policy.require_thread_flags(actor, &thread.flags)?;
                let sender_flags = crate::delegation::flags_of_row(&store.conn, &event.from)?;
                if !sender_flags.is_empty() {
                    let sender_set: std::collections::BTreeSet<String> =
                        sender_flags.into_iter().collect();
                    policy.require_thread_flags(actor, &sender_set)?;
                }
                if event.kind == crate::delegation::PeerKind::Watch
                    && !event.mandatory
                    && let Some(watch_event) = event.watch_event.or_else(|| {
                        crate::delegation::WatchEvent::from_digest_text(&event.text, &event.from)
                    })
                    && !(watch_event == crate::delegation::WatchEvent::Stalled
                        && store.is_active_request_caller(&event.from, recipient)?)
                    && !if event.text.starts_with("Model gateway") {
                        store.watch_allows_gateway_digest(
                            recipient,
                            &event.from,
                            &event.text,
                            watch_event,
                        )?
                    } else {
                        store.watch_allows_digest(recipient, &event.from, watch_event)?
                    }
                {
                    return Ok(json!({"id": id, "filtered": true}));
                }
                // Commit durably under `FULL` before acknowledging: on `Ok`,
                // the remote sender permanently deletes its outbox row, so a
                // receiver power cut cannot drop an acknowledged peer event.
                match store.with_durable_commit(|store| {
                    store.insert_peer_event(recipient, &event.from.clone(), &event)
                }) {
                    Err(error) if error.is::<crate::store::Deleted>() => {
                        return Ok(json!({"id": id, "deleted": true}));
                    }
                    inserted => inserted?,
                }
            }
            crate::delegation::emit_peers(core, recipient, std::slice::from_ref(&event));
            core.state.agent.wake_peer(core, recipient)?;
            Ok(json!({"id": id, "event": event.id}))
        }
        "warp_orders_ready" => {
            let mut visited: HashSet<String> = body["visited"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            crate::warps::require_mesh_supports_warp_orders(core, &mut visited).await?;
            core.state
                .store
                .lock()
                .with_durable_commit(|store| crate::store::fence_warp_orders_conn(&store.conn))?;
            Ok(json!({"id": id, "ready": true}))
        }
        "watch" => match core
            .state
            .store
            .lock()
            .with_durable_commit(|store| store.mirrored_watch(body))
        {
            Err(error) if error.is::<crate::store::Deleted>() => {
                Ok(json!({"id": id, "deleted": true}))
            }
            mirrored => mirrored.map(|()| json!({"id": id})),
        },
        other => bail!("unknown peer outbox operation {other:?}"),
    }
}

/// Runs `action` on every linked host as well and folds each answer's
/// counts into `totals`; a host that is away or refuses is one failure
/// line, never a count. For the actions with no thread of their own
/// (Stop All, Resume All), which every daemon applies to the threads it
/// owns.
pub async fn fan_out(core: &Core, action: &crate::action::Action, totals: &mut Value) {
    let unlinked: Vec<String> = {
        let store = core.state.store.lock();
        let own = store.host.clone();
        let linked: std::collections::HashSet<String> = core
            .state
            .peers
            .all()
            .into_iter()
            .map(|peer| peer.host.clone())
            .collect();
        let mut hosts: Vec<String> = store
            .threads()
            .unwrap_or_default()
            .into_iter()
            .filter(|thread| thread.host != own && !linked.contains(&thread.host))
            .map(|thread| thread.host)
            .collect();
        hosts.sort();
        hosts.dedup();
        hosts
    };
    if let Some(mine) = totals["failures"].as_array_mut() {
        for host in unlinked {
            mine.push(json!(format!(
                "{host}: not linked; its threads were not reached"
            )));
        }
    }
    let peers = core.state.peers.all();
    let answers = futures_util::future::join_all(peers.iter().map(|peer| async move {
        if peer.session.connected() {
            peer.call(Request::Act {
                action: action.clone(),
            })
            .await
        } else {
            Err(anyhow::anyhow!(
                "{}{} is offline",
                link::LINK_ERROR,
                peer.name
            ))
        }
    }))
    .await;
    for (peer, answer) in peers.iter().zip(answers) {
        match answer {
            Ok(answer) => {
                for key in ["stopped", "paused", "resumed"] {
                    if let Some(count) = answer[key].as_u64() {
                        let total = totals[key].as_u64().unwrap_or(0) + count;
                        totals[key] = json!(total);
                    }
                }
                if let Some(failures) = answer["failures"].as_array()
                    && let Some(mine) = totals["failures"].as_array_mut()
                {
                    mine.extend(failures.iter().cloned());
                }
            }
            Err(error) => {
                if let Some(mine) = totals["failures"].as_array_mut() {
                    mine.push(json!(format!("{}: {error:#}", peer.name)));
                }
            }
        }
    }
}

/// Wakes the outbox deliverer: something was queued for a peer.
pub fn outbox_changed(core: &Core) {
    core.state.peers.outbox.notify_one();
}

/// Runs the outbox deliverer for the life of the daemon: every queued row
/// goes to its host as soon as that host's link is up.
pub fn start(core: &Core) {
    let core = core.clone();
    core.runtime().clone().spawn(async move {
        loop {
            let wait = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                core.state.peers.outbox.notified(),
            );
            let _ = wait.await;
            // A shared daemon away has its queued rows settled too.
            let mut hosts: BTreeSet<String> = core
                .state
                .peers
                .all()
                .into_iter()
                .map(|peer| peer.host.clone())
                .collect();
            hosts.extend(shared_hosts(&core));
            futures_util::future::join_all(hosts.into_iter().map(|host| {
                let core = core.clone();
                async move {
                    if let Err(error) = deliver_outbox(&core, &host).await {
                        warn!(%host, error = %format!("{error:#}"), "delivering the peer outbox");
                    }
                }
            }))
            .await;
        }
    });
}

/// Tells the interface what every link looks like now.
pub fn emit_hosts(core: &Core) {
    let _emitting = core.state.peers.hosts_emitting.lock();
    let hosts = core.state.peers.summary();
    let _ = core.emit("river-pilot-hosts", json!({"hosts": hosts}));
}

/// Starts a catch-up for `host` once its backoff has passed. Live events
/// are held from this call on, not from when the task runs, so a frame
/// read right after the resync cannot slip past the cursor. Catch-ups for
/// one peer run one at a time.
pub fn spawn_sync(core: &Core, host: &str) {
    if let Some(peer) = core.state.peers.get(host) {
        start_sync(core, peer);
    }
}

/// The peer linked as `host` while `session` is still its session: a
/// connection a newer session replaced finds none.
pub fn serving(core: &Core, host: &str, session: &Arc<dyn Session>) -> Option<Arc<Peer>> {
    core.state
        .peers
        .get(host)
        .filter(|peer| Arc::ptr_eq(&peer.session, session))
}

/// A new control connection of `peer`'s session carries calls. The backoff
/// earned on the connections before it is dropped, so a catch-up starts at
/// once: with `data_open`, unless the replicas are current, since a
/// catch-up that found the peer offline failed and no later event starts
/// another while the data connection stays open. The caller names the peer
/// whose session the connection belongs to, so a connection a newer session
/// replaced cannot drop that session's backoff.
pub fn control_opened(core: &Core, peer: Arc<Peer>, data_open: bool) {
    peer.retry.lock().reset();
    let seq = peer.begin_selection();
    crate::next_message::sync_prefetch_to_peer(core, Arc::clone(&peer));
    // Drop `view` before taking `store`: `badge::apply_viewing` locks `store` then `view`.
    let selected = core.state.view.lock().selected.clone();
    if tails(core, &peer)
        && let Some(id) = selected
        && core
            .state
            .store
            .lock()
            .replicas
            .lock()
            .get(&id)
            .map(String::as_str)
            == Some(peer.host.as_str())
    {
        confirm_selection(core, &peer, id, seq);
    }
    if data_open && !peer.synced() {
        start_sync(core, peer);
    }
}

fn start_sync(core: &Core, peer: Arc<Peer>) {
    let generation = {
        let mut held = peer.held.lock();
        held.clear();
        peer.thread_item_fences.lock().clear();
        peer.mark_disconnected();
        peer.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1
    };
    let core = core.clone();
    core.runtime().clone().spawn(async move {
        let queued = tokio::time::Instant::now();
        let left = peer.retry.lock().left();
        if !left.is_zero() {
            tokio::time::sleep(left).await;
        }
        let backed_off = queued.elapsed();
        let one_at_a_time = peer.syncing.lock().await;
        if !listed(&core, &peer) {
            return;
        }
        let dropped = {
            let mut held = peer.held.lock();
            if peer.generation.load(std::sync::atomic::Ordering::Relaxed) != generation {
                return;
            }
            // what arrived during the backoff is older than the snapshot about to be asked for
            held.begin()
        };
        info!(
            host = %peer.host,
            generation,
            backoff_wait_ms = backed_off.as_millis(),
            lock_wait_ms = (queued.elapsed() - backed_off).as_millis(),
            dropped_while_idle = dropped,
            "peer sync started"
        );
        let running = Running {
            peer: &peer,
            _syncing: one_at_a_time,
        };
        let caught_up = match tails(&core, &peer) {
            true => tail_sync(&core, &peer, generation).await,
            false => sync(&core, &peer, generation).await,
        };
        match caught_up {
            Ok(()) => crate::peer_rows::pull(&core, &peer),
            Err(error) => {
                warn!(host = %peer.host, error = %format!("{error:#}"), "syncing a peer's threads; trying again from a fresh snapshot");
                // The next catch-up starts from a fresh snapshot: what this
                // one held is of no use to it, and nothing is held until it
                // begins, which waits for the control link to be back.
                running.end();
                retry_sync(&core, &peer);
            }
        }
        drop(running);
    });
}

/// The catch-up `start_sync` began for a peer, holding the peer's
/// `syncing`. However it ends (it applied what it held, failed, or
/// unwound), what it still holds is dropped and nothing more is held until
/// the next one begins. `syncing` is let go only after that, when the
/// guard's fields drop, so the next catch-up cannot have begun yet.
struct Running<'a> {
    peer: &'a Arc<Peer>,
    _syncing: tokio::sync::MutexGuard<'a, ()>,
}

impl Running<'_> {
    /// Drops what the catch-up holds, if it still holds anything.
    fn end(&self) {
        let mut held = self.peer.held.lock();
        if held.running() {
            held.clear();
        }
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.end();
    }
}

/// `peer` is still the one listed under its host. A peer that reconnected
/// was replaced, and the replacement runs its own catch-ups.
fn listed(core: &Core, peer: &Arc<Peer>) -> bool {
    core.state
        .peers
        .get(&peer.host)
        .is_some_and(|listed| Arc::ptr_eq(&listed, peer))
}

/// Starts `peer`'s catch-up again after one ended incomplete: it failed,
/// or a newer resync superseded it. Both share the peer's one `Backoff`,
/// so neither can start snapshots back to back. Called with `syncing` held, so no queued
/// catch-up starts before the backoff is set.
pub fn retry_sync(core: &Core, peer: &Arc<Peer>) {
    if !listed(core, peer) {
        return;
    }
    let delay = peer.retry.lock().back_off();
    info!(host = %peer.host, delay_ms = delay.as_millis(), "peer sync backs off");
    if peer.session.connected() {
        start_sync(core, peer.clone());
    }
}

/// The length of `value` serialized, counted without building the string.
pub(crate) fn json_bytes(value: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

/// Writes a snapshot `host` sent, whole or since a cursor, and returns it
/// with the threads whose items still need `items_since`.
async fn apply_snapshot(
    core: &Core,
    host: &str,
    snapshot: Value,
    started: std::time::Instant,
    pre_existing: Option<HashSet<String>>,
    flags_digest: &str,
) -> Result<(Value, Vec<(String, replica::CatchUp)>)> {
    info!(
        %host,
        partial = snapshot["partial"] == true,
        bytes = json_bytes(&snapshot),
        ms = started.elapsed().as_millis(),
        "peer snapshot received"
    );
    let applying = std::time::Instant::now();
    let (catch_up, snapshot) = {
        let (core, host) = (core.clone(), host.to_owned());
        let flags = flags_digest.to_owned();
        tokio::task::spawn_blocking(move || {
            replica::apply_snapshot_known(
                &core,
                &host,
                &snapshot,
                pre_existing.as_ref(),
                Some(&flags),
            )
            .map(|catch_up| (catch_up, snapshot))
        })
        .await
        .context("joining the snapshot apply")??
    };
    info!(
        %host,
        threads = snapshot["threads"].as_array().map_or(0, Vec::len),
        catch_ups = catch_up.len(),
        full = catch_up.iter().filter(|(_, catch_up)| catch_up.full()).count(),
        ms = applying.elapsed().as_millis(),
        "peer snapshot applied"
    );
    Ok((snapshot, catch_up))
}

/// Max concurrent `ItemsSince` fetches per peer during `sync()` so 100+ active
/// remote threads do not stall on serial round-trips.
const SYNC_FETCH_CONCURRENCY: usize = 8;

/// Whether `item` is one of the four open control/tool item kinds reconciled
/// from `Snapshot["items"]` / `SnapshotSince["openItems"]`.
fn is_open_item(item: &Value) -> bool {
    let kind = item["kind"].as_str().unwrap_or_default();
    let state = item["state"].as_str().unwrap_or_default();
    (kind == "system" && state != "resolved")
        || (kind == "approval" && state == "pending")
        || (kind == "question" && state == "pending")
        || (kind == "tool" && matches!(state, "pending" | "running"))
}

/// Filters a `"river-pilot-event"` against `snap_fence` (which covers thread
/// metadata/queue/inbox/requests/warps/needs and open items when
/// `open_items_covered` is true, never completed `items`) and per-thread
/// `thread_fences` (which cover all item changes for that thread).
///
/// Returns zero payloads when the event is wholly superseded, one payload to
/// apply as-is (or a retry stripped to its `discarded` item deletions when
/// `snap_fence` covers thread state for an unfenced thread), or expanded
/// `"item"` payloads when a fenced non-compaction event carries settled `items`
/// for an unfenced thread so snapshot thread state is never clobbered.
fn filter_fenced_events(
    event: &str,
    payload: Value,
    snap_fence: Option<u64>,
    thread_fences: &HashMap<String, u64>,
    open_items_covered: bool,
) -> Vec<Value> {
    if event != "river-pilot-event" {
        return vec![payload];
    }
    let Some(ev_seq) = payload["emitSeq"].as_u64() else {
        return vec![payload];
    };
    let tid = payload["threadId"].as_str();
    let item_covered = tid.is_some_and(|t| thread_fences.get(t).is_some_and(|&f| ev_seq <= f));
    let snap_covered = snap_fence.is_some_and(|f| ev_seq <= f);
    match payload["kind"].as_str() {
        Some("item") => {
            if item_covered
                || (snap_covered && open_items_covered && is_open_item(&payload["item"]))
            {
                Vec::new()
            } else {
                vec![payload]
            }
        }
        Some("reply" | "notification") => {
            if item_covered {
                Vec::new()
            } else {
                vec![payload]
            }
        }
        Some("retry") => {
            if !snap_covered {
                vec![payload]
            } else if item_covered {
                Vec::new()
            } else if payload["discarded"]
                .as_array()
                .is_some_and(|ids| !ids.is_empty())
            {
                let mut stripped = payload;
                if let Some(obj) = stripped.as_object_mut() {
                    obj.remove("retry");
                }
                vec![stripped]
            } else {
                Vec::new()
            }
        }
        Some("compaction") => {
            if snap_covered {
                Vec::new()
            } else {
                vec![payload]
            }
        }
        _ => {
            if !snap_covered {
                vec![payload]
            } else if !item_covered
                && let Some(items) = payload["items"]
                    .as_array()
                    .filter(|items| !items.is_empty())
                && let Some(t) = tid
            {
                items
                    .iter()
                    .filter(|item| !open_items_covered || !is_open_item(item))
                    .map(|item| json!({"kind": "item", "threadId": t, "item": item}))
                    .collect()
            } else {
                Vec::new()
            }
        }
    }
}

/// Brings this daemon's replicas of `host` current: its snapshot, then
/// the items each active thread is missing. The app hears one resync at
/// the end, not one per thread: a first sync of a thousand threads must
/// not reload it a thousand times.
pub(crate) async fn sync(core: &Core, peer: &Arc<Peer>, generation: u64) -> Result<()> {
    use futures_util::stream::{self, StreamExt};

    let host = peer.host.as_str();
    let started = std::time::Instant::now();
    let superseded = || {
        !listed(core, peer)
            || peer.generation.load(std::sync::atomic::Ordering::Relaxed) != generation
    };
    let flags_digest = flag_capability_digest(peer);
    let through = reads_through(core);
    let (cursor, refresh) = {
        let store = core.state.store.lock();
        if through {
            store.replica_read_through(host)?;
        } else {
            store.replica_copied(host)?;
        }
        (store.peer_cursor(host)?, store.unconfirmed(host)?)
    };
    let mut since_call_seqs: Option<(u64, u64)> = None;
    let since = match cursor {
        Some((generation, after, stored_flags))
            if peer.runs(link::SNAPSHOT_SINCE)
                && refresh.len() <= crate::session::SINCE_REFRESH
                && stored_flags.as_deref() == Some(&flags_digest) =>
        {
            let (need_digests, repos_digest) = if peer.runs(link::wire::SYNC_DIGESTS) {
                let (nseq, nd) = peer.snapshot_need_digests();
                let (rseq, rd) = peer.snapshot_repos_digest();
                since_call_seqs = Some((nseq, rseq));
                (nd, rd)
            } else {
                (None, None)
            };
            let reply = peer
                .call(Request::SnapshotSince {
                    generation,
                    after,
                    refresh,
                    need_digests,
                    repos_digest,
                })
                .await?;
            (reply["rebase"] != true).then_some(reply)
        }
        Some((_, _, stored_flags)) if stored_flags.as_deref() != Some(&flags_digest) => {
            info!(
                %host,
                "peer flag capabilities changed since snapshot cursor; taking a full snapshot"
            );
            None
        }
        _ => None,
    };
    let mut applied = match since {
        Some(reply) => Some(apply_snapshot(core, host, reply, started, None, &flags_digest).await?),
        None => None,
    };
    if applied.is_some() && core.state.store.lock().peer_cursor(host)?.is_none() {
        warn!(%host, "the copies held of the peer's threads are not the threads it has; taking a whole snapshot");
        applied = None;
    }
    let (snapshot, catch_up) = match applied {
        Some(applied) => applied,
        None => {
            // The copies held before the snapshot is asked for: a copy made
            // while it is under way is no thread the snapshot left out.
            let pre_existing: HashSet<String> = core
                .state
                .store
                .lock()
                .replicas_of(host)?
                .into_iter()
                .map(|thread| thread.id)
                .collect();
            let snapshot = peer.call(Request::Snapshot).await?;
            apply_snapshot(
                core,
                host,
                snapshot,
                started,
                Some(pre_existing),
                &flags_digest,
            )
            .await?
        }
    };
    if superseded() {
        peer.held.lock().clear();
        info!(%host, "a newer resync superseded this catch-up");
        retry_sync(core, peer);
        return Ok(());
    }
    let catch_up = if through { Vec::new() } else { catch_up };
    let snap_fence = snapshot["emitSeq"].as_u64();
    let needs_delta_removed: Vec<String> = snapshot["needsRemoved"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let snap_needs_delta = snapshot["needsDelta"] == true;
    let snap_repos_unchanged = snapshot["reposUnchanged"] == true;
    {
        let theirs = filter_peer_needs(&core.state.store.lock(), host, &snapshot["needsHuman"]);
        let mut guard = peer.needs_human.lock();
        if snap_needs_delta {
            if since_call_seqs.is_none_or(|(seq, _)| {
                peer.live_needs_seq
                    .load(std::sync::atomic::Ordering::Acquire)
                    == seq
            }) {
                let changed = theirs.as_array().cloned().unwrap_or_default();
                *guard = merge_needs_delta(&guard, &changed, &needs_delta_removed);
                peer.has_needs
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        } else {
            *guard = theirs;
            peer.has_needs
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
    if snap_repos_unchanged {
        peer.has_repos
            .store(true, std::sync::atomic::Ordering::Release);
    } else {
        *peer.repo_urls.lock() = snapshot["repoUrls"].clone();
        peer.has_repos
            .store(true, std::sync::atomic::Ordering::Release);
    }
    let threads = catch_up.len();
    let mut items = 0usize;
    let mut thread_fences: HashMap<String, u64> = HashMap::new();
    let open_items_covered = if snapshot["partial"] == true {
        snapshot["openItems"].is_array()
    } else {
        snapshot["items"].is_array()
    };
    // Non-retired replicas skipped by a partial `SnapshotSince` with
    // `itemChangedThreads` had zero `items` log changes through `snap_fence`
    // and already hold complete items, so their items are covered at `snap_fence`.
    if snapshot["partial"] == true
        && snapshot["itemChangedThreads"].is_array()
        && let Some(sf) = snap_fence
    {
        let catch_up_ids: HashSet<&str> = catch_up.iter().map(|(id, _)| id.as_str()).collect();
        let store = core.state.store.lock();
        for thread in store.replicas_of(host)? {
            if !thread.deleted
                && thread.placement != crate::model::Placement::Retired
                && !catch_up_ids.contains(thread.id.as_str())
                && store.replica_complete(&thread.id)?
            {
                thread_fences.insert(thread.id, sf);
            }
        }
    }
    // Semaphore barrier ensuring any already-launched `spawn_blocking` apply
    // finishes before `sync()` returns on supersede or error and releases
    // `peer.syncing`.
    let apply_barrier = Arc::new(tokio::sync::Semaphore::new(SYNC_FETCH_CONCURRENCY));
    let mut fetches = stream::iter(catch_up.into_iter().map(|(thread_id, catch_up)| {
        let core = core.clone();
        let peer = peer.clone();
        let host = host.to_owned();
        let barrier = apply_barrier.clone();
        async move {
            if !listed(&core, &peer)
                || peer.generation.load(std::sync::atomic::Ordering::Relaxed) != generation
            {
                return Ok::<_, anyhow::Error>(None);
            }
            let fetching = std::time::Instant::now();
            let fetched = replica::fetch_items(&core, &peer, &thread_id, &catch_up).await?;
            let Some(fetched) = fetched else {
                return Ok(None);
            };
            if !listed(&core, &peer)
                || peer.generation.load(std::sync::atomic::Ordering::Relaxed) != generation
            {
                return Ok(None);
            }
            let item_fence = fetched
                .covers_all_changes()
                .then(|| fetched.answer["emitSeq"].as_u64())
                .flatten();
            let full = catch_up.full();
            let bytes = fetched.bytes;
            let permit = barrier
                .acquire_owned()
                .await
                .context("acquiring catch-up apply permit")?;
            let apply_core = core.clone();
            let apply_peer = peer.clone();
            let apply_host = host.clone();
            let apply_tid = thread_id.clone();
            let applied = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                if !listed(&apply_core, &apply_peer)
                    || apply_peer
                        .generation
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != generation
                {
                    return Ok::<_, anyhow::Error>(None);
                }
                let applied =
                    replica::apply_fetched(&apply_core, &apply_host, &fetched, &catch_up)?;
                {
                    let store = apply_core.state.store.lock();
                    if !listed(&apply_core, &apply_peer)
                        || apply_peer
                            .generation
                            .load(std::sync::atomic::Ordering::Relaxed)
                            != generation
                    {
                        return Ok(None);
                    }
                    store.replica_mark_complete(&apply_tid)?;
                }
                Ok(Some(applied))
            })
            .await
            .context("joining peer catch-up thread apply")??;
            let Some(applied) = applied else {
                return Ok(None);
            };
            if full || fetching.elapsed() >= SLOW_CATCH_UP {
                info!(
                    %host,
                    thread = %thread_id,
                    full,
                    items = applied,
                    bytes,
                    ms = fetching.elapsed().as_millis(),
                    "peer catch-up thread"
                );
            }
            Ok(Some((thread_id, applied, item_fence)))
        }
    }))
    .buffer_unordered(SYNC_FETCH_CONCURRENCY);

    while let Some(result) = fetches.next().await {
        if superseded() {
            drop(fetches);
            let _ = apply_barrier
                .acquire_many(SYNC_FETCH_CONCURRENCY as u32)
                .await;
            peer.held.lock().clear();
            info!(%host, "a newer resync superseded this catch-up");
            retry_sync(core, peer);
            return Ok(());
        }
        match result {
            Ok(Some((thread_id, applied, item_fence))) => {
                items += applied;
                if let Some(fence) = item_fence {
                    thread_fences.insert(thread_id, fence);
                }
            }
            Ok(None) => {}
            Err(error) => {
                drop(fetches);
                let _ = apply_barrier
                    .acquire_many(SYNC_FETCH_CONCURRENCY as u32)
                    .await;
                return Err(error);
            }
        }
    }

    // Drain bulk held events off `peer.held.lock()` for a bounded number of
    // passes so sustained 100+-thread traffic cannot livelock the handoff, then
    // atomically apply the final small tail and flip `synced = true` under
    // `peer.held.lock()` on the blocking pool.
    const MAX_OFF_LOCK_PASSES: usize = 8;
    const TAIL_LIMIT: usize = 32;
    let mut flipped = false;
    for _ in 0..MAX_OFF_LOCK_PASSES {
        let batch: Vec<(String, Value)> = {
            let mut held = peer.held.lock();
            if superseded() {
                held.clear();
                drop(held);
                info!(%host, "a newer resync superseded this catch-up");
                retry_sync(core, peer);
                return Ok(());
            }
            if held.is_empty() {
                held.clear();
                *peer.thread_item_fences.lock() = std::mem::take(&mut thread_fences);
                peer.snapshot_open_items
                    .store(open_items_covered, std::sync::atomic::Ordering::Release);
                peer.snapshot_emit_seq.store(
                    snap_fence.unwrap_or(0),
                    std::sync::atomic::Ordering::Release,
                );
                peer.synced
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                peer.mark_synced_clocks();
                peer.retry.lock().reset();
                flipped = true;
                break;
            }
            if held.events.len() <= TAIL_LIMIT {
                break;
            }
            held.drain().collect()
        };
        let filtered: Vec<(String, Value)> = batch
            .into_iter()
            .flat_map(|(event, payload)| {
                filter_fenced_events(
                    &event,
                    payload,
                    snap_fence,
                    &thread_fences,
                    open_items_covered,
                )
                .into_iter()
                .map(move |effective| (event.clone(), effective))
            })
            .collect();
        if !filtered.is_empty() {
            let apply_core = core.clone();
            let apply_host = host.to_owned();
            let results = tokio::task::spawn_blocking(move || {
                replica::apply_all(&apply_core, &apply_host, filtered)
            })
            .await
            .context("joining held events apply")?;
            for (event, result) in results {
                if let Err(error) = result {
                    warn!(%host, event, error = %format!("{error:#}"), "applying an event held during the catch-up");
                }
            }
        }
    }
    if !flipped {
        let apply_core = core.clone();
        let apply_peer = peer.clone();
        let apply_host = host.to_owned();
        let tail_superseded = tokio::task::spawn_blocking(move || {
            let mut held = apply_peer.held.lock();
            if !listed(&apply_core, &apply_peer)
                || apply_peer
                    .generation
                    .load(std::sync::atomic::Ordering::Relaxed)
                    != generation
            {
                held.clear();
                return true;
            }
            let filtered: Vec<(String, Value)> = held
                .drain()
                .flat_map(|(event, payload)| {
                    filter_fenced_events(
                        &event,
                        payload,
                        snap_fence,
                        &thread_fences,
                        open_items_covered,
                    )
                    .into_iter()
                    .map(move |effective| (event.clone(), effective))
                })
                .collect();
            for (event, result) in replica::apply_all(&apply_core, &apply_host, filtered) {
                if let Err(error) = result {
                    warn!(host = %apply_host, event, error = %format!("{error:#}"), "applying an event held during the catch-up");
                }
            }
            held.clear();
            *apply_peer.thread_item_fences.lock() = thread_fences;
            apply_peer.snapshot_open_items.store(
                open_items_covered,
                std::sync::atomic::Ordering::Release,
            );
            apply_peer.snapshot_emit_seq.store(
                snap_fence.unwrap_or(0),
                std::sync::atomic::Ordering::Release,
            );
            apply_peer
                .synced
                .store(true, std::sync::atomic::Ordering::Relaxed);
            apply_peer.mark_synced_clocks();
            apply_peer.retry.lock().reset();
            false
        })
        .await
        .context("joining final held events tail")?;
        if tail_superseded {
            info!(%host, "a newer resync superseded this catch-up");
            retry_sync(core, peer);
            return Ok(());
        }
    }
    clear_link_catching_up(core, peer);
    if !peer.is_shared() && core.state.store.lock().resend_watches(host)? {
        outbox_changed(core);
    }
    core.state.peers.outbox.notify_one();
    if items > 0 {
        core.emit_from(host, crate::session::RESYNC, Value::Null)?;
    }
    let warps = core.state.store.lock().warps()?;
    core.emit_from(host, "river-pilot-warps", json!(warps))?;
    core.emit_from(host, "river-pilot-peer-synced", json!({"host": host}))?;
    if snap_needs_delta {
        let changed = snapshot["needsHuman"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        apply_peer_needs_delta(
            core,
            host,
            &changed,
            &needs_delta_removed,
            since_call_seqs.map(|(n, _)| n),
        )?;
    } else {
        receive(
            core,
            host,
            "river-pilot-needs-human",
            &snapshot["needsHuman"],
        )?;
    }
    if !snap_repos_unchanged {
        receive(core, host, "river-pilot-repo-urls", &snapshot["repoUrls"])?;
    }
    emit_hosts(core);
    crate::linked_sign_in::linked(core, peer);
    info!(%host, threads, items, ms = started.elapsed().as_millis(), "peer synced");
    if let Some(woke) = peer.session.woke() {
        info!(%host, ms = woke.as_millis(), "woke→synced");
    }
    Ok(())
}

/// The notice a daemon sends a hub that tails its log (`link::wire::PEER_TAIL`)
/// whenever the rows the hub follows change: `{generation, head}`, as
/// `sync::Announcer` reads them.
pub const PEER_HEAD: &str = "river-pilot-peer-head";

/// The event a hub sends attached windows when `PEER_TAIL` defers one or
/// more replicated threads' transcripts to their next incremental read:
/// `{"host": "<owner>", "threads": ["<threadId>", ...], "inherited": [...]}`.
/// `inherited` names the forks among them whose parent's history was edited or
/// is no longer theirs to show, which a window drops at once; the window tail
/// sends those (`link::tail::StaleForks`), so here it is empty.
pub const TRANSCRIPT_STALE: &str = "river-pilot-transcript-stale";

pub(crate) fn emit_transcript_stale(core: &Core, host: &str, threads: &[String]) {
    if threads.is_empty() {
        return;
    }
    if let Err(error) = core.emit_from(
        host,
        TRANSCRIPT_STALE,
        json!({"host": host, "threads": threads, "inherited": []}),
    ) {
        warn!(%host, error = %format!("{error:#}"), "emitting stale transcript notice");
    }
}

fn clear_link_catching_up(core: &Core, peer: &Peer) {
    if let Some(client) = core.state.peers.client(&peer.name) {
        client.sync_progress(None);
    }
}

/// The bytes a hub asks for in one reply of `sync::replica`.
const TAIL_PAGE: usize = 60 * 1024;
/// The bytes a hub asks for in one boot page of `sync::replica`.
const BOOT_PAGE: usize = 256 * 1024;
/// The most calls one pass makes before it stops; the next notice goes on.
const TAIL_CALLS: usize = 4096;
/// The most copies written by something other than the owner's log that a
/// catch-up asks for again by id; past it, it takes every thread again.
const TAIL_REFRESH: usize = 256;

/// Whether this daemon keeps its copies of `peer`'s threads current from
/// the peer's log (`link::wire::PEER_TAIL`): both run it, this daemon
/// dialed the link, so the peer filters what it broadcasts here, and
/// neither end is a shared daemon, whose links keep the snapshots.
pub fn tails(core: &Core, peer: &Peer) -> bool {
    peer.runs(link::wire::PEER_TAIL)
        && peer.session.silent_for().is_none()
        && !peer.is_shared()
        && !core.state.peers.is_shared()
}

/// Whether this daemon reads its peers' transcripts through: a page of a
/// peer's thread is asked of the peer (`owner_page`), and the items a
/// peer's runtime events carry go to the windows unwritten
/// (`replica::apply_runtime`), so this store holds no copy of them to keep
/// current. It does unless it was told to copy (`Peers::copies_items`).
pub fn reads_through(core: &Core) -> bool {
    !core.state.peers.copies_items.get()
}

/// The transcript page of `thread_id` before `before`, asked of the peer
/// that owns it when this daemon reads its peers through (`reads_through`);
/// `None` for a thread whose items this store holds. A peer whose link is
/// down or gone is read through if it was when this daemon last caught up
/// with it (`Store::replica_reads_through`); the read then fails, as it
/// does when the peer does not answer, and the window keeps the page it
/// shows.
pub async fn owner_page(
    core: &Core,
    thread_id: &str,
    before: Option<i64>,
) -> Result<Option<Value>> {
    owner_page_with_options(core, thread_id, before, false).await
}

pub(crate) async fn owner_page_with_options(
    core: &Core,
    thread_id: &str,
    before: Option<i64>,
    lean: bool,
) -> Result<Option<Value>> {
    let Owner::Peer(host) = owner(core, thread_id) else {
        return Ok(None);
    };
    let linked = core
        .state
        .peers
        .get(&host)
        .filter(|peer| peer.session.connected());
    let through = match &linked {
        Some(_) => reads_through(core),
        None => core.state.reader.lock().replica_reads_through(&host)?,
    };
    if !through {
        return Ok(None);
    }
    let Some(peer) = linked else {
        bail!("{}{} is offline", link::LINK_ERROR, host_name(core, &host));
    };
    let started = std::time::Instant::now();
    let page = peer
        .call(Request::TranscriptPage {
            thread_id: thread_id.to_owned(),
            before,
            allow_stale: false,
            lean,
        })
        .await?;
    debug!(
        thread_id,
        before,
        host = %peer.host,
        ms = started.elapsed().as_secs_f64() * 1000.0,
        "transcript page read from its owner"
    );
    if page["forkPreview"] != true
        && let Some(newest) = replica::newest_seq(page["items"].as_array().into_iter().flatten())
    {
        peer.passed(thread_id, newest);
    }
    Ok(Some(page))
}

/// `host` said its log moved (`PEER_HEAD`): once its threads are caught
/// up, a pass reads what changed. Notices that come while one runs make
/// one more.
pub fn notice(core: &Core, host: &str) {
    let Some(peer) = core.state.peers.get(host) else {
        return;
    };
    if !tails(core, &peer) {
        return;
    }
    peer.tail_dirty
        .store(true, std::sync::atomic::Ordering::Release);
    refresh(core, &peer);
}

/// Runs the passes `notice` asked for, one task per peer at a time, while
/// the peer's threads are caught up; a catch-up under way reads them.
fn refresh(core: &Core, peer: &Arc<Peer>) {
    use std::sync::atomic::Ordering;
    if !peer.synced() || peer.tail_running.swap(true, Ordering::AcqRel) {
        return;
    }
    let (core, peer) = (core.clone(), peer.clone());
    core.runtime().clone().spawn(async move {
        loop {
            while peer.tail_dirty.swap(false, Ordering::AcqRel) {
                peer.tail_waiting.store(true, Ordering::Release);
                let _one_at_a_time = peer.syncing.lock().await;
                peer.tail_waiting.store(false, Ordering::Release);
                *peer.fetch_slice.lock() = None;
                if !listed(&core, &peer) || !peer.synced() {
                    break;
                }
                // Events that arrive while the pass reads wait for it: one the
                // owner sent before it read, held up behind the reply, says
                // nothing the pass did not write, and must not undo it.
                peer.held.lock().hold();
                match tail_pass(&core, &peer, false).await {
                    Ok(tailed) => {
                        let released = {
                            let (core, peer, fence) = (core.clone(), peer.clone(), tailed.fence);
                            tokio::task::spawn_blocking(move || release_held(&core, &peer, fence))
                                .await
                        };
                        if let Err(error) = released {
                            warn!(host = %peer.host, error = %format!("{error:#}"), "applying the events a log pass held");
                        }
                        // Release `peer.syncing` before notifying windows so an
                        // immediate `transcript_page` read does not contend on it.
                        drop(_one_at_a_time);
                        if tailed.booted {
                            clear_link_catching_up(&core, &peer);
                            if !tailed.stale_threads.is_empty() {
                                let stale: Vec<String> = tailed.stale_threads.into_iter().collect();
                                emit_transcript_stale(&core, &peer.host, &stale);
                            }
                            if let Err(error) =
                                core.emit_from(&peer.host, crate::session::RESYNC, Value::Null)
                            {
                                warn!(host = %peer.host, error = %format!("{error:#}"), "emitting resync after peer log boot");
                            }
                            if let Err(error) = core.emit_from(
                                &peer.host,
                                "river-pilot-peer-synced",
                                json!({"host": &peer.host}),
                            ) {
                                warn!(host = %peer.host, error = %format!("{error:#}"), "emitting peer-synced after peer log boot");
                            }
                        } else {
                            if !tailed.stale_threads.is_empty() {
                                let stale: Vec<String> = tailed.stale_threads.into_iter().collect();
                                emit_transcript_stale(&core, &peer.host, &stale);
                            }
                            if let Some((gap_id, target_seq)) = tailed.shown_gap {
                                schedule_shown_gap_reconcile(&core, &peer, gap_id, target_seq);
                            }
                        }
                        crate::peer_rows::pull(&core, &peer);
                    }
                    // Pages it wrote before it failed may have settled what a held
                    // event would undo, with no fence for them: the held events
                    // go, and a catch-up from the cursor, after the backoff
                    // failures earn, reads what they said.
                    Err(error) => {
                        warn!(host = %peer.host, error = %format!("{error:#}"), "reading a peer's log changes; catching up again");
                        {
                            let mut held = peer.held.lock();
                            held.clear();
                            peer.synced.store(false, Ordering::Relaxed);
                        }
                        retry_sync(&core, &peer);
                        break;
                    }
                }
            }
            peer.tail_running.store(false, Ordering::Release);
            // A notice that came after the last pass checked, while this
            // task still ran, found it running and left the pass to it.
            if !peer.tail_dirty.load(Ordering::Acquire)
                || !peer.synced()
                || peer.tail_running.swap(true, Ordering::AcqRel)
            {
                return;
            }
        }
    });
}

const SHOWN_GAP_RECONCILE: Duration = Duration::from_millis(1500);

fn allows_proactive_stale_reconcile(core: &Core, thread_id: &str) -> bool {
    core.state
        .legacy_stale_windows
        .load(std::sync::atomic::Ordering::Acquire)
        == 0
        && core.state.allow_stale_threads.lock().contains(thread_id)
}

fn schedule_shown_gap_reconcile(core: &Core, peer: &Arc<Peer>, thread_id: String, target_seq: i64) {
    let (core, peer) = (core.clone(), peer.clone());
    core.runtime().clone().spawn(async move {
        tokio::time::sleep(SHOWN_GAP_RECONCILE).await;
        if !listed(&core, &peer)
            || !peer.synced()
            || core.state.view.lock().selected.as_deref() != Some(thread_id.as_str())
        {
            return;
        }
        if reads_through(&core) {
            let legacy_windows = core
                .state
                .legacy_stale_windows
                .load(std::sync::atomic::Ordering::Acquire);
            if legacy_windows == 0 && peer.passed_through(&thread_id) < target_seq {
                emit_transcript_stale(&core, &peer.host, &[thread_id]);
            }
            return;
        }
        if !allows_proactive_stale_reconcile(&core, &thread_id) {
            return;
        }
        let still_behind = {
            let store = core.state.reader.lock();
            match store.replica_complete(&thread_id) {
                Ok(false) => store
                    .conn
                    .query_row(
                        "SELECT coalesce(max(seq), 0) FROM items INDEXED BY items_thread_seq WHERE thread_id=?1",
                        [&thread_id],
                        |r| r.get::<_, i64>(0),
                    )
                    .is_ok_and(|held| held < target_seq),
                _ => false,
            }
        };
        if still_behind {
            drop(replica::start_completion(&core, &peer, &thread_id, true));
        }
    });
}

/// Ends what a steady-state pass held: the event fence moves up to what the
/// pass read (`fence`), and the events held meanwhile are applied unless
/// the pass already wrote what they say, all under the held lock, so no
/// event slips between the two.
pub(crate) fn release_held(core: &Core, peer: &Arc<Peer>, fence: u64) {
    use std::sync::atomic::Ordering;
    let mut held = peer.held.lock();
    if !held.running() {
        return;
    }
    let fence = peer
        .snapshot_emit_seq
        .fetch_max(fence, Ordering::AcqRel)
        .max(fence);
    let thread_fences = peer.thread_item_fences.lock().clone();
    let events: Vec<(String, Value)> = held
        .drain()
        .flat_map(|(event, payload)| {
            filter_fenced_events(
                &event,
                payload,
                (fence > 0).then_some(fence),
                &thread_fences,
                true,
            )
            .into_iter()
            .map(|effective| (event.clone(), effective))
            .collect::<Vec<_>>()
        })
        .collect();
    for (event, result) in replica::apply_all(core, &peer.host, events) {
        if let Err(error) = result {
            warn!(host = %peer.host, event, error = %format!("{error:#}"), "applying an event a log pass held");
        }
    }
    held.clear();
}

/// What one pass over a peer's log changes brought.
#[derive(Default)]
pub(crate) struct Tailed {
    /// Calls made, and the bytes of their replies.
    pub(crate) calls: usize,
    pub(crate) bytes: usize,
    /// Threads whose rows were written, and whose items were deferred.
    pub(crate) threads: usize,
    pub(crate) deferred: usize,
    /// Deferred threads whose cached transcripts attached windows should
    /// refresh (unselected warm threads, split-view panes, unconfirmed
    /// selections, or settled turns).
    pub(crate) stale_threads: std::collections::BTreeSet<String>,
    pub(crate) shown_gap: Option<(String, i64)>,
    /// Whether the pass took every thread from the start.
    pub(crate) booted: bool,
    /// The peer's `emitSeq` before its last read: every event it sent up
    /// to it says nothing the pass did not write.
    pub(crate) fence: u64,
}

/// Brings this daemon's copies of `peer`'s threads up to the peer's log
/// head from the cursor this store keeps (`peer_cursors`), or from every
/// thread when it keeps none the peer still serves. `full` asks for the
/// whole of the small tables, the needs and the repository URLs: the
/// first pass after the link comes up.
pub(crate) async fn tail_pass(core: &Core, peer: &Arc<Peer>, full: bool) -> Result<Tailed> {
    tail_pass_with_options(core, peer, full, false, TAIL_CALLS).await
}

#[cfg(test)]
pub(crate) async fn tail_pass_with_cap(
    core: &Core,
    peer: &Arc<Peer>,
    full: bool,
    max_calls: usize,
) -> Result<Tailed> {
    tail_pass_with_options(core, peer, full, false, max_calls).await
}

async fn tail_pass_with_options(
    core: &Core,
    peer: &Arc<Peer>,
    full: bool,
    check_needs: bool,
    max_calls: usize,
) -> Result<Tailed> {
    let host = peer.host.clone();
    let mut tailed = Tailed::default();
    let mut full = full;
    let mut check_needs = check_needs;
    let mut use_digests = peer.runs(link::wire::SYNC_DIGESTS);
    let flags_digest = flag_capability_digest(peer);
    let mut cursor_advanced = false;
    loop {
        let (cursor, unconfirmed) = {
            let store = core.state.store.lock();
            (store.peer_cursor(&host)?, store.unconfirmed(&host)?)
        };
        // A cursor recorded under a narrower flag-capability negotiation
        // is stale: threads the owner withheld under the old negotiation
        // have log entries before the cursor. Force a boot.
        let cursor = match cursor {
            Some((_, _, stored_flags)) if stored_flags.as_deref() != Some(&flags_digest) => {
                info!(
                    %host,
                    "peer flag capabilities changed; discarding cursor and booting"
                );
                core.state
                    .store
                    .lock()
                    .conn
                    .execute("DELETE FROM peer_cursors WHERE host=?1", [&host])?;
                None
            }
            Some((generation, seq, _)) => Some((generation, seq)),
            None => None,
        };
        // Any unconfirmed copies escalate a brief reconnect back to a full pass
        // so those threads are refreshed from the owner.
        if check_needs && !unconfirmed.is_empty() {
            full = true;
        }
        // Copies something other than the owner's log wrote (an event, a
        // build before this one) are read again at link-up: by id, or, when
        // there are too many to name, with every thread.
        let (cursor, refresh) = match (full, unconfirmed.len() > TAIL_REFRESH) {
            (false, _) => (cursor, Vec::new()),
            (true, false) => (cursor, unconfirmed),
            (true, true) => (None, Vec::new()),
        };
        let Some((generation, after)) = cursor else {
            boot(core, peer, &mut tailed, &flags_digest, max_calls).await?;
            cursor_advanced = true;
            full = false;
            check_needs = false;
            continue;
        };
        let mut extra_ids: Vec<String> = Vec::new();
        let wants_needs = full || check_needs;
        let (call_seqs, need_digests, repos_digest) = if wants_needs && use_digests {
            let (nseq, nd) = peer.snapshot_need_digests();
            let (rseq, rd) = peer.snapshot_repos_digest();
            ((nseq, rseq), nd, rd)
        } else {
            (
                (
                    peer.live_needs_seq
                        .load(std::sync::atomic::Ordering::Acquire),
                    peer.live_repos_seq
                        .load(std::sync::atomic::Ordering::Acquire),
                ),
                None,
                None,
            )
        };
        let mut args = json!({
            "replica": true,
            "generation": generation,
            "after": after,
            "full": full,
            "refresh": refresh,
            "limitBytes": TAIL_PAGE,
            "pagedExtra": true,
            "pagedFlagged": true,
            "inheritedInvalidation": true,
        });
        if check_needs && !full {
            args["checkNeeds"] = json!(true);
        }
        if let Some(digests) = need_digests {
            args["needDigests"] = json!(digests);
        }
        if let Some(digest) = repos_digest {
            args["reposDigest"] = json!(digest);
        }
        let reply = tail_call(core, peer, &mut tailed, max_calls, !cursor_advanced, args).await?;
        if reply["rebase"] == true {
            info!(%host, "the peer no longer serves this cursor; taking its threads again");
            core.state
                .store
                .lock()
                .conn
                .execute("DELETE FROM peer_cursors WHERE host=?1", [&host])?;
            continue;
        }
        // Control and Data connections can transiently hit different daemon
        // builds during an upgrade/rollback: if Control advertised
        // `sync_digests` but the Data peer ignored `checkNeeds` (returning
        // neither needs nor repos reconciliation), retry the same cursor with
        // `full: true` and without digests before applying or advancing it.
        let needs_ack = reply["needs"] == true || reply["needsDelta"] == true;
        let repos_ack =
            reply["reposUnchanged"] == true || reply["repos"] == true || reply["needs"] == true;
        let dissolved_ack = reply["warps"] == true || reply["dissolved"] == true;
        if check_needs && !full && (!needs_ack || !repos_ack || !dissolved_ack) {
            info!(
                %host,
                "data connection did not acknowledge checkNeeds; retrying this pass with full: true"
            );
            full = true;
            check_needs = false;
            use_digests = false;
            continue;
        }
        full = false;
        check_needs = false;
        let mut through = reply["through"]
            .as_i64()
            .context("a replica reply names no cursor")?;
        let generation = reply["generation"]
            .as_str()
            .context("a replica reply names no generation")?
            .to_owned();
        let live_seqs = (reply["needs"] == true
            || reply["needsDelta"] == true
            || reply["repos"] == true
            || reply["reposUnchanged"] == true)
            .then_some(call_seqs);
        apply_tail(core, &host, reply.clone(), &mut tailed, live_seqs).await?;
        if let Some(remaining) = reply["extraRemaining"].as_array() {
            extra_ids = remaining
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        }
        let mut flagged_next = reply["flaggedNext"].as_str().map(str::to_owned);
        let mut rebased_in_extra = false;
        let mut cont_has_more = false;
        while !extra_ids.is_empty() {
            let cont = tail_call(
                core,
                peer,
                &mut tailed,
                max_calls,
                !cursor_advanced,
                json!({
                    "replica": true,
                    "generation": &generation,
                    "after": through,
                    "refresh": &extra_ids,
                    "limitBytes": TAIL_PAGE,
                    "pagedExtra": true,
                    "inheritedInvalidation": true,
                }),
            )
            .await?;
            if cont["rebase"] == true {
                rebased_in_extra = true;
                break;
            }
            if let Some(cont_through) = cont["through"].as_i64() {
                through = cont_through;
            }
            if cont["more"] == true {
                cont_has_more = true;
            }
            apply_tail(core, &host, cont.clone(), &mut tailed, None).await?;
            extra_ids = cont["extraRemaining"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
        }
        while !rebased_in_extra && let Some(flagged_after) = flagged_next.take() {
            let cont = tail_call(
                core,
                peer,
                &mut tailed,
                max_calls,
                !cursor_advanced,
                json!({
                    "replica": true,
                    "generation": &generation,
                    "after": through,
                    "limitBytes": TAIL_PAGE,
                    "pagedExtra": true,
                    "pagedFlagged": true,
                    "flaggedAfter": flagged_after,
                }),
            )
            .await?;
            if cont["rebase"] == true {
                rebased_in_extra = true;
                break;
            }
            if cont["more"] == true {
                cont_has_more = true;
            }
            apply_tail(core, &host, cont.clone(), &mut tailed, None).await?;
            flagged_next = cont["flaggedNext"].as_str().map(str::to_owned);
        }
        if rebased_in_extra {
            info!(%host, "rebase during extra pagination; discarding cursor and booting");
            core.state
                .store
                .lock()
                .conn
                .execute("DELETE FROM peer_cursors WHERE host=?1", [&host])?;
            continue;
        }
        save_cursor(core, &host, &generation, through, &flags_digest)?;
        if through > after {
            cursor_advanced = true;
        }
        if reply["more"] != true && !cont_has_more {
            return Ok(tailed);
        }
    }
}

async fn tail_call(
    core: &Core,
    peer: &Peer,
    tailed: &mut Tailed,
    max_calls: usize,
    clear_cursor_on_cap: bool,
    args: Value,
) -> Result<Value> {
    tailed.calls += 1;
    if tailed.calls > max_calls {
        if clear_cursor_on_cap {
            // Fail safe when the pass hit the cap without advancing the cursor:
            // clear the saved cursor so the next pass starts a clean bounded
            // `boot()` rather than retrying a stalled pass forever. Healthy
            // multi-pass catch-ups that already advanced and saved `through`
            // preserve their cursor so the next pass resumes from it.
            warn!(
                host = %peer.host,
                calls = max_calls,
                "tail pass hit call cap without advancing cursor; clearing peer cursor so the next pass boots cleanly"
            );
            if let Err(error) = core
                .state
                .store
                .lock()
                .conn
                .execute("DELETE FROM peer_cursors WHERE host=?1", [&peer.host])
            {
                warn!(
                    host = %peer.host,
                    ?error,
                    "failed to clear peer cursor after hitting call cap"
                );
            }
        } else {
            warn!(
                host = %peer.host,
                calls = max_calls,
                "tail pass hit call cap after advancing cursor; preserving saved progress for the next pass"
            );
        }
        bail!(
            "a pass over {}'s log made {max_calls} calls and stopped",
            peer.name
        );
    }
    let reply = peer
        .call(Request::Pull {
            call: "sync".to_owned(),
            args,
            bulk: true,
        })
        .await?;
    tailed.bytes += json_bytes(&reply);
    if let Some(fence) = reply["emitSeq"].as_u64() {
        tailed.fence = tailed.fence.max(fence);
    }
    Ok(reply)
}

pub(crate) fn flag_capability_digest(peer: &Peer) -> String {
    let peer_caps = peer.capabilities();
    let peer_flags = crate::link::supported_flags(&peer_caps);
    let own_caps = peer.sent_capabilities.lock().clone();
    let own_flags = crate::link::supported_flags(&own_caps);
    let mut parts: Vec<&str> = peer_flags.iter().map(String::as_str).collect();
    parts.sort();
    let mut own_parts: Vec<&str> = own_flags.iter().map(String::as_str).collect();
    own_parts.sort();
    format!("peer={};hub={}", parts.join(","), own_parts.join(","))
}

fn save_cursor(core: &Core, host: &str, generation: &str, through: i64, flags: &str) -> Result<()> {
    core.state.store.lock().conn.execute(
        "INSERT INTO peer_cursors(host,generation,seq,flags) VALUES(?1,?2,?3,?4)
            ON CONFLICT(host) DO UPDATE SET generation=excluded.generation, seq=excluded.seq, flags=excluded.flags",
        rusqlite::params![host, generation, through, flags],
    )?;
    Ok(())
}

/// Takes every thread of `peer` again, page by page, then drops the copies
/// held from before that the pages no longer list, and keeps the log head
/// the first page was read at as the cursor.
async fn boot(
    core: &Core,
    peer: &Arc<Peer>,
    tailed: &mut Tailed,
    flags_digest: &str,
    max_calls: usize,
) -> Result<()> {
    let host = peer.host.clone();
    tailed.booted = true;
    let before: HashSet<String> = core
        .state
        .store
        .lock()
        .replicas_of(&host)?
        .into_iter()
        .map(|thread| thread.id)
        .collect();
    let (mut next, mut boot_tail, mut through, mut generation) =
        (String::new(), None::<String>, None::<i64>, String::new());
    let mut listed = HashSet::new();
    let mut buffered_tail: Vec<Value> = Vec::new();
    let mut tail_live_seqs: Option<(u64, u64)> = None;
    loop {
        let call_seqs = (
            peer.live_needs_seq
                .load(std::sync::atomic::Ordering::Acquire),
            peer.live_repos_seq
                .load(std::sync::atomic::Ordering::Acquire),
        );
        let mut args = json!({
            "replica": true,
            "boot": next,
            "through": through,
            "generation": generation,
            "limitBytes": BOOT_PAGE,
            "pagedBootTail": true,
        });
        if let Some(ref cursor) = boot_tail {
            args["bootTail"] = json!(cursor);
        }
        // Never delete a pre-existing cursor if a boot hits the call cap: a
        // refresh-triggered boot (`unconfirmed.len() > TAIL_REFRESH`) can enter
        // `boot()` with a valid cursor still stored, and applied boot pages
        // confirm replicas as they go so the next pass can resume incrementally
        // from that cursor instead of restarting boot from scratch.
        let mut reply = tail_call(core, peer, tailed, max_calls, false, args).await?;
        if reply["rebase"] == true {
            bail!(
                "{} started another store while its threads were taken",
                peer.name
            );
        }
        through = reply["through"].as_i64();
        generation = reply["generation"].as_str().unwrap_or_default().to_owned();
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "thread"
                && entry["row"]["thread"].is_object()
                && let Some(id) = entry["key"].as_str()
            {
                listed.insert(id.to_owned());
            }
        }
        let last = reply["next"].as_str().map(str::to_owned);
        let tail_next = reply["bootTailNext"].as_str().map(str::to_owned);
        if reply["bootTailPartial"] == true {
            if tail_live_seqs.is_none() {
                tail_live_seqs = Some(call_seqs);
            }
            // Buffer partial tail entries until the final boot page arrives so
            // whole-set replacement in `apply_tail` runs once atomically.
            if let Some(entries) = reply["entries"].as_array_mut() {
                let mut rest = Vec::with_capacity(entries.len());
                for entry in entries.drain(..) {
                    if matches!(
                        entry["tbl"].as_str(),
                        Some("request" | "warp" | "dissolved" | "need" | "repo")
                    ) {
                        buffered_tail.push(entry);
                    } else {
                        rest.push(entry);
                    }
                }
                *entries = rest;
            }
            if reply["entries"]
                .as_array()
                .is_some_and(|entries| !entries.is_empty())
            {
                apply_tail(core, &host, reply, tailed, None).await?;
            }
            boot_tail = Some(tail_next.context("a partial boot tail names no cursor")?);
            continue;
        }
        if !buffered_tail.is_empty()
            && let Some(entries) = reply["entries"].as_array_mut()
        {
            let mut combined = std::mem::take(&mut buffered_tail);
            combined.append(entries);
            *entries = combined;
        }
        let live_seqs = tail_live_seqs.or_else(|| (reply["needs"] == true).then_some(call_seqs));
        apply_tail(core, &host, reply, tailed, live_seqs).await?;
        match last {
            Some(last) => next = last,
            None => break,
        }
    }
    let gone: Vec<String> = {
        let mut store = core.state.store.lock();
        let keep: Vec<String> = store
            .replicas_of(&host)?
            .into_iter()
            .map(|thread| thread.id)
            .filter(|id| !before.contains(id) || listed.contains(id))
            .collect();
        store.replica_retain(&host, &keep)?
    };
    for id in gone {
        core.emit_from(
            &host,
            "river-pilot-event",
            json!({"kind": "threadDeleted", "threadId": id}),
        )?;
    }
    let through = through.context("a boot page names no log head")?;
    save_cursor(core, &host, &generation, through, flags_digest)
}

/// Writes one `sync::replica` reply into this daemon's copies of `host`'s
/// threads, as the runtime events that would have said the same, so each
/// write is shown to the windows as a live event is.
async fn apply_tail(
    core: &Core,
    host: &str,
    reply: Value,
    tailed: &mut Tailed,
    live_seqs: Option<(u64, u64)>,
) -> Result<()> {
    let (core, host) = (core.clone(), host.to_owned());
    let (threads, deferred, stale_threads, shown_gap) =
        tokio::task::spawn_blocking(move || apply_tail_blocking(&core, &host, &reply, live_seqs))
            .await
            .context("joining a peer log apply")??;
    tailed.threads += threads;
    tailed.deferred += deferred;
    tailed.stale_threads.extend(stale_threads);
    if !tailed.booted
        && let Some((id, seq)) = shown_gap
    {
        match &mut tailed.shown_gap {
            Some((held_id, held_seq)) if held_id == &id => *held_seq = (*held_seq).max(seq),
            _ => tailed.shown_gap = Some((id, seq)),
        }
    }
    Ok(())
}

type ShownGap = (String, i64);
type OpenItemsRow = (String, Vec<Value>, bool, Option<i64>, bool);
type TailApplied = (usize, usize, Vec<String>, Option<ShownGap>);
type DeferredOpen = (usize, Vec<String>, Option<ShownGap>);

fn apply_tail_blocking(
    core: &Core,
    host: &str,
    reply: &Value,
    live_seqs: Option<(u64, u64)>,
) -> Result<TailApplied> {
    let entries: &[Value] = reply["entries"].as_array().map_or(&[], Vec::as_slice);
    let of = |table: &'static str| {
        entries
            .iter()
            .filter(move |entry| entry["tbl"] == table)
            .filter_map(|entry| Some((entry["key"].as_str()?, &entry["row"])))
    };
    // Which threads here are copies of `host`'s, read once.
    let replicas: HashSet<String> = {
        let store = core.state.store.lock();
        let owners = store.replicas.lock();
        owners
            .iter()
            .filter(|(_, owner)| *owner == host)
            .map(|(id, _)| id.clone())
            .collect()
    };
    let mut payloads = Vec::new();
    let mut written = Vec::new();
    let mut items: Vec<OpenItemsRow> = Vec::new();
    for (id, row) in of("thread") {
        // A row withheld (a thread whose flags this daemon cannot keep) is gone.
        if row.is_null() || row["gone"] == true {
            if replicas.contains(id) {
                payloads.push(json!({"kind": "threadDeleted", "threadId": id}));
            }
            continue;
        }
        if row["thread"].is_object() {
            let mut payload = json!({"kind": "thread", "threadId": id, "thread": row["thread"]});
            // A later row never loses to an older copy (`emitSeq` makes the
            // write compare revisions), but a boot's rows, from a store whose
            // revisions may start again, and the rows asked for again over
            // copies something else wrote, are the owner's whole truth.
            if reply["boot"] != true && row["refreshed"] != true {
                payload["emitSeq"] = json!(0);
            }
            payloads.push(payload);
            written.push(id.to_owned());
        }
        // Every row carries its thread's open items, so a thread a hub could
        // not hold before (its flags) comes with its questions and approvals.
        if let Some(open) = row["openItems"].as_array() {
            for item in open {
                payloads.push(json!({"kind": "item", "threadId": id, "item": item}));
            }
            items.push((
                id.to_owned(),
                open.clone(),
                row["items"] == true,
                row["maxItemSeq"].as_i64(),
                row["inheritedChanged"] == true,
            ));
        }
    }
    // Each queue is its `queue` entry and the `queued` entries of its
    // thread after it; a message withheld (its sender's flags) is left out.
    let mut queues: Vec<(String, Vec<Value>)> = Vec::new();
    for entry in entries {
        let (Some(id), row) = (entry["thread"].as_str(), &entry["row"]) else {
            continue;
        };
        match entry["tbl"].as_str() {
            Some("queue") if !row.is_null() => queues.push((id.to_owned(), Vec::new())),
            Some("queued") if row.is_object() => {
                if let Some((_, queued)) = queues.last_mut().filter(|(queue, _)| queue == id) {
                    let mut message = row.clone();
                    if let Some(fields) = message.as_object_mut() {
                        fields.remove("flags");
                    }
                    queued.push(message);
                }
            }
            _ => {}
        }
    }
    let mut named_queues: HashSet<String> = HashSet::new();
    for (id, queued) in queues {
        payloads.push(json!({"kind": "queue", "threadId": id, "queued": queued}));
        named_queues.insert(id);
    }
    let mut named_inboxes = HashSet::new();
    for (id, row) in of("inbox") {
        if let Some(pending) = row.as_i64() {
            named_inboxes.insert(id.to_owned());
            payloads.push(json!({"kind": "inbox", "threadId": id, "pending": pending}));
        }
    }
    // A boot page's threads that it names no queue or inbox of have none.
    if reply["emptyUnnamed"] == true {
        let store = core.state.store.lock();
        for (id, row) in of("thread") {
            if !replicas.contains(id) || !row["thread"].is_object() {
                continue;
            }
            if !named_queues.contains(id) && !store.queued(Some(id))?.is_empty() {
                payloads.push(json!({"kind": "queue", "threadId": id, "queued": []}));
            }
            let pending: i64 = store.conn.query_row(
                "SELECT coalesce((SELECT pending FROM replica_inbox WHERE thread_id=?1),0)",
                [id],
                |row| row.get(0),
            )?;
            if !named_inboxes.contains(id) && pending > 0 {
                payloads.push(json!({"kind": "inbox", "threadId": id, "pending": 0}));
            }
        }
    }
    // A whole set names every queue and inbox that is not empty: the copies
    // of those it leaves out are emptied, read in one query each.
    if reply["queuedAll"] == true || reply["inboxAll"] == true {
        let store = core.state.store.lock();
        if reply["queuedAll"] == true {
            let queued: HashSet<String> = store
                .queued(None)?
                .into_iter()
                .map(|message| message.thread_id)
                .collect();
            for id in queued {
                if replicas.contains(&id) && !named_queues.contains(&id) {
                    payloads.push(json!({"kind": "queue", "threadId": id, "queued": []}));
                }
            }
        }
        if reply["inboxAll"] == true {
            let pending: Vec<String> = crate::store::rows(
                &store.conn,
                "SELECT json_quote(thread_id) FROM replica_inbox WHERE pending>0",
                [],
            )?
            .into_iter()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
            for id in pending {
                if replicas.contains(&id) && !named_inboxes.contains(&id) {
                    payloads.push(json!({"kind": "inbox", "threadId": id, "pending": 0}));
                }
            }
        }
    }
    // A thread this daemon owns is never a copy, whatever a peer's log says
    // of it (as a snapshot keeps the local copy): nothing of it is written.
    let own: HashSet<String> = {
        let store = core.state.store.lock();
        let mut own = HashSet::new();
        for payload in &payloads {
            if let Some(id) = payload["threadId"].as_str()
                && store
                    .find_thread(id)?
                    .is_some_and(|thread| store.owns(&thread))
            {
                own.insert(id.to_owned());
            }
        }
        own
    };
    if !own.is_empty() {
        warn!(%host, threads = ?own, "a peer's log names threads this daemon owns; keeping the local copies");
        payloads.retain(|payload| {
            payload["threadId"]
                .as_str()
                .is_none_or(|id| !own.contains(id))
        });
        items.retain(|(id, ..)| !own.contains(id));
        written.retain(|id| !own.contains(id));
    }
    // A row that failed to write fails the page, whose cursor is then not
    // kept: the next pass reads it again.
    for (result, payload) in replica::apply_runtime(core, host, payloads.clone())
        .into_iter()
        .zip(&payloads)
    {
        result.with_context(|| {
            format!(
                "writing {}'s {} row of thread {}",
                host, payload["kind"], payload["threadId"]
            )
        })?;
    }
    let (deferred, stale_threads, shown_gap) = defer_open(core, host, items)?;
    // The owner's own rows: a catch-up from a build before this one need
    // not ask for them again.
    core.state.store.lock().conn.execute(
        "DELETE FROM replica_unconfirmed WHERE thread_id IN (SELECT value FROM json_each(?1))",
        [serde_json::to_string(&written)?],
    )?;
    if reply["requests"] == true {
        let requests: Vec<Value> = of("request")
            .filter(|(_, row)| row.is_object())
            .map(|(_, row)| {
                let mut request = row.clone();
                if let Some(fields) = request.as_object_mut() {
                    fields.remove("flags");
                }
                request
            })
            .collect();
        let (outstanding, shown) = {
            let mut store = core.state.store.lock();
            store.replica_put_requests(host, &requests)?;
            // Shown with a thread the requests name, else one the reply changed.
            let thread = requests
                .iter()
                .filter_map(|request| request["threadId"].as_str())
                .chain(written.iter().map(String::as_str))
                .chain(replicas.iter().map(String::as_str))
                .find(|id| {
                    store
                        .find_thread(id)
                        .ok()
                        .flatten()
                        .is_some_and(|thread| thread.host == host && !thread.deleted)
                })
                .map(str::to_owned);
            let shown = match thread {
                Some(id) => Some((id.clone(), store.queued(Some(&id))?)),
                None => None,
            };
            (store.outstanding_requests()?, shown)
        };
        if let Some((id, queued)) = shown {
            core.emit_from(
                host,
                "river-pilot-event",
                json!({"kind": "queue", "threadId": id, "queued": queued, "outstandingRequests": outstanding}),
            )?;
        }
    }
    if reply["warps"] == true {
        let dissolved: Vec<&str> = of("dissolved").map(|(id, _)| id).collect();
        if !dissolved.is_empty() {
            replica::apply(core, host, crate::warps::DISSOLVED_WARPS, &json!(dissolved))?;
        }
        let warps: Vec<crate::warps::Warp> = serde_json::from_value(Value::Array(
            of("warp")
                .filter(|(_, row)| row.is_object())
                .map(|(_, row)| row.clone())
                .collect(),
        ))?;
        // Only the warps that differ are written: a write is logged as this
        // host's own, and would send them on to its own hubs, and from
        // there, around a ring of hosts, back here forever.
        let merged = {
            let mut store = core.state.store.lock();
            let changed: Vec<crate::warps::Warp> = warps
                .into_iter()
                .filter(|warp| {
                    store.warp(&warp.id).ok().is_none_or(|held| {
                        serde_json::to_value(&held).ok() != serde_json::to_value(warp).ok()
                    })
                })
                .collect();
            if changed.is_empty() {
                None
            } else {
                store.replica_put_warps(&changed)?;
                Some(store.warps()?)
            }
        };
        if let Some(merged) = merged {
            core.emit_from(host, "river-pilot-warps", json!(merged))?;
        }
    } else if reply["dissolved"] == true {
        let dissolved: Vec<&str> = of("dissolved").map(|(id, _)| id).collect();
        if !dissolved.is_empty() {
            replica::apply(core, host, crate::warps::DISSOLVED_WARPS, &json!(dissolved))?;
        }
    }
    if reply["needsDelta"] == true {
        let changed: Vec<Value> = of("need")
            .filter(|(_, row)| row.is_object())
            .map(|(_, row)| row.clone())
            .collect();
        let removed: Vec<String> = reply["needsRemoved"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        apply_peer_needs_delta(core, host, &changed, &removed, live_seqs.map(|(n, _)| n))?;
    } else if reply["needs"] == true {
        let needs: Vec<Value> = of("need")
            .filter(|(_, row)| row.is_object())
            .map(|(_, row)| row.clone())
            .collect();
        apply_peer_needs(
            core,
            host,
            &Value::Array(needs),
            false,
            live_seqs.map(|(n, _)| n),
        )?;
    }
    if reply["reposUnchanged"] == true {
        if let Some(peer) = core.state.peers.get(host) {
            peer.has_repos
                .store(true, std::sync::atomic::Ordering::Release);
        }
    } else if reply["repos"] == true || reply["needs"] == true {
        let repos: serde_json::Map<String, Value> = of("repo")
            .filter(|(_, row)| !row.is_null())
            .map(|(id, row)| (id.to_owned(), row.clone()))
            .collect();
        apply_peer_repo_urls(
            core,
            host,
            &Value::Object(repos),
            false,
            live_seqs.map(|(_, r)| r),
        )?;
    }
    Ok((written.len(), deferred, stale_threads, shown_gap))
}

/// For each thread a reply carries the open items of: its copy's open items
/// become the owner's (`open`). When its items changed, or the copy held
/// open items the owner has settled, the rest waits for the thread's next
/// read, which catches up from where its copy was complete. Returns the count
/// of deferred threads, the ids whose cached transcripts windows should
/// invalidate, and any unstreamed seq gap on the shown running thread.
fn defer_open(core: &Core, host: &str, items: Vec<OpenItemsRow>) -> Result<DeferredOpen> {
    if items.is_empty() {
        return Ok((0, Vec::new(), None));
    }
    let Some(peer) = core.state.peers.get(host) else {
        return Ok((0, Vec::new(), None));
    };
    if reads_through(core) {
        let (stale, shown_gap) = settle_read_through(core, &peer, items)?;
        return Ok((0, stale, shown_gap));
    }
    let mut deferred = Vec::new();
    let mut discarded = Vec::new();
    let mut notify = Vec::new();
    let mut shown_gap = None;
    let selected = core.state.view.lock().selected.clone();
    let count = {
        let mut store = core.state.store.lock();
        let mut inherited_reset = Vec::new();
        for (id, open, changed, max_item_seq, inherited_changed) in items {
            let Some(thread) = store
                .find_thread(&id)?
                .filter(|thread| thread.host == host && !thread.deleted)
            else {
                continue;
            };
            let keep: Vec<&str> = open.iter().filter_map(|item| item["id"].as_str()).collect();
            let stale: Vec<String> = crate::store::rows(
                &store.conn,
                &replica::RECONCILE_OPEN_ITEMS_DELETE.replacen(
                    "DELETE FROM",
                    "SELECT json_quote(id) FROM",
                    1,
                ),
                rusqlite::params![id, serde_json::to_string(&keep)?],
            )?
            .into_iter()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
            let is_selected = selected.as_deref() == Some(id.as_str());
            let settled = !thread.active_turn
                || !matches!(
                    thread.status,
                    crate::model::Status::Running | crate::model::Status::Delegating
                );
            if !changed && stale.is_empty() {
                if settled && !store.replica_complete(&id)? {
                    notify.push(id);
                }
                continue;
            }
            let catch_up = store.replica_catch_up(&id)?;
            store.replica_clear_complete(&id)?;
            if !stale.is_empty() && !is_selected {
                discarded.push((id.clone(), stale));
            }
            if inherited_changed {
                inherited_reset.push(id.clone());
            }
            if inherited_changed || !is_selected || !peer.selection_confirmed(&id) || settled {
                notify.push(id.clone());
            } else if let Some(owner_max) = max_item_seq
                && allows_proactive_stale_reconcile(core, &id)
            {
                let held_max: i64 = store.conn.query_row(
                    "SELECT coalesce(max(seq), 0) FROM items INDEXED BY items_thread_seq WHERE thread_id=?1",
                    [&id],
                    |r| r.get(0),
                )?;
                if held_max < owner_max {
                    shown_gap = Some((id.clone(), owner_max));
                }
            }
            deferred.push((id, catch_up));
        }
        if !inherited_reset.is_empty() {
            record_inherited_resets(&mut store.conn, &inherited_reset)?;
        }
        let count = deferred.len();
        store.replica_defer(deferred)?;
        count
    };
    let payloads: Vec<Value> = discarded
        .into_iter()
        .map(|(id, stale)| json!({"kind": "retry", "threadId": id, "discarded": stale}))
        .collect();
    for result in replica::apply_runtime(core, host, payloads) {
        result.with_context(|| format!("dropping {host}'s settled open items"))?;
    }
    Ok((count, notify, shown_gap))
}

/// `defer_open` for `peer`, which this daemon reads through
/// (`reads_through`): the open items this store still holds of a thread
/// and the owner has settled are dropped here and in the windows, as a
/// retry that discards them, and nothing waits to be read.
/// Returns the threads whose page a window holds may now be behind: each
/// whose items changed or were deleted here, but the shown thread while its
/// turn runs, whose items `peer` forwards as it emits them; that one is
/// named once its turn settles. While it runs, its owner's highest
/// transcript seq is returned instead when this daemon passed its windows
/// none that high (`Peer::passed`): an event was lost.
fn settle_read_through(
    core: &Core,
    peer: &Peer,
    items: Vec<OpenItemsRow>,
) -> Result<(Vec<String>, Option<ShownGap>)> {
    let selected = core.state.view.lock().selected.clone();
    let mut stale = Vec::new();
    let mut inherited_reset = Vec::new();
    let mut shown_gap = None;
    let mut settled: Vec<Value> = Vec::new();
    let held_settled = replica::RECONCILE_OPEN_ITEMS_DELETE.replacen(
        "DELETE FROM",
        "SELECT json_quote(id) FROM",
        1,
    );
    {
        let reader = core.state.reader.lock();
        for (id, open, changed, max_item_seq, inherited_changed) in items {
            let Some(thread) = reader
                .find_thread(&id)?
                .filter(|thread| thread.host == peer.host && !thread.deleted)
            else {
                continue;
            };
            if inherited_changed {
                inherited_reset.push(id.clone());
            }
            let keep: Vec<&str> = open.iter().filter_map(|item| item["id"].as_str()).collect();
            let gone: Vec<Value> = crate::store::rows(
                &reader.conn,
                &held_settled,
                rusqlite::params![id, serde_json::to_string(&keep)?],
            )?;
            let held = !gone.is_empty();
            let streams = selected.as_deref() == Some(id.as_str())
                && peer.selection_confirmed(&id)
                && thread.active_turn
                && matches!(
                    thread.status,
                    crate::model::Status::Running | crate::model::Status::Delegating
                );
            let owed = !streams && peer.streamed.lock().remove(&id);
            if streams {
                if inherited_changed {
                    // Ancestor edits, restrictions, or cleared inheritance do
                    // not stream as live events under `id`, so force an
                    // immediate transcript invalidation even during a turn.
                    stale.push(id.clone());
                } else if changed || held {
                    peer.streamed.lock().insert(id.clone());
                }
                if let Some(owner_max) = max_item_seq
                    && peer.passed_through(&id) < owner_max
                {
                    shown_gap = Some((id.clone(), owner_max));
                }
            } else if changed || held || owed {
                stale.push(id.clone());
            }
            if held {
                settled.push(json!({"kind": "retry", "threadId": id, "discarded": gone}));
            }
        }
    }
    if !inherited_reset.is_empty() {
        record_inherited_resets(&mut core.state.store.lock().conn, &inherited_reset)?;
    }
    for result in replica::apply_runtime(core, &peer.host, settled) {
        result.with_context(|| format!("dropping {}'s settled open items", peer.host))?;
    }
    Ok((stale, shown_gap))
}

/// Persists a durable, replayable invalidation marker for each of `ids` (the
/// copies of a peer's threads whose inherited history changed) and the store
/// fence the markers need, in one transaction. Callers write them BEFORE
/// `peer_cursors` advances, so interrupted multi-page catch-ups and
/// reconnecting desktop windows replay `TRANSCRIPT_STALE` (or `Rebase` for
/// legacy windows) and never miss a reset.
fn record_inherited_resets(conn: &mut crate::store::StoreConnection, ids: &[String]) -> Result<()> {
    let tx = conn.write_transaction()?;
    for id in ids {
        crate::fork::record_inheritance_cleared_conn(&tx, id)?;
    }
    crate::store::sync_flag_schema_version_conn(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Defers the item catch-ups of `threads`, copies of `peer`'s threads, to
/// their next read.
fn defer_items(core: &Core, peer: &Peer, threads: &[String]) -> Result<()> {
    let mut deferred = Vec::new();
    let mut store = core.state.store.lock();
    for id in threads {
        if !store
            .find_thread(id)?
            .is_some_and(|thread| thread.host == peer.host && !thread.deleted)
        {
            continue;
        }
        let catch_up = store.replica_catch_up(id)?;
        store.replica_clear_complete(id)?;
        deferred.push((id.clone(), catch_up));
    }
    store.replica_defer(deferred)
}

/// `sync`, for a peer whose log this daemon tails (`tails`): no snapshot,
/// only the rows that changed since this store's cursor, then the events
/// that came meanwhile, and the peer counts as caught up.
pub(crate) async fn tail_sync(core: &Core, peer: &Arc<Peer>, generation: u64) -> Result<()> {
    let host = peer.host.as_str();
    let started = std::time::Instant::now();
    let superseded = || {
        !listed(core, peer)
            || peer.generation.load(std::sync::atomic::Ordering::Relaxed) != generation
    };
    // Every notice from here on is read by this catch-up or after it.
    peer.tail_dirty
        .store(false, std::sync::atomic::Ordering::Release);
    // Recorded before the pass reads anything: a pass that fails part way
    // has moved this store's cursor past changes it did not copy.
    let through = reads_through(core);
    {
        let store = core.state.store.lock();
        if through {
            store.replica_read_through(host)?;
        } else {
            store.replica_copied(host)?;
        }
    }
    let brief = peer.is_brief_reconnect();
    let tailed = tail_pass_with_options(core, peer, !brief, brief, TAIL_CALLS).await?;
    if !through {
        // A running item's text is rewritten in place without a log entry: a
        // copy that ran while the link was down is read again, whole or not.
        let running: Vec<String> = {
            let store = core.state.store.lock();
            let ids: Vec<String> = store
                .conn
                .prepare(replica::UNFINISHED_ITEM_THREADS)?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            ids.into_iter()
                .filter(|id| {
                    store
                        .replicas
                        .lock()
                        .get(id)
                        .is_some_and(|owner| owner == host)
                })
                .collect()
        };
        defer_items(core, peer, &running)?;
    }
    if superseded() {
        peer.held.lock().clear();
        info!(%host, "a newer resync superseded this catch-up");
        retry_sync(core, peer);
        return Ok(());
    }
    let fence = (tailed.fence > 0).then_some(tailed.fence);
    // What came while the pass read is applied unless the pass wrote newer:
    // most of it off the held lock, the last few under it as `synced` flips.
    const MAX_OFF_LOCK_PASSES: usize = 8;
    const TAIL_LIMIT: usize = 32;
    let fenced = move |events: Vec<(String, Value)>| -> Vec<(String, Value)> {
        events
            .into_iter()
            .flat_map(|(event, payload)| {
                filter_fenced_events(&event, payload, fence, &HashMap::new(), true)
                    .into_iter()
                    .map(move |effective| (event.clone(), effective))
            })
            .collect()
    };
    for _ in 0..MAX_OFF_LOCK_PASSES {
        let batch: Vec<(String, Value)> = {
            let mut held = peer.held.lock();
            if superseded() {
                held.clear();
                drop(held);
                info!(%host, "a newer resync superseded this catch-up");
                retry_sync(core, peer);
                return Ok(());
            }
            if held.events.len() <= TAIL_LIMIT {
                break;
            }
            held.drain().collect()
        };
        let (applying, applied_host) = (core.clone(), host.to_owned());
        let results = tokio::task::spawn_blocking(move || {
            replica::apply_all(&applying, &applied_host, fenced(batch))
        })
        .await
        .context("joining held events apply")?;
        for (event, result) in results {
            if let Err(error) = result {
                warn!(%host, event, error = %format!("{error:#}"), "applying an event held during the catch-up");
            }
        }
    }
    let flipped = {
        let (core, peer) = (core.clone(), peer.clone());
        tokio::task::spawn_blocking(move || {
            let mut held = peer.held.lock();
            if !listed(&core, &peer)
                || peer.generation.load(std::sync::atomic::Ordering::Relaxed) != generation
            {
                held.clear();
                return false;
            }
            let events = fenced(held.drain().collect());
            for (event, result) in replica::apply_all(&core, &peer.host, events) {
                if let Err(error) = result {
                    warn!(host = %peer.host, event, error = %format!("{error:#}"), "applying an event held during the catch-up");
                }
            }
            held.clear();
            peer.thread_item_fences.lock().clear();
            peer.snapshot_open_items
                .store(true, std::sync::atomic::Ordering::Release);
            peer.snapshot_emit_seq
                .store(fence.unwrap_or(0), std::sync::atomic::Ordering::Release);
            peer.synced
                .store(true, std::sync::atomic::Ordering::Relaxed);
            peer.mark_synced_clocks();
            if !brief || tailed.booted {
                let instance = peer.session.instance();
                if !instance.is_empty() {
                    *peer.full_synced_instance.lock() = Some(instance);
                }
            }
            peer.retry.lock().reset();
            true
        })
        .await
        .context("joining the held events of a log catch-up")?
    };
    if !flipped {
        info!(%host, "a newer resync superseded this catch-up");
        retry_sync(core, peer);
        return Ok(());
    }
    clear_link_catching_up(core, peer);
    if core.state.store.lock().resend_watches(host)? {
        outbox_changed(core);
    }
    core.state.peers.outbox.notify_one();
    if !tailed.stale_threads.is_empty() {
        let stale: Vec<String> = tailed.stale_threads.iter().cloned().collect();
        emit_transcript_stale(core, host, &stale);
    }
    if tailed.booted {
        core.emit_from(host, crate::session::RESYNC, Value::Null)?;
    }
    core.emit_from(host, "river-pilot-peer-synced", json!({"host": host}))?;
    emit_hosts(core);
    crate::linked_sign_in::linked(core, peer);
    info!(
        %host,
        threads = tailed.threads,
        deferred = tailed.deferred,
        calls = tailed.calls,
        bytes = tailed.bytes,
        booted = tailed.booted,
        ms = started.elapsed().as_millis(),
        "peer synced from its log"
    );
    if let Some(woke) = peer.session.woke() {
        info!(%host, ms = woke.as_millis(), "woke→synced");
    }
    if peer.tail_dirty.load(std::sync::atomic::Ordering::Acquire) {
        refresh(core, peer);
    }
    Ok(())
}
