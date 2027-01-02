//! Tests for account plan, subscription, credit balance, and self-serve
//! billing operations (`crate::provider_billing`).

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Notify};

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State as AppState},
    config::Config,
    provider::{Api, Billing, Connect, Preset, Provider},
    provider_billing::{
        change_subscription_in, checkout_subscription_in, checkout_topup_in, create_portal_in,
        read_all_in,
    },
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

struct MockBillingState {
    account_status: StatusCode,
    account_headers: HeaderMap,
    account_body: Value,
    plans_status: StatusCode,
    plans_body: Value,
    checkout_sub_status: StatusCode,
    checkout_sub_body: Value,
    checkout_topup_status: StatusCode,
    checkout_topup_body: Value,
    change_sub_status: StatusCode,
    change_sub_body: Value,
    portal_status: StatusCode,
    portal_body: Value,
    portal_gate: Option<(Arc<Notify>, Arc<Notify>)>,
    plans_gate: Option<(Arc<Notify>, Arc<Notify>)>,
    hits: Vec<(String, Option<Value>)>,
}

impl Default for MockBillingState {
    fn default() -> Self {
        Self {
            account_status: StatusCode::OK,
            account_headers: HeaderMap::new(),
            account_body: json!({
                "stripe_enabled": false,
                "payg_eligible": false,
                "min_topup_usd": 10,
                "subscription": null,
                "plan": {
                    "plan_id": "free",
                    "display_name": "Legacy Free",
                    "price_kind": "free",
                    "products": ["pilot", "studio"],
                    "included_credits_micro_usd": 0,
                    "allow_payg_overage": false,
                    "checkout_enabled": false
                },
                "effective_plans": {
                    "pilot": {
                        "plan_id": "pilot_free",
                        "display_name": "Starter Free",
                        "price_kind": "free",
                        "products": ["pilot"],
                        "included_credits_micro_usd": 0,
                        "allow_payg_overage": false,
                        "checkout_enabled": false
                    }
                },
                "wallet": {
                    "balance_micro_usd": 0,
                    "overage_paused": false
                }
            }),
            plans_status: StatusCode::OK,
            plans_body: json!({
                "plans": [
                    {
                        "plan_id": "pilot_pro",
                        "display_name": "Pro",
                        "price_kind": "recurring",
                        "unit_amount_cents": 2000,
                        "billing_interval": "month",
                        "products": ["pilot"],
                        "included_credits_micro_usd": 20000000,
                        "allow_payg_overage": true,
                        "checkout_enabled": true
                    },
                    {
                        "plan_id": "other_product_pro",
                        "display_name": "Other Product Pro",
                        "price_kind": "recurring",
                        "unit_amount_cents": 1500,
                        "billing_interval": "month",
                        "products": ["other"],
                        "included_credits_micro_usd": 0,
                        "allow_payg_overage": false,
                        "checkout_enabled": true
                    }
                ]
            }),
            checkout_sub_status: StatusCode::OK,
            checkout_sub_body: json!({
                "checkout_session_id": "cs_test_sub",
                "url": "https://checkout.example.com/sub/123"
            }),
            checkout_topup_status: StatusCode::OK,
            checkout_topup_body: json!({
                "checkout_session_id": "cs_test_topup",
                "url": "https://checkout.example.com/topup/456"
            }),
            change_sub_status: StatusCode::OK,
            change_sub_body: json!({
                "subscription": {
                    "id": "sub_1",
                    "plan_id": "pilot_max",
                    "rail": "card",
                    "status": "active",
                    "current_period_end_ms": 1_800_000_000_000_i64,
                    "cancel_at_period_end": false
                }
            }),
            portal_status: StatusCode::OK,
            portal_body: json!({
                "portal_session_id": "bps_test_1",
                "url": "https://billing.example.com/portal/789"
            }),
            portal_gate: None,
            plans_gate: None,
            hits: Vec::new(),
        }
    }
}

async fn spawn_mock_billing() -> (String, Arc<Mutex<MockBillingState>>) {
    let state = Arc::new(Mutex::new(MockBillingState::default()));
    let app = Router::new()
        .route(
            "/billing/v1/account",
            get(
                |State(st): State<Arc<Mutex<MockBillingState>>>, headers: HeaderMap| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default();
                    if auth != "Bearer test-token" {
                        return (StatusCode::UNAUTHORIZED, HeaderMap::new(), Json(json!({})));
                    }
                    let mut g = st.lock().unwrap();
                    g.hits.push(("GET /billing/v1/account".into(), None));
                    (g.account_status, g.account_headers.clone(), Json(g.account_body.clone()))
                },
            ),
        )
        .route(
            "/billing/v1/plans",
            get(|State(st): State<Arc<Mutex<MockBillingState>>>| async move {
                let gate = {
                    let mut g = st.lock().unwrap();
                    g.hits.push(("GET /billing/v1/plans".into(), None));
                    g.plans_gate.take()
                };
                if let Some((entered, release)) = gate {
                    entered.notify_one();
                    release.notified().await;
                }
                let g = st.lock().unwrap();
                (g.plans_status, Json(g.plans_body.clone()))
            }),
        )
        .route(
            "/billing/v1/checkout/subscription",
            post(
                |State(st): State<Arc<Mutex<MockBillingState>>>, Json(body): Json<Value>| async move {
                    let mut g = st.lock().unwrap();
                    g.hits
                        .push(("POST /billing/v1/checkout/subscription".into(), Some(body)));
                    (g.checkout_sub_status, Json(g.checkout_sub_body.clone()))
                },
            ),
        )
        .route(
            "/billing/v1/checkout/topup",
            post(
                |State(st): State<Arc<Mutex<MockBillingState>>>, Json(body): Json<Value>| async move {
                    let mut g = st.lock().unwrap();
                    g.hits
                        .push(("POST /billing/v1/checkout/topup".into(), Some(body)));
                    (g.checkout_topup_status, Json(g.checkout_topup_body.clone()))
                },
            ),
        )
        .route(
            "/billing/v1/subscription/change",
            post(
                |State(st): State<Arc<Mutex<MockBillingState>>>, Json(body): Json<Value>| async move {
                    let mut g = st.lock().unwrap();
                    g.hits
                        .push(("POST /billing/v1/subscription/change".into(), Some(body)));
                    (g.change_sub_status, Json(g.change_sub_body.clone()))
                },
            ),
        )
        .route(
            "/billing/v1/portal",
            post(
                |State(st): State<Arc<Mutex<MockBillingState>>>, Json(body): Json<Value>| async move {
                    let gate = {
                        let mut g = st.lock().unwrap();
                        g.hits.push(("POST /billing/v1/portal".into(), Some(body)));
                        g.portal_gate.take()
                    };
                    if let Some((entered, release)) = gate {
                        entered.notify_one();
                        release.notified().await;
                    }
                    let g = st.lock().unwrap();
                    (g.portal_status, Json(g.portal_body.clone()))
                },
            ),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state)
}

pub(crate) fn billing_preset(origin: &str) -> Preset {
    let mut provider = Provider::new(
        "hosted",
        Api::Responses,
        format!("{origin}/v1"),
        river_pilot_harness::Credential::Session("hosted".into()),
    );
    provider.name = "Hosted".into();
    provider.preset = "hosted".into();
    Preset {
        id: "hosted".into(),
        name: "Hosted".into(),
        description: "Hosted test preset".into(),
        connect: Connect::SignIn,
        key_url: String::new(),
        key_prefixes: Vec::new(),
        sign_in: "hosted".into(),
        oauth: Some(crate::oauth::SignInConfig {
            name: "Hosted".into(),
            issuer: format!("{origin}/oauth"),
            client_id: "hosted-client".into(),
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
        order: 10,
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
        wallet: None,
        billing: Some(Billing {
            account_url: format!("{origin}/billing/v1/account"),
            plans_url: format!("{origin}/billing/v1/plans"),
            checkout_subscription_url: format!("{origin}/billing/v1/checkout/subscription"),
            change_subscription_url: format!("{origin}/billing/v1/subscription/change"),
            checkout_topup_url: format!("{origin}/billing/v1/checkout/topup"),
            portal_url: format!("{origin}/billing/v1/portal"),
            spend_limit_url: format!("{origin}/billing/v1/spend-limit"),
            auto_reload_url: format!("{origin}/billing/v1/auto-reload"),
            auto_reload_setup_url: format!("{origin}/billing/v1/auto-reload/setup"),
            refund_requests_url: format!("{origin}/billing/v1/credits/refund-requests"),
            support_url: "https://example.com/support".into(),
            product: "pilot".into(),
            min_client_version_header: String::new(),
        }),
        team: None,
        public_shares: None,
        chat_cache_key: false,
        open_router: false,
        repeatable_header: None,
        model_efforts: BTreeMap::new(),
        progress_keepalive_owners: Vec::new(),
        preserve_tool_choice_on_compaction_owners: Vec::new(),
        inline_developer_as_user_owners: Vec::new(),
        search_tool_owners: Vec::new(),
        native_pdf_providers: Vec::new(),
        gateway: false,
        model_offer_field: None,
        providers: vec![provider],
    }
}

pub(crate) fn core_for_billing(root: &Path, preset: &Preset, signed_in: bool) -> Core {
    let oauth_cfg = preset.oauth.clone().unwrap();
    if signed_in {
        let dir = root.join("sign-ins");
        fs_err::create_dir_all(&dir).unwrap();
        let payload = json!({
            "issuer": oauth_cfg.issuer,
            "client_id": oauth_cfg.client_id,
            "access_token": "test-token",
            "refresh_token": "test-refresh",
            "expires_at": 4_000_000_000u64,
            "epoch": 1,
        });
        crate::private_file::write(
            &dir.join(format!("{}.json", preset.sign_in)),
            payload.to_string().as_bytes(),
            "test session",
        )
        .unwrap();
    }
    let mut config = Config {
        providers: preset.providers.clone(),
        ..Config::default()
    };
    config.sign_ins.insert(preset.sign_in.clone(), oauth_cfg);
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "test".into(),
    };
    let state = Arc::new(AppState::new(install, Store::open(root).unwrap(), config, None).unwrap());
    Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform))
}

#[test]
fn preset_validation_enforces_https_oauth_and_product_format_for_billing() {
    let valid_base = r#"
id = "good"
name = "Good"
description = "Valid billing preset"
connect = "sign-in"
signIn = "good"

[oauth]
name = "Good"
issuer = "https://example.com"
clientId = "c"

[billing]
accountUrl = "https://example.com/billing/v1/account"
plansUrl = "https://example.com/billing/v1/plans"
product = "pilot"

[[providers]]
id = "good"
name = "Good"
api = "responses"
baseUrl = "https://example.com/v1"
auth = "bearer"
credential = "session:good"
"#;
    assert!(
        crate::provider::parse("good", valid_base).is_ok(),
        "baseline preset with [billing] must parse cleanly"
    );

    let bad_http = valid_base.replace(
        "https://example.com/billing/v1/account",
        "http://example.com/billing/v1/account",
    );
    let err_http = crate::provider::parse("good", &bad_http)
        .unwrap_err()
        .to_string();
    assert!(
        err_http.contains("billing.accountUrl must be https"),
        "{err_http}"
    );

    let bad_plans_http = valid_base.replace(
        "https://example.com/billing/v1/plans",
        "http://example.com/billing/v1/plans",
    );
    let err_plans = crate::provider::parse("good", &bad_plans_http)
        .unwrap_err()
        .to_string();
    assert!(
        err_plans.contains("billing.plansUrl must be https"),
        "{err_plans}"
    );

    let bad_product = valid_base.replace("product = \"pilot\"", "product = \"Bad Space\"");
    let err_prod = crate::provider::parse("good", &bad_product)
        .unwrap_err()
        .to_string();
    assert!(err_prod.contains("billing.product"), "{err_prod}");

    let non_oauth = r#"
id = "key"
name = "Key"
description = "API key preset"
connect = "key"

[billing]
accountUrl = "https://example.com/billing/v1/account"

[[providers]]
id = "key"
name = "Key"
api = "responses"
baseUrl = "https://example.com/v1"
auth = "bearer"
credential = "env:KEY"
"#;
    let err_key = crate::provider::parse("key", non_oauth)
        .unwrap_err()
        .to_string();
    assert!(
        err_key.contains("only a preset that signs in through [oauth] exposes billing"),
        "{err_key}"
    );
}

#[tokio::test]
async fn payment_status_survives_free_or_missing_effective_plan_and_optional_deadline() {
    let root = tempfile::tempdir().unwrap();
    let (origin, state) = spawn_mock_billing().await;
    let presets = [billing_preset(&origin)];
    let core = core_for_billing(root.path(), &presets[0], true);
    let deadline = 1_900_000_000_000_i64;
    for (field, value, status, expected) in [
        (
            "grace_until_ms",
            json!(deadline),
            "past_due",
            Some(deadline),
        ),
        ("graceUntilMs", json!(deadline), "paused", Some(deadline)),
        ("grace_until_ms", json!("bad"), "past_due", None),
    ] {
        {
            let mut server = state.lock().unwrap();
            server.account_body["subscription"] = json!({
                "id": "sub123", "plan_id": "paid", "rail": "stripe", "status": status,
                field: value,
            });
        }
        let answer = read_all_in(&core, &presets).await;
        let sub = &json!(answer.billing[0])["subscription"];
        assert_eq!(sub["status"], status);
        assert_eq!(sub["graceUntilMs"], json!(expected));
        state.lock().unwrap().account_body["effective_plans"]["pilot"] = Value::Null;
    }
}

#[tokio::test]
async fn minimum_version_is_optional_advice_even_when_the_window_is_unavailable() {
    #[derive(Default)]
    struct Detached(Mutex<Vec<Value>>);
    impl Events for Detached {
        fn emit(&self, event: &str, payload: Value) -> Result<()> {
            if event == crate::provider_billing::VERSION_EVENT {
                self.0.lock().unwrap().push(payload);
                anyhow::bail!("detached");
            }
            Ok(())
        }
    }
    let root = tempfile::tempdir().unwrap();
    let (origin, state) = spawn_mock_billing().await;
    let mut presets = [billing_preset(&origin)];
    let mut core = core_for_billing(root.path(), &presets[0], true);
    let events = Arc::new(Detached::default());
    core.events = events.clone();
    let header = "x-example-min-client-version";
    state
        .lock()
        .unwrap()
        .account_headers
        .insert(header, "2.3.4".parse().unwrap());
    let previous = read_all_in(&core, &presets).await;
    assert_eq!(previous.billing.len(), 1);
    assert!(events.0.lock().unwrap().is_empty());
    presets[0]
        .billing
        .as_mut()
        .unwrap()
        .min_client_version_header = "X-Example-Min-Client-Version".into();
    let normal = read_all_in(&core, &presets).await;
    assert_eq!(normal.billing.len(), 1);
    assert_eq!(*events.0.lock().unwrap(), [json!("2.3.4")]);
    for malformed in ["not a version", "2.0.0, 3.0.0", ""] {
        state
            .lock()
            .unwrap()
            .account_headers
            .insert(header, malformed.parse().unwrap());
        assert_eq!(read_all_in(&core, &presets).await, normal);
    }
    assert_eq!(events.0.lock().unwrap().len(), 1);
    state
        .lock()
        .unwrap()
        .account_headers
        .insert(header, "2.4.0".parse().unwrap());
    state.lock().unwrap().account_status = StatusCode::SERVICE_UNAVAILABLE;
    assert!(
        read_all_in(&core, &presets)
            .await
            .transient
            .contains_key("hosted")
    );
    assert_eq!(*events.0.lock().unwrap(), [json!("2.3.4"), json!("2.4.0")]);
}

#[tokio::test]
async fn reads_free_plan_handles_dual_flags_explicit_null_effective_plan_and_backoff() {
    let root = tempfile::tempdir().unwrap();
    let (origin, state) = spawn_mock_billing().await;
    let preset = billing_preset(&origin);
    let presets = [preset.clone()];
    let core = core_for_billing(root.path(), &preset, true);

    // 1. Free plan with `stripe_enabled: false`: picks `effective_plans["pilot"]`,
    //    sets `checkout_enabled: false`, and skips `/billing/v1/plans`.
    let free_read = read_all_in(&core, &presets).await;
    assert_eq!(free_read.accounts, vec!["hosted"]);
    assert!(free_read.transient.is_empty());
    assert_eq!(free_read.billing.len(), 1);
    let snap = &free_read.billing[0];
    assert!(!snap.checkout_enabled);
    assert!(!snap.payg_eligible);
    assert_eq!(snap.plan.as_ref().unwrap().plan_id, "pilot_free");
    assert_eq!(snap.plan.as_ref().unwrap().display_name, "Starter Free");
    assert!(snap.available_plans.is_empty());
    assert_eq!(state.lock().unwrap().hits.len(), 1);

    // 2. When BOTH `stripe_enabled` and `checkout_enabled` appear together, serde
    //    succeeds without duplicate-field failure, and `checkout_enabled: true`
    //    triggers `/billing/v1/plans` filtered to `product = "pilot"`.
    {
        let mut g = state.lock().unwrap();
        g.hits.clear();
        g.account_body["stripe_enabled"] = json!(true);
        g.account_body["checkout_enabled"] = json!(true);
        g.account_body["payg_eligible"] = json!(true);
        g.account_body["wallet"]["balance_micro_usd"] = json!(12_500_000);
    }
    let paid_read = read_all_in(&core, &presets).await;
    assert_eq!(paid_read.billing.len(), 1);
    let snap = &paid_read.billing[0];
    assert!(snap.checkout_enabled);
    assert!(snap.payg_eligible);
    assert_eq!(snap.credits.balance_micro_usd, 12_500_000);
    assert_eq!(snap.available_plans.len(), 1);
    assert_eq!(snap.available_plans[0].plan_id, "pilot_pro");

    // 3. Explicit `effective_plans["pilot"]: null` MUST NOT fall back to top-level `plan`
    //    (which could belong to a different product), whereas omitting `effective_plans`
    //    (older server) falls back to top-level `plan`.
    state.lock().unwrap().account_body["effective_plans"]["pilot"] = Value::Null;
    let null_for_product = read_all_in(&core, &presets).await;
    assert_eq!(null_for_product.billing.len(), 1);
    assert!(null_for_product.billing[0].plan.is_none());

    state
        .lock()
        .unwrap()
        .account_body
        .as_object_mut()
        .unwrap()
        .remove("effective_plans");
    let legacy_fallback = read_all_in(&core, &presets).await;
    assert_eq!(
        legacy_fallback.billing[0].plan.as_ref().unwrap().plan_id,
        "free"
    );

    // 4. 404 is authoritatively empty; 503 and shared rate-limit backoff are transient.
    state.lock().unwrap().account_status = StatusCode::NOT_FOUND;
    let absent = read_all_in(&core, &presets).await;
    assert!(absent.billing.is_empty());
    assert!(absent.transient.is_empty());

    state.lock().unwrap().account_status = StatusCode::SERVICE_UNAVAILABLE;
    let failing = read_all_in(&core, &presets).await;
    assert!(failing.billing.is_empty());
    assert!(failing.transient.contains_key("hosted"));

    state.lock().unwrap().account_status = StatusCode::OK;
    let hits_before = state.lock().unwrap().hits.len();
    let scope_key = crate::providers::session_scope_key("hosted");
    let (_, shared) = core.state.catalog.account_epoch_and_backoff(&scope_key);
    let _ = shared.record_rate_limit(
        "m",
        0,
        Some(Duration::from_secs(5)),
        Duration::from_millis(50),
        river_pilot_harness::BusyScope::Account,
        "busy".into(),
    );
    let backed_off = read_all_in(&core, &presets).await;
    assert!(backed_off.billing.is_empty());
    assert!(backed_off.transient.contains_key("hosted"));
    assert_eq!(state.lock().unwrap().hits.len(), hits_before);

    // Its owner asking reads it all the same: automatic reload has to stay in reach.
    let asked = crate::provider_billing::read_accounts(&core, &presets, false).await;
    assert!(asked.transient.is_empty());
    assert_eq!(
        asked.billing[0].support_url.as_deref(),
        Some("https://example.com/support")
    );
}

/// What the service says a plan means for recording reaches the window as it is, of each plan to
/// choose and of the one the account is on, and nothing does where the service says nothing.
#[tokio::test]
async fn trace_notices_reach_the_window_in_the_service_s_words() -> Result<()> {
    const NOTHING: &str = "Example doesn’t record your conversations on this plan.";
    const UNLESS: &str =
        "Example doesn’t record your conversations on this plan unless you turn sharing back on.";
    const RECORDS: &str = "This plan records your conversations.";
    let root = tempfile::tempdir()?;
    let (origin, state) = spawn_mock_billing().await;
    let preset = billing_preset(&origin);
    let presets = [preset.clone()];
    let core = core_for_billing(root.path(), &preset, true);
    state.lock().unwrap().account_body["stripe_enabled"] = json!(true);
    let window = async || -> Result<Value> {
        Ok(serde_json::to_value(
            &read_all_in(&core, &presets).await.billing[0],
        )?)
    };

    // A service from before it said so.
    let older = window().await?;
    for part in [&older, &older["plan"], &older["availablePlans"][0]] {
        assert!(part.is_object());
        assert!(part.get("traceNotice").is_none(), "{part}");
    }

    // Of each plan to choose.
    let plan = |id: &str, notice: Value| {
        json!({
            "plan_id": id,
            "display_name": id,
            "price_kind": "recurring",
            "products": ["pilot"],
            "checkout_enabled": true,
            "trace_notice": notice,
        })
    };
    state.lock().unwrap().plans_body = json!({"plans": [
        plan("nothing", json!(format!("  {NOTHING} "))),
        plan("unless", json!(UNLESS)),
        plan("records", json!(RECORDS)),
        plan("blank", json!("  ")),
        plan("null", Value::Null),
        // One that is no sentence costs only itself, not the plans.
        plan("malformed", json!({"text": NOTHING})),
    ]});
    let read = window().await?;
    let notices: Vec<_> = read["availablePlans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|plan| plan.get("traceNotice").and_then(Value::as_str))
        .collect();
    assert_eq!(
        notices,
        [Some(NOTHING), Some(UNLESS), Some(RECORDS), None, None, None]
    );
    assert!(read.get("traceNotice").is_none());

    // Of the plan the account is on, which the service says of that plan: the preset's product's,
    // not another's.
    {
        let mut service = state.lock().unwrap();
        service.account_body["plan"]["trace_notice"] = json!(RECORDS);
        service.account_body["effective_plans"]["pilot"]["trace_notice"] = json!(UNLESS);
    }
    let read = window().await?;
    assert_eq!(read["traceNotice"], UNLESS);
    assert_eq!(read["plan"]["traceNotice"], UNLESS);

    // One said of the account goes first, unless it says nothing.
    for (said, shown) in [
        (json!(NOTHING), NOTHING),
        (json!(" "), UNLESS),
        (json!(7), UNLESS),
    ] {
        state.lock().unwrap().account_body["trace_notice"] = said;
        assert_eq!(window().await?["traceNotice"], shown);
    }
    Ok(())
}

#[tokio::test]
async fn checkout_change_topup_and_portal_actions_validate_inputs_redirects_and_midflight_signout()
{
    let root = tempfile::tempdir().unwrap();
    let (origin, state) = spawn_mock_billing().await;
    let preset = billing_preset(&origin);
    let presets = [preset.clone()];
    let core = core_for_billing(root.path(), &preset, true);

    let sign_in = read_all_in(&core, &presets).await.billing[0].sign_in;
    assert_eq!(sign_in, 1);

    let sub = checkout_subscription_in(&core, &presets, "hosted", sign_in, "pilot_pro")
        .await
        .unwrap();
    assert_eq!(sub.url, "https://checkout.example.com/sub/123");

    let topup = checkout_topup_in(&core, &presets, "hosted", sign_in, 2500)
        .await
        .unwrap();
    assert_eq!(topup.url, "https://checkout.example.com/topup/456");
    assert_eq!(
        state.lock().unwrap().hits.last().unwrap().1,
        Some(json!({ "amount_cents": 2500 }))
    );

    let portal = create_portal_in(&core, &presets, "hosted", sign_in)
        .await
        .unwrap();
    assert_eq!(portal.url, "https://billing.example.com/portal/789");

    // Reject invalid plan IDs, below-minimum (<100 cents) top-ups, and unsafe redirect URLs.
    assert!(
        checkout_subscription_in(&core, &presets, "hosted", sign_in, "bad plan!")
            .await
            .is_err()
    );
    assert!(
        checkout_topup_in(&core, &presets, "hosted", sign_in, 99)
            .await
            .is_err()
    );

    for bad_url in [
        "http://checkout.example.com/insecure",
        "javascript:alert(1)",
        "https://user:pass@checkout.example.com/cred",
    ] {
        state.lock().unwrap().portal_body = json!({ "url": bad_url });
        assert!(
            create_portal_in(&core, &presets, "hosted", sign_in)
                .await
                .is_err(),
            "must reject unsafe redirect URL {bad_url}"
        );
    }

    // Mid-flight sign-out during a pending portal request MUST refuse returning
    // the previous account's authenticated portal URL.
    state.lock().unwrap().portal_body =
        json!({ "url": "https://billing.example.com/portal/secret" });
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    state.lock().unwrap().portal_gate = Some((entered.clone(), release.clone()));
    let core_clone = core.clone();
    let presets_vec = presets.to_vec();
    let task = tokio::spawn(async move {
        create_portal_in(&core_clone, &presets_vec, "hosted", sign_in).await
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("portal request reached mock server");
    core.state
        .sign_ins
        .get("hosted")
        .unwrap()
        .sign_out()
        .await
        .unwrap();
    release.notify_one();
    let err = task.await.unwrap().unwrap_err().to_string();
    assert!(
        err.contains("Sign-in changed"),
        "expected mid-flight sign-out rejection, got: {err}"
    );
}

#[tokio::test]
async fn account_switch_between_snapshot_read_and_mutation_rejects_without_http_call() {
    let root = tempfile::tempdir().unwrap();
    let (origin, state) = spawn_mock_billing().await;
    let preset = billing_preset(&origin);
    let presets = [preset.clone()];
    let core = core_for_billing(root.path(), &preset, true);

    // Alice reads her snapshot at epoch 1.
    let alice_snap = read_all_in(&core, &presets).await;
    let alice_epoch = alice_snap.billing[0].sign_in;
    assert_eq!(alice_epoch, 1);

    // Replace the session in the `"hosted"` slot on the same `Core` (retire + re-sign-in
    // bumps epoch while leaving the slot `ready: true` with valid credentials).
    let oauth = preset.oauth.clone().unwrap();
    core.state.sign_ins.configure(&BTreeMap::new());
    core.state
        .sign_ins
        .configure(&BTreeMap::from([("hosted".to_owned(), oauth)]));
    let bob_session = core.state.sign_ins.get("hosted").unwrap();
    assert!(crate::providers::Account::ready(&bob_session));
    let bob_epoch = bob_session.epoch();
    assert!(bob_epoch > alice_epoch, "{bob_epoch} <= {alice_epoch}");

    // Every mutation carrying Alice's stale `alice_epoch` MUST fail before any HTTP call.
    let hits_before = state.lock().unwrap().hits.len();
    for res in [
        checkout_subscription_in(&core, &presets, "hosted", alice_epoch, "pilot_pro")
            .await
            .map(|_| ()),
        checkout_topup_in(&core, &presets, "hosted", alice_epoch, 2500)
            .await
            .map(|_| ()),
        create_portal_in(&core, &presets, "hosted", alice_epoch)
            .await
            .map(|_| ()),
    ] {
        let err = res.unwrap_err().to_string();
        assert!(err.contains("Sign-in changed"), "{err}");
    }
    assert_eq!(
        state.lock().unwrap().hits.len(),
        hits_before,
        "stale signIn mutations must never send an HTTP request"
    );
}

#[tokio::test]
async fn midflight_signout_during_failing_catalog_read_returns_stale_empty() {
    let root = tempfile::tempdir().unwrap();
    let (origin, state) = spawn_mock_billing().await;
    let preset = billing_preset(&origin);
    let presets = [preset.clone()];
    let core = core_for_billing(root.path(), &preset, true);

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    {
        let mut g = state.lock().unwrap();
        g.account_body["stripe_enabled"] = json!(true);
        g.plans_status = StatusCode::INTERNAL_SERVER_ERROR;
        g.plans_gate = Some((entered.clone(), release.clone()));
    }
    let core_clone = core.clone();
    let presets_vec = presets.to_vec();
    let task = tokio::spawn(async move { read_all_in(&core_clone, &presets_vec).await });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("catalog request reached mock server");
    core.state
        .sign_ins
        .get("hosted")
        .unwrap()
        .sign_out()
        .await
        .unwrap();
    release.notify_one();
    let res = task.await.unwrap();
    assert!(
        res.billing.is_empty(),
        "stale read must drop previous account snapshot"
    );
    assert!(
        res.transient.is_empty(),
        "signed-out read must not mark transient"
    );
}

#[tokio::test]
async fn preset_with_both_wallet_and_billing_topups_loads_and_exposes_only_wallet_topup() {
    let both_toml = r#"
id = "dual"
name = "Dual"
description = "Preset configuring both wallet and billing top-up"
connect = "sign-in"
signIn = "dual"

[oauth]
name = "Dual"
issuer = "https://example.com"
clientId = "c"

[wallet]
url = "https://example.com/wallet"
checkoutUrl = "https://example.com/wallet/topup"

[billing]
accountUrl = "https://example.com/billing/v1/account"
checkoutTopupUrl = "https://example.com/billing/v1/checkout/topup"

[[providers]]
id = "dual"
name = "Dual"
api = "responses"
baseUrl = "https://example.com/v1"
auth = "bearer"
credential = "session:dual"
"#;
    assert!(
        crate::provider::parse("dual", both_toml).is_ok(),
        "preset defining both wallet and billing top-ups must still load"
    );

    let root = tempfile::tempdir().unwrap();
    let (origin, state) = spawn_mock_billing().await;
    let mut preset = billing_preset(&origin);
    preset.wallet = Some(crate::provider::Wallet {
        url: format!("{origin}/wallet"),
        checkout_url: format!("{origin}/wallet/topup"),
        saved_card_url: String::new(),
    });
    let presets = [preset.clone()];
    let core = core_for_billing(root.path(), &preset, true);

    let read = read_all_in(&core, &presets).await;
    assert_eq!(read.billing.len(), 1);
    assert!(
        !read.billing[0].can_checkout_topup,
        "wallet top-up takes precedence when both [wallet] and [billing] configure top-ups"
    );

    let hits_before = state.lock().unwrap().hits.len();
    let err = checkout_topup_in(&core, &presets, "hosted", read.billing[0].sign_in, 2500)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("handled by its wallet"), "{err}");
    assert_eq!(state.lock().unwrap().hits.len(), hits_before);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_this_computers_user_may_call_provider_billing_methods() -> Result<()> {
    use crate::session::{Request, handle_in};

    let (_root, core) = crate::session_tests::core()?;
    let calls = [
        ("provider_billing", json!({})),
        ("refresh_provider_billing", json!({})),
        (
            "provider_billing_checkout_subscription",
            json!({ "account": "hosted", "signIn": 1, "planId": "pilot_pro" }),
        ),
        (
            "provider_billing_change_subscription",
            json!({
                "account": "hosted",
                "signIn": 1,
                "planId": "pilot_pro",
                "expectedUnitAmountCents": 2000,
                "expectedBillingInterval": "month",
                "expectedQuantity": 1
            }),
        ),
        (
            "provider_billing_checkout_topup",
            json!({ "account": "hosted", "signIn": 1, "amountCents": 2500 }),
        ),
        (
            "provider_billing_portal",
            json!({ "account": "hosted", "signIn": 1 }),
        ),
    ];
    for actor in [
        Actor::RemoteControl,
        Actor::Peer("hub".into()),
        Actor::Agent("thread".into()),
    ] {
        for (method, params) in &calls {
            let ask = Request::Backend {
                method: (*method).into(),
                params: params.clone(),
            };
            let err = handle_in(&core, actor.clone(), ask, None)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("Only this computer's user"),
                "{actor:?} must be refused {method} by user-only guard, got: {err}"
            );
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn change_subscription_posts_plan_id_populates_products_and_enforces_signin_binding()
-> Result<()> {
    let (origin, state) = spawn_mock_billing().await;
    {
        let mut g = state.lock().unwrap();
        g.account_body = json!({
            "checkout_enabled": true,
            "subscription_change_price_binding": true,
            "payg_eligible": true,
            "min_topup_usd": 10,
            "subscription": {
                "id": "sub_local_1",
                "plan_id": "pilot_pro_private",
                "rail": "stripe",
                "status": "active",
                "current_period_end_ms": 1_800_000_000_000i64,
                "cancel_at_period_end": false
            },
            "effective_plans": {
                "pilot": {
                    "plan_id": "pilot_pro_private",
                    "display_name": "Pilot Pro",
                    "price_kind": "recurring",
                    "unit_amount_cents": 2000,
                    "billing_interval": "month",
                    "products": ["pilot"],
                    "included_credits_micro_usd": 0,
                    "allow_payg_overage": true,
                    "checkout_enabled": true
                }
            },
            "wallet": { "balance_micro_usd": 0, "overage_paused": false }
        });
        g.change_sub_body = json!({
            "subscription": {
                "id": "sub_local_1",
                "plan_id": "pilot_pro_discounted",
                "status": "active",
                "current_period_end_ms": 1_800_000_000_000i64,
                "cancel_at_period_end": false
            }
        });
    }
    let preset = billing_preset(&origin);
    let root = tempfile::tempdir()?;
    let core = core_for_billing(root.path(), &preset, true);
    let presets = vec![preset];

    let read = read_all_in(&core, &presets).await;
    assert_eq!(read.billing.len(), 1);
    let snap = &read.billing[0];
    assert!(snap.can_change_subscription);
    assert_eq!(
        snap.subscription.as_ref().unwrap().products,
        vec!["pilot".to_owned()]
    );

    let switched = change_subscription_in(
        &core,
        &presets,
        "hosted",
        snap.sign_in,
        "pilot_pro_discounted",
        1000,
        "month",
        1,
    )
    .await?;
    assert_eq!(switched.plan_id, "pilot_pro_discounted");
    assert_eq!(switched.rail, "stripe");
    assert_eq!(switched.status, "active");

    let hits = state.lock().unwrap().hits.clone();
    assert!(hits.iter().any(|(req, body)| {
        req == "POST /billing/v1/subscription/change"
            && body.as_ref()
                == Some(&json!({
                    "plan_id": "pilot_pro_discounted",
                    "expected_unit_amount_cents": 1000,
                    "expected_billing_interval": "month",
                    "expected_quantity": 1
                }))
    }));

    // Stale signIn, invalid plan IDs, and malformed bindings are rejected before contacting the service.
    let stale_err = change_subscription_in(
        &core,
        &presets,
        "hosted",
        snap.sign_in + 1,
        "pilot_pro_discounted",
        1000,
        "month",
        1,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(stale_err.contains("Sign-in changed"), "{stale_err}");

    let bad_id_err = change_subscription_in(
        &core,
        &presets,
        "hosted",
        snap.sign_in,
        "../bad plan",
        1000,
        "month",
        1,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        bad_id_err.contains("Invalid plan identifier"),
        "{bad_id_err}"
    );
    assert!(
        change_subscription_in(
            &core,
            &presets,
            "hosted",
            snap.sign_in,
            "pilot_pro_discounted",
            0,
            "month",
            1,
        )
        .await
        .is_err()
    );
    assert!(
        change_subscription_in(
            &core,
            &presets,
            "hosted",
            snap.sign_in,
            "pilot_pro_discounted",
            1000,
            "  ",
            1,
        )
        .await
        .is_err()
    );
    assert!(
        change_subscription_in(
            &core,
            &presets,
            "hosted",
            snap.sign_in,
            "pilot_pro_discounted",
            1000,
            "month",
            0,
        )
        .await
        .is_err()
    );

    // Mapped server error codes return clean user copy (coverage, repricing, multi-seat).
    for (code, expected_substr) in [
        (
            "invalid_plan_change",
            "does not cover all products on your current subscription",
        ),
        (
            "plan_price_changed",
            "price changed. Review the updated price",
        ),
        (
            "subscription_quantity_mismatch",
            "Multi-seat subscriptions cannot be switched here",
        ),
    ] {
        {
            let mut g = state.lock().unwrap();
            g.change_sub_status = StatusCode::CONFLICT;
            g.change_sub_body = json!({
                "error": { "code": code, "message": "raw lowercase backend text" }
            });
        }
        let srv_err = change_subscription_in(
            &core,
            &presets,
            "hosted",
            snap.sign_in,
            "pilot_pro_private",
            2000,
            "month",
            1,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(srv_err.contains(expected_substr), "{code}: {srv_err}");
    }

    // Missing endpoint (older server returning 404) produces a plain message.
    {
        let mut g = state.lock().unwrap();
        g.change_sub_status = StatusCode::NOT_FOUND;
        g.change_sub_body = json!({});
    }
    let missing_err = change_subscription_in(
        &core,
        &presets,
        "hosted",
        snap.sign_in,
        "pilot_pro_discounted",
        1000,
        "month",
        1,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        missing_err.contains("not available on this billing server yet"),
        "{missing_err}"
    );
    for (error, shown) in [
        (
            json!({ "code": "gone" }),
            "not available on this billing server yet",
        ),
        (
            json!({ "message": "Moved to the billing page." }),
            "Moved to the billing page.",
        ),
    ] {
        state.lock().unwrap().change_sub_body = json!({ "error": error });
        let refused = change_subscription_in(
            &core,
            &presets,
            "hosted",
            snap.sign_in,
            "pilot_pro_discounted",
            1000,
            "month",
            1,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(refused.contains(shown), "{refused}");
    }

    // Older server omitting `subscription_change_price_binding` hides Switch plan fail-closed.
    {
        let mut g = state.lock().unwrap();
        g.account_body
            .as_object_mut()
            .unwrap()
            .remove("subscription_change_price_binding");
    }
    let read_legacy = read_all_in(&core, &presets).await;
    assert!(!read_legacy.billing[0].can_change_subscription);

    // Older server returning 404 on /billing/v1/plans leaves available_plans empty quietly.
    {
        let mut g = state.lock().unwrap();
        g.plans_status = StatusCode::NOT_FOUND;
    }
    let read_old = read_all_in(&core, &presets).await;
    assert_eq!(read_old.billing.len(), 1);
    assert!(read_old.billing[0].available_plans.is_empty());

    // Preset omitting change_subscription_url sets can_change_subscription = false even when server supports binding.
    {
        let mut g = state.lock().unwrap();
        g.account_body["subscription_change_price_binding"] = json!(true);
    }
    let mut no_change = billing_preset(&origin);
    no_change
        .billing
        .as_mut()
        .unwrap()
        .change_subscription_url
        .clear();
    let read_no_change = read_all_in(&core, &[no_change]).await;
    assert!(!read_no_change.billing[0].can_change_subscription);
    Ok(())
}
