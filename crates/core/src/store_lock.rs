use std::{
    cell::RefCell,
    collections::BTreeMap,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    panic::Location,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use parking_lot::{Condvar, Mutex, MutexGuard};
use tracing::{debug, warn};

use crate::{app::Core, store::Store};

const SLOW: Duration = Duration::from_millis(100);
const BUCKETS: usize = 160;

/// The daemon's one write connection, behind a mutex that records how long
/// each call site waits for it and holds it.
pub struct StoreLock {
    store: Mutex<Store>,
    commits: Arc<AtomicU64>,
    sites: Mutex<BTreeMap<&'static Location<'static>, Site>>,
}

/// Read-only connections for large reads. `lock` takes whichever frees
/// first, waiting on a condvar instead of busy-sleeping when all are busy.
pub struct Readers {
    connections: Vec<StoreLock>,
    wait: Mutex<()>,
    freed: Condvar,
}

thread_local! {
    /// Each `Readers` pool this thread currently holds a connection from,
    /// paired with the call site that took it. Locking the same pool again on
    /// one thread deadlocks once `count` threads do it concurrently.
    static HELD_READERS: RefCell<Vec<(usize, &'static Location<'static>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Locking a `Readers` pool at `inner` while this thread already holds one of
/// its connections from `outer`: a panic when `panic`, else a warning once per
/// pair of call sites. Returns whether it warned.
pub(crate) fn nested_reader_lock(
    outer: &'static Location<'static>,
    inner: &'static Location<'static>,
    panic: bool,
) -> bool {
    if panic {
        panic!(
            "reader pool locked again at {inner} while this thread already holds a reader from {outer}; concurrent nested reader locks deadlock the pool"
        );
    }
    type Sites = (&'static Location<'static>, &'static Location<'static>);
    static WARNED: Mutex<Vec<Sites>> = Mutex::new(Vec::new());
    let mut warned = WARNED.lock();
    if warned.contains(&(outer, inner)) {
        return false;
    }
    warned.push((outer, inner));
    warn!(
        %outer,
        %inner,
        "reader pool locked while this thread already holds a reader connection; concurrent nested reader locks deadlock the pool"
    );
    true
}

impl Readers {
    pub fn open(store: &Store, count: usize) -> Result<Self> {
        Ok(Self {
            connections: (0..count)
                .map(|_| StoreLock::new(store.archive_reader()?))
                .collect::<Result<_>>()?,
            wait: Mutex::new(()),
            freed: Condvar::new(),
        })
    }

    #[track_caller]
    pub fn lock(&self) -> StoreGuard<'_> {
        let site = Location::caller();
        let key = std::ptr::from_ref(self) as usize;
        let held = HELD_READERS
            .try_with(|entries| {
                entries
                    .borrow()
                    .iter()
                    .rev()
                    .find(|(id, _)| *id == key)
                    .map(|(_, outer)| *outer)
            })
            .ok()
            .flatten();
        if let Some(outer) = held {
            nested_reader_lock(outer, site, cfg!(any(test, debug_assertions)));
        }
        let asked = Instant::now();
        for connection in &self.connections {
            if let Some(guard) = connection.store.try_lock() {
                return connection.guard_with_notify(guard, site, asked, Some(self));
            }
        }
        let mut waiting = self.wait.lock();
        loop {
            for connection in &self.connections {
                if let Some(guard) = connection.store.try_lock() {
                    drop(waiting);
                    return connection.guard_with_notify(guard, site, asked, Some(self));
                }
            }
            self.freed.wait(&mut waiting);
        }
    }

    /// Runs `each` on every connection, for a test that hooks them all.
    #[cfg(test)]
    pub fn each(&self, mut each: impl FnMut(&mut Store) -> Result<()>) -> Result<()> {
        for connection in &self.connections {
            each(&mut connection.store.lock())?;
        }
        Ok(())
    }

    /// Every call site's times across all connections.
    pub fn sites(&self) -> BTreeMap<String, Site> {
        let mut sites = BTreeMap::<String, Site>::new();
        for connection in &self.connections {
            for (site, stats) in connection.sites() {
                sites.entry(site).or_default().merge(&stats);
            }
        }
        sites
    }

    pub fn reset(&self) {
        for connection in &self.connections {
            connection.reset();
        }
    }
}

struct ReaderNotify<'a> {
    readers: &'a Readers,
    site: &'static Location<'static>,
    /// The `HELD_READERS` mark is this thread's: the guard stays on it.
    _thread: PhantomData<*const ()>,
}

impl<'a> ReaderNotify<'a> {
    fn new(readers: &'a Readers, site: &'static Location<'static>) -> Self {
        let key = std::ptr::from_ref(readers) as usize;
        let _ = HELD_READERS.try_with(|entries| entries.borrow_mut().push((key, site)));
        Self {
            readers,
            site,
            _thread: PhantomData,
        }
    }
}

impl Drop for ReaderNotify<'_> {
    fn drop(&mut self) {
        let key = std::ptr::from_ref(self.readers) as usize;
        let _ = HELD_READERS.try_with(|entries| {
            let mut entries = entries.borrow_mut();
            if let Some(at) = entries
                .iter()
                .rposition(|&(id, site)| id == key && site == self.site)
            {
                entries.remove(at);
            }
        });
        let _guard = self.readers.wait.lock();
        self.readers.freed.notify_one();
    }
}

#[cfg(debug_assertions)]
std::thread_local! {
    static STORE_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Returns `true` when the current thread currently holds a `StoreLock` or
/// `Readers` guard. Used by debug lock-order assertions (`crate::artifact_shares`).
#[cfg(debug_assertions)]
pub(crate) fn store_lock_held() -> bool {
    STORE_LOCK_DEPTH.with(|depth| depth.get() > 0)
}

#[cfg(debug_assertions)]
struct StoreLockDepthGuard;

#[cfg(debug_assertions)]
impl StoreLockDepthGuard {
    fn enter() -> Self {
        debug_assert!(
            !crate::artifact_shares::shares_lock_held(),
            "Lock order violation: acquiring Store/Reader lock while holding a Shares mutex"
        );
        STORE_LOCK_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

#[cfg(debug_assertions)]
impl Drop for StoreLockDepthGuard {
    fn drop(&mut self) {
        STORE_LOCK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

pub struct StoreGuard<'a> {
    guard: MutexGuard<'a, Store>,
    /// No program starts while the store is locked: a hung one would hold
    /// every other user of it, the daemon's stop included.
    _spawns: river_pilot_harness::environment::SpawnsForbidden,
    #[cfg(debug_assertions)]
    _depth: StoreLockDepthGuard,
    lock: &'a StoreLock,
    site: &'static Location<'static>,
    waited: Duration,
    locked: Instant,
    committed: u64,
    /// Dropped AFTER `guard` releases the reader connection's mutex so a
    /// waiting reader wakes immediately with no lost-wakeup race.
    _notify: Option<ReaderNotify<'a>>,
}

/// Wait and hold times for one `lock()` call site, in microsecond buckets
/// four to an octave.
#[derive(Clone, Debug, Default)]
pub struct Site {
    pub count: u64,
    pub commits: u64,
    pub wait: Histogram,
    pub hold: Histogram,
}

#[derive(Clone, Debug)]
pub struct Histogram {
    pub buckets: [u64; BUCKETS],
    pub total: Duration,
    pub max: Duration,
}

impl Default for Histogram {
    fn default() -> Self {
        Self {
            buckets: [0; BUCKETS],
            total: Duration::ZERO,
            max: Duration::ZERO,
        }
    }
}

impl StoreLock {
    pub fn new(mut store: Store) -> Result<Self> {
        let commits = Arc::new(AtomicU64::new(0));
        let counter = commits.clone();
        store
            .conn
            .commit_hook(Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }))
            .context("Counting store commits")?;
        Ok(Self {
            store: Mutex::new(store),
            commits,
            sites: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn into_inner(self) -> Store {
        self.store.into_inner()
    }

    #[track_caller]
    pub fn lock(&self) -> StoreGuard<'_> {
        let asked = Instant::now();
        self.guard(self.store.lock(), Location::caller(), asked)
    }

    fn guard<'a>(
        &'a self,
        guard: MutexGuard<'a, Store>,
        site: &'static Location<'static>,
        asked: Instant,
    ) -> StoreGuard<'a> {
        self.guard_with_notify(guard, site, asked, None)
    }

    fn guard_with_notify<'a>(
        &'a self,
        guard: MutexGuard<'a, Store>,
        site: &'static Location<'static>,
        asked: Instant,
        readers: Option<&'a Readers>,
    ) -> StoreGuard<'a> {
        let locked = Instant::now();
        StoreGuard {
            guard,
            _spawns: river_pilot_harness::environment::forbid_spawns(site),
            #[cfg(debug_assertions)]
            _depth: StoreLockDepthGuard::enter(),
            lock: self,
            site,
            waited: locked - asked,
            locked,
            committed: self.commits.load(Ordering::Relaxed),
            _notify: readers.map(|readers| ReaderNotify::new(readers, site)),
        }
    }

    #[track_caller]
    pub fn try_lock(&self) -> Option<StoreGuard<'_>> {
        let asked = Instant::now();
        let guard = self.store.try_lock()?;
        Some(self.guard(guard, Location::caller(), asked))
    }

    /// Tries to acquire the store lock within `timeout`, returning `None` if a
    /// detached thread is still holding it past the bound (used during final
    /// shutdown checkpointing so daemon exit cannot hang indefinitely).
    #[track_caller]
    pub fn try_lock_for(&self, timeout: Duration) -> Option<StoreGuard<'_>> {
        let asked = Instant::now();
        let guard = self.store.try_lock_for(timeout)?;
        Some(self.guard(guard, Location::caller(), asked))
    }

    /// Runs `work` under the lock, then hands the lock to the longest
    /// waiter before this thread can take it again.
    #[track_caller]
    pub fn lock_fair<T>(&self, work: impl FnOnce(&mut Store) -> T) -> T {
        let site = Location::caller();
        let asked = Instant::now();
        let mut store = self.store.lock();
        let locked = Instant::now();
        let committed = self.commits.load(Ordering::Relaxed);
        let spawns = river_pilot_harness::environment::forbid_spawns(site);
        #[cfg(debug_assertions)]
        let depth = StoreLockDepthGuard::enter();
        let result = work(&mut store);
        #[cfg(debug_assertions)]
        drop(depth);
        drop(spawns);
        let held = locked.elapsed();
        MutexGuard::unlock_fair(store);
        self.record(site, locked - asked, held, committed);
        result
    }

    fn record(
        &self,
        site: &'static Location<'static>,
        waited: Duration,
        held: Duration,
        committed: u64,
    ) {
        let commits = self.commits.load(Ordering::Relaxed) - committed;
        if held >= SLOW || waited >= SLOW {
            warn!(
                %site,
                wait_ms = waited.as_millis(),
                hold_ms = held.as_millis(),
                commits,
                "store lock was slow"
            );
        } else if held >= Duration::from_millis(5) || waited >= Duration::from_millis(5) {
            debug!(
                %site,
                wait_ms = waited.as_millis(),
                hold_ms = held.as_millis(),
                "store lock"
            );
        }
        let mut sites = self.sites.lock();
        let entry = sites.entry(site).or_default();
        entry.count += 1;
        entry.commits += commits;
        entry.wait.record(waited);
        entry.hold.record(held);
    }

    /// Every call site's wait and hold times since this lock was made or
    /// last `reset`.
    pub fn sites(&self) -> BTreeMap<String, Site> {
        self.sites
            .lock()
            .iter()
            .map(|(site, stats)| (site.to_string(), stats.clone()))
            .collect()
    }

    pub fn reset(&self) {
        self.sites.lock().clear();
    }
}

/// A mutex that warns, as `StoreLock` does, when a call site waits for it
/// or holds it for `SLOW` or longer, naming that site.
#[derive(Default)]
pub struct TimedMutex<T> {
    mutex: Mutex<T>,
    /// Whether no program may start while it is held: a store's.
    forbids_spawns: bool,
}

pub struct TimedGuard<'a, T> {
    guard: MutexGuard<'a, T>,
    _spawns: Option<river_pilot_harness::environment::SpawnsForbidden>,
    site: &'static Location<'static>,
    waited: Duration,
    locked: Instant,
}

impl<T> TimedMutex<T> {
    pub const fn new(value: T) -> Self {
        Self {
            mutex: parking_lot::const_mutex(value),
            forbids_spawns: false,
        }
    }

    /// One no program may start while it is held, as a store's lock
    /// (`StoreLock`).
    pub const fn forbidding_spawns(value: T) -> Self {
        Self {
            mutex: parking_lot::const_mutex(value),
            forbids_spawns: true,
        }
    }

    #[track_caller]
    pub fn lock(&self) -> TimedGuard<'_, T> {
        let site = Location::caller();
        let asked = Instant::now();
        let guard = self.mutex.lock();
        let locked = Instant::now();
        TimedGuard {
            guard,
            _spawns: self
                .forbids_spawns
                .then(|| river_pilot_harness::environment::forbid_spawns(site)),
            site,
            waited: locked - asked,
            locked,
        }
    }
}

impl<T> Deref for TimedGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for TimedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for TimedGuard<'_, T> {
    fn drop(&mut self) {
        let held = self.locked.elapsed();
        if held >= SLOW || self.waited >= SLOW {
            warn!(
                site = %self.site,
                wait_ms = self.waited.as_millis(),
                hold_ms = held.as_millis(),
                "lock was slow"
            );
        }
    }
}

impl Deref for StoreGuard<'_> {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.guard
    }
}

impl DerefMut for StoreGuard<'_> {
    fn deref_mut(&mut self) -> &mut Store {
        &mut self.guard
    }
}

impl Drop for StoreGuard<'_> {
    fn drop(&mut self) {
        self.lock.record(
            self.site,
            self.waited,
            self.locked.elapsed(),
            self.committed,
        );
    }
}

impl Site {
    pub fn merge(&mut self, other: &Site) {
        self.count += other.count;
        self.commits += other.commits;
        self.wait.merge(&other.wait);
        self.hold.merge(&other.hold);
    }
}

impl Histogram {
    fn record(&mut self, duration: Duration) {
        let micros = duration.as_micros().max(1) as u64;
        let octave = 63 - micros.leading_zeros() as usize;
        let bucket = if octave < 2 {
            micros as usize
        } else {
            octave * 4 + ((micros >> (octave - 2)) & 3) as usize
        };
        self.buckets[bucket.min(BUCKETS - 1)] += 1;
        self.total += duration;
        self.max = self.max.max(duration);
    }

    pub fn merge(&mut self, other: &Histogram) {
        for (bucket, n) in self.buckets.iter_mut().zip(other.buckets) {
            *bucket += n;
        }
        self.total += other.total;
        self.max = self.max.max(other.max);
    }

    pub fn count(&self) -> u64 {
        self.buckets.iter().sum()
    }

    /// The upper bound of the bucket holding the `p` quantile.
    pub fn quantile(&self, p: f64) -> Duration {
        let rank = (self.count() as f64 * p).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (bucket, n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen >= rank {
                let upper = if bucket < 8 {
                    bucket as u64 + 1
                } else {
                    (5 + (bucket % 4) as u64) << (bucket / 4 - 2)
                };
                return Duration::from_micros(upper).min(self.max);
            }
        }
        self.max
    }
}

/// Ensures `store`'s integrated background WAL checkpointer is running so
/// commits never checkpoint synchronously under the store lock while keeping
/// the `wal_hook`, commit tracker, backoff policy, and shutdown lifecycle
/// consolidated in one checkpointer.
pub fn checkpoint_in_background(core: &Core) -> Result<()> {
    core.state.store.lock().ensure_background_checkpointer()
}
