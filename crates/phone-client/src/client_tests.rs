//! The client against a small stand-in daemon on a real Iroh endpoint over
//! loopback: it checks each hello's signature against its own connection's
//! exporter, and answers as a test tells it to.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use aws_lc_rs::{
    rand::SystemRandom,
    signature::{
        ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair,
        UnparsedPublicKey,
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use river_pilot_net::{
    Close, CloseCode, Endpoint, EndpointId, Options, Protocol, SecretKey, Unwelcomed,
    endpoint::Metered,
    frame::{read_frame, write_frame},
    iroh::endpoint::SendStream,
    settings::{Connections, Listen, Relays},
};
use river_pilot_relay_protocol::{
    HostInfo, PROTOCOL,
    direct::Platform,
    phone::{
        ALPN, CHECK_BYTES, CHECK_EXPORTER_LABEL, DaemonControl, EKM_BYTES, HELLO_EXPORTER_LABEL,
        PhoneControl, ReportedIp, check_digits, hello_message,
    },
};
use tokio::sync::{Notify, mpsc};

use crate::{
    DaemonAddress, DeviceInfo, DialEvent, EndpointConfig, Lookup, PairingClaim, PhoneClient,
    PhoneError, RaceOutcome, SessionEvent, Signer, SignerError, WssAddress,
};

const WAIT: Duration = Duration::from_secs(30);

async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(WAIT, future)
        .await
        .expect("a step that should finish did not")
}

/// A device key that counts its calls, and can be made to wait inside
/// `sign` until a test lets it go.
struct CountingSigner {
    key: EcdsaKeyPair,
    signs: AtomicUsize,
    /// Told when `sign` is entered.
    entered: Arc<Notify>,
    /// When set, `sign` waits for it.
    gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl CountingSigner {
    fn new() -> Arc<Self> {
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())
                .unwrap();
        Arc::new(Self {
            key: EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref()).unwrap(),
            signs: AtomicUsize::new(0),
            entered: Arc::default(),
            gate: Mutex::new(None),
        })
    }

    /// Makes the next `sign` wait until the returned sender is used or
    /// dropped.
    fn hold(&self) -> std::sync::mpsc::Sender<()> {
        let (release, gate) = std::sync::mpsc::channel();
        *self.gate.lock() = Some(gate);
        release
    }

    fn signs(&self) -> usize {
        self.signs.load(Ordering::SeqCst)
    }
}

impl Signer for CountingSigner {
    fn public_key(&self) -> Result<Vec<u8>, SignerError> {
        Ok(self.key.public_key().as_ref().to_vec())
    }

    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, SignerError> {
        self.signs.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        let gate = self.gate.lock().take();
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
        self.key
            .sign(&SystemRandom::new(), &message)
            .map(|signature| signature.as_ref().to_vec())
            .map_err(|_| SignerError::Failed {
                reason: "test".into(),
            })
    }
}

/// How the stand-in daemon answers a good hello.
#[derive(Clone)]
enum Answer {
    /// Welcomes it, telling it whether its transport key is known.
    Welcome { transport_known: bool },
    /// Makes it wait for Allow, then welcomes it when the test says.
    Pair,
    /// Refuses it.
    Refuse(u16, &'static str),
    /// Makes it wait for Allow, then sends a second AwaitingApproval.
    PairThenDuplicate,
    /// Makes it wait for Allow, then sends it something no dial expects.
    PairThenStray,
    /// Makes it wait for Allow, then sends it a frame of `HUGE` bytes.
    PairThenHuge,
}

/// More than the limit the frame-limit tests give their client.
const HUGE: usize = 8 * 1024;

/// A control message of more than `HUGE` bytes.
fn huge() -> DaemonControl {
    DaemonControl::Settings {
        relays: vec![format!("https://{}.example/", "r".repeat(HUGE))],
        lookup: "none".into(),
        addrs: Vec::new(),
    }
}

/// What the stand-in daemon saw.
enum Seen {
    Hello {
        device: river_pilot_relay_protocol::phone::DeviceInfo,
        pairing: Option<river_pilot_relay_protocol::phone::PairingClaim>,
        digits: String,
    },
    Control(PhoneControl),
    Frame(String),
    /// The connection ended, with the code the phone closed it with, if
    /// the phone closed it with one.
    Closed(Option<u16>),
}

struct StandIn {
    answer: Mutex<Answer>,
    /// Pongs are held back while set.
    silent: std::sync::atomic::AtomicBool,
    allow: Arc<Notify>,
    seen: mpsc::UnboundedSender<Seen>,
    /// Frames each welcomed connection sends when the test says.
    settings: Mutex<Vec<mpsc::UnboundedSender<Vec<u8>>>>,
    /// How many of those frames the stand-in has written: QUIC took them.
    written: Arc<AtomicUsize>,
    /// Told after each of them is written.
    wrote: Arc<Notify>,
    /// Closes every welcomed connection with 1013, as a computer does with
    /// a phone that stopped taking frames.
    hang_up: Arc<Notify>,
    /// Told when a ping reaches the stand-in.
    pinged: Arc<Notify>,
    /// Each welcomed connection, for a test to act on as the computer.
    connections: Arc<Mutex<Vec<river_pilot_net::iroh::endpoint::Connection>>>,
    /// Fields set over the welcome's, as JSON, for a test of what a phone
    /// makes of them.
    welcome: Mutex<serde_json::Map<String, serde_json::Value>>,
}

impl StandIn {
    /// Sends `control` on every welcomed connection.
    fn push(&self, control: &DaemonControl) {
        self.push_raw(&serde_json::to_vec(control).unwrap());
    }

    /// Sends `bytes` as a frame on every welcomed connection.
    fn push_raw(&self, bytes: &[u8]) {
        for sender in self.settings.lock().iter() {
            let _ = sender.send(bytes.to_vec());
        }
    }
}

impl Protocol for StandIn {
    fn alpn(&self) -> &[u8] {
        ALPN
    }

    fn knows(&self, _id: &EndpointId) -> bool {
        false
    }

    fn serve(
        &self,
        connection: Unwelcomed,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let answer = self.answer.lock().clone();
        let allow = self.allow.clone();
        let seen = self.seen.clone();
        let (settings_tx, settings) = mpsc::unbounded_channel();
        self.settings.lock().push(settings_tx);
        let silent = Arc::new(std::sync::atomic::AtomicBool::new(
            self.silent.load(Ordering::SeqCst),
        ));
        let extra = Extra {
            written: self.written.clone(),
            wrote: self.wrote.clone(),
            hang_up: self.hang_up.clone(),
            pinged: self.pinged.clone(),
            connections: self.connections.clone(),
            welcome: self.welcome.lock().clone(),
        };
        Box::pin(serve(
            connection, answer, allow, seen, settings, silent, extra,
        ))
    }
}

/// What a stand-in connection shares with the test beyond what it saw.
struct Extra {
    written: Arc<AtomicUsize>,
    wrote: Arc<Notify>,
    hang_up: Arc<Notify>,
    pinged: Arc<Notify>,
    connections: Arc<Mutex<Vec<river_pilot_net::iroh::endpoint::Connection>>>,
    welcome: serde_json::Map<String, serde_json::Value>,
}

async fn send(send: &mut SendStream, control: &DaemonControl) {
    let _ = write_frame(send, &serde_json::to_vec(control).unwrap()).await;
}

async fn serve(
    connection: Unwelcomed,
    answer: Answer,
    allow: Arc<Notify>,
    seen: mpsc::UnboundedSender<Seen>,
    mut settings: mpsc::UnboundedReceiver<Vec<u8>>,
    silent: Arc<std::sync::atomic::AtomicBool>,
    extra: Extra,
) {
    // A phone opens its stream with its hello: a dial ended before the hello
    // opens none.
    let Ok((mut tx, mut rx)) = connection.accept_stream().await else {
        let code = connection.closed_by_peer().await;
        let _ = seen.send(Seen::Closed(code.map(CloseCode::get)));
        return;
    };
    let Ok(Some(frame)) = read_frame(&mut rx, 1 << 20).await else {
        let code = connection.closed_by_peer().await;
        let _ = seen.send(Seen::Closed(code.map(CloseCode::get)));
        return;
    };
    let Ok(PhoneControl::Hello {
        public_key,
        signature,
        device,
        pairing,
    }) = serde_json::from_slice::<PhoneControl>(&frame)
    else {
        return connection.refuse(Close::new(CloseCode::BAD_HELLO, "not a hello"));
    };
    let ekm = connection
        .keying_material::<EKM_BYTES>(HELLO_EXPORTER_LABEL)
        .unwrap();
    let verified = UnparsedPublicKey::new(
        &ECDSA_P256_SHA256_ASN1,
        URL_SAFE_NO_PAD.decode(&public_key).unwrap(),
    )
    .verify(
        &hello_message(&ekm),
        &URL_SAFE_NO_PAD.decode(&signature).unwrap(),
    );
    if verified.is_err() {
        return connection.refuse(Close::new(CloseCode::BAD_HELLO, "bad signature"));
    }
    let digits = check_digits(
        &connection
            .keying_material::<CHECK_BYTES>(CHECK_EXPORTER_LABEL)
            .unwrap(),
    );
    let _ = seen.send(Seen::Hello {
        device,
        pairing,
        digits,
    });
    let transport_known = match answer {
        Answer::Refuse(code, reason) => {
            return connection.refuse(Close::new(CloseCode::new(code), reason));
        }
        Answer::Welcome { transport_known } => transport_known,
        Answer::Pair | Answer::PairThenDuplicate | Answer::PairThenStray | Answer::PairThenHuge => {
            connection.heard();
            send(&mut tx, &DaemonControl::AwaitingApproval {}).await;
            if matches!(answer, Answer::PairThenDuplicate) {
                send(&mut tx, &DaemonControl::AwaitingApproval {}).await;
            }
            if matches!(answer, Answer::PairThenStray) {
                send(&mut tx, &DaemonControl::Pong { id: 0 }).await;
            }
            if matches!(answer, Answer::PairThenHuge) {
                send(&mut tx, &huge()).await;
            }
            tokio::select! {
                () = allow.notified() => {}
                code = connection.closed_by_peer() => {
                    let _ = seen.send(Seen::Closed(code.map(CloseCode::get)));
                    return;
                }
            }
            true
        }
    };
    let Ok(welcomed) = connection.welcome("phone") else {
        return;
    };
    let mut welcome = serde_json::to_value(DaemonControl::Welcome {
        device: "d1".into(),
        host: HostInfo {
            id: "h1".into(),
            name: "Ada's Mac".into(),
            protocol: PROTOCOL,
            version: "test".into(),
        },
        relays: Vec::new(),
        lookup: "none".into(),
        addrs: vec!["127.0.0.1:1".into()],
        wss: None,
        fallback: None,
        transport_known,
    })
    .unwrap();
    if let Some(fields) = welcome.as_object_mut() {
        fields.extend(extra.welcome.clone());
    }
    let _ = write_frame(&mut tx, &serde_json::to_vec(&welcome).unwrap()).await;
    session(welcomed, tx, rx, seen, &mut settings, silent, extra).await;
}

async fn session(
    welcomed: river_pilot_net::Welcomed,
    mut tx: SendStream,
    mut rx: Metered,
    seen: mpsc::UnboundedSender<Seen>,
    settings: &mut mpsc::UnboundedReceiver<Vec<u8>>,
    silent: Arc<std::sync::atomic::AtomicBool>,
    extra: Extra,
) {
    let quic = welcomed.connection().clone();
    extra.connections.lock().push(quic.clone());
    loop {
        tokio::select! {
            frame = read_frame(&mut rx, 1 << 20) => {
                let Ok(Some(frame)) = frame else {
                    let code = CloseCode::of(&quic.closed().await);
                    let _ = seen.send(Seen::Closed(code.map(CloseCode::get)));
                    return;
                };
                match serde_json::from_slice::<PhoneControl>(&frame) {
                    Ok(PhoneControl::Ping { id }) => {
                        extra.pinged.notify_one();
                        if !silent.load(Ordering::SeqCst) {
                            send(&mut tx, &DaemonControl::Pong { id }).await;
                        }
                    }
                    Ok(control) => {
                        let _ = seen.send(Seen::Control(control));
                    }
                    Err(_) => {
                        let text = String::from_utf8(frame).unwrap();
                        let _ = seen.send(Seen::Frame(text.clone()));
                        let _ = write_frame(&mut tx, text.as_bytes()).await;
                    }
                }
            }
            Some(bytes) = settings.recv() => {
                if bytes.is_empty() {
                    // As the daemon restarts: its stream ends, and once the
                    // phone has all of it, the close says why.
                    let _ = tx.finish();
                    let _ = tx.stopped().await;
                    welcomed.close(&river_pilot_net::Close::restarting());
                    continue;
                }
                if write_frame(&mut tx, &bytes).await.is_ok() {
                    extra.written.fetch_add(1, Ordering::SeqCst);
                    extra.wrote.notify_one();
                }
            }
            () = extra.hang_up.notified() => {
                welcomed.close(&Close::new(CloseCode::RESYNC, "the phone stopped taking frames"));
                let _ = seen.send(Seen::Closed(Some(CloseCode::RESYNC.get())));
                return;
            }
            error = quic.closed() => {
                let _ = seen.send(Seen::Closed(CloseCode::of(&error).map(CloseCode::get)));
                return;
            }
        }
    }
}

struct Daemon {
    endpoint: Endpoint,
    stand_in: Arc<StandIn>,
    seen: mpsc::UnboundedReceiver<Seen>,
}

impl Daemon {
    async fn new(answer: Answer) -> Self {
        let (seen_tx, seen) = mpsc::unbounded_channel();
        let stand_in = Arc::new(StandIn {
            answer: Mutex::new(answer),
            silent: std::sync::atomic::AtomicBool::new(false),
            allow: Arc::default(),
            seen: seen_tx,
            settings: Mutex::default(),
            written: Arc::default(),
            wrote: Arc::default(),
            hang_up: Arc::default(),
            pinged: Arc::default(),
            connections: Arc::default(),
            welcome: Mutex::default(),
        });
        let settings = Connections {
            phones: true,
            relays: Relays::None,
            lookup: None,
            listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
            port: 0,
            port_mapping: None,
        };
        let endpoint = within(Endpoint::bind(
            Options::new(settings, SecretKey::generate()).protocol(stand_in.clone()),
        ))
        .await
        .unwrap();
        Self {
            endpoint,
            stand_in,
            seen,
        }
    }

    fn address(&self) -> DaemonAddress {
        DaemonAddress {
            endpoint_id: self.endpoint.id().to_string(),
            relays: Vec::new(),
            lookup: Lookup::None,
            addrs: vec![SocketAddr::from((Ipv4Addr::LOCALHOST, self.endpoint.port())).to_string()],
        }
    }

    async fn seen(&mut self) -> Seen {
        within(self.seen.recv())
            .await
            .expect("the stand-in is gone")
    }

    async fn hello(
        &mut self,
    ) -> (
        river_pilot_relay_protocol::phone::DeviceInfo,
        Option<String>,
        String,
    ) {
        loop {
            if let Seen::Hello {
                device,
                pairing,
                digits,
            } = self.seen().await
            {
                return (device, pairing.map(|claim| claim.code), digits);
            }
        }
    }

    /// Waits for a connection to end; the code the phone closed it with.
    async fn closed(&mut self) -> Option<u16> {
        loop {
            if let Seen::Closed(code) = self.seen().await {
                return code;
            }
        }
    }
}

fn device() -> DeviceInfo {
    DeviceInfo {
        platform: Platform::Ios,
        model: "iPhone 17 Pro".into(),
        os: "iOS 27.1".into(),
        app_version: "1.4".into(),
    }
}

fn client(signer: Arc<CountingSigner>) -> Arc<PhoneClient> {
    PhoneClient::new(
        crate::new_transport_secret(),
        signer,
        device(),
        EndpointConfig {
            port_mapping: false,
        },
        tokio::runtime::Handle::current(),
    )
    .unwrap()
}

/// An address on which nothing answers while the socket is kept: a dial to
/// it waits, connecting.
fn nowhere() -> (DaemonAddress, std::net::UdpSocket) {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    let address = DaemonAddress {
        endpoint_id: SecretKey::generate().public().to_string(),
        relays: Vec::new(),
        lookup: Lookup::None,
        addrs: vec![format!("127.0.0.1:{port}")],
    };
    (address, socket)
}

async fn welcomed(dial: &crate::Dial) -> (Arc<crate::Session>, crate::Welcome) {
    match within(dial.next()).await {
        Ok(DialEvent::Welcomed { session, welcome }) => (session, welcome),
        Ok(DialEvent::AwaitingApproval { .. }) => panic!("expected a welcome, not a wait"),
        Err(error) => panic!("expected a welcome, got {error}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paired_phone_is_welcomed_and_its_session_carries_frames_pings_and_settings() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: false,
    })
    .await;
    let signer = CountingSigner::new();
    let phone = client(signer.clone());
    let dial = phone.connect(daemon.address(), None);
    let (session, welcome) = welcomed(&dial).await;
    // The connection is the session's now: the dial's end touches it no
    // more.
    dial.cancel();
    drop(dial);
    assert_eq!(welcome.device, "d1");
    assert_eq!(welcome.host_name, "Ada's Mac");
    assert_eq!(welcome.addrs, vec!["127.0.0.1:1".to_string()]);
    let (device, pairing, _) = daemon.hello().await;
    assert_eq!(device.model, "iPhone 17 Pro");
    assert!(pairing.is_none(), "a key-only hello");
    assert_eq!(signer.signs(), 1, "one signature per hello");

    // The computer did not know the transport key: the session registers it.
    match daemon.seen().await {
        Seen::Control(PhoneControl::TransportKey {}) => {}
        _ => panic!("expected the transport key to be registered"),
    }
    within(session.ping()).await.unwrap();
    within(session.send(r#"{"type":"call","id":1}"#.into()))
        .await
        .unwrap();
    match daemon.seen().await {
        Seen::Frame(text) => assert_eq!(text, r#"{"type":"call","id":1}"#),
        _ => panic!("expected the computer to get the frame"),
    }
    loop {
        match within(session.recv()).await.unwrap() {
            SessionEvent::Frame { text } => {
                assert_eq!(text, r#"{"type":"call","id":1}"#);
                break;
            }
            SessionEvent::PathChanged { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(session.path().kind, crate::PathKind::Direct);

    daemon.stand_in.push(&DaemonControl::Settings {
        relays: vec!["https://relay.example/".into()],
        lookup: "public".into(),
        addrs: vec!["10.0.0.2:7".into()],
    });
    loop {
        match within(session.recv()).await.unwrap() {
            SessionEvent::SettingsChanged {
                relays,
                lookup,
                addrs,
            } => {
                assert_eq!(relays, vec!["https://relay.example/".to_string()]);
                assert_eq!(lookup, Lookup::Public);
                assert_eq!(addrs, vec!["10.0.0.2:7".to_string()]);
                break;
            }
            SessionEvent::PathChanged { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_pairing_waits_for_allow_with_the_digits_the_computer_shows() {
    let mut daemon = Daemon::new(Answer::Pair).await;
    let phone = client(CountingSigner::new());
    let claim = PairingClaim {
        code: "c0de".into(),
        name: "Ada's iPhone".into(),
    };
    let dial = phone.connect(daemon.address(), Some(claim));
    let digits = match within(dial.next()).await.unwrap() {
        DialEvent::AwaitingApproval { digits } => digits,
        DialEvent::Welcomed { .. } => panic!("expected to wait for Allow"),
    };
    let (_, code, shown) = daemon.hello().await;
    assert_eq!(code.as_deref(), Some("c0de"));
    assert_eq!(digits, shown, "both ends show the same six digits");
    assert_eq!(digits.len(), 6);
    daemon.stand_in.allow.notify_one();
    let (_session, welcome) = welcomed(&dial).await;
    assert_eq!(welcome.device, "d1");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_reads_as_its_code_and_reason_token() {
    let daemon = Daemon::new(Answer::Refuse(4001, "revoked")).await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    // A close is delivered best effort: one that is lost becomes a stateless
    // reset, a lost connection. So over a real connection the dial ends with
    // the refusal's code and token, or as unreachable, and never anything
    // else; `session_tests` holds the mapping itself to the exact error.
    match within(dial.next()).await.err() {
        Some(PhoneError::Closed { code, reason }) => {
            assert_eq!((code, reason.as_str()), (4001, "revoked"));
        }
        Some(PhoneError::Unreachable { .. }) => {}
        other => panic!("the refusal, or a lost connection, not {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dial_cancelled_while_connecting_never_signs_and_ends_at_once() {
    let signer = CountingSigner::new();
    let phone = client(signer.clone());
    let (nowhere, _silent) = nowhere();
    let dial = phone.connect(nowhere, None);
    let waiting = {
        let dial = dial.clone();
        tokio::spawn(async move { dial.next().await })
    };
    dial.cancel();
    dial.cancel();
    assert_eq!(
        within(waiting).await.unwrap().err(),
        Some(PhoneError::Cancelled)
    );
    assert_eq!(within(dial.next()).await.err(), Some(PhoneError::Cancelled));
    // Nothing more happens: the endpoint can be closed and still nothing
    // was signed.
    phone.shutdown();
    within(phone.closed()).await;
    assert_eq!(signer.signs(), 0, "no signature after cancel returned");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dial_cancelled_while_signing_sends_no_hello_and_signs_no_more() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let signer = CountingSigner::new();
    let release = signer.hold();
    let phone = client(signer.clone());
    let dial = phone.connect(daemon.address(), None);
    within(signer.entered.notified()).await;
    dial.cancel();
    let after_cancel = signer.signs();
    drop(release);
    assert_eq!(within(dial.next()).await.err(), Some(PhoneError::Cancelled));
    // The stand-in sees the connection end with no hello on it.
    match daemon.seen().await {
        Seen::Closed(_) => {}
        Seen::Hello { .. } => panic!("a hello went out after cancel returned"),
        _ => panic!("expected the connection to end"),
    }
    assert_eq!(
        signer.signs(),
        after_cancel,
        "no signature after cancel returned"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_cancelled_or_dropped_while_it_waits_closes_its_connection() {
    let mut daemon = Daemon::new(Answer::Pair).await;
    let signer = CountingSigner::new();
    let phone = client(signer.clone());
    let claim = || {
        Some(PairingClaim {
            code: "c0de".into(),
            name: "Ada's iPhone".into(),
        })
    };

    let dial = phone.connect(daemon.address(), claim());
    assert!(matches!(
        within(dial.next()).await,
        Ok(DialEvent::AwaitingApproval { .. })
    ));
    daemon.hello().await;
    let pending = {
        let dial = dial.clone();
        tokio::spawn(async move { dial.next().await })
    };
    dial.cancel();
    assert_eq!(
        within(pending).await.unwrap().err(),
        Some(PhoneError::Cancelled)
    );
    assert_eq!(
        daemon.closed().await,
        Some(CloseCode::CANCELLED.get()),
        "a cancel while the connection is open says so"
    );

    let dropped = phone.connect(daemon.address(), claim());
    assert!(matches!(
        within(dropped.next()).await,
        Ok(DialEvent::AwaitingApproval { .. })
    ));
    daemon.hello().await;
    drop(dropped);
    assert_eq!(
        daemon.closed().await,
        Some(CloseCode::CANCELLED.get()),
        "so does dropping the dial"
    );
    assert_eq!(signer.signs(), 2, "one signature per hello, and no more");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dial_that_already_ended_sends_nothing_more_and_its_code_can_come_back() {
    let mut daemon = Daemon::new(Answer::PairThenStray).await;
    let phone = client(CountingSigner::new());
    let claim = || {
        Some(PairingClaim {
            code: "c0de".into(),
            name: "Ada's iPhone".into(),
        })
    };
    let dial = phone.connect(daemon.address(), claim());
    assert!(matches!(
        within(dial.next()).await,
        Ok(DialEvent::AwaitingApproval { .. })
    ));
    daemon.hello().await;
    // The computer sends something no dial expects: the dial ends.
    assert!(matches!(
        within(dial.next()).await,
        Err(PhoneError::Protocol { .. })
    ));
    drop(dial);
    let code = daemon.closed().await;
    assert_ne!(
        code,
        Some(CloseCode::CANCELLED.get()),
        "a dial that already ended never says the phone cancelled"
    );

    // So the pairing stays for the same code to come back to.
    *daemon.stand_in.answer.lock() = Answer::Pair;
    let again = phone.connect(daemon.address(), claim());
    assert!(matches!(
        within(again.next()).await,
        Ok(DialEvent::AwaitingApproval { .. })
    ));
    let (_, code, _) = daemon.hello().await;
    assert_eq!(code.as_deref(), Some("c0de"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_ended_by_unpairing_every_phone_reads_as_a_4001() {
    let daemon = Daemon::new(Answer::Refuse(4001, "reset")).await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(
        daemon.address(),
        Some(PairingClaim {
            code: "c0de".into(),
            name: "Ada's iPhone".into(),
        }),
    );
    assert_eq!(
        within(dial.next()).await.err(),
        Some(PhoneError::Closed {
            code: 4001,
            reason: "reset".into(),
        })
    );
}

#[test]
fn the_largest_frame_is_a_quarter_of_the_devices_memory() {
    let limit = *crate::dial::FRAME_LIMIT;
    let memory = crate::dial::physical_memory().expect("this machine says how much memory it has");
    assert_eq!(u64::try_from(limit).unwrap(), memory / 4);
    assert!(limit >= 64 << 20, "{limit}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shut_down_session_ends_its_awaits_and_closes_its_connection() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let signer = CountingSigner::new();
    let phone = client(signer.clone());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    let pending = {
        let session = session.clone();
        tokio::spawn(async move {
            loop {
                match session.recv().await {
                    Ok(SessionEvent::PathChanged { .. }) => continue,
                    other => return other,
                }
            }
        })
    };
    session.shutdown();
    session.shutdown();
    assert_eq!(
        within(pending).await.unwrap().err(),
        Some(PhoneError::Cancelled)
    );
    assert_eq!(
        within(session.send("late".into())).await.err(),
        Some(PhoneError::Cancelled),
        "nothing more is sent"
    );
    assert_eq!(
        within(session.ping()).await.err(),
        Some(PhoneError::Cancelled)
    );
    daemon.closed().await;
    assert_eq!(signer.signs(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_session_closes_its_connection() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    drop(session);
    daemon.closed().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_race_keeps_a_live_session_and_replaces_a_dead_one() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let signer = CountingSigner::new();
    let phone = client(signer.clone());
    let (session, _) = welcomed(&phone.connect(daemon.address(), None)).await;
    daemon.hello().await;

    let race = phone.resume(session.clone(), daemon.address());
    assert!(matches!(
        within(race.outcome()).await,
        Ok(RaceOutcome::Kept)
    ));
    within(session.ping()).await.unwrap();

    // The computer stops answering this session: the fresh dial wins.
    daemon.stand_in.silent.store(true, Ordering::SeqCst);
    let (silent_session, _) = welcomed(&phone.connect(daemon.address(), None)).await;
    daemon.stand_in.silent.store(false, Ordering::SeqCst);
    let race = phone.resume(silent_session.clone(), daemon.address());
    match within(race.outcome()).await {
        Ok(RaceOutcome::Replaced { session, .. }) => within(session.ping()).await.unwrap(),
        Ok(RaceOutcome::Kept) => panic!("a session that does not answer is not kept"),
        Err(error) => panic!("expected the fresh dial, got {error}"),
    }
    assert_eq!(
        within(silent_session.send("late".into())).await.err(),
        Some(PhoneError::Cancelled),
        "the loser is closed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_race_ends_at_once_and_its_dial_never_signs() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let signer = CountingSigner::new();
    let phone = client(signer.clone());
    daemon.stand_in.silent.store(true, Ordering::SeqCst);
    let (session, _) = welcomed(&phone.connect(daemon.address(), None)).await;
    daemon.hello().await;
    let signed = signer.signs();
    // Its ping is never answered, and its dial goes nowhere.
    let (nowhere, _silent) = nowhere();
    let race = phone.resume(session, nowhere);
    let pending = {
        let race = race.clone();
        tokio::spawn(async move { race.outcome().await })
    };
    race.cancel();
    assert!(matches!(
        within(pending).await.unwrap(),
        Err(PhoneError::Cancelled)
    ));
    assert!(matches!(
        within(race.outcome()).await,
        Err(PhoneError::Cancelled)
    ));
    drop(race);
    phone.shutdown();
    within(phone.closed()).await;
    assert_eq!(signer.signs(), signed, "no signature after cancel returned");
}

#[tokio::test(flavor = "multi_thread")]
async fn shutting_the_client_down_ends_everything_and_a_new_client_of_its_key_binds() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let signer = CountingSigner::new();
    let secret = crate::new_transport_secret();
    let make = |secret: Vec<u8>| {
        PhoneClient::new(
            secret,
            signer.clone(),
            device(),
            EndpointConfig {
                port_mapping: false,
            },
            tokio::runtime::Handle::current(),
        )
        .unwrap()
    };
    let first = make(secret.clone());
    let (session, _) = welcomed(&first.connect(daemon.address(), None)).await;
    daemon.hello().await;
    let (nowhere, _silent) = nowhere();
    let dial = first.connect(nowhere, None);

    // A newer client of the same key closes the older one first.
    let second = make(secret);
    assert_eq!(second.transport_id(), first.transport_id());
    within(first.closed()).await;
    assert_eq!(within(dial.next()).await.err(), Some(PhoneError::Cancelled));
    assert_eq!(
        within(session.send("late".into())).await.err(),
        Some(PhoneError::Cancelled)
    );
    let (fresh, _) = welcomed(&second.connect(daemon.address(), None)).await;
    within(fresh.ping()).await.unwrap();
    second.shutdown();
    within(second.closed()).await;
    assert_eq!(
        within(second.connect(daemon.address(), None).next())
            .await
            .err(),
        Some(PhoneError::Cancelled),
        "nothing starts after shutdown"
    );
}

#[test]
fn a_transport_secret_is_32_fresh_bytes_and_a_wrong_one_is_refused() {
    let (one, two) = (crate::new_transport_secret(), crate::new_transport_secret());
    assert_eq!(one.len(), 32);
    assert_ne!(one, two);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let refused = PhoneClient::new(
        vec![0; 31],
        CountingSigner::new(),
        device(),
        EndpointConfig::default(),
        runtime.handle().clone(),
    );
    assert!(matches!(refused, Err(PhoneError::InvalidInput { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reported_address_rides_the_hello_and_each_change_reaches_the_computer() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let client = PhoneClient::without_network_check(
        crate::new_transport_secret(),
        CountingSigner::new(),
        device(),
        EndpointConfig {
            port_mapping: false,
        },
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    let first: std::net::IpAddr = "203.0.113.7".parse().unwrap();
    client.report(Some(ReportedIp(first)));
    let dial = client.connect(daemon.address(), None);
    let (device, _, _) = daemon.hello().await;
    assert_eq!(device.reported_ip, Some(ReportedIp(first)));
    let (session, _) = welcomed(&dial).await;

    let second: std::net::IpAddr = "2001:db8::9".parse().unwrap();
    client.report(Some(ReportedIp(second)));
    loop {
        match daemon.seen().await {
            Seen::Control(PhoneControl::ReportedIp { ip }) => {
                assert_eq!(ip, Some(ReportedIp(second)));
                break;
            }
            Seen::Closed(_) => panic!("the session closed before reporting"),
            _ => {}
        }
    }
    session.shutdown();
    client.shutdown();
    within(client.closed()).await;
}

/// A client that takes no frame of more than half `HUGE`.
fn small_client() -> Arc<PhoneClient> {
    PhoneClient::with_frame_limit(
        crate::new_transport_secret(),
        CountingSigner::new(),
        device(),
        EndpointConfig {
            port_mapping: false,
        },
        tokio::runtime::Handle::current(),
        HUGE / 2,
    )
    .unwrap()
}

fn too_large() -> PhoneError {
    PhoneError::Unreachable {
        reason: "a frame from the computer was larger than this phone takes".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_larger_than_the_phone_takes_ends_the_session_and_the_app_may_dial_again() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = small_client();
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    daemon.stand_in.push(&huge());
    let ended = loop {
        match within(session.recv()).await {
            Ok(SessionEvent::PathChanged { .. }) => {}
            Ok(other) => panic!("unexpected {other:?}"),
            Err(error) => break error,
        }
    };
    assert_eq!(ended, too_large(), "transient: the app dials again");
    assert_eq!(
        daemon.closed().await,
        Some(0),
        "the phone closes the connection itself, as a plain end"
    );
    assert_eq!(within(session.recv()).await.err(), Some(too_large()));
    // A new dial gets in.
    let again = phone.connect(daemon.address(), None);
    within(welcomed(&again)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_larger_than_the_phone_takes_ends_a_dial_without_cancelling_its_pairing() {
    let mut daemon = Daemon::new(Answer::PairThenHuge).await;
    let phone = small_client();
    let dial = phone.connect(
        daemon.address(),
        Some(PairingClaim {
            code: "c0de".into(),
            name: "Ada's iPhone".into(),
        }),
    );
    assert!(matches!(
        within(dial.next()).await,
        Ok(DialEvent::AwaitingApproval { .. })
    ));
    daemon.hello().await;
    assert_eq!(within(dial.next()).await.err(), Some(too_large()));
    drop(dial);
    assert_eq!(
        daemon.closed().await,
        Some(0),
        "a plain end, never 4007, so the pairing stays"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancelled_race_ends_its_dial_before_cancel_returns() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let signer = CountingSigner::new();
    let phone = client(signer.clone());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    let signs = signer.signs();
    // On one thread nothing else runs until this test waits: the race's
    // own task has not run when cancel() returns.
    let race = phone.resume(session, daemon.address());
    race.cancel();
    assert!(
        race.dial_cancelled(),
        "the race's dial ends with it, before cancel() returns"
    );
    phone.shutdown();
    within(phone.closed()).await;
    assert_eq!(
        signer.signs(),
        signs,
        "the signer is never asked after cancel"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_client_of_a_key_binds_only_once_a_dropped_one_has_closed() {
    for shut_down_first in [false, true] {
        let signer = CountingSigner::new();
        let secret = crate::new_transport_secret();
        let make = |secret: Vec<u8>| {
            PhoneClient::new(
                secret,
                signer.clone(),
                device(),
                EndpointConfig {
                    port_mapping: false,
                },
                tokio::runtime::Handle::current(),
            )
            .unwrap()
        };
        let older = make(secret.clone());
        within(older.bound()).await;
        // A dial still connecting keeps the older endpoint closing a while.
        let (nowhere, silent) = nowhere();
        silent.set_nonblocking(true).unwrap();
        let silent = tokio::net::UdpSocket::from_std(silent).unwrap();
        let dial = older.connect(nowhere, None);
        within(silent.recv_from(&mut [0u8; 2048])).await.unwrap();
        let older_closed = older.closed_watch();
        drop(dial);
        if shut_down_first {
            older.shutdown();
        }
        drop(older);
        let newer = make(secret);
        within(newer.bound()).await;
        assert!(
            *older_closed.borrow(),
            "the newer client bound before the older endpoint closed (shut down first: {shut_down_first})"
        );
        newer.shutdown();
        within(newer.closed()).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_welcome_the_app_has_not_taken_is_shut_down_by_a_cancel() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: false,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    daemon.hello().await;
    // The session has started (it registers its transport key) and waits
    // for next() to hand it over.
    loop {
        match daemon.seen().await {
            Seen::Control(PhoneControl::TransportKey {}) => break,
            Seen::Closed(code) => panic!("closed early: {code:?}"),
            _ => {}
        }
    }
    dial.cancel();
    assert_eq!(
        daemon.closed().await,
        Some(0),
        "the session the app never took is shut down"
    );
    assert_eq!(within(dial.next()).await.err(), Some(PhoneError::Cancelled));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_race_shuts_its_new_session_down_and_leaves_the_old_one() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    // The old session never answers its ping, so the fresh dial wins.
    daemon.stand_in.silent.store(true, Ordering::SeqCst);
    let phone = client(CountingSigner::new());
    let (old, _) = welcomed(&phone.connect(daemon.address(), None)).await;
    daemon.hello().await;
    *daemon.stand_in.answer.lock() = Answer::Welcome {
        transport_known: false,
    };
    let race = phone.resume(old.clone(), daemon.address());
    daemon.hello().await;
    loop {
        match daemon.seen().await {
            Seen::Control(PhoneControl::TransportKey {}) => break,
            Seen::Closed(code) => panic!("closed early: {code:?}"),
            _ => {}
        }
    }
    race.cancel();
    assert_eq!(
        daemon.closed().await,
        Some(0),
        "the new session is shut down"
    );
    assert!(
        within(old.send("still here".into())).await.is_ok(),
        "a cancelled race leaves the app its old session"
    );
    assert_eq!(
        within(race.outcome()).await.err(),
        Some(PhoneError::Cancelled)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_found_while_a_pairing_waits_reaches_the_computer() {
    let mut daemon = Daemon::new(Answer::Pair).await;
    let phone = PhoneClient::without_network_check(
        crate::new_transport_secret(),
        CountingSigner::new(),
        device(),
        EndpointConfig {
            port_mapping: false,
        },
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    let dial = phone.connect(
        daemon.address(),
        Some(PairingClaim {
            code: "c0de".into(),
            name: "Ada's iPhone".into(),
        }),
    );
    assert!(matches!(
        within(dial.next()).await,
        Ok(DialEvent::AwaitingApproval { .. })
    ));
    let (device, _, _) = daemon.hello().await;
    assert_eq!(device.reported_ip, None);
    // The network check finishes while the person at the computer decides.
    let found: std::net::IpAddr = "203.0.113.9".parse().unwrap();
    phone.report(Some(ReportedIp(found)));
    daemon.stand_in.allow.notify_one();
    let (_session, _) = welcomed(&dial).await;
    loop {
        match daemon.seen().await {
            Seen::Control(PhoneControl::ReportedIp { ip }) => {
                assert_eq!(ip, Some(ReportedIp(found)));
                break;
            }
            Seen::Closed(code) => panic!("closed before reporting: {code:?}"),
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_that_is_not_text_ends_the_session_and_the_app_may_dial_again() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let (session, _) = welcomed(&phone.connect(daemon.address(), None)).await;
    daemon.hello().await;
    daemon.stand_in.push_raw(&[0xff, 0xfe, 0xfd]);
    let ended = loop {
        match within(session.recv()).await {
            Ok(SessionEvent::PathChanged { .. }) => {}
            Ok(other) => panic!("unexpected {other:?}"),
            Err(error) => break error,
        }
    };
    assert_eq!(
        ended,
        PhoneError::Unreachable {
            reason: "a frame from the computer was not text".into()
        },
        "transient, never read back as the app's own cancel"
    );
    assert_eq!(daemon.closed().await, Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_endpoint_follows_the_computer_dialled_and_adds_each_lookup_once() {
    let phone = client(CountingSigner::new());
    within(phone.bound()).await;
    let address = |relay: &str, lookup: Lookup| DaemonAddress {
        endpoint_id: SecretKey::generate().public().to_string(),
        relays: vec![relay.to_owned()],
        lookup,
        addrs: Vec::new(),
    };
    let own = Lookup::Custom {
        url: "https://lookup.example/pkarr".into(),
    };
    let relays = |found: Vec<river_pilot_net::iroh::RelayUrl>| -> Vec<String> {
        found.iter().map(ToString::to_string).collect()
    };
    let (found, lookups) = phone
        .prepare_for(&address("https://a.example/", own.clone()))
        .await;
    assert_eq!(
        (relays(found), lookups),
        (vec!["https://a.example/".into()], 1)
    );
    // A link's hint lasts only until the next computer address: the relay
    // map follows it, and a lookup already added is not added again.
    let (found, lookups) = phone.prepare_for(&address("https://b.example/", own)).await;
    assert_eq!(
        (relays(found), lookups),
        (vec!["https://b.example/".into()], 1)
    );
    assert!(!phone.endpoint_has_relay("https://a.example/").await);
    assert!(phone.endpoint_has_relay("https://b.example/").await);
    let (_, lookups) = phone
        .prepare_for(&address("https://b.example/", Lookup::Public))
        .await;
    assert_eq!(lookups, 2);
    let (_, lookups) = phone
        .prepare_for(&address("https://b.example/", Lookup::None))
        .await;
    assert_eq!(lookups, 0, "Lookup::None clears active lookup resolvers");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_the_dials_own_task_reaches_first_still_says_4007() {
    let mut daemon = Daemon::new(Answer::Pair).await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(
        daemon.address(),
        Some(PairingClaim {
            code: "c0de".into(),
            name: "Ada's iPhone".into(),
        }),
    );
    assert!(matches!(
        within(dial.next()).await,
        Ok(DialEvent::AwaitingApproval { .. })
    ));
    daemon.hello().await;
    // cancel() stops after setting the end: the dial's own task sees it
    // first and finds the connection still in the slot.
    let (reached, go) = dial.pause_next_cancel();
    let cancelling = {
        let dial = dial.clone();
        tokio::task::spawn_blocking(move || dial.cancel())
    };
    tokio::task::spawn_blocking(move || reached.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        daemon.closed().await,
        Some(CloseCode::CANCELLED.get()),
        "the task closes it as the phone's cancel too"
    );
    go.send(()).unwrap();
    cancelling.await.unwrap();
}

/// What the computer sent before the session ended reaches the app first,
/// even when the app reads only after the reader has recorded the end.
#[tokio::test(flavor = "multi_thread")]
async fn what_came_before_the_end_is_read_before_it() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = small_client();
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    daemon.stand_in.push_raw(b"before the end");
    daemon.stand_in.push(&huge());
    assert_eq!(
        daemon.closed().await,
        Some(0),
        "the phone closed the connection itself"
    );
    // The reader has recorded the end by now: a call says why.
    assert_eq!(within(session.ping()).await.err(), Some(too_large()));
    match within(session.recv()).await {
        Ok(SessionEvent::Frame { text }) => assert_eq!(text, "before the end"),
        other => panic!("the frame first, not {other:?}"),
    }
    assert_eq!(within(session.recv()).await.err(), Some(too_large()));
    assert_eq!(
        within(session.recv()).await.err(),
        Some(too_large()),
        "and the same end after"
    );
}
#[tokio::test(flavor = "multi_thread")]
async fn a_send_or_ping_after_a_frame_too_large_says_so_before_any_recv() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = small_client();
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    daemon.stand_in.push(&huge());
    // The phone closes the connection itself: its own side knows at once.
    within(session.connection_closed()).await;
    // Nothing has read the session's end yet: every call still says why,
    // never taking the phone's own close for the app's cancel.
    assert_eq!(
        within(session.send("after".into())).await.err(),
        Some(too_large())
    );
    assert_eq!(within(session.ping()).await.err(), Some(too_large()));
    assert_eq!(within(session.recv()).await.err(), Some(too_large()));
    // The computer hears the phone's close (code 0), or, where that close was
    // lost, a stateless reset (no code): QUIC delivers a close best effort.
    // `session_tests` holds the phone's own reading to the exact error.
    let heard = daemon.closed().await;
    assert!(matches!(heard, Some(0) | None), "{heard:?}");
}

/// A computer sending faster than the app takes frames is held back by
/// QUIC's flow control: the session queues one frame, holds the next, and
/// reads no further, so what the phone holds stays the same however much
/// the computer has to send. Nothing is dropped, and order is kept.
#[tokio::test(flavor = "multi_thread")]
async fn a_computer_faster_than_the_app_is_held_back_and_the_phone_holds_two_frames() {
    const FRAMES: usize = 100;
    const SIZE: usize = 64 * 1024;
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    let frame = |i: usize| format!("{i:03}{}", "x".repeat(SIZE - 3));
    for i in 0..FRAMES {
        daemon.stand_in.push_raw(frame(i).as_bytes());
    }
    within(session.reader_waits()).await;
    assert_eq!(
        session.frames_held(),
        2,
        "one waiting for the app, one in hand"
    );
    // The stream's window (QUIC's default, 1.25 MB: some 20 of these
    // frames) is all the computer may send beyond them, at any moment while
    // the app takes nothing.
    let written = daemon.stand_in.written.load(Ordering::SeqCst);
    assert!(
        written < FRAMES / 2,
        "the computer was held back: it wrote {written} of {FRAMES}"
    );
    for i in 0..FRAMES {
        match within(session.recv()).await {
            Ok(SessionEvent::Frame { text }) => {
                assert_eq!(text.len(), SIZE);
                assert_eq!(text[..3], format!("{i:03}"), "in order, none dropped");
            }
            other => panic!("frame {i}: {other:?}"),
        }
        assert!(session.frames_held() <= 2, "at most two held, at frame {i}");
    }
    session.shutdown();
    phone.shutdown();
}

/// A pong is answered while the app takes nothing, as far as the stream
/// allows: one behind a frame waiting for the app arrives at once; one
/// behind a frame the session holds in hand arrives once the app takes the
/// frame before it.
#[tokio::test(flavor = "multi_thread")]
async fn pongs_arrive_while_the_app_takes_nothing_as_far_as_the_stream_allows() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    // Written before the ping reaches the stand-in, so its pong comes
    // after it on the stream.
    daemon.stand_in.push_raw(b"first");
    within(daemon.stand_in.wrote.notified()).await;
    within(session.ping()).await.unwrap();
    assert_eq!(
        session.frames_held(),
        1,
        "the first still waits for the app"
    );

    daemon.stand_in.push_raw(b"second");
    within(session.reader_waits()).await;
    let ping = tokio::spawn({
        let session = session.clone();
        async move { session.ping().await }
    });
    match within(session.recv()).await {
        Ok(SessionEvent::Frame { text }) => assert_eq!(text, "first"),
        other => panic!("the first frame, not {other:?}"),
    }
    within(ping).await.unwrap().unwrap();
    match within(session.recv()).await {
        Ok(SessionEvent::Frame { text }) => assert_eq!(text, "second"),
        other => panic!("the second frame, not {other:?}"),
    }
    session.shutdown();
    phone.shutdown();
}

/// The end comes after every frame the computer sent before it, though the
/// session read it only as the app took them, and the same end answers
/// every call after, whatever is queued behind it.
#[tokio::test(flavor = "multi_thread")]
async fn the_end_comes_after_every_frame_and_stays_the_answer() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = small_client();
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    for text in ["one", "two", "three"] {
        daemon.stand_in.push_raw(text.as_bytes());
    }
    daemon.stand_in.push(&huge());
    within(session.reader_waits()).await;
    for text in ["one", "two", "three"] {
        match within(session.recv()).await {
            Ok(SessionEvent::Frame { text: got }) => assert_eq!(got, text),
            other => panic!("{text}, not {other:?}"),
        }
    }
    assert_eq!(within(session.recv()).await.err(), Some(too_large()));
    assert!(session.is_closed());
    session.queue_after_the_end(SessionEvent::PathChanged {
        path: session.path(),
    });
    assert_eq!(
        within(session.recv()).await.err(),
        Some(too_large()),
        "the end, not what came after it"
    );
}

/// `is_closed` says a connection has ended without reading: after the
/// computer closes it, after the phone's own end, and after the phone
/// closed it on a frame it could not take. Frames the app has not taken
/// stay for `recv()`.
#[tokio::test(flavor = "multi_thread")]
async fn is_closed_says_the_connection_ended_without_reading() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = small_client();

    // The computer closes it with 1013 while a frame waits unread.
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    assert!(!session.is_closed());
    daemon.stand_in.push_raw(b"unread");
    within(daemon.stand_in.wrote.notified()).await;
    within(session.ping()).await.unwrap();
    daemon.stand_in.hang_up.notify_one();
    assert_eq!(daemon.closed().await, Some(1013));
    within(session.connection_closed()).await;
    assert!(session.is_closed(), "closed by the computer");
    match within(session.recv()).await {
        Ok(SessionEvent::Frame { text }) => assert_eq!(text, "unread", "still there"),
        other => panic!("the unread frame, not {other:?}"),
    }

    // The session's own end.
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    assert!(!session.is_closed());
    session.shutdown();
    assert!(session.is_closed(), "ended by the app, at once");
    assert_eq!(daemon.closed().await, Some(0));

    // A frame the phone could not take.
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    daemon.stand_in.push(&huge());
    assert_eq!(daemon.closed().await, Some(0));
    assert!(session.is_closed(), "closed by the phone on a read error");
}

/// Polls `future` once: its output if it is ready at once.
fn at_once<F: Future + Unpin>(future: &mut F) -> Option<F::Output> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::Pin::new(future).poll(&mut context) {
        std::task::Poll::Ready(output) => Some(output),
        std::task::Poll::Pending => None,
    }
}

/// A session holding frames the app has not taken: one waiting, one in
/// hand, so the reader waits for the app, with a ping's answer behind them.
async fn waiting_with_a_ping_behind() -> (Daemon, Arc<PhoneClient>, Arc<crate::Session>) {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    daemon.stand_in.push_raw(b"one");
    daemon.stand_in.push_raw(b"two");
    within(session.reader_waits()).await;
    (daemon, phone, session)
}

/// A ping whose answer waits behind frames the app has not taken ends as
/// the connection does: the computer's close reaches it though the reader
/// waits for the app. The frames are still there, then the end.
#[tokio::test(flavor = "multi_thread")]
async fn a_ping_behind_frames_not_taken_ends_with_the_connection() {
    let (mut daemon, phone, session) = waiting_with_a_ping_behind().await;
    let ping = tokio::spawn({
        let session = session.clone();
        async move { session.ping().await }
    });
    within(daemon.stand_in.pinged.notified()).await;
    daemon.stand_in.hang_up.notify_one();
    assert_eq!(daemon.closed().await, Some(1013));
    assert!(
        matches!(
            within(ping).await.unwrap(),
            Err(PhoneError::Closed { code: 1013, .. })
        ),
        "the ping ends with the computer's close"
    );
    for text in ["one", "two"] {
        match within(session.recv()).await {
            Ok(SessionEvent::Frame { text: got }) => assert_eq!(got, text),
            other => panic!("{text}, not {other:?}"),
        }
    }
    assert!(matches!(
        within(session.recv()).await,
        Err(PhoneError::Closed { code: 1013, .. })
    ));
    phone.shutdown();
}

/// A race on such a session settles once its fresh dial fails and the old
/// connection ends, though the old session's ping waits behind frames.
#[tokio::test(flavor = "multi_thread")]
async fn a_race_settles_when_its_dial_fails_and_the_old_connection_ends() {
    let (mut daemon, phone, session) = waiting_with_a_ping_behind().await;
    *daemon.stand_in.answer.lock() = Answer::Refuse(1011, "try again");
    let race = phone.resume(session.clone(), daemon.address());
    within(daemon.stand_in.pinged.notified()).await;
    daemon.hello().await;
    daemon.stand_in.hang_up.notify_one();
    assert_eq!(daemon.closed().await, Some(1013));
    assert!(within(race.outcome()).await.is_err(), "the race settled");
    phone.shutdown();
}

/// Path changes wait for the app as one, the latest: a flood of them holds
/// nothing more than the path itself, is told once, and the next frame
/// comes after.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_path_changes_is_told_once_as_the_latest() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    for port in 1..=10_000u16 {
        session.change_path(Some(river_pilot_net::PathKind::Direct(SocketAddr::from((
            [10, 0, 0, 1],
            port,
        )))));
    }
    assert_eq!(session.events_waiting().await, 0, "nothing queued for them");
    // The latest of the flood, or a real change of the connection's paths
    // since: never one between.
    let never_between = |path: &crate::PathInfo| {
        assert!(
            !path.remote.starts_with("10.0.0.1:") || path.remote == "10.0.0.1:10000",
            "the latest, never one between: {path:?}"
        );
    };
    match within(session.recv()).await {
        Ok(SessionEvent::PathChanged { path }) => never_between(&path),
        other => panic!("the change, not {other:?}"),
    }
    let mut next = Box::pin(session.recv());
    assert!(
        at_once(&mut next).is_none(),
        "told once, and nothing more waits"
    );
    drop(next);
    daemon.stand_in.push_raw(b"after");
    let mut more = 0;
    loop {
        match within(session.recv()).await {
            Ok(SessionEvent::PathChanged { path }) => {
                never_between(&path);
                more += 1;
                assert!(more <= 2, "only real changes since");
            }
            Ok(SessionEvent::Frame { text }) => {
                assert_eq!(text, "after");
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    phone.shutdown();
}

/// Sealing a backpressured session closes the transport so no new frames arrive,
/// while letting `recv()` drain both the queued inbox frame and the frame held
/// in hand before ending with `Cancelled`.
#[tokio::test(flavor = "multi_thread")]
async fn sealing_drains_accepted_frames_before_ending_recv() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    daemon.stand_in.push_raw(b"first-accepted");
    daemon.stand_in.push_raw(b"second-held");
    within(session.reader_waits()).await;
    assert_eq!(session.frames_held(), 2);

    session.seal();
    assert!(session.is_closed());

    let mut received = Vec::new();
    loop {
        match within(session.recv()).await {
            Ok(SessionEvent::Frame { text }) => received.push(text),
            Ok(SessionEvent::PathChanged { .. } | SessionEvent::SettingsChanged { .. }) => {}
            Err(PhoneError::Cancelled) => break,
            Err(other) => panic!("expected Cancelled after draining sealed inbox, got {other:?}"),
        }
    }
    assert_eq!(received, vec!["first-accepted", "second-held"]);
    session.shutdown();
    phone.shutdown();
}

/// The phone takes no stream the computer opens: QUIC holds the computer
/// to the phone's limit of none, so its open waits for credit that never
/// comes, and all it can send is on the phone's own stream, which the
/// session bounds. The session goes on as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_computer_can_open_no_stream_to_the_phone() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    let quic = daemon
        .stand_in
        .connections
        .lock()
        .last()
        .cloned()
        .expect("the stand-in's connection");
    let mut uni = Box::pin(quic.open_uni());
    let mut bi = Box::pin(quic.open_bi());
    assert!(at_once(&mut uni).is_none(), "no one-way stream");
    assert!(at_once(&mut bi).is_none(), "no two-way stream");
    assert_eq!(quic.max_datagram_size(), None, "no datagrams");
    within(session.ping()).await.unwrap();
    phone.shutdown();
}

/// A welcome's `fallback`, the `wss://` path a build of the computer from
/// before Iroh would serve after a rollback, reaches the app apart from
/// `wss`, the path served now.
#[tokio::test(flavor = "multi_thread")]
async fn a_welcome_s_fallback_reaches_the_app_apart_from_wss() {
    let daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let pin = [7u8; 32];
    daemon.stand_in.welcome.lock().insert(
        "fallback".into(),
        serde_json::json!({
            "url": "wss://ada.tail1234.ts.net:7843/client",
            "pin": URL_SAFE_NO_PAD.encode(pin),
        }),
    );
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (_session, welcome) = welcomed(&dial).await;
    assert_eq!(
        welcome.fallback,
        Some(WssAddress {
            url: "wss://ada.tail1234.ts.net:7843/client".into(),
            pin: pin.to_vec(),
        })
    );
    assert_eq!(welcome.wss, None, "nothing is served over wss:// now");
    phone.shutdown();
}

/// A fallback the phone cannot read is none, and the welcome stands: a
/// computer's mistake there never costs the phone its session.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_fallback_is_none_and_the_welcome_stands() {
    for fallback in [
        serde_json::json!("wss://ada.tail1234.ts.net:7843/client"),
        serde_json::json!({"url": 7843, "pin": "cGlu"}),
        serde_json::json!({"url": "wss://ada.tail1234.ts.net:7843/client"}),
        serde_json::json!({"url": "wss://ada.tail1234.ts.net:7843/client", "pin": "not base64!"}),
    ] {
        let daemon = Daemon::new(Answer::Welcome {
            transport_known: true,
        })
        .await;
        daemon
            .stand_in
            .welcome
            .lock()
            .insert("fallback".into(), fallback.clone());
        let phone = client(CountingSigner::new());
        let dial = phone.connect(daemon.address(), None);
        let (_session, welcome) = welcomed(&dial).await;
        assert_eq!(welcome.fallback, None, "{fallback}");
        phone.shutdown();
    }
}

/// Switching a reused `PhoneClient` from a custom lookup URL (e.g. a QR
/// hint) to `Lookup::None` stops all further lookup traffic to that server.
#[tokio::test(flavor = "multi_thread")]
async fn switching_lookup_to_none_stops_all_lookup_traffic() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hit_notify = Arc::new(tokio::sync::Notify::new());
    let hits_task = hits.clone();
    let notify_task = hit_notify.clone();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            hits_task.fetch_add(1, Ordering::SeqCst);
            notify_task.notify_waiters();
            drop(stream);
        }
    });

    let phone = client(CountingSigner::new());
    within(phone.bound()).await;
    // Dial 1 uses a custom lookup server on loopback; it must hit it.
    let first = DaemonAddress {
        endpoint_id: SecretKey::generate().public().to_string(),
        relays: Vec::new(),
        lookup: Lookup::Custom {
            url: format!("https://127.0.0.1:{port}/pkarr"),
        },
        addrs: Vec::new(),
    };
    let dial1 = phone.connect(first, None);
    let notified = hit_notify.notified();
    tokio::pin!(notified);
    if hits.load(Ordering::SeqCst) == 0 {
        within(notified).await;
    }
    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "custom lookup resolver must contact the loopback listener"
    );
    dial1.cancel();
    let _ = within(dial1.next()).await;
    drop(dial1);

    // Switch to Lookup::None on the same PhoneClient and dial a new peer
    // directly through connect() — zero traffic may reach the earlier server.
    let before = hits.load(Ordering::SeqCst);
    let second = DaemonAddress {
        endpoint_id: SecretKey::generate().public().to_string(),
        relays: Vec::new(),
        lookup: Lookup::None,
        addrs: Vec::new(),
    };
    let dial2 = phone.connect(second, None);
    let result = within(dial2.next()).await;
    assert!(result.is_err(), "no addrs, relays, or lookup must fail");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        before,
        "Lookup::None must send zero lookup traffic to the earlier server"
    );

    phone.shutdown();
    server.abort();
}

/// Cancelling a dial mid-`prepare()` must not leave the endpoint's relay map
/// out of sync with what a subsequent dial expects.
#[tokio::test(flavor = "multi_thread")]
async fn cancelling_prepare_mid_way_does_not_desync_the_relay_map() {
    let phone = client(CountingSigner::new());
    within(phone.bound()).await;
    let addr = |relay: &str| DaemonAddress {
        endpoint_id: SecretKey::generate().public().to_string(),
        relays: vec![relay.to_owned()],
        lookup: Lookup::None,
        addrs: Vec::new(),
    };
    let addr_a = addr("https://a.example/");
    let addr_b = addr("https://b.example/");

    phone.prepare_for(&addr_a).await;
    assert!(phone.endpoint_has_relay("https://a.example/").await);

    // Start preparing relay B, pause right after relay A was removed, and
    // cancel the caller's future mid-prepare.
    let (reached, resume) = phone.pause_next_prepare();
    let phone_task = phone.clone();
    let addr_b_task = addr_b.clone();
    let caller = tokio::spawn(async move {
        phone_task.start_prepare_for(&addr_b_task).await.await;
    });
    within(reached.notified()).await;
    caller.abort();
    let _ = caller.await;
    resume.notify_one();

    // Now prepare relay A again: it must actually be present on the endpoint.
    let (relays, _) = phone.prepare_for(&addr_a).await;
    let urls: Vec<String> = relays.iter().map(ToString::to_string).collect();
    assert_eq!(urls, vec!["https://a.example/".to_owned()]);
    assert!(
        phone.endpoint_has_relay("https://a.example/").await,
        "relay A must be present after an earlier prepare was cancelled mid-way"
    );
    assert!(
        !phone.endpoint_has_relay("https://b.example/").await,
        "relay B must not remain on the endpoint"
    );
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_only_dial_rejects_awaiting_approval() {
    let daemon = Daemon::new(Answer::Pair).await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    match within(dial.next()).await {
        Err(PhoneError::Protocol { .. }) => {}
        Ok(_) => panic!("key-only dial must reject AwaitingApproval"),
        Err(other) => panic!("expected Protocol error, got {other:?}"),
    }
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_dial_rejects_a_second_awaiting_approval() {
    let daemon = Daemon::new(Answer::PairThenDuplicate).await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(
        daemon.address(),
        Some(PairingClaim {
            code: "c0de".into(),
            name: "Ada's iPhone".into(),
        }),
    );
    assert!(matches!(
        within(dial.next()).await,
        Ok(DialEvent::AwaitingApproval { .. })
    ));
    match within(dial.next()).await {
        Err(PhoneError::Protocol { .. }) => {}
        Ok(_) => panic!("second AwaitingApproval must be rejected"),
        Err(other) => panic!("expected Protocol error, got {other:?}"),
    }
    phone.shutdown();
}

#[test]
fn frame_limit_caps_to_a_quarter_of_32_bit_address_space() {
    use crate::dial::frame_limit_for;
    let sixteen_gib = 16u64 * 1024 * 1024 * 1024;
    let limit = frame_limit_for(Some(sixteen_gib), u64::from(u32::MAX));
    assert_eq!(limit, (u32::MAX / 4) as usize);
    assert!(limit < u32::MAX as usize, "must never disable cap to MAX");
    assert_eq!(
        frame_limit_for(Some(8u64 * 1024 * 1024 * 1024), u64::MAX),
        2 * 1024 * 1024 * 1024
    );
    assert_eq!(frame_limit_for(None, u64::MAX), usize::MAX);
}

#[tokio::test(flavor = "multi_thread")]
async fn welcome_and_settings_changed_sanitize_relays_and_addrs() {
    let daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    {
        let mut extra = daemon.stand_in.welcome.lock();
        extra.insert(
            "relays".into(),
            serde_json::json!([
                "http://insecure.example/",
                "not a url",
                "https://a.example",
                "https://a.example/",
                "https://b.example/",
            ]),
        );
        extra.insert(
            "addrs".into(),
            serde_json::json!([
                "not-an-addr",
                "example.com:443",
                "10.0.0.1:4433",
                "10.0.0.1:4433",
                "[::1]:4433",
            ]),
        );
    }
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, welcome) = welcomed(&dial).await;
    assert_eq!(
        welcome.relays,
        vec![
            "https://a.example/".to_owned(),
            "https://b.example/".to_owned(),
        ]
    );
    assert_eq!(
        welcome.addrs,
        vec!["10.0.0.1:4433".to_owned(), "[::1]:4433".to_owned()]
    );
    // Persisting and redialling the sanitized Welcome address must succeed.
    DaemonAddress {
        endpoint_id: daemon.endpoint.id().to_string(),
        relays: welcome.relays.clone(),
        lookup: welcome.lookup.clone(),
        addrs: welcome.addrs.clone(),
    }
    .check()
    .expect("sanitized Welcome address is dialable");

    // Same for SettingsChanged pushed mid-session.
    daemon.stand_in.push(&DaemonControl::Settings {
        relays: vec![
            "ftp://bad.example/".into(),
            "https://c.example".into(),
            "https://c.example/".into(),
            "http://plain.example/".into(),
        ],
        lookup: "none".into(),
        addrs: vec![
            "garbage".into(),
            "192.168.1.2:9000".into(),
            "192.168.1.2:9000".into(),
        ],
    });
    loop {
        match within(session.recv()).await.unwrap() {
            SessionEvent::SettingsChanged {
                relays,
                lookup,
                addrs,
            } => {
                assert_eq!(relays, vec!["https://c.example/".to_owned()]);
                assert_eq!(addrs, vec!["192.168.1.2:9000".to_owned()]);
                DaemonAddress {
                    endpoint_id: daemon.endpoint.id().to_string(),
                    relays,
                    lookup,
                    addrs,
                }
                .check()
                .expect("sanitized SettingsChanged address is dialable");
                break;
            }
            SessionEvent::PathChanged { .. } => continue,
            other => panic!("unexpected event {other:?}"),
        }
    }
    phone.shutdown();
}

/// A client's shutdown closes what each dial and session holds at once,
/// before it returns: a pairing waiting for Allow says the phone cancelled,
/// rather than a plain drop the computer keeps the pairing for.
#[tokio::test]
async fn a_shutdown_closes_every_connection_at_once_and_a_waiting_pairing_says_cancelled() {
    let mut daemon = Daemon::new(Answer::Pair).await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(
        daemon.address(),
        Some(PairingClaim {
            code: "c0de".into(),
            name: "Ada's iPhone".into(),
        }),
    );
    assert!(matches!(
        within(dial.next()).await,
        Ok(DialEvent::AwaitingApproval { .. })
    ));
    daemon.hello().await;
    assert!(dial.holds_something());
    phone.shutdown();
    // Nothing has run since: this thread is the runtime's only one.
    assert!(!dial.holds_something(), "closed by the shutdown itself");
    assert_eq!(
        daemon.closed().await,
        Some(CloseCode::CANCELLED.get()),
        "the pairing ends as the phone's cancel"
    );
}

#[tokio::test]
async fn a_shutdown_closes_a_session_at_once() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    assert!(!session.is_closed());
    phone.shutdown();
    assert!(session.is_closed(), "closed by the shutdown itself");
    // The connection itself, not only the session's own end: the computer
    // hears the close at once rather than when the endpoint goes.
    assert!(
        session.connection().close_reason().is_some(),
        "the shutdown closed the connection itself"
    );
}

/// The computer ends its stream before it closes for a restart: the phone
/// hears what came last, then the close's own reason, never a lost
/// connection, so it comes back at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_the_computer_ended_is_heard_to_its_close() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    daemon.stand_in.push(&DaemonControl::Settings {
        relays: Vec::new(),
        lookup: "none".into(),
        addrs: Vec::new(),
    });
    daemon.stand_in.push_raw(&[]);
    let mut heard = false;
    let end = loop {
        match within(session.recv()).await {
            Ok(SessionEvent::SettingsChanged { .. }) => heard = true,
            Ok(_) => {}
            Err(error) => break error,
        }
    };
    assert!(heard, "what came last is heard");
    assert!(
        matches!(end, PhoneError::Closed { code: 4006, .. }),
        "then the close's reason: {end:?}"
    );
    assert!(
        matches!(
            within(session.send("after".into())).await,
            Err(PhoneError::Closed { code: 4006, .. })
        ),
        "and every call after says it too"
    );
}

/// This phone closing a session's connection without the session's own
/// end, as its endpoint does going away: the reader's end follows
/// `end_of`'s rule, so the app hears a lost connection, never its own
/// cancel.
#[tokio::test(flavor = "multi_thread")]
async fn a_close_on_this_side_without_the_sessions_end_reads_as_unreachable() {
    let mut daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (session, _) = welcomed(&dial).await;
    daemon.hello().await;
    session.connection().close(0u32.into(), b"gone");
    let ended = tokio::time::timeout(WAIT, async {
        loop {
            match session.recv().await {
                Ok(SessionEvent::PathChanged { .. }) => {}
                other => break other,
            }
        }
    })
    .await
    .expect("the session ends");
    assert!(
        matches!(ended, Err(PhoneError::Unreachable { .. })),
        "{ended:?}"
    );
    let ping = session.ping().await;
    assert!(
        matches!(ping, Err(PhoneError::Unreachable { .. })),
        "{ping:?}"
    );
}

/// A pin is 32 bytes: a welcome's `wss` or `fallback` whose pin has
/// another length is none, and the welcome stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_pin_of_another_length_is_no_path() {
    for length in [0usize, 31, 33] {
        let daemon = Daemon::new(Answer::Welcome {
            transport_known: true,
        })
        .await;
        let pin = URL_SAFE_NO_PAD.encode(vec![7u8; length]);
        for field in ["wss", "fallback"] {
            daemon.stand_in.welcome.lock().insert(
                field.into(),
                serde_json::json!({"url": "wss://ada.tail1234.ts.net:7843/client", "pin": pin}),
            );
        }
        let phone = client(CountingSigner::new());
        let dial = phone.connect(daemon.address(), None);
        let (_session, welcome) = welcomed(&dial).await;
        assert_eq!(welcome.wss, None, "a {length}-byte pin");
        assert_eq!(welcome.fallback, None, "a {length}-byte pin");
        phone.shutdown();
    }
    let daemon = Daemon::new(Answer::Welcome {
        transport_known: true,
    })
    .await;
    daemon.stand_in.welcome.lock().insert(
        "wss".into(),
        serde_json::json!({"url": "wss://192.168.1.5:8722/client", "pin": URL_SAFE_NO_PAD.encode([7u8; 32])}),
    );
    let phone = client(CountingSigner::new());
    let dial = phone.connect(daemon.address(), None);
    let (_session, welcome) = welcomed(&dial).await;
    assert_eq!(
        welcome.wss.map(|wss| wss.pin.len()),
        Some(32),
        "32 bytes is a pin"
    );
    phone.shutdown();
}
