//! Phones that connect straight to this daemon: the settings
//! (`connections.toml`, and `phones.toml` for the `wss://` path), both
//! paths' lives, the paired phones as Settings and `river-pilot-daemon phones`
//! list them, and the calls Settings and `river-pilot-daemon pair` make.
//!
//! Off by default. While `connections.toml` allows phones, the daemon runs
//! its Iroh endpoint (`crate::phone_endpoint`), and new phones pair there,
//! with Allow on the computer. A computer that let phones in over
//! `wss://` before keeps that listener for the phones paired then
//! (`crate::phone_server`), at the address `phones.toml` names, until they
//! have moved: it serves them as before, refuses pairing claims, and tells
//! each where to find the same computer over Iroh. Turning phones off
//! closes both.
//!
//! **The first start of an updated daemon** turns `phones.toml` into
//! `connections.toml`: phones stay on or off as they were, on the same
//! port and at the addresses its `address` stood for, now with n0's public
//! relays and lookup. Every pairing stays. Settings then says once that
//! relays are on, what they see, and how to turn them off.

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use river_pilot_net::{
    Close, CloseCode,
    close::token,
    settings::{Connections, Lookup, Relays},
};
use river_pilot_relay_protocol::{
    direct::{CLOSE_OFF, LINK_PREFIX},
    phone::WssDetails,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{sync::watch, time::sleep};
use tracing::{info, warn};

use crate::{
    app::Core,
    phone_approval::{AllowError, Transports},
    phone_identity::Identity,
    phone_iroh::Lines,
    phone_pairing::{
        Offers, PATH_DIRECT, PATH_RELAYED, PATH_WSS, PairedPhone, Refusal, clean_name,
    },
    phone_server::{CLOSE_AGAIN, CLOSE_NOT_PAIRED, Hangup, REMOVED, Server, Sockets},
};

/// How soon a listener that could not start tries again.
const RETRY: Duration = Duration::from_secs(5);
/// How often a listener on a name looks up the name again, so a machine
/// whose address changed listens on the new one.
const RESOLVE_EVERY: Duration = Duration::from_secs(30);
/// How long `tailscale status` may take.
const TAILSCALE_TIMEOUT: Duration = Duration::from_secs(3);

/// The marker the migration leaves, in the data directory, while Settings
/// has still to say once that relays are now on.
pub(crate) const NOTICE_FILE: &str = "phones-relays-notice";

/// The marker written in the data directory once a relay reports another
/// endpoint connected with this computer's connection key; persists across
/// restarts until `phone_reset` or a full reset. Older daemons ignore it.
pub(crate) const DUPLICATE_KEY_FILE: &str = "phones-duplicate-key";

/// Needs-you card title shown when a duplicate connection key is detected.
pub(crate) const DUPLICATE_KEY_TITLE: &str = "Another computer is using this connection key";

const DUPLICATE_KEY_TEXT: &str = "A relay reported another River Pilot connecting with this computer's phone connection key. This usually means River Pilot's data folder was copied to another computer or VM, or the key was stolen. Check your other machines, then reset the connection key in Settings → Phones. Every phone will need to pair again.";

/// Where phones connect over `wss://`, from `phones.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listen {
    pub(crate) address: String,
    pub(crate) port: u16,
}

/// The `wss://` listener as Settings shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Listener {
    #[default]
    Off,
    /// On, but not listening on `address`: `error` says why. It tries
    /// again.
    Waiting {
        address: String,
        port: u16,
        error: String,
    },
    /// Listening on `bound`, the addresses `address` stood for.
    #[serde(rename_all = "camelCase")]
    Listening {
        address: String,
        port: u16,
        bound: Vec<String>,
        /// Whether every bound address is one only a private network
        /// reaches; false warns that the internet may reach it.
        private: bool,
    },
}

struct Control {
    listen: watch::Sender<Option<Listen>>,
    listener: Mutex<Listener>,
    /// The pairing codes open now, which only the Iroh path pairs with.
    offers: Arc<Offers>,
    /// The `wss://` path's connected phones.
    sockets: Arc<Sockets>,
    /// The Iroh path's connected phones.
    lines: Arc<Lines>,
    /// Which paired phone each transport key is, for the Iroh endpoint's
    /// admission; loaded from the rows as the phones' thread starts.
    transports: Arc<Transports>,
    /// The `wss://` listener generation serving now, if one is.
    current: Mutex<Option<Arc<Server>>>,
    /// Serializes connection-key resets so concurrent calls never interleave
    /// `halt`/`resume` or delete each other's new keys.
    reset_lock: tokio::sync::Mutex<()>,
}

static CONTROL: LazyLock<Control> = LazyLock::new(|| {
    // A phone's connections are capped across both paths together.
    let sockets = Arc::new(Sockets::default());
    let lines: Arc<Lines> = Arc::default();
    sockets.pair_with(lines.clone());
    lines.pair_with(sockets.clone());
    Control {
        listen: watch::Sender::new(None),
        listener: Mutex::new(Listener::Off),
        offers: Arc::new(Offers::default()),
        sockets,
        lines,
        transports: Arc::default(),
        current: Mutex::new(None),
        reset_lock: tokio::sync::Mutex::new(()),
    }
});

/// The pairing codes open now.
pub(crate) fn offers() -> Arc<Offers> {
    CONTROL.offers.clone()
}

/// The transport keys of paired phones.
pub(crate) fn transports() -> Arc<Transports> {
    CONTROL.transports.clone()
}

/// Whether the endpoint knows `transport`, a paired phone's transport key.
#[cfg(test)]
pub(crate) fn knows_transport(transport: &str) -> bool {
    CONTROL.transports.knows(transport)
}

/// The Iroh path's connected phones.
pub(crate) fn lines() -> Arc<Lines> {
    CONTROL.lines.clone()
}

/// The `wss://` path's connected phones, for a test's listener.
#[cfg(test)]
pub(crate) fn offers_for_test() -> &'static Offers {
    &CONTROL.offers
}

#[cfg(test)]
pub(crate) fn sockets() -> Arc<Sockets> {
    CONTROL.sockets.clone()
}

/// The TLS identity the `wss://` listener serves now, for a test's phone to
/// pin.
#[cfg(test)]
pub(crate) fn wss_identity() -> Option<Arc<Identity>> {
    CONTROL
        .current
        .lock()
        .as_ref()
        .map(|server| server.identity.clone())
}

/// Where phones connect over `wss://` while `phones.toml` names an address
/// and phones are allowed: before the migration, by `phones.toml` alone;
/// after it, only on a computer that served `wss://` before (`moved`, the
/// move's marker). A `phones.toml` this build writes for a rollback
/// (`provide_fallback`) is never served here.
pub(crate) fn wanted(
    phones: &crate::config::Phones,
    connections: Option<&Connections>,
    moved: bool,
) -> Option<Listen> {
    let address = phones.address.trim();
    let allowed = match connections {
        None => true,
        Some(connections) => moved && connections.phones_enabled(),
    };
    (allowed && phones.enabled && !address.is_empty() && phones.port != 0).then(|| Listen {
        address: address.to_owned(),
        port: phones.port,
    })
}

/// Holds `configure_locked` right after reading `core.state.config` and before
/// applying settings to `phone_endpoint`, for testing concurrent config saves
/// racing non-publishing `phones::configure` callers.
#[cfg(test)]
pub(crate) static CONFIGURE_READ_GATE: Mutex<
    Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
> = Mutex::new(None);

#[cfg(test)]
fn pause_configure_read() {
    let gate = CONFIGURE_READ_GATE.lock().take();
    if let Some((reached, resume)) = gate {
        let _ = reached.send(());
        let _ = resume.recv();
    }
}

/// Applies the phones' settings from the current config: both paths, and,
/// with phones off on both, the end of every open code.
///
/// Serialized under `config::with_apply_lock` (`PUBLISH`) so non-publishing
/// callers (`ProbeLease::drop`, `acquire_probe_lease`, startup, `iroh_hosts`)
/// never apply an older settings snapshot after a newer save or reload.
pub fn configure(core: &Core) {
    #[cfg(test)]
    if !phone_test_owns(core) {
        return;
    }
    crate::config::with_apply_lock(|| configure_locked(core));
}

/// [`configure`] for callers already holding `config::with_apply_lock`
/// (`PUBLISH`), such as `config::apply_published_with_secrets`.
pub(crate) fn configure_locked(core: &Core) {
    #[cfg(test)]
    assert!(
        crate::config::holds_publish(),
        "phones::configure_locked requires config::PUBLISH"
    );
    // Under in-process `cargo test`, unrelated suites (`config_tests`,
    // `session_tests`, `usage_send_tests`, etc.) call `apply_published` on
    // their own `Core`s concurrently with phone tests. Ignore `Core`s that do
    // not belong to a phone test so they never clobber `CONTROL` or spawn
    // `after_settings` against the phone test's config directory.
    #[cfg(test)]
    if !phone_test_owns(core) {
        return;
    }
    #[cfg(test)]
    CONFIGURED.lock().push(Arc::as_ptr(&core.state) as usize);
    if crate::config::is_closed(core) {
        CONTROL.offers.clear_with(&Refusal::new(CLOSE_OFF, "off"));
        crate::phone_endpoint::want(core, None);
        CONTROL.listen.send_if_modified(|current| {
            let changed = current.is_some();
            *current = None;
            changed
        });
        return;
    }
    let (listen, connections, shared_daemon) = {
        let config = core.state.config.lock();
        (
            wanted(
                &config.phones,
                config.connections.as_ref(),
                config.phones_moved,
            ),
            config.connections.clone(),
            config.shared_daemon.enabled,
        )
    };
    #[cfg(test)]
    pause_configure_read();
    let iroh_hosts = crate::iroh_hosts::sync_allowed_from_disk();
    // A phone paired during a rollback is served again, and the rollback's
    // fallback follows the settings: the listen addresses, the port, phones
    // on or off.
    #[cfg(test)]
    {
        let active = AfterSettingsActive::enter();
        let handle = core
            .runtime()
            .clone()
            .spawn(after_settings_tracked(core.clone(), active));
        TEST_TASKS.lock().push(handle.abort_handle());
    }
    #[cfg(not(test))]
    core.runtime().clone().spawn(after_settings(core.clone()));
    let phones_on = connections
        .as_ref()
        .is_some_and(Connections::phones_enabled);
    let ssh_inbound = !iroh_hosts.allow.is_empty();
    let ssh_outbound =
        !shared_daemon && (!iroh_hosts.dial.is_empty() || crate::phone_endpoint::has_probe_lease());
    CONTROL
        .offers
        .set_direct_offers_enabled(!shared_daemon && !core.state.peers.is_shared());
    if listen.is_none() && !phones_on {
        CONTROL.offers.clear_with(&Refusal::new(CLOSE_OFF, "off"));
    }
    let team_on = !shared_daemon
        && !core.state.peers.is_shared()
        && crate::team_sharing::team_iroh_wanted(core);
    let needs = (phones_on || ssh_inbound || ssh_outbound || team_on).then(|| {
        crate::phone_endpoint::EndpointNeeds {
            settings: connections.unwrap_or_default(),
            phones: phones_on,
            ssh_inbound,
            ssh_outbound,
            team: team_on,
        }
    });
    crate::phone_endpoint::want(core, needs);
    crate::team_sharing::sync_directory_reconcile_worker(core);
    CONTROL.listen.send_if_modified(|current| {
        let changed = *current != listen;
        *current = listen;
        changed
    });
}

/// Runs both paths for the life of the process: the Iroh endpoint while
/// phones are allowed, and the `wss://` listener while `phones.toml` names
/// where phones paired before connect.
pub(crate) async fn supervise(core: Core) {
    #[cfg(test)]
    own_core_for_test(&core);
    {
        let root = core.state.root.clone();
        let host = core.state.store.lock().host.clone();
        let config_file = crate::config::file_for(&core);
        #[cfg(test)]
        let core_check = core.clone();
        #[cfg(test)]
        let _write = enter_background_write();
        let forgot = tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            let _write = _write;
            #[cfg(test)]
            {
                crate::config::with_saves_lock(|| {
                    if !phone_test_owns(&core_check) {
                        return Ok(false);
                    }
                    forget_an_older_reset(&root, &config_file, &host)
                })
            }
            #[cfg(not(test))]
            {
                forget_an_older_reset(&root, &config_file, &host)
            }
        })
        .await;
        match forgot {
            Ok(Ok(false)) => {}
            Ok(Ok(true)) => {
                info!(
                    "a Full reset by a build from before Iroh ran here: the connection key it left is replaced, and its move's notice and marker are gone"
                );
                crate::config::reload(&core);
            }
            Ok(Err(error)) => warn!(
                error = %format!("{error:#}"),
                "clearing what a Full reset by an older build left; the endpoint refuses the old key until this succeeds"
            ),
            Err(error) => warn!(error = %error, "clearing what an older Full reset left"),
        }
    }
    {
        let core = core.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let store = core.state.store.lock();
            CONTROL.transports.load_into(&store)
        })
        .await;
        if !matches!(loaded, Ok(Ok(()))) {
            warn!(
                "reading the paired phones' transport keys; their connections wait with strangers until they register again"
            );
        }
    }
    migrate(&core, None).await;
    log_migration_notice(&core);
    let duplicate_key_watcher = watch_duplicate_key(&core);
    let endpoint_supervisor = tokio::spawn(crate::phone_endpoint::supervise(core.clone()));
    #[cfg(test)]
    {
        let mut tasks = TEST_TASKS.lock();
        tasks.push(duplicate_key_watcher.abort_handle());
        tasks.push(endpoint_supervisor.abort_handle());
    }
    struct AbortOnDrop([tokio::task::JoinHandle<()>; 2]);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            for handle in &self.0 {
                handle.abort();
            }
        }
    }
    let _children = AbortOnDrop([duplicate_key_watcher, endpoint_supervisor]);
    configure(&core);
    let mut listen = CONTROL.listen.subscribe();
    loop {
        let wanted = listen.borrow_and_update().clone();
        let Some(wanted) = wanted else {
            set_listener(&core, Listener::Off);
            if listen.changed().await.is_err() {
                return;
            }
            continue;
        };
        let mut serving = Box::pin(serve(&core, &wanted));
        let outcome = tokio::select! {
            outcome = &mut serving => outcome,
            _ = listen.changed() => Ok(()),
        };
        // While its tasks still run, so its phones hear why.
        let hangup = match &*listen.borrow() {
            None => Hangup {
                code: CLOSE_OFF,
                reason: "Phones were turned off on this River Pilot".into(),
            },
            Some(now) if *now != wanted => Hangup {
                code: CLOSE_OFF,
                reason: "This River Pilot now takes phones at another address".into(),
            },
            Some(_) => Hangup {
                code: CLOSE_AGAIN,
                reason: "This River Pilot is listening again; reconnect".into(),
            },
        };
        stop(hangup).await;
        drop(serving);
        if let Err(error) = outcome {
            let error = format!("{error:#}");
            warn!(address = %wanted.address, port = wanted.port, %error, "phones cannot connect");
            set_listener(
                &core,
                Listener::Waiting {
                    address: wanted.address.clone(),
                    port: wanted.port,
                    error,
                },
            );
            tokio::select! {
                () = sleep(RETRY) => {}
                _ = listen.changed() => {}
            }
        }
    }
}

/// Listens on `listen` until its addresses change (`Ok`) or it cannot.
async fn serve(core: &Core, listen: &Listen) -> Result<()> {
    let root = core.state.root.clone();
    let identity = tokio::task::spawn_blocking(move || Identity::load_or_create(&root))
        .await
        .context("joining the phone TLS key")??;
    let identity = Arc::new(identity);
    let addresses = resolve(&listen.address).await?;
    let listeners = crate::phone_server::bind(&addresses, listen.port).await?;
    let server = Arc::new(Server::new(
        core.clone(),
        identity.clone(),
        host_info(core),
        CONTROL.offers.clone(),
        CONTROL.sockets.clone(),
        core.state.phone_feed.clone(),
    )?);
    *CONTROL.current.lock() = Some(server.clone());
    struct ClearCurrentOnDrop(Arc<Server>);
    impl Drop for ClearCurrentOnDrop {
        fn drop(&mut self) {
            let mut current = CONTROL.current.lock();
            if current
                .as_ref()
                .is_some_and(|now| Arc::ptr_eq(now, &self.0))
            {
                *current = None;
            }
        }
    }
    let _clear_current = ClearCurrentOnDrop(server.clone());
    let bound: Vec<String> = addresses.iter().map(ToString::to_string).collect();
    info!(address = %listen.address, port = listen.port, ?bound, "phones may connect");
    // A name the first start could not resolve becomes the Iroh endpoint's
    // addresses now that it does.
    migrate(core, Some(&addresses)).await;
    crate::phone_endpoint::set_wss(Some(WssDetails {
        url: wss_url(&listen.address, listen.port),
        pin: identity.pin_text(),
    }));
    set_listener(
        core,
        Listener::Listening {
            address: listen.address.clone(),
            port: listen.port,
            private: addresses.iter().all(|address| private(*address)),
            bound,
        },
    );
    let mut tasks = tokio::task::JoinSet::new();
    for listener in listeners {
        tasks.spawn(server.clone().accept(listener));
    }
    loop {
        sleep(RESOLVE_EVERY).await;
        match resolve(&listen.address).await {
            Ok(now) if now != addresses => {
                info!(address = %listen.address, "the phone address now stands for other addresses; listening again");
                // While this generation's tasks still run, so its phones
                // hear why before the tasks go with `tasks`.
                server
                    .close(Hangup {
                        code: CLOSE_AGAIN,
                        reason: "This River Pilot is listening again; reconnect".into(),
                    })
                    .await;
                return Ok(());
            }
            _ => {}
        }
    }
}

/// Ends the `wss://` listener generation serving now, if one is: no
/// handshake under way is admitted, and every phone on it hears `reason`.
async fn stop(hangup: Hangup) {
    crate::phone_endpoint::set_wss(None);
    let current = CONTROL.current.lock().take();
    if let Some(server) = current {
        server.close(hangup).await;
    }
}

/// Ends both paths as the daemon stops or restarts: phones on Iroh hear
/// 4006 and come back at once to the next daemon. Waits at most `DRAIN`
/// for them to hear it.
pub async fn stopping() {
    let _ =
        crate::phone_endpoint::halt(Close::restarting(), Some(crate::phone_server::DRAIN)).await;
}

/// Turns `phones.toml` into `connections.toml` the first time an updated
/// daemon starts on a computer that used phones before: phones stay on or
/// off as they were, on the same port, at the addresses `address` stood
/// for, now with n0's public relays and lookup. A name that resolves to
/// nothing now waits for the `wss://` listener to resolve it
/// (`resolved`). Nothing on a computer that never used phones, or after
/// the first time.
pub(crate) async fn migrate(core: &Core, resolved: Option<&[IpAddr]>) {
    #[cfg(test)]
    if HOLD_MIGRATION.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let (phones, migrated) = {
        let config = core.state.config.lock();
        (config.phones.clone(), config.connections.is_some())
    };
    if migrated || !crate::config::Phones::path(&crate::config::file_for(core)).exists() {
        return;
    }
    let address = phones.address.trim();
    let listen = match address.trim_start_matches('[').trim_end_matches(']') {
        "" | "0.0.0.0" | "::" => Listen_::All,
        text => match (text.parse::<IpAddr>(), resolved) {
            (Ok(ip), _) => Listen_::Addresses(vec![ip]),
            (Err(_), Some(addresses)) => Listen_::Addresses(addresses.to_vec()),
            (Err(_), None) => match resolve(address).await {
                Ok(addresses) => Listen_::Addresses(addresses),
                // Not known yet: the move waits, phones on or off, and
                // nothing falls back to a fresh install's every interface.
                // With phones on, the listener runs it once it resolves the
                // name; otherwise the next start, or `phone_migrate`.
                Err(_) => return,
            },
        },
    };
    if let Err(error) = write_move(core, address, listen).await {
        warn!(error = %format!("{error:#}"), "migrating phones.toml");
    }
}

/// Writes the move from `phones.toml` with `listen`, the addresses
/// `address` stood for: from what `phones.toml` says as it is written, on
/// the same port, with n0's public relays and lookup, and router port
/// mapping off (the older path never asked the router for anything).
/// Phones stay on only where they were on at an address: with none, the
/// older path never listened, and the move starts nothing. False when
/// phones had moved already, or `phones.toml` names another address by
/// then (the move runs again for that one).
pub(crate) async fn write_move(core: &Core, address: &str, listen: Listen_) -> Result<bool> {
    let address = address.trim().to_owned();
    let moved = {
        let core = core.clone();
        #[cfg(test)]
        let _write = enter_background_write();
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            let _write = _write;
            crate::config::migrate_connections(&core, |phones| {
                if phones.address.trim() != address {
                    return Ok(None);
                }
                let moved = Connections {
                    phones: Some(moved_on(phones)),
                    relays: Relays::Public,
                    lookup: Some(Lookup::Public),
                    listen,
                    port: phones.port,
                    // A moved computer never asked its router for anything
                    // on the older path, so keep it explicitly off here too.
                    port_mapping: Some(false),
                };
                moved.validate()?;
                serde_json::to_value(&moved)
                    .map(Some)
                    .context("writing the phones' moved settings")
            })
        })
        .await
        .context("joining the phones' move")??
    };
    let Some(phones) = moved else {
        return Ok(false);
    };
    let on = moved_on(&phones);
    if on && let Err(error) = fs_err::write(notice_path(core), b"relays\n") {
        warn!(%error, "leaving the phones' migration notice");
    }
    changed(core);
    info!(
        phones = on,
        port = phones.port,
        "phones now connect over Iroh; phones.toml stays for phones still on wss://"
    );
    Ok(true)
}

/// Whether phones stay on as `phones` moves: on, at an address.
fn moved_on(phones: &crate::config::Phones) -> bool {
    phones.enabled && !phones.address.trim().is_empty()
}

/// `phone_migrate`: runs the move now, listening on `listen` the user
/// chose, for an address that will not resolve again. Only while the move
/// waits; refused once phones have moved, or on a computer that never used
/// `phones.toml`.
async fn migrate_to(core: &Core, listen: Listen_) -> Result<Value> {
    let (phones, waiting) = {
        let config = core.state.config.lock();
        (config.phones.clone(), config.phones_moving.is_some())
    };
    if !waiting {
        bail!(
            "Phones are not waiting to move to the new connection; choose where they listen in Settings"
        );
    }
    if !write_move(core, &phones.address, listen).await? {
        bail!(
            "Phones have moved to the new connection already, or phones.toml names another address now; choose where they listen in Settings"
        );
    }
    Ok(json!({}))
}

/// Where the `wss://` path listens now, if anywhere.
#[cfg(test)]
pub(crate) fn listening() -> Option<Listen> {
    CONTROL.listen.borrow().clone()
}

/// Why [`provide_fallback`] runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provide {
    /// A phone is about to be allowed.
    Pairing,
    /// The settings changed, or the daemon started: only a computer with a
    /// paired phone has its fallback provided again; with none, it is left
    /// as it is.
    Settings,
}

/// Provides for a rollback to a build from before Iroh, on a computer that
/// never served `wss://` (neither waiting to move nor moved): one whose
/// `listen` is an address list the user chose gets `phones.toml` naming one
/// of those addresses (or this machine's MagicDNS name, when the list is
/// exactly its Tailscale addresses) and the endpoint's port, with phones on
/// or off as they are, and the phone TLS key; its phones are told that
/// address and the key's pin in their welcome (`fallback`). A build from
/// before Iroh reads `phones.toml` and the rows and serves those phones over
/// `wss://`, so none pairs again. This build never serves that
/// `phones.toml` ([`wanted`]).
/// One `provide_fallback` run at a time, each reading the settings as they are
/// when it starts, so an earlier run never leaves its older address after a
/// later one.
static FALLBACK_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn provide_fallback(core: Core, why: Provide) {
    let _one = FALLBACK_LOCK.lock().await;
    match provision(&core, why).await {
        Ok(fallback) => crate::phone_endpoint::set_fallback(fallback),
        Err(error) => {
            warn!(error = %format!("{error:#}"), "providing the phones' fallback for a rollback");
        }
    }
}

/// What the phones' settings ask for after each change and at the start:
/// a computer a phone paired with over `wss://` during a rollback serves
/// `wss://` again ([`mark_a_rollbacks_pairing`]), then the rollback's
/// fallback follows the settings.
async fn after_settings(core: Core) {
    let marked = {
        let core = core.clone();
        let config_file = crate::config::file_for(&core);
        #[cfg(test)]
        let _blocking = enter_background_write();
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            let _blocking = _blocking;
            #[cfg(test)]
            {
                crate::config::with_saves_lock(|| {
                    if !phone_test_owns(&core) {
                        return Ok(false);
                    }
                    mark_a_rollbacks_pairing(&core, &config_file)
                })
            }
            #[cfg(not(test))]
            {
                mark_a_rollbacks_pairing(&core, &config_file)
            }
        })
        .await
    };
    match marked {
        Ok(Ok(false)) => {}
        Ok(Ok(true)) => {
            info!(
                "a phone paired over wss:// while an older build ran here: wss:// is served again"
            );
            crate::config::reload(&core);
        }
        Ok(Err(error)) => warn!(
            error = %format!("{error:#}"),
            "checking for a phone paired during a rollback"
        ),
        Err(error) => warn!(error = %error, "checking for a phone paired during a rollback"),
    }
    provide_fallback(core, Provide::Settings).await;
}

/// A build from before Iroh pairs a phone over `wss://` with a row of its
/// own, which has neither a transport key nor a pairing id: every pairing
/// this build makes over Iroh has both, and a row whose transport key
/// another phone took keeps its pairing id. So on a computer that has
/// `connections.toml` but never served `wss://` (no move's marker), a row
/// with neither is a phone paired during a rollback, and that phone knows
/// only `wss://`. The
/// move's marker is written, so this build serves `phones.toml`'s address
/// again, which the older build listened on: the one this build provided,
/// inside the user's list, or the one the user set in the older build's
/// Settings. The phone is offered Iroh there and moves. Returns whether the
/// marker was written.
pub(crate) fn mark_a_rollbacks_pairing(core: &Core, config_path: &Path) -> Result<bool> {
    let marker = crate::config::moved_marker_path(config_path);
    if marker.exists() || !crate::config::connections_path(config_path).exists() {
        return Ok(false);
    }
    let from_a_rollback = core
        .state
        .store
        .lock()
        .paired_phones()?
        .iter()
        // A build from before Iroh writes neither field. A pairing over Iroh
        // sets both, and a phone that takes another's transport key leaves
        // that older row its pairing (`release_transport`), so a row
        // without a transport key but with a pairing came from Iroh.
        .any(|phone| phone.transport_id.is_none() && phone.pairing.is_none());
    if !from_a_rollback {
        return Ok(false);
    }
    crate::config::replace_file(
        &marker,
        "A phone paired over wss:// while a build from before Iroh ran here.\n",
    )?;
    Ok(true)
}

/// Holds `provision` right before writing `phones.toml`, for testing
/// concurrent settings saves racing fallback provisioning.
#[cfg(test)]
pub(crate) static PROVISION_GATE: Mutex<
    Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
> = Mutex::new(None);

async fn provision(core: &Core, why: Provide) -> Result<Option<WssDetails>> {
    let (connections, moved) = {
        let config = core.state.config.lock();
        (config.connections.clone(), config.phones_moved)
    };
    // Waiting to move, or moved: `phones.toml` is the one the user chose,
    // and `wss://` is served from it already.
    let Some(connections) = connections.filter(|_| !moved) else {
        return Ok(None);
    };
    let river_pilot_net::settings::Listen::Addresses(list) = &connections.listen else {
        // Every network, or a fresh install: nothing is provided, as no
        // address the user chose would bound a rollback's listener. A phone
        // first paired over Iroh here pairs again after a rollback.
        // Confirmed by the maintainer, Nov 30, 2026.
        return Ok(None);
    };
    if connections.port == 0 {
        // The first start saves the port it binds; this runs again then.
        return Ok(None);
    }
    if why == Provide::Settings {
        let core = core.clone();
        let paired = tokio::task::spawn_blocking(move || {
            core.state
                .store
                .lock()
                .paired_phones()
                .map(|phones| !phones.is_empty())
        })
        .await
        .context("joining the paired phones' read")??;
        if !paired {
            // Left as it is: a pairing's own run may have provided it a
            // moment before its phone's row is written.
            return Ok(crate::phone_endpoint::reach().fallback);
        }
    }
    let tailscale = if list.iter().any(|ip| in_tailscale_range(*ip)) {
        tailscale().await
    } else {
        None
    };
    let Some(address) = fallback_address(list, tailscale.as_ref()) else {
        return Ok(None);
    };
    let root = core.state.root.clone();
    let identity = tokio::task::spawn_blocking(move || Identity::load_or_create(&root))
        .await
        .context("joining the phone TLS key")??;
    #[cfg(test)]
    {
        let gate = PROVISION_GATE.lock().take();
        if let Some((reached, go)) = gate {
            reached.notify_one();
            go.notified().await;
        }
    }
    let port = {
        let core = core.clone();
        let expected_listen = connections.listen.clone();
        let address = address.clone();
        #[cfg(test)]
        let _blocking = AfterSettingsActive::enter();
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            let _blocking = _blocking;
            crate::config::save_phones_fallback(&core, &expected_listen, &address)
        })
        .await
        .context("joining phones.toml rollback write")?
        .context("writing phones.toml for a rollback")?
    };
    let Some(port) = port else {
        return Ok(None);
    };
    Ok(Some(WssDetails {
        url: wss_url(&address, port),
        pin: identity.pin_text(),
    }))
}

/// The one address in `list` a build from before Iroh listens on after a
/// rollback, which takes one: this machine's MagicDNS name when the list is
/// exactly its Tailscale addresses (the name stands for all of them there),
/// the address when there is one, or else the first IPv4 address. Never one
/// outside the list; none when the list has none such a build can listen on
/// (a link-local address needs an interface it cannot name).
pub(crate) fn fallback_address(list: &[IpAddr], tailscale: Option<&Tailscale>) -> Option<String> {
    let usable: Vec<IpAddr> = list
        .iter()
        .copied()
        .filter(|ip| !ip.is_unspecified() && !is_link_local(*ip))
        .collect();
    if let Some(tailscale) = tailscale
        && let Some(name) = tailscale.dns_name.as_deref()
        && !list.is_empty()
    {
        let mut ours: Vec<IpAddr> = tailscale.addresses.clone();
        let mut chosen: Vec<IpAddr> = list.to_vec();
        ours.sort();
        ours.dedup();
        chosen.sort();
        chosen.dedup();
        if ours == chosen {
            return Some(name.trim_end_matches('.').to_owned());
        }
    }
    match usable.as_slice() {
        [] => None,
        [one] => Some(one.to_string()),
        several => several
            .iter()
            .find(|ip| ip.is_ipv4())
            .or(several.first())
            .map(ToString::to_string),
    }
}

/// A Full reset run by a build from before Iroh mints a new host id and a
/// new store, and removes the settings files and the keys it knows, but not
/// what this build added: the connection key, the move's marker beside
/// `connections.toml` and its notice. The key's record names the host it
/// was made for (`crate::iroh_key::HOST_FILE`): at each start, before the
/// move, a record naming another host means such a reset ran here, and all
/// three go, so the computer's Iroh identity does not outlive the reset;
/// the endpoint makes a new key as it starts. A start, an update, a history
/// deletion and a snapshot restored here all keep the host id, so they never
/// trip it. The record is written for `host` either way. Returns whether a
/// reset was found.
pub(crate) fn forget_an_older_reset(root: &Path, config_path: &Path, host: &str) -> Result<bool> {
    let recorded = crate::iroh_key::recorded_host(root)?;
    if recorded.as_deref() == Some(host) {
        return Ok(false);
    }
    let reset = recorded.is_some();
    if reset {
        crate::iroh_key::remove_key(root)?;
        crate::private_file::remove(&root.join(NOTICE_FILE), "the phones' migration notice")?;
        crate::private_file::remove(
            &root.join(DUPLICATE_KEY_FILE),
            "the duplicate connection key warning",
        )?;
        crate::private_file::remove(
            &crate::config::moved_marker_path(config_path),
            "the phones' move marker",
        )?;
    }
    crate::iroh_key::record_host(root, host)?;
    Ok(reset)
}

/// Holds the move from `phones.toml` back, for a test of what waits on it.
#[cfg(test)]
pub(crate) static HOLD_MIGRATION: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// `connections.toml`'s `Listen`, beside this module's own.
type Listen_ = river_pilot_net::settings::Listen;

fn notice_path(core: &Core) -> PathBuf {
    core.state.root.join(NOTICE_FILE)
}

/// Logs an actionable startup notice for headless daemons while the one-time
/// relay migration notice has not been dismissed.
fn log_migration_notice(core: &Core) {
    if notice_path(core).exists() {
        info!(
            "phones moved to Iroh with n0.computer's public relays (relays see addresses and timing, never content); run `river-pilot-daemon phones enable --relays none` to disable relays, or `river-pilot-daemon phones dismiss-notice` to dismiss this notice"
        );
    }
}

pub(crate) fn duplicate_key_path(core: &Core) -> PathBuf {
    core.state.root.join(DUPLICATE_KEY_FILE)
}

/// Holds `watch_duplicate_key` right after receiving a notify permit and
/// before acquiring `CONTROL.reset_lock`, for a test of `note_duplicate_key`
/// racing `phone_reset`.
#[cfg(test)]
pub(crate) static DUPLICATE_KEY_GATE: Mutex<
    Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
> = Mutex::new(None);

/// Notified at the end of each `watch_duplicate_key` iteration; for tests.
#[cfg(test)]
pub(crate) static DUPLICATE_KEY_DONE: LazyLock<tokio::sync::Notify> =
    LazyLock::new(tokio::sync::Notify::new);

/// Restores any persisted duplicate-key marker at startup and wires
/// `RelayHealth`'s hook to persist the marker, raise the Needs-you card, and
/// push live `river-pilot-phones` updates to open Settings windows. Never runs or
/// writes while River Pilot runs closed.
fn watch_duplicate_key(core: &Core) -> tokio::task::JoinHandle<()> {
    let notify = Arc::new(tokio::sync::Notify::new());
    {
        let notify = notify.clone();
        river_pilot_net::log_filter::on_duplicate_key(move || notify.notify_one());
    }
    let already_flagged = !core
        .state
        .settings_closed
        .load(std::sync::atomic::Ordering::Acquire)
        && (river_pilot_net::log_filter::duplicate_key() || duplicate_key_path(core).exists());
    if already_flagged {
        river_pilot_net::log_filter::mark_duplicate_key();
        notify.notify_one();
    }
    let core = core.clone();
    tokio::spawn(async move {
        loop {
            notify.notified().await;
            #[cfg(test)]
            {
                let gate = DUPLICATE_KEY_GATE.lock().take();
                if let Some((reached, go)) = gate {
                    reached.notify_one();
                    go.notified().await;
                }
            }
            let raised = {
                // Serialize against `reset()` so an in-flight write finishes
                // before `reset()` removes the marker and any queued permit
                // waking after a successful reset sees `duplicate_key() == false`.
                let _guard = CONTROL.reset_lock.lock().await;
                if core
                    .state
                    .settings_closed
                    .load(std::sync::atomic::Ordering::Acquire)
                    || !river_pilot_net::log_filter::duplicate_key()
                {
                    false
                } else {
                    let path = duplicate_key_path(&core);
                    if !path.exists() {
                        let persisted = tokio::task::spawn_blocking(move || {
                            crate::private_file::write(
                                &path,
                                b"duplicate\n",
                                "the duplicate connection key warning",
                            )
                        })
                        .await;
                        if let Err(error) = persisted
                            .map_err(anyhow::Error::from)
                            .and_then(|inner| inner)
                        {
                            warn!(error = %format!("{error:#}"), "persisting duplicate connection key marker");
                        }
                    }
                    crate::errors::needs_you(&core, DUPLICATE_KEY_TITLE, DUPLICATE_KEY_TEXT);
                    true
                }
            };
            if raised {
                changed(&core);
            }
            #[cfg(test)]
            DUPLICATE_KEY_DONE.notify_waiters();
        }
    })
}

/// Removes the migration notice's marker, once Settings has shown it.
fn dismiss_notice(core: &Core) -> Result<()> {
    crate::private_file::remove(&notice_path(core), "the phones' migration notice")
}

/// The resolution of `address`, by this machine's rules. This machine's
/// addresses only when it is `0.0.0.0` or `::`; this machine's Tailscale
/// addresses when it is this machine's MagicDNS name; otherwise what it
/// resolves to. A name never stands for all addresses.
pub(crate) async fn resolve(address: &str) -> Result<Vec<IpAddr>> {
    let address = address.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = address.parse::<IpAddr>() {
        if matches!(ip, IpAddr::V6(_)) && is_link_local(ip) {
            bail!(
                "{ip} is link-local, which needs an interface to listen on; choose another address"
            );
        }
        return Ok(vec![ip]);
    }
    let usable = |ip: &IpAddr| !ip.is_unspecified() && !is_link_local(*ip);
    if let Some(tailscale) = tailscale().await
        && tailscale
            .dns_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(address))
    {
        let resolved: Vec<IpAddr> = tailscale.addresses.into_iter().filter(usable).collect();
        if resolved.is_empty() {
            bail!("{address} stands for no address this machine can listen on");
        }
        return Ok(resolved);
    }
    let mut resolved: Vec<IpAddr> = tokio::net::lookup_host((address, 0))
        .await
        .with_context(|| format!("looking up {address}"))?
        .map(|socket| socket.ip())
        .filter(usable)
        .collect();
    resolved.sort();
    resolved.dedup();
    if resolved.is_empty() {
        bail!("{address} stands for no address this machine can listen on");
    }
    Ok(resolved)
}

pub(crate) fn host_info(core: &Core) -> river_pilot_relay_protocol::HostInfo {
    river_pilot_relay_protocol::HostInfo {
        id: core.state.host.clone(),
        name: crate::remote_control::computer_name(),
        protocol: river_pilot_relay_protocol::PROTOCOL,
        version: crate::app::label(&core.state.version),
    }
}

fn set_listener(core: &Core, listener: Listener) {
    let mut current = CONTROL.listener.lock();
    if *current == listener {
        return;
    }
    *current = listener;
    drop(current);
    changed(core);
}

/// Tells Settings what changed: a path, a phone paired, connected, left or
/// removed. Reads the store on a blocking thread, so a busy store never
/// holds the runtime phones are served on.
pub(crate) fn changed(core: &Core) {
    // Under in-process `cargo test`, `phone_iroh_tests` runs in parallel
    // without `PhoneTestGuard` and does not observe `river-pilot-phones`; ignore
    // unowned `Core`s so they never increment `TELLERS_STARTED` or steal
    // `STATUS_GATE` from `phones_live_tests`.
    #[cfg(test)]
    if !phone_test_owns(core) {
        return;
    }
    // One teller per core tells Settings, so what it is told comes in the
    // order it was read: a change while a teller runs only marks the status
    // stale, and the teller reads it again once it has told what it read.
    // The last status told is then always one read after the last change.
    let key = Arc::as_ptr(&core.state) as usize;
    {
        let mut tellers = TELLERS.lock();
        let telling = tellers.entry(key).or_default();
        telling.stale = true;
        if telling.running {
            return;
        }
        telling.running = true;
    }
    #[cfg(test)]
    TELLERS_STARTED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let ended = TellerEnds { key, armed: true };
    let core = core.clone();
    core.runtime().clone().spawn_blocking(move || {
        let mut ended = ended;
        loop {
            {
                let mut tellers = TELLERS.lock();
                let Some(telling) = tellers.get_mut(&key) else {
                    ended.armed = false;
                    return;
                };
                if !telling.stale {
                    tellers.remove(&key);
                    ended.armed = false;
                    return;
                }
                telling.stale = false;
            }
            #[cfg(test)]
            if FAIL_A_STATUS
                .lock()
                .take_if(|failing| *failing == key)
                .is_some()
            {
                panic!("a status read that fails, for a test");
            }
            match status(&core) {
                Ok(status) => {
                    #[cfg(test)]
                    hold_a_status_read();
                    let _ = core.emit("river-pilot-phones", status);
                }
                Err(error) => warn!(error = %format!("{error:#}"), "reading the phones' status"),
            }
        }
    });
}

/// For each core whose phones' status Settings is being told: whether it
/// changed since its teller last read it.
static TELLERS: LazyLock<Mutex<std::collections::HashMap<usize, Telling>>> =
    LazyLock::new(Mutex::default);

/// A teller's entry, which goes however the teller ends: a panic reading or
/// telling the status, or a runtime that never starts it, leaves no entry
/// marked running, so the next change starts another teller. A teller that
/// ends as it should removes the entry itself, under the lock, and disarms
/// this, so it never removes a later teller's. No retry: a change marked
/// meanwhile is told with the next one.
struct TellerEnds {
    key: usize,
    armed: bool,
}

impl Drop for TellerEnds {
    fn drop(&mut self) {
        if self.armed {
            TELLERS.lock().remove(&self.key);
        }
        #[cfg(test)]
        if let Some((_, ended)) = TELLER_ENDED.lock().take_if(|(key, _)| *key == self.key) {
            let _ = ended.send(());
        }
    }
}

/// The cores whose phones' settings were applied, for a test of a start
/// that must not apply them.
#[cfg(test)]
pub(crate) static CONFIGURED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// The core whose teller's next status read fails, for a test.
#[cfg(test)]
pub(crate) static FAIL_A_STATUS: Mutex<Option<usize>> = Mutex::new(None);

/// Says when a core's teller has ended, for a test.
#[cfg(test)]
pub(crate) static TELLER_ENDED: Mutex<Option<(usize, std::sync::mpsc::Sender<()>)>> =
    Mutex::new(None);

#[derive(Default)]
struct Telling {
    /// A teller runs for this core.
    running: bool,
    /// The status changed since the teller last read it.
    stale: bool,
}

/// How many tellers have started, for a test of what starts while one runs.
#[cfg(test)]
pub(crate) static TELLERS_STARTED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Holds the next status read before it is told: says it got there, then
/// waits to be let go, for a test of what is told meanwhile.
#[cfg(test)]
pub(crate) static STATUS_GATE: Mutex<
    Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
> = Mutex::new(None);

#[cfg(test)]
fn hold_a_status_read() {
    let gate = STATUS_GATE.lock().take();
    if let Some((reached, resume)) = gate {
        let _ = reached.send(());
        let _ = resume.recv();
    }
}

/// A paired phone as Settings and `river-pilot-daemon phones` list it: what the
/// list shows, each field from where the plan says, and nothing else of
/// the row.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Phone {
    pub id: String,
    pub name: String,
    pub platform: river_pilot_relay_protocol::direct::Platform,
    /// RFC 3339.
    pub paired_at: String,
    /// Its model, OS and app version, as its latest Iroh hello reported
    /// them; none from an older app.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// Whether it has a connection now, on either path.
    pub connected: bool,
    /// How its live or latest connection came: `direct` or `relayed` over
    /// Iroh, or `wss` for the older path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The address this computer saw: a direct path's remote address, or
    /// the TCP peer for `wss://`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    /// What network `ip` is on ([`peer_kind`]): `tailscale`, `lan` or
    /// `public`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_kind: Option<Kind>,
    /// The relay a relayed connection goes through.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    /// The public address the phone reports for itself: its word only,
    /// never verified, and shown only marked "reported by the phone".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_ip: Option<String>,
    /// RFC 3339: when its latest connection opened, moved path, or closed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_active_at: Option<String>,
    /// RFC 3339: when it was last admitted, by any version of the daemon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    /// The linked host that requested this phone's direct pairing offer, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paired_via: Option<String>,
}

impl Phone {
    fn of(row: PairedPhone, connected: bool, paired_via: Option<String>) -> Self {
        let path = row.last_path.clone();
        let (ip, relay) = match path.as_deref() {
            Some(PATH_RELAYED) => (None, row.last_ip.clone()),
            Some(PATH_DIRECT | PATH_WSS) => (row.last_ip.clone(), None),
            _ => (None, None),
        };
        let ip_kind = ip
            .as_deref()
            .and_then(|ip| ip.parse::<IpAddr>().ok())
            .map(peer_kind);
        Self {
            id: row.id,
            name: row.name,
            platform: row.platform,
            paired_at: row.paired_at,
            ip_kind,
            model: row.model,
            os: row.os,
            app_version: row.app_version,
            connected,
            path,
            ip,
            relay,
            reported_ip: row.reported_ip.map(|reported| reported.to_string()),
            last_active_at: row.last_active_at,
            last_seen_at: row.last_seen_at,
            paired_via,
        }
    }

    /// When it was last active, for the list's order.
    fn active(&self) -> &str {
        self.last_active_at
            .as_deref()
            .or(self.last_seen_at.as_deref())
            .unwrap_or(&self.paired_at)
    }
}

/// The paired phones, connected ones first, then the most recently active.
pub fn phones(core: &Core) -> Result<Vec<Phone>> {
    let mut connected = CONTROL.sockets.devices();
    connected.extend(CONTROL.lines.devices());
    let mut phones: Vec<Phone> = core
        .state
        .store
        .lock()
        .paired_phones()?
        .into_iter()
        .map(|row| {
            let live = connected.contains(&row.id);
            let via = row
                .paired_via_host
                .as_deref()
                .and_then(|host| core.state.peers.get(host))
                .map(|peer| crate::phone_pairing::clean_text(&peer.name))
                .filter(|name| !name.is_empty())
                .or_else(|| row.paired_via_name.clone())
                .or_else(|| row.paired_via_host.clone());
            Phone::of(row, live, via)
        })
        .collect();
    phones.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.active().cmp(a.active()))
    });
    Ok(phones)
}

/// What Settings → Phones shows: each path's setting and state, whether
/// the migration notice is still to show, the duplicate-key warning, and
/// the paired phones.
pub fn status(core: &Core) -> Result<Value> {
    let (setting, connections, moving) = {
        let config = core.state.config.lock();
        let connections = match (&config.connections, &config.phones_moving) {
            (Some(c), _) => Some(Connections {
                phones: Some(c.phones_enabled()),
                ..c.clone()
            }),
            // Keep `connections` null while a legacy `phones.toml` move is
            // still pending so CLI/UI migration guards wait for the move. On a
            // fresh install with no pending move, report effective defaults
            // (`phones: false`) so older CLIs' `phones disable` (which skips
            // writing when `status["connections"]` is null) still persist
            // explicit `phones = false`.
            (None, Some(_)) => None,
            (None, None) => Some(Connections {
                phones: Some(false),
                ..Connections::default()
            }),
        };
        (
            config.phones.clone(),
            connections,
            config.phones_moving.clone(),
        )
    };
    let closed = core
        .state
        .settings_closed
        .load(std::sync::atomic::Ordering::Acquire);
    let duplicate_key = !closed
        && (river_pilot_net::log_filter::duplicate_key() || duplicate_key_path(core).exists());
    let (endpoint, wanted_revision, endpoint_revision) = crate::phone_endpoint::snapshot();
    Ok(json!({
        "setting": setting,
        "connections": connections,
        "moving": moving,
        "endpoint": endpoint,
        "wantedRevision": wanted_revision,
        "endpointRevision": endpoint_revision,
        "listener": *CONTROL.listener.lock(),
        "notice": notice_path(core).exists().then_some("relays"),
        "duplicateKey": duplicate_key,
        // This daemon turns phones off by itself once none is paired
        // (`rest`). A window keeps the switch for one that does not say so.
        "rests": true,
        "phones": phones(core)?,
    }))
}

/// Revokes a phone: its row goes in one transaction, so no hello with its
/// key is taken on either path from then on; its connections on both
/// paths close with 4001 at once; its pending Allow ends; its transport
/// key is forgotten. No key changes, and every other phone stays.
pub fn revoke(core: &Core, device: &str) -> Result<bool> {
    let removed = {
        let store = core.state.store.lock();
        crate::phone_approval::revoke(&store, &CONTROL.offers, &CONTROL.transports, device)?
    };
    hang_up(device, token::REVOKED);
    changed(core);
    Ok(removed)
}

fn hang_up_wss(device: &str) {
    CONTROL.sockets.hang_up(
        Some(device),
        &Hangup {
            code: CLOSE_NOT_PAIRED,
            reason: REMOVED.into(),
        },
    );
}

/// Closes `device`'s connections on both paths with 4001 and `token`.
fn hang_up(device: &str, why: &'static str) {
    CONTROL
        .lines
        .hang_up(device, &Close::new(CloseCode::NOT_PAIRED, why));
    hang_up_wss(device);
}

/// Unpairs a phone at its own request (`unpair`), only while its row is
/// still the pairing `generation` its connection was welcomed under: a
/// call from before the phone paired again does nothing. Then its
/// connections on both paths close. True when it was unpaired.
pub(crate) fn unpair(core: &Core, device: &str, generation: &str) -> Result<bool> {
    let removed = {
        let store = core.state.store.lock();
        crate::phone_approval::unpair(&store, &CONTROL.transports, device, generation)?
    };
    if removed {
        unpaired(core, device);
    }
    Ok(removed)
}

/// After a phone's row went at its own request: its connections on both
/// paths close, and Settings hears.
pub(crate) fn unpaired(core: &Core, device: &str) {
    hang_up(device, token::REVOKED);
    changed(core);
    let resting = core.clone();
    #[cfg(test)]
    let _write = enter_background_write();
    core.runtime().spawn_blocking(move || {
        #[cfg(test)]
        let _write = _write;
        rest(&resting);
    });
}

fn spawn_rest_task(core: &Core, task: impl std::future::Future<Output = ()> + Send + 'static) {
    #[cfg(test)]
    {
        if !phone_test_owns(core) {
            return;
        }
        let handle = core.runtime().spawn(task);
        track_test_task(handle.abort_handle());
    }
    #[cfg(not(test))]
    core.runtime().spawn(task);
}

/// Takes `connections.phones` back to unset, its default, where phones are
/// on with none paired and no code open, so nothing runs for them. Every way
/// the last phone goes ends here, and so does a window's code.
///
/// Checked and written under the lock every settings change takes, which
/// making a code takes too ([`while_on`]): no code, of any window, opens
/// between the two. With a code still open, this runs again once none is. A
/// failure is logged; what asked for this has succeeded.
fn rest(core: &Core) {
    let mut open = false;
    let rested =
        crate::config::patch_where_sync(core, json!({"connections": {"phones": null}}), |disk| {
            #[cfg(test)]
            if !phone_test_owns(core) {
                return false;
            }
            if crate::config::is_closed(core)
                || disk.connections.as_ref().and_then(|c| c.phones) != Some(true)
            {
                return false;
            }
            // An Allow pairs under the store's lock: it is seen as the code
            // still open, or as the phone it paired.
            let store = core.state.store.lock();
            if !store.paired_phones().is_ok_and(|phones| phones.is_empty()) {
                return false;
            }
            open = CONTROL.offers.any_open();
            if !open {
                CONTROL.offers.end_expired();
            }
            !open
        });
    match rested {
        Ok(true) => info!("no phone is paired: phones are off until one is"),
        Ok(false) if open => {
            spawn_rest_task(core, rest_once_idle(core.clone()));
        }
        Ok(false) => {}
        Err(error) => warn!(%error, "turning phones off with none paired"),
    }
}

/// [`rest`] once the code `offer` has ended, however it does: it paired a
/// phone, expired, or was closed, also with every window gone. Codes have
/// no timer of their own, so this asks, as often as the window showing the
/// code does.
async fn rest_after(core: Core, offer: String) {
    rest_when(core, || !CONTROL.offers.is_open(&offer)).await;
}

/// [`rest`] once no code is open, a linked computer's included.
async fn rest_once_idle(core: Core) {
    rest_when(core, || !CONTROL.offers.any_open()).await;
}

async fn rest_when(core: Core, ended: impl Fn() -> bool) {
    while !ended() {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    #[cfg(test)]
    let _write = enter_background_write();
    if let Err(error) = tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        let _write = _write;
        rest(&core);
    })
    .await
    {
        warn!(%error, "joining the phones' rest");
    }
}

/// Held while a linked computer's request, which turned phones on, makes its
/// code. Dropped, however the request ends, also given up halfway, it has
/// phones go off again once no code is open, unless one paired.
struct RestLater(Core);

impl Drop for RestLater {
    fn drop(&mut self) {
        spawn_rest_task(&self.0, rest_once_idle(self.0.clone()));
    }
}

/// Runs `open`, which makes a pairing code, only while phones are on, and
/// with no settings change in between, so [`rest`] never ends a new code.
fn while_on<T>(core: &Core, open: impl FnOnce() -> Result<T>) -> Result<T> {
    crate::config::with_apply_lock(|| {
        let on = core
            .state
            .config
            .lock()
            .connections
            .as_ref()
            .is_some_and(Connections::phones_enabled);
        anyhow::ensure!(on, "{PHONES_OFF}");
        open()
    })
}

/// Unpairs every phone and closes every phone on both paths with 4001 and
/// `token`; ends any pairing waiting for Allow. Says how many were paired.
fn revoke_all(core: &Core, why: &'static str) -> Result<usize> {
    let removed = {
        let store = core.state.store.lock();
        crate::phone_approval::revoke_all(&store, &CONTROL.offers, &CONTROL.transports, why)?
    };
    CONTROL
        .lines
        .hang_up_all(&Close::new(CloseCode::NOT_PAIRED, why));
    CONTROL.sockets.hang_up(
        None,
        &Hangup {
            code: CLOSE_NOT_PAIRED,
            reason: if why == token::RESET {
                "This River Pilot reset its connection key. Pair again to reconnect.".into()
            } else {
                REMOVED.into()
            },
        },
    );
    changed(core);
    Ok(removed)
}

/// Allows the pairing attempt `attempt`, the one Allow was clicked on. A
/// phone that paired again has its connections from before, on both paths,
/// closed with 4001, so none of them can act on the new pairing.
fn allow(core: &Core, attempt: &str) -> Result<Value> {
    let phone = {
        let store = core.state.store.lock();
        CONTROL.offers.allow(&store, &CONTROL.transports, attempt)
    };
    let phone = match phone {
        Ok(phone) => phone,
        Err(AllowError::Stale) => {
            bail!("That phone is no longer waiting; this prompt is out of date")
        }
        Err(AllowError::Expired) => {
            bail!("The code expired before Allow; make a new one and scan it again")
        }
        Err(AllowError::Failed(error)) => return Err(error),
    };
    CONTROL.lines.hang_up_other_pairings(
        &phone.id,
        phone.generation(),
        &Close::new(CloseCode::NOT_PAIRED, token::REVOKED),
    );
    hang_up_wss(&phone.id);
    changed(core);
    info!(device = %phone.id, "a phone was allowed and paired");
    Ok(json!({"device": phone.id, "name": phone.name}))
}

/// Renames a paired phone, cleaned as a name a phone gives itself is.
fn rename(core: &Core, device: &str, name: &str) -> Result<Value> {
    let renamed = {
        let store = core.state.store.lock();
        let Some(phone) = store.paired_phone(device)? else {
            bail!("No phone with id {device} is paired with this River Pilot");
        };
        let name = clean_name(name, phone.platform);
        store.rename_phone(device, &name)?;
        name
    };
    changed(core);
    Ok(json!({"name": renamed}))
}

/// A phones call's work, run on a blocking thread.
type Work = Box<dyn FnOnce(&Core) -> Result<Value> + Send>;

/// The calls Settings and `river-pilot-daemon pair` and `phones` make.
pub async fn backend(core: &Core, method: &str, params: &Value) -> Result<Value> {
    let text = |key: &str, what: &str| -> Result<String> {
        params[key]
            .as_str()
            .map(str::to_owned)
            .with_context(|| format!("{what} is required"))
    };
    let blocking = |work: Work| {
        let core = core.clone();
        async move {
            tokio::task::spawn_blocking(move || work(&core))
                .await
                .context("joining a phones call")?
        }
    };
    match method {
        "phones" => {
            let core = core.clone();
            tokio::task::spawn_blocking(move || status(&core))
                .await
                .context("joining the phones' status")?
        }
        "phone_addresses" => Ok(json!({"addresses": addresses().await})),
        "phone_pair" => {
            let offer = blocking(Box::new(pair)).await?;
            // A window turns phones on for its code, and off again after it.
            if params["rest"] == true
                && let Some(id) = offer["offer"].as_str()
            {
                spawn_rest_task(core, rest_after(core.clone(), id.to_owned()));
            }
            Ok(offer)
        }
        "phone_rest" => {
            blocking(Box::new(|core| {
                rest(core);
                Ok(json!({}))
            }))
            .await
        }
        "phone_pair_state" => {
            let offer = text("offer", "An offer id")?;
            Ok(json!(CONTROL.offers.state(&offer)))
        }
        "phone_pair_cancel" => {
            let offer = text("offer", "An offer id")?;
            CONTROL.offers.cancel(&offer);
            Ok(json!({}))
        }
        "phone_allow" => {
            let attempt = text("attempt", "An attempt id")?;
            // Before the Allow, so the phone's welcome, which follows it at
            // once, carries the fallback. It never holds the Allow up: a
            // failure is logged, and the pairing goes on without one.
            if CONTROL.offers.is_waiting(&attempt) {
                provide_fallback(core.clone(), Provide::Pairing).await;
            }
            blocking(Box::new(move |core| allow(core, &attempt))).await
        }
        "phone_deny" => {
            let attempt = text("attempt", "An attempt id")?;
            if !CONTROL.offers.deny(&attempt) {
                bail!("That phone is no longer waiting; this prompt is out of date");
            }
            Ok(json!({}))
        }
        "phone_revoke" => {
            let device = text("id", "A phone id")?;
            blocking(Box::new(move |core| {
                if !revoke(core, &device)? {
                    bail!("No phone with id {device} is paired with this River Pilot");
                }
                rest(core);
                Ok(json!({}))
            }))
            .await
        }
        "phone_rename" => {
            let device = text("id", "A phone id")?;
            let name = text("name", "A name")?;
            blocking(Box::new(move |core| rename(core, &device, &name))).await
        }
        "phone_unpair_all" => {
            blocking(Box::new(|core| {
                let unpaired = revoke_all(core, token::REVOKED)?;
                rest(core);
                Ok(json!({"unpaired": unpaired}))
            }))
            .await
        }
        "phone_notice_dismiss" => {
            dismiss_notice(core)?;
            changed(core);
            Ok(json!({}))
        }
        "phone_reset" => {
            refuse_while_closed(core)?;
            reset(core).await
        }
        "phone_migrate" => {
            refuse_while_closed(core)?;
            let listen = params
                .get("listen")
                .cloned()
                .context("Where phones listen is required: \"all\" or a list of addresses")?;
            let listen: Listen_ = serde_json::from_value(listen)
                .context("Where phones listen must be \"all\" or a list of addresses")?;
            migrate_to(core, listen).await
        }
        other => bail!("Unknown phones call: {other}"),
    }
}

/// Refuses, while River Pilot runs closed (`config::degrade`), what would write
/// the phones' settings or remove their connection key: the move writes
/// `connections.toml`, its marker and its notice, files the supervisor
/// owns, which does not run while closed, and a reset cannot be undone.
/// Both wait for the restart that reads the settings.
fn refuse_while_closed(core: &Core) -> Result<()> {
    if core
        .state
        .settings_closed
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        bail!("{}", crate::config::CLOSED_REFUSAL);
    }
    Ok(())
}

/// Short-lived, device-key-bound `v=2` offer (`Request::PhonePairOffer`).
/// Redacts `link` in `Debug` so the single-use pairing code never leaks.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DevicePairOffer {
    pub link: String,
    pub host: String,
    pub name: String,
    pub expires_at: u64,
}

impl std::fmt::Debug for DevicePairOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevicePairOffer")
            .field("link", &"<redacted>")
            .field("host", &self.host)
            .field("name", &self.name)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

pub(crate) async fn ensure_fallback_for_pairing(core: &Core) {
    #[cfg(test)]
    if !phone_test_owns(core) {
        return;
    }
    provide_fallback(core.clone(), Provide::Pairing).await;
}

pub(crate) async fn on_direct_paired(core: &Core, device: &str) {
    #[cfg(test)]
    if !phone_test_owns(core) {
        return;
    }
    provide_fallback(core.clone(), Provide::Pairing).await;
    hang_up_wss(device);
    changed(core);
}

#[cfg(test)]
pub(crate) async fn lock_fallback_for_test() -> tokio::sync::MutexGuard<'static, ()> {
    FALLBACK_LOCK.lock().await
}

fn same_phone_key(existing: &PairedPhone, key: &crate::phone_pairing::ValidatedP256Key) -> bool {
    base64::Engine::decode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        &existing.public_key,
    )
    .is_ok_and(|stored| crate::phone_pairing::ct_eq(&stored, key.as_bytes()))
}

fn validate_peer_offer(
    core: &Core,
    from: &str,
    public_key: &str,
) -> Result<(
    String,
    crate::phone_pairing::ValidatedP256Key,
    String,
    Option<bool>,
)> {
    refuse_while_closed(core)?;
    let (shared, phones_setting) = {
        let cfg = core.state.config.lock();
        (
            cfg.shared_daemon.enabled,
            cfg.connections.as_ref().and_then(|c| c.phones),
        )
    };
    anyhow::ensure!(
        !core.state.peers.is_shared() && !shared,
        "Shared daemons do not issue direct phone pairing offers"
    );
    let caller = core
        .state
        .peers
        .get(from)
        .with_context(|| format!("Host {from} is not a linked personal peer"))?;
    anyhow::ensure!(
        !caller.is_shared(),
        "Shared host {from} may not request direct phone pairing offers"
    );
    let key = crate::phone_pairing::ValidatedP256Key::decode(public_key)
        .map_err(|r| anyhow::anyhow!("Invalid phone public key: {r}"))?;
    let device = key.device_id();
    let name = crate::remote_control::computer_name();
    {
        let store = core.state.store.lock();
        anyhow::ensure!(
            !store.is_direct_pair_revoked(&device)?,
            "This phone was revoked on {name}; pair it again from its Settings → Phones"
        );
        if let Some(existing) = store.paired_phone(&device)? {
            anyhow::ensure!(
                same_phone_key(&existing, &key),
                "Another phone is already paired on {name} under this key's id"
            );
        }
    }
    anyhow::ensure!(
        phones_setting != Some(false),
        "Phones are turned off on {name}: choose Pair a phone there first"
    );
    let via = crate::phone_pairing::clean_text(&caller.name);
    let via = if via.is_empty() { from.into() } else { via };
    Ok((via, key, name, phones_setting))
}

fn mint_peer_offer(
    core: &Core,
    offers: &Offers,
    ready: Option<(String, crate::phone_iroh::Reach)>,
    from: &str,
    via: String,
    key: crate::phone_pairing::ValidatedP256Key,
    name: String,
) -> Result<Value> {
    let (id, reach) = ready.with_context(|| {
        format!("Phones cannot connect to {name} yet; wait until its connection is ready")
    })?;
    let offer = while_on(core, || {
        offers.open_for_device_if(from, via, key, || {
            !(core.state.peers.is_shared() || core.state.config.lock().shared_daemon.enabled)
        })
    })?;
    let link = link_v2(
        &id,
        &reach.relays,
        &reach.lookup,
        &reach.addrs,
        &offer.code,
        &core.state.host,
        &name,
    );
    Ok(serde_json::to_value(&DevicePairOffer {
        link,
        host: core.state.host.clone(),
        name,
        expires_at: offer.expires_at,
    })?)
}

pub(crate) async fn pair_for_peer(core: &Core, from: &str, public_key: &str) -> Result<Value> {
    let (c, f, k) = (core.clone(), from.to_owned(), public_key.to_owned());
    type Made = Result<Value, (String, Option<RestLater>)>;
    let (name, rest_later) = match tokio::task::spawn_blocking(move || -> Result<Made> {
        let (via, key, name, phones) = validate_peer_offer(&c, &f, &k)?;
        if phones == Some(true)
            && let Some(ready) = crate::phone_endpoint::ready_for_pairing()
        {
            return Ok(Ok(mint_peer_offer(
                &c,
                &CONTROL.offers,
                Some(ready),
                &f,
                via,
                key,
                name,
            )?));
        }
        let mut rest_later = None;
        if phones.is_none() {
            let device = key.device_id();
            let enabled = crate::config::patch_where_sync(
                &c,
                json!({"connections": {"phones": true}}),
                |disk| {
                    !crate::config::is_closed(&c)
                        && !c.state.peers.is_shared()
                        && !disk.shared_daemon.enabled
                        && disk.connections.as_ref().is_none_or(|n| n.phones.is_none())
                        && c.state.peers.get(&f).is_some_and(|p| !p.is_shared())
                        && {
                            let store = c.state.store.lock();
                            store.is_direct_pair_revoked(&device).is_ok_and(|r| !r)
                                && store
                                    .paired_phone(&device)
                                    .is_ok_and(|p| p.is_none_or(|e| same_phone_key(&e, &key)))
                        }
                },
            )?;
            if enabled {
                rest_later = Some(RestLater(c.clone()));
                info!(
                    peer = %f,
                    peer_name = %via,
                    "enabled phones on demand for direct pairing from a linked personal computer"
                );
            } else {
                let (_, _, _, phones_now) = validate_peer_offer(&c, &f, &k)?;
                anyhow::ensure!(
                    phones_now == Some(true),
                    "Phones are turned off on {name}: choose Pair a phone there first"
                );
            }
        }
        Ok(Err((name, rest_later)))
    })
    .await
    .context("phone_pair_offer task ended")??
    {
        Ok(offer) => return Ok(offer),
        Err(waits) => waits,
    };
    let ready =
        crate::phone_endpoint::wait_for_pairing_ready(river_pilot_net::endpoint::STEP_DEADLINE)
            .await
            .with_context(|| {
                format!("Phones cannot connect to {name} yet; wait until its connection is ready")
            })?;
    let (c, f, k) = (core.clone(), from.to_owned(), public_key.to_owned());
    tokio::task::spawn_blocking(move || {
        // Kept until the code is open, which then keeps phones on.
        let _rest_later = rest_later;
        pair_for_peer_with(&c, &CONTROL.offers, Some(ready), &f, &k)
    })
    .await
    .context("phone_pair_offer task ended")?
}

pub(crate) fn pair_for_peer_with(
    core: &Core,
    offers: &Offers,
    ready: Option<(String, crate::phone_iroh::Reach)>,
    from: &str,
    public_key: &str,
) -> Result<Value> {
    let (via, key, name, phones_setting) = validate_peer_offer(core, from, public_key)?;
    anyhow::ensure!(
        phones_setting == Some(true),
        "Phones are turned off on {name}: choose Pair a phone there first"
    );
    mint_peer_offer(core, offers, ready, from, via, key, name)
}

/// Why no code is made now.
const PHONES_OFF: &str = "Phones are turned off or not ready yet: run `river-pilot-daemon phones enable`, and wait until phones can connect";

/// Opens a pairing code and the link a phone scans, with its QR code as SVG
/// for a window and as text for a terminal. Only the Iroh path pairs: the
/// link is a version 2 one, naming this computer's endpoint id.
fn pair(core: &Core) -> Result<Value> {
    let Some((id, reach)) = crate::phone_endpoint::ready_for_pairing() else {
        bail!("{PHONES_OFF}");
    };
    let offer = while_on(core, || CONTROL.offers.open())?;
    let link = link_v2(
        &id,
        &reach.relays,
        &reach.lookup,
        &reach.addrs,
        &offer.code,
        &core.state.host,
        &crate::remote_control::computer_name(),
    );
    // Whole seconds until it expires, by the daemon's clock, as each later
    // state says: a window counts down from it, never from its own clock.
    let remaining = json!(CONTROL.offers.state(&offer.id))["remaining"].clone();
    Ok(json!({
        "offer": offer.id,
        "link": link,
        "svg": qr_svg(&link)?,
        "text": qr_text(&link)?,
        "expiresAt": offer.expires_at,
        "remaining": remaining,
    }))
}

/// A version 2 pairing link. `relay`, `lookup` and `addr` are hints for the
/// phone's first dial only (relays and lookup https); it takes this
/// computer's settings from the welcome. `lookup` is left out when off.
pub fn link_v2(
    endpoint: &str,
    relays: &[String],
    lookup: &str,
    addrs: &[String],
    code: &str,
    host: &str,
    name: &str,
) -> String {
    let mut link = format!("{LINK_PREFIX}v=2&node={endpoint}");
    for relay in relays {
        link.push_str(&format!("&relay={}", urlencoding::encode(relay)));
    }
    if lookup != "none" {
        link.push_str(&format!("&lookup={}", urlencoding::encode(lookup)));
    }
    for addr in addrs {
        link.push_str(&format!("&addr={}", urlencoding::encode(addr)));
    }
    link.push_str(&format!(
        "&code={code}&host={}&name={}",
        urlencoding::encode(host),
        urlencoding::encode(name)
    ));
    link
}

/// The `wss://` URL a version 1 link names, and the Iroh welcome tells.
fn wss_url(address: &str, port: u16) -> String {
    let host_part = match address.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => format!("[{v6}]"),
        _ => address.trim_end_matches('.').to_owned(),
    };
    format!("wss://{host_part}:{port}/client")
}

/// A version 1 pairing link, as a computer from before Iroh made them: what
/// today's apps' fixture holds.
pub fn link(address: &str, port: u16, pin: &str, code: &str, host: &str, name: &str) -> String {
    format!(
        "{LINK_PREFIX}v=1&url={}&pin={pin}&code={code}&host={}&name={}",
        urlencoding::encode(&wss_url(address, port)),
        urlencoding::encode(host),
        urlencoding::encode(name),
    )
}

const PILOT_MARK_CHEVRON: &str = "M128.2,267.7 Q117.0,253.5 131.2,242.4 L243.6,154.0 Q256,144.3 268.4,154.0 L395.0,253.5 L380.2,272.3 Q369.0,286.5 354.9,275.4 L256,197.7 L143.0,286.5 L128.2,267.7Z";
const PILOT_MARK_WAVE: &str = "M135,340.8Q135,322.8 152.9,314.8L160.8,312.0L168.5,309.7L176.0,307.9L183.3,306.6L190.3,305.8L197.2,305.4L203.9,305.5L212.4,306.1L218.6,307.0L224.5,308.2L235.6,311.1L247.5,315.1L271.9,324.4L283.6,328.1L289.5,329.5L295.6,330.6L301.9,331.3L308.6,331.6L315.8,331.5L321.5,331.0L329.7,329.8L336.3,328.5L343.3,326.8L350.7,324.5L358.7,321.8L367.1,318.6Q375,315.4 375,315.4L375,342.5Q375,360.5 357.4,366.4L348.4,368.8L339.7,370.6L331.4,372.0L323.3,373.0L315.6,373.5L308.1,373.6L300.9,373.3L293.9,372.6L287.3,371.7L280.9,370.5L274.8,369.1L267.1,367.0L254.6,362.8L230.1,353.5L219.4,350.1L214.2,348.9L210.3,348.2L205.0,347.6L201.0,347.4L195.3,347.5L189.3,348.1L182.8,349.4L175.7,351.3L168.0,354.0L161.7,356.6L152.6,360.9L145.2,364.8Q135,370.4 135,370.4Z";

/// ISO/IEC 18004 Table E.1 alignment pattern center coordinates for `version`.
fn qr_alignment_coords(version: qrcode::Version) -> Vec<usize> {
    let qrcode::Version::Normal(v) = version else {
        return Vec::new();
    };
    if v <= 1 {
        return Vec::new();
    }
    let v_usize = v as usize;
    let w = v_usize * 4 + 17;
    let count = v_usize / 7 + 2;
    if count == 2 {
        return vec![6, w - 7];
    }
    let last = w - 7;
    let span = last - 6;
    let mut step = (span * 2 + (count - 1)) / (2 * (count - 1));
    if step % 2 == 1 {
        step += 1;
    }
    let mut coords = Vec::with_capacity(count);
    coords.push(6);
    for i in (1..count).rev() {
        coords.push(last - (i - 1) * step);
    }
    coords.sort_unstable();
    coords
}

/// `link` as a styled SVG QR code: concentric rounded card and finder eyes,
/// rounded alignment rings, circular data dots, and a centered River Pilot
/// medallion cleared within quartile Reed-Solomon error correction.
pub fn qr_svg(link: &str) -> Result<String> {
    use std::fmt::Write as _;

    let (code, badged) = match qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::Q)
    {
        Ok(code) => {
            let width = code.width();
            (code, width >= 29)
        }
        Err(_) => (
            qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::M)
                .context("making the pairing QR code")?,
            false,
        ),
    };

    let w = code.width();
    let pad = 4usize;
    // Scale coordinates by 2 so every module center (2 * (x + pad) + 1) is an integer.
    let total = (w + pad * 2) * 2;
    let center = total as f64 * 0.5;
    let card_rx = ((pad as f64 + 1.95) * 2.0).min(total as f64 * 0.085);

    let n2 = (w * 2) as f64;
    let medallion_r = (n2 * 0.098).min(14.6);
    let dot_r = 0.90_f64;
    let clear_r = medallion_r + 1.8 + dot_r;
    let clear_r2 = clear_r * clear_r;

    let ac = qr_alignment_coords(code.version());
    let mut all_aligns = Vec::new();
    let mut kept_aligns = Vec::new();
    for &ay in &ac {
        for &ax in &ac {
            if (ax < 8 && ay < 8) || (ax >= w - 8 && ay < 8) || (ax < 8 && ay >= w - 8) {
                continue;
            }
            all_aligns.push((ax, ay));
            let x0 = ((ax - 2 + pad) * 2) as f64;
            let x1 = ((ax + 3 + pad) * 2) as f64;
            let y0 = ((ay - 2 + pad) * 2) as f64;
            let y1 = ((ay + 3 + pad) * 2) as f64;
            let nx = center.clamp(x0, x1) - center;
            let ny = center.clamp(y0, y1) - center;
            if !badged || (nx * nx + ny * ny >= (medallion_r + 1.2).powi(2)) {
                kept_aligns.push((ax, ay));
            }
        }
    }

    let mut svg = String::with_capacity(w * w * 18 + 2048);
    let _ = write!(
        svg,
        r#"<?xml version="1.0" encoding="UTF-8"?><svg xmlns="http://www.w3.org/2000/svg" width="264" height="264" viewBox="0 0 {total} {total}">"#
    );
    if badged {
        svg.push_str(
            r##"<defs><linearGradient id="pilot-qr-bg" x1="0" y1="0" x2="1" y2="1"><stop stop-color="#2B6CB0"/><stop offset="1" stop-color="#1E4E8C"/></linearGradient></defs>"##,
        );
    }
    let _ = write!(
        svg,
        r##"<rect width="{total}" height="{total}" rx="{card_rx:.2}" fill="#ffffff"/>"##
    );

    svg.push_str(r##"<g fill="#0f0f0f">"##);
    for y in 0..w {
        for x in 0..w {
            if code[(x, y)] != qrcode::Color::Dark {
                continue;
            }
            if (x < 7 && y < 7) || (x >= w - 7 && y < 7) || (x < 7 && y >= w - 7) {
                continue;
            }
            if all_aligns
                .iter()
                .any(|&(ax, ay)| x + 2 >= ax && x <= ax + 2 && y + 2 >= ay && y <= ay + 2)
            {
                continue;
            }
            let cx = (x + pad) * 2 + 1;
            let cy = (y + pad) * 2 + 1;
            if badged {
                let dx = cx as f64 - center;
                let dy = cy as f64 - center;
                if dx * dx + dy * dy < clear_r2 {
                    continue;
                }
            }
            let r = if code.is_functional(x, y) {
                0.96
            } else {
                dot_r
            };
            let _ = write!(svg, r#"<circle cx="{cx}" cy="{cy}" r="{r}"/>"#);
        }
    }
    for &(ax, ay) in &kept_aligns {
        let ox = (ax - 2 + pad) * 2;
        let oy = (ay - 2 + pad) * 2;
        let _ = write!(
            svg,
            r##"<rect x="{}" y="{}" width="8" height="8" rx="2.2" fill="none" stroke="#0f0f0f" stroke-width="1.7"/><circle cx="{}" cy="{}" r="0.95"/>"##,
            ox + 1,
            oy + 1,
            ox + 5,
            oy + 5,
        );
    }
    for (fx, fy) in [(0, 0), (w - 7, 0), (0, w - 7)] {
        let ox = (fx + pad) * 2;
        let oy = (fy + pad) * 2;
        let _ = write!(
            svg,
            r##"<rect x="{}" y="{}" width="12" height="12" rx="2.9" fill="none" stroke="#0f0f0f" stroke-width="2"/><rect x="{}" y="{}" width="6" height="6" rx="1.5"/>"##,
            ox + 1,
            oy + 1,
            ox + 4,
            oy + 4,
        );
    }
    svg.push_str("</g>");

    if badged {
        let mark_scale = medallion_r * 0.003685;
        let _ = write!(
            svg,
            r##"<circle cx="{center:.1}" cy="{center:.1}" r="{medallion_r:.2}" fill="url(#pilot-qr-bg)"/><g fill="#ffffff" transform="translate({center:.1} {center:.1}) scale({mark_scale:.5}) translate(-256 -258.95)"><path d="{PILOT_MARK_CHEVRON}"/><path d="{PILOT_MARK_WAVE}"/></g>"##
        );
    }

    svg.push_str("</svg>");
    Ok(svg)
}

/// `link` as a QR code for a terminal, two rows of modules per line.
pub fn qr_text(link: &str) -> Result<String> {
    let code = qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::M)
        .context("making the pairing QR code")?;
    Ok(code
        .render::<qrcode::render::unicode::Dense1x2>()
        .dark_color(qrcode::render::unicode::Dense1x2::Light)
        .light_color(qrcode::render::unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

/// Reset connection key: a new endpoint key and a new `wss://` certificate
/// key, which no paired phone knows, and every phone unpaired. Phones
/// connected now hear 4001 `reset` and forget the pairing; every phone must
/// pair again. For a suspected theft of this computer's own key file,
/// never for a lost phone.
async fn reset(core: &Core) -> Result<Value> {
    let outcome = {
        let _guard = CONTROL.reset_lock.lock().await;
        // First, so no handshake under the old keys is admitted after the
        // phones below are unpaired, and no code opened before pairs one.
        let halt =
            crate::phone_endpoint::halt(Close::new(CloseCode::NOT_PAIRED, token::RESET), None)
                .await;
        stop(Hangup {
            code: CLOSE_NOT_PAIRED,
            reason: "This River Pilot reset its connection key. Pair again to reconnect.".into(),
        })
        .await;
        // Drop any cached fallback wss:// pin before the TLS key is replaced.
        crate::phone_endpoint::set_fallback(None);
        let reset = {
            let core = core.clone();
            tokio::task::spawn_blocking(move || -> Result<usize> {
                // The rows first, then the keys: a failure between leaves every
                // phone unpaired, never paired to a key that changed.
                let unpaired = revoke_all(&core, token::RESET)?;
                crate::iroh_key::reset(&core.state.root)?;
                crate::phone_identity::reset(&core.state.root)?;
                crate::private_file::remove(
                    &duplicate_key_path(&core),
                    "the duplicate connection key warning",
                )?;
                Ok(unpaired)
            })
            .await
            .context("joining the connection key reset")
        };
        let outcome = reset.and_then(|inner| inner);
        // Clear the latched duplicate-key alert and withdraw the Needs-you card
        // BEFORE resuming the endpoint (and while still holding `reset_lock`),
        // so a duplicate-key report on the new key is never wiped and any
        // queued notify permit from before reset sees `duplicate_key() == false`.
        if outcome.is_ok() {
            river_pilot_net::log_filter::clear_duplicate_key();
            crate::errors::withdraw(core, DUPLICATE_KEY_TITLE);
        }
        // Both paths start again, with new keys, however the reset went, unless
        // a newer halt (such as daemon shutdown) arrived meanwhile.
        crate::phone_endpoint::resume(halt);
        CONTROL.listen.send_modify(|_| {});
        outcome
    };
    let unpaired = outcome?;
    changed(core);
    let resting = core.clone();
    tokio::task::spawn_blocking(move || rest(&resting))
        .await
        .context("joining the phones' rest")?;
    Ok(json!({"unpaired": unpaired}))
}

/// An address phones might reach this machine at, for Settings to offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub address: String,
    pub kind: Kind,
    /// The interface it is on, such as `en0`; empty for a name.
    pub interface: String,
    /// Whether only a private network reaches it.
    pub private: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// This machine's Tailscale MagicDNS name.
    MagicDns,
    Tailscale,
    /// An address on a WireGuard or other VPN interface.
    Vpn,
    Lan,
    /// An address the internet may reach.
    Public,
}

/// The addresses Settings offers, best first: the MagicDNS name, the
/// Tailscale addresses, VPN addresses, LAN addresses, then any public one.
pub async fn addresses() -> Vec<Candidate> {
    let tailscale = tailscale().await;
    let mut candidates = Vec::new();
    if let Some(name) = tailscale.as_ref().and_then(|t| t.dns_name.clone()) {
        candidates.push(Candidate {
            address: name,
            kind: Kind::MagicDns,
            interface: String::new(),
            private: true,
        });
    }
    let tailscale_ips = tailscale.map(|t| t.addresses).unwrap_or_default();
    for (interface, ip) in interfaces() {
        if ip.is_loopback() || is_link_local(ip) || ip.is_unspecified() {
            continue;
        }
        let kind = classify(ip, &interface, &tailscale_ips);
        candidates.push(Candidate {
            address: ip.to_string(),
            kind,
            interface,
            private: private(ip),
        });
    }
    candidates.sort_by_key(|candidate| {
        (
            candidate.kind as u8,
            matches!(candidate.address.parse::<IpAddr>(), Ok(IpAddr::V6(_))),
        )
    });
    candidates.dedup_by(|a, b| a.address == b.address);
    candidates
}

/// What network a phone's address is on, as this computer saw it:
/// Tailscale's range, a private network, or the internet. The address a
/// phone reports for itself is never classified: it is only the phone's
/// word.
pub(crate) fn peer_kind(ip: IpAddr) -> Kind {
    let ip = ip.to_canonical();
    if in_tailscale_range(ip) {
        Kind::Tailscale
    } else if private(ip) {
        Kind::Lan
    } else {
        Kind::Public
    }
}

pub(crate) fn classify(ip: IpAddr, interface: &str, tailscale: &[IpAddr]) -> Kind {
    if tailscale.contains(&ip) || in_tailscale_range(ip) && interface.starts_with("tailscale") {
        return Kind::Tailscale;
    }
    let vpn_interface = ["wg", "utun", "tun", "tailscale", "zt"]
        .iter()
        .any(|prefix| interface.starts_with(prefix));
    if vpn_interface || in_tailscale_range(ip) {
        return Kind::Vpn;
    }
    if private(ip) { Kind::Lan } else { Kind::Public }
}

/// Tailscale's ranges: 100.64.0.0/10, which other VPNs share, and
/// fd7a:115c:a1e0::/48.
fn in_tailscale_range(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            a == 100 && (64..128).contains(&b)
        }
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            segments[0] == 0xfd7a && segments[1] == 0x115c && segments[2] == 0xa1e0
        }
    }
}

/// Whether only a private network reaches `ip`: RFC 1918, carrier-grade
/// NAT (which Tailscale uses), link-local, loopback, IPv6 unique local.
pub(crate) fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// Every address on this machine's interfaces that are up, with the
/// interface's name.
#[cfg(unix)]
pub(crate) fn interfaces() -> Vec<(String, IpAddr)> {
    struct IfAddrs(*mut libc::ifaddrs);
    impl Drop for IfAddrs {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from `getifaddrs` and is freed once.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }

    let mut found = Vec::new();
    let mut list = std::mem::MaybeUninit::<*mut libc::ifaddrs>::zeroed();
    // SAFETY: `getifaddrs` writes the head of its allocated linked list into
    // `list` on success; `IfAddrs` frees it on drop, and nothing outlives that.
    if unsafe { libc::getifaddrs(list.as_mut_ptr()) } != 0 {
        return found;
    }
    // SAFETY: `list` was zero-initialized and populated by `getifaddrs`.
    let list = IfAddrs(unsafe { list.assume_init() });
    let mut cursor = list.0;
    while let Some(node) = std::ptr::NonNull::new(cursor) {
        // SAFETY: `node` is a non-null entry in the list owned by `list`.
        let entry = unsafe { std::ptr::read_unaligned(node.as_ptr()) };
        cursor = entry.ifa_next;
        let up = entry.ifa_flags & (libc::IFF_UP as libc::c_uint) != 0;
        if !up || entry.ifa_addr.is_null() || entry.ifa_name.is_null() {
            continue;
        }
        // SAFETY: `ifa_name` is a NUL-terminated string of the node.
        let name = unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: `ifa_addr` is non-null and points at a sockaddr whose
        // `sa_family` says which struct it is.
        let family =
            i32::from(unsafe { (&raw const (*entry.ifa_addr).sa_family).read_unaligned() });
        let ip = match family {
            libc::AF_INET => {
                // SAFETY: an AF_INET sockaddr is a sockaddr_in.
                let address =
                    unsafe { std::ptr::read_unaligned(entry.ifa_addr.cast::<libc::sockaddr_in>()) };
                IpAddr::from(u32::from_be(address.sin_addr.s_addr).to_be_bytes())
            }
            libc::AF_INET6 => {
                // SAFETY: an AF_INET6 sockaddr is a sockaddr_in6.
                let address = unsafe {
                    std::ptr::read_unaligned(entry.ifa_addr.cast::<libc::sockaddr_in6>())
                };
                IpAddr::from(address.sin6_addr.s6_addr)
            }
            _ => continue,
        };
        found.push((name, ip));
    }
    found
}

#[cfg(windows)]
pub(crate) fn interfaces() -> Vec<(String, IpAddr)> {
    use windows_sys::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR},
        NetworkManagement::IpHelper::{
            GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
            GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
        },
        Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6},
    };
    // MIB-II IfOperStatusUp == 1.
    const IF_OPER_STATUS_UP: i32 = 1;

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<usize> = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
    let mut succeeded = false;
    for _ in 0..3 {
        let cap_bytes = u32::try_from(buf.len() * std::mem::size_of::<usize>()).unwrap_or(u32::MAX);
        size = cap_bytes;
        // SAFETY: `buf` is `usize`-aligned (>= `align_of::<IP_ADAPTER_ADDRESSES_LH>()`)
        // and sized to at least `size` bytes.
        let status = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                flags,
                std::ptr::null(),
                buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &raw mut size,
            )
        };
        if status == NO_ERROR {
            succeeded = true;
            break;
        }
        if status == ERROR_BUFFER_OVERFLOW {
            let needed_words = (size as usize).div_ceil(std::mem::size_of::<usize>());
            buf.resize(needed_words.max(1), 0);
            continue;
        }
        return Vec::new();
    }
    if !succeeded || (size as usize) < std::mem::size_of::<IP_ADAPTER_ADDRESSES_LH>() {
        return Vec::new();
    }

    let mut found = Vec::new();
    let mut adapter = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !adapter.is_null() {
        // SAFETY: `adapter` walks the aligned buffer populated by `GetAdaptersAddresses`.
        let entry = unsafe { std::ptr::read_unaligned(adapter) };
        adapter = entry.Next;
        if entry.OperStatus != IF_OPER_STATUS_UP {
            continue;
        }
        let name = if entry.FriendlyName.is_null() {
            String::new()
        } else {
            unsafe {
                let mut len = 0usize;
                while *entry.FriendlyName.add(len) != 0 {
                    len += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(entry.FriendlyName, len))
            }
        };
        let mut unicast = entry.FirstUnicastAddress;
        while !unicast.is_null() {
            // SAFETY: `unicast` walks the unicast list inside the populated buffer.
            let addr = unsafe { std::ptr::read_unaligned(unicast) };
            unicast = addr.Next;
            let sa = addr.Address.lpSockaddr;
            let sa_len = usize::try_from(addr.Address.iSockaddrLength).unwrap_or(0);
            if sa.is_null() || sa_len < std::mem::size_of::<u16>() {
                continue;
            }
            // SAFETY: `sa` points to at least `sa_len >= size_of::<u16>()` bytes, so reading
            // only the leading `sa_family: u16` never reads past `sa_len`.
            let family = unsafe { std::ptr::read_unaligned(sa.cast::<u16>()) };
            let ip = match family {
                AF_INET if sa_len >= std::mem::size_of::<SOCKADDR_IN>() => {
                    // SAFETY: `sa_len` verified to hold a full `SOCKADDR_IN`.
                    let v4 = unsafe { std::ptr::read_unaligned(sa.cast::<SOCKADDR_IN>()) };
                    let bytes = unsafe { v4.sin_addr.S_un.S_addr }.to_ne_bytes();
                    IpAddr::from(bytes)
                }
                AF_INET6 if sa_len >= std::mem::size_of::<SOCKADDR_IN6>() => {
                    // SAFETY: `sa_len` verified to hold a full `SOCKADDR_IN6`.
                    let v6 = unsafe { std::ptr::read_unaligned(sa.cast::<SOCKADDR_IN6>()) };
                    let bytes = unsafe { v6.sin6_addr.u.Byte };
                    IpAddr::from(bytes)
                }
                _ => continue,
            };
            found.push((name.clone(), ip));
        }
    }
    found
}

/// What `tailscale status --json` says about this machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tailscale {
    /// The MagicDNS name, without its trailing dot.
    pub(crate) dns_name: Option<String>,
    pub(crate) addresses: Vec<IpAddr>,
}

/// This machine's Tailscale name and addresses, when Tailscale runs here
/// and answers within `TAILSCALE_TIMEOUT`.
async fn tailscale() -> Option<Tailscale> {
    for program in [
        "tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ] {
        if let Some(status) = tailscale_from(program, TAILSCALE_TIMEOUT).await {
            return Some(status);
        }
    }
    None
}

pub(crate) async fn tailscale_from(program: &str, timeout: Duration) -> Option<Tailscale> {
    river_pilot_harness::environment::may_spawn();
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "run to completion: `tailscale status`, which starts nothing, within TAILSCALE_TIMEOUT, killed on drop"
    )]
    let output = {
        let mut command = tokio::process::Command::new(program);
        #[cfg(windows)]
        river_pilot_harness::environment::own_group(command.as_std_mut());
        command
            .args(["status", "--json", "--peers=false"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        tokio::time::timeout(timeout, command.output()).await
    };
    let Ok(Ok(output)) = output else {
        return None;
    };
    if !output.status.success() {
        return None;
    }
    parse_tailscale(&output.stdout)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailscaleStatus {
    #[serde(default)]
    backend_state: String,
    #[serde(rename = "Self")]
    me: Option<TailscaleSelf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailscaleSelf {
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Vec<IpAddr>,
}

pub(crate) fn parse_tailscale(json: &[u8]) -> Option<Tailscale> {
    let status: TailscaleStatus = serde_json::from_slice(json).ok()?;
    if status.backend_state != "Running" {
        return None;
    }
    let me = status.me?;
    let name = me.dns_name.trim_end_matches('.');
    Some(Tailscale {
        dns_name: (!name.is_empty()).then(|| name.to_owned()),
        addresses: me.tailscale_ips,
    })
}

#[cfg(test)]
use test_isolation::{AfterSettingsActive, TEST_TASKS, after_settings_tracked};
#[cfg(test)]
pub(crate) use test_isolation::{
    PhoneTestGuard, config_file_for_test, enter_background_write, lock_for_test, own_core_for_test,
    phone_test_owns, rest_for_test, test_config_dir, test_config_file, track_test_task,
    wait_after_settings_idle,
};

#[cfg(test)]
mod test_isolation {
    use std::{
        collections::HashMap,
        path::PathBuf,
        sync::{
            Arc, LazyLock,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use parking_lot::Mutex;

    use super::*;

    /// Serializes all tests in `river-pilot-core` that touch process-global phone
    /// state (`phones::CONTROL`, `phone_endpoint::CONTROL`, `phone_iroh`
    /// statics, `river_pilot_net::log_filter::DUPLICATE_KEY`, or per-test phone
    /// config files). Using a Tokio mutex allows async tests on separate per-test
    /// runtimes to await the lock without blocking workers and does not poison if
    /// a test panics.
    static TEST_LOCK: LazyLock<Arc<tokio::sync::Mutex<()>>> =
        LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(())));

    /// Per-test temporary settings directory owned by the active `PhoneTestGuard`,
    /// keeping phone config files (`phones.toml`, `connections.toml`,
    /// `connections.moved`, `iroh-hosts.toml`, `iroh-links.toml`) completely
    /// isolated from other tests and from lingering blocking writes of prior tests.
    static ACTIVE_TEST_CONFIG_DIR: LazyLock<Mutex<Option<Arc<tempfile::TempDir>>>> =
        LazyLock::new(Mutex::default);

    /// `Core` state pointers created by the active phone test (or a Linux
    /// network-namespace subprocess test), mapped to that test's scoped config
    /// directory (`None` for subprocess tests that use `RIVER_PILOT_HOME`).
    /// `phones::configure` and background phone config writers ignore any other
    /// `Core` so parallel unrelated suites (`config_tests`, `session_tests`,
    /// `usage_send_tests`, etc.) and lingering background tasks from prior tests
    /// cannot overwrite phone state or config files mid-test.
    static OWNED_CORES: LazyLock<Mutex<HashMap<usize, Option<Arc<tempfile::TempDir>>>>> =
        LazyLock::new(Mutex::default);

    /// Abort handles of background tasks spawned by `phones::supervise`,
    /// `phones::configure`, and `phones::rest*` during the current phone test,
    /// aborted on drop.
    pub(super) static TEST_TASKS: LazyLock<Mutex<Vec<tokio::task::AbortHandle>>> =
        LazyLock::new(Mutex::default);

    static AFTER_SETTINGS_COUNT: AtomicUsize = AtomicUsize::new(0);
    static AFTER_SETTINGS_IDLE: LazyLock<tokio::sync::Notify> =
        LazyLock::new(tokio::sync::Notify::new);

    /// Counts in-flight background phone tasks (`after_settings`, `rest`,
    /// `save_picked_port`, `write_move`, `forget_an_older_reset`) and their
    /// `spawn_blocking` closures so `reset_for_test` can wait for any lingering
    /// file I/O before switching tests.
    pub(crate) struct AfterSettingsActive;

    impl AfterSettingsActive {
        pub(super) fn enter() -> Self {
            AFTER_SETTINGS_COUNT.fetch_add(1, Ordering::AcqRel);
            Self
        }
    }

    pub(crate) fn enter_background_write() -> AfterSettingsActive {
        AfterSettingsActive::enter()
    }

    impl Drop for AfterSettingsActive {
        fn drop(&mut self) {
            if AFTER_SETTINGS_COUNT.fetch_sub(1, Ordering::AcqRel) == 1 {
                AFTER_SETTINGS_IDLE.notify_waiters();
            }
        }
    }

    pub(super) async fn after_settings_tracked(core: Core, _active: AfterSettingsActive) {
        after_settings(core).await;
    }

    pub(crate) async fn wait_after_settings_idle() {
        loop {
            let notified = AFTER_SETTINGS_IDLE.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if AFTER_SETTINGS_COUNT.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn phone_test_owns(core: &Core) -> bool {
        let key = Arc::as_ptr(&core.state) as usize;
        OWNED_CORES.lock().contains_key(&key)
    }

    /// Returns the active phone test's isolated config directory, if a
    /// `PhoneTestGuard` is currently held.
    pub(crate) fn test_config_dir() -> Option<PathBuf> {
        ACTIVE_TEST_CONFIG_DIR
            .lock()
            .as_ref()
            .map(|dir| dir.path().to_path_buf())
    }

    /// Returns `config.toml` inside the active phone test's isolated config
    /// directory (falling back to `crate::config::file()` outside a guard, such
    /// as in network-namespace subprocess tests).
    pub(crate) fn test_config_file() -> PathBuf {
        test_config_dir()
            .map(|dir| dir.join("config.toml"))
            .unwrap_or_else(crate::config::file)
    }

    /// Returns the per-test `config.toml` path bound to `core` if it belongs to
    /// an active `PhoneTestGuard`, or `None` for non-phone / subprocess tests.
    pub(crate) fn config_file_for_test(core: &Core) -> Option<PathBuf> {
        let key = Arc::as_ptr(&core.state) as usize;
        OWNED_CORES
            .lock()
            .get(&key)
            .and_then(|dir| dir.as_ref().map(|dir| dir.path().join("config.toml")))
    }

    /// Exposes `rest` for regression tests verifying stale-core fencing.
    pub(crate) fn rest_for_test(core: &Core) {
        rest(core);
    }

    /// Registers a test-spawned phone supervisor handle so `PhoneTestGuard`
    /// aborts it on drop even if the test returns early or panics.
    pub(crate) fn track_test_task(handle: tokio::task::AbortHandle) {
        TEST_TASKS.lock().push(handle);
    }

    /// Marks `core` as belonging to a phone test so `phones::configure`
    /// applies its settings and binds it to the active test's config directory.
    pub(crate) fn own_core_for_test(core: &Core) {
        let key = Arc::as_ptr(&core.state) as usize;
        let dir = ACTIVE_TEST_CONFIG_DIR.lock().clone();
        OWNED_CORES.lock().insert(key, dir);
    }

    /// Holds exclusive access to process-global phone state and a dedicated
    /// temporary settings directory for one test, tearing down all phone tasks,
    /// gates, globals, and phone config files on drop (even when the test panics).
    pub(crate) struct PhoneTestGuard {
        _lock: tokio::sync::OwnedMutexGuard<()>,
    }

    impl Drop for PhoneTestGuard {
        fn drop(&mut self) {
            abort_tracked_tasks();
            reset_state_sync();
        }
    }

    fn abort_tracked_tasks() {
        let handles: Vec<_> = TEST_TASKS.lock().drain(..).collect();
        for handle in handles {
            handle.abort();
        }
    }

    fn clear_phone_config_files() {
        let Some(dir) = test_config_dir() else {
            return;
        };
        let file = dir.join("config.toml");
        for (path, label) in [
            (crate::config::Phones::path(&file), "phones.toml"),
            (crate::config::connections_path(&file), "connections.toml"),
            (crate::config::moved_marker_path(&file), "connections.moved"),
            (crate::iroh_hosts::path_beside(&file), "iroh-hosts.toml"),
            (
                crate::iroh_hosts::links_path_beside(&file),
                "iroh-links.toml",
            ),
        ] {
            let _ = crate::private_file::remove_ephemeral(&path, label);
        }
    }

    /// Synchronously unblocks all test gates, resets every phone static to
    /// its initial state, clears `OWNED_CORES`, and tears down the active
    /// phone test's config files under `config::PUBLISH` + `config::SAVES` so
    /// no concurrent `patch_locked` can be torn between `connections.toml` and
    /// its mirrored `phones.toml` write.
    fn reset_state_sync() {
        HOLD_MIGRATION.store(false, Ordering::SeqCst);
        if let Some((_, go)) = DUPLICATE_KEY_GATE.lock().take() {
            go.notify_waiters();
        }
        if let Some((_, go)) = PROVISION_GATE.lock().take() {
            go.notify_waiters();
        }
        let _ = CONFIGURE_READ_GATE.lock().take();
        let _ = STATUS_GATE.lock().take();
        *FAIL_A_STATUS.lock() = None;
        let _ = TELLER_ENDED.lock().take();
        CONFIGURED.lock().clear();
        TELLERS_STARTED.store(0, Ordering::SeqCst);
        TELLERS.lock().clear();
        crate::remote_control::PHONES_STARTED.lock().clear();

        river_pilot_net::log_filter::clear_duplicate_key();
        river_pilot_net::log_filter::on_duplicate_key(|| {});

        crate::phone_endpoint::reset_for_test();
        crate::phone_iroh::reset_for_test();
        crate::ssh_iroh::reset_for_test();

        CONTROL.listen.send_replace(None);
        *CONTROL.listener.lock() = Listener::Off;
        CONTROL.offers.reset_for_test();
        CONTROL.sockets.reset_for_test();
        CONTROL.lines.reset_for_test();
        CONTROL.transports.reset_for_test();
        let _ = CONTROL.current.lock().take();

        let previous_dir = crate::config::with_saves_lock(|| {
            clear_phone_config_files();
            OWNED_CORES.lock().clear();
            ACTIVE_TEST_CONFIG_DIR.lock().take()
        });
        drop(previous_dir);
    }

    async fn reset_for_test() {
        abort_tracked_tasks();
        // Unblock any gate first so any unwinding task exits immediately.
        HOLD_MIGRATION.store(false, Ordering::SeqCst);
        if let Some((_, go)) = DUPLICATE_KEY_GATE.lock().take() {
            go.notify_waiters();
        }
        if let Some((_, go)) = PROVISION_GATE.lock().take() {
            go.notify_waiters();
        }
        let _ = CONFIGURE_READ_GATE.lock().take();
        let _ = STATUS_GATE.lock().take();
        crate::phone_endpoint::reset_for_test();

        let _ = tokio::time::timeout(crate::phone_server::DRAIN, wait_after_settings_idle()).await;
        let _ = tokio::time::timeout(crate::phone_server::DRAIN, FALLBACK_LOCK.lock()).await;
        let _ = crate::phone_endpoint::halt(
            river_pilot_net::close::Close::restarting(),
            Some(crate::phone_server::DRAIN),
        )
        .await;
        stop(Hangup {
            code: CLOSE_OFF,
            reason: "test reset".into(),
        })
        .await;
        reset_state_sync();
    }

    /// Acquires exclusive ownership of process-global phone state for a test,
    /// cleanly halting and resetting any state left by an earlier test and
    /// installing a fresh temporary settings directory for this test.
    pub(crate) async fn lock_for_test() -> PhoneTestGuard {
        let lock = TEST_LOCK.clone().lock_owned().await;
        reset_for_test().await;
        let config_dir = Arc::new(
            tempfile::Builder::new()
                .prefix("river-pilot-phone-test-config-")
                .tempdir()
                .expect("creating per-test phone config directory"),
        );
        crate::config::with_saves_lock(|| {
            *ACTIVE_TEST_CONFIG_DIR.lock() = Some(config_dir);
        });
        PhoneTestGuard { _lock: lock }
    }
}
