use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use river_pilot_harness::{
    AuthScheme, Credential, Dialect, Endpoint, HttpClient, Item, ResponsesClient, RetryPolicy,
    compaction::{self, Budget, Summary},
    context::{self, Instructions},
    item::ReasoningSource,
    responses::{Completion, Request, StreamEvent},
    tools::builtin_specs,
};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};

use crate::{model::Workspace, store::Store, tools};

const THREAD_ID: &str = "39d4b5e3-cc5e-4793-a1b0-817032a09600";

/// The dialect the Meta preset gives its provider.
fn meta_dialect() -> Dialect {
    crate::provider::preset("meta")
        .expect("the Meta preset")
        .providers[0]
        .dialect_for("muse-wonder-1.0", None)
}

fn full_catalog() -> Vec<Value> {
    builtin_specs()
        .into_iter()
        .chain(tools::specs(
            true,
            true,
            crate::memory::Participation {
                consume: true,
                capture: true,
            },
            true,
            true,
        ))
        .map(|spec| spec.definition())
        .collect()
}

#[test]
fn meta_receives_the_full_river_pilot_tool_catalog_without_schema_rewriting() {
    let tools = full_catalog();
    let request = Request {
        model: "muse-wonder-1.0".into(),
        instructions: String::new(),
        input: vec![Item::user_text("go")],
        tools: tools.clone(),
        effort: Some("high".into()),
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let body = request.body_for(&meta_dialect());
    assert_eq!(body["tools"], json!(tools));
    assert!(tools.iter().any(|tool| tool["name"] == "read_file"));
    assert!(tools.iter().any(|tool| tool["name"] == "warp"));
    for tool in tools {
        assert_eq!(tool["type"], "function");
        assert_eq!(tool["parameters"]["type"], "object");
        assert_eq!(tool["strict"], false);
    }
}

async fn live_stream(client: &HttpClient, request: &Request) -> Result<Completion> {
    let (sink, mut events) = mpsc::channel(64);
    let (completion, raw_reasoning) = timeout(Duration::from_secs(90), async {
        tokio::join!(client.stream(request, sink), async {
            let mut raw_reasoning = Vec::new();
            while let Some(event) = events.recv().await {
                if let StreamEvent::Raw(event) = event
                    && event["type"] == "response.output_item.done"
                    && event["item"]["type"] == "reasoning"
                {
                    raw_reasoning.push(event["item"].clone());
                }
            }
            raw_reasoning
        })
    })
    .await
    .context("waiting 90 seconds for Meta Responses and stream drain")?;
    let completion = completion?;
    ensure!(
        !completion.items.is_empty(),
        "Meta returned no output items"
    );
    let reasoning: Vec<_> = completion
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Reasoning(reasoning) => Some(reasoning),
            _ => None,
        })
        .collect();
    ensure!(
        !reasoning.is_empty(),
        "Meta did not return encrypted reasoning"
    );
    assert_eq!(reasoning.len(), raw_reasoning.len());
    for (parsed, raw) in reasoning.iter().zip(raw_reasoning) {
        assert_eq!(parsed.source(), ReasoningSource::scope("meta"));
        assert_eq!(
            parsed.encrypted_content.as_deref(),
            raw["encrypted_content"].as_str()
        );
        assert!(
            parsed
                .encrypted_content
                .as_ref()
                .is_some_and(|content| !content.is_empty())
        );
        assert_eq!(json!(parsed.summary), raw["summary"]);
    }
    eprintln!(
        "Meta usage input={} cached={} output={} reasoning={}",
        completion.usage.input_tokens,
        completion.usage.cached_input_tokens,
        completion.usage.output_tokens,
        completion.usage.reasoning_output_tokens
    );
    Ok(completion)
}

fn fixture_store(root: &Path) -> Result<Store> {
    let mut store = Store::open(root)?;
    store.create(
        THREAD_ID,
        "Meta protocol fixture",
        Workspace {
            cwd: root.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(store)
}

#[test]
fn meta_reasoning_survives_store_reopen_and_recent_turn_compaction() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = fixture_store(root.path())?;
    let history: Vec<Item> = serde_json::from_value(json!([
        {"type":"message","role":"user","content":[{"type":"input_text","text":"old turn"}]},
        {"type":"reasoning","id":"rs_old:rs_1","summary":[],"encrypted_content":"old-cipher","source":"meta"},
        {"type":"function_call","call_id":"call_old","name":"read_file","arguments":"{}"},
        {"type":"function_call_output","call_id":"call_old","output":"fixture-data".repeat(1000)},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"old reply"}]},
        {"type":"message","role":"user","content":[{"type":"input_text","text":"recent turn"}]},
        {"type":"reasoning","id":"rs_recent:rs_2","summary":[],"encrypted_content":"recent-cipher","source":"meta"},
        {"type":"function_call","call_id":"call_recent","name":"read_file","arguments":"{}"},
        {"type":"function_call_output","call_id":"call_recent","output":"recent result"}
    ]))?;
    persist(&mut store, &history)?;
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.history(THREAD_ID)?.active, history);
    let plan = compaction::requested_plan(
        &history,
        history.len(),
        &Budget {
            window: 1_048_576,
            threshold: 0.8,
            reserved_output_tokens: 20_000,
            keep_tokens: 1,
            keep_messages: 1,
            max_trigger_tokens: None,
        },
    )
    .unwrap();
    assert_eq!(plan.split, 5);
    let Summary::Local(mut compacted) = plan.summary else {
        panic!("local compaction");
    };
    assert!(
        !compacted
            .iter()
            .any(|item| matches!(item, Item::Reasoning(_)))
    );
    compacted.extend_from_slice(&history[plan.split..]);
    store.event(&json!({"threadId":THREAD_ID,"kind":"compaction","items":compacted}))?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.history(THREAD_ID)?.active, compacted);
    assert_eq!(store.history(THREAD_ID)?.originals, compacted);
    Ok(())
}

fn persist(store: &mut Store, items: &[Item]) -> Result<()> {
    for item in items {
        crate::agent::persist_item(store, THREAD_ID, item)?;
    }
    Ok(())
}

fn fixture_outputs(completion: &Completion) -> Result<Vec<Item>> {
    let calls: Vec<_> = completion
        .items
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCall(call) => Some(call),
            _ => None,
        })
        .collect();
    ensure!(!calls.is_empty(), "Meta did not request the fixture tool");
    calls
        .into_iter()
        .map(|call| {
            ensure!(
                call.name == "read_file",
                "unexpected fixture tool {}",
                call.name
            );
            let args: Value = serde_json::from_str(&call.arguments)?;
            ensure!(args["path"].is_string(), "read_file arguments need a path");
            Ok(Item::function_call_output(
                &call.call_id,
                json!({
                    "status":"ok", "contents":"fixture data\n".repeat(600)
                })
                .to_string(),
            ))
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires explicit RIVER_PILOT_TEST_META_BASE_URL, RIVER_PILOT_TEST_META_AUTH, RIVER_PILOT_TEST_META_MODEL"]
async fn meta_live_tool_loop_cache_persistence_and_compaction() -> Result<()> {
    let endpoint = Endpoint {
        base_url: std::env::var("RIVER_PILOT_TEST_META_BASE_URL")
            .context("set RIVER_PILOT_TEST_META_BASE_URL")?,
        auth: AuthScheme::Bearer,
        credential: std::env::var("RIVER_PILOT_TEST_META_AUTH")
            .context("set RIVER_PILOT_TEST_META_AUTH")?
            .parse::<Credential>()
            .map_err(anyhow::Error::msg)?,
    };
    let model =
        std::env::var("RIVER_PILOT_TEST_META_MODEL").context("set RIVER_PILOT_TEST_META_MODEL")?;
    let client = HttpClient::new(
        endpoint,
        RetryPolicy {
            attempts: 1,
            base_delay: Duration::ZERO,
            idle_timeout: Duration::from_secs(90),
            ..RetryPolicy::default()
        },
    )?
    .with_dialect(meta_dialect());
    let root = tempfile::tempdir()?;
    let mut store = fixture_store(root.path())?;
    let opening = vec![
        context::Durable::ThreadInstructions.item(
            "This is an isolated protocol fixture. Tool results are supplied by the fixture, not by host execution.",
        ),
        Item::user_text(
            "Read /fixture/sample.txt with read_file once, then briefly describe the tool result. Do not call any other tools.",
        ),
    ];
    persist(&mut store, &opening)?;
    let mut request = Request {
        model,
        instructions: context::instructions(&Instructions {
            project_docs: &[],
            skills: &[],
            host_instructions: tools::RECORD_INSTRUCTIONS,
            cwd: Path::new("/fixture"),
        }),
        input: opening,
        tools: full_catalog(),
        effort: Some("low".into()),
        thread: Some(THREAD_ID.into()),
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let mut cached = 0;
    for round in 0..2 {
        let call = live_stream(&client, &request).await?;
        cached += call.usage.cached_input_tokens;
        persist(&mut store, &call.items)?;
        persist(&mut store, &fixture_outputs(&call)?)?;
        drop(store);
        store = Store::open(root.path())?;
        request.input = store.history(THREAD_ID)?.active;
        if round == 1 {
            let plan = compaction::requested_plan(
                &request.input,
                request.input.len(),
                &Budget {
                    window: 1_048_576,
                    threshold: 0.8,
                    reserved_output_tokens: 20_000,
                    keep_tokens: 1,
                    keep_messages: 1,
                    max_trigger_tokens: None,
                },
            )
            .context("fixture history must be large enough to compact")?;
            let tail = request.input[plan.split..].to_vec();
            ensure!(
                tail.iter().any(|item| matches!(item, Item::Reasoning(_))),
                "recent reasoning must survive compaction"
            );
            let Summary::Local(mut compacted) = plan.summary else {
                anyhow::bail!("fixture tool bulk must compact locally");
            };
            assert!(
                !compacted
                    .iter()
                    .any(|item| matches!(item, Item::Reasoning(_)))
            );
            compacted.extend(tail.clone());
            store.event(&json!({"threadId":THREAD_ID, "kind":"compaction", "items":compacted}))?;
            drop(store);
            store = Store::open(root.path())?;
            request.input = store.history(THREAD_ID)?.active;
            assert!(request.input.ends_with(&tail));
        }
        let reply = live_stream(&client, &request).await?;
        cached += reply.usage.cached_input_tokens;
        ensure!(
            reply
                .items
                .iter()
                .any(|item| item.assistant_text().is_some_and(|text| !text.is_empty())),
            "Meta must answer after the fixture tool result"
        );
        ensure!(
            !reply
                .items
                .iter()
                .any(|item| matches!(item, Item::FunctionCall(_))),
            "fixture requires one tool call per turn"
        );
        persist(&mut store, &reply.items)?;
        if round == 0 {
            persist(
                &mut store,
                &[Item::user_text(
                    "Read /fixture/sample.txt once again with read_file, then briefly describe the result. No other tools.",
                )],
            )?;
            request.input = store.history(THREAD_ID)?.active;
        }
    }
    ensure!(
        cached > 0,
        "Meta reported no cached input tokens across four full-catalog calls"
    );
    eprintln!(
        "Meta native acceptance passed: {} tools, four calls, {cached} cached input tokens, SQLite reopen and compaction replay",
        request.tools.len()
    );
    Ok(())
}
