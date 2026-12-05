//! `river-pilot/phone/1` end to end over loopback: the daemon's protocol on a
//! real `river_pilot_net` endpoint, and test phones that sign their hello with a
//! P-256 key as a phone's chip does.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use river_pilot_net::{
    Close, CloseCode, Endpoint, Options, PathKind, SecretKey,
    endpoint::keying_material,
    frame::{read_frame, write_frame},
    iroh::{
        EndpointAddr, RelayMode,
        endpoint::{Connection, ConnectionError, RecvStream, SendStream, presets},
    },
    settings::{Connections, Listen, Relays},
};
use river_pilot_relay_protocol::{
    HostInfo, PROTOCOL,
    direct::Platform,
    phone::{
        ALPN, CHECK_BYTES, CHECK_EXPORTER_LABEL, DaemonControl, DeviceInfo, EKM_BYTES,
        HELLO_EXPORTER_LABEL, PairingClaim, PhoneControl, ReportedIp, check_digits, hello_message,
    },
};
use tokio::sync::{Notify, watch};

use crate::{
    app::Core,
    phone_approval::Transports,
    phone_iroh::{PhoneProtocol, PhoneSession, Reach, Sessions, path_fields},
    phone_pairing::{Offers, PairedPhone},
    phone_pairing_tests::Phone,
    projector_tests::core,
};

const WAIT: Duration = Duration::from_secs(30);

async fn within<F: std::future::Future>(future: F) -> F::Output {
    tokio::time::timeout(WAIT, future)
        .await
        .expect("a step that should finish did not")
}

/// Clears the volatile live-connection activity fields that `record_open` and
/// the Iroh path watcher update asynchronously (`last_seen_at`, `last_ip`,
/// `last_path`, `last_active_at`) so tests checking that a pairing row was not
/// altered or revoked compare every pairing-identity and metadata column
/// without racing the connection's own activity updates.
fn without_live_activity(mut row: PairedPhone) -> PairedPhone {
    row.last_seen_at = None;
    row.last_ip = None;
    row.last_path = None;
    row.last_active_at = None;
    row
}

/// Echoes every client frame back, but for `unpair`, which it passes to
/// the session as D1 will.
struct Echo;

impl Sessions for Echo {
    fn serve(
        &self,
        mut session: PhoneSession,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            let sender = session.sender();
            while let Ok(Some(frame)) = session.next().await {
                let Ok(text) = String::from_utf8(frame) else {
                    return;
                };
                let text = if text == "unpair" {
                    match session.unpair().await {
                        Ok(unpaired) => format!("unpaired: {unpaired}"),
                        Err(_) => return,
                    }
                } else {
                    text
                };
                if sender.send(&text).await.is_err() {
                    return;
                }
            }
        })
    }
}

/// Holds each session's stream for good once welcomed, as a write the phone
/// never takes would: whatever waits for the stream waits on it.
#[derive(Clone, Default)]
struct Holding {
    held: Arc<tokio::sync::Notify>,
    guards: Arc<parking_lot::Mutex<Vec<tokio::sync::OwnedMutexGuard<SendStream>>>>,
}

impl Sessions for Holding {
    fn serve(
        &self,
        mut session: PhoneSession,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let (held, guards) = (self.held.clone(), self.guards.clone());
        Box::pin(async move {
            let guard = session.sender().hold().await;
            guards.lock().push(guard);
            held.notify_one();
            while let Ok(Some(_)) = session.next().await {}
        })
    }
}

struct Daemon {
    _root: tempfile::TempDir,
    core: Core,
    offers: Arc<Offers>,
    transports: Arc<Transports>,
    protocol: Arc<PhoneProtocol>,
    endpoint: Endpoint,
    reach: watch::Sender<Reach>,
}

impl Daemon {
    async fn new() -> Result<Self> {
        Self::build(None, Arc::new(Echo)).await
    }

    /// A daemon whose steps (the handshake and the hello) must each finish
    /// within `deadline`, when given.
    async fn with_step_deadline(deadline: Option<Duration>) -> Result<Self> {
        Self::build(deadline, Arc::new(Echo)).await
    }

    async fn build(deadline: Option<Duration>, sessions: Arc<dyn Sessions>) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let core = core(root.path())?;
        let offers = Arc::new(Offers::default());
        let transports = Arc::new(Transports::load(&core.state.store.lock())?);
        let host = HostInfo {
            id: core.state.host.clone(),
            name: "Ada's Mac".into(),
            protocol: PROTOCOL,
            version: "test".into(),
        };
        let (reach, reach_now) = watch::channel(Reach {
            relays: Vec::new(),
            lookup: "none".into(),
            addrs: vec!["127.0.0.1:1".into()],
            wss: None,
            fallback: None,
        });
        let protocol = PhoneProtocol::new(
            core.clone(),
            offers.clone(),
            transports.clone(),
            Arc::default(),
            host,
            reach_now,
            sessions,
        );
        let settings = Connections {
            phones: true,
            relays: Relays::None,
            lookup: None,
            listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
            port: 0,
            port_mapping: None,
        };
        let mut options = Options::new(settings, SecretKey::generate()).protocol(protocol.clone());
        if let Some(deadline) = deadline {
            options = options.step_deadline(deadline);
        }
        let endpoint = within(Endpoint::bind(options)).await?;
        Ok(Self {
            _root: root,
            core,
            offers,
            transports,
            protocol,
            endpoint,
            reach,
        })
    }

    fn address(&self) -> EndpointAddr {
        EndpointAddr::new(self.endpoint.id()).with_ip_addr(SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            self.endpoint.port(),
        )))
    }

    fn pair(&self, phone: &Phone) -> Result<()> {
        self.core.state.store.lock().pair_phone(&PairedPhone {
            id: phone.id(),
            name: "Ada's iPhone".into(),
            platform: Platform::Ios,
            public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
            paired_at: "2026-11-30T00:00:00.000Z".into(),
            ..PairedPhone::default()
        })
    }

    fn row(&self, phone: &Phone) -> Result<Option<PairedPhone>> {
        self.core.state.store.lock().paired_phone(&phone.id())
    }

    fn allow(&self, attempt: &str) -> Result<PairedPhone> {
        self.protocol
            .allow(attempt)
            .map_err(|error| anyhow::anyhow!("{error:?}"))
    }
}

/// A test phone: its chip key, and one Iroh endpoint for its transport key.
struct TestPhone {
    key: Phone,
    endpoint: river_pilot_net::iroh::Endpoint,
}

/// One connection of a test phone, with its stream.
struct Line {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
}

fn device() -> DeviceInfo {
    DeviceInfo {
        model: "iPhone 17 Pro".into(),
        os: "iOS 27.1".into(),
        app_version: "1.4".into(),
        reported_ip: Some(ReportedIp("203.0.113.7".parse().unwrap())),
    }
}

impl TestPhone {
    async fn new() -> Result<Self> {
        let endpoint = river_pilot_net::iroh::Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")?
            .bind()
            .await?;
        Ok(Self {
            key: Phone::new()?,
            endpoint,
        })
    }

    fn transport(&self) -> String {
        self.endpoint.id().to_string()
    }

    async fn dial(&self, daemon: &Daemon) -> Result<Line> {
        let connection = within(self.endpoint.connect(daemon.address(), ALPN)).await?;
        let (send, recv) = within(connection.open_bi()).await?;
        Ok(Line {
            connection,
            send,
            recv,
        })
    }

    /// The hello this key signs for `line`'s connection.
    fn hello(&self, line: &Line, pairing: Option<PairingClaim>) -> Result<PhoneControl> {
        self.hello_as(line, pairing, device())
    }

    /// The same, saying `device` about itself.
    fn hello_as(
        &self,
        line: &Line,
        pairing: Option<PairingClaim>,
        device: DeviceInfo,
    ) -> Result<PhoneControl> {
        let ekm = keying_material::<EKM_BYTES>(&line.connection, HELLO_EXPORTER_LABEL)
            .map_err(|_| anyhow::anyhow!("no exporter"))?;
        Ok(PhoneControl::Hello {
            public_key: URL_SAFE_NO_PAD.encode(self.key.public_key()),
            signature: URL_SAFE_NO_PAD.encode(self.key.sign(&hello_message(&ekm))?),
            device,
            pairing,
        })
    }

    async fn connect(&self, daemon: &Daemon, code: Option<&str>) -> Result<Line> {
        self.connect_as(daemon, code, device()).await
    }

    async fn connect_as(
        &self,
        daemon: &Daemon,
        code: Option<&str>,
        device: DeviceInfo,
    ) -> Result<Line> {
        let mut line = self.dial(daemon).await?;
        let pairing = code.map(|code| PairingClaim {
            code: code.into(),
            name: "Ada's iPhone".into(),
            platform: Platform::Ios,
        });
        let hello = self.hello_as(&line, pairing, device)?;
        line.control(&hello).await?;
        Ok(line)
    }
}

impl Line {
    async fn control(&mut self, control: &PhoneControl) -> Result<()> {
        write_frame(&mut self.send, &serde_json::to_vec(control)?).await?;
        Ok(())
    }

    async fn next(&mut self) -> Result<Vec<u8>> {
        within(read_frame(&mut self.recv, 1 << 20))
            .await?
            .context("the stream ended")
    }

    async fn daemon(&mut self) -> Result<DaemonControl> {
        Ok(serde_json::from_slice(&self.next().await?)?)
    }

    async fn welcome(&mut self) -> Result<(String, bool)> {
        match self.daemon().await? {
            DaemonControl::Welcome {
                device,
                transport_known,
                ..
            } => Ok((device, transport_known)),
            other => bail!("expected a welcome, got {other:?}"),
        }
    }

    /// Waits to be told to wait for Allow; the attempt it waits as, as the
    /// computer's prompt names it (the phone is never told).
    async fn waiting(&mut self, daemon: &Daemon, offer: &str) -> Result<String> {
        match self.daemon().await? {
            DaemonControl::AwaitingApproval {} => match daemon.offers.state(offer) {
                crate::phone_pairing::OfferState::AwaitingApproval { attempt, .. } => Ok(attempt),
                other => bail!("the computer shows {other:?}"),
            },
            other => bail!("expected to wait for Allow, got {other:?}"),
        }
    }

    fn digits(&self) -> String {
        check_digits(
            &keying_material::<CHECK_BYTES>(&self.connection, CHECK_EXPORTER_LABEL).unwrap(),
        )
    }

    /// Sends `text` as a client frame and reads the frame that answers it.
    async fn call(&mut self, text: &str) -> Result<String> {
        write_frame(&mut self.send, text.as_bytes()).await?;
        Ok(String::from_utf8(self.next().await?)?)
    }

    async fn ping(&mut self, id: u64) -> Result<()> {
        self.control(&PhoneControl::Ping { id }).await?;
        match self.daemon().await? {
            DaemonControl::Pong { id: answered } if answered == id => Ok(()),
            other => bail!("expected pong {id}, got {other:?}"),
        }
    }

    /// The code and reason token its connection was closed with.
    async fn closed(&self) -> (u16, String) {
        match within(self.connection.closed()).await {
            ConnectionError::ApplicationClosed(close) => (
                u16::try_from(close.error_code.into_inner()).unwrap_or(u16::MAX),
                String::from_utf8_lossy(&close.reason).into_owned(),
            ),
            other => panic!("expected an application close, got {other:?}"),
        }
    }
}

fn digits_of(daemon: &Daemon, offer: &str) -> String {
    match daemon.offers.state(offer) {
        crate::phone_pairing::OfferState::AwaitingApproval { digits, .. } => digits,
        other => panic!("expected awaiting approval, got {other:?}"),
    }
}

#[tokio::test]
async fn a_paired_phone_is_welcomed_registers_its_transport_key_and_talks() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    daemon.pair(&phone.key)?;
    let mut line = phone.connect(&daemon, None).await?;
    let (device, transport_known) = line.welcome().await?;
    assert_eq!(device, phone.key.id());
    assert!(
        !transport_known,
        "a phone moving from wss:// has no transport key yet"
    );
    line.control(&PhoneControl::TransportKey {}).await?;
    line.ping(1).await?;
    assert!(daemon.transports.knows(&phone.transport()));
    let row = daemon.row(&phone.key)?.unwrap();
    assert_eq!(
        row.transport_id.as_deref(),
        Some(phone.transport().as_str())
    );
    assert_eq!(row.model.as_deref(), Some("iPhone 17 Pro"));
    assert_eq!(row.os.as_deref(), Some("iOS 27.1"));
    assert_eq!(row.app_version.as_deref(), Some("1.4"));
    assert_eq!(row.last_path.as_deref(), Some("direct"));
    assert_eq!(row.last_ip.as_deref(), Some("127.0.0.1"));

    let call = br#"{"type":"call","host":"h","id":7,"call":"threads","args":{}}"#;
    write_frame(&mut line.send, call).await?;
    assert_eq!(line.next().await?, call, "client frames reach the session");

    let mut again = phone.connect(&daemon, None).await?;
    assert!(again.welcome().await?.1, "now its transport key is known");
    Ok(())
}

#[tokio::test]
async fn a_new_phone_waits_for_allow_and_both_ends_show_the_same_digits() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    let offer = daemon.offers.open()?;
    let mut line = phone.connect(&daemon, Some(&offer.code)).await?;
    let attempt = line.waiting(&daemon, &offer.id).await?;
    assert_eq!(digits_of(&daemon, &offer.id), line.digits());
    assert!(daemon.row(&phone.key)?.is_none());
    daemon.allow(&attempt)?;
    let (device, transport_known) = line.welcome().await?;
    assert_eq!(device, phone.key.id());
    assert!(transport_known, "pairing records the transport key");
    line.ping(2).await?;
    let row = daemon.row(&phone.key)?.unwrap();
    assert_eq!(row.name, "Ada's iPhone");
    assert_eq!(
        row.transport_id.as_deref(),
        Some(phone.transport().as_str())
    );
    assert_eq!(row.last_path.as_deref(), Some("direct"));
    Ok(())
}

#[tokio::test]
async fn deny_refuses_the_phone_and_closes_the_code() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    let offer = daemon.offers.open()?;
    let mut line = phone.connect(&daemon, Some(&offer.code)).await?;
    let attempt = line.waiting(&daemon, &offer.id).await?;
    assert!(daemon.offers.deny(&attempt));
    assert_eq!(line.closed().await, (4005, "denied".into()));
    let again = phone.connect(&daemon, Some(&offer.code)).await?;
    assert_eq!(again.closed().await, (4005, "denied".into()));
    assert!(daemon.row(&phone.key)?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_code_presented_by_two_phones_refuses_both() -> Result<()> {
    let daemon = Daemon::new().await?;
    let (first, second) = (TestPhone::new().await?, TestPhone::new().await?);
    let offer = daemon.offers.open()?;
    let mut waiting = first.connect(&daemon, Some(&offer.code)).await?;
    waiting.waiting(&daemon, &offer.id).await?;
    let racing = second.connect(&daemon, Some(&offer.code)).await?;
    assert_eq!(racing.closed().await, (4005, "leaked".into()));
    assert_eq!(waiting.closed().await, (4005, "leaked".into()));
    assert!(daemon.row(&first.key)?.is_none());
    assert!(daemon.row(&second.key)?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_phone_that_drops_while_waiting_reattaches_and_a_stale_allow_does_nothing() -> Result<()>
{
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    let offer = daemon.offers.open()?;
    let mut first = phone.connect(&daemon, Some(&offer.code)).await?;
    let stale = first.waiting(&daemon, &offer.id).await?;
    let first_exporter = keying_material::<32>(&first.connection, CHECK_EXPORTER_LABEL).unwrap();
    first.connection.close(0u32.into(), b"locked");
    let mut second = phone.connect(&daemon, Some(&offer.code)).await?;
    let fresh = second.waiting(&daemon, &offer.id).await?;
    assert_ne!(stale, fresh, "a new attempt");
    assert_ne!(
        keying_material::<32>(&second.connection, CHECK_EXPORTER_LABEL).unwrap(),
        first_exporter,
        "the digits come from the new connection"
    );
    assert_eq!(digits_of(&daemon, &offer.id), second.digits());
    assert!(daemon.allow(&stale).is_err(), "Allow on the stale prompt");
    assert!(daemon.row(&phone.key)?.is_none());
    daemon.allow(&fresh)?;
    second.welcome().await?;
    Ok(())
}

#[tokio::test]
async fn after_a_lost_welcome_the_allowed_phone_gets_in_and_another_is_told_used() -> Result<()> {
    let daemon = Daemon::new().await?;
    let (phone, other) = (TestPhone::new().await?, TestPhone::new().await?);
    let offer = daemon.offers.open()?;
    let mut line = phone.connect(&daemon, Some(&offer.code)).await?;
    let attempt = line.waiting(&daemon, &offer.id).await?;
    line.connection.close(0u32.into(), b"gone");
    daemon.allow(&attempt)?;
    let mut back = phone.connect(&daemon, Some(&offer.code)).await?;
    assert_eq!(back.welcome().await?.0, phone.key.id());
    let mut alone = phone.connect(&daemon, None).await?;
    alone.welcome().await?;
    let used = other.connect(&daemon, Some(&offer.code)).await?;
    assert_eq!(used.closed().await, (4002, "used".into()));
    Ok(())
}

#[tokio::test]
async fn a_hello_replayed_on_another_connection_or_signed_by_another_key_is_refused() -> Result<()>
{
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    daemon.pair(&phone.key)?;
    let first = phone.dial(&daemon).await?;
    let replayed = phone.hello(&first, None)?;
    let mut second = phone.dial(&daemon).await?;
    second.control(&replayed).await?;
    assert_eq!(
        second.closed().await.0,
        4003,
        "signed for another connection"
    );

    let imposter = Phone::new()?;
    let mut third = phone.dial(&daemon).await?;
    let ekm = keying_material::<EKM_BYTES>(&third.connection, HELLO_EXPORTER_LABEL).unwrap();
    third
        .control(&PhoneControl::Hello {
            public_key: URL_SAFE_NO_PAD.encode(phone.key.public_key()),
            signature: URL_SAFE_NO_PAD.encode(imposter.sign(&hello_message(&ekm))?),
            device: device(),
            pairing: None,
        })
        .await?;
    assert_eq!(third.closed().await.0, 4003, "signed by another key");

    let mut fourth = phone.dial(&daemon).await?;
    write_frame(
        &mut fourth.send,
        br#"{"type":"call","host":"h","id":1,"call":"x","args":{}}"#,
    )
    .await?;
    assert_eq!(fourth.closed().await.0, 4003, "anything but a hello first");
    Ok(())
}

#[tokio::test]
async fn an_unpaired_phone_with_no_code_is_refused_as_not_paired() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    let line = phone.connect(&daemon, None).await?;
    assert_eq!(line.closed().await, (4001, "not paired".into()));
    Ok(())
}

#[tokio::test]
async fn revoking_one_of_two_connected_phones_closes_it_alone_and_it_cannot_return() -> Result<()> {
    let daemon = Daemon::new().await?;
    let (gone, kept) = (TestPhone::new().await?, TestPhone::new().await?);
    let mut lines = Vec::new();
    for phone in [&gone, &kept] {
        let offer = daemon.offers.open()?;
        let mut line = phone.connect(&daemon, Some(&offer.code)).await?;
        let attempt = line.waiting(&daemon, &offer.id).await?;
        daemon.allow(&attempt)?;
        line.welcome().await?;
        lines.push(line);
    }
    let mut kept_line = lines.pop().unwrap();
    let gone_line = lines.pop().unwrap();
    // The daemon writes a connection's opening to its row after the
    // welcome, before its session answers: a ping answered means that
    // write is done, so the snapshot is the row as connected.
    kept_line.ping(1).await?;
    let kept_row = daemon.row(&kept.key)?.context("kept phone paired")?;

    assert!(daemon.protocol.revoke(&gone.key.id())?);
    assert_eq!(gone_line.closed().await, (4001, "revoked".into()));
    kept_line.ping(3).await?;
    let kept_after = daemon.row(&kept.key)?.context("kept phone still paired")?;
    assert_eq!(
        without_live_activity(kept_after),
        without_live_activity(kept_row),
        "the other phone's row is untouched"
    );
    assert!(daemon.row(&gone.key)?.is_none());
    assert!(
        !daemon.transports.knows(&gone.transport()),
        "it waits with strangers now"
    );
    assert!(daemon.transports.knows(&kept.transport()));
    let back = gone.connect(&daemon, None).await?;
    assert_eq!(back.closed().await, (4001, "not paired".into()));
    Ok(())
}

#[tokio::test]
async fn unpairing_every_phone_closes_each_with_its_token_and_none_returns() -> Result<()> {
    // `revoked` is Unpair every phone; `reset` is Reset connection key.
    for token in ["revoked", "reset"] {
        let daemon = Daemon::new().await?;
        let (first, second, waiting) = (
            TestPhone::new().await?,
            TestPhone::new().await?,
            TestPhone::new().await?,
        );
        let mut lines = Vec::new();
        for phone in [&first, &second] {
            let offer = daemon.offers.open()?;
            let mut line = phone.connect(&daemon, Some(&offer.code)).await?;
            let attempt = line.waiting(&daemon, &offer.id).await?;
            daemon.allow(&attempt)?;
            line.welcome().await?;
            lines.push(line);
        }
        let offer = daemon.offers.open()?;
        let mut pairing = waiting.connect(&daemon, Some(&offer.code)).await?;
        pairing.waiting(&daemon, &offer.id).await?;

        assert_eq!(daemon.protocol.revoke_all(token)?, 2, "{token}");
        for line in lines {
            assert_eq!(line.closed().await, (4001, token.into()));
        }
        assert_eq!(
            pairing.closed().await,
            (4001, token.into()),
            "a pairing that waited ends too"
        );
        for phone in [&first, &second] {
            assert!(daemon.row(&phone.key)?.is_none(), "{token}");
            assert!(
                !daemon.transports.knows(&phone.transport()),
                "it waits with strangers now"
            );
            let back = phone.connect(&daemon, None).await?;
            assert_eq!(back.closed().await, (4001, "not paired".into()));
        }
        let late = waiting.connect(&daemon, Some(&offer.code)).await?;
        assert_eq!(
            late.closed().await.0,
            4002,
            "the code that waited is closed"
        );
    }
    Ok(())
}

#[tokio::test]
async fn pairing_again_closes_the_older_connections_and_a_late_unpair_leaves_the_new_row()
-> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    let offer = daemon.offers.open()?;
    let mut old = phone.connect(&daemon, Some(&offer.code)).await?;
    let attempt = old.waiting(&daemon, &offer.id).await?;
    daemon.allow(&attempt)?;
    old.welcome().await?;
    let old_row = daemon.row(&phone.key)?.context("paired")?;

    // It forgot this computer while offline, and pairs again.
    let offer = daemon.offers.open()?;
    let mut new = phone.connect(&daemon, Some(&offer.code)).await?;
    let attempt = new.waiting(&daemon, &offer.id).await?;
    daemon.allow(&attempt)?;
    new.welcome().await?;
    assert_eq!(
        old.closed().await,
        (4001, "revoked".into()),
        "a connection of the old pairing cannot act on the new one"
    );
    let new_row = daemon.row(&phone.key)?.context("paired again")?;
    assert_ne!(new_row.generation(), old_row.generation());

    // The old pairing's `unpair`, still pending on the phone, arrives late.
    assert!(
        !daemon
            .protocol
            .unpair(&phone.key.id(), old_row.generation())?
    );
    let after_row = daemon
        .row(&phone.key)?
        .context("new pairing still exists")?;
    assert_eq!(
        without_live_activity(after_row),
        without_live_activity(new_row),
        "the new pairing is untouched"
    );
    assert!(daemon.transports.knows(&phone.transport()));
    new.ping(1).await?;

    // The new pairing's own `unpair` works.
    let _ = new.call("unpair").await;
    assert_eq!(new.closed().await, (4001, "revoked".into()));
    assert!(daemon.row(&phone.key)?.is_none());
    assert!(!daemon.transports.knows(&phone.transport()));
    Ok(())
}

#[tokio::test]
async fn a_connection_admitted_under_the_old_pairing_while_the_phone_pairs_again_is_closed()
-> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    daemon.pair(&phone.key)?;
    let (reached, resume) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *daemon.protocol.before_join.lock() = Some((reached.clone(), resume.clone()));
    let old = phone.connect(&daemon, None).await?;
    within(reached.notified()).await;
    // Admitted under the old pairing, not yet listed; only it waits.
    *daemon.protocol.before_join.lock() = None;
    let offer = daemon.offers.open()?;
    let mut new = phone.connect(&daemon, Some(&offer.code)).await?;
    let attempt = new.waiting(&daemon, &offer.id).await?;
    daemon.allow(&attempt)?;
    new.welcome().await?;
    resume.notify_one();
    assert_eq!(old.closed().await, (4001, "revoked".into()));
    new.ping(2).await?;
    Ok(())
}

#[tokio::test]
async fn a_phone_reports_its_own_address_apart_from_the_one_this_computer_sees() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    daemon.pair(&phone.key)?;
    let mut line = phone.connect(&daemon, None).await?;
    line.welcome().await?;
    // Answered once the connection's opening is recorded.
    line.ping(1).await?;
    let row = daemon.row(&phone.key)?.context("paired")?;
    assert_eq!(
        row.last_ip.as_deref(),
        Some("127.0.0.1"),
        "the address this computer saw"
    );
    assert_eq!(
        row.reported_ip,
        Some(ReportedIp("203.0.113.7".parse()?)),
        "the phone's word, kept apart"
    );

    line.control(&PhoneControl::ReportedIp {
        ip: Some(ReportedIp("198.51.100.2".parse()?)),
    })
    .await?;
    line.ping(2).await?;
    let row = daemon.row(&phone.key)?.context("paired")?;
    assert_eq!(row.reported_ip, Some(ReportedIp("198.51.100.2".parse()?)));
    assert_eq!(
        row.last_ip.as_deref(),
        Some("127.0.0.1"),
        "a report never changes the address seen"
    );
    Ok(())
}

#[tokio::test]
async fn a_phone_admitted_while_its_revocation_runs_is_closed_too() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    daemon.pair(&phone.key)?;
    let (reached, resume) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *daemon.protocol.before_join.lock() = Some((reached.clone(), resume.clone()));
    let line = phone.connect(&daemon, None).await?;
    within(reached.notified()).await;
    // Revoked between its admission and its listing: nothing to close yet.
    assert!(daemon.protocol.revoke(&phone.key.id())?);
    resume.notify_one();
    assert_eq!(line.closed().await, (4001, "revoked".into()));
    Ok(())
}

#[tokio::test]
async fn turning_phones_off_ends_a_pairing_that_waits() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    let offer = daemon.offers.open()?;
    let mut line = phone.connect(&daemon, Some(&offer.code)).await?;
    line.waiting(&daemon, &offer.id).await?;
    daemon.offers.clear();
    assert_eq!(line.closed().await.0, 4004);
    Ok(())
}

#[tokio::test]
async fn a_fifth_connection_of_one_phone_replaces_its_oldest() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    daemon.pair(&phone.key)?;
    let mut lines = Vec::new();
    for _ in 0..crate::phone_server::DEVICE_SOCKETS {
        let mut line = phone.connect(&daemon, None).await?;
        line.welcome().await?;
        lines.push(line);
    }
    let mut newest = phone.connect(&daemon, None).await?;
    newest.welcome().await?;
    assert_eq!(
        lines[0].closed().await,
        (CloseCode::RESYNC.get(), "replaced".into())
    );
    newest.ping(4).await?;
    lines[1].ping(5).await?;
    assert_eq!(
        daemon.protocol.lines().count(&phone.key.id()),
        crate::phone_server::DEVICE_SOCKETS
    );
    Ok(())
}

#[test]
fn a_path_is_written_as_its_kind_and_the_address_this_computer_sees() {
    let mapped: SocketAddr = "[::ffff:192.168.1.20]:4433".parse().unwrap();
    assert_eq!(
        path_fields(Some(&PathKind::Direct(mapped))),
        ("direct", "192.168.1.20".to_owned())
    );
    let relay = PathKind::Relay("https://euc1-1.relay.n0.iroh.link./".parse().unwrap());
    assert_eq!(
        path_fields(Some(&relay)),
        ("relayed", "euc1-1.relay.n0.iroh.link".to_owned())
    );
    assert_eq!(path_fields(None), ("", String::new()));
}

#[tokio::test]
async fn what_a_phone_says_about_itself_is_cleaned_for_the_prompt_and_the_row() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    let offer = daemon.offers.open()?;
    let dirty = DeviceInfo {
        model: "Pixel\u{202E}9\nPro".into(),
        os: "Android\u{200B}16".into(),
        app_version: "1.2\t\t3".into(),
        reported_ip: None,
    };
    let mut line = phone
        .connect_as(&daemon, Some(&offer.code), dirty.clone())
        .await?;
    let attempt = line.waiting(&daemon, &offer.id).await?;
    match daemon.offers.state(&offer.id) {
        crate::phone_pairing::OfferState::AwaitingApproval {
            model,
            os,
            app_version,
            ..
        } => assert_eq!(
            (model.as_str(), os.as_str(), app_version.as_str()),
            ("Pixel9 Pro", "Android16", "1.2 3"),
            "the Allow prompt shows each on one line, with no format characters"
        ),
        other => panic!("expected awaiting approval, got {other:?}"),
    }
    let paired = daemon.allow(&attempt)?;
    assert_eq!(paired.model.as_deref(), Some("Pixel9 Pro"));
    line.welcome().await?;
    let row = daemon.row(&phone.key)?.unwrap();
    assert_eq!(
        (
            row.model.as_deref(),
            row.os.as_deref(),
            row.app_version.as_deref()
        ),
        (Some("Pixel9 Pro"), Some("Android16"), Some("1.2 3"))
    );
    Ok(())
}

#[tokio::test]
async fn a_phone_that_cancels_its_wait_ends_the_attempt_and_closes_the_code() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    let offer = daemon.offers.open()?;
    let mut line = phone.connect(&daemon, Some(&offer.code)).await?;
    let attempt = line.waiting(&daemon, &offer.id).await?;
    line.connection.close(
        river_pilot_net::CloseCode::CANCELLED.var_int(),
        b"cancelled",
    );
    within(daemon.protocol.waiting_closed.notified()).await;
    assert_eq!(
        daemon.offers.state(&offer.id),
        crate::phone_pairing::OfferState::Cancelled,
        "the computer can say the phone cancelled, not that the code expired"
    );
    assert!(
        daemon.allow(&attempt).is_err(),
        "Allow after the phone cancelled pairs nothing"
    );
    assert!(daemon.row(&phone.key)?.is_none());
    let again = phone.connect(&daemon, Some(&offer.code)).await?;
    assert_eq!(again.closed().await, (4002, "expired".into()));
    Ok(())
}

#[tokio::test]
async fn a_waiting_phone_whose_connection_drops_can_still_be_allowed() -> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    let offer = daemon.offers.open()?;
    let mut line = phone.connect(&daemon, Some(&offer.code)).await?;
    let attempt = line.waiting(&daemon, &offer.id).await?;
    // Any end but the phone's own cancel keeps the attempt.
    line.connection.close(0u32.into(), b"gone");
    within(daemon.protocol.waiting_closed.notified()).await;
    daemon.allow(&attempt)?;
    let mut again = phone.connect(&daemon, Some(&offer.code)).await?;
    let (device, _) = again.welcome().await?;
    assert_eq!(device, phone.key.id());
    Ok(())
}

#[tokio::test]
async fn a_phone_waits_for_allow_past_the_step_deadline() -> Result<()> {
    let deadline = Duration::from_millis(300);
    let daemon = Daemon::with_step_deadline(Some(deadline)).await?;
    let phone = TestPhone::new().await?;
    let offer = daemon.offers.open()?;
    let mut line = phone.connect(&daemon, Some(&offer.code)).await?;
    let attempt = line.waiting(&daemon, &offer.id).await?;
    // Waiting for the person at the computer has no timer: the step
    // deadline stopped at the good hello.
    tokio::time::sleep(deadline * 3).await;
    daemon.allow(&attempt)?;
    let (device, _) = line.welcome().await?;
    assert_eq!(device, phone.key.id());
    Ok(())
}

/// A test phone advertising `stream_receive_window(0)`, so the server's
/// `AwaitingApproval` write stalls for QUIC flow-control credit.
async fn phone_with_zero_stream_window() -> Result<TestPhone> {
    let transport = river_pilot_net::iroh::endpoint::QuicTransportConfig::builder()
        .stream_receive_window(0u32.into())
        .build();
    let endpoint = river_pilot_net::iroh::Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")?
        .transport_config(transport)
        .bind()
        .await?;
    Ok(TestPhone {
        key: Phone::new()?,
        endpoint,
    })
}

/// Polls until `daemon.offers.state(offer)` reaches `AwaitingApproval` and
/// returns its attempt id (used when the phone's zero receive window keeps
/// it from reading the `AwaitingApproval` frame).
async fn wait_for_attempt(daemon: &Daemon, offer: &str) -> Result<String> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let crate::phone_pairing::OfferState::AwaitingApproval { attempt, .. } =
            daemon.offers.state(offer)
        {
            return Ok(attempt);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the offer never reached AwaitingApproval: {:?}",
            daemon.offers.state(offer)
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_stalled_awaiting_approval_write_ends_at_the_step_deadline_and_on_deny() -> Result<()> {
    // 1. Without Deny, STEP_DEADLINE ends the stalled write so the peer
    //    cannot hold a STRANGERS slot forever.
    let deadline = Duration::from_millis(300);
    let daemon = Daemon::with_step_deadline(Some(deadline)).await?;
    let staller = phone_with_zero_stream_window().await?;
    let offer = daemon.offers.open()?;
    let line = staller.connect(&daemon, Some(&offer.code)).await?;
    let _attempt = wait_for_attempt(&daemon, &offer.id).await?;
    assert_eq!(
        line.closed().await.0,
        4003,
        "STEP_DEADLINE closes a peer stalling AwaitingApproval"
    );

    // 2. Deny immediately ends a peer stalling AwaitingApproval, well
    //    before the full STEP_DEADLINE.
    let daemon = Daemon::new().await?;
    let staller = phone_with_zero_stream_window().await?;
    let offer = daemon.offers.open()?;
    let line = staller.connect(&daemon, Some(&offer.code)).await?;
    let attempt = wait_for_attempt(&daemon, &offer.id).await?;
    assert!(daemon.offers.deny(&attempt));
    assert_eq!(
        line.closed().await,
        (4005, "denied".into()),
        "Deny immediately closes a peer stalling AwaitingApproval"
    );
    Ok(())
}

#[tokio::test]
async fn a_phone_cancelling_during_a_stalled_awaiting_approval_write_cancels_the_attempt()
-> Result<()> {
    let daemon = Daemon::new().await?;
    let staller = phone_with_zero_stream_window().await?;
    let offer = daemon.offers.open()?;
    let line = staller.connect(&daemon, Some(&offer.code)).await?;
    let attempt = wait_for_attempt(&daemon, &offer.id).await?;
    // Close with 4007 (cancelled) while the daemon is still blocked in
    // send_control(&waiting).
    line.connection.close(
        river_pilot_net::CloseCode::CANCELLED.var_int(),
        b"cancelled",
    );
    within(daemon.protocol.waiting_closed.notified()).await;
    assert_eq!(
        daemon.offers.state(&offer.id),
        crate::phone_pairing::OfferState::Cancelled,
        "4007 during AwaitingApproval write cancels the attempt"
    );
    assert!(
        daemon.allow(&attempt).is_err(),
        "a cancelled attempt cannot be allowed"
    );
    Ok(())
}

#[tokio::test]
async fn a_welcomed_phone_is_kept_to_one_bidirectional_stream_and_no_unidirectional_stream()
-> Result<()> {
    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    daemon.pair(&phone.key)?;
    let mut line = phone.connect(&daemon, None).await?;
    let (device, _) = line.welcome().await?;
    assert_eq!(device, phone.key.id());
    // Stream 0 works normally after welcome.
    line.ping(1).await?;
    // Neither a second bidirectional stream nor any unidirectional stream
    // may open while stream 0 is open.
    assert!(
        tokio::time::timeout(Duration::from_millis(200), line.connection.open_bi())
            .await
            .is_err(),
        "a welcomed phone was allowed to open a second bidirectional stream"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(200), line.connection.open_uni())
            .await
            .is_err(),
        "a welcomed phone was allowed to open a unidirectional stream"
    );
    Ok(())
}

/// A phone welcomed on a daemon whose sessions hold its stream for good.
async fn held(daemon: &Daemon, holding: &Holding) -> Result<(TestPhone, Line)> {
    let phone = TestPhone::new().await?;
    daemon.pair(&phone.key)?;
    let mut line = phone.connect(daemon, None).await?;
    line.welcome().await?;
    within(holding.held.notified()).await;
    Ok((phone, line))
}

/// The last word before a restart waits for the phone's stream no longer
/// than any write to a phone: a stream held for good leaves it closed, as
/// the restart says, once that time is up.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_word_waits_for_a_held_stream_no_longer_than_any_write() -> Result<()> {
    let holding = Holding::default();
    let daemon = Daemon::build(None, Arc::new(holding.clone())).await?;
    let (_phone, line) = held(&daemon, &holding).await?;
    let settings = DaemonControl::Settings {
        relays: Vec::new(),
        lookup: "none".into(),
        addrs: Vec::new(),
    };
    within(
        daemon
            .protocol
            .lines()
            .tell_all_then_close(&settings, &Close::restarting()),
    )
    .await;
    assert_eq!(line.closed().await.0, Close::restarting().code.get());
    Ok(())
}

/// New settings pushed to a phone whose stream is held for good close its
/// connection with 1013 once a write's time is up: it resyncs as it comes
/// back, and the push never waits for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_to_a_phone_that_takes_nothing_closes_it_in_time() -> Result<()> {
    let holding = Holding::default();
    let daemon = Daemon::build(None, Arc::new(holding.clone())).await?;
    let (_phone, line) = held(&daemon, &holding).await?;
    daemon
        .reach
        .send_modify(|reach| reach.addrs = vec!["127.0.0.1:2".into()]);
    assert_eq!(line.closed().await.0, 1013);
    Ok(())
}

/// A change of the endpoint's direct addresses reaches a connected phone as
/// new settings.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_direct_addresses_reaches_the_phone() -> Result<()> {
    let mut reach = Reach {
        relays: Vec::new(),
        lookup: "none".into(),
        addrs: vec!["127.0.0.1:1".into()],
        wss: None,
        fallback: None,
    };
    assert!(!crate::phone_endpoint::note_addrs(
        &mut reach,
        &["127.0.0.1:1".into()]
    ));
    assert!(crate::phone_endpoint::note_addrs(
        &mut reach,
        &["127.0.0.1:2".into()]
    ));
    assert_eq!(reach.addrs, ["127.0.0.1:2"]);

    let daemon = Daemon::new().await?;
    let phone = TestPhone::new().await?;
    daemon.pair(&phone.key)?;
    let mut line = phone.connect(&daemon, None).await?;
    line.welcome().await?;
    daemon
        .reach
        .send_if_modified(|now| crate::phone_endpoint::note_addrs(now, &["127.0.0.1:2".into()]));
    loop {
        if let DaemonControl::Settings { addrs, .. } = line.daemon().await? {
            assert_eq!(addrs, ["127.0.0.1:2"]);
            break;
        }
    }
    Ok(())
}
