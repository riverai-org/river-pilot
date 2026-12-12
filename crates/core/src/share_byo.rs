//! Bring-your-own (BYO) HTTP [`ShareProvider`] backend, forward/rollback-safe
//! `share-providers.toml` storage, and single-slot destination-tagged secrets.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use river_pilot_harness::tools::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::api_keys::Secrets;
use crate::app::Core;
use crate::artifact_shares::{
    self as shares, ShareAudienceKind as Audience, ShareProvider, ShareRemoteResult, ShareRevoke,
    ShareUpload,
};
use crate::http_body::{ReadCappedError, read_capped};
use crate::store::Store;

/// Filename stored beside the profile's `config.toml`.
pub const FILE: &str = "share-providers.toml";
/// Hard upper bound on HTTP response bodies read from a BYO share endpoint.
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// Keeps `share-{8hex}-{id}` inside the 64-char secret-account budget (`64 - 15 = 49`).
pub const MAX_PROVIDER_ID_LEN: usize = 49;
/// Serializes in-process writes; cross-process writes are atomic last-writer-wins.
static SAVE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
fn default_auth_header() -> String {
    "Authorization".into()
}
fn default_auth_scheme() -> String {
    "Bearer".into()
}
pub(crate) fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}
fn scrub_reqwest(err: reqwest::Error) -> String {
    crate::credentials::scrub(&err.without_url().to_string())
}
/// Rejects provider IDs reserved by built-in share providers (e.g. `github-gist`).
pub(crate) fn ensure_not_reserved(id: &str) -> Result<()> {
    let builtin = crate::modules::share_providers();
    let taken = id == crate::share_github::GIST_PROVIDER_ID || builtin.iter().any(|p| p.id() == id);
    ensure!(!taken, "Provider id {id:?} is reserved");
    Ok(())
}
/// Configuration for one BYO HTTP share provider (`kind = "http"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HttpProviderConfig {
    pub id: String,
    pub label: String,
    pub url: String,
    #[serde(default = "default_auth_header")]
    pub auth_header: String,
    #[serde(default = "default_auth_scheme")]
    pub auth_scheme: String,
    #[serde(default)]
    pub auth_gated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience_label: Option<String>,
    /// Unrecognized future fields preserved verbatim across load/save cycles.
    #[serde(default, flatten)]
    pub extra: toml::Table,
}
impl HttpProviderConfig {
    /// User-facing audience label, falling back to a default derived from `auth_gated`.
    pub fn effective_audience_label(&self) -> &str {
        let def = if self.auth_gated {
            "Restricted"
        } else {
            "Anyone with the link"
        };
        non_empty(self.audience_label.as_deref()).unwrap_or(def)
    }
    /// Validates and canonicalizes fields while allowing existing built-in ID clashes to load.
    pub fn validate_and_normalize(&mut self) -> Result<()> {
        self.id = normalize_id(&self.id)?;
        self.label = clean_text(&self.label, 80)?;
        ensure!(!self.label.is_empty(), "Display label is required");
        self.url = canonical_dest(self)?;
        let header = non_empty(Some(&self.auth_header)).unwrap_or("Authorization");
        let parsed = HeaderName::from_bytes(header.as_bytes()).context("Invalid auth header")?;
        const BANNED: &str = "host content-length transfer-encoding connection cookie upgrade \
            te trailer proxy-authorization content-type expect keep-alive proxy-connection \
            accept-encoding";
        let banned = BANNED.split_whitespace().any(|h| h == parsed.as_str());
        ensure!(!banned, "Forbidden auth header");
        self.auth_header = header.into();
        self.auth_scheme = validate_auth_scheme(&self.auth_scheme)?;
        if let Some(raw) = self.audience_label.as_deref() {
            let trimmed = clean_text(raw, 120)?;
            self.audience_label = (!trimmed.is_empty()).then_some(trimmed);
        }
        self.extra.remove("kind");
        Ok(())
    }
}
/// Reason a BYO share provider ID cannot be repointed, re-added, or deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutstandingSharesError {
    /// Active, pending, in-flight, or uncertain shares must be revoked first.
    ActiveOrPending {
        provider_id: String,
        action: &'static str,
    },
    /// Forgotten (`abandoned`) shares remain recorded for this ID; pick a new ID.
    RetiredByForgottenShares {
        provider_id: String,
        action: &'static str,
    },
}
impl std::fmt::Display for OutstandingSharesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ActiveOrPending {
                provider_id,
                action,
            } => write!(
                f,
                "Revoke active or pending shares for provider {provider_id:?} before {action}"
            ),
            Self::RetiredByForgottenShares {
                provider_id,
                action,
            } => write!(
                f,
                "Provider {provider_id:?} is retired by forgotten shares; choose a new ID instead of {action}"
            ),
        }
    }
}
impl std::error::Error for OutstandingSharesError {}
/// Entry in `share-providers.toml`; unrecognized kinds and invalid `"http"` stay in `Unknown`.
#[derive(Clone, Debug, PartialEq)]
pub enum ProviderEntry {
    Http(HttpProviderConfig),
    Unknown(toml::Value),
}
impl ProviderEntry {
    pub fn id(&self) -> Option<String> {
        match self {
            Self::Http(cfg) => Some(cfg.id.clone()),
            Self::Unknown(val) => non_empty(val.get("id")?.as_str()).map(str::to_ascii_lowercase),
        }
    }
}
#[derive(Deserialize)]
struct RawFile {
    #[serde(default)]
    providers: Vec<toml::Value>,
    #[serde(default, flatten)]
    extra: toml::Table,
}
fn de_zeroizing<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(d).map(Zeroizing::new)
}
#[derive(Deserialize)]
struct SecretEnvelope {
    dest: String,
    #[serde(deserialize_with = "de_zeroizing")]
    secret: Zeroizing<String>,
}
#[derive(Serialize)]
struct SecretEnvelopeRef<'a> {
    dest: &'a str,
    secret: &'a str,
}
/// Parsed contents of `share-providers.toml` (with unknown top-level keys in `extra`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareProvidersFile {
    pub entries: Vec<ProviderEntry>,
    pub extra: toml::Table,
}
fn parse_http_table(table: &toml::Table) -> Result<HttpProviderConfig> {
    let mut body = table.clone();
    body.remove("kind");
    let mut cfg: HttpProviderConfig = toml::Value::Table(body).try_into()?;
    cfg.validate_and_normalize()?;
    Ok(cfg)
}
impl ShareProvidersFile {
    /// Path to `share-providers.toml` beside the profile's `config.toml`.
    pub fn path_beside(config_path: &Path) -> PathBuf {
        config_path.with_file_name(FILE)
    }
    /// Parses `share-providers.toml`, preserving unknown kinds, invalid `"http"`, and top-level keys.
    pub fn parse_str(text: &str) -> Result<Self> {
        let raw: RawFile = toml::from_str(text).context("Parsing share-providers.toml")?;
        let mut entries = Vec::with_capacity(raw.providers.len());
        let mut seen = HashSet::new();
        for item in raw.providers {
            let table = item.as_table().context("Provider entry must be a table")?;
            let kind = table.get("kind").and_then(toml::Value::as_str);
            let kind = non_empty(kind).context("Missing kind")?;
            let entry = if kind == "http" {
                match parse_http_table(table) {
                    Ok(cfg) => ProviderEntry::Http(cfg),
                    Err(err) => {
                        tracing::warn!(error = %format!("{err:#}"), "preserving invalid http share provider entry");
                        ProviderEntry::Unknown(item)
                    }
                }
            } else {
                ProviderEntry::Unknown(item)
            };
            if let Some(id) = entry.id() {
                ensure!(seen.insert(id.clone()), "Duplicate provider id {id:?}");
            }
            entries.push(entry);
        }
        let extra = raw.extra;
        Ok(Self { entries, extra })
    }
    /// Loads `share-providers.toml` via the no-follow private-file reader (empty if absent).
    pub fn load_from(path: &Path) -> Result<Self> {
        let bytes = crate::private_file::read(path, "share providers config")
            .with_context(|| format!("Reading {}", path.display()))?;
        match bytes {
            Some(bytes) => {
                let text = String::from_utf8(bytes)
                    .with_context(|| format!("Reading {}", path.display()))?;
                Self::parse_str(&text)
            }
            None => Ok(Self::default()),
        }
    }
    /// Writes `share-providers.toml` privately, preserving unknown entries and top-level keys.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let mut seen = HashSet::new();
        let mut providers = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            let (id, val) = match entry {
                ProviderEntry::Http(cfg) => {
                    let mut normalized = cfg.clone();
                    normalized.validate_and_normalize()?;
                    let mut value = toml::Value::try_from(&normalized)?;
                    let table = value.as_table_mut().context("Expected table")?;
                    table.insert("kind".into(), "http".into());
                    (Some(normalized.id), value)
                }
                ProviderEntry::Unknown(val) => {
                    let kind = val.get("kind").and_then(toml::Value::as_str);
                    ensure!(val.is_table() && non_empty(kind).is_some(), "Invalid entry");
                    (entry.id(), val.clone())
                }
            };
            if let Some(id) = id {
                ensure!(seen.insert(id.clone()), "Duplicate provider id {id:?}");
            }
            providers.push(val);
        }
        let mut root = self.extra.clone();
        root.remove("providers");
        if !providers.is_empty() {
            root.insert("providers".into(), providers.into());
        }
        let text = toml::to_string_pretty(&root)?;
        crate::private_file::write(path, text.as_bytes(), "share providers config")
    }
    fn http_pos(&self, id: &str) -> Result<Option<usize>> {
        let entries = &self.entries;
        let pos = entries.iter().position(|e| e.id().as_deref() == Some(id));
        let ok = pos.is_none_or(|idx| matches!(entries[idx], ProviderEntry::Http(_)));
        ensure!(
            ok,
            "Provider id {id:?} is reserved by an unrecognized entry"
        );
        Ok(pos)
    }

    /// Builds active [`ShareProvider`] instances, skipping unknown kinds,
    /// built-in ID clashes, and unbuildable entries.
    pub fn build_providers(
        &self,
        config_path: &Path,
        secrets: Arc<dyn Secrets>,
    ) -> Result<Vec<Arc<dyn ShareProvider>>> {
        let mut providers: Vec<Arc<dyn ShareProvider>> = Vec::new();
        for entry in &self.entries {
            let ProviderEntry::Http(cfg) = entry else {
                continue;
            };
            if ensure_not_reserved(&cfg.id).is_err() {
                tracing::warn!(id = %cfg.id, "skipping BYO provider colliding with built-in");
                continue;
            }
            match HttpByoShareProvider::new(cfg.clone(), config_path.to_path_buf(), secrets.clone())
            {
                Ok(built) => providers.push(Arc::new(built)),
                Err(error) => {
                    tracing::warn!(
                        provider = %cfg.id,
                        error = %format!("{error:#}"),
                        "skipping invalid BYO HTTP share provider"
                    );
                }
            }
        }
        Ok(providers)
    }
}
/// Disjoint profile-scoped secret slot (`share-{hash}-{id}`) for BYO provider `id`.
pub fn secret_account(config_path: &Path, id: &str) -> String {
    crate::api_keys::share_account_for(config_path, id)
}
/// Canonical destination URL used both as endpoint base and secret-envelope binding.
pub fn canonical_dest(config: &HttpProviderConfig) -> Result<String> {
    let url = validate_url(&config.url, false)?;
    Ok(url.as_str().trim_end_matches('/').into())
}
/// Reads the provider's secret; returns `Ok(None)` when absent or bound to another destination.
pub fn read_secret(
    secrets: &dyn Secrets,
    config_path: &Path,
    config: &HttpProviderConfig,
) -> Result<Option<Zeroizing<String>>> {
    let expected = canonical_dest(config)?;
    let acct = secret_account(config_path, &normalize_id(&config.id)?);
    let Some(raw) = secrets.read_optional(&acct).context("Read share secret")? else {
        return Ok(None);
    };
    let raw = Zeroizing::new(raw);
    let mut env: SecretEnvelope =
        serde_json::from_str(&raw).map_err(|_| anyhow!("Invalid share secret"))?;
    let trimmed = env.secret.trim();
    if env.dest != expected || trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() != env.secret.len() {
        env.secret = Zeroizing::new(trimmed.to_owned());
    }
    Ok(Some(env.secret))
}
/// Classifies any shares blocking `action` on `provider_id`.
pub fn outstanding_shares_error(
    store: &Store,
    provider_id: &str,
    action: &'static str,
) -> Result<Option<OutstandingSharesError>> {
    const SQL: &str = "SELECT \
        EXISTS(SELECT 1 FROM artifact_shares WHERE provider = ?1 \
          AND (state NOT IN ('revoked', 'abandoned') OR upload_uncertain = 1 OR upload_in_flight = 1)), \
        EXISTS(SELECT 1 FROM artifact_shares WHERE provider = ?1 AND state = 'abandoned')";
    let (active, abandoned): (bool, bool) = store
        .conn
        .query_row(SQL, [provider_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let provider_id = provider_id.to_owned();
    Ok(if active {
        Some(OutstandingSharesError::ActiveOrPending {
            provider_id,
            action,
        })
    } else if abandoned {
        Some(OutstandingSharesError::RetiredByForgottenShares {
            provider_id,
            action,
        })
    } else {
        None
    })
}
/// Whether `provider_id` has non-revoked, abandoned, in-flight, or uncertain shares.
pub fn has_outstanding_shares(store: &Store, provider_id: &str) -> Result<bool> {
    Ok(outstanding_shares_error(store, provider_id, "modifying it")?.is_some())
}
fn ensure_no_outstanding_shares(store: &Store, id: &str, action: &'static str) -> Result<()> {
    if let Some(err) = outstanding_shares_error(store, id, action)? {
        return Err(err.into());
    }
    Ok(())
}
/// Saves/updates an HTTP provider; blocks built-in IDs and URL change/re-add with shares.
pub fn save_provider(
    config_path: &Path,
    secrets: &dyn Secrets,
    store: &Store,
    mut config: HttpProviderConfig,
    secret: Option<&str>,
) -> Result<HttpProviderConfig> {
    config.validate_and_normalize()?;
    let id = config.id.clone();
    ensure_not_reserved(&id)?;
    let trimmed = secret.map(str::trim);
    let encoded = if let Some(token) = trimmed.filter(|t| !t.is_empty()) {
        build_auth_value(&config.auth_scheme, token)?;
        let raw = serde_json::to_string(&SecretEnvelopeRef {
            dest: &config.url,
            secret: token,
        })
        .map_err(|_| anyhow!("Encode share secret"))?;
        Some(Zeroizing::new(raw))
    } else {
        None
    };
    let _lock = SAVE_LOCK.lock();
    let path = ShareProvidersFile::path_beside(config_path);
    let acct = secret_account(config_path, &id);
    let mut file = ShareProvidersFile::load_from(&path)?;
    let mut url_changed = false;
    if let Some(idx) = file.http_pos(&id)? {
        if let ProviderEntry::Http(existing) = &file.entries[idx] {
            url_changed = canonical_dest(existing)? != config.url;
            if url_changed {
                ensure_no_outstanding_shares(store, &id, "changing its URL")?;
            }
            let extra = &mut config.extra;
            for (key, val) in &existing.extra {
                extra.entry(key.clone()).or_insert_with(|| val.clone());
            }
        }
        file.entries[idx] = ProviderEntry::Http(config.clone());
    } else {
        ensure_no_outstanding_shares(store, &id, "re-adding it")?;
        file.entries.push(ProviderEntry::Http(config.clone()));
    }
    file.save_to(&path)?;
    if let Some(raw) = encoded {
        secrets.save(&acct, &raw).context("Save share secret")?;
    } else if trimmed == Some("") || url_changed {
        secrets.delete(&acct).context("Remove share secret")?;
    }
    Ok(config)
}
/// Blocks deletion with outstanding shares, then deletes secret slot BEFORE TOML entry.
pub fn delete_provider(
    config_path: &Path,
    secrets: &dyn Secrets,
    store: &Store,
    id: &str,
) -> Result<bool> {
    let norm = normalize_id(id)?;
    let _lock = SAVE_LOCK.lock();
    let path = ShareProvidersFile::path_beside(config_path);
    let acct = secret_account(config_path, &norm);
    let mut file = ShareProvidersFile::load_from(&path)?;
    let Some(pos) = file.http_pos(&norm)? else {
        return Ok(false);
    };
    ensure_no_outstanding_shares(store, &norm, "deleting it")?;
    secrets.delete(&acct).context("Remove share secret")?;
    file.entries.remove(pos);
    file.save_to(&path)?;
    Ok(true)
}
pub(crate) fn reset_secret_accounts(config_path: &Path, secrets: &dyn Secrets) {
    let path = ShareProvidersFile::path_beside(config_path);
    let Some(text) = crate::api_keys::read_config_for_reset(&path) else {
        return;
    };
    let Ok(raw) = toml::from_str::<RawFile>(&text) else {
        tracing::warn!(path = %path.display(), "reading {FILE} for reset failed");
        return;
    };
    for entry in &raw.providers {
        if let Some(Ok(id)) = entry
            .get("id")
            .and_then(toml::Value::as_str)
            .map(normalize_id)
        {
            let acct = secret_account(config_path, &id);
            if let Err(err) = secrets.delete(&acct) {
                tracing::warn!(%acct, error = %format!("{err:#}"), "reset secret delete failed");
            }
        }
    }
}
fn normalize_id(raw: &str) -> Result<String> {
    let id = raw.trim().to_ascii_lowercase();
    let valid_byte = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    let good = !id.is_empty() && id.len() <= MAX_PROVIDER_ID_LEN && id.bytes().all(valid_byte);
    let dashes = !id.starts_with('-') && !id.ends_with('-') && !id.contains("--");
    ensure!(good && dashes, "Invalid share provider id");
    Ok(id)
}
fn clean_text(raw: &str, max_chars: usize) -> Result<String> {
    let trimmed = raw.trim();
    let ok = trimmed.chars().count() <= max_chars && !trimmed.chars().any(char::is_control);
    ensure!(ok, "Invalid field value");
    Ok(trimmed.into())
}
/// Validates an HTTP auth scheme as empty (raw token) or an RFC 7230 token (`tchar`).
fn validate_auth_scheme(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let is_tchar = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    let ok = trimmed.len() <= 64 && trimmed.bytes().all(is_tchar);
    ensure!(ok, "Invalid auth scheme");
    Ok(trimmed.into())
}
/// Builds a sensitive auth [`HeaderValue`] without emitting token material in errors.
pub(crate) fn build_auth_value(scheme: &str, token: &str) -> Result<HeaderValue> {
    let mut raw = Zeroizing::new(String::with_capacity(scheme.len() + 1 + token.len()));
    if !scheme.is_empty() {
        raw.push_str(scheme);
        raw.push(' ');
    }
    raw.push_str(token);
    let mut val = HeaderValue::from_str(&raw).map_err(|_| anyhow!("Invalid auth token"))?;
    val.set_sensitive(true);
    Ok(val)
}
/// Security rule: HTTPS-only except loopback (`provider::is_loopback_url`),
/// no URL credentials, and no query/fragment on configured base URLs.
pub(crate) fn validate_url(raw: &str, allow_query: bool) -> Result<Url> {
    let trimmed = raw.trim();
    let bad = trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace());
    ensure!(!bad, "Invalid URL");
    let url = Url::parse(trimmed).context("Invalid URL")?;
    let has_creds = !url.username().is_empty() || url.password().is_some();
    ensure!(!has_creds, "URL credentials are not allowed");
    let has_query = url.query().is_some() || url.fragment().is_some();
    ensure!(allow_query || !has_query, "No query/fragment");
    ensure!(url.host_str().is_some(), "Missing URL host");
    let is_loopback = crate::provider::is_loopback_url(url.as_str());
    let allowed = url.scheme() == "https" || (url.scheme() == "http" && is_loopback);
    ensure!(allowed, "Share URL must use HTTPS (or loopback HTTP)");
    Ok(url)
}

fn valid_remote_id(id: &str) -> bool {
    let ok = !id.is_empty() && id.len() <= 256 && !matches!(id, "." | "..");
    ok && !id.chars().any(char::is_control)
}

fn revoked_json_flag(raw: &[u8]) -> Option<bool> {
    serde_json::from_slice::<Value>(raw)
        .ok()
        .and_then(|val| val.as_object()?.get("revoked")?.as_bool())
}

async fn read_response_body(resp: Response) -> Result<Vec<u8>> {
    read_capped(resp, MAX_RESPONSE_BYTES)
        .await
        .map_err(|err| match err {
            ReadCappedError::TooLarge => {
                anyhow!("Response exceeded size limit ({MAX_RESPONSE_BYTES} bytes)")
            }
            ReadCappedError::Timeout => anyhow!("Reading response timed out"),
            ReadCappedError::Transport(err) => {
                anyhow!("Reading response: {}", scrub_reqwest(err))
            }
        })
}

/// HTTP-backed BYO [`ShareProvider`] with redirect refusal, bounded reads, and
/// destination-bound credentials.
pub struct HttpByoShareProvider {
    config: HttpProviderConfig,
    config_path: PathBuf,
    secrets: Arc<dyn Secrets>,
    client: reqwest::Client,
    timeout: Duration,
}

impl HttpByoShareProvider {
    pub fn new(
        mut config: HttpProviderConfig,
        config_path: PathBuf,
        secrets: Arc<dyn Secrets>,
    ) -> Result<Self> {
        config.validate_and_normalize()?;
        ensure_not_reserved(&config.id)?;
        // Security rule: never follow redirects so auth headers cannot leak cross-origin.
        let client = rustls_provider::http_client()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            config,
            config_path,
            secrets,
            client,
            timeout: Duration::from_secs(60),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn endpoint_url(&self, segments: &[&str]) -> Result<Url> {
        let mut url = self.config.url.trim_end_matches('/').to_owned();
        for seg in segments {
            url.push('/');
            url.push_str(&urlencoding::encode(seg));
        }
        Url::parse(&url).context("Invalid endpoint URL")
    }

    pub(crate) async fn prepare(
        &self,
        method: Method,
        url: Url,
        secret_override: Option<&str>,
    ) -> Result<RequestBuilder> {
        let token = match non_empty(secret_override) {
            Some(tok) => Some(Zeroizing::new(tok.to_owned())),
            None => {
                let secrets = self.secrets.clone();
                let path = self.config_path.clone();
                let config = self.config.clone();
                let task = move || read_secret(secrets.as_ref(), &path, &config);
                tokio::task::spawn_blocking(task).await??
            }
        };
        let mut req = self.client.request(method, url).timeout(self.timeout);
        if let Some(tok) = token {
            let name = HeaderName::from_bytes(self.config.auth_header.as_bytes())?;
            req = req.header(name, build_auth_value(&self.config.auth_scheme, &tok)?);
        }
        Ok(req)
    }

    async fn send(&self, req: RequestBuilder, op: &str) -> Result<Response> {
        let map_err = |err| anyhow!("{op}: {}", scrub_reqwest(err));
        let resp = req.send().await.map_err(map_err)?;
        let code = resp.status().as_u16();
        ensure!(
            !resp.status().is_redirection(),
            "Share endpoint redirected (HTTP {code}); redirects are refused"
        );
        Ok(resp)
    }

    fn validate_upload(
        &self,
        upload: &ShareUpload,
        is_update: bool,
    ) -> Result<(Url, Option<String>)> {
        ensure!(
            self.supports_audience(upload.audience_kind),
            "Unsupported share audience"
        );
        let is_text = std::str::from_utf8(&upload.bytes).is_ok()
            && !upload.bytes.contains(&0)
            && !shares::is_unsupported_binary_or_image(&upload.bytes, None);
        ensure!(is_text, "{}", shares::UNSUPPORTED_BINARY_SHARE_ERROR);
        if is_update {
            let remote_id = non_empty(upload.remote_id.as_deref()).context("Remote id required")?;
            ensure!(valid_remote_id(remote_id), "Invalid remote share id");
            let url = self.endpoint_url(&["shares", remote_id])?;
            return Ok((url, Some(remote_id.to_owned())));
        }
        Ok((self.endpoint_url(&["shares"])?, None))
    }

    async fn send_upload(
        &self,
        core: &Core,
        upload: ShareUpload,
        is_update: bool,
    ) -> Result<ShareRemoteResult> {
        if is_update
            && let Some(remaining) = core
                .state
                .shares
                .uncertain_upload_grace_remaining(&upload.share_id)
        {
            return Err(shares::UploadGraceActiveError { remaining }.into());
        }
        let (url, expected_id) = self
            .validate_upload(&upload, is_update)
            .map_err(shares::PreUploadError)?;
        let method = if is_update { Method::PUT } else { Method::POST };
        let req = self
            .prepare(method, url, None)
            .await
            .map_err(shares::PreUploadError)?;
        let payload = json!({
            "shareId": upload.share_id,
            "sourceKey": upload.source_key,
            "startedAtMs": upload.upload_started_at_ms,
            "title": upload.title,
            "filename": upload.filename,
            "contentType": upload.content_type,
            "revision": upload.revision,
            "liveSync": upload.live_sync,
            "bytesBase64": B64.encode(&upload.bytes),
        });
        let resp = self.send(req.json(&payload), "HTTP share upload").await?;
        let status = resp.status();
        let code = status.as_u16();
        if !matches!(status, StatusCode::OK | StatusCode::CREATED) {
            if is_update && matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
                let raw = read_response_body(resp).await?;
                let revoked_flag = revoked_json_flag(&raw);
                let gone = (status == StatusCode::GONE && revoked_flag != Some(false))
                    || (status == StatusCode::NOT_FOUND && revoked_flag == Some(true));
                if gone {
                    return Err(shares::ShareError::RemoteGone.into());
                }
            }
            bail!("Endpoint returned HTTP {code}");
        }
        let raw = read_response_body(resp).await?;
        let body: Value = serde_json::from_slice(&raw).context("Parsing endpoint JSON")?;
        let remote_id = if let Some(expected) = expected_id {
            if let Some(val) = body.get("id").filter(|v| !v.is_null()) {
                let raw_id = val
                    .as_str()
                    .context("Endpoint returned invalid remote share id during update")?;
                ensure!(
                    raw_id.trim() == expected,
                    "Endpoint changed remote share id during update"
                );
            }
            expected
        } else {
            let id = non_empty(body["id"].as_str()).context("Response missing id")?;
            ensure!(valid_remote_id(id), "Invalid remote share id");
            id.to_owned()
        };
        let raw_url = body["url"].as_str().or_else(|| body["shareUrl"].as_str());
        let url = validate_url(raw_url.context("Response missing url")?, true)?.into();
        Ok(ShareRemoteResult {
            remote_id,
            url,
            revision: Some(upload.revision),
            audience_label: Some(self.config.effective_audience_label().into()),
        })
    }

    /// Lightweight `HEAD <base>/shares` probe to verify endpoint reachability and auth.
    pub async fn test_connection(&self, secret: Option<&str>) -> Result<String> {
        let url = self.endpoint_url(&["shares"])?;
        let limit = self.timeout.min(Duration::from_secs(15));
        let req = self.prepare(Method::HEAD, url, secret).await?;
        let resp = self.send(req.timeout(limit), "Probe").await?;
        let code = resp.status().as_u16();
        match code {
            200..=299 | 405 => Ok(format!("Connected to {}", self.config.label)),
            401 | 403 => bail!("Endpoint rejected credentials (HTTP {code})"),
            _ => bail!("Share endpoint returned HTTP {code}"),
        }
    }
}

impl ShareProvider for HttpByoShareProvider {
    fn id(&self) -> &str {
        &self.config.id
    }
    fn label(&self) -> &str {
        &self.config.label
    }
    fn default_audience_kind(&self) -> Audience {
        if self.config.auth_gated {
            Audience::Custom
        } else {
            Audience::AnyoneWithLink
        }
    }
    fn supports_audience(&self, kind: Audience) -> bool {
        kind == self.default_audience_kind()
    }
    fn audience_label(&self, _kind: Audience, _emails: &[String]) -> String {
        self.config.effective_audience_label().into()
    }
    fn capabilities(&self) -> shares::ShareCapabilities {
        shares::ShareCapabilities {
            browser_url: true,
            auth_gated: self.config.auth_gated,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: false,
        }
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, shares::ShareProviderStatus> {
        Box::pin(async { shares::ShareProviderStatus::Ready })
    }
    fn publish<'a>(
        &'a self,
        core: &'a Core,
        upload: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move { self.send_upload(core, upload, false).await })
    }
    fn update<'a>(
        &'a self,
        core: &'a Core,
        upload: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move { self.send_upload(core, upload, true).await })
    }
    fn revoke<'a>(&'a self, _core: &'a Core, req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let remote_id = non_empty(req.remote_id.as_deref());
            let url = match remote_id {
                Some(id) if valid_remote_id(id) => self.endpoint_url(&["shares", id])?,
                Some(_) => bail!("Invalid remote share id"),
                None => self.endpoint_url(&["shares", "revoke-by-source"])?,
            };
            let method = remote_id.map_or(Method::POST, |_| Method::DELETE);
            let mut builder = self.prepare(method, url, None).await?;
            if remote_id.is_none() {
                builder = builder.json(&json!({
                    "shareId": req.share_id,
                    "sourceKey": req.source_key,
                    "revokedAtMs": req.revoked_at_ms,
                }));
            }
            let resp = self.send(builder, "HTTP share revoke").await?;
            let code = resp.status().as_u16();
            let raw = read_response_body(resp).await?;
            let json_revoked = revoked_json_flag(&raw);
            let confirmed = match (remote_id.is_some(), code) {
                (_, 204) => true,
                (true, 410) => json_revoked != Some(false),
                (true, 200 | 404) | (false, 200) => json_revoked == Some(true),
                _ => false,
            };
            ensure!(confirmed, "Share revocation not confirmed (HTTP {code})");
            Ok(())
        })
    }
}
