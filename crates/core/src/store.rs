#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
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
};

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

pub struct Store {
    /// The connection to the database, holding the store's lock when this
    /// process holds one (`connect`).
    pub(crate) conn: StoreConnection,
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
            let hit_page_limit = pages >= crate::log::CHECKPOINT_PAGES;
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

/// Runs a non-blocking `PRAGMA wal_checkpoint(PASSIVE)` with a bounded busy
/// timeout, restoring `DEFAULT_BUSY_TIMEOUT` before returning. Returns `true`
/// when all WAL frames were moved into the main database file.
pub(crate) fn run_passive_checkpoint(conn: &Connection, busy_timeout: Duration) -> Result<bool> {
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
    Ok(busy == 0 && log >= 0 && moved >= 0 && (log == 0 || moved == log))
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

/// The parsed `threads` table, reused until a write on this connection
/// touches the table, a transaction on it rolls back, or another connection
/// commits.
#[derive(Default)]
pub(crate) struct ThreadCache {
    writes: Arc<AtomicU64>,
    cached: RefCell<Option<(u64, i64, Vec<Thread>)>>,
}

impl ThreadCache {
    /// Takes a `StoreConnection`, whose `Drop` clears these hooks.
    pub(crate) fn watch(conn: &mut StoreConnection) -> Result<Self> {
        let cache = Self::default();
        let writes = cache.writes.clone();
        // A bare `DELETE FROM threads` truncates without calling this hook; always delete by id.
        conn.update_hook(Some(
            move |_: rusqlite::hooks::Action, _: &str, table: &str, _: i64| {
                if table == "threads" {
                    writes.fetch_add(1, Ordering::Relaxed);
                }
            },
        ))?;
        let writes = cache.writes.clone();
        conn.rollback_hook(Some(move || {
            writes.fetch_add(1, Ordering::Relaxed);
        }))?;
        Ok(cache)
    }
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
            CREATE TABLE IF NOT EXISTS items(thread_id TEXT REFERENCES threads(id), id TEXT, body TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY(thread_id,id));
            CREATE TABLE IF NOT EXISTS queued_messages(id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')), thread_id TEXT REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS journal(id INTEGER PRIMARY KEY, at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')), thread_id TEXT REFERENCES threads(id), kind TEXT NOT NULL, text TEXT NOT NULL, data TEXT NOT NULL, source TEXT UNIQUE);
            CREATE TABLE IF NOT EXISTS workspaces(id INTEGER PRIMARY KEY, thread_id TEXT REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS artifacts(id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS artifact_revisions(id TEXT REFERENCES artifacts(id), revision INTEGER, body TEXT NOT NULL, PRIMARY KEY(id,revision));
            CREATE TABLE IF NOT EXISTS artifact_shares(id TEXT PRIMARY KEY, host TEXT NOT NULL, thread_id TEXT, provider TEXT NOT NULL, source_key TEXT NOT NULL, target_kind TEXT NOT NULL, target_ref TEXT NOT NULL, canonical_path TEXT, resolution_cwd TEXT, title TEXT NOT NULL, remote_id TEXT, url TEXT NOT NULL DEFAULT '', audience_kind TEXT NOT NULL, audience_label TEXT NOT NULL DEFAULT '', audience_json TEXT NOT NULL DEFAULT '[]', live_sync INTEGER NOT NULL DEFAULT 0, revision INTEGER NOT NULL DEFAULT 0, sha256 TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, revoked_at_ms INTEGER, revoke_generation INTEGER NOT NULL DEFAULT 0, upload_in_flight INTEGER NOT NULL DEFAULT 0, audience_change_in_flight INTEGER NOT NULL DEFAULT 0, updated_at TEXT NOT NULL, upload_uncertain INTEGER NOT NULL DEFAULT 0);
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
            CREATE TABLE IF NOT EXISTS kill_receipts(thread_id TEXT NOT NULL, kill TEXT NOT NULL, at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')), state TEXT NOT NULL DEFAULT 'pending', error TEXT, PRIMARY KEY(thread_id,kill));
            CREATE TABLE IF NOT EXISTS command_receipts(command TEXT PRIMARY KEY, author TEXT NOT NULL, name TEXT NOT NULL, digest TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'accepted', error TEXT, at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')));
            CREATE TABLE IF NOT EXISTS requests(id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS peer_inbox(seq INTEGER PRIMARY KEY AUTOINCREMENT, recipient TEXT NOT NULL REFERENCES threads(id), body TEXT NOT NULL, consumed INTEGER NOT NULL DEFAULT 0);
            -- Phones' push tokens, from before River Pilot stopped sending pushes. A build
            -- from before then recreates them empty.
            DROP TABLE IF EXISTS push_devices;
            DROP TABLE IF EXISTS fcm_devices;
            CREATE TABLE IF NOT EXISTS paired_phones(id TEXT PRIMARY KEY, body TEXT NOT NULL);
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
            CREATE TABLE IF NOT EXISTS replica_gone(thread_id TEXT PRIMARY KEY, generation TEXT NOT NULL, seq INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS replica_inbox(thread_id TEXT PRIMARY KEY, pending INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS peer_outbox(id TEXT PRIMARY KEY, to_host TEXT NOT NULL, body TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')));
            CREATE INDEX IF NOT EXISTS peer_outbox_host ON peer_outbox(to_host,created_at);",
            )?;
            space_retired_positions_conn(&tx)?;
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS threads_host ON threads(json_extract(body,'$.host'));
            CREATE INDEX IF NOT EXISTS threads_position ON threads(json_extract(body,'$.position'));
            CREATE INDEX IF NOT EXISTS requests_thread ON requests(thread_id);
            CREATE INDEX IF NOT EXISTS prs_via ON prs(json_extract(body,'$.via')) WHERE json_extract(body,'$.via') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS prs_open_id ON prs(id ASC) WHERE json_extract(body,'$.state')='OPEN';
            CREATE INDEX IF NOT EXISTS prs_checked_id ON prs(COALESCE(json_extract(body,'$.lastCheckedAt'),'') DESC, id ASC);
            CREATE INDEX IF NOT EXISTS prs_open_checked_id ON prs(COALESCE(json_extract(body,'$.lastCheckedAt'),'') DESC, id ASC) WHERE json_extract(body,'$.state')='OPEN';
            CREATE INDEX IF NOT EXISTS requests_pending_by_thread ON requests(thread_id) WHERE json_extract(body,'$.state')!='completed';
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
            CREATE INDEX IF NOT EXISTS threads_reminder_until ON threads(json_extract(body,'$.reminder.until')) WHERE json_extract(body,'$.reminder.until') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS threads_nudge_due ON threads(json_extract(body,'$.nudge.due')) WHERE json_extract(body,'$.nudge.due') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS threads_deleted ON threads(id) WHERE json_extract(body,'$.deleted')=1;
            CREATE INDEX IF NOT EXISTS threads_unread ON threads(id) WHERE json_extract(body,'$.unread')=1 AND json_extract(body,'$.placement')!='retired';
            CREATE INDEX IF NOT EXISTS threads_flagged ON threads(id) WHERE json_type(body,'$.flags')='array' AND json_array_length(body,'$.flags')>0;
            CREATE TABLE IF NOT EXISTS flagged_deletions(seq INTEGER PRIMARY KEY AUTOINCREMENT, host TEXT NOT NULL, thread_id TEXT NOT NULL, flags TEXT NOT NULL DEFAULT '[]', at INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS flagged_deletions_host_seq ON flagged_deletions(host, seq);
            CREATE TABLE IF NOT EXISTS purged_threads(thread_id TEXT PRIMARY KEY);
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
            Self::daily_schema(&tx)?;
            Self::watch_schema(&tx)?;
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
            replicas: Arc::default(),
            shared_pin_epochs: Arc::default(),
            boot_tail_key: Arc::new(crate::sync::BootTailKey::random()),
            store_id,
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
        let retired: Vec<Thread> = store
            .threads()?
            .into_iter()
            .filter(|thread| store.owns(thread) && thread.placement == Placement::Retired)
            .collect();
        for id in store.closable_ids(&retired)? {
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
        if !self.threads()?.iter().any(|thread| thread.id == id) {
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
        let tx = self.conn.transaction()?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        match version {
            0 => {}
            1 => {
                tx.execute_batch("PRAGMA user_version=2;")?;
                tx.commit()?;
                return Ok(());
            }
            2..=5 => return Ok(()),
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

    fn rebase_retired_from_zero(&self, rows: &[Thread]) -> Result<()> {
        let gap = crate::warps::RETIRED_GAP;
        let tx = self.conn.unchecked_transaction()?;
        let mut stmt =
            tx.prepare("UPDATE threads SET body=json_set(body,'$.position',?2) WHERE id=?1")?;
        for (i, t) in rows.iter().enumerate() {
            stmt.execute(params![t.id, (i as i64).saturating_mul(gap)])?;
        }
        drop(stmt);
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

    pub(crate) fn reload_flagged_threads_cache(&self) -> Result<()> {
        let flagged = self.read_flagged_threads_for_cache()?;
        replace_host_flagged_threads(&self.host, flagged);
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
        Ok(Self {
            threads: ThreadCache::watch(&mut conn)?,
            conn,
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
            replicas: self.replicas.clone(),
            shared_pin_epochs: self.shared_pin_epochs.clone(),
            boot_tail_key: self.boot_tail_key.clone(),
            store_id: 0,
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
        run_passive_checkpoint(&self.conn, busy_timeout)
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
        #[cfg(target_os = "macos")]
        self.conn.pragma_update(None, "fullfsync", true)?;
        if let Err(error) = self.conn.pragma_update(None, "synchronous", "FULL") {
            #[cfg(target_os = "macos")]
            let _ = self.conn.pragma_update(None, "fullfsync", false);
            return Err(error.into());
        }
        let outcome = f(self);
        #[cfg(target_os = "macos")]
        if let Err(error) = self.conn.pragma_update(None, "fullfsync", false) {
            warn!(%error, "could not clear fullfsync after durable commit; retaining fullfsync");
        }
        if let Err(error) = self.conn.pragma_update(None, "synchronous", "NORMAL") {
            warn!(%error, "could not restore synchronous=NORMAL after durable commit; retaining FULL");
        }
        #[cfg(test)]
        if outcome.is_ok()
            && let Some(cp) = &self.conn.checkpointer
        {
            cp.tracker.wal_syncs.fetch_add(1, Ordering::Relaxed);
        }
        if outcome.is_ok() {
            self.flush_pending_share_revokes();
        } else {
            self.clear_pending_share_revokes();
        }
        outcome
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
            let tx = store.conn.transaction()?;
            let flags = row_flags_for_delete(&tx, id)?;
            let was_flagged = !flags.is_empty();
            for table in ["items", "events", "journal", "workspaces"] {
                tx.execute(&format!("DELETE FROM {table} WHERE thread_id=?1"), [id])?;
            }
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
        let mut lineage = vec![self.thread(id)?];
        while let Some(parent) = lineage.last().and_then(|thread| thread.parent.as_deref()) {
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
        let mut threads = self.threads()?;
        threads.retain(|thread| !thread.deleted);
        Ok(threads)
    }

    pub fn threads(&self) -> Result<Vec<Thread>> {
        let writes = self.threads.writes.load(Ordering::Relaxed);
        let version: i64 = self
            .conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))?;
        if let Some((cached_writes, cached_version, threads)) = &*self.threads.cached.borrow()
            && (*cached_writes, *cached_version) == (writes, version)
        {
            return Ok(threads.clone());
        }
        let threads = self
            .conn
            .prepare("SELECT body FROM threads ORDER BY json_extract(body,'$.position'),id")?
            .query_map([], |row| row.get::<_, String>(0))?
            .map(|body| Ok(serde_json::from_str(&body?)?))
            .collect::<Result<Vec<Thread>>>()?;
        *self.threads.cached.borrow_mut() = Some((writes, version, threads.clone()));
        Ok(threads)
    }

    pub fn startup_snapshot(&self) -> Result<Value> {
        let mut watch = Stopwatch::start("startup snapshot");
        let items = rows(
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
        watch.lap("open items");
        let threads = self.views(&self.threads()?)?;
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
        self.thread(id)?;
        let is_latest_page = before.is_none();
        let mut items = match before {
            Some(before) => rows(
                &self.conn,
                "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 AND seq<?2 ORDER BY seq DESC LIMIT 100",
                params![id, before],
            )?,
            None => rows(
                &self.conn,
                "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 ORDER BY seq DESC LIMIT 100",
                [id],
            )?,
        };
        items.reverse();
        for item in &mut items {
            if item["notification"] == true && item["needs"].is_null() {
                item["needs"] = json!(rows(
                    &self.conn,
                    "SELECT coalesce(json_extract(body,'$.declaration'),json_object('kind',coalesce(json_extract(body,'$.declaredKind'),'decision'),'url',json_extract(body,'$.url'),'title',json_extract(body,'$.title'))) FROM human_decisions WHERE thread_id=?1 AND json_extract(body,'$.itemId')=?2 ORDER BY rowid",
                    params![id, item["id"].as_str()],
                )?);
            }
        }
        let before = if let Some(seq) = items.first().and_then(|item| item["seq"].as_i64()) {
            self.conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM items WHERE thread_id=?1 AND seq<?2)",
                    params![id, seq],
                    |row| row.get::<_, bool>(0),
                )?
                .then_some(seq)
        } else {
            None
        };
        let unread = if is_latest_page {
            self.pending_answers(id)?
        } else {
            Vec::new()
        };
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
        let related = rows(
            &self.conn,
            "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 AND id IN (SELECT value FROM json_each(?2)) AND json_extract(body,'$.kind')='question'",
            params![id, serde_json::to_string(&references)?],
        )?;
        let mut page = json!({"threadId":id,"items":items,"related":related,"before":before});
        if is_latest_page && before.is_some() {
            let latest_reply_id: Option<String> = self.conn.query_row(
                "SELECT id FROM items WHERE thread_id=?1 AND (json_extract(body,'$.reply')=1 OR json_extract(body,'$.notification')=1) ORDER BY seq DESC LIMIT 1",
                [id],
                |row| row.get(0),
            ).optional()?;
            page["latestReplyId"] = json!(latest_reply_id);
        }
        Ok(page)
    }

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
        let item_changed: Vec<String> = if use_materialized {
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
        let mut gone = None;
        if let Some((generation, after)) = gone_after
            && confirm.len() <= GONE
            && crate::log::holds(&self.conn, generation, *after, through)?
            && through - after <= GONE_BEHIND
        {
            let deleted = rows(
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
            gone = (deleted.len() <= GONE).then_some(deleted);
        }
        if changed && gone.is_none() {
            return Ok(json!({"threadId": id, "rebase": true}));
        }
        let changed_after = gone_after
            .filter(|_| changed)
            .map_or(i64::MAX, |(_, after)| *after);
        let items = rows(
            &self.conn,
            "WITH wanted(id) AS (
                SELECT id FROM items INDEXED BY items_thread_seq WHERE thread_id=?1 AND seq>?2
                UNION SELECT value FROM json_each(?3)
                UNION SELECT json_extract(key,'$[1]') FROM log INDEXED BY log_thread WHERE thread_id=?1 AND seq>?4 AND tbl='items')
            SELECT json_set(items.body,'$.seq',items.seq) FROM wanted CROSS JOIN items ON items.thread_id=?1 AND items.id=wanted.id
                ORDER BY items.seq",
            params![id, after_seq, serde_json::to_string(refresh)?, changed_after],
        )?;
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
                answer["ids"] = json!(rows(
                    &self.conn,
                    "SELECT json_quote(id) FROM items WHERE thread_id=?1",
                    [id],
                )?);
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
        let (mut items, mut bytes, mut more) = (Vec::new(), 0, false);
        let mut statement = self.conn.prepare(
            "SELECT json_set(body,'$.seq',seq) FROM items INDEXED BY items_thread_seq WHERE thread_id=?1 AND seq>?2 ORDER BY seq",
        )?;
        let mut found = statement.query(params![id, after_seq])?;
        while let Some(row) = found.next()? {
            let item: String = row.get(0)?;
            if !items.is_empty() && bytes + item.len() > limit {
                more = true;
                break;
            }
            bytes += item.len();
            items.push(serde_json::from_str::<Value>(&item)?);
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
        self.conn
            .query_row(
                "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
                params![id, item],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|body| serde_json::from_str(&body).context("decoding transcript item"))
            .transpose()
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
            request_id: None,
            retire_on_idle: false,
            sleep: None,
            reminder: None,
            style: crate::style::ThreadStyle::default(),
            publication: None,
            published: None,
            delegate: false,
            flags: std::collections::BTreeSet::new(),
            allowed: Vec::new(),
            persistent: None,
            nudge: None,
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
            deleted: false,
        })
    }

    pub fn create(&mut self, id: &str, title: &str, workspace: Workspace) -> Result<Thread> {
        self.create_in(id, title, workspace, None)
    }

    /// Creates a thread, in `warp` after its last active thread when given,
    /// else after every thread. The thread, its warp and its position commit
    /// together, so no reader sees it outside its warp.
    pub fn create_in(
        &mut self,
        id: &str,
        title: &str,
        workspace: Workspace,
        warp: Option<&str>,
    ) -> Result<Thread> {
        self.create_in_with_flags(
            id,
            title,
            workspace,
            warp,
            std::collections::BTreeSet::new(),
        )
    }

    pub fn create_in_with_flags(
        &mut self,
        id: &str,
        title: &str,
        workspace: Workspace,
        warp: Option<&str>,
        flags: std::collections::BTreeSet<String>,
    ) -> Result<Thread> {
        self.create_marked(id, title, workspace, warp, flags, None)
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

    /// `create_in`, with one more journal entry written in its transaction.
    fn create_marked(
        &mut self,
        id: &str,
        title: &str,
        mut workspace: Workspace,
        warp: Option<&str>,
        flags: std::collections::BTreeSet<String>,
        marker: Option<(&str, &str, Value)>,
    ) -> Result<Thread> {
        crate::worktree_cleanup::admit(&workspace.cwd)?;
        let mut thread = self.new_thread(id, title, &workspace)?;
        thread.flags = flags;
        if let Some(warp) = warp {
            self.warp(warp)?;
            thread.warp = Some(warp.to_owned());
        }
        if workspace.observed_at.is_empty() {
            workspace.observed_at = self.now()?;
        }
        let tx = self.conn.write_transaction()?;
        if let Some(warp) = warp {
            thread.position = tx.query_row(
                "SELECT coalesce((SELECT max(json_extract(body,'$.position')) FROM threads WHERE json_extract(body,'$.placement')='active' AND json_extract(body,'$.warp')=?1)+1,?2)",
                params![warp, thread.position],
                |row| row.get(0),
            )?;
            tx.execute(
                "UPDATE threads SET body=json_set(body,'$.position',json_extract(body,'$.position')+1) WHERE json_extract(body,'$.placement')='active' AND json_extract(body,'$.position')>=?1",
                [thread.position],
            )?;
        }
        tx.execute(
            "INSERT INTO threads VALUES(?1,?2)",
            params![id, serde_json::to_string(&thread)?],
        )?;
        sync_flag_schema_version_for_change(&tx, false, !thread.flags.is_empty())?;
        tx.execute(
            "INSERT INTO workspaces(thread_id,body) VALUES(?1,?2)",
            params![id, serde_json::to_string(&workspace)?],
        )?;
        tx.execute(
            "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'created',?2,?3)",
            params![id, title, serde_json::to_string(&workspace)?],
        )?;
        if let Some((kind, text, data)) = marker {
            tx.execute(
                "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,?2,?3,?4)",
                params![id, kind, text, data.to_string()],
            )?;
        }
        tx.commit()?;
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
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(self)));
        let rollback = |this: &mut Self| {
            this.threads.writes.fetch_add(1, Ordering::Relaxed);
            this.watch_outbox.truncate(queued);
            if let Some(outbox) = &mut this.settled_outbox {
                outbox.truncate(settled);
            }
            this.pending_share_revokes
                .borrow_mut()
                .truncate(share_revokes_len);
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
        thread.draft.clear();
        thread.document.clear();
        thread.scratchpad.clear();
        let body = serde_json::to_string(&thread)?;
        let flagged = !thread.flags.is_empty();
        let has_shares =
            crate::artifact_shares::thread_has_active_or_in_flight_shares_conn(&self.conn, id)?;
        let mark_tx = |store: &mut Self| -> Result<usize> {
            atomically_conn(&store.conn, "mark_deleted", |conn| {
                conn.execute("UPDATE threads SET body=?2 WHERE id=?1", params![id, body])?;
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

    /// Deletes retired thread `id` for good: checks, in one savepoint with
    /// the write, that it is retired, owned here, idle, not published or
    /// shared, not being set up or copied, and has no live subthread, then
    /// marks it deleted. Its other
    /// rows are left for `crate::purge`.
    pub fn delete_thread(&mut self, id: &str) -> Result<Thread> {
        // Commit under `PRAGMA synchronous = FULL` (+ macOS `fullfsync = ON`)
        // so SQLite flushes `-wal` before updating `-shm` visibility; no
        // independent replication reader (`sync::replica`) can observe and
        // broadcast a permanent tombstone before the deletion is durable.
        self.with_durable_commit(|store| {
            store.atomically("delete_thread", |store| {
                let thread = store.thread(id)?;
                store.writable(id)?;
                if thread.placement != Placement::Retired {
                    bail!("Retire thread {id} before deleting it");
                }
                store.require_lease(&thread)?;
                if thread.status.busy() || thread.active_turn {
                    bail!("Thread {id} is running; stop it and retire it before deleting it");
                }
                if thread.publication.is_some() {
                    bail!("Thread {id} is published; unpublish it before deleting it");
                }
                // A thread worktree cleanup left dormant runs nothing.
                if (thread.setup.is_some()
                    && crate::worktree_cleanup::dormant_note(&thread).is_none())
                    || crate::fork::copying(&thread)
                {
                    bail!("Thread {id} is still being set up; wait for it to finish before deleting it");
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
                store.mark_deleted(id)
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
    /// returns it to text instructions. `previous` and `previous_file` must
    /// match the saved text and file.
    pub fn update_instructions(
        &mut self,
        id: &str,
        previous: &str,
        previous_file: Option<&str>,
        instructions: Option<&str>,
        file: Option<&str>,
    ) -> Result<Thread> {
        let thread = self.thread(id)?;
        if thread.instructions != previous
            || thread.instructions_file.as_deref() != previous_file.filter(|file| !file.is_empty())
        {
            bail!(
                "Thread instructions changed. Read the saved instructions and retry without overwriting the newer changes"
            );
        }
        let mut patch = json!({"id": id});
        match file.map(str::trim) {
            Some("") => patch["instructionsFile"] = Value::Null,
            Some(file) => {
                patch["instructions"] = json!(crate::instructions::read(&thread, file)?);
                patch["instructionsFile"] = json!(file);
            }
            None => {
                if let Some(file) = &thread.instructions_file {
                    bail!(
                        "This thread's instructions come from the file {file}. Edit that file, or pass file: \"\" to return to text instructions"
                    );
                }
                if instructions.is_none() {
                    bail!("instructions must be a string");
                }
            }
        }
        if let Some(instructions) = instructions.filter(|_| file.is_none_or(str::is_empty)) {
            patch["instructions"] = json!(instructions);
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
        thread.instructions = text.to_owned();
        self.save_thread(&thread)?;
        Ok(Some(thread))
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
                "placement",
                "hold",
                "draft",
                "document",
                "scroll",
                "scrollAnchor",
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
        if thread.title.trim().is_empty() {
            bail!("Thread title must not be empty");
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
            thread.allowed.clear();
        }
        if thread.placement == Placement::Retired
            && old.status.busy()
            && (old.status != Status::Delegating || !self.retirement_settles(id)?)
        {
            bail!("Stop the active turn before retiring this thread");
        }
        if thread.placement == Placement::Retired && old.status == Status::Delegating {
            thread.status = Status::Idle;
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
        if thread.placement != old.placement {
            if thread.placement == Placement::Retired {
                thread.last_used_at = self.now()?;
            }
            let step = if thread.placement == Placement::Retired {
                crate::warps::RETIRED_GAP
            } else {
                1
            };
            let children_count = family.len();
            thread.position = {
                let all_retired: Vec<_> = self
                    .threads()?
                    .into_iter()
                    .filter(|t| t.id != id && t.placement == Placement::Retired)
                    .collect();
                let max_retired = all_retired.iter().map(|t| t.position).max();
                if thread.placement == Placement::Retired {
                    match max_retired {
                        None => 0,
                        Some(last) => {
                            let needed = (children_count as i64 + 2)
                                .saturating_mul(crate::warps::RETIRED_GAP);
                            if last > i64::MAX - needed {
                                self.rebase_retired_from_zero(&all_retired)?;
                                (all_retired.len() as i64).saturating_mul(crate::warps::RETIRED_GAP)
                            } else {
                                last.saturating_add(step)
                            }
                        }
                    }
                } else {
                    self.threads()?
                        .iter()
                        .filter(|t| t.id != id && t.placement == thread.placement)
                        .map(|t| t.position)
                        .max()
                        .map_or(0, |last| last.saturating_add(step))
                }
            };
        }
        let mut children = self
            .threads()?
            .into_iter()
            .filter(|child| child.id != id && family.contains(&child.id))
            .collect::<Vec<_>>();
        for (index, child) in children.iter_mut().enumerate() {
            if child.placement != Placement::Retired || thread.placement == Placement::Retired {
                crate::delegation::keeps_pin(child, thread.placement, child.warp.as_deref())?;
                if child.placement != Placement::Retired && thread.placement == Placement::Retired {
                    child.last_used_at = thread.last_used_at.clone();
                }
                child.placement = thread.placement;
                if child.placement == Placement::Retired {
                    child.sleep = None;
                    child.nudge = None;
                }
                child.position = if thread.placement == Placement::Retired {
                    let offset = (index as i64 + 1)
                        .checked_mul(crate::warps::RETIRED_GAP)
                        .and_then(|o| thread.position.checked_add(o));
                    match offset {
                        Some(pos) if pos < i64::MAX - crate::warps::RETIRED_GAP => pos,
                        _ => {
                            self.rebase_retired_from_zero(
                                &self
                                    .threads()?
                                    .into_iter()
                                    .filter(|t| t.placement == Placement::Retired && t.id != id)
                                    .collect::<Vec<_>>(),
                            )?;
                            let new_base = self
                                .threads()?
                                .iter()
                                .filter(|t| {
                                    t.placement == Placement::Retired
                                        && t.id != id
                                        && !family.contains(&t.id)
                                })
                                .map(|t| t.position)
                                .max()
                                .map_or(0, |m| m + crate::warps::RETIRED_GAP);
                            thread.position = new_base;
                            new_base + (index as i64 + 1) * crate::warps::RETIRED_GAP
                        }
                    }
                } else {
                    thread.position.saturating_add(index as i64 + 1)
                };
            }
        }
        if self.owns(&old) {
            thread.rev = old.rev + 1;
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE threads SET body=?2 WHERE id=?1",
            params![id, serde_json::to_string(&thread)?],
        )?;
        for child in &children {
            tx.execute(
                "UPDATE threads SET body=?2 WHERE id=?1",
                params![child.id, serde_json::to_string(&child)?],
            )?;
        }
        for key in ["title", "hold", "model", "instructions", "instructionsFile"] {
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
        sync_flag_schema_version_for_change(&tx, !old.flags.is_empty(), !thread.flags.is_empty())?;
        tx.commit()?;
        record_flagged_thread(&self.host, &thread.id, &thread.flags);
        if thread.placement == Placement::Retired && old.placement != Placement::Retired {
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
    /// placement, warp, workspace binding, and the watch digests announcing
    /// them are bookkeeping, not saved content.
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

    /// Deletes a closable thread. Returns `None` when it holds saved content,
    /// else the watchers whose undelivered digests about it were dropped.
    pub fn delete_empty_thread(&mut self, id: &str) -> Result<Option<Vec<String>>> {
        if !self.closable(&self.thread(id)?)? {
            return Ok(None);
        }
        self.delete_closable(id).map(Some)
    }

    fn delete_closable(&mut self, id: &str) -> Result<Vec<String>> {
        let has_shares =
            crate::artifact_shares::thread_has_active_or_in_flight_shares_conn(&self.conn, id)?;
        let close_tx = |store: &mut Self| -> Result<(Vec<String>, usize)> {
            let tx = store.conn.transaction()?;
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
            .map_or(0, |last| last + 1))
    }

    /// Moves a thread to `position` among the other threads of its placement
    /// and into `warp` (or out of any warp). The order is this hub's own. A
    /// replica's warp is its owner's to check, and its warp row may arrive
    /// after the move. Returns the moved thread and every row the move
    /// changed.
    pub fn reorder(
        &mut self,
        id: &str,
        position: usize,
        warp: Option<&str>,
    ) -> Result<Vec<Thread>> {
        let thread = self.thread(id)?;
        if thread.deleted {
            bail!("Thread {id} was deleted; it cannot be moved");
        }
        // A shared daemon's warp holds only that host's threads, and its
        // threads join no other warp.
        if let Some(warp) = warp {
            if self.owns(&thread) {
                if self.warp(warp)?.shared_host.is_some() {
                    bail!("Cannot assign a personal thread to a warp owned by a shared host");
                }
            } else if let Ok(target) = self.warp(warp) {
                match target.shared_host.as_deref() {
                    Some(owner) if owner != thread.host => {
                        bail!("Cannot assign a thread to a warp owned by a different shared host")
                    }
                    None if self.remembered_shared(&thread.host)? => {
                        bail!("Cannot assign a thread on a shared host to a personal warp")
                    }
                    _ => {}
                }
            }
        }
        if thread.parent.is_some() {
            bail!("Make this delegated thread independent before moving it");
        }
        let mut all = self.threads()?;
        let before: HashMap<String, String> = all
            .iter()
            .map(|thread| Ok((thread.id.clone(), serde_json::to_string(thread)?)))
            .collect::<Result<_>>()?;
        let family = self.family(id)?;
        for member in &mut all {
            if family.contains(&member.id) {
                member.warp = warp.map(str::to_owned);
            }
        }
        // Deleted threads hold no place: `position` counts among the threads
        // the sidebar shows, and their rows are left as they are.
        let mut list: Vec<_> = all
            .iter()
            .filter(|t| t.placement == thread.placement && !t.deleted && !family.contains(&t.id))
            .cloned()
            .collect();
        let moved = all
            .iter()
            .filter(|t| t.placement != thread.placement && family.contains(&t.id))
            .cloned()
            .collect();
        let members = all
            .into_iter()
            .filter(|t| t.placement == thread.placement && family.contains(&t.id));
        list.splice(position.min(list.len())..position.min(list.len()), members);
        let vacated_warp = thread
            .warp
            .as_deref()
            .filter(|source| Some(*source) != warp);
        self.write_order(list, moved, vacated_warp)?;
        if warp.is_some() && thread.warp.as_deref() != warp {
            self.watch_outbox
                .push((id.to_owned(), crate::delegation::Settled::Joined));
        }
        let mut changed = Vec::new();
        for thread in self.threads()? {
            let body = serde_json::to_string(&thread)?;
            if thread.id == id || before.get(&thread.id) != Some(&body) {
                changed.push(thread);
            }
        }
        Ok(changed)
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
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE threads SET body=?2 WHERE id=?1",
            params![id, serde_json::to_string(&thread)?],
        )?;
        if changed {
            tx.execute(
                "INSERT INTO workspaces(thread_id,body) VALUES(?1,?2)",
                params![id, serde_json::to_string(&workspace)?],
            )?;
            tx.execute(
                "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'workspace',?2,?3)",
                params![id, workspace.cwd, serde_json::to_string(&workspace)?],
            )?;
        } else {
            tx.execute("UPDATE workspaces SET body=?2 WHERE id=(SELECT MAX(id) FROM workspaces WHERE thread_id=?1)",params![id,serde_json::to_string(&workspace)?])?;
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
                    && event["status"] == "idle"
                    && before
                        .persistent
                        .as_ref()
                        .is_some_and(|persistent| persistent.failures == 0)
                {
                    let active = self.requests(id, RequestState::Active)?;
                    quiet_tick = self.quiet_tick_turn(id, &active)?;
                }
                if sleeping {
                    self.complete(id, completion, Some("sleeping"), callers)?;
                } else if self.holds_requests(&before, &signals) {
                    self.complete(id, completion, held.as_deref(), callers)?;
                } else {
                    if let Some(task) = held.as_deref().filter(|_| self.nudge_after_secs > 0) {
                        self.post_open_task_blockers(&before, task)?;
                    }
                    self.complete(id, completion, None, callers)?;
                }
                open_task = self.open_task(id, &signals)?;
            }
        }
        let mut thread = self.thread(id)?;
        let stored = serde_json::to_string(&thread)?;
        if completion.is_some() {
            thread.raise_unread();
        }
        if event["kind"] == "retry" {
            thread.retry = serde_json::from_value(event["retry"].clone())?;
        }
        if event["kind"] == "compacting" {
            thread.compacting = serde_json::from_value(event["compacting"].clone())?;
        }
        if event["kind"] == "tools" {
            thread.running_tools = serde_json::from_value(event["running"].clone())?;
            thread.waiting_on_tools = event["waiting"].as_bool().unwrap_or(false);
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
        if report_delivered
            && thread.status == Status::Idle
            && !thread.queue_paused
            && !thread.delegated()
            && self.retirement_ready(&thread)?
        {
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
        {
            let current = conn.execute(
                "UPDATE requests SET body=json_set(body,'$.completionReplyId',?4) WHERE id=?1 AND thread_id=?2 AND json_extract(body,'$.state')='active' AND json_extract(body,'$.inputId')=?3",
                params![thread.request_id, id, input_id, item_id],
            )?;
            if current == 1 && event["human"] == true {
                conn.execute(
                    "UPDATE items SET body=json_set(body,'$.reply',json('true'),'$.display','reply') WHERE thread_id=?1 AND id=?2",
                    params![id, item_id],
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
            if conn.execute("UPDATE requests SET body=json_set(body,'$.state','active','$.startedSeq',?3) WHERE id=?1 AND thread_id=?2", params![message_id,id,seq])? > 0 {
                thread.request_id = Some(message_id.to_owned());
            }
            conn.execute(
                "UPDATE requests SET body=json_remove(json_set(body,'$.inputId',?3),'$.notificationId','$.completionReplyId') WHERE id=?1 AND thread_id=?2",
                params![thread.request_id, id, message_id],
            )?;
            thread.peer_only = false;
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
                let message = serde_json::from_str(&queued)?;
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
            conn.execute("INSERT INTO items VALUES(?1,?2,?3,?4) ON CONFLICT(thread_id,id) DO UPDATE SET body=json_patch(json_set(excluded.body,'$.at',coalesce(json_extract(items.body,'$.at'),json_extract(excluded.body,'$.at')),'$.doneAt',coalesce(json_extract(items.body,'$.doneAt'),json_extract(excluded.body,'$.doneAt'))),json_object('completedSeq',coalesce(json_extract(items.body,'$.completedSeq'),json_extract(excluded.body,'$.completedSeq'))))",params![id,item_id,item.to_string(),seq])?;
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
        thread.setup = setup;
        thread.worktree_removed = None;
        self.conn.execute(
            "UPDATE threads SET body=?2 WHERE id=?1",
            params![id, serde_json::to_string(&thread)?],
        )?;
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

pub(crate) fn replace_host_flagged_threads(
    host: &str,
    entries: Vec<(String, std::collections::BTreeSet<String>)>,
) {
    let mut map = FLAGGED_THREADS.write();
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
    let flags_json = serde_json::to_string(flags)?;
    let now = chrono::Utc::now().timestamp();
    conn.execute(
        "INSERT INTO flagged_deletions(host, thread_id, flags, at) VALUES(?1, ?2, ?3, ?4)",
        rusqlite::params![host, thread_id, flags_json, now],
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

pub(crate) fn clear_flagged_thread(host: &str, thread_id: &str) {
    FLAGGED_THREADS
        .write()
        .remove(&(host.to_owned(), thread_id.to_owned()));
}

pub(crate) fn host_has_flagged_threads(host: &str) -> bool {
    FLAGGED_THREADS
        .read()
        .keys()
        .any(|(entry_host, _)| entry_host == host)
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
        .max(crate::artifact_shares::fence(conn)?);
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

/// Fast-path schema version maintenance for a single thread write/delete:
/// avoids any table or index scan when a thread neither had nor gains flags,
/// bumps directly to 3 when a flagged thread is written, and queries the
/// `threads_flagged` partial index only when a previously flagged thread drops
/// its flags or is deleted/purged.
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
    let rows: Vec<(String, i64)> = conn
        .prepare(
            "SELECT id, json_extract(body,'$.position') FROM threads \
             WHERE json_extract(body,'$.placement')='retired' \
             ORDER BY json_extract(body,'$.position'), id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let needs_spacing = rows
        .windows(2)
        .any(|pair| pair[1].1.saturating_sub(pair[0].1) < 2);
    let max_safe = i64::MAX - (rows.len() as i64 + 2).saturating_mul(gap);
    let rebase = rows.iter().any(|(_, p)| *p > max_safe);
    if !needs_spacing && !rebase {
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
    } else {
        let mut prev = rows[0].1;
        for (id, old_pos) in rows.iter().skip(1) {
            if old_pos.saturating_sub(prev) < 2 {
                let new_pos = prev.saturating_add(gap);
                updates.push((id, new_pos));
                prev = new_pos;
            } else {
                prev = *old_pos;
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

/// Of `closable_ids`' candidates, those no row makes used: no transcript or
/// history, no record, no request or message to or from them, no child.
/// Every table it reads is in `CLOSABLE_TABLES`, and a test keeps the two
/// equal.
pub(crate) const CLOSABLE_QUERY: &str = "WITH c(id) AS (SELECT value FROM json_each(?1))
            SELECT json_quote(id) FROM c
            WHERE NOT EXISTS(SELECT 1 FROM items WHERE thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM events INDEXED BY events_kind_thread WHERE json_extract(body,'$.kind') IN ('modelItem','compaction','edit','command') AND thread_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM journal WHERE thread_id=c.id AND kind NOT IN ('created','settings','workspace','warp'))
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
