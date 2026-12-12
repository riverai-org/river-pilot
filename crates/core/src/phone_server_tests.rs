use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use river_pilot_relay_protocol::{
    HostInfo, PROTOCOL,
    direct::{
        CLOSE_BAD_HELLO, CLOSE_CODE_REFUSED, CLOSE_NOT_PAIRED, CLOSE_OFF, DIRECT_PROTOCOL,
        DaemonFrame, NONCE_BYTES,
    },
};
use serde_json::{Value, json};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::rustls::{
    self, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderValue},
};

use crate::{
    app::Core,
    phone_feed::Feed,
    phone_identity::Identity,
    phone_pairing::Offers,
    phone_pairing_tests::{Phone, claim},
    phone_server::{
        CallProbe, DEVICE_SOCKETS, Hangup, SOURCE_HANDSHAKES, STRIKES, Server, Sockets,
    },
    projector_tests::core,
};

pub(crate) const WAIT: Duration = Duration::from_secs(30);
const MIB: usize = 1024 * 1024;

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A daemon serving phones on a loopback port.
struct Daemon {
    _root: tempfile::TempDir,
    core: Core,
    identity: Arc<Identity>,
    offers: Arc<Offers>,
    sockets: Arc<Sockets>,
    /// This daemon's own feed, so no other test's events reach its phones.
    feed: Arc<Feed>,
    server: Arc<Server>,
    address: SocketAddr,
    accept: tokio::task::JoinHandle<()>,
    /// Declared last so `Daemon::drop` aborts `accept` and every other field
    /// drops before the process-global phone test lock is released.
    _phone_guard: crate::phones::PhoneTestGuard,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

async fn daemon(step_timeout: Duration) -> Result<Daemon> {
    daemon_with(step_timeout, None).await
}

/// `daemon`, whose sends to a phone may stall only `send_timeout`.
async fn daemon_with(step_timeout: Duration, send_timeout: Option<Duration>) -> Result<Daemon> {
    daemon_configured(step_timeout, |server| {
        if let Some(send_timeout) = send_timeout {
            server.send_timeout = send_timeout;
        }
    })
    .await
}

/// `daemon`, its server set up by `configure` before it listens.
async fn daemon_configured(
    step_timeout: Duration,
    configure: impl FnOnce(&mut Server),
) -> Result<Daemon> {
    let phone_guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    crate::phones::own_core_for_test(&core);
    let identity = Arc::new(Identity::load_or_create(root.path())?);
    let offers = Arc::new(Offers::default());
    // The daemon's own list, which a revocation hangs up on.
    let sockets = crate::phones::sockets();
    let host = HostInfo {
        id: core.state.host.clone(),
        name: "Ada's Mac".into(),
        protocol: PROTOCOL,
        version: "test".into(),
    };
    let feed = Arc::new(Feed::new());
    let mut server = Server::new(
        core.clone(),
        identity.clone(),
        host,
        offers.clone(),
        sockets.clone(),
        feed.clone(),
    )?;
    server.step_timeout = step_timeout;
    configure(&mut server);
    let server = Arc::new(server);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let accept = tokio::spawn(server.clone().accept(listener));
    Ok(Daemon {
        _root: root,
        core,
        identity,
        offers,
        sockets,
        feed,
        server,
        address,
        accept,
        _phone_guard: phone_guard,
    })
}

/// Accepts exactly the daemon's certificate, as a phone that pinned its
/// key does; names and dates are not checked.
#[derive(Debug)]
struct Pinned {
    certificate: Vec<u8>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.certificate.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("not the pinned certificate".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Opens a socket to a daemon at `address` that pins `certificate`, as a
/// phone app from before Iroh does.
pub(crate) async fn open_pinned(
    address: SocketAddr,
    certificate: &[u8],
    path: &str,
    origin: Option<&str>,
) -> Result<Socket> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned {
            certificate: certificate.to_vec(),
            provider,
        }))
        .with_no_client_auth();
    let mut request = format!("wss://{address}{path}").into_client_request()?;
    if let Some(origin) = origin {
        request
            .headers_mut()
            .insert("Origin", HeaderValue::from_str(origin)?);
    }
    let stream = TcpStream::connect(address).await?;
    let (socket, _) = timeout(
        WAIT,
        client_async_tls_with_config(
            request,
            stream,
            None,
            Some(Connector::Rustls(Arc::new(config))),
        ),
    )
    .await
    .context("connecting timed out")??;
    Ok(socket)
}

impl Daemon {
    async fn open_at(&self, path: &str, origin: Option<&str>) -> Result<Socket> {
        open_pinned(self.address, self.identity.certificate(), path, origin).await
    }

    async fn open(&self) -> Result<Socket> {
        self.open_at("/client", None).await
    }

    /// Opens a socket and answers its challenge with `phone`'s hello.
    async fn hello(&self, phone: &Phone, code: Option<&str>) -> Result<Socket> {
        let mut socket = self.open().await?;
        let nonce = challenge(&mut socket).await?;
        let hello = phone.hello(
            &nonce,
            Some(self.identity.pin()),
            code.and_then(|code| claim(code, "Ada's iPhone")),
        )?;
        send(&mut socket, &serde_json::to_value(hello)?).await?;
        Ok(socket)
    }

    /// Pairs `phone` as one paired over this path before the update, and
    /// returns its admitted socket: only phones paired then use it.
    async fn pair(&self, phone: &Phone) -> Result<Socket> {
        self.register(phone)?;
        let mut socket = self.hello(phone, None).await?;
        welcomed(&mut socket).await?;
        Ok(socket)
    }

    /// Writes `phone`'s row, as the pairing over this path did before the
    /// update; returns it.
    fn register(&self, phone: &Phone) -> Result<crate::phone_pairing::PairedPhone> {
        let row = crate::phone_pairing::PairedPhone {
            id: phone.id(),
            name: "Ada's iPhone".into(),
            platform: river_pilot_relay_protocol::direct::Platform::Ios,
            public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
            paired_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            ..Default::default()
        };
        self.core.state.store.lock().pair_phone(&row)?;
        Ok(row)
    }
}

pub(crate) async fn send(socket: &mut Socket, frame: &Value) -> Result<()> {
    socket.send(Message::Text(frame.to_string().into())).await?;
    Ok(())
}

/// The next text frame, or an error naming the close the socket got.
pub(crate) async fn next(socket: &mut Socket) -> Result<Value> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let message = tokio::time::timeout_at(deadline, socket.next())
            .await
            .context("no frame came")?
            .context("the socket ended")??;
        match message {
            Message::Text(text) => return Ok(serde_json::from_str(&text)?),
            Message::Close(frame) => bail!("closed: {frame:?}"),
            _ => {}
        }
    }
}

pub(crate) async fn challenge(socket: &mut Socket) -> Result<[u8; NONCE_BYTES]> {
    let frame: DaemonFrame = serde_json::from_value(next(socket).await?)?;
    let DaemonFrame::Challenge { protocol, nonce } = frame else {
        bail!("expected a challenge, got {frame:?}");
    };
    assert_eq!(protocol, DIRECT_PROTOCOL);
    let nonce = URL_SAFE_NO_PAD.decode(nonce)?;
    nonce
        .try_into()
        .map_err(|_| anyhow::anyhow!("a nonce of another length"))
}

async fn welcomed(socket: &mut Socket) -> Result<()> {
    let welcome = next(socket).await?;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    let hosts = next(socket).await?;
    assert_eq!(hosts["type"], "hosts", "{hosts}");
    assert_eq!(hosts["hosts"][0]["name"], "Ada's Mac", "{hosts}");
    Ok(())
}

/// The close code and reason the socket ends with; any text frame before
/// it fails the test.
pub(crate) async fn refused(socket: &mut Socket) -> Result<(u16, String)> {
    // One deadline for the whole wait: the daemon's pings would otherwise
    // keep a socket it never closes going for ever.
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let message = tokio::time::timeout_at(deadline, socket.next())
            .await
            .context("the daemon never closed the socket")?;
        match message {
            Some(Ok(Message::Close(Some(frame)))) => {
                return Ok((u16::from(frame.code), frame.reason.to_string()));
            }
            Some(Ok(Message::Text(text))) => bail!("heard {text} before the close"),
            Some(Ok(_)) => {}
            Some(Err(error)) => bail!("the socket failed before a close: {error}"),
            None => bail!("the socket ended without a close"),
        }
    }
}

/// Calls `call` and waits for its answer, skipping events.
async fn call(socket: &mut Socket, host: &str, id: u64, call: &str, args: Value) -> Result<Value> {
    send(
        socket,
        &json!({"type": "call", "host": host, "id": id, "call": call, "args": args}),
    )
    .await?;
    loop {
        let frame = next(socket).await?;
        if matches!(frame["type"].as_str(), Some("result" | "error")) && frame["id"] == id {
            return Ok(frame);
        }
    }
}

#[tokio::test]
async fn a_phone_pairs_then_reconnects_with_its_key_and_its_calls_are_answered() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let phone = Phone::new()?;
    let host = daemon.core.state.host.clone();
    let mut socket = daemon.pair(&phone).await?;
    let paired = daemon.core.state.store.lock().paired_phones()?;
    assert_eq!(paired.len(), 1);
    assert_eq!(paired[0].id, phone.id());
    assert_eq!(daemon.sockets.devices(), [phone.id()]);

    let snapshot = call(&mut socket, &host, 1, "snapshot", json!({})).await?;
    assert_eq!(snapshot["type"], "result", "{snapshot}");
    assert_eq!(snapshot["host"], json!(host));
    assert!(snapshot["result"]["threads"].is_array(), "{snapshot}");

    let elsewhere = call(&mut socket, "another-host", 2, "snapshot", json!({})).await?;
    assert_eq!(
        elsewhere["type"], "error",
        "a call for a host it does not serve"
    );
    socket.close(None).await?;

    let mut again = daemon.hello(&phone, None).await?;
    welcomed(&mut again).await?;
    let snapshot = call(&mut again, &host, 3, "snapshot", json!({})).await?;
    assert_eq!(snapshot["type"], "result", "{snapshot}");
    Ok(())
}

#[tokio::test]
async fn an_unpaired_phone_hears_only_a_challenge_and_a_refusal() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let mut socket = daemon.hello(&Phone::new()?, None).await?;
    let (code, reason) = refused(&mut socket).await?;
    assert_eq!(code, CLOSE_NOT_PAIRED, "{reason}");
    assert!(daemon.core.state.store.lock().paired_phones()?.is_empty());

    // New phones pair over Iroh: every claim here is refused, a good
    // code's too, and pairs nothing.
    let offer = daemon.offers.open()?;
    for code in ["bm90IHRoZSBjb2Rl", offer.code.as_str()] {
        let mut socket = daemon.hello(&Phone::new()?, Some(code)).await?;
        let (code, reason) = refused(&mut socket).await?;
        assert_eq!(code, CLOSE_CODE_REFUSED, "{reason}");
        assert!(reason.contains("Update the River Pilot app"), "{reason}");
    }
    assert!(daemon.core.state.store.lock().paired_phones()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_hello_replayed_on_another_socket_is_refused() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let phone = Phone::new()?;
    drop(daemon.pair(&phone).await?);

    let mut first = daemon.open().await?;
    let nonce = challenge(&mut first).await?;
    let recorded = phone.hello(&nonce, Some(daemon.identity.pin()), None)?;
    let mut second = daemon.open().await?;
    challenge(&mut second).await?;
    send(&mut second, &serde_json::to_value(&recorded)?).await?;
    let (code, reason) = refused(&mut second).await?;
    assert_eq!(code, CLOSE_BAD_HELLO, "{reason}");

    send(&mut first, &serde_json::to_value(&recorded)?).await?;
    welcomed(&mut first).await?;
    Ok(())
}

#[tokio::test]
async fn a_revoked_phone_is_cut_off_at_once_and_refused_after() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let phone = Phone::new()?;
    let kept = Phone::new()?;
    let mut socket = daemon.pair(&phone).await?;
    let mut other = daemon.pair(&kept).await?;

    let revoked = std::time::Instant::now();
    assert!(crate::phones::revoke(&daemon.core, &phone.id())?);
    let (code, reason) = refused(&mut socket).await?;
    assert_eq!(code, CLOSE_NOT_PAIRED);
    assert!(reason.contains("removed"), "{reason}");
    assert!(
        revoked.elapsed() < Duration::from_secs(5),
        "cut off at once, not at the next ping: {:?}",
        revoked.elapsed()
    );

    let mut again = daemon.hello(&phone, None).await?;
    let (code, _) = refused(&mut again).await?;
    assert_eq!(code, CLOSE_NOT_PAIRED, "a removed phone stays out");

    let host = daemon.core.state.host.clone();
    let answer = call(&mut other, &host, 1, "snapshot", json!({})).await?;
    assert_eq!(answer["type"], "result", "the other phone stays connected");
    Ok(())
}

#[tokio::test]
async fn a_phone_that_forgets_this_river_pilot_unpairs_itself() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let phone = Phone::new()?;
    let mut socket = daemon.pair(&phone).await?;
    let host = daemon.core.state.host.clone();
    send(
        &mut socket,
        &json!({"type": "call", "host": host, "id": 1, "call": "unpair", "args": {}}),
    )
    .await?;
    let deadline = tokio::time::Instant::now() + WAIT;
    let (code, _) = loop {
        match tokio::time::timeout_at(deadline, socket.next()).await? {
            Some(Ok(Message::Close(Some(frame)))) => {
                break (u16::from(frame.code), frame.reason.to_string());
            }
            Some(Ok(_)) => {}
            other => bail!("the socket ended without a close: {other:?}"),
        }
    };
    assert_eq!(code, CLOSE_NOT_PAIRED);
    assert!(daemon.core.state.store.lock().paired_phones()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_call_sent_before_the_hello_is_refused_unanswered() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let mut socket = daemon.open().await?;
    challenge(&mut socket).await?;
    send(
        &mut socket,
        &json!({"type": "call", "host": daemon.core.state.host, "id": 1, "call": "snapshot", "args": {}}),
    )
    .await?;
    let (code, _) = refused(&mut socket).await?;
    assert_eq!(code, CLOSE_BAD_HELLO);
    Ok(())
}

#[tokio::test]
async fn an_admitted_phone_sends_frames_of_any_size() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let mut socket = daemon.pair(&Phone::new()?).await?;
    let host = daemon.core.state.host.clone();
    // A call the size of a large paste: three times what a socket may send
    // before it is admitted.
    let padding = "x".repeat(3 * MIB);
    let answer = call(
        &mut socket,
        &host,
        1,
        "snapshot",
        json!({"padding": padding}),
    )
    .await?;
    assert_eq!(answer["type"], "result", "{}", answer["error"]);
    Ok(())
}

#[tokio::test]
async fn a_socket_not_yet_admitted_cannot_send_more_than_a_hello() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let offer = daemon.offers.open()?;
    let mut socket = daemon.open().await?;
    let nonce = challenge(&mut socket).await?;
    // A good hello with a good code, too large only for its name.
    let hello = Phone::new()?.hello(
        &nonce,
        Some(daemon.identity.pin()),
        claim(&offer.code, &"x".repeat(3 * MIB)),
    )?;
    let (mut sink, mut stream) = socket.split();
    let sending = tokio::spawn(async move {
        let text = serde_json::to_string(&hello)?;
        sink.send(Message::Text(text.into())).await?;
        anyhow::Ok(())
    });
    // The daemon stops reading at its limit and refuses the socket: the
    // phone hears the refusal, or a reset if it was still sending.
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match tokio::time::timeout_at(deadline, stream.next())
            .await
            .context("the daemon never ended the socket")?
        {
            Some(Ok(Message::Text(text))) => bail!("an oversized hello was read: {text}"),
            Some(Ok(Message::Close(frame))) => {
                if let Some(frame) = frame {
                    assert_eq!(u16::from(frame.code), CLOSE_BAD_HELLO, "{frame:?}");
                }
                break;
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => break,
        }
    }
    let _ = timeout(WAIT, sending).await?;
    assert!(daemon.core.state.store.lock().paired_phones()?.is_empty());
    // The daemon goes on serving: a phone paired before gets in.
    drop(offer);
    drop(daemon.pair(&Phone::new()?).await?);
    Ok(())
}

#[tokio::test]
async fn an_admitted_phone_sends_messages_of_any_size_in_any_number_of_frames() -> Result<()> {
    use tokio_tungstenite::tungstenite::protocol::frame::{
        Frame,
        coding::{Data, OpCode},
    };
    let daemon = daemon(WAIT).await?;
    let mut socket = daemon.pair(&Phone::new()?).await?;
    let host = daemon.core.state.host.clone();
    // One call of three mebibytes, in frames of half a mebibyte: each frame
    // is one a socket could send before it was admitted, the message is not.
    let text = json!({"type": "call", "host": host, "id": 1, "call": "snapshot", "args": {"padding": "x".repeat(3 * MIB)}})
        .to_string();
    let chunks: Vec<&[u8]> = text.as_bytes().chunks(MIB / 2).collect();
    for (n, chunk) in chunks.iter().enumerate() {
        let opcode = OpCode::Data(if n == 0 { Data::Text } else { Data::Continue });
        let frame = Frame::message(chunk.to_vec(), opcode, n == chunks.len() - 1);
        socket.send(Message::Frame(frame)).await?;
    }
    let answer = loop {
        let frame = next(&mut socket).await?;
        if matches!(frame["type"].as_str(), Some("result" | "error")) {
            break frame;
        }
    };
    assert_eq!(answer["type"], "result", "{}", answer["error"]);
    // The socket goes on as before.
    let answer = call(&mut socket, &host, 2, "snapshot", json!({})).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    Ok(())
}

/// What an admitted phone may announce is what this machine can hold.
#[tokio::test]
async fn an_admitted_phone_may_announce_what_this_machine_can_hold() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    assert_eq!(daemon.server.message_limit, crate::machine_memory::share());
    Ok(())
}

/// A frame an admitted phone announces past what this machine can hold
/// ends that phone's connection at once, without the daemon trying to
/// allocate it. Every other phone, and the daemon, go on. The machine
/// "holds" 64 MiB here, so the test does not depend on the test machine's
/// memory; the frame announces 2^40 bytes.
#[tokio::test]
async fn an_admitted_phone_announcing_more_than_this_machine_holds_loses_only_its_connection()
-> Result<()> {
    use tokio::io::AsyncWriteExt;
    let daemon = daemon_configured(WAIT, |server| server.message_limit = 64 * MIB).await?;
    let host = daemon.core.state.host.clone();
    let mut careless = daemon.pair(&Phone::new()?).await?;
    let mut other = daemon.pair(&Phone::new()?).await?;
    let answer = call(&mut careless, &host, 1, "snapshot", json!({})).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    // The header of a masked text frame of 2^40 bytes, and none of them.
    let mut header = vec![0x81, 0x80 | 127];
    header.extend_from_slice(&(1u64 << 40).to_be_bytes());
    header.extend_from_slice(&[1, 2, 3, 4]);
    let raw = careless.get_mut();
    raw.write_all(&header).await?;
    raw.flush().await?;
    let sent = std::time::Instant::now();
    loop {
        match timeout(Duration::from_secs(5), careless.next())
            .await
            .context("the daemon did not end the connection at once")?
        {
            Some(Ok(Message::Close(_)) | Err(_)) | None => break,
            Some(Ok(_)) => {}
        }
    }
    assert!(
        sent.elapsed() < Duration::from_secs(5),
        "{:?}",
        sent.elapsed()
    );
    // The other phone is still served, and the daemon takes a new one.
    let answer = call(&mut other, &host, 1, "snapshot", json!({})).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    let mut third = daemon.pair(&Phone::new()?).await?;
    let answer = call(&mut third, &host, 1, "snapshot", json!({})).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    Ok(())
}

/// A message sent in frames that together pass what this machine can hold
/// ends that connection too; anything smaller is taken. Here the machine
/// "holds" 4 MiB, so a 3 MiB call is answered and a 5 MiB one is not.
#[tokio::test]
async fn an_admitted_phones_message_past_what_this_machine_holds_ends_its_connection() -> Result<()>
{
    use tokio_tungstenite::tungstenite::protocol::frame::{
        Frame,
        coding::{Data, OpCode},
    };
    let daemon = daemon_configured(WAIT, |server| server.message_limit = 4 * MIB).await?;
    let host = daemon.core.state.host.clone();
    let mut socket = daemon.pair(&Phone::new()?).await?;
    let answer = call(
        &mut socket,
        &host,
        1,
        "snapshot",
        json!({"padding": "x".repeat(3 * MIB)}),
    )
    .await?;
    assert_eq!(answer["type"], "result", "{}", answer["error"]);
    let text = json!({"type": "call", "host": host, "id": 2, "call": "snapshot", "args": {"padding": "x".repeat(5 * MIB)}})
        .to_string();
    let chunks: Vec<&[u8]> = text.as_bytes().chunks(MIB / 2).collect();
    for (n, chunk) in chunks.iter().enumerate() {
        let opcode = OpCode::Data(if n == 0 { Data::Text } else { Data::Continue });
        let frame = Frame::message(chunk.to_vec(), opcode, n == chunks.len() - 1);
        if socket.send(Message::Frame(frame)).await.is_err() {
            break;
        }
    }
    loop {
        match timeout(Duration::from_secs(5), socket.next())
            .await
            .context("the daemon did not end the connection")?
        {
            Some(Ok(Message::Text(text))) if text.contains("\"id\":2") => {
                bail!("the 5 MiB call was answered: {text}")
            }
            Some(Ok(Message::Close(_)) | Err(_)) | None => break,
            Some(Ok(_)) => {}
        }
    }
    let mut other = daemon.pair(&Phone::new()?).await?;
    let answer = call(&mut other, &host, 1, "snapshot", json!({})).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_frame_announcing_a_huge_length_before_the_hello_is_refused_at_once() -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let daemon = daemon(WAIT).await?;
    let mut socket = daemon.open().await?;
    challenge(&mut socket).await?;
    // The header of a masked text frame of 2^40 bytes, and none of them.
    let mut header = vec![0x81, 0x80 | 127];
    header.extend_from_slice(&(1u64 << 40).to_be_bytes());
    header.extend_from_slice(&[1, 2, 3, 4]);
    let raw = socket.get_mut();
    raw.write_all(&header).await?;
    raw.flush().await?;
    let sent = std::time::Instant::now();
    loop {
        match timeout(Duration::from_secs(5), socket.next())
            .await
            .context("the daemon did not end the socket at once")?
        {
            Some(Ok(Message::Text(text))) => bail!("heard {text} after a huge frame's header"),
            Some(Ok(Message::Close(frame))) => {
                if let Some(frame) = frame {
                    assert_eq!(u16::from(frame.code), CLOSE_BAD_HELLO, "{frame:?}");
                }
                break;
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => break,
        }
    }
    assert!(
        sent.elapsed() < Duration::from_secs(5),
        "{:?}",
        sent.elapsed()
    );
    // The daemon is still up, and serves a phone.
    let mut other = daemon.pair(&Phone::new()?).await?;
    let host = daemon.core.state.host.clone();
    let answer = call(&mut other, &host, 1, "snapshot", json!({})).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_socket_not_yet_admitted_cannot_send_a_large_hello_in_small_frames() -> Result<()> {
    use tokio_tungstenite::tungstenite::protocol::frame::{
        Frame,
        coding::{Data, OpCode},
    };
    let daemon = daemon(WAIT).await?;
    let offer = daemon.offers.open()?;
    let mut socket = daemon.open().await?;
    let nonce = challenge(&mut socket).await?;
    // A good hello with a good code, too large only for its name, in
    // frames of 64 KiB.
    let hello = Phone::new()?.hello(
        &nonce,
        Some(daemon.identity.pin()),
        claim(&offer.code, &"x".repeat(3 * MIB)),
    )?;
    let (mut sink, mut stream) = socket.split();
    let sending = tokio::spawn(async move {
        let text = serde_json::to_string(&hello)?;
        let chunks: Vec<&[u8]> = text.as_bytes().chunks(64 * 1024).collect();
        for (n, chunk) in chunks.iter().enumerate() {
            let opcode = OpCode::Data(if n == 0 { Data::Text } else { Data::Continue });
            let frame = Frame::message(chunk.to_vec(), opcode, n == chunks.len() - 1);
            sink.send(Message::Frame(frame)).await?;
        }
        anyhow::Ok(())
    });
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match tokio::time::timeout_at(deadline, stream.next())
            .await
            .context("the daemon never ended the socket")?
        {
            Some(Ok(Message::Text(text))) => bail!("an oversized hello was read: {text}"),
            Some(Ok(Message::Close(frame))) => {
                if let Some(frame) = frame {
                    assert_eq!(u16::from(frame.code), CLOSE_BAD_HELLO, "{frame:?}");
                }
                break;
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => break,
        }
    }
    let _ = timeout(WAIT, sending).await?;
    assert!(daemon.core.state.store.lock().paired_phones()?.is_empty());
    drop(offer);
    drop(daemon.pair(&Phone::new()?).await?);
    Ok(())
}

#[tokio::test]
async fn a_socket_not_yet_admitted_cannot_send_more_than_a_hello_in_small_frames() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let offer = daemon.offers.open()?;
    let mut socket = daemon.open().await?;
    let nonce = challenge(&mut socket).await?;
    let hello = Phone::new()?.hello(
        &nonce,
        Some(daemon.identity.pin()),
        claim(&offer.code, "Ada's iPhone"),
    )?;
    let (mut sink, mut stream) = socket.split();
    // More than a mebibyte of pings, each as small as a frame gets, then a
    // good hello with a good code.
    let sending = tokio::spawn(async move {
        for _ in 0..(MIB / 125 + 1000) {
            sink.send(Message::Ping(vec![0; 125].into())).await?;
        }
        let text = serde_json::to_string(&hello)?;
        sink.send(Message::Text(text.into())).await?;
        anyhow::Ok(())
    });
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match tokio::time::timeout_at(deadline, stream.next())
            .await
            .context("the daemon never ended the socket")?
        {
            Some(Ok(Message::Text(text))) => bail!("heard {text} after more than a mebibyte"),
            Some(Ok(Message::Close(frame))) => {
                if let Some(frame) = frame {
                    assert_eq!(u16::from(frame.code), CLOSE_BAD_HELLO, "{frame:?}");
                }
                break;
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => break,
        }
    }
    let _ = timeout(WAIT, sending).await?;
    assert!(daemon.core.state.store.lock().paired_phones()?.is_empty());
    drop(offer);
    drop(daemon.pair(&Phone::new()?).await?);
    Ok(())
}

/// A frame as a phone sends it: final, masked, its length in the shortest
/// form.
fn phone_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mask = [0x37, 0xfa, 0x21, 0x3d];
    let mut frame = header(0x80 | opcode, payload.len() as u64, None);
    frame.extend(mask);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(n, byte)| byte ^ mask[n % 4]),
    );
    frame
}

/// The start of a masked frame header announcing `len` bytes, its length
/// written in `form` (7, 16 or 64 bits), or the shortest form with `None`;
/// the masking key comes next.
fn header(first: u8, len: u64, form: Option<u8>) -> Vec<u8> {
    let form = form.unwrap_or(match len {
        0..126 => 7,
        126..=0xffff => 16,
        _ => 64,
    });
    let mut header = vec![first];
    match form {
        7 => header.push(0x80 | len as u8),
        16 => {
            header.push(0x80 | 126);
            header.extend((len as u16).to_be_bytes());
        }
        _ => {
            header.push(0x80 | 127);
            header.extend(len.to_be_bytes());
        }
    }
    header
}

/// A masked frame of `len` bytes of 0xff, whose payload reads like the
/// header of a huge frame, with its length written in `form`.
fn filler(len: usize, form: u8) -> Vec<u8> {
    let mut frame = header(0x82, len as u64, Some(form));
    frame.extend([1, 2, 3, 4]);
    frame.extend(std::iter::repeat_n(0xff, len));
    frame
}

use crate::phone_server::{Frames, Refused};

const REQUEST: &[u8] =
    b"GET /client HTTP/1.1\r\nHost: ada-mac:8722\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n";

/// The header of a masked frame announcing `len` bytes, key included.
fn announcing(len: u64, form: u8) -> Vec<u8> {
    let mut frame = header(0x81, len, Some(form));
    frame.extend([1, 2, 3, 4]);
    frame
}

#[test]
fn frames_of_every_length_form_are_followed_and_one_too_long_is_refused() {
    for (form, limit) in [(7, 100), (16, 1000), (64, 70_000)] {
        let mut stream = REQUEST.to_vec();
        stream.extend(filler(limit, form));
        let mut frames = Frames::new(limit as u64);
        assert_eq!(frames.follow(&stream), Ok(()), "{form}-bit, at the limit");
        let too_long = limit as u64 + 1;
        assert_eq!(
            frames.follow(&announcing(too_long, form)),
            Err(Refused::Announced(too_long)),
            "{form}-bit, past it"
        );
    }
    let mut frames = Frames::new(1024 * 1024);
    frames.follow(REQUEST).unwrap();
    assert_eq!(
        frames.follow(&announcing(1 << 40, 64)),
        Err(Refused::Announced(1 << 40))
    );
}

/// An upgrade request and frames of every length form, whose payloads read
/// like huge headers, then a header announcing 5000 bytes, past a limit of
/// 1000.
fn sample() -> Vec<u8> {
    let mut stream = REQUEST.to_vec();
    for (len, form) in [(5, 7), (0, 7), (200, 16), (300, 64), (0, 16), (1000, 64)] {
        stream.extend(filler(len, form));
    }
    stream.extend(announcing(5000, 16));
    stream
}

#[test]
fn a_stream_split_at_every_byte_is_followed_the_same() {
    let stream = sample();
    for split in 0..=stream.len() {
        let mut frames = Frames::new(1000);
        let (first, second) = stream.split_at(split);
        let followed = frames.follow(first).and_then(|()| frames.follow(second));
        assert_eq!(followed, Err(Refused::Announced(5000)), "split at {split}");
    }
    let mut frames = Frames::new(1000);
    let followed = stream
        .iter()
        .try_for_each(|byte| frames.follow(std::slice::from_ref(byte)));
    assert_eq!(followed, Err(Refused::Announced(5000)), "a byte at a time");
}

#[test]
fn many_frames_in_one_read_are_followed() {
    let mut frames = Frames::new(1000);
    frames.follow(REQUEST).unwrap();
    let many: Vec<u8> = (0..1000).flat_map(|n| filler(n % 300, 16)).collect();
    assert_eq!(frames.follow(&many), Ok(()));
    let mut last = many;
    last.extend(announcing(1001, 16));
    assert_eq!(frames.follow(&last), Err(Refused::Announced(1001)));
}

#[test]
fn an_upgrade_request_and_its_frames_in_one_read_are_followed() {
    let stream = sample();
    let mut frames = Frames::new(1000);
    assert_eq!(frames.follow(&stream), Err(Refused::Announced(5000)));
    // Nothing in the request counts as a frame, however it reads.
    let mut request = b"GET /client HTTP/1.1\r\nX-Odd: \x81\xff\xff\xff\xff\r\n\r\n".to_vec();
    request.extend(filler(5, 7));
    let mut frames = Frames::new(1000);
    assert_eq!(frames.follow(&request), Ok(()));
    assert_eq!(
        frames.follow(&announcing(5000, 16)),
        Err(Refused::Announced(5000))
    );
}

/// `REQUEST` with its line endings written as `ending`, the last line's as
/// `last`.
fn request_with(ending: &str, last: &str) -> Vec<u8> {
    let text = String::from_utf8_lossy(REQUEST).replace("\r\n", ending);
    let body = text
        .strip_suffix(&format!("{ending}{ending}"))
        .unwrap_or(&text);
    format!("{body}{ending}{last}").into_bytes()
}

#[test]
fn a_request_not_written_in_strict_crlf_is_refused() {
    let lone_cr = b"GET /client HTTP/1.1\r\nHost: a\rUpgrade: websocket\r\n\r\n".to_vec();
    let cr_cr = b"GET /client HTTP/1.1\r\nHost: a\r\r\n\r\n".to_vec();
    for (what, request) in [
        ("LF line endings", request_with("\n", "\n")),
        ("mixed line endings", request_with("\r\n", "\n")),
        (
            "one LF among CRLFs",
            [&REQUEST[..20], b"\n", &REQUEST[20..]].concat(),
        ),
        ("a lone CR", lone_cr),
        ("a CR before a CRLF", cr_cr),
        (
            "a blank CRLF line first",
            [b"\r\n".as_slice(), REQUEST].concat(),
        ),
        (
            "blank CRLF lines first",
            [b"\r\n\r\n".as_slice(), REQUEST].concat(),
        ),
        (
            "a blank LF line first",
            [b"\n".as_slice(), REQUEST].concat(),
        ),
        (
            "a lowercase method",
            [b"get".as_slice(), &REQUEST[3..]].concat(),
        ),
    ] {
        let mut stream = request;
        stream.extend(announcing(1 << 40, 64));
        let mut frames = Frames::new(1000);
        assert_eq!(frames.follow(&stream), Err(Refused::Request), "{what}");
    }
}

#[test]
fn a_bare_lf_or_a_lone_cr_is_refused_wherever_reads_split() {
    let lf = request_with("\n", "\n");
    let cr = b"GET /client HTTP/1.1\r\nHost: a\rUpgrade: websocket\r\n\r\n".to_vec();
    for stream in [lf, cr] {
        for split in 0..=stream.len() {
            let (first, second) = stream.split_at(split);
            let mut frames = Frames::new(1000);
            let followed = frames.follow(first).and_then(|()| frames.follow(second));
            assert_eq!(followed, Err(Refused::Request), "split at {split}");
        }
    }
    // A CR that ends one read is judged by the next.
    let mut frames = Frames::new(1000);
    assert_eq!(frames.follow(b"GET / HTTP/1.1\r"), Ok(()));
    assert_eq!(frames.follow(b"\n\r"), Ok(()));
    assert_eq!(frames.follow(b"X"), Err(Refused::Request));
}

#[test]
fn a_strict_crlf_request_split_at_every_byte_is_followed() {
    let mut stream = REQUEST.to_vec();
    stream.extend(filler(5, 7));
    stream.extend(announcing(5000, 16));
    for split in 0..=stream.len() {
        let (first, second) = stream.split_at(split);
        let mut frames = Frames::new(1000);
        let followed = frames.follow(first).and_then(|()| frames.follow(second));
        assert_eq!(followed, Err(Refused::Announced(5000)), "split at {split}");
    }
}

/// A TLS connection to the daemon that trusts only its pinned key, with
/// nothing sent on it yet.
async fn raw_tls(daemon: &Daemon) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned {
            certificate: daemon.identity.certificate().to_vec(),
            provider,
        }))
        .with_no_client_auth();
    let stream = TcpStream::connect(daemon.address).await?;
    let name = ServerName::IpAddress(daemon.address.ip().into());
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await?)
}

/// What the daemon answers on `tls`, up to the blank line that ends its
/// answer, or until it ends the socket; it must do one or the other within
/// five seconds.
async fn answer_on(tls: &mut tokio_rustls::client::TlsStream<TcpStream>) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut heard = Vec::new();
    let mut chunk = [0u8; 1024];
    while !heard.windows(4).any(|window| window == b"\r\n\r\n") {
        match timeout(Duration::from_secs(5), tls.read(&mut chunk))
            .await
            .context("the daemon neither answered nor ended the socket")?
        {
            Ok(0) | Err(_) => break,
            Ok(n) => heard.extend_from_slice(&chunk[..n]),
        }
    }
    Ok(heard)
}

#[tokio::test]
async fn an_upgrade_request_the_frame_parser_could_not_follow_is_refused_at_once() -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let daemon = daemon(WAIT).await?;
    // Any 16 bytes, in base64, make the handshake's key.
    let key = base64::engine::general_purpose::STANDARD.encode([7u8; 16]);
    let upgrade = format!(
        "GET /client HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    let upgrade = upgrade.as_str();
    let ended_by_lf = format!("{}\n", upgrade.strip_suffix("\r\n").unwrap_or(upgrade));
    // Each is a request the WebSocket library's HTTP parser takes.
    for (what, request) in [
        ("LF line endings", upgrade.replace("\r\n", "\n")),
        ("CRLF lines ended by a bare LF", ended_by_lf),
        ("LF and CRLF lines", upgrade.replacen("\r\n", "\n", 2)),
        ("blank CRLF lines first", format!("\r\n\r\n{upgrade}")),
        ("a blank LF line first", format!("\n{upgrade}")),
    ] {
        let mut tls = raw_tls(&daemon).await?;
        tls.write_all(request.as_bytes()).await?;
        tls.flush().await?;
        let heard = answer_on(&mut tls).await.with_context(|| what.to_owned())?;
        if heard.starts_with(b"HTTP/1.1 101") {
            // Upgraded: what would come next, the header of a frame
            // announcing 2^40 bytes, which the parser may not have seen
            // as a header at all.
            tls.write_all(&announcing(1 << 40, 64)).await?;
            tls.flush().await?;
            let _ = answer_on(&mut tls).await;
            bail!("{what}: upgraded");
        }
        assert!(
            heard.is_empty(),
            "{what}: {}",
            String::from_utf8_lossy(&heard)
        );
    }
    // The same request in strict CRLF is upgraded.
    let mut tls = raw_tls(&daemon).await?;
    tls.write_all(upgrade.as_bytes()).await?;
    tls.flush().await?;
    let heard = answer_on(&mut tls).await?;
    assert!(
        heard.starts_with(b"HTTP/1.1 101"),
        "{}",
        String::from_utf8_lossy(&heard)
    );
    drop(tls);
    // The daemon is still up, and pairs and serves a phone.
    let mut socket = daemon.pair(&Phone::new()?).await?;
    let host = daemon.core.state.host.clone();
    let answer = call(&mut socket, &host, 1, "snapshot", json!({})).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    Ok(())
}

/// Opens a socket for `phone`, paired before, sending `after` in the same
/// write as its hello: what a phone sends straight after it.
async fn pair_sending(daemon: &Daemon, phone: &Phone, after: &[u8]) -> Result<Socket> {
    use tokio::io::AsyncWriteExt;
    daemon.register(phone)?;
    let mut socket = daemon.open().await?;
    let nonce = challenge(&mut socket).await?;
    let hello = phone.hello(&nonce, Some(daemon.identity.pin()), None)?;
    let mut bytes = phone_frame(0x1, serde_json::to_string(&hello)?.as_bytes());
    bytes.extend_from_slice(after);
    let raw = socket.get_mut();
    raw.write_all(&bytes).await?;
    raw.flush().await?;
    Ok(socket)
}

#[tokio::test]
async fn a_ping_sent_with_the_hello_gets_its_pong() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let ping = b"sent with the hello";
    let mut socket = pair_sending(&daemon, &Phone::new()?, &phone_frame(0x9, ping)).await?;
    let mut welcomed = false;
    loop {
        match timeout(Duration::from_secs(10), socket.next())
            .await
            .context("the ping sent with the hello got no pong")?
            .context("the socket ended")??
        {
            Message::Text(text) => welcomed |= text.contains("\"welcome\""),
            Message::Pong(payload) => {
                assert_eq!(payload.as_ref(), ping);
                break;
            }
            Message::Close(frame) => bail!("closed: {frame:?}"),
            _ => {}
        }
    }
    assert!(welcomed, "the pong came after the welcome");
    Ok(())
}

#[tokio::test]
async fn a_call_sent_with_the_hello_is_answered() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let host = daemon.core.state.host.clone();
    let call = json!({"type": "call", "host": host, "id": 7, "call": "snapshot", "args": {}});
    let mut socket = pair_sending(
        &daemon,
        &Phone::new()?,
        &phone_frame(0x1, call.to_string().as_bytes()),
    )
    .await?;
    welcomed(&mut socket).await?;
    let answer = timeout(Duration::from_secs(10), answer_to(&mut socket, 7))
        .await
        .context("the call sent with the hello was never answered")??;
    assert_eq!(answer["type"], "result", "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_frame_begun_with_the_hello_and_finished_later_is_read_whole() -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let daemon = daemon(WAIT).await?;
    let host = daemon.core.state.host.clone();
    let call = json!({"type": "call", "host": host, "id": 7, "call": "snapshot", "args": {}});
    let frame = phone_frame(0x1, call.to_string().as_bytes());
    // Its header and the start of its payload with the hello; the rest once
    // the phone is welcomed.
    let (begun, rest) = frame.split_at(20);
    let mut socket = pair_sending(&daemon, &Phone::new()?, begun).await?;
    welcomed(&mut socket).await?;
    let raw = socket.get_mut();
    raw.write_all(rest).await?;
    raw.flush().await?;
    let answer = timeout(Duration::from_secs(10), answer_to(&mut socket, 7))
        .await
        .context("the call finished after the welcome was never answered")??;
    assert_eq!(answer["type"], "result", "{answer}");
    Ok(())
}

/// The answer to call `id`, skipping events.
async fn answer_to(socket: &mut Socket, id: u64) -> Result<Value> {
    loop {
        let frame = next(socket).await?;
        if matches!(frame["type"].as_str(), Some("result" | "error")) && frame["id"] == id {
            return Ok(frame);
        }
    }
}

#[tokio::test]
async fn a_socket_that_sends_no_hello_is_closed() -> Result<()> {
    let daemon = daemon(Duration::from_millis(300)).await?;
    let mut socket = daemon.open().await?;
    challenge(&mut socket).await?;
    let (code, reason) = refused(&mut socket).await?;
    assert_eq!(code, CLOSE_BAD_HELLO, "{reason}");
    Ok(())
}

#[tokio::test]
async fn other_paths_and_web_pages_get_no_socket() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let Err(error) = daemon.open_at("/host", None).await else {
        bail!("upgraded /host");
    };
    assert!(format!("{error:#}").contains("404"), "{error:#}");
    let Err(error) = daemon.open_at("/client", Some("https://example.com")).await else {
        bail!("upgraded a request from a web page");
    };
    assert!(format!("{error:#}").contains("403"), "{error:#}");
    Ok(())
}

#[tokio::test]
async fn an_address_whose_hellos_keep_failing_is_turned_away() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    for _ in 0..STRIKES {
        let mut socket = daemon.hello(&Phone::new()?, None).await?;
        refused(&mut socket).await?;
    }
    assert!(
        daemon.open().await.is_err(),
        "the next connection from that address is dropped"
    );
    Ok(())
}

#[tokio::test]
async fn events_reach_a_connected_phone() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let mut socket = daemon.pair(&Phone::new()?).await?;
    let marker = uuid::Uuid::new_v4().to_string();
    daemon.feed.send_to_phones(
        "river-pilot-warps",
        &json!([{"id": marker, "name": "Ship"}]),
    );
    let frame = next(&mut socket).await?;
    assert_eq!(frame["type"], "event", "{frame}");
    assert_eq!(frame["payload"][0]["id"], json!(marker));
    assert_eq!(frame["host"], json!(daemon.core.state.host));
    assert_eq!(frame["event"], "river-pilot-warps");
    Ok(())
}

#[tokio::test]
async fn a_handshake_under_way_when_phones_are_turned_off_is_refused() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let phone = Phone::new()?;
    let mut connected = daemon.pair(&phone).await?;
    let mut socket = daemon.open().await?;
    let nonce = challenge(&mut socket).await?;

    let closing = daemon.server.clone();
    let close = tokio::spawn(async move {
        closing
            .close(Hangup {
                code: CLOSE_OFF,
                reason: "Phones were turned off on this River Pilot".into(),
            })
            .await;
    });
    let (code, reason) = refused(&mut connected).await?;
    assert_eq!(code, CLOSE_OFF, "{reason}");

    let hello = phone.hello(&nonce, Some(daemon.identity.pin()), None)?;
    send(&mut socket, &serde_json::to_value(hello)?).await?;
    let (code, reason) = refused(&mut socket).await?;
    assert_eq!(
        code, CLOSE_OFF,
        "a paired phone's hello after the close: {reason}"
    );
    close.await?;
    assert!(
        daemon.open().await.is_err(),
        "a closed server accepts no socket"
    );
    Ok(())
}

#[tokio::test]
async fn a_phone_revoked_between_its_hello_and_its_listing_is_not_welcomed() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let phone = Phone::new()?;
    drop(daemon.pair(&phone).await?);
    let (reached, resume) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *daemon.server.before_join.lock() = Some((reached.clone(), resume.clone()));

    let mut socket = daemon.hello(&phone, None).await?;
    timeout(WAIT, reached.notified()).await?;
    // The phone is admitted and on the feed, not yet listed as connected:
    // a revocation now finds no socket of it to hang up.
    assert!(crate::phones::revoke(&daemon.core, &phone.id())?);
    resume.notify_one();
    let (code, reason) = refused(&mut socket).await?;
    assert_eq!(code, CLOSE_NOT_PAIRED, "{reason}");
    Ok(())
}

#[tokio::test]
async fn one_source_cannot_hold_every_handshake() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let mut idle = Vec::new();
    for _ in 0..SOURCE_HANDSHAKES {
        idle.push(TcpStream::connect(daemon.address).await?);
    }
    // Each idle socket holds a handshake from 127.0.0.1 once accepted.
    let deadline = tokio::time::Instant::now() + WAIT;
    while daemon.open().await.is_ok() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the idle sockets were never counted"
        );
    }
    drop(idle);
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match daemon.open().await {
            Ok(_) => break,
            Err(_) if tokio::time::Instant::now() < deadline => tokio::task::yield_now().await,
            Err(error) => return Err(error.context("the source never got its handshakes back")),
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_source_whose_sockets_never_finish_tls_is_turned_away() -> Result<()> {
    let daemon = daemon(Duration::from_millis(200)).await?;
    for _ in 0..STRIKES {
        let mut stalled = TcpStream::connect(daemon.address).await?;
        // The daemon gives up on the TLS handshake and closes it.
        let mut byte = [0u8; 1];
        let read = timeout(WAIT, tokio::io::AsyncReadExt::read(&mut stalled, &mut byte)).await?;
        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    }
    assert!(
        daemon.open().await.is_err(),
        "the next connection from that source is dropped"
    );
    Ok(())
}

/// Admits `phone`, paired before, as a hello would, for a session the test
/// drives itself.
fn admitted(daemon: &Daemon, phone: &Phone) -> Result<crate::phone_pairing::Admitted> {
    daemon.register(phone)?;
    let nonce = [7u8; NONCE_BYTES];
    let hello = phone.hello(&nonce, Some(daemon.identity.pin()), None)?;
    crate::phone_pairing::admit(
        &daemon.core.state.store.lock(),
        &daemon.offers,
        hello,
        &nonce,
        Some(daemon.identity.pin()),
        "Ada's Mac",
    )
    .map_err(|refusal| anyhow::anyhow!("{refusal}"))
}

/// Reads `stream` until `found` appears in what it read, and returns all of it.
async fn read_until(stream: &mut tokio::io::DuplexStream, found: &[u8]) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut read = Vec::new();
    let mut buffer = [0u8; 4096];
    while !read.windows(found.len()).any(|window| window == found) {
        let n = timeout(WAIT, stream.read(&mut buffer)).await??;
        if n == 0 {
            bail!(
                "the stream ended before {:?}",
                String::from_utf8_lossy(found)
            );
        }
        read.extend_from_slice(&buffer[..n]);
    }
    Ok(read)
}

#[tokio::test]
async fn a_frame_a_revocation_cut_short_is_never_finished() -> Result<()> {
    use tokio::io::AsyncReadExt;
    use tokio_tungstenite::tungstenite::protocol::Role;
    let daemon = daemon(WAIT).await?;
    let phone = Phone::new()?;
    let admitted = admitted(&daemon, &phone)?;
    // A phone that reads slowly: the daemon's writes block after a few
    // hundred bytes.
    let (mut client, server_side) = tokio::io::duplex(256);
    let socket = WebSocketStream::from_raw_socket(server_side, Role::Server, None).await;
    let server = daemon.server.clone();
    let session = tokio::spawn(async move { server.session(socket, &admitted).await });
    read_until(&mut client, b"\"hosts\"").await?;

    let end = format!("END-{}", uuid::Uuid::new_v4());
    let big = format!("{}{end}", "x".repeat(256 * 1024));
    daemon
        .feed
        .send_to_phones("river-pilot-warps", &json!([{"id": big}]));
    // The frame has begun to go out, and its writer is blocked.
    read_until(&mut client, b"xxxxxxxx").await?;
    assert!(crate::phones::revoke(&daemon.core, &phone.id())?);

    // The phone reads on; the daemon must not finish the frame it cut.
    let mut rest = Vec::new();
    timeout(WAIT, client.read_to_end(&mut rest)).await??;
    timeout(WAIT, session).await??.ok();
    assert!(
        !rest
            .windows(end.len())
            .any(|window| window == end.as_bytes()),
        "a revoked phone got the rest of a frame after its revocation"
    );
    Ok(())
}

#[tokio::test]
async fn a_session_whose_task_is_aborted_leaves_no_socket_listed() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let mut listed = daemon.sockets.listed();
    let _first = daemon.pair(&Phone::new()?).await?;
    let _second = daemon.pair(&Phone::new()?).await?;
    timeout(WAIT, listed.wait_for(|n| *n == 2)).await??;
    // As when a listener is dropped without its close: every task it owns
    // goes, mid-session.
    daemon.accept.abort();
    timeout(WAIT, listed.wait_for(|n| *n == 0)).await??;
    assert!(daemon.sockets.devices().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_call_queued_by_a_phone_that_left_and_was_revoked_never_starts() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let probe = Arc::new(CallProbe::new());
    *daemon.server.calls.lock() = Some(probe.clone());
    let phone = Phone::new()?;
    let mut socket = daemon.pair(&phone).await?;
    let mut listed = daemon.sockets.listed();
    let host = daemon.core.state.host.clone();
    send(
        &mut socket,
        &json!({"type": "call", "host": host, "id": 1, "call": "snapshot", "args": {}}),
    )
    .await?;
    // The call is queued behind the gate; the phone leaves, then is revoked.
    socket.close(None).await?;
    timeout(WAIT, listed.wait_for(|n| *n == 0)).await??;
    crate::phones::revoke(&daemon.core, &phone.id())?;
    let mut done = probe.done.subscribe();
    probe.gate.add_permits(1);
    timeout(WAIT, done.wait_for(|n| *n == 1)).await??;
    assert_eq!(probe.ran.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(probe.skipped.load(std::sync::atomic::Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn a_phone_may_have_any_number_of_calls_running_at_once() -> Result<()> {
    // More than one phone (64) or every phone together (256) could once
    // have running.
    const CALLS: usize = 300;
    let daemon = daemon(WAIT).await?;
    let probe = Arc::new(CallProbe::new());
    *daemon.server.calls.lock() = Some(probe.clone());
    let host = daemon.core.state.host.clone();
    let mut socket = daemon.pair(&Phone::new()?).await?;
    for id in 0..CALLS as u64 {
        send(
            &mut socket,
            &json!({"type": "call", "host": host, "id": id, "call": "snapshot", "args": {}}),
        )
        .await?;
    }
    // Every one of them has started and holds behind the gate: they all
    // run at once.
    let mut arrived = probe.arrived.subscribe();
    timeout(WAIT, arrived.wait_for(|n| *n == CALLS))
        .await
        .with_context(|| format!("{} of {CALLS} calls started", *probe.arrived.borrow()))??;
    probe.gate.add_permits(CALLS);
    let mut answered = std::collections::HashSet::new();
    while answered.len() < CALLS {
        let frame = next(&mut socket).await?;
        if !matches!(frame["type"].as_str(), Some("result" | "error")) {
            continue;
        }
        assert_eq!(frame["type"], "result", "{}", frame["error"]);
        answered.insert(frame["id"].as_u64().context("an answer without an id")?);
    }
    Ok(())
}

#[tokio::test]
async fn any_number_of_paired_phones_connect_at_once() -> Result<()> {
    const PHONES: usize = 70;
    let daemon = daemon(WAIT).await?;
    let host = daemon.core.state.host.clone();
    let mut listed = daemon.sockets.listed();
    let mut sockets = Vec::new();
    for _ in 0..PHONES {
        sockets.push(daemon.pair(&Phone::new()?).await?);
    }
    timeout(WAIT, listed.wait_for(|n| *n == PHONES)).await??;
    assert_eq!(daemon.sockets.devices().len(), PHONES);
    // Every one of them is served, the last to connect too.
    for (id, socket) in sockets.iter_mut().enumerate() {
        let answer = call(socket, &host, id as u64, "snapshot", json!({})).await?;
        assert_eq!(answer["type"], "result", "phone {id}: {answer}");
    }
    Ok(())
}

#[test]
fn a_phone_keeps_at_most_four_sockets_however_fast_it_reconnects() {
    let sockets = Arc::new(Sockets::default());
    // Ten sockets of one phone, none of whose sessions has ended yet: each
    // replaced one stays listed, hung up, until its session goes.
    let held: Vec<_> = (0..10).map(|_| sockets.join("d1")).collect();
    assert_eq!(sockets.devices().len(), 10);
    assert_eq!(sockets.answering("d1"), DEVICE_SOCKETS);
    let other = sockets.join("d2");
    assert_eq!(sockets.answering("d2"), 1, "another phone has its own");
    assert_eq!(sockets.answering("d1"), DEVICE_SOCKETS);
    drop((held, other));
    assert!(sockets.devices().is_empty());
}

#[tokio::test]
async fn a_frame_whose_send_stalled_is_never_finished_after_a_revocation() -> Result<()> {
    use tokio::io::AsyncReadExt;
    use tokio_tungstenite::tungstenite::protocol::Role;
    // The phone stops reading, and the send stalls past its limit.
    let daemon = daemon_with(WAIT, Some(Duration::from_millis(300))).await?;
    let phone = Phone::new()?;
    let admitted = admitted(&daemon, &phone)?;
    let (mut client, server_side) = tokio::io::duplex(256);
    let socket = WebSocketStream::from_raw_socket(server_side, Role::Server, None).await;
    let mut listed = daemon.sockets.listed();
    let server = daemon.server.clone();
    let session = tokio::spawn(async move { server.session(socket, &admitted).await });
    read_until(&mut client, b"\"hosts\"").await?;
    timeout(WAIT, listed.wait_for(|n| *n == 1)).await??;

    let end = format!("END-{}", uuid::Uuid::new_v4());
    let big = format!("{}{end}", "x".repeat(256 * 1024));
    daemon
        .feed
        .send_to_phones("river-pilot-warps", &json!([{"id": big}]));
    read_until(&mut client, b"xxxxxxxx").await?;
    // The send times out and the socket is unlisted; a revocation then has
    // no socket to hang up.
    timeout(WAIT, listed.wait_for(|n| *n == 0)).await??;
    assert!(crate::phones::revoke(&daemon.core, &phone.id())?);

    let mut rest = Vec::new();
    timeout(WAIT, client.read_to_end(&mut rest)).await??;
    let _ = timeout(WAIT, session).await?;
    assert!(
        !rest
            .windows(end.len())
            .any(|window| window == end.as_bytes()),
        "the rest of a stalled frame reached a revoked phone"
    );
    Ok(())
}

/// Reads the next raw WebSocket frame from a client socket, failing if any
/// `Message::Ping` arrives or if the socket closes or stalls.
async fn next_text_without_ping<S>(socket: &mut WebSocketStream<S>) -> Result<Value>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let message = timeout(WAIT, socket.next())
        .await
        .context("no frame came")?
        .context("the socket ended")??;
    match message {
        Message::Text(text) => Ok(serde_json::from_str(&text)?),
        Message::Ping(_) => bail!("spurious ping arrived before the expected frame"),
        other => bail!("expected a text frame, got {other:?}"),
    }
}

/// Reads the next raw WebSocket frame and expects a `Close` with `code`,
/// failing if a `Message::Ping` or any other frame arrives first or if the
/// socket drops without sending a close frame.
async fn expect_close_without_ping<S>(socket: &mut WebSocketStream<S>, code: u16) -> Result<String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let message = timeout(WAIT, socket.next())
        .await
        .context("the daemon never closed the socket")?;
    match message {
        Some(Ok(Message::Close(Some(frame)))) => {
            assert_eq!(
                u16::from(frame.code),
                code,
                "unexpected close frame: {frame:?}"
            );
            Ok(frame.reason.to_string())
        }
        Some(Ok(Message::Ping(_))) => bail!("spurious ping arrived before the close frame"),
        Some(Ok(other)) => bail!("expected Close({code}), got {other:?}"),
        Some(Err(error)) => bail!("the socket failed before a close: {error}"),
        None => bail!("the socket ended without a close"),
    }
}

/// Controls writes on a test transport after the `hosts` frame is flushed.
struct WriteGate {
    armed: std::sync::atomic::AtomicBool,
    released: std::sync::atomic::AtomicBool,
    held: std::sync::atomic::AtomicBool,
    hit: tokio::sync::Notify,
    waker: parking_lot::Mutex<Option<std::task::Waker>>,
}

impl WriteGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            armed: std::sync::atomic::AtomicBool::new(false),
            released: std::sync::atomic::AtomicBool::new(false),
            held: std::sync::atomic::AtomicBool::new(false),
            hit: tokio::sync::Notify::new(),
            waker: parking_lot::Mutex::new(None),
        })
    }

    fn was_held(&self) -> bool {
        self.held.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Waits until a write after `hosts` hits the hold, returning at once if
    /// one already did.
    async fn wait_held(&self) {
        let notified = self.hit.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.was_held() {
            return;
        }
        notified.await;
    }

    /// Lets writes proceed again, waking any writer parked on the hold.
    fn release(&self) {
        let waker = {
            let mut slot = self.waker.lock();
            self.released
                .store(true, std::sync::atomic::Ordering::Release);
            slot.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Passes `welcome` and `hosts` through, then holds any further write until
/// `gate.release()` is called, so a write started right after `hosts` stays
/// in flight inside `deliver(...)` when a revocation lands.
struct HoldAfterHosts<S> {
    inner: S,
    saw_hosts: bool,
    gate: Arc<WriteGate>,
}

impl<S> HoldAfterHosts<S> {
    fn new(inner: S) -> (Self, Arc<WriteGate>) {
        let gate = WriteGate::new();
        (
            Self {
                inner,
                saw_hosts: false,
                gate: gate.clone(),
            },
            gate,
        )
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for HoldAfterHosts<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for HoldAfterHosts<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        use std::sync::atomic::Ordering;
        if self.gate.armed.load(Ordering::Acquire) && !self.gate.released.load(Ordering::Acquire) {
            let mut slot = self.gate.waker.lock();
            if !self.gate.released.load(Ordering::Acquire) {
                *slot = Some(cx.waker().clone());
                drop(slot);
                self.gate.held.store(true, Ordering::Release);
                self.gate.hit.notify_waiters();
                return std::task::Poll::Pending;
            }
        }
        if !self.saw_hosts
            && buf
                .windows(b"\"type\":\"hosts\"".len())
                .any(|window| window == b"\"type\":\"hosts\"")
        {
            self.saw_hosts = true;
        }
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let ready = std::pin::Pin::new(&mut self.inner).poll_flush(cx);
        if matches!(ready, std::task::Poll::Ready(Ok(()))) && self.saw_hosts {
            self.gate
                .armed
                .store(true, std::sync::atomic::Ordering::Release);
        }
        ready
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn a_newly_admitted_phone_is_not_pinged_right_after_hosts() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let probe = Arc::new(CallProbe::new());
    *daemon.server.calls.lock() = Some(probe.clone());
    let phone = Phone::new()?;
    daemon.register(&phone)?;
    let mut socket = daemon.hello(&phone, None).await?;

    let welcome = next_text_without_ping(&mut socket).await?;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    let hosts = next_text_without_ping(&mut socket).await?;
    assert_eq!(hosts["type"], "hosts", "{hosts}");

    // Drive the session into its select loop with a call held behind the
    // probe: while the call is gated, `rx.recv()` is pending, so an immediate
    // t=0 ping tick would fire and write a Ping frame ahead of the answer.
    let host = daemon.core.state.host.clone();
    send(
        &mut socket,
        &json!({"type": "call", "host": host, "id": 1, "call": "snapshot", "args": {}}),
    )
    .await?;
    let mut arrived = probe.arrived.subscribe();
    timeout(WAIT, arrived.wait_for(|n| *n == 1))
        .await
        .context("the snapshot call to reach the probe")??;
    // Tokio rounds `Instant::now()` up to the next 1 ms timer-wheel tick;
    // a zero-duration `sleep_until(now)` lets any `t = 0` tick created at or
    // before `hosts` fire, and `yield_now` lets the session task run it.
    tokio::time::sleep_until(tokio::time::Instant::now()).await;
    tokio::task::yield_now().await;
    probe.gate.add_permits(1);

    let answer = next_text_without_ping(&mut socket).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    assert_eq!(answer["id"], 1, "{answer}");

    assert!(crate::phones::revoke(&daemon.core, &phone.id())?);
    let reason = expect_close_without_ping(&mut socket, CLOSE_NOT_PAIRED).await?;
    assert!(reason.contains("removed"), "{reason}");
    Ok(())
}

#[tokio::test]
async fn a_revocation_right_after_hosts_delivers_close_not_paired() -> Result<()> {
    use tokio_tungstenite::tungstenite::protocol::Role;

    let daemon = daemon(WAIT).await?;
    let probe = Arc::new(CallProbe::new());
    *daemon.server.calls.lock() = Some(probe.clone());
    let phone = Phone::new()?;
    let admitted = admitted(&daemon, &phone)?;
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (gated, gate) = HoldAfterHosts::new(server_side);
    let server_ws = WebSocketStream::from_raw_socket(gated, Role::Server, None).await;
    let mut client_ws = WebSocketStream::from_raw_socket(client_side, Role::Client, None).await;

    let server = daemon.server.clone();
    let session = tokio::spawn(async move { server.session(server_ws, &admitted).await });

    let welcome = next_text_without_ping(&mut client_ws).await?;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    let hosts = next_text_without_ping(&mut client_ws).await?;
    assert_eq!(hosts["type"], "hosts", "{hosts}");

    // Send a call held behind `probe` so the session enters its select loop
    // with `rx` pending. If an immediate t=0 ping tick fires, its write hits
    // `HoldAfterHosts` and stays in flight inside `deliver(...)`; otherwise
    // the session reads the call and parks cleanly in the outer select loop.
    let host = daemon.core.state.host.clone();
    client_ws
        .send(Message::Text(
            json!({"type": "call", "host": host, "id": 1, "call": "snapshot", "args": {}})
                .to_string()
                .into(),
        ))
        .await?;
    let mut arrived = probe.arrived.subscribe();
    timeout(WAIT, async {
        tokio::select! {
            () = gate.wait_held() => Ok::<(), anyhow::Error>(()),
            res = arrived.wait_for(|n| *n == 1) => {
                res?;
                Ok(())
            }
        }
    })
    .await
    .context("the session to enter its loop after hosts")??;
    // Tokio rounds `Instant::now()` up to the next 1 ms timer-wheel tick;
    // letting the current tick pass and yielding ensures any spurious `t = 0`
    // ping tick fires and parks inside `deliver(...)` before `revoke`.
    tokio::time::sleep_until(tokio::time::Instant::now()).await;
    tokio::task::yield_now().await;

    // Revoke while any spurious t=0 ping would still be held in `deliver(...)`,
    // then lift the write hold so `Close(4001)` can be written when the
    // session was not mid-send. Because `deliver`'s select is biased toward
    // `line.wait()`, an in-flight ping is cut (`abandoned = true`) and the
    // socket drops without a close frame.
    let was_held = gate.was_held();
    assert!(crate::phones::revoke(&daemon.core, &phone.id())?);
    gate.release();

    let reason = expect_close_without_ping(&mut client_ws, CLOSE_NOT_PAIRED).await?;
    assert!(reason.contains("removed"), "{reason}");
    assert!(
        !was_held,
        "a spurious frame write was attempted right after hosts"
    );

    probe.gate.add_permits(1);
    timeout(WAIT, session).await???;
    Ok(())
}

/// An `unpair` a socket sent under one pairing removes nothing once the
/// phone has paired again: it acts only on the generation the socket was
/// admitted under, and is answered as done all the same.
#[tokio::test]
async fn an_unpair_from_before_the_phone_paired_again_removes_nothing() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let probe = Arc::new(CallProbe::new());
    *daemon.server.calls.lock() = Some(probe.clone());
    let phone = Phone::new()?;
    let mut socket = daemon.pair(&phone).await?;
    let host = daemon.core.state.host.clone();
    send(
        &mut socket,
        &json!({"type": "call", "host": host, "id": 1, "call": "unpair", "args": {}}),
    )
    .await?;
    let mut arrived = probe.arrived.subscribe();
    timeout(WAIT, arrived.wait_for(|n| *n == 1)).await??;
    // Meanwhile the phone paired again: a new row, a new generation.
    tokio::time::sleep(Duration::from_millis(2)).await;
    let again = daemon.register(&phone)?;
    probe.gate.add_permits(1);
    let answer = next(&mut socket).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    let row = daemon
        .core
        .state
        .store
        .lock()
        .paired_phone(&phone.id())?
        .context("the new pairing stays")?;
    assert_eq!(row.generation(), again.generation());
    Ok(())
}

/// A phone that pairs again between its hello and its listing is another
/// pairing's: its socket under the older one is not welcomed.
#[tokio::test]
async fn a_phone_paired_again_between_its_hello_and_its_listing_is_not_welcomed() -> Result<()> {
    let daemon = daemon(WAIT).await?;
    let phone = Phone::new()?;
    drop(daemon.pair(&phone).await?);
    let (reached, resume) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *daemon.server.before_join.lock() = Some((reached.clone(), resume.clone()));
    let mut socket = daemon.hello(&phone, None).await?;
    timeout(WAIT, reached.notified()).await?;
    let mut row = daemon
        .core
        .state
        .store
        .lock()
        .paired_phone(&phone.id())?
        .context("paired")?;
    row.pairing = Some("a later pairing".into());
    daemon.core.state.store.lock().pair_phone(&row)?;
    resume.notify_one();
    let (code, reason) = refused(&mut socket).await?;
    assert_eq!(code, CLOSE_NOT_PAIRED, "{reason}");
    Ok(())
}

/// A live paired phone session advertises connected personal linked peers
/// alongside the hub (excluding shared peers), proxies allowlisted calls over
/// the session to the personal peer, and refuses calls to shared peers.
#[tokio::test]
async fn live_phone_session_advertises_and_proxies_personal_peer_excluding_shared_peer()
-> Result<()> {
    struct LocalPeerSession {
        peer_core: crate::app::Core,
        caller_host: String,
        shared: bool,
    }
    impl crate::peers::Session for LocalPeerSession {
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            let peer_core = self.peer_core.clone();
            let caller_host = self.caller_host.clone();
            Box::pin(async move {
                crate::session::handle_in(
                    &peer_core,
                    crate::action::Actor::Peer(caller_host),
                    request,
                    None,
                )
                .await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected"})
        }
        fn is_shared(&self) -> bool {
            self.shared
        }
    }

    let daemon = daemon(WAIT).await?;
    let personal_root = tempfile::tempdir()?;
    let shared_root = tempfile::tempdir()?;
    let personal_core = crate::projector_tests::core(personal_root.path())?;
    let shared_core = crate::projector_tests::core(shared_root.path())?;
    let personal_tid = crate::projector_tests::thread(&personal_core, "VM task")?;
    let _shared_tid = crate::projector_tests::thread(&shared_core, "Team task")?;

    daemon
        .core
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            personal_core.state.host.clone(),
            "dev-vm".into(),
            Arc::new(LocalPeerSession {
                peer_core: personal_core.clone(),
                caller_host: daemon.core.state.host.clone(),
                shared: false,
            }),
        )))?;
    daemon
        .core
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            shared_core.state.host.clone(),
            "team-box".into(),
            Arc::new(LocalPeerSession {
                peer_core: shared_core.clone(),
                caller_host: daemon.core.state.host.clone(),
                shared: true,
            }),
        )))?;

    let phone = Phone::new()?;
    let mut socket = daemon.pair(&phone).await?;

    // Proxied snapshot to personal peer succeeds with its thread.
    let snap = call(
        &mut socket,
        &personal_core.state.host,
        10,
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(snap["type"], json!("result"), "{snap}");
    assert_eq!(snap["result"]["threads"][0]["id"], json!(personal_tid));

    // Proxied snapshot to shared peer is refused.
    let refused_shared = call(
        &mut socket,
        &shared_core.state.host,
        11,
        "snapshot",
        json!({"retired": false}),
    )
    .await?;
    assert_eq!(refused_shared["type"], json!("error"), "{refused_shared}");
    Ok(())
}
