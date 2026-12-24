//! Provider-agnostic artifact sharing, central privacy preflight, crash-safe
//! revocation, and live-sync management for workspace files, briefs, and plans.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::Read as _,
    ops::{Deref, DerefMut, Range},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Weak,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::future::join_all;
use notify::{EventKind, RecursiveMode};
use parking_lot::{Mutex, MutexGuard};
use river_pilot_harness::{Class, policy::ProtectedDirs, tools::BoxFuture};
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, WeakCore},
    model::Thread,
    session::CallPolicy,
    share_image_files::{DocumentPlace, ImageRules, Picture, PublishedDocument, publish_document},
    share_paths::Names,
    store::Store,
};

/// Event emitted whenever this host's artifact shares change.
pub const EVENT: &str = "river-pilot-shares-changed";

/// Maximum permitted byte size for any shared artifact (50 MB).
pub const MAX_SHARE_BYTES: usize = 50_000_000;

/// User-facing error returned when attempting to share binary, archive, PDF, or
/// raster image files in v1 (text-only release).
pub const UNSUPPORTED_BINARY_SHARE_ERROR: &str = "Sharing binary, archive, and image files isn't supported yet — only text files, Markdown, HTML, SVG, briefs, and plans can be shared in v1.";

/// Whether `operation` is any artifact-sharing workflow op (local-user or peer).
pub(crate) fn is_share_workflow_op(operation: &str) -> bool {
    is_peer_share_workflow_op(operation)
        || matches!(
            operation,
            "share_update"
                | "share_set_live_sync"
                | "share_forget_removed_provider"
                | "share_byo"
                | crate::tools::SHARE_ARTIFACT
        )
}

/// Whether `operation` may be forwarded from a directly linked personal peer
/// to the owning computer (`link::PEER_ARTIFACT_SHARES`).
///
/// A peer's preflight never ends an existing share: `share_preview` only reads,
/// `share_create` creates new shares only, and a refused `share_update` changes
/// nothing. `share_set_live_sync`, `share_byo`, `share_forget_removed_provider`,
/// and `share_artifact` remain strictly local to the owning computer.
pub(crate) fn is_peer_share_workflow_op(operation: &str) -> bool {
    matches!(
        operation,
        "share_providers"
            | "share_list"
            | "share_preview"
            | "share_create"
            | "share_update"
            | "share_revoke"
    )
}

/// Central session/actor authorization gate enforced on the owning computer
/// before any SQLite lookup for artifact-sharing workflow operations.
/// Refuses shared-daemon clients, shared owning daemons, live or remembered
/// shared peers, unadmitted peers, phones, and local-only share operations
/// from peers.
pub(crate) fn authorize_workflow_session(
    core: &Core,
    actor: &Actor,
    operation: &str,
    shared_client: bool,
) -> Result<()> {
    if shared_client {
        bail!("Not available on this host");
    }
    match actor {
        Actor::User => Ok(()),
        Actor::Peer(from)
            if is_peer_share_workflow_op(operation)
                && !core.state.peers.is_shared()
                && !core.state.config.lock().shared_daemon.enabled
                && !crate::peers::is_shared_host(core, from)
                && !core
                    .state
                    .reader
                    .lock()
                    .remembered_shared(from)
                    .unwrap_or(true)
                && core
                    .state
                    .peers
                    .get(from)
                    .is_some_and(|peer| !peer.is_shared()) =>
        {
            Ok(())
        }
        _ => bail!("Not available on this host"),
    }
}

/// Default debounce window for file live-sync updates.
const DEFAULT_LIVE_SYNC_DEBOUNCE: Duration = Duration::from_millis(500);

/// Quiet window used to confirm a modified file is no longer mid-save
/// (e.g. an in-place `O_TRUNC` + `write` editor save) before live-sync uploads it.
const LIVE_SYNC_FILE_STABILITY_WINDOW: Duration = Duration::from_millis(100);

/// Backoff schedule for background remote revocation retries.
const REVOKE_RETRY_DELAYS: &[Duration] = &[
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// Maximum bounded retries for transient live-sync errors (such as a non-atomic
/// editor save briefly unlinking a file or unrelated privacy-epoch churn).
const LIVE_SYNC_TRANSIENT_RETRIES: usize = 3;

/// Bounded backoff schedule for live-sync updates when a provider is transiently
/// unavailable (`!Ready`) or returns a transient upload error.
const LIVE_SYNC_RETRY_DELAYS: &[Duration] = &[
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// Live `Core` weak references so SQLite-level flag/trash transitions can
/// wake background watcher-stop and remote revocation tasks even when a
/// caller mutates `Store` directly without going through `Action::SetFlag`.
static ACTIVE_CORES: LazyLock<Mutex<Vec<WeakCore>>> = LazyLock::new(Mutex::default);

pub(crate) fn register_active_core(core: &Core) {
    let mut cores = ACTIVE_CORES.lock();
    cores.retain(|weak| weak.upgrade().is_some());
    cores.push(core.downgrade());
}

#[cfg(debug_assertions)]
std::thread_local! {
    static SHARES_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Returns `true` when the current thread currently holds any `Shares` mutex.
/// Checked by `StoreLock` / `Readers` in debug builds to enforce disjoint lock ordering.
#[cfg(debug_assertions)]
pub(crate) fn shares_lock_held() -> bool {
    SHARES_LOCK_DEPTH.with(|depth| depth.get() > 0)
}

/// Mutex wrapper that asserts in debug builds that no `StoreLock` or `Readers`
/// guard is held on the current thread when acquiring a `Shares` mutex.
struct SharesMutex<T>(Mutex<T>);

impl<T: Default> Default for SharesMutex<T> {
    fn default() -> Self {
        Self(Mutex::new(T::default()))
    }
}

struct SharesGuard<'a, T> {
    guard: MutexGuard<'a, T>,
}

impl<T> Deref for SharesGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for SharesGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

#[cfg(debug_assertions)]
impl<T> Drop for SharesGuard<'_, T> {
    fn drop(&mut self) {
        SHARES_LOCK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

impl<T> SharesMutex<T> {
    fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }

    fn lock(&self) -> SharesGuard<'_, T> {
        #[cfg(debug_assertions)]
        {
            debug_assert!(
                !crate::store_lock::store_lock_held(),
                "Lock order violation: acquiring a Shares mutex while holding Store/Reader lock"
            );
            SHARES_LOCK_DEPTH.with(|depth| depth.set(depth.get() + 1));
        }
        SharesGuard {
            guard: self.0.lock(),
        }
    }
}

/// The `PRAGMA user_version` a store holding unrevoked or in-flight artifact
/// shares needs: `5`, which pre-sharing builds refuse to open ("older than the
/// store"), so rolling back never opens a store with active shares or durable
/// `pending_revoke` tombstones. Returns `2` when none remain so clean stores
/// roll back seamlessly (`store::ensure_flag_schema_version_conn`).
pub(crate) fn fence(conn: &rusqlite::Connection) -> Result<i64> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='artifact_shares')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(2);
    }
    let fenced: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM artifact_shares
            WHERE state IN ('active', 'pending_publish', 'pending_revoke')
               OR upload_in_flight = 1
        )",
        [],
        |row| row.get(0),
    )?;
    Ok(if fenced { 5 } else { 2 })
}

/// Production uncertain-upload revoke grace window: 60 s HTTP request timeout +
/// 60 s server-side completion margin so late remote commits settle before final DELETE.
pub(crate) const UPLOAD_REQUEST_TIMEOUT_MS: i64 = 60_000;
pub(crate) const UNCERTAIN_UPLOAD_COMPLETION_MARGIN_MS: i64 = 60_000;
pub(crate) const PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS: i64 =
    UPLOAD_REQUEST_TIMEOUT_MS + UNCERTAIN_UPLOAD_COMPLETION_MARGIN_MS;
#[cfg(test)]
const DEFAULT_TEST_GRACE_MS: i64 = 50;
const GRACE_SHUTDOWN_POLL_SLICE: Duration = Duration::from_millis(250);

fn format_utc_ms(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .unwrap_or_else(chrono::Utc::now)
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn parse_utc_ms(raw: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Capabilities advertised by a [`ShareProvider`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareCapabilities {
    pub browser_url: bool,
    pub auth_gated: bool,
    pub live_updates: bool,
    pub offline_durable: bool,
    pub supports_email_acl: bool,
}

/// Readiness status reported by a [`ShareProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShareProviderStatus {
    Ready,
    SignInRequired { account: String, label: String },
    Unconfigured { hint: String },
}

/// Audience access model for a shared artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShareAudienceKind {
    Org,
    Emails,
    RepoAccess,
    AnyoneWithLink,
    Custom,
}

impl ShareAudienceKind {
    pub const ALL: [Self; 5] = [
        Self::Org,
        Self::Emails,
        Self::RepoAccess,
        Self::AnyoneWithLink,
        Self::Custom,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Org => "org",
            Self::Emails => "emails",
            Self::RepoAccess => "repo_access",
            Self::AnyoneWithLink => "anyone_with_link",
            Self::Custom => "custom",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "org" => Ok(Self::Org),
            "emails" => Ok(Self::Emails),
            "repo_access" => Ok(Self::RepoAccess),
            "anyone_with_link" => Ok(Self::AnyoneWithLink),
            "custom" => Ok(Self::Custom),
            other => bail!("Unknown share audience kind: {other:?}"),
        }
    }
}

/// Returns `true` when changing from `(existing_kind, existing_emails)` to
/// `(new_kind, new_emails)` widens or changes the audience in a non-narrowing way.
fn audience_widens(
    existing_kind: ShareAudienceKind,
    existing_emails: &[String],
    new_kind: ShareAudienceKind,
    new_emails: &[String],
) -> bool {
    use ShareAudienceKind::{AnyoneWithLink, Custom, Emails, Org, RepoAccess};
    match (existing_kind, new_kind) {
        (Emails, Emails) => new_emails
            .iter()
            .any(|email| !existing_emails.iter().any(|existing| existing == email)),
        (Emails, Org | RepoAccess | AnyoneWithLink | Custom) => true,
        (Org, Org) | (RepoAccess, RepoAccess) | (AnyoneWithLink, AnyoneWithLink) => false,
        (Org | RepoAccess, Emails) => false,
        (Org | RepoAccess, AnyoneWithLink | Custom) => true,
        (Org, RepoAccess) | (RepoAccess, Org) => true,
        (AnyoneWithLink, Org | RepoAccess | Emails) => false,
        (AnyoneWithLink, Custom) => true,
        (Custom, Custom) => false,
        (Custom, _) => true,
    }
}

/// Artifact kind supported by the sharing engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShareTargetKind {
    File,
    Brief,
    Plan,
}

impl ShareTargetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Brief => "brief",
            Self::Plan => "plan",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "file" => Ok(Self::File),
            "brief" => Ok(Self::Brief),
            "plan" => Ok(Self::Plan),
            other => bail!("Unknown share target kind: {other:?}"),
        }
    }
}

/// Lifecycle state persisted in the local `artifact_shares` SQLite table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareState {
    PendingPublish,
    Active,
    PendingRevoke,
    Revoked,
    Abandoned,
}

impl ShareState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PendingPublish => "pending_publish",
            Self::Active => "active",
            Self::PendingRevoke => "pending_revoke",
            Self::Revoked => "revoked",
            Self::Abandoned => "abandoned",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pending_publish" => Ok(Self::PendingPublish),
            "active" => Ok(Self::Active),
            "pending_revoke" => Ok(Self::PendingRevoke),
            "revoked" => Ok(Self::Revoked),
            "abandoned" => Ok(Self::Abandoned),
            other => bail!("Unknown share state: {other:?}"),
        }
    }
}

/// Preflight-verified payload handed to a [`ShareProvider`] for publish or update.
#[derive(Clone, Debug)]
pub struct ShareUpload {
    pub share_id: String,
    pub remote_id: Option<String>,
    pub source_key: String,
    pub target_kind: ShareTargetKind,
    pub title: String,
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub audience_kind: ShareAudienceKind,
    pub audience_emails: Vec<String>,
    pub live_sync: bool,
    pub revision: u64,
    pub upload_started_at_ms: i64,
    pub workspace_path: Option<PathBuf>,
    /// Pictures to upload with the document. Empty unless the provider takes
    /// them ([`ShareProvider::max_image_bytes`]).
    pub images: Vec<ShareImage>,
    /// Where `bytes` names one of `images`, for the provider to link to it.
    pub image_slots: Vec<Range<usize>>,
    /// The link has held pictures, or may hold some whose upload got no answer.
    pub had_images: bool,
}

impl ShareUpload {
    /// The document with each picture's name replaced by its `link`.
    pub fn text_with_image_links(&self, link: impl Fn(&str) -> String) -> Result<String> {
        let text = std::str::from_utf8(&self.bytes).context("Shared document is not UTF-8")?;
        let mut out = String::with_capacity(text.len());
        let mut done = 0;
        for slot in &self.image_slots {
            out.push_str(&text[done..slot.start]);
            out.push_str(&link(&text[slot.clone()]));
            done = slot.end;
        }
        out.push_str(&text[done..]);
        Ok(out)
    }
}

/// A picture as it is uploaded: cleaned, and named only by its place in the
/// document and its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareImage {
    pub name: String,
    pub content_type: &'static str,
    pub sha256: String,
    pub bytes: Arc<Vec<u8>>,
}

/// What the user decided about a link's pictures, by [`ShareImage::sha256`]. One
/// in neither set is new, or changed since they looked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImageChoices {
    pub include: BTreeSet<String>,
    pub leave_out: BTreeSet<String>,
}

impl ImageChoices {
    fn includes(choices: Option<&Self>, sha256: &str) -> bool {
        choices.is_some_and(|choices| choices.include.contains(sha256))
    }

    fn decides(&self, sha256: &str) -> bool {
        self.include.contains(sha256) || self.leave_out.contains(sha256)
    }

    /// Without what `pictures` no longer shows: a picture that comes back is asked
    /// about again, as a path is.
    fn still_shown(mut self, pictures: &[Picture]) -> Self {
        let found = pictures
            .iter()
            .filter_map(|picture| picture.found.as_ref().ok());
        let shown: HashSet<&String> = found.map(|found| &found.sha256).collect();
        self.include.retain(|sha256| shown.contains(sha256));
        self.leave_out.retain(|sha256| shown.contains(sha256));
        self
    }
}

/// Result returned by a [`ShareProvider`] on `publish` or `update`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareRemoteResult {
    pub remote_id: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience_label: Option<String>,
}

/// Reads the local-only, non-secret state blob persisted for `provider` in
/// `share_provider_state` (`log::LOCAL`).
///
/// Never store secrets, OAuth tokens, API keys, or credentials in this table —
/// only non-secret provider metadata such as owner bindings, remote IDs, and
/// revision watermarks.
pub fn read_provider_state(core: &Core, provider: &str) -> Result<Option<String>> {
    let provider = provider.trim();
    ensure!(!provider.is_empty(), "Share provider ID must not be empty");
    let store = core.state.store.lock();
    store
        .conn
        .query_row(
            "SELECT body FROM share_provider_state WHERE provider = ?1",
            [provider],
            |row| row.get(0),
        )
        .optional()
        .context("Reading share_provider_state row")
}

/// Atomically reads and updates the local-only, non-secret state blob persisted
/// for `provider` in `share_provider_state` (`log::LOCAL`) inside a durable
/// SQLite transaction.
///
/// Never store secrets, OAuth tokens, API keys, or credentials in this table —
/// only non-secret provider metadata such as owner bindings, remote IDs, and
/// revision watermarks.
///
/// The closure receives `&mut Option<String>`: leave it unchanged to skip
/// writing, set `Some(body)` to upsert, or set `None` to remove the row.
/// Returning `Err` rolls back the transaction without modifying stored state.
///
/// `f` runs while holding the non-reentrant store lock, so it must not call
/// [`read_provider_state`] or any other helper that acquires the store lock.
pub fn mutate_provider_state<T, F>(core: &Core, provider: &str, f: F) -> Result<T>
where
    F: FnOnce(&mut Option<String>) -> Result<T>,
{
    let provider = provider.trim();
    ensure!(!provider.is_empty(), "Share provider ID must not be empty");
    let mut store = core.state.store.lock();
    store.with_durable_commit(|store| {
        store.atomically("mutate_share_provider_state", |store| {
            let existing: Option<String> = store
                .conn
                .query_row(
                    "SELECT body FROM share_provider_state WHERE provider = ?1",
                    [provider],
                    |row| row.get(0),
                )
                .optional()
                .context("Reading share_provider_state row")?;
            let mut next = existing.clone();
            let out = f(&mut next)?;
            if next != existing {
                match next {
                    Some(body) => {
                        store.conn.execute(
                            "INSERT INTO share_provider_state(provider, body) VALUES(?1, ?2)
                             ON CONFLICT(provider) DO UPDATE SET body = excluded.body",
                            params![provider, body],
                        )?;
                    }
                    None => {
                        store.conn.execute(
                            "DELETE FROM share_provider_state WHERE provider = ?1",
                            [provider],
                        )?;
                    }
                }
            }
            Ok(out)
        })
    })
}

/// Request handed to a [`ShareProvider`] to revoke a published share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareRevoke {
    pub share_id: String,
    pub remote_id: Option<String>,
    pub source_key: String,
    pub revoked_at_ms: i64,
    pub workspace_path: Option<PathBuf>,
}

/// Typed errors a [`ShareProvider`] may return from [`ShareProvider::update`]
/// to signal terminal remote state transitions to core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareError {
    /// The remote share identified by `req.remote_id` no longer exists at the
    /// provider. Core marks the local row `revoked`, stops live sync, clears
    /// its URL, and emits `river-pilot-shares-changed` so a subsequent explicit
    /// publish creates a fresh share without silently re-publishing on update.
    RemoteGone,
}

impl std::fmt::Display for ShareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RemoteGone => {
                f.write_str("This link was removed; publish again to create a new one.")
            }
        }
    }
}

impl std::error::Error for ShareError {}

fn is_remote_gone_error(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.downcast_ref::<ShareError>() == Some(&ShareError::RemoteGone))
}

/// Pluggable artifact sharing backend registered through [`crate::modules::ExtensionModule`].
pub trait ShareProvider: Send + Sync + 'static {
    fn id(&self) -> &str;
    fn label(&self) -> &str;
    fn default_audience_kind(&self) -> ShareAudienceKind;
    fn supports_audience(&self, _kind: ShareAudienceKind) -> bool {
        true
    }
    fn audience_label(&self, kind: ShareAudienceKind, emails: &[String]) -> String;
    fn capabilities(&self) -> ShareCapabilities;
    /// The most bytes one picture may have, for a provider that uploads a
    /// document's pictures and links to them; `None` for one that cannot.
    fn max_image_bytes(&self) -> Option<u64> {
        None
    }
    /// What the user should know about earlier versions of a link.
    fn history_note(&self) -> Option<&str> {
        None
    }
    /// What revoking a link does, where it differs from ending access at once.
    fn revoke_note(&self) -> Option<&str> {
        None
    }
    fn status<'a>(&'a self, core: &'a Core) -> BoxFuture<'a, ShareProviderStatus>;
    fn publish<'a>(
        &'a self,
        core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>>;
    fn update<'a>(
        &'a self,
        core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>>;
    fn revoke<'a>(&'a self, core: &'a Core, req: ShareRevoke) -> BoxFuture<'a, Result<()>>;
}

/// Returned by [`ShareProvider::update`] when an earlier uncertain upload is
/// still within its monotonic grace window; clears `upload_in_flight` without
/// extending the grace deadline.
#[derive(Debug)]
pub(crate) struct UploadGraceActiveError {
    pub remaining: Duration,
}

impl std::fmt::Display for UploadGraceActiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "A previous update to this share may still be completing remotely; retry in {}s.",
            self.remaining.as_secs().max(1)
        )
    }
}

impl std::error::Error for UploadGraceActiveError {}

/// Returned by [`ShareProvider::update`] when a failure occurred strictly
/// before any remote write was started (e.g. local validation, auth lookup, or
/// read-only pre-inspection), so settlement does not arm uncertain-upload grace.
#[derive(Debug)]
pub(crate) struct PreUploadError(pub anyhow::Error);

impl std::fmt::Display for PreUploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for PreUploadError {}

/// Tool operation for the built-in `share_artifact` agent tool.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ShareToolOp {
    Publish,
    List,
    Revoke,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ShareArtifactArgs {
    /// Operation: publish (creates or updates a share; always asks the user for approval),
    /// list (lists shares for this thread), or revoke (revokes a share by id).
    pub op: ShareToolOp,
    /// publish: artifact kind (`file`, `brief`, or `plan`). list: optional filter.
    #[serde(default)]
    pub target_kind: Option<ShareTargetKind>,
    /// publish: workspace file path or brief/plan ID. list: optional filter.
    #[serde(default)]
    pub target_ref: Option<String>,
    /// publish: optional share provider ID; omit for the default provider.
    #[serde(default)]
    pub provider: Option<String>,
    /// publish: optional title override.
    #[serde(default)]
    pub title: Option<String>,
    /// publish: keep the shared link updated automatically on edits. Default false.
    #[serde(default)]
    pub live_sync: Option<bool>,
    /// publish: optional audience kind override.
    #[serde(default)]
    pub audience_kind: Option<ShareAudienceKind>,
    /// publish: recipient email addresses when audience_kind is `emails`.
    #[serde(default)]
    pub audience_emails: Option<Vec<String>>,
    /// revoke: share ID to revoke.
    #[serde(default)]
    pub id: Option<String>,
    /// list: include revoked shares. Default false.
    #[serde(default)]
    pub include_revoked: Option<bool>,
}

/// Stored row in the local `artifact_shares` SQLite table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareRecord {
    pub id: String,
    pub host: String,
    pub thread_id: Option<String>,
    pub provider: String,
    pub source_key: String,
    pub target_kind: ShareTargetKind,
    pub target_ref: String,
    pub canonical_path: Option<String>,
    pub resolution_cwd: Option<String>,
    pub title: String,
    pub remote_id: Option<String>,
    pub url: String,
    pub audience_kind: ShareAudienceKind,
    pub audience_label: String,
    pub audience_emails: Vec<String>,
    pub live_sync: bool,
    pub revision: u64,
    pub sha256: String,
    pub state: ShareState,
    pub revoked_at_ms: Option<i64>,
    pub revoke_generation: i64,
    pub upload_in_flight: bool,
    pub audience_change_in_flight: bool,
    pub updated_at: String,
    pub upload_uncertain: bool,
    /// Paths the user has seen and lets this link name ([`Names::paths_in`]).
    pub confirmed_paths: BTreeSet<String>,
    /// The edit `sha256` names is not in the link: it waits for the user. An
    /// earlier version finds that hash equal, so it does not upload the edit.
    pub edit_waits: bool,
    /// `None` while the user was never asked, so the link describes every picture.
    pub images: Option<ImageChoices>,
    /// Hash of the text last sent with `images`, which names each by its content. Empty
    /// while an upload runs, and after one whose answer was lost.
    pub sent_sha256: String,
    /// The link has held pictures, or may have got some without an answer.
    pub had_images: bool,
}

/// One audience choice advertised by a [`ShareProvider`] in `share_providers`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareAudienceOption {
    pub kind: ShareAudienceKind,
    pub label: String,
}

/// Wire view of one registered provider returned by `share_providers`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareProviderInfo {
    pub id: String,
    pub label: String,
    pub audience_kind: ShareAudienceKind,
    pub audience_label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_audiences: Vec<ShareAudienceOption>,
    pub capabilities: ShareCapabilities,
    pub status: ShareProviderStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoke_note: Option<String>,
}

/// Wire view of one share returned by share workflow operations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareView {
    pub id: String,
    pub host: String,
    pub thread_id: Option<String>,
    pub provider: String,
    pub provider_label: String,
    pub provider_missing: bool,
    /// [`ShareProvider::revoke_note`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoke_note: Option<String>,
    pub target_kind: ShareTargetKind,
    pub target_ref: String,
    pub title: String,
    pub url: String,
    pub audience_kind: ShareAudienceKind,
    pub audience_label: String,
    pub audience_emails: Vec<String>,
    pub live_sync: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_sync_error: Option<String>,
    pub revision: u64,
    pub sha256: String,
    pub local_changed: bool,
    pub state: ShareState,
    pub updated_at: String,
}

/// Combined `#30936` privacy watermark capturing both durable SQLite deletion/flag
/// changes and in-memory flag-enable sequence numbers.
#[derive(Clone, Copy, Debug)]
pub struct PrivacyWatermark {
    pub deletion_seq: i64,
    pub flag_enable_seq: u64,
}

/// Caller context enforced inside the single [`preflight_share`] choke point
/// and [`authorize_share_for_caller`]. Shared-daemon clients, shared hosts,
/// phones, and unadmitted peers are refused before any SQLite lookup via
/// [`authorize_workflow_session`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum ShareCaller<'a> {
    /// Local user connected to a personal (non-shared) daemon.
    LocalUser,
    /// Directly linked personal peer daemon acting on visible owned threads.
    Peer {
        actor: &'a Actor,
        policy: &'a CallPolicy,
    },
    /// In-turn agent calling `share_artifact`.
    Agent { caller_thread_id: &'a str },
}

/// Structured preflight failure separating caller-only authorization denials
/// (which never revoke an owner's share), hard security/privacy violations
/// (which immediately stop live-sync and auto-revoke), and transient churn.
#[derive(Debug)]
pub(crate) enum PreflightError {
    CallerUnauthorized(anyhow::Error),
    SecurityOrPrivacy(anyhow::Error),
    Transient(anyhow::Error),
}

impl PreflightError {
    pub(crate) fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::CallerUnauthorized(err) | Self::SecurityOrPrivacy(err) | Self::Transient(err) => {
                err
            }
        }
    }

    pub(crate) fn is_security_or_privacy(&self) -> bool {
        matches!(self, Self::SecurityOrPrivacy(_))
    }
}

/// Metadata fingerprint of a regular file at read time, used to detect mid-read
/// mutation and confirm post-read stability before live-sync uploads a changed file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStabilityStamp {
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mtime: (i64, i64),
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(windows)]
    last_write_time: u64,
    #[cfg(windows)]
    creation_time: u64,
    #[cfg(not(any(unix, windows)))]
    modified: Option<std::time::SystemTime>,
}

impl FileStabilityStamp {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt as _;
        Self {
            len: meta.len(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            mtime: (meta.mtime(), meta.mtime_nsec()),
            #[cfg(unix)]
            ctime: (meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            last_write_time: meta.last_write_time(),
            #[cfg(windows)]
            creation_time: meta.creation_time(),
            #[cfg(not(any(unix, windows)))]
            modified: meta.modified().ok(),
        }
    }
}

/// Verified artifact produced by [`preflight_share`] before any provider sees bytes.
#[derive(Clone, Debug)]
pub struct PreflightArtifact {
    pub thread_id: Option<String>,
    pub target_kind: ShareTargetKind,
    pub target_ref: String,
    pub canonical_path: Option<PathBuf>,
    pub resolution_cwd: Option<String>,
    pub workspace_path: Option<PathBuf>,
    pub title: String,
    pub filename: String,
    pub content_type: String,
    /// What a link holds: a Markdown document without its local files, but for
    /// the names of `images`.
    pub bytes: Vec<u8>,
    /// Hash of the artifact as it is here, which tells whether it changed. An
    /// earlier version compares the same, so a rollback uploads nothing by itself.
    pub sha256: String,
    /// Hash of `bytes`, which name each of `images` by its content.
    upload_sha256: String,
    /// What the title and `bytes` say about this user's computers.
    local_paths: BTreeSet<String>,
    pub start_watermark: PrivacyWatermark,
    images: Vec<ShareImage>,
    image_slots: Vec<Range<usize>>,
    /// Every picture from this computer in the document, sent or not.
    pictures: Vec<Picture>,
    file_stamp: Option<FileStabilityStamp>,
}

impl ShareRecord {
    fn images_json(&self) -> Result<String> {
        let images = self.images.as_ref();
        images_json(images, &self.sent_sha256, self.revision, self.had_images)
    }

    /// `images_json` from the start of an upload until its answer: what the link shows
    /// is not known.
    fn images_json_in_flight(&self, sends_images: bool) -> Result<String> {
        let asked = sends_images.then(ImageChoices::default);
        let images = self.images.clone().or(asked);
        let had_images = self.had_images || sends_images;
        images_json(images.as_ref(), "", self.revision, had_images)
    }
}

impl PreflightArtifact {
    /// Whether a picture the link holds may be one that cannot be read now.
    fn may_miss_a_picture(&self, known: Option<&ImageChoices>) -> bool {
        let found = || {
            self.pictures
                .iter()
                .filter_map(|picture| picture.found.as_ref().ok())
        };
        let is_found = |sha256: &String| found().any(|found| found.sha256 == *sha256);
        self.pictures.iter().any(|picture| picture.found.is_err())
            && known.is_some_and(|known| !known.include.iter().all(is_found))
    }

    /// Whether the link holds this already. An edit that waits has its hash in the
    /// row and was not sent. Pictures can change, or change places, without the
    /// document; `upload_sha256` has them all.
    fn is_in(&self, row: &ShareRecord) -> bool {
        let is_sent = row.images.is_none() || self.upload_sha256 == row.sent_sha256;
        self.sha256 == row.sha256 && !row.edit_waits && is_sent
    }

    /// What names the artifact in its share's source key.
    fn identity(&self) -> String {
        match &self.canonical_path {
            Some(path) => path.to_string_lossy().into_owned(),
            None => self.target_ref.clone(),
        }
    }
}

struct ActiveWatcher {
    _watcher: crate::dir_watch::DirWatcher,
    thread_id: Option<String>,
    target_kind: ShareTargetKind,
    target_ref: String,
    stop: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

impl Drop for ActiveWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // `notify_one` stores a permit even if the watcher task is currently busy inside
        // `sync_live_share`, guaranteeing the task wakes and exits cleanly without leaking.
        self.wake.notify_one();
    }
}

/// RAII guard fencing new share uploads while local history deletion or full
/// reset is inspecting, recording, and revoking existing shares.
pub(crate) struct ClearingFenceGuard {
    core: Core,
}

impl Drop for ClearingFenceGuard {
    fn drop(&mut self) {
        self.core
            .state
            .shares
            .clearing_fence
            .fetch_sub(1, Ordering::AcqRel);
    }
}

/// Enters the in-memory history-deletion fence until the returned guard drops.
pub(crate) fn enter_clearing_fence(core: &Core) -> ClearingFenceGuard {
    core.state
        .shares
        .clearing_fence
        .fetch_add(1, Ordering::AcqRel);
    ClearingFenceGuard { core: core.clone() }
}

/// Whether new share uploads/updates are currently fenced due to a pending or
/// active local-history deletion/reset.
pub(crate) fn is_history_deletion_fenced(core: &Core) -> bool {
    core.state.shares.clearing_fence.load(Ordering::Acquire) > 0
        || crate::local_history::requested(&core.state.root)
}

struct RevokeWorkerState {
    dirty: bool,
    waiters: Vec<tokio::sync::oneshot::Sender<()>>,
    wake: Arc<Notify>,
}

struct LiveSyncRetryEntry {
    thread_id: Option<String>,
    target_kind: ShareTargetKind,
    target_ref: String,
    cancel: Arc<AtomicBool>,
    #[cfg(test)]
    scheduled_delay: Duration,
    #[cfg(test)]
    wake: Arc<Notify>,
}

#[cfg(test)]
type GateHook = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

#[cfg(test)]
async fn pass_gate_hook(slot: &SharesMutex<Option<GateHook>>) {
    let hook = slot.lock().take();
    if let Some((entered, release)) = hook {
        let _ = entered.send(());
        let _ = release.await;
    }
}

/// Per-`Core` runtime state for live-sync file watchers, per-`source_key` upload
/// serialization locks, and background revocation workers.
///
/// Lock discipline (enforced in debug builds by [`SharesMutex`] and [`crate::store_lock`]):
/// no `Shares` mutex may ever be acquired while holding `core.state.reader` or
/// `core.state.store`, and `reader`/`store` may never be acquired while holding
/// any `Shares` mutex.
pub struct Shares {
    watchers: SharesMutex<HashMap<String, ActiveWatcher>>,
    live_sync_retries: SharesMutex<HashMap<String, LiveSyncRetryEntry>>,
    /// Per-`share_id` sanitized short failure reason set when bounded live-sync
    /// retries are exhausted (`1 + LIVE_SYNC_RETRY_DELAYS.len()` attempts).
    /// Cleared on next local edit, manual `share_update`, live-sync toggle,
    /// provider recovery, or revocation.
    live_sync_paused: SharesMutex<HashMap<String, String>>,
    source_locks: SharesMutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    /// Per-share-ID active remote revoke worker state (`dirty` flag, completion
    /// waiters, and immediate wake `Notify`). When a new revoke request arrives
    /// while a worker is already running, `dirty` is set to `true` and `wake`
    /// interrupts any backoff sleep so the retry runs immediately.
    in_flight_revokes: SharesMutex<HashMap<String, RevokeWorkerState>>,
    parked_revokes: SharesMutex<HashSet<String>>,
    grace_monotonic_deadlines: SharesMutex<HashMap<String, (i64, tokio::time::Instant)>>,
    clearing_fence: AtomicUsize,
    debounce: SharesMutex<Duration>,
    providers_override: SharesMutex<Option<Vec<Arc<dyn ShareProvider>>>>,
    pub(crate) byo: crate::share_byo::ByoState,
    #[cfg(test)]
    protected_override: SharesMutex<Option<ProtectedDirs>>,
    #[cfg(test)]
    fail_file_watcher: AtomicBool,
    #[cfg(any(test, feature = "test-support"))]
    uncertain_upload_grace_ms: AtomicI64,
    #[cfg(any(test, feature = "test-support"))]
    revoke_worker_errors: SharesMutex<HashMap<String, usize>>,
    #[cfg(test)]
    live_sync_retry_timing: SharesMutex<Option<(Vec<Duration>, Duration)>>,
    #[cfg(test)]
    grace_fenced_live_sync_reschedules: AtomicUsize,
    #[cfg(test)]
    after_begin_publish_hook: SharesMutex<Option<GateHook>>,
    #[cfg(test)]
    before_park_revoke_hook: SharesMutex<Option<GateHook>>,
    #[cfg(test)]
    before_live_sync_preflight_hook: SharesMutex<Option<GateHook>>,
    #[cfg(test)]
    before_live_sync_stability_recheck_hook: SharesMutex<Option<GateHook>>,
    #[cfg(test)]
    before_list_revalidate_hook: SharesMutex<Option<GateHook>>,
}

impl Default for Shares {
    fn default() -> Self {
        Self {
            watchers: SharesMutex::default(),
            live_sync_retries: SharesMutex::default(),
            live_sync_paused: SharesMutex::default(),
            source_locks: SharesMutex::default(),
            in_flight_revokes: SharesMutex::default(),
            parked_revokes: SharesMutex::default(),
            grace_monotonic_deadlines: SharesMutex::default(),
            clearing_fence: AtomicUsize::new(0),
            debounce: SharesMutex::new(DEFAULT_LIVE_SYNC_DEBOUNCE),
            providers_override: SharesMutex::default(),
            byo: crate::share_byo::ByoState::default(),
            #[cfg(test)]
            protected_override: SharesMutex::default(),
            #[cfg(test)]
            fail_file_watcher: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-support"))]
            uncertain_upload_grace_ms: AtomicI64::new(-1),
            #[cfg(any(test, feature = "test-support"))]
            revoke_worker_errors: SharesMutex::default(),
            #[cfg(test)]
            live_sync_retry_timing: SharesMutex::default(),
            #[cfg(test)]
            grace_fenced_live_sync_reschedules: AtomicUsize::new(0),
            #[cfg(test)]
            after_begin_publish_hook: SharesMutex::default(),
            #[cfg(test)]
            before_park_revoke_hook: SharesMutex::default(),
            #[cfg(test)]
            before_live_sync_preflight_hook: SharesMutex::default(),
            #[cfg(test)]
            before_live_sync_stability_recheck_hook: SharesMutex::default(),
            #[cfg(test)]
            before_list_revalidate_hook: SharesMutex::default(),
        }
    }
}

impl Shares {
    fn cancel_live_sync_retry(&self, share_id: &str) {
        if let Some(entry) = self.live_sync_retries.lock().remove(share_id) {
            entry.cancel.store(true, Ordering::Release);
        }
    }

    fn clear_live_sync_paused(&self, share_id: &str) -> bool {
        self.live_sync_paused.lock().remove(share_id).is_some()
    }

    fn clear_provider_live_sync_paused(&self, share_id: &str) -> bool {
        let mut paused = self.live_sync_paused.lock();
        if paused
            .get(share_id)
            .is_some_and(|reason| reason != WATCHER_UNAVAILABLE_REASON)
        {
            paused.remove(share_id);
            return true;
        }
        false
    }

    pub fn stop_watcher(&self, share_id: &str) {
        let removed = self.watchers.lock().remove(share_id);
        drop(removed);
        self.cancel_live_sync_retry(share_id);
        self.live_sync_paused.lock().remove(share_id);
    }

    fn stop_watchers_matching(
        &self,
        match_watcher: impl Fn(&ActiveWatcher) -> bool,
        match_retry: impl Fn(&LiveSyncRetryEntry) -> bool,
    ) {
        let mut watchers = self.watchers.lock();
        let removed_ids: Vec<String> = watchers
            .iter()
            .filter(|(_, w)| match_watcher(w))
            .map(|(id, _)| id.clone())
            .collect();
        let mut removed_watchers = Vec::with_capacity(removed_ids.len());
        for id in &removed_ids {
            if let Some(watcher) = watchers.remove(id) {
                removed_watchers.push(watcher);
            }
        }
        drop(watchers);
        drop(removed_watchers);

        let mut retries = self.live_sync_retries.lock();
        let cancelled: Vec<String> = retries
            .iter()
            .filter(|(_, entry)| match_retry(entry))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &cancelled {
            if let Some(entry) = retries.remove(id) {
                entry.cancel.store(true, Ordering::Release);
            }
        }
        drop(retries);

        let mut paused = self.live_sync_paused.lock();
        for id in removed_ids.iter().chain(cancelled.iter()) {
            paused.remove(id);
        }
    }

    pub fn stop_watchers_for_thread(&self, thread_id: &str) {
        self.stop_watchers_matching(
            |w| w.thread_id.as_deref() == Some(thread_id),
            |entry| entry.thread_id.as_deref() == Some(thread_id),
        );
    }

    pub fn stop_watchers_for_target(&self, kind: ShareTargetKind, target_ref: &str) {
        self.stop_watchers_matching(
            |w| w.target_kind == kind && w.target_ref == target_ref,
            |entry| entry.target_kind == kind && entry.target_ref == target_ref,
        );
    }

    pub fn stop_all_watchers(&self) {
        let removed: Vec<ActiveWatcher> = self.watchers.lock().drain().map(|(_, w)| w).collect();
        drop(removed);
        for (_, entry) in self.live_sync_retries.lock().drain() {
            entry.cancel.store(true, Ordering::Release);
        }
        self.live_sync_paused.lock().clear();
    }

    pub(crate) fn source_lock(&self, source_key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.source_locks.lock();
        if let Some(existing) = locks.get(source_key).and_then(Weak::upgrade) {
            return existing;
        }
        locks.retain(|_, weak| weak.strong_count() > 0);
        let fresh = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(source_key.to_owned(), Arc::downgrade(&fresh));
        fresh
    }

    fn is_source_busy(&self, source_key: &str) -> bool {
        self.source_locks
            .lock()
            .get(source_key)
            .and_then(Weak::upgrade)
            .is_some()
    }

    fn active_source_locks(&self) -> Vec<Arc<tokio::sync::Mutex<()>>> {
        let mut locks = self.source_locks.lock();
        locks.retain(|_, weak| weak.strong_count() > 0);
        locks.values().filter_map(Weak::upgrade).collect()
    }

    pub(crate) fn is_watching(&self, share_id: &str) -> bool {
        self.watchers.lock().contains_key(share_id)
    }

    #[cfg(test)]
    pub(crate) fn is_revoke_parked(&self, share_id: &str) -> bool {
        self.parked_revokes.lock().contains(share_id)
    }

    #[cfg(test)]
    pub(crate) fn set_test_providers(&self, providers: Vec<Arc<dyn ShareProvider>>) {
        *self.providers_override.lock() = Some(providers);
        self.parked_revokes.lock().clear();
    }

    #[cfg(test)]
    pub(crate) fn set_protected_dirs_for_test(&self, protected: ProtectedDirs) {
        *self.protected_override.lock() = Some(protected);
    }

    #[cfg(test)]
    pub(crate) fn set_fail_file_watcher(&self, fail: bool) {
        self.fail_file_watcher.store(fail, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn set_debounce_for_test(&self, duration: Duration) {
        *self.debounce.lock() = duration;
    }

    fn uncertain_upload_grace_ms(&self) -> i64 {
        #[cfg(any(test, feature = "test-support"))]
        {
            match self.uncertain_upload_grace_ms.load(Ordering::Relaxed) {
                v if v >= 0 => v,
                _ => {
                    #[cfg(test)]
                    {
                        DEFAULT_TEST_GRACE_MS
                    }
                    #[cfg(not(test))]
                    {
                        PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS
                    }
                }
            }
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_uncertain_upload_grace_ms_for_test(&self, ms: Option<i64>) {
        self.uncertain_upload_grace_ms
            .store(ms.map_or(-1, |v| v.max(0)), Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn revoke_worker_errors_for_test(&self, share_id: &str) -> usize {
        self.revoke_worker_errors
            .lock()
            .get(share_id)
            .copied()
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn set_live_sync_retry_timing_for_test(
        &self,
        delays: Vec<Duration>,
        grace_reschedule_slack: Duration,
    ) {
        *self.live_sync_retry_timing.lock() = Some((delays, grace_reschedule_slack));
    }

    #[cfg(test)]
    pub(crate) fn grace_fenced_live_sync_reschedules_for_test(&self) -> usize {
        self.grace_fenced_live_sync_reschedules
            .load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn has_live_sync_retry_for_test(&self, share_id: &str) -> bool {
        self.live_sync_retries.lock().contains_key(share_id)
    }

    #[cfg(test)]
    pub(crate) fn live_sync_retry_delay_for_test(&self, share_id: &str) -> Option<Duration> {
        self.live_sync_retries
            .lock()
            .get(share_id)
            .map(|entry| entry.scheduled_delay)
    }

    #[cfg(test)]
    pub(crate) fn expire_grace_and_wake_live_sync_for_test(&self, share_id: &str) {
        let now = tokio::time::Instant::now();
        if let Some((_, deadline)) = self.grace_monotonic_deadlines.lock().get_mut(share_id) {
            *deadline = now;
        }
        let wake = self
            .live_sync_retries
            .lock()
            .get(share_id)
            .map(|entry| entry.wake.clone());
        if let Some(wake) = wake {
            wake.notify_one();
        }
    }

    #[cfg(test)]
    fn arm_gate_hook(
        slot: &SharesMutex<Option<GateHook>>,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (etx, erx) = tokio::sync::oneshot::channel();
        let (rtx, rrx) = tokio::sync::oneshot::channel();
        *slot.lock() = Some((etx, rrx));
        (erx, rtx)
    }

    #[cfg(test)]
    pub(crate) fn arm_after_begin_publish_hook(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        Self::arm_gate_hook(&self.after_begin_publish_hook)
    }

    #[cfg(test)]
    pub(crate) fn arm_before_park_revoke_hook(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        Self::arm_gate_hook(&self.before_park_revoke_hook)
    }

    #[cfg(test)]
    pub(crate) fn arm_before_list_revalidate_hook(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        Self::arm_gate_hook(&self.before_list_revalidate_hook)
    }

    #[cfg(test)]
    pub(crate) fn arm_before_live_sync_preflight_hook(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        Self::arm_gate_hook(&self.before_live_sync_preflight_hook)
    }

    #[cfg(test)]
    pub(crate) fn arm_before_live_sync_stability_recheck_hook(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        Self::arm_gate_hook(&self.before_live_sync_stability_recheck_hook)
    }

    /// Remaining monotonic grace duration while an earlier uncertain upload
    /// for `share_id` may still be completing remotely.
    pub fn uncertain_upload_grace_remaining(&self, share_id: &str) -> Option<Duration> {
        let now = tokio::time::Instant::now();
        self.grace_monotonic_deadlines
            .lock()
            .get(share_id)
            .and_then(|&(_, deadline)| {
                (deadline > now).then(|| deadline.saturating_duration_since(now))
            })
    }

    /// Durably writes a pre-allocated `remote_id` onto a `pending_publish` row
    /// before remote upload so crash recovery knows what to revoke. Returns
    /// `Ok(false)` if the row left `pending_publish`.
    pub(crate) fn record_pending_remote_id(
        core: &Core,
        share_id: &str,
        remote_id: &str,
    ) -> Result<bool> {
        let mut store = core.state.store.lock();
        let updated = store.with_durable_commit(|store| {
            Ok(store.conn.execute(
                "UPDATE artifact_shares
                 SET remote_id = ?2
                 WHERE id = ?1 AND state = 'pending_publish' AND remote_id IS NULL",
                params![share_id, remote_id],
            )?)
        })?;
        Ok(updated > 0)
    }

    /// Replaces a `pending:` crash-recovery marker on a `pending_revoke` row
    /// with concrete remote metadata so post-grace passes target it directly.
    pub(crate) fn record_discovered_remote_id(
        core: &Core,
        share_id: &str,
        remote_id: &str,
    ) -> Result<()> {
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.conn.execute(
                "UPDATE artifact_shares
                 SET remote_id = ?2
                 WHERE id = ?1 AND state = 'pending_revoke' AND remote_id LIKE 'pending:%'",
                params![share_id, remote_id],
            )?;
            Ok(())
        })
    }

    fn grace_deadline_for_generation(
        &self,
        share_id: &str,
        generation: i64,
        grace_ms: i64,
        extend: bool,
    ) -> Option<tokio::time::Instant> {
        let ms = u64::try_from(grace_ms).ok().filter(|&v| v > 0)?;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        let mut map = self.grace_monotonic_deadlines.lock();
        Some(
            map.entry(share_id.to_owned())
                .and_modify(|(g, d)| {
                    if generation > *g || (generation == *g && extend && deadline > *d) {
                        *g = generation;
                        *d = deadline;
                    }
                })
                .or_insert((generation, deadline))
                .1,
        )
    }

    fn debounce(&self) -> Duration {
        *self.debounce.lock()
    }

    pub(crate) fn protected_dirs(&self) -> ProtectedDirs {
        #[cfg(test)]
        if let Some(protected) = self.protected_override.lock().clone() {
            return protected;
        }
        ProtectedDirs::from_env_for_write()
    }
}

/// Monotonic millisecond Unix timestamp for durable revocation tombstones.
fn monotonic_now_ms() -> i64 {
    monotonic_now_ms_at_least(0)
}

fn monotonic_now_ms_at_least(floor_ms: i64) -> i64 {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp_millis().max(1).max(floor_ms);
    let mut prev = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(prev + 1);
        match LAST.compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => prev = actual,
        }
    }
}

/// Whether a thread's flag set blocks artifact sharing.
pub fn is_flags_blocked_for_sharing(flags: &BTreeSet<String>) -> bool {
    is_flags_blocked_for_sharing_for_host(None, flags)
}

pub(crate) fn is_flags_blocked_for_sharing_for_host(
    host: Option<&str>,
    flags: &BTreeSet<String>,
) -> bool {
    if flags.is_empty() {
        return false;
    }
    let restricted = || match host {
        Some(h) => crate::modules::allow_restricted_flags_for_host(h, flags).is_err(),
        None => crate::modules::allow_restricted_flags(flags).is_err(),
    };
    let unrecognized = || match host {
        Some(h) => crate::modules::require_recognized_flags_for_host(h, flags).is_err(),
        None => crate::modules::require_recognized_flags(flags).is_err(),
    };
    flags.contains("private")
        || crate::team_sharing::is_local_only_flags(flags)
        || restricted()
        || unrecognized()
}

/// Whether `thread` is deleted, isolated, private, or carries
/// restricted/unrecognized flags and therefore must never have artifacts shared
/// externally.
pub fn is_thread_blocked_for_sharing(thread: &Thread) -> bool {
    is_thread_blocked_for_sharing_on_host(&thread.host, thread)
}

pub(crate) fn is_thread_blocked_for_sharing_on_host(host: &str, thread: &Thread) -> bool {
    thread.deleted
        || crate::modules::is_thread_isolated_for_host(host, thread)
        || is_flags_blocked_for_sharing_for_host(Some(host), &thread.flags)
}

/// Returns whether any share provider is registered via extension modules
/// (used by static `crate::tools::specs()` gating).
pub fn has_providers() -> bool {
    !crate::modules::share_providers().is_empty()
}

/// Fast-path provider check (honors test overrides without BYO disk I/O).
pub(crate) fn has_providers_for(core: &Core) -> bool {
    if let Some(local) = core.state.shares.providers_override.lock().as_ref() {
        return !local.is_empty();
    }
    true
}

fn providers_with_byo_status(core: &Core) -> crate::share_byo::ByoLoad {
    if let Some(providers) = core.state.shares.providers_override.lock().clone() {
        return crate::share_byo::ByoLoad {
            providers,
            ..Default::default()
        };
    }
    let mut byo = crate::share_byo::load_providers_status(core);
    let mut out = crate::modules::share_providers();
    out.push(Arc::new(crate::share_github::GitHubGistShareProvider::new()));
    out.extend(byo.providers);
    byo.providers = out;
    byo
}

/// Returns all share providers available to `core` (extension modules first,
/// then the built-in GitHub Gist provider, then configured BYO HTTP providers).
pub fn providers(core: &Core) -> Vec<Arc<dyn ShareProvider>> {
    providers_with_byo_status(core).providers
}

fn find_provider(core: &Core, id: Option<&str>) -> Result<Arc<dyn ShareProvider>> {
    let available = providers(core);
    if let Some(wanted) = id.map(str::trim).filter(|s| !s.is_empty()) {
        available
            .into_iter()
            .find(|p| p.id() == wanted)
            .with_context(|| format!("Share provider {wanted:?} is not configured"))
    } else {
        available
            .into_iter()
            .next()
            .context("No share provider is configured")
    }
}

fn emit_changed(core: &Core, thread_id: Option<&str>, share_id: &str) {
    let _ = core.emit(
        EVENT,
        json!({
            "host": core.state.host,
            "threadId": thread_id,
            "shareId": share_id,
        }),
    );
}

fn compute_source_key(host: &str, kind: ShareTargetKind, target_identity: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"river-pilot-share-v1\0");
    hasher.update(host.as_bytes());
    hasher.update(b"\0");
    hasher.update(kind.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(target_identity.as_bytes());
    hex::encode(hasher.finalize())
}

fn normalize_emails(emails: Option<Vec<String>>) -> Result<Vec<String>> {
    let Some(raw) = emails else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in raw {
        let normalized = entry.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            continue;
        }
        ensure!(
            normalized.contains('@') && !normalized.chars().any(char::is_whitespace),
            "Invalid recipient email address: {entry:?}"
        );
        if seen.insert(normalized.clone()) {
            out.push(normalized);
        }
    }
    Ok(out)
}

fn sanitize_slug(title: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn detect_content_type(path: &Path, bytes: &[u8]) -> &'static str {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "md" | "markdown" => return "text/markdown; charset=utf-8",
            "html" | "htm" => return "text/html; charset=utf-8",
            "svg" => return "image/svg+xml",
            "png" => return "image/png",
            "jpg" | "jpeg" => return "image/jpeg",
            "gif" => return "image/gif",
            "webp" => return "image/webp",
            "json" => return "application/json; charset=utf-8",
            "csv" => return "text/csv; charset=utf-8",
            "pdf" => return "application/pdf",
            "txt" | "log" | "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "toml" | "yaml" | "yml"
            | "css" | "sql" | "sh" => return "text/plain; charset=utf-8",
            _ => {}
        }
    }
    if let Some(mime) = crate::files::image_type(bytes) {
        return mime;
    }
    if std::str::from_utf8(bytes).is_ok() {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

fn render_plan_markdown(plan: &Value) -> String {
    let title = plan["title"].as_str().unwrap_or("Plan").trim();
    let summary = plan["summary"].as_str().unwrap_or("").trim();
    let body = plan["text"].as_str().unwrap_or("").trim();
    let mut out = String::new();
    if !title.is_empty() {
        out.push_str("# ");
        out.push_str(title);
        out.push_str("\n\n");
    }
    if !summary.is_empty() {
        out.push_str(summary);
        out.push_str("\n\n");
    }
    if !body.is_empty() {
        out.push_str(body);
        out.push('\n');
    }
    if let Some(todos) = plan.get("todos").and_then(Value::as_array)
        && !todos.is_empty()
    {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str("## Tasks\n\n");
        for task in todos {
            let content = task["content"].as_str().unwrap_or("").trim();
            if content.is_empty() {
                continue;
            }
            let mark = match task["status"].as_str() {
                Some("completed") => "x",
                Some("in_progress") => "/",
                Some("cancelled") => "-",
                _ => " ",
            };
            out.push_str("- [");
            out.push_str(mark);
            out.push_str("] ");
            out.push_str(content);
            out.push('\n');
        }
    }
    out
}

struct SerializedArtifact {
    title: String,
    filename: String,
    content_type: &'static str,
    bytes: Vec<u8>,
    summary: String,
    extra_text: Option<String>,
}

fn serialize_artifact_payload(
    kind: ShareTargetKind,
    artifact: &Value,
    title_override: Option<&str>,
) -> Result<SerializedArtifact> {
    let artifact_title = artifact["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(match kind {
            ShareTargetKind::Brief => "Brief",
            ShareTargetKind::Plan => "Plan",
            ShareTargetKind::File => "Artifact",
        });
    let summary = artifact["summary"].as_str().unwrap_or("").to_owned();
    let title = title_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(artifact_title)
        .to_owned();

    match kind {
        ShareTargetKind::Brief => {
            if let Some(html) = artifact["html"].as_str().filter(|h| !h.is_empty()) {
                let filename = format!("{}.html", sanitize_slug(&title, "brief"));
                let extra_text = artifact["text"].as_str().map(str::to_owned);
                Ok(SerializedArtifact {
                    title,
                    filename,
                    content_type: "text/html; charset=utf-8",
                    bytes: html.as_bytes().to_vec(),
                    summary,
                    extra_text,
                })
            } else {
                let text = artifact["text"].as_str().unwrap_or("");
                let filename = format!("{}.md", sanitize_slug(&title, "brief"));
                Ok(SerializedArtifact {
                    title,
                    filename,
                    content_type: "text/markdown; charset=utf-8",
                    bytes: text.as_bytes().to_vec(),
                    summary,
                    extra_text: None,
                })
            }
        }
        ShareTargetKind::Plan => {
            let rendered = render_plan_markdown(artifact);
            let filename = format!("{}.md", sanitize_slug(&title, "plan"));
            Ok(SerializedArtifact {
                title,
                filename,
                content_type: "text/markdown; charset=utf-8",
                bytes: rendered.into_bytes(),
                summary,
                extra_text: None,
            })
        }
        ShareTargetKind::File => bail!("Expected brief or plan artifact"),
    }
}

// ---------------------------------------------------------------------------
// Privacy scanning, encoding normalization, and non-text fail-closed gating
// ---------------------------------------------------------------------------

struct WithheldSnapshot {
    ids: HashSet<String>,
    ids_lower: Vec<String>,
    titles_lower: Vec<String>,
    pr_keys: HashSet<String>,
}

impl WithheldSnapshot {
    fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.pr_keys.is_empty()
    }
}

/// Collects every thread ID on this store that is isolated, private, carries
/// restricted/unrecognized flags, or (for peer callers) is withheld from that
/// peer by `CallPolicy`, together with their `>= 4`-char titles and PR URL keys.
fn collect_withheld_for_sharing(
    reader: &Store,
    host: &str,
    start_flag_seq: u64,
    peer_policy: Option<(&Actor, &CallPolicy)>,
) -> Result<WithheldSnapshot> {
    let mut withheld_ids = HashSet::new();
    for (tid, _host, flags) in reader.flagged_threads()? {
        let thread = reader.find_thread(&tid)?;
        let blocked = thread
            .as_ref()
            .is_some_and(|t| is_thread_blocked_for_sharing_on_host(host, t))
            || is_flags_blocked_for_sharing_for_host(Some(host), &flags);
        if blocked {
            withheld_ids.insert(tid);
        }
    }
    if let Some((peer_actor, policy)) = peer_policy {
        let (peer_ids, _) = crate::session::peer_withheld_threads(reader, peer_actor, policy)?;
        withheld_ids.extend(peer_ids);
    }
    withheld_ids.extend(crate::store::threads_flagged_since(
        host,
        start_flag_seq,
        |flags| !flags.is_empty(),
    ));
    if withheld_ids.is_empty() {
        return Ok(WithheldSnapshot {
            ids: withheld_ids,
            ids_lower: Vec::new(),
            titles_lower: Vec::new(),
            pr_keys: HashSet::new(),
        });
    }
    let ids_json = serde_json::to_string(&withheld_ids)?;
    let mut titles_lower = HashSet::new();
    let mut stmt = reader.conn.prepare(
        "SELECT json_extract(body,'$.title') FROM threads
         WHERE id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut rows = stmt.query([&ids_json])?;
    while let Some(row) = rows.next()? {
        if let rusqlite::types::Value::Text(title) = row.get::<_, rusqlite::types::Value>(0)?
            && title.trim().chars().count() >= 4
        {
            titles_lower.insert(title.trim().to_ascii_lowercase());
        }
    }
    let pr_keys = reader.withheld_pr_url_keys(&withheld_ids)?;
    let ids_lower: Vec<String> = withheld_ids
        .iter()
        .map(|id| id.to_ascii_lowercase())
        .collect();
    Ok(WithheldSnapshot {
        ids: withheld_ids,
        ids_lower,
        titles_lower: titles_lower.into_iter().collect(),
        pr_keys,
    })
}

fn privacy_watermark_moved_since(
    core: &Core,
    reader: &Store,
    start: PrivacyWatermark,
) -> Result<bool> {
    if crate::store::privacy_epoch_moved_since(
        &core.state.host,
        start.deletion_seq,
        reader,
        |flags| !flags.is_empty(),
    )? {
        return Ok(true);
    }
    let newly_flagged =
        crate::store::threads_flagged_since(&core.state.host, start.flag_enable_seq, |flags| {
            !flags.is_empty()
        });
    Ok(!newly_flagged.is_empty())
}

fn is_ignorable_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{00ad}'
    )
}

fn parse_ascii_html_entity(s: &str) -> Option<(char, usize)> {
    if let Some(rest) = s.strip_prefix("&#") {
        let (radix, digits_str, prefix_len) =
            if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
                (16u32, hex, 3usize)
            } else {
                (10u32, rest, 2usize)
            };
        let digit_len = digits_str
            .bytes()
            .take_while(|b| (*b as char).is_digit(radix))
            .count();
        if digit_len == 0 {
            return None;
        }
        let trimmed = digits_str[..digit_len].trim_start_matches('0');
        if trimmed.is_empty() || trimmed.len() > 6 {
            return None;
        }
        let val = u32::from_str_radix(trimmed, radix).ok()?;
        if !(0x20..=0x7e).contains(&val) {
            return None;
        }
        let after = prefix_len + digit_len;
        let consumed = if s.as_bytes().get(after) == Some(&b';') {
            after + 1
        } else {
            after
        };
        return Some((val as u8 as char, consumed));
    }
    let bytes = s.as_bytes();
    for (entity, ch) in [
        (b"&amp;" as &[u8], '&'),
        (b"&lt;", '<'),
        (b"&gt;", '>'),
        (b"&quot;", '"'),
        (b"&apos;", '\''),
        (b"&nbsp;", ' '),
        (b"&dash;", '-'),
        (b"&hyphen;", '-'),
    ] {
        if bytes.len() >= entity.len() && bytes[..entity.len()].eq_ignore_ascii_case(entity) {
            return Some((ch, entity.len()));
        }
    }
    None
}

fn decode_obfuscation_once(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if text[i..].starts_with("<!--")
            && let Some(end_rel) = text[i + 4..].find("-->")
        {
            i += 4 + end_rel + 3;
            continue;
        }
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            let val = ((hi << 4) | lo) as u8;
            if val.is_ascii() && !val.is_ascii_control() {
                out.push(val as char);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'&'
            && let Some((ch, consumed)) = parse_ascii_html_entity(&text[i..])
        {
            out.push(ch);
            i += consumed;
            continue;
        }
        if bytes[i] == b'\\'
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii()
            && !bytes[i + 1].is_ascii_control()
        {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        if !is_ignorable_format_char(ch) {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out
}

fn text_matches_withheld_once(text: &str, withheld: &WithheldSnapshot) -> bool {
    if text.is_empty() {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    if withheld
        .ids_lower
        .iter()
        .any(|tid| lower.contains(tid.as_str()))
    {
        return true;
    }
    if withheld
        .titles_lower
        .iter()
        .any(|title| crate::session::contains_whole_word_min4(&lower, title))
    {
        return true;
    }
    if !withheld.pr_keys.is_empty() {
        for parsed_url in crate::pr_mentions::extract_pr_urls_for_privacy_scan(text) {
            if crate::pr_mentions::pr_url_is_withheld_in_keys(&parsed_url, &withheld.pr_keys) {
                return true;
            }
        }
        if withheld
            .pr_keys
            .iter()
            .any(|key| crate::pr_mentions::canonical_pr_url(key).is_none() && lower.contains(key))
        {
            return true;
        }
    }
    false
}

fn text_references_withheld(text: &str, withheld: &WithheldSnapshot) -> bool {
    if text.is_empty() || withheld.is_empty() {
        return false;
    }
    if text_matches_withheld_once(text, withheld) {
        return true;
    }
    if text.contains('&')
        || text.contains('%')
        || text.contains('\\')
        || text.contains("<!--")
        || text.chars().any(is_ignorable_format_char)
    {
        let pass1 = decode_obfuscation_once(text);
        if text_matches_withheld_once(&pass1, withheld) {
            return true;
        }
        if pass1.contains('&') || pass1.contains('%') || pass1.contains('\\') {
            let pass2 = decode_obfuscation_once(&pass1);
            if pass2 != pass1 && text_matches_withheld_once(&pass2, withheld) {
                return true;
            }
        }
    }
    false
}

fn decode_utf16_pairs(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_valid_utf16_plain_text(rest: &[u8], little_endian: bool) -> Option<String> {
    if !rest.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = rest
        .chunks_exact(2)
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    let text = String::from_utf16(&units).ok()?;
    if text.chars().any(|ch| {
        let code = ch as u32;
        code == 0 || (code < 0x20 && !matches!(ch, '\t' | '\n' | '\r' | '\x0c'))
    }) {
        return None;
    }
    Some(text)
}

/// Returns `true` when `bytes` or `path` indicates a binary, archive,
/// compressed, PDF/Office document, or raster image format that is refused in
/// v1 (text-only sharing: plain text, Markdown, HTML, SVG, JSON, CSV, source
/// code, briefs, and plans).
pub(crate) fn is_unsupported_binary_or_image(bytes: &[u8], path: Option<&Path>) -> bool {
    if let Some(ext) = path.and_then(|p| p.extension()).and_then(|e| e.to_str())
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            // Raster images (SVG stays allowed as verified UTF-8/UTF-16 text)
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "bmp"
                | "ico"
                | "avif"
                | "tiff"
                | "tif"
                | "heic"
                | "heif"
                | "psd"
                // Archives, compressed containers, PDF & Office binaries
                | "pdf"
                | "zip"
                | "docx"
                | "xlsx"
                | "pptx"
                | "doc"
                | "xls"
                | "ppt"
                | "odt"
                | "ods"
                | "odp"
                | "epub"
                | "gz"
                | "gzip"
                | "tgz"
                | "zst"
                | "zstd"
                | "bz2"
                | "xz"
                | "7z"
                | "rar"
                | "lz4"
                | "lzma"
                | "tar"
                // Other binary formats
                | "wasm"
                | "exe"
                | "dll"
                | "so"
                | "dylib"
                | "bin"
                | "dmg"
                | "iso"
                | "sqlite"
                | "db"
                | "parquet"
                | "arrow"
                | "mp3"
                | "mp4"
                | "mov"
                | "wav"
                | "avi"
                | "mkv"
                | "woff"
                | "woff2"
                | "ttf"
                | "otf"
        )
    {
        return true;
    }

    // PDF 1.7 permits `%PDF-` anywhere within the first 1024 bytes (including printable-ASCII PDFs).
    let head = &bytes[..bytes.len().min(1024)];
    if head.windows(5).any(|w| w == b"%PDF-") {
        return true;
    }

    // Raster image magic bytes (PNG, JPEG, GIF, WebP, ICO, AVIF). SVG stays allowed as text.
    if crate::files::image_type(bytes).is_some_and(|mime| mime != "image/svg+xml") {
        return true;
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00])
        || (bytes.len() >= 12 && (&bytes[4..12] == b"ftypavif" || &bytes[4..12] == b"ftypavis"))
    {
        return true;
    }

    // Archive & compression magic bytes (ZIP, gzip, bzip2, xz, zstd, 7z, RAR, lz4, tar).
    if bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
        || bytes.starts_with(&[0x1f, 0x8b])
        || bytes.starts_with(b"BZh")
        || bytes.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00])
        || bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
        || bytes.starts_with(&[b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c])
        || bytes.starts_with(b"Rar!\x1a\x07")
        || bytes.starts_with(&[0x04, 0x22, 0x4d, 0x18])
        || (bytes.len() >= 262 && &bytes[257..262] == b"ustar")
    {
        return true;
    }

    false
}

/// Rewrites ONLY an `encoding="..."` / `encoding='...'` attribute inside a
/// leading `<?xml ...?>` declaration (matched case-insensitively on `encoding`,
/// preserving quote style) to `UTF-8`, leaving every byte outside that leading
/// declaration untouched. Used after BOM UTF-16 -> UTF-8 transcoding so XML/SVG
/// payloads stay self-consistent with `charset=utf-8`.
fn rewrite_leading_xml_encoding_to_utf8(text: String) -> String {
    let bytes = text.as_bytes();
    let mut start = 0usize;
    while start < bytes.len() && matches!(bytes[start], b' ' | b'\t' | b'\r' | b'\n') {
        start += 1;
    }
    if !bytes[start..].starts_with(b"<?xml") {
        return text;
    }
    let after_xml = start + 5;
    if after_xml >= bytes.len() || !matches!(bytes[after_xml], b' ' | b'\t' | b'\r' | b'\n') {
        return text;
    }
    let Some(close_rel) = bytes[after_xml..].windows(2).position(|w| w == b"?>") else {
        return text;
    };
    let attrs_end = after_xml + close_rel;

    // Walk XML declaration pseudo-attributes: `name = "value"` or `name = 'value'`.
    let mut i = after_xml;
    while i < attrs_end {
        while i < attrs_end && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        if i >= attrs_end {
            break;
        }
        let name_start = i;
        while i < attrs_end
            && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b'=' | b'"' | b'\'')
        {
            i += 1;
        }
        let name = &bytes[name_start..i];
        while i < attrs_end && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        if i >= attrs_end || bytes[i] != b'=' {
            return text;
        }
        i += 1;
        while i < attrs_end && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        if i >= attrs_end || (bytes[i] != b'"' && bytes[i] != b'\'') {
            return text;
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < attrs_end && bytes[i] != quote {
            i += 1;
        }
        if i >= attrs_end {
            return text;
        }
        let val_end = i;
        i += 1;
        if name.eq_ignore_ascii_case(b"encoding") {
            let mut out = String::with_capacity(text.len() + 5);
            out.push_str(&text[..val_start]);
            out.push_str("UTF-8");
            out.push_str(&text[val_end..]);
            return out;
        }
    }
    text
}

/// Validates scannable plain-text file bytes and normalizes BOM-encoded
/// UTF-16LE / UTF-16BE files to valid UTF-8 so uploaded bytes always match
/// the declared `charset=utf-8` content type and SHA-256 hashes match across
/// publish, update, live-sync, and `local_changed` checks:
/// - Valid UTF-8 containing no NUL or binary control bytes (`< 0x20` other than
///   `\t`, `\n`, `\r`, `\x0c`), OR
/// - Valid UTF-16LE / UTF-16BE with a BOM containing no binary control chars
///   (transcoded to UTF-8 without BOM, rewriting any leading `<?xml ...?>`
///   `encoding` attribute to `UTF-8`).
fn normalize_plain_text_to_utf8(bytes: Vec<u8>) -> Option<Vec<u8>> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_valid_utf16_plain_text(rest, true)
            .map(rewrite_leading_xml_encoding_to_utf8)
            .map(String::into_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_valid_utf16_plain_text(rest, false)
            .map(rewrite_leading_xml_encoding_to_utf8)
            .map(String::into_bytes);
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    if text
        .bytes()
        .any(|b| b == 0 || (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | b'\x0c')))
    {
        return None;
    }
    Some(bytes)
}

/// Scans arbitrary artifact bytes for `#30936` withheld thread IDs, titles, and PR URLs.
fn bytes_reference_withheld(bytes: &[u8], withheld: &WithheldSnapshot) -> bool {
    if bytes.is_empty() || withheld.is_empty() {
        return false;
    }
    let lossy = String::from_utf8_lossy(bytes);
    if text_references_withheld(&lossy, withheld) {
        return true;
    }

    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let decoded = decode_utf16_pairs(rest, true);
        if text_references_withheld(&decoded, withheld) {
            return true;
        }
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let decoded = decode_utf16_pairs(rest, false);
        if text_references_withheld(&decoded, withheld) {
            return true;
        }
    }

    if bytes.len() >= 8 && memchr::memchr(0, bytes).is_some() {
        for slice in [bytes, &bytes[1..]] {
            let le = decode_utf16_pairs(slice, true);
            if text_references_withheld(&le, withheld) {
                return true;
            }
            let be = decode_utf16_pairs(slice, false);
            if text_references_withheld(&be, withheld) {
                return true;
            }
        }
    }

    false
}

// ---------------------------------------------------------------------------
// File verification & single preflight choke point
// ---------------------------------------------------------------------------

fn is_reparse_or_symlink(metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn path_traverses_symlink(base: &Path, joined: &Path) -> bool {
    if fs_err::symlink_metadata(joined).is_ok_and(|m| is_reparse_or_symlink(&m)) {
        return true;
    }
    if let Ok(rel) = joined.strip_prefix(base) {
        let mut cursor = base.to_path_buf();
        for component in rel.components() {
            cursor.push(component);
            if fs_err::symlink_metadata(&cursor).is_ok_and(|m| is_reparse_or_symlink(&m)) {
                return true;
            }
        }
    }
    false
}

fn is_missing_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    if msg.contains(crate::files::DOCUMENT_MISSING) {
        return true;
    }
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
}

fn is_transient_io_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::Interrupted
                    | std::io::ErrorKind::WouldBlock
                    | std::io::ErrorKind::TimedOut
            )
        })
    })
}

/// Resolved kernel identity of an already-opened OS file handle.
enum OpenedHandlePath {
    Resolved(PathBuf),
    DeletedAfterOpen,
}

/// Resolves the canonical filesystem path of an already-opened OS file handle
/// directly from the kernel so post-open TOCTOU/reparse/symlink verification
/// never trusts the original path string alone.
fn opened_handle_real_path(file: &std::fs::File) -> Result<OpenedHandlePath> {
    #[cfg(windows)]
    {
        match crate::files::final_path_by_handle(file) {
            Ok(path) => Ok(OpenedHandlePath::Resolved(
                river_pilot_installer::ipc::strip_windows_verbatim(path),
            )),
            Err(err) if is_missing_error(&err) => Ok(OpenedHandlePath::DeletedAfterOpen),
            Err(err) => Err(err),
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CStr, OsStr};
        use std::os::unix::{ffi::OsStrExt as _, io::AsRawFd as _};
        let mut buf = [0u8; libc::PATH_MAX as usize];
        // SAFETY: `buf` is a writable `PATH_MAX`-byte buffer as required by macOS `F_GETPATH`.
        let rc = unsafe {
            libc::fcntl(
                file.as_raw_fd(),
                libc::F_GETPATH,
                buf.as_mut_ptr().cast::<libc::c_char>(),
            )
        };
        if rc == -1 {
            let io_err = std::io::Error::last_os_error();
            if io_err.kind() == std::io::ErrorKind::NotFound {
                return Ok(OpenedHandlePath::DeletedAfterOpen);
            }
            return Err(io_err).context("Resolving opened file path via F_GETPATH");
        }
        let cstr = CStr::from_bytes_until_nul(&buf)
            .context("macOS F_GETPATH returned unterminated path")?;
        Ok(OpenedHandlePath::Resolved(PathBuf::from(
            OsStr::from_bytes(cstr.to_bytes()),
        )))
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd as _;
        match std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) {
            Ok(path) => {
                if path.as_os_str().to_string_lossy().ends_with(" (deleted)") {
                    return Ok(OpenedHandlePath::DeletedAfterOpen);
                }
                Ok(OpenedHandlePath::Resolved(path))
            }
            Err(io_err) if io_err.kind() == std::io::ErrorKind::NotFound => {
                Ok(OpenedHandlePath::DeletedAfterOpen)
            }
            Err(io_err) => Err(io_err).context("Resolving opened file path via /proc/self/fd"),
        }
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        bail!("Unsupported platform for opened file handle path verification ({file:?})")
    }
}

/// Whether the open `file` is the one at `path`, and not one a link swapped in
/// after `path` was checked.
pub(crate) fn is_opened_at(file: &std::fs::File, path: &Path) -> bool {
    matches!(opened_handle_real_path(file), Ok(OpenedHandlePath::Resolved(real)) if real == path)
}

/// Defense-in-depth post-open handle verification: resolves the real path of the
/// opened OS file descriptor/handle and re-checks security boundaries FIRST
/// (workspace confinement, `ProtectedDirs`, and River Pilot's data directory —
/// always `SecurityOrPrivacy`), then checks exact canonical identity LAST
/// (`Transient` on live-sync/update when an atomic save unlinked or renamed the
/// clean in-workspace file, such as Emacs `file~`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_opened_handle_confinement(
    file: &std::fs::File,
    canonical: &Path,
    canonical_cwd: &Path,
    canonical_ws_root: &Path,
    confine_to_workspace: bool,
    is_live_or_update: bool,
    protected: &ProtectedDirs,
    core_root: Option<&Path>,
) -> std::result::Result<(), PreflightError> {
    let handle_path =
        match opened_handle_real_path(file).map_err(PreflightError::SecurityOrPrivacy)? {
            OpenedHandlePath::DeletedAfterOpen => {
                let err = anyhow!("Opened file was deleted or replaced during read");
                return Err(if is_live_or_update {
                    PreflightError::Transient(err)
                } else {
                    PreflightError::SecurityOrPrivacy(err)
                });
            }
            OpenedHandlePath::Resolved(path) => path,
        };

    // Security boundaries FIRST: violations ALWAYS return `SecurityOrPrivacy`.
    if confine_to_workspace && !handle_path.starts_with(canonical_ws_root) {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Refusing to share file whose opened handle resolved outside the workspace"
        )));
    }
    let handle_str = handle_path.to_string_lossy();
    if protected.is_sensitive_path(&handle_path)
        || river_pilot_harness::policy::classify_write_path(
            canonical_cwd,
            None,
            &handle_str,
            Class::Edit,
            protected,
        ) == Class::RestrictedEdit
    {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Refusing to share file whose opened handle resolved inside a protected directory"
        )));
    }
    if let Some(root) = core_root
        && handle_path.starts_with(root)
    {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Refusing to share file whose opened handle resolved inside River Pilot's data directory"
        )));
    }

    // Exact canonical identity LAST (now that `handle_path` is proven inside clean boundaries):
    // during live-sync/update, an in-workspace rename (e.g. Emacs `file~`) is transient churn.
    if handle_path != canonical {
        let err = anyhow!("Opened file handle resolved outside expected canonical path");
        return Err(if is_live_or_update {
            PreflightError::Transient(err)
        } else {
            PreflightError::SecurityOrPrivacy(err)
        });
    }
    Ok(())
}

struct VerifiedFile {
    canonical: PathBuf,
    ws_root: PathBuf,
    filename: String,
    content_type: &'static str,
    bytes: Vec<u8>,
    stamp: FileStabilityStamp,
}

fn read_verified_file(
    core: &Core,
    target_ref: &str,
    effective_cwd: &str,
    must_confine_to_workspace: bool,
    expected_canonical_path: Option<&Path>,
    protected: &ProtectedDirs,
) -> std::result::Result<VerifiedFile, PreflightError> {
    crate::legacy::reject_remote_cwd(effective_cwd).map_err(PreflightError::SecurityOrPrivacy)?;
    let cwd_path = Path::new(effective_cwd);
    let expanded_target = crate::machine::expand_home(target_ref);

    // 1. Policy check on raw/expanded target BEFORE resolving so `..` traversals through
    //    protected directories or `.git/` are refused immediately.
    if river_pilot_harness::policy::classify_write_path(
        cwd_path,
        None,
        &expanded_target,
        Class::Edit,
        protected,
    ) == Class::RestrictedEdit
    {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Refusing to share file inside a protected or restricted directory"
        )));
    }

    let joined = crate::files::join_workspace_path(target_ref, effective_cwd);
    let canonical_cwd = std::fs::canonicalize(cwd_path)
        .map(river_pilot_installer::ipc::strip_windows_verbatim)
        .with_context(|| format!("Resolving workspace directory {}", cwd_path.display()))
        .map_err(|err| {
            if expected_canonical_path.is_some() && is_missing_error(&err) {
                PreflightError::Transient(err)
            } else {
                PreflightError::SecurityOrPrivacy(err)
            }
        })?;
    let canonical_ws_root = river_pilot_harness::policy::workspace_root(cwd_path)
        .map(river_pilot_installer::ipc::strip_windows_verbatim)
        .unwrap_or_else(|_| canonical_cwd.clone());

    let expanded_path = Path::new(&expanded_target);
    let target_is_relative = !expanded_path.is_absolute();
    let lexically_in_cwd = joined.starts_with(cwd_path)
        || joined.starts_with(&canonical_cwd)
        || joined.starts_with(&canonical_ws_root);

    // 2. Consistently refuse symbolic link components at both publish and live-sync time
    //    so a share accepted at publish never self-revokes on live-sync and symlink swaps are
    //    blocked up front (`O_NOFOLLOW` threat model).
    let traverses_symlink = path_traverses_symlink(cwd_path, &joined)
        || path_traverses_symlink(&canonical_cwd, &joined)
        || path_traverses_symlink(&canonical_ws_root, &joined);
    if traverses_symlink {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Refusing to share file through a symbolic link"
        )));
    }

    let canonical = match crate::files::canonicalize_path(target_ref, effective_cwd) {
        Ok(path) => path,
        Err(err) => {
            if expected_canonical_path.is_some() && is_missing_error(&err) {
                return Err(PreflightError::Transient(err));
            }
            return Err(PreflightError::SecurityOrPrivacy(err));
        }
    };

    // 3. Enforce canonical workspace confinement before opening/reading.
    if (must_confine_to_workspace || target_is_relative || lexically_in_cwd)
        && !canonical.starts_with(&canonical_ws_root)
    {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Refusing to share file outside the workspace"
        )));
    }

    // 4. On live-sync / update re-preflight, verify the canonical path did not move.
    if let Some(expected) = expected_canonical_path
        && canonical != expected
    {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Shared file moved or its canonical path changed"
        )));
    }

    // 5. Policy check on the canonical path itself + live daemon data root check.
    let canonical_str = canonical
        .to_str()
        .context("Shared file path is not valid UTF-8")
        .map_err(PreflightError::SecurityOrPrivacy)?;
    if river_pilot_harness::policy::classify_write_path(
        cwd_path,
        None,
        canonical_str,
        Class::Edit,
        protected,
    ) == Class::RestrictedEdit
        || protected.is_sensitive_path(&canonical)
    {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Refusing to share file inside a protected or restricted directory"
        )));
    }
    let core_root = Some(river_pilot_installer::ipc::strip_windows_verbatim(
        std::fs::canonicalize(&core.state.root).unwrap_or_else(|_| core.state.root.clone()),
    ));
    if let Some(ref root) = core_root
        && canonical.starts_with(root)
    {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Refusing to share file inside River Pilot's data directory"
        )));
    }

    // 6. Open with anchored O_NOFOLLOW from `/` so no ancestor or leaf symlink swap can sneak through,
    //    then verify the opened OS handle's real path directly before reading a single byte.
    let (file, metadata) =
        crate::files::open_canonical_file(&canonical, "Artifact").map_err(|err| {
            if expected_canonical_path.is_some()
                && (is_missing_error(&err) || is_transient_io_error(&err))
            {
                PreflightError::Transient(err)
            } else {
                PreflightError::SecurityOrPrivacy(err)
            }
        })?;
    let stamp_before = FileStabilityStamp::from_metadata(&metadata);
    let confine_to_workspace = must_confine_to_workspace || target_is_relative || lexically_in_cwd;
    verify_opened_handle_confinement(
        &file,
        &canonical,
        &canonical_cwd,
        &canonical_ws_root,
        confine_to_workspace,
        expected_canonical_path.is_some(),
        protected,
        core_root.as_deref(),
    )?;
    if metadata.len() > MAX_SHARE_BYTES as u64 {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Artifact exceeds the {MAX_SHARE_BYTES} byte sharing limit"
        )));
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(1024 * 1024));
    (&file)
        .take(MAX_SHARE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Reading shared file {}", canonical.display()))
        .map_err(|err| {
            if is_transient_io_error(&err) {
                PreflightError::Transient(err)
            } else {
                PreflightError::SecurityOrPrivacy(err)
            }
        })?;
    if bytes.len() > MAX_SHARE_BYTES {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Artifact exceeds the {MAX_SHARE_BYTES} byte sharing limit"
        )));
    }
    let after = file
        .metadata()
        .with_context(|| format!("Inspecting shared file {} after read", canonical.display()))
        .map_err(|err| {
            if expected_canonical_path.is_some() || is_transient_io_error(&err) {
                PreflightError::Transient(err)
            } else {
                PreflightError::SecurityOrPrivacy(err)
            }
        })?;
    let stamp_after = FileStabilityStamp::from_metadata(&after);
    if stamp_after != stamp_before || bytes.len() as u64 != after.len() {
        return Err(PreflightError::Transient(anyhow!(
            "Shared file {} changed while reading; retry",
            canonical.display()
        )));
    }

    let filename = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("artifact")
        .to_owned();
    let content_type = detect_content_type(&canonical, &bytes);
    Ok(VerifiedFile {
        canonical,
        ws_root: canonical_ws_root,
        filename,
        content_type,
        bytes,
        stamp: stamp_before,
    })
}

/// Central preflight gate run before EVERY publish and EVERY live-sync update across EVERY provider.
///
/// Enforces ALL privacy, `#30936` withheld-content (lossy UTF-8 + UTF-16 + entity-decoded +
/// fail-closed non-text/binary/container gating), `ProtectedDirs`, `O_NOFOLLOW`,
/// `allow_thread_read`, and workspace-confinement invariants from one single choke point.
pub async fn preflight_share(
    core: &Core,
    thread_id: Option<&str>,
    target_kind: ShareTargetKind,
    target_ref: &str,
    cwd: Option<&str>,
    title_override: Option<&str>,
    expected_canonical_path: Option<&Path>,
) -> Result<PreflightArtifact> {
    preflight_share_classified(
        core,
        ShareCaller::LocalUser,
        thread_id,
        target_kind,
        target_ref,
        cwd,
        title_override,
        expected_canonical_path,
        image_rules(None, None),
    )
    .await
    .map_err(PreflightError::into_anyhow)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn preflight_share_classified(
    core: &Core,
    caller: ShareCaller<'_>,
    thread_id: Option<&str>,
    target_kind: ShareTargetKind,
    target_ref: &str,
    cwd: Option<&str>,
    title_override: Option<&str>,
    expected_canonical_path: Option<&Path>,
    image_rules: ImageRules,
) -> std::result::Result<PreflightArtifact, PreflightError> {
    let target_ref = target_ref.trim().to_owned();
    if target_ref.is_empty() {
        return Err(PreflightError::SecurityOrPrivacy(anyhow!(
            "Artifact targetRef is required"
        )));
    }
    let thread_id_owned = thread_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let cwd_owned = cwd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let title_override_owned = title_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let expected_canonical_owned = expected_canonical_path.map(Path::to_path_buf);

    let (thread_id_owned, cwd_owned, must_confine_to_workspace, agent_caller_tid, peer_ctx) =
        match caller {
            ShareCaller::Agent { caller_thread_id } => {
                if let Some(ref requested) = thread_id_owned
                    && requested != caller_thread_id
                {
                    return Err(PreflightError::CallerUnauthorized(anyhow!(
                        "Agents may only share artifacts from the current thread"
                    )));
                }
                // Pin strictly to `caller_thread_id` and its own workspace root (never trust
                // caller-supplied `cwd` or foreign `threadId` from an agent).
                (
                    Some(caller_thread_id.to_owned()),
                    None,
                    true,
                    Some(caller_thread_id.to_owned()),
                    None,
                )
            }
            ShareCaller::Peer { actor, policy } => {
                if thread_id_owned.is_none() {
                    return Err(PreflightError::CallerUnauthorized(anyhow!(
                        "A thread is required for peer artifact sharing"
                    )));
                }
                // Reuse the `Agent` confinement path: ignore caller-supplied `cwd` (use the
                // thread's own workspace root) and enforce `must_confine_to_workspace = true`.
                (
                    thread_id_owned,
                    None,
                    true,
                    None,
                    Some((actor.clone(), policy.clone())),
                )
            }
            ShareCaller::LocalUser => (thread_id_owned, cwd_owned, false, None, None),
        };

    let core = core.clone();
    tokio::task::spawn_blocking(move || {
        preflight_share_blocking(
            &core,
            thread_id_owned.as_deref(),
            target_kind,
            &target_ref,
            cwd_owned.as_deref(),
            title_override_owned.as_deref(),
            expected_canonical_owned.as_deref(),
            must_confine_to_workspace,
            agent_caller_tid.as_deref(),
            peer_ctx.as_ref().map(|(a, p)| (a, p)),
            &image_rules,
        )
    })
    .await
    .map_err(|err| PreflightError::Transient(anyhow!("Joining share preflight task: {err}")))?
}

#[allow(clippy::too_many_arguments)]
fn preflight_share_blocking(
    core: &Core,
    thread_id: Option<&str>,
    target_kind: ShareTargetKind,
    target_ref: &str,
    cwd: Option<&str>,
    title_override: Option<&str>,
    expected_canonical_path: Option<&Path>,
    must_confine_to_workspace: bool,
    agent_caller_tid: Option<&str>,
    peer_policy: Option<(&Actor, &CallPolicy)>,
    image_rules: &ImageRules,
) -> std::result::Result<PreflightArtifact, PreflightError> {
    // Phase 1 (short reader lock): read privacy watermark, thread metadata, artifact JSON (for
    // brief/plan), and withheld snapshot, then DROP the lock before any disk I/O or heavy scanning.
    let (start_watermark, thread_cwd, artifact_value, withheld) = {
        let reader = core.state.reader.lock();
        let start_watermark = PrivacyWatermark {
            deletion_seq: reader.privacy_epoch().map_err(PreflightError::Transient)?,
            flag_enable_seq: crate::store::current_flag_enable_seq(),
        };
        let phase1_err = |msg: String| {
            if peer_policy.is_some() {
                PreflightError::CallerUnauthorized(anyhow!("Not available on this host"))
            } else {
                PreflightError::SecurityOrPrivacy(anyhow!(msg))
            }
        };
        let thread_cwd = if let Some(tid) = thread_id {
            let Some(thread) = reader.find_thread(tid).map_err(PreflightError::Transient)? else {
                return Err(phase1_err(format!(
                    "Thread {tid} is unavailable for sharing"
                )));
            };
            if thread.deleted || is_thread_blocked_for_sharing(&thread) {
                return Err(phase1_err(
                    "Private or restricted threads cannot be shared".into(),
                ));
            }
            if let Some((peer_actor, policy)) = peer_policy
                && !peer_may_access_thread(&core.state.host, &thread, peer_actor, policy)
            {
                return Err(PreflightError::CallerUnauthorized(anyhow!(
                    "Not available on this host"
                )));
            }
            (!thread.cwd.is_empty()).then_some(thread.cwd)
        } else {
            None
        };

        let artifact_value = match target_kind {
            ShareTargetKind::File => None,
            ShareTargetKind::Brief | ShareTargetKind::Plan => {
                let artifact = reader.plan(target_ref).map_err(PreflightError::Transient)?;
                if artifact.is_null() {
                    return Err(phase1_err(format!("Artifact {target_ref} not found")));
                }
                let Some(owner_tid) = artifact["threadId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                else {
                    return Err(phase1_err("Artifact is missing its owning thread".into()));
                };
                let Some(owner_thread) = reader
                    .find_thread(&owner_tid)
                    .map_err(PreflightError::Transient)?
                else {
                    return Err(phase1_err(
                        "Artifact's owning thread is unavailable for sharing".into(),
                    ));
                };
                if owner_thread.deleted || is_thread_blocked_for_sharing(&owner_thread) {
                    return Err(phase1_err(
                        "Private or restricted threads cannot be shared".into(),
                    ));
                }
                if !reader.owns(&owner_thread) {
                    return Err(phase1_err("Share it from the host that owns it".into()));
                }
                if let Some((peer_actor, policy)) = peer_policy
                    && !peer_may_access_thread(&core.state.host, &owner_thread, peer_actor, policy)
                {
                    return Err(PreflightError::CallerUnauthorized(anyhow!(
                        "Not available on this host"
                    )));
                }
                if artifact["trashed"] == true {
                    return Err(phase1_err("Trashed artifacts cannot be shared".into()));
                }
                let expected_kind = target_kind.as_str();
                if artifact["kind"].as_str() != Some(expected_kind) {
                    return Err(phase1_err(format!(
                        "Artifact {target_ref} is not a {expected_kind}"
                    )));
                }
                if let Some(caller_tid) = agent_caller_tid
                    && caller_tid != owner_tid
                {
                    crate::modules::allow_thread_read(&reader, caller_tid, &owner_tid)
                        .map_err(PreflightError::CallerUnauthorized)?;
                    if let Some(allowed) = crate::modules::readable_threads(&reader, caller_tid)
                        .map_err(PreflightError::CallerUnauthorized)?
                        && !allowed.contains(&owner_tid)
                    {
                        return Err(PreflightError::CallerUnauthorized(anyhow!(
                            "This session may not share artifacts from thread {owner_tid}"
                        )));
                    }
                }
                let ws_path =
                    (!owner_thread.cwd.is_empty()).then(|| PathBuf::from(&owner_thread.cwd));
                Some((owner_tid, ws_path, artifact))
            }
        };

        let withheld = collect_withheld_for_sharing(
            &reader,
            &core.state.host,
            start_watermark.flag_enable_seq,
            peer_policy,
        )
        .map_err(PreflightError::Transient)?;
        (start_watermark, thread_cwd, artifact_value, withheld)
    };
    // Reader lock is DROPPED here before all disk I/O, hashing, and scanning.

    // Phase 2 (off-lock): load/verify file bytes or serialize brief/plan payload.
    let (
        resolved_thread_id,
        canonical_path,
        resolution_cwd,
        workspace_path,
        title,
        filename,
        content_type,
        bytes,
        summary,
        extra_text,
        file_stamp,
    ) = match target_kind {
        ShareTargetKind::File => {
            let effective_cwd = cwd
                .or(thread_cwd.as_deref())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    if must_confine_to_workspace {
                        return None;
                    }
                    let expanded = crate::machine::expand_home(target_ref);
                    let path = Path::new(&expanded);
                    path.is_absolute()
                        .then(|| path.parent().and_then(|p| p.to_str()).map(str::to_owned))
                        .flatten()
                })
                .context("A workspace directory is required to share a file")
                .map_err(PreflightError::SecurityOrPrivacy)?;
            let protected = core.state.shares.protected_dirs();
            let verified = read_verified_file(
                core,
                target_ref,
                &effective_cwd,
                must_confine_to_workspace,
                expected_canonical_path,
                &protected,
            )?;
            let title = title_override
                .map(str::to_owned)
                .unwrap_or_else(|| verified.filename.clone());
            (
                thread_id.map(str::to_owned),
                Some(verified.canonical),
                Some(effective_cwd),
                Some(verified.ws_root),
                title,
                verified.filename,
                verified.content_type,
                verified.bytes,
                String::new(),
                None,
                Some(verified.stamp),
            )
        }
        ShareTargetKind::Brief | ShareTargetKind::Plan => {
            let (owner_tid, ws_path, artifact) =
                artifact_value.expect("artifact loaded in phase 1");
            let serialized = serialize_artifact_payload(target_kind, &artifact, title_override)
                .map_err(PreflightError::SecurityOrPrivacy)?;
            if serialized.bytes.len() > MAX_SHARE_BYTES {
                return Err(PreflightError::SecurityOrPrivacy(anyhow!(
                    "Artifact exceeds the {MAX_SHARE_BYTES} byte sharing limit"
                )));
            }
            (
                Some(owner_tid),
                None,
                None,
                ws_path,
                serialized.title,
                serialized.filename,
                serialized.content_type,
                serialized.bytes,
                serialized.summary,
                serialized.extra_text,
                None,
            )
        }
    };

    // Phase 3 (off-lock): enforce text-only v1 payloads unconditionally (UTF-8 /
    // BOM UTF-16 text only; refuse binary, compressed, archive, PDF, and raster
    // image files regardless of whether private threads exist), transcode
    // accepted BOM UTF-16 text to UTF-8 so payload bytes strictly match
    // `charset=utf-8`, scan metadata and bytes for `#30936` withheld references,
    // and compute SHA-256 on the canonical uploaded bytes.
    let bytes = if target_kind == ShareTargetKind::File {
        if is_unsupported_binary_or_image(&bytes, canonical_path.as_deref()) {
            return Err(PreflightError::SecurityOrPrivacy(anyhow!(
                "{UNSUPPORTED_BINARY_SHARE_ERROR}"
            )));
        }
        let transcoded = normalize_plain_text_to_utf8(bytes).ok_or_else(|| {
            PreflightError::SecurityOrPrivacy(anyhow!("{UNSUPPORTED_BINARY_SHARE_ERROR}"))
        })?;
        if transcoded.len() > MAX_SHARE_BYTES {
            return Err(PreflightError::SecurityOrPrivacy(anyhow!(
                "Artifact exceeds the {MAX_SHARE_BYTES} byte sharing limit"
            )));
        }
        transcoded
    } else {
        bytes
    };

    if !withheld.is_empty() {
        let mut texts: Vec<&str> = vec![&title, &filename, &summary];
        if let Some(extra) = extra_text.as_deref() {
            texts.push(extra);
        }
        for text in texts {
            if text_references_withheld(text, &withheld) {
                return Err(PreflightError::SecurityOrPrivacy(anyhow!(
                    "Artifact references private or withheld thread data and cannot be shared"
                )));
            }
        }
        if bytes_reference_withheld(&bytes, &withheld) {
            return Err(PreflightError::SecurityOrPrivacy(anyhow!(
                "Artifact references private or withheld thread data and cannot be shared"
            )));
        }
    }

    let sha256 = hex::encode(Sha256::digest(&bytes));
    let names = Names::of(core);
    let PublishedDocument {
        bytes,
        images,
        image_slots,
        pictures,
    } = match std::str::from_utf8(&bytes) {
        Ok(text) if content_type.starts_with("text/markdown") => {
            let place = DocumentPlace {
                thread_id: resolved_thread_id.as_deref(),
                workspace: workspace_path.as_deref(),
                document: canonical_path.as_deref(),
                is_for_peer: peer_policy.is_some(),
            };
            publish_document(core, &names, text, place, &withheld.ids, image_rules)
                .map_err(PreflightError::Transient)?
        }
        _ => PublishedDocument {
            bytes,
            ..PublishedDocument::default()
        },
    };
    let upload_sha256 = hex::encode(Sha256::digest(&bytes));
    // The exact text about to be sent, so nothing is added after this.
    let mut local_paths = names.paths_in(&String::from_utf8_lossy(&bytes));
    local_paths.extend(names.paths_in(&title));

    // Phase 4 (short reader lock): re-verify owning thread(s) and full privacy watermark right
    // before returning bytes.
    {
        let reader = core.state.reader.lock();
        for tid in [thread_id, resolved_thread_id.as_deref()]
            .into_iter()
            .flatten()
        {
            let Some(thread) = reader.find_thread(tid).map_err(PreflightError::Transient)? else {
                return Err(PreflightError::SecurityOrPrivacy(anyhow!(
                    "Thread {tid} is unavailable for sharing"
                )));
            };
            if thread.deleted || is_thread_blocked_for_sharing(&thread) {
                return Err(PreflightError::SecurityOrPrivacy(anyhow!(
                    "Private or restricted threads cannot be shared"
                )));
            }
        }

        if privacy_watermark_moved_since(core, &reader, start_watermark)
            .map_err(PreflightError::Transient)?
        {
            return Err(PreflightError::Transient(anyhow!(
                "Thread privacy changed while preparing share; retry"
            )));
        }
    }

    Ok(PreflightArtifact {
        thread_id: resolved_thread_id,
        target_kind,
        target_ref: target_ref.to_owned(),
        canonical_path,
        resolution_cwd,
        workspace_path,
        title,
        filename,
        content_type: content_type.to_owned(),
        bytes,
        sha256,
        start_watermark,
        images,
        image_slots,
        pictures,
        upload_sha256,
        local_paths,
        file_stamp,
    })
}

// ---------------------------------------------------------------------------
// SQLite ledger helpers (`artifact_shares`, declared in `log::LOCAL`)
// ---------------------------------------------------------------------------

fn row_from_sqlite(row: &rusqlite::Row<'_>) -> rusqlite::Result<ShareRecord> {
    let target_kind_raw: String = row.get(5)?;
    let audience_kind_raw: String = row.get(12)?;
    let audience_json: String = row.get(14)?;
    let state_raw: String = row.get(18)?;
    let live_sync_int: i64 = row.get(15)?;
    let revision_int: i64 = row.get(16)?;
    let upload_in_flight_int: i64 = row.get(21)?;
    let audience_change_in_flight_int: i64 = row.get(22)?;

    let target_kind = ShareTargetKind::parse(&target_kind_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            5,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        )
    })?;
    let audience_kind = ShareAudienceKind::parse(&audience_kind_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            12,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        )
    })?;
    let state = ShareState::parse(&state_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            18,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        )
    })?;
    let audience_emails: Vec<String> = serde_json::from_str(&audience_json).unwrap_or_default();
    let revision = u64::try_from(revision_int).unwrap_or(0);
    let kept = serde_json::from_str::<KeptImages>(&row.get::<_, String>(27)?).ok();
    let had_images = kept.as_ref().is_some_and(|kept| kept.had_images);
    let kept = kept.filter(|kept| kept.revision == revision);
    let (images, sent_sha256) = kept.map(|kept| (kept.choices, kept.sent_sha256)).unzip();

    Ok(ShareRecord {
        id: row.get(0)?,
        host: row.get(1)?,
        thread_id: row.get(2)?,
        provider: row.get(3)?,
        source_key: row.get(4)?,
        target_kind,
        target_ref: row.get(6)?,
        canonical_path: row.get(7)?,
        resolution_cwd: row.get(8)?,
        title: row.get(9)?,
        remote_id: row.get(10)?,
        url: row.get(11)?,
        audience_kind,
        audience_label: row.get(13)?,
        audience_emails,
        live_sync: live_sync_int != 0,
        revision,
        sha256: row.get(17)?,
        state,
        revoked_at_ms: row.get(19)?,
        revoke_generation: row.get(20)?,
        upload_in_flight: upload_in_flight_int != 0,
        audience_change_in_flight: audience_change_in_flight_int != 0,
        updated_at: row.get(23)?,
        upload_uncertain: row.get::<_, i64>(24)? != 0,
        confirmed_paths: serde_json::from_str(&row.get::<_, String>(25)?).unwrap_or_default(),
        edit_waits: row.get::<_, i64>(26)? != 0,
        images,
        sent_sha256: sent_sha256.unwrap_or_default(),
        had_images,
    })
}

const SELECT_COLUMNS: &str = "id, host, thread_id, provider, source_key, target_kind, target_ref, \
    canonical_path, resolution_cwd, title, remote_id, url, audience_kind, audience_label, \
    audience_json, live_sync, revision, sha256, state, revoked_at_ms, revoke_generation, \
    upload_in_flight, audience_change_in_flight, updated_at, upload_uncertain, confirmed_paths, \
    edit_waits, images_json";

/// `images_json`, which is `''` while the user was never asked. An earlier version
/// leaves it as it is when it updates a link or lets more people open it, so it
/// counts only at the revision it was saved with.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeptImages {
    #[serde(flatten)]
    choices: ImageChoices,
    /// Renamed when gists began to hold images. The version before could read the old
    /// name, and would have taken the images out of every live link at its next start.
    #[serde(rename = "sent", alias = "sentSha256")]
    sent_sha256: String,
    revision: u64,
    #[serde(default)]
    had_images: bool,
}

fn images_json(
    images: Option<&ImageChoices>,
    sent_sha256: &str,
    revision: u64,
    had_images: bool,
) -> Result<String> {
    if images.is_none() && !had_images {
        return Ok(String::new());
    }
    Ok(serde_json::to_string(&KeptImages {
        choices: images.cloned().unwrap_or_default(),
        sent_sha256: sent_sha256.to_owned(),
        // Without choices only `had_images` counts, so at a revision no link has.
        revision: images.map_or(0, |_| revision),
        had_images,
    })?)
}

pub(crate) fn get_share(store: &Store, id: &str) -> Result<Option<ShareRecord>> {
    let sql = format!("SELECT {SELECT_COLUMNS} FROM artifact_shares WHERE id=?1");
    store
        .conn
        .query_row(&sql, [id], row_from_sqlite)
        .optional()
        .context("Reading artifact_shares row")
}

fn find_active_by_source(
    store: &Store,
    provider: &str,
    source_key: &str,
) -> Result<Option<ShareRecord>> {
    let sql = format!(
        "SELECT {SELECT_COLUMNS} FROM artifact_shares \
         WHERE provider=?1 AND source_key=?2 AND state='active' \
         ORDER BY updated_at DESC LIMIT 1"
    );
    store
        .conn
        .query_row(&sql, params![provider, source_key], row_from_sqlite)
        .optional()
        .context("Looking up active share by source key")
}

fn upsert_share_conn(conn: &rusqlite::Connection, record: &ShareRecord) -> Result<()> {
    let audience_json = serde_json::to_string(&record.audience_emails)?;
    conn.execute(
        "INSERT INTO artifact_shares(
            id, host, thread_id, provider, source_key, target_kind, target_ref,
            canonical_path, resolution_cwd, title, remote_id, url, audience_kind,
            audience_label, audience_json, live_sync, revision, sha256, state,
            revoked_at_ms, revoke_generation, upload_in_flight, audience_change_in_flight, updated_at, upload_uncertain,
            confirmed_paths, images_json
         ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27)
         ON CONFLICT(id) DO UPDATE SET
            host=excluded.host,
            thread_id=excluded.thread_id,
            provider=excluded.provider,
            source_key=excluded.source_key,
            target_kind=excluded.target_kind,
            target_ref=excluded.target_ref,
            canonical_path=excluded.canonical_path,
            resolution_cwd=coalesce(excluded.resolution_cwd, artifact_shares.resolution_cwd),
            title=excluded.title,
            remote_id=coalesce(excluded.remote_id, artifact_shares.remote_id),
            url=CASE WHEN excluded.url != '' THEN excluded.url ELSE artifact_shares.url END,
            audience_kind=excluded.audience_kind,
            audience_label=excluded.audience_label,
            audience_json=excluded.audience_json,
            live_sync=excluded.live_sync,
            revision=excluded.revision,
            sha256=excluded.sha256,
            state=excluded.state,
            revoked_at_ms=coalesce(artifact_shares.revoked_at_ms, excluded.revoked_at_ms),
            revoke_generation=max(artifact_shares.revoke_generation, excluded.revoke_generation),
            upload_in_flight=excluded.upload_in_flight,
            audience_change_in_flight=excluded.audience_change_in_flight,
            updated_at=max(artifact_shares.updated_at, excluded.updated_at),
            upload_uncertain=max(artifact_shares.upload_uncertain, excluded.upload_uncertain),
            confirmed_paths=excluded.confirmed_paths,
            edit_waits=0,
            images_json=excluded.images_json",
        params![
            record.id,
            record.host,
            record.thread_id,
            record.provider,
            record.source_key,
            record.target_kind.as_str(),
            record.target_ref,
            record.canonical_path,
            record.resolution_cwd,
            record.title,
            record.remote_id,
            record.url,
            record.audience_kind.as_str(),
            record.audience_label,
            audience_json,
            i64::from(record.live_sync),
            i64::try_from(record.revision).unwrap_or(i64::MAX),
            record.sha256,
            record.state.as_str(),
            record.revoked_at_ms,
            record.revoke_generation,
            i64::from(record.upload_in_flight),
            i64::from(record.audience_change_in_flight),
            record.updated_at,
            i64::from(record.upload_uncertain),
            serde_json::to_string(&record.confirmed_paths)?,
            record.images_json()?,
        ],
    )?;
    Ok(())
}

fn is_target_artifact_unavailable(
    store: &Store,
    kind: ShareTargetKind,
    target_ref: &str,
    expected_owner: Option<&str>,
) -> Result<bool> {
    if kind == ShareTargetKind::File {
        return Ok(false);
    }
    let artifact = store.plan(target_ref)?;
    if artifact.is_null() || artifact["trashed"] == true {
        return Ok(true);
    }
    if artifact["kind"].as_str() != Some(kind.as_str()) {
        return Ok(true);
    }
    if let Some(owner) = expected_owner
        && artifact["threadId"].as_str() != Some(owner)
    {
        return Ok(true);
    }
    Ok(false)
}

fn list_shares_from_store(
    store: &Store,
    thread_id: Option<&str>,
    target_kind: Option<ShareTargetKind>,
    target_ref: Option<&str>,
    canonical_ref: Option<&str>,
    query_cwd: Option<&str>,
    include_revoked: bool,
) -> Result<Vec<ShareRecord>> {
    let mut clauses: Vec<&str> = Vec::new();
    let mut owned_params: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(tid) = thread_id.filter(|s| !s.is_empty()) {
        clauses.push("thread_id = ?");
        owned_params.push(rusqlite::types::Value::Text(tid.to_owned()));
    }
    if let Some(kind) = target_kind {
        clauses.push("target_kind = ?");
        owned_params.push(rusqlite::types::Value::Text(kind.as_str().to_owned()));
    }
    if let Some(tref) = target_ref.filter(|s| !s.is_empty()) {
        if target_kind == Some(ShareTargetKind::File) {
            if let Some(canon) = canonical_ref.filter(|s| !s.is_empty()) {
                // Match strictly on `canonical_path` when resolved so identically named
                // relative files (`report.md`) in different workspaces never cross-match.
                clauses.push("canonical_path = ?");
                owned_params.push(rusqlite::types::Value::Text(canon.to_owned()));
            } else if let Some(cwd) = query_cwd.filter(|s| !s.is_empty()) {
                clauses.push("((target_ref = ? AND resolution_cwd = ?) OR canonical_path = ?)");
                owned_params.push(rusqlite::types::Value::Text(tref.to_owned()));
                owned_params.push(rusqlite::types::Value::Text(cwd.to_owned()));
                owned_params.push(rusqlite::types::Value::Text(tref.to_owned()));
            } else {
                clauses.push("(target_ref = ? OR canonical_path = ?)");
                owned_params.push(rusqlite::types::Value::Text(tref.to_owned()));
                owned_params.push(rusqlite::types::Value::Text(tref.to_owned()));
            }
        } else {
            clauses.push("target_ref = ?");
            owned_params.push(rusqlite::types::Value::Text(tref.to_owned()));
        }
    }
    if !include_revoked {
        clauses.push("state IN ('active', 'pending_revoke')");
    }
    let where_clause = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT {SELECT_COLUMNS} FROM artifact_shares{where_clause} ORDER BY updated_at DESC, id ASC"
    );
    let mut stmt = store.conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(owned_params), row_from_sqlite)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn hash_file_off_lock(canonical_path: &str) -> Option<String> {
    let path = Path::new(canonical_path);
    let (file, metadata) = crate::files::open_canonical_file(path, "Artifact").ok()?;
    if metadata.len() > MAX_SHARE_BYTES as u64 {
        return None;
    }
    let mut reader = file.take(MAX_SHARE_BYTES as u64 + 1);
    let mut first = [0u8; 64 * 1024];
    let n = reader.read(&mut first).ok()?;
    let head = &first[..n];
    // BOM-encoded UTF-16 files are transcoded to UTF-8 on upload; hash the
    // canonical transcoded UTF-8 bytes so `localChanged` matches accurately.
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        let mut raw = Vec::with_capacity((metadata.len() as usize).min(1024 * 1024));
        raw.extend_from_slice(head);
        reader.read_to_end(&mut raw).ok()?;
        if raw.len() > MAX_SHARE_BYTES {
            return None;
        }
        let utf8 = normalize_plain_text_to_utf8(raw)?;
        if utf8.len() > MAX_SHARE_BYTES {
            return None;
        }
        return Some(hex::encode(Sha256::digest(&utf8)));
    }
    let mut hasher = Sha256::new();
    let mut total = n;
    hasher.update(head);
    loop {
        let m = reader.read(&mut first).ok()?;
        if m == 0 {
            break;
        }
        total += m;
        if total > MAX_SHARE_BYTES {
            return None;
        }
        hasher.update(&first[..m]);
    }
    Some(hex::encode(hasher.finalize()))
}

fn to_share_view(
    core: &Core,
    available: &[Arc<dyn ShareProvider>],
    record: ShareRecord,
    local_changed: bool,
) -> ShareView {
    let found = available.iter().find(|p| p.id() == record.provider);
    let provider_missing = found.is_none();
    let provider_label = found
        .map(|p| p.label().to_owned())
        .unwrap_or_else(|| record.provider.clone());
    let live_sync_error = if record.live_sync && record.state == ShareState::Active {
        core.state
            .shares
            .live_sync_paused
            .lock()
            .get(&record.id)
            .cloned()
            .or_else(|| record.edit_waits.then(|| EDIT_WAITS_REASON.to_owned()))
    } else {
        None
    };
    let revoke_note = found.and_then(|p| p.revoke_note()).map(str::to_owned);
    ShareView {
        id: record.id,
        host: record.host,
        thread_id: record.thread_id,
        provider: record.provider,
        provider_label,
        provider_missing,
        revoke_note,
        target_kind: record.target_kind,
        target_ref: record.target_ref,
        title: record.title,
        url: record.url,
        audience_kind: record.audience_kind,
        audience_label: record.audience_label,
        audience_emails: record.audience_emails,
        live_sync: record.live_sync,
        live_sync_error,
        revision: record.revision,
        sha256: record.sha256,
        local_changed,
        state: record.state,
        updated_at: record.updated_at,
    }
}

// ---------------------------------------------------------------------------
// Crash-safe revocation, SQLite-level transition hooks & startup recovery
// ---------------------------------------------------------------------------

/// Cheap indexed check (`artifact_shares_thread`) for whether `thread_id` holds
/// any active, pending-publish, or in-flight upload share rows that require a
/// durable `with_durable_commit` boundary on thread flag/eviction writes.
pub(crate) fn thread_has_active_or_in_flight_shares_conn(
    conn: &rusqlite::Connection,
    thread_id: &str,
) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM artifact_shares
            WHERE thread_id = ?1
              AND (state IN ('active', 'pending_publish') OR upload_in_flight = 1)
        )",
        [thread_id],
        |row| row.get(0),
    )?)
}

/// Cheap check for whether a specific artifact target `(kind, target_ref)` holds
/// any active, pending-publish, or in-flight upload share rows.
pub(crate) fn target_has_active_or_in_flight_shares_conn(
    conn: &rusqlite::Connection,
    kind: &str,
    target_ref: &str,
) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM artifact_shares
            WHERE target_kind = ?1
              AND target_ref = ?2
              AND (state IN ('active', 'pending_publish') OR upload_in_flight = 1)
        )",
        params![kind, target_ref],
        |row| row.get(0),
    )?)
}

/// Cheap check for whether any replica thread belonging to `peer_host` holds an
/// active, pending-publish, or in-flight upload share row.
pub(crate) fn host_replica_has_active_or_in_flight_shares_conn(
    conn: &rusqlite::Connection,
    peer_host: &str,
) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM artifact_shares a
            JOIN threads t ON t.id = a.thread_id
            WHERE json_extract(t.body, '$.host') = ?1
              AND (a.state IN ('active', 'pending_publish') OR a.upload_in_flight = 1)
        )",
        [peer_host],
        |row| row.get(0),
    )?)
}

/// Atomically transitions all `active` and `pending_publish` shares for `thread_id`
/// to `pending_revoke` with a durable `revoked_at_ms` tombstone and incremented
/// `revoke_generation` inside the caller's existing SQLite transaction
/// (`Store::save_thread`, `Store::replica_write`).
pub(crate) fn mark_thread_shares_pending_revoke_conn(
    conn: &rusqlite::Connection,
    thread_id: &str,
) -> Result<usize> {
    let now_ts = monotonic_now_ms();
    let updated_at = crate::store::utc_now();
    let changed = conn.execute(
        "UPDATE artifact_shares
         SET state = 'pending_revoke',
             live_sync = 0,
             revoked_at_ms = coalesce(revoked_at_ms, max(?2, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
             revoke_generation = revoke_generation + 1,
             updated_at = ?3
         WHERE thread_id = ?1 AND state IN ('active', 'pending_publish')",
        params![thread_id, now_ts, updated_at],
    )?;
    Ok(changed)
}

/// Atomically transitions all `active` and `pending_publish` shares targeting `(kind, target_ref)`
/// to `pending_revoke` inside the caller's SQLite transaction (`Store::update_artifact` on trash).
pub(crate) fn mark_target_shares_pending_revoke_conn(
    conn: &rusqlite::Connection,
    kind: &str,
    target_ref: &str,
) -> Result<usize> {
    if !matches!(kind, "brief" | "plan" | "file") {
        return Ok(0);
    }
    let now_ts = monotonic_now_ms();
    let updated_at = crate::store::utc_now();
    let changed = conn.execute(
        "UPDATE artifact_shares
         SET state = 'pending_revoke',
             live_sync = 0,
             revoked_at_ms = coalesce(revoked_at_ms, max(?3, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
             revoke_generation = revoke_generation + 1,
             updated_at = ?4
         WHERE target_kind = ?1 AND target_ref = ?2 AND state IN ('active', 'pending_publish')",
        params![kind, target_ref, now_ts, updated_at],
    )?;
    Ok(changed)
}

fn live_cores_for_host(host: &str) -> Vec<Core> {
    let mut guard = ACTIVE_CORES.lock();
    let mut matching = Vec::new();
    guard.retain(|weak| {
        if let Some(core) = weak.upgrade() {
            if core.state.host == host {
                matching.push(core);
            }
            true
        } else {
            false
        }
    });
    matching
}

/// Invoked immediately after a SQLite transaction in `Store::save_thread` or
/// `Store::replica_write` commits `pending_revoke` transitions for `thread_id`.
/// Spawns an async task to stop watchers and kick remote revocation so callers
/// holding `store.lock()` NEVER touch `Shares` mutexes or drop OS watchers.
pub(crate) fn notify_thread_shares_pending_revoke(host: &str, thread_id: &str) {
    for core in live_cores_for_host(host) {
        let worker = core.clone();
        let tid = thread_id.to_owned();
        core.runtime().spawn(async move {
            worker.state.shares.stop_watchers_for_thread(&tid);
            kick_pending_revokes(&worker, Some(&tid));
        });
    }
}

/// Invoked immediately after a SQLite transaction trashes an artifact whose
/// shares were marked `pending_revoke`.
pub(crate) fn notify_target_shares_pending_revoke(host: &str, kind: &str, target_ref: &str) {
    let Ok(target_kind) = ShareTargetKind::parse(kind) else {
        return;
    };
    for core in live_cores_for_host(host) {
        let worker = core.clone();
        let tref = target_ref.to_owned();
        core.runtime().spawn(async move {
            worker
                .state
                .shares
                .stop_watchers_for_target(target_kind, &tref);
            kick_pending_revokes(&worker, None);
        });
    }
}

/// Stops watchers, emits `"river-pilot-shares-changed"`, and spawns background
/// remote revocation workers for all `pending_revoke` shares belonging to
/// `thread_id` (or all threads when `None`).
pub fn kick_pending_revokes(core: &Core, thread_id: Option<&str>) {
    let rows: Vec<(String, Option<String>)> = {
        let reader = core.state.reader.lock();
        let query = if thread_id.is_some() {
            "SELECT id, thread_id FROM artifact_shares WHERE thread_id = ?1 AND state = 'pending_revoke'"
        } else {
            "SELECT id, thread_id FROM artifact_shares WHERE state = 'pending_revoke'"
        };
        let result = if let Some(tid) = thread_id {
            reader.conn.prepare(query).and_then(|mut stmt| {
                stmt.query_map([tid], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
        } else {
            reader.conn.prepare(query).and_then(|mut stmt| {
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
        };
        result.unwrap_or_default()
    };
    for (id, tid) in rows {
        core.state.shares.stop_watcher(&id);
        core.state.shares.parked_revokes.lock().remove(&id);
        emit_changed(core, tid.as_deref(), &id);
        spawn_pending_revoke_worker(core, id);
    }
}

/// Re-associates all non-revoked plan shares for `plan_id` to `new_owner`
/// inside `Store::delegate_plan_attributed`'s SQLite transaction, preserving
/// existing audience fields without widening. If `new_owner` is private,
/// isolated, or carries restricted/unrecognized flags, immediately marks those
/// shares `pending_revoke` (incrementing `revoke_generation`, setting
/// `revoked_at_ms`, and syncing `PRAGMA user_version`) inside the same transaction.
pub(crate) fn on_plan_delegated_conn(
    conn: &rusqlite::Connection,
    plan_id: &str,
    new_owner: &Thread,
) -> Result<usize> {
    let updated_at = crate::store::utc_now();
    if is_thread_blocked_for_sharing(new_owner) {
        let now_ts = monotonic_now_ms();
        let marked = conn.execute(
            "UPDATE artifact_shares
             SET thread_id = ?2,
                 state = 'pending_revoke',
                 live_sync = 0,
                 revoked_at_ms = coalesce(revoked_at_ms, max(?3, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
                 revoke_generation = revoke_generation + 1,
                 updated_at = ?4
             WHERE target_kind = 'plan'
               AND target_ref = ?1
               AND state IN ('active', 'pending_publish', 'pending_revoke')",
            params![plan_id, new_owner.id, now_ts, updated_at],
        )?;
        if marked > 0 {
            crate::store::sync_flag_schema_version_conn(conn)?;
        }
        Ok(marked)
    } else {
        conn.execute(
            "UPDATE artifact_shares
             SET thread_id = ?2,
                 updated_at = max(updated_at, ?3)
             WHERE target_kind = 'plan'
               AND target_ref = ?1
               AND state IN ('active', 'pending_publish', 'pending_revoke')",
            params![plan_id, new_owner.id, updated_at],
        )?;
        Ok(0)
    }
}

/// Atomically marks one share `pending_revoke` with a durable `revoked_at_ms`
/// tombstone and incremented `revoke_generation`, disables live-sync, stops its
/// watcher synchronously, and emits `"river-pilot-shares-changed"`.
pub(crate) fn mark_share_pending_revoke(
    core: &Core,
    share_id: &str,
) -> Result<Option<ShareRecord>> {
    mark_share_pending_revoke_inner(core, share_id, true).map(|(row, _)| row)
}

/// Transitions an `active` or `pending_publish` share to `pending_revoke`
/// without incrementing `revoke_generation` if revocation is already pending or
/// settled. Used by preflight privacy/security refusals before any upload is
/// dispatched so a concurrent in-flight revoke is never invalidated into a
/// duplicate remote revoke.
fn mark_active_share_pending_revoke(core: &Core, share_id: &str) -> Result<bool> {
    mark_share_pending_revoke_inner(core, share_id, false).map(|(_, transitioned)| transitioned)
}

fn mark_share_pending_revoke_inner(
    core: &Core,
    share_id: &str,
    bump_if_pending: bool,
) -> Result<(Option<ShareRecord>, bool)> {
    let now_ts = monotonic_now_ms();
    let updated_at = crate::store::utc_now();
    let (record, transitioned) = {
        let mut store = core.state.store.lock();
        let existing = get_share(&store, share_id)?;
        let should_update = existing.as_ref().is_some_and(|row| {
            matches!(row.state, ShareState::Active | ShareState::PendingPublish)
                || (bump_if_pending && row.state == ShareState::PendingRevoke)
        });
        if should_update {
            store.with_durable_commit(|store| {
                store.atomically("mark_share_pending_revoke", |store| {
                    let changed = store.conn.execute(
                        "UPDATE artifact_shares
                         SET state = 'pending_revoke',
                             live_sync = 0,
                             revoked_at_ms = coalesce(revoked_at_ms, max(?2, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
                             revoke_generation = revoke_generation + 1,
                             updated_at = ?3
                         WHERE id = ?1
                           AND (state IN ('active', 'pending_publish') OR (?4 != 0 AND state = 'pending_revoke'))",
                        params![share_id, now_ts, updated_at, i64::from(bump_if_pending)],
                    )?;
                    if changed > 0 {
                        crate::store::sync_flag_schema_version_conn(&store.conn)?;
                    }
                    Ok((get_share(store, share_id)?, changed > 0))
                })
            })?
        } else {
            (existing, false)
        }
    };
    core.state.shares.stop_watcher(share_id);
    if transitioned && let Some(ref row) = record {
        emit_changed(core, row.thread_id.as_deref(), &row.id);
    }
    Ok((record, transitioned))
}

/// Immediately stops live-sync and transitions all `active` and `pending_publish`
/// shares for `thread_id` to `pending_revoke` with durable `revoked_at_ms`
/// tombstones in one SQLite transaction, emits `"river-pilot-shares-changed"`,
/// and spawns background remote revocation workers.
pub fn revoke_thread_shares(core: &Core, thread_id: &str) -> Result<Vec<String>> {
    let now_ts = monotonic_now_ms();
    let updated_at = crate::store::utc_now();
    let (newly_marked, pending_all) = {
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.atomically("revoke_thread_shares", |store| {
                let mut stmt = store.conn.prepare(
                    "SELECT id FROM artifact_shares
                     WHERE thread_id = ?1 AND state IN ('active', 'pending_publish')",
                )?;
                let active_ids: Vec<String> = stmt
                    .query_map([thread_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                if !active_ids.is_empty() {
                    store.conn.execute(
                        "UPDATE artifact_shares
                         SET state = 'pending_revoke',
                             live_sync = 0,
                             revoked_at_ms = coalesce(revoked_at_ms, max(?2, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
                             revoke_generation = revoke_generation + 1,
                             updated_at = ?3
                         WHERE thread_id = ?1 AND state IN ('active', 'pending_publish')",
                        params![thread_id, now_ts, updated_at],
                    )?;
                    crate::store::sync_flag_schema_version_conn(&store.conn)?;
                }
                let mut pstmt = store.conn.prepare(
                    "SELECT id FROM artifact_shares WHERE thread_id = ?1 AND state = 'pending_revoke'",
                )?;
                let pending_ids: Vec<String> = pstmt
                    .query_map([thread_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((active_ids, pending_ids))
            })
        })?
    };

    core.state.shares.stop_watchers_for_thread(thread_id);
    for id in &pending_all {
        core.state.shares.stop_watcher(id);
        core.state.shares.parked_revokes.lock().remove(id);
    }
    for id in &newly_marked {
        emit_changed(core, Some(thread_id), id);
    }
    for id in &pending_all {
        spawn_pending_revoke_worker(core, id.clone());
    }
    Ok(pending_all)
}

/// Immediately stops live-sync and transitions all `active` and `pending_publish`
/// shares targeting `(kind, target_ref)` (e.g. a trashed plan or brief) to
/// `pending_revoke` and spawns remote revocation workers.
pub(crate) fn revoke_target_shares(
    core: &Core,
    kind: ShareTargetKind,
    target_ref: &str,
) -> Result<Vec<String>> {
    let now_ts = monotonic_now_ms();
    let updated_at = crate::store::utc_now();
    let rows: Vec<(String, Option<String>)> = {
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.atomically("revoke_target_shares", |store| {
                let changed = store.conn.execute(
                    "UPDATE artifact_shares
                     SET state = 'pending_revoke',
                         live_sync = 0,
                         revoked_at_ms = coalesce(revoked_at_ms, max(?3, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
                         revoke_generation = revoke_generation + 1,
                         updated_at = ?4
                     WHERE target_kind = ?1 AND target_ref = ?2 AND state IN ('active', 'pending_publish')",
                    params![kind.as_str(), target_ref, now_ts, updated_at],
                )?;
                if changed > 0 {
                    crate::store::sync_flag_schema_version_conn(&store.conn)?;
                }
                let mut stmt = store.conn.prepare(
                    "SELECT id, thread_id FROM artifact_shares
                     WHERE target_kind = ?1 AND target_ref = ?2 AND state = 'pending_revoke'",
                )?;
                let out = stmt
                    .query_map(params![kind.as_str(), target_ref], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(out)
            })
        })?
    };

    core.state.shares.stop_watchers_for_target(kind, target_ref);
    let mut ids = Vec::with_capacity(rows.len());
    for (id, tid) in rows {
        core.state.shares.stop_watcher(&id);
        core.state.shares.parked_revokes.lock().remove(&id);
        emit_changed(core, tid.as_deref(), &id);
        spawn_pending_revoke_worker(core, id.clone());
        ids.push(id);
    }
    Ok(ids)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RevokeOutcome {
    Confirmed,
    NeedsAnotherPass,
    WaitingGrace { until: tokio::time::Instant },
    RetryableError,
    ProviderMissing(String),
}

/// Attempts one remote revocation for a `pending_revoke` share, guarded by
/// `revoke_generation` so a delayed acknowledgement from an earlier revoke can
/// never consume a newer cleanup request.
pub(crate) async fn execute_remote_revoke_once(
    core: &Core,
    share_id: &str,
) -> Result<RevokeOutcome> {
    let Some(row) = ({
        let store = core.state.store.lock();
        get_share(&store, share_id)?
    }) else {
        return Ok(RevokeOutcome::Confirmed);
    };
    if row.state == ShareState::Revoked {
        return Ok(RevokeOutcome::Confirmed);
    }
    if row.state != ShareState::PendingRevoke {
        return Ok(RevokeOutcome::RetryableError);
    }
    let expected_generation = row.revoke_generation;
    let revoked_at_ms = match row.revoked_at_ms {
        Some(ts) => ts,
        None => {
            let ts = monotonic_now_ms();
            let updated_at = crate::store::utc_now();
            let store = core.state.store.lock();
            store.conn.execute(
                "UPDATE artifact_shares SET revoked_at_ms = coalesce(revoked_at_ms, max(?2, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))), updated_at = ?3 WHERE id = ?1",
                params![share_id, ts, updated_at],
            )?;
            get_share(&store, share_id)?
                .and_then(|r| r.revoked_at_ms)
                .unwrap_or(ts)
        }
    };

    let loaded = providers_with_byo_status(core);
    let found = loaded.providers.iter().find(|p| p.id() == row.provider);
    let Some(provider) = found.cloned() else {
        if loaded.is_unavailable(&row.provider) {
            core.state.shares.parked_revokes.lock().remove(&row.id);
            warn!(
                share_id = %row.id,
                provider = %row.provider,
                "deferring pending share revoke while share provider config failed to load"
            );
            return Ok(RevokeOutcome::RetryableError);
        }
        #[cfg(test)]
        pass_gate_hook(&core.state.shares.before_park_revoke_hook).await;
        if core
            .state
            .shares
            .parked_revokes
            .lock()
            .insert(row.id.clone())
        {
            info!(
                share_id = %row.id,
                provider = %row.provider,
                "parking pending share revoke until provider is registered"
            );
        }
        return Ok(RevokeOutcome::ProviderMissing(row.provider));
    };
    core.state.shares.parked_revokes.lock().remove(&row.id);

    let workspace_path = row
        .canonical_path
        .as_deref()
        .and_then(|p| Path::new(p).parent())
        .map(Path::to_path_buf);

    let req = ShareRevoke {
        share_id: row.id.clone(),
        remote_id: row.remote_id.clone(),
        source_key: row.source_key.clone(),
        revoked_at_ms,
        workspace_path,
    };

    let grace_ms = core.state.shares.uncertain_upload_grace_ms();
    let call_started_instant = tokio::time::Instant::now();
    let grace_deadline = row
        .upload_uncertain
        .then(|| {
            core.state.shares.grace_deadline_for_generation(
                share_id,
                expected_generation,
                grace_ms,
                false,
            )
        })
        .flatten();

    match provider.revoke(core, req).await {
        Ok(()) => {
            if let Some(until) = grace_deadline
                && call_started_instant < until
            {
                core.state.shares.stop_watcher(share_id);
                return Ok(RevokeOutcome::WaitingGrace { until });
            }
            let grace_satisfied = grace_deadline.is_some_and(|d| call_started_instant >= d)
                || (row.upload_uncertain && grace_ms <= 0);
            let updated_at = crate::store::utc_now();
            let (confirmed, needs_another) = {
                let mut store = core.state.store.lock();
                store.atomically("confirm_share_revoked", |store| {
                    let count = store.conn.execute(
                        "UPDATE artifact_shares
                         SET state = 'revoked', live_sync = 0, upload_uncertain = 0, updated_at = ?2
                         WHERE id = ?1 AND state = 'pending_revoke' AND revoke_generation = ?3 AND (upload_uncertain = 0 OR ?4 != 0)",
                        params![share_id, updated_at, expected_generation, i64::from(grace_satisfied)],
                    )?;
                    if count > 0 {
                        crate::store::sync_flag_schema_version_conn(&store.conn)?;
                        return Ok((true, false));
                    }
                    let newer_pending = get_share(store, share_id)?
                        .is_some_and(|latest| latest.state == ShareState::PendingRevoke);
                    Ok((false, newer_pending))
                })?
            };
            core.state.shares.stop_watcher(share_id);
            if needs_another {
                return Ok(RevokeOutcome::NeedsAnotherPass);
            }
            core.state
                .shares
                .grace_monotonic_deadlines
                .lock()
                .remove(share_id);
            core.state.shares.parked_revokes.lock().remove(share_id);
            if confirmed {
                emit_changed(core, row.thread_id.as_deref(), share_id);
            }
            Ok(RevokeOutcome::Confirmed)
        }
        Err(error) => {
            warn!(
                share_id = %row.id,
                provider = %row.provider,
                error = %format!("{error:#}"),
                "remote share revocation failed; retaining pending_revoke tombstone for retry"
            );
            Ok(RevokeOutcome::RetryableError)
        }
    }
}

/// Loops `execute_remote_revoke_once` up to a small bound when a newer
/// `revoke_generation` superseded an earlier acknowledgement in flight.
async fn execute_remote_revoke_until_settled(core: &Core, share_id: &str) -> Result<RevokeOutcome> {
    for _ in 0..8 {
        match execute_remote_revoke_once(core, share_id).await? {
            RevokeOutcome::NeedsAnotherPass => continue,
            outcome => return Ok(outcome),
        }
    }
    Ok(RevokeOutcome::RetryableError)
}

fn spawn_pending_revoke_worker(core: &Core, share_id: String) {
    let _ = enqueue_pending_revoke_worker(core, share_id, false, None);
}

/// Ensures a detached background revoke worker is running for `share_id`. When
/// `with_waiter` is true, returns a `oneshot::Receiver<()>` signaled as soon as
/// the worker completes its next attempt (confirmed, missing provider, or first
/// retryable failure), while the detached worker itself retains cleanup
/// ownership even if the caller drops or cancels the receiver.
fn enqueue_pending_revoke_worker(
    core: &Core,
    share_id: String,
    with_waiter: bool,
    initial_grace: Option<tokio::time::Instant>,
) -> Option<tokio::sync::oneshot::Receiver<()>> {
    let (tx, rx) = if with_waiter {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let wake = {
        let mut in_flight = core.state.shares.in_flight_revokes.lock();
        if let Some(state) = in_flight.get_mut(&share_id) {
            state.dirty = true;
            if let Some(waiter) = tx {
                state.waiters.push(waiter);
            }
            let wake = state.wake.clone();
            drop(in_flight);
            wake.notify_one();
            return rx;
        }
        let wake = Arc::new(Notify::new());
        in_flight.insert(
            share_id.clone(),
            RevokeWorkerState {
                dirty: false,
                waiters: tx.into_iter().collect(),
                wake: wake.clone(),
            },
        );
        wake
    };
    let worker = core.clone();
    core.runtime().spawn(async move {
        struct PanicGuard {
            core: Core,
            id: String,
            armed: bool,
        }
        impl Drop for PanicGuard {
            fn drop(&mut self) {
                if self.armed
                    && let Some(state) = self
                        .core
                        .state
                        .shares
                        .in_flight_revokes
                        .lock()
                        .remove(&self.id)
                {
                    for waiter in state.waiters {
                        let _ = waiter.send(());
                    }
                }
            }
        }
        let mut guard = PanicGuard {
            core: worker.clone(),
            id: share_id.clone(),
            armed: true,
        };
        let mut grace_until = initial_grace;
        let mut attempt = 0usize;
        loop {
            if let Some(until) = grace_until.take() {
                while !worker.state.agent.shutting_down() {
                    let target = worker
                        .state
                        .shares
                        .grace_monotonic_deadlines
                        .lock()
                        .get(&share_id)
                        .map_or(until, |&(_, d)| d.max(until));
                    let now = tokio::time::Instant::now();
                    if now >= target {
                        break;
                    }
                    tokio::select! {
                        () = tokio::time::sleep((target - now).min(GRACE_SHUTDOWN_POLL_SLICE)) => {}
                        () = wake.notified() => {
                            if worker.state.shares.in_flight_revokes.lock().get_mut(&share_id).is_some_and(|s| std::mem::take(&mut s.dirty)) {
                                break;
                            }
                        }
                    }
                }
            }
            let (terminal, next_grace) = if worker.state.agent.shutting_down() {
                (true, None)
            } else {
                match execute_remote_revoke_once(&worker, &share_id).await {
                    Ok(RevokeOutcome::Confirmed | RevokeOutcome::ProviderMissing(_)) => {
                        (true, None)
                    }
                    Ok(RevokeOutcome::NeedsAnotherPass) => continue,
                    Ok(RevokeOutcome::WaitingGrace { until }) => (false, Some(until)),
                    Ok(RevokeOutcome::RetryableError) => {
                        #[cfg(any(test, feature = "test-support"))]
                        {
                            *worker
                                .state
                                .shares
                                .revoke_worker_errors
                                .lock()
                                .entry(share_id.clone())
                                .or_insert(0) += 1;
                        }
                        (false, None)
                    }
                    Err(error) => {
                        #[cfg(any(test, feature = "test-support"))]
                        {
                            *worker
                                .state
                                .shares
                                .revoke_worker_errors
                                .lock()
                                .entry(share_id.clone())
                                .or_insert(0) += 1;
                        }
                        warn!(
                            share_id = %share_id,
                            error = %format!("{error:#}"),
                            "error executing remote share revocation"
                        );
                        (false, None)
                    }
                }
            };
            if terminal {
                let (rerun, notify_waiters) = {
                    let mut in_flight = worker.state.shares.in_flight_revokes.lock();
                    if !worker.state.agent.shutting_down()
                        && in_flight.get(&share_id).is_some_and(|s| s.dirty)
                    {
                        if let Some(state) = in_flight.get_mut(&share_id) {
                            state.dirty = false;
                        }
                        (true, Vec::new())
                    } else {
                        let waiters = in_flight
                            .remove(&share_id)
                            .map(|s| s.waiters)
                            .unwrap_or_default();
                        (false, waiters)
                    }
                };
                for waiter in notify_waiters {
                    let _ = waiter.send(());
                }
                if rerun {
                    attempt = 0;
                    continue;
                }
                guard.armed = false;
                break;
            }
            // Retryable failure: wake any synchronous `share_revoke` callers promptly so they
            // see `pending_revoke` while this detached worker continues retrying in the background.
            let (waiters, already_dirty) = {
                let mut in_flight = worker.state.shares.in_flight_revokes.lock();
                if let Some(state) = in_flight.get_mut(&share_id) {
                    let dirty = state.dirty;
                    if dirty {
                        state.dirty = false;
                    }
                    (std::mem::take(&mut state.waiters), dirty)
                } else {
                    (Vec::new(), false)
                }
            };
            for waiter in waiters {
                let _ = waiter.send(());
            }
            if already_dirty && !worker.state.agent.shutting_down() {
                attempt = 0;
                continue;
            }
            if let Some(until) = next_grace {
                attempt = 0;
                grace_until = Some(until);
                continue;
            }
            let delay = REVOKE_RETRY_DELAYS[attempt.min(REVOKE_RETRY_DELAYS.len() - 1)];
            attempt = attempt.saturating_add(1);
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = wake.notified() => {
                    if let Some(state) = worker.state.shares.in_flight_revokes.lock().get_mut(&share_id) {
                        state.dirty = false;
                    }
                    attempt = 0;
                }
            }
        }
    });
    rx
}

/// Runs one pass of startup recovery:
/// 1. Converts any stale `pending_publish` rows, `upload_in_flight = 1` rows
///    whose state is `pending_revoke`/`revoked`, or interrupted audience-changing
///    updates (`upload_in_flight = 1 AND audience_change_in_flight = 1`) into
///    `pending_revoke` (advancing `revoke_generation`) so remote state from an
///    interrupted upload is revoked cleanly.
/// 2. Transitions any `active` share belonging to a now-private, restricted,
///    deleted, or trashed thread/artifact (including validating each brief/plan's
///    current `artifacts.thread_id` owner after delegation) to `pending_revoke`,
///    and clears `upload_in_flight` on still-clean active rows.
/// 3. Attempts remote revocation for every `pending_revoke` row, preserving its
///    persisted `revoked_at_ms` tombstone.
/// 4. Best-effort retries remote revocation for any `'abandoned'` rows whose
///    previously removed provider is now registered again.
pub(crate) async fn recover_pending_revokes(core: &Core) -> Result<usize> {
    core.state.shares.parked_revokes.lock().clear();
    let grace_ms = core.state.shares.uncertain_upload_grace_ms();
    let (pending_ids, uncertain_ids) = {
        let updated_at = crate::store::utc_now();
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.atomically("recover_pending_share_revokes", |store| {
                let floor: i64 = store.conn.query_row(
                    "SELECT coalesce(max(max(coalesce(revoked_at_ms, 0), coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))), 0) FROM artifact_shares",
                    [],
                    |r| r.get(0),
                )?;
                let now_ts = monotonic_now_ms_at_least(floor);
                store.conn.execute(
                    "UPDATE artifact_shares
                     SET state = 'pending_revoke',
                         live_sync = 0,
                         upload_in_flight = 0,
                         audience_change_in_flight = 0,
                         upload_uncertain = 1,
                         revoked_at_ms = coalesce(revoked_at_ms, max(?1, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
                         revoke_generation = revoke_generation + 1,
                         updated_at = ?2
                     WHERE state = 'pending_publish'
                        OR (upload_in_flight = 1 AND state IN ('pending_revoke', 'revoked'))
                        OR (upload_in_flight = 1 AND audience_change_in_flight = 1)
                        OR (state = 'revoked' AND upload_uncertain = 1)",
                    params![now_ts, updated_at],
                )?;

                let active_with_thread: Vec<(String, String)> = {
                    let mut stmt = store.conn.prepare(
                        "SELECT id, thread_id FROM artifact_shares
                         WHERE state = 'active' AND thread_id IS NOT NULL AND thread_id != ''",
                    )?;
                    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()?
                };
                for (share_id, tid) in active_with_thread {
                    let blocked = match store.find_thread(&tid)? {
                        Some(thread) => thread.deleted || is_thread_blocked_for_sharing(&thread),
                        None => true,
                    };
                    if blocked {
                        store.conn.execute(
                            "UPDATE artifact_shares
                             SET state = 'pending_revoke',
                                 live_sync = 0,
                                 upload_in_flight = 0,
                                 audience_change_in_flight = 0,
                                 revoked_at_ms = coalesce(revoked_at_ms, max(?2, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
                                 revoke_generation = revoke_generation + 1,
                                 updated_at = max(updated_at, ?3)
                             WHERE id = ?1 AND state = 'active'",
                            params![share_id, now_ts, updated_at],
                        )?;
                    }
                }

                // Validate each active brief/plan's current `artifacts.thread_id` owner as well.
                let active_artifacts: Vec<(String, String, Option<String>)> = {
                    let mut stmt = store.conn.prepare(
                        "SELECT id, target_ref, thread_id FROM artifact_shares
                         WHERE state = 'active' AND target_kind IN ('brief', 'plan')",
                    )?;
                    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                        .collect::<rusqlite::Result<_>>()?
                };
                for (share_id, target_ref, share_tid) in active_artifacts {
                    let artifact = store.plan(&target_ref)?;
                    let current_owner = artifact["threadId"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let owner_blocked = match current_owner.as_deref() {
                        Some(owner_tid) => match store.find_thread(owner_tid)? {
                            Some(t) => t.deleted || is_thread_blocked_for_sharing(&t),
                            None => true,
                        },
                        None => true,
                    };
                    if artifact.is_null() || artifact["trashed"] == true || owner_blocked {
                        store.conn.execute(
                            "UPDATE artifact_shares
                             SET thread_id = coalesce(?4, thread_id),
                                 state = 'pending_revoke',
                                 live_sync = 0,
                                 upload_in_flight = 0,
                                 audience_change_in_flight = 0,
                                 revoked_at_ms = coalesce(revoked_at_ms, max(?2, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
                                 revoke_generation = revoke_generation + 1,
                                 updated_at = max(updated_at, ?3)
                             WHERE id = ?1 AND state = 'active'",
                            params![share_id, now_ts, updated_at, current_owner],
                        )?;
                    } else if let Some(owner_tid) = current_owner
                        && share_tid.as_deref() != Some(owner_tid.as_str())
                    {
                        store.conn.execute(
                            "UPDATE artifact_shares SET thread_id = ?2, updated_at = max(updated_at, ?3) WHERE id = ?1",
                            params![share_id, owner_tid, updated_at],
                        )?;
                    }
                }

                // Clear `upload_in_flight` on still-clean non-audience-changing active rows.
                store.conn.execute(
                    "UPDATE artifact_shares
                     SET upload_in_flight = 0, audience_change_in_flight = 0,
                         upload_uncertain = CASE WHEN upload_in_flight = 1 THEN 1 ELSE upload_uncertain END,
                         updated_at = max(updated_at, ?1)
                     WHERE state = 'active' AND (upload_in_flight = 1 OR audience_change_in_flight = 1)",
                    params![updated_at],
                )?;

                crate::store::sync_flag_schema_version_conn(&store.conn)?;

                let uncertain_rows: Vec<(String, i64)> = store
                    .conn
                    .prepare("SELECT id, revoke_generation FROM artifact_shares WHERE upload_uncertain = 1")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let mut stmt = store.conn.prepare(
                    "SELECT id FROM artifact_shares WHERE state = 'pending_revoke' ORDER BY coalesce(revoked_at_ms, 0) ASC",
                )?;
                let ids: Vec<String> = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((ids, uncertain_rows))
            })
        })?
    };

    for (id, g) in &uncertain_ids {
        core.state
            .shares
            .grace_deadline_for_generation(id, *g, grace_ms, true);
    }

    let mut completed = 0usize;
    for id in pending_ids {
        core.state.shares.stop_watcher(&id);
        // Coordinate through `in_flight_revokes` so zero duplicate revoke workers
        // can run for `id` and any concurrent `notify_providers_changed` sets
        // `dirty = true` to force a re-check before parking.
        if let Some(done_rx) = enqueue_pending_revoke_worker(core, id.clone(), true, None) {
            let _ = done_rx.await;
        }
        let confirmed = {
            let reader = core.state.reader.lock();
            match get_share(&reader, &id) {
                Ok(row) => row.is_none_or(|row| row.state == ShareState::Revoked),
                Err(error) => {
                    warn!(
                        share_id = %id,
                        error = %format!("{error:#}"),
                        "reading recovered share state"
                    );
                    false
                }
            }
        };
        if confirmed {
            completed += 1;
        }
    }

    // Best-effort remote cleanup for any previously `'abandoned'` rows whose provider
    // has since been reinstalled / re-registered.
    let abandoned: Vec<ShareRecord> = {
        let reader = core.state.reader.lock();
        let sql = format!("SELECT {SELECT_COLUMNS} FROM artifact_shares WHERE state = 'abandoned'");
        reader
            .conn
            .prepare(&sql)
            .and_then(|mut stmt| {
                stmt.query_map([], row_from_sqlite)?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
    };
    let available_providers = providers(core);
    for row in abandoned {
        let Some(provider) = available_providers.iter().find(|p| p.id() == row.provider) else {
            continue;
        };
        let req = ShareRevoke {
            share_id: row.id.clone(),
            remote_id: row.remote_id.clone(),
            source_key: row.source_key.clone(),
            revoked_at_ms: row.revoked_at_ms.unwrap_or_else(monotonic_now_ms),
            workspace_path: row
                .canonical_path
                .as_deref()
                .and_then(|p| Path::new(p).parent())
                .map(Path::to_path_buf),
        };
        if provider.revoke(core, req).await.is_ok() {
            let updated_at = crate::store::utc_now();
            let changed = {
                let mut store = core.state.store.lock();
                store
                    .atomically("confirm_abandoned_share_revoked", |store| {
                        let count = store.conn.execute(
                            "UPDATE artifact_shares SET state = 'revoked', upload_uncertain = 0, updated_at = max(updated_at, ?2)
                             WHERE id = ?1 AND state = 'abandoned'",
                            params![row.id, updated_at],
                        )?;
                        Ok(count > 0)
                    })
                    .unwrap_or(false)
            };
            if changed {
                core.state
                    .shares
                    .grace_monotonic_deadlines
                    .lock()
                    .remove(&row.id);
                emit_changed(core, row.thread_id.as_deref(), &row.id);
            }
        }
    }

    Ok(completed)
}

/// Called from `purge::purge` when a deleted thread is purged on this host.
/// Collects candidate rows under `reader.lock()`, DROPS `reader.lock()`, and
/// checks `is_source_busy` off-lock to preserve strict lock ordering.
pub(crate) fn on_thread_purged(core: &Core, thread_id: &str) -> Result<()> {
    let _ = revoke_thread_shares(core, thread_id)?;
    let candidates: Vec<(String, String)> = {
        let reader = core.state.reader.lock();
        let mut stmt = reader.conn.prepare(
            "SELECT id, source_key FROM artifact_shares
             WHERE thread_id = ?1 AND state = 'revoked' AND upload_in_flight = 0",
        )?;
        stmt.query_map([thread_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let removable_ids: Vec<String> = candidates
        .into_iter()
        .filter(|(_, source_key)| !core.state.shares.is_source_busy(source_key))
        .map(|(id, _)| id)
        .collect();
    if removable_ids.is_empty() {
        return Ok(());
    }
    let mut store = core.state.store.lock();
    store.atomically("purge_artifact_shares", |store| {
        for id in &removable_ids {
            store.conn.execute(
                "DELETE FROM artifact_shares WHERE id = ?1 AND state = 'revoked' AND upload_in_flight = 0",
                [id],
            )?;
        }
        crate::store::sync_flag_schema_version_conn(&store.conn)?;
        Ok(())
    })
}

/// Whether this host holds any unrevoked or in-flight shares (excluding
/// confirmed `'revoked'` and explicitly user-forgotten `'abandoned'` rows).
/// Runs under `core.state.store.lock()` so it serializes strictly with
/// `pending_publish` intent writes after `enter_clearing_fence(core)` is armed.
pub(crate) fn has_unrevoked_shares(core: &Core) -> Result<bool> {
    let store = core.state.store.lock();
    let count: i64 = store.conn.query_row(
        "SELECT count(*) FROM artifact_shares
         WHERE state IN ('active', 'pending_publish', 'pending_revoke')
            OR upload_in_flight = 1",
        [],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

/// Stops all live-sync watchers, settles any active in-flight uploads, and
/// concurrently revokes every unrevoked share before deleting local history or
/// performing a full reset.
///
/// Intentionally fails closed when ANY provider fails, times out, OR is
/// unregistered (`ProviderMissing`): wiping the local SQLite database while
/// external links may still be live would permanently discard their revocation
/// tombstones (`remote_id`, `source_key`, `revoked_at_ms`), so `local_history`
/// holds the retryable `revoking` marker until the provider is available or the
/// user explicitly forgets the removed provider via `share_forget_removed_provider`.
pub(crate) async fn revoke_all_shares(core: &Core) -> Result<()> {
    let _fence = enter_clearing_fence(core);
    core.state.shares.stop_all_watchers();

    for lock in core.state.shares.active_source_locks() {
        let _settled = lock.lock().await;
    }

    let now_ts = monotonic_now_ms();
    let updated_at = crate::store::utc_now();
    let ids = {
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.atomically("revoke_all_shares_for_reset", |store| {
                store.conn.execute(
                    "UPDATE artifact_shares
                     SET state = 'pending_revoke',
                         live_sync = 0,
                         upload_in_flight = 0,
                         audience_change_in_flight = 0,
                         upload_uncertain = CASE WHEN state = 'pending_publish' OR upload_in_flight = 1 THEN 1 ELSE upload_uncertain END,
                         revoked_at_ms = coalesce(revoked_at_ms, max(?1, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
                         revoke_generation = revoke_generation + 1,
                         updated_at = ?2
                     WHERE state IN ('active', 'pending_publish')
                        OR (state IN ('pending_revoke', 'revoked') AND upload_in_flight = 1)
                        OR (state = 'revoked' AND upload_uncertain = 1)",
                    params![now_ts, updated_at],
                )?;
                crate::store::sync_flag_schema_version_conn(&store.conn)?;
                let mut stmt = store
                    .conn
                    .prepare("SELECT id FROM artifact_shares WHERE state = 'pending_revoke'")?;
                let ids: Vec<String> = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(ids)
            })
        })?
    };
    if ids.is_empty() {
        return Ok(());
    }
    let results = join_all(ids.iter().map(|id| {
        let core = core.clone();
        let id = id.clone();
        async move {
            match tokio::time::timeout(
                Duration::from_secs(10),
                execute_remote_revoke_until_settled(&core, &id),
            )
            .await
            {
                Ok(Ok(RevokeOutcome::Confirmed)) => Ok(()),
                Ok(Ok(RevokeOutcome::ProviderMissing(provider_id))) => Err(anyhow!(
                    "share provider {provider_id:?} is unavailable to revoke share {id}; enable the provider and retry"
                )),
                Ok(Ok(RevokeOutcome::WaitingGrace { until })) => {
                    let _ = enqueue_pending_revoke_worker(&core, id.clone(), false, Some(until));
                    Err(anyhow!(
                        "revocation for share {id} is waiting for an uncertain upload grace window; retry shortly"
                    ))
                }
                Ok(Ok(RevokeOutcome::RetryableError | RevokeOutcome::NeedsAnotherPass)) => {
                    Err(anyhow!("remote revocation failed for share {id}"))
                }
                Ok(Err(err)) => Err(err),
                Err(_) => Err(anyhow!("timed out revoking share {id}")),
            }
        }
    }))
    .await;

    let failed: Vec<String> = results
        .into_iter()
        .filter_map(|res| res.err().map(|e| format!("{e:#}")))
        .collect();
    if !failed.is_empty() {
        bail!(
            "Failed to revoke {} shared artifact(s): {}",
            failed.len(),
            failed.join("; ")
        );
    }
    Ok(())
}

/// Schedules an immediate live-sync reconciliation pass for a Brief or Plan
/// share (matching the initial reconcile performed by `start_file_watcher` for
/// File shares).
fn schedule_live_reconcile(core: &Core, share_id: String) {
    let worker = core.clone();
    core.runtime().spawn(async move {
        if worker.state.agent.shutting_down() {
            return;
        }
        if let Err(error) = sync_live_share(&worker, &share_id).await {
            debug!(
                share_id = %share_id,
                error = %format!("{error:#}"),
                "initial live-sync reconcile for brief/plan did not complete"
            );
        }
    });
}

/// Starts background recovery of `pending_publish` / `pending_revoke` /
/// `upload_in_flight` rows, re-arms live-sync file watchers, and reconciles
/// live-synced briefs & plans (`crate::app::start`).
pub fn start(core: &Core) {
    let worker = core.clone();
    core.runtime().spawn(async move {
        if let Err(error) = recover_pending_revokes(&worker).await {
            warn!(error = %format!("{error:#}"), "recovering pending artifact share revocations");
        }
        let live_shares = {
            let reader = worker.state.reader.lock();
            let sql = format!(
                "SELECT {SELECT_COLUMNS} FROM artifact_shares \
                 WHERE state = 'active' AND live_sync = 1"
            );
            reader
                .conn
                .prepare(&sql)
                .and_then(|mut stmt| {
                    stmt.query_map([], row_from_sqlite)?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap_or_default()
        };
        for share in live_shares {
            match share.target_kind {
                ShareTargetKind::File => {
                    if !arm_file_watcher_or_pause(&worker, &share) {
                        emit_changed(&worker, share.thread_id.as_deref(), &share.id);
                    }
                }
                ShareTargetKind::Brief | ShareTargetKind::Plan => {
                    schedule_live_reconcile(&worker, share.id);
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Live-sync manager (file watcher + brief/plan revision hook)
// ---------------------------------------------------------------------------

const EDIT_WAITS_REASON: &str = "An edit names a place on your computers or shows a new image. \
     Check it before it goes into this link";
const WATCHER_UNAVAILABLE_REASON: &str = "File watcher unavailable; click Retry sync";

/// Attempts to start the OS file watcher for a live-synced file share. On
/// failure (for example Linux inotify quota exhaustion), logs the internal
/// error without exposing raw paths or OS error text to users, records a
/// strictly sanitized user-facing reason in `live_sync_paused`, and leaves the
/// share `Active` with `live_sync = true` so the UI surfaces `"Live sync paused"`
/// and `"Retry sync"`. Returns `true` when the watcher is armed and `false` when
/// live sync was paused.
fn arm_file_watcher_or_pause(core: &Core, share: &ShareRecord) -> bool {
    match start_file_watcher(core, share) {
        Ok(()) => {
            core.state.shares.clear_live_sync_paused(&share.id);
            true
        }
        Err(error) => {
            warn!(
                share_id = %share.id,
                error = %format!("{error:#}"),
                "failed to start live-sync file watcher; pausing live sync until retry"
            );
            core.state
                .shares
                .live_sync_paused
                .lock()
                .insert(share.id.clone(), WATCHER_UNAVAILABLE_REASON.to_owned());
            false
        }
    }
}

pub(crate) fn should_wake_watcher_for_event_kind(kind: EventKind) -> bool {
    match kind {
        EventKind::Access(notify::event::AccessKind::Close(notify::event::AccessMode::Write)) => {
            true
        }
        EventKind::Access(_) => false,
        _ => true,
    }
}

pub(crate) fn start_file_watcher(core: &Core, share: &ShareRecord) -> Result<()> {
    if share.target_kind != ShareTargetKind::File
        || !share.live_sync
        || share.state != ShareState::Active
    {
        core.state.shares.stop_watcher(&share.id);
        return Ok(());
    }
    #[cfg(test)]
    if core.state.shares.fail_file_watcher.load(Ordering::SeqCst) {
        bail!("inotify watch limit reached on /etc/private/unrelated/dir");
    }
    let canonical = share
        .canonical_path
        .as_deref()
        .map(PathBuf::from)
        .context("Live-synced file share has no canonical path")?;
    let parent = canonical
        .parent()
        .context("Live-synced file has no parent directory")?
        .to_path_buf();

    let stop = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(Notify::new());

    let watched = canonical.clone();
    let watched_parent = parent.clone();
    let cb_stop = stop.clone();
    let cb_wake = wake.clone();
    let mut watcher =
        crate::dir_watch::DirWatcher::new(move |event: notify::Result<notify::Event>| {
            if cb_stop.load(Ordering::Acquire) {
                return;
            }
            match event {
                Ok(event) => {
                    if !should_wake_watcher_for_event_kind(event.kind) {
                        return;
                    }
                    if !event.need_rescan()
                        && !event.paths.is_empty()
                        && !event
                            .paths
                            .iter()
                            .any(|path| path == &watched || path == &watched_parent)
                    {
                        return;
                    }
                    cb_wake.notify_one();
                }
                Err(_) => {
                    cb_wake.notify_one();
                }
            }
        })
        .with_context(|| format!("Creating live-sync watcher for {}", canonical.display()))?;
    watcher
        .watch(&parent, RecursiveMode::NonRecursive)
        .with_context(|| format!("Watching parent directory {}", parent.display()))?;

    let still_active_before = {
        let reader = core.state.reader.lock();
        get_share(&reader, &share.id)?
            .is_some_and(|latest| latest.state == ShareState::Active && latest.live_sync)
    };
    if !still_active_before {
        core.state.shares.stop_watcher(&share.id);
        return Ok(());
    }

    let replaced = core.state.shares.watchers.lock().insert(
        share.id.clone(),
        ActiveWatcher {
            _watcher: watcher,
            thread_id: share.thread_id.clone(),
            target_kind: share.target_kind,
            target_ref: share.target_ref.clone(),
            stop: stop.clone(),
            wake: wake.clone(),
        },
    );
    drop(replaced);

    let still_active_after = {
        let reader = core.state.reader.lock();
        get_share(&reader, &share.id)?
            .is_some_and(|latest| latest.state == ShareState::Active && latest.live_sync)
    };
    if !still_active_after {
        core.state.shares.stop_watcher(&share.id);
        return Ok(());
    }

    let task_core = core.clone();
    let task_share_id = share.id.clone();
    let task_stop = stop;
    let task_wake = wake;
    core.runtime().spawn(async move {
        if !task_stop.load(Ordering::Acquire)
            && !task_core.state.agent.shutting_down()
            && let Err(error) =
                sync_live_share_with_stop(&task_core, &task_share_id, Some(&task_stop)).await
        {
            debug!(
                share_id = %task_share_id,
                error = %format!("{error:#}"),
                "initial live-sync reconcile did not complete"
            );
        }
        loop {
            if task_stop.load(Ordering::Acquire) || task_core.state.agent.shutting_down() {
                break;
            }
            task_wake.notified().await;
            if task_stop.load(Ordering::Acquire) || task_core.state.agent.shutting_down() {
                break;
            }
            loop {
                let debounce = task_core.state.shares.debounce();
                tokio::select! {
                    () = tokio::time::sleep(debounce) => break,
                    () = task_wake.notified() => {
                        if task_stop.load(Ordering::Acquire) || task_core.state.agent.shutting_down() {
                            return;
                        }
                    }
                }
            }
            if task_stop.load(Ordering::Acquire) || task_core.state.agent.shutting_down() {
                break;
            }
            if let Err(error) =
                sync_live_share_with_stop(&task_core, &task_share_id, Some(&task_stop)).await
            {
                debug!(
                    share_id = %task_share_id,
                    error = %format!("{error:#}"),
                    "live-sync update did not complete"
                );
            }
        }
    });

    Ok(())
}

async fn row_preflight_target(core: &Core, row: &ShareRecord) -> (String, Option<String>) {
    if row.target_kind != ShareTargetKind::File {
        return (row.target_ref.clone(), None);
    }
    if let Some(ref explicit_cwd) = row.resolution_cwd
        && !explicit_cwd.is_empty()
    {
        return (row.target_ref.clone(), Some(explicit_cwd.clone()));
    }
    let thread_cwd = if let Some(tid) = row.thread_id.as_deref().filter(|s| !s.is_empty()) {
        let reader = core.state.reader.lock();
        reader
            .find_thread(tid)
            .ok()
            .flatten()
            .filter(|t| !t.cwd.is_empty())
            .map(|t| t.cwd)
    } else {
        None
    };
    if let (Some(tcwd), Some(canon)) = (thread_cwd, row.canonical_path.clone()) {
        let in_thread_ws = tokio::task::spawn_blocking(move || {
            let thread_cwd_canon = std::fs::canonicalize(&tcwd)
                .map(river_pilot_installer::ipc::strip_windows_verbatim)
                .unwrap_or_else(|_| PathBuf::from(&tcwd));
            Path::new(&canon).starts_with(&thread_cwd_canon)
        })
        .await
        .unwrap_or(false);
        if in_thread_ws {
            return (row.target_ref.clone(), None);
        }
    }
    let target = row
        .canonical_path
        .as_deref()
        .unwrap_or(&row.target_ref)
        .to_owned();
    let cwd = Path::new(&target)
        .parent()
        .and_then(|p| p.to_str())
        .map(str::to_owned);
    (target, cwd)
}

/// Persists a `pending_revoke` tombstone for an in-flight upload whose share row
/// was revoked, purged, trashed, fenced, or privacy-blocked before commit (or
/// errored with uncertain remote outcome), clearing `upload_in_flight` and
/// advancing `revoke_generation`.
fn persist_late_upload_revoke_conn(
    store: &Store,
    base: &ShareRecord,
    remote_id: Option<&str>,
    remote_url: &str,
    updated_at: &str,
) -> Result<ShareRecord> {
    let existing = get_share(store, &base.id)?;
    let next_gen = existing
        .as_ref()
        .map_or(base.revoke_generation, |r| r.revoke_generation)
        .saturating_add(1);
    let prior_ms = existing
        .as_ref()
        .and_then(|r| parse_utc_ms(&r.updated_at))
        .into_iter()
        .chain(parse_utc_ms(&base.updated_at))
        .max()
        .unwrap_or(0);
    let tombstone = ShareRecord {
        id: base.id.clone(),
        host: base.host.clone(),
        thread_id: base.thread_id.clone(),
        provider: base.provider.clone(),
        source_key: base.source_key.clone(),
        target_kind: base.target_kind,
        target_ref: base.target_ref.clone(),
        canonical_path: base.canonical_path.clone(),
        resolution_cwd: base.resolution_cwd.clone(),
        title: base.title.clone(),
        remote_id: remote_id
            .map(str::to_owned)
            .or_else(|| existing.as_ref().and_then(|r| r.remote_id.clone()))
            .or_else(|| base.remote_id.clone()),
        url: if remote_url.is_empty() {
            base.url.clone()
        } else {
            remote_url.to_owned()
        },
        audience_kind: base.audience_kind,
        audience_label: base.audience_label.clone(),
        audience_emails: base.audience_emails.clone(),
        live_sync: false,
        revision: base.revision,
        sha256: base.sha256.clone(),
        state: ShareState::PendingRevoke,
        revoked_at_ms: existing
            .and_then(|r| r.revoked_at_ms)
            .or(base.revoked_at_ms)
            .or_else(|| Some(monotonic_now_ms().max(prior_ms))),
        revoke_generation: next_gen,
        upload_in_flight: false,
        audience_change_in_flight: false,
        updated_at: updated_at.to_owned(),
        upload_uncertain: true,
        confirmed_paths: base.confirmed_paths.clone(),
        edit_waits: false,
        images: base.images.clone(),
        sent_sha256: base.sent_sha256.clone(),
        had_images: base.had_images,
    };
    upsert_share_conn(&store.conn, &tombstone)?;
    crate::store::sync_flag_schema_version_conn(&store.conn)?;
    Ok(tombstone)
}

/// Handles an `Err` returned from `provider.publish` or `provider.update` after
/// `upload_in_flight = 1` was persisted: because the remote server may have
/// committed before the transport error, if this was a new publish, an
/// audience-changing update (`audience_changed` or `audience_change_in_flight`),
/// or the row became `PendingRevoke`/`Revoked`/purged (or thread/artifact/
/// watermark/fence changed), persists/reopens `pending_revoke` with incremented
/// `revoke_generation` and triggers remote revocation; otherwise clears
/// `upload_in_flight = 0`.
/// Returns `Ok(true)` if the share was transitioned to `pending_revoke` (so
enum UploadErrorSettlement {
    KeptActive,
    PendingRevoke,
    RemoteGone,
}

struct UploadErrorContext {
    is_new_publish: bool,
    audience_changed: bool,
    new_uncertain_upload: bool,
    had_prior_uncertain: bool,
    remote_gone: bool,
    /// `images_json` from before the upload, which still holds if nothing was sent.
    images_json: String,
}

/// Settles an error returned by `provider.publish` or `provider.update`.
/// Returns `Ok(true)` if the share was transitioned to `pending_revoke` or
/// `revoked` (so callers do not schedule transient live-sync retries), or
/// `Ok(false)` when the share remains active after a transient upload failure.
fn settle_uncertain_upload_error(
    core: &Core,
    base: &ShareRecord,
    start_watermark: PrivacyWatermark,
    ctx: UploadErrorContext,
) -> Result<bool> {
    let grace_ms = core.state.shares.uncertain_upload_grace_ms();
    let updated_at = crate::store::utc_now();
    let s = &core.state.shares;
    let remote_gone = ctx.remote_gone && !ctx.is_new_publish;
    if ctx.new_uncertain_upload || remote_gone {
        s.grace_deadline_for_generation(&base.id, base.revoke_generation, grace_ms, true);
    }
    let (settlement, committed_gen) = {
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.atomically("settle_uncertain_upload_error", |store| {
                let current = get_share(store, &base.id)?;
                let thread_blocked = match base.thread_id.as_deref() {
                    Some(tid) => match store.find_thread(tid)? {
                        Some(t) => t.deleted || is_thread_blocked_for_sharing(&t),
                        None => true,
                    },
                    None => false,
                };
                let artifact_gone = is_target_artifact_unavailable(
                    store,
                    base.target_kind,
                    &base.target_ref,
                    base.thread_id.as_deref(),
                )?;
                let watermark_moved = privacy_watermark_moved_since(core, store, start_watermark)?;
                let privacy_or_gone = thread_blocked
                    || artifact_gone
                    || watermark_moved
                    || is_history_deletion_fenced(core);
                if remote_gone
                    && !ctx.had_prior_uncertain
                    && !privacy_or_gone
                    && current
                        .as_ref()
                        .is_some_and(|r| r.state == ShareState::Active)
                {
                    let revoked_at = monotonic_now_ms();
                    store.conn.execute(
                        "UPDATE artifact_shares
                         SET state = 'revoked', live_sync = 0, remote_id = NULL, url = '',
                             upload_in_flight = 0, audience_change_in_flight = 0,
                             upload_uncertain = 0, revoked_at_ms = coalesce(revoked_at_ms, ?2),
                             updated_at = max(updated_at, ?3)
                         WHERE id = ?1 AND state = 'active'",
                        params![base.id, revoked_at, updated_at],
                    )?;
                    crate::store::sync_flag_schema_version_conn(&store.conn)?;
                    return Ok((UploadErrorSettlement::RemoteGone, base.revoke_generation));
                }
                let uncertain_audience = ctx.audience_changed
                    || base.audience_change_in_flight
                    || current
                        .as_ref()
                        .is_some_and(|r| r.audience_change_in_flight);
                let row_unusable = ctx.is_new_publish
                    || uncertain_audience
                    || current
                        .as_ref()
                        .is_none_or(|r| r.state != ShareState::Active);
                if row_unusable || privacy_or_gone || remote_gone {
                    let tombstone =
                        persist_late_upload_revoke_conn(store, base, None, "", &updated_at)?;
                    return Ok((
                        UploadErrorSettlement::PendingRevoke,
                        tombstone.revoke_generation,
                    ));
                }
                store.conn.execute(
                    "UPDATE artifact_shares
                     SET upload_in_flight = 0,
                         audience_change_in_flight = 0,
                         upload_uncertain = CASE WHEN ?3 != 0 THEN 1 ELSE ?4 END,
                         images_json = CASE WHEN ?3 != 0 THEN images_json ELSE ?5 END,
                         updated_at = max(updated_at, ?2)
                     WHERE id = ?1",
                    params![
                        base.id,
                        updated_at,
                        i64::from(ctx.new_uncertain_upload),
                        i64::from(ctx.had_prior_uncertain),
                        ctx.images_json,
                    ],
                )?;
                crate::store::sync_flag_schema_version_conn(&store.conn)?;
                Ok((
                    UploadErrorSettlement::KeptActive,
                    current.map_or(base.revoke_generation, |r| r.revoke_generation),
                ))
            })
        })?
    };
    match settlement {
        UploadErrorSettlement::RemoteGone => {
            s.stop_watcher(&base.id);
            s.grace_monotonic_deadlines.lock().remove(&base.id);
            s.parked_revokes.lock().remove(&base.id);
            emit_changed(core, base.thread_id.as_deref(), &base.id);
            info!(
                share_id = %base.id,
                provider = %base.provider,
                reason = "link removed at the provider",
                "marked share revoked after provider reported remote gone"
            );
            Ok(true)
        }
        UploadErrorSettlement::PendingRevoke => {
            s.grace_deadline_for_generation(&base.id, committed_gen, grace_ms, true);
            s.stop_watcher(&base.id);
            s.parked_revokes.lock().remove(&base.id);
            emit_changed(core, base.thread_id.as_deref(), &base.id);
            spawn_pending_revoke_worker(core, base.id.clone());
            Ok(true)
        }
        UploadErrorSettlement::KeptActive => {
            if ctx.new_uncertain_upload {
                s.grace_deadline_for_generation(&base.id, committed_gen, grace_ms, true);
            }
            Ok(false)
        }
    }
}

fn sanitize_live_sync_error(raw: &str) -> String {
    let collapsed: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return "Provider temporarily unavailable".to_owned();
    }
    const MAX_CHARS: usize = 120;
    if collapsed.chars().count() <= MAX_CHARS {
        return collapsed;
    }
    let truncated: String = collapsed.chars().take(MAX_CHARS - 1).collect();
    format!("{truncated}…")
}

/// Schedules a bounded per-share retry timer (`2s, 5s, 15s, 30s, 60s`) after a
/// transient provider error, or after `remaining + 1s` at the same
/// `retry_attempt` when fenced by uncertain-upload grace. Pauses live sync once
/// all 5 transient retries are exhausted.
fn schedule_live_sync_retry(
    core: &Core,
    row: &ShareRecord,
    retry_attempt: usize,
    reason: &str,
    grace_remaining: Option<Duration>,
) {
    if core.state.agent.shutting_down() || is_history_deletion_fenced(core) {
        return;
    }
    let (delay, next_attempt) = match grace_remaining {
        Some(remaining) => {
            #[cfg(test)]
            let slack = core
                .state
                .shares
                .live_sync_retry_timing
                .lock()
                .as_ref()
                .map_or(Duration::from_secs(1), |(_, slack)| *slack);
            #[cfg(not(test))]
            let slack = Duration::from_secs(1);
            (remaining.saturating_add(slack), retry_attempt)
        }
        None => {
            #[cfg(test)]
            let retry_delay = core
                .state
                .shares
                .live_sync_retry_timing
                .lock()
                .as_ref()
                .map_or_else(
                    || LIVE_SYNC_RETRY_DELAYS.get(retry_attempt).copied(),
                    |(delays, _)| delays.get(retry_attempt).copied(),
                );
            #[cfg(not(test))]
            let retry_delay = LIVE_SYNC_RETRY_DELAYS.get(retry_attempt).copied();
            let Some(delay) = retry_delay else {
                let sanitized = sanitize_live_sync_error(reason);
                core.state
                    .shares
                    .live_sync_paused
                    .lock()
                    .insert(row.id.clone(), sanitized);
                emit_changed(core, row.thread_id.as_deref(), &row.id);
                return;
            };
            (delay, retry_attempt + 1)
        }
    };
    let cancel = Arc::new(AtomicBool::new(false));
    #[cfg(test)]
    let wake = Arc::new(Notify::new());
    {
        let mut retries = core.state.shares.live_sync_retries.lock();
        if let Some(prev) = retries.insert(
            row.id.clone(),
            LiveSyncRetryEntry {
                thread_id: row.thread_id.clone(),
                target_kind: row.target_kind,
                target_ref: row.target_ref.clone(),
                cancel: cancel.clone(),
                #[cfg(test)]
                scheduled_delay: delay,
                #[cfg(test)]
                wake: wake.clone(),
            },
        ) {
            prev.cancel.store(true, Ordering::Release);
        }
    }
    #[cfg(test)]
    if grace_remaining.is_some() {
        core.state
            .shares
            .grace_fenced_live_sync_reschedules
            .fetch_add(1, Ordering::SeqCst);
    }
    let worker = core.clone();
    let share_id = row.id.clone();
    core.runtime().spawn(async move {
        #[cfg(test)]
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = wake.notified() => {}
        }
        #[cfg(not(test))]
        tokio::time::sleep(delay).await;
        if cancel.load(Ordering::Acquire)
            || worker.state.agent.shutting_down()
            || is_history_deletion_fenced(&worker)
        {
            return;
        }
        {
            let mut retries = worker.state.shares.live_sync_retries.lock();
            if retries
                .get(&share_id)
                .is_some_and(|entry| Arc::ptr_eq(&entry.cancel, &cancel))
            {
                retries.remove(&share_id);
            }
        }
        if let Err(error) = sync_live_share_attempt(&worker, &share_id, None, next_attempt).await {
            debug!(
                share_id = %share_id,
                retry_attempt = next_attempt,
                error = %format!("{error:#}"),
                "bounded live-sync retry did not complete"
            );
        }
    });
}

/// Called when provider availability changes (for example after completing a
/// provider sign-in): fast-exits with zero SQLite locking when there are no
/// parked revokes and no retrying/paused live-sync shares; otherwise unparks
/// revokes, re-attempts file-watcher arming for unwatched live-synced `File`
/// shares (preserving `WATCHER_UNAVAILABLE_REASON` if arming still fails), and
/// reconciles retrying/paused live-sync shares.
pub fn notify_providers_changed(core: &Core) {
    if core.state.agent.shutting_down() || is_history_deletion_fenced(core) {
        return;
    }
    // Mark in-flight revoke workers dirty before reading/clearing `parked_revokes`.
    // Workers insert into `parked_revokes` first and then inspect `dirty` before
    // leaving `in_flight_revokes`, so this opposite order guarantees no provider
    // change can slip between parking and worker exit.
    for state in core.state.shares.in_flight_revokes.lock().values_mut() {
        state.dirty = true;
        state.wake.notify_one();
    }
    let had_parked = {
        let mut parked = core.state.shares.parked_revokes.lock();
        let non_empty = !parked.is_empty();
        parked.clear();
        non_empty
    };
    let retry_ids: Vec<String> = {
        let mut retries = core.state.shares.live_sync_retries.lock();
        retries
            .drain()
            .map(|(id, entry)| {
                entry.cancel.store(true, Ordering::Release);
                id
            })
            .collect()
    };
    let (provider_paused_ids, watcher_paused_ids): (Vec<String>, Vec<String>) = {
        let mut paused = core.state.shares.live_sync_paused.lock();
        let mut provider_ids = Vec::new();
        let mut watcher_ids = Vec::new();
        for (id, reason) in paused.iter() {
            if reason == WATCHER_UNAVAILABLE_REASON {
                watcher_ids.push(id.clone());
            } else {
                provider_ids.push(id.clone());
            }
        }
        for id in &provider_ids {
            paused.remove(id);
        }
        (provider_ids, watcher_ids)
    };

    if !had_parked
        && retry_ids.is_empty()
        && provider_paused_ids.is_empty()
        && watcher_paused_ids.is_empty()
    {
        return;
    }

    if had_parked {
        kick_pending_revokes(core, None);
    }

    let mut to_reconcile: HashSet<String> = HashSet::new();
    to_reconcile.extend(retry_ids);
    to_reconcile.extend(provider_paused_ids);
    to_reconcile.extend(watcher_paused_ids);

    // Snapshot candidate rows briefly under `reader.lock()`, DROP the lock, then
    // re-attempt watcher arming for any unwatched active live-synced `File` shares
    // before scheduling content reconciliation.
    let candidate_rows: Vec<ShareRecord> = {
        let reader = core.state.reader.lock();
        to_reconcile
            .iter()
            .filter_map(|id| get_share(&reader, id).ok().flatten())
            .collect()
    };
    for share in candidate_rows {
        if share.state == ShareState::Active
            && share.live_sync
            && share.target_kind == ShareTargetKind::File
            && !core.state.shares.is_watching(&share.id)
        {
            if arm_file_watcher_or_pause(core, &share) {
                emit_changed(core, share.thread_id.as_deref(), &share.id);
                // `start_file_watcher` already triggered an initial reconcile pass.
                to_reconcile.remove(&share.id);
            } else {
                // Keep `WATCHER_UNAVAILABLE_REASON` set; still reconcile missed edits below.
            }
        }
    }

    for share_id in to_reconcile {
        schedule_live_reconcile(core, share_id);
    }
}

enum FileStability {
    Stable,
    Changed,
    Stopped,
}

fn file_matches_stability_stamp(canonical: &Path, expected: &FileStabilityStamp) -> bool {
    let Ok(meta) = fs_err::symlink_metadata(canonical) else {
        return false;
    };
    if is_reparse_or_symlink(&meta) || !meta.file_type().is_file() {
        return false;
    }
    FileStabilityStamp::from_metadata(&meta) == *expected
}

async fn confirm_file_stable(
    core: &Core,
    canonical: &Path,
    read_stamp: &FileStabilityStamp,
    settle: Duration,
    stop: Option<&AtomicBool>,
) -> FileStability {
    if core.state.agent.shutting_down() || stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return FileStability::Stopped;
    }
    if !settle.is_zero() {
        tokio::time::sleep(settle).await;
    }
    if core.state.agent.shutting_down() || stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return FileStability::Stopped;
    }
    #[cfg(test)]
    pass_gate_hook(&core.state.shares.before_live_sync_stability_recheck_hook).await;
    if core.state.agent.shutting_down() || stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return FileStability::Stopped;
    }
    let path = canonical.to_path_buf();
    let expected = read_stamp.clone();
    match tokio::task::spawn_blocking(move || file_matches_stability_stamp(&path, &expected)).await
    {
        Ok(true) => FileStability::Stable,
        Ok(false) | Err(_) => FileStability::Changed,
    }
}

/// Runs one per-`source_key` serialized live-sync check and update for `share_id`.
pub(crate) async fn sync_live_share(core: &Core, share_id: &str) -> Result<bool> {
    sync_live_share_with_stop(core, share_id, None).await
}

async fn sync_live_share_with_stop(
    core: &Core,
    share_id: &str,
    stop: Option<&AtomicBool>,
) -> Result<bool> {
    core.state.shares.cancel_live_sync_retry(share_id);
    core.state.shares.clear_provider_live_sync_paused(share_id);
    sync_live_share_attempt(core, share_id, stop, 0).await
}

async fn sync_live_share_attempt(
    core: &Core,
    share_id: &str,
    stop: Option<&AtomicBool>,
    retry_attempt: usize,
) -> Result<bool> {
    if is_history_deletion_fenced(core) || stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return Ok(false);
    }
    let Some(initial_row) = ({
        let reader = core.state.reader.lock();
        get_share(&reader, share_id)?
    }) else {
        core.state.shares.stop_watcher(share_id);
        return Ok(false);
    };
    let source_lock = core.state.shares.source_lock(&initial_row.source_key);
    let serial_guard = source_lock.lock_owned().await;

    if is_history_deletion_fenced(core) || stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return Ok(false);
    }
    let Some(row) = ({
        let reader = core.state.reader.lock();
        get_share(&reader, share_id)?
    }) else {
        core.state.shares.stop_watcher(share_id);
        return Ok(false);
    };
    if row.state != ShareState::Active || !row.live_sync {
        core.state.shares.stop_watcher(share_id);
        return Ok(false);
    }

    let (target_ref, cwd) = row_preflight_target(core, &row).await;

    #[cfg(test)]
    pass_gate_hook(&core.state.shares.before_live_sync_preflight_hook).await;

    let row_provider = find_provider(core, Some(&row.provider)).ok();
    let mut preflight = None;
    let backoff = |attempt: usize| {
        let debounce = core.state.shares.debounce();
        let longest = Duration::from_millis(500);
        debounce.saturating_mul((attempt + 1) as u32).min(longest)
    };
    for attempt in 0..=LIVE_SYNC_TRANSIENT_RETRIES {
        match preflight_share_classified(
            core,
            ShareCaller::LocalUser,
            row.thread_id.as_deref(),
            row.target_kind,
            &target_ref,
            cwd.as_deref(),
            Some(&row.title),
            row.canonical_path.as_deref().map(Path::new),
            image_rules(row_provider.as_deref(), row.images.as_ref()),
        )
        .await
        {
            Ok(ok) => {
                if ok.sha256 != row.sha256
                    && row.target_kind == ShareTargetKind::File
                    && let (Some(canonical), Some(read_stamp)) =
                        (ok.canonical_path.as_deref(), ok.file_stamp.as_ref())
                {
                    let settle =
                        core.state.shares.debounce().min(
                            LIVE_SYNC_FILE_STABILITY_WINDOW.saturating_mul((attempt + 1) as u32),
                        );
                    match confirm_file_stable(core, canonical, read_stamp, settle, stop).await {
                        FileStability::Stable => {}
                        FileStability::Stopped => return Ok(false),
                        FileStability::Changed => {
                            if attempt == LIVE_SYNC_TRANSIENT_RETRIES
                                || core.state.agent.shutting_down()
                                || stop.is_some_and(|s| s.load(Ordering::Acquire))
                            {
                                debug!(
                                    share_id = %row.id,
                                    "live-sync file kept changing across stability retries; deferring upload"
                                );
                                return Ok(false);
                            }
                            let still_active = {
                                let reader = core.state.reader.lock();
                                get_share(&reader, share_id)?
                                    .is_some_and(|r| r.state == ShareState::Active && r.live_sync)
                            };
                            if !still_active {
                                core.state.shares.stop_watcher(share_id);
                                return Ok(false);
                            }
                            continue;
                        }
                    }
                }
                // A program may be writing a picture the user approved. Sent now, the
                // link would lose it and they would be asked again.
                if attempt < LIVE_SYNC_TRANSIENT_RETRIES
                    && ok.may_miss_a_picture(row.images.as_ref())
                {
                    let is_stopping = || {
                        core.state.agent.shutting_down()
                            || stop.is_some_and(|s| s.load(Ordering::Acquire))
                    };
                    if !is_stopping() {
                        tokio::time::sleep(backoff(attempt)).await;
                    }
                    // The next start sends what is not sent now.
                    if is_stopping() {
                        return Ok(false);
                    }
                    continue;
                }
                preflight = Some(ok);
                break;
            }
            Err(err) if err.is_security_or_privacy() => {
                let err = err.into_anyhow();
                warn!(
                    share_id = %row.id,
                    "live-sync preflight security/privacy refusal ({}); stopping sync and auto-revoking share",
                    err
                );
                if mark_active_share_pending_revoke(core, &row.id)? {
                    spawn_pending_revoke_worker(core, row.id);
                }
                return Ok(false);
            }
            Err(PreflightError::CallerUnauthorized(_)) => return Ok(false),
            Err(PreflightError::Transient(err)) => {
                if attempt == LIVE_SYNC_TRANSIENT_RETRIES
                    || core.state.agent.shutting_down()
                    || stop.is_some_and(|s| s.load(Ordering::Acquire))
                {
                    debug!(
                        share_id = %row.id,
                        error = %format!("{err:#}"),
                        "transient live-sync preflight error persisted after retries; preserving share"
                    );
                    return Ok(false);
                }
                tokio::time::sleep(backoff(attempt)).await;
                if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
                    return Ok(false);
                }
                let still_active = {
                    let reader = core.state.reader.lock();
                    get_share(&reader, share_id)?
                        .is_some_and(|r| r.state == ShareState::Active && r.live_sync)
                };
                if !still_active {
                    core.state.shares.stop_watcher(share_id);
                    return Ok(false);
                }
            }
            Err(PreflightError::SecurityOrPrivacy(_)) => unreachable!(),
        }
    }
    let Some(preflight) = preflight else {
        return Ok(false);
    };

    // A picture can change without the document. Nothing watches for that: the
    // user has to look at a new one first, and the Share box, which reads them
    // all when it opens, asks for that.
    let are_images_chosen = are_images_chosen(&preflight, None, row.images.as_ref());
    if preflight.is_in(&row) && are_images_chosen {
        core.state.shares.cancel_live_sync_retry(share_id);
        if core.state.shares.clear_provider_live_sync_paused(share_id) {
            emit_changed(core, row.thread_id.as_deref(), share_id);
        }
        return Ok(false);
    }
    let waits = !unconfirmed(&preflight, &[&row.confirmed_paths]).is_empty() || !are_images_chosen;
    if waits {
        core.state.store.lock().with_durable_commit(|store| {
            store.conn.execute(
                "UPDATE artifact_shares SET sha256 = ?2, edit_waits = 1
                 WHERE id = ?1 AND state = 'active' AND live_sync = 1",
                params![share_id, preflight.sha256],
            )?;
            Ok(())
        })?;
        core.state.shares.cancel_live_sync_retry(share_id);
        emit_changed(core, row.thread_id.as_deref(), share_id);
        return Ok(false);
    }

    let Ok(provider) = find_provider(core, Some(&row.provider)) else {
        let reason = "Share provider unavailable";
        schedule_live_sync_retry(core, &row, retry_attempt, reason, None);
        return Ok(false);
    };
    match provider.status(core).await {
        ShareProviderStatus::Ready => {}
        ShareProviderStatus::SignInRequired { label, .. } => {
            schedule_live_sync_retry(
                core,
                &row,
                retry_attempt,
                &format!("Sign in to {label}"),
                None,
            );
            return Ok(false);
        }
        ShareProviderStatus::Unconfigured { hint } => {
            let reason = if hint.trim().is_empty() {
                "Provider not configured"
            } else {
                hint.as_str()
            };
            schedule_live_sync_retry(core, &row, retry_attempt, reason, None);
            return Ok(false);
        }
    }

    // Revalidate ALL authorization/privacy invariants AFTER awaiting `provider.status`
    // and durably mark `upload_in_flight = 1` before dispatching `provider.update`.
    let sends_images = !preflight.images.is_empty();
    let pre_dispatch_revision = {
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.atomically("begin_live_sync_upload", |store| {
                if is_history_deletion_fenced(core)
                    || stop.is_some_and(|s| s.load(Ordering::Acquire))
                {
                    return Ok(None);
                }
                let Some(latest) = get_share(store, share_id)? else {
                    return Ok(None);
                };
                if latest.state != ShareState::Active || !latest.live_sync {
                    return Ok(None);
                }
                let thread_blocked = match latest.thread_id.as_deref() {
                    Some(tid) => match store.find_thread(tid)? {
                        Some(t) => t.deleted || is_thread_blocked_for_sharing(&t),
                        None => true,
                    },
                    None => false,
                };
                let artifact_gone = is_target_artifact_unavailable(
                    store,
                    latest.target_kind,
                    &latest.target_ref,
                    latest.thread_id.as_deref(),
                )?;
                let watermark_moved =
                    privacy_watermark_moved_since(core, store, preflight.start_watermark)?;
                if thread_blocked || artifact_gone || watermark_moved {
                    return Ok(None);
                }
                let had_prior_uncertain = latest.upload_uncertain;
                let upload_started_at_ms = monotonic_now_ms_at_least(parse_utc_ms(&latest.updated_at).unwrap_or(0));
                let updated_at = format_utc_ms(upload_started_at_ms);
                store.conn.execute(
                    "UPDATE artifact_shares SET upload_in_flight = 1, upload_uncertain = 1, images_json = ?3, updated_at = max(updated_at, ?2) WHERE id = ?1",
                    params![share_id, updated_at, latest.images_json_in_flight(sends_images)?],
                )?;
                crate::store::sync_flag_schema_version_conn(&store.conn)?;
                Ok(Some((latest.revision, upload_started_at_ms, had_prior_uncertain)))
            })
        })?
    };
    let Some((current_revision, upload_started_at_ms, had_prior_uncertain)) = pre_dispatch_revision
    else {
        let still_active = {
            let reader = core.state.reader.lock();
            get_share(&reader, share_id)?
                .is_some_and(|r| r.state == ShareState::Active && r.live_sync)
        };
        if !still_active {
            core.state.shares.stop_watcher(share_id);
        }
        return Ok(false);
    };

    let next_revision = current_revision.saturating_add(1);
    let kept_images = row.images_json()?;
    let had_images = row.had_images || sends_images;
    let upload = ShareUpload {
        share_id: row.id.clone(),
        remote_id: row.remote_id.clone(),
        source_key: row.source_key.clone(),
        target_kind: row.target_kind,
        title: preflight.title.clone(),
        filename: preflight.filename.clone(),
        content_type: preflight.content_type.clone(),
        bytes: preflight.bytes,
        sha256: preflight.upload_sha256.clone(),
        images: preflight.images,
        image_slots: preflight.image_slots,
        had_images: row.had_images,
        audience_kind: row.audience_kind,
        audience_emails: row.audience_emails.clone(),
        live_sync: row.live_sync,
        revision: next_revision,
        upload_started_at_ms,
        workspace_path: preflight.workspace_path,
    };

    // Run provider upload + full post-upload commit/reconciliation inside a detached
    // task owning `serial_guard` so caller cancellation never drops cleanup ownership.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task_core = core.clone();
    let task_share_id = share_id.to_owned();
    let task_sha256 = preflight.sha256;
    let shown = |choices: ImageChoices| choices.still_shown(&preflight.pictures);
    let task_images = row.images.clone().map(shown);
    let task_sent = preflight.upload_sha256;
    let task_paths = preflight.local_paths;
    let start_watermark = preflight.start_watermark;
    core.runtime().spawn(async move {
        let _serial_guard = serial_guard;
        let outcome = async move {
            let remote = match provider.update(&task_core, upload).await {
                Ok(remote) => remote,
                Err(err) => {
                    let grace_remaining = err
                        .downcast_ref::<UploadGraceActiveError>()
                        .map(|e| e.remaining);
                    let new_uncertain =
                        grace_remaining.is_none() && err.downcast_ref::<PreUploadError>().is_none();
                    let settled_off = settle_uncertain_upload_error(
                        &task_core,
                        &row,
                        start_watermark,
                        UploadErrorContext {
                            is_new_publish: false,
                            audience_changed: false,
                            new_uncertain_upload: new_uncertain,
                            had_prior_uncertain,
                            remote_gone: is_remote_gone_error(&err),
                            images_json: kept_images,
                        },
                    )
                    .unwrap_or(true);
                    if !settled_off {
                        let reason = format!("{err:#}");
                        schedule_live_sync_retry(
                            &task_core,
                            &row,
                            retry_attempt,
                            &reason,
                            grace_remaining,
                        );
                    }
                    return Err(err);
                }
            };
            let updated_at = crate::store::utc_now();

            let revoked_mid_flight = {
                let mut store = task_core.state.store.lock();
                store.with_durable_commit(|store| {
                    store.atomically("commit_live_sync_update", |store| {
                        let latest = get_share(store, &task_share_id)?;
                        let thread_blocked = match row.thread_id.as_deref() {
                            Some(tid) => match store.find_thread(tid)? {
                                Some(t) => t.deleted || is_thread_blocked_for_sharing(&t),
                                None => true,
                            },
                            None => false,
                        };
                        let artifact_gone = is_target_artifact_unavailable(
                            store,
                            row.target_kind,
                            &row.target_ref,
                            row.thread_id.as_deref(),
                        )?;
                        let watermark_moved =
                            privacy_watermark_moved_since(&task_core, store, start_watermark)?;
                        let row_unusable = latest
                            .as_ref()
                            .is_none_or(|r| r.state != ShareState::Active);
                        if row_unusable
                            || thread_blocked
                            || artifact_gone
                            || watermark_moved
                            || is_history_deletion_fenced(&task_core)
                        {
                            persist_late_upload_revoke_conn(
                                store,
                                &row,
                                Some(&remote.remote_id),
                                &remote.url,
                                &updated_at,
                            )?;
                            return Ok(true);
                        }
                        let latest = latest.expect("checked active");
                        let new_url = if remote.url.is_empty() {
                            latest.url.clone()
                        } else {
                            remote.url.clone()
                        };
                        let new_rev = remote.revision.unwrap_or(next_revision);
                        let new_audience_label = remote
                            .audience_label
                            .clone()
                            .unwrap_or(latest.audience_label);
                        store.conn.execute(
                            "UPDATE artifact_shares
                             SET remote_id = ?2,
                                 url = ?3,
                                 audience_label = ?4,
                                 revision = ?5,
                                 sha256 = ?6,
                                 confirmed_paths = ?9,
                                 images_json = ?10,
                                 edit_waits = 0,
                                 upload_in_flight = 0,
                                 audience_change_in_flight = 0,
                                 upload_uncertain = CASE WHEN ?8 != 0 THEN upload_uncertain ELSE 0 END,
                                 updated_at = max(updated_at, ?7)
                             WHERE id = ?1",
                            params![
                                task_share_id,
                                remote.remote_id,
                                new_url,
                                new_audience_label,
                                i64::try_from(new_rev).unwrap_or(i64::MAX),
                                task_sha256,
                                updated_at,
                                i64::from(had_prior_uncertain),
                                serde_json::to_string(&task_paths)?,
                                images_json(task_images.as_ref(), &task_sent, new_rev, had_images)?,
                            ],
                        )?;
                        crate::store::sync_flag_schema_version_conn(&store.conn)?;
                        Ok(false)
                    })
                })?
            };

            if revoked_mid_flight {
                task_core.state.shares.stop_watcher(&task_share_id);
                task_core
                    .state
                    .shares
                    .parked_revokes
                    .lock()
                    .remove(&task_share_id);
                spawn_pending_revoke_worker(&task_core, task_share_id.clone());
                emit_changed(&task_core, row.thread_id.as_deref(), &task_share_id);
                return Ok(false);
            }

            task_core
                .state
                .shares
                .cancel_live_sync_retry(&task_share_id);
            task_core
                .state
                .shares
                .clear_provider_live_sync_paused(&task_share_id);
            emit_changed(&task_core, row.thread_id.as_deref(), &task_share_id);
            info!(
                share_id = %task_share_id,
                revision = next_revision,
                "live-synced artifact share"
            );
            Ok(true)
        }
        .await;
        let _ = tx.send(outcome);
    });
    rx.await.context("Live-sync upload task terminated")?
}

/// Hook invoked after a brief or plan revision is saved so any active live-sync
/// share for that artifact immediately re-runs preflight and pushes its update.
pub(crate) fn on_artifact_updated(
    core: &Core,
    thread_id: &str,
    kind: ShareTargetKind,
    artifact_id: &str,
) {
    let share_ids: Vec<String> = {
        let reader = core.state.reader.lock();
        reader
            .conn
            .prepare(
                "SELECT id FROM artifact_shares
                 WHERE target_kind = ?1 AND target_ref = ?2 AND state = 'active' AND live_sync = 1",
            )
            .and_then(|mut stmt| {
                stmt.query_map(params![kind.as_str(), artifact_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
    };
    if share_ids.is_empty() {
        return;
    }
    let worker = core.clone();
    let tid = thread_id.to_owned();
    core.runtime().spawn(async move {
        for share_id in share_ids {
            if let Err(error) = sync_live_share(&worker, &share_id).await {
                debug!(
                    thread_id = %tid,
                    share_id = %share_id,
                    error = %format!("{error:#}"),
                    "live-sync update after artifact revision failed"
                );
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Workflow & Agent Tool Execution
// ---------------------------------------------------------------------------

fn peer_may_access_thread(
    core_host: &str,
    thread: &Thread,
    actor: &Actor,
    policy: &CallPolicy,
) -> bool {
    thread.host == core_host
        && !thread.deleted
        && !is_thread_blocked_for_sharing(thread)
        && policy.allows_thread_flags(actor, &thread.flags)
}

/// Verifies that `thread_id` names an owned, non-deleted, non-blocked thread
/// allowed by `policy` for `actor`, with a uniform refusal (no ID oracle).
fn verify_peer_thread(
    core_host: &str,
    store: &Store,
    thread_id: &str,
    actor: &Actor,
    policy: &CallPolicy,
) -> Result<()> {
    let ok = store
        .find_thread(thread_id)?
        .is_some_and(|t| peer_may_access_thread(core_host, &t, actor, policy));
    ensure!(ok, "Not available on this host");
    Ok(())
}

fn verify_peer_list_targets(
    core_host: &str,
    store: &Store,
    workflow_thread_id: &str,
    explicit_thread_id: Option<&str>,
    actor: &Actor,
    policy: &CallPolicy,
) -> Result<()> {
    if !workflow_thread_id.is_empty() {
        verify_peer_thread(core_host, store, workflow_thread_id, actor, policy)?;
    }
    if let Some(tid) = explicit_thread_id {
        verify_peer_thread(core_host, store, tid, actor, policy)?;
    }
    Ok(())
}

/// Central authorization choke point enforced for local, personal-peer, and
/// agent share operations (`share_list`, `share_create` updating existing rows,
/// `share_update`, `share_set_live_sync`, `share_revoke`, `share_artifact`).
///
/// Unthreaded shares are invisible to peers; peers may only access shares tied
/// to an owned, non-deleted, non-blocked thread allowed by `policy`.
fn authorize_share_for_caller(
    core_host: &str,
    row: &ShareRecord,
    caller: ShareCaller<'_>,
    owner_thread: Option<&Thread>,
) -> Result<()> {
    match caller {
        ShareCaller::LocalUser => Ok(()),
        ShareCaller::Peer { actor, policy } => {
            if row.thread_id.as_deref().is_none_or(str::is_empty)
                || !owner_thread
                    .is_some_and(|t| peer_may_access_thread(core_host, t, actor, policy))
            {
                bail!("Not available on this host");
            }
            Ok(())
        }
        ShareCaller::Agent { caller_thread_id } => {
            let Some(tid) = row.thread_id.as_deref().filter(|s| !s.is_empty()) else {
                bail!("Agents may only access shares belonging to the current thread");
            };
            let Some(thread) = owner_thread else {
                bail!("Share not found");
            };
            if thread.deleted || is_thread_blocked_for_sharing(thread) {
                bail!("Share not found");
            }
            if tid != caller_thread_id {
                bail!("Agents may only access shares belonging to the current thread");
            }
            Ok(())
        }
    }
}

/// Loads and authorizes a share by `id` through [`authorize_share_for_caller`].
async fn load_share_for_caller(
    core: &Core,
    id: &str,
    caller: ShareCaller<'_>,
) -> Result<ShareRecord> {
    let (row, owner_thread) = {
        let reader = core.state.reader.lock();
        let Some(row) = get_share(&reader, id)? else {
            if matches!(caller, ShareCaller::Peer { .. }) {
                bail!("Not available on this host");
            }
            bail!("Share not found");
        };
        let owner_thread = match row.thread_id.as_deref().filter(|s| !s.is_empty()) {
            Some(tid) => reader.find_thread(tid)?,
            None => None,
        };
        (row, owner_thread)
    };
    authorize_share_for_caller(&core.state.host, &row, caller, owner_thread.as_ref())?;
    Ok(row)
}

fn ensure_provider_audience(
    provider: &dyn ShareProvider,
    caps: ShareCapabilities,
    kind: ShareAudienceKind,
) -> Result<()> {
    ensure!(
        provider.supports_audience(kind),
        "Share provider {} does not support audience {}",
        provider.label(),
        kind.as_str()
    );
    ensure!(
        kind != ShareAudienceKind::Emails || caps.supports_email_acl,
        "Share provider {} does not support per-recipient email ACLs",
        provider.label()
    );
    Ok(())
}

fn supported_audiences(
    provider: &dyn ShareProvider,
    default_kind: ShareAudienceKind,
    caps: ShareCapabilities,
) -> Vec<ShareAudienceOption> {
    let opt = |kind| ShareAudienceOption {
        kind,
        label: provider.audience_label(kind, &[]),
    };
    let out: Vec<_> = std::iter::once(default_kind)
        .chain(
            ShareAudienceKind::ALL
                .into_iter()
                .filter(|&k| k != default_kind),
        )
        .filter(|&k| ensure_provider_audience(provider, caps, k).is_ok())
        .map(opt)
        .collect();
    if out.is_empty() {
        vec![opt(default_kind)]
    } else {
        out
    }
}

pub(crate) async fn share_providers_workflow(core: &Core) -> Result<Value> {
    let registered = providers(core);
    let statuses = join_all(registered.iter().map(|provider| provider.status(core))).await;
    let mut out = Vec::with_capacity(registered.len());
    for (provider, status) in registered.into_iter().zip(statuses) {
        let audience_kind = provider.default_audience_kind();
        let audience_label = provider.audience_label(audience_kind, &[]);
        let capabilities = provider.capabilities();
        let supported_audiences =
            supported_audiences(provider.as_ref(), audience_kind, capabilities);
        out.push(ShareProviderInfo {
            id: provider.id().to_owned(),
            label: provider.label().to_owned(),
            audience_kind,
            audience_label,
            supported_audiences,
            capabilities,
            status,
            history_note: provider.history_note().map(str::to_owned),
            revoke_note: provider.revoke_note().map(str::to_owned),
        });
    }
    Ok(json!({ "providers": out }))
}

pub(crate) async fn share_list_workflow(
    core: &Core,
    workflow_thread_id: &str,
    input: &Value,
    caller: ShareCaller<'_>,
    snapshot_withheld: Option<&mut Option<HashSet<String>>>,
) -> Result<Value> {
    let target_kind = match input.get("targetKind").and_then(Value::as_str) {
        Some(raw) if !raw.is_empty() => Some(ShareTargetKind::parse(raw)?),
        _ => None,
    };
    let explicit_thread_id = input
        .get("threadId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let ShareCaller::Peer { actor, policy } = caller
        && let Some(tid) = explicit_thread_id
    {
        let reader = core.state.reader.lock();
        verify_peer_thread(&core.state.host, &reader, tid, actor, policy)?;
    }
    let thread_filter = explicit_thread_id
        .or_else(|| {
            if target_kind == Some(ShareTargetKind::File) {
                None
            } else {
                (!workflow_thread_id.is_empty()).then_some(workflow_thread_id)
            }
        })
        .map(str::to_owned);

    let target_ref = input
        .get("targetRef")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let input_cwd = input
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let include_revoked = input
        .get("includeRevoked")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (canonical_ref, query_cwd) = if target_kind == Some(ShareTargetKind::File)
        && let Some(ref tref) = target_ref
    {
        let fallback_cwd = if input_cwd.is_some() && !matches!(caller, ShareCaller::Peer { .. }) {
            input_cwd.clone()
        } else {
            let cwd_tid = thread_filter
                .as_deref()
                .or_else(|| (!workflow_thread_id.is_empty()).then_some(workflow_thread_id));
            if let Some(tid) = cwd_tid {
                let reader = core.state.reader.lock();
                reader
                    .find_thread(tid)?
                    .filter(|t| !t.cwd.is_empty())
                    .map(|t| t.cwd)
            } else {
                None
            }
        };
        let effective_cwd = fallback_cwd.or_else(|| {
            let expanded = crate::machine::expand_home(tref);
            let path = Path::new(&expanded);
            path.is_absolute()
                .then(|| path.parent().and_then(|p| p.to_str()).map(str::to_owned))
                .flatten()
        });
        let canon = if let Some(ref cwd_str) = effective_cwd {
            let tref_owned = tref.clone();
            let cwd_owned = cwd_str.clone();
            tokio::task::spawn_blocking(move || {
                crate::files::canonicalize_path(&tref_owned, &cwd_owned)
                    .ok()
                    .and_then(|p| p.to_str().map(str::to_owned))
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        (canon, effective_cwd)
    } else {
        (None, None)
    };

    let (records, artifact_snapshots, captured_withheld) = {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let captured = match caller {
            ShareCaller::Peer { actor, policy } => {
                verify_peer_list_targets(
                    &core.state.host,
                    &reader,
                    workflow_thread_id,
                    explicit_thread_id,
                    actor,
                    policy,
                )?;
                Some(crate::session::peer_withheld_threads(&reader, actor, policy)?.0)
            }
            _ => None,
        };
        let rows = list_shares_from_store(
            &reader,
            thread_filter.as_deref(),
            target_kind,
            target_ref.as_deref(),
            canonical_ref.as_deref(),
            query_cwd.as_deref(),
            include_revoked,
        )?;
        let mut owners: HashMap<String, Option<Thread>> = HashMap::new();
        for row in &rows {
            if let Some(tid) = row.thread_id.as_deref().filter(|s| !s.is_empty())
                && !owners.contains_key(tid)
            {
                owners.insert(tid.to_owned(), reader.find_thread(tid)?);
            }
        }
        // Enforce the central authorization choke point BEFORE reading artifacts or hashing files.
        let authorized_rows: Vec<ShareRecord> = rows
            .into_iter()
            .filter(|row| {
                let owner = row
                    .thread_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .and_then(|tid| owners.get(tid))
                    .and_then(|opt| opt.as_ref());
                authorize_share_for_caller(&core.state.host, row, caller, owner).is_ok()
            })
            .collect();
        let mut artifact_map: HashMap<String, Value> = HashMap::new();
        for row in &authorized_rows {
            if row.state == ShareState::Active
                && matches!(
                    row.target_kind,
                    ShareTargetKind::Brief | ShareTargetKind::Plan
                )
                && !artifact_map.contains_key(&row.target_ref)
                && let Ok(val) = reader.plan(&row.target_ref)
                && !val.is_null()
            {
                artifact_map.insert(row.target_ref.clone(), val);
            }
        }
        (authorized_rows, artifact_map, captured)
    };
    if let (Some(slot), Some(w)) = (snapshot_withheld, captured_withheld) {
        *slot = Some(w);
    }

    let core_for_hash = core.clone();
    let mut views = tokio::task::spawn_blocking(move || -> Vec<ShareView> {
        let available = providers(&core_for_hash);
        records
            .into_iter()
            .map(|row| {
                let changed = if row.state == ShareState::Active {
                    let current = match row.target_kind {
                        ShareTargetKind::File => {
                            row.canonical_path.as_deref().and_then(hash_file_off_lock)
                        }
                        ShareTargetKind::Brief | ShareTargetKind::Plan => artifact_snapshots
                            .get(&row.target_ref)
                            .and_then(|artifact| {
                                serialize_artifact_payload(
                                    row.target_kind,
                                    artifact,
                                    Some(&row.title),
                                )
                                .ok()
                            })
                            .map(|serialized| hex::encode(Sha256::digest(&serialized.bytes))),
                    };
                    // A picture that changed is for `share_preview` to find: here all
                    // pictures of all links would be read.
                    row.edit_waits || current.is_some_and(|hash| hash != row.sha256)
                } else {
                    false
                };
                to_share_view(&core_for_hash, &available, row, changed)
            })
            .collect()
    })
    .await
    .context("Joining share list hashing task")?;

    #[cfg(test)]
    pass_gate_hook(&core.state.shares.before_list_revalidate_hook).await;

    // Always revalidate against blocked/private/deleted transitions that occurred while
    // off-lock file hashing ran (even when the peer supports `private` so session
    // withheld-flag checks would not catch the transition, or on unflagged deletions).
    if let ShareCaller::Peer { actor, policy } = caller {
        let reader = core.state.reader.lock();
        verify_peer_list_targets(
            &core.state.host,
            &reader,
            workflow_thread_id,
            explicit_thread_id,
            actor,
            policy,
        )?;
        let mut allowed_cache: HashMap<String, bool> = HashMap::new();
        views.retain_mut(|view| {
            let Ok(Some(current)) = get_share(&reader, &view.id) else {
                return false;
            };
            let Some(tid) = current.thread_id.as_deref().filter(|s| !s.is_empty()) else {
                return false;
            };
            let allowed = *allowed_cache.entry(tid.to_owned()).or_insert_with(|| {
                verify_peer_thread(&core.state.host, &reader, tid, actor, policy).is_ok()
            });
            if allowed {
                view.thread_id = current.thread_id;
            }
            allowed
        });
    }

    Ok(json!({ "shares": views }))
}

async fn preliminary_source_key(
    core: &Core,
    thread_id: Option<&str>,
    target_kind: ShareTargetKind,
    target_ref: &str,
    cwd: Option<&str>,
) -> String {
    if target_kind != ShareTargetKind::File {
        return compute_source_key(&core.state.host, target_kind, target_ref);
    }
    let effective_cwd = match cwd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => Some(c.to_owned()),
        None => match thread_id.filter(|s| !s.is_empty()) {
            Some(tid) => {
                let reader = core.state.reader.lock();
                reader
                    .find_thread(tid)
                    .ok()
                    .flatten()
                    .filter(|t| !t.cwd.is_empty())
                    .map(|t| t.cwd)
            }
            None => None,
        },
    }
    .or_else(|| {
        let expanded = crate::machine::expand_home(target_ref);
        let path = Path::new(&expanded);
        path.is_absolute()
            .then(|| path.parent().and_then(|p| p.to_str()).map(str::to_owned))
            .flatten()
    });
    let identity = if let Some(cwd_str) = effective_cwd {
        let tref = target_ref.to_owned();
        tokio::task::spawn_blocking(move || {
            crate::files::canonicalize_path(&tref, &cwd_str)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| target_ref.to_owned())
    } else {
        target_ref.to_owned()
    };
    compute_source_key(&core.state.host, target_kind, &identity)
}

/// The artifact a share request names, and where `caller` may look for it.
struct ShareTarget<'a> {
    kind: ShareTargetKind,
    target_ref: &'a str,
    thread_id: Option<&'a str>,
    cwd: Option<&'a str>,
}

fn share_target<'a>(
    workflow_thread_id: &'a str,
    input: &'a Value,
    caller: ShareCaller<'a>,
) -> Result<ShareTarget<'a>> {
    let target_kind_raw = input
        .get("targetKind")
        .and_then(Value::as_str)
        .context("targetKind is required")?;
    let kind = ShareTargetKind::parse(target_kind_raw)?;
    let target_ref = input
        .get("targetRef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("targetRef is required")?;
    let (thread_id, cwd) = match caller {
        ShareCaller::Agent { caller_thread_id } => {
            if let Some(requested_tid) = input
                .get("threadId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && requested_tid != caller_thread_id
            {
                bail!("Agents may only share artifacts from the current thread");
            }
            // Pin strictly to `caller_thread_id` and its own workspace root: never
            // trust agent-supplied `threadId` or `cwd`.
            (Some(caller_thread_id), None)
        }
        ShareCaller::Peer { .. } => {
            let wf_tid = (!workflow_thread_id.is_empty()).then_some(workflow_thread_id);
            let inp_tid = input
                .get("threadId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let (Some(wf), Some(inp)) = (wf_tid, inp_tid)
                && wf != inp
            {
                bail!("Conflicting threadId in peer share request");
            }
            let tid = wf_tid
                .or(inp_tid)
                .context("A thread is required for peer artifact sharing")?;
            (Some(tid), None)
        }
        ShareCaller::LocalUser => (
            input
                .get("threadId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| (!workflow_thread_id.is_empty()).then_some(workflow_thread_id)),
            input.get("cwd").and_then(Value::as_str),
        ),
    };
    Ok(ShareTarget {
        kind,
        target_ref,
        thread_id,
        cwd,
    })
}

/// The paths the user confirmed in this request, as they were listed.
fn confirmed_paths(input: &Value) -> Result<BTreeSet<String>> {
    match input.get("confirmedPaths") {
        None | Some(Value::Null) => Ok(BTreeSet::new()),
        Some(paths) => serde_json::from_value(paths.clone()).context("Invalid confirmedPaths"),
    }
}

/// Whether the link of `row` is about to reach people it did not reach when the
/// user decided what it holds.
fn reaches_more(row: &ShareRecord, to: ShareAudienceKind, emails: &[String]) -> bool {
    audience_widens(row.audience_kind, &row.audience_emails, to, emails)
}

/// The paths in the text about to be sent that are in none of `confirmed`.
fn unconfirmed<'a>(
    preflight: &'a PreflightArtifact,
    confirmed: &[&BTreeSet<String>],
) -> Vec<&'a str> {
    let is_new = |path: &&String| !confirmed.iter().any(|known| known.contains(*path));
    let paths = preflight.local_paths.iter().filter(is_new);
    paths.map(String::as_str).collect()
}

/// Fails unless the user has seen every path in the text about to be sent. The
/// computer that holds the document checks this, whoever asks.
fn ensure_paths_confirmed(
    preflight: &PreflightArtifact,
    confirmed: &[&BTreeSet<String>],
    caller: ShareCaller<'_>,
) -> Result<()> {
    let new = unconfirmed(preflight, confirmed).join(", ");
    ensure!(
        new.is_empty(),
        "{}",
        match caller {
            ShareCaller::Agent { .. } => format!(
                "This document names places on the user’s computers: {new}. Take them out, or ask \
                 the user to share it themselves with Share, which lets them decide about each."
            ),
            _ => format!(
                "This document names places on your computers that you haven’t confirmed: {new}. \
                 Open Share again to check them. If it doesn’t list them, update River Pilot."
            ),
        }
    );
    Ok(())
}

/// The pictures a share through `provider` may hold: those the user picked.
fn image_rules(provider: Option<&dyn ShareProvider>, choices: Option<&ImageChoices>) -> ImageRules {
    let max_bytes = provider.and_then(ShareProvider::max_image_bytes);
    let label = provider.map_or("These", ShareProvider::label);
    ImageRules {
        max_bytes: max_bytes.ok_or_else(|| format!("{label} links can’t include images yet.")),
        approved: choices
            .map(|choices| choices.include.clone())
            .unwrap_or_default(),
        thumbnails: false,
    }
}

/// The user's answer to the pictures [`share_preview_workflow`] listed, if
/// `input` carries one. An earlier window sends none.
fn image_choices(input: &Value) -> Result<Option<ImageChoices>> {
    let Some(images) = input.get("images").filter(|images| !images.is_null()) else {
        return Ok(None);
    };
    let choices: ImageChoices = serde_json::from_value(images.clone()).context("Invalid images")?;
    ensure!(
        choices.include.is_disjoint(&choices.leave_out),
        "Invalid images: one is both included and left out"
    );
    Ok(Some(choices))
}

/// Whether the pictures about to be sent are those the user chose, now or for
/// this link before, and they looked at every one it could hold.
fn are_images_chosen(
    preflight: &PreflightArtifact,
    picked: Option<&ImageChoices>,
    known: Option<&ImageChoices>,
) -> bool {
    let is_sent = |sha256: &String| preflight.images.iter().any(|image| image.sha256 == *sha256);
    let Some(choices) = picked.or(known) else {
        return preflight.images.is_empty();
    };
    let mut found = preflight
        .pictures
        .iter()
        .filter_map(|picture| picture.found.as_ref().ok());
    // What is sent is exactly what they include, of what the document shows.
    found.all(|found| {
        choices.decides(&found.sha256)
            && choices.include.contains(&found.sha256) == is_sent(&found.sha256)
    }) && picked.is_none_or(|picked| picked.include.iter().all(is_sent))
}

fn ensure_images_chosen(
    preflight: &PreflightArtifact,
    picked: Option<&ImageChoices>,
    known: Option<&ImageChoices>,
    caller: ShareCaller<'_>,
) -> Result<()> {
    ensure!(
        are_images_chosen(preflight, picked, known),
        match caller {
            ShareCaller::Agent { .. } =>
                "This document shows an image the user has not checked for this link. Ask them to \
                 open Share on it, where they can include it or leave it out.",
            _ =>
                "The images in this document changed since you checked them. Open Share again to \
                 look at them.",
        }
    );
    Ok(())
}

/// The pictures a share describes instead of showing, and why: those that cannot
/// be sent, and for the reason `offered` those that could but are not.
fn images_left_out(pictures: &[Picture], is_sent: impl Fn(&str) -> bool, offered: &str) -> Value {
    pictures
        .iter()
        .filter_map(|Picture { image, found }| {
            let reason = match found {
                Ok(found) if is_sent(&found.sha256) => return None,
                Ok(_) => offered,
                Err(reason) => reason,
            };
            Some(json!({ "name": image.name, "alt": image.alt, "reason": reason }))
        })
        .collect()
}

/// The pictures a share can hold, each once, for the user to pick from.
fn images_to_pick(pictures: &[Picture], choices: Option<&ImageChoices>) -> Vec<Value> {
    let mut seen = HashSet::new();
    pictures
        .iter()
        .filter_map(|picture| Some((&picture.image, picture.found.as_ref().ok()?)))
        .filter(|(_, found)| seen.insert(&found.sha256))
        .map(|(image, found)| {
            let decided = choices.filter(|choices| choices.decides(&found.sha256));
            let picked = match decided {
                Some(choices) => choices.include.contains(&found.sha256),
                None => !found.elsewhere,
            };
            json!({
                "sha256": found.sha256,
                "name": image.name,
                "alt": image.alt,
                "path": found.path,
                "elsewhere": found.elsewhere,
                "sizeBytes": found.size,
                "thumbnail": found.thumbnail,
                "isNew": decided.is_none(),
                "picked": picked,
            })
        })
        .collect()
}

/// Reads what a share would hold and leave out, without uploading anything. Runs
/// the same preflight as [`share_create_workflow`], so it answers only about
/// an artifact `caller` may share.
async fn share_preview_workflow(
    core: &Core,
    workflow_thread_id: &str,
    input: &Value,
    caller: ShareCaller<'_>,
) -> Result<Value> {
    ensure!(
        !is_history_deletion_fenced(core),
        "Sharing is unavailable while local history deletion or reset is in progress"
    );
    let target = share_target(workflow_thread_id, input, caller)?;
    let provider = find_provider(core, input.get("provider").and_then(Value::as_str))?;
    // An earlier window has no way to offer them.
    let can_pick = input
        .get("images")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // A new link asks about everything, also when this document has a link the
    // window does not know of, since the new one can reach more people.
    let link = match input.get("shareId").and_then(Value::as_str) {
        Some(id) => Some(load_share_for_caller(core, id, caller).await?),
        None => None,
    };
    let chosen = link.as_ref().and_then(|row| row.images.as_ref());
    let mut rules = image_rules(Some(provider.as_ref()), chosen);
    rules.thumbnails = can_pick;
    let preflight = preflight_share_classified(
        core,
        caller,
        target.thread_id,
        target.kind,
        target.target_ref,
        target.cwd,
        input.get("title").and_then(Value::as_str),
        None,
        rules,
    )
    .await
    .map_err(PreflightError::into_anyhow)?;
    let source = compute_source_key(&core.state.host, target.kind, &preflight.identity());
    let link = link.filter(|row| {
        let is_its_own = row.provider == provider.id() && row.source_key == source;
        is_its_own && row.state == ShareState::Active
    });
    let is_behind = link.as_ref().is_some_and(|row| !preflight.is_in(row));
    let (known, chosen) = link
        .map(|row| (row.confirmed_paths, row.images))
        .unwrap_or_default();
    Ok(json!({
        "isBehind": is_behind,
        "images": images_to_pick(&preflight.pictures, chosen.as_ref()),
        "leftOut": images_left_out(
            &preflight.pictures,
            // An update from a window that cannot pick keeps what was picked.
            |sha256| can_pick || ImageChoices::includes(chosen.as_ref(), sha256),
            "Update River Pilot to include it.",
        ),
        "paths": preflight.local_paths.difference(&known).collect::<Vec<_>>(),
    }))
}

/// Creates (or updates in place by source key) a share after running full preflight.
/// Preserves `existing.thread_id` when updating an active share from another thread.
pub(crate) async fn share_create_workflow(
    core: &Core,
    workflow_thread_id: &str,
    input: &Value,
    caller: ShareCaller<'_>,
) -> Result<Value> {
    ensure!(
        !is_history_deletion_fenced(core),
        "Sharing is unavailable while local history deletion or reset is in progress"
    );

    let provider_id = input.get("provider").and_then(Value::as_str);
    let ShareTarget {
        kind: target_kind,
        target_ref,
        thread_id,
        cwd,
    } = share_target(workflow_thread_id, input, caller)?;
    let title = input.get("title").and_then(Value::as_str);
    let live_sync = input
        .get("liveSync")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let byo_gens = core.state.shares.byo.snapshot_generations();
    let provider = find_provider(core, provider_id)?;
    let byo_gen = byo_gens.get(provider.id()).copied().unwrap_or(0);
    let caps = provider.capabilities();
    if live_sync && !caps.live_updates {
        bail!(
            "Share provider {} does not support live updates",
            provider.label()
        );
    }

    let audience_kind = match input.get("audienceKind").and_then(Value::as_str) {
        Some(raw) if !raw.is_empty() => ShareAudienceKind::parse(raw)?,
        _ => provider.default_audience_kind(),
    };
    ensure_provider_audience(provider.as_ref(), caps, audience_kind)?;
    let audience_emails: Option<Vec<String>> = input
        .get("audienceEmails")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value(v.clone()).context("Invalid audienceEmails"))
        .transpose()?;
    let audience_emails = normalize_emails(audience_emails)?;
    if audience_kind == ShareAudienceKind::Emails {
        ensure!(
            !audience_emails.is_empty(),
            "At least one recipient email is required when audienceKind is emails"
        );
    }

    let prelim_key = preliminary_source_key(core, thread_id, target_kind, target_ref, cwd).await;
    let prelim_lock = core.state.shares.source_lock(&prelim_key);
    let prelim_guard = prelim_lock.lock_owned().await;

    ensure!(
        !is_history_deletion_fenced(core),
        "Sharing is unavailable while local history deletion or reset is in progress"
    );

    let picked = match caller {
        // An agent wrote this request, so it picks nothing.
        ShareCaller::Agent { .. } => None,
        _ => image_choices(input)?,
    };
    // What to read. Whether it may be sent is decided with the link's own row below.
    let chosen = {
        let reader = core.state.reader.lock();
        find_active_by_source(&reader, provider.id(), &prelim_key)?
            .filter(|row| !reaches_more(row, audience_kind, &audience_emails))
            .and_then(|row| row.images)
    };
    let images = picked.clone().or(chosen);
    let preflight = preflight_share_classified(
        core,
        caller,
        thread_id,
        target_kind,
        target_ref,
        cwd,
        title,
        None,
        image_rules(Some(provider.as_ref()), images.as_ref()),
    )
    .await
    .map_err(PreflightError::into_anyhow)?;
    let keep = |choices: Option<&ImageChoices>| {
        let choices = picked.as_ref().or(choices).cloned();
        choices.map(|choices| choices.still_shown(&preflight.pictures))
    };

    let target_identity = preflight
        .canonical_path
        .as_deref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| preflight.target_ref.clone());
    let source_key = compute_source_key(&core.state.host, target_kind, &target_identity);
    let extra_guard = if source_key != prelim_key {
        let extra_lock = core.state.shares.source_lock(&source_key);
        Some(extra_lock.lock_owned().await)
    } else {
        None
    };
    let confirmed = match caller {
        // An agent wrote this request, so it confirms nothing.
        ShareCaller::Agent { .. } => BTreeSet::new(),
        _ => confirmed_paths(input)?,
    };
    match provider.status(core).await {
        ShareProviderStatus::Ready => {}
        ShareProviderStatus::SignInRequired { label, .. } => {
            bail!("Sign in required for {label} before sharing");
        }
        ShareProviderStatus::Unconfigured { hint } => {
            bail!(
                "Share provider {} is not configured: {hint}",
                provider.label()
            );
        }
    }

    let initial_audience_label = provider.audience_label(audience_kind, &audience_emails);
    let canonical_path_str = preflight
        .canonical_path
        .as_deref()
        .map(|p| p.to_string_lossy().into_owned());

    // Revalidate ALL authorization/privacy invariants AFTER awaiting `provider.status`
    // and durably persist either a `pending_publish` row (`upload_in_flight = 1`) or
    // mark an existing active row `upload_in_flight = 1` (+ `audience_change_in_flight`)
    // before dispatching to the provider.
    let sends_images = !preflight.images.is_empty();
    let mut had_images = false;
    let mut kept_images = String::new();
    let (
        share_id,
        existing_remote_id,
        next_revision,
        is_new_publish,
        audience_changed,
        effective_thread_id,
        base_record,
        upload_started_at_ms,
        had_prior_uncertain,
    ) = {
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.atomically("begin_share_create_upload", |store| {
                ensure!(
                    !is_history_deletion_fenced(core),
                    "Sharing is unavailable while local history deletion or reset is in progress"
                );
                if let Some(tid) = preflight.thread_id.as_deref() {
                    let Some(t) = store.find_thread(tid)? else {
                        bail!("Thread {tid} is unavailable for sharing");
                    };
                    if t.deleted || is_thread_blocked_for_sharing(&t) {
                        bail!("Private or restricted threads cannot be shared");
                    }
                    if let ShareCaller::Peer { actor, policy } = caller {
                        ensure!(store.owns(&t), "Share it from the host that owns it");
                        policy.require_thread_flags(actor, &t.flags)?;
                    }
                }
                if is_target_artifact_unavailable(
                    store,
                    target_kind,
                    &preflight.target_ref,
                    preflight.thread_id.as_deref(),
                )? {
                    bail!("Artifact is trashed or unavailable for sharing");
                }
                if privacy_watermark_moved_since(core, store, preflight.start_watermark)? {
                    bail!("Thread privacy changed while preparing share; retry");
                }
                let byo = &core.state.shares.byo;
                byo.ensure_publish_allowed(provider.id(), byo_gen)?;

                let existing = find_active_by_source(store, provider.id(), &source_key)?;
                match existing {
                    Some(row) => {
                        if matches!(caller, ShareCaller::Peer { .. }) {
                            bail!("Not available on this host");
                        }
                        let orig_thread = match row.thread_id.as_deref().filter(|s| !s.is_empty()) {
                            Some(orig_tid) => {
                                let Some(orig) = store.find_thread(orig_tid)? else {
                                    bail!("Original share thread is unavailable");
                                };
                                if orig.deleted || is_thread_blocked_for_sharing(&orig) {
                                    bail!("Private or restricted threads cannot be shared");
                                }
                                Some(orig)
                            }
                            None => None,
                        };
                        authorize_share_for_caller(
                            &core.state.host,
                            &row,
                            caller,
                            orig_thread.as_ref(),
                        )?;
                        if let ShareCaller::Agent { caller_thread_id } = caller
                            && row.thread_id.as_deref() != Some(caller_thread_id)
                        {
                            bail!("Agents may only update shares belonging to the current thread");
                        }
                        let known = Some(&row)
                            .filter(|row| !reaches_more(row, audience_kind, &audience_emails));
                        let paths = known.map(|row| row.confirmed_paths.clone());
                        ensure_paths_confirmed(
                            &preflight,
                            &[&confirmed, &paths.unwrap_or_default()],
                            caller,
                        )?;
                        let chosen = known.and_then(|row| row.images.as_ref());
                        ensure_images_chosen(&preflight, picked.as_ref(), chosen, caller)?;
                        let images = keep(chosen);
                        let preserved_tid = row
                            .thread_id
                            .clone()
                            .or_else(|| preflight.thread_id.clone());
                        let aud_changed = row.audience_kind != audience_kind
                            || row.audience_emails != audience_emails;
                        let had_prior_uncertain = row.upload_uncertain;
                        let upload_started_at_ms =
                            monotonic_now_ms_at_least(parse_utc_ms(&row.updated_at).unwrap_or(0));
                        let now_str = format_utc_ms(upload_started_at_ms);
                        store.conn.execute(
                            "UPDATE artifact_shares
                             SET upload_in_flight = 1,
                                 audience_change_in_flight = ?3,
                                 upload_uncertain = 1,
                                 images_json = ?4,
                                 updated_at = max(updated_at, ?2)
                             WHERE id = ?1",
                            params![
                                row.id,
                                now_str,
                                i64::from(aud_changed),
                                row.images_json_in_flight(sends_images)?,
                            ],
                        )?;
                        crate::store::sync_flag_schema_version_conn(&store.conn)?;
                        let mut base = row.clone();
                        base.upload_in_flight = true;
                        base.audience_change_in_flight = aud_changed;
                        base.upload_uncertain = true;
                        base.updated_at = now_str;
                        base.images = images;
                        base.had_images |= sends_images;
                        had_images = row.had_images;
                        kept_images = row.images_json()?;
                        Ok((
                            row.id,
                            row.remote_id,
                            row.revision.saturating_add(1),
                            false,
                            aud_changed,
                            preserved_tid,
                            base,
                            upload_started_at_ms,
                            had_prior_uncertain,
                        ))
                    }
                    None => {
                        ensure_paths_confirmed(&preflight, &[&confirmed], caller)?;
                        ensure_images_chosen(&preflight, picked.as_ref(), None, caller)?;
                        let new_id = Uuid::new_v4().to_string();
                        let upload_started_at_ms = monotonic_now_ms();
                        let now_str = format_utc_ms(upload_started_at_ms);
                        let intent = ShareRecord {
                            id: new_id.clone(),
                            host: core.state.host.clone(),
                            thread_id: preflight.thread_id.clone(),
                            provider: provider.id().to_owned(),
                            source_key: source_key.clone(),
                            target_kind,
                            target_ref: preflight.target_ref.clone(),
                            canonical_path: canonical_path_str.clone(),
                            resolution_cwd: preflight.resolution_cwd.clone(),
                            title: preflight.title.clone(),
                            remote_id: None,
                            url: String::new(),
                            audience_kind,
                            audience_label: initial_audience_label.clone(),
                            audience_emails: audience_emails.clone(),
                            live_sync: false,
                            revision: 0,
                            sha256: String::new(),
                            state: ShareState::PendingPublish,
                            revoked_at_ms: None,
                            revoke_generation: 0,
                            upload_in_flight: true,
                            audience_change_in_flight: false,
                            updated_at: now_str,
                            upload_uncertain: true,
                            confirmed_paths: preflight.local_paths.clone(),
                            edit_waits: false,
                            images: keep(None),
                            sent_sha256: String::new(),
                            had_images: sends_images,
                        };
                        upsert_share_conn(&store.conn, &intent)?;
                        crate::store::sync_flag_schema_version_conn(&store.conn)?;
                        Ok((
                            new_id,
                            None,
                            1,
                            true,
                            false,
                            preflight.thread_id.clone(),
                            intent,
                            upload_started_at_ms,
                            false,
                        ))
                    }
                }
            })
        })?
    };

    #[cfg(test)]
    pass_gate_hook(&core.state.shares.after_begin_publish_hook).await;

    let upload = ShareUpload {
        share_id: share_id.clone(),
        remote_id: existing_remote_id.clone(),
        source_key: source_key.clone(),
        target_kind,
        title: preflight.title.clone(),
        filename: preflight.filename.clone(),
        content_type: preflight.content_type.clone(),
        bytes: preflight.bytes,
        sha256: preflight.upload_sha256.clone(),
        images: preflight.images,
        image_slots: preflight.image_slots,
        had_images,
        audience_kind,
        audience_emails: audience_emails.clone(),
        live_sync,
        revision: next_revision,
        upload_started_at_ms,
        workspace_path: preflight.workspace_path,
    };

    // Execute provider publish/update + full post-upload commit/revocation reconciliation
    // inside a detached task owning `prelim_guard` / `extra_guard`, so aborting/cancelling
    // an agent tool or workflow future NEVER drops cleanup ownership or bypasses late checks.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task_core = core.clone();
    let preflight_tid = preflight.thread_id;
    let preflight_target_ref = preflight.target_ref;
    let preflight_res_cwd = preflight.resolution_cwd;
    let preflight_title = preflight.title;
    let preflight_sha256 = preflight.sha256;
    let preflight_paths = preflight.local_paths;
    let sent_sha256 = preflight.upload_sha256;
    let left_out = images_left_out(
        &preflight.pictures,
        |sha256| ImageChoices::includes(images.as_ref(), sha256),
        "The user can include it from Share.",
    );
    let start_watermark = preflight.start_watermark;
    core.runtime().spawn(async move {
        let _prelim_guard = prelim_guard;
        let _extra_guard = extra_guard;
        let outcome = async move {
            let remote_result = if existing_remote_id.is_some() {
                provider.update(&task_core, upload).await
            } else {
                provider.publish(&task_core, upload).await
            };

            let remote = match remote_result {
                Ok(remote) => remote,
                Err(err) => {
                    let new_uncertain = err.downcast_ref::<UploadGraceActiveError>().is_none()
                        && err.downcast_ref::<PreUploadError>().is_none();
                    let _ = settle_uncertain_upload_error(
                        &task_core,
                        &base_record,
                        start_watermark,
                        UploadErrorContext {
                            is_new_publish,
                            audience_changed,
                            new_uncertain_upload: new_uncertain,
                            had_prior_uncertain,
                            remote_gone: existing_remote_id.is_some() && is_remote_gone_error(&err),
                            images_json: kept_images,
                        },
                    );
                    return Err(err);
                }
            };

            let audience_label = remote
                .audience_label
                .clone()
                .unwrap_or(initial_audience_label);
            let revision = remote.revision.unwrap_or(next_revision);
            let updated_at = crate::store::utc_now();

            let mut record = ShareRecord {
                id: share_id.clone(),
                host: task_core.state.host.clone(),
                thread_id: effective_thread_id,
                provider: provider.id().to_owned(),
                source_key,
                target_kind,
                target_ref: preflight_target_ref,
                canonical_path: canonical_path_str,
                resolution_cwd: preflight_res_cwd,
                title: preflight_title,
                remote_id: Some(remote.remote_id.clone()),
                url: remote.url.clone(),
                audience_kind,
                audience_label,
                audience_emails,
                live_sync,
                revision,
                sha256: preflight_sha256,
                state: ShareState::Active,
                revoked_at_ms: None,
                revoke_generation: 0,
                upload_in_flight: false,
                audience_change_in_flight: false,
                updated_at: updated_at.clone(),
                upload_uncertain: had_prior_uncertain,
                confirmed_paths: preflight_paths,
                edit_waits: false,
                images: base_record.images.clone(),
                sent_sha256,
                had_images: base_record.had_images,
            };

            let became_blocked = {
                let mut store = task_core.state.store.lock();
                store.with_durable_commit(|store| {
                    store.atomically("commit_created_share", |store| {
                        let current_row = get_share(store, &record.id)?;
                        let row_revoked = current_row.as_ref().is_some_and(|r| {
                            matches!(
                                r.state,
                                ShareState::PendingRevoke
                                    | ShareState::Revoked
                                    | ShareState::Abandoned
                            )
                        }) || current_row.is_none()
                            || (!is_new_publish
                                && current_row
                                    .as_ref()
                                    .is_none_or(|r| r.state != ShareState::Active));
                        let blocked = [record.thread_id.as_deref(), preflight_tid.as_deref()]
                            .into_iter()
                            .flatten()
                            .try_fold(false, |acc, tid| -> Result<bool> {
                                if acc {
                                    return Ok(true);
                                }
                                Ok(match store.find_thread(tid)? {
                                    Some(t) => t.deleted || is_thread_blocked_for_sharing(&t),
                                    None => true,
                                })
                            })?;
                        let artifact_gone = is_target_artifact_unavailable(
                            store,
                            record.target_kind,
                            &record.target_ref,
                            record.thread_id.as_deref(),
                        )?;
                        let watermark_moved =
                            privacy_watermark_moved_since(&task_core, store, start_watermark)?;
                        if row_revoked
                            || blocked
                            || artifact_gone
                            || watermark_moved
                            || is_history_deletion_fenced(&task_core)
                        {
                            record = persist_late_upload_revoke_conn(
                                store,
                                &record,
                                Some(&remote.remote_id),
                                &remote.url,
                                &updated_at,
                            )?;
                            return Ok(true);
                        }
                        upsert_share_conn(&store.conn, &record)?;
                        if !had_prior_uncertain {
                            store.conn.execute(
                                "UPDATE artifact_shares SET upload_uncertain = 0 WHERE id = ?1 AND state = 'active'",
                                [&record.id],
                            )?;
                        }
                        crate::store::sync_flag_schema_version_conn(&store.conn)?;
                        Ok(false)
                    })
                })?
            };

            if became_blocked {
                task_core.state.shares.stop_watcher(&record.id);
                task_core
                    .state
                    .shares
                    .parked_revokes
                    .lock()
                    .remove(&record.id);
                emit_changed(&task_core, record.thread_id.as_deref(), &record.id);
                spawn_pending_revoke_worker(&task_core, record.id);
                bail!("Share was revoked or thread privacy changed while publishing");
            }

            if record.live_sync {
                match record.target_kind {
                    ShareTargetKind::File => {
                        arm_file_watcher_or_pause(&task_core, &record);
                    }
                    ShareTargetKind::Brief | ShareTargetKind::Plan => {
                        schedule_live_reconcile(&task_core, record.id.clone());
                    }
                }
            } else {
                task_core.state.shares.stop_watcher(&record.id);
            }

            emit_changed(&task_core, record.thread_id.as_deref(), &record.id);
            let share = to_share_view(&task_core, &providers(&task_core), record, false);
            Ok(json!({ "share": share, "imagesLeftOut": left_out }))
        }
        .await;
        let _ = tx.send(outcome);
    });
    rx.await.context("Share upload task terminated")?
}

/// Pushes a manual update for an existing active share after re-running full preflight.
pub(crate) async fn share_update_workflow(
    core: &Core,
    input: &Value,
    caller: ShareCaller<'_>,
) -> Result<Value> {
    ensure!(
        !is_history_deletion_fenced(core),
        "Sharing is unavailable while local history deletion or reset is in progress"
    );
    let id = input
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Share id is required")?;

    let initial_row = load_share_for_caller(core, id, caller).await?;
    let source_lock = core.state.shares.source_lock(&initial_row.source_key);
    let serial_guard = source_lock.lock_owned().await;

    ensure!(
        !is_history_deletion_fenced(core),
        "Sharing is unavailable while local history deletion or reset is in progress"
    );
    let row = load_share_for_caller(core, id, caller).await?;
    ensure!(
        row.state == ShareState::Active,
        "Only active shares can be updated"
    );

    let (target_ref, cwd) = row_preflight_target(core, &row).await;

    let picked = image_choices(input)?;
    let images = picked.clone().or_else(|| row.images.clone());
    let row_provider = find_provider(core, Some(&row.provider)).ok();
    let preflight = match preflight_share_classified(
        core,
        caller,
        row.thread_id.as_deref(),
        row.target_kind,
        &target_ref,
        cwd.as_deref(),
        Some(&row.title),
        row.canonical_path.as_deref().map(Path::new),
        image_rules(row_provider.as_deref(), images.as_ref()),
    )
    .await
    {
        Ok(p) => p,
        Err(err) => {
            // What a peer may not send, its user may still have shared here.
            if err.is_security_or_privacy()
                && !matches!(caller, ShareCaller::Peer { .. })
                && mark_active_share_pending_revoke(core, &row.id)?
            {
                spawn_pending_revoke_worker(core, row.id);
            }
            return Err(err.into_anyhow());
        }
    };

    let is_same = preflight.is_in(&row);
    if is_same && (picked.is_none() || picked == row.images) {
        core.state.shares.cancel_live_sync_retry(&row.id);
        let cleared = core.state.shares.clear_live_sync_paused(&row.id);
        let rearmed_change = if row.live_sync
            && row.target_kind == ShareTargetKind::File
            && !core.state.shares.is_watching(&row.id)
        {
            arm_file_watcher_or_pause(core, &row);
            true
        } else {
            false
        };
        if cleared || rearmed_change {
            emit_changed(core, row.thread_id.as_deref(), &row.id);
        }
        return Ok(json!({ "share": to_share_view(core, &providers(core), row, false) }));
    }
    ensure_paths_confirmed(
        &preflight,
        &[&confirmed_paths(input)?, &row.confirmed_paths],
        caller,
    )?;
    ensure_images_chosen(&preflight, picked.as_ref(), row.images.as_ref(), caller)?;

    let provider = find_provider(core, Some(&row.provider))?;
    match provider.status(core).await {
        ShareProviderStatus::Ready => {}
        ShareProviderStatus::SignInRequired { label, .. } => {
            bail!("Sign in required for {label} before updating share");
        }
        ShareProviderStatus::Unconfigured { hint } => {
            bail!(
                "Share provider {} is not configured: {hint}",
                provider.label()
            );
        }
    }

    // Revalidate ALL authorization/privacy invariants AFTER awaiting `provider.status`
    // and durably set `upload_in_flight = 1` BEFORE dispatching `provider.update`.
    let sends_images = !preflight.images.is_empty();
    let (next_revision, upload_started_at_ms, had_prior_uncertain) = {
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.atomically("begin_manual_share_update", |store| {
                ensure!(
                    !is_history_deletion_fenced(core),
                    "Sharing is unavailable while local history deletion or reset is in progress"
                );
                let Some(latest) = get_share(store, id)? else {
                    bail!("Share not found");
                };
                ensure!(
                    latest.state == ShareState::Active,
                    "Only active shares can be updated"
                );
                if let Some(tid) = latest.thread_id.as_deref() {
                    let Some(t) = store.find_thread(tid)? else {
                        bail!("Thread {tid} is unavailable for sharing");
                    };
                    if t.deleted || is_thread_blocked_for_sharing(&t) {
                        bail!("Private or restricted threads cannot be shared");
                    }
                }
                if is_target_artifact_unavailable(
                    store,
                    latest.target_kind,
                    &latest.target_ref,
                    latest.thread_id.as_deref(),
                )? {
                    bail!("Artifact is trashed or unavailable for sharing");
                }
                if privacy_watermark_moved_since(core, store, preflight.start_watermark)? {
                    bail!("Thread privacy changed while preparing share update; retry");
                }
                let had_prior_uncertain = latest.upload_uncertain;
                let upload_started_at_ms = monotonic_now_ms_at_least(parse_utc_ms(&latest.updated_at).unwrap_or(0));
                let updated_at = format_utc_ms(upload_started_at_ms);
                store.conn.execute(
                    "UPDATE artifact_shares SET upload_in_flight = 1, upload_uncertain = 1, images_json = ?3, updated_at = max(updated_at, ?2) WHERE id = ?1",
                    params![id, updated_at, latest.images_json_in_flight(sends_images)?],
                )?;
                crate::store::sync_flag_schema_version_conn(&store.conn)?;
                Ok((
                    latest.revision.saturating_add(1),
                    upload_started_at_ms,
                    had_prior_uncertain,
                ))
            })
        })?
    };

    let kept_images = row.images_json()?;
    let had_images = row.had_images || sends_images;
    let upload = ShareUpload {
        share_id: row.id.clone(),
        remote_id: row.remote_id.clone(),
        source_key: row.source_key.clone(),
        target_kind: row.target_kind,
        title: preflight.title.clone(),
        filename: preflight.filename.clone(),
        content_type: preflight.content_type.clone(),
        bytes: preflight.bytes,
        sha256: preflight.upload_sha256.clone(),
        images: preflight.images,
        image_slots: preflight.image_slots,
        had_images: row.had_images,
        audience_kind: row.audience_kind,
        audience_emails: row.audience_emails.clone(),
        live_sync: row.live_sync,
        revision: next_revision,
        upload_started_at_ms,
        workspace_path: preflight.workspace_path,
    };

    let (tx, rx) = tokio::sync::oneshot::channel();
    let task_core = core.clone();
    let task_id = id.to_owned();
    let task_sha256 = preflight.sha256;
    let shown = |choices: ImageChoices| choices.still_shown(&preflight.pictures);
    let task_images = images.map(shown);
    let task_sent = preflight.upload_sha256;
    let task_paths = preflight.local_paths;
    let start_watermark = preflight.start_watermark;
    core.runtime().spawn(async move {
        let _serial_guard = serial_guard;
        let outcome = async move {
            let remote = match provider.update(&task_core, upload).await {
                Ok(remote) => remote,
                Err(err) => {
                    let new_uncertain = err.downcast_ref::<UploadGraceActiveError>().is_none()
                        && err.downcast_ref::<PreUploadError>().is_none();
                    let _ = settle_uncertain_upload_error(
                        &task_core,
                        &row,
                        start_watermark,
                        UploadErrorContext {
                            is_new_publish: false,
                            audience_changed: false,
                            new_uncertain_upload: new_uncertain,
                            had_prior_uncertain,
                            remote_gone: is_remote_gone_error(&err),
                            images_json: kept_images,
                        },
                    );
                    return Err(err);
                }
            };
            let updated_at = crate::store::utc_now();

            let (updated_row, revoked_mid_flight) = {
                let mut store = task_core.state.store.lock();
                store.with_durable_commit(|store| {
                    store.atomically("commit_manual_share_update", |store| {
                        let latest = get_share(store, &task_id)?;
                        let thread_blocked = match row.thread_id.as_deref() {
                            Some(tid) => match store.find_thread(tid)? {
                                Some(t) => t.deleted || is_thread_blocked_for_sharing(&t),
                                None => true,
                            },
                            None => false,
                        };
                        let artifact_gone = is_target_artifact_unavailable(
                            store,
                            row.target_kind,
                            &row.target_ref,
                            row.thread_id.as_deref(),
                        )?;
                        let watermark_moved =
                            privacy_watermark_moved_since(&task_core, store, start_watermark)?;
                        let row_unusable = latest
                            .as_ref()
                            .is_none_or(|r| r.state != ShareState::Active);
                        if row_unusable
                            || thread_blocked
                            || artifact_gone
                            || watermark_moved
                            || is_history_deletion_fenced(&task_core)
                        {
                            let tombstone = persist_late_upload_revoke_conn(
                                store,
                                &row,
                                Some(&remote.remote_id),
                                &remote.url,
                                &updated_at,
                            )?;
                            return Ok((tombstone, true));
                        }
                        let latest = latest.expect("checked active");
                        let new_url = if remote.url.is_empty() {
                            latest.url.clone()
                        } else {
                            remote.url.clone()
                        };
                        let new_rev = remote.revision.unwrap_or(next_revision);
                        let new_label = remote
                            .audience_label
                            .clone()
                            .unwrap_or(latest.audience_label);
                        store.conn.execute(
                            "UPDATE artifact_shares
                             SET remote_id = ?2,
                                 url = ?3,
                                 audience_label = ?4,
                                 revision = ?5,
                                 sha256 = ?6,
                                 edit_waits = 0,
                                 upload_in_flight = 0,
                                 audience_change_in_flight = 0,
                                 upload_uncertain = CASE WHEN ?8 != 0 THEN upload_uncertain ELSE 0 END,
                                 confirmed_paths = ?9,
                                 images_json = ?10,
                                 updated_at = max(updated_at, ?7)
                             WHERE id = ?1",
                            params![
                                task_id,
                                remote.remote_id,
                                new_url,
                                new_label,
                                i64::try_from(new_rev).unwrap_or(i64::MAX),
                                task_sha256,
                                updated_at,
                                i64::from(had_prior_uncertain),
                                serde_json::to_string(&task_paths)?,
                                images_json(task_images.as_ref(), &task_sent, new_rev, had_images)?,
                            ],
                        )?;
                        crate::store::sync_flag_schema_version_conn(&store.conn)?;
                        let committed = get_share(store, &task_id)?.context("Share missing")?;
                        Ok((committed, false))
                    })
                })?
            };

            if revoked_mid_flight {
                task_core.state.shares.stop_watcher(&task_id);
                task_core
                    .state
                    .shares
                    .parked_revokes
                    .lock()
                    .remove(&task_id);
                spawn_pending_revoke_worker(&task_core, task_id.clone());
                emit_changed(&task_core, updated_row.thread_id.as_deref(), &task_id);
                bail!("Share was revoked or thread privacy changed while updating");
            }

            task_core.state.shares.cancel_live_sync_retry(&task_id);
            task_core.state.shares.clear_live_sync_paused(&task_id);
            if updated_row.live_sync
                && updated_row.target_kind == ShareTargetKind::File
                && !task_core.state.shares.is_watching(&updated_row.id)
            {
                arm_file_watcher_or_pause(&task_core, &updated_row);
            }
            emit_changed(&task_core, updated_row.thread_id.as_deref(), &task_id);
            Ok(json!({ "share": to_share_view(&task_core, &providers(&task_core), updated_row, false) }))
        }
        .await;
        let _ = tx.send(outcome);
    });
    rx.await.context("Share update task terminated")?
}

/// Enables or disables live-sync for an existing active share.
pub(crate) async fn share_set_live_sync_workflow(
    core: &Core,
    input: &Value,
    caller: ShareCaller<'_>,
) -> Result<Value> {
    let id = input
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Share id is required")?;
    let live_sync = input
        .get("liveSync")
        .and_then(Value::as_bool)
        .context("liveSync boolean is required")?;

    if live_sync {
        ensure!(
            !is_history_deletion_fenced(core),
            "Sharing is unavailable while local history deletion or reset is in progress"
        );
    }

    let initial_row = load_share_for_caller(core, id, caller).await?;
    let source_lock = core.state.shares.source_lock(&initial_row.source_key);
    let _serial = source_lock.lock().await;

    let row = load_share_for_caller(core, id, caller).await?;
    ensure!(
        row.state == ShareState::Active,
        "Only active shares can change live sync"
    );

    if live_sync {
        let provider = find_provider(core, Some(&row.provider))?;
        ensure!(
            provider.capabilities().live_updates,
            "Share provider {} does not support live updates",
            provider.label()
        );
        let (target_ref, cwd) = row_preflight_target(core, &row).await;
        if let Err(err) = preflight_share_classified(
            core,
            caller,
            row.thread_id.as_deref(),
            row.target_kind,
            &target_ref,
            cwd.as_deref(),
            Some(&row.title),
            row.canonical_path.as_deref().map(Path::new),
            image_rules(None, None),
        )
        .await
        {
            if err.is_security_or_privacy() && mark_active_share_pending_revoke(core, &row.id)? {
                spawn_pending_revoke_worker(core, row.id);
            }
            return Err(err.into_anyhow());
        }
    }

    let updated_at = crate::store::utc_now();
    let updated = {
        let mut store = core.state.store.lock();
        store.atomically("set_share_live_sync", |store| {
            let Some(latest) = get_share(store, id)? else {
                bail!("Share not found");
            };
            ensure!(
                latest.state == ShareState::Active,
                "Only active shares can change live sync"
            );
            store.conn.execute(
                "UPDATE artifact_shares SET live_sync = ?2, updated_at = max(updated_at, ?3) WHERE id = ?1",
                params![id, i64::from(live_sync), updated_at],
            )?;
            get_share(store, id)?.context("Share missing")
        })?
    };

    core.state.shares.cancel_live_sync_retry(&updated.id);
    core.state.shares.clear_live_sync_paused(&updated.id);
    if updated.live_sync {
        match updated.target_kind {
            ShareTargetKind::File => {
                arm_file_watcher_or_pause(core, &updated);
            }
            ShareTargetKind::Brief | ShareTargetKind::Plan => {
                schedule_live_reconcile(core, updated.id.clone());
            }
        }
    } else {
        core.state.shares.stop_watcher(&updated.id);
    }

    emit_changed(core, updated.thread_id.as_deref(), &updated.id);
    let waits = updated.edit_waits;
    Ok(json!({ "share": to_share_view(core, &providers(core), updated, waits) }))
}

/// Revokes a share (persisting durable `pending_revoke` + `revoked_at_ms` +
/// incremented `revoke_generation` first, stopping live-sync synchronously,
/// then executing remote revocation with background retries if offline).
/// Revokes a share: authorizes via [`authorize_share_for_caller`], durably
/// commits `pending_revoke` + `revoked_at_ms` + incremented `revoke_generation`,
/// stops live-sync synchronously, and immediately hands cleanup ownership to a
/// detached background revoke worker so cancelling/aborting the caller future
/// mid-revoke never strands a `pending_revoke` row without a running worker.
pub(crate) async fn share_revoke_workflow(
    core: &Core,
    input: &Value,
    caller: ShareCaller<'_>,
) -> Result<Value> {
    let id = input
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Share id is required")?;

    load_share_for_caller(core, id, caller).await?;

    let _ = mark_share_pending_revoke(core, id)?;
    if let Some(done_rx) = enqueue_pending_revoke_worker(core, id.to_owned(), true, None) {
        let _ = tokio::time::timeout(Duration::from_secs(10), done_rx).await;
    }
    // Re-authorize the reloaded share before returning its metadata (if its thread became
    // private, deleted, or withheld during the wait, refuse without leaking URL/title/audience
    // while the durable pending_revoke worker continues uninterrupted).
    let updated = load_share_for_caller(core, id, caller).await?;
    Ok(json!({ "share": to_share_view(core, &providers(core), updated, false) }))
}

/// Why an agent's `share_artifact` call cannot run whatever the user answers,
/// so they are not asked.
pub(crate) async fn agent_share_refusal(
    core: &Core,
    thread_id: &str,
    arguments: &Value,
) -> Option<String> {
    let args = serde_json::from_value::<ShareArtifactArgs>(arguments.clone()).ok()?;
    let (ShareToolOp::Publish, Some(kind), Some(target)) =
        (args.op, args.target_kind, args.target_ref.as_deref())
    else {
        return None;
    };
    let provider = find_provider(core, args.provider.as_deref()).ok()?;
    let caller = ShareCaller::Agent {
        caller_thread_id: thread_id,
    };
    let audience = args
        .audience_kind
        .unwrap_or_else(|| provider.default_audience_kind());
    let emails = normalize_emails(args.audience_emails).unwrap_or_default();
    let known = {
        let source = preliminary_source_key(core, Some(thread_id), kind, target, None).await;
        let reader = core.state.reader.lock();
        find_active_by_source(&reader, provider.id(), &source).ok()?
    };
    let known = known.filter(|row| {
        row.thread_id.as_deref() == Some(thread_id) && !reaches_more(row, audience, &emails)
    });
    let (paths, chosen) = known
        .map(|row| (row.confirmed_paths, row.images))
        .unwrap_or_default();
    let preflight = preflight_share_classified(
        core,
        caller,
        Some(thread_id),
        kind,
        target,
        None,
        args.title.as_deref(),
        None,
        image_rules(Some(provider.as_ref()), chosen.as_ref()),
    )
    .await
    .ok()?;
    ensure_paths_confirmed(&preflight, &[&paths], caller)
        .and_then(|()| ensure_images_chosen(&preflight, None, chosen.as_ref(), caller))
        .err()
        .map(|error| error.to_string())
}

/// Enriches a `share_artifact(op="publish")` agent approval payload using the
/// EXACT SAME [`ShareArtifactArgs`] parser as execution and constructing a
/// **brand-new** canonical JSON map containing ONLY canonical fields plus
/// authoritative server enrichment, discarding ALL raw/unparsed/conflicting
/// alias keys from the agent's JSON so the approval card can never be spoofed.
pub(crate) async fn enrich_approval_arguments(
    core: &Core,
    thread_id: &str,
    arguments: Value,
) -> Value {
    let Ok(args) = serde_json::from_value::<ShareArtifactArgs>(arguments.clone()) else {
        return arguments;
    };
    if args.op != ShareToolOp::Publish {
        return arguments;
    }

    let mut out = serde_json::Map::new();
    out.insert("op".into(), json!("publish"));
    if let Some(kind) = args.target_kind {
        out.insert("targetKind".into(), json!(kind.as_str()));
    }
    let target_ref = args
        .target_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(tref) = target_ref {
        out.insert("targetRef".into(), json!(tref));
    }
    let title_override = args
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(title) = title_override {
        out.insert("title".into(), json!(title));
    }
    out.insert("liveSync".into(), json!(args.live_sync.unwrap_or(false)));

    let normalized_emails = normalize_emails(args.audience_emails).unwrap_or_default();
    if !normalized_emails.is_empty() {
        out.insert("audienceEmails".into(), json!(normalized_emails));
    }

    let provider_arg = args
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let resolved_provider = find_provider(core, provider_arg).ok();
    let mut effective_audience_pair: Option<(ShareAudienceKind, String, Vec<String>)> = None;

    if let Some(ref provider) = resolved_provider {
        out.insert("provider".into(), json!(provider.id()));
        out.insert("providerLabel".into(), json!(provider.label()));

        let effective_audience = args
            .audience_kind
            .unwrap_or_else(|| provider.default_audience_kind());
        let audience_label = provider.audience_label(effective_audience, &normalized_emails);
        out.insert("audienceKind".into(), json!(effective_audience.as_str()));
        out.insert("audienceLabel".into(), json!(audience_label));
        effective_audience_pair = Some((effective_audience, audience_label, normalized_emails));
    } else {
        if let Some(prov) = provider_arg {
            out.insert("provider".into(), json!(prov));
        }
        if let Some(kind) = args.audience_kind {
            out.insert("audienceKind".into(), json!(kind.as_str()));
        }
    }

    if let (Some(kind), Some(tref)) = (args.target_kind, target_ref)
        && let Ok(preflight) = preflight_share_classified(
            core,
            ShareCaller::Agent {
                caller_thread_id: thread_id,
            },
            Some(thread_id),
            kind,
            tref,
            None,
            title_override,
            None,
            image_rules(resolved_provider.as_deref(), None),
        )
        .await
    {
        out.insert("sizeBytes".into(), json!(preflight.bytes.len()));
        if let Some(ref canon) = preflight.canonical_path {
            out.insert(
                "canonicalPath".into(),
                json!(canon.to_string_lossy().into_owned()),
            );
        }
        if title_override.is_none() {
            out.insert("title".into(), json!(preflight.title));
        }

        if let (Some(provider), Some((new_kind, new_label, new_emails))) =
            (resolved_provider, effective_audience_pair)
        {
            let target_identity = preflight
                .canonical_path
                .as_deref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| preflight.target_ref.clone());
            let source_key = compute_source_key(&core.state.host, kind, &target_identity);
            let existing = {
                let reader = core.state.reader.lock();
                find_active_by_source(&reader, provider.id(), &source_key)
                    .ok()
                    .flatten()
            };
            let chosen = existing
                .as_ref()
                .filter(|row| !reaches_more(row, new_kind, &new_emails))
                .and_then(|row| row.images.as_ref());
            out.insert(
                "imagesLeftOut".into(),
                images_left_out(
                    &preflight.pictures,
                    |sha256| ImageChoices::includes(chosen, sha256),
                    "You can include it from Share.",
                ),
            );
            if let Some(existing) = existing {
                let widens = audience_widens(
                    existing.audience_kind,
                    &existing.audience_emails,
                    new_kind,
                    &new_emails,
                );
                out.insert("shareId".into(), json!(existing.id));
                out.insert("updatesExisting".into(), json!(true));
                out.insert(
                    "existingAudienceKind".into(),
                    json!(existing.audience_kind.as_str()),
                );
                out.insert(
                    "existingAudienceLabel".into(),
                    json!(existing.audience_label),
                );
                out.insert("audienceWidens".into(), json!(widens));
                let mut note = if existing.thread_id.as_deref() != Some(thread_id) {
                    "Updates an existing share created in another thread".to_owned()
                } else {
                    "Updates an existing share".to_owned()
                };
                if ensure_provider_audience(provider.as_ref(), provider.capabilities(), new_kind)
                    .is_err()
                {
                    out.insert("unsupportedAudience".into(), json!(true));
                    note.push_str(&format!("; unsupported audience {}", new_kind.as_str()));
                } else if widens {
                    note.push_str(&format!(
                        "; widens audience from {} to {new_label}",
                        existing.audience_label
                    ));
                } else if existing.audience_kind != new_kind || existing.audience_label != new_label
                {
                    note.push_str(&format!(
                        "; changes audience from {} to {new_label}",
                        existing.audience_label
                    ));
                }
                out.insert("approvalNote".into(), json!(note));
            }
        }
    }

    Value::Object(out)
}

/// Executes the built-in `share_artifact` agent tool (`publish`, `list`, `revoke`)
/// preserving the established [`ShareCaller`] (including `SharedClient`).
pub(crate) async fn share_artifact_tool(
    core: &Core,
    thread_id: &str,
    input: Value,
    caller: ShareCaller<'_>,
) -> Result<Value> {
    let args: ShareArtifactArgs =
        serde_json::from_value(input).context("Invalid share_artifact arguments")?;
    match args.op {
        ShareToolOp::Publish => {
            let target_kind = args
                .target_kind
                .context("target_kind is required for share_artifact(op=\"publish\")")?;
            let target_ref = args
                .target_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("target_ref is required for share_artifact(op=\"publish\")")?;
            let create_input = json!({
                "provider": args.provider,
                "targetKind": target_kind,
                "targetRef": target_ref,
                "title": args.title,
                "liveSync": args.live_sync.unwrap_or(false),
                "audienceKind": args.audience_kind,
                "audienceEmails": args.audience_emails,
            });
            share_create_workflow(core, thread_id, &create_input, caller).await
        }
        ShareToolOp::List => {
            let list_input = json!({
                "threadId": thread_id,
                "targetKind": args.target_kind,
                "targetRef": args.target_ref,
                "includeRevoked": args.include_revoked.unwrap_or(false),
            });
            share_list_workflow(core, thread_id, &list_input, caller, None).await
        }
        ShareToolOp::Revoke => {
            let share_id = args
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("id is required for share_artifact(op=\"revoke\")")?;
            let existing = load_share_for_caller(core, share_id, caller).await?;
            // Always return the same generic error for cross-thread revokes so agents cannot
            // probe whether another thread is isolated.
            ensure!(
                existing.thread_id.as_deref() == Some(thread_id),
                "Agents may only revoke shares belonging to the current thread"
            );
            share_revoke_workflow(core, &json!({ "id": share_id }), caller).await
        }
    }
}

/// Local-user-only escape hatch marking shares belonging to a removed /
/// uninstalled provider as `'abandoned'` so `PRAGMA user_version` drops back
/// to `2` and `local_history` deletion/reset can proceed after explicit user
/// confirmation. Refuses peers, shared-daemon clients, agents, and any
/// provider that is currently registered.
pub(crate) async fn share_forget_removed_provider_workflow(
    core: &Core,
    input: &Value,
    caller: ShareCaller<'_>,
) -> Result<Value> {
    if !matches!(caller, ShareCaller::LocalUser) {
        bail!("Only the local user may forget shares from a removed provider");
    }
    let provider_arg = input
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ids_arg: Option<Vec<String>> = input
        .get("ids")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value(v.clone()).context("Invalid ids list"))
        .transpose()?;
    let ids_arg: Vec<String> = ids_arg
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    ensure!(
        provider_arg.is_some() || !ids_arg.is_empty(),
        "Either provider or ids is required for share_forget_removed_provider"
    );

    let loaded = providers_with_byo_status(core);
    let ok = !loaded.failed && provider_arg.is_none_or(|p| !loaded.is_unavailable(p));
    ensure!(
        ok,
        "Share provider config could not be loaded cleanly; fix it first"
    );
    let registered: HashSet<_> = loaded.providers.iter().map(|p| p.id().to_owned()).collect();
    if let Some(prov) = provider_arg {
        ensure!(
            !registered.contains(prov),
            "Share provider {prov:?} is currently installed; revoke its shares normally"
        );
    }

    let now_ts = monotonic_now_ms();
    let updated_at = crate::store::utc_now();
    let forgotten_rows = {
        let mut store = core.state.store.lock();
        store.with_durable_commit(|store| {
            store.atomically("forget_removed_provider_shares", |store| {
                let mut targets: Vec<ShareRecord> = Vec::new();
                if !ids_arg.is_empty() {
                    for id in &ids_arg {
                        let Some(row) = get_share(store, id)? else {
                            bail!("Share {id} not found");
                        };
                        if let Some(prov) = provider_arg {
                            ensure!(
                                row.provider == prov,
                                "Share {id} does not belong to provider {prov:?}"
                            );
                        }
                        ensure!(
                            !loaded.is_unavailable(&row.provider),
                            "Share provider {:?} config is invalid; fix it before forgetting share {id}",
                            row.provider
                        );
                        ensure!(
                            !registered.contains(&row.provider),
                            "Share provider {:?} is currently installed; revoke share {id} normally",
                            row.provider
                        );
                        if matches!(
                            row.state,
                            ShareState::Active
                                | ShareState::PendingPublish
                                | ShareState::PendingRevoke
                        ) || row.upload_in_flight
                        {
                            targets.push(row);
                        }
                    }
                } else if let Some(prov) = provider_arg {
                    let sql = format!(
                        "SELECT {SELECT_COLUMNS} FROM artifact_shares
                         WHERE provider = ?1
                           AND (state IN ('active', 'pending_publish', 'pending_revoke')
                                OR upload_in_flight = 1)"
                    );
                    let mut stmt = store.conn.prepare(&sql)?;
                    targets = stmt
                        .query_map([prov], row_from_sqlite)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                }

                let mut updated = Vec::with_capacity(targets.len());
                for row in targets {
                    store.conn.execute(
                        "UPDATE artifact_shares
                         SET state = 'abandoned',
                             live_sync = 0,
                             upload_in_flight = 0,
                             audience_change_in_flight = 0,
                             upload_uncertain = 0,
                             revoked_at_ms = coalesce(revoked_at_ms, max(?2, coalesce(CAST(strftime('%s',updated_at) AS INTEGER)*1000+CAST(substr(strftime('%f',updated_at),4,3) AS INTEGER), 0))),
                             updated_at = ?3
                         WHERE id = ?1",
                        params![row.id, now_ts, updated_at],
                    )?;
                    if let Some(fresh) = get_share(store, &row.id)? {
                        updated.push(fresh);
                    }
                }
                crate::store::sync_flag_schema_version_conn(&store.conn)?;
                Ok(updated)
            })
        })?
    };

    for row in &forgotten_rows {
        core.state.shares.stop_watcher(&row.id);
        core.state
            .shares
            .grace_monotonic_deadlines
            .lock()
            .remove(&row.id);
        core.state.shares.parked_revokes.lock().remove(&row.id);
        emit_changed(core, row.thread_id.as_deref(), &row.id);
    }

    let count = forgotten_rows.len();
    let views: Vec<ShareView> = forgotten_rows
        .into_iter()
        .map(|row| to_share_view(core, &loaded.providers, row, false))
        .collect();
    Ok(json!({ "forgotten": count, "shares": views }))
}

/// Unified workflow dispatcher invoked from [`crate::workflow`].
/// Returns a boxed future so `workflow::execute_inner`'s stack frame does not
/// inline all share workflow state machines.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_workflow<'a>(
    core: &'a Core,
    thread_id: &'a str,
    operation: &'a str,
    input: Value,
    agent: bool,
    shared_client: bool,
    peer_policy: Option<(&'a Actor, &'a CallPolicy)>,
    snapshot_withheld: Option<&'a mut Option<HashSet<String>>>,
) -> BoxFuture<'a, Result<Value>> {
    Box::pin(async move {
        if shared_client {
            bail!("Not available on this host");
        }
        let thread_id = thread_id.trim();
        let caller = if let Some((actor, policy)) = peer_policy {
            ensure!(!agent, "Not available on this host");
            authorize_workflow_session(core, actor, operation, shared_client)?;
            if !thread_id.is_empty() {
                let reader = core.state.reader.lock();
                verify_peer_thread(&core.state.host, &reader, thread_id, actor, policy)?;
            }
            ShareCaller::Peer { actor, policy }
        } else if agent {
            ShareCaller::Agent {
                caller_thread_id: thread_id,
            }
        } else {
            authorize_workflow_session(core, &Actor::User, operation, shared_client)?;
            ShareCaller::LocalUser
        };
        match operation {
            "share_providers" => share_providers_workflow(core).await,
            "share_list" => {
                share_list_workflow(core, thread_id, &input, caller, snapshot_withheld).await
            }
            "share_preview" => share_preview_workflow(core, thread_id, &input, caller).await,
            "share_create" => share_create_workflow(core, thread_id, &input, caller).await,
            "share_update" => share_update_workflow(core, &input, caller).await,
            "share_set_live_sync" => share_set_live_sync_workflow(core, &input, caller).await,
            "share_revoke" => share_revoke_workflow(core, &input, caller).await,
            "share_forget_removed_provider" => {
                share_forget_removed_provider_workflow(core, &input, caller).await
            }
            "share_byo" => {
                ensure!(!agent, "share_byo is not an agent tool");
                crate::share_byo::handle_workflow(core, input).await
            }
            crate::tools::SHARE_ARTIFACT => {
                share_artifact_tool(core, thread_id, input, caller).await
            }
            other => bail!("Unknown share workflow operation: {other}"),
        }
    })
}
