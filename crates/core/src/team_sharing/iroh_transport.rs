//! Outbound `river-pilot/team/1` client (`IrohTeamTransport`): 60-second idle-TTL
//! QUIC pool with atomic authorization/generation registration, sanitized transport
//! errors, `HelloAck` capability negotiation, deadline-bounded `ListGrants` share
//! listing, on-demand single-share `ListWarpThreads` member inspection, per-owner
//! `oss:<peer_id>` route isolation, brief-route caching, and [`ExternalTeamTransport`].

use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::stream::{FuturesUnordered, StreamExt};
use parking_lot::Mutex;
use river_pilot_net::{
    Close, CloseCode, Dialer, EndpointAddr, EndpointId, RelayUrl, endpoint::STEP_DEADLINE,
    iroh::endpoint::Connection,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, watch},
    time::timeout,
};
use tracing::warn;

use super::{
    AudienceKind, DirectoryShare, ExternalAccessMode, ExternalBrief, ExternalCallerIdentity,
    ExternalContextKind, ExternalReadThreadResponse, ExternalTeamTransport, ExternalThreadSummary,
    PAIR_OFFER_TTL, RemoteRequestRoute, RemoteRoute, ShareAccessRequest, TEAM_ALPN,
    TEAM_WIRE_VERSION, TeamPeerRecord, TeamPeersConfig, TeamReplyOutboxEntry, TeamRequest,
    TeamResponse, TeamSharingDb, evaluate_share_access,
    iroh_protocol::{read_frame_with_header_timeout, sharing_enabled},
    metrics::{TeamMetrics, inc, shared_metrics},
    peers_config::{is_known_peer_in_memory, validate_hints},
    routing::ExtFut,
    write_frame,
};
use crate::{
    app::Core,
    delegation::{Caller, SettledEntry},
    phone_endpoint::TeamDialLease,
    records::ThreadView,
};

pub const OUTBOUND_IDLE_TTL: Duration = Duration::from_secs(60);
const ROUTE_LEASE_MS: i64 = 15 * 60 * 1000;
const REQUEST_ROUTE_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_GRANT_FANS: usize = 32;
const PEER_LIST_GRANTS_TIMEOUT: Duration = Duration::from_secs(4);
const LIST_GRANTS_DEADLINE: Duration = Duration::from_secs(20);
const MAX_REPLY_TEXT_CHARS: usize = 12 * 1024;
const MAX_REPLY_FRAMED_BYTES: usize = crate::delegation::MAX_EVENT_BYTES - 2048;
const NO_REPLY_ERR: &str =
    "Teammate's River Pilot version does not support team request replies yet";
const OLD_PEER_MEMBERS_ERR: &str =
    "This teammate's River Pilot version is too old to show share members";

type DialHook = Arc<dyn Fn() -> Option<Dialer> + Send + Sync>;
type LeaseHook = Arc<dyn Fn() -> Option<TeamDialLease> + Send + Sync>;
type AuthHook = Arc<dyn Fn(&EndpointId) -> bool + Send + Sync>;
type TransportMap = HashMap<(PathBuf, String), Arc<IrohTeamTransport>>;
pub(super) static TRANSPORTS: LazyLock<Mutex<TransportMap>> = LazyLock::new(Default::default);
#[derive(Default)]
struct OutboxState {
    notify: HashMap<PathBuf, Arc<Notify>>,
    workers: HashMap<(PathBuf, String), watch::Sender<bool>>,
    /// Per-root `(wanted_gen, completed_gen)` reconciliation watermark so a concurrent
    /// enqueue failure invalidation can never be overwritten by an older snapshot.
    reconcile_gen: HashMap<PathBuf, (u64, u64)>,
}
static OUTBOX: LazyLock<Mutex<OutboxState>> = LazyLock::new(Default::default);

fn invalidate_reconcile(root: &Path) {
    let mut g = OUTBOX.lock();
    let e = g.reconcile_gen.entry(root.to_path_buf()).or_insert((1, 0));
    e.0 = e.0.wrapping_add(1);
    if e.0 == e.1 {
        e.0 = e.0.wrapping_add(1);
    }
}

#[cfg(test)]
type DeliverGate = (Arc<Notify>, Arc<Notify>);
#[cfg(test)]
static BEFORE_DELIVER_SEND_GATE: LazyLock<Mutex<HashMap<String, DeliverGate>>> =
    LazyLock::new(Default::default);
#[cfg(test)]
type ReconcileGate = (
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);
#[cfg(test)]
static BEFORE_RECONCILE_FINISH_GATE: LazyLock<Mutex<HashMap<PathBuf, ReconcileGate>>> =
    LazyLock::new(Default::default);
#[cfg(test)]
pub(crate) fn arm_before_deliver_send_gate(host: &str) -> DeliverGate {
    let pair = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    BEFORE_DELIVER_SEND_GATE
        .lock()
        .insert(host.to_owned(), pair.clone());
    pair
}
#[cfg(test)]
pub(crate) fn arm_before_reconcile_finish_gate(
    root: &Path,
) -> (
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::SyncSender<()>,
) {
    let (hit_tx, hit_rx) = std::sync::mpsc::sync_channel(1);
    let (go_tx, go_rx) = std::sync::mpsc::sync_channel(1);
    BEFORE_RECONCILE_FINISH_GATE
        .lock()
        .insert(root.to_path_buf(), (hit_tx, go_rx));
    (hit_rx, go_tx)
}
#[cfg(test)]
pub(crate) fn request_outbox_reconcile(root: &Path) {
    invalidate_reconcile(root);
}

pub fn build_pair_uri(ep: &EndpointId, code: &str, relays: &[String], addrs: &[String]) -> String {
    let mut parts = vec![
        format!("endpoint={}", urlencoding::encode(&ep.to_string())),
        format!("code={}", urlencoding::encode(code)),
    ];
    for (k, vals) in [("relay", relays), ("addr", addrs)] {
        parts.extend(
            vals.iter()
                .map(|v| format!("{k}={}", urlencoding::encode(v))),
        );
    }
    format!("river-pilot://team-pair?{}", parts.join("&"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPairUri {
    pub endpoint_id: EndpointId,
    pub code: String,
    pub relays: Vec<String>,
    pub addrs: Vec<String>,
}

pub fn parse_pair_uri(raw: &str) -> Result<ParsedPairUri> {
    let rest = raw
        .trim()
        .strip_prefix("river-pilot://team-pair?")
        .context("Invalid pairing URI")?;
    let (mut ep, mut code, mut relays, mut addrs) = (None, None, Vec::new(), Vec::new());
    for (k, v) in rest.split('&').filter_map(|p| p.split_once('=')) {
        let val = urlencoding::decode(v)
            .context("Invalid URL encoding")?
            .into_owned();
        match k {
            "endpoint" => ep = Some(val.parse().context("Invalid endpoint ID")?),
            "code" => code = Some(val),
            "relay" => relays.push(val),
            "addr" => addrs.push(val),
            _ => {}
        }
    }
    let (endpoint_id, code) = (
        ep.context("Missing endpoint")?,
        code.context("Missing code")?,
    );
    ensure!(
        code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()),
        "Pairing code must be 6 digits"
    );
    let (relays, addrs) = validate_hints(relays, addrs)?;
    Ok(ParsedPairUri {
        endpoint_id,
        code,
        relays,
        addrs,
    })
}

/// Per-owner OSS route namespace isolating each teammate's cached routes.
pub fn oss_namespace(peer_id: &str) -> String {
    format!("oss:{peer_id}")
}

/// Maps remote wire error codes strictly to fixed local strings so untrusted
/// peer-supplied error text can never prompt-inject a local agent.
pub fn map_remote_error(code: &str) -> &'static str {
    match code {
        "not_found" => "Shared item unavailable",
        "writes_paused" => "Writes are paused on this share",
        "permission_denied" => "Write permission denied",
        "version_stale" => "Share set version is stale",
        "team_off" => "Team sharing is off on teammate's host",
        "revoked" => "Teammate access revoked",
        "attestation_expired" => "Team attestation expired",
        "pair_denied" => "Pairing denied",
        "bad_request" | "bad_hello" | "unsupported_version" => "Invalid team protocol request",
        "busy" => "Teammate host is busy",
        _ => "Teammate request failed",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnreachablePeer {
    pub peer_id: String,
    pub name: String,
    pub error: String,
}

impl UnreachablePeer {
    fn from_peer(peer: &TeamPeerRecord, error: impl Into<String>) -> Self {
        Self {
            peer_id: peer.peer_id.clone(),
            name: peer.name.clone(),
            error: error.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerGrantsReport {
    pub grants: Vec<DirectoryShare>,
    pub unreachable: Vec<UnreachablePeer>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareMembersDiscovery {
    pub owner_id: String,
    pub share_id: String,
    pub threads: Vec<ExternalThreadSummary>,
    pub truncated: bool,
    pub errors: Vec<String>,
}

struct PooledConn {
    conn: Connection,
    last_used: Instant,
    supports_reply_delivery: bool,
    attest_digest: Option<[u8; 32]>,
}

type PoolKey = (EndpointId, bool);
type HostedRelayMap = HashMap<PathBuf, HashMap<EndpointId, (Vec<String>, i64)>>;
const MAX_HOSTED_PEER_HINTS: usize = 256;
static HOSTED_PEER_RELAYS: LazyLock<Mutex<HostedRelayMap>> = LazyLock::new(Default::default);
#[cfg(test)]
type TestPeerAddrMap = HashMap<(PathBuf, EndpointId), Vec<String>>;
#[cfg(test)]
pub(super) static HOSTED_PEER_TEST_ADDRS: LazyLock<Mutex<TestPeerAddrMap>> =
    LazyLock::new(Default::default);

fn attestation_digest(attestation: Option<&str>) -> Option<[u8; 32]> {
    use sha2::Digest as _;
    attestation.map(|tok| sha2::Sha256::digest(tok.as_bytes()).into())
}

pub(crate) async fn record_hosted_peer_relays(root: &Path, ep: EndpointId, relays: Vec<String>) {
    let now = chrono::Utc::now().timestamp_millis();
    {
        let mut g = HOSTED_PEER_RELAYS.lock();
        let map = g.entry(root.to_path_buf()).or_default();
        if map.len() >= MAX_HOSTED_PEER_HINTS
            && !map.contains_key(&ep)
            && let Some(old) = map.iter().min_by_key(|(_, (_, ts))| *ts).map(|(k, _)| *k)
        {
            map.remove(&old);
        }
        map.insert(ep, (relays.clone(), now));
    }
    let (root, ep_s) = (root.to_path_buf(), ep.to_string());
    let _ = tokio::task::spawn_blocking(move || {
        let _g = super::rpcs::lock_share_mutations();
        if let Ok(Some(mut db)) = TeamSharingDb::open_if_exists(&root) {
            let _ = db.upsert_hosted_peer_relays(&ep_s, &relays);
        }
    })
    .await;
}

async fn hosted_peer_relays_async(root: &Path, ep: EndpointId) -> Vec<String> {
    const HOSTED_RELAY_CACHE_TTL_MS: i64 = 5 * 60 * 1000;
    let now = chrono::Utc::now().timestamp_millis();
    if let Some(c) = HOSTED_PEER_RELAYS
        .lock()
        .get(root)
        .and_then(|m| m.get(&ep))
        .filter(|(_, ts)| now.saturating_sub(*ts) < HOSTED_RELAY_CACHE_TTL_MS)
        .map(|(r, _)| r.clone())
    {
        return c;
    }
    let (root_buf, ep_s) = (root.to_path_buf(), ep.to_string());
    let relays = tokio::task::spawn_blocking(move || {
        TeamSharingDb::open_if_exists_read_only(&root_buf)
            .ok()
            .flatten()
            .and_then(|db| db.hosted_peer_relays(&ep_s).ok())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    if !relays.is_empty() {
        let mut g = HOSTED_PEER_RELAYS.lock();
        let map = g.entry(root.to_path_buf()).or_default();
        if map.len() >= MAX_HOSTED_PEER_HINTS
            && !map.contains_key(&ep)
            && let Some(old) = map.iter().min_by_key(|(_, (_, ts))| *ts).map(|(k, _)| *k)
        {
            map.remove(&old);
        }
        map.insert(ep, (relays.clone(), now));
    }
    relays
}

fn load_local_ep(root: &Path, host: &str) -> Result<EndpointId> {
    let key = crate::iroh_key::load_or_create(root, host)?;
    Ok(river_pilot_net::SecretKey::from_bytes(key.bytes()).public())
}

async fn mint_hosted_attestation(c: &Core, ep: EndpointId) -> Option<String> {
    for d in super::directories()
        .into_iter()
        .filter(|d| d.is_available(c))
    {
        if let Ok(Some(t)) = d.mint_attestation(c, ep).await
            && !t.is_empty()
        {
            return Some(t);
        }
    }
    None
}

#[derive(Default)]
struct PoolState {
    conns: HashMap<PoolKey, PooledConn>,
    peer_gen: HashMap<EndpointId, u64>,
    clear_gen: u64,
}

impl PoolState {
    fn token(&self, peer: &EndpointId) -> (u64, u64) {
        (
            self.clear_gen,
            self.peer_gen.get(peer).copied().unwrap_or(0),
        )
    }

    fn reuse(
        &mut self,
        key: PoolKey,
        digest: Option<[u8; 32]>,
    ) -> Option<(Connection, bool, bool)> {
        let e = self.conns.get_mut(&key)?;
        (e.conn.close_reason().is_none() && e.attest_digest == digest).then(|| {
            e.last_used = Instant::now();
            (e.conn.clone(), true, e.supports_reply_delivery)
        })
    }
}

pub struct IrohTeamTransport {
    weak: Weak<Self>,
    root: PathBuf,
    host_id: String,
    core: Option<Core>,
    lease_fn: LeaseHook,
    auth_check: AuthHook,
    pool: Mutex<PoolState>,
    dialing: Mutex<HashMap<PoolKey, Arc<tokio::sync::Mutex<()>>>>,
    idle_ttl: Duration,
    metrics: Arc<TeamMetrics>,
    discovery_cursor: AtomicUsize,
    reaper_wake: Arc<Notify>,
    reaper_started: AtomicBool,
}

fn build_addr(ep: EndpointId, relays: &[String], addrs: &[String]) -> EndpointAddr {
    let a = relays
        .iter()
        .filter_map(|r| r.parse::<RelayUrl>().ok())
        .fold(EndpointAddr::new(ep), EndpointAddr::with_relay_url);
    addrs
        .iter()
        .filter_map(|s| s.parse::<SocketAddr>().ok())
        .fold(a, EndpointAddr::with_ip_addr)
}

fn resp_err(resp: TeamResponse, op: &str) -> anyhow::Error {
    match resp {
        TeamResponse::Error { code, .. } => anyhow!("{}", map_remote_error(&code)),
        _ => anyhow!("Unexpected {op} response"),
    }
}

enum DeliverOutcome {
    Delivered,
    PermanentReject,
    TransientError,
}

async fn exchange_with_timeout(
    conn: &Connection,
    req: &TeamRequest,
    header_wait: Duration,
) -> Result<TeamResponse> {
    let (mut s, mut r) = match timeout(STEP_DEADLINE, conn.open_bi()).await {
        Ok(Ok(pair)) => pair,
        Ok(Err(_)) => bail!("Teammate connection failed"),
        Err(_) => bail!("Teammate stream timed out"),
    };
    if write_frame(&mut s, req).await.is_err() {
        bail!("Teammate write failed");
    }
    read_frame_with_header_timeout(&mut r, header_wait)
        .await
        .map_err(|_| anyhow!("Invalid team protocol response"))
}

async fn exchange_with_lease_timeout(
    conn: &Connection,
    req: &TeamRequest,
    header_wait: Duration,
    lease: &mut TeamDialLease,
) -> Result<TeamResponse> {
    tokio::select! {
        biased;
        () = lease.wait_shutdown() => bail!("Team Iroh endpoint shutting down"),
        res = exchange_with_timeout(conn, req, header_wait) => res,
    }
}

async fn exchange_with_lease(
    conn: &Connection,
    req: &TeamRequest,
    lease: &mut TeamDialLease,
) -> Result<TeamResponse> {
    exchange_with_lease_timeout(conn, req, STEP_DEADLINE, lease).await
}

fn default_auth_check(root: PathBuf, host_id: String) -> AuthHook {
    Arc::new(move |id| is_known_peer_in_memory(&root, &host_id, id))
}

impl IrohTeamTransport {
    pub fn new(root: PathBuf, host_id: String, dialer_fn: DialHook) -> Arc<Self> {
        Self::with_idle_ttl(root, host_id, dialer_fn, OUTBOUND_IDLE_TTL)
    }

    pub fn with_idle_ttl(
        root: PathBuf,
        host_id: String,
        dialer_fn: DialHook,
        idle_ttl: Duration,
    ) -> Arc<Self> {
        let auth = default_auth_check(root.clone(), host_id.clone());
        let lease_fn: LeaseHook = Arc::new(move || dialer_fn().map(TeamDialLease::standalone));
        Self::with_lease_options(root, host_id, None, lease_fn, auth, idle_ttl)
    }

    pub(super) fn with_lease_options(
        root: PathBuf,
        host_id: String,
        core: Option<Core>,
        lease_fn: LeaseHook,
        auth_check: AuthHook,
        idle_ttl: Duration,
    ) -> Arc<Self> {
        let metrics = shared_metrics(&root);
        Arc::new_cyclic(|weak| Self {
            weak: weak.clone(),
            root,
            host_id,
            core,
            lease_fn,
            auth_check,
            pool: Mutex::default(),
            dialing: Mutex::default(),
            idle_ttl,
            metrics,
            discovery_cursor: AtomicUsize::new(0),
            reaper_wake: Arc::new(Notify::new()),
            reaper_started: AtomicBool::new(false),
        })
    }

    pub fn for_daemon(c: &Core) -> Arc<Self> {
        let core = c.clone();
        let auth: AuthHook = Arc::new(move |id| {
            sharing_enabled(&core)
                && is_known_peer_in_memory(&core.state.root, &core.state.host, id)
        });
        Self::with_lease_options(
            c.state.root.clone(),
            c.state.host.clone(),
            Some(c.clone()),
            Arc::new(crate::phone_endpoint::dialer_for_team),
            auth,
            OUTBOUND_IDLE_TTL,
        )
    }

    pub fn pooled_count(&self) -> usize {
        self.pool.lock().conns.len()
    }

    fn close_evicted(&self, conn: &Connection, code: CloseCode, reason: &'static str) {
        inc(&self.metrics.outbound_pool_evictions);
        Close::new(code, reason).apply(conn);
    }

    pub fn evict(&self, peer: &EndpointId) {
        let mut removed = Vec::new();
        {
            let mut g = self.pool.lock();
            let v = g.peer_gen.entry(*peer).or_insert(0);
            *v = v.wrapping_add(1);
            for hosted in [false, true] {
                if let Some(e) = g.conns.remove(&(*peer, hosted)) {
                    removed.push(e.conn);
                }
            }
        }
        for c in removed {
            self.close_evicted(&c, CloseCode::TEAM_REVOKED, "Peer removed");
        }
    }

    pub(crate) fn evict_if_same(&self, key: PoolKey, failed: &Connection) {
        let removed = {
            let mut g = self.pool.lock();
            g.conns
                .get(&key)
                .is_some_and(|e| e.conn.stable_id() == failed.stable_id())
                .then(|| g.conns.remove(&key))
                .flatten()
        };
        if let Some(e) = removed {
            self.close_evicted(&e.conn, CloseCode::CANCELLED, "Stale team connection");
        }
    }

    pub fn clear(&self) {
        let drained: Vec<_> = {
            let mut g = self.pool.lock();
            g.clear_gen = g.clear_gen.wrapping_add(1);
            g.conns.drain().map(|(_, e)| e.conn).collect()
        };
        self.dialing
            .lock()
            .retain(|_, lock| Arc::strong_count(lock) > 1);
        for c in drained {
            self.close_evicted(&c, CloseCode::TEAM_OFF, "Team sharing off");
        }
    }

    pub fn sweep_idle(&self) {
        let (now, mut stale) = (Instant::now(), Vec::new());
        self.pool.lock().conns.retain(|_, e| {
            let keep = e.conn.close_reason().is_none()
                && now.saturating_duration_since(e.last_used) < self.idle_ttl;
            if !keep {
                stale.push(e.conn.clone());
            }
            keep
        });
        self.dialing
            .lock()
            .retain(|_, lock| Arc::strong_count(lock) > 1);
        for c in stale {
            self.close_evicted(&c, CloseCode::CANCELLED, "Idle team connection expired");
        }
    }

    fn peer_dial_lock(&self, key: PoolKey) -> Arc<tokio::sync::Mutex<()>> {
        self.dialing
            .lock()
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn next_idle_wait(&self) -> Option<Duration> {
        let now = Instant::now();
        self.pool
            .lock()
            .conns
            .values()
            .map(|e| {
                self.idle_ttl
                    .saturating_sub(now.saturating_duration_since(e.last_used))
            })
            .min()
    }

    fn schedule_idle_reaper(&self) {
        if !self.reaper_started.swap(true, Ordering::AcqRel) {
            let (weak, wake) = (self.weak.clone(), self.reaper_wake.clone());
            tokio::spawn(async move {
                loop {
                    let Some(tr) = weak.upgrade() else { break };
                    tr.sweep_idle();
                    let wait = tr.next_idle_wait();
                    drop(tr);
                    match wait {
                        Some(d) => tokio::select! {
                            () = wake.notified() => {}
                            () = tokio::time::sleep(d.max(Duration::from_millis(1))) => {}
                        },
                        None => wake.notified().await,
                    }
                }
            });
        }
        self.reaper_wake.notify_one();
    }

    fn acquire_lease(&self) -> Result<TeamDialLease> {
        (self.lease_fn)().ok_or_else(|| anyhow!("Team Iroh endpoint is not ready"))
    }

    async fn dial(&self, addr: EndpointAddr, lease: &mut TeamDialLease) -> Result<Connection> {
        let dialer = lease.dialer.clone();
        let res = tokio::select! {
            biased;
            () = lease.wait_shutdown() => Err(anyhow!("Team Iroh endpoint shutting down")),
            r = timeout(STEP_DEADLINE, dialer.connect(addr, TEAM_ALPN)) => match r {
                Ok(Ok(conn)) => Ok(conn),
                Ok(Err(_)) => Err(anyhow!("Teammate unreachable")),
                Err(_) => Err(anyhow!("Timed out dialing teammate")),
            },
        };
        inc(if res.is_ok() {
            &self.metrics.outbound_dials_ok
        } else {
            &self.metrics.outbound_dials_failed
        });
        res
    }

    async fn connect_target(
        &self,
        peer: &TeamPeerRecord,
        attestation: Option<String>,
        lease: &mut TeamDialLease,
    ) -> Result<(Connection, bool, bool)> {
        self.sweep_idle();
        let hosted = attestation.is_some();
        let cur_digest = attestation_digest(attestation.as_deref());
        let id: EndpointId = peer
            .peer_id
            .parse()
            .map_err(|_| anyhow!("Invalid peer endpoint ID"))?;
        let key = (id, hosted);
        let target_ok = || {
            if hosted {
                self.core.as_ref().is_some_and(|c| {
                    sharing_enabled(c)
                        && c.state.config.lock().team_sharing.hosted_directory_enabled
                })
            } else {
                (self.auth_check)(&id)
            }
        };
        ensure!(target_ok(), "Teammate access revoked");
        if let Some(hit) = self.pool.lock().reuse(key, cur_digest) {
            return Ok(hit);
        }
        // Serialize cold/reconnecting dial+Hello attempts per peer so concurrent RPCs
        // coalesce onto one connection instead of exceeding the server's per-peer admission cap.
        let dial_lock = self.peer_dial_lock(key);
        let _dial_guard = tokio::select! {
            biased;
            () = lease.wait_shutdown() => bail!("Team Iroh endpoint shutting down"),
            g = dial_lock.lock() => g,
        };
        ensure!(target_ok(), "Teammate access revoked");
        let (token_before, replaced_stale) = {
            let mut g = self.pool.lock();
            if let Some(hit) = g.reuse(key, cur_digest) {
                return Ok(hit);
            }
            (g.token(&id), g.conns.remove(&key).map(|e| e.conn))
        };
        if let Some(old) = replaced_stale {
            self.close_evicted(&old, CloseCode::CANCELLED, "Attestation rotated");
        }
        let conn = self
            .dial(build_addr(id, &peer.relays, &peer.addrs), lease)
            .await?;
        let hello = TeamRequest::Hello {
            version: TEAM_WIRE_VERSION,
            host_id: Some(self.host_id.clone()),
            attestation,
            relays: if hosted {
                super::current_team_relays()
            } else {
                Vec::new()
            },
        };
        let supports_reply_delivery = match exchange_with_lease(&conn, &hello, lease).await? {
            TeamResponse::HelloAck {
                supports_reply_delivery,
                ..
            } => supports_reply_delivery,
            other => {
                Close::new(CloseCode::TEAM_REVOKED, "Hello refused").apply(&conn);
                return Err(resp_err(other, "Hello"));
            }
        };
        let mut g = self.pool.lock();
        if !target_ok() || g.token(&id) != token_before {
            drop(g);
            Close::new(CloseCode::TEAM_REVOKED, "Revoked during connect").apply(&conn);
            bail!("Teammate access revoked");
        }
        if let Some(hit) = g.reuse(key, cur_digest) {
            drop(g);
            Close::new(CloseCode::CANCELLED, "Duplicate team connection").apply(&conn);
            return Ok(hit);
        }
        let old = g.conns.insert(
            key,
            PooledConn {
                conn: conn.clone(),
                last_used: Instant::now(),
                supports_reply_delivery,
                attest_digest: cur_digest,
            },
        );
        drop(g);
        if let Some(prev) = old {
            self.close_evicted(&prev.conn, CloseCode::CANCELLED, "Replaced team connection");
        }
        self.schedule_idle_reaper();
        Ok((conn, false, supports_reply_delivery))
    }

    pub async fn rpc(&self, peer: &TeamPeerRecord, req: &TeamRequest) -> Result<TeamResponse> {
        Ok(self.rpc_checked(peer, None, req, false).await?.0)
    }

    async fn rpc_checked(
        &self,
        peer: &TeamPeerRecord,
        attestation: Option<String>,
        req: &TeamRequest,
        require_reply_delivery: bool,
    ) -> Result<(TeamResponse, bool)> {
        let id: EndpointId = peer
            .peer_id
            .parse()
            .map_err(|_| anyhow!("Invalid peer endpoint ID"))?;
        let key = (id, attestation.is_some());
        let mut lease = self.acquire_lease()?;
        let (conn, was_pooled, supports_replies) = self
            .connect_target(peer, attestation.clone(), &mut lease)
            .await?;
        ensure!(
            !require_reply_delivery || supports_replies,
            "{NO_REPLY_ERR}"
        );
        let retry_allowed = attestation.is_some() || (self.auth_check)(&id);
        match exchange_with_lease(&conn, req, &mut lease).await {
            Ok(resp) => {
                if let Some(e) = self.pool.lock().conns.get_mut(&key) {
                    e.last_used = Instant::now();
                }
                Ok((resp, false))
            }
            Err(_) if was_pooled && retry_allowed => {
                self.evict_if_same(key, &conn);
                let (fresh, _, fresh_replies) =
                    self.connect_target(peer, attestation, &mut lease).await?;
                ensure!(!require_reply_delivery || fresh_replies, "{NO_REPLY_ERR}");
                let resp = exchange_with_lease(&fresh, req, &mut lease).await?;
                if let Some(e) = self.pool.lock().conns.get_mut(&key) {
                    e.last_used = Instant::now();
                }
                Ok((resp, true))
            }
            Err(e) => {
                if was_pooled {
                    self.evict_if_same(key, &conn);
                }
                Err(e)
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one outbound pairing dial request"
    )]
    pub async fn dial_pair(
        &self,
        ep: EndpointId,
        relays: Vec<String>,
        addrs: Vec<String>,
        code: String,
        my_name: String,
        my_relays: Vec<String>,
        my_addrs: Vec<String>,
    ) -> Result<TeamPeerRecord> {
        let ((relays, addrs), (my_relays, my_addrs)) = (
            validate_hints(relays, addrs)?,
            validate_hints(my_relays, my_addrs)?,
        );
        let mut lease = self.acquire_lease()?;
        let conn = self
            .dial(build_addr(ep, &relays, &addrs), &mut lease)
            .await?;
        let req = TeamRequest::Pair {
            code,
            name: my_name,
            relays: my_relays,
            addrs: my_addrs,
        };
        let resp = exchange_with_lease_timeout(&conn, &req, PAIR_OFFER_TTL, &mut lease).await?;
        Close::new(CloseCode::CANCELLED, "Pairing complete").apply(&conn);
        let TeamResponse::PairOk { name, .. } = resp else {
            return Err(resp_err(resp, "Pair"));
        };
        let (root, host) = (self.root.clone(), self.host_id.clone());
        tokio::task::spawn_blocking(move || {
            let _g = super::rpcs::lock_share_mutations();
            let mut cfg = TeamPeersConfig::load_for_host(&root, &host)?;
            let rec = cfg.upsert(
                ep,
                &name,
                relays,
                addrs,
                chrono::Utc::now().timestamp_millis(),
            )?;
            cfg.save(&root, &host)?;
            Ok(rec)
        })
        .await
        .context("joining peer save")?
    }

    async fn deliver_result_outcome(
        &self,
        c: &Core,
        peer: &TeamPeerRecord,
        attestation: Option<String>,
        msg: OutboxPayload,
    ) -> DeliverOutcome {
        use DeliverOutcome::*;
        let Ok(id) = peer.peer_id.parse::<EndpointId>() else {
            return PermanentReject;
        };
        let key = (id, attestation.is_some());
        let (caller, share_id, thread_id) = (msg.caller, msg.share_id, msg.thread_id);
        let req = TeamRequest::DeliverResult {
            request_id: msg.ext_id,
            share_id: share_id.clone(),
            thread_id: thread_id.clone(),
            payload: msg.payload,
        };
        let auth =
            || reply_still_authorized_async(c, &peer.peer_id, &caller, &share_id, &thread_id);
        for attempt in 0..2 {
            match auth().await {
                Ok(true) => {}
                Ok(false) => return PermanentReject,
                Err(_) => return TransientError,
            }
            let Ok(mut lease) = self.acquire_lease() else {
                return TransientError;
            };
            let Ok((conn, pooled, _)) = self
                .connect_target(peer, attestation.clone(), &mut lease)
                .await
            else {
                return TransientError;
            };
            let retry = |p| {
                let again = p && attempt == 0;
                if again {
                    self.evict_if_same(key, &conn);
                }
                again
            };
            let step = tokio::select! {
                biased;
                () = lease.wait_shutdown() => return TransientError,
                res = async {
                    let (mut s, mut r) = timeout(STEP_DEADLINE, conn.open_bi()).await.ok()?.ok()?;
                    #[cfg(test)]
                    {
                        let gate = BEFORE_DELIVER_SEND_GATE.lock().remove(&c.state.host);
                        if let Some((hit, go)) = gate {
                            hit.notify_one();
                            go.notified().await;
                        }
                    }
                    match auth().await {
                        Ok(true) => {}
                        Ok(false) => { let _ = s.reset(0u32.into()); return Some(Err(PermanentReject)); }
                        Err(_) => { let _ = s.reset(0u32.into()); return Some(Err(TransientError)); }
                    }
                    write_frame(&mut s, &req).await.ok()?;
                    Some(Ok(read_frame_with_header_timeout(&mut r, STEP_DEADLINE).await.ok()?))
                } => res,
            };
            match step {
                Some(Err(o)) => return o,
                Some(Ok(TeamResponse::ResultDelivered)) => {
                    if let Some(e) = self.pool.lock().conns.get_mut(&key) {
                        e.last_used = Instant::now();
                    }
                    return Delivered;
                }
                Some(Ok(TeamResponse::Error { ref code, .. })) if code == "attestation_expired" => {
                    self.evict_if_same(key, &conn);
                    return TransientError;
                }
                Some(Ok(TeamResponse::Error { ref code, .. }))
                    if matches!(
                        code.as_str(),
                        "not_found" | "revoked" | "bad_request" | "permission_denied"
                    ) =>
                {
                    return PermanentReject;
                }
                _ if retry(pooled) => continue,
                _ => return TransientError,
            }
        }
        TransientError
    }

    /// Queries `ListGrants` (share-level metadata only; zero `ListWarpThreads` fanout)
    /// across paired teammates under [`LIST_GRANTS_DEADLINE`].
    pub async fn list_grants_across_peers(&self) -> Result<PeerGrantsReport> {
        self.list_grants_across_peers_with_budget(LIST_GRANTS_DEADLINE)
            .await
    }

    /// Queries `ListGrants` (share-level metadata only) across paired teammates under `budget`.
    /// Up to `MAX_GRANT_FANS` (32) peers run concurrently, each bounded by a fixed sane
    /// `PEER_LIST_GRANTS_TIMEOUT` (4 s, capped at `budget / 2`) so responsive peers are never
    /// starved by stalled peers or shrunk below normal latency on large peer lists.
    /// When `peers.len() > MAX_GRANT_FANS`, `discovery_cursor` rotates across batches so every
    /// peer gets a full timeout window across calls. Active shares preserve their cached member
    /// thread and brief routes while revoked shares are immediately pruned.
    pub(crate) async fn list_grants_across_peers_with_budget(
        &self,
        budget: Duration,
    ) -> Result<PeerGrantsReport> {
        let mut peers = TeamPeersConfig::load_for_host(&self.root, &self.host_id)?.peers;
        if peers.is_empty() {
            return Ok(PeerGrantsReport::default());
        }
        peers.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
        if peers.len() > MAX_GRANT_FANS {
            let start = self
                .discovery_cursor
                .fetch_add(MAX_GRANT_FANS, Ordering::Relaxed)
                % peers.len();
            peers.rotate_left(start);
        }
        let all_peers = peers.clone();
        let per_peer = if peers.len() <= MAX_GRANT_FANS {
            budget
        } else {
            PEER_LIST_GRANTS_TIMEOUT
                .min(budget / 2)
                .max(Duration::from_millis(200).min(budget))
        };
        let (mut completed, mut report, mut futs, mut iter) = (
            HashSet::new(),
            PeerGrantsReport::default(),
            FuturesUnordered::new(),
            peers.into_iter(),
        );
        let query_grants = |p: TeamPeerRecord| async move {
            let r = timeout(per_peer, self.rpc(&p, &TeamRequest::ListGrants)).await;
            (p, r)
        };
        for p in iter.by_ref().take(MAX_GRANT_FANS) {
            futs.push(query_grants(p));
        }
        let mut fetched = Vec::new();
        let _ = timeout(budget, async {
            while let Some((peer, res)) = futs.next().await {
                completed.insert(peer.peer_id.clone());
                if let Some(np) = iter.next() {
                    futs.push(query_grants(np));
                }
                match res {
                    Ok(Ok(TeamResponse::Grants(list))) => {
                        fetched.push((peer, list.share_set_version, list.grants, list.truncated));
                    }
                    Ok(Ok(other)) => {
                        report.unreachable.push(UnreachablePeer::from_peer(
                            &peer,
                            resp_err(other, "ListGrants").to_string(),
                        ));
                    }
                    Ok(Err(_)) => {
                        report
                            .unreachable
                            .push(UnreachablePeer::from_peer(&peer, "Teammate unreachable"));
                    }
                    Err(_) => {
                        report.truncated = true;
                        report.unreachable.push(UnreachablePeer::from_peer(
                            &peer,
                            "Teammate listing timed out",
                        ));
                    }
                }
            }
        })
        .await;
        for peer in all_peers {
            if !completed.contains(&peer.peer_id) {
                report.truncated = true;
                report.unreachable.push(UnreachablePeer::from_peer(
                    &peer,
                    "Teammate listing timed out",
                ));
            }
        }
        let (now, mut per_peer_updates) = (chrono::Utc::now().timestamp_millis(), Vec::new());
        for (peer, share_set_version, grants, grants_truncated) in fetched {
            let ns = oss_namespace(&peer.peer_id);
            let (mut routes, mut preserve) = (Vec::new(), Vec::new());
            for g in grants {
                let host = g
                    .host_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| peer.peer_id.clone());
                let mk = |k: &str, id: String| RemoteRoute {
                    namespace: ns.clone(),
                    root_share_id: g.share_id.clone(),
                    version: g.version,
                    object_kind: k.into(),
                    object_id: id,
                    owner_id: peer.peer_id.clone(),
                    host_id: host.clone(),
                    expires_at_ms: now.saturating_add(ROUTE_LEASE_MS),
                };
                routes.push(mk(g.target_kind.as_str(), g.target_id.clone()));
                routes.push(mk("share", g.share_id.clone()));
                // Preserve any previously cached member-thread & brief routes for active shares;
                // revoked shares are absent from `preserve` and immediately evicted.
                preserve.push(g.share_id.clone());
                report.grants.push(DirectoryShare {
                    share_id: g.share_id,
                    owner_id: peer.peer_id.clone(),
                    target_kind: g.target_kind,
                    target_id: g.target_id,
                    title: g.title,
                    summary: None,
                    audience_kind: Some(AudienceKind::Peers),
                    host_ids: g.host_ids,
                    permission: g.permission,
                    version: g.version,
                });
            }
            if grants_truncated {
                report.truncated = true;
                report.unreachable.push(UnreachablePeer::from_peer(
                    &peer,
                    "Teammate share list was truncated",
                ));
            }
            per_peer_updates.push((
                peer.peer_id,
                ns,
                share_set_version,
                routes,
                preserve,
                grants_truncated,
            ));
        }
        if !per_peer_updates.is_empty() {
            let (root, host) = (self.root.clone(), self.host_id.clone());
            tokio::task::spawn_blocking(move || {
                let _g = super::rpcs::lock_share_mutations();
                let current_peers = TeamPeersConfig::load_for_host(&root, &host)?;
                let mut db = TeamSharingDb::open(&root, &host)?;
                let mut applied = PEER_GRANT_APPLIED.lock();
                for (owner, ns, ssv, routes, preserve, grants_truncated) in per_peer_updates {
                    if current_peers.find(&owner).is_none() {
                        continue;
                    }
                    let key = (root.clone(), ns.clone());
                    let preserve_unlisted = match applied.get(&key) {
                        Some(&last_ssv) if ssv < last_ssv => continue,
                        // Equal `share_set_version` can reflect overlapping snapshots during a
                        // concurrent share creation (`auth.rs` candidate read vs version read):
                        // merge additively without relying on request-start order, and sweep
                        // revoked shares when `share_set_version` strictly advances.
                        Some(&last_ssv) if ssv == last_ssv => true,
                        _ => grants_truncated,
                    };
                    db.replace_remote_routes_for_owner(
                        &ns,
                        &owner,
                        &routes,
                        &preserve,
                        preserve_unlisted,
                        now,
                    )?;
                    applied.insert(key, ssv);
                }
                Ok::<(), anyhow::Error>(())
            })
            .await
            .context("joining route cache update")??;
        }
        Ok(report)
    }

    /// Inspects one shared warp or thread's authorized member/descendant threads on demand
    /// via a single-owner `ListWarpThreads` RPC (for either a paired peer `"oss:<peer_id>"`
    /// or a hosted directory `"dir:<dir_id>"`), caching authenticated member routes so
    /// `read_thread` and `warp send` work immediately.
    pub async fn discover_share_members(
        &self,
        route: &RemoteRoute,
        deadline: tokio::time::Instant,
    ) -> Result<ShareMembersDiscovery> {
        if route.namespace.starts_with("dir:") {
            let disc = self.discover_hosted_route_members(route, deadline).await?;
            return Ok(ShareMembersDiscovery {
                owner_id: route.owner_id.clone(),
                share_id: route.root_share_id.clone(),
                threads: disc.threads,
                truncated: disc.truncated,
                errors: disc.errors,
            });
        }
        let peer = self.peer_for_route(route)?;
        let req = TeamRequest::ListWarpThreads {
            share_id: route.root_share_id.clone(),
            min_share_set_version: None,
        };
        let resp = tokio::time::timeout_at(deadline, self.rpc(&peer, &req))
            .await
            .map_err(|_| anyhow!("Share member lookup timed out"))??;
        match resp {
            TeamResponse::WarpThreads(wt) => {
                let exp = chrono::Utc::now()
                    .timestamp_millis()
                    .saturating_add(ROUTE_LEASE_MS);
                let routes: Vec<RemoteRoute> = wt
                    .threads
                    .iter()
                    .map(|t| RemoteRoute {
                        namespace: route.namespace.clone(),
                        root_share_id: route.root_share_id.clone(),
                        version: route.version,
                        object_kind: "thread".into(),
                        object_id: t.id.clone(),
                        owner_id: route.owner_id.clone(),
                        host_id: route.host_id.clone(),
                        expires_at_ms: exp,
                    })
                    .collect();
                let root_tid = (wt.target_kind == super::ShareTargetKind::Thread)
                    .then_some(wt.target_id.clone());
                let (root, host, owner, ns, sid, ver) = (
                    self.root.clone(),
                    self.host_id.clone(),
                    route.owner_id.clone(),
                    route.namespace.clone(),
                    route.root_share_id.clone(),
                    route.version,
                );
                // Re-check paired-peer membership under `lock_share_mutations` so an unpair
                // racing with an in-flight `ListWarpThreads` RPC can never re-insert ghost routes.
                tokio::task::spawn_blocking(move || {
                    let _g = super::rpcs::lock_share_mutations();
                    ensure!(
                        TeamPeersConfig::load_for_host(&root, &host)?
                            .find(&owner)
                            .is_some(),
                        "Teammate access revoked"
                    );
                    TeamSharingDb::open(&root, &host)?.replace_share_member_routes(
                        &super::db::ShareMemberRouteSync {
                            namespace: &ns,
                            root_share_id: &sid,
                            root_thread_id: root_tid.as_deref(),
                            routes: &routes,
                            allowed_hosts: &[],
                            min_version: ver,
                        },
                    )
                })
                .await
                .context("joining member route cache update")??;
                Ok(ShareMembersDiscovery {
                    owner_id: route.owner_id.clone(),
                    share_id: route.root_share_id.clone(),
                    threads: wt.threads,
                    truncated: wt.truncated,
                    errors: Vec::new(),
                })
            }
            TeamResponse::Error { code, .. } if is_old_peer_members_code(&code) => {
                bail!("{OLD_PEER_MEMBERS_ERR}")
            }
            TeamResponse::Error { code, .. }
                if matches!(code.as_str(), "not_found" | "revoked") =>
            {
                let (ns, sid, ver) = (
                    route.namespace.clone(),
                    route.root_share_id.clone(),
                    route.version,
                );
                let _ = with_team_db_mut(&self.root, &self.host_id, move |db| {
                    db.delete_remote_routes_for_share(&ns, &sid, ver)
                })
                .await;
                bail!("{}", map_remote_error(&code))
            }
            other => Err(resp_err(other, "ListWarpThreads")),
        }
    }

    /// Discovers authenticated member/descendant thread routes for a hosted Warp or Thread share
    /// concurrently across ALL permitted active hosts within `deadline` so a stalled host never
    /// starves healthy hosts, saving completed routes immediately and propagating truncation.
    #[cfg(test)]
    pub async fn discover_hosted_share_threads(
        &self,
        share: &DirectoryShare,
        ns: &str,
        deadline: tokio::time::Instant,
    ) -> Result<HostedShareDiscovery> {
        let exp = chrono::Utc::now()
            .timestamp_millis()
            .saturating_add(ROUTE_LEASE_MS);
        let root_route = hosted_share_route(share, ns, exp);
        let share_root = hosted_share_root_route(share, ns, exp);
        save_remote_routes(
            &self.root,
            &self.host_id,
            vec![root_route.clone(), share_root],
        )
        .await?;
        self.discover_hosted_route_members(&root_route, deadline)
            .await
    }

    async fn discover_hosted_route_members(
        &self,
        root_route: &RemoteRoute,
        deadline: tokio::time::Instant,
    ) -> Result<HostedShareDiscovery> {
        let exp = chrono::Utc::now()
            .timestamp_millis()
            .saturating_add(ROUTE_LEASE_MS);
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        ensure!(!rem.is_zero(), "Share discovery timed out");
        let (targets, att, _) = tokio::time::timeout(rem, self.resolve_route_targets(root_route))
            .await
            .map_err(|_| anyhow!("Share discovery timed out"))??;
        let allowed_hosts = super::decode_route_hosts(&root_route.host_id);
        let resolved_hids: HashSet<&str> = targets.iter().map(|(_, h)| h.as_str()).collect();
        let (mut threads, mut routes, mut seen, mut errors) =
            (Vec::new(), Vec::new(), HashSet::new(), Vec::new());
        let (mut any_ok, mut truncated, mut all_revoked, mut root_tid) =
            (false, false, true, None::<String>);
        for hid in &allowed_hosts {
            if !resolved_hids.contains(hid.as_str()) {
                truncated = true;
                all_revoked = false;
                errors.push(format!("{hid}: Host offline or unavailable"));
            }
        }
        let req = TeamRequest::ListWarpThreads {
            share_id: root_route.root_share_id.clone(),
            min_share_set_version: Some(root_route.version),
        };
        let mut futs = FuturesUnordered::new();
        for (peer, hid) in targets {
            let (att, req) = (att.clone(), req.clone());
            futs.push(async move {
                let res =
                    tokio::time::timeout_at(deadline, self.rpc_checked(&peer, att, &req, false))
                        .await;
                (hid, res)
            });
        }
        while let Some((hid, res)) = futs.next().await {
            match res {
                Ok(Ok((TeamResponse::WarpThreads(wt), _))) => {
                    any_ok = true;
                    all_revoked = false;
                    truncated |= wt.truncated;
                    if wt.target_kind == super::ShareTargetKind::Thread {
                        root_tid = Some(wt.target_id.clone());
                    }
                    for t in wt.threads {
                        if seen.insert(t.id.clone()) {
                            routes.push(RemoteRoute {
                                object_kind: "thread".into(),
                                object_id: t.id.clone(),
                                host_id: hid.clone(),
                                expires_at_ms: exp,
                                ..root_route.clone()
                            });
                            threads.push(t);
                        }
                    }
                }
                Ok(Ok((TeamResponse::Error { code, .. }, _)))
                    if is_old_peer_members_code(&code) =>
                {
                    all_revoked = false;
                    truncated = true;
                    errors.push(format!("{hid}: {OLD_PEER_MEMBERS_ERR}"));
                }
                Ok(Ok((TeamResponse::Error { code, .. }, _)))
                    if matches!(code.as_str(), "not_found" | "revoked") =>
                {
                    truncated = true;
                    errors.push(format!("{hid}: {}", map_remote_error(&code)));
                }
                Ok(Ok((other, _))) => {
                    all_revoked = false;
                    truncated = true;
                    errors.push(format!("{hid}: {}", resp_err(other, "ListWarpThreads")));
                }
                Ok(Err(err)) => {
                    all_revoked = false;
                    truncated = true;
                    errors.push(format!("{hid}: {err}"));
                }
                Err(_) => {
                    all_revoked = false;
                    truncated = true;
                    errors.push(format!("{hid}: Share discovery timed out"));
                }
            }
        }
        let (ns, sid, ver) = (
            root_route.namespace.clone(),
            root_route.root_share_id.clone(),
            root_route.version,
        );
        if any_ok {
            with_team_db_mut(&self.root, &self.host_id, move |db| {
                db.replace_share_member_routes(&super::db::ShareMemberRouteSync {
                    namespace: &ns,
                    root_share_id: &sid,
                    root_thread_id: root_tid.as_deref(),
                    routes: &routes,
                    allowed_hosts: &allowed_hosts,
                    min_version: ver,
                })
            })
            .await?;
            return Ok(HostedShareDiscovery {
                threads,
                truncated,
                errors,
            });
        }
        if all_revoked && !errors.is_empty() {
            let _ = with_team_db_mut(&self.root, &self.host_id, move |db| {
                db.delete_remote_routes_for_share(&ns, &sid, ver)
            })
            .await;
        }
        bail!(
            "{}",
            errors
                .into_iter()
                .next()
                .unwrap_or_else(|| "No active host found for teammate share".into())
        )
    }

    async fn resolve_route_targets(
        &self,
        r: &RemoteRoute,
    ) -> Result<(Vec<(TeamPeerRecord, String)>, Option<String>, Option<i64>)> {
        let Some(dir_id) = r.namespace.strip_prefix("dir:") else {
            return Ok((
                vec![(self.peer_for_route(r)?, r.host_id.clone())],
                None,
                None,
            ));
        };
        let core_ok = self.core.as_ref().is_some_and(|c| {
            sharing_enabled(c) && c.state.config.lock().team_sharing.hosted_directory_enabled
        });
        ensure!(core_ok, "Team sharing is turned off");
        let core = self.core.as_ref().unwrap();
        let dir = super::directories()
            .into_iter()
            .find(|d| d.id() == dir_id && d.is_available(core))
            .context("Team directory is not available")?;
        let allowed = super::decode_route_hosts(&r.host_id);
        let host_filter = (allowed.len() == 1).then(|| allowed[0].as_str());
        let mut candidates: Vec<(bool, usize, i64, TeamPeerRecord, String)> = dir
            .resolve_owner_hosts(core, &r.owner_id, host_filter)
            .await?
            .into_iter()
            .filter_map(|h| {
                let rank = if allowed.is_empty() {
                    0
                } else {
                    allowed.iter().position(|w| w == &h.host_id)?
                };
                let ep: EndpointId = h.endpoint_id.trim().to_ascii_lowercase().parse().ok()?;
                let (relays, addrs) =
                    super::peers_config::validate_hints(h.relays, h.addrs).ok()?;
                let relays = super::iroh_protocol::filter_trusted_hosted_relays(core, relays);
                let stale = h.applied_version < r.version;
                Some((
                    stale,
                    rank,
                    h.applied_version,
                    TeamPeerRecord {
                        peer_id: ep.to_string(),
                        name: h.host_name,
                        relays,
                        addrs,
                        added_at_ms: h.last_seen_at_ms,
                    },
                    h.host_id,
                ))
            })
            .collect();
        candidates.sort_by_key(|(stale, rank, ver, p, _)| {
            (
                *stale,
                *rank,
                std::cmp::Reverse(*ver),
                std::cmp::Reverse(p.added_at_ms),
            )
        });
        ensure!(
            !candidates.is_empty(),
            "No active host found for teammate share"
        );
        let (root, host_id) = (self.root.clone(), self.host_id.clone());
        let local_ep = tokio::task::spawn_blocking(move || load_local_ep(&root, &host_id))
            .await
            .context("joining local endpoint key load")??;
        let att = dir
            .mint_attestation(core, local_ep)
            .await?
            .filter(|t| !t.is_empty())
            .context("Team directory did not return an attestation")?;
        Ok((
            candidates
                .into_iter()
                .map(|(_, _, _, p, hid)| (p, hid))
                .collect(),
            Some(att),
            Some(r.version),
        ))
    }

    async fn rpc_across_targets(
        &self,
        r: &RemoteRoute,
        req: &TeamRequest,
    ) -> Result<(TeamResponse, String)> {
        let (targets, att, _) = self.resolve_route_targets(r).await?;
        let (mut last_resp, mut last_err) = (None, None);
        for (peer, hid) in targets {
            match self.rpc_checked(&peer, att.clone(), req, false).await {
                Ok((TeamResponse::Error { code, message }, _))
                    if is_retryable_host_refusal(&code) =>
                {
                    last_resp = Some((TeamResponse::Error { code, message }, hid));
                }
                Ok((TeamResponse::Brief { brief: None }, _)) => {
                    last_resp = Some((TeamResponse::Brief { brief: None }, hid));
                }
                Ok((resp, _)) => return Ok((resp, hid)),
                Err(err) => last_err = Some(err),
            }
        }
        if let Some(resp) = last_resp {
            return Ok(resp);
        }
        Err(last_err.unwrap_or_else(|| anyhow!("No active host found for teammate share")))
    }

    async fn save_pending_request_route(
        &self,
        req_id: &str,
        peer_id: &str,
        from: &str,
        share_id: &str,
        is_hosted_route: bool,
    ) -> Result<()> {
        let (root, host, core_opt) = (self.root.clone(), self.host_id.clone(), self.core.clone());
        let now = chrono::Utc::now().timestamp_millis();
        let route = RemoteRequestRoute {
            request_id: req_id.into(),
            peer_id: peer_id.into(),
            caller_thread_id: from.into(),
            share_id: share_id.into(),
            deadline_ms: now.saturating_add(REQUEST_ROUTE_TTL_MS),
            state: if is_hosted_route {
                "pending_hosted"
            } else {
                "pending"
            }
            .into(),
        };
        let rt = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let _g = super::rpcs::lock_share_mutations();
            if is_hosted_route && let Some(ref core) = core_opt {
                super::set_hosted_outbound_fence_durable(&mut core.state.store.lock(), true)?;
                // Schedule independent expiry/recovery INSIDE the blocking closure right after
                // raising the fence so cancelling the outer tool future cannot strand `uv=10`.
                schedule_hosted_fence_reconcile_on(core, &rt);
            }
            let mut db = TeamSharingDb::open(&root, &host)?;
            db.upsert_request_route_durable(&route).inspect_err(|_| {
                if is_hosted_route && let Some(ref core) = core_opt {
                    super::lower_hosted_fence_if_idle(core, &db, now);
                }
            })
        })
        .await
        .context("joining request route save")?
    }

    async fn cleanup_rejected_request_route(&self, req_id: &str, is_hosted_route: bool) {
        let (root, core_opt, req_id) = (self.root.clone(), self.core.clone(), req_id.to_owned());
        let now = chrono::Utc::now().timestamp_millis();
        let _ = tokio::task::spawn_blocking(move || {
            let _g = super::rpcs::lock_share_mutations();
            if let Ok(Some(mut db)) = TeamSharingDb::open_if_exists(&root) {
                let _ = db.delete_request_route(&req_id);
                if is_hosted_route && let Some(ref core) = core_opt {
                    super::lower_hosted_fence_if_idle(core, &db, now);
                }
            }
        })
        .await;
    }

    fn peer_for_route(&self, r: &RemoteRoute) -> Result<TeamPeerRecord> {
        let id: EndpointId = r
            .owner_id
            .parse()
            .map_err(|_| anyhow!("Invalid peer endpoint ID"))?;
        ensure!((self.auth_check)(&id), "Teammate access revoked");
        TeamPeersConfig::load_for_host(&self.root, &self.host_id)?
            .find(&r.owner_id)
            .cloned()
            .ok_or_else(|| anyhow!("No paired teammate record"))
    }

    async fn cache_discovered_brief_routes(
        &self,
        r: &RemoteRoute,
        serving_host: &str,
        rec: &super::ExternalThreadRecords,
    ) {
        let Some(docs) = rec.records.get("artifacts").and_then(Value::as_array) else {
            return;
        };
        let exp = chrono::Utc::now()
            .timestamp_millis()
            .saturating_add(ROUTE_LEASE_MS);
        let ns = r.namespace.clone();
        let brief_host = if serving_host.is_empty() {
            r.host_id.clone()
        } else {
            serving_host.to_owned()
        };
        let brief_routes: Vec<RemoteRoute> = docs
            .iter()
            .filter(|d| d["kind"].as_str() == Some("brief"))
            .filter_map(|d| d["id"].as_str().filter(|s| !s.is_empty()))
            .map(|id| RemoteRoute {
                namespace: ns.clone(),
                root_share_id: r.root_share_id.clone(),
                version: r.version,
                object_kind: "brief".into(),
                object_id: id.to_owned(),
                owner_id: r.owner_id.clone(),
                host_id: brief_host.clone(),
                expires_at_ms: exp,
            })
            .collect();
        if brief_routes.is_empty() {
            return;
        }
        if !ns.starts_with("oss:") {
            let _ = save_remote_routes(&self.root, &self.host_id, brief_routes).await;
            return;
        }
        let (root, host, owner) = (self.root.clone(), self.host_id.clone(), r.owner_id.clone());
        let _ = tokio::task::spawn_blocking(move || {
            let _g = super::rpcs::lock_share_mutations();
            if TeamPeersConfig::load_for_host(&root, &host)?
                .find(&owner)
                .is_some()
            {
                TeamSharingDb::open(&root, &host)?.upsert_remote_routes_batch(&brief_routes)?;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await;
    }
}

impl ExternalTeamTransport for IrohTeamTransport {
    fn read_thread<'a>(
        &'a self,
        r: &'a RemoteRoute,
        view: ThreadView,
        before: Option<i64>,
    ) -> ExtFut<'a, ExternalReadThreadResponse> {
        Box::pin(async move {
            let min_ver = r.namespace.starts_with("dir:").then_some(r.version);
            let req = TeamRequest::ReadThread {
                share_id: r.root_share_id.clone(),
                thread_id: r.object_id.clone(),
                view,
                before,
                min_share_set_version: min_ver,
            };
            let (resp, serving_host) = self.rpc_across_targets(r, &req).await?;
            match resp {
                TeamResponse::Thread(resp) => {
                    if let ExternalReadThreadResponse::Records(ref rec) = resp {
                        self.cache_discovered_brief_routes(r, &serving_host, rec)
                            .await;
                    }
                    Ok(resp)
                }
                other => Err(resp_err(other, "ReadThread")),
            }
        })
    }

    fn read_brief<'a>(
        &'a self,
        r: &'a RemoteRoute,
        id: &'a str,
    ) -> ExtFut<'a, Option<ExternalBrief>> {
        Box::pin(async move {
            let min_ver = r.namespace.starts_with("dir:").then_some(r.version);
            let req = TeamRequest::ReadBrief {
                share_id: r.root_share_id.clone(),
                brief_id: id.into(),
                min_share_set_version: min_ver,
            };
            match self.rpc_across_targets(r, &req).await?.0 {
                TeamResponse::Brief { brief } => Ok(brief),
                other => Err(resp_err(other, "ReadBrief")),
            }
        })
    }

    fn warp_send<'a>(
        &'a self,
        r: &'a RemoteRoute,
        from: &'a str,
        req_id: &'a str,
        kind: ExternalContextKind,
        text: &'a str,
    ) -> ExtFut<'a, Value> {
        Box::pin(async move {
            let (targets, att, min_ver) = self.resolve_route_targets(r).await?;
            let is_request = kind == ExternalContextKind::Request;
            let is_hosted_route = r.namespace.starts_with("dir:");
            let req = TeamRequest::WarpSend {
                share_id: r.root_share_id.clone(),
                thread_id: r.object_id.clone(),
                from_thread_id: from.into(),
                request_id: req_id.into(),
                kind,
                text: text.into(),
                min_share_set_version: min_ver,
            };
            let mut last_err = None;
            for (cand, _) in targets {
                let mut lease = self.acquire_lease()?;
                match self.connect_target(&cand, att.clone(), &mut lease).await {
                    Ok((_, _, false)) if is_request => {
                        last_err = Some(anyhow!("{NO_REPLY_ERR}"));
                        continue;
                    }
                    Ok(_) => drop(lease),
                    Err(err) => {
                        last_err = Some(err);
                        continue;
                    }
                }
                if is_request {
                    self.save_pending_request_route(
                        req_id,
                        &cand.peer_id,
                        from,
                        &r.root_share_id,
                        is_hosted_route,
                    )
                    .await?;
                }
                match self
                    .rpc_checked(&cand, att.clone(), &req, is_request)
                    .await?
                {
                    (
                        TeamResponse::WarpSent {
                            request_id,
                            queued_id,
                        },
                        _,
                    ) => {
                        ensure!(request_id == req_id, "Unexpected WarpSend response");
                        return Ok(json!({"requestId": request_id, "queuedId": queued_id}));
                    }
                    // Only clean up / fall back when the FIRST attempt received a pre-acceptance
                    // refusal: if `retried` is true, the original pooled attempt may already have
                    // accepted the request before its ACK was lost, so we must keep the reply route.
                    (TeamResponse::Error { code, message }, false)
                        if is_pre_acceptance_refusal(&code) =>
                    {
                        if is_request {
                            self.cleanup_rejected_request_route(req_id, is_hosted_route)
                                .await;
                        }
                        let retryable = is_retryable_host_refusal(&code);
                        let err = resp_err(TeamResponse::Error { code, message }, "WarpSend");
                        if retryable {
                            last_err = Some(err);
                            continue;
                        }
                        return Err(err);
                    }
                    // Ambiguous outcome (pooled retry, `internal` after durable enqueue, or
                    // unexpected variant): preserve pending route/fence and NEVER retry elsewhere.
                    (other, _) => return Err(resp_err(other, "WarpSend")),
                }
            }
            Err(last_err.unwrap_or_else(|| anyhow!("No active host found for teammate share")))
        })
    }
}

pub struct HostedShareDiscovery {
    pub threads: Vec<ExternalThreadSummary>,
    pub truncated: bool,
    pub errors: Vec<String>,
}

fn is_pre_acceptance_refusal(code: &str) -> bool {
    matches!(
        code,
        "not_found"
            | "revoked"
            | "attestation_expired"
            | "permission_denied"
            | "version_stale"
            | "writes_paused"
            | "team_off"
            | "bad_request"
            | "busy"
    )
}

fn is_retryable_host_refusal(code: &str) -> bool {
    matches!(code, "version_stale" | "not_found" | "busy")
}

pub(crate) fn hosted_share_route(s: &DirectoryShare, ns: &str, exp: i64) -> RemoteRoute {
    RemoteRoute {
        namespace: ns.to_owned(),
        root_share_id: s.share_id.clone(),
        version: s.version,
        object_kind: s.target_kind.as_str().to_owned(),
        object_id: s.target_id.clone(),
        owner_id: s.owner_id.clone(),
        host_id: super::encode_route_hosts(&s.host_ids),
        expires_at_ms: exp,
    }
}

fn is_old_peer_members_code(code: &str) -> bool {
    matches!(code, "bad_request" | "unsupported" | "unsupported_version")
}

async fn with_team_db_mut<T, F>(root: &Path, host: &str, f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut TeamSharingDb) -> Result<T> + Send + 'static,
{
    let (root, host) = (root.to_path_buf(), host.to_owned());
    tokio::task::spawn_blocking(move || {
        let _g = super::rpcs::lock_share_mutations();
        f(&mut TeamSharingDb::open(&root, &host)?)
    })
    .await
    .context("joining team db update")?
}

pub(crate) fn hosted_share_root_route(s: &DirectoryShare, ns: &str, exp: i64) -> RemoteRoute {
    RemoteRoute {
        object_kind: "share".to_owned(),
        object_id: s.share_id.clone(),
        ..hosted_share_route(s, ns, exp)
    }
}

type PeerGrantWatermark = HashMap<(PathBuf, String), i64>;
static PEER_GRANT_APPLIED: LazyLock<Mutex<PeerGrantWatermark>> = LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) async fn sync_hosted_directory_routes(
    root: &Path,
    host: &str,
    namespace: String,
    shares: &[DirectoryShare],
) -> Result<()> {
    sync_hosted_directory_routes_for_owner(root, host, namespace, None, shares).await
}

pub(crate) async fn sync_hosted_directory_routes_for_owner(
    root: &Path,
    host: &str,
    namespace: String,
    owner_check: Option<Option<String>>,
    shares: &[DirectoryShare],
) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    let exp = now.saturating_add(ROUTE_LEASE_MS);
    let mut active_shares = Vec::with_capacity(shares.len());
    let mut routes = Vec::with_capacity(shares.len() * 2);
    for s in shares {
        let normalized_hosts = super::decode_route_hosts(&super::encode_route_hosts(&s.host_ids));
        active_shares.push((s.share_id.clone(), s.version, normalized_hosts));
        routes.push(hosted_share_route(s, &namespace, exp));
        routes.push(hosted_share_root_route(s, &namespace, exp));
    }
    with_team_db_mut(root, host, move |db| {
        db.sync_hosted_directory_routes_for_owner(
            &namespace,
            owner_check.as_ref().map(Option::as_deref),
            &active_shares,
            &routes,
            now,
        )
    })
    .await
}

pub(crate) async fn save_remote_routes(
    root: &Path,
    host: &str,
    routes: Vec<RemoteRoute>,
) -> Result<()> {
    if routes.is_empty() {
        return Ok(());
    }
    with_team_db_mut(root, host, move |db| db.upsert_remote_routes_batch(&routes)).await
}

pub fn shared_transport(c: &Core) -> Arc<IrohTeamTransport> {
    TRANSPORTS
        .lock()
        .entry((c.state.root.clone(), c.state.host.clone()))
        .or_insert_with(|| IrohTeamTransport::for_daemon(c))
        .clone()
}

fn for_root(root: &Path, f: impl Fn(&IrohTeamTransport)) {
    let list: Vec<_> = TRANSPORTS
        .lock()
        .iter()
        .filter(|((r, _), _)| r == root)
        .map(|(_, t)| t.clone())
        .collect();
    list.iter().for_each(|t| f(t));
}

pub(crate) fn evict_peer_in_all_transports(root: &Path, peer: &EndpointId) {
    for_root(root, |t| t.evict(peer));
    PEER_GRANT_APPLIED
        .lock()
        .remove(&(root.to_path_buf(), oss_namespace(&peer.to_string())));
}

pub(crate) fn clear_outbound_pool(root: &Path) {
    for_root(root, |t| t.clear());
    HOSTED_PEER_RELAYS.lock().remove(root);
    PEER_GRANT_APPLIED.lock().retain(|(r, _), _| r != root);
    let stops: Vec<_> = {
        let mut g = OUTBOX.lock();
        let keys: Vec<_> = g
            .workers
            .keys()
            .filter(|(r, _)| r == root)
            .cloned()
            .collect();
        keys.into_iter()
            .filter_map(|k| g.workers.remove(&k))
            .collect()
    };
    for tx in stops {
        let _ = tx.send(true);
    }
}

fn outbox_notify(root: &Path) -> Arc<Notify> {
    OUTBOX
        .lock()
        .notify
        .entry(root.to_path_buf())
        .or_insert_with(|| Arc::new(Notify::new()))
        .clone()
}

fn build_outbox_entry(
    reply: &crate::delegation::UndeliveredExternalReply,
    now: i64,
) -> TeamReplyOutboxEntry {
    let make_payload = |text: &str, truncated: bool| {
        let mut obj = json!({
            "externalRequestId": reply.external_request_id,
            "shareId": reply.share_id,
            "threadId": reply.thread_id,
            "failed": reply.failed,
            "text": text,
            "truncated": truncated,
        });
        if let Some(e) = &reply.caller_email {
            obj["callerEmail"] = json!(e);
        }
        if let Some(d) = &reply.caller_company_domain {
            obj["callerCompanyDomain"] = json!(d);
        }
        if reply.caller_verified_org {
            obj["callerVerifiedOrg"] = json!(true);
        }
        obj
    };
    let fits = |text: &str, truncated: bool| -> bool {
        let raw = json!({"thread": reply.thread_id, "requestId": reply.external_request_id, "payload": make_payload(text, truncated)}).to_string();
        super::frame_external_context(
            ExternalContextKind::Reply,
            &reply.peer_id,
            &reply.share_id,
            &raw,
        )
        .len()
            <= MAX_REPLY_FRAMED_BYTES
    };
    let mut end = reply
        .text
        .char_indices()
        .nth(MAX_REPLY_TEXT_CHARS)
        .map_or(reply.text.len(), |(i, _)| i);
    let mut truncated_flag = end < reply.text.len();
    if !fits(&reply.text[..end], truncated_flag) {
        truncated_flag = true;
        let (mut lo, mut hi) = (0usize, end);
        while lo < hi {
            let mid = reply.text.floor_char_boundary(lo + (hi - lo).div_ceil(2));
            if mid <= lo {
                break;
            }
            if fits(&reply.text[..mid], true) {
                lo = mid;
            } else {
                hi = reply.text.floor_char_boundary(mid - 1);
            }
        }
        end = lo;
    }
    TeamReplyOutboxEntry {
        request_id: reply.local_request_id.clone(),
        peer_id: reply.peer_id.clone(),
        payload_json: make_payload(&reply.text[..end], truncated_flag).to_string(),
        attempts: 0,
        next_retry_ms: now,
        deadline_ms: now.saturating_add(REQUEST_ROUTE_TTL_MS),
    }
}

static OUTBOX_DB_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock_outbox_db() -> parking_lot::MutexGuard<'static, ()> {
    OUTBOX_DB_LOCK.lock()
}

pub(crate) fn enqueue_settled_external_replies(root: &Path, settled: &[SettledEntry]) {
    let mut host = None;
    let mut replies = Vec::new();
    for e in settled.iter().filter(|e| e.expects_external_reply) {
        if let Caller::ExternalTeam {
            peer_id,
            email,
            company_domain,
            verified_org,
            share_id,
            request_id,
        } = &e.caller
            && !request_id.is_empty()
        {
            host.get_or_insert(e.host.as_str());
            replies.push(crate::delegation::UndeliveredExternalReply {
                local_request_id: e.request_id.clone(),
                external_request_id: request_id.clone(),
                peer_id: peer_id.clone(),
                caller_email: email.clone(),
                caller_company_domain: company_domain.clone(),
                caller_verified_org: *verified_org,
                share_id: share_id.clone(),
                thread_id: e.thread_id.clone(),
                failed: e.failed,
                text: e.text.clone(),
            });
        }
    }
    let Some(host) = host else { return };
    let now = chrono::Utc::now().timestamp_millis();
    {
        let _g = lock_outbox_db();
        let Ok(mut db) = TeamSharingDb::open(root, host) else {
            invalidate_reconcile(root);
            outbox_notify(root).notify_one();
            warn!("failed opening team-sharing.sqlite to enqueue external replies");
            return;
        };
        for reply in &replies {
            if let Err(err) = db.enqueue_reply(&build_outbox_entry(reply, now)) {
                invalidate_reconcile(root);
                warn!(error = %format!("{err:#}"), "failed enqueuing external reply");
            }
        }
    }
    outbox_notify(root).notify_one();
}

#[derive(Clone, Default)]
pub(super) struct ReplyCaller {
    pub(super) email: Option<String>,
    pub(super) company_domain: Option<String>,
    pub(super) verified_org: bool,
}

impl ReplyCaller {
    fn is_hosted(&self) -> bool {
        self.email.is_some() || self.verified_org
    }
}

struct OutboxPayload {
    ext_id: String,
    share_id: String,
    thread_id: String,
    caller: ReplyCaller,
    payload: Value,
}

fn parse_outbox_payload(raw: &str) -> Option<OutboxPayload> {
    let mut v = serde_json::from_str::<Value>(raw).ok()?;
    let (ext_id, share_id, thread_id) = (
        v["externalRequestId"].as_str()?.to_owned(),
        v["shareId"].as_str()?.to_owned(),
        v["threadId"].as_str()?.to_owned(),
    );
    let m = v.as_object_mut()?;
    let take_str = |m: &mut serde_json::Map<String, Value>, k| {
        m.remove(k).and_then(|x| x.as_str().map(str::to_owned))
    };
    let caller = ReplyCaller {
        email: take_str(m, "callerEmail"),
        company_domain: take_str(m, "callerCompanyDomain"),
        verified_org: m
            .remove("callerVerifiedOrg")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
    };
    Some(OutboxPayload {
        ext_id,
        share_id,
        thread_id,
        caller,
        payload: v,
    })
}

pub(super) async fn reply_still_authorized_async(
    c: &Core,
    peer_id: &str,
    caller: &ReplyCaller,
    share_id: &str,
    thread_id: &str,
) -> Result<bool> {
    let (core, peer_id, caller, share_id, thread_id) = (
        c.clone(),
        peer_id.to_owned(),
        caller.clone(),
        share_id.to_owned(),
        thread_id.to_owned(),
    );
    tokio::task::spawn_blocking(move || {
        let Ok(ep) = peer_id.parse::<EndpointId>() else {
            return Ok(false);
        };
        let cfg = core.state.config.lock().team_sharing;
        if !sharing_enabled(&core) {
            return Ok(false);
        }
        let is_hosted = caller.is_hosted();
        let Some(db) = TeamSharingDb::open_if_exists_read_only(&core.state.root)? else {
            return Ok(false);
        };
        if is_hosted {
            if !cfg.hosted_directory_enabled {
                bail!("Hosted directory temporarily disabled");
            }
            if let Some(sub) = super::hosted_owner_check(&core) {
                if sub.is_none() {
                    bail!("Hosted directory session unavailable");
                }
                if let Some(msg) = db.directory_owner_block_reason(sub.as_deref())? {
                    bail!("{msg}");
                }
            }
            if let Some(msg) = db.directory_policy_freshness_error()? {
                bail!("{msg}");
            }
        }
        if !is_hosted && !is_known_peer_in_memory(&core.state.root, &core.state.host, &ep) {
            return Ok(false);
        }
        let ext_caller = ExternalCallerIdentity {
            peer_id,
            email: caller.email,
            company_domain: caller.company_domain,
            verified_org: caller.verified_org,
        };
        let st = core.state.reader.lock();
        let req = ShareAccessRequest {
            caller: &ext_caller,
            share_id: &share_id,
            target_thread_id: &thread_id,
            mode: ExternalAccessMode::Read,
            min_share_set_version: None,
        };
        match evaluate_share_access(&st, &db, &cfg, req)? {
            Ok(_) => Ok(true),
            Err(super::AuthDenyReason::SharingOff)
                if is_hosted && cfg.iroh_enabled != Some(false) =>
            {
                bail!("Hosted directory policy expired")
            }
            Err(_) => Ok(false),
        }
    })
    .await
    .context("joining reply authorization re-check")?
}

async fn finish_outbox_entry(
    core: Core,
    local_id: String,
    attempts: i64,
    done: bool,
) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        if done {
            core.state
                .store
                .lock()
                .mark_external_reply_delivered(&local_id)?;
        }
        let _g = lock_outbox_db();
        if let Some(mut db) = TeamSharingDb::open_if_exists(&core.state.root)? {
            if done {
                db.ack_reply(&local_id)?;
            } else {
                let backoff = (5_000_i64 << attempts.min(4)).min(60_000);
                db.mark_reply_attempt(
                    &local_id,
                    chrono::Utc::now()
                        .timestamp_millis()
                        .saturating_add(backoff),
                )?;
            }
        }
        Ok(())
    })
    .await
    .context("joining outbox entry update")?
}

type FlushAttCache = Option<(Option<Option<String>>, Option<String>)>;

async fn deliver_hosted_outbox_entry(
    c: &Core,
    transport: &IrohTeamTransport,
    hosted_on: bool,
    local_ep: Option<EndpointId>,
    flush_att: &mut FlushAttCache,
    peer_id: &str,
    msg: OutboxPayload,
) -> DeliverOutcome {
    if !sharing_enabled(c) {
        return DeliverOutcome::PermanentReject;
    }
    if !hosted_on {
        return DeliverOutcome::TransientError;
    }
    let cur_owner = super::hosted_owner_check(c);
    if matches!(cur_owner, Some(None)) {
        *flush_att = None;
        return DeliverOutcome::TransientError;
    }
    let Ok(target_ep) = peer_id.parse::<EndpointId>() else {
        return DeliverOutcome::PermanentReject;
    };
    if flush_att.as_ref().is_none_or(|(o, _)| o != &cur_owner) {
        let minted = match local_ep {
            Some(ep) => mint_hosted_attestation(c, ep).await,
            None => None,
        };
        if super::hosted_owner_check(c) != cur_owner {
            *flush_att = None;
            return DeliverOutcome::TransientError;
        }
        *flush_att = Some((cur_owner, minted));
    }
    let Some(att) = flush_att.as_ref().and_then(|(_, o)| o.clone()) else {
        return DeliverOutcome::TransientError;
    };
    let relays = super::iroh_protocol::filter_trusted_hosted_relays(
        c,
        hosted_peer_relays_async(&c.state.root, target_ep).await,
    );
    #[cfg(test)]
    let addrs = HOSTED_PEER_TEST_ADDRS
        .lock()
        .get(&(c.state.root.clone(), target_ep))
        .cloned()
        .unwrap_or_default();
    #[cfg(not(test))]
    let addrs = Vec::new();
    let peer = TeamPeerRecord {
        peer_id: peer_id.to_owned(),
        name: String::new(),
        relays,
        addrs,
        added_at_ms: 0,
    };
    transport
        .deliver_result_outcome(c, &peer, Some(att), msg)
        .await
}

pub async fn flush_reply_outbox_with(c: &Core, transport: &IrohTeamTransport) -> Result<usize> {
    let now = chrono::Utc::now().timestamp_millis();
    let target_gen = {
        let mut g = OUTBOX.lock();
        let e = g
            .reconcile_gen
            .entry(c.state.root.clone())
            .or_insert((1, 0));
        (e.0 != e.1).then_some(e.0)
    };
    let core_rec = c.clone();
    let (due, peers, local_ep) = tokio::task::spawn_blocking(move || {
        if let Some(want_gen) = target_gen {
            let missing = core_rec.state.store.lock().undelivered_external_replies()?;
            #[cfg(test)]
            if let Some((hit, go)) = BEFORE_RECONCILE_FINISH_GATE
                .lock()
                .remove(&core_rec.state.root)
            {
                let _ = hit.send(());
                let _ = go.recv();
            }
            if !missing.is_empty() {
                let _g = lock_outbox_db();
                let mut db = TeamSharingDb::open(&core_rec.state.root, &core_rec.state.host)?;
                let have: HashSet<String> = db
                    .due_replies(i64::MAX)?
                    .into_iter()
                    .map(|r| r.request_id)
                    .collect();
                for m in missing
                    .into_iter()
                    .filter(|m| !have.contains(&m.local_request_id))
                {
                    db.enqueue_reply(&build_outbox_entry(&m, now))?;
                }
            }
            let mut g = OUTBOX.lock();
            if let Some(e) = g.reconcile_gen.get_mut(&core_rec.state.root)
                && e.0 == want_gen
            {
                e.1 = want_gen;
            }
        }
        let due = {
            let _g = lock_outbox_db();
            match TeamSharingDb::open_if_exists(&core_rec.state.root)? {
                Some(db) => db.due_replies(now)?,
                None => Vec::new(),
            }
        };
        let peers = TeamPeersConfig::load_for_host(&core_rec.state.root, &core_rec.state.host)?;
        let local_ep = (!due.is_empty())
            .then(|| load_local_ep(&core_rec.state.root, &core_rec.state.host).ok())
            .flatten();
        Ok::<_, anyhow::Error>((due, peers, local_ep))
    })
    .await
    .context("reading team_reply_outbox")??;

    let (mut delivered, mut finish_err) = (0, None);
    // Mint local hosted attestation at most once per flush across all hosted due entries.
    let mut flush_att: FlushAttCache = None;
    for entry in due {
        let hosted_on = c.state.config.lock().team_sharing.hosted_directory_enabled;
        let outcome = match (
            now <= entry.deadline_ms,
            parse_outbox_payload(&entry.payload_json),
        ) {
            (true, Some(msg)) if !msg.caller.is_hosted() => match peers.find(&entry.peer_id) {
                Some(p) => transport.deliver_result_outcome(c, p, None, msg).await,
                None => DeliverOutcome::PermanentReject,
            },
            (true, Some(msg)) => {
                deliver_hosted_outbox_entry(
                    c,
                    transport,
                    hosted_on,
                    local_ep,
                    &mut flush_att,
                    &entry.peer_id,
                    msg,
                )
                .await
            }
            _ => DeliverOutcome::PermanentReject,
        };
        let done = matches!(
            outcome,
            DeliverOutcome::Delivered | DeliverOutcome::PermanentReject
        );
        if let Err(err) =
            finish_outbox_entry(c.clone(), entry.request_id, entry.attempts, done).await
        {
            if finish_err.is_none() {
                finish_err = Some(err);
            }
            continue;
        }
        delivered += usize::from(matches!(outcome, DeliverOutcome::Delivered));
    }
    if let Some(err) = finish_err {
        return Err(err);
    }
    Ok(delivered)
}

pub(crate) fn should_park_outbox_worker(flush_ok: bool, root: &Path) -> bool {
    flush_ok
        && OUTBOX
            .lock()
            .reconcile_gen
            .get(root)
            .is_some_and(|(w, d)| w == d)
        && match TeamSharingDb::open_if_exists_read_only(root) {
            Ok(None) => true,
            Ok(Some(db)) => db.due_replies(i64::MAX).is_ok_and(|v| v.is_empty()),
            Err(_) => false,
        }
}

enum FenceReconcile {
    Idle,
    WaitUntil(Duration),
    RetrySoon,
}

type FenceReaperMap = HashMap<PathBuf, (Arc<Notify>, bool)>;
static HOSTED_FENCE_REAPER: LazyLock<Mutex<FenceReaperMap>> = LazyLock::new(Default::default);

async fn reconcile_hosted_outbound_fence(core: &Core) -> FenceReconcile {
    let core = core.clone();
    tokio::task::spawn_blocking(move || {
        let _g = super::rpcs::lock_share_mutations();
        let now = chrono::Utc::now().timestamp_millis();
        let next_dl = match TeamSharingDb::open_if_exists(&core.state.root) {
            Ok(Some(mut db)) => match db.prune_expired_pending_hosted_routes(now) {
                Ok(dl) => dl,
                Err(_) => return FenceReconcile::RetrySoon,
            },
            Ok(None) => None,
            Err(_) => return FenceReconcile::RetrySoon,
        };
        match next_dl {
            Some(dl) => FenceReconcile::WaitUntil(Duration::from_millis((dl - now).max(1) as u64)),
            None => {
                match super::set_hosted_outbound_fence_durable(&mut core.state.store.lock(), false)
                {
                    Ok(()) => FenceReconcile::Idle,
                    Err(_) => FenceReconcile::RetrySoon,
                }
            }
        }
    })
    .await
    .unwrap_or(FenceReconcile::RetrySoon)
}

pub(crate) fn wake_hosted_fence_reaper(root: &Path) {
    if let Some((n, dirty)) = HOSTED_FENCE_REAPER.lock().get_mut(root) {
        *dirty = true;
        n.notify_one();
    }
}

/// Schedules an independent, self-terminating per-root maintenance task that prunes expired
/// `pending_hosted` routes, recovers from post-fence DB failures with bounded retry backoff,
/// and lowers `HOSTED_OUTBOUND_FENCE_TASK` even after Iroh sharing is disabled and stops the
/// reply outbox worker. Exits cleanly as soon as the fence is idle.
pub(crate) fn schedule_hosted_fence_reconcile(c: &Core) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        schedule_hosted_fence_reconcile_on(c, &handle);
    }
}

fn schedule_hosted_fence_reconcile_on(c: &Core, handle: &tokio::runtime::Handle) {
    let root = c.state.root.clone();
    let notify = {
        let mut g = HOSTED_FENCE_REAPER.lock();
        if let Some((n, dirty)) = g.get_mut(&root) {
            *dirty = true;
            n.notify_one();
            return;
        }
        let n = Arc::new(Notify::new());
        g.insert(root.clone(), (n.clone(), false));
        n
    };
    let core = c.clone();
    handle.spawn(async move {
        #[cfg(test)]
        let retry_base = Duration::from_millis(50);
        #[cfg(not(test))]
        let retry_base = Duration::from_secs(5);
        let mut backoff = retry_base;
        loop {
            if let Some((_, dirty)) = HOSTED_FENCE_REAPER.lock().get_mut(&root) {
                *dirty = false;
            }
            match reconcile_hosted_outbound_fence(&core).await {
                FenceReconcile::Idle => {
                    let mut g = HOSTED_FENCE_REAPER.lock();
                    if g.get(&root).is_some_and(|(_, dirty)| *dirty) {
                        continue;
                    }
                    g.remove(&root);
                    break;
                }
                FenceReconcile::WaitUntil(dur) => {
                    backoff = retry_base;
                    tokio::select! {
                        biased;
                        () = notify.notified() => {}
                        () = tokio::time::sleep(dur) => {}
                    }
                }
                FenceReconcile::RetrySoon => {
                    let wait = backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                    tokio::select! {
                        biased;
                        () = notify.notified() => {}
                        () = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    });
}

pub(crate) async fn run_reply_outbox_loop(
    core: Core,
    transport_fn: impl Fn(&Core) -> Arc<IrohTeamTransport>,
    retry_interval: Duration,
    mut stop: watch::Receiver<bool>,
) {
    let notify = outbox_notify(&core.state.root);
    while !*stop.borrow() {
        let tr = transport_fn(&core);
        let flush_ok = flush_reply_outbox_with(&core, &tr).await.is_ok();
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            () = notify.notified() => {}
            () = tokio::time::sleep(retry_interval) => {
                if should_park_outbox_worker(flush_ok, &core.state.root) {
                    tokio::select! {
                        biased;
                        _ = stop.changed() => break,
                        () = notify.notified() => {}
                    }
                }
            }
        }
    }
}

/// Spawns one lightweight per-daemon worker draining `team_reply_outbox` whenever
/// external turns settle (and recovering undelivered settled turns after restart).
pub(crate) fn ensure_reply_outbox_worker(c: &Core) {
    let key = (c.state.root.clone(), c.state.host.clone());
    let rx = {
        let mut g = OUTBOX.lock();
        if g.workers.contains_key(&key) {
            return;
        }
        let (tx, rx) = watch::channel(false);
        g.workers.insert(key, tx);
        rx
    };
    let core = c.clone();
    tokio::spawn(run_reply_outbox_loop(
        core,
        shared_transport,
        Duration::from_secs(10),
        rx,
    ));
}
