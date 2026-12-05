//! Inbound `river-pilot/ssh/1` protocol on the daemon's unified Iroh endpoint.
//!
//! Accepts QUIC connections only from computer endpoint IDs listed in
//! `iroh-hosts.toml`'s `[[allow]]` table and forwards each accepted
//! bidirectional stream strictly to `127.0.0.1:<sshPort>`. Strangers are
//! refused immediately with [`CloseCode::REVOKED`] without accepting any
//! stream or touching loopback TCP. Disallowing a computer immediately closes
//! all of its live `river-pilot/ssh/1` connections with [`CloseCode::REVOKED`].

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, LazyLock, Weak},
};

use futures_util::stream::{FuturesUnordered, StreamExt};
use parking_lot::Mutex;
use river_pilot_net::{
    Close, CloseCode, EndpointId, Protocol, Unwelcomed, Welcomed,
    endpoint::{AFTER_WELCOME_BIDI_STREAMS, STEP_DEADLINE},
    iroh::endpoint::{RecvStream, SendStream},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tracing::{debug, info};

/// The ALPN for host-to-host SSH tunneling over Iroh.
pub const ALPN: &[u8] = b"river-pilot/ssh/1";

type Serving = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Live in-memory set of allowed computer endpoint IDs and the loopback SSH
/// port they may reach, synced from `iroh-hosts.toml`.
pub struct AllowedHosts {
    inner: Mutex<AllowedState>,
}

struct AllowedState {
    endpoints: HashSet<EndpointId>,
    ssh_port: u16,
}

impl Default for AllowedHosts {
    fn default() -> Self {
        Self {
            inner: Mutex::new(AllowedState {
                endpoints: HashSet::new(),
                ssh_port: crate::iroh_hosts::DEFAULT_SSH_PORT,
            }),
        }
    }
}

impl AllowedHosts {
    /// Creates an `AllowedHosts` set with `endpoints` and loopback `ssh_port`
    /// (defense-in-depth: rejects port 0 by falling back to `DEFAULT_SSH_PORT`).
    pub fn new(endpoints: HashSet<EndpointId>, ssh_port: u16) -> Self {
        let ssh_port = if ssh_port == 0 {
            crate::iroh_hosts::DEFAULT_SSH_PORT
        } else {
            ssh_port
        };
        Self {
            inner: Mutex::new(AllowedState {
                endpoints,
                ssh_port,
            }),
        }
    }

    /// Atomically replaces the allowed endpoint IDs and loopback SSH port,
    /// returning any previously-allowed endpoint IDs that were removed so
    /// callers can immediately revoke their live `river-pilot/ssh/1` connections.
    pub fn replace(&self, endpoints: HashSet<EndpointId>, ssh_port: u16) -> Vec<EndpointId> {
        let ssh_port = if ssh_port == 0 {
            crate::iroh_hosts::DEFAULT_SSH_PORT
        } else {
            ssh_port
        };
        let mut guard = self.inner.lock();
        let removed: Vec<EndpointId> = guard
            .endpoints
            .iter()
            .filter(|id| !endpoints.contains(*id))
            .copied()
            .collect();
        guard.endpoints = endpoints;
        guard.ssh_port = ssh_port;
        removed
    }

    /// Adds one allowed computer endpoint ID.
    pub fn insert(&self, id: EndpointId) {
        self.inner.lock().endpoints.insert(id);
    }

    /// Removes one allowed computer endpoint ID.
    pub fn remove(&self, id: &EndpointId) -> bool {
        self.inner.lock().endpoints.remove(id)
    }

    /// Whether `id` is currently allowed to reach `127.0.0.1:<ssh_port>`.
    pub fn contains(&self, id: &EndpointId) -> bool {
        self.inner.lock().endpoints.contains(id)
    }

    /// The configured loopback SSH port (strictly dialed on `127.0.0.1`).
    pub fn ssh_port(&self) -> u16 {
        self.inner.lock().ssh_port
    }

    /// Whether no computer is currently allowed.
    pub fn is_empty(&self) -> bool {
        self.inner.lock().endpoints.is_empty()
    }
}

type PeerLines = HashMap<EndpointId, Vec<(usize, Weak<Welcomed>)>>;

/// Live welcomed `river-pilot/ssh/1` connections, tracked with weak handles so
/// revoking a computer closes its connections immediately without ever
/// retaining a `Connection` past `Endpoint::shut`.
#[derive(Default)]
pub struct SshLines {
    by_peer: Mutex<PeerLines>,
}

impl SshLines {
    fn insert(&self, peer: EndpointId, welcomed: &Arc<Welcomed>) -> usize {
        let stable_id = welcomed.connection().stable_id();
        let mut map = self.by_peer.lock();
        let entries = map.entry(peer).or_default();
        entries.retain(|(_, weak)| weak.strong_count() > 0);
        entries.push((stable_id, Arc::downgrade(welcomed)));
        stable_id
    }

    fn remove(&self, peer: &EndpointId, stable_id: usize) {
        let mut map = self.by_peer.lock();
        if let Some(entries) = map.get_mut(peer) {
            entries.retain(|(id, weak)| *id != stable_id && weak.strong_count() > 0);
            if entries.is_empty() {
                map.remove(peer);
            }
        }
    }

    /// Immediately closes every live `river-pilot/ssh/1` connection from `peer` with
    /// `close`.
    pub fn revoke(&self, peer: &EndpointId, close: &Close) {
        let active: Vec<Arc<Welcomed>> = {
            let mut map = self.by_peer.lock();
            map.remove(peer)
                .into_iter()
                .flatten()
                .filter_map(|(_, weak)| weak.upgrade())
                .collect()
        };
        for welcomed in active {
            welcomed.close(close);
        }
    }

    /// Immediately closes every live `river-pilot/ssh/1` connection across all peers.
    pub fn revoke_all(&self, close: &Close) {
        let active: Vec<Arc<Welcomed>> = {
            let mut map = self.by_peer.lock();
            map.drain()
                .flat_map(|(_, entries)| entries)
                .filter_map(|(_, weak)| weak.upgrade())
                .collect()
        };
        for welcomed in active {
            welcomed.close(close);
        }
    }

    /// Live welcomed connections currently open for `peer` (for diagnostics and tests).
    #[cfg(test)]
    pub(crate) fn live_count(&self, peer: &EndpointId) -> usize {
        let mut map = self.by_peer.lock();
        let Some(entries) = map.get_mut(peer) else {
            return 0;
        };
        entries.retain(|(_, weak)| weak.strong_count() > 0);
        let count = entries.len();
        if entries.is_empty() {
            map.remove(peer);
        }
        count
    }
}

struct LineGuard {
    lines: Arc<SshLines>,
    peer: EndpointId,
    stable_id: usize,
}

impl Drop for LineGuard {
    fn drop(&mut self) {
        self.lines.remove(&self.peer, self.stable_id);
    }
}

/// Serves `river-pilot/ssh/1` on a [`river_pilot_net::Endpoint`].
pub struct SshProtocol {
    allowed: Arc<AllowedHosts>,
    lines: Arc<SshLines>,
}

impl SshProtocol {
    pub fn new(allowed: Arc<AllowedHosts>, lines: Arc<SshLines>) -> Arc<Self> {
        Arc::new(Self { allowed, lines })
    }
}

impl Protocol for SshProtocol {
    fn alpn(&self) -> &[u8] {
        ALPN
    }

    fn knows(&self, id: &EndpointId) -> bool {
        self.allowed.contains(id)
    }

    fn after_welcome_bidi_streams(&self) -> u32 {
        AFTER_WELCOME_BIDI_STREAMS
    }

    fn after_welcome_uni_streams(&self) -> u32 {
        0
    }

    fn serve(&self, unwelcomed: Unwelcomed) -> Serving {
        let allowed = self.allowed.clone();
        let lines = self.lines.clone();
        Box::pin(async move {
            let peer_id = unwelcomed.remote_id();
            if !allowed.contains(&peer_id) {
                debug!(peer = %peer_id.fmt_short(), "refusing unlisted river-pilot/ssh/1 peer");
                unwelcomed.refuse(Close::new(CloseCode::REVOKED, "computer not allowed"));
                return;
            }
            let Ok(welcomed) = unwelcomed.welcome(format!("ssh:{}", peer_id.fmt_short())) else {
                return;
            };
            let welcomed = Arc::new(welcomed);
            let stable_id = lines.insert(peer_id, &welcomed);
            let _guard = LineGuard {
                lines: lines.clone(),
                peer: peer_id,
                stable_id,
            };
            // Close the TOCTOU window if `disallow` ran between the initial
            // allowlist check and inserting into `lines`.
            if !allowed.contains(&peer_id) {
                welcomed.close(&Close::new(CloseCode::REVOKED, "computer not allowed"));
                return;
            }
            info!(
                peer = %peer_id.fmt_short(),
                connection = stable_id,
                "accepted river-pilot/ssh/1 connection"
            );
            // Drive stream forwarders inline in `FuturesUnordered` rather than
            // spawning them into a `JoinSet`: if `Endpoint::close` aborts this
            // `serve` future, dropping `FuturesUnordered` synchronously drops
            // every `SendStream`/`RecvStream` instead of leaving detached tasks
            // holding the UDP socket past `Endpoint::shut`.
            let mut streams = FuturesUnordered::new();
            loop {
                tokio::select! {
                    Some(()) = streams.next(), if !streams.is_empty() => {}
                    accepted = welcomed.connection().accept_bi() => {
                        let Ok((send, recv)) = accepted else { break };
                        if !allowed.contains(&peer_id) {
                            welcomed.close(&Close::new(CloseCode::REVOKED, "computer not allowed"));
                            break;
                        }
                        let ssh_port = allowed.ssh_port();
                        streams.push(Box::pin(forward_to_sshd(send, recv, ssh_port, peer_id)));
                    }
                }
            }
            drop(streams);
        })
    }
}

/// Forwards one bidirectional `river-pilot/ssh/1` QUIC stream strictly to
/// `127.0.0.1:<ssh_port>` with clean half-close in both directions.
async fn forward_to_sshd(
    mut quic_send: SendStream,
    mut quic_recv: RecvStream,
    ssh_port: u16,
    peer_id: EndpointId,
) {
    if ssh_port == 0 {
        debug!(peer = %peer_id.fmt_short(), "refusing river-pilot/ssh/1 forward to port 0");
        let _ = quic_send.reset(0u32.into());
        return;
    }
    // Strictly loopback: never dial any non-loopback address.
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, ssh_port));
    let tcp = match tokio::time::timeout(STEP_DEADLINE, TcpStream::connect(target)).await {
        Ok(Ok(tcp)) => tcp,
        Ok(Err(error)) => {
            debug!(
                peer = %peer_id.fmt_short(),
                port = ssh_port,
                %error,
                "river-pilot/ssh/1 failed to connect to local sshd"
            );
            let _ = quic_send.reset(0u32.into());
            return;
        }
        Err(_) => {
            debug!(
                peer = %peer_id.fmt_short(),
                port = ssh_port,
                "river-pilot/ssh/1 timed out connecting to local sshd"
            );
            let _ = quic_send.reset(0u32.into());
            return;
        }
    };
    let _ = tcp.set_nodelay(true);
    let (mut tcp_read, mut tcp_write) = tcp.into_split();

    let quic_to_tcp = async {
        let result = tokio::io::copy(&mut quic_recv, &mut tcp_write).await;
        let _ = tcp_write.shutdown().await;
        result
    };
    let tcp_to_quic = async {
        let mut buf = [0u8; 16 * 1024];
        let mut forwarded = 0u64;
        loop {
            match tcp_read.read(&mut buf).await {
                Ok(0) => {
                    let _ = quic_send.finish();
                    return Ok(forwarded);
                }
                Ok(n) => {
                    if let Err(error) = AsyncWriteExt::write_all(&mut quic_send, &buf[..n]).await {
                        let _ = quic_send.reset(0u32.into());
                        return Err(error);
                    }
                    forwarded += n as u64;
                }
                Err(error) => {
                    // When sshd writes bytes (e.g. an SSH-2.0 banner or
                    // disconnect packet) and closes its TCP socket with unread
                    // peer bytes, BSD/macOS kernels send TCP RST (`ECONNRESET`).
                    // Finish the QUIC stream instead of calling `reset()` when
                    // bytes were already forwarded so QUIC delivers them rather
                    // than retroactively discarding the buffer with RESET_STREAM.
                    if forwarded > 0 {
                        let _ = quic_send.finish();
                    } else {
                        let _ = quic_send.reset(0u32.into());
                    }
                    return Err(error);
                }
            }
        }
    };
    let (q2t, t2q) = tokio::join!(quic_to_tcp, tcp_to_quic);
    if let Err(error) = q2t {
        debug!(peer = %peer_id.fmt_short(), %error, "river-pilot/ssh/1 quic->tcp ended with error");
    }
    if let Err(error) = t2q {
        debug!(peer = %peer_id.fmt_short(), %error, "river-pilot/ssh/1 tcp->quic ended with error");
    }
}

struct Global {
    allowed: Arc<AllowedHosts>,
    lines: Arc<SshLines>,
}

static GLOBAL: LazyLock<Global> = LazyLock::new(|| Global {
    allowed: Arc::new(AllowedHosts::default()),
    lines: Arc::new(SshLines::default()),
});

/// The daemon's live inbound `river-pilot/ssh/1` allowlist.
pub fn allowed() -> Arc<AllowedHosts> {
    GLOBAL.allowed.clone()
}

/// The daemon's live inbound `river-pilot/ssh/1` connections.
pub fn lines() -> Arc<SshLines> {
    GLOBAL.lines.clone()
}

/// Resets process-global `river-pilot/ssh/1` state between in-process tests.
#[cfg(test)]
pub(crate) fn reset_for_test() {
    GLOBAL
        .allowed
        .replace(HashSet::new(), crate::iroh_hosts::DEFAULT_SSH_PORT);
    GLOBAL.lines.revoke_all(&Close::restarting());
}
