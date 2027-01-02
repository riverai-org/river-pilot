#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Params, params};
use serde_json::{Value, json};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    delegation::{Caller, RequestState},
    journal::JournalActor,
    model::{Item, Placement, SetupState, Status, Thread, TurnFailure, Workspace},
    team_sharing::{WarpGate, WarpWriteTarget as WTarget, authorize_warp_write},
};

type MovePrep = (
    Thread,
    Vec<Thread>,
    HashMap<String, String>,
    HashSet<String>,
);

pub const SCRATCHPAD_MAX_BYTES: usize = 16 * 1024;
/// Sidecar recording the OS boot identity and whether the store shut down
/// after a complete WAL checkpoint (`open` vs `clean`). Stored outside SQLite
/// so on-disk database schema stays identical across builds.
pub const BOOT_STATE_FILE: &str = "store-boot-state";
/// Maximum time a clean-shutdown or upgrade-drain passive WAL checkpoint waits
/// for SQLite's lock, keeping quit and restart responsive.
pub const SHUTDOWN_CHECKPOINT_TIMEOUT: Duration = Duration::from_millis(250);
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// When the store last recorded anything, read from the ends of the event
/// log, journal and process samples, and the daemon's run mark, rather than
/// a scan of any. The daemon marks every minute and as it stops that it ran
/// (`Store::record_ran`), and samples itself as often while it records
/// samples, so this is when it last ran.
pub(crate) const LAST_ACTIVITY: &str = "SELECT max(at) FROM (SELECT (SELECT at FROM events ORDER BY seq DESC LIMIT 1) AS at UNION ALL SELECT (SELECT at FROM journal ORDER BY id DESC LIMIT 1) UNION ALL SELECT (SELECT at FROM process_samples ORDER BY seq DESC LIMIT 1) UNION ALL SELECT (SELECT at FROM daemon_ran) UNION ALL SELECT max(json_extract(body,'$.lastUsedAt')) FROM threads)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PendingShareRevoke {
    Thread(String),
    Target(String, String),
}

/// Lean read-only snapshot payload backing `remote_control::phone_snapshot`
/// when a phone requests `retired: false`.
pub(crate) struct PhoneLiveSnapshot {
    pub(crate) live_threads: Vec<Thread>,
    pub(crate) retired_titles: serde_json::Map<String, Value>,
    pub(crate) items: Vec<Value>,
    pub(crate) queued: Vec<Value>,
    pub(crate) alerts: HashMap<String, i64>,
    pub(crate) inbox_pending: HashMap<String, i64>,
    pub(crate) outstanding_requests: Vec<Value>,
    pub(crate) known_repo_urls: HashMap<String, String>,
    pub(crate) warps: Vec<crate::warps::Warp>,
    pub(crate) peer_names: HashMap<String, String>,
}

type LiveRunningMap = HashMap<(String, String), (u64, Value)>;

/// Shared map of live-emitted `running` items keyed by `(thread_id, item_id)`.
/// Owned by `Agent` and cloned onto `Store` (writer + reader pool) so every
/// reader of running-item text resolves the live copy through [`Self::resolve`]
/// without taking the store write lock.
#[derive(Clone, Default)]
pub(crate) struct LiveRunningItems(Arc<parking_lot::Mutex<LiveRunningMap>>);

impl LiveRunningItems {
    #[cfg(test)]
    pub(crate) fn set(&self, thread_id: &str, item_id: &str, session: u64, item: Value) {
        self.0
            .lock()
            .insert((thread_id.to_owned(), item_id.to_owned()), (session, item));
    }

    pub(crate) fn clear(&self, thread_id: &str, item_id: &str, max_rev: Option<u64>) {
        let mut map = self.0.lock();
        if map.is_empty() {
            return;
        }
        let key = (thread_id.to_owned(), item_id.to_owned());
        if map.get(&key).is_some_and(|(_, item)| {
            max_rev.is_none_or(|max| item["rev"].as_u64().is_none_or(|r| r <= max))
        }) {
            map.remove(&key);
        }
    }

    pub(crate) fn clear_session(&self, thread_id: &str, session: u64) {
        self.0
            .lock()
            .retain(|(tid, _), (s, _)| !(tid == thread_id && *s == session));
    }

    pub(crate) fn clear_thread(&self, thread_id: &str) {
        self.0.lock().retain(|(tid, _), _| tid != thread_id);
    }

    /// Replaces each owned `running` row in `items` with this host's in-memory
    /// live running copy when the live copy carries a strictly newer `rev`.
    /// When `thread_id` is `None`, each item's own `threadId` field is used.
    pub(crate) fn resolve(&self, thread_id: Option<&str>, items: &mut [Value]) {
        let map = self.0.lock();
        if map.is_empty() {
            return;
        }
        for item in items.iter_mut() {
            if item["state"] != "running" || !item["originThreadId"].is_null() {
                continue;
            }
            let Some(tid) = thread_id.or_else(|| item["threadId"].as_str()) else {
                continue;
            };
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            let Some((_, live)) = map.get(&(tid.to_owned(), id.to_owned())) else {
                continue;
            };
            if live["state"] == "running"
                && live["rev"]
                    .as_u64()
                    .is_some_and(|lr| item["rev"].as_u64().is_none_or(|dr| lr > dr))
            {
                let seq = item.get("seq").cloned();
                *item = live.clone();
                if let Some(seq) = seq {
                    item["seq"] = seq;
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.lock().len()
    }
}

pub struct Store {
    /// The connection to the database, holding the store's lock when this
    /// process holds one (`connect`).
    pub(crate) conn: StoreConnection,
    /// Unresolved profile directory from `Store::open` (never canonicalized via SQLite).
    pub(crate) root: PathBuf,
    /// Where each thread's knowledge is mirrored as plain files
    /// (`<archive>/<thread>/`): the manifest, the transcript, the model's
    /// working history, and the readable Markdown, rewritten when the thread
    /// changes. A thread can be restored from it; the event log cannot, and
    /// is not meant to be — that is the database's job.
    pub(crate) archive: PathBuf,
    pub(crate) archived: std::collections::HashMap<String, String>,
    /// When this store last wrote each thread's archive, so the background
    /// sweep rewrites one at most every `records::ARCHIVE_EVERY`.
    pub(crate) archived_at: std::collections::HashMap<String, std::time::Instant>,
    /// The thread the user is looking at right now (selected and window
    /// focused). Status changes on it never mark it unread.
    pub viewing: Option<String>,
    /// The id this River Pilot uses with the relay, minted on first open and kept
    /// in `<root>/remote-control-host-id`; new threads record it as `origin`.
    pub host: String,
    /// What the launch that opened this store found: the downtime and the
    /// threads it disconnected. The persistent-thread startup pass takes it.
    pub(crate) restart: Option<crate::sleep::Restart>,
    /// Creations and warp joins not yet turned into watch digests; the
    /// caller that knows who acted flushes them with `flush_watch_outbox`.
    pub(crate) watch_outbox: Vec<(String, crate::delegation::Settled)>,
    /// Requests settled in the open outer `atomically` transaction, announced
    /// to modules once it commits; `None` outside one.
    pub(crate) settled_outbox: Option<Vec<crate::delegation::SettledEntry>>,
    pub(crate) needs_outbox: RefCell<BTreeMap<(String, String), Value>>,
    /// Share-revocation notifications queued inside an open transaction/savepoint
    /// and dispatched once the outermost commit becomes visible.
    pub(crate) pending_share_revokes: RefCell<Vec<PendingShareRevoke>>,
    /// Seconds an idle thread sits on an open task before its nudge fires;
    /// 0 disables nudging (`config.nudge`).
    pub nudge_after_secs: u64,
    /// Safety-net tick settings (`config.ticks`).
    pub ticks: crate::config::Ticks,
    /// Whether persistent threads' replies to events fold into their turn's
    /// work (`config.background_replies`, `Store::folds_reply`).
    pub background_replies: crate::config::BackgroundReplies,
    pub(crate) threads: ThreadCache,
    /// Which host owns each replica thread here, readable without the
    /// store lock: `Core::emit` marks events about them so a peer never
    /// gets a copy of its own thread back (`replica.rs`).
    pub replicas: Arc<parking_lot::Mutex<HashMap<String, String>>>,
    /// Per-host generation bumped on every explicit
    /// `clear_remembered_shared_by_name`, readable without the store lock so
    /// `peers::Sink` can verify inside both `store.lock()` and `HOSTS_SAVES`
    /// that a host was not removed since its link started without discarding
    /// shared-pin observations across routine redials.
    pub(crate) shared_pin_epochs: Arc<parking_lot::Mutex<HashMap<String, u64>>>,
    /// Per-process random epoch and HMAC-SHA256 secret for `sync::replica`
    /// paged boot-tail cursors (`BootTailKey`). Fresh on every daemon open so
    /// a continuation cursor from before a restart triggers a clean `rebase`.
    pub(crate) boot_tail_key: Arc<crate::sync::BootTailKey>,
    /// Process-unique ID for this `Store` instance, used to scope deferred
    /// `FLAGGED_THREADS` cache clears to the exact store that deferred them.
    pub(crate) store_id: u64,
    /// Shared live-emitted `running` items for owned threads, wired in `State::new`.
    pub(crate) live_running: LiveRunningItems,
}

#[cfg(any(test, feature = "test-support"))]
use crate::records::Import;
#[cfg(any(test, feature = "test-support"))]
impl Store {
    fn tg<T>(&mut self, f: impl FnOnce(&mut Self, WarpGate<'_>) -> T) -> T {
        let (a, g) = crate::team_sharing::tool::test_gate();
        f(self, (&a, &g))
    }
    pub fn assign_warp(&mut self, id: &str, w: Option<&str>) -> Result<Vec<Thread>> {
        self.tg(|s, g| s.set_thread_warp(id, w, None, g))
    }
    pub fn reorder(&mut self, id: &str, pos: usize, w: Option<&str>) -> Result<Vec<Thread>> {
        self.tg(|s, g| s.set_thread_warp(id, w, Some(pos), g))
    }
    pub fn create_in(
        &mut self,
        id: &str,
        t: &str,
        w: Workspace,
        x: Option<&str>,
    ) -> Result<Thread> {
        let f = BTreeSet::new();
        self.tg(|s, g| s.create_with_flags_and_warp(id, t, w, x.map(|x| (x, g)), f))
    }
    pub fn delegate_plan(&mut self, id: &str, i: crate::plans::DelegatePlan) -> Result<Value> {
        self.tg(|s, g| s.delegate_plan_authorized(id, i, g))
    }
    pub fn import_thread(&mut self, a: &Value, h: &str, n: &str) -> Result<(Import, Thread)> {
        self.tg(|s, g| s.import_thread_authorized(a, h, n, g))
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        clear_deferred_flag_clear_store(self.store_id);
    }
}

/// The store's lock as a handle every connection to the store's database
/// shares (`connect`): it goes only when the last of them has closed, so
/// nothing in this process, on any runtime or thread, whatever was
/// cancelled, writes to the store once another process can take it.
#[derive(Clone)]
pub struct StoreLock {
    /// The lock goes when the last handle does.
    held: Arc<Exclusive>,
}

impl StoreLock {
    pub fn new(exclusive: Exclusive) -> Self {
        Self {
            held: Arc::new(exclusive),
        }
    }

    /// Adds what the holder is doing to the lock's text
    /// (`Exclusive::describe`): a daemon stopping says so, for a daemon
    /// starting meanwhile to wait for it rather than fail.
    pub fn describe(&self, who: &str, doing: &str) -> Result<()> {
        self.held.describe(who, doing)
    }
}

/// A connection to the store's database and the store's lock, which it
/// holds for as long as it is open. The checkpointer stops first, then the
/// connection closes, before the lock goes.
pub struct StoreConnection {
    checkpointer: Option<WalCheckpointer>,
    shutdown: Option<CleanShutdownTrack>,
    conn: Connection,
    /// Dropped AFTER `conn` closes SQLite so `active_writers` can never
    /// decrement while a SQLite commit or hook is still executing on `conn`.
    auxiliary_writer: Option<AuxiliaryWriterGuard>,
    lock: Option<StoreLock>,
}

struct CleanShutdownTrack {
    root: PathBuf,
    boot: BootIdentity,
    tracker: Arc<CommitTracker>,
}

/// Tracks an open auxiliary writer connection (such as `ForkConnection`)
/// against a store's `CommitTracker`, so `checkpoint_for_shutdown` never
/// records a `clean` shutdown boot marker while another writer could still
/// commit.
pub(crate) struct AuxiliaryWriterGuard {
    tracker: Arc<CommitTracker>,
}

impl Drop for AuxiliaryWriterGuard {
    fn drop(&mut self) {
        self.tracker.active_writers.fetch_sub(1, Ordering::SeqCst);
    }
}

impl StoreConnection {
    /// The store's lock this connection holds, for another to share.
    pub fn lock(&self) -> Option<StoreLock> {
        self.lock.clone()
    }

    pub(crate) fn attach_auxiliary_writer(&mut self, guard: AuxiliaryWriterGuard) {
        self.auxiliary_writer = Some(guard);
    }

    /// Begins a write transaction (`BEGIN IMMEDIATE`) for transactions that
    /// read before their first write, so SQLite waits on `busy_timeout`
    /// against a concurrent writer (such as `fork::execute`'s background copy)
    /// instead of failing immediately on WAL read-to-write upgrade with
    /// `SQLITE_BUSY`. Pure-read and write-first transactions keep `transaction()`.
    pub fn write_transaction(&mut self) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        self.conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
    }
}

impl std::ops::Deref for StoreConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.conn
    }
}

impl std::ops::DerefMut for StoreConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

/// rusqlite 0.41 keeps a hook's closure as SQLite clientdata, which
/// SQLite frees at close before it rolls back a transaction left open,
/// calling the rollback hook it just freed. Clearing the hooks first
/// leaves SQLite nothing to call: only the rollback hook runs at close, and
/// the update hook goes too for safety. This can go once rusqlite clears its
/// hooks before `sqlite3_close` again.
impl Drop for StoreConnection {
    fn drop(&mut self) {
        // Stop the background checkpointer before touching the connection or
        // closing SQLite so it cannot race shutdown cleanup.
        drop(self.checkpointer.take());
        drop(self.shutdown.take());
        let _ = self.conn.rollback_hook(None::<fn()>);
        let _ = self
            .conn
            .update_hook(None::<fn(rusqlite::hooks::Action, &str, &str, i64)>);
        let _ = self.conn.commit_hook(None::<fn() -> bool>);
        let _ = self
            .conn
            .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>);
    }
}

/// Tuning parameters for the background WAL checkpointer. Production uses
/// [`WalCheckpointPolicy::production`], which keeps the maximum uncheckpointed
/// OS-crash/power-loss window strictly at or below 10 s while deferring briefly
/// during write bursts and backing off exponentially when readers pin the WAL.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WalCheckpointPolicy {
    pub(crate) quiet_delay: Duration,
    pub(crate) max_dirty_window: Duration,
    pub(crate) initial_retry_backoff: Duration,
    pub(crate) max_retry_backoff: Duration,
    pub(crate) busy_timeout: Duration,
}

impl WalCheckpointPolicy {
    pub(crate) const fn production() -> Self {
        Self {
            quiet_delay: Duration::from_secs(2),
            max_dirty_window: Duration::from_secs(8),
            initial_retry_backoff: Duration::from_millis(250),
            max_retry_backoff: Duration::from_secs(2),
            busy_timeout: Duration::from_millis(100),
        }
    }
}

/// Lock-free hot-path tracker shared between WAL commit hooks, auxiliary
/// writers, and the background checkpointer.
struct CommitTracker {
    dirty: AtomicBool,
    /// Incremented in `wal_hook` AFTER SQLite writes frames to `main`'s `-wal`
    /// (never incremented by `TEMP`-only SQLite transactions).
    commits: AtomicU64,
    /// Frame watermark moved by the last `PRAGMA wal_checkpoint(PASSIVE)` so
    /// `wal_hook` counts newly appended frames instead of re-arming `immediate`
    /// on every commit while an open reader keeps SQLite from resetting the WAL
    /// to frame 1.
    ///
    /// Known blind spot: if a complete checkpoint finishes at `N` frames, all
    /// readers drain so SQLite resets the WAL on the next commit, and that
    /// single post-reset transaction writes `[max(N, CHECKPOINT_PAGES), N +
    /// CHECKPOINT_PAGES)` pages (`>= 4 MiB` in one transaction), `pages` stays
    /// at or above the prior watermark and falls back to `quiet_delay` (2 s,
    /// or up to `max_dirty_window` = 8 s under sustained writes; still within
    /// the 10 s durability bound). Similarly, an out-of-order `wal_hook` from
    /// an auxiliary writer can clear the watermark for at most one extra pass.
    checkpointed_pages: AtomicI32,
    /// Whether the parent directory has been synced for the current WAL file
    /// (Unix ext4/XFS requires syncing the parent directory once when a fresh
    /// `-wal` directory entry is created under `synchronous=NORMAL`).
    #[cfg(unix)]
    wal_dir_synced: AtomicBool,
    active_writers: AtomicUsize,
    shutdown_fenced: AtomicBool,
    #[cfg(test)]
    wal_syncs: AtomicU64,
}

impl CommitTracker {
    fn record_checkpointed(&self, log: i64, moved: i64) {
        if log >= 0 && moved >= 0 {
            let pages = i32::try_from(moved).unwrap_or(i32::MAX);
            self.checkpointed_pages.store(pages, Ordering::Release);
        }
    }

    fn hit_page_limit(&self, pages: i32) -> bool {
        let checkpointed = self.checkpointed_pages.load(Ordering::Acquire);
        if pages < checkpointed {
            // SQLite reset the WAL to a lower frame count; clear the stale
            // watermark before checking against `CHECKPOINT_PAGES`.
            let _ = self.checkpointed_pages.compare_exchange(
                checkpointed,
                0,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            return pages >= crate::log::CHECKPOINT_PAGES;
        }
        pages.saturating_sub(checkpointed) >= crate::log::CHECKPOINT_PAGES
    }
}

fn wal_path_for(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

/// Durably syncs `threads.sqlite-wal` (and on Unix, syncs its parent directory
/// once per newly created WAL file) when a long-lived reader blocks
/// `PRAGMA wal_checkpoint(PASSIVE)`, before broadcasting permanent deletion
/// tombstones, or during a partial shutdown checkpoint.
fn sync_wal_file(wal_path: &Path, #[cfg(unix)] dir_synced: &AtomicBool) -> Result<()> {
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(wal_path)
    {
        Ok(file) => {
            file.sync_data()
                .with_context(|| format!("syncing WAL file {}", wal_path.display()))?;
            #[cfg(unix)]
            if !dir_synced.load(Ordering::Acquire) {
                if let Some(parent) = wal_path.parent() {
                    let dir = std::fs::File::open(parent).with_context(|| {
                        format!("opening WAL parent directory {}", parent.display())
                    })?;
                    dir.sync_all().with_context(|| {
                        format!("syncing WAL parent directory {}", parent.display())
                    })?;
                }
                dir_synced.store(true, Ordering::Release);
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            dir_synced.store(false, Ordering::Release);
            Ok(())
        }
        Err(error) => {
            Err(error).with_context(|| format!("opening WAL file {} for sync", wal_path.display()))
        }
    }
}

struct CheckpointSignal {
    dirty: bool,
    immediate: bool,
    in_progress: bool,
    stop: bool,
}

struct CheckpointInProgressGuard {
    signal: Arc<(parking_lot::Mutex<CheckpointSignal>, parking_lot::Condvar)>,
}

impl Drop for CheckpointInProgressGuard {
    fn drop(&mut self) {
        let (mutex, condvar) = &*self.signal;
        let mut state = mutex.lock();
        state.in_progress = false;
        condvar.notify_all();
    }
}

/// Cloneable handle that lets auxiliary writers (such as `ForkConnection`)
/// notify the main store's background checkpointer without holding a mutex on
/// steady commits.
#[derive(Clone)]
pub(crate) struct WalCommitNotifier {
    tracker: Arc<CommitTracker>,
    signal: Arc<(parking_lot::Mutex<CheckpointSignal>, parking_lot::Condvar)>,
}

impl WalCommitNotifier {
    /// Registers an auxiliary writer connection (`ForkConnection`) against this
    /// store's tracker using a SeqCst fence paired with
    /// `Store::checkpoint_for_shutdown`. Fails once shutdown has fenced the
    /// store so no new auxiliary writer can open after `clean` is recorded.
    pub(crate) fn try_register_auxiliary_writer(&self) -> Result<AuxiliaryWriterGuard> {
        self.tracker.active_writers.fetch_add(1, Ordering::SeqCst);
        let guard = AuxiliaryWriterGuard {
            tracker: self.tracker.clone(),
        };
        if self.tracker.shutdown_fenced.load(Ordering::SeqCst) {
            bail!("Store is shutting down");
        }
        Ok(guard)
    }

    /// Marks the WAL dirty once (used when startup writes committed before
    /// `watch_commits_with` was installed, or when an inherited non-empty
    /// `-wal` exists at open).
    pub(crate) fn mark_dirty(&self) {
        self.tracker.commits.fetch_add(1, Ordering::SeqCst);
        let became_dirty = !self.tracker.dirty.swap(true, Ordering::SeqCst);
        if became_dirty {
            let (mutex, condvar) = &*self.signal;
            let mut state = mutex.lock();
            if !state.stop && !state.dirty {
                state.dirty = true;
                condvar.notify_one();
            }
        }
    }

    pub(crate) fn into_hook(self) -> impl FnMut(i32) + Send + 'static {
        move |pages: i32| {
            // SeqCst pairs with the checkpointer's dirty-clear + commit-check
            // barrier so a commit can never be missed between a full
            // checkpoint and clearing the dirty flag.
            self.tracker.commits.fetch_add(1, Ordering::SeqCst);
            let became_dirty = !self.tracker.dirty.swap(true, Ordering::SeqCst);
            let hit_page_limit = self.tracker.hit_page_limit(pages);
            if became_dirty || hit_page_limit {
                let (mutex, condvar) = &*self.signal;
                let mut state = mutex.lock();
                if !state.stop {
                    // Only wake the worker on a real state transition so
                    // commits with `pages >= CHECKPOINT_PAGES` during retry
                    // backoff do not repeatedly wake the sleeping worker.
                    let should_notify = !state.dirty || (hit_page_limit && !state.immediate);
                    state.dirty = true;
                    if hit_page_limit {
                        state.immediate = true;
                    }
                    if should_notify {
                        condvar.notify_one();
                    }
                }
            }
        }
    }
}

struct WalCheckpointer {
    tracker: Arc<CommitTracker>,
    signal: Arc<(parking_lot::Mutex<CheckpointSignal>, parking_lot::Condvar)>,
    #[cfg(test)]
    completed: Arc<AtomicU64>,
    #[cfg(test)]
    incomplete: Arc<AtomicU64>,
    #[cfg(test)]
    max_observed_backoff_ms: Arc<AtomicU64>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WalCheckpointer {
    fn start(path: PathBuf, lock: Option<StoreLock>, policy: WalCheckpointPolicy) -> Result<Self> {
        let tracker = Arc::new(CommitTracker {
            dirty: AtomicBool::new(false),
            commits: AtomicU64::new(0),
            checkpointed_pages: AtomicI32::new(0),
            #[cfg(unix)]
            wal_dir_synced: AtomicBool::new(false),
            active_writers: AtomicUsize::new(0),
            shutdown_fenced: AtomicBool::new(false),
            #[cfg(test)]
            wal_syncs: AtomicU64::new(0),
        });
        let wal_path = wal_path_for(&path);
        let signal = Arc::new((
            parking_lot::Mutex::new(CheckpointSignal {
                dirty: false,
                immediate: false,
                in_progress: false,
                stop: false,
            }),
            parking_lot::Condvar::new(),
        ));
        #[cfg(test)]
        let completed = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let worker_completed = completed.clone();
        #[cfg(test)]
        let incomplete = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let worker_incomplete = incomplete.clone();
        #[cfg(test)]
        let max_observed_backoff_ms = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let worker_max_backoff_ms = max_observed_backoff_ms.clone();
        let worker_tracker = tracker.clone();
        let worker_signal = signal.clone();
        let thread = std::thread::Builder::new()
            .name("river-pilot-wal-checkpoint".into())
            .spawn(move || {
                let (mutex, condvar) = &*worker_signal;
                let mut retry_backoff = policy.initial_retry_backoff;
                loop {
                    {
                        let mut state = mutex.lock();
                        while !state.dirty && !state.immediate && !state.stop {
                            condvar.wait(&mut state);
                        }
                        if state.stop {
                            return;
                        }
                        // Defer briefly during active write bursts so we do not
                        // contend with interactive writes, but never exceed
                        // `max_dirty_window` from the first uncheckpointed
                        // commit (bounding OS-crash rollback to <= ~10 s).
                        let dirty_since = Instant::now();
                        let deadline = dirty_since + policy.max_dirty_window;
                        while !state.immediate && !state.stop {
                            let now = Instant::now();
                            if now >= deadline {
                                break;
                            }
                            let observed = worker_tracker.commits.load(Ordering::SeqCst);
                            let wait_for = policy
                                .quiet_delay
                                .min(deadline.saturating_duration_since(now));
                            if wait_for.is_zero() {
                                break;
                            }
                            let _ = condvar.wait_for(&mut state, wait_for);
                            if state.stop {
                                return;
                            }
                            if state.immediate {
                                break;
                            }
                            if worker_tracker.commits.load(Ordering::SeqCst) == observed {
                                break;
                            }
                        }
                        if state.stop {
                            return;
                        }
                        while state.in_progress && !state.stop {
                            condvar.wait(&mut state);
                        }
                        if state.stop {
                            return;
                        }
                        state.immediate = false;
                        state.in_progress = true;
                    }
                    let seen_commits = worker_tracker.commits.load(Ordering::SeqCst);
                    let retry = {
                        let _in_progress = CheckpointInProgressGuard {
                            signal: worker_signal.clone(),
                        };
                        match connect(&path, OpenFlags::default(), lock.clone()) {
                            Ok(conn) => {
                                let _ = conn.busy_timeout(policy.busy_timeout);
                                let _ = conn.pragma_update(None, "wal_autocheckpoint", 0);
                                let _ = conn.pragma_update(
                                    None,
                                    "journal_size_limit",
                                    JOURNAL_SIZE_LIMIT,
                                );
                                // On macOS APFS, SQLite's default checkpoint uses
                                // plain `fsync()`, which does not flush the drive
                                // write cache on sudden power loss. Enabling
                                // `checkpoint_fullfsync = ON` makes periodic
                                // checkpoints use `F_FULLFSYNC` so the <= 10 s
                                // power-loss bound genuinely holds on Apple SSDs.
                                #[cfg(target_os = "macos")]
                                let _ = conn.pragma_update(None, "checkpoint_fullfsync", true);
                                match conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                                    Ok((
                                        row.get::<_, i64>(0)?,
                                        row.get::<_, i64>(1)?,
                                        row.get::<_, i64>(2)?,
                                    ))
                                }) {
                                    Ok((busy, log, moved)) => {
                                        worker_tracker.record_checkpointed(log, moved);
                                        let partial = busy != 0
                                            || log < 0
                                            || moved < 0
                                            || (log > 0 && moved < log);
                                        tracing::debug!(
                                            busy,
                                            log,
                                            moved,
                                            partial,
                                            "background WAL checkpoint"
                                        );
                                        #[cfg(test)]
                                        if partial {
                                            worker_incomplete.fetch_add(1, Ordering::Relaxed);
                                        } else if log > 0 && moved == log {
                                            worker_completed.fetch_add(1, Ordering::Relaxed);
                                        }
                                        partial
                                    }
                                    Err(error) => {
                                        #[cfg(test)]
                                        worker_incomplete.fetch_add(1, Ordering::Relaxed);
                                        tracing::warn!(
                                            %error,
                                            "background WAL checkpoint failed; retrying with backoff"
                                        );
                                        true
                                    }
                                }
                            }
                            Err(error) => {
                                tracing::debug!(
                                    %error,
                                    "opening background WAL checkpoint connection"
                                );
                                true
                            }
                        }
                    };
                    if retry {
                        // Even when a pinned reader blocks `PASSIVE` from
                        // copying newer frames into the main DB, directly sync
                        // `threads.sqlite-wal` so the <= 10 s durability bound
                        // still holds for every committed frame.
                        match sync_wal_file(
                            &wal_path,
                            #[cfg(unix)]
                            &worker_tracker.wal_dir_synced,
                        ) {
                            Ok(()) => {
                                #[cfg(test)]
                                worker_tracker.wal_syncs.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(error) => {
                                tracing::warn!(
                                    error = format!("{error:#}"),
                                    "syncing WAL file after partial checkpoint"
                                );
                            }
                        }
                        let wait = retry_backoff;
                        #[cfg(test)]
                        worker_max_backoff_ms.fetch_max(
                            u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
                            Ordering::Relaxed,
                        );
                        retry_backoff = retry_backoff
                            .saturating_mul(2)
                            .min(policy.max_retry_backoff);
                        let mut state = mutex.lock();
                        if state.stop {
                            return;
                        }
                        // Set `dirty` and `immediate` before sleeping and loop
                        // until `retry_until` so commits with `pages >=
                        // CHECKPOINT_PAGES` or spurious wakeups never bypass
                        // exponential backoff.
                        state.dirty = true;
                        state.immediate = true;
                        let retry_until = Instant::now() + wait;
                        while !state.stop {
                            let remaining = retry_until.saturating_duration_since(Instant::now());
                            if remaining.is_zero() {
                                break;
                            }
                            let _ = condvar.wait_for(&mut state, remaining);
                        }
                        if state.stop {
                            return;
                        }
                    } else {
                        retry_backoff = policy.initial_retry_backoff;
                        let mut state = mutex.lock();
                        if state.stop {
                            return;
                        }
                        worker_tracker.dirty.store(false, Ordering::SeqCst);
                        if worker_tracker.commits.load(Ordering::SeqCst) == seen_commits
                            && !state.immediate
                        {
                            state.dirty = false;
                        } else {
                            worker_tracker.dirty.store(true, Ordering::SeqCst);
                            state.dirty = true;
                        }
                    }
                }
            })
            .context("spawning WAL checkpointer thread")?;
        Ok(Self {
            tracker,
            signal,
            #[cfg(test)]
            completed,
            #[cfg(test)]
            incomplete,
            #[cfg(test)]
            max_observed_backoff_ms,
            thread: Some(thread),
        })
    }

    fn notifier(&self) -> WalCommitNotifier {
        WalCommitNotifier {
            tracker: self.tracker.clone(),
            signal: self.signal.clone(),
        }
    }
}

impl Drop for WalCheckpointer {
    fn drop(&mut self) {
        let (mutex, condvar) = &*self.signal;
        {
            let mut state = mutex.lock();
            state.stop = true;
            condvar.notify_all();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_passive_checkpoint_outcome(
    conn: &Connection,
    busy_timeout: Duration,
) -> Result<(bool, i64, i64)> {
    let _ = conn.busy_timeout(busy_timeout);
    let outcome = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    });
    let _ = conn.busy_timeout(DEFAULT_BUSY_TIMEOUT);
    let (busy, log, moved) = outcome.context("running passive WAL checkpoint")?;
    let complete = busy == 0 && log >= 0 && moved >= 0 && (log == 0 || moved == log);
    Ok((complete, log, moved))
}

/// Runs a non-blocking `PRAGMA wal_checkpoint(PASSIVE)` with a bounded busy
/// timeout, restoring `DEFAULT_BUSY_TIMEOUT` before returning. Returns `true`
/// when all WAL frames were moved into the main database file.
pub(crate) fn run_passive_checkpoint(conn: &Connection, busy_timeout: Duration) -> Result<bool> {
    Ok(run_passive_checkpoint_outcome(conn, busy_timeout)?.0)
}

/// Identifies the current OS boot using a kernel-minted per-boot identifier
/// (Linux `/proc/sys/kernel/random/boot_id`, macOS `kern.bootsessionuuid`,
/// Windows `NtQuerySystemInformation(SystemBootEnvironmentInformation)`
/// `BootIdentifier` GUID) so recovery can reliably tell a same-boot process
/// crash (`SIGKILL` / `TerminateProcess`, where the OS page cache preserves all
/// committed WAL frames) apart from an OS kernel crash or hard power loss
/// without clock-step fragility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BootIdentity {
    Uuid(String),
}

impl BootIdentity {
    pub(crate) fn current() -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
            let trimmed = id.trim();
            (!trimmed.is_empty()).then(|| Self::Uuid(trimmed.to_owned()))
        }
        #[cfg(target_os = "macos")]
        {
            macos_boot_identity()
        }
        #[cfg(windows)]
        {
            windows_boot_identity()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            None
        }
    }

    pub(crate) fn same_boot(&self, current: &Self) -> bool {
        self == current
    }

    fn encode(&self) -> String {
        let Self::Uuid(id) = self;
        format!("uuid:{id}")
    }

    fn parse(raw: &str) -> Option<Self> {
        let id = raw.strip_prefix("uuid:")?.trim();
        (!id.is_empty()).then(|| Self::Uuid(id.to_owned()))
    }
}

#[cfg(windows)]
fn windows_boot_identity() -> Option<BootIdentity> {
    // `SystemBootEnvironmentInformation` (class 90): returns a kernel-minted
    // 128-bit `BootIdentifier` GUID refreshed on every OS boot (Windows 8+ /
    // Server 2012+), completely independent of wall-clock / NTP adjustments.
    const SYSTEM_BOOT_ENVIRONMENT_INFORMATION: u32 = 90;
    #[repr(C, align(8))]
    struct AlignedBuf([u8; 64]);
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            system_information_class: u32,
            system_information: *mut std::ffi::c_void,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }
    let mut buf = AlignedBuf([0u8; 64]);
    let mut returned: u32 = 0;
    // SAFETY: `buf` is an 8-byte-aligned 64-byte writable buffer larger than
    // `SYSTEM_BOOT_ENVIRONMENT_INFORMATION` (32 bytes), and `returned` is a
    // valid writable `u32` out-pointer.
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_BOOT_ENVIRONMENT_INFORMATION,
            buf.0.as_mut_ptr().cast(),
            buf.0.len() as u32,
            &mut returned,
        )
    };
    if status < 0 || returned < 16 {
        return None;
    }
    let guid = &buf.0[..16];
    if guid.iter().all(|&b| b == 0) {
        return None;
    }
    let d1 = u32::from_le_bytes([guid[0], guid[1], guid[2], guid[3]]);
    let d2 = u16::from_le_bytes([guid[4], guid[5]]);
    let d3 = u16::from_le_bytes([guid[6], guid[7]]);
    Some(BootIdentity::Uuid(format!(
        "{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        guid[8], guid[9], guid[10], guid[11], guid[12], guid[13], guid[14], guid[15]
    )))
}

#[cfg(target_os = "macos")]
fn macos_boot_identity() -> Option<BootIdentity> {
    let mut buf = [0u8; 128];
    let mut len = buf.len();
    // SAFETY: `kern.bootsessionuuid` is a NUL-terminated static C string, and
    // `buf` is writable for `len` bytes.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 && len > 0 {
        let slice = &buf[..len.min(buf.len())];
        if let Ok(text) = std::str::from_utf8(slice) {
            let trimmed = text.trim_end_matches('\0').trim();
            if !trimmed.is_empty() {
                return Some(BootIdentity::Uuid(trimmed.to_owned()));
            }
        }
    }
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut tv_len = std::mem::size_of::<libc::timeval>();
    // SAFETY: `kern.boottime` returns a `libc::timeval` of size `tv_len`.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            (&mut tv as *mut libc::timeval).cast(),
            &mut tv_len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && tv_len == std::mem::size_of::<libc::timeval>())
        .then(|| BootIdentity::Uuid(format!("boottime:{}:{}", tv.tv_sec, tv.tv_usec)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BootState {
    boot: BootIdentity,
    clean: bool,
}

impl BootState {
    fn encode(&self) -> Vec<u8> {
        let status = if self.clean { "clean" } else { "open" };
        format!("v1\n{}\n{}\n", self.boot.encode(), status).into_bytes()
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.lines();
        if lines.next()? != "v1" {
            return None;
        }
        let boot = BootIdentity::parse(lines.next()?)?;
        let clean = match lines.next()? {
            "clean" => true,
            "open" => false,
            _ => return None,
        };
        Some(Self { boot, clean })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BootStateRead {
    /// No `store-boot-state` file exists yet (fresh store or upgrade from an
    /// older build).
    Missing,
    /// Valid previously written boot state.
    Valid(BootState),
    /// Existing `store-boot-state` could not be read or parsed; fail safe by
    /// treating the prior shutdown as unclean and rotating `log_self.generation`.
    Corrupt,
}

fn read_boot_state(root: &Path) -> BootStateRead {
    match crate::private_file::read(&root.join(BOOT_STATE_FILE), "store boot state") {
        Ok(None) => BootStateRead::Missing,
        Ok(Some(bytes)) => match BootState::parse(&bytes) {
            Some(state) => BootStateRead::Valid(state),
            None => BootStateRead::Corrupt,
        },
        Err(_) => BootStateRead::Corrupt,
    }
}

fn write_boot_state(root: &Path, state: &BootState) -> Result<()> {
    crate::private_file::write(
        &root.join(BOOT_STATE_FILE),
        &state.encode(),
        "store boot state",
    )
}

/// Opens the store's database at `path` with `flags`, holding `lock`, the
/// store's lock when this process holds one, for as long as the connection
/// is open. Every connection to the store's database opens here, so none
/// outlives the lock it was opened under.
pub fn connect(
    path: impl AsRef<Path>,
    flags: OpenFlags,
    lock: Option<StoreLock>,
) -> rusqlite::Result<StoreConnection> {
    Ok(StoreConnection {
        checkpointer: None,
        shutdown: None,
        auxiliary_writer: None,
        conn: Connection::open_with_flags(path, flags)?,
        lock,
    })
}

/// The parsed `threads` table in `THREADS_IN_ORDER` order. A refresh re-reads
/// only the rows `update_hook` saw change, and reloads the whole table after a
/// rollback, more than `THREAD_CACHE_DIRTY_LIMIT` changed rows, or another
/// connection's commit (`PRAGMA data_version`).
#[derive(Default)]
pub(crate) struct ThreadCache {
    dirty: Arc<parking_lot::Mutex<ThreadCacheDirty>>,
    cached: RefCell<Option<CachedThreads>>,
}

/// Changes to `threads` that `ThreadCache` has not read yet. Inside a
/// transaction a refresh reads them but keeps them, so a later
/// `ROLLBACK TO`, which calls no hook, is read back too.
#[derive(Clone, Default)]
struct ThreadCacheDirty {
    rowids: HashSet<i64>,
    full_reload: bool,
}

impl ThreadCacheDirty {
    fn mark(&mut self, rowid: i64) {
        if self.full_reload {
            return;
        }
        self.rowids.insert(rowid);
        if self.rowids.len() > THREAD_CACHE_DIRTY_LIMIT {
            self.invalidate_all();
        }
    }

    fn invalidate_all(&mut self) {
        self.full_reload = true;
        self.rowids.clear();
    }

    fn is_clean(&self) -> bool {
        !self.full_reload && self.rowids.is_empty()
    }
}

struct CachedThreads {
    version: i64,
    threads: Vec<Thread>,
    rowids: Vec<i64>,
    by_rowid: HashMap<i64, usize>,
}

const THREAD_CACHE_DIRTY_LIMIT: usize = 256;
const THREADS_IN_ORDER: &str =
    "SELECT rowid, body FROM threads ORDER BY json_extract(body,'$.position'),id";
const THREADS_BY_ROWID: &str =
    "SELECT rowid, body FROM threads WHERE rowid IN (SELECT value FROM json_each(?1))";

impl ThreadCache {
    /// Takes a `StoreConnection`, whose `Drop` clears these hooks.
    pub(crate) fn watch(conn: &mut StoreConnection) -> Result<Self> {
        let cache = Self::default();
        let dirty = cache.dirty.clone();
        // A bare `DELETE FROM threads` truncates without calling this hook; always delete by id.
        conn.update_hook(Some(
            move |_: rusqlite::hooks::Action, _: &str, table: &str, rowid: i64| {
                if table == "threads" {
                    dirty.lock().mark(rowid);
                }
            },
        ))?;
        let dirty = cache.dirty.clone();
        conn.rollback_hook(Some(move || dirty.lock().invalidate_all()))?;
        Ok(cache)
    }

    pub(crate) fn invalidate_all(&self) {
        self.dirty.lock().invalidate_all();
    }
}

impl CachedThreads {
    fn load(conn: &Connection, version: i64) -> Result<Self> {
        let mut entries = Vec::new();
        for row in conn
            .prepare_cached(THREADS_IN_ORDER)?
            .query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?
        {
            let (rowid, body) = row?;
            entries.push((rowid, parse_thread_row(rowid, &body)?));
        }
        Ok(Self::from_sorted(version, entries))
    }

    fn from_sorted(version: i64, entries: Vec<(i64, Thread)>) -> Self {
        let (rowids, threads): (Vec<i64>, Vec<Thread>) = entries.into_iter().unzip();
        let by_rowid = rowids
            .iter()
            .enumerate()
            .map(|(index, &rowid)| (rowid, index))
            .collect();
        Self {
            version,
            threads,
            rowids,
            by_rowid,
        }
    }

    /// Re-reads `dirty` rows, sorting again only when one came, went, or
    /// changed its `(position, id)`.
    fn apply(mut self, conn: &Connection, dirty: Vec<i64>) -> Result<Self> {
        if dirty.is_empty() {
            return Ok(self);
        }
        let mut fetched = HashMap::with_capacity(dirty.len());
        for row in conn
            .prepare_cached(THREADS_BY_ROWID)?
            .query_map([serde_json::to_string(&dirty)?], |row| {
                Ok((row.get(0)?, row.get::<_, String>(1)?))
            })?
        {
            let (rowid, body): (i64, String) = row?;
            fetched.insert(rowid, parse_thread_row(rowid, &body)?);
        }
        let mut reorder = false;
        let mut removed = HashSet::new();
        for rowid in dirty {
            match (self.by_rowid.get(&rowid).copied(), fetched.remove(&rowid)) {
                (Some(index), Some(thread)) => {
                    let old = &self.threads[index];
                    reorder |= (old.position, &old.id) != (thread.position, &thread.id);
                    self.threads[index] = thread;
                }
                (Some(_), None) => {
                    removed.insert(rowid);
                    reorder = true;
                }
                (None, Some(thread)) => {
                    self.rowids.push(rowid);
                    self.threads.push(thread);
                    reorder = true;
                }
                (None, None) => {}
            }
        }
        if !reorder {
            return Ok(self);
        }
        let mut entries: Vec<(i64, Thread)> = self
            .rowids
            .into_iter()
            .zip(self.threads)
            .filter(|(rowid, _)| !removed.contains(rowid))
            .collect();
        entries.sort_unstable_by(|(_, a), (_, b)| {
            (a.position, a.id.as_str()).cmp(&(b.position, b.id.as_str()))
        });
        Ok(Self::from_sorted(self.version, entries))
    }
}

fn parse_thread_row(rowid: i64, body: &str) -> Result<Thread> {
    serde_json::from_str(body).with_context(|| format!("parsing threads row {rowid}"))
}

/// Logs how long each step of a startup pass takes, as `startup step` info
/// lines, so a slow launch names its offender.
pub struct Stopwatch {
    pass: &'static str,
    started: Instant,
    last: Instant,
    slowest: (String, u128),
}

impl Stopwatch {
    pub fn start(pass: &'static str) -> Self {
        let now = Instant::now();
        Self {
            pass,
            started: now,
            last: now,
            slowest: (String::new(), 0),
        }
    }

    pub fn lap(&mut self, step: &str) {
        let now = Instant::now();
        let ms = (now - self.last).as_millis();
        info!(pass = self.pass, step, ms, "startup step");
        if ms >= self.slowest.1 {
            self.slowest = (step.to_owned(), ms);
        }
        self.last = now;
    }

    pub fn finish(self) {
        warn!(
            pass = self.pass,
            ms = self.started.elapsed().as_millis(),
            slowest_step = self.slowest.0,
            slowest_ms = self.slowest.1,
            "startup pass"
        );
    }
}

pub(crate) const JOURNAL_SIZE_LIMIT: i64 = 64 << 20;
/// Overrides the main connection's SQLite page cache, in MiB, clamped to
/// 16..=4096; each read-only connection gets a quarter.
const SQLITE_CACHE_MIB_ENV: &str = "RIVER_PILOT_SQLITE_CACHE_MIB";

/// Per-connection SQLite page cache budgets in KiB. SQLite allocates them
/// lazily as pages are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CacheSizes {
    pub(crate) writer_kib: i64,
    pub(crate) reader_kib: i64,
}

static CACHE_SIZES: std::sync::LazyLock<CacheSizes> = std::sync::LazyLock::new(|| {
    let sizes = cache_sizes(
        crate::machine_memory::physical(),
        std::env::var(SQLITE_CACHE_MIB_ENV).ok().as_deref(),
    );
    info!(
        writer_kib = sizes.writer_kib,
        reader_kib = sizes.reader_kib,
        "sqlite page cache budgets"
    );
    sizes
});

/// `PRAGMA cache_size` for the main read/write connection; negative values
/// are KiB.
pub(crate) fn writer_cache_size_kib() -> i64 {
    -CACHE_SIZES.writer_kib
}

/// `PRAGMA cache_size` for each read-only connection; negative values are
/// KiB.
pub(crate) fn reader_cache_size_kib() -> i64 {
    -CACHE_SIZES.reader_kib
}

/// Budgets scaled from physical memory: the writer gets `ram / 512` within
/// 64..=512 MiB and each read-only connection `ram / 2048` within 16..=128
/// MiB, the floors when the system will not say. An `override_mib` that
/// parses replaces both.
pub(crate) fn cache_sizes(ram_bytes: Option<u64>, override_mib: Option<&str>) -> CacheSizes {
    if let Some(raw) = override_mib {
        match raw.parse::<i64>() {
            Ok(mib) => {
                let clamped = mib.clamp(16, 4096);
                if clamped != mib {
                    warn!(
                        value = raw,
                        clamped, "{SQLITE_CACHE_MIB_ENV} is outside 16..=4096 MiB; clamped"
                    );
                }
                return CacheSizes {
                    writer_kib: clamped << 10,
                    reader_kib: (clamped << 10) / 4,
                };
            }
            Err(error) => {
                warn!(value = raw, %error, "ignoring {SQLITE_CACHE_MIB_ENV}: not a whole number of MiB")
            }
        }
    }
    let ram_kib = ram_bytes.map_or(0, |bytes| i64::try_from(bytes >> 10).unwrap_or(i64::MAX));
    CacheSizes {
        writer_kib: (ram_kib / 512).clamp(64 << 10, 512 << 10),
        reader_kib: (ram_kib / 2048).clamp(16 << 10, 128 << 10),
    }
}

/// `maintenance.task` key tracking the one-time online backfill of
/// `thread_unread_items` on upgraded stores.
pub(crate) const THREAD_UNREAD_ITEMS_BACKFILL: &str = "thread_unread_items_backfill";

/// The current time as the store writes it, `2026-11-22T19:40:53.785Z`,
/// read without a connection, so it never waits for the store lock.
pub fn utc_now() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// The most deleted items an `items_since` answer names in `gone`, and
/// the most a replica asks it to confirm.
pub(crate) const GONE: usize = 4096;

/// How far behind the log's head a `gone_after` cursor may be: past it the
/// log entries to read outnumber the ids a thread has.
const GONE_BEHIND: i64 = 250_000;

/// The threads of this host a hub lacks after a cursor (`Store::threads_since`).
pub struct ThreadsSince {
    /// Its own threads whose rows changed, as a snapshot lists them.
    pub threads: Vec<Thread>,
    /// Its own threads deleted since.
    pub deleted: Vec<String>,
    /// Threads it holds a changed row of and does not own. One that moved
    /// to another host is among them.
    pub others: Vec<String>,
    /// Owned threads whose `items` table changed after the cursor, so a hub
    /// need not run `items_since` for unchanged replicas.
    pub item_changed: Vec<String>,
    /// How many threads it has, these and the unchanged ones.
    pub count: i64,
    /// The log seq the rows are current to.
    pub through: i64,
}

pub(crate) struct ThreadsSinceChanges {
    pub changed: Vec<(String, Option<bool>)>,
    pub item_changed: Vec<String>,
}

/// A thread's turn state as an idle status event leaves it (`Store::event`):
/// no active turn, no running tools, not compacting.
fn without_turn(mut thread: Thread) -> Thread {
    thread.compacting = false;
    thread.running_tools.clear();
    thread.waiting_on_tools = false;
    thread.active_turn = false;
    thread
}

impl Store {
    /// Opens the store at `root`, holding no lock: for a process that
    /// takes none, or a test.
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_with(root, None)
    }

    /// Opens the store at `root` holding `lock`, its lock, which this
    /// process took: every connection to the database holds it, and it goes
    /// once the last has closed.
    pub fn open_locked(root: &Path, lock: StoreLock) -> Result<Self> {
        Self::open_with(root, Some(lock))
    }

    fn open_with(root: &Path, lock: Option<StoreLock>) -> Result<Self> {
        Self::open_with_options(
            root,
            lock,
            WalCheckpointPolicy::production(),
            BootIdentity::current(),
        )
    }

    #[cfg(test)]
    pub(crate) fn open_with_checkpoint_policy(
        root: &Path,
        policy: WalCheckpointPolicy,
    ) -> Result<Self> {
        Self::open_with_options(root, None, policy, BootIdentity::current())
    }

    #[cfg(test)]
    pub(crate) fn open_with_boot_identity(root: &Path, boot: Option<BootIdentity>) -> Result<Self> {
        Self::open_with_options(root, None, WalCheckpointPolicy::production(), boot)
    }

    #[cfg(test)]
    pub(crate) fn open_with_checkpoint_policy_and_boot(
        root: &Path,
        policy: WalCheckpointPolicy,
        boot: Option<BootIdentity>,
    ) -> Result<Self> {
        Self::open_with_options(root, None, policy, boot)
    }

    fn open_with_options(
        root: &Path,
        lock: Option<StoreLock>,
        checkpoint_policy: WalCheckpointPolicy,
        current_boot: Option<BootIdentity>,
    ) -> Result<Self> {
        let mut watch = Stopwatch::start("store open");
        fs_err::create_dir_all(root)?;
        crate::modules::on_before_store_open(root)?;
        let fresh = !root.join("threads.sqlite").try_exists()?;
        let wal_file = wal_path_for(&root.join("threads.sqlite"));
        // Capture whether a crashed predecessor on the same boot left unsynced
        // WAL frames in `threads.sqlite-wal` before opening SQLite.
        let inherited_wal = !fresh && std::fs::metadata(&wal_file).is_ok_and(|m| m.len() > 0);
        let prior_boot = if fresh {
            BootStateRead::Missing
        } else {
            read_boot_state(root)
        };
        let needs_generation_rotation = match (&prior_boot, &current_boot) {
            (BootStateRead::Corrupt, _) => {
                warn!(
                    "store-boot-state was corrupt or unreadable; rotating log generation fail-safe"
                );
                true
            }
            (BootStateRead::Valid(prev), None) if !prev.clean => {
                warn!(
                    "store-boot-state was open and current OS boot identity is unavailable; rotating log generation fail-safe"
                );
                true
            }
            (BootStateRead::Valid(prev), Some(curr))
                if !prev.clean && !prev.boot.same_boot(curr) =>
            {
                warn!(
                    "store reopened after an unclean OS reboot; forgot change log and rotated generation so peers resync cleanly"
                );
                true
            }
            _ => false,
        };
        let mut conn = connect(root.join("threads.sqlite"), OpenFlags::default(), lock)
            .context("opening thread database")?;
        conn.busy_timeout(DEFAULT_BUSY_TIMEOUT)?;
        // Keep hot B-tree pages in SQLite's page cache and spill temp B-trees
        // and sorts to RAM instead of disk. `PRAGMA mmap_size` is intentionally
        // left at 0 because River Pilot stores can live on NFS/networked
        // filesystems where mmap I/O errors raise unrecoverable SIGBUS, and
        // local OSes already cache hot file pages in the unified buffer cache.
        conn.pragma_update(None, "cache_size", writer_cache_size_kib())?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        if fresh {
            // Before the first table: a new store returns the pages archived
            // events leave a step at a time (`Store::reclaim_cold_pages`). An
            // existing store keeps its mode, which only a whole `VACUUM` changes.
            conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        }
        conn.pragma_update(None, "wal_autocheckpoint", 0)?;
        conn.pragma_update(None, "journal_size_limit", JOURNAL_SIZE_LIMIT)?;
        // On macOS APFS, enable `checkpoint_fullfsync = ON` so clean-shutdown,
        // upgrade-drain, and periodic checkpoints issue `F_FULLFSYNC` instead
        // of plain `fsync()`, and enable `fullfsync = ON` while operating in
        // `synchronous=FULL` (the unclean-reboot rotation transaction and any
        // `FULL` fallback path). `fullfsync` is cleared only once `NORMAL` is
        // armed below.
        #[cfg(target_os = "macos")]
        {
            conn.pragma_update(None, "checkpoint_fullfsync", true)?;
            conn.pragma_update(None, "fullfsync", true)?;
        }
        let journal_mode: String =
            conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        let wal_active = journal_mode.eq_ignore_ascii_case("wal");
        if !wal_active {
            warn!(%journal_mode, "SQLite WAL mode unavailable; retaining synchronous=FULL");
        }
        // Always durably write and flush `store-boot-state = (current_boot,
        // open)` before arming `synchronous=NORMAL` (even when a same-boot
        // `open` marker is already readable, since an earlier startup could
        // have been killed between rename and directory/NTFS flush). When
        // `needs_generation_rotation` is true, retain `synchronous=FULL` and
        // preserve the prior/corrupt `store-boot-state` on disk until
        // `log::forget(&tx)` commits durably below.
        let mut armed_boot: Option<BootIdentity> = None;
        if wal_active && !needs_generation_rotation {
            if let Some(boot) = current_boot.clone() {
                match write_boot_state(
                    root,
                    &BootState {
                        boot: boot.clone(),
                        clean: false,
                    },
                ) {
                    Ok(()) => {
                        #[cfg(target_os = "macos")]
                        conn.pragma_update(None, "fullfsync", false)?;
                        conn.pragma_update(None, "synchronous", "NORMAL")?;
                        armed_boot = Some(boot);
                    }
                    Err(error) => {
                        warn!(
                            %error,
                            "could not persist open store boot state; retaining synchronous=FULL"
                        );
                    }
                }
            } else {
                warn!("could not determine OS boot identity; retaining synchronous=FULL");
            }
        }
        conn.pragma_update(None, "foreign_keys", true)?;
        {
            let tx = conn.write_transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS directory(id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS directory_order ON directory(coalesce(json_extract(body,'$.placement')='retired',0), coalesce(json_extract(body,'$.position'),0), id);
            CREATE TABLE IF NOT EXISTS turns(thread_id TEXT NOT NULL, seq INTEGER NOT NULL, through INTEGER NOT NULL, items INTEGER NOT NULL, shown INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(thread_id,seq));
            CREATE TABLE IF NOT EXISTS turns_through(thread_id TEXT PRIMARY KEY, through INTEGER NOT NULL, generation TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS thread_answers_items(thread_id TEXT NOT NULL, item_id TEXT NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL, eligible INTEGER NOT NULL, unacked INTEGER NOT NULL, paired_user_id TEXT, extra_paired_ids TEXT, PRIMARY KEY(thread_id,item_id));
            CREATE INDEX IF NOT EXISTS thread_answers_items_seq ON thread_answers_items(thread_id,seq DESC);
            CREATE INDEX IF NOT EXISTS thread_answers_items_eligible ON thread_answers_items(thread_id,seq DESC) WHERE eligible=1;
            CREATE INDEX IF NOT EXISTS thread_answers_items_unacked ON thread_answers_items(thread_id,seq DESC) WHERE eligible=1 AND unacked=1;
            CREATE INDEX IF NOT EXISTS thread_answers_items_paired ON thread_answers_items(thread_id,paired_user_id) WHERE paired_user_id IS NOT NULL;
            CREATE INDEX IF NOT EXISTS thread_answers_items_extra ON thread_answers_items(thread_id) WHERE extra_paired_ids IS NOT NULL;
            CREATE TABLE IF NOT EXISTS thread_answers_through(thread_id TEXT PRIMARY KEY, through INTEGER NOT NULL, moves INTEGER NOT NULL DEFAULT 0, generation TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS items(thread_id TEXT REFERENCES threads(id), id TEXT, body TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY(thread_id,id));
            CREATE TABLE IF NOT EXISTS queued_messages(id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')), thread_id TEXT REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS journal(id INTEGER PRIMARY KEY, at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')), thread_id TEXT REFERENCES threads(id), kind TEXT NOT NULL, text TEXT NOT NULL, data TEXT NOT NULL, source TEXT UNIQUE);
            CREATE TABLE IF NOT EXISTS workspaces(id INTEGER PRIMARY KEY, thread_id TEXT REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS artifacts(id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS artifact_revisions(id TEXT REFERENCES artifacts(id), revision INTEGER, body TEXT NOT NULL, PRIMARY KEY(id,revision));
            CREATE TABLE IF NOT EXISTS artifact_shares(id TEXT PRIMARY KEY, host TEXT NOT NULL, thread_id TEXT, provider TEXT NOT NULL, source_key TEXT NOT NULL, target_kind TEXT NOT NULL, target_ref TEXT NOT NULL, canonical_path TEXT, resolution_cwd TEXT, title TEXT NOT NULL, remote_id TEXT, url TEXT NOT NULL DEFAULT '', audience_kind TEXT NOT NULL, audience_label TEXT NOT NULL DEFAULT '', audience_json TEXT NOT NULL DEFAULT '[]', live_sync INTEGER NOT NULL DEFAULT 0, revision INTEGER NOT NULL DEFAULT 0, sha256 TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, revoked_at_ms INTEGER, revoke_generation INTEGER NOT NULL DEFAULT 0, upload_in_flight INTEGER NOT NULL DEFAULT 0, audience_change_in_flight INTEGER NOT NULL DEFAULT 0, updated_at TEXT NOT NULL, upload_uncertain INTEGER NOT NULL DEFAULT 0, confirmed_paths TEXT NOT NULL DEFAULT '[]', edit_waits INTEGER NOT NULL DEFAULT 0, images_json TEXT NOT NULL DEFAULT '', moderation_state TEXT NOT NULL DEFAULT '');
            -- Local-only, non-secret per-provider share state (owner bindings, remote IDs,
            -- revision watermarks) carried through snapshot/restore with artifact_shares;
            -- never store OAuth tokens, API keys, or other credentials here (`log::LOCAL`).
            CREATE TABLE IF NOT EXISTS share_provider_state(provider TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS milestones(id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS milestone_revisions(id TEXT REFERENCES milestones(id), revision INTEGER, body TEXT NOT NULL, PRIMARY KEY(id,revision));
            CREATE TABLE IF NOT EXISTS prs(id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS pr_preview_cache(url TEXT PRIMARY KEY, kind TEXT NOT NULL, body TEXT NOT NULL, checked_at TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS pr_preview_cache_checked ON pr_preview_cache(checked_at);
            CREATE TABLE IF NOT EXISTS human_decisions(id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS human_decisions_url ON human_decisions(json_extract(body,'$.url'));
            CREATE TABLE IF NOT EXISTS repo_urls(id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS warps(id TEXT PRIMARY KEY, body TEXT NOT NULL);
            -- The warps a shared daemon owns, and those it dissolved, by its host id:
            -- a warp's body also names its owner, but an older build or a peer
            -- may write the body again without it.
            CREATE TABLE IF NOT EXISTS shared_warps(warp_id TEXT PRIMARY KEY, host_id TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS shared_dissolved_warps(warp_id TEXT PRIMARY KEY, host_id TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dissolved_warps(id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS warp_budgets(
                warp_id TEXT PRIMARY KEY,
                limit_tokens INTEGER NOT NULL CHECK(limit_tokens >= 1 AND limit_tokens <= 1000000000000),
                used_tokens INTEGER NOT NULL DEFAULT 0 CHECK(used_tokens >= 0 AND used_tokens <= 1000000000000),
                spent_at TEXT,
                created_at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                updated_at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            );
            CREATE TABLE IF NOT EXISTS kill_receipts(thread_id TEXT NOT NULL, kill TEXT NOT NULL, at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')), state TEXT NOT NULL DEFAULT 'pending', error TEXT, PRIMARY KEY(thread_id,kill));
            CREATE TABLE IF NOT EXISTS command_receipts(command TEXT PRIMARY KEY, author TEXT NOT NULL, name TEXT NOT NULL, digest TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'accepted', error TEXT, at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')));
            CREATE TABLE IF NOT EXISTS placement_undos(seq INTEGER PRIMARY KEY, token TEXT NOT NULL UNIQUE, thread_id TEXT NOT NULL, expires_at TEXT NOT NULL, body TEXT NOT NULL, journal_id INTEGER NOT NULL DEFAULT 0);
            CREATE INDEX IF NOT EXISTS placement_undos_thread ON placement_undos(thread_id, seq DESC);
            CREATE INDEX IF NOT EXISTS placement_undos_expires ON placement_undos(expires_at);
            CREATE TABLE IF NOT EXISTS deferred_retirements(token TEXT NOT NULL REFERENCES placement_undos(token) ON DELETE CASCADE, thread_id TEXT NOT NULL, PRIMARY KEY(token, thread_id));
            CREATE INDEX IF NOT EXISTS deferred_retirements_thread ON deferred_retirements(thread_id);
            CREATE TABLE IF NOT EXISTS requests(id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS peer_inbox(seq INTEGER PRIMARY KEY AUTOINCREMENT, recipient TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL, consumed INTEGER NOT NULL DEFAULT 0);
            -- Phones' push tokens, from before River Pilot stopped sending pushes. A build
            -- from before then recreates them empty.
            DROP TABLE IF EXISTS push_devices;
            DROP TABLE IF EXISTS fcm_devices;
            CREATE TABLE IF NOT EXISTS paired_phones(id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS phone_direct_revocations(device TEXT PRIMARY KEY, revoked_at INTEGER NOT NULL);
            CREATE TRIGGER IF NOT EXISTS phone_direct_revocations_on_delete
            AFTER DELETE ON paired_phones
            BEGIN
                INSERT INTO phone_direct_revocations(device, revoked_at)
                VALUES(OLD.id, CAST(strftime('%s','now') AS INTEGER))
                ON CONFLICT(device) DO NOTHING;
            END;
            CREATE TABLE IF NOT EXISTS team_conversations(agent TEXT NOT NULL, conversation TEXT NOT NULL, thread_id TEXT NOT NULL REFERENCES threads(id), PRIMARY KEY(agent, conversation));
            -- The removed intentions board's record of posting threads. A build from
            -- before the removal recreates it empty.
            DROP TABLE IF EXISTS intention_threads;
            CREATE TABLE IF NOT EXISTS maintenance(task TEXT PRIMARY KEY, through INTEGER NOT NULL, done INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS team_outbox(seq INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS process_samples(seq INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS daemon_ran(singleton INTEGER PRIMARY KEY CHECK(singleton=1), at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS peers(host_id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS peer_cursors(host TEXT PRIMARY KEY, generation TEXT NOT NULL, seq INTEGER NOT NULL, flags TEXT);
            CREATE TABLE IF NOT EXISTS replica_complete(thread_id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS replica_through(host TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS replica_gone(thread_id TEXT PRIMARY KEY, generation TEXT NOT NULL, seq INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS replica_inbox(thread_id TEXT PRIMARY KEY, pending INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS peer_outbox(id TEXT PRIMARY KEY, to_host TEXT NOT NULL, body TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')));
            CREATE INDEX IF NOT EXISTS peer_outbox_host ON peer_outbox(to_host,created_at);
            CREATE TABLE IF NOT EXISTS image_captures(thread_id TEXT NOT NULL, ref_path TEXT NOT NULL, cwd TEXT NOT NULL, canonical_path TEXT NOT NULL, capture_name TEXT NOT NULL, captured_at TEXT NOT NULL, PRIMARY KEY(thread_id, ref_path, cwd));
            CREATE INDEX IF NOT EXISTS image_captures_canonical ON image_captures(canonical_path);
            CREATE INDEX IF NOT EXISTS image_captures_ref ON image_captures(ref_path, cwd);
            INSERT OR IGNORE INTO maintenance(task, through, done)
            SELECT 'image_captures_cutoff', coalesce(max(rowid), 0), 1 FROM items;",
            )?;
            space_retired_positions_conn(&tx)?;
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS threads_host ON threads(json_extract(body,'$.host'));
            CREATE INDEX IF NOT EXISTS threads_host_id ON threads(json_extract(body,'$.host'), id);
            CREATE INDEX IF NOT EXISTS threads_position ON threads(json_extract(body,'$.position'));
            CREATE INDEX IF NOT EXISTS requests_thread ON requests(thread_id);
            CREATE INDEX IF NOT EXISTS prs_via ON prs(json_extract(body,'$.via')) WHERE json_extract(body,'$.via') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS prs_open_id ON prs(id ASC) WHERE json_extract(body,'$.state')='OPEN';
            CREATE INDEX IF NOT EXISTS prs_checked_id ON prs(COALESCE(json_extract(body,'$.lastCheckedAt'),'') DESC, id ASC);
            CREATE INDEX IF NOT EXISTS prs_open_checked_id ON prs(COALESCE(json_extract(body,'$.lastCheckedAt'),'') DESC, id ASC) WHERE json_extract(body,'$.state')='OPEN';
            CREATE INDEX IF NOT EXISTS requests_pending_by_thread ON requests(thread_id) WHERE json_extract(body,'$.state')!='completed';
            CREATE INDEX IF NOT EXISTS requests_external_team ON requests(id) WHERE json_extract(body,'$.caller.kind')='external_team';
            CREATE INDEX IF NOT EXISTS requests_external_team_caller_thread ON requests(thread_id) WHERE json_extract(body,'$.caller.kind')='external_team';
            CREATE INDEX IF NOT EXISTS requests_external_team_resumable ON requests(thread_id, id) WHERE json_extract(body,'$.externalTeamCaller') IS NOT NULL AND COALESCE(json_extract(body,'$.outcome'),'') NOT IN ('replied','retired');
            CREATE INDEX IF NOT EXISTS requests_external_team_finished_thread ON requests(thread_id) WHERE json_extract(body,'$.externalTeamCaller') IS NOT NULL AND COALESCE(json_extract(body,'$.outcome'),'') IN ('replied','retired');
            CREATE INDEX IF NOT EXISTS requests_external_team_undelivered ON requests(id) WHERE json_extract(body,'$.externalReplyDelivered')=0 AND COALESCE(json_extract(body,'$.outcome'),'')!='canceled' AND COALESCE(json_extract(body,'$.externalTeamCaller.requestId'),'')!='';
            CREATE INDEX IF NOT EXISTS requests_outstanding_peers ON requests(json_extract(body,'$.caller.thread')) WHERE json_extract(body,'$.caller.kind')='thread' AND json_extract(body,'$.state')!='completed';
            CREATE INDEX IF NOT EXISTS requests_caller_thread ON requests(json_extract(body,'$.caller.thread'));
            CREATE INDEX IF NOT EXISTS threads_parent ON threads(json_extract(body,'$.parent'));
            CREATE INDEX IF NOT EXISTS peer_inbox_from ON peer_inbox(json_extract(body,'$.from')) WHERE json_extract(body,'$.kind')!='watch';
            CREATE INDEX IF NOT EXISTS peer_inbox_pending ON peer_inbox(recipient,consumed,seq);
            CREATE INDEX IF NOT EXISTS peer_inbox_unconsumed_from ON peer_inbox(json_extract(body,'$.from')) WHERE consumed=0;
            CREATE UNIQUE INDEX IF NOT EXISTS peer_inbox_id ON peer_inbox(json_extract(body,'$.id'));
            CREATE INDEX IF NOT EXISTS items_active_alerts ON items(thread_id) WHERE json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved';
            CREATE INDEX IF NOT EXISTS items_pending_approvals ON items(thread_id) WHERE json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending';
            CREATE INDEX IF NOT EXISTS items_questions ON items(thread_id,seq) WHERE json_extract(body,'$.kind')='question';
            CREATE INDEX IF NOT EXISTS journal_thread ON journal(thread_id,id);
            CREATE INDEX IF NOT EXISTS journal_kind_thread ON journal(kind,thread_id);
            CREATE INDEX IF NOT EXISTS events_thread ON events(thread_id,seq);
            CREATE INDEX IF NOT EXISTS workspaces_cwd ON workspaces(json_extract(body,'$.cwd'));
            CREATE INDEX IF NOT EXISTS events_kind_thread ON events(json_extract(body,'$.kind'),thread_id);
            CREATE INDEX IF NOT EXISTS thread_sleep_deadline ON threads(json_extract(body,'$.sleep.until')) WHERE json_extract(body,'$.sleep.pending')=0 AND json_extract(body,'$.status')='idle';
            CREATE INDEX IF NOT EXISTS threads_sleep_until ON threads(json_extract(body,'$.sleep.until')) WHERE json_extract(body,'$.sleep.until') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS threads_busy_tick ON threads(json_extract(body,'$.persistent.busyTick')) WHERE json_extract(body,'$.persistent.busyTick') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS threads_reminder_until ON threads(json_extract(body,'$.reminder.until')) WHERE json_extract(body,'$.reminder.until') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS threads_nudge_due ON threads(json_extract(body,'$.nudge.due')) WHERE json_extract(body,'$.nudge.due') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS threads_waiting_for ON threads(json_extract(body,'$.waitingFor.thread')) WHERE json_extract(body,'$.waitingFor.thread') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS threads_deleted ON threads(id) WHERE json_extract(body,'$.deleted')=1;
            CREATE INDEX IF NOT EXISTS threads_unread ON threads(id) WHERE json_extract(body,'$.unread')=1 AND json_extract(body,'$.placement')!='retired';
            CREATE INDEX IF NOT EXISTS threads_flagged ON threads(id) WHERE json_type(body,'$.flags')='array' AND json_array_length(body,'$.flags')>0;
            CREATE TABLE IF NOT EXISTS flagged_deletions(seq INTEGER PRIMARY KEY AUTOINCREMENT, host TEXT NOT NULL, thread_id TEXT NOT NULL, flags TEXT NOT NULL DEFAULT '[]', at INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS flagged_deletions_host_seq ON flagged_deletions(host, seq);
            CREATE TABLE IF NOT EXISTS purged_threads(thread_id TEXT PRIMARY KEY);
            -- Local-only monotonic record of explicitly locked `no_trace` thread
            -- IDs (`log::LOCAL`), surviving older-build rewrites of `threads.body`.
            CREATE TABLE IF NOT EXISTS thread_trace(thread_id TEXT PRIMARY KEY);
            -- Local-only record of the last sharing account `sub` (`log::LOCAL`),
            -- so switching accounts bulk-locks existing threads in one durable tx.
            CREATE TABLE IF NOT EXISTS trace_account(account_name TEXT PRIMARY KEY, subject TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS workspaces_thread ON workspaces(thread_id);
            CREATE INDEX IF NOT EXISTS artifacts_thread ON artifacts(thread_id);
            CREATE INDEX IF NOT EXISTS artifact_shares_thread ON artifact_shares(thread_id);
            CREATE INDEX IF NOT EXISTS artifact_shares_state ON artifact_shares(state);
            CREATE INDEX IF NOT EXISTS artifact_shares_source ON artifact_shares(provider, source_key);
            CREATE INDEX IF NOT EXISTS milestones_thread ON milestones(thread_id);
            CREATE INDEX IF NOT EXISTS prs_thread ON prs(thread_id);
            CREATE INDEX IF NOT EXISTS prs_lower_id ON prs(lower(id));
            CREATE INDEX IF NOT EXISTS queued_messages_thread ON queued_messages(thread_id);
            CREATE INDEX IF NOT EXISTS team_conversations_thread ON team_conversations(thread_id);",
            )?;
            let (page_size, page_count, freelist_count): (i64, i64, i64) = tx.query_row(
                "SELECT * FROM pragma_page_size, pragma_page_count, pragma_freelist_count",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            info!(
                file_mb = page_size * page_count / 1_000_000,
                free_mb = page_size * freelist_count / 1_000_000,
                "thread database size"
            );
            watch.lap("schema");
            crate::placement_undo::invalidate_legacy_moves(&tx)?;
            Self::daily_schema(&tx)?;
            Self::watch_schema(&tx)?;
            Self::staff_schema(&tx)?;
            Self::needs_schema(&tx)?;
            watch.lap("daily, watch, needs schema");
            crate::status_board::schema(&tx)?;
            watch.lap("status board indexes");
            crate::search::schema(&tx)?;
            tx.execute_batch(crate::events_archive::SCHEMA)?;
            Self::add_peer_cursors_flags(&tx)?;
            Self::add_artifact_shares_columns(&tx)?;
            tx.execute_batch(crate::turn_rows::ITEMS_MOVED)?;
            tx.execute_batch(crate::records::ITEMS_CHANGES)?;
            tx.execute_batch(crate::records::THREAD_STATS_SCHEMA)?;
            crate::records::ensure_latest_items_schema(&tx)?;
            crate::records::seed_latest_items_backfill(&tx)?;
            ensure_unread_items_schema(&tx)?;
            seed_unread_items_backfill(&tx)?;
            let has_stats_marker: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM maintenance WHERE task=?1)",
                [crate::records::THREAD_STATS_BACKFILL],
                |row| row.get(0),
            )?;
            if !has_stats_marker {
                let max_seq: i64 =
                    tx.query_row("SELECT coalesce(max(seq), 0) FROM events", [], |row| {
                        row.get(0)
                    })?;
                let done = i64::from(max_seq == 0);
                tx.execute(
                    "INSERT INTO maintenance(task, through, done) VALUES(?1, ?2, ?3)",
                    params![crate::records::THREAD_STATS_BACKFILL, max_seq, done],
                )?;
            }
            // Daily replaced warp boards. Warps lose their board switch; the
            // board's cards (`board_cards`, `board_files`) and stored files
            // (`<data>/boards`) stay where they were, unused, so nothing the user
            // put on a board is lost.
            tx.execute(
                "UPDATE warps SET body=json_remove(body,'$.board') WHERE json_type(body,'$.board') IS NOT NULL",
                [],
            )?;
            tx.execute_batch("CREATE TABLE IF NOT EXISTS welcome(singleton INTEGER PRIMARY KEY CHECK(singleton=1), thread_id TEXT, initialized INTEGER NOT NULL, dismissed INTEGER NOT NULL)")?;
            tx.execute(
                "INSERT OR IGNORE INTO welcome VALUES(1,?1,?2,?2)",
                params![fresh.then(|| Uuid::new_v4().to_string()), !fresh],
            )?;
            tx.execute(
                "UPDATE welcome SET dismissed=1 WHERE singleton=1 AND dismissed=0 AND EXISTS(SELECT 1 FROM events WHERE json_extract(body,'$.kind')='usage' AND json_extract(body,'$.estimated')=0)",
                [],
            )?;
            tx.commit()?;
        }
        let threads = ThreadCache::watch(&mut conn)?;
        let host = host_id(root, &conn)?;
        conn.execute("DELETE FROM local_host", [])?;
        conn.execute("INSERT INTO local_host VALUES(?1)", [&host])?;
        let store_id = next_store_id();
        install_privacy_epoch_triggers(&conn, &host, store_id)?;
        let mut store = Self {
            threads,
            conn,
            root: root.to_path_buf(),
            archive: root.join("archive"),
            archived: std::collections::HashMap::new(),
            archived_at: std::collections::HashMap::new(),
            viewing: None,
            host,
            restart: None,
            watch_outbox: Vec::new(),
            settled_outbox: None,
            needs_outbox: RefCell::default(),
            pending_share_revokes: RefCell::default(),
            nudge_after_secs: crate::config::Nudge::default().after_secs(),
            ticks: crate::config::Ticks::default(),
            background_replies: crate::config::BackgroundReplies::default(),
            replicas: Arc::default(),
            shared_pin_epochs: Arc::default(),
            boot_tail_key: Arc::new(crate::sync::BootTailKey::random()),
            store_id,
            live_running: LiveRunningItems::default(),
        };
        watch.lap("daily, watch, welcome schema");
        let last_activity: Option<String> =
            store.conn.query_row(LAST_ACTIVITY, [], |row| row.get(0))?;
        watch.lap("last activity");
        store
            .resolve_cached_needs_prs()
            .context("Resolving PR-backed needs from cached PR state")?;
        watch.lap("needs PR resolution");
        store
            .migrate_startup_indexes()
            .context("Migrating thread timestamps and startup indexes")?;
        store
            .sync_flag_schema_version()
            .context("Syncing thread flag schema version")?;
        store
            .reload_flagged_threads_cache()
            .context("Loading flagged thread cache")?;
        watch.lap("startup indexes");
        {
            let tx = store.conn.write_transaction()?;
            tx.execute(
                "UPDATE threads SET body=json_set(body,'$.host',CASE WHEN json_extract(body,'$.movedTo.pending')=1 THEN ?1 ELSE coalesce(nullif(json_extract(body,'$.movedTo.host'),''),?1) END) WHERE coalesce(json_extract(body,'$.host'),'')=''",
                [&store.host],
            )?;
            crate::action::clean_logged_addresses(&tx).context("Cleaning the log of changes")?;
            tx.execute_batch(crate::log::MARKS_SCHEMA)?;
            crate::log::schema(&tx, &store.host).context("Creating the change log")?;
            if needs_generation_rotation {
                // An unclean shutdown across an OS reboot (or a corrupt boot
                // marker) may have rolled back up to <= 10 s of uncheckpointed
                // `synchronous=NORMAL` WAL commits; forgetting the superseded
                // log clears `log`, rotates `log_self.generation` (preserving
                // `sqlite_sequence`), and keeps `log_threads_latest` /
                // `log_items_latest` consistent so peers and windows cleanly
                // rebase.
                crate::log::forget(&tx).context("Forgetting change log after unclean OS reboot")?;
            }
            crate::log::seed_latest_backfill(&tx).context("Seeding online change-log backfill")?;
            tx.execute_batch(&crate::replica::unconfirmed_schema())?;
            tx.execute_batch(crate::replica::GONE_UNCONFIRMED_SCHEMA)?;
            tx.execute_batch(crate::replica::FETCH_SCHEMA)?;
            tx.execute(
                "DELETE FROM flagged_deletions WHERE at < ?1",
                [chrono::Utc::now().timestamp() - 86_400],
            )?;
            tx.execute_batch(crate::replica::REFRESH_SCHEMA)?;
            tx.commit()?;
        }
        if wal_active && matches!(prior_boot, BootStateRead::Corrupt) {
            // Corrupt/unreadable boot marker: run a full
            // `PRAGMA wal_checkpoint(TRUNCATE)` under `synchronous=FULL` (and
            // `fullfsync=ON` on macOS) before arming `NORMAL`, so any
            // preexisting WAL frames are freshly flushed into `threads.sqlite`.
            let (busy, log, moved): (i64, i64, i64) = store
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .context("recovering WAL via wal_checkpoint(TRUNCATE) after corrupt boot state")?;
            if busy != 0 || log < 0 || moved < 0 || (log > 0 && moved < log) {
                warn!(
                    busy,
                    log, moved, "partial WAL TRUNCATE recovery after corrupt boot state"
                );
            }
        }
        watch.lap("replica refresh index");
        let tracker = if wal_active {
            let checkpointer = WalCheckpointer::start(
                root.join("threads.sqlite"),
                store.conn.lock(),
                checkpoint_policy,
            )?;
            let tracker = checkpointer.tracker.clone();
            let notifier = checkpointer.notifier();
            crate::log::watch_commits_with(&mut store.conn, notifier.clone().into_hook())?;
            let wal_non_empty = std::fs::metadata(&wal_file).is_ok_and(|m| m.len() > 0);
            if inherited_wal || wal_non_empty {
                // Mark dirty when startup commits or a crashed predecessor on
                // the same boot left non-empty WAL frames on disk, so the
                // background checkpointer flushes them within its bounded
                // window even if this process makes zero writes.
                notifier.mark_dirty();
            }
            store.conn.checkpointer = Some(checkpointer);
            Some(tracker)
        } else {
            None
        };
        // If `needs_generation_rotation` deferred arming `synchronous=NORMAL`
        // until after `log::forget(&tx)` committed durably under `FULL` (with
        // `fullfsync=ON` on macOS), write `store-boot-state = (current_boot,
        // open)` and switch to `NORMAL` now.
        if wal_active && armed_boot.is_none() && needs_generation_rotation {
            if let Some(boot) = current_boot {
                match write_boot_state(
                    root,
                    &BootState {
                        boot: boot.clone(),
                        clean: false,
                    },
                ) {
                    Ok(()) => {
                        #[cfg(target_os = "macos")]
                        store.conn.pragma_update(None, "fullfsync", false)?;
                        store.conn.pragma_update(None, "synchronous", "NORMAL")?;
                        armed_boot = Some(boot);
                    }
                    Err(error) => {
                        warn!(
                            %error,
                            "could not persist open store boot state; retaining synchronous=FULL"
                        );
                    }
                }
            } else {
                warn!("could not determine OS boot identity; retaining synchronous=FULL");
            }
        }
        if let (Some(boot), Some(tracker)) = (armed_boot, tracker) {
            store.conn.shutdown = Some(CleanShutdownTrack {
                root: root.to_path_buf(),
                boot,
                tracker,
            });
        }
        watch.lap("change log");
        store.conn.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS owned(id TEXT PRIMARY KEY); DELETE FROM owned;",
        )?;
        store.conn.execute(
            "INSERT INTO owned SELECT id FROM threads WHERE json_extract(body,'$.host')=?1",
            [&store.host],
        )?;
        store.conn.execute("UPDATE threads SET body=json_remove(body,'$.retry','$.compacting','$.runningTools','$.waitingOnTools') WHERE id IN owned AND (json_type(body,'$.retry') IS NOT NULL OR json_extract(body,'$.compacting')=1 OR json_type(body,'$.runningTools') IS NOT NULL OR json_extract(body,'$.waitingOnTools')=1)", [])?;
        // A result that became reviewable before deliveries had ids gets one
        // stable id, so its parent can acknowledge it; a replica keeps the
        // owner's copy. An acknowledged child names the delivery it accepted
        // instead, and is left alone.
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.delivery',lower(hex(randomblob(16)))) WHERE id IN owned AND json_extract(body,'$.delegation')='result_ready' AND json_extract(body,'$.parent') IS NOT NULL AND json_extract(body,'$.published') IS NULL AND json_extract(body,'$.delivery') IS NULL AND json_extract(body,'$.acknowledged') IS NULL",
            [],
        )?;
        store.reload_replica_owners()?;
        watch.lap("thread host and transient fields");
        store.seed_remembered_peers()?;
        watch.lap("remembered peers");
        store
            .repair_bare_documents()
            .context("Repairing documents saved as bare plan ids")?;
        watch.lap("bare document ids");
        store.migrate_peer_queue()?;
        watch.lap("peer queue migration");
        let reowned = store
            .migrate_pr_owners()
            .context("Re-owning delegated threads' PRs to their top-level ancestors")?;
        if reowned > 0 {
            info!(
                count = reowned,
                "re-owned delegated threads' PRs to their top-level ancestors"
            );
        }
        watch.lap("pr owner migration");
        let tx = store.conn.transaction()?;
        tx.execute(
            "WITH mid_turn(id) AS (
                SELECT id FROM threads WHERE id IN owned AND json_extract(body,'$.persistent') IS NULL
                    AND ((json_extract(body,'$.status') NOT IN ('idle','failed','killed')
                            AND NOT (json_extract(body,'$.status')='waiting' AND EXISTS(SELECT 1 FROM items WHERE items.thread_id=threads.id AND json_extract(items.body,'$.kind')='question' AND json_extract(items.body,'$.state')='pending' AND json_extract(items.body,'$.request.blocking') IS NOT 0)
                                AND NOT EXISTS(SELECT 1 FROM items WHERE items.thread_id=threads.id AND json_extract(items.body,'$.kind')='approval' AND json_extract(items.body,'$.state')='pending')))
                        OR id IN (SELECT thread_id FROM queued_messages WHERE json_extract(body,'$.state')='sending')))
            UPDATE threads SET body=json_set(
                CASE WHEN json_extract(body,'$.sleep.pending')=1 THEN json_remove(body,'$.sleep') ELSE body END,
                '$.queuePaused',json(CASE WHEN json_extract(body,'$.queuePaused')=1 OR id IN mid_turn THEN 'true' ELSE 'false' END),
                '$.retireOnIdle',json('false'))
                WHERE id IN owned AND ((json_extract(body,'$.queuePaused') IS NOT 1 AND id IN mid_turn)
                    OR json_extract(body,'$.retireOnIdle')=1
                    OR json_extract(body,'$.sleep.pending')=1)",
            [],
        )?;
        tx.execute("UPDATE queued_messages SET body=json_set(body,'$.state','queued') WHERE thread_id IN owned AND json_extract(body,'$.state')='sending'", [])?;
        tx.commit()?;
        watch.lap("queue pause and sleep reset");
        let mut restart = crate::sleep::Restart {
            at: store.now()?,
            down_secs: None,
            interrupted: Vec::new(),
        };
        restart.down_secs = last_activity
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
            .zip(chrono::DateTime::parse_from_rfc3339(&restart.at).ok())
            .map(|(last, now)| (now - last).num_seconds().max(0));
        let mut failures: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for thread in store.threads()? {
            // A thread that is not busy runs no turn. A build that settled a
            // thread left waiting on its question to Idle kept its turn
            // state; settle that as an idle status event would, without one.
            if store.owns(&thread)
                && !thread.status.busy()
                && !thread.deleted
                && (thread.active_turn
                    || thread.compacting
                    || thread.waiting_on_tools
                    || !thread.running_tools.is_empty())
            {
                store.save_thread(&without_turn(thread))?;
                continue;
            }
            if store.owns(&thread) && thread.status.busy() && !thread.deleted {
                // An earlier build left a thread that waits on its question
                // Waiting; this one never pauses, so it comes back idle, its
                // requests held by the question. A thread waiting on an
                // approval was mid-turn, question or not, and recovers as one.
                if thread.status == Status::Waiting
                    && store.pending_question(&thread.id)?.is_some()
                    && !store.conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM items INDEXED BY items_pending_approvals WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending')",
                        [&thread.id],
                        |row| row.get::<_, bool>(0),
                    )?
                {
                    // Its turn ended on the question: settle it as an idle status
                    // event would (`Store::event`), without the event.
                    store.save_thread(&without_turn(Thread {
                        status: Status::Idle,
                        ..thread
                    }))?;
                    continue;
                }
                let interrupted_at: Option<String> = store
                    .conn
                    .query_row(
                        "SELECT at FROM events WHERE thread_id=?1 ORDER BY seq DESC LIMIT 1",
                        [&thread.id],
                        |row| row.get(0),
                    )
                    .optional()?;
                // A thread that resumes keeps its requests active, so they
                // complete with its next reply; only one that will not
                // resume settles them now. A persistent thread resumes through
                // `resume_persistent`'s restart notice unless Stop paused it.
                let resumes = !(thread.persistent.is_some() && thread.queue_paused)
                    && crate::sleep::interrupted(&crate::model::Thread {
                        status: crate::model::Status::Disconnected,
                        ..thread.clone()
                    });
                let requests = store.requests(&thread.id, RequestState::Active)?.len();
                if !resumes {
                    if let Some(request) = &thread.request_id {
                        store.request_delivery_failed(
                            &thread.id,
                            request,
                            "River Pilot restarted before request delivery completed",
                        )?;
                    }
                    for (caller, request) in store.interrupt_requests(&thread.id)? {
                        failures
                            .entry(caller)
                            .or_default()
                            .push((thread.id.clone(), request));
                    }
                }
                restart.interrupted.push(crate::sleep::Interrupted {
                    id: thread.id.clone(),
                    title: thread.title.clone(),
                    requests,
                    resumed: resumes || (thread.persistent.is_some() && !thread.queue_paused),
                });
                store.event(&json!({"threadId":thread.id,"kind":"status","status":"disconnected","interruptedAt":interrupted_at,"resuming":resumes}))?;
                store.set_unread(&thread.id, thread.unread)?;
            }
        }
        watch.lap("busy threads");
        store.post_restart_failures(&failures)?;
        store.restart = Some(restart);
        watch.lap("restart failures");
        store.conn.execute(
            "UPDATE items SET body=json_set(body,'$.state','complete','$.doneAt',coalesce(json_extract(body,'$.doneAt'),json_extract(body,'$.at'))) WHERE thread_id IN owned AND json_extract(body,'$.kind') IN ('reasoning','assistant') AND json_extract(body,'$.state')='running'",
            [],
        )?;
        store.conn.execute(
            "UPDATE items SET body=json_set(
                CASE WHEN json_type(body,'$.tool')='object' THEN
                    json_set(body,'$.tool.output',coalesce(json_extract(body,'$.tool.output') || char(10) || char(10),'') || 'Tool call interrupted before River Pilot restarted.')
                ELSE body END,
                '$.state','complete',
                '$.doneAt',coalesce(json_extract(body,'$.doneAt'),json_extract(body,'$.at'))
            ) WHERE thread_id IN owned AND json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running')",
            [],
        )?;
        store.conn.execute(
            "UPDATE items INDEXED BY items_pending_approvals SET body=json_set(body,'$.state','resolved','$.text','Declined','$.doneAt',coalesce(json_extract(body,'$.doneAt'),strftime('%Y-%m-%dT%H:%M:%fZ','now'))) WHERE thread_id IN owned AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'",
            [],
        )?;
        watch.lap("running items");
        crate::receipts::interrupt_all(&store)?;
        store.conn.execute(
            "DELETE FROM events WHERE thread_id IN owned AND json_extract(body,'$.kind')='raw'",
            [],
        )?;
        watch.lap("raw events");
        store.with_journal_actor(JournalActor::System, |store| {
            store.conn.execute(
                "UPDATE threads SET body=json_remove(json_set(body,'$.lastUsedAt',CASE WHEN json_extract(body,'$.placement')!='retired' THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') ELSE json_extract(body,'$.lastUsedAt') END,'$.placement','retired','$.retireOnIdle',json('false')),'$.sleep') WHERE id IN owned AND json_extract(body,'$.parent') IS NOT NULL AND json_extract(body,'$.delegation')='finished' AND json_extract(body,'$.delegate') IS NOT 1 AND (json_extract(body,'$.placement') IS NOT 'retired' OR coalesce(json_extract(body,'$.retireOnIdle'),0)!=0 OR json_extract(body,'$.sleep') IS NOT NULL)",
                [],
            )?;
            Ok(())
        })?;
        watch.lap("finished delegations");
        let retired: Vec<Thread> = store.with_threads(|threads| {
            threads
                .iter()
                .filter(|thread| store.owns(thread) && thread.placement == Placement::Retired)
                .cloned()
                .collect()
        })?;
        for id in store.closable_ids(&retired)? {
            if store.has_pending_placement_undo(&id)? {
                continue;
            }
            store.delete_closable(&id)?;
            let archive = store.forget_thread_archive(&id);
            if archive.exists() {
                fs_err::remove_dir_all(&archive)?;
            }
        }
        watch.lap("empty retired threads");
        crate::fork::remove_partial(&store.conn, &store.host)?;
        watch.lap("partial forks");
        // A build from before warps were remembered as dissolved puts back
        // a dissolved warp a linked host sends it.
        store
            .forget_dissolved_warps(&[])
            .context("Settling dissolved warps")?;
        for peer in store.remembered_shared_hosts()? {
            store
                .reconcile_shared_warps_for_peer(&peer)
                .context("Reconciling shared warps")?;
        }
        watch.lap("dissolved warps");
        watch.finish();
        Ok(store)
    }

    pub fn initialize_welcome(
        &mut self,
        cwd: impl FnOnce() -> Result<Option<PathBuf>>,
    ) -> Result<Option<String>> {
        let pending: Option<String> = self
            .conn
            .query_row(
                "SELECT thread_id FROM welcome WHERE initialized=0",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let Some(id) = pending else { return Ok(None) };
        let Some(cwd) = cwd()? else { return Ok(None) };
        let cwd = crate::config::workspace_directory(&cwd.to_string_lossy())?;
        if !self.with_threads(|threads| threads.iter().any(|thread| thread.id == id))? {
            self.create(
                &id,
                "Welcome to River Pilot",
                Workspace {
                    cwd: cwd.to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
        }
        let greeting = "Welcome to River Pilot!\n\nLet’s connect your ChatGPT account.";
        self.event(&json!({"threadId":id,"kind":"item","item":{
            "id":"welcome", "threadId":id, "kind":"assistant", "state":"complete", "text":greeting
        }}))?;
        if !self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='modelItem' AND json_extract(body,'$.source')='welcome')",
            [&id], |row| row.get::<_, bool>(0),
        )? {
            self.event(&json!({"threadId":id,"kind":"modelItem","source":"welcome","item":{
                "type":"message", "role":"assistant",
                "content":[{"type":"output_text", "text":greeting}]
            }}))?;
        }
        self.conn
            .execute("UPDATE welcome SET initialized=1 WHERE singleton=1", [])?;
        Ok(Some(id))
    }

    pub fn welcome(&self) -> Result<Value> {
        Ok(self.conn.query_row("SELECT thread_id,dismissed FROM welcome WHERE singleton=1", [], |row| {
            Ok(json!({"threadId":row.get::<_, Option<String>>(0)?, "dismissed":row.get::<_, bool>(1)?}))
        })?)
    }

    pub fn dismiss_welcome(&mut self) -> Result<()> {
        self.conn
            .execute("UPDATE welcome SET dismissed=1 WHERE singleton=1", [])?;
        Ok(())
    }

    pub(crate) fn migrate_startup_indexes(&mut self) -> Result<()> {
        let tx = self.conn.write_transaction()?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        match version {
            0 => {}
            1 => {
                tx.execute_batch("PRAGMA user_version=2;")?;
                tx.commit()?;
                return Ok(());
            }
            2..=13 => return Ok(()),
            _ => bail!(
                "Unsupported thread database version {version}; this River Pilot is older than the store"
            ),
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS items_thread_seq ON items(thread_id,seq);
            CREATE INDEX IF NOT EXISTS items_running_messages ON items(thread_id)
                WHERE json_extract(body,'$.kind') IN ('reasoning','assistant') AND json_extract(body,'$.state')='running';
            CREATE INDEX IF NOT EXISTS items_active_tools ON items(thread_id)
                WHERE json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running');
            CREATE INDEX IF NOT EXISTS items_pending_questions ON items(thread_id,seq)
                WHERE json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending';",
        )?;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE json_extract(body,'$.at') IS NULL)",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            tx.execute_batch(
                "WITH first_seen AS (
                    SELECT thread_id,json_extract(body,'$.item.id') AS item_id,min(at) AS at
                    FROM events WHERE json_extract(body,'$.kind')='item'
                    GROUP BY thread_id,item_id
                )
                UPDATE items SET body=json_set(items.body,'$.at',first_seen.at)
                FROM first_seen WHERE items.thread_id=first_seen.thread_id
                    AND items.id=first_seen.item_id AND json_extract(items.body,'$.at') IS NULL;",
            )?;
        }
        tx.execute_batch(
            "UPDATE threads SET body=json_set(body,'$.lastUsedAt',strftime('%Y-%m-%dT%H:%M:%fZ',coalesce(
                (SELECT at FROM events INDEXED BY events_kind_thread WHERE thread_id=threads.id
                    AND json_extract(body,'$.kind')='action'
                    AND json_extract(body,'$.actor')='User'
                    AND (json_extract(body,'$.action.action') IN ('select_thread','send','send_queued')
                        OR (json_extract(body,'$.action.action')='set_placement'
                            AND json_extract(body,'$.action.placement')='retired'))
                    ORDER BY seq DESC LIMIT 1),
                (SELECT at FROM journal WHERE thread_id=threads.id AND kind='created'
                    ORDER BY id LIMIT 1),
                '1970-01-01T00:00:00.000Z')))
                WHERE coalesce(json_extract(body,'$.lastUsedAt'),'')='';
            PRAGMA user_version=2;",
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn sync_flag_schema_version(&self) -> Result<()> {
        sync_flag_schema_version_conn(&self.conn)
    }

    fn add_peer_cursors_flags(conn: &Connection) -> Result<()> {
        match conn.execute_batch("ALTER TABLE peer_cursors ADD COLUMN flags TEXT") {
            Ok(()) => Ok(()),
            Err(err) if err.to_string().contains("duplicate column") => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn add_artifact_shares_columns(conn: &Connection) -> Result<()> {
        let existing: std::collections::HashSet<String> = conn
            .prepare("PRAGMA table_info(artifact_shares)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<_>>()?;
        for (col, ty) in [
            ("resolution_cwd", "TEXT"),
            ("revoke_generation", "INTEGER NOT NULL DEFAULT 0"),
            ("upload_in_flight", "INTEGER NOT NULL DEFAULT 0"),
            ("audience_change_in_flight", "INTEGER NOT NULL DEFAULT 0"),
            ("upload_uncertain", "INTEGER NOT NULL DEFAULT 0"),
            ("confirmed_paths", "TEXT NOT NULL DEFAULT '[]'"),
            ("edit_waits", "INTEGER NOT NULL DEFAULT 0"),
            ("images_json", "TEXT NOT NULL DEFAULT ''"),
            ("moderation_state", "TEXT NOT NULL DEFAULT ''"),
        ] {
            if !existing.contains(col) {
                conn.execute_batch(&format!(
                    "ALTER TABLE artifact_shares ADD COLUMN {col} {ty}"
                ))?;
            }
        }
        Ok(())
    }

    fn read_flagged_threads_for_cache(
        &self,
    ) -> Result<Vec<(String, std::collections::BTreeSet<String>)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, json_extract(body,'$.flags') FROM threads
             WHERE json_type(body,'$.flags')='array'
               AND json_array_length(body,'$.flags')>0",
        )?;
        stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let raw = match row.get::<_, rusqlite::types::Value>(1)? {
                rusqlite::types::Value::Text(s) => Some(s),
                _ => None,
            };
            Ok((id, raw))
        })?
        .map(|row| {
            let (id, raw) = row?;
            let parsed: std::collections::BTreeSet<String> = raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .map(|v| v.into_iter().collect())
                .unwrap_or_default();
            if parsed.is_empty() {
                Ok((
                    id,
                    std::collections::BTreeSet::from(["__unreadable_flag__".to_owned()]),
                ))
            } else {
                Ok((id, parsed))
            }
        })
        .collect::<Result<_>>()
    }

    /// The flags `flagged_deletions` holds for threads with no row. One that
    /// was unflagged before it went counts too: the table does not say which.
    fn read_removed_flags(
        &self,
    ) -> Result<std::collections::BTreeSet<std::collections::BTreeSet<String>>> {
        self.conn
            .prepare_cached(
                "SELECT DISTINCT flags FROM flagged_deletions
                 WHERE host=?1 AND NOT EXISTS(SELECT 1 FROM threads WHERE id=thread_id)",
            )?
            .query_map([&self.host], |row| row.get::<_, String>(0))?
            .map(|flags| {
                Ok(serde_json::from_str(&flags?)
                    .unwrap_or_else(|_| ["__unreadable_flag__".to_owned()].into()))
            })
            .collect()
    }

    pub(crate) fn reload_flagged_threads_cache(&self) -> Result<()> {
        let flagged = self.read_flagged_threads_for_cache()?;
        let removed = self.read_removed_flags()?;
        replace_host_flagged_threads(&self.host, flagged, removed);
        Ok(())
    }

    /// Union-only reload for nested savepoint rollbacks: re-adds any flagged rows visible in the
    /// enclosing transaction without removing flags retained for an uncommitted outer deletion.
    /// Fail-closed residue: if the rolled-back nested savepoint had newly flagged a thread, those
    /// flags may stay cached until the next full reload (outer rollback or outer commit with a
    /// deferred clear), over-withholding rather than leaking.
    pub(crate) fn merge_flagged_threads_cache(&self) -> Result<()> {
        let flagged = self.read_flagged_threads_for_cache()?;
        merge_host_flagged_threads(&self.host, flagged);
        Ok(())
    }

    /// Returns `(id, host, flags)` for every thread carrying non-empty `flags`,
    /// queried through the `threads_flagged` partial index.
    pub(crate) fn flagged_threads(
        &self,
    ) -> Result<Vec<(String, String, std::collections::BTreeSet<String>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, body FROM threads
             WHERE json_type(body,'$.flags')='array'
               AND json_array_length(body,'$.flags')>0",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (id, body) = row?;
            let thread: Thread = serde_json::from_str(&body)?;
            if !thread.flags.is_empty() {
                found.push((id, thread.host, thread.flags));
            }
        }
        Ok(found)
    }

    pub fn archive_reader(&self) -> Result<Self> {
        let path = self
            .conn
            .path()
            .context("Thread database has no file path")?;
        let mut conn = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY, self.conn.lock())
            .with_context(|| format!("Opening archive reader for {path}"))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Same cache and temp_store tuning as the writer, sized for read-only
        // pool connections; `mmap_size` stays 0 for NFS/SIGBUS safety.
        conn.pragma_update(None, "cache_size", reader_cache_size_kib())?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        Ok(Self {
            threads: ThreadCache::watch(&mut conn)?,
            conn,
            root: self.root.clone(),
            archive: self.archive.clone(),
            archived: HashMap::new(),
            archived_at: HashMap::new(),
            viewing: None,
            host: self.host.clone(),
            restart: None,
            watch_outbox: Vec::new(),
            settled_outbox: None,
            needs_outbox: RefCell::default(),
            pending_share_revokes: RefCell::default(),
            nudge_after_secs: self.nudge_after_secs,
            ticks: self.ticks.clone(),
            background_replies: self.background_replies,
            replicas: self.replicas.clone(),
            shared_pin_epochs: self.shared_pin_epochs.clone(),
            boot_tail_key: self.boot_tail_key.clone(),
            store_id: 0,
            live_running: self.live_running.clone(),
        })
    }

    /// The store's lock this store's connection holds, for another
    /// connection to the database to share (`connect`).
    pub fn lock(&self) -> Option<StoreLock> {
        self.conn.lock()
    }

    /// Returns a cloneable commit notifier for auxiliary writer connections
    /// (such as `ForkConnection`) that share this store's background
    /// checkpointer.
    pub(crate) fn wal_commit_notifier(&self) -> Option<WalCommitNotifier> {
        self.conn
            .checkpointer
            .as_ref()
            .map(WalCheckpointer::notifier)
    }

    /// Stops and joins this store's background WAL checkpointer thread so
    /// WAL-size measurement tests can assert exact per-phase WAL growth
    /// without concurrent background checkpoints resetting the WAL file.
    #[cfg(test)]
    pub(crate) fn stop_wal_checkpointer(&mut self) {
        self.conn.checkpointer = None;
    }

    /// Whether this store has been fenced for clean shutdown (`ForkConnection::of`
    /// checks this even after `checkpointer` has been dropped).
    pub(crate) fn is_shutdown_fenced(&self) -> bool {
        self.conn
            .shutdown
            .as_ref()
            .is_some_and(|s| s.tracker.shutdown_fenced.load(Ordering::SeqCst))
    }

    /// Whether this store is operating under `PRAGMA synchronous = NORMAL`
    /// (true when boot-state tracking is armed; false after a `synchronous=FULL`
    /// fallback). Propagated to auxiliary `ForkConnection` writers.
    pub(crate) fn uses_normal_sync(&self) -> bool {
        self.conn.shutdown.is_some()
    }

    /// Ensures the store's integrated background WAL checkpointer is running
    /// (called by `store_lock::checkpoint_in_background` on daemon startup
    /// instead of installing a duplicate checkpointer that overwrites the
    /// `wal_hook`).
    pub(crate) fn ensure_background_checkpointer(&mut self) -> Result<()> {
        if self.conn.checkpointer.is_some() {
            return Ok(());
        }
        let path = self
            .conn
            .path()
            .context("Thread database has no file path")?;
        let checkpointer = WalCheckpointer::start(
            PathBuf::from(path),
            self.conn.lock(),
            WalCheckpointPolicy::production(),
        )?;
        crate::log::watch_commits_with(&mut self.conn, checkpointer.notifier().into_hook())?;
        self.conn.checkpointer = Some(checkpointer);
        Ok(())
    }

    /// Runs a non-blocking `PRAGMA wal_checkpoint(PASSIVE)` bounded by
    /// `busy_timeout`. Waits up to `busy_timeout` for any in-flight background
    /// checkpoint to finish first so SQLite's `WAL_CKPT_LOCK` never causes a
    /// spurious busy return. Returns `true` when every WAL frame was moved to
    /// the main database file. Used before upgrade drain and clean shutdown.
    pub fn checkpoint_wal_passive(&self, busy_timeout: Duration) -> Result<bool> {
        let _guard = if let Some(checkpointer) = &self.conn.checkpointer {
            let (mutex, condvar) = &*checkpointer.signal;
            let mut state = mutex.lock();
            let deadline = Instant::now() + busy_timeout;
            while state.in_progress {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(false);
                }
                let _ = condvar.wait_for(&mut state, remaining);
            }
            state.in_progress = true;
            Some(CheckpointInProgressGuard {
                signal: checkpointer.signal.clone(),
            })
        } else {
            None
        };
        let (complete, log, moved) = run_passive_checkpoint_outcome(&self.conn, busy_timeout)?;
        if let Some(checkpointer) = &self.conn.checkpointer {
            checkpointer.tracker.record_checkpointed(log, moved);
        }
        Ok(complete)
    }

    /// Executes `f` with `PRAGMA synchronous = FULL` (and `PRAGMA fullfsync =
    /// ON` on macOS) so SQLite flushes `-wal` to stable storage *inside* the
    /// transaction commit *before* updating the WAL-index (`-shm`) and before
    /// any independent read connection (such as `sync::replica`) can observe
    /// the write. Used for irreversible cross-host state boundaries
    /// (`delete_thread`, `delete_warp`, and acknowledged peer outbox receives).
    /// Restores `PRAGMA synchronous = NORMAL` (and `fullfsync = OFF` on macOS)
    /// unconditionally before returning, including on error.
    pub(crate) fn with_durable_commit<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        debug_assert!(
            self.conn.is_autocommit(),
            "with_durable_commit must wrap an outermost SQLite transaction"
        );
        if !self.uses_normal_sync() {
            let outcome = f(self);
            if outcome.is_ok() {
                self.flush_pending_share_revokes();
            } else {
                self.clear_pending_share_revokes();
            }
            return outcome;
        }
        self.begin_durable_sync()?;
        let outcome = f(self);
        self.end_durable_sync(outcome.is_ok());
        outcome
    }

    /// `&self` twin of `with_durable_commit` for outermost transactions that do
    /// not require `&mut Store` (such as `save_thread`).
    pub(crate) fn with_durable_commit_ref<T>(
        &self,
        f: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        debug_assert!(
            self.conn.is_autocommit(),
            "with_durable_commit_ref must wrap an outermost SQLite transaction"
        );
        if !self.uses_normal_sync() {
            let outcome = f(self);
            if outcome.is_ok() {
                self.flush_pending_share_revokes();
            } else {
                self.clear_pending_share_revokes();
            }
            return outcome;
        }
        self.begin_durable_sync()?;
        let outcome = f(self);
        self.end_durable_sync(outcome.is_ok());
        outcome
    }

    fn begin_durable_sync(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        self.conn.pragma_update(None, "fullfsync", true)?;
        if let Err(error) = self.conn.pragma_update(None, "synchronous", "FULL") {
            #[cfg(target_os = "macos")]
            let _ = self.conn.pragma_update(None, "fullfsync", false);
            return Err(error.into());
        }
        Ok(())
    }

    fn end_durable_sync(&self, ok: bool) {
        #[cfg(target_os = "macos")]
        if let Err(error) = self.conn.pragma_update(None, "fullfsync", false) {
            warn!(%error, "could not clear fullfsync after durable commit; retaining fullfsync");
        }
        if let Err(error) = self.conn.pragma_update(None, "synchronous", "NORMAL") {
            warn!(%error, "could not restore synchronous=NORMAL after durable commit; retaining FULL");
        }
        #[cfg(test)]
        if ok && let Some(cp) = &self.conn.checkpointer {
            cp.tracker.wal_syncs.fetch_add(1, Ordering::Relaxed);
        }
        if ok {
            self.flush_pending_share_revokes();
        } else {
            self.clear_pending_share_revokes();
        }
    }

    /// Fences all further writes on this store and any auxiliary writer, stops
    /// the background checkpointer, runs a bounded passive WAL checkpoint, and
    /// records `store-boot-state` as `clean` when every committed frame is
    /// durably flushed to disk (either by a complete `PASSIVE` checkpoint or,
    /// if a read snapshot pinned the WAL within the 250 ms budget, by syncing
    /// both `threads.sqlite-wal` and `threads.sqlite` directly while fenced
    /// with `PRAGMA query_only = ON` and zero active writers). Never delays
    /// quit noticeably or fails shutdown.
    pub fn checkpoint_for_shutdown(&mut self) {
        drop(self.conn.checkpointer.take());
        let Some(shutdown) = self.conn.shutdown.as_ref() else {
            let _ = run_passive_checkpoint(&self.conn, SHUTDOWN_CHECKPOINT_TIMEOUT);
            return;
        };
        // SeqCst fence paired with `try_register_auxiliary_writer`: rejects
        // any new `ForkConnection` before we inspect `active_writers`.
        shutdown
            .tracker
            .shutdown_fenced
            .store(true, Ordering::SeqCst);
        if shutdown.tracker.active_writers.load(Ordering::SeqCst) > 0 {
            warn!("auxiliary writers still active during shutdown; leaving store boot state open");
            let _ = run_passive_checkpoint(&self.conn, SHUTDOWN_CHECKPOINT_TIMEOUT);
            return;
        }
        // Fence the primary connection itself via SQLite's `PRAGMA query_only`
        // so no surviving detached thread (e.g. config watcher) can commit
        // another write after `clean` is persisted.
        if let Err(error) = self.conn.pragma_update(None, "query_only", true) {
            warn!(%error, "could not fence primary store connection read-only; leaving boot state open");
            let _ = run_passive_checkpoint(&self.conn, SHUTDOWN_CHECKPOINT_TIMEOUT);
            return;
        }
        let commits_before = shutdown.tracker.commits.load(Ordering::SeqCst);
        let durably_flushed = match run_passive_checkpoint(&self.conn, SHUTDOWN_CHECKPOINT_TIMEOUT)
        {
            Ok(true) => true,
            Ok(false) => {
                // A read-only connection pinned WAL during the 250 ms budget;
                // flush both `threads.sqlite-wal` and `threads.sqlite` directly
                // so a graceful quit does not falsely trigger a full-fleet log
                // rotation on the next boot.
                let db_path = shutdown.root.join("threads.sqlite");
                let wal_path = wal_path_for(&db_path);
                let wal_ok = sync_wal_file(
                    &wal_path,
                    #[cfg(unix)]
                    &shutdown.tracker.wal_dir_synced,
                );
                let db_ok = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&db_path)
                    .and_then(|file| file.sync_all());
                match (wal_ok, db_ok) {
                    (Ok(()), Ok(())) => true,
                    (Err(error), _) => {
                        warn!(%error, "shutdown fallback WAL sync failed; leaving boot state open");
                        false
                    }
                    (_, Err(error)) => {
                        warn!(%error, "shutdown fallback main DB sync failed; leaving boot state open");
                        false
                    }
                }
            }
            Err(error) => {
                warn!(%error, "shutdown passive WAL checkpoint failed; leaving boot state open");
                false
            }
        };
        if durably_flushed {
            if shutdown.tracker.commits.load(Ordering::SeqCst) == commits_before
                && shutdown.tracker.active_writers.load(Ordering::SeqCst) == 0
            {
                if let Err(error) = write_boot_state(
                    &shutdown.root,
                    &BootState {
                        boot: shutdown.boot.clone(),
                        clean: true,
                    },
                ) {
                    warn!(%error, "recording clean shutdown store boot state");
                }
            } else {
                warn!(
                    "concurrent write observed during shutdown checkpoint; leaving boot state open"
                );
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn background_checkpoints(&self) -> u64 {
        self.conn
            .checkpointer
            .as_ref()
            .map_or(0, |cp| cp.completed.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn wal_checkpoint_idle(&self) -> bool {
        self.conn.checkpointer.as_ref().is_none_or(|cp| {
            let state = cp.signal.0.lock();
            !state.dirty && !state.immediate && !state.in_progress
        })
    }

    #[cfg(test)]
    pub(crate) fn wal_checkpoint_immediate_or_in_progress(&self) -> bool {
        self.conn.checkpointer.as_ref().is_some_and(|cp| {
            let state = cp.signal.0.lock();
            state.immediate || state.in_progress
        })
    }

    #[cfg(test)]
    pub(crate) fn wal_checkpointed_pages(&self) -> i32 {
        self.conn.checkpointer.as_ref().map_or(0, |cp| {
            cp.tracker.checkpointed_pages.load(Ordering::Acquire)
        })
    }

    #[cfg(test)]
    pub(crate) fn background_incomplete_checkpoints(&self) -> u64 {
        self.conn
            .checkpointer
            .as_ref()
            .map_or(0, |cp| cp.incomplete.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn background_max_backoff_ms(&self) -> u64 {
        self.conn
            .checkpointer
            .as_ref()
            .map_or(0, |cp| cp.max_observed_backoff_ms.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn wal_sync_count(&self) -> u64 {
        self.conn
            .checkpointer
            .as_ref()
            .map_or(0, |cp| cp.tracker.wal_syncs.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn tracked_commits(&self) -> u64 {
        self.conn
            .checkpointer
            .as_ref()
            .map_or(0, |cp| cp.tracker.commits.load(Ordering::SeqCst))
    }

    /// Remembers every host this store holds copies of threads from, or a
    /// position in the log of, and has no record of, as one that may run
    /// any build, seen now. A store from before records were kept learns of
    /// the hosts it linked with that way; each counts in
    /// `peers::older_hosts` until it links on a build with the capability
    /// asked about.
    pub(crate) fn seed_remembered_peers(&self) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO peers(host_id, body)
            SELECT host, json_object('name', host, 'capabilities', json('[]'), 'seen', strftime('%Y-%m-%dT%H:%M:%fZ','now'))
            FROM (
                SELECT json_extract(body,'$.host') AS host FROM threads
                UNION SELECT host FROM peer_cursors
            )
            WHERE coalesce(host,'') NOT IN ('', ?1)",
            [&self.host],
        )?;
        Ok(())
    }

    /// Records what a linked host says it runs, and that it was there now,
    /// so a check across hosts still counts it while it is away
    /// (`peers::older_hosts`). A host once seen as a shared daemon stays one
    /// (`remember_peer_mode`).
    pub fn remember_peer(&self, host: &str, name: &str, capabilities: &[String]) -> Result<()> {
        self.remember_peer_mode(host, name, capabilities, false)
    }

    /// Refuses host id `host` to a shared daemon reached as `endpoint` (its
    /// ssh destination) when it is this daemon's own, when another endpoint
    /// was remembered with it, or when this store holds copies of that
    /// host's threads without ever having remembered it: a shared daemon
    /// never takes over another host's threads by naming its id.
    pub fn check_shared_host_identity(&self, host: &str, endpoint: &str) -> Result<()> {
        if host == self.host {
            bail!(
                "shared host {endpoint} claimed this daemon's own host id ({host}); refusing connection"
            );
        }
        let remembered: Option<String> = self
            .conn
            .query_row(
                "SELECT json_extract(body,'$.name') FROM peers WHERE host_id=?1",
                [host],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        match remembered {
            Some(name) if !name.is_empty() && name != endpoint => bail!(
                "shared host {endpoint} claimed host id {host}, which already belongs to {name}; refusing connection"
            ),
            Some(_) => {}
            None => {
                let copies = self
                    .conn
                    .query_row(
                        "SELECT 1 FROM threads WHERE json_extract(body,'$.host')=?1 LIMIT 1",
                        [host],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if copies {
                    bail!(
                        "shared host {endpoint} claimed host id {host}, which already owns cached replicas from another host; refusing connection"
                    );
                }
            }
        }
        Ok(())
    }

    /// `remember_peer`, saying whether the host is a shared daemon. Being
    /// shared sticks: a later handshake that says otherwise never clears it,
    /// only the user removing the host (`clear_remembered_shared_by_name`).
    /// A host is also remembered as `observed` once it links two ways, as a
    /// personal one: never while it is remembered as shared, whatever a
    /// later handshake says, since a pinned host links one way only. Its
    /// warps follow: a shared host's go to it
    /// (`reconcile_shared_warps_for_peer`), and a personal one's come back
    /// (`clear_shared_warps_for_peer`).
    pub fn remember_peer_mode(
        &self,
        host: &str,
        name: &str,
        capabilities: &[String],
        shared: bool,
    ) -> Result<()> {
        if shared {
            self.check_shared_host_identity(host, name)?;
        }
        self.conn.execute(
            "INSERT INTO peers(host_id, body) VALUES (?1, json_object('name', ?2, 'capabilities', json(?3), 'seen', strftime('%Y-%m-%dT%H:%M:%fZ','now'), 'shared', ?4, 'observed', ?5))
            ON CONFLICT(host_id) DO UPDATE SET body = json_object(
                'name', ?2,
                'capabilities', json(?3),
                'seen', strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                'shared', max(coalesce(json_extract(peers.body, '$.shared'), 0), ?4),
                'observed', CASE
                    WHEN max(coalesce(json_extract(peers.body, '$.shared'), 0), ?4) != 0
                    THEN coalesce(json_extract(peers.body, '$.observed'), 1)
                    ELSE 1
                END
            )",
            params![
                host,
                name,
                serde_json::to_string(capabilities)?,
                i64::from(shared),
                i64::from(!shared),
            ],
        )?;
        if self.remembered_shared(host)? {
            self.reconcile_shared_warps_for_peer(host)?;
        } else {
            self.clear_shared_warps_for_peer(host)?;
        }
        Ok(())
    }

    /// Whether `host` ever linked two ways, as a personal host; a host
    /// remembered before this was recorded did.
    pub fn remembered_observed(&self, host: &str) -> Result<bool> {
        let observed: Option<i64> = self
            .conn
            .query_row(
                "SELECT coalesce(json_extract(body,'$.observed'), 1) FROM peers WHERE host_id=?1",
                [host],
                |row| row.get(0),
            )
            .optional()?;
        Ok(observed.is_some_and(|flag| flag != 0))
    }

    /// Whether `host` is remembered as a shared daemon.
    pub fn remembered_shared(&self, host: &str) -> Result<bool> {
        let shared: Option<i64> = self
            .conn
            .query_row(
                "SELECT coalesce(json_extract(body,'$.shared'), 0) FROM peers WHERE host_id=?1",
                [host],
                |row| row.get(0),
            )
            .optional()?;
        Ok(shared.is_some_and(|flag| flag != 0))
    }

    /// Whether a host remembered under ssh destination `name` is a shared
    /// daemon.
    pub fn remembered_shared_by_name(&self, name: &str) -> Result<bool> {
        let shared: Option<i64> = self
            .conn
            .query_row(
                "SELECT max(coalesce(json_extract(body,'$.shared'), 0)) FROM peers WHERE json_extract(body,'$.name')=?1",
                [name],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        Ok(shared.is_some_and(|flag| flag != 0))
    }

    /// The uniquely remembered `host_id` for ssh destination `name`, if one
    /// exists in `peers` (returns `None` when unknown or ambiguous across
    /// multiple host IDs).
    pub fn remembered_host_id_by_name(&self, name: &str) -> Result<Option<String>> {
        if name.is_empty() {
            return Ok(None);
        }
        let mut stmt = self
            .conn
            .prepare("SELECT host_id FROM peers WHERE json_extract(body,'$.name')=?1 LIMIT 2")?;
        let mut rows = stmt.query_map([name], |row| row.get::<_, String>(0))?;
        let first = match rows.next() {
            Some(row) => row?,
            None => return Ok(None),
        };
        if rows.next().is_some() {
            return Ok(None);
        }
        Ok(Some(first))
    }

    pub(crate) fn shared_pin_epochs(&self) -> Arc<parking_lot::Mutex<HashMap<String, u64>>> {
        self.shared_pin_epochs.clone()
    }

    pub(crate) fn shared_pin_epoch(&self, name: &str) -> u64 {
        self.shared_pin_epochs
            .lock()
            .get(name)
            .copied()
            .unwrap_or(0)
    }

    /// Forgets that the hosts remembered under ssh destination `name` are
    /// shared daemons: the user removed that host, so adding it again
    /// decides afresh. Its capabilities stay for `peers::older_hosts`. A
    /// host that never linked two ways also forgets `name`, so the same
    /// shared daemon added again under another destination (`box`, then
    /// `user@box`) passes `check_shared_host_identity`.
    pub fn clear_remembered_shared_by_name(&self, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE peers \
             SET body = CASE \
               WHEN coalesce(json_extract(body,'$.observed'), 1) = 0 \
               THEN json_set(body,'$.shared',0,'$.name','') \
               ELSE json_set(body,'$.shared',0) \
             END \
             WHERE json_extract(body,'$.name')=?1",
            [name],
        )?;
        let mut epochs = self.shared_pin_epochs.lock();
        *epochs.entry(name.to_owned()).or_default() += 1;
        Ok(())
    }

    /// The id of every host remembered as a shared daemon.
    /// Every remote host ID remembered in `peers` or `peer_cursors`, whether
    /// currently connected or holding any replicated threads.
    pub(crate) fn remembered_peer_hosts(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT host_id FROM peers UNION SELECT host FROM peer_cursors")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let host = row?;
            if !host.is_empty() && host != self.host {
                out.push(host);
            }
        }
        Ok(out)
    }

    pub fn remembered_shared_hosts(&self) -> Result<HashSet<String>> {
        let mut query = self.conn.prepare(
            "SELECT host_id FROM peers WHERE coalesce(json_extract(body,'$.shared'), 0) != 0",
        )?;
        query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()
            .map_err(Into::into)
    }

    /// The id and name of every host seen linked within `days` days, or
    /// recorded from copied threads in that time (`seed_remembered_peers`),
    /// that linked two ways: a shared daemon reached only one way holds no
    /// copy of this daemon's threads.
    pub fn remembered_since(&self, days: u32) -> Result<Vec<(String, String)>> {
        let mut query = self.conn.prepare(
            "SELECT host_id, coalesce(json_extract(body,'$.name'), host_id) FROM peers
            WHERE json_extract(body,'$.seen') >= strftime('%Y-%m-%dT%H:%M:%fZ','now',?1)
              AND coalesce(json_extract(body,'$.observed'), 1) != 0
            ORDER BY host_id",
        )?;
        query
            .query_map([format!("-{days} days")], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()
            .map_err(Into::into)
    }

    /// Display names remembered in `peers`, omitting blank entries and
    /// fallback rows where `seed_remembered_peers` stored the raw host id as
    /// the name.
    pub(crate) fn remembered_peer_names(&self) -> Result<HashMap<String, String>> {
        let mut query = self
            .conn
            .prepare("SELECT host_id, json_extract(body,'$.name') FROM peers")?;
        let mut names = HashMap::new();
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let host_id: String = row.get(0)?;
            let name: Option<String> = row.get(1)?;
            if let Some(name) = name
                .map(|n| n.trim().to_owned())
                .filter(|n| !n.is_empty() && n != &host_id)
            {
                names.insert(host_id, name);
            }
        }
        Ok(names)
    }

    /// Dedicated read-only snapshot for phones requesting `retired: false`.
    /// Reads open items, active/backlog/open threads, and retired titles inside
    /// a single SQLite read transaction without running `closable_ids` or
    /// deserializing full `Thread` JSON bodies for retired read idle threads.
    pub(crate) fn phone_live_snapshot(&self) -> Result<PhoneLiveSnapshot> {
        let _tx = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        let deleted: HashSet<String> = self
            .conn
            .prepare(
                "SELECT id FROM threads WHERE coalesce(json_extract(body,'$.deleted'), 0) != 0",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut items = rows(
            &self.conn,
            "SELECT json_set(body,'$.seq',seq) FROM (
                SELECT body,seq FROM items INDEXED BY items_active_alerts WHERE json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved'
                UNION ALL
                SELECT body,seq FROM items INDEXED BY items_pending_approvals WHERE json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'
                UNION ALL
                SELECT body,seq FROM items INDEXED BY items_pending_questions WHERE json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending'
                UNION ALL
                SELECT body,seq FROM items INDEXED BY items_active_tools WHERE json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running')
            ) ORDER BY seq",
            [],
        )?;
        self.live_running.resolve(None, &mut items);
        let mut queued = self.queued(None)?;
        let mut alerts = self.alert_counts()?;
        let mut inbox_pending = self.inbox_counts()?;
        let mut outstanding_requests = self.outstanding_requests()?;
        if !deleted.is_empty() {
            items.retain(|row| {
                row["threadId"]
                    .as_str()
                    .is_none_or(|id| !deleted.contains(id))
            });
            queued.retain(|row| !deleted.contains(&row.thread_id));
            alerts.retain(|id, _| !deleted.contains(id));
            inbox_pending.retain(|id, _| !deleted.contains(id));
            outstanding_requests.retain(|request| {
                request["callerId"]
                    .as_str()
                    .is_none_or(|id| !deleted.contains(id))
                    && request["threadId"]
                        .as_str()
                        .is_none_or(|id| !deleted.contains(id))
            });
        }
        let open_json = {
            let open: Vec<&str> = items
                .iter()
                .filter_map(|row| row["threadId"].as_str())
                .chain(queued.iter().map(|row| row.thread_id.as_str()))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            serde_json::to_string(&open)?
        };
        let queued: Vec<Value> = queued
            .into_iter()
            .map(serde_json::to_value)
            .collect::<std::result::Result<_, _>>()?;
        let mut stmt = self.conn.prepare(
            "SELECT
                id,
                coalesce(json_extract(body,'$.host'), ''),
                coalesce(json_extract(body,'$.title'), ''),
                CASE
                    WHEN coalesce(json_extract(body,'$.deleted'), 0) != 0 THEN NULL
                    WHEN json_extract(body,'$.placement')='retired'
                         AND coalesce(json_extract(body,'$.unread'), 0) = 0
                         AND json_extract(body,'$.setup') IS NULL
                         AND coalesce(json_extract(body,'$.delegate'), 0) = 0
                         AND json_extract(body,'$.publication') IS NULL
                         AND coalesce(json_array_length(body,'$.flags'), 0) = 0
                         AND id NOT IN (SELECT value FROM json_each(?1))
                    THEN NULL
                    ELSE body
                END
            FROM threads
            WHERE coalesce(json_extract(body,'$.deleted'), 0) = 0
            ORDER BY json_extract(body,'$.position'), id",
        )?;
        let mut live_threads = Vec::new();
        let mut retired_titles = serde_json::Map::new();
        let mut rows = stmt.query([&open_json])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let host: String = row.get(1)?;
            let title: String = row.get(2)?;
            let body: Option<String> = row.get(3)?;
            match body {
                Some(body) => {
                    let thread: Thread = serde_json::from_str(&body)?;
                    if !thread.deleted {
                        live_threads.push(thread);
                    }
                }
                None => {
                    if host == self.host {
                        retired_titles.insert(id, Value::String(title));
                    }
                }
            }
        }
        drop(rows);
        drop(stmt);
        let known_repo_urls: HashMap<String, String> = self
            .conn
            .prepare("SELECT id, json_extract(body,'$.url') FROM repo_urls WHERE json_extract(body,'$.url') IS NOT NULL")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let warps = self.warps()?;
        let peer_names = self.remembered_peer_names()?;
        Ok(PhoneLiveSnapshot {
            live_threads,
            retired_titles,
            items,
            queued,
            alerts,
            inbox_pending,
            outstanding_requests,
            known_repo_urls,
            warps,
            peer_names,
        })
    }

    pub fn now(&self) -> Result<String> {
        Ok(utc_now())
    }

    pub fn thread(&self, id: &str) -> Result<Thread> {
        self.find_thread(id)?.context("Thread not found")
    }

    /// The ids of the threads whose id starts with `prefix`.
    pub(crate) fn threads_with_id_prefix(&self, prefix: &str) -> Result<Vec<String>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT id FROM threads WHERE id GLOB ?1")?;
        // A bound GLOB pattern with no wildcard before its end uses the
        // primary key's index; the prefix itself holds none.
        anyhow::ensure!(
            !prefix.contains(['*', '?', '[', ']']),
            "a thread id prefix holds no glob characters: {prefix}"
        );
        let ids = statement
            .query_map([format!("{prefix}*")], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Thread `id`, when it is an import of the session at `path`: what a repeated import
    /// answers, so a retry after a lost answer makes no second thread.
    pub fn imported_thread(&self, id: &str, path: &str) -> Result<Option<Thread>> {
        let from: Option<String> = self
            .conn
            .query_row(
                "SELECT json_extract(data,'$.path') FROM journal WHERE thread_id=?1 AND kind='import' ORDER BY id DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        if from.as_deref() == Some(path) {
            self.find_thread(id)
        } else {
            Ok(None)
        }
    }

    /// Removes what an import of the session at `path` left of thread `id` when it stopped
    /// partway: only a thread whose journal proves it is that import (`import_started` for
    /// `path`) and that it never finished (no `import`). Any other thread, ordinary work
    /// included, is left alone. An import writes no more than the thread, its workspace, journal,
    /// events and items, and those go in one transaction; a row anywhere else that names the
    /// thread fails the delete and keeps everything. Says whether there was one.
    pub fn discard_unfinished_import(&mut self, id: &str, path: &str) -> Result<bool> {
        let (started, finished): (bool, bool) = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM journal WHERE thread_id=?1 AND kind='import_started' AND json_extract(data,'$.path')=?2),
                    EXISTS(SELECT 1 FROM journal WHERE thread_id=?1 AND kind='import')",
            params![id, path],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if !started || finished {
            return Ok(false);
        }
        let has_shares =
            crate::artifact_shares::thread_has_active_or_in_flight_shares_conn(&self.conn, id)?;
        let discard_tx = |store: &mut Self| -> Result<usize> {
            let tx = store.conn.write_transaction()?;
            let flags = row_flags_for_delete(&tx, id)?;
            let was_flagged = !flags.is_empty();
            for table in ["items", "events", "journal", "workspaces"] {
                tx.execute(&format!("DELETE FROM {table} WHERE thread_id=?1"), [id])?;
            }
            crate::fork::invalidate_dependent_forks_conn(&tx, id)?;
            tx.execute("DELETE FROM threads WHERE id=?1", [id])?;
            let marked = crate::artifact_shares::mark_thread_shares_pending_revoke_conn(&tx, id)?;
            if marked > 0 {
                sync_flag_schema_version_conn(&tx)?;
            } else {
                sync_flag_schema_version_for_change(&tx, was_flagged, false)?;
            }
            if was_flagged {
                record_flagged_deletion_conn(&tx, &store.host, id, &flags)?;
            }
            tx.commit()?;
            Ok(marked)
        };
        let revoked_shares = if self.conn.is_autocommit() && has_shares {
            self.with_durable_commit(discard_tx)?
        } else {
            discard_tx(self)?
        };
        clear_flagged_thread(&self.host, id);
        if self.viewing.as_deref() == Some(id) {
            self.viewing = None;
        }
        if revoked_shares > 0 {
            self.queue_share_revoke_notify(id);
        }
        Ok(true)
    }

    pub(crate) fn find_thread(&self, id: &str) -> Result<Option<Thread>> {
        let body: Option<String> = self
            .conn
            .query_row("SELECT body FROM threads WHERE id=?1", [id], |r| r.get(0))
            .optional()?;
        body.map(|body| serde_json::from_str(&body))
            .transpose()
            .context("decoding thread")
    }

    pub(crate) fn thread_lineage(&self, id: &str) -> Result<Vec<Thread>> {
        let root = self.thread(id)?;
        let mut seen = std::collections::HashSet::from([root.id.clone()]);
        let mut lineage = vec![root];
        while let Some(parent) = lineage.last().and_then(|thread| thread.parent.as_deref()) {
            if !seen.insert(parent.to_owned()) {
                break;
            }
            let body: Option<String> = self
                .conn
                .query_row("SELECT body FROM threads WHERE id=?1", [parent], |row| {
                    row.get(0)
                })
                .optional()?;
            let Some(body) = body else { break };
            lineage.push(serde_json::from_str(&body).context("decoding ancestor thread")?);
        }
        Ok(lineage)
    }

    /// `threads` without deleted ones: what a reader shows anyone.
    pub fn live_threads(&self) -> Result<Vec<Thread>> {
        self.with_threads(|threads| {
            threads
                .iter()
                .filter(|thread| !thread.deleted)
                .cloned()
                .collect()
        })
    }

    pub fn threads(&self) -> Result<Vec<Thread>> {
        self.with_threads(<[Thread]>::to_vec)
    }

    /// Calls `f` with every thread, ordered by position then id, without
    /// copying them. `f` runs while the cache is borrowed, so it must not
    /// call `with_threads` or `threads` again.
    pub fn with_threads<T>(&self, f: impl FnOnce(&[Thread]) -> T) -> Result<T> {
        self.refresh_threads()?;
        let cached = self.threads.cached.borrow();
        Ok(f(cached
            .as_ref()
            .map_or(&[][..], |cached| cached.threads.as_slice())))
    }

    fn refresh_threads(&self) -> Result<()> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))?;
        let current = self
            .threads
            .cached
            .borrow()
            .as_ref()
            .is_some_and(|cached| cached.version == version);
        if current && self.threads.dirty.lock().is_clean() {
            return Ok(());
        }
        let mut cached = self
            .threads
            .cached
            .try_borrow_mut()
            .context("refreshing the thread cache inside `Store::with_threads`")?;
        let dirty = {
            let mut dirty = self.threads.dirty.lock();
            if self.conn.is_autocommit() {
                std::mem::take(&mut *dirty)
            } else {
                dirty.clone()
            }
        };
        *cached = Some(match cached.take() {
            Some(old) if old.version == version && !dirty.full_reload => {
                old.apply(&self.conn, dirty.rowids.into_iter().collect())?
            }
            _ => CachedThreads::load(&self.conn, version)?,
        });
        Ok(())
    }

    pub fn startup_snapshot(&self) -> Result<Value> {
        let mut watch = Stopwatch::start("startup snapshot");
        let mut items = rows(
            &self.conn,
            "SELECT json_set(body,'$.seq',seq) FROM (
                SELECT body,seq FROM items WHERE json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved'
                UNION ALL
                SELECT body,seq FROM items WHERE json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'
                UNION ALL
                SELECT body,seq FROM items INDEXED BY items_pending_questions WHERE json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending'
                UNION ALL
                SELECT body,seq FROM items WHERE json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running')
            ) ORDER BY seq",
            [],
        )?;
        self.live_running.resolve(None, &mut items);
        watch.lap("open items");
        let threads = self.with_threads(|threads| self.views(threads))??;
        watch.lap("threads");
        let queued = self.queued(None)?;
        watch.lap("queued");
        let alerts = self.alert_counts()?;
        let inbox_pending = self.inbox_counts()?;
        let outstanding_requests = self.outstanding_requests()?;
        watch.lap("alert, inbox, and request counts");
        watch.finish();
        Ok(
            json!({"threads":threads,"items":items,"queued":queued,"alerts":alerts,"inboxPending":inbox_pending,"outstandingRequests":outstanding_requests}),
        )
    }

    pub fn transcript_page(&self, id: &str, before: Option<i64>) -> Result<Value> {
        self.transcript_page_with_options(id, before, false, false)
    }

    #[cfg(test)]
    pub(crate) fn transcript_page_with_preview(
        &self,
        id: &str,
        before: Option<i64>,
        allow_fork_preview: bool,
    ) -> Result<Value> {
        self.transcript_page_with_options(id, before, allow_fork_preview, false)
    }

    /// Reads one page of `id`'s transcript before `before` (or the latest 100
    /// items when `before` is `None`). When `lean` is `true`, completed tool
    /// items with non-empty `tool.output` (excluding `create_plan` /
    /// `create_brief` document cards) omit `tool.output` and repeat `text`,
    /// carrying `tool.outputBytes` so clients can lazy-fetch output on expand
    /// via [`Self::tool_output`].
    pub(crate) fn transcript_page_with_options(
        &self,
        id: &str,
        before: Option<i64>,
        allow_fork_preview: bool,
        lean: bool,
    ) -> Result<Value> {
        let thread = self.thread(id)?;
        if allow_fork_preview
            && before.is_none()
            && crate::fork::copying(&thread)
            && let Some(fork_source) = &thread.forked_from
            && let Some(parent) = self.find_thread(&fork_source.thread_id)?
            && !parent.deleted
            && parent.host == thread.host
            && parent.flags.iter().all(|flag| thread.flags.contains(flag))
        {
            return self.fork_preview_transcript_page(
                id,
                &fork_source.thread_id,
                fork_source.event_seq,
            );
        }
        let is_latest_page = before.is_none();
        let mut items: Vec<Value> = Vec::new();
        let mut cur_id = id.to_owned();
        let mut cur_thread = thread;
        let mut upper = before;
        let mut visited = std::collections::HashSet::from([cur_id.clone()]);
        let mut nearer_ids: Vec<(String, i64)> = Vec::new();
        let mut cur_cutoff = i64::MAX;
        while items.len() < 100 {
            let remaining = i64::try_from(100 - items.len()).unwrap_or(100);
            let batch = if cur_id == id {
                let select_expr = item_select_expr(lean, ItemRowProjection::Own);
                match upper {
                    Some(limit) => rows(
                        &self.conn,
                        &format!(
                            "SELECT {select_expr} FROM items WHERE thread_id=?1 AND seq<?2 ORDER BY seq DESC LIMIT ?3"
                        ),
                        params![&cur_id, limit, remaining],
                    )?,
                    None => rows(
                        &self.conn,
                        &format!(
                            "SELECT {select_expr} FROM items WHERE thread_id=?1 ORDER BY seq DESC LIMIT ?2"
                        ),
                        params![&cur_id, remaining],
                    )?,
                }
            } else {
                let limit = upper.unwrap_or(i64::MAX);
                let nearer_json = serde_json::to_string(&nearer_ids)?;
                let select_expr = item_select_expr(lean, ItemRowProjection::Inherited("?3"));
                rows(
                    &self.conn,
                    &format!(
                        "SELECT {select_expr} FROM items
                         WHERE thread_id=?1 AND seq<?2
                           AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                             OR json_extract(body,'$.notification')=1)
                           AND NOT EXISTS(
                               SELECT 1 FROM json_each(?5) AS n
                               JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                                 AND own.id=items.id
                                 AND own.seq<json_extract(n.value,'$[1]')
                           )
                         ORDER BY seq DESC LIMIT ?4"
                    ),
                    params![&cur_id, limit, id, remaining, nearer_json],
                )?
            };
            let fetched = i64::try_from(batch.len()).unwrap_or(0);
            items.extend(batch);
            if fetched >= remaining {
                break;
            }
            let Some((parent, cutoff)) =
                crate::fork::authorized_fork_parent_conn(&self.conn, &cur_thread)?
            else {
                break;
            };
            if !visited.insert(parent.id.clone()) {
                break;
            }
            nearer_ids.push((cur_id, cur_cutoff));
            cur_cutoff = cur_cutoff.min(cutoff);
            upper = Some(upper.map_or(cutoff, |u| u.min(cutoff)));
            cur_id = parent.id.clone();
            cur_thread = parent;
        }
        items.reverse();
        for item in &mut items {
            with_needs(&self.conn, id, item)?;
        }
        let reply_scan_start = if is_latest_page {
            Some((
                cur_id.clone(),
                cur_thread.clone(),
                visited.clone(),
                cur_cutoff,
            ))
        } else {
            None
        };
        let before = if let Some(first_seq) = items.first().and_then(|item| item["seq"].as_i64()) {
            let mut has_earlier = false;
            let mut check_id = cur_id;
            let mut check_thread = cur_thread;
            let mut check_upper = first_seq;
            let mut check_nearer = nearer_ids;
            let mut check_cutoff = cur_cutoff;
            loop {
                let exists: bool = if check_id == id {
                    self.conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM items WHERE thread_id=?1 AND seq<?2)",
                        params![&check_id, check_upper],
                        |row| row.get(0),
                    )?
                } else {
                    let nearer_json = serde_json::to_string(&check_nearer)?;
                    self.conn.query_row(
                        "SELECT EXISTS(
                            SELECT 1 FROM items
                            WHERE thread_id=?1 AND seq<?2
                              AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                                OR json_extract(body,'$.notification')=1)
                              AND NOT EXISTS(
                                  SELECT 1 FROM json_each(?3) AS n
                                  JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                                    AND own.id=items.id
                                    AND own.seq<json_extract(n.value,'$[1]')
                              )
                         )",
                        params![&check_id, check_upper, nearer_json],
                        |row| row.get(0),
                    )?
                };
                if exists {
                    has_earlier = true;
                    break;
                }
                let Some((parent, cutoff)) =
                    crate::fork::authorized_fork_parent_conn(&self.conn, &check_thread)?
                else {
                    break;
                };
                if !visited.insert(parent.id.clone()) {
                    break;
                }
                check_nearer.push((check_id, check_cutoff));
                check_cutoff = check_cutoff.min(cutoff);
                check_upper = check_upper.min(cutoff);
                check_id = parent.id.clone();
                check_thread = parent;
            }
            has_earlier.then_some(first_seq)
        } else {
            None
        };
        self.live_running.resolve(Some(id), &mut items);
        let unread = if is_latest_page {
            self.pending_answers(id)?
        } else {
            Vec::new()
        };
        let related = related_questions(&self.conn, id, &items, &unread)?;
        let latest_reply_id = if let (true, Some(first_seq)) = (is_latest_page, before) {
            // Check the newest 100 items already loaded in memory first before
            // scanning earlier history below `first_seq`.
            let in_page = items
                .iter()
                .rev()
                .find(|item| item["reply"] == true || item["notification"] == true)
                .and_then(|item| item["id"].as_str().map(str::to_owned));
            let found = if in_page.is_some() {
                in_page
            } else if let Some((scan_id, mut scan_thread, mut seen, scan_cutoff)) = reply_scan_start
            {
                let mut found: Option<String> = self
                    .conn
                    .query_row(
                        "SELECT id FROM items WHERE thread_id=?1 AND seq<?2 AND (json_extract(body,'$.reply')=1 OR json_extract(body,'$.notification')=1) ORDER BY seq DESC LIMIT 1",
                        params![&scan_id, first_seq.min(scan_cutoff)],
                        |row| row.get(0),
                    )
                    .optional()?;
                let mut check_upper = scan_cutoff;
                while found.is_none() {
                    let Some((parent, cutoff)) =
                        crate::fork::authorized_fork_parent_conn(&self.conn, &scan_thread)?
                    else {
                        break;
                    };
                    if !seen.insert(parent.id.clone()) {
                        break;
                    }
                    check_upper = check_upper.min(cutoff);
                    found = self
                        .conn
                        .query_row(
                            "SELECT id FROM items WHERE thread_id=?1 AND seq<?2 AND (json_extract(body,'$.reply')=1 OR json_extract(body,'$.notification')=1) ORDER BY seq DESC LIMIT 1",
                            params![&parent.id, check_upper],
                            |row| row.get(0),
                        )
                        .optional()?;
                    scan_thread = parent;
                }
                found
            } else {
                None
            };
            Some(found)
        } else {
            None
        };
        let mut page = json!({"threadId":id,"items":items,"related":related,"before":before});
        if let Some(latest_reply_id) = latest_reply_id {
            page["latestReplyId"] = json!(latest_reply_id);
        }
        Ok(page)
    }

    /// Every item of thread `id` from seq `from` through `through` (to its
    /// newest without one), in seq order: the work a span of `turns` rows
    /// stands for, read when the span opens. `before` is always null: the
    /// range says nothing of what lies before it.
    pub fn transcript_range(&self, id: &str, from: i64, through: Option<i64>) -> Result<Value> {
        self.transcript_range_with_options(id, from, through, false)
    }

    pub(crate) fn transcript_range_with_options(
        &self,
        id: &str,
        from: i64,
        through: Option<i64>,
        lean: bool,
    ) -> Result<Value> {
        self.thread(id)?;
        let through = through.unwrap_or(i64::MAX);
        let mut items = inherited_items(&self.conn, id, from, through, &[], lean)?;
        let select_expr = item_select_expr(lean, ItemRowProjection::Own);
        items.extend(rows(
            &self.conn,
            &format!(
                "SELECT {select_expr} FROM items WHERE thread_id=?1 AND seq>=?2 AND seq<=?3 ORDER BY seq"
            ),
            params![id, from, through],
        )?);
        self.live_running.resolve(Some(id), &mut items);
        for item in &mut items {
            with_needs(&self.conn, id, item)?;
        }
        let related = related_questions(&self.conn, id, &items, &[])?;
        Ok(json!({"threadId":id,"items":items,"related":related,"before":null}))
    }

    /// Item `item` of thread `id` with its seq, alone, for a window that
    /// must find which of its turns holds it.
    pub fn transcript_item(&self, id: &str, item: &str) -> Result<Value> {
        self.transcript_item_with_options(id, item, false)
    }

    pub(crate) fn transcript_item_with_options(
        &self,
        id: &str,
        item: &str,
        lean: bool,
    ) -> Result<Value> {
        self.thread(id)?;
        let select_expr = item_select_expr(lean, ItemRowProjection::Own);
        let mut items = rows(
            &self.conn,
            &format!("SELECT {select_expr} FROM items WHERE thread_id=?1 AND id=?2"),
            params![id, item],
        )?;
        if items.is_empty() {
            items = inherited_items(&self.conn, id, i64::MIN, i64::MAX, &[item], lean)?;
        }
        self.live_running.resolve(Some(id), &mut items);
        for item in &mut items {
            with_needs(&self.conn, id, item)?;
        }
        Ok(json!({"threadId":id,"items":items,"related":[],"before":null}))
    }

    /// Reads the stored `tool.output` string of a single item in `thread_id`
    /// (falling back across authorized fork ancestors when the item is
    /// inherited). Returns `Ok(None)` when the item does not exist or has no
    /// text `tool.output`.
    pub fn tool_output(&self, thread_id: &str, item_id: &str) -> Result<Option<String>> {
        let mut cur_thread = self.thread(thread_id)?;
        let own: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT iif(json_valid(body) AND json_type(body,'$.tool.output')='text', json_extract(body,'$.tool.output'), NULL) FROM items WHERE thread_id=?1 AND id=?2",
                params![thread_id, item_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(output) = own {
            return Ok(output);
        }
        let mut visited = std::collections::HashSet::from([thread_id.to_owned()]);
        let mut upper = i64::MAX;
        while let Some((parent, cutoff)) =
            crate::fork::authorized_fork_parent_conn(&self.conn, &cur_thread)?
        {
            if !visited.insert(parent.id.clone()) {
                break;
            }
            upper = upper.min(cutoff);
            let inherited: Option<Option<String>> = self
                .conn
                .query_row(
                    "SELECT iif(json_valid(body) AND json_type(body,'$.tool.output')='text', json_extract(body,'$.tool.output'), NULL)
                     FROM items
                     WHERE thread_id=?1 AND id=?2 AND seq<?3
                       AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                         OR json_extract(body,'$.notification')=1)",
                    params![&parent.id, item_id, upper],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(output) = inherited {
                return Ok(output);
            }
            cur_thread = parent;
        }
        Ok(None)
    }

    /// Serves a copying fork's latest transcript page directly from its source
    /// thread up to `boundary` so opening a new fork shows its latest messages
    /// immediately without waiting for background history copy to finish.
    ///
    /// Always returns `before: null` (never exposing source sequence numbers as
    /// pagination cursors) and matches `fork::stage_history`'s boundary,
    /// model-membership, and pending-tool semantics so the preview matches the
    /// final copied latest page once copying completes.
    fn fork_preview_transcript_page(&self, id: &str, source: &str, boundary: i64) -> Result<Value> {
        use std::collections::{HashMap, HashSet};

        // Resolve the selected message when `boundary` points at a message-level
        // fork (`modelItem` message or `notification`), checking archived events
        // when the boundary row is no longer in hot `events`.
        let hot_boundary_item: Option<String> = self
            .conn
            .query_row(
                "SELECT json_extract(body,'$.item.id') FROM events
                 WHERE thread_id=?1 AND seq=?2
                   AND (json_extract(body,'$.kind')='notification'
                     OR (json_extract(body,'$.kind')='modelItem' AND json_extract(body,'$.item.type')='message'))",
                params![source, boundary],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let boundary_item_id = match hot_boundary_item {
            Some(item_id) => Some(item_id),
            None => {
                crate::events_archive::newest(&self.conn, source, boundary..=boundary, |body| {
                    let kind = body["kind"].as_str();
                    kind == Some("notification")
                        || (kind == Some("modelItem") && body["item"]["type"] == "message")
                })?
                .and_then(|row| serde_json::from_str::<Value>(&row.body).ok())
                .and_then(|body| body["item"]["id"].as_str().map(str::to_owned))
            }
        };
        let effective_boundary = match boundary_item_id.as_deref() {
            Some(item_id) => {
                let item_seq: Option<i64> = self
                    .conn
                    .query_row(
                        "SELECT seq FROM items WHERE thread_id=?1 AND id=?2",
                        params![source, item_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                item_seq.map_or(boundary, |seq| boundary.max(seq))
            }
            None => boundary,
        };

        let mut candidates = rows(
            &self.conn,
            "SELECT json_set(body,'$.seq',seq) FROM items
             WHERE thread_id=?1 AND seq<=?2
               AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                 OR json_extract(body,'$.notification')=1)
             ORDER BY seq DESC LIMIT 150",
            params![source, effective_boundary],
        )?;
        candidates.reverse();

        let mut need_model: HashSet<String> = candidates
            .iter()
            .filter(|item| {
                item["notification"] != true
                    && item["kind"] != "compaction"
                    && boundary_item_id.as_deref() != item["id"].as_str()
            })
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect();

        let mut confirmed_model: HashSet<String> = HashSet::new();
        let mut hosted_tools: HashSet<String> = HashSet::new();
        let mut tool_ids: HashSet<String> = candidates
            .iter()
            .filter(|item| item["kind"] == "tool")
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect();
        let mut tool_call_owner: HashMap<String, String> = HashMap::new();
        let mut tool_completed: HashSet<String> = HashSet::new();

        let record_model_event =
            |body: &Value,
             need_model: &mut HashSet<String>,
             confirmed_model: &mut HashSet<String>,
             hosted_tools: &mut HashSet<String>,
             tool_ids: &HashSet<String>,
             tool_call_owner: &mut HashMap<String, String>,
             tool_completed: &mut HashSet<String>| {
                let kind = body["kind"].as_str();
                if kind == Some("modelItem") {
                    let item_id = body["item"]["call_id"]
                        .as_str()
                        .or_else(|| body["item"]["id"].as_str());
                    if let Some(item_id) = item_id
                        && need_model.remove(item_id)
                    {
                        confirmed_model.insert(item_id.to_owned());
                    }
                    if let Some(call_id) = body["item"]["call_id"].as_str()
                        && tool_ids.contains(call_id)
                    {
                        match body["item"]["type"].as_str() {
                            Some("function_call") => {
                                let owner =
                                    body["originThreadId"].as_str().unwrap_or(source).to_owned();
                                tool_call_owner.insert(call_id.to_owned(), owner);
                            }
                            Some("function_call_output") => {
                                let out = body["item"]["output"].as_str().unwrap_or_default();
                                if out != river_pilot_harness::compaction::NOT_YET_AVAILABLE
                                    && !river_pilot_harness::context::is_running_placeholder(out)
                                {
                                    tool_completed.insert(call_id.to_owned());
                                }
                            }
                            _ => {}
                        }
                    }
                } else if kind == Some("hostedItem") {
                    let item_id = body["item"]["block"]["tool_use_id"]
                        .as_str()
                        .or_else(|| body["item"]["block"]["id"].as_str())
                        .or_else(|| body["item"]["id"].as_str());
                    if let Some(item_id) = item_id {
                        if need_model.remove(item_id) {
                            confirmed_model.insert(item_id.to_owned());
                        }
                        if tool_ids.contains(item_id) {
                            hosted_tools.insert(item_id.to_owned());
                        }
                    }
                }
            };

        // Strictly bound raw database rows examined under the shared reader lock:
        // scan at most 2,000 rows from `events_thread` in reverse seq order
        // (no SQL kind filter before `LIMIT`, so intervening non-matching events
        // cannot force an unbounded table scan) and stop as soon as every
        // candidate's model membership and tool origin is known. Walking
        // `ORDER BY seq DESC` visits any `function_call_output` before its
        // `function_call`, so once a tool's origin is seen, its completion state
        // at `<= boundary` is already exact.
        const PREVIEW_EVENT_SCAN_LIMIT: i64 = 2_000;
        let missing_tool_origin = |owners: &HashMap<String, String>, hosted: &HashSet<String>| {
            tool_ids
                .iter()
                .any(|call_id| !owners.contains_key(call_id) && !hosted.contains(call_id))
        };
        let mut hot_rows_scanned: i64 = 0;
        if !need_model.is_empty() || !tool_ids.is_empty() {
            let mut stmt = self.conn.prepare_cached(
                "SELECT body FROM events INDEXED BY events_thread
                 WHERE thread_id=?1 AND seq<=?2
                 ORDER BY seq DESC LIMIT ?3",
            )?;
            let mut cursor = stmt.query(params![source, boundary, PREVIEW_EVENT_SCAN_LIMIT])?;
            while (!need_model.is_empty() || missing_tool_origin(&tool_call_owner, &hosted_tools))
                && let Some(row) = cursor.next()?
            {
                hot_rows_scanned += 1;
                let raw: String = row.get(0)?;
                if let Ok(body) = serde_json::from_str::<Value>(&raw)
                    && matches!(body["kind"].as_str(), Some("modelItem" | "hostedItem"))
                {
                    record_model_event(
                        &body,
                        &mut need_model,
                        &mut confirmed_model,
                        &mut hosted_tools,
                        &tool_ids,
                        &mut tool_call_owner,
                        &mut tool_completed,
                    );
                }
            }
        }
        if (!need_model.is_empty() || missing_tool_origin(&tool_call_owner, &hosted_tools))
            && hot_rows_scanned < PREVIEW_EVENT_SCAN_LIMIT
            && crate::events_archive::newest_cold_seq(&self.conn, source)?.is_some()
            && let Some(segment) = crate::events_archive::segments(&self.conn, source, boundary)?
                .into_iter()
                .max_by_key(|seg| seg.last_seq)
        {
            for row in crate::events_archive::load(&self.conn, &segment)? {
                if row.seq <= boundary
                    && let Ok(body) = serde_json::from_str::<Value>(&row.body)
                {
                    record_model_event(
                        &body,
                        &mut need_model,
                        &mut confirmed_model,
                        &mut hosted_tools,
                        &tool_ids,
                        &mut tool_call_owner,
                        &mut tool_completed,
                    );
                }
            }
        }

        // Keep only items that `stage_history` includes at `boundary`.
        candidates.retain(|item| {
            item["notification"] == true
                || item["kind"] == "compaction"
                || item["id"].as_str().is_some_and(|item_id| {
                    boundary_item_id.as_deref() == Some(item_id)
                        || confirmed_model.contains(item_id)
                })
        });
        if candidates.len() > 100 {
            candidates.drain(..candidates.len() - 100);
        }
        tool_ids.retain(|call_id| {
            candidates
                .iter()
                .any(|item| item["id"].as_str() == Some(call_id.as_str()))
        });

        // If `source` recorded events after `boundary`, replace each surviving
        // item's body with its latest snapshot at `seq <= boundary` (within the
        // bounded raw-row scan cap) so updates after the fork point never leak.
        let source_head: i64 = self.conn.query_row(
            "SELECT coalesce(max(seq), 0) FROM events WHERE thread_id=?1",
            [source],
            |row| row.get(0),
        )?;
        if source_head > boundary {
            let mut snapshots: HashMap<String, Value> = HashMap::new();
            let mut wanted: HashSet<String> = candidates
                .iter()
                .filter_map(|item| item["id"].as_str().map(str::to_owned))
                .filter(|item_id| boundary_item_id.as_deref() != Some(item_id.as_str()))
                .collect();
            let mut snap_rows_scanned: i64 = 0;
            if !wanted.is_empty() {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT body FROM events INDEXED BY events_thread
                     WHERE thread_id=?1 AND seq<=?2
                     ORDER BY seq DESC LIMIT ?3",
                )?;
                let mut cursor = stmt.query(params![source, boundary, PREVIEW_EVENT_SCAN_LIMIT])?;
                while !wanted.is_empty()
                    && let Some(row) = cursor.next()?
                {
                    snap_rows_scanned += 1;
                    let raw: String = row.get(0)?;
                    if let Ok(body) = serde_json::from_str::<Value>(&raw)
                        && matches!(body["kind"].as_str(), Some("item" | "notification"))
                        && let Some(item_id) = body["item"]["id"].as_str()
                        && wanted.remove(item_id)
                    {
                        snapshots.insert(item_id.to_owned(), body["item"].clone());
                    }
                }
            }
            if !wanted.is_empty()
                && snap_rows_scanned < PREVIEW_EVENT_SCAN_LIMIT
                && crate::events_archive::newest_cold_seq(&self.conn, source)?.is_some()
                && let Some(segment) =
                    crate::events_archive::segments(&self.conn, source, boundary)?
                        .into_iter()
                        .max_by_key(|seg| seg.last_seq)
            {
                let mut archived: HashMap<String, (i64, Value)> = HashMap::new();
                for row in crate::events_archive::load(&self.conn, &segment)? {
                    if row.seq <= boundary
                        && let Ok(body) = serde_json::from_str::<Value>(&row.body)
                        && matches!(body["kind"].as_str(), Some("item" | "notification"))
                        && let Some(item_id) = body["item"]["id"].as_str()
                        && wanted.contains(item_id)
                        && archived
                            .get(item_id)
                            .is_none_or(|(prev_seq, _)| row.seq > *prev_seq)
                    {
                        archived.insert(item_id.to_owned(), (row.seq, body["item"].clone()));
                    }
                }
                for (item_id, (_, item)) in archived {
                    wanted.remove(&item_id);
                    snapshots.insert(item_id, item);
                }
            }
            if !wanted.is_empty() {
                return Ok(json!({
                    "threadId": id,
                    "items": [],
                    "related": [],
                    "before": Value::Null,
                }));
            }
            for item in &mut candidates {
                let seq = item["seq"].clone();
                if let Some(item_id) = item["id"].as_str()
                    && let Some(mut snap) = snapshots.remove(item_id)
                {
                    snap["seq"] = seq;
                    *item = snap;
                }
            }
        }

        // Match `fork::stage_history` normalization and pending-call substitution.
        for item in &mut candidates {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("request");
            }
            item["threadId"] = json!(id);
            if item["originThreadId"].is_null() {
                item["originThreadId"] = json!(source);
            }
            if matches!(item["state"].as_str(), Some("running" | "pending")) {
                item["state"] = json!("resolved");
            }
            if item["kind"] == "tool"
                && let Some(call_id) = item["id"].as_str()
                && !hosted_tools.contains(call_id)
                && let Some(owner) = tool_call_owner.get(call_id)
                && !tool_completed.contains(call_id)
            {
                let output = format!(
                    "This call belongs to source thread {owner}. Its result was not available at the fork point. It may still run or have side effects in the shared workspace. It is not running in this fork; do not repeat it without checking the source and obtaining authorization."
                );
                item["state"] = json!("resolved");
                item["text"] = json!(&output);
                if let Some(tool) = item.get_mut("tool").and_then(Value::as_object_mut) {
                    tool.insert("output".into(), json!(&output));
                }
            }
        }

        Ok(json!({
            "threadId": id,
            "items": candidates,
            "related": [],
            "before": Value::Null,
            "forkPreview": true,
        }))
    }
}

#[derive(Clone, Copy)]
enum ItemRowProjection {
    Own,
    Inherited(&'static str),
}

/// SQL expression selecting one transcript item row. When `lean` is `true`,
/// completed non-document tool items with non-empty text output omit
/// `tool.output` and duplicated `text`, carrying `tool.outputBytes` (and
/// `tool.prUrl` when a PR tool's URL came only from its output). For
/// [`ItemRowProjection::Inherited`], also rewrites the row as a fork-inherited
/// item for the given SQL parameter (stripping `$.request`, setting `threadId`
/// and `originThreadId`, and settling `running`/`pending` to `resolved`).
fn item_select_expr(lean: bool, projection: ItemRowProjection) -> String {
    let base = match projection {
        ItemRowProjection::Own => "json_set(body,'$.seq',seq)".to_owned(),
        ItemRowProjection::Inherited(thread_param) => format!(
            "json_set(
                json_remove(body,'$.request'),
                '$.seq',seq,
                '$.threadId',{thread_param},
                '$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?1),
                '$.state',CASE WHEN json_extract(body,'$.state') IN ('running','pending')
                    THEN 'resolved' ELSE json_extract(body,'$.state') END
             )"
        ),
    };
    if !lean {
        return base;
    }
    let (settled, removed, extra_fields) = match projection {
        ItemRowProjection::Own => (
            "\n                  AND coalesce(json_extract(body,'$.state'),'') NOT IN ('running','pending')",
            "json_remove(body,'$.tool.output')",
            String::new(),
        ),
        ItemRowProjection::Inherited(thread_param) => (
            "",
            "json_remove(body,'$.request','$.tool.output')",
            format!(
                ",\n                        '$.threadId',{thread_param},\
                 \n                        '$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?1),\
                 \n                        '$.state',CASE WHEN json_extract(body,'$.state') IN ('running','pending')\
                 \n                            THEN 'resolved' ELSE json_extract(body,'$.state') END"
            ),
        ),
    };
    format!(
        "CASE
            WHEN json_valid(body)
              AND json_extract(body,'$.kind')='tool'
              AND json_type(body,'$.tool')='object'
              AND json_type(body,'$.tool.output')='text'
              AND length(CAST(json_extract(body,'$.tool.output') AS BLOB)) > 0{settled}
              AND coalesce(json_extract(body,'$.tool.name'),'') NOT IN ('create_plan','create_brief')
            THEN CASE
                WHEN json_extract(body,'$.tool.name') IN ('attach_pr','detach_pr','pr_status','watch_pr','pr_check_log','merge_pr')
                  AND json_valid(json_extract(body,'$.tool.output'))
                  AND coalesce(
                      json_extract(json_extract(body,'$.tool.output'),'$.pr.url'),
                      json_extract(json_extract(body,'$.tool.output'),'$.url')
                  ) IS NOT NULL
                THEN json_set(
                    {removed},
                    '$.seq',seq,
                    '$.text',''{extra_fields},
                    '$.tool.outputBytes',length(CAST(json_extract(body,'$.tool.output') AS BLOB)),
                    '$.tool.prUrl',coalesce(
                        json_extract(json_extract(body,'$.tool.output'),'$.pr.url'),
                        json_extract(json_extract(body,'$.tool.output'),'$.url')
                    )
                )
                ELSE json_set(
                    {removed},
                    '$.seq',seq,
                    '$.text',''{extra_fields},
                    '$.tool.outputBytes',length(CAST(json_extract(body,'$.tool.output') AS BLOB))
                )
            END
            ELSE {base}
         END"
    )
}

/// The items fork `thread` inherits from its ancestors
/// (`fork::inherited_chain_conn`) as its transcript shows them, with their
/// seqs: from seq `from` through `through`, and with `ids` only those. Its
/// `turns` rows fold the same items; a thread that is no fork inherits none.
pub(crate) fn inherited_items(
    conn: &Connection,
    thread: &str,
    from: i64,
    through: i64,
    ids: &[&str],
    lean: bool,
) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let select_expr = item_select_expr(lean, ItemRowProjection::Inherited("?4"));
    for (ancestor_id, upper, nearer_ids) in crate::fork::inherited_chain_conn(conn, thread)? {
        let ceiling = through.min(upper.saturating_sub(1));
        if ceiling < from {
            continue;
        }
        items.extend(rows(
            conn,
            &format!(
                "SELECT {select_expr}
                FROM items
                WHERE thread_id=?1 AND seq>=?2 AND seq<=?3 AND json_valid(body)
                  AND (?6='[]' OR id IN (SELECT value FROM json_each(?6)))
                  AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                    OR json_extract(body,'$.notification')=1)
                  AND NOT EXISTS(
                      SELECT 1 FROM json_each(?5) AS n
                      JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                        AND own.id=items.id
                        AND own.seq<json_extract(n.value,'$[1]')
                  )
                ORDER BY seq"
            ),
            params![
                &ancestor_id,
                from,
                ceiling,
                thread,
                serde_json::to_string(&nearer_ids)?,
                serde_json::to_string(ids)?
            ],
        )?);
    }
    Ok(items)
}

/// The newest reply or notification fork `thread` inherits, from its
/// nearest ancestor that has one: what a window pages back to when the fork
/// has none of its own.
pub(crate) fn inherited_latest_reply(conn: &Connection, thread: &str) -> Result<Option<String>> {
    for (ancestor_id, upper, nearer_ids) in crate::fork::inherited_chain_conn(conn, thread)?
        .into_iter()
        .rev()
    {
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM items
                    WHERE thread_id=?1 AND seq<?2
                      AND (json_extract(body,'$.reply')=1 OR json_extract(body,'$.notification')=1)
                      AND NOT EXISTS(
                          SELECT 1 FROM json_each(?3) AS n
                          JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                            AND own.id=items.id
                            AND own.seq<json_extract(n.value,'$[1]')
                      )
                    ORDER BY seq DESC LIMIT 1",
                params![&ancestor_id, upper, serde_json::to_string(&nearer_ids)?],
                |row| row.get(0),
            )
            .optional()?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// Gives a notification item of `thread`'s own that names no needs the ones
/// it declared. An item a fork inherited (`originThreadId`) is left as it is.
pub(crate) fn with_needs(conn: &Connection, thread: &str, item: &mut Value) -> Result<()> {
    if item["notification"] == true && item["needs"].is_null() && item["originThreadId"].is_null() {
        item["needs"] = json!(rows(
            conn,
            "SELECT coalesce(json_extract(body,'$.declaration'),json_object('kind',coalesce(json_extract(body,'$.declaredKind'),'decision'),'url',json_extract(body,'$.url'),'title',json_extract(body,'$.title'))) FROM human_decisions WHERE thread_id=?1 AND json_extract(body,'$.itemId')=?2 ORDER BY rowid",
            params![thread, item["id"].as_str()],
        )?);
    }
    Ok(())
}

/// The questions the answers among `items` and `unread` reply to.
pub(crate) fn related_questions(
    conn: &Connection,
    id: &str,
    items: &[Value],
    unread: &[crate::queue::QueuedMessage],
) -> Result<Vec<Value>> {
    let references: Vec<&str> = items
        .iter()
        .filter(|item| item["kind"] == "user")
        .filter_map(|item| {
            item["answerTo"]
                .as_str()
                .or_else(|| item["id"].as_str()?.strip_prefix("answer-"))
        })
        .chain(
            unread
                .iter()
                .filter_map(|answer| answer.answer_to.as_deref()),
        )
        .collect();
    rows(
        conn,
        "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 AND id IN (SELECT value FROM json_each(?2)) AND json_extract(body,'$.kind')='question'",
        params![id, serde_json::to_string(&references)?],
    )
}

impl Store {
    /// Drives one bounded chunk of `log_latest_backfill` on this connection,
    /// returning `true` when complete.
    pub fn backfill_log_latest_chunk(&mut self, limit_rows: usize) -> Result<bool> {
        const TIME_BUDGET: std::time::Duration = std::time::Duration::from_millis(150);
        let Some(chunk) =
            crate::log::read_latest_backfill_chunk(&self.conn, None, limit_rows, TIME_BUDGET)?
        else {
            return Ok(true);
        };
        crate::log::apply_latest_backfill_chunk(&mut self.conn, &chunk)
    }

    pub(crate) fn threads_since_changes(
        snapshot: &Connection,
        after: i64,
        use_materialized: bool,
    ) -> Result<ThreadsSinceChanges> {
        let changed: Vec<(String, Option<bool>)> = if use_materialized {
            snapshot
                .prepare_cached("SELECT key, owned FROM log_threads_latest WHERE seq>?1")?
                .query_map([after], |row| Ok((row.get(0)?, Some(row.get(1)?))))?
                .collect::<rusqlite::Result<_>>()?
        } else {
            snapshot
                .prepare_cached(
                    "SELECT key, owned FROM log WHERE seq IN
                        (SELECT max(seq) FROM log WHERE seq>?1 AND tbl='threads' GROUP BY key)",
                )?
                .query_map([after], |row| Ok((row.get(0)?, Some(row.get(1)?))))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut item_changed: Vec<String> = if use_materialized {
            snapshot
                .prepare_cached("SELECT thread_id FROM log_items_latest WHERE seq>?1")?
                .query_map([after], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?
        } else {
            snapshot
                .prepare_cached(
                    "SELECT DISTINCT thread_id FROM log
                        WHERE seq>?1 AND owned=1 AND tbl='items' AND thread_id IS NOT NULL",
                )?
                .query_map([after], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        // Propagate pre-cutoff ancestor item edits/deletions and durable
        // inheritance invalidations (`fork_inheritance_cleared`) into dependent
        // forks so complete replicas re-fetch `items_since` before advancing
        // their cursors, without marking forks dirty on routine parent activity.
        let head = crate::log::head(snapshot)?.0;
        let mut seen: std::collections::HashSet<String> = item_changed.iter().cloned().collect();
        for (fork_id, _) in crate::fork::affected_forks_in_range_conn(snapshot, None, after, head)?
        {
            if seen.insert(fork_id.clone()) {
                item_changed.push(fork_id);
            }
        }
        for fork_id in crate::fork::inheritance_cleared_in_range_conn(snapshot, after, head)? {
            if seen.insert(fork_id.clone()) {
                item_changed.push(fork_id);
            }
        }
        Ok(ThreadsSinceChanges {
            changed,
            item_changed,
        })
    }

    /// What `Request::SnapshotSince` answers with: this host's thread rows
    /// that changed after log seq `after` of store `generation`, and those
    /// named in `refresh` whatever their age, read at one point. A thread
    /// in `refresh` that is not this host's is among `others`. `None` when
    /// a whole snapshot must be taken instead: the cursor is from another
    /// generation, past the head, older than the oldest entry kept, more
    /// than `seqs` behind, or the rows exceed `bytes`.
    pub fn threads_since(
        &self,
        generation: &str,
        after: i64,
        refresh: &[String],
        seqs: i64,
        bytes: usize,
    ) -> Result<Option<ThreadsSince>> {
        let _snapshot = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        let through = crate::log::head(&self.conn)?.0;
        if !crate::log::holds(&self.conn, generation, after, through)? || through - after > seqs {
            return Ok(None);
        }
        let use_materialized = crate::log::latest_backfill_done(&self.conn)?;
        let ThreadsSinceChanges {
            mut changed,
            item_changed,
        } = Self::threads_since_changes(&self.conn, after, use_materialized)?;
        let logged: HashSet<String> = changed.iter().map(|(id, _)| id.clone()).collect();
        changed.extend(
            refresh
                .iter()
                .filter(|id| !logged.contains(*id))
                .map(|id| (id.clone(), None)),
        );
        let mut since = ThreadsSince {
            threads: Vec::new(),
            deleted: Vec::new(),
            others: Vec::new(),
            item_changed,
            count: self.conn.query_row(
                "SELECT count(*) FROM threads WHERE json_extract(body,'$.host')=?1",
                [&self.host],
                |row| row.get(0),
            )?,
            through,
        };
        let mut held = 0;
        for (id, owned) in changed {
            match (self.find_thread(&id)?, owned) {
                (Some(thread), _) if thread.host == self.host => {
                    held += serde_json::to_vec(&thread)?.len();
                    if held > bytes {
                        return Ok(None);
                    }
                    since.threads.push(thread);
                }
                (Some(_), _) | (None, None) => since.others.push(id),
                (None, Some(true)) => since.deleted.push(id),
                (None, Some(false)) => {}
            }
        }
        since.threads = self.views(&since.threads)?;
        Ok(Some(since))
    }

    /// The change signal of this host's settled retired threads: the log
    /// generation, and each thread's newest change-log seq by id
    /// (`SETTLED`). A hub that fetched one whole at that seq, in that
    /// generation, still holds every row of it.
    pub fn retired_change_seqs(&self) -> Result<(String, HashMap<String, i64>)> {
        let _snapshot = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        let generation = crate::log::generation(&self.conn)?;
        let mut statement = self.conn.prepare(&format!(
            "SELECT t.id, (SELECT max(seq) FROM log WHERE log.thread_id=t.id) FROM threads t WHERE json_extract(t.body,'$.host')=?1 AND json_extract(t.body,'$.placement')='retired' AND {SETTLED}"
        ))?;
        let seqs = statement
            .query_map([&self.host], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
            })?
            .filter_map(|row| match row {
                Ok((id, Some(seq))) => Some(Ok((id, seq))),
                Ok((_, None)) => None,
                Err(error) => Some(Err(error)),
            })
            .collect::<rusqlite::Result<_>>()?;
        Ok((generation, seqs))
    }

    /// Items appended to `id` after `after_seq`, and the current body of
    /// each item in `refresh`, in seq order, each carrying its `seq`, all
    /// read at one point. A whole fetch (`after_seq` 0, no refresh) also
    /// carries `changeGeneration` and `changeSeq`, the change signal the
    /// rows it returns are current to; `changeSeq` is null while the thread
    /// is not `SETTLED`.
    ///
    /// What tells a replica which items were discarded: `gone`, the items
    /// deleted after the log cursor `gone_after` and those of `confirm`
    /// this host does not have, when the log still holds every entry after
    /// the cursor, the cursor is at most `GONE_BEHIND` entries behind, and
    /// `confirm` and `gone` each number at most `GONE`; else `ids`, every id
    /// the thread has. `goneThrough` is the cursor to ask from next time.
    ///
    /// `changed` adds the items with a log entry after `gone_after`, which
    /// brings the pages of `items_page` to this one point, and the answer
    /// says `changed`; `{"rebase": true}` when `gone` cannot be told.
    pub fn items_since(
        &self,
        id: &str,
        after_seq: i64,
        refresh: &[String],
        gone_after: Option<&(String, i64)>,
        confirm: &[String],
        changed: bool,
    ) -> Result<Value> {
        let _snapshot = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        self.thread(id)?;
        let through = crate::log::head(&self.conn)?.0;
        let authorized_chain = crate::fork::inherited_chain_conn(&self.conn, id)?;
        let mut gone = None;
        if let Some((generation, after)) = gone_after
            && confirm.len() <= GONE
            && crate::log::holds(&self.conn, generation, *after, through)?
            && through - after <= GONE_BEHIND
        {
            // If `id`'s inheritance link was cleared or invalidated after
            // `after` (ancestor/self `flags`/`deleted`/`host` change, deletion,
            // replacement, or materialization), force full reconciliation
            // (`gone = None` / `rebase: true`) so replicas never retain revoked
            // prefixes or stay truncated after access is restored.
            let ancestor_invalidated =
                crate::fork::inheritance_cleared_after_conn(&self.conn, id, *after)?;
            if !ancestor_invalidated {
                let mut deleted = rows(
                    &self.conn,
                    "SELECT json_quote(json_extract(key,'$[1]')) FROM log INDEXED BY log_thread
                        WHERE thread_id=?1 AND seq>?2 AND tbl='items'
                            AND NOT EXISTS (SELECT 1 FROM items WHERE thread_id=?1 AND id=json_extract(log.key,'$[1]'))
                    UNION
                    SELECT json_quote(value) FROM json_each(?4)
                        WHERE NOT EXISTS (SELECT 1 FROM items WHERE thread_id=?1 AND id=value)
                    LIMIT ?3",
                    params![id, after, GONE as i64 + 1, serde_json::to_string(confirm)?],
                )?;
                if !authorized_chain.is_empty() {
                    let mut still_inherited: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    if !confirm.is_empty() {
                        let confirm_json = serde_json::to_string(confirm)?;
                        for (ancestor_id, upper, nearer_ids) in &authorized_chain {
                            let nearer_json = serde_json::to_string(nearer_ids)?;
                            for val in rows(
                                &self.conn,
                                "SELECT json_quote(id) FROM items
                                 WHERE thread_id=?1 AND seq<?2 AND id IN (SELECT value FROM json_each(?3))
                                   AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                                     OR json_extract(body,'$.notification')=1)
                                   AND NOT EXISTS(
                                       SELECT 1 FROM json_each(?4) AS n
                                       JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                                         AND own.id=items.id
                                         AND own.seq<json_extract(n.value,'$[1]')
                                   )",
                                params![ancestor_id, upper, &confirm_json, &nearer_json],
                            )? {
                                if let Some(s) = val.as_str() {
                                    still_inherited.insert(s.to_owned());
                                }
                            }
                        }
                    }
                    if !still_inherited.is_empty() {
                        deleted.retain(|val| {
                            !val.as_str().is_some_and(|s| still_inherited.contains(s))
                        });
                    }
                    // Include items deleted from any authorized ancestor since `after`.
                    let mut seen_deleted: std::collections::HashSet<String> = deleted
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect();
                    for (ancestor_id, _, nearer_ids) in &authorized_chain {
                        let nearer_json = serde_json::to_string(nearer_ids)?;
                        for val in rows(
                            &self.conn,
                            "SELECT json_quote(json_extract(key,'$[1]')) FROM log INDEXED BY log_thread
                             WHERE thread_id=?1 AND seq>?2 AND tbl='items'
                               AND NOT EXISTS(SELECT 1 FROM items WHERE thread_id=?1 AND id=json_extract(log.key,'$[1]'))
                               AND NOT EXISTS(
                                   SELECT 1 FROM json_each(?4) AS n
                                   JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                                     AND own.id=json_extract(log.key,'$[1]')
                                     AND own.seq<json_extract(n.value,'$[1]')
                               )
                             LIMIT ?3",
                            params![ancestor_id, after, GONE as i64 + 1, &nearer_json],
                        )? {
                            if let Some(s) = val.as_str()
                                && seen_deleted.insert(s.to_owned())
                            {
                                deleted.push(val);
                            }
                        }
                    }
                }
                gone = (deleted.len() <= GONE).then_some(deleted);
            }
        }
        if changed && gone.is_none() {
            return Ok(json!({"threadId": id, "rebase": true}));
        }
        let changed_after = gone_after
            .filter(|_| changed)
            .map_or(i64::MAX, |(_, after)| *after);
        // Legacy complete-replica callers pass `changed = false`; still include
        // ancestor item edits after `gone_after` (e.g. a pre-compaction tool
        // finishing on the parent) AND return all currently authorized inherited
        // item bodies whenever incremental `gone` reconciliation is unavailable
        // (expired cursor, > GONE_BEHIND, generation mismatch, or ancestor
        // invalidation) so restored prefixes arrive with their bodies.
        let ancestor_changed_after = gone_after.map_or(i64::MAX, |(_, after)| *after);
        let inherited_after = if !changed && gone.is_none() {
            0
        } else {
            after_seq
        };
        let mut items = crate::fork::inherited_items_since_conn(
            &self.conn,
            id,
            inherited_after,
            refresh,
            ancestor_changed_after,
        )?;
        items.extend(rows(
            &self.conn,
            "WITH wanted(id) AS (
                SELECT id FROM items INDEXED BY items_thread_seq WHERE thread_id=?1 AND seq>?2
                UNION SELECT value FROM json_each(?3)
                UNION SELECT json_extract(key,'$[1]') FROM log INDEXED BY log_thread WHERE thread_id=?1 AND seq>?4 AND tbl='items')
            SELECT json_set(items.body,'$.seq',items.seq) FROM wanted CROSS JOIN items ON items.thread_id=?1 AND items.id=wanted.id
                ORDER BY items.seq",
            params![id, after_seq, serde_json::to_string(refresh)?, changed_after],
        )?);
        self.live_running.resolve(Some(id), &mut items);
        let up_to: Option<i64> = self
            .conn
            .query_row("SELECT max(seq) FROM events", [], |row| row.get(0))
            .optional()?
            .flatten();
        let mut answer = json!({
            "threadId": id,
            "items": items,
            "upTo": up_to.unwrap_or(0),
            "goneThrough": through,
            "changeGeneration": crate::log::generation(&self.conn)?,
        });
        if changed {
            answer["changed"] = json!(true);
        }
        match gone {
            Some(gone) => answer["gone"] = json!(gone),
            None => {
                let mut ids: Vec<Value> =
                    crate::fork::inherited_item_ids_and_seqs_conn(&self.conn, id)?
                        .into_iter()
                        .map(|(item_id, _)| json!(item_id))
                        .collect();
                ids.extend(rows(
                    &self.conn,
                    "SELECT json_quote(id) FROM items WHERE thread_id=?1",
                    [id],
                )?);
                answer["ids"] = json!(ids);
            }
        }
        if after_seq == 0 && refresh.is_empty() {
            let change_seq: Option<i64> = self
                .conn
                .query_row(
                    &format!(
                        "SELECT (SELECT max(seq) FROM log WHERE log.thread_id=t.id) FROM threads t WHERE t.id=?1 AND {SETTLED}"
                    ),
                    [id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            answer["changeSeq"] = json!(change_seq);
        }
        Ok(answer)
    }

    /// One page of `id` for a replica fetching the whole thread: the items
    /// after `after_seq` in seq order, up to `limit` bytes of them and at
    /// least one, read at one point, and `more` when others follow. Pages
    /// are read at different points: `goneThrough` of the first is the
    /// cursor `items_since` with `changed` brings them to one point from.
    pub fn items_page(&self, id: &str, after_seq: i64, limit: usize) -> Result<Value> {
        let _snapshot = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        self.thread(id)?;
        let through = crate::log::head(&self.conn)?.0;
        let up_to: Option<i64> = self
            .conn
            .query_row("SELECT max(seq) FROM events", [], |row| row.get(0))
            .optional()?
            .flatten();
        let (mut items, mut bytes, mut more) =
            crate::fork::inherited_items_page_conn(&self.conn, id, after_seq, limit)?;
        if !more {
            let mut statement = self.conn.prepare(
                "SELECT json_set(body,'$.seq',seq) FROM items INDEXED BY items_thread_seq WHERE thread_id=?1 AND seq>?2 ORDER BY seq",
            )?;
            let mut found = statement.query(params![id, after_seq])?;
            while let Some(row) = found.next()? {
                let raw: String = row.get(0)?;
                let mut item = serde_json::from_str::<Value>(&raw)?;
                self.live_running
                    .resolve(Some(id), std::slice::from_mut(&mut item));
                let item_len = if item["state"] == "running" {
                    item.to_string().len()
                } else {
                    raw.len()
                };
                if !items.is_empty() && bytes + item_len > limit {
                    more = true;
                    break;
                }
                bytes += item_len;
                items.push(item);
            }
        }
        Ok(json!({
            "threadId": id,
            "items": items,
            "more": more,
            "upTo": up_to.unwrap_or(0),
            "goneThrough": through,
            "changeGeneration": crate::log::generation(&self.conn)?,
        }))
    }

    /// Whether `item_id` carries the reply marker the thread's `reply` event
    /// may have set on it.
    pub fn item_is_reply(&self, thread_id: &str, item_id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT json_extract(body,'$.reply') FROM items WHERE thread_id=?1 AND id=?2",
                params![thread_id, item_id],
                |row| row.get::<_, Option<bool>>(0),
            )
            .optional()?
            .flatten()
            .unwrap_or(false))
    }

    /// Marks `item_id` as the thread's reply on a replica, as the owner's
    /// `reply` event said it did on its copy.
    pub fn replica_mark_reply(&mut self, thread_id: &str, item_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE items SET body=json_set(body,'$.reply',json('true'),'$.display','reply') WHERE thread_id=?1 AND id=?2",
            params![thread_id, item_id],
        )?;
        Ok(())
    }

    pub fn set_item_seq(&self, item: &mut Value) -> Result<()> {
        let thread = item["threadId"]
            .as_str()
            .context("Item thread ID is missing")?;
        let id = item["id"].as_str().context("Item ID is missing")?;
        let seq: i64 = self
            .conn
            .query_row(
                "SELECT seq FROM items WHERE thread_id=?1 AND id=?2",
                params![thread, id],
                |row| row.get(0),
            )
            .with_context(|| {
                format!("Reading transcript sequence for item {id} in thread {thread}")
            })?;
        item["seq"] = json!(seq);
        Ok(())
    }

    #[cfg(test)]
    pub fn snapshot(&self) -> Result<Value> {
        Ok(
            json!({"threads":self.threads()?,"items":rows(&self.conn,"SELECT body FROM items ORDER BY seq",[])?,"queued":self.queued(None)?,"activity":self.edit_activity(None)?,"alerts":self.alert_counts()?}),
        )
    }

    /// Undelivered peer events per recipient.
    pub fn inbox_counts(&self) -> Result<HashMap<String, i64>> {
        let mut query = self.conn.prepare(
            "SELECT recipient,count(*) FROM peer_inbox WHERE consumed=0 GROUP BY recipient
             UNION ALL SELECT thread_id,pending FROM replica_inbox WHERE pending>0 AND thread_id IN (SELECT id FROM threads)",
        )?;
        Ok(query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn inbox_pending(&self, owner: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM peer_inbox WHERE recipient=?1 AND consumed=0",
            [owner],
            |row| row.get(0),
        )?)
    }

    pub fn alert_counts(&self) -> Result<HashMap<String, i64>> {
        let mut query = self.conn.prepare(
            "SELECT thread_id,count(*) FROM items WHERE json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved' GROUP BY thread_id",
        )?;
        Ok(query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn latest_error(&self, id: &str) -> Result<String> {
        let text: Option<String> = self.conn.query_row(
            "SELECT json_extract(body,'$.text') FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='error' ORDER BY seq DESC LIMIT 1",
            [id],
            |row| row.get(0),
        ).optional()?;
        Ok(text.unwrap_or_else(|| "Turn failed".into()))
    }

    pub fn dismiss_error(&mut self, id: &str, item: &str) -> Result<Thread> {
        self.writable(id)?;
        let mut thread = self.thread(id)?;
        if thread.status != Status::Failed {
            return Ok(thread);
        }
        let latest: Option<String> = self.conn.query_row(
            "SELECT id FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='error' ORDER BY seq DESC LIMIT 1",
            [id],
            |row| row.get(0),
        ).optional()?;
        if latest.as_deref() != Some(item) {
            bail!(
                "Error {item} is not the latest error in thread {id}. View the latest error before dismissing it."
            );
        }
        thread.status = Status::Idle;
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE threads SET body=?2 WHERE id=?1",
            params![id, serde_json::to_string(&thread)?],
        )?;
        tx.execute(
            "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'error_dismissed','Dismissed thread error',?2)",
            params![id, json!({"item":item}).to_string()],
        )?;
        tx.commit()?;
        Ok(thread)
    }

    /// A transcript item's recorded body, or `None` when the thread has
    /// no item with that ID.
    pub fn item(&self, id: &str, item: &str) -> Result<Option<Value>> {
        let mut found = self
            .conn
            .query_row(
                "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
                params![id, item],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|body| serde_json::from_str(&body).context("decoding transcript item"))
            .transpose()?;
        if let Some(ref mut value) = found {
            self.live_running
                .resolve(Some(id), std::slice::from_mut(value));
        }
        Ok(found)
    }

    /// The `rev` stored with `item`, if it has one.
    pub fn item_rev(&self, id: &str, item: &str) -> Result<Option<u64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT json_extract(body,'$.rev') FROM items WHERE thread_id=?1 AND id=?2",
                params![id, item],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()
            .context("reading an item's revision")?
            .flatten()
            .and_then(|rev| u64::try_from(rev).ok()))
    }

    pub fn dismiss_alert(&mut self, id: &str, item: &str) -> Result<Value> {
        let mut alert = self
            .item(id, item)?
            .with_context(|| format!("Alert {item} not found in thread {id}"))?;
        if alert["threadId"] != id || alert["kind"] != "system" {
            bail!("Item {item} in thread {id} is not a system alert");
        }
        if alert["state"] != "resolved" {
            alert["state"] = json!("resolved");
            self.event(&json!({"kind":"item","threadId":id,"item":alert}))?;
        }
        Ok(alert)
    }

    pub(crate) fn new_thread(
        &self,
        id: &str,
        title: &str,
        workspace: &Workspace,
    ) -> Result<Thread> {
        Uuid::parse_str(id).context("invalid thread ID")?;
        if title.trim().is_empty() {
            bail!("Thread title must not be empty");
        }
        if self.thread(id).is_ok() {
            bail!("Thread already exists: {id}");
        }
        Ok(Thread {
            id: id.into(),
            title: title.trim().into(),
            cwd: workspace.cwd.clone(),
            effort: String::new(),
            model: String::new(),
            window: 0,
            context_window: None,
            instructions: String::new(),
            instructions_file: None,
            standing_orders: String::new(),
            scratchpad: String::new(),
            scratchpad_revision: 0,
            rev: 0,
            hub_rev: 0,
            unread_rev: None,
            placement: Placement::Active,
            hold: String::new(),
            position: self.next_position()?,
            last_used_at: self.now()?,
            user_model_at: None,
            draft: String::new(),
            document: String::new(),
            scroll: 0.0,
            scroll_anchor: None,
            status: Status::Idle,
            retry: None,
            failed_on: None,
            compacting: false,
            running_tools: Vec::new(),
            waiting_on_tools: false,
            active_turn: false,
            unread: false,
            setup: None,
            remote: None,
            untitled: false,
            closable: false,
            queue_paused: false,
            stopped_by_all: false,
            interrupted_by_all: false,
            stopped_by_user: false,
            warp: None,
            parent: None,
            forked_from: None,
            delegation: None,
            peer_only: false,
            background_turn: false,
            request_id: None,
            retire_on_idle: false,
            sleep: None,
            reminder: None,
            style: crate::style::ThreadStyle::default(),
            publication: None,
            published: None,
            delegate: false,
            code_mode: false,
            flags: std::collections::BTreeSet::new(),
            allowed: Vec::new(),
            persistent: None,
            nudge: None,
            waiting_for: None,
            host: self.host.clone(),
            moved_to: None,
            lease: 0,
            role: None,
            memory_agent: false,
            memory_hold: false,
            dreaming: false,
            reports_to: None,
            delivery: None,
            acknowledged: None,
            restart_notice_at: None,
            worktree_removed: None,
            privacy_locked: false,
            no_trace: false,
            deleted: false,
        })
    }

    pub(crate) fn data_root(&self) -> &Path {
        &self.root
    }

    pub fn create(&mut self, id: &str, title: &str, workspace: Workspace) -> Result<Thread> {
        self.create_marked(id, title, workspace, None, Default::default(), None)
    }

    pub(crate) fn create_with_flags_and_warp(
        &mut self,
        id: &str,
        title: &str,
        ws: Workspace,
        warp: Option<(&str, WarpGate<'_>)>,
        flags: BTreeSet<String>,
    ) -> Result<Thread> {
        self.create_marked(id, title, ws, warp, flags, None)
    }

    /// Creates the thread an import of the session at `path` fills, with its
    /// `import_started` journal entry in the same transaction: no thread an import
    /// made is ever without the proof `discard_unfinished_import` asks for.
    pub fn create_import(
        &mut self,
        id: &str,
        title: &str,
        workspace: Workspace,
        source: Value,
        path: &str,
    ) -> Result<Thread> {
        self.create_import_with_flags(
            id,
            title,
            workspace,
            source,
            path,
            std::collections::BTreeSet::new(),
        )
    }

    pub fn create_import_with_flags(
        &mut self,
        id: &str,
        title: &str,
        workspace: Workspace,
        source: Value,
        path: &str,
        flags: std::collections::BTreeSet<String>,
    ) -> Result<Thread> {
        let marker = json!({"source": source, "path": path});
        self.create_marked(
            id,
            title,
            workspace,
            None,
            flags,
            Some((
                "import_started",
                &format!("Importing session {path}"),
                marker,
            )),
        )
    }

    fn create_marked(
        &mut self,
        id: &str,
        title: &str,
        mut workspace: Workspace,
        warp: Option<(&str, WarpGate<'_>)>,
        flags: std::collections::BTreeSet<String>,
        marker: Option<(&str, &str, Value)>,
    ) -> Result<Thread> {
        crate::worktree_cleanup::admit(&workspace.cwd)?;
        let thread = self.atomically("create_thread", |store| {
            let mut thread = store.new_thread(id, title, &workspace)?;
            thread.flags = flags;
            if workspace.observed_at.is_empty() {
                workspace.observed_at = store.now()?;
            }
            if let Some((w, g)) = warp {
                let wid = store.warp(w)?.id;
                authorize_warp_write(store, g, WTarget::Create(&thread.flags), Some(&wid))?;
                thread.warp = Some(wid.clone());
                thread.position = store.conn.query_row(
                    "SELECT coalesce((SELECT max(json_extract(body,'$.position')) FROM threads WHERE json_extract(body,'$.placement')='active' AND json_extract(body,'$.warp')=?1)+1,?2)",
                    params![&wid, thread.position],
                    |row| row.get(0),
                )?;
                store.conn.execute(
                    "UPDATE threads SET body=json_set(body,'$.position',json_extract(body,'$.position')+1) WHERE json_extract(body,'$.placement')='active' AND json_extract(body,'$.position')>=?1",
                    [thread.position],
                )?;
            }
            let c = &store.conn;
            c.execute("INSERT INTO threads VALUES(?1,?2)", params![id, serde_json::to_string(&thread)?])?;
            sync_flag_schema_version_for_change(c, false, !thread.flags.is_empty())?;
            let ws_json = serde_json::to_string(&workspace)?;
            c.execute("INSERT INTO workspaces(thread_id,body) VALUES(?1,?2)", params![id, &ws_json])?;
            c.execute("INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'created',?2,?3)", params![id, title, &ws_json])?;
            if let Some((kind, text, data)) = marker {
                c.execute("INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,?2,?3,?4)", params![id, kind, text, data.to_string()])?;
            }
            Ok(thread)
        })?;
        record_flagged_thread(&self.host, &thread.id, &thread.flags);
        Ok(thread)
    }

    /// Runs `write` inside an atomic SQLite write transaction: every change it
    /// makes commits together, or none does. Outer transactions start with
    /// `BEGIN IMMEDIATE` so initial reads cannot hit un-retried WAL upgrade
    /// `SQLITE_BUSY` against a concurrent writer; nested calls use a savepoint
    /// so an inner error rolls back only the inner work. What `write` left in
    /// memory goes with a rollback too: `ThreadCache` (which a rollback to a
    /// savepoint does not notify via `rollback_hook`), queued watch digests,
    /// and settled requests, which modules hear of once the outer
    /// transaction commits.
    pub(crate) fn atomically<T>(
        &mut self,
        name: &str,
        write: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let outer = self.conn.is_autocommit();
        if outer {
            self.conn.execute_batch("BEGIN IMMEDIATE")?;
            self.settled_outbox = Some(Vec::new());
        } else {
            self.conn.execute_batch(&format!("SAVEPOINT {name}"))?;
        }
        let queued = self.watch_outbox.len();
        let settled = self.settled_outbox.as_ref().map_or(0, Vec::len);
        let share_revokes_len = self.pending_share_revokes.borrow().len();
        let needs_snapshot = self.needs_outbox.borrow().clone();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(self)));
        let rollback = move |this: &mut Self| {
            this.threads.invalidate_all();
            this.watch_outbox.truncate(queued);
            if let Some(outbox) = &mut this.settled_outbox {
                outbox.truncate(settled);
            }
            this.pending_share_revokes
                .borrow_mut()
                .truncate(share_revokes_len);
            *this.needs_outbox.borrow_mut() = needs_snapshot;
            let res = if this.conn.is_autocommit() {
                Ok(())
            } else if outer {
                this.conn.execute_batch("ROLLBACK")
            } else {
                this.conn
                    .execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}"))
            };
            // On outer rollback, restore the cache from committed SQLite state. On nested
            // savepoint rollback, merge only (re-add, never remove) so flags retained for an
            // uncommitted outer deletion stay protected in `FLAGGED_THREADS`.
            if outer {
                let _ = this.reload_flagged_threads_cache();
            } else {
                let _ = this.merge_flagged_threads_cache();
            }
            res
        };
        let ended = match &outcome {
            Ok(Ok(_)) => {
                let commit_sql = if outer {
                    "COMMIT".to_owned()
                } else {
                    format!("RELEASE {name}")
                };
                match self.conn.execute_batch(&commit_sql) {
                    Ok(()) => {
                        if outer && self.take_deferred_flag_clear() {
                            let _ = self.reload_flagged_threads_cache();
                        }
                        Ok(())
                    }
                    Err(error) => {
                        let _ = rollback(self);
                        Err(error).with_context(|| format!("committing transaction {name}"))
                    }
                }
            }
            _ => rollback(self).with_context(|| format!("rolling back transaction {name}")),
        };
        let settled = if outer {
            self.settled_outbox.take()
        } else {
            None
        };
        match outcome {
            Ok(result) => {
                ended?;
                if let (Some(settled), Ok(_)) = (settled, &result) {
                    crate::team_sharing::enqueue_settled_external_replies(&self.root, &settled);
                    crate::delegation::announce_settled(settled);
                }
                if outer && result.is_ok() {
                    self.flush_pending_share_revokes();
                }
                result
            }
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    /// Fails when the thread appends on another host, or a move to another
    /// host is in flight: this copy takes no input until it holds the lease.
    pub fn require_lease(&self, thread: &Thread) -> Result<()> {
        if !self.owns(thread) {
            bail!(
                "Thread {} runs on another host ({}); this daemon holds a replica and takes no input for it",
                thread.title,
                thread.host
            );
        }
        match &thread.moved_to {
            None => Ok(()),
            Some(moved) if moved.pending => bail!(
                "Thread {} is moving to {} ({}) since {}; it takes no input until the move is confirmed. Retry the move to resolve it",
                thread.title,
                moved.name,
                moved.host,
                moved.at
            ),
            Some(moved) => bail!(
                "Thread {} moved to {} ({}) at {}; send to it there, or move it back here",
                thread.title,
                moved.name,
                moved.host,
                moved.at
            ),
        }
    }

    /// Fails with `Deleted` when thread `id` was deleted. Every store write
    /// to a thread's own rows checks it first.
    pub fn writable(&self, id: &str) -> Result<()> {
        writable(&self.conn, id)
    }

    /// Whether thread `id` was deleted. Sweepers skip such a thread rather
    /// than fail on it.
    pub fn deleted(&self, id: &str) -> Result<bool> {
        deleted(&self.conn, id)
    }

    /// Marks thread `id` deleted: retired, retitled, and emptied of its
    /// settings, its warp and its parent. Only the row changes; its other
    /// rows stay until they are purged.
    pub fn mark_deleted(&mut self, id: &str) -> Result<Thread> {
        let mut thread = self.thread(id)?;
        thread.deleted = true;
        thread.title = "Deleted thread".into();
        thread.placement = Placement::Retired;
        thread.allowed.clear();
        thread.warp = None;
        thread.parent = None;
        thread.delegation = None;
        thread.instructions.clear();
        thread.instructions_file = None;
        thread.standing_orders.clear();
        thread.draft.clear();
        thread.document.clear();
        thread.scratchpad.clear();
        thread.waiting_for = None;
        let body = serde_json::to_string(&thread)?;
        let flagged = !thread.flags.is_empty();
        let has_shares =
            crate::artifact_shares::thread_has_active_or_in_flight_shares_conn(&self.conn, id)?;
        let mark_tx = |store: &mut Self| -> Result<usize> {
            atomically_conn(&store.conn, "mark_deleted", |conn| {
                conn.execute("UPDATE threads SET body=?2 WHERE id=?1", params![id, body])?;
                crate::fork::invalidate_inherited_turns_conn(conn, id)?;
                crate::placement_undo::invalidate_conn(conn, id)?;
                crate::delegation::relog_owned_requests_for_flag_change(conn, id, &store.host)?;
                let marked =
                    crate::artifact_shares::mark_thread_shares_pending_revoke_conn(conn, id)?;
                if marked > 0 {
                    sync_flag_schema_version_conn(conn)?;
                } else {
                    sync_flag_schema_version_for_change(conn, flagged, flagged)?;
                }
                Ok(marked)
            })
        };
        let revoked_shares = if self.conn.is_autocommit() && has_shares {
            self.with_durable_commit(mark_tx)?
        } else {
            mark_tx(self)?
        };
        record_flagged_thread(&self.host, &thread.id, &thread.flags);
        if revoked_shares > 0 {
            self.queue_share_revoke_notify(id);
        }
        Ok(thread)
    }

    /// Records thread `id` of `peer` as deleted for good when this store
    /// has no copy of it yet, as when the owner's deletion arrives before
    /// the answer that made it: the answer then finds it deleted, and is no
    /// thread again.
    pub fn record_deleted_replica_tombstone(&mut self, peer: &str, id: &str) -> Result<()> {
        if self.find_thread(id)?.is_some() {
            return Ok(());
        }
        let mut thread = self.new_thread(
            id,
            "Deleted thread",
            &Workspace {
                cwd: String::new(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: self.now()?,
                remote: None,
            },
        )?;
        thread.host = peer.to_owned();
        thread.placement = Placement::Retired;
        thread.deleted = true;
        self.replica_put_thread(&thread)?;
        Ok(())
    }

    /// Storage-only tests have no runtime to notify after commit.
    #[cfg(any(test, feature = "test-support"))]
    pub fn delete_thread(&mut self, id: &str) -> Result<Thread> {
        self.delete_thread_with_effects(id)
            .map(|(thread, _)| thread)
    }

    /// Deletes thread `id` for good, from any placement: checks, in one
    /// savepoint with the write, that it is owned here, idle, not being set
    /// up or copied (`setting_up`), not published, and has no live
    /// subthread, then marks it deleted. Its other rows are left for
    /// `crate::purge`.
    pub(crate) fn delete_thread_with_effects(
        &mut self,
        id: &str,
    ) -> Result<(Thread, crate::placement_undo::Settlement)> {
        // Commit under `PRAGMA synchronous = FULL` (+ macOS `fullfsync = ON`)
        // so SQLite flushes `-wal` before updating `-shm` visibility; no
        // independent replication reader (`sync::replica`) can observe and
        // broadcast a permanent tombstone before the deletion is durable.
        self.with_durable_commit(|store| {
            store.atomically("delete_thread", |store| {
                let thread = store.thread(id)?;
                store.writable(id)?;
                store.require_lease(&thread)?;
                if thread.status.busy() || thread.active_turn {
                    bail!("Thread {id} is running; stop it before deleting it");
                }
                if thread.publication.is_some() {
                    bail!("Thread {id} is published; unpublish it before deleting it");
                }
                if setting_up(&thread) {
                    bail!("Workspace setup is still running for thread {id}; delete again in a moment");
                }
                let children: i64 = store.conn.query_row(
                    &format!(
                        "SELECT count(*) FROM threads WHERE json_extract(body,'$.parent')=?1 AND id NOT IN {DELETED_IDS}"
                    ),
                    [id],
                    |row| row.get(0),
                )?;
                if children > 0 {
                    bail!(
                        "Thread {id} has {children} subthread{}; delete them first",
                        if children == 1 { "" } else { "s" }
                    );
                }
                let effects = crate::placement_undo::settle_before_delete(store, &thread)?;
                let deleted = store.mark_deleted(id)?;
                Ok((deleted, effects))
            })
        })
    }

    pub fn touch_thread(&mut self, id: &str) -> Result<Thread> {
        let mut thread = self.thread(id)?;
        thread.last_used_at = self.now()?;
        self.save_thread(&thread)?;
        Ok(thread)
    }

    /// Saves text instructions, or with `file` points the thread at an
    /// instructions file and saves its contents as the text; an empty `file`
    /// returns it to text instructions, with the standing orders appended.
    /// While a file is set and `file` is not given, `instructions` replaces
    /// the standing orders kept beside it and `previous` is their saved
    /// text. Otherwise `previous` is the saved instructions. `previous_file`
    /// must match the saved file.
    pub fn update_instructions(
        &mut self,
        id: &str,
        previous: &str,
        previous_file: Option<&str>,
        instructions: Option<&str>,
        file: Option<&str>,
    ) -> Result<Thread> {
        let thread = self.thread(id)?;
        let orders = thread.instructions_file.is_some() && file.is_none();
        let saved = if orders {
            &thread.standing_orders
        } else {
            &thread.instructions
        };
        if saved != previous
            || thread.instructions_file.as_deref() != previous_file.filter(|file| !file.is_empty())
        {
            bail!(
                "Thread instructions changed. Read the saved instructions and retry without overwriting the newer changes"
            );
        }
        let mut patch = json!({"id": id});
        match file.map(str::trim) {
            Some("") => {
                patch["instructionsFile"] = Value::Null;
                patch["instructions"] = json!(crate::instructions::composed(
                    instructions.unwrap_or(&thread.instructions),
                    &thread.standing_orders,
                ));
                patch["standingOrders"] = json!("");
            }
            Some(file) => {
                patch["instructions"] = json!(crate::instructions::read(&thread, file)?);
                patch["instructionsFile"] = json!(file);
            }
            None => {
                let instructions = instructions.context("instructions must be a string")?;
                patch[if orders {
                    "standingOrders"
                } else {
                    "instructions"
                }] = json!(instructions);
            }
        }
        self.patch(patch)
    }

    /// Saves the instructions file's latest contents as `instructions`, so a
    /// reader that ignores `instructions_file` still sees them. `None` when
    /// the thread no longer reads `file` or already holds `text`.
    pub fn mirror_instructions(
        &mut self,
        id: &str,
        file: &str,
        text: &str,
    ) -> Result<Option<Thread>> {
        let mut thread = self.thread(id)?;
        if thread.instructions_file.as_deref() != Some(file) || thread.instructions == text {
            return Ok(None);
        }
        let warp_orders = thread
            .warp
            .as_deref()
            .and_then(|wid| self.warp(wid).ok())
            .map(|w| w.standing_orders_str().to_owned())
            .unwrap_or_default();
        if !warp_orders.trim().is_empty() || !thread.standing_orders.trim().is_empty() {
            let effective = crate::instructions::composed_with_warp(
                text,
                &warp_orders,
                &thread.standing_orders,
            )
            .len();
            if effective > crate::instructions::MAX_BYTES {
                bail!(
                    "Instructions file {file:?} plus standing orders is {effective} bytes; the limit is {} bytes. Trim the file or standing orders before continuing",
                    crate::instructions::MAX_BYTES
                );
            }
        }
        thread.instructions = text.to_owned();
        self.save_thread(&thread)?;
        Ok(Some(thread))
    }

    /// Whether `id` is explicitly locked to `no-store` (`no_trace`,
    /// `privacy_locked`, or recorded in the local-only `thread_trace` table).
    pub(crate) fn is_no_trace(&self, id: &str) -> Result<bool> {
        let row: Option<(bool, bool)> = self
            .conn
            .query_row(
                "SELECT coalesce(json_extract(t.body, '$.noTrace'), 0) != 0
                        OR coalesce(json_extract(t.body, '$.privacyLocked'), 0) != 0,
                        tt.thread_id IS NOT NULL
                 FROM threads t
                 LEFT JOIN thread_trace tt ON tt.thread_id = t.id
                 WHERE t.id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .context("Reading thread no-trace lock")?;
        Ok(match row {
            Some((body_locked, side_locked)) => body_locked || side_locked,
            None => is_thread_trace_locked_conn(&self.conn, id)?,
        })
    }

    /// Returns every thread ID locked to `no-store` in `threads` or
    /// `thread_trace`, used to seed `State.no_trace_threads` on startup.
    pub(crate) fn no_trace_threads(&self) -> Result<std::collections::HashSet<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM threads
             WHERE coalesce(json_extract(body, '$.deleted'), 0) = 0
               AND (coalesce(json_extract(body, '$.noTrace'), 0) != 0
                    OR coalesce(json_extract(body, '$.privacyLocked'), 0) != 0)
             UNION
             SELECT thread_id FROM thread_trace",
        )?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<std::collections::HashSet<String>>>()?;
        Ok(rows)
    }

    /// Reconciles `account_name`'s stable `sub` in one durable transaction:
    /// first sign-in or same account locks nothing (zero WAL syncs on steady-
    /// state same-account turns); switching to a different account durably
    /// bulk-locks every existing non-deleted thread and returns updated rows.
    pub(crate) fn reconcile_trace_account(
        &mut self,
        account_name: &str,
        subject: &str,
    ) -> Result<Vec<Thread>> {
        let prev: Option<String> = self
            .conn
            .query_row(
                "SELECT subject FROM trace_account WHERE account_name=?1",
                [account_name],
                |row| row.get(0),
            )
            .optional()?;
        if prev.as_deref() == Some(subject) {
            return Ok(Vec::new());
        }
        self.with_durable_commit(|st| {
            let host = st.host.clone();
            atomically_conn(&st.conn, "reconcile_trace_account", |conn| {
                let changed = conn
                    .query_row(
                        "SELECT subject!=?2 FROM trace_account WHERE account_name=?1",
                        params![account_name, subject],
                        |row| row.get::<_, bool>(0),
                    )
                    .optional()?
                    == Some(true);
                let mut locked = Vec::new();
                if changed {
                    conn.execute(
                        "INSERT OR IGNORE INTO thread_trace(thread_id)
                         SELECT id FROM threads
                         WHERE coalesce(json_extract(body,'$.deleted'),0)=0",
                        [],
                    )?;
                    let mut stmt = conn.prepare(
                        "UPDATE threads
                         SET body = json_set(body, '$.noTrace', json('true'), '$.rev',
                             CASE WHEN coalesce(json_extract(body,'$.host'),'') IN ('', ?1)
                                  THEN coalesce(json_extract(body,'$.rev'),0) + 1
                                  ELSE coalesce(json_extract(body,'$.rev'),0) END)
                         WHERE coalesce(json_extract(body,'$.deleted'),0)=0
                           AND coalesce(json_extract(body,'$.noTrace'),0)=0
                         RETURNING body",
                    )?;
                    for raw in stmt.query_map([&host], |row| row.get::<_, String>(0))? {
                        locked.push(serde_json::from_str(&raw?)?);
                    }
                }
                conn.execute(
                    "INSERT INTO trace_account(account_name,subject) VALUES(?1,?2)
                     ON CONFLICT(account_name) DO UPDATE SET subject=excluded.subject",
                    params![account_name, subject],
                )?;
                Ok(locked)
            })
        })
    }

    /// Permanently locks `id` to `no_trace = true` in both `threads.body` and
    /// `thread_trace` inside a single durable SQLite commit (`with_durable_commit`).
    /// Returns `Ok(Some(thread))` when `threads.body` transitioned from
    /// `false -> true`, and `Ok(None)` when already durably locked or absent.
    pub(crate) fn lock_no_trace(&mut self, id: &str) -> Result<Option<Thread>> {
        let already_locked: Option<(bool, bool)> = self
            .conn
            .query_row(
                "SELECT coalesce(json_extract(t.body, '$.noTrace'), 0) != 0,
                        tt.thread_id IS NOT NULL
                 FROM threads t
                 LEFT JOIN thread_trace tt ON tt.thread_id = t.id
                 WHERE t.id = ?1 AND coalesce(json_extract(t.body, '$.deleted'), 0) = 0",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match already_locked {
            None | Some((true, true)) => return Ok(None),
            Some(_) => {}
        }
        self.with_durable_commit(|st| {
            let host = st.host.clone();
            atomically_conn(&st.conn, "lock_no_trace", |conn| {
                let Some(raw) = conn
                    .query_row(
                        "SELECT body FROM threads WHERE id=?1 AND coalesce(json_extract(body,'$.deleted'),0)=0",
                        params![id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                else {
                    return Ok(None);
                };
                let mut thread: Thread = serde_json::from_str(&raw)?;
                lock_thread_trace_conn(conn, id)?;
                if thread.no_trace {
                    return Ok(None);
                }
                thread.no_trace = true;
                if thread.host.is_empty() || thread.host == host {
                    thread.rev += 1;
                }
                let rev = i64::try_from(thread.rev).context("thread revision out of range")?;
                conn.execute(
                    "UPDATE threads
                     SET body = json_set(body, '$.noTrace', json('true'), '$.rev', ?2)
                     WHERE id = ?1",
                    params![id, rev],
                )?;
                Ok(Some(thread))
            })
        })
    }

    /// Replaces the thread's scratchpad. `revision` must match the saved
    /// `scratchpad_revision`; every save increments it.
    pub fn set_scratchpad(&mut self, id: &str, text: &str, revision: u64) -> Result<Thread> {
        if text.len() > SCRATCHPAD_MAX_BYTES {
            bail!(
                "Scratchpad is {} bytes; the limit is {SCRATCHPAD_MAX_BYTES}. Trim it before saving",
                text.len()
            );
        }
        let mut thread = self.thread(id)?;
        if thread.scratchpad_revision != revision {
            bail!(
                "Scratchpad changed: it is at revision {}, not {revision}. Read it with read_thread and retry without overwriting the newer changes",
                thread.scratchpad_revision
            );
        }
        thread.scratchpad = text.to_owned();
        thread.scratchpad_revision += 1;
        self.save_thread(&thread)?;
        Ok(thread)
    }

    pub fn patch(&mut self, patch: Value) -> Result<Thread> {
        self.patch_inner(patch, false)
    }

    /// Only `placement_undo` defers retirement. It records the inverse and the
    /// work to settle on expiry in the same transaction as this patch.
    pub(crate) fn patch_inner(&mut self, patch: Value, reversible: bool) -> Result<Thread> {
        let object = patch
            .as_object()
            .context("Thread patch must be an object")?;
        let id = patch["id"].as_str().context("Thread ID is required")?;
        self.writable(id)?;
        let old = self.thread(id)?;
        let mut value = serde_json::to_value(&old)?;
        for (key, field) in object {
            if key == "id" {
                continue;
            }
            if ![
                "title",
                "model",
                "effort",
                "window",
                "contextWindow",
                "userModelAt",
                "privacyLocked",
                "untitled",
                "instructions",
                "instructionsFile",
                "standingOrders",
                "placement",
                "hold",
                "draft",
                "document",
                "scroll",
                "scrollAnchor",
                "codeMode",
            ]
            .contains(&key.as_str())
            {
                bail!("Thread property is not editable: {key}");
            }
            value[key] = field.clone();
        }
        let mut thread: Thread =
            serde_json::from_value(value).context("invalid thread settings")?;
        if old.privacy_locked && !thread.privacy_locked {
            bail!("Cannot clear privacy lock on a thread that overflowed to wallet credits");
        }
        if old.no_trace || self.is_no_trace(id)? {
            thread.no_trace = true;
        }
        if thread.title.trim().is_empty() {
            bail!("Thread title must not be empty");
        }
        if patch.get("instructions").is_some()
            && thread.instructions.len() > crate::instructions::MAX_BYTES
        {
            bail!(
                "Thread instructions are {} bytes; the limit is {} bytes. Trim them before saving",
                thread.instructions.len(),
                crate::instructions::MAX_BYTES
            );
        }
        if patch.get("instructions").is_some()
            || patch.get("standingOrders").is_some()
            || patch.get("warp").is_some()
        {
            let warp_orders = thread
                .warp
                .as_deref()
                .and_then(|wid| self.warp(wid).ok())
                .map(|w| w.standing_orders_str().to_owned())
                .unwrap_or_default();
            let thread_orders = if thread.instructions_file.is_some() {
                thread.standing_orders.as_str()
            } else {
                ""
            };
            let effective = crate::instructions::composed_with_warp(
                &thread.instructions,
                &warp_orders,
                thread_orders,
            )
            .len();
            if effective > crate::instructions::MAX_BYTES
                && (!warp_orders.trim().is_empty() || !thread_orders.trim().is_empty())
            {
                bail!(
                    "Effective thread instructions (including standing orders) are {effective} bytes; the limit is {} bytes. Trim them before saving",
                    crate::instructions::MAX_BYTES
                );
            }
        }
        crate::delegation::keeps_pin(&old, thread.placement, old.warp.as_deref())?;
        if patch.get("placement").is_some() {
            thread.retire_on_idle = false;
        }
        if thread.placement == Placement::Retired {
            thread.sleep = None;
            thread.reminder = None;
            thread.persistent = None;
            thread.nudge = None;
            thread.waiting_for = None;
            thread.allowed.clear();
        } else if patch.get("placement").is_some() || patch.get("hold").is_some() {
            self.settle_waiting(&mut thread)?;
        }
        let suspend_question = reversible && old.status == Status::Waiting;
        if thread.placement == Placement::Retired
            && !suspend_question
            && old.status.busy()
            && (old.status != Status::Delegating || !self.retirement_settles(id)?)
        {
            bail!("Stop the active turn before retiring this thread");
        }
        if thread.placement == Placement::Retired
            && (old.status == Status::Delegating || suspend_question)
        {
            thread.status = Status::Idle;
        }
        if reversible
            && thread.delegated()
            && thread.delegation == Some(crate::model::Delegation::Finished)
            && thread.placement != Placement::Retired
        {
            thread.parent = None;
            thread.delegation = None;
        }
        if thread.placement == Placement::Retired {
            self.may_retire(&thread)?;
        }
        if thread.placement != old.placement
            && thread.delegated()
            && let Some(parent) = &thread.parent
            && thread.placement != self.thread(parent)?.placement
            && !(thread.placement == Placement::Retired
                && thread.delegation == Some(crate::model::Delegation::Finished))
        {
            bail!("Make this delegated thread independent before moving its placement separately");
        }
        let family = if thread.placement != old.placement {
            self.family(id)?
        } else {
            std::collections::HashSet::new()
        };
        if thread.model != old.model
            && let Some(persistent) = &mut thread.persistent
            && persistent.retry_after.is_some()
        {
            persistent.retry_after = None;
            persistent.failures = 0;
            persistent.quiet_ticks = 0;
            if thread.armed_tick() {
                thread.sleep = None;
            }
            self.arm_tick(&mut thread)?;
        }
        let all_threads = if thread.placement != old.placement {
            self.threads()?
        } else {
            Vec::new()
        };
        let mut children: Vec<Thread> = all_threads
            .iter()
            .filter(|child| child.id != id && family.contains(&child.id))
            .cloned()
            .collect();
        let child_moves: Vec<bool> = children
            .iter()
            .map(|child| {
                child.placement != Placement::Retired
                    || (!reversible && thread.placement == Placement::Retired)
            })
            .collect();
        for (child, &moves) in children.iter().zip(&child_moves) {
            if moves {
                crate::delegation::keeps_pin(child, thread.placement, child.warp.as_deref())?;
            }
        }
        if old.placement == Placement::Retired && thread.placement != Placement::Retired {
            let mut reactivating: Vec<&Thread> = vec![&thread];
            for (child, &moves) in children.iter().zip(&child_moves) {
                if moves && child.placement == Placement::Retired {
                    reactivating.push(child);
                }
            }
            for member in reactivating {
                let warp_orders = member
                    .warp
                    .as_deref()
                    .and_then(|wid| self.warp(wid).ok())
                    .map(|w| w.standing_orders_str().to_owned())
                    .unwrap_or_default();
                let thread_orders = if member.instructions_file.is_some() {
                    member.standing_orders.as_str()
                } else {
                    ""
                };
                if !warp_orders.trim().is_empty() || !thread_orders.trim().is_empty() {
                    let effective = crate::instructions::composed_with_warp(
                        &member.instructions,
                        &warp_orders,
                        thread_orders,
                    )
                    .len();
                    if effective > crate::instructions::MAX_BYTES {
                        bail!(
                            "Restoring thread {} would push effective instructions (including standing orders) to {effective} bytes (limit {} bytes). Trim instructions or standing orders first",
                            member.id,
                            crate::instructions::MAX_BYTES
                        );
                    }
                }
            }
        }
        let mut rebase_retired: Vec<String> = Vec::new();
        if thread.placement != old.placement {
            if thread.placement == Placement::Retired {
                thread.last_used_at = self.now()?;
                let moving_ids: std::collections::HashSet<&str> = children
                    .iter()
                    .zip(&child_moves)
                    .filter_map(|(child, &moves)| moves.then_some(child.id.as_str()))
                    .collect();
                let other_retired: Vec<&Thread> = all_threads
                    .iter()
                    .filter(|t| {
                        t.id != id
                            && t.placement == Placement::Retired
                            && !moving_ids.contains(t.id.as_str())
                    })
                    .collect();
                let max_retired = other_retired.iter().map(|t| t.position).max();
                let gap = crate::warps::RETIRED_GAP;
                let needed = (moving_ids.len() as i64 + 2).saturating_mul(gap);
                thread.position = match max_retired {
                    None => 0,
                    Some(last) if last > i64::MAX - needed => {
                        rebase_retired = other_retired.iter().map(|t| t.id.clone()).collect();
                        (other_retired.len() as i64).saturating_mul(gap)
                    }
                    Some(last) => last.saturating_add(gap),
                };
            } else {
                thread.position = all_threads
                    .iter()
                    .filter(|t| t.id != id && t.placement == thread.placement)
                    .map(|t| t.position)
                    .max()
                    .map_or(0, |last| last.saturating_add(1));
            }
        }
        let mut moving_idx = 0_i64;
        for (child, &moves) in children.iter_mut().zip(&child_moves) {
            if moves {
                moving_idx += 1;
                if child.placement != Placement::Retired && thread.placement == Placement::Retired {
                    child.last_used_at = thread.last_used_at.clone();
                }
                child.placement = thread.placement;
                if child.placement == Placement::Retired {
                    child.sleep = None;
                    child.nudge = None;
                    child.waiting_for = None;
                    if reversible {
                        child.persistent = None;
                        child.reminder = None;
                        child.retire_on_idle = false;
                        child.allowed.clear();
                        if matches!(child.status, Status::Waiting | Status::Delegating) {
                            child.status = Status::Idle;
                        }
                    }
                }
                child.position = if thread.placement == Placement::Retired {
                    thread
                        .position
                        .saturating_add(moving_idx.saturating_mul(crate::warps::RETIRED_GAP))
                } else {
                    thread.position.saturating_add(moving_idx)
                };
            }
        }
        if self.owns(&old) {
            thread.rev = old.rev + 1;
        }
        let needs_durable_lock = self.conn.is_autocommit()
            && (thread.no_trace || thread.privacy_locked)
            && !old.no_trace
            && !old.privacy_locked
            && !self.is_no_trace(id)?;
        let write_patch = |store: &Self| {
            atomically_conn(&store.conn, "patch_thread", |tx| {
                if !rebase_retired.is_empty() {
                    let gap = crate::warps::RETIRED_GAP;
                    let mut stmt = tx.prepare(
                        "UPDATE threads SET body=json_set(body,'$.position',?2) WHERE id=?1",
                    )?;
                    for (i, retired_id) in rebase_retired.iter().enumerate() {
                        stmt.execute(params![retired_id, (i as i64).saturating_mul(gap)])?;
                    }
                }
                tx.execute(
                    "UPDATE threads SET body=?2 WHERE id=?1",
                    params![id, serde_json::to_string(&thread)?],
                )?;
                if thread.no_trace || thread.privacy_locked {
                    lock_thread_trace_conn(tx, id)?;
                }
                for (child, &moves) in children.iter().zip(&child_moves) {
                    if moves {
                        tx.execute(
                            "UPDATE threads SET body=?2 WHERE id=?1",
                            params![child.id, serde_json::to_string(&child)?],
                        )?;
                    }
                }
                if !reversible && thread.placement != old.placement {
                    crate::placement_undo::invalidate_conn(tx, id)?;
                    for child in children
                        .iter()
                        .filter(|child| child.placement == thread.placement)
                    {
                        crate::placement_undo::invalidate_conn(tx, &child.id)?;
                    }
                }
                for key in [
                    "title",
                    "hold",
                    "model",
                    "instructions",
                    "instructionsFile",
                    "standingOrders",
                ] {
                    if let Some(new) = patch.get(key) {
                        let before = serde_json::to_value(&old)?;
                        if before[key] != *new {
                            tx.execute(
                                "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'settings',?2,?3)",
                                params![
                                    id,
                                    format!("{key}: {new}"),
                                    json!({"id":id, key:new}).to_string()
                                ],
                            )?;
                        }
                    }
                }
                if old.standing_orders != thread.standing_orders {
                    sync_flag_schema_version_conn(tx)?;
                } else {
                    sync_flag_schema_version_for_change(
                        tx,
                        !old.flags.is_empty(),
                        !thread.flags.is_empty(),
                    )?;
                }
                Ok(())
            })
        };
        if needs_durable_lock {
            self.with_durable_commit_ref(write_patch)?;
        } else {
            write_patch(self)?;
        }
        record_flagged_thread(&self.host, &thread.id, &thread.flags);
        if !reversible
            && thread.placement == Placement::Retired
            && old.placement != Placement::Retired
        {
            for retired in std::iter::once(&thread).chain(&children) {
                if self
                    .skip_pending_question(
                        &retired.id,
                        None,
                        crate::questions::SKIPPED_BY_RETIREMENT.into(),
                    )?
                    .is_some()
                {
                    self.complete_requests(&retired.id, Status::Killed, None)?;
                }
                self.settle_retired_requests(&retired.id)?;
            }
        }
        Ok(thread)
    }

    pub fn retire_after_reply(&mut self, id: &str) -> Result<Thread> {
        let mut thread = self.thread(id)?;
        crate::delegation::unpinned(&thread)?;
        if let Some(request) = self.live_requests(id)?.first() {
            bail!(
                "Request {} to thread {} is still running in that thread's current turn; wait for its result before retiring",
                request.id,
                request.thread_id
            );
        }
        if !self.retirement_ready(&thread)? {
            bail!(
                "Resolve queued work and peer updates, and accept delegated results before retiring this thread"
            );
        }
        let caller = if thread.peer_only {
            None
        } else {
            self.requests(id, RequestState::Active)?
                .into_iter()
                .find(|request| Some(&request.id) == thread.request_id.as_ref())
                .map(|request| request.caller)
        };
        let actor = match caller {
            Some(Caller::Thread { thread }) => JournalActor::Thread(thread),
            _ => JournalActor::Thread(id.to_owned()),
        };
        self.with_journal_actor(actor, |store| {
            if !thread.status.busy()
                && (!thread.delegated()
                    || thread.delegation == Some(crate::model::Delegation::Finished))
            {
                return store.patch(json!({"id":id,"placement":"retired"}));
            }
            store.cancel_requests_from(id)?;
            thread.sleep = None;
            thread.retire_on_idle = true;
            store.save_thread(&thread)?;
            Ok(thread)
        })
    }

    /// Refuses to retire `thread` while delegated work is unfinished: work
    /// delegated to it, or its own children's.
    pub(crate) fn may_retire(&self, thread: &Thread) -> Result<()> {
        if self.unresolved_children(&thread.id)?
            || (thread.delegated() && thread.delegation != Some(crate::model::Delegation::Finished))
        {
            bail!("Finish delegated work or make the thread independent before retiring it");
        }
        Ok(())
    }

    fn retirement_ready(&self, thread: &Thread) -> Result<bool> {
        Ok(self.queued(Some(&thread.id))?.is_empty()
            && !self.has_pending_peers(&thread.id)?
            && !self.has_pending_answers(&thread.id)?
            && self.pending_question(&thread.id)?.is_none()
            && self.retirement_settles(&thread.id)?)
    }

    /// Whether retiring `id` may settle its open requests: it has no
    /// unaccepted children and no request still running in another thread.
    fn retirement_settles(&self, id: &str) -> Result<bool> {
        Ok(!self.unresolved_children(id)? && self.live_requests(id)?.is_empty())
    }

    pub fn delete_empty_retired(&mut self, id: &str) -> Result<Option<Vec<String>>> {
        if self.thread(id)?.placement != Placement::Retired {
            return Ok(None);
        }
        self.delete_empty_thread(id)
    }

    /// The thread as the UI receives it, with `closable` decided here.
    pub fn view(&self, thread: &Thread) -> Result<Thread> {
        Ok(self.views(std::slice::from_ref(thread))?.remove(0))
    }

    /// `view` for many threads, deciding `closable` in one query.
    pub fn views(&self, threads: &[Thread]) -> Result<Vec<Thread>> {
        let closable = self.closable_ids(threads)?;
        Ok(threads
            .iter()
            .map(|thread| Thread {
                closable: closable.contains(&thread.id),
                ..thread.clone()
            })
            .collect())
    }

    pub fn closable(&self, thread: &Thread) -> Result<bool> {
        Ok(!self.closable_ids(std::slice::from_ref(thread))?.is_empty())
    }

    /// The threads among `threads` whose deletion loses nothing: idle, with
    /// no settings or text, and no history or references. Their title, model,
    /// placement, warp, workspace binding, the Git branch and head a
    /// workspace refresh records, and the watch digests announcing them are
    /// bookkeeping, not saved content.
    ///
    /// A hub decides this for a replica without the owner's journal, so the
    /// owner may still refuse a close the hub's window offered.
    pub fn closable_ids(&self, threads: &[Thread]) -> Result<HashSet<String>> {
        let candidates: Vec<&str> = threads
            .iter()
            .filter(|thread| {
                !thread.deleted
                    && !thread.status.busy()
                    && !thread.active_turn
                    && thread.setup.is_none()
                    && thread.parent.is_none()
                    && thread.forked_from.is_none()
                    && thread.publication.is_none()
                    && thread.published.is_none()
                    && thread.persistent.is_none()
                    && !thread.delegate
                    && thread.role.is_none()
                    && thread.instructions_file.is_none()
                    && thread.sleep.is_none()
                    && thread.reminder.is_none()
                    && [
                        &thread.draft,
                        &thread.instructions,
                        &thread.standing_orders,
                        &thread.scratchpad,
                        &thread.hold,
                        &thread.document,
                    ]
                    .iter()
                    .all(|text| text.trim().is_empty())
            })
            .map(|thread| thread.id.as_str())
            .collect();
        if candidates.is_empty() {
            return Ok(HashSet::new());
        }
        rows(
            &self.conn,
            CLOSABLE_QUERY,
            [serde_json::to_string(&candidates)?],
        )?
        .into_iter()
        .map(|id| {
            id.as_str()
                .map(str::to_owned)
                .context("Closable thread ID is not a string")
        })
        .collect()
    }

    /// Deletes a closable thread. Returns `None` when it holds saved content
    /// or is protected by a pending placement-undo window, else the watchers
    /// whose undelivered digests about it were dropped.
    pub fn delete_empty_thread(&mut self, id: &str) -> Result<Option<Vec<String>>> {
        if self.has_pending_placement_undo(id)? || !self.closable(&self.thread(id)?)? {
            return Ok(None);
        }
        self.delete_closable(id).map(Some)
    }

    pub(crate) fn delete_closable(&mut self, id: &str) -> Result<Vec<String>> {
        let has_shares =
            crate::artifact_shares::thread_has_active_or_in_flight_shares_conn(&self.conn, id)?;
        let close_tx = |store: &mut Self| -> Result<(Vec<String>, usize)> {
            let tx = store.conn.savepoint()?;
            let recipients = {
                let mut statement = tx.prepare(
                    "DELETE FROM peer_inbox WHERE consumed=0 AND json_extract(body,'$.from')=?1 AND json_extract(body,'$.kind')='watch' RETURNING recipient",
                )?;
                let mut recipients = statement
                    .query_map([id], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                recipients.sort();
                recipients.dedup();
                recipients
            };
            let flags = row_flags_for_delete(&tx, id)?;
            let was_flagged = !flags.is_empty();
            for table in ["events", "journal", "workspaces"] {
                tx.execute(&format!("DELETE FROM {table} WHERE thread_id=?1"), [id])?;
            }
            crate::placement_undo::invalidate_conn(&tx, id)?;
            crate::fork::invalidate_dependent_forks_conn(&tx, id)?;
            tx.execute("DELETE FROM threads WHERE id=?1", [id])?;
            let marked = crate::artifact_shares::mark_thread_shares_pending_revoke_conn(&tx, id)?;
            if marked > 0 {
                sync_flag_schema_version_conn(&tx)?;
            } else {
                sync_flag_schema_version_for_change(&tx, was_flagged, false)?;
            }
            if was_flagged {
                record_flagged_deletion_conn(&tx, &store.host, id, &flags)?;
            }
            tx.commit()?;
            Ok((recipients, marked))
        };
        let (recipients, revoked_shares) = if self.conn.is_autocommit() && has_shares {
            self.with_durable_commit(close_tx)?
        } else {
            close_tx(self)?
        };
        clear_flagged_thread(&self.host, id);
        if self.viewing.as_deref() == Some(id) {
            self.viewing = None;
        }
        self.archived.remove(id);
        self.archived_at.remove(id);
        if revoked_shares > 0 {
            self.queue_share_revoke_notify(id);
        }
        Ok(recipients)
    }

    pub fn forget_thread_archive(&mut self, id: &str) -> PathBuf {
        self.archived.remove(id);
        self.archived_at.remove(id);
        self.archive_dir(id)
    }

    /// The position after every thread's, where a new thread or replica goes.
    pub(crate) fn next_position(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row(
                "SELECT MAX(json_extract(body,'$.position')) FROM threads",
                [],
                |row| row.get::<_, Option<i64>>(0),
            )?
            .map_or(0, |last| last.saturating_add(1)))
    }

    fn moveable(&self, id: &str) -> Result<MovePrep> {
        let t = self.thread(id)?;
        anyhow::ensure!(!t.deleted, "Thread {id} was deleted; it cannot be moved");
        let msg = "Make this delegated thread independent before moving it";
        anyhow::ensure!(t.parent.is_none(), "{msg}");
        let all = self.threads()?;
        let before = all
            .iter()
            .map(|r| Ok((r.id.clone(), serde_json::to_string(r)?)))
            .collect::<Result<_>>()?;
        Ok((t, all, before, self.family(id)?))
    }

    fn splice_order(
        &mut self,
        (t, all, before, fam): MovePrep,
        pos: Option<usize>,
        w: Option<&str>,
        moved: Vec<Thread>,
        vac: Option<&str>,
    ) -> Result<Vec<Thread>> {
        let pl = t.placement;
        let keep = |r: &&Thread| r.placement == pl && !r.deleted && !fam.contains(&r.id);
        let mut list: Vec<_> = all.iter().filter(keep).cloned().collect();
        let p = pos.unwrap_or_else(|| {
            w.and_then(|w| list.iter().rposition(|r| r.warp.as_deref() == Some(w)))
                .map_or_else(
                    || list.iter().filter(|r| r.position < t.position).count(),
                    |l| l + 1,
                )
        });
        let members = all
            .into_iter()
            .filter(|r| r.placement == pl && fam.contains(&r.id));
        let idx = p.min(list.len());
        list.splice(idx..idx, members);
        self.write_order(list, moved, vac)?;
        let mut out = Vec::new();
        for r in self.threads()? {
            if r.id == t.id || before.get(&r.id) != Some(&serde_json::to_string(&r)?) {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// Position-only sidebar reorder: physically cannot write `.warp`.
    pub fn reorder_positions(&mut self, id: &str, pos: usize) -> Result<Vec<Thread>> {
        let prep = self.moveable(id)?;
        self.splice_order(prep, Some(pos), None, Vec::new(), None)
    }

    /// Store-level warp-membership choke point, always authorized under `ShareMutationGuard`.
    pub(crate) fn set_thread_warp(
        &mut self,
        id: &str,
        warp: Option<&str>,
        pos: Option<usize>,
        gate: WarpGate<'_>,
    ) -> Result<Vec<Thread>> {
        self.atomically("set_thread_warp", |st| {
            let (t, mut all, before, fam) = st.moveable(id)?;
            let wid = match warp {
                Some(w) if st.owns(&t) => {
                    let tgt = st.warp(w)?;
                    let m = "Cannot assign a personal thread to a warp owned by a shared host";
                    anyhow::ensure!(tgt.shared_host.is_none(), "{m}");
                    Some(tgt.id)
                }
                Some(w) => Some(match st.resolve_warp(w) {
                    Ok(tgt) => {
                        let o = tgt.shared_host.as_deref();
                        let m1 =
                            "Cannot assign a thread to a warp owned by a different shared host";
                        let m2 = "Cannot assign a thread on a shared host to a personal warp";
                        anyhow::ensure!(!o.is_some_and(|o| o != t.host), "{m1}");
                        anyhow::ensure!(!(o.is_none() && st.remembered_shared(&t.host)?), "{m2}");
                        tgt.id
                    }
                    Err(_) => w.to_owned(),
                }),
                None => None,
            };
            let wid = wid.as_deref();
            authorize_warp_write(st, gate, WTarget::Move(id), wid)?;
            crate::warp_budgets::check_warp_move(st, &all, &fam, wid)?;
            #[cfg(test)]
            crate::team_sharing::rpcs::test_hook("after_authorize_warp_write", id);
            if let Some(target_wid) = wid
                && let Ok(target_warp) = st.warp(target_wid)
                && !target_warp.standing_orders_str().is_empty()
            {
                let warp_orders = target_warp.standing_orders_str();
                for m in all
                    .iter()
                    .filter(|m| fam.contains(&m.id) && m.placement != Placement::Retired)
                {
                    let thread_orders = if m.instructions_file.is_some() {
                        m.standing_orders.as_str()
                    } else {
                        ""
                    };
                    let effective = crate::instructions::composed_with_warp(
                        &m.instructions,
                        warp_orders,
                        thread_orders,
                    )
                    .len();
                    if effective > crate::instructions::MAX_BYTES {
                        bail!(
                            "Assigning thread {} to warp {:?} would push effective instructions to {effective} bytes (limit {} bytes). Trim instructions or standing orders first",
                            m.id,
                            target_warp.name,
                            crate::instructions::MAX_BYTES
                        );
                    }
                }
            }
            for m in all.iter_mut().filter(|m| fam.contains(&m.id)) {
                m.warp = wid.map(str::to_owned);
            }
            let pl = t.placement;
            let f = |r: &&Thread| r.placement != pl && fam.contains(&r.id);
            let moved: Vec<_> = all.iter().filter(f).cloned().collect();
            let joined = wid.is_some_and(|w| t.warp.as_deref() != Some(w));
            let vac = t.warp.clone().filter(|s| Some(s.as_str()) != wid);
            let out = st.splice_order((t, all, before, fam), pos, wid, moved, vac.as_deref())?;
            if joined {
                st.watch_outbox
                    .push((id.to_owned(), crate::delegation::Settled::Joined));
            }
            Ok(out)
        })
    }

    pub fn bind(&mut self, id: &str, workspace: Workspace) -> Result<Thread> {
        let thread = self.thread(id)?;
        if thread.status.busy() {
            bail!("Stop the active turn before changing workspace");
        }
        if thread
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Preparing)
        {
            bail!("Wait for workspace setup to finish before changing workspace");
        }
        self.write_workspace(id, workspace)
    }

    pub(crate) fn bind_setup(&mut self, id: &str, workspace: Workspace) -> Result<Thread> {
        if !self
            .thread(id)?
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Preparing)
        {
            bail!("No workspace setup owns this workspace binding");
        }
        self.write_workspace(id, workspace)
    }

    /// Changes each time the thread's workspace binding changes, so a long
    /// workspace operation can tell whether another one bound the thread
    /// while it ran.
    /// Whether thread `id` holds any transcript item.
    pub(crate) fn has_items(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE thread_id=?1)",
            [id],
            |row| row.get(0),
        )?)
    }

    /// The folder thread `id` was created in, as its `created` journal entry
    /// holds it.
    pub(crate) fn created_cwd(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT json_extract(data,'$.cwd') FROM journal WHERE thread_id=?1 AND kind='created' ORDER BY id LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn workspace_generation(&self, id: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MAX(id),0) FROM workspaces WHERE thread_id=?1",
            [id],
            |row| row.get(0),
        )?)
    }

    pub fn switch_workspace(&mut self, id: &str, workspace: Workspace) -> Result<Thread> {
        let thread = self.thread(id)?;
        if !thread.active_turn {
            bail!("No active turn owns this workspace switch");
        }
        if thread
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Preparing)
        {
            bail!("Wait for workspace setup to finish before changing workspace");
        }
        self.write_workspace(id, workspace)
    }

    fn write_workspace(&mut self, id: &str, mut workspace: Workspace) -> Result<Thread> {
        self.writable(id)?;
        let mut thread = self.thread(id)?;
        let changed = thread.cwd != workspace.cwd;
        if changed {
            crate::worktree_cleanup::admit(&workspace.cwd)?;
        }
        if thread
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Failed)
        {
            thread.setup = None;
        }
        thread.worktree_removed = None;
        workspace.observed_at = self.now()?;
        if changed {
            thread.cwd = workspace.cwd.clone();
        }
        thread.remote = None;
        let tx = self.conn.write_transaction()?;
        tx.execute(
            "UPDATE threads SET body=?2 WHERE id=?1",
            params![id, serde_json::to_string(&thread)?],
        )?;
        let workspace_body = serde_json::to_string(&workspace)?;
        if changed {
            tx.execute(
                "INSERT INTO workspaces(thread_id,body) VALUES(?1,?2)",
                params![id, &workspace_body],
            )?;
            tx.execute(
                "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'workspace',?2,?3)",
                params![id, workspace.cwd, &workspace_body],
            )?;
        } else if tx.execute(
            "UPDATE workspaces SET body=?2 WHERE id=(SELECT MAX(id) FROM workspaces WHERE thread_id=?1)",
            params![id, &workspace_body],
        )? == 0
        {
            tx.execute(
                "INSERT INTO workspaces(thread_id,body) VALUES(?1,?2)",
                params![id, &workspace_body],
            )?;
        }
        tx.commit()?;
        Ok(thread)
    }

    pub fn record(&mut self, thread_id: Option<&str>, body: &Value) -> Result<()> {
        if let Some(id) = thread_id {
            self.writable(id)?;
        }
        let at = self.now()?;
        self.conn.execute(
            "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
            params![at, thread_id, body.to_string()],
        )?;
        Ok(())
    }

    pub fn set_archive_dir(&mut self, directory: PathBuf) {
        self.archive = directory;
        self.archived.clear();
        self.archived_at.clear();
    }

    pub fn archive_dir(&self, thread_id: &str) -> PathBuf {
        self.archive.join(thread_id)
    }

    /// Where this store writes every thread's archive: `<data dir>/archive`
    /// unless `set_archive_dir` pointed it elsewhere at startup.
    pub fn archive_root(&self) -> &Path {
        &self.archive
    }

    /// Records an entry in `thread_id`'s work log. The log reaches linked
    /// hosts and phones, so the text is written without the credentials a
    /// remote URL in it can carry (`crate::credentials::scrub`).
    pub fn journal(&mut self, thread_id: &str, kind: &str, text: &str, data: Value) -> Result<()> {
        self.writable(thread_id)?;
        self.conn.execute(
            "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,?2,?3,?4)",
            params![
                thread_id,
                kind,
                crate::credentials::scrub(text),
                data.to_string()
            ],
        )?;
        Ok(())
    }

    /// The thread's model history from its last compaction's snapshot on, so
    /// the read costs what the model sees, not the whole thread. `originals`
    /// is those items before running placeholders are filled; the next
    /// compaction rebuilds from them. `input_id` is the newest user message
    /// in them, or, when the compaction summarized every one away, the
    /// newest before it.
    pub fn history(&self, thread_id: &str) -> Result<river_pilot_harness::History> {
        let _snapshot = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        let since: i64 = self.conn.query_row(
            "SELECT coalesce(max(seq),0) FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction'",
            [thread_id],
            |row| row.get(0),
        )?;
        let mut query = self.conn.prepare(&format!(
            "SELECT seq, body FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind') IN {HISTORY_KINDS}
                AND seq>=?2 ORDER BY seq"
        ))?;
        let mut events = query.query(params![thread_id, since])?;
        let mut history = Indexed::default();
        let mut compacted_at = None;
        // Archiving leaves every row from the latest compaction on in
        // `events`; a store whose rows there were archived anyway is read
        // from both, each row once.
        if crate::events_archive::newest_cold_seq(&self.conn, thread_id)?
            .is_some_and(|newest| newest >= since)
        {
            let mut rows = std::collections::BTreeMap::new();
            crate::events_archive::for_each(&self.conn, thread_id, since..=i64::MAX, |row| {
                if history_kind(&row.body)? {
                    rows.insert(row.seq, row.body);
                }
                Ok(())
            })?;
            while let Some(row) = events.next()? {
                rows.insert(row.get(0)?, row.get(1)?);
            }
            for (seq, body) in rows {
                apply_history_event(seq, &body, &mut history, &mut compacted_at)?;
            }
        } else {
            while let Some(row) = events.next()? {
                apply_history_event(
                    row.get(0)?,
                    &row.get::<_, String>(1)?,
                    &mut history,
                    &mut compacted_at,
                )?;
            }
        }
        let originals = history.items;
        let input_id = match (river_pilot_harness::History::newest_input_id(&originals), compacted_at) {
            (Some(id), _) => Some(id),
            (None, Some(before)) => match self
                .conn
                .query_row(
                    "SELECT json_extract(body,'$.item.id') FROM events INDEXED BY events_kind_thread
                        WHERE json_extract(body,'$.kind')='modelItem' AND thread_id=?1 AND seq<?2
                            AND json_extract(body,'$.item.role')='user' AND json_extract(body,'$.item.id') IS NOT NULL
                            AND NOT EXISTS(SELECT 1 FROM events f INDEXED BY events_kind_thread
                                WHERE f.thread_id=?1 AND json_extract(f.body,'$.kind')='tickFolded'
                                    AND f.seq<?2 AND json_extract(f.body,'$.tickId')=json_extract(events.body,'$.item.id'))
                        ORDER BY seq DESC LIMIT 1",
                    params![thread_id, before],
                    |row| row.get(0),
                )
                .optional()?
            {
                Some(id) => Some(id),
                None => newest_cold_user_input(&self.conn, thread_id, before)?,
            },
            (None, None) => None,
        };
        let mut active = originals.clone();
        river_pilot_harness::compaction::fill_placeholders(&mut active);
        Ok(river_pilot_harness::History {
            active,
            originals,
            input_id,
        })
    }

    /// Materializes inherited pre-compaction events and UI items into `id`'s
    /// own tables and removes its `fork_inheritance` link, releasing the schema
    /// fence once no inherited forks remain (safe rollback path).
    pub fn materialize_fork_inheritance(&mut self, id: &str) -> Result<usize> {
        let tx = self.conn.write_transaction()?;
        let written = crate::fork::materialize_thread_conn(&tx, id)?;
        tx.commit()?;
        Ok(written)
    }

    /// Materializes every local fork's inherited events and UI items in one
    /// transaction (snapshotting all chains before rewriting sequences) and
    /// drops the `fork_inheritance` schema fence so the store can roll back to
    /// an older River Pilot build without losing pre-compaction history.
    pub fn materialize_all_fork_inheritance(&mut self) -> Result<usize> {
        let tx = self.conn.write_transaction()?;
        let total = crate::fork::materialize_all_conn(&tx)?;
        tx.commit()?;
        Ok(total)
    }

    pub fn last_head(&self, thread_id: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT json_extract(body,'$.oid') FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='head' ORDER BY seq DESC LIMIT 1",
                [thread_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten()
    }

    /// The `events.seq` range `(after, last]` that may still hold streamed
    /// snapshots logged before `update_running_item` existed, or `None` once
    /// they are pruned.
    pub fn streamed_snapshot_backlog(&self) -> Result<Option<(i64, i64)>> {
        let progress: Option<(i64, bool)> = self
            .conn
            .query_row(
                "SELECT through,done FROM maintenance WHERE task='prune_streamed_snapshots'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let after = match progress {
            Some((_, true)) => return Ok(None),
            Some((through, false)) => through,
            None => 0,
        };
        let last = self
            .conn
            .query_row("SELECT coalesce(max(seq),0) FROM events", [], |row| {
                row.get(0)
            })?;
        Ok(Some((after, last)))
    }

    pub fn record_streamed_snapshot_prune(&mut self, through: i64, done: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO maintenance VALUES('prune_streamed_snapshots',?1,?2)
             ON CONFLICT(task) DO UPDATE SET through=excluded.through,done=excluded.done",
            params![through, done],
        )?;
        Ok(())
    }

    /// Running `item` events in `(after, through]` that `update_running_item`
    /// would not have logged, with body sizes.
    pub fn streamed_snapshots(&self, after: i64, through: i64) -> Result<Vec<(i64, i64)>> {
        let mut query = self.conn.prepare(
            "SELECT seq,length(body) FROM events WHERE seq>?1 AND seq<=?2
                AND json_extract(body,'$.kind')='item'
                AND json_extract(body,'$.item.state')='running'
                AND NOT (json_extract(body,'$.item.kind')='tool'
                    AND json_type(body,'$.item.tool.arguments')!='text')
                AND seq IS NOT (SELECT seq FROM items
                    WHERE thread_id=events.thread_id AND id=json_extract(events.body,'$.item.id'))",
        )?;
        let rows = query.query_map(params![after, through], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_events(&mut self, seqs: &[i64]) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut deleted = 0;
        {
            let mut delete = tx.prepare("DELETE FROM events WHERE seq=?1")?;
            for seq in seqs {
                deleted += delete.execute([seq])?;
            }
        }
        tx.commit()?;
        Ok(deleted)
    }

    // forks rebuild items from events, so keep a tool call's first parsed arguments logged
    /// The item seq and persisted `at` timestamp when `item` updated its
    /// running row in place. Returning the persisted `at` keeps streamed events
    /// aligned with SQLite so peer-link delta encoding matches across chunks
    /// >1ms apart.
    pub(crate) fn update_running_item(
        &self,
        thread_id: &str,
        item: &Value,
    ) -> Result<Option<(i64, Option<String>)>> {
        if item["state"] != "running"
            || item["threadId"].as_str() != Some(thread_id)
            || (item["kind"] == "tool" && !item["tool"]["arguments"].is_string())
        {
            return Ok(None);
        }
        let id = item["id"].as_str().context("item missing id")?;
        let body = item.to_string();
        let updated: Option<(i64, Option<String>)> = self
            .conn
            .query_row(
                "UPDATE items SET body=json_set(?3,'$.at',coalesce(json_extract(body,'$.at'),json_extract(?3,'$.at')))
                 WHERE thread_id=?1 AND id=?2 AND json_extract(body,'$.state')='running'
                 RETURNING seq, json_extract(body,'$.at')",
                params![thread_id, id, body],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(updated)
    }

    /// Marks that the daemon ran until now, in the one row of `daemon_ran`:
    /// the next launch's downtime counts from it (`LAST_ACTIVITY`).
    pub fn record_ran(&mut self) -> Result<()> {
        self.conn.execute(
            "INSERT INTO daemon_ran(singleton, at) VALUES(1, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(singleton) DO UPDATE SET at=excluded.at",
            [],
        )?;
        self.maintain_thread_stats(1000)?;
        Ok(())
    }

    pub fn event(&mut self, event: &Value) -> Result<Option<Item>> {
        let (completion, retire) = self.atomically("event", |store| store.write_event(event))?;
        if let Some(actor) = retire {
            let id = event["threadId"]
                .as_str()
                .context("event missing threadId")?;
            self.retire_after_event(id, actor)?;
        }
        Ok(completion)
    }

    /// Retires thread `id` as `actor`, as `write_event` decided.
    pub(crate) fn retire_after_event(&mut self, id: &str, actor: JournalActor) -> Result<()> {
        self.with_journal_actor(actor, |store| {
            store.patch(json!({"id":id,"placement":"retired"}))
        })?;
        Ok(())
    }

    /// `event`'s writes, in the caller's transaction. Returns the
    /// completion reply and, when the event retires the thread, the actor
    /// `retire_after_event` retires it as once the transaction commits.
    pub(crate) fn write_event(
        &mut self,
        event: &Value,
    ) -> Result<(Option<Item>, Option<JournalActor>)> {
        let id = event["threadId"]
            .as_str()
            .context("event missing threadId")?;
        self.writable(id)?;
        if event["kind"] == "item" && self.update_running_item(id, &event["item"])?.is_some() {
            return Ok((None, None));
        }
        let mut event = event.clone();
        let turn_ended = event["status"] == "idle";
        if turn_ended && !self.thread(id)?.queue_paused && self.unresolved_work(id)? {
            event["status"] = json!("delegating");
        }
        let completion = if event["kind"] == "status" && event["status"] == "idle" {
            self.completion_reply(&self.thread(id)?)?
        } else {
            None
        };
        if let Some(reply) = &completion {
            event["completionReplyId"] = json!(reply.id);
        }
        let mut open_task = None;
        let mut report_delivered = false;
        let mut quiet_tick = false;
        if let Some(status) = event.get("status") {
            let mut status: Status = serde_json::from_value(status.clone())?;
            let callers = if turn_ended && status == Status::Delegating {
                status = Status::Idle;
                crate::delegation::Callers::Delegating
            } else {
                crate::delegation::Callers::All
            };
            // A restart that will resume the thread keeps its requests open.
            let resuming = event["resuming"] == true;
            if matches!(
                status,
                Status::Idle | Status::Failed | Status::Disconnected | Status::Killed
            ) && !resuming
                && !(status == Status::Idle
                    && !self.thread(id)?.queue_paused
                    && self.pending_question(id)?.is_some())
            {
                let before = self.thread(id)?;
                let completion = if status == Status::Idle && before.queue_paused {
                    Status::Killed
                } else {
                    status
                };
                report_delivered = completion == Status::Idle && self.reviewer_reporting(id)?;
                let signals = if completion == Status::Idle && self.nudge_applies(&before) {
                    self.open_task_signals(id)?
                } else {
                    Vec::new()
                };
                let held = self.open_task(id, &signals)?;
                let sleeping = completion == Status::Idle
                    && !before.queue_paused
                    && before.sleep.as_ref().is_some_and(|sleep| sleep.pending);
                if completion == Status::Idle
                    && !sleeping
                    && turn_ended
                    && before
                        .persistent
                        .as_ref()
                        .is_some_and(|persistent| persistent.failures == 0)
                {
                    quiet_tick = self.quiet_current_tick(&before)?;
                }
                if sleeping {
                    self.complete(id, completion, Some("sleeping"), callers)?;
                } else if self.holds_requests(&before, &signals) {
                    self.complete(id, completion, held.as_deref(), callers)?;
                } else {
                    if let Some(task) = held.as_deref().filter(|_| self.nudge_after_secs > 0) {
                        self.post_open_task_blockers(&before, task)?;
                    }
                    let outage = completion == Status::Failed
                        && event.get("failedOn").is_some_and(|on| !on.is_null())
                        && before.hold.is_empty();
                    if outage {
                        self.complete_outage(id, callers)?;
                    } else {
                        self.complete(id, completion, None, callers)?;
                    }
                }
                open_task = self.open_task(id, &signals)?;
            }
        }
        let mut thread = self.thread(id)?;
        let stored = serde_json::to_string(&thread)?;
        if completion.is_some() {
            thread.raise_unread();
        }
        if turn_ended {
            // Until the session takes input from the user, what the thread
            // says next is background (`folds_reply`).
            thread.background_turn = true;
        }
        if event["kind"] == "retry" {
            thread.retry = serde_json::from_value(event["retry"].clone())?;
        }
        if event["kind"] == "compacting" {
            thread.compacting = serde_json::from_value(event["compacting"].clone())?;
        }
        let previous_status = thread.status;
        if event["kind"] == "tools" {
            let was_waiting = thread.waiting_on_tools;
            let ran = std::mem::replace(
                &mut thread.running_tools,
                serde_json::from_value(event["running"].clone())?,
            );
            thread.waiting_on_tools = event["waiting"].as_bool().unwrap_or(false);
            let changed = ran != thread.running_tools;
            self.tick_on_tools(&mut thread, was_waiting, changed)?;
        }
        if let Some(item) = event
            .get("item")
            .filter(|_| event["kind"] == "item" || event["kind"] == "notification")
        {
            self.rearm_tick_on_reply(&mut thread, item)?;
        }
        if let Some(status) = event.get("status") {
            if status != "running" || event["turn"] == true {
                thread.retry = None;
            }
            thread.failed_on = match event.get("failedOn") {
                Some(failed_on) => serde_json::from_value(failed_on.clone())?,
                None => None,
            };
            let before = thread.status;
            let was_busy = before.busy();
            thread.status = serde_json::from_value(status.clone())?;
            if starts_turn(&event, before, thread.status) && self.owns(&thread) {
                thread.count_turn();
            }
            if let Some(persistent) = &mut thread.persistent {
                if turn_ended {
                    persistent.failures = 0;
                    persistent.retry_after = None;
                    if quiet_tick {
                        persistent.quiet_ticks = persistent.quiet_ticks.saturating_add(1);
                    } else {
                        persistent.quiet_ticks = 0;
                    }
                }
                let reason = match thread.status {
                    _ if !was_busy => None,
                    Status::Failed => Some(self.latest_error(id)?),
                    Status::Disconnected if event.get("interruptedAt").is_some() => {
                        Some("River Pilot restarted during a turn".into())
                    }
                    Status::Disconnected => Some("The agent session ended during a turn".into()),
                    Status::Killed => Some("Killed".into()),
                    _ => None,
                };
                if let Some(reason) = reason {
                    persistent.quiet_ticks = 0;
                    persistent.retry_after = if thread.status == Status::Failed {
                        crate::sleep::quota_retry_after(
                            &reason,
                            persistent.tick_secs,
                            chrono::Utc::now(),
                        )
                        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                    } else {
                        None
                    };
                    persistent.last_failure = Some(TurnFailure {
                        at: self.now()?,
                        reason,
                    });
                }
            }
            if !thread.status.busy() {
                thread.compacting = false;
                thread.running_tools.clear();
                thread.waiting_on_tools = false;
                thread.active_turn = false;
            }
            if was_busy
                && matches!(
                    thread.status,
                    Status::Waiting | Status::Failed | Status::Disconnected | Status::Killed
                )
                && self.viewing.as_deref() != Some(id)
                && self.human_attention(id, thread.status)?
            {
                thread.raise_unread();
            }
        }
        let owner_alert = event["kind"] == "notification" && self.owner_alert(id)?;
        if event["kind"] == "notification" {
            if !thread.active_turn
                || !(owner_alert || thread.delegate || self.human_recipient(id)?)
            {
                bail!(
                    "notify_user requires an active human request. Report peer-addressed work to its caller instead."
                );
            }
            if self.viewing.as_deref() != Some(id) {
                thread.raise_unread();
            }
        }
        if event["turn"] == true {
            thread.active_turn = true;
            thread.end_worded_wait();
        }
        if event.get("status").is_some() && thread.sleep.is_some() {
            let pending = thread.sleep.as_ref().is_some_and(|sleep| sleep.pending);
            if pending
                && thread.status == Status::Idle
                && !thread.queue_paused
                && self.sleep_ready(&thread, false)?
            {
                if let Some(sleep) = &mut thread.sleep {
                    sleep.pending = false;
                    thread.unread = false;
                }
            } else if (pending && thread.status != Status::Running)
                || (!pending && thread.status != Status::Idle)
            {
                thread.sleep = None;
            }
        }
        // A busy thread's tick counts from when it came to delegate or wait.
        if event.get("status").is_some()
            && thread.status != previous_status
            && let Some(persistent) = &mut thread.persistent
        {
            persistent.busy_tick = None;
            self.arm_tick_already_waiting(&mut thread)?;
        }
        if event["kind"] == "item"
            && matches!(
                event["item"]["kind"].as_str(),
                Some("error" | "question" | "approval")
            )
            && event["item"]["request"]["blocking"] != false
            && thread.sleep.as_ref().is_some_and(|sleep| sleep.pending)
        {
            thread.sleep = None;
        }
        if event.get("status").is_some() {
            self.arm_tick(&mut thread)?;
            self.arm_nudge(&mut thread, open_task);
            self.settle_waiting(&mut thread)?;
        }
        let mut retire = None;
        if event.get("status").is_some() && thread.retire_on_idle && !thread.status.busy() {
            let ready = thread.status == Status::Idle
                && !thread.queue_paused
                && self.retirement_ready(&thread)?;
            let needs_acceptance =
                thread.delegated() && thread.delegation != Some(crate::model::Delegation::Finished);
            if ready && !needs_acceptance {
                retire = Some(self.retirement_journal_actor(id)?);
            }
            thread.retire_on_idle = ready && needs_acceptance;
        }
        // An open task (`open_task`) can hold the request open: nothing was
        // delivered yet.
        if report_delivered
            && thread.status == Status::Idle
            && !thread.queue_paused
            && !thread.delegate
            && self.requests(id, RequestState::Active)?.is_empty()
            && self.retirement_ready(&thread)?
        {
            // A child reviewer's report reached its parent: that is the
            // accepted result, so nothing is left for the parent to finish.
            if thread.delegated() {
                thread.delegation = Some(crate::model::Delegation::Finished);
                thread.delivery = None;
                thread.acknowledged = None;
            }
            retire.get_or_insert(JournalActor::System);
        }
        let at = self.now()?;
        let body = event.to_string();
        let conn = &self.conn;
        conn.execute(
            "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
            params![at, id, body],
        )?;
        let seq = conn.last_insert_rowid();
        if event["kind"] == "usage" && event["estimated"] == false {
            conn.execute(
                "UPDATE welcome SET dismissed=1 WHERE singleton=1 AND dismissed=0",
                [],
            )?;
        }
        if event["kind"] == "reply"
            && let (Some(input_id), Some(item_id)) =
                (event["inputId"].as_str(), event["itemId"].as_str())
            // A folded reply (`folds_reply`) is background work, never the
            // reply to the user's request; one to a thread caller still goes
            // back to it as the request's result.
            && !(event["folded"] == true && event["to"].is_null())
        {
            let current = conn.execute(
                "UPDATE requests SET body=json_set(body,'$.completionReplyId',?4) WHERE id=?1 AND thread_id=?2 AND json_extract(body,'$.state')='active' AND json_extract(body,'$.inputId')=?3",
                params![thread.request_id, id, input_id, item_id],
            )?;
            if current == 1 && event["human"] == true {
                conn.execute(
                    "UPDATE items SET body=json_patch(
                        json_set(
                            body,
                            '$.reply', json('true'),
                            '$.display', 'reply',
                            '$.unacked', CASE json_type(body,'$.unacked') WHEN 'false' THEN json('false') ELSE json('true') END
                        ),
                        CASE WHEN ?3 != '' AND json_type(body,'$.replyTo') IS NULL
                            THEN json_object('replyTo', ?3)
                            ELSE '{}'
                        END
                    ) WHERE thread_id=?1 AND id=?2",
                    params![id, item_id, input_id],
                )?;
            }
            if current == 1
                && let Some(to) = event["to"].as_str()
            {
                conn.execute(
                    "UPDATE items SET body=json_set(body,'$.to',?3) WHERE thread_id=?1 AND id=?2",
                    params![id, item_id, to],
                )?;
            }
        }
        if event["kind"] == "notification" && !owner_alert {
            let input_id = event["inputId"]
                .as_str()
                .context("Notification missing originating input ID")?;
            let item_id = event["item"]["id"]
                .as_str()
                .context("Notification missing message ID")?;
            if conn.execute(
                "UPDATE requests SET body=json_set(body,'$.notificationId',?4) WHERE id=?1 AND thread_id=?2 AND json_extract(body,'$.state')='active' AND json_extract(body,'$.inputId')=?3",
                params![thread.request_id, id, input_id, item_id],
            )? != 1 {
                bail!("Notification belongs to a superseded or inactive input. Read the current request before notifying the user.");
            }
        }
        if event["kind"] == "retry" {
            let discarded: Vec<String> = serde_json::from_value(event["discarded"].clone())?;
            for item in discarded {
                conn.execute(
                    "DELETE FROM items WHERE thread_id=?1 AND id=?2",
                    params![id, item],
                )?;
            }
        }
        if event.get("status").is_some() && !thread.status.busy() {
            // A message sent into a turn that ended before it reached the
            // agent starts the next turn: it no longer joins work under way.
            conn.execute(
                "UPDATE requests SET body=json_remove(body,'$.joined') WHERE thread_id=?1 AND json_extract(body,'$.state')='queued' AND json_extract(body,'$.joined')",
                [id],
            )?;
        }
        if event["kind"] == "modelItem"
            && event["item"]["role"] == "user"
            && let Some(message_id) = event["item"]["id"].as_str()
        {
            // A tick or reminder that joins a turn under way (`action::send`
            // left the turn's request current) asks nothing of it: its
            // request settles now, and the turn's request keeps its input and
            // replies. A turn that ended before the session took it starts a
            // turn of its own.
            let joining = thread.status.busy()
                && thread.status != Status::Delegating
                && thread.request_id.as_deref() != Some(message_id)
                && conn
                    .query_row(
                        "SELECT body FROM queued_messages WHERE id=?1 AND thread_id=?2",
                        params![message_id, id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .map(|body| serde_json::from_str::<crate::queue::QueuedMessage>(&body))
                    .transpose()?
                    .is_some_and(|message| message.joins);
            if joining {
                conn.execute("UPDATE requests SET body=json_set(body,'$.state','completed','$.startedSeq',?3) WHERE id=?1 AND thread_id=?2 AND json_extract(body,'$.state')='queued'", params![message_id,id,seq])?;
            } else {
                if conn.execute("UPDATE requests SET body=json_set(body,'$.state','active','$.startedSeq',?3) WHERE id=?1 AND thread_id=?2 AND json_extract(body,'$.state')='queued'", params![message_id,id,seq])? > 0 {
                    thread.request_id = Some(message_id.to_owned());
                    thread.waiting_for = None;
                }
                conn.execute(
                    "UPDATE requests SET body=json_remove(json_set(body,'$.inputId',?3),'$.notificationId','$.completionReplyId') WHERE id=?1 AND thread_id=?2",
                    params![thread.request_id, id, message_id],
                )?;
                thread.peer_only = false;
            }
            if thread.delegated() {
                thread.delegation = Some(crate::model::Delegation::Working);
            }
            let queued: Option<String> = conn
                .query_row(
                    "DELETE FROM queued_messages WHERE id=?1 AND thread_id=?2 RETURNING body",
                    params![message_id, id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(queued) = queued {
                let message: crate::queue::QueuedMessage = serde_json::from_str(&queued)?;
                // A row from before messages had a type counts as the
                // user's: it never folds what follows.
                if message
                    .message
                    .as_ref()
                    .is_none_or(crate::message::Message::foreground)
                {
                    thread.background_turn = false;
                }
                let item = crate::action::user_item(&message, at.clone());
                let user = json!({"kind":"item","threadId":id,"item":item}).to_string();
                conn.execute(
                    "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
                    params![at, id, user],
                )?;
                conn.execute(
                    "INSERT INTO items VALUES(?1,?2,?3,?4) ON CONFLICT(thread_id,id) DO UPDATE SET body=excluded.body",
                    params![id, item.id, serde_json::to_string(&item)?, conn.last_insert_rowid()],
                )?;
            }
        }
        if let Some(answer) = event.get("answer") {
            let answer: crate::queue::QueuedMessage = serde_json::from_value(answer.clone())?;
            if answer.thread_id != id {
                bail!("Answer thread does not match event owner");
            }
            thread.sleep = None;
            conn.execute(
                "INSERT INTO queued_messages VALUES(?1,?2,?3)",
                params![answer.id, id, serde_json::to_string(&answer)?],
            )?;
        }
        if let Some(item) = event
            .get("item")
            .filter(|_| event["kind"] == "item" || event["kind"] == "notification")
        {
            if item["threadId"].as_str() != Some(id) {
                bail!("Item thread does not match event owner");
            }
            let mut item = item.clone();
            if item["at"].is_null() {
                item["at"] = json!(at);
            }
            if item["kind"] == "assistant" && item["state"] == "complete" {
                item["completedSeq"] = json!(seq);
                if event["kind"] == "notification"
                    && item["notification"] == true
                    && item["to"].is_null()
                    && item["unacked"].is_null()
                {
                    item["unacked"] = json!(true);
                    if item["replyTo"].is_null()
                        && let Some(input_id) = event["inputId"].as_str().filter(|s| !s.is_empty())
                    {
                        item["replyTo"] = json!(input_id);
                    }
                }
                if self.viewing.as_deref() == Some(id) {
                    conn.execute(
                        "UPDATE requests SET body=json_set(body,'$.readSeq',?3) WHERE id=?1 AND thread_id=?2",
                        params![thread.request_id, id, seq],
                    )?;
                }
            }
            let item_id = item["id"].as_str().context("item missing id")?;
            if item["kind"] == "system" && item["state"] == "resolved" {
                conn.execute(
                    "INSERT INTO journal(thread_id,kind,text,data) SELECT ?1,'alert_dismissed','Dismissed system alert',?3 FROM items WHERE thread_id=?1 AND id=?2 AND json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved'",
                    params![id, item_id, json!({"item":item_id}).to_string()],
                )?;
            }
            conn.execute(
                "INSERT INTO items VALUES(?1,?2,?3,?4)
                 ON CONFLICT(thread_id,id) DO UPDATE SET body=json_patch(
                    json_set(
                        excluded.body,
                        '$.at', coalesce(json_extract(items.body,'$.at'), json_extract(excluded.body,'$.at')),
                        '$.doneAt', coalesce(json_extract(items.body,'$.doneAt'), json_extract(excluded.body,'$.doneAt'))
                    ),
                    json_object(
                        'completedSeq', coalesce(json_extract(items.body,'$.completedSeq'), json_extract(excluded.body,'$.completedSeq')),
                        'readAt', coalesce(json_extract(items.body,'$.readAt'), json_extract(excluded.body,'$.readAt')),
                        'awaitsRead', json(coalesce(items.body->'$.awaitsRead', excluded.body->'$.awaitsRead')),
                        'unacked', json(coalesce(items.body->'$.unacked', excluded.body->'$.unacked')),
                        'replyTo', coalesce(json_extract(items.body,'$.replyTo'), json_extract(excluded.body,'$.replyTo'))
                    )
                 )",
                params![id, item_id, item.to_string(), seq],
            )?;
        }
        if event.get("status").is_some() && !thread.status.busy() {
            conn.execute("UPDATE items INDEXED BY items_pending_approvals SET body=json_set(body,'$.state','resolved') WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'",[id])?;
            conn.execute("UPDATE items INDEXED BY items_running_messages SET body=json_set(body,'$.state','complete','$.doneAt',strftime('%Y-%m-%dT%H:%M:%fZ','now')) WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('reasoning','assistant') AND json_extract(body,'$.state')='running'",[id])?;
        }
        let changed = serde_json::to_string(&thread)?;
        if changed != stored {
            conn.execute(
                "UPDATE threads SET body=?2 WHERE id=?1",
                params![id, changed],
            )?;
            if event.get("status").is_some() {
                let current_ver: i64 =
                    conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
                if matches!(current_ver, 6 | 9 | 10) {
                    sync_flag_schema_version_conn(conn)?;
                }
            }
        }
        Ok((completion, retire.filter(|_| !thread.delegate)))
    }
}

/// Whether status `event` starts a new turn: marked `turn`, it moves the
/// thread into `Running` from any other status, or into `Waiting` from
/// outside a turn. A message steered into a running turn starts none.
fn starts_turn(event: &Value, before: Status, after: Status) -> bool {
    event["turn"] == true
        && match after {
            Status::Running => before != Status::Running,
            Status::Waiting => !before.busy(),
            _ => false,
        }
}

impl Store {
    /// The items a stop settles on thread `id`: pending approvals and
    /// running text, as stored.
    pub(crate) fn unsettled(&self, id: &str) -> Result<Vec<Value>> {
        rows(
            &self.conn,
            "SELECT json_set(body,'$.seq',seq) FROM items INDEXED BY items_pending_approvals WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'
            UNION ALL SELECT json_set(body,'$.seq',seq) FROM items INDEXED BY items_running_messages WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('reasoning','assistant') AND json_extract(body,'$.state')='running'",
            [id],
        )
    }

    /// Of `before`, the items now stored in another state: what an event
    /// on thread `id` settled.
    pub(crate) fn settled_by(&self, id: &str, before: &[Value]) -> Result<Vec<Value>> {
        let mut settled = Vec::new();
        for item in before {
            let Some(item_id) = item["id"].as_str() else {
                continue;
            };
            let Some(now) = rows(
                &self.conn,
                "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 AND id=?2",
                params![id, item_id],
            )?
            .pop() else {
                continue;
            };
            if now["state"] != item["state"] {
                settled.push(now);
            }
        }
        Ok(settled)
    }

    pub fn set_setup(&mut self, id: &str, setup: Option<crate::model::Setup>) -> Result<Thread> {
        self.writable(id)?;
        let mut thread = self.thread(id)?;
        let finished_fork_copy = crate::fork::copying(&thread) && setup.is_none();
        thread.setup = setup;
        thread.worktree_removed = None;
        let body = serde_json::to_string(&thread)?;
        atomically_conn(&self.conn, "set_setup", |conn| {
            conn.execute("UPDATE threads SET body=?2 WHERE id=?1", params![id, body])?;
            if finished_fork_copy {
                // Close the fork's copied-item filter window right after its
                // `setup: null` thread update so every later live item streams.
                conn.execute(
                    "UPDATE fork_copy_log SET through=(SELECT coalesce(max(seq),0) FROM log) WHERE thread_id=?1",
                    [id],
                )?;
            }
            Ok(())
        })?;
        Ok(thread)
    }

    pub fn set_unread(&mut self, id: &str, unread: bool) -> Result<Option<Thread>> {
        self.writable(id)?;
        let mut thread = self.thread(id)?;
        let changed = thread.unread != unread;
        if !changed && unread {
            return Ok(None);
        }
        if changed {
            thread.unread = unread;
            if self.owns(&thread) {
                thread.rev += 1;
                if unread {
                    thread.raise_unread();
                }
            }
        }
        let body = changed
            .then(|| serde_json::to_string(&thread))
            .transpose()?;
        self.atomically("set_unread", |store| {
            if !unread {
                store.conn.execute(
                    "UPDATE requests SET body=json_set(body,'$.readSeq',coalesce((SELECT max(seq) FROM events WHERE thread_id=?2),0)) WHERE id=?1 AND thread_id=?2",
                    params![thread.request_id, id],
                ).context("Recording viewed completion reply")?;
            }
            if let Some(body) = &body {
                store.conn.execute(
                    "UPDATE threads SET body=?2 WHERE id=?1",
                    params![id, body],
                )?;
            }
            Ok(())
        })?;
        Ok(changed.then_some(thread))
    }

    pub fn unread_count(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM threads WHERE json_extract(body,'$.unread')=1 AND json_extract(body,'$.placement')!='retired'",
            [],
            |row| row.get(0),
        )?)
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_FLAG_SCHEMA_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn fail_next_flag_schema_sync(fail: bool) {
    FAIL_FLAG_SCHEMA_SYNC.with(|flag| flag.set(fail));
}

pub(crate) fn atomically_conn<T>(
    conn: &rusqlite::Connection,
    name: &str,
    write: impl FnOnce(&rusqlite::Connection) -> Result<T>,
) -> Result<T> {
    let outer = conn.is_autocommit();
    if outer {
        conn.execute_batch("BEGIN IMMEDIATE")?;
    } else {
        conn.execute_batch(&format!("SAVEPOINT {name}"))?;
    }
    let rollback = || {
        if !conn.is_autocommit() {
            let _ = if outer {
                conn.execute_batch("ROLLBACK")
            } else {
                conn.execute_batch(&format!(
                    "ROLLBACK TO SAVEPOINT {name}; RELEASE SAVEPOINT {name}"
                ))
            };
        }
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(conn)));
    match outcome {
        Ok(Ok(value)) => {
            let commit_sql = if outer {
                "COMMIT".to_owned()
            } else {
                format!("RELEASE SAVEPOINT {name}")
            };
            if let Err(error) = conn.execute_batch(&commit_sql) {
                rollback();
                return Err(error).with_context(|| format!("committing transaction {name}"));
            }
            Ok(value)
        }
        Ok(Err(error)) => {
            rollback();
            Err(error)
        }
        Err(payload) => {
            rollback();
            std::panic::resume_unwind(payload);
        }
    }
}

type FlaggedThreadsMap = HashMap<(String, String), std::collections::BTreeSet<String>>;

static FLAGGED_THREADS: std::sync::LazyLock<parking_lot::RwLock<FlaggedThreadsMap>> =
    std::sync::LazyLock::new(Default::default);

type RemovedFlagsMap =
    HashMap<String, std::collections::BTreeSet<std::collections::BTreeSet<String>>>;

/// By host, the flags of threads whose row is gone. What named one can
/// outlast it for any time, such as a wait in the copy of a thread whose
/// computer is offline, so it counts as hidden for good (`hides_a_thread`),
/// as a deleted thread that keeps its row does. Read from `flagged_deletions`,
/// which the transaction that removes the row writes, dated `NEVER_PRUNED`.
/// Locked after `FLAGGED_THREADS`.
static REMOVED_FLAGS: std::sync::LazyLock<parking_lot::RwLock<RemovedFlagsMap>> =
    std::sync::LazyLock::new(Default::default);

/// Both maps change under one lock, so a thread that moves from one to the
/// other is never in neither.
pub(crate) fn replace_host_flagged_threads(
    host: &str,
    entries: Vec<(String, std::collections::BTreeSet<String>)>,
    removed: std::collections::BTreeSet<std::collections::BTreeSet<String>>,
) {
    let mut map = FLAGGED_THREADS.write();
    REMOVED_FLAGS.write().insert(host.to_owned(), removed);
    map.retain(|(entry_host, _), _| entry_host != host);
    for (id, flags) in entries {
        if !flags.is_empty() {
            map.insert((host.to_owned(), id), flags);
        }
    }
}

pub(crate) fn merge_host_flagged_threads(
    host: &str,
    entries: Vec<(String, std::collections::BTreeSet<String>)>,
) {
    if entries.is_empty() {
        return;
    }
    let mut map = FLAGGED_THREADS.write();
    for (id, flags) in entries {
        if !flags.is_empty() {
            map.entry((host.to_owned(), id))
                .and_modify(|existing| existing.extend(flags.iter().cloned()))
                .or_insert(flags);
        }
    }
}

static FLAG_ENABLE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
type FlagEnableEntry = (u64, String, String, std::collections::BTreeSet<String>);
static FLAG_ENABLE_LOG: std::sync::LazyLock<
    parking_lot::RwLock<std::collections::VecDeque<FlagEnableEntry>>,
> = std::sync::LazyLock::new(|| parking_lot::RwLock::new(std::collections::VecDeque::new()));

pub(crate) fn current_flag_enable_seq() -> u64 {
    FLAG_ENABLE_SEQ.load(std::sync::atomic::Ordering::Acquire)
}

/// Separate SQLite-native privacy epoch check (independent of `FLAG_ENABLE_LOG` /
/// `threads_flagged_since` so peer sync on unflagged threads keeps `main` semantics). Returns
/// `true` if any thread whose flags this peer does not support experienced a real flag-set change
/// (create-with-flags, flag, unflag), a hard delete, or a PR ownership attach/detach/re-point
/// since `since_epoch_seq`.
pub(crate) fn privacy_epoch_moved_since(
    host: &str,
    since_epoch_seq: i64,
    reader: &Store,
    is_unsupported: impl FnMut(&std::collections::BTreeSet<String>) -> bool,
) -> Result<bool> {
    let changed = reader.flagged_deletions_since(host, since_epoch_seq, is_unsupported)?;
    Ok(!changed.is_empty())
}

pub(crate) fn threads_flagged_since(
    host: &str,
    since_seq: u64,
    mut is_unsupported: impl FnMut(&std::collections::BTreeSet<String>) -> bool,
) -> std::collections::HashSet<String> {
    let log = FLAG_ENABLE_LOG.read();
    log.iter()
        .filter(|(seq, entry_host, _, flags)| {
            *seq > since_seq && entry_host == host && is_unsupported(flags)
        })
        .map(|(_, _, tid, _)| tid.clone())
        .collect()
}

pub(crate) fn record_flagged_thread(
    host: &str,
    thread_id: &str,
    flags: &std::collections::BTreeSet<String>,
) {
    let prev = {
        let mut map = FLAGGED_THREADS.write();
        if flags.is_empty() {
            map.remove(&(host.to_owned(), thread_id.to_owned()))
        } else {
            map.insert((host.to_owned(), thread_id.to_owned()), flags.clone())
        }
    };
    // Preserve `threads_flagged_since` semantics (flag enables only, never unflags) and skip
    // unchanged-flag re-saves so routine edits on private threads never churn the log.
    if !flags.is_empty() && prev.as_ref() != Some(flags) {
        let seq = FLAG_ENABLE_SEQ.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        let mut log = FLAG_ENABLE_LOG.write();
        if log.len() >= 4096 {
            log.pop_front();
        }
        log.push_back((seq, host.to_owned(), thread_id.to_owned(), flags.clone()));
    }
}

static NEXT_STORE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static DEFERRED_FLAG_CLEAR_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static DEFERRED_FLAG_CLEAR_STORES: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashSet<u64>>,
> = std::sync::LazyLock::new(Default::default);

pub(crate) fn next_store_id() -> u64 {
    NEXT_STORE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn mark_deferred_flag_clear_conn(conn: &rusqlite::Connection) {
    let store_id: Option<i64> = conn
        .query_row("SELECT store_id FROM privacy_epoch_meta LIMIT 1", [], |r| {
            r.get(0)
        })
        .optional()
        .ok()
        .flatten();
    if let Some(id) = store_id
        && id > 0
        && DEFERRED_FLAG_CLEAR_STORES.lock().insert(id as u64)
    {
        DEFERRED_FLAG_CLEAR_COUNT.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

fn clear_deferred_flag_clear_store(store_id: u64) {
    if store_id == 0 || DEFERRED_FLAG_CLEAR_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return;
    }
    if DEFERRED_FLAG_CLEAR_STORES.lock().remove(&store_id) {
        DEFERRED_FLAG_CLEAR_COUNT.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Installs connection-scoped `TEMP TRIGGER`s that advance the SQLite-native privacy epoch
/// (`main.flagged_deletions`) atomically in the same transaction or savepoint on:
/// - real flag-set changes on `main.threads` (create-with-flags, flag, unflag — never unchanged saves),
/// - PR attach, detach, or `thread_id`/`via` re-point on `main.prs` touching any flagged thread, and
/// - `pr`/`merged` ownership entries (`thread_id`, `$.threadId`, `$.via`) on `main.journal` touching
///   any flagged thread.
pub(crate) fn install_privacy_epoch_triggers(
    conn: &rusqlite::Connection,
    host: &str,
    store_id: u64,
) -> Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS privacy_epoch_meta(host TEXT NOT NULL, store_id INTEGER NOT NULL);
         DELETE FROM privacy_epoch_meta;",
    )?;
    conn.execute(
        "INSERT INTO privacy_epoch_meta(host, store_id) VALUES(?1, ?2)",
        rusqlite::params![host, store_id as i64],
    )?;
    conn.execute_batch(
        "CREATE TEMP TRIGGER IF NOT EXISTS privacy_epoch_threads_insert AFTER INSERT ON main.threads
         WHEN NOT json_valid(new.body)
           OR (json_extract(new.body,'$.flags') IS NOT NULL AND json_extract(new.body,'$.flags') != '[]')
         BEGIN
             INSERT INTO flagged_deletions(host, thread_id, flags, at)
             VALUES(
                 (SELECT host FROM privacy_epoch_meta LIMIT 1),
                 new.id,
                 CASE WHEN json_valid(new.body) AND json_type(new.body,'$.flags')='array' AND json_array_length(new.body,'$.flags')>0
                      THEN json_extract(new.body,'$.flags')
                      ELSE '[\"__unreadable_flag__\"]' END,
                 CAST(strftime('%s','now') AS INTEGER)
             );
         END;
         CREATE TEMP TRIGGER IF NOT EXISTS privacy_epoch_threads_update_new AFTER UPDATE OF body ON main.threads
         WHEN (CASE WHEN json_valid(old.body) THEN coalesce(json_extract(old.body,'$.flags'),'[]') ELSE '[\"__unreadable_flag__\"]' END)
           != (CASE WHEN json_valid(new.body) THEN coalesce(json_extract(new.body,'$.flags'),'[]') ELSE '[\"__unreadable_flag__\"]' END)
           AND (NOT json_valid(new.body) OR (json_extract(new.body,'$.flags') IS NOT NULL AND json_extract(new.body,'$.flags') != '[]'))
         BEGIN
             INSERT INTO flagged_deletions(host, thread_id, flags, at)
             VALUES(
                 (SELECT host FROM privacy_epoch_meta LIMIT 1),
                 new.id,
                 CASE WHEN json_valid(new.body) AND json_type(new.body,'$.flags')='array' AND json_array_length(new.body,'$.flags')>0
                      THEN json_extract(new.body,'$.flags')
                      ELSE '[\"__unreadable_flag__\"]' END,
                 CAST(strftime('%s','now') AS INTEGER)
             );
         END;
         CREATE TEMP TRIGGER IF NOT EXISTS privacy_epoch_threads_update_old AFTER UPDATE OF body ON main.threads
         WHEN (CASE WHEN json_valid(old.body) THEN coalesce(json_extract(old.body,'$.flags'),'[]') ELSE '[\"__unreadable_flag__\"]' END)
           != (CASE WHEN json_valid(new.body) THEN coalesce(json_extract(new.body,'$.flags'),'[]') ELSE '[\"__unreadable_flag__\"]' END)
           AND (NOT json_valid(old.body) OR (json_extract(old.body,'$.flags') IS NOT NULL AND json_extract(old.body,'$.flags') != '[]'))
         BEGIN
             INSERT INTO flagged_deletions(host, thread_id, flags, at)
             VALUES(
                 (SELECT host FROM privacy_epoch_meta LIMIT 1),
                 old.id,
                 CASE WHEN json_valid(old.body) AND json_type(old.body,'$.flags')='array' AND json_array_length(old.body,'$.flags')>0
                      THEN json_extract(old.body,'$.flags')
                      ELSE '[\"__unreadable_flag__\"]' END,
                 CAST(strftime('%s','now') AS INTEGER)
             );
         END;
         CREATE TEMP TRIGGER IF NOT EXISTS privacy_epoch_prs_insert AFTER INSERT ON main.prs
         BEGIN
             INSERT INTO flagged_deletions(host, thread_id, flags, at)
             SELECT
                 (SELECT host FROM privacy_epoch_meta LIMIT 1),
                 t.id,
                 CASE WHEN json_valid(t.body) AND json_type(t.body,'$.flags')='array' AND json_array_length(t.body,'$.flags')>0
                      THEN json_extract(t.body,'$.flags')
                      ELSE '[\"__unreadable_flag__\"]' END,
                 CAST(strftime('%s','now') AS INTEGER)
             FROM main.threads t
             WHERE t.id IN (new.thread_id, CASE WHEN json_valid(new.body) THEN json_extract(new.body,'$.via') END)
               AND (NOT json_valid(t.body) OR (json_extract(t.body,'$.flags') IS NOT NULL AND json_extract(t.body,'$.flags') != '[]'));
         END;
         CREATE TEMP TRIGGER IF NOT EXISTS privacy_epoch_prs_update AFTER UPDATE ON main.prs
         WHEN old.id IS NOT new.id
           OR old.thread_id IS NOT new.thread_id
           OR coalesce(CASE WHEN json_valid(old.body) THEN json_extract(old.body,'$.via') END, '')
           != coalesce(CASE WHEN json_valid(new.body) THEN json_extract(new.body,'$.via') END, '')
         BEGIN
             INSERT INTO flagged_deletions(host, thread_id, flags, at)
             SELECT
                 (SELECT host FROM privacy_epoch_meta LIMIT 1),
                 t.id,
                 CASE WHEN json_valid(t.body) AND json_type(t.body,'$.flags')='array' AND json_array_length(t.body,'$.flags')>0
                      THEN json_extract(t.body,'$.flags')
                      ELSE '[\"__unreadable_flag__\"]' END,
                 CAST(strftime('%s','now') AS INTEGER)
             FROM main.threads t
             WHERE t.id IN (
                 old.thread_id,
                 new.thread_id,
                 CASE WHEN json_valid(old.body) THEN json_extract(old.body,'$.via') END,
                 CASE WHEN json_valid(new.body) THEN json_extract(new.body,'$.via') END
             )
               AND (NOT json_valid(t.body) OR (json_extract(t.body,'$.flags') IS NOT NULL AND json_extract(t.body,'$.flags') != '[]'));
         END;
         CREATE TEMP TRIGGER IF NOT EXISTS privacy_epoch_prs_delete AFTER DELETE ON main.prs
         BEGIN
             INSERT INTO flagged_deletions(host, thread_id, flags, at)
             SELECT
                 (SELECT host FROM privacy_epoch_meta LIMIT 1),
                 t.id,
                 CASE WHEN json_valid(t.body) AND json_type(t.body,'$.flags')='array' AND json_array_length(t.body,'$.flags')>0
                      THEN json_extract(t.body,'$.flags')
                      ELSE '[\"__unreadable_flag__\"]' END,
                 CAST(strftime('%s','now') AS INTEGER)
             FROM main.threads t
             WHERE t.id IN (old.thread_id, CASE WHEN json_valid(old.body) THEN json_extract(old.body,'$.via') END)
               AND (NOT json_valid(t.body) OR (json_extract(t.body,'$.flags') IS NOT NULL AND json_extract(t.body,'$.flags') != '[]'));
         END;
         CREATE TEMP TRIGGER IF NOT EXISTS privacy_epoch_journal_pr_insert AFTER INSERT ON main.journal
         WHEN new.kind IN ('pr','merged')
         BEGIN
             INSERT INTO flagged_deletions(host, thread_id, flags, at)
             SELECT
                 (SELECT host FROM privacy_epoch_meta LIMIT 1),
                 t.id,
                 CASE WHEN json_valid(t.body) AND json_type(t.body,'$.flags')='array' AND json_array_length(t.body,'$.flags')>0
                      THEN json_extract(t.body,'$.flags')
                      ELSE '[\"__unreadable_flag__\"]' END,
                 CAST(strftime('%s','now') AS INTEGER)
             FROM main.threads t
             WHERE t.id IN (
                 new.thread_id,
                 CASE WHEN json_valid(new.data) THEN json_extract(new.data,'$.threadId') END,
                 CASE WHEN json_valid(new.data) THEN json_extract(new.data,'$.via') END
             )
               AND (NOT json_valid(t.body) OR (json_extract(t.body,'$.flags') IS NOT NULL AND json_extract(t.body,'$.flags') != '[]'));
         END;
         CREATE TEMP TRIGGER IF NOT EXISTS privacy_epoch_journal_pr_delete AFTER DELETE ON main.journal
         WHEN old.kind IN ('pr','merged')
         BEGIN
             INSERT INTO flagged_deletions(host, thread_id, flags, at)
             SELECT
                 (SELECT host FROM privacy_epoch_meta LIMIT 1),
                 t.id,
                 CASE WHEN json_valid(t.body) AND json_type(t.body,'$.flags')='array' AND json_array_length(t.body,'$.flags')>0
                      THEN json_extract(t.body,'$.flags')
                      ELSE '[\"__unreadable_flag__\"]' END,
                 CAST(strftime('%s','now') AS INTEGER)
             FROM main.threads t
             WHERE t.id IN (
                 old.thread_id,
                 CASE WHEN json_valid(old.data) THEN json_extract(old.data,'$.threadId') END,
                 CASE WHEN json_valid(old.data) THEN json_extract(old.data,'$.via') END
             )
               AND (NOT json_valid(t.body) OR (json_extract(t.body,'$.flags') IS NOT NULL AND json_extract(t.body,'$.flags') != '[]'));
         END;",
    )?;
    Ok(())
}

/// The date of a removed thread's mark in `flagged_deletions`: the last second
/// of the year 9999. What names the thread can outlast it for any time, so the
/// mark must stay. Every build's start prunes only rows dated before the last
/// day and reads the date for nothing else, so each leaves this one alone, an
/// earlier build after a rollback too. It fits any integer, float or calendar
/// type, with room to add to it.
const NEVER_PRUNED: i64 = 253_402_300_799;

/// Inserts a SQLite-native tombstone row inside the same transaction or savepoint as a hard
/// thread deletion so it commits or rolls back atomically with the delete (no in-memory tokens,
/// thread-locals, or extra locks).
pub(crate) fn record_flagged_deletion_conn(
    conn: &rusqlite::Connection,
    host: &str,
    thread_id: &str,
    flags: &std::collections::BTreeSet<String>,
) -> Result<()> {
    if flags.is_empty() {
        return Ok(());
    }
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='flagged_deletions')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(());
    }
    let mark = rusqlite::params![host, thread_id, serde_json::to_string(flags)?, NEVER_PRUNED];
    // A copy can be dropped, come back and be dropped again: one mark is enough.
    conn.execute(
        "DELETE FROM flagged_deletions WHERE host=?1 AND thread_id=?2 AND flags=?3 AND at=?4",
        mark,
    )?;
    conn.execute(
        "INSERT INTO flagged_deletions(host, thread_id, flags, at) VALUES(?1, ?2, ?3, ?4)",
        mark,
    )?;
    Ok(())
}

/// Reads a thread's flags inside a delete transaction using `rusqlite::types::Value` so non-text
/// JSON never fails a delete. If `row_has_flags` is true and the JSON cannot be parsed cleanly,
/// returns a fail-closed sentinel flag.
pub(crate) fn row_flags_for_delete(
    conn: &rusqlite::Connection,
    id: &str,
) -> Result<std::collections::BTreeSet<String>> {
    let has_flags = row_has_flags(conn, id)?;
    let raw: Option<String> = conn
        .prepare_cached("SELECT json_extract(body,'$.flags') FROM threads WHERE id=?1")?
        .query_row([id], |row| {
            Ok(match row.get::<_, rusqlite::types::Value>(0)? {
                rusqlite::types::Value::Text(s) => Some(s),
                _ => None,
            })
        })
        .optional()?
        .flatten();
    let parsed: std::collections::BTreeSet<String> = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default();
    if has_flags && parsed.is_empty() {
        return Ok(std::collections::BTreeSet::from([
            "__unreadable_flag__".to_owned()
        ]));
    }
    Ok(parsed)
}

impl Store {
    /// Dispatches a thread share-revocation wake-up immediately when at
    /// autocommit, or queues it to fire once the outermost enclosing
    /// transaction commits.
    pub(crate) fn queue_share_revoke_notify(&self, thread_id: &str) {
        if self.conn.is_autocommit() {
            crate::artifact_shares::notify_thread_shares_pending_revoke(&self.host, thread_id);
        } else {
            self.pending_share_revokes
                .borrow_mut()
                .push(PendingShareRevoke::Thread(thread_id.to_owned()));
        }
    }

    /// Dispatches an artifact-target share-revocation wake-up immediately when
    /// at autocommit, or queues it to fire once the outermost enclosing
    /// transaction commits.
    pub(crate) fn queue_target_share_revoke_notify(&self, kind: &str, target_ref: &str) {
        if self.conn.is_autocommit() {
            crate::artifact_shares::notify_target_shares_pending_revoke(
                &self.host, kind, target_ref,
            );
        } else {
            self.pending_share_revokes
                .borrow_mut()
                .push(PendingShareRevoke::Target(
                    kind.to_owned(),
                    target_ref.to_owned(),
                ));
        }
    }

    /// Dispatches all queued share-revocation wake-ups once the outermost
    /// transaction has committed (no-op while still inside a transaction).
    pub(crate) fn flush_pending_share_revokes(&self) {
        if !self.conn.is_autocommit() {
            return;
        }
        let pending = std::mem::take(&mut *self.pending_share_revokes.borrow_mut());
        for entry in pending {
            match entry {
                PendingShareRevoke::Thread(tid) => {
                    crate::artifact_shares::notify_thread_shares_pending_revoke(&self.host, &tid);
                }
                PendingShareRevoke::Target(kind, target_ref) => {
                    crate::artifact_shares::notify_target_shares_pending_revoke(
                        &self.host,
                        &kind,
                        &target_ref,
                    );
                }
            }
        }
    }

    /// Clears queued share-revocation wake-ups after an outermost rollback.
    pub(crate) fn clear_pending_share_revokes(&self) {
        if self.conn.is_autocommit() {
            self.pending_share_revokes.borrow_mut().clear();
        }
    }

    pub(crate) fn take_deferred_flag_clear(&self) -> bool {
        if self.store_id == 0
            || DEFERRED_FLAG_CLEAR_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0
        {
            return false;
        }
        if DEFERRED_FLAG_CLEAR_STORES.lock().remove(&self.store_id) {
            DEFERRED_FLAG_CLEAR_COUNT.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            true
        } else {
            false
        }
    }

    pub(crate) fn thread_unread_items_global_done(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT done FROM maintenance WHERE task=?1",
                [THREAD_UNREAD_ITEMS_BACKFILL],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Drives one bounded backfill chunk for `thread_unread_items` on this
    /// store connection. Returns `true` once the global backfill is complete.
    pub fn backfill_unread_items_chunk(&mut self, limit_rows: usize) -> Result<bool> {
        const BYTE_BUDGET: usize = 32 * 1024 * 1024;
        const TIME_BUDGET: Duration = Duration::from_millis(150);
        if let Some(chunk) = read_unread_items_backfill_chunk(
            &self.conn,
            None,
            limit_rows,
            BYTE_BUDGET,
            TIME_BUDGET,
        )? {
            return apply_unread_items_backfill_chunk(&mut self.conn, &chunk);
        }
        self.thread_unread_items_global_done()
    }

    pub(crate) fn privacy_epoch(&self) -> Result<i64> {
        self.max_flagged_deletion_seq()
    }

    pub(crate) fn max_flagged_deletion_seq(&self) -> Result<i64> {
        let seq: i64 = self.conn.query_row(
            "SELECT coalesce(MAX(seq), 0) FROM flagged_deletions",
            [],
            |row| row.get(0),
        )?;
        Ok(seq)
    }

    pub(crate) fn flagged_deletions_since(
        &self,
        host: &str,
        since_seq: i64,
        mut is_unsupported: impl FnMut(&std::collections::BTreeSet<String>) -> bool,
    ) -> Result<std::collections::HashSet<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT thread_id, flags FROM flagged_deletions WHERE host = ?1 AND seq > ?2",
        )?;
        let mut rows = stmt.query(rusqlite::params![host, since_seq])?;
        let mut out = std::collections::HashSet::new();
        while let Some(row) = rows.next()? {
            let tid: String = row.get(0)?;
            let raw = match row.get::<_, rusqlite::types::Value>(1)? {
                rusqlite::types::Value::Text(s) => Some(s),
                _ => None,
            };
            let mut flags: std::collections::BTreeSet<String> = raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .map(|v| v.into_iter().collect())
                .unwrap_or_default();
            if flags.is_empty() {
                flags.insert("__unreadable_flag__".to_owned());
            }
            if is_unsupported(&flags) {
                out.insert(tid);
            }
        }
        Ok(out)
    }
}

/// Thread `thread_id`'s row is gone: its flags move to `REMOVED_FLAGS`.
pub(crate) fn clear_flagged_thread(host: &str, thread_id: &str) {
    let mut flagged = FLAGGED_THREADS.write();
    if let Some(flags) = flagged.remove(&(host.to_owned(), thread_id.to_owned())) {
        REMOVED_FLAGS
            .write()
            .entry(host.to_owned())
            .or_default()
            .insert(flags);
    }
}

/// Whether this host holds, or held, a thread with flags.
pub(crate) fn host_has_flagged_threads(host: &str) -> bool {
    hides_a_thread(host, |_| false)
}

/// Whether this host holds, or held, a thread whose flags `may_see` refuses.
pub(crate) fn hides_a_thread(
    host: &str,
    may_see: impl Fn(&std::collections::BTreeSet<String>) -> bool,
) -> bool {
    let flagged = FLAGGED_THREADS.read();
    flagged
        .iter()
        .any(|((entry_host, _), flags)| entry_host == host && !may_see(flags))
        || REMOVED_FLAGS
            .read()
            .get(host)
            .is_some_and(|removed| removed.iter().any(|flags| !may_see(flags)))
}

pub(crate) fn cached_thread_flags(
    host: &str,
    thread_id: &str,
) -> Option<std::collections::BTreeSet<String>> {
    FLAGGED_THREADS
        .read()
        .get(&(host.to_owned(), thread_id.to_owned()))
        .cloned()
}

pub(crate) fn row_has_flags(conn: &rusqlite::Connection, id: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT json_type(body,'$.flags')='array' AND json_array_length(body,'$.flags')>0 FROM threads WHERE id=?1",
        )?
        .query_row([id], |row| row.get::<_, Option<bool>>(0))
        .optional()?
        .flatten()
        .unwrap_or(false))
}

pub(crate) fn ensure_flag_schema_version_conn(
    conn: &rusqlite::Connection,
    target: i64,
) -> Result<()> {
    let target = target
        .max(crate::events_archive::fence(conn)?)
        .max(crate::artifact_shares::fence(conn)?)
        .max(crate::team_sharing::external_caller_fence(conn)?)
        .max(crate::placement_undo::fence(conn)?)
        .max(crate::fork::inheritance_fence(conn)?)
        .max(crate::instructions::standing_orders_fence(conn)?);
    let current: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current != target {
        #[cfg(test)]
        if FAIL_FLAG_SCHEMA_SYNC.with(|flag| flag.replace(false)) {
            bail!("injected flag schema version sync failure");
        }
        conn.execute_batch(&format!("PRAGMA user_version={target};"))?;
    }
    Ok(())
}

/// A status change can release the external-team fence (6), but not the
/// retirement fence (7). Settlement rechecks all fences, so ordinary thread
/// writes need not do that work throughout the Undo window.
pub(crate) fn sync_flag_schema_version_for_change(
    conn: &rusqlite::Connection,
    was_flagged: bool,
    now_flagged: bool,
) -> Result<()> {
    if now_flagged {
        return ensure_flag_schema_version_conn(conn, 3);
    }
    if was_flagged {
        return sync_flag_schema_version_conn(conn);
    }
    let current: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if matches!(current, 6 | 9 | 10) {
        return sync_flag_schema_version_conn(conn);
    }
    Ok(())
}

pub(crate) fn sync_flag_schema_version_if_fenced(conn: &rusqlite::Connection) -> Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current >= 3 {
        return sync_flag_schema_version_conn(conn);
    }
    Ok(())
}

/// Sets `PRAGMA user_version` to 3 while any non-purged thread carries
/// non-empty `flags` or any queued `peer_outbox` row carries protected
/// `sourceFlags`, so pre-flags builds refuse to open the store and ship
fn space_retired_positions_conn(conn: &rusqlite::Connection) -> Result<()> {
    let done: bool = conn
        .query_row(
            "SELECT done FROM maintenance WHERE task='retired_spacing'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if done {
        return Ok(());
    }
    let gap = crate::warps::RETIRED_GAP;
    let rows: Vec<(String, Option<i64>)> = conn
        .prepare(
            "SELECT id, json_extract(body,'$.position') FROM threads \
             WHERE json_extract(body,'$.placement')='retired' \
             ORDER BY coalesce(json_extract(body,'$.position'),0), id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let has_null = rows.iter().any(|(_, p)| p.is_none());
    let needs_spacing = rows.windows(2).any(|pair| {
        pair[1]
            .1
            .unwrap_or(0)
            .saturating_sub(pair[0].1.unwrap_or(0))
            < 2
    });
    let max_safe = i64::MAX - (rows.len() as i64 + 2).saturating_mul(gap);
    let rebase = rows.iter().any(|(_, p)| p.unwrap_or(0) > max_safe);
    if !needs_spacing && !rebase && !has_null {
        conn.execute(
            "INSERT OR REPLACE INTO maintenance(task, through, done) VALUES('retired_spacing', 0, 1)",
            [],
        )?;
        return Ok(());
    }
    let mut updates: Vec<(&str, i64)> = Vec::new();
    if rebase {
        for (i, (id, _)) in rows.iter().enumerate() {
            updates.push((id, (i as i64).saturating_mul(gap)));
        }
    } else if let Some((first_id, first_pos)) = rows.first() {
        let mut prev = first_pos.unwrap_or(0);
        if first_pos.is_none() {
            updates.push((first_id, prev));
        }
        for (id, old_pos) in rows.iter().skip(1) {
            let cur = old_pos.unwrap_or(0);
            if cur.saturating_sub(prev) < 2 {
                let new_pos = prev.saturating_add(gap);
                updates.push((id, new_pos));
                prev = new_pos;
            } else {
                if old_pos.is_none() {
                    updates.push((id, cur));
                }
                prev = cur;
            }
        }
    }
    if updates.is_empty() {
        return Ok(());
    }
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS _respace(id TEXT PRIMARY KEY, pos INTEGER NOT NULL)",
    )?;
    {
        let mut ins = conn.prepare("INSERT INTO _respace(id, pos) VALUES(?1, ?2)")?;
        for (id, pos) in &updates {
            ins.execute(params![id, pos])?;
        }
    }
    conn.execute(
        "UPDATE threads SET body=json_set(body,'$.position',r.pos) FROM _respace r WHERE threads.id=r.id",
        [],
    )?;
    conn.execute_batch("DROP TABLE _respace")?;
    conn.execute(
        "INSERT OR REPLACE INTO maintenance(task, through, done) VALUES('retired_spacing', 0, 1)",
        [],
    )?;
    info!(
        updates = updates.len(),
        "spaced retired thread positions by {gap}"
    );
    Ok(())
}

/// private-derived payloads; returns to 2 once none remain. Events archived
/// out of the database raise it to 4 (`events_archive::fence`).
pub(crate) fn is_thread_trace_locked_conn(conn: &rusqlite::Connection, id: &str) -> Result<bool> {
    let locked: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM thread_trace WHERE thread_id=?1)",
        params![id],
        |row| row.get(0),
    )?;
    Ok(locked)
}

pub(crate) fn lock_thread_trace_conn(conn: &rusqlite::Connection, id: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO thread_trace(thread_id) VALUES(?1)",
        params![id],
    )?;
    Ok(())
}

pub(crate) fn sync_flag_schema_version_conn(conn: &rusqlite::Connection) -> Result<()> {
    let has_purged: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='purged_threads')",
        [],
        |row| row.get(0),
    )?;
    let has_flagged: bool = if has_purged {
        conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM threads
                WHERE json_type(body,'$.flags')='array'
                  AND json_array_length(body,'$.flags')>0
                  AND NOT (
                      json_extract(body,'$.deleted')=1
                      AND id IN (SELECT thread_id FROM purged_threads)
                  )
            )",
            [],
            |row| row.get(0),
        )?
    } else {
        conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM threads
                WHERE json_type(body,'$.flags')='array'
                  AND json_array_length(body,'$.flags')>0
            )",
            [],
            |row| row.get(0),
        )?
    };
    let has_outbox_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='peer_outbox')",
        [],
        |row| row.get(0),
    )?;
    let has_flagged_outbox: bool = has_outbox_table
        && conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM peer_outbox
                WHERE json_type(body,'$.sourceFlags')='array'
                  AND json_array_length(body,'$.sourceFlags')>0
            )",
            [],
            |row| row.get(0),
        )?;
    let target: i64 = if has_flagged || has_flagged_outbox {
        3
    } else {
        2
    };
    ensure_flag_schema_version_conn(conn, target)
}

pub(crate) fn fence_warp_orders_conn(conn: &rusqlite::Connection) -> Result<()> {
    atomically_conn(conn, "fence_warp_orders", |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO maintenance(task, through, done) VALUES('warp_orders_fenced', 0, 1)",
            [],
        )?;
        sync_flag_schema_version_conn(conn)?;
        Ok(())
    })
}

/// A UUID derived from `key` by digest: the same key, the same id, in the
/// shape an id has — for a request that must be made once however many
/// times it is asked for.
pub(crate) fn derived_id(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(key.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_bytes(bytes).into_uuid().to_string()
}

/// The ids of deleted threads, for a reader to leave their rows out.
pub(crate) const DELETED_IDS: &str =
    "(SELECT id FROM threads WHERE json_extract(body,'$.deleted')=1)";

/// The error every write to a deleted thread fails with.
#[derive(Debug)]
pub struct Deleted(pub String);

impl std::fmt::Display for Deleted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Thread {} was deleted", self.0)
    }
}

impl std::error::Error for Deleted {}

/// Whether thread `id` was deleted; a missing thread was not.
pub(crate) fn deleted(conn: &Connection, id: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT json_extract(body,'$.deleted') FROM threads WHERE id=?1",
            [id],
            |row| row.get::<_, Option<bool>>(0),
        )
        .optional()?
        .flatten()
        .unwrap_or(false))
}

/// Fails with `Deleted` when thread `id` was deleted.
pub(crate) fn writable(conn: &Connection, id: &str) -> Result<()> {
    if deleted(conn, id)? {
        return Err(Deleted(id.to_owned()).into());
    }
    Ok(())
}

/// A thread `t` none of whose items is running. A running item's updates
/// leave no change-log entry (`log::schema`), so only a settled thread's
/// newest log seq says it is unchanged. Running items are only reasoning,
/// assistant and tool items, each probed through its partial index.
const SETTLED: &str = "NOT EXISTS(SELECT 1 FROM items WHERE items.thread_id=t.id AND json_extract(items.body,'$.kind') IN ('reasoning','assistant') AND json_extract(items.body,'$.state')='running') AND NOT EXISTS(SELECT 1 FROM items WHERE items.thread_id=t.id AND json_extract(items.body,'$.kind')='tool' AND json_extract(items.body,'$.state') IN ('pending','running'))";

/// The event kinds `Store::history` reads.
const HISTORY_KINDS: &str = "('modelItem','durableItem','memoryItem','workspaceItem','placeholderItem','hostedItem','heldMoved','tickFolded','compaction','toolOutputCapture')";

fn history_kind(body: &str) -> Result<bool> {
    let kind: Value = serde_json::from_str(body)?;
    Ok(matches!(
        kind["kind"].as_str(),
        Some(
            "modelItem"
                | "durableItem"
                | "memoryItem"
                | "workspaceItem"
                | "placeholderItem"
                | "hostedItem"
                | "heldMoved"
                | "tickFolded"
                | "compaction"
                | "toolOutputCapture"
        )
    ))
}

/// Plays one history event, `body` at `seq`, into `history`.
fn apply_history_event(
    seq: i64,
    body: &str,
    history: &mut Indexed,
    compacted_at: &mut Option<i64>,
) -> Result<()> {
    let mut event: Value = serde_json::from_str(body)?;
    match event["kind"].as_str() {
        Some("compaction") => {
            let snapshot = if event["full"].is_array() {
                event["full"].take()
            } else {
                event["items"].take()
            };
            *history = Indexed::new(
                serde_json::from_value(snapshot).context("decoding compaction items")?,
            );
            *compacted_at = Some(seq);
        }
        Some("toolOutputCapture") => {
            let item: river_pilot_harness::Item = serde_json::from_value(event["item"].take())
                .context("decoding tool output capture")?;
            let river_pilot_harness::Item::FunctionCallOutput(captured) = item else {
                anyhow::bail!("tool output capture is not a function call output");
            };
            history.capture(&captured);
        }
        Some(
            "modelItem" | "durableItem" | "memoryItem" | "workspaceItem" | "placeholderItem"
            | "hostedItem",
        ) => {
            history
                .push(serde_json::from_value(event["item"].take()).context("decoding model item")?);
        }
        Some("heldMoved") => {
            let held: Vec<river_pilot_harness::HeldItem> =
                serde_json::from_value(event["items"].take()).context("decoding held items")?;
            history.move_to_end(&held);
        }
        Some("tickFolded") => {
            let count = event["count"].as_u64().unwrap_or(0) as usize;
            let tick_id = event["tickId"].as_str();
            history.fold_tail(count, tick_id);
        }
        _ => {}
    }
    Ok(())
}

/// The newest archived user message of `thread` before `before`: the input
/// `Store::history` names when a compaction summarized every one away and
/// `events` no longer holds it.
fn newest_cold_user_input(conn: &Connection, thread: &str, before: i64) -> Result<Option<String>> {
    let mut hot_folded: std::collections::HashSet<String> = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare(
            "SELECT json_extract(body,'$.tickId') FROM events INDEXED BY events_kind_thread
                WHERE thread_id=?1 AND json_extract(body,'$.kind')='tickFolded' AND seq<?2
                    AND json_extract(body,'$.tickId') IS NOT NULL",
        )?;
        for id in stmt.query_map(params![thread, before], |row| row.get::<_, String>(0))? {
            hot_folded.insert(id?);
        }
    }
    let newest = crate::events_archive::newest_unfolded_user_input(
        conn,
        thread,
        0..=before - 1,
        &hot_folded,
    )?;
    newest
        .map(|row| -> Result<String> {
            let body: Value = serde_json::from_str(&row.body)?;
            body["item"]["id"]
                .as_str()
                .map(str::to_owned)
                .context("an archived input has no id")
        })
        .transpose()
}

pub(crate) fn rows(conn: &Connection, sql: &str, params: impl Params) -> Result<Vec<Value>> {
    let mut query = conn.prepare(sql)?;
    query
        .query_map(params, |r| r.get::<_, String>(0))?
        .map(|r| Ok(serde_json::from_str(&r?)?))
        .collect()
}

/// The host id in `<root>/remote-control-host-id`, minted on a root whose
/// threads name no host yet (a new store, or one a snapshot restored,
/// whose threads the restoring daemon adopts). A store whose threads name
/// a host id and has no id file lost it: a fresh one would make every
/// thread look like another machine's, so that is refused with what to
/// restore.
fn host_id(root: &Path, conn: &Connection) -> Result<String> {
    let path = root.join("remote-control-host-id");
    match fs_err::read_to_string(&path) {
        Ok(id) if !id.trim().is_empty() => Ok(id.trim().to_owned()),
        Ok(_) => bail!(
            "{} is empty; restore it from a backup, or delete it only if this store's threads name no host",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let named: i64 = conn.query_row(
                "SELECT count(*) FROM threads WHERE coalesce(json_extract(body,'$.host'),'') != ''",
                [],
                |row| row.get(0),
            )?;
            if named > 0 {
                bail!(
                    "{} is missing but {named} threads in the store name the old host id; restore the file from a backup rather than minting a new id, which would make every thread look like another machine's",
                    path.display()
                );
            }
            let id = Uuid::new_v4().to_string();
            fs_err::write(&path, &id)?;
            Ok(id)
        }
        Err(error) => Err(error.into()),
    }
}

/// A lock taken on a store's lock file, shared or exclusive, held while
/// this lives. Dropping it unlocks the file before the file closes: a child
/// another thread forks meanwhile shares the open file until its exec, and a
/// close alone would leave the lock with that copy, where a process asking
/// for the lock would find it held. Every store-lock site holds its lock
/// through one, so every return, early or on an error, gives the lock back.
pub struct HeldLock {
    file: std::fs::File,
}

#[cfg(windows)]
const LOCK_SENTINEL_OFFSET: u64 = u64::MAX - 1;

#[cfg(windows)]
fn lock_sentinel_overlapped() -> windows_sys::Win32::System::IO::OVERLAPPED {
    // SAFETY: zero-initialized Win32 `OVERLAPPED` with sentinel offset at `u64::MAX - 1`.
    let mut overlapped: windows_sys::Win32::System::IO::OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.Anonymous.Anonymous.Offset = (LOCK_SENTINEL_OFFSET & 0xFFFF_FFFF) as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (LOCK_SENTINEL_OFFSET >> 32) as u32;
    overlapped
}

impl HeldLock {
    /// Takes `file`'s lock exclusive; `None` while another holds it.
    ///
    /// On Windows, locks a 1-byte sentinel at `u64::MAX - 1` rather than the
    /// whole file `[0, u64::MAX]`, because Windows byte-range locks are
    /// mandatory and locking byte 0 would block other processes from reading
    /// the holder description text in `store.lock`.
    pub fn exclusive(file: std::fs::File) -> std::io::Result<Option<Self>> {
        #[cfg(unix)]
        {
            Self::take(file, std::fs::File::try_lock)
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::{
                LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
            };
            Self::take_windows(file, LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY)
        }
    }

    /// Takes `file`'s lock shared; `None` while another holds it exclusive.
    pub fn shared(file: std::fs::File) -> std::io::Result<Option<Self>> {
        #[cfg(unix)]
        {
            Self::take(file, std::fs::File::try_lock_shared)
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::LOCKFILE_FAIL_IMMEDIATELY;
            Self::take_windows(file, LOCKFILE_FAIL_IMMEDIATELY)
        }
    }

    #[cfg(unix)]
    fn take(
        file: std::fs::File,
        lock: fn(&std::fs::File) -> Result<(), std::fs::TryLockError>,
    ) -> std::io::Result<Option<Self>> {
        match lock(&file) {
            Ok(()) => Ok(Some(Self { file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }

    #[cfg(windows)]
    fn take_windows(file: std::fs::File, flags: u32) -> std::io::Result<Option<Self>> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::{ERROR_LOCK_VIOLATION, GetLastError},
            Storage::FileSystem::LockFileEx,
        };

        let mut overlapped = lock_sentinel_overlapped();
        // SAFETY: locking a non-overlapping 1-byte sentinel at `u64::MAX - 1`.
        let ok = unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &raw mut overlapped) };
        if ok != 0 {
            return Ok(Some(Self { file }));
        }
        let code = unsafe { GetLastError() };
        if code == ERROR_LOCK_VIOLATION {
            Ok(None)
        } else {
            Err(std::io::Error::from_raw_os_error(code as i32))
        }
    }

    /// The locked file.
    pub fn file(&self) -> &std::fs::File {
        &self.file
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Err(error) = self.file.unlock() {
            warn!("unlocking a store lock: {error}");
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;

            let mut overlapped = lock_sentinel_overlapped();
            // SAFETY: unlocking the exact 1-byte sentinel locked by `take_windows`.
            let ok =
                unsafe { UnlockFileEx(self.file.as_raw_handle(), 0, 1, 0, &raw mut overlapped) };
            if ok == 0 {
                let error = std::io::Error::last_os_error();
                warn!("unlocking a store lock: {error}");
            }
        }
    }
}

/// Whether some process holds the store lock at `path` now; `None` when
/// there is no lock file to ask. Asking takes the lock shared for a moment
/// when it is free, and gives it back through `HeldLock`.
pub fn lock_held(path: &Path) -> Option<bool> {
    let file = std::fs::File::open(path).ok()?;
    match HeldLock::shared(file) {
        Ok(Some(_asking)) => Some(false),
        Ok(None) => Some(true),
        Err(_) => None,
    }
}

/// Exclusive ownership of the store at `root`, as an advisory lock on
/// `<root>/store.lock` held for the life of the guard. The River Pilot or daemon
/// that runs the store takes it at startup; `restore` and `migrate` take it
/// too, so neither replaces or copies a database another process has open.
/// The lock is a `HeldLock`, which gives it back however the guard goes.
pub struct Exclusive {
    pub(crate) lock: HeldLock,
    pub root: PathBuf,
}

impl Exclusive {
    /// Takes the lock, or fails naming who holds it.
    pub fn acquire(root: &Path, who: &str) -> Result<Self> {
        Self::take(Self::open(root)?, root, who)
    }

    /// Takes the lock, or `None` while another holds it. Any other failure,
    /// to open, clear or write the lock file, is an error, with its path.
    pub fn try_acquire(root: &Path, who: &str) -> Result<Option<Self>> {
        Self::try_take(Self::open(root)?, root, who)
    }

    /// What `acquire` says while another holds the store at `root`: who,
    /// as the lock's text names it.
    pub fn held(root: &Path, who: &str) -> String {
        let holder = fs_err::read_to_string(root.join("store.lock")).unwrap_or_default();
        format!(
            "the store in {} is open by {}; quit it before {who}",
            root.display(),
            if holder.trim().is_empty() {
                "another River Pilot".to_owned()
            } else {
                holder.trim().to_owned()
            }
        )
    }

    /// The store's lock file, created when it is missing.
    fn open(root: &Path) -> Result<std::fs::File> {
        fs_err::create_dir_all(root)?;
        let path = root.join("store.lock");
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))
    }

    /// `acquire` on the opened lock file `file` of the store at `root`.
    pub(crate) fn take(file: std::fs::File, root: &Path, who: &str) -> Result<Self> {
        match Self::try_take(file, root, who)? {
            Some(taken) => Ok(taken),
            None => bail!(Self::held(root, who)),
        }
    }

    /// `try_acquire` on the opened lock file `file` of the store at `root`.
    fn try_take(file: std::fs::File, root: &Path, who: &str) -> Result<Option<Self>> {
        let path = root.join("store.lock");
        match HeldLock::exclusive(file).with_context(|| format!("locking {}", path.display()))? {
            Some(lock) => Self::hold(lock, root, who).map(Some),
            None => Ok(None),
        }
    }

    /// Names this process `who` in the lock it took, `lock`.
    fn hold(lock: HeldLock, root: &Path, who: &str) -> Result<Self> {
        let path = root.join("store.lock");
        // Held from here: a failure below returns through `lock`'s drop,
        // which gives the lock back.
        lock.file()
            .set_len(0)
            .with_context(|| format!("clearing {}", path.display()))?;
        use std::io::Write as _;
        let mut writer = lock.file();
        writer
            .write_all(format!("{who} (pid {})\n", std::process::id()).as_bytes())
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(Self {
            lock,
            root: root.to_path_buf(),
        })
    }

    /// Adds what the lock's holder is doing to its text, so a River Pilot that
    /// finds the store locked can show the user more than a pid: the text
    /// becomes `{who} (pid N), {doing}`. The `{who} (pid N)` prefix written
    /// at `acquire` is never rewritten, so a reader racing this always
    /// finds the holder named.
    pub fn describe(&self, who: &str, doing: &str) -> Result<()> {
        let prefix = format!("{who} (pid {})", std::process::id());
        let text = format!("{prefix}, {doing}\n");
        let file = self.lock.file();
        // Write the suffix in place past the prefix, then trim anything a
        // longer earlier description left beyond it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt as _;
            file.write_all_at(&text.as_bytes()[prefix.len()..], prefix.len() as u64)?;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt as _;
            let mut offset = prefix.len() as u64;
            let mut remaining = &text.as_bytes()[prefix.len()..];
            while !remaining.is_empty() {
                let written = file.seek_write(remaining, offset)?;
                if written == 0 {
                    anyhow::bail!("short write describing store lock");
                }
                offset += written as u64;
                remaining = &remaining[written..];
            }
        }
        file.set_len(text.len() as u64)?;
        Ok(())
    }
}

/// History items with the positions of each call's outputs, so a
/// `toolOutputCapture` or a held result's move finds them without a scan.
#[derive(Default)]
struct Indexed {
    items: Vec<river_pilot_harness::Item>,
    outputs: HashMap<String, Vec<usize>>,
}

impl Indexed {
    fn new(items: Vec<river_pilot_harness::Item>) -> Self {
        let mut indexed = Self::default();
        for item in items {
            indexed.push(item);
        }
        indexed
    }

    fn push(&mut self, item: river_pilot_harness::Item) {
        if let river_pilot_harness::Item::FunctionCallOutput(output) = &item {
            self.outputs
                .entry(output.call_id.clone())
                .or_default()
                .push(self.items.len());
        }
        self.items.push(item);
    }

    fn capture(&mut self, captured: &river_pilot_harness::item::FunctionCallOutput) {
        for &position in self.outputs.get(&captured.call_id).into_iter().flatten() {
            if let river_pilot_harness::Item::FunctionCallOutput(output) = &mut self.items[position]
            {
                if output.output.chars().count() > river_pilot_harness::tools::DEFAULT_MAX_OUTPUT {
                    output.output.clone_from(&captured.output);
                }
                output.capture.clone_from(&captured.capture);
            }
        }
    }

    /// `HeldItem::move_to_end`, one held call at a time, shifting the
    /// positions of every output after the one it moved.
    fn move_to_end(&mut self, held: &[river_pilot_harness::HeldItem]) {
        for held in held {
            let Some(&from) = self.outputs.get(&held.call_id).and_then(|at| at.last()) else {
                continue;
            };
            river_pilot_harness::HeldItem::move_to_end(std::slice::from_ref(held), &mut self.items);
            let len = self.items.len();
            let moved = if matches!(&self.items[len - 1], river_pilot_harness::Item::FunctionCallOutput(output) if output.call_id == held.call_id)
            {
                1
            } else {
                2
            };
            for (call_id, positions) in &mut self.outputs {
                for position in positions.iter_mut() {
                    if *position == from && *call_id == held.call_id {
                        *position = len - moved;
                    } else if *position > from {
                        *position -= moved;
                    }
                }
            }
        }
    }

    /// Folds a strictly zero-effect silent tick (`tick` user item plus any
    /// reasoning-only / empty assistant items) off the tail of `items`.
    fn fold_tail(&mut self, count: usize, tick_id: Option<&str>) {
        if count == 0 || count > self.items.len() {
            return;
        }
        let start = self.items.len() - count;
        let matches_tick = match &self.items[start] {
            river_pilot_harness::Item::Message(message)
                if message.role == river_pilot_harness::item::Role::User =>
            {
                tick_id.is_none_or(|id| message.id.as_deref() == Some(id))
            }
            _ => false,
        };
        if !matches_tick
            || !self.items[start + 1..]
                .iter()
                .all(river_pilot_harness::coordinator::is_silent_completion_item)
        {
            return;
        }
        self.items.truncate(start);
        self.outputs.retain(|_, positions| {
            positions.retain(|position| *position < start);
            !positions.is_empty()
        });
    }
}

/// Whether `thread`'s workspace setup or history copy is running, which
/// refuses a delete until it finishes.
pub(crate) fn setting_up(thread: &Thread) -> bool {
    thread
        .setup
        .as_ref()
        .is_some_and(|setup| setup.state == SetupState::Preparing)
}

/// Of `closable_ids`' candidates, those no row makes used: no transcript or
/// history, no record, no request or message to or from them, no child.
/// Every table it reads is in `CLOSABLE_TABLES`, and a test keeps the two
/// equal.
pub(crate) const CLOSABLE_QUERY: &str = "WITH c(id) AS (SELECT value FROM json_each(?1))
            SELECT json_quote(id) FROM c
            WHERE NOT EXISTS(SELECT 1 FROM items WHERE thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM events INDEXED BY events_kind_thread WHERE json_extract(body,'$.kind') IN ('modelItem','compaction','edit','command') AND thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM journal WHERE thread_id=c.id AND kind NOT IN ('created','settings','workspace','warp','git'))
                AND NOT EXISTS(SELECT 1 FROM human_decisions WHERE thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM watches WHERE subscriber=c.id)
                AND NOT EXISTS(SELECT 1 FROM requests WHERE thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM peer_inbox WHERE recipient=c.id)
                AND NOT EXISTS(SELECT 1 FROM queued_messages WHERE thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM artifacts WHERE thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM milestones WHERE thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM prs WHERE thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM team_conversations WHERE thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM threads INDEXED BY threads_parent WHERE json_extract(body,'$.parent')=c.id)
                AND NOT EXISTS(SELECT 1 FROM requests INDEXED BY requests_caller_thread WHERE json_extract(body,'$.caller.thread')=c.id)
                AND NOT EXISTS(SELECT 1 FROM peer_inbox INDEXED BY peer_inbox_from WHERE json_extract(body,'$.kind')!='watch' AND json_extract(body,'$.from')=c.id)";

/// The tables whose rows make an unused thread used (`closable_ids`). A
/// window follows exactly these, as the daemon sends them in its snapshot,
/// to know when a thread it holds closable no longer is, or one it holds
/// used became closable. Each is one the log replicates to the window
/// (`log::TABLES`), or one in `CLOSABLE_UNHEARD`, which says why a window
/// needs no word of it.
pub const CLOSABLE_TABLES: &[&str] = &[
    "items",
    "events",
    "journal",
    "human_decisions",
    "watches",
    "requests",
    "peer_inbox",
    "queued_messages",
    "artifacts",
    "milestones",
    "prs",
    "team_conversations",
    "threads",
];

/// The tables of `CLOSABLE_TABLES` the log does not replicate, each with
/// why a window needs no word of their changes.
pub const CLOSABLE_UNHEARD: &[(&str, &str)] = &[(
    "team_conversations",
    "no longer written: rows an older River Pilot wrote only go while no daemon holds the store (`migrate::forget_stale_team_conversations`), and a window reads its views afresh once its daemon is back",
)];

/// Creates `thread_unread_items` and ensures its triggers match the current SQL
/// definitions. Kept current by triggers on `items` and backfilled online in
/// bounded chunks so opening a multi-GB store never runs a blocking full-table
/// `CREATE INDEX` over `items`.
///
/// The table holds only user messages currently awaiting their read mark
/// (`kind = 'user'`, `awaitsRead = true`, `readAt IS NULL`), so `mark_read`
/// queries a handful of rows instead of scanning thousands of tool/assistant
/// items along `items_thread_seq`.
// Not `INSERT OR IGNORE`: the statement that fires a trigger decides how a conflict inside it ends.
pub(crate) fn ensure_unread_items_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS thread_unread_items(
            thread_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            item_id TEXT NOT NULL,
            PRIMARY KEY(thread_id, item_id)
        );
        CREATE INDEX IF NOT EXISTS thread_unread_items_thread_seq
            ON thread_unread_items(thread_id, seq, item_id);",
    )?;
    let triggers = [
        (
            "thread_unread_items_insert",
            "CREATE TRIGGER thread_unread_items_insert AFTER INSERT ON items
                WHEN NEW.thread_id IS NOT NULL
                  AND json_extract(NEW.body,'$.kind') IS 'user'
                  AND json_extract(NEW.body,'$.awaitsRead') IS 1
                  AND json_extract(NEW.body,'$.readAt') IS NULL BEGIN
                    INSERT INTO thread_unread_items(thread_id, seq, item_id)
                    VALUES(NEW.thread_id, NEW.seq, NEW.id)
                    ON CONFLICT(thread_id, item_id) DO UPDATE SET seq = excluded.seq;
                END",
        ),
        (
            "thread_unread_items_update",
            "CREATE TRIGGER thread_unread_items_update AFTER UPDATE ON items
                WHEN (OLD.thread_id IS NOT NULL
                      AND json_extract(OLD.body,'$.kind') IS 'user'
                      AND json_extract(OLD.body,'$.awaitsRead') IS 1
                      AND json_extract(OLD.body,'$.readAt') IS NULL)
                  OR (NEW.thread_id IS NOT NULL
                      AND json_extract(NEW.body,'$.kind') IS 'user'
                      AND json_extract(NEW.body,'$.awaitsRead') IS 1
                      AND json_extract(NEW.body,'$.readAt') IS NULL) BEGIN
                    DELETE FROM thread_unread_items
                    WHERE OLD.thread_id IS NOT NULL
                      AND thread_id = OLD.thread_id
                      AND item_id = OLD.id
                      AND (
                          NEW.thread_id IS NOT OLD.thread_id
                          OR NEW.id IS NOT OLD.id
                          OR NOT (
                              NEW.thread_id IS NOT NULL
                              AND json_extract(NEW.body,'$.kind') IS 'user'
                              AND json_extract(NEW.body,'$.awaitsRead') IS 1
                              AND json_extract(NEW.body,'$.readAt') IS NULL
                          )
                      );
                    INSERT INTO thread_unread_items(thread_id, seq, item_id)
                    SELECT NEW.thread_id, NEW.seq, NEW.id
                    WHERE NEW.thread_id IS NOT NULL
                      AND json_extract(NEW.body,'$.kind') IS 'user'
                      AND json_extract(NEW.body,'$.awaitsRead') IS 1
                      AND json_extract(NEW.body,'$.readAt') IS NULL
                    ON CONFLICT(thread_id, item_id) DO UPDATE SET seq = excluded.seq
                    WHERE thread_unread_items.seq IS NOT excluded.seq;
                END",
        ),
        (
            "thread_unread_items_delete",
            "CREATE TRIGGER thread_unread_items_delete AFTER DELETE ON items
                WHEN OLD.thread_id IS NOT NULL
                  AND json_extract(OLD.body,'$.kind') IS 'user'
                  AND json_extract(OLD.body,'$.awaitsRead') IS 1
                  AND json_extract(OLD.body,'$.readAt') IS NULL BEGIN
                    DELETE FROM thread_unread_items
                    WHERE thread_id = OLD.thread_id AND item_id = OLD.id;
                END",
        ),
    ];
    for (name, sql) in triggers {
        let current: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        if current.as_deref() != Some(sql) {
            conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}; {sql};"))?;
        }
    }
    Ok(())
}

/// Seeds `maintenance(THREAD_UNREAD_ITEMS_BACKFILL)` once on open via an O(1)
/// right-edge seek on `items(rowid)`. Fresh stores start with `done = 1`;
/// existing stores backfill online in bounded chunks without blocking startup.
pub(crate) fn seed_unread_items_backfill(conn: &Connection) -> Result<()> {
    let has_marker: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM maintenance WHERE task=?1)",
        [THREAD_UNREAD_ITEMS_BACKFILL],
        |row| row.get(0),
    )?;
    if !has_marker {
        let max_rowid: i64 =
            conn.query_row("SELECT coalesce(max(rowid), 0) FROM items", [], |row| {
                row.get(0)
            })?;
        let done = i64::from(max_rowid == 0);
        conn.execute(
            "INSERT INTO maintenance(task, through, done) VALUES(?1, ?2, ?3)",
            params![THREAD_UNREAD_ITEMS_BACKFILL, 0_i64, done],
        )?;
    }
    Ok(())
}

pub(crate) struct UnreadItemsChunk {
    pub from_through: i64,
    pub next_through: i64,
    pub done: bool,
    /// `(thread_id, seq, item_id)` candidates awaiting read in this slice.
    pub entries: Vec<(String, i64, String)>,
}

/// Reads one bounded slice of historical `items` rows forward by `rowid` on
/// `conn` (safe on a read-only connection, off `store.lock()`), collecting any
/// user messages still awaiting their read mark (`awaitsRead = true` and
/// `readAt IS NULL`).
pub(crate) fn read_unread_items_backfill_chunk(
    conn: &Connection,
    target_rowid: Option<i64>,
    limit_rows: usize,
    byte_budget: usize,
    time_budget: Duration,
) -> Result<Option<UnreadItemsChunk>> {
    const MAX_ENTRIES: usize = 1_024;
    let limit = limit_rows.max(1) as i64;
    let started = Instant::now();
    let tx = conn.unchecked_transaction()?;
    let progress: Option<(i64, bool)> = tx
        .query_row(
            "SELECT through, done FROM maintenance WHERE task=?1",
            [THREAD_UNREAD_ITEMS_BACKFILL],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((after, false)) = progress else {
        return Ok(None);
    };
    let stop_rowid = match target_rowid {
        Some(target) => target,
        None => tx.query_row("SELECT coalesce(max(rowid), 0) FROM items", [], |row| {
            row.get(0)
        })?,
    };
    if after >= stop_rowid {
        return Ok(Some(UnreadItemsChunk {
            from_through: after,
            next_through: after.max(stop_rowid).max(0),
            done: true,
            entries: Vec::new(),
        }));
    }
    let mut stmt = tx.prepare_cached(
        "SELECT rowid, thread_id, id, seq, octet_length(body),
            CASE WHEN thread_id IS NOT NULL AND json_valid(body)
                  AND json_extract(body,'$.kind') IS 'user'
                  AND json_extract(body,'$.awaitsRead') IS 1
                  AND json_extract(body,'$.readAt') IS NULL
                THEN 1 ELSE 0 END
         FROM items
         WHERE rowid > ?1 AND rowid <= ?2
         ORDER BY rowid ASC
         LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![after, stop_rowid, limit])?;
    let mut max_rowid = after;
    let mut seen = 0_i64;
    let mut bytes = 0_usize;
    let mut exhausted = true;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let rowid: i64 = row.get(0)?;
        max_rowid = rowid;
        seen += 1;
        bytes += row.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as usize;
        if row.get::<_, i64>(5)? != 0
            && let Some(thread_id) = row.get::<_, Option<String>>(1)?
        {
            let item_id: String = row.get(2)?;
            let seq: i64 = row.get(3)?;
            entries.push((thread_id, seq, item_id));
        }
        if seen >= limit
            || bytes >= byte_budget
            || entries.len() >= MAX_ENTRIES
            || (seen & 31 == 0 && started.elapsed() >= time_budget)
        {
            exhausted = false;
            break;
        }
    }
    drop(rows);
    drop(stmt);
    let next_through = if exhausted { stop_rowid } else { max_rowid };
    let done = exhausted || next_through >= stop_rowid;
    Ok(Some(UnreadItemsChunk {
        from_through: after,
        next_through: next_through.max(0),
        done,
        entries,
    }))
}

/// Applies one [`UnreadItemsChunk`] atomically inside a short write
/// transaction, verifying each candidate still exists as an unread awaiting
/// user item in `items` by PK so concurrent `mark_read` updates or deletes
/// between snapshot read and commit can never install a stale row.
pub(crate) fn apply_unread_items_backfill_chunk(
    conn: &mut Connection,
    chunk: &UnreadItemsChunk,
) -> Result<bool> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let progress: Option<(i64, bool)> = tx
        .query_row(
            "SELECT through, done FROM maintenance WHERE task=?1",
            [THREAD_UNREAD_ITEMS_BACKFILL],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((through, false)) = progress else {
        tx.commit()?;
        return Ok(true);
    };
    if through != chunk.from_through {
        tx.commit()?;
        return Ok(false);
    }
    if !chunk.entries.is_empty() {
        let mut verify_thread = tx.prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM threads
                WHERE id=?1
                  AND coalesce(json_extract(body,'$.deleted'), 0) != 1
                  AND NOT EXISTS(SELECT 1 FROM purged_threads WHERE thread_id=?1)
            )",
        )?;
        let mut verify_item = tx.prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM items
                WHERE thread_id=?1 AND id=?2 AND seq=?3
                  AND json_valid(body)
                  AND json_extract(body,'$.kind') IS 'user'
                  AND json_extract(body,'$.awaitsRead') IS 1
                  AND json_extract(body,'$.readAt') IS NULL
            )",
        )?;
        let mut upsert = tx.prepare_cached(
            "INSERT INTO thread_unread_items(thread_id, seq, item_id)
             VALUES(?1, ?2, ?3)
             ON CONFLICT(thread_id, item_id) DO UPDATE SET seq = excluded.seq
             WHERE thread_unread_items.seq IS NOT excluded.seq",
        )?;
        for (thread_id, seq, item_id) in &chunk.entries {
            if !verify_thread.query_row([thread_id], |row| row.get::<_, bool>(0))? {
                continue;
            }
            let live: bool =
                verify_item.query_row(params![thread_id, item_id, seq], |row| row.get(0))?;
            if live {
                upsert.execute(params![thread_id, seq, item_id])?;
            }
        }
    }
    tx.execute(
        "UPDATE maintenance SET through=?1, done=?2 WHERE task=?3",
        params![
            chunk.next_through,
            i64::from(chunk.done),
            THREAD_UNREAD_ITEMS_BACKFILL
        ],
    )?;
    tx.commit()?;
    Ok(chunk.done)
}
