//! The endpoint end to end: a daemon endpoint and test phones over
//! loopback, and through an in-process relay with every IP transport
//! cleared. Nothing here reaches a public relay or lookup service.

use std::{
    collections::HashSet,
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use iroh::{
    EndpointAddr, EndpointId, RelayConfig, RelayMap, RelayMode, RelayUrl, SecretKey, Watcher as _,
    endpoint::{Connection, ConnectionError, RecvStream, SendStream, presets},
    tls::CaTlsConfig,
};
use parking_lot::Mutex;
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
};

use crate::{
    admission::{
        HANDSHAKES, Pool, SOURCE_HANDSHAKES, STRANGERS, STRIKES, Source, UNWELCOMED_PER_ID,
    },
    close::{Close, CloseCode},
    endpoint::{
        BEFORE_WELCOME_WINDOW, Endpoint, LINK_ALPN, Metered, Options, Protocol,
        RETRY_TOKEN_LIFETIME, Unwelcomed, Welcomed, alpn_unserved,
    },
    frame::{read_frame, write_frame},
    paths::PathKind,
    settings::{Connections, Listen, Relays},
};

const ALPN: &[u8] = b"river-pilot/test/1";
const OTHER_ALPN: &[u8] = b"river-pilot/other/1";
const LIMIT: usize = 1 << 20;
const EXPORTER_LABEL: &[u8] = b"EXPORTER-river-pilot-test-v1";

/// Bounds a step that should finish, so a broken build fails rather than
/// hangs. Never used to wait for something to happen.
async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .expect("a step that should finish did not")
}

/// Whether `future` is still waiting after a short while: how a test shows
/// that QUIC holds something back. A slow machine can only make this pass
/// wrongly, never fail wrongly; every such check is paired with one that the
/// same thing goes through once allowed.
async fn still_waiting<F: Future>(future: F) -> bool {
    tokio::time::timeout(Duration::from_millis(500), future)
        .await
        .is_err()
}

#[derive(Clone, Copy)]
enum Mode {
    /// Read the hello: "hello" is welcomed and echoed, anything else
    /// refused with 4003.
    Hello,
    /// Read nothing; report the connection and wait for the test's decision.
    Hold,
    /// Read everything the stream brings before any welcome, and report
    /// how much it read.
    ReadAll,
    /// Welcome at once, then read nothing.
    WelcomeIdle,
    /// As `Hold`, but say at once that the hello was heard, as a pairing
    /// waiting for Allow does.
    HoldHeard,
}

enum Decision {
    /// Welcome it, then echo every frame on every stream.
    Echo,
    /// Take its stream, welcome it, then read the stream to its end.
    Drain,
    Refuse(Close),
}

enum Event {
    Held {
        peer: EndpointId,
        pool: Pool,
        decide: oneshot::Sender<Decision>,
        exporter: [u8; 32],
    },
    Welcomed {
        alpn: Vec<u8>,
        path: Option<PathKind>,
    },
    Drained(usize),
    ReadBeforeWelcome(usize),
}

struct TestProtocol {
    alpn: &'static [u8],
    mode: Mode,
    known: Mutex<HashSet<EndpointId>>,
    events: mpsc::UnboundedSender<Event>,
    stream_limits: Option<(u32, u32)>,
}

impl Protocol for TestProtocol {
    fn alpn(&self) -> &[u8] {
        self.alpn
    }

    fn knows(&self, id: &EndpointId) -> bool {
        self.known.lock().contains(id)
    }

    fn after_welcome_bidi_streams(&self) -> u32 {
        self.stream_limits
            .map_or(crate::endpoint::AFTER_WELCOME_BIDI_STREAMS, |(bidi, _)| {
                bidi
            })
    }

    fn after_welcome_uni_streams(&self) -> u32 {
        self.stream_limits
            .map_or(crate::endpoint::AFTER_WELCOME_UNI_STREAMS, |(_, uni)| uni)
    }

    fn serve(&self, connection: Unwelcomed) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        let events = self.events.clone();
        let alpn = self.alpn.to_vec();
        let mode = self.mode;
        Box::pin(async move {
            match mode {
                Mode::Hello => {
                    let Ok((send, mut recv)) = connection.accept_stream().await else {
                        return;
                    };
                    match read_frame(&mut recv, LIMIT).await {
                        Ok(Some(hello)) if hello == b"hello" => {
                            let path = connection.path();
                            let Ok(welcomed) = connection.welcome("test-device") else {
                                return;
                            };
                            let _ = events.send(Event::Welcomed { alpn, path });
                            echo_all(welcomed, Some((send, recv))).await;
                        }
                        _ => connection.refuse(Close::new(CloseCode::BAD_HELLO, "bad hello")),
                    }
                }
                Mode::ReadAll => {
                    let Ok((_send, mut recv)) = connection.accept_stream().await else {
                        return;
                    };
                    let mut total = 0;
                    let mut buffer = vec![0u8; 64 * 1024];
                    while let Ok(read @ 1..) =
                        tokio::io::AsyncReadExt::read(&mut recv, &mut buffer).await
                    {
                        total += read;
                    }
                    let _ = events.send(Event::ReadBeforeWelcome(total));
                }
                Mode::WelcomeIdle => {
                    let path = connection.path();
                    if let Ok(welcomed) = connection.welcome("idle-device") {
                        let _ = events.send(Event::Welcomed { alpn, path });
                        let _ = welcomed.connection().closed().await;
                    }
                }
                Mode::Hold | Mode::HoldHeard => {
                    if matches!(mode, Mode::HoldHeard) {
                        connection.heard();
                    }
                    let Ok(exporter) = connection.keying_material::<32>(EXPORTER_LABEL) else {
                        return;
                    };
                    let (decide, decision) = oneshot::channel();
                    let _ = events.send(Event::Held {
                        peer: connection.remote_id(),
                        pool: connection.pool(),
                        decide,
                        exporter,
                    });
                    let decision = tokio::select! {
                        decision = decision => decision.ok(),
                        () = connection.closed() => None,
                    };
                    match decision {
                        None => {}
                        Some(Decision::Echo) => {
                            let path = connection.path();
                            if let Ok(welcomed) = connection.welcome("held-device") {
                                let _ = events.send(Event::Welcomed { alpn, path });
                                echo_all(welcomed, None).await;
                            }
                        }
                        Some(Decision::Drain) => {
                            let Ok((_send, mut recv)) = connection.accept_stream().await else {
                                return;
                            };
                            if let Ok(welcomed) = connection.welcome("drained-device") {
                                let mut total = 0;
                                let mut buffer = vec![0u8; 64 * 1024];
                                while let Ok(read @ 1..) =
                                    tokio::io::AsyncReadExt::read(&mut recv, &mut buffer).await
                                {
                                    total += read;
                                }
                                let _ = events.send(Event::Drained(total));
                                // Kept open until the phone is done with it.
                                let _ = welcomed.connection().closed().await;
                            }
                        }
                        Some(Decision::Refuse(close)) => connection.refuse(close),
                    }
                }
            }
        })
    }
}

async fn echo<R: tokio::io::AsyncRead + Unpin>(mut send: SendStream, mut recv: R) {
    while let Ok(Some(frame)) = read_frame(&mut recv, LIMIT).await {
        if write_frame(&mut send, &frame).await.is_err() {
            return;
        }
    }
    let _ = send.finish();
}

async fn echo_all(welcomed: Welcomed, first: Option<(SendStream, Metered)>) {
    let mut streams = JoinSet::new();
    if let Some((send, recv)) = first {
        streams.spawn(echo(send, recv));
    }
    while let Ok((send, recv)) = welcomed.connection().accept_bi().await {
        streams.spawn(echo(send, recv));
    }
}

struct Daemon {
    endpoint: Endpoint,
    events: mpsc::UnboundedReceiver<Event>,
    protocol: Arc<TestProtocol>,
}

impl Daemon {
    fn direct(&self) -> EndpointAddr {
        EndpointAddr::new(self.endpoint.id()).with_ip_addr(SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            self.endpoint.port(),
        )))
    }

    async fn next(&mut self) -> Event {
        within(self.events.recv())
            .await
            .expect("the protocol is alive")
    }

    async fn held(&mut self) -> (EndpointId, Pool, oneshot::Sender<Decision>) {
        match self.next().await {
            Event::Held {
                peer, pool, decide, ..
            } => (peer, pool, decide),
            _ => panic!("expected a held connection"),
        }
    }

    async fn welcomed(&mut self) -> (Vec<u8>, Option<PathKind>) {
        match self.next().await {
            Event::Welcomed { alpn, path } => (alpn, path),
            _ => panic!("expected a welcome"),
        }
    }

    fn loopback() -> Source {
        Source::of(Ipv4Addr::LOCALHOST.into())
    }
}

fn protocol(
    alpn: &'static [u8],
    mode: Mode,
) -> (Arc<TestProtocol>, mpsc::UnboundedReceiver<Event>) {
    let (events, receiver) = mpsc::unbounded_channel();
    (
        Arc::new(TestProtocol {
            alpn,
            mode,
            known: Mutex::default(),
            events,
            stream_limits: None,
        }),
        receiver,
    )
}

fn loopback_settings(port: u16) -> Connections {
    Connections {
        phones: true,
        relays: Relays::None,
        lookup: None,
        listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
        port,
        port_mapping: None,
    }
}

async fn daemon_with(options: impl FnOnce(Options) -> Options, mode: Mode) -> Daemon {
    let (protocol, events) = protocol(ALPN, mode);
    let options = options(
        Options::new(loopback_settings(0), SecretKey::generate()).protocol(protocol.clone()),
    );
    Daemon {
        endpoint: within(Endpoint::bind(options))
            .await
            .expect("the endpoint binds"),
        events,
        protocol,
    }
}

async fn daemon(mode: Mode) -> Daemon {
    daemon_with(|options| options, mode).await
}

/// A daemon reachable only through `relay`.
async fn relayed_daemon(relay: &RelayUrl, mode: Mode) -> Daemon {
    let (protocol, events) = protocol(ALPN, mode);
    let settings = Connections {
        relays: Relays::Custom(vec![relay.clone()]),
        ..loopback_settings(0)
    };
    let mut options = Options::new(settings, SecretKey::generate()).protocol(protocol.clone());
    options.test.relay_only = true;
    options.test.insecure_relay_tls = true;
    let endpoint = within(Endpoint::bind(options))
        .await
        .expect("the endpoint binds");
    within(endpoint.online()).await;
    assert!(endpoint.bound_sockets().is_empty(), "no IP transport");
    Daemon {
        endpoint,
        events,
        protocol,
    }
}

/// A test phone on loopback.
async fn phone() -> iroh::Endpoint {
    iroh::Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("a loopback address")
        .bind()
        .await
        .expect("the phone binds")
}

/// A test phone that reaches anything only through the relay.
async fn relayed_phone(map: &RelayMap) -> iroh::Endpoint {
    iroh::Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Custom(map.clone()))
        .clear_ip_transports()
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .bind()
        .await
        .expect("the phone binds")
}

async fn hello(connection: &Connection) -> (SendStream, RecvStream) {
    let (mut send, recv) = within(connection.open_bi()).await.expect("a stream");
    write_frame(&mut send, b"hello")
        .await
        .expect("the hello is sent");
    (send, recv)
}

async fn round_trip(send: &mut SendStream, recv: &mut RecvStream, payload: &[u8]) {
    write_frame(send, payload).await.expect("a frame is sent");
    let echoed = within(read_frame(recv, LIMIT))
        .await
        .expect("a frame is read");
    assert_eq!(echoed.as_deref(), Some(payload));
}

fn close_code(error: &ConnectionError) -> Option<u16> {
    CloseCode::of(error).map(CloseCode::get)
}

/// The code a connection that was let through its handshake is closed with.
async fn closed_with(connection: &Connection) -> Option<u16> {
    close_code(&within(connection.closed()).await)
}

/// An in-process relay on loopback; it stops when the third value drops.
async fn relay() -> (RelayMap, RelayUrl, impl Sized) {
    iroh::test_utils::run_relay_server_with(false)
        .await
        .expect("the test relay starts")
}

/// A daemon reachable both on loopback and through `relay`, with the step
/// deadline `step`.
async fn direct_and_relayed_daemon_with(relay: &RelayUrl, mode: Mode, step: Duration) -> Daemon {
    let (protocol, events) = protocol(ALPN, mode);
    let settings = Connections {
        relays: Relays::Custom(vec![relay.clone()]),
        ..loopback_settings(0)
    };
    let mut options = Options::new(settings, SecretKey::generate())
        .protocol(protocol.clone())
        .step_deadline(step);
    options.test.insecure_relay_tls = true;
    let endpoint = within(Endpoint::bind(options))
        .await
        .expect("the endpoint binds");
    within(endpoint.online()).await;
    Daemon {
        endpoint,
        events,
        protocol,
    }
}

/// A paired phone that can reach the daemon both directly and through
/// the relay, from 127.0.0.1, as a phone with both paths dials.
async fn dual_path_phone(map: &RelayMap) -> iroh::Endpoint {
    iroh::Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Custom(map.clone()))
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("a loopback address")
        .bind()
        .await
        .expect("the phone binds")
}

/// Both of `daemon`'s addresses: the relay and loopback.
fn both_ways(daemon: &Daemon, url: RelayUrl) -> EndpointAddr {
    EndpointAddr::new(daemon.endpoint.id())
        .with_relay_url(url)
        .with_ip_addr(SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            daemon.endpoint.port(),
        )))
}

#[tokio::test]
async fn a_phone_is_welcomed_over_loopback_and_its_limits_rise() {
    let mut daemon = daemon(Mode::Hello).await;
    assert_ne!(daemon.endpoint.port(), 0, "a port was picked");
    let phone = phone().await;
    let connection = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    assert!(
        connection.max_datagram_size().is_none(),
        "the endpoint takes no datagrams"
    );
    let (mut send, mut recv) = hello(&connection).await;
    let (alpn, path) = daemon.welcomed().await;
    assert_eq!(alpn, ALPN);
    assert!(matches!(path, Some(PathKind::Direct(_))), "{path:?}");
    round_trip(&mut send, &mut recv, b"first").await;

    // Welcomed: more streams, of both kinds.
    let mut streams = Vec::new();
    for n in 0..3u8 {
        let (mut send, mut recv) = within(connection.open_bi()).await.expect("another stream");
        round_trip(&mut send, &mut recv, &[n; 100]).await;
        streams.push((send, recv));
    }
    within(connection.open_uni())
        .await
        .expect("a unidirectional stream");

    connection.close(0u32.into(), b"done");
    within(phone.close()).await;
    let sources = daemon.endpoint.sources();
    let source = Daemon::loopback();
    assert_eq!(
        sources.lock().waiting(source),
        0,
        "its source place went back"
    );
    assert_eq!(sources.lock().strikes(source), 0, "a welcome is no failure");
}

#[tokio::test]
async fn a_phone_is_welcomed_through_an_in_process_relay_with_no_ip_transport() {
    let (map, url, _server) = relay().await;
    let mut daemon = relayed_daemon(&url, Mode::Hello).await;
    let phone = relayed_phone(&map).await;
    let address = EndpointAddr::new(daemon.endpoint.id()).with_relay_url(url.clone());
    let connection = within(phone.connect(address, ALPN))
        .await
        .expect("it connects");
    let (mut send, mut recv) = hello(&connection).await;
    let (_, path) = daemon.welcomed().await;
    assert_eq!(path, Some(PathKind::Relay(url)));
    round_trip(&mut send, &mut recv, b"through the relay").await;
    let sources = daemon.endpoint.sources();
    let sources = sources.lock();
    assert_eq!(
        (sources.tracked(), sources.waiting_anywhere()),
        (0, 0),
        "a relayed connection is not counted against a source"
    );
}

#[tokio::test]
async fn a_relayed_connection_whose_relay_names_another_endpoint_is_refused() {
    let (map, url, _server) = relay().await;
    let (protocol, mut events) = protocol(ALPN, Mode::Hello);
    let settings = Connections {
        relays: Relays::Custom(vec![url.clone()]),
        ..loopback_settings(0)
    };
    let mut options = Options::new(settings, SecretKey::generate()).protocol(protocol);
    options.test.relay_only = true;
    options.test.insecure_relay_tls = true;
    // The relay says the connection comes from an endpoint other than the
    // one its handshake proves.
    options.test.forged_relay_claim = Some(SecretKey::generate().public());
    let endpoint = within(Endpoint::bind(options))
        .await
        .expect("the endpoint binds");
    within(endpoint.online()).await;
    let phone = relayed_phone(&map).await;
    let address = EndpointAddr::new(endpoint.id()).with_relay_url(url);
    let connection = within(phone.connect(address, ALPN))
        .await
        .expect("the handshake completes");
    // A hello the protocol would welcome, were the connection let through.
    if let Ok((mut send, _recv)) = connection.open_bi().await {
        let _ = write_frame(&mut send, b"hello").await;
    }
    assert_eq!(
        closed_with(&connection).await,
        Some(CloseCode::BAD_HELLO.get())
    );
    assert!(
        events.try_recv().is_err(),
        "the protocol never sees the connection"
    );
}

#[tokio::test]
async fn before_its_welcome_a_connection_gets_one_stream_and_one_mebibyte() {
    let mut daemon = daemon(Mode::Hold).await;
    let phone = phone().await;
    let connection = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    let (mut send, _recv) = within(connection.open_bi())
        .await
        .expect("the first stream");
    write_frame(&mut send, b"x").await.unwrap();
    let (_, pool, decide) = daemon.held().await;
    assert_eq!(pool, Pool::Stranger);

    assert!(
        still_waiting(connection.open_bi()).await,
        "a second bidirectional stream waits for the welcome"
    );
    assert!(
        still_waiting(connection.open_uni()).await,
        "no unidirectional stream before the welcome"
    );

    // Write until QUIC's flow control holds the rest back.
    let chunk = vec![0u8; 16 * 1024];
    let mut written = 1 + 1; // The frame header and its byte.
    let total = 2 * BEFORE_WELCOME_WINDOW as usize;
    while written < total {
        match tokio::time::timeout(Duration::from_millis(500), send.write(&chunk)).await {
            Ok(Ok(n)) => written += n,
            Ok(Err(error)) => panic!("writing failed: {error}"),
            Err(_) => break,
        }
    }
    assert!(
        written <= BEFORE_WELCOME_WINDOW as usize,
        "{written} bytes went out before the welcome"
    );
    assert!(
        written > BEFORE_WELCOME_WINDOW as usize / 2,
        "only {written} bytes"
    );

    decide
        .send(Decision::Drain)
        .ok()
        .expect("the protocol waits");
    while written < total {
        let n = within(send.write(&chunk))
            .await
            .expect("the rest flows after the welcome");
        written += n;
    }
    send.finish().unwrap();
    match daemon.next().await {
        Event::Drained(received) => assert_eq!(received, written),
        _ => panic!("expected the drained count"),
    }
    within(connection.open_bi())
        .await
        .expect("more streams after the welcome");
}

#[tokio::test]
async fn a_connection_not_welcomed_in_time_is_closed_with_4003_and_counted() {
    let mut daemon = daemon_with(
        |options| options.step_deadline(Duration::from_millis(300)),
        Mode::Hold,
    )
    .await;
    let phone = phone().await;
    let connection = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    let (_, _, decide) = daemon.held().await;
    assert_eq!(closed_with(&connection).await, Some(4003));
    let sources = daemon.endpoint.sources();
    assert_eq!(sources.lock().strikes(Daemon::loopback()), 1);
    assert_eq!(sources.lock().waiting(Daemon::loopback()), 0);
    assert_eq!(daemon.endpoint.pools().lock().counts(), (0, 0));
    // A welcome after the deadline is refused.
    let _ = decide.send(Decision::Echo);
}

#[tokio::test]
async fn a_connection_whose_hello_passed_costs_its_source_nothing_however_it_ends() {
    let mut daemon = daemon(Mode::HoldHeard).await;
    let phone = phone().await;
    // Refused after its hello passed, as a denied or leaked pairing is.
    let refused = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    let (_, _, decide) = daemon.held().await;
    let _ = decide.send(Decision::Refuse(Close::new(
        CloseCode::REFUSED_ON_COMPUTER,
        "denied",
    )));
    assert_eq!(closed_with(&refused).await, Some(4005));
    // Gone after its hello passed, as a phone that locked is.
    let dropped = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    let (_, _, _decide) = daemon.held().await;
    dropped.close(0u32.into(), b"locked");
    let sources = daemon.endpoint.sources();
    within(async {
        while sources.lock().waiting(Daemon::loopback()) > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(sources.lock().strikes(Daemon::loopback()), 0);
}

#[tokio::test]
async fn a_refused_connection_is_counted_against_its_source_and_gives_its_places_back() {
    let mut daemon = daemon(Mode::Hello).await;
    let phone = phone().await;
    let connection = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    let (mut send, _recv) = within(connection.open_bi()).await.unwrap();
    write_frame(&mut send, b"not a hello").await.unwrap();
    assert_eq!(closed_with(&connection).await, Some(4003));
    let sources = daemon.endpoint.sources();
    assert_eq!(sources.lock().strikes(Daemon::loopback()), 1);
    assert_eq!(sources.lock().waiting(Daemon::loopback()), 0);
    assert_eq!(daemon.endpoint.pools().lock().counts(), (0, 0));
    drop(daemon.events.try_recv());
}

#[tokio::test]
async fn a_full_handshake_cap_refuses_at_once_rather_than_queueing() {
    let mut daemon = daemon(Mode::Hello).await;
    let held = daemon
        .endpoint
        .handshakes()
        .try_acquire_many_owned(HANDSHAKES as u32)
        .expect("every handshake place");
    let phone = phone().await;
    assert!(
        within(phone.connect(daemon.direct(), ALPN)).await.is_err(),
        "refused while every place is taken"
    );
    let sources = daemon.endpoint.sources();
    assert_eq!(sources.lock().waiting(Daemon::loopback()), 0);
    assert_eq!(
        sources.lock().strikes(Daemon::loopback()),
        0,
        "no room is not the source's failure"
    );
    drop(held);
    let connection = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects now");
    let (mut send, mut recv) = hello(&connection).await;
    daemon.welcomed().await;
    round_trip(&mut send, &mut recv, b"in").await;
}

#[tokio::test]
async fn one_direct_source_holds_four_places_and_eight_failures_send_it_away() {
    let mut daemon = daemon(Mode::Hold).await;
    let mut phones = Vec::new();
    let mut connections = Vec::new();
    let mut decisions = Vec::new();
    for _ in 0..SOURCE_HANDSHAKES {
        let phone = phone().await;
        connections.push(
            within(phone.connect(daemon.direct(), ALPN))
                .await
                .expect("it connects"),
        );
        decisions.push(daemon.held().await.2);
        phones.push(phone);
    }
    let fifth = phone().await;
    assert!(
        within(fifth.connect(daemon.direct(), ALPN)).await.is_err(),
        "a fifth from one source is refused"
    );
    assert_eq!(
        daemon.endpoint.sources().lock().waiting(Daemon::loopback()),
        SOURCE_HANDSHAKES
    );

    // Refusing every held one counts four failures and frees the places.
    for decide in decisions {
        decide
            .send(Decision::Refuse(Close::new(CloseCode::BAD_HELLO, "no")))
            .ok()
            .expect("held");
    }
    for connection in &connections {
        assert_eq!(closed_with(connection).await, Some(4003));
    }
    let sources = daemon.endpoint.sources();
    assert_eq!(sources.lock().waiting(Daemon::loopback()), 0);
    assert_eq!(sources.lock().strikes(Daemon::loopback()), 4);

    // Four more failures, then the source is turned away with nothing held.
    for _ in SOURCE_HANDSHAKES as u32..STRIKES {
        let connection = within(fifth.connect(daemon.direct(), ALPN))
            .await
            .expect("it connects");
        let (_, _, decide) = daemon.held().await;
        decide
            .send(Decision::Refuse(Close::new(CloseCode::BAD_HELLO, "no")))
            .ok()
            .expect("held");
        assert_eq!(closed_with(&connection).await, Some(4003));
    }
    assert_eq!(sources.lock().strikes(Daemon::loopback()), STRIKES);
    assert!(
        within(fifth.connect(daemon.direct(), ALPN)).await.is_err(),
        "a source with eight failures is turned away"
    );
}

#[tokio::test]
async fn relayed_connections_skip_the_per_source_rule() {
    let (map, url, _server) = relay().await;
    let mut daemon = relayed_daemon(&url, Mode::Hold).await;
    let address = EndpointAddr::new(daemon.endpoint.id()).with_relay_url(url);
    let mut held = Vec::new();
    let mut connections = Vec::new();
    // More than one source may hold, and more failures than send one away.
    let count = SOURCE_HANDSHAKES.max(STRIKES as usize) + 1;
    for _ in 0..count {
        let phone = relayed_phone(&map).await;
        connections.push(
            within(phone.connect(address.clone(), ALPN))
                .await
                .expect("it connects"),
        );
        held.push((Some(daemon.held().await.2), phone));
    }
    // The phones stay up until each has heard its close.
    for (decide, _phone) in &mut held {
        if let Some(decide) = decide.take() {
            decide
                .send(Decision::Refuse(Close::new(CloseCode::BAD_HELLO, "no")))
                .ok()
                .expect("held");
        }
    }
    for connection in &connections {
        assert_eq!(closed_with(connection).await, Some(4003));
    }
    let sources = daemon.endpoint.sources();
    assert_eq!(
        sources.lock().tracked(),
        0,
        "no strikes for relayed failures"
    );
    assert_eq!(sources.lock().waiting_anywhere(), 0);
    let phone = relayed_phone(&map).await;
    let address = EndpointAddr::new(daemon.endpoint.id()).with_relay_url(address_relay(&daemon));
    let _still = within(phone.connect(address, ALPN))
        .await
        .expect("still admitted");
    daemon.held().await;
}

/// A TCP proxy to `relay`'s own address, as a relay URL, and its switch:
/// once switched on, it passes nothing more from the relay to its client
/// (holding the bytes back, not dropping them), while still passing what the
/// client sends.
async fn deafening_proxy(relay: &RelayUrl) -> (RelayUrl, tokio::sync::watch::Sender<bool>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let target = SocketAddr::from((
        Ipv4Addr::LOCALHOST,
        relay.port().expect("the test relay names its port"),
    ));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("the proxy binds");
    let port = listener.local_addr().expect("its address").port();
    let (deaf, deafened) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let Ok(server) = tokio::net::TcpStream::connect(target).await else {
                continue;
            };
            let (mut client_read, mut client_write) = client.into_split();
            let (mut server_read, mut server_write) = server.into_split();
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut client_read, &mut server_write).await;
            });
            let mut deafened = deafened.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 16 * 1024];
                loop {
                    let read = tokio::select! {
                        read = server_read.read(&mut buffer), if !*deafened.borrow() => read,
                        changed = deafened.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            continue;
                        }
                    };
                    match read {
                        Ok(0) | Err(_) => return,
                        Ok(read) => {
                            if client_write.write_all(&buffer[..read]).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    let url = format!("https://127.0.0.1:{port}")
        .parse()
        .expect("a relay URL");
    (url, deaf)
}

/// How long a test waits for every handshake to be done once the last can
/// only end at a daemon's [`SHORT_STEP`] deadline: well inside QUIC's own
/// 30 s handshake timeout, so only that deadline can meet it.
const DRAINED: Duration = Duration::from_secs(10);

/// A step deadline short enough for a test to wait out.
const SHORT_STEP: Duration = Duration::from_secs(2);

/// What a phone that dials both ways, again and again, leaves behind: after
/// each welcome, no copy of the dial admitted before the one that got in
/// holds a place, and each copy still under way holds one paired place and
/// nothing else. A relayed copy admitted after the winner (one slower than
/// the direct copy's Retry) is kept, as a newer dial would be, and every
/// handshake, such a copy and one its phone abandons, is done by the step
/// deadline, leaving no place held.
#[tokio::test]
async fn a_phone_dialling_both_ways_again_and_again_leaves_no_handshake_behind() {
    let (map, url, _server) = relay().await;
    let mut daemon = direct_and_relayed_daemon_with(&url, Mode::Hello, SHORT_STEP).await;
    let paired = dual_path_phone(&map).await;
    daemon.protocol.known.lock().insert(paired.id());
    let paired_places = daemon.endpoint.paired_handshakes();
    let shared_places = daemon.endpoint.handshakes();
    let mut connections = Vec::new();
    for dial in 0..5u8 {
        let connection = within(paired.connect(both_ways(&daemon, url.clone()), ALPN))
            .await
            .expect("it gets in every time");
        let (mut send, mut recv) = hello(&connection).await;
        daemon.welcomed().await;
        let winner = daemon
            .endpoint
            .completed_arrival(&paired.id())
            .expect("a handshake completed");
        let listed = daemon.endpoint.unfinished_arrivals(&paired.id());
        assert!(
            listed.iter().all(|arrived| *arrived > winner),
            "dial {dial}: a copy admitted before the one that got in (#{winner}) is still under way: {listed:?}"
        );
        assert_eq!(
            paired_places.lock().of(&paired.id()),
            listed.len(),
            "dial {dial}: each relayed copy still under way holds one paired place, and nothing else does"
        );
        assert_eq!(
            shared_places.available_permits(),
            HANDSHAKES,
            "dial {dial}: and no shared place"
        );
        round_trip(&mut send, &mut recv, &[dial; 8]).await;
        connections.push((connection, send, recv));
    }

    // A known phone that never hears the daemon's answer, as a late copy's
    // phone never does: its relay connection runs through a proxy that stops
    // passing the relay's bytes to it once it is online. Its dial reaches
    // the daemon and takes a paired place; nothing it sends can finish the
    // handshake, and only the step deadline frees the place.
    let (proxy, deaf) = deafening_proxy(&url).await;
    let gone = relayed_phone(&RelayConfig::new(proxy.clone(), None).into()).await;
    within(gone.online()).await;
    let gone_id = gone.id();
    daemon.protocol.known.lock().insert(gone_id);
    deaf.send_replace(true);
    let mut in_flight = daemon.endpoint.handshakes_in_flight();
    let address = EndpointAddr::new(daemon.endpoint.id()).with_relay_url(proxy);
    let dial = tokio::spawn({
        let gone = gone.clone();
        async move { gone.connect(address, ALPN).await }
    });
    within(in_flight.wait_for(|_| !daemon.endpoint.unfinished_arrivals(&gone_id).is_empty()))
        .await
        .expect("the endpoint is up");
    assert_eq!(
        paired_places.lock().of(&gone_id),
        1,
        "its dial holds a place"
    );
    assert_eq!(
        shared_places.available_permits(),
        HANDSHAKES,
        "and no shared place"
    );

    // Every handshake is done by the step deadline, and nothing is held.
    tokio::time::timeout(DRAINED, in_flight.wait_for(|count| *count == 0))
        .await
        .expect("every handshake is done by the step deadline")
        .expect("the endpoint is up");
    dial.abort();
    assert_eq!(paired_places.lock().of(&paired.id()), 0);
    assert_eq!(paired_places.lock().of(&gone_id), 0);
    assert_eq!(shared_places.available_permits(), HANDSHAKES);
    assert_eq!(daemon.endpoint.unfinished_relayed(), 0);
}

#[tokio::test]
async fn an_older_dial_completing_ends_only_the_relayed_handshakes_that_arrived_before_it() {
    let (map, url, _server) = relay().await;
    let mut daemon = relayed_daemon(&url, Mode::Hello).await;
    let phone = relayed_phone(&map).await;
    daemon.protocol.known.lock().insert(phone.id());
    let address = EndpointAddr::new(daemon.endpoint.id()).with_relay_url(url);
    let dial = |phone: &iroh::Endpoint| {
        let (phone, address) = (phone.clone(), address.clone());
        tokio::spawn(async move { phone.connect(address, ALPN).await })
    };
    // The older dial reaches its handshake's last step and is held there.
    let older_hold = daemon.endpoint.hold_next_handshake();
    let older = dial(&phone);
    within(older_hold.reached.notified()).await;
    // A newer dial of the same phone arrives, and is held too.
    let newer_hold = daemon.endpoint.hold_next_handshake();
    let newer = dial(&phone);
    within(newer_hold.reached.notified()).await;
    assert_eq!(daemon.endpoint.unfinished_relayed(), 2);

    // The older one completes: the newer one, which arrived after it, is
    // kept, and completes in turn.
    older_hold.release.notify_one();
    let older = within(older)
        .await
        .unwrap()
        .expect("the older dial gets in");
    let (_older_send, _older_recv) = hello(&older).await;
    daemon.welcomed().await;
    assert_eq!(
        daemon.endpoint.unfinished_relayed(),
        1,
        "the newer handshake is still under way"
    );
    newer_hold.release.notify_one();
    let newer = within(newer)
        .await
        .unwrap()
        .expect("the newer dial gets in");
    let (mut send, mut recv) = hello(&newer).await;
    daemon.welcomed().await;
    round_trip(&mut send, &mut recv, b"newer").await;
    assert_eq!(daemon.endpoint.unfinished_relayed(), 0);
    assert_eq!(
        daemon.endpoint.paired_handshakes().lock().of(&phone.id()),
        0
    );
}

#[test]
fn a_relay_that_names_another_endpoint_than_the_handshake_proved_is_not_believed() {
    let (phone, other) = (
        SecretKey::generate().public(),
        SecretKey::generate().public(),
    );
    assert!(
        crate::endpoint::relay_claim_holds(None, phone),
        "a direct connection"
    );
    assert!(crate::endpoint::relay_claim_holds(Some(phone), phone));
    assert!(!crate::endpoint::relay_claim_holds(Some(other), phone));
}

fn address_relay(daemon: &Daemon) -> RelayUrl {
    daemon
        .endpoint
        .addr()
        .relay_urls()
        .next()
        .cloned()
        .expect("the daemon has a home relay")
}

#[tokio::test]
async fn a_full_stranger_pool_does_not_keep_a_paired_phone_out() {
    let (map, url, _server) = relay().await;
    let mut daemon = relayed_daemon(&url, Mode::Hold).await;
    let address = EndpointAddr::new(daemon.endpoint.id()).with_relay_url(url);
    let mut strangers = Vec::new();
    for _ in 0..STRANGERS {
        let phone = relayed_phone(&map).await;
        let connection = within(phone.connect(address.clone(), ALPN))
            .await
            .expect("it connects");
        let (_, pool, decide) = daemon.held().await;
        assert_eq!(pool, Pool::Stranger);
        strangers.push((phone, connection, decide));
    }
    assert_eq!(daemon.endpoint.pools().lock().counts(), (0, STRANGERS));
    let one_more = relayed_phone(&map).await;
    match within(one_more.connect(address.clone(), ALPN)).await {
        Ok(connection) => assert_eq!(closed_with(&connection).await, Some(1011)),
        Err(error) => panic!("expected a 1011 close after the handshake, got {error}"),
    }

    let paired = relayed_phone(&map).await;
    daemon.protocol.known.lock().insert(paired.id());
    let connection = within(paired.connect(address, ALPN))
        .await
        .expect("it connects");
    let (peer, pool, decide) = daemon.held().await;
    assert_eq!((peer, pool), (paired.id(), Pool::Paired));
    decide.send(Decision::Echo).ok().expect("held");
    let (mut send, mut recv) = within(connection.open_bi()).await.unwrap();
    round_trip(&mut send, &mut recv, b"paired").await;
}

#[tokio::test]
async fn a_fifth_unwelcomed_connection_of_one_paired_id_is_refused() {
    let (map, url, _server) = relay().await;
    let mut daemon = relayed_daemon(&url, Mode::Hold).await;
    let address = EndpointAddr::new(daemon.endpoint.id()).with_relay_url(url);
    let phone = relayed_phone(&map).await;
    daemon.protocol.known.lock().insert(phone.id());
    let mut held = Vec::new();
    for _ in 0..UNWELCOMED_PER_ID {
        let connection = within(phone.connect(address.clone(), ALPN))
            .await
            .expect("it connects");
        let (_, pool, decide) = daemon.held().await;
        assert_eq!(pool, Pool::Paired);
        held.push((connection, decide));
    }
    match within(phone.connect(address.clone(), ALPN)).await {
        Ok(connection) => assert_eq!(closed_with(&connection).await, Some(1011)),
        Err(error) => panic!("expected a 1011 close after the handshake, got {error}"),
    }
    let stranger = relayed_phone(&map).await;
    let _connection = within(stranger.connect(address, ALPN))
        .await
        .expect("strangers are not affected");
    let (_, pool, _waits) = daemon.held().await;
    assert_eq!(pool, Pool::Stranger);
    // One welcomed gives its place back to the paired id.
    let (connection, decide) = held.pop().unwrap();
    decide.send(Decision::Echo).ok().expect("held");
    let (mut send, mut recv) = within(connection.open_bi()).await.unwrap();
    round_trip(&mut send, &mut recv, b"welcomed").await;
    assert_eq!(
        daemon.endpoint.pools().lock().counts(),
        (UNWELCOMED_PER_ID - 1, 1)
    );
}

#[tokio::test]
async fn each_alpn_reaches_its_protocol_and_no_other_is_taken() {
    let (first, mut first_events) = protocol(ALPN, Mode::Hello);
    let (second, mut second_events) = protocol(OTHER_ALPN, Mode::Hello);
    let options = Options::new(loopback_settings(0), SecretKey::generate())
        .protocol(first.clone())
        .protocol(second);
    let endpoint = within(Endpoint::bind(options)).await.unwrap();
    let address = EndpointAddr::new(endpoint.id())
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port())));
    let phone = phone().await;
    for (alpn, events) in [(ALPN, &mut first_events), (OTHER_ALPN, &mut second_events)] {
        let connection = within(phone.connect(address.clone(), alpn))
            .await
            .expect("it connects");
        let (mut send, mut recv) = hello(&connection).await;
        match within(events.recv()).await {
            Some(Event::Welcomed { alpn: seen, .. }) => assert_eq!(seen, alpn),
            _ => panic!("expected a welcome"),
        }
        round_trip(&mut send, &mut recv, alpn).await;
    }
    assert!(
        within(phone.connect(address, b"river-pilot/unknown/1"))
            .await
            .is_err(),
        "an ALPN no protocol serves fails the handshake"
    );

    let twice = Options::new(loopback_settings(0), SecretKey::generate())
        .protocol(first.clone())
        .protocol(first);
    assert!(
        within(Endpoint::bind(twice)).await.is_err(),
        "one protocol per ALPN"
    );
}

#[tokio::test]
async fn only_an_alpn_the_far_end_does_not_serve_is_named_unserved() {
    let mut server = daemon(Mode::Hold).await;
    let client = daemon(Mode::Hello).await;

    // The far end serves `ALPN` but not `LINK_ALPN`: its handshake says so,
    // through the context a dialer adds.
    let unserved = within(client.endpoint.connect(server.direct(), LINK_ALPN))
        .await
        .expect_err("an ALPN nothing serves fails the handshake");
    assert!(alpn_unserved(&unserved), "{unserved:#}");
    let phone = phone().await;
    let unserved = within(phone.connect(server.direct(), OTHER_ALPN))
        .await
        .map(|_| ())
        .map_err(anyhow::Error::from)
        .expect_err("an ALPN nothing serves fails the handshake");
    assert!(alpn_unserved(&unserved), "{unserved:#}");

    // A served ALPN whose protocol refuses the connection is not unserved.
    let refused = within(client.endpoint.connect(server.direct(), ALPN))
        .await
        .expect("a served ALPN connects");
    let (_, _, decide) = server.held().await;
    decide
        .send(Decision::Refuse(Close::new(
            CloseCode::REVOKED,
            "not allowed",
        )))
        .ok();
    let closed = anyhow::Error::from(within(refused.closed()).await);
    assert!(!alpn_unserved(&closed), "{closed:#}");

    // Nor is an endpoint that cannot be reached at all.
    let nowhere = EndpointAddr::new(SecretKey::generate().public());
    let unreachable = within(client.endpoint.connect(nowhere, LINK_ALPN))
        .await
        .expect_err("an endpoint with no address cannot be dialed");
    assert!(!alpn_unserved(&unreachable), "{unreachable:#}");
}

#[tokio::test]
async fn closing_the_endpoint_tells_every_connection_it_is_restarting() {
    let mut daemon = daemon(Mode::Hold).await;
    let phone = phone().await;
    let welcomed = within(phone.connect(daemon.direct(), ALPN)).await.unwrap();
    daemon
        .held()
        .await
        .2
        .send(Decision::Echo)
        .ok()
        .expect("held");
    daemon.welcomed().await;
    let waiting = within(phone.connect(daemon.direct(), ALPN)).await.unwrap();
    let _decide = daemon.held().await.2;
    within(daemon.endpoint.close(Close::restarting())).await;
    assert_eq!(closed_with(&welcomed).await, Some(4006));
    assert_eq!(closed_with(&waiting).await, Some(4006));
}

#[tokio::test]
async fn an_endpoint_iroh_ends_by_itself_is_lost_and_one_closed_here_is_not() {
    let ended = daemon(Mode::Hello).await;
    assert!(
        still_waiting(ended.endpoint.lost()).await,
        "an endpoint that takes connections is not lost"
    );
    assert!(!ended.endpoint.is_lost());
    ended.endpoint.dialer().end_underneath().await;
    within(ended.endpoint.lost()).await;
    assert!(ended.endpoint.is_lost());

    let closed = daemon(Mode::Hello).await;
    within(closed.endpoint.close(Close::restarting())).await;
    assert!(
        still_waiting(closed.endpoint.lost()).await,
        "closing an endpoint does not lose it"
    );
    assert!(!closed.endpoint.is_lost());
}

#[tokio::test]
async fn a_saved_port_is_kept_and_a_taken_one_is_an_error_not_a_new_port() {
    let first = within(Endpoint::bind(Options::new(
        loopback_settings(0),
        SecretKey::generate(),
    )))
    .await
    .unwrap();
    let picked = first.port();
    assert_ne!(picked, 0);
    assert_eq!(loopback_settings(0).port_to_save(picked), Some(picked));
    assert!(
        within(Endpoint::bind(Options::new(
            loopback_settings(picked),
            SecretKey::generate(),
        )))
        .await
        .is_err(),
        "a port another endpoint holds is an error"
    );

    // A port some other program holds is an error too, never swapped for
    // another; once it is free, the saved port is the one bound.
    let holder = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let saved = holder.local_addr().unwrap().port();
    let taken = within(Endpoint::bind(Options::new(
        loopback_settings(saved),
        SecretKey::generate(),
    )))
    .await;
    assert!(taken.is_err(), "the saved port is taken");
    drop(holder);
    let again = within(Endpoint::bind(Options::new(
        loopback_settings(saved),
        SecretKey::generate(),
    )))
    .await
    .expect("the saved port is free again");
    assert_eq!(again.port(), saved);
}

/// A shut endpoint's port is free the moment `shut` returns. The runtime
/// has one blocking thread, held busy meanwhile: a socket whose close went
/// to the blocking pool, as netwatch sends it from a runtime thread, would
/// still hold the port here.
#[test]
fn a_shut_endpoint_leaves_its_port_free_at_once() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let endpoint = within(Endpoint::bind(Options::new(
            loopback_settings(0),
            SecretKey::generate(),
        )))
        .await
        .unwrap();
        let port = endpoint.port();
        let (busy, held) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let blocking = tokio::task::spawn_blocking(move || {
            let _ = busy.send(());
            let _ = released.recv();
        });
        held.recv().unwrap();
        within(endpoint.shut(Close::restarting())).await;
        let free = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, port));
        release.send(()).unwrap();
        blocking.await.unwrap();
        assert!(
            free.is_ok(),
            "port {port} was still taken when shut returned: {free:?}"
        );
    });
}

/// Every event's target, message and fields, as text.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

thread_local! {
    /// Where this thread's events go while a test captures them.
    static CAPTURING: std::cell::RefCell<Option<Lines>> = const { std::cell::RefCell::new(None) };
}

/// The test binary's one global subscriber: it hands each event to the
/// capture of the thread it happened on, if that thread has one. A global
/// subscriber that wants every event keeps tracing from caching that
/// nobody wants a log site, which a subscriber set on one thread alone
/// cannot, while other tests run on other threads.
struct ToThread;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ToThread {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        CAPTURING.with(|capturing| {
            if let Some(lines) = &*capturing.borrow() {
                tracing_subscriber::Layer::<S>::on_event(lines, event, context);
            }
        });
    }
}

/// Captures every event on this thread until the guard drops.
fn capture() -> (Lines, impl Drop) {
    use tracing_subscriber::layer::SubscriberExt;
    static GLOBAL: std::sync::Once = std::sync::Once::new();
    GLOBAL.call_once(|| {
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(ToThread))
            .expect("the test binary's global subscriber");
    });
    let lines = Lines::default();
    CAPTURING.with(|capturing| *capturing.borrow_mut() = Some(lines.clone()));
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            CAPTURING.with(|capturing| capturing.borrow_mut().take());
        }
    }
    (lines, Stop)
}

struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Lines {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut fields = Fields(event.metadata().target().to_owned());
        event.record(&mut fields);
        self.0.lock().push(fields.0);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test(flavor = "current_thread")]
async fn each_connection_leaves_one_usage_line_and_no_log_holds_a_key() {
    // On one thread, so every event of the endpoint's tasks lands here.
    let (lines, _capturing) = capture();
    let secret = SecretKey::generate();
    let (protocol, mut events) = protocol(ALPN, Mode::Hello);
    let endpoint = within(Endpoint::bind(
        Options::new(loopback_settings(0), secret.clone()).protocol(protocol),
    ))
    .await
    .unwrap();
    let address = EndpointAddr::new(endpoint.id())
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port())));
    let phone = phone().await;
    let phone_secret = phone.secret_key().to_bytes();
    let connection = within(phone.connect(address.clone(), ALPN)).await.unwrap();
    let (mut send, mut recv) = hello(&connection).await;
    assert!(matches!(
        within(events.recv()).await,
        Some(Event::Welcomed { .. })
    ));
    round_trip(&mut send, &mut recv, &[9u8; 4096]).await;
    // A connection the daemon refuses, before its welcome.
    let refused = within(phone.connect(address.clone(), ALPN)).await.unwrap();
    let (mut bad, _bad_recv) = within(refused.open_bi()).await.unwrap();
    write_frame(&mut bad, b"not a hello").await.unwrap();
    assert_eq!(closed_with(&refused).await, Some(4003));
    // The welcomed one ends when the daemon closes for a restart.
    within(endpoint.close(Close::restarting())).await;
    assert_eq!(closed_with(&connection).await, Some(4006));
    within(phone.close()).await;

    let lines = lines.0.lock().clone();
    let usage: Vec<&String> = lines
        .iter()
        .filter(|line| line.starts_with("river_pilot_net::endpoint message=connection closed "))
        .collect();
    assert_eq!(usage.len(), 1, "{lines:#?}");
    let usage = usage[0];
    assert!(usage.contains("label=test-device"), "{usage}");
    assert!(usage.contains("direct_paths=1"), "{usage}");
    assert!(!usage.contains("direct_received=0"), "{usage}");
    assert!(usage.contains("relay_paths=0"), "{usage}");
    assert!(
        usage.contains("close=4006 "),
        "the daemon's own close: {usage}"
    );
    assert!(usage.contains("closed_by=\"this side\""), "{usage}");
    let refusal = lines
        .iter()
        .find(|line| {
            line.starts_with(
                "river_pilot_net::endpoint message=connection ended before its welcome ",
            )
        })
        .expect("the refused connection's line");
    assert!(refusal.contains("close=4003 "), "{refusal}");
    assert!(refusal.contains("closed_by=\"this side\""), "{refusal}");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("river_pilot_net::endpoint message=connection welcomed ")),
        "{lines:#?}"
    );
    for key in [secret.to_bytes(), phone_secret] {
        let forms = [hex(&key), format!("{key:?}"), format!("{:?}", key.to_vec())];
        for line in &lines {
            for form in &forms {
                assert!(!line.contains(form.as_str()), "a secret key in: {line}");
            }
        }
    }
    assert!(!format!("{endpoint:?}").contains(&hex(&secret.to_bytes())));
}

/// The QUIC long-header packet type of a datagram: 0 Initial, 1 0-RTT,
/// 2 Handshake, 3 Retry (RFC 9000, section 17.2); `None` for a short header.
fn long_header_type(datagram: &[u8]) -> Option<u8> {
    let first = *datagram.first()?;
    (first & 0x80 != 0).then_some((first >> 4) & 0x03)
}

#[tokio::test]
async fn a_direct_source_proves_its_address_before_it_holds_a_place() {
    let mut daemon = daemon(Mode::Hello).await;
    let daemon_address = SocketAddr::from((Ipv4Addr::LOCALHOST, daemon.endpoint.port()));
    // A UDP relay between the phone and the daemon, which notes the type of
    // the daemon's first datagram.
    let phone_side = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let daemon_side = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let proxy = phone_side.local_addr().unwrap();
    let (first_reply, first_type) = oneshot::channel();
    let forwarding = tokio::spawn(async move {
        let mut first_reply = Some(first_reply);
        let mut phone = None;
        let (mut up, mut down) = (vec![0u8; 65_536], vec![0u8; 65_536]);
        loop {
            tokio::select! {
                Ok((n, from)) = phone_side.recv_from(&mut up) => {
                    phone = Some(from);
                    let _ = daemon_side.send_to(&up[..n], daemon_address).await;
                }
                Ok((n, _)) = daemon_side.recv_from(&mut down) => {
                    if let Some(first) = first_reply.take() {
                        let _ = first.send(long_header_type(&down[..n]));
                    }
                    if let Some(phone) = phone {
                        let _ = phone_side.send_to(&down[..n], phone).await;
                    }
                }
            }
        }
    });
    let phone = phone().await;
    let address = EndpointAddr::new(daemon.endpoint.id()).with_ip_addr(proxy);
    let connection = within(phone.connect(address, ALPN))
        .await
        .expect("it connects through the relay");
    assert_eq!(
        within(first_type).await.unwrap(),
        Some(3),
        "the daemon answers an unproven source with a Retry"
    );
    let (mut send, mut recv) = hello(&connection).await;
    daemon.welcomed().await;
    round_trip(&mut send, &mut recv, b"proven").await;
    forwarding.abort();
}

#[tokio::test]
async fn a_protocol_that_reads_before_the_welcome_gets_at_most_one_mebibyte() {
    let mut daemon = daemon(Mode::ReadAll).await;
    let phone = phone().await;
    let connection = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    let (mut send, _recv) = within(connection.open_bi()).await.expect("a stream");
    // The window slides as the protocol reads: QUIC alone would let all of
    // this through.
    let writing = tokio::spawn(async move {
        let chunk = vec![0u8; 64 * 1024];
        for _ in 0..128 {
            if send.write_all(&chunk).await.is_err() {
                return;
            }
        }
    });
    assert_eq!(closed_with(&connection).await, Some(4003));
    match daemon.next().await {
        Event::ReadBeforeWelcome(read) => assert!(
            read <= BEFORE_WELCOME_WINDOW as usize,
            "the protocol read {read} bytes before any welcome"
        ),
        _ => panic!("expected the read count"),
    }
    assert_eq!(
        daemon.endpoint.sources().lock().strikes(Daemon::loopback()),
        1,
        "counted against its source"
    );
    writing.abort();
}

#[tokio::test]
async fn after_the_welcome_more_than_one_mebibyte_may_wait_unread() {
    let mut daemon = daemon(Mode::WelcomeIdle).await;
    let phone = phone().await;
    let connection = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    daemon.welcomed().await;
    // Two streams, each under QUIC's per-stream window, together past the
    // window before welcome: they go through only if the welcome raised it.
    let chunk = vec![0u8; 900 * 1024];
    for _ in 0..2 {
        let mut send = within(connection.open_uni())
            .await
            .expect("a stream after the welcome");
        within(send.write_all(&chunk))
            .await
            .expect("written although nobody reads");
    }
}

#[tokio::test]
async fn zero_rtt_data_reaches_the_protocol_only_once_the_handshake_is_done() {
    let mut daemon = daemon(Mode::Hello).await;
    let phone = phone().await;
    // A first connection leaves the phone a session ticket.
    let first = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    let (mut send, mut recv) = hello(&first).await;
    daemon.welcomed().await;
    round_trip(&mut send, &mut recv, b"first").await;
    first.close(0u32.into(), b"done");

    let connecting = within(phone.connect_with_opts(
        daemon.direct(),
        ALPN,
        iroh::endpoint::ConnectOptions::new(),
    ))
    .await
    .expect("a dial");
    let Ok(early) = connecting.into_0rtt() else {
        panic!("the phone kept no ticket to resume with")
    };
    let (mut send, mut recv) = within(early.open_bi()).await.expect("a 0-RTT stream");
    write_frame(&mut send, b"hello")
        .await
        .expect("the hello goes out early");
    let status = within(early.handshake_completed())
        .await
        .expect("the handshake ends");
    assert!(
        matches!(status, iroh::endpoint::ZeroRttStatus::Accepted(_)),
        "iroh 1.5's server takes 0-RTT data, with no switch to turn it off"
    );
    // The protocol saw the hello, and could only have: it is handed a
    // connection once its handshake has completed, from the peer that
    // completed it.
    daemon.welcomed().await;
    round_trip(&mut send, &mut recv, b"after").await;
}

#[tokio::test]
async fn one_key_binds_one_endpoint_at_a_time() {
    let key = SecretKey::generate();
    let first = within(Endpoint::bind(Options::new(
        loopback_settings(0),
        key.clone(),
    )))
    .await
    .expect("the first binds");
    let second = within(Endpoint::bind(Options::new(
        loopback_settings(0),
        key.clone(),
    )))
    .await;
    assert!(
        second.is_err(),
        "a second endpoint with the same key is refused"
    );
    within(first.close(Close::restarting())).await;
    let third = within(Endpoint::bind(Options::new(
        loopback_settings(0),
        key.clone(),
    )))
    .await
    .expect("closed, the key may bind again");
    drop(third);
    within(Endpoint::bind(Options::new(loopback_settings(0), key)))
        .await
        .expect("dropped, the key may bind again");
}

#[tokio::test]
async fn the_retry_token_lifetime_is_the_one_documented() {
    let daemon = daemon(Mode::Hello).await;
    let config = daemon.endpoint.server_config();
    assert!(
        config.contains(&format!("retry_token_lifetime: {RETRY_TOKEN_LIFETIME:?}")),
        "{config}"
    );
}

#[tokio::test]
async fn a_first_start_binds_every_interface_and_saves_the_ipv4_port() {
    let settings = Connections {
        listen: Listen::All,
        ..loopback_settings(0)
    };
    let mut options = Options::new(settings, SecretKey::generate());
    options.test.no_port_mapping = true;
    let endpoint = within(Endpoint::bind(options)).await.unwrap();
    let port = endpoint.port();
    assert_ne!(port, 0);
    let ipv4 = endpoint.bound_sockets();
    let ipv4 = ipv4.iter().find(|socket| socket.is_ipv4()).unwrap();
    assert_eq!(ipv4.port(), port, "the port saved is the IPv4 socket's");
    let has_ipv6 = endpoint.bound_sockets().iter().any(SocketAddr::is_ipv6);
    assert_eq!(
        endpoint.missing_sockets().is_empty(),
        has_ipv6 || crate::endpoint::probe_ipv6_unavailable(),
        "a missing IPv6 socket on a dual-stack host is reported: {:?}",
        endpoint.missing_sockets()
    );
}

#[test]
fn an_ipv4_only_host_does_not_report_unspecified_ipv6_as_missing() {
    use crate::endpoint::{is_ipv6_unavailable, missing_sockets_with};
    let any4: SocketAddr = "0.0.0.0:4433".parse().unwrap();
    let any6: SocketAddr = "[::]:4433".parse().unwrap();
    let loopback6: SocketAddr = "[::1]:4433".parse().unwrap();
    let bound = ["0.0.0.0:4433".parse().unwrap()];
    assert!(
        missing_sockets_with(&[any4, any6], &bound, || true).is_empty(),
        "unavailable IPv6 omits [::]:port"
    );
    assert_eq!(
        missing_sockets_with(&[any4, any6], &bound, || false),
        vec![any6],
        "available IPv6 still reports a taken [::]:port"
    );
    assert_eq!(
        missing_sockets_with(&[any4, loopback6], &bound, || true),
        vec![loopback6],
        "an explicitly requested concrete IPv6 address stays missing"
    );
    assert!(is_ipv6_unavailable(&std::io::Error::from(
        std::io::ErrorKind::AddrNotAvailable
    )));
    #[cfg(any(target_os = "linux", target_os = "android"))]
    assert!(is_ipv6_unavailable(&std::io::Error::from_raw_os_error(97)));
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    assert!(is_ipv6_unavailable(&std::io::Error::from_raw_os_error(47)));
    assert!(!is_ipv6_unavailable(&std::io::Error::from(
        std::io::ErrorKind::AddrInUse
    )));
    assert!(!is_ipv6_unavailable(&std::io::Error::from(
        std::io::ErrorKind::PermissionDenied
    )));
}

#[tokio::test]
async fn a_protocol_that_declares_one_stream_keeps_a_welcomed_peer_to_one_stream() {
    let (events, mut receiver) = mpsc::unbounded_channel();
    let proto = Arc::new(TestProtocol {
        alpn: ALPN,
        mode: Mode::Hello,
        known: Mutex::default(),
        events,
        stream_limits: Some((1, 0)),
    });
    let endpoint = within(Endpoint::bind(
        Options::new(loopback_settings(0), SecretKey::generate()).protocol(proto),
    ))
    .await
    .unwrap();
    let address = EndpointAddr::new(endpoint.id())
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port())));
    let phone = phone().await;
    let connection = within(phone.connect(address, ALPN)).await.unwrap();
    let (mut send, mut recv) = hello(&connection).await;
    match within(receiver.recv()).await.unwrap() {
        Event::Welcomed { .. } => {}
        _ => panic!("expected Welcomed"),
    }
    round_trip(&mut send, &mut recv, b"still works on stream 0").await;
    assert!(
        still_waiting(connection.open_bi()).await,
        "a second bidirectional stream is blocked for a 1/0 protocol"
    );
    assert!(
        still_waiting(connection.open_uni()).await,
        "a unidirectional stream is blocked for a 1/0 protocol"
    );
    within(endpoint.shut(Close::restarting())).await;
}

#[test]
fn a_socket_asked_for_and_not_bound_is_missing() {
    use crate::endpoint::missing_sockets;
    let any4: SocketAddr = "0.0.0.0:4433".parse().unwrap();
    let any6: SocketAddr = "[::]:4433".parse().unwrap();
    let tailnet: SocketAddr = "100.101.102.103:4433".parse().unwrap();
    let bound = ["0.0.0.0:4433".parse().unwrap()];
    assert_eq!(missing_sockets(&[any4, any6], &bound), vec![any6]);
    let both = [
        "0.0.0.0:4433".parse().unwrap(),
        "[::]:4433".parse().unwrap(),
    ];
    assert!(missing_sockets(&[any4, any6], &both).is_empty());
    assert_eq!(missing_sockets(&[tailnet], &bound), vec![tailnet]);
    let other_port = ["[::]:4434".parse().unwrap()];
    assert_eq!(missing_sockets(&[any6], &other_port), vec![any6]);
    // A first start asks for any port.
    let first4: SocketAddr = "0.0.0.0:0".parse().unwrap();
    let first6: SocketAddr = "[::]:0".parse().unwrap();
    assert!(missing_sockets(&[first4, first6], &both).is_empty());
    assert_eq!(missing_sockets(&[first4, first6], &bound), vec![first6]);
}

/// Another program binding the port in the moment between a first start's
/// choice of port and its bind: the endpoint asks for a free port as it
/// binds, so there is no such moment and the start always binds.
#[tokio::test]
async fn nothing_can_take_a_first_starts_port_before_it_binds() {
    let taken = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut options = Options::new(loopback_settings(0), SecretKey::generate());
    options.test.before_bind = Some(Arc::new({
        let (taken, asked) = (taken.clone(), asked.clone());
        move |wanted: &[SocketAddr]| {
            asked.lock().extend_from_slice(wanted);
            for socket in wanted.iter().filter(|socket| socket.port() != 0) {
                if let Ok(held) = std::net::UdpSocket::bind(socket) {
                    taken.lock().push(held);
                }
            }
        }
    }));
    let endpoint = within(Endpoint::bind(options))
        .await
        .expect("a first start binds");
    assert!(!asked.lock().is_empty(), "the moment before the bind ran");
    assert!(
        taken.lock().is_empty(),
        "no port was chosen before the bind"
    );
    assert_ne!(endpoint.port(), 0);
    assert!(endpoint.missing_sockets().is_empty());
}

#[test]
fn only_three_codes_carry_reason_tokens() {
    use crate::close::token;
    for (code, tokens) in [
        (CloseCode::NOT_PAIRED, &[token::REVOKED, token::RESET][..]),
        (
            CloseCode::CODE_REFUSED,
            &[token::EXPIRED, token::USED, token::UNKNOWN][..],
        ),
        (
            CloseCode::REFUSED_ON_COMPUTER,
            &[token::DENIED, token::LEAKED][..],
        ),
    ] {
        assert!(code.carries_token());
        assert_eq!(token::of(code), tokens);
        for reason in tokens {
            assert_eq!(Close::new(code, *reason).token(), Some(*reason));
        }
        assert_eq!(Close::new(code, "something else").token(), None);
    }
    for code in [
        CloseCode::BAD_HELLO,
        CloseCode::PHONES_OFF,
        CloseCode::RESTARTING,
        CloseCode::REVOKED,
        CloseCode::NOT_LINKED,
        CloseCode::RETRY,
        CloseCode::RESYNC,
    ] {
        assert!(!code.carries_token());
        assert_eq!(Close::new(code, "denied").token(), None, "free text only");
    }
}

#[tokio::test]
async fn two_endpoints_connect_over_ssh_alpn_while_phone_alpn_is_also_registered() {
    const PHONE_ALPN: &[u8] = b"river-pilot/phone/1";
    const SSH_ALPN: &[u8] = b"river-pilot/ssh/1";

    let (phone_proto, mut phone_events) = protocol(PHONE_ALPN, Mode::Hello);
    let (ssh_proto, mut ssh_events) = protocol(SSH_ALPN, Mode::Hold);

    let server = within(Endpoint::bind(
        Options::new(loopback_settings(0), SecretKey::generate())
            .protocol(phone_proto)
            .protocol(ssh_proto.clone()),
    ))
    .await
    .expect("server binds both ALPNs");
    let server_addr = EndpointAddr::new(server.id())
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, server.port())));

    // Client endpoint with ZERO registered inbound protocols (outbound-only dialing!).
    let client = within(Endpoint::bind(Options::new(
        loopback_settings(0),
        SecretKey::generate(),
    )))
    .await
    .expect("outbound-only endpoint binds with empty protocol list");
    ssh_proto.known.lock().insert(client.id());

    // Outbound connect over river-pilot/ssh/1 from a river_pilot_net::Endpoint.
    let ssh_conn = within(client.connect(server_addr.clone(), SSH_ALPN))
        .await
        .expect("client connects over river-pilot/ssh/1");
    match within(ssh_events.recv()).await {
        Some(Event::Held {
            peer, pool, decide, ..
        }) => {
            assert_eq!(peer, client.id());
            assert_eq!(pool, Pool::Paired);
            decide.send(Decision::Echo).ok().expect("echo decision");
        }
        _ => panic!("expected held river-pilot/ssh/1 connection"),
    }
    match within(ssh_events.recv()).await {
        Some(Event::Welcomed { alpn, .. }) => assert_eq!(alpn, SSH_ALPN),
        _ => panic!("expected welcomed river-pilot/ssh/1 connection"),
    }

    // Multiple concurrent bidi streams on the single river-pilot/ssh/1 connection.
    let mut open_streams = Vec::new();
    for i in 0..4u8 {
        let (mut send, mut recv) = within(ssh_conn.open_bi()).await.expect("open ssh bidi");
        round_trip(&mut send, &mut recv, &[b'A' + i; 256]).await;
        open_streams.push((send, recv));
    }

    // river-pilot/phone/1 still works simultaneously on the same server endpoint.
    let phone_conn = within(client.connect(server_addr, PHONE_ALPN))
        .await
        .expect("client connects over river-pilot/phone/1");
    let (mut p_send, mut p_recv) = hello(&phone_conn).await;
    match within(phone_events.recv()).await {
        Some(Event::Welcomed { alpn, .. }) => assert_eq!(alpn, PHONE_ALPN),
        _ => panic!("expected welcomed river-pilot/phone/1 connection"),
    }
    round_trip(&mut p_send, &mut p_recv, b"phone-still-works").await;

    // Inbound dial to the zero-protocol client endpoint is refused cleanly.
    let client_addr = EndpointAddr::new(client.id())
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, client.port())));
    assert!(
        within(server.connect(client_addr, SSH_ALPN)).await.is_err(),
        "outbound-only endpoint with zero protocols must refuse inbound dials"
    );

    drop(open_streams);
    ssh_conn.close(0u32.into(), b"done");
    phone_conn.close(0u32.into(), b"done");
    within(client.shut(Close::restarting())).await;
    within(server.shut(Close::restarting())).await;
}

#[tokio::test]
async fn a_fifth_handshake_at_once_from_one_paired_id_is_refused() {
    use crate::admission::{PAIRED_HANDSHAKES, PairedHandshake};
    let (map, url, _server) = relay().await;
    let mut daemon = relayed_daemon(&url, Mode::Hello).await;
    let address = EndpointAddr::new(daemon.endpoint.id()).with_relay_url(url);
    let paired = relayed_phone(&map).await;
    daemon.protocol.known.lock().insert(paired.id());
    let places = daemon.endpoint.paired_handshakes();
    let held: Vec<_> = (0..PAIRED_HANDSHAKES)
        .map(|_| PairedHandshake::take(&places, paired.id()).expect("a place"))
        .collect();
    assert!(
        within(paired.connect(address.clone(), ALPN)).await.is_err(),
        "a fifth handshake from one paired id is refused"
    );
    drop(held);
    let connection = within(paired.connect(address, ALPN))
        .await
        .expect("it connects now");
    let (mut send, mut recv) = hello(&connection).await;
    daemon.welcomed().await;
    round_trip(&mut send, &mut recv, b"in").await;
    assert_eq!(
        places.lock().of(&paired.id()),
        0,
        "its handshake place went back"
    );
}

/// Handshakes that stall, from four loopback addresses: Linux answers on all
/// of 127.0.0.0/8 by itself, other systems only on 127.0.0.1.
#[cfg(target_os = "linux")]
mod stalled_handshakes {
    use super::*;

    /// A daemon reachable both on loopback and through `relay`. Its step
    /// deadline is longer than any test waits, so no stalled handshake
    /// gives its place back while a test runs.
    async fn direct_and_relayed_daemon(relay: &RelayUrl, mode: Mode) -> Daemon {
        direct_and_relayed_daemon_with(relay, mode, Duration::from_secs(120)).await
    }

    /// A client whose handshake stalls: a stock iroh endpoint behind a UDP
    /// relay that passes the daemon only the client's first two datagrams (its
    /// Initial, and the same again with the Retry token) and passes back only
    /// the daemon's Retry. The relay's daemon side sends from `source`, so the
    /// daemon counts it against that source. It holds a handshake place until
    /// the daemon gives up on it.
    struct Stalled {
        _phone: iroh::Endpoint,
        tasks: Vec<tokio::task::JoinHandle<()>>,
    }

    impl Drop for Stalled {
        fn drop(&mut self) {
            for task in &self.tasks {
                task.abort();
            }
        }
    }

    async fn stalled(daemon: &Daemon, source: Ipv4Addr) -> Stalled {
        let target = SocketAddr::from((Ipv4Addr::LOCALHOST, daemon.endpoint.port()));
        let phone_side = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let daemon_side = tokio::net::UdpSocket::bind((source, 0)).await.unwrap();
        let relay_address = phone_side.local_addr().unwrap();
        let relaying = tokio::spawn(async move {
            let mut phone = None;
            let mut passed_up = 0;
            let (mut up, mut down) = (vec![0u8; 65_536], vec![0u8; 65_536]);
            loop {
                tokio::select! {
                    Ok((n, from)) = phone_side.recv_from(&mut up) => {
                        phone = Some(from);
                        if passed_up < 2 {
                            passed_up += 1;
                            let _ = daemon_side.send_to(&up[..n], target).await;
                        }
                    }
                    Ok((n, _)) = daemon_side.recv_from(&mut down) => {
                        if let (Some(phone), Some(3)) = (phone, long_header_type(&down[..n])) {
                            let _ = phone_side.send_to(&down[..n], phone).await;
                        }
                    }
                }
            }
        });
        let phone = phone().await;
        let address = EndpointAddr::new(daemon.endpoint.id()).with_ip_addr(relay_address);
        let dialler = phone.clone();
        let dialling = tokio::spawn(async move {
            let _ = dialler.connect(address, ALPN).await;
        });
        Stalled {
            _phone: phone,
            tasks: vec![relaying, dialling],
        }
    }

    /// Waits until `held` of the shared handshake places are taken.
    async fn shared_places_taken(daemon: &Daemon, held: usize) {
        let handshakes = daemon.endpoint.handshakes();
        within(async {
            while HANDSHAKES - handshakes.available_permits() < held {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }

    /// Sixteen stalled direct strangers, four from each of four loopback
    /// addresses, so the per-source rule lets every one in. None is from
    /// 127.0.0.1, where test phones dial from.
    async fn sixteen_stalled(daemon: &Daemon) -> Vec<Stalled> {
        let mut stalled_strangers = Vec::new();
        for last in 2..=5u8 {
            for _ in 0..SOURCE_HANDSHAKES {
                stalled_strangers.push(stalled(daemon, Ipv4Addr::new(127, 0, 0, last)).await);
            }
        }
        shared_places_taken(daemon, HANDSHAKES).await;
        stalled_strangers
    }

    #[tokio::test]
    async fn strangers_stalling_every_shared_handshake_place_do_not_keep_a_paired_phone_out() {
        let (map, url, _server) = relay().await;
        let mut daemon = direct_and_relayed_daemon(&url, Mode::Hello).await;
        let _stalled = sixteen_stalled(&daemon).await;
        let address = EndpointAddr::new(daemon.endpoint.id()).with_relay_url(url);

        let stranger = relayed_phone(&map).await;
        assert!(
            within(stranger.connect(address.clone(), ALPN))
                .await
                .is_err(),
            "a relayed stranger finds no shared place"
        );
        let paired = relayed_phone(&map).await;
        daemon.protocol.known.lock().insert(paired.id());
        let connection = within(paired.connect(address, ALPN))
            .await
            .expect("a paired phone's relayed handshake has a place of its own");
        let (mut send, mut recv) = hello(&connection).await;
        daemon.welcomed().await;
        round_trip(&mut send, &mut recv, b"paired").await;
    }

    /// Dials `daemon` both ways at once and expects to be welcomed.
    async fn dual_path_phone_gets_in(daemon: &mut Daemon, map: &RelayMap, url: RelayUrl) {
        let paired = dual_path_phone(map).await;
        daemon.protocol.known.lock().insert(paired.id());
        let connection = within(paired.connect(both_ways(daemon, url), ALPN))
            .await
            .expect("the direct copy of its dial is not refused, so the relayed one gets in");
        let (mut send, mut recv) = hello(&connection).await;
        let (_, path) = daemon.welcomed().await;
        assert!(
            matches!(path, Some(PathKind::Relay(_))),
            "it got in through the relay, not by waiting out the strangers: {path:?}"
        );
        round_trip(&mut send, &mut recv, b"paired").await;
    }

    #[tokio::test]
    async fn a_paired_phone_dialling_both_ways_gets_in_while_strangers_hold_every_shared_place() {
        let (map, url, _server) = relay().await;
        let mut daemon = direct_and_relayed_daemon(&url, Mode::Hello).await;
        let _stalled = sixteen_stalled(&daemon).await;
        dual_path_phone_gets_in(&mut daemon, &map, url).await;
    }

    #[tokio::test]
    async fn a_paired_phone_dialling_both_ways_gets_in_while_strangers_hold_its_sources_places() {
        let (map, url, _server) = relay().await;
        let mut daemon = direct_and_relayed_daemon(&url, Mode::Hello).await;
        let mut stalled_strangers = Vec::new();
        for _ in 0..SOURCE_HANDSHAKES {
            stalled_strangers.push(stalled(&daemon, Ipv4Addr::LOCALHOST).await);
        }
        shared_places_taken(&daemon, SOURCE_HANDSHAKES).await;
        dual_path_phone_gets_in(&mut daemon, &map, url).await;
    }

    #[tokio::test]
    async fn stalled_handshakes_give_their_places_back_at_the_step_deadline() {
        let deadline = Duration::from_secs(1);
        let mut daemon = daemon_with(|options| options.step_deadline(deadline), Mode::Hello).await;
        let stalled_strangers = sixteen_stalled(&daemon).await;
        let paired = phone().await;
        assert!(
            within(paired.connect(daemon.direct(), ALPN)).await.is_err(),
            "every shared place is held"
        );
        // Freed by the deadline, well before QUIC's own idle timeout.
        tokio::time::timeout(deadline * 4, shared_places_taken_none(&daemon))
            .await
            .expect("the stalled handshakes gave their places back at the deadline");
        let connection = within(paired.connect(daemon.direct(), ALPN))
            .await
            .expect("it connects now");
        let (mut send, mut recv) = hello(&connection).await;
        daemon.welcomed().await;
        round_trip(&mut send, &mut recv, b"in").await;
        drop(stalled_strangers);
    }

    async fn shared_places_taken_none(daemon: &Daemon) {
        let handshakes = daemon.endpoint.handshakes();
        while handshakes.available_permits() < HANDSHAKES {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test]
async fn a_heard_connection_waits_past_the_hello_deadline_with_its_limits() {
    let mut daemon = daemon_with(
        |options| options.step_deadline(Duration::from_millis(300)),
        Mode::HoldHeard,
    )
    .await;
    let phone = phone().await;
    let connection = within(phone.connect(daemon.direct(), ALPN))
        .await
        .expect("it connects");
    let (_, _, decide) = daemon.held().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(900), connection.closed())
            .await
            .is_err(),
        "heard, it is not closed at the hello deadline"
    );
    let (mut send, _recv) = within(connection.open_bi()).await.expect("its one stream");
    write_frame(&mut send, b"x").await.unwrap();
    assert!(
        still_waiting(connection.open_bi()).await,
        "still one stream until the welcome"
    );
    assert_eq!(
        daemon.endpoint.pools().lock().counts(),
        (0, 1),
        "it keeps its place"
    );
    decide.send(Decision::Echo).ok().expect("held");
    daemon.welcomed().await;
    let (mut send, mut recv) = within(connection.open_bi())
        .await
        .expect("more after the welcome");
    round_trip(&mut send, &mut recv, b"welcomed").await;
}

#[tokio::test]
async fn both_ends_derive_the_same_keying_material_and_no_other_connection_does() {
    let mut daemon = daemon(Mode::Hold).await;
    let phone = phone().await;
    let mut seen = Vec::new();
    for _ in 0..2 {
        let connection = within(phone.connect(daemon.direct(), ALPN))
            .await
            .expect("it connects");
        let ours = crate::endpoint::keying_material::<32>(&connection, EXPORTER_LABEL).unwrap();
        let theirs = match daemon.next().await {
            Event::Held { exporter, .. } => exporter,
            _ => panic!("expected a held connection"),
        };
        assert_eq!(ours, theirs, "both ends of one connection agree");
        let other = crate::endpoint::keying_material::<32>(&connection, b"EXPORTER-other").unwrap();
        assert_ne!(ours, other, "another label gives other bytes");
        seen.push(ours);
    }
    assert_ne!(seen[0], seen[1], "each connection has its own");
}

#[tokio::test]
async fn settings_built_in_code_are_checked_as_parsed_ones_are() {
    use crate::settings::Lookup;
    for settings in [
        Connections {
            relays: Relays::Custom(vec!["http://relay.example.com".parse().unwrap()]),
            ..loopback_settings(0)
        },
        Connections {
            lookup: Some(Lookup::Custom(
                "http://dns.example.com/pkarr".parse().unwrap(),
            )),
            ..loopback_settings(0)
        },
        Connections {
            listen: Listen::Addresses(vec![Ipv4Addr::UNSPECIFIED.into()]),
            ..loopback_settings(0)
        },
    ] {
        assert!(
            Endpoint::bind(Options::new(settings.clone(), SecretKey::generate()))
                .await
                .is_err(),
            "{settings:?}"
        );
    }
}

#[tokio::test]
async fn a_handshake_finishing_while_the_endpoint_closes_hears_why() {
    let daemon = daemon(Mode::Hold).await;
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, daemon.endpoint.port()));
    // A UDP relay that holds the phone's packets after its first two (its
    // Initial, and the same with the Retry token) until it is let go, so
    // the handshake is under way, and not done, while the endpoint closes.
    let phone_side = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let daemon_side = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_address = phone_side.local_addr().unwrap();
    let (opened, mut open) = tokio::sync::watch::channel(false);
    let (third, arrived) = oneshot::channel();
    let relaying = tokio::spawn(async move {
        let mut phone = None;
        let mut passed = 0;
        let mut third = Some(third);
        let mut held: Vec<Vec<u8>> = Vec::new();
        let (mut up, mut down) = (vec![0u8; 65_536], vec![0u8; 65_536]);
        loop {
            tokio::select! {
                Ok((n, from)) = phone_side.recv_from(&mut up) => {
                    phone = Some(from);
                    if passed < 2 || *open.borrow() {
                        passed += 1;
                        let _ = daemon_side.send_to(&up[..n], target).await;
                    } else {
                        held.push(up[..n].to_vec());
                        if let Some(third) = third.take() {
                            let _ = third.send(());
                        }
                    }
                }
                Ok((n, _)) = daemon_side.recv_from(&mut down) => {
                    if let Some(phone) = phone {
                        let _ = phone_side.send_to(&down[..n], phone).await;
                    }
                }
                Ok(()) = open.changed() => {
                    for datagram in held.drain(..) {
                        let _ = daemon_side.send_to(&datagram, target).await;
                    }
                }
            }
        }
    });
    let phone = phone().await;
    let address = EndpointAddr::new(daemon.endpoint.id()).with_ip_addr(relay_address);
    let dialling = tokio::spawn({
        let phone = phone.clone();
        async move { phone.connect(address, ALPN).await }
    });
    within(arrived).await.expect("the handshake is under way");
    daemon.endpoint.shared_closing(Close::restarting());
    opened.send_replace(true);
    match within(dialling).await.expect("the dial ends") {
        Ok(connection) => assert_eq!(closed_with(&connection).await, Some(4006)),
        Err(error) => panic!("expected a 4006 close after the handshake, got {error}"),
    }
    relaying.abort();
}

/// A protocol that keeps its connection somewhere and returns.
struct Keeper(Mutex<Vec<Unwelcomed>>);

impl Protocol for Keeper {
    fn alpn(&self) -> &[u8] {
        ALPN
    }

    fn knows(&self, _: &EndpointId) -> bool {
        false
    }

    fn serve(&self, connection: Unwelcomed) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        self.0.lock().push(connection);
        Box::pin(async {})
    }
}

#[tokio::test]
async fn a_connection_its_protocol_kept_after_returning_is_refused() {
    let keeper = Arc::new(Keeper(Mutex::default()));
    let endpoint = within(Endpoint::bind(
        Options::new(loopback_settings(0), SecretKey::generate()).protocol(keeper.clone()),
    ))
    .await
    .unwrap();
    let address = EndpointAddr::new(endpoint.id())
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port())));
    let phone = phone().await;
    let connection = within(phone.connect(address, ALPN)).await.unwrap();
    assert_eq!(closed_with(&connection).await, Some(4003));
    assert_eq!(keeper.0.lock().len(), 1, "the protocol still holds it");
    assert_eq!(endpoint.pools().lock().counts(), (0, 0), "but no place");
}

/// The daemon's view of its home relay follows the relay connection, as
/// iroh reports it: Settings reads it from here, with no timer.
#[tokio::test]
async fn the_relay_status_says_when_the_home_relay_is_connected() {
    let (_map, url, _server) = relay().await;
    let daemon = relayed_daemon(&url, Mode::Hello).await;
    let mut status = daemon.endpoint.relay_status();
    let connected = within(async {
        loop {
            let now = status.get();
            if now.iter().any(iroh::endpoint::RelayStatus::is_connected) {
                return now;
            }
            status.updated().await.expect("the endpoint is alive");
        }
    })
    .await;
    assert_eq!(connected.len(), 1);
    assert_eq!(connected[0].url(), &url);
    assert!(connected[0].last_error().is_none());
}
