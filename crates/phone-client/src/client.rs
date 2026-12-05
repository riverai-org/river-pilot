//! One phone endpoint per transport key, and the dials, sessions and races
//! it starts.

use std::{
    collections::HashMap,
    pin::Pin,
    sync::{Arc, LazyLock, Weak},
};

use futures_util::Stream;
use iroh::{
    EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey, Watcher as _,
    address_lookup::{
        AddressLookup, AddressLookupBuilder as _, DnsAddressLookup, Error as AddressLookupError,
        Item as AddressLookupItem, PkarrResolver, dns::N0_DNS_ENDPOINT_ORIGIN_PROD,
    },
    dns::{DnsResolver, FallbackMode},
    endpoint::{PortmapperConfig, QuicTransportConfig, presets},
};
use parking_lot::{Mutex, RwLock};
use river_pilot_relay_protocol::phone::ReportedIp;
use tokio::{runtime::Handle, sync::watch};
use tracing::{debug, warn};
use zeroize::Zeroizing;

use crate::{
    cancel::Cancel,
    dial::{self, Dial},
    error::PhoneError,
    race::{self, Race},
    records::{Checked, DaemonAddress, DeviceInfo, Diagnostics, EndpointConfig, PairingClaim},
    session::Session,
    signer::Signer,
};

/// The bytes of a transport secret: an Ed25519 secret key.
pub const TRANSPORT_SECRET_BYTES: usize = 32;

/// A new transport secret: 32 bytes from the operating system's random
/// source. The app keeps it where only it can read it, and hands it back to
/// [`PhoneClient::new`].
pub fn new_transport_secret() -> Vec<u8> {
    let mut secret = Zeroizing::new([0u8; TRANSPORT_SECRET_BYTES]);
    // The phone cannot go on without a random source; neither iOS's nor
    // Android's ever fails here.
    getrandom::fill(&mut *secret).expect("the operating system's random source");
    secret.to_vec()
}

/// The client of each transport key in this process, so a newer one ends
/// the older and binds only once its endpoint has closed. The older's
/// `closed` is kept beside it, since the older may be gone (dropped, its
/// endpoint still closing) by the time the newer one comes.
static CLIENTS: LazyLock<Mutex<HashMap<EndpointId, Registered>>> = LazyLock::new(Mutex::default);

/// A key's client, while it lives, and whether its endpoint has closed.
type Registered = (Weak<Inner>, watch::Receiver<bool>);

/// The phone's endpoint for one transport key.
pub struct PhoneClient {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) transport_id: EndpointId,
    pub(crate) signer: Arc<dyn Signer>,
    pub(crate) device: DeviceInfo,
    pub(crate) runtime: Handle,
    /// The bound endpoint once bound, or why there is none.
    endpoint: watch::Receiver<Option<Result<iroh::Endpoint, PhoneError>>>,
    /// The client's own end, by `shutdown` or a drop.
    cancel: Cancel,
    /// The ends of everything the client started, so a shutdown reaches
    /// them all, each with how it closes its connection at once.
    children: Mutex<Vec<Child>>,
    closed: watch::Sender<bool>,
    last_error: Mutex<Option<String>>,
    /// The public address the endpoint's own network check found, as the
    /// phone reports it.
    pub(crate) reported: watch::Receiver<Option<ReportedIp>>,
    /// The tests' hand on the reported address, in place of the network
    /// check.
    #[cfg(test)]
    pub(crate) reported_tx: watch::Sender<Option<ReportedIp>>,
    /// The largest frame this client takes from a computer
    /// ([`crate::dial::FRAME_LIMIT`]; smaller in tests).
    pub(crate) frame_limit: usize,
    /// What the endpoint was given for the computers dialled, serialized
    /// across dials.
    prepared: Arc<tokio::sync::Mutex<Prepared>>,
    /// One swappable lookup wrapper registered on the endpoint at bind time,
    /// replaced atomically whenever a dial's lookup setting changes.
    lookup: SwappableLookup,
    /// Optional test gate pausing `prepare()` right after removing stale
    /// relays so cancellation mid-prepare can be tested deterministically.
    #[cfg(test)]
    prepare_pause: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

/// The relays and lookup setting active on the client's endpoint.
#[derive(Default)]
struct Prepared {
    /// The relay map as it stands: updated incrementally after each
    /// `remove_relay`/`insert_relay` inside the non-cancelled `prepare` task.
    relays: Vec<RelayUrl>,
    /// The lookup service currently active in [`Inner::lookup`], or `None`
    /// before the first dial.
    lookup: Option<river_pilot_net::settings::Lookup>,
}

/// One [`AddressLookup`] registered on the phone's endpoint at bind time
/// whose inner resolvers are swapped atomically when [`Inner::prepare`]
/// switches lookup settings (and cleared on [`river_pilot_net::settings::Lookup::None`]).
/// Never publishes this phone.
#[derive(Clone, Debug, Default)]
struct SwappableLookup(Arc<RwLock<Vec<Box<dyn AddressLookup>>>>);

impl SwappableLookup {
    fn replace(&self, next: Vec<Box<dyn AddressLookup>>) {
        *self.0.write() = next;
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.read().len()
    }
}

impl AddressLookup for SwappableLookup {
    fn resolve(
        &self,
        endpoint_id: EndpointId,
    ) -> Option<Pin<Box<dyn Stream<Item = Result<AddressLookupItem, AddressLookupError>> + Send>>>
    {
        let streams: Vec<_> = self
            .0
            .read()
            .iter()
            .filter_map(|service| service.resolve(endpoint_id))
            .collect();
        if streams.is_empty() {
            return None;
        }
        Some(Box::pin(futures_util::stream::select_all(streams)))
    }
}

impl PhoneClient {
    /// Starts the endpoint for `transport_secret` (32 bytes, which are
    /// zeroized here and never returned). Returns at once; the endpoint
    /// binds in the background, after any older client of the same key has
    /// closed.
    pub fn new(
        transport_secret: Vec<u8>,
        signer: Arc<dyn Signer>,
        device: DeviceInfo,
        config: EndpointConfig,
        runtime: Handle,
    ) -> Result<Arc<Self>, PhoneError> {
        Self::start(
            transport_secret,
            signer,
            device,
            config,
            runtime,
            true,
            *crate::dial::FRAME_LIMIT,
        )
    }

    /// A client whose reported address only the test sets: its endpoint's
    /// own network check is not followed.
    #[cfg(test)]
    pub(crate) fn without_network_check(
        transport_secret: Vec<u8>,
        signer: Arc<dyn Signer>,
        device: DeviceInfo,
        config: EndpointConfig,
        runtime: Handle,
    ) -> Result<Arc<Self>, PhoneError> {
        Self::start(
            transport_secret,
            signer,
            device,
            config,
            runtime,
            false,
            *crate::dial::FRAME_LIMIT,
        )
    }

    /// A client that takes no frame larger than `frame_limit` bytes.
    #[cfg(test)]
    pub(crate) fn with_frame_limit(
        transport_secret: Vec<u8>,
        signer: Arc<dyn Signer>,
        device: DeviceInfo,
        config: EndpointConfig,
        runtime: Handle,
        frame_limit: usize,
    ) -> Result<Arc<Self>, PhoneError> {
        Self::start(
            transport_secret,
            signer,
            device,
            config,
            runtime,
            true,
            frame_limit,
        )
    }

    /// Sets the address the phone reports, as its network check would.
    #[cfg(test)]
    pub(crate) fn report(&self, ip: Option<ReportedIp>) {
        self.inner.reported_tx.send_replace(ip);
    }

    /// Whether this client's endpoint has closed, as it changes; for tests.
    #[cfg(test)]
    pub(crate) fn closed_watch(&self) -> watch::Receiver<bool> {
        self.inner.closed.subscribe()
    }

    /// Prepares the endpoint for `daemon` as a dial would; returns the relays
    /// currently tracked on the endpoint and how many lookup resolvers are
    /// active. For tests.
    #[cfg(test)]
    pub(crate) async fn prepare_for(&self, daemon: &DaemonAddress) -> (Vec<RelayUrl>, usize) {
        let endpoint = self.inner.endpoint(&Cancel::default()).await.unwrap();
        self.inner
            .prepare(&endpoint, &daemon.check().unwrap())
            .await;
        let prepared = self.inner.prepared.lock().await;
        (prepared.relays.clone(), self.inner.lookup.len())
    }

    /// Starts preparing the endpoint for `daemon` directly (as a dial does)
    /// so a test can drop the future mid-prepare.
    #[cfg(test)]
    pub(crate) async fn start_prepare_for(
        &self,
        daemon: &DaemonAddress,
    ) -> impl Future<Output = ()> + '_ {
        let endpoint = self.inner.endpoint(&Cancel::default()).await.unwrap();
        let checked = daemon.check().unwrap();
        async move {
            self.inner.prepare(&endpoint, &checked).await;
        }
    }

    /// Installs a one-shot pause inside the next `Inner::prepare`, right
    /// after stale relays are removed; for cancellation tests.
    #[cfg(test)]
    pub(crate) fn pause_next_prepare(
        &self,
    ) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let reached = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        *self.inner.prepare_pause.lock() = Some((reached.clone(), resume.clone()));
        (reached, resume)
    }

    /// Whether the endpoint's relay map holds `relay` now; for tests. (iroh
    /// lends no look at the map: the relay is put in, and taken out again
    /// if it was not there.)
    #[cfg(test)]
    pub(crate) async fn endpoint_has_relay(&self, relay: &str) -> bool {
        let endpoint = self.inner.endpoint(&Cancel::default()).await.unwrap();
        let relay: RelayUrl = relay.parse().unwrap();
        let had = endpoint
            .insert_relay(relay.clone(), Arc::new(relay.clone().into()))
            .await
            .is_some();
        if !had {
            endpoint.remove_relay(&relay).await;
        }
        had
    }

    /// Resolves once this client's endpoint is bound; for tests.
    #[cfg(test)]
    pub(crate) async fn bound(&self) {
        let mut endpoint = self.inner.endpoint.clone();
        let _ = endpoint.wait_for(Option::is_some).await;
    }

    fn start(
        transport_secret: Vec<u8>,
        signer: Arc<dyn Signer>,
        device: DeviceInfo,
        config: EndpointConfig,
        runtime: Handle,
        follow_network_check: bool,
        frame_limit: usize,
    ) -> Result<Arc<Self>, PhoneError> {
        let secret = Zeroizing::new(transport_secret);
        let bytes: Zeroizing<[u8; TRANSPORT_SECRET_BYTES]> = Zeroizing::new(
            secret
                .as_slice()
                .try_into()
                .map_err(|_| PhoneError::invalid("the transport secret is not 32 bytes"))?,
        );
        let secret_key = SecretKey::from_bytes(&bytes);
        let transport_id = secret_key.public();
        let (endpoint_tx, endpoint) = watch::channel(None);
        let (reported_tx, reported) = watch::channel(None);
        let inner = Arc::new(Inner {
            transport_id,
            signer,
            device,
            runtime: runtime.clone(),
            endpoint,
            cancel: Cancel::default(),
            children: Mutex::default(),
            closed: watch::Sender::new(false),
            last_error: Mutex::default(),
            reported,
            #[cfg(test)]
            reported_tx: reported_tx.clone(),
            frame_limit,
            prepared: Arc::new(tokio::sync::Mutex::default()),
            lookup: SwappableLookup::default(),
            #[cfg(test)]
            prepare_pause: Mutex::new(None),
        });
        let older = CLIENTS.lock().insert(
            transport_id,
            (Arc::downgrade(&inner), inner.closed.subscribe()),
        );
        let older_closed = older.map(|(older, closed)| {
            if let Some(older) = older.upgrade() {
                older.shutdown();
            }
            closed
        });
        runtime.spawn(bind(
            inner.clone(),
            secret_key,
            config,
            older_closed,
            endpoint_tx,
            follow_network_check.then_some(reported_tx),
        ));
        Ok(Arc::new(Self { inner }))
    }

    /// This endpoint's id, which the computer knows the phone's connections
    /// by.
    pub fn transport_id(&self) -> String {
        self.inner.transport_id.to_string()
    }

    /// Dials `daemon`, presenting `claim` on a first pairing. Returns at
    /// once; the dial goes on in the background.
    pub fn connect(&self, daemon: DaemonAddress, claim: Option<PairingClaim>) -> Arc<Dial> {
        let cancel = self.inner.adopt();
        dial::start(self.inner.clone(), daemon, claim, cancel)
    }

    /// Coming back to the front: tells the endpoint the network may have
    /// changed, then races a ping on `session` against a fresh dial of
    /// `daemon`. Returns at once.
    pub fn resume(&self, session: Arc<Session>, daemon: DaemonAddress) -> Arc<Race> {
        let cancel = self.inner.adopt();
        race::start(self.inner.clone(), session, daemon, cancel)
    }

    /// The network may have changed: the endpoint checks its paths again.
    /// Never blocks.
    pub fn network_change(&self) {
        self.inner.network_change();
    }

    /// The client's state, with no secret.
    pub fn diagnostics(&self) -> Diagnostics {
        let home_relay = self
            .inner
            .bound()
            .and_then(|endpoint| endpoint.addr().relay_urls().next().map(ToString::to_string));
        Diagnostics {
            transport_id: self.transport_id(),
            home_relay,
            last_error: self.inner.last_error.lock().clone(),
        }
    }

    /// Ends every dial, race and session, and closes the endpoint. Never
    /// blocks; [`PhoneClient::closed`] resolves once it has closed.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    /// Resolves once the endpoint is closed.
    pub async fn closed(&self) {
        self.inner.wait_closed().await;
    }
}

impl Drop for PhoneClient {
    fn drop(&mut self) {
        self.inner.shutdown();
    }
}

/// Something the client started: its end, and how it closes its connection
/// itself, once it has one.
struct Child {
    cancel: Cancel,
    close: Option<Closer>,
}

/// Closes a child's connection, with the child's own code.
pub(crate) type Closer = Arc<dyn Fn() + Send + Sync>;

impl Inner {
    /// A new child's end, cancelled at once if the client already ended.
    pub(crate) fn adopt(&self) -> Cancel {
        let cancel = Cancel::default();
        let mut children = self.children.lock();
        children.retain(|child| !child.cancel.is_cancelled());
        children.push(Child {
            cancel: cancel.clone(),
            close: None,
        });
        drop(children);
        if self.cancel.is_cancelled() {
            cancel.cancel();
        }
        cancel
    }

    /// Gives the child whose end is `cancel` a way to close its connection,
    /// which a shutdown calls at once; at once too if the child has ended.
    pub(crate) fn on_shutdown(&self, cancel: &Cancel, close: Closer) {
        let mut children = self.children.lock();
        if let Some(child) = children.iter_mut().find(|child| child.cancel.same(cancel)) {
            child.close = Some(close.clone());
        }
        drop(children);
        if cancel.is_cancelled() {
            close();
        }
    }

    /// Ends every child and closes each one's connection at once, with its
    /// own code (a pairing waiting for Allow says the phone cancelled),
    /// before the endpoint closes what is left.
    pub(crate) fn shutdown(&self) {
        if !self.cancel.cancel() {
            return;
        }
        let children = std::mem::take(&mut *self.children.lock());
        for child in children {
            child.cancel.cancel();
            if let Some(close) = child.close {
                close();
            }
        }
        let mut endpoint = self.endpoint.clone();
        let closed = self.closed.clone();
        self.runtime.spawn(async move {
            // Bound by now, or the bind sees the end and closes it itself.
            let bound = match endpoint.wait_for(Option::is_some).await {
                Ok(found) => found.clone(),
                Err(_) => None,
            };
            if let Some(Ok(endpoint)) = bound {
                endpoint.close().await;
                closed.send_replace(true);
            }
        });
    }

    async fn wait_closed(&self) {
        let mut closed = self.closed.subscribe();
        let _ = closed.wait_for(|closed| *closed).await;
    }

    pub(crate) fn network_change(&self) {
        if let Some(endpoint) = self.bound() {
            self.runtime
                .spawn(async move { endpoint.network_change().await });
        }
    }

    fn bound(&self) -> Option<iroh::Endpoint> {
        self.endpoint.borrow().clone().and_then(Result::ok)
    }

    /// The endpoint, once bound; an error if it could not bind or the
    /// client ended.
    pub(crate) async fn endpoint(&self, cancel: &Cancel) -> Result<iroh::Endpoint, PhoneError> {
        let mut endpoint = self.endpoint.clone();
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(PhoneError::Cancelled),
            found = endpoint.wait_for(Option::is_some) => match found {
                Ok(found) => found.clone().unwrap_or(Err(PhoneError::Cancelled)),
                Err(_) => Err(PhoneError::Cancelled),
            },
        }
    }

    /// Makes `daemon`'s relays and lookup active on the endpoint before a
    /// dial. Runs to completion on the client's runtime and updates
    /// `prepared.relays` after each `.await` so cancelling a dial
    /// mid-prepare cannot desync `prepared` from the endpoint's relay map;
    /// `Inner::lookup` replaces its resolvers atomically whenever
    /// `daemon.lookup` changes (clearing to empty on `Lookup::None`) and
    /// never publishes this phone.
    pub(crate) async fn prepare(&self, endpoint: &iroh::Endpoint, daemon: &Checked) {
        let prepared = self.prepared.clone();
        let endpoint = endpoint.clone();
        let relays = daemon.relays.clone();
        let lookup = daemon.lookup.clone();
        let slot = self.lookup.clone();
        #[cfg(test)]
        let pause = self.prepare_pause.lock().take();
        let _ = self
            .runtime
            .spawn(async move {
                let mut prepared = prepared.lock().await;
                let to_remove: Vec<RelayUrl> = prepared
                    .relays
                    .iter()
                    .filter(|relay| !relays.contains(relay))
                    .cloned()
                    .collect();
                for relay in to_remove {
                    endpoint.remove_relay(&relay).await;
                    prepared.relays.retain(|kept| kept != &relay);
                }
                #[cfg(test)]
                if let Some((reached, resume)) = pause {
                    reached.notify_one();
                    resume.notified().await;
                }
                for relay in &relays {
                    if !prepared.relays.contains(relay) {
                        endpoint
                            .insert_relay(relay.clone(), Arc::new(relay.clone().into()))
                            .await;
                        prepared.relays.push(relay.clone());
                    }
                }
                if prepared.lookup.as_ref() != Some(&lookup) {
                    let mut next: Vec<Box<dyn AddressLookup>> = Vec::new();
                    if let Some(pkarr) = lookup.pkarr_url() {
                        match PkarrResolver::builder(pkarr).into_address_lookup(&endpoint) {
                            Ok(resolver) => next.push(Box::new(resolver)),
                            Err(error) => debug!(%error, "no pkarr lookup for this dial"),
                        }
                        if lookup == river_pilot_net::settings::Lookup::Public {
                            match DnsAddressLookup::builder(N0_DNS_ENDPOINT_ORIGIN_PROD.to_owned())
                                .into_address_lookup(&endpoint)
                            {
                                Ok(resolver) => next.push(Box::new(resolver)),
                                Err(error) => debug!(%error, "no DNS lookup for this dial"),
                            }
                        }
                    }
                    slot.replace(next);
                    prepared.lookup = Some(lookup);
                }
            })
            .await;
    }

    pub(crate) fn note_error(&self, error: &PhoneError) {
        if !matches!(error, PhoneError::Cancelled) {
            *self.last_error.lock() = Some(error.to_string());
        }
    }
}

/// The phone's QUIC limits: iroh's defaults, but no stream the computer
/// opens. The phone opens its one stream itself, and the session bounds
/// what the computer sends on it; a stream the computer opened would have
/// its own window beyond that bound (100 of each kind, at 1.25 MB each, by
/// QUIC's defaults). A computer that wants to open streams needs phones
/// updated first.
fn no_streams_from_the_computer() -> QuicTransportConfig {
    QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(0u32.into())
        .max_concurrent_uni_streams(0u32.into())
        // Nothing here uses datagrams, and QUIC flow control does not cover them.
        .datagram_receive_buffer_size(None)
        .build()
}

/// Roots a test trusts for its own relay, beside the public ones.
#[cfg(feature = "test-support")]
static TEST_RELAY_ROOTS: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// Trusts `certificate` (DER) for relays in every endpoint bound after this,
/// beside the public roots, as a test's own relay needs.
#[cfg(feature = "test-support")]
pub fn trust_test_relay_root(certificate: Vec<u8>) {
    TEST_RELAY_ROOTS.lock().push(certificate);
}

/// Binds the endpoint, once any older client of the key has closed.
async fn bind(
    inner: Arc<Inner>,
    secret_key: SecretKey,
    config: EndpointConfig,
    older_closed: Option<watch::Receiver<bool>>,
    endpoint: watch::Sender<Option<Result<iroh::Endpoint, PhoneError>>>,
    reported: Option<watch::Sender<Option<ReportedIp>>>,
) {
    if let Some(mut older_closed) = older_closed {
        // Its close always ends by saying so; a sender gone without saying
        // so means nothing is left to close.
        let _ = older_closed.wait_for(|closed| *closed).await;
    }
    if inner.cancel.is_cancelled() {
        endpoint.send_replace(Some(Err(PhoneError::Cancelled)));
        inner.closed.send_replace(true);
        return;
    }
    // The system's resolver only, with no quiet fallback to public ones.
    let dns = DnsResolver::builder()
        .with_system_defaults()
        .with_fallback_mode(FallbackMode::Never)
        .build();
    let portmapper = if config.port_mapping {
        PortmapperConfig::default()
    } else {
        PortmapperConfig::Disabled
    };
    // An explicit relay map, empty until a dial adds the computer's relays:
    // never iroh's environment-dependent defaults.
    let builder = iroh::Endpoint::builder(presets::Minimal)
        .secret_key(secret_key)
        .dns_resolver(dns)
        .proxy_from_env()
        .portmapper_config(portmapper)
        .relay_mode(RelayMode::Custom(RelayMap::empty()))
        .transport_config(no_streams_from_the_computer());
    #[cfg(feature = "test-support")]
    let builder = {
        let roots = TEST_RELAY_ROOTS.lock().clone();
        if roots.is_empty() {
            builder
        } else {
            builder.ca_tls_config(
                iroh::tls::CaTlsConfig::default().with_extra_roots(
                    roots
                        .into_iter()
                        .map(rustls_pki_types::CertificateDer::from),
                ),
            )
        }
    };
    let built = builder.bind().await;
    let bound = match built {
        Ok(bound) => bound,
        Err(error) => {
            warn!(%error, "the phone's endpoint did not bind");
            let error = PhoneError::unreachable(error);
            inner.note_error(&error);
            endpoint.send_replace(Some(Err(error)));
            inner.closed.send_replace(true);
            return;
        }
    };
    if inner.cancel.is_cancelled() {
        bound.close().await;
        endpoint.send_replace(Some(Err(PhoneError::Cancelled)));
        inner.closed.send_replace(true);
        return;
    }
    if let Ok(services) = bound.address_lookup() {
        services.add(inner.lookup.clone());
    }
    endpoint.send_replace(Some(Ok(bound.clone())));
    let Some(reported) = reported else { return };
    // The public address the network check finds, as it changes.
    let mut reports = bound.net_report().stream();
    let cancel = inner.cancel.clone();
    inner.runtime.spawn(async move {
        use futures_util::StreamExt as _;
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                report = reports.next() => {
                    let Some(report) = report else { return };
                    let now = report.and_then(|report| {
                        report
                            .global_v4
                            .map(|addr| std::net::IpAddr::V4(*addr.ip()))
                            .or_else(|| report.global_v6.map(|addr| std::net::IpAddr::V6(*addr.ip())))
                    }).map(ReportedIp);
                    reported.send_if_modified(|current| {
                        let changed = *current != now;
                        *current = now;
                        changed
                    });
                }
            }
        }
    });
}
