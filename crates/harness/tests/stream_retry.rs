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
    for (failure, context_limit) in [
        (
            json!({"type":"response.failed","response":{"error":{"message":"too long","type":"server_error","code":"context_length_exceeded"}}}),
            true,
        ),
        (
            json!({"type":"error","error":{"message":"too long","type":"invalid_request_error","code":"context_length_exceeded"}}),
            true,
        ),
        (
            json!({"type":"error","error":{"message":"no credit","type":"server_error","code":"insufficient_quota"}}),
            false,
        ),
        (
            json!({"type":"response.failed","response":{"error":{"message":"bad image","type":"invalid_request_error","code":"not_a_known_code"}}}),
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
            assert!(
                matches!(error, Some(RequestError::Terminal(_))),
                "{failure}: {error:?}"
            );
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

async fn start_stalling_provider(
    messages: bool,
    preamble: Option<String>,
    heartbeat: String,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
    policy: RetryPolicy,
) -> Box<dyn ResponsesClient> {
    let app = Router::new().route(
        if messages { "/messages" } else { "/responses" },
        post(move || {
            let preamble = preamble.clone();
            let heartbeat = heartbeat.clone();
            let attempts = attempts.clone();
            async move {
                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let Some(preamble) = preamble else {
                    return std::future::pending::<Response<Body>>().await;
                };
                let chunks = futures_util::stream::unfold(false, move |sent| {
                    let preamble = preamble.clone();
                    let heartbeat = heartbeat.clone();
                    async move {
                        if !sent {
                            return Some((Ok::<_, std::io::Error>(preamble), true));
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        Some((Ok::<_, std::io::Error>(heartbeat), true))
                    }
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
    if messages {
        Box::new(MessagesClient::new(endpoint, policy).unwrap())
    } else {
        Box::new(HttpClient::new(endpoint, policy).unwrap())
    }
}

#[tokio::test]
async fn both_providers_enforce_semantic_timeouts_through_sse_keepalives_and_stalled_headers() {
    for messages in [false, true] {
        let heartbeat = if messages {
            ": keep-alive\n\nevent: ping\ndata: {\"type\":\"ping\"}\n\n".to_owned()
        } else {
            ": keep-alive\n\n".to_owned()
        };
        let (preamble_only, with_item) = if messages {
            (
                frames(vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                ]),
                frames(vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                ]),
            )
        } else {
            (
                frames(vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                    json!({"type":"response.in_progress","response":{"id":"r"}}),
                ]),
                frames(vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                    json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
                ]),
            )
        };
        for (preamble, max_attempts, first_event_timeout, idle_timeout, expected) in [
            (
                None,
                2,
                Duration::from_millis(80),
                Duration::from_secs(5),
                "response headers",
            ),
            (
                Some(preamble_only),
                2,
                Duration::from_millis(80),
                Duration::from_secs(5),
                "first stream event",
            ),
            // Messages pings bridge an idle gap only up to the request's
            // longest silence, here `first_event_timeout`.
            (
                Some(with_item),
                1,
                Duration::from_millis(300),
                Duration::from_millis(80),
                "no model events",
            ),
        ] {
            let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let policy = RetryPolicy {
                attempts: max_attempts,
                base_delay: Duration::ZERO,
                first_event_timeout,
                first_byte_timeout: first_event_timeout.max(idle_timeout),
                thinking_timeout: first_event_timeout.max(idle_timeout),
                idle_timeout,
                ..RetryPolicy::default()
            };
            let client = start_stalling_provider(
                messages,
                preamble,
                heartbeat.clone(),
                attempts.clone(),
                policy,
            )
            .await;
            let (sink, _events) = mpsc::channel(64);
            let error =
                tokio::time::timeout(Duration::from_secs(2), client.stream(&request(), sink))
                    .await
                    .expect("stalled headers or keepalives must not defeat semantic timeouts")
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
        let chunks_for_attempt: Vec<String> = if messages {
            vec![
                frames(vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                ]),
                frames(vec![
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                ]),
                frames(vec![
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
                ]),
                frames(vec![
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                    json!({"type":"message_stop"}),
                ]),
            ]
        } else {
            vec![
                frames(vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                ]),
                frames(vec![
                    json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
                ]),
                frames(vec![
                    json!({"type":"response.output_text.delta","item_id":"m1","delta":"hi"}),
                ]),
                frames(vec![
                    json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"hi"}]}}),
                    json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
                ]),
            ]
        };
        let app = Router::new().route(
            if messages { "/messages" } else { "/responses" },
            post(move || {
                let parts = chunks_for_attempt.clone();
                async move {
                    let stream = futures_util::stream::unfold(0usize, move |step| {
                        let parts = parts.clone();
                        async move {
                            let part = parts.get(step)?.clone();
                            let delay = match step {
                                0 => Duration::ZERO,
                                1 => Duration::from_millis(90),
                                _ => Duration::from_millis(35),
                            };
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                            Some((Ok::<_, std::io::Error>(part), step + 1))
                        }
                    });
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from_stream(stream))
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
        let policy = RetryPolicy {
            attempts: 1,
            base_delay: Duration::ZERO,
            first_event_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_millis(60),
            ..RetryPolicy::default()
        };
        let client: Box<dyn ResponsesClient> = if messages {
            Box::new(MessagesClient::new(endpoint, policy).unwrap())
        } else {
            Box::new(HttpClient::new(endpoint, policy).unwrap())
        };
        let (sink, _events) = mpsc::channel(64);
        let completion = client.stream(&request(), sink).await.unwrap();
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
            let client: Box<dyn ResponsesClient> = if messages {
                Box::new(MessagesClient::new(endpoint, policy).unwrap())
            } else {
                Box::new(HttpClient::new(endpoint, policy).unwrap())
            };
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
    let app = Router::new().route(
        "/responses",
        post(|| async {
            let stream = futures_util::stream::unfold(0u8, |step| async move {
                let chunk = match step {
                    0 => frames(vec![
                        json!({"type":"response.created","response":{"id":"r"}}),
                        json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
                    ]),
                    1..=6 => {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        ":keepalive\n\n".to_owned()
                    }
                    7 => {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        frames(vec![
                            json!({"type":"response.output_text.delta","item_id":"m1","delta":"done"}),
                            json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"done"}]}}),
                            json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
                        ])
                    }
                    _ => return None,
                };
                Some((Ok::<_, std::io::Error>(chunk), step + 1))
            });
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(stream))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint {
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        auth: AuthScheme::Bearer,
        credential: Credential::Token("test".into()),
    };
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let keepalive_dialect = Dialect {
        progress_keepalives: true,
        ..Dialect::default()
    };
    let policy = RetryPolicy {
        attempts: 1,
        base_delay: Duration::ZERO,
        idle_timeout: Duration::from_millis(60),
        first_event_timeout: Duration::from_secs(2),
        first_byte_timeout: Duration::from_secs(2),
        ..RetryPolicy::default()
    };
    let client = HttpClient::new(endpoint.clone(), policy.clone())
        .unwrap()
        .with_dialect(keepalive_dialect.clone());
    let (sink, _events) = mpsc::channel(64);
    let completion = client.stream(&request(), sink).await.unwrap();
    assert_eq!(
        completion.items[0].assistant_text().as_deref(),
        Some("done")
    );

    let capped = HttpClient::new(
        endpoint,
        RetryPolicy {
            first_event_timeout: Duration::from_millis(90),
            first_byte_timeout: Duration::from_millis(90),
            thinking_timeout: Duration::from_millis(90),
            ..policy
        },
    )
    .unwrap()
    .with_dialect(keepalive_dialect);
    let (sink, _events) = mpsc::channel(64);
    let error = capped.stream(&request(), sink).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("no model events"),
        "{error:#}"
    );
}

#[tokio::test]
async fn both_providers_use_thinking_timeout_while_reasoning_is_open_and_idle_timeout_after() {
    for messages in [false, true] {
        let heartbeat = if messages {
            ": keep-alive\n\nevent: ping\ndata: {\"type\":\"ping\"}\n\n".to_owned()
        } else {
            ": keep-alive\n\n".to_owned()
        };
        let (thinking_open, after_thinking_text_open, thinking_tail) = if messages {
            (
                frames(vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
                ]),
                frames(vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
                ]),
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
            )
        } else {
            (
                frames(vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                    json!({"type":"response.output_item.added","item":{"type":"reasoning","id":"rs_1","summary":[]}}),
                ]),
                frames(vec![
                    json!({"type":"response.created","response":{"id":"r"}}),
                    json!({"type":"response.output_item.added","item":{"type":"reasoning","id":"rs_1","summary":[]}}),
                    json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[]}}),
                    json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
                ]),
                frames(vec![
                    json!({"type":"response.reasoning_summary_text.delta","item_id":"rs_1","delta":"deep thought"}),
                    json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"deep thought"}]}}),
                    json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
                    json!({"type":"response.output_text.delta","item_id":"m1","delta":"done"}),
                    json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"done"}]}}),
                    json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
                ]),
            )
        };

        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = attempts.clone();
        let preamble = thinking_open.clone();
        let hb = heartbeat.clone();
        let app = Router::new().route(
            if messages { "/messages" } else { "/responses" },
            post(move || {
                let count = count.clone();
                let preamble = preamble.clone();
                let hb = hb.clone();
                let tail = thinking_tail.clone();
                async move {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let stream = futures_util::stream::unfold(0usize, move |step| {
                        let preamble = preamble.clone();
                        let hb = hb.clone();
                        let tail = tail.clone();
                        async move {
                            if step == 0 {
                                return Some((Ok::<_, std::io::Error>(preamble), 1));
                            }
                            if step <= 9 {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                                return Some((Ok::<_, std::io::Error>(hb), step + 1));
                            }
                            if step == 10 {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                                return Some((Ok::<_, std::io::Error>(tail), step + 1));
                            }
                            None
                        }
                    });
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from_stream(stream))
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
        let policy = RetryPolicy {
            attempts: 2,
            base_delay: Duration::ZERO,
            first_event_timeout: Duration::from_millis(600),
            thinking_timeout: Duration::from_millis(600),
            idle_timeout: Duration::from_millis(80),
            ..RetryPolicy::default()
        };
        let client: Box<dyn ResponsesClient> = if messages {
            Box::new(MessagesClient::new(endpoint, policy).unwrap())
        } else {
            Box::new(HttpClient::new(endpoint, policy).unwrap())
        };
        let (sink, _events) = mpsc::channel(64);
        let completion = client.stream(&request(), sink).await.unwrap();
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            completion
                .items
                .iter()
                .find_map(Item::assistant_text)
                .as_deref(),
            Some("done")
        );

        for (preamble, max_attempts, thinking_timeout, idle_timeout, expected) in [
            (
                thinking_open,
                2,
                Duration::from_millis(80),
                Duration::from_secs(5),
                "while thinking",
            ),
            // Messages pings bridge an idle gap only up to the request's
            // longest silence, here `thinking_timeout`.
            (
                after_thinking_text_open,
                1,
                Duration::from_millis(300),
                Duration::from_millis(80),
                "no model events",
            ),
        ] {
            let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let policy = RetryPolicy {
                attempts: max_attempts,
                base_delay: Duration::ZERO,
                first_event_timeout: thinking_timeout.max(idle_timeout),
                first_byte_timeout: thinking_timeout.max(idle_timeout),
                thinking_timeout,
                idle_timeout,
                ..RetryPolicy::default()
            };
            let client = start_stalling_provider(
                messages,
                Some(preamble),
                heartbeat.clone(),
                attempts.clone(),
                policy,
            )
            .await;
            let (sink, _events) = mpsc::channel(64);
            let error =
                tokio::time::timeout(Duration::from_secs(2), client.stream(&request(), sink))
                    .await
                    .expect("thinking and idle timeouts must bound keepalive streams")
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
    let tail = frames(vec![
        json!({"type":"response.reasoning_summary_text.delta","item_id":"rs_1","delta":"still thinking"}),
        json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"still thinking"}]}}),
        json!({"type":"response.output_text.delta","item_id":"m1","delta":"done"}),
        json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"done"}]}}),
        json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
    ]);
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = attempts.clone();
    let app = Router::new().route(
        "/responses",
        post(move || {
            let count = count.clone();
            let preamble = preamble.clone();
            let tail = tail.clone();
            async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let stream = futures_util::stream::unfold(0usize, move |step| {
                    let preamble = preamble.clone();
                    let tail = tail.clone();
                    async move {
                        if step == 0 {
                            return Some((Ok::<_, std::io::Error>(preamble), 1));
                        }
                        if step <= 9 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            return Some((
                                Ok::<_, std::io::Error>(": keep-alive\n\n".to_owned()),
                                step + 1,
                            ));
                        }
                        if step == 10 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            return Some((Ok::<_, std::io::Error>(tail), step + 1));
                        }
                        None
                    }
                });
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(stream))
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
    let policy = RetryPolicy {
        attempts: 2,
        base_delay: Duration::ZERO,
        first_event_timeout: Duration::from_millis(600),
        thinking_timeout: Duration::from_millis(600),
        idle_timeout: Duration::from_millis(80),
        ..RetryPolicy::default()
    };
    let client = HttpClient::new(endpoint, policy).unwrap();
    let (sink, _events) = mpsc::channel(64);
    let completion = client.stream(&request(), sink).await.unwrap();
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
    let thinking_tail = frames(vec![
        json!({"choices":[{"index":0,"delta":{"content":"done"}}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
    ]) + "data: [DONE]\n\n";
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = attempts.clone();
    let preamble = thinking_preamble.clone();
    let app = Router::new().route(
        "/chat/completions",
        post(move || {
            let count = count.clone();
            let preamble = preamble.clone();
            let tail = thinking_tail.clone();
            async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let stream = futures_util::stream::unfold(0usize, move |step| {
                    let preamble = preamble.clone();
                    let tail = tail.clone();
                    async move {
                        if step == 0 {
                            return Some((Ok::<_, std::io::Error>(preamble), 1));
                        }
                        if step <= 9 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            return Some((
                                Ok::<_, std::io::Error>(": keep-alive\n\n".to_owned()),
                                step + 1,
                            ));
                        }
                        if step == 10 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            return Some((Ok::<_, std::io::Error>(tail), step + 1));
                        }
                        None
                    }
                });
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(stream))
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
    let client = ChatClient::new(
        endpoint,
        RetryPolicy {
            attempts: 2,
            base_delay: Duration::ZERO,
            first_event_timeout: Duration::from_millis(600),
            thinking_timeout: Duration::from_millis(600),
            idle_timeout: Duration::from_millis(80),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let (sink, _events) = mpsc::channel(64);
    let completion = client.stream(&request(), sink).await.unwrap();
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        completion
            .items
            .iter()
            .find_map(Item::assistant_text)
            .as_deref(),
        Some("done")
    );

    let role_only = frames(vec![
        json!({"choices":[{"index":0,"delta":{"role":"assistant"}}]}),
    ]);
    let after_text = frames(vec![
        json!({"choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"step 1"}}]}),
        json!({"choices":[{"index":0,"delta":{"content":"hi"}}]}),
    ]);
    for (preamble, max_attempts, first_event_timeout, thinking_timeout, idle_timeout, expected) in [
        (
            role_only,
            2,
            Duration::from_millis(80),
            Duration::from_secs(5),
            Duration::from_secs(5),
            "first stream event",
        ),
        (
            thinking_preamble,
            2,
            Duration::from_secs(5),
            Duration::from_millis(80),
            Duration::from_secs(5),
            "while thinking",
        ),
        (
            after_text,
            1,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_millis(80),
            "no model events",
        ),
    ] {
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = attempts.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move || {
                let count = count.clone();
                let preamble = preamble.clone();
                async move {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let chunks = futures_util::stream::unfold(false, move |sent| {
                        let preamble = preamble.clone();
                        async move {
                            if !sent {
                                return Some((Ok::<_, std::io::Error>(preamble), true));
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            Some((Ok::<_, std::io::Error>(": keep-alive\n\n".to_owned()), true))
                        }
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
        let client = ChatClient::new(
            endpoint,
            RetryPolicy {
                attempts: max_attempts,
                base_delay: Duration::ZERO,
                first_event_timeout,
                thinking_timeout,
                idle_timeout,
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let (sink, _events) = mpsc::channel(64);
        let error = tokio::time::timeout(Duration::from_secs(2), client.stream(&request(), sink))
            .await
            .expect("chat keepalives must not defeat semantic timeouts")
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
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let client = start_stalling_provider(
        false,
        Some(frames(vec![
            json!({"type":"response.created","response":{"id":"r"}}),
            json!({"type":"response.status_update","status":"queued"}),
        ])),
        frames(vec![json!({"type":"heartbeat"})]),
        attempts.clone(),
        RetryPolicy {
            attempts: 1,
            base_delay: Duration::ZERO,
            first_event_timeout: Duration::from_millis(80),
            idle_timeout: Duration::from_secs(5),
            ..RetryPolicy::default()
        },
    )
    .await;
    let (sink, _events) = mpsc::channel(64);
    let error = tokio::time::timeout(Duration::from_secs(2), client.stream(&request(), sink))
        .await
        .expect("unknown heartbeat events must not defeat semantic timeouts")
        .unwrap_err();
    let text = format!("{error:#}");
    assert!(text.contains("first stream event"), "{text}");
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);

    let preamble = frames(vec![
        json!({"type":"response.created","response":{"id":"r"}}),
        json!({"type":"response.status_update","status":"queued"}),
    ]);
    let tail = frames(vec![
        json!({"type":"response.output_item.added","item":{"type":"message","id":"m1","role":"assistant","content":[]}}),
        json!({"type":"response.output_text.delta","item_id":"m1","delta":"done"}),
        json!({"type":"response.output_item.done","item":{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"done"}]}}),
        json!({"type":"response.completed","response":{"id":"r","usage":{}}}),
    ]);
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = attempts.clone();
    let app = Router::new().route(
        "/responses",
        post(move || {
            let count = count.clone();
            let preamble = preamble.clone();
            let tail = tail.clone();
            async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let stream = futures_util::stream::unfold(0usize, move |step| {
                    let preamble = preamble.clone();
                    let tail = tail.clone();
                    async move {
                        if step == 0 {
                            return Some((Ok::<_, std::io::Error>(preamble), 1));
                        }
                        if step <= 9 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            return Some((
                                Ok::<_, std::io::Error>(": keep-alive\n\n".to_owned()),
                                step + 1,
                            ));
                        }
                        if step == 10 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            return Some((Ok::<_, std::io::Error>(tail), step + 1));
                        }
                        None
                    }
                });
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(stream))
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
    let client = HttpClient::new(
        endpoint,
        RetryPolicy {
            attempts: 2,
            base_delay: Duration::ZERO,
            first_event_timeout: Duration::from_millis(600),
            thinking_timeout: Duration::from_millis(600),
            idle_timeout: Duration::from_millis(80),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let (sink, _events) = mpsc::channel(64);
    let completion = client.stream(&request(), sink).await.unwrap();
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

/// A Messages stream that closes a thinking block, sends `pings` pings
/// `PING` apart, then a tool call; `pings` of `None` pings forever.
async fn pinging_messages_provider(
    pings: Option<usize>,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
    policy: RetryPolicy,
) -> MessagesClient {
    const PING: Duration = Duration::from_millis(20);
    let preamble = frames(vec![
        json!({"type":"message_start","message":{"id":"m","usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"plan"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
        json!({"type":"content_block_stop","index":0}),
    ]);
    let tool = frames(vec![
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"bash","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"ls\"}"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":1}}),
        json!({"type":"message_stop"}),
    ]);
    let app = Router::new().route(
        "/messages",
        post(move || {
            attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let preamble = preamble.clone();
            let tool = tool.clone();
            async move {
                let stream = futures_util::stream::unfold(0usize, move |step| {
                    let preamble = preamble.clone();
                    let tool = tool.clone();
                    async move {
                        if step == 0 {
                            return Some((Ok::<_, std::io::Error>(preamble), 1));
                        }
                        tokio::time::sleep(PING).await;
                        let chunk = if pings.is_none_or(|pings| step <= pings) {
                            "event: ping\ndata: {\"type\":\"ping\"}\n\n".to_owned()
                        } else if pings == Some(step - 1) {
                            tool
                        } else {
                            return None;
                        };
                        Some((Ok::<_, std::io::Error>(chunk), step + 1))
                    }
                });
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(stream))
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
    MessagesClient::new(endpoint, policy).unwrap()
}

#[tokio::test]
async fn messages_pings_after_a_thinking_block_bridge_the_idle_gap_up_to_the_silence_cap() {
    // In seconds scaled to milliseconds: idle 120, thinking 420, pings every
    // 30 for 180 after the thinking block closes, then the tool call.
    let policy = RetryPolicy {
        attempts: 4,
        base_delay: Duration::ZERO,
        idle_timeout: Duration::from_millis(80),
        thinking_timeout: Duration::from_millis(280),
        first_event_timeout: Duration::from_millis(280),
        first_byte_timeout: Duration::from_millis(400),
        ..RetryPolicy::default()
    };
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let client = pinging_messages_provider(Some(6), attempts.clone(), policy.clone()).await;
    let (sink, _events) = mpsc::channel(64);
    let completion = client.stream(&request(), sink).await.unwrap();
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        completion
            .items
            .iter()
            .any(|item| matches!(item, Item::FunctionCall(call) if call.name == "bash")),
        "{:?}",
        completion.items
    );

    // Pings alone never keep a stream past the request's longest silence.
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let client = pinging_messages_provider(
        None,
        attempts.clone(),
        RetryPolicy {
            attempts: 1,
            ..policy
        },
    )
    .await;
    let (sink, _events) = mpsc::channel(64);
    let started = std::time::Instant::now();
    let error = tokio::time::timeout(Duration::from_secs(3), client.stream(&request(), sink))
        .await
        .expect("the silence cap must end a stream of pings")
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("no model events"),
        "{error:#}"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(400),
        "ended after {:?}, before the 400 ms silence cap",
        started.elapsed()
    );
}
