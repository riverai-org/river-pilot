//! Serves `river-pilot/phone/1` (`river_pilot_relay_protocol::phone`) on the daemon's
//! Iroh endpoint (`river_pilot_net`): the exporter-signed hello, pairing through
//! Allow on the computer (`crate::phone_approval`), the welcome, and then
//! each phone's session, which [`Sessions`] serves.
//!
//! Every connection's hello is checked against the TLS exporter of the
//! connection that carried it, so it means nothing on any other. The
//! device key then finds its row in `paired_phones`, or a pairing code
//! makes the phone wait for Allow. A welcomed phone's model, OS, app
//! version, path and address are written to its row as its connection
//! opens, as iroh moves it to another path, and as it closes; no timer
//! writes them.
//!
//! Nothing here starts an endpoint: the daemon gives [`PhoneProtocol`] to
//! one.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Weak},
};

use anyhow::{Context, Result};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use river_pilot_net::{
    Close, CloseCode, EndpointId, PathKind, Protocol, Unwelcomed, Welcomed,
    endpoint::BEFORE_WELCOME_WINDOW,
    frame::{read_frame, write_frame},
};
use river_pilot_net::{endpoint::Metered, iroh::endpoint::SendStream};
use river_pilot_relay_protocol::{
    HostInfo,
    direct::CLOSE_BAD_HELLO,
    phone::{
        ALPN, CHECK_BYTES, CHECK_EXPORTER_LABEL, DaemonControl, DeviceInfo, EKM_BYTES,
        HELLO_EXPORTER_LABEL, PhoneControl, ReportedIp, WssDetails, check_digits, frame_type,
        hello_message, is_phone_control,
    },
};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::{
    app::Core,
    phone_approval::{AllowError, AttemptInfo, Claimed, Decision, Transports, revoked},
    phone_pairing::{
        CLOSE_INTERNAL, Offers, PATH_DIRECT, PATH_RELAYED, PUBLIC_KEY_BYTES, PairedPhone, Refusal,
        device_id,
    },
    phone_server::OtherPath,
    store::Store,
};

type Serving = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// What the computer tells phones about how to reach it: in every welcome,
/// and again whenever it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reach {
    /// The relay URLs in use.
    pub relays: Vec<String>,
    /// `"public"`, `"none"` or a pkarr URL.
    pub lookup: String,
    /// The endpoint's direct addresses, `ip:port`.
    pub addrs: Vec<String>,
    /// The `wss://` path, while the computer still serves it.
    pub wss: Option<WssDetails>,
    /// Where a build of this computer from before Iroh would serve
    /// `wss://` after a rollback (`crate::phones::provide_fallback`).
    pub fallback: Option<WssDetails>,
}

/// The path changes the next welcomed session follows, in place of its
/// connection's, for a test to move a session between paths.
#[cfg(test)]
pub(crate) static TEST_PATHS: Mutex<Option<watch::Receiver<Option<PathKind>>>> = Mutex::new(None);

/// Serves welcomed phones: the daemon's calls and feed.
pub trait Sessions: Send + Sync + 'static {
    /// Serves one phone until its session ends.
    fn serve(&self, session: PhoneSession) -> Serving;
}

/// A welcomed connection, as [`Lines`] lists it.
struct Line {
    /// Its place in the order connections are listed in, on either path.
    joined: u64,
    connection: Welcomed,
    /// The pairing generation it was welcomed under.
    generation: String,
    sender: SessionSender,
}

/// The live connections of each paired phone, with the pairing generation
/// each was welcomed under, so a revocation or a new pairing reaches them.
#[derive(Default)]
pub struct Lines {
    by_device: Mutex<HashMap<String, Vec<Line>>>,
    /// The `wss://` path's connections, which the cap per phone counts too.
    other: Mutex<Option<Arc<dyn OtherPath>>>,
}

impl OtherPath for Lines {
    fn open(&self, device: &str) -> Vec<u64> {
        self.by_device
            .lock()
            .get(device)
            .into_iter()
            .flatten()
            .filter(|line| line.connection.connection().close_reason().is_none())
            .map(|line| line.joined)
            .collect()
    }

    fn replace(&self, joined: u64) {
        let replaced = {
            let mut by_device = self.by_device.lock();
            let mut found = None;
            for lines in by_device.values_mut() {
                if let Some(at) = lines.iter().position(|line| line.joined == joined) {
                    found = Some(lines.remove(at));
                    break;
                }
            }
            by_device.retain(|_, lines| !lines.is_empty());
            found
        };
        if let Some(line) = replaced {
            line.connection
                .close(&Close::new(CloseCode::RESYNC, "replaced"));
        }
    }
}

impl Lines {
    /// Counts the `wss://` path's connections in the cap per phone.
    pub(crate) fn pair_with(&self, other: Arc<dyn OtherPath>) {
        *self.other.lock() = Some(other);
    }

    /// Lists a welcomed connection of `device`'s pairing `generation`. A
    /// phone holds at most `phone_server::DEVICE_SOCKETS` connections
    /// across both paths: the newest replaces the oldest, on whichever
    /// path, which is closed with 1013 and resyncs.
    fn join(&self, device: &str, generation: &str, connection: &Welcomed, sender: &SessionSender) {
        let _joining = crate::phone_server::joining();
        let other = self.other.lock().clone();
        let mine = OtherPath::open(self, device);
        crate::phone_server::make_room(
            device,
            &mine,
            |oldest| OtherPath::replace(self, oldest),
            other.as_ref(),
        );
        let mut by_device = self.by_device.lock();
        by_device.entry(device.to_owned()).or_default().push(Line {
            joined: crate::phone_server::next_joined(),
            connection: connection.clone(),
            generation: generation.to_owned(),
            sender: sender.clone(),
        });
    }

    /// Each listed connection, as a handle that does not keep it, for a test
    /// of what is left once a session ends.
    #[cfg(test)]
    pub(crate) fn connections(&self) -> Vec<river_pilot_net::iroh::endpoint::WeakConnectionHandle> {
        self.by_device
            .lock()
            .values()
            .flatten()
            .map(|line| line.connection.connection().weak_handle())
            .collect()
    }

    fn leave(&self, device: &str, connection: &Welcomed) {
        let mut by_device = self.by_device.lock();
        if let Some(lines) = by_device.get_mut(device) {
            let id = connection.connection().stable_id();
            lines.retain(|line| line.connection.connection().stable_id() != id);
            if lines.is_empty() {
                by_device.remove(device);
            }
        }
    }

    /// Tells every connected phone `control` as the last thing on its
    /// stream, then closes its connection with `close` once the phone has
    /// it ([`SessionSender::last`]). Returns once each phone has it, or its
    /// connection has ended: so the restart that follows closes no
    /// connection before its phone has heard why.
    pub async fn tell_all_then_close(&self, control: &DaemonControl, close: &Close) {
        let lines: Vec<(SessionSender, Welcomed)> = self
            .by_device
            .lock()
            .values()
            .flatten()
            .map(|line| (line.sender.clone(), line.connection.clone()))
            .collect();
        let mut telling = tokio::task::JoinSet::new();
        for (sender, connection) in lines {
            let (control, close) = (control.clone(), close.clone());
            telling.spawn(async move { sender.last(&control, &connection, &close).await });
        }
        while telling.join_next().await.is_some() {}
    }

    /// Closes and unlists every Iroh line between in-process tests, keeping
    /// the link to the `wss://` path's [`OtherPath`].
    #[cfg(test)]
    pub(crate) fn reset_for_test(&self) {
        let lines: Vec<Line> = self
            .by_device
            .lock()
            .drain()
            .flat_map(|(_, lines)| lines)
            .collect();
        for line in lines {
            line.connection.close(&Close::restarting());
        }
    }

    /// The devices with a connection now, one entry per connection.
    pub fn devices(&self) -> Vec<String> {
        self.by_device
            .lock()
            .iter()
            .flat_map(|(device, lines)| std::iter::repeat_n(device.clone(), lines.len()))
            .collect()
    }

    /// Closes every connection of `device` with `close`.
    pub fn hang_up(&self, device: &str, close: &Close) {
        self.hang_up_where(device, close, |_| true);
    }

    /// Closes `device`'s connections of pairing `generation` with `close`.
    pub fn hang_up_pairing(&self, device: &str, generation: &str, close: &Close) {
        self.hang_up_where(device, close, |line| line == generation);
    }

    /// Closes `device`'s connections of every pairing but `generation` with
    /// `close`.
    pub fn hang_up_other_pairings(&self, device: &str, generation: &str, close: &Close) {
        self.hang_up_where(device, close, |line| line != generation);
    }

    fn hang_up_where(&self, device: &str, close: &Close, ends: impl Fn(&str) -> bool) {
        let ended = {
            let mut by_device = self.by_device.lock();
            let Some(lines) = by_device.get_mut(device) else {
                return;
            };
            let (ended, kept): (Vec<_>, Vec<_>) =
                lines.drain(..).partition(|line| ends(&line.generation));
            *lines = kept;
            if lines.is_empty() {
                by_device.remove(device);
            }
            ended
        };
        for line in ended {
            line.connection.close(close);
        }
    }

    /// Closes every phone's connections with `close`.
    pub fn hang_up_all(&self, close: &Close) {
        let lines = std::mem::take(&mut *self.by_device.lock());
        for line in lines.into_values().flatten() {
            line.connection.close(close);
        }
    }

    /// The connections `device` has now.
    pub fn count(&self, device: &str) -> usize {
        self.by_device.lock().get(device).map_or(0, Vec::len)
    }
}

/// `river-pilot/phone/1` for the daemon's endpoint.
/// A welcomed connection's line in [`Lines`], which goes when this drops:
/// however its session ends, an abort included (an endpoint that stops
/// drops the sessions still running), the process-wide registry keeps no
/// connection, and with it no socket, of an endpoint that is gone.
struct Listed {
    lines: Arc<Lines>,
    device: String,
    welcomed: Welcomed,
}

impl Drop for Listed {
    fn drop(&mut self) {
        self.lines.leave(&self.device, &self.welcomed);
    }
}

/// Holds every session after its welcome, so a stop is what ends it, for a
/// test of what such a stop leaves.
#[cfg(test)]
pub(crate) static PARK_SESSIONS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Resets test hooks in this module between in-process tests.
#[cfg(test)]
pub(crate) fn reset_for_test() {
    *TEST_PATHS.lock() = None;
    PARK_SESSIONS.store(false, std::sync::atomic::Ordering::SeqCst);
}

pub struct PhoneProtocol {
    core: Core,
    offers: Arc<Offers>,
    transports: Arc<Transports>,
    lines: Arc<Lines>,
    host: HostInfo,
    reach: watch::Receiver<Reach>,
    sessions: Arc<dyn Sessions>,
    /// The largest frame a welcomed phone may send: what this machine can
    /// hold (`machine_memory::share`), smaller in tests.
    pub(crate) message_limit: usize,
    me: Weak<Self>,
    /// Held between a phone's admission and its listing, for a test that
    /// revokes it in between.
    #[cfg(test)]
    pub(crate) before_join: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    /// Told once the close of a connection waiting for Allow is handled,
    /// for a test that acts only after it.
    #[cfg(test)]
    pub(crate) waiting_closed: tokio::sync::Notify,
}

impl PhoneProtocol {
    /// `river-pilot/phone/1` with the codes, transport keys and live connections
    /// it shares with the rest of the daemon, so a revocation, an Allow or
    /// a new endpoint reaches the same ones.
    pub fn new(
        core: Core,
        offers: Arc<Offers>,
        transports: Arc<Transports>,
        lines: Arc<Lines>,
        host: HostInfo,
        reach: watch::Receiver<Reach>,
        sessions: Arc<dyn Sessions>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            core,
            offers,
            transports,
            lines,
            host,
            reach,
            sessions,
            message_limit: crate::machine_memory::share(),
            me: me.clone(),
            #[cfg(test)]
            before_join: Mutex::new(None),
            #[cfg(test)]
            waiting_closed: tokio::sync::Notify::new(),
        })
    }

    pub fn lines(&self) -> &Arc<Lines> {
        &self.lines
    }

    /// Revokes `device`: its row, transport key and attempts go
    /// ([`crate::phone_approval::revoke`]), then its Iroh connections close
    /// with 4001 `revoked`. False when it was not paired.
    pub fn revoke(&self, device: &str) -> Result<bool> {
        let removed = {
            let store = self.core.state.store.lock();
            crate::phone_approval::revoke(&store, &self.offers, &self.transports, device)?
        };
        self.lines.hang_up(device, &close(&revoked()));
        Ok(removed)
    }

    /// Allows a pairing attempt ([`Offers::allow`]). A phone that paired
    /// again has its connections from before closed with 4001 `revoked`, so
    /// none of them can act on the new pairing.
    pub fn allow(&self, attempt: &str) -> std::result::Result<PairedPhone, AllowError> {
        let phone = {
            let store = self.core.state.store.lock();
            self.offers.allow(&store, &self.transports, attempt)?
        };
        self.lines
            .hang_up_other_pairings(&phone.id, phone.generation(), &close(&revoked()));
        Ok(phone)
    }

    /// Unpairs `device` at its own request, only while its row is still the
    /// pairing `generation` ([`crate::phone_approval::unpair`]), then closes
    /// that pairing's Iroh connections with 4001 `revoked`. False, and
    /// nothing changed, when that pairing is gone: the call came from before
    /// the phone paired again, or after it was revoked.
    pub fn unpair(&self, device: &str, generation: &str) -> Result<bool> {
        let removed = {
            let store = self.core.state.store.lock();
            crate::phone_approval::unpair(&store, &self.transports, device, generation)?
        };
        if removed {
            self.lines
                .hang_up_pairing(device, generation, &close(&revoked()));
        }
        Ok(removed)
    }

    /// Unpairs every phone ([`crate::phone_approval::revoke_all`]), then
    /// closes every phone's Iroh connections with 4001 and `token`:
    /// `revoked` for Unpair every phone, `reset` for Reset connection key.
    /// Says how many phones were paired.
    pub fn revoke_all(&self, token: &'static str) -> Result<usize> {
        let removed = {
            let store = self.core.state.store.lock();
            crate::phone_approval::revoke_all(&store, &self.offers, &self.transports, token)?
        };
        self.lines.hang_up_all(&close(&Refusal::new(
            river_pilot_relay_protocol::direct::CLOSE_NOT_PAIRED,
            token,
        )));
        Ok(removed)
    }

    /// Serves one connection: its hello, then, once welcomed, its session.
    async fn serve_connection(self: Arc<Self>, connection: Unwelcomed) {
        let (send, mut recv) = match connection.accept_stream().await {
            Ok(stream) => stream,
            Err(refusal) => return connection.refuse(refusal),
        };
        let hello = match read_frame(&mut recv, BEFORE_WELCOME_WINDOW as usize).await {
            Ok(Some(frame)) => serde_json::from_slice::<PhoneControl>(&frame).ok(),
            _ => None,
        };
        let Some(PhoneControl::Hello {
            public_key,
            signature,
            device,
            pairing,
        }) = hello
        else {
            return connection.refuse(Close::new(CloseCode::BAD_HELLO, "expected a hello"));
        };
        let ekm = match connection.keying_material::<EKM_BYTES>(HELLO_EXPORTER_LABEL) {
            Ok(ekm) => ekm,
            Err(refusal) => return connection.refuse(refusal),
        };
        let public_key = match verify_hello(&public_key, &signature, &ekm) {
            Ok(key) => key,
            Err(refusal) => return connection.refuse(close(&refusal)),
        };
        let digits = match connection.keying_material::<CHECK_BYTES>(CHECK_EXPORTER_LABEL) {
            Ok(exporter) => check_digits(&exporter),
            Err(refusal) => return connection.refuse(refusal),
        };
        let device_info = device.clone();
        let hello = Hello {
            public_key,
            device,
            pairing: pairing.map(|claim| (claim.code, claim.name, claim.platform)),
            transport: connection.remote_id().to_string(),
            digits,
        };
        let admission = {
            let this = self.clone();
            tokio::task::spawn_blocking(move || {
                let store = this.core.state.store.lock();
                admit(&store, &this.offers, &hello)
            })
            .await
        };
        let admission = match admission {
            Ok(Ok(admission)) => admission,
            Ok(Err(refusal)) => {
                info!(code = refusal.code, reason = %refusal.reason, "refused a phone");
                return connection.refuse(close(&refusal));
            }
            Err(_) => {
                return connection.refuse(close(&Refusal::new(CLOSE_INTERNAL, "retry")));
            }
        };
        let (send, phone, transport_known) = match admission {
            Admission::Welcome {
                phone,
                transport_known,
            } => (send, *phone, transport_known),
            Admission::Waiting {
                attempt,
                mut decision,
            } => {
                let mut send = send;
                let waiting = DaemonControl::AwaitingApproval {};
                // Keep STEP_DEADLINE active and race against `decision` and
                // peer close until AwaitingApproval is written: a peer that
                // advertises stream_receive_window(0) cannot stall here past
                // Deny or the deadline, and a 4007 cancel racing the write
                // still cancels the attempt.
                let early = {
                    let mut sending = std::pin::pin!(send_control(&mut send, &waiting));
                    let outcome = tokio::select! {
                        biased;
                        decision = &mut decision => Some(decision),
                        closed = connection.closed_by_peer() => {
                            if closed == Some(CloseCode::CANCELLED)
                                && self.offers.cancelled_by_phone(&attempt)
                            {
                                info!(attempt = %attempt, "a phone cancelled its pairing");
                            }
                            #[cfg(test)]
                            self.waiting_closed.notify_one();
                            return;
                        }
                        sent = &mut sending => {
                            if sent.is_err() {
                                if connection.close_code_by_peer() == Some(CloseCode::CANCELLED)
                                    && self.offers.cancelled_by_phone(&attempt)
                                {
                                    info!(attempt = %attempt, "a phone cancelled its pairing");
                                }
                                #[cfg(test)]
                                self.waiting_closed.notify_one();
                                return;
                            }
                            None
                        }
                    };
                    match outcome {
                        Some(Ok(Decision::Allowed(phone))) => {
                            // Never drop a half-written frame before writing
                            // Welcome; STEP_DEADLINE still bounds finishing it.
                            if sending.await.is_err() {
                                return;
                            }
                            Some(Ok(Decision::Allowed(phone)))
                        }
                        other => other,
                    }
                };
                let decision = match early {
                    Some(decision) => decision,
                    None => {
                        // A good hello whose peer accepted AwaitingApproval:
                        // waits for Allow with no timer of its own.
                        connection.heard();
                        info!(attempt = %attempt, "a phone waits for Allow");
                        tokio::select! {
                            decision = decision => decision,
                            closed = connection.closed_by_peer() => {
                                // The phone cancelled: the attempt ends here. Any
                                // other end keeps it, for the phone to come back to.
                                if closed == Some(CloseCode::CANCELLED)
                                    && self.offers.cancelled_by_phone(&attempt)
                                {
                                    info!(attempt = %attempt, "a phone cancelled its pairing");
                                }
                                #[cfg(test)]
                                self.waiting_closed.notify_one();
                                return;
                            }
                        }
                    }
                };
                match decision {
                    Ok(Decision::Allowed(phone)) => (send, *phone, true),
                    Ok(Decision::Refused(refusal)) => {
                        info!(code = refusal.code, reason = %refusal.reason, "a pairing ended");
                        return connection.refuse(close(&refusal));
                    }
                    Err(_) => {
                        return connection.refuse(close(&Refusal::new(CLOSE_INTERNAL, "retry")));
                    }
                }
            }
        };
        let welcomed = match connection.welcome(phone.id.clone()) {
            Ok(welcomed) => welcomed,
            Err(_) => return,
        };
        #[cfg(test)]
        {
            let paused = self.before_join.lock().clone();
            if let Some((reached, resume)) = paused {
                reached.notify_one();
                resume.notified().await;
            }
        }
        let generation = phone.generation().to_owned();
        let sender = SessionSender::new(send);
        self.lines.join(&phone.id, &generation, &welcomed, &sender);
        let listed = Listed {
            lines: self.lines.clone(),
            device: phone.id.clone(),
            welcomed: welcomed.clone(),
        };
        // A revocation, or a new pairing, between the admission and `join`
        // found no connection to close: look again now that a later one
        // would.
        let still_paired = {
            let this = self.clone();
            let id = phone.id.clone();
            let generation = generation.clone();
            tokio::task::spawn_blocking(move || {
                this.core
                    .state
                    .store
                    .lock()
                    .paired_phone(&id)
                    .ok()
                    .flatten()
                    .is_some_and(|row| row.generation() == generation)
            })
            .await
            .unwrap_or(false)
        };
        if !still_paired {
            drop(listed);
            welcomed.close(&close(&revoked()));
            crate::phones::changed(&self.core);
            return;
        }
        let reach = self.reach.borrow().clone();
        // What the welcome tells: a change after it is pushed, however soon.
        let told = (
            reach.relays.clone(),
            reach.lookup.clone(),
            reach.addrs.clone(),
        );
        let welcome = DaemonControl::Welcome {
            device: phone.id.clone(),
            host: self.host.clone(),
            relays: reach.relays,
            lookup: reach.lookup,
            addrs: reach.addrs,
            wss: reach.wss,
            fallback: reach.fallback.map(Box::new),
            transport_known,
        };
        if sender.control(&welcome).await.is_err() {
            drop(listed);
            crate::phones::changed(&self.core);
            return;
        }
        self.record_open(&phone.id, &generation, &welcomed, device_info)
            .await;
        let session = PhoneSession {
            phone: phone.clone(),
            connection: welcomed.clone(),
            sender: sender.clone(),
            recv,
            protocol: self.clone(),
            limit: self.message_limit,
        };
        let follow = self.clone().follow(
            phone.id.clone(),
            generation.clone(),
            welcomed.clone(),
            sender,
            told,
        );
        let serving = self.sessions.serve(session);
        #[cfg(test)]
        if crate::phones::phone_test_owns(&self.core)
            && PARK_SESSIONS.load(std::sync::atomic::Ordering::SeqCst)
        {
            std::future::pending::<()>().await;
        }
        tokio::select! {
            () = serving => {}
            () = follow => {}
        }
        drop(listed);
        if welcomed.connection().close_reason().is_none() {
            welcomed.close(&Close::new(CloseCode::new(0), "done"));
        }
        let this = self.clone();
        let id = phone.id.clone();
        let at = now_text();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(error) = this
                .core
                .state
                .store
                .lock()
                .phone_active(&id, &generation, &at)
            {
                warn!(error = %format!("{error:#}"), "recording a phone's close");
            }
        })
        .await;
        crate::phones::changed(&self.core);
    }

    /// Writes the opening of a welcomed connection to the phone's row.
    async fn record_open(
        &self,
        device: &str,
        generation: &str,
        welcomed: &Welcomed,
        info: DeviceInfo,
    ) {
        let Some(this) = self.me.upgrade() else {
            return;
        };
        let (path, ip) = path_fields(welcomed.path().as_ref());
        let device = device.to_owned();
        let generation = generation.to_owned();
        let at = now_text();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(error) = this.core.state.store.lock().phone_connected(
                &device,
                &generation,
                &info,
                path,
                &ip,
                &at,
            ) {
                warn!(error = %format!("{error:#}"), "recording a phone's connection");
            }
        })
        .await;
    }

    /// Until the connection ends: writes each path change to the phone's
    /// row, and tells the phone when the computer's reach changes.
    async fn follow(
        self: Arc<Self>,
        device: String,
        generation: String,
        welcomed: Welcomed,
        sender: SessionSender,
        mut told: (Vec<String>, String, Vec<String>),
    ) {
        #[cfg(test)]
        let mut paths = if crate::phones::phone_test_owns(&self.core) {
            TEST_PATHS
                .lock()
                .take()
                .unwrap_or_else(|| welcomed.path_changes())
        } else {
            welcomed.path_changes()
        };
        #[cfg(not(test))]
        let mut paths = welcomed.path_changes();
        // `told` is what the welcome told, so a push goes out when one of
        // these changes, also between the welcome and this start, and not
        // when only the `wss://` details do. A change since is pushed at
        // once: the first look is at the settings as they are now.
        let mut reach = self.reach.clone();
        reach.mark_changed();
        let quic = welcomed.connection().clone();
        loop {
            tokio::select! {
                _ = quic.closed() => return,
                changed = paths.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let (path, ip) = path_fields(paths.borrow_and_update().as_ref());
                    let this = self.clone();
                    let device = device.clone();
                    let generation = generation.clone();
                    let at = now_text();
                    let core = this.core.clone();
                    let written = tokio::task::spawn_blocking(move || {
                        this.core
                            .state
                            .store
                            .lock()
                            .phone_path(&device, &generation, path, &ip, &at)
                    })
                    .await;
                    // Settings shows the new path and address as they come,
                    // as it does a connection's opening and close.
                    if matches!(written, Ok(Ok(()))) {
                        crate::phones::changed(&core);
                    }
                }
                changed = reach.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let now = reach.borrow_and_update().clone();
                    let current = (now.relays, now.lookup, now.addrs);
                    if current == told {
                        continue;
                    }
                    told = current.clone();
                    let settings = DaemonControl::Settings {
                        relays: current.0,
                        lookup: current.1,
                        addrs: current.2,
                    };
                    // Within the time a phone may take to take a frame,
                    // as every other write to it: one that does not is
                    // closed, and comes back to the settings it missed.
                    match tokio::time::timeout(
                        crate::phone_server::SEND_TIMEOUT,
                        sender.control(&settings),
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => return,
                        Err(_) => {
                            welcomed.close(&Close::new(
                                CloseCode::RESYNC,
                                "the phone stopped taking frames",
                            ));
                            return;
                        }
                    }
                }
            }
        }
    }
}

impl Protocol for PhoneProtocol {
    fn alpn(&self) -> &[u8] {
        ALPN
    }

    fn knows(&self, id: &EndpointId) -> bool {
        self.transports.knows(&id.to_string())
    }

    /// `river-pilot/phone/1` runs its whole session over the single bidirectional
    /// stream the phone opened for its hello, so post-welcome stream limits are
    /// narrowed to 1 bidirectional and 0 unidirectional streams.
    fn after_welcome_bidi_streams(&self) -> u32 {
        1
    }

    fn after_welcome_uni_streams(&self) -> u32 {
        0
    }

    fn serve(&self, connection: Unwelcomed) -> Serving {
        match self.me.upgrade() {
            Some(this) => Box::pin(this.serve_connection(connection)),
            None => Box::pin(async move {
                connection.refuse(Close::new(CloseCode::RETRY, "stopping"));
            }),
        }
    }
}

/// What a checked hello carries into admission.
struct Hello {
    public_key: Vec<u8>,
    device: DeviceInfo,
    pairing: Option<(String, String, river_pilot_relay_protocol::direct::Platform)>,
    transport: String,
    digits: String,
}

/// What admission decided, short of a refusal.
enum Admission {
    Welcome {
        phone: Box<PairedPhone>,
        transport_known: bool,
    },
    Waiting {
        attempt: String,
        decision: tokio::sync::oneshot::Receiver<Decision>,
    },
}

/// Checks `signature` over this connection's exporter bytes with
/// `public_key`, both base64url, and returns the key. Every failure is a
/// 4003.
pub fn verify_hello(
    public_key: &str,
    signature: &str,
    ekm: &[u8; EKM_BYTES],
) -> std::result::Result<Vec<u8>, Refusal> {
    let bad = |reason: &str| Refusal::new(CLOSE_BAD_HELLO, reason);
    let public_key = URL_SAFE_NO_PAD
        .decode(public_key.trim_end_matches('='))
        .map_err(|_| bad("the hello's public key is not base64url"))?;
    if public_key.len() != PUBLIC_KEY_BYTES || public_key[0] != 4 {
        return Err(bad(
            "the hello's public key is not an uncompressed P-256 point",
        ));
    }
    let signature = URL_SAFE_NO_PAD
        .decode(signature.trim_end_matches('='))
        .map_err(|_| bad("the hello's signature is not base64url"))?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &public_key)
        .verify(&hello_message(ekm), &signature)
        .map_err(|_| bad("the hello's signature does not verify"))?;
    Ok(public_key)
}

/// Lets a phone whose hello verified in, makes it wait for Allow, or says
/// why not. Under the store lock, which a revocation also takes.
fn admit(store: &Store, offers: &Offers, hello: &Hello) -> std::result::Result<Admission, Refusal> {
    let internal = |error: anyhow::Error| {
        warn!(error = %format!("{error:#}"), "checking a phone's hello");
        Refusal::new(CLOSE_INTERNAL, "retry")
    };
    let id = device_id(&hello.public_key);
    let same_key = |phone: &PairedPhone| {
        URL_SAFE_NO_PAD
            .decode(&phone.public_key)
            .is_ok_and(|stored| stored == hello.public_key)
    };
    let paired = store.paired_phone(&id).map_err(internal)?;
    let Some((code, name, platform)) = &hello.pairing else {
        let Some(mut phone) = paired.filter(same_key) else {
            return Err(Refusal::new(
                river_pilot_relay_protocol::direct::CLOSE_NOT_PAIRED,
                "not paired",
            ));
        };
        let transport_known = phone.transport_id.as_deref() == Some(hello.transport.as_str());
        phone.last_seen_at = Some(now_text());
        return Ok(Admission::Welcome {
            phone: Box::new(phone),
            transport_known,
        });
    };
    // Two keys whose ids collide never share a row: the second is refused
    // before its code is looked at.
    if paired.is_some_and(|phone| !same_key(&phone)) {
        return Err(Refusal::new(
            CLOSE_BAD_HELLO,
            "another phone is paired under this key's id",
        ));
    }
    let attempt = AttemptInfo {
        device: id,
        public_key: hello.public_key.clone(),
        name: name.clone(),
        platform: *platform,
        info: hello.device.clone(),
        digits: hello.digits.clone(),
        transport: hello.transport.clone(),
    };
    match offers.claim(store, code, attempt)? {
        Claimed::Waiting { attempt, decision } => Ok(Admission::Waiting { attempt, decision }),
        Claimed::Paired(phone) => {
            let transport_known = phone.transport_id.as_deref() == Some(hello.transport.as_str());
            Ok(Admission::Welcome {
                phone,
                transport_known,
            })
        }
    }
}

/// How a path is written to a phone's row: its kind, and the address this
/// computer sees (the relay's host name for a relayed path).
pub(crate) fn path_fields(path: Option<&PathKind>) -> (&'static str, String) {
    match path {
        Some(PathKind::Direct(address)) => (PATH_DIRECT, address.ip().to_canonical().to_string()),
        Some(PathKind::Relay(url)) => (
            PATH_RELAYED,
            url.host_str()
                .unwrap_or_default()
                .trim_end_matches('.')
                .to_owned(),
        ),
        None => ("", String::new()),
    }
}

fn close(refusal: &Refusal) -> Close {
    Close::new(CloseCode::new(refusal.code), refusal.reason.clone())
}

fn now_text() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

async fn send_control(send: &mut SendStream, control: &DaemonControl) -> Result<()> {
    let frame = serde_json::to_vec(control).context("writing a control message")?;
    write_frame(send, &frame)
        .await
        .context("sending a control message")
}

/// The sending half of a phone's stream, shared by its session and the
/// replies the protocol sends itself.
#[derive(Clone)]
pub struct SessionSender {
    send: Arc<tokio::sync::Mutex<SendStream>>,
}

impl SessionSender {
    fn new(send: SendStream) -> Self {
        Self {
            send: Arc::new(tokio::sync::Mutex::new(send)),
        }
    }

    /// Holds the stream until the guard goes, as a write the phone never
    /// takes would, for a test of what waits on it.
    #[cfg(test)]
    pub(crate) async fn hold(&self) -> tokio::sync::OwnedMutexGuard<SendStream> {
        self.send.clone().lock_owned().await
    }

    /// Sends one frame: a relay frame, as JSON.
    pub async fn send(&self, frame: &str) -> Result<()> {
        write_frame(&mut *self.send.lock().await, frame.as_bytes())
            .await
            .context("sending a frame")
    }

    pub(crate) async fn control(&self, control: &DaemonControl) -> Result<()> {
        send_control(&mut *self.send.lock().await, control).await
    }

    /// Sends `control` as the stream's last frame, then closes `connection`
    /// with `close` once the phone has acknowledged all of it: a close sent
    /// sooner would drop what is not yet delivered. The write gets the time
    /// a phone may take to take a frame (`phone_server::SEND_TIMEOUT`); the
    /// wait for the acknowledgement ends with the connection itself, and has
    /// no timer of its own. The stream stays locked to the close, so no
    /// other frame finds it finished and ends the session another way.
    async fn last(&self, control: &DaemonControl, connection: &Welcomed, close: &Close) {
        // The wait for the stream counts too: a write another task holds it
        // for is bounded only by the phone.
        let written = tokio::time::timeout(crate::phone_server::SEND_TIMEOUT, async {
            let mut send = self.send.lock().await;
            let written = send_control(&mut send, control).await;
            (send, written)
        })
        .await;
        if let Ok((mut send, Ok(()))) = written
            && send.finish().is_ok()
        {
            let quic = connection.connection();
            tokio::select! {
                _ = send.stopped() => {}
                _ = quic.closed() => {}
            }
        }
        connection.close(close);
    }
}

/// A welcomed phone, for [`Sessions`]: its row, its connection, and its
/// stream, whose control messages it answers itself.
pub struct PhoneSession {
    pub phone: PairedPhone,
    pub connection: Welcomed,
    sender: SessionSender,
    recv: Metered,
    protocol: Arc<PhoneProtocol>,
    limit: usize,
}

/// Unpairs a welcomed phone at its own request, from any task:
/// [`PhoneSession::unpair`] without the session.
#[derive(Clone)]
pub struct Unpairer {
    protocol: Arc<PhoneProtocol>,
    device: String,
    generation: String,
}

impl Unpairer {
    /// [`PhoneSession::unpair`].
    pub async fn unpair(&self) -> Result<bool> {
        let (protocol, device, generation) = (
            self.protocol.clone(),
            self.device.clone(),
            self.generation.clone(),
        );
        tokio::task::spawn_blocking(move || protocol.unpair(&device, &generation))
            .await
            .context("unpairing a phone")?
    }
}

impl PhoneSession {
    /// The sending half, to send relay frames from any task.
    pub fn sender(&self) -> SessionSender {
        self.sender.clone()
    }

    /// A handle that unpairs this phone at its own request, from any task.
    pub fn unpairer(&self) -> Unpairer {
        Unpairer {
            protocol: self.protocol.clone(),
            device: self.phone.id.clone(),
            generation: self.phone.generation().to_owned(),
        }
    }

    /// The phone's next client frame, as JSON; `None` once its stream ends.
    /// Pings are answered, and a transport key registered, on the way.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            let Some(frame) = read_frame(&mut self.recv, self.limit).await? else {
                return Ok(None);
            };
            let kind = frame_type(&frame).unwrap_or_default();
            if !is_phone_control(&kind) {
                if kind == "hello" {
                    anyhow::bail!("a second hello");
                }
                return Ok(Some(frame));
            }
            match serde_json::from_slice::<PhoneControl>(&frame).context("a control message")? {
                PhoneControl::Ping { id } => {
                    self.sender.control(&DaemonControl::Pong { id }).await?;
                }
                PhoneControl::TransportKey {} => self.register_transport().await?,
                PhoneControl::ReportedIp { ip } => self.record_reported_ip(ip).await?,
                PhoneControl::Hello { .. } => anyhow::bail!("a second hello"),
            }
        }
    }

    /// Unpairs this phone at its own request (`unpair`), only while its row
    /// is still the pairing this connection was welcomed under
    /// ([`PhoneProtocol::unpair`]); a call from before the phone paired
    /// again does nothing, and is answered as done all the same. True when
    /// it was unpaired.
    pub async fn unpair(&self) -> Result<bool> {
        self.unpairer().unpair().await
    }

    /// Records the public address the phone now reports for itself: shown
    /// in the list of devices as reported, and used for nothing else.
    async fn record_reported_ip(&self, ip: Option<ReportedIp>) -> Result<()> {
        let device = self.phone.id.clone();
        let generation = self.phone.generation().to_owned();
        let protocol = self.protocol.clone();
        tokio::task::spawn_blocking(move || {
            protocol
                .core
                .state
                .store
                .lock()
                .phone_reported_ip(&device, &generation, ip)
        })
        .await
        .context("recording a reported address")?
    }

    /// Makes this connection's transport key, which its handshake
    /// authenticated, the phone's: from now on its connections wait with
    /// paired phones. Nothing when the phone was revoked, or paired again,
    /// meanwhile.
    async fn register_transport(&self) -> Result<()> {
        let transport = self.connection.remote_id().to_string();
        let device = self.phone.id.clone();
        let generation = self.phone.generation().to_owned();
        let protocol = self.protocol.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let store = protocol.core.state.store.lock();
            if store.phone_transport(&device, &generation, &transport)? {
                protocol.transports.register(&device, &transport);
                debug!(device = %device, "a phone registered a new transport key");
            }
            Ok(())
        })
        .await
        .context("registering a transport key")?
    }
}
