//! Inbound host-to-host protocols on the daemon's unified Iroh endpoint:
//! `river-pilot/ssh/1` and the native link, `river-pilot/link/1`.
//!
//! Both accept QUIC connections only from computer endpoint IDs listed in
//! `iroh-hosts.toml`'s `[[allow]]` table, and `river-pilot/link/1` only from
//! those also granted native links in `iroh-links.toml`. Strangers are
//! refused immediately with [`CloseCode::REVOKED`] before any stream is
//! accepted, and an allowed computer with no native grant is refused
//! `river-pilot/link/1` with [`CloseCode::NOT_LINKED`], so it links through
//! `river-pilot/ssh/1` (and its SSH authentication) instead. Disallowing a
//! computer immediately closes all of its live connections on either ALPN
//! with [`CloseCode::REVOKED`]; withdrawing only its native grant closes its
//! native ones with [`CloseCode::NOT_LINKED`].
//!
//! - `river-pilot/ssh/1` forwards each bidirectional stream strictly to
//!   `127.0.0.1:<sshPort>`, for an older peer whose link runs OpenSSH through
//!   `iroh-proxy`.
//! - `river-pilot/link/1` takes each bidirectional stream as one connection
//!   of a link (its control or its data connection): the stream's first line
//!   must be a peer daemon's link hello, naming the host the computer was
//!   granted native links for, which goes, with
//!   everything after it, to this daemon's own control socket exactly as
//!   `river-pilot-daemon link` would pass it over SSH, with no `sshd`, shell
//!   or process between. A stream whose first line is anything else (a
//!   window's hello, which names no host, included) is reset, so an allowed
//!   computer reaches only a peer link, never the socket's other commands.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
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

pub use river_pilot_net::LINK_ALPN;

/// What a client sends as the first line of a `river-pilot/link/1` stream,
/// in place of a hello, to ask whether this daemon serves links: answered
/// with one JSON line, `{"ok":true}` once this daemon's control socket took
/// a connection, else `{"ok":false,"error":…}`, and closed.
pub const LINK_PROBE: &str = "probe";

/// The application code a `river-pilot/link/1` stream is reset with when its
/// first line was neither a link hello nor [`LINK_PROBE`], or it sent none in
/// time.
pub const NOT_A_LINK: u32 = 0x4c49_4e4b;

/// The longest first line a `river-pilot/link/1` stream may send, as the
/// control socket bounds its own (`endpoint::BEFORE_WELCOME_WINDOW`).
const FIRST_LINE_MAX: usize = river_pilot_net::endpoint::BEFORE_WELCOME_WINDOW as usize;

type Serving = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Live in-memory set of allowed computer endpoint IDs and the loopback SSH
/// port they may reach, synced from `iroh-hosts.toml`, and those of them
/// granted native links, synced from `iroh-links.toml`.
pub struct AllowedHosts {
    inner: Mutex<AllowedState>,
}

struct AllowedState {
    endpoints: HashSet<EndpointId>,
    /// Granted `river-pilot/link/1`, each as the host id its daemon was
    /// granted it for; a grant counts only while also in `endpoints`.
    links: HashMap<EndpointId, String>,
    ssh_port: u16,
}

impl Default for AllowedHosts {
    fn default() -> Self {
        Self::new(HashSet::new(), crate::iroh_hosts::DEFAULT_SSH_PORT)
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
                links: HashMap::new(),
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

    /// Atomically replaces the computers granted native links, each with
    /// the host id it was granted for, returning any that lost its grant or
    /// had it given for another host, so callers can close their live
    /// `river-pilot/link/1` connections.
    pub fn replace_links(&self, links: HashMap<EndpointId, String>) -> Vec<EndpointId> {
        let mut guard = self.inner.lock();
        let removed = guard
            .links
            .iter()
            .filter(|(id, host)| links.get(*id) != Some(*host))
            .map(|(id, _)| *id)
            .collect();
        guard.links = links;
        removed
    }

    /// Adds one allowed computer endpoint ID.
    pub fn insert(&self, id: EndpointId) {
        self.inner.lock().endpoints.insert(id);
    }

    /// Grants one computer native links as `host`, the host id its daemon
    /// says hello as (counted while it is also allowed).
    pub fn grant_link(&self, id: EndpointId, host: impl Into<String>) {
        self.inner.lock().links.insert(id, host.into());
    }

    /// The host id `id` was granted native links for, while it may link.
    fn linked_host(&self, id: &EndpointId) -> Option<String> {
        let guard = self.inner.lock();
        guard
            .endpoints
            .contains(id)
            .then(|| guard.links.get(id).cloned())
            .flatten()
    }

    /// Removes one allowed computer endpoint ID, and its native grant.
    pub fn remove(&self, id: &EndpointId) -> bool {
        let mut guard = self.inner.lock();
        guard.links.remove(id);
        guard.endpoints.remove(id)
    }

    /// Why `id` may not link natively over `river-pilot/link/1`, if it may
    /// not: not allowed at all, or allowed `river-pilot/ssh/1` alone.
    pub fn link_refusal(&self, id: &EndpointId) -> Option<Close> {
        let guard = self.inner.lock();
        if !guard.endpoints.contains(id) {
            Some(Close::new(CloseCode::REVOKED, "computer not allowed"))
        } else if !guard.links.contains_key(id) {
            Some(Close::new(
                CloseCode::NOT_LINKED,
                "computer not granted native links",
            ))
        } else {
            None
        }
    }

    /// Why `id` may not reach `river-pilot/ssh/1`, if it may not.
    fn ssh_refusal(&self, id: &EndpointId) -> Option<Close> {
        (!self.contains(id)).then(|| Close::new(CloseCode::REVOKED, "computer not allowed"))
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

    /// Closes every live connection from `peer` but the one numbered `keep`
    /// with `close`.
    fn close_others(&self, peer: &EndpointId, keep: usize, close: &Close) {
        let others: Vec<Arc<Welcomed>> = {
            let mut map = self.by_peer.lock();
            let Some(entries) = map.get_mut(peer) else {
                return;
            };
            let (others, kept) = std::mem::take(entries)
                .into_iter()
                .partition::<Vec<_>, _>(|(id, _)| *id != keep);
            *entries = kept;
            others
                .into_iter()
                .filter_map(|(_, weak)| weak.upgrade())
                .collect()
        };
        for welcomed in others {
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
        let admits = self.allowed.clone();
        Box::pin(serve_allowed(
            move |id| admits.ssh_refusal(id),
            self.lines.clone(),
            unwelcomed,
            "river-pilot/ssh/1",
            move |send, recv, peer_id, _| {
                Box::pin(forward_to_sshd(send, recv, allowed.ssh_port(), peer_id))
            },
        ))
    }
}

/// Where the daemon's control socket is, read as each link stream arrives:
/// `None` until the daemon has said.
type SocketOf = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;

/// Serves `river-pilot/link/1` on a [`river_pilot_net::Endpoint`], handing
/// each link connection to the daemon listening on the control socket
/// `socket` names.
pub struct LinkProtocol {
    allowed: Arc<AllowedHosts>,
    lines: Arc<SshLines>,
    socket: SocketOf,
}

impl LinkProtocol {
    pub fn new(
        allowed: Arc<AllowedHosts>,
        lines: Arc<SshLines>,
        socket: impl Fn() -> Option<PathBuf> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            allowed,
            lines,
            socket: Arc::new(socket),
        })
    }
}

impl Protocol for LinkProtocol {
    fn alpn(&self) -> &[u8] {
        LINK_ALPN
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
        let socket = self.socket.clone();
        let admits = self.allowed.clone();
        let allowed = self.allowed.clone();
        Box::pin(serve_allowed(
            move |id| admits.link_refusal(id),
            self.lines.clone(),
            unwelcomed,
            "river-pilot/link/1",
            move |send, recv, peer_id, connection| {
                // The host its grant names: its hello must say it is that
                // host, as the endpoint key alone proves nothing more.
                let granted = allowed.linked_host(&peer_id);
                Box::pin(link_to_daemon(
                    send,
                    recv,
                    socket(),
                    peer_id,
                    granted,
                    connection,
                ))
            },
        ))
    }
}

/// Welcomes `unwelcomed` only while `refusal` names no reason to refuse
/// its computer, tracks it in `lines` so disallowing the computer closes it
/// at once, and runs `stream` on each bidirectional stream it opens until
/// it closes.
async fn serve_allowed(
    refusal: impl Fn(&EndpointId) -> Option<Close>,
    lines: Arc<SshLines>,
    unwelcomed: Unwelcomed,
    alpn: &'static str,
    stream: impl Fn(SendStream, RecvStream, EndpointId, Newest) -> Serving,
) {
    let peer_id = unwelcomed.remote_id();
    if let Some(close) = refusal(&peer_id) {
        debug!(peer = %peer_id.fmt_short(), alpn, "refusing peer");
        unwelcomed.refuse(close);
        return;
    }
    let Ok(welcomed) = unwelcomed.welcome(format!("{alpn}:{}", peer_id.fmt_short())) else {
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
    if let Some(close) = refusal(&peer_id) {
        welcomed.close(&close);
        return;
    }
    info!(
        peer = %peer_id.fmt_short(),
        connection = stable_id,
        alpn,
        "accepted host connection"
    );
    // Drive stream tasks inline in `FuturesUnordered` rather than spawning
    // them into a `JoinSet`: if `Endpoint::close` aborts this `serve`
    // future, dropping `FuturesUnordered` synchronously drops every
    // `SendStream`/`RecvStream` instead of leaving detached tasks holding
    // the UDP socket past `Endpoint::shut`.
    let mut streams = FuturesUnordered::new();
    loop {
        tokio::select! {
            Some(()) = streams.next(), if !streams.is_empty() => {}
            accepted = welcomed.connection().accept_bi() => {
                let Ok((send, recv)) = accepted else { break };
                if let Some(close) = refusal(&peer_id) {
                    welcomed.close(&close);
                    break;
                }
                streams.push(stream(send, recv, peer_id, Newest {
                    lines: lines.clone(),
                    connection: stable_id,
                }));
            }
        }
    }
    drop(streams);
}

/// Reads a `river-pilot/link/1` stream's first line, up to
/// [`FIRST_LINE_MAX`] bytes: the line, without its newline, and whatever
/// came after it in the same read. `None` when the stream ended or broke
/// first, or the line is too long.
async fn read_first_line(recv: &mut RecvStream) -> Option<(String, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        let read = recv.read(&mut chunk).await.ok()??;
        let start = buffer.len();
        buffer.extend_from_slice(&chunk[..read]);
        let newline = buffer[start..].iter().position(|&b| b == b'\n');
        // The line, its newline included, within the bound.
        if newline.map_or(buffer.len(), |end| start + end + 1) > FIRST_LINE_MAX {
            return None;
        }
        if let Some(end) = newline {
            let end = start + end;
            let rest = buffer.split_off(end + 1);
            buffer.truncate(end);
            return Some((String::from_utf8(buffer).ok()?, rest));
        }
    }
}

/// Whether `line` is the link hello of the peer daemon `host` (as the
/// control socket recognizes one, `{"hello":` first, and the link decodes
/// it), the host whose daemon the computer was granted native links for.
/// The control socket takes a hello's word for which host it comes from, so
/// a granted computer must not say it is another; and a hello naming no host
/// is a window's or a shared daemon's client's, which the daemon serves as
/// this account's own user: over Iroh only a peer daemon links.
fn is_link_hello(line: &str, host: &str) -> bool {
    line.starts_with(r#"{"hello":"#)
        && !host.is_empty()
        && matches!(
            serde_json::from_str::<crate::link::wire::Line<serde::de::IgnoredAny>>(line),
            Ok(crate::link::wire::Line::Hello(hello)) if hello.host == host
        )
}

/// Serves one `river-pilot/link/1` stream: answers a [`LINK_PROBE`], or
/// passes a link hello and everything after it to the daemon on `socket`
/// and back, as `river-pilot-daemon link` does over SSH.
/// A stream's connection, which may close its computer's older ones once it
/// proves itself the newest (`Newest::supersede`).
struct Newest {
    lines: Arc<SshLines>,
    connection: usize,
}

impl Newest {
    /// Closes its computer's other connections: a daemon links natively
    /// over one connection at a time, so a link hello on a new one means it
    /// restarted or dialed again, and those it left (killed, it sent no
    /// close) would otherwise hold its old link here until they time out,
    /// keeping its new link waiting on the old one.
    fn supersede(&self, peer: &EndpointId) {
        self.lines.close_others(
            peer,
            self.connection,
            &Close::new(CloseCode::RESTARTING, "a newer connection took over"),
        );
    }
}

async fn link_to_daemon(
    mut quic_send: SendStream,
    mut quic_recv: RecvStream,
    socket: Option<PathBuf>,
    peer_id: EndpointId,
    granted: Option<String>,
    newest: Newest,
) {
    let Ok(Some((first, rest))) =
        tokio::time::timeout(STEP_DEADLINE, read_first_line(&mut quic_recv)).await
    else {
        debug!(peer = %peer_id.fmt_short(), "river-pilot/link/1 stream sent no first line in time");
        let _ = quic_send.reset(NOT_A_LINK.into());
        let _ = quic_recv.stop(NOT_A_LINK.into());
        return;
    };
    let connected = async {
        let socket = socket.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "this daemon has no control socket yet",
            )
        })?;
        connect_daemon(&socket).await
    };
    if first == LINK_PROBE {
        let answer = match tokio::time::timeout(STEP_DEADLINE, connected).await {
            Ok(Ok(_daemon)) => serde_json::json!({ "ok": true }),
            Ok(Err(error)) => serde_json::json!({ "ok": false, "error": format!("{error}") }),
            Err(_) => serde_json::json!({ "ok": false, "error": "the daemon did not answer" }),
        };
        let _ = quic_send.write_all(format!("{answer}\n").as_bytes()).await;
        let _ = quic_send.finish();
        return;
    }
    if !granted.is_some_and(|host| is_link_hello(&first, &host)) {
        debug!(peer = %peer_id.fmt_short(), "river-pilot/link/1 stream did not start with its granted host's hello");
        let _ = quic_send.reset(NOT_A_LINK.into());
        let _ = quic_recv.stop(NOT_A_LINK.into());
        return;
    }
    newest.supersede(&peer_id);
    let daemon = match tokio::time::timeout(STEP_DEADLINE, connected).await {
        Ok(Ok(daemon)) => daemon,
        Ok(Err(error)) => {
            debug!(peer = %peer_id.fmt_short(), %error, "river-pilot/link/1 could not reach the daemon");
            let _ = quic_send.reset(0u32.into());
            return;
        }
        Err(_) => {
            debug!(peer = %peer_id.fmt_short(), "river-pilot/link/1 timed out reaching the daemon");
            let _ = quic_send.reset(0u32.into());
            return;
        }
    };
    let (mut daemon_read, mut daemon_write) = tokio::io::split(daemon);
    let failed = {
        let to_daemon = async {
            daemon_write.write_all(first.as_bytes()).await?;
            daemon_write.write_all(b"\n").await?;
            daemon_write.write_all(&rest).await?;
            tokio::io::copy(&mut quic_recv, &mut daemon_write).await?;
            daemon_write.shutdown().await
        };
        let from_daemon = tokio::io::copy(&mut daemon_read, &mut quic_send);
        tokio::pin!(to_daemon, from_daemon);
        let mut client_finished = false;
        // The link ends when the daemon closes its side, or either side
        // breaks: then both directions stop, and dropping the socket tells
        // the daemon the session is over. A client that finished sending
        // has its session end at the daemon (`serve_link`); a named pipe
        // cannot half-close, so on Windows that ends it here at once.
        loop {
            tokio::select! {
                sent = &mut to_daemon, if !client_finished => match sent {
                    Ok(()) if cfg!(unix) => client_finished = true,
                    Ok(()) => break None,
                    Err(error) => break Some(error),
                },
                copied = &mut from_daemon => break copied.err(),
            }
        }
    };
    match failed {
        None => {
            let _ = quic_send.finish();
        }
        Some(error) => {
            debug!(peer = %peer_id.fmt_short(), %error, "river-pilot/link/1 stream ended with an error");
            let _ = quic_send.reset(0u32.into());
            let _ = quic_recv.stop(0u32.into());
        }
    }
}

/// Connects to this daemon's own control socket, refusing a socket whose
/// listener is another process: this daemon serves it, so nothing else may.
#[cfg(unix)]
async fn connect_daemon(socket: &Path) -> std::io::Result<tokio::net::UnixStream> {
    let stream = tokio::net::UnixStream::connect(socket).await?;
    let peer = stream.peer_cred()?;
    let ours = peer.uid() == rustix::process::geteuid().as_raw()
        && peer
            .pid()
            .is_none_or(|pid| u32::try_from(pid).ok() == Some(std::process::id()));
    if !ours {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the control socket is not this daemon's",
        ));
    }
    Ok(stream)
}

/// Connects to this daemon's own control pipe, waiting while every instance
/// of it is busy, and refusing a pipe served by another process: this
/// daemon serves it, so nothing else may. The pipe may identify this end,
/// never impersonate it.
#[cfg(windows)]
async fn connect_daemon(
    socket: &Path,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::{
        Foundation::ERROR_PIPE_BUSY, Storage::FileSystem::SECURITY_IDENTIFICATION,
        System::Pipes::GetNamedPipeServerProcessId,
    };
    let name = river_pilot_installer::ipc::pipe_name_for_path(socket);
    let client = loop {
        match tokio::net::windows::named_pipe::ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name)
        {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            opened => break opened?,
        }
    };
    let mut server = 0u32;
    // SAFETY: `client` is a connected pipe handle for the duration of the call,
    // and `server` outlives it.
    let ok = unsafe { GetNamedPipeServerProcessId(client.as_raw_handle() as _, &raw mut server) };
    if ok == 0 || server != std::process::id() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the control pipe is not this daemon's",
        ));
    }
    Ok(client)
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
    link_lines: Arc<SshLines>,
}

static GLOBAL: LazyLock<Global> = LazyLock::new(|| Global {
    allowed: Arc::new(AllowedHosts::default()),
    lines: Arc::new(SshLines::default()),
    link_lines: Arc::new(SshLines::default()),
});

/// The daemon's live inbound `river-pilot/ssh/1` allowlist.
pub fn allowed() -> Arc<AllowedHosts> {
    GLOBAL.allowed.clone()
}

/// The daemon's live inbound `river-pilot/ssh/1` connections.
pub fn lines() -> Arc<SshLines> {
    GLOBAL.lines.clone()
}

/// The daemon's live inbound `river-pilot/link/1` connections.
pub fn link_lines() -> Arc<SshLines> {
    GLOBAL.link_lines.clone()
}

/// Resets process-global `river-pilot/ssh/1` state between in-process tests.
#[cfg(test)]
pub(crate) fn reset_for_test() {
    GLOBAL
        .allowed
        .replace(HashSet::new(), crate::iroh_hosts::DEFAULT_SSH_PORT);
    GLOBAL.allowed.replace_links(HashMap::new());
    GLOBAL.lines.revoke_all(&Close::restarting());
    GLOBAL.link_lines.revoke_all(&Close::restarting());
}
