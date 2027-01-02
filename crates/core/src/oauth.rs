//! The generic OAuth sign-in driver: an account at any authorization server
//! that publishes RFC 8414 metadata for its issuer, or whose endpoints the
//! sign-in names, signed in through the browser with the authorization code
//! flow, PKCE (S256) and a loopback redirect (RFC 8252), here or on the
//! desktop that hosts the browser for an attached host. A server with a page
//! that shows the code also signs in a host without a browser: the code is
//! copied back into River Pilot. Refresh tokens may rotate; sign-out revokes the
//! refresh token (RFC 7009). Each account's session lives in a private
//! (0600) file.
//!
//! A server whose metadata offers token exchange (RFC 8693) also signs in
//! the person's other computers, those this daemon links to: the current
//! access token is exchanged for a new session of the same account, the
//! other computer's own, which it keeps as its sign-in
//! (`crate::linked_sign_in`). Such a server is told each computer's name
//! with every request that makes or renews a session (`device_name`, which
//! servers ignore as RFC 6749 3.2 has them do), so the sessions it lists can
//! be told apart.
//!
//! A sign-in is configured as `[signIns.<account>]` (`SignInConfig`), and a
//! provider uses it with `credential = "session:<account>"`.
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use parking_lot::Mutex;
use reqwest::{Client, Url};
use river_pilot_harness::{CredentialError, SessionAuth, SessionCredentials};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::oneshot;
use tracing::warn;

use crate::{
    app::Core,
    loopback::Callback,
    providers::{Account, Accounts},
};

mod staged;
pub(crate) use staged::{begin_code, default_beside, keep_default, kept, move_off, sign_out};

/// `[signIns.<account>]`: an authorization server River Pilot signs in to.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SignInConfig {
    /// What Settings calls the account.
    #[serde(default)]
    pub name: String,
    /// The issuer identifier; its metadata is at the RFC 8414 well-known
    /// location for it, unless `endpoints` names them.
    pub issuer: String,
    /// River Pilot's public client id at that server.
    pub client_id: String,
    /// Scopes to ask for; none by default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// The server's endpoints, for a server that publishes no metadata;
    /// `issuer` then only names the sessions it issues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<Endpoints>,
    /// The loopback redirect the server takes, without its port, which is
    /// the listener's: `http://127.0.0.1/auth/callback` by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<String>,
    /// A page of the server's that shows the authorization code, as
    /// `<code>#<state>`, for the person to copy back into River Pilot: how a host
    /// without a browser signs in. Without one, the page the server's own
    /// metadata names is used (`Metadata::code_page`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_redirect: Option<String>,
    /// Further parameters the authorization request carries.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub authorize_parameters: BTreeMap<String, String>,
    /// The code exchange sends the request's `state` as well, for a server
    /// that requires it there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub state_in_token_request: bool,
}

/// An authorization server's endpoints, named in the sign-in.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Endpoints {
    pub authorization: String,
    pub token: String,
    /// RFC 7009 revocation; without one, sign-out only forgets the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation: Option<String>,
}

impl Endpoints {
    /// The metadata a server with these endpoints would publish.
    fn metadata(&self, issuer: &str) -> Metadata {
        Metadata {
            issuer: issuer.to_owned(),
            authorization_endpoint: self.authorization.clone(),
            token_endpoint: self.token.clone(),
            revocation_endpoint: self.revocation.clone(),
            response_types_supported: vec!["code".to_owned()],
            code_challenge_methods_supported: vec!["S256".to_owned()],
            authorization_response_iss_parameter_supported: false,
            grant_types_supported: Vec::new(),
            code_redirect_uri: serde_json::Value::Null,
        }
    }
}

/// The authorization request's own parameters, which `authorizeParameters`
/// may not set.
const AUTHORIZE_PARAMETERS: [&str; 7] = [
    "response_type",
    "client_id",
    "redirect_uri",
    "scope",
    "state",
    "code_challenge",
    "code_challenge_method",
];

/// The parameter that names this computer to a server that tells its
/// sessions apart by it.
const DEVICE: &str = "device_name";

/// The loopback redirect a sign-in takes when it names none.
const DEFAULT_REDIRECT: &str = "http://127.0.0.1/auth/callback";

/// Token exchange's grant type (RFC 8693 2.1).
pub const TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
/// RFC 8693's token type of an access token: what an exchange presents, and
/// what it asks for.
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";

/// The account name the ChatGPT sign-in has, which no configured sign-in
/// may take, in a build with that sign-in or without it.
pub const CHATGPT: &str = "chatgpt";

/// Each vendor sign-in a build may leave out (`RIVER_PILOT_PROVIDER_SIGNIN`),
/// or no longer offers: what it is called, whether this build has it, and
/// the domains it signs in at.
const VENDOR_SIGN_INS: &[(&str, bool, &[&str])] = &[
    (
        "ChatGPT",
        cfg!(river_pilot_chatgpt_sign_in),
        &["openai.com", "chatgpt.com"],
    ),
    (
        "Claude",
        false,
        &["claude.ai", "claude.com", "anthropic.com"],
    ),
];

/// The vendor sign-in `config` is, by where it signs in, when this build
/// leaves that sign-in out. Such a sign-in is not opened, so a config saved
/// by a build that had it, under any account name, offers nothing here.
pub fn left_out(config: &SignInConfig) -> Option<&'static str> {
    let endpoints = config.endpoints.as_ref();
    [
        Some(config.issuer.as_str()),
        endpoints.map(|endpoints| endpoints.authorization.as_str()),
        endpoints.map(|endpoints| endpoints.token.as_str()),
        endpoints.and_then(|endpoints| endpoints.revocation.as_deref()),
        config.code_redirect.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find_map(left_out_url)
}

/// The vendor sign-in `url` belongs to, by its host, when this build
/// leaves that sign-in out: what a desktop checks before it opens a page a
/// host of another build sent it.
pub fn left_out_url(url: &str) -> Option<&'static str> {
    let host = Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    VENDOR_SIGN_INS
        .iter()
        .find(|(_, built, domains)| {
            !built
                && domains.iter().any(|domain| {
                    host == *domain
                        || host
                            .strip_suffix(domain)
                            .is_some_and(|rest| rest.ends_with('.'))
                })
        })
        .map(|(name, ..)| *name)
}

/// What a provider or sign-in of `vendor`'s says in a build without it.
pub fn left_out_reason(vendor: &str) -> String {
    format!("This build of River Pilot has no {vendor} sign-in; remove this provider in Settings")
}

/// A sign-in's account as clients see it: this driver's, and the ChatGPT
/// sign-in's (`crate::chatgpt`) where the build has it.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub signed_in: bool,
    pub ready: bool,
    pub requires_reauth: bool,
    /// Where to appeal, when the account is blocked: signing in again does
    /// not help then, though `requires_reauth` is set too, for clients from
    /// before this field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub appeal_url: Option<String>,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub pending: bool,
    pub error: Option<String>,
    /// Why the newest sign-in with a code did not finish, beside the session
    /// the account has (`staged`): whoever waits for that sign-in must not
    /// take this session for it. With `appeal_url`, what went wrong with any
    /// sign-in since, as `error` then no longer says how to appeal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_error: Option<String>,
    /// The account also signs in with a code copied from the server's page.
    pub code_sign_in: bool,
    /// The sign-in in progress waits for that code.
    pub awaiting_code: bool,
    /// The linked host whose River Pilot signed this one in, by what it calls
    /// itself; absent for a session signed in here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_in_by: Option<String>,
    /// Why this build cannot sign in to the account at all
    /// (`left_out`); absent when it can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// Whether this daemon supports retrying a session refresh (`chatgpt_retry`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_retry: bool,
}

impl SignInConfig {
    pub fn validate(&self, account: &str) -> Result<()> {
        ensure!(
            crate::provider::valid_id(account),
            "signIns: {account:?} is not a valid account name; use lowercase letters, digits and `-`"
        );
        ensure!(
            account != CHATGPT,
            "signIns: {CHATGPT:?} is the ChatGPT sign-in's own name"
        );
        let issuer = Url::parse(&self.issuer)
            .with_context(|| format!("signIns.{account}.issuer is not a URL"))?;
        ensure!(
            secure(&issuer) && issuer.query().is_none() && issuer.fragment().is_none(),
            "signIns.{account}.issuer must be an https URL without a query or fragment"
        );
        ensure!(
            !self.client_id.trim().is_empty(),
            "signIns.{account}.clientId must not be empty"
        );
        if let Some(endpoints) = &self.endpoints {
            for (name, endpoint) in [
                ("authorization", Some(&endpoints.authorization)),
                ("token", Some(&endpoints.token)),
                ("revocation", endpoints.revocation.as_ref()),
            ] {
                let Some(endpoint) = endpoint else { continue };
                let url = Url::parse(endpoint)
                    .with_context(|| format!("signIns.{account}.endpoints.{name} is not a URL"))?;
                ensure!(
                    secure(&url) && url.fragment().is_none(),
                    "signIns.{account}.endpoints.{name} must be an https URL without a fragment"
                );
            }
        }
        if let Some(redirect) = &self.redirect {
            let url = Url::parse(redirect)
                .with_context(|| format!("signIns.{account}.redirect is not a URL"))?;
            ensure!(
                url.scheme() == "http"
                    && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
                    && url.port().is_none()
                    && url.path().len() > 1
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "signIns.{account}.redirect must be http://127.0.0.1 or http://localhost with a path, and no port, query or fragment"
            );
        }
        if let Some(redirect) = &self.code_redirect {
            let url = Url::parse(redirect)
                .with_context(|| format!("signIns.{account}.codeRedirect is not a URL"))?;
            ensure!(
                url.scheme() == "https" && url.fragment().is_none(),
                "signIns.{account}.codeRedirect must be an https URL without a fragment"
            );
        }
        for name in self.authorize_parameters.keys() {
            ensure!(
                !AUTHORIZE_PARAMETERS.contains(&name.as_str()),
                "signIns.{account}.authorizeParameters may not set {name}"
            );
        }
        Ok(())
    }

    /// The loopback redirect for a listener on `port`.
    fn loopback_redirect(&self, port: u16) -> Result<Url> {
        let mut url = Url::parse(self.redirect.as_deref().unwrap_or(DEFAULT_REDIRECT))
            .context("The sign-in redirect is not a URL")?;
        url.set_port(Some(port))
            .map_err(|()| anyhow!("The sign-in redirect takes no port"))?;
        Ok(url)
    }

    /// What this computer is called to the sign-in's server: the name
    /// `authorizeParameters` gives it, on every request so they agree, or
    /// its own for a server that `takes` one.
    fn device(&self, takes: bool) -> Option<String> {
        let named = self.authorize_parameters.get(DEVICE).cloned();
        named.or_else(|| takes.then(crate::remote_control::computer_name))
    }

    fn label<'a>(&'a self, account: &'a str) -> &'a str {
        if self.name.is_empty() {
            account
        } else {
            &self.name
        }
    }
}

/// HTTPS, or HTTP to this machine for a test server.
fn secure(url: &Url) -> bool {
    url.scheme() == "https"
        || (url.scheme() == "http"
            && url.host_str().is_some_and(|host| {
                host == "localhost"
                    || host
                        .trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|address| address.is_loopback())
            }))
}

/// Where RFC 8414 puts the metadata of `issuer`: the well-known path
/// inserted between its host and its own path.
pub fn metadata_url(issuer: &str) -> Result<Url> {
    let mut url = Url::parse(issuer).context("The issuer is not a URL")?;
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("/.well-known/oauth-authorization-server{path}"));
    Ok(url)
}

/// The parts of an authorization server's metadata the driver reads.
#[derive(Clone, Debug, Deserialize)]
pub struct Metadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default)]
    pub revocation_endpoint: Option<String>,
    #[serde(default)]
    pub response_types_supported: Vec<String>,
    #[serde(default)]
    pub code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    pub authorization_response_iss_parameter_supported: bool,
    #[serde(default)]
    pub grant_types_supported: Vec<String>,
    /// The server's own page that shows the code of a sign-in with one
    /// (`code_page`), a field of no standard. Read as any JSON, so a value
    /// that is not a page never breaks the other sign-ins.
    #[serde(default)]
    code_redirect_uri: serde_json::Value,
}

impl Metadata {
    /// The page that shows the code of a sign-in with `config`: the one it
    /// names, or else the server's own, taken only at the issuer's origin and
    /// under its path, so metadata cannot send a code anywhere else.
    fn code_page(&self, config: &SignInConfig) -> Option<Url> {
        if let Some(named) = &config.code_redirect {
            return Url::parse(named).ok();
        }
        let issuer = Url::parse(&self.issuer).ok()?;
        let page = Url::parse(self.code_redirect_uri.as_str()?).ok()?;
        let under = page
            .path()
            .strip_prefix(issuer.path().trim_end_matches('/'))
            .is_some_and(|rest| rest.starts_with('/'));
        (secure(&page)
            && page.origin() == issuer.origin()
            && under
            && page.username().is_empty()
            && page.password().is_none()
            && page.query().is_none()
            && page.fragment().is_none())
        .then_some(page)
    }

    /// Whether the server exchanges a session's access token for another
    /// computer's session (RFC 8693).
    pub fn exchanges(&self) -> bool {
        self.grant_types_supported
            .iter()
            .any(|grant| grant == TOKEN_EXCHANGE)
    }

    /// Checks the metadata belongs to `issuer` and supports what the driver
    /// needs: the code flow with S256 PKCE, at secure endpoints.
    fn check(&self, issuer: &str) -> Result<()> {
        ensure!(
            self.issuer == issuer,
            "The sign-in server's metadata names another issuer"
        );
        ensure!(
            self.response_types_supported
                .iter()
                .any(|kind| kind == "code"),
            "The sign-in server does not offer the authorization code flow"
        );
        ensure!(
            self.code_challenge_methods_supported
                .iter()
                .any(|method| method == "S256"),
            "The sign-in server does not offer PKCE with S256"
        );
        for endpoint in [&self.authorization_endpoint, &self.token_endpoint]
            .into_iter()
            .chain(self.revocation_endpoint.as_ref())
        {
            let url =
                Url::parse(endpoint).context("The sign-in server named an invalid endpoint")?;
            ensure!(
                secure(&url),
                "The sign-in server named an endpoint that is not HTTPS"
            );
        }
        Ok(())
    }

    /// Checks the issuer a redirect named (RFC 9207): required when the
    /// server says it sends one, and checked whenever one came.
    fn check_callback(&self, iss: Option<&str>) -> Result<()> {
        match iss {
            Some(iss) => ensure!(
                iss == self.issuer,
                "The sign-in answer came from another issuer. Try again."
            ),
            None => ensure!(
                !self.authorization_response_iss_parameter_supported,
                "The sign-in answer did not name its issuer. Try again."
            ),
        }
        Ok(())
    }

    /// Whether a pasted answer that names `iss` lost its end: the issuer
    /// this server says it sends, or part of it.
    fn cut(&self, iss: Option<&str>) -> bool {
        self.check_callback(iss).is_err() && iss.is_none_or(|iss| self.issuer.starts_with(iss))
    }
}

/// One sign-in attempt: what its authorization request asks, and what
/// redeeming the code it is answered with takes.
struct Attempt {
    config: SignInConfig,
    metadata: Metadata,
    redirect: String,
    state: String,
    verifier: String,
    /// The person carries the code here from the server's page.
    pasted: bool,
    /// This computer's name, for a server that tells its sessions apart by
    /// it. A server's own code page shows it, and the code works only with
    /// the same name again, so it is read once.
    device: Option<String>,
}

impl Attempt {
    fn new(
        config: SignInConfig,
        metadata: Metadata,
        redirect: Url,
        state: String,
        pasted: bool,
    ) -> Self {
        let device =
            config.device(metadata.exchanges() || (pasted && config.code_redirect.is_none()));
        Self {
            config,
            metadata,
            redirect: redirect.into(),
            state,
            verifier: crate::loopback::random_secret(),
            pasted,
            device,
        }
    }

    /// The page the person signs in on.
    fn url(&self) -> Result<String> {
        let mut url = Url::parse(&self.metadata.authorization_endpoint)?;
        {
            let mut query = url.query_pairs_mut();
            query.extend_pairs([
                ("response_type", "code"),
                ("client_id", self.config.client_id.as_str()),
                ("redirect_uri", self.redirect.as_str()),
                (
                    "code_challenge",
                    crate::loopback::challenge(&self.verifier).as_str(),
                ),
                ("code_challenge_method", "S256"),
                ("state", self.state.as_str()),
            ]);
            if !self.config.scopes.is_empty() {
                query.append_pair("scope", &self.config.scopes.join(" "));
            }
            query.extend_pairs(&self.config.authorize_parameters);
            if let Some(device) = &self.device
                && self.pasted
                && !self.config.authorize_parameters.contains_key(DEVICE)
            {
                query.append_pair(DEVICE, device);
            }
        }
        Ok(url.into())
    }
}

/// How long a sign-in may wait for its answer. Kept under the
/// no-artificial-limits rule (confirmed by the maintainer, 2026-11-24): one
/// left unfinished expires after 10 minutes, so a stale one cannot complete
/// later.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
/// How long to wait before asking again about an ended session
/// (`Session::asks_again`) that its server could not be asked about.
const ASK_AGAIN: Duration = Duration::from_secs(3600);
/// How long fetched metadata is used before it is fetched again.
const METADATA_TTL: Duration = Duration::from_secs(3600);
/// An access token this close to expiring is refreshed first.
const EXPIRY_MARGIN: u64 = 60;
/// Per-attempt timeout for refresh token requests: kept under 30 s so a
/// stalled attempt plus transient retries still finishes inside
/// `refresh_wait` (60 s) and server replay windows.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(15);
/// Backoff delays before retrying a transient refresh failure (2 retries,
/// 3 attempts total; worst case 3 * 15 s + 0.5 s + 1.5 s = 47 s < 60 s).
const REFRESH_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(500), Duration::from_millis(1500)];

/// Called with `(account, sign_in_epoch, ready)` whenever a sign-in changes.
type Notify = Arc<dyn Fn(&str, u64, bool) + Send + Sync>;

/// One configured sign-in's account.
#[derive(Clone)]
pub struct Session(Arc<Shared>);

/// What a sign-out ended here (`Session::end_here`), after the epoch and the
/// generation it left: the session, the sign-in in progress, and the
/// configuration both used.
type Ended = ((u64, u64), Option<Stored>, Option<Pending>, SignInConfig);

/// What talking to an account's sign-in server takes, for its session and
/// for a sign-in to an account not set up here yet (`staged`). It holds no
/// credentials and writes nothing.
struct Remote {
    account: String,
    /// The account's sign-in as configured now; `reconfigure` changes it in
    /// place, so every provider client holding the session follows. Locked
    /// only after `inner` when both are held, and changed only with `inner`
    /// held, so a snapshot of both under `inner` is consistent.
    config: Mutex<SignInConfig>,
    /// The metadata last fetched, with when and for which issuer.
    metadata: tokio::sync::Mutex<Option<(Instant, String, Metadata)>>,
    client: Client,
    #[cfg(test)]
    test_send_user_agent: std::sync::atomic::AtomicBool,
    /// Stands in for the preset's page (`appeal_page`) in a test's sign-in.
    #[cfg(test)]
    test_appeal_page: Mutex<Option<&'static str>>,
}

struct Shared {
    remote: Remote,
    path: PathBuf,
    inner: Mutex<Inner>,
    /// Held while the session file changes.
    saving: Mutex<()>,
    /// One refresh at a time, so the providers sharing the account share it.
    refresh: Arc<tokio::sync::Mutex<()>>,
    updates: tokio::sync::watch::Sender<()>,
    notify: Mutex<Option<Notify>>,
    refresh_wait: Duration,
    #[cfg(test)]
    test_refresh_timing: Mutex<Option<(Duration, Duration, [Duration; 2])>>,
    #[cfg(test)]
    gates: Mutex<std::collections::HashMap<&'static str, Arc<Gate>>>,
}

impl std::ops::Deref for Shared {
    type Target = Remote;

    fn deref(&self) -> &Remote {
        &self.remote
    }
}

/// A point a test holds a session's work at (`Session::gate`): `reached`
/// once the work gets there, which then waits for `release`.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Gate {
    pub reached: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

#[derive(Default)]
struct Inner {
    /// Bumped by every sign-in attempt, sign-out and change of server: a
    /// sign-in attempt that is no longer the current one saves nothing.
    generation: u64,
    credentials: Option<Stored>,
    /// The highest epoch given out (`Standing::version`), as the `epoch`
    /// file keeps it: a restart starts no lower.
    reported: u64,
    /// Sessions the server issued that nothing here keeps (a sign-in, a
    /// renewal or a hand-off that lost to a sign-out) and that the server
    /// could not be told to end yet: tried again at the next sign-in,
    /// sign-out, renewal or linked attempt, and shown until ended.
    unended: Vec<Unended>,
    /// The person signed out here, so no linked host signs the account in
    /// again on its own (`Standing::declined`); mirrors the `declined` file,
    /// and changes with it under `saving`.
    declined: bool,
    /// The account's sign-in epoch here: bumped by every sign-out, by every
    /// sign-in or hand-off kept, and by a change of server; saved with the
    /// session (`Stored::epoch`) and in the `declined` file. Every write of
    /// the credentials but a sign-out names the epoch it began under, and is
    /// refused if it changed (`save`), so a sign-out wins over whatever was
    /// in flight, in any order.
    epoch: u64,
    pending: Option<Pending>,
    /// Why the saved session, which is there, could not be read. The account
    /// asks for a new sign-in rather than showing as signed out.
    unreadable: Option<String>,
    error: Option<String>,
    /// When the ended session was last asked about (`asks_again`).
    asked_again: Option<Instant>,
    /// No longer configured: its providers cannot use it.
    retired: bool,
}

impl Inner {
    /// Whether this session is still active at `epoch` (and `generation`, when
    /// given): not retired, signed out, reconfigured, or superseded.
    fn is_current(&self, epoch: u64, generation: Option<u64>) -> bool {
        !self.retired
            && self.epoch == epoch
            && generation.is_none_or(|generation| self.generation == generation)
    }
}

struct Pending {
    cancel: oneshot::Sender<()>,
    relay: Option<Relayed>,
    /// The sign-in went through and its session is being saved over a file
    /// that could not be read, which nothing here could put back: too late
    /// to cancel (`save`).
    replacing: bool,
}

impl Pending {
    /// Whether it still waits for a code to be `pasted`.
    fn awaits_code(&self) -> bool {
        let relay = self.relay.as_ref();
        relay.is_some_and(|relay| relay.pasted.is_some())
    }

    /// Hands `pending`, the attempt `state` of the sign-in `what`, relayed
    /// or `pasted`, its answer. One that lost its end, or is another
    /// attempt's, is refused and sent nowhere, and the attempt waits on.
    fn deliver(
        pending: Option<&mut Self>,
        what: &str,
        state: &str,
        pasted: bool,
        callback: Callback,
    ) -> Result<()> {
        let gone = || {
            format!("This {what} is no longer waiting for an answer here. Start signing in again.")
        };
        let relay = pending
            .map(|pending| &mut pending.relay)
            .filter(|relay| {
                let relay = relay.as_ref();
                relay.is_some_and(|relay| relay.pasted.is_some() == pasted)
            })
            .with_context(gone)?;
        let relay = relay
            .take_if(|relay| {
                let server = relay.pasted.as_ref();
                let cut = server.is_some_and(|server| server.cut(callback.iss.as_deref()));
                relay.state == state && !cut
            })
            .with_context(|| {
                let own = relay.as_ref().map_or("", |relay| &relay.state);
                if pasted && own.starts_with(state) {
                    INCOMPLETE.to_owned()
                } else if pasted {
                    "That code is from another sign-in. Copy the code from the page this sign-in opened.".to_owned()
                } else {
                    gone()
                }
            })?;
        relay.callback.send(callback).map_err(|_| {
            anyhow!("The {what} ended before the answer arrived. Start signing in again.")
        })
    }
}

/// What a pasted code that lost its end gets. Nothing of it was sent, and it
/// says nothing of the code itself.
const INCOMPLETE: &str =
    "That code looks incomplete. Copy the whole code from the sign-in page, up to its very end.";

/// What the server's page showed, as the person `pasted` it: `<code>#<state>`,
/// and the issuer after another `#` from a server that names itself there
/// (RFC 9207). The state, and the answer.
fn pasted_answer(pasted: &str) -> Result<(&str, Callback)> {
    let parts: Vec<&str> = pasted.trim().split('#').collect();
    let (code, state, iss) = match parts[..] {
        [code, state] => (code, state, None),
        [code, state, iss] => (code, state, Some(iss)),
        _ => ("", "", None),
    };
    // A damaged code would use up the attempt. All parts are visible ASCII:
    // a URL, a state made here, and a code (RFC 6749, appendix A.11, allows
    // it a space, but none shown to be copied has one).
    ensure!(
        pasted.trim().chars().all(|it| it.is_ascii_graphic()),
        "That code has a space in it, or another character no code has. Copy the whole code from the sign-in page again."
    );
    ensure!(
        !code.is_empty() && !state.is_empty() && iss != Some(""),
        "Paste the whole code the sign-in page shows, with the part after #."
    );
    let callback = Callback {
        code: code.to_owned(),
        iss: iss.map(str::to_owned),
    };
    Ok((state, callback))
}

/// A sign-in whose browser answer comes from elsewhere: the desktop's
/// loopback callback, or a code the person `pasted`. `state` names the
/// attempt, so an answer from an earlier attempt cannot finish this one.
struct Relayed {
    state: String,
    /// The server whose page shows the code, for one the person pastes.
    pasted: Option<Box<Metadata>>,
    callback: oneshot::Sender<Callback>,
}

enum CodeSource {
    Listener(crate::loopback::Listener),
    Relay(oneshot::Receiver<Callback>),
}

/// Where a sign-in's browser answer arrives.
#[derive(Clone, Copy)]
enum Mode {
    /// This process's loopback listener.
    Loopback,
    /// The attached desktop's loopback listener on its port.
    Relay(u16),
    /// The server's code page, copied back by the person.
    Code,
}

#[derive(Clone, Deserialize, Serialize)]
struct Stored {
    issuer: String,
    client_id: String,
    access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<u64>,
    #[serde(default)]
    requires_reauth: bool,
    /// The session ended because its account is blocked (`appeal_page`). It
    /// is kept only to say so: nothing asks the server about it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    blocked: bool,
    /// It ended when River Pilot could tell whether its account is blocked. One
    /// that ended before that is asked about once more (`unexplained`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    explained: bool,
    /// The linked host that signed this one in, for a session made by token
    /// exchange; a renewal keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signed_in_by: Option<SignedInBy>,
    /// Names this sign-in, from the moment it was made until it ends; a
    /// renewal keeps it. A linked host this one signs in records it
    /// (`SignedInBy::epoch`), so it can tell a session ended because this
    /// sign-in ended from one ended on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sign_in_id: Option<String>,
    /// The sign-in epoch it was saved under (`Inner::epoch`).
    #[serde(default)]
    epoch: u64,
}

/// The linked host whose River Pilot signed this one in, and the hand-off that
/// did, so the same hand-off delivered again is answered as done.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SignedInBy {
    /// Its host id.
    pub host: String,
    /// What this daemon calls it.
    pub name: String,
    pub handoff: String,
    /// Its sign-in that made this session (`Stored::sign_in_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
}

/// A credential that travels or is kept, never shown: its `Debug` says
/// nothing of it, so neither a log nor a panic can.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Secret(..)")
    }
}

/// A session a server issued by token exchange for another computer: what
/// that computer keeps as its own sign-in (`Session::adopt`), never this
/// one.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub issuer: String,
    pub client_id: String,
    pub access_token: Secret,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<Secret>,
    /// Seconds the access token lasts, from when the server answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
}

/// A session a token exchange made for another computer, and the sign-in
/// here that made it (`Stored::sign_in_id`), which that computer records.
#[derive(Debug)]
pub struct Exchanged {
    pub grant: Grant,
    pub epoch: Option<String>,
}

/// Why a token exchange made no session.
#[derive(Debug)]
pub enum ExchangeError {
    /// The server does not exchange tokens, or not yet: one from before it
    /// says nothing of it in its metadata, or answers
    /// `unsupported_grant_type`. Worth trying again later.
    Unsupported(String),
    /// The server refused: this account may not sign another computer in
    /// now (its session ended, or the server no longer admits it).
    Refused(String),
    /// No answer worth acting on: try again later.
    Transient(String),
    /// The sign-in changed (signed out, or set up for another server)
    /// while the server answered: the session it made is not handed over,
    /// and the caller ends it at the server.
    Superseded(Box<Grant>),
}

impl std::fmt::Display for ExchangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(message) | Self::Refused(message) | Self::Transient(message) => {
                formatter.write_str(message)
            }
            Self::Superseded(_) => {
                formatter.write_str("The sign-in changed meanwhile; trying again later")
            }
        }
    }
}

/// Where a computer stands with one sign-in, as a linked host asks before
/// it signs it in.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Standing {
    /// It holds a session that works.
    pub signed_in: bool,
    /// The linked host that signed it in, for a session made by exchange.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in_by: Option<SignedInBy>,
    /// It would keep a session a linked host made for it now.
    pub wanted: bool,
    /// Why not, when it would not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The person signed it out, so only their word signs it in again.
    #[serde(default)]
    pub declined: bool,
    /// Its session ended at the server (revoked there, or gone unused), and
    /// not because the asking host's own sign-in ended: only the person's
    /// word signs it in again, so a revocation at the server holds.
    #[serde(default)]
    pub ended: bool,
    /// It ended because its account is blocked: `reason` says how to appeal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    /// What became of the hand-off the asking host named, as the linked
    /// sign-ins keep it (`crate::linked_sign_in`): `processing`, `kept`,
    /// `refused` or `unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<String>,
    /// The account's sign-in epoch here when it answered (`Inner::epoch`):
    /// the asking host sends it back with the session it makes, which is
    /// kept only if nothing changed here since, so a sign-out here since
    /// wins, even over the person's word given before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// The model it kept for new threads when it was signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<Kept>,
}

/// The model a server's new threads stayed on when a sign-in could have
/// moved them to its account's (`staged::keep_default`).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    /// The model, and its provider as Settings calls it.
    pub model: String,
    /// What to run there to use the account's instead.
    pub command: String,
    /// The account's service asks to share what threads send it.
    pub shares: bool,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    /// A token exchange's answer names what it issued (RFC 8693 2.2.1).
    #[serde(default)]
    issued_token_type: Option<String>,
}

/// Why a token request failed.
enum TokenError {
    /// The server refused the grant: the session is over. `page` is the one
    /// it links to about that, if any (RFC 6749 5.2's `error_uri`).
    Refused { page: Option<String> },
    /// Access to the token endpoint was denied (HTTP 403): keep the saved
    /// session intact so a later attempt can succeed once the network or
    /// access changes, but do not retry this attempt.
    Blocked(String),
    /// No answer, or one that says nothing about the grant: try later.
    Transient(CredentialError),
}

fn oauth_blocked_message(
    label: &str,
    url: &str,
    status: reqwest::StatusCode,
    html: bool,
) -> String {
    let host = river_pilot_harness::responses::error_host(url);
    if html {
        format!(
            "The request to {host} was blocked before it reached {label} (HTTP {status}). \
             A network, proxy, firewall, or regional restriction may be blocking access. \
             Check your network, VPN, or proxy, then try again."
        )
    } else {
        format!(
            "{label} denied access at {host} (HTTP {status}). \
             A network, proxy, firewall, regional, or account restriction may be blocking access. \
             Check your network, VPN, or proxy, then try again."
        )
    }
}

impl Session {
    /// Opens `account`'s session from `root`. A session saved for another
    /// issuer or client is not used: the account shows as signed out. One
    /// that cannot be read asks for a new sign-in, with why.
    pub fn open(root: &Path, account: &str, config: SignInConfig) -> Result<Self> {
        let directory = root.join("sign-ins");
        fs_err::create_dir_all(&directory).context("Create the sign-in directory")?;
        let path = directory.join(format!("{account}.json"));
        let (credentials, unreadable, declined) = load_current(&path, account, &config);
        // Every epoch given out before (`Standing::version`), so one given
        // out before a restart never matches again after a sign-out since.
        let reported = epoch_mark(&path.with_extension("epoch"), config.label(account));
        let epoch = declined
            .unwrap_or(0)
            .max(reported)
            .max(credentials.as_ref().map_or(0, |saved| saved.epoch));
        let declined = declined.is_some();
        Ok(Self(Arc::new(Shared {
            remote: Remote::new(account, config)?,
            path,
            inner: Mutex::new(Inner {
                credentials,
                unreadable,
                declined,
                epoch,
                reported,
                ..Inner::default()
            }),
            saving: Mutex::new(()),
            refresh: Arc::new(tokio::sync::Mutex::new(())),
            updates: tokio::sync::watch::channel(()).0,
            notify: Mutex::new(None),
            refresh_wait: Duration::from_secs(60),
            #[cfg(test)]
            test_refresh_timing: Mutex::default(),
            #[cfg(test)]
            gates: Mutex::default(),
        })))
    }

    /// Takes the account's configuration as it is now. Another server or
    /// client is another session: what was signed in or pending for the
    /// old one ends, and the saved session for the new one, if any, is
    /// read. A new name changes nothing else.
    pub fn reconfigure(&self, config: SignInConfig) {
        self.reconfigure_quiet(config);
        self.changed();
    }

    fn reconfigure_quiet(&self, config: SignInConfig) {
        let pending = {
            let _saving = self.0.saving.lock();
            let server_changed = {
                let current = self.0.config.lock();
                current.issuer != config.issuer || current.client_id != config.client_id
            };
            let loaded =
                server_changed.then(|| load_current(&self.0.path, &self.0.account, &config));
            let mut inner = self.0.inner.lock();
            *self.0.config.lock() = config;
            let revived = std::mem::take(&mut inner.retired);
            if !server_changed && !revived {
                None
            } else {
                inner.generation += 1;
                inner.epoch += 1;
                if let Some((credentials, unreadable, declined)) = loaded {
                    inner.credentials = credentials;
                    inner.unreadable = unreadable;
                    inner.error = None;
                    inner.declined = declined.is_some();
                    inner.epoch = inner.epoch.max(declined.unwrap_or(0));
                }
                inner.pending.take()
            }
        };
        if let Some(pending) = pending {
            let _ = pending.cancel.send(());
        }
    }

    /// No longer configured: a pending sign-in ends, and providers that
    /// still hold the session are refused until it is configured again.
    pub fn retire(&self) {
        self.retire_quiet();
        self.changed();
    }

    fn retire_quiet(&self) {
        let pending = {
            // After a save under way, which would undo itself: what it
            // replaced may be a file nothing could put back.
            let _saving = self.0.saving.lock();
            let mut inner = self.0.inner.lock();
            inner.retired = true;
            inner.generation += 1;
            inner.epoch += 1;
            inner.pending.take()
        };
        if let Some(pending) = pending {
            let _ = pending.cancel.send(());
        }
    }

    fn retired(&self) -> bool {
        self.0.inner.lock().retired
    }

    pub fn config(&self) -> SignInConfig {
        self.0.config.lock().clone()
    }

    fn label(&self) -> String {
        self.0.label()
    }

    /// What Settings calls the account.
    pub fn display_name(&self) -> String {
        self.label()
    }

    fn what(&self) -> String {
        self.0.what()
    }

    /// Where to appeal, if `ended` is over because its account is blocked.
    fn appeal(&self, ended: &Stored) -> Option<&'static str> {
        ended
            .blocked
            .then(|| self.0.appeal_page(&ended.issuer, &ended.client_id))
            .flatten()
    }

    /// Whether `ended` is over since before River Pilot could tell that an
    /// account is blocked, at a server that says so: asking once more tells.
    fn unexplained(&self, ended: &Stored) -> bool {
        ended.requires_reauth
            && !ended.explained
            && ended.refresh_token.is_some()
            && self
                .0
                .appeal_page(&ended.issuer, &ended.client_id)
                .is_some()
    }

    /// Whether to ask about an `unexplained` session now: once in a while,
    /// until its server answers, and never while a new sign-in replaces it.
    fn asks_again(&self, inner: &Inner) -> bool {
        !inner.retired
            && inner.pending.is_none()
            && inner.asked_again.is_none_or(|at| at.elapsed() >= ASK_AGAIN)
            && inner
                .credentials
                .as_ref()
                .is_some_and(|ended| self.unexplained(ended))
    }

    /// Why `ended`, a session that is over, cannot be used.
    fn over(&self, ended: &Stored) -> String {
        match self.appeal(ended) {
            Some(appeal) => crate::providers::account_blocked(&self.label(), appeal),
            None => self.reauth(),
        }
    }

    fn reauth(&self) -> String {
        self.ended(crate::instance::own_command())
    }

    /// Says the session ended, naming the command of the `daemon` this
    /// process is.
    fn ended(&self, daemon: Option<&str>) -> String {
        let (label, place) = (self.label(), self.sign_in_place(daemon));
        let place = place.trim_end_matches(',');
        format!("Your {label} session has ended. Sign in to {label} again {place}.")
    }

    fn signed_out(&self, daemon: Option<&str>) -> String {
        let (label, place) = (self.label(), self.sign_in_place(daemon));
        format!("Sign in to {label} {place} to use this provider.")
    }

    fn sign_in_place(&self, daemon: Option<&str>) -> String {
        crate::providers::sign_in_place(daemon, Some(&self.0.account))
    }

    /// Names the page `appeal_page` gives for this session, whose test server
    /// no preset names.
    #[cfg(test)]
    pub(crate) fn appeals_at(&self, page: &'static str) {
        *self.0.test_appeal_page.lock() = Some(page);
    }

    fn refresh_wait(&self) -> Duration {
        #[cfg(test)]
        if let Some((wait, ..)) = *self.0.test_refresh_timing.lock() {
            return wait;
        }
        self.0.refresh_wait
    }

    fn refresh_timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some((_, timeout, _)) = *self.0.test_refresh_timing.lock() {
            return timeout;
        }
        REFRESH_TIMEOUT
    }

    fn refresh_retry_delays(&self) -> [Duration; 2] {
        #[cfg(test)]
        if let Some((.., delays)) = *self.0.test_refresh_timing.lock() {
            return delays;
        }
        REFRESH_RETRY_DELAYS
    }

    #[cfg(test)]
    pub(crate) fn set_refresh_timing(
        &self,
        wait: Duration,
        timeout: Duration,
        retry_delays: [Duration; 2],
    ) {
        *self.0.test_refresh_timing.lock() = Some((wait, timeout, retry_delays));
    }

    pub fn set_notify(&self, notify: Notify) {
        *self.0.notify.lock() = Some(notify);
    }

    fn changed(&self) {
        self.0.updates.send_replace(());
        let (sign_in, ready) = {
            let inner = self.0.inner.lock();
            let ready = !inner.retired
                && inner
                    .credentials
                    .as_ref()
                    .is_some_and(|credentials| !credentials.requires_reauth)
                && inner.pending.is_none();
            (inner.epoch, ready)
        };
        let notify = self.0.notify.lock().clone();
        if let Some(notify) = notify {
            notify(&self.0.account, sign_in, ready);
        }
    }

    pub fn status(&self) -> Status {
        let inner = self.0.inner.lock();
        let ended = inner
            .credentials
            .as_ref()
            .filter(|credentials| credentials.requires_reauth);
        let reauth = ended.is_some();
        let appeal = ended.and_then(|ended| self.appeal(ended));
        Status {
            signed_in: inner.credentials.is_some() || inner.unreadable.is_some(),
            ready: inner.credentials.is_some() && !reauth && inner.pending.is_none(),
            requires_reauth: reauth || inner.unreadable.is_some(),
            appeal_url: appeal.map(str::to_owned),
            email: None,
            plan: None,
            pending: inner.pending.is_some(),
            error: inner
                .error
                .clone()
                .or_else(|| ended.map(|ended| self.over(ended)))
                .or_else(|| inner.unreadable.clone())
                .or_else(|| {
                    (!inner.unended.is_empty()).then(|| {
                        format!(
                            "A {} session could not be ended at the server yet; trying again",
                            self.label()
                        )
                    })
                }),
            code_sign_in: self.0.config.lock().code_redirect.is_some(),
            awaiting_code: inner.pending.as_ref().is_some_and(Pending::awaits_code),
            unavailable: None,
            can_retry: false,
            attempt_error: appeal.and_then(|_| inner.error.clone()),
            signed_in_by: inner
                .credentials
                .as_ref()
                .and_then(|credentials| credentials.signed_in_by.as_ref())
                .map(|by| by.name.clone()),
        }
    }
}

impl Remote {
    fn new(account: &str, config: SignInConfig) -> Result<Self> {
        Ok(Self {
            account: account.to_owned(),
            config: Mutex::new(config),
            metadata: tokio::sync::Mutex::new(None),
            client: rustls_provider::http_client()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .build()
                .context("Create the sign-in HTTP client")?,
            #[cfg(test)]
            test_send_user_agent: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            test_appeal_page: Mutex::default(),
        })
    }

    fn label(&self) -> String {
        self.config.lock().label(&self.account).to_owned()
    }

    fn what(&self) -> String {
        format!("{} sign-in", self.label())
    }

    fn appeal_page(&self, issuer: &str, client_id: &str) -> Option<&'static str> {
        #[cfg(test)]
        if let Some(page) = *self.test_appeal_page.lock() {
            return Some(page);
        }
        crate::provider::appeal_page(issuer, client_id)
    }

    /// Where to appeal, if a refusal that links to `page` means that the
    /// account of `issuer`'s session is blocked.
    fn blocked_at(
        &self,
        issuer: &str,
        client_id: &str,
        page: Option<&str>,
    ) -> Option<&'static str> {
        self.appeal_page(issuer, client_id)
            .filter(|appeal| page == Some(*appeal))
    }

    fn attach_user_agent(
        &self,
        request: reqwest::RequestBuilder,
        url: &str,
    ) -> reqwest::RequestBuilder {
        #[cfg(test)]
        let send = crate::provider::is_preset_service_url(url)
            || self
                .test_send_user_agent
                .load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(test))]
        let send = crate::provider::is_preset_service_url(url);
        if send {
            request.header(
                reqwest::header::USER_AGENT,
                river_pilot_harness::build::user_agent(),
            )
        } else {
            request
        }
    }

    /// The endpoints of `issuer`'s server: those `config` names, or its
    /// metadata, fetched once an hour or when `fresh`. Every request a
    /// session makes names the issuer it belongs to, never the one
    /// configured now, which may have changed meanwhile: `config` is the
    /// configuration read with the session, and endpoints it names are only
    /// used for its own issuer.
    async fn server(&self, config: &SignInConfig, issuer: &str, fresh: bool) -> Result<Metadata> {
        if let Some(endpoints) = &config.endpoints {
            ensure!(
                config.issuer == issuer,
                "The {} changed meanwhile. Sign in again.",
                self.what()
            );
            return Ok(endpoints.metadata(issuer));
        }
        let issuer = issuer.to_owned();
        let mut cached = self.metadata.lock().await;
        if !fresh
            && let Some((loaded, cached_issuer, metadata)) = cached.as_ref()
            && *cached_issuer == issuer
            && loaded.elapsed() < METADATA_TTL
        {
            return Ok(metadata.clone());
        }
        let url = metadata_url(&issuer)?;
        let url_str = url.as_str().to_owned();
        let response = self
            .attach_user_agent(self.client.get(url), &url_str)
            .send()
            .await
            .map_err(|_| CredentialError::Unreachable {
                message: format!(
                    "Could not reach {} to sign in. Check your connection and try again.",
                    self.label()
                ),
                url: origin(&issuer),
            })?;
        let status = response.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::FORBIDDEN {
                let html_content_type =
                    river_pilot_harness::responses::is_html_content_type(response.headers());
                let body = response.text().await.unwrap_or_default();
                let html =
                    river_pilot_harness::responses::is_html_error(status, html_content_type, &body);
                warn!(
                    status = status.as_u16(),
                    host = %river_pilot_harness::responses::error_host(&url_str),
                    html,
                    excerpt = %river_pilot_harness::responses::capped_error_excerpt(&body, 200),
                    "sign-in metadata request blocked"
                );
                bail!(oauth_blocked_message(&self.label(), &url_str, status, html));
            }
            return Err(CredentialError::Unavailable {
                message: format!(
                    "{} is not taking sign-ins right now (HTTP {}). Try again later.",
                    self.label(),
                    status.as_u16()
                ),
            }
            .into());
        }
        let metadata: Metadata = response
            .json()
            .await
            .map_err(|_| anyhow!("{} sent invalid sign-in metadata", self.label()))?;
        metadata.check(&issuer)?;
        *cached = Some((Instant::now(), issuer, metadata.clone()));
        Ok(metadata)
    }

    /// The page that shows the code (`Metadata::code_page`), or why there is
    /// no signing in with one.
    fn code_page(&self, config: &SignInConfig, metadata: &Metadata) -> Result<Url> {
        metadata.code_page(config).with_context(|| {
            format!(
                "{} does not support signing in from a terminal yet",
                self.label()
            )
        })
    }

    /// Redeems the code `callback` brought for the session it is of, once
    /// the answer is known to come from the server `attempt` asked.
    async fn redeem(&self, attempt: &Attempt, callback: &Callback) -> Result<Stored> {
        let Attempt {
            config, metadata, ..
        } = attempt;
        metadata.check_callback(callback.iss.as_deref())?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", callback.code.as_str()),
            ("redirect_uri", attempt.redirect.as_str()),
            ("client_id", config.client_id.as_str()),
            ("code_verifier", attempt.verifier.as_str()),
        ];
        if config.state_in_token_request {
            form.push(("state", attempt.state.as_str()));
        }
        if let Some(device) = &attempt.device {
            form.push((DEVICE, device));
        }
        let tokens = self
            .token_request(&metadata.token_endpoint, &form, None)
            .await
            .map_err(|error| match error {
                TokenError::Refused { page }
                    if let Some(appeal) =
                        self.blocked_at(&config.issuer, &config.client_id, page.as_deref()) =>
                {
                    anyhow!(crate::providers::account_blocked(&self.label(), appeal))
                }
                TokenError::Refused { .. } if attempt.pasted => anyhow!(
                    "{} did not accept the code. A code works once, and only for a few minutes. Start signing in again for a new one.",
                    self.label()
                ),
                TokenError::Refused { .. } => {
                    anyhow!("{} did not accept the sign-in. Try again.", self.label())
                }
                TokenError::Blocked(message) => anyhow!(message),
                TokenError::Transient(error) => error.into(),
            })?;
        self.stored(&config.issuer, &config.client_id, tokens, None)
    }
}

impl Session {
    /// Starts a sign-in whose callback this process receives, and opens
    /// the browser at it.
    pub async fn sign_in(&self, platform: &dyn crate::app::Platform) -> Result<()> {
        ensure!(
            !crate::agent::hands_off(),
            "Browser sign-in is unavailable in background mode."
        );
        let url = self.start(Mode::Loopback).await?;
        if platform.open_url(&url).is_err() {
            self.cancel();
            bail!(
                "Could not open the browser for {}. Check your default browser and try again.",
                self.what()
            );
        }
        Ok(())
    }

    /// Starts a sign-in whose browser callback the attached desktop receives
    /// on its loopback `port`; it passes back only the code and issuer
    /// (`finish_relayed`). The PKCE verifier and every token stay here.
    pub async fn begin_relayed(&self, port: u16) -> Result<String> {
        ensure!(port != 0, "The sign-in relay needs the desktop's port");
        self.start(Mode::Relay(port)).await
    }

    /// Starts a sign-in whose code the person copies from the server's
    /// page into `finish_code`, for a host without a browser. Returns the
    /// page to open, anywhere.
    pub async fn begin_code(&self) -> Result<String> {
        self.start(Mode::Code).await
    }

    /// Finishes the code sign-in in progress with what the server's page
    /// showed (`pasted_answer`).
    pub fn finish_code(&self, pasted: &str) -> Result<()> {
        let (state, callback) = pasted_answer(pasted)?;
        self.deliver(state, true, callback)
    }

    async fn start(&self, mode: Mode) -> Result<String> {
        self.start_keeping(mode, None).await
    }

    /// Starts a sign-in that, given the host to `keep` it for, keeps new
    /// threads on the model they start on (`staged::keep_default`).
    async fn start_keeping(&self, mode: Mode, keep: Option<Core>) -> Result<String> {
        let state = crate::loopback::random_secret();
        let what = self.what();
        let label = self.label();
        // A sign-in with a code asks the server for its page first, so one
        // it cannot make leaves an earlier attempt as it was.
        let mut paged = None;
        if matches!(mode, Mode::Code) {
            let config = self.config();
            let metadata = self.0.server(&config, &config.issuer, true).await?;
            let page = self.0.code_page(&config, &metadata)?;
            paged = Some((config, metadata, page));
        }
        // The attempt is reserved, with the configuration it is for, before
        // anything else is asked of the server: a reconfiguration meanwhile
        // ends it, and nothing it then learns is used.
        let (generation, config, source, cancelled, redirect) = {
            let mut inner = self.0.inner.lock();
            ensure!(!inner.retired, "{what} is no longer set up");
            // Another try takes over from one whose code was never pasted,
            // as when its command was stopped, and from no other: dropping
            // that one's `Pending` ends it.
            ensure!(
                inner
                    .pending
                    .as_ref()
                    .is_none_or(|pending| matches!(mode, Mode::Code) && pending.awaits_code()),
                "{what} is already in progress"
            );
            ensure!(
                inner
                    .credentials
                    .as_ref()
                    .is_none_or(|credentials| credentials.requires_reauth),
                "Sign out of {label} before signing in again"
            );
            let config = self.0.config.lock().clone();
            let relayed = |pasted| {
                let (callback, receiver) = oneshot::channel();
                let relay = Relayed {
                    state: state.clone(),
                    pasted,
                    callback,
                };
                (CodeSource::Relay(receiver), Some(relay))
            };
            let (source, relay, redirect) = match mode {
                Mode::Loopback => {
                    let listener = crate::loopback::Listener::bind(&what)?;
                    let redirect = config.loopback_redirect(listener.port()?)?;
                    (CodeSource::Listener(listener), None, redirect)
                }
                Mode::Relay(port) => {
                    let (source, relay) = relayed(None);
                    (source, relay, config.loopback_redirect(port)?)
                }
                Mode::Code => {
                    let (_, server, page) = paged
                        .clone()
                        .filter(|(asked, ..)| *asked == config)
                        .with_context(|| {
                            format!("The {what} changed meanwhile. Start signing in again.")
                        })?;
                    let (source, relay) = relayed(Some(Box::new(server)));
                    (source, relay, page)
                }
            };
            let (cancel, cancelled) = oneshot::channel();
            inner.generation += 1;
            inner.pending = Some(Pending {
                cancel,
                relay,
                replacing: false,
            });
            inner.error = None;
            (
                (inner.generation, inner.epoch),
                config,
                source,
                cancelled,
                redirect,
            )
        };
        let (generation, epoch) = generation;
        self.changed();
        // Until the login task owns the attempt, failing or being dropped
        // here (a caller that goes away mid-discovery) ends it.
        let mut reserved = Reserved {
            session: self,
            generation,
            armed: true,
        };
        let metadata = match paged {
            Some((_, metadata, _)) => metadata,
            None => self.0.server(&config, &config.issuer, false).await?,
        };
        ensure!(
            self.0.inner.lock().generation == generation,
            "The {what} changed meanwhile. Start signing in again."
        );
        let path = redirect.path().to_owned();
        let pasted = matches!(mode, Mode::Code);
        let attempt = Attempt::new(config, metadata, redirect, state, pasted);
        let url = attempt.url()?;
        let session = self.clone();
        reserved.armed = false;
        tokio::spawn(async move {
            let what = session.what();
            let login = async {
                let callback = match source {
                    CodeSource::Listener(listener) => {
                        listener.receive(&path, &attempt.state, &what).await?
                    }
                    CodeSource::Relay(callback) => callback.await.map_err(|_| {
                        anyhow!("The {what} relay closed before the browser answered. Try again.")
                    })?,
                };
                session.0.redeem(&attempt, &callback).await
            };
            let result = tokio::select! {
                _ = cancelled => return,
                result = tokio::time::timeout(LOGIN_TIMEOUT, login) => {
                    result.unwrap_or_else(|_| Err(anyhow!("{what} timed out. Try again.")))
                }
            };
            // The person signed in: linked hosts may sign the account in
            // again on their own, unless a sign-out came meanwhile, when the
            // session the server issued is ended there.
            let result = match result {
                Ok(stored) => {
                    session.checkpoint("login:issued").await;
                    let saved = async {
                        if let Some(core) = &keep {
                            staged::keep_default(core, &session.0.account, |_| {
                                let over = session.superseded(epoch, generation);
                                Ok((!over).then(|| json!({})))
                            })
                            .await?;
                        }
                        let write = Write::SignIn { accept: true };
                        let stored = stored.clone();
                        session.save(epoch, Some(generation), stored, write).await?;
                        if let Some(core) = &keep {
                            core.state.sign_ins.finish_kept(&session.0.account);
                        }
                        Ok(())
                    };
                    let saved = saved.await;
                    if saved.is_err() {
                        session.end(&attempt.config, stored).await;
                    } else {
                        session.retry_ends().await;
                    }
                    saved
                }
                Err(error) => Err(error),
            };
            {
                let mut inner = session.0.inner.lock();
                if inner.generation != generation {
                    return;
                }
                inner.pending = None;
                if let Err(error) = result {
                    inner.error = Some(format!("{error:#}"));
                }
            }
            session.changed();
        });
        self.changed();
        Ok(url)
    }

    /// Ends the attempt `generation` that never reached the browser.
    fn end_attempt(&self, generation: u64) {
        let pending = {
            let mut inner = self.0.inner.lock();
            if inner.generation != generation {
                return;
            }
            inner.generation += 1;
            inner.pending.take()
        };
        if let Some(pending) = pending {
            let _ = pending.cancel.send(());
        }
        self.changed();
    }

    /// Hands the relayed attempt `state` the browser's answer.
    pub fn finish_relayed(&self, state: &str, callback: Callback) -> Result<()> {
        self.deliver(state, false, callback)
    }

    /// Hands the attempt `state`, relayed or `pasted`, its answer.
    fn deliver(&self, state: &str, pasted: bool, callback: Callback) -> Result<()> {
        let mut inner = self.0.inner.lock();
        Pending::deliver(
            inner.pending.as_mut(),
            &self.what(),
            state,
            pasted,
            callback,
        )
    }

    /// Ends the relayed attempt `state` with the desktop's failure.
    pub fn fail_relayed(&self, state: &str, error: &str) {
        let pending = {
            let mut inner = self.0.inner.lock();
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

    pub fn cancel(&self) {
        self.cancel_attempt(None);
    }

    /// Cancels the sign-in in progress, unless it is `Pending::replacing`:
    /// only the attempt `state`, if one is named, while it waits for its
    /// answer.
    fn cancel_attempt(&self, state: Option<&str>) {
        let pending = {
            let mut inner = self.0.inner.lock();
            let pending = inner.pending.take_if(|pending| {
                let relay = pending.relay.as_ref();
                !pending.replacing
                    && state.is_none_or(|state| relay.is_some_and(|relay| relay.state == state))
            });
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

    /// Signs out here: forgets the session, removes its file, then asks the
    /// server to revoke the refresh token (RFC 7009). A server that cannot
    /// be reached leaves the account signed out here, with a note. A linked
    /// host does not sign this one in again on its own until the person signs
    /// in, here or from that host (`Standing::declined`).
    pub async fn sign_out(&self) -> Result<()> {
        self.sign_out_noting().await.map(drop)
    }

    /// `sign_out`, saying what it could not do at the server: none when the
    /// server ended the session, or a note for the person when it could not
    /// be told, as Settings shows it. First, the epoch it recorded (`epoch`).
    pub async fn sign_out_noting(&self) -> Result<(u64, Option<String>)> {
        // One step, under the lock every save takes: the sign-out is
        // recorded with a new epoch, and the session forgotten and its file
        // removed. Whatever was in flight (a renewal, a sign-in, a hand-off
        // from a linked host) then fails to save, and ends what it made.
        let session = self.clone();
        let ((epoch, generation), ended, pending, config) =
            tokio::task::spawn_blocking(move || session.end_here())
                .await
                .context("Sign out")??;
        if let Some(pending) = pending {
            let _ = pending.cancel.send(());
        }
        self.changed();
        let mut note = None;
        if let Some(ended) = ended
            && let Err(error) = self.0.revoke(&config, &ended).await
        {
            warn!(account = %self.0.account, error = %format!("{error:#}"), "revoking a session at sign-out failed");
            let said = format!(
                "Signed out here, but {} could not be told; that session ends when it goes unused.",
                self.label()
            );
            let mut inner = self.0.inner.lock();
            if inner.generation == generation {
                inner.error = Some(said.clone());
            }
            note = Some(said);
        }
        self.changed();
        // Sessions ended earlier that the server could not be told about
        // are tried again only now, so none of them holds the sign-out up.
        self.retry_ends().await;
        Ok((epoch, note))
    }

    /// The sign-out's one step (`sign_out`), under `saving`: the `declined`
    /// file with the new epoch first, then the session forgotten and its
    /// file removed. An error leaves everything as it was, or signed out
    /// with the file still to remove, which the next start honours.
    fn end_here(&self) -> Result<Ended> {
        let _saving = self.0.saving.lock();
        let epoch = self.0.inner.lock().epoch + 1;
        crate::private_file::write(
            &self.declined_path(),
            epoch.to_string().as_bytes(),
            &format!("{} sign-out", self.label()),
        )?;
        let (ended_at, ended, pending) = {
            let mut inner = self.0.inner.lock();
            inner.epoch = epoch;
            inner.declined = true;
            inner.generation += 1;
            inner.error = None;
            inner.unreadable = None;
            (
                (epoch, inner.generation),
                inner.credentials.take(),
                inner.pending.take(),
            )
        };
        let config = self.0.config.lock().clone();
        if let Err(error) = self.write(None) {
            self.0.inner.lock().error = Some(format!(
                "Could not remove the saved {} session. Try signing out again.",
                self.label()
            ));
            return Err(error);
        }
        Ok((ended_at, ended, pending, config))
    }

    /// Whether this session holds credentials in memory.
    pub(crate) fn holds_credentials(&self) -> bool {
        self.0.inner.lock().credentials.is_some()
    }

    /// The file that says the person signed out here, so no linked host
    /// signs the account in again on its own. Not a credential: it is empty.
    fn declined_path(&self) -> PathBuf {
        self.0.path.with_extension("declined")
    }

    /// This sign-in's name now (`Stored::sign_in_id`), which a linked host
    /// it signs in records.
    pub fn sign_in_id(&self) -> Option<String> {
        self.0
            .inner
            .lock()
            .credentials
            .as_ref()
            .and_then(|credentials| credentials.sign_in_id.clone())
    }

    /// Unverified `sub` claim from the currently held access token JWT, if signed in.
    pub fn access_token_subject(&self) -> Option<String> {
        Self::jwt_subject(&self.0.inner.lock().credentials.as_ref()?.access_token)
    }

    pub(crate) fn jwt_subject(token: &str) -> Option<String> {
        use base64::Engine as _;
        let mut parts = token.split('.');
        let (h, payload, sig, extra) = (parts.next()?, parts.next()?, parts.next()?, parts.next());
        if extra.is_some() || h.is_empty() || payload.is_empty() || sig.is_empty() {
            return None;
        }
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .ok()?;
        let v: serde_json::Value = serde_json::from_slice(&raw).ok()?;
        v["sub"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .map(str::to_owned)
    }

    /// Whether the person signed out here and has not signed in since.
    #[cfg(test)]
    pub(crate) fn is_declined(&self) -> bool {
        self.0.inner.lock().declined
    }

    /// Whether the server signs the person's other computers in by token
    /// exchange, as its metadata says. Metadata that says it does not is
    /// fetched again, so a server that has started to is seen at once.
    pub async fn exchanges(&self) -> Result<bool> {
        let config = self.config();
        let issuer = self.0.inner.lock().credentials.as_ref().map_or_else(
            || config.issuer.clone(),
            |credentials| credentials.issuer.clone(),
        );
        if self.0.server(&config, &issuer, false).await?.exchanges() {
            return Ok(true);
        }
        if config.endpoints.is_some() {
            return Ok(false);
        }
        Ok(self.0.server(&config, &issuer, true).await?.exchanges())
    }

    /// Exchanges this session's current access token for a new session of
    /// the same account for the computer `device` (RFC 8693): that
    /// computer's own, to send it over the link and never keep here.
    pub async fn exchange(&self, device: &str) -> Result<Exchanged, ExchangeError> {
        let map_server = |error: anyhow::Error| {
            if error.downcast_ref::<CredentialError>().is_some() {
                ExchangeError::Transient(format!("{error:#}"))
            } else {
                ExchangeError::Refused(format!("{error:#}"))
            }
        };
        let subject = SessionAuth::credentials(self, None)
            .await
            .map_err(|error| ExchangeError::Refused(format!("{error:#}")))?;
        // The token, its server and its sign-in, as one: a sign-in that
        // changed since the token was read is not exchanged at the new
        // server.
        let (sign_in_epoch, issuer, client_id, epoch) = {
            let inner = self.0.inner.lock();
            let current = inner.credentials.as_ref().ok_or_else(|| {
                ExchangeError::Refused(format!("Sign in to {} first.", self.label()))
            })?;
            if current.access_token != subject.access_token || current.requires_reauth {
                return Err(ExchangeError::Transient(format!(
                    "The {} changed meanwhile; trying again later",
                    self.what()
                )));
            }
            (
                inner.epoch,
                current.issuer.clone(),
                current.client_id.clone(),
                current.sign_in_id.clone(),
            )
        };
        let config = self.config();
        let mut metadata = self
            .0
            .server(&config, &issuer, false)
            .await
            .map_err(map_server)?;
        if !metadata.exchanges() && config.endpoints.is_none() {
            metadata = self
                .0
                .server(&config, &issuer, true)
                .await
                .map_err(map_server)?;
        }
        if !metadata.exchanges() {
            return Err(ExchangeError::Unsupported(format!(
                "{} does not sign in other computers yet",
                self.label()
            )));
        }
        let form = [
            ("grant_type", TOKEN_EXCHANGE),
            ("client_id", client_id.as_str()),
            ("subject_token", subject.access_token.as_str()),
            ("subject_token_type", ACCESS_TOKEN_TYPE),
            ("requested_token_type", ACCESS_TOKEN_TYPE),
            ("device_name", device),
        ];
        let response = self
            .0
            .attach_user_agent(
                self.0.client.post(&metadata.token_endpoint),
                &metadata.token_endpoint,
            )
            .form(&form)
            .send()
            .await
            .map_err(|_| {
                ExchangeError::Transient(format!(
                    "Could not reach {}. Check your connection and try again.",
                    self.label()
                ))
            })?;
        let status = response.status();
        if !status.is_success() {
            let html_content_type =
                river_pilot_harness::responses::is_html_content_type(response.headers());
            let text = response.text().await.unwrap_or_default();
            if status == reqwest::StatusCode::FORBIDDEN {
                let html =
                    river_pilot_harness::responses::is_html_error(status, html_content_type, &text);
                warn!(
                    status = status.as_u16(),
                    host = %river_pilot_harness::responses::error_host(&metadata.token_endpoint),
                    html,
                    "token exchange request blocked"
                );
                return Err(ExchangeError::Refused(oauth_blocked_message(
                    &self.label(),
                    &metadata.token_endpoint,
                    status,
                    html,
                )));
            }
            // Only the error code is read, and whether the page it links to
            // is the one to appeal on: a server's description is free text
            // that may echo what was sent, so none of it is kept.
            let body = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
            let error = body["error"].as_str().unwrap_or_default();
            let label = self.label();
            let blocked = self
                .0
                .blocked_at(&issuer, &client_id, body["error_uri"].as_str());
            return Err(match (status.as_u16(), error) {
                (400 | 401, "invalid_grant") if let Some(appeal) = blocked => {
                    ExchangeError::Refused(crate::providers::account_blocked(&label, appeal))
                }
                // A server from before token exchange, or one that has not
                // turned it on for this client yet.
                (400, "unsupported_grant_type") => ExchangeError::Unsupported(format!(
                    "{label} does not sign in other computers yet"
                )),
                (400 | 401, "invalid_grant") => ExchangeError::Refused(format!(
                    "{label} would not sign another computer in with this sign-in: \
                     it has ended, or the account may not now"
                )),
                (400 | 401, "invalid_client" | "unauthorized_client") => ExchangeError::Refused(
                    format!("{label} does not let River Pilot sign other computers in"),
                ),
                (400 | 401, "invalid_request" | "invalid_target" | "invalid_scope") => {
                    ExchangeError::Refused(format!(
                        "{label} refused the request to sign another computer in"
                    ))
                }
                _ => ExchangeError::Transient(format!(
                    "{} could not sign in another computer right now (HTTP {}). Try again later.",
                    self.label(),
                    status.as_u16()
                )),
            });
        }
        let tokens: TokenResponse = response.json().await.map_err(|_| {
            ExchangeError::Transient(format!("{} sent an invalid token response", self.label()))
        })?;
        self.checkpoint("exchange:answered").await;
        if tokens.access_token.is_empty()
            || tokens
                .token_type
                .as_deref()
                .is_some_and(|kind| !kind.eq_ignore_ascii_case("bearer"))
            || tokens
                .issued_token_type
                .as_deref()
                .is_some_and(|kind| kind != ACCESS_TOKEN_TYPE)
        {
            return Err(ExchangeError::Transient(format!(
                "{} issued a token River Pilot cannot use",
                self.label()
            )));
        }
        let grant = Grant {
            issuer,
            client_id,
            access_token: Secret(tokens.access_token),
            refresh_token: tokens
                .refresh_token
                .filter(|token| !token.is_empty())
                .map(Secret),
            expires_in: tokens.expires_in,
        };
        // Signed out, or set up for another server, while the server
        // answered: the session it made is not handed over, and the caller
        // ends it.
        if self.0.inner.lock().epoch != sign_in_epoch {
            return Err(ExchangeError::Superseded(Box::new(grant)));
        }
        Ok(Exchanged { grant, epoch })
    }

    /// Revokes a session this daemon made for another computer that the
    /// computer did not keep, so none is left behind at the server: its
    /// refresh token, or its access token when it has none (RFC 7009).
    /// Errors when the server could not be told, or offers no way to, so
    /// the caller keeps it to try again or says so.
    pub async fn revoke_grant(&self, grant: &Grant) -> Result<()> {
        let config = self.config();
        let (token, hint) = match &grant.refresh_token {
            Some(token) => (token.expose(), "refresh_token"),
            None => (grant.access_token.expose(), "access_token"),
        };
        let metadata = self.0.server(&config, &grant.issuer, false).await?;
        let Some(endpoint) = metadata.revocation_endpoint else {
            bail!(
                "{} offers no way to end a session; it ends when it goes unused",
                self.label()
            );
        };
        let response = self
            .0
            .attach_user_agent(self.0.client.post(&endpoint), &endpoint)
            .timeout(Duration::from_secs(10))
            .form(&[
                ("token", token),
                ("token_type_hint", hint),
                ("client_id", grant.client_id.as_str()),
            ])
            .send()
            .await
            .with_context(|| format!("Could not reach {}", self.label()))?;
        ensure!(
            response.status().is_success(),
            "{} could not end the session (HTTP {})",
            self.label(),
            response.status().as_u16()
        );
        Ok(())
    }

    /// Where this account stands for the linked host `from`, whose sign-in
    /// `epoch` would sign it in at `issuer` for `client_id`: it wants a
    /// session unless it holds one that works, is signing in now, is set up
    /// for another server, the person signed it out here, or its session
    /// ended at the server on its own; only the person's `explicit` word on
    /// the linked host overrides those last two. A session `from` made
    /// that ended with `from`'s own sign-in (another `epoch` now) is
    /// wanted again: the person signed in there anew.
    pub fn standing(
        &self,
        from: &str,
        epoch: Option<&str>,
        issuer: &str,
        client_id: &str,
        explicit: bool,
    ) -> Result<Standing> {
        // The epoch given out is kept on disk first, under the lock every
        // save and sign-out takes, so after a restart the epoch starts no
        // lower and a sign-out made since moves it on.
        let _saving = self.0.saving.lock();
        let (version, reported) = {
            let inner = self.0.inner.lock();
            (inner.epoch, inner.reported)
        };
        if version > reported {
            crate::private_file::write(
                &self.0.path.with_extension("epoch"),
                version.to_string().as_bytes(),
                &format!("{} sign-in epoch", self.label()),
            )?;
            let mut inner = self.0.inner.lock();
            inner.reported = inner.reported.max(version);
        }
        let mut standing = self.assess(from, epoch, issuer, client_id, explicit);
        standing.version = Some(version);
        Ok(standing)
    }

    /// `standing` as it is now, without an epoch given out.
    pub(crate) fn assess(
        &self,
        from: &str,
        epoch: Option<&str>,
        issuer: &str,
        client_id: &str,
        explicit: bool,
    ) -> Standing {
        let config = self.config();
        let inner = self.0.inner.lock();
        let working = inner
            .credentials
            .as_ref()
            .filter(|credentials| !credentials.requires_reauth);
        let ended = inner
            .credentials
            .as_ref()
            .filter(|credentials| credentials.requires_reauth)
            .is_some_and(|credentials| {
                !credentials.signed_in_by.as_ref().is_some_and(|by| {
                    by.host == from && by.epoch.is_some() && by.epoch.as_deref() != epoch
                })
            });
        let mut standing = Standing {
            signed_in: working.is_some(),
            signed_in_by: working.and_then(|credentials| credentials.signed_in_by.clone()),
            declined: working.is_none() && inner.declined,
            ended: working.is_none() && !inner.declined && ended,
            ..Standing::default()
        };
        let reason = if inner.retired {
            Some(format!("{} is no longer set up here", self.what()))
        } else if config.issuer != issuer || config.client_id != client_id {
            Some(format!(
                "{} is set up here for another server",
                self.label()
            ))
        } else if working.is_some() {
            Some(format!("Already signed in to {}", self.label()))
        } else if inner.pending.is_some() {
            Some(format!("{} is in progress here", self.what()))
        } else if standing.declined && !explicit {
            Some(format!(
                "Signed out of {} here; sign in here, or from the other computer",
                self.label()
            ))
        } else if standing.ended
            && !explicit
            && let Some(ended) = inner
                .credentials
                .as_ref()
                .filter(|ended| self.appeal(ended).is_some())
        {
            standing.blocked = true;
            Some(self.over(ended))
        } else if standing.ended && !explicit {
            Some(format!(
                "Its {} session was ended at the server; sign in there, or from here",
                self.label()
            ))
        } else {
            None
        };
        standing.wanted = reason.is_none();
        standing.reason = reason;
        standing
    }

    /// Keeps `grant`, a session a linked host made for this computer by
    /// token exchange, as this account's own, recording which host signed
    /// it in. Only an account that would take it (`standing`) does; the
    /// same hand-off delivered again is answered as done.
    pub async fn adopt(&self, grant: Grant, by: SignedInBy, explicit: bool) -> Result<()> {
        let epoch = self.epoch();
        self.adopt_since(grant, by, explicit, epoch).await
    }

    /// This account's sign-in epoch here (`Inner::epoch`), as
    /// `Standing::version` gives it.
    pub fn epoch(&self) -> u64 {
        self.0.inner.lock().epoch
    }

    /// `adopt`, for a hand-off made after this daemon said where it stood
    /// at `epoch` (`Standing::version`): it is kept only if nothing changed
    /// here since (`save`), so a sign-out here since then wins, even over
    /// the person's word on the linked host, given before it. A session not
    /// kept that way is ended at the server here, as the linked host ends
    /// one it hears was not kept.
    pub async fn adopt_since(
        &self,
        grant: Grant,
        by: SignedInBy,
        explicit: bool,
        epoch: u64,
    ) -> Result<()> {
        let kept = self.keep_grant(&grant, by, explicit, epoch).await;
        if kept.is_err() {
            let config = self.config();
            self.end(&config, Stored::from(&grant)).await;
        }
        kept
    }

    /// Whether a sign-in begun at `epoch` and `generation` was overtaken:
    /// signed out, or set up anew, meanwhile.
    fn superseded(&self, epoch: u64, generation: u64) -> bool {
        let inner = self.0.inner.lock();
        inner.epoch != epoch || inner.generation != generation
    }

    /// Ends `ended`, which nothing here keeps, at the server `config`
    /// names, the one that issued it; one that server cannot be told about
    /// now is kept, with that configuration, to end later (`retry_ends`),
    /// and said in the status until then. A session another server issued
    /// is not this sign-in's to end (the linked host that made it does),
    /// and one whose server offers no way to end it ends when it goes
    /// unused.
    async fn end(&self, config: &SignInConfig, ended: Stored) {
        if ended.issuer != config.issuer || ended.client_id != config.client_id {
            return;
        }
        if let Err(error) = self.0.revoke(config, &ended).await {
            if error.downcast_ref::<NoRevocation>().is_some() {
                return;
            }
            warn!(account = %self.0.account, error = %format!("{error:#}"), "ending a session nothing keeps failed; trying again later");
            self.0.inner.lock().unended.push(Unended {
                config: config.clone(),
                credentials: ended,
            });
            self.changed();
        }
    }

    /// Ends `grant`, a session a linked host made that this daemon does
    /// not keep, at the server, or keeps it to end later (`end`).
    pub async fn end_grant(&self, grant: &Grant) {
        let config = self.config();
        self.end(&config, Stored::from(grant)).await;
    }

    /// Tries again to end each session nothing here keeps (`end`), each at
    /// the server that issued it, however this sign-in is set up now.
    ///
    /// Only an end that went through is a change: a try that fails again
    /// says nothing, so it never sets off another try (the linked hosts'
    /// watcher tries again at each change of this sign-in).
    pub async fn retry_ends(&self) {
        let waiting = std::mem::take(&mut self.0.inner.lock().unended);
        if waiting.is_empty() {
            return;
        }
        let tried = waiting.len();
        let mut kept = 0;
        for unended in waiting {
            if let Err(error) = self.0.revoke(&unended.config, &unended.credentials).await
                && error.downcast_ref::<NoRevocation>().is_none()
            {
                self.0.inner.lock().unended.push(unended);
                kept += 1;
            }
        }
        if kept < tried {
            self.changed();
        }
    }

    /// `adopt_since`'s keeping of `grant`; any refusal is ended at the
    /// server by the caller.
    async fn keep_grant(
        &self,
        grant: &Grant,
        by: SignedInBy,
        explicit: bool,
        epoch: u64,
    ) -> Result<()> {
        self.checkpoint("adopt:entered").await;
        let _refresh = tokio::time::timeout(
            self.refresh_wait(),
            Arc::clone(&self.0.refresh).lock_owned(),
        )
        .await
        .with_context(|| format!("Timed out waiting for the {} refresh", self.what()))?;
        self.checkpoint("adopt:locked").await;
        if self
            .0
            .inner
            .lock()
            .credentials
            .as_ref()
            .and_then(|credentials| credentials.signed_in_by.as_ref())
            .is_some_and(|signed_in| signed_in.handoff == by.handoff)
        {
            return Ok(());
        }
        let standing = self.assess(
            &by.host,
            by.epoch.as_deref(),
            &grant.issuer,
            &grant.client_id,
            explicit,
        );
        if let Some(reason) = standing.reason {
            bail!(reason);
        }
        ensure!(
            !grant.access_token.expose().is_empty(),
            "{} sent an empty access token",
            by.name
        );
        self.checkpoint("adopt:checked").await;
        let stored = Stored {
            issuer: grant.issuer.clone(),
            client_id: grant.client_id.clone(),
            access_token: grant.access_token.expose().to_owned(),
            refresh_token: grant
                .refresh_token
                .as_ref()
                .map(|token| token.expose().to_owned()),
            expires_at: grant
                .expires_in
                .map(|seconds| now().saturating_add(seconds)),
            requires_reauth: false,
            blocked: false,
            explained: false,
            signed_in_by: Some(by),
            sign_in_id: Some(uuid::Uuid::new_v4().to_string()),
            epoch,
        };
        // The person's word on the linked host signs in as their sign-in
        // here would, so linked hosts may sign it in again on their own
        // afterwards; an automatic one was only taken because they had not
        // signed out.
        self.save(epoch, None, stored, Write::SignIn { accept: explicit })
            .await?;
        self.checkpoint("adopt:persisted").await;
        self.changed();
        Ok(())
    }

    /// Keeps `credentials`, which `config`'s server issued to a sign-in that
    /// had the account set up here at `epoch` (`staged`), as this session's
    /// own, unless anything changed here since, as a sign-out does. What is
    /// not kept is ended at the server: `credentials` then, or else the
    /// session they replace, one the account had before it was last removed.
    async fn install(
        &self,
        config: &SignInConfig,
        epoch: Option<u64>,
        credentials: Stored,
    ) -> Result<()> {
        self.checkpoint("install:entered").await;
        let replaced = self.0.inner.lock().credentials.clone();
        let saved = match epoch {
            Some(epoch) => {
                let write = Write::SignIn { accept: true };
                self.save(epoch, None, credentials.clone(), write).await
            }
            None => Err(anyhow!("The {} changed meanwhile", self.what())),
        };
        self.changed();
        let ended = match &saved {
            Ok(_) => replaced.filter(|replaced| !replaced.requires_reauth),
            Err(error) => {
                self.note(error);
                Some(credentials)
            }
        };
        if let Some(ended) = ended {
            self.end(config, ended).await;
        }
        saved.map(drop)
    }

    /// Says why a sign-in made outside this session was not kept, where the
    /// account is signed out and nothing is under way.
    fn note(&self, error: &anyhow::Error) {
        {
            let mut inner = self.0.inner.lock();
            if inner.credentials.is_none() && inner.pending.is_none() {
                inner.error = Some(format!("{error:#}"));
            }
        }
        self.changed();
    }

    /// For a full reset: revokes this session's refresh token at its
    /// issuer, as [`Session::sign_out`] does, and ends the session here,
    /// leaving its file for the reset to remove (`reset_fs`).
    #[deny(clippy::disallowed_methods)]
    pub async fn revoke_for_reset(&self) -> Result<()> {
        self.cancel();
        let _refresh = tokio::time::timeout(
            Duration::from_secs(120),
            Arc::clone(&self.0.refresh).lock_owned(),
        )
        .await
        .ok();
        let (ended, pending, config) = {
            // After a save under way, so what it saves is revoked too.
            let _saving = self.0.saving.lock();
            let mut inner = self.0.inner.lock();
            inner.generation += 1;
            inner.epoch += 1;
            inner.error = None;
            inner.unreadable = None;
            let ended = inner.credentials.take();
            let config = self.0.config.lock().clone();
            (ended, inner.pending.take(), config)
        };
        if let Some(pending) = pending {
            let _ = pending.cancel.send(());
        }
        self.changed();
        if let Some(ended) = ended {
            self.0.revoke(&config, &ended).await?;
        }
        Ok(())
    }
}

impl Remote {
    /// Revokes `ended`'s refresh token at the issuer that issued it, with
    /// the client it was issued to. `config` is the configuration read
    /// with it.
    /// Revokes `ended` at its issuer (RFC 7009): its refresh token, or its
    /// access token when it has none, as a session a linked host made may
    /// be.
    async fn revoke(&self, config: &SignInConfig, ended: &Stored) -> Result<()> {
        let (token, hint) = match ended.refresh_token.as_deref() {
            Some(token) => (token, "refresh_token"),
            None => (ended.access_token.as_str(), "access_token"),
        };
        let metadata = self.server(config, &ended.issuer, false).await?;
        let Some(endpoint) = metadata.revocation_endpoint else {
            return Err(NoRevocation(self.label()).into());
        };
        let response = self
            .attach_user_agent(self.client.post(&endpoint), &endpoint)
            .timeout(Duration::from_secs(10))
            .form(&[
                ("token", token),
                ("token_type_hint", hint),
                ("client_id", ended.client_id.as_str()),
            ])
            .send()
            .await
            .context("Reach the revocation endpoint")?;
        ensure!(
            response.status().is_success(),
            "Revocation answered HTTP {}",
            response.status().as_u16()
        );
        Ok(())
    }

    /// Posts `form` to `endpoint` and reads a token response.
    async fn token_request(
        &self,
        endpoint: &str,
        form: &[(&str, &str)],
        timeout: Option<Duration>,
    ) -> Result<TokenResponse, TokenError> {
        let unreachable = || {
            TokenError::Transient(CredentialError::Unreachable {
                message: format!(
                    "Could not reach {}. Check your connection and try again.",
                    self.label()
                ),
                url: origin(endpoint),
            })
        };
        let mut request = self
            .attach_user_agent(self.client.post(endpoint), endpoint)
            .form(form);
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let response = request.send().await.map_err(|_| unreachable())?;
        let status = response.status();
        if status.is_success() {
            return response.json().await.map_err(|error| {
                if error.is_timeout() {
                    unreachable()
                } else {
                    TokenError::Transient(CredentialError::Unavailable {
                        message: format!("{} sent an invalid token response", self.label()),
                    })
                }
            });
        }
        let html_content_type =
            river_pilot_harness::responses::is_html_content_type(response.headers());
        let text = response.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::FORBIDDEN {
            let html =
                river_pilot_harness::responses::is_html_error(status, html_content_type, &text);
            // Never log or echo the body from a token endpoint: a server error
            // response can echo posted form parameters.
            warn!(
                status = status.as_u16(),
                host = %river_pilot_harness::responses::error_host(endpoint),
                html,
                "token request blocked"
            );
            return Err(TokenError::Blocked(oauth_blocked_message(
                &self.label(),
                endpoint,
                status,
                html,
            )));
        }
        let body = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
        let error = body["error"].as_str().unwrap_or_default();
        if matches!(status.as_u16(), 400 | 401)
            && matches!(
                error,
                "invalid_grant" | "invalid_client" | "unauthorized_client"
            )
        {
            let page = body["error_uri"]
                .as_str()
                .filter(|_| error == "invalid_grant")
                .map(str::to_owned);
            return Err(TokenError::Refused { page });
        }
        Err(TokenError::Transient(CredentialError::Unavailable {
            message: format!(
                "{} could not issue a token right now (HTTP {}). Try again later.",
                self.label(),
                status.as_u16()
            ),
        }))
    }

    /// The session a token response makes, keeping `previous`'s refresh
    /// token when the server does not rotate it.
    fn stored(
        &self,
        issuer: &str,
        client_id: &str,
        tokens: TokenResponse,
        previous: Option<&Stored>,
    ) -> Result<Stored> {
        ensure!(
            !tokens.access_token.is_empty(),
            "{} returned an empty access token",
            self.label()
        );
        ensure!(
            tokens
                .token_type
                .as_deref()
                .is_none_or(|kind| kind.eq_ignore_ascii_case("bearer")),
            "{} returned a token River Pilot cannot send",
            self.label()
        );
        Ok(Stored {
            issuer: issuer.to_owned(),
            client_id: client_id.to_owned(),
            access_token: tokens.access_token,
            refresh_token: tokens
                .refresh_token
                .filter(|token| !token.is_empty())
                .or_else(|| previous.and_then(|previous| previous.refresh_token.clone())),
            expires_at: tokens
                .expires_in
                .map(|seconds| now().saturating_add(seconds)),
            requires_reauth: false,
            blocked: false,
            explained: false,
            signed_in_by: previous.and_then(|previous| previous.signed_in_by.clone()),
            sign_in_id: previous.map_or_else(
                || Some(uuid::Uuid::new_v4().to_string()),
                |previous| previous.sign_in_id.clone(),
            ),
            // Set when it is saved (`save`).
            epoch: previous.map_or(0, |previous| previous.epoch),
        })
    }
}

impl Session {
    /// Saves `credentials` and publishes them, if the sign-in epoch is
    /// still `epoch` and, with `generation`, the attempt is still the
    /// current one: the only way the credentials are written, but for a
    /// sign-out (`end_here`) and a reset. A sign-in or hand-off moves the
    /// epoch on, and with `accept` forgets that the person signed out, in
    /// the same step; a renewal keeps it. Returns the epoch saved under.
    async fn save(
        &self,
        epoch: u64,
        generation: Option<u64>,
        mut credentials: Stored,
        write: Write,
    ) -> Result<u64> {
        let session = self.clone();
        tokio::task::spawn_blocking(move || {
            let _saving = session.0.saving.lock();
            let current = |inner: &Inner| {
                inner.epoch == epoch
                    && generation.is_none_or(|generation| inner.generation == generation)
            };
            // The attempt itself, not a renewal or a hand-off beside it.
            let attempt = generation.is_some() && matches!(write, Write::SignIn { .. });
            let (saved, accept) = match write {
                Write::Renewal => (epoch, false),
                Write::SignIn { accept } => (epoch + 1, accept),
            };
            {
                let mut inner = session.0.inner.lock();
                ensure!(current(&inner), "The {} changed meanwhile", session.what());
                let replacing = inner.unreadable.is_some();
                if attempt && let Some(pending) = &mut inner.pending {
                    pending.replacing = replacing;
                }
            }
            credentials.epoch = saved;
            session.write(Some(&credentials))?;
            #[cfg(test)]
            tokio::runtime::Handle::current().block_on(session.checkpoint("save:written"));
            let needs_undecline = {
                let inner = session.0.inner.lock();
                if !current(&inner) {
                    let kept = inner.credentials.clone();
                    drop(inner);
                    session.write(kept.as_ref())?;
                    bail!("The {} changed meanwhile", session.what());
                }
                accept && inner.declined
            };
            if needs_undecline
                && let Err(error) = crate::private_file::remove(
                    &session.declined_path(),
                    &format!("{} sign-out", session.label()),
                )
            {
                let kept = session.0.inner.lock().credentials.clone();
                let _ = session.write(kept.as_ref());
                return Err(error);
            }
            #[cfg(test)]
            if needs_undecline {
                tokio::runtime::Handle::current().block_on(session.checkpoint("save:undeclined"));
            }
            let mut inner = session.0.inner.lock();
            if !current(&inner) {
                let kept = inner.credentials.clone();
                let restore_declined = needs_undecline && inner.declined;
                let kept_epoch = inner.epoch;
                drop(inner);
                session.write(kept.as_ref())?;
                if restore_declined {
                    crate::private_file::write(
                        &session.declined_path(),
                        kept_epoch.to_string().as_bytes(),
                        &format!("{} sign-out", session.label()),
                    )?;
                }
                bail!("The {} changed meanwhile", session.what());
            }
            inner.epoch = saved;
            inner.credentials = Some(credentials);
            inner.unreadable = None;
            inner.error = None;
            if needs_undecline {
                inner.declined = false;
            }
            Ok(saved)
        })
        .await
        .context("Save the sign-in session")?
    }

    /// Where a test holds this session's work (`gate`); nothing otherwise.
    #[cfg(test)]
    async fn checkpoint(&self, name: &'static str) {
        // Once: the work that reaches it next passes.
        let gate = self.0.gates.lock().remove(name);
        if let Some(gate) = gate {
            gate.reached.notify_one();
            gate.release.notified().await;
        }
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_async)]
    async fn checkpoint(&self, _name: &'static str) {}

    /// Holds this session's work at `name` until the returned gate is
    /// released, for a test of what happens meanwhile.
    #[cfg(test)]
    pub(crate) fn gate(&self, name: &'static str) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        self.0.gates.lock().insert(name, gate.clone());
        gate
    }

    fn write(&self, credentials: Option<&Stored>) -> Result<()> {
        let label = format!("{} session", self.label());
        match credentials {
            Some(credentials) => {
                let bytes = serde_json::to_vec(credentials).context("Encode the session")?;
                crate::private_file::write(&self.0.path, &bytes, &label)
            }
            None => crate::private_file::remove(&self.0.path, &label),
        }
    }

    /// A refresh another request began has not ended in `refresh_wait`:
    /// the sign-in server is not answering it.
    fn refresh_stalled(&self) -> CredentialError {
        CredentialError::Unreachable {
            message: format!("Timed out waiting for the {} refresh", self.what()),
            url: origin(&self.0.config.lock().issuer),
        }
    }

    /// A current access token, refreshed first when it is about to expire
    /// or is the one a provider just `rejected`.
    async fn current(&self, rejected: Option<&str>) -> Result<SessionCredentials> {
        let (epoch, generation, current, config) = {
            let mut inner = self.0.inner.lock();
            ensure!(
                !inner.retired,
                "No sign-in named {:?} is configured",
                self.0.account
            );
            let current = inner.credentials.clone().ok_or_else(|| {
                let signed_out = || self.signed_out(crate::instance::own_command());
                anyhow!(inner.unreadable.clone().unwrap_or_else(signed_out))
            })?;
            let again = self.asks_again(&inner);
            ensure!(!current.requires_reauth || again, self.over(&current));
            if again {
                inner.asked_again = Some(Instant::now());
            }
            // A sign-in begun meanwhile wins over what is learned of the
            // ended session it replaces.
            let generation = again.then_some(inner.generation);
            let config = self.0.config.lock().clone();
            (inner.epoch, generation, current, config)
        };
        let expiring = current
            .expires_at
            .is_some_and(|at| at <= now().saturating_add(EXPIRY_MARGIN));
        if !expiring && !current.requires_reauth && rejected != Some(current.access_token.as_str())
        {
            return Ok(current.for_request());
        }
        let Some(refresh_token) = current.refresh_token.clone() else {
            self.require_reauth(epoch, generation, current).await;
            bail!(self.reauth());
        };
        // The refresh goes to the issuer and client the session belongs
        // to, whatever is configured now.
        let metadata = self.0.server(&config, &current.issuer, false).await?;
        let device = config.device(metadata.exchanges());
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
            ("client_id", current.client_id.as_str()),
        ];
        if let Some(device) = &device {
            form.push((DEVICE, device));
        }
        // A rotation whose answer was lost is asked again with the same
        // token: the server answers it with the same successor for a while.
        let timeout = self.refresh_timeout();
        let mut result = self
            .0
            .token_request(&metadata.token_endpoint, &form, Some(timeout))
            .await;
        for delay in self.refresh_retry_delays() {
            if !matches!(result, Err(TokenError::Transient(_)))
                || !self.0.inner.lock().is_current(epoch, generation)
            {
                break;
            }
            tokio::time::sleep(delay).await;
            if !self.0.inner.lock().is_current(epoch, generation) {
                break;
            }
            result = self
                .0
                .token_request(&metadata.token_endpoint, &form, Some(timeout))
                .await;
        }
        let stored = match result {
            Ok(tokens) => {
                self.0
                    .stored(&current.issuer, &current.client_id, tokens, Some(&current))?
            }
            Err(TokenError::Refused { page }) => {
                let blocked =
                    self.0
                        .blocked_at(&current.issuer, &current.client_id, page.as_deref());
                let ended = Stored {
                    blocked: blocked.is_some(),
                    ..current
                };
                let over = self.over(&ended);
                self.require_reauth(epoch, generation, ended).await;
                bail!(over);
            }
            Err(TokenError::Blocked(message)) => bail!(message),
            Err(TokenError::Transient(error)) => return Err(error.into()),
        };
        let request = stored.for_request();
        // Unsaved, the rotated token is asked for again on the next call,
        // which the server answers the same way for a while. Signed out
        // (or set up anew) meanwhile: the session it renewed ends at the
        // server with its newest refresh token, as the sign-out could not.
        let kept = self.save(epoch, generation, stored.clone(), Write::Renewal);
        if let Err(error) = kept.await {
            let generation = generation.unwrap_or_else(|| self.0.inner.lock().generation);
            if self.superseded(epoch, generation) {
                self.end(&config, stored).await;
            }
            return Err(error);
        }
        self.changed();
        self.retry_ends().await;
        Ok(request)
    }

    async fn require_reauth(&self, epoch: u64, generation: Option<u64>, mut current: Stored) {
        current.requires_reauth = true;
        let appeal = self.0.appeal_page(&current.issuer, &current.client_id);
        current.explained = appeal.is_some();
        current.epoch = epoch;
        let kept = self.save(epoch, generation, current.clone(), Write::Renewal);
        if let Err(error) = kept.await {
            warn!(account = %self.0.account, error = %format!("{error:#}"), "saving that a session ended failed");
            // Keep the reauth state in memory when the session has not been
            // superseded so an unwritable disk cannot cause invalid_grant loops.
            let mut inner = self.0.inner.lock();
            if inner.is_current(epoch, generation) {
                inner.credentials = Some(current);
                inner.unreadable = None;
                inner.error = None;
            }
        }
        self.changed();
    }
}

/// The server a sign-in URL is on, so every failure to reach it names one
/// place to probe, whichever of its URLs the request was for.
fn origin(url: &str) -> String {
    Url::parse(url).map_or_else(|_| url.to_owned(), |url| url.origin().ascii_serialization())
}

/// What a save of the credentials is (`Session::save`).
enum Write {
    /// A renewal, or the session's end at the server noted: the epoch
    /// stays.
    Renewal,
    /// A new session, signed in here or handed over by a linked host: the
    /// epoch moves on, and with `accept` the person's sign-out is
    /// forgotten.
    SignIn { accept: bool },
}

/// An attempt `Session::start` reserved and has not yet handed to its login
/// task: dropped while armed, it ends that attempt. `end_attempt` is scoped to
/// the generation, so it never ends a newer one.
struct Reserved<'a> {
    session: &'a Session,
    generation: u64,
    armed: bool,
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.session.end_attempt(self.generation);
        }
    }
}

/// A session nothing here keeps that its server could not be told to end
/// yet, with the configuration of the server that issued it (`Inner::unended`).
struct Unended {
    config: SignInConfig,
    credentials: Stored,
}

/// The server offers no way to end a session (no revocation endpoint): it
/// ends when it goes unused.
#[derive(Debug)]
struct NoRevocation(String);

impl std::fmt::Display for NoRevocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} offers no way to end a session", self.0)
    }
}

impl std::error::Error for NoRevocation {}

impl From<&Grant> for Stored {
    fn from(grant: &Grant) -> Self {
        Self {
            issuer: grant.issuer.clone(),
            client_id: grant.client_id.clone(),
            access_token: grant.access_token.expose().to_owned(),
            refresh_token: grant
                .refresh_token
                .as_ref()
                .map(|token| token.expose().to_owned()),
            expires_at: None,
            requires_reauth: false,
            blocked: false,
            explained: false,
            signed_in_by: None,
            sign_in_id: None,
            epoch: 0,
        }
    }
}

impl Stored {
    fn for_request(&self) -> SessionCredentials {
        SessionCredentials {
            access_token: self.access_token.clone(),
            headers: Vec::new(),
        }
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
                session.refresh_wait(),
                Arc::clone(&session.0.refresh).lock_owned(),
            )
            .await
            .map_err(|_| session.refresh_stalled())?;
            // On its own task, so a caller that gives up does not abandon a
            // rotation half done.
            tokio::spawn(async move {
                let result = session.current(rejected.as_deref()).await;
                drop(refresh);
                result
            })
            .await
            .context("The sign-in refresh task failed")?
        })
    }

    /// Only a rejection that names the token (RFC 6750 `invalid_token`) is
    /// worth one refresh; any other refusal stands.
    fn rejected(&self, status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> bool {
        status == reqwest::StatusCode::UNAUTHORIZED
            && headers
                .get_all(reqwest::header::WWW_AUTHENTICATE)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .any(invalid_token)
    }
}

/// Whether a `WWW-Authenticate` value is a Bearer challenge with
/// `error="invalid_token"`.
fn invalid_token(challenge: &str) -> bool {
    let challenge = challenge.trim();
    let Some((scheme, parameters)) = challenge.split_once(char::is_whitespace) else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer")
        && parameters.split(',').any(|parameter| {
            parameter.split_once('=').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("error")
                    && value.trim().trim_matches('"') == "invalid_token"
            })
        })
}

/// The sign-in state a Tab suggestion pins an OAuth session to: its epoch,
/// issuer, client id, and sign-in id. A token renewal keeps all four; a
/// sign-out, a new sign-in or hand-off, retiring the account, or changing
/// its server moves `epoch` on, so a pinned credential fails instead of
/// sending under another session or account.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PreviewSession {
    epoch: u64,
    issuer: String,
    client_id: String,
    sign_in_id: Option<String>,
}

impl PreviewSession {
    fn identity(&self) -> Option<String> {
        serde_json::to_string(&(
            self.epoch,
            &self.issuer,
            &self.client_id,
            self.sign_in_id.as_deref(),
        ))
        .ok()
    }
}

/// An OAuth session pinned to the sign-in it was taken from. It hands out
/// credentials only while that sign-in is still active and ready, so a
/// request that waits on a refresh while the user signs out or into another
/// account fails instead of sending the conversation under the new one.
struct PinnedAuth {
    session: Arc<Session>,
    expected: PreviewSession,
}

impl Session {
    fn preview_session(&self) -> Option<PreviewSession> {
        let inner = self.0.inner.lock();
        if inner.retired || inner.pending.is_some() {
            return None;
        }
        let credentials = inner.credentials.as_ref()?;
        if credentials.requires_reauth {
            return None;
        }
        Some(PreviewSession {
            epoch: inner.epoch,
            issuer: credentials.issuer.clone(),
            client_id: credentials.client_id.clone(),
            sign_in_id: credentials.sign_in_id.clone(),
        })
    }
}

impl SessionAuth for PinnedAuth {
    fn credentials<'a>(
        &'a self,
        rejected: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionCredentials>> + Send + 'a>> {
        let session = (*self.session).clone();
        let expected = self.expected.clone();
        let rejected = rejected.map(str::to_owned);
        Box::pin(async move {
            let refresh = tokio::time::timeout(
                session.refresh_wait(),
                Arc::clone(&session.0.refresh).lock_owned(),
            )
            .await
            .map_err(|_| session.refresh_stalled())?;
            // On its own task, so a caller that gives up does not abandon a
            // rotation half done.
            tokio::spawn(async move {
                let result = async {
                    ensure!(
                        session.preview_session().as_ref() == Some(&expected),
                        "{} changed",
                        session.what()
                    );
                    let credentials = session.current(rejected.as_deref()).await?;
                    ensure!(
                        session.preview_session().as_ref() == Some(&expected),
                        "{} changed",
                        session.what()
                    );
                    Ok(credentials)
                }
                .await;
                drop(refresh);
                result
            })
            .await
            .context("The sign-in refresh task failed")?
        })
    }

    fn rejected(&self, status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> bool {
        self.session.rejected(status, headers)
    }

    fn conversation_headers(&self, key: &str) -> Vec<(String, String)> {
        self.session.conversation_headers(key)
    }
}

impl Account for Session {
    fn sign_in(&self) -> u64 {
        self.epoch()
    }

    fn ready(&self) -> bool {
        !self.retired() && self.status().ready
    }

    fn signed_in(&self) -> bool {
        !self.retired() && self.status().signed_in
    }

    fn readiness(&self) -> crate::providers::Readiness {
        use crate::providers::Readiness;
        let inner = self.0.inner.lock();
        if inner.retired {
            return Readiness::SignedOut;
        }
        if inner.pending.is_some() {
            return Readiness::Pending;
        }
        match &inner.credentials {
            None if inner.unreadable.is_some() => Readiness::RequiresReauth,
            None => Readiness::SignedOut,
            Some(current) if !current.requires_reauth => Readiness::Ready,
            Some(ended) => self
                .appeal(ended)
                .map_or(Readiness::RequiresReauth, Readiness::Blocked),
        }
    }

    fn label(&self) -> String {
        Session::label(self)
    }

    fn shell_name(&self) -> Option<&str> {
        Some(&self.0.account)
    }

    // Only for a session that ended before an update: the server's answer is
    // kept, so it is asked once.
    fn try_recover(&self, _explicit: bool) -> futures_util::future::BoxFuture<'_, Result<bool>> {
        Box::pin(async {
            let again = self.asks_again(&self.0.inner.lock());
            if again {
                SessionAuth::credentials(self, None).await?;
            }
            Ok(again)
        })
    }

    fn pins(&self) -> bool {
        true
    }

    // Pinned to the sign-in's epoch, server, and sign-in id (`PinnedAuth`):
    // a token renewal keeps all of them; a sign-out, a new sign-in, retiring,
    // or changing the server moves the epoch, and the pinned credential fails.
    fn pinned(self: Arc<Self>) -> Option<(Arc<dyn SessionAuth>, String)> {
        let expected = self.preview_session()?;
        let identity = expected.identity()?;
        Some((
            Arc::new(PinnedAuth {
                session: self,
                expected,
            }),
            identity,
        ))
    }

    fn identity(&self) -> Option<String> {
        self.preview_session()?.identity()
    }
}

impl Session {
    pub(crate) fn source_revision(&self) -> crate::providers::SourceRevision {
        let inner = self.0.inner.lock();
        let unreadable = !inner.retired && inner.unreadable.is_some();
        let signed_in = unreadable || (!inner.retired && inner.credentials.is_some());
        let requires_reauth = unreadable
            || !inner.retired
                && inner
                    .credentials
                    .as_ref()
                    .is_some_and(|credentials| credentials.requires_reauth);
        let blocked = requires_reauth
            && inner
                .credentials
                .as_ref()
                .is_some_and(|ended| self.appeal(ended).is_some());
        crate::providers::SourceRevision {
            generation: inner.epoch,
            signed_in,
            requires_reauth,
            blocked,
            account_id: None,
        }
    }
}

/// Every configured sign-in's session, by account.
pub struct SignIns {
    root: PathBuf,
    accounts: Accounts,
    sessions: Mutex<BTreeMap<String, Session>>,
    /// Configured accounts of a vendor sign-in this build leaves out
    /// (`left_out`), with why.
    left_out: Mutex<BTreeMap<String, String>>,
    /// Sign-ins with a code to accounts not set up here, by account. Locked
    /// after `sessions` when both are held.
    staged: Mutex<BTreeMap<String, staged::Staged>>,
    /// The model each account's newest sign-in with a code recorded as the
    /// default, where nobody had chosen one (`staged::keep_default`), and
    /// whether that sign-in finished: until one does, the next asks too.
    kept: Mutex<BTreeMap<String, (String, bool)>>,
    notify: Mutex<Option<Notify>>,
}

impl SignIns {
    pub fn new(root: &Path, accounts: Accounts) -> Self {
        Self {
            root: root.to_owned(),
            accounts,
            sessions: Mutex::new(BTreeMap::new()),
            left_out: Mutex::new(BTreeMap::new()),
            staged: Mutex::new(BTreeMap::new()),
            kept: Mutex::default(),
            notify: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn replace_for_test(&self, account: &str, session: Session) {
        self.sessions.lock().insert(account.to_owned(), session);
    }

    pub(crate) fn source_revisions(&self) -> Vec<(String, crate::providers::SourceRevision)> {
        self.sessions
            .lock()
            .iter()
            .map(|(account, session)| (account.clone(), session.source_revision()))
            .collect()
    }

    /// Calls `notify` with the account whenever a sign-in's status changes.
    pub fn set_notify(&self, notify: Notify) {
        for session in self.sessions.lock().values() {
            session.set_notify(notify.clone());
        }
        *self.notify.lock() = Some(notify);
    }

    /// Holds one session for each configured sign-in. A session stays the
    /// account's for the life of the process, so its refreshes and saves
    /// stay one at a time: a changed sign-in reconfigures it in place, and
    /// a removed one retires it (its file stays until it is signed out of).
    /// A vendor sign-in this build leaves out (`left_out`) is not opened:
    /// its account says why, wherever it is used.
    pub fn configure(&self, configured: &BTreeMap<String, SignInConfig>) {
        let mut notify_after = Vec::new();
        {
            let mut sessions = self.sessions.lock();
            let mut left_out = self.left_out.lock();
            let leaving: BTreeMap<String, String> = configured
                .iter()
                .filter_map(|(account, config)| {
                    Some((account.clone(), left_out_reason(self::left_out(config)?)))
                })
                .collect();
            for account in left_out.keys() {
                if !leaving.contains_key(account) {
                    self.accounts.forget_left_out(account);
                }
            }
            for (account, session) in sessions.iter() {
                if (!configured.contains_key(account) || leaving.contains_key(account))
                    && !session.retired()
                {
                    session.retire_quiet();
                    self.accounts.unregister(account);
                    notify_after.push(session.clone());
                }
            }
            for (account, reason) in &leaving {
                self.accounts.leave_out(account, reason.clone());
            }
            *left_out = leaving;
            for (account, config) in configured {
                if left_out.contains_key(account) {
                    continue;
                }
                if let Some(session) = sessions.get(account) {
                    if session.config() != *config || session.retired() {
                        session.reconfigure_quiet(config.clone());
                        self.staged_at(account, session.epoch());
                        self.accounts.register(account, Arc::new(session.clone()));
                        notify_after.push(session.clone());
                    }
                    continue;
                }
                match Session::open(&self.root, account, config.clone()) {
                    Ok(session) => {
                        if let Some(notify) = self.notify.lock().clone() {
                            session.set_notify(notify);
                        }
                        self.staged_at(account, session.epoch());
                        self.accounts.register(account, Arc::new(session.clone()));
                        sessions.insert(account.clone(), session);
                    }
                    Err(error) => {
                        warn!(%account, error = %format!("{error:#}"), "opening a sign-in failed");
                    }
                }
            }
        }
        // Emit change notifications only after releasing `sessions` and
        // `left_out` locks and updating `self.accounts`, so listeners never
        // deadlock or observe stale registrations.
        for session in notify_after {
            session.changed();
        }
    }

    /// `account`'s status, or why this build cannot sign in to it: its
    /// session's, or that of a sign-in with a code before it has one
    /// (`staged`).
    pub fn status(&self, account: &str) -> Result<Status> {
        if let Some(reason) = self.left_out.lock().get(account) {
            return Ok(Status {
                unavailable: Some(reason.clone()),
                ..Status::default()
            });
        }
        match (self.get(account), self.staged_status(account)) {
            (_, Some((status, true))) | (Err(_), Some((status, false))) => Ok(status),
            (session, staged) => {
                let status = session?.status();
                let staged = staged.and_then(|(status, _)| status.error);
                Ok(Status {
                    attempt_error: staged.or_else(|| status.attempt_error.clone()),
                    ..status
                })
            }
        }
    }

    /// For a full reset (`local_history::revoke_sign_ins`): revokes every
    /// saved grant at its issuer, as [`Session::sign_out`] revokes it,
    /// removing nothing (the reset removes the files, `reset_fs`). Each
    /// grant is revoked by what it is, not by its account's name: those the
    /// configured sessions hold, retired ones included, and every saved one
    /// they do not hold (its account no longer configured, or configured
    /// for another issuer or client), revoked with the issuer and client it
    /// saved. Saved grants are read only from this data directory's own
    /// `sign-ins` folder, never through a link. One that fails is warned of.
    #[deny(clippy::disallowed_methods)]
    pub async fn revoke_all_for_reset(&self) {
        self.staged.lock().clear();
        let configured: Vec<(String, Session)> = self
            .sessions
            .lock()
            .iter()
            .map(|(account, session)| (account.clone(), session.clone()))
            .collect();
        let mut saved: Vec<(String, Session)> = Vec::new();
        let directory = self.root.join("sign-ins");
        let own = std::fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir());
        if own {
            for entry in std::fs::read_dir(&directory)
                .into_iter()
                .flatten()
                .flatten()
            {
                let path = entry.path();
                let Some(account) = path.file_stem().and_then(|stem| stem.to_str()).filter(|_| {
                    path.extension()
                        .is_some_and(|extension| extension == "json")
                }) else {
                    continue;
                };
                let grant = crate::saved_session::read(&path, "saved sign-in")
                    .ok()
                    .flatten()
                    .and_then(|bytes| serde_json::from_slice::<Stored>(&bytes).ok());
                let Some(grant) = grant else {
                    continue;
                };
                // The configured session for the same issuer and client, whose
                // endpoints revoke it; it holds the grant only if it holds
                // credentials (a sign-out that could not remove its file
                // holds none, and the grant is still revoked here).
                let matching = configured.iter().find(|(name, session)| {
                    let config = session.config();
                    name == account
                        && config.issuer == grant.issuer
                        && config.client_id == grant.client_id
                });
                if matching.is_some_and(|(_, session)| session.holds_credentials()) {
                    continue;
                }
                let config = match matching {
                    Some((_, session)) => session.config(),
                    None => SignInConfig {
                        issuer: grant.issuer,
                        client_id: grant.client_id,
                        ..SignInConfig::default()
                    },
                };
                match Session::open(&self.root, account, config) {
                    Ok(session) => saved.push((account.to_owned(), session)),
                    Err(error) => {
                        warn!(%account, error = %format!("{error:#}"), "opening a saved sign-in for a full reset failed");
                    }
                }
            }
        }
        // The copies of the store River Pilot set aside (when the Mac app's store
        // was copied in, or a snapshot restored) hold grants of their own,
        // which the reset removes with them: revoked too, with what they
        // saved, read only from folders of the data directory's own.
        for entry in std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            let copy = entry.path();
            if !(name.starts_with("before-mac-move-") || name.starts_with("replaced-"))
                || !std::fs::symlink_metadata(&copy).is_ok_and(|metadata| metadata.is_dir())
                || !std::fs::symlink_metadata(copy.join("sign-ins"))
                    .is_ok_and(|metadata| metadata.is_dir())
            {
                continue;
            }
            for grant in std::fs::read_dir(copy.join("sign-ins"))
                .into_iter()
                .flatten()
                .flatten()
            {
                let path = grant.path();
                let Some(account) = path.file_stem().and_then(|stem| stem.to_str()).filter(|_| {
                    path.extension()
                        .is_some_and(|extension| extension == "json")
                }) else {
                    continue;
                };
                let Some(saved_grant) = crate::saved_session::read(&path, "saved sign-in")
                    .ok()
                    .flatten()
                    .and_then(|bytes| serde_json::from_slice::<Stored>(&bytes).ok())
                else {
                    continue;
                };
                let config = SignInConfig {
                    issuer: saved_grant.issuer,
                    client_id: saved_grant.client_id,
                    ..SignInConfig::default()
                };
                match Session::open(&copy, account, config) {
                    Ok(session) => saved.push((account.to_owned(), session)),
                    Err(error) => {
                        warn!(%account, error = %format!("{error:#}"), "opening a set-aside sign-in for a full reset failed");
                    }
                }
            }
        }
        for (account, session) in saved.into_iter().chain(configured) {
            if let Err(error) = session.revoke_for_reset().await {
                warn!(%account, error = %format!("{error:#}"), "revoking a sign-in for a full reset failed");
            }
        }
    }

    /// Every configured sign-in's session, by account.
    pub fn sessions(&self) -> Vec<(String, Session)> {
        self.sessions
            .lock()
            .iter()
            .filter(|(_, session)| !session.retired())
            .map(|(account, session)| (account.clone(), session.clone()))
            .collect()
    }

    pub fn get(&self, account: &str) -> Result<Session> {
        if let Some(reason) = self.left_out.lock().get(account) {
            bail!("{reason}");
        }
        self.sessions
            .lock()
            .get(account)
            .filter(|session| !session.retired())
            .cloned()
            .with_context(|| format!("No sign-in named {account:?} is configured"))
    }
}

/// The desktop's side of one account's relayed sign-ins: one loopback
/// callback listener at a time, released before the next attempt binds its
/// own. Each `bind` starts an attempt; `cancel` ends the current one, even
/// between its `bind` and its `start`.
#[derive(Default)]
pub struct Relay {
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    attempt: std::sync::atomic::AtomicU64,
}

/// Loopback listeners bound for one relay attempt.
pub struct Bound {
    listener: crate::loopback::Listener,
    attempt: u64,
}

impl Bound {
    /// The port the browser's answer is to come to.
    pub fn port(&self) -> Result<u16> {
        self.listener.port()
    }
}

impl Relay {
    /// Ends any earlier attempt and binds a loopback listener on a free
    /// port for the next one.
    pub async fn bind(&self, what: &str) -> Result<Bound> {
        self.cancel().await;
        let attempt = self.attempt.load(std::sync::atomic::Ordering::SeqCst);
        Ok(Bound {
            listener: crate::loopback::Listener::bind(what)?,
            attempt,
        })
    }

    /// Waits up to `deadline` on `bound` for the browser's answer to the
    /// attempt `authorize_url` starts, then hands `deliver` its state and
    /// the answer or the failure. An attempt cancelled since it was bound
    /// does not start.
    pub async fn start<F, Fut>(
        &self,
        bound: Bound,
        authorize_url: &str,
        deadline: Duration,
        what: String,
        deliver: F,
    ) -> Result<()>
    where
        F: FnOnce(String, Result<Callback>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let url = Url::parse(authorize_url).context("The sign-in URL is invalid")?;
        let parameter = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
                .with_context(|| format!("The sign-in URL has no {name}"))
        };
        let state = parameter("state")?;
        let redirect =
            Url::parse(&parameter("redirect_uri")?).context("The sign-in redirect is invalid")?;
        let Bound { listener, attempt } = bound;
        ensure!(
            redirect.scheme() == "http"
                && matches!(redirect.host_str(), Some("127.0.0.1" | "localhost"))
                && redirect.path().len() > 1
                && redirect.port() == Some(listener.port()?),
            "The sign-in redirect must be this desktop's loopback callback"
        );
        let path = redirect.path().to_owned();
        let mut task = self.task.lock().await;
        ensure!(
            self.attempt.load(std::sync::atomic::Ordering::SeqCst) == attempt,
            "This sign-in was cancelled"
        );
        if let Some(previous) = task.take() {
            previous.abort();
            let _ = previous.await;
        }
        *task = Some(tokio::spawn(async move {
            let callback = tokio::time::timeout(deadline, listener.receive(&path, &state, &what))
                .await
                .unwrap_or_else(|_| Err(anyhow!("{what} timed out. Try again.")));
            deliver(state, callback).await;
        }));
        Ok(())
    }

    /// Ends the current attempt and releases its listener.
    pub async fn cancel(&self) {
        let mut task = self.task.lock().await;
        self.attempt
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(task) = task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

/// The desktop's relays, one per account, so one account's sign-in never
/// ends another's.
#[derive(Default)]
pub struct Relays(Mutex<BTreeMap<String, Arc<Relay>>>);

impl Relays {
    pub fn get(&self, account: &str) -> Arc<Relay> {
        self.0.lock().entry(account.to_owned()).or_default().clone()
    }
}

/// `account`'s saved session at `path`, when it was saved for `config`'s
/// issuer and client, and why it was not used when it could not be read.
/// The epoch the person signed out at, from the `declined` file at
/// `path`, or none when they have not signed out (or have signed in since).
/// The saved session, why it cannot be read, and the epoch of the person's
/// sign-out here, if any. A sign-out that stopped between recording itself and
/// removing the session still wins: a session saved before it is not used.
fn load_current(
    path: &Path,
    account: &str,
    config: &SignInConfig,
) -> (Option<Stored>, Option<String>, Option<u64>) {
    let (mut credentials, unreadable) = load(path, account, config);
    let declined = declined_epoch(&path.with_extension("declined"), config.label(account));
    // Signed out since: what a sign-out left behind asks for nothing.
    let unreadable = unreadable.filter(|_| declined.is_none());
    if let (Some(declined), Some(saved)) = (declined, credentials.as_ref())
        && saved.epoch <= declined
    {
        credentials = None;
    }
    (credentials, unreadable, declined)
}

/// The highest epoch given out before (`Inner::reported`); an unreadable
/// one is taken as high, the safe side.
fn epoch_mark(path: &Path, label: &str) -> u64 {
    match crate::private_file::read(path, &format!("{label} sign-in epoch")) {
        Ok(Some(bytes)) => std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(u64::MAX / 2),
        Ok(None) => 0,
        Err(_) => u64::MAX / 2,
    }
}

fn declined_epoch(path: &Path, label: &str) -> Option<u64> {
    match crate::private_file::read(path, &format!("{label} sign-out")) {
        Ok(Some(bytes)) => Some(
            std::str::from_utf8(&bytes)
                .ok()
                .and_then(|text| text.trim().parse().ok())
                .unwrap_or(0),
        ),
        Ok(None) => None,
        // Unreadable: taken as signed out, the safe side.
        Err(_) => Some(u64::MAX / 2),
    }
}

fn load(path: &Path, account: &str, config: &SignInConfig) -> (Option<Stored>, Option<String>) {
    let label = format!("{} session", config.label(account));
    let unreadable = |reason: &str| {
        warn!(%account, reason, "reading a saved sign-in failed");
        let said = format!("The saved {label} could not be read. Sign in again.");
        (None, Some(said))
    };
    match crate::saved_session::read(path, &label) {
        Ok(Some(bytes)) => match serde_json::from_slice::<Stored>(&bytes) {
            Ok(mut stored)
                if stored.issuer == config.issuer
                    && stored.client_id == config.client_id
                    && !stored.access_token.is_empty() =>
            {
                // A session saved before sign-ins were named gets its name
                // now, kept, so it stays the same across restarts.
                if stored.sign_in_id.is_none() {
                    stored.sign_in_id = Some(uuid::Uuid::new_v4().to_string());
                    if let Ok(bytes) = serde_json::to_vec(&stored)
                        && let Err(error) = crate::private_file::write(path, &bytes, &label)
                    {
                        warn!(error = %format!("{error:#}"), "naming a saved sign-in failed");
                    }
                }
                (Some(stored), None)
            }
            Ok(_) => (None, None),
            Err(_) => unreadable("it holds no session"),
        },
        Ok(None) => (None, None),
        Err(error) => unreadable(&format!("{error:#}")),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
#[path = "oauth_tests.rs"]
pub(crate) mod tests;
