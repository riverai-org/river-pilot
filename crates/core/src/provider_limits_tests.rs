//! A provider's usage limits (`crate::provider_limits`) against the first-run
//! preset's local stand-in service (`first_run_tests`): percentage-only
//! rolling windows read with the account's OAuth session, strict sanitization
//! against malformed or dollar-containing payloads, empty/404 clearing,
//! transient error tracking, and local-user-only access.

use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::Result;
use river_pilot_harness::SessionAuth as _;
use serde_json::{Value, json};

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    first_run_tests::{Stand, sign_in_with, signed_in_as, stand},
    provider_limits::{ProviderLimitSnapshot, ProviderLimits, UsageLimitWindow, read_all_in},
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

pub(crate) async fn core_with_preset(stand: &Stand, root: &Path, sign_in: bool) -> Core {
    if sign_in {
        signed_in_as(stand, root, &stand.preset.sign_in).await;
    }
    let config = Config {
        providers: stand.preset.providers.clone(),
        sign_ins: BTreeMap::from([(
            stand.preset.sign_in.clone(),
            stand.preset.oauth.clone().unwrap(),
        )]),
        ..Config::default()
    };
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "test".into(),
    };
    let state = Arc::new(State::new(install, Store::open(root).unwrap(), config, None).unwrap());
    Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform))
}

#[tokio::test]
async fn signed_out_account_lists_configured_account_without_network_calls() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = core_with_preset(&stand, root.path(), false).await;

    let read = read_all_in(&core, &presets).await;
    assert_eq!(
        read,
        ProviderLimits {
            accounts: vec![stand.preset.sign_in.clone()],
            limits: Vec::new(),
            transient: BTreeMap::new(),
        }
    );
    assert!(stand.service.lock().hits.is_empty());
}

#[tokio::test]
async fn phone_limits_read_only_the_hosted_session_and_project_validated_windows() -> Result<()> {
    use crate::provider_limits::phone::read;

    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let presets = std::slice::from_ref(&stand.preset);
    let hits = stand.service.lock().hits.len();
    let unavailable = json!({"providers": []});
    let mut other = stand.preset.clone();
    other.first_run = false;
    assert_eq!(read(&core, &[other]).await, unavailable);
    let mut private = stand.preset.clone();
    private.limits.as_mut().unwrap().phone = false;
    assert_eq!(read(&core, &[private]).await, unavailable);
    let mut mismatched = stand.preset.clone();
    mismatched.sign_in = "other".into();
    assert_eq!(read(&core, &[mismatched]).await, unavailable);
    assert_eq!(stand.service.lock().hits.len(), hits);

    let window = json!({"id":"day", "label":"private@example.test", "window_seconds":18000, "used_percent":28, "remaining_percent":72,
        "resets_at":"2026-12-04T03:00:00+02:00", "balance":"$11"});
    let mut answer = json!({"windows":[window], "primary_pool_key":"pro", "pools":[
        {"pool_key":"pro", "label":"Pro", "models":["private-model"], "windows":[window]},
        {"pool_key":"other", "label":"Other", "windows":[
            {"id":"seven_day", "label":"Weekly", "used_percent":100, "remaining_percent":0}]}]});
    stand.service.lock().limits = Some(answer.clone());
    let projected = read(&core, presets).await;
    assert_eq!(
        projected,
        json!({"providers":[{"provider":stand.preset.name, "windows":[
        {"label":"5h", "pool":"Pool 1", "remainingPercent":72, "resetsAt":"2026-12-04T01:00:00Z"},
        {"label":"7d", "pool":"Pool 2", "remainingPercent":0}]}]})
    );
    answer["pools"][0]["label"] = json!("$11");
    stand.service.lock().limits = Some(answer);
    assert_eq!(
        read(&core, presets).await,
        json!({"providers":[{"provider":stand.preset.name, "windows":[
        {"label":"5h", "remainingPercent":72, "resetsAt":"2026-12-04T01:00:00Z"},
        {"label":"7d", "pool":"Pool 1", "remainingPercent":0}]}]})
    );
    stand.service.lock().limits = Some(json!({"windows":[]}));
    assert_eq!(
        read(&core, presets).await,
        json!({"providers":[{"provider":stand.preset.name, "windows":[]}]})
    );
    stand.service.lock().limits = Some(json!({"windows":[{}]}));
    assert_eq!(
        read(&core, presets).await,
        json!({"providers":[{"provider":stand.preset.name, "windows":null}]})
    );

    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let subscription =
        core.state
            .phone_feed
            .subscribe(&core.state.store.lock(), tx, "local".into())?;
    subscription.watch(true);
    core.state
        .sign_ins
        .get(&stand.preset.sign_in)?
        .sign_out()
        .await?;
    let frame: Value = serde_json::from_str(&rx.try_recv()?)?;
    assert_eq!(
        frame,
        json!({"type":"event", "host":"local", "event":"river-pilot-limits-changed", "payload":{}})
    );
    assert_eq!(
        crate::remote_control::answer(&core, "account_limits", json!({})).await?,
        unavailable
    );
    Ok(())
}

/// `read_providers`, as an agent's turn calls it.
async fn agent_reads(core: &Core, presets: &[crate::provider::Preset], view: &str) -> Value {
    let request = serde_json::from_value(json!({ "view": view })).unwrap();
    crate::provider_limits::agent::read(core, presets, request)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_agent_reads_what_is_left_and_nothing_of_the_account() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let presets = std::slice::from_ref(&stand.preset);
    let window = json!({"id":"five_hour", "label":"5 hours", "window_seconds":18000,
        "used_percent":28, "remaining_percent":72, "resets_at":"2026-12-04T03:00:00+02:00",
        "limit_usd":"$11"});
    stand.service.lock().limits = Some(json!({"windows":[window], "primary_pool_key":"pro",
        "balance":"$11", "email":"person@example.com", "pools":[
        {"pool_key":"pro", "label":"Pro models", "models":["kimi"], "windows":[window]},
        {"pool_key":"other", "label":"Other models", "windows":[
            {"id":"seven_day", "label":"Weekly", "used_percent":100, "remaining_percent":0}]}]}));
    assert_eq!(
        agent_reads(&core, presets, "limits").await,
        json!({"providers":[{"provider":stand.preset.name, "windows":[
            {"label":"5h", "pool":"Pro models", "models":["kimi"], "remainingPercent":72,
             "resetsAt":"2026-12-04T01:00:00Z"},
            {"label":"7d", "pool":"Other models", "models":[], "remainingPercent":0}]}]})
    );

    // A lone pool still says which models it is for.
    stand.service.lock().limits = Some(json!({"windows":[window], "primary_pool_key":"pro",
        "pools":[{"pool_key":"pro", "label":"Pro models", "models":["kimi"], "windows":[window]}]}));
    let lone = agent_reads(&core, presets, "limits").await;
    let windows = &lone["providers"][0]["windows"];
    assert_eq!(windows.as_array().unwrap().len(), 1, "{lone}");
    assert_eq!(windows[0]["pool"], "Pro models");
    assert_eq!(windows[0]["models"], json!(["kimi"]));

    // No limit, and a reading that failed, are told apart.
    stand.service.lock().limits = Some(json!({"windows":[]}));
    let none = agent_reads(&core, presets, "limits").await;
    assert_eq!(none["providers"][0]["windows"], json!([]));
    stand.service.lock().limits = Some(json!({"windows":[{}]}));
    let failed = agent_reads(&core, presets, "limits").await;
    assert_eq!(failed["providers"][0]["windows"], Value::Null);

    let models = agent_reads(&core, presets, "models").await;
    let listed = format!("{}/glm-fixture", stand.preset.providers[0].id);
    assert!(
        models["models"]
            .as_array()
            .unwrap()
            .contains(&json!(listed)),
        "{models}"
    );
    assert!(!models.to_string().contains("access-"), "{models}");

    // Signed out, there is no account to ask of, and no one is asked.
    core.state
        .sign_ins
        .get(&stand.preset.sign_in)?
        .sign_out()
        .await?;
    let hits = stand.service.lock().hits.len();
    assert_eq!(
        agent_reads(&core, presets, "limits").await,
        json!({"providers":[]})
    );
    assert_eq!(stand.service.lock().hits.len(), hits);
    Ok(())
}

#[tokio::test]
async fn an_agent_never_gets_a_services_own_words_on_a_failed_listing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    // As a server that repeats the key it was sent.
    let refusal = json!({"error": {"code": "invalid_key", "message": "Bad key: access-1"}});
    stand.service.lock().listing_answer = Some((400, Vec::new(), refusal));
    let models = agent_reads(&core, std::slice::from_ref(&stand.preset), "models").await;
    assert_eq!(models["models"], json!([]));
    let unavailable = models["unavailable"].as_array().unwrap();
    assert!(!unavailable.is_empty());
    for provider in unavailable {
        assert_eq!(provider["reason"], "could not be read", "{models}");
    }
    assert!(!models.to_string().contains("access-1"), "{models}");

    // An account the service blocked is not one to sign in to again.
    let session = core.state.sign_ins.get(&stand.preset.sign_in)?;
    session.appeals_at("https://svc.example/appeal");
    {
        let mut service = stand.service.lock();
        service.refresh_tokens.clear();
        service.refusal_page = Some("https://svc.example/appeal");
    }
    let used = session.credentials(None).await?.access_token;
    session.credentials(Some(&used)).await.unwrap_err();
    let models = agent_reads(&core, std::slice::from_ref(&stand.preset), "models").await;
    let unavailable = models["unavailable"].as_array().unwrap();
    assert!(!unavailable.is_empty());
    for provider in unavailable {
        assert_eq!(provider["reason"], "the account is blocked", "{models}");
    }
    Ok(())
}

#[tokio::test]
async fn only_an_agents_own_turn_reads_the_providers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), false).await;
    let call = |agent| {
        let input = json!({"view": "limits"});
        crate::workflow::execute(&core, "", crate::tools::READ_PROVIDERS, input, agent)
    };
    let error = call(false).await.unwrap_err().to_string();
    assert!(error.contains("own agents"), "{error}");
    // No thread is running a turn.
    assert!(call(true).await.is_err());
    assert!(!crate::team_sharing::is_external_team_tool_allowed(
        crate::tools::READ_PROVIDERS
    ));
    Ok(())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn phone_limits_show_both_providers_without_account_or_redemption_details() -> Result<()> {
    use crate::provider_limits::phone::read;
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    stand.service.lock().limits = Some(json!({"windows":[]}));
    let presets = std::slice::from_ref(&stand.preset);
    let session = &core.state.chatgpt;
    session.replace_test_account("private-account", "private-token");
    let (generation, account) = session.preview_session().unwrap();
    let auth = session.clone().pinned_auth(generation, account.clone());
    let url = reqwest::Url::parse("https://chatgpt.com/backend-api/codex/responses")?;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-codex-primary-used-percent", "14".parse()?);
    headers.insert("x-codex-primary-window-minutes", "300".parse()?);
    headers.insert("x-codex-credits-has-credits", "true".parse()?);
    headers.insert("x-codex-credits-unlimited", "false".parse()?);
    headers.insert("x-codex-credits-balance", "42.50".parse()?);
    // A live observation arriving during the hosted read is fresh, but the
    // next refresh without a response must not reuse it.
    let (reply, ()) = tokio::join!(biased; read(&core, presets), async {
        auth.observe_response(&url, &headers);
    });
    assert_eq!(
        reply,
        json!({"providers":[
            {"provider":stand.preset.name, "windows":[]},
            {"provider":"ChatGPT", "windows":[{"label":"5h", "remainingPercent":86}],
             "credits":{"hasCredits":true,"unlimited":false,"balance":"42.50"}}
        ]})
    );
    let (reply, ()) = tokio::join!(biased; agent_reads(&core, presets, "limits"), async {
        auth.observe_response(&url, &headers);
    });
    assert_eq!(
        reply["providers"][1],
        json!({"provider":"ChatGPT", "windows":[{"label":"5h", "remainingPercent":86}]})
    );
    assert_eq!(
        read(&core, presets).await["providers"][1],
        json!({"provider":"ChatGPT", "windows":null, "credits":null})
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let subscription =
        core.state
            .phone_feed
            .subscribe(&core.state.store.lock(), tx, "local".into())?;
    subscription.watch(true);
    session.invalidate_after_reset(generation, &account).await?;
    let changed =
        json!({"type":"event","host":"local","event":"river-pilot-limits-changed","payload":{}});
    assert_eq!(serde_json::from_str::<Value>(&rx.try_recv()?)?, changed);
    assert_eq!(
        read(&core, presets).await["providers"][1]["windows"],
        Value::Null
    );
    session.replace_test_account("replacement", "another-token");
    assert_eq!(serde_json::from_str::<Value>(&rx.try_recv()?)?, changed);
    auth.observe_response(&url, &headers);
    assert_eq!(
        read(&core, &[]).await,
        json!({"providers":[{"provider":"ChatGPT", "windows":null,"credits":null}]})
    );
    Ok(())
}

#[tokio::test]
async fn reads_percentage_windows_normalizes_timestamps_and_refreshes_expired_token() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = core_with_preset(&stand, root.path(), true).await;
    let account = stand.preset.sign_in.clone();

    stand.service.lock().limits = Some(json!({
        "windows": [
            {
                "id": "five_hour",
                "label": "5-hour",
                "used_percent": 28,
                "remaining_percent": 72,
                "resets_at": "2026-12-03T21:45:00+00:00",
                "window_seconds": 18_000,
            },
            {
                "id": "seven_day",
                "label": "Weekly",
                "used_percent": 16,
                "remaining_percent": 84,
                "resets_at": "2026-12-07T14:00:00Z",
                "window_seconds": 604_800,
            }
        ],
        "checked_at": "2026-12-03T18:30:00+00:00",
    }));

    // Expire the current access token on the service side so `json_at` must
    // refresh via the bound OAuth session and retry once transparently.
    stand.service.lock().issued += 1;

    let read = read_all_in(&core, &presets).await;
    assert_eq!(read.accounts, vec![account.clone()]);
    assert!(read.transient.is_empty());
    assert_eq!(
        read.limits,
        vec![ProviderLimitSnapshot {
            account: account.clone(),
            name: stand.preset.name.clone(),
            sign_in: core.state.sign_ins.get(&account).unwrap().epoch(),
            windows: vec![
                UsageLimitWindow {
                    id: "five_hour".into(),
                    label: "5-hour".into(),
                    used_percent: 28,
                    remaining_percent: 72,
                    resets_at: Some("2026-12-03T21:45:00Z".into()),
                    window_seconds: Some(18_000),
                },
                UsageLimitWindow {
                    id: "seven_day".into(),
                    label: "Weekly".into(),
                    used_percent: 16,
                    remaining_percent: 84,
                    resets_at: Some("2026-12-07T14:00:00Z".into()),
                    window_seconds: Some(604_800),
                },
            ],
            pools: Vec::new(),
            primary_pool_key: None,
            checked_at: Some("2026-12-03T18:30:00Z".into()),
            credits: None,
        }]
    );
    // Serialized wire JSON to the desktop uses camelCase and zero dollar fields.
    let serialized = serde_json::to_string(&read).unwrap();
    assert!(
        serialized.contains("\"remainingPercent\":72"),
        "{serialized}"
    );
    assert!(!serialized.contains("_usd"), "{serialized}");
    assert!(!serialized.contains('$'), "{serialized}");
}

#[tokio::test]
async fn empty_windows_and_404_are_authoritatively_empty_while_503_and_malformed_are_transient() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = core_with_preset(&stand, root.path(), true).await;
    let account = stand.preset.sign_in.clone();
    let sign_in = core.state.sign_ins.get(&account).unwrap().epoch();

    // 1. Staff / unmetered / paused service response (`200 {"windows": []}`):
    //    neither in `limits` nor in `transient`, so the UI clears cleanly.
    stand.service.lock().limits = Some(json!({"windows": []}));
    let empty = read_all_in(&core, &presets).await;
    assert!(empty.limits.is_empty());
    assert!(empty.transient.is_empty());

    // 2. Older service without the limits route (`404`): authoritatively empty.
    stand.service.lock().limits = None;
    let not_found = read_all_in(&core, &presets).await;
    assert!(not_found.limits.is_empty());
    assert!(not_found.transient.is_empty());

    // 3. Transient upstream 503: marked in `transient` with current sign-in epoch.
    stand.service.lock().limits_answer = Some((
        503,
        Vec::new(),
        json!({"error": {"code": "unavailable", "message": "retry", "retryable": true}}),
    ));
    let busy = read_all_in(&core, &presets).await;
    assert!(busy.limits.is_empty());
    assert_eq!(busy.transient.get(&account), Some(&sign_in));
    stand.service.lock().limits_answer = None;

    // 4. Malformed payloads (dollar sign in label, sum != 100, >8 windows,
    //    duplicate window IDs, invalid timestamp, non-positive window_seconds)
    //    are rejected safely.
    let nine_windows: Vec<Value> = (0..9)
        .map(|i| {
            json!({
                "id": format!("w{i}"),
                "label": format!("Window {i}"),
                "used_percent": 10,
                "remaining_percent": 90,
            })
        })
        .collect();
    for bad in [
        json!({"windows": [{"id": "five_hour", "label": "$20 limit", "used_percent": 50, "remaining_percent": 50}]}),
        json!({"windows": [{"id": "five_hour", "label": "5-hour", "used_percent": 40, "remaining_percent": 50}]}),
        json!({"windows": [{"id": "five_hour", "label": "5-hour", "used_percent": 50, "remaining_percent": 50, "resets_at": "not-a-date"}]}),
        json!({"windows": [{"id": "five_hour", "label": "5-hour", "used_percent": 50, "remaining_percent": 50, "window_seconds": 0}]}),
        json!({"windows": [
            {"id": "five_hour", "label": "5-hour", "used_percent": 10, "remaining_percent": 90},
            {"id": "five_hour", "label": "5-hour dup", "used_percent": 20, "remaining_percent": 80},
        ]}),
        json!({"windows": nine_windows}),
    ] {
        stand.service.lock().limits = Some(bad.clone());
        let rejected = read_all_in(&core, &presets).await;
        assert!(rejected.limits.is_empty(), "{bad}");
        assert_eq!(rejected.transient.get(&account), Some(&sign_in), "{bad}");
    }

    // 5. Signing out and signing back in raises the sign-in epoch returned with fresh readings.
    let session = core.state.sign_ins.get(&account).unwrap();
    session.sign_out().await.unwrap();
    sign_in_with(&stand, &session).await;
    let next_epoch = session.epoch();
    assert!(next_epoch > sign_in);
    stand.service.lock().limits = Some(json!({
        "windows": [{
            "id": "five_hour",
            "label": "5-hour",
            "used_percent": 10,
            "remaining_percent": 90,
            "resets_at": "2026-12-03T22:00:00Z",
            "window_seconds": 18_000,
        }]
    }));
    let after_re_sign_in = read_all_in(&core, &presets).await;
    assert_eq!(after_re_sign_in.limits.len(), 1);
    assert_eq!(after_re_sign_in.limits[0].sign_in, next_epoch);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_this_computers_user_may_read_provider_limits() -> Result<()> {
    use crate::{
        action::Actor,
        session::{Request, handle},
    };
    let (_root, core) = crate::session_tests::core()?;
    let ask = Request::Backend {
        method: "provider_limits".into(),
        params: json!({}),
    };
    for actor in [
        Actor::RemoteControl,
        Actor::Peer("hub".into()),
        Actor::Agent("thread".into()),
    ] {
        let refused = handle(&core, actor, ask.clone()).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains("Only this computer's user"),
            "{refused:#}"
        );
    }
    assert_eq!(
        handle(&core, Actor::User, ask).await?,
        json!({"accounts": [], "limits": []})
    );
    Ok(())
}

#[test]
fn preset_validation_rejects_non_https_or_non_oauth_limits_url() {
    let valid = r#"
id = "example"
name = "Example"
description = "Example sign-in provider"
connect = "sign-in"
signIn = "example"
[oauth]
name = "Example"
issuer = "https://example.test"
clientId = "example"
[limits]
url = "https://example.test/v1/limits"
[[providers]]
id = "example"
name = "Example"
api = "responses"
baseUrl = "https://example.test/v1"
auth = "bearer"
credential = "session:example"
"#;
    assert!(crate::provider::parse_and_merge_presets(&[("example", valid)], &[]).is_ok());

    let api_key_preset = r#"
id = "example"
name = "Example"
description = "Example API-key provider"
connect = "key"
[limits]
url = "https://example.test/v1/limits"
[[providers]]
id = "example"
name = "Example"
api = "responses"
baseUrl = "https://example.test/v1"
auth = "bearer"
credential = "token:example"
"#;
    let err = format!(
        "{:#}",
        crate::provider::parse_and_merge_presets(&[("example", api_key_preset)], &[]).unwrap_err()
    );
    assert!(
        err.contains("only a preset that signs in through [oauth] reports usage limits"),
        "{err}"
    );

    let http_url = valid.replace(
        "url = \"https://example.test/v1/limits\"",
        "url = \"http://example.test/v1/limits\"",
    );
    let err = format!(
        "{:#}",
        crate::provider::parse_and_merge_presets(&[("example", &http_url)], &[]).unwrap_err()
    );
    assert!(err.contains("limits.url must be https"), "{err}");

    // The built-in first-run preset parses cleanly and declares an https limits URL.
    let first_run = crate::provider::presets()
        .iter()
        .find(|preset| preset.first_run)
        .expect("first-run preset exists");
    let limits = first_run
        .limits
        .as_ref()
        .expect("first-run preset declares [limits]");
    assert!(limits.url.starts_with("https://"));
}

#[tokio::test]
async fn sign_in_configure_reconfigure_retire_and_revive_emits_metadata_without_deadlocking() {
    use parking_lot::Mutex;

    struct Recording(Mutex<Vec<(String, Value)>>);
    impl Events for Recording {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let account = stand.preset.sign_in.clone();
    let oauth = stand.preset.oauth.clone().unwrap();
    signed_in_as(&stand, root.path(), &account).await;

    let config = Config {
        providers: stand.preset.providers.clone(),
        sign_ins: BTreeMap::from([(account.clone(), oauth.clone())]),
        ..Config::default()
    };
    let install = Install {
        root: root.path().into(),
        resource_dir: root.path().into(),
        system_config_dir: root.path().into(),
        version: "test".into(),
    };
    let events = Arc::new(Recording(Mutex::new(Vec::new())));
    let state =
        Arc::new(State::new(install, Store::open(root.path()).unwrap(), config, None).unwrap());
    let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));

    // 1. Reconfigure (rename label): must not deadlock and stays ready at same epoch.
    let mut renamed = oauth.clone();
    renamed.name = "Renamed".into();
    core.state
        .sign_ins
        .configure(&BTreeMap::from([(account.clone(), renamed)]));

    // 2. Retire (remove from config): must not deadlock, increments epoch, reports ready: false.
    core.state.sign_ins.configure(&BTreeMap::new());

    // 3. Revive (re-add to config): must not deadlock, increments epoch again, restores ready: true.
    core.state
        .sign_ins
        .configure(&BTreeMap::from([(account.clone(), oauth)]));

    let sign_in_events: Vec<Value> = events
        .0
        .lock()
        .iter()
        .filter(|(name, _)| name == "river-pilot-sign-in")
        .map(|(_, payload)| payload.clone())
        .collect();
    assert_eq!(sign_in_events.len(), 3, "{sign_in_events:?}");
    assert_eq!(sign_in_events[0]["account"], account);
    assert_eq!(sign_in_events[0]["ready"], true);
    let epoch0 = sign_in_events[0]["signIn"].as_u64().unwrap();

    assert_eq!(sign_in_events[1]["account"], account);
    assert_eq!(sign_in_events[1]["ready"], false);
    let epoch1 = sign_in_events[1]["signIn"].as_u64().unwrap();
    assert!(epoch1 > epoch0, "{sign_in_events:?}");

    assert_eq!(sign_in_events[2]["account"], account);
    assert_eq!(sign_in_events[2]["ready"], true);
    let epoch2 = sign_in_events[2]["signIn"].as_u64().unwrap();
    assert!(epoch2 > epoch1, "{sign_in_events:?}");
}

#[tokio::test]
async fn refusals_and_shared_backoff_leave_usage_limit_meters_unaffected() {
    use std::time::Duration;

    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = core_with_preset(&stand, root.path(), true).await;
    let account = stand.preset.sign_in.clone();
    let sign_in = core.state.sign_ins.get(&account).unwrap().epoch();

    let baseline_payload = json!({
        "windows": [
            {
                "id": "five_hour",
                "label": "5-hour",
                "used_percent": 28,
                "remaining_percent": 72,
                "resets_at": "2026-12-03T21:45:00Z",
                "window_seconds": 18_000,
            },
            {
                "id": "seven_day",
                "label": "Weekly",
                "used_percent": 16,
                "remaining_percent": 84,
                "resets_at": "2026-12-07T14:00:00Z",
                "window_seconds": 604_800,
            }
        ],
        "checked_at": "2026-12-03T18:30:00Z",
    });
    stand.service.lock().limits = Some(baseline_payload);

    let baseline = read_all_in(&core, &presets).await;
    assert_eq!(baseline.limits.len(), 1);
    assert!(baseline.transient.is_empty());

    // 1. Concurrency / RPM 429 and per-pod 503 busy on `/account/limits` are
    //    treated as transient so existing 5h/7d meter readings stay intact.
    for (status, code, msg) in [
        (
            429,
            "rate_limited",
            "too many concurrent requests for this account; retry shortly",
        ),
        (
            429,
            "rate_limited",
            "too many requests for this account; retry shortly",
        ),
        (503, "busy", "Service is busy; retry shortly"),
    ] {
        stand.service.lock().limits_answer = Some((
            status,
            vec![("retry-after".into(), "5".into())],
            json!({"error": {"code": code, "message": msg, "retryable": true, "retry_after_seconds": 5}}),
        ));
        let refused = read_all_in(&core, &presets).await;
        assert!(refused.limits.is_empty(), "{status} {code}");
        assert_eq!(
            refused.transient.get(&account),
            Some(&sign_in),
            "{status} {code}"
        );
    }
    stand.service.lock().limits_answer = None;

    // 2. While the account is in shared rate-limit backoff, `read_all_in`
    //    returns transient WITHOUT sending an HTTP request (no RPM burn).
    let hits_before = stand.service.lock().hits.len();
    let scope_key = crate::providers::session_scope_key(&account);
    let (_, shared) = core.state.catalog.account_epoch_and_backoff(&scope_key);
    let _ = shared.record_rate_limit(
        0,
        Some(Duration::from_secs(5)),
        Duration::from_millis(50),
        river_pilot_harness::BusyScope::Account,
        "account busy".into(),
    );
    let during_backoff = read_all_in(&core, &presets).await;
    assert!(during_backoff.limits.is_empty());
    assert_eq!(during_backoff.transient.get(&account), Some(&sign_in));
    assert_eq!(
        stand.service.lock().hits.len(),
        hits_before,
        "usage-limits poll must not hit the server while account is in shared backoff"
    );

    // 3. Once backoff clears, the 5h/7d meters read back unchanged.
    shared.record_success(1);
    let after = read_all_in(&core, &presets).await;
    assert_eq!(after.limits, baseline.limits);
    assert!(after.transient.is_empty());
}

#[tokio::test]
async fn named_pools_are_parsed_validated_and_backwards_compatible_when_omitted() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = core_with_preset(&stand, root.path(), true).await;

    // 1. Legacy service omitting `pools` still returns empty `pools` and unchanged windows.
    stand.service.lock().limits = Some(json!({
        "windows": [{
            "id": "five_hour",
            "label": "5-hour",
            "used_percent": 30,
            "remaining_percent": 70,
            "resets_at": "2026-12-12T00:00:00Z",
            "window_seconds": 18000
        }],
        "future_field": "ignored_leniently"
    }));
    let legacy = read_all_in(&core, &presets).await;
    assert_eq!(legacy.limits.len(), 1);
    assert!(legacy.limits[0].pools.is_empty());
    assert_eq!(legacy.limits[0].primary_pool_key, None);
    assert_eq!(legacy.limits[0].windows.len(), 1);

    // 2. Service returning producer-contract bounds (32 pools, 80-char label, 256-char model ID,
    //    >64 models, and explicit `primary_pool_key`) parses every pool cleanly.
    let long_label = "a".repeat(80);
    let long_model = format!("vendor/{}", "m".repeat(249));
    assert_eq!(long_model.len(), 256);
    let many_models: Vec<String> = (0..80)
        .map(|i| {
            if i == 0 {
                long_model.clone()
            } else {
                format!("vendor/model-{i}")
            }
        })
        .collect();
    let max_pools: Vec<serde_json::Value> = (0..32)
        .map(|i| {
            json!({
                "pool_key": format!("pool_{i}"),
                "label": if i == 0 { long_label.clone() } else { format!("Pool {i}") },
                "models": if i == 0 { many_models.clone() } else { vec![format!("vendor/m-{i}")] },
                "windows": [{
                    "id": "five_hour",
                    "label": "5-hour",
                    "used_percent": 20,
                    "remaining_percent": 80,
                    "resets_at": "2026-12-12T00:00:00Z",
                    "window_seconds": 18000
                }]
            })
        })
        .collect();
    stand.service.lock().limits = Some(json!({
        "windows": [{
            "id": "five_hour",
            "label": "5-hour",
            "used_percent": 20,
            "remaining_percent": 80,
            "resets_at": "2026-12-12T00:00:00Z",
            "window_seconds": 18000
        }],
        "primary_pool_key": "pool_0",
        "pools": max_pools
    }));
    let with_pools = read_all_in(&core, &presets).await;
    assert_eq!(with_pools.limits.len(), 1);
    assert_eq!(with_pools.limits[0].pools.len(), 32);
    assert_eq!(with_pools.limits[0].pools[0].label, long_label);
    assert_eq!(with_pools.limits[0].pools[0].models.len(), 80);
    assert_eq!(with_pools.limits[0].pools[0].models[0], long_model);
    assert_eq!(
        with_pools.limits[0].primary_pool_key.as_deref(),
        Some("pool_0")
    );

    // 3. Pool-only response (empty top-level `windows`, non-empty `pools`) is kept.
    stand.service.lock().limits = Some(json!({
        "windows": [],
        "pools": [{
            "pool_key": "only_pool",
            "label": "Dedicated pool",
            "models": ["vendor/model-a"],
            "windows": [{
                "id": "five_hour",
                "label": "5-hour",
                "used_percent": 10,
                "remaining_percent": 90
            }]
        }]
    }));
    let pool_only = read_all_in(&core, &presets).await;
    assert_eq!(pool_only.limits.len(), 1);
    assert!(pool_only.limits[0].windows.is_empty());
    assert_eq!(pool_only.limits[0].pools.len(), 1);

    // 4. Malformed, duplicate, missing-field, or dollar-bearing pool entries are dropped
    //    individually WITHOUT discarding valid top-level `windows` or valid sibling pools.
    stand.service.lock().limits = Some(json!({
        "windows": [{
            "id": "five_hour",
            "label": "5-hour",
            "used_percent": 25,
            "remaining_percent": 75
        }],
        "primary_pool_key": "nonexistent_pool",
        "pools": [
            { "not_a_pool": true },
            {
                "pool_key": "bad_dollar",
                "label": "$20 pool",
                "windows": [{ "id": "five_hour", "label": "5-hour", "used_percent": 0, "remaining_percent": 100 }]
            },
            {
                "pool_key": "good_pool",
                "label": "Valid pool",
                "models": ["vendor/ok", "$bad_model"],
                "windows": [{ "id": "five_hour", "label": "5-hour", "used_percent": 15, "remaining_percent": 85 }]
            },
            {
                "pool_key": "good_pool",
                "label": "Duplicate key ignored",
                "windows": [{ "id": "five_hour", "label": "5-hour", "used_percent": 90, "remaining_percent": 10 }]
            },
            {
                "pool_key": "empty_win",
                "label": "Empty",
                "windows": []
            }
        ]
    }));
    let resilient = read_all_in(&core, &presets).await;
    assert_eq!(resilient.limits.len(), 1);
    assert_eq!(resilient.limits[0].windows.len(), 1);
    assert_eq!(resilient.limits[0].windows[0].remaining_percent, 75);
    assert_eq!(resilient.limits[0].pools.len(), 1);
    assert_eq!(resilient.limits[0].pools[0].pool_key, "good_pool");
    assert_eq!(resilient.limits[0].pools[0].models, vec!["vendor/ok"]);
    assert_eq!(resilient.limits[0].primary_pool_key, None);
    assert!(resilient.transient.is_empty());

    // 5. Non-array `pools` or non-string `primary_pool_key` still preserves valid top-level `windows`.
    stand.service.lock().limits = Some(json!({
        "windows": [{
            "id": "five_hour",
            "label": "5-hour",
            "used_percent": 10,
            "remaining_percent": 90
        }],
        "pools": "unexpected_string",
        "primary_pool_key": 123
    }));
    let wrong_types = read_all_in(&core, &presets).await;
    assert_eq!(wrong_types.limits.len(), 1);
    assert_eq!(wrong_types.limits[0].windows[0].remaining_percent, 90);
    assert!(wrong_types.limits[0].pools.is_empty());
    assert_eq!(wrong_types.limits[0].primary_pool_key, None);
}
