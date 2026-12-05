//! The version matrix with real programs: the previous published
//! `river-pilot/main` daemon (`RIVER_PILOT_OLD_DAEMON`, downloaded by the
//! nightly workflow), this build's daemon, an older `wss://` phone client, and
//! an updated `river-pilot-phone-client` app.
//!
//! Every published River Pilot release includes Iroh (no pre-Iroh River Pilot
//! release exists), so real-binary mixed-version tests compare the previous
//! published `river-pilot/main` daemon (N-1) against this build, while keeping
//! pre-Iroh `phones.toml` migration and `mark_a_rollbacks_pairing` tested
//! end-to-end against this build via seeded pre-Iroh on-disk state. In-process
//! pre-Iroh rollback simulation (removing `connections.toml` with migration
//! held back) remains covered on every PR by `crates/core/src/phones_live_tests.rs`
//! (`a_moved_phone_carries_on_over_wss_after_a_rollback_and_moves_again`,
//! `a_list_computer_provides_a_rollback_fallback_and_a_rollback_serves_it`,
//! `a_phone_paired_during_a_rollback_reaches_the_update`, and
//! `a_computer_on_every_network_provides_nothing_for_a_rollback`).
//!
//! 1. N-1 upgrade, rollback, and re-upgrade on one data directory: a phone
//!    pairs over Iroh with the previous published daemon; this build keeps its
//!    row and endpoint id, pairs a second phone, and changes settings; a
//!    rollback to the previous daemon keeps both phones and the settings and
//!    pairs a third; updating again keeps all three with no re-pairing.
//! 2. Pre-Iroh `phones.toml` migration on this build: seeded `phones.toml`,
//!    `phone-tls-key.der`, and pre-Iroh `wss://` phone rows migrate to
//!    `connections.toml` (public relays and lookup, port mapping off) with
//!    every row kept; an older `wss://` phone keeps working; an updated phone
//!    moves to Iroh by itself on the direct path keeping its chip key and row;
//!    a rollback to the previous published daemon and re-upgrade keep both
//!    paths and later settings intact without migrating twice. A capture on
//!    the computer's link proves the daemon asks only the phone nameserver for
//!    n0's relays and lookup and sends zero packets elsewhere.
//! 3. Chosen-addresses rollback fallback (`phones.toml`, `phone-tls-key.der`,
//!    and `welcome.fallback`, with no `wss://` listener and no
//!    `connections.moved`) across rollback to the previous published daemon and
//!    re-upgrade, followed by `mark_a_rollbacks_pairing` (a seeded pre-Iroh
//!    `wss://` row causes this build to write `connections.moved`, serve
//!    `wss://` at the exact fallback address and pin, and move that phone to
//!    Iroh); plus every-network no-fallback (`listen = "all"`, zero TCP
//!    listeners) across rollback.
//!
//! All tests run in network namespaces (`bwrap`, no root) with no route to the
//! internet.
// Network namespaces are Linux's.
#![cfg(target_os = "linux")]
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader},
    os::fd::AsFd,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use aws_lc_rs::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use river_pilot_core::{
    phone_identity::Identity,
    phone_pairing::{PairedPhone, device_id},
    store::Store,
};
use river_pilot_daemon::{Dirs, control};
use river_pilot_phone_client::{
    DaemonAddress, DialEvent, Lookup, PairingLink, PathKind, PhoneClient, Session, SessionEvent,
    Welcome, WssAddress,
};
use river_pilot_relay_protocol::direct::{
    DaemonFrame, NONCE_BYTES, PhoneFrame, Platform, signed_message,
};
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde_json::{Value, json};
use sha2::Digest as _;
use tokio::{net::TcpStream, runtime::Runtime, time::timeout};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{Message, client::IntoClientRequest},
};

mod common;

const WAIT: Duration = Duration::from_secs(30);
/// Set in the run inside the namespaces.
const INSIDE: &str = "RIVER_PILOT_MATRIX_INSIDE";
const COMPUTER: &str = "10.0.9.1";
const PHONE: &str = "10.0.9.2";
/// What both daemons log once their `wss://` listener is bound: the
/// listener's own line (its module's target), never the Iroh endpoint's
/// "phones may connect over Iroh".
const WSS_LISTENING: &str = "river_pilot_core::phones: phones may connect";
/// What both daemons log once their Iroh endpoint is ready: pairing over
/// Iroh, and dialling it, wait for it.
const IROH_READY: &str = "river_pilot_core::phone_endpoint: phones may connect over Iroh";

/// Runs `body` inside a user and network namespace of its own: this test
/// again, under `bwrap`, unless this is that run.
fn in_namespaces(test: &str, body: impl FnOnce() -> Result<()>) -> Result<()> {
    if std::env::var_os(INSIDE).is_some() {
        return body();
    }
    // A resolv.conf naming the phone. bwrap's tmpfs on /run hides what
    // /etc/resolv.conf links to on Ubuntu (systemd-resolved's stub file), so
    // a daemon inside would have no nameserver and never ask for n0's names:
    // with this one, it asks, the questions go to the phone, which answers
    // none of them, and the capture shows they went nowhere else. Bound at
    // the file /etc/resolv.conf resolves to here, so it holds either way.
    let resolv = tempfile::NamedTempFile::new()?;
    std::fs::write(resolv.path(), format!("nameserver {PHONE}\n"))?;
    let resolv_at = std::fs::canonicalize("/etc/resolv.conf")
        .unwrap_or_else(|_| PathBuf::from("/etc/resolv.conf"));
    let status = Command::new("bwrap")
        .args([
            "--unshare-user",
            "--unshare-net",
            // Everything started inside ends with it.
            "--unshare-pid",
            "--uid",
            "0",
            "--gid",
            "0",
            "--cap-add",
            "ALL",
            "--dev-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            "--tmpfs",
            "/run",
            "--die-with-parent",
        ])
        .arg("--ro-bind")
        .arg(resolv.path())
        .arg(&resolv_at)
        .arg(std::env::current_exe()?)
        .args([
            "--exact",
            test,
            "--include-ignored",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env(INSIDE, "1")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("all_proxy")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .status()
        .context("running bwrap")?;
    ensure!(
        status.success(),
        "{test} failed in its namespaces: {status}"
    );
    Ok(())
}

fn run(args: &[&str]) -> Result<()> {
    let output = Command::new(args[0])
        .args(&args[1..])
        .output()
        .with_context(|| format!("running {args:?}"))?;
    ensure!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// The lines `stream` writes, as they come.
fn lines_of(stream: impl std::io::Read + Send + 'static) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    rx
}

/// Waits for a line `want` takes, at most `within`; returns it with every
/// line before it.
fn wait_line(
    lines: &mpsc::Receiver<String>,
    within: Duration,
    want: impl Fn(&str) -> bool,
) -> Result<Vec<String>> {
    let deadline = std::time::Instant::now() + within;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let line = lines
            .recv_timeout(left)
            .map_err(|_| anyhow!("no such line within {within:?}; saw {seen:#?}"))?;
        let done = want(&line);
        seen.push(line);
        if done {
            return Ok(seen);
        }
    }
}

/// The computer and the phone, each in a namespace of its own, on one
/// link. The computer's default route leads to the phone, which forwards
/// nothing: a packet for anywhere else is captured leaving, and goes no
/// further. The phone has no route beyond the link.
fn network() -> Result<()> {
    for ns in ["computer", "phone"] {
        run(&["ip", "netns", "add", ns])?;
        run(&["ip", "-n", ns, "link", "set", "lo", "up"])?;
        // IPv4 only, so the capture has one family to read.
        run(&[
            "ip",
            "netns",
            "exec",
            ns,
            "sysctl",
            "-qw",
            "net.ipv6.conf.all.disable_ipv6=1",
        ])?;
    }
    run(&[
        "ip", "link", "add", "eth0", "netns", "computer", "type", "veth", "peer", "name", "eth0",
        "netns", "phone",
    ])?;
    run(&[
        "ip",
        "-n",
        "computer",
        "addr",
        "add",
        &format!("{COMPUTER}/24"),
        "dev",
        "eth0",
    ])?;
    run(&["ip", "-n", "computer", "link", "set", "eth0", "up"])?;
    run(&[
        "ip", "-n", "computer", "route", "add", "default", "via", PHONE,
    ])?;
    run(&[
        "ip",
        "-n",
        "phone",
        "addr",
        "add",
        &format!("{PHONE}/24"),
        "dev",
        "eth0",
    ])?;
    run(&["ip", "-n", "phone", "link", "set", "eth0", "up"])?;
    Ok(())
}

/// Every IP packet on the computer's link, as `tcpdump` prints it.
fn capture() -> Result<(Child, mpsc::Receiver<String>)> {
    let mut child = Command::new("ip")
        .args([
            "netns", "exec", "computer", "tcpdump", "-i", "eth0", "-n", "-l",
        ])
        .args(["--immediate-mode", "-Z", "root", "ip or ip6"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting tcpdump")?;
    let errors = lines_of(child.stderr.take().context("tcpdump's errors")?);
    wait_line(&errors, WAIT, |line| line.contains("listening on")).context("tcpdump")?;
    std::thread::spawn(move || for _ in errors {});
    let lines = lines_of(child.stdout.take().context("tcpdump's output")?);
    Ok((child, lines))
}

/// A runtime whose every thread is in network namespace `ns`.
fn runtime_in(ns: &str) -> Result<Runtime> {
    let path = PathBuf::from(format!("/run/netns/{ns}"));
    std::thread::spawn(move || -> Result<Runtime> {
        let file = std::fs::File::open(&path)?;
        // Only this thread joins; it builds the runtime and ends.
        rustix::thread::move_into_link_name_space(
            file.as_fd(),
            Some(rustix::thread::LinkNameSpaceType::Network),
        )
        .with_context(|| format!("joining {}", path.display()))?;
        Ok(tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?)
    })
    .join()
    .map_err(|_| anyhow!("building the runtime for {ns} panicked"))?
}

/// Runs `work` on `runtime` and waits for it here.
fn on<T: Send + 'static>(
    runtime: &Runtime,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let (done, result) = mpsc::channel();
    runtime.spawn(async move {
        let _ = done.send(work.await);
    });
    result
        .recv()
        .map_err(|_| anyhow!("the work ended without an answer"))?
}

/// A daemon program running in the computer's namespace; killed if the
/// test ends before it stops it.
struct Daemon {
    child: Option<Child>,
    what: &'static str,
    /// Its log's lines from its start, as they come.
    log: mpsc::Receiver<String>,
    /// The lines `logged` has read so far.
    read: std::cell::RefCell<Vec<String>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Daemon {
    /// Starts `program` and returns once it serves its control socket.
    fn start(program: &Path, what: &'static str) -> Result<Self> {
        let mut child = Command::new("ip")
            .args(["netns", "exec", "computer"])
            .arg(program)
            .arg("run")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting the {what}"))?;
        let lines = lines_of(child.stderr.take().context("the daemon's log")?);
        let started = wait_line(&lines, WAIT, |line| {
            line.contains("river-pilot-daemon running")
        })
        .with_context(|| format!("the {what} never started"))?;
        // Every line is read, so it never blocks on a full pipe, kept for
        // `logged`, and printed: a test that fails shows them.
        let (log, kept) = mpsc::channel();
        std::thread::spawn(move || {
            for line in started.into_iter().chain(lines) {
                eprintln!("[{what}] {line}");
                let _ = log.send(line);
            }
        });
        Ok(Self {
            child: Some(child),
            what,
            log: kept,
            read: std::cell::RefCell::default(),
        })
    }

    /// Waits until its log has said each of `texts`, in any order.
    fn logged(&self, texts: &[&str]) -> Result<()> {
        let mut unsaid: Vec<&str> = texts.to_vec();
        let deadline = std::time::Instant::now() + WAIT;
        while !unsaid.is_empty() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let line = self
                .log
                .recv_timeout(left)
                .map_err(|_| anyhow!("the {} never logged {unsaid:?}", self.what))?;
            unsaid.retain(|text| !line.contains(text));
            self.read.borrow_mut().push(line);
        }
        Ok(())
    }

    /// Stops it as `stop` does, and returns every line of its log, from
    /// its start to its end.
    fn stop_with_log(mut self) -> Result<Vec<String>> {
        let log = std::mem::replace(&mut self.log, mpsc::channel().1);
        let mut lines = self.read.take();
        self.stop()?;
        // The process has ended: its log's writer ends at the pipe's end.
        lines.extend(log.iter());
        Ok(lines)
    }

    /// Stops it as `river-pilot daemon stop` does, with SIGTERM, and waits.
    fn stop(mut self) -> Result<()> {
        let mut child = self.child.take().context("stopped already")?;
        let pid = rustix::process::Pid::from_raw(i32::try_from(child.id())?)
            .context("the daemon's pid")?;
        rustix::process::kill_process(pid, rustix::process::Signal::TERM)?;
        let (done, waited) = mpsc::channel();
        std::thread::spawn(move || {
            let status = child.wait();
            let _ = done.send(status);
        });
        let status = waited
            .recv_timeout(WAIT)
            .map_err(|_| anyhow!("the {} did not stop", self.what))??;
        ensure!(status.success(), "the {} stopped with {status}", self.what);
        Ok(())
    }
}

/// A phone's chip key: P-256, signing DER, as the Secure Enclave and
/// Android Keystore do.
struct Chip(EcdsaKeyPair);

impl Chip {
    fn new() -> Result<Arc<Self>> {
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())
                .map_err(|_| anyhow!("making a chip key"))?;
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref())
            .map_err(|_| anyhow!("reading a chip key"))?;
        Ok(Arc::new(Self(key)))
    }

    fn public_key(&self) -> &[u8] {
        self.0.public_key().as_ref()
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        Ok(self
            .0
            .sign(&SystemRandom::new(), message)
            .map_err(|_| anyhow!("signing"))?
            .as_ref()
            .to_vec())
    }
}

impl river_pilot_phone_client::Signer for Chip {
    fn public_key(&self) -> Result<Vec<u8>, river_pilot_phone_client::SignerError> {
        Ok(Chip::public_key(self).to_vec())
    }

    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, river_pilot_phone_client::SignerError> {
        Chip::sign(self, &message).map_err(|_| river_pilot_phone_client::SignerError::Failed {
            reason: "the test key did not sign".into(),
        })
    }
}

/// Accepts only a certificate whose public key hashes to `pin`, as the apps
/// pin the computer's key from the pairing link.
#[derive(Debug)]
struct Pinned {
    pin: Vec<u8>,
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
        let certificate = webpki::EndEntityCert::try_from(end_entity)
            .map_err(|error| rustls::Error::General(format!("{error}")))?;
        let spki = certificate.subject_public_key_info();
        if sha2::Sha256::digest(spki.as_ref()).as_slice() == self.pin.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("not the pinned key".into()))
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

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Where a phone reaches the computer's `wss://` path, and the key it pins.
#[derive(Clone, Debug)]
struct Wss {
    url: String,
    pin: Vec<u8>,
}

async fn next(socket: &mut Socket) -> Result<Value> {
    loop {
        let message = timeout(WAIT, socket.next())
            .await
            .context("the computer said nothing")?
            .context("the socket ended")??;
        match message {
            Message::Text(text) => return Ok(serde_json::from_str(&text)?),
            Message::Close(frame) => bail!("the computer closed the socket: {frame:?}"),
            _ => {}
        }
    }
}

/// A `wss://` session, as an app from before Iroh holds one: welcomed, with
/// the computer's host id for its calls.
struct Old {
    socket: Socket,
    welcome: Value,
    host: String,
}

impl Old {
    /// Opens a socket to `wss`, says `chip`'s hello for an already-paired
    /// phone, and reads its welcome.
    async fn open(wss: &Wss, chip: &Chip) -> Result<Self> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned {
                pin: wss.pin.clone(),
                provider,
            }))
            .with_no_client_auth();
        let url = url::Url::parse(&wss.url)?;
        let address = format!(
            "{}:{}",
            url.host_str().context("no host")?,
            url.port().context("no port")?
        );
        let stream = TcpStream::connect(&address).await?;
        let (mut socket, _) = timeout(
            WAIT,
            client_async_tls_with_config(
                wss.url.as_str().into_client_request()?,
                stream,
                None,
                Some(Connector::Rustls(Arc::new(config))),
            ),
        )
        .await
        .context("the TLS handshake took too long")??;
        let frame: DaemonFrame = serde_json::from_value(next(&mut socket).await?)?;
        let DaemonFrame::Challenge { nonce, .. } = frame else {
            bail!("expected a challenge, got {frame:?}");
        };
        let nonce: [u8; NONCE_BYTES] = URL_SAFE_NO_PAD
            .decode(&nonce)?
            .try_into()
            .map_err(|_| anyhow!("a nonce of the wrong length"))?;
        let pin: [u8; 32] = wss
            .pin
            .clone()
            .try_into()
            .map_err(|_| anyhow!("a pin of the wrong length"))?;
        let hello = PhoneFrame::Hello {
            public_key: URL_SAFE_NO_PAD.encode(chip.public_key()),
            signature: URL_SAFE_NO_PAD.encode(chip.sign(&signed_message(&nonce, Some(&pin)))?),
            pairing: None,
        };
        socket
            .send(Message::Text(serde_json::to_string(&hello)?.into()))
            .await?;
        let welcome = next(&mut socket).await?;
        ensure!(welcome["type"] == "welcome", "not welcomed: {welcome}");
        let hosts = next(&mut socket).await?;
        ensure!(hosts["type"] == "hosts", "{hosts}");
        let host = hosts["hosts"][0]["id"]
            .as_str()
            .context("no host")?
            .to_owned();
        Ok(Self {
            socket,
            welcome,
            host,
        })
    }

    /// A call, answered.
    async fn call(&mut self, id: u64) -> Result<()> {
        let call =
            json!({"type": "call", "host": self.host, "id": id, "call": "snapshot", "args": {}});
        self.socket
            .send(Message::Text(call.to_string().into()))
            .await?;
        loop {
            let frame = next(&mut self.socket).await?;
            if frame["id"] == id {
                ensure!(frame["type"] == "result", "{frame}");
                return Ok(());
            }
        }
    }

    fn device(&self) -> Result<String> {
        Ok(self.welcome["device"]
            .as_str()
            .context("the welcome names no device")?
            .to_owned())
    }
}

/// Where the `iroh` offer of a `wss://` welcome says to dial.
fn offered(welcome: &Value) -> Result<DaemonAddress> {
    let iroh = &welcome["iroh"];
    let strings = |key: &str| -> Vec<String> {
        iroh[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    Ok(DaemonAddress {
        endpoint_id: iroh["endpoint"]
            .as_str()
            .context("the welcome offers no Iroh endpoint")?
            .to_owned(),
        relays: strings("relays"),
        lookup: match iroh["lookup"].as_str() {
            Some("public") => Lookup::Public,
            Some("none") | None => Lookup::None,
            Some(url) => Lookup::Custom { url: url.into() },
        },
        addrs: strings("addrs"),
    })
}

/// An updated app holding `chip`.
fn updated_app_of(chip: &Arc<Chip>) -> Result<Arc<PhoneClient>> {
    Ok(PhoneClient::new(
        river_pilot_phone_client::new_transport_secret(),
        chip.clone(),
        river_pilot_phone_client::DeviceInfo {
            platform: Platform::Ios,
            model: "iPhone 17 Pro".into(),
            os: "iOS 27.1".into(),
            app_version: "1.4".into(),
        },
        river_pilot_phone_client::EndpointConfig {
            port_mapping: false,
        },
        tokio::runtime::Handle::current(),
    )?)
}

/// A call on an Iroh session, answered.
async fn call_on(session: &Session, host: &str, id: u64) -> Result<()> {
    let call = json!({"type": "call", "host": host, "id": id, "call": "snapshot", "args": {}});
    session.send(call.to_string()).await?;
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let SessionEvent::Frame { text } =
            tokio::time::timeout_at(deadline, session.recv()).await??
        {
            let frame: Value = serde_json::from_str(&text)?;
            if frame["id"] == id {
                ensure!(frame["type"] == "result", "{frame}");
                return Ok(());
            }
        }
    }
}

/// Dials `address` and expects a welcome on the direct path.
async fn moved(app: &PhoneClient, address: DaemonAddress) -> Result<(Arc<Session>, Wss)> {
    let (session, welcome) = match timeout(WAIT, app.connect(address, None).next()).await?? {
        DialEvent::Welcomed { session, welcome } => (session, welcome),
        DialEvent::AwaitingApproval { .. } => bail!("a paired phone was asked to wait"),
    };
    let path = session.path();
    ensure!(path.kind == PathKind::Direct, "{path:?}");
    let wss = welcome
        .wss
        .context("the Iroh welcome tells no wss:// path, which a rollback needs")?;
    Ok((
        session,
        Wss {
            url: wss.url,
            pin: wss.pin,
        },
    ))
}

/// A backend call to whichever daemon runs.
fn backend(dirs: &Dirs, method: &str, params: Value) -> Result<Value> {
    control::session_call(
        dirs,
        json!({"request": "backend", "method": method, "params": params}),
        method,
        WAIT,
    )
}

/// Each paired phone's `pairedAt`, by id, as the running daemon lists them.
fn paired(dirs: &Dirs) -> Result<BTreeMap<String, String>> {
    let status = backend(dirs, "phones", json!({}))?;
    status["phones"]
        .as_array()
        .context("no phones listed")?
        .iter()
        .map(|phone| {
            Ok((
                phone["id"].as_str().context("no id")?.to_owned(),
                phone["pairedAt"]
                    .as_str()
                    .context("no pairedAt")?
                    .to_owned(),
            ))
        })
        .collect()
}

fn connections_toml(dirs: &Dirs) -> Result<toml::Table> {
    let path = dirs.config.with_file_name("connections.toml");
    Ok(toml::from_str(
        &std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?,
    )?)
}

/// The previous published `river-pilot/main` daemon, and this build's.
fn daemons() -> Result<(PathBuf, PathBuf)> {
    let old = PathBuf::from(
        std::env::var_os("RIVER_PILOT_OLD_DAEMON")
            .context("RIVER_PILOT_OLD_DAEMON names the previous published river-pilot-daemon")?,
    );
    Ok((old, PathBuf::from(env!("CARGO_BIN_EXE_river-pilot-daemon"))))
}

/// A home of its own for one computer's daemons, which every daemon this
/// run starts uses: settings, data, and a workspace.
fn home() -> Result<(tempfile::TempDir, Dirs)> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    let runtime_dir = home.path().join("run");
    let workspace = home.path().join("workspace");
    for dir in [&config_dir, &runtime_dir, &workspace] {
        std::fs::create_dir_all(dir)?;
    }
    // SAFETY: `in_namespaces` runs one test alone in a process of its own,
    // and this is called before it starts any thread.
    unsafe {
        common::seal(home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.path().join("data"));
        std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime_dir);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, home.path());
    std::fs::create_dir_all(&dirs.root)?;
    std::fs::write(
        &dirs.config,
        format!(
            "keepAwake = false\ndefaultWorkspace = {:?}\n",
            workspace.display()
        ),
    )?;
    Ok((home, dirs))
}

/// Seeds a computer's data directory as a pre-Iroh `wss://` install leaves it:
/// the phone TLS key (`phone-tls-key.der`) and pre-existing `paired_phones`
/// rows with no Iroh transport key or pairing generation, before any daemon
/// starts.
fn seed_wss_phones(
    dirs: &Dirs,
    port: u16,
    phones: &[(&Arc<Chip>, &str, &str)],
) -> Result<(Wss, Vec<String>, BTreeMap<String, String>)> {
    let identity = Identity::load_or_create(&dirs.root)?;
    let wss = Wss {
        url: format!("wss://{COMPUTER}:{port}/client"),
        pin: identity.pin().to_vec(),
    };
    let store = Store::open(&dirs.root)?;
    let mut ids = Vec::with_capacity(phones.len());
    let mut rows = BTreeMap::new();
    for (chip, name, paired_at) in phones {
        let id = device_id(chip.public_key());
        store.pair_phone(&PairedPhone {
            id: id.clone(),
            name: (*name).into(),
            platform: Platform::Ios,
            public_key: URL_SAFE_NO_PAD.encode(chip.public_key()),
            paired_at: (*paired_at).into(),
            last_seen_at: Some((*paired_at).into()),
            ..Default::default()
        })?;
        ids.push(id.clone());
        rows.insert(id, (*paired_at).into());
    }
    drop(store);
    Ok((wss, ids, rows))
}

/// An updated app pairing over Iroh with a version 2 code: it waits for Allow,
/// which the test gives through the running daemon.
fn pair_over_iroh(
    dirs: &Dirs,
    phone_side: &Runtime,
    chip: &Arc<Chip>,
    name: &str,
) -> Result<(Arc<PhoneClient>, Arc<Session>, Welcome, DaemonAddress)> {
    let offer = backend(dirs, "phone_pair", json!({}))?;
    let PairingLink::V2 { daemon, code, .. } =
        river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("no link")?)?
    else {
        bail!("the daemon made a link that is not version 2");
    };
    let (app, dial) = on(phone_side, {
        let (chip, daemon, name) = (chip.clone(), daemon.clone(), name.to_owned());
        async move {
            let app = updated_app_of(&chip)?;
            let dial = app.connect(
                daemon,
                Some(river_pilot_phone_client::PairingClaim { code, name }),
            );
            match timeout(WAIT, dial.next()).await?? {
                DialEvent::AwaitingApproval { .. } => Ok((app, dial)),
                DialEvent::Welcomed { .. } => bail!("welcomed before Allow"),
            }
        }
    })?;
    let state = backend(dirs, "phone_pair_state", json!({"offer": offer["offer"]}))?;
    backend(dirs, "phone_allow", json!({"attempt": state["attempt"]}))?;
    let (session, welcome) = on(phone_side, async move {
        match timeout(WAIT, dial.next()).await?? {
            DialEvent::Welcomed { session, welcome } => Ok((session, welcome)),
            DialEvent::AwaitingApproval { .. } => bail!("still waiting after Allow"),
        }
    })?;
    ensure!(
        session.path().kind == PathKind::Direct,
        "{:?}",
        session.path()
    );
    Ok((app, session, welcome, daemon))
}

/// Dials `address` with an already-paired `chip`, expects a direct Iroh
/// welcome (never `AwaitingApproval`), verifies its `device` id, runs one
/// answered call, and returns the welcome.
fn connect_over_iroh(
    phone_side: &Runtime,
    chip: &Arc<Chip>,
    address: &DaemonAddress,
    expected_device: &str,
    call_id: u64,
) -> Result<Welcome> {
    on(phone_side, {
        let (chip, address, expected_device) =
            (chip.clone(), address.clone(), expected_device.to_owned());
        async move {
            let app = updated_app_of(&chip)?;
            let (session, welcome) =
                match timeout(WAIT, app.connect(address, None).next()).await?? {
                    DialEvent::Welcomed { session, welcome } => (session, welcome),
                    DialEvent::AwaitingApproval { .. } => bail!("a paired phone was asked to wait"),
                };
            let path = session.path();
            ensure!(path.kind == PathKind::Direct, "{path:?}");
            ensure!(
                welcome.device == expected_device,
                "welcomed as {}, expected {expected_device}",
                welcome.device
            );
            call_on(&session, &welcome.host_id, call_id).await?;
            session.shutdown();
            app.shutdown();
            Ok(welcome)
        }
    })
}

/// Reconnects an already-paired phone over Iroh until startup's asynchronous
/// `after_settings` task has populated `welcome.fallback`, failing at once if
/// a different fallback appears or if `WAIT` elapses without one.
fn wait_for_fallback(
    phone_side: &Runtime,
    chip: &Arc<Chip>,
    address: &DaemonAddress,
    expected_device: &str,
    expected_fallback: &WssAddress,
    call_id: u64,
) -> Result<()> {
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        let welcome = connect_over_iroh(phone_side, chip, address, expected_device, call_id)?;
        match welcome.fallback.as_ref() {
            Some(found) if found == expected_fallback => return Ok(()),
            Some(other) => {
                bail!("welcome fallback {other:?} did not match expected {expected_fallback:?}")
            }
            None if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            None => bail!("welcome never populated expected fallback within {WAIT:?}"),
        }
    }
}

/// Whether anything takes a TCP connection at `COMPUTER:port`, asked from
/// the phone.
fn tcp_open(phone_side: &Runtime, port: u16) -> Result<bool> {
    on(phone_side, async move {
        Ok(TcpStream::connect((COMPUTER, port)).await.is_ok())
    })
}

#[test]
#[ignore = "nightly: N-1 published daemon version matrix, in network namespaces"]
fn n_minus_one_and_new_daemon_upgrade_rollback_and_reupgrade() -> Result<()> {
    in_namespaces(
        "n_minus_one_and_new_daemon_upgrade_rollback_and_reupgrade",
        n_minus_one_matrix,
    )
}

/// Real N-1 rolling upgrade and rollback between the previous published
/// `river-pilot/main` daemon and this build on one data directory:
///
/// 1. N-1 starts on a clean data directory and pairs Ada over Iroh.
/// 2. This build upgrades on that directory: Ada reconnects directly to the
///    same endpoint without re-pairing, Bob pairs, and settings change.
/// 3. Rollback to N-1 on the upgraded store and settings: Ada and Bob both
///    reconnect directly, settings stay intact, and Carol pairs.
/// 4. Updating to this build again: all three phones reconnect directly to
///    the same endpoint with every row and setting preserved.
fn n_minus_one_matrix() -> Result<()> {
    let (old_daemon, new_daemon) = daemons()?;
    let (_home, dirs) = home()?;
    let port: u16 = 7843;
    std::fs::write(
        dirs.config.with_file_name("connections.toml"),
        format!(
            "phones = true\nrelays = \"none\"\nlookup = \"none\"\nlisten = [\"{COMPUTER}\"]\nport = {port}\n"
        ),
    )?;
    network()?;
    let phone_side = runtime_in("phone")?;
    let (ada, bob, carol) = (Chip::new()?, Chip::new()?, Chip::new()?);

    // 1. Previous published daemon (N-1): pairs Ada over Iroh.
    let daemon = Daemon::start(&old_daemon, "N-1 daemon")?;
    daemon.logged(&[IROH_READY])?;
    let (app, session, ada_welcome, address) =
        pair_over_iroh(&dirs, &phone_side, &ada, "Ada's iPhone")?;
    on(&phone_side, {
        let (session, host) = (session.clone(), ada_welcome.host_id.clone());
        async move { call_on(&session, &host, 1).await }
    })?;
    session.shutdown();
    app.shutdown();
    let rows_1 = paired(&dirs)?;
    ensure!(
        rows_1.len() == 1 && rows_1.contains_key(&ada_welcome.device),
        "{rows_1:?}"
    );
    daemon.stop()?;

    // 2. Upgrade to this build: Ada stays paired, Bob pairs, settings change.
    let daemon = Daemon::start(&new_daemon, "new daemon")?;
    daemon.logged(&[IROH_READY])?;
    ensure!(paired(&dirs)? == rows_1, "Ada's row changed on upgrade");
    connect_over_iroh(&phone_side, &ada, &address, &ada_welcome.device, 2)?;
    let (app, session, bob_welcome, bob_address) =
        pair_over_iroh(&dirs, &phone_side, &bob, "Bob's iPhone")?;
    ensure!(
        bob_address.endpoint_id == address.endpoint_id,
        "endpoint id changed across upgrade: {} vs {}",
        bob_address.endpoint_id,
        address.endpoint_id
    );
    on(&phone_side, {
        let (session, host) = (session.clone(), bob_welcome.host_id.clone());
        async move { call_on(&session, &host, 2).await }
    })?;
    let status = backend(&dirs, "phones", json!({}))?;
    let listed = status["phones"]
        .as_array()
        .and_then(|phones| {
            phones
                .iter()
                .find(|phone| phone["id"] == bob_welcome.device.as_str())
        })
        .context("Bob is not listed")?;
    ensure!(listed["path"] == "direct", "{listed}");
    session.shutdown();
    app.shutdown();
    let rows_2 = paired(&dirs)?;
    ensure!(
        rows_2.len() == 2
            && rows_2.get(&ada_welcome.device) == rows_1.get(&ada_welcome.device)
            && rows_2.contains_key(&bob_welcome.device),
        "{rows_2:?} against {rows_1:?}"
    );
    // A setting changed on the upgraded build survives rollback and re-upgrade.
    control::session_call(
        &dirs,
        json!({"request": "act", "action": {"action": "set_config", "patch": {"connections": {"portMapping": true}}}}),
        "set_config",
        WAIT,
    )?;
    let changed = connections_toml(&dirs)?;
    ensure!(changed["portMapping"].as_bool() == Some(true), "{changed}");
    daemon.stop()?;

    // 3. Rollback to N-1 on the upgraded store and settings: Ada and Bob stay
    // paired, Carol pairs during rollback.
    let daemon = Daemon::start(&old_daemon, "N-1 daemon, rolled back")?;
    daemon.logged(&[IROH_READY])?;
    ensure!(
        connections_toml(&dirs)? == changed,
        "rollback altered connections.toml"
    );
    ensure!(paired(&dirs)? == rows_2, "rollback altered paired rows");
    connect_over_iroh(&phone_side, &ada, &address, &ada_welcome.device, 3)?;
    connect_over_iroh(&phone_side, &bob, &address, &bob_welcome.device, 3)?;
    let (app, session, carol_welcome, carol_address) =
        pair_over_iroh(&dirs, &phone_side, &carol, "Carol's iPhone")?;
    ensure!(
        carol_address.endpoint_id == address.endpoint_id,
        "endpoint id changed on rollback: {} vs {}",
        carol_address.endpoint_id,
        address.endpoint_id
    );
    on(&phone_side, {
        let (session, host) = (session.clone(), carol_welcome.host_id.clone());
        async move { call_on(&session, &host, 3).await }
    })?;
    session.shutdown();
    app.shutdown();
    let rows_3 = paired(&dirs)?;
    ensure!(
        rows_3.len() == 3
            && rows_3.get(&ada_welcome.device) == rows_2.get(&ada_welcome.device)
            && rows_3.get(&bob_welcome.device) == rows_2.get(&bob_welcome.device)
            && rows_3.contains_key(&carol_welcome.device),
        "{rows_3:?} against {rows_2:?}"
    );
    daemon.stop()?;

    // 4. Re-upgrade to this build: all three phones reconnect directly.
    let daemon = Daemon::start(&new_daemon, "new daemon, again")?;
    daemon.logged(&[IROH_READY])?;
    ensure!(
        connections_toml(&dirs)? == changed,
        "re-upgrade altered connections.toml"
    );
    ensure!(paired(&dirs)? == rows_3, "re-upgrade altered paired rows");
    connect_over_iroh(&phone_side, &ada, &address, &ada_welcome.device, 4)?;
    connect_over_iroh(&phone_side, &bob, &address, &bob_welcome.device, 4)?;
    connect_over_iroh(&phone_side, &carol, &address, &carol_welcome.device, 4)?;
    ensure!(paired(&dirs)? == rows_3, "nobody paired again");
    daemon.stop()?;
    Ok(())
}

#[test]
#[ignore = "nightly: N-1 published daemon version matrix, in network namespaces"]
fn old_and_new_phones_and_computers_in_every_order() -> Result<()> {
    in_namespaces("old_and_new_phones_and_computers_in_every_order", matrix)
}

/// Pre-Iroh `phones.toml` migration on this build, with seeded pre-Iroh
/// `wss://` phone rows and TLS key, followed by rollback to the previous
/// published daemon and re-upgrade, with wire-level isolation proof:
///
/// 1. This build migrates `phones.toml` to `connections.toml` (public relays
///    and lookup, port mapping off) keeping every row; the older `wss://` app
///    carries on over `wss://`; the updated app hears the `iroh` offer and
///    moves to Iroh directly, keeping its chip key and row; settings change.
/// 2. Rollback to N-1 on the migrated directory: both the `wss://` app and
///    the moved Iroh app keep working with every row and setting preserved.
/// 3. This build again: nothing migrates twice and both apps keep working.
/// 4. Wire capture proves the migrated daemon asked the phone nameserver for
///    n0's relays and lookup and sent zero packets anywhere else.
fn matrix() -> Result<()> {
    let (old_daemon, new_daemon) = daemons()?;
    let (_home, dirs) = home()?;
    let port: u16 = 7843;
    // A computer that let phones in before Iroh, at its address on the link.
    std::fs::write(
        dirs.config.with_file_name("phones.toml"),
        format!("enabled = true\naddress = \"{COMPUTER}\"\nport = {port}\n"),
    )?;

    let older_app = Chip::new()?;
    let updated_app = Chip::new()?;
    let (wss, seeded_ids, rows) = seed_wss_phones(
        &dirs,
        port,
        &[
            (&older_app, "Ada's old iPhone", "2026-11-29T08:00:00.000Z"),
            (&updated_app, "Ada's new iPhone", "2026-11-29T08:01:00.000Z"),
        ],
    )?;
    let (older_device, updated_device) = (seeded_ids[0].clone(), seeded_ids[1].clone());

    network()?;
    let (mut tcpdump, captured) = capture()?;
    let phone_side = runtime_in("phone")?;

    // 1. This build's daemon, on the pre-Iroh phones.toml + seeded rows:
    //    it moves phones.toml to connections.toml.
    let daemon = Daemon::start(&new_daemon, "new daemon")?;
    daemon.logged(&[IROH_READY, WSS_LISTENING])?;
    ensure!(
        dirs.config.with_file_name("connections.moved").exists(),
        "migration did not write connections.moved"
    );
    let moved_to = connections_toml(&dirs)?;
    ensure!(moved_to["phones"].as_bool() == Some(true), "{moved_to}");
    ensure!(moved_to["relays"].as_str() == Some("public"), "{moved_to}");
    ensure!(moved_to["lookup"].as_str() == Some("public"), "{moved_to}");
    ensure!(
        moved_to["portMapping"].as_bool() == Some(false),
        "{moved_to}"
    );
    ensure!(
        moved_to["listen"]
            .as_array()
            .is_some_and(|listen| listen.len() == 1 && listen[0].as_str() == Some(COMPUTER)),
        "{moved_to}"
    );
    ensure!(
        moved_to["port"].as_integer() == Some(i64::from(port)),
        "{moved_to}"
    );
    ensure!(paired(&dirs)? == rows, "every row kept as it was");
    let (address, updated_wss, host_id, session, app) = on(&phone_side, {
        let (wss, older_app, updated_app, older_device, updated_device) = (
            wss.clone(),
            older_app.clone(),
            updated_app.clone(),
            older_device.clone(),
            updated_device.clone(),
        );
        async move {
            // Old phone, new daemon: wss:// as before; the offer it ignores.
            let mut older = Old::open(&wss, &older_app).await?;
            ensure!(older.device()? == older_device, "wrong older device id");
            ensure!(
                older.welcome["iroh"]["endpoint"].is_string(),
                "{}",
                older.welcome
            );
            older.call(1).await?;
            // New with new: the updated app hears the offer and moves.
            let updated = Old::open(&wss, &updated_app).await?;
            ensure!(
                updated.device()? == updated_device,
                "wrong updated device id"
            );
            let address = offered(&updated.welcome)?;
            ensure!(
                address.relays.iter().all(|relay| relay.contains("iroh"))
                    && !address.relays.is_empty(),
                "public relays offered: {:?}",
                address.relays
            );
            let app = updated_app_of(&updated_app)?;
            let (session, updated_wss) = moved(&app, address.clone()).await?;
            drop(updated);
            call_on(&session, &older.host, 1).await?;
            Ok((address, updated_wss, older.host, session, app))
        }
    })?;
    ensure!(
        updated_wss.url == wss.url && updated_wss.pin == wss.pin,
        "Iroh welcome wss details drifted: {updated_wss:?} vs {wss:?}"
    );
    ensure!(paired(&dirs)? == rows, "nobody paired again");
    let status = backend(&dirs, "phones", json!({}))?;
    let listed = status["phones"]
        .as_array()
        .and_then(|phones| {
            phones
                .iter()
                .find(|phone| phone["id"] == updated_device.as_str())
        })
        .context("the updated phone is not listed")?;
    ensure!(listed["path"] == "direct", "{listed}");
    session.shutdown();
    app.shutdown();
    // A setting changed through the running daemon, as Settings would: the
    // same public relays, named one by one. Neither the rollback nor the
    // next start moves phones.toml over it again.
    control::session_call(
        &dirs,
        json!({"request": "act", "action": {"action": "set_config", "patch": {"connections": {"relays": &address.relays}}}}),
        "set_config",
        WAIT,
    )?;
    let changed = connections_toml(&dirs)?;
    ensure!(
        changed["relays"]
            .as_array()
            .is_some_and(|relays| !relays.is_empty())
            && changed["port"] == moved_to["port"]
            && changed["listen"] == moved_to["listen"],
        "{changed}"
    );
    daemon.stop()?;

    // 2. Rollback to the previous published daemon (N-1): both the older
    //    wss:// app and the moved Iroh app keep working.
    let daemon = Daemon::start(&old_daemon, "N-1 daemon, rolled back")?;
    daemon.logged(&[IROH_READY, WSS_LISTENING])?;
    ensure!(
        connections_toml(&dirs)? == changed,
        "rollback overwrote connections.toml"
    );
    on(&phone_side, {
        let (wss, older_app, updated_app, older_device, address, host_id) = (
            wss.clone(),
            older_app.clone(),
            updated_app.clone(),
            older_device.clone(),
            address.clone(),
            host_id.clone(),
        );
        async move {
            let mut older = Old::open(&wss, &older_app).await?;
            ensure!(older.device()? == older_device, "wrong older device id");
            ensure!(
                older.welcome["iroh"]["endpoint"].as_str() == Some(address.endpoint_id.as_str()),
                "endpoint id changed on rollback: {}",
                older.welcome
            );
            older.call(2).await?;
            let app = updated_app_of(&updated_app)?;
            let (session, rolled_wss) = moved(&app, address).await?;
            ensure!(
                rolled_wss.url == wss.url && rolled_wss.pin == wss.pin,
                "N-1 welcome wss details drifted: {rolled_wss:?} vs {wss:?}"
            );
            call_on(&session, &host_id, 2).await?;
            session.shutdown();
            app.shutdown();
            Ok(())
        }
    })?;
    let rows_now = paired(&dirs)?;
    ensure!(
        rows_now == rows,
        "a rollback kept every row: {rows_now:?} against {rows:?}"
    );
    daemon.stop()?;

    // 3. This build's daemon again: nothing moves twice, and both apps carry
    //    on at the same endpoint.
    let daemon = Daemon::start(&new_daemon, "new daemon, again")?;
    daemon.logged(&[IROH_READY, WSS_LISTENING])?;
    ensure!(
        connections_toml(&dirs)? == changed,
        "the settings were moved again, over a change made after the move"
    );
    on(&phone_side, {
        let (wss, older_app, updated_app, older_device, host_id) = (
            wss.clone(),
            older_app.clone(),
            updated_app.clone(),
            older_device,
            host_id,
        );
        async move {
            let mut older = Old::open(&wss, &older_app).await?;
            ensure!(older.device()? == older_device, "wrong older device id");
            ensure!(
                older.welcome["iroh"]["endpoint"].as_str() == Some(address.endpoint_id.as_str()),
                "endpoint id changed on re-upgrade: {}",
                older.welcome
            );
            older.call(3).await?;
            let app = updated_app_of(&updated_app)?;
            let (session, again_wss) = moved(&app, address).await?;
            ensure!(
                again_wss.url == wss.url && again_wss.pin == wss.pin,
                "re-upgrade welcome wss details drifted: {again_wss:?} vs {wss:?}"
            );
            call_on(&session, &host_id, 3).await?;
            session.shutdown();
            app.shutdown();
            Ok(())
        }
    })?;
    ensure!(paired(&dirs)? == rows, "nobody paired again");
    daemon.stop()?;

    // Nothing left the computer but to the phone. A packet of the test's
    // own, captured after everything before it, proves the capture is read
    // to its end.
    let marker = on(&runtime_in("computer")?, async {
        let socket = std::net::UdpSocket::bind((COMPUTER, 0))?;
        socket.send_to(b"river-pilot network test", (PHONE, 9))?;
        Ok(socket.local_addr()?.port())
    })?;
    let lines = wait_line(&captured, WAIT, |line| {
        line.contains(&format!("{COMPUTER}.{marker} > {PHONE}.9"))
    })?;
    // The move turned n0's public relays and lookup on, and the daemon
    // asked for their names: the questions are on the wire, to the phone,
    // the only nameserver it has. Proof that "nowhere else" below is not
    // empty because nothing was ever tried.
    let asked = |name: &str| {
        lines.iter().any(|line| {
            line.contains(&format!("{COMPUTER}."))
                && line.contains(&format!("> {PHONE}.53:"))
                && line.contains(name)
        })
    };
    for line in lines.iter().filter(|line| line.contains("iroh.link.")) {
        eprintln!("asked for n0's names: {line}");
    }
    ensure!(
        asked(".relay.n0.iroh.link."),
        "the daemon never asked for n0's relays: {lines:#?}"
    );
    ensure!(
        asked("dns.iroh.link."),
        "the daemon never asked for n0's lookup: {lines:#?}"
    );
    let link = |address: &str| address.starts_with(COMPUTER) || address.starts_with(PHONE);
    let elsewhere: Vec<&String> = lines
        .iter()
        .filter(|line| {
            let mut words = line
                .split_whitespace()
                .skip_while(|word| *word != "IP" && *word != "IP6");
            let (_, from, _, to) = (words.next(), words.next(), words.next(), words.next());
            !(from.is_some_and(link) && to.is_some_and(link))
        })
        .collect();
    ensure!(
        elsewhere.is_empty(),
        "packets went elsewhere: {elsewhere:#?}"
    );
    // tcpdump's AppArmor profile refuses signals from inside the
    // namespaces; it dies with them as this process ends.
    if tcpdump.kill().is_ok() {
        let _ = tcpdump.wait();
    }
    Ok(())
}

#[test]
#[ignore = "nightly: N-1 published daemon version matrix, in network namespaces"]
fn a_phone_paired_over_iroh_on_chosen_addresses_is_served_after_a_rollback() -> Result<()> {
    in_namespaces(
        "a_phone_paired_over_iroh_on_chosen_addresses_is_served_after_a_rollback",
        iroh_first_on_chosen_addresses,
    )
}

/// A computer that never served `wss://`, listening on an address the user
/// chose, pairs Ada over Iroh: it provides a rollback's fallback (the
/// address, the port and the key's pin, in `phones.toml` and the welcome)
/// and listens nowhere for it. Rolled back to the previous published daemon,
/// Ada keeps connecting over Iroh with the same endpoint, fallback, and row,
/// `wss://` stays off, and Bob pairs over Iroh. Updated again: both Ada and
/// Bob reconnect directly over Iroh with nobody pairing again.
fn iroh_first_on_chosen_addresses() -> Result<()> {
    let (old_daemon, new_daemon) = daemons()?;
    let (_home, dirs) = home()?;
    let port: u16 = 7843;
    std::fs::write(
        dirs.config.with_file_name("connections.toml"),
        format!(
            "phones = true\nrelays = \"none\"\nlookup = \"none\"\nlisten = [\"{COMPUTER}\"]\nport = {port}\n"
        ),
    )?;
    let phones_toml = dirs.config.with_file_name("phones.toml");
    let marker = dirs.config.with_file_name("connections.moved");
    network()?;
    let phone_side = runtime_in("phone")?;
    let (ada, bob) = (Chip::new()?, Chip::new()?);

    // 1. This build: Ada pairs over Iroh.
    let daemon = Daemon::start(&new_daemon, "new daemon")?;
    daemon.logged(&[IROH_READY])?;
    let (app, session, welcome, address) =
        pair_over_iroh(&dirs, &phone_side, &ada, "Ada's iPhone")?;
    ensure!(welcome.wss.is_none(), "this computer never served wss://");
    let fallback = welcome
        .fallback
        .clone()
        .context("the welcome provides no fallback for a rollback")?;
    let named = url::Url::parse(&fallback.url)?;
    ensure!(
        named.host_str() == Some(COMPUTER) && named.port() == Some(port),
        "the fallback names {}, not the chosen address",
        fallback.url
    );
    let provided: toml::Table = toml::from_str(&std::fs::read_to_string(&phones_toml)?)?;
    ensure!(
        provided.len() == 3
            && provided["enabled"].as_bool() == Some(true)
            && provided["address"].as_str() == Some(COMPUTER)
            && provided["port"].as_integer() == Some(i64::from(port)),
        "phones.toml as a build from before Iroh reads it: {provided}"
    );
    ensure!(
        dirs.root.join("phone-tls-key.der").exists(),
        "no TLS key behind the fallback's pin"
    );
    ensure!(
        !tcp_open(&phone_side, port)?,
        "this build listens at the fallback"
    );
    on(&phone_side, {
        let (session, host) = (session.clone(), welcome.host_id.clone());
        async move { call_on(&session, &host, 1).await }
    })?;
    let rows = paired(&dirs)?;
    session.shutdown();
    app.shutdown();
    // Ada comes back, as a phone does every day: her welcome provides the
    // same fallback, not only the one at pairing.
    let again = connect_over_iroh(&phone_side, &ada, &address, &welcome.device, 2)?;
    ensure!(
        again.fallback.as_ref() == Some(&fallback),
        "a returning phone's welcome provides {:?}, not {fallback:?}",
        again.fallback
    );
    // Over this build's whole run, to its end: it never served wss://, and
    // the pairing never marked the computer as one that had.
    let log = daemon.stop_with_log()?;
    let served: Vec<&String> = log
        .iter()
        .filter(|line| line.contains(WSS_LISTENING))
        .collect();
    ensure!(served.is_empty(), "this build served wss://: {served:?}");
    ensure!(!marker.exists(), "an Iroh pairing marked the computer");

    // 2. Rollback to the previous published daemon (N-1): Ada stays served
    //    over Iroh with the same fallback, wss:// stays off, and Bob pairs.
    let daemon = Daemon::start(&old_daemon, "N-1 daemon")?;
    daemon.logged(&[IROH_READY])?;
    ensure!(
        !tcp_open(&phone_side, port)?,
        "N-1 listens at the fallback without connections.moved"
    );
    wait_for_fallback(&phone_side, &ada, &address, &welcome.device, &fallback, 3)?;
    let (app, session, bob_welcome, bob_address) =
        pair_over_iroh(&dirs, &phone_side, &bob, "Bob's iPhone")?;
    ensure!(
        bob_address.endpoint_id == address.endpoint_id,
        "endpoint id changed on rollback"
    );
    ensure!(
        bob_welcome.fallback.as_ref() == Some(&fallback),
        "Bob's welcome provides {:?}, not {fallback:?}",
        bob_welcome.fallback
    );
    on(&phone_side, {
        let (session, host) = (session.clone(), bob_welcome.host_id.clone());
        async move { call_on(&session, &host, 3).await }
    })?;
    session.shutdown();
    app.shutdown();
    let rows_rolled = paired(&dirs)?;
    ensure!(
        rows_rolled.len() == 2
            && rows_rolled.get(&welcome.device) == rows.get(&welcome.device)
            && rows_rolled.contains_key(&bob_welcome.device),
        "{rows_rolled:?} against {rows:?}"
    );
    let log = daemon.stop_with_log()?;
    let served: Vec<&String> = log
        .iter()
        .filter(|line| line.contains(WSS_LISTENING))
        .collect();
    ensure!(served.is_empty(), "N-1 served wss://: {served:?}");
    ensure!(!marker.exists(), "N-1 wrote connections.moved");
    let provided_after: toml::Table = toml::from_str(&std::fs::read_to_string(&phones_toml)?)?;
    ensure!(
        provided_after == provided,
        "phones.toml drifted on rollback: {provided_after} vs {provided}"
    );

    // 3. This build again: both Ada and Bob reconnect over Iroh without
    //    re-pairing, the fallback stays populated, and wss:// stays off.
    let daemon = Daemon::start(&new_daemon, "new daemon, again")?;
    daemon.logged(&[IROH_READY])?;
    ensure!(!tcp_open(&phone_side, port)?, "this build listens over TCP");
    ensure!(!marker.exists(), "connections.moved appeared on re-upgrade");
    wait_for_fallback(&phone_side, &ada, &address, &welcome.device, &fallback, 4)?;
    connect_over_iroh(&phone_side, &bob, &address, &bob_welcome.device, 4)?;
    ensure!(paired(&dirs)? == rows_rolled, "nobody paired again");
    let log = daemon.stop_with_log()?;
    let served: Vec<&String> = log
        .iter()
        .filter(|line| line.contains(WSS_LISTENING))
        .collect();
    ensure!(served.is_empty(), "this build served wss://: {served:?}");
    ensure!(!marker.exists(), "connections.moved appeared on re-upgrade");

    // 4. A phone paired over wss:// during a pre-Iroh rollback (a row with no
    //    transport key or pairing id): starting this build runs
    //    `mark_a_rollbacks_pairing`, writes `connections.moved`, serves wss://
    //    at the exact fallback address and pin, and lets that phone move to
    //    Iroh while existing Iroh phones keep working.
    let carol = Chip::new()?;
    let carol_id = device_id(carol.public_key());
    let carol_paired_at = "2026-11-29T09:00:00.000Z";
    {
        let store = Store::open(&dirs.root)?;
        store.pair_phone(&PairedPhone {
            id: carol_id.clone(),
            name: "Carol's iPhone".into(),
            platform: Platform::Ios,
            public_key: URL_SAFE_NO_PAD.encode(carol.public_key()),
            paired_at: carol_paired_at.into(),
            last_seen_at: Some(carol_paired_at.into()),
            ..Default::default()
        })?;
    }
    let mut rows_with_carol = rows_rolled;
    rows_with_carol.insert(carol_id.clone(), carol_paired_at.into());
    let fallback_wss = Wss {
        url: fallback.url.clone(),
        pin: fallback.pin.clone(),
    };
    let daemon = Daemon::start(&new_daemon, "new daemon, with rollback wss pairing")?;
    daemon.logged(&[IROH_READY, WSS_LISTENING])?;
    ensure!(
        marker.exists(),
        "a pre-Iroh wss:// row did not write connections.moved"
    );
    on(&phone_side, {
        let (fallback_wss, carol, carol_id, expected_endpoint) =
            (fallback_wss, carol, carol_id, address.endpoint_id.clone());
        async move {
            let carol_old = Old::open(&fallback_wss, &carol).await?;
            ensure!(carol_old.device()? == carol_id, "wrong Carol device id");
            let offer = offered(&carol_old.welcome)?;
            ensure!(
                offer.endpoint_id == expected_endpoint,
                "offered endpoint {} != {expected_endpoint}",
                offer.endpoint_id
            );
            let app = updated_app_of(&carol)?;
            let (session, moved_wss) = moved(&app, offer).await?;
            ensure!(
                moved_wss.url == fallback_wss.url && moved_wss.pin == fallback_wss.pin,
                "moved wss details drifted: {moved_wss:?} vs {fallback_wss:?}"
            );
            let host = carol_old.host.clone();
            drop(carol_old);
            call_on(&session, &host, 5).await?;
            session.shutdown();
            app.shutdown();
            Ok(())
        }
    })?;
    connect_over_iroh(&phone_side, &ada, &address, &welcome.device, 5)?;
    connect_over_iroh(&phone_side, &bob, &address, &bob_welcome.device, 5)?;
    ensure!(paired(&dirs)? == rows_with_carol, "nobody paired again");
    daemon.stop()?;
    Ok(())
}

#[test]
#[ignore = "nightly: N-1 published daemon version matrix, in network namespaces"]
fn a_computer_on_every_network_provides_nothing_for_a_rollback() -> Result<()> {
    in_namespaces(
        "a_computer_on_every_network_provides_nothing_for_a_rollback",
        every_network_provides_nothing,
    )
}

/// A computer listening on every network, as a fresh install does, pairs
/// Ada over Iroh and provides nothing for a pre-Iroh rollback: no
/// `phones.toml`, no TLS key, no fallback in the welcome, and no TCP
/// listener. Rolled back to the previous published daemon, it still opens no
/// TCP listener, writes no `phones.toml`, keeps Ada's row, and serves her over
/// Iroh.
fn every_network_provides_nothing() -> Result<()> {
    let (old_daemon, new_daemon) = daemons()?;
    let (_home, dirs) = home()?;
    let port: u16 = 7843;
    std::fs::write(
        dirs.config.with_file_name("connections.toml"),
        format!(
            "phones = true\nrelays = \"none\"\nlookup = \"none\"\nlisten = \"all\"\nport = {port}\n"
        ),
    )?;
    network()?;
    let phone_side = runtime_in("phone")?;
    let ada = Chip::new()?;

    let daemon = Daemon::start(&new_daemon, "new daemon")?;
    daemon.logged(&[IROH_READY])?;
    let (app, session, welcome, address) =
        pair_over_iroh(&dirs, &phone_side, &ada, "Ada's iPhone")?;
    ensure!(welcome.wss.is_none(), "this computer never served wss://");
    ensure!(
        welcome.fallback.is_none(),
        "a computer on every network provided a fallback"
    );
    ensure!(
        !dirs.config.with_file_name("phones.toml").exists(),
        "phones.toml was written"
    );
    ensure!(
        !dirs.root.join("phone-tls-key.der").exists(),
        "a TLS key was made"
    );
    ensure!(
        !dirs.config.with_file_name("connections.moved").exists(),
        "an Iroh pairing marked the computer"
    );
    ensure!(!tcp_open(&phone_side, port)?, "this build listens over TCP");
    let rows = paired(&dirs)?;
    session.shutdown();
    app.shutdown();
    let log = daemon.stop_with_log()?;
    let served: Vec<&String> = log
        .iter()
        .filter(|line| line.contains(WSS_LISTENING))
        .collect();
    ensure!(served.is_empty(), "this build served wss://: {served:?}");
    ensure!(
        !dirs.config.with_file_name("phones.toml").exists()
            && !dirs.config.with_file_name("connections.moved").exists(),
        "provided after the pairing"
    );

    let daemon = Daemon::start(&old_daemon, "N-1 daemon")?;
    daemon.logged(&[IROH_READY])?;
    let listener = backend(&dirs, "phones", json!({}))?["listener"].clone();
    ensure!(listener["state"] == "off", "the older build: {listener}");
    ensure!(
        !tcp_open(&phone_side, port)?,
        "the older build listens over TCP: nothing was meant to be provided"
    );
    let listening = Command::new("ip")
        .args(["netns", "exec", "computer", "ss", "-ltnH"])
        .output()?;
    ensure!(
        listening.status.success() && listening.stdout.is_empty(),
        "a TCP listener on the computer: {}",
        String::from_utf8_lossy(&listening.stdout)
    );
    ensure!(paired(&dirs)? == rows, "the row stays across rollback");
    connect_over_iroh(&phone_side, &ada, &address, &welcome.device, 2)?;
    let log = daemon.stop_with_log()?;
    let served: Vec<&String> = log
        .iter()
        .filter(|line| line.contains(WSS_LISTENING))
        .collect();
    ensure!(served.is_empty(), "N-1 served wss://: {served:?}");
    ensure!(
        !dirs.config.with_file_name("phones.toml").exists()
            && !dirs.root.join("phone-tls-key.der").exists()
            && !dirs.config.with_file_name("connections.moved").exists(),
        "N-1 wrote fallback state for listen = \"all\""
    );
    Ok(())
}
