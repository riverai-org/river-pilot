//! How a request to a provider is authenticated: the scheme that carries a
//! secret (`AuthScheme`), where the secret comes from (`Credential`), and
//! `Authorizer`, which every wire client sends through so a session
//! credential is refreshed once when the provider rejects it.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::responses::RequestError;

/// Where a provider's requests go and how they authenticate.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Endpoint {
    pub base_url: String,
    pub auth: AuthScheme,
    pub credential: Credential,
}

impl Endpoint {
    /// Only the canonical HTTPS API. In particular, a proxy or a lookalike
    /// host must never receive app attribution or signed reasoning blocks.
    pub fn is_open_router(&self) -> bool {
        self.base_url.trim_end_matches('/') == "https://openrouter.ai/api/v1"
    }

    /// `path` under the base URL.
    pub fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base_url.trim_end_matches('/'), path)
    }
}

/// The header a credential travels in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub enum AuthScheme {
    /// `Authorization: Bearer <secret>`.
    #[default]
    #[serde(rename = "bearer")]
    Bearer,
    /// `x-api-key: <secret>`.
    #[serde(rename = "x-api-key")]
    ApiKey,
    /// `x-goog-api-key: <secret>`.
    #[serde(rename = "x-goog-api-key")]
    GoogApiKey,
}

/// Where a provider's secret comes from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Credential {
    /// No secret: a local server, or a gateway that knows its callers some
    /// other way.
    None,
    /// The value of an environment variable in the process that launched
    /// River Pilot.
    Env(String),
    /// A key read from a file on every request, for credentials the host
    /// rotates in place such as a Kubernetes service-account token.
    File(String),
    /// A key stored in the settings.
    Token(String),
    /// The access token of a signed-in account, from its sign-in driver.
    Session(String),
}

impl std::fmt::Display for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Env(name) => write!(f, "env:{name}"),
            Self::File(path) => write!(f, "file:{path}"),
            Self::Token(token) => write!(f, "token:{token}"),
            Self::Session(account) => write!(f, "session:{account}"),
        }
    }
}

impl std::str::FromStr for Credential {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        if text == "none" {
            return Ok(Self::None);
        }
        let (kind, value) = text.split_once(':').ok_or_else(Self::syntax)?;
        let value = value.trim().to_owned();
        if value.is_empty() {
            return Err(Self::syntax());
        }
        match kind {
            "env" => Ok(Self::Env(value)),
            "file" => Ok(Self::File(value)),
            "token" => Ok(Self::Token(value)),
            "session" => Ok(Self::Session(value)),
            _ => Err(Self::syntax()),
        }
    }
}

impl Credential {
    fn syntax() -> String {
        "invalid credential, expected `none`, `env:<VAR>`, `file:<path>`, `token:<key>`, or `session:<account>`"
            .to_owned()
    }

    /// The credential without any secret, safe to record and show.
    pub fn label(&self) -> String {
        match self {
            Self::Token(_) => "token".to_owned(),
            Self::None | Self::Env(_) | Self::File(_) | Self::Session(_) => self.to_string(),
        }
    }

    /// The secret a key credential names now; `None` for no credential. A
    /// session's token comes from its driver, not from here.
    pub fn key(&self) -> Result<Option<String>> {
        match self {
            Self::None => Ok(None),
            Self::Token(token) => Ok(Some(token.clone())),
            Self::Env(name) => std::env::var(name).map(Some).with_context(|| {
                format!("{name} is not set in the environment that launched River Pilot")
            }),
            Self::File(path) => {
                let key = std::fs::read_to_string(path)
                    .with_context(|| format!("reading the API key from {path}"))?;
                let key = key.trim();
                ensure!(!key.is_empty(), "the API key file {path} is empty");
                Ok(Some(key.to_owned()))
            }
            Self::Session(account) => {
                bail!("the {account} account is not available to this request")
            }
        }
    }
}

impl Serialize for Credential {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Credential {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// An access token from a sign-in driver, and any headers its provider
/// wants beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionCredentials {
    pub access_token: String,
    pub headers: Vec<(String, String)>,
}

/// Why a signed-in account has no token to give now though its session still
/// stands, so the request waiting for it is retried as one its own endpoint
/// failed would be. `SessionAuth::credentials` returns it inside its error;
/// any other error is final.
#[derive(Clone, Debug)]
pub enum CredentialError {
    /// The sign-in server at `url` never answered.
    Unreachable { message: String, url: String },
    /// The sign-in server answered without renewing the token.
    Unavailable { message: String },
}

impl std::fmt::Display for CredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable { message, .. } | Self::Unavailable { message } => {
                write!(f, "{message}")
            }
        }
    }
}

impl std::error::Error for CredentialError {}

/// A credential that could not be had, as the failure of the request it was
/// for. An outage names the sign-in server, so recovery waits for that
/// server and not for an endpoint that may be answering all along. Nothing
/// reached the provider, so waiting out the outage repeats no request.
fn without_credential(error: anyhow::Error) -> RequestError {
    let message = format!("{error:#}");
    match error.downcast_ref::<CredentialError>() {
        Some(CredentialError::Unreachable { url, .. }) => RequestError::Unreachable {
            message,
            base_url: url.clone(),
            after: None,
            unavailable: false,
        },
        Some(CredentialError::Unavailable { .. }) => RequestError::Retryable {
            message,
            after: None,
        },
        None => RequestError::Terminal(message),
    }
}

/// A signed-in account that hands out access tokens.
pub trait SessionAuth: Send + Sync {
    /// A current access token. `rejected` is one a provider just refused:
    /// the driver refreshes unless it already holds a newer one, so the
    /// providers sharing an account share one refresh.
    fn credentials<'a>(
        &'a self,
        rejected: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionCredentials>> + Send + 'a>>;

    /// Optional service advice on the final response. Unlike a header policy,
    /// this cannot reject, consume, or retry the request.
    fn observe_response(&self, _url: &reqwest::Url, _headers: &reqwest::header::HeaderMap) {}

    /// Whether a refused response says the access token itself was
    /// rejected, so one refresh and retry may succeed.
    fn rejected(&self, status: reqwest::StatusCode, _headers: &reqwest::header::HeaderMap) -> bool {
        status == reqwest::StatusCode::UNAUTHORIZED
    }

    /// Headers that send one conversation's requests to where its prompt
    /// cache is, for a backend that routes a conversation by header rather
    /// than by the body's `prompt_cache_key`. `key` is that cache key: the
    /// thread's id.
    fn conversation_headers(&self, _key: &str) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// Applies an endpoint's credential to requests.
#[derive(Clone)]
pub struct Authorizer {
    endpoint: Endpoint,
    session: Option<Arc<dyn SessionAuth>>,
    header_policy: crate::responses::HeaderPolicy,
    preflight: Option<crate::responses::Preflight>,
}

/// The secret one attempt sends.
enum Secret {
    None,
    Key(String),
    Session(SessionCredentials),
}

/// An HTTP response from [`Authorizer`], paired with when its winning HTTP
/// send started (after credential resolution and any 401 refresh).
pub struct SentResponse {
    pub response: reqwest::Response,
    pub sent_at: SystemTime,
}

impl Authorizer {
    /// An authorizer for `endpoint`. A session credential needs HTTPS, except
    /// for a loopback test server.
    pub fn new(endpoint: Endpoint) -> Result<Self> {
        if matches!(endpoint.credential, Credential::Session(_)) {
            let url = reqwest::Url::parse(&endpoint.base_url)
                .with_context(|| format!("invalid endpoint URL {}", endpoint.base_url))?;
            let loopback = url.host_str().is_some_and(|host| {
                host == "localhost"
                    || host
                        .trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|address| address.is_loopback())
            });
            if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
                bail!(
                    "a signed-in account's endpoint requires HTTPS, except for loopback HTTP test servers"
                );
            }
        }
        Ok(Self {
            endpoint,
            session: None,
            header_policy: crate::responses::HeaderPolicy::default(),
            preflight: None,
        })
    }

    pub fn with_session(mut self, session: Option<Arc<dyn SessionAuth>>) -> Self {
        self.session = session;
        self
    }

    /// Attaches a response-header verification policy enforced on every raw
    /// HTTP response before session refresh/retry or body consumption.
    pub fn with_header_policy(mut self, policy: crate::responses::HeaderPolicy) -> Self {
        self.header_policy = policy;
        self
    }

    /// Attaches a pre-attempt guard evaluated right before every HTTP attempt
    /// (including retries and session refreshes).
    pub fn with_preflight(mut self, preflight: Option<crate::responses::Preflight>) -> Self {
        self.preflight = preflight;
        self
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The headers the signed-in account routes the conversation cached
    /// under `key` by (`SessionAuth::conversation_headers`); none for any
    /// other credential.
    pub fn conversation_headers(&self, key: &str) -> Vec<(String, String)> {
        match self.session() {
            Ok(Some(session)) => session.conversation_headers(key),
            _ => Vec::new(),
        }
    }

    fn session(&self) -> Result<Option<&Arc<dyn SessionAuth>>> {
        match &self.endpoint.credential {
            Credential::Session(account) => self
                .session
                .as_ref()
                .map(Some)
                .with_context(|| format!("Sign in to {account} to use this provider")),
            _ => Ok(None),
        }
    }

    async fn secret(&self, rejected: Option<&str>) -> Result<Secret> {
        Ok(match self.session()? {
            Some(session) => Secret::Session(session.credentials(rejected).await?),
            None => match self.endpoint.credential.key()? {
                Some(key) => Secret::Key(key),
                None => Secret::None,
            },
        })
    }

    fn apply(&self, request: reqwest::RequestBuilder, secret: &Secret) -> reqwest::RequestBuilder {
        let request = match crate::responses::retry_mark() {
            Some(mark) => request.header(crate::responses::RETRY_HEADER, mark),
            None => request,
        };
        let (token, headers) = match secret {
            Secret::None => return request,
            Secret::Key(key) => (key.as_str(), &[][..]),
            Secret::Session(credentials) => {
                (credentials.access_token.as_str(), &credentials.headers[..])
            }
        };
        let mut request = match self.endpoint.auth {
            AuthScheme::Bearer => request.bearer_auth(token),
            AuthScheme::ApiKey => request.header("x-api-key", token),
            AuthScheme::GoogApiKey => request.header("x-goog-api-key", token),
        };
        for (name, value) in headers {
            request = request.header(name, value);
        }
        request
    }

    /// Sends the request `build` makes with the credential applied. A
    /// session's rejected access token is refreshed and the request sent
    /// once more. `what` names the request in errors. When `resends` is given,
    /// each rejected-token resend increments it.
    pub async fn send(
        &self,
        what: &str,
        build: impl Fn() -> reqwest::RequestBuilder,
        resends: Option<&AtomicU32>,
    ) -> Result<SentResponse, RequestError> {
        self.send_described(
            build,
            |error| format!("request to {what} failed: {error}"),
            resends,
        )
        .await
    }

    /// `send`, with `describe` wording a request that could not be sent in
    /// place of `send`'s "request to {what} failed": a caller that knows more
    /// about its request, such as how much of its body went out, says so. The
    /// error is classified as `send`'s is.
    pub async fn send_described(
        &self,
        build: impl Fn() -> reqwest::RequestBuilder,
        describe: impl Fn(&reqwest::Error) -> String,
        resends: Option<&AtomicU32>,
    ) -> Result<SentResponse, RequestError> {
        let mut secret = self.secret(None).await.map_err(without_credential)?;
        let mut refreshed = false;
        loop {
            if let Some(preflight) = &self.preflight {
                preflight()?;
            }
            let sent_at = SystemTime::now();
            let response = self.apply(build(), &secret).send().await.map_err(|error| {
                let message = describe(&error);
                RequestError::from_send(error, message, &self.endpoint.base_url)
            })?;
            self.header_policy.verify_response(response.headers())?;
            if !refreshed
                && let (Secret::Session(current), Some(session)) =
                    (&secret, self.session().ok().flatten())
                && session.rejected(response.status(), response.headers())
            {
                let rejected = current.access_token.clone();
                secret = self.secret(Some(&rejected)).await.map_err(|error| {
                    without_credential(error.context("refreshing a rejected sign-in"))
                })?;
                refreshed = true;
                if let Some(resends) = resends {
                    resends.fetch_add(1, Ordering::Relaxed);
                }
                continue;
            }
            // Only the answer this call returns tells an outage's probe the
            // service is back: a 401 refreshed above is not one.
            crate::responses::observe_answer(response.status());
            if let Some(session) = &self.session {
                session.observe_response(response.url(), response.headers());
            }
            return Ok(SentResponse { response, sent_at });
        }
    }

    /// Sends the request `build` makes once, with the current credential:
    /// a rejected credential is neither refreshed nor sent again, so a
    /// one-shot request, such as a next-message preview, is answered at
    /// once. (A credential's own driver may still renew a token about to
    /// expire as it hands it out.)
    pub async fn send_once(
        &self,
        what: &str,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<SentResponse, RequestError> {
        let secret = self.secret(None).await.map_err(without_credential)?;
        if let Some(preflight) = &self.preflight {
            preflight()?;
        }
        let sent_at = SystemTime::now();
        let response = self.apply(build(), &secret).send().await.map_err(|error| {
            let message = format!("request to {what} failed: {error}");
            RequestError::from_send(error, message, &self.endpoint.base_url)
        })?;
        crate::responses::observe_answer(response.status());
        self.header_policy.verify_response(response.headers())?;
        if let Some(session) = &self.session {
            session.observe_response(response.url(), response.headers());
        }
        Ok(SentResponse { response, sent_at })
    }

    /// `send` for a request that is not retried, such as a model listing:
    /// any failure is an error.
    pub async fn fetch(
        &self,
        what: &str,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        self.send(what, build, None)
            .await
            .map(|sent| sent.response)
            .map_err(|error| anyhow::anyhow!("{error}"))
    }
}

/// Reads a model-listing response: its body, and the largest request its
/// server takes, if it says (`MAX_REQUEST_BYTES_HEADER`). Rejects non-2xx
/// answers cleanly, turning HTML error pages into plain-language errors
/// instead of raw markup.
pub(crate) async fn read_listing_body(
    response: reqwest::Response,
    url: &str,
    label: &str,
) -> Result<(String, Option<u64>)> {
    let status = response.status();
    let max_request_bytes = response
        .headers()
        .get(crate::responses::MAX_REQUEST_BYTES_HEADER)
        .and_then(|value| value.to_str().ok()?.parse().ok())
        .filter(|bytes| *bytes > 0);
    let html_content_type = crate::responses::is_html_content_type(response.headers());
    // A body cut short, by a dropped connection or a proxy's timeout, fails
    // the listing and says so, rather than reading as an empty one.
    let text = match response.text().await {
        Ok(text) => text,
        Err(error) if status.is_success() => {
            return Err(error).with_context(|| format!("reading model list at {url}"));
        }
        Err(_) => String::new(),
    };
    if !status.is_success() {
        if crate::responses::is_html_error(status, html_content_type, &text) {
            tracing::warn!(
                status = status.as_u16(),
                host = %crate::responses::error_host(url),
                path = label,
                excerpt = %crate::responses::capped_error_excerpt(&text, 200),
                "model listing endpoint returned an HTML error page"
            );
            bail!("{}", crate::responses::html_error_message(status, url));
        }
        bail!("{label}: HTTP {status}: {}", refusal_text(&text));
    }
    Ok((text, max_request_bytes))
}

/// The models an OpenAI-shaped listing at `url` names: `data[]` entries
/// with `id` and, where the server gives one, `owned_by`. `build` makes the
/// `GET` request, with any headers the wire API wants.
pub async fn list_models(
    authorizer: &Authorizer,
    url: &str,
    build: impl Fn() -> reqwest::RequestBuilder,
) -> Result<Vec<crate::responses::ModelEntry>> {
    let response = authorizer
        .fetch("models", || build().timeout(Duration::from_secs(20)))
        .await
        .with_context(|| format!("listing models at {url}"))?;
    let (text, max_request_bytes) = read_listing_body(response, url, "models").await?;
    let body: serde_json::Value = serde_json::from_str(&text).context("decoding model list")?;
    Ok(body["data"]
        .as_array()
        .context("model list has no data array")?
        .iter()
        .filter_map(|model| {
            Some(crate::responses::ModelEntry {
                id: model["id"].as_str()?.to_owned(),
                owned_by: model["owned_by"].as_str().map(str::to_owned),
                chat: crate::responses::ChatCapabilities::from_listing(model),
                max_request_bytes,
            })
        })
        .collect())
}

/// What a refused request's body says: a service error's own message and
/// code (`{"error": {"code", "message"}}`, `responses::service_error`), so
/// the model list says why rather than quoting JSON; any other body as it
/// is.
pub fn refusal_text(text: &str) -> String {
    let said = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|body| {
            let error = body.get("error")?;
            let message = error["message"].as_str()?.trim();
            Some(match error["code"].as_str() {
                Some(code) if !message.is_empty() => format!("{message} ({code})"),
                Some(code) => code.to_owned(),
                None => message.to_owned(),
            })
        })
        .filter(|said| !said.is_empty());
    said.unwrap_or_else(|| text.trim().to_owned())
}

/// `list_models` at `url` with `endpoint`'s credential, for a provider whose
/// models are listed somewhere other than its wire API's own listing.
pub async fn list_models_at(
    endpoint: Endpoint,
    session: Option<Arc<dyn SessionAuth>>,
    url: &str,
) -> Result<Vec<crate::responses::ModelEntry>> {
    let authorizer = Authorizer::new(endpoint)?.with_session(session);
    let http = crate::responses::http_client(&crate::responses::RetryPolicy::default())?;
    list_models(&authorizer, url, || http.get(url)).await
}

/// A request for a JSON document a provider serves beside its wire API, at
/// `url` with `endpoint`'s credential, a signed-in session refreshed once if
/// the server rejects its token: `GET` without a `body`, `method` with it.
/// The response's status and text, whatever the status; an error only when
/// no answer came. A session's token goes to `url` only over HTTPS, as to
/// any signed-in endpoint (`Authorizer::new`).
pub async fn json_at(
    endpoint: Endpoint,
    session: Option<Arc<dyn SessionAuth>>,
    method: reqwest::Method,
    url: &str,
    body: Option<&serde_json::Value>,
) -> Result<(reqwest::StatusCode, String)> {
    let authorizer = Authorizer::new(Endpoint {
        base_url: url.to_owned(),
        ..endpoint
    })?
    .with_session(session);
    let http = crate::responses::http_client(&crate::responses::RetryPolicy::default())?;
    let response = authorizer
        .fetch(url, || {
            let request = http
                .request(method.clone(), url)
                .header(reqwest::header::ACCEPT, "application/json");
            match body {
                Some(body) => request.json(body),
                None => request,
            }
        })
        .await?;
    let status = response.status();
    let text = response
        .text()
        .await
        .with_context(|| format!("reading {url}"))?;
    Ok((status, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_says_its_own_message_and_code() {
        let shaped = r#"{"error":{"code":"not_live","message":"Inference is off for now.","retryable":true}}"#;
        assert_eq!(refusal_text(shaped), "Inference is off for now. (not_live)");
        assert_eq!(
            refusal_text(r#"{"error":{"message":"Invalid key","type":"auth"}}"#),
            "Invalid key"
        );
        assert_eq!(refusal_text(r#"{"error":{"code":"x","message":""}}"#), "x");
        for other in ["Bad Gateway", r#"{"error":"plain"}"#, " \n"] {
            assert_eq!(refusal_text(other), other.trim());
        }
    }

    #[test]
    fn credentials_round_trip_and_hide_keys() {
        for text in [
            "none",
            "env:OPENAI_API_KEY",
            "file:/run/key",
            "token:sk-1",
            "session:chatgpt",
        ] {
            let credential: Credential = text.parse().unwrap();
            assert_eq!(credential.to_string(), text);
        }
        assert_eq!(Credential::Token("sk-1".into()).label(), "token");
        assert_eq!(Credential::Env("KEY".into()).label(), "env:KEY");
        for bad in ["", "env:", "tailnet", "key:abc", "token"] {
            assert!(bad.parse::<Credential>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn session_endpoints_need_https_except_loopback() {
        let endpoint = |base_url: &str| Endpoint {
            base_url: base_url.to_owned(),
            auth: AuthScheme::Bearer,
            credential: Credential::Session("account".into()),
        };
        assert!(Authorizer::new(endpoint("https://example.com/v1")).is_ok());
        assert!(Authorizer::new(endpoint("http://127.0.0.1:9/v1")).is_ok());
        assert!(Authorizer::new(endpoint("http://localhost:9/v1")).is_ok());
        assert!(Authorizer::new(endpoint("http://example.com/v1")).is_err());
        let keyed = Endpoint {
            credential: Credential::Token("k".into()),
            ..endpoint("http://example.com/v1")
        };
        assert!(Authorizer::new(keyed).is_ok());
    }

    #[tokio::test]
    async fn list_models_replaces_html_403_with_plain_message() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let body = r#"<!doctype html><meta charset="utf-8"><title>403</title>403 Forbidden"#;
            let reply = format!(
                "HTTP/1.1 403 Forbidden\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
            let _ = stream.shutdown().await;
        });

        let endpoint = Endpoint {
            base_url: format!("http://{addr}/v1"),
            auth: AuthScheme::Bearer,
            credential: Credential::Token("k".into()),
        };
        let url = format!("http://{addr}/v1/models");
        let err = list_models_at(endpoint, None, &url).await.unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains(&addr.to_string())
                && message.contains("HTTP 403 Forbidden")
                && message.contains("blocked before it reached the service"),
            "expected clear 403 error, got {message:?}"
        );
        assert!(
            !message.contains('<') && !message.to_ascii_lowercase().contains("doctype"),
            "raw HTML leaked into list_models error: {message:?}"
        );
        server.abort();
    }
}
