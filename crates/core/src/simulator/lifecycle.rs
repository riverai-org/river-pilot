//! Which simulators River Pilot booted, whom it booted or uses each for, and shutting one down once
//! none of them needs it.
//!
//! The daemon alone keeps this. An agent's `simulator` calls run there, and the Simulator pane
//! asks it (`Request::SimulatorLifecycle`, [`LIFECYCLE_CAPABILITY`]) to boot, shut down, attach
//! to and detach from a device, and to let go of what that window booted when the user quits the
//! app. Its record, [`OWNED_FILE`] in the daemon's data directory (through `private_file`: mode
//! 0600, replaced whole, never through a link), names each device River Pilot booted, its owners (a
//! thread's id, or a window's `pane:<uuid>`), and the boot it started (`boot_instance_id`: for
//! an iOS simulator, when CoreSimulator says it last booted; for an Android emulator, its
//! process). Only the daemon writes it, so its locks are this process's.
//!
//! A device is shut down on its own only when its last owner lets go (a thread retires or is
//! deleted, the user quits the window that booted it, or [`DETACH_SHUTDOWN_DELAY`] after the
//! pane detaches from it, nobody else using it meanwhile), only while it is still in the boot
//! River Pilot started, and never while a window that does not report what it shows (one from before
//! this) is connected ([`LegacyWindow`]). A device River Pilot did not start (Xcode, Device Hub,
//! Android Studio, or already starting when asked), one started again since, or one whose boot
//! cannot be told is never shut down on its own. Nor does this shut any down
//! as the daemon stops or restarts (an Android emulator the daemon started still ends with a
//! stop, as every group it started does): the record outlives the daemon, and its owners let
//! go later. A Detach timer lives in the daemon's memory: one a restart ends is not set again,
//! and its device stays on until its window quits or the user turns it off.
//!
//! Boots, shutdowns and the joins of new owners of one device run one at a time (a lock per
//! device, always taken before the record's); a boot, shutdown or join of another device never
//! waits on them, but a sweep of retired threads takes each device's lock in turn, so a device
//! busy for long (a boot under way) can delay later sweeps. A device's boot is read with none of
//! its locks held ([`Machine::instance`]), so Off, Detach and Attach never wait behind that read;
//! the device's entry stays in memory across that read (a pending boot with no `boot_instance`
//! yet, never written to disk until settled; or an unowned device waiting to shut down, keeping
//! its disk copy until it settles) so an Attach, agent call, Detach or second boot landing in
//! the gap joins or updates it instead of being lost, and what was read is taken under the lock
//! only where River Pilot neither started a new boot nor shut the device down in between (a count of
//! them per device), else nothing is recorded or shut down.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail, ensure};
use parking_lot::{Condvar, Mutex, MutexGuard};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Cancel, Error, Result, validate_device_id};

/// What a window's link hello names when it reports what its Simulator pane attaches to and
/// detaches from, and when it quits; and what a daemon's names when it answers
/// `Request::SimulatorLifecycle`. A window on this computer whose hello does not name it holds
/// off every automatic shutdown while it is connected ([`LegacyWindow`]); a window whose daemon
/// does not name it boots and shuts down devices itself, which River Pilot never shuts down on its own.
pub const LIFECYCLE_CAPABILITY: &str = "simulator_lifecycle";

/// How long a device that only the pane's window owns stays on after the pane detaches from it.
pub const DETACH_SHUTDOWN_DELAY: Duration = Duration::from_secs(10 * 60);

/// How often a boot, shutdown or join waiting for another one on the same device looks again,
/// and whether it was canceled meanwhile.
const LOCK_POLL: Duration = Duration::from_millis(25);

/// The record of what River Pilot booted, in the daemon's data directory.
pub const OWNED_FILE: &str = "simulator-owned.json";

/// What the record is called in errors.
const LABEL: &str = "simulator ownership";

/// What a window's owner name starts with: `pane:<uuid>`, one per app process.
const PANE: &str = "pane:";

/// Synthetic `pane:*` owner used to hold the 10-minute idle shutdown timer when a simulator booted
/// by River Pilot has no window or thread owner left.
const RELEASE_HOLDER: &str = "pane:00000000-0000-0000-0000-000000000000";

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Entry {
    #[serde(default)]
    owners: BTreeSet<String>,
    /// The boot River Pilot started (`boot_instance_id`). The device is shut down on its own only
    /// while it is still in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    boot_instance: Option<String>,
    /// The Detach timer set for the window that alone owned it; a join or a newer boot clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detach_token: Option<String>,
    /// The window that detached: it lets go once another owner joins, so it never keeps the
    /// device on after that owner is done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detached_owner: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Record {
    #[serde(default)]
    devices: BTreeMap<String, Entry>,
    /// Thread ownership leases by canonical device ID (`udid -> thread_ids`), covering both
    /// simulators booted by River Pilot and externally-booted simulators without causing
    /// externally-booted devices to be shut down automatically on thread retirement.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    leases: BTreeMap<String, BTreeSet<String>>,
}

/// Snapshot of one simulator's thread ownership and River Pilot boot tracking for `list` and the
/// Simulator pane's running-simulators roster.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceOwnership {
    pub thread_owners: Vec<String>,
    pub booted_by_pilot: bool,
    /// Set when an agent call is executing on this simulator right now or when an owning thread
    /// (or its delegated child) is actively running (`in_use` rather than `leased_idle`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_thread_id: Option<String>,
}

/// Caller context for agent-initiated simulator operations (`boot`, `shutdown`, and runtime tool
/// actions), carrying thread isolation policy and live-ancestor / live-thread / busy predicates.
pub struct AgentAccess<'a> {
    pub owner: &'a str,
    /// Non-retired ancestor thread IDs (`Thread.parent` chain) whose isolated simulator lease this
    /// child/reviewer thread may borrow without transferring ownership or shutting down.
    pub ancestors: &'a [String],
    /// Whether the target device enforces exclusive single-thread ownership.
    pub isolated: bool,
    /// Returns `true` when the given thread ID still exists and is not retired.
    pub is_live_thread: &'a (dyn Fn(&str) -> bool + Send + Sync),
    /// Returns `true` when the given live thread (or a delegated child in its family) is actively
    /// running/busy. When `false` (and no tool call is in flight on the device), an unrelated
    /// thread may automatically take over the idle thread's lease.
    pub is_busy_thread: &'a (dyn Fn(&str) -> bool + Send + Sync),
}

impl<'a> AgentAccess<'a> {
    /// Unrestricted shared access for unit tests that run outside a `Core` store.
    pub fn unrestricted(owner: &'a str) -> Self {
        Self {
            owner,
            ancestors: &[],
            isolated: false,
            is_live_thread: &|_| true,
            is_busy_thread: &|_| false,
        }
    }
}

/// How an agent call holds access to a simulator after [`Lifecycle::acquire_for_agent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseKind {
    Direct,
    Takeover { previous: Vec<String> },
    Borrowed { ancestor: String },
}

/// Outcome of an agent-initiated [`Lifecycle::shutdown_for_agent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShutdownOutcome {
    ShutDown,
    /// Another live thread shares this simulator, so only the caller's lease was released.
    KeptForOthers(Vec<String>),
}

fn thread_owners_in(record: &Record, key: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(leased) = record.leases.get(key) {
        out.extend(leased.iter().cloned());
    }
    if let Some(entry) = record.devices.get(key) {
        out.extend(
            entry
                .owners
                .iter()
                .filter(|owner| !owner.starts_with(PANE))
                .cloned(),
        );
    }
    out
}

fn isolated_conflict_error(key: &str, other: &str) -> Error {
    Error::Input(format!(
        "simulator {key} is actively in use by running thread {other}; call simulator with action \
         \"list\" to pick an unassigned or leased_idle simulator, or boot another simulator"
    ))
}

/// The boot a device is in (`simulator::boot_instance`): what tells it from every other boot of
/// the device, and when it began, where that is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Booted {
    pub(crate) id: String,
    pub(crate) at: Option<SystemTime>,
}

impl Booted {
    /// Whether this boot began while River Pilot's boot of the device ran, from `asked` (taken to the
    /// whole second, as CoreSimulator keeps a boot's time) to `done`. One whose start is not
    /// known passes.
    fn began_within(
        &self,
        asked: SystemTime,
        done: SystemTime,
    ) -> std::result::Result<(), &'static str> {
        let Some(at) = self.at else {
            return Ok(());
        };
        let floor = asked.duration_since(UNIX_EPOCH).map_or(asked, |since| {
            UNIX_EPOCH + Duration::from_secs(since.as_secs())
        });
        if at < floor {
            return Err("the device's boot began before River Pilot asked");
        }
        if at > done {
            return Err("the device started again after River Pilot's boot");
        }
        Ok(())
    }
}

/// What the lifecycle asks of the machine: the real simulators, or a test's stand-in.
pub(crate) trait Machine: Send + Sync + 'static {
    /// Boots `udid`: `true` when this call started it.
    fn boot(&self, udid: &str, cancel: &Cancel) -> Result<bool>;
    fn shutdown(&self, udid: &str, cancel: &Cancel) -> Result<()>;
    /// The boot `udid` is in now (`boot_instance`), or why that cannot be told. Never read under
    /// a device's lock: Off, Detach and Attach of the device never wait behind it.
    fn instance(&self, udid: &str) -> std::result::Result<Booted, String>;
    /// Whether `udid` is positively confirmed to be powered off (`Shutdown`), returning `false`
    /// whenever the simulator is running or its state cannot be determined cleanly.
    fn is_off(&self, udid: &str, cancel: &Cancel) -> bool;
    /// Waits `delay` for a detached device's shutdown; fails as soon as `cancel` is set.
    fn wait(&self, delay: Duration, cancel: &Cancel) -> Result<()>;

    /// Lists local simulator devices for this machine.
    fn devices(&self, cancel: &Cancel) -> Result<Vec<super::Device>> {
        super::devices_with_cancel(cancel)
    }

    /// Installs `app_path` onto `udid`.
    fn install(&self, udid: &str, app_path: &str, cancel: &Cancel) -> Result<()> {
        if super::is_android(udid) {
            super::android::install(udid, app_path, cancel)
        } else {
            super::simctl(&["install", udid, app_path], cancel)
        }
    }

    /// Launches `bundle_id` on `udid`.
    fn launch(&self, udid: &str, bundle_id: &str, cancel: &Cancel) -> Result<()> {
        if super::is_android(udid) {
            super::android::launch(udid, bundle_id, cancel)
        } else {
            super::simctl(&["launch", udid, bundle_id], cancel)
        }
    }

    /// Opens `url` on `udid`.
    fn open_url(&self, udid: &str, url: &str, cancel: &Cancel) -> Result<()> {
        if super::is_android(udid) {
            super::android::open_url(udid, url, cancel)
        } else {
            super::simctl(&["openurl", udid, url], cancel)
        }
    }
}

/// This computer's simulators.
pub(super) struct Local;

impl Machine for Local {
    fn boot(&self, udid: &str, cancel: &Cancel) -> Result<bool> {
        super::boot(udid, cancel)
    }

    fn shutdown(&self, udid: &str, cancel: &Cancel) -> Result<()> {
        super::shutdown(udid, cancel)
    }

    fn instance(&self, udid: &str) -> std::result::Result<Booted, String> {
        super::boot_instance(udid)
    }

    fn is_off(&self, udid: &str, cancel: &Cancel) -> bool {
        super::is_confirmed_off(udid, cancel)
    }

    fn wait(&self, delay: Duration, cancel: &Cancel) -> Result<()> {
        cancel.sleep(delay)
    }
}

/// What is under way, in this process: boots and attaches by owner (so a window that quits
/// cancels its own and waits for them), the windows that quit, and the latest attach or detach
/// each window asked for each device.
#[derive(Default)]
struct Pending {
    next: u64,
    active: HashMap<u64, (String, Cancel)>,
    exited: HashSet<String>,
    /// The highest generation of an attach or detach taken, by window and device: one that
    /// arrives after a newer one is dropped.
    generations: HashMap<(String, String), u64>,
}

impl Pending {
    fn stale(&self, owner: &str, key: &str, generation: Option<u64>) -> bool {
        generation.is_some_and(|generation| {
            self.generations
                .get(&(owner.to_owned(), key.to_owned()))
                .is_some_and(|&latest| generation < latest)
        })
    }

    /// Takes `generation` as the latest; false for one older than the latest taken.
    fn take_generation(&mut self, owner: &str, key: &str, generation: Option<u64>) -> bool {
        let Some(generation) = generation else {
            return true;
        };
        let latest = self
            .generations
            .entry((owner.to_owned(), key.to_owned()))
            .or_insert(0);
        if generation < *latest {
            return false;
        }
        *latest = generation;
        true
    }
}

/// The live ownership record and what is currently on disk, held under `Lifecycle::record`.
#[derive(Default)]
struct RecordState {
    loaded: bool,
    /// Settled entries plus transient ones kept across unlocked boot-identity reads: a boot
    /// reading its identity (`boot_instance: None`), or an unowned device waiting to shut down
    /// (`owners.is_empty()`).
    record: Record,
    /// What `OWNED_FILE` holds now, so disk is touched only when the persisted set changes.
    persisted: Record,
}

/// What belongs on disk (`simulator-owned.json`), given the live in-memory `record` and what is
/// already on disk (`previous`):
/// - a pending boot (`boot_instance: None`) is never written until its boot is known;
/// - a settled entry (`boot_instance.is_some()` and non-empty `owners`) is written as it is;
/// - an entry waiting on a shutdown's unlocked read (`owners.is_empty()`) keeps what was on disk
///   until that read settles (removed once it shuts down or forgets, updated if a new owner
///   joins), so a crash mid-read neither writes an empty-owner entry nor loses a retired thread's
///   entry before the shutdown runs.
fn to_persist(record: &Record, previous: &Record) -> Record {
    let mut devices = BTreeMap::new();
    for (key, entry) in &record.devices {
        if entry.boot_instance.is_none() {
            continue;
        }
        if !entry.owners.is_empty() {
            devices.insert(key.clone(), entry.clone());
        } else if let Some(prior) = previous.devices.get(key) {
            devices.insert(key.clone(), prior.clone());
        }
    }
    let leases = record
        .leases
        .iter()
        .filter(|(_, owners)| !owners.is_empty())
        .map(|(key, owners)| (key.clone(), owners.clone()))
        .collect();
    Record { devices, leases }
}

/// The lifecycle of the simulators of one data directory.
pub(crate) struct Lifecycle {
    file: PathBuf,
    machine: Arc<dyn Machine>,
    /// Held across each read and write of the record.
    record: Mutex<RecordState>,
    /// Whether the record holds any device (settled or transient), so a retirement or attach with
    /// nothing tracked reads nothing.
    owned: AtomicBool,
    devices: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// The Detach timer of each device that has one.
    timers: Mutex<HashMap<String, Cancel>>,
    pending: Mutex<Pending>,
    /// Told when a pending boot or attach ends.
    settled: Condvar,
    /// Windows on this computer connected without [`LIFECYCLE_CAPABILITY`].
    legacy: AtomicUsize,
    /// One sweep of retired threads at a time.
    sweeping: Mutex<()>,
    /// How many boots River Pilot started and shutdowns River Pilot ran of each device, counted under its
    /// lock: a read of its boot made with no lock held is taken only where none came in between.
    epochs: Mutex<HashMap<String, u64>>,
    /// In-flight non-boot/non-shutdown agent actions per canonical device key, protecting the
    /// simulator from automatic detach-timer or owner-retirement shutdown while an action runs.
    active_actions: Mutex<HashMap<String, usize>>,
}

#[derive(Clone)]
struct ProvisionalRollback {
    prior_leases: Vec<String>,
    prior_device_owners: Vec<String>,
    armed_holder: Option<String>,
}

/// Guard returned by [`Lifecycle::begin_agent_action`] that protects `key` from automatic shutdown
/// while a runtime simulator action executes, committing the lease on [`Self::commit`] or rolling
/// back a newly acquired provisional lease on [`Self::rollback`] / drop.
pub(crate) struct AgentActionGuard {
    lifecycle: Arc<Lifecycle>,
    key: String,
    owner: String,
    provisional: Option<ProvisionalRollback>,
    settled: bool,
}

impl AgentActionGuard {
    pub(crate) fn commit(mut self) {
        self.settled = true;
        self.lifecycle.dec_active_action(&self.key);
    }

    pub(crate) fn rollback(mut self, is_live_thread: impl Fn(&str) -> bool) {
        self.settled = true;
        self.rollback_inner(&is_live_thread);
    }

    fn rollback_inner(&mut self, is_live_thread: &dyn Fn(&str) -> bool) {
        let Some(prov) = self.provisional.take() else {
            self.lifecycle.dec_active_action(&self.key);
            return;
        };
        let live_prior_leases: Vec<String> = prov
            .prior_leases
            .into_iter()
            .filter(|id| is_live_thread(id))
            .collect();
        let live_prior_dev_owners: Vec<String> = prov
            .prior_device_owners
            .into_iter()
            .filter(|id| is_live_thread(id))
            .collect();
        let (rearm_holder, armed) = {
            let lock = self.lifecycle.device(&self.key);
            let _held = lock.lock();
            self.lifecycle.dec_active_action(&self.key);
            let holder = self.lifecycle.update(|record| {
                if let Some(leased) = record.leases.get_mut(&self.key) {
                    leased.remove(&self.owner);
                    if leased.is_empty() {
                        for prior in &live_prior_leases {
                            leased.insert(prior.clone());
                        }
                        if leased.is_empty() {
                            record.leases.remove(&self.key);
                        }
                    }
                }
                let entry = record.devices.get_mut(&self.key)?;
                entry.owners.remove(&self.owner);
                if !entry.owners.iter().any(|o| !o.starts_with(PANE)) {
                    for prior in &live_prior_dev_owners {
                        entry.owners.insert(prior.clone());
                    }
                }
                let has_thread_owner = entry.owners.iter().any(|o| !o.starts_with(PANE));
                if entry.owners.is_empty() {
                    let h = prov
                        .armed_holder
                        .clone()
                        .unwrap_or_else(|| RELEASE_HOLDER.to_owned());
                    entry.owners.insert(h.clone());
                    return Some(h);
                }
                if !has_thread_owner && prov.armed_holder.is_some() && entry.detach_token.is_none()
                {
                    return prov.armed_holder.clone();
                }
                None
            });
            let armed = holder
                .as_deref()
                .and_then(|h| self.lifecycle.arm(&self.key, h));
            (holder, armed)
        };
        if let Some(ref h) = rearm_holder {
            self.lifecycle.spawn_armed_timer(&self.key, h, armed);
        }
    }
}

impl Drop for AgentActionGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.settled = true;
            self.rollback_inner(&|_| true);
        }
    }
}

/// A boot or attach under way for its owner, until dropped.
struct Underway<'a> {
    lifecycle: &'a Lifecycle,
    id: u64,
}

impl Drop for Underway<'_> {
    fn drop(&mut self) {
        self.lifecycle.pending.lock().active.remove(&self.id);
        self.lifecycle.settled.notify_all();
    }
}

/// Waits for the device lock `lock`, until `cancel` is set.
pub(crate) fn lock_cancelable<'a>(
    lock: &'a Mutex<()>,
    cancel: &Cancel,
) -> Result<MutexGuard<'a, ()>> {
    loop {
        cancel.check()?;
        if let Some(held) = lock.try_lock() {
            return Ok(held);
        }
        cancel.sleep(LOCK_POLL)?;
    }
}

fn matches(recorded: Option<&str>, now: Option<&str>) -> bool {
    matches!((recorded, now), (Some(recorded), Some(now)) if recorded == now)
}

impl Lifecycle {
    pub(crate) fn new(root: &Path, machine: Arc<dyn Machine>) -> Self {
        let file = root.join(OWNED_FILE);
        let owned = crate::private_file::exists(&file);
        Self {
            file,
            machine,
            record: Mutex::new(RecordState {
                loaded: !owned,
                record: Record::default(),
                persisted: Record::default(),
            }),
            owned: AtomicBool::new(owned),
            devices: Mutex::default(),
            timers: Mutex::default(),
            pending: Mutex::default(),
            settled: Condvar::new(),
            legacy: AtomicUsize::new(0),
            sweeping: Mutex::new(()),
            epochs: Mutex::default(),
            active_actions: Mutex::default(),
        }
    }

    fn inc_active_action(&self, key: &str) {
        *self
            .active_actions
            .lock()
            .entry(key.to_owned())
            .or_insert(0) += 1;
    }

    fn dec_active_action(&self, key: &str) {
        let mut active = self.active_actions.lock();
        if let Some(count) = active.get_mut(key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                active.remove(key);
            }
        }
    }

    fn has_active_action(&self, key: &str) -> bool {
        self.active_actions.lock().get(key).copied().unwrap_or(0) > 0
            || super::tool::active_owner_on_device(key).is_some()
    }

    fn spawn_armed_timer(
        self: &Arc<Self>,
        key: &str,
        holder: &str,
        armed: Option<(String, Cancel)>,
    ) {
        let Some((token, cancel)) = armed else {
            return;
        };
        let lifecycle = Arc::clone(self);
        let key_owned = key.to_owned();
        let holder_owned = holder.to_owned();
        let token_for_thread = token.clone();
        let cancel_for_thread = cancel.clone();
        let timer = std::thread::Builder::new()
            .name("simulator-detach-timer".into())
            .spawn(move || {
                if lifecycle
                    .machine
                    .wait(DETACH_SHUTDOWN_DELAY, &cancel_for_thread)
                    .is_ok()
                {
                    lifecycle.detach_timer_fired(
                        &key_owned,
                        &holder_owned,
                        &token_for_thread,
                        &cancel_for_thread,
                    );
                }
            });
        if let Err(error) = timer {
            tracing::warn!(%error, "no thread for the simulator's detach idle timer");
            let lock = self.device(key);
            let _held = lock.lock();
            if self
                .timers
                .lock()
                .get(key)
                .is_some_and(|t| Arc::ptr_eq(&t.0, &cancel.0))
            {
                self.timers.lock().remove(key);
            }
            self.update(|record| {
                if let Some(entry) = record.devices.get_mut(key)
                    && entry.detach_token.as_deref() == Some(token.as_str())
                {
                    entry.detach_token = None;
                    entry.detached_owner = None;
                }
            });
        }
    }

    /// River Pilot's started boots and shutdowns of `key` so far.
    fn epoch(&self, key: &str) -> u64 {
        self.epochs.lock().get(key).copied().unwrap_or_default()
    }

    /// Counts a started boot or shutdown of `key`, under its lock.
    fn bump(&self, key: &str) {
        *self.epochs.lock().entry(key.to_owned()).or_default() += 1;
    }

    fn device(&self, key: &str) -> Arc<Mutex<()>> {
        Arc::clone(self.devices.lock().entry(key.to_owned()).or_default())
    }

    fn read_disk(&self) -> Record {
        match crate::private_file::read(&self.file, LABEL) {
            Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, "the simulator ownership record does not read; nothing in it is shut down");
                Record::default()
            }),
            Ok(None) => Record::default(),
            Err(error) => {
                tracing::warn!(
                    error = format!("{error:#}"),
                    "cannot read the simulator ownership record; nothing in it is shut down"
                );
                Record::default()
            }
        }
    }

    fn ensure_loaded(&self, state: &mut RecordState) {
        if state.loaded {
            return;
        }
        let raw = self.read_disk();
        // Drop any incomplete entry from disk (no boot identity or no owner): on reload it can
        // never be shut down automatically.
        let clean = Record {
            devices: raw
                .devices
                .into_iter()
                .filter(|(_, entry)| entry.boot_instance.is_some() && !entry.owners.is_empty())
                .collect(),
            leases: raw
                .leases
                .into_iter()
                .map(|(key, owners)| {
                    (
                        key,
                        owners
                            .into_iter()
                            .filter(|owner| !owner.starts_with(PANE))
                            .collect::<BTreeSet<_>>(),
                    )
                })
                .filter(|(_, owners)| !owners.is_empty())
                .collect(),
        };
        state.persisted = clean.clone();
        state.record = clean;
        state.loaded = true;
    }

    #[cfg(test)]
    fn read(&self) -> Record {
        let mut state = self.record.lock();
        self.ensure_loaded(&mut state);
        state.record.clone()
    }

    fn write(&self, record: &Record) {
        let written = if record.devices.is_empty() && record.leases.is_empty() {
            crate::private_file::remove(&self.file, LABEL)
        } else {
            serde_json::to_vec_pretty(record)
                .map_err(anyhow::Error::from)
                .and_then(|bytes| crate::private_file::write(&self.file, &bytes, LABEL))
        };
        if let Err(error) = written {
            tracing::warn!(
                error = format!("{error:#}"),
                "cannot record which simulators River Pilot booted"
            );
        }
    }

    /// Lets `change` mutate the live record and syncs the persisted subset to disk if it changed.
    fn update<T>(&self, change: impl FnOnce(&mut Record) -> T) -> T {
        let mut state = self.record.lock();
        self.ensure_loaded(&mut state);
        let out = change(&mut state.record);
        let persisted = to_persist(&state.record, &state.persisted);
        if persisted != state.persisted {
            self.write(&persisted);
            state.persisted = persisted;
        }
        self.owned.store(
            !state.record.devices.is_empty() || !state.record.leases.is_empty(),
            Ordering::Release,
        );
        out
    }

    fn owned(&self) -> bool {
        self.owned.load(Ordering::Acquire)
    }

    fn suppressed(&self) -> bool {
        self.legacy.load(Ordering::Acquire) > 0
    }

    fn stop_timer(&self, key: &str) {
        if let Some(timer) = self.timers.lock().remove(key) {
            timer.cancel();
        }
    }

    /// Shuts down `key`, whose owners just became empty, if it is still in the boot River Pilot
    /// started (`recorded`), River Pilot neither started a new boot nor shut it down since `epoch`,
    /// nobody joined during the read, and no window that does not report what it shows is
    /// connected. The caller holds no lock of the device: its boot is read first, with none held,
    /// and the decision and shutdown run under the device's lock.
    fn shut_if_ours(self: &Arc<Self>, key: &str, recorded: &str, epoch: u64) -> bool {
        let now = self.machine.instance(key).ok().map(|booted| booted.id);
        let lock = self.device(key);
        let _held = lock.lock();
        if self.epoch(key) != epoch {
            tracing::info!(
                udid = key,
                "River Pilot booted or shut down the simulator meanwhile; leaving it as it is"
            );
            return false;
        }
        if !matches(Some(recorded), now.as_deref()) {
            tracing::info!(
                udid = key,
                "the simulator is not in the boot River Pilot started, or that cannot be told; leaving it on"
            );
            // Stale or unreadable boot: forget it even if someone tried to join during the read,
            // so River Pilot never shuts down a boot it did not start.
            let removed = self.update(|record| {
                if record
                    .devices
                    .get(key)
                    .is_some_and(|entry| entry.boot_instance.as_deref() == Some(recorded))
                {
                    record.devices.remove(key);
                    return true;
                }
                false
            });
            if removed {
                self.stop_timer(key);
            }
            return false;
        }
        if self.suppressed() {
            tracing::info!(
                udid = key,
                "a window that does not report what it shows is connected; leaving the simulator on"
            );
            self.update(|record| {
                if record.devices.get(key).is_some_and(|entry| {
                    entry.boot_instance.as_deref() == Some(recorded) && entry.owners.is_empty()
                }) {
                    record.devices.remove(key);
                }
            });
            return false;
        }
        let active_now = self.has_active_action(key);
        let mut held_for_active = false;
        // Shut down only if our entry still has no owners and no in-flight runtime action.
        let unowned = self.update(|record| {
            let Some(entry) = record.devices.get_mut(key) else {
                return false;
            };
            if entry.boot_instance.as_deref() != Some(recorded) || !entry.owners.is_empty() {
                return false;
            }
            if active_now {
                entry.owners.insert(RELEASE_HOLDER.to_owned());
                held_for_active = true;
                return false;
            }
            record.devices.remove(key);
            record.leases.remove(key);
            true
        });
        if !unowned {
            let rearmed = if held_for_active {
                self.arm(key, RELEASE_HOLDER)
            } else {
                tracing::info!(
                    udid = key,
                    "another owner joined while River Pilot checked the simulator's boot; leaving it on"
                );
                None
            };
            drop(_held);
            if held_for_active {
                self.spawn_armed_timer(key, RELEASE_HOLDER, rearmed);
            }
            return false;
        }
        self.stop_timer(key);
        tracing::info!(
            udid = key,
            "shutting down a simulator River Pilot booted that nobody uses"
        );
        self.bump(key);
        if let Err(error) = self.machine.shutdown(key, &Cancel::default()) {
            tracing::warn!(udid = key, %error, "could not shut down the simulator River Pilot booted");
        }
        true
    }

    fn begin(&self, owner: &str, cancel: &Cancel) -> Option<Underway<'_>> {
        let mut pending = self.pending.lock();
        if pending.exited.contains(owner) {
            return None;
        }
        pending.next += 1;
        let id = pending.next;
        pending
            .active
            .insert(id, (owner.to_owned(), cancel.clone()));
        Some(Underway {
            lifecycle: self,
            id,
        })
    }

    fn exited(&self, owner: &str) -> bool {
        self.pending.lock().exited.contains(owner)
    }

    /// Checks a read boot against the window `asked..=done` when River Pilot started it.
    fn boot_id(
        booted: std::result::Result<Booted, String>,
        asked: SystemTime,
        done: SystemTime,
    ) -> std::result::Result<String, String> {
        booted.and_then(|booted| {
            booted
                .began_within(asked, done)
                .map(|()| booted.id)
                .map_err(str::to_owned)
        })
    }

    /// Finishes recording a boot River Pilot started, under the device's lock, once its boot has been
    /// read. Preserves every owner and Detach timer added during the read; forgets the pending
    /// entry if the boot cannot be confirmed River Pilot's; shuts the device down if every owner
    /// already let go during the read and no old window holds it off.
    fn finish_boot(
        &self,
        key: &str,
        asked: SystemTime,
        done: SystemTime,
        booted: std::result::Result<Booted, String>,
    ) -> Option<(String, Cancel)> {
        let id = match Self::boot_id(booted, asked, done) {
            Ok(id) => id,
            Err(reason) => {
                tracing::info!(
                    udid = key,
                    reason,
                    "River Pilot started this simulator but cannot tell which boot it is in; it never shuts it down on its own"
                );
                self.stop_timer(key);
                self.update(|record| record.devices.remove(key));
                return None;
            }
        };
        let active_now = self.has_active_action(key);
        let mut held_for_active = false;
        let unowned = self.update(|record| {
            let Some(entry) = record.devices.get_mut(key) else {
                return false;
            };
            if entry.owners.is_empty() {
                if active_now {
                    entry.owners.insert(RELEASE_HOLDER.to_owned());
                    entry.boot_instance = Some(id);
                    held_for_active = true;
                    return false;
                }
                record.devices.remove(key);
                return true;
            }
            entry.boot_instance = Some(id);
            false
        });
        if held_for_active {
            return self.arm(key, RELEASE_HOLDER);
        }
        if !unowned {
            return None;
        }
        self.stop_timer(key);
        if self.suppressed() {
            tracing::info!(
                udid = key,
                "a window that does not report what it shows is connected; leaving the simulator on"
            );
            return None;
        }
        tracing::info!(
            udid = key,
            "shutting down a simulator River Pilot booted that nobody uses"
        );
        self.bump(key);
        if let Err(error) = self.machine.shutdown(key, &Cancel::default()) {
            tracing::warn!(udid = key, %error, "could not shut down the simulator River Pilot booted");
        }
        None
    }

    /// Adds `owner` to a device River Pilot booted (settled, pending boot, or pending shutdown).
    /// Whether the device is still in that boot is told where it would be shut down
    /// (`shut_if_ours`), not here: nothing reads its boot under its lock.
    fn join(&self, key: &str, owner: &str) {
        self.stop_timer(key);
        self.update(|record| {
            if let Some(entry) = record.devices.get_mut(key) {
                join_entry(entry, owner);
            }
        });
    }

    /// Boots `udid` for `owner` and records it, if this call started it. The boot runs under the
    /// device's lock, inserting a pending entry (not persisted yet) so an Attach, agent call,
    /// Detach or second boot landing while its boot is read joins or updates it. The boot it
    /// started is read with no lock held, and recorded under the lock only where River Pilot neither
    /// started a new boot nor shut the device down in between and the boot read began while
    /// River Pilot's ran: a device started again meanwhile is never recorded.
    pub(crate) fn boot(self: &Arc<Self>, udid: &str, owner: &str, cancel: &Cancel) -> Result<()> {
        self.boot_checked(udid, owner, cancel, || Ok(()))
    }

    /// Like [`Self::boot`], but validates `validate_consent` inside the device's lock before
    /// starting the boot, before joining an already-booted device, and again after the unlocked
    /// boot-identity read so mid-boot or unlocked-gap revocation never leaves a newly-started
    /// simulator running or owned by the revoked caller.
    pub(crate) fn boot_checked(
        self: &Arc<Self>,
        udid: &str,
        owner: &str,
        cancel: &Cancel,
        mut validate_consent: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let key = validate_device_id(udid)?;
        let Some(_underway) = self.begin(owner, cancel) else {
            return Err(Error::Canceled);
        };
        let lock = self.device(&key);
        let (asked, done, epoch) = {
            let _held = lock_cancelable(&lock, cancel)?;
            cancel.check()?;
            validate_consent()?;
            let asked = SystemTime::now();
            let started = self.machine.boot(&key, cancel)?;
            let done = SystemTime::now();
            if !started {
                if self.exited(owner) {
                    return Err(Error::Canceled);
                }
                validate_consent()?;
                cancel.check()?;
                if self.owned() {
                    self.join(&key, owner);
                }
                return Ok(());
            }
            self.bump(&key);
            let epoch = self.epoch(&key);
            self.stop_timer(&key);
            self.update(|record| {
                let mut owners = BTreeSet::new();
                owners.insert(owner.to_owned());
                record.devices.insert(
                    key.clone(),
                    Entry {
                        owners,
                        boot_instance: None,
                        detach_token: None,
                        detached_owner: None,
                    },
                );
            });
            (asked, done, epoch)
        };
        let booted = self.machine.instance(&key);
        let _held = lock.lock();
        let unchanged = self.epoch(&key) == epoch;
        // A window that quit, or an agent whose consent was revoked / call canceled, while its
        // boot finished owns nothing: what this call started goes, unless River Pilot changed the device
        // or another live owner joined in the gap.
        let abort_error = if self.exited(owner) {
            Some(Error::Canceled)
        } else if let Err(error) = validate_consent() {
            Some(error)
        } else {
            cancel.check().err()
        };
        if let Some(abort_error) = abort_error {
            let active_now = self.has_active_action(&key);
            let mut held_for_active = false;
            let other_owner = unchanged
                && self.update(|record| {
                    let Some(entry) = record.devices.get_mut(&key) else {
                        return false;
                    };
                    entry.owners.remove(owner);
                    if entry.detached_owner.as_deref() == Some(owner) {
                        entry.detach_token = None;
                        entry.detached_owner = None;
                    }
                    if !entry.owners.is_empty() {
                        return true;
                    }
                    if active_now {
                        entry.owners.insert(RELEASE_HOLDER.to_owned());
                        held_for_active = true;
                        return true;
                    }
                    false
                });
            if other_owner {
                let mut rearmed = self.finish_boot(&key, asked, done, booted);
                if held_for_active && rearmed.is_none() {
                    rearmed = self.arm(&key, RELEASE_HOLDER);
                }
                drop(_held);
                if rearmed.is_some() {
                    self.spawn_armed_timer(&key, RELEASE_HOLDER, rearmed);
                }
                return Err(abort_error);
            }
            let confirmed = Self::boot_id(booted, asked, done);
            if unchanged {
                self.stop_timer(&key);
                self.update(|record| record.devices.remove(&key));
            }
            if unchanged && confirmed.is_ok() {
                self.bump(&key);
                if let Err(error) = self.machine.shutdown(&key, &Cancel::default()) {
                    tracing::warn!(
                        udid = key,
                        %error,
                        "could not shut down a boot whose owner exited or lost consent"
                    );
                }
            } else if unchanged && let Err(reason) = confirmed {
                tracing::info!(
                    udid = key,
                    reason,
                    "an owner exited or lost consent during its boot, but River Pilot cannot confirm the boot it started; leaving it on"
                );
            }
            return Err(abort_error);
        }
        if !unchanged {
            tracing::info!(
                udid = key,
                "River Pilot booted or shut down this simulator again while it read the boot it started; it never shuts it down on its own"
            );
            return Ok(());
        }
        let rearmed = self.finish_boot(&key, asked, done, booted);
        drop(_held);
        if rearmed.is_some() {
            self.spawn_armed_timer(&key, RELEASE_HOLDER, rearmed);
        }
        Ok(())
    }

    /// Shuts `udid` down, as its user or an agent asked, and forgets it.
    pub(crate) fn shutdown(&self, udid: &str, cancel: &Cancel) -> Result<()> {
        self.shutdown_checked(udid, cancel, || Ok(()))
    }

    /// Like [`Self::shutdown`], validating `validate_consent` inside the device's lock before
    /// bumping the epoch or shutting the device down.
    pub(crate) fn shutdown_checked(
        &self,
        udid: &str,
        cancel: &Cancel,
        validate_consent: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let key = validate_device_id(udid)?;
        let lock = self.device(&key);
        let _held = lock_cancelable(&lock, cancel)?;
        cancel.check()?;
        validate_consent()?;
        self.bump(&key);
        if let Err(error) = self.machine.shutdown(&key, cancel) {
            // `bump` causes any in-flight boot or shutdown reader to walk away from this epoch:
            // drop a transient entry (pending boot or pending shutdown) and its timer so nothing
            // is stranded in memory or on disk, while keeping a settled owned entry so retirement
            // or exit still cleans up after a failed or canceled Off.
            if self.owned() {
                let dropped = self.update(|record| {
                    let transient = record.devices.get(&key).is_some_and(|entry| {
                        entry.boot_instance.is_none() || entry.owners.is_empty()
                    });
                    if transient {
                        record.devices.remove(&key);
                    }
                    transient
                });
                if dropped {
                    self.stop_timer(&key);
                }
            }
            return Err(error);
        }
        self.stop_timer(&key);
        if self.owned() {
            self.update(|record| {
                record.devices.remove(&key);
                record.leases.remove(&key);
            });
        }
        Ok(())
    }

    /// `owner` (a thread) is about to use `udid`: it joins its owners if River Pilot booted it, so the
    /// device is not shut down from under it, waiting first for a boot or shutdown of it under
    /// way.
    #[cfg(test)]
    pub(crate) fn acquire(&self, udid: &str, owner: &str, cancel: &Cancel) -> Result<()> {
        self.acquire_checked(udid, owner, cancel, || Ok(()))
    }

    /// Like [`Self::acquire`], validating `validate_consent` inside the device's lock before
    /// joining the device's owners.
    #[cfg(test)]
    pub(crate) fn acquire_checked(
        &self,
        udid: &str,
        owner: &str,
        cancel: &Cancel,
        validate_consent: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let key = validate_device_id(udid)?;
        // Under the device's lock: a boot of it under way (the first River Pilot records, say) is
        // waited for, and then joined.
        let lock = self.device(&key);
        let _held = lock_cancelable(&lock, cancel)?;
        cancel.check()?;
        validate_consent()?;
        if self.owned() {
            self.join(&key, owner);
        }
        Ok(())
    }

    /// The pane of window `owner` shows `udid`: it joins its owners if River Pilot booted it, so
    /// another owner letting go does not shut it down, and a Detach timer stops. An attach older
    /// than the window's latest attach or detach of the device (`generation`) does nothing.
    fn attach(&self, udid: &str, owner: &str, generation: Option<u64>) -> Result<()> {
        let key = validate_device_id(udid)?;
        let cancel = Cancel::default();
        if self.pending.lock().stale(owner, &key, generation) {
            return Ok(());
        }
        let Some(_underway) = self.begin(owner, &cancel) else {
            return Ok(());
        };
        let lock = self.device(&key);
        let Ok(_held) = lock_cancelable(&lock, &cancel) else {
            return Ok(());
        };
        {
            let mut pending = self.pending.lock();
            if pending.exited.contains(owner) || !pending.take_generation(owner, &key, generation) {
                return Ok(());
            }
        }
        self.stop_timer(&key);
        if self.owned() {
            self.join(&key, owner);
        }
        Ok(())
    }

    /// The pane of window `owner` detached from `udid`: the window lets go of it where another
    /// owner has it too, and where it alone does, the device is shut down after
    /// [`DETACH_SHUTDOWN_DELAY`] unless someone joins first. A detach older than the window's
    /// latest attach or detach of the device does nothing.
    fn detach(self: &Arc<Self>, udid: &str, owner: &str, generation: Option<u64>) -> Result<()> {
        let key = validate_device_id(udid)?;
        let armed = {
            let lock = self.device(&key);
            let _held = lock.lock();
            if !self.pending.lock().take_generation(owner, &key, generation) {
                return Ok(());
            }
            self.arm(&key, owner)
        };
        let Some((token, cancel)) = armed else {
            return Ok(());
        };
        let lifecycle = Arc::clone(self);
        let owner = owner.to_owned();
        let timer = std::thread::Builder::new()
            .name("simulator-detach-timer".into())
            .spawn(move || {
                if lifecycle
                    .machine
                    .wait(DETACH_SHUTDOWN_DELAY, &cancel)
                    .is_ok()
                {
                    lifecycle.detach_timer_fired(&key, &owner, &token, &cancel);
                }
            });
        if let Err(error) = timer {
            // The device stays on: it is never shut down early.
            tracing::warn!(%error, "no thread for the simulator's Detach timer");
        }
        Ok(())
    }

    /// Sets a Detach timer for `key` where window `owner` alone owns it; lets the window go where
    /// another owner has it too. Under the device's lock.
    fn arm(&self, key: &str, owner: &str) -> Option<(String, Cancel)> {
        let token = uuid::Uuid::new_v4().to_string();
        let armed = self.update(|record| {
            let entry = record.devices.get_mut(key)?;
            if entry.owners.iter().any(|other| other != owner) {
                entry.owners.remove(owner);
                if entry.detached_owner.as_deref() == Some(owner) {
                    entry.detached_owner = None;
                }
                return None;
            }
            if !entry.owners.contains(owner) {
                return None;
            }
            entry.detach_token = Some(token.clone());
            entry.detached_owner = Some(owner.to_owned());
            Some(token)
        })?;
        let cancel = Cancel::default();
        if let Some(earlier) = self.timers.lock().insert(key.to_owned(), cancel.clone()) {
            earlier.cancel();
        }
        Some((armed, cancel))
    }

    /// The Detach timer `token` of window `owner` on `key` ran out: the device is shut down if
    /// the timer still stands, the window still alone owns it, nobody joins during the read of
    /// its boot, and it is still in River Pilot's boot.
    fn detach_timer_fired(
        self: &Arc<Self>,
        key: &str,
        owner: &str,
        token: &str,
        cancel: &Cancel,
    ) -> bool {
        if cancel.check().is_err() {
            return false;
        }
        let (pending, rearmed) = {
            let lock = self.device(key);
            let _held = lock.lock();
            if cancel.check().is_err() {
                return false;
            }
            let mut timers = self.timers.lock();
            if timers
                .get(key)
                .is_some_and(|timer| Arc::ptr_eq(&timer.0, &cancel.0))
            {
                timers.remove(key);
            }
            drop(timers);
            if self.has_active_action(key) {
                let still_theirs = {
                    let mut state = self.record.lock();
                    self.ensure_loaded(&mut state);
                    state.record.devices.get(key).is_some_and(|entry| {
                        entry.detach_token.as_deref() == Some(token)
                            && entry.owners.iter().all(|other| other == owner)
                    })
                };
                let rearmed = if still_theirs {
                    self.arm(key, owner)
                } else {
                    None
                };
                (None, rearmed)
            } else {
                let recorded = self.update(|record| {
                    let entry = record.devices.get_mut(key)?;
                    if entry.detach_token.as_deref() != Some(token)
                        || entry.owners.iter().any(|other| other != owner)
                    {
                        return None;
                    }
                    entry.owners.clear();
                    entry.detach_token = None;
                    entry.detached_owner = None;
                    match entry.boot_instance.clone() {
                        Some(_) if self.suppressed() => {
                            tracing::info!(
                                udid = key,
                                "a window that does not report what it shows is connected; leaving the simulator on"
                            );
                            record.devices.remove(key);
                            None
                        }
                        Some(recorded) => Some(recorded),
                        // A boot is still reading its identity: leave the empty pending entry for
                        // `boot` to handle once its read finishes.
                        None => None,
                    }
                });
                (recorded.map(|recorded| (recorded, self.epoch(key))), None)
            }
        };
        if rearmed.is_some() {
            self.spawn_armed_timer(key, owner, rearmed);
            return false;
        }
        match pending {
            Some((recorded, epoch)) => self.shut_if_ours(key, &recorded, epoch),
            None => false,
        }
    }

    /// `owners` let go of every device: one left with no owner is shut down if it is still in
    /// River Pilot's boot. Each device's record is changed under its own lock, keeping the empty entry
    /// while its boot is read with none held (`shut_if_ours`) so an Attach, agent call or second
    /// boot landing meanwhile joins and keeps the device on.
    fn release(self: &Arc<Self>, owners: &[String]) -> Vec<String> {
        if !self.owned() || owners.is_empty() {
            return Vec::new();
        }
        let keys: Vec<String> = self.update(|record| {
            let mut empty_leases = Vec::new();
            for (key, leased) in &mut record.leases {
                for owner in owners {
                    leased.remove(owner);
                }
                if leased.is_empty() {
                    empty_leases.push(key.clone());
                }
            }
            for key in empty_leases {
                record.leases.remove(&key);
            }
            record
                .devices
                .iter()
                .filter(|(_, entry)| owners.iter().any(|owner| entry.owners.contains(owner)))
                .map(|(key, _)| key.clone())
                .collect()
        });
        let mut shut = Vec::new();
        for key in keys {
            if self.release_device(&key, owners) {
                shut.push(key);
            }
        }
        shut
    }

    /// Releases `owners` from a single device `key` (leaving any other devices owned by `owners`
    /// untouched), shutting `key` down if River Pilot booted it and it now has no owners left.
    fn release_device(self: &Arc<Self>, key: &str, owners: &[String]) -> bool {
        if !self.owned() || owners.is_empty() {
            return false;
        }
        let (pending, rearmed) = {
            let lock = self.device(key);
            let _held = lock.lock();
            let active_now = self.has_active_action(key);
            let mut held_for_active = false;
            let (unowned, recorded) = self.update(|record| {
                if let Some(leased) = record.leases.get_mut(key) {
                    for owner in owners {
                        leased.remove(owner);
                    }
                    if leased.is_empty() {
                        record.leases.remove(key);
                    }
                }
                let Some(entry) = record.devices.get_mut(key) else {
                    return (false, None);
                };
                let mut removed = false;
                for owner in owners {
                    removed |= entry.owners.remove(owner);
                }
                if !removed || !entry.owners.is_empty() {
                    return (false, None);
                }
                entry.detach_token = None;
                entry.detached_owner = None;
                if active_now {
                    entry.owners.insert(RELEASE_HOLDER.to_owned());
                    held_for_active = true;
                    return (false, None);
                }
                match entry.boot_instance.clone() {
                    Some(_) if self.suppressed() => {
                        tracing::info!(
                            udid = key,
                            "a window that does not report what it shows is connected; leaving the simulator on"
                        );
                        record.devices.remove(key);
                        (true, None)
                    }
                    Some(recorded) => (true, Some(recorded)),
                    // Pending boot: leave empty entry for `boot` to handle once its read finishes.
                    None => (true, None),
                }
            });
            if unowned {
                self.stop_timer(key);
            }
            let rearmed = if held_for_active {
                self.arm(key, RELEASE_HOLDER)
            } else {
                None
            };
            (
                recorded.map(|recorded| (recorded, self.epoch(key))),
                rearmed,
            )
        };
        if rearmed.is_some() {
            self.spawn_armed_timer(key, RELEASE_HOLDER, rearmed);
            return false;
        }
        pending.is_some_and(|(recorded, epoch)| self.shut_if_ours(key, &recorded, epoch))
    }

    /// The user quit window `owner`: its boots and attaches under way are canceled and waited
    /// for, and it lets go of every device, so what it alone owned is shut down.
    fn window_exit(self: &Arc<Self>, owner: &str) -> Vec<String> {
        {
            let mut pending = self.pending.lock();
            pending.exited.insert(owner.to_owned());
            for (of, cancel) in pending.active.values() {
                if of == owner {
                    cancel.cancel();
                }
            }
            while pending.active.values().any(|(of, _)| of == owner) {
                self.settled.wait(&mut pending);
            }
        }
        self.release(&[owner.to_owned()])
    }

    /// Lets go for each thread owner `retired` says is retired or gone; the windows' own stay.
    fn sweep(self: &Arc<Self>, retired: impl Fn(&str) -> bool) -> Vec<String> {
        let _sweeping = self.sweeping.lock();
        if !self.owned() {
            return Vec::new();
        }
        let threads: BTreeSet<String> = self.update(|record| {
            record
                .devices
                .values()
                .flat_map(|entry| entry.owners.iter())
                .chain(record.leases.values().flatten())
                .filter(|owner| !owner.starts_with(PANE))
                .cloned()
                .collect()
        });
        let gone: Vec<String> = threads.into_iter().filter(|id| retired(id)).collect();
        self.release(&gone)
    }

    /// Snapshot of currently tracked simulator thread owners and `booted_by_pilot` flags, pruning
    /// any thread IDs that `is_live_thread` says are retired or deleted.
    #[cfg(test)]
    pub fn snapshot(
        &self,
        is_live_thread: impl Fn(&str) -> bool,
    ) -> BTreeMap<String, DeviceOwnership> {
        self.snapshot_with_busy(is_live_thread, |_| false)
    }

    /// Like [`Self::snapshot`], also computing `active_thread_id` from any in-flight `DeviceGate`
    /// action or `is_busy_thread` owner without holding `self.record` while invoking store
    /// predicates.
    pub fn snapshot_with_busy(
        &self,
        is_live_thread: impl Fn(&str) -> bool,
        is_busy_thread: impl Fn(&str) -> bool,
    ) -> BTreeMap<String, DeviceOwnership> {
        if !self.owned() {
            return BTreeMap::new();
        }
        let raw: Vec<(String, BTreeSet<String>, bool)> = {
            let mut state = self.record.lock();
            self.ensure_loaded(&mut state);
            let mut keys: BTreeSet<String> = state.record.devices.keys().cloned().collect();
            keys.extend(state.record.leases.keys().cloned());
            keys.into_iter()
                .map(|key| {
                    let owners = thread_owners_in(&state.record, &key);
                    let booted_by_pilot = state
                        .record
                        .devices
                        .get(&key)
                        .is_some_and(|entry| entry.boot_instance.is_some());
                    (key, owners, booted_by_pilot)
                })
                .collect()
        };
        let mut out = BTreeMap::new();
        for (key, raw_owners, booted_by_pilot) in raw {
            let thread_owners: Vec<String> = raw_owners
                .into_iter()
                .filter(|id| is_live_thread(id))
                .collect();
            let active_thread_id = super::tool::active_owner_on_device(&key)
                .or_else(|| thread_owners.iter().find(|id| is_busy_thread(id)).cloned());
            if !thread_owners.is_empty() || booted_by_pilot || active_thread_id.is_some() {
                out.insert(
                    key,
                    DeviceOwnership {
                        thread_owners,
                        booted_by_pilot,
                        active_thread_id,
                    },
                );
            }
        }
        out
    }

    /// Captures per-device `(epoch, leased_owners)` before `devices_with_cancel` so
    /// [`Self::prune_shutdown_leases`] never wipes a lease acquired concurrently during `list`.
    pub(crate) fn pre_list_leases(&self) -> BTreeMap<String, (u64, BTreeSet<String>)> {
        if !self.owned() {
            return BTreeMap::new();
        }
        let mut state = self.record.lock();
        self.ensure_loaded(&mut state);
        state
            .record
            .leases
            .iter()
            .map(|(key, leased)| (key.clone(), (self.epoch(key), leased.clone())))
            .collect()
    }

    /// Whether `key` is positively confirmed off via [`Machine::is_off`], returning `false` on any
    /// inconclusive discovery state.
    pub(crate) fn is_device_off(&self, key: &str, cancel: &Cancel) -> bool {
        self.machine.is_off(key, cancel)
    }

    /// Lists local simulator devices through this lifecycle's [`Machine`].
    pub(crate) fn devices(&self, cancel: &Cancel) -> Result<Vec<super::Device>> {
        self.machine.devices(cancel)
    }

    /// The underlying [`Machine`] for direct simulator actions (`install`, `launch`, `open_url`).
    pub(super) fn machine(&self) -> &dyn Machine {
        self.machine.as_ref()
    }

    /// Prunes stale thread leases left in `record.leases` for externally shut-down simulators,
    /// under each device's lock and only when its epoch and leased owners have not changed since
    /// [`Self::pre_list_leases`] ran before `devices_with_cancel`.
    pub(crate) fn prune_shutdown_leases(&self, candidates: &[(String, u64, BTreeSet<String>)]) {
        if candidates.is_empty() || !self.owned() {
            return;
        }
        for (key, pre_epoch, pre_owners) in candidates {
            let lock = self.device(key);
            let _held = lock.lock();
            if self.epoch(key) != *pre_epoch || self.has_active_action(key) {
                continue;
            }
            self.update(|record| {
                if record.devices.contains_key(key) {
                    return;
                }
                if record
                    .leases
                    .get(key)
                    .is_some_and(|cur| cur.iter().all(|id| pre_owners.contains(id)))
                {
                    record.leases.remove(key);
                }
            });
        }
    }

    /// Evaluates whether `access` may act on `key` (`is_shutdown` is true for `Operation::Shutdown`),
    /// clearing stale leases left on devices that were shut down outside River Pilot without holding
    /// `self.record` across store predicates or holding the device lock across `machine.instance`.
    fn verify_agent_access(
        &self,
        key: &str,
        access: &AgentAccess<'_>,
        is_shutdown: bool,
        cancel: &Cancel,
    ) -> Result<LeaseKind> {
        enum Step {
            Allowed(LeaseKind),
            Denied(Error),
            CheckRunning {
                other: String,
                epoch: u64,
                boot_pending: bool,
            },
        }
        let lock = self.device(key);
        loop {
            let step = {
                let _held = lock_cancelable(&lock, cancel)?;
                cancel.check()?;
                let (raw_owners, raw_leases, boot_pending, epoch) = {
                    let mut state = self.record.lock();
                    self.ensure_loaded(&mut state);
                    let owners = thread_owners_in(&state.record, key);
                    let leases = state.record.leases.get(key).cloned().unwrap_or_default();
                    let pending = state
                        .record
                        .devices
                        .get(key)
                        .is_some_and(|entry| entry.boot_instance.is_none());
                    (owners, leases, pending, self.epoch(key))
                };
                let dead_leases: Vec<String> = raw_leases
                    .into_iter()
                    .filter(|id| !(access.is_live_thread)(id))
                    .collect();
                if !dead_leases.is_empty() {
                    self.update(|record| {
                        if let Some(leased) = record.leases.get_mut(key) {
                            for dead in &dead_leases {
                                leased.remove(dead);
                            }
                            if leased.is_empty() {
                                record.leases.remove(key);
                            }
                        }
                    });
                }
                let live_owners: Vec<String> = raw_owners
                    .into_iter()
                    .filter(|id| (access.is_live_thread)(id))
                    .collect();
                if !access.isolated {
                    Step::Allowed(LeaseKind::Direct)
                } else {
                    let active_other = super::tool::active_owner_on_device(key).filter(|active| {
                        active != access.owner && !access.ancestors.iter().any(|a| a == active)
                    });
                    let busy_other = active_other.or_else(|| {
                        live_owners
                            .iter()
                            .find(|id| {
                                *id != access.owner
                                    && !access.ancestors.iter().any(|a| a == *id)
                                    && (access.is_busy_thread)(id)
                            })
                            .cloned()
                    });
                    if let Some(other) = busy_other {
                        Step::CheckRunning {
                            other,
                            epoch,
                            boot_pending,
                        }
                    } else if live_owners.is_empty()
                        || live_owners.iter().any(|id| id == access.owner)
                    {
                        Step::Allowed(LeaseKind::Direct)
                    } else if let Some(parent) = access
                        .ancestors
                        .iter()
                        .find(|ancestor| live_owners.iter().any(|id| id == *ancestor))
                    {
                        if is_shutdown {
                            Step::Denied(Error::Input(format!(
                                "simulator {key} belongs to parent thread {parent}; \
                                 a delegated child or reviewer thread cannot shut it down"
                            )))
                        } else {
                            Step::Allowed(LeaseKind::Borrowed {
                                ancestor: parent.clone(),
                            })
                        }
                    } else {
                        Step::Allowed(LeaseKind::Takeover {
                            previous: live_owners,
                        })
                    }
                }
            };
            match step {
                Step::Allowed(kind) => return Ok(kind),
                Step::Denied(error) => return Err(error),
                Step::CheckRunning {
                    other,
                    epoch,
                    boot_pending,
                } => {
                    if boot_pending
                        || self.machine.instance(key).is_ok()
                        || !self.machine.is_off(key, cancel)
                    {
                        return Err(isolated_conflict_error(key, &other));
                    }
                    let _held = lock_cancelable(&lock, cancel)?;
                    cancel.check()?;
                    if self.epoch(key) == epoch {
                        let cleared = self.update(|record| {
                            if record
                                .devices
                                .get(key)
                                .is_some_and(|entry| entry.boot_instance.is_none())
                            {
                                return false;
                            }
                            record.leases.remove(key);
                            record.devices.remove(key);
                            true
                        });
                        if cleared {
                            self.stop_timer(key);
                            return Ok(LeaseKind::Direct);
                        }
                    }
                }
            }
        }
    }

    /// Fast preflight check before showing user approval cards in `workflow::execute_simulator`.
    pub fn preflight_agent(
        &self,
        udid: &str,
        access: &AgentAccess<'_>,
        is_shutdown: bool,
        cancel: &Cancel,
    ) -> Result<LeaseKind> {
        let key = validate_device_id(udid)?;
        self.verify_agent_access(&key, access, is_shutdown, cancel)
    }

    /// Boots `udid` on behalf of an agent thread under `access`, recording the thread's lease
    /// (whether River Pilot started the simulator or joined an already-booted simulator), unless the
    /// caller is borrowing an ancestor's already-leased simulator.
    pub(crate) fn boot_for_agent(
        self: &Arc<Self>,
        udid: &str,
        access: &AgentAccess<'_>,
        cancel: &Cancel,
        mut validate_consent: impl FnMut() -> Result<()>,
    ) -> Result<LeaseKind> {
        let key = validate_device_id(udid)?;
        let kind = self.verify_agent_access(&key, access, false, cancel)?;
        match kind {
            LeaseKind::Borrowed { ancestor } => {
                // Boot/join under `ancestor`'s identity so retiring a borrowing child/reviewer
                // never shuts down the parent's simulator and revocation/cancel aborts cleanly.
                self.boot_checked(&key, &ancestor, cancel, &mut validate_consent)?;
                let lock = self.device(&key);
                let _held = lock_cancelable(&lock, cancel)?;
                cancel.check()?;
                validate_consent()?;
                self.update(|record| {
                    record
                        .leases
                        .entry(key.clone())
                        .or_default()
                        .insert(ancestor.clone());
                });
                Ok(LeaseKind::Borrowed { ancestor })
            }
            LeaseKind::Direct | LeaseKind::Takeover { .. } => {
                let had_prior_lease = {
                    let mut state = self.record.lock();
                    self.ensure_loaded(&mut state);
                    thread_owners_in(&state.record, &key).contains(access.owner)
                };
                self.boot_checked(&key, access.owner, cancel, &mut validate_consent)?;
                let lock = self.device(&key);
                let held = match lock_cancelable(&lock, cancel) {
                    Ok(held) => held,
                    Err(err) => {
                        if !had_prior_lease {
                            let _ = self.release_device(&key, &[access.owner.to_owned()]);
                        }
                        return Err(err);
                    }
                };
                let rollback_join = |held_guard| {
                    drop(held_guard);
                    if !had_prior_lease {
                        let _ = self.release_device(&key, &[access.owner.to_owned()]);
                    }
                };
                if let Err(err) = cancel.check().and_then(|()| validate_consent()) {
                    rollback_join(held);
                    return Err(err);
                }
                let raw_owners = {
                    let mut state = self.record.lock();
                    self.ensure_loaded(&mut state);
                    thread_owners_in(&state.record, &key)
                };
                let live_others: Vec<String> = raw_owners
                    .into_iter()
                    .filter(|id| id != access.owner && (access.is_live_thread)(id))
                    .collect();
                if access.isolated {
                    let active_other = super::tool::active_owner_on_device(&key).filter(|active| {
                        active != access.owner && !access.ancestors.iter().any(|a| a == active)
                    });
                    let busy_other = active_other.or_else(|| {
                        live_others
                            .iter()
                            .find(|id| {
                                !access.ancestors.iter().any(|a| a == *id)
                                    && (access.is_busy_thread)(id)
                            })
                            .cloned()
                    });
                    if let Some(other) = busy_other {
                        rollback_join(held);
                        return Err(isolated_conflict_error(&key, &other));
                    }
                    // If an ancestor acquired the device in the unlocked gap, borrow from it
                    // instead of stealing its lease!
                    if !had_prior_lease
                        && let Some(parent) = access
                            .ancestors
                            .iter()
                            .find(|ancestor| live_others.iter().any(|id| id == *ancestor))
                    {
                        rollback_join(held);
                        return Ok(LeaseKind::Borrowed {
                            ancestor: parent.clone(),
                        });
                    }
                }
                let final_kind = self.update(|record| {
                    let previous = if access.isolated {
                        live_others
                    } else {
                        Vec::new()
                    };
                    if let Some(entry) = record.devices.get_mut(&key) {
                        if access.isolated {
                            entry.owners.retain(|owner| owner.starts_with(PANE));
                        }
                        join_entry(entry, access.owner);
                    }
                    let leased = record.leases.entry(key.clone()).or_default();
                    if access.isolated {
                        leased.clear();
                    }
                    leased.insert(access.owner.to_owned());
                    if previous.is_empty() {
                        LeaseKind::Direct
                    } else {
                        LeaseKind::Takeover { previous }
                    }
                });
                Ok(final_kind)
            }
        }
    }

    /// Acquires agent access to `udid` for a non-boot/non-shutdown operation (`tap`, `screenshot`,
    /// `install`, `launch`, etc.), reserving ownership and stopping any detach shutdown timer
    /// *before* the runtime action runs, and returning an [`AgentActionGuard`] that commits the
    /// lease on success or performs a device-scoped rollback on failure.
    pub(crate) fn begin_agent_action(
        self: &Arc<Self>,
        udid: &str,
        access: &AgentAccess<'_>,
        cancel: &Cancel,
        validate_consent: impl FnOnce() -> Result<()>,
    ) -> Result<(LeaseKind, AgentActionGuard)> {
        let key = validate_device_id(udid)?;
        let kind = self.verify_agent_access(&key, access, false, cancel)?;
        let lock = self.device(&key);
        let _held = lock_cancelable(&lock, cancel)?;
        cancel.check()?;
        validate_consent()?;
        if matches!(kind, LeaseKind::Direct | LeaseKind::Takeover { .. }) {
            let (raw_owners, had_prior_lease, prior_dev_owners, armed_holder) = {
                let mut state = self.record.lock();
                self.ensure_loaded(&mut state);
                let owners = thread_owners_in(&state.record, &key);
                let had = owners.contains(access.owner);
                let dev_entry = state.record.devices.get(&key);
                let dev_threads = dev_entry
                    .map(|e| {
                        e.owners
                            .iter()
                            .filter(|o| !o.starts_with(PANE))
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let holder = dev_entry.and_then(|e| {
                    e.detach_token
                        .as_ref()
                        .and_then(|_| e.detached_owner.clone())
                });
                (owners, had, dev_threads, holder)
            };
            let live_others: Vec<String> = raw_owners
                .into_iter()
                .filter(|id| id != access.owner && (access.is_live_thread)(id))
                .collect();
            if access.isolated {
                let active_other = super::tool::active_owner_on_device(&key).filter(|active| {
                    active != access.owner && !access.ancestors.iter().any(|a| a == active)
                });
                let busy_other = active_other.or_else(|| {
                    live_others
                        .iter()
                        .find(|id| {
                            !access.ancestors.iter().any(|a| a == *id)
                                && (access.is_busy_thread)(id)
                        })
                        .cloned()
                });
                if let Some(other) = busy_other {
                    return Err(isolated_conflict_error(&key, &other));
                }
                if !had_prior_lease
                    && let Some(parent) = access
                        .ancestors
                        .iter()
                        .find(|ancestor| live_others.iter().any(|id| id == *ancestor))
                {
                    self.inc_active_action(&key);
                    return Ok((
                        LeaseKind::Borrowed {
                            ancestor: parent.clone(),
                        },
                        AgentActionGuard {
                            lifecycle: Arc::clone(self),
                            key,
                            owner: access.owner.to_owned(),
                            provisional: None,
                            settled: false,
                        },
                    ));
                }
            }
            let provisional = (!had_prior_lease).then(|| ProvisionalRollback {
                prior_leases: live_others.clone(),
                prior_device_owners: prior_dev_owners
                    .into_iter()
                    .filter(|id| id != access.owner && (access.is_live_thread)(id))
                    .collect(),
                armed_holder,
            });
            self.stop_timer(&key);
            self.inc_active_action(&key);
            let final_kind = self.update(|record| {
                let previous = if access.isolated {
                    live_others
                } else {
                    Vec::new()
                };
                if let Some(entry) = record.devices.get_mut(&key) {
                    if access.isolated {
                        entry.owners.retain(|owner| owner.starts_with(PANE));
                    }
                    join_entry(entry, access.owner);
                }
                let leased = record.leases.entry(key.clone()).or_default();
                if access.isolated {
                    leased.clear();
                }
                leased.insert(access.owner.to_owned());
                if previous.is_empty() {
                    LeaseKind::Direct
                } else {
                    LeaseKind::Takeover { previous }
                }
            });
            return Ok((
                final_kind,
                AgentActionGuard {
                    lifecycle: Arc::clone(self),
                    key,
                    owner: access.owner.to_owned(),
                    provisional,
                    settled: false,
                },
            ));
        }
        self.inc_active_action(&key);
        Ok((
            kind,
            AgentActionGuard {
                lifecycle: Arc::clone(self),
                key,
                owner: access.owner.to_owned(),
                provisional: None,
                settled: false,
            },
        ))
    }

    #[cfg(test)]
    pub(crate) fn acquire_for_agent(
        self: &Arc<Self>,
        udid: &str,
        access: &AgentAccess<'_>,
        cancel: &Cancel,
        validate_consent: impl FnOnce() -> Result<()>,
    ) -> Result<LeaseKind> {
        let (kind, guard) = self.begin_agent_action(udid, access, cancel, validate_consent)?;
        guard.commit();
        Ok(kind)
    }

    /// Shuts down `udid` on behalf of an agent thread under `access`: refuses if actively in use
    /// by another running thread or borrowed from a parent, and in Shared mode detaches only the
    /// caller while another live thread still leases `udid`.
    pub(crate) fn shutdown_for_agent(
        &self,
        udid: &str,
        access: &AgentAccess<'_>,
        cancel: &Cancel,
        validate_consent: impl FnOnce() -> Result<()>,
    ) -> Result<ShutdownOutcome> {
        let key = validate_device_id(udid)?;
        let _ = self.verify_agent_access(&key, access, true, cancel)?;
        let lock = self.device(&key);
        let _held = lock_cancelable(&lock, cancel)?;
        cancel.check()?;
        let raw_owners = {
            let mut state = self.record.lock();
            self.ensure_loaded(&mut state);
            thread_owners_in(&state.record, &key)
        };
        let live_others: Vec<String> = raw_owners
            .into_iter()
            .filter(|id| id != access.owner && (access.is_live_thread)(id))
            .collect();
        if !live_others.is_empty() {
            if access.isolated {
                if let Some(parent) = access
                    .ancestors
                    .iter()
                    .find(|ancestor| live_others.iter().any(|id| id == *ancestor))
                {
                    return Err(Error::Input(format!(
                        "simulator {key} belongs to parent thread {parent}; \
                         a delegated child or reviewer thread cannot shut it down"
                    )));
                }
                let active_on_dev = super::tool::active_owner_on_device(&key);
                if let Some(busy_other) = live_others.iter().find(|id| {
                    active_on_dev.as_deref() == Some(id.as_str()) || (access.is_busy_thread)(id)
                }) {
                    return Err(isolated_conflict_error(&key, busy_other));
                }
            } else {
                validate_consent()?;
                self.update(|record| {
                    if let Some(leased) = record.leases.get_mut(&key) {
                        leased.remove(access.owner);
                        if leased.is_empty() {
                            record.leases.remove(&key);
                        }
                    }
                    if let Some(entry) = record.devices.get_mut(&key) {
                        entry.owners.remove(access.owner);
                    }
                });
                return Ok(ShutdownOutcome::KeptForOthers(live_others));
            }
        }
        validate_consent()?;
        self.bump(&key);
        if let Err(error) = self.machine.shutdown(&key, cancel) {
            if self.owned() {
                let dropped = self.update(|record| {
                    let transient = record.devices.get(&key).is_some_and(|entry| {
                        entry.boot_instance.is_none() || entry.owners.is_empty()
                    });
                    if transient {
                        record.devices.remove(&key);
                    }
                    transient
                });
                if dropped {
                    self.stop_timer(&key);
                }
            }
            return Err(error);
        }
        self.stop_timer(&key);
        if self.owned() {
            self.update(|record| {
                record.devices.remove(&key);
                record.leases.remove(&key);
            });
        }
        Ok(ShutdownOutcome::ShutDown)
    }

    /// Boots `udid` from the Simulator pane (`window_owner`), optionally binding the booted
    /// simulator's thread lease to `bind_thread` when `isolated` is true and no other actively-busy
    /// thread currently holds `udid`.
    pub(crate) fn boot_for_window(
        self: &Arc<Self>,
        udid: &str,
        window_owner: &str,
        bind_thread: Option<&str>,
        isolated: bool,
        predicates: &ThreadPredicates<'_>,
        cancel: &Cancel,
    ) -> Result<()> {
        let key = validate_device_id(udid)?;
        self.boot(&key, window_owner, cancel)?;
        let Some(tid) = bind_thread.filter(|id| !id.is_empty() && !id.starts_with(PANE)) else {
            return Ok(());
        };
        let lock = self.device(&key);
        let _held = lock_cancelable(&lock, cancel)?;
        let raw_owners = {
            let mut state = self.record.lock();
            self.ensure_loaded(&mut state);
            thread_owners_in(&state.record, &key)
        };
        let active_on_dev = super::tool::active_owner_on_device(&key);
        let busy_other = active_on_dev.as_deref().is_some_and(|a| a != tid)
            || raw_owners
                .into_iter()
                .any(|id| id != tid && (predicates.is_live)(&id) && (predicates.is_busy)(&id));
        if isolated && busy_other {
            return Ok(());
        }
        self.update(|record| {
            if let Some(entry) = record.devices.get_mut(&key) {
                if isolated {
                    entry.owners.retain(|owner| owner.starts_with(PANE));
                }
                join_entry(entry, tid);
            }
            let leased = record.leases.entry(key.clone()).or_default();
            if isolated {
                leased.clear();
            }
            leased.insert(tid.to_owned());
        });
        Ok(())
    }

    /// Releases `thread_id` (or every thread owner when `None`) from `udid` without shutting the
    /// simulator down immediately. If `udid` was booted by River Pilot and no window or other thread
    /// holds it open, arms the 10-minute idle shutdown timer under `window_owner` instead of
    /// forgetting `boot_instance`.
    pub(crate) fn release_thread(
        self: &Arc<Self>,
        udid: &str,
        thread_id: Option<&str>,
        window_owner: Option<&str>,
    ) -> Result<()> {
        let key = validate_device_id(udid)?;
        let holder = window_owner
            .filter(|w| window_owner_valid(w))
            .unwrap_or(RELEASE_HOLDER)
            .to_owned();
        let armed = {
            let lock = self.device(&key);
            let _held = lock.lock();
            let needs_idle_timer = self.update(|record| {
                if let Some(leased) = record.leases.get_mut(&key) {
                    match thread_id {
                        Some(tid) => {
                            leased.remove(tid);
                        }
                        None => leased.clear(),
                    }
                    if leased.is_empty() {
                        record.leases.remove(&key);
                    }
                }
                let Some(entry) = record.devices.get_mut(&key) else {
                    return false;
                };
                entry.owners.retain(|owner| {
                    owner.starts_with(PANE) || thread_id.is_some_and(|t| owner != t)
                });
                if !entry.owners.is_empty() {
                    return false;
                }
                entry.owners.insert(holder.clone());
                true
            });
            if needs_idle_timer {
                self.arm(&key, &holder)
            } else {
                None
            }
        };
        if let Some((token, cancel)) = armed {
            let lifecycle = Arc::clone(self);
            let timer = std::thread::Builder::new()
                .name("simulator-detach-timer".into())
                .spawn(move || {
                    if lifecycle
                        .machine
                        .wait(DETACH_SHUTDOWN_DELAY, &cancel)
                        .is_ok()
                    {
                        lifecycle.detach_timer_fired(&key, &holder, &token, &cancel);
                    }
                });
            if let Err(error) = timer {
                tracing::warn!(%error, "no thread for the simulator's release idle timer");
            }
        }
        Ok(())
    }

    /// Assigns or takes over `udid`'s thread lease for `thread_id` from the Simulator pane,
    /// refusing if `isolated` is true and another actively-busy thread is currently using `udid`.
    pub(crate) fn claim_thread(
        &self,
        udid: &str,
        thread_id: &str,
        isolated: bool,
        predicates: &ThreadPredicates<'_>,
    ) -> Result<()> {
        if thread_id.is_empty() || thread_id.starts_with(PANE) {
            return Err(Error::Input("invalid thread id for simulator claim".into()));
        }
        let key = validate_device_id(udid)?;
        let lock = self.device(&key);
        let _held = lock.lock();
        let active_on_dev = super::tool::active_owner_on_device(&key);
        if isolated
            && let Some(active_other) = active_on_dev.as_ref().filter(|id| id.as_str() != thread_id)
        {
            return Err(isolated_conflict_error(&key, active_other));
        }
        let raw_owners = {
            let mut state = self.record.lock();
            self.ensure_loaded(&mut state);
            thread_owners_in(&state.record, &key)
        };
        if isolated
            && let Some(busy_other) = raw_owners
                .into_iter()
                .find(|id| id != thread_id && (predicates.is_live)(id) && (predicates.is_busy)(id))
        {
            return Err(isolated_conflict_error(&key, &busy_other));
        }
        self.update(|record| {
            if let Some(entry) = record.devices.get_mut(&key) {
                if isolated {
                    entry.owners.retain(|owner| owner.starts_with(PANE));
                }
                join_entry(entry, thread_id);
            }
            let leased = record.leases.entry(key.clone()).or_default();
            if isolated {
                leased.clear();
            }
            leased.insert(thread_id.to_owned());
        });
        self.stop_timer(&key);
        Ok(())
    }
}

/// Adds `owner` to `entry`: a Detach timer stops, and the window that detached lets go.
fn join_entry(entry: &mut Entry, owner: &str) {
    entry.detach_token = None;
    if let Some(detached) = entry.detached_owner.take()
        && detached != owner
    {
        entry.owners.remove(&detached);
    }
    entry.owners.insert(owner.to_owned());
}

fn registries() -> &'static Mutex<HashMap<PathBuf, Arc<Lifecycle>>> {
    static REGISTRIES: OnceLock<Mutex<HashMap<PathBuf, Arc<Lifecycle>>>> = OnceLock::new();
    REGISTRIES.get_or_init(Mutex::default)
}

/// The lifecycle of the simulators of the data directory `root`.
pub(crate) fn at(root: &Path) -> Arc<Lifecycle> {
    Arc::clone(
        registries()
            .lock()
            .entry(root.to_owned())
            .or_insert_with(|| Arc::new(Lifecycle::new(root, Arc::new(Local)))),
    )
}

/// Has the lifecycle of `root` drive `machine`, a test's stand-in, from now on.
#[cfg(test)]
pub(crate) fn install(root: &Path, machine: Arc<dyn Machine>) -> Arc<Lifecycle> {
    let lifecycle = Arc::new(Lifecycle::new(root, machine));
    registries()
        .lock()
        .insert(root.to_owned(), Arc::clone(&lifecycle));
    lifecycle
}

/// Held while a window on this computer that does not report what its Simulator pane shows
/// (its hello names no [`LIFECYCLE_CAPABILITY`]: one from before it) is connected: no simulator
/// is shut down on its own meanwhile, since that window may show one.
pub struct LegacyWindow(Arc<Lifecycle>);

impl Drop for LegacyWindow {
    fn drop(&mut self) {
        self.0.legacy.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Holds off automatic shutdowns of the simulators of `root` while the returned guard lives.
pub fn legacy_window(root: &Path) -> LegacyWindow {
    let lifecycle = at(root);
    lifecycle.legacy.fetch_add(1, Ordering::AcqRel);
    LegacyWindow(lifecycle)
}

/// A thread retired, or one was deleted: every thread that owned a simulator and is retired or
/// gone lets go of it, off the caller's thread, and what nobody owns any more is shut down. A
/// sweep, rather than the ids that retired, so a thread retired with its family, or deleted, is
/// let go of too; it reads nothing while River Pilot owns no simulator.
pub fn threads_retired(core: &crate::app::Core) {
    let lifecycle = at(&core.state.root);
    if !lifecycle.owned() {
        return;
    }
    let core = core.clone();
    core.runtime().spawn_blocking(move || {
        lifecycle.sweep(|id| match core.state.store.lock().find_thread(id) {
            Ok(Some(thread)) => thread.placement == crate::model::Placement::Retired,
            Ok(None) => true,
            Err(error) => {
                tracing::warn!(%id, error = format!("{error:#}"), "cannot tell whether the thread retired");
                false
            }
        });
    });
}

/// Live and busy thread predicates passed from `Core` without holding `Lifecycle::record`.
pub struct ThreadPredicates<'a> {
    pub is_live: &'a (dyn Fn(&str) -> bool + Send + Sync),
    pub is_busy: &'a (dyn Fn(&str) -> bool + Send + Sync),
}

/// Request arguments for [`answer_ask`].
pub struct LifecycleAsk {
    pub op: String,
    pub udid: Option<String>,
    pub owner: String,
    pub generation: Option<u64>,
    pub thread: Option<String>,
    pub is_live_thread: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub is_busy_thread: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

/// Whether `owner` names a window: `pane:<uuid>`.
fn window_owner_valid(owner: &str) -> bool {
    owner
        .strip_prefix(PANE)
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
}

/// Answers a window's `Request::SimulatorLifecycle` for the simulators of `root`.
pub async fn answer(
    root: &Path,
    op: String,
    udid: Option<String>,
    owner: String,
    generation: Option<u64>,
    thread: Option<String>,
    is_live_thread: Arc<dyn Fn(&str) -> bool + Send + Sync>,
) -> anyhow::Result<Value> {
    answer_ask(
        root,
        LifecycleAsk {
            op,
            udid,
            owner,
            generation,
            thread,
            is_live_thread,
            is_busy_thread: Arc::new(|_| false),
        },
    )
    .await
}

pub async fn answer_ask(root: &Path, ask: LifecycleAsk) -> anyhow::Result<Value> {
    let LifecycleAsk {
        op,
        udid,
        owner,
        generation,
        thread,
        is_live_thread,
        is_busy_thread,
    } = ask;
    ensure!(
        window_owner_valid(&owner),
        "simulator_lifecycle names a window as pane:<uuid>, not {owner:?}"
    );
    let lifecycle = at(root);
    if op == "window_exit" {
        // Answered at once: the app quits without waiting for what it booted to shut down.
        let exit = std::thread::Builder::new()
            .name("simulator-window-exit".into())
            .spawn(move || {
                lifecycle.window_exit(&owner);
            });
        if let Err(error) = exit {
            tracing::warn!(%error, "no thread to let go of what the window booted");
        }
        return Ok(json!({}));
    }
    if op == "list_owners" {
        let owners = tokio::task::spawn_blocking(move || {
            lifecycle.snapshot_with_busy(|id| is_live_thread(id), |id| is_busy_thread(id))
        })
        .await
        .context("the simulator lifecycle task failed")?;
        return Ok(json!({ "owners": owners }));
    }
    let udid = udid.with_context(|| format!("simulator_lifecycle {op} names no device"))?;
    let root_buf = root.to_owned();
    let done = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let predicates = ThreadPredicates {
            is_live: is_live_thread.as_ref(),
            is_busy: is_busy_thread.as_ref(),
        };
        match op.as_str() {
            "boot" => {
                let isolated = super::permissions::is_device_isolated(&root_buf, &udid);
                lifecycle.boot_for_window(
                    &udid,
                    &owner,
                    thread.as_deref(),
                    isolated,
                    &predicates,
                    &Cancel::default(),
                )?;
            }
            "shutdown" => lifecycle.shutdown(&udid, &Cancel::default())?,
            "attach" => lifecycle.attach(&udid, &owner, generation)?,
            "detach" => lifecycle.detach(&udid, &owner, generation)?,
            "release_thread" => {
                lifecycle.release_thread(&udid, thread.as_deref(), Some(&owner))?;
            }
            "claim_thread" => {
                let tid = thread.context("simulator_lifecycle claim_thread names no thread")?;
                let isolated = super::permissions::is_device_isolated(&root_buf, &udid);
                lifecycle.claim_thread(&udid, &tid, isolated, &predicates)?;
            }
            other => bail!("unknown simulator_lifecycle op {other:?}"),
        }
        Ok(())
    })
    .await
    .context("the simulator lifecycle task failed")?;
    done?;
    Ok(json!({}))
}

#[cfg(all(test, unix))]
#[path = "lifecycle_tests.rs"]
mod tests;
