#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]
use std::{collections::VecDeque, sync::Arc, time::Duration};

use axum::{Router, body::Body, extract::State, http::Response, routing::post};
use parking_lot::Mutex;
use river_pilot_harness::{
    AuthScheme, ChatClient, Credential, Dialect, Endpoint, HttpClient, Item, ResponsesClient,
    RetryPolicy,
    messages::MessagesClient,
    responses::{Request, RequestError, StreamEvent},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[derive(Clone)]
struct Server {
    replies: Arc<Mutex<VecDeque<String>>>,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn reply(
    State(server): State<Server>,
    axum::Json(request): axum::Json<Value>,
) -> Response<Body> {
    server.requests.lock().push(request);
    let body = server
        .replies
        .lock()
        .pop_front()
        .expect("unexpected extra attempt");
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from(body))
        .unwrap()
}

fn frames(events: Vec<Value>) -> String {
    events
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

fn partial(messages: bool) -> String {
    if messages {
        frames(vec![
            json!({"type":"message_start","message":{"id":"failed","usage":{}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"failed-call","name":"update_record"}}),
            json!({"type":"content_block_stop","index":1}),
        ])
    } else {
        frames(vec![
            json!({"type":"response.output_item.added","item":{"type":"reasoning","id":"empty","summary":[]}}),
            json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"empty","summary":[]}}),
            json!({"type":"response.output_item.added","item":{"type":"message","id":"failed","role":"assistant","content":[]}}),
            json!({"type":"response.output_text.delta","item_id":"failed","delta":"partial"}),
            json!({"type":"response.output_item.done","item":{"type":"function_call","id":"failed-fc","call_id":"failed-call","name":"update_record","arguments":"{}"}}),
        ])
    }
}

fn completed(messages: bool) -> String {
    if messages {
        frames(vec![
            json!({"type":"message_start","message":{"id":"success","usage":{}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"recovered"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
            json!({"type":"message_stop"}),
        ])
    } else {
        frames(vec![
            json!({"type":"response.output_item.done","item":{"type":"message","id":"success","role":"assistant","content":[{"type":"output_text","text":"recovered"}]}}),
            json!({"type":"response.completed","response":{"id":"success","usage":{}}}),
        ])
    }
}

async fn client(messages: bool, replies: Vec<String>) -> (Box<dyn ResponsesClient>, Server) {
    let server = Server {
        replies: Arc::new(Mutex::new(replies.into())),
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let router = Router::new()
        .route("/responses", post(reply))
        .route("/messages", post(reply))
        .with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let endpoint = Endpoint {
        base_url: format!("http://{address}"),
        auth: AuthScheme::Bearer,
        credential: Credential::Token("test".into()),
    };
    let policy = RetryPolicy {
        attempts: 3,
        base_delay: Duration::from_millis(1),
        idle_timeout: Duration::from_secs(1),
        ..RetryPolicy::default()
    };
    let client: Box<dyn ResponsesClient> = if messages {
        Box::new(MessagesClient::new(endpoint, policy).unwrap())
    } else {
        Box::new(HttpClient::new(endpoint, policy).unwrap())
    };
    (client, server)
}

fn request() -> Request {
    Request {
        model: "test".into(),
        instructions: String::new(),
        input: vec![Item::user_text("hello")],
        tools: Vec::new(),
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    }
}

#[tokio::test]
async fn both_providers_retry_partial_text_reasoning_and_completed_tool_without_committing_them() {
    for messages in [false, true] {
        let (client, server) = client(messages, vec![partial(messages), completed(messages)]).await;
        let (sink, mut events) = mpsc::channel(128);
        let completion = client.stream(&request(), sink).await.unwrap();
        assert_eq!(completion.items.len(), 1);
        assert_eq!(
            completion.items[0].assistant_text().as_deref(),
            Some("recovered")
        );
        let requests = server.requests.lock();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0], requests[1]);
        let mut discarded = false;
        let mut recovered = false;
        let mut tool_done = false;
        while let Ok(event) = events.try_recv() {
            match event {
                StreamEvent::ItemDone(Item::FunctionCall(_)) => tool_done = true,
                StreamEvent::Retry {
                    retry: Some(retry),
                    discard: true,
                } => {
                    assert!(tool_done);
                    assert_eq!((retry.attempt, retry.max_attempts), (2, 3));
                    discarded = true;
                }
                StreamEvent::Retry {
                    retry: None,
                    discard: false,
                } => recovered = true,
                _ => {}
            }
        }
        assert!(discarded && recovered);
    }
}

#[tokio::test]
async fn both_providers_exhaust_exact_budget_and_clear_failed_attempt() {
    for messages in [false, true] {
        let (client, server) = client(messages, vec![partial(messages); 3]).await;
        let (sink, mut events) = mpsc::channel(128);
        let error = client.stream(&request(), sink).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<RequestError>(),
            Some(RequestError::Exhausted { attempts: 3, .. })
        ));
        assert_eq!(server.requests.lock().len(), 3);
        let mut last = None;
        while let Ok(event) = events.try_recv() {
            last = Some(event);
        }
        assert_eq!(
            last,
            Some(StreamEvent::Retry {
                retry: None,
                discard: true
            })
        );
    }
}

#[tokio::test]
async fn both_providers_reject_malformed_json_without_retry() {
    for messages in [false, true] {
        let (client, server) = client(messages, vec!["data: {broken\n\n".into()]).await;
        let (sink, mut events) = mpsc::channel(128);
        let error = client.stream(&request(), sink).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<RequestError>(),
            Some(RequestError::Terminal(_))
        ));
        assert_eq!(server.requests.lock().len(), 1);
        assert!(matches!(
            events.recv().await,
            Some(StreamEvent::Answered(_))
        ));
        assert_eq!(
            events.recv().await,
            Some(StreamEvent::Retry {
                retry: None,
                discard: true
            })
        );
    }
}

#[tokio::test]
async fn retry_backoff_is_bounded_and_cancels_without_another_attempt() {
    // A server's own delay is waited out in full, up to the ceiling, and
    // canceling during that wait makes no further attempt.
    let (sink, mut events) = mpsc::channel(8);
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = attempts.clone();
    let task = tokio::spawn(async move {
        river_pilot_harness::responses::with_retries(&RetryPolicy::default(), Some(&sink), || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async {
                Err::<(), _>(RequestError::Retryable {
                    message: "overloaded".into(),
                    after: Some(Duration::from_secs(90)),
                })
            }
        })
        .await
    });
    let event = events.recv().await.unwrap();
    assert!(
        matches!(event, StreamEvent::Retry { retry: Some(retry), discard: true } if retry.delay == Duration::from_secs(90))
    );
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);

    // A delay past the ceiling is never shortened: the request ends at
    // once, without another attempt.
    let (sink, mut events) = mpsc::channel(8);
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = attempts.clone();
    let result =
        river_pilot_harness::responses::with_retries(&RetryPolicy::default(), Some(&sink), || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async {
                Err::<(), _>(RequestError::Retryable {
                    message: "overloaded".into(),
                    after: Some(Duration::from_secs(3600)),
                })
            }
        })
        .await;
    assert!(result.is_err());
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    drop(sink);
    let mut seen = Vec::new();
    while let Some(event) = events.recv().await {
        seen.push(event);
    }
    assert!(
        matches!(
            seen.as_slice(),
            [StreamEvent::Retry {
                retry: None,
                discard: true
            }]
        ),
        "{seen:?}"
    );
}

#[tokio::test]
async fn both_providers_retry_overload_events_after_partial_output() {
    for messages in [false, true] {
        let overload = if messages {
            json!({"type":"error","error":{"type":"overloaded_error","message":"busy"}})
        } else {
            json!({"type":"response.failed","response":{"error":{"code":"server_error","message":"busy"}}})
        };
        let (client, server) = client(
            messages,
            vec![
                partial(messages) + &frames(vec![overload]),
                completed(messages),
            ],
        )
        .await;
        let (sink, mut events) = mpsc::channel(128);
        let completion = client.stream(&request(), sink).await.unwrap();
        assert_eq!(completion.items.len(), 1);
        assert_eq!(server.requests.lock().len(), 2);
        let mut retry = false;
        while let Ok(event) = events.try_recv() {
            retry |= matches!(
                event,
                StreamEvent::Retry {
                    retry: Some(_),
                    discard: true
                }
            );
        }
        assert!(retry);
    }
}

#[tokio::test]
async fn both_providers_retry_idle_streams_after_partial_output() {
    for messages in [false, true] {
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = attempts.clone();
        let app = Router::new().route(
            if messages { "/messages" } else { "/responses" },
            post(move || {
                let count = count.clone();
                async move {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let chunks = futures_util::stream::unfold(false, move |sent| async move {
                        if sent {
                            std::future::pending::<()>().await;
                        }
                        Some((Ok::<_, std::io::Error>(partial(messages)), true))
                    });
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from_stream(chunks))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = Endpoint {
            base_url: format!("http://{address}"),
            auth: AuthScheme::Bearer,
            credential: Credential::Token("test".into()),
        };
        let policy = RetryPolicy {
            attempts: 2,
            base_delay: Duration::ZERO,
            idle_timeout: Duration::from_secs(1),
            ..RetryPolicy::default()
        };
        let client: Box<dyn ResponsesClient> = if messages {
            Box::new(MessagesClient::new(endpoint, policy).unwrap())
        } else {
            Box::new(HttpClient::new(endpoint, policy).unwrap())
        };
        let (sink, mut events) = mpsc::channel(128);
        let error = client.stream(&request(), sink).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<RequestError>(),
            Some(RequestError::Exhausted { attempts: 2, .. })
        ));
        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "messages={messages}: {error:#}"
        );
        let mut partial_seen = false;
        while let Ok(event) = events.try_recv() {
            partial_seen |= matches!(event, StreamEvent::TextDelta { .. });
        }
        assert!(partial_seen);
    }
}

#[tokio::test]
async fn both_providers_do_not_retry_auth_quota_or_bad_requests() {
    for messages in [false, true] {
        for status in [400, 401, 403, 429] {
            let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let count = attempts.clone();
            let app = Router::new().route(
                if messages { "/messages" } else { "/responses" },
                post(move || {
                    let count = count.clone();
                    async move {
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let body = if status == 429 {
                            json!({"error":{"code":"insufficient_quota","message":"unavailable"}})
                        } else {
                            json!({"error":{"message":"unavailable"}})
                        };
                        Response::builder()
                            .status(status)
                            .body(Body::from(body.to_string()))
                            .unwrap()
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let endpoint = Endpoint {
                base_url: format!("http://{address}"),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("test".into()),
            };
            let policy = RetryPolicy {
                attempts: 2,
                base_delay: Duration::ZERO,
                idle_timeout: Duration::from_secs(1),
                ..RetryPolicy::default()
            };
            let client: Box<dyn ResponsesClient> = if messages {
                Box::new(MessagesClient::new(endpoint, policy).unwrap())
            } else {
                Box::new(HttpClient::new(endpoint, policy).unwrap())
            };
            let (sink, mut events) = mpsc::channel(8);
            let error = client.stream(&request(), sink).await.unwrap_err();
            assert!(matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::Terminal(_))
            ));
            assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(
                events.recv().await,
                Some(StreamEvent::Retry {
                    retry: None,
                    discard: true
                })
            );
        }
    }
}

#[tokio::test]
async fn responses_retries_server_side_stream_failures_whatever_their_code() {
    let message = "Inference is temporarily unavailable. Please retry.";
    for failure in [
        json!({"type":"response.failed","response":{"error":{"message":message,"type":"server_error","code":"accounting_unavailable"}}}),
        json!({"type":"error","error":{"message":message,"type":"overloaded_error","code":"not_a_known_code"}}),
        json!({"type":"error","error":{"message":message,"type":"server_error"}}),
        // An open-weights server's Responses error event carries the code without the type.
        json!({"type":"error","message":message,"code":"inference_error","param":null}),
        json!({"type":"error","message":"busy","code":"serving_overloaded","param":null}),
    ] {
        let (client, server) = client(
            false,
            vec![
                partial(false) + &frames(vec![failure.clone()]),
                completed(false),
            ],
        )
        .await;
        let (sink, _events) = mpsc::channel(128);
        let completion = client.stream(&request(), sink).await.unwrap();
        assert_eq!(
            completion.items[0].assistant_text().as_deref(),
            Some("recovered"),
            "{failure}"
        );
        assert_eq!(server.requests.lock().len(), 2, "{failure}");
    }
}

#[tokio::test]
async fn responses_stream_failures_keep_context_limit_quota_and_unknown_errors_unretried() {
    for (failure, context_limit, quota) in [
        (
            json!({"type":"response.failed","response":{"error":{"message":"too long","type":"server_error","code":"context_length_exceeded"}}}),
            true,
            false,
        ),
        (
            json!({"type":"error","error":{"message":"too long","type":"invalid_request_error","code":"context_length_exceeded"}}),
            true,
            false,
        ),
        (
            json!({"type":"error","error":{"message":"no credit","type":"server_error","code":"insufficient_quota"}}),
            false,
            true,
        ),
        (
            json!({"type":"response.failed","response":{"error":{"message":"5h limit reached","type":"insufficient_quota","code":"quota_exhausted","reset_at":"2026-12-10T05:00:00Z"}}}),
            false,
            true,
        ),
        (
            json!({"type":"response.failed","response":{"error":{"message":"bad image","type":"invalid_request_error","code":"not_a_known_code"}}}),
            false,
            false,
        ),
    ] {
        let (client, server) = client(false, vec![frames(vec![failure.clone()])]).await;
        let (sink, _events) = mpsc::channel(128);
        let error = client.stream(&request(), sink).await.unwrap_err();
        let error = error.downcast_ref::<RequestError>();
        if context_limit {
            assert!(
                matches!(error, Some(RequestError::ContextLimit(_))),
                "{failure}: {error:?}"
            );
        } else {
            let Some(RequestError::Terminal(detail)) = error else {
                panic!("{failure}: expected Terminal, got {error:?}");
            };
            if quota {
                assert!(
                    detail.contains("\n\nstream error: {\"error\":"),
                    "streamed quota error must retain structured metadata: {detail}"
                );
            }
        }
        assert_eq!(server.requests.lock().len(), 1, "{failure}");
    }
}

/// How a fake connection ends a reply it cuts short.
#[derive(Clone, Copy, Debug)]
enum Cut {
    /// The response ends cleanly, partway through a frame, with no
    /// completion event: a proxy that closes the stream on its own timeout.
    Clean,
    /// The connection drops partway through a chunk: a load balancer or
    /// network that drops it mid-stream.
    Dropped,
}

/// One reply of a raw HTTP/1.1 server: its body, and whether to cut it.
#[derive(Clone)]
struct Raw {
    body: String,
    cut: Option<Cut>,
}

/// A server that writes each reply in `replies`, one per connection, as a
/// chunked event stream, cutting it as the reply says. Returns its base URL
/// and the request lines it received.
async fn raw_server(replies: Vec<Raw>) -> (String, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        for reply in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            let header_end = loop {
                if let Some(at) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                    break at + 4;
                }
                let count = socket.read(&mut buffer).await.unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&buffer[..count]);
            };
            let head = String::from_utf8_lossy(&request[..header_end]).into_owned();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            while request.len() < header_end + length {
                let count = socket.read(&mut buffer).await.unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&buffer[..count]);
            }
            seen.lock()
                .push(head.lines().next().unwrap_or("").to_owned());
            let content_type = if head.starts_with("GET ") {
                "application/json"
            } else {
                "text/event-stream"
            };
            let mut out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n",
                reply.body.len(),
                reply.body
            );
            match reply.cut {
                None | Some(Cut::Clean) => out.push_str("0\r\n\r\n"),
                // A chunk that promises more than it sends, then nothing.
                Some(Cut::Dropped) => out.push_str("400\r\ndata: {\"type\""),
            }
            socket.write_all(out.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            // Dropping the socket closes the connection.
        }
    });
    (format!("http://{address}"), requests)
}

/// The OpenAI-compatible and Anthropic wire APIs a service may answer on.
#[derive(Clone, Copy, Debug)]
enum Wire {
    Responses,
    Chat,
    Messages,
}

impl Wire {
    const ALL: [Wire; 3] = [Wire::Responses, Wire::Chat, Wire::Messages];

    fn client(self, base_url: String) -> Box<dyn ResponsesClient> {
        let endpoint = Endpoint {
            base_url,
            auth: AuthScheme::Bearer,
            credential: Credential::Token("test".into()),
        };
        let policy = RetryPolicy {
            attempts: 3,
            base_delay: Duration::from_millis(1),
            idle_timeout: Duration::from_secs(5),
            ..RetryPolicy::default()
        };
        match self {
            Wire::Responses => Box::new(HttpClient::new(endpoint, policy).unwrap()),
            Wire::Chat => Box::new(river_pilot_harness::ChatClient::new(endpoint, policy).unwrap()),
            Wire::Messages => Box::new(MessagesClient::new(endpoint, policy).unwrap()),
        }
    }

    /// Text streamed so far and no completion event, ending partway
    /// through the next frame.
    fn partial(self) -> String {
        let mut body = match self {
            Wire::Responses | Wire::Messages => partial(matches!(self, Wire::Messages)),
            Wire::Chat => frames(vec![
                json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"partial"}}]}),
                json!({"choices":[{"index":0,"delta":{"content":" answer, cut"}}]}),
            ]),
        };
        body.push_str("data: {\"type\":\"respo");
        body
    }

    fn completed(self) -> String {
        match self {
            Wire::Responses | Wire::Messages => completed(matches!(self, Wire::Messages)),
            Wire::Chat => {
                let mut body = frames(vec![
                    json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"recovered"}}]}),
                    json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
                ]);
                body.push_str("data: [DONE]\n\n");
                body
            }
        }
    }
}

#[tokio::test]
async fn every_wire_api_retries_a_stream_cut_before_its_completion_event() {
    // A response stream that ends without its completion event, cleanly or
    // by a dropped connection, is a failed attempt: retried under the retry
    // policy, its partial answer discarded, never a truncated success.
    for wire in Wire::ALL {
        for cut in [Cut::Clean, Cut::Dropped] {
            let (base_url, requests) = raw_server(vec![
                Raw {
                    body: wire.partial(),
                    cut: Some(cut),
                },
                Raw {
                    body: wire.completed(),
                    cut: None,
                },
            ])
            .await;
            let client = wire.client(base_url);
            let (sink, mut events) = mpsc::channel(256);
            let completion = client
                .stream(&request(), sink)
                .await
                .unwrap_or_else(|error| panic!("{wire:?} {cut:?}: {error:#}"));
            assert_eq!(
                completion
                    .items
                    .iter()
                    .filter_map(Item::assistant_text)
                    .collect::<Vec<_>>(),
                ["recovered"],
                "{wire:?} {cut:?}"
            );
            assert!(!completion.truncated, "{wire:?} {cut:?}");
            assert_eq!(requests.lock().len(), 2, "{wire:?} {cut:?}");
            let mut reasons = Vec::new();
            let mut recovered = false;
            while let Ok(event) = events.try_recv() {
                match event {
                    StreamEvent::Retry {
                        retry: Some(retry),
                        discard: true,
                    } => reasons.push(retry.reason),
                    StreamEvent::Retry {
                        retry: None,
                        discard: false,
                    } => recovered = true,
                    _ => {}
                }
            }
            assert_eq!(reasons.len(), 1, "{wire:?} {cut:?}: {reasons:?}");
            let expected = match cut {
                Cut::Clean => "stream ended before",
                Cut::Dropped => "stream read failed",
            };
            assert!(
                reasons[0].contains(expected),
                "{wire:?} {cut:?}: {reasons:?}"
            );
            assert!(recovered, "{wire:?} {cut:?}");
        }
    }
}

#[tokio::test]
async fn every_wire_api_fails_a_turn_whose_every_attempt_is_cut() {
    // However often the stream is cut, the turn fails; it never reports the
    // partial answer as a success.
    for wire in Wire::ALL {
        let replies = [Cut::Clean, Cut::Dropped, Cut::Clean]
            .into_iter()
            .map(|cut| Raw {
                body: wire.partial(),
                cut: Some(cut),
            })
            .collect();
        let (base_url, requests) = raw_server(replies).await;
        let (sink, mut events) = mpsc::channel(256);
        let error = wire
            .client(base_url)
            .stream(&request(), sink)
            .await
            .unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::Exhausted { attempts: 3, .. })
            ),
            "{wire:?}: {error:#}"
        );
        assert_eq!(requests.lock().len(), 3, "{wire:?}");
        let mut last = None;
        while let Ok(event) = events.try_recv() {
            last = Some(event);
        }
        assert_eq!(
            last,
            Some(StreamEvent::Retry {
                retry: None,
                discard: true
            }),
            "{wire:?}"
        );
    }
}

#[tokio::test]
async fn a_cut_model_list_fails_the_listing() {
    // A listing cut short, cleanly or by a dropped connection, is a failed
    // listing that says so, never a shorter list.
    let listing = r#"{"data":[{"id":"first","owned_by":"x"},{"id":"sec"#.to_owned();
    for (cut, expected) in [
        (Cut::Clean, "decoding model list"),
        (Cut::Dropped, "reading model list"),
    ] {
        let replies = vec![
            Raw {
                body: listing.clone(),
                cut: Some(cut),
            };
            2
        ];
        let (base_url, requests) = raw_server(replies).await;
        let endpoint = Endpoint {
            base_url,
            auth: AuthScheme::Bearer,
            credential: Credential::Token("test".into()),
        };
        let policy = RetryPolicy::default();
        let responses = HttpClient::new(endpoint.clone(), policy.clone()).unwrap();
        let chat = river_pilot_harness::ChatClient::new(endpoint, policy).unwrap();
        for error in [
            responses.models().await.unwrap_err(),
            chat.models().await.unwrap_err(),
        ] {
            assert!(
                format!("{error:#}").contains(expected),
                "{cut:?}: {error:#}"
            );
        }
        assert_eq!(requests.lock().len(), 2);
    }
}

struct PausedClock;

impl PausedClock {
    fn enter() -> Self {
        tokio::time::pause();
        Self
    }
}

impl Drop for PausedClock {
    fn drop(&mut self) {
        tokio::time::resume();
    }
}

type ControlledAttempt = (tokio::time::Instant, Option<mpsc::UnboundedSender<String>>);
type AttemptSender = mpsc::UnboundedSender<ControlledAttempt>;
type AttemptReceiver = mpsc::UnboundedReceiver<ControlledAttempt>;

async fn start_controlled_endpoint(
    route: &'static str,
    stall_headers: bool,
) -> (
    Endpoint,
    Arc<std::sync::atomic::AtomicUsize>,
    AttemptReceiver,
) {
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (attempt_tx, attempt_rx): (AttemptSender, AttemptReceiver) = mpsc::unbounded_channel();
    let count = attempts.clone();
    let app = Router::new().route(
        route,
        post(move || {
            let count = count.clone();
            let attempt_tx = attempt_tx.clone();
            async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Capture before releasing response headers so `received_at <= client started_at`
                // even when preamble frames do not advance `FirstEvent` deadlines.
                let received_at = tokio::time::Instant::now();
                if stall_headers {
                    let _ = attempt_tx.send((received_at, None));
                    return std::future::pending::<Response<Body>>().await;
                }
                let (chunk_tx, chunk_rx) = mpsc::unbounded_channel::<String>();
                let _ = attempt_tx.send((received_at, Some(chunk_tx)));
                let chunks = futures_util::stream::unfold(chunk_rx, |mut rx| async move {
                    let chunk = rx.recv().await?;
                    Some((Ok::<_, std::io::Error>(chunk), rx))
                });
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(chunks))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint {
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        auth: AuthScheme::Bearer,
        credential: Credential::Token("test".into()),
    };
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (endpoint, attempts, attempt_rx)
}

struct StreamControl {
    attempts: AttemptReceiver,
    events: mpsc::Receiver<StreamEvent>,
    finished: Arc<std::sync::atomic::AtomicBool>,
    done: Arc<tokio::sync::Notify>,
}

impl StreamControl {
    fn is_finished(&self) -> bool {
        self.finished.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn next_attempt(&mut self) -> ControlledAttempt {
        let done = self.done.notified();
        tokio::pin!(done);
        done.as_mut().enable();
        assert!(
            !self.is_finished(),
            "stream finished before the next attempt reached the server"
        );
        tokio::select! {
            biased;
            () = &mut done => panic!("stream finished before the next attempt reached the server"),
            attempt = self.attempts.recv() => attempt.expect("controlled server closed"),
        }
    }

    async fn wait_raw(&mut self, count: usize) -> bool {
        let mut seen = 0usize;
        while seen < count {
            let Some(event) = self.events.recv().await else {
                return false;
            };
            if matches!(event, StreamEvent::Raw(_)) {
                seen += 1;
            }
        }
        true
    }

    async fn advance(&mut self, step: Duration) -> bool {
        let done = self.done.notified();
        tokio::pin!(done);
        done.as_mut().enable();
        if self.is_finished() {
            return false;
        }
        let _paused = PausedClock::enter();
        tokio::select! {
            biased;
            () = &mut done => false,
            () = tokio::time::sleep(step) => !self.is_finished(),
        }
    }

    async fn wait_retry_within(&mut self, limit: Duration) -> Option<StreamEvent> {
        let _paused = PausedClock::enter();
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match tokio::time::timeout(remaining, self.events.recv()).await {
                Ok(Some(event @ StreamEvent::Retry { .. })) => return Some(event),
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return None,
            }
        }
    }

    async fn finish_within(&mut self, limit: Duration) -> bool {
        if self.is_finished() {
            return true;
        }
        let _paused = PausedClock::enter();
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return self.is_finished();
            }
            match tokio::time::timeout(remaining, self.events.recv()).await {
                Ok(Some(_)) => {}
                Ok(None) => return true,
                Err(_) => return self.is_finished(),
            }
        }
    }
}

async fn run_controlled<F>(
    client: &dyn ResponsesClient,
    attempt_rx: AttemptReceiver,
    drive: F,
) -> anyhow::Result<river_pilot_harness::responses::Completion>
where
    F: AsyncFnOnce(StreamControl),
{
    let (sink, events) = mpsc::channel(64);
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = Arc::new(tokio::sync::Notify::new());
    let finished_tx = finished.clone();
    let done_tx = done.clone();
    let control = StreamControl {
        attempts: attempt_rx,
        events,
        finished,
        done,
    };
    let req = request();
    let (result, ()) = tokio::join!(
        async {
            let result = client.stream(&req, sink).await;
            finished_tx.store(true, std::sync::atomic::Ordering::SeqCst);
            done_tx.notify_waiters();
            result
        },
        drive(control),
    );
    result
}

fn provider_client(
    messages: bool,
    endpoint: Endpoint,
    policy: RetryPolicy,
) -> Box<dyn ResponsesClient> {
    if messages {
        Box::new(MessagesClient::new(endpoint, policy).unwrap())
    } else {
        Box::new(HttpClient::new(endpoint, policy).unwrap())
    }
}

fn hidden_pairs(range: std::ops::Range<usize>) -> String {
    range.map(|idx| {
        let item = json!({"type":"reasoning","id":format!("r{idx}"),"summary":[],"encrypted_content":"opaque"});
        frames(vec![
            json!({"type":"response.output_item.added","item":item}),
            json!({"type":"response.output_item.done","item":item}),
        ])
    }).collect()
}

#[tokio::test]
async fn empty_reasoning_burst_ends_one_attempt_without_waiting_for_eof() {
    let (endpoint, attempts, rx) = start_controlled_endpoint("/responses", false).await;
    let client = HttpClient::new(endpoint, RetryPolicy::default()).unwrap();
    let result = run_controlled(&client, rx, async |mut ctrl| {
        let tx = ctrl.next_attempt().await.1.unwrap();
        for idx in 0..255 {
            tx.send(hidden_pairs(idx..idx + 1)).unwrap();
            assert!(ctrl.wait_raw(2).await);
            assert!(ctrl.advance(Duration::from_millis(66)).await);
        }
        tx.send(format!(
            ": keepalive\n\n{}{}{}",
            frames(vec![
                json!({"type":"response.reasoning_text.delta","item_id":"r255","delta":" "})
            ]),
            hidden_pairs(255..256),
            frames(vec![
                json!({"type":"response.output_item.added","item":{"type":"reasoning","id":"last"}})
            ])
        ))
        .unwrap();
        assert!(ctrl.wait_raw(3).await);
        assert!(matches!(
            ctrl.wait_retry_within(Duration::from_secs(1)).await,
            Some(StreamEvent::Retry {
                retry: None,
                discard: true
            })
        ));
    })
    .await;
    assert!(matches!(
        result.unwrap_err().downcast_ref::<RequestError>(),
        Some(RequestError::EmptyReasoningBurst {
            count: 256,
            unsafe_to_replay: false,
            ..
        })
    ));
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn packed_burst_stops_before_completion_and_does_not_leak_into_next_call() {
    let (client, server) = client(
        false,
        vec![
            hidden_pairs(0..256) + &completed(false),
            hidden_pairs(0..1) + &completed(false),
        ],
    )
    .await;
    for stall in [true, false] {
        let (tx, mut rx) = mpsc::channel(64);
        let req = request();
        let (result, ()) = tokio::join!(client.stream(&req, tx), async {
            while rx.recv().await.is_some() {}
        });
        if stall {
            assert!(matches!(
                result.unwrap_err().downcast_ref::<RequestError>(),
                Some(RequestError::EmptyReasoningBurst { count: 256, .. })
            ));
        } else {
            assert_eq!(result.unwrap().items.len(), 2);
        }
    }
    assert_eq!(server.requests.lock().len(), 2);
}

#[tokio::test]
async fn visible_progress_resets_hidden_bursts_and_keeps_encrypted_items() {
    let mut body = hidden_pairs(0..255);
    body.push_str(&frames(vec![
        json!({"type":"response.output_item.added","item":{"type":"reasoning","id":"visible"}}),
        json!({"type":"response.reasoning_summary_text.delta","item_id":"visible","delta":"summary"}),
        // Two more summaries arrived without item starts. None of these
        // completions should count toward the 255 genuinely empty ones below.
        json!({"type":"response.reasoning_summary_text.delta","item_id":"a","delta":"first"}),
        json!({"type":"response.reasoning_summary_text.delta","item_id":"b","delta":"second"}),
        json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"visible"}}),
        json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"a"}}),
        json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"b"}}),
    ]));
    body.push_str(&hidden_pairs(255..510));
    body.push_str(&completed(false));
    let (client, server) = client(false, vec![body]).await;
    let (tx, mut rx) = mpsc::channel(64);
    let req = request();
    let (result, ()) = tokio::join!(client.stream(&req, tx), async {
        while rx.recv().await.is_some() {}
    });
    let result = result.unwrap();
    assert_eq!(result.items.len(), 514);
    assert!(matches!(&result.items[0], Item::Reasoning(r) if r.encrypted_content.is_some()));
    assert_eq!(server.requests.lock().len(), 1);
}

/// Drives `max_attempts` stalling attempts on a controlled endpoint using
/// virtual time: each attempt either stalls before headers or sends `preamble`
/// followed by active keepalives every `step` until `expected_timeout` fires.
/// Enforces both lower and upper virtual-time bounds so keepalives cannot
/// silently defeat or over-extend the semantic deadline.
async fn drive_stalling_attempts(
    mut ctrl: StreamControl,
    max_attempts: u32,
    expected_timeout: Duration,
    stream_case: Option<(&str, usize, &str, Duration)>,
) {
    let slack = Duration::from_secs(2);
    for attempt in 0..max_attempts {
        let (received_at, chunks) = ctrl.next_attempt().await;
        let is_last = attempt + 1 == max_attempts;
        match (chunks, stream_case) {
            (None, None) => {
                let limit = expected_timeout + slack;
                if is_last {
                    assert!(
                        ctrl.finish_within(limit).await,
                        "stalled headers did not time out within {limit:?}"
                    );
                } else {
                    assert!(
                        ctrl.wait_retry_within(limit).await.is_some(),
                        "expected retry after stalled headers within {limit:?} on attempt {attempt}"
                    );
                }
                assert!(
                    received_at.elapsed() < limit,
                    "stalled headers exceeded expected timeout {expected_timeout:?}: {:?}",
                    received_at.elapsed()
                );
            }
            (Some(chunks), Some((preamble, preamble_frames, heartbeat, step))) => {
                // `received_at` was captured before the server released response headers,
                // so `received_at <= client started_at <= last_event_at <= after_preamble`
                // holds even for `FirstEvent` preambles that do not reset the deadline.
                chunks.send(preamble.to_owned()).unwrap();
                assert!(
                    ctrl.wait_raw(preamble_frames).await,
                    "stream ended before preamble frames were received"
                );
                let after_preamble = tokio::time::Instant::now();
                // Keep sending keepalives every `step` while strictly before `expected_timeout`.
                while received_at.elapsed() + step + Duration::from_secs(1) < expected_timeout {
                    assert!(
                        ctrl.advance(step).await,
                        "stream timed out at {:?}, before expected_timeout {expected_timeout:?}",
                        received_at.elapsed()
                    );
                    chunks.send(heartbeat.to_owned()).unwrap();
                    assert!(
                        ctrl.wait_raw(1).await,
                        "stream ended before keepalive was processed at {:?}",
                        received_at.elapsed()
                    );
                }
                // Now the next virtual advance across `expected_timeout` MUST trigger
                // the retry (or final timeout) within `slack`, while keepalives were
                // still active up to the deadline.
                let upper_deadline = after_preamble + expected_timeout + slack;
                let remaining =
                    upper_deadline.saturating_duration_since(tokio::time::Instant::now());
                if is_last {
                    assert!(
                        ctrl.finish_within(remaining).await,
                        "semantic timeout did not fire by {:?} (expected {expected_timeout:?})",
                        after_preamble.elapsed()
                    );
                } else {
                    assert!(
                        ctrl.wait_retry_within(remaining).await.is_some(),
                        "expected retry by {:?} (expected {expected_timeout:?}) on attempt {attempt}",
                        after_preamble.elapsed()
                    );
                }
                assert!(
                    received_at.elapsed() >= expected_timeout,
                    "timed out too early: {:?} < {expected_timeout:?}",
                    received_at.elapsed()
                );
                assert!(
                    after_preamble.elapsed() < expected_timeout + slack,
                    "timed out too late: {:?} >= {:?}",
                    after_preamble.elapsed(),
                    expected_timeout + slack
                );
            }
            _ => panic!("mismatched stall_headers configuration"),
        }
    }
}

#[tokio::test]
async fn both_providers_enforce_semantic_timeouts_through_sse_keepalives_and_stalled_headers() {
    for messages in [false, true] {
        // Append an ignored non-progress JSON probe after `: keep-alive` on Responses
        // so the test synchronizes causally on the client reading each keepalive
        // without resetting semantic deadlines.
        let heartbeat = if messages {
            ": keep-alive\n\nevent: ping\ndata: {\"type\":\"ping\"}\n\n".to_owned()
        } else {
            ": keep-alive\n\ndata: {\"type\":\"keepalive.probe\"}\n\n".to_owned()
        };
        let (preamble_only, preamble_only_frames, with_item, with_item_frames) = if messages {
            (
                frames(vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                ]),
                1,
                frames(vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                ]),
                2,
            )
        } else {
            (
                frames(vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                    json!({"type":"response.in_progress","response":{"id":"r"}}),
                ]),
                2,
                frames(vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                    json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
                ]),
                2,
            )
        };
        let route = if messages { "/messages" } else { "/responses" };
        for (
            preamble,
            preamble_frames,
            max_attempts,
            first_event_timeout,
            idle_timeout,
            expected_timeout,
            expected,
        ) in [
            (
                None,
                0,
                2,
                Duration::from_secs(10),
                Duration::from_secs(60),
                Duration::from_secs(10),
                "response headers",
            ),
            (
                Some(preamble_only),
                preamble_only_frames,
                2,
                Duration::from_secs(10),
                Duration::from_secs(60),
                Duration::from_secs(10),
                "first stream event",
            ),
            // Messages pings bridge an idle gap only up to the request's
            // longest silence, here `first_event_timeout`; Responses `: keep-alive`
            // does not extend `idle_timeout` without `progress_keepalives`.
            (
                Some(with_item),
                with_item_frames,
                1,
                Duration::from_secs(30),
                Duration::from_secs(10),
                if messages {
                    Duration::from_secs(30)
                } else {
                    Duration::from_secs(10)
                },
                "no model events",
            ),
        ] {
            let (endpoint, attempts, attempt_rx) =
                start_controlled_endpoint(route, preamble.is_none()).await;
            let policy = RetryPolicy {
                attempts: max_attempts,
                base_delay: Duration::from_millis(5),
                first_event_timeout,
                first_byte_timeout: first_event_timeout.max(idle_timeout),
                thinking_timeout: first_event_timeout.max(idle_timeout),
                idle_timeout,
                ..RetryPolicy::default()
            };
            let client = provider_client(messages, endpoint, policy);
            let error = run_controlled(client.as_ref(), attempt_rx, async |ctrl| {
                let stream_case = preamble.as_deref().map(|p| {
                    (
                        p,
                        preamble_frames,
                        heartbeat.as_str(),
                        Duration::from_secs(4),
                    )
                });
                drive_stalling_attempts(ctrl, max_attempts, expected_timeout, stream_case).await;
            })
            .await
            .unwrap_err();
            let text = format!("{error:#}");
            assert!(text.contains(expected), "messages={messages}: {text}");
            assert_eq!(
                attempts.load(std::sync::atomic::Ordering::SeqCst),
                max_attempts as usize
            );
        }
    }
}

#[tokio::test]
async fn both_providers_succeed_when_first_event_outlasts_idle_timeout_and_deltas_extend_it() {
    for messages in [false, true] {
        let chunks_for_attempt: Vec<(String, usize)> = if messages {
            vec![
                (
                    frames(vec![
                        json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                    ]),
                    1,
                ),
                (
                    frames(vec![
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                    ]),
                    1,
                ),
                (
                    frames(vec![
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
                    ]),
                    1,
                ),
                (
                    frames(vec![
                        json!({"type":"content_block_stop","index":0}),
                        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                        json!({"type":"message_stop"}),
                    ]),
                    3,
                ),
            ]
        } else {
            vec![
                (
                    frames(vec![
                        json!({"type":"response.created","response":{"id":"r"}}),
                    ]),
                    1,
                ),
                (
                    frames(vec![
                        json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
                    ]),
                    1,
                ),
                (
                    frames(vec![
                        json!({"type":"response.output_text.delta","item_id":"m1","delta":"hi"}),
                    ]),
                    1,
                ),
                (
                    frames(vec![
                        json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"hi"}]}}),
                        json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
                    ]),
                    2,
                ),
            ]
        };
        let route = if messages { "/messages" } else { "/responses" };
        let (endpoint, _attempts, attempt_rx) = start_controlled_endpoint(route, false).await;
        let policy = RetryPolicy {
            attempts: 1,
            base_delay: Duration::ZERO,
            first_event_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(10),
            ..RetryPolicy::default()
        };
        let client = provider_client(messages, endpoint, policy);
        let completion = run_controlled(client.as_ref(), attempt_rx, async |mut ctrl| {
            let (_, chunks) = ctrl.next_attempt().await;
            let chunks = chunks.unwrap();
            // Step 0: preamble before first substantive event.
            chunks.send(chunks_for_attempt[0].0.clone()).unwrap();
            assert!(ctrl.wait_raw(chunks_for_attempt[0].1).await);
            // 15 s > 10 s idle_timeout, < 60 s first_event_timeout: proves FirstEvent outlasts idle_timeout.
            assert!(ctrl.advance(Duration::from_secs(15)).await);
            // Step 1: first substantive event transitions to Idle (10 s deadline).
            chunks.send(chunks_for_attempt[1].0.clone()).unwrap();
            assert!(ctrl.wait_raw(chunks_for_attempt[1].1).await);
            // 6 s < 10 s idle_timeout.
            assert!(ctrl.advance(Duration::from_secs(6)).await);
            // Step 2: text delta resets the 10 s idle_timeout.
            chunks.send(chunks_for_attempt[2].0.clone()).unwrap();
            assert!(ctrl.wait_raw(chunks_for_attempt[2].1).await);
            // Another 6 s (12 s total > 10 s idle_timeout): proves the delta extended idle_timeout.
            assert!(ctrl.advance(Duration::from_secs(6)).await);
            // Step 3: completion.
            chunks.send(chunks_for_attempt[3].0.clone()).unwrap();
            assert!(ctrl.wait_raw(chunks_for_attempt[3].1).await);
            drop(chunks);
        })
        .await
        .unwrap();
        assert_eq!(completion.items[0].assistant_text().as_deref(), Some("hi"));
    }
}

#[tokio::test]
async fn stalled_error_bodies_preserve_status_and_retry_after_classification() {
    for messages in [false, true] {
        for (status, expect_context_limit) in [(413, true), (429, false)] {
            let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let count = attempts.clone();
            let app = Router::new().route(
                if messages { "/messages" } else { "/responses" },
                post(move || {
                    let count = count.clone();
                    async move {
                        let attempt = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if !expect_context_limit && attempt > 0 {
                            return Response::builder()
                                .header("content-type", "text/event-stream")
                                .body(Body::from(completed(messages)))
                                .unwrap();
                        }
                        let stalled = futures_util::stream::unfold(false, |sent| async move {
                            if sent {
                                std::future::pending::<()>().await;
                            }
                            Some((Ok::<_, std::io::Error>("{".to_owned()), true))
                        });
                        let mut builder = Response::builder().status(status);
                        if status == 429 {
                            builder = builder.header("retry-after", "0");
                        }
                        builder.body(Body::from_stream(stalled)).unwrap()
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = Endpoint {
                base_url: format!("http://{}", listener.local_addr().unwrap()),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("test".into()),
            };
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let policy = RetryPolicy {
                attempts: 1,
                base_delay: Duration::ZERO,
                idle_timeout: Duration::from_millis(60),
                first_event_timeout: Duration::from_secs(2),
                rate_limit_window: Duration::from_secs(5),
                ..RetryPolicy::default()
            };
            let client = provider_client(messages, endpoint, policy);
            let (sink, mut events) = mpsc::channel(64);
            if expect_context_limit {
                let error = client.stream(&request(), sink).await.unwrap_err();
                assert!(
                    matches!(
                        error.downcast_ref::<RequestError>(),
                        Some(RequestError::ContextLimit(_))
                    ),
                    "messages={messages}: {error:#}"
                );
                assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
            } else {
                let completion =
                    tokio::time::timeout(Duration::from_secs(3), client.stream(&request(), sink))
                        .await
                        .expect("stalled 429 body must still retry as rate limited")
                        .unwrap();
                assert_eq!(
                    completion.items[0].assistant_text().as_deref(),
                    Some("recovered")
                );
                let mut saw_rate_limit = false;
                while let Ok(event) = events.try_recv() {
                    saw_rate_limit |= matches!(
                        event,
                        StreamEvent::Retry {
                            retry: Some(retry), ..
                        } if retry.rate_limited_since.is_some()
                    );
                }
                assert!(
                    saw_rate_limit,
                    "messages={messages}: expected rate-limit retry"
                );
            }
        }
    }
}

#[tokio::test]
async fn progress_keepalives_dialect_bridges_idle_gaps_up_to_cap() {
    let keepalive_dialect = Dialect {
        progress_keepalives: true,
        ..Dialect::default()
    };
    let preamble = frames(vec![
        json!({"type":"response.created","response":{"id":"r"}}),
        json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
    ]);
    let keepalive = ":keepalive\n\ndata: {\"type\":\"keepalive.probe\"}\n\n";
    let tail = frames(vec![
        json!({"type":"response.output_text.delta","item_id":"m1","delta":"done"}),
        json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"done"}]}}),
        json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
    ]);

    // Part 1: 6 keepalives 5 s apart bridge 35 s (> 3x the 10 s idle timeout) within the 60 s cap.
    let (endpoint, _attempts, attempt_rx) = start_controlled_endpoint("/responses", false).await;
    let policy = RetryPolicy {
        attempts: 1,
        base_delay: Duration::ZERO,
        idle_timeout: Duration::from_secs(10),
        first_event_timeout: Duration::from_secs(60),
        first_byte_timeout: Duration::from_secs(60),
        thinking_timeout: Duration::from_secs(60),
        ..RetryPolicy::default()
    };
    let client = HttpClient::new(endpoint, policy.clone())
        .unwrap()
        .with_dialect(keepalive_dialect.clone());
    let completion = run_controlled(&client, attempt_rx, async |mut ctrl| {
        let (_, chunks) = ctrl.next_attempt().await;
        let chunks = chunks.unwrap();
        chunks.send(preamble.clone()).unwrap();
        assert!(ctrl.wait_raw(2).await);
        for _ in 0..6 {
            assert!(ctrl.advance(Duration::from_secs(5)).await);
            chunks.send(keepalive.to_owned()).unwrap();
            assert!(ctrl.wait_raw(1).await);
        }
        assert!(ctrl.advance(Duration::from_secs(5)).await);
        chunks.send(tail.clone()).unwrap();
        assert!(ctrl.wait_raw(3).await);
        drop(chunks);
    })
    .await
    .unwrap();
    assert_eq!(
        completion.items[0].assistant_text().as_deref(),
        Some("done")
    );

    // Part 2: keepalives still stop at the request's silence cap (18 s).
    let (endpoint, _attempts, attempt_rx) = start_controlled_endpoint("/responses", false).await;
    let capped = HttpClient::new(
        endpoint,
        RetryPolicy {
            first_event_timeout: Duration::from_secs(18),
            first_byte_timeout: Duration::from_secs(18),
            thinking_timeout: Duration::from_secs(18),
            ..policy
        },
    )
    .unwrap()
    .with_dialect(keepalive_dialect);
    let before_preamble = tokio::time::Instant::now();
    let after_preamble = Arc::new(Mutex::new(None));
    let after_preamble_tx = after_preamble.clone();
    let error = run_controlled(&capped, attempt_rx, async |mut ctrl| {
        let (_, chunks) = ctrl.next_attempt().await;
        let chunks = chunks.unwrap();
        chunks.send(preamble.clone()).unwrap();
        assert!(ctrl.wait_raw(2).await);
        *after_preamble_tx.lock() = Some(tokio::time::Instant::now());
        // 3 keepalives at 5 s, 10 s, 15 s bridge past the 10 s idle timeout;
        // the 18 s cap MUST terminate the stream before 20 s while keepalives
        // remain active (an uncapped keepalive would extend the deadline to 25 s).
        for _ in 0..3 {
            assert!(ctrl.advance(Duration::from_secs(5)).await);
            chunks.send(keepalive.to_owned()).unwrap();
            assert!(ctrl.wait_raw(1).await);
        }
        assert!(
            !ctrl.advance(Duration::from_secs(5)).await,
            "18 s silence cap must end the stream before 20 s"
        );
    })
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("no model events"),
        "{error:#}"
    );
    let after_preamble = after_preamble.lock().expect("preamble delivered");
    assert!(
        before_preamble.elapsed() >= Duration::from_secs(18),
        "ended too early: {:?} < 18 s",
        before_preamble.elapsed()
    );
    assert!(
        after_preamble.elapsed() < Duration::from_secs(20),
        "ended too late: {:?} >= 20 s",
        after_preamble.elapsed()
    );
}

#[tokio::test]
async fn both_providers_use_thinking_timeout_while_reasoning_is_open_and_idle_timeout_after() {
    for messages in [false, true] {
        let heartbeat = if messages {
            ": keep-alive\n\nevent: ping\ndata: {\"type\":\"ping\"}\n\n".to_owned()
        } else {
            ": keep-alive\n\ndata: {\"type\":\"keepalive.probe\"}\n\n".to_owned()
        };
        let (
            thinking_open,
            thinking_open_frames,
            after_thinking_text_open,
            after_thinking_frames,
            thinking_tail,
            thinking_tail_frames,
        ) = if messages {
            (
                frames(vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
                ]),
                2,
                frames(vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
                ]),
                5,
                frames(vec![
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"deep thought"}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
                    json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"done"}}),
                    json!({"type":"content_block_stop","index":1}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                    json!({"type":"message_stop"}),
                ]),
                8,
            )
        } else {
            (
                frames(vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                    json!({"type":"response.output_item.added","item":{"type":"reasoning","id":"rs_1","summary":[]}}),
                ]),
                2,
                frames(vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                    json!({"type":"response.output_item.added","item":{"type":"reasoning","id":"rs_1","summary":[]}}),
                    json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[]}}),
                    json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
                ]),
                4,
                frames(vec![
                    json!({"type":"response.reasoning_summary_text.delta","item_id":"rs_1","delta":"deep thought"}),
                    json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"deep thought"}]}}),
                    json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
                    json!({"type":"response.output_text.delta","item_id":"m1","delta":"done"}),
                    json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"done"}]}}),
                    json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
                ]),
                6,
            )
        };
        let route = if messages { "/messages" } else { "/responses" };

        // Part 1: silence longer than idle_timeout (24 s > 10 s) succeeds while thinking is open (< 60 s).
        let (endpoint, attempts, attempt_rx) = start_controlled_endpoint(route, false).await;
        let policy = RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(5),
            first_event_timeout: Duration::from_secs(60),
            thinking_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(10),
            ..RetryPolicy::default()
        };
        let client = provider_client(messages, endpoint, policy);
        let completion = run_controlled(client.as_ref(), attempt_rx, async |mut ctrl| {
            let (_, chunks) = ctrl.next_attempt().await;
            let chunks = chunks.unwrap();
            chunks.send(thinking_open.clone()).unwrap();
            assert!(ctrl.wait_raw(thinking_open_frames).await);
            for _ in 0..2 {
                assert!(ctrl.advance(Duration::from_secs(12)).await);
                chunks.send(heartbeat.clone()).unwrap();
                assert!(ctrl.wait_raw(1).await);
            }
            assert!(ctrl.advance(Duration::from_secs(12)).await);
            chunks.send(thinking_tail.clone()).unwrap();
            assert!(ctrl.wait_raw(thinking_tail_frames).await);
            drop(chunks);
        })
        .await
        .unwrap();
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            completion
                .items
                .iter()
                .find_map(Item::assistant_text)
                .as_deref(),
            Some("done")
        );

        // Part 2: thinking timeout bounds open reasoning; idle timeout bounds post-thinking text.
        for (
            preamble,
            preamble_frames,
            max_attempts,
            thinking_timeout,
            idle_timeout,
            expected_timeout,
            expected,
        ) in [
            (
                thinking_open,
                thinking_open_frames,
                2,
                Duration::from_secs(10),
                Duration::from_secs(60),
                Duration::from_secs(10),
                "while thinking",
            ),
            // Messages pings bridge an idle gap only up to the request's
            // longest silence, here `thinking_timeout`; Responses `: keep-alive`
            // does not extend `idle_timeout`.
            (
                after_thinking_text_open,
                after_thinking_frames,
                1,
                Duration::from_secs(30),
                Duration::from_secs(10),
                if messages {
                    Duration::from_secs(30)
                } else {
                    Duration::from_secs(10)
                },
                "no model events",
            ),
        ] {
            let (endpoint, attempts, attempt_rx) = start_controlled_endpoint(route, false).await;
            let policy = RetryPolicy {
                attempts: max_attempts,
                base_delay: Duration::from_millis(5),
                first_event_timeout: thinking_timeout.max(idle_timeout),
                first_byte_timeout: thinking_timeout.max(idle_timeout),
                thinking_timeout,
                idle_timeout,
                ..RetryPolicy::default()
            };
            let client = provider_client(messages, endpoint, policy);
            let error = run_controlled(client.as_ref(), attempt_rx, async |ctrl| {
                drive_stalling_attempts(
                    ctrl,
                    max_attempts,
                    expected_timeout,
                    Some((
                        preamble.as_str(),
                        preamble_frames,
                        heartbeat.as_str(),
                        Duration::from_secs(4),
                    )),
                )
                .await;
            })
            .await
            .unwrap_err();
            let text = format!("{error:#}");
            assert!(text.contains(expected), "messages={messages}: {text}");
            assert_eq!(
                attempts.load(std::sync::atomic::Ordering::SeqCst),
                max_attempts as usize
            );
        }
    }
}

#[tokio::test]
async fn responses_keeps_thinking_timeout_while_reasoning_item_overlaps_another_item() {
    let preamble = frames(vec![
        json!({"type":"response.created","response":{"id":"r"}}),
        json!({"type":"response.output_item.added","item":{"type":"reasoning","id":"rs_1","summary":[]}}),
        json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
    ]);
    let heartbeat = ": keep-alive\n\ndata: {\"type\":\"keepalive.probe\"}\n\n";
    let tail = frames(vec![
        json!({"type":"response.reasoning_summary_text.delta","item_id":"rs_1","delta":"still thinking"}),
        json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"still thinking"}]}}),
        json!({"type":"response.output_text.delta","item_id":"m1","delta":"done"}),
        json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"done"}]}}),
        json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
    ]);
    let (endpoint, attempts, attempt_rx) = start_controlled_endpoint("/responses", false).await;
    let policy = RetryPolicy {
        attempts: 2,
        base_delay: Duration::from_millis(5),
        first_event_timeout: Duration::from_secs(60),
        thinking_timeout: Duration::from_secs(60),
        idle_timeout: Duration::from_secs(10),
        ..RetryPolicy::default()
    };
    let client = HttpClient::new(endpoint, policy).unwrap();
    let completion = run_controlled(&client, attempt_rx, async |mut ctrl| {
        let (_, chunks) = ctrl.next_attempt().await;
        let chunks = chunks.unwrap();
        chunks.send(preamble.clone()).unwrap();
        assert!(ctrl.wait_raw(3).await);
        // 24 s total silence (> 10 s idle_timeout, < 60 s thinking_timeout) while
        // the reasoning item overlaps the message item.
        for _ in 0..2 {
            assert!(ctrl.advance(Duration::from_secs(12)).await);
            chunks.send(heartbeat.to_owned()).unwrap();
            assert!(ctrl.wait_raw(1).await);
        }
        chunks.send(tail.clone()).unwrap();
        assert!(ctrl.wait_raw(5).await);
        drop(chunks);
    })
    .await
    .unwrap();
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        completion
            .items
            .iter()
            .find_map(Item::assistant_text)
            .as_deref(),
        Some("done")
    );
}

#[tokio::test]
async fn chat_completions_enforces_first_event_thinking_and_idle_timeouts_across_keepalives() {
    let thinking_preamble = frames(vec![
        json!({"choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"step 1"}}]}),
    ]);
    let heartbeat = ": keep-alive\n\ndata: {\"choices\":[]}\n\n";
    let thinking_tail = frames(vec![
        json!({"choices":[{"index":0,"delta":{"content":"done"}}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
    ]) + "data: [DONE]\n\n";

    // Part 1: silence longer than idle_timeout succeeds while reasoning_content is open.
    let (endpoint, attempts, attempt_rx) =
        start_controlled_endpoint("/chat/completions", false).await;
    let client = ChatClient::new(
        endpoint,
        RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(5),
            first_event_timeout: Duration::from_secs(60),
            thinking_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(10),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let completion = run_controlled(&client, attempt_rx, async |mut ctrl| {
        let (_, chunks) = ctrl.next_attempt().await;
        let chunks = chunks.unwrap();
        chunks.send(thinking_preamble.clone()).unwrap();
        assert!(ctrl.wait_raw(1).await);
        for _ in 0..2 {
            assert!(ctrl.advance(Duration::from_secs(12)).await);
            chunks.send(heartbeat.to_owned()).unwrap();
            assert!(ctrl.wait_raw(1).await);
        }
        chunks.send(thinking_tail.clone()).unwrap();
        assert!(ctrl.wait_raw(2).await);
        drop(chunks);
    })
    .await
    .unwrap();
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        completion
            .items
            .iter()
            .find_map(Item::assistant_text)
            .as_deref(),
        Some("done")
    );

    // Part 2: first_event, thinking, and idle timeouts all fire despite keepalives.
    let role_only = frames(vec![
        json!({"choices":[{"index":0,"delta":{"role":"assistant"}}]}),
    ]);
    let after_text = frames(vec![
        json!({"choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"step 1"}}]}),
        json!({"choices":[{"index":0,"delta":{"content":"hi"}}]}),
    ]);
    for (
        preamble,
        preamble_frames,
        max_attempts,
        first_event_timeout,
        thinking_timeout,
        idle_timeout,
        expected,
    ) in [
        (
            role_only,
            1,
            2,
            Duration::from_secs(10),
            Duration::from_secs(60),
            Duration::from_secs(60),
            "first stream event",
        ),
        (
            thinking_preamble,
            1,
            2,
            Duration::from_secs(60),
            Duration::from_secs(10),
            Duration::from_secs(60),
            "while thinking",
        ),
        (
            after_text,
            2,
            1,
            Duration::from_secs(60),
            Duration::from_secs(60),
            Duration::from_secs(10),
            "no model events",
        ),
    ] {
        let (endpoint, attempts, attempt_rx) =
            start_controlled_endpoint("/chat/completions", false).await;
        let client = ChatClient::new(
            endpoint,
            RetryPolicy {
                attempts: max_attempts,
                base_delay: Duration::from_millis(5),
                first_event_timeout,
                thinking_timeout,
                idle_timeout,
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let error = run_controlled(&client, attempt_rx, async |ctrl| {
            drive_stalling_attempts(
                ctrl,
                max_attempts,
                Duration::from_secs(10),
                Some((
                    preamble.as_str(),
                    preamble_frames,
                    heartbeat,
                    Duration::from_secs(4),
                )),
            )
            .await;
        })
        .await
        .unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains(expected), "{text}");
        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            max_attempts as usize
        );
    }
}

#[tokio::test]
async fn responses_ignores_unknown_events_for_semantic_deadlines() {
    // Part 1: unknown heartbeat events never extend first_event_timeout.
    let preamble = frames(vec![
        json!({"type":"response.created","response":{"id":"r"}}),
        json!({"type":"response.status_update","status":"queued"}),
    ]);
    let heartbeat = frames(vec![json!({"type":"heartbeat"})]);
    let (endpoint, attempts, attempt_rx) = start_controlled_endpoint("/responses", false).await;
    let client = HttpClient::new(
        endpoint,
        RetryPolicy {
            attempts: 1,
            base_delay: Duration::ZERO,
            first_event_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(60),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let error = run_controlled(&client, attempt_rx, async |ctrl| {
        drive_stalling_attempts(
            ctrl,
            1,
            Duration::from_secs(10),
            Some((
                preamble.as_str(),
                2,
                heartbeat.as_str(),
                Duration::from_secs(4),
            )),
        )
        .await;
    })
    .await
    .unwrap_err();
    let text = format!("{error:#}");
    assert!(text.contains("first stream event"), "{text}");
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Part 2: unknown events do not transition FirstEvent to Idle, so a 24 s wait
    // (> 10 s idle_timeout, < 60 s first_event_timeout) succeeds on attempt 1.
    let tail = frames(vec![
        json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
        json!({"type":"response.output_text.delta","item_id":"m1","delta":"done"}),
        json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"done"}]}}),
        json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
    ]);
    let keepalive = ": keep-alive\n\ndata: {\"type\":\"keepalive.probe\"}\n\n";
    let (endpoint, attempts, attempt_rx) = start_controlled_endpoint("/responses", false).await;
    let client = HttpClient::new(
        endpoint,
        RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(5),
            first_event_timeout: Duration::from_secs(60),
            thinking_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(10),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let completion = run_controlled(&client, attempt_rx, async |mut ctrl| {
        let (_, chunks) = ctrl.next_attempt().await;
        let chunks = chunks.unwrap();
        chunks.send(preamble.clone()).unwrap();
        assert!(ctrl.wait_raw(2).await);
        for _ in 0..2 {
            assert!(ctrl.advance(Duration::from_secs(12)).await);
            chunks.send(keepalive.to_owned()).unwrap();
            assert!(ctrl.wait_raw(1).await);
        }
        chunks.send(tail.clone()).unwrap();
        assert!(ctrl.wait_raw(4).await);
        drop(chunks);
    })
    .await
    .unwrap();
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        completion
            .items
            .iter()
            .find_map(Item::assistant_text)
            .as_deref(),
        Some("done")
    );
}

#[tokio::test]
async fn messages_pings_after_a_thinking_block_bridge_the_idle_gap_up_to_the_silence_cap() {
    let preamble = frames(vec![
        json!({"type":"message_start","message":{"id":"m","usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"plan"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
        json!({"type":"content_block_stop","index":0}),
    ]);
    let ping = "event: ping\ndata: {\"type\":\"ping\"}\n\n";
    let tool = frames(vec![
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"bash","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"ls\"}"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":1}}),
        json!({"type":"message_stop"}),
    ]);

    // Scaled 1:10 from production timings (120 s idle, 420 s thinking, 600 s silence cap):
    // 6 pings 3 s apart bridge 21 s (> 12 s idle timeout) after the thinking block closes.
    let policy = RetryPolicy {
        attempts: 4,
        base_delay: Duration::from_millis(5),
        idle_timeout: Duration::from_secs(12),
        thinking_timeout: Duration::from_secs(42),
        first_event_timeout: Duration::from_secs(42),
        first_byte_timeout: Duration::from_secs(60),
        ..RetryPolicy::default()
    };
    let (endpoint, attempts, attempt_rx) = start_controlled_endpoint("/messages", false).await;
    let client = MessagesClient::new(endpoint, policy.clone()).unwrap();
    let completion = run_controlled(&client, attempt_rx, async |mut ctrl| {
        let (_, chunks) = ctrl.next_attempt().await;
        let chunks = chunks.unwrap();
        chunks.send(preamble.clone()).unwrap();
        assert!(ctrl.wait_raw(5).await);
        for _ in 0..6 {
            assert!(ctrl.advance(Duration::from_secs(3)).await);
            chunks.send(ping.to_owned()).unwrap();
            assert!(ctrl.wait_raw(1).await);
        }
        assert!(ctrl.advance(Duration::from_secs(3)).await);
        chunks.send(tool.clone()).unwrap();
        assert!(ctrl.wait_raw(5).await);
        drop(chunks);
    })
    .await
    .unwrap();
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        completion
            .items
            .iter()
            .any(|item| matches!(item, Item::FunctionCall(call) if call.name == "bash")),
        "{:?}",
        completion.items
    );

    // Pings alone never keep a stream past the request's 60 s silence cap.
    let (endpoint, _attempts, attempt_rx) = start_controlled_endpoint("/messages", false).await;
    let client = MessagesClient::new(
        endpoint,
        RetryPolicy {
            attempts: 1,
            ..policy
        },
    )
    .unwrap();
    let before_preamble = tokio::time::Instant::now();
    let after_preamble = Arc::new(Mutex::new(None));
    let after_preamble_tx = after_preamble.clone();
    let error = run_controlled(&client, attempt_rx, async |mut ctrl| {
        let (_, chunks) = ctrl.next_attempt().await;
        let chunks = chunks.unwrap();
        chunks.send(preamble.clone()).unwrap();
        assert!(ctrl.wait_raw(5).await);
        *after_preamble_tx.lock() = Some(tokio::time::Instant::now());
        // 6 pings 9 s apart bridge to 54 s (4.5x idle timeout); the 60 s silence
        // cap MUST fire before 63 s while pings remain active (an uncapped ping
        // at 54 s would extend the deadline to 66 s).
        for _ in 0..6 {
            assert!(ctrl.advance(Duration::from_secs(9)).await);
            chunks.send(ping.to_owned()).unwrap();
            assert!(ctrl.wait_raw(1).await);
        }
        assert!(
            !ctrl.advance(Duration::from_secs(9)).await,
            "60 s silence cap must end the stream before 63 s"
        );
    })
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("no model events"),
        "{error:#}"
    );
    let after_preamble = after_preamble.lock().expect("preamble delivered");
    assert!(
        before_preamble.elapsed() >= Duration::from_secs(60),
        "ended too early: {:?} < 60 s",
        before_preamble.elapsed()
    );
    assert!(
        after_preamble.elapsed() < Duration::from_secs(63),
        "ended too late: {:?} >= 63 s",
        after_preamble.elapsed()
    );
}

#[derive(Clone, Default)]
struct CapturedWarn {
    fields: std::collections::BTreeMap<String, String>,
}

struct WarnCapture {
    events: Arc<Mutex<Vec<CapturedWarn>>>,
}

impl tracing::Subscriber for WarnCapture {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        struct Visitor(std::collections::BTreeMap<String, String>);
        impl tracing::field::Visit for Visitor {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                self.0.insert(field.name().to_owned(), value.to_string());
            }

            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_owned(), value.to_owned());
            }

            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_owned(), format!("{value:?}"));
            }
        }
        let mut visitor = Visitor(std::collections::BTreeMap::new());
        event.record(&mut visitor);
        self.events.lock().push(CapturedWarn { fields: visitor.0 });
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

async fn broken_chunk_server(raw_wire_response: Vec<u8>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        let header_end = loop {
            if let Some(at) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                break at + 4;
            }
            let count = socket.read(&mut buffer).await.unwrap();
            assert_ne!(count, 0);
            request.extend_from_slice(&buffer[..count]);
        };
        let head = String::from_utf8_lossy(&request[..header_end]).into_owned();
        let length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        while request.len() < header_end + length {
            let count = socket.read(&mut buffer).await.unwrap();
            assert_ne!(count, 0);
            request.extend_from_slice(&buffer[..count]);
        }
        socket.write_all(&raw_wire_response).await.unwrap();
        socket.flush().await.unwrap();
    });
    format!("http://{address}")
}

#[tokio::test(flavor = "current_thread")]
async fn all_wire_clients_preserve_stream_error_source_chain_and_log_safe_diagnostics() {
    let sentinel_body = "SENSITIVE_STREAM_PAYLOAD_9911";
    let sentinel_secret = "test-secret-token-8822";
    let sentinel_url_secret = "url-secret-7733";
    let sse_first_chunk = format!(
        "data: {}\n\n",
        json!({"type":"response.output_text.delta","item_id":"m1","delta":sentinel_body})
    );
    let gemini_first_chunk = format!(
        "data: {}\n\n",
        json!({"event_type":"interaction.created","interaction":{"id":sentinel_body}})
    );

    let wire_for = |chunk: &str, encoding: Option<&str>, req_id: &str, broken_tail: &str| {
        let enc_header = encoding
            .map(|value| format!("Content-Encoding: {value}\r\n"))
            .unwrap_or_default();
        format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/event-stream\r\n\
             {enc_header}\
             Transfer-Encoding: chunked\r\n\
             X-Request-Id: {req_id}\r\n\
             Connection: close\r\n\r\n\
             {:x}\r\n{chunk}\r\n\
             {broken_tail}",
            chunk.len(),
        )
        .into_bytes()
    };

    let truncated_tail = "400\r\ndata: {\"type\":\"partial";
    let bad_chunk_tail = "ZZZZ\r\n";

    struct Case<'a> {
        api: &'a str,
        expected_prefix: &'a str,
        wire_bytes: Vec<u8>,
        min_bytes: usize,
        expected_enc: Option<&'a str>,
        expected_req_id: &'a str,
        expected_cause_hint: &'a str,
    }

    let cases = [
        Case {
            api: "responses",
            expected_prefix: "stream read failed:",
            wire_bytes: wire_for(
                &sse_first_chunk,
                Some("identity"),
                "req-diag-42",
                truncated_tail,
            ),
            min_bytes: sse_first_chunk.len(),
            expected_enc: Some("identity"),
            expected_req_id: "req-diag-42",
            expected_cause_hint: "end of file",
        },
        Case {
            api: "chat",
            expected_prefix: "stream read failed:",
            wire_bytes: wire_for(
                &sse_first_chunk,
                Some("identity"),
                "req-diag-42",
                truncated_tail,
            ),
            min_bytes: sse_first_chunk.len(),
            expected_enc: Some("identity"),
            expected_req_id: "req-diag-42",
            expected_cause_hint: "end of file",
        },
        Case {
            api: "messages",
            expected_prefix: "stream read failed:",
            wire_bytes: wire_for(
                &sse_first_chunk,
                Some("identity"),
                "req-diag-42",
                truncated_tail,
            ),
            min_bytes: sse_first_chunk.len(),
            expected_enc: Some("identity"),
            expected_req_id: "req-diag-42",
            expected_cause_hint: "end of file",
        },
        Case {
            api: "interactions",
            expected_prefix: "Gemini stream read failed:",
            wire_bytes: wire_for(
                &gemini_first_chunk,
                Some("identity"),
                "req-diag-42",
                truncated_tail,
            ),
            min_bytes: gemini_first_chunk.len(),
            expected_enc: Some("identity"),
            expected_req_id: "req-diag-42",
            expected_cause_hint: "end of file",
        },
        Case {
            api: "responses",
            expected_prefix: "stream read failed:",
            wire_bytes: wire_for(&sse_first_chunk, None, "req-bad-chunk-99", bad_chunk_tail),
            min_bytes: sse_first_chunk.len(),
            expected_enc: None,
            expected_req_id: "req-bad-chunk-99",
            expected_cause_hint: "chunk",
        },
    ];

    for Case {
        api,
        expected_prefix,
        wire_bytes,
        min_bytes,
        expected_enc,
        expected_req_id,
        expected_cause_hint,
    } in cases
    {
        let raw_base_url = broken_chunk_server(wire_bytes).await;
        let expected_host = raw_base_url
            .strip_prefix("http://")
            .expect("loopback http URL")
            .to_owned();
        let base_url = format!("http://user:{sentinel_url_secret}@{expected_host}");
        let endpoint = Endpoint {
            base_url,
            auth: AuthScheme::Bearer,
            credential: Credential::Token(sentinel_secret.into()),
        };
        let policy = RetryPolicy {
            attempts: 1,
            base_delay: Duration::from_millis(1),
            idle_timeout: Duration::from_secs(5),
            ..RetryPolicy::default()
        };
        let client: Box<dyn ResponsesClient> = match api {
            "responses" => Box::new(HttpClient::new(endpoint, policy).unwrap()),
            "chat" => Box::new(ChatClient::new(endpoint, policy).unwrap()),
            "messages" => Box::new(MessagesClient::new(endpoint, policy).unwrap()),
            "interactions" => Box::new(
                river_pilot_harness::interactions::InteractionsClient::new(endpoint, policy)
                    .unwrap(),
            ),
            _ => unreachable!(),
        };

        let events = Arc::new(Mutex::new(Vec::new()));
        let _guard = tracing::subscriber::set_default(WarnCapture {
            events: Arc::clone(&events),
        });

        let (sink, _rx) = mpsc::channel(64);
        let error = client.stream(&request(), sink).await.unwrap_err();
        let message = format!("{error:#}");

        assert!(
            message.contains(expected_prefix),
            "{api} ({expected_req_id}): missing prefix in {message:?}"
        );
        // Must preserve the underlying hyper/io cause after reqwest's generic
        // "error decoding response body" wrapper.
        let after_decode = message
            .split_once("error decoding response body: ")
            .unwrap_or_else(|| {
                panic!(
                    "{api} ({expected_req_id}): expected error source chain after 'error decoding response body: ', got {message:?}"
                )
            })
            .1;
        assert!(
            !after_decode.starts_with("(after ") && !after_decode.trim().is_empty(),
            "{api} ({expected_req_id}): empty source cause in {message:?}"
        );
        assert!(
            after_decode
                .to_ascii_lowercase()
                .contains(expected_cause_hint),
            "{api} ({expected_req_id}): expected cause hint {expected_cause_hint:?} in {after_decode:?}"
        );
        assert!(
            !message.contains(sentinel_body)
                && !message.contains(sentinel_secret)
                && !message.contains(sentinel_url_secret),
            "{api}: leaked sensitive text in error: {message:?}"
        );

        let captured = events.lock().clone();
        let warn = captured
            .iter()
            .find(|e| {
                e.fields
                    .get("message")
                    .is_some_and(|m| m.contains("model response stream read failed"))
            })
            .unwrap_or_else(|| {
                panic!(
                    "{api} ({expected_req_id}): expected structured warn log, captured {:?}",
                    captured.iter().map(|e| &e.fields).collect::<Vec<_>>()
                )
            });
        assert_eq!(warn.fields.get("api").map(String::as_str), Some(api));
        assert_eq!(
            warn.fields.get("host").map(String::as_str),
            Some(expected_host.as_str())
        );
        assert_eq!(warn.fields.get("model").map(String::as_str), Some("test"));
        assert_eq!(warn.fields.get("status").map(String::as_str), Some("200"));
        assert_eq!(
            warn.fields.get("content_type").map(String::as_str),
            Some("text/event-stream")
        );
        assert_eq!(
            warn.fields.get("transfer_encoding").map(String::as_str),
            Some("chunked")
        );
        assert_eq!(
            warn.fields.get("request_id").map(String::as_str),
            Some(expected_req_id)
        );
        let expected_encoding = expected_enc.unwrap_or("-");
        assert_eq!(
            warn.fields.get("content_encoding").map(String::as_str),
            Some(expected_encoding)
        );
        let bytes_read: u64 = warn
            .fields
            .get("bytes_read")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        assert!(
            bytes_read >= min_bytes as u64,
            "{api}: expected bytes_read >= {min_bytes}, got {bytes_read}"
        );
        let chunks_read: u64 = warn
            .fields
            .get("chunks_read")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        assert!(
            chunks_read >= 1,
            "{api}: expected chunks_read >= 1, got {chunks_read}"
        );
        let logged_err = warn.fields.get("error").map(String::as_str).unwrap_or("");
        assert!(
            logged_err.contains("error decoding response body: ")
                && logged_err
                    .to_ascii_lowercase()
                    .contains(expected_cause_hint),
            "{api}: warn log missing source chain ({expected_cause_hint:?}): {logged_err:?}"
        );
        for val in warn.fields.values() {
            assert!(
                !val.contains(sentinel_body)
                    && !val.contains(sentinel_secret)
                    && !val.contains(sentinel_url_secret),
                "{api}: warn log leaked sensitive value: {val:?}"
            );
        }
    }
}
