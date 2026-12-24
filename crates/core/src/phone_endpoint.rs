//! The daemon's Iroh endpoint for phones (`river_pilot_net`): one per daemon, and
//! only while `connections.toml` allows phones, so with phones off River Pilot
//! contacts no relay or lookup service. It serves `river-pilot/phone/1`
//! (`crate::phone_iroh`), and a welcomed phone is served what one on the
//! `wss://` path is (`crate::phone_server`): its calls, answered by
//! `crate::remote_control::answer` as `Actor::RemoteControl`, and the
//! feed. `unpair` removes the phone at its own request, only while its row
//! is still the pairing its connection was welcomed under.
//!
//! The endpoint starts again when its settings change, telling connected
//! phones the new relays first, and closes when phones are turned off. A
//! saved port that is taken is reported (`EndpointState::Failed`), never
//! swapped for another; the endpoint starts again once the settings change.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU16, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use river_pilot_net::{
    Close, CloseCode, Dialer, Endpoint, EndpointAddr, EndpointId, Options, PathKind, RelayUrl,
    SecretKey,
    iroh::{self, Watcher as _},
    settings::{Connections, Lookup, ResolvedConnections},
};
use river_pilot_relay_protocol::{ClientFrame, HostInfo, RelayToClient, direct::IrohOffer};
use serde::Serialize;
use tokio::{
    sync::{Notify, mpsc, watch},
    time::timeout,
};
use tracing::{debug, info, warn};

use crate::{
    app::Core,
    phone_feed::Feed,
    phone_iroh::{PhoneProtocol, PhoneSession, Reach, Sessions},
    ssh_iroh::{LinkProtocol, SshProtocol},
};

/// The endpoint as Settings shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum EndpointState {
    /// Phones are off: no endpoint runs, and no relay or lookup service is
    /// contacted.
    #[default]
    Off,
    /// Starting, or starting again after its settings changed.
    Starting,
    /// Serving phones as `id`, on UDP `port`.
    #[serde(rename_all = "camelCase")]
    Ready {
        /// Its endpoint id: public, it is in every pairing link.
        id: String,
        port: u16,
        /// The relay it is connected to, once it is.
        home_relay: Option<String>,
        /// Its direct addresses, `ip:port`.
        addrs: Vec<String>,
        /// Sockets its settings asked for that it could not bind, such as
        /// every IPv6 interface when another program holds the port there:
        /// a port problem to fix, never a reason to pick another port.
        missing: Vec<String>,
        /// Each home relay's connection; none while it uses no relay or
        /// has not picked one yet.
        relays: Vec<RelayState>,
        /// iroh's latest check of the network, once one has run.
        network: Option<Network>,
    },
    /// It could not start, as `error` says. It tries again when its
    /// settings change; one that was replacing an endpoint iroh ended also
    /// tries again by itself ([`LOST_RETRY_FIRST`]).
    #[serde(rename_all = "camelCase")]
    Failed {
        port: u16,
        error: String,
        /// Whether another program holds the port.
        port_in_use: bool,
    },
}

/// A home relay's connection, as Settings shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayState {
    pub url: String,
    pub state: RelayConnection,
    /// Why it is unreachable: its latest failure, as iroh words it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RelayConnection {
    /// Not connected yet, and no attempt has failed.
    Connecting,
    Connected,
    /// Its latest attempt failed; iroh keeps trying.
    Unreachable,
}

/// iroh's latest check of the network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    /// Whether UDP reached the internet over IPv4.
    pub udp_v4: bool,
    /// Whether UDP reached the internet over IPv6.
    pub udp_v6: bool,
    /// This computer's public IPv4 address and port, as iroh observed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_v4: Option<String>,
    /// This computer's public IPv6 address and port, as iroh observed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_v6: Option<String>,
}

fn relay_states(statuses: &[iroh::endpoint::RelayStatus]) -> Vec<RelayState> {
    statuses
        .iter()
        .map(|status| {
            let error = status.last_error().map(|error| format!("{error}"));
            RelayState {
                url: status.url().to_string(),
                state: if status.is_connected() {
                    RelayConnection::Connected
                } else if error.is_some() {
                    RelayConnection::Unreachable
                } else {
                    RelayConnection::Connecting
                },
                error: error.filter(|_| !status.is_connected()),
            }
        })
        .collect()
}

fn network_of(report: Option<&iroh::unstable_net_report::NetReport>) -> Option<Network> {
    report.map(|report| Network {
        udp_v4: report.udp_v4,
        udp_v6: report.udp_v6,
        public_v4: report.global_v4.map(|address| address.to_string()),
        public_v6: report.global_v6.map(|address| address.to_string()),
    })
}

/// What [`halt`] records in the watch: an increasing generation plus the
/// active close reason while halted.
#[derive(Clone, Debug, Default)]
struct HaltState {
    generation: u64,
    close: Option<Close>,
}

/// Identifies one [`halt`] call so [`resume`] can only clear its own halt and
/// never unmask a later one (such as daemon shutdown arriving during a key
/// reset).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HaltToken(u64);

/// What protocols and settings the daemon's unified Iroh endpoint needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EndpointNeeds {
    /// Network settings (`connections.toml` when present, else defaults).
    pub(crate) settings: Connections,
    /// Serve `river-pilot/phone/1` (`PhoneProtocol`), publish `offer`/`reach`, and
    /// persist a newly picked port into `connections.toml`.
    pub(crate) phones: bool,
    /// Serve `river-pilot/ssh/1` (`SshProtocol`) for inbound allowed computers.
    pub(crate) ssh_inbound: bool,
    /// Keep the endpoint up for outbound `river-pilot/ssh/1` dialing (configured
    /// `[[dial]]` routes or an active probe/reach lease).
    pub(crate) ssh_outbound: bool,
    /// Serve `river-pilot/team/1` (`TeamProtocol`) while shares, paired peers,
    /// or an active pairing offer exist and team sharing is not turned off.
    pub(crate) team: bool,
}

impl EndpointNeeds {
    /// Whether this endpoint serves any host-link traffic.
    fn uses_ssh(&self) -> bool {
        self.ssh_inbound || self.ssh_outbound
    }
}

/// Live path status of a warm outbound `river-pilot/ssh/1` QUIC connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshPeerPath {
    /// `"direct"` or `"relayed"`.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addr: Option<String>,
}

/// Unified Iroh endpoint status for host-link RPCs and CLI (`host_iroh_status`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostEndpointStatus {
    /// `"off"`, `"starting"`, `"ready"`, or `"failed"`.
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_relay: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addrs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relays: Vec<RelayState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for HostEndpointStatus {
    fn default() -> Self {
        Self::from_endpoint_state(&EndpointState::Off)
    }
}

impl HostEndpointStatus {
    fn from_endpoint_state(state: &EndpointState) -> Self {
        match state {
            EndpointState::Off => Self {
                state: "off".to_owned(),
                id: None,
                port: None,
                home_relay: None,
                addrs: Vec::new(),
                relays: Vec::new(),
                error: None,
            },
            EndpointState::Starting => Self {
                state: "starting".to_owned(),
                id: None,
                port: None,
                home_relay: None,
                addrs: Vec::new(),
                relays: Vec::new(),
                error: None,
            },
            EndpointState::Ready {
                id,
                port,
                home_relay,
                addrs,
                relays,
                ..
            } => Self {
                state: "ready".to_owned(),
                id: Some(id.clone()),
                port: Some(*port),
                home_relay: home_relay.clone(),
                addrs: addrs.clone(),
                relays: relays.clone(),
                error: None,
            },
            EndpointState::Failed { port, error, .. } => Self {
                state: "failed".to_owned(),
                id: None,
                port: Some(*port),
                home_relay: None,
                addrs: Vec::new(),
                relays: Vec::new(),
                error: Some(error.clone()),
            },
        }
    }
}

/// Level-triggered shutdown signal for an outbound `river-pilot/ssh/1` stream.
/// Fires immediately when the daemon's Iroh endpoint begins shutting down,
/// even if shutdown already started before [`Self::wait`] is polled.
#[derive(Clone, Debug)]
pub struct ShutdownSignal(watch::Receiver<bool>);

impl ShutdownSignal {
    /// Returns `true` if endpoint shutdown has already begun.
    pub fn is_triggered(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolves once endpoint shutdown begins (immediately if already
    /// triggered or if the endpoint was dropped).
    pub async fn wait(&mut self) {
        if *self.0.borrow() {
            return;
        }
        while self.0.changed().await.is_ok() {
            if *self.0.borrow() {
                return;
            }
        }
    }
}

struct CloseOnDrop(river_pilot_net::iroh::endpoint::Connection);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        Close::restarting().apply(&self.0);
    }
}

/// One opened outbound `river-pilot/ssh/1` bidirectional stream, together with its
/// current network path and a level-triggered shutdown signal.
///
/// Field declaration order guarantees `send`, `recv`, and any unpooled
/// connection drop BEFORE `_guard` decrements `in_flight` and lets
/// `endpoint.shut()` release its UDP sockets.
pub struct OpenedSshStream {
    pub send: river_pilot_net::iroh::endpoint::SendStream,
    pub recv: river_pilot_net::iroh::endpoint::RecvStream,
    pub path: Option<PathKind>,
    pub shutdown: ShutdownSignal,
    /// The QUIC connection the stream is on, for why it closed.
    pub connection: river_pilot_net::iroh::endpoint::Connection,
    _unpooled_conn: Option<CloseOnDrop>,
    _guard: InFlightGuard,
}

struct PooledConn {
    connection: river_pilot_net::iroh::endpoint::Connection,
    path: watch::Receiver<Option<PathKind>>,
    watcher: tokio::task::AbortHandle,
}

impl Drop for PooledConn {
    fn drop(&mut self) {
        self.watcher.abort();
    }
}

/// A warm outbound host connection's key: the peer, and the ALPN it was
/// dialed on (`river-pilot/link/1` or `river-pilot/ssh/1`).
type PoolKey = (EndpointId, &'static [u8]);

/// Active endpoint dialer and warm outbound host connection pool, one QUIC
/// connection per peer and ALPN whose streams every caller shares.
/// Torn down in [`begin_shutdown`] BEFORE `endpoint.shut(close).await` so
/// restarts and shutdowns never leak sockets.
struct ActiveEndpoint {
    core: Core,
    dialer: Mutex<Option<Dialer>>,
    pool: Mutex<HashMap<PoolKey, PooledConn>>,
    dialing: Mutex<HashMap<PoolKey, Arc<tokio::sync::Mutex<()>>>>,
    /// Level-triggered shutdown channel (`false` -> `true`).
    shutdown: watch::Sender<bool>,
    in_flight: AtomicUsize,
    in_flight_zero: Notify,
}

impl ActiveEndpoint {
    fn new(core: Core, dialer: Dialer) -> Arc<Self> {
        Arc::new(Self {
            core,
            dialer: Mutex::new(Some(dialer)),
            pool: Mutex::default(),
            dialing: Mutex::default(),
            shutdown: watch::Sender::new(false),
            in_flight: AtomicUsize::new(0),
            in_flight_zero: Notify::new(),
        })
    }

    fn is_shutting_down(&self) -> bool {
        *self.shutdown.borrow()
    }

    fn shutdown_signal(&self) -> ShutdownSignal {
        ShutdownSignal(self.shutdown.subscribe())
    }

    fn peer_lock(&self, key: PoolKey) -> Arc<tokio::sync::Mutex<()>> {
        self.dialing
            .lock()
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Prunes idle per-peer dial locks that are neither pooled nor currently
    /// held by another caller (lock order: `pool` -> `dialing`).
    fn prune_idle_dialing(&self) {
        let pool = self.pool.lock();
        self.dialing
            .lock()
            .retain(|id, lock| pool.contains_key(id) || Arc::strong_count(lock) > 1);
    }

    fn begin_shutdown(&self) {
        self.shutdown.send_replace(true);
        *self.dialer.lock() = None;
        let drained: Vec<PooledConn> = self.pool.lock().drain().map(|(_, conn)| conn).collect();
        for entry in drained {
            Close::restarting().apply(&entry.connection);
            drop(entry);
        }
        self.dialing.lock().clear();
    }

    async fn wait_in_flight(&self, max_wait: Duration) {
        let waiting = async {
            loop {
                let notified = self.in_flight_zero.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.in_flight.load(Ordering::Acquire) == 0 {
                    return;
                }
                notified.await;
            }
        };
        let _ = timeout(max_wait, waiting).await;
    }

    /// Closes and forgets the warm connections to `target` on every ALPN.
    fn evict(&self, target: EndpointId) {
        for alpn in [river_pilot_net::LINK_ALPN, crate::ssh_iroh::ALPN] {
            self.evict_on(target, alpn);
        }
    }

    /// Closes and forgets the warm connection to `target` on `alpn`.
    fn evict_on(&self, target: EndpointId, alpn: &'static [u8]) {
        let removed = self.pool.lock().remove(&(target, alpn));
        if let Some(entry) = removed {
            Close::restarting().apply(&entry.connection);
            drop(entry);
        }
        self.prune_idle_dialing();
    }

    /// The path of the live warm connection to `target`, a native link's
    /// before an SSH tunnel's.
    fn peer_path(&self, target: EndpointId) -> Option<SshPeerPath> {
        let pool = self.pool.lock();
        let kind = [river_pilot_net::LINK_ALPN, crate::ssh_iroh::ALPN]
            .into_iter()
            .filter_map(|alpn| pool.get(&(target, alpn)))
            .filter(|entry| entry.connection.close_reason().is_none())
            .find_map(|entry| entry.path.borrow().clone())?;
        Some(match kind {
            PathKind::Direct(addr) => SshPeerPath {
                path: "direct".to_owned(),
                relay: None,
                addr: Some(addr.to_string()),
            },
            PathKind::Relay(url) => SshPeerPath {
                path: "relayed".to_owned(),
                relay: Some(url.to_string()),
                addr: None,
            },
        })
    }
}

struct InFlightGuard(Arc<ActiveEndpoint>);

impl InFlightGuard {
    fn enter(active: &Arc<ActiveEndpoint>) -> Self {
        active.in_flight.fetch_add(1, Ordering::AcqRel);
        Self(active.clone())
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.0.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.in_flight_zero.notify_waiters();
        }
    }
}

/// RAII lease keeping the unified endpoint running for outbound probing/reach
/// (without opening any inbound protocol or mutating `iroh-hosts.toml`).
pub(crate) struct ProbeLease {
    core: Core,
}

impl Drop for ProbeLease {
    fn drop(&mut self) {
        CONTROL.probe_leases.fetch_sub(1, Ordering::AcqRel);
        crate::phones::configure(&self.core);
    }
}

/// Temporarily ensures the unified endpoint is running for outbound
/// `river-pilot/ssh/1` probing without registering inbound protocols or writing
/// `iroh-hosts.toml`.
pub(crate) fn acquire_probe_lease(core: &Core) -> ProbeLease {
    CONTROL.probe_leases.fetch_add(1, Ordering::AcqRel);
    crate::phones::configure(core);
    ProbeLease { core: core.clone() }
}

/// Whether any temporary probe/reach lease is active.
pub(crate) fn has_probe_lease() -> bool {
    CONTROL.probe_leases.load(Ordering::Acquire) > 0
}

/// The endpoint settings the daemon wants, under a monotonic revision so
/// `phones::status`, `phones::pair`, and `river-pilot-daemon phones enable`'s
/// `settle` never mistake an old endpoint's `Ready`/`Failed` state for a
/// newer settings change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Wanted {
    revision: u64,
    needs: Option<EndpointNeeds>,
}

/// The published endpoint state paired with the [`Wanted::revision`] that
/// produced it.
#[derive(Clone, Debug, Default)]
struct EndpointSnapshot {
    revision: u64,
    /// Whether this snapshot's endpoint was serving `river-pilot/phone/1`.
    phones_serving: bool,
    state: EndpointState,
}

/// What the endpoint's supervisor follows, and what it publishes.
pub(crate) struct Control {
    /// The settings and protocols to serve with, and their revision.
    wanted: watch::Sender<Wanted>,
    /// Set to close the endpoint with this and keep it down, for a reset
    /// of its key or the daemon stopping; cleared only by the matching token.
    halt: watch::Sender<HaltState>,
    /// Active `supervise` iterations between entering `start()` and dropping
    /// their `Endpoint`: the endpoint is down when this count is `0`.
    down: watch::Sender<usize>,
    /// The UDP port currently bound by the active endpoint (0 when none), so
    /// saving a freshly picked port from `port = 0` does not bump the wanted
    /// revision or restart the endpoint.
    active_port: AtomicU16,
    state: Mutex<EndpointSnapshot>,
    /// Unified host-link endpoint status, updated on every state transition.
    host_state: watch::Sender<HostEndpointStatus>,
    /// Active dialer and warm outbound `river-pilot/ssh/1` pool while serving.
    active: Mutex<Option<Arc<ActiveEndpoint>>>,
    /// Active outbound probe/reach leases (`acquire_probe_lease`).
    probe_leases: AtomicUsize,
    /// What every welcome tells a phone, and what changes of it are pushed.
    reach: watch::Sender<Reach>,
    /// The offer the `wss://` welcome carries while the endpoint serves.
    offer: watch::Sender<Option<IrohOffer>>,
}

static CONTROL: LazyLock<Control> = LazyLock::new(|| Control {
    wanted: watch::Sender::new(Wanted::default()),
    halt: watch::Sender::new(HaltState::default()),
    down: watch::Sender::new(0),
    active_port: AtomicU16::new(0),
    state: Mutex::new(EndpointSnapshot::default()),
    host_state: watch::Sender::new(HostEndpointStatus::default()),
    active: Mutex::new(None),
    probe_leases: AtomicUsize::new(0),
    reach: watch::Sender::new(Reach::default()),
    offer: watch::Sender::new(None),
});

/// Updates what the unified Iroh endpoint should serve: phones, inbound SSH,
/// outbound SSH, or `None` to stop it completely.
///
/// Holds `CONTROL.state` across updating `CONTROL.wanted`, clearing stale
/// `offer`/`reach`, and transitioning stale `Ready`/`Failed` to `Starting`
/// (following the single lock order `CONTROL.state` -> `CONTROL.wanted` ->
/// `CONTROL.reach`/`CONTROL.offer`), so a concurrent `want()` or `supervise`
/// transition can never wedge `Starting` or overwrite a newer revision's
/// `reach`/`state`. `Off` is never published here — only after
/// `endpoint.shut()` finishes closing sockets.
pub(crate) fn want(core: &Core, needs: Option<EndpointNeeds>) {
    want_with_resolver(core, needs, effective_settings);
}

/// Preserves the last working network `settings` when an edited
/// `connections.toml` fails validation under active runtime overrides, while
/// still applying any `phones`, `ssh_inbound`, or `ssh_outbound` flag changes
/// (for example, turning phones off while host links keep the endpoint up).
fn reconcile_requested_needs<F>(
    active: Option<&EndpointNeeds>,
    is_failed: bool,
    requested: Option<EndpointNeeds>,
    resolve: F,
) -> (
    Option<EndpointNeeds>,
    Option<river_pilot_net::settings::Invalid>,
)
where
    F: Fn(
        &Connections,
    ) -> std::result::Result<ResolvedConnections, river_pilot_net::settings::Invalid>,
{
    let Some(mut requested) = requested else {
        return (None, None);
    };
    if let Some(active) = active.filter(|_| !is_failed)
        && let Err(error) = resolve(&requested.settings)
    {
        requested.settings = active.settings.clone();
        return (Some(requested), Some(error));
    }
    (Some(requested), None)
}

fn want_with_resolver<F>(core: &Core, needs: Option<EndpointNeeds>, resolve: F)
where
    F: Fn(
        &Connections,
    ) -> std::result::Result<ResolvedConnections, river_pilot_net::settings::Invalid>,
{
    let (phones_changed, hosts_changed) = {
        let mut slot = CONTROL.state.lock();
        let active = CONTROL.wanted.borrow().needs.clone();
        let is_failed = matches!(slot.state, EndpointState::Failed { .. });
        let (needs, rejected_error) =
            reconcile_requested_needs(active.as_ref(), is_failed, needs, &resolve);
        if let Some(error) = rejected_error {
            warn!(
                %error,
                "preserving last working Iroh network settings after incompatible connections change under active override"
            );
        }
        let turning_on = needs.is_some();
        let want_phones = needs.as_ref().is_some_and(|n| n.phones);
        let was_phones = slot.phones_serving;
        let mut was_want_phones = false;
        let mut needs_transition = false;
        let mut ssh_affected = needs.as_ref().is_some_and(EndpointNeeds::uses_ssh);
        CONTROL.wanted.send_if_modified(|current| {
            was_want_phones = current.needs.as_ref().is_some_and(|n| n.phones);
            if current.needs == needs {
                return false;
            }
            ssh_affected |= current.needs.as_ref().is_some_and(EndpointNeeds::uses_ssh);
            let same_runtime_endpoint = match (&current.needs, &needs) {
                (Some(old), Some(new))
                    if old.phones == new.phones && old.ssh_inbound == new.ssh_inbound =>
                {
                    let active = CONTROL.active_port.load(Ordering::Acquire);
                    same_runtime_settings_with(&old.settings, &new.settings, active, &resolve)
                }
                _ => false,
            };
            current.needs = needs.clone();
            if !same_runtime_endpoint {
                current.revision = current.revision.wrapping_add(1);
                needs_transition = true;
            }
            true
        });
        if needs_transition {
            CONTROL.offer.send_replace(None);
            clear_reach();
            if slot.state == EndpointState::Off && !turning_on {
                (false, false)
            } else if slot.state == EndpointState::Starting {
                // If phones just turned on while the endpoint was already
                // Starting for host links alone, still notify Settings -> Phones.
                let phones_newly_wanted = want_phones && !was_want_phones;
                #[cfg(all(test, target_os = "linux"))]
                if phones_newly_wanted {
                    STATES.send_replace(EndpointState::Starting);
                }
                (phones_newly_wanted, ssh_affected)
            } else {
                #[cfg(all(test, target_os = "linux"))]
                if want_phones || was_phones {
                    STATES.send_replace(EndpointState::Starting);
                }
                slot.state = EndpointState::Starting;
                CONTROL
                    .host_state
                    .send_replace(HostEndpointStatus::from_endpoint_state(&slot.state));
                (want_phones || was_phones, ssh_affected)
            }
        } else {
            (false, false)
        }
    };
    if phones_changed {
        crate::phones::changed(core);
    }
    if hosts_changed {
        crate::peers::emit_hosts(core);
    }
}

/// Each state the endpoint takes, for the network-namespace tests (Linux's)
/// to wait on rather than poll.
#[cfg(all(test, target_os = "linux"))]
static STATES: LazyLock<watch::Sender<EndpointState>> =
    LazyLock::new(|| watch::Sender::new(EndpointState::Off));

/// The endpoint's states from now, the current one first.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn states() -> watch::Receiver<EndpointState> {
    STATES.subscribe()
}

/// Whether each endpoint started was built to ask the router for a port
/// mapping, for the network-namespace tests (Linux's): the cause behind a
/// router that hears nothing.
#[cfg(all(test, target_os = "linux"))]
static PORT_MAPPING: LazyLock<watch::Sender<Option<bool>>> =
    LazyLock::new(|| watch::Sender::new(None));

/// Whether the last endpoint started maps the router's port, from now: none
/// before one starts.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn port_mapping() -> watch::Receiver<Option<bool>> {
    PORT_MAPPING.subscribe()
}

/// Atomically reads `(effective_state, wanted_revision, endpoint_revision)`
/// for `phones::status` under a single `CONTROL.state` lock so it never
/// observes a torn snapshot across a concurrent `want()` or `supervise`
/// transition. Always reports `Off` when `phones == false`, even while the
/// unified endpoint runs for host links alone.
pub(crate) fn snapshot() -> (EndpointState, u64, u64) {
    let slot = CONTROL.state.lock();
    let wanted = CONTROL.wanted.borrow();
    let want_phones = wanted.needs.as_ref().is_some_and(|n| n.phones);
    if !want_phones {
        if slot.phones_serving {
            return (EndpointState::Starting, wanted.revision, slot.revision);
        }
        return (EndpointState::Off, wanted.revision, wanted.revision);
    }
    let state = if slot.revision != wanted.revision
        || (!slot.phones_serving && slot.state != EndpointState::Off)
    {
        EndpointState::Starting
    } else {
        slot.state.clone()
    };
    (state, wanted.revision, slot.revision)
}

/// Unified endpoint status for host-link RPCs (`host_iroh_status`, `hosts`),
/// reflecting the actual running endpoint regardless of whether phones are on.
pub fn host_endpoint_status() -> HostEndpointStatus {
    let slot = CONTROL.state.lock();
    let wanted = CONTROL.wanted.borrow();
    let effective = if slot.revision != wanted.revision {
        if slot.state == EndpointState::Off && wanted.needs.is_none() {
            EndpointState::Off
        } else {
            EndpointState::Starting
        }
    } else {
        slot.state.clone()
    };
    HostEndpointStatus::from_endpoint_state(&effective)
}

/// In-flight lease over the active unified Iroh endpoint's outbound dialer for
/// `river-pilot/team/1`, participating in `ActiveEndpoint`'s `InFlightGuard`
/// drain and `shutdown` cancellation before `endpoint.shut(close).await`.
pub(crate) struct TeamDialLease {
    pub(crate) dialer: Dialer,
    shutdown: Option<ShutdownSignal>,
    _in_flight: Option<InFlightGuard>,
}

impl TeamDialLease {
    pub(crate) fn standalone(dialer: Dialer) -> Self {
        Self {
            dialer,
            shutdown: None,
            _in_flight: None,
        }
    }

    pub(crate) async fn wait_shutdown(&mut self) {
        match &mut self.shutdown {
            Some(sig) => sig.wait().await,
            None => std::future::pending().await,
        }
    }
}

/// Acquires an in-flight outbound [`TeamDialLease`] for `river-pilot/team/1`,
/// or `None` when the unified endpoint is not running or is shutting down.
pub(crate) fn dialer_for_team() -> Option<TeamDialLease> {
    let active = CONTROL.active.lock().clone()?;
    let in_flight = InFlightGuard::enter(&active);
    if active.is_shutting_down() {
        return None;
    }
    let dialer = active.dialer.lock().clone()?;
    Some(TeamDialLease {
        dialer,
        shutdown: Some(active.shutdown_signal()),
        _in_flight: Some(in_flight),
    })
}

async fn wait_until<T>(limit: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Waits up to `limit` for the unified endpoint to expose an outbound team dialer and Ready info.
pub(crate) async fn wait_for_team_dialer(limit: Duration) -> Option<TeamDialLease> {
    wait_until(limit, || {
        team_endpoint_info().and_then(|_| dialer_for_team())
    })
    .await
}

/// Waits up to `limit` for the unified endpoint to report `(id, relays, addrs)`.
pub(crate) async fn wait_for_team_endpoint_info(
    limit: Duration,
) -> Option<(EndpointId, Vec<String>, Vec<String>)> {
    wait_until(limit, team_endpoint_info).await
}

/// Returns `(endpoint_id, relays, direct_addrs)` for team pairing offers while the
/// unified Iroh endpoint is `Ready`.
pub(crate) fn team_endpoint_info() -> Option<(EndpointId, Vec<String>, Vec<String>)> {
    let slot = CONTROL.state.lock();
    let EndpointState::Ready {
        id, relays, addrs, ..
    } = &slot.state
    else {
        return None;
    };
    Some((
        id.parse().ok()?,
        relays.iter().map(|r| r.url.clone()).collect(),
        addrs.clone(),
    ))
}

/// Whether the unified Iroh endpoint is currently `Ready` with an active
/// outbound dialer.
pub fn is_ready() -> bool {
    let slot = CONTROL.state.lock();
    let wanted = CONTROL.wanted.borrow();
    slot.revision == wanted.revision
        && matches!(slot.state, EndpointState::Ready { .. })
        && CONTROL.active.lock().is_some()
}

/// Waits up to `wait` for the unified Iroh endpoint to become `Ready` (or
/// fail), returning the resulting [`HostEndpointStatus`].
pub async fn wait_for_ready(wait: Duration) -> Result<HostEndpointStatus> {
    let mut rx = CONTROL.host_state.subscribe();
    let waiting = async {
        loop {
            let status = host_endpoint_status();
            match status.state.as_str() {
                "ready" => return Ok(status),
                "failed" => {
                    bail!(
                        "Iroh endpoint failed to start: {}",
                        status.error.as_deref().unwrap_or("unknown error")
                    );
                }
                "off" if CONTROL.wanted.borrow().needs.is_none() => {
                    return Ok(status);
                }
                _ => {}
            }
            if rx.changed().await.is_err() {
                return Ok(host_endpoint_status());
            }
        }
    };
    timeout(wait, waiting).await.map_err(|_| {
        anyhow!(
            "timed out after {}s waiting for Iroh endpoint",
            wait.as_secs()
        )
    })?
}

/// Waits up to `wait` for the unified Iroh endpoint to become `Ready`, and
/// when relays are enabled waits within the same `wait` budget for a home
/// relay to connect (falling back gracefully to the `Ready` status plus any
/// configured custom relay URLs if relays cannot be reached in time).
pub async fn wait_for_ready_with_relay(wait: Duration) -> Result<HostEndpointStatus> {
    let deadline = tokio::time::Instant::now() + wait;
    let mut status = wait_for_ready(wait).await?;
    if status.state != "ready" {
        return Ok(status);
    }
    let configured_relays = CONTROL
        .wanted
        .borrow()
        .needs
        .as_ref()
        .and_then(|n| match effective_settings(&n.settings) {
            Ok(effective) => Some(effective.relays),
            Err(error) => {
                warn!(%error, "invalid Iroh relay environment override while waiting for relay");
                None
            }
        })
        .unwrap_or(river_pilot_net::settings::Relays::None);
    #[cfg(test)]
    let direct_only = DIRECT_ONLY.load(Ordering::SeqCst);
    #[cfg(not(test))]
    let direct_only = false;
    if direct_only || matches!(configured_relays, river_pilot_net::settings::Relays::None) {
        return Ok(status);
    }
    let has_relay = |s: &HostEndpointStatus| {
        s.home_relay.is_some()
            || s.relays
                .iter()
                .any(|r| r.state == RelayConnection::Connected)
    };
    if !has_relay(&status) {
        let mut rx = CONTROL.host_state.subscribe();
        let waiting = async {
            loop {
                let now = host_endpoint_status();
                if now.state != "ready" || has_relay(&now) {
                    return now;
                }
                if rx.changed().await.is_err() {
                    return host_endpoint_status();
                }
            }
        };
        if let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now())
            && let Ok(updated) = timeout(remaining, waiting).await
        {
            status = updated;
        }
    }
    // If relays are configured as custom URLs and none connected in time, still
    // surface the configured URLs so NAT'd `host_iroh_reach` gets usable hints.
    if status.relays.is_empty()
        && let river_pilot_net::settings::Relays::Custom(urls) = configured_relays
    {
        status.relays = urls
            .into_iter()
            .map(|url| RelayState {
                url: url.to_string(),
                state: RelayConnection::Connecting,
                error: None,
            })
            .collect();
    }
    Ok(status)
}

/// Live network path (`direct` or `relayed`) of the warm outbound
/// `river-pilot/link/1` or `river-pilot/ssh/1` QUIC connection to `target`,
/// if currently open.
pub fn ssh_peer_path(target: EndpointId) -> Option<SshPeerPath> {
    CONTROL
        .active
        .lock()
        .as_ref()
        .and_then(|active| active.peer_path(target))
}

/// Evicts any cached warm outbound `river-pilot/link/1` or
/// `river-pilot/ssh/1` QUIC connection for `target`.
pub fn evict_ssh_peer(target: EndpointId) {
    if let Some(active) = CONTROL.active.lock().clone() {
        active.evict(target);
    }
}

/// Closes the cached warm outbound `river-pilot/link/1` QUIC connection to
/// `target`, if any, so the next link stream to it dials afresh: for a link
/// whose connection went silent though QUIC has not yet given up on it.
pub fn evict_link_peer(target: EndpointId) {
    if let Some(active) = CONTROL.active.lock().clone() {
        active.evict_on(target, river_pilot_net::LINK_ALPN);
    }
}

/// Evicts every cached warm outbound `river-pilot/ssh/1` QUIC connection whose peer
/// is not in `keep`.
pub(crate) fn evict_ssh_peers_not_in(keep: &std::collections::HashSet<EndpointId>) {
    if let Some(active) = CONTROL.active.lock().clone() {
        let stale: std::collections::HashSet<EndpointId> = active
            .pool
            .lock()
            .keys()
            .map(|(id, _)| *id)
            .filter(|id| !keep.contains(id))
            .collect();
        for id in stale {
            active.evict(id);
        }
    }
}

async fn active_endpoint_for_ssh() -> Result<Arc<ActiveEndpoint>> {
    let current = CONTROL.active.lock().clone();
    match current {
        Some(active) if !active.is_shutting_down() => Ok(active),
        _ => {
            let status = wait_for_ready(river_pilot_net::endpoint::STEP_DEADLINE).await?;
            if status.state != "ready" {
                bail!("Iroh endpoint is not running (state: {})", status.state);
            }
            CONTROL
                .active
                .lock()
                .clone()
                .filter(|active| !active.is_shutting_down())
                .context("Iroh endpoint is not running")
        }
    }
}

/// Opens a bidirectional `river-pilot/ssh/1` stream to `target` over the daemon's
/// unified Iroh endpoint, reusing a warm pooled QUIC connection when alive and
/// redialing once if a cached connection died.
pub async fn open_ssh_stream(
    target: EndpointId,
    hint_relays: &[RelayUrl],
    hint_addrs: &[SocketAddr],
) -> Result<OpenedSshStream> {
    open_pooled_stream(crate::ssh_iroh::ALPN, target, hint_relays, hint_addrs).await
}

/// Opens a bidirectional `river-pilot/link/1` stream to `target` over the
/// daemon's unified Iroh endpoint: one connection of a link. Every link
/// stream to `target` shares one warm QUIC connection, so a link's control
/// and data connections are two streams of it. A far end that serves no
/// `river-pilot/link/1` fails this with an error
/// [`river_pilot_net::alpn_unserved`] names.
pub async fn open_link_stream(
    target: EndpointId,
    hint_relays: &[RelayUrl],
    hint_addrs: &[SocketAddr],
) -> Result<OpenedSshStream> {
    open_pooled_stream(river_pilot_net::LINK_ALPN, target, hint_relays, hint_addrs).await
}

/// Opens a bidirectional stream to `target` on `alpn`, reusing the warm
/// pooled QUIC connection for that peer and ALPN when alive and redialing
/// once if a cached connection died.
async fn open_pooled_stream(
    alpn: &'static [u8],
    target: EndpointId,
    hint_relays: &[RelayUrl],
    hint_addrs: &[SocketAddr],
) -> Result<OpenedSshStream> {
    let name = String::from_utf8_lossy(alpn);
    let key = (target, alpn);
    let active = active_endpoint_for_ssh().await?;
    // Enter in_flight BEFORE cloning any Connection or Dialer, and re-check
    // shutdown after entering so `begin_shutdown` + `wait_in_flight` can never
    // race past a caller holding a QUIC handle.
    let in_flight = InFlightGuard::enter(&active);
    let mut shutdown = active.shutdown_signal();
    if shutdown.is_triggered() {
        bail!("Iroh endpoint is shutting down");
    }

    let peer_lock = active.peer_lock(key);
    let _peer_guard = tokio::select! {
        biased;
        () = shutdown.wait() => bail!("Iroh endpoint is shutting down"),
        guard = peer_lock.lock() => guard,
    };
    if shutdown.is_triggered() {
        bail!("Iroh endpoint is shutting down");
    }

    // 1. Reuse cached warm QUIC connection if still alive.
    let cached = {
        let pool = active.pool.lock();
        pool.get(&key)
            .filter(|entry| entry.connection.close_reason().is_none())
            .map(|entry| (entry.connection.clone(), entry.path.clone()))
    };
    if let Some((conn, path_rx)) = cached {
        let opened = tokio::select! {
            biased;
            () = shutdown.wait() => bail!("Iroh endpoint is shutting down"),
            res = timeout(river_pilot_net::endpoint::STEP_DEADLINE, conn.open_bi()) => res,
        };
        match opened {
            Ok(Ok((send, recv))) => {
                return Ok(OpenedSshStream {
                    send,
                    recv,
                    path: path_rx.borrow().clone(),
                    shutdown,
                    connection: conn,
                    _unpooled_conn: None,
                    _guard: in_flight,
                });
            }
            Ok(Err(_)) | Err(_) => {
                drop(conn);
                // Connection died or stalled between cache lookup and open_bi:
                // evict once and redial fresh.
                active.evict_on(target, alpn);
            }
        }
    }

    // 2. Dial a fresh QUIC connection on `alpn` and cache it.
    let conn = dial_endpoint(
        &active,
        &mut shutdown,
        alpn,
        &name,
        target,
        hint_relays,
        hint_addrs,
    )
    .await?;

    if shutdown.is_triggered() {
        Close::restarting().apply(&conn);
        bail!("Iroh endpoint is shutting down");
    }

    // Subscribe to path events BEFORE reading the initial path so no path
    // transition is missed.
    let events = conn.path_events();
    let (path_tx, path_rx) = watch::channel(river_pilot_net::paths::current(&conn));
    let weak = conn.weak_handle();
    let mut notify_rx = path_rx.clone();
    let emit_core = active.core.clone();
    let watcher = tokio::spawn(async move {
        let follow = river_pilot_net::paths::follow(events, weak, path_tx);
        let emit = async move {
            while notify_rx.changed().await.is_ok() {
                crate::peers::emit_hosts(&emit_core);
            }
        };
        tokio::select! {
            _ = follow => {}
            _ = emit => {}
        }
    })
    .abort_handle();

    {
        let mut pool = active.pool.lock();
        if active.is_shutting_down() {
            watcher.abort();
            Close::restarting().apply(&conn);
            bail!("Iroh endpoint is shutting down");
        }
        pool.insert(
            key,
            PooledConn {
                connection: conn.clone(),
                path: path_rx.clone(),
                watcher,
            },
        );
    }

    let (send, recv) = open_bi_stream(&conn, &mut shutdown, &name, target).await?;
    Ok(OpenedSshStream {
        send,
        recv,
        path: path_rx.borrow().clone(),
        shutdown,
        connection: conn,
        _unpooled_conn: None,
        _guard: in_flight,
    })
}

async fn dial_endpoint(
    active: &ActiveEndpoint,
    shutdown: &mut ShutdownSignal,
    alpn: &'static [u8],
    name: &str,
    target: EndpointId,
    hint_relays: &[RelayUrl],
    hint_addrs: &[SocketAddr],
) -> Result<river_pilot_net::iroh::endpoint::Connection> {
    let dialer = active
        .dialer
        .lock()
        .clone()
        .context("Iroh endpoint is shutting down")?;
    let mut addr = EndpointAddr::new(target);
    for relay in hint_relays {
        addr = addr.with_relay_url(relay.clone());
    }
    for ip in hint_addrs {
        addr = addr.with_ip_addr(*ip);
    }
    tokio::select! {
        biased;
        () = shutdown.wait() => bail!("Iroh endpoint is shutting down"),
        connected = timeout(
            river_pilot_net::endpoint::STEP_DEADLINE,
            dialer.connect(addr, alpn),
        ) => {
            Ok(connected
                .map_err(|_| anyhow!(
                    "timed out after {}s dialing {} over {name}",
                    river_pilot_net::endpoint::STEP_DEADLINE.as_secs(),
                    target.fmt_short()
                ))??)
        }
    }
}

async fn open_bi_stream(
    conn: &river_pilot_net::iroh::endpoint::Connection,
    shutdown: &mut ShutdownSignal,
    name: &str,
    target: EndpointId,
) -> Result<(
    river_pilot_net::iroh::endpoint::SendStream,
    river_pilot_net::iroh::endpoint::RecvStream,
)> {
    tokio::select! {
        biased;
        () = shutdown.wait() => bail!("Iroh endpoint is shutting down"),
        opened = timeout(river_pilot_net::endpoint::STEP_DEADLINE, conn.open_bi()) => {
            opened
                .map_err(|_| anyhow!(
                    "timed out after {}s opening {name} stream to {}",
                    river_pilot_net::endpoint::STEP_DEADLINE.as_secs(),
                    target.fmt_short()
                ))?
                .with_context(|| format!("opening {name} stream to {}", target.fmt_short()))
        }
    }
}

/// Opens a one-shot unpooled `river-pilot/ssh/1` stream for `host_iroh_probe` and
/// `host_iroh_reach` verification without inserting into `ActiveEndpoint::pool`
/// or `dialing`. Closes the QUIC connection when the returned stream drops.
pub async fn open_ssh_stream_unpooled(
    target: EndpointId,
    hint_relays: &[RelayUrl],
    hint_addrs: &[SocketAddr],
) -> Result<OpenedSshStream> {
    open_unpooled_stream(crate::ssh_iroh::ALPN, target, hint_relays, hint_addrs).await
}

/// Opens a one-shot unpooled `river-pilot/link/1` stream for `host_iroh_probe`,
/// as [`open_ssh_stream_unpooled`] does on `river-pilot/ssh/1`.
pub async fn open_link_stream_unpooled(
    target: EndpointId,
    hint_relays: &[RelayUrl],
    hint_addrs: &[SocketAddr],
) -> Result<OpenedSshStream> {
    open_unpooled_stream(river_pilot_net::LINK_ALPN, target, hint_relays, hint_addrs).await
}

async fn open_unpooled_stream(
    alpn: &'static [u8],
    target: EndpointId,
    hint_relays: &[RelayUrl],
    hint_addrs: &[SocketAddr],
) -> Result<OpenedSshStream> {
    let name = String::from_utf8_lossy(alpn);
    let active = active_endpoint_for_ssh().await?;
    let in_flight = InFlightGuard::enter(&active);
    let mut shutdown = active.shutdown_signal();
    if shutdown.is_triggered() {
        bail!("Iroh endpoint is shutting down");
    }
    let conn = CloseOnDrop(
        dial_endpoint(
            &active,
            &mut shutdown,
            alpn,
            &name,
            target,
            hint_relays,
            hint_addrs,
        )
        .await?,
    );
    if shutdown.is_triggered() {
        bail!("Iroh endpoint is shutting down");
    }
    let path = river_pilot_net::paths::current(&conn.0);
    let (send, recv) = open_bi_stream(&conn.0, &mut shutdown, &name, target).await?;
    Ok(OpenedSshStream {
        send,
        recv,
        path,
        shutdown,
        connection: conn.0.clone(),
        _unpooled_conn: Some(conn),
        _guard: in_flight,
    })
}

/// The endpoint's state, for tests. Never exposes a superseded revision's
/// stale `Ready` or `Failed` state while a newer `want()` is pending.
#[cfg(test)]
pub(crate) fn state() -> EndpointState {
    snapshot().0
}

/// Returns `(endpoint_id, reach)` only while the endpoint is `Ready` for the
/// current wanted settings revision AND serving phones (never while a restart
/// or shutdown is pending or while only host links use the endpoint).
pub(crate) fn ready_for_pairing() -> Option<(String, Reach)> {
    let slot = CONTROL.state.lock();
    let wanted = CONTROL.wanted.borrow();
    if slot.revision != wanted.revision
        || !slot.phones_serving
        || !wanted.needs.as_ref().is_some_and(|n| n.phones)
    {
        return None;
    }
    let EndpointState::Ready { id, .. } = &slot.state else {
        return None;
    };
    Some((id.clone(), CONTROL.reach.borrow().clone()))
}

/// Waits up to `wait` for the endpoint to be `Ready` and serving phones for
/// the latest wanted revision, failing immediately if phones settle to
/// `Failed` or `Off`.
pub(crate) async fn wait_for_pairing_ready(wait: Duration) -> Result<(String, Reach)> {
    let mut host_rx = CONTROL.host_state.subscribe();
    let mut wanted_rx = CONTROL.wanted.subscribe();
    let waiting = async {
        loop {
            if let Some(ready) = ready_for_pairing() {
                return Ok(ready);
            }
            let (state, wanted_rev, slot_rev) = snapshot();
            if slot_rev == wanted_rev {
                match state {
                    EndpointState::Failed { error, .. } => bail!("{error}"),
                    EndpointState::Off => bail!("phones are turned off"),
                    EndpointState::Starting | EndpointState::Ready { .. } => {}
                }
            }
            tokio::select! {
                changed = host_rx.changed() => if changed.is_err() {
                    return ready_for_pairing().context("endpoint stopped");
                },
                changed = wanted_rx.changed() => if changed.is_err() {
                    return ready_for_pairing().context("endpoint stopped");
                },
            }
        }
    };
    timeout(wait, waiting).await.map_err(|_| {
        anyhow!(
            "timed out after {}s waiting for phones connection",
            wait.as_secs()
        )
    })?
}

/// Clears the endpoint's relays, lookup, and direct addresses from `reach`
/// (preserving `wss` and `fallback`, which belong to the `wss://` path and
/// rollback state).
fn clear_reach() {
    CONTROL.reach.send_if_modified(|reach| {
        let changed = !reach.relays.is_empty() || reach.lookup != "none" || !reach.addrs.is_empty();
        reach.relays.clear();
        reach.lookup = "none".into();
        reach.addrs.clear();
        changed
    });
}

/// The offer for the `wss://` welcome, while the endpoint serves.
pub(crate) fn offer() -> Option<IrohOffer> {
    CONTROL.offer.borrow().clone()
}

/// What a welcome tells phones now.
pub(crate) fn reach() -> Reach {
    CONTROL.reach.borrow().clone()
}

/// Tells phones on Iroh, as each is welcomed, where a build of this
/// computer from before Iroh would serve `wss://` after a rollback.
pub(crate) fn set_fallback(fallback: Option<river_pilot_relay_protocol::phone::WssDetails>) {
    CONTROL.reach.send_if_modified(|reach| {
        let changed = reach.fallback != fallback;
        reach.fallback = fallback;
        changed
    });
}

/// Tells phones on Iroh where the `wss://` path is, while it is served.
pub(crate) fn set_wss(wss: Option<river_pilot_relay_protocol::phone::WssDetails>) {
    CONTROL.reach.send_if_modified(|reach| {
        let changed = reach.wss != wss;
        reach.wss = wss;
        changed
    });
}

/// Closes the endpoint with `close`, if one runs or is starting, and keeps it
/// down until [`resume`] is called with the returned [`HaltToken`]. Waits
/// until it is down, at most `wait` when one is given.
pub(crate) async fn halt(close: Close, wait: Option<Duration>) -> HaltToken {
    let mut generation = 0;
    CONTROL.halt.send_modify(|state| {
        state.generation = state.generation.wrapping_add(1);
        state.close = Some(close);
        generation = state.generation;
    });
    let mut down = CONTROL.down.subscribe();
    let settled = down.wait_for(|active| *active == 0);
    match wait {
        Some(wait) => drop(timeout(wait, settled).await),
        None => drop(settled.await),
    }
    HaltToken(generation)
}

/// Records whether `river_pilot_net::log_filter::duplicate_key()` was still set at
/// the instant `resume()` ran; for tests verifying reset clears the flag
/// before resuming the endpoint.
#[cfg(test)]
pub(crate) static DUPLICATE_KEY_AT_RESUME: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Lets the endpoint start again after [`halt`], only if no newer [`halt`]
/// has superseded `token`.
pub(crate) fn resume(token: HaltToken) {
    #[cfg(test)]
    DUPLICATE_KEY_AT_RESUME.store(
        river_pilot_net::log_filter::duplicate_key(),
        std::sync::atomic::Ordering::SeqCst,
    );
    CONTROL.halt.send_if_modified(|state| {
        if state.generation == token.0 && state.close.is_some() {
            state.close = None;
            true
        } else {
            false
        }
    });
}

/// Runs the unified Iroh endpoint for the life of the process: none while
/// phones are off and no host link needs it, one otherwise.
pub(crate) async fn supervise(core: Core) {
    let mut wanted = CONTROL.wanted.subscribe();
    let mut halt = CONTROL.halt.subscribe();
    // Retry state for the current settings revision: `(revision, wait, from_lost)`
    // armed after an endpoint iroh ended (`endpoint.lost()`, `from_lost = true`)
    // or after a transient OS bind error (`AddrInUse` / `AddrNotAvailable`) on
    // startup (`from_lost = false`). A revision change clears it.
    let mut retry_state: Option<(u64, Duration, bool)> = None;
    // Last `(revision, error)` logged at warn level, so consecutive identical
    // bind failures during backoff log once instead of every retry tick.
    let mut logged_failure: Option<(u64, String)> = None;
    loop {
        let wanted_now = wanted.borrow_and_update().clone();
        let halt_state = halt.borrow_and_update().clone();
        let Some(needs) = wanted_now
            .needs
            .clone()
            .filter(|_| halt_state.close.is_none())
        else {
            logged_failure = None;
            set_state_at(&core, wanted_now.revision, false, EndpointState::Off);
            tokio::select! {
                changed = wanted.changed() => if changed.is_err() { return },
                changed = halt.changed() => if changed.is_err() { return },
            }
            continue;
        };
        let mut rev = wanted_now.revision;
        let started_generation = halt_state.generation;
        // Increment active count BEFORE start() so a halt() arriving mid-start()
        // waits until the in-flight bind finishes and shuts down. Dropping this
        // guard clears `offer`, tears down `active`, and decrements the count
        // atomically inside `CONTROL.down`, even if `supervise` is aborted
        // mid-start or mid-serve.
        struct MarkDownOnDrop;
        impl Drop for MarkDownOnDrop {
            fn drop(&mut self) {
                if let Some(active) = CONTROL.active.lock().take() {
                    active.begin_shutdown();
                }
                CONTROL.offer.send_replace(None);
                CONTROL.active_port.store(0, Ordering::Release);
                CONTROL
                    .down
                    .send_modify(|active| *active = active.saturating_sub(1));
            }
        }
        CONTROL.down.send_modify(|active| *active += 1);
        let mark_down = MarkDownOnDrop;
        // Re-check halt after clearing `down` so a halt racing the transition
        // never loads or binds a stale key.
        let after_down = halt.borrow_and_update().clone();
        if after_down.generation != started_generation || after_down.close.is_some() {
            continue;
        }
        let retrying_same_failure = retry_state.as_ref().is_some_and(|(r, _, _)| *r == rev)
            && logged_failure.as_ref().is_some_and(|(r, _)| *r == rev);
        if !retrying_same_failure {
            mark_starting(&core, needs.phones);
        }
        let endpoint = match start(&core, &needs, rev).await {
            Ok(endpoint) => endpoint,
            Err(error) => {
                CONTROL.active_port.store(0, Ordering::Release);
                let current_halt = halt.borrow_and_update().clone();
                if current_halt.generation != started_generation || current_halt.close.is_some() {
                    continue;
                }
                if wanted.borrow_and_update().revision != rev {
                    continue;
                }
                let port_in_use = in_use(&error);
                let transient_bind = retryable_bind_error(&error);
                let error = format!("{error:#}");
                if logged_failure
                    .as_ref()
                    .is_none_or(|(logged_rev, logged_err)| {
                        *logged_rev != rev || *logged_err != error
                    })
                {
                    warn!(
                        port = needs.settings.port,
                        %error,
                        "Iroh endpoint failed to start"
                    );
                    #[cfg(test)]
                    START_FAILURE_WARNINGS.fetch_add(1, Ordering::SeqCst);
                    logged_failure = Some((rev, error.clone()));
                }
                set_state_at(
                    &core,
                    rev,
                    needs.phones,
                    EndpointState::Failed {
                        port: needs.settings.port,
                        error,
                        port_in_use,
                    },
                );
                drop(mark_down);
                // Retry automatically on transient startup bind failures
                // (`AddrInUse` during restart/update handover or
                // `AddrNotAvailable` while an interface is still coming up) and
                // when replacing an endpoint iroh ended. If a subsequent start
                // fails for a non-retryable reason, clear the startup bind
                // retry timer and fail straight away until settings change.
                let retry = match retry_state.filter(|(armed_rev, _, _)| *armed_rev == rev) {
                    Some((_, wait, true)) => Some((wait, true)),
                    Some((_, wait, false)) if transient_bind => Some((wait, false)),
                    None if transient_bind => {
                        retry_state = Some((rev, LOST_RETRY_FIRST, false));
                        Some((LOST_RETRY_FIRST, false))
                    }
                    _ => {
                        retry_state = None;
                        None
                    }
                };
                // A change that leaves the revision as it was, as a host
                // link's probe makes, starts it again at once and keeps the
                // timer for the start after.
                tokio::select! {
                    changed = wanted.changed() => if changed.is_err() { return },
                    changed = halt.changed() => if changed.is_err() { return },
                    () = tokio::time::sleep(retry.map_or_else(Duration::default, |(w, _)| w)), if retry.is_some() => {
                        retry_state = retry.map(|(waited, from_lost)| {
                            (rev, (waited * 2).min(LOST_RETRY_MAX), from_lost)
                        });
                    }
                }
                continue;
            }
        };
        retry_state = None;
        logged_failure = None;
        // If halted or reconfigured while `start()` ran, shut down the
        // just-bound endpoint immediately without entering `serve()` or
        // exposing `Ready`.
        let current_halt = halt.borrow_and_update().clone();
        let wanted_after_start = wanted.borrow_and_update().clone();
        if current_halt.generation != started_generation
            || current_halt.close.is_some()
            || wanted_after_start.revision != rev
        {
            let close = current_halt.close.unwrap_or_else(Close::restarting);
            if let Some(active) = begin_shutdown(&core) {
                active.wait_in_flight(crate::phone_server::DRAIN).await;
            }
            endpoint.shut(close).await;
            continue;
        }
        let effective = wanted_after_start.needs.unwrap_or(needs.clone());
        if effective.team != needs.team
            && !sync_team_protocol_live(&core, &endpoint, needs.team, effective.team)
        {
            if let Some(active) = begin_shutdown(&core) {
                active.wait_in_flight(crate::phone_server::DRAIN).await;
            }
            endpoint.shut(Close::restarting()).await;
            continue;
        }
        let close = tokio::select! {
            // A halt or a change of settings that comes with the loss keeps
            // the close it asked for.
            biased;
            close = serve(
                &core,
                &endpoint,
                effective,
                &mut rev,
                &mut wanted,
                &mut halt,
                started_generation,
            ) => close,
            // Whatever `serve` was in the middle of, the next turn of this
            // loop reads the settings and the halt as they are now.
            () = endpoint.lost() => {
                warn!(
                    id = %endpoint.id().fmt_short(),
                    port = endpoint.port(),
                    "iroh ended the endpoint by itself; starting another"
                );
                Close::restarting()
            }
        };
        // Also when `serve` ended first: what ended the endpoint may keep
        // the next one from starting.
        if endpoint.is_lost() {
            retry_state = Some((rev, LOST_RETRY_FIRST, true));
            logged_failure = None;
        }
        // Immediately drop out of `Ready`, clear stale offer/reach, and drain
        // the outbound dialer + warm SSH pool BEFORE awaiting
        // `endpoint.shut(close).await`, so no caller observes a dying endpoint
        // and no pooled connection keeps the UDP port bound past `shut`.
        let drained = begin_shutdown(&core);
        if let Some(active) = drained {
            active.wait_in_flight(crate::phone_server::DRAIN).await;
        }
        #[cfg(test)]
        {
            let core_key = Arc::as_ptr(&core.state) as usize;
            let gate = SHUT_GATE.lock().remove(&core_key);
            if let Some((reached, go)) = gate {
                reached.notify_one();
                go.notified().await;
            }
        }
        // Returns once its sockets are closed, so the next start can bind
        // the same port at once.
        endpoint.shut(close).await;
        drop(mark_down);
    }
}

/// Ends iroh's endpoint under the one serving, as iroh does by itself when
/// its sockets fail. The returned dialer holds the old UDP port until
/// dropped, so tests can force a real bind failure without racing teardown.
#[cfg(test)]
pub(crate) async fn end_underneath() -> Result<Dialer> {
    let dialer = CONTROL
        .active
        .lock()
        .as_ref()
        .and_then(|active| active.dialer.lock().clone())
        .context("no endpoint is serving")?;
    dialer.end_underneath().await;
    Ok(dialer)
}

/// Resets process-global endpoint control state and test hooks between
/// in-process tests, unblocking any parked test gate first.
#[cfg(test)]
pub(crate) fn reset_for_test() {
    for gate in [&CALL_GATE, &PUSH_GATE, &START_GATE, &PUBLISH_READY_GATE] {
        if let Some((_, resume)) = gate.lock().take() {
            resume.notify_waiters();
        }
    }
    for (_, (_, go)) in SHUT_GATE.lock().drain() {
        go.notify_waiters();
    }
    CALLS_STARTED.store(0, Ordering::SeqCst);
    CALLS_SKIPPED.store(0, Ordering::SeqCst);
    CALLS_FAILED.store(0, Ordering::SeqCst);
    ANSWERS_DROPPED.store(0, Ordering::SeqCst);
    START_FAILURE_WARNINGS.store(0, Ordering::SeqCst);
    START_ATTEMPTS.store(0, Ordering::SeqCst);
    DIRECT_ONLY.store(false, Ordering::SeqCst);
    DUPLICATE_KEY_AT_RESUME.store(false, Ordering::SeqCst);
    *TEST_RELAY_ROOT.lock() = None;
    crate::phones_live_tests::reset_ports();
    CONTROL.probe_leases.store(0, Ordering::SeqCst);
    if let Some(active) = CONTROL.active.lock().take() {
        active.begin_shutdown();
    }

    {
        let mut slot = CONTROL.state.lock();
        CONTROL.wanted.send_replace(Wanted::default());
        CONTROL.active_port.store(0, Ordering::Release);
        *slot = EndpointSnapshot::default();
        CONTROL
            .host_state
            .send_replace(HostEndpointStatus::default());
        CONTROL.reach.send_replace(Reach::default());
        CONTROL.offer.send_replace(None);
    }
    CONTROL.halt.send_modify(|state| {
        state.generation = state.generation.wrapping_add(1);
        state.close = None;
    });
    #[cfg(target_os = "linux")]
    {
        STATES.send_replace(EndpointState::Off);
        PORT_MAPPING.send_replace(None);
    }
}

/// Takes the endpoint's direct addresses into what phones are told: true
/// when they changed, so connected phones hear the new ones.
pub(crate) fn note_addrs(reach: &mut Reach, direct: &[String]) -> bool {
    if reach.addrs == direct {
        return false;
    }
    reach.addrs = direct.to_vec();
    true
}

/// Holds each call from a phone before it starts, for a test of what may
/// still start once its phone is gone.
#[cfg(test)]
pub(crate) static CALL_GATE: parking_lot::Mutex<
    Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
> = parking_lot::Mutex::new(None);
/// Holds the push of new settings to connected phones before it starts,
/// for a test of a halt (a reset, say) that comes while phones are told.
#[cfg(test)]
pub(crate) static PUSH_GATE: parking_lot::Mutex<
    Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
> = parking_lot::Mutex::new(None);
#[cfg(test)]
type Gate = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

/// Holds `supervise` right before `endpoint.shut(close).await` (keyed by
/// `Arc::as_ptr(&core.state) as usize` so concurrent tests never collide), for
/// testing that state and pairing hints leave `Ready` before `shut()` runs.
#[cfg(test)]
pub(crate) static SHUT_GATE: LazyLock<parking_lot::Mutex<std::collections::HashMap<usize, Gate>>> =
    LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

/// Holds `start()` right after loading the key from disk, before binding
/// the endpoint, for a test of `phone_reset` arriving mid-start.
#[cfg(test)]
pub(crate) static START_GATE: parking_lot::Mutex<
    Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
> = parking_lot::Mutex::new(None);
/// Holds `serve()` right before `publish_ready()`, for testing that
/// `CONTROL.active` (outbound dialer) never becomes visible before `Ready`.
#[cfg(test)]
pub(crate) static PUBLISH_READY_GATE: parking_lot::Mutex<
    Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
> = parking_lot::Mutex::new(None);
/// Calls from phones that started, and that did not as their phone was gone.
#[cfg(test)]
pub(crate) static CALLS_STARTED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static CALLS_SKIPPED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
/// Calls from phones whose answer was an error.
#[cfg(test)]
pub(crate) static CALLS_FAILED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
/// Answers dropped because their phone's session had ended.
#[cfg(test)]
pub(crate) static ANSWERS_DROPPED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
/// Startup bind-failure warnings emitted by `supervise`.
#[cfg(test)]
pub(crate) static START_FAILURE_WARNINGS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
/// Total invocations of `start()`, incremented before key loading so tests can
/// observe non-retryable startup failures that return before `START_GATE`.
#[cfg(test)]
pub(crate) static START_ATTEMPTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Builds every endpoint with no relay and no lookup, whatever the settings
/// say, so a test of settings that name n0's never reaches them.
#[cfg(test)]
pub(crate) static DIRECT_ONLY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// A test relay's certificate (DER), trusted beside the public roots, for
/// the network-namespace tests' own relay.
#[cfg(test)]
pub(crate) static TEST_RELAY_ROOT: parking_lot::Mutex<Option<Vec<u8>>> =
    parking_lot::Mutex::new(None);

/// Computes the `(relays, lookup)` control update to push to connected phones
/// when saved `connections.toml` changes, or `Ok(None)` if effective reach is
/// unchanged. Returns `Err` when `new_settings` is incompatible with active
/// runtime overrides so callers refuse to broadcast unstartable settings and
/// preserve the last working discovery configuration.
fn settings_push_for_change<F>(
    old_settings: &Connections,
    new_settings: &Connections,
    resolve: F,
) -> std::result::Result<Option<(Vec<String>, String)>, river_pilot_net::settings::Invalid>
where
    F: Fn(
        &Connections,
    ) -> std::result::Result<ResolvedConnections, river_pilot_net::settings::Invalid>,
{
    let old_effective = resolve(old_settings)?;
    let new_effective = resolve(new_settings)?;
    let (relays, lookup) = (relays_of(&new_effective), lookup_of(&new_effective));
    if relays != relays_of(&old_effective) || lookup != lookup_of(&old_effective) {
        Ok(Some((relays, lookup)))
    } else {
        Ok(None)
    }
}

fn effective_settings(
    settings: &Connections,
) -> std::result::Result<ResolvedConnections, river_pilot_net::settings::Invalid> {
    #[cfg(test)]
    if DIRECT_ONLY.load(Ordering::SeqCst) {
        return Ok(ResolvedConnections {
            relays: river_pilot_net::settings::Relays::None,
            lookup: Lookup::None,
            extra_pkarr_publishers: Vec::new(),
        });
    }
    settings.resolve_env()
}

fn build_phone_protocol(core: &Core) -> Arc<PhoneProtocol> {
    let host = crate::phones::host_info(core);
    PhoneProtocol::new(
        core.clone(),
        crate::phones::offers(),
        crate::phones::transports(),
        crate::phones::lines(),
        host.clone(),
        CONTROL.reach.subscribe(),
        Arc::new(Served {
            core: core.clone(),
            feed: core.state.phone_feed.clone(),
            host,
        }),
    )
}

async fn save_picked_port(core: &Core, settings: &Connections, bound: u16, revision: u64) {
    let Some(port) = settings.port_to_save(bound) else {
        return;
    };
    if CONTROL.wanted.borrow().revision != revision {
        return;
    }
    let (core, expected) = (core.clone(), settings.clone());
    #[cfg(test)]
    let _write = crate::phones::enter_background_write();
    let res = tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        let _write = _write;
        crate::config::patch_where_sync(
            &core,
            serde_json::json!({"connections": {"port": port}}),
            |config| {
                #[cfg(test)]
                if !crate::phones::phone_test_owns(&core) {
                    return false;
                }
                config.connections.as_ref() == Some(&expected)
            },
        )
    })
    .await
    .context("joining port save")
    .and_then(|r| r);
    if let Err(error) = res {
        warn!(port, error = %format!("{error:#}"), "saving the phones' port");
    }
}

fn set_phone_reach(effective: &ResolvedConnections, addrs: Vec<String>, revision: u64) -> bool {
    let _slot = CONTROL.state.lock();
    if CONTROL.wanted.borrow().revision != revision {
        return false;
    }
    CONTROL.reach.send_modify(|reach| {
        reach.relays = relays_of(effective);
        reach.lookup = lookup_of(effective);
        reach.addrs = addrs;
    });
    true
}

fn same_runtime_settings(old: &Connections, new: &Connections, active_port: u16) -> bool {
    same_runtime_settings_with(old, new, active_port, effective_settings)
}

fn same_runtime_settings_with<F>(
    old: &Connections,
    new: &Connections,
    active_port: u16,
    resolve: F,
) -> bool
where
    F: Fn(
        &Connections,
    ) -> std::result::Result<ResolvedConnections, river_pilot_net::settings::Invalid>,
{
    let same_port =
        new.port == old.port || (old.port == 0 && active_port != 0 && new.port == active_port);
    let same_network = match (resolve(old), resolve(new)) {
        (Ok(old_eff), Ok(new_eff)) => old_eff == new_eff,
        _ => old.relays == new.relays && old.lookup == new.lookup,
    };
    same_network && old.listen == new.listen && same_port && old.port_mapping == new.port_mapping
}

fn can_add_phones_live(old: &EndpointNeeds, new: &EndpointNeeds, bound_port: u16) -> bool {
    !old.phones
        && new.phones
        && old.ssh_inbound == new.ssh_inbound
        && same_runtime_settings(&old.settings, &new.settings, bound_port)
}

/// Binds the unified endpoint for `needs` at `revision`, with this daemon's
/// key, registering `river-pilot/phone/1` ONLY when `needs.phones`, and
/// `river-pilot/ssh/1` and `river-pilot/link/1` ONLY when `needs.ssh_inbound`.
async fn start(core: &Core, needs: &EndpointNeeds, revision: u64) -> Result<Endpoint> {
    #[cfg(test)]
    START_ATTEMPTS.fetch_add(1, Ordering::SeqCst);
    let settings = &needs.settings;
    let effective =
        effective_settings(settings).context("invalid Iroh relay environment override")?;
    let root = core.state.root.clone();
    let this_host = core.state.store.lock().host.clone();
    let key =
        tokio::task::spawn_blocking(move || crate::iroh_key::load_or_create(&root, &this_host))
            .await
            .context("joining the connection key")??;
    let secret_key = SecretKey::from_bytes(key.bytes());
    drop(key);
    #[cfg(test)]
    {
        let gate = START_GATE.lock().take();
        if let Some((reached, go)) = gate {
            reached.notify_one();
            go.notified().await;
        }
    }
    let mut options = Options::new(settings.clone(), secret_key).resolved(effective.clone());
    if needs.phones {
        set_phone_reach(&effective, Vec::new(), revision);
        options = options.protocol(build_phone_protocol(core));
    }
    if needs.ssh_inbound {
        let ssh_protocol = SshProtocol::new(crate::ssh_iroh::allowed(), crate::ssh_iroh::lines());
        options = options.protocol(ssh_protocol);
        // Native links go to this daemon's own control socket, read as each
        // arrives: the daemon names it as it starts, alongside this endpoint.
        let state = Arc::downgrade(&core.state);
        options = options.protocol(LinkProtocol::new(
            crate::ssh_iroh::allowed(),
            crate::ssh_iroh::link_lines(),
            move || state.upgrade()?.control_socket.lock().clone(),
        ));
    }
    if needs.team {
        options = options.protocol(crate::team_sharing::TeamProtocol::for_core(core));
        crate::team_sharing::ensure_reply_outbox_worker(core);
        crate::team_sharing::sync_directory_reconcile_worker(core);
    }
    #[cfg(test)]
    let options = match TEST_RELAY_ROOT.lock().clone() {
        Some(root) => options.trust_test_root(root),
        None => options,
    };
    #[cfg(test)]
    crate::phones_live_tests::release_udp(settings.port);
    let endpoint = Endpoint::bind(options).await?;
    {
        let _slot = CONTROL.state.lock();
        if CONTROL.wanted.borrow().revision == revision {
            CONTROL
                .active_port
                .store(endpoint.port(), Ordering::Release);
        }
    }
    #[cfg(all(test, target_os = "linux"))]
    PORT_MAPPING.send_replace(Some(endpoint.maps_router_port()));
    // Only persist a freshly picked port into `connections.toml` when phones
    // are on, so host-link-only usage leaves fresh installs without
    // `connections.toml` untouched.
    if needs.phones {
        save_picked_port(core, settings, endpoint.port(), revision).await;
    }
    Ok(endpoint)
}

fn sync_team_protocol_live(
    core: &Core,
    endpoint: &Endpoint,
    was_team: bool,
    want_team: bool,
) -> bool {
    if !was_team && want_team {
        if let Err(error) = endpoint.add_protocol(crate::team_sharing::TeamProtocol::for_core(core))
        {
            warn!(error = %format!("{error:#}"), "adding TeamProtocol live failed; restarting endpoint");
            return false;
        }
        crate::team_sharing::ensure_reply_outbox_worker(core);
        crate::team_sharing::sync_directory_reconcile_worker(core);
    } else if was_team && !want_team {
        let close = Close::new(
            CloseCode::TEAM_OFF,
            "Team sharing was turned off on this computer",
        );
        endpoint.remove_protocol(crate::team_sharing::TEAM_ALPN, close.clone());
        crate::team_sharing::shared_lines(&core.state.root).revoke_all(&close);
        crate::team_sharing::clear_outbound_pool(&core.state.root);
        crate::team_sharing::stop_directory_reconcile_workers_for_root(&core.state.root);
    } else if want_team {
        crate::team_sharing::sync_directory_reconcile_worker(core);
    }
    true
}

/// Handles a `wanted` change observed while serving `needs` at `revision`:
/// returns `None` when the running endpoint stays up (same revision, live
/// `river-pilot/team/1` add/remove, or adding `PhoneProtocol` live with
/// unchanged network settings), or `Some(close)` to restart or stop it.
#[expect(
    clippy::too_many_arguments,
    reason = "one wanted transition's live endpoint context"
)]
async fn handle_wanted_change(
    core: &Core,
    endpoint: &Endpoint,
    now: Wanted,
    revision: &mut u64,
    needs: &mut EndpointNeeds,
    direct_addrs: impl FnOnce() -> Vec<String>,
    halt: &mut watch::Receiver<HaltState>,
    started_generation: u64,
) -> Option<Close> {
    let Some(now_needs) = now.needs else {
        if needs.team {
            let close = Close::new(
                CloseCode::TEAM_OFF,
                "Team sharing was turned off on this computer",
            );
            crate::team_sharing::shared_lines(&core.state.root).revoke_all(&close);
            crate::team_sharing::clear_outbound_pool(&core.state.root);
            crate::team_sharing::stop_directory_reconcile_workers_for_root(&core.state.root);
        }
        return Some(if needs.phones {
            Close::new(
                CloseCode::PHONES_OFF,
                "Phones were turned off on this River Pilot",
            )
        } else if needs.team && !needs.uses_ssh() {
            Close::new(
                CloseCode::TEAM_OFF,
                "Team sharing was turned off on this computer",
            )
        } else {
            Close::restarting()
        });
    };
    // Same revision (e.g. picked port saved, ssh_outbound toggled, or
    // `river-pilot/team/1` mounted/unmounted live): keep active phone/link
    // connections untouched with zero endpoint restart.
    if now.revision == *revision {
        if !sync_team_protocol_live(core, endpoint, needs.team, now_needs.team) {
            return Some(Close::restarting());
        }
        *needs = now_needs;
        return None;
    }
    // Adding `river-pilot/phone/1` to an already-running host-link/team endpoint
    // with unchanged network settings: register `PhoneProtocol` live via
    // `set_alpns` so active host links and team sessions never drop.
    if can_add_phones_live(needs, &now_needs, endpoint.port()) {
        let state = halt.borrow_and_update().clone();
        if state.close.is_some() || state.generation != started_generation {
            return Some(state.close.unwrap_or_else(Close::restarting));
        }
        let Ok(effective) = effective_settings(&now_needs.settings) else {
            return Some(Close::restarting());
        };
        if !set_phone_reach(&effective, direct_addrs(), now.revision) {
            return None;
        }
        if let Err(error) = endpoint.add_protocol(build_phone_protocol(core)) {
            warn!(error = %format!("{error:#}"), "adding PhoneProtocol live failed; restarting endpoint");
            return Some(Close::restarting());
        }
        if !sync_team_protocol_live(core, endpoint, needs.team, now_needs.team) {
            return Some(Close::restarting());
        }
        *revision = now.revision;
        *needs = now_needs;
        save_picked_port(core, &needs.settings, endpoint.port(), *revision).await;
        let state = halt.borrow_and_update().clone();
        if state.close.is_some() || state.generation != started_generation {
            return Some(state.close.unwrap_or_else(Close::restarting));
        }
        return None;
    }
    // Phones turning off while host links keep the endpoint running: tell
    // connected phones PHONES_OFF (4004) explicitly, then restart the
    // endpoint without `PhoneProtocol` so `river-pilot/ssh/1` peers see RESTARTING.
    if needs.phones && !now_needs.phones {
        crate::phones::lines().hang_up_all(&Close::new(
            CloseCode::PHONES_OFF,
            "Phones were turned off on this River Pilot",
        ));
        return Some(Close::restarting());
    }
    // Phones hear new relays or lookup before the switch, then come back to
    // the new endpoint at once. Incompatible edits while running are rejected
    // up front in `want()` before clearing `CONTROL.reach`; if an invalid
    // resolution ever reaches this path anyway, skip broadcasting broken
    // settings and fall through to `Close::restarting()` so `serve` never
    // spins on an unapplied revision.
    if needs.phones && now_needs.phones {
        match settings_push_for_change(&needs.settings, &now_needs.settings, effective_settings) {
            Ok(Some((relays, lookup))) => {
                let told = river_pilot_relay_protocol::phone::DaemonControl::Settings {
                    relays,
                    lookup,
                    addrs: direct_addrs(),
                };
                let push = async {
                    #[cfg(test)]
                    {
                        let gate = PUSH_GATE.lock().clone();
                        if let Some((reached, resume)) = gate {
                            reached.notify_one();
                            resume.notified().await;
                        }
                    }
                    crate::phones::lines()
                        .tell_all_then_close(&told, &Close::restarting())
                        .await;
                };
                tokio::pin!(push);
                // A halt while phones are told (a reset, an unpair of every phone)
                // ends the wait and closes with its own reason: the phones still
                // connected hear that, not a restart's.
                loop {
                    tokio::select! {
                        biased;
                        changed = halt.changed() => {
                            let state = halt.borrow_and_update().clone();
                            match changed {
                                Ok(()) if state.close.is_some() || state.generation != started_generation => {
                                    return Some(state.close.unwrap_or_else(Close::restarting));
                                }
                                Ok(()) => {}
                                Err(_) => return Some(Close::restarting()),
                            }
                        }
                        () = &mut push => break,
                    }
                }
            }
            Ok(None) => {}
            Err(error) => {
                warn!(
                    %error,
                    "refusing to broadcast incompatible Iroh settings to phones; restarting to surface config error"
                );
            }
        }
    }
    // A halt that came as the push ended.
    let state = halt.borrow_and_update().clone();
    if state.close.is_some() || state.generation != started_generation {
        return Some(state.close.unwrap_or_else(Close::restarting));
    }
    Some(Close::restarting())
}

/// The first wait before starting again after a start failed while
/// replacing an endpoint iroh ended ([`Endpoint::lost`]); each wait after it
/// is twice as long, up to [`LOST_RETRY_MAX`], until one starts or the
/// settings' revision changes.
const LOST_RETRY_FIRST: Duration = Duration::from_millis(250);
const LOST_RETRY_MAX: Duration = Duration::from_secs(30);

/// Serves until the settings/protocols change, nothing needs the endpoint, or
/// a halt arrives: returns what the endpoint closes with.
async fn serve(
    core: &Core,
    endpoint: &Endpoint,
    mut needs: EndpointNeeds,
    revision: &mut u64,
    wanted: &mut watch::Receiver<Wanted>,
    halt: &mut watch::Receiver<HaltState>,
    started_generation: u64,
) -> Close {
    let id = endpoint.id().to_string();
    let port = endpoint.port();
    let missing: Vec<String> = endpoint
        .missing_sockets()
        .iter()
        .map(ToString::to_string)
        .collect();
    let mut pending_active = Some(ActiveEndpoint::new(core.clone(), endpoint.dialer()));
    let mut addrs = endpoint.addr_changes();
    let mut relay_status = endpoint.relay_status();
    let mut reports = endpoint.net_report();
    let (mut relays_followed, mut reports_followed) = (true, true);
    // Said once as the endpoint first becomes ready, and again if phones are
    // added live onto a running host-link endpoint.
    let (mut announced, mut announced_phones) = (false, false);
    let mut last_team_relays: Vec<String> = Vec::new();
    loop {
        while wanted.borrow().revision != *revision {
            let now = wanted.borrow_and_update().clone();
            if let Some(close) = handle_wanted_change(
                core,
                endpoint,
                now,
                revision,
                &mut needs,
                || addrs.get().ip_addrs().map(ToString::to_string).collect(),
                halt,
                started_generation,
            )
            .await
            {
                return close;
            }
        }
        let addr = addrs.get();
        let relays = relay_states(&relay_status.get());
        let network = network_of(reports.get().as_ref());
        let direct: Vec<String> = addr.ip_addrs().map(ToString::to_string).collect();
        let home_relay = addr.relay_urls().next().map(ToString::to_string);
        #[cfg(test)]
        {
            let gate = PUBLISH_READY_GATE.lock().take();
            if let Some((reached, go)) = gate {
                reached.notify_one();
                go.notified().await;
            }
        }
        let published = publish_ready(
            core,
            *revision,
            needs.phones,
            needs.uses_ssh(),
            needs.team,
            &id,
            direct,
            EndpointState::Ready {
                id: id.clone(),
                port,
                home_relay,
                addrs: addr.ip_addrs().map(ToString::to_string).collect(),
                missing: missing.clone(),
                relays,
                network,
            },
            &mut pending_active,
            &mut last_team_relays,
        );
        if published {
            if needs.phones && !announced_phones {
                info!(id = %endpoint.id().fmt_short(), port, "phones may connect over Iroh");
                announced_phones = true;
            } else if !announced && !needs.phones {
                info!(
                    id = %endpoint.id().fmt_short(),
                    port,
                    ssh_inbound = needs.ssh_inbound,
                    ssh_outbound = needs.ssh_outbound,
                    "host links Iroh endpoint ready"
                );
            }
            if !announced {
                if needs.uses_ssh() {
                    crate::peers::heal_iroh_fallbacks(core);
                }
                announced = true;
            }
        }
        // Every arm is a change iroh reports: no timer reads them.
        tokio::select! {
            updated = addrs.updated() => {
                if updated.is_err() {
                    return Close::restarting();
                }
            }
            // These end only once the endpoint is dropped; till then each
            // change is read.
            updated = relay_status.updated(), if relays_followed => {
                relays_followed = updated.is_ok();
            }
            updated = reports.updated(), if reports_followed => {
                reports_followed = updated.is_ok();
            }
            changed = halt.changed() => {
                let state = halt.borrow_and_update().clone();
                match changed {
                    Ok(()) if state.close.is_some() || state.generation != started_generation => {
                        return state.close.unwrap_or_else(Close::restarting);
                    }
                    Ok(()) => {}
                    Err(_) => return Close::restarting(),
                }
            }
            changed = wanted.changed() => {
                if changed.is_err() {
                    return Close::restarting();
                }
                let now = wanted.borrow_and_update().clone();
                if let Some(close) = handle_wanted_change(
                    core,
                    endpoint,
                    now,
                    revision,
                    &mut needs,
                    || addrs.get().ip_addrs().map(ToString::to_string).collect(),
                    halt,
                    started_generation,
                )
                .await
                {
                    return close;
                }
            }
        }
    }
}

/// The relay URLs `effective` uses, as phones are told them.
fn relays_of(effective: &ResolvedConnections) -> Vec<String> {
    effective
        .relays
        .urls()
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// The lookup `effective` uses, as phones are told it.
fn lookup_of(effective: &ResolvedConnections) -> String {
    match &effective.lookup {
        Lookup::Public => "public".into(),
        Lookup::None => "none".into(),
        Lookup::Custom(url) => url.to_string(),
    }
}

fn publish_offer(id: &str) {
    let reach = CONTROL.reach.borrow().clone();
    let offer = IrohOffer {
        endpoint: id.to_owned(),
        relays: reach.relays,
        lookup: reach.lookup,
        addrs: reach.addrs,
    };
    CONTROL.offer.send_if_modified(|current| {
        let changed = current.as_ref() != Some(&offer);
        *current = Some(offer);
        changed
    });
}

/// Atomically tears down the active outbound dialer/pool, clears
/// `offer`/`reach`, resets `active_port`, and moves `CONTROL.state` out of
/// `Ready`/`Failed` to `Starting` before `endpoint.shut(close).await` (under
/// `CONTROL.state` lock).
fn begin_shutdown(core: &Core) -> Option<Arc<ActiveEndpoint>> {
    let (active, phones_changed, hosts_changed) = {
        let mut current = CONTROL.state.lock();
        let active = CONTROL.active.lock().take();
        let was_phones = current.phones_serving;
        CONTROL.offer.send_replace(None);
        clear_reach();
        CONTROL.active_port.store(0, Ordering::Release);
        let changed = if current.state == EndpointState::Starting {
            false
        } else {
            #[cfg(all(test, target_os = "linux"))]
            if was_phones {
                STATES.send_replace(EndpointState::Starting);
            }
            current.state = EndpointState::Starting;
            CONTROL
                .host_state
                .send_replace(HostEndpointStatus::from_endpoint_state(&current.state));
            true
        };
        (active, changed && was_phones, changed)
    };
    if let Some(active) = &active {
        active.begin_shutdown();
    }
    crate::team_sharing::clear_outbound_pool(&core.state.root);
    if phones_changed {
        crate::phones::changed(core);
    }
    if hosts_changed {
        crate::peers::emit_hosts(core);
    }
    active
}

fn maybe_wake_directory_reconcile_on_relays(
    core: &Core,
    relays: &[String],
    last_team_relays: &mut Vec<String>,
) -> bool {
    if relays.is_empty() || relays == last_team_relays.as_slice() {
        return false;
    }
    *last_team_relays = relays.to_vec();
    crate::team_sharing::request_directory_reconcile(core);
    true
}

#[cfg(test)]
pub(crate) fn test_publish_team_ready_relays(
    core: &Core,
    needs_team: bool,
    relays: &[&str],
    last_team_relays: &mut Vec<String>,
) -> bool {
    let revision = CONTROL.wanted.borrow().revision;
    let id = river_pilot_net::SecretKey::generate().public().to_string();
    let mut pending_active = None;
    publish_ready(
        core,
        revision,
        false,
        false,
        needs_team,
        &id,
        Vec::new(),
        EndpointState::Ready {
            id: id.clone(),
            port: 0,
            home_relay: relays.first().map(|u| (*u).to_owned()),
            addrs: Vec::new(),
            missing: Vec::new(),
            relays: relays
                .iter()
                .map(|u| RelayState {
                    url: (*u).to_owned(),
                    state: RelayConnection::Connected,
                    error: None,
                })
                .collect(),
            network: None,
        },
        &mut pending_active,
        last_team_relays,
    )
}

/// Atomically publishes `reach` direct addresses, the `wss://` `offer` (only
/// when `phones_serving`), `EndpointState::Ready`, and (on first ready
/// publication) `CONTROL.active` under `CONTROL.state` only if `revision` is
/// still the current `CONTROL.wanted` revision. Returns `true` when published.
#[expect(
    clippy::too_many_arguments,
    reason = "single atomic Ready + active dialer publication under CONTROL.state"
)]
fn publish_ready(
    core: &Core,
    revision: u64,
    phones_serving: bool,
    uses_ssh: bool,
    needs_team: bool,
    id: &str,
    direct: Vec<String>,
    state: EndpointState,
    pending_active: &mut Option<Arc<ActiveEndpoint>>,
    last_team_relays: &mut Vec<String>,
) -> bool {
    let (published, phones_changed, hosts_changed) = {
        let mut current = CONTROL.state.lock();
        if CONTROL.wanted.borrow().revision != revision {
            return false;
        }
        let was_phones = current.phones_serving;
        if phones_serving {
            CONTROL
                .reach
                .send_if_modified(|reach| note_addrs(reach, &direct));
            publish_offer(id);
        } else {
            CONTROL.offer.send_replace(None);
            clear_reach();
        }
        let changed = if current.revision == revision
            && current.phones_serving == phones_serving
            && current.state == state
        {
            if let Some(active) = pending_active.take() {
                *CONTROL.active.lock() = Some(active);
            }
            false
        } else {
            #[cfg(all(test, target_os = "linux"))]
            if phones_serving {
                STATES.send_replace(state.clone());
            } else if was_phones {
                STATES.send_replace(EndpointState::Off);
            }
            current.revision = revision;
            current.phones_serving = phones_serving;
            current.state = state;
            // Publish `CONTROL.active` after `current.state = Ready` and before
            // waking `CONTROL.host_state` waiters, all under `CONTROL.state`,
            // so callers never observe a dialer while `Starting` nor `Ready`
            // without a dialer.
            if let Some(active) = pending_active.take() {
                *CONTROL.active.lock() = Some(active);
            }
            CONTROL
                .host_state
                .send_replace(HostEndpointStatus::from_endpoint_state(&current.state));
            true
        };
        (
            true,
            changed && (phones_serving || was_phones),
            changed && uses_ssh,
        )
    };
    if phones_changed {
        crate::phones::changed(core);
    }
    if hosts_changed {
        crate::peers::emit_hosts(core);
    }
    if needs_team {
        let team_relays = crate::team_sharing::current_team_relays();
        maybe_wake_directory_reconcile_on_relays(core, &team_relays, last_team_relays);
    } else {
        last_team_relays.clear();
    }
    published
}

/// Transitions `CONTROL.state` to `Starting` without advancing the applied
/// revision, used while starting an endpoint.
fn mark_starting(core: &Core, phones_starting: bool) {
    let phones_changed = {
        let mut current = CONTROL.state.lock();
        let was_phones = current.phones_serving;
        if current.state == EndpointState::Starting {
            false
        } else {
            #[cfg(all(test, target_os = "linux"))]
            if phones_starting || was_phones {
                STATES.send_replace(EndpointState::Starting);
            }
            current.state = EndpointState::Starting;
            CONTROL
                .host_state
                .send_replace(HostEndpointStatus::from_endpoint_state(&current.state));
            phones_starting || was_phones
        }
    };
    if phones_changed {
        crate::phones::changed(core);
    }
}

/// Records `state` as the outcome of `revision`, ignoring stale updates from
/// an earlier revision superseded by a newer [`want`].
fn set_state_at(core: &Core, revision: u64, phones_serving: bool, state: EndpointState) {
    let (phones_changed, hosts_changed) = {
        let mut current = CONTROL.state.lock();
        let wanted = CONTROL.wanted.borrow();
        if wanted.revision != revision {
            return;
        }
        let want_phones = wanted.needs.as_ref().is_some_and(|n| n.phones);
        let was_phones = current.phones_serving;
        let changed = if current.revision == revision
            && current.phones_serving == phones_serving
            && current.state == state
        {
            false
        } else {
            #[cfg(all(test, target_os = "linux"))]
            if phones_serving || was_phones || want_phones || state == EndpointState::Off {
                STATES.send_replace(if phones_serving {
                    state.clone()
                } else {
                    EndpointState::Off
                });
            }
            current.revision = revision;
            current.phones_serving = phones_serving;
            current.state = state;
            CONTROL
                .host_state
                .send_replace(HostEndpointStatus::from_endpoint_state(&current.state));
            true
        };
        (
            changed && (phones_serving || was_phones || want_phones),
            changed,
        )
    };
    if phones_changed {
        crate::phones::changed(core);
    }
    if hosts_changed {
        crate::peers::emit_hosts(core);
    }
}

/// Whether `error` says the port is taken.
fn in_use(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::AddrInUse)
            || cause.to_string().to_ascii_lowercase().contains("in use")
    })
}

/// Whether `error` is a transient OS bind error (`AddrInUse` or
/// `AddrNotAvailable`) that warrants automatic exponential retry on startup.
pub(crate) fn retryable_bind_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::AddrInUse | std::io::ErrorKind::AddrNotAvailable
            )
        })
    })
}

/// Serves welcomed phones: the calls and feed the `wss://` path serves.
struct Served {
    core: Core,
    feed: Arc<Feed>,
    host: HostInfo,
}

impl Sessions for Served {
    fn serve(
        &self,
        session: PhoneSession,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        Box::pin(serve_session(
            self.core.clone(),
            self.feed.clone(),
            self.host.clone(),
            session,
        ))
    }
}

/// Serves one welcomed phone until its connection ends, it falls behind,
/// or it stops taking frames. Its frames are read by one task, so a frame
/// is never cut short; what goes to the phone is queued, as on `wss://`.
async fn serve_session(core: Core, feed: Arc<Feed>, host: HostInfo, mut session: PhoneSession) {
    let device = session.phone.id.clone();
    let connection = session.connection.clone();
    let quic = connection.connection().clone();
    let sender = session.sender();
    let (tx, mut rx) = mpsc::channel::<String>(crate::phone_server::QUEUE);
    let initial_hosts = crate::remote_control::advertised_hosts(&core, &host, false);
    let subscription = {
        let (core, feed, tx, own, initial) = (
            core.clone(),
            feed.clone(),
            tx.clone(),
            host.clone(),
            initial_hosts.clone(),
        );
        tokio::task::spawn_blocking(move || {
            feed.subscribe_with_peers(&core.state.store.lock(), tx, own, initial)
        })
        .await
        .map_err(|error| anyhow!(error))
        .and_then(|subscribed| subscribed)
    };
    let subscription = match subscription {
        Ok(subscription) => subscription,
        Err(error) => {
            warn!(error = %format!("{error:#}"), "joining a phone to the feed");
            connection.close(&Close::new(CloseCode::RETRY, "retry"));
            return;
        }
    };
    subscription.watch(true);
    subscription.sync_hosts(&core);
    crate::phones::changed(&core);
    let hosts = crate::remote_control::hosts_frame(&initial_hosts);
    let sent = match serde_json::to_string(&hosts) {
        Ok(text) => timeout(crate::phone_server::SEND_TIMEOUT, sender.send(&text))
            .await
            .map_err(|_| anyhow::anyhow!("timed out sending initial hosts"))
            .and_then(|res| res),
        Err(error) => Err(error.into()),
    };
    if sent.is_err() {
        drop(subscription);
        return;
    }
    let unpairer = session.unpairer();
    let reader = {
        let (core, tx, device, own, quic) = (
            core.clone(),
            tx.clone(),
            device.clone(),
            host.id.clone(),
            quic.clone(),
        );
        async move {
            loop {
                match session.next().await {
                    Ok(Some(frame)) => call(&core, &frame, &device, &own, &quic, &tx, &unpairer),
                    Ok(None) => return None,
                    Err(error) => {
                        debug!(error = %format!("{error:#}"), "a phone's frame could not be read");
                        return Some(Close::new(
                            CloseCode::new(0),
                            "a frame from the phone could not be read",
                        ));
                    }
                }
            }
        }
    };
    let mut reader_handle = tokio::spawn(reader);
    drop(tx);
    let ended = loop {
        tokio::select! {
            biased;
            _ = quic.closed() => break None,
            () = subscription.overflowed() => {
                break Some(Close::new(CloseCode::RESYNC, "River Pilot fell behind; reconnect to resync"));
            }
            outcome = &mut reader_handle => break outcome.ok().flatten(),
            outbound = rx.recv() => {
                let Some(text) = outbound else { break None };
                match timeout(crate::phone_server::SEND_TIMEOUT, sender.send(&text)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => break None,
                    Err(_) => {
                        break Some(Close::new(CloseCode::RESYNC, "the phone stopped taking frames"));
                    }
                }
            }
        }
    };
    reader_handle.abort();
    drop(subscription);
    if let Some(close) = ended {
        connection.close(&close);
    }
}

/// Answers one call frame, on the core's runtime. A connection already
/// closed, a revoked phone's among them, starts no more calls, queued ones
/// included; a call that has started runs to its end. The connection is not
/// held during the answer, which goes back through the session loop, so a
/// call that outlives its session does not keep the endpoint's socket.
fn call(
    core: &Core,
    frame: &[u8],
    device: &str,
    own: &str,
    quic: &river_pilot_net::iroh::endpoint::Connection,
    tx: &mpsc::Sender<String>,
    unpairer: &crate::phone_iroh::Unpairer,
) {
    let ClientFrame::Call {
        host,
        id,
        call,
        args,
    } = match serde_json::from_slice(frame) {
        Ok(frame) => frame,
        Err(error) => {
            debug!(%error, "dropping an unreadable frame from a phone");
            return;
        }
    };
    if quic.close_reason().is_some() {
        return;
    }
    let (core, tx, own, device, connection, unpairer) = (
        core.clone(),
        tx.clone(),
        own.to_owned(),
        device.to_owned(),
        quic.weak_handle(),
        unpairer.clone(),
    );
    core.runtime().clone().spawn(async move {
        #[cfg(test)]
        {
            let gate = CALL_GATE.lock().clone();
            if let Some((reached, resume)) = gate {
                reached.notify_one();
                resume.notified().await;
            }
        }
        // Weak: a call that outlives its session must not keep the socket,
        // and its answer goes back through the session loop, never this
        // connection. Upgraded for this check alone, and let go before
        // anything is awaited.
        let closed = connection
            .upgrade()
            .is_none_or(|quic| quic.close_reason().is_some());
        if closed {
            #[cfg(test)]
            CALLS_SKIPPED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return;
        }
        #[cfg(test)]
        CALLS_STARTED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let answered = if host == own && call == "unpair" {
            match unpairer.unpair().await {
                Ok(unpaired) => {
                    if unpaired {
                        crate::phones::unpaired(&core, &device);
                    }
                    Ok(serde_json::Value::Object(Default::default()))
                }
                Err(error) => Err(error),
            }
        } else if host == own && call == crate::remote_control::AWAY_HOSTS {
            core.state.phone_feed.advertise_away_hosts(&core, &tx);
            Ok(serde_json::Value::Object(Default::default()))
        } else {
            crate::remote_control::answer_for_host(&core, &own, &host, &device, &call, args).await
        };
        let frame = match answered {
            Ok(result) => RelayToClient::Result { host, id, result },
            Err(error) => {
                #[cfg(test)]
                CALLS_FAILED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                debug!(%call, error = %format!("{error:#}"), "phone call failed");
                RelayToClient::Error {
                    host,
                    id,
                    error: crate::link::serve::as_told(crate::errors::refusal(&error), false),
                }
            }
        };
        match serde_json::to_string(&frame) {
            Ok(text) => {
                if tx.send(text).await.is_err() {
                    #[cfg(test)]
                    ANSWERS_DROPPED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    debug!(%call, "phone left before its answer was sent");
                }
            }
            Err(error) => warn!(%call, %error, "encoding an answer for a phone"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use river_pilot_net::settings::{HostedRelayPreset, PUBLISH_ALSO_ENV, RELAYS_ENV};

    #[test]
    fn hosted_relay_override_preserves_n1_lookup_and_dual_publish_in_endpoint_options() {
        let preset = HostedRelayPreset::new(
            &[
                "https://us-west.relay.example.com",
                "https://eu.relay.example.com",
            ],
            Some("https://dns.example.com/pkarr"),
        )
        .unwrap();
        let hosted_pkarr = preset.lookup.pkarr_url().unwrap();
        let raw_settings = Connections::default();
        let key = SecretKey::from_bytes(&[7u8; 32]);

        // Hosted relay override keeps primary lookup on Public (N-1 binary
        // rollback safe) while preserving the hosted pkarr dual-publisher
        // through single-pass `Options::new(raw_settings, key).resolved(...)`.
        let hosted = raw_settings
            .resolve_env_from(
                |k| (k == RELAYS_ENV).then(|| "hosted".to_owned()),
                Some(&preset),
            )
            .unwrap();
        let options = Options::new(raw_settings.clone(), key.clone()).resolved(hosted);
        let carried = options.resolved_connections().unwrap();
        assert_eq!(carried.relays.urls(), preset.relays);
        assert_eq!(carried.lookup, Lookup::Public);
        assert_eq!(carried.extra_pkarr_publishers, vec![hosted_pkarr]);

        // `PUBLISH_ALSO=none` suppresses automatic dual-publish cleanly.
        let suppressed = raw_settings
            .resolve_env_from(
                |k| match k {
                    RELAYS_ENV => Some("hosted".to_owned()),
                    PUBLISH_ALSO_ENV => Some("none".to_owned()),
                    _ => None,
                },
                Some(&preset),
            )
            .unwrap();
        assert!(
            Options::new(raw_settings.clone(), key)
                .resolved(suppressed)
                .resolved_connections()
                .unwrap()
                .extra_pkarr_publishers
                .is_empty()
        );

        // Incompatible `connections.toml` change (custom relay without lookup,
        // or `lookup = "none"`) under an active `RELAYS_ENV=hosted` override:
        // 1. Editing only `settings` preserves the last working settings so
        //    `CONTROL.wanted` sees no change and never clears `CONTROL.reach`.
        // 2. Disabling phones (`phones = false`) while host links stay active
        //    and the incompatible file remains on disk STILL applies
        //    `phones = false` so `PHONES_OFF` runs while keeping valid settings.
        // 3. Initial startup (`active = None`) lets the error surface normally.
        let active_needs = EndpointNeeds {
            phones: true,
            ssh_inbound: true,
            ssh_outbound: false,
            team: false,
            settings: raw_settings.clone(),
        };
        let incompatible = Connections {
            lookup: Some(Lookup::None),
            ..Connections::default()
        };
        let resolve_hosted = |c: &Connections| {
            c.resolve_env_from(
                |k| (k == RELAYS_ENV).then(|| "hosted".to_owned()),
                Some(&preset),
            )
        };
        let (preserved, err) = reconcile_requested_needs(
            Some(&active_needs),
            false,
            Some(EndpointNeeds {
                phones: true,
                ssh_inbound: true,
                ssh_outbound: false,
                team: false,
                settings: incompatible.clone(),
            }),
            resolve_hosted,
        );
        assert!(err.is_some());
        assert_eq!(preserved.as_ref(), Some(&active_needs));

        let (phones_off, err) = reconcile_requested_needs(
            Some(&active_needs),
            false,
            Some(EndpointNeeds {
                phones: false,
                ssh_inbound: true,
                ssh_outbound: false,
                team: false,
                settings: incompatible.clone(),
            }),
            resolve_hosted,
        );
        assert!(err.is_some());
        let phones_off = phones_off.expect("host links keep endpoint active");
        assert!(
            !phones_off.phones,
            "turning phones off must still take effect"
        );
        assert!(phones_off.ssh_inbound);
        assert_eq!(phones_off.settings, raw_settings);

        let (startup, err) = reconcile_requested_needs(
            None,
            false,
            Some(EndpointNeeds {
                phones: true,
                ssh_inbound: false,
                ssh_outbound: false,
                team: false,
                settings: incompatible.clone(),
            }),
            resolve_hosted,
        );
        assert!(err.is_none());
        assert_eq!(startup.unwrap().settings, incompatible);

        assert!(settings_push_for_change(&raw_settings, &incompatible, resolve_hosted).is_err());

        // When an active relay override masks a saved `relays` edit (while
        // keeping `lookup = "public"`), effective settings are unchanged, so
        // `same_runtime_settings_with` returns `true` and avoids a spurious
        // restart / `clear_reach()` broadcast to connected phones.
        let masked_relay_edit = Connections {
            relays: river_pilot_net::settings::Relays::custom(&["https://other.relay.example.com"])
                .unwrap(),
            lookup: Some(Lookup::Public),
            ..Connections::default()
        };
        assert!(same_runtime_settings_with(
            &raw_settings,
            &masked_relay_edit,
            0,
            resolve_hosted
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn active_dialer_publishes_atomically_with_ready_state() -> Result<()> {
        let _guard = crate::phones::lock_for_test().await;
        DIRECT_ONLY.store(true, Ordering::SeqCst);

        let root = tempfile::tempdir()?;
        let core = crate::projector_tests::core(root.path())?;
        crate::phones::own_core_for_test(&core);
        core.state.config.lock().connections = Some(Connections {
            phones: Some(true),
            relays: river_pilot_net::settings::Relays::None,
            lookup: Some(Lookup::None),
            listen: river_pilot_net::settings::Listen::Addresses(vec![std::net::IpAddr::V4(
                std::net::Ipv4Addr::LOCALHOST,
            )]),
            port: 0,
            port_mapping: Some(false),
        });

        let reached = Arc::new(Notify::new());
        let go = Arc::new(Notify::new());
        *PUBLISH_READY_GATE.lock() = Some((reached.clone(), go.clone()));

        let sup = tokio::spawn(crate::phones::supervise(core.clone()));
        crate::phones::track_test_task(sup.abort_handle());

        timeout(Duration::from_secs(10), reached.notified())
            .await
            .context("endpoint never reached publish_ready")?;

        // Before `publish_ready` commits `EndpointState::Ready`, neither
        // `dialer_for_team()` nor `is_ready()` may expose an active endpoint.
        let status_before = host_endpoint_status();
        assert_eq!(status_before.state, "starting");
        assert!(status_before.id.is_none());
        assert!(
            dialer_for_team().is_none(),
            "outbound dialer must not be visible before EndpointState::Ready"
        );
        assert!(!is_ready());

        go.notify_one();

        let status = wait_for_ready(Duration::from_secs(10)).await?;
        assert_eq!(status.state, "ready");
        assert!(status.id.is_some());
        assert!(dialer_for_team().is_some());
        assert!(is_ready());

        sup.abort();
        let _ = sup.await;
        Ok(())
    }
}
