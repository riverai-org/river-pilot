//! The preset offered at first run, against a local stand-in for its
//! service. The preset is data, so this checks that the data meets the
//! service's contract: discovery from its issuer, a PKCE sign-in through a
//! loopback redirect, one model list split across wire APIs by `owned_by`,
//! and the service's error shape, all relative to the preset's own URLs.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use parking_lot::Mutex;
use reqwest::Url;
use river_pilot_harness::{HttpClient, ResponsesClient, RetryPolicy, responses::RequestError};
use serde_json::{Value, json};

use crate::{
    config::Config,
    loopback::Callback,
    oauth::Session,
    provider::{Api, Preset, Provider, presets},
    providers::{Accounts, Catalog},
};

/// The one preset offered at first run.
pub(crate) fn first_run() -> &'static Preset {
    let offered: Vec<_> = presets().iter().filter(|preset| preset.first_run).collect();
    assert_eq!(offered.len(), 1, "one preset is offered at first run");
    offered[0]
}

/// `url` with its origin replaced by `origin`.
fn moved(url: &str, origin: &str) -> String {
    let url = Url::parse(url).unwrap();
    let rest = &url.as_str()[url.origin().ascii_serialization().len()..];
    format!("{origin}{rest}")
}

#[derive(Default)]
pub(crate) struct Service {
    issuer: String,
    issuer_path: String,
    models_path: String,
    responses_path: String,
    /// Where its Messages and Interactions providers post.
    messages_path: String,
    interactions_path: String,
    pub(crate) listing: Value,
    /// Codes the browser was given, with the challenge and redirect each
    /// was issued for.
    codes: HashMap<String, (String, String)>,
    pub(crate) issued: u32,
    pub(crate) refresh_tokens: Vec<String>,
    /// The page a refused token request links to (`error_uri`), while set.
    pub(crate) refusal_page: Option<&'static str>,
    token_forms: Vec<HashMap<String, String>>,
    /// Every request, as `METHOD path`.
    pub(crate) hits: Vec<String>,
    /// The bearer each inference request carried, and when it arrived.
    pub(crate) inference: Vec<(String, Instant)>,
    /// Each inference request's headers and body, as text.
    pub(crate) inference_requests: Vec<String>,
    /// Answers inference gives, in order, before it completes again.
    answers: VecDeque<Answer>,
    /// The answer the model list gives instead of the list, while set.
    pub(crate) listing_answer: Option<Answer>,
    /// The answer every inference request gets, while set, ahead of
    /// `answers`.
    pub(crate) inference_answer: Option<Answer>,
    /// How many Messages and Interactions requests to come a server that
    /// predates those routes answers: 404, with no body.
    pub(crate) unserved: u32,
    /// Where the preset's data sharing is kept (`crate::sharing`).
    sharing_path: Option<String>,
    /// The account's data sharing as the service holds it, which `GET`
    /// answers and a `PUT` naming its `version` changes, raising its
    /// `revision`; none answers 404, as a service without the route does.
    pub(crate) sharing: Option<Value>,
    /// The answer data sharing gives instead, while set.
    pub(crate) sharing_answer: Option<Answer>,
    /// Whether a `PUT` that changes data sharing answers 204, with no body.
    pub(crate) sharing_put_empty: bool,
    /// The bodies of the `PUT`s data sharing received.
    pub(crate) sharing_puts: Vec<Value>,
    /// Where the preset's usage limits are read (`crate::provider_limits`).
    limits_path: Option<String>,
    /// The account's usage limits as the service holds them; none answers 404.
    pub(crate) limits: Option<Value>,
    /// The answer usage limits gives instead, while set.
    pub(crate) limits_answer: Option<Answer>,
    /// Where the preset's invite is read (`crate::provider_referral`).
    referral_path: Option<String>,
    /// The account's invite as the service holds it, which `GET` and a
    /// claim answer; none answers 404, as a service without the route does.
    pub(crate) referral: Option<Value>,
    /// The answer the invite gives instead, to `GET` and to a claim, while set.
    pub(crate) referral_answer: Option<Answer>,
    /// The bodies of the claims it received.
    pub(crate) referral_claims: Vec<Value>,
    /// Where the preset's web search is (`crate::account_search`).
    search_path: Option<String>,
    /// The answers web search gives, to `GET` and to `POST`; none answers
    /// 404, as a service without the route does.
    pub(crate) search: Option<(Answer, Answer)>,
    /// The bodies of the searches it received.
    pub(crate) searches: Vec<Value>,
    /// The tool calls its Responses models ask for, one per answer.
    pub(crate) tool_calls: std::collections::VecDeque<Value>,
    /// While set, the answer to this method on the search path, settled as the
    /// request arrives, waits for this.
    pub(crate) hold_search: Option<(Method, Arc<tokio::sync::Notify>)>,
    /// While set, every answer of a Responses model waits for this.
    pub(crate) hold_inference: Option<Arc<tokio::sync::Notify>>,
    /// The account the service takes the session's to be, as data sharing
    /// names it (`account`).
    pub(crate) sharing_subject: String,
    /// How many sign-ins the service granted, which a state's `epoch` follows.
    sign_ins: u32,
}

/// The data sharing `held`, as the service answers it: with the account's
/// id and email, and an epoch that follows the sign-in, the version and the
/// revision, unless the state names its own.
fn sharing_state(service: &Service, held: &Value) -> Value {
    let mut state = held.clone();
    if let Some(fields) = state.as_object_mut() {
        fields
            .entry("account")
            .or_insert_with(|| json!(service.sharing_subject));
        fields
            .entry("email")
            .or_insert_with(|| json!("person@example.com"));
        let epoch = format!(
            "{}/{}/{}",
            service.sign_ins, held["version"], held["revision"]
        );
        fields.entry("epoch").or_insert_with(|| json!(epoch));
    }
    state
}

/// An inference answer: status, headers and body.
pub(crate) type Answer = (u16, Vec<(String, String)>, Value);

pub(crate) type Shared = Arc<Mutex<Service>>;

pub(crate) fn access_token_for(subject: &str, issued: u32) -> String {
    use base64::Engine as _;
    let h = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"alg":"EdDSA","typ":"at+jwt"}"#);
    let p = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(json!({"sub": subject, "jti": format!("access-{issued}")}).to_string());
    format!("{h}.{p}.sig")
}

fn tokens(service: &mut Service) -> Value {
    service.issued += 1;
    let refresh = format!("refresh-{}", service.issued);
    service.refresh_tokens.push(refresh.clone());
    json!({
        "access_token": access_token_for(&service.sharing_subject, service.issued),
        "token_type": "Bearer",
        "refresh_token": refresh,
        "expires_in": 900,
    })
}

fn invalid_token() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [("www-authenticate", r#"Bearer error="invalid_token""#)],
        Json(json!({"error": {"code": "invalid_token", "message": "expired", "retryable": false}})),
    )
        .into_response()
}

async fn serve(
    State(shared): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let hold = {
        let service = shared.lock();
        let searches = service.search_path.as_deref() == Some(uri.path());
        let hold = service.hold_search.clone();
        let search = hold.filter(|(held, _)| searches && *held == method);
        let model = service.responses_path == uri.path();
        let inference = service.hold_inference.clone().filter(|_| model);
        search.map(|(_, hold)| hold).or(inference)
    };
    let response = respond(State(shared), method, uri, headers, body).await;
    if let Some(hold) = hold {
        hold.notified().await;
    }
    response
}

async fn respond(
    State(shared): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut service = shared.lock();
    let path = uri.path().to_owned();
    service.hits.push(format!("{method} {path}"));
    let bearer = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let current = format!(
        "Bearer {}",
        access_token_for(&service.sharing_subject, service.issued)
    );
    let issuer_path = service.issuer_path.clone();
    let form = || -> HashMap<String, String> {
        {
            // A form body is a query string.
            let mut form = Url::parse("http://form.invalid/").unwrap();
            form.set_query(Some(std::str::from_utf8(&body).unwrap_or_default()));
            form.query_pairs().into_owned().collect()
        }
    };
    if method == Method::GET
        && path == format!("/.well-known/oauth-authorization-server{issuer_path}")
    {
        let issuer = service.issuer.clone();
        return Json(json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/oauth/authorize"),
            "token_endpoint": format!("{issuer}/oauth/token"),
            "revocation_endpoint": format!("{issuer}/oauth/revoke"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "authorization_response_iss_parameter_supported": true,
        }))
        .into_response();
    }
    if method == Method::POST && path == format!("{issuer_path}/oauth/token") {
        let form = form();
        service.token_forms.push(form.clone());
        let refused = (
            StatusCode::BAD_REQUEST,
            Json(match service.refusal_page {
                Some(page) => json!({"error": "invalid_grant", "error_uri": page}),
                None => json!({"error": "invalid_grant"}),
            }),
        )
            .into_response();
        match form.get("grant_type").map(String::as_str) {
            Some("authorization_code") => {
                let Some((challenge, redirect)) =
                    form.get("code").and_then(|code| service.codes.remove(code))
                else {
                    return refused;
                };
                let verifier = form.get("code_verifier").cloned().unwrap_or_default();
                if crate::loopback::challenge(&verifier) != challenge
                    || form.get("redirect_uri") != Some(&redirect)
                {
                    return refused;
                }
                service.sign_ins += 1;
                return Json(tokens(&mut service)).into_response();
            }
            Some("refresh_token") => {
                let presented = form.get("refresh_token").cloned().unwrap_or_default();
                if !service.refresh_tokens.contains(&presented) {
                    return refused;
                }
                service.refresh_tokens.retain(|token| *token != presented);
                return Json(tokens(&mut service)).into_response();
            }
            _ => return refused,
        }
    }
    if method == Method::POST && path == format!("{issuer_path}/oauth/revoke") {
        let token = form().get("token").cloned().unwrap_or_default();
        service.refresh_tokens.retain(|valid| *valid != token);
        return StatusCode::OK.into_response();
    }
    if service.sharing_path.as_deref() == Some(path.as_str())
        && (method == Method::GET || method == Method::PUT)
    {
        if bearer != current {
            return invalid_token();
        }
        if let Some(answer) = service.sharing_answer.clone() {
            return answered(answer);
        }
        let Some(held) = service.sharing.clone() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if method == Method::PUT {
            let put: Value = serde_json::from_slice(&body).unwrap_or_default();
            service.sharing_puts.push(put.clone());
            let current = sharing_state(&service, &held);
            // The state held now beside each refusal, in the service's order.
            let conflict = if put.get("account").is_some() && put["account"] != current["account"] {
                Some("account_changed")
            } else if put["version"] != held["version"] || !put["enabled"].is_boolean() {
                Some("version_changed")
            } else if put.get("epoch").is_some() && put["epoch"] != current["epoch"] {
                Some("offer_changed")
            } else {
                None
            };
            if let Some(code) = conflict {
                let mut refused = current;
                refused["error"] =
                    json!({"code": code, "message": "It changed.", "retryable": false});
                return answered((409, Vec::new(), refused));
            }
            if put["enabled"] == true && held["offered"] != true {
                return answered((
                    403,
                    Vec::new(),
                    json!({"error": {"code": "not_offered", "message": "Not offered.", "retryable": false}}),
                ));
            }
            // Every answer recorded raises the revision.
            let held = service.sharing.as_mut().unwrap();
            held["enabled"] = put["enabled"].clone();
            held["revision"] = json!(held["revision"].as_u64().unwrap_or(0) + 1);
            let held = held.clone();
            if service.sharing_put_empty {
                return StatusCode::NO_CONTENT.into_response();
            }
            return Json(sharing_state(&service, &held)).into_response();
        }
        return Json(sharing_state(&service, &held)).into_response();
    }
    if service.search_path.as_deref() == Some(path.as_str()) {
        if bearer != current {
            return invalid_token();
        }
        if method == Method::POST {
            service
                .searches
                .push(serde_json::from_slice(&body).unwrap());
        }
        return match service.search.clone() {
            Some((status, _)) if method == Method::GET => answered(status),
            Some((_, found)) => answered(found),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    if service.limits_path.as_deref() == Some(path.as_str()) && method == Method::GET {
        if bearer != current {
            return invalid_token();
        }
        if let Some(answer) = service.limits_answer.clone() {
            return answered(answer);
        }
        let Some(held) = service.limits.clone() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        return Json(held).into_response();
    }
    if let Some(referral) = service.referral_path.clone()
        && ((path == referral && method == Method::GET)
            || (path == format!("{referral}/claim") && method == Method::POST))
    {
        if bearer != current {
            return invalid_token();
        }
        if method == Method::POST {
            service
                .referral_claims
                .push(serde_json::from_slice(&body).unwrap_or_default());
        }
        if let Some(answer) = service.referral_answer.clone() {
            return answered(answer);
        }
        let Some(held) = service.referral.clone() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        return Json(held).into_response();
    }
    if method == Method::GET && path == service.models_path {
        if bearer != current {
            return invalid_token();
        }
        if let Some(answer) = service.listing_answer.clone() {
            return answered(answer);
        }
        return Json(service.listing.clone()).into_response();
    }
    let wire = if path == service.responses_path {
        Some(Api::Responses)
    } else if path == service.messages_path {
        Some(Api::Messages)
    } else if path == service.interactions_path {
        Some(Api::Interactions)
    } else {
        None
    };
    if method == Method::POST
        && let Some(api) = wire
    {
        service.inference.push((bearer.clone(), Instant::now()));
        // Every header's value as sent, sensitive ones too, and the body.
        let mut request: String = headers
            .iter()
            .map(|(name, value)| format!("{name}: {}\n", String::from_utf8_lossy(value.as_bytes())))
            .collect();
        request.push_str(&String::from_utf8_lossy(&body));
        service.inference_requests.push(request);
        if bearer != current {
            return invalid_token();
        }
        if api != Api::Responses && service.unserved > 0 {
            service.unserved -= 1;
            return StatusCode::NOT_FOUND.into_response();
        }
        if let Some(answer) = service
            .inference_answer
            .clone()
            .or_else(|| service.answers.pop_front())
        {
            return answered(answer);
        }
        let call = match api {
            Api::Responses => service.tool_calls.pop_front(),
            _ => None,
        };
        let answer = completed(api, call);
        return ([("content-type", "text/event-stream")], answer).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

/// A short completed reply in `api`'s wire format, a Responses one with `call`.
fn completed(api: Api, call: Option<Value>) -> String {
    let events = match api {
        Api::Messages => vec![
            json!({"type": "message_start", "message": {"id": "m", "usage": {}}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {}}),
            json!({"type": "message_stop"}),
        ],
        Api::Interactions => vec![
            json!({"event_type": "interaction.created", "interaction": {"id": "i"}}),
            json!({"event_type": "interaction.completed",
                   "interaction": {"id": "i", "status": "completed", "usage": {}}}),
        ],
        _ => call
            .map(|call| json!({"type": "response.output_item.done", "output_index": 0, "item": call}))
            .into_iter()
            .chain([json!({"type": "response.completed", "response": {"id": "r", "usage": {}}})])
            .collect(),
    };
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

fn answered((status, headers, body): Answer) -> Response {
    let mut response = (StatusCode::from_u16(status).unwrap(), Json(body)).into_response();
    for (name, value) in headers {
        response.headers_mut().insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    response
}

/// The service, at a local origin, with the preset moved there.
pub(crate) struct Stand {
    pub(crate) service: Shared,
    pub(crate) preset: Preset,
}

pub(crate) async fn stand() -> Stand {
    let mut preset = first_run().clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let oauth = preset.oauth.as_mut().expect("a first-run preset signs in");
    oauth.issuer = moved(&oauth.issuer, &origin);
    let issuer = oauth.issuer.clone();
    for provider in &mut preset.providers {
        provider.base_url = moved(&provider.base_url, &origin);
        if let Some(url) = &mut provider.models.url {
            *url = moved(url, &origin);
        }
    }
    if let Some(sharing) = &mut preset.sharing {
        sharing.url = moved(&sharing.url, &origin);
    }
    let sharing_path = preset
        .sharing
        .as_ref()
        .map(|sharing| Url::parse(&sharing.url).unwrap().path().to_owned());
    if let Some(limits) = &mut preset.limits {
        limits.url = moved(&limits.url, &origin);
    }
    let limits_path = preset
        .limits
        .as_ref()
        .map(|limits| Url::parse(&limits.url).unwrap().path().to_owned());
    if let Some(referral) = &mut preset.referral {
        referral.url = moved(&referral.url, &origin);
    }
    let referral_path = preset
        .referral
        .as_ref()
        .map(|referral| Url::parse(&referral.url).unwrap().path().to_owned());
    if let Some(search) = &mut preset.search {
        search.url = moved(&search.url, &origin);
    }
    let search_path = preset
        .search
        .as_ref()
        .map(|search| Url::parse(&search.url).unwrap().path().to_owned());
    let responses = responses_provider(&preset);
    let path = |api: Api, call: &str| {
        let base = Url::parse(&by_api(&preset, api).base_url).unwrap();
        format!("{}/{call}", base.path())
    };
    let messages_path = path(Api::Messages, "messages");
    let interactions_path = path(Api::Interactions, "interactions");
    let service = Arc::new(Mutex::new(Service {
        issuer_path: Url::parse(&issuer).unwrap().path().to_owned(),
        issuer,
        models_path: Url::parse(responses.models.url.as_deref().unwrap())
            .unwrap()
            .path()
            .to_owned(),
        responses_path: format!(
            "{}/responses",
            Url::parse(&responses.base_url).unwrap().path()
        ),
        messages_path,
        interactions_path,
        sharing_path,
        sharing_subject: "subject-a".into(),
        search_path,
        limits_path,
        referral_path,
        listing: json!({"object": "list", "data": [
            {"id": "gpt-fixture", "object": "model", "owned_by": "openai"},
            {"id": "claude-fixture", "object": "model", "owned_by": "anthropic"},
            {"id": "gemini-fixture", "object": "model", "owned_by": "gemini"},
            {"id": "muse-fixture", "object": "model", "owned_by": "meta"},
            {"id": "glm-fixture", "object": "model", "owned_by": "open-weights"},
        ]}),
        ..Service::default()
    }));
    let app = Router::new().fallback(serve).with_state(service.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Stand { service, preset }
}

fn by_api(preset: &Preset, api: Api) -> Provider {
    let found: Vec<_> = preset
        .providers
        .iter()
        .filter(|provider| provider.api == api)
        .collect();
    assert_eq!(found.len(), 1, "one {api:?} provider");
    found[0].clone()
}

pub(crate) fn responses_provider(preset: &Preset) -> Provider {
    by_api(preset, Api::Responses)
}

fn parameter(url: &Url, name: &str) -> String {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

async fn until(done: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the condition held within five seconds");
}

/// Signs in as the desktop would through its relayed loopback: the
/// service approves the browser's request and the desktop hands the core
/// the code and issuer the redirect carried.
async fn signed_in(stand: &Stand, root: &tempfile::TempDir) -> Session {
    signed_in_as(stand, root.path(), &stand.preset.sign_in).await
}

/// `signed_in`, as the sign-in `account` in the data directory `root`.
pub(crate) async fn signed_in_as(stand: &Stand, root: &std::path::Path, account: &str) -> Session {
    let oauth = stand.preset.oauth.clone().unwrap();
    let session = Session::open(root, account, oauth).unwrap();
    sign_in_with(stand, &session).await;
    session
}

/// Signs `session` in, as `signed_in` does.
pub(crate) async fn sign_in_with(stand: &Stand, session: &Session) {
    let oauth = stand.preset.oauth.clone().unwrap();
    let url = Url::parse(&session.begin_relayed(43117).await.unwrap()).unwrap();
    let issuer = stand.service.lock().issuer.clone();
    assert_eq!(
        url.as_str().split('?').next().unwrap(),
        format!("{issuer}/oauth/authorize"),
        "the authorization endpoint comes from discovery"
    );
    assert_eq!(parameter(&url, "response_type"), "code");
    assert_eq!(parameter(&url, "client_id"), oauth.client_id);
    assert_eq!(parameter(&url, "code_challenge_method"), "S256");
    assert_eq!(
        parameter(&url, "redirect_uri"),
        "http://127.0.0.1:43117/auth/callback"
    );
    stand.service.lock().codes.insert(
        "code-1".into(),
        (
            parameter(&url, "code_challenge"),
            parameter(&url, "redirect_uri"),
        ),
    );
    session
        .finish_relayed(
            &parameter(&url, "state"),
            Callback {
                code: "code-1".into(),
                iss: Some(issuer),
            },
        )
        .unwrap();
    until(|| session.status().ready).await;
}

fn request(model: &str) -> river_pilot_harness::responses::Request {
    river_pilot_harness::responses::Request {
        model: model.into(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: Vec::new(),
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    }
}

async fn run(client: &HttpClient, model: &str) -> anyhow::Result<()> {
    let request = request(model);
    let (sink, mut events) = tokio::sync::mpsc::channel(16);
    let (result, ()) = tokio::join!(client.stream(&request, sink), async {
        while events.recv().await.is_some() {}
    });
    result.map(|_| ())
}

#[test]
fn the_first_run_preset_signs_in_and_serves_three_wire_apis_from_its_issuer() {
    let preset = first_run();
    assert_eq!(preset.connect, crate::provider::Connect::SignIn);
    let oauth = preset.oauth.as_ref().expect("it names its sign-in");
    let issuer = Url::parse(&oauth.issuer).unwrap();
    assert_eq!(issuer.scheme(), "https");
    assert_ne!(issuer.path(), "/", "the issuer has a path");
    let credential = format!("session:{}", preset.sign_in);
    // Responses and Messages at <issuer>/v1, Interactions at <issuer>/v1beta,
    // all listed from <issuer>/v1/models.
    for (api, base) in [
        (Api::Responses, "/v1"),
        (Api::Messages, "/v1"),
        (Api::Interactions, "/v1beta"),
    ] {
        let provider = by_api(preset, api);
        assert_eq!(provider.base_url, format!("{}{base}", oauth.issuer));
        assert_eq!(provider.credential.to_string(), credential);
        assert_eq!(
            provider.models.url.as_deref(),
            Some(format!("{}/v1/models", oauth.issuer).as_str())
        );
        assert!(
            provider.dialect.quota_header.is_none(),
            "{api:?} reads a spent quota from the error code, not a header"
        );
    }
    assert_eq!(by_api(preset, Api::Messages).models.owned_by, ["anthropic"]);
    assert_eq!(
        by_api(preset, Api::Interactions).models.owned_by,
        ["gemini"]
    );
    assert_eq!(
        by_api(preset, Api::Responses).models.except_owned_by,
        ["anthropic", "gemini"]
    );
}

#[tokio::test]
async fn the_first_run_preset_meets_its_service_contract() {
    let stand = stand().await;
    let root = tempfile::tempdir().unwrap();
    let session = signed_in(&stand, &root).await;
    {
        let service = stand.service.lock();
        let issuer_path = service.issuer_path.clone();
        assert_eq!(
            service.hits[0],
            format!("GET /.well-known/oauth-authorization-server{issuer_path}"),
            "discovery is at the RFC 8414 location for the issuer"
        );
        let code = &service.token_forms[0];
        assert_eq!(code["grant_type"], "authorization_code");
        assert_eq!(
            code["client_id"],
            stand.preset.oauth.as_ref().unwrap().client_id
        );
    }

    // One listing serves all three providers, each taking its owners.
    let accounts = Accounts::default();
    accounts.register(&stand.preset.sign_in, Arc::new(session.clone()));
    let catalog = Catalog::new(accounts);
    let config = Config {
        providers: stand.preset.providers.clone(),
        sign_ins: BTreeMap::from([(
            stand.preset.sign_in.clone(),
            stand.preset.oauth.clone().unwrap(),
        )]),
        ..Config::default()
    };
    for (model, api) in [
        ("gpt-fixture", Api::Responses),
        ("claude-fixture", Api::Messages),
        ("gemini-fixture", Api::Interactions),
        ("muse-fixture", Api::Responses),
        ("glm-fixture", Api::Responses),
    ] {
        let route = catalog.route(&config, model).await.unwrap();
        assert_eq!(route.provider.api, api, "{model}");
        assert_eq!(route.model, model);
    }
    let models_path = stand.service.lock().models_path.clone();
    let listings = || {
        stand
            .service
            .lock()
            .hits
            .iter()
            .filter(|hit| **hit == format!("GET {models_path}"))
            .count()
    };
    assert_eq!(listings(), 1, "the providers share one listing");

    // Inference carries the session's access token.
    let route = catalog.route(&config, "gpt-fixture").await.unwrap();
    let policy = RetryPolicy {
        attempts: 2,
        base_delay: Duration::from_millis(10),
        ..RetryPolicy::default()
    };
    let client = HttpClient::new(route.provider.endpoint(), policy)
        .unwrap()
        .with_dialect(route.dialect.clone())
        .with_session(Some(Arc::new(session.clone())));
    run(&client, &route.model).await.unwrap();
    assert_eq!(
        stand.service.lock().inference.last().unwrap().0,
        format!("Bearer {}", access_token_for("subject-a", 1))
    );
    let refreshes = || {
        stand
            .service
            .lock()
            .token_forms
            .iter()
            .filter(|form| form["grant_type"] == "refresh_token")
            .count()
    };

    // An expired token is refreshed once, rotating the refresh token.
    stand.service.lock().issued += 1;
    run(&client, &route.model).await.unwrap();
    assert_eq!(refreshes(), 1);
    assert_eq!(
        stand.service.lock().inference.last().unwrap().0,
        format!("Bearer {}", access_token_for("subject-a", 3))
    );
    assert_eq!(stand.service.lock().refresh_tokens, ["refresh-3"]);

    let error = |status: u16, headers: Vec<(String, String)>, code: &str, retryable: bool| {
        stand.service.lock().answers.push_back((
            status,
            headers,
            json!({"error": {
                "code": code,
                "message": format!("fixture {code}"),
                "retryable": retryable,
                "retry_after_seconds": 1,
            }}),
        ));
    };
    let failure = |result: anyhow::Result<()>| -> RequestError {
        let error = result.expect_err("the request failed");
        error
            .downcast::<RequestError>()
            .expect("a classified request error")
    };

    // The service's refusals are final, and none asks for a refresh.
    for code in [
        "not_allowed",
        "staff_check_failed",
        "blocked",
        "sharing_required",
        "trace_sharing_required",
        "terms_required",
    ] {
        let before = stand.service.lock().inference.len();
        error(403, Vec::new(), code, false);
        match failure(run(&client, &route.model).await) {
            RequestError::Refused {
                code: refused,
                message,
                ..
            } => {
                assert_eq!(refused, code);
                assert_eq!(message, format!("fixture {code}"));
            }
            other => panic!("{code}: {other:?}"),
        }
        assert_eq!(stand.service.lock().inference.len(), before + 1, "{code}");
    }
    // Spent capacity is final, and the failure says the service's words
    // first.
    let before = stand.service.lock().inference.len();
    error(503, Vec::new(), "capacity_exhausted", false);
    match failure(run(&client, &route.model).await) {
        RequestError::Terminal(message) => {
            assert!(
                message.starts_with("fixture capacity_exhausted\n\n"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(stand.service.lock().inference.len(), before + 1);
    // Busy capacity is waited out, as Retry-After says, like any rate limit.
    error(
        429,
        vec![("retry-after".into(), "1".into())],
        "capacity_busy",
        true,
    );
    let before = stand.service.lock().inference.len();
    run(&client, &route.model).await.unwrap();
    {
        let service = stand.service.lock();
        let tried = &service.inference[before..];
        assert_eq!(tried.len(), 2);
        assert!(
            tried[1].1 - tried[0].1 >= Duration::from_secs(1),
            "the retry waited out Retry-After"
        );
    }
    // A spent quota is final, not a rate limit to wait out, even on a 429
    // the body calls retryable: the service says so as `quota_exhausted`.
    let before = stand.service.lock().inference.len();
    error(429, Vec::new(), "quota_exhausted", true);
    assert!(
        matches!(
            failure(run(&client, &route.model).await),
            RequestError::Terminal(_)
        ),
        "a spent quota is final"
    );
    assert_eq!(
        stand.service.lock().inference.len(),
        before + 1,
        "a spent quota is not retried"
    );
    // A failure behind the service is not the session's: no refresh.
    error(502, Vec::new(), "upstream_auth_failed", false);
    assert!(matches!(
        failure(run(&client, &route.model).await),
        RequestError::Terminal(_)
    ));
    assert_eq!(refreshes(), 1, "no refusal asked for a refresh");

    // Not live yet: the request waits out Retry-After, then succeeds.
    error(
        503,
        vec![("retry-after".into(), "1".into())],
        "not_live",
        true,
    );
    let before = stand.service.lock().inference.len();
    run(&client, &route.model).await.unwrap();
    let service = stand.service.lock();
    let tried = &service.inference[before..];
    assert_eq!(tried.len(), 2);
    assert!(
        tried[1].1 - tried[0].1 >= Duration::from_secs(1),
        "the retry waited out Retry-After"
    );
}
