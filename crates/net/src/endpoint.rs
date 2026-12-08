//! The daemon's one Iroh endpoint: built from [`Connections`], it accepts
//! connections for the protocols it was given, admits each one through the
//! limits in [`crate::admission`], and hands it to its protocol by ALPN
//! until the protocol welcomes or refuses it.
//!
//! Until its welcome a connection may open one bidirectional stream and no
//! unidirectional stream; its protocol may read at most
//! [`BEFORE_WELCOME_WINDOW`] bytes from it, and QUIC's flow control holds
//! the sender to that much unread. It must finish its handshake and send its
//! hello within [`STEP_DEADLINE`]. Its welcome raises the limits to QUIC's
//! defaults.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    future::Future,
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use iroh::{
    EndpointAddr, EndpointId, RelayMode, SecretKey,
    address_lookup::{
        DnsAddressLookup, PkarrPublisher, PkarrResolver, dns::N0_DNS_ENDPOINT_ORIGIN_PROD,
    },
    dns::{DnsResolver, FallbackMode},
    endpoint::{
        AfterHandshakeOutcome, BindOpts, ConnectError, ConnectingError, Connection,
        ConnectionError, EndpointHooks, Incoming, IncomingAddr, PortmapperConfig,
        QuicTransportConfig, RecvStream, SendStream, Side, TransportErrorCode, VarInt, presets,
    },
};
use parking_lot::Mutex;
use tokio::{
    io::{AsyncRead, ReadBuf},
    sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot, watch},
    task::JoinSet,
};
use tracing::{debug, info, warn};

use crate::{
    admission::{
        HANDSHAKES, PairedHandshake, PairedHandshakes, Pool, PoolPlace, Pools, Source, SourcePlace,
        Sources,
    },
    close::{Close, CloseCode},
    paths::{self, PathKind, Usage},
    settings::{Connections, Listen, Lookup, Relays},
};

/// How long a connection has to send its hello: to be welcomed, or to be
/// heard ([`Unwelcomed::heard`]) while it waits for a decision. Then a handshake still under way is
/// dropped, and a connection past it is closed with
/// [`CloseCode::BAD_HELLO`], in either pool. One deadline per connection,
/// from its first packet: it covers the QUIC handshake too, so a handshake
/// that stalls gives its place back by then, rather than at QUIC's own idle
/// timeout.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24, as `STEP_TIMEOUT`), unchanged by the move to Iroh: a
/// connection not yet welcomed cannot hold its place for ever. Covering the
/// handshake too: confirmed by the maintainer, 2026-11-30.
pub const STEP_DEADLINE: Duration = Duration::from_secs(10);

/// The ALPN of a native host-to-host link: one QUIC connection between two
/// daemons whose bidirectional streams each carry one connection of a link
/// (its control and its data connection) as the newline-delimited lines the
/// link speaks, with nothing between the stream and the daemon.
pub const LINK_ALPN: &[u8] = b"river-pilot/link/1";

/// The TLS alert a server ends its handshake with when it serves none of the
/// ALPNs the client offered (RFC 7301 §3.2, `no_application_protocol`).
const NO_APPLICATION_PROTOCOL: u8 = 120;

/// Whether `error`, from dialing an endpoint on one ALPN, says that endpoint
/// serves nothing on that ALPN: its TLS handshake ended with
/// `no_application_protocol`. A caller with an older protocol to fall back
/// on dials that one instead. Any other failure (unreachable, refused, timed
/// out) says nothing about which protocols the far end serves.
pub fn alpn_unserved(error: &anyhow::Error) -> bool {
    let unserved = TransportErrorCode::crypto(NO_APPLICATION_PROTOCOL);
    error.chain().any(|cause| match connection_error(cause) {
        Some(ConnectionError::ConnectionClosed(close)) => close.error_code == unserved,
        Some(ConnectionError::TransportError(error)) => error.code == unserved,
        _ => false,
    })
}

/// Whether `error` says the far end closed the connection with `code`.
pub fn closed_with(error: &anyhow::Error, code: CloseCode) -> bool {
    error
        .chain()
        .any(|cause| connection_error(cause).and_then(CloseCode::of) == Some(code))
}

/// The QUIC connection error `cause` is or wraps, if any: through a dial's
/// error, or a stream's read or write error, also as an `io::Error`.
fn connection_error<'a>(
    cause: &'a (dyn std::error::Error + 'static),
) -> Option<&'a ConnectionError> {
    let cause = cause
        .downcast_ref::<io::Error>()
        .and_then(io::Error::get_ref)
        .map_or(cause, |inner| inner as &(dyn std::error::Error + 'static));
    if let Some(iroh::endpoint::ReadError::ConnectionLost(error)) =
        cause.downcast_ref::<iroh::endpoint::ReadError>()
    {
        return Some(error);
    }
    if let Some(iroh::endpoint::WriteError::ConnectionLost(error)) =
        cause.downcast_ref::<iroh::endpoint::WriteError>()
    {
        return Some(error);
    }
    connection_error_of(cause)
}

/// The QUIC connection error `cause` is, or a dial's error wraps.
fn connection_error_of<'a>(
    cause: &'a (dyn std::error::Error + 'static),
) -> Option<&'a ConnectionError> {
    if let Some(error) = cause.downcast_ref::<ConnectionError>() {
        return Some(error);
    }
    match cause.downcast_ref::<ConnectError>()? {
        ConnectError::Connecting {
            source: ConnectingError::ConnectionError { source, .. },
            ..
        }
        | ConnectError::Connection { source, .. } => Some(source),
        _ => None,
    }
}

/// Bidirectional streams a connection may have open before its welcome.
/// QUIC refuses a second one.
///
/// Confirmed by the maintainer, 2026-11-28: a stranger gets one stream to
/// send its hello on, and nothing else.
pub const BEFORE_WELCOME_BIDI_STREAMS: u32 = 1;

/// Unidirectional streams a connection may open before its welcome: none.
///
/// Confirmed by the maintainer, 2026-11-28: a stranger gets one stream to
/// send its hello on, and nothing else.
pub const BEFORE_WELCOME_UNI_STREAMS: u32 = 0;

/// The bytes a connection may send before its welcome, across all its
/// streams. Two things hold it there:
/// - QUIC's connection receive window, this size, holds the sender back
///   once this much is unread. The window slides as the protocol reads, so
///   it alone does not bound the total.
/// - The stream [`Unwelcomed::accept_stream`] gives the protocol counts what
///   it reads: past this much before the welcome, the connection is closed
///   with [`CloseCode::BAD_HELLO`].
///
/// QUIC datagrams, which flow control does not cover, are turned off.
///
/// Confirmed by the maintainer, 2026-11-28: today's 1 MiB before welcome,
/// enforced across the whole connection.
pub const BEFORE_WELCOME_WINDOW: u32 = 1024 * 1024;

/// Bidirectional streams a welcomed connection may have open when its
/// protocol asks for QUIC's default. More wait for one to close.
///
/// QUIC's defaults after welcome; flow control makes the sender wait and
/// nothing fails. Single-stream protocols (such as `river-pilot/phone/1`)
/// narrow this to 1 bidirectional / 0 unidirectional streams, while future
/// multi-stream protocols can keep multi-bidi.
pub const AFTER_WELCOME_BIDI_STREAMS: u32 = 100;

/// Unidirectional streams a welcomed connection may have open when its
/// protocol asks for QUIC's default. More wait for one to close.
///
/// QUIC's defaults after welcome; flow control makes the sender wait and
/// nothing fails. Protocols that use no unidirectional streams (such as
/// `river-pilot/phone/1`) narrow this to 0.
pub const AFTER_WELCOME_UNI_STREAMS: u32 = 100;

/// How long a QUIC Retry token stays good: a client that echoes an older
/// one is refused, and starts again.
///
/// A direct connection whose source address is not yet proven is first
/// sent a Retry, so a forged source address can neither hold a handshake
/// place nor earn another address's strikes. The client proves its address
/// by echoing the token, which costs it one round trip. Every direct dial
/// pays it: this build of noq sends no NEW_TOKEN frames (its `bloom`
/// feature is off), so no client comes back with a token that would spare
/// it.
///
/// iroh 1.5 builds the endpoint's server configuration itself and offers no
/// way to set this, so it is noq's own default; a test holds the endpoint
/// to this value, so an upgrade cannot change it unnoticed.
pub const RETRY_TOKEN_LIFETIME: Duration = Duration::from_secs(15);

type Serving = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// One protocol the endpoint serves, chosen by its ALPN.
pub trait Protocol: Send + Sync + 'static {
    /// The ALPN connections for this protocol name.
    fn alpn(&self) -> &[u8];

    /// Whether `id` is a transport id this protocol already knows, such as
    /// a paired phone's: its connections wait for their welcome in the
    /// paired pool rather than with strangers. Answered from memory, at
    /// once, during the handshake.
    fn knows(&self, id: &EndpointId) -> bool;

    /// Bidirectional streams a welcomed connection for this protocol may
    /// have open at once. Defaults to [`AFTER_WELCOME_BIDI_STREAMS`]; a
    /// single-stream protocol such as `river-pilot/phone/1` narrows this to 1
    /// while leaving multi-stream protocols such as `river-pilot/ssh/1` free
    /// to declare more.
    fn after_welcome_bidi_streams(&self) -> u32 {
        AFTER_WELCOME_BIDI_STREAMS
    }

    /// Unidirectional streams a welcomed connection for this protocol may
    /// have open at once. Defaults to [`AFTER_WELCOME_UNI_STREAMS`]; a
    /// protocol that uses no unidirectional streams narrows this to 0.
    fn after_welcome_uni_streams(&self) -> u32 {
        AFTER_WELCOME_UNI_STREAMS
    }

    /// Serves one admitted connection for as long as it lasts. It must
    /// [`Unwelcomed::welcome`] or [`Unwelcomed::refuse`] it within
    /// [`STEP_DEADLINE`]; dropping it unwelcomed refuses it.
    fn serve(&self, connection: Unwelcomed) -> Serving;
}

/// What [`Endpoint::bind`] builds from.
pub struct Options {
    settings: Connections,
    secret_key: SecretKey,
    protocols: Vec<Arc<dyn Protocol>>,
    step_deadline: Duration,
    /// Roots trusted for relays beside the public ones, for another crate's
    /// test relay.
    #[cfg(feature = "test-support")]
    test_roots: Vec<Vec<u8>>,
    #[cfg(test)]
    pub(crate) test: TestOptions,
}

/// Test-only changes to how an endpoint is built.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestOptions {
    /// Trust the in-process relay's self-signed certificate.
    pub(crate) insecure_relay_tls: bool,
    /// Bind no IP transport, so everything goes through the relay.
    pub(crate) relay_only: bool,
    /// Never ask the router to forward the port, even listening on every
    /// interface, so a test never talks to the network's gateway.
    pub(crate) no_port_mapping: bool,
    /// Take every relayed connection as one its relay says comes from this
    /// endpoint, as a relay that lies would.
    pub(crate) forged_relay_claim: Option<EndpointId>,
    /// Runs with the sockets the endpoint asks for just before it binds
    /// them, as another program could between choosing a port and binding.
    pub(crate) before_bind: Option<BeforeBind>,
}

/// See [`TestOptions::before_bind`].
#[cfg(test)]
pub(crate) type BeforeBind = Arc<dyn Fn(&[SocketAddr]) + Send + Sync>;

impl Options {
    pub fn new(settings: Connections, secret_key: SecretKey) -> Self {
        Self {
            settings,
            secret_key,
            protocols: Vec::new(),
            step_deadline: STEP_DEADLINE,
            #[cfg(feature = "test-support")]
            test_roots: Vec::new(),
            #[cfg(test)]
            test: TestOptions::default(),
        }
    }

    /// Serves `protocol` on its ALPN.
    pub fn protocol(mut self, protocol: Arc<dyn Protocol>) -> Self {
        self.protocols.push(protocol);
        self
    }

    /// A shorter step deadline, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn step_deadline(mut self, deadline: Duration) -> Self {
        self.step_deadline = deadline;
        self
    }

    /// Trusts `certificate` (DER) for relays, beside the public roots, as a
    /// test's own relay needs.
    #[cfg(feature = "test-support")]
    pub fn trust_test_root(mut self, certificate: Vec<u8>) -> Self {
        self.test_roots.push(certificate);
        self
    }
}

/// The QUIC limits every connection starts with: those before its welcome,
/// with iroh's defaults otherwise.
///
/// The defaults kept here were confirmed by the maintainer, 2026-11-28: a
/// keep-alive every 5 s; a direct path silent for 15 s, or a
/// relay path for 30 s, is dropped while others carry on; a connection
/// silent for 30 s closes, which also bounds a dial.
fn before_welcome() -> QuicTransportConfig {
    QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(BEFORE_WELCOME_BIDI_STREAMS.into())
        .max_concurrent_uni_streams(BEFORE_WELCOME_UNI_STREAMS.into())
        .receive_window(BEFORE_WELCOME_WINDOW.into())
        // Nothing here uses datagrams, and flow control does not cover
        // them: off, so the window above bounds what a stranger can send.
        .datagram_receive_buffer_size(None)
        .build()
}

/// Sets a welcomed connection's QUIC limits to what its protocol declared,
/// raising the connection receive window to QUIC's default.
fn after_welcome(connection: &Connection, bidi: u32, uni: u32) {
    connection.set_max_concurrent_bi_streams(bidi.into());
    connection.set_max_concurrent_uni_streams(uni.into());
    // QUIC's default connection window: no limit beyond each stream's own.
    connection.set_receive_window(VarInt::MAX);
}

/// What the endpoint, its handshake hook and its connections share.
struct Shared {
    protocols: HashMap<Vec<u8>, Arc<dyn Protocol>>,
    sources: Arc<Mutex<Sources>>,
    pools: Arc<Mutex<Pools>>,
    handshakes: Arc<Semaphore>,
    paired_handshakes: Arc<Mutex<PairedHandshakes>>,
    /// Pool places the handshake hook took, by connection, until the
    /// connection's task claims them.
    sorted: Mutex<HashMap<usize, PoolPlace>>,
    /// Connections past their handshake, with the close this side gave
    /// each, so a close reaches every one.
    live: Mutex<HashMap<usize, (Connection, Applied)>>,
    /// Set once the endpoint closes, with why.
    closing: watch::Sender<Option<Close>>,
    /// Told once iroh has closed, so connections still running are ended.
    stop: Notify,
    /// Set once iroh's endpoint stops taking connections though nothing
    /// here closed it: see [`Endpoint::lost`].
    lost: watch::Sender<bool>,
    step_deadline: Duration,
    /// Whether relays are configured, so a phone's dial may also arrive
    /// relayed.
    relays: bool,
    /// Relayed handshakes under way, by the id their relay vouched for.
    unfinished: Mutex<HashMap<EndpointId, Vec<Unfinished>>>,
    /// Numbers connections in the order they arrive.
    arrivals: AtomicU64,
    /// Holds for the next handshakes to reach the hook, in turn, so a test
    /// can choose the order handshakes complete in.
    #[cfg(test)]
    held: Mutex<std::collections::VecDeque<Hold>>,
    /// Handshakes admitted and not yet done (completed, failed, ended or
    /// past their deadline), told as each one ends, after its places are
    /// freed: for a test to wait until nothing is left behind.
    #[cfg(test)]
    in_flight: watch::Sender<usize>,
    /// The arrival of each phone's latest completed handshake.
    #[cfg(test)]
    completed: Mutex<HashMap<EndpointId, u64>>,
    /// [`TestOptions::forged_relay_claim`].
    #[cfg(test)]
    forged_relay_claim: Option<EndpointId>,
}

/// One handshake counted in [`Shared::in_flight`] until it drops.
#[cfg(test)]
struct InFlight(Arc<Shared>);

#[cfg(test)]
impl InFlight {
    fn new(shared: &Arc<Shared>) -> Self {
        shared.in_flight.send_modify(|count| *count += 1);
        Self(shared.clone())
    }
}

#[cfg(test)]
impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.send_modify(|count| *count -= 1);
    }
}

/// One handshake held at the hook: `reached` is told once it gets there,
/// and it goes on once `release` is told.
#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct Hold {
    pub(crate) reached: Arc<Notify>,
    pub(crate) release: Arc<Notify>,
}

/// A relayed handshake under way, listed by the id its relay vouched for.
/// It holds its handshake place here, so ending it frees the place at
/// once.
struct Unfinished {
    arrived: u64,
    _place: HandshakePlace,
    /// Dropped to tell the connection's task to end its handshake.
    _end: oneshot::Sender<()>,
}

/// A relayed handshake's own listing, taken out when its task is done with
/// it.
struct Listed {
    shared: Arc<Shared>,
    id: EndpointId,
    arrived: u64,
}

impl Drop for Listed {
    fn drop(&mut self) {
        let removed = {
            let mut unfinished = self.shared.unfinished.lock();
            let Some(list) = unfinished.get_mut(&self.id) else {
                return;
            };
            let removed = list
                .iter()
                .position(|handshake| handshake.arrived == self.arrived)
                .map(|index| list.swap_remove(index));
            if list.is_empty() {
                unfinished.remove(&self.id);
            }
            removed
        };
        drop(removed);
    }
}

/// Whether the id a relay named for a connection, if it came through one,
/// is the id its handshake proved. The relay's word decides which
/// handshake places a connection may take before the handshake, so a relay
/// that named a paired phone for someone else's connection would let it
/// take that phone's places; its connection is refused once the handshake
/// shows the truth.
pub(crate) fn relay_claim_holds(claimed: Option<EndpointId>, proved: EndpointId) -> bool {
    claimed.is_none_or(|claimed| claimed == proved)
}

/// Ends `id`'s relayed handshakes admitted before `arrived`, whose
/// handshake has just completed with that TLS id, and frees their places
/// at once. A phone sends its first packet both directly and through the
/// relay; once one copy gets in, the phone drops the others, which would
/// otherwise hold their places until the step deadline. A phone has one
/// endpoint per identity, so nothing it still wants is ended.
///
/// Only copies admitted before the one that got in: a relayed copy
/// admitted after it can't be told from a newer dial of the same phone
/// (both copies of one dial share the QUIC connection's original
/// destination id, which iroh does not expose), so it is kept, and holds
/// its place until its own handshake ends: at the latest, the step
/// deadline. The direct copy is admitted only after its Retry, one round
/// trip after the dial began, so a relayed copy slower than that round
/// trip is admitted after it.
fn end_earlier_handshakes(shared: &Shared, id: EndpointId, arrived: u64) {
    let ended: Vec<Unfinished> = {
        let mut unfinished = shared.unfinished.lock();
        let Some(list) = unfinished.get_mut(&id) else {
            return;
        };
        let (ended, kept) = list
            .drain(..)
            .partition(|handshake| handshake.arrived < arrived);
        *list = kept;
        if list.is_empty() {
            unfinished.remove(&id);
        }
        ended
    };
    if !ended.is_empty() {
        debug!(peer = %id.fmt_short(), count = ended.len(), "ending a phone's earlier relayed handshakes");
    }
    drop(ended);
}

/// The close this side gave a connection, for its usage line.
type Applied = Arc<Mutex<Option<Close>>>;

/// Closes `connection` with `close`, noting it as this side's.
fn apply(connection: &Connection, applied: &Applied, close: &Close) {
    applied.lock().get_or_insert_with(|| close.clone());
    close.apply(connection);
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("protocols", &self.protocols.len())
            .finish_non_exhaustive()
    }
}

/// The hook iroh runs once a handshake has authenticated the peer: it sorts
/// the connection into the paired or the stranger pool, or refuses it when
/// that pool is full.
#[derive(Debug)]
struct Sorter(Arc<Shared>);

impl EndpointHooks for Sorter {
    fn after_handshake<'a>(
        &'a self,
        connection: &'a Connection,
    ) -> impl Future<Output = AfterHandshakeOutcome> + Send + 'a {
        let outcome = self.sort(connection);
        #[cfg(test)]
        let held = self.0.held.lock().pop_front();
        async move {
            #[cfg(test)]
            if let Some(hold) = held {
                hold.reached.notify_one();
                hold.release.notified().await;
            }
            outcome
        }
    }
}

impl Sorter {
    fn sort(&self, connection: &Connection) -> AfterHandshakeOutcome {
        // A connection this endpoint dialled is not waiting for a welcome.
        if connection.side() == Side::Client {
            return AfterHandshakeOutcome::Accept;
        }
        let refuse = |reason: &str| AfterHandshakeOutcome::Reject {
            error_code: CloseCode::RETRY.var_int(),
            reason: reason.as_bytes().to_vec(),
        };
        // A handshake that ends while the endpoint closes hears why, as its
        // phone would had it been welcomed: a restart redials at once.
        if let Some(close) = self.0.closing.borrow().clone() {
            return AfterHandshakeOutcome::Reject {
                error_code: close.code.var_int(),
                reason: close.reason.into_bytes(),
            };
        }
        let id = connection.remote_id();
        let Some(protocol) = self.0.protocols.get(connection.alpn()) else {
            return refuse("no such protocol");
        };
        let pool = if protocol.knows(&id) {
            Pool::Paired
        } else {
            Pool::Stranger
        };
        match PoolPlace::take(&self.0.pools, pool, id) {
            Some(place) => {
                self.0.sorted.lock().insert(connection.stable_id(), place);
                AfterHandshakeOutcome::Accept
            }
            None => {
                debug!(?pool, peer = %id.fmt_short(), "pool full; refusing a connection");
                refuse("busy")
            }
        }
    }
}

/// A handshake place: one of the shared [`HANDSHAKES`], or a paired
/// phone's own.
enum HandshakePlace {
    Shared(#[expect(dead_code, reason = "held for its drop")] OwnedSemaphorePermit),
    Paired(#[expect(dead_code, reason = "held for its drop")] PairedHandshake),
}

/// A connection whose handshake is under way, with the places it holds.
struct Admitting {
    accepting: iroh::endpoint::Accepting,
    /// Its handshake place; `None` for a relayed handshake, whose place its
    /// listing in `Shared::unfinished` holds.
    handshake: Option<HandshakePlace>,
    source: Option<SourcePlace>,
    /// When its step deadline ends.
    deadline: tokio::time::Instant,
    /// Its place in the order connections arrived.
    arrived: u64,
    /// For a relayed handshake: the id its relay vouched for, and what
    /// tells it to end because the phone got in on another.
    listed: Option<(EndpointId, oneshot::Receiver<()>)>,
}

/// What is known of a connection before its handshake, for the places it
/// may take.
enum Class {
    /// Straight from this source.
    Direct(Source),
    /// Through a relay, from this endpoint id, which the relay
    /// authenticated; `known` when a protocol knows it, as a paired phone's
    /// transport id.
    Relayed { id: EndpointId, known: bool },
}

/// Sorts a connection before its handshake, or `None` for a transport this
/// endpoint does not take.
fn classify(shared: &Shared, incoming: &Incoming) -> Option<Class> {
    match incoming.remote_addr() {
        IncomingAddr::Ip(address) => Some(Class::Direct(Source::of(address.ip()))),
        IncomingAddr::Relay { endpoint_id, .. } => {
            #[cfg(test)]
            let endpoint_id = shared.forged_relay_claim.unwrap_or(endpoint_id);
            Some(Class::Relayed {
                id: endpoint_id,
                known: shared
                    .protocols
                    .values()
                    .any(|protocol| protocol.knows(&endpoint_id)),
            })
        }
        _ => None,
    }
}

/// The places a connection holds until its welcome.
struct Places {
    _pool: PoolPlace,
    source: Option<SourcePlace>,
}

/// What a connection's task and its [`Unwelcomed`] share.
struct Waiting {
    connection: Connection,
    /// `Some` until the connection is welcomed or ends.
    places: Mutex<Option<Places>>,
    welcomed: Notify,
    /// Whether it was welcomed: the count of bytes read stops mattering.
    is_welcomed: AtomicBool,
    /// Bytes its protocol read from it before its welcome.
    read: AtomicUsize,
    /// Told once its protocol has heard a good hello: the hello deadline no
    /// longer applies, and the connection keeps its places and its limits
    /// until it is welcomed or refused.
    heard: Notify,
    label: Mutex<String>,
    applied: Applied,
    after_welcome_bidi: u32,
    after_welcome_uni: u32,
}

impl Waiting {
    /// Ends the wait with `close`, counting a failure against a direct
    /// source; nothing when the wait already ended.
    fn refuse(&self, close: &Close) {
        if let Some(places) = self.places.lock().take() {
            apply(&self.connection, &self.applied, close);
            drop(places);
        }
    }

    /// Counts `bytes` more read before the welcome: false, and the
    /// connection refused, once that passes [`BEFORE_WELCOME_WINDOW`].
    fn count_read(&self, bytes: usize) -> bool {
        if self.is_welcomed.load(Ordering::Acquire) {
            return true;
        }
        let read = self.read.fetch_add(bytes, Ordering::AcqRel) + bytes;
        if read > BEFORE_WELCOME_WINDOW as usize && !self.is_welcomed.load(Ordering::Acquire) {
            self.refuse(&Close::new(
                CloseCode::BAD_HELLO,
                "more than allowed before the welcome",
            ));
            return false;
        }
        true
    }
}

/// The stream a connection opened before its welcome, as its protocol
/// reads it: until the welcome, every byte read counts towards
/// [`BEFORE_WELCOME_WINDOW`], and the connection is refused past it. After
/// the welcome it reads freely.
pub struct Metered {
    inner: RecvStream,
    waiting: Arc<Waiting>,
}

impl fmt::Debug for Metered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Metered").finish_non_exhaustive()
    }
}

impl AsyncRead for Metered {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = polled {
            let read = buf.filled().len() - before;
            if read > 0 && !self.waiting.count_read(read) {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "more than allowed before the welcome",
                )));
            }
        }
        polled
    }
}

/// A connection that passed admission and waits for its protocol's
/// welcome. Dropped unwelcomed, it is refused with
/// [`CloseCode::BAD_HELLO`].
pub struct Unwelcomed {
    waiting: Arc<Waiting>,
    pool: Pool,
    path: watch::Receiver<Option<PathKind>>,
}

impl fmt::Debug for Unwelcomed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Unwelcomed")
            .field("peer", &self.remote_id().fmt_short().to_string())
            .field("pool", &self.pool)
            .finish_non_exhaustive()
    }
}

impl Unwelcomed {
    /// Resolves once the connection has closed, from either side.
    pub async fn closed(&self) {
        self.waiting.connection.closed().await;
    }

    /// Resolves once the connection has closed, with the code the peer
    /// closed it with, if the peer closed it with one; `None` for anything
    /// else, such as a transport that dropped or this side's own close.
    pub async fn closed_by_peer(&self) -> Option<CloseCode> {
        CloseCode::of(&self.waiting.connection.closed().await)
    }

    /// The close code the peer closed the connection with if it has already
    /// closed; `None` while it is still open or for any other end.
    pub fn close_code_by_peer(&self) -> Option<CloseCode> {
        self.waiting
            .connection
            .close_reason()
            .as_ref()
            .and_then(CloseCode::of)
    }

    /// The peer's endpoint id: its transport key, authenticated by the
    /// handshake.
    pub fn remote_id(&self) -> EndpointId {
        self.waiting.connection.remote_id()
    }

    /// The pool it waits in: whether its transport id was known.
    pub fn pool(&self) -> Pool {
        self.pool
    }

    /// The path it uses now.
    pub fn path(&self) -> Option<PathKind> {
        self.path.borrow().clone()
    }

    /// The one stream the peer may open before its welcome, with what it
    /// reads counted towards [`BEFORE_WELCOME_WINDOW`] until the welcome.
    ///
    /// Data a phone sent as 0-RTT reaches the protocol here like any other,
    /// and only now: the endpoint hands a connection to its protocol once
    /// the full handshake has completed, so these bytes come from the peer
    /// that completed it, and a replayed 0-RTT flight, which cannot complete
    /// one, never gets this far. iroh 1.5 offers no way to turn early data
    /// off on a server; `river-pilot/phone/1`'s hello signs the exporter of the
    /// completed handshake, which a 0-RTT sender cannot know.
    pub async fn accept_stream(&self) -> Result<(SendStream, Metered), Close> {
        let (send, recv) = self
            .waiting
            .connection
            .accept_bi()
            .await
            .map_err(|_| Close::new(CloseCode::BAD_HELLO, "no stream"))?;
        Ok((
            send,
            Metered {
                inner: recv,
                waiting: self.waiting.clone(),
            },
        ))
    }

    /// Welcomes it: its places go back with no failure counted, and its
    /// QUIC limits rise to the defaults. `label` names it in the log, such
    /// as its device id. Refused when the hello deadline, or the peer,
    /// ended it first.
    pub fn welcome(self, label: impl Into<String>) -> Result<Welcomed, Close> {
        let late = || Close::new(CloseCode::BAD_HELLO, "no hello in time");
        let Some(places) = self.waiting.places.lock().take() else {
            return Err(late());
        };
        if self.waiting.connection.close_reason().is_some() {
            // Gone before its welcome, with a hello that passed: not a
            // failure of its source.
            if let Some(source) = places.source {
                source.no_room();
            }
            return Err(Close::new(
                CloseCode::BAD_HELLO,
                "closed before its welcome",
            ));
        }
        self.waiting.is_welcomed.store(true, Ordering::Release);
        after_welcome(
            &self.waiting.connection,
            self.waiting.after_welcome_bidi,
            self.waiting.after_welcome_uni,
        );
        if let Some(source) = places.source {
            source.welcomed();
        }
        let label = label.into();
        info!(
            connection = self.waiting.connection.stable_id(),
            peer = %self.remote_id().fmt_short(),
            label = %label,
            path = ?self.path.borrow().as_ref().map(PathKind::is_direct).map(|direct| if direct { "direct" } else { "relay" }),
            "connection welcomed"
        );
        *self.waiting.label.lock() = label;
        self.waiting.welcomed.notify_one();
        Ok(Welcomed {
            connection: self.waiting.connection.clone(),
            path: self.path.clone(),
            applied: self.waiting.applied.clone(),
        })
    }

    /// Refuses it with `close`, counted as a failure of a direct source
    /// unless its hello was [`Unwelcomed::heard`].
    pub fn refuse(self, close: Close) {
        self.waiting.refuse(&close);
    }

    /// Says its hello arrived and passed, so the hello deadline stops: it
    /// waits, holding its places and its limits before welcome, for a
    /// decision with no timer of its own, such as Allow on the computer.
    /// From here, however it ends is no failure of its source.
    pub fn heard(&self) {
        if let Some(source) = self
            .waiting
            .places
            .lock()
            .as_mut()
            .and_then(|places| places.source.as_mut())
        {
            source.passed();
        }
        self.waiting.heard.notify_one();
    }

    /// `N` bytes of the connection's TLS exporter under `label`, with an
    /// empty context: the same on both ends of this connection, and on no
    /// other.
    pub fn keying_material<const N: usize>(&self, label: &[u8]) -> Result<[u8; N], Close> {
        keying_material(&self.waiting.connection, label)
            .map_err(|_| Close::new(CloseCode::BAD_HELLO, "no keying material"))
    }
}

impl Drop for Unwelcomed {
    fn drop(&mut self) {
        self.waiting.refuse(&Close::new(
            CloseCode::BAD_HELLO,
            "ended before its welcome",
        ));
    }
}

/// A welcomed connection.
#[derive(Debug, Clone)]
pub struct Welcomed {
    connection: Connection,
    path: watch::Receiver<Option<PathKind>>,
    applied: Applied,
}

impl Welcomed {
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn remote_id(&self) -> EndpointId {
        self.connection.remote_id()
    }

    /// The path it uses now.
    pub fn path(&self) -> Option<PathKind> {
        self.path.borrow().clone()
    }

    /// The path it uses, changing as iroh moves it, until it ends.
    pub fn path_changes(&self) -> watch::Receiver<Option<PathKind>> {
        self.path.clone()
    }

    pub fn close(&self, close: &Close) {
        apply(&self.connection, &self.applied, close);
    }
}

/// The endpoint ids bound in this process: one endpoint per identity, since
/// a second endpoint with the same key goes deaf behind the relay.
static BOUND: LazyLock<Mutex<HashSet<EndpointId>>> = LazyLock::new(Mutex::default);

/// This process's claim on an endpoint id, given back when dropped.
struct Identity(EndpointId);

impl Identity {
    fn claim(id: EndpointId) -> Result<Self> {
        if !BOUND.lock().insert(id) {
            bail!(
                "an endpoint with the id {} is already bound in this process",
                id.fmt_short()
            );
        }
        Ok(Self(id))
    }
}

impl Drop for Identity {
    fn drop(&mut self) {
        BOUND.lock().remove(&self.0);
    }
}

/// A cloneable handle for opening outbound connections from an [`Endpoint`].
///
/// Outbound connections are accepted past [`Sorter`] without entering the
/// inbound admission pools (`Side::Client`), and their receive window is
/// raised to QUIC's default. Drop every `Dialer` (and every [`Connection`] it
/// opened) before calling [`Endpoint::shut`] so UDP sockets close immediately.
#[derive(Clone, Debug)]
pub struct Dialer(iroh::Endpoint);

impl Dialer {
    /// Dials `addr` on `alpn` from this endpoint.
    pub async fn connect(&self, addr: impl Into<EndpointAddr>, alpn: &[u8]) -> Result<Connection> {
        let connection = self
            .0
            .connect(addr, alpn)
            .await
            .with_context(|| format!("connecting over {}", String::from_utf8_lossy(alpn)))?;
        connection.set_receive_window(VarInt::MAX);
        Ok(connection)
    }

    /// Ends iroh's endpoint under the [`Endpoint`] this dials from, as iroh
    /// does by itself when its sockets fail: for a test of what follows
    /// [`Endpoint::lost`].
    #[cfg(any(test, feature = "test-support"))]
    pub async fn end_underneath(&self) {
        self.0.close().await;
    }
}

/// The daemon's Iroh endpoint.
pub struct Endpoint {
    inner: iroh::Endpoint,
    shared: Arc<Shared>,
    /// The accept loop, until [`Endpoint::close`] has waited for it.
    accepting: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Its claim on its id, until it closes or drops.
    identity: Mutex<Option<Identity>>,
    /// Sockets the settings asked for that it could not bind.
    missing: Vec<SocketAddr>,
    /// Whether it was built to ask the router for a port mapping.
    #[cfg(feature = "test-support")]
    maps_router_port: bool,
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("id", &self.inner.id().fmt_short().to_string())
            .finish_non_exhaustive()
    }
}

impl Endpoint {
    /// Binds the endpoint and starts accepting connections for `options`'
    /// protocols. Fails when a listen address or the saved port cannot be
    /// bound; a saved port is never swapped for another.
    pub async fn bind(options: Options) -> Result<Self> {
        let Options {
            settings,
            secret_key,
            protocols,
            step_deadline,
            #[cfg(feature = "test-support")]
            test_roots,
            #[cfg(test)]
            test,
        } = options;
        settings
            .validate()
            .context("connections.toml cannot be honoured")?;
        let identity = Identity::claim(secret_key.public())?;
        let mut by_alpn = HashMap::new();
        for protocol in protocols {
            if by_alpn
                .insert(protocol.alpn().to_vec(), protocol.clone())
                .is_some()
            {
                bail!(
                    "two protocols share the ALPN {}",
                    String::from_utf8_lossy(protocol.alpn())
                );
            }
        }
        let alpns = by_alpn.keys().cloned().collect();
        let shared = Arc::new(Shared {
            protocols: by_alpn,
            sources: Arc::default(),
            pools: Arc::default(),
            handshakes: Arc::new(Semaphore::new(HANDSHAKES)),
            paired_handshakes: Arc::default(),
            sorted: Mutex::default(),
            live: Mutex::default(),
            closing: watch::Sender::new(None),
            stop: Notify::new(),
            lost: watch::Sender::new(false),
            step_deadline,
            relays: !matches!(settings.relays, Relays::None),
            unfinished: Mutex::default(),
            arrivals: AtomicU64::new(0),
            #[cfg(test)]
            held: Mutex::default(),
            #[cfg(test)]
            in_flight: watch::Sender::new(0),
            #[cfg(test)]
            completed: Mutex::default(),
            #[cfg(test)]
            forged_relay_claim: test.forged_relay_claim,
        });

        // The system's resolver only: lookups never quietly go to public
        // resolvers when it fails.
        let dns = DnsResolver::builder()
            .with_system_defaults()
            .with_fallback_mode(FallbackMode::Never)
            .build();
        // Router port mapping asks the router to forward the UDP port while
        // the endpoint runs, and only when it listens on every interface.
        // iroh renews a mapping at half its lifetime (hourly for UPnP, half
        // the router's grant for NAT-PMP and PCP), waits 0.5 to 1 s on a
        // probe, and remembers a router's support for 10 min (5 s when it
        // has none). Its other timers while the endpoint runs: lookup
        // republish every 5 min (record TTL 30 s), a net report every
        // 5 min, a relay ping every 15 s, 10 s to connect to a relay, 5 s
        // per hole-punch attempt, and a path upgrade every 60 s. None closes
        // a phone's connection by itself.
        //
        // Confirmed by the maintainer, 2026-11-28: library housekeeping; a
        // mapping not renewed expires at the router, a failed relay connect
        // is retried, a failed hole punch stays relayed.
        #[cfg(test)]
        let maps_router_port = settings.maps_router_port() && !test.no_port_mapping;
        #[cfg(not(test))]
        let maps_router_port = settings.maps_router_port();
        let portmapper = if maps_router_port {
            // iroh's default: mapping on.
            PortmapperConfig::default()
        } else {
            PortmapperConfig::Disabled
        };
        let mut builder = iroh::Endpoint::builder(presets::Minimal)
            .secret_key(secret_key)
            .alpns(alpns)
            .transport_config(before_welcome())
            .dns_resolver(dns)
            .proxy_from_env()
            .portmapper_config(portmapper)
            .hooks(Sorter(shared.clone()))
            .clear_ip_transports();
        // An explicit relay map, never iroh's default, which follows
        // `IROH_FORCE_STAGING_RELAYS`.
        builder = builder.relay_mode(match settings.relays.map() {
            Some(map) => RelayMode::Custom(map),
            None => RelayMode::Disabled,
        });
        let lookup = settings.lookup();
        if let Some(pkarr) = lookup.pkarr_url() {
            // The publisher's default filter publishes the home relay only,
            // never this machine's IP addresses.
            builder = builder
                .address_lookup(PkarrPublisher::builder(pkarr.clone()))
                .address_lookup(PkarrResolver::builder(pkarr));
            if lookup == Lookup::Public {
                builder = builder.address_lookup(DnsAddressLookup::builder(
                    N0_DNS_ENDPOINT_ORIGIN_PROD.to_owned(),
                ));
            }
        }
        #[cfg(test)]
        let bind_ip = !test.relay_only;
        #[cfg(not(test))]
        let bind_ip = true;
        let mut wanted = Vec::new();
        if bind_ip {
            // A first start (port 0) asks the system for a free port on
            // every socket as it binds it, so nothing can take a port
            // between its choice and its bind. Each socket may get a port of
            // its own; the daemon saves the first IPv4 one (`port`), and
            // later starts bind every socket at that.
            (builder, wanted) = bind_addresses(builder, &settings.listen, settings.port)?;
        }
        #[cfg(test)]
        if let Some(before_bind) = &test.before_bind {
            before_bind(&wanted);
        }
        #[cfg(test)]
        if test.insecure_relay_tls {
            builder = builder.ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify());
        }
        #[cfg(feature = "test-support")]
        if !test_roots.is_empty() {
            builder = builder.ca_tls_config(
                iroh::tls::CaTlsConfig::default().with_extra_roots(
                    test_roots
                        .into_iter()
                        .map(rustls_pki_types::CertificateDer::from),
                ),
            );
        }
        let inner = builder.bind().await.context("binding the Iroh endpoint")?;
        let bound = inner.bound_sockets();
        let missing = missing_sockets_with(&wanted, &bound, probe_ipv6_unavailable);
        for socket in &missing {
            warn!(%socket, "the endpoint could not listen here; its port may be taken");
        }
        let accepting = tokio::spawn(accept(inner.clone(), shared.clone()));
        Ok(Self {
            inner,
            shared,
            accepting: Mutex::new(Some(accepting)),
            identity: Mutex::new(Some(identity)),
            missing,
            #[cfg(feature = "test-support")]
            maps_router_port,
        })
    }

    /// Whether it was built to ask the router for a port mapping, for
    /// another crate's tests to see why its router hears nothing.
    #[cfg(feature = "test-support")]
    pub fn maps_router_port(&self) -> bool {
        self.maps_router_port
    }

    /// Sockets the settings asked for that the endpoint could not bind,
    /// such as every IPv6 interface when another program holds the port
    /// there: a port problem to report, never a reason to pick another.
    pub fn missing_sockets(&self) -> &[SocketAddr] {
        &self.missing
    }

    /// This endpoint's id: its public key, which phones pin.
    pub fn id(&self) -> EndpointId {
        self.inner.id()
    }

    /// Its id, home relay and direct addresses, as a peer would dial them.
    pub fn addr(&self) -> EndpointAddr {
        self.inner.addr()
    }

    /// The sockets it bound.
    pub fn bound_sockets(&self) -> Vec<SocketAddr> {
        self.inner.bound_sockets()
    }

    /// The UDP port it listens on: its first IPv4 socket's, else its first
    /// socket's. 0 when it bound none.
    pub fn port(&self) -> u16 {
        let sockets = self.bound_sockets();
        sockets
            .iter()
            .find(|socket| socket.is_ipv4())
            .or_else(|| sockets.first())
            .map_or(0, SocketAddr::port)
    }

    /// The connection to each home relay, as it changes: one entry per home
    /// relay, none while it uses no relay or has not picked one yet.
    pub fn relay_status(
        &self,
    ) -> impl iroh::Watcher<Value = Vec<iroh::endpoint::RelayStatus>> + use<> {
        self.inner.home_relay_status()
    }

    /// iroh's latest check of the network, as it changes: whether UDP works
    /// over IPv4 and IPv6, and the public addresses it observed. `None`
    /// until its first check has run. (iroh's own timer runs the checks;
    /// nothing here adds one.)
    pub fn net_report(
        &self,
    ) -> impl iroh::Watcher<Value = Option<iroh::unstable_net_report::NetReport>> + use<> {
        self.inner.net_report()
    }

    /// Resolves once the endpoint is connected to a home relay; never while
    /// it uses no relay.
    pub async fn online(&self) {
        self.inner.online().await;
    }

    /// Tells iroh the network changed, so it looks for paths again.
    pub async fn network_change(&self) {
        self.inner.network_change().await;
    }

    /// Resolves once iroh's endpoint has stopped taking connections though
    /// nothing closed it; never for an endpoint that [`Endpoint::close`]
    /// ends. iroh shuts its QUIC endpoint down for good once every
    /// transport fails to receive, which an endpoint with no relay does
    /// when its sockets do. On a change of the machine's network
    /// interfaces iroh closes each socket and binds it again, and that bind
    /// fails when the address is gone, or while anything else still holds
    /// the socket, as a child process does between its fork and its exec.
    /// The endpoint then keeps its id and may even hold its port again
    /// after a later change, but no connection reaches it: the caller
    /// starts another.
    pub async fn lost(&self) {
        let mut lost = self.shared.lost.subscribe();
        // The sender lives in `shared`, which this endpoint holds.
        let _ = lost.wait_for(|lost| *lost).await;
    }

    /// Whether [`Endpoint::lost`] has resolved.
    pub fn is_lost(&self) -> bool {
        *self.shared.lost.borrow()
    }

    /// Returns a cloneable handle for opening outbound connections from this
    /// endpoint. Drop every handle before [`Endpoint::shut`] so UDP sockets
    /// release immediately.
    pub fn dialer(&self) -> Dialer {
        Dialer(self.inner.clone())
    }

    /// Dials `addr` on `alpn` from this endpoint.
    pub async fn connect(&self, addr: impl Into<EndpointAddr>, alpn: &[u8]) -> Result<Connection> {
        self.dialer().connect(addr, alpn).await
    }

    /// Closes every connection with `close`, refuses new ones, waits for
    /// iroh to tell the peers, then ends every task the endpoint started.
    /// Its sockets close once the endpoint is dropped, which on a runtime
    /// thread can be a little later: [`Endpoint::shut`] returns only once
    /// they are, for a new endpoint on the same port.
    pub async fn close(&self, close: Close) {
        self.shared.closing.send_replace(Some(close.clone()));
        let live: Vec<(Connection, Applied)> = self.shared.live.lock().values().cloned().collect();
        for (connection, applied) in &live {
            apply(connection, applied, &close);
        }
        drop(live);
        self.inner.close().await;
        self.shared.stop.notify_one();
        let accepting = self.accepting.lock().take();
        if let Some(accepting) = accepting {
            let _ = accepting.await;
        }
        // The connections hold iroh's endpoint, which holds the hook that
        // holds this map: emptied, nothing keeps the sockets open.
        self.shared.live.lock().clear();
        self.shared.sorted.lock().clear();
        self.identity.lock().take();
    }

    /// Closes the endpoint as [`Endpoint::close`] does, then drops it, and
    /// returns once its sockets are closed: a new endpoint can bind the same
    /// port at once, as a restart does.
    ///
    /// Dropped on a tokio thread, netwatch closes a socket's descriptor on
    /// the blocking pool afterwards, so the port stays taken until that pool
    /// gets to it (milliseconds under load). Dropped on a thread with no
    /// runtime, it closes it in the drop. So the last handle on iroh's
    /// endpoint is dropped on a thread of its own, which says when it is
    /// done. That cannot hang: iroh's endpoint is closed and its tasks have
    /// ended, so what is left is freeing memory, locks no task holds any
    /// more, and each socket's `close`, none of which waits on the network or
    /// a runtime. If the system gives no thread, it drops here instead.
    ///
    /// The port is free only once nothing else holds a connection: a
    /// protocol that keeps a [`Welcomed`], a connection or a stream past its
    /// serve future keeps the port bound after `shut` returns, since a noq
    /// connection's sender holds the socket. Rarely, under load, a holder
    /// inside iroh, which it ends asynchronously, keeps it a moment longer.
    pub async fn shut(self, close: Close) {
        self.close(close).await;
        let inner = self.inner.clone();
        drop(self);
        let (dropped, done) = oneshot::channel::<()>();
        let _ = std::thread::Builder::new()
            .name("river-pilot-net-shut".into())
            .spawn(move || {
                drop(inner);
                let _ = dropped.send(());
            });
        let _ = done.await;
    }

    /// The endpoint's address as peers would dial it, as it changes: its
    /// home relay and its direct addresses.
    pub fn addr_changes(&self) -> impl iroh::Watcher<Value = EndpointAddr> + use<> {
        self.inner.watch_addr()
    }

    #[cfg(test)]
    pub(crate) fn sources(&self) -> Arc<Mutex<Sources>> {
        self.shared.sources.clone()
    }

    #[cfg(test)]
    pub(crate) fn pools(&self) -> Arc<Mutex<Pools>> {
        self.shared.pools.clone()
    }

    #[cfg(test)]
    pub(crate) fn handshakes(&self) -> Arc<Semaphore> {
        self.shared.handshakes.clone()
    }

    /// Marks the endpoint closing without closing it, for a test of what a
    /// handshake that ends meanwhile hears.
    #[cfg(test)]
    pub(crate) fn shared_closing(&self, close: Close) {
        self.shared.closing.send_replace(Some(close));
    }

    #[cfg(test)]
    pub(crate) fn paired_handshakes(&self) -> Arc<Mutex<PairedHandshakes>> {
        self.shared.paired_handshakes.clone()
    }

    /// Holds the next handshake to reach the hook there, until the hold's
    /// `release` is told.
    #[cfg(test)]
    pub(crate) fn hold_next_handshake(&self) -> Hold {
        let hold = Hold::default();
        self.shared.held.lock().push_back(hold.clone());
        hold
    }

    /// Relayed handshakes still under way.
    #[cfg(test)]
    pub(crate) fn unfinished_relayed(&self) -> usize {
        self.shared.unfinished.lock().values().map(Vec::len).sum()
    }

    /// The arrivals of `id`'s relayed handshakes still under way.
    #[cfg(test)]
    pub(crate) fn unfinished_arrivals(&self, id: &EndpointId) -> Vec<u64> {
        self.shared
            .unfinished
            .lock()
            .get(id)
            .map(|list| list.iter().map(|handshake| handshake.arrived).collect())
            .unwrap_or_default()
    }

    /// The arrival of `id`'s latest completed handshake.
    #[cfg(test)]
    pub(crate) fn completed_arrival(&self, id: &EndpointId) -> Option<u64> {
        self.shared.completed.lock().get(id).copied()
    }

    /// How many handshakes are admitted and not yet done, as it changes.
    #[cfg(test)]
    pub(crate) fn handshakes_in_flight(&self) -> watch::Receiver<usize> {
        self.shared.in_flight.subscribe()
    }

    /// The server configuration iroh accepts connections with, for a test
    /// of its retry-token lifetime.
    #[cfg(test)]
    pub(crate) fn server_config(&self) -> String {
        format!(
            "{:?}",
            self.inner.create_server_config_builder(Vec::new()).build()
        )
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.identity.lock().take();
        if let Some(accepting) = self.accepting.lock().take() {
            accepting.abort();
        }
        self.shared.live.lock().clear();
        self.shared.sorted.lock().clear();
    }
}

/// The sockets in `wanted` that `bound` lacks: an unspecified address
/// stands for any bound socket of its family on its port, and port 0 (a
/// first start's) for any port.
pub(crate) fn missing_sockets(wanted: &[SocketAddr], bound: &[SocketAddr]) -> Vec<SocketAddr> {
    wanted
        .iter()
        .filter(|want| {
            !bound.iter().any(|have| {
                (want.port() == 0 || have.port() == want.port())
                    && have.is_ipv4() == want.is_ipv4()
                    && (want.ip().is_unspecified() || have.ip() == want.ip())
            })
        })
        .copied()
        .collect()
}

/// Like [`missing_sockets`], omitting `[::]:port` when the host has no IPv6
/// support (`EAFNOSUPPORT` / `EADDRNOTAVAIL`) so IPv4-only machines do not
/// report a false port-taken warning.
pub(crate) fn missing_sockets_with(
    wanted: &[SocketAddr],
    bound: &[SocketAddr],
    ipv6_unavailable: impl FnOnce() -> bool,
) -> Vec<SocketAddr> {
    let mut missing = missing_sockets(wanted, bound);
    let wants_unspecified_v6 = missing
        .iter()
        .any(|socket| matches!(socket, SocketAddr::V6(v6) if v6.ip().is_unspecified()));
    if wants_unspecified_v6 && ipv6_unavailable() {
        debug!("IPv6 is unavailable on this host; listening on IPv4 only");
        missing.retain(|socket| !matches!(socket, SocketAddr::V6(v6) if v6.ip().is_unspecified()));
    }
    missing
}

/// Probes `[::]:0` to distinguish an IPv4-only host from one where the
/// requested IPv6 port is taken.
pub(crate) fn probe_ipv6_unavailable() -> bool {
    std::net::UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))
        .err()
        .is_some_and(|error| is_ipv6_unavailable(&error))
}

/// Whether a bind error on `[::]:0` means the host lacks IPv6
/// (`EAFNOSUPPORT` or `EADDRNOTAVAIL`), rather than a taken port.
pub(crate) fn is_ipv6_unavailable(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::AddrNotAvailable | io::ErrorKind::Unsupported
    ) {
        return true;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const EAFNOSUPPORT: i32 = 97;
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    const EAFNOSUPPORT: i32 = 47;
    #[cfg(target_os = "windows")]
    const EAFNOSUPPORT: i32 = 10047;
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "windows"
    ))]
    if error.raw_os_error() == Some(EAFNOSUPPORT) {
        return true;
    }
    false
}

/// `N` bytes of `connection`'s TLS exporter under `label`, with an empty
/// context, as both ends of the connection derive them.
pub fn keying_material<const N: usize>(
    connection: &Connection,
    label: &[u8],
) -> Result<[u8; N], iroh::endpoint::ExportKeyingMaterialError> {
    let mut bytes = [0u8; N];
    connection.export_keying_material(&mut bytes, label, b"")?;
    Ok(bytes)
}

/// Binds the listen addresses, all on `port`, and returns the sockets it
/// asked for.
fn bind_addresses(
    mut builder: iroh::endpoint::Builder,
    listen: &Listen,
    port: u16,
) -> Result<(iroh::endpoint::Builder, Vec<SocketAddr>)> {
    let mut wanted = Vec::new();
    match listen {
        Listen::All => {
            wanted.push(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)));
            wanted.push(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)));
            builder = builder
                .bind_addr_with_opts(
                    SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)),
                    BindOpts::default(),
                )
                .context("listening on every IPv4 interface")?
                // A machine without IPv6 still listens on IPv4.
                .bind_addr_with_opts(
                    SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)),
                    BindOpts::default().set_is_required(false),
                )
                .context("listening on every IPv6 interface")?;
        }
        Listen::Addresses(addresses) => {
            let (mut v4_default, mut v6_default) = (false, false);
            for address in addresses {
                // The first address of each family carries the new flows
                // this endpoint starts; replies leave by the socket their
                // flow arrived on.
                let first = if address.is_ipv4() {
                    !std::mem::replace(&mut v4_default, true)
                } else {
                    !std::mem::replace(&mut v6_default, true)
                };
                let opts = if first {
                    BindOpts::default()
                } else {
                    BindOpts::default()
                        .set_prefix_len(if address.is_ipv4() { 32 } else { 128 })
                        .set_is_default_route(false)
                };
                wanted.push(SocketAddr::from((*address, port)));
                builder = builder
                    .bind_addr_with_opts(SocketAddr::from((*address, port)), opts)
                    .with_context(|| format!("listening on {address}"))?;
            }
        }
    }
    Ok((builder, wanted))
}

/// Takes connections until the endpoint closes.
async fn accept(endpoint: iroh::Endpoint, shared: Arc<Shared>) {
    let mut closing = shared.closing.subscribe();
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = closing.wait_for(Option::is_some) => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else {
                    // Nothing here closed it, or the first arm would have
                    // run: iroh's endpoint ended by itself.
                    shared.lost.send_replace(true);
                    break;
                };
                if let Some(admitting) = admit(&shared, incoming) {
                    connections.spawn(serve(shared.clone(), admitting));
                }
            }
        }
    }
    // Closing: every connection was told why and ends by itself, or is
    // ended once iroh has closed.
    tokio::select! {
        () = async { while connections.join_next().await.is_some() {} } => {}
        () = shared.stop.notified() => {
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        }
    }
}

/// The admission steps before the handshake: a Retry to a direct source
/// not yet proven, then its per-source place, then a handshake place: a
/// paired phone's own over a relay, or a shared one. Every refusal is
/// immediate.
///
/// With relays configured, a direct connection that finds no place is
/// dropped unanswered rather than refused, and before any Retry: a phone
/// sends its first packet both directly and through the relay, and a
/// refusal ends its whole dial, while a Retry moves the dial onto the
/// direct path, where the phone then stays. Either way the relayed copy
/// could never use a paired phone's own places. With no relay there is no
/// other copy, and the refusal tells the phone at once.
fn admit(shared: &Shared, incoming: Incoming) -> Option<Admitting> {
    let turn_away = |incoming: Incoming| {
        if shared.relays {
            incoming.ignore();
        } else {
            incoming.refuse();
        }
    };
    let Some(class) = classify(shared, &incoming) else {
        incoming.refuse();
        return None;
    };
    let deadline = tokio::time::Instant::now() + shared.step_deadline;
    let relayed = match &class {
        Class::Relayed { id, .. } => Some(*id),
        Class::Direct(_) => None,
    };
    if let Class::Direct(source) = class
        && shared.relays
        && (!SourcePlace::room(&shared.sources, source)
            || shared.handshakes.available_permits() == 0)
    {
        debug!(
            ?source,
            "no room for a direct connection; dropping it unanswered"
        );
        incoming.ignore();
        return None;
    }
    if matches!(class, Class::Direct(_)) && !incoming.remote_addr_validated() {
        if let Err(error) = incoming.retry() {
            error.into_incoming().refuse();
        }
        return None;
    }
    let (source, paired) = match class {
        Class::Direct(source) => match SourcePlace::take(&shared.sources, source) {
            Some(place) => (Some(place), None),
            None => {
                debug!(
                    ?source,
                    "direct source over its limit; turning a connection away"
                );
                turn_away(incoming);
                return None;
            }
        },
        Class::Relayed { id, known } => (None, known.then_some(id)),
    };
    let handshake = match paired {
        Some(id) => match PairedHandshake::take(&shared.paired_handshakes, id) {
            Some(place) => HandshakePlace::Paired(place),
            None => {
                debug!(peer = %id.fmt_short(), "a paired id's handshakes are full; refusing a connection");
                incoming.refuse();
                return None;
            }
        },
        None => match shared.handshakes.clone().try_acquire_owned() {
            Ok(permit) => HandshakePlace::Shared(permit),
            Err(_) => {
                debug!("too many handshakes at once; turning a connection away");
                let direct = source.is_some();
                if let Some(source) = source {
                    source.no_room();
                }
                if direct {
                    turn_away(incoming);
                } else {
                    incoming.refuse();
                }
                return None;
            }
        },
    };
    match incoming.accept() {
        Ok(accepting) => {
            let arrived = shared.arrivals.fetch_add(1, Ordering::Relaxed);
            let (handshake, listed) = match relayed {
                Some(id) => {
                    let (end, ended) = oneshot::channel();
                    shared
                        .unfinished
                        .lock()
                        .entry(id)
                        .or_default()
                        .push(Unfinished {
                            arrived,
                            _place: handshake,
                            _end: end,
                        });
                    (None, Some((id, ended)))
                }
                None => (Some(handshake), None),
            };
            Some(Admitting {
                accepting,
                handshake,
                source,
                deadline,
                arrived,
                listed,
            })
        }
        Err(error) => {
            debug!(%error, "accepting a connection failed");
            None
        }
    }
}

/// One connection, from its handshake to its end.
async fn serve(shared: Arc<Shared>, admitting: Admitting) {
    // Counted from here, and dropped last on every early return: after the
    // handshake's places.
    #[cfg(test)]
    let in_flight = InFlight::new(&shared);
    let Admitting {
        accepting,
        handshake,
        source,
        deadline,
        arrived,
        listed,
    } = admitting;
    let claimed = listed.as_ref().map(|(id, _)| *id);
    let (listing, ended) = match listed {
        Some((id, ended)) => (
            Some(Listed {
                shared: shared.clone(),
                id,
                arrived,
            }),
            Some(ended),
        ),
        None => (None, None),
    };
    // `None` when the phone got in on another of its handshakes first.
    let accepting = async move {
        match ended {
            Some(ended) => tokio::select! {
                handshook = accepting => Some(handshook),
                _ = ended => None,
            },
            None => Some(accepting.await),
        }
    };
    let handshook = match tokio::time::timeout_at(deadline, accepting).await {
        Ok(handshook) => handshook,
        Err(_) => {
            // Dropping the handshake ends it and frees its place; dropping
            // `source` counts a failure.
            debug!("a handshake was not done in time");
            return;
        }
    };
    let Some(handshook) = handshook else {
        debug!("a relayed handshake ended: its phone got in on another");
        return;
    };
    drop(handshake);
    drop(listing);
    let connection = match handshook {
        Ok(connection) => connection,
        Err(ConnectingError::LocallyRejected { .. }) => {
            // The hook refused it for want of room in its pool.
            if let Some(source) = source {
                source.no_room();
            }
            return;
        }
        Err(error) => {
            // A failed handshake: dropping `source` counts it.
            debug!(error = %error, "a handshake failed");
            return;
        }
    };
    #[cfg(test)]
    drop(in_flight);
    let id = connection.stable_id();
    let Some(pool) = shared.sorted.lock().remove(&id) else {
        Close::new(CloseCode::RETRY, "not sorted").apply(&connection);
        return;
    };
    if !relay_claim_holds(claimed, connection.remote_id()) {
        debug!("a relay named another endpoint than the handshake proved; refusing it");
        Close::new(CloseCode::BAD_HELLO, "relay named another endpoint").apply(&connection);
        return;
    }
    #[cfg(test)]
    shared
        .completed
        .lock()
        .insert(connection.remote_id(), arrived);
    end_earlier_handshakes(&shared, connection.remote_id(), arrived);
    let Some(protocol) = shared.protocols.get(connection.alpn()).cloned() else {
        Close::new(CloseCode::RETRY, "no such protocol").apply(&connection);
        return;
    };
    let applied = Applied::default();
    shared
        .live
        .lock()
        .insert(id, (connection.clone(), applied.clone()));
    if let Some(close) = shared.closing.borrow().clone() {
        apply(&connection, &applied, &close);
    }

    // Subscribed before the first read of the path, so no change is missed.
    let events = connection.path_events();
    let (path, path_now) = watch::channel(paths::current(&connection));
    let following = paths::follow(events, connection.weak_handle(), path);

    let pool_kind = pool.pool();
    let waiting = Arc::new(Waiting {
        connection: connection.clone(),
        places: Mutex::new(Some(Places {
            _pool: pool,
            source,
        })),
        welcomed: Notify::new(),
        is_welcomed: AtomicBool::new(false),
        read: AtomicUsize::new(0),
        heard: Notify::new(),
        label: Mutex::new(String::new()),
        applied: applied.clone(),
        after_welcome_bidi: protocol.after_welcome_bidi_streams(),
        after_welcome_uni: protocol.after_welcome_uni_streams(),
    });
    let unwelcomed = Unwelcomed {
        waiting: waiting.clone(),
        pool: pool_kind,
        path: path_now,
    };
    let handling = async {
        let mut serving = protocol.serve(unwelcomed);
        tokio::select! {
            () = &mut serving => {}
            () = waiting.welcomed.notified() => serving.await,
            () = async {
                tokio::select! {
                    () = tokio::time::sleep_until(deadline) => {}
                    // Heard in time: no deadline from here.
                    () = waiting.heard.notified() => std::future::pending().await,
                }
            } => {
                waiting.refuse(&Close::new(CloseCode::BAD_HELLO, "no hello in time"));
                serving.await;
            }
        }
        // The protocol is done with it: if it kept the connection unwelcomed
        // somewhere, that holds no place and outlives no deadline.
        waiting.refuse(&Close::new(
            CloseCode::BAD_HELLO,
            "ended before its welcome",
        ));
        if connection.close_reason().is_none() {
            apply(
                &connection,
                &applied,
                &Close::new(CloseCode::new(0), "done"),
            );
        }
    };
    let ((), usage) = tokio::join!(handling, following);
    shared.live.lock().remove(&id);
    let applied = applied.lock().clone();
    log_usage(
        &connection,
        &waiting.label.lock(),
        pool_kind,
        applied.as_ref(),
        &usage,
    );
}

/// The one line each connection leaves when it ends: with the close this
/// side gave it, or else its peer's.
fn log_usage(
    connection: &Connection,
    label: &str,
    pool: Pool,
    applied: Option<&Close>,
    usage: &Usage,
) {
    let close = applied.map(|close| close.code.get()).or_else(|| {
        connection
            .close_reason()
            .as_ref()
            .and_then(CloseCode::of)
            .map(CloseCode::get)
    });
    let by = if applied.is_some() {
        "this side"
    } else {
        "peer"
    };
    let alpn = String::from_utf8_lossy(connection.alpn());
    if label.is_empty() {
        debug!(
            connection = connection.stable_id(),
            peer = %connection.remote_id().fmt_short(),
            alpn = %alpn,
            ?pool,
            close,
            closed_by = by,
            direct_paths = usage.direct_paths,
            relay_paths = usage.relay_paths,
            "connection ended before its welcome"
        );
    } else {
        info!(
            connection = connection.stable_id(),
            peer = %connection.remote_id().fmt_short(),
            alpn = %alpn,
            label = %label,
            close,
            closed_by = by,
            direct_paths = usage.direct_paths,
            relay_paths = usage.relay_paths,
            direct_sent = usage.direct_sent,
            direct_received = usage.direct_received,
            relay_sent = usage.relay_sent,
            relay_received = usage.relay_received,
            missed_path_events = usage.missed,
            "connection closed"
        );
    }
}
