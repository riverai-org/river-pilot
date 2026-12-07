#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use river_pilot_harness::{
    AuthScheme, Credential, Dialect, Endpoint, HttpClient, Item, ResponsesClient, RetryPolicy,
    SessionAuth, SessionCredentials,
    item::ReasoningSource,
    responses::{Request, RequestError, StreamEvent},
};

/// The header a gateway sets on a refusal when the caller's quota is spent.
const QUOTA_HEADER: &str = "x-gateway-quota";

/// A server with its own encrypted reasoning, commentary phases and one
/// app-level cache key.
fn meta() -> Dialect {
    Dialect {
        reasoning_scope: "meta".into(),
        message_phases: true,
        cache_key: Some("river-pilot".into()),
        ..Dialect::default()
    }
}
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[derive(Clone, Default)]
struct Fake {
    failures: Arc<AtomicUsize>,
    quota: bool,
    seen: Arc<parking_lot::Mutex<Vec<(HeaderMap, Value)>>>,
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

async fn responses(
    State(fake): State<Fake>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    fake.seen.lock().push((headers, body.clone()));
    if fake.quota {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(QUOTA_HEADER, "exceeded")],
            "ada is at $50 of $50 for September; resets Oct 1",
        )
            .into_response();
    }
    if fake
        .failures
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, "upstream hiccup").into_response();
    }
    let model = body["model"].as_str().unwrap_or("").to_owned();
    let events = vec![
        json!({"type":"response.created","response":{"id":"resp_1"}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg_1","role":"assistant","content":[]}}),
        json!({"type":"response.output_text.delta","item_id":"msg_1","delta":"hel"}),
        json!({"type":"response.output_text.delta","item_id":"msg_1","delta":"lo"}),
        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"hello"}]}}),
        json!({"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"bash","arguments":"{\"command\":\"ls\"}"}}),
        json!({"type":"response.completed","response":{"id":"resp_1","model":model,"usage":{"input_tokens":120,"input_tokens_details":{"cached_tokens":20},"output_tokens":30,"output_tokens_details":{"reasoning_tokens":5},"total_tokens":150}}}),
    ];
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse(&events)))
        .unwrap()
}

async fn serve(fake: Fake) -> String {
    let app = Router::new()
        .route("/v1/responses", post(responses))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://127.0.0.1:{port}/v1")
}

fn client(base_url: String) -> HttpClient {
    HttpClient::new(
        Endpoint {
            base_url,
            auth: AuthScheme::Bearer,
            credential: Credential::Token("test-key".into()),
        },
        RetryPolicy {
            attempts: 3,
            base_delay: std::time::Duration::from_millis(10),
            idle_timeout: std::time::Duration::from_secs(5),
            ..RetryPolicy::default()
        },
    )
    .unwrap()
}

fn request() -> Request {
    Request {
        model: "gpt-test".into(),
        instructions: "be brief".into(),
        input: vec![Item::user_text("hi")],
        tools: vec![],
        effort: Some("high".into()),
        thread: Some("thread-1".into()),
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    }
}

#[tokio::test]
async fn streams_items_deltas_and_usage_with_bearer_and_user_agent() {
    let fake = Fake {
        failures: Arc::new(AtomicUsize::new(0)),
        quota: false,
        seen: Arc::new(parking_lot::Mutex::new(vec![])),
    };
    let client = client(serve(fake.clone()).await).with_session(Some(Arc::new(Session::default())));
    let (tx, mut rx) = mpsc::channel(64);
    let completion = client.stream(&request(), tx).await.unwrap();
    assert_eq!(completion.items.len(), 2);
    assert_eq!(
        completion.items[0].assistant_text().as_deref(),
        Some("hello")
    );
    assert_eq!(completion.usage.total_tokens, 150);
    assert_eq!(completion.usage.cached_input_tokens, 20);
    assert_eq!(completion.response_id, "resp_1");
    let mut deltas = String::new();
    while let Ok(event) = rx.try_recv() {
        if let StreamEvent::TextDelta { delta, .. } = event {
            deltas.push_str(&delta);
        }
    }
    assert_eq!(deltas, "hello");
    let seen = fake.seen.lock();
    let (headers, body) = &seen[0];
    assert_eq!(headers[header::AUTHORIZATION], "Bearer test-key");
    assert!(!headers.contains_key("chatgpt-account-id"));
    assert!(!headers.contains_key("session-id"));
    assert!(!headers.contains_key("thread-id"));
    assert!(body.get("context_management").is_none());
    assert!(
        body.get("prompt_cache_retention").is_none() && body.get("prompt_cache_options").is_none(),
        "Codex sends no cache lifetime, so the provider's default applies: {body}"
    );
    assert_eq!(
        headers[header::USER_AGENT],
        "river-pilot/dev",
        "no build is named here"
    );
    assert_eq!(body["store"], false);
    assert_eq!(body["reasoning"]["effort"], "high");
    assert_eq!(body["include"][0], "reasoning.encrypted_content");
}

#[tokio::test]
async fn retries_server_errors_then_succeeds() {
    let fake = Fake {
        failures: Arc::new(AtomicUsize::new(2)),
        quota: false,
        seen: Arc::new(parking_lot::Mutex::new(vec![])),
    };
    let client = client(serve(fake.clone()).await);
    let (tx, _rx) = mpsc::channel(64);
    let completion = client.stream(&request(), tx).await.unwrap();
    assert_eq!(completion.items.len(), 2);
    assert_eq!(fake.seen.lock().len(), 3);
}

#[tokio::test]
async fn meta_retries_keep_encrypted_history_and_cache_key_unchanged() {
    let fake = Fake {
        failures: Arc::new(AtomicUsize::new(2)),
        quota: false,
        seen: Arc::new(parking_lot::Mutex::new(vec![])),
    };
    let client = client(serve(fake.clone()).await).with_dialect(meta());
    let mut request = Request {
        model: "muse-wonder-1.0".into(),
        ..request()
    };
    request.input.extend(serde_json::from_value::<Vec<Item>>(json!([
        {"type":"reasoning", "id":"rs_response:rs_item", "summary":[], "encrypted_content":"unchanged", "source":"meta"},
        {"type":"message", "role":"assistant", "content":[{"type":"output_text", "text":"Done."}]},
        {"type":"message", "role":"user", "content":[{"type":"input_text", "text":"Continue."}]}
    ])).unwrap());
    let (sink, _events) = mpsc::channel(64);
    client.stream(&request, sink).await.unwrap();
    let seen = fake.seen.lock();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].1, seen[1].1);
    assert_eq!(seen[0].1, seen[2].1);
    assert_eq!(seen[0].1["input"][1]["encrypted_content"], "unchanged");
    assert!(seen[0].1["input"][1].get("source").is_none());
    assert_eq!(seen[0].1["prompt_cache_key"], "river-pilot");
    assert!(
        seen[0].1.get("prompt_cache_retention").is_none(),
        "Meta takes no cache lifetime"
    );
}

#[tokio::test]
async fn quota_rejection_is_terminal_with_the_body_verbatim() {
    let fake = Fake {
        failures: Arc::new(AtomicUsize::new(0)),
        quota: true,
        seen: Arc::new(parking_lot::Mutex::new(vec![])),
    };
    let client = client(serve(fake.clone()).await).with_dialect(Dialect {
        quota_header: Some(QUOTA_HEADER.into()),
        ..Dialect::full()
    });
    let (tx, _rx) = mpsc::channel(64);
    let error = client.stream(&request(), tx).await.unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("ada is at $50 of $50"), "{message}");
    assert_eq!(fake.seen.lock().len(), 1, "quota 429 must not be retried");
}

#[derive(Default)]
struct Session {
    refreshed: parking_lot::Mutex<bool>,
    refreshes: AtomicUsize,
    rejected: parking_lot::Mutex<Vec<String>>,
}

impl SessionAuth for Session {
    fn credentials<'a>(
        &'a self,
        rejected: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<SessionCredentials>> + Send + 'a>> {
        Box::pin(async move {
            let mut refreshed = self.refreshed.lock();
            if let Some(rejected) = rejected {
                self.rejected.lock().push(rejected.to_owned());
                if !*refreshed && rejected == "old" {
                    *refreshed = true;
                    self.refreshes.fetch_add(1, Ordering::SeqCst);
                }
            }
            Ok(SessionCredentials {
                access_token: if *refreshed { "new" } else { "old" }.into(),
                headers: vec![("chatgpt-account-id".into(), "account-1".into())],
            })
        })
    }

    /// As the ChatGPT driver routes a conversation (`river_pilot_core::chatgpt`).
    fn conversation_headers(&self, key: &str) -> Vec<(String, String)> {
        vec![
            ("session-id".into(), key.into()),
            ("thread-id".into(), key.into()),
        ]
    }
}

#[derive(Clone)]
struct Seat {
    seen: Arc<parking_lot::Mutex<Vec<(HeaderMap, Value)>>>,
    barrier: Option<Arc<tokio::sync::Barrier>>,
    reject_all: bool,
    quota: bool,
    output: Vec<Value>,
    redirect: bool,
}

impl Default for Seat {
    fn default() -> Self {
        Self {
            seen: Arc::default(),
            barrier: None,
            reject_all: false,
            quota: false,
            output: vec![
                json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}),
            ],
            redirect: false,
        }
    }
}

async fn seat_responses(
    State(seat): State<Seat>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    seat.seen.lock().push((headers.clone(), body));
    if seat.redirect {
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, "/v1/redirect")],
        )
            .into_response();
    }
    if seat.quota {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":{"type":"usage_limit_reached","message":"Plan limit reached"}})),
        )
            .into_response();
    }
    if headers[header::AUTHORIZATION] == "Bearer old" {
        if let Some(barrier) = &seat.barrier {
            barrier.wait().await;
        }
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if seat.reject_all {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut events: Vec<Value> = (0..80)
        .map(|_| json!({"type":"response.output_text.delta","delta":"x"}))
        .collect();
    events.extend(
        seat.output
            .iter()
            .map(|item| json!({"type":"response.output_item.done","item":item})),
    );
    events.push(json!({"type":"response.completed","response":{"id":"seat-response"}}));
    ([(header::CONTENT_TYPE, "text/event-stream")], sse(&events)).into_response()
}

async fn serve_seat(seat: Seat) -> String {
    let app = Router::new()
        .route("/v1/responses", post(seat_responses))
        .route("/v1/redirect", post(seat_responses))
        .with_state(seat);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/v1")
}

fn seat_endpoint(base_url: String) -> Endpoint {
    Endpoint {
        base_url,
        auth: AuthScheme::Bearer,
        credential: Credential::Session("chatgpt".into()),
    }
}

fn seat_client(base_url: String, session: Arc<Session>) -> HttpClient {
    HttpClient::new(
        seat_endpoint(base_url),
        RetryPolicy {
            attempts: 3,
            base_delay: Duration::ZERO,
            idle_timeout: Duration::from_secs(2),
            ..RetryPolicy::default()
        },
    )
    .unwrap()
    .with_session(Some(session))
}

async fn seat_stream(
    client: &HttpClient,
) -> anyhow::Result<river_pilot_harness::responses::Completion> {
    let (sink, mut events) = mpsc::channel(64);
    let request = request();
    let (result, ()) = tokio::join!(client.stream(&request, sink), async {
        while events.recv().await.is_some() {}
    });
    result
}

#[tokio::test]
async fn streamed_message_phases_survive_completion_and_history_replay() {
    let phases = [None, Some("commentary"), Some("final_answer")];
    let seat = Seat {
        output: phases
            .iter()
            .map(|phase| {
                json!({
                    "type":"message", "role":"assistant", "phase":phase,
                    "content":[{"type":"output_text","text":"Continuing the task."}]
                })
            })
            .collect(),
        ..Seat::default()
    };
    let client = client(serve_seat(seat).await);
    let (sink, mut events) = mpsc::channel(128);
    let stream_request = request();
    let (completion, streamed) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(client.stream(&stream_request, sink), async {
            let mut streamed = Vec::new();
            while let Some(event) = events.recv().await {
                if let StreamEvent::ItemDone(item) = event {
                    streamed.push(item);
                }
            }
            streamed
        })
    })
    .await
    .expect("message-phase stream and event drain timed out");
    let completion = completion.unwrap();
    assert_eq!(streamed, completion.items);
    let stored = serde_json::to_string(&completion.items).unwrap();
    let restored: Vec<Item> = serde_json::from_str(&stored).unwrap();
    let replay = Request {
        input: restored,
        ..request()
    }
    .body();
    assert_eq!(completion.items.len(), phases.len());
    for (index, phase) in phases.iter().enumerate() {
        let Item::Message(message) = &completion.items[index] else {
            panic!("expected an assistant message");
        };
        assert_eq!(message.phase.as_deref(), *phase);
        assert_eq!(replay["input"][index]["phase"].as_str(), *phase);
    }
}

#[tokio::test]
async fn meta_stream_preserves_encrypted_reasoning_for_replay_without_seat_credentials() {
    let reasoning = json!({
        "type":"reasoning", "id":"rs_response:rs_item", "summary":[],
        "encrypted_content":"opaque-meta-ciphertext"
    });
    let seat = Seat {
        output: vec![
            reasoning.clone(),
            json!({"type":"message", "role":"assistant", "phase":"commentary",
                "content":[{"type":"output_text","text":"Checking."}]}),
            json!({"type":"function_call", "id":"fc_native", "call_id":"call_native",
                "name":"read_file", "arguments":"{\"path\":\"fixture.txt\"}"}),
        ],
        ..Seat::default()
    };
    let session = Arc::new(Session::default());
    let client = client(serve_seat(seat.clone()).await)
        .with_dialect(meta())
        .with_session(Some(session.clone()));
    let mut request = Request {
        model: "muse-wonder-1.0".into(),
        ..request()
    };
    let (sink, mut events) = mpsc::channel(64);
    let (completion, streamed) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(client.stream(&request, sink), async {
            let mut done = Vec::new();
            while let Some(event) = events.recv().await {
                if let StreamEvent::ItemDone(item) = event {
                    done.push(item);
                }
            }
            done
        })
    })
    .await
    .unwrap();
    let completion = completion.unwrap();
    assert_eq!(streamed, completion.items);
    let Item::Reasoning(parsed) = &completion.items[0] else {
        panic!("typed reasoning");
    };
    assert_eq!(parsed.source(), ReasoningSource::scope("meta"));
    let persisted = serde_json::to_string(&completion.items).unwrap();
    request
        .input
        .extend(serde_json::from_str::<Vec<Item>>(&persisted).unwrap());
    request
        .input
        .push(Item::function_call_output("call_native", "fixture result"));
    let (sink, mut events) = mpsc::channel(64);
    let (result, ()) = tokio::join!(client.stream(&request, sink), async {
        while events.recv().await.is_some() {}
    });
    result.unwrap();
    let seen = seat.seen.lock();
    assert_eq!(seen.len(), 2);
    for (headers, body) in seen.iter() {
        assert_eq!(headers[header::AUTHORIZATION], "Bearer test-key");
        assert!(!headers.contains_key("chatgpt-account-id"));
        assert_eq!(body["prompt_cache_key"], "river-pilot");
    }
    assert_eq!(seen[1].1["input"][1], reasoning);
    assert_eq!(seen[1].1["input"][2]["phase"], "commentary");
    assert_eq!(seen[1].1["input"][3]["call_id"], "call_native");
    assert_eq!(seen[1].1["input"][4]["call_id"], "call_native");
    assert_eq!(session.refreshes.load(Ordering::SeqCst), 0);
}

#[test]
fn chatgpt_endpoint_requires_https_except_loopback() {
    for (base_url, valid) in [
        ("https://chatgpt.com/backend-api/codex", true),
        ("http://localhost:1234", true),
        ("http://127.0.0.1:1234", true),
        ("http://[::1]:1234", true),
        ("http://example.com", false),
        ("ftp://localhost", false),
    ] {
        let result = HttpClient::new(seat_endpoint(base_url.into()), RetryPolicy::default());
        assert_eq!(result.is_ok(), valid, "{base_url}");
    }
}

#[tokio::test]
async fn chatgpt_missing_provider_fails_before_network_request() {
    let seat = Seat::default();
    let client = HttpClient::new(
        seat_endpoint(serve_seat(seat.clone()).await),
        RetryPolicy::default(),
    )
    .unwrap();
    let error = seat_stream(&client).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("Sign in to chatgpt"),
        "{error:#}"
    );
    assert!(seat.seen.lock().is_empty());
}

#[tokio::test]
async fn chatgpt_refreshes_once_and_sends_account_session_and_unchanged_user_agent() {
    let seat = Seat::default();
    let session = Arc::new(Session::default());
    let client = seat_client(serve_seat(seat.clone()).await, session.clone());
    seat_stream(&client).await.unwrap();
    assert_eq!(session.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(*session.rejected.lock(), vec!["old"]);
    let seen = seat.seen.lock();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0[header::AUTHORIZATION], "Bearer old");
    assert_eq!(seen[1].0[header::AUTHORIZATION], "Bearer new");
    for (headers, body) in seen.iter() {
        assert_eq!(headers["chatgpt-account-id"], "account-1");
        assert_eq!(body["prompt_cache_key"], "thread-1");
        assert_eq!(headers["session-id"], "thread-1");
        assert_eq!(headers["thread-id"], "thread-1");
        assert_eq!(
            headers[header::USER_AGENT],
            river_pilot_harness::build::user_agent()
        );
        assert!(body.get("context_management").is_none());
    }
}

#[tokio::test]
async fn chatgpt_seat_sends_gpt_6_2_system_prompt_as_the_leading_developer_message() {
    let seat = Seat::default();
    let session = Arc::new(Session::default());
    let client = seat_client(serve_seat(seat.clone()).await, session);
    let request = Request {
        model: "gpt-6.2-astra".into(),
        ..request()
    };
    let (sink, mut events) = mpsc::channel(64);
    let (result, ()) = tokio::join!(client.stream(&request, sink), async {
        while events.recv().await.is_some() {}
    });
    result.unwrap();
    let seen = seat.seen.lock();
    let (headers, body) = seen.last().unwrap();
    assert!(body.get("instructions").is_none(), "{body}");
    assert_eq!(body["input"][0]["role"], "developer");
    assert_eq!(body["input"][0]["content"][0]["text"], "be brief");
    assert_eq!(body["input"][1]["role"], "user");
    assert_eq!(headers["session-id"], "thread-1");
}

#[tokio::test]
async fn concurrent_rejections_pass_rejected_token_to_single_flight_provider() {
    let seat = Seat {
        barrier: Some(Arc::new(tokio::sync::Barrier::new(2))),
        ..Seat::default()
    };
    let session = Arc::new(Session::default());
    let client = seat_client(serve_seat(seat.clone()).await, session.clone());
    let (first, second) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(seat_stream(&client), seat_stream(&client))
    })
    .await
    .unwrap();
    first.unwrap();
    second.unwrap();
    assert_eq!(*session.rejected.lock(), vec!["old", "old"]);
    assert_eq!(session.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(seat.seen.lock().len(), 4);
}

#[tokio::test]
async fn chatgpt_second_unauthorized_and_usage_limit_are_terminal() {
    for quota in [false, true] {
        let seat = Seat {
            reject_all: true,
            quota,
            ..Seat::default()
        };
        let session = Arc::new(Session::default());
        let client = seat_client(serve_seat(seat.clone()).await, session.clone());
        let error = seat_stream(&client).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<RequestError>(),
            Some(RequestError::Terminal(_))
        ));
        assert_eq!(seat.seen.lock().len(), if quota { 1 } else { 2 });
        assert_eq!(
            session.refreshes.load(Ordering::SeqCst),
            usize::from(!quota)
        );
    }
}

#[tokio::test]
async fn context_limit_errors_reach_the_coordinator_without_transport_retries() {
    let message = "Your input exceeds the context window of this model. Please adjust your input and try again.";
    for code in ["context_length_exceeded", "invalid_request_error"] {
        let error = json!({"code":code,"message":message});
        for (status, body) in [
            (StatusCode::BAD_REQUEST, json!({"error":error}).to_string()),
            (
                StatusCode::OK,
                sse(&[json!({"type":"response.failed","response":{"error":error}})]),
            ),
            (
                StatusCode::OK,
                sse(&[json!({"type":"error","error":error})]),
            ),
            (
                StatusCode::OK,
                sse(&[json!({"type":"error","code":code,"message":message})]),
            ),
        ] {
            let attempts = Arc::new(AtomicUsize::new(0));
            let seen = attempts.clone();
            let app = Router::new().route(
                "/v1/responses",
                post(move || {
                    let body = body.clone();
                    let seen = seen.clone();
                    async move {
                        seen.fetch_add(1, Ordering::SeqCst);
                        (status, [(header::CONTENT_TYPE, "text/event-stream")], body)
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let client = client(format!("http://{address}/v1"));
            let (sink, mut events) = mpsc::channel(64);
            let error = client.stream(&request(), sink).await.unwrap_err();
            assert_eq!(
                matches!(
                    error.downcast_ref::<RequestError>(),
                    Some(RequestError::ContextLimit(_))
                ),
                code == "context_length_exceeded",
                "{status}: {error:?}",
            );
            assert!(error.to_string().contains(message), "{error}");
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
            while let Ok(event) = events.try_recv() {
                assert!(!matches!(event, StreamEvent::Retry { retry: Some(_), .. }));
            }
            server.abort();
        }
    }
}

#[tokio::test]
async fn max_output_tokens_returns_a_truncated_completion_with_the_cut_off_call() {
    let events = sse(&[
        json!({"type":"response.created","response":{"id":"resp_1"}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg_1","role":"assistant","content":[]}}),
        json!({"type":"response.output_text.delta","item_id":"msg_1","delta":"Writing it now."}),
        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"Writing it now."}]}}),
        json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"write_file","arguments":""}}),
        json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"path\":\"report.md\",\"cont"}),
        json!({"type":"response.incomplete","response":{
            "id":"resp_1",
            "status":"incomplete",
            "incomplete_details":{"reason":"max_output_tokens"},
            "output":[
                {"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"Writing it now."}]},
                {"type":"function_call","id":"fc_1","call_id":"call_1","name":"write_file","arguments":"{\"path\":\"report.md\",\"cont"}
            ],
            "usage":{"input_tokens":100,"output_tokens":128000,"total_tokens":128100}
        }}),
    ]);
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = attempts.clone();
    let app = Router::new().route(
        "/v1/responses",
        post(move || {
            let events = events.clone();
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                ([(header::CONTENT_TYPE, "text/event-stream")], events)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (sink, _events) = mpsc::channel(64);
    let completion = client(format!("http://{address}/v1"))
        .stream(&request(), sink)
        .await
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(completion.truncated);
    assert_eq!(completion.usage.output_tokens, 128_000);
    assert_eq!(completion.response_id, "resp_1");
    assert_eq!(completion.items.len(), 2, "{:?}", completion.items);
    assert_eq!(
        completion.items[0].assistant_text().as_deref(),
        Some("Writing it now.")
    );
    let Item::FunctionCall(call) = &completion.items[1] else {
        panic!("expected the cut-off call, got {:?}", completion.items);
    };
    assert_eq!(call.call_id, "call_1");
    assert!(serde_json::from_str::<Value>(&call.arguments).is_err());
}

#[tokio::test]
async fn chatgpt_does_not_forward_credentials_to_redirects() {
    let seat = Seat {
        redirect: true,
        ..Seat::default()
    };
    let client = seat_client(serve_seat(seat.clone()).await, Arc::default());
    let error = seat_stream(&client).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<RequestError>(),
        Some(RequestError::Terminal(_))
    ));
    assert_eq!(seat.seen.lock().len(), 1);
}
