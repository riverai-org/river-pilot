//! `Actor::User`-only session RPCs for team sharing.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, LazyLock, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use parking_lot::{Mutex, MutexGuard};
use river_pilot_net::{Close, CloseCode, EndpointId, SecretKey};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::*;
use crate::action::{Action, Actor};
use crate::{app::Core, store::Store};

/// Serializes share DB writes against warp commits (`SHARE_MUTATION_LOCK -> store`).
pub(crate) static SHARE_MUTATION_LOCK: Mutex<()> = Mutex::new(());
pub(crate) struct ShareMutationGuard(#[allow(dead_code)] Option<MutexGuard<'static, ()>>);
pub(crate) fn lock_share_mutations() -> ShareMutationGuard {
    ShareMutationGuard(Some(SHARE_MUTATION_LOCK.lock()))
}
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn test_guard_already_locked() -> ShareMutationGuard {
    ShareMutationGuard(None)
}
#[cfg(test)]
type Hook = (&'static str, String, Box<dyn FnOnce() + Send>);
#[cfg(test)]
pub(crate) static TEST_HOOKS: Mutex<Vec<Hook>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn test_hook(point: &str, key: &str) {
    let mut g = TEST_HOOKS.lock();
    let cb = g
        .iter()
        .position(|h| h.0 == point && h.1 == key)
        .map(|i| g.remove(i).2);
    drop(g);
    if let Some(f) = cb {
        f();
    }
}

pub const METHODS: &[&str] = &[
    "team.shares.list",
    "team.share.upsert",
    "team.share.revoke",
    "team.share.pause_writes",
    "team.thread.set_local_only",
];
pub const PEER_METHODS: &[&str] = &[
    "team.peers.list",
    "team.peers.remove",
    "team.pair.start",
    "team.pair.pending",
    "team.pair.confirm",
    "team.pair.cancel",
    "team.pair.join",
    "team.metrics",
    "team.directory.status",
    "team.directory.sync",
];
pub fn is_rpc_method(m: &str) -> bool {
    METHODS.contains(&m) || PEER_METHODS.contains(&m)
}
pub(crate) type Exp<'a> = Option<Option<&'a (String, i64)>>;
pub(crate) type OptS<'a> = Option<&'a str>;
type Target<'a> = (ShareTargetKind, &'a str, SharePermission, bool);
type ShareRes = Result<(TeamShare, i64)>;
type Up = UpsertShareInput;
type Rev = Result<RevokedExternalTurns>;
type MutOut<T> = Result<(T, i64, RevokedExternalTurns, bool)>;
pub(crate) const SHARE_REQ_SQL: &str = "SELECT thread_id,id FROM requests WHERE json_extract(body,'$.caller.kind')='external_team' AND json_extract(body,'$.state')!='completed' AND json_extract(body,'$.caller.shareId')=?1 UNION SELECT thread_id,id FROM requests WHERE json_extract(body,'$.externalTeamCaller') IS NOT NULL AND COALESCE(json_extract(body,'$.outcome'),'') NOT IN ('replied','retired') AND json_extract(body,'$.externalTeamCaller.shareId')=?1";
const PEER_REQ_SQL: &str = "SELECT thread_id,id FROM requests WHERE json_extract(body,'$.caller.kind')='external_team' AND json_extract(body,'$.state')!='completed' AND json_extract(body,'$.caller.peerId')=?1 UNION SELECT thread_id,id FROM requests WHERE json_extract(body,'$.externalTeamCaller') IS NOT NULL AND COALESCE(json_extract(body,'$.outcome'),'') NOT IN ('replied','retired') AND json_extract(body,'$.externalTeamCaller.peerId')=?1";

struct JoinLeaseDrop {
    lease: Option<super::peers_config::PairJoinGuard>,
    core: Core,
}
impl Drop for JoinLeaseDrop {
    fn drop(&mut self) {
        self.lease.take();
        crate::phones::configure(&self.core);
    }
}
fn hold_join_lease(core: &Core) -> JoinLeaseDrop {
    JoinLeaseDrop {
        lease: Some(shared_offers(&core.state.root).begin_join()),
        core: core.clone(),
    }
}

pub(crate) fn ro<T>(c: &Core, f: impl FnOnce(&TeamSharingDb) -> Result<T>) -> Result<Option<T>> {
    let db = TeamSharingDb::open_if_exists_read_only(&c.state.root)?;
    db.map(|d| f(&d)).transpose()
}
pub(crate) fn sharing_on(c: &Core) -> bool {
    c.state.config.lock().team_sharing.iroh_enabled != Some(false)
}
pub(crate) fn share_out((share, ver): (TeamShare, i64)) -> Value {
    json!({"share": share, "shareSetVersion": ver})
}
pub(crate) fn non_empty<'a>(s: &'a str, k: &str) -> Result<&'a str> {
    let s = s.trim();
    ensure!(!s.is_empty(), "{k} required");
    Ok(s)
}
pub(crate) fn validate_target(st: &Store, w: OptS<'_>, t: Target<'_>) -> Result<(String, String)> {
    let (k, id, p, exact) = (t.0, non_empty(t.1, "targetId")?, t.2, t.3);
    let allow = match w {
        Some(w) => crate::modules::readable_threads(st, w)?,
        None => None,
    };
    if k == ShareTargetKind::Warp {
        ensure!(allow.is_none(), "Restricted sessions cannot share warps");
        let w = if exact {
            st.warp(id)?
        } else {
            st.resolve_warp(id)?
        };
        ensure!(w.shared_host.is_none(), "Cannot share shared-host warp");
        return Ok((w.id, w.name));
    }
    let t = st.thread(id)?;
    ensure!(allow.is_none_or(|a| a.contains(&t.id)), "Thread not found");
    if let Some(w) = w {
        crate::modules::allow_thread_read(st, w, &t.id)?;
    }
    ensure!(st.owns(&t) && t.moved_to.is_none(), "Thread not owned here");
    preflight_share_thread_with_store(st, &t)?;
    let cap = t.delegate && p == SharePermission::Write;
    ensure!(!cap, "Delegate threads are read-only externally");
    Ok((t.id, t.title))
}
pub(crate) fn cancel_reqs(st: &mut Store, sid: &str, sh: Option<&TeamShare>) -> Rev {
    cancel_reqs_sql(st, SHARE_REQ_SQL, sid, sh)
}
fn cancel_peer_reqs(st: &mut Store, pid: &str) -> Rev {
    cancel_reqs_sql(st, PEER_REQ_SQL, pid, None)
}
fn cancel_reqs_sql(st: &mut Store, sql: &str, key: &str, sh: Option<&TeamShare>) -> Rev {
    let mut rev = RevokedExternalTurns::default();
    let pairs: Vec<(String, String)> = st
        .conn
        .prepare(sql)?
        .query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (tid, rid) in pairs {
        let Some(m) = st.external_team_caller_for_request(&tid, &rid)? else {
            continue;
        };
        let th = st.find_thread(&tid)?;
        let ok = sh.is_some_and(|sh| {
            let id = ExternalCallerIdentity::from_stored_caller(&m.caller);
            let wr = sh.permission == SharePermission::Write && !sh.writes_paused;
            let ok_t = |t: &Thread| {
                !t.delegate
                    && st.owns(t)
                    && t.moved_to.is_none()
                    && share_covers_thread(sh, t)
                    && preflight_share_thread_with_store(st, t).is_ok()
            };
            wr && share_admits_caller(sh, &id) && th.as_ref().is_some_and(ok_t)
        });
        if m.outcome.as_deref() != Some("canceled") && ok {
            continue;
        }
        let cur = th.and_then(|t| t.request_id);
        let run = cur.as_deref() == Some(&rid) && st.is_running_external_team_turn(&tid)?;
        let _ = st.cancel_external_team_request_by_id(&tid, &rid)?;
        if !rev.affected_threads.contains(&tid) {
            rev.affected_threads.push(tid.clone());
        }
        if run {
            rev.running_external.push((tid, rid));
        }
    }
    Ok(rev)
}
async fn mutate<T>(c: &Core, f: impl FnOnce(&mut Store, bool) -> MutOut<T>) -> Result<(T, i64)> {
    let (val, ver, rev, emit) = {
        let (_g, on) = (lock_share_mutations(), sharing_on(c));
        f(&mut c.state.store.lock(), on)?
    };
    if emit {
        if !rev.is_empty() {
            finish_revoked_external_turns(c, &rev).await;
        }
        crate::phones::configure(c);
        let _ = c.emit(EVENT, json!({"shareSetVersion": ver}));
    }
    Ok((val, ver))
}
pub(crate) fn sync_share_fence(c: &Core) -> Result<()> {
    let res = (|| -> Result<bool> {
        let (_g, mut st) = (lock_share_mutations(), c.state.store.lock());
        let now = chrono::Utc::now().timestamp_millis();
        let (on, hosted_out) = ro(c, |d| {
            Ok((
                d.requires_active_share_fence()?,
                d.has_pending_hosted_request_routes(now)?,
            ))
        })?
        .unwrap_or((false, false));
        set_fence_durable(&mut st, on)?;
        set_hosted_outbound_fence_durable(&mut st, hosted_out)?;
        Ok(hosted_out)
    })();
    if !matches!(res, Ok(false)) {
        super::iroh_transport::schedule_hosted_fence_reconcile(c);
    }
    res.map(|_| ())
}
pub(crate) async fn upsert_live(c: &Core, w: OptS<'_>, mut up: Up, exp: Exp<'_>) -> ShareRes {
    let exact = exp.is_some();
    let exp = exp.map(|o| o.map(|(id, v)| (id.as_str(), *v)));
    let (s, ver) = mutate(c, |st, on| {
        ensure!(on, "Team sharing is turned off");
        ensure!(
            !is_team_clearing(&c.state.root),
            "Team sharing is clearing local history"
        );
        let tgt = (up.target_kind, up.target_id.as_str(), up.permission, exact);
        up.target_id = validate_target(st, w, tgt)?.0;
        if up.host_ids.is_empty() {
            up.host_ids.push(c.state.host.clone());
        }
        let mut db = TeamSharingDb::open(&c.state.root, &c.state.host)?;
        if up.audience_kind != AudienceKind::Peers
            && let Some(reason) = db.pending_host_clear_error()?
        {
            bail!("{reason}");
        }
        set_fence_durable(st, true)?;
        #[cfg(test)]
        test_hook("before_sidecar_upsert", &up.target_id);
        let s = db.upsert_if(up, exp).inspect_err(|_| {
            let _ = set_fence_durable(st, db.requires_active_share_fence().unwrap_or(true));
        })?;
        let (ver, rev) = (db.share_set_version()?, cancel_reqs(st, &s.id, Some(&s))?);
        Ok((s, ver, rev, true))
    })
    .await?;
    spawn_target_sync(c, s.target_kind, s.target_id.clone());
    Ok((s, ver))
}
const DIRECTORY_MUTATION_TIMEOUT: Duration = Duration::from_secs(10);
type DirTargetKey = (std::path::PathBuf, ShareTargetKind, String);
static DIRECTORY_TARGET_LOCKS: std::sync::LazyLock<
    Mutex<std::collections::HashMap<DirTargetKey, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(Default::default);
static DIRECTORY_HOST_CLEAR_LOCKS: std::sync::LazyLock<
    Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(Default::default);
static TEAM_CLEARING_FENCES: std::sync::LazyLock<Mutex<std::collections::HashMap<PathBuf, usize>>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) struct TeamClearingFence(PathBuf);

impl Drop for TeamClearingFence {
    fn drop(&mut self) {
        let mut map = TEAM_CLEARING_FENCES.lock();
        if let Some(n) = map.get_mut(&self.0) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                map.remove(&self.0);
            }
        }
    }
}

pub(crate) fn enter_team_clearing_fence(root: &Path) -> TeamClearingFence {
    *TEAM_CLEARING_FENCES
        .lock()
        .entry(root.to_path_buf())
        .or_insert(0) += 1;
    TeamClearingFence(root.to_path_buf())
}

pub(super) fn is_team_clearing(root: &Path) -> bool {
    TEAM_CLEARING_FENCES.lock().get(root).copied().unwrap_or(0) > 0
}

pub(super) async fn drain_directory_target_locks(root: &Path) {
    let locks: Vec<std::sync::Arc<tokio::sync::Mutex<()>>> = DIRECTORY_TARGET_LOCKS
        .lock()
        .iter()
        .filter(|((r, _, _), _)| r == root)
        .map(|(_, l)| l.clone())
        .collect();
    for lock in locks {
        let _guard = lock.lock().await;
    }
}

pub(super) fn directory_host_clear_lock(root: &Path) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let mut map = DIRECTORY_HOST_CLEAR_LOCKS.lock();
    map.retain(|_, v| std::sync::Arc::strong_count(v) > 1);
    map.entry(root.to_path_buf()).or_default().clone()
}
#[cfg(test)]
pub(super) fn test_directory_target_lock(
    c: &Core,
    tk: ShareTargetKind,
    tid: &str,
) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    directory_target_lock(c, tk, tid)
}

#[cfg(test)]
pub(super) fn test_request_directory_reconcile(c: &Core) {
    request_directory_reconcile(c);
}

fn directory_target_lock(
    c: &Core,
    tk: ShareTargetKind,
    tid: &str,
) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let key = (c.state.root.clone(), tk, tid.to_owned());
    let mut map = DIRECTORY_TARGET_LOCKS.lock();
    map.retain(|_, v| std::sync::Arc::strong_count(v) > 1);
    map.entry(key).or_default().clone()
}
/// Background directory reconciliation interval (5 minutes: 3 refresh opportunities
/// inside the 15-minute `HOSTED_POLICY_FRESHNESS_MS` fail-closed window).
pub const DIRECTORY_RECONCILE_INTERVAL: Duration = Duration::from_secs(5 * 60);
const DIRECTORY_RECONCILE_BACKOFF_MIN: Duration = Duration::from_secs(10);
const DIRECTORY_RECONCILE_BACKOFF_MAX: Duration = Duration::from_secs(5 * 60);
const DIRECTORY_BG_FLUSH_MAX_TARGETS: usize = 8;
const DIRECTORY_BG_FLUSH_MAX_WALL: Duration = Duration::from_secs(20);

struct ReconcileHandle {
    id: u64,
    state: Weak<crate::app::State>,
    wake: watch::Sender<u64>,
    recheck: watch::Sender<u64>,
    stop: watch::Sender<bool>,
}

static NEXT_RECONCILE_WORKER_ID: AtomicU64 = AtomicU64::new(1);
static DIRECTORY_RECONCILE_WORKERS: LazyLock<Mutex<HashMap<(PathBuf, String), ReconcileHandle>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static DIRECTORY_RECONCILE_DONE: LazyLock<Mutex<HashMap<PathBuf, watch::Sender<u64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Subscribes to per-root notifications emitted each time a background directory reconcile
/// tick completes (for deterministic, sleep-free synchronization in integration tests).
pub fn subscribe_directory_reconcile_done(root: &Path) -> watch::Receiver<u64> {
    let mut map = DIRECTORY_RECONCILE_DONE.lock();
    map.retain(|_, tx| tx.receiver_count() > 0);
    map.entry(root.to_path_buf())
        .or_insert_with(|| watch::channel(0_u64).0)
        .subscribe()
}

fn notify_directory_reconcile_done(root: &Path) {
    let mut map = DIRECTORY_RECONCILE_DONE.lock();
    if let Some(tx) = map.get(root) {
        if tx.receiver_count() > 0 {
            tx.send_modify(|n| *n = n.wrapping_add(1));
        } else {
            map.remove(root);
        }
    }
}

/// Stops any running background directory reconcile worker for `root`.
pub fn stop_directory_reconcile_workers_for_root(root: &Path) {
    let mut map = DIRECTORY_RECONCILE_WORKERS.lock();
    map.retain(|(r, _), h| {
        if r == root {
            let _ = h.stop.send(true);
            false
        } else {
            true
        }
    });
}

fn initial_reconcile_wait(root: &Path) -> Duration {
    let Some(db) = TeamSharingDb::open_if_exists_read_only(root).ok().flatten() else {
        return Duration::ZERO;
    };
    if db.pending_host_clear().ok().flatten().is_some() {
        return Duration::ZERO;
    }
    let last_sync = db.directory_last_sync_ms().unwrap_or(0);
    if last_sync <= 0 {
        return Duration::ZERO;
    }
    let elapsed_ms = chrono::Utc::now()
        .timestamp_millis()
        .saturating_sub(last_sync);
    let interval_ms = DIRECTORY_RECONCILE_INTERVAL.as_millis() as i64;
    if elapsed_ms < 0 || elapsed_ms >= interval_ms {
        Duration::ZERO
    } else {
        Duration::from_millis((interval_ms - elapsed_ms) as u64)
    }
}

/// Pure in-memory check (no SQLite / disk I/O): safe under `DIRECTORY_RECONCILE_WORKERS`
/// and inside synchronous `sign_ins` / `config` callbacks.
fn directory_worker_wanted_in_memory(c: &Core) -> bool {
    super::sharing_enabled(c)
        && c.state.config.lock().team_sharing.hosted_directory_enabled
        && !directories().is_empty()
}

async fn flush_pending_host_clear(
    c: &Core,
    avail: &[std::sync::Arc<dyn TeamDirectory>],
    stop: Option<&watch::Receiver<bool>>,
) -> Result<bool> {
    let root = c.state.root.clone();
    let has_pending = tokio::task::spawn_blocking(move || {
        TeamSharingDb::open_if_exists_read_only(&root)?
            .and_then(|db| db.pending_host_clear().transpose())
            .transpose()
    })
    .await
    .context("joining pending host clear check")??;
    if has_pending.is_none() {
        return Ok(false);
    }
    let lock = directory_host_clear_lock(&c.state.root);
    let _guard = lock.lock().await;
    if stop.is_some_and(stop_signaled) {
        return Ok(false);
    }
    let root = c.state.root.clone();
    let pending = tokio::task::spawn_blocking(move || {
        TeamSharingDb::open_if_exists_read_only(&root)?
            .and_then(|db| db.pending_host_clear().transpose())
            .transpose()
    })
    .await
    .context("joining pending host clear reload")??;
    let Some((host_id, clear_seq)) = pending else {
        return Ok(false);
    };
    let mut handled: Option<super::HostClearOutcome> = None;
    for dir in avail {
        if stop.is_some_and(stop_signaled) {
            return Ok(false);
        }
        if let Some(outcome) = dir.clear_host(c, &host_id, clear_seq).await? {
            handled = Some(match handled {
                Some(prev) => super::HostClearOutcome {
                    applied_seq: prev.applied_seq.max(outcome.applied_seq),
                    server_clear_seq: prev.server_clear_seq.max(outcome.server_clear_seq),
                    already_applied: prev.already_applied && outcome.already_applied,
                },
                None => outcome,
            });
        }
    }
    let Some(outcome) = handled else {
        anyhow::bail!("No hosted team directory handled pending host clear");
    };
    let root = c.state.root.clone();
    let (acked, still_pending) = tokio::task::spawn_blocking(move || -> Result<(bool, bool)> {
        let _g = lock_share_mutations();
        match TeamSharingDb::open_if_exists(&root)? {
            Some(mut db) => {
                let ok = db.ack_host_clear(outcome.applied_seq, outcome.server_clear_seq)?;
                let rem = !ok && db.pending_host_clear()?.is_some();
                Ok((ok, rem))
            }
            None => Ok((true, false)),
        }
    })
    .await
    .context("joining host clear ack")??;
    if still_pending {
        anyhow::bail!("A newer local host clear is still pending");
    }
    if acked {
        let _ = sync_share_fence(c);
    }
    Ok(acked)
}

async fn available_directories_async(c: &Core) -> Vec<std::sync::Arc<dyn TeamDirectory>> {
    let core = c.clone();
    tokio::task::spawn_blocking(move || {
        directories()
            .into_iter()
            .filter(|d| d.is_available(&core))
            .collect()
    })
    .await
    .unwrap_or_default()
}

fn sync_directory_reconcile_worker_inner(c: &Core, immediate: bool) {
    let key = (c.state.root.clone(), c.state.host.clone());
    let mut map = DIRECTORY_RECONCILE_WORKERS.lock();
    map.retain(|_, h| {
        if h.state.strong_count() > 0 {
            true
        } else {
            let _ = h.stop.send(true);
            false
        }
    });
    if !directory_worker_wanted_in_memory(c) {
        if let Some(existing) = map.remove(&key) {
            let _ = existing.stop.send(true);
        }
        return;
    }
    if let Some(existing) = map.get(&key) {
        if existing
            .state
            .upgrade()
            .is_some_and(|s| Arc::ptr_eq(&s, &c.state))
        {
            existing.recheck.send_modify(|g| *g = g.wrapping_add(1));
            if immediate {
                existing.wake.send_modify(|g| *g = g.wrapping_add(1));
            }
            return;
        }
        let _ = existing.stop.send(true);
        map.remove(&key);
    }
    let id = NEXT_RECONCILE_WORKER_ID.fetch_add(1, Ordering::Relaxed);
    let (wake_tx, wake_rx) = watch::channel(0_u64);
    let (recheck_tx, recheck_rx) = watch::channel(0_u64);
    let (stop_tx, stop_rx) = watch::channel(false);
    let weak = c.downgrade();
    map.insert(
        key.clone(),
        ReconcileHandle {
            id,
            state: Arc::downgrade(&c.state),
            wake: wake_tx,
            recheck: recheck_tx,
            stop: stop_tx,
        },
    );
    drop(map);
    c.runtime().spawn(run_directory_reconcile_loop(
        id, weak, key, immediate, wake_rx, recheck_rx, stop_rx,
    ));
}

/// Starts or stops the per-daemon background directory reconciliation worker to match
/// current `hosted_directory_enabled` and registered directories. Strictly in-memory
/// (uses `c.runtime().spawn`, zero SQLite I/O under locks or sync callbacks).
pub fn sync_directory_reconcile_worker(c: &Core) {
    sync_directory_reconcile_worker_inner(c, false);
}

pub(crate) fn request_directory_reconcile(c: &Core) {
    sync_directory_reconcile_worker_inner(c, true);
}

fn stop_signaled(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

fn try_exit_worker(
    id: u64,
    key: &(PathBuf, String),
    weak: &crate::app::WeakCore,
    stop: &watch::Receiver<bool>,
) -> bool {
    let mut map = DIRECTORY_RECONCILE_WORKERS.lock();
    let keep = !stop_signaled(stop)
        && map.get(key).is_some_and(|cur| cur.id == id)
        && weak
            .upgrade()
            .is_some_and(|c| directory_worker_wanted_in_memory(&c));
    if keep {
        return false;
    }
    if map.get(key).is_some_and(|cur| cur.id == id) {
        map.remove(key);
    }
    true
}

async fn run_directory_reconcile_loop(
    id: u64,
    weak: crate::app::WeakCore,
    key: (PathBuf, String),
    immediate: bool,
    mut wake_rx: watch::Receiver<u64>,
    mut recheck_rx: watch::Receiver<u64>,
    mut stop: watch::Receiver<bool>,
) {
    let initial_wait = if immediate {
        Duration::ZERO
    } else {
        let root = key.0.clone();
        tokio::task::spawn_blocking(move || initial_reconcile_wait(&root))
            .await
            .unwrap_or(Duration::ZERO)
    };
    if stop_signaled(&stop) {
        let mut map = DIRECTORY_RECONCILE_WORKERS.lock();
        if map.get(&key).is_some_and(|cur| cur.id == id) {
            map.remove(&key);
        }
        return;
    }
    let mut next_wait: Option<Duration> = Some(initial_wait);
    let mut backoff: Option<Duration> = None;
    let mut flush_cursor: usize = 0;
    loop {
        if stop_signaled(&stop) {
            break;
        }
        let mut recheck_only = false;
        if let Some(wait) = backoff {
            // Drain any pending wake/recheck before sleeping so outage backoff cannot be bypassed.
            let _ = wake_rx.borrow_and_update();
            let _ = recheck_rx.borrow_and_update();
            tokio::select! {
                biased;
                res = stop.changed() => {
                    if res.is_err() || *stop.borrow() {
                        break;
                    }
                    continue;
                }
                () = tokio::time::sleep(wait) => {}
            }
        } else {
            let sleep_dur = next_wait.take().unwrap_or(DIRECTORY_RECONCILE_INTERVAL);
            if !sleep_dur.is_zero() && !wake_rx.has_changed().unwrap_or(false) {
                tokio::select! {
                    biased;
                    res = stop.changed() => {
                        if res.is_err() || *stop.borrow() {
                            break;
                        }
                        continue;
                    }
                    res = wake_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                    }
                    res = recheck_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                        recheck_only = true;
                    }
                    () = tokio::time::sleep(sleep_dur) => {}
                }
            }
        }
        if stop_signaled(&stop) {
            break;
        }
        if !recheck_only {
            let _ = wake_rx.borrow_and_update();
        }
        let Some(core) = weak.upgrade() else {
            if try_exit_worker(id, &key, &weak, &stop) {
                break;
            }
            next_wait = Some(Duration::ZERO);
            continue;
        };
        if !directory_worker_wanted_in_memory(&core) {
            if try_exit_worker(id, &key, &weak, &stop) {
                break;
            }
            next_wait = Some(Duration::ZERO);
            continue;
        }
        // Snapshot `recheck_rx` before `is_available` so a sign-in or availability change
        // racing `spawn_blocking` is never lost if we park below.
        let _ = recheck_rx.borrow_and_update();
        let avail = available_directories_async(&core).await;
        if stop_signaled(&stop) {
            break;
        }
        if avail.is_empty() {
            // Release strong `Core` before parking so dropping a signed-out / reauth-blocked
            // daemon frees its state/DB handles and allows stale-worker pruning.
            drop(core);
            backoff = None;
            let mut woke_immediate = false;
            let parked_stop = loop {
                if stop_signaled(&stop) {
                    break true;
                }
                if wake_rx.has_changed().unwrap_or(false) {
                    let _ = wake_rx.borrow_and_update();
                    woke_immediate = true;
                } else if !recheck_rx.has_changed().unwrap_or(false) {
                    tokio::select! {
                        biased;
                        res = stop.changed() => {
                            if res.is_err() || *stop.borrow() {
                                break true;
                            }
                            continue;
                        }
                        res = wake_rx.changed() => {
                            if res.is_err() {
                                break true;
                            }
                            woke_immediate = true;
                        }
                        res = recheck_rx.changed() => {
                            if res.is_err() {
                                break true;
                            }
                        }
                    }
                }
                if stop_signaled(&stop) {
                    break true;
                }
                let Some(core) = weak.upgrade() else {
                    if try_exit_worker(id, &key, &weak, &stop) {
                        break true;
                    }
                    continue;
                };
                if !directory_worker_wanted_in_memory(&core) {
                    if try_exit_worker(id, &key, &weak, &stop) {
                        break true;
                    }
                    continue;
                }
                let _ = recheck_rx.borrow_and_update();
                let avail_now = available_directories_async(&core).await;
                drop(core);
                if stop_signaled(&stop) {
                    break true;
                }
                if !avail_now.is_empty() {
                    break false;
                }
            };
            if parked_stop {
                break;
            }
            if woke_immediate {
                next_wait = Some(Duration::ZERO);
            } else {
                let root = key.0.clone();
                let w = tokio::task::spawn_blocking(move || initial_reconcile_wait(&root))
                    .await
                    .unwrap_or(Duration::ZERO);
                if stop_signaled(&stop) {
                    break;
                }
                next_wait = Some(w);
            }
            continue;
        }
        if recheck_only {
            let root = key.0.clone();
            let w = tokio::task::spawn_blocking(move || initial_reconcile_wait(&root))
                .await
                .unwrap_or(Duration::ZERO);
            if stop_signaled(&stop) {
                break;
            }
            if !w.is_zero() {
                next_wait = Some(w);
                continue;
            }
        }
        // Phase 0: drain any pending offline host clear BEFORE syncing snapshots or flushing
        // local mutations so stale shares never resurrect and hosted access stays fail-closed
        // until the coordinator confirms the clear.
        let mut sync_ok = true;
        if let Err(err) = flush_pending_host_clear(&core, &avail, Some(&stop)).await {
            tracing::warn!(error = %format!("{err:#}"), "background team directory host clear deferred");
            sync_ok = false;
        }
        if stop_signaled(&stop) {
            break;
        }
        // Snapshot sync runs FIRST after host-clear check so stalled queued local mutations can
        // never starve policy freshness or delay remote revocations/pauses.
        if sync_ok {
            for dir in &avail {
                if stop_signaled(&stop) {
                    break;
                }
                if let Err(err) = dir.sync_now(&core).await {
                    tracing::warn!(directory = dir.id(), error = %format!("{err:#}"), "background team directory reconcile deferred");
                    sync_ok = false;
                }
            }
        }
        if stop_signaled(&stop) {
            break;
        }
        if sync_ok {
            match flush_pending_directory_mutations_bounded(
                &core,
                Some((
                    DIRECTORY_BG_FLUSH_MAX_TARGETS,
                    DIRECTORY_BG_FLUSH_MAX_WALL,
                    &mut flush_cursor,
                )),
                Some(&stop),
            )
            .await
            {
                Ok((any_acked, flush_err)) => {
                    if let Some(err) = flush_err {
                        tracing::warn!(error = %format!("{err:#}"), "background team directory mutation flush deferred");
                    }
                    if any_acked && !stop_signaled(&stop) {
                        for dir in &avail {
                            if stop_signaled(&stop) {
                                break;
                            }
                            if let Err(err) = dir.sync_now(&core).await {
                                tracing::warn!(directory = dir.id(), error = %format!("{err:#}"), "trailing background team directory reconcile deferred");
                                sync_ok = false;
                            }
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %format!("{err:#}"), "background team directory mutation flush deferred");
                }
            }
        }
        if stop_signaled(&stop) {
            break;
        }
        if sync_ok {
            backoff = None;
        } else {
            if !directory_worker_wanted_in_memory(&core) && try_exit_worker(id, &key, &weak, &stop)
            {
                break;
            }
            let still_avail = available_directories_async(&core).await;
            if stop_signaled(&stop) {
                break;
            }
            if still_avail.is_empty() {
                backoff = None;
                next_wait = Some(Duration::ZERO);
                notify_directory_reconcile_done(&key.0);
                continue;
            }
            let next = backoff
                .map_or(DIRECTORY_RECONCILE_BACKOFF_MIN, |b| b.saturating_mul(2))
                .min(DIRECTORY_RECONCILE_BACKOFF_MAX);
            backoff = Some(next);
        }
        notify_directory_reconcile_done(&key.0);
    }
    let mut map = DIRECTORY_RECONCILE_WORKERS.lock();
    if map.get(&key).is_some_and(|cur| cur.id == id) {
        map.remove(&key);
    }
}

fn spawn_target_sync(c: &Core, tk: ShareTargetKind, tid: String) {
    if !c.state.config.lock().team_sharing.hosted_directory_enabled {
        return;
    }
    let core = c.clone();
    c.runtime().spawn(async move {
        match sync_target_pending(&core, tk, &tid).await {
            Ok(true) => request_directory_reconcile(&core),
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(error = %format!("{err:#}"), "background team directory sync deferred");
            }
        }
    });
}
/// Durably claims (for upserts) and publishes any pending hosted directory mutation for
/// `(tk, tid)` serialized per target with a bounded timeout, acknowledging ONLY when every
/// available directory succeeds AND at least one publishing directory returns `Some(ack)`.
/// Returns `Ok(true)` when a mutation was acknowledged, `Ok(false)` when nothing was sent,
/// and `Err` on persistence, publication, or timeout failures so explicit sync never masks them.
async fn sync_target_pending(c: &Core, tk: ShareTargetKind, tid: &str) -> Result<bool> {
    if !c.state.config.lock().team_sharing.hosted_directory_enabled
        || is_team_clearing(&c.state.root)
    {
        return Ok(false);
    }
    let target_lock = directory_target_lock(c, tk, tid);
    let _target_guard = target_lock.lock().await;
    if is_team_clearing(&c.state.root) {
        return Ok(false);
    }
    let dirs: Vec<_> = directories()
        .into_iter()
        .filter(|d| d.is_available(c))
        .collect();
    if dirs.is_empty() {
        return Ok(false);
    }
    let claimed = {
        let _g = lock_share_mutations();
        let Some(mut db) = TeamSharingDb::open_if_exists(&c.state.root)? else {
            return Ok(false);
        };
        let Some(p) = db.directory_pending_state(tk, tid)? else {
            return Ok(false);
        };
        let share_opt = db.get_share_by_target(tk, tid)?;
        let op = match (share_opt, p.pending_kind.as_str()) {
            (Some(s), "pause") if s.audience_kind != AudienceKind::Peers => {
                let share_id = if p.remote_share_id.is_empty() {
                    s.id
                } else {
                    p.remote_share_id
                };
                Some(DirectoryShareMutation::Pause {
                    share_id,
                    writes_paused: s.writes_paused,
                    expected_version: (!s.writes_paused).then_some(p.expected_version).flatten(),
                })
            }
            (Some(s), _) if s.audience_kind != AudienceKind::Peers => {
                if db.claim_directory_publish(tk, tid, p.pending_gen)? {
                    Some(DirectoryShareMutation::Upsert {
                        share: s,
                        title: String::new(),
                        summary: String::new(),
                        expected_version: p.expected_version,
                    })
                } else {
                    None
                }
            }
            // Pending revoke without a confirmed server share ID waits for `/shares/mine`
            // snapshot reconciliation to either supply the real server ID (lost create ACK)
            // or confirm absence (failed first publish), never sending a guaranteed-404 local UUID.
            (_, "revoke") if p.remote_share_id.is_empty() => None,
            (_, "revoke") => Some(DirectoryShareMutation::Revoke {
                share_id: p.remote_share_id,
            }),
            _ => None,
        };
        op.map(|op| (p.pending_gen, op))
    };
    let Some((pgen, mut op)) = claimed else {
        return Ok(false);
    };
    if let DirectoryShareMutation::Upsert { ref mut title, .. } = op {
        let st = c.state.reader.lock();
        *title = if tk == ShareTargetKind::Thread {
            st.find_thread(tid).ok().flatten().map(|t| t.title)
        } else {
            st.warp(tid).ok().map(|w| w.name)
        }
        .unwrap_or_default();
    }
    let op_kind = match &op {
        DirectoryShareMutation::Upsert { .. } => "upsert",
        DirectoryShareMutation::Pause { .. } => "pause",
        DirectoryShareMutation::Revoke { .. } => "revoke",
    };
    let (mut first_err, mut ack) = (None, None);
    for dir in dirs {
        match tokio::time::timeout(
            DIRECTORY_MUTATION_TIMEOUT,
            dir.sync_share_mutation(c, op.clone()),
        )
        .await
        {
            Ok(Ok(Some(a))) => ack = Some(a),
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                tracing::warn!(directory = dir.id(), error = %format!("{err:#}"), "team directory mutation sync failed");
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
            Err(_) => {
                tracing::warn!(
                    directory = dir.id(),
                    "team directory mutation sync timed out"
                );
                if first_err.is_none() {
                    first_err = Some(anyhow::anyhow!(
                        "Team directory {} mutation sync timed out",
                        dir.id()
                    ));
                }
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    if let Some(ack) = ack {
        let _g = lock_share_mutations();
        if let Some(mut db) = TeamSharingDb::open_if_exists(&c.state.root)? {
            db.ack_directory_local_pending(tk, tid, pgen, Some(&ack), op_kind)?;
        }
        return Ok(true);
    }
    Ok(false)
}
async fn flush_pending_directory_mutations(c: &Core) -> Result<bool> {
    let (any_acked, first_err) = flush_pending_directory_mutations_bounded(c, None, None).await?;
    match first_err {
        Some(err) => Err(err),
        None => Ok(any_acked),
    }
}

async fn flush_pending_directory_mutations_bounded(
    c: &Core,
    limit: Option<(usize, Duration, &mut usize)>,
    stop: Option<&watch::Receiver<bool>>,
) -> Result<(bool, Option<anyhow::Error>)> {
    let mut targets: Vec<(ShareTargetKind, String)> = {
        let _g = lock_share_mutations();
        match TeamSharingDb::open_if_exists(&c.state.root)? {
            Some(mut db) => {
                db.enqueue_untracked_directory_shares()?;
                db.list_pending_directory_sync()?
                    .into_iter()
                    .map(|p| (p.target_kind, p.target_id))
                    .collect()
            }
            None => Vec::new(),
        }
    };
    let (max_n, max_wall, cursor) = match limit {
        Some((n, w, cur)) => (Some(n), Some(w), Some(cur)),
        None => (None, None, None),
    };
    if let Some(cur) = cursor.as_deref()
        && !targets.is_empty()
    {
        let rot = *cur % targets.len();
        targets.rotate_left(rot);
    }
    let started = tokio::time::Instant::now();
    let (mut any_acked, mut first_err, mut attempted) = (false, None, 0usize);
    for (tk, tid) in targets {
        if stop.is_some_and(stop_signaled) {
            break;
        }
        if max_n.is_some_and(|n| attempted >= n) {
            break;
        }
        let step_res = if let Some(budget) = max_wall {
            let Some(rem) = budget.checked_sub(started.elapsed()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, sync_target_pending(c, tk, &tid)).await {
                Ok(res) => res,
                Err(_) => {
                    if first_err.is_none() {
                        first_err = Some(anyhow::anyhow!(
                            "Background team directory mutation flush budget exceeded"
                        ));
                    }
                    attempted += 1;
                    break;
                }
            }
        } else {
            sync_target_pending(c, tk, &tid).await
        };
        attempted += 1;
        match step_res {
            Ok(acked) => any_acked |= acked,
            Err(err) if first_err.is_none() => first_err = Some(err),
            Err(_) => {}
        }
    }
    if let Some(cur) = cursor
        && attempted > 0
    {
        *cur = cur.wrapping_add(attempted);
    }
    Ok((any_acked, first_err))
}
pub(crate) async fn revoke_live(c: &Core, sid: &str) -> Result<(Option<ShareRevocation>, i64)> {
    let sid = non_empty(sid, "id")?;
    let (r, ver) = mutate(c, |st, _| {
        ensure!(
            !is_team_clearing(&c.state.root),
            "Team sharing is clearing local history"
        );
        let Some(mut db) = TeamSharingDb::open_if_exists(&c.state.root)? else {
            return Ok((None, 0, Default::default(), false));
        };
        let (r, ver) = (db.revoke_share(sid)?, db.share_set_version()?);
        #[cfg(test)]
        test_hook("before_fence_lower", sid);
        set_fence_durable(st, db.requires_active_share_fence()?)?;
        let emit = r.is_some();
        let rev = if emit {
            cancel_reqs(st, sid, None)?
        } else {
            Default::default()
        };
        Ok((r, ver, rev, emit))
    })
    .await?;
    if let Some(ref rev) = r {
        spawn_target_sync(c, rev.target_kind, rev.target_id.clone());
    }
    Ok((r, ver))
}
pub(crate) async fn pause_live(c: &Core, sid: &str, paused: bool, exp: Option<i64>) -> ShareRes {
    let sid = non_empty(sid, "id")?;
    let (s, ver) = mutate(c, |st, on| {
        ensure!(paused || on, "Team sharing is turned off");
        ensure!(
            !is_team_clearing(&c.state.root),
            "Team sharing is clearing local history"
        );
        let mut db = TeamSharingDb::open_if_exists(&c.state.root)?.context("Share not found")?;
        let s = db.pause_if(sid, paused, exp)?.context("Share not found")?;
        let ver = db.share_set_version()?;
        let rev = cancel_reqs(st, sid, on.then_some(&s))?;
        Ok((s, ver, rev, true))
    })
    .await?;
    if s.audience_kind != AudienceKind::Peers {
        spawn_target_sync(c, s.target_kind, s.target_id.clone());
    }
    Ok((s, ver))
}
pub(crate) async fn handle(c: &Core, a: &Actor, sh: bool, m: &str, p: Value) -> Result<Value> {
    ensure!(*a == Actor::User, "Only the local user may manage sharing");
    let blk = sh || c.state.config.lock().shared_daemon.enabled || c.state.peers.is_shared();
    ensure!(!blk, "Team sharing is unavailable on a shared daemon");
    let str_p = |k| p[k].as_str().context(k);
    match m {
        "team.shares.list" => {
            let cfg = c.state.config.lock().team_sharing;
            let f = |d: &TeamSharingDb| {
                let (s, v) = (d.list_shares()?, d.share_set_version()?);
                Ok((s, v, d.applied_version()?))
            };
            let (s, v, a) = ro(c, f)?.unwrap_or_default();
            Ok(json!({"shareSetVersion": v, "appliedVersion": a, "shares": s, "config": cfg}))
        }
        "team.share.upsert" => {
            let up = serde_json::from_value(p)?;
            Ok(share_out(upsert_live(c, None, up, None).await?))
        }
        "team.share.revoke" => {
            let (r, v) = revoke_live(c, str_p("id")?).await?;
            Ok(json!({"revoked": r, "shareSetVersion": v}))
        }
        "team.share.pause_writes" => {
            let (id, paused) = (str_p("id")?, p["paused"].as_bool().context("paused")?);
            Ok(share_out(pause_live(c, id, paused, None).await?))
        }
        "team.thread.set_local_only" => {
            let id = str_p("threadId")?.to_owned();
            let enabled = p["localOnly"].as_bool().context("localOnly")?;
            let owner = {
                let st = c.state.store.lock();
                let t = st.thread(&id)?;
                let owns = st.owns(&t);
                (!owns).then_some(t.host).or(t.moved_to.map(|m| m.host))
            };
            if let Some(h) = owner {
                bail!("Thread {id} is owned by {h}; change local-only there");
            }
            let flag = LOCAL_ONLY_FLAG.into();
            let act = Action::SetFlag { id, flag, enabled };
            let out = Box::pin(crate::action::dispatch(c, Actor::User, act)).await?;
            if enabled && let Some(v) = ro(c, |d| d.share_set_version())? {
                let _ = c.emit(EVENT, json!({"shareSetVersion": v}));
            }
            Ok(out)
        }
        "team.metrics" => Ok(json!({
            "metrics": shared_metrics(&c.state.root).snapshot(),
        })),
        "team.directory.status" => {
            let dirs: Vec<_> = directories().into_iter().map(|d| d.status(c)).collect();
            Ok(json!({
                "hostedDirectoryEnabled": c.state.config.lock().team_sharing.hosted_directory_enabled,
                "directories": dirs,
            }))
        }
        "team.directory.sync" => {
            ensure!(
                c.state.config.lock().team_sharing.hosted_directory_enabled,
                "Hosted team directory is turned off"
            );
            ensure!(
                !is_team_clearing(&c.state.root),
                "Team sharing is clearing local history"
            );
            let metrics = shared_metrics(&c.state.root);
            let dirs: Vec<_> = directories()
                .into_iter()
                .filter(|d| d.is_available(c))
                .collect();
            if let Err(err) = flush_pending_host_clear(c, &dirs, None).await {
                metrics.record_directory_sync(false);
                return Err(err);
            }
            let pass1_err = flush_pending_directory_mutations(c).await.err();
            let (mut results, mut synced_ok, mut sync_err) = (Vec::new(), 0_u64, None);
            for dir in &dirs {
                match dir.sync_now(c).await {
                    Ok(st) => {
                        synced_ok += 1;
                        results.push(st);
                    }
                    Err(err) => {
                        metrics.record_directory_sync(false);
                        if sync_err.is_none() {
                            sync_err = Some(err);
                        }
                    }
                }
            }
            // Second pass flushes any pending revokes whose real server share ID was discovered
            // by `sync_now` (lost create ACK) AND retries any Pass-1 409 conflict whose
            // `expected_version` was just rebased by `sync_now`. If Pass 2 published new remote
            // mutations, pull one final snapshot so `team_shares.id` and `applied_version` are
            // immediately consistent with the Coordinator before returning success!
            let final_err = if let Some(err) = sync_err {
                Some(err)
            } else {
                match flush_pending_directory_mutations(c).await {
                    Err(err) => {
                        metrics.record_directory_sync(false);
                        Some(err)
                    }
                    Ok(true) => {
                        results.clear();
                        let mut post_err = None;
                        for dir in &dirs {
                            match dir.sync_now(c).await {
                                Ok(st) => results.push(st),
                                Err(err) => {
                                    metrics.record_directory_sync(false);
                                    if post_err.is_none() {
                                        post_err = Some(err);
                                    }
                                }
                            }
                        }
                        post_err
                    }
                    Ok(false) if pass1_err.is_some() && synced_ok == 0 => {
                        metrics.record_directory_sync(false);
                        pass1_err
                    }
                    Ok(false) => None,
                }
            };
            if let Some(err) = final_err {
                return Err(err);
            }
            for _ in 0..synced_ok {
                metrics.record_directory_sync(true);
            }
            if synced_ok > 0 {
                sync_directory_reconcile_worker(c);
            }
            Ok(json!({ "directories": results }))
        }
        "team.peers.list" => {
            let now = chrono::Utc::now().timestamp_millis();
            let peers = TeamPeersConfig::load_for_host(&c.state.root, &c.state.host)?.peers;
            let pending = shared_offers(&c.state.root).pending(now);
            let cfg = c.state.config.lock().team_sharing;
            Ok(json!({
                "peers": peers,
                "pendingAttempt": pending,
                "irohActive": team_iroh_wanted(c),
                "config": cfg,
                "metrics": shared_metrics(&c.state.root).snapshot(),
            }))
        }
        "team.peers.remove" => {
            let ep: EndpointId = non_empty(str_p("peerId")?, "peerId")?
                .parse()
                .context("Invalid peerId")?;
            let pid = ep.to_string();
            let (removed, rev, ver, wake_reaper) = {
                let (_g, mut st) = (lock_share_mutations(), c.state.store.lock());
                let mut cfg = TeamPeersConfig::load_for_host(&c.state.root, &c.state.host)?;
                let removed = cfg.remove(&pid);
                if removed {
                    cfg.save(&c.state.root, &c.state.host)?;
                }
                let (mut ver, mut wake_reaper) = (None, false);
                if let Some(mut db) = TeamSharingDb::open_if_exists(&c.state.root)? {
                    if db.remove_peer_acl_and_routes(&pid)? {
                        ver = Some(db.share_set_version()?);
                    }
                    let now = chrono::Utc::now().timestamp_millis();
                    if !db.has_pending_hosted_request_routes(now)? {
                        set_hosted_outbound_fence_durable(&mut st, false)?;
                        wake_reaper = true;
                    }
                }
                let rev = cancel_peer_reqs(&mut st, &pid)?;
                let _ = st.cancel_external_team_requests_for_peer(&pid)?;
                (removed, rev, ver, wake_reaper)
            };
            if wake_reaper {
                super::iroh_transport::wake_hosted_fence_reaper(&c.state.root);
            }
            if !rev.is_empty() {
                finish_revoked_external_turns(c, &rev).await;
            }
            shared_lines(&c.state.root).revoke(
                &ep,
                &Close::new(CloseCode::TEAM_REVOKED, "Teammate removed"),
            );
            evict_peer_in_all_transports(&c.state.root, &ep);
            crate::phones::configure(c);
            if let Some(v) = ver {
                let _ = c.emit(EVENT, json!({"shareSetVersion": v}));
            }
            Ok(json!({"removed": removed, "peerId": pid}))
        }
        "team.pair.start" => {
            ensure!(sharing_on(c), "Team sharing is turned off");
            let _start_lease = hold_join_lease(c);
            crate::phones::configure(c);
            let (ep, relays, addrs) =
                match crate::phone_endpoint::wait_for_team_endpoint_info(Duration::from_secs(3))
                    .await
                {
                    Some(info) => info,
                    None => {
                        let key = crate::iroh_key::load_or_create(&c.state.root, &c.state.host)?;
                        (
                            SecretKey::from_bytes(key.bytes()).public(),
                            Vec::new(),
                            Vec::new(),
                        )
                    }
                };
            let now = chrono::Utc::now().timestamp_millis();
            let offer =
                shared_offers(&c.state.root).start_offer(ep, relays, addrs, now, PAIR_OFFER_TTL)?;
            let uri = build_pair_uri(&ep, &offer.code, &offer.relays, &offer.addrs);
            let core_exp = c.clone();
            tokio::spawn(async move {
                tokio::time::sleep(PAIR_OFFER_TTL + Duration::from_millis(50)).await;
                crate::phones::configure(&core_exp);
            });
            Ok(json!({"offer": offer, "uri": uri}))
        }
        "team.pair.pending" => {
            let now = chrono::Utc::now().timestamp_millis();
            Ok(json!({"pending": shared_offers(&c.state.root).pending(now)}))
        }
        "team.pair.confirm" => {
            let attempt = non_empty(str_p("attemptId")?, "attemptId")?;
            let allow = p["allow"].as_bool().context("allow")?;
            let local_name = p["name"].as_str().unwrap_or(&c.state.host);
            let now = chrono::Utc::now().timestamp_millis();
            let (ep, peer_name) =
                shared_offers(&c.state.root).confirm_attempt(attempt, allow, local_name, now)?;
            Ok(json!({"allowed": allow, "peerId": ep.to_string(), "peerName": peer_name}))
        }
        "team.pair.cancel" => {
            let canceled = shared_offers(&c.state.root).cancel_offer();
            crate::phones::configure(c);
            Ok(json!({"canceled": canceled}))
        }
        "team.pair.join" => {
            ensure!(sharing_on(c), "Team sharing is turned off");
            let (ep, code, relays, addrs) = if let Some(uri) = p["uri"].as_str() {
                let d = parse_pair_uri(uri)?;
                (d.endpoint_id, d.code, d.relays, d.addrs)
            } else {
                let svec = |k: &str| {
                    p[k].as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                };
                (
                    non_empty(str_p("endpointId")?, "endpointId")?
                        .parse()
                        .context("Invalid endpointId")?,
                    non_empty(str_p("code")?, "code")?.to_owned(),
                    svec("relays"),
                    svec("addrs"),
                )
            };
            let my_name = p["name"].as_str().unwrap_or(&c.state.host).to_owned();
            let _join_guard = hold_join_lease(c);
            crate::phones::configure(c);
            if crate::phone_endpoint::dialer_for_team().is_none() {
                let _ = crate::phone_endpoint::wait_for_team_dialer(Duration::from_secs(10)).await;
            }
            let (_, my_relays, my_addrs) =
                crate::phone_endpoint::team_endpoint_info().unwrap_or((ep, Vec::new(), Vec::new()));
            let peer = shared_transport(c)
                .dial_pair(ep, relays, addrs, code, my_name, my_relays, my_addrs)
                .await?;
            Ok(json!({"peer": peer}))
        }
        other => bail!("Unknown team-sharing RPC: {other}"),
    }
}
