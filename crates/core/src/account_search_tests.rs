//! Web search on a signed-in account (`crate::account_search`) against the
//! first-run preset's local stand-in service (`first_run_tests`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use river_pilot_harness::coordinator::Input;
use river_pilot_harness::responses::{Request, SignedIn};
use river_pilot_harness::{HostedSearch, ResponsesClient};
use serde_json::{Value, json};

use crate::account_search::{
    ANSWERED_BY, offered, refresh, refresh_for_settings, run as keep_asking, search,
    search_in_turn, statuses,
};
use crate::app::Core;
use crate::first_run_tests::{Answer, Stand, sign_in_with, stand};
use crate::model::Workspace;
use crate::provider::{Api, Preset};
use crate::provider_limits_tests::core_with_preset;
use crate::providers::RoutedClient;
use crate::web_search::Query;

fn on(used: u64) -> Answer {
    (
        200,
        Vec::new(),
        json!({"available": true, "used_today": used, "daily_limit": 2000,
               "resets_at": "2026-12-24T00:00:00Z"}),
    )
}

fn found() -> Answer {
    (
        200,
        Vec::new(),
        json!({"results": [{"title": "Rust", "url": "https://www.rust-lang.org/"}],
               "answerBox": {"answer": "42"}, "used_today": 8, "daily_limit": 2000,
               "resets_at": "2026-12-24T00:00:00Z"}),
    )
}

fn refused(status: u16, code: &str) -> Answer {
    let message = format!("Refused as {code}.");
    (
        status,
        Vec::new(),
        json!({"error": {"code": code, "message": message, "retryable": false}}),
    )
}

/// A model of the preset's own service, by its first provider.
fn model(stand: &Stand) -> String {
    format!("{}/glm-fixture", stand.preset.providers[0].id)
}

/// The account at its sign-in now.
fn signed_in(core: &Core, stand: &Stand) -> SignedIn {
    let account = stand.preset.sign_in.clone();
    let sign_in = core.state.sign_ins.get(&account).unwrap().epoch();
    SignedIn { account, sign_in }
}

async fn run(core: &Core, stand: &Stand, query: &str) -> Result<Value> {
    let presets = std::slice::from_ref(&stand.preset);
    let query = Query::parse(json!({"query": query, "type": "news", "num": 3}))?;
    search(core, presets, &signed_in(core, stand), &query, || {}).await
}

fn presets(stand: &Stand) -> &[Preset] {
    std::slice::from_ref(&stand.preset)
}

#[tokio::test]
async fn a_thread_on_the_accounts_models_searches_with_the_account() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    // Not offered before the service said so.
    assert!(!offered(&core, &model(&stand)));
    stand.service.lock().search = Some((on(7), found()));
    refresh(&core, presets(&stand)).await;
    assert!(offered(&core, &model(&stand)));
    // Every provider here signs in with the one account, so a bare id is its.
    assert!(offered(&core, "glm-fixture"));
    let mut other = stand.preset.providers[0].clone();
    other.id = "other".into();
    other.credential = river_pilot_harness::Credential::None;
    core.state.config.lock().providers.push(other);
    assert!(!offered(&core, "glm-fixture"));
    assert!(!offered(&core, "other/glm-fixture"));
    assert_eq!(
        statuses(&core, presets(&stand)),
        [json!({
            "name": stand.preset.name,
            "disclosure": stand.preset.search.as_ref().unwrap().disclosure,
            "usedToday": 7, "dailyLimit": 2000,
        })]
    );

    let result = run(&core, &stand, " rust ").await?;
    assert_eq!(result["results"][0]["url"], "https://www.rust-lang.org/");
    assert_eq!(result["answerBox"]["answer"], "42");
    assert_eq!(
        (&result["query"], &result["type"]),
        (&json!("rust"), &json!("news"))
    );
    assert!(result["notice"].as_str().unwrap().contains("Untrusted"));
    assert_eq!(
        stand.service.lock().searches,
        [json!({"query": "rust", "num": 3, "type": "news"})]
    );
    assert_eq!(statuses(&core, presets(&stand))[0]["usedToday"], 8);

    // The user's own limits, which guard their own key, count none of it.
    assert_eq!(core.state.web_search.used_today(), 0);
    Ok(())
}

#[tokio::test]
async fn a_saved_key_keeps_every_query_from_the_account() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    stand.service.lock().search = Some((on(0), found()));
    refresh(&core, presets(&stand)).await;
    assert!(offered(&core, &model(&stand)));

    core.state.web_search.set_key("own-serper-key")?;
    assert!(!offered(&core, &model(&stand)));
    let hits = stand.service.lock().hits.len();
    refresh(&core, presets(&stand)).await;
    assert!(run(&core, &stand, "rust").await.is_err());
    assert_eq!(stand.service.lock().hits.len(), hits);

    core.state.web_search.remove_key()?;
    assert!(offered(&core, &model(&stand)));
    Ok(())
}

/// A launch with a saved key asks no service, so removing the key has to
/// before Settings shows what searches instead.
#[tokio::test]
async fn settings_shows_the_accounts_search_as_soon_as_the_key_is_gone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    stand.service.lock().search = Some((on(7), found()));
    core.state.web_search.set_key("own-serper-key")?;
    let asking = tokio::spawn(keep_asking(core.clone(), presets(&stand).to_vec()));
    refresh_for_settings(&core, presets(&stand)).await;
    assert!(statuses(&core, presets(&stand)).is_empty());
    core.state.web_search.remove_key()?;
    refresh_for_settings(&core, presets(&stand)).await;
    assert_eq!(statuses(&core, presets(&stand))[0]["usedToday"], 7);
    asking.abort();
    Ok(())
}

#[tokio::test]
async fn an_answer_to_an_earlier_question_never_replaces_a_later_one() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    stand.service.lock().search = Some((on(7), found()));
    refresh(&core, presets(&stand)).await;
    let hold = Arc::new(tokio::sync::Notify::new());
    let hits = {
        let mut service = stand.service.lock();
        service.hold_search = Some((reqwest::Method::GET, hold.clone()));
        service.hits.len()
    };
    let searches_meanwhile = async {
        while stand.service.lock().hits.len() == hits {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let result = run(&core, &stand, "rust").await;
        hold.notify_one();
        result
    };
    let ((), searched) = tokio::join!(refresh(&core, presets(&stand)), searches_meanwhile);
    searched?;
    assert_eq!(statuses(&core, presets(&stand))[0]["usedToday"], 8);
    Ok(())
}

#[tokio::test]
async fn an_answer_to_an_earlier_sign_in_changes_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let session = core.state.sign_ins.get(&stand.preset.sign_in)?;
    for late in [found(), refused(503, "search_off")] {
        let hold = Arc::new(tokio::sync::Notify::new());
        {
            let mut service = stand.service.lock();
            service.search = Some((on(7), late));
            service.searches.clear();
            service.hold_search = Some((reqwest::Method::POST, hold.clone()));
        }
        refresh(&core, presets(&stand)).await;
        let signs_in_again = async {
            while stand.service.lock().searches.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            session.sign_out().await?;
            sign_in_with(&stand, &session).await;
            refresh(&core, presets(&stand)).await;
            hold.notify_one();
            anyhow::Ok(())
        };
        let (_, signed_in) = tokio::join!(run(&core, &stand, "rust"), signs_in_again);
        signed_in?;
        assert_eq!(statuses(&core, presets(&stand))[0]["usedToday"], 7);
        assert!(offered(&core, &model(&stand)));
    }
    Ok(())
}

fn asking(model: String) -> Request {
    Request {
        model,
        effort: None,
        instructions: "Help.".into(),
        input: Vec::new(),
        tools: vec![json!({"type": "function", "name": "web_search", "parameters": {}})],
        web_search: Some(HostedSearch::default()),
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
    }
}

/// Another user who signs in while an answer is on its way gets none of the
/// searches it asks for.
#[tokio::test]
async fn a_search_never_runs_for_a_later_sign_in() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let presets = presets(&stand);
    *core.state.account_search.presets.lock() = Some(presets.to_vec());
    stand.service.lock().search = Some((on(0), found()));
    refresh(&core, presets).await;
    let before = signed_in(&core, &stand);

    let hold = Arc::new(tokio::sync::Notify::new());
    stand.service.lock().hold_inference = Some(hold.clone());
    let client = RoutedClient::new(core.clone());
    let request = asking(model(&stand));
    let (events, mut seen) = tokio::sync::mpsc::channel(32);
    let another_signs_in = async {
        while stand.service.lock().inference.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let session = core.state.sign_ins.get(&stand.preset.sign_in)?;
        session.sign_out().await?;
        sign_in_with(&stand, &session).await;
        refresh(&core, presets).await;
        hold.notify_one();
        anyhow::Ok(())
    };
    let (answer, switched, ()) =
        tokio::join!(client.stream(&request, events), another_signs_in, async {
            while seen.recv().await.is_some() {}
        });
    switched?;
    let by = answer?.account;
    assert_eq!(by.as_ref(), Some(&before));
    assert!(offered(&core, &model(&stand)));

    let query = Query::parse(json!({"query": "rust"}))?;
    let search = |by| ANSWERED_BY.scope(by, search_in_turn(&core, &query, || {}));
    let error = search(by).await.unwrap_err();
    assert!(error.to_string().contains("not available"), "{error}");
    assert!(stand.service.lock().searches.is_empty());

    search(Some(signed_in(&core, &stand))).await?;
    assert_eq!(stand.service.lock().searches.len(), 1);
    Ok(())
}

/// Claude on the account searches with River Pilot's tool while the session
/// has it, also on a provider saved with the hosted search on, and otherwise
/// as before.
#[tokio::test]
async fn claude_on_the_account_gets_the_tool_rather_than_its_hosted_search() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let mut providers = stand.preset.providers.iter();
    let claude = providers.find(|provider| provider.api == Api::Messages);
    let claude = claude.unwrap();
    assert!(claude.dialect.hosted_search);
    let client = RoutedClient::new(core.clone());
    let sent = async |request: &Request| -> Result<Vec<Value>> {
        let (events, mut seen) = tokio::sync::mpsc::channel(32);
        let (answer, ()) = tokio::join!(client.stream(request, events), async {
            while seen.recv().await.is_some() {}
        });
        answer?;
        let service = stand.service.lock();
        let request = service.inference_requests.last().unwrap();
        let body: Value = serde_json::from_str(&request[request.find('{').unwrap()..])?;
        Ok(body["tools"].as_array().unwrap().clone())
    };

    let mut request = asking(format!("{}/claude-fixture", claude.id));
    let tools = sent(&request).await?;
    assert_eq!(tools.len(), 1, "{tools:?}");
    assert_eq!(tools[0]["name"], "web_search");
    assert!(tools[0]["input_schema"].is_object(), "{tools:?}");

    request.tools.clear();
    let tools = sent(&request).await?;
    assert_eq!(tools.len(), 1, "{tools:?}");
    let kind = tools[0]["type"].as_str().unwrap();
    assert!(kind.starts_with("web_search_"), "{kind}");
    Ok(())
}

/// A real turn whose model asks for the search, while another model is picked
/// for the thread.
#[tokio::test]
async fn a_search_goes_to_the_account_whose_model_asked_for_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    *core.state.account_search.presets.lock() = Some(presets(&stand).to_vec());
    let mut other = stand.preset.providers[0].clone();
    other.id = "other".into();
    other.credential = river_pilot_harness::Credential::None;
    core.state.config.lock().providers.push(other);
    stand.service.lock().search = Some((on(0), found()));
    stand.service.lock().tool_calls.push_back(json!({
        "type": "function_call", "id": "fc_1", "call_id": "call_1",
        "name": "web_search", "arguments": r#"{"query": "rust"}"#,
    }));
    refresh(&core, presets(&stand)).await;

    let id = uuid::Uuid::new_v4().to_string();
    let workspace = Workspace {
        cwd: root.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    core.state.store.lock().create(&id, "Search", workspace)?;
    let pick = |model: &str| -> Result<crate::model::Thread> {
        let store = core.state.store.lock();
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.model',?2,'$.activeTurn',json('true')) WHERE id=?1",
            [id.as_str(), model],
        )?;
        store.thread(&id)
    };
    let agent = &core.state.agent;
    // A model whose provider hosts no search of its own.
    let model = format!("{}/muse-fixture", stand.preset.providers[0].id);
    let session = agent.session(&core, &pick(&model)?, None)?;
    pick("other/glm-fixture")?;
    let input = Input::User {
        id: None,
        text: "Look it up".into(),
        attachments: Vec::new(),
        skills: Vec::new(),
        fold_if_silent: false,
    };
    session.unwrap().send(input).await?;
    let searched = async {
        while stand.service.lock().searches.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), searched).await?;
    assert_eq!(stand.service.lock().searches[0]["query"], "rust");
    agent.shutdown();

    // An answer from a provider with no account, or another account's, and a
    // call that no answer asked for search with none.
    let query = Query::parse(json!({"query": "rust"}))?;
    let other = SignedIn {
        account: "other".into(),
        ..signed_in(&core, &stand)
    };
    for by in [None, Some(other)] {
        let search = ANSWERED_BY.scope(by, search_in_turn(&core, &query, || {}));
        let error = search.await.unwrap_err();
        assert!(error.to_string().contains("not available"), "{error}");
    }
    assert!(search_in_turn(&core, &query, || {}).await.is_err());
    assert_eq!(stand.service.lock().searches.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_older_service_a_switched_off_search_and_a_sign_out_offer_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let model = model(&stand);
    let off = (200, Vec::new(), json!({"available": false}));
    // None is a service from before the route: 404.
    for answer in [None, Some(off), Some(refused(403, "sharing_required"))] {
        stand.service.lock().search = Some((on(0), found()));
        refresh(&core, presets(&stand)).await;
        assert!(offered(&core, &model));
        stand.service.lock().search = answer.map(|answer| (answer, found()));
        refresh(&core, presets(&stand)).await;
        assert!(!offered(&core, &model));
    }

    stand.service.lock().search = Some((on(0), found()));
    refresh(&core, presets(&stand)).await;
    // A service that is down or busy for a moment does not take the tool away.
    for busy in [refused(502, "bad_gateway"), refused(429, "rate_limited")] {
        stand.service.lock().search = Some((busy, found()));
        refresh(&core, presets(&stand)).await;
        assert!(offered(&core, &model));
    }
    let session = core.state.sign_ins.get(&stand.preset.sign_in)?;
    session.sign_out().await?;
    assert!(!offered(&core, &model));
    assert!(statuses(&core, presets(&stand)).is_empty());
    Ok(())
}

#[tokio::test]
async fn a_refused_search_tells_the_agent_why_and_what_the_user_can_do() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    for (status, code, own_key, still_offered) in [
        (429, "search_limit_reached", true, true),
        (503, "search_capacity_reached", true, true),
        (502, "search_unavailable", false, true),
        (503, "search_off", false, false),
    ] {
        stand.service.lock().search = Some((on(0), refused(status, code)));
        refresh(&core, presets(&stand)).await;
        let error = format!("{:#}", run(&core, &stand, "rust").await.unwrap_err());
        assert!(error.contains(&format!("Refused as {code}.")), "{error}");
        assert_eq!(error.contains("own Serper key"), own_key, "{error}");
        assert_eq!(offered(&core, &model(&stand)), still_offered, "{code}");
    }
    Ok(())
}

#[tokio::test]
async fn an_invalid_call_never_leaves_and_analytics_counts_what_does() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    assert!(Query::parse(json!({"query": " "})).is_err());
    assert!(Query::parse(json!({"query": "q", "num": 21})).is_err());
    let by = signed_in(&core, &stand);
    let sent = AtomicBool::new(false);
    let query = Query::parse(json!({"query": "rust"}))?;
    let record = || sent.store(true, Ordering::Relaxed);
    // Nothing offered yet, so nothing is sent or counted.
    let presets = presets(&stand);
    assert!(search(&core, presets, &by, &query, record).await.is_err());
    assert!(!sent.load(Ordering::Relaxed));
    stand.service.lock().search = Some((on(0), found()));
    refresh(&core, presets).await;
    let record = || sent.store(true, Ordering::Relaxed);
    search(&core, presets, &by, &query, record).await?;
    assert!(sent.load(Ordering::Relaxed));
    Ok(())
}
