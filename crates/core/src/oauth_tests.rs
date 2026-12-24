use std::collections::HashMap;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use axum::{
    Form, Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use river_pilot_harness::{
    AuthScheme, Credential, Endpoint, HttpClient, ResponsesClient, RetryPolicy,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;

#[derive(Default)]
pub(crate) struct Mock {
    issuer: String,
    /// Codes the browser was given, with the challenge each was issued for.
    pub(crate) codes: HashMap<String, (String, String)>,
    pub(crate) token_requests: Vec<HashMap<String, String>>,
    issued: u32,
    /// Refresh tokens still valid.
    refresh_tokens: Vec<String>,
    /// Refresh answers to fail with 503 before answering.
    unavailable: u32,
    /// Refuse every refresh with `invalid_grant`.
    pub(crate) refuse: bool,
    /// Holds each refresh's answer until notified.
    hold: Option<Arc<tokio::sync::Notify>>,
    /// Holds each refresh's answer, once it has rotated the token as a
    /// server does on receipt, until notified.
    hold_issued: Option<Arc<tokio::sync::Notify>>,
    /// Holds each metadata answer until notified.
    hold_metadata: Option<Arc<tokio::sync::Notify>>,
    expires_in: u64,
    iss_supported: bool,
    pub(crate) revoked: Vec<HashMap<String, String>>,
    resource_tokens: Vec<String>,
    /// The metadata offers token exchange.
    pub(crate) exchanges: bool,
    /// What a token exchange is answered with instead of a session.
    exchange_error: Option<(u16, &'static str)>,
    /// Revocations to fail with 503 before answering.
    revoke_unavailable: u32,
    /// Holds each revocation until given a permit.
    pub(crate) hold_revoke: Option<Arc<tokio::sync::Semaphore>>,
    /// Observed `(endpoint, User-Agent)` headers across discovery, token, and revoke calls.
    user_agents: Vec<(&'static str, Option<String>)>,
    /// Override metadata responses with `(status, content_type, body)`.
    metadata_error: Option<(StatusCode, &'static str, &'static str)>,
    /// Number of discovery metadata GET requests observed.
    metadata_requests: usize,
    /// Override refresh token responses with `(status, content_type, body)`.
    refresh_error: Option<(StatusCode, &'static str, &'static str)>,
    /// Override authorization_code token responses with `(status, content_type, body)`.
    auth_code_error: Option<(StatusCode, &'static str, &'static str)>,
    /// Override token_exchange responses with raw `(status, content_type, body)`.
    exchange_raw_error: Option<(StatusCode, &'static str, &'static str)>,
    /// What the metadata names as the server's own code page; a server from
    /// before it names none.
    pub(crate) code_page: Option<Value>,
    /// Holds each code's redemption until notified.
    pub(crate) hold_code: Option<Arc<tokio::sync::Notify>>,
}

fn record_user_agent(mock: &mut Mock, endpoint: &'static str, headers: &HeaderMap) {
    let ua = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    mock.user_agents.push((endpoint, ua));
}

pub(crate) type Shared = Arc<Mutex<Mock>>;

async fn metadata(State(shared): State<Shared>, headers: HeaderMap) -> Response {
    let hold = {
        let mut mock = shared.lock();
        mock.metadata_requests += 1;
        record_user_agent(&mut mock, "metadata", &headers);
        mock.hold_metadata.clone()
    };
    if let Some(hold) = hold {
        hold.notified().await;
    }
    let mock = shared.lock();
    if let Some((status, content_type, body)) = mock.metadata_error {
        return (
            status,
            [(axum::http::header::CONTENT_TYPE, content_type)],
            body,
        )
            .into_response();
    }
    let base = mock.issuer.trim_end_matches("/tenant").to_owned();
    let mut metadata = json!({
        "issuer": mock.issuer,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "revocation_endpoint": format!("{base}/revoke"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": mock.iss_supported,
        "grant_types_supported": if mock.exchanges {
            json!(["authorization_code", "refresh_token", TOKEN_EXCHANGE])
        } else {
            json!(["authorization_code", "refresh_token"])
        },
    });
    if let Some(page) = &mock.code_page {
        metadata["code_redirect_uri"] = page.clone();
    }
    Json(metadata).into_response()
}

fn tokens(mock: &mut Mock) -> Value {
    mock.issued += 1;
    let refresh = format!("refresh-{}", mock.issued);
    mock.refresh_tokens.push(refresh.clone());
    json!({
        "access_token": format!("access-{}", mock.issued),
        "token_type": "Bearer",
        "refresh_token": refresh,
        "expires_in": mock.expires_in,
    })
}

async fn token(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let hold = {
        let mut mock = shared.lock();
        record_user_agent(&mut mock, "token", &headers);
        mock.token_requests.push(form.clone());
        match form.get("grant_type").map(String::as_str) {
            Some("refresh_token") => mock.hold.clone(),
            Some("authorization_code") => mock.hold_code.clone(),
            _ => None,
        }
    };
    if let Some(hold) = hold {
        hold.notified().await;
    }
    let (response, issued_hold) = answer_token(&shared, &form);
    if let Some(hold) = issued_hold {
        hold.notified().await;
    }
    response
}

/// The token endpoint's answer to `form`, and, for a refresh, the hold to
/// wait on once it has rotated the token (`Mock::hold_issued`).
fn answer_token(
    shared: &Shared,
    form: &HashMap<String, String>,
) -> (Response, Option<Arc<tokio::sync::Notify>>) {
    let mut mock = shared.lock();
    let refused = || {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        )
            .into_response()
    };
    if form.get("client_id").map(String::as_str) != Some("river-pilot-test") {
        return (refused(), None);
    }
    let hold = (form.get("grant_type").map(String::as_str) == Some("refresh_token"))
        .then(|| mock.hold_issued.clone())
        .flatten();
    let response = match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            if let Some((status, content_type, body)) = mock.auth_code_error {
                return (
                    (
                        status,
                        [(axum::http::header::CONTENT_TYPE, content_type)],
                        body,
                    )
                        .into_response(),
                    None,
                );
            }
            let Some((challenge, redirect)) =
                form.get("code").and_then(|code| mock.codes.remove(code))
            else {
                return (refused(), None);
            };
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            if crate::loopback::challenge(&verifier) != challenge
                || form.get("redirect_uri") != Some(&redirect)
            {
                return (refused(), None);
            }
            Json(tokens(&mut mock)).into_response()
        }
        Some("refresh_token") => {
            if let Some((status, content_type, body)) = mock.refresh_error {
                return (
                    (
                        status,
                        [(axum::http::header::CONTENT_TYPE, content_type)],
                        body,
                    )
                        .into_response(),
                    None,
                );
            }
            if mock.unavailable > 0 {
                mock.unavailable -= 1;
                return (StatusCode::SERVICE_UNAVAILABLE.into_response(), None);
            }
            let presented = form.get("refresh_token").cloned().unwrap_or_default();
            if mock.refuse || !mock.refresh_tokens.contains(&presented) {
                return (refused(), None);
            }
            mock.refresh_tokens.retain(|token| *token != presented);
            Json(tokens(&mut mock)).into_response()
        }
        Some(TOKEN_EXCHANGE) => {
            if let Some((status, content_type, body)) = mock.exchange_raw_error {
                return (
                    (
                        status,
                        [(axum::http::header::CONTENT_TYPE, content_type)],
                        body,
                    )
                        .into_response(),
                    None,
                );
            }
            if let Some((status, error)) = mock.exchange_error {
                return (
                    (
                        StatusCode::from_u16(status).unwrap(),
                        Json(json!({
                            "error": error,
                            "error_description": format!("said the server, echoing {LEAKED}"),
                        })),
                    )
                        .into_response(),
                    None,
                );
            }
            if form.get("subject_token_type").map(String::as_str) != Some(ACCESS_TOKEN_TYPE)
                || !form
                    .get("subject_token")
                    .is_some_and(|token| token.starts_with("access-"))
            {
                return (refused(), None);
            }
            let mut answer = tokens(&mut mock);
            answer["issued_token_type"] = json!(ACCESS_TOKEN_TYPE);
            Json(answer).into_response()
        }
        _ => refused(),
    };
    (response, hold)
}

/// What a server's error description echoes, which nothing may keep.
const LEAKED: &str = "subject_token=LEAKED-MARKER";

async fn revoke(
    State(mock): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> StatusCode {
    let hold = {
        let mut mock = mock.lock();
        record_user_agent(&mut mock, "revoke", &headers);
        mock.hold_revoke.clone()
    };
    if let Some(hold) = hold {
        hold.acquire().await.unwrap().forget();
    }
    let mut mock = mock.lock();
    if mock.revoke_unavailable > 0 {
        mock.revoke_unavailable -= 1;
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    let token = form.get("token").cloned().unwrap_or_default();
    mock.refresh_tokens.retain(|valid| *valid != token);
    mock.revoked.push(form);
    StatusCode::OK
}

/// A Responses route that takes only the newest access token, refusing
/// any other with an RFC 6750 `invalid_token` challenge.
async fn responses(State(mock): State<Shared>, headers: HeaderMap) -> Response {
    let mut mock = mock.lock();
    let bearer = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    mock.resource_tokens.push(bearer.clone());
    if bearer != format!("Bearer access-{}", mock.issued) {
        return (
            StatusCode::UNAUTHORIZED,
            [(
                "www-authenticate",
                r#"Bearer realm="test", error="invalid_token""#,
            )],
            Json(json!({"error": {"code": "invalid_token", "message": "expired", "retryable": false}})),
        )
            .into_response();
    }
    let body =
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"usage\":{}}}\n\n";
    ([("content-type", "text/event-stream")], body).into_response()
}

pub(crate) struct Server {
    pub(crate) issuer: String,
    base: String,
    pub(crate) mock: Shared,
}

/// An authorization server whose issuer has a path, as RFC 8414 allows.
pub(crate) async fn server() -> Server {
    let mock: Shared = Arc::new(Mutex::new(Mock {
        expires_in: 3600,
        ..Mock::default()
    }));
    let app = Router::new()
        .route(
            "/.well-known/oauth-authorization-server/tenant",
            get(metadata),
        )
        .route("/token", post(token))
        .route("/revoke", post(revoke))
        .route("/v1/responses", post(responses))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let issuer = format!("{base}/tenant");
    mock.lock().issuer = issuer.clone();
    Server { issuer, base, mock }
}

pub(crate) fn config(issuer: &str) -> SignInConfig {
    SignInConfig {
        name: "Test Service".into(),
        issuer: issuer.into(),
        client_id: "river-pilot-test".into(),
        ..SignInConfig::default()
    }
}

/// A sign-in that names `server`'s endpoints instead of discovering them,
/// for an issuer that publishes no metadata (and does not resolve), with a
/// `localhost` redirect, a code page, and the quirks a server may need.
fn named(server: &Server) -> SignInConfig {
    SignInConfig {
        scopes: vec!["user:inference".into()],
        endpoints: Some(Endpoints {
            authorization: format!("{}/authorize", server.base),
            token: format!("{}/token", server.base),
            revocation: Some(format!("{}/revoke", server.base)),
        }),
        redirect: Some("http://localhost/callback".into()),
        code_redirect: Some("https://named.invalid/oauth/code/callback".into()),
        authorize_parameters: BTreeMap::from([("code".into(), "true".into())]),
        state_in_token_request: true,
        ..config("https://named.invalid")
    }
}

/// Plays the server's code page: approves `url`'s request and returns what
/// the page shows, `<code>#<state>`.
pub(crate) fn shown_code(server: &Server, url: &Url) -> String {
    let code = crate::loopback::random_secret();
    server.mock.lock().codes.insert(
        code.clone(),
        (
            parameter(url, "code_challenge"),
            parameter(url, "redirect_uri"),
        ),
    );
    format!("{code}#{}", parameter(url, "state"))
}

/// Turns on `server`'s own code page, as its metadata names it.
pub(crate) fn open_code_page(server: &Server) -> String {
    let page = format!("{}/oauth/code", server.issuer);
    server.mock.lock().code_page = Some(json!(page));
    page
}

pub(crate) fn parameter(url: &Url, name: &str) -> String {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

/// Waits for the pending sign-in to end.
async fn settled(session: &Session) {
    let mut updates = session.0.updates.subscribe();
    tokio::time::timeout(Duration::from_secs(5), async {
        while session.status().pending {
            updates.changed().await.unwrap();
        }
    })
    .await
    .expect("the sign-in settled");
}

/// Plays the browser: the server approves `url`'s request and redirects to
/// its callback with a code and, unless `iss` is `None`, that issuer.
async fn approve(server: &Server, url: &Url, iss: Option<&str>) -> reqwest::StatusCode {
    let code = crate::loopback::random_secret();
    let redirect = parameter(url, "redirect_uri");
    server.mock.lock().codes.insert(
        code.clone(),
        (parameter(url, "code_challenge"), redirect.clone()),
    );
    let mut callback = Url::parse(&redirect).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &parameter(url, "state"));
    if let Some(iss) = iss {
        callback.query_pairs_mut().append_pair("iss", iss);
    }
    reqwest::get(callback).await.unwrap().status()
}

pub(crate) async fn signed_in(server: &Server, root: &TempDir) -> Session {
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    assert!(session.status().ready, "{:?}", session.status());
    session
}

#[test]
fn metadata_lives_at_the_well_known_path_for_the_issuer() {
    for (issuer, metadata) in [
        (
            "https://auth.example/tenant",
            "https://auth.example/.well-known/oauth-authorization-server/tenant",
        ),
        (
            "https://auth.example/tenant/",
            "https://auth.example/.well-known/oauth-authorization-server/tenant",
        ),
        (
            "https://auth.example",
            "https://auth.example/.well-known/oauth-authorization-server",
        ),
    ] {
        assert_eq!(metadata_url(issuer).unwrap().as_str(), metadata, "{issuer}");
    }
}

#[test]
fn sign_ins_are_validated() {
    let good = config("https://auth.example/tenant");
    good.validate("service").unwrap();
    assert!(good.validate(CHATGPT).is_err());
    assert!(good.validate("Bad").is_err());
    for issuer in [
        "http://auth.example",
        "https://auth.example/?tenant=1",
        "not a url",
    ] {
        assert!(config(issuer).validate("service").is_err(), "{issuer}");
    }
    assert!(config("http://127.0.0.1:9/x").validate("service").is_ok());
    let anonymous = SignInConfig {
        client_id: " ".into(),
        ..good
    };
    assert!(anonymous.validate("service").is_err());
}

#[test]
fn only_an_invalid_token_challenge_asks_for_a_refresh() {
    for (challenge, expected) in [
        (r#"Bearer error="invalid_token""#, true),
        (
            r#"Bearer realm="x", error="invalid_token", error_description="expired""#,
            true,
        ),
        ("bearer error=invalid_token", true),
        (r#"Bearer error="insufficient_scope""#, false),
        (r#"Basic realm="x""#, false),
        ("Bearer", false),
    ] {
        assert_eq!(invalid_token(challenge), expected, "{challenge}");
    }
    let session = Session::open(
        tempfile::tempdir().unwrap().path(),
        "test",
        config("https://auth.example"),
    )
    .unwrap();
    let mut headers = reqwest::header::HeaderMap::new();
    assert!(!session.rejected(reqwest::StatusCode::UNAUTHORIZED, &headers));
    headers.insert(
        reqwest::header::WWW_AUTHENTICATE,
        r#"Bearer error="invalid_token""#.parse().unwrap(),
    );
    assert!(session.rejected(reqwest::StatusCode::UNAUTHORIZED, &headers));
    assert!(!session.rejected(reqwest::StatusCode::FORBIDDEN, &headers));
}

#[tokio::test]
async fn a_browser_sign_in_uses_pkce_checks_state_and_issuer_and_saves_privately() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert!(!session.status().signed_in);
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(
        url.as_str().split('?').next(),
        Some(&*format!("{}/authorize", server.base))
    );
    assert_eq!(parameter(&url, "response_type"), "code");
    assert_eq!(parameter(&url, "client_id"), "river-pilot-test");
    assert_eq!(parameter(&url, "code_challenge_method"), "S256");
    let redirect = Url::parse(&parameter(&url, "redirect_uri")).unwrap();
    assert_eq!(redirect.host_str(), Some("127.0.0.1"));
    assert_eq!(redirect.path(), "/auth/callback");
    assert!(session.status().pending);
    // A second attempt waits for this one.
    assert!(session.start(Mode::Loopback).await.is_err());
    // A callback for another attempt is refused and the sign-in waits on.
    let mut forged = redirect.clone();
    forged
        .query_pairs_mut()
        .append_pair("code", "x")
        .append_pair("state", "another");
    assert_eq!(reqwest::get(forged).await.unwrap().status(), 400);
    assert!(session.status().pending);
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    let status = session.status();
    assert!(status.signed_in && status.ready, "{status:?}");
    let path = root.path().join("sign-ins/test.json");
    #[cfg(unix)]
    assert_eq!(
        fs_err::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    #[cfg(not(unix))]
    assert!(path.is_file());
    let saved: Value = serde_json::from_slice(&fs_err::read(&path).unwrap()).unwrap();
    assert_eq!(saved["access_token"], "access-1");
    assert_eq!(saved["refresh_token"], "refresh-1");
    // Reopened, it is still signed in; for another issuer it is not.
    let reopened = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert_eq!(
        reopened.credentials(None).await.unwrap().access_token,
        "access-1"
    );
    let elsewhere = Session::open(root.path(), "test", config("https://other.example")).unwrap();
    assert!(!elsewhere.status().signed_in);
    // Signed in, a new sign-in needs a sign-out first.
    assert!(session.start(Mode::Loopback).await.is_err());
}

#[tokio::test]
async fn an_answer_from_another_issuer_or_without_a_promised_one_is_refused() {
    let server = server().await;
    server.mock.lock().iss_supported = true;
    for iss in [Some("https://attacker.example"), None] {
        let root = tempfile::tempdir().unwrap();
        let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
        let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
        approve(&server, &url, iss).await;
        settled(&session).await;
        let status = session.status();
        assert!(!status.signed_in, "{iss:?}");
        assert!(status.error.unwrap().contains("issuer"), "{iss:?}");
        // The code was never exchanged.
        assert!(server.mock.lock().token_requests.is_empty());
    }
}

#[tokio::test]
async fn refresh_rotates_once_for_every_provider_and_retries_a_lost_answer() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    // Two providers on the account are refused the same token at once:
    // one refresh serves both.
    let (first, second) = tokio::join!(
        session.credentials(Some("access-1")),
        session.credentials(Some("access-1"))
    );
    assert_eq!(first.unwrap().access_token, "access-2");
    assert_eq!(second.unwrap().access_token, "access-2");
    let refreshes = |server: &Server| {
        server
            .mock
            .lock()
            .token_requests
            .iter()
            .filter(|form| form["grant_type"] == "refresh_token")
            .map(|form| form["refresh_token"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(refreshes(&server), ["refresh-1"]);
    let saved: Value =
        serde_json::from_slice(&fs_err::read(root.path().join("sign-ins/test.json")).unwrap())
            .unwrap();
    assert_eq!(saved["refresh_token"], "refresh-2");
    // A refresh whose first answer is lost asks again with the same token.
    server.mock.lock().unavailable = 1;
    assert_eq!(
        session
            .credentials(Some("access-2"))
            .await
            .unwrap()
            .access_token,
        "access-3"
    );
    assert_eq!(refreshes(&server), ["refresh-1", "refresh-2", "refresh-2"]);
    // A token about to expire is refreshed before it is used.
    server.mock.lock().expires_in = 30;
    session.credentials(Some("access-3")).await.unwrap();
    assert_eq!(
        session.credentials(None).await.unwrap().access_token,
        "access-5"
    );
}

/// A session its server ended, and the provider that uses it.
async fn ended(root: &TempDir) -> (Session, Accounts, crate::provider::Provider) {
    let server = server().await;
    let session = signed_in(&server, root).await;
    server.mock.lock().refuse = true;
    session.credentials(Some("access-1")).await.unwrap_err();
    let accounts = Accounts::default();
    accounts.register("test", Arc::new(session.clone()));
    let provider = crate::provider::Provider::new(
        "p",
        crate::provider::Api::Chat,
        "https://models.example/v1",
        Credential::Session("test".into()),
    );
    (session, accounts, provider)
}

#[tokio::test]
async fn an_ended_session_tells_a_desktop_only_of_settings() {
    let root = tempfile::tempdir().unwrap();
    let (session, accounts, provider) = ended(&root).await;
    assert_eq!(
        session.credentials(None).await.unwrap_err().to_string(),
        "Your Test Service session has ended. Sign in to Test Service again in Settings."
    );
    assert_eq!(
        accounts.require_ready(&provider).unwrap_err().to_string(),
        "Your Test Service session expired. Sign in to Test Service again in Settings to use this provider"
    );
}

#[tokio::test]
async fn an_ended_session_tells_a_server_what_to_run() {
    let root = tempfile::tempdir().unwrap();
    let (session, accounts, provider) = ended(&root).await;
    let daemon = Some("river-pilot-daemon");
    assert_eq!(
        session.ended(daemon),
        "Your Test Service session has ended. Sign in to Test Service again in Settings, or with `river-pilot-daemon sign-in code test`."
    );
    assert_eq!(
        session.signed_out(daemon),
        "Sign in to Test Service in Settings, or with `river-pilot-daemon sign-in code test`, to use this provider."
    );
    let refused = accounts.check_ready(&provider, daemon).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "Your Test Service session expired. Sign in to Test Service again in Settings, or with `river-pilot-daemon sign-in code test`, to use this provider"
    );
}

#[tokio::test]
async fn a_refused_refresh_ends_the_session_and_an_outage_does_not() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    server.mock.lock().unavailable = 2;
    let error = session.credentials(Some("access-1")).await.unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 503"), "{error:#}");
    assert!(session.status().ready, "an outage keeps the session");
    server.mock.lock().refuse = true;
    let error = session.credentials(Some("access-1")).await.unwrap_err();
    assert!(format!("{error:#}").contains("Sign in to Test Service again"));
    let status = session.status();
    assert!(status.signed_in && status.requires_reauth && !status.ready);
    assert!(!format!("{status:?}").contains("refresh-1"));
    // The ended session is saved as ended, and a new sign-in replaces it.
    let reopened = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert!(reopened.status().requires_reauth);
    server.mock.lock().refuse = false;
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    approve(&server, &url, Some(&server.issuer)).await;
    settled(&session).await;
    assert!(session.status().ready);
}

/// How many renewals `server` was asked for.
fn renewals(server: &Server) -> usize {
    requests_of(server, "refresh_token").len()
}

const APPEAL: &str = "https://svc.example/appeal";
/// What a server that blocked the account answers, with more than a person may
/// be told.
const BLOCKED: &str = r#"{"error":"invalid_grant","error_uri":"https://svc.example/appeal","error_description":"Matched rule 7."}"#;
const BLOCKED_TEXT: &str = "Your Test Service account is blocked. If you think this is a mistake, submit an appeal: https://svc.example/appeal";

fn refuse_renewals(server: &Server, status: u16, body: &'static str) {
    server.mock.lock().refresh_error = Some((
        StatusCode::from_u16(status).unwrap(),
        "application/json",
        body,
    ));
}

/// A renewal refused because the account is blocked says so, and how to
/// appeal, wherever the session's state is read. It is not asked for again,
/// here or after a restart, and a new sign-in replaces it.
#[tokio::test]
async fn a_renewal_refused_for_a_blocked_account_says_so_and_how_to_appeal() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    session.appeals_at(APPEAL);
    refuse_renewals(&server, 400, BLOCKED);
    let error = session.credentials(Some("access-1")).await.unwrap_err();
    assert_eq!(format!("{error:#}"), BLOCKED_TEXT);
    // Final, so the turn that asked is not retried.
    assert!(error.downcast_ref::<CredentialError>().is_none());
    assert_eq!(renewals(&server), 1);

    let blocked = |session: &Session| {
        let status = session.status();
        assert!(status.requires_reauth && !status.ready, "{status:?}");
        assert_eq!(status.appeal_url.as_deref(), Some(APPEAL));
        assert_eq!(status.error.as_deref(), Some(BLOCKED_TEXT));
        assert_eq!(status.attempt_error, None);
        assert_eq!(
            Account::readiness(session),
            crate::providers::Readiness::Blocked(APPEAL)
        );
    };
    blocked(&session);
    let reopened = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    reopened.appeals_at(APPEAL);
    blocked(&reopened);
    for session in [&session, &reopened] {
        let error = session.credentials(None).await.unwrap_err();
        assert_eq!(format!("{error:#}"), BLOCKED_TEXT);
    }
    assert_eq!(renewals(&server), 1, "nothing asks again");

    // A new sign-in that fails says why, beside the block.
    server.mock.lock().auth_code_error =
        Some((StatusCode::SERVICE_UNAVAILABLE, "application/json", "{}"));
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    let status = session.status();
    assert!(
        status.pending && status.attempt_error.is_none(),
        "{status:?}"
    );
    approve(&server, &url, Some(&server.issuer)).await;
    settled(&session).await;
    let status = session.status();
    assert_eq!(status.appeal_url.as_deref(), Some(APPEAL));
    let failure = status.attempt_error.expect("the failed sign-in is kept");
    assert!(failure.contains("HTTP 503"), "{failure}");
    assert_eq!(status.error, Some(failure));
    server.mock.lock().auth_code_error = None;

    server.mock.lock().refresh_error = None;
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    approve(&server, &url, Some(&server.issuer)).await;
    settled(&session).await;
    let status = session.status();
    assert!(status.ready && status.appeal_url.is_none(), "{status:?}");
}

/// Signing in with a code to a blocked account says so, and nothing about a
/// blocked account names the command to sign in with on a server.
#[tokio::test]
async fn a_server_is_not_told_to_sign_in_to_a_blocked_account() {
    let server = server().await;
    open_code_page(&server);
    server.mock.lock().auth_code_error =
        Some((StatusCode::BAD_REQUEST, "application/json", BLOCKED));
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    session.appeals_at(APPEAL);
    let url = Url::parse(&session.begin_code().await.unwrap()).unwrap();
    session.finish_code(&shown_code(&server, &url)).unwrap();
    settled(&session).await;
    assert_eq!(session.status().error.as_deref(), Some(BLOCKED_TEXT));

    let root = tempfile::tempdir().unwrap();
    let (session, accounts, provider) = ended(&root).await;
    session.appeals_at(APPEAL);
    let mut inner = session.0.inner.lock();
    inner.credentials.as_mut().unwrap().blocked = true;
    drop(inner);
    let refused = accounts.check_ready(&provider, Some("river-pilot-daemon"));
    assert_eq!(refused.unwrap_err().to_string(), BLOCKED_TEXT);
}

/// A session that ended before River Pilot could tell a block from the rest is
/// asked about once, where the sign-in's preset names an appeal page, and the
/// answer is kept over a restart.
#[tokio::test]
async fn a_session_that_ended_before_an_update_is_asked_about_once() {
    for (appeals, body, asked, blocked) in [
        (true, BLOCKED, 1, true),
        (true, r#"{"error":"invalid_grant"}"#, 1, false),
        (false, BLOCKED, 0, false),
    ] {
        let server = server().await;
        let root = tempfile::tempdir().unwrap();
        let session = signed_in(&server, &root).await;
        refuse_renewals(&server, 400, r#"{"error":"invalid_grant"}"#);
        session.credentials(Some("access-1")).await.unwrap_err();
        // With no appeal page named yet, it is saved as an older version did.
        let saved = fs_err::read_to_string(root.path().join("sign-ins/test.json")).unwrap();
        assert!(!saved.contains("explained"), "{saved}");
        refuse_renewals(&server, 400, body);
        let before = renewals(&server);
        for _ in 0..2 {
            let reopened = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
            if appeals {
                reopened.appeals_at(APPEAL);
            }
            for _ in 0..2 {
                let _ = Account::try_recover(&reopened, false).await;
            }
            let status = reopened.status();
            assert!(status.requires_reauth && !status.ready, "{status:?}");
            assert_eq!(status.appeal_url.is_some(), blocked, "{body}");
            assert_eq!(renewals(&server), before + asked, "{body}");
        }
    }
}

/// While the server cannot say, an ended session is asked about once in a
/// while, not on every turn, and stays as it is.
#[tokio::test]
async fn an_outage_does_not_ask_about_an_ended_session_on_every_turn() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    refuse_renewals(&server, 400, r#"{"error":"invalid_grant"}"#);
    session.credentials(Some("access-1")).await.unwrap_err();
    session.appeals_at(APPEAL);
    refuse_renewals(&server, 503, "{}");
    let before = renewals(&server);
    assert!(Account::try_recover(&session, false).await.is_err());
    // One question, asked again once as any renewal is.
    assert_eq!(renewals(&server), before + 2);
    refuse_renewals(&server, 400, BLOCKED);
    assert!(!Account::try_recover(&session, false).await.unwrap());
    session.credentials(None).await.unwrap_err();
    assert_eq!(renewals(&server), before + 2);
    assert_eq!(session.status().appeal_url, None);
    // Later it is asked again, and the answer is kept.
    session.0.inner.lock().asked_again = Instant::now().checked_sub(ASK_AGAIN);
    assert!(Account::try_recover(&session, false).await.is_err());
    assert_eq!(session.status().appeal_url.as_deref(), Some(APPEAL));
}

/// A sign-in begun while the server is asked about the ended session goes on:
/// neither answer touches it, and a session the server renewed is ended there.
#[tokio::test]
async fn a_sign_in_wins_over_what_is_learned_of_the_session_it_replaces() {
    for renewed in [true, false] {
        let server = server().await;
        let root = tempfile::tempdir().unwrap();
        let session = signed_in(&server, &root).await;
        refuse_renewals(&server, 400, r#"{"error":"invalid_grant"}"#);
        session.credentials(Some("access-1")).await.unwrap_err();
        session.appeals_at(APPEAL);
        if renewed {
            server.mock.lock().refresh_error = None;
        } else {
            refuse_renewals(&server, 400, BLOCKED);
        }
        let hold = Arc::new(tokio::sync::Notify::new());
        server.mock.lock().hold = Some(hold.clone());
        let before = renewals(&server);
        let asking = session.clone();
        let asking = tokio::spawn(async move { Account::try_recover(&asking, false).await });
        until_done("the question", || renewals(&server) > before).await;
        session.begin_relayed(43117).await.unwrap();
        hold.notify_one();
        assert!(asking.await.unwrap().is_err());
        let status = session.status();
        assert!(status.pending && !status.ready, "{status:?}");
        session.cancel();
        let status = session.status();
        assert!(status.requires_reauth, "{status:?}");
        assert_eq!(status.appeal_url, None);
        let ended = server.mock.lock().revoked.len();
        assert_eq!(ended, usize::from(renewed));
    }
}

/// Every other refusal reads as an ended session: from a server that names no
/// page, another page or none it can, for another reason, and from one no
/// preset gives an appeal page for.
#[tokio::test]
async fn only_a_refused_grant_that_links_the_appeal_page_means_blocked() {
    for (appeals, status, body) in [
        (true, 400, r#"{"error":"invalid_grant"}"#),
        (
            true,
            400,
            r#"{"error":"invalid_grant","error_uri":"https://svc.example/help"}"#,
        ),
        (
            true,
            400,
            r#"{"error":"invalid_grant","error_uri":"https://svc.example/appeal/other"}"#,
        ),
        (true, 400, r#"{"error":"invalid_grant","error_uri":7}"#),
        (
            true,
            401,
            r#"{"error":"invalid_client","error_uri":"https://svc.example/appeal"}"#,
        ),
        (false, 400, BLOCKED),
    ] {
        let server = server().await;
        let root = tempfile::tempdir().unwrap();
        let session = signed_in(&server, &root).await;
        if appeals {
            session.appeals_at(APPEAL);
        }
        refuse_renewals(&server, status, body);
        let error = session.credentials(Some("access-1")).await.unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "Your Test Service session has ended. Sign in to Test Service again in Settings.",
            "{body}"
        );
        let status = session.status();
        assert!(status.requires_reauth, "{body}");
        assert_eq!(status.appeal_url, None, "{body}");
        assert_eq!(
            Account::readiness(&session),
            crate::providers::Readiness::RequiresReauth,
            "{body}"
        );
        let status = serde_json::to_value(status).unwrap();
        assert!(status.get("appealUrl").is_none(), "{status}");
        let saved = fs_err::read_to_string(root.path().join("sign-ins/test.json")).unwrap();
        assert!(!saved.contains("blocked"), "{body}");
    }
    // An outage says nothing about the account, whatever it links to.
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    session.appeals_at(APPEAL);
    refuse_renewals(&server, 503, BLOCKED);
    let error = session.credentials(Some("access-1")).await.unwrap_err();
    assert!(
        error.downcast_ref::<CredentialError>().is_some(),
        "{error:#}"
    );
    assert!(session.status().ready);
}

/// A linked computer whose account is blocked says so to the one that asks,
/// which cannot sign another in with a blocked account either. A computer
/// from before says nothing of a block.
#[tokio::test]
async fn linked_computers_say_that_the_account_is_blocked() {
    let server = server().await;
    server.mock.lock().exchanges = true;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    session.appeals_at(APPEAL);

    server.mock.lock().exchange_raw_error =
        Some((StatusCode::BAD_REQUEST, "application/json", BLOCKED));
    match session.exchange("vm").await {
        Err(ExchangeError::Refused(message)) => assert_eq!(message, BLOCKED_TEXT),
        _ => panic!("a blocked account signed another computer in"),
    }

    let standing = |explicit| {
        session
            .standing(
                "laptop-host",
                None,
                &server.issuer,
                "river-pilot-test",
                explicit,
            )
            .unwrap()
    };
    refuse_renewals(&server, 400, BLOCKED);
    session.credentials(Some("access-1")).await.unwrap_err();
    let blocked = standing(false);
    assert!(blocked.blocked && blocked.ended && !blocked.wanted);
    assert_eq!(blocked.reason.as_deref(), Some(BLOCKED_TEXT));
    // The person's word still signs it in, as with any ended session.
    assert!(standing(true).wanted);

    let older: Standing =
        serde_json::from_value(json!({"signedIn": false, "wanted": false, "ended": true})).unwrap();
    assert!(older.ended && !older.blocked);
}

/// Offline, the turn waiting on a renewal is retried until the sign-in
/// server answers (`CredentialError`), whichever of its URLs was asked.
#[tokio::test]
async fn a_sign_in_server_out_of_reach_is_an_outage_of_that_server() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    let gone = "http://127.0.0.1:1";
    let reason = |error: anyhow::Error| error.downcast::<CredentialError>().unwrap();

    // The token endpoint, from metadata read while the server answered.
    session
        .0
        .metadata
        .lock()
        .await
        .as_mut()
        .unwrap()
        .2
        .token_endpoint = format!("{gone}/token");
    let error = reason(session.credentials(Some("access-1")).await.unwrap_err());
    assert!(
        matches!(&error, CredentialError::Unreachable { url, .. } if url == gone),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "Could not reach Test Service. Check your connection and try again."
    );

    // The metadata itself.
    *session.0.metadata.lock().await = None;
    session.0.inner.lock().credentials.as_mut().unwrap().issuer = format!("{gone}/tenant");
    let error = reason(session.credentials(Some("access-1")).await.unwrap_err());
    assert!(
        matches!(&error, CredentialError::Unreachable { url, .. } if url == gone),
        "{error:?}"
    );
    assert!(session.status().ready, "an outage keeps the session");

    // An answer that renews nothing is no outage.
    session.0.inner.lock().credentials.as_mut().unwrap().issuer = server.issuer.clone();
    server.mock.lock().unavailable = 2;
    let error = reason(session.credentials(Some("access-1")).await.unwrap_err());
    assert!(
        matches!(error, CredentialError::Unavailable { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn sign_out_removes_the_session_and_revokes_its_refresh_token() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    session.sign_out().await.unwrap();
    let status = session.status();
    assert!(!status.signed_in && status.error.is_none(), "{status:?}");
    assert!(!root.path().join("sign-ins/test.json").exists());
    let revoked = server.mock.lock().revoked.clone();
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0]["token"], "refresh-1");
    assert_eq!(revoked[0]["token_type_hint"], "refresh_token");
    assert_eq!(revoked[0]["client_id"], "river-pilot-test");
    assert!(session.credentials(None).await.is_err());
}

#[tokio::test]
async fn a_relayed_sign_in_takes_only_the_answer_from_the_desktop() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    let relay = Relay::default();
    let bound = relay.bind("Test sign-in").await.unwrap();
    let port = bound.port().unwrap();
    let url = session.begin_relayed(port).await.unwrap();
    let parsed = Url::parse(&url).unwrap();
    assert_eq!(
        parameter(&parsed, "redirect_uri"),
        format!("http://127.0.0.1:{port}/auth/callback")
    );
    let (delivered, received) = oneshot::channel();
    relay
        .start(
            bound,
            &url,
            Duration::from_secs(5),
            "Test sign-in".into(),
            move |state, callback| async move {
                let _ = delivered.send((state, callback));
            },
        )
        .await
        .unwrap();
    approve(&server, &parsed, Some(&server.issuer)).await;
    let (state, callback) = received.await.unwrap();
    let callback = callback.unwrap();
    assert_eq!(callback.iss.as_deref(), Some(server.issuer.as_str()));
    assert!(session.finish_relayed("another", callback.clone()).is_err());
    session.finish_relayed(&state, callback).unwrap();
    settled(&session).await;
    assert!(session.status().ready);
    // A relay listening elsewhere than the URL's redirect is refused.
    let other = relay.bind("Test sign-in").await.unwrap();
    assert!(
        relay
            .start(
                other,
                &url,
                Duration::from_secs(1),
                "x".into(),
                |_, _| async {}
            )
            .await
            .is_err()
    );
    // An attempt cancelled between its bind and its start never listens.
    let session = Session::open(root.path(), "other", config(&server.issuer)).unwrap();
    let bound = relay.bind("Test sign-in").await.unwrap();
    let port = bound.port().unwrap();
    let url = session.begin_relayed(port).await.unwrap();
    relay.cancel().await;
    let error = relay
        .start(
            bound,
            &url,
            Duration::from_secs(1),
            "x".into(),
            |_, _| async {},
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("cancelled"), "{error}");
    // Each account has its own relay.
    let relays = Relays::default();
    assert!(Arc::ptr_eq(&relays.get("a"), &relays.get("a")));
    assert!(!Arc::ptr_eq(&relays.get("a"), &relays.get("b")));
}

#[tokio::test]
async fn sign_out_during_a_refresh_revokes_the_token_the_refresh_issued() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    let hold = Arc::new(tokio::sync::Notify::new());
    server.mock.lock().hold_issued = Some(hold.clone());
    let refreshing = tokio::spawn({
        let session = session.clone();
        async move { session.credentials(Some("access-1")).await }
    });
    // The server has rotated refresh-1 to refresh-2, and the answer is on
    // its way.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !server
            .mock
            .lock()
            .refresh_tokens
            .iter()
            .any(|token| token == "refresh-2")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // The sign-out does not wait for it: it signs out at once, and ends
    // the session at the server with the token it holds.
    session.sign_out().await.unwrap();
    assert!(!session.status().signed_in);
    hold.notify_one();
    // The refresh finds the sign-in changed, keeps nothing, and ends the
    // session with the token it was issued, the newest.
    assert!(refreshing.await.unwrap().is_err());
    let mock = server.mock.lock();
    let mut revoked: Vec<&str> = mock
        .revoked
        .iter()
        .map(|form| form["token"].as_str())
        .collect();
    revoked.sort_unstable();
    assert_eq!(revoked, ["refresh-1", "refresh-2"]);
    assert!(
        mock.refresh_tokens.is_empty(),
        "no refresh token is left live"
    );
    drop(mock);
    assert!(!root.path().join("sign-ins/test.json").exists());
    assert!(!session.status().signed_in);
}

/// A sign-out that stopped after recording itself, before it removed the
/// session's file, still wins at the next start; a session saved after a
/// sign-out (a sign-in since) is kept.
#[tokio::test]
async fn an_interrupted_sign_out_still_wins_at_the_next_start() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    let path = root.path().join("sign-ins/test.json");
    let declined = root.path().join("sign-ins/test.declined");
    let saved_epoch = session.epoch();
    // As the sign-out leaves it if it stops between its two writes.
    crate::private_file::write(
        &declined,
        (saved_epoch + 1).to_string().as_bytes(),
        "test sign-out",
    )
    .unwrap();
    assert!(path.exists());
    let reopened = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert!(!reopened.status().signed_in);
    assert!(reopened.is_declined());
    assert_eq!(reopened.epoch(), saved_epoch + 1);
    // Set up for another server and back, it reads the session again, and
    // the sign-out still wins.
    let mut elsewhere = config(&server.issuer);
    elsewhere.issuer = "https://elsewhere.example".into();
    reopened.reconfigure(elsewhere);
    reopened.reconfigure(config(&server.issuer));
    assert!(!reopened.status().signed_in);
    assert!(reopened.is_declined());
    assert!(reopened.epoch() > saved_epoch + 1);
    // A sign-in after a sign-out, whose removal of the record stopped:
    // the session, newer than the sign-out, is kept.
    crate::private_file::write(
        &declined,
        (saved_epoch - 1).to_string().as_bytes(),
        "test sign-out",
    )
    .unwrap();
    let reopened = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert!(reopened.status().signed_in);
}

#[tokio::test]
async fn providers_on_one_account_share_a_refresh_when_the_resource_rejects_a_token() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    let client = || {
        HttpClient::new(
            Endpoint {
                base_url: format!("{}/v1", server.base),
                auth: AuthScheme::Bearer,
                credential: Credential::Session("test".into()),
            },
            RetryPolicy::default(),
        )
        .unwrap()
        .with_session(Some(Arc::new(session.clone())))
    };
    let request = river_pilot_harness::responses::Request {
        model: "m".into(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: Vec::new(),
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let run = |client: HttpClient| {
        let request = request.clone();
        async move {
            let (sink, mut events) = tokio::sync::mpsc::channel(16);
            let (result, ()) = tokio::join!(client.stream(&request, sink), async {
                while events.recv().await.is_some() {}
            });
            result
        }
    };
    let refreshes = || {
        server
            .mock
            .lock()
            .token_requests
            .iter()
            .filter(|form| form["grant_type"] == "refresh_token")
            .count()
    };
    // A token the resource takes is never refreshed.
    run(client()).await.unwrap();
    assert_eq!(refreshes(), 0);
    // The resource moves on: it now takes only a token issued after
    // access-5, so it rejects the session's access-1 for both providers.
    server.mock.lock().issued = 5;
    let (first, second) = tokio::join!(run(client()), run(client()));
    first.unwrap();
    second.unwrap();
    assert_eq!(refreshes(), 1, "one refresh serves both providers");
    let mock = server.mock.lock();
    assert_eq!(
        mock.resource_tokens
            .iter()
            .filter(|token| *token == "Bearer access-6")
            .count(),
        2,
        "{:?}",
        mock.resource_tokens
    );
}

#[tokio::test]
async fn configured_sign_ins_register_their_accounts() {
    let root = tempfile::tempdir().unwrap();
    let accounts = Accounts::default();
    let sign_ins = SignIns::new(root.path(), accounts.clone());
    let mut configured = BTreeMap::from([("service".to_owned(), config("https://auth.example"))]);
    sign_ins.configure(&configured);
    assert_eq!(accounts.get("service").unwrap().label(), "Test Service");
    assert!(!accounts.get("service").unwrap().ready());
    let first = sign_ins.get("service").unwrap();
    // The account keeps one session whatever changes, so a provider client
    // holding it follows the change.
    configured.get_mut("service").unwrap().name = "Renamed".into();
    sign_ins.configure(&configured);
    assert!(Arc::ptr_eq(&first.0, &sign_ins.get("service").unwrap().0));
    assert_eq!(accounts.get("service").unwrap().label(), "Renamed");
    configured.get_mut("service").unwrap().issuer = "https://auth.example/other".into();
    sign_ins.configure(&configured);
    assert!(Arc::ptr_eq(&first.0, &sign_ins.get("service").unwrap().0));
    assert_eq!(first.config().issuer, "https://auth.example/other");
    sign_ins.configure(&BTreeMap::new());
    assert!(accounts.get("service").is_none());
    assert!(sign_ins.get("service").is_err());
    assert!(first.credentials(None).await.is_err());
    sign_ins.configure(&configured);
    assert!(Arc::ptr_eq(&first.0, &sign_ins.get("service").unwrap().0));
}

/// A sign-in at a vendor's own account, as a build that had it saved it:
/// Claude's, by where it signs in.
fn vendor_sign_in() -> SignInConfig {
    SignInConfig {
        name: "Claude".into(),
        issuer: "https://claude.ai".into(),
        client_id: "vendor-client".into(),
        endpoints: Some(Endpoints {
            authorization: "https://claude.ai/oauth/authorize".into(),
            token: "https://platform.claude.com/v1/oauth/token".into(),
            revocation: None,
        }),
        ..SignInConfig::default()
    }
}

#[test]
fn a_vendor_sign_in_is_known_by_where_it_signs_in() {
    let claude = Some("Claude");
    let chatgpt = (!cfg!(river_pilot_chatgpt_sign_in)).then_some("ChatGPT");
    assert_eq!(left_out(&vendor_sign_in()), claude);
    // Any one of its URLs names it.
    let token_only = SignInConfig {
        issuer: "https://auth.example".into(),
        endpoints: Some(Endpoints {
            authorization: "https://auth.example/authorize".into(),
            token: "https://platform.claude.com/token".into(),
            revocation: None,
        }),
        ..config("https://auth.example")
    };
    assert_eq!(left_out(&token_only), claude);
    assert_eq!(left_out(&config("https://auth.openai.com")), chatgpt);
    // A page a host of another build sends is known the same way.
    assert_eq!(
        left_out_url("https://claude.ai/oauth/authorize?client_id=x&state=y"),
        claude
    );
    assert_eq!(left_out_url("https://auth.example/authorize"), None);
    assert_eq!(left_out_url("not a url"), None);
    // A sign-in of one's own is never left out, nor a lookalike.
    for issuer in [
        "https://auth.example",
        "https://notclaude.ai",
        "https://claude.ai.example.com",
        "https://openai.com.example",
    ] {
        assert_eq!(left_out(&config(issuer)), None, "{issuer}");
    }
}

#[tokio::test]
async fn a_build_without_a_vendor_sign_in_opens_none_saved_by_one_that_had_it() {
    let root = tempfile::tempdir().unwrap();
    let accounts = Accounts::default();
    let sign_ins = SignIns::new(root.path(), accounts.clone());
    // As a build with Claude sign-in saved it, under its own name and
    // another, beside a sign-in of the user's own.
    let configured = BTreeMap::from([
        ("claude".to_owned(), vendor_sign_in()),
        ("claude-2".to_owned(), vendor_sign_in()),
        ("service".to_owned(), config("https://auth.example")),
    ]);
    sign_ins.configure(&configured);
    let provider = |account: &str| {
        crate::provider::Provider::new(
            "p",
            crate::provider::Api::Messages,
            "https://api.example/v1",
            Credential::Session(account.into()),
        )
    };
    assert!(sign_ins.status("service").unwrap().unavailable.is_none());
    accounts.require_ready(&provider("service")).unwrap_err();
    for account in ["claude", "claude-2"] {
        let status = sign_ins.status(account).unwrap();
        let refused = accounts.require_ready(&provider(account));
        let reason = "This build of River Pilot has no Claude sign-in";
        assert!(!status.signed_in && !status.ready, "{account}");
        assert!(status.unavailable.unwrap().contains(reason), "{account}");
        // Nothing starts a sign-in for it, and its providers say why.
        let error = sign_ins.get(account).err().unwrap();
        assert!(format!("{error:#}").contains(reason), "{account}");
        assert!(accounts.get(account).is_none(), "{account}");
        assert!(format!("{:#}", refused.unwrap_err()).contains(reason));
    }
    // Once nothing configures it, it is no longer left out.
    sign_ins.configure(&BTreeMap::from([(
        "service".to_owned(),
        config("https://auth.example"),
    )]));
    let error = accounts.require_ready(&provider("claude")).unwrap_err();
    assert!(
        format!("{error:#}").contains("No sign-in named"),
        "{error:#}"
    );
}

#[tokio::test]
async fn another_server_ends_the_session_and_a_new_name_keeps_it() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    session.reconfigure(SignInConfig {
        name: "Renamed".into(),
        ..config(&server.issuer)
    });
    assert_eq!(
        session.credentials(None).await.unwrap().access_token,
        "access-1"
    );
    session.reconfigure(config("https://auth.example/elsewhere"));
    assert!(!session.status().signed_in);
    assert!(session.credentials(None).await.is_err());
    // Back to the first server, its saved session is read again.
    session.reconfigure(config(&server.issuer));
    assert_eq!(
        session.credentials(None).await.unwrap().access_token,
        "access-1"
    );
}

#[test]
fn metadata_must_offer_the_code_flow_with_s256_at_secure_endpoints() {
    let metadata = |response_types: Value, methods: Value, endpoint: &str| {
        serde_json::from_value::<Metadata>(json!({
            "issuer": "https://auth.example",
            "authorization_endpoint": format!("{endpoint}/authorize"),
            "token_endpoint": "https://auth.example/token",
            "response_types_supported": response_types,
            "code_challenge_methods_supported": methods,
        }))
        .unwrap()
    };
    let good = metadata(json!(["code"]), json!(["S256"]), "https://auth.example");
    good.check("https://auth.example").unwrap();
    assert!(good.check("https://auth.example/other").is_err());
    for bad in [
        metadata(json!([]), json!(["S256"]), "https://auth.example"),
        metadata(json!(["token"]), json!(["S256"]), "https://auth.example"),
        metadata(json!(["code"]), json!(["plain"]), "https://auth.example"),
        metadata(json!(["code"]), json!([]), "https://auth.example"),
        metadata(json!(["code"]), json!(["S256"]), "http://auth.example"),
    ] {
        assert!(bad.check("https://auth.example").is_err(), "{bad:?}");
    }
    let omitted: Metadata = serde_json::from_value(json!({
        "issuer": "https://auth.example",
        "authorization_endpoint": "https://auth.example/authorize",
        "token_endpoint": "https://auth.example/token",
        "code_challenge_methods_supported": ["S256"],
    }))
    .unwrap();
    assert!(omitted.check("https://auth.example").is_err());
}

#[tokio::test]
async fn a_sign_in_whose_discovery_outlives_a_reconfiguration_never_starts() {
    let first = server().await;
    let second = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&first.issuer)).unwrap();
    let hold = Arc::new(tokio::sync::Notify::new());
    first.mock.lock().hold_metadata = Some(hold.clone());
    let starting = tokio::spawn({
        let session = session.clone();
        async move { session.start(Mode::Loopback).await }
    });
    until(|| session.status().pending).await;
    session.reconfigure(config(&second.issuer));
    assert!(!session.status().pending, "the reconfiguration ended it");
    hold.notify_one();
    let error = starting.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("changed meanwhile"), "{error}");
    assert!(!session.status().signed_in);
    assert!(first.mock.lock().token_requests.is_empty());
    // The account signs in to the server configured now.
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert!(url.as_str().starts_with(&second.base), "{url}");
}

/// Waits, up to five seconds, until `done` holds.
async fn until(done: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the condition held within five seconds");
}

#[tokio::test]
async fn a_sign_in_dropped_during_discovery_ends_its_attempt() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    let hold = Arc::new(tokio::sync::Notify::new());
    server.mock.lock().hold_metadata = Some(hold.clone());
    let starting = tokio::spawn({
        let session = session.clone();
        async move { session.start(Mode::Loopback).await }
    });
    until(|| session.status().pending).await;
    // The caller goes away while the server has not answered discovery.
    starting.abort();
    assert!(starting.await.unwrap_err().is_cancelled());
    assert!(
        !session.status().pending,
        "the dropped start ended its attempt"
    );
    // A new attempt starts, and the old attempt's end cannot touch it.
    server.mock.lock().hold_metadata = None;
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert!(url.as_str().starts_with(&server.base), "{url}");
    assert!(session.status().pending);
    let stale = Reserved {
        session: &session,
        generation: 0,
        armed: true,
    };
    drop(stale);
    assert!(
        session.status().pending,
        "an older attempt's guard ends nothing newer"
    );
}

#[tokio::test]
async fn a_session_s_tokens_only_ever_go_to_the_issuer_that_issued_them() {
    let first = server().await;
    let second = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&first, &root).await;
    // A refresh begun for the first server stays there even when the
    // account is pointed elsewhere while it waits.
    let hold = Arc::new(tokio::sync::Notify::new());
    first.mock.lock().hold = Some(hold.clone());
    let refreshing = tokio::spawn({
        let session = session.clone();
        async move { session.credentials(Some("access-1")).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while first.mock.lock().token_requests.len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    session.reconfigure(config(&second.issuer));
    hold.notify_one();
    // Its answer is not kept for the account configured now.
    assert!(refreshing.await.unwrap().is_err());
    assert!(!session.status().signed_in);
    assert!(second.mock.lock().token_requests.is_empty());
    // Signed out after the configuration moved on but before the session
    // was forgotten, the first server's session is revoked at the first
    // server, with its own client.
    let root = tempfile::tempdir().unwrap();
    first.mock.lock().hold = None;
    let session = signed_in(&first, &root).await;
    {
        let mut inner = session.0.inner.lock();
        *session.0.config.lock() = SignInConfig {
            client_id: "another-client".into(),
            ..config(&second.issuer)
        };
        inner.generation += 1;
    }
    session.sign_out().await.unwrap();
    assert!(second.mock.lock().revoked.is_empty());
    // The renewal the reconfiguration discarded, and the session signed
    // out, both ended at the first server, with its own client.
    let revoked = first.mock.lock().revoked.clone();
    assert_eq!(revoked.len(), 2);
    assert!(
        revoked
            .iter()
            .all(|form| form["client_id"] == "river-pilot-test")
    );
}

#[test]
fn named_endpoints_and_redirects_are_validated() {
    let server = Server {
        issuer: String::new(),
        base: "https://auth.example".into(),
        mock: Shared::default(),
    };
    named(&server).validate("named").unwrap();
    let broken: [fn(&mut SignInConfig); 8] = [
        |config| config.endpoints.as_mut().unwrap().token = "http://auth.example/token".into(),
        |config| config.endpoints.as_mut().unwrap().revocation = Some("not a url".into()),
        |config| config.redirect = Some("http://localhost:8080/callback".into()),
        |config| config.redirect = Some("https://localhost/callback".into()),
        |config| config.redirect = Some("http://example.com/callback".into()),
        |config| config.redirect = Some("http://localhost/".into()),
        |config| config.code_redirect = Some("http://named.invalid/code".into()),
        |config| {
            config
                .authorize_parameters
                .insert("state".into(), "fixed".into());
        },
    ];
    for (index, breaks) in broken.iter().enumerate() {
        let mut config = named(&server);
        breaks(&mut config);
        assert!(config.validate("named").is_err(), "case {index}");
    }
}

#[tokio::test]
async fn a_sign_in_with_named_endpoints_asks_for_no_metadata() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "named", named(&server)).unwrap();
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(
        url.as_str().split('?').next(),
        Some(format!("{}/authorize", server.base).as_str())
    );
    let redirect = Url::parse(&parameter(&url, "redirect_uri")).unwrap();
    assert_eq!(redirect.host_str(), Some("localhost"));
    assert_eq!(redirect.path(), "/callback");
    assert_eq!(parameter(&url, "scope"), "user:inference");
    assert_eq!(parameter(&url, "code"), "true");
    assert_eq!(parameter(&url, "code_challenge_method"), "S256");
    // The browser's redirect arrives at `localhost`, whichever address it
    // resolves to; no issuer comes with it, and none is promised.
    assert_eq!(approve(&server, &url, None).await, 200);
    settled(&session).await;
    assert!(session.status().ready, "{:?}", session.status());
    let exchange = server.mock.lock().token_requests[0].clone();
    assert_eq!(exchange["state"], parameter(&url, "state"));
    assert_eq!(exchange["redirect_uri"], redirect.as_str());
    // Refresh and revocation go to the named endpoints as well.
    let rotated = session.credentials(Some("access-1")).await.unwrap();
    assert_eq!(rotated.access_token, "access-2");
    session.sign_out().await.unwrap();
    let revoked = server.mock.lock().revoked.clone();
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0]["token"], "refresh-2");
}

#[tokio::test]
async fn a_code_sign_in_takes_the_code_the_page_shows() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    // A server with no code page offers no code sign-in.
    let plain = Session::open(root.path(), "plain", config(&server.issuer)).unwrap();
    assert!(!plain.status().code_sign_in);
    assert!(plain.begin_code().await.is_err());
    assert!(!plain.status().pending);

    let session = Session::open(root.path(), "named", named(&server)).unwrap();
    assert!(session.status().code_sign_in);
    let url = Url::parse(&session.begin_code().await.unwrap()).unwrap();
    assert_eq!(
        parameter(&url, "redirect_uri"),
        "https://named.invalid/oauth/code/callback"
    );
    let status = session.status();
    assert!(status.pending && status.awaiting_code, "{status:?}");
    let shown = shown_code(&server, &url);
    // A paste without its state, or from another attempt, is refused and
    // the attempt goes on; so is a desktop's relayed answer.
    let (code, state) = shown.split_once('#').unwrap();
    assert!(session.finish_code(code).is_err());
    let error = session.finish_code(&format!("{code}#another")).unwrap_err();
    assert!(error.to_string().contains("another sign-in"), "{error}");
    let relayed = Callback {
        code: code.to_owned(),
        iss: None,
    };
    assert!(session.finish_relayed(state, relayed).is_err());
    assert!(session.status().awaiting_code);
    session.finish_code(&format!("  {shown}\n")).unwrap();
    settled(&session).await;
    let status = session.status();
    assert!(status.ready && !status.awaiting_code, "{status:?}");
    let exchange = server.mock.lock().token_requests[0].clone();
    assert_eq!(
        exchange["redirect_uri"],
        "https://named.invalid/oauth/code/callback"
    );
    assert_eq!(exchange["state"], state);
    let saved = root.path().join("sign-ins/named.json");
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
        0o600
    );
    #[cfg(not(unix))]
    assert!(saved.is_file());
}

/// A server's own code page is taken only where the issuer keeps it.
#[test]
fn a_code_page_must_lie_at_the_issuer() {
    let page = |issuer: &str, page: Value| {
        let mut metadata = Endpoints::default().metadata(issuer);
        metadata.code_redirect_uri = page;
        metadata.code_page(&config(issuer)).map(String::from)
    };
    let issuer = "https://auth.example/tenant";
    for taken in [
        "https://auth.example/tenant/oauth/code",
        "https://auth.example/tenant/code",
        "https://auth.example:443/tenant/code",
    ] {
        assert!(page(issuer, json!(taken)).is_some(), "{taken}");
    }
    for refused in [
        json!("https://auth.example/tenant-other/code"),
        json!("https://auth.example/tenant/../code"),
        json!("https://auth.example/tenant/%2e%2e/code"),
        json!("https://auth.example/code"),
        json!("https://auth.example/tenant"),
        json!("https://other.example/tenant/code"),
        json!("https://auth.example.other.example/tenant/code"),
        json!("https://auth.example:8443/tenant/code"),
        json!("http://auth.example/tenant/code"),
        json!("https://user@auth.example/tenant/code"),
        json!("https://user:word@auth.example/tenant/code"),
        json!("https://auth.example/tenant/code?next=1"),
        json!("https://auth.example/tenant/code#part"),
        json!("/tenant/code"),
        json!(""),
        json!(["https://auth.example/tenant/code"]),
        json!({"uri": "https://auth.example/tenant/code"}),
        json!(7),
        json!(true),
        Value::Null,
    ] {
        assert_eq!(page(issuer, refused.clone()), None, "{refused}");
    }
    // Plain http only on this machine, as the issuer is, for a test server.
    let local = "http://127.0.0.1:9/tenant";
    assert!(page(local, json!("http://127.0.0.1:9/tenant/code")).is_some());
    assert_eq!(
        page("http://auth.example", json!("http://auth.example/code")),
        None
    );
    // An issuer with no path holds every page at its origin.
    assert!(page("https://auth.example", json!("https://auth.example/code")).is_some());
}

#[test]
fn a_pasted_answer_has_two_or_three_parts() {
    let (state, callback) = pasted_answer("  a-code#a-state \n").unwrap();
    assert_eq!(
        (state, callback.code.as_str(), callback.iss),
        ("a-state", "a-code", None)
    );
    let (state, callback) = pasted_answer("a-code#a-state#https://auth.example").unwrap();
    assert_eq!((state, callback.code.as_str()), ("a-state", "a-code"));
    assert_eq!(callback.iss.as_deref(), Some("https://auth.example"));
    for malformed in [
        "",
        "#",
        "##",
        "a-code",
        "a-code#",
        "#a-state",
        "a-code##https://auth.example",
        "#a-state#https://auth.example",
        "a-code#a-state#",
        "a-code#a-state#https://auth.example#",
        "a-code#a-state#https://auth.example#more",
    ] {
        let error = pasted_answer(malformed).unwrap_err().to_string();
        assert_eq!(
            error, "Paste the whole code the sign-in page shows, with the part after #.",
            "{malformed:?}"
        );
    }
}

/// An account set up here signs in with its server's own code page: the
/// page names the computer, the code is redeemed under the same name, and
/// the answer names its issuer.
#[tokio::test]
async fn a_code_sign_in_uses_the_page_the_servers_metadata_names() {
    let server = server().await;
    let page = open_code_page(&server);
    server.mock.lock().iss_supported = true;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    // The window offers only a page the sign-in itself names, as before.
    assert!(!session.status().code_sign_in);
    let url = Url::parse(&session.begin_code().await.unwrap()).unwrap();
    assert_eq!(parameter(&url, "redirect_uri"), page);
    let device = parameter(&url, "device_name");
    assert_eq!(device, crate::remote_control::computer_name());
    let state = parameter(&url, "state");
    assert!((32..=128).contains(&state.len()), "{}", state.len());
    assert!(
        state
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
    );
    let shown = format!("{}#{}", shown_code(&server, &url), server.issuer);
    session.finish_code(&shown).unwrap();
    settled(&session).await;
    assert!(session.status().ready, "{:?}", session.status());
    let redeemed = server.mock.lock().token_requests[0].clone();
    assert_eq!(redeemed["redirect_uri"], page);
    assert_eq!(redeemed["device_name"], device);
}

/// A server that never had the page, or turned it off, or names one that is
/// not its own, is said not to support it, and an attempt under way stays.
#[tokio::test]
async fn a_server_without_a_code_page_leaves_an_earlier_attempt_alone() {
    let server = server().await;
    open_code_page(&server);
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    let url = Url::parse(&session.begin_code().await.unwrap()).unwrap();
    for page in [
        None,
        Some(json!("https://elsewhere.example/oauth/code")),
        Some(json!({"uri": 1})),
    ] {
        server.mock.lock().code_page = page;
        let error = session.begin_code().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Test Service does not support signing in from a terminal yet"
        );
        assert!(session.status().awaiting_code);
    }
    // Unreachable is not unsupported, and leaves it alone too.
    server.mock.lock().metadata_error = Some((StatusCode::SERVICE_UNAVAILABLE, "text/plain", ""));
    let error = session.begin_code().await.unwrap_err().to_string();
    assert!(error.contains("not taking sign-ins right now"), "{error}");
    session.finish_code(&shown_code(&server, &url)).unwrap();
    settled(&session).await;
    assert!(session.status().ready);
}

/// Another try takes over from one that waits for a code, as when its
/// command was stopped, but not from a browser's, a relayed one, or one
/// whose code was pasted.
#[tokio::test]
async fn a_code_sign_in_replaces_only_one_that_waits_for_its_code() {
    let server = server().await;
    open_code_page(&server);
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    for mode in [Mode::Loopback, Mode::Relay(1234)] {
        session.start(mode).await.unwrap();
        let error = session.begin_code().await.unwrap_err().to_string();
        assert_eq!(error, "Test Service sign-in is already in progress");
        assert!(session.status().pending && !session.status().awaiting_code);
        session.cancel();
    }
    let first = Url::parse(&session.begin_code().await.unwrap()).unwrap();
    let second = Url::parse(&session.begin_code().await.unwrap()).unwrap();
    assert_ne!(parameter(&first, "state"), parameter(&second, "state"));
    // A browser sign-in takes over from none.
    assert!(session.start(Mode::Loopback).await.is_err());
    let error = session
        .finish_code(&shown_code(&server, &first))
        .unwrap_err()
        .to_string();
    assert!(error.contains("another sign-in"), "{error}");
    let hold = Arc::new(tokio::sync::Notify::new());
    server.mock.lock().hold_code = Some(hold.clone());
    session.finish_code(&shown_code(&server, &second)).unwrap();
    assert!(session.begin_code().await.is_err());
    hold.notify_one();
    settled(&session).await;
    assert!(session.status().ready, "{:?}", session.status());
}

/// A sign-in server that sends its person to another's sign-in page never
/// gets the code that page shows: the code names the server it is from.
#[tokio::test]
async fn a_code_from_another_issuer_never_reaches_this_one() {
    let honest = server().await;
    open_code_page(&honest);
    let other = server().await;
    open_code_page(&other);
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "other", config(&other.issuer)).unwrap();
    let url = Url::parse(&session.begin_code().await.unwrap()).unwrap();
    let shown = format!("{}#{}", shown_code(&honest, &url), honest.issuer);
    session.finish_code(&shown).unwrap();
    settled(&session).await;
    let status = session.status();
    assert!(!status.signed_in);
    assert_eq!(
        status.error.as_deref(),
        Some("The sign-in answer came from another issuer. Try again.")
    );
    assert!(other.mock.lock().token_requests.is_empty());
    assert!(honest.mock.lock().token_requests.is_empty());
}

/// A code that lost its end as it was copied is said to have, whichever part
/// it ends in: nothing of it is sent, and the attempt waits on for the whole
/// one. Any other is from elsewhere.
#[tokio::test]
async fn a_code_that_lost_its_end_is_called_incomplete() {
    let server = server().await;
    server.mock.lock().iss_supported = true;
    open_code_page(&server);
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    let begin = async || Url::parse(&session.begin_code().await.unwrap()).unwrap();
    let issuer = server.issuer.as_str();
    // Another issuer's ends the attempt.
    let state = parameter(&begin().await, "state");
    let longer = format!("code#{state}#{issuer}/x");
    session.finish_code(&longer).unwrap();
    settled(&session).await;
    let error = session.status().error.unwrap();
    assert!(error.contains("another issuer"), "{error}");
    // In the state, before the issuer, or in it.
    let url = begin().await;
    let shown = format!("{}#{issuer}", shown_code(&server, &url));
    let state = parameter(&url, "state");
    for (cut, says) in [
        (&state[..1], INCOMPLETE),
        (&state[..state.len() - 1], INCOMPLETE),
        (&format!("{state}x"), "another sign-in"),
        ("other", "another sign-in"),
        (&state, INCOMPLETE),
        (&format!("{state}#h"), INCOMPLETE),
        (
            &format!("{state}#{}", &issuer[..issuer.len() - 1]),
            INCOMPLETE,
        ),
    ] {
        let error = session.finish_code(&format!("code#{cut}")).unwrap_err();
        assert!(error.to_string().contains(says), "{cut}: {error}");
        assert!(session.status().awaiting_code, "{cut}");
    }
    assert!(server.mock.lock().token_requests.is_empty());
    session.finish_code(&shown).unwrap();
    settled(&session).await;
    assert!(session.status().ready, "{:?}", session.status());
}

/// A paste no code can be, though its state and issuer are right, is not
/// sent, which would use up the attempt: the whole one still signs in.
#[tokio::test]
async fn a_damaged_code_is_never_sent() {
    let server = server().await;
    open_code_page(&server);
    server.mock.lock().iss_supported = true;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    let url = Url::parse(&session.begin_code().await.unwrap()).unwrap();
    let shown = format!("{}#{}", shown_code(&server, &url), server.issuer);
    let (start, end) = shown.split_at(3);
    for damage in [
        " ",
        "\t",
        "\n",
        "\r\n",
        "\0",
        "\x7f",
        "\x1b[D",
        "\x1b[200~",
        "\u{85}",
        "\u{a0}",
        "\u{200b}",
        "\u{fffd}",
        "\u{ff03}",
    ] {
        for paste in [
            format!("{start}{damage}{end}"),
            format!("{shown}{damage}{shown}"),
        ] {
            let error = session.finish_code(&paste).unwrap_err().to_string();
            // It says nothing of the code itself.
            assert_eq!(
                error,
                "That code has a space in it, or another character no code has. Copy the whole code from the sign-in page again.",
                "{paste:?}"
            );
            assert!(session.status().awaiting_code, "{paste:?}");
        }
    }
    assert!(server.mock.lock().token_requests.is_empty());
    session.finish_code(&shown).unwrap();
    settled(&session).await;
    assert!(session.status().ready, "{:?}", session.status());
    assert_eq!(server.mock.lock().token_requests.len(), 1);
}

/// The desktop's own sign-ins ask exactly what they did, whatever the
/// server's metadata says of a code page.
#[tokio::test]
async fn a_browser_sign_in_asks_what_it_did_before_code_pages() {
    for exchanges in [false, true] {
        // The server's own page, none, and three that are no page.
        for page in ["its own", "null", "\"on\"", "[1]", "{}"] {
            let server = server().await;
            open_code_page(&server);
            {
                let mut mock = server.mock.lock();
                mock.exchanges = exchanges;
                if page != "its own" {
                    mock.code_page = serde_json::from_str(page).unwrap();
                }
            }
            let root = tempfile::tempdir().unwrap();
            let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
            let relayed = Url::parse(&session.begin_relayed(4321).await.unwrap()).unwrap();
            session.cancel();
            let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
            for url in [&relayed, &url] {
                let asked: Vec<String> = url
                    .query_pairs()
                    .map(|(name, _)| name.into_owned())
                    .collect();
                assert_eq!(
                    asked,
                    [
                        "response_type",
                        "client_id",
                        "redirect_uri",
                        "code_challenge",
                        "code_challenge_method",
                        "state"
                    ]
                );
            }
            assert_eq!(approve(&server, &url, None).await, 200);
            settled(&session).await;
            assert!(session.status().ready, "{:?}", session.status());
            let redeemed = server.mock.lock().token_requests[0].clone();
            let mut named: Vec<&str> = redeemed.keys().map(String::as_str).collect();
            named.sort_unstable();
            let mut before = vec![
                "client_id",
                "code",
                "code_verifier",
                "grant_type",
                "redirect_uri",
            ];
            if exchanges {
                before.insert(3, "device_name");
            }
            assert_eq!(named, before);
        }
    }
}

/// A name `authorizeParameters` gives this computer still loads, and goes on
/// every request in place of its own, so a server that compares them agrees.
#[tokio::test]
async fn a_configured_device_name_is_the_one_every_request_sends() {
    let server = server().await;
    open_code_page(&server);
    for (mode, exchanges) in [
        (Mode::Code, true),
        (Mode::Code, false),
        (Mode::Loopback, true),
    ] {
        server.mock.lock().exchanges = exchanges;
        server.mock.lock().token_requests.clear();
        let root = tempfile::tempdir().unwrap();
        let mut named = config(&server.issuer);
        named
            .authorize_parameters
            .insert("device_name".into(), "rack 7".into());
        named.validate("test").unwrap();
        let session = Session::open(root.path(), "test", named).unwrap();
        let url = Url::parse(&session.start(mode).await.unwrap()).unwrap();
        let names: Vec<String> = url
            .query_pairs()
            .filter(|(name, _)| name == "device_name")
            .map(|(_, value)| value.into_owned())
            .collect();
        assert_eq!(names, ["rack 7"]);
        if matches!(mode, Mode::Code) {
            session.finish_code(&shown_code(&server, &url)).unwrap();
        } else {
            assert_eq!(approve(&server, &url, None).await, 200);
        }
        settled(&session).await;
        assert!(session.status().ready, "{:?}", session.status());
        let current = session.credentials(None).await.unwrap().access_token;
        session.credentials(Some(&current)).await.unwrap();
        let sent = server.mock.lock().token_requests.clone();
        assert_eq!(sent.len(), 2, "the code, and a renewal");
        assert!(sent.iter().all(|form| form["device_name"] == "rack 7"));
    }
}

#[tokio::test]
async fn a_relayed_sign_in_follows_the_configured_redirect() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "named", named(&server)).unwrap();
    let relay = Relay::default();
    let bound = relay.bind("Test sign-in").await.unwrap();
    let port = bound.port().unwrap();
    let url = session.begin_relayed(port).await.unwrap();
    let parsed = Url::parse(&url).unwrap();
    assert_eq!(
        parameter(&parsed, "redirect_uri"),
        format!("http://localhost:{port}/callback")
    );
    let (delivered, received) = oneshot::channel();
    relay
        .start(
            bound,
            &url,
            Duration::from_secs(5),
            "Test sign-in".into(),
            move |state, callback| async move {
                let _ = delivered.send((state, callback));
            },
        )
        .await
        .unwrap();
    // The default path is not this sign-in's callback.
    let wrong = format!(
        "http://127.0.0.1:{port}/auth/callback?code=x&state={}",
        parameter(&parsed, "state")
    );
    assert_eq!(reqwest::get(wrong).await.unwrap().status(), 400);
    assert_eq!(approve(&server, &parsed, None).await, 200);
    let (state, callback) = received.await.unwrap();
    session.finish_relayed(&state, callback.unwrap()).unwrap();
    settled(&session).await;
    assert!(session.status().ready);
}

/// A full reset revokes every configured sign-in first, each as its own
/// sign-out revokes it (`local_history::revoke_sign_ins`), and removes no
/// file: the reset removes them (`reset_fs`).
#[tokio::test]
async fn revoke_all_for_reset_revokes_every_configured_sign_in() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let sign_ins = SignIns::new(root.path(), Accounts::default());
    sign_ins.configure(&BTreeMap::from([(
        "test".to_owned(),
        config(&server.issuer),
    )]));
    let session = sign_ins.get("test").unwrap();
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    assert!(session.status().ready, "{:?}", session.status());
    sign_ins.revoke_all_for_reset().await;
    assert!(!session.status().signed_in, "{:?}", session.status());
    assert!(
        root.path().join("sign-ins/test.json").exists(),
        "the reset removes it"
    );
    let revoked = server.mock.lock().revoked.clone();
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0]["token"], "refresh-1");
}

/// A full reset revokes every saved grant by what it is: one whose
/// configuration was removed (retired in this process), one saved under
/// an account no configuration names after a restart, and one whose
/// account is configured now for another client, each with the issuer and
/// client it saved.
#[tokio::test]
async fn revoke_all_for_reset_revokes_grants_no_configuration_holds() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let sign_ins = SignIns::new(root.path(), Accounts::default());
    sign_ins.configure(&BTreeMap::from([(
        "test".to_owned(),
        config(&server.issuer),
    )]));
    let session = sign_ins.get("test").unwrap();
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    // Its configuration removed: retired, its session kept.
    sign_ins.configure(&BTreeMap::new());
    sign_ins.revoke_all_for_reset().await;
    assert_eq!(server.mock.lock().revoked.len(), 1);
    // After a restart no configuration names it at all.
    let restarted = tempfile::tempdir().unwrap();
    drop(signed_in(&server, &restarted).await);
    SignIns::new(restarted.path(), Accounts::default())
        .revoke_all_for_reset()
        .await;
    assert_eq!(server.mock.lock().revoked.len(), 2);
    // Configured now for another client: the saved grant is still revoked.
    let changed = tempfile::tempdir().unwrap();
    drop(signed_in(&server, &changed).await);
    let other = SignIns::new(changed.path(), Accounts::default());
    let mut config = config(&server.issuer);
    config.client_id = "another-client".into();
    other.configure(&BTreeMap::from([("test".to_owned(), config)]));
    other.revoke_all_for_reset().await;
    assert_eq!(server.mock.lock().revoked.len(), 3);
}

/// A configured session that no longer holds its credentials (a sign-out
/// that could not remove its file) does not hide the grant saved there: a
/// full reset still revokes it, with the configured session's endpoints.
#[tokio::test]
async fn revoke_all_for_reset_revokes_a_grant_its_session_no_longer_holds() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let sign_ins = SignIns::new(root.path(), Accounts::default());
    sign_ins.configure(&BTreeMap::from([(
        "test".to_owned(),
        config(&server.issuer),
    )]));
    let session = sign_ins.get("test").unwrap();
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    // Its credentials gone from memory, its file still there.
    session.revoke_for_reset().await.unwrap();
    assert!(!session.holds_credentials());
    assert!(root.path().join("sign-ins/test.json").exists());
    let before = server.mock.lock().revoked.len();
    sign_ins.revoke_all_for_reset().await;
    assert_eq!(server.mock.lock().revoked.len(), before + 1);
}

/// The copies of the store River Pilot set aside hold grants of their own, which
/// a full reset removes with them: revoked first, with what they saved.
#[tokio::test]
async fn revoke_all_for_reset_revokes_the_grants_of_set_aside_copies() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let copy = root.path().join("before-mac-move-1700000000");
    std::fs::create_dir_all(&copy).unwrap();
    let saved = tempfile::tempdir().unwrap();
    drop(signed_in(&server, &saved).await);
    std::fs::create_dir_all(copy.join("sign-ins")).unwrap();
    let bytes = std::fs::read(saved.path().join("sign-ins/test.json")).unwrap();
    crate::private_file::write(&copy.join("sign-ins/test.json"), &bytes, "OAuth sign-in").unwrap();
    let before = server.mock.lock().revoked.len();
    SignIns::new(root.path(), Accounts::default())
        .revoke_all_for_reset()
        .await;
    assert_eq!(server.mock.lock().revoked.len(), before + 1);
}

/// Coming back from a version that encrypts the saved session: still signed
/// in, and the next save is one that every version reads.
#[tokio::test]
async fn an_encrypted_session_stays_signed_in_and_is_saved_plain_again() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let keys = crate::saved_session::tests::keys_in(root.path());
    drop(signed_in(&server, &root).await);
    let path = root.path().join("sign-ins/test.json");
    keys.seal(&path);
    let sealed = fs_err::read(&path).unwrap();
    assert!(serde_json::from_slice::<Stored>(&sealed).is_err());

    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert!(session.status().ready, "{:?}", session.status());
    assert_eq!(
        fs_err::read(&path).unwrap(),
        sealed,
        "reading changes nothing"
    );
    let renewed = session.credentials(Some("access-1")).await.unwrap();
    assert_eq!(renewed.access_token, "access-2");
    let saved: Stored = serde_json::from_slice(&fs_err::read(&path).unwrap()).unwrap();
    assert_eq!(saved.access_token, "access-2");
}

/// The key gone or the file damaged: the account asks for a new sign-in, and
/// only that or a sign-out touches the file.
#[tokio::test]
async fn a_session_that_cannot_be_read_waits_for_a_new_sign_in() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("sign-ins/test.json");
    let keys = crate::saved_session::tests::keys_in(root.path());
    drop(signed_in(&server, &root).await);
    keys.seal(&path);
    drop(keys);
    let unreadable = fs_err::read(&path).unwrap();
    let reopen = || Session::open(root.path(), "test", config(&server.issuer)).unwrap();

    let session = reopen();
    let asks = |session: &Session| {
        let status = session.status();
        let revision = session.source_revision();
        assert!(
            revision.signed_in && revision.requires_reauth,
            "{revision:?}"
        );
        status.signed_in
            && status.requires_reauth
            && !status.ready
            && status
                .error
                .is_some_and(|error| error.contains("could not be read"))
            && crate::providers::Account::readiness(session)
                == crate::providers::Readiness::RequiresReauth
    };
    assert!(asks(&session), "{:?}", session.status());
    let error = session.credentials(None).await.err().unwrap().to_string();
    assert!(error.contains("could not be read"), "{error}");
    session.start(Mode::Loopback).await.unwrap();
    session.cancel();
    assert!(asks(&session), "{:?}", session.status());
    assert_eq!(fs_err::read(&path).unwrap(), unreadable);

    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    assert!(session.status().ready && session.status().error.is_none());
    assert!(reopen().status().ready);

    crate::private_file::write(&path, &unreadable, "test").unwrap();
    let session = reopen();
    session.sign_out().await.unwrap();
    assert!(!session.status().signed_in, "{:?}", session.status());
    // Left behind by a sign-out that could not remove it, it asks for nothing.
    crate::private_file::write(&path, &unreadable, "test").unwrap();
    assert!(!reopen().status().signed_in);
}

/// A sign-in over a file that could not be read, stopped once its session has
/// replaced that file, which nothing here could put back.
async fn stopped_while_replacing(server: &Server, root: &TempDir) -> (SignIns, Session, Arc<Gate>) {
    let path = root.path().join("sign-ins/test.json");
    fs_err::create_dir_all(path.parent().unwrap()).unwrap();
    crate::private_file::write(&path, b"unreadable", "test").unwrap();
    let sign_ins = SignIns::new(root.path(), Accounts::default());
    sign_ins.configure(&BTreeMap::from([(
        "test".to_owned(),
        config(&server.issuer),
    )]));
    let session = sign_ins.get("test").unwrap();
    let gate = session.gate("save:written");
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(server, &url, Some(&server.issuer)).await, 200);
    tokio::time::timeout(Duration::from_secs(5), gate.reached.notified())
        .await
        .expect("the session is saved");
    (sign_ins, session, gate)
}

/// Lets the save go on once `other`, which ran beside it, had time to finish
/// if it did not wait for the save.
async fn release_after<T>(gate: &Gate, other: tokio::task::JoinHandle<T>) -> T {
    for _ in 0..20 {
        if other.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    gate.release.notify_one();
    other.await.unwrap()
}

#[tokio::test]
async fn a_cancel_that_comes_too_late_keeps_the_new_session() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let (_sign_ins, session, gate) = stopped_while_replacing(&server, &root).await;
    session.cancel();
    gate.release.notify_one();
    settled(&session).await;
    assert!(session.status().ready, "{:?}", session.status());
    let reopened = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert!(reopened.status().ready, "{:?}", reopened.status());
}

/// An account taken out of the settings while its new session is being saved
/// keeps that session on disk, for when it is configured again.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_removed_during_a_save_keeps_the_new_session() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let (sign_ins, _session, gate) = stopped_while_replacing(&server, &root).await;
    let sign_ins = Arc::new(sign_ins);
    let removing = {
        let sign_ins = sign_ins.clone();
        tokio::task::spawn_blocking(move || sign_ins.configure(&BTreeMap::new()))
    };
    release_after(&gate, removing).await;
    let reopened = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert!(reopened.status().ready, "{:?}", reopened.status());
    sign_ins.configure(&BTreeMap::from([(
        "test".to_owned(),
        config(&server.issuer),
    )]));
    let status = sign_ins.get("test").unwrap().status();
    assert!(status.ready, "{status:?}");
    assert!(server.mock.lock().revoked.is_empty());
}

/// A full reset during a save revokes the session being saved and leaves its
/// file to the reset.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_reset_during_a_save_revokes_the_new_session() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let (_sign_ins, session, gate) = stopped_while_replacing(&server, &root).await;
    let resetting = tokio::spawn(async move { session.revoke_for_reset().await });
    release_after(&gate, resetting).await.unwrap();
    let revoked = server.mock.lock().revoked.clone();
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0]["token"], "refresh-1");
    assert!(root.path().join("sign-ins/test.json").exists());
}

/// A full reset reads encrypted grants too, in the data directory and in the
/// copies set aside, so it revokes them before it removes them.
#[tokio::test]
async fn revoke_all_for_reset_revokes_encrypted_grants() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let keys = crate::saved_session::tests::keys_in(root.path());
    drop(signed_in(&server, &root).await);
    let path = root.path().join("sign-ins/test.json");
    let copy = root
        .path()
        .join("before-mac-move-1700000000/sign-ins/test.json");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    crate::private_file::write(&copy, &bytes, "test").unwrap();
    keys.seal(&path);
    keys.seal(&copy);
    SignIns::new(root.path(), Accounts::default())
        .revoke_all_for_reset()
        .await;
    assert_eq!(server.mock.lock().revoked.len(), 2);
}

/// The token requests the server received of `grant`.
fn requests_of(server: &Server, grant: &str) -> Vec<HashMap<String, String>> {
    server
        .mock
        .lock()
        .token_requests
        .iter()
        .filter(|form| form.get("grant_type").map(String::as_str) == Some(grant))
        .cloned()
        .collect()
}

/// A server whose metadata offers token exchange makes another computer's
/// session from this one's current access token, named for that computer;
/// one that does not, or answers `unsupported_grant_type` as a server from
/// before it does, has not yet, and a refusal or an outage says so. Only
/// such a server hears each computer's name.
#[tokio::test]
async fn a_server_that_offers_token_exchange_makes_another_computers_session() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    assert!(!session.exchanges().await.unwrap());
    assert!(matches!(
        session.exchange("vm-1").await,
        Err(ExchangeError::Unsupported(_))
    ));
    assert!(requests_of(&server, TOKEN_EXCHANGE).is_empty());
    assert!(
        server
            .mock
            .lock()
            .token_requests
            .iter()
            .all(|form| !form.contains_key("device_name")),
        "a server that exchanges nothing is not told the computer's name"
    );

    // The server starts to: its metadata is read again rather than cached.
    server.mock.lock().exchanges = true;
    assert!(session.exchanges().await.unwrap());
    let current = session.0.inner.lock().credentials.clone().unwrap();
    let exchanged = session.exchange("vm-1").await.unwrap();
    assert_eq!(exchanged.epoch, current.sign_in_id);
    assert!(exchanged.epoch.is_some());
    let grant = exchanged.grant;
    let asked = requests_of(&server, TOKEN_EXCHANGE);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["subject_token"], current.access_token);
    assert_eq!(asked[0]["subject_token_type"], ACCESS_TOKEN_TYPE);
    assert_eq!(asked[0]["requested_token_type"], ACCESS_TOKEN_TYPE);
    assert_eq!(asked[0]["device_name"], "vm-1");
    assert_eq!(asked[0]["client_id"], "river-pilot-test");
    // The new session is another one, and this one's is unchanged.
    assert_ne!(grant.access_token.expose(), current.access_token);
    assert!(grant.refresh_token.is_some());
    assert_eq!(
        (grant.issuer.as_str(), grant.client_id.as_str()),
        (server.issuer.as_str(), "river-pilot-test")
    );
    assert_eq!(
        session
            .0
            .inner
            .lock()
            .credentials
            .as_ref()
            .unwrap()
            .access_token,
        current.access_token
    );
    // Neither a log nor a panic shows it.
    let shown = format!("{grant:?}");
    assert!(!shown.contains(grant.access_token.expose()), "{shown}");
    assert!(
        !shown.contains(grant.refresh_token.as_ref().unwrap().expose()),
        "{shown}"
    );
    // Renewing now tells the server this computer's name.
    session
        .0
        .inner
        .lock()
        .credentials
        .as_mut()
        .unwrap()
        .expires_at = Some(0);
    SessionAuth::credentials(&session, None).await.unwrap();
    let renewals = requests_of(&server, "refresh_token");
    assert_eq!(
        renewals.last().unwrap().get("device_name"),
        Some(&crate::remote_control::computer_name())
    );

    for (answer, expected) in [
        ((400, "unsupported_grant_type"), "unsupported"),
        ((400, "invalid_grant"), "refused"),
        ((401, "invalid_client"), "refused"),
        ((403, "access_denied"), "refused"),
        ((503, "temporarily_unavailable"), "transient"),
    ] {
        server.mock.lock().exchange_error = Some(answer);
        let kind = match session.exchange("vm-1").await {
            Err(ExchangeError::Unsupported(_)) => "unsupported",
            Err(ExchangeError::Refused(message)) => {
                // Only the code is read: what the server wrote is not kept.
                assert!(!message.contains("said the server"), "{message}");
                assert!(!message.contains("LEAKED"), "{message}");
                "refused"
            }
            Err(ExchangeError::Transient(_)) => "transient",
            Err(ExchangeError::Superseded(_)) => "superseded",
            Ok(_) => "made",
        };
        assert_eq!(kind, expected, "{answer:?}");
    }
    // A session another computer did not keep is revoked.
    server.mock.lock().exchange_error = None;
    let unkept = session.exchange("vm-2").await.unwrap().grant;
    session.revoke_grant(&unkept).await.unwrap();
    assert_eq!(
        server.mock.lock().revoked.last().unwrap()["token"],
        unkept.refresh_token.as_ref().unwrap().expose()
    );
    // One without a refresh token is revoked by its access token.
    let mut bare = session.exchange("vm-3").await.unwrap().grant;
    bare.refresh_token = None;
    session.revoke_grant(&bare).await.unwrap();
    let asked = server.mock.lock().revoked.last().unwrap().clone();
    assert_eq!(asked["token"], bare.access_token.expose());
    assert_eq!(asked["token_type_hint"], "access_token");
    // A server that cannot be told says so, for the caller to try again.
    server.mock.lock().revoke_unavailable = 1;
    let failed = session.exchange("vm-4").await.unwrap().grant;
    assert!(session.revoke_grant(&failed).await.is_err());
    session.revoke_grant(&failed).await.unwrap();
}

#[tokio::test]
async fn oauth_requests_send_official_client_user_agent_only_to_preset_services() {
    let oauth_hosts: std::collections::BTreeSet<String> = crate::provider::presets()
        .iter()
        .filter_map(|preset| preset.oauth.as_ref().map(|oauth| oauth.issuer.as_str()))
        .filter_map(|issuer| reqwest::Url::parse(issuer).ok())
        .filter_map(|url| url.host_str().map(str::to_owned))
        .collect();
    assert!(
        oauth_hosts.len() >= 2,
        "expected every shipped OAuth preset issuer host to be tested, got: {oauth_hosts:?}"
    );
    for hosted_host in &oauth_hosts {
        assert!(
            crate::provider::is_preset_service_url(&format!(
                "https://{hosted_host}/.well-known/oauth-authorization-server"
            )),
            "preset OAuth host {hosted_host} must match metadata URL"
        );
        assert!(
            crate::provider::is_preset_service_url(&format!("https://{hosted_host}/oauth/token")),
            "preset OAuth host {hosted_host} must match token URL"
        );
        assert!(
            crate::provider::is_preset_service_url(&format!(
                "https://{hosted_host}:443/oauth/revoke"
            )),
            "preset OAuth host {hosted_host} must match explicit :443 revoke URL"
        );
        for rejected in [
            format!("http://{hosted_host}/oauth/token"),
            format!("https://{hosted_host}:8443/oauth/token"),
            format!("https://{hosted_host}.evil.example/oauth/token"),
        ] {
            assert!(
                !crate::provider::is_preset_service_url(&rejected),
                "must not send client UA to {rejected}"
            );
        }
    }
    assert!(!crate::provider::is_preset_service_url(
        "https://auth.example.com/.well-known/oauth-authorization-server"
    ));

    // 1. Third-party OAuth issuer receives NO River Pilot User-Agent header.
    let third_party_server = server().await;
    let third_party_root = tempfile::tempdir().unwrap();
    let third_party_session = signed_in(&third_party_server, &third_party_root).await;
    third_party_session
        .0
        .inner
        .lock()
        .credentials
        .as_mut()
        .unwrap()
        .expires_at = Some(0);
    SessionAuth::credentials(&third_party_session, None)
        .await
        .unwrap();
    third_party_session.sign_out().await.unwrap();
    let third_party_uas = third_party_server.mock.lock().user_agents.clone();
    assert!(
        third_party_uas.iter().any(|(ep, _)| *ep == "metadata")
            && third_party_uas
                .iter()
                .filter(|(ep, _)| *ep == "token")
                .count()
                >= 2
            && third_party_uas.iter().any(|(ep, _)| *ep == "revoke"),
        "expected full OAuth lifecycle calls: {third_party_uas:?}"
    );
    for (endpoint, ua) in &third_party_uas {
        assert_eq!(
            ua, &None,
            "third-party OAuth {endpoint} request must not receive River Pilot User-Agent"
        );
    }

    // 2. Built-in hosted service OAuth endpoints carry the version-derived
    //    River Pilot User-Agent across metadata discovery, token exchange,
    //    refresh, and revocation.
    let hosted_server = server().await;
    let hosted_root = tempfile::tempdir().unwrap();
    let hosted_session =
        Session::open(hosted_root.path(), "test", config(&hosted_server.issuer)).unwrap();
    hosted_session
        .0
        .test_send_user_agent
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let url = Url::parse(&hosted_session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(
        approve(&hosted_server, &url, Some(&hosted_server.issuer)).await,
        200
    );
    settled(&hosted_session).await;
    assert!(
        hosted_session.status().ready,
        "{:?}",
        hosted_session.status()
    );
    hosted_session
        .0
        .inner
        .lock()
        .credentials
        .as_mut()
        .unwrap()
        .expires_at = Some(0);
    SessionAuth::credentials(&hosted_session, None)
        .await
        .unwrap();
    hosted_session.sign_out().await.unwrap();

    let expected = Some(river_pilot_harness::build::user_agent());
    let observed = hosted_server.mock.lock().user_agents.clone();
    assert!(
        observed.iter().any(|(ep, _)| *ep == "metadata"),
        "expected metadata discovery call: {observed:?}"
    );
    assert!(
        observed.iter().filter(|(ep, _)| *ep == "token").count() >= 2,
        "expected token exchange and refresh calls: {observed:?}"
    );
    assert!(
        observed.iter().any(|(ep, _)| *ep == "revoke"),
        "expected revocation call: {observed:?}"
    );
    for (endpoint, ua) in &observed {
        assert_eq!(
            ua, &expected,
            "hosted service OAuth {endpoint} request must carry River Pilot User-Agent"
        );
    }
}

/// A computer keeps a session a linked host made for it as its own, saved
/// privately, renewed and signed out of like one signed in here, and says
/// which host signed it in. It takes one only while it lacks a working
/// session; a hand-off delivered again is answered as done. Signing out
/// stops linked hosts from signing it in again until the person signs in,
/// here or by their word on the linked host.
#[tokio::test]
async fn a_computer_keeps_the_session_a_linked_host_made_for_it_as_its_own() {
    let server = server().await;
    server.mock.lock().exchanges = true;
    let laptop = tempfile::tempdir().unwrap();
    let laptop = signed_in(&server, &laptop).await;
    let root = tempfile::tempdir().unwrap();
    let vm = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    let epoch = laptop.sign_in_id();
    let by = |handoff: &str| SignedInBy {
        host: "laptop-host".into(),
        name: "Laptop".into(),
        handoff: handoff.into(),
        epoch: epoch.clone(),
    };
    let standing_for = |explicit: bool| {
        vm.standing(
            "laptop-host",
            epoch.as_deref(),
            &server.issuer,
            "river-pilot-test",
            explicit,
        )
        .unwrap()
    };
    let standing = standing_for(false);
    assert!(standing.wanted && !standing.signed_in, "{standing:?}");
    // Not for another server than the one it is set up for.
    let other = vm
        .standing(
            "laptop-host",
            epoch.as_deref(),
            "https://elsewhere.example",
            "river-pilot-test",
            false,
        )
        .unwrap();
    assert!(!other.wanted && other.reason.is_some(), "{other:?}");

    let grant = laptop.exchange("vm").await.unwrap().grant;
    vm.adopt(grant.clone(), by("first"), false).await.unwrap();
    let status = vm.status();
    assert!(status.ready, "{status:?}");
    assert_eq!(status.signed_in_by.as_deref(), Some("Laptop"));
    let file = root.path().join("sign-ins/test.json");
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    #[cfg(not(unix))]
    assert!(file.is_file());
    let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["access_token"], grant.access_token.expose());
    assert_eq!(saved["signed_in_by"]["name"], "Laptop");
    // Delivered again: done. Another hand-off while it works: refused.
    vm.adopt(grant.clone(), by("first"), false).await.unwrap();
    let another = laptop.exchange("vm").await.unwrap().grant;
    assert!(vm.adopt(another, by("second"), false).await.is_err());
    let standing = standing_for(false);
    assert!(standing.signed_in && !standing.wanted, "{standing:?}");
    assert_eq!(standing.signed_in_by, Some(by("first")));
    // It renews as its own, and still says who signed it in.
    vm.0.inner.lock().credentials.as_mut().unwrap().expires_at = Some(0);
    SessionAuth::credentials(&vm, None).await.unwrap();
    assert_eq!(vm.status().signed_in_by.as_deref(), Some("Laptop"));

    // Signed out: no linked host signs it in on its own, only on the
    // person's word, and a sign-in here lifts that.
    vm.sign_out().await.unwrap();
    let standing = standing_for(false);
    assert!(standing.declined && !standing.wanted, "{standing:?}");
    let refused = laptop.exchange("vm").await.unwrap().grant;
    assert!(vm.adopt(refused, by("third"), false).await.is_err());
    assert!(standing_for(true).wanted);
    let asked = laptop.exchange("vm").await.unwrap().grant;
    vm.adopt(asked, by("fourth"), true).await.unwrap();
    assert!(vm.status().ready);
    assert!(!standing_for(false).declined);
    // A session the server ended while the laptop's sign-in went on is not
    // replaced on its own, so a revocation there holds; one that ended
    // with the laptop's own sign-in (another sign-in there now) is, and the
    // person's word replaces either.
    vm.0.inner
        .lock()
        .credentials
        .as_mut()
        .unwrap()
        .requires_reauth = true;
    let standing = standing_for(false);
    assert!(standing.ended && !standing.wanted, "{standing:?}");
    assert!(standing_for(true).wanted);
    let renewed = vm
        .standing(
            "laptop-host",
            Some("a later sign-in"),
            &server.issuer,
            "river-pilot-test",
            false,
        )
        .unwrap();
    assert!(renewed.wanted && !renewed.ended, "{renewed:?}");
    let other_host = vm
        .standing(
            "desk-host",
            Some("a later sign-in"),
            &server.issuer,
            "river-pilot-test",
            false,
        )
        .unwrap();
    assert!(other_host.ended && !other_host.wanted, "{other_host:?}");
    vm.sign_out().await.unwrap();
    let url = Url::parse(&vm.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&vm).await;
    assert!(vm.status().ready && vm.status().signed_in_by.is_none());
    assert!(
        !root.path().join("sign-ins/test.declined").exists(),
        "a sign-in here lifts the sign-out"
    );
}

/// Waits until `done`, failing after five seconds.
async fn until_done(what: &str, done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} never happened");
}

/// A sign-out always wins over a session a linked host is handing over,
/// whichever step the hand-off has reached: one not yet saved is refused,
/// one saved already ends with the sign-out, revoked at the server, and
/// neither lifts the sign-out, so linked hosts do not sign the computer in
/// again on their own; the person's word on a linked host does.
#[tokio::test]
async fn a_sign_out_wins_over_a_hand_off_at_every_step() {
    let server = server().await;
    server.mock.lock().exchanges = true;
    let laptop_root = tempfile::tempdir().unwrap();
    let laptop = signed_in(&server, &laptop_root).await;
    let epoch = laptop.sign_in_id();
    for (step, explicit) in [
        ("adopt:entered", false),
        ("adopt:locked", false),
        ("adopt:checked", false),
        ("adopt:persisted", false),
        ("adopt:entered", true),
        ("adopt:locked", true),
        ("adopt:checked", true),
        ("adopt:persisted", true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let vm = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
        let grant = laptop.exchange("vm").await.unwrap().grant;
        let gate = vm.gate(step);
        let by = SignedInBy {
            host: "laptop-host".into(),
            name: "Laptop".into(),
            handoff: format!("{step}-{explicit}"),
            epoch: epoch.clone(),
        };
        let adopting = tokio::spawn({
            let (vm, grant) = (vm.clone(), grant.clone());
            async move { vm.adopt(grant, by, explicit).await }
        });
        gate.reached.notified().await;
        let signing_out = tokio::spawn({
            let vm = vm.clone();
            async move { vm.sign_out().await }
        });
        until_done("the sign-out", || vm.is_declined()).await;
        gate.release.notify_one();
        let adopted = adopting.await.unwrap();
        signing_out.await.unwrap().unwrap();
        let case = format!("{step}, explicit: {explicit}");
        assert_eq!(adopted.is_ok(), step == "adopt:persisted", "{case}");
        // Signed out, and it stays so for linked hosts.
        assert!(!vm.status().signed_in, "{case}");
        assert!(vm.is_declined(), "{case}");
        assert!(
            root.path().join("sign-ins/test.declined").exists(),
            "{case}"
        );
        assert!(!root.path().join("sign-ins/test.json").exists(), "{case}");
        let standing = vm
            .standing(
                "laptop-host",
                epoch.as_deref(),
                &server.issuer,
                "river-pilot-test",
                false,
            )
            .unwrap();
        assert!(
            standing.declined && !standing.wanted,
            "{case}: {standing:?}"
        );
        // The session handed over ended at the server either way: by the
        // sign-out when it was saved first, else by the refusal.
        let revoked = server.mock.lock().revoked.clone();
        assert!(
            revoked
                .iter()
                .any(|form| form["token"] == grant.refresh_token.as_ref().unwrap().expose()),
            "{case}"
        );
        // Signed out again: the next automatic hand-off is refused.
        let next = laptop.exchange("vm").await.unwrap().grant;
        let by = SignedInBy {
            host: "laptop-host".into(),
            name: "Laptop".into(),
            handoff: format!("{step}-{explicit}-next"),
            epoch: epoch.clone(),
        };
        assert!(vm.adopt(next, by, false).await.is_err(), "{case}");
    }
}

/// A token exchange takes the token, its server and its sign-in as one: a
/// sign-out while the server answers hands nothing over, and the session
/// it made ends at the server.
#[tokio::test]
async fn an_exchange_answered_after_a_sign_out_hands_nothing_over() {
    let server = server().await;
    server.mock.lock().exchanges = true;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    let gate = session.gate("exchange:answered");
    let exchanging = tokio::spawn({
        let session = session.clone();
        async move { session.exchange("vm").await }
    });
    gate.reached.notified().await;
    session.sign_out().await.unwrap();
    gate.release.notify_one();
    let result = exchanging.await.unwrap();
    let Err(ExchangeError::Superseded(grant)) = result else {
        panic!("{result:?}");
    };
    let made = requests_of(&server, TOKEN_EXCHANGE).len();
    assert_eq!(made, 1);
    // Handed back for the caller to end, and ended.
    assert_eq!(server.mock.lock().revoked.len(), 1);
    session.revoke_grant(&grant).await.unwrap();
    assert_eq!(server.mock.lock().revoked.len(), 2);
}

/// A computer signed in with a session that has no refresh token, as a
/// linked host may hand over, revokes its access token when it signs out.
#[tokio::test]
async fn signing_out_of_a_session_without_a_refresh_token_revokes_its_access_token() {
    let server = server().await;
    server.mock.lock().exchanges = true;
    let laptop_root = tempfile::tempdir().unwrap();
    let laptop = signed_in(&server, &laptop_root).await;
    let root = tempfile::tempdir().unwrap();
    let vm = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    let mut grant = laptop.exchange("vm").await.unwrap().grant;
    grant.refresh_token = None;
    let by = SignedInBy {
        host: "laptop-host".into(),
        name: "Laptop".into(),
        handoff: "h".into(),
        epoch: laptop.sign_in_id(),
    };
    vm.adopt(grant.clone(), by, false).await.unwrap();
    vm.sign_out().await.unwrap();
    let revoked = server.mock.lock().revoked.last().unwrap().clone();
    assert_eq!(revoked["token"], grant.access_token.expose());
    assert_eq!(revoked["token_type_hint"], "access_token");
}

/// A sign-in in the browser that finishes after a sign-out keeps nothing,
/// and ends at the server the session it was issued.
#[tokio::test]
async fn a_browser_sign_in_overtaken_by_a_sign_out_ends_what_it_was_issued() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    let gate = session.gate("login:issued");
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    gate.reached.notified().await;
    let issued = server.mock.lock().refresh_tokens.last().cloned().unwrap();
    session.sign_out().await.unwrap();
    gate.release.notify_one();
    until_done("the issued session to end", || {
        server
            .mock
            .lock()
            .revoked
            .iter()
            .any(|form| form["token"] == issued)
    })
    .await;
    assert!(!session.status().signed_in);
    assert!(!root.path().join("sign-ins/test.json").exists());
}

/// A renewal that lost to a sign-out, whose session the server cannot be
/// told to end at first, keeps it to end, says so, and ends it once the
/// server answers.
#[tokio::test]
async fn a_renewal_overtaken_by_a_sign_out_ends_its_session_once_the_server_answers() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    let hold = Arc::new(tokio::sync::Notify::new());
    server.mock.lock().hold_issued = Some(hold.clone());
    let refreshing = tokio::spawn({
        let session = session.clone();
        async move { session.credentials(Some("access-1")).await }
    });
    until_done("the server to rotate the token", || {
        server
            .mock
            .lock()
            .refresh_tokens
            .iter()
            .any(|token| token == "refresh-2")
    })
    .await;
    session.sign_out().await.unwrap();
    server.mock.lock().revoke_unavailable = 1;
    hold.notify_one();
    assert!(refreshing.await.unwrap().is_err());
    let said = session.status().error.unwrap_or_default();
    assert!(said.contains("could not be ended"), "{said}");
    assert!(
        server
            .mock
            .lock()
            .refresh_tokens
            .contains(&"refresh-2".to_owned())
    );
    // The next try reaches the server.
    session.retry_ends().await;
    assert!(server.mock.lock().refresh_tokens.is_empty());
    assert!(
        session.status().error.is_none(),
        "{:?}",
        session.status().error
    );
}

/// An epoch given out to a linked host (`Standing::version`) is kept on
/// disk first: after a restart the epoch starts no lower, so a sign-out
/// since moves it past the one given out, and a hand-off that carries it
/// is refused, whatever was set up again since.
#[tokio::test]
async fn an_epoch_given_out_before_a_restart_never_matches_after_a_sign_out() {
    let server = server().await;
    server.mock.lock().exchanges = true;
    let laptop_root = tempfile::tempdir().unwrap();
    let laptop = signed_in(&server, &laptop_root).await;
    let root = tempfile::tempdir().unwrap();
    let vm = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    // Epochs moved on in memory only: set up elsewhere and back, and
    // elsewhere again.
    let mut elsewhere = config(&server.issuer);
    elsewhere.issuer = "https://elsewhere.example".into();
    for _ in 0..3 {
        vm.reconfigure(elsewhere.clone());
        vm.reconfigure(config(&server.issuer));
    }
    vm.reconfigure(elsewhere.clone());
    let given = vm
        .standing(
            "laptop-host",
            None,
            &server.issuer,
            "river-pilot-test",
            true,
        )
        .unwrap()
        .version
        .unwrap();
    assert_eq!(given, 7);
    drop(vm);
    // The restart, a sign-out, and as many changes since as would bring a
    // count that started again from what was saved back to the one given
    // out.
    let vm = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert!(vm.epoch() >= given);
    vm.sign_out().await.unwrap();
    for _ in 0..3 {
        vm.reconfigure(elsewhere.clone());
        vm.reconfigure(config(&server.issuer));
    }
    assert_ne!(vm.epoch(), given);
    let grant = laptop.exchange("vm").await.unwrap().grant;
    let by = SignedInBy {
        host: "laptop-host".into(),
        name: "Laptop".into(),
        handoff: "late".into(),
        epoch: laptop.sign_in_id(),
    };
    assert!(vm.adopt_since(grant, by, true, given).await.is_err());
    assert!(!vm.status().signed_in);
    assert!(vm.is_declined());
}

/// A session a sign-in could not end at the server, as `Session::end`
/// keeps it.
fn unended(server: &Server, refresh: &str) -> Stored {
    Stored {
        issuer: server.issuer.clone(),
        client_id: "river-pilot-test".into(),
        access_token: format!("access-for-{refresh}"),
        refresh_token: Some(refresh.into()),
        expires_at: None,
        requires_reauth: false,
        blocked: false,
        explained: false,
        signed_in_by: None,
        sign_in_id: None,
        epoch: 0,
    }
}

/// A session kept to end later is ended at the server that issued it,
/// even once the sign-in is set up for another one: never at the other.
#[tokio::test]
async fn a_session_kept_to_end_later_ends_at_the_server_that_issued_it() {
    let first = server().await;
    let second = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&first.issuer)).unwrap();
    first.mock.lock().revoke_unavailable = 1;
    session
        .end(&config(&first.issuer), unended(&first, "refresh-old"))
        .await;
    assert!(session.status().error.is_some());
    // Set up for the other server with its endpoints named, which a retry
    // with the configuration of now would send the token to.
    session.reconfigure(named(&second));
    session.retry_ends().await;
    assert!(
        first
            .mock
            .lock()
            .revoked
            .iter()
            .any(|form| form["token"] == "refresh-old")
    );
    assert!(second.mock.lock().revoked.is_empty());
    assert!(
        session.status().error.is_none(),
        "{:?}",
        session.status().error
    );
}

/// A try that fails again changes nothing, so it says nothing: the linked
/// hosts' watcher, which tries again at each change, is not set off.
#[tokio::test]
async fn a_failed_retry_to_end_a_session_says_nothing() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    server.mock.lock().revoke_unavailable = 3;
    session
        .end(&config(&server.issuer), unended(&server, "refresh-old"))
        .await;
    let mut updates = session.0.updates.subscribe();
    updates.borrow_and_update();
    session.retry_ends().await;
    assert!(
        !updates.has_changed().unwrap(),
        "a failed retry said it changed"
    );
    assert!(session.status().error.is_some());
    session.retry_ends().await;
    session.retry_ends().await;
    assert!(updates.has_changed().unwrap());
    assert!(session.status().error.is_none());
}

/// A sign-out is not held up by sessions ended earlier that the server is
/// slow to end: it signs out here first, and tries them after.
#[tokio::test]
async fn a_sign_out_is_not_held_up_by_sessions_still_to_end() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    server.mock.lock().revoke_unavailable = 1;
    session
        .end(&config(&server.issuer), unended(&server, "refresh-old"))
        .await;
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    server.mock.lock().hold_revoke = Some(hold.clone());
    let signing_out = tokio::spawn({
        let session = session.clone();
        async move { session.sign_out().await }
    });
    until_done("the sign-out here", || {
        !session.status().signed_in && session.is_declined()
    })
    .await;
    hold.add_permits(16);
    signing_out.await.unwrap().unwrap();
    assert!(
        server
            .mock
            .lock()
            .revoked
            .iter()
            .any(|form| form["token"] == "refresh-old")
    );
}

/// An OAuth sign-in session can be pinned for Tab suggestions: a token
/// renewal keeps the pinned session and its identity, while signing out,
/// signing in again, retiring, or waiting on a refresh across a sign-out
/// invalidates it so a request never goes out under another account.
#[tokio::test]
async fn an_oauth_session_pins_to_its_sign_in_and_fails_across_changes() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Arc::new(Session::open(root.path(), "test", config(&server.issuer)).unwrap());
    assert!(Account::pins(session.as_ref()));
    assert!(!Account::ready(session.as_ref()));
    assert!(Arc::clone(&session).pinned().is_none());
    assert!(Account::identity(session.as_ref()).is_none());

    // Sign in: pinned credentials work and survive a token renewal.
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    let (pinned, identity) = Arc::clone(&session).pinned().expect("ready session pins");
    assert_eq!(Account::identity(session.as_ref()), Some(identity.clone()));
    let first = pinned.credentials(None).await.unwrap();
    assert_eq!(first.access_token, "access-1");

    // Expiring token renews under the same sign-in epoch and identity.
    session
        .0
        .inner
        .lock()
        .credentials
        .as_mut()
        .unwrap()
        .expires_at = Some(0);
    let renewed = pinned.credentials(None).await.unwrap();
    assert_eq!(renewed.access_token, "access-2");
    assert_eq!(Account::identity(session.as_ref()), Some(identity.clone()));

    // Waiting on a refresh while the user signs out and signs in again fails
    // instead of handing out the new sign-in's token.
    let hold = Arc::clone(&session.0.refresh).lock_owned().await;
    let waiting = tokio::spawn({
        let pinned = Arc::clone(&pinned);
        async move { pinned.credentials(None).await }
    });
    tokio::task::yield_now().await;
    session.sign_out().await.unwrap();
    assert!(Account::identity(session.as_ref()).is_none());
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    let second_identity = Account::identity(session.as_ref()).expect("second sign-in");
    assert_ne!(second_identity, identity);
    drop(hold);
    assert!(
        waiting.await.unwrap().is_err(),
        "pinned credential must fail after sign-out and new sign-in"
    );
    assert!(pinned.credentials(None).await.is_err());

    // Retiring the sign-in invalidates a freshly pinned credential too.
    let (pinned_second, _) = Arc::clone(&session).pinned().expect("second session pins");
    session.retire();
    assert!(!Account::ready(session.as_ref()));
    assert!(Account::identity(session.as_ref()).is_none());
    assert!(Arc::clone(&session).pinned().is_none());
    assert!(pinned_second.credentials(None).await.is_err());
}

#[tokio::test]
async fn cancel_after_decline_removal_preserves_the_sign_out_after_restart() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    session.sign_out().await.unwrap();
    let gate = session.gate("save:undeclined");
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    approve(&server, &url, Some(&server.issuer)).await;
    tokio::time::timeout(Duration::from_secs(5), gate.reached.notified())
        .await
        .unwrap();
    assert!(!root.path().join("sign-ins/test.declined").exists());
    session.cancel();
    gate.release.notify_one();
    until_done("the canceled save rollback", || {
        root.path().join("sign-ins/test.declined").exists()
            && !root.path().join("sign-ins/test.json").exists()
    })
    .await;
    let reopened = Session::open(root.path(), "test", config(&server.issuer)).unwrap();
    assert!(reopened.is_declined());
    assert!(!reopened.status().signed_in);
}

fn fast_client(server: &Server, session: &Session, attempts: u32) -> HttpClient {
    let endpoint = Endpoint {
        base_url: format!("{}/v1", server.base),
        auth: AuthScheme::Bearer,
        credential: Credential::Session("test".into()),
    };
    let policy = RetryPolicy {
        attempts,
        base_delay: Duration::from_millis(5),
        ..RetryPolicy::default()
    };
    HttpClient::new(endpoint, policy)
        .unwrap()
        .with_session(Some(Arc::new(session.clone())))
}

fn simple_request() -> river_pilot_harness::responses::Request {
    river_pilot_harness::responses::Request {
        model: "m".into(),
        instructions: "sys".into(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: vec![],
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    }
}

#[tokio::test]
async fn oauth_metadata_403_fails_fast_without_retrying_and_recovers_later() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    // Expire the access token and drop cached metadata so the next model turn
    // must fetch OAuth discovery metadata.
    session
        .0
        .inner
        .lock()
        .credentials
        .as_mut()
        .unwrap()
        .expires_at = Some(0);
    *session.0.metadata.lock().await = None;
    let before = server.mock.lock().metadata_requests;
    server.mock.lock().metadata_error = Some((
        StatusCode::FORBIDDEN,
        "text/html; charset=utf-8",
        r#"<!doctype html><meta charset="utf-8"><title>403</title>403 Forbidden"#,
    ));

    let client = fast_client(&server, &session, 4);
    let (sink, _events) = tokio::sync::mpsc::channel(32);
    let error = client
        .stream(&simple_request(), sink)
        .await
        .expect_err("metadata 403 must fail")
        .downcast::<river_pilot_harness::responses::RequestError>()
        .unwrap();

    assert_eq!(
        server.mock.lock().metadata_requests - before,
        1,
        "metadata 403 must make one request per attempt with no retry loop"
    );
    let river_pilot_harness::responses::RequestError::Terminal(message) = error else {
        panic!("expected Terminal on metadata 403, got {error:?}");
    };
    let host = server.base.trim_start_matches("http://");
    assert!(
        message.contains(host)
            && message.contains("HTTP 403 Forbidden")
            && message.contains("blocked before it reached Test Service")
            && message.contains("Check your network, VPN, or proxy, then try again."),
        "expected clear 403 explanation naming host and next step: {message:?}"
    );
    assert!(
        !message.contains('<') && !message.contains("not taking sign-ins right now"),
        "must not leak raw HTML or misleading copy: {message:?}"
    );
    assert!(
        session.status().ready,
        "metadata 403 must keep the saved session intact"
    );

    // Once the network block clears, a later attempt succeeds without restart.
    server.mock.lock().metadata_error = None;
    let (sink, _events) = tokio::sync::mpsc::channel(32);
    client
        .stream(&simple_request(), sink)
        .await
        .expect("later attempt after block clears must succeed");
}

#[tokio::test]
async fn oauth_token_refresh_403_makes_one_request_without_retrying_and_recovers_later() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    // Metadata stays cached; expire only the access token so refresh POSTs `/token`.
    session
        .0
        .inner
        .lock()
        .credentials
        .as_mut()
        .unwrap()
        .expires_at = Some(0);
    let host = server.base.trim_start_matches("http://");

    let cases = [
        (
            "html 403",
            "text/html; charset=utf-8",
            r#"<!doctype html><meta charset="utf-8"><title>403</title>403 Forbidden"#,
            "blocked before it reached Test Service",
        ),
        (
            "non-html 403",
            "application/json",
            r#"{"error":"access_denied","error_description":"subject_token=LEAKED-MARKER"}"#,
            "Test Service denied access at",
        ),
    ];

    let client = fast_client(&server, &session, 4);
    for (label, content_type, body, expected_phrase) in cases {
        let before = requests_of(&server, "refresh_token").len();
        server.mock.lock().refresh_error = Some((StatusCode::FORBIDDEN, content_type, body));
        let (sink, _events) = tokio::sync::mpsc::channel(32);
        let error = client
            .stream(&simple_request(), sink)
            .await
            .expect_err("token refresh 403 must fail")
            .downcast::<river_pilot_harness::responses::RequestError>()
            .unwrap();

        assert_eq!(
            requests_of(&server, "refresh_token").len() - before,
            1,
            "{label}: token refresh 403 must send exactly one POST (no double POST, no retry loop)"
        );
        let river_pilot_harness::responses::RequestError::Terminal(message) = error else {
            panic!("{label}: expected Terminal on token 403, got {error:?}");
        };
        assert!(
            message.contains(host)
                && message.contains("HTTP 403 Forbidden")
                && message.contains(expected_phrase)
                && message.contains("Check your network, VPN, or proxy, then try again."),
            "{label}: expected clear 403 message, got {message:?}"
        );
        assert!(
            !message.contains('<')
                && !message.contains("LEAKED")
                && !message.contains("could not issue a token right now"),
            "{label}: leaked raw body or stale copy: {message:?}"
        );
        assert!(
            session.status().ready,
            "{label}: token 403 must keep the saved session intact"
        );
    }

    // Once the block clears, the next attempt refreshes and succeeds without restart.
    server.mock.lock().refresh_error = None;
    let (sink, _events) = tokio::sync::mpsc::channel(32);
    client
        .stream(&simple_request(), sink)
        .await
        .expect("later attempt after token 403 clears must succeed");
}

#[tokio::test]
async fn oauth_503_on_metadata_and_refresh_still_retries() {
    let server = server().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&server, &root).await;
    let client = fast_client(&server, &session, 2);

    // 1. Metadata 503 still retries across harness attempts.
    session
        .0
        .inner
        .lock()
        .credentials
        .as_mut()
        .unwrap()
        .expires_at = Some(0);
    *session.0.metadata.lock().await = None;
    let meta_before = server.mock.lock().metadata_requests;
    server.mock.lock().metadata_error = Some((
        StatusCode::SERVICE_UNAVAILABLE,
        "text/html",
        "<html><body>503</body></html>",
    ));
    let (sink, _events) = tokio::sync::mpsc::channel(32);
    let error = client
        .stream(&simple_request(), sink)
        .await
        .expect_err("metadata 503 fails after retries")
        .downcast::<river_pilot_harness::responses::RequestError>()
        .unwrap();
    assert!(
        matches!(
            error,
            river_pilot_harness::responses::RequestError::Exhausted { attempts: 2, .. }
        ),
        "metadata 503 must still retry: {error:?}"
    );
    assert_eq!(server.mock.lock().metadata_requests - meta_before, 2);

    // 2. Refresh 503 still retries.
    server.mock.lock().metadata_error = None;
    server.mock.lock().refresh_error = Some((
        StatusCode::SERVICE_UNAVAILABLE,
        "text/plain",
        "temporarily unavailable",
    ));
    let refresh_before = requests_of(&server, "refresh_token").len();
    let (sink, _events) = tokio::sync::mpsc::channel(32);
    let error = client
        .stream(&simple_request(), sink)
        .await
        .expect_err("refresh 503 fails after retries")
        .downcast::<river_pilot_harness::responses::RequestError>()
        .unwrap();
    assert!(
        matches!(
            error,
            river_pilot_harness::responses::RequestError::Exhausted { attempts: 2, .. }
        ),
        "refresh 503 must still retry: {error:?}"
    );
    assert!(
        requests_of(&server, "refresh_token").len() - refresh_before >= 2,
        "refresh 503 must still retry"
    );
}

#[tokio::test]
async fn oauth_start_and_exchange_403_return_plain_errors_and_clean_state() {
    let server = server().await;
    let host = server.base.trim_start_matches("http://");
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path(), "test", config(&server.issuer)).unwrap();

    // 1. Metadata 403 during interactive `start()` fails cleanly and clears `pending`.
    server.mock.lock().metadata_error = Some((
        StatusCode::FORBIDDEN,
        "text/html; charset=utf-8",
        r#"<!doctype html><title>403</title>403 Forbidden"#,
    ));
    let err = session
        .start(Mode::Loopback)
        .await
        .expect_err("start must fail on metadata 403");
    let message = format!("{err:#}");
    assert!(
        message.contains(host)
            && message.contains("HTTP 403 Forbidden")
            && message.contains("blocked before it reached Test Service")
            && !message.contains('<'),
        "unexpected start() metadata 403 error: {message:?}"
    );
    assert!(
        !session.status().pending,
        "Reserved drop must clear pending on metadata 403"
    );

    // 2. Authorization-code `/token` 403 records plain error without leaking body.
    server.mock.lock().metadata_error = None;
    server.mock.lock().auth_code_error = Some((
        StatusCode::FORBIDDEN,
        "text/html; charset=utf-8",
        r#"<!doctype html><title>403</title>403 Forbidden subject_token=LEAKED-MARKER"#,
    ));
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    let status = session.status();
    assert!(!status.signed_in && !status.pending);
    let saved_error = status.error.expect("sign-in error recorded");
    assert!(
        saved_error.contains(host)
            && saved_error.contains("HTTP 403 Forbidden")
            && saved_error.contains("blocked before it reached Test Service")
            && !saved_error.contains('<')
            && !saved_error.contains("LEAKED"),
        "unexpected auth_code 403 status error: {saved_error:?}"
    );

    // 3. Complete sign-in cleanly, then verify `exchange()` returns Refused with
    // plain copy on both HTML 403 `/token` and metadata 403.
    server.mock.lock().auth_code_error = None;
    server.mock.lock().exchanges = true;
    *session.0.metadata.lock().await = None;
    let url = Url::parse(&session.start(Mode::Loopback).await.unwrap()).unwrap();
    assert_eq!(approve(&server, &url, Some(&server.issuer)).await, 200);
    settled(&session).await;
    assert!(session.status().ready);

    server.mock.lock().exchange_raw_error = Some((
        StatusCode::FORBIDDEN,
        "text/html; charset=utf-8",
        r#"<!doctype html><title>403</title>403 Forbidden subject_token=LEAKED-MARKER"#,
    ));
    let Err(ExchangeError::Refused(message)) = session.exchange("vm-1").await else {
        panic!("expected ExchangeError::Refused on HTML 403 token exchange");
    };
    assert!(
        message.contains(host)
            && message.contains("HTTP 403 Forbidden")
            && message.contains("blocked before it reached Test Service")
            && !message.contains('<')
            && !message.contains("LEAKED"),
        "unexpected exchange HTML 403 error: {message:?}"
    );

    server.mock.lock().exchange_raw_error = None;
    *session.0.metadata.lock().await = None;
    server.mock.lock().metadata_error = Some((
        StatusCode::FORBIDDEN,
        "text/html; charset=utf-8",
        r#"<!doctype html><title>403</title>403 Forbidden"#,
    ));
    let Err(ExchangeError::Refused(message)) = session.exchange("vm-1").await else {
        panic!("expected ExchangeError::Refused on metadata 403 in exchange()");
    };
    assert!(
        message.contains(host) && message.contains("HTTP 403 Forbidden") && !message.contains('<'),
        "unexpected exchange metadata 403 error: {message:?}"
    );
}
