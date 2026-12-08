//! Rollback-safe configuration and backend RPCs for host-to-host SSH links
//! over Iroh (`river-pilot/ssh/1`).
//!
//! All Iroh host-link state lives in `iroh-hosts.toml` beside `hosts.toml` so
//! `hosts.toml` stays untouched and older River Pilot builds (whose `Hosts` struct
//! uses `#[serde(deny_unknown_fields)]`) continue to load cleanly after a
//! rollback.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use river_pilot_net::{
    Close, CloseCode, EndpointId, PathKind, RelayUrl, SecretKey, endpoint::STEP_DEADLINE,
    settings::Relays,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::Core;

/// Sibling settings file beside `hosts.toml` and `config.toml`.
pub const FILE: &str = "iroh-hosts.toml";

/// Sibling file of the inbound computers granted native links
/// (`river-pilot/link/1`), beside `iroh-hosts.toml`. A file of its own, so
/// `iroh-hosts.toml` keeps the shape older builds load, and a computer
/// allowed by an older build is never granted more than it was: only
/// `river-pilot/ssh/1`, behind SSH authentication.
pub const LINKS_FILE: &str = "iroh-links.toml";

/// Default loopback TCP port dialed for inbound `river-pilot/ssh/1` tunnels.
pub const DEFAULT_SSH_PORT: u16 = 22;

/// Maximum SSH identification string length read during `host_iroh_probe`
/// (RFC 4253 §4.2 limits the identification string to 255 bytes including CRLF).
pub const SSH_BANNER_MAX_BYTES: usize = 256;

/// Backend RPC methods served by this module; every one is restricted to
/// `Actor::User` in `crate::session::backend`.
pub const METHODS: &[&str] = &[
    "host_iroh_status",
    "host_iroh_allow",
    "host_iroh_disallow",
    "host_iroh_enable",
    "host_iroh_disable",
    "host_iroh_probe",
    "host_iroh_reach",
];

/// Serializes every read/write of `iroh-hosts.toml`, matching `HOSTS_SAVES`.
static IROH_HOSTS_SAVES: Mutex<()> = Mutex::new(());

fn default_ssh_port() -> u16 {
    DEFAULT_SSH_PORT
}

fn is_default_ssh_port(port: &u16) -> bool {
    *port == DEFAULT_SSH_PORT
}

fn default_fallback_ssh() -> bool {
    true
}

/// Contents of `iroh-hosts.toml`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct IrohHosts {
    /// Loopback TCP port (`127.0.0.1:<sshPort>`) forwarded for inbound
    /// `river-pilot/ssh/1` connections. Must be non-zero; defaults to 22.
    #[serde(
        default = "default_ssh_port",
        skip_serializing_if = "is_default_ssh_port"
    )]
    pub ssh_port: u16,
    /// Inbound computers allowed to reach `127.0.0.1:<sshPort>` over `river-pilot/ssh/1`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<AllowedHost>,
    /// Outbound hosts reached over `river-pilot/ssh/1`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dial: Vec<DialHost>,
}

impl Default for IrohHosts {
    fn default() -> Self {
        Self {
            ssh_port: DEFAULT_SSH_PORT,
            allow: Vec::new(),
            dial: Vec::new(),
        }
    }
}

/// One inbound computer listed under `[[allow]]` in `iroh-hosts.toml`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AllowedHost {
    pub endpoint: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub added_at: String,
}

/// One outbound host route listed under `[[dial]]` in `iroh-hosts.toml`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DialHost {
    pub host: String,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relays: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addrs: Vec<String>,
    #[serde(default = "default_fallback_ssh")]
    pub fallback_ssh: bool,
}

/// Contents of `iroh-links.toml`: the computers granted native links. A
/// grant is bound to the one `[[allow]]` authorization in `iroh-hosts.toml`
/// it was given with, by that entry's `addedAt`, and counts only while that
/// very entry is there: a computer disallowed and allowed again, by this
/// build or an older one that never reads this file, holds no native grant
/// until it is granted one anew.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct IrohLinks {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<LinkGrant>,
}

/// One computer listed under `[[allow]]` in `iroh-links.toml`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LinkGrant {
    pub endpoint: String,
    /// The `addedAt` of the `[[allow]]` entry in `iroh-hosts.toml` this
    /// grant was given with.
    pub allowed_at: String,
    /// The host id the computer's daemon was granted native links as: its
    /// link hello must name this host.
    pub host: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub added_at: String,
}

impl LinkGrant {
    /// Whether `hosts` still holds the `[[allow]]` entry this grant was
    /// given with.
    fn holds_in(&self, hosts: &IrohHosts) -> bool {
        !self.allowed_at.is_empty()
            && hosts
                .allow
                .iter()
                .any(|entry| entry.endpoint == self.endpoint && entry.added_at == self.allowed_at)
    }
}

impl IrohLinks {
    /// Validates and normalizes every endpoint in place.
    pub fn validate_and_normalize(&mut self) -> Result<()> {
        let mut seen = HashSet::with_capacity(self.allow.len());
        for grant in &mut self.allow {
            let id = parse_endpoint_id(&grant.endpoint)?;
            ensure!(
                seen.insert(id),
                "Endpoint {id} is listed twice in {LINKS_FILE} [[allow]]"
            );
            ensure!(
                !grant.allowed_at.trim().is_empty(),
                "Endpoint {id} in {LINKS_FILE} [[allow]] names no allowedAt"
            );
            ensure!(
                !grant.host.trim().is_empty(),
                "Endpoint {id} in {LINKS_FILE} [[allow]] names no host"
            );
            grant.endpoint = id.to_string();
        }
        Ok(())
    }

    /// The computers whose native grant still holds in `hosts`, each with
    /// the host id it was granted for.
    pub fn grants_in(&self, hosts: &IrohHosts) -> HashMap<EndpointId, String> {
        self.allow
            .iter()
            .filter(|grant| grant.holds_in(hosts))
            .filter_map(|grant| {
                let id = grant.endpoint.parse::<EndpointId>().ok()?;
                Some((id, grant.host.clone()))
            })
            .collect()
    }

    /// Grants `id` native links as the daemon of `host`, bound to its
    /// `[[allow]]` entry added at `allowed_at`; `false` when it already held
    /// that very grant.
    pub fn grant(&mut self, id: EndpointId, allowed_at: &str, host: &str) -> bool {
        let canonical = id.to_string();
        if self.allow.iter().any(|grant| {
            grant.endpoint == canonical && grant.allowed_at == allowed_at && grant.host == host
        }) {
            return false;
        }
        self.allow.retain(|grant| grant.endpoint != canonical);
        self.allow.push(LinkGrant {
            endpoint: canonical,
            allowed_at: allowed_at.to_owned(),
            host: host.to_owned(),
            added_at: chrono::Utc::now().to_rfc3339(),
        });
        true
    }

    /// Drops every grant that no longer holds in `hosts`; `true` when one
    /// was dropped.
    fn keep_only(&mut self, hosts: &IrohHosts) -> bool {
        let before = self.allow.len();
        self.allow.retain(|grant| grant.holds_in(hosts));
        self.allow.len() != before
    }

    /// Loads `iroh-links.toml` from `path`; empty when absent.
    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs_err::read_to_string(path)?;
        let mut parsed: Self =
            toml::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
        parsed
            .validate_and_normalize()
            .with_context(|| format!("validating {}", path.display()))?;
        Ok(parsed)
    }

    /// Saves `self` atomically to `path`, or removes `path` when empty.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let mut normalized = self.clone();
        normalized.validate_and_normalize()?;
        if normalized.allow.is_empty() {
            crate::config::write_side_file_or_remove(path, None)
        } else {
            let text = toml::to_string_pretty(&normalized)?;
            crate::config::write_side_file_or_remove(path, Some(&text))
        }
    }
}

/// Path to `iroh-links.toml` in River Pilot's settings directory.
pub fn links_file() -> PathBuf {
    crate::config::directory().join(LINKS_FILE)
}

/// Path to `iroh-links.toml` beside another settings file.
pub fn links_path_beside(path: &Path) -> PathBuf {
    path.with_file_name(LINKS_FILE)
}

/// Cleans a computer display name using `phone_pairing::clean_name`, falling
/// back to `"Computer"` when empty after stripping control/format characters.
pub fn clean_host_name(name: &str) -> String {
    let cleaned = crate::phone_pairing::clean_text(name);
    if cleaned.is_empty() {
        "Computer".to_owned()
    } else {
        crate::phone_pairing::clean_name(
            &cleaned,
            river_pilot_relay_protocol::direct::Platform::Other,
        )
    }
}

/// Validates a host name stored in `iroh-hosts.toml` (`[[dial]].host`).
///
/// Enforces `config::validate_ssh_destination` and additionally rejects `%`,
/// `\`, control characters, and shell metacharacters so OpenSSH `ProxyCommand`
/// expansion and shell quoting stay strictly bounded.
pub fn validate_iroh_host_name(host: &str) -> Result<()> {
    crate::config::validate_ssh_destination(host)?;
    if let Some(bad) = host.chars().find(|c| {
        c.is_control()
            || matches!(
                c,
                '%' | '\\'
                    | '\''
                    | '"'
                    | '`'
                    | '$'
                    | ';'
                    | '|'
                    | '&'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '{'
                    | '}'
                    | '*'
                    | '?'
                    | '['
                    | ']'
                    | '!'
                    | '#'
                    | '~'
            )
    }) {
        bail!("Host name {host:?} contains disallowed character {bad:?} for Iroh host links");
    }
    Ok(())
}

/// Parses and validates an Iroh `EndpointId`.
pub fn parse_endpoint_id(text: &str) -> Result<EndpointId> {
    let trimmed = text.trim();
    ensure!(!trimmed.is_empty(), "An Iroh endpoint ID is required");
    trimmed
        .parse::<EndpointId>()
        .with_context(|| format!("Invalid Iroh endpoint ID {trimmed:?}"))
}

/// Validates and deduplicates https-only relay hint URLs.
pub fn parse_relay_hints<S: AsRef<str>>(raw: &[S]) -> Result<Vec<RelayUrl>> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let trimmed = item.as_ref().trim();
        ensure!(!trimmed.is_empty(), "Relay hint URL must not be empty");
        let Relays::Custom(mut parsed) =
            Relays::custom(&[trimmed]).map_err(|error| anyhow::anyhow!("{error}"))?
        else {
            unreachable!("Relays::custom always returns Relays::Custom");
        };
        let url = parsed.remove(0);
        if !out.contains(&url) {
            out.push(url);
        }
    }
    Ok(out)
}

/// Validates and deduplicates direct `SocketAddr` hints.
pub fn parse_addr_hints<S: AsRef<str>>(raw: &[S]) -> Result<Vec<SocketAddr>> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let trimmed = item.as_ref().trim();
        let addr: SocketAddr = trimmed
            .parse()
            .with_context(|| format!("Invalid address hint {trimmed:?}; expected ip:port"))?;
        ensure!(
            addr.port() != 0,
            "Address hint {trimmed:?} must have a non-zero port"
        );
        ensure!(
            !addr.ip().is_unspecified(),
            "Address hint {trimmed:?} must be a concrete IP address"
        );
        ensure!(
            !addr.ip().is_multicast(),
            "Address hint {trimmed:?} must not be a multicast address"
        );
        if !out.contains(&addr) {
            out.push(addr);
        }
    }
    Ok(out)
}

/// Path to `iroh-hosts.toml` in River Pilot's settings directory.
pub fn file() -> PathBuf {
    crate::config::directory().join(FILE)
}

/// Path to `iroh-hosts.toml` beside another settings file such as `hosts.toml`
/// or `config.toml`.
pub fn path_beside(path: &Path) -> PathBuf {
    path.with_file_name(FILE)
}

impl IrohHosts {
    /// True when the file holds only defaults and no entries (removed on save
    /// so fresh installs have no `iroh-hosts.toml`).
    pub fn is_empty(&self) -> bool {
        self.ssh_port == DEFAULT_SSH_PORT && self.allow.is_empty() && self.dial.is_empty()
    }

    /// Validates and normalizes every field in place.
    pub fn validate_and_normalize(&mut self) -> Result<()> {
        ensure!(self.ssh_port != 0, "sshPort in {FILE} must be non-zero");

        let mut seen_allow = HashSet::with_capacity(self.allow.len());
        for entry in &mut self.allow {
            let id = parse_endpoint_id(&entry.endpoint)?;
            ensure!(
                seen_allow.insert(id),
                "Endpoint {} is listed twice in {FILE} [[allow]]",
                id
            );
            entry.endpoint = id.to_string();
            entry.name = if crate::phone_pairing::clean_text(&entry.name).is_empty() {
                id.fmt_short().to_string()
            } else {
                clean_host_name(&entry.name)
            };
        }

        let mut seen_dial = HashSet::with_capacity(self.dial.len());
        for entry in &mut self.dial {
            validate_iroh_host_name(&entry.host)?;
            ensure!(
                seen_dial.insert(entry.host.clone()),
                "Host {:?} is listed twice in {FILE} [[dial]]",
                entry.host
            );
            let id = parse_endpoint_id(&entry.endpoint)?;
            entry.endpoint = id.to_string();
            let relays = parse_relay_hints(&entry.relays)?;
            entry.relays = relays.into_iter().map(|url| url.to_string()).collect();
            let addrs = parse_addr_hints(&entry.addrs)?;
            entry.addrs = addrs.into_iter().map(|addr| addr.to_string()).collect();
        }

        Ok(())
    }

    /// Returns the parsed set of allowed `EndpointId`s.
    pub fn allowed_endpoints(&self) -> HashSet<EndpointId> {
        self.allow
            .iter()
            .filter_map(|entry| entry.endpoint.parse::<EndpointId>().ok())
            .collect()
    }

    /// Finds the `[[dial]]` entry for `host`, if configured.
    pub fn dial_for(&self, host: &str) -> Option<&DialHost> {
        self.dial.iter().find(|entry| entry.host == host)
    }

    /// Finds the `[[dial]]` entry matching `endpoint`, if configured.
    pub fn dial_for_endpoint(&self, endpoint: &EndpointId) -> Option<&DialHost> {
        let canonical = endpoint.to_string();
        self.dial.iter().find(|entry| entry.endpoint == canonical)
    }

    /// Loads `iroh-hosts.toml` from River Pilot's settings directory.
    pub fn load() -> Result<Self> {
        let _guard = IROH_HOSTS_SAVES.lock();
        Self::load_from(&file())
    }

    /// Loads `iroh-hosts.toml` from `path`; returns default when absent.
    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs_err::read_to_string(path)?;
        let mut parsed: Self =
            toml::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
        parsed
            .validate_and_normalize()
            .with_context(|| format!("validating {}", path.display()))?;
        Ok(parsed)
    }

    /// Saves `self` atomically to `path`, or removes `path` when empty.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let mut normalized = self.clone();
        normalized.validate_and_normalize()?;
        if normalized.is_empty() {
            crate::config::write_side_file_or_remove(path, None)
        } else {
            let text = toml::to_string_pretty(&normalized)?;
            crate::config::write_side_file_or_remove(path, Some(&text))
        }
    }

    /// Atomically updates `iroh-hosts.toml` at `path`, refusing any write when
    /// `core` is running closed (`config::is_closed`).
    pub fn update_at<R>(
        core: &Core,
        path: &Path,
        edit: impl FnOnce(&mut Self) -> Result<(bool, R)>,
    ) -> Result<R> {
        ensure!(
            !crate::config::is_closed(core),
            "River Pilot is running closed because its settings did not load; fix the settings file and restart River Pilot before changing Iroh host links"
        );
        let _guard = IROH_HOSTS_SAVES.lock();
        let mut hosts = Self::load_from(path)?;
        let (changed, result) = edit(&mut hosts)?;
        if changed {
            hosts.save_to(path)?;
        }
        Ok(result)
    }

    /// Atomically updates `iroh-hosts.toml` in River Pilot's settings directory,
    /// syncing `ssh_iroh::allowed()` and revoking any removed peers ONLY after
    /// the disk save succeeds (while still holding `IROH_HOSTS_SAVES`).
    pub fn update_for<R>(
        core: &Core,
        edit: impl FnOnce(&mut Self) -> Result<(bool, R)>,
    ) -> Result<R> {
        Self::update_with_links(core, |hosts, _| edit(hosts))
    }

    /// [`Self::update_for`] over `iroh-links.toml` too, which keeps grants
    /// only for computers `iroh-hosts.toml` still allows: a disallowed
    /// computer loses its native grant in the same update.
    pub fn update_with_links<R>(
        core: &Core,
        edit: impl FnOnce(&mut Self, &mut IrohLinks) -> Result<(bool, R)>,
    ) -> Result<R> {
        ensure!(
            !crate::config::is_closed(core),
            "River Pilot is running closed because its settings did not load; fix the settings file and restart River Pilot before changing Iroh host links"
        );
        let _guard = IROH_HOSTS_SAVES.lock();
        let path = file();
        let links_path = links_file();
        let mut hosts = Self::load_from(&path)?;
        // An unreadable `iroh-links.toml` grants nothing (as on load), and
        // never stands in the way of a change here, a revocation above all.
        let mut links = IrohLinks::load_from(&links_path).unwrap_or_else(|error| {
            tracing::warn!(error = %format!("{error:#}"), "reading {LINKS_FILE}; granting no native links");
            IrohLinks::default()
        });
        let before = links.clone();
        let (changed, result) = edit(&mut hosts, &mut links)?;
        links.keep_only(&hosts);
        let links_changed = links != before;
        if changed {
            hosts.save_to(&path)?;
        }
        if links_changed {
            links.save_to(&links_path)?;
        }
        if changed || links_changed {
            sync_allowed_and_revoke(&hosts, &links);
        }
        Ok(result)
    }
}

/// Applies `hosts`'s allowlist and SSH port, and `links`'s native grants, to
/// `ssh_iroh::allowed()`, immediately closing the live connections of every
/// removed peer on both ALPNs, and the `river-pilot/link/1` ones of every
/// peer that lost only its native grant.
fn sync_allowed_and_revoke(hosts: &IrohHosts, links: &IrohLinks) {
    let allowed = crate::ssh_iroh::allowed();
    let removed = allowed.replace(hosts.allowed_endpoints(), hosts.ssh_port);
    let unlinked = allowed.replace_links(links.grants_in(hosts));
    let (lines, link_lines) = (crate::ssh_iroh::lines(), crate::ssh_iroh::link_lines());
    let disallowed = Close::new(CloseCode::REVOKED, "computer disallowed");
    for peer in &removed {
        lines.revoke(peer, &disallowed);
        link_lines.revoke(peer, &disallowed);
    }
    let not_linked = Close::new(CloseCode::NOT_LINKED, "native links withdrawn");
    for peer in unlinked.iter().filter(|peer| !removed.contains(peer)) {
        link_lines.revoke(peer, &not_linked);
    }
}

/// Information returned by a remote daemon after allowing this computer on it
/// during `host_iroh_reach`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteAllowed {
    pub endpoint: EndpointId,
    pub relays: Vec<RelayUrl>,
    pub addrs: Vec<SocketAddr>,
    pub ssh_port: u16,
}

#[derive(Clone, Debug)]
struct PendingReach {
    host: String,
    endpoint: EndpointId,
    relays: Vec<RelayUrl>,
    addrs: Vec<SocketAddr>,
}

/// Active in-memory `host_iroh_reach` verification targets, scoped strictly to
/// the lifetime of each [`PendingReachGuard`] so `control.sock`'s `irohProxy`
/// can verify a real SSH session over `river-pilot/ssh/1` BEFORE mutating
/// `iroh-hosts.toml` or touching any existing host link.
static PENDING_REACHES: LazyLock<Mutex<HashMap<u64, PendingReach>>> = LazyLock::new(Mutex::default);
static NEXT_PENDING_REACH_ID: AtomicU64 = AtomicU64::new(1);

/// RAII guard removing one in-flight `host_iroh_reach` verification route from
/// `PENDING_REACHES` when verification finishes, fails, or is cancelled.
pub(crate) struct PendingReachGuard(u64);

impl Drop for PendingReachGuard {
    fn drop(&mut self) {
        PENDING_REACHES.lock().remove(&self.0);
    }
}

pub(crate) fn register_pending_reach(
    host: String,
    endpoint: EndpointId,
    relays: Vec<RelayUrl>,
    addrs: Vec<SocketAddr>,
) -> PendingReachGuard {
    let token = NEXT_PENDING_REACH_ID.fetch_add(1, Ordering::Relaxed);
    PENDING_REACHES.lock().insert(
        token,
        PendingReach {
            host,
            endpoint,
            relays,
            addrs,
        },
    );
    PendingReachGuard(token)
}

/// Looks up an active in-flight `host_iroh_reach` verification target matching
/// BOTH `host` and `endpoint`. Returns the daemon-owned relay and address hints
/// gathered during `allow_on_remote` (never caller-supplied hints).
pub fn pending_reach_for(
    host: &str,
    endpoint: EndpointId,
) -> Option<(Vec<RelayUrl>, Vec<SocketAddr>)> {
    PENDING_REACHES
        .lock()
        .iter()
        .filter(|(_, entry)| entry.host == host && entry.endpoint == endpoint)
        .max_by_key(|(token, _)| *token)
        .map(|(_, entry)| (entry.relays.clone(), entry.addrs.clone()))
}

/// Daemon-registered SSH bootstrap hook for `host_iroh_reach` (matching
/// `crate::host_install::Installer`, since `river-pilot-core` does not depend on
/// `river-pilot-daemon`'s SSH runner).
pub trait HostReacher: Send + Sync {
    fn allow_on_remote(
        &self,
        host: &str,
        my_endpoint: &str,
        my_name: &str,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteAllowed>> + Send>>;

    /// Grants this computer native links (`river-pilot/link/1`) on `host`,
    /// as the daemon whose host id is `my_host`, over direct SSH as
    /// `allow_on_remote` reaches it, once `host_iroh_reach` has verified the
    /// link through `river-pilot/ssh/1` and saved it: a reach that fails
    /// leaves no native grant behind. A host whose River Pilot predates
    /// native links keeps its SSH-only allowance.
    ///
    /// Defaults to `Ok(())` for in-process core unit tests.
    fn grant_native_on_remote(
        &self,
        _host: &str,
        _my_endpoint: &str,
        _my_name: &str,
        _my_host: &str,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
        Box::pin(async { Ok(()) })
    }

    /// Verifies a full non-interactive SSH session (`BatchMode=yes`, host-key
    /// check, and authentication) to `host` over `river-pilot/ssh/1` BEFORE
    /// `host_iroh_reach` writes `[[dial]]` or tears down the existing link.
    ///
    /// Defaults to `Ok(())` for in-process core unit tests that exercise
    /// `host_iroh_reach` without a live `sshd` or `control.sock`.
    fn verify_ssh_over_iroh(
        &self,
        _host: &str,
        _endpoint: &str,
        _control_socket: Option<&Path>,
        _banner: &str,
        _remote_ssh_port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
        Box::pin(async { Ok(()) })
    }
}

/// Holds the daemon-registered [`HostReacher`].
#[derive(Default)]
pub struct HostReach {
    reacher: Mutex<Option<Arc<dyn HostReacher>>>,
}

/// Registers `reacher` on `core` for `host_iroh_reach`.
pub fn register_reacher(core: &Core, reacher: Arc<dyn HostReacher>) {
    *core.state.host_reach.reacher.lock() = Some(reacher);
}

/// Test hook invoked inside [`sync_allowed_from_disk`] immediately after
/// reading `iroh-hosts.toml` and before calling `sync_allowed_and_revoke`,
/// while `IROH_HOSTS_SAVES` must remain held.
#[cfg(test)]
pub(crate) static SYNC_AFTER_LOAD_HOOK: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

/// Syncs `ssh_iroh::allowed()` from `iroh-hosts.toml`, immediately revoking
/// any live `river-pilot/ssh/1` connections whose peer was removed, and returns the
/// loaded file (or default if invalid, logging a warning).
///
/// Holds `IROH_HOSTS_SAVES` across both reading from disk and updating
/// `ssh_iroh::allowed()` so a concurrent `host_iroh_disallow` cannot interleave
/// between load and apply and have its revocation overwritten by a stale reload.
pub(crate) fn sync_allowed_from_disk() -> IrohHosts {
    let _guard = IROH_HOSTS_SAVES.lock();
    let loaded = match IrohHosts::load_from(&file()) {
        Ok(hosts) => hosts,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "reading {FILE}; treating as empty");
            IrohHosts::default()
        }
    };
    let links = match IrohLinks::load_from(&links_file()) {
        Ok(links) => links,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "reading {LINKS_FILE}; granting no native links");
            IrohLinks::default()
        }
    };
    #[cfg(test)]
    if let Some(hook) = SYNC_AFTER_LOAD_HOOK.lock().take() {
        hook();
    }
    sync_allowed_and_revoke(&loaded, &links);
    loaded
}

/// The computers granted native links that `hosts` also allows, as their
/// endpoint IDs, for `host_iroh_status` and the `hosts` RPC.
fn linked_json(hosts: &IrohHosts) -> Value {
    let mut linked: Vec<String> = IrohLinks::load_from(&links_file())
        .unwrap_or_default()
        .grants_in(hosts)
        .into_keys()
        .map(|id| id.to_string())
        .collect();
    linked.sort();
    json!(linked)
}

/// Removes a `[[dial]]` entry for `host` when `remove_host` deletes a host
/// from `hosts.toml`. Touches nothing on disk if `iroh-hosts.toml` is absent
/// or `core` is running closed.
pub(crate) fn remove_dial_on_host_removal(core: &Core, host: &str) {
    if crate::config::is_closed(core) || !file().exists() {
        return;
    }
    let removed = IrohHosts::update_for(core, |hosts| {
        let before = hosts.dial.len();
        let endpoint = hosts
            .dial_for(host)
            .and_then(|d| d.endpoint.parse::<EndpointId>().ok());
        hosts.dial.retain(|entry| entry.host != host);
        let changed = hosts.dial.len() != before;
        let still_used = endpoint.is_some_and(|ep| hosts.dial_for_endpoint(&ep).is_some());
        Ok((changed, (changed, endpoint.filter(|_| !still_used))))
    });
    if let Ok((true, evict)) = removed {
        if let Some(ep) = evict {
            crate::phone_endpoint::evict_ssh_peer(ep);
        }
        crate::phones::configure(core);
    }
}

/// This daemon's endpoint ID if the endpoint is running or an `iroh.key`
/// already exists on disk (never creates a key on disk).
pub fn existing_endpoint_id(core: &Core) -> Option<String> {
    if let Some(id) = crate::phone_endpoint::host_endpoint_status().id {
        return Some(id);
    }
    let host = core.state.host.clone();
    let key = crate::iroh_key::load_existing(&core.state.root, &host)
        .ok()
        .flatten()?;
    Some(SecretKey::from_bytes(key.bytes()).public().to_string())
}

/// Additive summary embedded into the `hosts` backend response.
pub struct HostsSummary {
    pub self_endpoint: Option<String>,
    pub iroh_hosts: Value,
}

/// Builds the additive Iroh host-link fields for the `hosts` RPC.
pub fn hosts_summary(core: &Core) -> HostsSummary {
    let self_endpoint = existing_endpoint_id(core);
    let loaded = IrohHosts::load().unwrap_or_default();
    let dial: Vec<Value> = loaded.dial.iter().map(dial_json).collect();
    let iroh_hosts = json!({
        "endpoint": self_endpoint,
        "sshPort": loaded.ssh_port,
        "allow": loaded.allow,
        "linked": linked_json(&loaded),
        "dial": dial,
    });
    HostsSummary {
        self_endpoint,
        iroh_hosts,
    }
}

fn dial_json(entry: &DialHost) -> Value {
    let live_path = entry
        .endpoint
        .parse::<EndpointId>()
        .ok()
        .and_then(crate::phone_endpoint::ssh_peer_path);
    let mut obj = json!({
        "host": entry.host,
        "endpoint": entry.endpoint,
        "relays": entry.relays,
        "addrs": entry.addrs,
        "fallbackSsh": entry.fallback_ssh,
    });
    if let Some(path) = live_path {
        obj["livePath"] = json!(path);
    }
    obj
}

fn status_json(core: &Core) -> Result<Value> {
    let mut endpoint = crate::phone_endpoint::host_endpoint_status();
    if endpoint.id.is_none() {
        endpoint.id = existing_endpoint_id(core);
    }
    let loaded = IrohHosts::load()?;
    let dial: Vec<Value> = loaded.dial.iter().map(dial_json).collect();
    Ok(json!({
        "endpoint": endpoint,
        "sshPort": loaded.ssh_port,
        "allow": loaded.allow,
        "linked": linked_json(&loaded),
        "dial": dial,
    }))
}

/// Reads and validates an RFC 4253 §4.2 SSH-2.0 server identification line
/// from `recv`, bounded to [`SSH_BANNER_MAX_BYTES`] bytes and [`STEP_DEADLINE`]
/// (10 s). Requires a `\n` terminator within the byte cap and printable
/// US-ASCII (`0x20..=0x7E`) only, rejecting ANSI escapes, embedded CR/NUL,
/// control characters, and bidi Unicode.
pub async fn read_ssh_banner(
    recv: &mut river_pilot_net::iroh::endpoint::RecvStream,
) -> Result<String> {
    tokio::time::timeout(STEP_DEADLINE, read_ssh_banner_bytes(recv))
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "timed out after {}s waiting for SSH banner over river-pilot/ssh/1",
                STEP_DEADLINE.as_secs()
            )
        })?
}

async fn read_ssh_banner_bytes(
    recv: &mut river_pilot_net::iroh::endpoint::RecvStream,
) -> Result<String> {
    let mut buf = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    while buf.len() < SSH_BANNER_MAX_BYTES {
        let Some(n) = recv
            .read(&mut byte)
            .await
            .context("reading SSH server banner over river-pilot/ssh/1")?
        else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    validate_ssh_banner_bytes(&buf)
}

/// Validates raw bytes read for an SSH-2.0 identification line per RFC 4253 §4.2.
pub(crate) fn validate_ssh_banner_bytes(bytes: &[u8]) -> Result<String> {
    ensure!(
        !bytes.is_empty(),
        "river-pilot/ssh/1 stream closed before an SSH banner arrived (is sshd listening on the remote host?)"
    );
    ensure!(
        bytes.len() <= SSH_BANNER_MAX_BYTES && bytes.ends_with(b"\n"),
        "SSH server banner was not terminated with LF within {SSH_BANNER_MAX_BYTES} bytes"
    );
    let without_lf = &bytes[..bytes.len() - 1];
    let line_bytes = without_lf.strip_suffix(b"\r").unwrap_or(without_lf);
    ensure!(
        line_bytes.iter().all(|&b| (0x20..=0x7E).contains(&b)),
        "SSH server banner contains invalid or non-printable bytes"
    );
    let line = std::str::from_utf8(line_bytes)
        .context("SSH server banner is not valid UTF-8")?
        .to_owned();
    ensure!(
        line.starts_with("SSH-2.0-"),
        "expected an SSH-2.0 banner over river-pilot/ssh/1, got {line:?}"
    );
    Ok(line)
}

#[derive(Clone, Debug)]
struct ProbeOutcome {
    /// The SSH server's identification line over `river-pilot/ssh/1`; empty
    /// when a native link answered.
    banner: String,
    /// The ALPN the probe reached the far end's daemon on.
    protocol: &'static [u8],
    path: String,
    relay: Option<String>,
    addr: Option<String>,
}

fn path_parts(path: Option<PathKind>) -> (String, Option<String>, Option<String>) {
    match path {
        Some(PathKind::Direct(addr)) => ("direct".to_owned(), None, Some(addr.to_string())),
        Some(PathKind::Relay(url)) => ("relayed".to_owned(), Some(url.to_string()), None),
        None => ("unknown".to_owned(), None, None),
    }
}

/// Probes `endpoint` for a native link (`river-pilot/link/1`), and for an
/// SSH server through `river-pilot/ssh/1` when its daemon serves no native
/// link or cannot reach its own control socket.
async fn probe_endpoint(
    core: &Core,
    endpoint: EndpointId,
    relays: &[RelayUrl],
    addrs: &[SocketAddr],
) -> Result<ProbeOutcome> {
    ensure!(
        !crate::config::is_closed(core),
        "River Pilot is running closed because its settings did not load; fix the settings file and restart River Pilot before probing over Iroh"
    );
    ensure!(
        !core.state.config.lock().shared_daemon.enabled,
        "This daemon is in shared mode; outbound host links are disabled."
    );
    let _lease = crate::phone_endpoint::acquire_probe_lease(core);
    let status = crate::phone_endpoint::wait_for_ready(STEP_DEADLINE).await?;
    ensure!(
        status.state == "ready",
        "local Iroh endpoint is not ready ({}): {}",
        status.state,
        status.error.as_deref().unwrap_or("still starting")
    );
    match probe_link(endpoint, relays, addrs).await {
        Ok(outcome) => Ok(outcome),
        Err(LinkProbe::Unavailable(error)) => {
            tracing::debug!(
                endpoint = %endpoint.fmt_short(),
                error = %format!("{error:#}"),
                "no native link; probing river-pilot/ssh/1"
            );
            probe_ssh(core, endpoint, relays, addrs).await
        }
        Err(LinkProbe::Failed(error)) => Err(error),
    }
}

/// Why a `river-pilot/link/1` probe did not reach a daemon serving links.
enum LinkProbe {
    /// The far end serves no native link, grants this computer none, or its
    /// daemon could not take one: `river-pilot/ssh/1` may still reach it.
    Unavailable(anyhow::Error),
    /// The far end could not be reached at all.
    Failed(anyhow::Error),
}

impl LinkProbe {
    fn of(error: anyhow::Error) -> Self {
        if river_pilot_net::alpn_unserved(&error)
            || river_pilot_net::closed_with(&error, CloseCode::NOT_LINKED)
        {
            Self::Unavailable(error)
        } else {
            Self::Failed(error)
        }
    }
}

async fn probe_link(
    endpoint: EndpointId,
    relays: &[RelayUrl],
    addrs: &[SocketAddr],
) -> std::result::Result<ProbeOutcome, LinkProbe> {
    let mut stream = crate::phone_endpoint::open_link_stream_unpooled(endpoint, relays, addrs)
        .await
        .map_err(LinkProbe::of)?;
    let mut shutdown = stream.shutdown.clone();
    let exchange = async {
        stream
            .send
            .write_all(format!("{}\n", crate::ssh_iroh::LINK_PROBE).as_bytes())
            .await
            .context("sending a river-pilot/link/1 probe")?;
        let _ = stream.send.finish();
        let answer = stream
            .recv
            .read_to_end(4096)
            .await
            .context("reading the river-pilot/link/1 probe's answer")?;
        serde_json::from_slice::<Value>(&answer)
            .context("the river-pilot/link/1 probe's answer is not JSON")
    };
    let answer = tokio::select! {
        biased;
        () = shutdown.wait() => {
            return Err(LinkProbe::Failed(anyhow::anyhow!("local Iroh endpoint shut down during probe")));
        }
        answer = tokio::time::timeout(STEP_DEADLINE, exchange) => answer
            .map_err(|_| anyhow::anyhow!(
                "timed out after {}s waiting for the river-pilot/link/1 probe's answer",
                STEP_DEADLINE.as_secs()
            ))
            .and_then(|answer| answer)
            .map_err(LinkProbe::of)?,
    };
    if answer["ok"] != true {
        return Err(LinkProbe::Unavailable(anyhow::anyhow!(
            "the far end's daemon took no native link: {}",
            answer["error"].as_str().unwrap_or("no reason given")
        )));
    }
    let (path, relay, addr) = path_parts(stream.path.clone());
    Ok(ProbeOutcome {
        // No SSH server answered: `protocol` says what did.
        banner: String::new(),
        protocol: river_pilot_net::LINK_ALPN,
        path,
        relay,
        addr,
    })
}

/// Probes `endpoint`'s SSH server through `river-pilot/ssh/1`: its banner,
/// which `host_iroh_reach` verifies SSH against.
async fn probe_ssh(
    core: &Core,
    endpoint: EndpointId,
    relays: &[RelayUrl],
    addrs: &[SocketAddr],
) -> Result<ProbeOutcome> {
    ensure!(
        !crate::config::is_closed(core),
        "River Pilot is running closed because its settings did not load; fix the settings file and restart River Pilot before probing over Iroh"
    );
    ensure!(
        !core.state.config.lock().shared_daemon.enabled,
        "This daemon is in shared mode; outbound host links are disabled."
    );
    let _lease = crate::phone_endpoint::acquire_probe_lease(core);
    let status = crate::phone_endpoint::wait_for_ready(STEP_DEADLINE).await?;
    ensure!(
        status.state == "ready",
        "local Iroh endpoint is not ready ({}): {}",
        status.state,
        status.error.as_deref().unwrap_or("still starting")
    );
    let mut stream =
        crate::phone_endpoint::open_ssh_stream_unpooled(endpoint, relays, addrs).await?;
    let mut shutdown = stream.shutdown.clone();
    // Bound BOTH the client banner write and the server banner read under one
    // STEP_DEADLINE timeout, and abort immediately if the local endpoint shuts down.
    let exchange = async {
        // QUIC `open_bi()` is lazy on the wire until the first byte is written;
        // sending an RFC 4253 §4.2 client identification line opens the stream
        // at the remote `SshProtocol::accept_bi()` immediately and gives `sshd`
        // a clean banner exchange.
        stream
            .send
            .write_all(b"SSH-2.0-River_Pilot_Probe\r\n")
            .await
            .context("sending SSH probe banner over river-pilot/ssh/1")?;
        let banner = read_ssh_banner_bytes(&mut stream.recv).await?;
        let _ = stream.send.finish();
        Ok::<String, anyhow::Error>(banner)
    };
    let banner = tokio::select! {
        biased;
        () = shutdown.wait() => bail!("local Iroh endpoint shut down during probe"),
        res = tokio::time::timeout(STEP_DEADLINE, exchange) => {
            res.map_err(|_| anyhow::anyhow!(
                "timed out after {}s waiting for SSH banner over river-pilot/ssh/1",
                STEP_DEADLINE.as_secs()
            ))??
        }
    };
    let path_kind = stream.path.clone();
    drop(stream);
    let (path, relay, addr) = path_parts(path_kind);
    Ok(ProbeOutcome {
        banner,
        protocol: crate::ssh_iroh::ALPN,
        path,
        relay,
        addr,
    })
}

fn string_list(params: &Value, key: &str) -> Result<Vec<String>> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .with_context(|| format!("{key} entries must be strings"))
            })
            .collect(),
        Some(_) => bail!("{key} must be a list of strings"),
    }
}

/// Dispatches the `host_iroh_*` backend RPCs (`METHODS`).
pub async fn backend(core: &Core, method: &str, params: &Value) -> Result<Value> {
    match method {
        "host_iroh_status" => {
            let core = core.clone();
            tokio::task::spawn_blocking(move || status_json(&core))
                .await
                .context("joining host_iroh_status")?
        }
        "host_iroh_allow" => {
            let raw_endpoint = params["endpoint"]
                .as_str()
                .context("An endpoint is required")?;
            let id = parse_endpoint_id(raw_endpoint)?;
            let name = params["name"]
                .as_str()
                .map(clean_host_name)
                .filter(|n| !n.is_empty());
            // Native links only when asked for: a caller from before them
            // grants `river-pilot/ssh/1` alone, as it always did. A native
            // grant names the host id the computer's daemon links as.
            let native = params["native"].as_bool().unwrap_or(false);
            let link_host = params["linkHost"]
                .as_str()
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(str::to_owned);
            ensure!(
                !native || link_host.is_some(),
                "A native grant needs the host id of the computer's daemon (linkHost)"
            );
            let core_for_save = core.clone();
            let (entry, ssh_port, linked) = tokio::task::spawn_blocking(move || {
                IrohHosts::update_with_links(&core_for_save, |hosts, links| {
                    let canonical = id.to_string();
                    let entry = if let Some(existing) =
                        hosts.allow.iter_mut().find(|e| e.endpoint == canonical)
                    {
                        if let Some(name) = name {
                            existing.name = name;
                        }
                        // A native grant is bound to its entry's `addedAt`:
                        // an entry written by hand with none gets one now.
                        if native && existing.added_at.is_empty() {
                            existing.added_at = chrono::Utc::now().to_rfc3339();
                        }
                        existing.clone()
                    } else {
                        let entry = AllowedHost {
                            endpoint: canonical,
                            name: name.unwrap_or_else(|| id.fmt_short().to_string()),
                            added_at: chrono::Utc::now().to_rfc3339(),
                        };
                        hosts.allow.push(entry.clone());
                        entry
                    };
                    let ssh_port = hosts.ssh_port;
                    if let Some(link_host) = link_host.filter(|_| native) {
                        links.grant(id, &entry.added_at, &link_host);
                    }
                    let linked = links.grants_in(hosts).contains_key(&id);
                    Ok((true, (entry, ssh_port, linked)))
                })
            })
            .await
            .context("joining host_iroh_allow")??;

            crate::phones::configure(core);
            let mut endpoint = crate::phone_endpoint::wait_for_ready_with_relay(STEP_DEADLINE)
                .await
                .unwrap_or_else(|_| crate::phone_endpoint::host_endpoint_status());
            if endpoint.id.is_none() {
                endpoint.id = existing_endpoint_id(core);
            }
            crate::peers::emit_hosts(core);
            Ok(json!({
                "allowed": entry,
                "linked": linked,
                "sshPort": ssh_port,
                "endpoint": endpoint,
            }))
        }
        "host_iroh_disallow" => {
            let raw_endpoint = params["endpoint"]
                .as_str()
                .context("An endpoint is required")?;
            let id = parse_endpoint_id(raw_endpoint)?;
            let core_for_save = core.clone();
            let removed = tokio::task::spawn_blocking(move || {
                IrohHosts::update_for(&core_for_save, |hosts| {
                    let canonical = id.to_string();
                    let before = hosts.allow.len();
                    hosts.allow.retain(|entry| entry.endpoint != canonical);
                    let changed = hosts.allow.len() != before;
                    Ok((changed, changed))
                })
            })
            .await
            .context("joining host_iroh_disallow")??;

            // Defense-in-depth: also revoke even if the peer was not on disk.
            let disallowed = Close::new(CloseCode::REVOKED, "computer disallowed");
            crate::ssh_iroh::lines().revoke(&id, &disallowed);
            crate::ssh_iroh::link_lines().revoke(&id, &disallowed);
            crate::phones::configure(core);
            crate::peers::emit_hosts(core);
            let mut endpoint = crate::phone_endpoint::host_endpoint_status();
            if endpoint.id.is_none() {
                endpoint.id = existing_endpoint_id(core);
            }
            Ok(json!({
                "removed": removed,
                "endpoint": endpoint,
            }))
        }
        "host_iroh_enable" => {
            ensure!(
                !core.state.config.lock().shared_daemon.enabled,
                "This daemon is in shared mode; outbound host links are disabled."
            );
            let host = params["host"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("A host is required")?
                .to_owned();
            validate_iroh_host_name(&host)?;
            let raw_endpoint = params["endpoint"]
                .as_str()
                .context("An endpoint is required")?;
            let id = parse_endpoint_id(raw_endpoint)?;
            let relays = parse_relay_hints(&string_list(params, "relays")?)?;
            let addrs = parse_addr_hints(&string_list(params, "addrs")?)?;
            let fallback_ssh = params["fallbackSsh"].as_bool().unwrap_or(true);

            let entry = DialHost {
                host: host.clone(),
                endpoint: id.to_string(),
                relays: relays.into_iter().map(|u| u.to_string()).collect(),
                addrs: addrs.into_iter().map(|a| a.to_string()).collect(),
                fallback_ssh,
            };
            let core_for_save = core.clone();
            let entry_to_save = entry.clone();
            tokio::task::spawn_blocking(move || {
                IrohHosts::update_for(&core_for_save, |hosts| {
                    hosts.dial.retain(|e| e.host != entry_to_save.host);
                    hosts.dial.push(entry_to_save);
                    Ok((true, ()))
                })
            })
            .await
            .context("joining host_iroh_enable")??;

            crate::phones::configure(core);
            let mut endpoint = crate::phone_endpoint::wait_for_ready(STEP_DEADLINE)
                .await
                .unwrap_or_else(|_| crate::phone_endpoint::host_endpoint_status());
            if endpoint.id.is_none() {
                endpoint.id = existing_endpoint_id(core);
            }
            let redialed = crate::peers::redial_host(core, &host)?;
            crate::peers::emit_hosts(core);
            Ok(json!({
                "dial": dial_json(&entry),
                "redialed": redialed,
                "endpoint": endpoint,
            }))
        }
        "host_iroh_disable" => {
            let host = params["host"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("A host is required")?
                .to_owned();
            validate_iroh_host_name(&host)?;
            let core_for_save = core.clone();
            let host_for_save = host.clone();
            let (removed, evict) = tokio::task::spawn_blocking(move || {
                IrohHosts::update_for(&core_for_save, |hosts| {
                    let prev_endpoint = hosts
                        .dial_for(&host_for_save)
                        .and_then(|d| d.endpoint.parse::<EndpointId>().ok());
                    let before = hosts.dial.len();
                    hosts.dial.retain(|e| e.host != host_for_save);
                    let changed = hosts.dial.len() != before;
                    let still_used =
                        prev_endpoint.is_some_and(|ep| hosts.dial_for_endpoint(&ep).is_some());
                    Ok((changed, (changed, prev_endpoint.filter(|_| !still_used))))
                })
            })
            .await
            .context("joining host_iroh_disable")??;

            if let Some(ep) = evict {
                crate::phone_endpoint::evict_ssh_peer(ep);
            }
            let redialed = crate::peers::redial_host(core, &host)?;
            crate::phones::configure(core);
            crate::peers::emit_hosts(core);
            let mut endpoint = crate::phone_endpoint::host_endpoint_status();
            if endpoint.id.is_none() {
                endpoint.id = existing_endpoint_id(core);
            }
            Ok(json!({
                "removed": removed,
                "redialed": redialed,
                "endpoint": endpoint,
            }))
        }
        "host_iroh_probe" => {
            ensure!(
                !core.state.config.lock().shared_daemon.enabled,
                "This daemon is in shared mode; outbound host links are disabled."
            );
            let raw_endpoint = params["endpoint"]
                .as_str()
                .context("An endpoint is required")?;
            let id = parse_endpoint_id(raw_endpoint)?;
            let mut relays = parse_relay_hints(&string_list(params, "relays")?)?;
            let mut addrs = parse_addr_hints(&string_list(params, "addrs")?)?;
            if relays.is_empty() && addrs.is_empty() {
                let host_hint = params["host"].as_str().map(str::trim).map(str::to_owned);
                let loaded = tokio::task::spawn_blocking(IrohHosts::load)
                    .await
                    .context("joining host_iroh_probe config read")?
                    .unwrap_or_default();
                let matching = host_hint
                    .as_deref()
                    .and_then(|h| loaded.dial_for(h))
                    .or_else(|| loaded.dial_for_endpoint(&id));
                if let Some(dial) = matching {
                    relays = parse_relay_hints(&dial.relays).unwrap_or_default();
                    addrs = parse_addr_hints(&dial.addrs).unwrap_or_default();
                }
            }
            let outcome = probe_endpoint(core, id, &relays, &addrs).await?;
            Ok(json!({
                "ok": true,
                "protocol": String::from_utf8_lossy(outcome.protocol),
                "banner": outcome.banner,
                "path": outcome.path,
                "relay": outcome.relay,
                "addr": outcome.addr,
            }))
        }
        "host_iroh_reach" => {
            ensure!(
                !crate::config::is_closed(core),
                "River Pilot is running closed because its settings did not load; fix the settings file and restart River Pilot before enabling Iroh host links"
            );
            ensure!(
                !core.state.config.lock().shared_daemon.enabled,
                "This daemon is in shared mode; outbound host links are disabled."
            );
            let host = params["host"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("A host is required")?
                .to_owned();
            validate_iroh_host_name(&host)?;
            let reacher = core
                .state
                .host_reach
                .reacher
                .lock()
                .clone()
                .context("This daemon cannot bootstrap Iroh host links over SSH")?;

            // 1. Ensure THIS daemon's endpoint is up with its iroh.key ID.
            let _lease = crate::phone_endpoint::acquire_probe_lease(core);
            let local_status = crate::phone_endpoint::wait_for_ready(STEP_DEADLINE).await?;
            let my_id = local_status
                .id
                .clone()
                .context("local Iroh endpoint became ready without an endpoint ID")?;
            let my_name = crate::remote_control::computer_name();

            // 2. Run ONE SSH command on `host` to allow THIS computer on `host`
            //    and read back `host`'s endpoint ID, relays, and direct addrs.
            let remote = reacher
                .allow_on_remote(&host, &my_id, &my_name)
                .await
                .with_context(|| format!("allowing this computer on {host} over SSH"))?;

            // 3. Live probe over `river-pilot/ssh/1` (banner + full non-interactive
            //    SSH handshake & auth through the same `iroh-proxy` identity path
            //    the link will use) BEFORE mutating `iroh-hosts.toml` or touching
            //    any existing SSH link.
            let probe = probe_ssh(core, remote.endpoint, &remote.relays, &remote.addrs)
                .await
                .with_context(|| {
                    format!(
                        "Iroh probe to {host} ({}) failed before switchover; existing SSH link left untouched",
                        remote.endpoint
                    )
                })?;

            let pending = register_pending_reach(
                host.clone(),
                remote.endpoint,
                remote.relays.clone(),
                remote.addrs.clone(),
            );
            let control_socket = core.state.control_socket.lock().clone();
            reacher
                .verify_ssh_over_iroh(
                    &host,
                    &remote.endpoint.to_string(),
                    control_socket.as_deref(),
                    &probe.banner,
                    remote.ssh_port,
                )
                .await?;

            // 4. Full SSH verification succeeded: persist `[[dial]]` with
            //    `fallbackSsh = true` while `_lease` keeps the local endpoint
            //    alive, then drop `pending` and cleanly reconnect `host` over
            //    Iroh!
            let entry = DialHost {
                host: host.clone(),
                endpoint: remote.endpoint.to_string(),
                relays: remote.relays.into_iter().map(|u| u.to_string()).collect(),
                addrs: remote.addrs.into_iter().map(|a| a.to_string()).collect(),
                fallback_ssh: true,
            };
            let core_for_save = core.clone();
            let entry_to_save = entry.clone();
            tokio::task::spawn_blocking(move || {
                IrohHosts::update_for(&core_for_save, |hosts| {
                    hosts.dial.retain(|e| e.host != entry_to_save.host);
                    hosts.dial.push(entry_to_save);
                    Ok((true, ()))
                })
            })
            .await
            .context("joining host_iroh_reach save")??;
            drop(pending);

            // Only now, verified and saved here: native links on `host` too,
            // where its River Pilot has them, so no reach that failed leaves
            // one behind there. The link works through `river-pilot/ssh/1`
            // without them, so a failure here is no reason to stop.
            let my_host = core.state.store.lock().host.clone();
            if let Err(error) = reacher
                .grant_native_on_remote(&host, &my_id, &my_name, &my_host)
                .await
            {
                tracing::warn!(
                    host = %host,
                    error = %format!("{error:#}"),
                    "granting native links on the host; linking through river-pilot/ssh/1"
                );
            }

            crate::phones::configure(core);
            let redialed = crate::peers::redial_host(core, &host)?;
            crate::peers::emit_hosts(core);
            Ok(json!({
                "ok": true,
                "host": host,
                "endpoint": entry.endpoint,
                "banner": probe.banner,
                "path": probe.path,
                "relay": probe.relay,
                "addr": probe.addr,
                "redialed": redialed,
                "dial": dial_json(&entry),
            }))
        }
        other => bail!("Unknown backend operation: {other}"),
    }
}
