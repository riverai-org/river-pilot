use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use futures_util::{StreamExt, stream::FuturesUnordered};
use parking_lot::{Mutex, RwLock};
use river_pilot_harness::{
    ChatClient, HeaderPolicy, HttpClient, InteractionsClient, MessagesClient, Preflight,
    ResponsesClient, RetryPolicy, SessionAuth, SharedBackoff,
    dialect::Dialect,
    request_body::ZstdRequests,
    responses::{
        CLIENT_REQUIRED, Completion, EventSink, ModelEntry, Request, RequestError,
        SHARING_REQUIRED, StreamEvent, TERMS_REQUIRED, TRACE_SHARING_REQUIRED,
    },
    tools::BoxFuture,
};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};
use tracing::warn;

use crate::{
    app::{Core, State},
    config::{Config, WindowOverride},
    provider::{Api, Provider},
    saved_listing::InUse,
};

/// Why an account is or is not ready to authorize requests right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// Signed in and able to hand out tokens now.
    Ready,
    /// Not signed in.
    SignedOut,
    /// A browser or code sign-in is already in progress.
    Pending,
    /// Previously signed in, but the session expired or was refused.
    RequiresReauth,
    /// The account is blocked, so signing in again does not help; it can
    /// appeal on this page.
    Blocked(&'static str),
    /// A previous sign-out could not finish removing saved credentials.
    SigningOut,
}

/// A sign-in driver whose account a `session:` credential names.
pub trait Account: SessionAuth {
    /// Signed in and able to hand out tokens now.
    fn ready(&self) -> bool;
    /// Signed in, whether or not it must sign in again before its next
    /// request: an account the user set up.
    fn signed_in(&self) -> bool {
        self.ready()
    }
    /// Why the account is or is not ready right now.
    fn readiness(&self) -> Readiness {
        if self.ready() {
            Readiness::Ready
        } else {
            Readiness::SignedOut
        }
    }
    /// Attempts one recovery refresh when a persisted session was marked as
    /// requiring reauthentication (`explicit` when the user pressed Try again).
    fn try_recover(&self, _explicit: bool) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    /// The sign-in it holds now: each sign-in and sign-out moves it, so what
    /// one person's account was told is never taken for another's.
    fn sign_in(&self) -> u64 {
        0
    }
    /// What the account is called where the user signs in.
    fn label(&self) -> String;
    /// The name `sign-in code` takes for it, if a shell can sign in to it.
    fn shell_name(&self) -> Option<&str> {
        None
    }
    /// Models known not to work on this sign-in's fixed catalog. A provider
    /// that lists its own models remains authoritative for its account.
    fn excludes_fixed_model(&self, _: &str) -> bool {
        false
    }
    /// Rebuild a cached response observer after an account-side change that
    /// leaves the sign-in and the shared retry budget intact.
    fn observation_epoch(&self) -> u64 {
        0
    }
    /// Whether `pinned` can pin this account: whether Tab suggestions
    /// (`crate::next_message`) may use it. An account that cannot is never
    /// offered for them.
    fn pins(&self) -> bool {
        false
    }
    /// A credential pinned to this account as it is now, and the identity
    /// it was pinned to: the credential fails, never handing out another
    /// account's, once the user signs out or into another account, and the
    /// identity, compared again before a result is used, tells that apart.
    /// Both are held in memory only, for one request. `None` for an account
    /// that cannot pin, or is not signed in now.
    fn pinned(self: Arc<Self>) -> Option<(Arc<dyn SessionAuth>, String)> {
        None
    }
    /// The identity `pinned` would pin now; `None` when it cannot.
    fn identity(&self) -> Option<String> {
        None
    }
}

/// The sign-in drivers' accounts, by the name `session:` credentials give,
/// and the accounts this build leaves out, with why.
#[derive(Clone, Default)]
pub struct Accounts {
    accounts: Arc<RwLock<BTreeMap<String, Arc<dyn Account>>>>,
    /// Accounts of a vendor sign-in this build has none of
    /// (`RIVER_PILOT_PROVIDER_SIGNIN`), with what to tell the user.
    left_out: Arc<RwLock<BTreeMap<String, String>>>,
}

impl Accounts {
    pub fn register(&self, name: &str, account: Arc<dyn Account>) {
        self.left_out.write().remove(name);
        self.accounts.write().insert(name.to_owned(), account);
    }

    pub fn unregister(&self, name: &str) {
        self.accounts.write().remove(name);
    }

    /// Marks `name` as an account of a sign-in this build leaves out: no
    /// provider uses it, and each says `reason`.
    pub fn leave_out(&self, name: &str, reason: String) {
        self.accounts.write().remove(name);
        self.left_out.write().insert(name.to_owned(), reason);
    }

    /// Forgets that `name` was left out, once nothing configures it.
    pub fn forget_left_out(&self, name: &str) {
        self.left_out.write().remove(name);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Account>> {
        self.accounts.read().get(name).cloned()
    }

    /// Whether the account `name` is signed in (`Account::signed_in`).
    pub fn signed_in(&self, name: &str) -> bool {
        self.get(name).is_some_and(|account| account.signed_in())
    }

    /// Settles `config`'s providers against these accounts and the
    /// environment (`crate::provider::settle`), as the core takes it.
    pub fn settle(&self, config: &mut Config) {
        crate::provider::settle(&mut config.providers, config.provider_source, |provider| {
            crate::provider::set_up(provider, crate::provider::env_set, |account| {
                self.signed_in(account)
            })
        });
    }

    /// The account `provider`'s credential names, as its requests use it.
    fn session(&self, provider: &Provider) -> Option<Arc<dyn SessionAuth>> {
        let account = self.get(provider.account()?)?;
        Some(account)
    }

    /// Whether `provider` names an account that exists but is not signed
    /// in, or one this build leaves out: a provider the user has not
    /// connected, or cannot here, not a failure. `require_ready` says why.
    pub fn signed_out(&self, provider: &Provider) -> bool {
        provider.account().is_some_and(|name| {
            self.left_out.read().contains_key(name)
                || self.get(name).is_some_and(|account| !account.ready())
        })
    }

    /// The sign-in `provider`'s account holds now (`Account::sign_in`).
    fn sign_in(&self, provider: &Provider) -> u64 {
        provider
            .account()
            .and_then(|name| self.get(name))
            .map_or(0, |account| account.sign_in())
    }

    /// What `provider`'s account is called and where it can appeal, if it is
    /// blocked.
    pub(crate) fn blocked(&self, provider: &Provider) -> Option<(String, &'static str)> {
        let account = self.get(provider.account()?)?;
        match account.readiness() {
            Readiness::Blocked(appeal) => Some((account.label(), appeal)),
            _ => None,
        }
    }

    /// Attempts one recovery refresh for `provider`'s account if it was
    /// loaded from disk marked as requiring reauthentication.
    pub async fn try_recover(&self, provider: &Provider, explicit: bool) {
        let Some(name) = provider.account() else {
            return;
        };
        if let Some(account) = self.get(name) {
            let _ = account.try_recover(explicit).await;
        }
    }

    /// Refuses a provider whose account is missing or not signed in.
    pub fn require_ready(&self, provider: &Provider) -> Result<()> {
        self.check_ready(provider, crate::instance::own_command())
    }

    /// `require_ready`, naming the command of the `daemon` this process is.
    pub(crate) fn check_ready(&self, provider: &Provider, daemon: Option<&str>) -> Result<()> {
        let Some(name) = provider.account() else {
            return Ok(());
        };
        if let Some(reason) = self.left_out.read().get(name) {
            bail!("{reason}");
        }
        let account = self
            .get(name)
            .with_context(|| format!("No sign-in named {name:?} is available"))?;
        let label = account.label();
        let place = sign_in_place(daemon, account.shell_name());
        match account.readiness() {
            Readiness::Ready => Ok(()),
            Readiness::SignedOut => bail!("Sign in to {label} {place} to use this provider"),
            Readiness::Pending => {
                bail!("Finish signing in to {label} in your browser to use this provider")
            }
            Readiness::RequiresReauth => {
                bail!(
                    "Your {label} session expired. Sign in to {label} again {place} to use this provider"
                )
            }
            Readiness::Blocked(appeal) => bail!(account_blocked(&label, appeal)),
            Readiness::SigningOut => {
                bail!(
                    "{label} sign-out did not finish. Finish signing out in Settings to use this provider"
                )
            }
        }
    }
}

/// Where a person signs in, inside a sentence that goes on: Settings, and in
/// a shell too where `daemon` can sign in to `account`.
pub(crate) fn sign_in_place(daemon: Option<&str>, account: Option<&str>) -> String {
    match daemon.zip(account) {
        Some((daemon, account)) => {
            format!("in Settings, or with `{daemon} sign-in code {account}`,")
        }
        None => "in Settings".to_owned(),
    }
}

fn no_provider(daemon: Option<&str>) -> String {
    let add = "No model provider is configured; add one in Settings";
    match daemon.zip(crate::provider::first_sign_in()) {
        Some((daemon, account)) => {
            format!("{add}, or sign in with `{daemon} sign-in code {account}`")
        }
        None => add.to_owned(),
    }
}

fn review_sharing(daemon: Option<&str>, account: &str) -> String {
    let review = "Review data sharing before you try again";
    match daemon {
        Some(daemon) => {
            format!("{review}, in Settings or with `{daemon} sign-in sharing {account}`.")
        }
        None => format!("{review}."),
    }
}

/// Model listings and the model ids they hold, cached for routing and for
/// nickname resolution: a handle on the state it shares. The handle the host
/// keeps owns the listings in flight (`flight`) and aborts them when it goes;
/// the handle each flight's task holds does not, so no flight outlives the
/// catalog.
pub struct Catalog {
    shared: Arc<CatalogState>,
    owner: bool,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            shared: Arc::default(),
            owner: true,
        }
    }
}

impl std::ops::Deref for Catalog {
    type Target = CatalogState;

    fn deref(&self) -> &CatalogState {
        &self.shared
    }
}

impl Drop for Catalog {
    fn drop(&mut self) {
        if self.owner {
            for flight in self.shared.flights.lock().drain(..) {
                flight.abort.abort();
            }
        }
    }
}

/// What every handle on one `Catalog` shares.
#[derive(Default)]
pub struct CatalogState {
    pub accounts: Accounts,
    listings: Mutex<HashMap<Listing, Arc<Slot>>>,
    /// Every listed model reference across providers, for nickname
    /// resolution, and the providers it was listed for.
    listed: Mutex<Option<Listed>>,
    /// The model the last connection check that passed answered on, as a
    /// reference (`check_connection`).
    answered: Mutex<Option<String>>,
    /// The last successful listing as kept across starts, and the file it
    /// is kept in; without one, none is kept (`keeping_listing`).
    /// Each kept listing has a generation, counting up as what it names
    /// changes; `written` is the newest generation on disk, which only the
    /// blocking writer takes, through its write (`saved_listing::save_in_order`).
    saved: Mutex<Option<(u64, crate::saved_listing::SavedListing)>>,
    saved_file: Option<PathBuf>,
    written: Arc<Mutex<u64>>,
    /// The listings in flight (`Catalog::flight`), and the id the next one
    /// takes.
    flights: Mutex<Vec<Flight>>,
    flight_ids: AtomicU64,
    /// Captured in Config before callers clone it. The flights lock serializes
    /// key changes with registration, publication and delivery.
    key_generation: AtomicU64,
    /// Explicit per-account / per-provider epochs and shared backoff gates.
    /// Shared with `EpochSession` so active retries check the current epoch
    /// in memory without secret I/O.
    ///
    /// Canonical lock order (strictly acyclic):
    /// - `State::notices_publisher` -> `State::notices`
    /// - `CatalogState::account_epochs` -> `State::notices` -> `SharedBackoff`
    /// - `CatalogState::account_epochs` -> driver session locks (`sign_ins` / `chatgpt`)
    account_epochs: Arc<Mutex<HashMap<String, AccountEpochEntry>>>,
    /// How many callers joined a listing in flight, for tests.
    #[cfg(test)]
    joined: std::sync::atomic::AtomicUsize,
}

/// Driver-reported in-memory session revision for OAuth and ChatGPT accounts,
/// used to detect real credential changes (sign-in, sign-out, switch, re-auth)
/// without bumping on routine token refreshes or unrelated error text updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceRevision {
    pub generation: u64,
    pub signed_in: bool,
    pub requires_reauth: bool,
    pub blocked: bool,
    pub account_id: Option<String>,
}

struct AccountEpochEntry {
    epoch: u64,
    backoff: Arc<SharedBackoff>,
    source: Option<SourceRevision>,
}

impl AccountEpochEntry {
    fn new() -> Self {
        Self {
            epoch: 1,
            backoff: Arc::new(SharedBackoff::new()),
            source: None,
        }
    }
}

impl CatalogState {
    /// Captures the current explicit epoch and shared backoff gate for
    /// `scope_key` in memory (never reads secrets).
    pub(crate) fn account_epoch_and_backoff(&self, scope_key: &str) -> (u64, Arc<SharedBackoff>) {
        let mut entries = self.account_epochs.lock();
        let entry = entries
            .entry(scope_key.to_owned())
            .or_insert_with(AccountEpochEntry::new);
        (entry.epoch, entry.backoff.clone())
    }

    pub(crate) fn current_epoch(&self, scope_key: &str) -> u64 {
        self.account_epochs
            .lock()
            .get(scope_key)
            .map_or(1, |entry| entry.epoch)
    }

    /// Read-only busy check for background polls (such as usage-limit meters)
    /// that must not allocate entries.
    pub(crate) fn is_backoff_busy(&self, scope_key: &str) -> bool {
        self.account_epochs
            .lock()
            .get(scope_key)
            .is_some_and(|entry| entry.backoff.is_busy())
    }

    /// Records the initial driver revision for `scope_key` if not yet seeded,
    /// without bumping its epoch.
    pub(crate) fn seed_source_revision(&self, scope_key: &str, rev: SourceRevision) {
        let mut entries = self.account_epochs.lock();
        let entry = entries
            .entry(scope_key.to_owned())
            .or_insert_with(AccountEpochEntry::new);
        if entry.source.is_none() {
            entry.source = Some(rev);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_backoff(&self, scope_key: &str, backoff: Arc<SharedBackoff>) {
        let mut entries = self.account_epochs.lock();
        let entry = entries
            .entry(scope_key.to_owned())
            .or_insert_with(AccountEpochEntry::new);
        entry.backoff = backoff;
    }
}

/// Scope key for a session-backed account (`"session:<account>"`).
pub(crate) fn session_scope_key(account: &str) -> String {
    format!("session:{account}")
}

fn provider_scope_key(provider: &Provider) -> String {
    match provider.account() {
        Some(account) => session_scope_key(account),
        None => format!("provider:{}", provider.id),
    }
}

/// Atomically advances `scope_key`'s explicit epoch, replaces its shared
/// backoff gate with a fresh one, and withdraws any status notice for
/// `notice_tag` under the canonical `account_epochs -> notices` lock order.
pub(crate) fn reset_account_state(core: &Core, scope_key: &str, notice_tag: &str) -> u64 {
    let (new_epoch, withdrew) = {
        let mut entries = core.state.catalog.account_epochs.lock();
        let entry = entries
            .entry(scope_key.to_owned())
            .or_insert_with(AccountEpochEntry::new);
        entry.epoch = entry.epoch.saturating_add(1);
        entry.backoff = Arc::new(SharedBackoff::new());
        let mut notices = core.state.notices.lock();
        let before = notices.len();
        notices.retain(|notice| notice.account.as_deref() != Some(notice_tag));
        (entry.epoch, notices.len() != before)
    };
    if withdrew {
        crate::errors::emit_notices(core);
    }
    new_epoch
}

/// Explicit in-daemon credential-change event for session account `account`
/// (API key added, replaced, or removed in settings).
pub(crate) fn credential_changed(core: &Core, account: &str) -> u64 {
    reset_account_state(
        core,
        &session_scope_key(account),
        &status_notice_account_for(account),
    )
}

/// Explicit in-daemon credential-change event for a standalone non-session
/// provider (`provider:<id>`).
pub(crate) fn provider_credential_changed(core: &Core, provider_id: &str) -> u64 {
    reset_account_state(
        core,
        &format!("provider:{provider_id}"),
        &format!("status:provider:{provider_id}"),
    )
}

/// Advances `account`'s explicit epoch and atomically resets its backoff gate
/// and status notices if and only if its driver-reported `SourceRevision`
/// moved forward (strictly monotonic on `generation`, ignoring any delayed
/// callback with `rev.generation < prev.generation` or equal revision).
///
/// `read_rev` runs under `account_epochs` so overlapping driver notifications
/// observe the latest in-memory session state in lock order (`account_epochs`
/// -> driver session lock, zero secret or disk I/O).
///
/// Returns the new epoch if it moved.
pub(crate) fn sync_session_source(
    core: &Core,
    account: &str,
    read_rev: impl FnOnce() -> SourceRevision,
) -> Option<u64> {
    let scope_key = session_scope_key(account);
    let notice_tag = status_notice_account_for(account);
    let (epoch, withdrew) = {
        let mut entries = core.state.catalog.account_epochs.lock();
        let rev = read_rev();
        let entry = entries
            .entry(scope_key)
            .or_insert_with(AccountEpochEntry::new);
        if let Some(prev) = entry.source.as_ref()
            && (rev.generation < prev.generation || *prev == rev)
        {
            return None;
        }
        entry.source = Some(rev);
        entry.epoch = entry.epoch.saturating_add(1);
        entry.backoff = Arc::new(SharedBackoff::new());
        let mut notices = core.state.notices.lock();
        let before = notices.len();
        notices.retain(|notice| notice.account.as_deref() != Some(notice_tag.as_str()));
        (entry.epoch, notices.len() != before)
    };
    if withdrew {
        crate::errors::emit_notices(core);
    }
    Some(epoch)
}

/// Returns true if the notice was published. The account epoch and any
/// refusal must still be current: neither recovered nor superseded. Check
/// both under the `account_epochs -> notices -> SharedBackoff` lock order.
fn show_status_notice_for_epoch(
    core: &Core,
    scope_key: &str,
    expected_epoch: u64,
    refusal: Option<(&SharedBackoff, Option<u64>)>,
    notice: crate::errors::Notice,
) -> bool {
    {
        let entries = core.state.catalog.account_epochs.lock();
        let current_epoch = entries.get(scope_key).map_or(1, |entry| entry.epoch);
        if current_epoch != expected_epoch {
            return false;
        }
        let mut notices = core.state.notices.lock();
        if let Some((backoff, refusal_generation)) = refusal {
            let still_current = match refusal_generation {
                Some(generation) => backoff.is_refusal_current(generation),
                None => backoff.has_unrecovered_refusal(),
            };
            if !still_current {
                return false;
            }
        }
        crate::errors::insert_notice_locked(&mut notices, notice);
    }
    crate::errors::emit_notices(core);
    true
}

/// Withdraws any status notice for `notice_tag` only if `scope_key`'s explicit
/// epoch is still `expected_epoch` and `backoff` has no unrecovered refusal,
/// checked atomically under `account_epochs -> notices -> backoff`.
fn withdraw_status_notice_for_epoch(
    core: &Core,
    scope_key: &str,
    expected_epoch: u64,
    notice_tag: &str,
    backoff: &SharedBackoff,
) {
    let withdrew = {
        let entries = core.state.catalog.account_epochs.lock();
        let current_epoch = entries.get(scope_key).map_or(1, |entry| entry.epoch);
        if current_epoch != expected_epoch {
            return;
        }
        let mut notices = core.state.notices.lock();
        if !notices
            .iter()
            .any(|notice| notice.account.as_deref() == Some(notice_tag))
        {
            return;
        }
        if backoff.has_unrecovered_refusal() {
            return;
        }
        notices.retain(|notice| notice.account.as_deref() != Some(notice_tag));
        true
    };
    if withdrew {
        crate::errors::emit_notices(core);
    }
}

/// Per-thread trace isolation for a sharing-capable preset's own service
/// origin: emits `"no-store"` on every inference attempt for locked threads
/// (and threadless requests), omits the header for unlocked threads so the
/// service decides by account (free accounts trace normally, paid accounts
/// fail closed via `auto_no_trace`), and permanently locks the thread to
/// `no_trace = true` on a positive no-trace signal (`x-river-pilot-no-trace: 1`,
/// or `x-river-pilot-trace-state` present with any value other than `"allow"`).
/// Missing response headers leave thread state unchanged.
pub(crate) struct ThreadTrace {
    core: Core,
    account_name: String,
    account_label: String,
    thread_id: Option<String>,
    service_origin: reqwest::Url,
    request_header: reqwest::header::HeaderName,
    response_header: reqwest::header::HeaderName,
    trace_state_header: reqwest::header::HeaderName,
    locked: std::sync::atomic::AtomicBool,
}

impl ThreadTrace {
    pub(crate) fn for_provider(
        core: &Core,
        provider: &Provider,
        thread_id: Option<&str>,
        presets: &[crate::provider::Preset],
    ) -> Option<Self> {
        let preset = presets.iter().find(|preset| preset.id == provider.preset)?;
        if preset.connect != crate::provider::Connect::SignIn
            || preset.oauth.is_none()
            || provider.account() != Some(preset.sign_in.as_str())
        {
            return None;
        }
        let sharing = preset.sharing.as_ref()?;
        if sharing.trace_header.is_empty()
            || sharing.no_trace_response_header.is_empty()
            || sharing.trace_state_response_header.is_empty()
        {
            return None;
        }
        if !crate::provider::same_origin(&provider.base_url, &sharing.url) {
            return None;
        }
        let service_origin = reqwest::Url::parse(&sharing.url).ok()?;
        let request_header =
            reqwest::header::HeaderName::from_bytes(sharing.trace_header.as_bytes()).ok()?;
        let response_header =
            reqwest::header::HeaderName::from_bytes(sharing.no_trace_response_header.as_bytes())
                .ok()?;
        let trace_state_header =
            reqwest::header::HeaderName::from_bytes(sharing.trace_state_response_header.as_bytes())
                .ok()?;
        let initial_locked = match thread_id {
            Some(tid) => {
                core.state.no_trace_threads.lock().contains(tid)
                    || core.state.reader.lock().is_no_trace(tid).unwrap_or(true)
            }
            None => true,
        };
        Some(Self {
            core: core.clone(),
            account_name: preset.sign_in.clone(),
            account_label: preset.name.clone(),
            thread_id: thread_id.map(str::to_owned),
            service_origin,
            request_header,
            response_header,
            trace_state_header,
            locked: std::sync::atomic::AtomicBool::new(initial_locked),
        })
    }

    fn persist_lock(&self, tid: &str) {
        let locked = { self.core.state.store.lock().lock_no_trace(tid) };
        match locked {
            Ok(Some(updated)) => {
                self.core.state.pending_no_trace_persist.lock().remove(tid);
                let _ = crate::warps::emit_threads(&self.core, std::slice::from_ref(&updated));
            }
            Ok(None) => {
                self.core.state.pending_no_trace_persist.lock().remove(tid);
            }
            Err(error) => {
                self.core
                    .state
                    .pending_no_trace_persist
                    .lock()
                    .insert(tid.to_owned());
                tracing::warn!(%error, thread = %tid, "persisting thread no-trace lock failed");
            }
        }
    }

    pub(crate) fn reconcile_credentials(
        &self,
        credentials: &river_pilot_harness::SessionCredentials,
        expected_epoch: Option<(&str, u64)>,
    ) -> Result<()> {
        let retry_msg = || {
            format!(
                "River Pilot couldn't save a change to your {} account. Try again.",
                self.account_label
            )
        };
        let subject = crate::oauth::Session::jwt_subject(&credentials.access_token)
            .ok_or_else(|| anyhow::anyhow!(retry_msg()))?;
        reconcile_trace_account_in(
            &self.core,
            &self.account_name,
            Some(&subject),
            expected_epoch,
        )
        .map_err(|error| {
            tracing::warn!(%error, account = %self.account_name, "reconciling trace account failed");
            anyhow::anyhow!(retry_msg())
        })
    }

    pub(crate) fn request_headers(
        &self,
    ) -> Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)> {
        use std::sync::atomic::Ordering;
        let in_memory_locked = self
            .thread_id
            .as_deref()
            .is_some_and(|tid| self.core.state.no_trace_threads.lock().contains(tid));
        let send_no_store = if self.locked.load(Ordering::Acquire) || in_memory_locked {
            if let Some(tid) = self.thread_id.as_deref()
                && self
                    .core
                    .state
                    .pending_no_trace_persist
                    .lock()
                    .contains(tid)
            {
                self.persist_lock(tid);
            }
            true
        } else if let Some(tid) = self.thread_id.as_deref() {
            match self.core.state.reader.lock().is_no_trace(tid) {
                Ok(false) => false,
                Ok(true) => {
                    self.locked.store(true, Ordering::Release);
                    true
                }
                Err(_) => true,
            }
        } else {
            true
        };
        if !send_no_store {
            return Vec::new();
        }
        vec![(
            self.request_header.clone(),
            reqwest::header::HeaderValue::from_static("no-store"),
        )]
    }

    pub(crate) fn observe_response(
        &self,
        url: &reqwest::Url,
        _status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) {
        use std::sync::atomic::Ordering;
        if url.origin() != self.service_origin.origin() {
            return;
        }
        let marked_no_trace = headers
            .get_all(&self.response_header)
            .iter()
            .any(|v| v.to_str().ok().is_some_and(|raw| raw.trim() == "1"));
        let state_present = headers.contains_key(&self.trace_state_header);
        let mut state_vals = headers.get_all(&self.trace_state_header).iter();
        let state_confirmed_allow = matches!(
            (state_vals.next(), state_vals.next()),
            (Some(v), None) if v.to_str().ok() == Some("allow")
        );
        // Lock ONLY on a positive signal; missing headers never set `no_trace`.
        if !(marked_no_trace || (state_present && !state_confirmed_allow)) {
            return;
        }
        self.locked.store(true, Ordering::Release);
        let Some(tid) = self.thread_id.as_deref() else {
            return;
        };
        let newly_locked = self
            .core
            .state
            .no_trace_threads
            .lock()
            .insert(tid.to_owned());
        if newly_locked
            || self
                .core
                .state
                .pending_no_trace_persist
                .lock()
                .contains(tid)
        {
            self.persist_lock(tid);
        }
    }
}

pub(crate) fn reconcile_trace_account_in(
    core: &Core,
    account: &str,
    expected_subject: Option<&str>,
    expected_epoch: Option<(&str, u64)>,
) -> Result<()> {
    let locked = {
        let mut store = core.state.store.lock();
        if let Some((scope_key, expected)) = expected_epoch {
            let current = core
                .state
                .catalog
                .account_epochs
                .lock()
                .get(scope_key)
                .map_or(1, |entry| entry.epoch);
            anyhow::ensure!(current == expected, "sign-in epoch changed");
        }
        let live_subject = core
            .state
            .sign_ins
            .get(account)
            .ok()
            .and_then(|session| session.access_token_subject());
        let subject = match expected_subject {
            Some(expected) => {
                anyhow::ensure!(
                    live_subject.as_deref() == Some(expected),
                    "signed-in account changed"
                );
                expected.to_owned()
            }
            None => match live_subject {
                Some(sub) => sub,
                None => return Ok(()),
            },
        };
        store.reconcile_trace_account(account, &subject)?
    };
    if !locked.is_empty() {
        let mut in_mem = core.state.no_trace_threads.lock();
        let mut pending = core.state.pending_no_trace_persist.lock();
        for t in &locked {
            in_mem.insert(t.id.clone());
            pending.remove(&t.id);
        }
        drop((in_mem, pending));
        let _ = crate::warps::emit_threads(core, &locked);
    }
    Ok(())
}

pub(crate) fn reconcile_sharing_sign_in_with(
    core: &Core,
    account: &str,
    presets: &[crate::provider::Preset],
) {
    if presets.iter().any(|p| {
        p.sign_in == account
            && p.sharing
                .as_ref()
                .is_some_and(|s| !s.trace_header.is_empty())
    }) && let Err(e) = reconcile_trace_account_in(core, account, None, None)
    {
        tracing::warn!(error = %e, %account, "reconciling trace account on sign-in failed");
    }
}

struct ThreadTraceSession {
    inner: Arc<dyn SessionAuth>,
    trace: ThreadTrace,
}

impl SessionAuth for ThreadTraceSession {
    fn credentials<'a>(
        &'a self,
        rejected: Option<&'a str>,
    ) -> BoxFuture<'a, Result<river_pilot_harness::SessionCredentials>> {
        Box::pin(async move {
            let credentials = self.inner.credentials(rejected).await?;
            self.trace.reconcile_credentials(&credentials, None)?;
            Ok(credentials)
        })
    }

    fn observe_response(&self, url: &reqwest::Url, headers: &reqwest::header::HeaderMap) {
        self.inner.observe_response(url, headers);
    }

    fn observe_headers(
        &self,
        url: &reqwest::Url,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) {
        self.inner.observe_headers(url, status, headers);
        self.trace.observe_response(url, status, headers);
    }

    fn rejected(&self, status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> bool {
        self.inner.rejected(status, headers)
    }

    fn conversation_headers(&self, key: &str) -> Vec<(String, String)> {
        self.inner.conversation_headers(key)
    }

    fn request_headers(&self) -> Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)> {
        let mut headers = self.inner.request_headers();
        headers.extend(self.trace.request_headers());
        headers
    }
}

/// Wraps `session` with per-thread trace isolation when `provider` targets a
/// sharing-capable preset's own service origin; leaves every other provider
/// completely untouched.
pub(crate) fn with_thread_trace(
    core: &Core,
    provider: &Provider,
    thread_id: &str,
    session: Option<Arc<dyn SessionAuth>>,
    presets: &[crate::provider::Preset],
) -> Option<Arc<dyn SessionAuth>> {
    match (
        session,
        ThreadTrace::for_provider(core, provider, Some(thread_id), presets),
    ) {
        (Some(inner), Some(trace)) => Some(Arc::new(ThreadTraceSession { inner, trace })),
        (session, _) => session,
    }
}

/// Builds the epoch-pinned `SessionAuth` for `provider`. For pinned accounts
/// (such as saved API keys), reads the secret strictly OUTSIDE every lock and
/// strictly AFTER the caller has captured `expected_epoch` so an old secret
/// can never pair with a newer epoch.
#[cfg(all(test, river_pilot_chatgpt_sign_in))]
fn scoped_session(
    core: &Core,
    provider: &Provider,
    scope_key: &str,
    expected_epoch: u64,
) -> Option<Arc<dyn SessionAuth>> {
    scoped_session_for(
        core,
        provider,
        scope_key,
        expected_epoch,
        None,
        crate::provider::presets(),
    )
}

fn scoped_session_for(
    core: &Core,
    provider: &Provider,
    scope_key: &str,
    expected_epoch: u64,
    thread_id: Option<&str>,
    presets: &[crate::provider::Preset],
) -> Option<Arc<dyn SessionAuth>> {
    let state = &core.state;
    let account_name = provider.account()?;
    let account = state.catalog.accounts.get(account_name)?;
    let label = account.label();
    let inner: Arc<dyn SessionAuth> = if account.pins() {
        account
            .clone()
            .pinned()
            .map(|(pinned, _)| pinned)
            .unwrap_or(account)
    } else {
        account
    };
    Some(Arc::new(EpochSession {
        advice: presets
            .iter()
            .find(|preset| preset.id == provider.preset)
            .and_then(|p| crate::provider_billing::VersionAdvice::for_preset(core, p)),
        trace: ThreadTrace::for_provider(core, provider, thread_id, presets),
        inner,
        label,
        account_epochs: state.catalog.account_epochs.clone(),
        scope_key: scope_key.to_owned(),
        expected_epoch,
    }))
}

/// Pins a session's `SessionAuth` to the explicit `AccountEpoch` captured when
/// its client and `SharedBackoff` were bound so mid-backoff sign-out, account
/// switch, or API-key replacement stops retries immediately in memory without
/// reading secrets under any lock.
struct EpochSession {
    advice: Option<crate::provider_billing::VersionAdvice>,
    trace: Option<ThreadTrace>,
    inner: Arc<dyn SessionAuth>,
    label: String,
    account_epochs: Arc<Mutex<HashMap<String, AccountEpochEntry>>>,
    scope_key: String,
    expected_epoch: u64,
}

impl SessionAuth for EpochSession {
    fn observe_response(&self, url: &reqwest::Url, headers: &reqwest::header::HeaderMap) {
        self.inner.observe_response(url, headers);
        if let Some(advice) = &self.advice {
            advice.observe(url, headers);
        }
    }

    fn observe_headers(
        &self,
        url: &reqwest::Url,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) {
        self.inner.observe_headers(url, status, headers);
        if let Some(trace) = &self.trace {
            trace.observe_response(url, status, headers);
        }
    }

    fn credentials<'a>(
        &'a self,
        rejected: Option<&'a str>,
    ) -> BoxFuture<'a, Result<river_pilot_harness::SessionCredentials>> {
        Box::pin(async move {
            let current = || {
                self.account_epochs
                    .lock()
                    .get(&self.scope_key)
                    .map_or(1, |entry| entry.epoch)
            };
            anyhow::ensure!(
                current() == self.expected_epoch,
                "{} sign-in changed; send the thread a message to retry",
                self.label
            );
            let credentials = self.inner.credentials(rejected).await?;
            anyhow::ensure!(
                current() == self.expected_epoch,
                "{} sign-in changed; send the thread a message to retry",
                self.label
            );
            if let Some(trace) = &self.trace {
                trace.reconcile_credentials(
                    &credentials,
                    Some((&self.scope_key, self.expected_epoch)),
                )?;
            }
            Ok(credentials)
        })
    }

    fn rejected(&self, status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> bool {
        self.inner.rejected(status, headers)
    }

    fn conversation_headers(&self, key: &str) -> Vec<(String, String)> {
        self.inner.conversation_headers(key)
    }

    fn request_headers(&self) -> Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)> {
        let mut headers = self.inner.request_headers();
        if let Some(trace) = &self.trace {
            headers.extend(trace.request_headers());
        }
        headers
    }
}

/// A listing's result once it ends, for every caller that awaits it.
pub(crate) type Landed = tokio::sync::watch::Receiver<Option<Arc<Result<Value, String>>>>;

/// One listing of every provider, in flight as a task the catalog owns:
/// what it lists, its result once it ends, and its task.
struct Flight {
    id: u64,
    providers: Vec<(Provider, Option<u64>)>,
    mode: ListMode,
    key_generation: u64,
    /// Whether nothing it lists is kept (`Config::supposed`).
    supposed: bool,
    done: Landed,
    abort: tokio::task::AbortHandle,
}

/// Takes a flight off the catalog when its task ends, however it ends.
struct Landing<'a> {
    flights: &'a Mutex<Vec<Flight>>,
    id: u64,
}

impl Drop for Landing<'_> {
    fn drop(&mut self) {
        self.flights.lock().retain(|flight| flight.id != self.id);
    }
}

struct Listed {
    loaded: Instant,
    /// The providers as listed, each with its sign-in (`listed_for`): a
    /// change to either makes the references stale.
    providers: Vec<(Provider, Option<u64>)>,
    ids: Vec<String>,
    /// The picker rows published with these exact references, unless a
    /// provider failed to answer. Individual provider slots can advance
    /// before the whole listing is ready.
    rows: Option<Vec<Value>>,
}

/// What one listing request reads: the same listing serves every provider
/// that asks the same server with the same credential.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Listing {
    /// Where the listing is read and with what credential; for a
    /// `models.url`, which names where, only the credential and its scheme.
    endpoint: river_pilot_harness::Endpoint,
    /// The wire API whose own listing is read; none for a `models.url`,
    /// which every wire API reads the same way.
    api: Option<Api>,
    url: Option<String>,
    /// The `anthropic-beta` flags a Messages listing carries
    /// (`Dialect::betas`), which may change what the server lists.
    betas: Vec<String>,
    /// Fixed custom provider headers from `api-keys/provider-headers.toml`.
    headers: crate::provider::CustomHeaders,
    /// The field each model's offer is read from (`offer_field`).
    offer_field: Option<&'static str>,
    /// The sign-in it is read on (`Account::sign_in`).
    sign_in: u64,
}

struct CachedModels {
    loaded: Instant,
    models: Vec<ModelEntry>,
}

/// One refresh at a time. Routing reads the last successful snapshot even
/// while another task is fetching the next one over the network.
#[derive(Default)]
struct Slot {
    cached: RwLock<Option<CachedModels>>,
    /// Whether the list's server takes zstd requests, as the last list said
    /// or a request refused since.
    zstd: ZstdRequests,
    refresh: tokio::sync::Mutex<Option<Failed>>,
}

/// When a listing request failed and why, and whether it ran out of the
/// listing budget, which answers with the failure even where a stale
/// listing would serve.
struct Failed {
    at: Instant,
    error: String,
    timed_out: bool,
    background: bool,
}

const LISTING_TTL: Duration = Duration::from_secs(900);

// A picker can discover a new model sooner than routing needs to list again.
// Match the window's cache, so repeated opens across clients cost at most one
// background request per listing and minute, even when the provider fails.
const PICKER_AGE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListMode {
    Cached,
    Fresh,
    /// Serve each unexpired slot immediately. Cold and expired slots list inline.
    Picker,
    /// Check only those warm slots due for another look.
    Recheck,
}

impl ListMode {
    pub(crate) fn requested(fresh: bool) -> Self {
        if fresh { Self::Fresh } else { Self::Cached }
    }
}

impl Slot {
    fn needs_check(&self) -> bool {
        self.cached
            .read()
            .as_ref()
            .is_some_and(|entry| entry.loaded.elapsed() >= PICKER_AGE)
            && self.refresh.try_lock().is_ok_and(|failure| {
                failure
                    .as_ref()
                    .is_none_or(|failed| failed.at.elapsed() >= PICKER_AGE)
            })
    }
}

/// How long one provider's listing may take before it fails
/// (`Catalog::listing`). Providers list side by side, so a model list
/// answers within about this long, a stalled provider's error among the
/// others' models. A linked host's list is waited for this long and a margin
/// (`session::Request::peer_timeout`).
pub(crate) const LISTING_TIMEOUT: Duration = Duration::from_secs(30);

/// How long what a person does waits for a provider that may still hang: a
/// new thread, for a listing made again (`Catalog::default_for_create`), and
/// a sign-out by a linked host, for new threads to move (`LinkedSignIns`).
/// One that works answers at once. One that hangs must not hold up a new
/// thread, which the iPhone app gives up on after 18 seconds.
pub(crate) const HANGING_WAIT: Duration = Duration::from_secs(5);

/// Budget bound for model recovery and listing. In production this is a
/// monotonic deadline (`At`); tests may also drive expiration explicitly
/// (`Signal`) so concurrent listing tests never race real I/O against a short
/// wall-clock timer.
#[derive(Clone)]
pub(crate) enum Deadline {
    At(tokio::time::Instant),
    #[cfg(test)]
    Signal(futures_util::future::Shared<futures_util::future::BoxFuture<'static, ()>>),
}

impl Deadline {
    pub(crate) async fn run<F: std::future::Future>(
        &self,
        fut: F,
    ) -> std::result::Result<F::Output, ()> {
        match self {
            Self::At(at) => tokio::time::timeout_at(*at, fut).await.map_err(|_| ()),
            #[cfg(test)]
            Self::Signal(sig) => {
                tokio::select! {
                    biased;
                    out = fut => Ok(out),
                    () = sig.clone() => Err(()),
                }
            }
        }
    }
}

impl Catalog {
    pub fn new(accounts: Accounts) -> Self {
        Self {
            shared: Arc::new(CatalogState {
                accounts,
                ..CatalogState::default()
            }),
            owner: true,
        }
    }

    /// A handle on the same catalog that owns nothing: what a flight's task
    /// holds.
    fn handle(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            owner: false,
        }
    }

    /// This catalog, keeping its last successful listing in `file` across
    /// starts (`crate::saved_listing`). A file that cannot be trusted
    /// proves nothing, as if there were none.
    #[must_use]
    pub fn keeping_listing(mut self, file: PathBuf) -> Self {
        let saved = crate::saved_listing::load(&file);
        let state = Arc::get_mut(&mut self.shared)
            .expect("a catalog takes its kept listing before it is shared");
        *state.written.lock() = u64::from(saved.is_some());
        *state.saved.get_mut() = saved.map(|saved| (1, saved));
        state.saved_file = Some(file);
        self
    }

    /// A saved key changes behind a stable session handle. Detach its slots so
    /// writers already holding one can only fill the old slot. Serialize with
    /// publication as well: abort alone cannot stop a task between awaits.
    pub(crate) fn forget_keys(&self, path: &Path, accounts: &BTreeSet<&str>) -> u64 {
        if accounts.is_empty() {
            return self.key_generation.load(Ordering::Relaxed);
        }
        // Before the first save the same provider may have used an environment
        // variable or a file. That listing has no session handle to compare.
        let affected = |provider: &Provider| {
            provider.account().is_some_and(|a| accounts.contains(a))
                || accounts.contains(crate::api_keys::account_for(path, &provider.id).as_str())
        };
        let pending = {
            let mut flights = self.flights.lock();
            self.key_generation.fetch_add(1, Ordering::Relaxed);
            flights.retain(|flight| {
                let cancel = flight.providers.iter().any(|(p, _)| affected(p));
                if cancel {
                    flight.abort.abort();
                }
                !cancel
            });
            self.listings.lock().retain(|key, _| {
                !matches!(&key.endpoint.credential, river_pilot_harness::Credential::Session(account) if accounts.contains(account.as_str()))
            });
            if let Some(listed) = self.listed.lock().as_mut() {
                listed.providers.retain(|(provider, _)| {
                    if !affected(provider) {
                        return true;
                    }
                    listed.rows = None;
                    let prefix = format!("{}/", provider.id);
                    listed.ids.retain(|id| !id.starts_with(&prefix));
                    false
                });
            }
            self.saved.lock().as_mut().and_then(|(generation, saved)| {
                if !saved.forget_keys(path, accounts) {
                    return None;
                }
                *generation += 1;
                Some((*generation, saved.clone()))
            })
        };
        if let Some((generation, newest)) = pending {
            self.write_listing(generation, newest);
        }
        self.key_generation.load(Ordering::Relaxed)
    }

    /// The listing of every provider in `config` (`crate::app::list_models`)
    /// that answers this ask, and whether it started now: the one in flight
    /// that serves it (the same providers, fresh when this asks for fresh),
    /// which it joins, else a new one. Each runs as a task the catalog owns
    /// and ends within one listing budget from its own start: a caller that
    /// goes away drops its own wait and nothing else, so the listing still
    /// answers the others and is kept. A caller none serves never waits on
    /// another's listing; each provider's request is still shared (`listing`).
    /// It spawns: call it with no store lock held.
    pub(crate) fn flight(&self, config: &Config, mode: ListMode) -> (Landed, bool) {
        let providers = self.listed_for(config);
        let mut flights = self.flights.lock();
        if config.key_generation != self.key_generation.load(Ordering::Relaxed) {
            let stale = Err("Provider keys changed before listing models".to_owned());
            return (tokio::sync::watch::channel(Some(Arc::new(stale))).1, false);
        }
        if let Some(flight) = flights.iter().find(|flight| {
            flight.key_generation == config.key_generation
                && flight.supposed == config.supposed
                && flight.providers == providers
                && (flight.mode == mode
                    || (flight.mode == ListMode::Fresh
                        && matches!(mode, ListMode::Cached | ListMode::Recheck)))
        }) {
            #[cfg(test)]
            self.joined.fetch_add(1, Ordering::AcqRel);
            return (flight.done.clone(), false);
        }
        let (sender, done) = tokio::sync::watch::channel(None);
        let id = self.flight_ids.fetch_add(1, Ordering::AcqRel);
        let catalog = self.handle();
        let (key_generation, supposed) = (config.key_generation, config.supposed);
        let config = config.clone();
        let task = tokio::spawn(async move {
            let landing = Landing {
                flights: &catalog.flights,
                id,
            };
            let result = crate::app::list_models(&config, &catalog, mode).await;
            let result = Arc::new(result.map_err(|error| format!("{error:#}")));
            let flights = catalog.flights.lock();
            if flights.iter().any(|flight| flight.id == id) {
                sender.send_replace(Some(result));
            }
            drop(flights);
            drop(landing);
        });
        flights.push(Flight {
            id,
            providers,
            mode,
            key_generation,
            supposed,
            done: done.clone(),
            abort: task.abort_handle(),
        });
        (done, true)
    }

    /// Lists `config`'s providers in the background, without waiting, so a
    /// create that took a saved reference as given (`listed_before`) still
    /// leaves the catalog, and the listing it keeps, current. It joins a
    /// listing in flight that serves it rather than starting another, so
    /// repeated ⌘N never stacks listings: whether it started one.
    pub fn refresh_listing(&self, config: &Config) -> bool {
        self.flight(config, ListMode::Cached).1
    }

    /// A cold picker can share the normal startup flight and publish its
    /// results. A warm picker only reads: it must not give old rows another
    /// fifteen minutes of routing life or overwrite a concurrent refresh.
    pub(crate) fn picker_mode(&self, config: &Config) -> ListMode {
        if config.providers.iter().any(|provider| {
            self.slot(provider)
                .is_some_and(|slot| slot.cached.read().is_some())
        }) {
            ListMode::Picker
        } else {
            ListMode::Cached
        }
    }

    /// A picker must not offer a reference before nickname resolution knows
    /// it. Use one complete publication until all providers finish checking.
    pub(crate) fn warm_picker(&self, config: &Config, mode: ListMode) -> Option<Vec<Value>> {
        let current = self.listed_for(config);
        let checking = self.flights.lock().iter().any(|flight| {
            flight.providers == current
                && matches!(flight.mode, ListMode::Fresh | ListMode::Recheck)
        });
        if mode == ListMode::Cached && !checking {
            return None;
        }
        let mut newest = None;
        for (provider, sign_in) in &current {
            if sign_in.is_some()
                && (provider.models.listed() || seat_listing_url(provider).is_some())
            {
                let slot = self.slot(provider)?;
                let loaded = slot.cached.read().as_ref()?.loaded;
                if loaded.elapsed() >= LISTING_TTL {
                    return None;
                }
                newest = newest.max(Some(loaded));
            }
        }
        let listed = self.listed.lock();
        let list = listed.as_ref()?;
        if list.providers != current
            || list.loaded.elapsed() >= LISTING_TTL
            || (!checking && newest.is_some_and(|at| at > list.loaded))
        {
            return None;
        }
        list.rows.clone()
    }

    pub(crate) fn recheck_picker(&self, config: &Config) {
        if config.providers.iter().any(|provider| {
            !self.accounts.signed_out(provider)
                && self.slot(provider).is_some_and(|slot| slot.needs_check())
        }) {
            self.flight(config, ListMode::Recheck);
        }
    }

    /// Whether the last successful listing, kept across starts, named
    /// `reference` exactly, for a provider configured as it was then and
    /// usable now: proof that it is an exact reference, without listing.
    /// A nickname or a bare model id is never one. Never lists or waits.
    pub fn listed_before(&self, config: &Config, reference: &str) -> bool {
        let Some((provider, _)) = crate::provider::split(&config.providers, reference) else {
            return false;
        };
        !self.usable(std::slice::from_ref(provider)).is_empty()
            && self
                .saved
                .lock()
                .as_ref()
                .is_some_and(|(_, saved)| saved.lists(provider, reference))
    }

    /// The models `provider` offers: its listing, kept by its filters, and
    /// its fixed models. A listing is cached for fifteen minutes and asked
    /// once at a time; `fresh` asks again. A provider whose account is not
    /// signed in offers none.
    pub async fn models(&self, provider: &Provider, fresh: bool) -> Result<Vec<ModelEntry>> {
        self.models_before(
            provider,
            fresh,
            tokio::time::Instant::now() + LISTING_TIMEOUT,
        )
        .await
    }

    /// Like `models`, sharing a caller-supplied `deadline` so recovery and
    /// listing fit in one budget while preserving `Catalog::listing`'s
    /// single-flight failure recording (`slot.refresh`).
    pub(crate) async fn models_before(
        &self,
        provider: &Provider,
        fresh: bool,
        deadline: tokio::time::Instant,
    ) -> Result<Vec<ModelEntry>> {
        self.models_until(
            provider,
            ListMode::requested(fresh),
            &Deadline::At(deadline),
        )
        .await
    }

    pub(crate) async fn models_until(
        &self,
        provider: &Provider,
        mode: ListMode,
        deadline: &Deadline,
    ) -> Result<Vec<ModelEntry>> {
        self.accounts.require_ready(provider)?;
        let listing = if provider.models.listed() {
            self.listing_until(provider, mode, deadline).await?
        } else if seat_listing_url(provider).is_some() {
            // What the sign-in lists only adds to the fixed models, so a
            // listing that fails takes none of them away.
            match self.listing_until(provider, mode, deadline).await {
                Ok(listing) => listing,
                Err(error) => {
                    warn!(provider = %provider.id, error = %format!("{error:#}"), "listing the sign-in's models failed; offering its fixed models");
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        Ok(self.offered(provider, listing))
    }

    fn excludes_fixed(&self, provider: &Provider, id: &str) -> bool {
        !provider.models.listed()
            && provider
                .account()
                .and_then(|name| self.accounts.get(name))
                .is_some_and(|account| account.excludes_fixed_model(id))
    }

    fn offered(&self, provider: &Provider, listing: Vec<ModelEntry>) -> Vec<ModelEntry> {
        let mut entries = offered(provider, listing);
        entries.retain(|entry| !self.excludes_fixed(provider, &entry.id));
        entries
    }

    /// `models` as far as it is known without asking anyone: the last
    /// listing, however old, or the fixed models of a provider that lists
    /// none. `None` while it has never been listed.
    fn known_models(&self, provider: &Provider) -> Option<Vec<ModelEntry>> {
        self.accounts.require_ready(provider).ok()?;
        let cached = || {
            let slot = self.slot(provider)?;
            let models = slot.cached.read().as_ref()?.models.clone();
            Some(models)
        };
        if !provider.models.listed() {
            // With what the sign-in last listed (`seat_listing_url`): in
            // this process, else as kept across starts, so a model only its
            // backend names is still known before the first listing.
            let listed = if seat_listing_url(provider).is_some() {
                cached().unwrap_or_else(|| self.kept_seat_models(provider))
            } else {
                Vec::new()
            };
            return Some(self.offered(provider, listed));
        }
        Some(offered(provider, cached()?))
    }

    /// What a sign-in's own catalog (`seat_listing_url`) named in the last
    /// successful listing kept across starts; nothing for any other
    /// provider.
    fn kept_seat_models(&self, provider: &Provider) -> Vec<ModelEntry> {
        if seat_listing_url(provider).is_none() {
            return Vec::new();
        }
        let ids = self
            .saved
            .lock()
            .as_ref()
            .map(|(_, saved)| saved.models(provider))
            .unwrap_or_default();
        ids.into_iter()
            .map(|id| ModelEntry {
                id,
                ..ModelEntry::default()
            })
            .collect()
    }

    /// Catalog metadata is advisory. Never wait for a refresh (or start a
    /// network request) on the path that starts a turn on a named model.
    fn known_chat(
        &self,
        provider: &Provider,
        id: &str,
    ) -> Option<river_pilot_harness::responses::ChatCapabilities> {
        if !provider.open_router() || !provider.models.listed() {
            return None;
        }
        let slot = self.slot(provider)?;
        let cached = slot.cached.read();
        let entry = cached
            .as_ref()?
            .models
            .iter()
            .find(|entry| entry.id == id)?;
        Some(entry.chat.clone())
    }

    /// Whether `provider`'s current offered models are known without a network
    /// fetch, and if so, the `owned_by` value `route()` would see for `id`.
    /// `None` means the catalog is not yet known (uncached listing or unready
    /// account), whereas `Some(None)` means the catalog is known and `id` has
    /// no owner (for example under `models.fixed` or an unowned entry).
    fn resolved_owner(&self, provider: &Provider, id: &str) -> Option<Option<String>> {
        let models = self.known_models(provider)?;
        Some(
            models
                .into_iter()
                .find(|entry| entry.id == id)
                .and_then(|entry| entry.owned_by),
        )
    }

    /// The provider in `config` that already offers `id` without waiting on
    /// any network fetch, using the same account readiness, model filters,
    /// fixed lists, and supplemental seat listings as `provider_for`. Returns
    /// `None` as soon as an earlier ready provider's listing is not yet cached
    /// so a later provider never shadows it.
    fn known_provider<'a>(&self, config: &'a Config, id: &str) -> Option<&'a Provider> {
        for provider in &config.providers {
            if self.excludes_fixed(provider, id) {
                return None;
            }
            if self.accounts.require_ready(provider).is_err() {
                continue;
            }
            let models = self.known_models(provider)?;
            if models.iter().any(|entry| entry.id == id) {
                return Some(provider);
            }
            if !provider.models.listed()
                && seat_listing_url(provider).is_some()
                && self
                    .slot(provider)
                    .is_none_or(|slot| slot.cached.read().is_none())
            {
                return None;
            }
        }
        None
    }

    /// The most bytes a request to `provider` may have, as its model list
    /// said last. None when it does not say: a 413 still does. Like
    /// `known_chat`, never waits on a list.
    fn max_request_bytes(&self, provider: &Provider) -> Option<u64> {
        let slot = self.slot(provider)?;
        let cached = slot.cached.read();
        // One answer for the whole list, so any entry has it.
        cached.as_ref()?.models.first()?.max_request_bytes
    }

    /// Set while `provider`'s service takes request bodies compressed with
    /// zstd: its last model list said so, and it has refused none since. Like
    /// `known_chat`, never waits on a list.
    fn zstd_requests(&self, provider: &Provider) -> Option<ZstdRequests> {
        let slot = self.slot(provider)?;
        slot.zstd.accepted().then(|| slot.zstd.clone())
    }

    /// Whether `provider`'s last cached listing flagged `id` with
    /// `prefers_search_tool: true`. Only presets that advertise a server
    /// model-offer field (`offer_field`) honor the flag, so third-party
    /// providers never receive it. Like `known_chat`, `max_request_bytes`,
    /// and `zstd_requests`, never waits on a list or starts a network request.
    fn known_prefers_search_tool(&self, provider: &Provider, id: &str) -> bool {
        if offer_field(provider).is_none() || self.accounts.require_ready(provider).is_err() {
            return false;
        }
        let Some(slot) = self.slot(provider) else {
            return false;
        };
        let cached = slot.cached.read();
        cached
            .as_ref()
            .and_then(|listed| {
                listed.models.iter().find(|entry| {
                    entry.id == id && provider.models.keeps(&entry.id, entry.owned_by.as_deref())
                })
            })
            .is_some_and(|entry| entry.prefers_search_tool)
    }

    /// Use a listed context length as the default only. An explicit choice,
    /// even one saved before the provider published metadata, still wins.
    pub(crate) fn session_window(&self, config: &Config, reference: &str, chosen: u64) -> u64 {
        if chosen == 0
            && config.configured_model(reference).is_none()
            && let Some((provider, id)) = crate::provider::split(&config.providers, reference)
            && let Some(length) = self
                .known_chat(provider, id)
                .and_then(|chat| chat.context_length)
        {
            return length;
        }
        config.window(reference, chosen)
    }

    async fn listing_until(
        &self,
        provider: &Provider,
        mode: ListMode,
        deadline: &Deadline,
    ) -> Result<Vec<ModelEntry>> {
        let key = self.listing_key(provider);
        let slot = self.listings.lock().entry(key).or_default().clone();
        // A background check holds the refresh lock across the network
        // request. Neither a picker nor a turn with valid metadata waits.
        if matches!(mode, ListMode::Cached | ListMode::Picker)
            && let Some(entry) = slot.cached.read().as_ref()
            && entry.loaded.elapsed() < LISTING_TTL
        {
            return Ok(entry.models.clone());
        }
        let fresh = mode == ListMode::Fresh;
        let asked = Instant::now();
        // Kept under the no-artificial-limits rule (confirmed by the
        // maintainer, 2026-11-24): a hung listing fails and is asked again
        // later, so nothing is lost.
        // Waiting for the request in flight and making one's own share one
        // budget, so a call ends within it however long it waited.
        let timed_out =
            || anyhow::anyhow!("Timed out listing {}'s models", provider.display_name());
        let fallback = |error, timeout: bool| {
            if (matches!(mode, ListMode::Picker | ListMode::Recheck) || (!fresh && !timeout))
                && let Some(stale) = slot.cached.read().as_ref()
            {
                warn!(provider = %provider.id, error = %format!("{error:#}"), "listing models failed; using the last listing");
                return Ok(stale.models.clone());
            }
            Err(error)
        };
        let Ok(mut failure) = deadline.run(slot.refresh.lock()).await else {
            return fallback(timed_out(), true);
        };
        // Check again under the slot lock: another client or another wire
        // API sharing the same endpoint may have just made the request.
        if mode == ListMode::Recheck {
            let cached = slot.cached.read();
            let entry = cached.as_ref().context("No listing to recheck")?;
            if entry.loaded.elapsed() < PICKER_AGE
                || failure
                    .as_ref()
                    .is_some_and(|failed| failed.at.elapsed() < PICKER_AGE)
            {
                return Ok(entry.models.clone());
            }
        } else if let Some(entry) = slot.cached.read().as_ref()
            && (entry.loaded >= asked || (!fresh && entry.loaded.elapsed() < LISTING_TTL))
        {
            return Ok(entry.models.clone());
        }
        // Share foreground failures with waiters. A background check can
        // reject even a successful empty response. It must not answer an
        // explicit refresh or a routing lookup with that failure.
        let (error, timed_out) = match failure.as_ref() {
            Some(failed) if failed.at >= asked && !failed.background => {
                (anyhow::anyhow!("{}", failed.error), failed.timed_out)
            }
            _ => {
                let (error, timed_out) = match deadline.run(self.fetch(provider)).await {
                    Ok(Ok(models)) if mode == ListMode::Recheck && models.is_empty() => (
                        anyhow::anyhow!("The provider returned an empty model list"),
                        false,
                    ),
                    Ok(Ok(models)) => {
                        // One answer for the whole list, so any entry has it.
                        slot.zstd
                            .set(models.first().is_some_and(|model| model.accepts_zstd));
                        *slot.cached.write() = Some(CachedModels {
                            loaded: Instant::now(),
                            models: models.clone(),
                        });
                        *failure = None;
                        return Ok(models);
                    }
                    Ok(Err(error)) => (error, false),
                    Err(()) => (timed_out(), true),
                };
                *failure = Some(Failed {
                    at: Instant::now(),
                    error: format!("{error:#}"),
                    timed_out,
                    background: mode == ListMode::Recheck,
                });
                (error, timed_out)
            }
        };
        fallback(error, timed_out)
    }

    async fn fetch(&self, provider: &Provider) -> Result<Vec<ModelEntry>> {
        let retry = RetryPolicy::default();
        let endpoint = provider.endpoint();
        let session = self.accounts.session(provider);
        if let Some(url) = provider.models_url() {
            return river_pilot_harness::auth::list_models_at_with_headers(
                endpoint,
                session,
                &url,
                offer_field(provider),
                provider.headers.iter(),
            )
            .await;
        }
        if let Some(url) = seat_listing_url(provider) {
            let (status, text) = river_pilot_harness::auth::json_at_with_headers(
                endpoint,
                session,
                reqwest::Method::GET,
                &url,
                None,
                provider.headers.iter(),
            )
            .await
            .with_context(|| format!("listing models at {url}"))?;
            if !status.is_success() {
                bail!(
                    "models: HTTP {status}: {}",
                    river_pilot_harness::auth::refusal_text(&text)
                );
            }
            return seat_models(&text);
        }
        match provider.api {
            Api::Responses => {
                HttpClient::new(endpoint, retry)?
                    .with_extra_headers(provider.headers.iter())?
                    .with_session(session)
                    .models()
                    .await
            }
            Api::Messages => {
                MessagesClient::new(endpoint, retry)?
                    .with_extra_headers(provider.headers.iter())?
                    .with_dialect(provider.dialect.clone())?
                    .with_session(session)
                    .models()
                    .await
            }
            Api::Interactions => {
                InteractionsClient::new(endpoint, retry)?
                    .with_extra_headers(provider.headers.iter())?
                    .with_session(session)
                    .models()
                    .await
            }
            Api::Chat => {
                ChatClient::new(endpoint, retry)?
                    .with_extra_headers(provider.headers.iter())?
                    .with_session(session)
                    .models()
                    .await
            }
        }
    }

    /// Whether a listing for `config`'s providers is cached and fresh: what
    /// `resolve` answers from without listing. Never lists or waits on one.
    pub async fn listing_is_fresh(&self, config: &Config) -> bool {
        let current = self.listed_for(config);
        self.listed.lock().as_ref().is_some_and(|listed| {
            listed.providers == current && listed.loaded.elapsed() < LISTING_TTL
        })
    }

    /// Whether the listing `listed` answers from is one that a provider failed
    /// to answer.
    fn listing_failed(&self, config: &Config) -> bool {
        let current = self.listed_for(config);
        self.listed.lock().as_ref().is_some_and(|listed| {
            listed.providers == current
                && listed.loaded.elapsed() < LISTING_TTL
                && listed.rows.is_none()
        })
    }

    /// Resolves an exact listed reference, a model id, or a case-insensitive
    /// fragment, through the providers in their configured order
    /// (`resolve_in`). Multiple versions of one model family select the
    /// configured reviewer model when it is one of them, so a nickname such
    /// as `astra` stays on the reviewer's version until the user changes it,
    /// else the latest numeric version. Returns `None` for no match and an
    /// error for matches across families. When no provider can be listed,
    /// `name` stands as given.
    pub async fn resolve(&self, config: &Config, name: &str) -> Result<Option<String>> {
        self.resolve_preferring(config, name, true).await
    }

    /// The model a thread spawned here for another host's thread runs on,
    /// when that thread's model is `model` at the other host's provider
    /// `provider`, which this host lacks: that exact model id at the first
    /// provider here, in the configured order, that lists it. When no
    /// provider here can be listed, the id at the only provider there is,
    /// or the id alone, as routing takes a bare id, unless routing would
    /// read its first segment as a provider here. Otherwise an error.
    pub async fn inherited(&self, config: &Config, provider: &str, model: &str) -> Result<String> {
        let ids = self.listed(config).await?;
        if ids.is_empty() {
            return match config.providers.as_slice() {
                [only] => Ok(format!("{}/{model}", only.id)),
                providers if crate::provider::split(providers, model).is_none() => {
                    Ok(model.to_owned())
                }
                _ => bail!(
                    "The caller's model is {model:?} at its host's provider {provider:?}, which {} does not have, and no provider there can be listed to find which serves it; pass model as <provider>/<model>",
                    crate::remote_control::computer_name()
                ),
            };
        }
        config
            .providers
            .iter()
            .map(|here| format!("{}/{model}", here.id))
            .find(|reference| ids.contains(reference))
            .with_context(|| {
                format!(
                    "The caller's model is {model:?} at its host's provider {provider:?}, which {} does not have, and no provider there lists {model:?}; pass model to choose one it serves",
                    crate::remote_control::computer_name()
                )
            })
    }

    /// `resolve`, always selecting a family's latest version.
    pub async fn newest(&self, config: &Config, name: &str) -> Result<Option<String>> {
        self.resolve_preferring(config, name, false).await
    }

    async fn resolve_preferring(
        &self,
        config: &Config,
        name: &str,
        prefer_reviewer: bool,
    ) -> Result<Option<String>> {
        let name = name.trim();
        if name.is_empty() {
            bail!("Model name must not be empty");
        }
        let current = self.listed_for(config);
        if self.listed.lock().as_ref().is_some_and(|listed| {
            listed.providers == current
                && listed.loaded.elapsed() < LISTING_TTL
                && listed.ids.iter().any(|id| id == name)
        }) {
            return Ok(Some(name.to_owned()));
        }
        let ids = self.listed(config).await?;
        // Exact references take precedence over nicknames even when the
        // provider has stopped offering them. Never turn one into a sibling
        // model or the same ID on a different billing account.
        if let Some((provider, id)) = self
            .excluded_route(config, name, Asking::Listed, tokio::time::Instant::now())
            .await
        {
            return Ok(Some(format!("{}/{id}", provider.id)));
        }
        if ids.is_empty() {
            warn!(%name, "no provider listed models; using the name as given");
            return Ok(Some(name.to_owned()));
        }
        let order = order(config);
        let reviewer = if prefer_reviewer {
            self.listed_reviewer(config, &ids, &order).await.ok()
        } else {
            None
        };
        resolve_in(name, &ids, &order, reviewer.as_deref())
    }

    /// What one listing request for `provider` reads (`Listing`).
    fn listing_key(&self, provider: &Provider) -> Listing {
        let mut endpoint = provider.endpoint();
        let url = provider.models_url().or_else(|| seat_listing_url(provider));
        if url.is_some() {
            // Providers at different paths read one `models.url` alike.
            endpoint.base_url.clear();
        }
        let own = url.is_none();
        Listing {
            endpoint,
            api: own.then_some(provider.api),
            url,
            betas: if own && provider.api == Api::Messages {
                provider.dialect.betas.clone()
            } else {
                Vec::new()
            },
            headers: provider.headers.clone(),
            offer_field: offer_field(provider),
            sign_in: self.accounts.sign_in(provider),
        }
    }

    /// `provider`'s listing as kept, if it was ever asked for on this sign-in.
    fn slot(&self, provider: &Provider) -> Option<Arc<Slot>> {
        let key = self.listing_key(provider);
        self.listings.lock().get(&key).cloned()
    }

    /// The providers a listing for `config` covers, each with the sign-in it
    /// is read on (`Account::sign_in`), none while its account is signed out.
    fn listed_for(&self, config: &Config) -> Vec<(Provider, Option<u64>)> {
        config
            .providers
            .iter()
            .map(|provider| {
                let on = !self.accounts.signed_out(provider);
                (
                    provider.clone(),
                    on.then(|| self.accounts.sign_in(provider)),
                )
            })
            .collect()
    }

    /// The sign-in each of `config`'s providers would be listed on now.
    pub(crate) fn sign_ins(&self, config: &Config) -> Vec<u64> {
        let providers = config.providers.iter();
        providers
            .map(|provider| self.accounts.sign_in(provider))
            .collect()
    }

    /// Takes a listing's references for nickname resolution. A provider
    /// whose listing failed (`failed`, by id) keeps the references it had,
    /// so a nickname that resolved before still does, unless the provider
    /// itself changed since.
    pub async fn relist(&self, config: &Config, models: &[Value], failed: &[&str]) {
        let providers = self.listed_for(config);
        // What new threads start on, where nobody chose it (`in_use`): as
        // creating one finds it, though some provider may not have answered.
        let model = match config.default_model_explicit {
            true => None,
            false => Some(Box::pin(self.served_default(config, Asking::Listed)).await),
        };
        let pending = {
            let flights = self.flights.lock();
            if config.key_generation != self.key_generation.load(Ordering::Relaxed) {
                return;
            }
            let pending = self.record_listing(config, providers, models, failed, model);
            drop(flights);
            pending
        };
        if let Some((generation, newest)) = pending
            && let Some(task) = self.write_listing(generation, newest)
            && let Err(error) = task.await
        {
            warn!(%error, "saving the model listing");
        }
    }

    fn record_listing(
        &self,
        config: &Config,
        providers: Vec<(Provider, Option<u64>)>,
        models: &[Value],
        failed: &[&str],
        model: Option<String>,
    ) -> Option<(u64, crate::saved_listing::SavedListing)> {
        let mut ids: Vec<String> = models
            .iter()
            .filter_map(|model| model["id"].as_str().map(str::to_owned))
            .collect();
        let mut listed = self.listed.lock();
        if let Some(previous) = listed.as_ref() {
            let unchanged_failure = |id: &str| {
                providers.iter().any(|entry| {
                    failed.contains(&entry.0.id.as_str())
                        && previous.providers.contains(entry)
                        && id
                            .strip_prefix(entry.0.id.as_str())
                            .is_some_and(|rest| rest.starts_with('/'))
                })
            };
            ids.extend(
                previous
                    .ids
                    .iter()
                    .filter(|id| unchanged_failure(id))
                    .cloned(),
            );
        }
        ids.sort();
        ids.dedup();
        *listed = Some(Listed {
            loaded: Instant::now(),
            providers,
            ids: ids.clone(),
            rows: failed.is_empty().then(|| models.to_vec()),
        });
        drop(listed);
        self.saved_file.as_ref()?;
        Some({
            let mut saved = self.saved.lock();
            let previous = saved.as_ref().map(|(_, saved)| saved);
            let next = crate::saved_listing::SavedListing::relisted(
                previous,
                &config.providers,
                &ids,
                failed,
                crate::store::utc_now(),
            );
            let next = match model {
                Some(model) => {
                    let model = with_provider(config, model, &ids);
                    next.using(InUse::of(config, model), previous, failed)
                }
                None => next,
            };
            let unchanged = saved
                .as_ref()
                .filter(|(_, current)| current.names_the_same(&next))
                .map(|(generation, current)| (*generation, current.clone()));
            unchanged.unwrap_or_else(|| {
                let generation = saved.as_ref().map_or(1, |(generation, _)| generation + 1);
                *saved = Some((generation, next.clone()));
                (generation, next)
            })
        })
    }

    fn write_listing(
        &self,
        generation: u64,
        newest: crate::saved_listing::SavedListing,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let file = self.saved_file.clone()?;
        if self
            .written
            .try_lock()
            .is_some_and(|written| *written >= generation)
        {
            return None;
        }
        let written = self.written.clone();
        let write = move || {
            if let Err(error) =
                crate::saved_listing::save_in_order(&file, &written, generation, &newest)
            {
                warn!(error = %format!("{error:#}"), "saving the model listing");
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => Some(runtime.spawn_blocking(write)),
            Err(_) => {
                write();
                None
            }
        }
    }

    /// A listing can be incomplete after a restart. Only substitute a
    /// recommendation for the built-in default or a deployment handle,
    /// never for a model the user chose.
    pub async fn served_default(&self, config: &Config, asking: Asking) -> String {
        if config.default_model_explicit && !handle_reference(config, &config.default_model) {
            return config.default_model.clone();
        }
        self.served_default_before(
            config,
            asking,
            tokio::time::Instant::now() + LISTING_TIMEOUT,
        )
        .await
    }

    /// Resolve a cold default after the first listing, not as a nickname.
    /// Before that listing the host may know only the installer seed.
    pub(crate) async fn default_for_create(&self, config: &Config) -> Result<String> {
        let model = &config.default_model;
        let qualified = crate::provider::split(&config.providers, model).is_some();
        if config.default_model_explicit && qualified && !handle_reference(config, model) {
            return Ok(model.clone());
        }
        let failed = self.listing_failed(config);
        let mut ids = self.listed(config).await?;
        // A listing that a provider failed to answer does not show that nobody
        // serves the default, so it is made again. A chosen one is looked for
        // again when it is used (`provider_for`).
        let now = tokio::time::Instant::now();
        if failed
            && !config.supposed
            && !config.default_model_explicit
            && self.served_default(config, Asking::Listed).await == *model
            && self.serves_before(config, model, Asking::Listed, now).await != Some(true)
        {
            // It goes on by itself, for the threads after this one.
            let again = crate::app::models(config, self, false);
            if tokio::time::timeout(HANGING_WAIT, again).await.is_ok() {
                ids = self.listed(config).await?;
            }
        }
        if config.default_model_explicit
            && let Some((provider, id)) = self
                .excluded_route(config, model, Asking::Listed, tokio::time::Instant::now())
                .await
        {
            return Ok(format!("{}/{id}", provider.id));
        }
        let selected = self.served_default(config, Asking::Listed).await;
        if selected != *model || qualified {
            return Ok(selected);
        }
        Ok(with_provider(config, model.clone(), &ids))
    }

    /// `default_for_create` for a new thread. One that a `human` creates does
    /// not go to an account because the provider new threads were on has not
    /// answered since the start: it stays on their model.
    pub(crate) async fn default_for_thread(&self, config: &Config, human: bool) -> Result<String> {
        let found = Box::pin(self.default_for_create(config)).await?;
        let theirs = match crate::provider::split(&config.providers, &found) {
            Some((provider, _)) => on_sign_in(config, provider),
            // A message to it goes to the first that lists it by then.
            None => config.providers.iter().any(|it| on_sign_in(config, it)),
        };
        let silent = |last: &str| {
            crate::provider::split(&config.providers, last)
                .is_some_and(|(provider, _)| self.known_models(provider).is_none())
        };
        let last = self
            .remembered(config)
            .filter(|last| human && theirs && silent(last) && self.listed_before(config, last));
        Ok(last.unwrap_or(found))
    }

    /// A bare ID routes in provider order. Removing a model from one
    /// subscription must not redirect its threads to a later API key.
    async fn excluded_route<'a>(
        &self,
        config: &'a Config,
        model: &'a str,
        asking: Asking,
        deadline: tokio::time::Instant,
    ) -> Option<(&'a Provider, &'a str)> {
        if let Some((provider, id)) = crate::provider::split(&config.providers, model) {
            return self.excludes_fixed(provider, id).then_some((provider, id));
        }
        let index = config
            .providers
            .iter()
            .position(|p| self.excludes_fixed(p, model))?;
        for earlier in self.usable(&config.providers[..index]) {
            if self
                .offers_before(earlier, asking, deadline)
                .await
                .is_ok_and(|entries| entries.iter().any(|entry| entry.id == model))
            {
                return None;
            }
        }
        Some((&config.providers[index], model))
    }

    /// A served alternative for automatic selection or for the composer
    /// to offer when the configured model is unavailable.
    async fn served_default_before(
        &self,
        config: &Config,
        asking: Asking,
        deadline: tokio::time::Instant,
    ) -> String {
        let default = &config.default_model;
        if let Some((provider, id)) = self.excluded_route(config, default, asking, deadline).await {
            // A provider earlier in the routing order might serve this ID.
            // Defer automatic selection until the first listing has finished.
            if asking == Asking::Known
                && crate::provider::split(&config.providers, default).is_none()
                && self
                    .usable(&config.providers)
                    .into_iter()
                    .take_while(|p| p.id != provider.id)
                    .any(|p| self.known_models(p).is_none())
            {
                return default.clone();
            }
            if let Some(pick) = self
                .recommended_before(std::slice::from_ref(provider), asking, deadline)
                .await
            {
                return pick;
            }
            // A disconnected subscription must not suppress a configured
            // local runtime, or silently switch a saved choice to an API key.
            if !config.default_model_explicit && default == id {
                for local in config.providers.iter().filter(|p| {
                    matches!(p.credential, river_pilot_harness::Credential::None)
                        && crate::provider::is_loopback_url(&p.base_url)
                }) {
                    if asking == Asking::Known && self.known_models(local).is_none() {
                        return default.clone();
                    }
                    if let Some(pick) = self
                        .recommended_before(std::slice::from_ref(local), asking, deadline)
                        .await
                    {
                        return pick;
                    }
                }
            }
            return format!("{}/{id}", provider.id);
        }
        // A deployment handle is never the default to keep, however it
        // came to be saved (`crate::app::is_deployment_handle`).
        let served = if handle_reference(config, default) {
            Some(false)
        } else {
            self.serves_before(config, default, asking, deadline).await
        };
        if (served == Some(false)
            || (served.is_none()
                && asking == Asking::Listed
                && !config.default_model_explicit
                && crate::provider::split(&config.providers, default).is_none()))
            && let Some(recommended) = self
                .recommended_before(&config.providers, asking, deadline)
                .await
        {
            return recommended;
        }
        default.clone()
    }

    /// The models `provider` offers, listed when `asking` says to, else
    /// as far as they are known.
    async fn offers_before(
        &self,
        provider: &Provider,
        asking: Asking,
        deadline: tokio::time::Instant,
    ) -> Result<Vec<ModelEntry>> {
        match asking {
            Asking::List => self.models_before(provider, false, deadline).await,
            Asking::Known | Asking::Listed => self.known_models(provider).context("not listed yet"),
        }
    }

    /// The model new threads start on, with its provider, as creating one
    /// finds it (`default_for_create`). Where no provider lists it now, the
    /// first that did when it last answered: proof enough of a model in use,
    /// though not to pick another by. Where nobody chose one, the one they
    /// were on when their provider last answered, so that an outage after a
    /// restart is not taken for having none. None is run to tell. `None` when
    /// no provider is known to serve one.
    pub(crate) async fn in_use(&self, config: &Config) -> Option<String> {
        // Boxed: every backend call's future has room for this one.
        let model = Box::pin(self.default_for_create(config)).await.ok()?;
        if let Some((provider, id)) = crate::provider::split(&config.providers, &model) {
            // An automatic default its own provider refuses is in no use.
            let refused = !config.default_model_explicit && self.excludes_fixed(provider, id);
            return (!refused).then_some(model);
        }
        // Whether its provider names it, once that has answered: then an old
        // listing no longer counts, nor does a model that nobody chose and
        // that was not picked again.
        let answers = |reference: &str| {
            let (provider, id) = crate::provider::split(&config.providers, reference)?;
            let models = self.known_models(provider)?;
            Some(models.iter().any(|entry| entry.id == id))
        };
        let named = config.providers.iter().map(|p| format!("{}/{model}", p.id));
        self.remembered(config)
            .filter(|reference| answers(reference).is_none())
            .into_iter()
            .chain(named.filter(|reference| answers(reference) != Some(false)))
            .find(|reference| self.listed_before(config, reference))
    }

    /// The model new threads were on when its provider last answered, where
    /// nobody chose one and it is all set up now as it was then.
    fn remembered(&self, config: &Config) -> Option<String> {
        let last = self.saved.lock().as_ref()?.1.in_use.clone()?;
        let same = InUse::of(config, last.model.clone()).as_ref() == Some(&last);
        (same && !config.default_model_explicit).then_some(last.model)
    }

    /// What new threads start on without `account`, if that is known, and
    /// whether the default must be unset for it: only the account serves the
    /// one chosen, and there is another provider to pick from.
    pub(crate) async fn without(&self, config: &Config, account: &str) -> (Option<String>, bool) {
        let mut config = config.clone();
        let theirs = on_account(&config, &config.default_model, account);
        let others = |provider: &Provider| provider.account() != Some(account);
        config.supposed = !config.providers.iter().all(others);
        config.providers.retain(others);
        if !theirs && let Some(model) = self.in_use(&config).await {
            return (Some(model), false);
        }
        if !config.default_model_explicit || self.usable(&config.providers).is_empty() {
            return (None, false);
        }
        config.default_model = Config::default().default_model;
        config.default_model_explicit = false;
        config.supposed = true;
        (self.in_use(&config).await, true)
    }

    /// Whether `config`'s default, which nobody is known to serve, can only be
    /// `account`'s: every other provider is usable, answered when it was last
    /// asked (`without`), and lists it not.
    pub(crate) fn only_on(&self, config: &Config, account: &str) -> bool {
        let lacks = |provider: &Provider| {
            // For want of an answer an old one is known, or the fixed models.
            let answered = !(provider.models.listed() || seat_listing_url(provider).is_some())
                || self.slot(provider).is_some_and(|slot| {
                    let cached = slot.cached.read();
                    cached
                        .as_ref()
                        .is_some_and(|l| l.loaded.elapsed() < LISTING_TTL)
                });
            let known = self.known_models(provider).filter(|_| answered);
            !self.usable(std::slice::from_ref(provider)).is_empty()
                && known.is_some_and(|all| all.iter().all(|entry| entry.id != config.default_model))
        };
        let on = |provider: &&Provider| provider.account() == Some(account);
        let (theirs, others): (Vec<_>, Vec<_>) = config.providers.iter().partition(on);
        !theirs.is_empty() && others.into_iter().all(lacks)
    }

    /// The providers that can offer models now: set up, and not waiting for
    /// a sign-in.
    fn usable<'a>(&self, providers: &'a [Provider]) -> Vec<&'a Provider> {
        providers
            .iter()
            .filter(|provider| {
                crate::provider::set_up(provider, crate::provider::env_set, |account| {
                    self.accounts.signed_in(account)
                }) && !self.accounts.signed_out(provider)
            })
            .collect()
    }

    /// Whether a usable provider lists `model`: the one it names, or any
    /// for a model id alone, answering as soon as one does. `None` when
    /// none does and one could not be listed, which might, or when the
    /// provider it names waits for its key or sign-in, whose turns then
    /// say so.
    async fn serves_before(
        &self,
        config: &Config,
        model: &str,
        asking: Asking,
        deadline: tokio::time::Instant,
    ) -> Option<bool> {
        let candidates: Vec<(&Provider, &str)> =
            match crate::provider::split(&config.providers, model) {
                Some((provider, id)) => {
                    if self.usable(std::slice::from_ref(provider)).is_empty() {
                        return None;
                    }
                    vec![(provider, id)]
                }
                None => self
                    .usable(&config.providers)
                    .into_iter()
                    .map(|provider| (provider, model))
                    .collect(),
            };
        let mut listings: FuturesUnordered<_> = candidates
            .iter()
            .map(|(provider, id)| async move {
                self.offers_before(provider, asking, deadline)
                    .await
                    .map(|models| models.iter().any(|entry| entry.id == *id))
            })
            .collect();
        let mut unknown = false;
        while let Some(listed) = listings.next().await {
            match listed {
                Ok(true) => return Some(true),
                Ok(false) => {}
                Err(_) => unknown = true,
            }
        }
        (!unknown).then_some(false)
    }

    /// The model to start with on `config`'s providers, as a reference.
    /// First a preset's recommended model (`Preset::recommended_model`) its
    /// provider lists: a signed-in first-run preset's, else the first
    /// usable provider's, in the configured order. Then a model another
    /// preset recommends, in Settings' order, that one of them from a
    /// preset with a pick of its own lists, as a service that serves other
    /// vendors' models may list theirs and not its own pick. Then the model
    /// the last connection check answered on,
    /// while a usable provider still lists it. Then the first chat model
    /// the first of them lists. Never a deployment handle
    /// (`crate::app::is_chat_model`). `None` when no provider lists one,
    /// or, not `asking`, when one ahead of the first that does was never
    /// listed.
    pub async fn recommended(&self, config: &Config, asking: Asking) -> Option<String> {
        self.recommended_before(
            &config.providers,
            asking,
            tokio::time::Instant::now() + LISTING_TIMEOUT,
        )
        .await
    }

    async fn recommended_before(
        &self,
        providers: &[Provider],
        asking: Asking,
        deadline: tokio::time::Instant,
    ) -> Option<String> {
        let usable = self.usable(providers);
        let first_run: Vec<&Provider> = usable
            .iter()
            .copied()
            .filter(|provider| {
                provider.account().is_some()
                    && crate::provider::preset(&provider.preset)
                        .is_some_and(|preset| preset.first_run)
            })
            .collect();
        let groups: Vec<Vec<&Provider>> = std::iter::once(first_run)
            .chain(usable.iter().map(|provider| vec![*provider]))
            .collect();
        // Every listing at once: a provider listed in two groups is asked
        // once (`listing`).
        let listed = futures_util::future::join_all(groups.iter().map(|group| {
            futures_util::future::join_all(group.iter().map(|provider| async move {
                let models = self
                    .offers_before(provider, asking, deadline)
                    .await
                    .map(|models| {
                        models
                            .into_iter()
                            .filter(|entry| entry.chat.tools != Some(false))
                            .map(|entry| entry.id)
                            .filter(|id| crate::app::is_chat_model(id))
                            .collect::<Vec<_>>()
                    });
                (*provider, models)
            }))
        }))
        .await;
        let mut listings: Vec<Vec<(&Provider, Vec<String>)>> = Vec::new();
        for group in listed {
            // Not asking, nothing past a provider never listed counts.
            if asking == Asking::Known && group.iter().any(|(_, models)| models.is_err()) {
                break;
            }
            listings.push(
                group
                    .into_iter()
                    .map(|(provider, models)| (provider, models.unwrap_or_default()))
                    .collect(),
            );
        }
        let all = || listings.iter().flatten();
        let recommended = all().find_map(|(provider, models)| {
            // The migration bridge writes the session but not a preset ID.
            let chatgpt =
                provider.account() == Some(crate::oauth::CHATGPT) && !provider.models.listed();
            let preset = crate::provider::preset(if chatgpt {
                crate::oauth::CHATGPT
            } else {
                &provider.preset
            })?;
            let pick = &preset.recommended_model;
            if models.contains(pick) {
                Some(format!("{}/{}", provider.id, pick))
            } else if chatgpt && self.excludes_fixed(provider, pick) {
                models.first().map(|id| format!("{}/{id}", provider.id))
            } else {
                None
            }
        });
        // Only a provider whose preset names a pick of its own looks to the
        // others': a gateway of one's own keeps the model its check
        // answered on, which it is known to serve.
        let curated = |provider: &Provider| {
            crate::provider::preset(&provider.preset)
                .is_some_and(|preset| !preset.recommended_model.is_empty())
        };
        let elsewhere = || {
            crate::provider::presets()
                .iter()
                .map(|preset| &preset.recommended_model)
                .filter(|model| !model.is_empty())
                .find_map(|model| {
                    all().filter(|(provider, _)| curated(provider)).find_map(
                        |(provider, models)| {
                            models
                                .contains(model)
                                .then(|| format!("{}/{model}", provider.id))
                        },
                    )
                })
        };
        let answered = || {
            let answered = self.answered.lock().clone()?;
            all()
                .any(|(provider, models)| {
                    answered
                        .strip_prefix(provider.id.as_str())
                        .and_then(|rest| rest.strip_prefix('/'))
                        .is_some_and(|id| models.iter().any(|model| model == id))
                })
                .then_some(answered)
        };
        let listed = || {
            listings.iter().find_map(|group| {
                group.iter().find_map(|(provider, models)| {
                    models.first().map(|id| format!("{}/{id}", provider.id))
                })
            })
        };
        recommended
            .or_else(elsewhere)
            .or_else(answered)
            .or_else(listed)
    }

    /// The model a `role: "reviewer"` spawn with no `model` gets: `[review] model`.
    pub async fn reviewer(&self, config: &Config) -> Result<String> {
        self.listed_reviewer(config, &self.listed(config).await?, &order(config))
            .await
    }

    async fn listed_reviewer(
        &self,
        config: &Config,
        ids: &[String],
        order: &[&str],
    ) -> Result<String> {
        let name = config.review.model.trim();
        if let Some((provider, id)) = self
            .excluded_route(config, name, Asking::Listed, tokio::time::Instant::now())
            .await
        {
            bail!(
                "[review] model: {}/{id} is unavailable. Choose a listed reviewer model with its provider.",
                provider.id
            );
        }
        reviewer_in(name, ids, order)
    }

    /// A reviewer's effort, configured or inherited from the thread that
    /// spawns it: kept when the model's provider takes it, else `high` or
    /// the highest it takes. An unset effort stays unset, and so does any
    /// effort for a model that cannot be routed or takes none.
    pub async fn reviewer_effort(&self, config: &Config, model: &str, effort: String) -> String {
        if effort.is_empty() {
            return effort;
        }
        match self.route(config, model).await {
            Ok(route) => route.dialect.effort(Some(&effort)).unwrap_or(effort),
            Err(_) => effort,
        }
    }

    /// Every listed model reference across `config`'s providers, cached
    /// for fifteen minutes and while the providers stay as they were.
    /// Empty when no provider can be listed.
    async fn listed(&self, config: &Config) -> Result<Vec<String>> {
        let current = self.listed_for(config);
        let cached = |listed: &Option<Listed>| {
            listed
                .as_ref()
                .filter(|listed| {
                    listed.providers == current && listed.loaded.elapsed() < LISTING_TTL
                })
                .map(|listed| listed.ids.clone())
        };
        if let Some(ids) = cached(&self.listed.lock()) {
            return Ok(ids);
        }
        // Listing relists (`crate::app::models`), outside the lock.
        let catalog = crate::app::models(config, self, false).await?;
        // An earlier subset may finish after a key change. Its result is for
        // this caller alone, not the current nickname or on-disk cache.
        let ids = cached(&self.listed.lock()).unwrap_or_else(|| {
            catalog["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["id"].as_str().map(str::to_owned))
                .collect()
        });
        if ids.is_empty() {
            warn!(errors = %catalog["errors"], "no provider listed models");
        }
        Ok(ids)
    }

    /// Where a model reference's requests go. `<provider>/<model>` names
    /// its provider. A model id alone goes to the first provider, in the
    /// configured order, that lists it, or to the only provider there is.
    pub async fn route(&self, config: &Config, reference: &str) -> Result<Route> {
        let (provider, model) = match crate::provider::split(&config.providers, reference) {
            Some(found) => found,
            None => self.provider_for(config, reference).await?,
        };
        if self.excludes_fixed(provider, model) {
            bail!(
                "{} does not offer {model}. Choose another model.",
                provider.display_name()
            );
        }
        let honor_search_flag = offer_field(provider).is_some();
        let (owned_by, listing_prefers_search_tool) = if !provider.owner_dialects.is_empty() {
            self.models(provider, false)
                .await
                .context("Loading model ownership for request routing")?
                .into_iter()
                .find(|entry| entry.id == model)
                .map_or((None, false), |entry| {
                    (
                        entry.owned_by,
                        honor_search_flag && entry.prefers_search_tool,
                    )
                })
        } else if provider.needs_preset_owner_lookup() {
            // Best-effort lookup for preset-level owner flags: never fail
            // routing ahead of `accounts.require_ready()` when signed out.
            self.models(provider, false)
                .await
                .ok()
                .and_then(|entries| entries.into_iter().find(|entry| entry.id == model))
                .map_or((None, false), |entry| {
                    (
                        entry.owned_by,
                        honor_search_flag && entry.prefers_search_tool,
                    )
                })
        } else {
            (None, false)
        };
        let mut dialect = provider.dialect_for(model, owned_by.as_deref());
        if listing_prefers_search_tool {
            dialect.prefers_search_tool = true;
        }
        if dialect.open_router
            && dialect.efforts.is_empty()
            && let Some(chat) = self.known_chat(provider, model)
        {
            dialect.efforts = chat.efforts;
        }
        Ok(Route {
            dialect,
            provider: provider.clone(),
            model: model.to_owned(),
            owned_by,
            listing_prefers_search_tool,
        })
    }

    async fn provider_for<'a, 'b>(
        &self,
        config: &'a Config,
        model: &'b str,
    ) -> Result<(&'a Provider, &'b str)> {
        match config.providers.as_slice() {
            [] => bail!(no_provider(crate::instance::own_command())),
            [only] => return Ok((only, model)),
            _ => {}
        }
        let mut errors = Vec::new();
        for provider in &config.providers {
            if self.excludes_fixed(provider, model) {
                return Ok((provider, model));
            }
            match self.models(provider, false).await {
                Ok(models) if models.iter().any(|entry| entry.id == model) => {
                    return Ok((provider, model));
                }
                Ok(_) => {}
                Err(error) => errors.push(format!("{}: {error:#}", provider.id)),
            }
        }
        let errors = if errors.is_empty() {
            String::new()
        } else {
            format!(" ({})", errors.join("; "))
        };
        // A reference to another host's provider is no bare id: say that
        // this host has no such provider, rather than to name one twice.
        if let Some(id) = missing_provider(config, model) {
            let ids: Vec<&str> = config
                .providers
                .iter()
                .map(|provider| provider.id.as_str())
                .collect();
            bail!(
                "No provider {id:?} is configured on {}, and none of the providers there ({}) lists {model:?}{errors}",
                crate::remote_control::computer_name(),
                ids.join(", ")
            )
        }
        bail!("No provider lists the model {model:?}; choose it as <provider>/{model}{errors}")
    }

    async fn route_current(&self, model: &str, snapshot: impl Fn() -> Config) -> Result<Route> {
        for _ in 0..3 {
            let config = snapshot();
            let route = self.route(&config, model).await;
            if config.providers == snapshot().providers {
                return route;
            }
        }
        bail!("Provider settings changed repeatedly while selecting a route; try again")
    }
}

/// Whether choosing a model may list providers not listed yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asking {
    /// List them, waiting as long as a listing takes.
    List,
    /// Only what is known already: never waits on a provider.
    Known,
    /// The first listing finished. Use the providers that answered even
    /// when another failed, without issuing a second round of requests.
    Listed,
}

/// `model` by the provider it names, or by the first that lists it, if one
/// does (`ids`).
fn with_provider(config: &Config, model: String, ids: &[String]) -> String {
    if crate::provider::split(&config.providers, &model).is_some() {
        return model;
    }
    let mut named = config.providers.iter().map(|p| format!("{}/{model}", p.id));
    named.find(|it| ids.contains(it)).unwrap_or(model)
}

/// Whether `provider` is reached through an account somebody signs in to,
/// rather than a key.
pub(crate) fn on_sign_in(config: &Config, provider: &Provider) -> bool {
    provider.account().is_some_and(|account| {
        account == crate::oauth::CHATGPT || config.sign_ins.contains_key(account)
    })
}

/// Whether `reference` names a provider on `account`.
pub(crate) fn on_account(config: &Config, reference: &str, account: &str) -> bool {
    crate::provider::split(&config.providers, reference)
        .is_some_and(|(provider, _)| provider.account() == Some(account))
}

/// The provider `reference`'s first segment names, when it reads as
/// `<provider>/<model>` and no provider configured here has that id: a
/// reference made on another host, whose providers this one lacks. A model
/// id with a slash in it reads the same, and routes as a bare id still.
fn missing_provider<'a>(config: &Config, reference: &'a str) -> Option<&'a str> {
    let (id, model) = reference.split_once('/')?;
    (!id.is_empty()
        && !model.is_empty()
        && !config.providers.iter().any(|provider| provider.id == id))
    .then_some(id)
}

/// Whether `reference`, bare or `<provider>/<model>`, names a deployment
/// handle rather than a model (`crate::app::is_deployment_handle`).
fn handle_reference(config: &Config, reference: &str) -> bool {
    let model =
        crate::provider::split(&config.providers, reference).map_or(reference, |(_, id)| id);
    crate::app::is_deployment_handle(model)
}

/// The listing field `provider`'s preset reads each model's offer from.
fn offer_field(provider: &Provider) -> Option<&'static str> {
    crate::provider::preset(&provider.preset)?
        .model_offer_field
        .as_deref()
}

/// Every catalog the ChatGPT preset (`presets/chatgpt.toml`) shipped before
/// its current one, oldest first. A provider whose saved fixed models are
/// exactly one of these holds an untouched copy of the preset, and offers the
/// preset's current catalog instead (`offered`). Add the outgoing catalog
/// here whenever the preset's changes.
const CHATGPT_EARLIER_CATALOGS: &[&[&str]] = &[
    &["gpt-6.2-astra", "gpt-6-astra", "gpt-5.5", "gpt-5.5-mini"],
    &[
        "gpt-6-luna",
        "gpt-6.2-sol",
        "gpt-6.2-astra",
        "gpt-6-astra",
        "gpt-5.5-mini",
    ],
];

/// The Codex client version River Pilot names when it asks the ChatGPT
/// backend for its models (`seat_listing_url`). The backend lists a model
/// only to a client at least as new as the model asks for.
const CHATGPT_CLIENT_VERSION: &str = "99.0.0";

/// Where the ChatGPT sign-in lists the models the signed-in plan may run,
/// for a provider that names only fixed models: the Codex backend's own
/// catalog, which is not OpenAI-shaped (`seat_models`). What it lists is
/// offered after the fixed models, so a model OpenAI adds shows up without a
/// new River Pilot, and nothing goes missing while it cannot be read.
fn seat_listing_url(provider: &Provider) -> Option<String> {
    if provider.account() != Some(crate::oauth::CHATGPT)
        || provider.api != Api::Responses
        || provider.models.listed()
    {
        return None;
    }
    // Tests sign in with made-up tokens, and many use the preset's own
    // provider: none of them may reach the real backend.
    #[cfg(test)]
    if !provider.base_url.starts_with("http://127.0.0.1:") {
        return None;
    }
    Some(format!(
        "{}?client_version={CHATGPT_CLIENT_VERSION}",
        provider.endpoint().url("models")
    ))
}

/// The models a Codex backend's catalog (`{"models": [{"slug",
/// "visibility", …}]}`) puts in a picker: those whose visibility is `list`,
/// or that name none. `hide` and `none` are models the backend still serves
/// but does not offer.
fn seat_models(text: &str) -> Result<Vec<ModelEntry>> {
    let body: Value = serde_json::from_str(text).context("decoding model list")?;
    Ok(body["models"]
        .as_array()
        .context("model list has no models array")?
        .iter()
        .filter(|model| matches!(model["visibility"].as_str(), None | Some("list")))
        .filter_map(|model| {
            Some(ModelEntry {
                id: model["slug"].as_str()?.to_owned(),
                ..ModelEntry::default()
            })
        })
        .collect())
}

/// The models `provider` offers from `listing`: those its filters keep,
/// and its fixed models, which come first where the provider names no
/// listing of its own (`seat_listing_url`).
fn offered(provider: &Provider, listing: Vec<ModelEntry>) -> Vec<ModelEntry> {
    let open_router = provider.open_router();
    let listing = listing
        .into_iter()
        // Batch-only entries cannot answer an interactive turn.
        .filter(|entry| !open_router || entry.chat.supported != Some(false))
        .filter(|entry| provider.models.keeps(&entry.id, entry.owned_by.as_deref()));
    let (mut models, rest): (Vec<ModelEntry>, Vec<ModelEntry>) = if provider.models.listed() {
        (listing.collect(), Vec::new())
    } else {
        (Vec::new(), listing.collect())
    };
    // Signing in and the migration bridge copy the preset's catalog into
    // config, where a later preset no longer reaches it. Read a copy of an
    // earlier catalog as the current one, in memory only; leave custom lists
    // and URLs alone.
    let fixed = if provider.account() == Some(crate::oauth::CHATGPT)
        && provider.api == Api::Responses
        && !provider.models.listed()
        && CHATGPT_EARLIER_CATALOGS
            .iter()
            .any(|earlier| provider.models.fixed == *earlier)
        && let Some(preset) = crate::provider::preset(crate::oauth::CHATGPT)
    {
        &preset.providers[0].models.fixed
    } else {
        &provider.models.fixed
    };
    for id in fixed {
        if !models.iter().any(|entry| entry.id == *id) {
            models.push(ModelEntry {
                id: id.clone(),
                ..ModelEntry::default()
            });
        }
    }
    for entry in rest {
        if !models.iter().any(|known| known.id == entry.id) {
            models.push(entry);
        }
    }
    models
}

/// The configured providers' ids, in lookup order.
fn order(config: &Config) -> Vec<&str> {
    config
        .providers
        .iter()
        .map(|provider| provider.id.as_str())
        .collect()
}

pub fn log_model_windows(config: &Config, model: &str) {
    let info = config.model_info(model);
    tracing::debug!(model, default = info.context_windows[0], tiers = ?info.context_windows, "resolved model context windows");
}

pub fn reviewer_model(name: &str, listed: &[String]) -> Result<String> {
    reviewer_in(name, listed, &[])
}

/// The model `[review] model` names among `listed`, looking through the
/// providers in `order` (`resolve_in`).
fn reviewer_in(name: &str, listed: &[String], order: &[&str]) -> Result<String> {
    if listed.is_empty() {
        return Ok(name.to_owned());
    }
    resolve_in(name, listed, order, None)?
        .with_context(|| format!("[review] model: no listed model matches {name:?}"))
}

pub fn resolve_model(name: &str, listed: &[String]) -> Result<Option<String>> {
    resolve_in(name, listed, &[], None)
}

/// Resolves `name` among listed model references. A reference that names a
/// provider in `order` (`<provider>/<model>`) is looked up among that
/// provider's models. Any other name is looked up through the providers in
/// `order`: an exact model id at the first provider that lists it, else a
/// fragment among the models of the first provider with any match. Ids
/// under no configured provider form one group, looked up last. Among
/// versions of one family `preferred` wins over the latest when it is one
/// of them.
fn resolve_in(
    name: &str,
    listed: &[String],
    order: &[&str],
    preferred: Option<&str>,
) -> Result<Option<String>> {
    if listed.iter().any(|id| id == name) {
        return Ok(Some(name.to_owned()));
    }
    fn provider_of<'a>(id: &'a str, order: &[&str]) -> Option<&'a str> {
        id.split_once('/')
            .map(|(provider, _)| provider)
            .filter(|provider| order.contains(provider))
    }
    let group = |provider: &str| -> Vec<String> {
        listed
            .iter()
            .filter_map(|id| match provider_of(id, order) {
                Some(owner) if owner == provider => Some(id[owner.len() + 1..].to_owned()),
                None if provider.is_empty() => Some(id.clone()),
                _ => None,
            })
            .collect()
    };
    let preferred_in = |provider: &str| {
        let preferred = preferred?;
        if provider.is_empty() {
            Some(preferred)
        } else {
            preferred.strip_prefix(provider)?.strip_prefix('/')
        }
    };
    let prefix = |provider: &str| {
        if provider.is_empty() {
            String::new()
        } else {
            format!("{provider}/")
        }
    };
    if let Some((provider, model)) = name.split_once('/')
        && order.contains(&provider)
    {
        return resolve_among(
            model,
            &group(provider),
            preferred_in(provider),
            &prefix(provider),
        );
    }
    let groups: Vec<&str> = order.iter().copied().chain([""]).collect();
    for provider in &groups {
        if group(provider).iter().any(|id| id == name) {
            return Ok(Some(format!("{}{name}", prefix(provider))));
        }
    }
    for provider in &groups {
        let found = resolve_among(
            name,
            &group(provider),
            preferred_in(provider),
            &prefix(provider),
        )?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// Resolves `name` among one provider's model ids, `listed`, answering with
/// `prefix` before the id: an exact id, else the one family a fragment
/// matches. Matches across families are an error that suggests the
/// shortest fragment for each.
fn resolve_among(
    name: &str,
    listed: &[String],
    preferred: Option<&str>,
    prefix: &str,
) -> Result<Option<String>> {
    let candidates = matching_models(name, listed);
    if candidates.is_empty() {
        return Ok(None);
    }
    if let Some(id) = select_model(&candidates, preferred) {
        return Ok(Some(format!("{prefix}{id}")));
    }
    let suggestions = candidates
        .iter()
        .map(|id| {
            format!(
                "{:?} for {prefix}{id}",
                format!("{prefix}{}", shortest_nickname(id, listed, preferred))
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    bail!(
        "Model name {name:?} is ambiguous: {}. Use {suggestions}",
        candidates
            .iter()
            .map(|id| format!("{prefix}{id}"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn matching_models<'a>(name: &str, listed: &'a [String]) -> Vec<&'a str> {
    if let Some(id) = listed.iter().find(|id| *id == name) {
        return vec![id];
    }
    let needle = name.to_lowercase();
    listed
        .iter()
        .filter(|id| id.to_lowercase().contains(&needle))
        .map(String::as_str)
        .collect()
}

/// A family name and the version parts after it, as `model_version` and
/// `embedded_version` read them from a model id.
type Version<'a> = (Cow<'a, str>, Vec<&'a str>);

/// The latest of `candidates` when they are versions of one family: by
/// trailing version first, else by embedded version.
fn latest_model<'a>(candidates: &[&'a str]) -> Option<&'a str> {
    latest_by(candidates, |id| {
        let (family, version) = model_version(id);
        Some((Cow::Borrowed(family), version))
    })
    .or_else(|| latest_by(candidates, embedded_version))
}

fn latest_by<'a>(
    candidates: &[&'a str],
    parse: impl Fn(&'a str) -> Option<Version<'a>>,
) -> Option<&'a str> {
    let mut latest = *candidates.first()?;
    let (family, mut version) = parse(latest)?;
    for &id in &candidates[1..] {
        let (other_family, other_version) = parse(id)?;
        if family.to_lowercase() != other_family.to_lowercase() {
            return None;
        }
        let order = compare_versions(&other_version, &version).then_with(|| id.cmp(latest));
        if order.is_gt() {
            latest = id;
            version = other_version;
        }
    }
    Some(latest)
}

fn compare_versions(left: &[&str], right: &[&str]) -> std::cmp::Ordering {
    left.iter()
        .map(|part| (part.len(), *part))
        .cmp(right.iter().map(|part| (part.len(), *part)))
}

/// Whether `newer` is a strictly newer version of `current`'s model
/// family: the same family name, compared without case, and a greater
/// version by the ordering `resolve` uses to pick a family's latest.
pub fn newer_version_of(current: &str, newer: &str) -> bool {
    fn is_newer((family, version): Version<'_>, (other, other_version): Version<'_>) -> bool {
        family.to_lowercase() == other.to_lowercase()
            && compare_versions(&other_version, &version).is_gt()
    }
    let (family, version) = model_version(current);
    let (other, other_version) = model_version(newer);
    is_newer(
        (Cow::Borrowed(family), version),
        (Cow::Borrowed(other), other_version),
    ) || embedded_version(current)
        .zip(embedded_version(newer))
        .is_some_and(|(current, newer)| is_newer(current, newer))
}

fn is_version(segment: &str) -> bool {
    segment
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn version_parts(segment: &str) -> impl DoubleEndedIterator<Item = &str> {
    segment.split('.').map(|part| part.trim_start_matches('0'))
}

fn model_version(id: &str) -> (&str, Vec<&str>) {
    let mut family = id;
    let mut version = Vec::new();
    while let Some((prefix, suffix)) = family.rsplit_once('-') {
        if prefix.is_empty() || !is_version(suffix) {
            break;
        }
        version.extend(version_parts(suffix).rev());
        family = prefix;
    }
    if version.is_empty() {
        version.push("");
    }
    version.reverse();
    (family, version)
}

/// The version an id with no trailing one carries as its only numeric
/// segment between its first and last, as OpenAI names a line's releases:
/// `gpt-6.2-astra` is family `gpt-*-astra`, version 6.2.
fn embedded_version(id: &str) -> Option<Version<'_>> {
    let mut segments: Vec<&str> = id.split('-').collect();
    if segments.iter().any(|segment| segment.is_empty()) {
        return None;
    }
    let numbered: Vec<usize> = (1..segments.len() - 1)
        .filter(|&index| is_version(segments[index]))
        .collect();
    let [index] = numbered[..] else {
        return None;
    };
    if is_version(segments[segments.len() - 1]) {
        return None;
    }
    let version = version_parts(segments[index]).collect();
    segments[index] = "*";
    Some((Cow::Owned(segments.join("-")), version))
}

/// The model `candidates` select when they are versions of one family:
/// `preferred` when it is one of them, else the latest.
fn select_model<'a>(candidates: &[&'a str], preferred: Option<&str>) -> Option<&'a str> {
    let latest = latest_model(candidates)?;
    Some(
        preferred
            .and_then(|preferred| candidates.iter().copied().find(|id| *id == preferred))
            .unwrap_or(latest),
    )
}

fn shortest_nickname<'a>(id: &'a str, listed: &[String], preferred: Option<&str>) -> &'a str {
    let boundaries: Vec<usize> = id
        .char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(id.len()))
        .collect();
    for length in 1..boundaries.len() {
        for range in boundaries.windows(length + 1) {
            let nickname = &id[range[0]..range[length]];
            if nickname.trim() == nickname
                && select_model(&matching_models(nickname, listed), preferred) == Some(id)
            {
                return nickname;
            }
        }
    }
    id
}

pub async fn check_connection(core: &Core) -> Result<Value> {
    check_providers(core, &RoutedClient::new(core.clone()).for_probe()).await
}

/// Whether any provider answers inference: the default model new threads
/// take (`Catalog::served_default`), and one listed model of each standalone
/// provider or sign-in account (its preset's first route), at once. The first
/// to answer wins.
async fn check_providers(core: &Core, client: &dyn ResponsesClient) -> Result<Value> {
    let config = core.state.config.lock().clone();
    let catalog = &core.state.catalog;
    // Let each listing race the default, but send only the first check for
    // each resolved provider/model pair. Neither has to wait for the other.
    let seen = Mutex::new(std::collections::HashSet::new());
    let once = &async |provider: &Provider, model: String| {
        if !seen.lock().insert(model.clone()) {
            return Ok(None);
        }
        probe(client, &model).await?;
        Ok(Some((provider.id.clone(), model)))
    };
    let probed = providers_to_probe(&config.providers);
    let mut default_config = config.clone();
    if !config.default_model_explicit {
        default_config.providers = probed.iter().map(|provider| (*provider).clone()).collect();
    }
    let mut checks = FuturesUnordered::new();
    let config = &config;
    let default_config = &default_config;
    checks.push(Box::pin(async move {
        // Kept under the no-artificial-limits rule (confirmed by the
        // maintainer, 2026-11-24): a hung check fails, and the check can be run
        // again.
        let result = timeout(Duration::from_secs(12), async {
            let default = catalog.served_default(default_config, Asking::List).await;
            if handle_reference(default_config, &default) {
                bail!("The default model {default:?} is a deployment handle, not a model");
            }
            let route = catalog.route(default_config, &default).await?;
            once(&route.provider, route.reference()).await
        })
        .await
        .context("Connection check timed out after 12 seconds")
        .and_then(|result| result);
        ("default".to_owned(), result)
    })
        as BoxFuture<'_, (String, Result<Option<(String, String)>>)>);
    for provider in probed {
        checks.push(Box::pin(async move {
            // Kept under the no-artificial-limits rule (confirmed by the
            // maintainer, 2026-11-24): a hung check fails, and the check can be
            // run again.
            let result = timeout(Duration::from_secs(12), async {
                // Another model than the default this provider's name
                // gives, waiting on nothing but this provider's listing.
                let models = catalog.models(provider, false).await?;
                let skipped = crate::provider::split(&config.providers, &config.default_model)
                    .filter(|(named, _)| named.id == provider.id)
                    .map(|(_, id)| id);
                let model = models
                    .into_iter()
                    .filter(|entry| crate::app::is_chat_model(&entry.id))
                    .find(|entry| Some(entry.id.as_str()) != skipped)
                    .map(|entry| format!("{}/{}", provider.id, entry.id))
                    .context("No usable model was listed")?;
                once(provider, model).await
            })
            .await
            .context("Connection check timed out after 12 seconds")
            .and_then(|result| result);
            (provider.id.clone(), result)
        }));
    }
    let mut errors = Vec::new();
    while let Some((check, result)) = checks.next().await {
        match result {
            Ok(None) => continue,
            Ok(Some((provider, model))) => {
                *catalog.answered.lock() = Some(model.clone());
                return Ok(json!({"provider": provider, "model": model}));
            }
            Err(error) => errors.push(format!("{check}: {error:#}")),
        }
    }
    bail!("No provider is ready. {}", errors.join("; "))
}

/// One route per sign-in account (first in its preset's order, else configured
/// order), plus every provider that does not use a sign-in account.
fn providers_to_probe(providers: &[Provider]) -> Vec<&Provider> {
    let rank = |p: &Provider, i: usize| {
        let pos = crate::provider::preset(&p.preset).and_then(|preset| {
            preset
                .providers
                .iter()
                .position(|e| e.id == p.id)
                .or_else(|| preset.providers.iter().position(|e| e.api == p.api))
        });
        (pos.unwrap_or(usize::MAX), i)
    };
    let mut chosen: HashMap<&str, usize> = HashMap::new();
    for (i, p) in providers.iter().enumerate() {
        if let Some(account) = p.account() {
            let best = chosen.entry(account).or_insert(i);
            if rank(p, i) < rank(&providers[*best], *best) {
                *best = i;
            }
        }
    }
    providers
        .iter()
        .enumerate()
        .filter(|(i, p)| p.account().is_none_or(|a| chosen.get(a) == Some(i)))
        .map(|(_, p)| p)
        .collect()
}

async fn probe(client: &dyn ResponsesClient, model: &str) -> Result<String> {
    let request = Request {
        model: model.to_owned(),
        instructions: "This is a connection check. Reply briefly.".to_owned(),
        input: vec![river_pilot_harness::Item::user_text("Hello")],
        tools: Vec::new(),
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let (sink, mut events) = mpsc::channel(16);
    let (result, ()) = tokio::join!(client.stream(&request, sink), async {
        while events.recv().await.is_some() {}
    });
    result.with_context(|| format!("Checking inference with {model}"))?;
    Ok(model.to_owned())
}

/// Whether a provider here serves `model`, as the composer marks a thread's
/// model and the window asks whether it has a model to use at all:
/// `available` is true when a usable provider lists it, false when every
/// one that could was listed and none does, or when the provider routing
/// sends it to without a listing waits for its sign-in, and null while one
/// that might could not be listed, or routing would send it to a provider
/// unlisted (one it names, or the only one), which may serve it all the
/// same. When false, `reason` says so, `waiting` names the sign-ins
/// providers wait for, and `default` is the model new threads take
/// (`Catalog::served_default`) while a provider serves that one, to offer
/// in its place; it never changes the thread.
/// Total budget for `availability`: keeps recovery, listing, and fallback
/// default lookups strictly within `model_availability`'s 30 s linked-host
/// peer timeout (`session::Request::peer_timeout`).
const AVAILABILITY_BUDGET: Duration = Duration::from_secs(25);

pub async fn availability(catalog: &Catalog, config: &Config, model: &str) -> Value {
    availability_within(catalog, config, model, AVAILABILITY_BUDGET).await
}

pub(crate) async fn availability_within(
    catalog: &Catalog,
    config: &Config,
    model: &str,
    budget: Duration,
) -> Value {
    use futures_util::FutureExt;

    let deadline = tokio::time::Instant::now() + budget;
    // Routing sends a model to the provider it names, or to the only one
    // there is, without asking its listing (`Catalog::route`): that
    // provider may serve a model it does not list, and only it can say,
    // once it is signed in.
    let routed = catalog
        .excluded_route(config, model, Asking::List, deadline)
        .await
        .or_else(|| crate::provider::split(&config.providers, model))
        .or(match config.providers.as_slice() {
            [only] => Some((only, model)),
            _ => None,
        });
    let refused = if let Some((provider, id)) = routed {
        // Attempt one-shot automatic recovery for a persisted `requires_reauth`
        // session within the shared availability deadline before checking readiness.
        let _ =
            tokio::time::timeout_at(deadline, catalog.accounts.try_recover(provider, false)).await;
        let refused = catalog.accounts.require_ready(provider).err();
        if refused.is_none()
            && !catalog.usable(std::slice::from_ref(provider)).is_empty()
            && !catalog.excludes_fixed(provider, id)
        {
            // An exact reference kept across starts can be tried without
            // blocking the send behind a background catalog refresh.
            let asking = if catalog.listed_before(config, model) {
                Asking::Known
            } else {
                Asking::List
            };
            let served = catalog.serves_before(config, model, asking, deadline).await;
            return json!({"available": served.filter(|served| *served)});
        }
        // A blocked account is told of below.
        refused.filter(|_| catalog.accounts.blocked(provider).is_none())
    } else {
        // Bare model id across multiple providers: run unrelated healthy
        // provider listings concurrently with deduplicated one-shot account
        // recovery, all bounded by one shared deadline. Answering as soon as
        // any provider lists `model` avoids waiting on a stalled recovery.
        let recoveries: HashMap<
            String,
            futures_util::future::Shared<futures_util::future::BoxFuture<'_, ()>>,
        > = config
            .providers
            .iter()
            .filter_map(|provider| provider.account())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .filter_map(|name| {
                let account = catalog.accounts.get(name)?;
                (account.readiness() == Readiness::RequiresReauth).then(|| {
                    let fut = async move {
                        let _ = tokio::time::timeout_at(deadline, account.try_recover(false)).await;
                    }
                    .boxed()
                    .shared();
                    (name.to_owned(), fut)
                })
            })
            .collect();
        let candidates: Vec<&Provider> = config
            .providers
            .iter()
            .filter(|provider| {
                let set_up = crate::provider::set_up(provider, crate::provider::env_set, |acct| {
                    catalog.accounts.signed_in(acct)
                });
                if !set_up {
                    return false;
                }
                !catalog.accounts.signed_out(provider)
                    || provider
                        .account()
                        .is_some_and(|acct| recoveries.contains_key(acct))
            })
            .collect();
        let mut listings: FuturesUnordered<_> = candidates
            .into_iter()
            .map(|provider| {
                let recovery = provider
                    .account()
                    .and_then(|acct| recoveries.get(acct))
                    .cloned();
                async move {
                    if let Some(recovery) = recovery {
                        recovery.await;
                        if catalog.accounts.signed_out(provider) {
                            // Recovery did not make this account usable; treat it as
                            // signed out rather than an unknown listing failure.
                            return Ok(false);
                        }
                    }
                    catalog
                        .models_before(provider, false, deadline)
                        .await
                        .map(|models| models.iter().any(|entry| entry.id == model))
                }
            })
            .collect();
        let mut unknown = false;
        let mut served = None;
        while let Some(listed) = listings.next().await {
            match listed {
                Ok(true) => {
                    served = Some(true);
                    break;
                }
                Ok(false) => {}
                Err(_) => unknown = true,
            }
        }
        let served = served.or((!unknown).then_some(false));
        if served != Some(false) {
            return json!({"available": served.filter(|served| *served)});
        }
        None
    };
    // Named as the model list names them: one sign-in's providers as one.
    let leads = crate::provider::group_leads(&config.providers);
    // Signing in again does not help a blocked account, so none waits for it.
    let blocked: BTreeMap<&str, (String, &str)> = config
        .providers
        .iter()
        .filter_map(|provider| Some((provider.account()?, catalog.accounts.blocked(provider)?)))
        .collect();
    let waiting: Vec<&str> = config
        .providers
        .iter()
        .filter(|provider| {
            catalog.accounts.signed_out(provider)
                && !provider
                    .account()
                    .is_some_and(|account| blocked.contains_key(account))
        })
        .map(|provider| {
            leads
                .get(provider.id.as_str())
                .map_or(provider.display_name(), |lead| lead.display_name())
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut reason = match missing_provider(config, model) {
        Some(id) => format!(
            "No provider {id:?} is configured on {}.",
            crate::remote_control::computer_name()
        ),
        None => format!(
            "No provider on {} serves {model}.",
            crate::remote_control::computer_name()
        ),
    };
    if !waiting.is_empty() {
        reason.push_str(&format!(" Waiting for a sign-in: {}.", waiting.join(", ")));
    } else if let Some(error) = &refused {
        reason.push_str(&format!(" {error:#}."));
    }
    for (label, appeal) in blocked.values() {
        reason.push_str(&format!(" {}", account_blocked(label, appeal)));
    }
    let default = catalog
        .served_default_before(config, Asking::List, deadline)
        .await;
    let default = (default != model
        && catalog
            .serves_before(config, &default, Asking::List, deadline)
            .await
            == Some(true))
    .then_some(default);
    let mut answer = json!({
        "available": false,
        "reason": reason,
        "waiting": waiting,
        "default": default,
    });
    if !blocked.is_empty() {
        answer["blocked"] = blocked
            .values()
            .map(|(label, appeal)| json!({"label": label, "appealUrl": appeal}))
            .collect();
    }
    answer
}

pub async fn route(state: &State, model: &str) -> Result<Route> {
    state
        .catalog
        .route_current(model, || state.config.lock().clone())
        .await
}

/// Where one model reference's requests go: its provider, the model id
/// that provider serves, and the dialect for that model.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub provider: Provider,
    pub model: String,
    pub dialect: Dialect,
    /// The owner the provider's listing names for the model, looked up for
    /// providers with owner dialects or mixed-owner preset flags.
    pub owned_by: Option<String>,
    /// Whether the provider's listing set `prefers_search_tool: true` for
    /// this model.
    pub listing_prefers_search_tool: bool,
}

impl Route {
    /// `<provider>/<model>`.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.provider.id, self.model)
    }

    /// With `groupName`, the name its provider's group reads as among
    /// `providers` (`provider::group_leads`), as the model list names it.
    pub fn description(&self, providers: &[Provider]) -> Value {
        let leads = crate::provider::group_leads(providers);
        json!({
            "provider": self.provider.id,
            "providerName": self.provider.display_name(),
            "groupName": leads.get(self.provider.id.as_str()).map(|lead| lead.display_name()),
            "model": self.model,
            "baseUrl": self.provider.base_url,
            "api": self.provider.api.label(),
            "auth": self.provider.credential.label(),
            "account": self.provider.account(),
        })
    }
}

pub struct RoutedClient {
    core: Core,
    window: u64,
    thread_id: Option<String>,
    allow_thread_overflow: bool,
    background: bool,
    probing: bool,
    cached: Mutex<Option<CachedClient>>,
    #[cfg(test)]
    presets_override: Option<Vec<crate::provider::Preset>>,
}

struct CachedClient {
    route: Route,
    retry: RetryPolicy,
    settings: WindowOverride,
    header_policy: HeaderPolicy,
    thread_flags: std::collections::BTreeSet<String>,
    raw_session: Option<Arc<dyn Account>>,
    observation_epoch: u64,
    scope_key: String,
    epoch: u64,
    provider_name: String,
    backoff: Arc<SharedBackoff>,
    http1_only_state: u64,
    client: Arc<dyn ResponsesClient>,
}

fn same_session(left: &Option<Arc<dyn Account>>, right: &Option<Arc<dyn Account>>) -> bool {
    match (left, right) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

struct ResolvedClient {
    client: Arc<dyn ResponsesClient>,
    route: Route,
    settings: WindowOverride,
    has_policy: bool,
    backoff: Arc<SharedBackoff>,
    scope_key: String,
    epoch: u64,
}

fn provider_endpoint_matches(left: &Provider, right: &Provider) -> bool {
    left.api == right.api
        && left.base_url == right.base_url
        && left.auth == right.auth
        && left.credential == right.credential
        && left.headers == right.headers
}

impl RoutedClient {
    pub fn new(core: Core) -> Self {
        Self {
            core,
            window: 0,
            thread_id: None,
            allow_thread_overflow: false,
            background: false,
            probing: false,
            cached: Mutex::new(None),
            #[cfg(test)]
            presets_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_presets(mut self, presets: Vec<crate::provider::Preset>) -> Self {
        self.presets_override = Some(presets);
        self
    }

    fn active_presets(&self) -> &[crate::provider::Preset] {
        #[cfg(test)]
        if let Some(presets) = self.presets_override.as_deref() {
            return presets;
        }
        crate::provider::presets()
    }

    pub fn with_window(mut self, window: u64) -> Self {
        self.window = window;
        self
    }

    /// Associates this client with a thread so extension request/response
    /// header policies are re-evaluated against the thread's current state on
    /// every model call.
    pub fn with_thread(mut self, thread_id: impl Into<String>) -> Self {
        self.thread_id = Some(thread_id.into());
        self
    }

    /// Permits automatic wallet overflow and thread-bound overflow notices on
    /// quota exhaustion. Set ONLY for primary thread conversation turns —
    /// never for auxiliary callers such as memory dream analysis, title
    /// generation, next-message suggestions, or connectivity probes.
    pub fn with_thread_overflow(mut self) -> Self {
        self.allow_thread_overflow = true;
        self
    }

    /// Marks auxiliary detached calls (`title.rs`, `memory_dream.rs`) so warp
    /// token budget enforcement fails fast on a spent budget without parking.
    pub fn background(mut self) -> Self {
        self.background = true;
        self
    }

    /// Background checks in Welcome wait for the account's sharing choice
    /// and report failures to setup without leaving a Needs-you card behind.
    fn for_probe(mut self) -> Self {
        self.probing = true;
        self
    }

    fn client_for(&self, mut route: Route, model: &str) -> Result<ResolvedClient> {
        let state = &self.core.state;
        // Re-verify the live `state.config` entry matches `route.provider`
        // (for both standalone and session/saved-key providers) both before
        // and after capturing `(epoch, backoff)` so an endpoint/credential
        // edit between `route()` and `client_for()` never pairs an old URL
        // with the replacement endpoint's epoch or backoff gate.
        let (config, scope_key, epoch, backoff) = {
            let mut attempt = 0;
            loop {
                let config = state.config.lock().clone();
                let live = config
                    .providers
                    .iter()
                    .find(|provider| provider.id == route.provider.id)
                    .with_context(|| {
                        format!("Provider {} is no longer configured", route.provider.id)
                    })?;
                if !provider_endpoint_matches(&route.provider, live) {
                    route.provider = live.clone();
                    route.listing_prefers_search_tool = state
                        .catalog
                        .known_prefers_search_tool(&route.provider, &route.model);
                    route.dialect = route
                        .provider
                        .dialect_for(&route.model, route.owned_by.as_deref());
                    if route.listing_prefers_search_tool {
                        route.dialect.prefers_search_tool = true;
                    }
                }
                let scope_key = provider_scope_key(&route.provider);
                // Capture `(epoch, backoff)` BEFORE reading any pinned secret
                // so a concurrent key replacement can never pair an older
                // secret with a newer epoch.
                let (epoch, backoff) = state.catalog.account_epoch_and_backoff(&scope_key);
                let unchanged = state
                    .config
                    .lock()
                    .providers
                    .iter()
                    .find(|provider| provider.id == route.provider.id)
                    .is_some_and(|live| provider_endpoint_matches(&route.provider, live));
                if !unchanged {
                    attempt += 1;
                    anyhow::ensure!(
                        attempt < 4,
                        "Provider {} configuration changed repeatedly while starting the request",
                        route.provider.id
                    );
                    continue;
                }
                break (config, scope_key, epoch, backoff);
            }
        };
        let settings = config
            .model_info(model)
            .windows
            .remove(&config.window(model, self.window).to_string())
            .unwrap_or_default();
        // A context tier that sends another model id (`modelId`) sends it
        // that model's dialect, so it gets only the efforts that model takes.
        if let Some(id) = settings.model_id.as_deref() {
            route.dialect = route.provider.dialect_for(id, route.owned_by.as_deref());
            if route.listing_prefers_search_tool {
                route.dialect.prefers_search_tool = true;
            }
        }
        route.dialect.max_request_bytes = state.catalog.max_request_bytes(&route.provider);
        route.dialect.zstd_requests = state.catalog.zstd_requests(&route.provider);
        let (header_policy, thread_flags, preflight) =
            if let Some(thread_id) = self.thread_id.as_deref() {
                let thread = state.reader.lock().find_thread(thread_id)?.ok_or_else(|| {
                    RequestError::Terminal(format!(
                        "Thread {thread_id} no longer exists; refusing model request."
                    ))
                })?;
                crate::modules::require_recognized_flags_for_host(
                    &self.core.state.host,
                    &thread.flags,
                )?;
                let policy =
                    crate::modules::model_request_policy(&self.core, &thread, &route.provider)?;
                if let Some(base_url) = policy.base_url {
                    route.provider.base_url = base_url;
                    // The model list spoke for the provider's own address.
                    route.dialect.zstd_requests = None;
                }
                let expected_flags = thread.flags.clone();
                let core = self.core.clone();
                let tid = thread_id.to_owned();
                let guard_flags = expected_flags.clone();
                let probing = self.probing;
                let preflight: Preflight = Arc::new(move || {
                    if !probing
                        && crate::warp_budgets::has_active_budgets(&core)
                        && core
                            .state
                            .store
                            .lock()
                            .warp_budget_spent_for_thread(&tid)
                            .ok()
                            .flatten()
                            .is_some()
                    {
                        return Err(RequestError::Terminal(
                            crate::warp_budgets::ERR_BUDGET_REACHED.to_owned(),
                        ));
                    }
                    let current_flags = core
                        .state
                        .reader
                        .lock()
                        .find_thread(&tid)
                        .map_err(|err| {
                            RequestError::Terminal(format!(
                                "Failed to verify thread flags before retry: {err:#}"
                            ))
                        })?
                        .ok_or_else(|| {
                            RequestError::Terminal(
                                "Thread no longer exists; cancelling in-flight retry.".to_owned(),
                            )
                        })?
                        .flags;
                    if current_flags != guard_flags {
                        return Err(RequestError::Terminal(
                            "Thread flags changed while request was in flight; cancelling retry."
                                .to_owned(),
                        ));
                    }
                    Ok(())
                });
                (policy.headers, expected_flags, Some(preflight))
            } else {
                (
                    HeaderPolicy::default(),
                    std::collections::BTreeSet::new(),
                    None,
                )
            };
        let has_policy = !header_policy.is_empty();
        // A connection check answers in seconds, with the service's own
        // words, rather than waiting out an outage; it can be run again.
        let retry = RetryPolicy {
            unreachable_window: if self.probing {
                Duration::ZERO
            } else {
                config.harness.connect_retry_window()
            },
            ..RetryPolicy::default()
        };
        let raw_session = route
            .provider
            .account()
            .and_then(|id| state.catalog.accounts.get(id));
        let observation_epoch = raw_session.as_ref().map_or(0, |s| s.observation_epoch());
        let provider_name = self.group_name(&route.provider);
        let http1_only_state = rustls_provider::http1_only_state();
        {
            let cached = self.cached.lock();
            if let Some(entry) = cached.as_ref()
                && entry.route == route
                && entry.retry == retry
                && entry.settings == settings
                && entry.header_policy == header_policy
                && entry.thread_flags == thread_flags
                && same_session(&entry.raw_session, &raw_session)
                && entry.observation_epoch == observation_epoch
                && entry.scope_key == scope_key
                && entry.epoch == epoch
                && Arc::ptr_eq(&entry.backoff, &backoff)
                && entry.http1_only_state == http1_only_state
                && entry.provider_name == provider_name
            {
                return Ok(ResolvedClient {
                    client: entry.client.clone(),
                    route,
                    settings,
                    has_policy,
                    backoff,
                    scope_key,
                    epoch,
                });
            }
        }
        let session = scoped_session_for(
            &self.core,
            &route.provider,
            &scope_key,
            epoch,
            self.thread_id.as_deref(),
            self.active_presets(),
        );
        let client = wire_client_with_policy(
            &route.provider,
            route.dialect.clone(),
            retry.clone(),
            settings.header.as_deref(),
            header_policy.clone(),
            preflight,
            session,
            Some(backoff.clone()),
            Some(provider_name.clone()),
        )?;
        {
            let mut cached = self.cached.lock();
            if state.catalog.current_epoch(&scope_key) == epoch
                && rustls_provider::http1_only_state() == http1_only_state
            {
                *cached = Some(CachedClient {
                    route: route.clone(),
                    retry,
                    settings: settings.clone(),
                    header_policy,
                    thread_flags,
                    raw_session,
                    observation_epoch,
                    scope_key: scope_key.clone(),
                    epoch,
                    provider_name,
                    backoff: backoff.clone(),
                    http1_only_state,
                    client: client.clone(),
                });
            }
        }
        Ok(ResolvedClient {
            client,
            route,
            settings,
            has_policy,
            backoff,
            scope_key,
            epoch,
        })
    }

    /// The provider group's id and display name (`provider::group_leads`), so
    /// the providers one sign-in adds (one per wire API) read as one in
    /// Settings, the model picker, and latency analytics.
    fn group_identity(&self, provider: &Provider) -> (String, String) {
        let config = self.core.state.config.lock();
        let leads = crate::provider::group_leads(&config.providers);
        let lead = leads.get(provider.id.as_str()).copied().unwrap_or(provider);
        (lead.id.clone(), lead.display_name().to_owned())
    }

    /// What Settings and the model picker call `provider`: its group's name
    /// (`provider::group_leads`), so a card about one of the providers one
    /// sign-in adds names them as the user knows them.
    fn group_name(&self, provider: &Provider) -> String {
        self.group_identity(provider).1
    }
    fn effective_model(&self, config: &Config, model: &str) -> String {
        let thread_model = self
            .thread_id
            .as_deref()
            .and_then(|id| self.core.state.reader.lock().find_thread(id).ok().flatten())
            .filter(|t| t.privacy_locked && !t.model.is_empty() && t.model != model)
            .filter(|_| {
                let presets = self.active_presets();
                match crate::provider::split(&config.providers, model) {
                    Some((provider, _)) => is_overflow_source(provider, presets),
                    None => !model.contains('/'),
                }
            })
            .map(|t| t.model);
        thread_model.unwrap_or_else(|| model.to_owned())
    }
}

fn provider_replay_matches(cached: &Provider, current: &Provider) -> bool {
    cached.id == current.id
        && cached.api == current.api
        && cached.preset == current.preset
        && cached.dialect == current.dialect
        && cached.owner_dialects == current.owner_dialects
        && cached.models == current.models
        && cached.open_router() == current.open_router()
}

impl ResponsesClient for RoutedClient {
    /// Sends `request` to its model's provider: the model id that provider
    /// serves (or the context tier's `modelId`), an effort the provider
    /// takes, and hosted web search only where the provider hosts it.
    fn stream<'a>(
        &'a self,
        request: &'a Request,
        sink: EventSink,
    ) -> BoxFuture<'a, Result<Completion>> {
        Box::pin(async move {
            let presets = self.active_presets();
            let mut model_override: Option<String> = None;
            let mut allow_overflow = self.allow_thread_overflow;
            let mut pending_overflow_commit: Option<PendingOverflowCommit> = None;
            loop {
                if !self.probing
                    && let Some(thread_id) = self.thread_id.as_deref()
                {
                    crate::warp_budgets::wait_for_budget(&self.core, thread_id, self.background)
                        .await?;
                }
                let mut effective_model = model_override
                    .as_deref()
                    .unwrap_or(request.model.as_str())
                    .to_owned();
                let thread = match self.thread_id.as_deref() {
                    Some(thread_id) => Some(
                        self.core
                            .state
                            .reader
                            .lock()
                            .find_thread(thread_id)?
                            .ok_or_else(|| {
                                RequestError::Terminal(format!(
                                    "Thread {thread_id} no longer exists; refusing model request."
                                ))
                            })?,
                    ),
                    None => None,
                };
                if let Some(thread) = &thread {
                    // After a mid-turn privacy-locked overflow, the in-memory harness
                    // session may still hold the pre-overflow trace-shared ref for
                    // subsequent tool-loop calls in the same turn; follow the thread's
                    // durable privacy-locked route instead of reverting. Never rewrite
                    // unparseable `<missing-provider>/<model>` references.
                    if thread.privacy_locked
                        && !thread.model.is_empty()
                        && thread.model != effective_model
                    {
                        let config = self.core.state.config.lock().clone();
                        let stale_is_overflow_source =
                            match crate::provider::split(&config.providers, &effective_model) {
                                Some((provider, _)) => is_overflow_source(provider, presets),
                                None => !effective_model.contains('/'),
                            };
                        if stale_is_overflow_source {
                            effective_model = thread.model.clone();
                        }
                    }
                }
                let route = route(&self.core.state, &effective_model).await?;
                if thread.as_ref().is_some_and(|thread| thread.privacy_locked)
                    && is_trace_shared_provider(&self.core, &route.provider, presets)
                {
                    return Err(RequestError::Terminal(
                        "This thread is privacy-locked. Choose a private model or add credits to continue."
                            .to_owned(),
                    )
                    .into());
                }
                if let Some(thread) = &thread {
                    crate::modules::require_recognized_flags_for_host(
                        &self.core.state.host,
                        &thread.flags,
                    )?;
                    crate::modules::model_request_policy(&self.core, thread, &route.provider)?;
                }
                let accounts = &self.core.state.catalog.accounts;
                accounts.try_recover(&route.provider, false).await;
                if let Err(error) = accounts.require_ready(&route.provider) {
                    if !self.probing
                        && let Some(name) = route.provider.account()
                        && let Some(account) = accounts.get(name)
                        && let Some(notice) = sign_in_notice(
                            name,
                            &account.label(),
                            &self.group_name(&route.provider),
                            account.readiness(),
                        )
                    {
                        crate::errors::show(&self.core, notice);
                    }
                    return Err(error);
                }
                if let Some(name) = route.provider.account() {
                    crate::errors::withdraw_account(&self.core, name);
                }
                let ResolvedClient {
                    client,
                    route,
                    settings,
                    has_policy,
                    backoff,
                    scope_key,
                    epoch,
                } = self.client_for(route, &effective_model)?;
                if self.probing && !crate::sharing::can_probe(&self.core, &route.provider) {
                    bail!("Waiting for the provider’s data sharing settings");
                }
                let routed = routed_request(
                    request,
                    settings.model_id.unwrap_or(route.model.clone()),
                    &route.dialect,
                );
                let (provider_id, provider_name) = self.group_identity(&route.provider);
                let routed_provider = route.provider.clone();
                let (inner_tx, mut inner_rx) = mpsc::channel(64);
                let sink_for_attempt = sink.clone();
                let mut pending_commit = pending_overflow_commit.take();
                let forward = async move {
                    let mut emitted_output = false;
                    while let Some(mut event) = inner_rx.recv().await {
                        let is_output = matches!(
                            event,
                            StreamEvent::ItemAdded(_)
                                | StreamEvent::TextDelta { .. }
                                | StreamEvent::ReasoningDelta { .. }
                                | StreamEvent::ArgumentsDelta { .. }
                                | StreamEvent::ItemDone(_)
                                | StreamEvent::Completed { .. }
                        );
                        if is_output {
                            emitted_output = true;
                            if let Some(commit) = pending_commit.take() {
                                commit_auto_overflow_in(&self.core, presets, &commit);
                            }
                        }
                        if let StreamEvent::Answered(routing) = &mut event {
                            routing.provider = Some(provider_id.clone());
                            routing.provider_name = Some(provider_name.clone());
                            routing.route =
                                Some(crate::provider::classify_route(&routed_provider, routing));
                        }
                        if sink_for_attempt.send(event).await.is_err() {
                            break;
                        }
                    }
                    (emitted_output, pending_commit)
                };
                // Read before the request leaves: whoever signs in while it
                // runs gets none of the answer's tool calls.
                let signed_in = route.provider.account().and_then(|account| {
                    let session = self.core.state.sign_ins.get(account).ok()?;
                    Some(river_pilot_harness::responses::SignedIn {
                        account: account.to_owned(),
                        sign_in: session.epoch(),
                    })
                });
                let (mut result, (emitted_output, remaining_commit)) =
                    tokio::join!(client.stream(&routed, inner_tx), forward);
                if !self.probing
                    && !self.background
                    && let Err(error) = &result
                    && matches!(
                        error.downcast_ref::<RequestError>(),
                        Some(RequestError::Terminal(msg))
                            if msg == crate::warp_budgets::ERR_BUDGET_REACHED
                    )
                {
                    pending_overflow_commit = remaining_commit;
                    continue;
                }
                if let Ok(completion) = &mut result {
                    completion.account = signed_in;
                    if !self.probing
                        && let Some(thread_id) = self.thread_id.as_deref()
                    {
                        crate::warp_budgets::record_model_usage(
                            &self.core,
                            thread_id,
                            &completion.usage,
                        );
                    }
                }
                if result.is_ok()
                    && let Some(commit) = remaining_commit
                {
                    commit_auto_overflow_in(&self.core, presets, &commit);
                }
                if has_policy
                    && let Err(error) = &result
                    && matches!(
                        error.downcast_ref::<RequestError>(),
                        Some(RequestError::Terminal(_))
                    )
                {
                    crate::modules::on_model_request_policy_failure(&self.core, &route.provider);
                }
                let provider = self.group_name(&route.provider);
                match &result {
                    Ok(_) => {
                        withdraw_status_notice_for_epoch(
                            &self.core,
                            &scope_key,
                            epoch,
                            &status_notice_account(&route.provider),
                            &backoff,
                        );
                    }
                    Err(error) => {
                        if let Some(RequestError::Paused {
                            message,
                            refusal_generation,
                        }) = error.downcast_ref()
                        {
                            if !self.probing {
                                show_status_notice_for_epoch(
                                    &self.core,
                                    &scope_key,
                                    epoch,
                                    Some((&backoff, *refusal_generation)),
                                    paused_card(&provider, &route.provider, message),
                                );
                            }
                            return Err(RequestError::Paused {
                                message: paused_message(&provider, message),
                                refusal_generation: *refusal_generation,
                            }
                            .into());
                        }
                        if let Some(RequestError::Refused {
                            code,
                            message,
                            url,
                            refusal_generation,
                        }) = error.downcast_ref()
                        {
                            if !self.probing {
                                let card = refusal_card(
                                    &provider,
                                    &route.provider,
                                    code,
                                    message,
                                    url.as_deref(),
                                );
                                let sharing = card.sharing.clone();
                                let shown = show_status_notice_for_epoch(
                                    &self.core,
                                    &scope_key,
                                    epoch,
                                    Some((&backoff, *refusal_generation)),
                                    card,
                                );
                                if let Some(account) = sharing.filter(|_| shown) {
                                    let daemon = crate::instance::own_command();
                                    return Err(RequestError::Terminal(review_sharing(
                                        daemon, &account,
                                    ))
                                    .into());
                                }
                            }
                            if code == CLIENT_REQUIRED {
                                return Err(RequestError::Refused {
                                    code: code.clone(),
                                    message: client_required_message(&provider, message),
                                    url: url.clone(),
                                    refusal_generation: *refusal_generation,
                                }
                                .into());
                            }
                        } else if let Some(RequestError::Terminal(detail)) = error.downcast_ref() {
                            let is_quota = is_quota_exhausted(detail);
                            let can_offer_overflow = self.allow_thread_overflow
                                && is_quota
                                && is_overflow_source(&route.provider, presets);
                            if allow_overflow
                                && can_offer_overflow
                                && !emitted_output
                                && let Some(thread_id) = self.thread_id.as_deref()
                                && self.core.state.config.lock().auto_overflow_to_wallet
                                && let Some(overflow_model) = resolve_auto_overflow_in(
                                    &self.core,
                                    presets,
                                    thread_id,
                                    &route.provider,
                                    &effective_model,
                                    &route.model,
                                )
                                .await
                            {
                                pending_overflow_commit = Some(PendingOverflowCommit {
                                    thread_id: thread_id.to_owned(),
                                    expected_source_model: effective_model.clone(),
                                    expected_source_provider_id: route.provider.id.clone(),
                                    target_model: overflow_model.clone(),
                                });
                                model_override = Some(overflow_model);
                                allow_overflow = false;
                                continue;
                            }
                            if !self.probing {
                                // Only attach overflow CTA metadata on primary thread turns
                                // (never on auxiliary callers like memory dream, title
                                // generation, next-message, or connection checks).
                                let overflow_target = can_offer_overflow
                                    .then(|| {
                                        let thread_id = self.thread_id.clone()?;
                                        let wallet_preset = find_wallet_preset(
                                            presets,
                                            Some(&route.provider.preset),
                                        )?;
                                        Some(crate::errors::OverflowNotice {
                                            preset: wallet_preset.id.clone(),
                                            model: route.model.clone(),
                                            thread_id: Some(thread_id),
                                        })
                                    })
                                    .flatten();
                                if let Some(card) =
                                    limit_card_with_overflow(&provider, detail, overflow_target)
                                {
                                    show_status_notice_for_epoch(
                                        &self.core, &scope_key, epoch, None, card,
                                    );
                                }
                            }
                        }
                    }
                }
                return result;
            }
        })
    }

    fn omits_tools_on_read_only(&self, model: &str) -> bool {
        let config = self.core.state.config.lock().clone();
        let effective = self.effective_model(&config, model);
        if let Some((provider, _)) = crate::provider::split(&config.providers, &effective) {
            return provider.api == Api::Interactions;
        }
        if let Some(cached) = self.cached.lock().as_ref()
            && cached.route.model == effective
        {
            return cached.client.omits_tools_on_read_only(&cached.route.model);
        }
        matches!(
            config.providers.as_slice(),
            [only] if only.api == Api::Interactions
        )
    }

    fn reasoning_replay(&self, model: &str) -> river_pilot_harness::compaction::ReasoningReplay {
        use river_pilot_harness::compaction::ReasoningReplay;

        let config = self.core.state.config.lock().clone();
        let effective = self.effective_model(&config, model);
        let settings = config
            .model_info(&effective)
            .windows
            .remove(&config.window(&effective, self.window).to_string())
            .unwrap_or_default();
        let resolved = match crate::provider::split(&config.providers, &effective) {
            Some((provider, model_id)) => Some((provider, model_id)),
            None => match config.providers.as_slice() {
                [only] => Some((only, effective.as_str())),
                _ => self
                    .core
                    .state
                    .catalog
                    .known_provider(&config, &effective)
                    .map(|provider| (provider, effective.as_str())),
            },
        };
        let Some((provider, model_id)) = resolved else {
            return ReasoningReplay::All;
        };
        let owned_by = if matches!(provider.api, Api::Responses | Api::Chat)
            && provider.has_owner_dialects()
        {
            let Some(owner) = self.core.state.catalog.resolved_owner(provider, model_id) else {
                return ReasoningReplay::All;
            };
            owner
        } else {
            None
        };
        if let Some(cached) = self.cached.lock().as_ref()
            && cached.settings == settings
            && provider_replay_matches(&cached.route.provider, provider)
            && cached.route.model == model_id
            && (!provider.has_owner_dialects() || cached.route.owned_by == owned_by)
        {
            let wire_model = cached
                .settings
                .model_id
                .as_deref()
                .unwrap_or(&cached.route.model);
            return cached.client.reasoning_replay(wire_model);
        }
        match provider.api {
            Api::Messages => ReasoningReplay::Messages,
            Api::Interactions => ReasoningReplay::Interactions,
            Api::Responses | Api::Chat => {
                let wire_model = settings.model_id.as_deref().unwrap_or(model_id);
                let dialect = provider.dialect_for(wire_model, owned_by.as_deref());
                match provider.api {
                    Api::Responses => ReasoningReplay::Responses {
                        source: dialect.reasoning_source(),
                        reasoning_text: dialect.reasoning_text,
                    },
                    Api::Chat => ReasoningReplay::Chat {
                        source: dialect.reasoning_source(),
                        reasoning_text: dialect.reasoning_text,
                        open_router_model: dialect.open_router.then(|| wire_model.to_owned()),
                    },
                    Api::Messages | Api::Interactions => unreachable!(),
                }
            }
        }
    }
}

/// What a person whose `label` account is blocked is told where only text
/// shows, such as a turn's error. It says how to appeal, never why.
pub(crate) fn account_blocked(label: &str, appeal: &str) -> String {
    format!(
        "Your {label} account is blocked. If you think this is a mistake, submit an appeal: {appeal}"
    )
}

/// The Needs-you card of the blocked `account`, called `label`: the same one
/// however River Pilot learned of the block, a refused request or a refused
/// renewal, so there is never a second.
pub(crate) fn blocked_notice(account: &str, label: &str, appeal: &str) -> crate::errors::Notice {
    crate::errors::Notice {
        url: Some(appeal.to_owned()),
        url_label: Some("Submit an appeal".to_owned()),
        account: Some(status_notice_account_for(account)),
        ..crate::errors::Notice::new(
            &blocked_title(label),
            "River Pilot can’t use it. If you think this is a mistake, submit an appeal.",
        )
    }
}

/// Raises that card for what was learned at the account's `epoch`, unless the
/// account changed again since.
pub(crate) fn show_blocked(core: &Core, account: &str, epoch: u64, label: &str, appeal: &str) {
    {
        let entries = core.state.catalog.account_epochs.lock();
        let entry = entries.get(&session_scope_key(account));
        if entry.map_or(1, |entry| entry.epoch) != epoch {
            return;
        }
        let mut notices = core.state.notices.lock();
        // One that said to sign in again no longer holds.
        notices.retain(|notice| notice.account.as_deref() != Some(account));
        crate::errors::insert_notice_locked(&mut notices, blocked_notice(account, label, appeal));
    }
    crate::errors::emit_notices(core);
}

/// The Needs-you card for an account that is not ready to authorize requests:
/// names the account, says why, and offers Open Providers. While a sign-in is
/// already in progress (`Readiness::Pending`), no card is shown.
fn sign_in_notice(
    account: &str,
    label: &str,
    group: &str,
    readiness: Readiness,
) -> Option<crate::errors::Notice> {
    let (title, text) = match readiness {
        Readiness::Ready | Readiness::Pending => return None,
        Readiness::Blocked(appeal) => return Some(blocked_notice(account, label, appeal)),
        Readiness::SignedOut => (
            format!("Sign in to {label}"),
            format!(
                "{group} needs you signed in to {label}. Sign in under Settings → Providers, then send the thread a message to retry."
            ),
        ),
        Readiness::RequiresReauth => {
            let lead = if group == label {
                format!("Your {label} session expired.")
            } else {
                format!("Your {label} session expired for {group}.")
            };
            (
                format!("Sign in to {label} again"),
                format!(
                    "{lead} Sign in again under Settings → Providers, then send the thread a message to retry."
                ),
            )
        }
        Readiness::SigningOut => (
            format!("Finish signing out of {label}"),
            format!(
                "Your previous {label} sign-out did not finish. Retry signing out under Settings → Providers, then sign in again."
            ),
        ),
    };
    Some(crate::errors::Notice {
        open_providers: true,
        account: Some(account.to_owned()),
        ..crate::errors::Notice::new(&title, &text)
    })
}

/// The client for `provider`'s wire API, reading `dialect`, with the
/// signed-in account a `session:` credential names.
#[cfg(test)]
pub(crate) fn wire_client(
    provider: &Provider,
    dialect: Dialect,
    retry: RetryPolicy,
    header: Option<&str>,
    session: Option<Arc<dyn SessionAuth>>,
) -> Result<Arc<dyn ResponsesClient>> {
    wire_client_with_policy(
        provider,
        dialect,
        retry,
        header,
        HeaderPolicy::default(),
        None,
        session,
        None,
        None,
    )
}

#[expect(clippy::too_many_arguments)]
pub(crate) fn wire_client_with_policy(
    provider: &Provider,
    dialect: Dialect,
    retry: RetryPolicy,
    header: Option<&str>,
    header_policy: HeaderPolicy,
    preflight: Option<Preflight>,
    session: Option<Arc<dyn SessionAuth>>,
    backoff: Option<Arc<SharedBackoff>>,
    provider_name: Option<String>,
) -> Result<Arc<dyn ResponsesClient>> {
    let endpoint = provider.endpoint();
    Ok(match provider.api {
        Api::Responses => Arc::new(
            HttpClient::new(endpoint, retry)?
                .with_extra_headers(provider.headers.iter())?
                .with_header(header)?
                .with_header_policy(header_policy)?
                .with_preflight(preflight)
                .with_dialect(dialect)
                .with_session(session)
                .with_backoff(backoff)
                .with_provider_name(provider_name),
        ),
        Api::Messages => Arc::new(
            MessagesClient::new(endpoint, retry)?
                .with_extra_headers(provider.headers.iter())?
                .with_header(header)?
                .with_header_policy(header_policy)?
                .with_preflight(preflight)
                .with_dialect(dialect)?
                .with_session(session)
                .with_backoff(backoff)
                .with_provider_name(provider_name),
        ),
        Api::Interactions => Arc::new(
            InteractionsClient::new(endpoint, retry)?
                .with_extra_headers(provider.headers.iter())?
                .with_header(header)?
                .with_header_policy(header_policy)?
                .with_preflight(preflight)
                .with_dialect(dialect)
                .with_session(session)
                .with_backoff(backoff)
                .with_provider_name(provider_name),
        ),
        Api::Chat => Arc::new(
            ChatClient::new(endpoint, retry)?
                .with_extra_headers(provider.headers.iter())?
                .with_header(header)?
                .with_header_policy(header_policy)?
                .with_preflight(preflight)
                .with_dialect(dialect)
                .with_session(session)
                .with_backoff(backoff)
                .with_provider_name(provider_name),
        ),
    })
}

/// `request` as its provider gets it: the model id that provider serves,
/// an effort the provider takes, and hosted web search only where the
/// provider hosts it and neither the preset nor the model's `GET /models`
/// `prefers_search_tool` flag prefers the `web_search` tool the request lists.
pub(crate) fn routed_request(request: &Request, model: String, dialect: &Dialect) -> Request {
    let mut request = request.clone();
    request.model = model;
    request.effort = dialect.effort(request.effort.as_deref());
    let own_tool = dialect.prefers_search_tool
        && river_pilot_harness::hosted_search::lists_replaced(&request.tools);
    if !dialect.hosted_search || own_tool {
        request.web_search = None;
    }
    request
}

/// The Needs-you card for `provider`'s refusal of the account
/// (`river_pilot_harness::responses::REFUSALS`, `USAGE_REFUSAL`), which `name`
/// names as the user knows it (`refusal`). The refusal's `url` is a link on
/// the card, https only. A refusal for data not shared offers the data
/// sharing of the account whose preset offers it (`crate::sharing`); one
/// for terms not accepted offers to sign the account in again, as its
/// service shows the terms when one signs in, and its `url` is the terms.
fn refusal_card(
    name: &str,
    provider: &Provider,
    code: &str,
    message: &str,
    url: Option<&str>,
) -> crate::errors::Notice {
    let code = match code {
        TRACE_SHARING_REQUIRED => SHARING_REQUIRED,
        other => other,
    };
    if code == "blocked"
        && let Some(account) = provider.account()
        && let Some(appeal) = crate::provider::preset(&provider.preset)
            .map(|preset| preset.appeal_url.as_str())
            .filter(|appeal| !appeal.is_empty() && url == Some(*appeal))
    {
        return blocked_notice(account, name, appeal);
    }
    let sharing = (code == SHARING_REQUIRED)
        .then(|| crate::sharing::offered_by(provider))
        .flatten();
    // The OAuth sign-ins' accounts (`crate::oauth`); ChatGPT's own sign-in
    // has its own controls.
    let sign_in = (code == TERMS_REQUIRED)
        .then(|| provider.account())
        .flatten()
        .filter(|account| *account != crate::oauth::CHATGPT);
    let (title, text) = refusal(name, code, message, sharing.is_some(), sign_in.is_some());
    // A card that opens the provider's data sharing in place needs no page
    // for it.
    let url = url
        .filter(|url| crate::sharing::https(url))
        .filter(|_| sharing.is_none());
    let account = (!matches!(
        code,
        river_pilot_harness::responses::USAGE_REFUSAL
            | "not_allowed"
            | "staff_check_failed"
            | SHARING_REQUIRED
            | TERMS_REQUIRED
    ))
    .then(|| status_notice_account(provider));
    crate::errors::Notice {
        url: url.map(str::to_owned),
        url_label: (code == TERMS_REQUIRED && url.is_some()).then(|| "Read the terms".to_owned()),
        sharing: sharing.map(str::to_owned),
        sign_in: sign_in.map(str::to_owned),
        open_update: code == CLIENT_REQUIRED,
        account,
        ..crate::errors::Notice::new(&title, &text)
    }
}

/// The title and text of the card for `provider`'s refusal `code`, with the
/// service's own words, `message`, where it gave them, on a card that offers
/// the provider's data sharing (`sharing`) or signing in to it again
/// (`sign_in`).
fn refusal(
    provider: &str,
    code: &str,
    message: &str,
    sharing: bool,
    sign_in: bool,
) -> (String, String) {
    let said = sentence(message);
    match code {
        river_pilot_harness::responses::USAGE_REFUSAL => (
            format!("{provider} can't bill your account"),
            format!("{message} Then send the thread a message to retry."),
        ),
        "not_allowed" if !said.is_empty() => (
            format!("{provider} access needed"),
            format!("{said} When you have access, send the thread a message to retry."),
        ),
        "not_allowed" => (
            format!("{provider} access needed"),
            format!(
                "Your {provider} account may not use it yet. Ask its administrators for access, then send the thread a message to retry."
            ),
        ),
        "staff_check_failed" => (
            format!("{provider} could not confirm your access"),
            format!(
                "Sign out of {provider} and sign in again under Settings → Providers, then send the thread a message to retry."
            ),
        ),
        SHARING_REQUIRED => (
            format!("{provider} data sharing needed"),
            format!(
                "{} {}",
                said_or(
                    said,
                    format!("{provider} requires data sharing for your account.")
                ),
                if sharing {
                    "Review it here; once it is on, send the thread a message to retry."
                } else {
                    "Once it is on, send the thread a message to retry."
                }
            ),
        ),
        TERMS_REQUIRED => {
            let tells_sign_in = said.to_ascii_lowercase().contains("sign in");
            let follow_up = if sign_in && !tells_sign_in {
                format!(
                    "Sign in to {provider} again to accept them, then send the thread a message to retry."
                )
            } else if tells_sign_in {
                "Then send the thread a message to retry.".to_owned()
            } else {
                "Accept them, then send the thread a message to retry.".to_owned()
            };
            (
                format!("{provider} terms to accept"),
                format!(
                    "{} {follow_up}",
                    said_or(said, format!("{provider} asks you to accept its terms.")),
                ),
            )
        }
        CLIENT_REQUIRED => {
            let lead = said_or(
                said,
                format!("This River Pilot build isn't accepted by {provider}."),
            );
            let text = if lead.to_ascii_lowercase().contains("update") {
                format!("{lead} Then send the thread a message to retry.")
            } else {
                format!("{lead} Update River Pilot, then send the thread a message to retry.")
            };
            (client_required_title(provider), text)
        }
        "blocked" => {
            let lead = said_or(
                said,
                format!("{provider} refuses requests from your account."),
            );
            let text = if lead.to_ascii_lowercase().contains("support") {
                lead
            } else {
                format!("{lead} Contact {provider} support if you think this is a mistake.")
            };
            (blocked_title(provider), text)
        }
        _ => {
            let lead = said_or(said, format!("{provider} refused the request."));
            let lower = lead.to_ascii_lowercase();
            let text = if lower.contains("support") || lower.contains("administrator") {
                lead
            } else {
                format!("{lead} Contact {provider} support if you think this is a mistake.")
            };
            (refused_title(provider), text)
        }
    }
}

/// Scoped `Notice.account` tag for one signed-in account's pause/refusal status
/// cards so each account holds at most one status card via `errors::show` and
/// clears it via `errors::withdraw_account` without colliding with sign-in
/// readiness withdrawals (`withdraw_account(core, account)`).
pub(crate) fn status_notice_account_for(account: &str) -> String {
    format!("status:{account}")
}

fn status_notice_account(provider: &Provider) -> String {
    match provider.account() {
        Some(name) => status_notice_account_for(name),
        None => format!("status:provider:{}", provider.id),
    }
}

fn paused_title(provider: &str) -> String {
    format!("{provider} inference is paused")
}

fn blocked_title(provider: &str) -> String {
    format!("Your {provider} account is blocked")
}

fn refused_title(provider: &str) -> String {
    format!("{provider} refused the request")
}

fn client_required_title(provider: &str) -> String {
    format!("Update River Pilot to use {provider}")
}

fn client_required_message(provider: &str, message: &str) -> String {
    let said = sentence(message);
    if said.is_empty() {
        format!("This River Pilot build isn't accepted by {provider}; update River Pilot.")
    } else if said.to_ascii_lowercase().contains("update") {
        said
    } else {
        format!("This River Pilot build isn't accepted by {provider}; update River Pilot. {said}")
    }
}

/// Clear thread error message when a provider reports inference is paused.
fn paused_message(provider: &str, message: &str) -> String {
    let said = sentence(message);
    let prefix = paused_title(provider);
    if said.is_empty() {
        format!(
            "{prefix}. Try again later, or add another provider in Settings → Providers meanwhile."
        )
    } else if said
        .to_ascii_lowercase()
        .starts_with(&prefix.to_ascii_lowercase())
    {
        said
    } else {
        format!("{prefix}. {said}")
    }
}

/// Needs-you card when a provider reports inference is temporarily paused,
/// offering to open Settings → Providers so the user can switch providers.
fn paused_card(provider: &str, target: &Provider, message: &str) -> crate::errors::Notice {
    let said = sentence(message);
    let lower = said.to_ascii_lowercase();
    let mentions_providers = lower.contains("provider") || lower.contains("settings");
    let text = if said.is_empty() {
        format!(
            "{provider} inference is temporarily paused. Try again later, or add another provider in Settings → Providers meanwhile."
        )
    } else if mentions_providers {
        said
    } else {
        format!("{said} You can add another provider in Settings → Providers meanwhile.")
    };
    crate::errors::Notice {
        open_providers: true,
        account: Some(status_notice_account(target)),
        ..crate::errors::Notice::new(&paused_title(provider), &text)
    }
}

/// Finds a wallet-bearing preset (`preset.wallet.is_some()`), excluding
/// `exclude_preset` if provided.
fn find_wallet_preset<'a>(
    presets: &'a [crate::provider::Preset],
    exclude_preset: Option<&str>,
) -> Option<&'a crate::provider::Preset> {
    presets.iter().find(|preset| {
        preset.wallet.is_some()
            && preset.oauth.is_some()
            && exclude_preset.is_none_or(|excluded| preset.id != excluded)
    })
}

/// Whether `provider` belongs to a sharing-capable preset whose trace sharing
/// is currently active (or unknown after restart — failing closed for
/// privacy-locked threads). Accounts whose sharing state has been read as
/// explicitly disabled (`Some(false)`, such as staff or private non-sharing
/// plans) are NOT treated as trace-shared.
pub(crate) fn is_trace_shared_provider(
    core: &Core,
    provider: &Provider,
    presets: &[crate::provider::Preset],
) -> bool {
    let is_sharing_preset = presets
        .iter()
        .find(|preset| preset.id == provider.preset)
        .is_some_and(|preset| preset.sharing.is_some() && preset.wallet.is_none());
    if !is_sharing_preset {
        return false;
    }
    let enabled = provider.account().and_then(|account| {
        let session = core.state.sign_ins.get(account).ok()?;
        if !Account::ready(&session) {
            return None;
        }
        core.state.sharing.is_enabled(account, session.epoch())
    });
    match enabled {
        Some(false) => false,
        Some(true) | None => true,
    }
}

/// Whether `model` names a configured trace-shared provider.
pub(crate) fn is_trace_shared_model(core: &Core, config: &Config, model: &str) -> bool {
    let presets = crate::provider::presets();
    crate::provider::split(&config.providers, model)
        .is_some_and(|(provider, _)| is_trace_shared_provider(core, provider, presets))
}

/// Whether `provider` belongs to a sharing-capable preset without a wallet
/// (`preset.sharing.is_some() && preset.wallet.is_none()`), making it an
/// eligible source for overflow onto a wallet-backed provider.
fn is_overflow_source(provider: &Provider, presets: &[crate::provider::Preset]) -> bool {
    presets
        .iter()
        .find(|preset| preset.id == provider.preset)
        .is_some_and(|preset| preset.sharing.is_some() && preset.wallet.is_none())
}

fn is_wallet_provider(
    provider: &Provider,
    presets: &[crate::provider::Preset],
    exclude_preset: Option<&str>,
) -> bool {
    if exclude_preset.is_some_and(|excluded| provider.preset == excluded) {
        return false;
    }
    presets
        .iter()
        .find(|preset| preset.id == provider.preset)
        .is_some_and(|preset| preset.wallet.is_some())
}

fn find_overflow_target(
    config: &Config,
    presets: &[crate::provider::Preset],
    failing_preset: Option<&str>,
    explicit_provider_id: Option<&str>,
) -> Option<Provider> {
    if let Some(id) = explicit_provider_id {
        return config
            .providers
            .iter()
            .find(|provider| {
                provider.id == id && is_wallet_provider(provider, presets, failing_preset)
            })
            .cloned();
    }
    config
        .providers
        .iter()
        .find(|provider| is_wallet_provider(provider, presets, failing_preset))
        .cloned()
}

fn patch_missing_sign_in(
    current: &Config,
    account: &str,
    oauth: &crate::oauth::SignInConfig,
) -> Option<Value> {
    if current.sign_ins.contains_key(account) {
        return None;
    }
    let mut sign_ins = current.sign_ins.clone();
    sign_ins.insert(account.to_owned(), oauth.clone());
    Some(json!({ "signIns": sign_ins }))
}

/// Resolves a built-in preset matching `account`.
/// Returns `Ok(Some(oauth))` when the preset defines an `[oauth]` table, or
/// `Ok(None)` for built-in sign-ins that need no `[signIns.<account>]` entry
/// in `config.toml` (for example ChatGPT).
fn resolve_builtin_sign_in(account: &str) -> Result<Option<crate::oauth::SignInConfig>> {
    let preset = crate::provider::presets()
        .iter()
        .find(|preset| preset.sign_in == account)
        .with_context(|| format!("Unknown built-in sign-in account: {account}"))?;
    let Some(oauth) = preset.oauth.clone() else {
        return Ok(None);
    };
    if let Some(vendor) = crate::oauth::left_out(&oauth) {
        bail!("{}", crate::oauth::left_out_reason(vendor));
    }
    Ok(Some(oauth))
}

/// Atomically ensures a built-in OAuth `[signIns.<account>]` entry is present
/// in `config.toml` under the config save lock without adding or modifying any
/// `[[providers]]`, leaving model routing untouched.
pub async fn ensure_sign_in(core: &Core, account: &str) -> Result<Value> {
    ensure_sign_in_with(core, account, |build_patch| async move {
        crate::config::patch_with(core, build_patch).await
    })
    .await
}

async fn ensure_sign_in_with<F, Fut>(core: &Core, account: &str, patch_config: F) -> Result<Value>
where
    F: FnOnce(Box<dyn FnOnce(&Config) -> Result<Option<Value>> + Send>) -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    let account = account.trim();
    anyhow::ensure!(!account.is_empty(), "Sign-in account name is required");
    let oauth = match resolve_builtin_sign_in(account) {
        Ok(Some(oauth)) => oauth,
        Ok(None) => {
            return Ok(json!({
                "account": account,
                "added": false,
            }));
        }
        Err(err) => {
            if core.state.config.lock().sign_ins.contains_key(account) {
                return Ok(json!({
                    "account": account,
                    "added": false,
                }));
            }
            return Err(err);
        }
    };
    let account_owned = account.to_owned();
    let added = patch_config(Box::new(move |current: &Config| {
        Ok(patch_missing_sign_in(current, &account_owned, &oauth))
    }))
    .await?;
    Ok(json!({
        "account": account,
        "added": added,
    }))
}

#[cfg(test)]
pub(crate) async fn ensure_sign_in_at_for_test(
    core: &Core,
    config_path: &std::path::Path,
    account: &str,
) -> Result<Value> {
    ensure_sign_in_with(core, account, |build_patch| async move {
        let current = crate::config::load(config_path)?;
        let Some(patch) = build_patch(&current)? else {
            return Ok(false);
        };
        crate::config::patch_at(core, config_path, patch)?;
        Ok(true)
    })
    .await
}

/// Atomically ensures a built-in OAuth `[wallet]` preset is present in
/// `config.toml` under the config save lock so a UI click never overwrites
/// concurrent provider edits with a stale window snapshot.
pub async fn ensure_wallet_preset(core: &Core, preset_id: &str) -> Result<Value> {
    let preset = crate::provider::preset(preset_id)
        .filter(|preset| preset.wallet.is_some() && preset.oauth.is_some())
        .with_context(|| format!("Unknown wallet provider preset: {preset_id}"))?;
    let oauth = preset
        .oauth
        .clone()
        .context("Wallet preset is missing [oauth]")?;
    let mut resolved_account = preset.sign_in.clone();
    let mut resolved_provider = preset
        .providers
        .first()
        .map(|provider| provider.id.clone())
        .unwrap_or_else(|| preset.id.clone());
    let added = crate::config::patch_with(core, |current| {
        if let Some(existing) = current
            .providers
            .iter()
            .find(|provider| provider.preset == preset.id)
        {
            resolved_provider = existing.id.clone();
            if let Some(account) = existing.account() {
                resolved_account = account.to_owned();
            }
            return Ok(patch_missing_sign_in(current, &resolved_account, &oauth));
        }
        let mut providers = current.providers.clone();
        let next_id = |existing: &[Provider], base: &str| {
            if !existing.iter().any(|p| p.id == base) {
                return base.to_owned();
            }
            for n in 2.. {
                let candidate = format!("{base}-{n}");
                if !existing.iter().any(|p| p.id == candidate) {
                    return candidate;
                }
            }
            unreachable!()
        };
        let mut added_ids = Vec::with_capacity(preset.providers.len());
        for template in &preset.providers {
            let mut provider = template.clone();
            provider.id = next_id(&providers, &template.id);
            added_ids.push(provider.id.clone());
            providers.push(provider);
        }
        if let Some(first) = added_ids.first() {
            resolved_provider = first.clone();
        }
        let mut sign_ins = current.sign_ins.clone();
        sign_ins
            .entry(resolved_account.clone())
            .or_insert_with(|| oauth.clone());
        Ok(Some(json!({
            "signIns": sign_ins,
            "providers": providers,
        })))
    })
    .await?;
    Ok(json!({
        "account": resolved_account,
        "providerId": resolved_provider,
        "added": added,
    }))
}

struct PendingOverflowCommit {
    thread_id: String,
    expected_source_model: String,
    expected_source_provider_id: String,
    target_model: String,
}

fn thread_matches_overflow_source(
    thread: &crate::model::Thread,
    config: &Config,
    presets: &[crate::provider::Preset],
    expected_source_model: &str,
    expected_source_provider_id: &str,
) -> bool {
    if thread.privacy_locked {
        return false;
    }
    let stored_model = if thread.model.is_empty() {
        config.default_model.as_str()
    } else {
        thread.model.as_str()
    };
    if stored_model != expected_source_model {
        return false;
    }
    match crate::provider::split(&config.providers, stored_model) {
        Some((provider, _)) => {
            provider.id == expected_source_provider_id && is_overflow_source(provider, presets)
        }
        None => config
            .providers
            .iter()
            .find(|provider| provider.id == expected_source_provider_id)
            .is_some_and(|provider| is_overflow_source(provider, presets)),
    }
}

async fn resolve_auto_overflow_in(
    core: &Core,
    presets: &[crate::provider::Preset],
    thread_id: &str,
    failing_provider: &Provider,
    effective_model: &str,
    bare_model: &str,
) -> Option<String> {
    let config = core.state.config.lock().clone();
    if !config.auto_overflow_to_wallet {
        return None;
    }
    {
        let store = core.state.store.lock();
        let thread = store.find_thread(thread_id).ok().flatten()?;
        if !thread_matches_overflow_source(
            &thread,
            &config,
            presets,
            effective_model,
            &failing_provider.id,
        ) {
            return None;
        }
    }
    let target = find_overflow_target(&config, presets, Some(&failing_provider.preset), None)?;
    let target_account = target.account()?;
    let accounts = &core.state.catalog.accounts;
    accounts.try_recover(&target, false).await;
    if accounts.require_ready(&target).is_err() {
        return None;
    }
    let candidate_ref = format!("{}/{bare_model}", target.id);
    let deadline = tokio::time::Instant::now() + LISTING_TIMEOUT;
    if core
        .state
        .catalog
        .serves_before(&config, &candidate_ref, Asking::List, deadline)
        .await
        != Some(true)
    {
        return None;
    }
    let wallet = crate::provider_wallet::read_account_in(core, presets, target_account).await?;
    if wallet.available_micro_usd <= 0 {
        return None;
    }
    // Re-check under the store lock before retrying on the wallet route so a
    // concurrent user model switch is never overridden.
    let still_eligible = {
        let live_config = core.state.config.lock().clone();
        let store = core.state.store.lock();
        store
            .find_thread(thread_id)
            .ok()
            .flatten()
            .is_some_and(|thread| {
                thread_matches_overflow_source(
                    &thread,
                    &live_config,
                    presets,
                    effective_model,
                    &failing_provider.id,
                )
            })
    };
    still_eligible.then_some(candidate_ref)
}

fn commit_auto_overflow_in(
    core: &Core,
    presets: &[crate::provider::Preset],
    commit: &PendingOverflowCommit,
) {
    let config = core.state.config.lock().clone();
    let updated = {
        let mut store = core.state.store.lock();
        let Some(thread) = store.find_thread(&commit.thread_id).ok().flatten() else {
            return;
        };
        if !thread_matches_overflow_source(
            &thread,
            &config,
            presets,
            &commit.expected_source_model,
            &commit.expected_source_provider_id,
        ) {
            return;
        }
        match store.patch(json!({
            "id": commit.thread_id,
            "model": commit.target_model,
            "privacyLocked": true,
        })) {
            Ok(updated) => updated,
            Err(_) => return,
        }
    };
    let _ = crate::warps::emit_threads(core, std::slice::from_ref(&updated));
    crate::errors::withdraw_overflow(core, Some(&commit.thread_id));
}

/// Switches `thread_id` privately onto a wallet provider (`<provider>/<model>`),
/// sets its durable `privacyLocked` marker so it never silently reverts to a
/// trace-shared provider, withdraws any overflow limit notice, and resumes the
/// thread immediately if its previous turn failed.
pub async fn overflow_thread_to_wallet(
    core: &Core,
    thread_id: &str,
    model: Option<&str>,
    provider_id: Option<&str>,
) -> Result<Value> {
    overflow_thread_to_wallet_in(
        core,
        crate::provider::presets(),
        thread_id,
        model,
        provider_id,
    )
    .await
}

pub(crate) async fn overflow_thread_to_wallet_in(
    core: &Core,
    presets: &[crate::provider::Preset],
    thread_id: &str,
    model: Option<&str>,
    provider_id: Option<&str>,
) -> Result<Value> {
    let config = core.state.config.lock().clone();
    let thread = {
        let store = core.state.store.lock();
        store.writable(thread_id)?;
        store.thread(thread_id)?
    };
    if thread.privacy_locked {
        bail!("This thread is already running privately on wallet credits");
    }
    let current_model = if thread.model.is_empty() {
        config.default_model.as_str()
    } else {
        thread.model.as_str()
    };
    let (current_provider, current_bare_model) =
        match crate::provider::split(&config.providers, current_model) {
            Some((provider, bare)) => (provider.clone(), bare.to_owned()),
            None => {
                let resolved = route(&core.state, current_model).await?;
                (resolved.provider, resolved.model)
            }
        };
    if !is_overflow_source(&current_provider, presets) {
        bail!(
            "Thread is currently using {} rather than an eligible overflow source provider",
            current_provider.display_name()
        );
    }
    let bare_model = match model.map(str::trim).filter(|value| !value.is_empty()) {
        Some(requested) => {
            // Only strip a configured provider prefix so bare namespaced model
            // IDs (e.g. `org/model-v3`) are compared intact.
            let bare = crate::provider::split(&config.providers, requested)
                .map_or(requested, |(_, bare)| bare)
                .trim();
            if bare != current_bare_model {
                bail!(
                    "Thread model changed to {current_bare_model} since the limit card was raised"
                );
            }
            bare.to_owned()
        }
        None => current_bare_model,
    };
    if bare_model.is_empty() {
        bail!("Model must not be empty");
    }
    let target = find_overflow_target(
        &config,
        presets,
        Some(&current_provider.preset),
        provider_id,
    )
    .context("Wallet provider is not configured yet. Add it in Settings → Providers first.")?;
    let accounts = &core.state.catalog.accounts;
    accounts.try_recover(&target, false).await;
    accounts.require_ready(&target)?;
    let target_account = target
        .account()
        .with_context(|| format!("{} is missing its sign-in account", target.display_name()))?;
    let target_model = format!("{}/{bare_model}", target.id);
    let deadline = tokio::time::Instant::now() + LISTING_TIMEOUT;
    if core
        .state
        .catalog
        .serves_before(&config, &target_model, Asking::List, deadline)
        .await
        != Some(true)
    {
        bail!("{} does not serve {bare_model}", target.display_name());
    }
    let wallet = crate::provider_wallet::read_account_in(core, presets, target_account)
        .await
        .with_context(|| {
            format!(
                "Could not verify your {} balance. Try again in a moment.",
                target.display_name()
            )
        })?;
    if wallet.available_micro_usd <= 0 {
        bail!(
            "Add credits to your {} wallet before continuing.",
            target.display_name()
        );
    }
    let epochs = core.state.agent.epochs(thread_id);
    let (updated, should_resume) = {
        let mut store = core.state.store.lock();
        let current = store.thread(thread_id)?;
        if current.privacy_locked {
            bail!("This thread is already running privately on wallet credits");
        }
        if current.model != thread.model {
            bail!("Thread model changed while checking wallet balance");
        }
        let mut updated = store.patch(json!({
            "id": thread_id,
            "model": target_model,
            "privacyLocked": true,
            "userModelAt": crate::store::utc_now(),
        }))?;
        let can_resume = current.status == crate::model::Status::Failed
            && current.placement != crate::model::Placement::Retired
            && current.hold.is_empty()
            && !current.deleted;
        if can_resume {
            if updated.queue_paused {
                updated.queue_paused = false;
                store.save_thread(&updated)?;
            }
            store.mark_interrupted_for_recovery(thread_id)?;
            updated = store.thread(thread_id)?;
        }
        (updated, can_resume)
    };
    crate::warps::emit_threads(core, std::slice::from_ref(&updated))?;
    crate::errors::withdraw_overflow(core, Some(thread_id));
    let mut resumed = false;
    if should_resume {
        crate::queue::submit_as(
            core,
            thread_id,
            String::new(),
            Vec::new(),
            Vec::new(),
            crate::queue::Delivery::Now,
            crate::queue::RequestOrigin::Resume {
                request: uuid::Uuid::new_v4().to_string(),
            },
            true,
            epochs,
        )?;
        resumed = true;
    }
    Ok(json!({
        "thread": updated,
        "model": target_model,
        "resumed": resumed,
    }))
}

pub(crate) struct LimitError {
    pub(crate) is_quota: bool,
    pub(crate) message: String,
    pub(crate) reset_at: Option<chrono::DateTime<chrono::Utc>>,
    pub(crate) retry_after_seconds: Option<u64>,
}

fn parse_reset_timestamp(value: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    value
        .as_str()
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .map(|at| at.with_timezone(&chrono::Utc))
        .or_else(|| {
            value
                .as_i64()
                .filter(|secs| *secs > 0)
                .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
        })
        .or_else(|| {
            value
                .as_str()
                .and_then(|raw| raw.parse::<i64>().ok())
                .filter(|secs| *secs > 0)
                .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
        })
}

pub(crate) fn parse_limit_error_details(detail: &str) -> Option<LimitError> {
    // `service_error` leads with the unescaped `error.message` followed by
    // `\n\n{path}: HTTP {status}: {json}` (and streamed quota errors use
    // `\n\nstream error: {json}`); split from the right so a multi-paragraph
    // `error.message` containing `{` never shadows the JSON.
    let raw = detail.rsplit_once("\n\n").map_or(detail, |(_, raw)| raw);
    let brace = raw.find('{')?;
    let body: Value = serde_json::from_str(&raw[brace..]).ok()?;
    let error = body.get("error")?;
    let code = error["code"].as_str().unwrap_or_default();
    let kind = error["type"].as_str().unwrap_or_default();
    let is_quota = river_pilot_harness::responses::quota_code(code)
        || river_pilot_harness::responses::quota_code(kind);
    let is_capacity = code == river_pilot_harness::responses::CAPACITY_EXHAUSTED
        || kind == river_pilot_harness::responses::CAPACITY_EXHAUSTED;
    if !is_quota && !is_capacity {
        return None;
    }
    let reset_at = parse_reset_timestamp(&error["reset_at"])
        .or_else(|| parse_reset_timestamp(&error["resets_at"]));
    let retry_after_seconds = error["retry_after_seconds"]
        .as_u64()
        .or_else(|| error["resets_in_seconds"].as_u64())
        .filter(|secs| *secs > 0);
    Some(LimitError {
        is_quota,
        message: sentence(error["message"].as_str().unwrap_or_default()),
        reset_at,
        retry_after_seconds,
    })
}

fn parse_limit_error(detail: &str) -> Option<(bool, String)> {
    let parsed = parse_limit_error_details(detail)?;
    Some((parsed.is_quota, parsed.message))
}

fn is_quota_exhausted(detail: &str) -> bool {
    parse_limit_error(detail).is_some_and(|(is_quota, _)| is_quota)
}

/// A Needs-you card for a provider whose allowance or shared capacity is
/// spent (`quota_code` or `CAPACITY_EXHAUSTED`), offering to open Settings →
/// Providers so the user can add or switch providers. None for other errors.
#[cfg(test)]
fn limit_card(provider: &str, detail: &str) -> Option<crate::errors::Notice> {
    limit_card_with_overflow(provider, detail, None)
}

fn limit_card_with_overflow(
    provider: &str,
    detail: &str,
    overflow_target: Option<crate::errors::OverflowNotice>,
) -> Option<crate::errors::Notice> {
    let (is_quota, said) = parse_limit_error(detail)?;
    let lower = said.to_ascii_lowercase();
    let mentions_providers = lower.contains("provider") || lower.contains("settings");
    let (title, fallback) = if is_quota {
        (
            format!("{provider} limit reached"),
            format!("Your {provider} allowance is spent."),
        )
    } else {
        (
            format!("{provider} capacity reached"),
            format!("{provider} capacity is exhausted for now."),
        )
    };
    let lead = said_or(said, fallback);
    let text = if mentions_providers {
        lead
    } else {
        format!("{lead} You can add another provider in Settings → Providers meanwhile.")
    };
    Some(crate::errors::Notice {
        open_providers: true,
        overflow_target,
        ..crate::errors::Notice::new(&title, &text)
    })
}

/// `said`, unless it is empty.
fn said_or(said: String, otherwise: String) -> String {
    if said.is_empty() { otherwise } else { said }
}

/// A service's words as a sentence on a card: trimmed, and ending in a
/// stop. Empty when it said nothing.
fn sentence(message: &str) -> String {
    let said = message.trim();
    if said.is_empty() || said.ends_with(['.', '!', '?']) {
        said.to_owned()
    } else {
        format!("{said}.")
    }
}

#[cfg(all(test, unix))]
#[path = "providers_tests.rs"]
mod tests;
