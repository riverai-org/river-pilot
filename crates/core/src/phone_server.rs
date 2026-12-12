//! Serves phones that connect straight to this daemon: `wss://<address>:
//! <port>/client` with the certificate of `crate::phone_identity`, the
//! handshake of `river_pilot_relay_protocol::direct`, then the client frames of
//! `river_pilot_relay_protocol::frames`, whose calls `remote_control::answer`
//! answers.
//!
//! Nothing here listens unless `crate::phones` hands it an address. One
//! `Server` serves one listener generation: closing it stops its accept
//! loops, refuses every handshake still under way, and hangs up every
//! phone. A socket gets `STEP_TIMEOUT` for TLS, for the WebSocket upgrade
//! and for its hello; at most `HANDSHAKES` sockets may be at those steps at
//! once, and `SOURCE_HANDSHAKES` from one source (an IPv4 address or an
//! IPv6 /64). A source whose handshakes keep failing is turned away for a
//! while. No call is read before the phone is admitted, and until then the
//! socket may carry only `BEFORE_WELCOME` bytes, and no frame that announces
//! more; an admitted phone may send any frame or message this machine can
//! hold (`machine_memory::share`).

use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt, stream::SplitSink};
use parking_lot::Mutex;
use river_pilot_relay_protocol::{
    ClientFrame, HostInfo, RelayToClient,
    direct::{
        CLOSE_BAD_HELLO, CLOSE_CODE_REFUSED, DIRECT_PROTOCOL, DaemonFrame, NONCE_BYTES, PhoneFrame,
    },
};
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, watch},
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval_at, timeout},
};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
        http::StatusCode,
        protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode},
    },
};
use tracing::{debug, info, warn};

use crate::{
    app::Core,
    phone_feed::Feed,
    phone_identity::Identity,
    phone_pairing::{Admitted, Offers, Refusal, admit},
};

/// How long each handshake step may take.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): a socket not yet admitted cannot hold a handshake slot for
/// ever.
const STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// Sockets at a handshake step at once; more are closed at once.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): sockets not yet admitted cannot flood the daemon.
const HANDSHAKES: usize = 16;
/// Sockets from one source at a handshake step at once.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): one source cannot take every handshake slot.
pub(crate) const SOURCE_HANDSHAKES: usize = 4;
/// Failed handshakes from one source before it is turned away.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): a source whose handshakes keep failing is turned away before
/// admission.
pub(crate) const STRIKES: u32 = 8;
/// How long a source with `STRIKES` failures is turned away.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): a source whose handshakes keep failing waits before it may try
/// again.
const COOL_OFF: Duration = Duration::from_secs(60);
/// The sources the strike table holds; the oldest go first.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): a flood of sources cannot grow the strike table without end.
const STRIKE_TABLE: usize = 1024;
/// What a socket may send before its phone is admitted: the upgrade
/// request and the hello, both small. Anyone who reaches the port can
/// send this much, so it is all a stranger can make this daemon hold. It
/// bounds all the socket sends, and the length any one frame announces
/// (`Metered`). An admitted phone's frames have no limit.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): it is all a stranger can make this daemon hold before
/// admission.
const BEFORE_WELCOME: usize = 1024 * 1024;
/// Frames waiting for one phone, as the relay session allows.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): a phone that falls behind reconnects and resyncs, so nothing is
/// lost.
pub(crate) const QUEUE: usize = 512;
/// Sockets one phone may hold at once; a newer one replaces the oldest. So
/// at most this many per paired phone are ever connected.
pub(crate) const DEVICE_SOCKETS: usize = 4;
const PING_EVERY: Duration = Duration::from_secs(20);
const SILENCE_LIMIT: Duration = Duration::from_secs(60);
pub(crate) const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a closing server lets its phones hear why before it drops them.
pub(crate) const DRAIN: Duration = Duration::from_secs(2);
/// The close code a phone that fell behind or was replaced gets: it
/// reconnects and resyncs.
pub(crate) const CLOSE_AGAIN: u16 = 1013;
/// The close code for a phone removed while connected, or a listener
/// turned off: the phone stops retrying and asks to pair again.
pub(crate) const CLOSE_NOT_PAIRED: u16 = river_pilot_relay_protocol::direct::CLOSE_NOT_PAIRED;
pub(crate) const REMOVED: &str =
    "This phone was removed from this River Pilot. Pair again to reconnect.";

/// Why a live socket is being closed from this side.
#[derive(Clone, Debug)]
pub(crate) struct Hangup {
    pub(crate) code: u16,
    pub(crate) reason: String,
}

/// A connected phone's way to be hung up on.
struct Line {
    hangup: Mutex<Option<Hangup>>,
    wake: Notify,
}

impl Line {
    fn hung_up(&self) -> Option<Hangup> {
        self.hangup.lock().clone()
    }

    /// Resolves once this socket is hung up on, at once if it already is.
    async fn wait(&self) -> Hangup {
        loop {
            let woken = self.wake.notified();
            if let Some(hangup) = self.hung_up() {
                return hangup;
            }
            woken.await;
        }
    }
}

/// A phone admitted and connected now.
struct Live {
    device: String,
    line: Arc<Line>,
}

/// The order phones' connections were listed in, across both paths, so the
/// oldest of a phone's connections is known whichever path it is on.
static JOINED: AtomicU64 = AtomicU64::new(0);

/// Held while a connection is listed on either path, so two connections of
/// one phone joining at once, one on each path, never both find room.
static JOINING: Mutex<()> = Mutex::new(());

/// The next place in the order connections are listed in.
pub(crate) fn next_joined() -> u64 {
    JOINED.fetch_add(1, Ordering::Relaxed)
}

/// Held while a connection is listed, on either path.
pub(crate) fn joining() -> parking_lot::MutexGuard<'static, ()> {
    JOINING.lock()
}

/// The other path's connections, for the cap on a phone's connections,
/// which counts both paths together.
pub(crate) trait OtherPath: Send + Sync {
    /// When each of `device`'s connections that is still open was listed.
    fn open(&self, device: &str) -> Vec<u64>;
    /// Closes the connection listed at `joined` with 1013: a newer one of
    /// its phone replaced it.
    fn replace(&self, joined: u64);
}

/// Makes room for one more connection of `device`, whose open connections
/// on the joining path were listed at `mine`: while it has
/// `DEVICE_SOCKETS` open across both paths, its oldest, on whichever path,
/// is closed with 1013 and resyncs. Called with [`joining`] held.
pub(crate) fn make_room(
    device: &str,
    mine: &[u64],
    replace_mine: impl Fn(u64),
    other: Option<&Arc<dyn OtherPath>>,
) {
    let theirs = other.map(|other| other.open(device)).unwrap_or_default();
    let mut all: Vec<u64> = mine.iter().chain(&theirs).copied().collect();
    all.sort_unstable();
    let extra = (all.len() + 1).saturating_sub(DEVICE_SOCKETS);
    for oldest in &all[..extra] {
        if mine.contains(oldest) {
            replace_mine(*oldest);
        } else if let Some(other) = other {
            other.replace(*oldest);
        }
    }
}

/// The phones connected now, so a revocation or a listener turned off can
/// close them.
pub(crate) struct Sockets {
    live: Mutex<HashMap<u64, Live>>,
    /// The Iroh path's connections, which the cap per phone counts too.
    other: Mutex<Option<Arc<dyn OtherPath>>>,
    /// How many sockets are listed, for a test to wait on.
    count: watch::Sender<usize>,
}

impl Default for Sockets {
    fn default() -> Self {
        Self {
            live: Mutex::default(),
            other: Mutex::default(),
            count: watch::Sender::new(0),
        }
    }
}

impl OtherPath for Sockets {
    fn open(&self, device: &str) -> Vec<u64> {
        self.live
            .lock()
            .iter()
            .filter(|(_, live)| live.device == device && live.line.hung_up().is_none())
            .map(|(id, _)| *id)
            .collect()
    }

    fn replace(&self, joined: u64) {
        if let Some(live) = self.live.lock().get(&joined) {
            hang_up(
                &live.line,
                &Hangup {
                    code: CLOSE_AGAIN,
                    reason: "This phone connected again".into(),
                },
            );
        }
    }
}

/// A socket's place among the connected ones. Dropping it, however its
/// session ends (returning, failing, or its task aborted), unlists the
/// socket and hangs up its line, so no call it queued starts afterwards.
pub(crate) struct Registration {
    sockets: Arc<Sockets>,
    id: u64,
    line: Arc<Line>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        hang_up(
            &self.line,
            &Hangup {
                code: CLOSE_AGAIN,
                reason: "The phone's connection ended".into(),
            },
        );
        let mut live = self.sockets.live.lock();
        live.remove(&self.id);
        self.sockets.count.send_replace(live.len());
    }
}

impl Sockets {
    /// Watches how many sockets are listed.
    #[cfg(test)]
    pub(crate) fn listed(&self) -> watch::Receiver<usize> {
        self.count.subscribe()
    }

    /// The devices connected now, one entry per socket.
    pub(crate) fn devices(&self) -> Vec<String> {
        self.live
            .lock()
            .values()
            .map(|live| live.device.clone())
            .collect()
    }

    /// Closes every socket of `device`, or every socket with `None`.
    pub(crate) fn hang_up(&self, device: Option<&str>, hangup: &Hangup) {
        for live in self.live.lock().values() {
            if device.is_none_or(|device| device == live.device) {
                hang_up(&live.line, hangup);
            }
        }
    }

    /// Hangs up and unlists every socket between in-process tests, keeping
    /// the link to the Iroh path's [`OtherPath`].
    #[cfg(test)]
    pub(crate) fn reset_for_test(&self) {
        let hangup = Hangup {
            code: river_pilot_relay_protocol::direct::CLOSE_OFF,
            reason: "test reset".into(),
        };
        let mut live = self.live.lock();
        for entry in live.values() {
            hang_up(&entry.line, &hangup);
        }
        live.clear();
        self.count.send_replace(0);
    }

    /// How many sockets of `device` are listed and not hung up.
    #[cfg(test)]
    pub(crate) fn answering(&self, device: &str) -> usize {
        self.live
            .lock()
            .values()
            .filter(|live| live.device == device && live.line.hung_up().is_none())
            .count()
    }

    /// Counts the Iroh path's connections in the cap per phone.
    pub(crate) fn pair_with(&self, other: Arc<dyn OtherPath>) {
        *self.other.lock() = Some(other);
    }

    /// Lists a socket of `device`; a device with `DEVICE_SOCKETS`
    /// connections across both paths loses its oldest ([`make_room`]). A
    /// socket already hung up stays listed until its session ends, and no
    /// longer counts: so however many sockets a phone opens before the ones
    /// they replace have gone, at most `DEVICE_SOCKETS` of its connections
    /// are open.
    pub(crate) fn join(self: &Arc<Self>, device: &str) -> Registration {
        let _joining = joining();
        let other = self.other.lock().clone();
        let mine = OtherPath::open(&**self, device);
        make_room(
            device,
            &mine,
            |oldest| OtherPath::replace(&**self, oldest),
            other.as_ref(),
        );
        let mut live = self.live.lock();
        let id = next_joined();
        let line = Arc::new(Line {
            hangup: Mutex::new(None),
            wake: Notify::new(),
        });
        live.insert(
            id,
            Live {
                device: device.to_owned(),
                line: line.clone(),
            },
        );
        self.count.send_replace(live.len());
        Registration {
            sockets: self.clone(),
            id,
            line,
        }
    }
}

fn hang_up(line: &Line, hangup: &Hangup) {
    let mut current = line.hangup.lock();
    if current.is_none() {
        *current = Some(hangup.clone());
    }
    drop(current);
    line.wake.notify_one();
}

/// Where a socket comes from, for limits: an IPv4 address, or an IPv6 /64,
/// which one machine can rotate addresses within.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum Source {
    V4(Ipv4Addr),
    V6([u16; 4]),
}

impl Source {
    pub(crate) fn of(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => Self::V4(v4),
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => Self::V4(v4),
                None => {
                    let segments = v6.segments();
                    Self::V6([segments[0], segments[1], segments[2], segments[3]])
                }
            },
        }
    }
}

/// Failed handshakes and handshakes under way, by source.
#[derive(Default)]
struct Sources {
    strikes: HashMap<Source, (u32, Instant)>,
    handshaking: HashMap<Source, usize>,
}

impl Sources {
    /// Whether `source` may start another handshake now; counts it if so.
    fn admit(&mut self, source: Source) -> bool {
        match self.strikes.get(&source) {
            Some((count, at)) if *count >= STRIKES && at.elapsed() < COOL_OFF => return false,
            Some((_, at)) if at.elapsed() >= COOL_OFF => {
                self.strikes.remove(&source);
            }
            _ => {}
        }
        let handshaking = self.handshaking.entry(source).or_default();
        if *handshaking >= SOURCE_HANDSHAKES {
            return false;
        }
        *handshaking += 1;
        true
    }

    fn done(&mut self, source: Source) {
        if let Some(count) = self.handshaking.get_mut(&source) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.handshaking.remove(&source);
            }
        }
    }

    fn strike(&mut self, source: Source) {
        if self.strikes.len() >= STRIKE_TABLE && !self.strikes.contains_key(&source) {
            let oldest = self
                .strikes
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(source, _)| *source);
            if let Some(oldest) = oldest {
                self.strikes.remove(&oldest);
            }
        }
        let entry = self.strikes.entry(source).or_insert((0, Instant::now()));
        entry.0 += 1;
        entry.1 = Instant::now();
    }
}

/// A handshake's place in the limits, given back when it ends.
struct Handshaking {
    server: Arc<Server>,
    source: Source,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Handshaking {
    fn drop(&mut self) {
        self.server.sources.lock().done(self.source);
    }
}

/// One listener generation: what every socket it accepts shares.
pub(crate) struct Server {
    pub(crate) core: Core,
    pub(crate) identity: Arc<Identity>,
    pub(crate) host: HostInfo,
    pub(crate) offers: Arc<Offers>,
    pub(crate) sockets: Arc<Sockets>,
    pub(crate) feed: Arc<Feed>,
    /// How long each handshake step may take; shorter in tests.
    pub(crate) step_timeout: Duration,
    /// How long one send to a phone may stall; shorter in tests.
    pub(crate) send_timeout: Duration,
    /// The largest frame or message a phone may announce once admitted:
    /// what this machine can hold (`machine_memory::share`), smaller in
    /// tests.
    pub(crate) message_limit: usize,
    tls: TlsAcceptor,
    handshakes: Arc<Semaphore>,
    sources: Mutex<Sources>,
    closed: watch::Sender<Option<Hangup>>,
    /// Tasks of this server still running, so a close can wait for them.
    running: watch::Sender<usize>,
    /// Held between a phone's admission and its listing, for a test that
    /// revokes it in between.
    #[cfg(test)]
    pub(crate) before_join: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    /// Holds every call before it starts, for tests of what may start.
    #[cfg(test)]
    pub(crate) calls: Mutex<Option<Arc<CallProbe>>>,
}

/// What a test sees of calls: each counts as arrived, waits for a permit
/// of `gate` before it starts, and counts as run or skipped once it is done.
#[cfg(test)]
pub(crate) struct CallProbe {
    pub(crate) arrived: watch::Sender<usize>,
    pub(crate) gate: Semaphore,
    pub(crate) ran: std::sync::atomic::AtomicUsize,
    pub(crate) skipped: std::sync::atomic::AtomicUsize,
    pub(crate) done: watch::Sender<usize>,
}

#[cfg(test)]
impl CallProbe {
    pub(crate) fn new() -> Self {
        Self {
            arrived: watch::Sender::new(0),
            gate: Semaphore::new(0),
            ran: std::sync::atomic::AtomicUsize::new(0),
            skipped: std::sync::atomic::AtomicUsize::new(0),
            done: watch::Sender::new(0),
        }
    }
}

/// Counts a task of `server` while it runs.
struct Running(Arc<Server>);

impl Running {
    fn new(server: &Arc<Server>) -> Self {
        server.running.send_modify(|running| *running += 1);
        Self(server.clone())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.send_modify(|running| *running -= 1);
    }
}

impl Server {
    pub(crate) fn new(
        core: Core,
        identity: Arc<Identity>,
        host: HostInfo,
        offers: Arc<Offers>,
        sockets: Arc<Sockets>,
        feed: Arc<Feed>,
    ) -> Result<Self> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("choosing TLS versions for phones")?
            .with_no_client_auth()
            .with_single_cert(
                vec![rustls::pki_types::CertificateDer::from(
                    identity.certificate().to_vec(),
                )],
                rustls::pki_types::PrivateKeyDer::Pkcs8(identity.key().to_vec().into()),
            )
            .context("loading the phone TLS identity")?;
        Ok(Self {
            core,
            identity,
            host,
            offers,
            sockets,
            feed,
            step_timeout: STEP_TIMEOUT,
            send_timeout: SEND_TIMEOUT,
            message_limit: crate::machine_memory::share(),
            tls: TlsAcceptor::from(Arc::new(config)),
            handshakes: Arc::new(Semaphore::new(HANDSHAKES)),
            sources: Mutex::new(Sources::default()),
            closed: watch::Sender::new(None),
            running: watch::Sender::new(0),
            #[cfg(test)]
            before_join: Mutex::new(None),
            #[cfg(test)]
            calls: Mutex::new(None),
        })
    }

    fn closed(&self) -> Option<Hangup> {
        self.closed.borrow().clone()
    }

    /// Ends this generation: no new socket, no handshake under way
    /// admitted, every phone hung up with `hangup`. Waits up to `DRAIN`
    /// for its phones to hear it.
    pub(crate) async fn close(&self, hangup: Hangup) {
        self.closed.send_replace(Some(hangup.clone()));
        self.sockets.hang_up(None, &hangup);
        let mut running = self.running.subscribe();
        let _ = timeout(DRAIN, running.wait_for(|running| *running == 0)).await;
    }

    /// Accepts sockets on `listener` until this server closes. The
    /// sockets it accepts are its own: dropping it drops them.
    pub(crate) async fn accept(self: Arc<Self>, listener: TcpListener) {
        let _running = Running::new(&self);
        let mut closed = self.closed.subscribe();
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                () = async { drop(closed.wait_for(Option::is_some).await) } => break,
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
                accepted = listener.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => {
                            // A file-descriptor limit or a reset before
                            // accept: the next accept may succeed.
                            debug!(%error, "accepting a phone's connection");
                            tokio::task::yield_now().await;
                            continue;
                        }
                    };
                    let source = Source::of(peer.ip());
                    if !self.sources.lock().admit(source) {
                        continue;
                    }
                    let Ok(permit) = self.handshakes.clone().try_acquire_owned() else {
                        self.sources.lock().done(source);
                        debug!(%peer, "too many phone handshakes at once; closing one");
                        continue;
                    };
                    let handshaking = Handshaking { server: self.clone(), source, _permit: permit };
                    let server = self.clone();
                    connections.spawn(async move {
                        let _running = Running::new(&server);
                        if let Err(error) = server.serve(stream, peer, handshaking).await {
                            debug!(%peer, error = %format!("{error:#}"), "phone connection ended");
                        }
                    });
                }
            }
        }
        // Closed: the sockets accepted finish on their own, having heard why.
        while connections.join_next().await.is_some() {}
    }

    async fn serve(
        self: Arc<Self>,
        stream: TcpStream,
        peer: SocketAddr,
        handshaking: Handshaking,
    ) -> Result<()> {
        let _ = stream.set_nodelay(true);
        let source = handshaking.source;
        let strike = || self.sources.lock().strike(source);
        let tls = match timeout(self.step_timeout, self.tls.accept(stream)).await {
            Ok(Ok(tls)) => tls,
            Ok(Err(error)) => {
                strike();
                return Err(error).context("TLS handshake");
            }
            Err(_) => {
                strike();
                bail!("TLS handshake timed out");
            }
        };
        // The WebSocket library fixes its limits when the socket is made,
        // so they are what an admitted phone may announce: anything this
        // machine can hold. A frame or message announced past that, which
        // the library would otherwise try to allocate and abort the daemon
        // on, ends this one connection. Until the welcome `Metered` bounds
        // what the socket sends far lower, below the library.
        let tls = Metered::new(tls, BEFORE_WELCOME);
        let config = WebSocketConfig::default()
            .max_frame_size(Some(self.message_limit))
            .max_message_size(Some(self.message_limit));
        let upgrade = timeout(
            self.step_timeout,
            tokio_tungstenite::accept_hdr_async_with_config(tls, only_client_route, Some(config)),
        )
        .await;
        let mut socket = match upgrade {
            Ok(Ok(socket)) => socket,
            Ok(Err(error)) => {
                strike();
                return Err(error).context("WebSocket upgrade");
            }
            Err(_) => {
                strike();
                bail!("WebSocket upgrade timed out");
            }
        };
        let admitted = match self.handshake(&mut socket).await {
            Ok(admitted) => admitted,
            Err(refusal) => {
                strike();
                info!(%peer, code = refusal.code, reason = %refusal.reason, "refused a phone");
                close(&mut socket, refusal.code, &refusal.reason).await;
                return Ok(());
            }
        };
        drop(handshaking);
        // Whatever the library has already read past the hello was checked
        // and stays in its buffer; what it reads from here is not counted.
        socket.get_mut().admit();
        info!(%peer, device = %admitted.phone.id, paired = admitted.offer.is_some(), "phone connected");
        self.record(&admitted, Some(peer.ip())).await;
        let result = self.session(socket, &admitted).await;
        self.record(&admitted, None).await;
        crate::phones::changed(&self.core);
        result
    }

    /// Writes a connection's opening (`peer`'s address) or its close to the
    /// phone's row, for the list of devices; only while the row is still
    /// the pairing the connection was admitted under.
    async fn record(&self, admitted: &Admitted, peer: Option<IpAddr>) {
        let core = self.core.clone();
        let id = admitted.phone.id.clone();
        let generation = admitted.phone.generation().to_owned();
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let _ = tokio::task::spawn_blocking(move || {
            let store = core.state.store.lock();
            let written = match peer {
                Some(peer) => store.phone_wss_connected(
                    &id,
                    &generation,
                    &peer.to_canonical().to_string(),
                    &at,
                ),
                None => store.phone_active(&id, &generation, &at),
            };
            if let Err(error) = written {
                warn!(error = %format!("{error:#}"), "recording a phone's connection");
            }
        })
        .await;
    }

    /// The challenge and the hello. Every failure is a refusal the phone
    /// is told.
    async fn handshake<S>(&self, socket: &mut WebSocketStream<S>) -> Result<Admitted, Refusal>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let bad = |reason: &str| Refusal::new(CLOSE_BAD_HELLO, reason);
        let nonce: [u8; NONCE_BYTES] =
            aws_lc_rs::rand::generate(&aws_lc_rs::rand::SystemRandom::new())
                .map_err(|_| bad("could not draw a challenge"))?
                .expose();
        let challenge = DaemonFrame::Challenge {
            protocol: DIRECT_PROTOCOL,
            nonce: URL_SAFE_NO_PAD.encode(nonce),
        };
        let text =
            serde_json::to_string(&challenge).map_err(|_| bad("could not send a challenge"))?;
        timeout(SEND_TIMEOUT, socket.send(Message::Text(text.into())))
            .await
            .map_err(|_| bad("sending the challenge timed out"))?
            .map_err(|_| bad("sending the challenge failed"))?;
        let hello = timeout(self.step_timeout, async {
            while let Some(message) = socket.next().await {
                match message {
                    Ok(Message::Text(text)) => return Some(text),
                    Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                    _ => return None,
                }
            }
            None
        })
        .await
        .map_err(|_| bad("no hello in time"))?
        .ok_or_else(|| bad("expected a hello"))?;
        let hello: PhoneFrame =
            serde_json::from_str(&hello).map_err(|_| bad("the hello is not readable"))?;
        // New phones pair over Iroh, with Allow on the computer: this path
        // only serves phones paired before, and a code it would take was
        // never issued for it.
        if matches!(
            &hello,
            PhoneFrame::Hello {
                pairing: Some(_),
                ..
            }
        ) {
            return Err(Refusal::new(
                CLOSE_CODE_REFUSED,
                format!(
                    "{} pairs new phones over its new connection. Update the River Pilot app, then scan a new code.",
                    self.host.name
                ),
            ));
        }
        let core = self.core.clone();
        let offers = self.offers.clone();
        let pin = *self.identity.pin();
        let host = self.host.name.clone();
        let closed = self.closed.subscribe();
        tokio::task::spawn_blocking(move || {
            let store = core.state.store.lock();
            // Under the store lock, which a reset takes to unpair every
            // phone: a phone this generation admits is one a reset after
            // it removes, and none is admitted once it closed.
            if let Some(hangup) = closed.borrow().clone() {
                return Err(Refusal::new(hangup.code, hangup.reason));
            }
            admit(&store, &offers, hello, &nonce, Some(&pin), &host)
        })
        .await
        .map_err(|_| bad("checking the hello failed"))?
    }

    /// Serves an admitted phone until it leaves, falls behind, stops
    /// answering, or is hung up on. A hangup goes before anything else the
    /// socket has to do.
    pub(crate) async fn session<S>(
        &self,
        socket: WebSocketStream<S>,
        admitted: &Admitted,
    ) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let (mut sink, mut stream) = socket.split();
        let (tx, mut rx) = mpsc::channel::<String>(QUEUE);
        let device = admitted.phone.id.clone();
        let initial_hosts = crate::remote_control::advertised_hosts(&self.core, &self.host);
        // On the feed and listed as connected before the phone hears it is
        // in, so nothing after its welcome passes it by.
        let feed = {
            let (core, feed, tx, own, initial) = (
                self.core.clone(),
                self.feed.clone(),
                tx.clone(),
                self.host.clone(),
                initial_hosts.clone(),
            );
            tokio::task::spawn_blocking(move || {
                feed.subscribe_with_peers(&core.state.store.lock(), tx, own, initial)
            })
            .await
            .context("joining the phone feed")??
        };
        feed.watch(true);
        feed.sync_hosts(&self.core);
        #[cfg(test)]
        let paused = self.before_join.lock().clone();
        #[cfg(test)]
        if let Some((reached, resume)) = paused {
            reached.notify_one();
            resume.notified().await;
        }
        let registration = self.sockets.join(&device);
        // A revocation or a close between the hello and `join` found no
        // socket to hang up: look again now that a later one will.
        let line = registration.line.clone();
        // The same pairing: one made again since (on Iroh, with Allow) is
        // another, whose phone this socket is not.
        let still_paired = {
            let (core, device) = (self.core.clone(), device.clone());
            let generation = admitted.phone.generation().to_owned();
            tokio::task::spawn_blocking(move || core.state.store.lock().paired_phone(&device))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .is_some_and(|row| row.generation() == generation)
        };
        if let Some(hangup) = self.closed() {
            hang_up(&line, &hangup);
        } else if !still_paired {
            hang_up(
                &line,
                &Hangup {
                    code: CLOSE_NOT_PAIRED,
                    reason: REMOVED.into(),
                },
            );
        }
        crate::phones::changed(&self.core);
        // Where the same computer is over Iroh, told inside this pinned
        // TLS after the phone's hello: an app that knows it moves there.
        let welcome = DaemonFrame::Welcome {
            device: device.clone(),
            host: self.host.clone(),
            iroh: crate::phone_endpoint::offer(),
        };
        let hosts = RelayToClient::Hosts {
            hosts: initial_hosts,
        };
        // Wait a full period before the first ping: the phone just finished
        // its handshake, and an immediate t=0 ping can race a revocation
        // right after `hosts` and drop the close frame.
        let mut ping = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut heard = Instant::now();
        let mut ended: Result<Option<Hangup>> = Ok(None);
        // A send a hangup cut short may have left part of a frame buffered,
        // which a close would flush: the socket is then dropped unflushed.
        // So is one that failed or stalled, which may have too, and which no
        // revocation can reach once the socket is unlisted below.
        let mut abandoned = false;
        for frame in [
            serde_json::to_string(&welcome)?,
            serde_json::to_string(&hosts)?,
        ] {
            match deliver(
                &mut sink,
                &line,
                Message::Text(frame.into()),
                self.send_timeout,
            )
            .await
            {
                Delivered::Sent => {}
                Delivered::HungUp { hangup, cut } => {
                    abandoned = cut;
                    ended = Ok(Some(hangup));
                    break;
                }
                Delivered::Failed(error) => {
                    ended = Err(error.context("sending welcome"));
                    break;
                }
            }
        }
        if matches!(ended, Ok(None)) {
            ended = loop {
                if let Some(hangup) = line.hung_up() {
                    break Ok(Some(hangup));
                }
                tokio::select! {
                    biased;
                    hangup = line.wait() => break Ok(Some(hangup)),
                    () = feed.overflowed() => {
                        break Ok(Some(Hangup {
                            code: CLOSE_AGAIN,
                            reason: "River Pilot fell behind; reconnect to resync".into(),
                        }));
                    }
                    outbound = rx.recv() => {
                        let Some(text) = outbound else { break Ok(None) };
                        match deliver(&mut sink, &line, Message::Text(text.into()), self.send_timeout).await {
                            Delivered::Sent => {}
                            Delivered::HungUp { hangup, cut } => {
                                abandoned = cut;
                                break Ok(Some(hangup));
                            }
                            Delivered::Failed(error) => break Err(error.context("sending to the phone")),
                        }
                    }
                    inbound = stream.next() => {
                        let message = match inbound {
                            Some(Ok(message)) => message,
                            Some(Err(error)) => break Err(error).context("reading from the phone"),
                            None => break Ok(None),
                        };
                        heard = Instant::now();
                        match message {
                            Message::Text(text) => self.call(&text, &device, admitted.phone.generation(), &line, &tx),
                            Message::Close(_) => break Ok(None),
                            _ => {}
                        }
                    }
                    _ = ping.tick() => {
                        if heard.elapsed() > SILENCE_LIMIT {
                            break Err(anyhow!("the phone was silent for 60 seconds"));
                        }
                        match deliver(&mut sink, &line, Message::Ping(Default::default()), self.send_timeout).await {
                            Delivered::Sent => {}
                            Delivered::HungUp { hangup, cut } => {
                                abandoned = cut;
                                break Ok(Some(hangup));
                            }
                            Delivered::Failed(error) => break Err(error.context("pinging the phone")),
                        }
                    }
                }
            };
        }
        drop(registration);
        drop(feed);
        if abandoned || ended.is_err() {
            // Dropped, not closed: nothing buffered for the phone leaves.
            return ended.map(|_| ());
        }
        if let Ok(Some(hangup)) = &ended {
            let frame = close_frame(hangup.code, &hangup.reason);
            let _ = timeout(SEND_TIMEOUT, sink.send(Message::Close(Some(frame)))).await;
        }
        let _ = timeout(Duration::from_secs(5), sink.close()).await;
        ended.map(|_| ())
    }

    /// Answers one call frame, on the core's runtime, with
    /// `remote_control::answer`. A phone may have any number of calls running. A socket
    /// hung up on, or gone, starts no more calls, queued ones included; a
    /// call that has started runs to its end.
    fn call(
        &self,
        text: &str,
        device: &str,
        generation: &str,
        line: &Arc<Line>,
        tx: &mpsc::Sender<String>,
    ) {
        let ClientFrame::Call {
            host,
            id,
            call,
            args,
            ..
        } = match serde_json::from_str(text) {
            Ok(frame) => frame,
            Err(error) => {
                debug!(%error, "dropping an unreadable frame from a phone");
                return;
            }
        };
        if line.hung_up().is_some() {
            return;
        }
        let (core, tx, own, device, generation, line) = (
            self.core.clone(),
            tx.clone(),
            self.host.id.clone(),
            device.to_owned(),
            generation.to_owned(),
            line.clone(),
        );
        #[cfg(test)]
        let probe = self.calls.lock().clone();
        self.core.runtime().spawn(async move {
            #[cfg(test)]
            if let Some(probe) = &probe {
                probe.arrived.send_modify(|arrived| *arrived += 1);
                if let Ok(permit) = probe.gate.acquire().await {
                    permit.forget();
                }
                let counter = if line.hung_up().is_some() {
                    &probe.skipped
                } else {
                    &probe.ran
                };
                counter.fetch_add(1, Ordering::SeqCst);
                probe.done.send_modify(|done| *done += 1);
            }
            if line.hung_up().is_some() {
                return;
            }
            let answered = if host == own {
                answer(&core, &call, args, &device, &generation).await
            } else {
                crate::remote_control::answer_for_host(&core, &own, &host, &call, args).await
            };
            let frame = match answered {
                Ok(result) => RelayToClient::Result { host, id, result },
                Err(error) => {
                    debug!(%call, error = %format!("{error:#}"), "phone call failed");
                    RelayToClient::Error {
                        host,
                        id,
                        // A phone parks no call that may have run.
                        error: crate::link::serve::as_told(crate::errors::refusal(&error), false),
                    }
                }
            };
            match serde_json::to_string(&frame) {
                Ok(text) => {
                    if tx.send(text).await.is_err() {
                        debug!(%call, "phone left before its answer was sent");
                    }
                }
                Err(error) => warn!(%call, %error, "encoding an answer for a phone"),
            }
        });
    }
}

enum Delivered {
    Sent,
    /// Hung up on. `cut` when the send may have begun, leaving part of the
    /// frame buffered.
    HungUp {
        hangup: Hangup,
        cut: bool,
    },
    Failed(anyhow::Error),
}

/// Sends `message`, unless the phone is hung up on first: then the send is
/// abandoned, and with it the socket.
async fn deliver<S>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    line: &Line,
    message: Message,
    stall: Duration,
) -> Delivered
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Some(hangup) = line.hung_up() {
        return Delivered::HungUp { hangup, cut: false };
    }
    tokio::select! {
        biased;
        hangup = line.wait() => Delivered::HungUp { hangup, cut: true },
        sent = timeout(stall, sink.send(message)) => match sent {
            Ok(Ok(())) => Delivered::Sent,
            Ok(Err(error)) => Delivered::Failed(error.into()),
            Err(_) => Delivered::Failed(anyhow!("sending stalled for {} seconds", stall.as_secs())),
        },
    }
}

/// A phone's stream, checked as it is read until the phone is admitted.
/// The socket may send `budget` bytes in all, however many frames it splits
/// them into, and no frame that announces more than that. A read that would
/// pass either bound fails before the WebSocket library sees its bytes: the
/// library sets aside room for a frame's announced length as soon as it
/// reads the frame's header, before any of the frame arrives. Once the phone
/// is admitted nothing is counted or checked, and the bytes the library read
/// ahead were checked already. Writes pass straight through.
struct Metered<S> {
    inner: S,
    /// The bounds, until the phone is admitted.
    gate: Option<Gate>,
}

struct Gate {
    /// Bytes the socket may still send.
    left: usize,
    frames: Frames,
}

impl<S> Metered<S> {
    fn new(inner: S, budget: usize) -> Self {
        Self {
            inner,
            gate: Some(Gate {
                left: budget,
                frames: Frames::new(budget as u64),
            }),
        }
    }

    /// The phone is admitted: what it sends is no longer counted or checked.
    fn admit(&mut self) {
        self.gate = None;
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Metered<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let Some(gate) = &mut this.gate else {
            return Pin::new(&mut this.inner).poll_read(cx, buf);
        };
        if gate.left == 0 {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the socket sent more than it may before its phone was admitted",
            )));
        }
        let before = buf.filled().len();
        if buf.remaining() <= gate.left {
            std::task::ready!(Pin::new(&mut this.inner).poll_read(cx, buf))?;
        } else {
            // Never past the budget, so nothing beyond it is buffered.
            let read = {
                let mut within = ReadBuf::new(buf.initialize_unfilled_to(gate.left));
                std::task::ready!(Pin::new(&mut this.inner).poll_read(cx, &mut within))?;
                within.filled().len()
            };
            buf.advance(read);
        }
        if let Err(refused) = gate.frames.follow(&buf.filled()[before..]) {
            // Not one byte of this read reaches the library, and nothing
            // more is read.
            buf.set_filled(before);
            gate.left = 0;
            let why = match refused {
                Refused::Announced(announced) => format!(
                    "a frame announced {announced} bytes, more than a socket may send before its phone is admitted"
                ),
                Refused::Request => {
                    "the upgrade request does not start with its method, or ends a line other than with CRLF"
                        .to_owned()
                }
            };
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, why)));
        }
        gate.left -= buf.filled().len() - before;
        Poll::Ready(Ok(()))
    }
}

/// Follows what a socket sends from its first byte: the WebSocket upgrade
/// request, up to the blank line that ends it, then one frame after
/// another (RFC 6455, section 5.2). Each frame's header is read, split
/// across reads or not, and its payload skipped. A header that announces a
/// payload longer than `limit` is refused.
///
/// The request must start with its method and end every line with CRLF,
/// or it is refused. Its end must be found exactly where the WebSocket
/// library's HTTP parser finds it, since every byte after it is a frame,
/// and that parser is lenient: it takes lines that end in a bare LF, mixed
/// endings and blank lines before the request. A request in any of those
/// forms would end where this found no end, and the frames after it would
/// go unchecked. With strict CRLF lines the request ends at its first
/// `\r\n\r\n` for both. Every client a phone uses writes it so: URLSession,
/// the Network framework, OkHttp, and tungstenite.
pub(crate) struct Frames {
    limit: u64,
    at: At,
}

/// Why `Frames` stopped following a socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// A frame announced this many bytes, more than the limit.
    Announced(u64),
    /// The upgrade request did not start with its method, or ended a line
    /// other than with CRLF.
    Request,
}

enum At {
    /// Before the first byte, which must start the request's method.
    Start,
    /// In the upgrade request, with this many bytes of the `\r\n\r\n`
    /// that ends it just seen.
    Request(usize),
    /// In a frame's header, with its first `have` bytes in `bytes`.
    Header { bytes: [u8; 14], have: usize },
    /// In a frame's payload, with this many bytes of it still to come.
    Payload(u64),
}

impl Frames {
    pub(crate) fn new(limit: u64) -> Self {
        Self {
            limit,
            at: At::Start,
        }
    }

    /// Follows `bytes`, the next the socket sent.
    pub(crate) fn follow(&mut self, mut bytes: &[u8]) -> Result<(), Refused> {
        while let Some((&byte, rest)) = bytes.split_first() {
            match &mut self.at {
                At::Start => {
                    if !byte.is_ascii_uppercase() {
                        return Err(Refused::Request);
                    }
                    bytes = rest;
                    self.at = At::Request(0);
                }
                At::Request(seen) => {
                    bytes = rest;
                    // An odd count means a CR was the last byte, so this one
                    // must be its LF.
                    *seen = match (byte, *seen) {
                        (b'\n', 1 | 3) => *seen + 1,
                        (b'\n', _) | (_, 1 | 3) => return Err(Refused::Request),
                        (b'\r', _) => *seen + 1,
                        _ => 0,
                    };
                    if *seen == 4 {
                        self.at = At::header();
                    }
                }
                At::Header {
                    bytes: header,
                    have,
                } => {
                    let take = (header_len(header, *have) - *have).min(bytes.len());
                    header[*have..*have + take].copy_from_slice(&bytes[..take]);
                    *have += take;
                    bytes = &bytes[take..];
                    if *have == header_len(header, *have) {
                        let announced = payload_len(header);
                        if announced > self.limit {
                            return Err(Refused::Announced(announced));
                        }
                        self.at = if announced == 0 {
                            At::header()
                        } else {
                            At::Payload(announced)
                        };
                    }
                }
                At::Payload(left) => {
                    let take = (*left).min(bytes.len() as u64);
                    *left -= take;
                    // `take` is at most `bytes.len()`.
                    bytes = &bytes[take as usize..];
                    if *left == 0 {
                        self.at = At::header();
                    }
                }
            }
        }
        Ok(())
    }
}

impl At {
    fn header() -> Self {
        Self::Header {
            bytes: [0; 14],
            have: 0,
        }
    }
}

/// The length of a frame header whose first `have` bytes are `header`:
/// two, until the second byte says how the length is written and whether a
/// masking key follows.
fn header_len(header: &[u8; 14], have: usize) -> usize {
    if have < 2 {
        return 2;
    }
    let extended = match header[1] & 0x7f {
        126 => 2,
        127 => 8,
        _ => 0,
    };
    let mask = if header[1] & 0x80 != 0 { 4 } else { 0 };
    2 + extended + mask
}

/// The payload length a whole frame header announces.
fn payload_len(header: &[u8; 14]) -> u64 {
    match header[1] & 0x7f {
        126 => u64::from(u16::from_be_bytes([header[2], header[3]])),
        127 => u64::from_be_bytes([
            header[2], header[3], header[4], header[5], header[6], header[7], header[8], header[9],
        ]),
        short => u64::from(short),
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Metered<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A call from an admitted phone: the calls `remote_control` answers, and
/// `unpair`, with which a phone that forgets this River Pilot removes itself:
/// only the pairing its socket was admitted under, `generation`, so a call
/// left over from before the phone paired again removes nothing. It is
/// answered as done either way.
async fn answer(
    core: &Core,
    call: &str,
    args: Value,
    device: &str,
    generation: &str,
) -> Result<Value> {
    match call {
        "unpair" => {
            let (core, device, generation) =
                (core.clone(), device.to_owned(), generation.to_owned());
            tokio::task::spawn_blocking(move || crate::phones::unpair(&core, &device, &generation))
                .await
                .context("unpairing a phone")??;
            Ok(Value::Object(Default::default()))
        }
        _ => crate::remote_control::answer(core, call, args).await,
    }
}

/// Upgrades only `/client`; any other path gets 404, and a request from a
/// web page, which carries an `Origin`, 403.
#[allow(clippy::result_large_err)]
fn only_client_route(request: &Request, response: Response) -> Result<Response, ErrorResponse> {
    let refuse = |status: StatusCode| {
        let mut refusal = ErrorResponse::new(None);
        *refusal.status_mut() = status;
        refusal
    };
    if request.uri().path() != "/client" {
        return Err(refuse(StatusCode::NOT_FOUND));
    }
    if request.headers().contains_key("origin") {
        return Err(refuse(StatusCode::FORBIDDEN));
    }
    Ok(response)
}

/// A close frame whose reason fits one.
fn close_frame(code: u16, reason: &str) -> CloseFrame {
    CloseFrame {
        code: CloseCode::from(code),
        reason: Refusal::new(code, reason).reason.into(),
    }
}

async fn close<S>(socket: &mut WebSocketStream<S>, code: u16, reason: &str)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let _ = timeout(SEND_TIMEOUT, socket.close(Some(close_frame(code, reason)))).await;
}

/// Binds every address in `addresses` on `port`.
pub(crate) async fn bind(addresses: &[IpAddr], port: u16) -> Result<Vec<TcpListener>> {
    if addresses.is_empty() {
        bail!("no address to listen on");
    }
    let mut listeners = Vec::new();
    for address in addresses {
        let address = SocketAddr::new(*address, port);
        listeners.push(
            TcpListener::bind(address)
                .await
                .with_context(|| format!("listening on {address}"))?,
        );
    }
    Ok(listeners)
}
