use std::{collections::VecDeque, sync::Arc};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::{
    auth::{AuthScheme, Credential, Endpoint},
    item::{FunctionCallOutputTag, ReasoningSource},
};

#[derive(Clone, Default)]
struct Server {
    replies: Arc<Mutex<VecDeque<(StatusCode, String)>>>,
    bodies: Arc<Mutex<Vec<Value>>>,
    authorizations: Arc<Mutex<Vec<String>>>,
}

async fn completions(
    State(server): State<Server>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    server.bodies.lock().push(body);
    server.authorizations.lock().push(
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
    );
    let (status, reply) = server
        .replies
        .lock()
        .pop_front()
        .unwrap_or((StatusCode::INTERNAL_SERVER_ERROR, "no reply".to_owned()));
    (status, [("content-type", "text/event-stream")], reply)
}

async fn models() -> impl IntoResponse {
    Json(json!({"object": "list", "data": [
        {"id": "local-a", "owned_by": "someone"},
        {"id": "local-b"},
    ]}))
}

async fn serve(replies: Vec<(StatusCode, String)>) -> (Endpoint, Server) {
    let server = Server {
        replies: Arc::new(Mutex::new(replies.into())),
        ..Server::default()
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(completions))
        .route("/v1/models", get(models))
        .with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (
        Endpoint {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            auth: AuthScheme::Bearer,
            credential: Credential::Token("chat-key".into()),
        },
        server,
    )
}

fn sse(chunks: &[Value]) -> String {
    let mut text: String = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect();
    text.push_str("data: [DONE]\n\n");
    text
}

fn request(input: Vec<Item>) -> Request {
    Request {
        model: "local-a".into(),
        instructions: "Be brief.".into(),
        input,
        tools: vec![json!({
            "type": "function",
            "name": "shell",
            "description": "Run a command",
            "parameters": {"type": "object", "properties": {}},
        })],
        effort: None,
        thread: Some("thread-1".into()),
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    }
}

fn call(id: &str) -> Item {
    Item::FunctionCall(FunctionCall {
        kind: FunctionCallTag::FunctionCall,
        call_id: id.into(),
        name: "shell".into(),
        arguments: r#"{"cmd":"ls"}"#.into(),
        native_step: None,
        id: Some(id.into()),
    })
}

fn output(id: &str, text: &str) -> Item {
    Item::FunctionCallOutput(crate::item::FunctionCallOutput {
        kind: FunctionCallOutputTag::FunctionCallOutput,
        call_id: id.into(),
        output: text.into(),
        is_error: false,
        capture: None,
        exit_code: None,
    })
}

fn assistant(text: &str) -> Item {
    Item::Message(Message {
        kind: MessageTag::Message,
        role: Role::Assistant,
        content: vec![Content::output_text(text)],
        phase: None,
        native_step: None,
        id: Some("m1".into()),
    })
}

fn reasoning(scope: &str, text: &str) -> Item {
    Item::Reasoning(Reasoning {
        kind: ReasoningTag::Reasoning,
        id: format!("r-{scope}"),
        summary: Vec::new(),
        content: vec![json!({"type": "reasoning_text", "text": text})],
        encrypted_content: None,
        native_step: None,
        source: Some(ReasoningSource::scope(scope)),
    })
}

fn router() -> Dialect {
    Dialect {
        open_router: true,
        reasoning_scope: "account".into(),
        chat_cache_key: true,
        ..Dialect::default()
    }
}

#[test]
fn open_router_attribution_follows_the_final_destination_and_respects_explicit_headers() {
    let client = |url: &str, dialect: Dialect| {
        ChatClient::new(
            Endpoint {
                base_url: url.into(),
                auth: AuthScheme::Bearer,
                credential: Credential::None,
            },
            RetryPolicy::default(),
        )
        .unwrap()
        .with_dialect(dialect)
    };
    let root = "https://openrouter.ai/api/v1";
    let request = |client: ChatClient| client.completion_request(&json!({})).build().unwrap();
    let attributed = request(client(root, router()));
    assert_eq!(
        attributed.url().as_str(),
        "https://openrouter.ai/api/v1/chat/completions"
    );
    assert_eq!(
        attributed.headers()["HTTP-Referer"],
        "https://github.com/riverai-org/river-pilot"
    );
    assert_eq!(attributed.headers()["X-OpenRouter-Title"], "River Pilot");
    assert_eq!(
        attributed.headers()["X-OpenRouter-Categories"],
        "programming-app,personal-agent"
    );
    let custom = request(
        client(root, router())
            .with_header_policy(crate::responses::HeaderPolicy {
                request_headers: vec![
                    ("HTTP-Referer".into(), "https://example.org".into()),
                    ("X-Title".into(), "Custom".into()),
                    ("X-Test".into(), "kept".into()),
                ],
                ..Default::default()
            })
            .unwrap(),
    );
    assert_eq!(custom.headers()["http-referer"], "https://example.org");
    assert_eq!(custom.headers()["x-test"], "kept");
    assert!(!custom.headers().contains_key("x-openrouter-title"));
    for other in [
        client(root, Dialect::default()),
        client("http://openrouter.ai/api/v1", router()),
        client("https://openrouter.ai.example.com/api/v1", router()),
        client("https://openrouter.ai@proxy.example/api/v1", router()),
        client("https://openrouter.ai:8443/api/v1", router()),
        client("https://openrouter.ai/api/proxy", router()),
    ] {
        let built = request(other);
        for name in [
            "http-referer",
            "x-openrouter-title",
            "x-openrouter-categories",
        ] {
            assert!(!built.headers().contains_key(name), "{}", built.url());
        }
    }
}

#[tokio::test]
async fn open_router_replays_structured_reasoning_once_with_the_parallel_calls_it_signed() {
    let mut req = request(vec![Item::user_text("go")]);
    req.model = "vendor/model:thinking".into();
    req.effort = Some("high".into());
    let dialect = router();
    let first = body(&req, &dialect);
    assert_eq!(first["reasoning"]["effort"], "high");
    assert_eq!(first["prompt_cache_key"], "thread-1");
    let details = json!([
        {"type":"reasoning.text","id":"r","index":0,"text":"Read"},
        {"type":"reasoning.text","id":"r","index":0,"text":" files","signature":"signed"},
        {"type":"reasoning.encrypted","index":1,"data":"opaque"}
    ]);
    let mut chunks = Chunks::new(&dialect, &first["model"]);
    let (sink, _events) = mpsc::channel(64);
    for delta in [
        json!({"reasoning":"Read", "reasoning_details":[details[0]]}),
        json!({"reasoning_details":[details[1],details[2]]}),
        json!({"tool_calls":[{"index":1,"id":"b","function":{"name":"read","arguments":"{"}},{"index":0,"id":"a","function":{"name":"search","arguments":"{}"}}]}),
        json!({"tool_calls":[{"index":1,"function":{"arguments":"}"}}]}),
    ] {
        chunks
            .chunk(&json!({"id":"answer","choices":[{"delta":delta}]}), &sink)
            .await
            .unwrap();
    }
    chunks.chunk(&json!({"choices":[{"finish_reason":"tool_calls"}],"usage":{"prompt_tokens_details":{"cache_write_tokens":42}}}), &sink).await.unwrap();
    let result = chunks.finish(&sink).await.unwrap();
    assert_eq!(result.usage.cache_creation_input_tokens, 42);
    let Item::Reasoning(item) = &result.items[0] else {
        panic!()
    };
    assert_eq!(item.text(), "Read files");
    req.input
        .extend(serde_json::from_value::<Vec<Item>>(json!(result.items)).unwrap());
    req.input.extend([output("b", "two"), output("a", "one")]);
    let replay = body(&req, &dialect);
    let messages = &replay["messages"];
    assert_eq!(
        messages[2]["reasoning_details"],
        json!([
            {"type":"reasoning.text", "id":"r", "index":0, "text":"Read files", "signature":"signed"},
            details[2]
        ])
    );
    assert!(messages[2].get("reasoning_content").is_none());
    assert_eq!(messages[2]["tool_calls"][0]["function"]["name"], "search");
    assert_eq!(messages[2]["tool_calls"][1]["function"]["arguments"], "{}");
    assert_eq!(messages[3]["tool_call_id"], "b");
    assert_eq!(messages[4]["tool_call_id"], "a");
    // The first compaction pass can run mid-turn. A signed call must
    // survive it alongside the details, even for a large argument.
    let Item::FunctionCall(call) = &mut req.input[2] else {
        panic!()
    };
    call.arguments = json!({"query":"x".repeat(crate::compaction::CLEAR_ABOVE_CHARS)}).to_string();
    let signed = body(&req, &dialect);
    req.input = crate::compaction::clear_tools(&req.input, 0);
    assert_eq!(body(&req, &dialect), signed);
    for other in [
        Dialect::default(),
        Dialect {
            reasoning_scope: "other".into(),
            ..router()
        },
    ] {
        assert!(
            body(&req, &other)["messages"][2]
                .get("reasoning_details")
                .is_none()
        );
    }
    req.model = "another/model".into();
    assert!(
        body(&req, &dialect)["messages"][2]
            .get("reasoning_details")
            .is_none()
    );
}

/// Compaction can cut the oldest work out of one long turn. Wherever the
/// cut lands, it never keeps a batch of calls without the signed reasoning
/// that came ahead of them, which OpenRouter replays on the same message.
#[test]
fn bounding_a_long_turn_keeps_each_signed_batch_with_its_reasoning() {
    let details = json!([{"type":"reasoning.encrypted", "data":"checkpoint"}]);
    let mut turn = vec![Item::user_text("go")];
    for n in 0..12 {
        let mut thought = reasoning("account", &format!("step {n}"));
        let Item::Reasoning(item) = &mut thought else {
            panic!()
        };
        item.native_step = Some(json!({"model":"local-a", "reasoning_details":details}));
        let (a, b) = (format!("a{n}"), format!("b{n}"));
        turn.extend([
            thought,
            call(&a),
            call(&b),
            output(&a, &"x".repeat(200)),
            output(&b, &"y".repeat(200)),
        ]);
    }
    let total = crate::compaction::estimate_total(&turn);
    for max_tokens in (total / 4..total).step_by(3) {
        let mut bounded = crate::compaction::bound(turn.clone(), max_tokens);
        crate::compaction::repair(&mut bounded, &std::collections::HashSet::new());
        let replay = body(&request(bounded), &router());
        for message in replay["messages"].as_array().unwrap() {
            if message.get("tool_calls").is_some() {
                assert_eq!(
                    message["reasoning_details"], details,
                    "cut at {max_tokens}: {message}"
                );
            }
        }
    }
}

#[tokio::test]
async fn open_router_keeps_reasoning_only_length_stops_before_the_continuation() {
    let mut req = request(vec![Item::user_text("go")]);
    let dialect = router();
    let mut chunks = Chunks::new(&dialect, &json!(req.model));
    let (sink, _events) = mpsc::channel(16);
    let details = json!([{"type":"reasoning.encrypted", "data":"checkpoint"}]);
    chunks.chunk(&json!({"id":"answer", "choices":[{"delta":{"reasoning_details":details}, "finish_reason":"length"}]}), &sink).await.unwrap();
    let result = chunks.finish(&sink).await.unwrap();
    assert!(result.truncated);
    req.input.extend(result.items);
    req.input.push(Item::user_text("continue"));
    let resumed = body(&req, &dialect);
    assert_eq!(resumed["messages"][2]["role"], "assistant");
    assert_eq!(resumed["messages"][2]["reasoning_details"], details);
    assert_eq!(resumed["messages"][3]["role"], "user");
    req.input.push(assistant("done"));
    let replay = body(&req, &dialect);
    assert!(replay["messages"][4].get("reasoning_details").is_none());
}

#[test]
fn open_router_keeps_reasoning_with_its_reply_after_a_restored_tool_result() {
    let details = json!([{"type":"reasoning.encrypted", "data":"checkpoint"}]);
    let mut thought = reasoning("account", "");
    let Item::Reasoning(item) = &mut thought else {
        panic!()
    };
    item.native_step = Some(json!({"model":"local-a", "reasoning_details":details}));
    let mut input = vec![
        Item::user_text("go"),
        call("a"),
        call("b"),
        output("a", "done"),
        thought,
        assistant("Halfway."),
    ];
    // Compaction can restore the running placeholder after the partial reply.
    input.push(output("b", crate::context::RUNNING_PLACEHOLDER));
    let replay = body(&request(input), &router());
    let messages = &replay["messages"];
    assert_eq!(messages[3]["tool_call_id"], "a");
    assert_eq!(messages[4]["tool_call_id"], "b");
    assert_eq!(messages[5]["reasoning_details"], details);
    assert_eq!(messages[5]["content"], "Halfway.");
}

#[test]
fn open_router_attaches_a_late_signature_without_combining_encrypted_checkpoints() {
    let mut details = Vec::new();
    let first = json!({"type":"reasoning.text", "format":"v1", "index":0, "text":"first", "signature":null});
    let signed = json!({"type":"reasoning.text", "index":0, "text":null, "signature":"opaque"});
    let second = json!({"type":"reasoning.text", "index":1, "text":"second"});
    let encrypted = json!({"type":"reasoning.encrypted", "index":0, "data":"opaque"});
    for detail in [&first, &signed, &second, &encrypted, &encrypted] {
        push_detail(&mut details, detail);
    }
    assert_eq!(
        json!(details),
        json!([
            {"type":"reasoning.text", "format":"v1", "index":0, "text":"first", "signature":"opaque"},
            second, encrypted, encrypted
        ])
    );
}

#[tokio::test]
async fn open_router_waits_for_tool_ids_and_never_completes_failed_choices() {
    let (sink, mut events) = mpsc::channel(64);
    let mut chunks = Chunks::new(&router(), &json!("vendor/model"));
    for calls in [
        json!([{"index":0,"function":{"name":"read","arguments":"{}"}},{"index":1,"function":{"name":"search","arguments":"{}"}}]),
        json!([{"index":0,"id":"late"}]),
    ] {
        chunks
            .chunk(&json!({"choices":[{"delta":{"tool_calls":calls}}]}), &sink)
            .await
            .unwrap();
    }
    chunks
        .chunk(&json!({"choices":[{"finish_reason":"tool_calls"}]}), &sink)
        .await
        .unwrap();
    let result = chunks.finish(&sink).await.unwrap();
    let mut added = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let StreamEvent::ItemAdded(item) = event {
            added.push(item);
        }
    }
    assert_eq!(added.len(), 2);
    for (start, end) in added.iter().zip(&result.items) {
        let (Item::FunctionCall(start), Item::FunctionCall(end)) = (start, end) else {
            panic!()
        };
        assert_eq!(start.call_id, end.call_id);
        assert!(!end.call_id.contains(':'));
        if start.name == "read" {
            assert_eq!(end.call_id, "late");
        }
    }
    for (error, is_context_limit) in [
        (
            json!({"code":400,"metadata":{"error_type":"context_length_exceeded"}}),
            true,
        ),
        (Value::Null, false),
    ] {
        let mut chunks = Chunks::new(&router(), &json!("vendor/model"));
        let err = chunks
            .chunk(
                &json!({"choices":[{"finish_reason":"error", "error":error}]}),
                &sink,
            )
            .await
            .unwrap_err();
        assert_eq!(
            matches!(err, RequestError::ContextLimit(_)),
            is_context_limit
        );
    }
}

#[test]
fn the_conversation_becomes_chat_messages() {
    let input = vec![
        Item::developer_text("Host context."),
        Item::user_text("List files"),
        assistant("Looking."),
        call("c1"),
        call("c2"),
        output("c1", "a.txt"),
        output("c2", "b.txt"),
        output("c1", "a.txt, late"),
        output("gone", "orphan"),
        Item::developer_text("Later context."),
        Item::user(vec![
            Content::input_text("See"),
            Content::InputImage {
                image_url: "data:image/png;base64,AAAA".into(),
            },
        ]),
    ];
    let body = body(&request(input), &Dialect::default());
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(
        messages[0],
        json!({"role": "system", "content": "Be brief.\n\nHost context."})
    );
    assert_eq!(
        messages[1],
        json!({"role": "user", "content": "List files"})
    );
    assert_eq!(messages[2]["role"], "assistant");
    assert_eq!(messages[2]["content"], "Looking.");
    let calls = messages[2]["tool_calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["id"], "c1");
    assert_eq!(calls[0]["function"]["name"], "shell");
    assert_eq!(calls[0]["function"]["arguments"], r#"{"cmd":"ls"}"#);
    assert_eq!(
        messages[3],
        json!({"role": "tool", "tool_call_id": "c1", "content": "a.txt"})
    );
    assert_eq!(messages[4]["tool_call_id"], "c2");
    // A late result and one whose call is gone travel as user text.
    assert_eq!(messages[5]["role"], "user");
    assert!(
        messages[5]["content"]
            .as_str()
            .unwrap()
            .contains("a.txt, late")
    );
    assert_eq!(messages[6]["role"], "user");
    assert!(messages[6]["content"].as_str().unwrap().contains("orphan"));
    assert_eq!(
        messages[7],
        json!({"role": "user", "content": "Later context."})
    );
    assert_eq!(
        messages[8]["content"],
        json!([
            {"type": "text", "text": "See"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
        ])
    );
    assert_eq!(
        body["tools"],
        json!([{"type": "function", "function": {
            "name": "shell",
            "description": "Run a command",
            "parameters": {"type": "object", "properties": {}},
        }}])
    );
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["stream_options"], json!({"include_usage": true}));
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("prompt_cache_key").is_none());
}

#[test]
fn the_dialect_decides_late_results_reasoning_and_effort() {
    let input = vec![
        Item::user_text("go"),
        reasoning("mine", "thinking"),
        reasoning("theirs", "foreign"),
        call("c1"),
        output("c1", "first"),
        output("c1", "second"),
    ];
    let mut request = request(input);
    request.effort = Some("high".into());
    request.tools_read_only = true;
    let dialect = Dialect {
        reasoning_scope: "mine".into(),
        reasoning_text: true,
        late_tool_outputs: LateToolOutputs::Tool,
        ..Dialect::default()
    };
    let body = body(&request, &dialect);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages[2]["reasoning_content"], "thinking");
    assert_eq!(messages[3]["tool_call_id"], "c1");
    assert_eq!(
        messages[4],
        json!({"role": "tool", "tool_call_id": "c1", "content": "second"})
    );
    assert_eq!(body["reasoning_effort"], "high");
    assert_eq!(body["tool_choice"], "none");
    // Without `reasoning_text`, no reasoning is sent back.
    let plain = super::body(&request, &Dialect::default());
    assert!(
        plain["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|message| message.get("reasoning_content").is_none())
    );
}

#[tokio::test]
async fn a_streamed_completion_yields_reasoning_text_calls_and_usage() {
    let chunks = [
        json!({"id": "cmpl-1", "object": CHUNK, "choices": [{"index": 0, "delta": {"role": "assistant", "reasoning_content": "Hm"}}]}),
        json!({"id": "cmpl-1", "object": CHUNK, "choices": [{"index": 0, "delta": {"content": "Hel"}}]}),
        json!({"id": "cmpl-1", "object": CHUNK, "choices": [{"index": 0, "delta": {"content": "lo"}}]}),
        json!({"id": "cmpl-1", "object": CHUNK, "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "call_a", "type": "function", "function": {"name": "shell", "arguments": ""}}]}}]}),
        json!({"id": "cmpl-1", "object": CHUNK, "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{\"cmd\":"}}]}}]}),
        json!({"id": "cmpl-1", "object": CHUNK, "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "\"ls\"}"}}]}}]}),
        json!({"id": "cmpl-1", "object": CHUNK, "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 1, "function": {"name": "shell", "arguments": ""}}]}}]}),
        json!({"id": "cmpl-1", "object": CHUNK, "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        json!({"id": "cmpl-1", "object": CHUNK, "choices": [], "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "prompt_tokens_details": {"cached_tokens": 4},
            "completion_tokens_details": {"reasoning_tokens": 2},
        }}),
    ];
    let (endpoint, server) = serve(vec![(StatusCode::OK, sse(&chunks))]).await;
    let client = ChatClient::new(endpoint, RetryPolicy::default())
        .unwrap()
        .with_dialect(Dialect {
            reasoning_scope: "local".into(),
            ..Dialect::default()
        });
    let (sink, mut events) = mpsc::channel(64);
    let completion = client
        .stream(&request(vec![Item::user_text("hi")]), sink)
        .await
        .unwrap();
    assert_eq!(server.authorizations.lock()[0], "Bearer chat-key");
    assert_eq!(completion.response_id, "cmpl-1");
    assert!(!completion.truncated);
    assert_eq!(completion.usage.input_tokens, 10);
    assert_eq!(completion.usage.cached_input_tokens, 4);
    assert_eq!(completion.usage.output_tokens, 5);
    assert_eq!(completion.usage.reasoning_output_tokens, 2);
    assert_eq!(completion.usage.total_tokens, 15);
    let Item::Reasoning(thought) = &completion.items[0] else {
        panic!("{:?}", completion.items[0]);
    };
    assert_eq!(thought.text(), "Hm");
    assert_eq!(thought.source(), ReasoningSource::scope("local"));
    assert_eq!(
        completion.items[1].assistant_text().as_deref(),
        Some("Hello")
    );
    let Item::FunctionCall(first) = &completion.items[2] else {
        panic!("{:?}", completion.items[2]);
    };
    assert_eq!(first.call_id, "call_a");
    assert_eq!(first.arguments, r#"{"cmd":"ls"}"#);
    let Item::FunctionCall(second) = &completion.items[3] else {
        panic!("{:?}", completion.items[3]);
    };
    // A server that names no call id still gets a unique one, and empty
    // arguments become an empty object.
    assert_eq!(second.call_id, "cmpl-1:call1");
    assert_eq!(second.arguments, "{}");
    let mut text = String::new();
    let mut arguments = String::new();
    let mut done = 0;
    while let Ok(event) = events.try_recv() {
        match event {
            StreamEvent::TextDelta { delta, .. } => text.push_str(&delta),
            StreamEvent::ArgumentsDelta { item_id, delta } if item_id == "call_a" => {
                arguments.push_str(&delta)
            }
            StreamEvent::ItemDone(_) => done += 1,
            _ => {}
        }
    }
    assert_eq!(text, "Hello");
    assert_eq!(arguments, r#"{"cmd":"ls"}"#);
    assert_eq!(done, 4);
}

#[tokio::test]
async fn a_completion_cut_at_the_length_limit_is_truncated() {
    let chunks = [
        json!({"id": "cmpl-2", "choices": [{"index": 0, "delta": {"content": "par"}}]}),
        json!({"id": "cmpl-2", "choices": [{"index": 0, "delta": {}, "finish_reason": "length"}]}),
    ];
    let (endpoint, _server) = serve(vec![(StatusCode::OK, sse(&chunks))]).await;
    let client = ChatClient::new(endpoint, RetryPolicy::default()).unwrap();
    let (sink, _events) = mpsc::channel(64);
    let completion = client
        .stream(&request(vec![Item::user_text("hi")]), sink)
        .await
        .unwrap();
    assert!(completion.truncated);
    assert_eq!(completion.items[0].assistant_text().as_deref(), Some("par"));
}

#[tokio::test]
async fn a_refused_optional_parameter_is_dropped_and_the_request_retried() {
    let refusal = json!({"error": {
        "message": "Unrecognized request argument supplied: stream_options",
        "type": "invalid_request_error",
        "param": "stream_options",
    }})
    .to_string();
    let done = sse(&[
        json!({"id": "cmpl-3", "choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": "stop"}]}),
    ]);
    let (endpoint, server) = serve(vec![
        (StatusCode::BAD_REQUEST, refusal),
        (StatusCode::OK, done.clone()),
        (StatusCode::OK, done),
    ])
    .await;
    let client = ChatClient::new(endpoint, RetryPolicy::default()).unwrap();
    for _ in 0..2 {
        let (sink, _events) = mpsc::channel(64);
        let completion = client
            .stream(&request(vec![Item::user_text("hi")]), sink)
            .await
            .unwrap();
        assert_eq!(completion.items[0].assistant_text().as_deref(), Some("ok"));
    }
    let bodies = server.bodies.lock();
    assert_eq!(bodies.len(), 3);
    assert!(bodies[0].get("stream_options").is_some());
    // The retry and every later request leave it out.
    assert!(bodies[1].get("stream_options").is_none());
    assert!(bodies[2].get("stream_options").is_none());
}

#[test]
fn a_dialect_that_asks_for_it_sends_the_thread_s_cache_key() {
    let request = request(vec![Item::user_text("hi")]);
    let keyed = Dialect {
        chat_cache_key: true,
        ..Dialect::default()
    };
    assert_eq!(body(&request, &keyed)["prompt_cache_key"], "thread-1");
    let fixed = Dialect {
        cache_key: Some("app".into()),
        ..keyed.clone()
    };
    assert_eq!(body(&request, &fixed)["prompt_cache_key"], "app");
    // A fixed key alone is the Responses client's: Chat sends none unless
    // the dialect asks.
    let unasked = Dialect {
        cache_key: Some("app".into()),
        ..Dialect::default()
    };
    assert!(body(&request, &unasked).get("prompt_cache_key").is_none());
    let threadless = Request {
        thread: None,
        ..request.clone()
    };
    assert!(body(&threadless, &keyed).get("prompt_cache_key").is_none());
}

#[tokio::test]
async fn a_server_that_refuses_the_cache_key_by_name_gets_the_request_without_it() {
    let refusal = json!({"error": {
        "message": "Unrecognized request argument supplied: prompt_cache_key",
        "type": "invalid_request_error",
        "param": "prompt_cache_key",
    }})
    .to_string();
    let done = sse(&[
        json!({"id": "cmpl-4", "choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": "stop"}]}),
    ]);
    let (endpoint, server) = serve(vec![
        (StatusCode::BAD_REQUEST, refusal),
        (StatusCode::OK, done.clone()),
        (StatusCode::OK, done),
    ])
    .await;
    let client = ChatClient::new(endpoint, RetryPolicy::default())
        .unwrap()
        .with_dialect(Dialect {
            chat_cache_key: true,
            ..Dialect::default()
        });
    for _ in 0..2 {
        let (sink, _events) = mpsc::channel(64);
        let completion = client
            .stream(&request(vec![Item::user_text("hi")]), sink)
            .await
            .unwrap();
        assert_eq!(completion.items[0].assistant_text().as_deref(), Some("ok"));
    }
    let bodies = server.bodies.lock();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[0]["prompt_cache_key"], "thread-1");
    // The retry and every later request leave it out, and keep the rest.
    for body in &bodies[1..] {
        assert!(body.get("prompt_cache_key").is_none(), "{body}");
        assert!(body.get("stream_options").is_some(), "{body}");
    }
}

#[tokio::test]
async fn a_required_parameter_refusal_and_stream_errors_fail() {
    let refusal = json!({"error": {"message": "bad model", "param": "model"}}).to_string();
    let (endpoint, _server) = serve(vec![(StatusCode::BAD_REQUEST, refusal)]).await;
    let client = ChatClient::new(endpoint, RetryPolicy::default()).unwrap();
    let (sink, _events) = mpsc::channel(64);
    let error = client
        .stream(&request(vec![Item::user_text("hi")]), sink)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("bad model"), "{error}");

    let failed =
        sse(&[json!({"error": {"message": "too long", "code": "context_length_exceeded"}})]);
    let (endpoint, _server) = serve(vec![(StatusCode::OK, failed)]).await;
    let client = ChatClient::new(endpoint, RetryPolicy::default()).unwrap();
    let (sink, _events) = mpsc::channel(64);
    let error = client
        .stream(&request(vec![Item::user_text("hi")]), sink)
        .await
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<RequestError>(),
        Some(RequestError::ContextLimit(_))
    ));
}

#[tokio::test]
async fn models_are_listed_with_their_owners() {
    let (endpoint, _server) = serve(Vec::new()).await;
    let client = ChatClient::new(endpoint, RetryPolicy::default()).unwrap();
    let models = client.models().await.unwrap();
    assert_eq!(
        models,
        vec![
            ModelEntry {
                id: "local-a".into(),
                owned_by: Some("someone".into()),
                ..ModelEntry::default()
            },
            ModelEntry {
                id: "local-b".into(),
                ..ModelEntry::default()
            },
        ]
    );
}

#[test]
fn every_call_of_a_batch_is_answered_before_other_messages() {
    let input = vec![
        Item::user_text("Look at both"),
        call("a"),
        call("b"),
        output("a", "an image follows"),
        Item::user(vec![Content::InputImage {
            image_url: "data:image/png;base64,AAAA".into(),
        }]),
        output("a", "a late result"),
        output("b", "done"),
        assistant("Seen."),
        Item::user_text("Next"),
    ];
    let body = body(&request(input), &Dialect::default());
    let roles: Vec<(&str, Option<&str>)> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| {
            (
                message["role"].as_str().unwrap(),
                message["tool_call_id"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        roles,
        [
            ("system", None),
            ("user", None),
            ("assistant", None),
            ("tool", Some("a")),
            ("tool", Some("b")),
            ("user", None),
            ("user", None),
            ("assistant", None),
            ("user", None),
        ]
    );
    let messages = body["messages"].as_array().unwrap();
    assert!(messages[5]["content"].is_array(), "the image comes first");
    assert!(
        messages[6]["content"]
            .as_str()
            .unwrap()
            .contains("a late result")
    );
}

/// The roles and tool call ids of a body's messages, past the system one.
fn shape(body: &Value) -> Vec<(String, Option<String>)> {
    body["messages"].as_array().unwrap()[1..]
        .iter()
        .map(|message| {
            (
                message["role"].as_str().unwrap().to_owned(),
                message["tool_call_id"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

#[test]
fn assistant_text_within_a_batch_keeps_its_calls_answered_first() {
    let image = || {
        Item::user(vec![Content::InputImage {
            image_url: "data:image/png;base64,AAAA".into(),
        }])
    };
    let tool = |id: &str| ("tool".to_owned(), Some(id.to_owned()));
    let role = |name: &str| (name.to_owned(), None);
    for (input, expected) in [
        // Text after the calls joins their message.
        (
            vec![
                Item::user_text("go"),
                call("a"),
                call("b"),
                assistant("Both checks are running."),
                output("a", "1"),
                image(),
                output("b", "2"),
            ],
            vec![
                role("user"),
                role("assistant"),
                tool("a"),
                tool("b"),
                role("user"),
            ],
        ),
        // Text between the calls, with the results in reverse order.
        (
            vec![
                Item::user_text("go"),
                call("a"),
                assistant("And another."),
                call("b"),
                output("b", "2"),
                image(),
                output("a", "1"),
            ],
            vec![
                role("user"),
                role("assistant"),
                tool("b"),
                tool("a"),
                role("user"),
            ],
        ),
        // Text after some results waits for the rest.
        (
            vec![
                Item::user_text("go"),
                call("a"),
                call("b"),
                output("a", "1"),
                assistant("Halfway."),
                output("b", "2"),
            ],
            vec![
                role("user"),
                role("assistant"),
                tool("a"),
                tool("b"),
                role("assistant"),
            ],
        ),
    ] {
        let body = body(&request(input), &Dialect::default());
        assert_eq!(shape(&body), expected, "{body}");
    }
}

#[test]
fn service_errors_are_classified_by_their_own_shape() {
    use crate::responses::{BusyScope, REFUSALS, SERVICE_PAUSED, service_error};
    let body = |code: &str, retryable: bool| {
        json!({"error": {"code": code, "message": "said the service", "retryable": retryable, "retry_after_seconds": 7}})
            .to_string()
    };
    for code in REFUSALS {
        let error = service_error(StatusCode::FORBIDDEN, &body(code, false), "m".into(), None);
        assert!(
            matches!(&error, Some(RequestError::Refused { code: found, message, url: None, .. }) if found == code && message == "said the service"),
            "{code}: {error:?}"
        );
    }
    // Any unknown non-retryable 403 in the service error shape is refused
    // without retrying, carrying the service's own message — except quota and
    // capacity exhaustion codes, which stay Terminal so the limit card fires.
    let unknown_403 = service_error(
        StatusCode::FORBIDDEN,
        &body("policy_denied", false),
        "m".into(),
        None,
    );
    assert!(
        matches!(&unknown_403, Some(RequestError::Refused { code, message, url: None, .. }) if code == "policy_denied" && message == "said the service"),
        "{unknown_403:?}"
    );
    for code in ["quota_exhausted", "capacity_exhausted"] {
        let limit_403 = service_error(StatusCode::FORBIDDEN, &body(code, false), "m".into(), None);
        assert!(
            matches!(limit_403, Some(RequestError::Terminal(_))),
            "{code}: {limit_403:?}"
        );
    }
    // 503 `busy` (per-pod / replica capacity) enters the rate-limit backoff
    // window with Service scope so parallel turns share jittered backoff.
    let busy = service_error(
        StatusCode::SERVICE_UNAVAILABLE,
        &body("busy", true),
        "m".into(),
        None,
    );
    assert!(matches!(
        busy,
        Some(RequestError::RateLimited { after: Some(after), scope: BusyScope::Service, .. })
            if after == std::time::Duration::from_secs(7)
    ));
    // Other retryable 503 codes stay Retryable and honour Retry-After.
    let unavailable = service_error(
        StatusCode::SERVICE_UNAVAILABLE,
        &body("unavailable", true),
        "m".into(),
        None,
    );
    assert!(matches!(
        unavailable,
        Some(RequestError::Retryable { after: Some(after), .. })
            if after == std::time::Duration::from_secs(7)
    ));
    // 503 `service_paused` is never retried, even if a payload sets retryable.
    for retryable in [false, true] {
        let paused = service_error(
            StatusCode::SERVICE_UNAVAILABLE,
            &body(SERVICE_PAUSED, retryable),
            "m".into(),
            None,
        );
        assert!(
            matches!(&paused, Some(RequestError::Paused { message, .. }) if message == "said the service"),
            "{paused:?}"
        );
    }
    let header = std::time::Duration::from_secs(2);
    let limited = service_error(
        StatusCode::TOO_MANY_REQUESTS,
        &body("rate_limited", true),
        "m".into(),
        Some(header),
    );
    assert!(matches!(
        limited,
        Some(RequestError::RateLimited { after: Some(after), scope: BusyScope::Account, .. })
            if after == header
    ));
    let pool_busy = service_error(
        StatusCode::TOO_MANY_REQUESTS,
        &body("capacity_busy", true),
        "m".into(),
        Some(header),
    );
    assert!(matches!(
        pool_busy,
        Some(RequestError::RateLimited { after: Some(after), scope: BusyScope::Service, .. })
            if after == header
    ));
    // A spent quota is final, not a rate limit, even on a 429 the body calls
    // retryable and with a Retry-After.
    let spent = service_error(
        StatusCode::TOO_MANY_REQUESTS,
        &body("quota_exhausted", true),
        "m".into(),
        Some(header),
    );
    assert!(
        matches!(spent, Some(RequestError::Terminal(_))),
        "{spent:?}"
    );
    // 413 / request_too_large is a context/size limit so the coordinator can
    // compact or fall back, carrying plain user-facing wording without raw JSON.
    let too_large = service_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        &body("request_too_large", false),
        "responses: HTTP 413 Payload Too Large: {}".into(),
        None,
    );
    assert!(
        matches!(&too_large, Some(RequestError::ContextLimit(msg)) if !msg.contains('{')),
        "{too_large:?}"
    );
    let upstream = service_error(
        StatusCode::BAD_GATEWAY,
        &body("upstream_auth_failed", false),
        "m".into(),
        None,
    );
    assert!(matches!(upstream, Some(RequestError::Terminal(_))));
    // A 401 is the credential's driver's to decide; other shapes are not
    // this one's.
    assert!(
        service_error(
            StatusCode::UNAUTHORIZED,
            &body("invalid_token", false),
            "m".into(),
            None
        )
        .is_none()
    );
    // Vendors' own error bodies carry no `retryable`, or no string `code`,
    // so they are not this shape and the status decides.
    for (status, vendor) in [
        (
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error": {"code": "rate_limit_exceeded", "message": "slow down", "type": "requests", "param": null}}),
        ),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": {"code": "server_error", "message": "The server had an error", "type": "server_error", "param": null}}),
        ),
        (
            StatusCode::BAD_GATEWAY,
            json!({"type": "error", "error": {"type": "api_error", "message": "Internal server error"}}),
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": {"code": 503, "message": "The model is overloaded.", "status": "UNAVAILABLE"}}),
        ),
        (
            StatusCode::BAD_GATEWAY,
            json!({"error": {"code": "upstream_auth_failed", "message": "no flag", "retryable": "false"}}),
        ),
    ] {
        assert!(
            service_error(status, &vendor.to_string(), "m".into(), None).is_none(),
            "{vendor}"
        );
    }
}

#[test]
fn a_service_error_says_the_service_s_own_words_first() {
    use crate::responses::{SHARING_REQUIRED, service_error};
    let detail = "responses: HTTP 503 Service Unavailable: {}";
    // Anything but a refusal leads with what the service said, then the
    // detail, so a turn that fails on it says that first.
    let spent = service_error(
        StatusCode::SERVICE_UNAVAILABLE,
        &json!({"error": {"code": "capacity_exhausted", "message": " Unavailable for now. ", "retryable": false}}).to_string(),
        detail.into(),
        None,
    );
    assert!(
        matches!(&spent, Some(RequestError::Terminal(message)) if *message == format!("Unavailable for now.\n\n{detail}")),
        "{spent:?}"
    );
    let busy = service_error(
        StatusCode::TOO_MANY_REQUESTS,
        &json!({"error": {"code": "capacity_busy", "message": "Busy; try again shortly.", "retryable": true}}).to_string(),
        detail.into(),
        Some(std::time::Duration::from_secs(3)),
    );
    assert!(
        matches!(&busy, Some(RequestError::RateLimited { message, after: Some(after), scope: crate::responses::BusyScope::Service })
            if message.starts_with("Busy; try again shortly.\n\n") && after.as_secs() == 3),
        "{busy:?}"
    );
    // Without words of its own, the detail alone.
    let silent = service_error(
        StatusCode::SERVICE_UNAVAILABLE,
        &json!({"error": {"code": "capacity_exhausted", "retryable": false}}).to_string(),
        detail.into(),
        None,
    );
    assert!(matches!(&silent, Some(RequestError::Terminal(message)) if message == detail));

    // A refusal keeps the service's words and its link apart, and says its
    // code alone when the service gave no words.
    let refused = service_error(
        StatusCode::FORBIDDEN,
        &json!({"error": {"code": "not_allowed", "message": "Not open yet.", "url": " https://example.com/waitlist ", "retryable": false}}).to_string(),
        detail.into(),
        None,
    )
    .unwrap();
    assert!(
        matches!(&refused, RequestError::Refused { code, message, url: Some(url), .. }
            if code == "not_allowed" && message == "Not open yet." && url == "https://example.com/waitlist"),
        "{refused:?}"
    );
    let bare = service_error(
        StatusCode::FORBIDDEN,
        &json!({"error": {"code": SHARING_REQUIRED, "retryable": false}}).to_string(),
        detail.into(),
        None,
    )
    .unwrap();
    assert!(
        matches!(&bare, RequestError::Refused { code, message, url: None, .. } if code == SHARING_REQUIRED && message.is_empty()),
        "{bare:?}"
    );
    assert_eq!(bare.to_string(), SHARING_REQUIRED);
}

#[tokio::test]
async fn a_service_refusal_is_final_for_any_provider() {
    let refusal =
        json!({"error": {"code": "not_allowed", "message": "Not on the list", "retryable": false}})
            .to_string();
    let (endpoint, server) = serve(vec![(StatusCode::FORBIDDEN, refusal)]).await;
    let client = ChatClient::new(endpoint, RetryPolicy::default()).unwrap();
    let (sink, _events) = mpsc::channel(64);
    let error = client
        .stream(&request(vec![Item::user_text("hi")]), sink)
        .await
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<RequestError>(),
        Some(RequestError::Refused { code, .. }) if code == "not_allowed"
    ));
    assert_eq!(error.to_string(), "Not on the list (not_allowed)");
    assert_eq!(server.bodies.lock().len(), 1);
}
