//! `river_pilot_phone_client` for Swift and Kotlin, through UniFFI.
//!
//! - **One runtime for the process:** every task runs on it, so a dial, a
//!   session or a race goes on whether or not anyone awaits it. The awaits
//!   handed to the apps only wait on channels those tasks feed: dropping
//!   one, as a Kotlin cancel does, loses nothing another call needs.
//! - **Writes always finish:** `send` and `ping` run as tasks of their own,
//!   so a dropped await never leaves half a frame on the stream.
//! - **Every object ends at once:** `cancel()` and `shutdown()` never
//!   block, and dropping the last reference does the same.

use std::{
    fmt,
    sync::{Arc, LazyLock},
};

use river_pilot_phone_client as client;

/// The process's one runtime, with tokio's defaults.
static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("river-pilot-phone")
        .build()
        .expect("the phone runtime starts")
});

/// Why a phone's call ended without its result. No reason holds a secret.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Error)]
pub enum PhoneError {
    /// The computer closed the connection with `code`; for 4001, 4002 and
    /// 4005, `reason` is the protocol's reason token.
    Closed {
        code: u16,
        reason: String,
    },
    Unreachable {
        reason: String,
    },
    Cancelled,
    Protocol {
        reason: String,
    },
    Signer {
        reason: String,
    },
    InvalidInput {
        reason: String,
    },
}

impl fmt::Display for PhoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&client::PhoneError::from(self.clone()), f)
    }
}

impl std::error::Error for PhoneError {}

impl From<client::PhoneError> for PhoneError {
    fn from(error: client::PhoneError) -> Self {
        match error {
            client::PhoneError::Closed { code, reason } => Self::Closed { code, reason },
            client::PhoneError::Unreachable { reason } => Self::Unreachable { reason },
            client::PhoneError::Cancelled => Self::Cancelled,
            client::PhoneError::Protocol { reason } => Self::Protocol { reason },
            client::PhoneError::Signer { reason } => Self::Signer { reason },
            client::PhoneError::InvalidInput { reason } => Self::InvalidInput { reason },
        }
    }
}

impl From<PhoneError> for client::PhoneError {
    fn from(error: PhoneError) -> Self {
        match error {
            PhoneError::Closed { code, reason } => Self::Closed { code, reason },
            PhoneError::Unreachable { reason } => Self::Unreachable { reason },
            PhoneError::Cancelled => Self::Cancelled,
            PhoneError::Protocol { reason } => Self::Protocol { reason },
            PhoneError::Signer { reason } => Self::Signer { reason },
            PhoneError::InvalidInput { reason } => Self::InvalidInput { reason },
        }
    }
}

/// Why the device key could not answer; the reason holds no secret.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Error)]
pub enum SignerError {
    KeyUnavailable { reason: String },
    Failed { reason: String },
}

impl fmt::Display for SignerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyUnavailable { reason } => write!(f, "key unavailable: {reason}"),
            Self::Failed { reason } => write!(f, "signing failed: {reason}"),
        }
    }
}

impl std::error::Error for SignerError {}

impl From<uniffi::UnexpectedUniFFICallbackError> for SignerError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed {
            reason: error.reason,
        }
    }
}

/// The phone's P-256 device key, in the Secure Enclave or the Keystore.
/// Called on a background thread, once per hello, never under a lock and
/// never after the dial was cancelled.
#[uniffi::export(with_foreign)]
pub trait DeviceSigner: Send + Sync {
    /// The uncompressed P-256 point, 65 bytes (X9.63).
    fn public_key(&self) -> Result<Vec<u8>, SignerError>;
    /// A DER ECDSA P-256 / SHA-256 signature over `message`.
    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, SignerError>;
}

struct Signing(Arc<dyn DeviceSigner>);

impl client::Signer for Signing {
    fn public_key(&self) -> Result<Vec<u8>, client::SignerError> {
        self.0.public_key().map_err(signer_error)
    }

    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, client::SignerError> {
        self.0.sign(message).map_err(signer_error)
    }
}

fn signer_error(error: SignerError) -> client::SignerError {
    match error {
        SignerError::KeyUnavailable { reason } => client::SignerError::KeyUnavailable { reason },
        SignerError::Failed { reason } => client::SignerError::Failed { reason },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Platform {
    Ios,
    Android,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DeviceInfo {
    pub platform: Platform,
    pub model: String,
    pub os: String,
    pub app_version: String,
}

impl From<DeviceInfo> for client::DeviceInfo {
    fn from(device: DeviceInfo) -> Self {
        Self {
            platform: match device.platform {
                Platform::Ios => river_pilot_relay_protocol::direct::Platform::Ios,
                Platform::Android => river_pilot_relay_protocol::direct::Platform::Android,
            },
            model: device.model,
            os: device.os,
            app_version: device.app_version,
        }
    }
}

/// A first pairing's claim. Its `Debug` leaves the code out.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairingClaim {
    pub code: String,
    pub name: String,
}

impl fmt::Debug for PairingClaim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingClaim")
            .field("code", &"<redacted>")
            .field("name", &self.name)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Lookup {
    Public,
    None,
    Custom { url: String },
}

impl From<Lookup> for client::Lookup {
    fn from(lookup: Lookup) -> Self {
        match lookup {
            Lookup::Public => Self::Public,
            Lookup::None => Self::None,
            Lookup::Custom { url } => Self::Custom { url },
        }
    }
}

impl From<client::Lookup> for Lookup {
    fn from(lookup: client::Lookup) -> Self {
        match lookup {
            client::Lookup::Public => Self::Public,
            client::Lookup::None => Self::None,
            client::Lookup::Custom { url } => Self::Custom { url },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DaemonAddress {
    pub endpoint_id: String,
    pub relays: Vec<String>,
    pub lookup: Lookup,
    pub addrs: Vec<String>,
}

impl From<DaemonAddress> for client::DaemonAddress {
    fn from(daemon: DaemonAddress) -> Self {
        Self {
            endpoint_id: daemon.endpoint_id,
            relays: daemon.relays,
            lookup: daemon.lookup.into(),
            addrs: daemon.addrs,
        }
    }
}

impl From<client::DaemonAddress> for DaemonAddress {
    fn from(daemon: client::DaemonAddress) -> Self {
        Self {
            endpoint_id: daemon.endpoint_id,
            relays: daemon.relays,
            lookup: daemon.lookup.into(),
            addrs: daemon.addrs,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct WssAddress {
    pub url: String,
    pub pin: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Welcome {
    pub device: String,
    pub host_id: String,
    pub host_name: String,
    pub relays: Vec<String>,
    pub lookup: Lookup,
    pub addrs: Vec<String>,
    /// The `wss://` path served now, beside Iroh.
    pub wss: Option<WssAddress>,
    /// The `wss://` path a build of this computer from before Iroh would
    /// serve after a rollback: kept with the pairing, dialled only when Iroh
    /// fails.
    pub fallback: Option<WssAddress>,
}

impl From<client::Welcome> for Welcome {
    fn from(welcome: client::Welcome) -> Self {
        Self {
            device: welcome.device,
            host_id: welcome.host_id,
            host_name: welcome.host_name,
            relays: welcome.relays,
            lookup: welcome.lookup.into(),
            addrs: welcome.addrs,
            wss: welcome.wss.map(|wss| WssAddress {
                url: wss.url,
                pin: wss.pin,
            }),
            fallback: welcome.fallback.map(|fallback| WssAddress {
                url: fallback.url,
                pin: fallback.pin,
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PathKind {
    Direct,
    Relayed,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PathInfo {
    pub kind: PathKind,
    pub remote: String,
}

impl From<client::PathInfo> for PathInfo {
    fn from(path: client::PathInfo) -> Self {
        Self {
            kind: match path.kind {
                client::PathKind::Direct => PathKind::Direct,
                client::PathKind::Relayed => PathKind::Relayed,
                client::PathKind::None => PathKind::None,
            },
            remote: path.remote,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct EndpointConfig {
    pub port_mapping: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Diagnostics {
    pub transport_id: String,
    pub home_relay: Option<String>,
    pub last_error: Option<String>,
}

/// A pairing link, read. Its `Debug` leaves the code out.
#[derive(Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PairingLink {
    V1 {
        url: String,
        pin: Vec<u8>,
        code: String,
        host: String,
        name: String,
    },
    V2 {
        daemon: DaemonAddress,
        code: String,
        host: String,
        name: String,
    },
}

impl fmt::Debug for PairingLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V1 {
                url, host, name, ..
            } => f
                .debug_struct("V1")
                .field("url", url)
                .field("code", &"<redacted>")
                .field("host", host)
                .field("name", name)
                .finish_non_exhaustive(),
            Self::V2 {
                daemon, host, name, ..
            } => f
                .debug_struct("V2")
                .field("daemon", daemon)
                .field("code", &"<redacted>")
                .field("host", host)
                .field("name", name)
                .finish(),
        }
    }
}

/// 32 bytes from the operating system's random source, for a new transport
/// key. The app keeps them where only it can read them.
#[uniffi::export]
pub fn new_transport_secret() -> Vec<u8> {
    client::new_transport_secret()
}

/// Reads a pairing link, version 2 or 1.
#[uniffi::export]
pub fn parse_pairing_link(text: String) -> Result<PairingLink, PhoneError> {
    Ok(match client::parse_pairing_link(&text)? {
        client::PairingLink::V1 {
            url,
            pin,
            code,
            host,
            name,
        } => PairingLink::V1 {
            url,
            pin,
            code,
            host,
            name,
        },
        client::PairingLink::V2 {
            daemon,
            code,
            host,
            name,
        } => PairingLink::V2 {
            daemon: daemon.into(),
            code,
            host,
            name,
        },
    })
}

/// The phone's endpoint for one transport key.
#[derive(uniffi::Object)]
pub struct PhoneClient(Arc<client::PhoneClient>);

#[uniffi::export]
impl PhoneClient {
    /// Starts the endpoint; returns at once.
    #[uniffi::constructor]
    pub fn new(
        transport_secret: Vec<u8>,
        signer: Arc<dyn DeviceSigner>,
        device: DeviceInfo,
        config: EndpointConfig,
    ) -> Result<Arc<Self>, PhoneError> {
        Ok(Arc::new(Self(client::PhoneClient::new(
            transport_secret,
            Arc::new(Signing(signer)),
            device.into(),
            client::EndpointConfig {
                port_mapping: config.port_mapping,
            },
            RUNTIME.handle().clone(),
        )?)))
    }

    pub fn transport_id(&self) -> String {
        self.0.transport_id()
    }

    /// Dials a computer; returns at once.
    pub fn connect(&self, daemon: DaemonAddress, claim: Option<PairingClaim>) -> Arc<Dial> {
        Arc::new(Dial(self.0.connect(
            daemon.into(),
            claim.map(|claim| client::PairingClaim {
                code: claim.code,
                name: claim.name,
            }),
        )))
    }

    /// Coming back to the front; returns at once.
    pub fn resume(&self, session: Arc<Session>, daemon: DaemonAddress) -> Arc<Race> {
        Arc::new(Race(self.0.resume(session.0.clone(), daemon.into())))
    }

    /// The network changed. Never blocks.
    pub fn network_change(&self) {
        self.0.network_change();
    }

    pub fn diagnostics(&self) -> Diagnostics {
        let diagnostics = self.0.diagnostics();
        Diagnostics {
            transport_id: diagnostics.transport_id,
            home_relay: diagnostics.home_relay,
            last_error: diagnostics.last_error,
        }
    }

    /// Ends everything this client started and closes its endpoint. Never
    /// blocks.
    pub fn shutdown(&self) {
        self.0.shutdown();
    }

    /// Resolves once the endpoint has closed.
    pub async fn closed(&self) {
        self.0.closed().await;
    }
}

// The welcome makes this variant large only where pointers are 64 bits: on
// a 32-bit target (armeabi-v7a) the lint does not fire.
#[cfg_attr(
    target_pointer_width = "64",
    expect(
        clippy::large_enum_variant,
        reason = "one per dial step or race, handed to the app once: a box would cost an allocation to save a move"
    )
)]
#[derive(uniffi::Enum)]
pub enum DialEvent {
    AwaitingApproval {
        digits: String,
    },
    Welcomed {
        session: Arc<Session>,
        welcome: Welcome,
    },
}

#[derive(uniffi::Object)]
pub struct Dial(Arc<client::Dial>);

#[uniffi::export]
impl Dial {
    pub async fn next(&self) -> Result<DialEvent, PhoneError> {
        Ok(match self.0.next().await? {
            client::DialEvent::AwaitingApproval { digits } => {
                DialEvent::AwaitingApproval { digits }
            }
            client::DialEvent::Welcomed { session, welcome } => DialEvent::Welcomed {
                session: Arc::new(Session(session)),
                welcome: welcome.into(),
            },
        })
    }

    /// Never blocks; nothing more happens once it returns.
    pub fn cancel(&self) {
        self.0.cancel();
    }
}

#[derive(uniffi::Enum)]
pub enum SessionEvent {
    Frame {
        text: String,
    },
    PathChanged {
        path: PathInfo,
    },
    SettingsChanged {
        relays: Vec<String>,
        lookup: Lookup,
        addrs: Vec<String>,
    },
}

#[derive(uniffi::Object)]
pub struct Session(Arc<client::Session>);

#[uniffi::export]
impl Session {
    pub async fn recv(&self) -> Result<SessionEvent, PhoneError> {
        Ok(match self.0.recv().await? {
            client::SessionEvent::Frame { text } => SessionEvent::Frame { text },
            client::SessionEvent::PathChanged { path } => {
                SessionEvent::PathChanged { path: path.into() }
            }
            client::SessionEvent::SettingsChanged {
                relays,
                lookup,
                addrs,
            } => SessionEvent::SettingsChanged {
                relays,
                lookup: lookup.into(),
                addrs,
            },
        })
    }

    /// Sends a relay frame; the write finishes even if the await is
    /// dropped.
    pub async fn send(&self, text: String) -> Result<(), PhoneError> {
        let session = self.0.clone();
        RUNTIME
            .spawn(async move { session.send(text).await })
            .await
            .unwrap_or(Err(client::PhoneError::Cancelled))
            .map_err(Into::into)
    }

    pub async fn ping(&self) -> Result<(), PhoneError> {
        let session = self.0.clone();
        RUNTIME
            .spawn(async move { session.ping().await })
            .await
            .unwrap_or(Err(client::PhoneError::Cancelled))
            .map_err(Into::into)
    }

    /// Never blocks.
    pub fn path(&self) -> PathInfo {
        self.0.path().into()
    }

    /// Whether the connection has ended, for any reason. Never blocks and
    /// reads nothing: ask before swapping onto a session that waited unread.
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    /// Seals the session so no new frames are read from the network while
    /// letting `recv()` drain frames already accepted into the inbox. Never blocks.
    pub fn seal(&self) {
        self.0.seal();
    }

    /// Never blocks; nothing more happens once it returns.
    pub fn shutdown(&self) {
        self.0.shutdown();
    }
}

// The welcome makes this variant large only where pointers are 64 bits: on
// a 32-bit target (armeabi-v7a) the lint does not fire.
#[cfg_attr(
    target_pointer_width = "64",
    expect(
        clippy::large_enum_variant,
        reason = "one per dial step or race, handed to the app once: a box would cost an allocation to save a move"
    )
)]
#[derive(uniffi::Enum)]
pub enum RaceOutcome {
    Kept,
    Replaced {
        session: Arc<Session>,
        welcome: Welcome,
    },
}

#[derive(uniffi::Object)]
pub struct Race(Arc<client::Race>);

#[uniffi::export]
impl Race {
    pub async fn outcome(&self) -> Result<RaceOutcome, PhoneError> {
        Ok(match self.0.outcome().await? {
            client::RaceOutcome::Kept => RaceOutcome::Kept,
            client::RaceOutcome::Replaced { session, welcome } => RaceOutcome::Replaced {
                session: Arc::new(Session(session)),
                welcome: welcome.into(),
            },
        })
    }

    /// Never blocks; nothing more happens once it returns.
    pub fn cancel(&self) {
        self.0.cancel();
    }
}
