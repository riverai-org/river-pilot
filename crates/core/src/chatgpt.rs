#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use parking_lot::Mutex;
use reqwest::{Client, Url};
use river_pilot_harness::{CredentialError, SessionAuth, SessionCredentials};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing::warn;

use crate::{app::Platform, oauth::Status, provider_limits::ProviderLimitSnapshot};

mod resets;

const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const WHAT: &str = "ChatGPT sign-in";
/// Names the session file in errors.
const LABEL: &str = "River Pilot ChatGPT session";
const REAUTH: &str = "Your ChatGPT session could not be refreshed. Sign in to ChatGPT again.";
const UNREADABLE: &str = "The saved ChatGPT session could not be read. Sign in to ChatGPT again.";

type Notify = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct Session {
    inner: Arc<Mutex<Inner>>,
    storage: Arc<Storage>,
    refresh: Arc<tokio::sync::Mutex<()>>,
    /// Coalesce the login and desktop reads. A failed read must not retry on every turn.
    usage_fetch: Arc<tokio::sync::Mutex<Option<(u64, tokio::time::Instant)>>>,
    reset_choices: Arc<tokio::sync::Mutex<Vec<resets::Reset>>>,
    #[cfg(test)]
    usage_fixture: Option<String>,
    notify: Arc<Mutex<Option<Notify>>>,
    updates: tokio::sync::watch::Sender<()>,
    client: Client,
    issuer: String,
    port: u16,
    login_timeout: Duration,
    refresh_wait: Duration,
    refresh_retry_delay: Duration,
}

#[derive(Default)]
struct Inner {
    generation: u64,
    credentials: Option<Stored>,
    /// Only the last observation from this sign-in, never written to storage.
    usage: Option<ProviderLimitSnapshot>,
    /// A forced baseline must not clobber a newer response received during the GET.
    usage_revision: u64,
    /// Ignore observations pinned before a saved reset without revoking the login.
    reset_epoch: u64,
    revoked: bool,
    /// The saved session is there but could not be read (`Storage::load`). The account
    /// asks for a new sign-in rather than showing as signed out, which would
    /// drop ChatGPT from a default provider list without saying why.
    unreadable: bool,
    pending: Option<Pending>,
    error: Option<String>,
    /// Whether a `requires_reauth` session loaded from disk gets one automatic
    /// refresh attempt before asking the user to sign in again.
    recovery_pending: bool,
    /// Whether a recovery refresh is currently in flight under `self.refresh`,
    /// so concurrent callers await its outcome instead of failing early.
    recovering: bool,
}

impl Inner {
    /// Why the account needs a new sign-in, if it does.
    fn reauth(&self) -> Option<&'static str> {
        if self.revoked {
            None
        } else if self.unreadable {
            Some(UNREADABLE)
        } else {
            let credentials = self.credentials.as_ref()?;
            credentials.requires_reauth.then_some(REAUTH)
        }
    }
}

struct Pending {
    cancel: oneshot::Sender<()>,
    relay: Option<Relayed>,
    /// The sign-in went through and its session is being saved, which
    /// replaces the file: too late to cancel (`persist`).
    saving: bool,
}

/// A relayed sign-in waiting for its code. `state` names the attempt, so a
/// desktop task left over from an earlier attempt cannot finish or fail this
/// one.
struct Relayed {
    state: String,
    code: oneshot::Sender<String>,
}

/// Where a pending sign-in gets its authorization code: the callback
/// listener here, or `finish_relayed` from the desktop that hosted the
/// browser callback for this daemon.
enum CodeSource {
    Listener(TcpListener),
    Relay(oneshot::Receiver<String>),
}

struct Storage {
    path: PathBuf,
    mutation: Mutex<()>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Stored {
    access_token: String,
    refresh_token: String,
    account_id: String,
    expires_at: u64,
    #[serde(default)]
    requires_reauth: bool,
    email: Option<String>,
    plan: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Status {},
    SignIn {},
    Wait {
        /// Maximum wait for the pending browser sign-in, in seconds. Default 300; range 1–600.
        timeout_seconds: Option<u64>,
    },
    Cancel {},
    SignOut {},
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<u64>,
}

#[derive(Default, Deserialize)]
struct Claims {
    exp: Option<u64>,
    email: Option<String>,
    #[serde(default, rename = "https://api.openai.com/auth")]
    auth: AuthClaims,
}

#[derive(Default, Deserialize)]
struct AuthClaims {
    chatgpt_account_id: Option<String>,
    chatgpt_plan_type: Option<String>,
}

impl Session {
    pub fn open(root: &Path) -> Result<Self> {
        fs_err::create_dir_all(root).context("Create River Pilot data directory")?;
        let storage = Storage {
            path: root.join("chatgpt-session.json"),
            mutation: Mutex::new(()),
        };
        let (credentials, unreadable) = match storage.load() {
            Ok(credentials) => (credentials, false),
            Err(error) => {
                warn!(error = %format!("{error:#}"), "reading the saved ChatGPT session failed");
                (None, true)
            }
        };
        let recovery_pending = credentials.as_ref().is_some_and(|c| c.requires_reauth);
        Ok(Self {
            inner: Arc::new(Mutex::new(Inner {
                credentials,
                unreadable,
                recovery_pending,
                ..Inner::default()
            })),
            storage: Arc::new(storage),
            refresh: Arc::new(tokio::sync::Mutex::new(())),
            usage_fetch: Arc::default(),
            reset_choices: Arc::default(),
            #[cfg(test)]
            usage_fixture: None,
            notify: Arc::new(Mutex::new(None)),
            updates: tokio::sync::watch::channel(()).0,
            client: rustls_provider::http_client()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .build()
                .context("Create ChatGPT OAuth client")?,
            issuer: "https://auth.openai.com".into(),
            port: 1455,
            // Kept under the no-artificial-limits rule (confirmed by the
            // maintainer, 2026-11-24): a browser sign-in left unfinished
            // expires after 10 minutes, so a stale one cannot complete later.
            login_timeout: Duration::from_secs(600),
            refresh_wait: Duration::from_secs(60),
            refresh_retry_delay: Duration::from_millis(500),
        })
    }

    pub async fn execute(
        self: &Arc<Self>,
        platform: &dyn Platform,
        operation: Operation,
    ) -> Result<Status> {
        match operation {
            Operation::Status {} => {}
            Operation::SignIn {} => self.sign_in(platform).await?,
            Operation::Wait { timeout_seconds } => {
                let seconds = timeout_seconds.unwrap_or(300);
                // Kept under the no-artificial-limits rule (confirmed by the
                // maintainer, 2026-11-24): a ChatGPT sign-in lasts at most 10
                // minutes, so a longer wait would outlast it.
                ensure!(
                    (1..=600).contains(&seconds),
                    "ChatGPT sign-in wait must be 1–600 seconds"
                );
                return self.wait(Duration::from_secs(seconds)).await;
            }
            Operation::Cancel {} => self.cancel(),
            Operation::SignOut {} => self.sign_out().await?,
        }
        Ok(self.status())
    }

    pub async fn sign_in(self: &Arc<Self>, platform: &dyn Platform) -> Result<()> {
        ensure!(
            !crate::agent::hands_off(),
            "Browser sign-in is unavailable in background mode."
        );
        let url = self.begin().await?;
        if platform.open_url(&url).is_err() {
            self.cancel();
            bail!(
                "Could not open the browser for ChatGPT sign-in. Check your default browser and try again."
            );
        }
        Ok(())
    }

    async fn wait(&self, duration: Duration) -> Result<Status> {
        let mut updates = self.updates.subscribe();
        let completed = async {
            loop {
                let status = self.status();
                if !status.pending {
                    return Ok(status);
                }
                updates
                    .changed()
                    .await
                    .context("Waiting for ChatGPT sign-in status")?;
            }
        };
        match tokio::time::timeout(duration, completed).await {
            Ok(result) => result,
            Err(_) => Ok(self.status()),
        }
    }

    pub fn set_notify(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        *self.notify.lock() = Some(notify);
    }

    pub fn status(&self) -> Status {
        let inner = self.inner.lock();
        let reauth = inner.reauth();
        Status {
            signed_in: inner.credentials.is_some() || inner.unreadable || inner.revoked,
            ready: !inner.revoked
                && inner.pending.is_none()
                && inner
                    .credentials
                    .as_ref()
                    .is_some_and(|credentials| !credentials.requires_reauth),
            requires_reauth: reauth.is_some(),
            appeal_url: None,
            email: inner.credentials.as_ref().and_then(|c| c.email.clone()),
            plan: inner.credentials.as_ref().and_then(|c| c.plan.clone()),
            pending: inner.pending.is_some(),
            error: inner.error.clone().or(reauth.map(Into::into)),
            code_sign_in: false,
            awaiting_code: false,
            unavailable: None,
            can_retry: reauth.is_some() && !inner.unreadable,
            attempt_error: None,
            signed_in_by: None,
        }
    }

    /// Seed a missing reading without submitting a model request. This is the
    /// account endpoint used by Codex, never a configurable model base URL.
    pub(crate) async fn ensure_usage(self: &Arc<Self>, force: bool) {
        #[cfg(not(test))]
        let url = "https://chatgpt.com/backend-api/wham/usage";
        #[cfg(test)]
        let Some(url) = self.usage_fixture.as_deref() else {
            return;
        };
        if !self.status().ready || (!force && Self::has_complete_usage(&self.inner.lock())) {
            return;
        }
        let requested = tokio::time::Instant::now();
        let mut last = self.usage_fetch.lock().await;
        let Some((generation, account)) = self.preview_session() else {
            return;
        };
        let revision = {
            let inner = self.inner.lock();
            if !force && Self::has_complete_usage(&inner) {
                return;
            }
            inner.usage_revision
        };
        if !self.status().ready
            || last.is_some_and(|(id, at)| {
                id == generation
                    && (at > requested || (!force && at.elapsed() < Duration::from_secs(60)))
            })
        {
            return;
        }
        let auth = Arc::clone(self).pinned_auth(generation, account.clone());
        let read = async {
            let credentials = auth.credentials(None).await.ok()?;
            let response = self
                .client
                .get(url)
                .bearer_auth(credentials.access_token)
                .header("ChatGPT-Account-Id", &account)
                .send()
                .await
                .ok()?;
            if !response.status().is_success() {
                return None;
            }
            ProviderLimitSnapshot::from_chatgpt_usage(response.json().await.ok()?, generation)
        };
        let result = tokio::time::timeout(Duration::from_secs(5), read).await;
        *last = Some((generation, tokio::time::Instant::now()));
        let Ok(Some(snapshot)) = result else {
            return;
        };
        // A model response that arrived during the GET is newer than this baseline.
        let mut inner = self.inner.lock();
        if inner.generation == generation
            && !inner.revoked
            && inner.pending.is_none()
            && inner
                .credentials
                .as_ref()
                .is_some_and(|c| c.account_id == account && !c.requires_reauth)
            && inner.usage_revision == revision
        {
            inner.usage_revision += 1;
            inner.usage = Some(snapshot);
        }
    }

    /// A change invalidates phone readings, unlike a routine token refresh.
    pub(crate) fn usage_epoch(&self) -> (u64, u64) {
        let inner = self.inner.lock();
        (inner.generation, inner.reset_epoch)
    }

    pub(crate) fn usage_revision(&self) -> u64 {
        self.inner.lock().usage_revision
    }

    /// A forced phone refresh may share an in-flight GET or receive a newer
    /// live observation, but must not return the desktop cache on failure.
    pub(crate) fn usage_since(&self, revision: u64) -> Option<ProviderLimitSnapshot> {
        let inner = self.inner.lock();
        if inner.usage_revision == revision {
            return None;
        }
        Self::current_usage(&inner)
    }

    /// An elapsed reset is not evidence of a refill.
    pub(crate) fn usage(&self) -> Option<ProviderLimitSnapshot> {
        Self::current_usage(&self.inner.lock())
    }

    // A surviving balance or second window must not hide an elapsed window
    // when the desktop was asleep or not watching at the reset time.
    fn has_complete_usage(inner: &Inner) -> bool {
        Self::current_usage(inner).as_ref() == inner.usage.as_ref() && inner.usage.is_some()
    }

    fn current_usage(inner: &Inner) -> Option<ProviderLimitSnapshot> {
        let mut usage = inner.usage.clone()?;
        if inner.generation != usage.sign_in
            || inner.revoked
            || inner.pending.is_some()
            || inner.credentials.as_ref()?.requires_reauth
        {
            return None;
        }
        let now = chrono::Utc::now();
        let checked = chrono::DateTime::parse_from_rfc3339(usage.checked_at.as_deref()?).ok()?;
        if now.signed_duration_since(checked) >= chrono::Duration::minutes(15) {
            return None;
        }
        usage.windows.retain(|w| {
            w.resets_at.as_deref().is_none_or(|at| {
                chrono::DateTime::parse_from_rfc3339(at).is_ok_and(|reset| reset > now)
            })
        });
        (!usage.windows.is_empty() || usage.credits.is_some()).then_some(usage)
    }

    /// Session generation and account ID for an active, non-revoked ChatGPT login.
    pub(crate) fn preview_session(&self) -> Option<(u64, String)> {
        let inner = self.inner.lock();
        if inner.revoked {
            return None;
        }
        let credentials = inner.credentials.as_ref()?;
        if credentials.requires_reauth {
            return None;
        }
        Some((inner.generation, credentials.account_id.clone()))
    }

    #[cfg(all(test, river_pilot_chatgpt_sign_in))]
    pub(crate) async fn hold_refresh_for_test(&self) -> tokio::sync::OwnedMutexGuard<()> {
        Arc::clone(&self.refresh).lock_owned().await
    }

    pub(crate) fn pinned_auth(
        self: Arc<Self>,
        generation: u64,
        account_id: String,
    ) -> Arc<dyn SessionAuth> {
        let reset_epoch = self.inner.lock().reset_epoch;
        Arc::new(PinnedAuth {
            reset_epoch,
            session: self,
            generation,
            account_id,
        })
    }

    #[cfg(all(test, river_pilot_chatgpt_sign_in))]
    pub(crate) fn replace_test_account(&self, account_id: &str, access_token: &str) {
        {
            let mut inner = self.inner.lock();
            inner.generation += 1;
            inner.revoked = false;
            inner.unreadable = false;
            inner.error = None;
            inner.recovery_pending = false;
            inner.credentials = Some(Stored {
                access_token: access_token.into(),
                refresh_token: "fixture-refresh".into(),
                account_id: account_id.into(),
                expires_at: 4_000_000_000,
                requires_reauth: false,
                email: None,
                plan: None,
            });
        }
        self.changed();
    }

    pub async fn begin(self: &Arc<Self>) -> Result<String> {
        self.start(false).await
    }

    /// Starts a sign-in whose browser callback lands on another machine:
    /// the attached desktop. It receives the callback with a `Relay` and
    /// passes only the one-time code back through `finish_relayed`. The PKCE
    /// verifier and every token stay here.
    pub async fn begin_relayed(self: &Arc<Self>) -> Result<String> {
        self.start(true).await
    }

    /// Hands the authorization code from the relayed callback for the
    /// attempt `state` to the pending sign-in, which exchanges and saves it.
    pub fn finish_relayed(&self, state: &str, code: String) -> Result<()> {
        let relay = {
            let mut inner = self.inner.lock();
            let pending = inner
                .pending
                .as_mut()
                .filter(|pending| pending.relay.as_ref().is_some_and(|relay| relay.state == state))
                .context("This ChatGPT sign-in is no longer waiting for a code here. Start signing in again.")?;
            pending.relay.take().expect("filtered on a pending relay")
        };
        relay.code.send(code).map_err(|_| {
            anyhow!("The ChatGPT sign-in ended before the code arrived. Start signing in again.")
        })
    }

    /// Ends the relayed attempt `state` with the desktop's failure, which
    /// the account status then reports. Another attempt is left alone.
    pub fn fail_relayed(&self, state: &str, error: &str) {
        let pending = {
            let mut inner = self.inner.lock();
            let current = inner
                .pending
                .as_ref()
                .and_then(|pending| pending.relay.as_ref())
                .is_some_and(|relay| relay.state == state);
            if !current {
                return;
            }
            inner.generation += 1;
            inner.error = Some(error.to_owned());
            inner.pending.take()
        };
        if let Some(pending) = pending {
            let _ = pending.cancel.send(());
        }
        self.changed();
    }

    async fn start(self: &Arc<Self>, relayed: bool) -> Result<String> {
        let state = crate::loopback::random_secret();
        let (generation, source, cancelled, port) = {
            let mut inner = self.inner.lock();
            ensure!(
                inner.pending.is_none(),
                "ChatGPT sign-in is already in progress"
            );
            ensure!(
                inner
                    .credentials
                    .as_ref()
                    .is_none_or(|credentials| credentials.requires_reauth)
                    && !inner.revoked,
                "Finish signing out of ChatGPT before signing in again"
            );
            let (source, relay, port) = if relayed {
                let (relay, code) = oneshot::channel();
                let relay = Relayed {
                    state: state.clone(),
                    code: relay,
                };
                (CodeSource::Relay(code), Some(relay), self.port)
            } else {
                let listener = crate::loopback::listener(self.port, WHAT)?;
                let port = listener.local_addr()?.port();
                (CodeSource::Listener(listener), None, port)
            };
            let (cancel, cancelled) = oneshot::channel();
            inner.generation += 1;
            inner.pending = Some(Pending {
                cancel,
                relay,
                saving: false,
            });
            inner.error = None;
            (inner.generation, source, cancelled, port)
        };
        let redirect = crate::loopback::redirect(port);
        let verifier = crate::loopback::random_secret();
        let challenge = crate::loopback::challenge(&verifier);
        let mut url = Url::parse(&format!("{}/oauth/authorize", self.issuer))?;
        url.query_pairs_mut().extend_pairs([
            ("client_id", CLIENT_ID),
            ("response_type", "code"),
            ("redirect_uri", redirect.as_str()),
            ("scope", "openid profile email offline_access"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", state.as_str()),
            ("id_token_add_organizations", "true"),
            ("codex_cli_simplified_flow", "true"),
            ("originator", "river-pilot"),
        ]);
        let session = Arc::clone(self);
        tokio::spawn(async move {
            let login = async {
                let code = match source {
                    CodeSource::Listener(listener) => {
                        crate::loopback::receive_code(listener, &state, WHAT).await?
                    }
                    CodeSource::Relay(code) => code.await.map_err(|_| {
                        anyhow!(
                            "The ChatGPT sign-in relay closed before a code arrived. Try again."
                        )
                    })?,
                };
                let tokens = session
                    .token_request(&[
                        ("grant_type", "authorization_code"),
                        ("client_id", CLIENT_ID),
                        ("code", &code),
                        ("code_verifier", &verifier),
                        ("redirect_uri", &redirect),
                    ])
                    .await?;
                tokens.into_stored(None)
            };
            let result = tokio::select! {
                _ = cancelled => return,
                result = tokio::time::timeout(session.login_timeout, login) => {
                    result.unwrap_or_else(|_| Err(anyhow!("ChatGPT sign-in timed out. Try again.")))
                }
            };
            let result = match result {
                Ok(stored) => session.persist(generation, Some(stored)).await,
                Err(error) => Err(error),
            };
            {
                let mut inner = session.inner.lock();
                if inner.generation != generation {
                    return;
                }
                inner.pending = None;
                if let Err(error) = result {
                    inner.error = Some(error.to_string());
                }
            }
            session.changed();
            if session.status().error.is_none() {
                session.ensure_usage(false).await;
            }
        });
        self.changed();
        Ok(url.into())
    }

    /// Ends a sign-in, unless it went through and is being saved.
    pub fn cancel(&self) {
        let pending = {
            let mut inner = self.inner.lock();
            let pending = inner.pending.take_if(|pending| !pending.saving);
            if pending.is_some() {
                inner.generation += 1;
                inner.error = None;
            }
            pending
        };
        if let Some(pending) = pending {
            let _ = pending.cancel.send(());
            self.changed();
        }
    }

    pub async fn sign_out(&self) -> Result<()> {
        let generation = {
            let mut inner = self.inner.lock();
            inner.generation += 1;
            inner.pending = None;
            inner.revoked = true;
            inner.error = None;
            inner.generation
        };
        self.changed();
        let result = self.persist(generation, None).await;
        if result.is_err() {
            let mut inner = self.inner.lock();
            if inner.generation == generation {
                inner.error = Some(
                    "Could not remove the saved ChatGPT session. Try signing out again.".into(),
                );
            }
        }
        self.changed();
        result
    }

    fn changed(&self) {
        self.updates.send_replace(());
        let notify = self.notify.lock().clone();
        if let Some(notify) = notify {
            notify();
        }
    }

    async fn token_request(&self, form: &[(&str, &str)]) -> Result<TokenResponse> {
        let response = self
            .client
            .post(format!("{}/oauth/token", self.issuer))
            .form(form)
            .send()
            .await
            .map_err(|_| anyhow!("ChatGPT token exchange failed. Sign in again."))?;
        ensure!(
            response.status().is_success(),
            "ChatGPT token exchange was rejected (HTTP {}). Sign in again.",
            response.status().as_u16()
        );
        response
            .json()
            .await
            .map_err(|_| anyhow!("ChatGPT returned an invalid token response. Sign in again."))
    }

    async fn refresh_token_request(
        &self,
        refresh_token: &str,
    ) -> std::result::Result<TokenResponse, RefreshError> {
        let response = self
            .client
            .post(format!("{}/oauth/token", self.issuer))
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT_ID),
                ("refresh_token", refresh_token),
            ])
            .send()
            .await
            .map_err(|_| {
                RefreshError::Transient(CredentialError::Unreachable {
                    message: "Could not reach ChatGPT to refresh your session. Check your connection and try again."
                        .into(),
                    url: self.issuer.clone(),
                })
            })?;
        let status = response.status();
        if status.is_success() {
            return response.json().await.map_err(|_| {
                RefreshError::Transient(CredentialError::Unavailable {
                    message: "ChatGPT returned an invalid token response. Try again.".into(),
                })
            });
        }
        // Read only the error code, never free-text descriptions that may echo tokens.
        let code = response
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|body| {
                body["error"]
                    .as_str()
                    .or_else(|| body["error"]["code"].as_str())
                    .map(str::to_owned)
            });
        if matches!(status.as_u16(), 400 | 401)
            && matches!(
                code.as_deref(),
                Some(
                    "invalid_grant"
                        | "invalid_client"
                        | "unauthorized_client"
                        | "refresh_token_expired"
                        | "refresh_token_reused"
                        | "refresh_token_invalidated"
                )
            )
        {
            return Err(RefreshError::Refused {
                status: status.as_u16(),
                code,
            });
        }
        Err(RefreshError::Transient(CredentialError::Unavailable {
            message: format!(
                "ChatGPT could not refresh your session right now (HTTP {}). Try again later.",
                status.as_u16()
            ),
        }))
    }

    /// A refresh another request began has not ended in `refresh_wait`: the
    /// sign-in server is not answering it.
    fn refresh_stalled(&self) -> CredentialError {
        CredentialError::Unreachable {
            message: "Timed out waiting for the ChatGPT session refresh".into(),
            url: self.issuer.clone(),
        }
    }

    async fn refresh_with_retry(
        &self,
        refresh_token: &str,
    ) -> std::result::Result<TokenResponse, RefreshError> {
        let mut result = self.refresh_token_request(refresh_token).await;
        if matches!(result, Err(RefreshError::Transient(_))) {
            tokio::time::sleep(self.refresh_retry_delay).await;
            result = self.refresh_token_request(refresh_token).await;
        }
        result
    }

    async fn persist(&self, generation: u64, credentials: Option<Stored>) -> Result<()> {
        let storage = Arc::clone(&self.storage);
        let state = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || {
            let mutation = storage.mutation.lock();
            {
                let mut inner = state.lock();
                if inner.generation != generation {
                    ensure!(credentials.is_none(), "ChatGPT session changed");
                    let clear = inner.credentials.is_none() || inner.revoked;
                    drop(inner);
                    if clear {
                        storage.write(None)?;
                    }
                    return Ok(());
                }
                if let Some(pending) = &mut inner.pending {
                    pending.saving = true;
                }
            }
            storage.write(credentials.as_ref())?;
            let mut inner = state.lock();
            if inner.generation != generation {
                let retained = if inner.revoked {
                    None
                } else {
                    inner.credentials.clone()
                };
                drop(inner);
                storage.write(retained.as_ref())?;
                ensure!(credentials.is_none(), "ChatGPT session changed");
                return Ok(());
            }
            if credentials.is_some() {
                inner.pending = None;
            }
            if credentials.as_ref().is_none_or(|c| !c.requires_reauth) {
                inner.recovery_pending = false;
            }
            if inner.credentials.as_ref().map(|c| &c.account_id)
                != credentials.as_ref().map(|c| &c.account_id)
                || credentials.as_ref().is_some_and(|c| c.requires_reauth)
            {
                inner.usage = None;
            }
            inner.credentials = credentials;
            inner.unreadable = false;
            inner.revoked = false;
            inner.error = None;
            drop(inner);
            drop(mutation);
            Ok(())
        })
        .await
        .context("Save ChatGPT session task failed")?
    }

    /// Attempts one refresh for a session marked `requires_reauth`: once
    /// automatically per daemon start when loaded from disk (`explicit = false`)
    /// so sessions poisoned by earlier transient-failure bugs recover, or
    /// whenever the user presses Try again (`explicit = true`). Concurrent
    /// callers await an in-flight recovery instead of failing early. Clears
    /// `requires_reauth` on success; keeps it on definitive refusal.
    pub async fn try_recover(&self, explicit: bool) -> Result<bool> {
        {
            let inner = self.inner.lock();
            if inner.revoked
                || inner.pending.is_some()
                || !inner
                    .credentials
                    .as_ref()
                    .is_some_and(|c| c.requires_reauth)
                || (!explicit && !inner.recovery_pending && !inner.recovering)
            {
                return Ok(false);
            }
        }
        let refresh =
            tokio::time::timeout(self.refresh_wait, Arc::clone(&self.refresh).lock_owned())
                .await
                .context("Timed out waiting for the ChatGPT session refresh")?;
        let session = self.clone();
        tokio::spawn(async move {
            let result = session.recover_locked(explicit).await;
            drop(refresh);
            result
        })
        .await
        .context("ChatGPT refresh recovery task failed")?
    }

    fn set_error_if_changed(&self, generation: u64, message: &str) -> bool {
        let mut inner = self.inner.lock();
        if inner.generation != generation || inner.error.as_deref() == Some(message) {
            return false;
        }
        inner.error = Some(message.into());
        true
    }

    async fn recover_locked(&self, explicit: bool) -> Result<bool> {
        struct RecoveringGuard<'a>(&'a Mutex<Inner>);
        impl Drop for RecoveringGuard<'_> {
            fn drop(&mut self) {
                self.0.lock().recovering = false;
            }
        }

        let (generation, current) = {
            let mut inner = self.inner.lock();
            if inner.revoked || inner.pending.is_some() {
                return Ok(false);
            }
            let Some(current) = inner.credentials.clone() else {
                return Ok(false);
            };
            if !current.requires_reauth {
                return Ok(true);
            }
            if !explicit && !inner.recovery_pending {
                return Ok(false);
            }
            inner.recovery_pending = false;
            inner.recovering = true;
            (inner.generation, current)
        };
        let _guard = RecoveringGuard(&self.inner);

        let tokens = match self.refresh_with_retry(&current.refresh_token).await {
            Ok(tokens) => tokens,
            Err(RefreshError::Refused { status, code }) => {
                warn!(
                    status,
                    code = code.as_deref().unwrap_or(""),
                    "ChatGPT recovery refresh refused; keeping reauthentication requirement"
                );
                if self.set_error_if_changed(generation, REAUTH) {
                    self.changed();
                }
                return Ok(false);
            }
            Err(RefreshError::Transient(error)) => {
                let message = error.to_string();
                warn!(
                    reason = %message,
                    "ChatGPT recovery refresh failed transiently"
                );
                if explicit && self.set_error_if_changed(generation, &message) {
                    self.changed();
                }
                return Ok(false);
            }
        };
        let credentials = match tokens.into_stored(Some(&current)) {
            Ok(credentials) => credentials,
            Err(error) => {
                warn!(
                    reason = %error,
                    "ChatGPT recovery refresh returned unusable credentials; keeping reauthentication requirement"
                );
                if self.set_error_if_changed(generation, REAUTH) {
                    self.changed();
                }
                return Ok(false);
            }
        };
        if let Err(error) = self.persist(generation, Some(credentials)).await {
            if self.inner.lock().generation == generation {
                warn!(
                    error = %format!("{error:#}"),
                    "could not save recovered ChatGPT session; keeping reauthentication requirement"
                );
                if self.set_error_if_changed(
                    generation,
                    "Could not save the refreshed ChatGPT session. Sign in again.",
                ) {
                    self.changed();
                }
            }
            return Ok(false);
        }
        self.changed();
        Ok(true)
    }

    async fn current_credentials(&self, rejected: Option<&str>) -> Result<SessionCredentials> {
        let (generation, current) = {
            let inner = self.inner.lock();
            ensure!(
                !inner.revoked,
                "ChatGPT sign-out has not finished. Retry signing out in Settings."
            );
            let current = inner.credentials.clone().ok_or_else(|| {
                anyhow!(inner.error.clone().unwrap_or_else(|| {
                    inner
                        .reauth()
                        .unwrap_or("Sign in to ChatGPT in Settings to use this provider.")
                        .into()
                }))
            })?;
            ensure!(!current.requires_reauth, REAUTH);
            (inner.generation, current)
        };
        if current.expires_at > now().saturating_add(60)
            && rejected != Some(current.access_token.as_str())
        {
            return Ok(current.for_request());
        }
        let tokens = match self.refresh_with_retry(&current.refresh_token).await {
            Ok(tokens) => tokens,
            Err(RefreshError::Refused { status, code }) => {
                warn!(
                    status,
                    code = code.as_deref().unwrap_or(""),
                    "ChatGPT session refresh refused; requiring reauthentication"
                );
                self.require_reauth(generation, current, REAUTH).await?;
                bail!(REAUTH);
            }
            Err(RefreshError::Transient(error)) => {
                warn!(
                    reason = %error,
                    "ChatGPT session refresh failed transiently; keeping saved session"
                );
                return Err(error.into());
            }
        };
        let credentials = match tokens.into_stored(Some(&current)) {
            Ok(credentials) => credentials,
            Err(error) => {
                warn!(
                    reason = %error,
                    "ChatGPT refresh returned unusable credentials; requiring reauthentication"
                );
                self.require_reauth(generation, current, REAUTH).await?;
                bail!(REAUTH);
            }
        };
        let request = credentials.for_request();
        if let Err(error) = self.persist(generation, Some(credentials)).await {
            warn!(
                error = %format!("{error:#}"),
                "could not save refreshed ChatGPT session; requiring reauthentication"
            );
            self.require_reauth(
                generation,
                current,
                "Could not save the refreshed ChatGPT session. Sign in again.",
            )
            .await?;
            return Err(error);
        }
        self.changed();
        Ok(request)
    }

    async fn require_reauth(
        &self,
        generation: u64,
        mut current: Stored,
        message: &str,
    ) -> Result<()> {
        current.requires_reauth = true;
        let persisted = self.persist(generation, Some(current.clone())).await;
        {
            let mut inner = self.inner.lock();
            if inner.generation == generation {
                inner.credentials = Some(current);
                inner.error = Some(message.into());
                inner.recovery_pending = false;
            }
        }
        self.changed();
        persisted.context("Could not save the ChatGPT reauthentication requirement")
    }
}

/// Why a ChatGPT refresh request failed.
enum RefreshError {
    /// The server definitively refused the grant (`400`/`401` with a refusal
    /// error code): the session is over.
    Refused { status: u16, code: Option<String> },
    /// Transport error, timeout, `429`/`5xx`, or unreadable response: keep the
    /// saved session and try again later.
    Transient(CredentialError),
}

/// A ChatGPT session pinned to the sign-in it was taken from: its generation
/// and account. It hands out that account's credentials only while that
/// sign-in is still the session's, so a request that waits on a refresh
/// while the user signs into another account fails instead of sending the
/// conversation under the new one.
struct PinnedAuth {
    session: Arc<Session>,
    reset_epoch: u64,
    generation: u64,
    account_id: String,
}

impl SessionAuth for PinnedAuth {
    fn observe_response(&self, url: &Url, headers: &reqwest::header::HeaderMap) {
        if url.scheme() != "https"
            || url.host_str() != Some("chatgpt.com")
            || url.port().is_some()
            || url.path() != "/backend-api/codex/responses"
        {
            return;
        }
        let Some(snapshot) = ProviderLimitSnapshot::chatgpt(headers, self.generation) else {
            return;
        };
        let mut inner = self.session.inner.lock();
        if inner.generation == self.generation
            && inner.reset_epoch == self.reset_epoch
            && !inner.revoked
            && inner.pending.is_none()
            && inner
                .credentials
                .as_ref()
                .is_some_and(|c| c.account_id == self.account_id && !c.requires_reauth)
        {
            inner.usage_revision += 1;
            inner.usage = Some(snapshot);
        }
    }

    fn credentials<'a>(
        &'a self,
        rejected: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionCredentials>> + Send + 'a>> {
        let session = (*self.session).clone();
        let expected_generation = self.generation;
        let expected_account = self.account_id.clone();
        let rejected = rejected.map(str::to_owned);
        Box::pin(async move {
            let refresh = tokio::time::timeout(
                session.refresh_wait,
                Arc::clone(&session.refresh).lock_owned(),
            )
            .await
            .map_err(|_| session.refresh_stalled())?;
            tokio::spawn(async move {
                let result = async {
                    ensure!(
                        session.preview_session().as_ref()
                            == Some(&(expected_generation, expected_account.clone())),
                        "ChatGPT session changed"
                    );
                    let credentials = session.current_credentials(rejected.as_deref()).await?;
                    let account = credentials
                        .headers
                        .iter()
                        .find(|(name, _)| name == "chatgpt-account-id")
                        .map(|(_, value)| value.as_str());
                    ensure!(
                        account == Some(expected_account.as_str())
                            && session.preview_session().as_ref()
                                == Some(&(expected_generation, expected_account)),
                        "ChatGPT session changed"
                    );
                    Ok(credentials)
                }
                .await;
                drop(refresh);
                result
            })
            .await
            .context("ChatGPT refresh task failed")?
        })
    }

    fn rejected(&self, status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> bool {
        self.session.rejected(status, headers)
    }

    fn conversation_headers(&self, key: &str) -> Vec<(String, String)> {
        self.session.conversation_headers(key)
    }
}

impl SessionAuth for Session {
    fn credentials<'a>(
        &'a self,
        rejected: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionCredentials>> + Send + 'a>> {
        let session = self.clone();
        let rejected = rejected.map(str::to_owned);
        Box::pin(async move {
            let refresh = tokio::time::timeout(
                session.refresh_wait,
                Arc::clone(&session.refresh).lock_owned(),
            )
            .await
            .map_err(|_| session.refresh_stalled())?;
            tokio::spawn(async move {
                let result = session.current_credentials(rejected.as_deref()).await;
                drop(refresh);
                result
            })
            .await
            .context("ChatGPT refresh task failed")?
        })
    }

    /// The ChatGPT backend routes a conversation to the replica holding its
    /// prompt cache by these headers, not by the body's `prompt_cache_key`.
    /// Current Codex sends the hyphenated names (`build_session_headers` in
    /// codex-rs); proxies such as Envoy reject underscored header names.
    fn conversation_headers(&self, key: &str) -> Vec<(String, String)> {
        vec![
            ("session-id".to_owned(), key.to_owned()),
            ("thread-id".to_owned(), key.to_owned()),
        ]
    }
}

impl crate::providers::Account for Session {
    fn observation_epoch(&self) -> u64 {
        self.inner.lock().reset_epoch
    }

    fn ready(&self) -> bool {
        self.status().ready
    }

    fn signed_in(&self) -> bool {
        self.status().signed_in
    }

    fn readiness(&self) -> crate::providers::Readiness {
        let status = self.status();
        if status.ready {
            crate::providers::Readiness::Ready
        } else if status.pending {
            crate::providers::Readiness::Pending
        } else if status.requires_reauth {
            crate::providers::Readiness::RequiresReauth
        } else if status.signed_in {
            crate::providers::Readiness::SigningOut
        } else {
            crate::providers::Readiness::SignedOut
        }
    }

    fn try_recover(
        &self,
        explicit: bool,
    ) -> river_pilot_harness::tools::BoxFuture<'_, Result<bool>> {
        Box::pin(async move { Session::try_recover(self, explicit).await })
    }

    fn label(&self) -> String {
        "ChatGPT".to_owned()
    }

    fn excludes_fixed_model(&self, model: &str) -> bool {
        // Codex rejects GPT-5.5 on ChatGPT sign-in, not on API keys.
        // Free and Go use Luna rather than the paid recommendation.
        model == "gpt-5.5"
            || (model == "gpt-6.2-sol"
                && self
                    .inner
                    .lock()
                    .credentials
                    .as_ref()
                    .and_then(|c| c.plan.as_deref())
                    .is_some_and(|plan| {
                        plan.eq_ignore_ascii_case("free") || plan.eq_ignore_ascii_case("go")
                    }))
    }

    fn pins(&self) -> bool {
        true
    }

    // Pinned to the sign-in's generation and account (`PinnedAuth`): a
    // refresh keeps both; a sign-out, or a sign-in to another account,
    // moves the generation, and the pinned credential then fails.
    fn pinned(self: Arc<Self>) -> Option<(Arc<dyn SessionAuth>, String)> {
        let (generation, account_id) = self.preview_session()?;
        let identity = format!("{generation}:{account_id}");
        Some((self.pinned_auth(generation, account_id), identity))
    }

    fn identity(&self) -> Option<String> {
        let (generation, account_id) = self.preview_session()?;
        Some(format!("{generation}:{account_id}"))
    }
}

impl Session {
    pub(crate) fn source_revision(&self) -> crate::providers::SourceRevision {
        let inner = self.inner.lock();
        let signed_in = !inner.revoked && (inner.credentials.is_some() || inner.unreadable);
        let requires_reauth = inner.reauth().is_some();
        let account_id = if inner.revoked {
            None
        } else {
            inner
                .credentials
                .as_ref()
                .map(|credentials| credentials.account_id.clone())
        };
        crate::providers::SourceRevision {
            generation: inner.generation,
            signed_in,
            requires_reauth,
            blocked: false,
            account_id,
        }
    }
}

impl Stored {
    fn for_request(&self) -> SessionCredentials {
        SessionCredentials {
            access_token: self.access_token.clone(),
            headers: vec![("chatgpt-account-id".to_owned(), self.account_id.clone())],
        }
    }
}

impl TokenResponse {
    fn into_stored(self, previous: Option<&Stored>) -> Result<Stored> {
        ensure!(
            !self.access_token.is_empty(),
            "ChatGPT returned an empty access token"
        );
        let access = claims(&self.access_token)?;
        let identity = self
            .id_token
            .as_deref()
            .map(claims)
            .transpose()?
            .unwrap_or_default();
        let account_id = identity
            .auth
            .chatgpt_account_id
            .or(access.auth.chatgpt_account_id)
            .or_else(|| previous.map(|c| c.account_id.clone()))
            .filter(|id| !id.is_empty())
            .context("ChatGPT token is missing an account ID")?;
        if let Some(previous) = previous {
            ensure!(
                account_id == previous.account_id,
                "ChatGPT refresh changed the account. Sign in again."
            );
        }
        let refresh_token = self
            .refresh_token
            .or_else(|| previous.map(|c| c.refresh_token.clone()))
            .filter(|token| !token.is_empty())
            .context("ChatGPT did not return a refresh token")?;
        let expires_at = self
            .expires_in
            .map(|seconds| now().saturating_add(seconds))
            .or(access.exp)
            .context("ChatGPT token is missing its expiration")?;
        ensure!(expires_at > now(), "ChatGPT returned an expired token");
        Ok(Stored {
            access_token: self.access_token,
            refresh_token,
            account_id,
            expires_at,
            requires_reauth: false,
            email: identity
                .email
                .or(access.email)
                .or_else(|| previous.and_then(|c| c.email.clone())),
            plan: identity
                .auth
                .chatgpt_plan_type
                .or(access.auth.chatgpt_plan_type)
                .or_else(|| previous.and_then(|c| c.plan.clone())),
        })
    }
}

impl Storage {
    /// The saved session, or `None` when there is none. Errors never quote
    /// the file.
    fn load(&self) -> Result<Option<Stored>> {
        let Some(bytes) = crate::saved_session::read(&self.path, LABEL)? else {
            return Ok(None);
        };
        let stored: Stored = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow!("River Pilot ChatGPT session file is invalid"))?;
        ensure!(
            !stored.access_token.is_empty()
                && !stored.refresh_token.is_empty()
                && !stored.account_id.is_empty(),
            "River Pilot ChatGPT session file is incomplete"
        );
        Ok(Some(stored))
    }

    fn write(&self, credentials: Option<&Stored>) -> Result<()> {
        let Some(credentials) = credentials else {
            return crate::private_file::remove(&self.path, LABEL);
        };
        let bytes =
            serde_json::to_vec(credentials).context("Encode River Pilot ChatGPT session")?;
        crate::private_file::write(&self.path, &bytes, LABEL)
    }
}

/// The desktop's side of relayed sign-ins: at most one loopback callback
/// listener, released before the next attempt binds its own.
#[derive(Default)]
pub struct Relay {
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Relay {
    /// Ends any earlier attempt, binds the callback listener `authorize_url`
    /// redirects to, so a busy port fails here before a browser opens, then
    /// waits up to `deadline` for the callback. `deliver` gets the attempt's
    /// state and the authorization code or the failure.
    pub async fn start<F, Fut>(
        &self,
        authorize_url: &str,
        deadline: Duration,
        deliver: F,
    ) -> Result<()>
    where
        F: FnOnce(String, Result<String>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let mut task = self.task.lock().await;
        if let Some(previous) = task.take() {
            previous.abort();
            let _ = previous.await;
        }
        let url = Url::parse(authorize_url).context("The ChatGPT sign-in URL is invalid")?;
        let parameter = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
                .with_context(|| format!("The ChatGPT sign-in URL has no {name}"))
        };
        let state = parameter("state")?;
        let redirect = Url::parse(&parameter("redirect_uri")?)
            .context("The ChatGPT sign-in redirect is invalid")?;
        ensure!(
            redirect.scheme() == "http"
                && redirect.host_str() == Some("127.0.0.1")
                && redirect.path() == crate::loopback::CALLBACK,
            "The ChatGPT sign-in redirect must be the loopback callback"
        );
        let port = redirect
            .port()
            .context("The ChatGPT sign-in redirect has no port")?;
        let listener = crate::loopback::listener(port, WHAT)?;
        *task = Some(tokio::spawn(async move {
            let code = tokio::time::timeout(
                deadline,
                crate::loopback::receive_code(listener, &state, WHAT),
            )
            .await
            .unwrap_or_else(|_| Err(anyhow!("ChatGPT sign-in timed out. Try again.")));
            deliver(state, code).await;
        }));
        Ok(())
    }

    /// Ends the current attempt and releases its listener before returning.
    pub async fn cancel(&self) {
        if let Some(task) = self.task.lock().await.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

fn claims(token: &str) -> Result<Claims> {
    let payload = token
        .split('.')
        .nth(1)
        .context("ChatGPT returned an invalid token")?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| anyhow!("ChatGPT returned an invalid token"))?;
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("ChatGPT returned invalid token claims"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
#[path = "chatgpt_tests.rs"]
pub(crate) mod tests;
