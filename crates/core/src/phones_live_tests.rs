//! Phones against the whole daemon, in process: both paths as
//! `crate::phones::supervise` runs them, an updated phone app as
//! `river-pilot-phone-client`, and an app from before Iroh as the `wss://` test
//! client. Never n0's relays: every endpoint here is direct only, on
//! loopback.
//!
//! The version matrix the plan asks for, where one process can play it:
//! an old app on an updated computer; an updated app moving to Iroh with no
//! user action, keeping its chip key and its row; a rollback to a computer
//! that serves only `wss://`, and the move again once it is updated; and
//! the migration of `phones.toml`, which keeps every row. Then revocation
//! across both paths, and the pairing generation rule.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use river_pilot_phone_client::{
    DaemonAddress, DialEvent, PhoneClient, PhoneError, Session, SessionEvent,
};
use river_pilot_relay_protocol::direct::{CLOSE_NOT_PAIRED, Platform};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{
    app::Core,
    phone_endpoint::EndpointState,
    phone_pairing::PairedPhone,
    phone_pairing_tests::Phone,
    phone_server_tests::{Socket, WAIT, challenge, next, open_pinned, refused, send},
};

/// Creates a test `Core` and marks it as owned by the active phone test so
/// `phones::configure` applies its settings under in-process `cargo test`.
fn core(root: &std::path::Path) -> Result<Core> {
    let core = crate::projector_tests::core(root)?;
    crate::phones::own_core_for_test(&core);
    Ok(core)
}

/// Creates a test `Core` with custom events and marks it as owned by the
/// active phone test.
fn core_with(root: &std::path::Path, events: Arc<dyn crate::app::Events>) -> Result<Core> {
    let core = crate::projector_tests::core_with(root, events)?;
    crate::phones::own_core_for_test(&core);
    Ok(core)
}

/// A phone's chip key, for phone-client: the same key the `wss://` test
/// client signs with, so one phone can use both paths.
struct Chip(Arc<Phone>);

impl river_pilot_phone_client::Signer for Chip {
    fn public_key(&self) -> Result<Vec<u8>, river_pilot_phone_client::SignerError> {
        Ok(self.0.public_key().to_vec())
    }

    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, river_pilot_phone_client::SignerError> {
        self.0
            .sign(&message)
            .map_err(|_| river_pilot_phone_client::SignerError::Failed {
                reason: "the test key did not sign".into(),
            })
    }
}

/// An updated phone app holding `phone`'s chip key.
pub(crate) fn app(phone: &Arc<Phone>) -> Result<Arc<PhoneClient>> {
    Ok(PhoneClient::new(
        river_pilot_phone_client::new_transport_secret(),
        Arc::new(Chip(phone.clone())),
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

/// A test-spawned phone supervisor task that aborts on drop AND registers
/// with `PhoneTestGuard` so an early `?` or panic cannot leave a supervisor
/// task reacting to the next test's settings.
struct SupervisedTask(tokio::task::JoinHandle<()>);

impl SupervisedTask {
    fn abort(&self) {
        self.0.abort();
    }
}

impl Drop for SupervisedTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn spawn_supervised(
    future: impl std::future::Future<Output = ()> + Send + 'static,
) -> SupervisedTask {
    let handle = tokio::spawn(future);
    crate::phones::track_test_task(handle.abort_handle());
    SupervisedTask(handle)
}

/// A daemon serving phones on both paths, as a computer that let phones in
/// over `wss://` before, then moved to Iroh, does.
struct Live {
    _root: tempfile::TempDir,
    core: Core,
    /// The `river-pilot-phones` status events the daemon emitted, in order.
    statuses: Arc<Statuses>,
    supervise: SupervisedTask,
    /// The `wss://` listener.
    wss: SocketAddr,
    certificate: Vec<u8>,
    pin: [u8; 32],
}

impl Drop for Live {
    fn drop(&mut self) {
        self.supervise.abort();
    }
}

/// `connections.toml` for a test: direct only, on loopback.
fn direct_only(port: u16) -> Value {
    json!({
        "phones": true, "relays": "none", "lookup": "none",
        "listen": ["127.0.0.1"], "port": port,
    })
}

/// A port free for all a moved computer binds on it: `wss://` on TCP, and
/// the endpoint on UDP on every interface. A probe of TCP alone left the
/// endpoint to find the UDP port held by another test's socket, which the
/// daemon reports and never swaps. The UDP probe binds `[::]`, which on
/// Linux and macOS holds IPv4 too, or IPv4's every interface on a machine
/// without IPv6.
///
/// Another process may hold the TCP side of a port the system offers free
/// for UDP, so it asks again, up to 16 times, keeping each port it tried
/// so every ask gets a fresh one. That picks a test resource; it is not a
/// retry of behaviour under test.
fn free_port() -> Result<u16> {
    let mut tried = Vec::new();
    let mut last = None;
    for _ in 0..16 {
        let udp = std::net::UdpSocket::bind("[::]:0")
            .or_else(|_| std::net::UdpSocket::bind("0.0.0.0:0"))?;
        let port = udp.local_addr()?.port();
        match std::net::TcpListener::bind(("127.0.0.1", port)) {
            Ok(_tcp) => return Ok(port),
            Err(error) => last = Some((port, error)),
        }
        tried.push(udp);
    }
    let (port, error) = last.context("no port tried")?;
    Err(error).with_context(|| format!("TCP port {port}, free for UDP, after 16 tries"))
}

/// A port free for both paths below every system's ephemeral range
/// (Linux's starts at 32768, macOS's at 49152): no other process's bind to
/// port 0 can take it between this check and the endpoint's own bind. Where
/// it starts looking differs from process to process, so tests running at
/// once seldom look at the same ports.
pub(crate) fn free_port_below_ephemeral() -> Result<u16> {
    free_port_in(20_000, 12_000)
}

/// A port from `count` starting at `first`, free for both paths and
/// reserved by this process (`reserve`), so no other copy of a test chooses
/// it while this one uses it.
fn free_port_in(first: u16, count: u16) -> Result<u16> {
    let start = u64::from(std::process::id())
        .wrapping_mul(7919)
        .wrapping_add(u64::from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .subsec_nanos(),
        ))
        % u64::from(count);
    for step in 0..u64::from(count) {
        let port = first + u16::try_from((start + step) % u64::from(count))?;
        let Some(reservation) = reserve(port)? else {
            continue;
        };
        let udp_any = std::net::UdpSocket::bind(("::", port))
            .or_else(|_| std::net::UdpSocket::bind(("0.0.0.0", port)))
            .is_ok();
        let udp_lo = std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok();
        if udp_any && udp_lo && std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            RESERVED.lock().push(reservation);
            return Ok(port);
        }
    }
    bail!("no port from {first} free for both paths")
}

/// The ports this process chose, each held by a lock on a file in a folder
/// every test process shares, for as long as the process runs: no other
/// copy of a test chooses a port this one chose, also while its endpoint
/// is down between a stop and a start. The system lets a lock go when its
/// process ends, however it ends, so none is left behind.
static RESERVED: parking_lot::Mutex<Vec<std::fs::File>> = parking_lot::Mutex::new(Vec::new());

/// Locks `port`'s file, or `None` if another holds it: another process, or
/// another reservation of this one.
fn reserve(port: u16) -> Result<Option<std::fs::File>> {
    let folder = std::env::temp_dir().join("river-pilot-test-ports");
    fs_err::create_dir_all(&folder)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(folder.join(port.to_string()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// The `river-pilot-phones` events a core emits, as they come.
#[derive(Default)]
pub(crate) struct Statuses(pub(crate) tokio::sync::watch::Sender<Vec<Value>>);

impl crate::app::Events for Statuses {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        if name == "river-pilot-phones" {
            self.0.send_modify(|statuses| statuses.push(payload));
        }
        Ok(())
    }
}

async fn live() -> Result<Live> {
    let root = tempfile::tempdir()?;
    let statuses = Arc::new(Statuses::default());
    let core = core_with(root.path(), statuses.clone())?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    // connections.toml first, with the move's marker: a computer that moved
    // to Iroh from phones.toml, as its first start writes them.
    crate::config::patch(&core, json!({"connections": direct_only(0)})).await?;
    fs_err::write(
        crate::config::moved_marker_path(&crate::config::file()),
        "moved\n",
    )?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": true, "address": "127.0.0.1", "port": port}}),
    )
    .await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| {
        matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. })
            && crate::phones::status(&core)
                .is_ok_and(|status| status["listener"]["state"] == "listening")
    })
    .await?;
    let identity = crate::phones::wss_identity().context("the wss:// listener")?;
    Ok(Live {
        wss: SocketAddr::from(([127, 0, 0, 1], port)),
        certificate: identity.certificate().to_vec(),
        pin: *identity.pin(),
        _root: root,
        core,
        statuses,
        supervise,
    })
}

/// Waits until `done` holds, checking every few milliseconds.
async fn wait_until(mut done: impl FnMut() -> bool) -> Result<()> {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !done() {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "the daemon never got there"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

impl Live {
    /// Writes `phone`'s row as the `wss://` pairing did before the update.
    fn register(&self, phone: &Phone, name: &str) -> Result<PairedPhone> {
        let row = PairedPhone {
            id: phone.id(),
            name: name.into(),
            platform: Platform::Ios,
            public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
            paired_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            ..Default::default()
        };
        self.core.state.store.lock().pair_phone(&row)?;
        Ok(row)
    }

    fn row(&self, phone: &Phone) -> Result<Option<PairedPhone>> {
        self.core.state.store.lock().paired_phone(&phone.id())
    }

    /// Opens a `wss://` socket as an app from before Iroh, says `phone`'s
    /// hello, and reads its welcome.
    async fn old(&self, phone: &Phone) -> Result<(Socket, Value)> {
        let mut socket = open_pinned(self.wss, &self.certificate, "/client", None).await?;
        let nonce = challenge(&mut socket).await?;
        let hello = phone.hello(&nonce, Some(&self.pin), None)?;
        send(&mut socket, &serde_json::to_value(hello)?).await?;
        let welcome = next(&mut socket).await?;
        ensure!(welcome["type"] == "welcome", "{welcome}");
        let hosts = next(&mut socket).await?;
        ensure!(hosts["type"] == "hosts", "{hosts}");
        Ok((socket, welcome))
    }

    fn endpoint_id(&self) -> Result<String> {
        match crate::phone_endpoint::state() {
            EndpointState::Ready { id, .. } => Ok(id),
            other => bail!("the endpoint is {other:?}"),
        }
    }

    fn call(&self, id: u64) -> Value {
        json!({"type": "call", "host": self.core.state.host, "id": id, "call": "snapshot", "args": {}})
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
            Some("public") => river_pilot_phone_client::Lookup::Public,
            Some("none") | None => river_pilot_phone_client::Lookup::None,
            Some(url) => river_pilot_phone_client::Lookup::Custom { url: url.into() },
        },
        addrs: strings("addrs"),
    })
}

/// Dials `address` and expects to be welcomed.
pub(crate) async fn welcomed(
    app: &PhoneClient,
    address: DaemonAddress,
) -> Result<(Arc<Session>, river_pilot_phone_client::Welcome)> {
    match timeout(WAIT, app.connect(address, None).next()).await?? {
        DialEvent::Welcomed { session, welcome } => Ok((session, welcome)),
        DialEvent::AwaitingApproval { .. } => bail!("a paired phone was asked to wait"),
    }
}

/// Sends a call on an Iroh session and waits for its result.
pub(crate) async fn answered_on_iroh(session: &Session, call: Value) -> Result<Value> {
    let id = call["id"].clone();
    session.send(call.to_string()).await?;
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let SessionEvent::Frame { text } =
            tokio::time::timeout_at(deadline, session.recv()).await??
        {
            let frame: Value = serde_json::from_str(&text)?;
            if frame["id"] == id {
                return Ok(frame);
            }
        }
    }
}

/// Sends a call on a `wss://` socket and waits for its result.
async fn answered_on_wss(socket: &mut Socket, call: Value) -> Result<Value> {
    let id = call["id"].clone();
    send(socket, &call).await?;
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let frame = tokio::time::timeout_at(deadline, next(socket))
            .await
            .context("no answer came")??;
        if frame["id"] == id {
            return Ok(frame);
        }
    }
}

/// How an Iroh session ended.
async fn ended(session: &Session) -> Result<PhoneError> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match tokio::time::timeout_at(deadline, session.recv()).await? {
            Ok(_) => {}
            Err(error) => return Ok(error),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_phone_works_over_wss_and_its_welcome_offers_iroh() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let phone = Phone::new()?;
    live.register(&phone, "Ada's iPhone")?;
    let (mut socket, welcome) = live.old(&phone).await?;
    let iroh = &welcome["iroh"];
    assert_eq!(iroh["endpoint"], live.endpoint_id()?.as_str(), "{welcome}");
    assert_eq!(iroh["relays"], json!([]), "{welcome}");
    assert_eq!(iroh["lookup"], "none", "{welcome}");
    let EndpointState::Ready { port, .. } = crate::phone_endpoint::state() else {
        bail!("the endpoint stopped");
    };
    assert!(
        iroh["addrs"]
            .as_array()
            .is_some_and(|addrs| addrs.contains(&json!(format!("127.0.0.1:{port}")))),
        "{welcome}"
    );
    let answer = answered_on_wss(&mut socket, live.call(1)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    // The old path records its connection for the list of devices.
    let row = live.row(&phone)?.context("a row")?;
    assert_eq!(row.last_path.as_deref(), Some("wss"));
    assert_eq!(row.last_ip.as_deref(), Some("127.0.0.1"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_updated_phone_moves_to_iroh_by_itself_keeping_its_key_and_row() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let phone = Arc::new(Phone::new()?);
    let before = live.register(&phone, "Ada's iPhone")?;
    let (mut socket, welcome) = live.old(&phone).await?;
    let ada = app(&phone)?;
    let (session, iroh_welcome) = welcomed(&ada, offered(&welcome)?).await?;
    assert_eq!(iroh_welcome.device, phone.id(), "the same row");
    let wss = iroh_welcome
        .wss
        .context("the Iroh welcome tells the wss:// path")?;
    assert_eq!(wss.url, format!("wss://{}/client", live.wss));
    assert_eq!(wss.pin, live.pin.to_vec());
    let answer = answered_on_iroh(&session, live.call(1)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    // The phone registered its transport key; nobody paired again.
    let transport = ada.transport_id();
    wait_until(|| {
        live.row(&phone)
            .ok()
            .flatten()
            .is_some_and(|row| row.transport_id.as_deref() == Some(transport.as_str()))
    })
    .await?;
    let rows = live.core.state.store.lock().paired_phones()?;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        row.paired_at, before.paired_at,
        "the pairing is the one from before"
    );
    assert_eq!(row.last_path.as_deref(), Some("direct"));
    assert_eq!(row.model.as_deref(), Some("iPhone 17 Pro"));
    // The old socket still answers until the app closes it.
    let answer = answered_on_wss(&mut socket, live.call(2)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    let listed = crate::phones::phones(&live.core)?;
    assert!(listed[0].connected && listed[0].path.as_deref() == Some("direct"));
    // Once the app closes the old socket, the phone is still connected,
    // over Iroh alone.
    socket.close(None).await?;
    let id = phone.id();
    wait_until(|| !crate::phones::sockets().devices().contains(&id)).await?;
    let listed = crate::phones::phones(&live.core)?;
    assert!(
        listed[0].connected && listed[0].path.as_deref() == Some("direct"),
        "connected over Iroh alone"
    );
    ada.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moved_phone_carries_on_over_wss_after_a_rollback_and_moves_again() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let phone = Arc::new(Phone::new()?);
    live.register(&phone, "Ada's iPhone")?;
    let (_socket, welcome) = live.old(&phone).await?;
    let ada = app(&phone)?;
    let (session, _) = welcomed(&ada, offered(&welcome)?).await?;
    let answer = answered_on_iroh(&session, live.call(1)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    let id = live.endpoint_id()?;
    let saved = live
        .core
        .state
        .config
        .lock()
        .connections
        .clone()
        .context("connections.toml")?
        .port;

    // Rolled back: a build from before Iroh reads phones.toml and the rows
    // only. Without connections.toml this daemon does just that.
    let connections_file = crate::config::connections_path(&crate::config::file());
    let kept = fs_err::read_to_string(&connections_file)?;
    fs_err::remove_file(&connections_file)?;
    crate::config::reload(&live.core);
    wait_until(|| crate::phone_endpoint::state() == EndpointState::Off).await?;
    match ended(&session).await? {
        PhoneError::Closed { code, .. } => assert_eq!(code, 4004),
        other => bail!("the session ended {other:?}"),
    }
    let (mut socket, welcome) = live.old(&phone).await?;
    assert!(
        welcome.get("iroh").is_none(),
        "a computer serving no Iroh offers none: {welcome}"
    );
    let answer = answered_on_wss(&mut socket, live.call(1)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    let row = live.row(&phone)?.context("the row survives")?;
    assert!(
        row.transport_id.is_some(),
        "and keeps what the new code wrote"
    );

    // Updated again: a build from before Iroh never touches
    // connections.toml, so it is there as it was.
    let _ = saved;
    fs_err::write(&connections_file, kept)?;
    crate::config::reload(&live.core);
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. })).await?;
    assert_eq!(live.endpoint_id()?, id, "the same endpoint key");
    let (_socket, welcome) = live.old(&phone).await?;
    let (session, iroh_welcome) = welcomed(&ada, offered(&welcome)?).await?;
    assert_eq!(iroh_welcome.device, phone.id());
    let answer = answered_on_iroh(&session, live.call(2)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    ada.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn migrating_phones_toml_keeps_every_row_and_turns_public_relays_on() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    // A computer that never used phones: nothing to migrate.
    crate::phones::migrate(&core, None).await;
    assert!(core.state.config.lock().connections.is_none());
    assert!(!root.path().join("phones-relays-notice").exists());

    crate::config::patch(
        &core,
        json!({"phones": {"enabled": true, "address": "127.0.0.1", "port": 8722}}),
    )
    .await?;
    let rows: Vec<PairedPhone> = (0..2)
        .map(|n| PairedPhone {
            id: format!("{n:032x}"),
            name: format!("Phone {n}"),
            platform: Platform::Android,
            public_key: "k".into(),
            paired_at: format!("2026-11-2{n}T08:00:00.000Z"),
            last_seen_at: Some("2026-11-29T08:00:00.000Z".into()),
            ..Default::default()
        })
        .collect();
    for row in &rows {
        core.state.store.lock().pair_phone(row)?;
    }
    crate::phones::migrate(&core, None).await;
    let migrated = core.state.config.lock().connections.clone();
    assert_eq!(
        migrated,
        Some(river_pilot_net::settings::Connections {
            phones: true,
            relays: river_pilot_net::settings::Relays::Public,
            lookup: Some(river_pilot_net::settings::Lookup::Public),
            listen: river_pilot_net::settings::Listen::Addresses(vec!["127.0.0.1".parse()?]),
            port: 8722,
            port_mapping: Some(false),
        })
    );
    assert_eq!(
        core.state.store.lock().paired_phones()?,
        rows,
        "every row stays, unchanged"
    );
    assert!(
        root.path().join("phones-relays-notice").exists(),
        "Settings says once that relays are on"
    );
    let status = crate::phones::status(&core)?;
    assert_eq!(status["notice"], "relays");
    crate::phones::backend(&core, "phone_notice_dismiss", &json!({})).await?;
    assert_eq!(crate::phones::status(&core)?["notice"], Value::Null);
    // phones.toml stays for the wss:// path, and for a rollback.
    assert!(core.state.config.lock().phones.enabled);

    // Once only: a change the user made later stays.
    crate::config::patch(&core, json!({"connections": {"relays": "none"}})).await?;
    crate::phones::migrate(&core, None).await;
    assert_eq!(
        core.state
            .config
            .lock()
            .connections
            .as_ref()
            .map(|c| c.relays.clone()),
        Some(river_pilot_net::settings::Relays::None)
    );
    // Turning phones off there turns the wss:// path off for a rollback too.
    crate::config::patch(&core, json!({"connections": {"phones": false}})).await?;
    assert!(!core.state.config.lock().phones.enabled);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_listening_everywhere_migrates_to_every_interface_and_one_off_stays_off()
-> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": false, "address": "0.0.0.0", "port": 9000}}),
    )
    .await?;
    // Turning phones off already set the move going; it runs once.
    crate::phones::migrate(&core, None).await;
    wait_until(|| core.state.config.lock().connections.is_some()).await?;
    let migrated = core
        .state
        .config
        .lock()
        .connections
        .clone()
        .context("migrated")?;
    assert!(!migrated.phones, "phones stay off");
    assert_eq!(migrated.listen, river_pilot_net::settings::Listen::All);
    assert_eq!(migrated.port, 9000);
    // The older path never asked the router for anything: the moved
    // computer does not either until its user turns port mapping on.
    assert_eq!(migrated.port_mapping, Some(false));
    assert!(!migrated.maps_router_port(), "no UPnP, NAT-PMP or PCP");
    // A fresh install also leaves router port mapping off until opted in.
    assert!(!river_pilot_net::settings::Connections::default().maps_router_port());
    assert!(
        river_pilot_net::settings::Connections {
            port_mapping: Some(true),
            ..Default::default()
        }
        .maps_router_port()
    );
    assert!(
        !root.path().join("phones-relays-notice").exists(),
        "no relay is used while phones are off"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_one_of_two_phones_closes_it_on_both_paths_and_leaves_the_other() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    let bob = Phone::new()?;
    live.register(&ada, "Ada's iPhone")?;
    live.register(&bob, "Bob's Pixel")?;
    let (mut ada_wss, welcome) = live.old(&ada).await?;
    let address = offered(&welcome)?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, address.clone()).await?;
    let (mut bob_wss, _) = live.old(&bob).await?;
    let id = live.endpoint_id()?;

    crate::phones::backend(&live.core, "phone_revoke", &json!({"id": ada.id()})).await?;
    // At once, on both paths.
    match ended(&session).await? {
        PhoneError::Closed { code, reason } => {
            assert_eq!((code, reason.as_str()), (4001, "revoked"));
        }
        other => bail!("the Iroh session ended {other:?}"),
    }
    let (code, _) = refused(&mut ada_wss).await?;
    assert_eq!(code, CLOSE_NOT_PAIRED);
    // The other phone never dropped.
    let answer = answered_on_wss(&mut bob_wss, live.call(1)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    // And the revoked one gets back in by no path.
    match timeout(WAIT, ada_app.connect(address, None).next()).await? {
        Err(PhoneError::Closed { code, .. }) => assert_eq!(code, 4001),
        Err(other) => bail!("a revoked phone's dial ended {other:?}"),
        Ok(_) => bail!("a revoked phone got back in over Iroh"),
    }
    let mut socket = open_pinned(live.wss, &live.certificate, "/client", None).await?;
    let nonce = challenge(&mut socket).await?;
    send(
        &mut socket,
        &serde_json::to_value(ada.hello(&nonce, Some(&live.pin), None)?)?,
    )
    .await?;
    assert_eq!(refused(&mut socket).await?.0, CLOSE_NOT_PAIRED);
    // No key changed.
    assert_eq!(live.endpoint_id()?, id);
    let now = crate::phones::wss_identity().context("the wss:// listener")?;
    assert_eq!(now.pin(), &live.pin, "the same certificate key");
    assert!(live.row(&bob)?.is_some());
    ada_app.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_phone_on_wss_leaves_one_on_iroh() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    let bob = Phone::new()?;
    live.register(&ada, "Ada's iPhone")?;
    live.register(&bob, "Bob's Pixel")?;
    let (_ada_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    let (mut bob_wss, _) = live.old(&bob).await?;
    crate::phones::backend(&live.core, "phone_revoke", &json!({"id": bob.id()})).await?;
    assert_eq!(refused(&mut bob_wss).await?.0, CLOSE_NOT_PAIRED);
    let answer = answered_on_iroh(&session, live.call(1)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    ada_app.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_again_closes_the_old_pairings_wss_sockets_and_a_late_unpair_removes_nothing()
-> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    let first = live.register(&ada, "Ada's iPhone")?;
    let (mut old_socket, _) = live.old(&ada).await?;
    // Ada pairs again, over Iroh, with Allow.
    let offer = crate::phones::backend(&live.core, "phone_pair", &json!({})).await?;
    let river_pilot_phone_client::PairingLink::V2 { daemon, code, .. } =
        river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("a link")?)?
    else {
        bail!("not a version 2 link");
    };
    let ada_app = app(&ada)?;
    let dial = ada_app.connect(
        daemon,
        Some(river_pilot_phone_client::PairingClaim {
            code,
            name: "Ada's iPhone".into(),
        }),
    );
    let DialEvent::AwaitingApproval { digits } = timeout(WAIT, dial.next()).await?? else {
        bail!("not asked to wait for Allow");
    };
    let state = crate::phones::backend(
        &live.core,
        "phone_pair_state",
        &json!({"offer": offer["offer"]}),
    )
    .await?;
    assert_eq!(state["state"], "awaitingApproval", "{state}");
    assert_eq!(
        state["digits"],
        digits.as_str(),
        "both ends show the same digits"
    );
    crate::phones::backend(
        &live.core,
        "phone_allow",
        &json!({"attempt": state["attempt"]}),
    )
    .await?;
    let DialEvent::Welcomed { session, .. } = timeout(WAIT, dial.next()).await?? else {
        bail!("not welcomed");
    };
    // The socket of the pairing from before closes, so it cannot act on the
    // new one.
    assert_eq!(refused(&mut old_socket).await?.0, CLOSE_NOT_PAIRED);
    let row = live.row(&ada)?.context("paired")?;
    assert_ne!(row.generation(), first.generation());
    // A late unpair from the pairing before removes nothing.
    assert!(!crate::phones::unpair(
        &live.core,
        &ada.id(),
        first.generation()
    )?);
    assert!(live.row(&ada)?.is_some());
    let answer = answered_on_iroh(&session, live.call(1)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    // Its own unpair, over the new pairing, does.
    let unpaired = answered_on_iroh(
        &session,
        json!({"type": "call", "host": live.core.state.host, "id": 2, "call": "unpair", "args": {}}),
    )
    .await;
    // Answered, or cut off by its own unpair: either way, the row goes.
    drop(unpaired);
    wait_until(|| live.row(&ada).ok().flatten().is_none()).await?;
    ada_app.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn reset_connection_key_gives_new_keys_and_unpairs_every_phone_on_both_paths() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    let bob = Phone::new()?;
    live.register(&ada, "Ada's iPhone")?;
    live.register(&bob, "Bob's Pixel")?;
    let (_ada_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    let (mut bob_wss, _) = live.old(&bob).await?;
    let id = live.endpoint_id()?;

    crate::phones::backend(&live.core, "phone_reset", &json!({})).await?;
    match ended(&session).await? {
        PhoneError::Closed { code, reason } => assert_eq!((code, reason.as_str()), (4001, "reset")),
        other => bail!("the Iroh session ended {other:?}"),
    }
    assert_eq!(refused(&mut bob_wss).await?.0, CLOSE_NOT_PAIRED);
    assert!(live.core.state.store.lock().paired_phones()?.is_empty());
    wait_until(|| {
        matches!(crate::phone_endpoint::state(), EndpointState::Ready { id: ref now, .. } if *now != id)
            && crate::phones::wss_identity().is_some_and(|identity| *identity.pin() != live.pin)
    })
    .await?;
    ada_app.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn unpair_every_phone_closes_them_all_and_changes_no_key() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    let id = live.endpoint_id()?;
    let unpaired = crate::phones::backend(&live.core, "phone_unpair_all", &json!({})).await?;
    assert_eq!(unpaired["unpaired"], 1);
    match ended(&session).await? {
        PhoneError::Closed { code, reason } => {
            assert_eq!((code, reason.as_str()), (4001, "revoked"))
        }
        other => bail!("the Iroh session ended {other:?}"),
    }
    assert!(live.core.state.store.lock().paired_phones()?.is_empty());
    assert_eq!(live.endpoint_id()?, id, "the endpoint key stays");
    let now = crate::phones::wss_identity().context("the wss:// listener")?;
    assert_eq!(*now.pin(), live.pin, "the certificate key stays");
    ada_app.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_stopping_tells_phones_to_come_back_at_once() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    crate::phones::stopping().await;
    match ended(&session).await? {
        PhoneError::Closed { code, .. } => assert_eq!(code, 4006),
        other => bail!("the Iroh session ended {other:?}"),
    }
    wait_until(|| crate::phone_endpoint::state() == EndpointState::Off).await?;
    assert!(live.row(&ada)?.is_some(), "nobody is unpaired");
    ada_app.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endpoint_iroh_ended_is_replaced_and_its_phone_comes_back() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let address = offered(&welcome)?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, address.clone()).await?;
    let EndpointState::Ready { id, port, .. } = crate::phone_endpoint::state() else {
        bail!("the endpoint is not ready");
    };

    // The replacement's start says the lost endpoint was noticed: until
    // then the state still reads ready.
    let reached = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Notify::new());
    *crate::phone_endpoint::START_GATE.lock() = Some((reached.clone(), go.clone()));
    crate::phone_endpoint::end_underneath().await?;
    ended(&session).await?;
    timeout(WAIT, reached.notified())
        .await
        .context("no replacement was started")?;
    assert_eq!(crate::phone_endpoint::state(), EndpointState::Starting);
    go.notify_one();
    // The same key on the same port: the phone dials what it dialled before.
    wait_until(|| {
        matches!(
            crate::phone_endpoint::state(),
            EndpointState::Ready { id: ref now, port: at, .. } if *now == id && at == port
        )
    })
    .await?;
    let (session, _) = welcomed(&ada_app, address).await?;
    let answer = answered_on_iroh(&session, live.call(1)).await?;
    assert!(answer["result"]["threads"].is_array(), "{answer}");
    assert!(live.row(&ada)?.is_some(), "nobody is unpaired");
    ada_app.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replacement_that_cannot_bind_its_port_is_tried_again_until_it_can() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let EndpointState::Ready { id, port, .. } = crate::phone_endpoint::state() else {
        bail!("the endpoint is not ready");
    };
    // Hold the replacement's start until its port is taken: the lost
    // endpoint has let go of it by then.
    let reached = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Notify::new());
    *crate::phone_endpoint::START_GATE.lock() = Some((reached.clone(), go.clone()));
    crate::phone_endpoint::end_underneath().await?;
    timeout(WAIT, reached.notified())
        .await
        .context("no replacement was started")?;
    let taken = std::net::UdpSocket::bind(("127.0.0.1", port))?;
    go.notify_one();
    wait_until(|| {
        matches!(
            crate::phone_endpoint::state(),
            EndpointState::Failed {
                port_in_use: true,
                ..
            }
        )
    })
    .await?;

    drop(taken);
    wait_until(|| {
        matches!(
            crate::phone_endpoint::state(),
            EndpointState::Ready { id: ref now, port: at, .. } if *now == id && at == port
        )
    })
    .await?;
    drop(live);
    Ok(())
}

/// A host link's probe tells the supervisor its needs changed and leaves
/// the settings' revision as it was: the start it causes fails like the one
/// before, and the next is still tried on the timer.
#[tokio::test(flavor = "multi_thread")]
async fn a_probe_while_a_replacement_cannot_bind_leaves_it_tried_again() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let EndpointState::Ready { id, port, .. } = crate::phone_endpoint::state() else {
        bail!("the endpoint is not ready");
    };
    let failed_on_its_port = || {
        matches!(
            crate::phone_endpoint::state(),
            EndpointState::Failed {
                port_in_use: true,
                ..
            }
        )
    };
    let hold_next_start = || {
        let reached = Arc::new(tokio::sync::Notify::new());
        let go = Arc::new(tokio::sync::Notify::new());
        *crate::phone_endpoint::START_GATE.lock() = Some((reached.clone(), go.clone()));
        (reached, go)
    };
    let (reached, go) = hold_next_start();
    crate::phone_endpoint::end_underneath().await?;
    timeout(WAIT, reached.notified())
        .await
        .context("no replacement was started")?;
    let taken = std::net::UdpSocket::bind(("127.0.0.1", port))?;
    go.notify_one();
    wait_until(failed_on_its_port).await?;

    // The probe's lease comes and goes while the supervisor waits to try
    // again; the start that follows it still finds the port taken.
    let (reached, go) = hold_next_start();
    drop(crate::phone_endpoint::acquire_probe_lease(&live.core));
    timeout(WAIT, reached.notified())
        .await
        .context("nothing was started after the probe")?;
    go.notify_one();
    wait_until(failed_on_its_port).await?;

    drop(taken);
    wait_until(|| {
        matches!(
            crate::phone_endpoint::state(),
            EndpointState::Ready { id: ref now, port: at, .. } if *now == id && at == port
        )
    })
    .await?;
    drop(live);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_lookup_reaches_connected_phones_before_the_endpoint_restarts() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    let id = live.endpoint_id()?;
    // A lookup server on a loopback port nothing answers: nothing leaves
    // this machine.
    let lookup = "https://127.0.0.1:1/pkarr";
    crate::config::patch(&live.core, json!({"connections": {"lookup": lookup}})).await?;
    let mut told = None;
    let end = loop {
        match timeout(WAIT, session.recv()).await? {
            Ok(SessionEvent::SettingsChanged { lookup, .. }) => told = Some(lookup),
            Ok(_) => {}
            Err(error) => break error,
        }
    };
    assert_eq!(
        told,
        Some(river_pilot_phone_client::Lookup::Custom { url: lookup.into() }),
        "the phone heard the new lookup first"
    );
    match end {
        PhoneError::Closed { code, .. } => assert_eq!(code, 4006, "then came straight back"),
        other => bail!("the session ended {other:?}"),
    }
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. })).await?;
    assert_eq!(live.endpoint_id()?, id, "the same key");
    ada_app.shutdown();
    Ok(())
}

/// A reset while connected phones are told new settings: the phone still
/// connected hears the reset's own 4001 `reset`, never a restart's 4006,
/// so it forgets this computer rather than dialling a key nothing answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_reset_while_phones_hear_new_settings_tells_them_reset() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    let (reached, resume) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *crate::phone_endpoint::PUSH_GATE.lock() = Some((reached.clone(), resume));
    // A lookup server on a loopback port nothing answers: nothing leaves
    // this machine.
    crate::config::patch(
        &live.core,
        json!({"connections": {"lookup": "https://127.0.0.1:1/pkarr"}}),
    )
    .await?;
    timeout(WAIT, reached.notified())
        .await
        .context("the push to phones began")?;
    let reset = tokio::spawn({
        let core = live.core.clone();
        async move { crate::phones::backend(&core, "phone_reset", &json!({})).await }
    });
    let end = timeout(WAIT, async {
        loop {
            match session.recv().await {
                Ok(_) => {}
                Err(error) => break error,
            }
        }
    })
    .await
    .context("the session ended")?;
    match end {
        PhoneError::Closed { code, reason } => {
            assert_eq!((code, reason.as_str()), (4001, "reset"), "the reset's word");
        }
        other => bail!("the session ended {other:?}"),
    }
    timeout(WAIT, reset)
        .await
        .context("the reset finished")???;
    ada_app.shutdown();
    Ok(())
}

/// A phone holds at most four connections across both paths together: a
/// fifth replaces its oldest, whichever path that is on, with 1013.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_holds_at_most_four_connections_across_both_paths() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (mut wss1, welcome) = live.old(&ada).await?;
    let address = offered(&welcome)?;
    let ada_app = app(&ada)?;
    let (iroh1, _) = welcomed(&ada_app, address.clone()).await?;
    let (mut wss2, _) = live.old(&ada).await?;
    let (iroh2, _) = welcomed(&ada_app, address.clone()).await?;
    // A fifth, on Iroh, replaces the oldest, on wss://.
    let (iroh3, _) = welcomed(&ada_app, address.clone()).await?;
    assert_eq!(refused(&mut wss1).await?.0, 1013);
    // A sixth, on wss://, replaces the oldest now, on Iroh.
    let (mut wss3, _) = live.old(&ada).await?;
    match ended(&iroh1).await? {
        PhoneError::Closed { code, .. } => assert_eq!(code, 1013),
        other => bail!("the oldest Iroh session ended {other:?}"),
    }
    // The four newest all still answer.
    let mut id = 10;
    for session in [&iroh2, &iroh3] {
        id += 1;
        let answer = answered_on_iroh(session, live.call(id)).await?;
        assert_eq!(answer["type"], "result", "{answer}");
    }
    for socket in [&mut wss2, &mut wss3] {
        id += 1;
        let answer = answered_on_wss(socket, live.call(id)).await?;
        assert_eq!(answer["type"], "result", "{answer}");
    }
    ada_app.shutdown();
    Ok(())
}

/// While the move to `connections.toml` waits for its address to resolve,
/// a change of the new settings from anywhere is refused, and nothing is
/// written: no file from the defaults turns phones off or listens wider
/// than chosen, and phones on the older path stay. Once the address
/// resolves, the move runs as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_connections_change_is_refused_while_the_move_waits_and_older_phones_stay() -> Result<()>
{
    let _guard = crate::phones::lock_for_test().await;
    crate::phones::HOLD_MIGRATION.store(true, std::sync::atomic::Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let port = free_port()?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": true, "address": "127.0.0.1", "port": port}}),
    )
    .await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| {
        crate::phones::status(&core).is_ok_and(|status| status["listener"]["state"] == "listening")
    })
    .await?;
    let identity = crate::phones::wss_identity().context("the wss:// listener")?;
    let live = Live {
        wss: SocketAddr::from(([127, 0, 0, 1], port)),
        certificate: identity.certificate().to_vec(),
        pin: *identity.pin(),
        _root: root,
        core: core.clone(),
        statuses: Arc::default(),
        supervise,
    };
    let ada = Phone::new()?;
    live.register(&ada, "Ada's iPhone")?;
    let (mut socket, welcome) = live.old(&ada).await?;
    assert!(welcome.get("iroh").is_none(), "no endpoint before the move");
    // Revoking, renaming and unpairing touch no settings: they work while
    // the move waits, and a revoked phone's socket closes with 4001 at once
    // while the others stay.
    let bob = Phone::new()?;
    live.register(&bob, "Bob's Pixel")?;
    let (mut bob_socket, _) = live.old(&bob).await?;
    crate::phones::backend(
        &core,
        "phone_rename",
        &json!({"id": bob.id(), "name": "Bob"}),
    )
    .await?;
    crate::phones::backend(&core, "phone_revoke", &json!({"id": bob.id()})).await?;
    assert_eq!(refused(&mut bob_socket).await?.0, CLOSE_NOT_PAIRED);
    assert!(live.row(&bob)?.is_none());

    let refused = crate::config::patch(&core, json!({"connections": {"relays": "none"}}))
        .await
        .expect_err("refused while the move waits");
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("still moving")
            && refused.contains("127.0.0.1")
            && refused.contains("older app keep working"),
        "{refused}"
    );
    assert!(core.state.config.lock().connections.is_none());
    assert!(
        !crate::config::connections_path(&crate::config::file()).exists(),
        "nothing written from the defaults"
    );
    let answer = answered_on_wss(&mut socket, live.call(1)).await?;
    assert_eq!(answer["type"], "result", "the older phone stays: {answer}");

    // The address resolves: the move runs as the listener runs it. The
    // endpoint is held down, so it never reaches n0's relays from a test.
    crate::phone_endpoint::halt(river_pilot_net::Close::restarting(), None).await;
    crate::phones::HOLD_MIGRATION.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::phones::migrate(&core, Some(&["127.0.0.1".parse()?])).await;
    let moved = core.state.config.lock().connections.clone();
    assert_eq!(
        moved,
        Some(river_pilot_net::settings::Connections {
            phones: true,
            relays: river_pilot_net::settings::Relays::Public,
            lookup: Some(river_pilot_net::settings::Lookup::Public),
            listen: river_pilot_net::settings::Listen::Addresses(vec!["127.0.0.1".parse()?]),
            port,
            port_mapping: Some(false),
        }),
        "listening where the user chose, not wider"
    );
    let answer = answered_on_wss(&mut socket, live.call(2)).await?;
    assert_eq!(answer["type"], "result", "and still there after: {answer}");
    // From now on the new settings change as any do.
    crate::config::patch(&core, json!({"connections": {"relays": "none"}})).await?;
    Ok(())
}

/// Phones turned off while the move waits on a name that does not resolve:
/// the move still waits, with nothing written from the defaults, and a
/// change of the new settings is refused, saying how phones come back.
#[tokio::test(flavor = "multi_thread")]
async fn turning_phones_off_while_the_move_waits_leaves_it_waiting() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": true, "address": "pending.invalid", "port": 8722}}),
    )
    .await?;
    crate::config::patch(&core, json!({"phones": {"enabled": false}})).await?;
    crate::phones::migrate(&core, None).await;
    assert!(
        core.state.config.lock().connections.is_none(),
        "still waiting"
    );
    assert_eq!(
        core.state.config.lock().phones_moving.as_deref(),
        Some("pending.invalid")
    );
    assert!(!crate::config::connections_path(&crate::config::file()).exists());
    let refused = crate::config::patch(&core, json!({"connections": {"phones": true}}))
        .await
        .expect_err("refused while the move waits, phones off too");
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("still moving")
            && refused.contains("Turning phones on uses the older connection"),
        "{refused}"
    );
    Ok(())
}

/// A first start with phones off and a name that does not resolve: the
/// move waits, phones off, never falling back to every interface.
#[tokio::test(flavor = "multi_thread")]
async fn a_phones_off_start_with_a_name_that_does_not_resolve_stays_unmigrated() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": false, "address": "pending.invalid", "port": 8722}}),
    )
    .await?;
    // The move a start runs.
    crate::phones::migrate(&core, None).await;
    assert!(core.state.config.lock().connections.is_none());
    assert_eq!(
        core.state.config.lock().phones_moving.as_deref(),
        Some("pending.invalid")
    );
    assert!(!crate::config::connections_path(&crate::config::file()).exists());
    Ok(())
}

/// Phones off and on again while the move waits: the older path goes and
/// comes back exactly, at the address phones.toml names; nothing is
/// written from the defaults, and once the address resolves the move
/// keeps it, with port mapping off.
#[tokio::test(flavor = "multi_thread")]
async fn turning_phones_off_and_on_while_the_move_waits_keeps_the_older_path() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phones::HOLD_MIGRATION.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let port = free_port()?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": true, "address": "127.0.0.1", "port": port}}),
    )
    .await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    let listening = |core: &Core| {
        crate::phones::status(core).is_ok_and(|status| status["listener"]["state"] == "listening")
    };
    wait_until(|| listening(&core)).await?;
    let identity = crate::phones::wss_identity().context("the wss:// listener")?;
    let mut live = Live {
        wss: SocketAddr::from(([127, 0, 0, 1], port)),
        certificate: identity.certificate().to_vec(),
        pin: *identity.pin(),
        _root: root,
        core: core.clone(),
        statuses: Arc::default(),
        supervise,
    };
    let ada = Phone::new()?;
    live.register(&ada, "Ada's iPhone")?;
    let (mut socket, _) = live.old(&ada).await?;

    crate::config::patch(&core, json!({"phones": {"enabled": false}})).await?;
    assert_eq!(
        refused(&mut socket).await?.0,
        river_pilot_relay_protocol::direct::CLOSE_OFF
    );
    assert!(core.state.config.lock().connections.is_none());
    assert_eq!(
        core.state.config.lock().phones_moving.as_deref(),
        Some("127.0.0.1")
    );
    assert!(!crate::config::connections_path(&crate::config::file()).exists());

    // Off for certain before on again: the listener's state still reads
    // the start before until its loop has stopped it.
    wait_until(|| !listening(&core)).await?;
    crate::config::patch(&core, json!({"phones": {"enabled": true}})).await?;
    wait_until(|| listening(&core)).await?;
    // Each start of the listener makes a new certificate from the same key,
    // so the pin stays and the certificate bytes change.
    let identity = crate::phones::wss_identity().context("the wss:// listener again")?;
    assert_eq!(*identity.pin(), live.pin, "the same key, so the same pin");
    live.certificate = identity.certificate().to_vec();
    let (mut socket, welcome) = live.old(&ada).await?;
    assert!(welcome.get("iroh").is_none(), "no endpoint before the move");
    let answer = answered_on_wss(&mut socket, live.call(1)).await?;
    assert_eq!(answer["type"], "result", "the older path is back: {answer}");
    assert!(!crate::config::connections_path(&crate::config::file()).exists());

    // The address resolves: the move keeps it, and maps no port.
    crate::phones::HOLD_MIGRATION.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::phones::migrate(&core, Some(&["127.0.0.1".parse()?])).await;
    let moved = core
        .state
        .config
        .lock()
        .connections
        .clone()
        .context("moved")?;
    assert_eq!(
        moved.listen,
        river_pilot_net::settings::Listen::Addresses(vec!["127.0.0.1".parse()?])
    );
    assert_eq!(moved.port_mapping, Some(false));
    assert!(!moved.maps_router_port());
    assert!(core.state.config.lock().phones_moving.is_none());
    let answer = answered_on_wss(&mut socket, live.call(2)).await?;
    assert_eq!(answer["type"], "result", "{answer}");
    Ok(())
}

/// `phone_migrate` runs only while the move waits.
#[tokio::test(flavor = "multi_thread")]
async fn phone_migrate_is_refused_unless_the_move_waits() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let refused = crate::phones::backend(&live.core, "phone_migrate", &json!({"listen": "all"}))
        .await
        .expect_err("phones have moved");
    assert!(
        format!("{refused:#}").contains("not waiting"),
        "{refused:#}"
    );
    let before = live.core.state.config.lock().connections.clone();
    assert!(before.is_some());
    assert_eq!(
        live.core.state.config.lock().connections,
        before,
        "unchanged"
    );

    // A computer that never used phones.toml has nothing to move: this
    // one's settings without connections.toml or phones.toml.
    let file = crate::config::connections_path(&crate::config::file());
    fs_err::remove_file(&file)?;
    fs_err::remove_file(crate::config::Phones::path(&crate::config::file()))?;
    crate::config::reload(&live.core);
    assert!(live.core.state.config.lock().phones_moving.is_none());
    let refused = crate::phones::backend(&live.core, "phone_migrate", &json!({"listen": "all"}))
        .await
        .expect_err("nothing to move");
    assert!(
        format!("{refused:#}").contains("not waiting"),
        "{refused:#}"
    );
    assert!(!file.exists(), "and nothing written");
    Ok(())
}

/// `phone_migrate` runs the move at once, with exactly the listen chosen,
/// n0's relays and lookup, the old port, phones as they were, and port
/// mapping off, even on every interface. A phone on the older path carries
/// on, and its next welcome offers the new endpoint.
#[tokio::test(flavor = "multi_thread")]
async fn phone_migrate_moves_now_with_the_chosen_listen_and_port_mapping_off() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phones::HOLD_MIGRATION.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let port = free_port()?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": true, "address": "127.0.0.1", "port": port}}),
    )
    .await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| {
        crate::phones::status(&core).is_ok_and(|status| status["listener"]["state"] == "listening")
    })
    .await?;
    let identity = crate::phones::wss_identity().context("the wss:// listener")?;
    let live = Live {
        wss: SocketAddr::from(([127, 0, 0, 1], port)),
        certificate: identity.certificate().to_vec(),
        pin: *identity.pin(),
        _root: root,
        core: core.clone(),
        statuses: Arc::default(),
        supervise,
    };
    let ada = Phone::new()?;
    live.register(&ada, "Ada's iPhone")?;
    let (mut socket, _) = live.old(&ada).await?;

    crate::phones::backend(&core, "phone_migrate", &json!({"listen": "all"})).await?;
    let moved = core.state.config.lock().connections.clone();
    assert_eq!(
        moved,
        Some(river_pilot_net::settings::Connections {
            phones: true,
            relays: river_pilot_net::settings::Relays::Public,
            lookup: Some(river_pilot_net::settings::Lookup::Public),
            listen: river_pilot_net::settings::Listen::All,
            port,
            port_mapping: Some(false),
        })
    );
    assert!(
        !moved.context("moved")?.maps_router_port(),
        "even on every interface"
    );
    let answer = answered_on_wss(&mut socket, live.call(1))
        .await
        .context("the older phone's call after the move")?;
    assert_eq!(
        answer["type"], "result",
        "the older phone carries on: {answer}"
    );
    wait_until(|| {
        !matches!(
            crate::phone_endpoint::state(),
            EndpointState::Off | EndpointState::Starting
        )
    })
    .await
    .context("the endpoint's start")?;
    let state = crate::phone_endpoint::state();
    ensure!(
        matches!(state, EndpointState::Ready { .. }),
        "the endpoint started: {state:?}"
    );
    let (_socket, welcome) = live.old(&ada).await.context("the next wss:// welcome")?;
    assert_eq!(
        welcome["iroh"]["endpoint"],
        live.endpoint_id()?.as_str(),
        "{welcome}"
    );
    assert!(
        crate::phones::backend(&core, "phone_migrate", &json!({"listen": "all"}))
            .await
            .is_err(),
        "once only"
    );
    Ok(())
}

/// `phonesMoved` tells a computer moved from `phones.toml` from a fresh
/// install: true only once both files are there, as on a moved `0.0.0.0`
/// computer, whose `phones.toml` names no address of its own.
#[tokio::test(flavor = "multi_thread")]
async fn phones_moved_says_a_computer_came_from_phones_toml() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let moved = |core: &Core| core.state.config.lock().phones_moved;
    assert!(!moved(&core), "nothing yet");

    // A fresh install chooses its connection: it has no phones.toml.
    crate::config::patch(
        &core,
        json!({"connections": {
            "phones": false, "relays": "none", "lookup": "none", "listen": "all", "port": 0,
        }}),
    )
    .await?;
    assert!(!moved(&core), "a fresh install");
    let sent = serde_json::to_value(&*core.state.config.lock())?;
    assert_eq!(sent["phonesMoved"], false, "{sent}");
    // An older window turns phones off: that writes a phones.toml, and the
    // computer still never moved.
    crate::config::patch(&core, json!({"phones": {"enabled": false}})).await?;
    assert!(crate::config::Phones::path(&crate::config::file()).exists());
    assert!(
        !moved(&core),
        "a fresh install, after an older window's off"
    );

    // A computer from before Iroh, listening on 0.0.0.0.
    let file = crate::config::file();
    fs_err::remove_file(crate::config::connections_path(&file))?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": false, "address": "0.0.0.0", "port": free_port()?}}),
    )
    .await?;
    assert!(!moved(&core), "not moved yet");
    assert_eq!(
        core.state.config.lock().phones_moving.as_deref(),
        Some("0.0.0.0")
    );
    crate::phones::migrate(&core, None).await;
    assert!(moved(&core), "moved");
    let sent = serde_json::to_value(&*core.state.config.lock())?;
    assert_eq!(sent["phonesMoved"], true, "{sent}");
    assert_eq!(sent["connections"]["portMapping"], false, "{sent}");
    Ok(())
}

/// A window from before Iroh knows only phones.toml: once phones have
/// moved, its off turns Iroh off too, and an Iroh phone hears 4004. Its on
/// never turns Iroh on: that is the new settings' to say.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_window_turning_phones_off_ends_iroh_too() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    crate::config::patch(&live.core, json!({"phones": {"enabled": false}})).await?;
    match ended(&session).await? {
        PhoneError::Closed { code, .. } => assert_eq!(code, 4004),
        other => bail!("the session ended {other:?}"),
    }
    let iroh_on = |live: &Live| {
        live.core
            .state
            .config
            .lock()
            .connections
            .as_ref()
            .map(|connections| connections.phones)
    };
    assert_eq!(iroh_on(&live), Some(false));
    crate::config::patch(&live.core, json!({"phones": {"enabled": true}})).await?;
    assert_eq!(
        iroh_on(&live),
        Some(false),
        "an older window's on stays its own"
    );
    ada_app.shutdown();
    Ok(())
}

/// A window from before Iroh opens a code but has no Allow: the phone that
/// scans it waits, and once the code closes it is refused, never paired.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_no_one_allows_fails_closed() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let offer = crate::phones::backend(&live.core, "phone_pair", &json!({})).await?;
    assert!(
        offer["remaining"]
            .as_u64()
            .is_some_and(|seconds| seconds > 0),
        "the reply says how long the code lasts: {offer}"
    );
    let river_pilot_phone_client::PairingLink::V2 { daemon, code, .. } =
        river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("a link")?)?
    else {
        bail!("not a version 2 link");
    };
    let ada = Arc::new(Phone::new()?);
    let ada_app = app(&ada)?;
    let dial = ada_app.connect(
        daemon,
        Some(river_pilot_phone_client::PairingClaim {
            code,
            name: "Ada's iPhone".into(),
        }),
    );
    let DialEvent::AwaitingApproval { .. } = timeout(WAIT, dial.next()).await?? else {
        bail!("not asked to wait for Allow");
    };
    crate::phones::backend(
        &live.core,
        "phone_pair_cancel",
        &json!({"offer": offer["offer"]}),
    )
    .await?;
    assert!(timeout(WAIT, dial.next()).await?.is_err(), "refused");
    assert!(live.row(&ada)?.is_none(), "never paired");
    ada_app.shutdown();
    Ok(())
}

/// A build refuses a setting it does not know: so a host from before Iroh,
/// whose settings have no `connections`, refuses a later window's change
/// of them, and the window shows the error rather than a silent nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_setting_a_build_does_not_know_is_refused() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let error = crate::config::patch(&core, json!({"aSettingFromALaterBuild": {"phones": true}}))
        .await
        .expect_err("refused");
    assert!(format!("{error:#}").contains("unknown field"), "{error:#}");
    Ok(())
}

/// The move writes what phones.toml says as it writes: phones turned off
/// while it resolved the address move off, and an address changed
/// meanwhile moves nothing to the old one's addresses.
#[tokio::test(flavor = "multi_thread")]
async fn the_move_takes_phones_toml_as_it_is_when_it_writes() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phones::HOLD_MIGRATION.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let port = free_port()?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": true, "address": "127.0.0.1", "port": port}}),
    )
    .await?;
    let here = || {
        river_pilot_net::settings::Listen::Addresses(vec![std::net::IpAddr::from([127, 0, 0, 1])])
    };
    crate::config::patch(&core, json!({"phones": {"enabled": false}})).await?;
    assert!(crate::phones::write_move(&core, "127.0.0.1", here()).await?);
    let moved = core
        .state
        .config
        .lock()
        .connections
        .clone()
        .context("moved")?;
    assert!(!moved.phones, "off, as phones.toml says as the move writes");
    assert_eq!(moved.port, port);

    let file = crate::config::connections_path(&crate::config::file());
    fs_err::remove_file(&file)?;
    crate::config::reload(&core);
    crate::config::patch(&core, json!({"phones": {"address": "127.0.0.2"}})).await?;
    assert!(!crate::phones::write_move(&core, "127.0.0.1", here()).await?);
    assert!(!file.exists(), "nothing moves to another address's");
    Ok(())
}

/// Phones on at no address never listened on the older path: they move
/// with phones off, so the update starts nothing where nothing listened.
#[tokio::test(flavor = "multi_thread")]
async fn phones_on_at_no_address_move_with_phones_off() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": true, "address": "", "port": free_port()?}}),
    )
    .await?;
    crate::phones::migrate(&core, None).await;
    let moved = core
        .state
        .config
        .lock()
        .connections
        .clone()
        .context("moved")?;
    assert!(!moved.phones);
    assert_eq!(moved.listen, river_pilot_net::settings::Listen::All);
    assert_eq!(moved.port_mapping, Some(false));
    assert!(
        crate::phones::status(&core)?["notice"].is_null(),
        "no relays notice"
    );
    Ok(())
}

/// A call a phone sent as it was revoked never starts once its connection
/// is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_queued_as_its_phone_is_revoked_never_starts() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    use std::sync::atomic::Ordering::SeqCst;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    let (reached, resume) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *crate::phone_endpoint::CALL_GATE.lock() = Some((reached.clone(), resume.clone()));
    session.send(live.call(1).to_string()).await?;
    timeout(WAIT, reached.notified()).await?;
    crate::phones::backend(&live.core, "phone_revoke", &json!({"id": ada.id()})).await?;
    match ended(&session).await? {
        PhoneError::Closed { code, .. } => assert_eq!(code, 4001),
        other => bail!("the session ended {other:?}"),
    }
    resume.notify_one();
    wait_until(|| crate::phone_endpoint::CALLS_SKIPPED.load(SeqCst) == 1).await?;
    assert_eq!(crate::phone_endpoint::CALLS_STARTED.load(SeqCst), 0);
    *crate::phone_endpoint::CALL_GATE.lock() = None;
    ada_app.shutdown();
    Ok(())
}

/// A phone that unpairs itself over Iroh is gone from the older path too:
/// its `wss://` sockets close with 4001.
#[tokio::test(flavor = "multi_thread")]
async fn an_unpair_over_iroh_closes_the_phones_wss_sockets_too() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (mut wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    let unpair = json!({"type": "call", "host": live.core.state.host, "id": 9, "call": "unpair", "args": {}});
    drop(answered_on_iroh(&session, unpair).await);
    assert_eq!(refused(&mut wss).await?.0, CLOSE_NOT_PAIRED);
    ada_app.shutdown();
    Ok(())
}

/// Allowing a phone that pairs again closes its connections over Iroh from
/// the pairing before, as its `wss://` sockets.
#[tokio::test(flavor = "multi_thread")]
async fn pairing_again_closes_the_older_pairings_iroh_connections() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let old_app = app(&ada)?;
    let (old_session, _) = welcomed(&old_app, offered(&welcome)?).await?;
    let offer = crate::phones::backend(&live.core, "phone_pair", &json!({})).await?;
    let river_pilot_phone_client::PairingLink::V2 { daemon, code, .. } =
        river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("a link")?)?
    else {
        bail!("not a version 2 link");
    };
    let new_app = app(&ada)?;
    let dial = new_app.connect(
        daemon,
        Some(river_pilot_phone_client::PairingClaim {
            code,
            name: "Ada's iPhone".into(),
        }),
    );
    let DialEvent::AwaitingApproval { .. } = timeout(WAIT, dial.next()).await?? else {
        bail!("not asked to wait for Allow");
    };
    let state = crate::phones::backend(
        &live.core,
        "phone_pair_state",
        &json!({"offer": offer["offer"]}),
    )
    .await?;
    crate::phones::backend(
        &live.core,
        "phone_allow",
        &json!({"attempt": state["attempt"]}),
    )
    .await?;
    let DialEvent::Welcomed { .. } = timeout(WAIT, dial.next()).await?? else {
        bail!("not welcomed");
    };
    match ended(&old_session).await? {
        PhoneError::Closed { code, .. } => assert_eq!(code, 4001),
        other => bail!("the older session ended {other:?}"),
    }
    old_app.shutdown();
    new_app.shutdown();
    Ok(())
}

/// Turning phones off ends a pairing that waits for Allow, and its code.
#[tokio::test(flavor = "multi_thread")]
async fn turning_phones_off_ends_a_waiting_pairing_and_its_code() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let offer = crate::phones::backend(&live.core, "phone_pair", &json!({})).await?;
    let river_pilot_phone_client::PairingLink::V2 { daemon, code, .. } =
        river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("a link")?)?
    else {
        bail!("not a version 2 link");
    };
    let ada = Arc::new(Phone::new()?);
    let ada_app = app(&ada)?;
    let dial = ada_app.connect(
        daemon,
        Some(river_pilot_phone_client::PairingClaim {
            code,
            name: "Ada's iPhone".into(),
        }),
    );
    let DialEvent::AwaitingApproval { .. } = timeout(WAIT, dial.next()).await?? else {
        bail!("not asked to wait for Allow");
    };
    crate::config::patch(&live.core, json!({"connections": {"phones": false}})).await?;
    assert!(timeout(WAIT, dial.next()).await?.is_err(), "the wait ends");
    let state = crate::phones::backend(
        &live.core,
        "phone_pair_state",
        &json!({"offer": offer["offer"]}),
    )
    .await?;
    assert_ne!(state["state"], "open", "the code went too: {state}");
    assert_ne!(state["state"], "awaitingApproval", "{state}");
    ada_app.shutdown();
    Ok(())
}

/// Once the older path stops, the Iroh welcome stops offering it.
#[tokio::test(flavor = "multi_thread")]
async fn the_iroh_welcome_stops_offering_wss_once_it_stops() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let address = offered(&welcome)?;
    let ada_app = app(&ada)?;
    let (first, told) = welcomed(&ada_app, address.clone()).await?;
    assert!(told.wss.is_some(), "offered while it runs");
    first.shutdown();
    // phones.toml names no address now: the older path stops, Iroh goes on.
    crate::config::patch(&live.core, json!({"phones": {"address": ""}})).await?;
    wait_until(|| {
        crate::phones::status(&live.core).is_ok_and(|status| status["listener"]["state"] == "off")
    })
    .await?;
    let (_second, told) = welcomed(&ada_app, address).await?;
    assert!(told.wss.is_none(), "no longer offered: {:?}", told.wss);
    ada_app.shutdown();
    Ok(())
}

/// The paired phones' transport keys are known from the endpoint's start,
/// so a phone that registered one is never kept with strangers.
#[tokio::test(flavor = "multi_thread")]
async fn the_paired_phones_transport_keys_are_known_from_the_start() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let transport = river_pilot_net::SecretKey::generate().public().to_string();
    core.state.store.lock().pair_phone(&PairedPhone {
        id: "a-phone".into(),
        name: "Ada's iPhone".into(),
        platform: river_pilot_relay_protocol::direct::Platform::Ios,
        public_key: "a-key".into(),
        paired_at: "2026-11-30T00:00:00.000Z".into(),
        transport_id: Some(transport.clone()),
        ..PairedPhone::default()
    })?;
    crate::config::patch(&core, json!({"connections": direct_only(0)})).await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. })).await?;
    assert!(crate::phones::knows_transport(&transport));
    supervise.abort();
    Ok(())
}

/// What a key's endpoint id is.
fn endpoint_of(key: &[u8; crate::iroh_key::KEY_BYTES]) -> String {
    river_pilot_net::SecretKey::from_bytes(key)
        .public()
        .to_string()
}

/// Starts the phones on `root` as they are left, with Iroh allowed, and
/// returns the endpoint id they serve as.
async fn serving_on(root: &std::path::Path) -> Result<(Core, SupervisedTask, String)> {
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    let core = core(root)?;
    crate::config::patch(&core, json!({"connections": direct_only(0)})).await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. }))
        .await
        .with_context(|| format!("the endpoint is {:?}", crate::phone_endpoint::state()))?;
    let EndpointState::Ready { id, .. } = crate::phone_endpoint::state() else {
        bail!("the endpoint stopped");
    };
    Ok((core, supervise, id))
}

/// A Full reset run by a build from before Iroh: the store and the settings
/// files go, with a new host id, but the connection key, its record, the
/// move's notice and its marker stay, as that build never knew them. The
/// next start of this build replaces the key, so the computer's Iroh
/// identity does not outlive the reset, and drops the notice and marker, so
/// a computer that now turns phones on is not taken for a moved one.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_reset_by_an_older_build_leaves_no_iroh_identity() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let left = [9u8; crate::iroh_key::KEY_BYTES];
    crate::private_file::write(&crate::iroh_key::path(root.path()), &left, "test key")?;
    crate::iroh_key::record_host(root.path(), "the-host-before-the-reset")?;
    let notice = root.path().join("phones-relays-notice");
    fs_err::write(&notice, "relays\n")?;
    let marker = crate::config::moved_marker_path(&crate::config::file());
    fs_err::create_dir_all(marker.parent().context("the settings directory")?)?;
    fs_err::write(&marker, "moved\n")?;
    assert!(
        !root.path().join("remote-control-host-id").exists(),
        "the reset took the host id"
    );

    let (core, supervise, id) = serving_on(root.path()).await?;
    assert_ne!(id, endpoint_of(&left), "a new connection key");
    assert_ne!(
        fs_err::read(crate::iroh_key::path(root.path()))?,
        left.to_vec()
    );
    assert_eq!(
        crate::iroh_key::recorded_host(root.path())?.as_deref(),
        Some(core.state.store.lock().host.as_str())
    );
    assert!(
        !notice.exists(),
        "no notice of a move this computer never made"
    );
    assert!(!marker.exists());
    assert!(
        !core.state.config.lock().phones_moved,
        "phones turned on after the reset are not a moved computer's"
    );
    supervise.abort();
    Ok(())
}

/// A start keeps the key its host made: same endpoint, same record.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_keeps_the_connection_key() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let host = core(root.path())?.state.store.lock().host.clone();
    let key = [5u8; crate::iroh_key::KEY_BYTES];
    crate::private_file::write(&crate::iroh_key::path(root.path()), &key, "test key")?;
    crate::iroh_key::record_host(root.path(), &host)?;
    let notice = root.path().join("phones-relays-notice");
    fs_err::write(&notice, "relays\n")?;

    let (_core, supervise, id) = serving_on(root.path()).await?;
    assert_eq!(id, endpoint_of(&key));
    assert!(notice.exists(), "the notice waits for Settings");
    supervise.abort();
    Ok(())
}

/// An update from a build whose key has no record keeps the key, and
/// records it for this host.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_keeps_the_connection_key_and_records_its_host() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let key = [6u8; crate::iroh_key::KEY_BYTES];
    crate::private_file::write(&crate::iroh_key::path(root.path()), &key, "test key")?;

    let (core, supervise, id) = serving_on(root.path()).await?;
    assert_eq!(id, endpoint_of(&key));
    assert_eq!(
        crate::iroh_key::recorded_host(root.path())?.as_deref(),
        Some(core.state.store.lock().host.as_str())
    );
    supervise.abort();
    Ok(())
}

/// A connected phone whose path changes mid-session: its row records the
/// new path and address, and Settings hears of it at once in a
/// `river-pilot-phones` status, as it does of a connection's opening and close.
#[tokio::test(flavor = "multi_thread")]
async fn a_path_change_mid_session_is_told_to_settings() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let phone = Arc::new(Phone::new()?);
    live.register(&phone, "Ada's iPhone")?;
    let (path, paths) = tokio::sync::watch::channel(Some(river_pilot_net::PathKind::Direct(
        "127.0.0.1:50000".parse()?,
    )));
    crate::phone_iroh::TEST_PATHS.lock().replace(paths);
    let (_socket, welcome) = live.old(&phone).await?;
    let app = app(&phone)?;
    let (session, _) = welcomed(&app, offered(&welcome)?).await?;
    // A call answered: the session follows its paths by now.
    answered_on_iroh(&session, live.call(1)).await?;
    let device = phone.id();
    let mut statuses = live.statuses.0.subscribe();
    statuses.borrow_and_update();
    let relay = "https://relay.example.net./";
    path.send_replace(Some(river_pilot_net::PathKind::Relay(relay.parse()?)));
    let told = timeout(
        WAIT,
        statuses.wait_for(|statuses| {
            statuses.iter().any(|status| {
                status["phones"].as_array().is_some_and(|phones| {
                    phones.iter().any(|listed| {
                        listed["id"] == device.as_str()
                            && listed["path"] == "relayed"
                            && listed["relay"] == "relay.example.net"
                    })
                })
            })
        }),
    )
    .await;
    assert!(told.is_ok(), "Settings never heard of the path change");
    let row = live.row(&phone)?.context("a row")?;
    assert_eq!(row.last_path.as_deref(), Some("relayed"));
    app.shutdown();
    Ok(())
}

/// A start that finds a Full reset by an older build but cannot clear all
/// it left (here the notice is a folder, which a file's removal refuses)
/// keeps the key refused, as the record still names the other host; Reset
/// connection key then clears the key and its record, and the endpoint
/// starts on a new key.
#[tokio::test(flavor = "multi_thread")]
async fn reset_connection_key_clears_a_refused_key_left_by_an_older_reset() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    let left = [9u8; crate::iroh_key::KEY_BYTES];
    crate::private_file::write(&crate::iroh_key::path(root.path()), &left, "test key")?;
    crate::iroh_key::record_host(root.path(), "the-host-before-the-reset")?;
    fs_err::create_dir_all(root.path().join("phones-relays-notice").join("not-a-file"))?;
    let core = core(root.path())?;
    crate::config::patch(&core, json!({"connections": direct_only(0)})).await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Failed { .. }))
        .await
        .with_context(|| format!("the endpoint is {:?}", crate::phone_endpoint::state()))?;
    assert_eq!(
        crate::iroh_key::recorded_host(root.path())?.as_deref(),
        Some("the-host-before-the-reset"),
        "the record names the other host until the clean-up finishes"
    );

    crate::phones::backend(&core, "phone_reset", &json!({})).await?;
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. }))
        .await
        .with_context(|| format!("the endpoint is {:?}", crate::phone_endpoint::state()))?;
    let EndpointState::Ready { id, .. } = crate::phone_endpoint::state() else {
        bail!("the endpoint stopped");
    };
    assert_ne!(id, endpoint_of(&left), "a new connection key");
    assert_eq!(
        crate::iroh_key::recorded_host(root.path())?.as_deref(),
        Some(core.state.store.lock().host.as_str())
    );
    supervise.abort();
    Ok(())
}

/// `phones.toml` as a build from before Iroh reads it: exactly these three
/// fields, and no other.
#[derive(serde::Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct OlderPhones {
    enabled: bool,
    address: String,
    port: u16,
}

fn older_phones() -> Result<Option<OlderPhones>> {
    let path = crate::config::Phones::path(&crate::config::file());
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(toml::from_str(&fs_err::read_to_string(path)?)?))
}

/// A computer that never used `phones.toml`, on `connections`, started.
async fn fresh(connections: Value) -> Result<(tempfile::TempDir, Core, SupervisedTask)> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    start_fresh(root, core, connections).await
}

/// [`fresh`], keeping the `river-pilot-phones` status events the daemon emits.
async fn fresh_telling(
    connections: Value,
) -> Result<(tempfile::TempDir, Core, SupervisedTask, Arc<Statuses>)> {
    let root = tempfile::tempdir()?;
    let statuses = Arc::new(Statuses::default());
    let core = core_with(root.path(), statuses.clone())?;
    let (root, core, supervise) = start_fresh(root, core, connections).await?;
    Ok((root, core, supervise, statuses))
}

/// Starts `core`'s endpoint with `connections`, and waits until it is ready.
async fn start_fresh(
    root: tempfile::TempDir,
    core: Core,
    connections: Value,
) -> Result<(tempfile::TempDir, Core, SupervisedTask)> {
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::config::patch(&core, json!({"connections": connections})).await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. }))
        .await
        .with_context(|| format!("the endpoint is {:?}", crate::phone_endpoint::state()))?;
    Ok((root, core, supervise))
}

/// Pairs `phone` over Iroh with a code and Allow, dialling `at`.
async fn pair_with_allow(
    core: &Core,
    phone: &Arc<Phone>,
    at: Option<Vec<String>>,
) -> Result<(
    Arc<PhoneClient>,
    Arc<Session>,
    river_pilot_phone_client::Welcome,
)> {
    let offer = crate::phones::backend(core, "phone_pair", &json!({})).await?;
    let river_pilot_phone_client::PairingLink::V2 {
        mut daemon, code, ..
    } = river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("a link")?)?
    else {
        bail!("not a version 2 link");
    };
    if let Some(at) = at {
        daemon.addrs = at;
    }
    let app = app(phone)?;
    let dial = app.connect(
        daemon,
        Some(river_pilot_phone_client::PairingClaim {
            code,
            name: "Ada's iPhone".into(),
        }),
    );
    let DialEvent::AwaitingApproval { .. } = timeout(WAIT, dial.next()).await?? else {
        bail!("not asked to wait for Allow");
    };
    let state =
        crate::phones::backend(core, "phone_pair_state", &json!({"offer": offer["offer"]})).await?;
    crate::phones::backend(core, "phone_allow", &json!({"attempt": state["attempt"]})).await?;
    let DialEvent::Welcomed { session, welcome } = timeout(WAIT, dial.next()).await?? else {
        bail!("not welcomed");
    };
    Ok((app, session, welcome))
}

/// Whether anything takes a TCP connection on `port` on loopback.
async fn tcp_open(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
}

/// A computer listening on an address list the user chose, which never
/// served `wss://`: pairing a phone over Iroh provides for a rollback.
/// `phones.toml` names the chosen address and the endpoint's port, in the
/// three fields a build from before Iroh reads, the phone TLS key is made,
/// and the welcome tells the phone that address and the key's pin. This
/// build never listens there, also when Settings turns phones off and on,
/// which turns `phones.toml`'s switch with them. Then the rollback cell: a
/// build from before Iroh (this one, with no `connections.toml`, the move
/// held back) serves the phone over `wss://` at the fallback, with the same
/// key and row, and nobody pairs again.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_computer_provides_a_rollback_fallback_and_a_rollback_serves_it() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let port = free_port()?;
    let (root, core, supervise) = fresh(json!({
        "phones": true, "relays": "none", "lookup": "none",
        "listen": ["127.0.0.1"], "port": port,
    }))
    .await?;
    assert_eq!(
        older_phones()?,
        None,
        "nothing provided before a phone pairs"
    );
    let phone = Arc::new(Phone::new()?);
    let (app, session, welcome) = pair_with_allow(&core, &phone, None).await?;
    let identity = crate::phone_identity::Identity::load_or_create(root.path())?;
    assert_eq!(
        welcome.fallback,
        Some(river_pilot_phone_client::WssAddress {
            url: format!("wss://127.0.0.1:{port}/client"),
            pin: identity.pin().to_vec(),
        }),
        "the address chosen, and the pin of the key a rollback serves"
    );
    assert_eq!(welcome.wss, None, "nothing is served over wss:// now");
    assert_eq!(
        older_phones()?,
        Some(OlderPhones {
            enabled: true,
            address: "127.0.0.1".into(),
            port,
        })
    );
    assert_eq!(crate::phones::listening(), None, "never served here");
    assert!(!tcp_open(port).await, "nothing listens on the fallback");
    assert!(
        !crate::config::moved_marker_path(&crate::config::file()).exists(),
        "a phone paired over Iroh never marks the computer as one that served wss://"
    );
    // Phones off and on in Settings turns phones.toml's switch too, and this
    // build still never listens.
    crate::config::patch(&core, json!({"connections": {"phones": false}})).await?;
    assert_eq!(older_phones()?.map(|phones| phones.enabled), Some(false));
    crate::config::patch(&core, json!({"connections": {"phones": true}})).await?;
    assert_eq!(older_phones()?.map(|phones| phones.enabled), Some(true));
    assert_eq!(crate::phones::listening(), None, "never served here");
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. })).await?;
    assert!(!tcp_open(port).await, "nothing listens on the fallback");
    let row = crate::phones::phones(&core)?
        .into_iter()
        .find(|listed| listed.id == phone.id())
        .context("paired")?;
    session.shutdown();
    app.shutdown();

    // Rolled back: no connections.toml, so this daemon serves phones.toml
    // alone, as a build from before Iroh does; the move is held back.
    crate::phones::HOLD_MIGRATION.store(true, std::sync::atomic::Ordering::SeqCst);
    fs_err::remove_file(crate::config::connections_path(&crate::config::file()))?;
    crate::config::reload(&core);
    wait_until(|| {
        crate::phones::status(&core).is_ok_and(|status| status["listener"]["state"] == "listening")
    })
    .await?;
    let served = crate::phones::wss_identity().context("the wss:// listener")?;
    let fallback = welcome.fallback.context("a fallback")?;
    assert_eq!(
        served.pin().to_vec(),
        fallback.pin,
        "the key the fallback pins"
    );
    let mut socket = open_pinned(
        SocketAddr::from(([127, 0, 0, 1], port)),
        served.certificate(),
        "/client",
        None,
    )
    .await?;
    let nonce = challenge(&mut socket).await?;
    let pin: [u8; 32] = fallback.pin.as_slice().try_into()?;
    send(
        &mut socket,
        &serde_json::to_value(phone.hello(&nonce, Some(&pin), None)?)?,
    )
    .await?;
    let welcomed = next(&mut socket).await?;
    assert_eq!(welcomed["type"], "welcome", "{welcomed}");
    let after = crate::phones::phones(&core)?
        .into_iter()
        .find(|listed| listed.id == phone.id())
        .context("still paired")?;
    assert_eq!(
        after.paired_at, row.paired_at,
        "the same row: nobody paired again"
    );
    supervise.abort();
    Ok(())
}

/// A computer listening on every network provides nothing for a rollback:
/// no `phones.toml`, no phone TLS key, no fallback, no listener. A phone
/// first paired over Iroh there pairs again after a rollback.
#[tokio::test(flavor = "multi_thread")]
async fn a_computer_on_every_network_provides_nothing_for_a_rollback() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let port = free_port()?;
    let (root, core, supervise) = fresh(json!({
        "phones": true, "relays": "none", "lookup": "none",
        "listen": "all", "port": port, "portMapping": false,
    }))
    .await?;
    let phone = Arc::new(Phone::new()?);
    let (app, session, welcome) =
        pair_with_allow(&core, &phone, Some(vec![format!("127.0.0.1:{port}")])).await?;
    assert_eq!(welcome.fallback, None);
    assert_eq!(older_phones()?, None, "no phones.toml");
    assert!(
        !root.path().join("phone-tls-key.der").exists(),
        "no phone TLS key"
    );
    assert_eq!(crate::phones::listening(), None);
    assert!(!tcp_open(port).await);
    session.shutdown();
    app.shutdown();
    supervise.abort();
    Ok(())
}

/// A pairing's run provides the fallback before its phone's row is
/// written; a settings run in that moment, with no phone paired yet,
/// leaves it as it is rather than clearing it from under the welcome.
#[tokio::test(flavor = "multi_thread")]
async fn a_settings_run_before_the_pairings_row_keeps_its_fallback() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let port = free_port()?;
    let (_root, core, supervise) = fresh(json!({
        "phones": true, "relays": "none", "lookup": "none",
        "listen": ["127.0.0.1"], "port": port,
    }))
    .await?;
    crate::phones::provide_fallback(core.clone(), crate::phones::Provide::Pairing).await;
    let provided = crate::phone_endpoint::reach().fallback;
    assert!(provided.is_some(), "a pairing provides it");
    crate::phones::provide_fallback(core.clone(), crate::phones::Provide::Settings).await;
    assert_eq!(
        crate::phone_endpoint::reach().fallback,
        provided,
        "no phone paired yet: left as it is"
    );
    supervise.abort();
    Ok(())
}

/// A phone paired over `wss://` by a build from before Iroh while it ran
/// here after a rollback (its row has no transport key, as no pairing over
/// Iroh's lacks) reaches this build after the update: the start writes the
/// move's marker, so `wss://` is served again at `phones.toml`'s address,
/// and the phone is welcomed there and offered Iroh. A computer whose rows
/// all came from Iroh is never marked.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_paired_during_a_rollback_reaches_the_update() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    // Not a port another process's bind to port 0 can take before the
    // endpoint binds it.
    let port = free_port_below_ephemeral()?;
    let (root, core, supervise, statuses) = fresh_telling(json!({
        "phones": true, "relays": "none", "lookup": "none",
        "listen": ["127.0.0.1"], "port": port,
    }))
    .await?;
    let ada = Arc::new(Phone::new()?);
    let (app, session, _) = pair_with_allow(&core, &ada, None).await?;
    session.shutdown();
    app.shutdown();
    let marker = crate::config::moved_marker_path(&crate::config::file());
    assert!(
        !crate::phones::mark_a_rollbacks_pairing(&core, &crate::config::file())?,
        "only Iroh pairings: never marked"
    );
    assert!(!marker.exists());

    // A rollback: the older build serves phones.toml, and pairs Bob there,
    // writing a row of its own (no transport key).
    crate::phones::HOLD_MIGRATION.store(true, std::sync::atomic::Ordering::SeqCst);
    let connections_file = crate::config::connections_path(&crate::config::file());
    let kept = fs_err::read_to_string(&connections_file)?;
    fs_err::remove_file(&connections_file)?;
    // The endpoint's states as Settings hears them, from here: the
    // rollback takes it down, and the update starts it again, which is
    // when the offer a `wss://` welcome carries is there again.
    let mut told = statuses.0.subscribe();
    let since = told.borrow_and_update().len();
    crate::config::reload(&core);
    endpoint_told(&mut told, since, "off").await?;
    let bob = Phone::new()?;
    core.state.store.lock().pair_phone(&PairedPhone {
        id: bob.id(),
        name: "Bob's iPhone".into(),
        platform: Platform::Ios,
        public_key: URL_SAFE_NO_PAD.encode(bob.public_key()),
        paired_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        ..Default::default()
    })?;

    // Updated again.
    let since = told.borrow_and_update().len();
    fs_err::write(&connections_file, kept)?;
    crate::config::reload(&core);
    wait_until(|| marker.exists() && crate::phones::listening().is_some())
        .await
        .context("the update never served the rollback's phone")?;
    wait_until(|| {
        crate::phones::status(&core).is_ok_and(|status| status["listener"]["state"] == "listening")
    })
    .await?;
    // The update has settled once the latest status Settings heard shows
    // the endpoint ready and the listener listening: an endpoint that was
    // ready once may have started again since, without the offer meanwhile.
    told_now(&mut told, since, |status| {
        status["endpoint"]["state"] == "ready" && status["listener"]["state"] == "listening"
    })
    .await?;
    let served = crate::phones::wss_identity().context("the wss:// listener")?;
    let mut socket = open_pinned(
        SocketAddr::from(([127, 0, 0, 1], port)),
        served.certificate(),
        "/client",
        None,
    )
    .await?;
    let nonce = challenge(&mut socket).await?;
    send(
        &mut socket,
        &serde_json::to_value(bob.hello(&nonce, Some(served.pin()), None)?)?,
    )
    .await?;
    let welcome = next(&mut socket).await?;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    assert!(
        welcome["iroh"]["endpoint"].is_string(),
        "offered Iroh, so it moves: {welcome}"
    );
    let _ = root;
    supervise.abort();
    Ok(())
}

/// Waits until Settings has been told, since the `since`th status, that the
/// endpoint is in `state`.
async fn endpoint_told(
    told: &mut tokio::sync::watch::Receiver<Vec<Value>>,
    since: usize,
    state: &str,
) -> Result<()> {
    let heard = timeout(
        WAIT,
        told.wait_for(|statuses| {
            statuses.get(since..).is_some_and(|new| {
                new.iter()
                    .any(|status| status["endpoint"]["state"] == state)
            })
        }),
    )
    .await
    .map(|told| told.is_ok());
    match heard {
        Ok(true) => Ok(()),
        Ok(false) => bail!("the daemon is gone"),
        Err(_) => {
            let heard: Vec<Value> = told
                .borrow()
                .get(since..)
                .unwrap_or_default()
                .iter()
                .map(|status| status["endpoint"].clone())
                .collect();
            bail!(
                "Settings never heard the endpoint is {state}: it heard {heard:?}, and it is {:?}",
                crate::phone_endpoint::state()
            )
        }
    }
}

/// Waits until the latest status Settings has heard, since the `since`th,
/// is one that `settled` takes.
async fn told_now(
    told: &mut tokio::sync::watch::Receiver<Vec<Value>>,
    since: usize,
    settled: impl Fn(&Value) -> bool,
) -> Result<()> {
    let heard = timeout(
        WAIT,
        told.wait_for(|statuses| {
            statuses
                .get(since..)
                .and_then(<[Value]>::last)
                .is_some_and(&settled)
        }),
    )
    .await
    .map(|told| told.is_ok());
    match heard {
        Ok(true) => Ok(()),
        Ok(false) => bail!("the daemon is gone"),
        Err(_) => {
            let last = told
                .borrow()
                .get(since..)
                .and_then(<[Value]>::last)
                .map(|status| (status["endpoint"].clone(), status["listener"].clone()));
            bail!(
                "Settings never heard the update settle: its latest status was {last:?}, and the endpoint is {:?}",
                crate::phone_endpoint::state()
            )
        }
    }
}

/// Two pairings over Iroh that share a transport key, as a phone paired
/// again after its app's data was restored does: the newer takes the key,
/// and the older row keeps its pairing id. Neither is a phone paired during
/// a rollback, so the computer is never marked: it serves no `wss://`, and
/// `phonesMoved` stays false.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_whose_transport_key_another_took_never_marks_the_computer() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let port = free_port()?;
    let (root, core, supervise) = fresh(json!({
        "phones": true, "relays": "none", "lookup": "none",
        "listen": ["127.0.0.1"], "port": port,
    }))
    .await?;
    let (ada, bea) = (Phone::new()?, Phone::new()?);
    let row = |phone: &Phone, name: &str| PairedPhone {
        id: phone.id(),
        name: name.into(),
        platform: Platform::Ios,
        public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
        paired_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        transport_id: Some("one-transport-key".into()),
        pairing: Some(uuid::Uuid::new_v4().to_string()),
        ..Default::default()
    };
    core.state
        .store
        .lock()
        .pair_phone(&row(&ada, "Ada's iPhone"))?;
    core.state
        .store
        .lock()
        .pair_phone(&row(&bea, "Ada's iPhone, again"))?;
    let rows = core.state.store.lock().paired_phones()?;
    let ada_row = rows
        .iter()
        .find(|phone| phone.id == ada.id())
        .context("Ada's row")?;
    assert_eq!(ada_row.transport_id, None, "the newer pairing took the key");
    assert!(
        ada_row.pairing.is_some(),
        "and the older row kept its pairing"
    );

    assert!(
        !crate::phones::mark_a_rollbacks_pairing(&core, &crate::config::file())?,
        "a row whose key another took is no rollback's pairing"
    );
    // So nothing the marker would turn on: the settings, read again, say
    // phones never moved, and wss:// is not served.
    let marker = crate::config::moved_marker_path(&crate::config::file());
    assert!(!marker.exists(), "the computer was marked");
    crate::config::reload(&core);
    assert!(!core.state.config.lock().phones_moved, "phonesMoved");
    assert_eq!(crate::phones::listening(), None, "wss:// is served");
    let _ = root;
    supervise.abort();
    Ok(())
}

/// What the endpoint's state was each time the daemon logged that phones
/// may connect over Iroh while the returned guard is held: the line a script
/// or a test waits for before it asks for a pairing code.
fn announcements() -> (
    Arc<Announcements>,
    crate::test_process::GlobalSubscriberGuard,
) {
    let announcements = Arc::new(Announcements::default());
    let guard = crate::test_process::add_global_subscriber(announcements.clone());
    (announcements, guard)
}

#[derive(Default)]
struct Announcements {
    /// For each line, whether a pairing code could be made as it was
    /// logged: `phones::pair` makes one only while the endpoint is `Ready`.
    ready: parking_lot::Mutex<Vec<bool>>,
    told: tokio::sync::Notify,
}

/// Whether an event's message is the one looked for.
struct Message(bool);

impl tracing::field::Visit for Message {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" && format!("{value:?}") == "phones may connect over Iroh" {
            self.0 = true;
        }
    }
}

impl tracing::Subscriber for Announcements {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "river_pilot_core::phone_endpoint"
            && *metadata.level() <= tracing::Level::INFO
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut message = Message(false);
        event.record(&mut message);
        if message.0 {
            let ready = matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. });
            self.ready.lock().push(ready);
            self.told.notify_one();
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// The daemon says phones may connect over Iroh only once a pairing code
/// can be made, and once per endpoint: a script that asks for a code as
/// soon as the line appears is never refused.
#[tokio::test(flavor = "multi_thread")]
async fn phones_may_connect_over_iroh_is_logged_once_a_code_can_be_made() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let (announcements, _announcements_guard) = announcements();
    let told = announcements.told.notified();
    let _live = live().await?;
    timeout(WAIT, told)
        .await
        .context("the daemon never said phones may connect over Iroh")?;
    ensure!(
        *announcements.ready.lock() == [true],
        "the line as the endpoint's state was, each time: {:?}",
        announcements.ready.lock()
    );
    Ok(())
}

/// Settings hears the phones' status in the order it was read: a change
/// made while a read waits to be told is told after it, so the last status
/// Settings has is always the current one.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_status_settings_hears_is_the_current_one() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let statuses = Arc::new(Statuses::default());
    let core = core_with(root.path(), statuses.clone())?;
    let mut told = statuses.0.subscribe();
    let (reached, at_gate) = std::sync::mpsc::channel();
    let (resume, resumed) = std::sync::mpsc::channel();
    *crate::phones::STATUS_GATE.lock() = Some((reached, resumed));
    let started = crate::phones::TELLERS_STARTED.load(std::sync::atomic::Ordering::SeqCst);
    // A read of the status with no phone paired, held before it is told.
    crate::phones::changed(&core);
    tokio::task::spawn_blocking(move || at_gate.recv_timeout(WAIT))
        .await?
        .context("the status was never read")?;
    // Meanwhile a phone pairs.
    let ada = Phone::new()?;
    core.state.store.lock().pair_phone(&PairedPhone {
        id: ada.id(),
        name: "Ada's iPhone".into(),
        platform: Platform::Ios,
        public_key: URL_SAFE_NO_PAD.encode(ada.public_key()),
        paired_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        ..Default::default()
    })?;
    crate::phones::changed(&core);
    let paired = |status: &Value| {
        status["phones"]
            .as_array()
            .is_some_and(|phones| phones.iter().any(|phone| phone["id"] == ada.id()))
    };
    // Anything else that could tell Settings meanwhile tells it first, as
    // a scheduler may let it.
    if crate::phones::TELLERS_STARTED.load(std::sync::atomic::Ordering::SeqCst) > started + 1 {
        timeout(WAIT, told.wait_for(|told| told.iter().any(paired)))
            .await
            .context("the second teller never told Settings")??;
    }
    resume.send(())?;
    let settled = timeout(
        WAIT,
        told.wait_for(|told| told.len() >= 2 && told.last().is_some_and(paired)),
    )
    .await
    .map(|told| told.is_ok());
    ensure!(
        matches!(settled, Ok(true)),
        "Settings never heard the phone pair last: {:?}",
        told.borrow().iter().map(paired).collect::<Vec<_>>()
    );
    // And nothing older is told after it.
    let heard: Vec<bool> = told.borrow().iter().map(paired).collect();
    assert_eq!(
        heard,
        [false, true],
        "what Settings heard, in order (paired or not)"
    );
    Ok(())
}

/// A teller that ends badly (here its status read panics) leaves nothing
/// that keeps Settings from hearing the next change.
#[tokio::test(flavor = "multi_thread")]
async fn a_teller_that_fails_leaves_the_next_change_told() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let statuses = Arc::new(Statuses::default());
    let core = core_with(root.path(), statuses.clone())?;
    let key = Arc::as_ptr(&core.state) as usize;
    let mut told = statuses.0.subscribe();
    let (ended, teller_ended) = std::sync::mpsc::channel();
    *crate::phones::TELLER_ENDED.lock() = Some((key, ended));
    *crate::phones::FAIL_A_STATUS.lock() = Some(key);
    crate::phones::changed(&core);
    tokio::task::spawn_blocking(move || teller_ended.recv_timeout(WAIT))
        .await?
        .context("the failing teller never ended")?;
    assert!(told.borrow().is_empty(), "the failed read was told");
    crate::phones::changed(&core);
    timeout(WAIT, told.wait_for(|told| !told.is_empty()))
        .await
        .context("Settings never heard a change after a teller failed")??;
    Ok(())
}

/// A stop that ends a session mid-way leaves nothing of it: its line in the
/// registry goes, its connection is gone, and the endpoint's port can be
/// bound again the moment Settings hears the endpoint is off.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_a_stop_ends_leaves_no_line_and_frees_the_port() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let port = free_port_below_ephemeral()?;
    let (_root, core, supervise, statuses) = fresh_telling(json!({
        "phones": true, "relays": "none", "lookup": "none",
        "listen": ["127.0.0.1"], "port": port,
    }))
    .await?;
    // Its session waits after the welcome: the stop is what ends it.
    crate::phone_iroh::PARK_SESSIONS.store(true, std::sync::atomic::Ordering::SeqCst);
    let ada = Arc::new(Phone::new()?);
    let (_app, _session, _) = pair_with_allow(&core, &ada, None).await?;
    let listed = crate::phones::lines().connections();
    assert_eq!(listed.len(), 1, "Ada's connection is listed");
    let mut told = statuses.0.subscribe();
    let since = told.borrow_and_update().len();
    crate::config::patch(&core, json!({"connections": {"phones": false}})).await?;
    endpoint_told(&mut told, since, "off").await?;
    crate::phone_iroh::PARK_SESSIONS.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        crate::phones::lines().devices(),
        Vec::<String>::new(),
        "the stopped session's line is left"
    );
    assert!(
        listed
            .iter()
            .all(|connection| connection.upgrade().is_none()),
        "the stopped session's connection is still alive"
    );
    let free = std::net::UdpSocket::bind(("127.0.0.1", port));
    assert!(free.is_ok(), "port {port} is still taken: {free:?}");
    supervise.abort();
    Ok(())
}

/// A call waiting to start as phones turn off keeps nothing of its
/// connection: the endpoint's port is free once Settings hears it is off,
/// and phones on again bind it.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_waiting_across_a_stop_keeps_no_socket() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    use std::sync::atomic::Ordering::SeqCst;
    let live = live().await?;
    let port = match crate::phone_endpoint::state() {
        EndpointState::Ready { port, .. } => port,
        other => bail!("the endpoint is {other:?}"),
    };
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    let (reached, resume) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *crate::phone_endpoint::CALL_GATE.lock() = Some((reached.clone(), resume.clone()));
    let skipped = crate::phone_endpoint::CALLS_SKIPPED.load(SeqCst);
    session.send(live.call(1).to_string()).await?;
    timeout(WAIT, reached.notified()).await?;
    let mut told = live.statuses.0.subscribe();
    let since = told.borrow_and_update().len();
    crate::config::patch(&live.core, json!({"connections": {"phones": false}})).await?;
    endpoint_told(&mut told, since, "off").await?;
    let free = std::net::UdpSocket::bind(("127.0.0.1", port));
    assert!(free.is_ok(), "port {port} is still taken: {free:?}");
    drop(free);
    let since = told.borrow_and_update().len();
    crate::config::patch(&live.core, json!({"connections": {"phones": true}})).await?;
    endpoint_told(&mut told, since, "ready").await?;
    resume.notify_one();
    wait_until(|| crate::phone_endpoint::CALLS_SKIPPED.load(SeqCst) == skipped + 1).await?;
    *crate::phone_endpoint::CALL_GATE.lock() = None;
    ada_app.shutdown();
    Ok(())
}

/// A phone's new thread whose call is under way as phones turn off is still
/// made, with its first message: the call runs to its end, and its answer,
/// with no session left to take it, is dropped without an error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thread_a_phone_creates_across_a_stop_is_made_with_its_message() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    use std::sync::atomic::Ordering::SeqCst;
    let (model, _requests) = crate::stop_all_tests::hanging_model()?;
    let live = live().await?;
    {
        let mut config = live.core.state.config.lock();
        config.providers = vec![crate::provider::Provider::new(
            "test",
            crate::provider::Api::Responses,
            &model.url,
            river_pilot_harness::Credential::Token("test-key".into()),
        )];
        // A phone's thread starts in the default working folder.
        config.default_workspace = live._root.path().display().to_string();
    }
    let ada = Arc::new(Phone::new()?);
    live.register(&ada, "Ada's iPhone")?;
    let (_wss, welcome) = live.old(&ada).await?;
    let ada_app = app(&ada)?;
    let (session, _) = welcomed(&ada_app, offered(&welcome)?).await?;
    let listed = crate::phones::lines().connections();
    assert_eq!(listed.len(), 1, "Ada's connection is listed");
    let id = uuid::Uuid::new_v4().to_string();
    let request = uuid::Uuid::new_v4().to_string();
    let (reached, release) = crate::action::action_pause::install(&id, "phone_created");
    let (dropped, failed) = (
        crate::phone_endpoint::ANSWERS_DROPPED.load(SeqCst),
        crate::phone_endpoint::CALLS_FAILED.load(SeqCst),
    );
    let args = json!({"id": id, "request": request, "prompt": "Do the work"});
    let call = json!({
        "type": "call", "host": live.core.state.host, "id": 2,
        "call": "create_thread", "args": args,
    });
    session.send(call.to_string()).await?;
    timeout(WAIT, reached)
        .await
        .context("the thread to appear")??;
    let mut told = live.statuses.0.subscribe();
    let since = told.borrow_and_update().len();
    crate::config::patch(&live.core, json!({"connections": {"phones": false}})).await?;
    endpoint_told(&mut told, since, "off").await?;
    // The call is under way and holds nothing of the connection.
    assert!(
        listed
            .iter()
            .all(|connection| connection.upgrade().is_none()),
        "the call keeps its phone's connection"
    );
    let _ = release.send(());
    wait_until(|| crate::phone_endpoint::ANSWERS_DROPPED.load(SeqCst) == dropped + 1).await?;
    assert_eq!(
        crate::phone_endpoint::CALLS_FAILED.load(SeqCst),
        failed,
        "the call's answer was an error"
    );
    let args: crate::remote_control::NewThreadArgs = serde_json::from_value(args)?;
    let store = live.core.state.store.lock();
    assert!(store.find_thread(&id)?.is_some(), "the thread was not made");
    assert!(
        crate::remote_control::first_message_sent(&store, &args)?,
        "its first message is not there"
    );
    drop(store);
    live.core.state.agent.shutdown();
    ada_app.shutdown();
    Ok(())
}

/// A port a test chose stays reserved: asked again for a port from a range
/// holding only that one, nothing is free, though nothing is bound there.
#[test]
fn a_chosen_port_is_never_chosen_again() -> Result<()> {
    let port = free_port_below_ephemeral()?;
    assert!(
        free_port_in(port, 1).is_err(),
        "port {port} was chosen twice"
    );
    Ok(())
}

/// River Pilot whose settings did not load runs closed (`app::start_closed`), and
/// phones neither listen nor write: their supervisor never starts, so no
/// endpoint and no `wss://` listener, and settings published meanwhile
/// never reach the phones' settings (`configure`), so nothing they write at
/// a change appears. Here everything that would make them write is there:
/// a computer moved to Iroh with phones on, no move's marker, and a row a
/// pairing during a rollback writes.
#[tokio::test(flavor = "multi_thread")]
async fn river_pilot_running_closed_starts_no_phones_and_writes_nothing_for_them() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let statuses = Arc::new(Statuses::default());
    let core = core_with(root.path(), statuses)?;
    let key = Arc::as_ptr(&core.state) as usize;
    let file = crate::config::file();
    let on = direct_only(0);
    crate::config::patch_connections(&file, on.clone())?;
    let connections = fs_err::read(crate::config::connections_path(&file))?;
    let ada = Phone::new()?;
    core.state.store.lock().pair_phone(&PairedPhone {
        id: ada.id(),
        name: "Ada's iPhone".into(),
        platform: Platform::Ios,
        public_key: URL_SAFE_NO_PAD.encode(ada.public_key()),
        paired_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        ..Default::default()
    })?;
    // Its settings do not load.
    let elsewhere = tempfile::tempdir()?;
    let unread = elsewhere.path().join("config.toml");
    fs_err::write(&unread, "defaultModel = [")?;
    let error = match crate::config::load(&unread) {
        Ok(_) => bail!("the broken settings loaded"),
        Err(error) => error,
    };
    crate::config::degrade(&core, &unread, &error);
    crate::app::start_closed(&core);
    // A change published while closed, with phones on over Iroh.
    let config = crate::config::Config {
        connections: Some(serde_json::from_value(on)?),
        ..Default::default()
    };
    crate::config::apply_for_test(&core, config)?;
    assert!(
        !crate::remote_control::PHONES_STARTED.lock().contains(&key),
        "the phones' supervisor started"
    );
    assert!(
        !crate::phones::CONFIGURED.lock().contains(&key),
        "the phones' settings were applied"
    );
    assert!(
        matches!(crate::phone_endpoint::state(), EndpointState::Off),
        "the endpoint is {:?}",
        crate::phone_endpoint::state()
    );
    assert_eq!(crate::phones::status(&core)?["listener"]["state"], "off");
    assert!(
        !crate::config::moved_marker_path(&file).exists(),
        "the move's marker was written"
    );
    assert!(
        !crate::config::Phones::path(&file).exists(),
        "phones.toml was written"
    );
    assert!(
        !root.path().join("phone-tls-key.der").exists(),
        "the TLS key was written"
    );
    assert_eq!(
        fs_err::read(crate::config::connections_path(&file))?,
        connections,
        "connections.toml changed"
    );
    // What a closed start runs on leaves phones off.
    let closed = crate::config::Config::closed();
    assert!(!closed.phones.enabled);
    assert!(
        closed
            .connections
            .as_ref()
            .is_none_or(|connections| !connections.phones)
    );
    assert!(!closed.phones_moved);
    Ok(())
}

/// While River Pilot runs closed a phones move and a connection-key reset are
/// refused, as a save of a setting shown closed is, and write nothing: the
/// move's files stay as they were (none here, with a move waiting) and the
/// key and its host record stay byte for byte. Dismissing the notice still
/// goes through.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_and_a_key_reset_are_refused_while_river_pilot_runs_closed() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let file = crate::config::file();
    crate::config::patch(
        &core,
        json!({"phones": {"enabled": true, "address": "127.0.0.1", "port": free_port()?}}),
    )
    .await?;
    crate::iroh_key::load_or_create(root.path(), &core.state.host)?;
    let key = fs_err::read(crate::iroh_key::path(root.path()))?;
    let host = fs_err::read(root.path().join(crate::iroh_key::HOST_FILE))?;
    let elsewhere = tempfile::tempdir()?;
    let unread = elsewhere.path().join("config.toml");
    fs_err::write(&unread, "defaultModel = [")?;
    let error = match crate::config::load(&unread) {
        Ok(_) => bail!("the broken settings loaded"),
        Err(error) => error,
    };
    crate::config::degrade(&core, &unread, &error);
    for (method, params) in [
        ("phone_migrate", json!({"listen": "all"})),
        ("phone_reset", json!({})),
    ] {
        let refused = match crate::phones::backend(&core, method, &params).await {
            Ok(answer) => bail!("{method} ran while closed: {answer}"),
            Err(error) => error,
        };
        assert_eq!(
            format!("{refused:#}"),
            crate::config::CLOSED_REFUSAL,
            "{method}"
        );
    }
    assert!(
        !crate::config::connections_path(&file).exists(),
        "connections.toml was written"
    );
    assert!(
        !crate::config::moved_marker_path(&file).exists(),
        "the move's marker was written"
    );
    assert!(
        !root.path().join(crate::phones::NOTICE_FILE).exists(),
        "the move's notice was written"
    );
    assert_eq!(
        fs_err::read(crate::iroh_key::path(root.path()))?,
        key,
        "the key"
    );
    assert_eq!(
        fs_err::read(root.path().join(crate::iroh_key::HOST_FILE))?,
        host,
        "the key's host record"
    );
    crate::phones::backend(&core, "phone_notice_dismiss", &json!({})).await?;
    Ok(())
}

/// A `phone_reset` arriving mid-`start()` (after the supervisor read the old
/// key from disk, before `Endpoint::bind` returned) waits until the in-flight
/// start shuts down, never serves the old key, and brings the endpoint up on
/// the new key. An earlier halt's `resume()` also never unmasks a later halt.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_reset_during_endpoint_start_never_serves_the_old_key() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let port = free_port_below_ephemeral()?;
    // Create the initial key on disk before the supervisor starts.
    let old_key = crate::iroh_key::load_or_create(root.path(), &core.state.host)?;
    let old_id = river_pilot_net::SecretKey::from_bytes(old_key.bytes())
        .public()
        .to_string();
    drop(old_key);

    // Pause `start()` right after reading the old key from disk.
    let reached = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Notify::new());
    *crate::phone_endpoint::START_GATE.lock() = Some((reached.clone(), go.clone()));

    let supervise = spawn_supervised(crate::phone_endpoint::supervise(core.clone()));
    crate::config::patch(
        &core,
        json!({
            "connections": {
                "phones": true,
                "relays": "none",
                "lookup": "none",
                "listen": ["127.0.0.1"],
                "port": port,
            }
        }),
    )
    .await?;
    timeout(WAIT, reached.notified())
        .await
        .context("start() never reached START_GATE")?;

    // Fire phone_reset while start() is paused with the old key.
    let reset_core = core.clone();
    let mut reset = tokio::spawn(async move {
        crate::phones::backend(&reset_core, "phone_reset", &json!({})).await
    });
    // `halt()` must wait while `start()` is in flight, rather than returning
    // immediately and letting the old key be served.
    assert!(
        timeout(Duration::from_millis(150), &mut reset)
            .await
            .is_err(),
        "phone_reset returned while start() was still in flight"
    );

    // Release start(): the old endpoint shuts down immediately, reset swaps
    // the key on disk, and the supervisor starts cleanly on the new key.
    go.notify_one();
    timeout(WAIT, reset)
        .await
        .context("phone_reset did not finish")???;

    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. })).await?;
    let new_key = crate::iroh_key::load_or_create(root.path(), &core.state.host)?;
    let new_id = river_pilot_net::SecretKey::from_bytes(new_key.bytes())
        .public()
        .to_string();
    drop(new_key);
    assert_ne!(new_id, old_id, "reset must rotate the key on disk");
    match crate::phone_endpoint::state() {
        EndpointState::Ready { id, .. } => {
            assert_eq!(
                id, new_id,
                "supervisor served the deleted old key ({old_id}) instead of the new key ({new_id})"
            );
        }
        other => bail!("expected Ready after reset, got {other:?}"),
    }

    // Halt generation guard: resuming an earlier token must never unmask a
    // newer halt (such as daemon shutdown arriving during a reset).
    let earlier = crate::phone_endpoint::halt(river_pilot_net::Close::restarting(), None).await;
    let later = crate::phone_endpoint::halt(river_pilot_net::Close::restarting(), None).await;
    crate::phone_endpoint::resume(earlier);
    // Still halted by `later`, so endpoint stays Off rather than restarting.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        matches!(crate::phone_endpoint::state(), EndpointState::Off),
        "resuming an earlier halt token unmasked a later halt: {:?}",
        crate::phone_endpoint::state()
    );
    crate::phone_endpoint::resume(later);
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. })).await?;

    crate::phone_endpoint::want(&core, None);
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Off)).await?;
    supervise.abort();
    Ok(())
}

/// A duplicate-key relay alert persists a marker across restarts, pushes a
/// live `river-pilot-phones` update to open Settings windows, raises a Needs-you
/// card, is ignored while River Pilot runs closed, and clears only on `phone_reset`.
#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_key_alert_persists_notifies_live_and_clears_only_on_reset() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    river_pilot_net::log_filter::clear_duplicate_key();
    let root = tempfile::tempdir()?;
    let statuses = Arc::new(Statuses::default());
    let core = core_with(root.path(), statuses.clone())?;
    let key = Arc::as_ptr(&core.state) as usize;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    // Wait until phones::supervise has run watch_duplicate_key and configure.
    wait_until(|| crate::phones::CONFIGURED.lock().contains(&key)).await?;
    let marker = crate::phones::duplicate_key_path(&core);
    assert!(!marker.exists());

    // Simulate RelayHealth firing on a duplicate-key relay report.
    river_pilot_net::log_filter::note_duplicate_key();
    wait_until(|| marker.exists()).await?;
    wait_until(|| {
        statuses
            .0
            .borrow()
            .last()
            .is_some_and(|status| status["duplicateKey"] == true)
    })
    .await?;
    assert!(
        core.state
            .notices
            .lock()
            .iter()
            .any(|notice| notice.title == crate::phones::DUPLICATE_KEY_TITLE),
        "Needs-you card must be raised on duplicate key"
    );
    supervise.abort();

    // Simulate a daemon restart: clear in-memory latch and notices, then
    // restart phones::supervise on the same data directory.
    river_pilot_net::log_filter::clear_duplicate_key();
    crate::errors::withdraw(&core, crate::phones::DUPLICATE_KEY_TITLE);
    assert!(!river_pilot_net::log_filter::duplicate_key());
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(river_pilot_net::log_filter::duplicate_key).await?;
    wait_until(|| {
        core.state
            .notices
            .lock()
            .iter()
            .any(|notice| notice.title == crate::phones::DUPLICATE_KEY_TITLE)
    })
    .await?;
    assert_eq!(crate::phones::status(&core)?["duplicateKey"], true);

    // While River Pilot runs closed, duplicateKey is ignored in status.
    core.state
        .settings_closed
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(crate::phones::status(&core)?["duplicateKey"], false);
    core.state
        .settings_closed
        .store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(crate::phones::status(&core)?["duplicateKey"], true);

    // Explicit phone_reset clears the marker, in-memory latch, Needs-you card,
    // and pushes duplicateKey = false live to open Settings windows.
    crate::phones::backend(&core, "phone_reset", &json!({})).await?;
    assert!(
        !marker.exists(),
        "phone_reset must remove the duplicate-key marker"
    );
    assert!(!river_pilot_net::log_filter::duplicate_key());
    assert_eq!(crate::phones::status(&core)?["duplicateKey"], false);
    assert!(
        !core
            .state
            .notices
            .lock()
            .iter()
            .any(|notice| notice.title == crate::phones::DUPLICATE_KEY_TITLE),
        "phone_reset must withdraw the duplicate-key Needs-you card"
    );
    wait_until(|| {
        statuses
            .0
            .borrow()
            .last()
            .is_some_and(|status| status["duplicateKey"] == false)
    })
    .await?;

    supervise.abort();
    Ok(())
}

/// A headless daemon logs a clear startup notice line while the relay
/// migration notice file is present and undismissed.
#[tokio::test(flavor = "multi_thread")]
async fn startup_logs_the_migration_notice_while_undismissed() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    struct Capture(Arc<parking_lot::Mutex<Vec<String>>>);
    struct Msg(String);
    impl tracing::field::Visit for Msg {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "message" {
                self.0.push_str(value);
            }
        }
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0.push_str(&format!("{value:?}"));
            }
        }
    }
    impl tracing::Subscriber for Capture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut msg = Msg(String::new());
            event.record(&mut msg);
            self.0.lock().push(msg.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    crate::private_file::write(
        &root.path().join(crate::phones::NOTICE_FILE),
        b"relays\n",
        "notice",
    )?;
    let lines = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let subscriber = Capture(lines.clone());
    let key = Arc::as_ptr(&core.state) as usize;
    let supervise = {
        let core = core.clone();
        let dispatch = tracing::Dispatch::new(subscriber);
        spawn_supervised(tracing::instrument::WithSubscriber::with_subscriber(
            crate::phones::supervise(core),
            dispatch,
        ))
    };
    wait_until(|| crate::phones::CONFIGURED.lock().contains(&key)).await?;
    let logged = lines.lock().clone();
    assert!(
        logged
            .iter()
            .any(|line| line.contains("--relays none") && line.contains("dismiss-notice")),
        "expected startup migration notice log, got: {logged:?}"
    );
    supervise.abort();
    Ok(())
}

/// `phone_reset` clears any cached `wss://` rollback fallback pin before
/// replacing the TLS key so no newly welcomed phone receives the old pin.
#[tokio::test(flavor = "multi_thread")]
async fn phone_reset_clears_cached_wss_fallback() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    crate::phone_endpoint::set_fallback(Some(river_pilot_relay_protocol::phone::WssDetails {
        url: "wss://stale.example:8722/client".into(),
        pin: "stale-pin".into(),
    }));
    assert!(crate::phone_endpoint::reach().fallback.is_some());
    crate::phones::backend(&core, "phone_reset", &json!({})).await?;
    assert!(
        crate::phone_endpoint::reach().fallback.is_none(),
        "phone_reset must clear cached fallback wss:// pin"
    );
    Ok(())
}

/// A `SAME_ID` duplicate-key alert firing immediately before `phone_reset`
/// cannot resurrect the marker file, flip `duplicateKey` back to `true`, or
/// re-raise the Needs-you card after reset; `reset` clears the latch before
/// resuming the endpoint; and the Needs-you card directs the user to
/// Settings → Phones without naming a nonexistent CLI subcommand.
#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_key_event_racing_phone_reset_never_resurrects_the_alert() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    river_pilot_net::log_filter::clear_duplicate_key();
    let root = tempfile::tempdir()?;
    let statuses = Arc::new(Statuses::default());
    let core = core_with(root.path(), statuses.clone())?;
    let key = Arc::as_ptr(&core.state) as usize;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| crate::phones::CONFIGURED.lock().contains(&key)).await?;
    let marker = crate::phones::duplicate_key_path(&core);

    // First verify the Needs-you card text names Settings → Phones and never
    // references a nonexistent `river-pilot-daemon phones reset` command.
    river_pilot_net::log_filter::note_duplicate_key();
    wait_until(|| {
        core.state
            .notices
            .lock()
            .iter()
            .any(|notice| notice.title == crate::phones::DUPLICATE_KEY_TITLE)
    })
    .await?;
    {
        let notices = core.state.notices.lock();
        let card = notices
            .iter()
            .find(|notice| notice.title == crate::phones::DUPLICATE_KEY_TITLE)
            .context("duplicate-key Needs-you card")?;
        assert!(
            card.text.contains("Settings → Phones."),
            "card text: {}",
            card.text
        );
        assert!(
            !card.text.contains("phones reset"),
            "card must not reference nonexistent CLI subcommand: {}",
            card.text
        );
    }

    // Pause `watch_duplicate_key` right after receiving a queued `Notify`
    // permit from a `SAME_ID` event firing immediately before `phone_reset`.
    let reached = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Notify::new());
    *crate::phones::DUPLICATE_KEY_GATE.lock() = Some((reached.clone(), go.clone()));
    river_pilot_net::log_filter::note_duplicate_key();
    timeout(WAIT, reached.notified())
        .await
        .context("watch_duplicate_key never reached gate")?;

    // Run `phone_reset` to completion while the queued notify is paused.
    crate::phones::backend(&core, "phone_reset", &json!({})).await?;
    assert!(
        !crate::phone_endpoint::DUPLICATE_KEY_AT_RESUME.load(std::sync::atomic::Ordering::SeqCst),
        "phone_reset must clear duplicate_key before resuming the endpoint"
    );

    // Let `watch_duplicate_key` finish processing the stale permit.
    let done = crate::phones::DUPLICATE_KEY_DONE.notified();
    tokio::pin!(done);
    go.notify_one();
    timeout(WAIT, done)
        .await
        .context("watch_duplicate_key never finished after release")?;

    // The stale pre-reset event must not resurrect the marker, flag, or card.
    assert!(
        !marker.exists(),
        "stale duplicate-key event resurrected phones-duplicate-key after reset"
    );
    assert!(!river_pilot_net::log_filter::duplicate_key());
    assert_eq!(
        crate::phones::status(&core)?["duplicateKey"],
        false,
        "stale duplicate-key event flipped status[\"duplicateKey\"] back to true"
    );
    assert!(
        !core
            .state
            .notices
            .lock()
            .iter()
            .any(|notice| notice.title == crate::phones::DUPLICATE_KEY_TITLE),
        "stale duplicate-key event re-raised the Needs-you card after reset"
    );

    supervise.abort();
    Ok(())
}

/// Removes `core_key` from `SHUT_GATE` if the test returns or panics early.
struct ShutGateGuard(usize);

impl Drop for ShutGateGuard {
    fn drop(&mut self) {
        crate::phone_endpoint::SHUT_GATE.lock().remove(&self.0);
    }
}

/// While an endpoint is shutting down (for `phone_reset` / halt or a settings
/// reconfigure), `phone_endpoint::state()` immediately leaves `Ready`,
/// `offer()` and `reach()` hints are cleared, `phones::pair` refuses cleanly,
/// and `wantedRevision` leads `endpointRevision` until the new endpoint is
/// bound and serving.
#[tokio::test(flavor = "multi_thread")]
async fn a_reconfiguring_endpoint_is_not_ready_and_refuses_pairing_while_shutting_down()
-> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let live = live().await?;
    let core_key = Arc::as_ptr(&live.core.state) as usize;
    let _gate_guard = ShutGateGuard(core_key);
    let first_id = live.endpoint_id()?;

    // Part A: `phone_reset` (halt) paused right before `endpoint.shut(close)`.
    // `want()` does not run on halt, so this specifically exercises Site 1 in
    // `supervise` clearing `Ready` / `offer` / `reach` before `shut()`.
    let reached = Arc::new(tokio::sync::Notify::new());
    let go = Arc::new(tokio::sync::Notify::new());
    crate::phone_endpoint::SHUT_GATE
        .lock()
        .insert(core_key, (reached.clone(), go.clone()));
    let reset_core = live.core.clone();
    let reset_task = tokio::spawn(async move {
        crate::phones::backend(&reset_core, "phone_reset", &json!({})).await
    });
    timeout(WAIT, reached.notified())
        .await
        .context("supervise never reached SHUT_GATE on halt")?;

    assert!(
        !matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. }),
        "endpoint stayed Ready while shutting down on halt: {:?}",
        crate::phone_endpoint::state()
    );
    assert!(
        crate::phone_endpoint::offer().is_none(),
        "stale wss:// offer survived into endpoint.shut()"
    );
    let reach_during_halt = crate::phone_endpoint::reach();
    assert!(
        reach_during_halt.relays.is_empty()
            && reach_during_halt.addrs.is_empty()
            && reach_during_halt.lookup == "none",
        "stale reach hints survived into endpoint.shut(): {reach_during_halt:?}"
    );
    assert!(
        crate::phones::backend(&live.core, "phone_pair", &json!({}))
            .await
            .is_err(),
        "phones::pair must refuse while endpoint.shut() is in flight"
    );

    go.notify_one();
    reset_task.await??;
    wait_until(|| {
        matches!(crate::phone_endpoint::state(), EndpointState::Ready { id: ref now, .. } if *now != first_id)
    })
    .await?;

    // Part B: Reconfigure from explicit loopback relay/lookup hints to
    // `relays = "none"`, `lookup = "none"`, `port = 0`. Immediately after
    // `config::patch` returns (and again while held at `SHUT_GATE`), state is
    // not `Ready`, `wantedRevision > endpointRevision`, and `phone_pair`
    // refuses cleanly; once settled, `phone_pair` emits only the new loopback
    // address with zero stale relay/lookup hints.
    let mut with_hints = direct_only(0);
    with_hints["relays"] = json!(["https://127.0.0.1:9/"]);
    with_hints["lookup"] = json!("https://127.0.0.1:9/");
    crate::config::patch(&live.core, json!({"connections": with_hints})).await?;
    wait_until(|| {
        let st = crate::phones::status(&live.core).ok();
        st.is_some_and(|st| {
            st["endpoint"]["state"] == "ready"
                && st["endpointRevision"] == st["wantedRevision"]
                && st["connections"]["relays"] == json!(["https://127.0.0.1:9/"])
        })
    })
    .await?;

    let reached2 = Arc::new(tokio::sync::Notify::new());
    let go2 = Arc::new(tokio::sync::Notify::new());
    crate::phone_endpoint::SHUT_GATE
        .lock()
        .insert(core_key, (reached2.clone(), go2.clone()));

    crate::config::patch(&live.core, json!({"connections": direct_only(0)})).await?;

    let status_mid = crate::phones::status(&live.core)?;
    assert_ne!(
        status_mid["endpointRevision"], status_mid["wantedRevision"],
        "wantedRevision must lead endpointRevision until restart settles: {status_mid}"
    );
    assert!(
        !matches!(crate::phone_endpoint::state(), EndpointState::Ready { .. }),
        "endpoint stayed Ready immediately after reconfigure patch: {:?}",
        crate::phone_endpoint::state()
    );
    assert!(
        crate::phones::backend(&live.core, "phone_pair", &json!({}))
            .await
            .is_err(),
        "phones::pair must refuse while reconfigure is pending"
    );

    timeout(WAIT, reached2.notified())
        .await
        .context("supervise never reached SHUT_GATE on reconfigure")?;
    let reach_during_reconfig = crate::phone_endpoint::reach();
    assert!(
        reach_during_reconfig.relays.is_empty()
            && reach_during_reconfig.addrs.is_empty()
            && reach_during_reconfig.lookup == "none",
        "stale reach hints survived into reconfigure shut(): {reach_during_reconfig:?}"
    );
    assert!(
        crate::phones::backend(&live.core, "phone_pair", &json!({}))
            .await
            .is_err(),
        "phones::pair must refuse while reconfigure shut() is in flight"
    );

    go2.notify_one();
    wait_until(|| {
        let st = crate::phones::status(&live.core).ok();
        st.is_some_and(|st| {
            st["endpoint"]["state"] == "ready"
                && st["endpointRevision"] == st["wantedRevision"]
                && st["connections"]["relays"] == "none"
        })
    })
    .await?;

    let offer = crate::phones::backend(&live.core, "phone_pair", &json!({})).await?;
    let link = offer["link"].as_str().context("offer link")?;
    assert!(
        !link.contains("relay=") && !link.contains("lookup="),
        "reconfigured pairing link leaked stale relay/lookup hints: {link}"
    );
    assert!(
        link.contains("addr=127.0.0.1%3A"),
        "reconfigured pairing link missing loopback addr: {link}"
    );

    Ok(())
}

#[test]
fn retryable_bind_error_only_matches_addr_in_use_and_addr_not_available() {
    let addr_in_use = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        "address in use",
    ))
    .context("binding the Iroh endpoint");
    let addr_not_avail = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::AddrNotAvailable,
        "cannot assign requested address",
    ))
    .context("binding the Iroh endpoint");
    let permission_denied = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "permission denied",
    ))
    .context("binding the Iroh endpoint");
    let invalid_input = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "invalid argument",
    ));
    let generic = anyhow::anyhow!("corrupt key file");

    assert!(crate::phone_endpoint::retryable_bind_error(&addr_in_use));
    assert!(crate::phone_endpoint::retryable_bind_error(&addr_not_avail));
    assert!(!crate::phone_endpoint::retryable_bind_error(
        &permission_denied
    ));
    assert!(!crate::phone_endpoint::retryable_bind_error(&invalid_input));
    assert!(!crate::phone_endpoint::retryable_bind_error(&generic));
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_retries_when_saved_udp_port_is_taken_and_recovers_on_release() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    // Hold a free UDP port BEFORE the supervisor ever starts, modelling a fast
    // daemon restart/update handover where the previous process still holds the port.
    let taken = std::net::UdpSocket::bind(("127.0.0.1", 0))?;
    let port = taken.local_addr()?.port();
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    crate::config::patch(
        &core,
        json!({"connections": {"phones": true, "relays": "none", "listen": ["127.0.0.1"], "port": port}}),
    )
    .await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| {
        matches!(
            crate::phone_endpoint::state(),
            EndpointState::Failed {
                port_in_use: true,
                ..
            }
        )
    })
    .await?;

    // Release the port without touching settings: startup backoff must recover automatically.
    drop(taken);
    wait_until(|| {
        matches!(
            crate::phone_endpoint::state(),
            EndpointState::Ready { port: bound, .. } if bound == port
        )
    })
    .await?;
    supervise.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_retries_when_listen_address_is_unavailable_and_logs_warning_once() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::phone_endpoint::START_FAILURE_WARNINGS.store(0, std::sync::atomic::Ordering::SeqCst);

    // 192.0.2.1 (RFC 5737 TEST-NET-1) is not assigned to any interface, yielding AddrNotAvailable.
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    crate::config::patch(
        &core,
        json!({"connections": {"phones": true, "relays": "none", "listen": ["192.0.2.1"], "port": 0}}),
    )
    .await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Failed { .. })).await?;

    // Intercept the next two retry attempts via START_GATE to prove the timer fires
    // automatically on AddrNotAvailable while logging the warning only once.
    for attempt in 0..2 {
        let reached = Arc::new(tokio::sync::Notify::new());
        let go = Arc::new(tokio::sync::Notify::new());
        *crate::phone_endpoint::START_GATE.lock() = Some((reached.clone(), go.clone()));
        timeout(WAIT, reached.notified())
            .await
            .with_context(|| format!("retry attempt {attempt} never fired on AddrNotAvailable"))?;
        assert!(
            matches!(crate::phone_endpoint::state(), EndpointState::Failed { .. }),
            "retrying the same bind failure must not thrash EndpointState back to Starting"
        );
        go.notify_one();
    }
    // Wait briefly so the 3rd attempt finishes its warn check.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        crate::phone_endpoint::START_FAILURE_WARNINGS.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "consecutive identical startup bind failures must log once, not on every retry"
    );
    supervise.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_does_not_retry_non_retryable_failure() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::phone_endpoint::START_ATTEMPTS.store(0, std::sync::atomic::Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    let left = [9u8; crate::iroh_key::KEY_BYTES];
    crate::private_file::write(&crate::iroh_key::path(root.path()), &left, "test key")?;
    crate::iroh_key::record_host(root.path(), "the-host-before-the-reset")?;
    fs_err::create_dir_all(root.path().join("phones-relays-notice").join("not-a-file"))?;
    let core = core(root.path())?;
    crate::config::patch(&core, json!({"connections": direct_only(0)})).await?;
    let supervise = spawn_supervised(crate::phones::supervise(core.clone()));
    wait_until(|| matches!(crate::phone_endpoint::state(), EndpointState::Failed { .. })).await?;

    // Non-retryable failures must stay Failed without firing the 250ms backoff timer.
    assert_eq!(
        crate::phone_endpoint::START_ATTEMPTS.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        crate::phone_endpoint::START_ATTEMPTS.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a non-retryable startup failure must fail straight away without retrying"
    );
    supervise.abort();
    Ok(())
}
