//! Direct Iroh P2P protocol (`river-pilot/team/1`) for background team context sharing.
//!
//! Serves known teammates inside [`Pool::Team`] (strangers/pairing in [`Pool::Stranger`])
//! with a hard 256 KiB incremental frame cap, bounded streams & blocking RPC concurrency,
//! QUIC-authenticated `EndpointId` identity, race-free revocation re-checks before AND after
//! [`Unwelcomed::welcome`], and per-RPC [`ExternalTeamAuthContext`] + `share_set_version` checks.

use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, LazyLock, Weak},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use futures_util::stream::{FuturesUnordered, StreamExt};
use parking_lot::Mutex;
use river_pilot_net::{
    Close, CloseCode, EndpointId, Pool, Protocol, Unwelcomed, Welcomed,
    endpoint::STEP_DEADLINE,
    iroh::endpoint::{RecvStream, SendStream},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{io::AsyncReadExt as _, sync::Semaphore, time::timeout};
use tracing::{debug, info, warn};

use super::{
    AuthDenyReason, EXTERNAL_WIRE_MAX_BYTES, ExternalBrief, ExternalCallerIdentity,
    ExternalContextKind, ExternalGrantsList, ExternalReadThreadQuery, ExternalReadThreadResponse,
    ExternalTeamAuthContext, ExternalTurnInput, ExternalWarpThreads, TeamPeersConfig,
    TeamSharingDb, enqueue_external_turn, frame_external_context,
    metrics::{
        ConnRefuseReason, FrameRejectReason, RevokeRecheckPoint, TeamMetrics, inc, shared_metrics,
    },
    peers_config::{
        PairDecision, TeamPairOffers, is_known_peer_in_memory, shared_offers, shared_peer_set,
    },
};
use crate::{
    app::Core,
    delegation::{PeerEvent, PeerKind},
    records::ThreadView,
};

pub const TEAM_ALPN: &[u8] = b"river-pilot/team/1";
pub const TEAM_WIRE_VERSION: u32 = 1;
pub const TEAM_MAX_FRAME_BYTES: usize = EXTERNAL_WIRE_MAX_BYTES;
pub const MAX_TEAM_BIDI_STREAMS: u32 = 8;
const MAX_TEAM_BLOCKING_RPCS: usize = 16;

type Serving = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
type PeerLines = HashMap<EndpointId, Vec<(usize, Weak<Welcomed>)>>;
static LINES: LazyLock<Mutex<HashMap<PathBuf, Arc<TeamLines>>>> = LazyLock::new(Default::default);
static RPC_SEM: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_TEAM_BLOCKING_RPCS)));

#[cfg(test)]
type Gate = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);
#[cfg(test)]
static GATES: LazyLock<Mutex<HashMap<(&'static str, String), Gate>>> =
    LazyLock::new(Default::default);
#[cfg(test)]
static TEST_WELCOMES: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);
#[cfg(test)]
pub(crate) fn test_welcomes(host: &str) -> usize {
    TEST_WELCOMES.lock().get(host).copied().unwrap_or(0)
}
#[cfg(test)]
pub(crate) fn arm_welcome_gate(point: &'static str, host: &str) -> Gate {
    let p = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    GATES.lock().insert((point, host.to_owned()), p.clone());
    p
}
#[cfg(test)]
async fn hit_gate(point: &'static str, host: &str) {
    let g = GATES.lock().remove(&(point, host.to_owned()));
    if let Some((a, b)) = g {
        a.notify_one();
        b.notified().await;
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum TeamRequest {
    Hello {
        version: u32,
        #[serde(default)]
        host_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attestation: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        relays: Vec<String>,
    },
    Pair {
        code: String,
        name: String,
        #[serde(default)]
        relays: Vec<String>,
        #[serde(default)]
        addrs: Vec<String>,
    },
    ListGrants,
    ListWarpThreads {
        share_id: String,
        #[serde(default)]
        min_share_set_version: Option<i64>,
    },
    ReadThread {
        share_id: String,
        thread_id: String,
        view: ThreadView,
        #[serde(default)]
        before: Option<i64>,
        #[serde(default)]
        min_share_set_version: Option<i64>,
    },
    ReadBrief {
        share_id: String,
        brief_id: String,
        #[serde(default)]
        min_share_set_version: Option<i64>,
    },
    WarpSend {
        share_id: String,
        thread_id: String,
        from_thread_id: String,
        request_id: String,
        kind: ExternalContextKind,
        text: String,
        #[serde(default)]
        min_share_set_version: Option<i64>,
    },
    DeliverResult {
        request_id: String,
        share_id: String,
        thread_id: String,
        payload: Value,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TeamResponse {
    HelloAck {
        version: u32,
        host_id: String,
        share_set_version: i64,
        #[serde(default)]
        supports_reply_delivery: bool,
    },
    PairOk {
        host_id: String,
        name: String,
    },
    Grants(ExternalGrantsList),
    WarpThreads(ExternalWarpThreads),
    Thread(ExternalReadThreadResponse),
    Brief {
        brief: Option<ExternalBrief>,
    },
    WarpSent {
        request_id: String,
        queued_id: String,
    },
    ResultDelivered,
    Error {
        code: String,
        message: String,
    },
}

fn err_resp(code: &str, msg: impl Into<String>) -> TeamResponse {
    TeamResponse::Error {
        code: code.to_owned(),
        message: msg.into(),
    }
}

async fn reject(send: &mut SendStream, conn: Unwelcomed, code: &str, msg: &str, close: CloseCode) {
    let _ = write_frame(send, &err_resp(code, msg)).await;
    let _ = timeout(Duration::from_millis(200), send.stopped()).await;
    conn.refuse(Close::new(close, msg));
}

/// Reads `[u32 BE len][json]` incrementally (without upfront untrusted 256 KiB allocation),
/// rejecting `0` or `> TEAM_MAX_FRAME_BYTES` before reading any body bytes.
pub async fn read_frame<R: tokio::io::AsyncRead + Unpin, T: serde::de::DeserializeOwned>(
    recv: &mut R,
) -> Result<T> {
    read_frame_counted(recv, None, STEP_DEADLINE).await
}

/// Reads a frame using a custom `header_timeout` for the initial 4-byte length prefix
/// (honoring the full pairing offer TTL while keeping frame bodies bounded to `STEP_DEADLINE`).
pub async fn read_frame_with_header_timeout<
    R: tokio::io::AsyncRead + Unpin,
    T: serde::de::DeserializeOwned,
>(
    recv: &mut R,
    header_timeout: Duration,
) -> Result<T> {
    read_frame_counted(recv, None, header_timeout).await
}

async fn read_frame_counted<R: tokio::io::AsyncRead + Unpin, T: serde::de::DeserializeOwned>(
    recv: &mut R,
    metrics: Option<&TeamMetrics>,
    header_timeout: Duration,
) -> Result<T> {
    let bump = |r| {
        if let Some(m) = metrics {
            m.record_frame_rejected(r);
        }
    };
    let mut len_buf = [0u8; 4];
    timeout(header_timeout, recv.read_exact(&mut len_buf))
        .await
        .map_err(|_| {
            bump(FrameRejectReason::Timeout);
            anyhow!("Frame length timeout")
        })?
        .inspect_err(|_| bump(FrameRejectReason::Truncated))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > TEAM_MAX_FRAME_BYTES {
        bump(if len == 0 {
            FrameRejectReason::Empty
        } else {
            FrameRejectReason::Oversized
        });
        anyhow::bail!("Team frame {len} bytes exceeds {TEAM_MAX_FRAME_BYTES}");
    }
    let mut body = Vec::with_capacity(len.min(8 * 1024));
    timeout(STEP_DEADLINE, recv.take(len as u64).read_to_end(&mut body))
        .await
        .map_err(|_| {
            bump(FrameRejectReason::Timeout);
            anyhow!("Frame body timeout")
        })?
        .inspect_err(|_| bump(FrameRejectReason::Truncated))?;
    if body.len() != len {
        bump(FrameRejectReason::Truncated);
        anyhow::bail!("Truncated team frame ({} of {len} bytes)", body.len());
    }
    serde_json::from_slice(&body)
        .inspect_err(|_| bump(FrameRejectReason::Decode))
        .context("Decoding team frame")
}

/// Writes `[u32 BE len][json]`, enforcing [`TEAM_MAX_FRAME_BYTES`].
pub async fn write_frame<T: Serialize>(send: &mut SendStream, value: &T) -> Result<()> {
    let body = serde_json::to_vec(value).context("Encoding team frame")?;
    ensure!(
        !body.is_empty() && body.len() <= TEAM_MAX_FRAME_BYTES,
        "Team frame {} bytes exceeds cap",
        body.len()
    );
    let len = (body.len() as u32).to_be_bytes();
    timeout(STEP_DEADLINE, async {
        send.write_all(&len).await?;
        send.write_all(&body).await?;
        send.finish()?;
        Ok::<(), anyhow::Error>(())
    })
    .await
    .map_err(|_| anyhow!("Frame write timeout"))??;
    Ok(())
}

type HostedSlots = (usize, HashMap<EndpointId, usize>);
struct HostedSlotGuard(Arc<TeamLines>, EndpointId);

impl Drop for HostedSlotGuard {
    fn drop(&mut self) {
        let mut g = self.0.hosted_slots.lock();
        g.0 = g.0.saturating_sub(1);
        if let Some(n) = g.1.get_mut(&self.1) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                g.1.remove(&self.1);
            }
        }
    }
}

/// Live welcomed `river-pilot/team/1` connections, tracked with weak handles.
#[derive(Default)]
pub struct TeamLines {
    by_peer: Mutex<PeerLines>,
    hosted_slots: Mutex<HostedSlots>,
}

impl TeamLines {
    fn try_reserve_hosted(self: &Arc<Self>, peer: EndpointId) -> Option<HostedSlotGuard> {
        let mut g = self.hosted_slots.lock();
        if g.0 >= river_pilot_net::admission::TEAM_CONNECTIONS
            || g.1.get(&peer).copied().unwrap_or(0)
                >= river_pilot_net::admission::TEAM_CONNECTIONS_PER_ID
        {
            return None;
        }
        g.0 += 1;
        *g.1.entry(peer).or_insert(0) += 1;
        Some(HostedSlotGuard(Arc::clone(self), peer))
    }

    fn insert(&self, peer: EndpointId, w: &Arc<Welcomed>) -> usize {
        let id = w.connection().stable_id();
        let mut m = self.by_peer.lock();
        let e = m.entry(peer).or_default();
        e.retain(|(_, wk)| wk.strong_count() > 0);
        e.push((id, Arc::downgrade(w)));
        id
    }

    fn remove(&self, peer: &EndpointId, id: usize) {
        let mut m = self.by_peer.lock();
        if let Some(e) = m.get_mut(peer) {
            e.retain(|(i, wk)| *i != id && wk.strong_count() > 0);
            if e.is_empty() {
                m.remove(peer);
            }
        }
    }

    pub fn revoke(&self, peer: &EndpointId, close: &Close) {
        let live: Vec<_> = self
            .by_peer
            .lock()
            .remove(peer)
            .into_iter()
            .flatten()
            .filter_map(|(_, w)| w.upgrade())
            .collect();
        for w in live {
            w.close(close);
        }
    }

    pub fn revoke_all(&self, close: &Close) {
        let live: Vec<_> = self
            .by_peer
            .lock()
            .drain()
            .flat_map(|(_, v)| v)
            .filter_map(|(_, w)| w.upgrade())
            .collect();
        for w in live {
            w.close(close);
        }
    }

    pub fn live_count(&self, peer: &EndpointId) -> usize {
        let mut m = self.by_peer.lock();
        let Some(e) = m.get_mut(peer) else {
            return 0;
        };
        e.retain(|(_, wk)| wk.strong_count() > 0);
        let n = e.len();
        if n == 0 {
            m.remove(peer);
        }
        n
    }
}

pub fn shared_lines(root: &Path) -> Arc<TeamLines> {
    LINES.lock().entry(root.to_path_buf()).or_default().clone()
}

pub(crate) fn sharing_enabled(c: &Core) -> bool {
    let cfg = c.state.config.lock();
    !cfg.shared_daemon.enabled
        && !c.state.peers.is_shared()
        && cfg.team_sharing.iroh_enabled != Some(false)
}

/// Reactive `iroh_enabled: None` readiness: off until shares, paired peers, or an active
/// pairing offer exist; always off on shared daemons or when `iroh_enabled == Some(false)`.
pub fn team_iroh_wanted(c: &Core) -> bool {
    if !sharing_enabled(c) {
        return false;
    }
    let now = chrono::Utc::now().timestamp_millis();
    let shares = TeamSharingDb::open_if_exists_read_only(&c.state.root)
        .ok()
        .flatten()
        .and_then(|d| d.has_any_shares().ok())
        .unwrap_or(false);
    let peers =
        TeamPeersConfig::has_any_peers_for_host(&c.state.root, &c.state.host).unwrap_or(false);
    let offer = shared_offers(&c.state.root).has_active(now);
    let hosted_on = c.state.config.lock().team_sharing.hosted_directory_enabled;
    let hosted = hosted_on && super::directories().iter().any(|d| d.is_available(c));
    c.state
        .config
        .lock()
        .team_sharing
        .iroh_active(shares || peers || offer || hosted)
}

fn peer_ok(c: &Core, id: &EndpointId) -> bool {
    sharing_enabled(c) && is_known_peer_in_memory(&c.state.root, &c.state.host, id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnCheck {
    Ok,
    AttestationExpired,
    Revoked,
}

fn check_conn(c: &Core, id: &EndpointId, attest_exp: Option<i64>) -> ConnCheck {
    match attest_exp {
        None => {
            if peer_ok(c, id) {
                ConnCheck::Ok
            } else {
                ConnCheck::Revoked
            }
        }
        Some(exp) => {
            let hosted_enabled = c.state.config.lock().team_sharing.hosted_directory_enabled;
            if !sharing_enabled(c)
                || !hosted_enabled
                || !super::directories().iter().any(|d| d.is_available(c))
            {
                ConnCheck::Revoked
            } else if chrono::Utc::now().timestamp() >= exp {
                ConnCheck::AttestationExpired
            } else {
                ConnCheck::Ok
            }
        }
    }
}

/// Restricts peer- or directory-supplied relay hints strictly to this daemon's own
/// configured trusted relay URLs (zero arbitrary hostnames, zero DNS rebinding / SSRF).
pub(crate) fn filter_trusted_hosted_relays(c: &Core, relays: Vec<String>) -> Vec<String> {
    let configured = c
        .state
        .config
        .lock()
        .connections
        .as_ref()
        .map_or(river_pilot_net::settings::Relays::Public, |conn| {
            conn.relays.clone()
        });
    let mut allowed: std::collections::HashSet<river_pilot_net::RelayUrl> = configured
        .map()
        .map(|m| m.urls::<std::collections::HashSet<_>>())
        .unwrap_or_default();
    for raw in super::current_team_relays() {
        if let Ok(u) = raw.parse() {
            allowed.insert(u);
        }
    }
    relays
        .into_iter()
        .filter(|raw| {
            raw.parse::<river_pilot_net::RelayUrl>()
                .ok()
                .is_some_and(|u| allowed.contains(&u))
        })
        .collect()
}

enum AttestCheck {
    Ok(super::VerifiedAttestation),
    Expired,
    Invalid,
}

async fn verify_inbound_attestation(
    c: &Core,
    remote: EndpointId,
    token: &str,
    metrics: &TeamMetrics,
) -> AttestCheck {
    if !sharing_enabled(c) || !c.state.config.lock().team_sharing.hosted_directory_enabled {
        inc(&metrics.attestation_rejected);
        return AttestCheck::Invalid;
    }
    let mut saw_expired = false;
    for dir in super::directories() {
        if !dir.is_available(c) {
            continue;
        }
        match dir.verify_attestation(c, remote, token).await {
            Ok(Some(verified)) => {
                inc(&metrics.attestation_verified);
                return AttestCheck::Ok(verified);
            }
            Err(e)
                if e.chain()
                    .any(|cause| cause.is::<super::TeamAttestationExpired>()) =>
            {
                saw_expired = true;
            }
            Ok(None) | Err(_) => {}
        }
    }
    inc(&metrics.attestation_rejected);
    if saw_expired {
        AttestCheck::Expired
    } else {
        AttestCheck::Invalid
    }
}

fn deny_resp(r: AuthDenyReason) -> TeamResponse {
    let (code, msg) = match r {
        AuthDenyReason::SharingOff => ("team_off", "Team sharing is off"),
        AuthDenyReason::StaleShareVersion { .. } => ("version_stale", "Share set version is stale"),
        AuthDenyReason::WritesPaused => ("writes_paused", "Writes are paused on this share"),
        AuthDenyReason::PermissionDenied | AuthDenyReason::ThreadDelegateReadOnly => {
            ("permission_denied", "Write permission denied")
        }
        _ => ("not_found", "Unavailable"), // Zero-oracle collapse for missing/excluded/unauthorized targets.
    };
    err_resp(code, msg)
}

#[derive(Clone)]
pub struct TeamProtocol {
    core: Core,
    lines: Arc<TeamLines>,
    offers: Arc<TeamPairOffers>,
    metrics: Arc<TeamMetrics>,
}

impl TeamProtocol {
    pub fn for_core(c: &Core) -> Arc<Self> {
        // Eagerly seed the in-memory peer set so the first transport admission check never reads disk.
        let _ = shared_peer_set(&c.state.root, &c.state.host);
        Arc::new(Self {
            core: c.clone(),
            lines: shared_lines(&c.state.root),
            offers: shared_offers(&c.state.root),
            metrics: shared_metrics(&c.state.root),
        })
    }

    async fn serve_conn(self: Arc<Self>, conn: Unwelcomed) {
        let remote = conn.remote_id();
        if !sharing_enabled(&self.core) {
            self.metrics
                .record_connection_refused(ConnRefuseReason::TeamOff);
            return conn.refuse(Close::new(CloseCode::TEAM_OFF, "Team sharing is off"));
        }
        let Ok(Ok((mut send, mut recv))) = timeout(STEP_DEADLINE, conn.accept_stream()).await
        else {
            self.metrics
                .record_connection_refused(ConnRefuseReason::BadHello);
            return conn.refuse(Close::new(CloseCode::BAD_HELLO, "No team hello in time"));
        };
        let Ok(first) =
            read_frame_counted::<_, TeamRequest>(&mut recv, Some(&self.metrics), STEP_DEADLINE)
                .await
        else {
            self.metrics
                .record_connection_refused(ConnRefuseReason::BadHello);
            return conn.refuse(Close::new(CloseCode::BAD_HELLO, "Invalid team frame"));
        };
        match first {
            TeamRequest::Pair {
                code,
                name,
                relays,
                addrs,
            } => {
                self.on_pair(conn, &mut send, remote, &code, &name, relays, addrs)
                    .await;
            }
            TeamRequest::Hello {
                version: TEAM_WIRE_VERSION,
                attestation,
                relays,
                ..
            } => {
                self.on_hello(conn, &mut send, remote, attestation, relays)
                    .await;
            }
            TeamRequest::Hello { version, .. } => {
                self.metrics
                    .record_connection_refused(ConnRefuseReason::UnsupportedVersion);
                reject(
                    &mut send,
                    conn,
                    "unsupported_version",
                    &format!("Unsupported version {version}"),
                    CloseCode::BAD_HELLO,
                )
                .await;
            }
            _ => {
                self.metrics
                    .record_connection_refused(ConnRefuseReason::BadHello);
                reject(
                    &mut send,
                    conn,
                    "bad_hello",
                    "Expected hello or pair",
                    CloseCode::BAD_HELLO,
                )
                .await;
            }
        }
    }

    #[expect(clippy::too_many_arguments, reason = "one pairing handshake context")]
    async fn on_pair(
        &self,
        conn: Unwelcomed,
        send: &mut SendStream,
        remote: EndpointId,
        code: &str,
        name: &str,
        relays: Vec<String>,
        addrs: Vec<String>,
    ) {
        // Hold an endpoint demand lease across confirmation, peer persistence, and PairOk flush,
        // then drop the lease and recompute endpoint demand even on early exit/disconnect.
        struct PairLeaseDrop {
            lease: Option<super::peers_config::PairJoinGuard>,
            core: Core,
        }
        impl Drop for PairLeaseDrop {
            fn drop(&mut self) {
                self.lease.take();
                crate::phones::configure(&self.core);
            }
        }
        let _lease = PairLeaseDrop {
            lease: Some(self.offers.begin_join()),
            core: self.core.clone(),
        };
        inc(&self.metrics.pairing_attempts);
        let now = chrono::Utc::now().timestamp_millis();
        let (aid, relays, addrs, wait, rx) = match self
            .offers
            .submit_attempt(remote, code, name, relays, addrs, now)
        {
            Ok(p) => p,
            Err(e) => {
                self.metrics.record_pairing_error(&e);
                return reject(
                    send,
                    conn,
                    "pair_denied",
                    e.as_str(),
                    CloseCode::TEAM_REVOKED,
                )
                .await;
            }
        };
        conn.heard();
        info!(peer = %remote.fmt_short(), attempt = %aid, "team pairing awaits owner confirmation");
        let dec = tokio::select! {
            r = rx => r.unwrap_or(PairDecision::Denied),
            _ = conn.closed_by_peer() => {
                inc(&self.metrics.pairing_failed_disconnected);
                self.offers.abort_pending_attempt(&aid);
                return;
            }
            () = tokio::time::sleep(wait) => {
                inc(&self.metrics.pairing_failed_expired);
                self.offers.abort_pending_attempt(&aid);
                return reject(
                    send,
                    conn,
                    "pair_denied",
                    "Pairing offer expired",
                    CloseCode::TEAM_REVOKED,
                )
                .await;
            }
        };
        let PairDecision::Allowed { local_name } = dec else {
            inc(&self.metrics.pairing_failed_denied);
            return reject(
                send,
                conn,
                "pair_denied",
                "Pairing denied",
                CloseCode::TEAM_REVOKED,
            )
            .await;
        };
        let (root, host, peer_name) = (
            self.core.state.root.clone(),
            self.core.state.host.clone(),
            name.to_owned(),
        );
        let saved = tokio::task::spawn_blocking(move || {
            let _g = super::rpcs::lock_share_mutations();
            let mut cfg = TeamPeersConfig::load_for_host(&root, &host)?;
            cfg.upsert(
                remote,
                &peer_name,
                relays,
                addrs,
                chrono::Utc::now().timestamp_millis(),
            )?;
            cfg.save(&root, &host)
        })
        .await
        .context("joining peer save")
        .and_then(|r| r);
        if let Err(e) = saved {
            inc(&self.metrics.pairing_failed_save);
            warn!(peer = %remote.fmt_short(), error = %format!("{e:#}"), "saving paired teammate failed");
            return reject(
                send,
                conn,
                "internal",
                "Internal error",
                CloseCode::BAD_HELLO,
            )
            .await;
        }
        inc(&self.metrics.pairing_succeeded);
        let _ = write_frame(
            send,
            &TeamResponse::PairOk {
                host_id: self.core.state.host.clone(),
                name: local_name,
            },
        )
        .await;
        let _ = timeout(Duration::from_secs(2), send.stopped()).await;
        conn.refuse(Close::new(CloseCode::CANCELLED, "Pairing complete"));
    }

    async fn refuse_hello(&self, send: &mut SendStream, conn: Unwelcomed, busy: bool, msg: &str) {
        let (r, code, close) = if busy {
            (ConnRefuseReason::Busy, "busy", CloseCode::RETRY)
        } else {
            (
                ConnRefuseReason::Revoked,
                "revoked",
                CloseCode::TEAM_REVOKED,
            )
        };
        self.metrics.record_connection_refused(r);
        reject(send, conn, code, msg, close).await;
    }

    async fn on_hello(
        self: Arc<Self>,
        conn: Unwelcomed,
        send: &mut SendStream,
        remote: EndpointId,
        attestation: Option<String>,
        relays: Vec<String>,
    ) {
        let peer_str = remote.to_string();
        let (caller, attest_exp, trusted_relays) = if let Some(tok) = attestation.as_deref() {
            let v = match verify_inbound_attestation(&self.core, remote, tok, &self.metrics).await {
                AttestCheck::Ok(v) => v,
                AttestCheck::Expired => {
                    self.metrics
                        .record_connection_refused(ConnRefuseReason::Revoked);
                    return reject(
                        send,
                        conn,
                        "attestation_expired",
                        "Attestation expired",
                        CloseCode::RETRY,
                    )
                    .await;
                }
                AttestCheck::Invalid => {
                    return self
                        .refuse_hello(send, conn, false, "Peer not authorized")
                        .await;
                }
            };
            let trusted = super::peers_config::validate_hints(relays, Vec::new())
                .map(|(r, _)| filter_trusted_hosted_relays(&self.core, r))
                .unwrap_or_default();
            (v.caller, Some(v.exp), trusted)
        } else if peer_ok(&self.core, &remote) {
            (
                ExternalCallerIdentity::peer(peer_str.clone()),
                None,
                Vec::new(),
            )
        } else {
            return self
                .refuse_hello(send, conn, false, "Peer not authorized")
                .await;
        };
        let _hosted_slot = if attest_exp.is_some() {
            let Some(slot) = self.lines.try_reserve_hosted(remote) else {
                return self
                    .refuse_hello(send, conn, true, "Too many team connections")
                    .await;
            };
            Some(slot)
        } else {
            None
        };
        #[cfg(test)]
        hit_gate("before_welcome", &self.core.state.host).await;
        // Revocation re-check #1: strictly BEFORE `Unwelcomed::welcome`.
        match check_conn(&self.core, &remote, attest_exp) {
            ConnCheck::Ok => {}
            ConnCheck::AttestationExpired => {
                self.metrics
                    .record_revocation_recheck(RevokeRecheckPoint::BeforeWelcome);
                self.metrics
                    .record_connection_refused(ConnRefuseReason::Revoked);
                return reject(
                    send,
                    conn,
                    "attestation_expired",
                    "Attestation expired",
                    CloseCode::RETRY,
                )
                .await;
            }
            ConnCheck::Revoked => {
                self.metrics
                    .record_revocation_recheck(RevokeRecheckPoint::BeforeWelcome);
                return self.refuse_hello(send, conn, false, "Peer revoked").await;
            }
        }
        let Ok(w) = conn.welcome(peer_str).map(Arc::new) else {
            return;
        };
        #[cfg(test)]
        {
            *TEST_WELCOMES
                .lock()
                .entry(self.core.state.host.clone())
                .or_default() += 1;
        }
        let sid = self.lines.insert(remote, &w);
        struct Guard {
            lines: Arc<TeamLines>,
            peer: EndpointId,
            sid: usize,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                self.lines.remove(&self.peer, self.sid);
            }
        }
        let _guard = Guard {
            lines: self.lines.clone(),
            peer: remote,
            sid,
        };
        #[cfg(test)]
        hit_gate("after_insert", &self.core.state.host).await;
        // Revocation re-check #2: strictly AFTER `TeamLines::insert` (closes TOCTOU gap).
        match check_conn(&self.core, &remote, attest_exp) {
            ConnCheck::Ok => {}
            ConnCheck::AttestationExpired => {
                self.metrics
                    .record_revocation_recheck(RevokeRecheckPoint::AfterInsert);
                self.metrics
                    .record_connection_refused(ConnRefuseReason::Revoked);
                w.close(&Close::new(CloseCode::RETRY, "Attestation expired"));
                return;
            }
            ConnCheck::Revoked => {
                self.metrics
                    .record_revocation_recheck(RevokeRecheckPoint::AfterInsert);
                self.metrics
                    .record_connection_refused(ConnRefuseReason::Revoked);
                w.close(&Close::new(CloseCode::TEAM_REVOKED, "Peer revoked"));
                return;
            }
        }
        if !trusted_relays.is_empty() {
            super::iroh_transport::record_hosted_peer_relays(
                &self.core.state.root,
                remote,
                trusted_relays,
            )
            .await;
        }
        inc(&self.metrics.connections_welcomed);
        let ver = TeamSharingDb::open_if_exists_read_only(&self.core.state.root)
            .ok()
            .flatten()
            .and_then(|d| d.share_set_version().ok())
            .unwrap_or(0);
        let ack = TeamResponse::HelloAck {
            version: TEAM_WIRE_VERSION,
            host_id: self.core.state.host.clone(),
            share_set_version: ver,
            supports_reply_delivery: true,
        };
        if write_frame(send, &ack).await.is_err() {
            return;
        }
        let mut inflight = FuturesUnordered::new();
        loop {
            tokio::select! {
                _ = inflight.next(), if !inflight.is_empty() => {}
                s = w.connection().accept_bi(), if inflight.len() < MAX_TEAM_BIDI_STREAMS as usize => {
                    let Ok((tx, rx)) = s else { break; };
                    let (p, w, caller) = (self.clone(), w.clone(), caller.clone());
                    inflight.push(tokio::spawn(async move { p.on_rpc(w, remote, caller, attest_exp, tx, rx).await; }));
                }
            }
        }
        while inflight.next().await.is_some() {}
    }

    async fn on_rpc(
        &self,
        w: Arc<Welcomed>,
        remote: EndpointId,
        caller: ExternalCallerIdentity,
        attest_exp: Option<i64>,
        mut tx: SendStream,
        mut rx: RecvStream,
    ) {
        match check_conn(&self.core, &remote, attest_exp) {
            ConnCheck::Ok => {}
            ConnCheck::AttestationExpired => {
                self.metrics
                    .record_revocation_recheck(RevokeRecheckPoint::OnRpc);
                let _ = write_frame(
                    &mut tx,
                    &err_resp("attestation_expired", "Attestation expired"),
                )
                .await;
                let _ = timeout(Duration::from_millis(200), tx.stopped()).await;
                w.close(&Close::new(CloseCode::RETRY, "Attestation expired"));
                return;
            }
            ConnCheck::Revoked => {
                self.metrics
                    .record_revocation_recheck(RevokeRecheckPoint::OnRpc);
                w.close(&Close::new(CloseCode::TEAM_REVOKED, "Peer revoked"));
                return;
            }
        }
        let req = match read_frame_counted::<_, TeamRequest>(
            &mut rx,
            Some(&self.metrics),
            STEP_DEADLINE,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                debug!(peer = %remote.fmt_short(), error = %format!("{e:#}"), "bad team RPC frame");
                let _ =
                    write_frame(&mut tx, &err_resp("bad_request", "Invalid request frame")).await;
                return;
            }
        };
        let Ok(permit) = timeout(STEP_DEADLINE, RPC_SEM.clone().acquire_owned()).await else {
            let _ = write_frame(&mut tx, &err_resp("busy", "Server busy")).await;
            return;
        };
        #[cfg(test)]
        hit_gate("before_rpc_dispatch", &self.core.state.host).await;
        let (core, metrics) = (self.core.clone(), self.metrics.clone());
        let resp = match tokio::task::spawn_blocking(move || {
            match check_conn(&core, &remote, attest_exp) {
                ConnCheck::Ok => dispatch_rpc(&core, &caller, req),
                ConnCheck::AttestationExpired => {
                    metrics.record_revocation_recheck(RevokeRecheckPoint::OnRpc);
                    Ok(err_resp("attestation_expired", "Attestation expired"))
                }
                ConnCheck::Revoked => {
                    metrics.record_revocation_recheck(RevokeRecheckPoint::OnRpc);
                    Ok(err_resp("revoked", "Peer revoked"))
                }
            }
        })
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                warn!(peer = %remote.fmt_short(), error = %format!("{e:#}"), "team RPC failed");
                err_resp("internal", "Internal error")
            }
            Err(e) => {
                warn!(peer = %remote.fmt_short(), error = %e, "team RPC task panicked");
                err_resp("internal", "Internal error")
            }
        };
        drop(permit);
        let expired =
            matches!(resp, TeamResponse::Error { ref code, .. } if code == "attestation_expired");
        let _ = write_frame(&mut tx, &resp).await;
        if expired {
            let _ = timeout(Duration::from_millis(200), tx.stopped()).await;
            w.close(&Close::new(CloseCode::RETRY, "Attestation expired"));
        }
    }
}

fn dispatch_rpc(
    c: &Core,
    caller: &ExternalCallerIdentity,
    req: TeamRequest,
) -> Result<TeamResponse> {
    let auth = ExternalTeamAuthContext;
    Ok(match req {
        TeamRequest::ListGrants => auth
            .list_grants_for_caller(c, caller)?
            .map_or_else(deny_resp, TeamResponse::Grants),
        TeamRequest::ListWarpThreads {
            share_id,
            min_share_set_version,
        } => auth
            .list_warp_threads(c, caller, &share_id, min_share_set_version)?
            .map_or_else(deny_resp, TeamResponse::WarpThreads),
        TeamRequest::ReadThread {
            share_id,
            thread_id,
            view,
            before,
            min_share_set_version,
        } => {
            let q = ExternalReadThreadQuery {
                caller,
                share_id: &share_id,
                thread_id: &thread_id,
                view,
                before,
                min_share_set_version,
            };
            auth.read_thread(c, q)?
                .map_or_else(deny_resp, TeamResponse::Thread)
        }
        TeamRequest::ReadBrief {
            share_id,
            brief_id,
            min_share_set_version,
        } => auth
            .read_brief(c, caller, &share_id, &brief_id, min_share_set_version)?
            .map_or_else(deny_resp, |brief| TeamResponse::Brief { brief }),
        TeamRequest::WarpSend {
            share_id,
            thread_id,
            request_id,
            kind,
            text,
            min_share_set_version,
            ..
        } => {
            let input = ExternalTurnInput {
                caller,
                share_id: &share_id,
                thread_id: &thread_id,
                external_request_id: &request_id,
                kind,
                text: &text,
                min_share_set_version,
            };
            match enqueue_external_turn(c, input)? {
                Ok(queued_id) => {
                    if let Ok(mut db) = TeamSharingDb::open(&c.state.root, &c.state.host) {
                        let _ = db.record_share_request(
                            &share_id,
                            &caller.peer_id,
                            chrono::Utc::now().timestamp_millis(),
                        );
                    }
                    TeamResponse::WarpSent {
                        request_id,
                        queued_id,
                    }
                }
                Err(r) => deny_resp(r),
            }
        }
        TeamRequest::DeliverResult {
            request_id,
            share_id,
            thread_id,
            payload,
        } => deliver_result_idempotent(c, caller, &request_id, &share_id, &thread_id, payload)?,
        TeamRequest::Hello { .. } | TeamRequest::Pair { .. } => {
            err_resp("bad_request", "Unexpected handshake frame")
        }
    })
}

fn deliver_result_idempotent(
    c: &Core,
    caller: &ExternalCallerIdentity,
    request_id: &str,
    share_id: &str,
    remote_thread_id: &str,
    payload: Value,
) -> Result<TeamResponse> {
    let metrics = shared_metrics(&c.state.root);
    let (recipient, emitted) = {
        let _g = super::rpcs::lock_share_mutations();
        let now = chrono::Utc::now().timestamp_millis();
        let Some(mut db) = TeamSharingDb::open_if_exists(&c.state.root)? else {
            inc(&metrics.deliver_result_rejected_auth);
            return Ok(deny_resp(AuthDenyReason::ShareNotFound));
        };
        let Some(mut rt) = db.get_request_route(request_id)? else {
            inc(&metrics.deliver_result_rejected_auth);
            return Ok(deny_resp(AuthDenyReason::ShareNotFound));
        };
        if rt.peer_id != caller.peer_id || rt.share_id != share_id {
            inc(&metrics.deliver_result_rejected_auth);
            return Ok(deny_resp(AuthDenyReason::PeerNotAdmitted));
        }
        // Check `delivered` before deadline so a retry after a lost ACK or failed wake recovers cleanly.
        if rt.state == "delivered" {
            inc(&metrics.deliver_result_idempotent_replay);
            (rt.caller_thread_id, None)
        } else {
            let was_hosted = rt.state == "pending_hosted";
            if now > rt.deadline_ms {
                if was_hosted {
                    super::lower_hosted_fence_if_idle(c, &db, now);
                }
                inc(&metrics.deliver_result_rejected_auth);
                return Ok(deny_resp(AuthDenyReason::PeerNotAdmitted));
            }
            let raw = serde_json::to_string(
                &json!({"thread": remote_thread_id, "requestId": request_id, "payload": payload}),
            )?;
            let framed =
                frame_external_context(ExternalContextKind::Reply, &caller.peer_id, share_id, &raw);
            if framed.len() > crate::delegation::MAX_EVENT_BYTES {
                inc(&metrics.deliver_result_rejected_size);
                return Ok(err_resp("bad_request", "Reply exceeds 64 KiB limit"));
            }
            // Synthetic `from` prevents a remote peer from spoofing any local thread ID or
            // triggering local mention/PR expansion in `post_peer`.
            let from = format!("external:{}", caller.peer_id);
            let ev = PeerEvent {
                id: format!("team-reply:{request_id}"),
                from: from.clone(),
                request_id: Some(request_id.to_owned()),
                kind: PeerKind::Result,
                text: framed,
                at: chrono::Utc::now().to_rfc3339(),
                part: None,
                parts: None,
                delegate: false,
                review: false,
                pr_status: None,
            };
            // Commit durably under FULL before marking route delivered so a power cut cannot
            // drop an acknowledged reply while leaving the route marked delivered.
            // Bind result before `match` so the `store` MutexGuard drops before lowering the fence.
            let inserted = c.state.store.lock().with_durable_commit(|store| {
                store.insert_peer_event(&rt.caller_thread_id, &from, &ev)
            });
            match inserted {
                Err(error) if error.is::<crate::store::Deleted>() => {
                    rt.state = "delivered".to_owned();
                    db.upsert_request_route(&rt)?;
                    if was_hosted {
                        super::lower_hosted_fence_if_idle(c, &db, now);
                    }
                    inc(&metrics.deliver_result_delivered);
                    return Ok(TeamResponse::ResultDelivered);
                }
                inserted => inserted?,
            }
            rt.state = "delivered".to_owned();
            db.upsert_request_route(&rt)?;
            if was_hosted {
                super::lower_hosted_fence_if_idle(c, &db, now);
            }
            inc(&metrics.deliver_result_delivered);
            (rt.caller_thread_id, Some(ev))
        }
    };
    if let Some(ev) = emitted {
        crate::delegation::emit_peers(c, &recipient, &[ev]);
    }
    if c.state.store.lock().has_pending_peers(&recipient)? {
        c.state.agent.wake_peer(c, &recipient)?;
    }
    Ok(TeamResponse::ResultDelivered)
}

impl Protocol for TeamProtocol {
    fn alpn(&self) -> &[u8] {
        TEAM_ALPN
    }

    fn knows(&self, id: &EndpointId) -> bool {
        is_known_peer_in_memory(&self.core.state.root, &self.core.state.host, id)
    }

    fn pool_for(&self, id: &EndpointId) -> Pool {
        if self.knows(id) {
            Pool::Team
        } else {
            Pool::Stranger
        }
    }

    fn after_welcome_bidi_streams(&self) -> u32 {
        MAX_TEAM_BIDI_STREAMS
    }

    fn after_welcome_uni_streams(&self) -> u32 {
        0
    }

    fn serve(&self, conn: Unwelcomed) -> Serving {
        Box::pin(Arc::new(self.clone()).serve_conn(conn))
    }
}
