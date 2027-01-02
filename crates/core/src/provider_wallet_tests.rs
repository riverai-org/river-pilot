//! Tests for pay-as-you-go provider wallets (`crate::provider_wallet`),
//! built-in wallet preset validation, 401 refresh, unsafe-URL rejection,
//! opt-in `autoOverflowToWallet`, and durable privacy-locked overflow from
//! a free/trace-shared provider to a wallet provider.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{Path as AxumPath, State as AxumState},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use parking_lot::Mutex;
use river_pilot_harness::{
    ResponsesClient,
    responses::{Request as ModelRequest, RequestError, SignedIn},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{
    action::{Action, Actor},
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    first_run_tests::{Stand, sign_in_with, signed_in_as, stand},
    provider::{Api, Connect, Preset, Provider, Wallet},
    provider_wallet::{
        BillingRail, CardSummary, CheckoutTopupView, ProviderWalletSnapshot, ProviderWallets,
        SavedCardTopupStatus, SavedCardTopupView, create_top_up_checkout_in,
        poll_saved_card_topup_in, read_all_in, top_up_saved_card_in,
    },
    providers::{RoutedClient, overflow_thread_to_wallet_in},
    session::{Request, handle},
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct WalletBackend {
    valid_token: String,
    refresh_count: AtomicUsize,
    wallet_answer: Option<(u16, Value)>,
    checkout_answer: Option<(u16, Value)>,
    saved_card_answer: Option<(u16, Value)>,
    poll_answer: Option<(u16, Value)>,
    models_list: Vec<Value>,
    inference_hits: Vec<String>,
    inference_answer: Option<(u16, Value)>,
    /// Runs once, as the next model request arrives.
    on_inference: Option<Box<dyn FnOnce() + Send>>,
    last_checkout_body: Option<Value>,
    last_saved_card_body: Option<Value>,
    last_poll_id: Option<String>,
    wallet_hits: usize,
}

struct WalletStand {
    origin: String,
    preset: Preset,
    backend: Arc<Mutex<WalletBackend>>,
    _server: tokio::task::JoinHandle<()>,
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [("www-authenticate", r#"Bearer error="invalid_token""#)],
        Json(json!({"error": {"code": "invalid_token", "message": "expired"}})),
    )
        .into_response()
}

fn check_bearer(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        == Some(expected)
}

async fn start_wallet_stand(preset_id: &str) -> WalletStand {
    let backend = Arc::new(Mutex::new(WalletBackend {
        valid_token: "rv_initial_1".into(),
        models_list: vec![json!({"id": "kimi-3.1-pro", "owned_by": "hosted"})],
        ..WalletBackend::default()
    }));

    let state = backend.clone();
    let app = Router::new()
        .route(
            "/oauth/token",
            post(|AxumState(state): AxumState<Arc<Mutex<WalletBackend>>>| async move {
                let mut guard = state.lock();
                let n = guard.refresh_count.fetch_add(1, Ordering::SeqCst) + 2;
                let next = format!("rv_refreshed_{n}");
                guard.valid_token = next.clone();
                Json(json!({
                    "access_token": next,
                    "token_type": "Bearer",
                    "refresh_token": format!("rt_{n}"),
                    "expires_in": 3600,
                }))
            }),
        )
        .route(
            "/api/oauth/river-pilot/wallet",
            get(
                |AxumState(state): AxumState<Arc<Mutex<WalletBackend>>>, headers: HeaderMap| async move {
                    let mut guard = state.lock();
                    guard.wallet_hits += 1;
                    if !check_bearer(&headers, &guard.valid_token) {
                        return unauthorized();
                    }
                    match &guard.wallet_answer {
                        Some((status, body)) => (
                            StatusCode::from_u16(*status).unwrap(),
                            Json(body.clone()),
                        )
                            .into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .route(
            "/api/oauth/river-pilot/topup/checkout",
            post(
                |AxumState(state): AxumState<Arc<Mutex<WalletBackend>>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let mut guard = state.lock();
                    if !check_bearer(&headers, &guard.valid_token) {
                        return unauthorized();
                    }
                    guard.last_checkout_body = Some(body);
                    match &guard.checkout_answer {
                        Some((status, ans)) => (
                            StatusCode::from_u16(*status).unwrap(),
                            Json(ans.clone()),
                        )
                            .into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .route(
            "/api/oauth/river-pilot/topup/saved-card",
            post(
                |AxumState(state): AxumState<Arc<Mutex<WalletBackend>>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let mut guard = state.lock();
                    if !check_bearer(&headers, &guard.valid_token) {
                        return unauthorized();
                    }
                    guard.last_saved_card_body = Some(body);
                    match &guard.saved_card_answer {
                        Some((status, ans)) => (
                            StatusCode::from_u16(*status).unwrap(),
                            Json(ans.clone()),
                        )
                            .into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .route(
            "/api/oauth/river-pilot/topup/saved-card/{payment_id}",
            get(
                |AxumState(state): AxumState<Arc<Mutex<WalletBackend>>>,
                 headers: HeaderMap,
                 AxumPath(payment_id): AxumPath<String>| async move {
                    let mut guard = state.lock();
                    if !check_bearer(&headers, &guard.valid_token) {
                        return unauthorized();
                    }
                    guard.last_poll_id = Some(payment_id);
                    match &guard.poll_answer {
                        Some((status, ans)) => (
                            StatusCode::from_u16(*status).unwrap(),
                            Json(ans.clone()),
                        )
                            .into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .route(
            "/v1/models",
            get(
                |AxumState(state): AxumState<Arc<Mutex<WalletBackend>>>, headers: HeaderMap| async move {
                    let guard = state.lock();
                    if !check_bearer(&headers, &guard.valid_token) {
                        return unauthorized();
                    }
                    Json(json!({ "data": guard.models_list })).into_response()
                },
            ),
        )
        .route(
            "/v1/responses",
            post(
                |AxumState(state): AxumState<Arc<Mutex<WalletBackend>>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let mut guard = state.lock();
                    if !check_bearer(&headers, &guard.valid_token) {
                        return unauthorized();
                    }
                    guard.inference_hits.push(
                        body["model"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    );
                    if let Some(act) = guard.on_inference.take() {
                        act();
                    }
                    if let Some((status, ans)) = &guard.inference_answer {
                        return (StatusCode::from_u16(*status).unwrap(), Json(ans.clone()))
                            .into_response();
                    }
                    let sse = concat!(
                        "event: response.completed\n",
                        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_api_1\",\"output\":[{\"type\":\"message\",\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok from hosted-api\"}]}],\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n\n",
                    );
                    (
                        StatusCode::OK,
                        [("content-type", "text/event-stream")],
                        sse,
                    )
                        .into_response()
                },
            ),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let mut provider = Provider::new(
        preset_id,
        Api::Responses,
        format!("{origin}/v1"),
        river_pilot_harness::Credential::Session(preset_id.to_owned()),
    );
    provider.name = "Hosted API".into();
    provider.preset = preset_id.to_owned();
    provider.models.url = Some(format!("{origin}/v1/models"));

    let preset = Preset {
        id: preset_id.to_owned(),
        name: "Hosted API".into(),
        description: "Pay-as-you-go Hosted API test preset".into(),
        connect: Connect::SignIn,
        key_url: String::new(),
        key_prefixes: Vec::new(),
        sign_in: preset_id.to_owned(),
        oauth: Some(crate::oauth::SignInConfig {
            name: "Hosted API".into(),
            issuer: format!("{origin}/oauth/river-pilot"),
            client_id: "river-pilot".into(),
            scopes: Vec::new(),
            endpoints: Some(crate::oauth::Endpoints {
                authorization: format!("{origin}/oauth/authorize"),
                token: format!("{origin}/oauth/token"),
                revocation: None,
            }),
            redirect: None,
            code_redirect: None,
            authorize_parameters: BTreeMap::new(),
            state_in_token_request: false,
        }),
        default: false,
        recommended_model: String::new(),
        first_run: false,
        order: 6,
        experimental: false,
        notice: String::new(),
        notice_url: String::new(),
        offer: None,
        icon: String::new(),
        ios_app_url: String::new(),
        appeal_url: String::new(),
        sharing: None,
        limits: None,
        referral: None,
        search: None,
        wallet: Some(Wallet {
            url: format!("{origin}/api/oauth/river-pilot/wallet"),
            checkout_url: format!("{origin}/api/oauth/river-pilot/topup/checkout"),
            saved_card_url: format!("{origin}/api/oauth/river-pilot/topup/saved-card"),
        }),
        billing: None,
        team: None,
        public_shares: None,
        chat_cache_key: false,
        open_router: false,
        repeatable_header: None,
        model_efforts: BTreeMap::new(),
        progress_keepalive_owners: vec!["hosted".into()],
        preserve_tool_choice_on_compaction_owners: vec!["hosted".into()],
        inline_developer_as_user_owners: vec!["hosted".into()],
        search_tool_owners: Vec::new(),
        native_pdf_providers: Vec::new(),
        gateway: false,
        model_offer_field: None,
        providers: vec![provider],
    };

    WalletStand {
        origin,
        preset,
        backend,
        _server: server,
    }
}

fn seed_wallet_session(root: &Path, account: &str, access_token: &str, issuer: &str) {
    let dir = root.join("sign-ins");
    fs_err::create_dir_all(&dir).unwrap();
    let payload = json!({
        "issuer": issuer,
        "client_id": "river-pilot",
        "access_token": access_token,
        "refresh_token": "rt_initial",
        "expires_at": 4_000_000_000u64,
        "epoch": 1,
    });
    crate::private_file::write(
        &dir.join(format!("{account}.json")),
        payload.to_string().as_bytes(),
        "test session",
    )
    .unwrap();
}

fn build_core(root: &Path, config: Config) -> Core {
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "test".into(),
    };
    let state = Arc::new(State::new(install, Store::open(root).unwrap(), config, None).unwrap());
    Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform))
}

fn sample_wallet_json() -> Value {
    json!({
        "wallet_id": "11111111-2222-3333-4444-555555555555",
        "wallet_label": "Personal",
        "is_team": false,
        "balance_micro_usd": 25_000_000,
        "credit_limit_micro_usd": 0,
        "held_micro_usd": 500_000,
        "available_micro_usd": 24_500_000,
        "low_balance": false,
        "can_top_up": true,
        "billing_rail": "stripe",
        "has_saved_card": true,
        "card_summary": {
            "brand": "visa",
            "last4": "4242",
            "exp_month": 12,
            "exp_year": 2030,
            "pan": "4242424242424242",
            "fingerprint": "fp_secret"
        },
        "min_topup_usd": 10,
        "billing_url": "https://billing.example.com/billing"
    })
}

#[test]
fn built_in_wallet_preset_and_validation() {
    let wallet_presets: Vec<_> = crate::provider::presets()
        .iter()
        .filter(|preset| preset.wallet.is_some())
        .collect();
    assert_eq!(wallet_presets.len(), 1, "one built-in wallet preset");
    let wallet_preset = wallet_presets[0];
    assert!(!wallet_preset.name.is_empty());
    assert_eq!(wallet_preset.connect, Connect::SignIn);
    assert_eq!(wallet_preset.sign_in, wallet_preset.id);
    assert!(!wallet_preset.first_run);
    assert!(!wallet_preset.default);
    assert!(!wallet_preset.gateway);
    assert!(
        wallet_preset.limits.is_none(),
        "wallet preset must not attach dollar balances to [limits]"
    );
    let oauth = wallet_preset.oauth.as_ref().expect("[oauth] present");
    assert!(oauth.issuer.starts_with("https://"), "{}", oauth.issuer);
    assert_eq!(oauth.client_id, "river-pilot");
    let wallet = wallet_preset.wallet.as_ref().expect("[wallet] present");
    assert!(wallet.url.starts_with("https://"), "{}", wallet.url);
    assert!(
        wallet.checkout_url.starts_with("https://"),
        "{}",
        wallet.checkout_url
    );
    assert!(
        wallet.saved_card_url.starts_with("https://"),
        "{}",
        wallet.saved_card_url
    );
    assert_eq!(wallet_preset.providers.len(), 1);
    assert_eq!(wallet_preset.providers[0].id, wallet_preset.id);
    assert!(wallet_preset.providers[0].base_url.starts_with("https://"));
    assert!(
        wallet_preset.providers[0]
            .models
            .url
            .as_deref()
            .is_some_and(|url| url.starts_with("https://"))
    );
    assert!(!wallet_preset.progress_keepalive_owners.is_empty());

    // Rejects [wallet] on non-OAuth presets.
    let key_preset = r#"
id = "bad"
name = "Bad"
description = "Key preset with wallet"
connect = "key"
[wallet]
url = "https://example.test/wallet"
[[providers]]
id = "bad"
name = "Bad"
api = "responses"
baseUrl = "https://example.test/v1"
credential = "env:BAD_KEY"
"#;
    let err = format!(
        "{:#}",
        crate::provider::parse_and_merge_presets(&[("bad", key_preset)], &[]).unwrap_err()
    );
    assert!(
        err.contains("only a preset that signs in through [oauth] exposes a wallet"),
        "{err}"
    );

    // Rejects non-https wallet URLs.
    let base = r#"
id = "ok"
name = "Ok"
description = "OAuth preset"
connect = "sign-in"
signIn = "ok"
[oauth]
name = "Ok"
issuer = "https://example.test/oauth"
clientId = "ok"
[wallet]
url = "https://example.test/wallet"
checkoutUrl = "https://example.test/checkout"
savedCardUrl = "https://example.test/saved-card"
[[providers]]
id = "ok"
name = "Ok"
api = "responses"
baseUrl = "https://example.test/v1"
credential = "session:ok"
"#;
    assert!(crate::provider::parse_and_merge_presets(&[("ok", base)], &[]).is_ok());
    for (field, old, bad) in [
        (
            "wallet.url",
            "https://example.test/wallet",
            "http://example.test/wallet",
        ),
        (
            "wallet.checkoutUrl",
            "https://example.test/checkout",
            "http://example.test/checkout",
        ),
        (
            "wallet.savedCardUrl",
            "https://example.test/saved-card",
            "javascript:alert(1)",
        ),
    ] {
        let broken = base.replace(old, bad);
        let err = format!(
            "{:#}",
            crate::provider::parse_and_merge_presets(&[("ok", &broken)], &[]).unwrap_err()
        );
        assert!(err.contains(field), "{field}: {err}");
    }
}

#[tokio::test]
async fn signed_out_wallet_makes_no_network_calls_and_signed_in_refreshes_on_401() {
    let root = tempfile::tempdir().unwrap();
    let ws = start_wallet_stand("hosted-api").await;
    let presets = [ws.preset.clone()];
    let config = Config {
        providers: ws.preset.providers.clone(),
        sign_ins: BTreeMap::from([(ws.preset.sign_in.clone(), ws.preset.oauth.clone().unwrap())]),
        ..Config::default()
    };

    // Signed out: lists account, makes zero HTTP requests.
    let core_out = build_core(root.path(), config.clone());
    let read = read_all_in(&core_out, &presets, true).await;
    assert_eq!(
        read,
        ProviderWallets {
            accounts: vec!["hosted-api".into()],
            wallets: Vec::new(),
            transient: BTreeMap::new(),
        }
    );
    assert_eq!(ws.backend.lock().wallet_hits, 0);

    // Signed in with stale access token: 401 invalid_token triggers refresh & succeeds.
    let signed_root = tempfile::tempdir().unwrap();
    seed_wallet_session(
        signed_root.path(),
        "hosted-api",
        "rv_expired_0",
        &format!("{}/oauth/river-pilot", ws.origin),
    );
    ws.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
    let core = build_core(signed_root.path(), config);
    let read = read_all_in(&core, &presets, true).await;
    assert_eq!(ws.backend.lock().refresh_count.load(Ordering::SeqCst), 1);
    assert!(read.transient.is_empty());
    assert_eq!(read.wallets.len(), 1);
    let snap = &read.wallets[0];
    assert_eq!(
        snap,
        &ProviderWalletSnapshot {
            account: "hosted-api".into(),
            name: "Hosted API".into(),
            sign_in: core.state.sign_ins.get("hosted-api").unwrap().epoch(),
            wallet_id: "11111111-2222-3333-4444-555555555555".into(),
            wallet_label: "Personal".into(),
            is_team: false,
            balance_micro_usd: 25_000_000,
            credit_limit_micro_usd: 0,
            held_micro_usd: 500_000,
            available_micro_usd: 24_500_000,
            low_balance: false,
            can_top_up: true,
            billing_rail: BillingRail::Stripe,
            has_saved_card: true,
            card_summary: Some(CardSummary {
                brand: Some("visa".into()),
                last4: Some("4242".into()),
                exp_month: Some(12),
                exp_year: Some(2030),
            }),
            min_topup_usd: 10,
            billing_url: Some("https://billing.example.com/billing".into()),
        }
    );
    // Serialized output never includes PAN or fingerprint fields.
    let serialized = serde_json::to_string(&read).unwrap();
    assert!(!serialized.contains("4242424242424242"), "{serialized}");
    assert!(!serialized.contains("fp_secret"), "{serialized}");
}

#[tokio::test]
async fn sanitizes_malformed_wallets_strips_unsafe_billing_url_and_respects_backoff() {
    let root = tempfile::tempdir().unwrap();
    let ws = start_wallet_stand("hosted-api").await;
    let presets = [ws.preset.clone()];
    seed_wallet_session(
        root.path(),
        "hosted-api",
        "rv_initial_1",
        &format!("{}/oauth/river-pilot", ws.origin),
    );
    let config = Config {
        providers: ws.preset.providers.clone(),
        sign_ins: BTreeMap::from([(ws.preset.sign_in.clone(), ws.preset.oauth.clone().unwrap())]),
        ..Config::default()
    };
    let core = build_core(root.path(), config);
    let sign_in = core.state.sign_ins.get("hosted-api").unwrap().epoch();

    // Unsafe billing URLs are stripped cleanly rather than exposed.
    for unsafe_url in [
        "http://billing.example.com/billing",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "https://user:secret@billing.example.com/billing",
    ] {
        let mut body = sample_wallet_json();
        body["billing_url"] = json!(unsafe_url);
        ws.backend.lock().wallet_answer = Some((200, body));
        let read = read_all_in(&core, &presets, false).await;
        assert_eq!(read.wallets.len(), 1, "{unsafe_url}");
        assert_eq!(read.wallets[0].billing_url, None, "{unsafe_url}");
    }

    // B1: Nullable OAuthCardSummary fields parse cleanly (partial fields kept; all-null degrades to None).
    {
        let mut partial = sample_wallet_json();
        partial["card_summary"] = json!({
            "brand": null,
            "last4": "4242",
            "exp_month": null,
            "exp_year": null
        });
        ws.backend.lock().wallet_answer = Some((200, partial));
        let read = read_all_in(&core, &presets, false).await;
        assert_eq!(read.wallets.len(), 1);
        assert_eq!(
            read.wallets[0].card_summary,
            Some(CardSummary {
                brand: None,
                last4: Some("4242".into()),
                exp_month: None,
                exp_year: None,
            })
        );

        let mut all_null = sample_wallet_json();
        all_null["card_summary"] = json!({
            "brand": null,
            "last4": null,
            "exp_month": null,
            "exp_year": null
        });
        ws.backend.lock().wallet_answer = Some((200, all_null));
        let read = read_all_in(&core, &presets, false).await;
        assert_eq!(read.wallets.len(), 1);
        assert_eq!(read.wallets[0].card_summary, None);
    }

    // B1: Invalid card_summary fields (e.g. PAN in last4, bad month) degrade ONLY
    // `card_summary` to `None` rather than discarding the entire wallet snapshot.
    for mut bad_card in [
        {
            let mut v = sample_wallet_json();
            v["card_summary"]["last4"] = json!("4242424242424242");
            v
        },
        {
            let mut v = sample_wallet_json();
            v["card_summary"]["exp_month"] = json!(13);
            v
        },
    ] {
        ws.backend.lock().wallet_answer = Some((200, bad_card.take()));
        let read = read_all_in(&core, &presets, false).await;
        assert_eq!(read.wallets.len(), 1);
        assert_eq!(read.wallets[0].card_summary, None);
        assert_eq!(read.wallets[0].available_micro_usd, 24_500_000);
        assert!(read.transient.is_empty());
    }

    // Forward-compatible unknown billing_rail deserializes as BillingRail::Unknown.
    {
        let mut future_rail = sample_wallet_json();
        future_rail["billing_rail"] = json!("gcp_marketplace");
        ws.backend.lock().wallet_answer = Some((200, future_rail));
        let read = read_all_in(&core, &presets, false).await;
        assert_eq!(read.wallets.len(), 1);
        assert_eq!(read.wallets[0].billing_rail, BillingRail::Unknown);
    }

    // Truly malformed wallet fields (min_topup_usd=0, control chars in label) -> rejected as transient.
    for mut bad in [
        {
            let mut v = sample_wallet_json();
            v["min_topup_usd"] = json!(0);
            v
        },
        {
            let mut v = sample_wallet_json();
            v["wallet_label"] = json!("Bad\u{0007}Label");
            v
        },
    ] {
        ws.backend.lock().wallet_answer = Some((200, bad.take()));
        let read = read_all_in(&core, &presets, false).await;
        assert!(read.wallets.is_empty());
        assert_eq!(read.transient.get("hosted-api"), Some(&sign_in));
    }

    // 404 is authoritatively empty; 503 is transient.
    ws.backend.lock().wallet_answer = None;
    let nf = read_all_in(&core, &presets, false).await;
    assert!(nf.wallets.is_empty() && nf.transient.is_empty());

    ws.backend.lock().wallet_answer = Some((503, json!({"error": {"message": "busy"}})));
    let busy = read_all_in(&core, &presets, false).await;
    assert!(busy.wallets.is_empty());
    assert_eq!(busy.transient.get("hosted-api"), Some(&sign_in));

    // Shared rate-limit backoff pauses background read_all but explicit refresh still queries.
    ws.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
    let scope_key = crate::providers::session_scope_key("hosted-api");
    let (_, shared) = core.state.catalog.account_epoch_and_backoff(&scope_key);
    let _ = shared.record_rate_limit(
        "m",
        0,
        Some(Duration::from_secs(5)),
        Duration::from_millis(50),
        river_pilot_harness::BusyScope::Account,
        "busy".into(),
    );
    let hits_before = ws.backend.lock().wallet_hits;
    let bg = read_all_in(&core, &presets, true).await;
    assert!(bg.wallets.is_empty());
    assert_eq!(bg.transient.get("hosted-api"), Some(&sign_in));
    assert_eq!(ws.backend.lock().wallet_hits, hits_before);

    let explicit = read_all_in(&core, &presets, false).await;
    assert_eq!(explicit.wallets.len(), 1);
    assert_eq!(ws.backend.lock().wallet_hits, hits_before + 1);
}

#[tokio::test]
async fn top_up_checkout_and_saved_card_validate_urls_inputs_and_refresh_on_401() -> Result<()> {
    let root = tempfile::tempdir().unwrap();
    let ws = start_wallet_stand("hosted-api").await;
    let presets = [ws.preset.clone()];
    seed_wallet_session(
        root.path(),
        "hosted-api",
        "rv_expired_initial",
        &format!("{}/oauth/river-pilot", ws.origin),
    );
    let config = Config {
        providers: ws.preset.providers.clone(),
        sign_ins: BTreeMap::from([(ws.preset.sign_in.clone(), ws.preset.oauth.clone().unwrap())]),
        ..Config::default()
    };
    let core = build_core(root.path(), config);

    // 1. Checkout succeeds with https URL after transparent 401 refresh.
    ws.backend.lock().checkout_answer = Some((
        200,
        json!({
            "checkout_url": "https://checkout.stripe.com/c/pay/cs_test_123",
            "session_id": "cs_test_123"
        }),
    ));
    let checkout = create_top_up_checkout_in(&core, &presets, "hosted-api", 2500).await?;
    assert_eq!(
        checkout,
        CheckoutTopupView {
            checkout_url: "https://checkout.stripe.com/c/pay/cs_test_123".into(),
            session_id: "cs_test_123".into(),
        }
    );
    assert_eq!(
        ws.backend.lock().last_checkout_body,
        Some(json!({"amount_cents": 2500}))
    );
    assert_eq!(ws.backend.lock().refresh_count.load(Ordering::SeqCst), 1);

    // 2. Rejects unsafe checkout URLs (http, javascript, credentials).
    for bad_url in [
        "http://checkout.stripe.com/c/pay/cs_1",
        "javascript:alert(1)",
        "file:///tmp/x",
        "https://user:pass@checkout.stripe.com/c/pay/cs_1",
    ] {
        ws.backend.lock().checkout_answer =
            Some((200, json!({"checkout_url": bad_url, "session_id": "cs_1"})));
        let err = create_top_up_checkout_in(&core, &presets, "hosted-api", 2500)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("unsafe or invalid"),
            "{bad_url}: {err:#}"
        );
    }

    // 3. Rejects out-of-range amount_cents.
    assert!(
        create_top_up_checkout_in(&core, &presets, "hosted-api", 50)
            .await
            .is_err()
    );

    // 4. Saved-card charge + 3DS redirect URL + poll.
    ws.backend.lock().saved_card_answer = Some((
        200,
        json!({
            "payment_id": "pay_abc_123",
            "status": "requires_action",
            "amount_usd": 25.0,
            "redirect_url": "https://hooks.stripe.com/3d_secure/auth_1",
            "message": "Complete 3DS authentication in your browser."
        }),
    ));
    let charge = top_up_saved_card_in(
        &core,
        &presets,
        "hosted-api",
        2500,
        "550e8400-e29b-41d4-a716-446655440000",
    )
    .await?;
    assert_eq!(
        charge,
        SavedCardTopupView {
            payment_id: "pay_abc_123".into(),
            status: SavedCardTopupStatus::RequiresAction,
            amount_usd: 25.0,
            redirect_url: Some("https://hooks.stripe.com/3d_secure/auth_1".into()),
            message: Some("Complete 3DS authentication in your browser.".into()),
        }
    );
    assert_eq!(
        ws.backend.lock().last_saved_card_body,
        Some(json!({
            "amount_cents": 2500,
            "request_id": "550e8400-e29b-41d4-a716-446655440000",
        }))
    );

    // Unsafe redirect_url on saved-card response is rejected.
    ws.backend.lock().saved_card_answer = Some((
        200,
        json!({
            "payment_id": "pay_bad",
            "status": "requires_action",
            "amount_usd": 25.0,
            "redirect_url": "javascript:alert(1)",
        }),
    ));
    assert!(
        top_up_saved_card_in(&core, &presets, "hosted-api", 2500, "req_1")
            .await
            .is_err()
    );

    // Poll saved-card status; rejects path-traversal payment IDs.
    ws.backend.lock().poll_answer = Some((
        200,
        json!({
            "payment_id": "pay_abc_123",
            "status": "succeeded",
            "amount_usd": 25.0,
            "redirect_url": null,
            "message": null
        }),
    ));
    let polled = poll_saved_card_topup_in(&core, &presets, "hosted-api", "pay_abc_123").await?;
    assert_eq!(polled.status, SavedCardTopupStatus::Succeeded);
    assert_eq!(
        ws.backend.lock().last_poll_id.as_deref(),
        Some("pay_abc_123")
    );

    // Forward-compatible unknown SavedCardTopupStatus deserializes as Unknown.
    ws.backend.lock().poll_answer = Some((
        200,
        json!({
            "payment_id": "pay_abc_123",
            "status": "pending_settlement",
            "amount_usd": 25.0,
            "redirect_url": null,
            "message": null
        }),
    ));
    let unknown_status =
        poll_saved_card_topup_in(&core, &presets, "hosted-api", "pay_abc_123").await?;
    assert_eq!(unknown_status.status, SavedCardTopupStatus::Unknown);

    for bad_id in ["../wallet", "pay/123", "pay?foo=1", ""] {
        assert!(
            poll_saved_card_topup_in(&core, &presets, "hosted-api", bad_id)
                .await
                .is_err(),
            "{bad_id:?}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn only_this_computers_user_may_call_wallet_and_overflow_backend_methods() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let calls = [
        ("provider_wallets", json!({})),
        ("refresh_provider_wallets", json!({})),
        (
            "top_up_provider_wallet_saved_card",
            json!({"account": "hosted-api", "amountCents": 2500, "requestId": "req-1"}),
        ),
        (
            "poll_provider_wallet_saved_card",
            json!({"account": "hosted-api", "paymentId": "pay-1"}),
        ),
        (
            "create_provider_wallet_checkout",
            json!({"account": "hosted-api", "amountCents": 2500}),
        ),
        (
            "overflow_thread_to_wallet",
            json!({"threadId": "t1", "model": "kimi-3.1-pro"}),
        ),
        ("ensure_wallet_preset", json!({"preset": "hosted-api"})),
        ("ensure_sign_in", json!({"account": "hosted-api"})),
    ];
    for actor in [
        Actor::RemoteControl,
        Actor::Peer("hub".into()),
        Actor::Agent("thread".into()),
    ] {
        for (method, params) in &calls {
            let err = handle(
                &core,
                actor.clone(),
                Request::Backend {
                    method: (*method).into(),
                    params: params.clone(),
                },
            )
            .await
            .unwrap_err();
            assert!(
                format!("{err:#}").contains("Only this computer's user"),
                "{actor:?} calling {method}: {err:#}"
            );
        }
    }
    assert_eq!(
        handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "provider_wallets".into(),
                params: json!({}),
            },
        )
        .await?,
        json!({"accounts": [], "wallets": []})
    );

    // B2: `shared_client = true` windows connect as `Actor::User` and must be
    // refused from every wallet, top-up, overflow, and wallet-preset RPC as
    // well as patching `autoOverflowToWallet`.
    let shared_policy = crate::session::CallPolicy {
        require_simulator_probe: true,
        ..Default::default()
    };
    for (method, params) in &calls {
        let err = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            Request::Backend {
                method: (*method).into(),
                params: params.clone(),
            },
            None,
            shared_policy.clone(),
            true,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("shared-daemon client"),
            "shared_client must refuse {method}: {err:#}"
        );
    }
    let cfg_err = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Act {
            action: Action::SetConfig {
                patch: json!({"autoOverflowToWallet": true}),
            },
        },
        None,
        shared_policy,
        true,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{cfg_err:#}").contains("shared-daemon client"),
        "{cfg_err:#}"
    );
    Ok(())
}

#[test]
fn auto_overflow_preference_defaults_false_and_lives_in_rollback_safe_side_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let side = dir.path().join("provider-overflow.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();

    assert!(!crate::config::load(&path).unwrap().auto_overflow_to_wallet);

    let updated = crate::config::patch_file(&path, json!({"autoOverflowToWallet": true})).unwrap();
    assert!(updated.auto_overflow_to_wallet);
    // `config.toml` remains completely untouched for strict older readers.
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert!(
        fs_err::read_to_string(&side)
            .unwrap()
            .contains("autoOverflowToWallet = true")
    );
    assert!(crate::config::load(&path).unwrap().auto_overflow_to_wallet);

    // Non-boolean patch is rejected.
    assert!(crate::config::patch_file(&path, json!({"autoOverflowToWallet": "yes"})).is_err());
}

#[tokio::test]
async fn ensure_sign_in_adds_only_builtin_sign_in_without_adding_providers() -> Result<()> {
    let preset = crate::provider::presets()
        .iter()
        .find(|preset| !preset.sign_in.is_empty() && preset.oauth.is_some())
        .expect("at least one built-in OAuth sign-in preset must exist");
    let account = preset.sign_in.as_str();
    let expected_oauth = preset.oauth.as_ref().expect("preset oauth");

    let root = tempfile::tempdir()?;
    let cfg_path = root.path().join("config.toml");
    fs_err::write(
        &cfg_path,
        r#"
defaultModel = "local-model/test"

[[providers]]
id = "local-model"
name = "Local Model"
api = "responses"
baseUrl = "http://127.0.0.1:9/v1"
auth = "bearer"
credential = "none"

[providers.models]
fixed = ["test"]
"#,
    )?;
    let config = crate::config::load(&cfg_path)?;
    assert!(!config.sign_ins.contains_key(account));
    let initial_providers = config.providers.clone();

    let store = Store::open(root.path())?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().to_path_buf(),
            resource_dir: root.path().to_path_buf(),
            system_config_dir: root.path().to_path_buf(),
            version: "test".into(),
        },
        store,
        config,
        None,
    )?);
    let core = Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform));
    assert!(core.state.sign_ins.get(account).is_err());

    // First call adds only `signIns[account]` and leaves `providers` completely untouched.
    let first = crate::providers::ensure_sign_in_at_for_test(&core, &cfg_path, account).await?;
    assert_eq!(first, json!({ "account": account, "added": true }));
    let updated = crate::config::load(&cfg_path)?;
    assert_eq!(updated.providers, initial_providers);
    assert_eq!(updated.sign_ins.get(account), Some(expected_oauth));
    assert!(
        core.state.sign_ins.get(account).is_ok(),
        "sign_ins must be configured immediately after ensure_sign_in"
    );

    // Second call is an idempotent no-op.
    let second = crate::providers::ensure_sign_in_at_for_test(&core, &cfg_path, account).await?;
    assert_eq!(second, json!({ "account": account, "added": false }));

    // Built-in sign-ins without an `[oauth]` section (e.g. ChatGPT when compiled in) are a clean no-op.
    #[cfg(river_pilot_chatgpt_sign_in)]
    {
        let no_oauth_preset = crate::provider::presets()
            .iter()
            .find(|preset| !preset.sign_in.is_empty() && preset.oauth.is_none())
            .expect("built-in non-oauth sign-in preset must exist when chatgpt sign-in is enabled");
        let no_oauth = crate::providers::ensure_sign_in_at_for_test(
            &core,
            &cfg_path,
            &no_oauth_preset.sign_in,
        )
        .await?;
        assert_eq!(
            no_oauth,
            json!({ "account": no_oauth_preset.sign_in, "added": false })
        );
        assert_eq!(crate::config::load(&cfg_path)?.providers, initial_providers);
    }
    #[cfg(not(river_pilot_chatgpt_sign_in))]
    {
        assert!(
            crate::providers::ensure_sign_in_at_for_test(&core, &cfg_path, crate::oauth::CHATGPT)
                .await
                .is_err()
        );
    }

    // Unknown sign-in account fails cleanly without modifying config.
    assert!(
        crate::providers::ensure_sign_in_at_for_test(&core, &cfg_path, "nonexistent-acct")
            .await
            .is_err()
    );
    assert_eq!(crate::config::load(&cfg_path)?.providers, initial_providers);
    Ok(())
}

async fn setup_hosted_and_api(
    root: &Path,
    hosted_stand: &Stand,
    api_stand: &WalletStand,
    auto_overflow: bool,
) -> (Core, Vec<Preset>, String) {
    signed_in_as(hosted_stand, root, &hosted_stand.preset.sign_in).await;
    seed_wallet_session(
        root,
        &api_stand.preset.sign_in,
        "rv_initial_1",
        &format!("{}/oauth/river-pilot", api_stand.origin),
    );
    hosted_stand.service.lock().listing = json!({
        "data": [{"id": "kimi-3.1-pro", "owned_by": "hosted"}]
    });

    let mut providers = hosted_stand.preset.providers.clone();
    providers.extend(api_stand.preset.providers.clone());
    let mut sign_ins = BTreeMap::new();
    sign_ins.insert(
        hosted_stand.preset.sign_in.clone(),
        hosted_stand.preset.oauth.clone().unwrap(),
    );
    sign_ins.insert(
        api_stand.preset.sign_in.clone(),
        api_stand.preset.oauth.clone().unwrap(),
    );
    let config = Config {
        providers,
        sign_ins,
        auto_overflow_to_wallet: auto_overflow,
        ..Config::default()
    };
    let core = build_core(root, config);
    let thread_id = uuid::Uuid::new_v4().to_string();
    let workspace = crate::model::Workspace {
        cwd: root.to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: "2026-12-03T18:30:00Z".into(),
        remote: None,
    };
    let hosted_model = format!("{}/kimi-3.1-pro", hosted_stand.preset.providers[0].id);
    {
        let mut store = core.state.store.lock();
        store
            .create(&thread_id, "Overflow test", workspace)
            .unwrap();
        store
            .patch(json!({"id": thread_id, "model": hosted_model}))
            .unwrap();
    }
    let presets = vec![hosted_stand.preset.clone(), api_stand.preset.clone()];
    (core, presets, thread_id)
}

fn minimal_request(model: &str) -> ModelRequest {
    ModelRequest {
        model: model.to_owned(),
        effort: None,
        instructions: "be helpful".into(),
        input: vec![],
        tools: vec![],
        web_search: None,
        thread: Some("thread-overflow-1".into()),
        tools_read_only: false,
        force_tools_none: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_overflow_opt_in_switches_thread_and_privacy_lock_prevents_silent_reversion()
-> Result<()> {
    let hosted_stand = stand().await;
    let api_stand = start_wallet_stand("hosted-api").await;
    api_stand.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
    hosted_stand.service.lock().inference_answer = Some((
        429,
        Vec::new(),
        json!({"error": {
            "code": "quota_exhausted",
            "message": "5-hour usage limit reached.",
            "retryable": false
        }}),
    ));
    let hosted_model = format!("{}/kimi-3.1-pro", hosted_stand.preset.providers[0].id);

    // 1. Default (`auto_overflow_to_wallet = false`): does NOT auto-overflow;
    //    raises limit card with `overflowTarget` and leaves thread untouched.
    {
        let root = tempfile::tempdir()?;
        let (core, presets, tid) =
            setup_hosted_and_api(root.path(), &hosted_stand, &api_stand, false).await;
        let client = RoutedClient::new(core.clone())
            .with_thread(tid.clone())
            .with_thread_overflow()
            .with_presets(presets);
        let (tx, mut rx) = mpsc::channel(32);
        let req = minimal_request(&hosted_model);
        let (res, ()) = tokio::join!(client.stream(&req, tx), async {
            while rx.recv().await.is_some() {}
        });
        assert!(matches!(
            res.unwrap_err().downcast_ref::<RequestError>(),
            Some(RequestError::Terminal(_))
        ));
        let thread = core.state.store.lock().thread(&tid)?;
        assert_eq!(thread.model, hosted_model);
        assert!(!thread.privacy_locked);
        assert!(api_stand.backend.lock().inference_hits.is_empty());

        let notices = core.state.notices.lock().clone();
        assert_eq!(notices.len(), 1);
        let target = notices[0]
            .overflow_target
            .as_ref()
            .expect("limit card carries overflow target");
        assert_eq!(target.preset, "hosted-api");
        assert_eq!(target.model, "kimi-3.1-pro");
        assert_eq!(target.thread_id.as_deref(), Some(tid.as_str()));

        // #7: A second thread hitting quota deduplicates into ONE limit card
        // updated to the second thread's target rather than stacking duplicates.
        let tid2 = uuid::Uuid::new_v4().to_string();
        let workspace = crate::model::Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: "2026-12-03T18:30:00Z".into(),
            remote: None,
        };
        {
            let mut store = core.state.store.lock();
            store.create(&tid2, "Second overflow", workspace)?;
            store.patch(json!({"id": tid2, "model": hosted_model}))?;
        }
        let client2 = RoutedClient::new(core.clone())
            .with_thread(tid2.clone())
            .with_thread_overflow()
            .with_presets(vec![hosted_stand.preset.clone(), api_stand.preset.clone()]);
        let (tx2, mut rx2) = mpsc::channel(32);
        let (res2, ()) = tokio::join!(client2.stream(&req, tx2), async {
            while rx2.recv().await.is_some() {}
        });
        assert!(res2.is_err());
        let deduped = core.state.notices.lock().clone();
        assert_eq!(deduped.len(), 1, "limit card must not multiply per thread");
        assert_eq!(
            deduped[0]
                .overflow_target
                .as_ref()
                .and_then(|t| t.thread_id.as_deref()),
            Some(tid2.as_str())
        );

        // B3: A threadless client (title/next-message/connection probe) never attaches overflowTarget.
        core.state.notices.lock().clear();
        let threadless = RoutedClient::new(core.clone())
            .with_presets(vec![hosted_stand.preset.clone(), api_stand.preset.clone()]);
        let (tx3, mut rx3) = mpsc::channel(32);
        let (res3, ()) = tokio::join!(threadless.stream(&req, tx3), async {
            while rx3.recv().await.is_some() {}
        });
        assert!(res3.is_err());
        let threadless_notices = core.state.notices.lock().clone();
        assert_eq!(threadless_notices.len(), 1);
        assert_eq!(
            threadless_notices[0].overflow_target, None,
            "threadless clients must never emit an overflowTarget"
        );
    }

    // 2. Opt-in (`auto_overflow_to_wallet = true`) with $0 wallet: does NOT overflow.
    {
        let root = tempfile::tempdir()?;
        let mut zero_wallet = sample_wallet_json();
        zero_wallet["available_micro_usd"] = json!(0);
        zero_wallet["balance_micro_usd"] = json!(0);
        zero_wallet["low_balance"] = json!(true);
        api_stand.backend.lock().wallet_answer = Some((200, zero_wallet));

        let (core, presets, tid) =
            setup_hosted_and_api(root.path(), &hosted_stand, &api_stand, true).await;
        let client = RoutedClient::new(core.clone())
            .with_thread(tid.clone())
            .with_thread_overflow()
            .with_presets(presets);
        let (tx, mut rx) = mpsc::channel(32);
        let req = minimal_request(&hosted_model);
        let (res, ()) = tokio::join!(client.stream(&req, tx), async {
            while rx.recv().await.is_some() {}
        });
        assert!(res.is_err());
        let thread = core.state.store.lock().thread(&tid)?;
        assert_eq!(thread.model, hosted_model);
        assert!(!thread.privacy_locked);
        assert!(api_stand.backend.lock().inference_hits.is_empty());
    }

    // 3. Opt-in (`auto_overflow_to_wallet = true`) with funded wallet:
    //    auto-overflows onto `hosted-api/kimi-3.1-pro`, sets `privacy_locked = true`,
    //    completes the turn seamlessly, and NEVER silently reverts even after the source resets.
    {
        let root = tempfile::tempdir()?;
        api_stand.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
        let (core, presets, tid) =
            setup_hosted_and_api(root.path(), &hosted_stand, &api_stand, true).await;
        let client = RoutedClient::new(core.clone())
            .with_thread(tid.clone())
            .with_thread_overflow()
            .with_presets(presets.clone());
        let (tx, mut rx) = mpsc::channel(32);
        let req = minimal_request(&hosted_model);
        let (res, ()) = tokio::join!(client.stream(&req, tx), async {
            while rx.recv().await.is_some() {}
        });
        res.expect("overflow completed transparently on hosted-api");
        let thread = core.state.store.lock().thread(&tid)?;
        assert_eq!(thread.model, "hosted-api/kimi-3.1-pro");
        assert!(thread.privacy_locked);
        assert_eq!(
            api_stand.backend.lock().inference_hits,
            vec!["kimi-3.1-pro".to_owned()]
        );

        // Now simulate the 5h hosted window resetting (`200 OK` on source again).
        // Even if an in-flight session passes the stale source model ref,
        // `RoutedClient` keeps the thread on `hosted-api/kimi-3.1-pro` and never reverts!
        hosted_stand.service.lock().inference_answer = None;
        let hosted_hits_before = hosted_stand.service.lock().inference.len();
        let (tx2, mut rx2) = mpsc::channel(32);
        let (res2, ()) = tokio::join!(client.stream(&req, tx2), async {
            while rx2.recv().await.is_some() {}
        });
        res2.expect("subsequent call stays on hosted-api");
        assert_eq!(
            hosted_stand.service.lock().inference.len(),
            hosted_hits_before,
            "privacy-locked thread must never revert to a trace-shared source"
        );
        assert_eq!(api_stand.backend.lock().inference_hits.len(), 2);

        // `Store::patch` refuses clearing `privacyLocked`.
        assert!(
            core.state
                .store
                .lock()
                .patch(json!({"id": tid, "privacyLocked": false}))
                .is_err()
        );

        // `Action::SetModel` refuses switching the privacy-locked thread back to the source
        // when trace sharing is active or unknown.
        let revert_err = crate::action::dispatch(
            &core,
            Actor::User,
            Action::SetModel {
                id: tid.clone(),
                model: hosted_model.clone(),
                effort: String::new(),
                window: 0,
                context_window: None,
            },
        )
        .await
        .unwrap_err();
        assert!(
            format!("{revert_err:#}").contains("privacy-locked"),
            "{revert_err:#}"
        );

        // #9: An unparseable `<missing-provider>/<model>` reference is NOT treated as
        // trace-shared and fails cleanly via normal routing rather than rewriting to `thread.model`.
        let unknown_req = minimal_request("missing-provider/kimi-3.1-pro");
        let (tx_u, mut rx_u) = mpsc::channel(32);
        let (res_u, ()) = tokio::join!(client.stream(&unknown_req, tx_u), async {
            while rx_u.recv().await.is_some() {}
        });
        assert!(res_u.is_err());

        // #8: When a sharing-capable account's sharing is explicitly disabled (`enabled: false`,
        // such as staff or a future private non-sharing plan) at the CURRENT sign-in epoch,
        // it is NOT treated as trace-shared.
        let current_epoch = core
            .state
            .sign_ins
            .get(&hosted_stand.preset.sign_in)
            .unwrap()
            .epoch();
        core.state.sharing.set_for_test(crate::sharing::Offer {
            account: hosted_stand.preset.sign_in.clone(),
            name: hosted_stand.preset.name.clone(),
            sign_in: current_epoch,
            epoch: None,
            subject: None,
            email: None,
            offered: false,
            required: false,
            enabled: false,
            version: json!(1),
            revision: 1,
            title: String::new(),
            disclosure: String::new(),
            policy_url: None,
            asked: true,
            promotion: None,
            notice: None,
            stopped_on_upgrade: false,
        });
        assert!(
            !crate::providers::is_trace_shared_provider(
                &core,
                &hosted_stand.preset.providers[0],
                &presets
            ),
            "sharing-disabled account must not be treated as trace-shared"
        );
    }

    // #4: When auto-overflow retries on `hosted-api` and `hosted-api` itself fails with
    // a terminal quota error, the shared stream loop raises the refusal/limit card once
    // without looping a second time.
    {
        let root = tempfile::tempdir()?;
        hosted_stand.service.lock().inference_answer = Some((
            429,
            Vec::new(),
            json!({"error": {
                "code": "quota_exhausted",
                "message": "5-hour usage limit reached.",
                "retryable": false
            }}),
        ));
        api_stand.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
        api_stand.backend.lock().inference_hits.clear();
        api_stand.backend.lock().inference_answer = Some((
            402,
            json!({"error": {
                "code": "insufficient_quota",
                "message": "Hosted API credits exhausted.",
                "retryable": false
            }}),
        ));
        let (core, presets, tid) =
            setup_hosted_and_api(root.path(), &hosted_stand, &api_stand, true).await;
        let client = RoutedClient::new(core.clone())
            .with_thread(tid.clone())
            .with_thread_overflow()
            .with_presets(presets);
        let (tx, mut rx) = mpsc::channel(32);
        let req = minimal_request(&hosted_model);
        let (res, ()) = tokio::join!(client.stream(&req, tx), async {
            while rx.recv().await.is_some() {}
        });
        assert!(res.is_err());
        assert_eq!(api_stand.backend.lock().inference_hits.len(), 1);
        // Because the wallet route rejected before emitting any output, the
        // thread is NOT permanently privacy-locked onto the failing wallet route.
        let unmutated = core.state.store.lock().thread(&tid)?;
        assert_eq!(unmutated.model, hosted_model);
        assert!(!unmutated.privacy_locked);
        let notices = core.state.notices.lock().clone();
        assert_eq!(notices.len(), 1);
        assert!(
            notices[0].title.contains("Hosted API limit reached"),
            "{notices:?}"
        );
        assert_eq!(notices[0].overflow_target, None);
        api_stand.backend.lock().inference_answer = None;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_from_wallet_credits_never_searches_through_the_plan() -> Result<()> {
    let hosted_stand = stand().await;
    let api_stand = start_wallet_stand("hosted-api").await;
    api_stand.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
    hosted_stand.service.lock().search = Some((
        (
            200,
            Vec::new(),
            json!({"available": true, "used_today": 0, "daily_limit": 2000}),
        ),
        (200, Vec::new(), json!({"results": []})),
    ));
    let plan = &hosted_stand.preset.providers[0].id;
    let model = format!("{plan}/kimi-3.1-pro");
    let query = crate::web_search::Query::parse(json!({"query": "rust"}))?;

    // The user may pick another model while the wallet's first answer is on
    // its way. The thread then keeps that one and is not locked, but this
    // turn's answer still came from the wallet.
    for picked in [None, Some(format!("{plan}/glm-fixture"))] {
        let root = tempfile::tempdir()?;
        hosted_stand.service.lock().inference_answer = None;
        hosted_stand.service.lock().searches.clear();
        api_stand.backend.lock().inference_hits.clear();
        let (core, presets, tid) =
            setup_hosted_and_api(root.path(), &hosted_stand, &api_stand, true).await;
        crate::account_search::refresh(&core, &presets).await;
        *core.state.account_search.presets.lock() = Some(presets.clone());
        let client = RoutedClient::new(core.clone())
            .with_thread(tid.clone())
            .with_thread_overflow()
            .with_presets(presets.clone());
        let request = minimal_request(&model);
        let send = async || {
            let (tx, mut rx) = mpsc::channel(32);
            let (result, ()) = tokio::join!(client.stream(&request, tx), async {
                while rx.recv().await.is_some() {}
            });
            result.map(|completion| completion.account)
        };
        let search = |by: Option<SignedIn>| {
            let search = crate::account_search::search_in_turn(&core, &query, || {});
            crate::account_search::ANSWERED_BY.scope(by, search)
        };

        let plan_account = send().await?;
        search(plan_account.clone()).await?;
        assert_eq!(hosted_stand.service.lock().searches.len(), 1);

        hosted_stand.service.lock().inference_answer = Some((
            429,
            Vec::new(),
            json!({"error": {
                "code": "quota_exhausted",
                "message": "5-hour usage limit reached.",
                "retryable": false
            }}),
        ));
        if let Some(model) = picked.clone() {
            let (core, id) = (core.clone(), tid.clone());
            api_stand.backend.lock().on_inference = Some(Box::new(move || {
                let mut store = core.state.store.lock();
                store.patch(json!({"id": id, "model": model})).unwrap();
            }));
        }
        let wallet_account = send().await?;
        assert_eq!(wallet_account.as_ref().unwrap().account, "hosted-api");
        assert_eq!(api_stand.backend.lock().inference_hits.len(), 1);
        let thread = core.state.store.lock().thread(&tid)?;
        assert_eq!(thread.privacy_locked, picked.is_none());
        if let Some(picked) = picked {
            assert_eq!(thread.model, picked);
        }
        let error = search(wallet_account).await.unwrap_err();
        assert!(error.to_string().contains("not available"), "{error}");
        assert_eq!(hosted_stand.service.lock().searches.len(), 1);
        // One that the plan's earlier answer asked for still goes to the plan.
        search(plan_account).await?;
        assert_eq!(hosted_stand.service.lock().searches.len(), 2);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn one_click_overflow_action_validates_balance_sets_privacy_lock_and_clears_notice()
-> Result<()> {
    let hosted_stand = stand().await;
    let api_stand = start_wallet_stand("hosted-api").await;
    let root = tempfile::tempdir()?;
    let (core, presets, tid) =
        setup_hosted_and_api(root.path(), &hosted_stand, &api_stand, false).await;

    // Seed a source limit notice and mark the thread failed (as after 429 quota_exhausted).
    crate::errors::show(
        &core,
        crate::errors::Notice {
            open_providers: true,
            overflow_target: Some(crate::errors::OverflowNotice {
                preset: "hosted-api".into(),
                model: "kimi-3.1-pro".into(),
                thread_id: Some(tid.clone()),
            }),
            ..crate::errors::Notice::new("Hosted limit reached", "5-hour limit reached.")
        },
    );
    core.state
        .store
        .lock()
        .event(&json!({"threadId": tid, "kind": "status", "status": "failed"}))?;

    // B3: Refuses overflowing a thread whose current provider is NOT an overflow source
    // (e.g. already on BYOK OpenAI) or whose model no longer matches the card's model.
    {
        let mut config = core.state.config.lock().clone();
        let mut byok = Provider::new(
            "openai",
            Api::Responses,
            "https://api.openai.com/v1",
            river_pilot_harness::Credential::Env("OPENAI_API_KEY".into()),
        );
        byok.preset = "openai".into();
        config.providers.push(byok);
        *core.state.config.lock() = config;

        let byok_tid = uuid::Uuid::new_v4().to_string();
        let workspace = crate::model::Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: "2026-12-03T18:30:00Z".into(),
            remote: None,
        };
        {
            let mut store = core.state.store.lock();
            store.create(&byok_tid, "BYOK thread", workspace)?;
            store.patch(json!({"id": byok_tid, "model": "openai/gpt-5.5"}))?;
        }
        api_stand.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
        let byok_err =
            overflow_thread_to_wallet_in(&core, &presets, &byok_tid, Some("kimi-3.1-pro"), None)
                .await
                .unwrap_err();
        assert!(
            format!("{byok_err:#}").contains("eligible overflow source"),
            "{byok_err:#}"
        );
        let unchanged = core.state.store.lock().thread(&byok_tid)?;
        assert_eq!(unchanged.model, "openai/gpt-5.5");
        assert!(!unchanged.privacy_locked);

        // Stale model mismatch on an overflow-source thread is also refused.
        let mismatch_err =
            overflow_thread_to_wallet_in(&core, &presets, &tid, Some("other-model"), None)
                .await
                .unwrap_err();
        assert!(
            format!("{mismatch_err:#}").contains("Thread model changed"),
            "{mismatch_err:#}"
        );
    }

    // #7: `withdraw_overflow(core, Some(other_id))` does NOT clear `tid`'s card
    // or a non-overflow notice.
    crate::errors::needs_you(&core, "Unrelated card", "Keep me.");
    crate::errors::withdraw_overflow(&core, Some("different-thread"));
    assert_eq!(core.state.notices.lock().len(), 2);

    // $0 wallet is refused cleanly.
    let mut zero = sample_wallet_json();
    zero["available_micro_usd"] = json!(0);
    api_stand.backend.lock().wallet_answer = Some((200, zero));
    let err = overflow_thread_to_wallet_in(&core, &presets, &tid, Some("kimi-3.1-pro"), None)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("Add credits"), "{err:#}");

    // Funded wallet switches thread privately, sets privacyLocked, withdraws ONLY `tid`'s notice.
    api_stand.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
    let ans =
        overflow_thread_to_wallet_in(&core, &presets, &tid, Some("kimi-3.1-pro"), None).await?;
    assert_eq!(ans["model"], "hosted-api/kimi-3.1-pro");
    assert_eq!(ans["resumed"], true);
    let updated = core.state.store.lock().thread(&tid)?;
    assert_eq!(updated.model, "hosted-api/kimi-3.1-pro");
    assert!(updated.privacy_locked);
    let remaining_notices = core.state.notices.lock().clone();
    assert_eq!(remaining_notices.len(), 1);
    assert_eq!(remaining_notices[0].title, "Unrelated card");

    // Attempting to overflow an already privacy-locked thread is refused cleanly.
    let again_err = overflow_thread_to_wallet_in(&core, &presets, &tid, Some("kimi-3.1-pro"), None)
        .await
        .unwrap_err();
    assert!(
        format!("{again_err:#}").contains("already running privately"),
        "{again_err:#}"
    );

    // Signing out and signing back in on hosted-stand still leaves `sign_in` epoch valid.
    let session = core
        .state
        .sign_ins
        .get(&hosted_stand.preset.sign_in)
        .unwrap();
    session.sign_out().await?;
    sign_in_with(&hosted_stand, &session).await;
    let still_locked = core.state.store.lock().thread(&tid)?;
    assert!(still_locked.privacy_locked);
    assert_eq!(still_locked.model, "hosted-api/kimi-3.1-pro");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_sharing_offer_from_previous_sign_in_epoch_fails_closed_for_privacy_locked_threads()
-> Result<()> {
    let hosted_stand = stand().await;
    let api_stand = start_wallet_stand("hosted-api").await;
    api_stand.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
    let root = tempfile::tempdir()?;
    let (core, presets, tid) =
        setup_hosted_and_api(root.path(), &hosted_stand, &api_stand, false).await;

    let hosted_account = hosted_stand.preset.sign_in.clone();
    let hosted_provider = hosted_stand.preset.providers[0].clone();
    let hosted_model = format!("{}/kimi-3.1-pro", hosted_provider.id);

    // Lock the thread privately onto wallet credits.
    {
        let mut store = core.state.store.lock();
        store.patch(json!({
            "id": tid,
            "model": "hosted-api/kimi-3.1-pro",
            "privacyLocked": true,
        }))?;
    }

    // Account A has sharing disabled at its current sign-in epoch -> NOT trace-shared.
    let session = core.state.sign_ins.get(&hosted_account).unwrap();
    let epoch_a = session.epoch();
    core.state.sharing.set_for_test(crate::sharing::Offer {
        account: hosted_account.clone(),
        name: hosted_stand.preset.name.clone(),
        sign_in: epoch_a,
        epoch: Some("epoch-a".into()),
        subject: Some("acct-a".into()),
        email: Some("a@example.com".into()),
        offered: false,
        required: false,
        enabled: false,
        version: json!(1),
        revision: 1,
        title: String::new(),
        disclosure: String::new(),
        policy_url: None,
        asked: true,
        promotion: None,
        notice: None,
        stopped_on_upgrade: false,
    });
    assert_eq!(
        core.state.sharing.is_enabled(&hosted_account, epoch_a),
        Some(false)
    );
    assert!(!crate::providers::is_trace_shared_provider(
        &core,
        &hosted_provider,
        &presets
    ));

    // User signs out of Account A -> fail-closed immediately.
    session.sign_out().await?;
    assert!(
        crate::providers::is_trace_shared_provider(&core, &hosted_provider, &presets),
        "signed-out sharing preset must fail closed"
    );

    // User signs into Account B (new sign-in epoch), while `Held` still holds
    // Account A's stale `enabled: false` offer (refresh pending or failed).
    sign_in_with(&hosted_stand, &session).await;
    let epoch_b = session.epoch();
    assert_ne!(epoch_b, epoch_a);
    assert_eq!(
        core.state.sharing.is_enabled(&hosted_account, epoch_b),
        None
    );
    assert!(
        crate::providers::is_trace_shared_provider(&core, &hosted_provider, &presets),
        "stale sharing-disabled offer from an older sign-in epoch must fail closed"
    );

    // Privacy-locked thread must refuse routing onto the hosted provider when
    // sharing state for the new sign-in epoch is unconfirmed (even with an
    // explicit non-overflow-source rewrite bypass — `RoutedClient::stream` checks
    // `is_trace_shared_provider` after routing).
    {
        let store = core.state.store.lock();
        let mut t = store.thread(&tid)?;
        t.model = hosted_model.clone();
        store.save_thread(&t)?;
    }
    let client = RoutedClient::new(core.clone())
        .with_thread(tid.clone())
        .with_thread_overflow()
        .with_presets(presets.clone());
    let (tx, mut rx) = mpsc::channel(32);
    let req = minimal_request(&hosted_model);
    let (res, ()) = tokio::join!(client.stream(&req, tx), async {
        while rx.recv().await.is_some() {}
    });
    let err = res.unwrap_err();
    assert!(
        format!("{err:#}").contains("privacy-locked"),
        "expected privacy-lock refusal on stale epoch, got: {err:#}"
    );
    assert!(hosted_stand.service.lock().inference.is_empty());

    // `Action::SetModel` also refuses switching a privacy-locked thread back
    // to a built-in sharing preset whose current sign-in epoch is unconfirmed.
    {
        let store = core.state.store.lock();
        let mut t = store.thread(&tid)?;
        t.model = "hosted-api/kimi-3.1-pro".into();
        store.save_thread(&t)?;
    }
    let built_in_sharing = crate::provider::presets()
        .iter()
        .find(|preset| preset.sharing.is_some() && preset.wallet.is_none());
    if let Some(preset) = built_in_sharing {
        let mut cfg = core.state.config.lock().clone();
        let prov = preset.providers[0].clone();
        let model_ref = format!("{}/kimi-3.1-pro", prov.id);
        cfg.providers.push(prov);
        *core.state.config.lock() = cfg;
        core.state.sharing.set_for_test(crate::sharing::Offer {
            account: preset.sign_in.clone(),
            name: preset.name.clone(),
            sign_in: 1,
            epoch: None,
            subject: None,
            email: None,
            offered: false,
            required: false,
            enabled: false,
            version: json!(1),
            revision: 1,
            title: String::new(),
            disclosure: String::new(),
            policy_url: None,
            asked: true,
            promotion: None,
            notice: None,
            stopped_on_upgrade: false,
        });
        let set_err = crate::action::dispatch(
            &core,
            Actor::User,
            Action::SetModel {
                id: tid.clone(),
                model: model_ref,
                effort: String::new(),
                window: 0,
                context_window: None,
            },
        )
        .await
        .unwrap_err();
        assert!(
            format!("{set_err:#}").contains("privacy-locked"),
            "{set_err:#}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn auxiliary_thread_request_never_auto_overflows_or_mutates_byok_thread() -> Result<()> {
    let hosted_stand = stand().await;
    let api_stand = start_wallet_stand("hosted-api").await;
    api_stand.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
    api_stand.backend.lock().inference_hits.clear();
    hosted_stand.service.lock().inference_answer = Some((
        429,
        Vec::new(),
        json!({"error": {
            "code": "quota_exhausted",
            "message": "5-hour usage limit reached.",
            "retryable": false
        }}),
    ));

    let root = tempfile::tempdir()?;
    let (core, presets, _hosted_tid) =
        setup_hosted_and_api(root.path(), &hosted_stand, &api_stand, true).await;

    // Add a BYOK provider and thread (e.g. a user thread analyzed by `memory_dream`).
    {
        let mut config = core.state.config.lock().clone();
        let mut byok = Provider::new(
            "openai",
            Api::Responses,
            "https://api.openai.com/v1",
            river_pilot_harness::Credential::Env("OPENAI_API_KEY".into()),
        );
        byok.preset = "openai".into();
        config.providers.push(byok);
        *core.state.config.lock() = config;
    }
    let byok_tid = uuid::Uuid::new_v4().to_string();
    let workspace = crate::model::Workspace {
        cwd: root.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: "2026-12-03T18:30:00Z".into(),
        remote: None,
    };
    {
        let mut store = core.state.store.lock();
        store.create(&byok_tid, "BYOK thread", workspace)?;
        store.patch(json!({"id": byok_tid, "model": "openai/gpt-5.5"}))?;
    }

    // Auxiliary caller (`memory_dream` / `title` / etc.): calls `.with_thread(byok_tid)`
    // WITHOUT `.with_thread_overflow()`, sending a request to the hosted provider.
    let hosted_model = format!("{}/kimi-3.1-pro", hosted_stand.preset.providers[0].id);
    let aux_client = RoutedClient::new(core.clone())
        .with_thread(byok_tid.clone())
        .with_presets(presets.clone());
    let (tx, mut rx) = mpsc::channel(32);
    let req = minimal_request(&hosted_model);
    let (res, ()) = tokio::join!(aux_client.stream(&req, tx), async {
        while rx.recv().await.is_some() {}
    });
    assert!(res.is_err());

    // Source BYOK thread must be completely untouched: model and privacy_locked unchanged,
    // no wallet inference hits, and no overflowTarget pointing at `byok_tid`.
    let byok = core.state.store.lock().thread(&byok_tid)?;
    assert_eq!(byok.model, "openai/gpt-5.5");
    assert!(!byok.privacy_locked);
    assert!(api_stand.backend.lock().inference_hits.is_empty());
    let notices = core.state.notices.lock().clone();
    assert!(
        notices
            .iter()
            .all(|notice| notice.overflow_target.is_none()),
        "auxiliary requests must never attach overflowTarget: {notices:?}"
    );

    // Even if a client DID opt in to overflow, route revalidation refuses
    // mutating a thread whose stored `thread.model` does not match the failing request.
    let primary_mismatch = RoutedClient::new(core.clone())
        .with_thread(byok_tid.clone())
        .with_thread_overflow()
        .with_presets(presets);
    let (tx2, mut rx2) = mpsc::channel(32);
    let (res2, ()) = tokio::join!(primary_mismatch.stream(&req, tx2), async {
        while rx2.recv().await.is_some() {}
    });
    assert!(res2.is_err());
    let byok_after = core.state.store.lock().thread(&byok_tid)?;
    assert_eq!(byok_after.model, "openai/gpt-5.5");
    assert!(!byok_after.privacy_locked);
    assert!(api_stand.backend.lock().inference_hits.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn wallet_answer_omitted_or_null_billing_rail_degrades_to_unknown() -> Result<()> {
    let api_stand = start_wallet_stand("hosted-api").await;
    let root = tempfile::tempdir()?;
    seed_wallet_session(
        root.path(),
        &api_stand.preset.sign_in,
        "rv_rail_test",
        &format!("{}/oauth/river-pilot", api_stand.origin),
    );
    let mut sign_ins = BTreeMap::new();
    sign_ins.insert(
        api_stand.preset.sign_in.clone(),
        api_stand.preset.oauth.clone().unwrap(),
    );
    let core = build_core(
        root.path(),
        Config {
            providers: api_stand.preset.providers.clone(),
            sign_ins,
            ..Config::default()
        },
    );
    let presets = vec![api_stand.preset.clone()];

    // Omitted `billing_rail` -> BillingRail::Unknown.
    let mut omitted = sample_wallet_json();
    omitted.as_object_mut().unwrap().remove("billing_rail");
    api_stand.backend.lock().wallet_answer = Some((200, omitted));
    let read1 = read_all_in(&core, &presets, false).await;
    assert_eq!(read1.wallets.len(), 1);
    assert_eq!(read1.wallets[0].billing_rail, BillingRail::Unknown);

    // Explicit `"billing_rail": null` -> BillingRail::Unknown.
    let mut nulled = sample_wallet_json();
    nulled["billing_rail"] = Value::Null;
    api_stand.backend.lock().wallet_answer = Some((200, nulled));
    let read2 = read_all_in(&core, &presets, false).await;
    assert_eq!(read2.wallets.len(), 1);
    assert_eq!(read2.wallets[0].billing_rail, BillingRail::Unknown);
    Ok(())
}

#[test]
fn store_save_thread_preserves_one_way_privacy_lock_against_stale_snapshot() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let tid = uuid::Uuid::new_v4().to_string();
    let workspace = crate::model::Workspace {
        cwd: root.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: "2026-12-03T18:30:00Z".into(),
        remote: None,
    };
    {
        let mut store = store;
        store.create(&tid, "Lock guard", workspace)?;
        store.patch(json!({"id": tid, "model": "hosted/kimi-3.1-pro"}))?;
        let mut stale = store.thread(&tid)?;
        assert!(!stale.privacy_locked);

        // Concurrent overflow locks the thread onto private wallet credits.
        store.patch(json!({
            "id": tid,
            "model": "hosted-api/kimi-3.1-pro",
            "privacyLocked": true,
        }))?;

        // Stale snapshot updates an unrelated field and saves with `privacy_locked = false`.
        stale.stopped_by_user = true;
        store.save_thread(&stale)?;

        let saved = store.thread(&tid)?;
        assert!(saved.stopped_by_user);
        assert!(
            saved.privacy_locked,
            "save_thread must preserve privacy_locked = true"
        );
        assert_eq!(
            saved.model, "hosted-api/kimi-3.1-pro",
            "save_thread must preserve the locked wallet model"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_overflow_preserves_namespace_in_bare_and_qualified_model_ids() -> Result<()> {
    let hosted_stand = stand().await;
    let api_stand = start_wallet_stand("hosted-api").await;
    let namespaced = "org/model-v3";
    api_stand.backend.lock().models_list = vec![json!({"id": namespaced})];
    api_stand.backend.lock().wallet_answer = Some((200, sample_wallet_json()));
    let root = tempfile::tempdir()?;
    let (core, presets, tid) =
        setup_hosted_and_api(root.path(), &hosted_stand, &api_stand, false).await;

    let hosted_id = hosted_stand.preset.providers[0].id.clone();
    let full_hosted = format!("{hosted_id}/{namespaced}");
    core.state
        .store
        .lock()
        .patch(json!({"id": tid, "model": full_hosted}))?;

    // Bare namespaced model ID (as sent by `ContinueWithWalletCta` / `OverflowNotice`)
    // must match `org/model-v3` intact instead of stripping `org/`.
    let ans = overflow_thread_to_wallet_in(&core, &presets, &tid, Some(namespaced), None).await?;
    assert_eq!(ans["model"], format!("hosted-api/{namespaced}"));
    let updated = core.state.store.lock().thread(&tid)?;
    assert_eq!(updated.model, format!("hosted-api/{namespaced}"));
    assert!(updated.privacy_locked);

    // Full `<provider>/<org>/<model>` ref is also stripped strictly at the configured
    // provider boundary while preserving `<org>/<model>`.
    let tid2 = uuid::Uuid::new_v4().to_string();
    let workspace = crate::model::Workspace {
        cwd: root.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: "2026-12-03T18:30:00Z".into(),
        remote: None,
    };
    {
        let mut store = core.state.store.lock();
        store.create(&tid2, "Namespaced qualified", workspace)?;
        store.patch(json!({"id": tid2, "model": full_hosted}))?;
    }
    let ans2 =
        overflow_thread_to_wallet_in(&core, &presets, &tid2, Some(&full_hosted), None).await?;
    assert_eq!(ans2["model"], format!("hosted-api/{namespaced}"));
    Ok(())
}
