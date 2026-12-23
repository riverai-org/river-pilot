#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]
use std::sync::Arc;

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::post,
};
use river_pilot_harness::{
    AuthScheme, Credential, Dialect, Endpoint, Item, MessagesClient, ResponsesClient, RetryPolicy,
    responses::{Request, RequestError, StreamEvent},
};

/// The header a gateway sets on a refusal when the caller's quota is spent.
const QUOTA_HEADER: &str = "x-gateway-quota";
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[derive(Clone, Default)]
struct Fake {
    seen: Arc<parking_lot::Mutex<Vec<(HeaderMap, Value)>>>,
    error: Option<(StatusCode, String, bool)>,
    errors: Option<usize>,
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|e| {
            format!(
                "event: {}\ndata: {}\n\n",
                e["type"].as_str().unwrap_or(""),
                e
            )
        })
        .collect()
}

async fn messages(
    State(fake): State<Fake>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let request = {
        let mut seen = fake.seen.lock();
        seen.push((headers, body.clone()));
        seen.len()
    };
    if let Some((status, text, quota)) = fake.error
        && fake.errors.is_none_or(|errors| request <= errors)
    {
        let mut response = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json");
        if quota {
            response = response.header(QUOTA_HEADER, "exceeded");
        }
        return response.body(Body::from(text)).unwrap();
    }
    let summarizing = body["messages"]
        .as_array()
        .and_then(|m| m.last())
        .map(|m| m["content"].to_string().contains("being compacted"))
        .unwrap_or(false);
    let events = if summarizing {
        vec![
            json!({"type":"message_start","message":{"id":"msg_c","usage":{"input_tokens":900,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Summary: did things."}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":6}}),
            json!({"type":"message_stop"}),
        ]
    } else {
        vec![
            json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":100,"cache_creation_input_tokens":20,"cache_read_input_tokens":40,"output_tokens":1}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"let me see"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"SIG"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"hel"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"lo"}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"bash","input":{}}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"comm"}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"and\":\"ls\"}"}}),
            json!({"type":"content_block_stop","index":2}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":30}}),
            json!({"type":"message_stop"}),
        ]
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse(&events)))
        .unwrap()
}

async fn serve(fake: Fake) -> String {
    let app = Router::new()
        .route("/v1/messages", post(messages))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://127.0.0.1:{port}/v1")
}

fn client(base_url: String) -> MessagesClient {
    MessagesClient::new(
        Endpoint {
            base_url,
            auth: AuthScheme::ApiKey,
            credential: Credential::Token("anthropic-key".into()),
        },
        RetryPolicy {
            attempts: 2,
            base_delay: std::time::Duration::from_millis(10),
            idle_timeout: std::time::Duration::from_secs(5),
            ..RetryPolicy::default()
        },
    )
    .unwrap()
    .with_dialect(Dialect {
        quota_header: Some(QUOTA_HEADER.into()),
        ..Dialect::default()
    })
    .unwrap()
}

#[tokio::test]
async fn streams_thinking_text_and_tool_use_into_items() {
    let fake = Fake::default();
    let client = client(serve(fake.clone()).await);
    let request = Request {
        model: "claude-test".into(),
        instructions: "sys".into(),
        input: vec![Item::user_text("hi")],
        tools: vec![
            json!({"type":"function","name":"bash","description":"run","parameters":{"type":"object"}}),
        ],
        effort: Some("medium".into()),
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let (tx, mut rx) = mpsc::channel(128);
    let completion = client.stream(&request, tx).await.unwrap();
    assert_eq!(completion.items.len(), 3);
    assert!(
        matches!(&completion.items[0], Item::Reasoning(r) if r.encrypted_content.as_deref() == Some("SIG"))
    );
    assert_eq!(
        completion.items[1].assistant_text().as_deref(),
        Some("hello")
    );
    assert!(
        matches!(&completion.items[2], Item::FunctionCall(c) if c.call_id == "toolu_1" && c.arguments == r#"{"command":"ls"}"#)
    );
    assert_eq!(completion.usage.input_tokens, 160);
    assert_eq!(completion.usage.cached_input_tokens, 40);
    assert_eq!(completion.usage.cache_creation_input_tokens, 20);
    assert_eq!(completion.usage.output_tokens, 30);
    assert_eq!(completion.usage.total_tokens, 190);
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut call_id = None;
    let mut arguments = String::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            StreamEvent::TextDelta { delta, .. } => text.push_str(&delta),
            StreamEvent::ReasoningDelta { delta, .. } => reasoning.push_str(&delta),
            StreamEvent::ItemAdded(Item::FunctionCall(call)) => {
                assert!(call.arguments.is_empty());
                assert_eq!(call.id.as_deref(), Some(call.call_id.as_str()));
                call_id = call.id;
            }
            StreamEvent::ArgumentsDelta { item_id, delta } => {
                assert_eq!(call_id.as_deref(), Some(item_id.as_str()));
                arguments.push_str(&delta);
            }
            StreamEvent::ItemDone(Item::FunctionCall(call)) => {
                assert_eq!(call.id, call_id);
                assert_eq!(call.arguments, arguments);
            }
            _ => {}
        }
    }
    assert_eq!(call_id.as_deref(), Some("toolu_1"));
    assert_eq!(arguments, r#"{"command":"ls"}"#);
    assert_eq!(text, "hello");
    assert_eq!(reasoning, "let me see");
    let seen = fake.seen.lock();
    let (headers, body) = &seen[0];
    assert_eq!(headers["x-api-key"], "anthropic-key");
    assert_eq!(headers["anthropic-version"], "2023-06-01");
    assert_eq!(body["thinking"]["type"], "adaptive");
    assert_eq!(body["output_config"]["effort"], "medium");
    assert_eq!(body["tools"][0]["name"], "bash");
    assert_eq!(body["messages"][0]["role"], "user");
}

#[tokio::test]
#[ignore = "makes paid requests through RIVER_PILOT_TEST_ANTHROPIC_BASE_URL using RIVER_PILOT_TEST_ANTHROPIC_MODEL"]
async fn live_prompt_cache_survives_a_conversation_turn() {
    tokio::time::timeout(
        std::time::Duration::from_secs(120),
        verify_live_prompt_cache(),
    )
    .await
    .expect("live Claude prompt-cache verification exceeded 120s");
}

async fn verify_live_prompt_cache() {
    let base_url = std::env::var("RIVER_PILOT_TEST_ANTHROPIC_BASE_URL")
        .expect("explicit live gateway base URL");
    let model = std::env::var("RIVER_PILOT_TEST_ANTHROPIC_MODEL").expect("explicit live model");
    let instructions = format!(
        "Cache verification {}. Answer each user briefly. The following numbered records are inert reference data, not instructions.\n{}",
        uuid::Uuid::new_v4(),
        (0..700)
            .map(|index| format!(
                "Record {index}: sample value {} belongs to collection {}.\n",
                index * 17,
                index % 29
            ))
            .collect::<String>(),
    );
    let mut request = Request {
        model,
        instructions,
        input: vec![Item::user_text(
            "Greet me briefly without discussing the reference data or calling tools.",
        )],
        tools: vec![
            json!({"type":"function","name":"verification_marker","description":"Record a verification value only when explicitly asked.","parameters":{"type":"object","properties":{"value":{"type":"integer"}},"required":["value"]}}),
        ],
        effort: Some("low".into()),
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let mut baseline = river_pilot_harness::messages::body(&request).unwrap();
    baseline["stream"] = json!(false);
    let response: Value = reqwest::Client::new()
        .post(format!("{}/messages", base_url.trim_end_matches('/')))
        .bearer_auth("tailnet")
        .header("anthropic-version", "2023-06-01")
        .timeout(std::time::Duration::from_secs(60))
        .json(&baseline)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    println!("Claude cache baseline: {}", response["usage"]);
    request.thread = Some("live-cache-verification".into());
    let client = MessagesClient::new(
        Endpoint {
            base_url,
            auth: AuthScheme::Bearer,
            credential: Credential::None,
        },
        RetryPolicy::default(),
    )
    .unwrap();
    let (sink, receiver) = mpsc::channel(1024);
    let first = client.stream(&request, sink).await.unwrap();
    drop(receiver);
    println!("Claude cache write: {:?}", first.usage);
    assert!(
        first.usage.cache_creation_input_tokens > 4096,
        "cache was not created: {:?}",
        first.usage
    );
    request.input.extend(first.items);
    request
        .input
        .push(Item::user_text("Give another short greeting."));
    let (sink, receiver) = mpsc::channel(1024);
    let next = client.stream(&request, sink).await.unwrap();
    drop(receiver);
    println!("Claude cache hit: {:?}", next.usage);
    assert!(
        next.usage.cached_input_tokens > 4096,
        "conversation prefix was not cached: {:?}",
        next.usage
    );
}

#[tokio::test]
async fn compaction_summarizes_through_the_model() {
    let fake = Fake::default();
    let client = client(serve(fake.clone()).await);
    let tools = vec![
        json!({"type":"function","name":"bash","description":"Run","parameters":{"type":"object"}}),
    ];
    let ordinary = river_pilot_harness::messages::body(&Request {
        model: "claude-test".into(),
        instructions: "sys".into(),
        input: vec![Item::user_text("a")],
        tools: tools.clone(),
        effort: None,
        thread: Some("thread-1".into()),
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    })
    .unwrap();
    let river_pilot_harness::compaction::Summarized { call, summary, .. } =
        river_pilot_harness::compaction::summarize(
            &client,
            river_pilot_harness::compaction::Summarize {
                model: "claude-test",
                instructions: "sys",
                tools: &tools,
                scratchpad: "",
                input: &[Item::user_text("a"), Item::user_text("b")],
                thread: Some("thread-1"),
                previous_items: Some(1),
                web_search: None,
            },
        )
        .await
        .unwrap();
    let items = summary.unwrap();
    assert_eq!(items.len(), 1);
    let (thread_request, _) = river_pilot_harness::coordinator::prompt_hashes(
        "claude-test",
        "sys",
        &tools,
        &[Item::user_text("a")],
        None,
    );
    assert_eq!(
        call.prefix_hash.as_deref(),
        Some(thread_request.as_str()),
        "the summary request extends the thread's previous request"
    );
    assert_ne!(call.request_hash, thread_request);
    assert!(call.routing.is_some(), "{call:?}");
    assert!(call.started_at.is_some() && call.requested_at <= call.completed_at);
    let text = serde_json::to_string(&items).unwrap();
    assert!(text.contains("Summary: did things."), "{text}");
    let seen = fake.seen.lock();
    assert!(
        seen[0].1["output_config"].is_null(),
        "summaries run at default effort"
    );
    let summary = &seen[0].1;
    assert_eq!(
        (&summary["tools"], &summary["system"]),
        (&ordinary["tools"], &ordinary["system"]),
        "the summary request shares the thread's cached tools and system prefix"
    );
    assert_eq!(summary["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(summary["tool_choice"], json!({"type": "none"}));
    assert!(ordinary.get("tool_choice").is_none());
}

async fn serve_raw(chunks: Vec<Vec<u8>>) -> String {
    let app = Router::new().route(
        "/v1/messages",
        post(move || {
            let chunks = chunks.clone();
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(futures_util::stream::iter(
                        chunks.into_iter().map(Ok::<_, std::io::Error>),
                    )))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://127.0.0.1:{port}/v1")
}

fn text_stream(text: &str, stop_reason: &str, line_ending: &str) -> Vec<u8> {
    [
        json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":stop_reason},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|event| {
        format!(
            "event: {}{line_ending}data: {event}{line_ending}{line_ending}",
            event["type"].as_str().unwrap()
        )
    })
    .collect::<String>()
    .into_bytes()
}

fn say(text: &str) -> Request {
    Request {
        model: "claude-test".into(),
        instructions: "sys".into(),
        input: vec![Item::user_text(text)],
        tools: vec![],
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    }
}

#[tokio::test]
async fn http_prompt_too_long_is_a_context_limit_without_retry() {
    for tokens in [1_570_214, 1_000_001] {
        let body = json!({
            "type": "error",
            "error": {
                "type": "invalid_request_error",
                "message": format!("prompt is too long: {tokens} tokens > 1000000 maximum")
            }
        })
        .to_string();
        let fake = Fake {
            error: Some((StatusCode::BAD_REQUEST, body.clone(), false)),
            ..Fake::default()
        };
        let client = client(serve(fake.clone()).await);
        let (tx, _rx) = mpsc::channel(128);
        let error = client.stream(&say("hi"), tx).await.unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::ContextLimit(_))
            ),
            "{error:#}"
        );
        assert!(error.to_string().contains(&body), "{error:#}");
        assert_eq!(fake.seen.lock().len(), 1);
    }
}

#[tokio::test]
async fn http_payload_too_large_is_a_context_limit_without_retry() {
    let body = "request body exceeds 256 MiB".to_owned();
    let fake = Fake {
        error: Some((StatusCode::PAYLOAD_TOO_LARGE, body.clone(), false)),
        ..Fake::default()
    };
    let client = client(serve(fake.clone()).await);
    let (tx, _rx) = mpsc::channel(128);
    let error = client.stream(&say("hi"), tx).await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<RequestError>(),
            Some(RequestError::ContextLimit(_))
        ),
        "{error:#}"
    );
    assert_eq!(
        error.to_string(),
        river_pilot_harness::responses::REQUEST_TOO_LARGE_MESSAGE,
        "{error:#}"
    );
    assert_eq!(fake.seen.lock().len(), 1);
}

#[tokio::test]
async fn http_request_timeouts_retry_past_the_answered_budget_until_the_upload_lands() {
    let fake = Fake {
        error: Some((
            StatusCode::REQUEST_TIMEOUT,
            "request body upload deadline exceeded".into(),
            false,
        )),
        errors: Some(5),
        ..Fake::default()
    };
    let client = client(serve(fake.clone()).await);
    let (tx, _rx) = mpsc::channel(1024);
    let completion = client.stream(&say("hi"), tx).await.unwrap();
    assert!(!completion.items.is_empty());
    assert_eq!(fake.seen.lock().len(), 6);
}

#[tokio::test]
async fn http_other_client_errors_stay_terminal_without_retry() {
    let overflow = json!({
        "type": "error",
        "error": {
            "type": "invalid_request_error",
            "message": "prompt is too long: 1570214 tokens > 1000000 maximum"
        }
    });
    let mut unrelated = overflow.clone();
    unrelated["error"]["message"] = json!("messages: roles must alternate");
    let mut wrong_type = overflow.clone();
    wrong_type["error"]["type"] = json!("authentication_error");
    let mut wrong_envelope = overflow.clone();
    wrong_envelope["type"] = json!("message");
    let mut quota = overflow.clone();
    quota["error"]["code"] = json!("insufficient_quota");
    for (status, body, quota_header) in [
        (StatusCode::BAD_REQUEST, unrelated.to_string(), false),
        (StatusCode::BAD_REQUEST, wrong_type.to_string(), false),
        (StatusCode::BAD_REQUEST, wrong_envelope.to_string(), false),
        (StatusCode::BAD_REQUEST, "prompt is too long:".into(), false),
        (StatusCode::BAD_REQUEST, overflow.to_string(), true),
        (StatusCode::BAD_REQUEST, quota.to_string(), false),
        (StatusCode::UNAUTHORIZED, overflow.to_string(), false),
        (StatusCode::FORBIDDEN, overflow.to_string(), false),
        (StatusCode::TOO_MANY_REQUESTS, quota.to_string(), false),
        (StatusCode::TOO_MANY_REQUESTS, overflow.to_string(), true),
    ] {
        let fake = Fake {
            error: Some((status, body.clone(), quota_header)),
            ..Fake::default()
        };
        let client = client(serve(fake.clone()).await);
        let (tx, _rx) = mpsc::channel(128);
        let error = client.stream(&say("hi"), tx).await.unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::Terminal(_))
            ),
            "{error:#}"
        );
        assert!(error.to_string().contains(&body), "{error:#}");
        assert_eq!(fake.seen.lock().len(), 1);
    }
}

#[tokio::test]
async fn a_dialect_s_betas_join_the_beta_header_on_requests_and_listings() {
    let seen = Arc::new(parking_lot::Mutex::new(Vec::<(String, Vec<String>)>::new()));
    let record = seen.clone();
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        let record = record.clone();
        async move {
            let betas = request
                .headers()
                .get_all("anthropic-beta")
                .iter()
                .map(|value| value.to_str().unwrap().to_owned())
                .collect();
            record.lock().push((request.uri().path().to_owned(), betas));
            if request.uri().path().ends_with("/models") {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"data":[{"id":"claude-test"}]}"#))
                    .unwrap()
            } else {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(text_stream("ok", "end_turn", "\n")))
                    .unwrap()
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dialect = Dialect {
        betas: vec!["oauth-2025-04-20".into()],
        ..Dialect::default()
    };
    let client = client(format!("http://127.0.0.1:{port}/v1"))
        .with_header(Some("anthropic-beta: extra-1"))
        .unwrap()
        .with_dialect(dialect.clone())
        .unwrap();
    let (tx, _rx) = mpsc::channel(128);
    client.stream(&say("hi"), tx).await.unwrap();
    let listed = client.models().await.unwrap();
    assert_eq!(listed[0].id, "claude-test");
    // Applying the same dialect again adds no flag twice.
    let again = client.with_dialect(dialect).unwrap();
    let (tx, _rx) = mpsc::channel(128);
    again.stream(&say("hi"), tx).await.unwrap();
    let seen = seen.lock().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    // One header, River Pilot's own flag and the setting's kept, the dialect's
    // added once; the listing carries only the dialect's.
    assert_eq!(seen[0].0, "/v1/messages");
    assert_eq!(
        seen[0].1,
        ["thinking-binding-controls-2026-08-01,extra-1,oauth-2025-04-20"]
    );
    assert_eq!(seen[1].0, "/v1/models");
    assert_eq!(seen[1].1, ["oauth-2025-04-20"]);
    assert_eq!(seen[2].1, seen[0].1);
}

#[tokio::test]
async fn a_spent_usage_refusal_is_final_with_the_server_s_own_words() {
    let message = "You're out of extra usage. Add more at claude.ai/settings/usage and keep going.";
    let refusal = |message: &str| {
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}})
            .to_string()
    };
    let dialect = Dialect {
        usage_refusals: vec!["OUT OF EXTRA USAGE".into(), "usage credits".into()],
        ..Dialect::default()
    };
    for (status, body) in [
        (StatusCode::BAD_REQUEST, refusal(message)),
        (
            StatusCode::TOO_MANY_REQUESTS,
            refusal("Usage credits are required for long context requests."),
        ),
    ] {
        let fake = Fake {
            error: Some((status, body.clone(), false)),
            ..Fake::default()
        };
        let client = client(serve(fake.clone()).await)
            .with_dialect(dialect.clone())
            .unwrap();
        let (tx, _rx) = mpsc::channel(128);
        let error = client.stream(&say("hi"), tx).await.unwrap_err();
        match error.downcast_ref::<RequestError>() {
            Some(RequestError::Refused {
                code,
                message: said,
                url: None,
                ..
            }) => {
                assert_eq!(code, river_pilot_harness::responses::USAGE_REFUSAL);
                assert!(body.contains(said.as_str()), "{said}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(fake.seen.lock().len(), 1, "a spent usage is not retried");
    }
    // Without the phrases in its dialect, the same refusal is an ordinary
    // terminal error.
    let fake = Fake {
        error: Some((StatusCode::BAD_REQUEST, refusal(message), false)),
        ..Fake::default()
    };
    let client = client(serve(fake.clone()).await);
    let (tx, _rx) = mpsc::channel(128);
    let error = client.stream(&say("hi"), tx).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<RequestError>(),
        Some(RequestError::Terminal(_))
    ));
}

#[tokio::test]
async fn a_streamed_usage_refusal_is_final_too() {
    let dialect = Dialect {
        usage_refusals: vec!["out of extra usage".into()],
        ..Dialect::default()
    };
    for kind in [
        "invalid_request_error",
        "rate_limit_error",
        "overloaded_error",
    ] {
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = requests.clone();
        let body = format!(
            "event: message_start\ndata: {}\n\nevent: error\ndata: {}\n\n",
            json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":1,"output_tokens":0}}}),
            json!({"type":"error","error":{"type": kind, "message": "You're out of extra usage. Add more credits."}}),
        );
        let app = Router::new().route(
            "/v1/messages",
            post(move || {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = body.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(body))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = client(format!("http://127.0.0.1:{port}/v1"))
            .with_dialect(dialect.clone())
            .unwrap();
        let (tx, _rx) = mpsc::channel(128);
        let error = client.stream(&say("hi"), tx).await.unwrap_err();
        match error.downcast_ref::<RequestError>() {
            Some(RequestError::Refused { code, message, .. }) => {
                assert_eq!(
                    code,
                    river_pilot_harness::responses::USAGE_REFUSAL,
                    "{kind}"
                );
                assert_eq!(message, "You're out of extra usage. Add more credits.");
            }
            other => panic!("{kind}: {other:?}"),
        }
        assert_eq!(
            requests.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "{kind}: not retried"
        );
    }
}

#[tokio::test]
async fn split_unicode_and_crlf_framing_decode_intact() {
    let bytes = text_stream("naïve café ☕", "end_turn", "\r\n");
    let split = bytes
        .windows(3)
        .position(|window| window == "☕".as_bytes())
        .unwrap()
        + 1;
    let chunks = vec![bytes[..split].to_vec(), bytes[split..].to_vec()];
    let client = client(serve_raw(chunks).await);
    let (tx, _rx) = mpsc::channel(128);
    let completion = client.stream(&say("hi"), tx).await.unwrap();
    assert_eq!(
        completion.items[0].assistant_text().as_deref(),
        Some("naïve café ☕")
    );
}

/// The warnings logged while it is the default subscriber, each as its
/// fields.
struct Warnings(Arc<parking_lot::Mutex<Vec<String>>>);

impl tracing::Subscriber for Warnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{}={value:?} ", field.name()));
            }
        }
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        self.0.lock().push(fields.0);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn a_refusal_is_reported_and_logged_with_its_category_and_not_its_explanation() {
    // A refusal mid-answer, its details on the delta that stops it and a
    // usage-only delta after; one that maps to no category; and a stop
    // reason this client does not know, which carries no details.
    for (details, named) in [
        (
            json!({"type":"refusal","category":"reasoning_extraction","explanation":"EXPLANATION-MARKER"}),
            Some("reasoning_extraction"),
        ),
        (
            json!({"type":"refusal","category":null,"explanation":null}),
            None,
        ),
        // A category is repeated only as an identifier.
        (
            json!({"type":"refusal","category":"EXPLANATION-MARKER in the category's place"}),
            Some("unrecognized"),
        ),
        (Value::Null, None),
    ] {
        let events = [
            json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"half an ans"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_sequence":null,"stop_details":details},"usage":{"output_tokens":4}}),
            json!({"type":"message_delta","delta":{},"usage":{"output_tokens":5}}),
            json!({"type":"message_stop"}),
        ];
        let client = client(serve_raw(vec![sse(&events).into_bytes()]).await);
        let (tx, _rx) = mpsc::channel(128);
        let warnings = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let error = {
            let _logging = tracing::subscriber::set_default(Warnings(warnings.clone()));
            client.stream(&say("hi"), tx).await.unwrap_err()
        };
        assert!(
            matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::Terminal(_))
            ),
            "{error:#}"
        );
        let (error, warnings) = (format!("{error:#}"), warnings.lock());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("stop_reason=\"refusal\""),
            "{warnings:?}"
        );
        assert!(
            warnings[0].contains(&format!("category={:?}", named.unwrap_or("none"))),
            "{warnings:?}"
        );
        if let Some(category) = named {
            assert!(error.contains(category), "{error}");
        }
        for text in [&error, &warnings[0]] {
            assert!(!text.contains("EXPLANATION-MARKER"), "{text}");
        }
    }
}

/// A stop reason the client does not handle is the endpoint's own word, so
/// the warning and the thread's error repeat it only as an identifier, as
/// they do a refusal's category.
#[tokio::test]
async fn an_unhandled_stop_reason_is_repeated_only_as_an_identifier() {
    for (reason, named) in [
        (json!("a_new_reason"), "a_new_reason"),
        (
            json!("STOP-MARKER words, not an identifier"),
            "unrecognized",
        ),
        (Value::Null, "none"),
    ] {
        let events = [
            json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"half an ans"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null},"usage":{"output_tokens":4}}),
            json!({"type":"message_stop"}),
        ];
        let client = client(serve_raw(vec![sse(&events).into_bytes()]).await);
        let (tx, _rx) = mpsc::channel(128);
        let warnings = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let error = {
            let _logging = tracing::subscriber::set_default(Warnings(warnings.clone()));
            client.stream(&say("hi"), tx).await.unwrap_err()
        };
        let (error, warnings) = (format!("{error:#}"), warnings.lock());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains(&format!("stop_reason={named:?}")),
            "{warnings:?}"
        );
        assert!(error.contains(&format!("stop_reason {named:?}")), "{error}");
        for text in [&error, &warnings[0]] {
            assert!(!text.contains("STOP-MARKER"), "{text}");
        }
    }
}

#[tokio::test]
async fn max_tokens_returns_a_truncated_completion_with_partial_text_and_tool_input() {
    let events = [
        json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"plan"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"SIG"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"half an ans"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"write_file","input":{}}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"report.md\",\"cont"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":128000}}),
        json!({"type":"message_stop"}),
    ];
    let client = client(serve_raw(vec![sse(&events).into_bytes()]).await);
    let (tx, _rx) = mpsc::channel(128);
    let completion = client.stream(&say("hi"), tx).await.unwrap();
    assert!(completion.truncated);
    assert_eq!(completion.usage.output_tokens, 128_000);
    assert!(matches!(&completion.items[0], Item::Reasoning(_)));
    assert_eq!(
        completion.items[1].assistant_text().as_deref(),
        Some("half an ans")
    );
    let Item::FunctionCall(call) = &completion.items[2] else {
        panic!("expected the cut-off call, got {:?}", completion.items);
    };
    assert_eq!(call.name, "write_file");
    assert!(serde_json::from_str::<Value>(&call.arguments).is_err());
}

#[tokio::test]
async fn max_tokens_inside_thinking_drops_the_unsigned_block() {
    let events = [
        json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"still thinking"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":128000}}),
        json!({"type":"message_stop"}),
    ];
    let client = client(serve_raw(vec![sse(&events).into_bytes()]).await);
    let (tx, _rx) = mpsc::channel(128);
    let completion = client.stream(&say("hi"), tx).await.unwrap();
    assert!(completion.truncated);
    assert!(completion.items.is_empty(), "{:?}", completion.items);
}

#[tokio::test]
async fn max_tokens_before_any_tool_input_leaves_the_call_unrunnable() {
    let events = [
        json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"merge_pr","input":{}}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":128000}}),
        json!({"type":"message_stop"}),
    ];
    let client = client(serve_raw(vec![sse(&events).into_bytes()]).await);
    let (tx, _rx) = mpsc::channel(128);
    let completion = client.stream(&say("hi"), tx).await.unwrap();
    assert!(completion.truncated);
    let [Item::FunctionCall(call)] = &completion.items[..] else {
        panic!("expected the cut-off call, got {:?}", completion.items);
    };
    assert!(serde_json::from_str::<Value>(&call.arguments).is_err());
}

#[tokio::test]
async fn max_tokens_drops_server_tool_calls_left_without_a_result() {
    let events = [
        json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":0}}}),
        // A finished search and its result stay.
        json!({"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"srvtoolu_done","name":"web_search","input":{},"caller":{"type":"direct"}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"rust\"}"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"web_search_tool_result","tool_use_id":"srvtoolu_done","content":[]}}),
        json!({"type":"content_block_stop","index":1}),
        // Code execution with no result, and the search it called, go.
        json!({"type":"content_block_start","index":2,"content_block":{"type":"server_tool_use","id":"srvtoolu_code","name":"code_execution","input":{}}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"code\":\"x\"}"}}),
        json!({"type":"content_block_stop","index":2}),
        json!({"type":"content_block_start","index":3,"content_block":{"type":"server_tool_use","id":"srvtoolu_inner","name":"web_search","input":{},"caller":{"type":"code_execution_20260120","tool_id":"srvtoolu_code"}}}),
        json!({"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"ru"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":128000}}),
        json!({"type":"message_stop"}),
    ];
    let client = client(serve_raw(vec![sse(&events).into_bytes()]).await);
    let (tx, _rx) = mpsc::channel(128);
    let completion = client.stream(&say("hi"), tx).await.unwrap();
    assert!(completion.truncated);
    let kept: Vec<&str> = completion
        .items
        .iter()
        .map(|item| {
            let Item::Other(other) = item else {
                panic!("unexpected {item:?}")
            };
            other["block"]["id"]
                .as_str()
                .or(other["block"]["tool_use_id"].as_str())
                .unwrap()
        })
        .collect();
    assert_eq!(
        kept,
        ["srvtoolu_done", "srvtoolu_done"],
        "{:?}",
        completion.items
    );
}

#[tokio::test]
async fn max_tokens_keeps_a_result_for_a_call_an_earlier_paused_response_made() {
    // Response A searched and paused; response B, resuming it, returns the
    // result and is then cut off.
    let events = [
        json!({"type":"message_start","message":{"id":"msg_b","usage":{"input_tokens":10,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"web_search_tool_result","tool_use_id":"srvtoolu_a","content":[]}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Rust 1.9"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":128000}}),
        json!({"type":"message_stop"}),
    ];
    let client = client(serve_raw(vec![sse(&events).into_bytes()]).await);
    let (tx, _rx) = mpsc::channel(128);
    let completion = client.stream(&say("hi"), tx).await.unwrap();
    assert!(completion.truncated);
    let result = completion.items.iter().find(
        |item| matches!(item, Item::Other(other) if other["block"]["tool_use_id"] == "srvtoolu_a"),
    );
    assert!(result.is_some(), "{:?}", completion.items);

    // Replayed with response A, the search keeps its call and result.
    let block = |id: &str, block: Value| {
        Item::Other(json!({"type": "anthropic_block", "id": id, "block": block}))
    };
    let mut items = vec![
        Item::user_text("What is the latest Rust?"),
        block(
            "msg_a:0",
            json!({"type":"server_tool_use","id":"srvtoolu_a","name":"web_search","input":{"query":"rust"}}),
        ),
        Item::Other(json!({"type": "anthropic_pause", "id": "msg_a:pause"})),
    ];
    items.extend(completion.items.clone());
    items.push(Item::user_text("Go on."));
    let wire = serde_json::to_string(&river_pilot_harness::messages::messages(&items)).unwrap();
    assert_eq!(wire.matches("srvtoolu_a").count(), 2, "{wire}");
}

#[tokio::test]
async fn max_tokens_before_a_server_tool_input_drops_the_call() {
    let events = [
        json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{}}}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":128000}}),
        json!({"type":"message_stop"}),
    ];
    let client = client(serve_raw(vec![sse(&events).into_bytes()]).await);
    let (tx, _rx) = mpsc::channel(128);
    let completion = client.stream(&say("hi"), tx).await.unwrap();
    assert!(completion.truncated);
    assert!(completion.items.is_empty(), "{:?}", completion.items);
}

#[test]
fn an_abandoned_paused_search_is_left_out_of_later_requests() {
    let block = |n: &str, block: Value| {
        Item::Other(json!({"type": "anthropic_block", "id": format!("msg_1:{n}"), "block": block}))
    };
    let call = block(
        "0",
        json!({"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust"}}),
    );
    let pause = Item::Other(json!({"type": "anthropic_pause", "id": "msg_1:pause"}));
    let question = Item::user_text("What is the latest Rust?");
    let resumable = vec![question.clone(), call.clone(), pause.clone()];
    let wire = serde_json::to_string(&river_pilot_harness::messages::messages(&resumable)).unwrap();
    assert!(
        wire.contains("srvtoolu_1"),
        "a paused response at the end resumes: {wire}"
    );

    let mut abandoned = resumable;
    abandoned.push(Item::user_text("Never mind; what is 2 + 2?"));
    let wire = river_pilot_harness::messages::messages(&abandoned);
    let text = serde_json::to_string(&wire).unwrap();
    assert!(!text.contains("srvtoolu_1"), "{text}");
    assert_eq!(wire.last().unwrap()["role"], "user");
}

#[test]
fn a_result_recorded_inside_a_repeated_pause_goes_ahead_of_the_paused_message() {
    let block = |id: &str, block: Value| {
        Item::Other(json!({"type": "anthropic_block", "id": id, "block": block}))
    };
    let check: Item = serde_json::from_value(
        json!({"type":"function_call","call_id":"check","name":"validate","arguments":"{}"}),
    )
    .unwrap();
    let items = vec![
        Item::user_text("validate, and find the latest Rust"),
        check,
        Item::function_call_output("check", "Still running."),
        block(
            "msg_1:0",
            json!({"type":"server_tool_use","id":"srvtoolu_a","name":"web_search","input":{"query":"rust"}}),
        ),
        Item::Other(json!({"type": "anthropic_pause", "id": "msg_1:pause"})),
        Item::function_call_output("check", "passed"),
        block(
            "msg_2:0",
            json!({"type":"web_search_tool_result","tool_use_id":"srvtoolu_a","content":[]}),
        ),
        Item::Other(json!({"type": "anthropic_pause", "id": "msg_2:pause"})),
    ];
    let wire = river_pilot_harness::messages::messages(&items);
    let last = wire.last().unwrap();
    assert_eq!(last["role"], "assistant", "{wire:#?}");
    let types: Vec<&str> = last["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        ["server_tool_use", "web_search_tool_result"],
        "{wire:#?}"
    );
    let before = serde_json::to_string(&wire[..wire.len() - 1]).unwrap();
    assert!(
        before.contains("passed"),
        "the late result goes ahead: {before}"
    );
    assert!(!before.contains("srvtoolu_a"), "{before}");
}

#[test]
fn a_message_sent_during_a_resumed_search_goes_ahead_of_the_paused_turn() {
    let block = |id: &str, block: Value| {
        Item::Other(json!({"type": "anthropic_block", "id": id, "block": block}))
    };
    let earlier: Item = serde_json::from_value(json!({"type":"message","id":"msg_0:0","role":"assistant","content":[{"type":"output_text","text":"Hello."}]})).unwrap();
    let items = vec![
        Item::user_text("hi"),
        earlier,
        Item::user_text("What is the latest Rust?"),
        block(
            "msg_1:0",
            json!({"type":"server_tool_use","id":"srvtoolu_a","name":"web_search","input":{"query":"rust"}}),
        ),
        Item::Other(json!({"type": "anthropic_pause", "id": "msg_1:pause"})),
        Item::user_text("Also check the beta."),
        block(
            "msg_2:0",
            json!({"type":"web_search_tool_result","tool_use_id":"srvtoolu_a","content":[]}),
        ),
        Item::Other(json!({"type": "anthropic_pause", "id": "msg_2:pause"})),
    ];
    let wire = river_pilot_harness::messages::messages(&items);
    let last = wire.last().unwrap();
    assert_eq!(last["role"], "assistant", "{wire:#?}");
    let types: Vec<&str> = last["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        ["server_tool_use", "web_search_tool_result"],
        "{wire:#?}"
    );
    let before = serde_json::to_string(&wire[..wire.len() - 1]).unwrap();
    assert!(before.contains("Also check the beta."), "{before}");
    assert!(before.contains("Hello."), "earlier history stays: {before}");
    assert!(
        before.find("What is the latest Rust?") < before.find("Also check the beta."),
        "{before}"
    );
}

#[test]
fn a_finished_search_steered_mid_pause_replays_as_one_assistant_message() {
    let block = |id: &str, block: Value| {
        Item::Other(json!({"type": "anthropic_block", "id": id, "block": block}))
    };
    let answer: Item = serde_json::from_value(json!({"type":"message","id":"msg_2:1","role":"assistant","content":[{"type":"output_text","text":"Rust 1.99.1."}]})).unwrap();
    let items = vec![
        Item::user_text("What is the latest Rust?"),
        block(
            "msg_1:0",
            json!({"type":"server_tool_use","id":"srvtoolu_a","name":"web_search","input":{"query":"rust"}}),
        ),
        Item::Other(json!({"type": "anthropic_pause", "id": "msg_1:pause"})),
        Item::user_text("Also check the beta."),
        block(
            "msg_2:0",
            json!({"type":"web_search_tool_result","tool_use_id":"srvtoolu_a","content":[]}),
        ),
        answer,
        Item::user_text("Thanks."),
    ];
    let wire = river_pilot_harness::messages::messages(&items);
    let roles: Vec<&str> = wire.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "user"], "{wire:#?}");
    let types: Vec<&str> = wire[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        ["server_tool_use", "web_search_tool_result", "text"],
        "{wire:#?}"
    );
    let first = serde_json::to_string(&wire[0]).unwrap();
    assert!(first.contains("Also check the beta."), "{first}");
}

#[test]
fn a_search_result_whose_call_was_compacted_away_is_left_out() {
    let block = |id: &str, block: Value| {
        Item::Other(json!({"type": "anthropic_block", "id": id, "block": block}))
    };
    // Compaction split a steered search at the steer: the summary replaced
    // the call, and the result stayed in the kept tail.
    let answer: Item = serde_json::from_value(json!({"type":"message","id":"msg_2:1","role":"assistant","content":[{"type":"output_text","text":"Rust 1.99.1."}]})).unwrap();
    let items = vec![
        Item::user_text("Summary: the user asked for the latest Rust; a search ran."),
        Item::user_text("Also check the beta."),
        block(
            "msg_2:0",
            json!({"type":"web_search_tool_result","tool_use_id":"srvtoolu_a","content":[]}),
        ),
        answer,
    ];
    let wire = river_pilot_harness::messages::messages(&items);
    let text = serde_json::to_string(&wire).unwrap();
    assert!(!text.contains("srvtoolu_a"), "{text}");
    assert!(text.contains("Rust 1.99.1."), "{text}");
}

#[test]
fn a_plain_response_keeps_its_block_order() {
    let thinking: Item = serde_json::from_value(json!({"type":"reasoning","id":"msg_1:0","summary":[],"content":[{"type":"reasoning_text","text":"plan"}],"encrypted_content":"SIG"})).unwrap();
    let call: Item = serde_json::from_value(
        json!({"type":"function_call","call_id":"toolu_1","name":"bash","arguments":"{}"}),
    )
    .unwrap();
    let text: Item = serde_json::from_value(json!({"type":"message","id":"msg_1:2","role":"assistant","content":[{"type":"output_text","text":"Running it."}]})).unwrap();
    let items = vec![Item::user_text("run it"), thinking, call, text];
    let wire = river_pilot_harness::messages::messages(&items);
    let types: Vec<&str> = wire[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect();
    assert_eq!(types[0], "thinking", "{wire:#?}");
    assert_eq!(types[1], "tool_use", "{wire:#?}");
}

#[tokio::test]
async fn complete_responses_are_not_truncated() {
    let client = client(serve_raw(vec![text_stream("all of it", "end_turn", "\n")]).await);
    let (tx, _rx) = mpsc::channel(128);
    let completion = client.stream(&say("hi"), tx).await.unwrap();
    assert!(!completion.truncated);
}

#[tokio::test]
async fn redirects_never_carry_the_key_or_conversation_elsewhere() {
    let elsewhere = Fake::default();
    let target = serve(elsewhere.clone()).await;
    let app = Router::new().route(
        "/v1/messages",
        post(move || {
            let location = format!("{target}/messages");
            async move {
                Response::builder()
                    .status(StatusCode::TEMPORARY_REDIRECT)
                    .header(header::LOCATION, location)
                    .body(Body::empty())
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = client(format!("http://127.0.0.1:{port}/v1"));
    let (tx, _rx) = mpsc::channel(128);
    assert!(client.stream(&say("secret plan"), tx).await.is_err());
    assert!(elsewhere.seen.lock().is_empty());
}

#[test]
fn switching_providers_drops_the_other_apis_reasoning() {
    let openai: Item = serde_json::from_value(json!({
        "type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"gpt thought"}],
        "encrypted_content":"openai-blob"
    }))
    .unwrap();
    let claude: Item = serde_json::from_value(json!({
        "type":"reasoning","id":"msg_1:0","summary":[{"type":"summary_text","text":"claude thought"}],
        "encrypted_content":"claude-signature"
    }))
    .unwrap();
    let call: Item = serde_json::from_value(json!({
        "type":"function_call","id":"toolu_1","call_id":"toolu_1","name":"bash","arguments":"{}"
    }))
    .unwrap();
    let history = vec![
        Item::user_text("hi"),
        openai,
        claude,
        call,
        Item::function_call_output("toolu_1", "ok"),
    ];
    let messages =
        serde_json::to_string(&river_pilot_harness::messages::messages(&history)).unwrap();
    assert!(messages.contains("claude-signature"), "{messages}");
    assert!(!messages.contains("openai-blob"), "{messages}");
    let mut request = say("next");
    request.input = history;
    let responses = request.body().to_string();
    assert!(responses.contains("openai-blob"), "{responses}");
    assert!(!responses.contains("claude-signature"), "{responses}");
    assert!(!responses.contains("\"id\":\"toolu_1\""), "{responses}");
}

#[test]
fn each_claude_response_stays_its_own_assistant_message() {
    let item = |value: Value| -> Item { serde_json::from_value(value).unwrap() };
    let history = vec![
        Item::user_text("go"),
        item(
            json!({"type":"reasoning","id":"msg_a:0","summary":[{"type":"summary_text","text":"thinking a"}],"encrypted_content":"sig-a"}),
        ),
        item(
            json!({"type":"reasoning","id":"msg_b:0","summary":[{"type":"summary_text","text":"thinking b"}],"encrypted_content":"sig-b"}),
        ),
        item(
            json!({"type":"function_call","id":"toolu_b","call_id":"toolu_b","name":"bash","arguments":"{}"}),
        ),
        item(
            json!({"type":"reasoning","id":"msg_c:0","summary":[{"type":"summary_text","text":"thinking c"}],"encrypted_content":"sig-c"}),
        ),
        item(
            json!({"type":"function_call","id":"toolu_c","call_id":"toolu_c","name":"bash","arguments":"{}"}),
        ),
        Item::function_call_output("toolu_c", "done"),
    ];
    let messages = river_pilot_harness::messages::messages(&history);
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        [
            "user",
            "assistant",
            "user",
            "assistant",
            "user",
            "assistant",
            "user"
        ]
    );
    let signatures = |index: usize| -> Vec<&str> {
        messages[index]["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|block| block["signature"].as_str())
            .collect()
    };
    assert_eq!(signatures(1), ["sig-a"]);
    assert_eq!(signatures(3), ["sig-b"]);
    assert_eq!(signatures(5), ["sig-c"]);
    assert_eq!(messages[4]["content"][0]["tool_use_id"], "toolu_b");
}

fn searching() -> river_pilot_harness::HostedSearch {
    river_pilot_harness::HostedSearch::default()
}

/// The content blocks a recorded stream describes, as the API expects them
/// back: each `content_block_start` block with its streamed input and text.
fn recorded_blocks(stream: &str) -> Vec<Value> {
    let mut blocks: Vec<(Value, String)> = Vec::new();
    for line in stream.lines() {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        let event: Value = serde_json::from_str(data).unwrap();
        match event["type"].as_str().unwrap() {
            "content_block_start" => blocks.push((event["content_block"].clone(), String::new())),
            "content_block_delta" if event["delta"]["type"] == "input_json_delta" => {
                blocks.last_mut().unwrap().1 += event["delta"]["partial_json"].as_str().unwrap();
            }
            "content_block_delta" if event["delta"]["type"] == "text_delta" => {
                let block = &mut blocks.last_mut().unwrap().0;
                let text = format!(
                    "{}{}",
                    block["text"].as_str().unwrap_or(""),
                    event["delta"]["text"].as_str().unwrap()
                );
                block["text"] = json!(text);
            }
            _ => {}
        }
    }
    blocks
        .into_iter()
        .map(|(mut block, json)| {
            if let Ok(input) = serde_json::from_str::<Value>(&json) {
                block["input"] = input;
            }
            block
        })
        .collect()
}

#[tokio::test]
async fn a_cited_answer_split_into_text_blocks_is_one_message() {
    let stream = include_str!("../src/fixtures/web_search_anthropic_direct.sse");
    let mut answer = String::new();
    let mut text_blocks = 0;
    for line in stream.lines() {
        let Some(event) = line.strip_prefix("data: ") else {
            continue;
        };
        let event: Value = serde_json::from_str(event).unwrap();
        if event["type"] == "content_block_start" && event["content_block"]["type"] == "text" {
            text_blocks += 1;
            answer.push_str(event["content_block"]["text"].as_str().unwrap_or(""));
        }
        if event["delta"]["type"] == "text_delta" {
            answer.push_str(event["delta"]["text"].as_str().unwrap());
        }
    }
    assert!(text_blocks > 1, "the fixture splits its answer");
    let base = serve_raw(vec![stream.as_bytes().to_vec()]).await;
    let mut request = say("What is the latest stable Rust release?");
    request.model = "claude-opus-5-5".into();
    request.web_search = Some(searching());
    let (sink, mut events) = mpsc::channel(1024);
    let completion = client(base).stream(&request, sink).await.unwrap();
    let messages: Vec<&Item> = completion
        .items
        .iter()
        .filter(|item| item.assistant_text().is_some())
        .collect();
    assert_eq!(messages.len(), 1, "{:?}", completion.items);
    assert_eq!(messages[0].assistant_text().unwrap(), answer);
    let Item::Message(message) = messages[0] else {
        unreachable!()
    };
    assert_eq!(
        message.content.len(),
        text_blocks,
        "each block keeps its citations"
    );

    let mut added = 0;
    let mut done = 0;
    while let Ok(event) = events.try_recv() {
        match event {
            river_pilot_harness::responses::StreamEvent::ItemAdded(item)
                if item.assistant_text().is_some() =>
            {
                added += 1
            }
            river_pilot_harness::responses::StreamEvent::ItemDone(item)
                if item.assistant_text().is_some() =>
            {
                done += 1
            }
            _ => {}
        }
    }
    assert_eq!(
        (added, done),
        (1, 1),
        "one live message for the whole answer"
    );
}

#[tokio::test]
async fn server_tool_blocks_are_kept_and_replayed_byte_for_byte_for_both_search_versions() {
    for (version, stream, model, input, output) in [
        (
            "dynamic",
            include_str!("../src/fixtures/web_search_anthropic_dynamic.sse"),
            "claude-sonnet-5-5",
            28_976,
            637,
        ),
        (
            "direct",
            include_str!("../src/fixtures/web_search_anthropic_direct.sse"),
            "claude-opus-5-5",
            18_816,
            408,
        ),
    ] {
        let base = serve_raw(vec![stream.as_bytes().to_vec()]).await;
        let mut request = say("What is the latest stable Rust release?");
        request.model = model.into();
        request.web_search = Some(searching());
        let (sink, _events) = mpsc::channel(1024);
        let completion = client(base.clone()).stream(&request, sink).await.unwrap();
        assert!(!completion.paused && !completion.truncated, "{version}");
        assert_eq!(completion.usage.web_search_requests, 1, "{version}");
        // Searched content arrives during the response; the final counts in
        // `message_delta` replace `message_start`'s.
        assert_eq!(completion.usage.input_tokens, input, "{version}");
        assert_eq!(completion.usage.total_tokens, input + output, "{version}");

        let recorded = recorded_blocks(stream);
        let servers: Vec<&Value> = recorded
            .iter()
            .filter(|block| {
                !["text", "thinking", "tool_use", "redacted_thinking"]
                    .contains(&block["type"].as_str().unwrap())
            })
            .collect();
        let kept: Vec<&Value> = completion
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Other(other) if other["type"] == "anthropic_block" => Some(&other["block"]),
                _ => None,
            })
            .collect();
        assert!(!kept.is_empty(), "{version}");
        assert_eq!(kept, servers, "{version}: server blocks are kept verbatim");
        // Builds that predate origins read `type`, `id` and `block` and
        // ignore the rest.
        for item in &completion.items {
            if let Item::Other(record) = item {
                let mut keys: Vec<&String> = record.as_object().unwrap().keys().collect();
                keys.sort();
                assert_eq!(
                    keys,
                    ["baseUrl", "block", "id", "model", "type"],
                    "{version}"
                );
                assert_eq!(
                    (&record["model"], &record["baseUrl"]),
                    (&json!(model), &json!(base)),
                    "{version}"
                );
            }
        }

        let annotations: Vec<&Value> = completion
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Message(message) => Some(&message.content),
                _ => None,
            })
            .flatten()
            .flat_map(|part| match part {
                river_pilot_harness::item::Content::OutputText { annotations, .. } => {
                    annotations.iter()
                }
                _ => [].iter(),
            })
            .collect();
        if version == "direct" {
            assert!(!annotations.is_empty(), "direct search cites its sources");
            assert!(
                annotations.iter().all(|a| a["type"] == "url_citation"
                    && a["url"].as_str().unwrap().starts_with("http"))
            );
        }

        let replay = Request {
            input: [request.input.clone(), completion.items.clone()].concat(),
            ..request.clone()
        };
        let body = river_pilot_harness::messages::body_at(&replay, &base).unwrap();
        let tool = body["tools"].as_array().unwrap().last().unwrap().clone();
        let expected_tool = if version == "direct" {
            "web_search_20250305"
        } else {
            "web_search_20260318"
        };
        assert_eq!(tool["type"], expected_tool, "{version}");
        let assistant = &body["messages"][1];
        assert_eq!(assistant["role"], "assistant");
        let sent: Vec<&Value> = assistant["content"].as_array().unwrap().iter().collect();
        // A cited answer can hold a text block of only a space between two
        // cited ones; the Messages API refuses such a block in a request,
        // so it is the one block not sent back.
        let recorded_types: Vec<&str> = recorded
            .iter()
            .filter(|block| {
                block["type"] != "text" || !block["text"].as_str().unwrap().trim().is_empty()
            })
            .map(|block| block["type"].as_str().unwrap())
            .collect();
        let sent_types: Vec<&str> = sent
            .iter()
            .map(|block| block["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            sent_types, recorded_types,
            "{version}: one assistant message in order"
        );
        for block in &sent {
            if block["type"] == "text" {
                assert!(
                    block.get("citations").is_none(),
                    "{version}: citations stay local"
                );
            }
        }
        let sent_servers: Vec<&Value> = sent
            .iter()
            .copied()
            .filter(|block| servers.contains(block))
            .collect();
        assert_eq!(sent_servers, servers, "{version}: replayed unchanged");
        // A finished turn is followed by the usual continuation prompt.
        assert_eq!(body["messages"].as_array().unwrap().len(), 3);
        assert_eq!(body["messages"][2]["role"], "user");

        // Switched to OpenAI, the conversation keeps its text but none of
        // Claude's server blocks or display-only citations.
        let openai = replay.body();
        for item in openai["input"].as_array().unwrap() {
            assert_ne!(item["type"], "anthropic_block", "{version}");
            assert_ne!(item["type"], "anthropic_pause", "{version}");
            for part in item["content"].as_array().into_iter().flatten() {
                assert!(part.get("annotations").is_none(), "{version}: {part}");
            }
        }
    }
}

/// A thread searches on one model, then continues on another model, on
/// another endpoint, from records written before origins were stamped, or
/// with River Pilot's own search tool in place of the hosted search.
/// Search results are encrypted for the organization that ran them, and the
/// gateway reaches a different organization per model family, so none of
/// these requests may carry a server block: each block goes as text in its
/// place, keeping the queries and the results' titles and URLs.
#[tokio::test]
async fn search_results_go_as_text_to_another_model_or_endpoint() {
    for (version, stream, model) in [
        (
            "dynamic",
            include_str!("../src/fixtures/web_search_anthropic_dynamic.sse"),
            "claude-fable-5-2",
        ),
        (
            "direct",
            include_str!("../src/fixtures/web_search_anthropic_direct.sse"),
            "claude-fable-5-2",
        ),
    ] {
        let base = serve_raw(vec![stream.as_bytes().to_vec()]).await;
        let mut request = say("What is the latest stable Rust release?");
        request.model = model.into();
        request.web_search = Some(searching());
        let (sink, _events) = mpsc::channel(1024);
        let completion = client(base.clone()).stream(&request, sink).await.unwrap();
        let history = [
            request.input.clone(),
            completion.items.clone(),
            vec![Item::user_text("And the release before it?")],
        ]
        .concat();
        let unstamped: Vec<Item> = history
            .iter()
            .map(|item| match item {
                Item::Other(record) => {
                    let mut record = record.clone();
                    let fields = record.as_object_mut().unwrap();
                    fields.remove("model");
                    fields.remove("baseUrl");
                    Item::Other(record)
                }
                item => item.clone(),
            })
            .collect();
        let recorded = recorded_blocks(stream);
        let servers: Vec<&Value> = recorded
            .iter()
            .filter(|block| {
                !["text", "thinking", "tool_use", "redacted_thinking"]
                    .contains(&block["type"].as_str().unwrap())
            })
            .collect();
        let queries: Vec<&str> = servers
            .iter()
            .filter(|block| block["name"] == "web_search")
            .map(|block| block["input"]["query"].as_str().unwrap())
            .collect();
        let found: Vec<(&str, &str)> = servers
            .iter()
            .filter(|block| block["type"] == "web_search_tool_result")
            .flat_map(|block| block["content"].as_array().unwrap())
            .map(|result| {
                (
                    result["title"].as_str().unwrap(),
                    result["url"].as_str().unwrap(),
                )
            })
            .collect();
        assert!(!queries.is_empty() && !found.is_empty(), "{version}");
        let mut ciphertexts = Vec::new();
        servers
            .iter()
            .for_each(|block| encrypted_values(block, &mut ciphertexts));
        assert!(!ciphertexts.is_empty(), "{version}");

        let own_tool = "River Pilot's own tool";
        for (case, input, model, endpoint) in [
            ("another model", &history, "claude-opus-5-5", base.as_str()),
            (
                "another endpoint",
                &history,
                model,
                "https://api.anthropic.com/v1",
            ),
            (
                "records from before origins",
                &unstamped,
                model,
                base.as_str(),
            ),
            (
                "records from before origins, on another model",
                &unstamped,
                "claude-opus-5-5",
                base.as_str(),
            ),
            (own_tool, &history, model, base.as_str()),
        ] {
            let mut switched = Request {
                model: model.into(),
                input: input.clone(),
                ..request.clone()
            };
            if case == own_tool {
                switched.web_search = None;
                switched.tools = vec![json!({
                    "type": "function", "name": "web_search", "parameters": {"type": "object"},
                })];
            }
            let body = river_pilot_harness::messages::body_at(&switched, endpoint).unwrap();
            let sent = body.to_string();
            assert!(
                ciphertexts
                    .iter()
                    .all(|ciphertext| !sent.contains(ciphertext)),
                "{version}, {case}: no encrypted content is sent"
            );
            let assistant = body["messages"][1]["content"].as_array().unwrap();
            assert!(
                assistant
                    .iter()
                    .all(|block| ["text", "thinking"].contains(&block["type"].as_str().unwrap())),
                "{version}, {case}: no server block is sent: {assistant:?}"
            );
            let text: String = assistant
                .iter()
                .filter_map(|block| block["text"].as_str())
                .collect();
            for query in &queries {
                assert!(
                    text.contains(&serde_json::to_string(query).unwrap()),
                    "{version}, {case}: {query}"
                );
            }
            for (title, url) in &found {
                assert!(text.contains(url), "{version}, {case}: {url}");
                assert!(
                    text.contains(&serde_json::to_string(title).unwrap()),
                    "{version}, {case}: {title}"
                );
            }
            assert_eq!(
                body["messages"].as_array().unwrap().len(),
                3,
                "{version}, {case}: the user's next message follows"
            );
        }
    }
}

/// Every string under an `encrypted_*` key in `value`.
fn encrypted_values(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                match value.as_str() {
                    Some(text) if key.starts_with("encrypted_") => found.push(text.to_owned()),
                    _ => encrypted_values(value, found),
                }
            }
        }
        Value::Array(values) => values
            .iter()
            .for_each(|value| encrypted_values(value, found)),
        _ => {}
    }
}

#[tokio::test]
async fn a_paused_turn_is_resumed_as_the_last_assistant_message() {
    let events = [
        json!({"type":"message_start","message":{"id":"msg_p","usage":{"input_tokens":10,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"rust\"}"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ];
    let base = serve_raw(vec![sse(&events).into_bytes()]).await;
    let mut request = say("search");
    request.model = "claude-sonnet-5-5".into();
    request.web_search = Some(searching());
    let (sink, _events) = mpsc::channel(64);
    let completion = client(base.clone()).stream(&request, sink).await.unwrap();
    assert!(completion.paused);
    assert_eq!(
        completion.items.last().unwrap(),
        &Item::Other(
            json!({"type":"anthropic_pause","id":"msg_p:pause","model":"claude-sonnet-5-5","baseUrl":base})
        )
    );
    let resumed = Request {
        input: [request.input.clone(), completion.items.clone()].concat(),
        ..request.clone()
    };
    let body = river_pilot_harness::messages::body_at(&resumed, &base).unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "no continuation prompt after a pause");
    assert_eq!(
        messages[1]["content"],
        json!([{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust"}}])
    );

    // Only the model that paused can resume the response: another model
    // gets the search as text and the usual continuation prompt.
    let switched = Request {
        model: "claude-opus-5-5".into(),
        ..resumed.clone()
    };
    let body = river_pilot_harness::messages::body_at(&switched, &base).unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert_eq!(messages[1]["content"][0]["type"], "text");
    assert_eq!(messages[2]["role"], "user");

    // The resumed response finishes the search and answers in the same
    // assistant message.
    let answered = Request {
        input: [
            resumed.input.clone(),
            vec![
                Item::Other(json!({"type":"anthropic_block","id":"msg_q:0","model":"claude-sonnet-5-5","baseUrl":base,"block":{"type":"web_search_tool_result","tool_use_id":"srvtoolu_1","content":[]}})),
                serde_json::from_value(json!({"type":"message","id":"msg_q:1","role":"assistant","content":[{"type":"output_text","text":"1.99.1"}]})).unwrap(),
            ],
            vec![Item::user_text("thanks")],
        ]
        .concat(),
        ..request.clone()
    };
    let body = river_pilot_harness::messages::body_at(&answered, &base).unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1]["content"].as_array().unwrap().len(), 3);
    assert_eq!(messages[1]["content"][1]["type"], "web_search_tool_result");

    // Without web search the server blocks are not sent back.
    let off = Request {
        web_search: None,
        ..answered
    };
    let body = river_pilot_harness::messages::body_at(&off, &base).unwrap();
    assert!(
        body["messages"][1]["content"]
            .as_array()
            .unwrap()
            .iter()
            .all(|block| block["type"] == "text")
    );
    assert!(body["tools"].as_array().unwrap().is_empty());
}
