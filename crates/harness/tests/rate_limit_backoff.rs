//! Deterministic mock-server tests for per-account concurrency caps, RPM
//! limits, per-pod busy refusals, service pause (pre-stream and mid-stream
//! cut), mid-stream SSE rate-limit refusals, and generic 429/5xx/403
//! fallbacks across concurrent clients sharing one [`SharedBackoff`].
#![allow(
    clippy::disallowed_methods,
    reason = "tests start mock servers directly"
)]

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{StatusCode, header},
    response::Response,
    routing::post,
};
use parking_lot::Mutex;
use river_pilot_harness::{
    AuthScheme, BusyScope, ChatClient, Credential, Endpoint, HttpClient, InteractionsClient, Item,
    MessagesClient, ResponsesClient, RetryPolicy, SharedBackoff,
    responses::{Request, RequestError, Retry, StreamEvent},
};
use serde_json::{Value, json};
use tokio::sync::{Barrier, mpsc, watch};

fn say() -> Request {
    Request {
        model: "m".into(),
        instructions: "sys".into(),
        input: vec![Item::user_text("hi")],
        tools: vec![],
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    }
}

fn completed_sse(api: &str) -> String {
    match api {
        "responses" => concat!(
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"ok\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"ok\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"total_tokens\":15}}}\n\n"
        )
        .to_owned(),
        "messages" => concat!(
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"ok\",\"usage\":{\"input_tokens\":10}}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"done\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        )
        .to_owned(),
        "interactions" => concat!(
            "data: {\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"ok\",\"status\":\"in_progress\"}}\n\n",
            "data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"model_output\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"text\",\"text\":\"done\"}}\n\n",
            "data: {\"event_type\":\"step.stop\",\"index\":0}\n\n",
            "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"ok\",\"status\":\"completed\",\"usage\":{\"total_input_tokens\":10,\"total_output_tokens\":5,\"total_tokens\":15}}}\n\n"
        )
        .to_owned(),
        "chat" => concat!(
            "data: {\"id\":\"ok\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"done\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
            "data: [DONE]\n\n"
        )
        .to_owned(),
        other => unreachable!("{other}"),
    }
}

fn build_client(
    api: &str,
    base_url: String,
    policy: RetryPolicy,
    backoff: Option<Arc<SharedBackoff>>,
    provider: Option<&str>,
) -> Box<dyn ResponsesClient> {
    let endpoint = Endpoint {
        base_url,
        auth: AuthScheme::Bearer,
        credential: Credential::Token("key".into()),
    };
    let name = provider.map(str::to_owned);
    match api {
        "responses" => Box::new(
            HttpClient::new(endpoint, policy)
                .unwrap()
                .with_backoff(backoff)
                .with_provider_name(name),
        ),
        "messages" => Box::new(
            MessagesClient::new(endpoint, policy)
                .unwrap()
                .with_backoff(backoff)
                .with_provider_name(name),
        ),
        "interactions" => Box::new(
            InteractionsClient::new(endpoint, policy)
                .unwrap()
                .with_backoff(backoff)
                .with_provider_name(name),
        ),
        "chat" => Box::new(
            ChatClient::new(endpoint, policy)
                .unwrap()
                .with_backoff(backoff)
                .with_provider_name(name),
        ),
        other => unreachable!("{other}"),
    }
}

async fn run_stream(
    client: &dyn ResponsesClient,
) -> (
    anyhow::Result<river_pilot_harness::responses::Completion>,
    Vec<StreamEvent>,
) {
    let request = say();
    let (sink, mut rx) = mpsc::channel(256);
    let (result, events) = tokio::join!(client.stream(&request, sink), async move {
        let mut collected = Vec::new();
        while let Some(event) = rx.recv().await {
            collected.push(event);
        }
        collected
    });
    (result, events)
}

fn retries_of(events: &[StreamEvent]) -> Vec<Retry> {
    events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Retry {
                retry: Some(retry), ..
            } => Some(retry.clone()),
            _ => None,
        })
        .collect()
}

/// 12 parallel agents hitting a mock server enforcing an 8-stream per-account
/// concurrency cap (`429 rate_limited`, `Retry-After: 1`):
/// - Agents 1..=8 hold 8 concurrent streams open;
/// - Overflow agents receive 429, share one backoff gate, emit calm
///   `BusyScope::Account` status, and do not storm while slots stay full;
/// - A 13th agent launched mid-backoff waits on the shared gate with zero
///   initial refusal;
/// - Once the 8 streams finish, every agent completes without failing a turn.
#[tokio::test]
async fn account_concurrency_cap_with_12_parallel_agents_shares_backoff_without_retry_storm() {
    #[derive(Clone)]
    struct ConcurrencyServer {
        active: Arc<AtomicUsize>,
        max_seen_active: Arc<AtomicUsize>,
        refusals: Arc<AtomicUsize>,
        accepted: Arc<AtomicUsize>,
        release: watch::Receiver<bool>,
        filled: Arc<Barrier>,
    }

    async fn handle(State(state): State<ConcurrencyServer>) -> Response {
        let prev = state.active.fetch_add(1, Ordering::SeqCst);
        if prev >= 8 {
            state.active.fetch_sub(1, Ordering::SeqCst);
            state.refusals.fetch_add(1, Ordering::SeqCst);
            return Response::builder()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::RETRY_AFTER, "1")
                .body(Body::from(
                    json!({
                        "error": {
                            "code": "rate_limited",
                            "message": "too many concurrent requests for this account; retry shortly",
                            "retryable": true,
                            "retry_after_seconds": 1
                        }
                    })
                    .to_string(),
                ))
                .unwrap();
        }
        state.max_seen_active.fetch_max(prev + 1, Ordering::SeqCst);
        let slot = state.accepted.fetch_add(1, Ordering::SeqCst);
        let hold = slot < 8;
        let active = state.active.clone();
        let release = state.release.clone();
        let filled = state.filled.clone();
        let stream = futures_util::stream::unfold(
            (0u8, Some((active, release, filled))),
            move |(step, ctx)| async move {
                match step {
                    0 => Some((
                        Ok::<_, std::io::Error>(
                            "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\",\"id\":\"ok\",\"role\":\"assistant\",\"content\":[]}}\n\n".to_owned(),
                        ),
                        (1, ctx),
                    )),
                    1 => {
                        let (active, mut release, filled) = ctx.unwrap();
                        if hold {
                            filled.wait().await;
                            let _ = release.wait_for(|released| *released).await;
                        }
                        let body = completed_sse("responses");
                        active.fetch_sub(1, Ordering::SeqCst);
                        Some((Ok(body), (2, None)))
                    }
                    _ => None,
                }
            },
        );
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap()
    }

    let (release_tx, release_rx) = watch::channel(false);
    let state = ConcurrencyServer {
        active: Arc::new(AtomicUsize::new(0)),
        max_seen_active: Arc::new(AtomicUsize::new(0)),
        refusals: Arc::new(AtomicUsize::new(0)),
        accepted: Arc::new(AtomicUsize::new(0)),
        release: release_rx,
        // 8 held streams + the test driver waiting until all 8 are open.
        filled: Arc::new(Barrier::new(9)),
    };
    let app = Router::new()
        .route("/v1/responses", post(handle))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let shared = Arc::new(SharedBackoff::with_timings(
        Duration::from_secs(30),
        Duration::from_millis(150),
    ));
    let policy = RetryPolicy {
        base_delay: Duration::from_millis(50),
        rate_limit_window: Duration::from_secs(30),
        ..RetryPolicy::default()
    };

    // Start 8 streams first and wait deterministically until all 8 occupy the
    // server's concurrency slots.
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let client = build_client(
            "responses",
            base_url.clone(),
            policy.clone(),
            Some(shared.clone()),
            Some("Example"),
        );
        tasks.push(tokio::spawn(
            async move { run_stream(client.as_ref()).await },
        ));
    }
    state.filled.wait().await;
    assert_eq!(state.active.load(Ordering::SeqCst), 8);
    assert_eq!(state.refusals.load(Ordering::SeqCst), 0);

    // Launch 4 overflow agents simultaneously against the full 8-stream cap.
    let overflow_started = Instant::now();
    for _ in 0..4 {
        let client = build_client(
            "responses",
            base_url.clone(),
            policy.clone(),
            Some(shared.clone()),
            Some("Example"),
        );
        tasks.push(tokio::spawn(
            async move { run_stream(client.as_ref()).await },
        ));
    }

    // Wait until the shared gate enters backoff from the overflow wave.
    let wait_busy = tokio::time::timeout(Duration::from_secs(3), async {
        while !shared.is_busy() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(wait_busy.is_ok(), "shared backoff gate became busy");
    let refusals_after_initial_wave = state.refusals.load(Ordering::SeqCst);
    assert!(refusals_after_initial_wave >= 1);

    // Launch a 13th agent *while* shared backoff is active: it must wait on
    // the shared gate without hitting the server right away.
    let late_client = build_client(
        "responses",
        base_url.clone(),
        policy.clone(),
        Some(shared.clone()),
        Some("Example"),
    );
    tasks.push(tokio::spawn(async move {
        run_stream(late_client.as_ref()).await
    }));
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        state.refusals.load(Ordering::SeqCst),
        refusals_after_initial_wave,
        "13th agent launched during shared backoff must not send an immediate doomed request"
    );

    // Release the 8 open streams after 600ms (still inside the 1s Retry-After
    // window, so overflow agents all respect Retry-After and then succeed).
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = release_tx.send(true);

    let mut overflow_retries = Vec::new();
    for (idx, task) in tasks.into_iter().enumerate() {
        let (result, events) = task.await.unwrap();
        let completion = result.unwrap_or_else(|error| panic!("agent {idx} failed: {error:#}"));
        assert_eq!(
            completion.items[0].assistant_text().as_deref(),
            Some("done")
        );
        if idx >= 8 {
            overflow_retries.extend(retries_of(&events));
        }
    }

    assert!(
        overflow_started.elapsed() >= Duration::from_secs(1),
        "overflow agents respected Retry-After: 1"
    );
    assert_eq!(state.max_seen_active.load(Ordering::SeqCst), 8);
    assert!(
        !overflow_retries.is_empty(),
        "overflow agents emitted retry status events"
    );
    assert!(overflow_retries.iter().all(|retry| {
        retry.provider.as_deref() == Some("Example")
            && retry.busy_scope == Some(BusyScope::Account)
            && retry.rate_limited_since.is_some()
            && retry.max_attempts == 0
    }));
    // No retry storm: at most the initial simultaneous overflow wave (<= 4)
    // plus at most 1 follow-up refusal across all 5 waiting agents.
    let total_refusals = state.refusals.load(Ordering::SeqCst);
    assert!(
        total_refusals <= 5,
        "expected no retry storm across 5 waiting agents, saw {total_refusals} refusals"
    );
}

/// Per-account RPM cap (`429 rate_limited`, `Retry-After: 1`) across parallel
/// agents shares one backoff window and honors `Retry-After`.
#[tokio::test]
async fn account_rpm_cap_honors_retry_after_and_shares_backoff_across_parallel_agents() {
    let unlock_at = Arc::new(Mutex::new(None::<Instant>));
    let requests = Arc::new(AtomicUsize::new(0));
    let refusals = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/v1/responses",
        post({
            let unlock_at = unlock_at.clone();
            let requests = requests.clone();
            let refusals = refusals.clone();
            move || {
                let unlock_at = unlock_at.clone();
                let requests = requests.clone();
                let refusals = refusals.clone();
                async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    let mut gate = unlock_at.lock();
                    let until = *gate.get_or_insert_with(|| Instant::now() + Duration::from_secs(1));
                    if Instant::now() < until {
                        refusals.fetch_add(1, Ordering::SeqCst);
                        return Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(header::RETRY_AFTER, "1")
                            .body(Body::from(
                                json!({
                                    "error": {
                                        "code": "rate_limited",
                                        "message": "too many requests for this account; retry shortly",
                                        "retryable": true,
                                        "retry_after_seconds": 1
                                    }
                                })
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(completed_sse("responses")))
                        .unwrap()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let shared = Arc::new(SharedBackoff::with_timings(
        Duration::from_secs(30),
        Duration::from_millis(100),
    ));
    let policy = RetryPolicy {
        base_delay: Duration::from_millis(50),
        rate_limit_window: Duration::from_secs(30),
        ..RetryPolicy::default()
    };

    // First agent trips the RPM cap.
    let first = build_client(
        "responses",
        base_url.clone(),
        policy.clone(),
        Some(shared.clone()),
        Some("Example"),
    );
    let started = Instant::now();
    let first_task = tokio::spawn(async move { run_stream(first.as_ref()).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !shared.is_busy() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first agent tripped RPM cap");
    assert_eq!(refusals.load(Ordering::SeqCst), 1);

    // Launch 5 sibling agents while the account is RPM-backed-off.
    let mut sibling_tasks = Vec::new();
    for _ in 0..5 {
        let client = build_client(
            "responses",
            base_url.clone(),
            policy.clone(),
            Some(shared.clone()),
            Some("Example"),
        );
        sibling_tasks.push(tokio::spawn(
            async move { run_stream(client.as_ref()).await },
        ));
    }

    let (first_res, first_events) = first_task.await.unwrap();
    first_res.unwrap();
    for task in sibling_tasks {
        let (res, events) = task.await.unwrap();
        res.unwrap();
        let retries = retries_of(&events);
        assert!(!retries.is_empty(), "sibling waited on shared backoff gate");
        assert!(retries.iter().all(|retry| {
            retry.provider.as_deref() == Some("Example")
                && retry.busy_scope == Some(BusyScope::Account)
                && retry.rate_limited_since.is_some()
        }));
    }
    assert!(!retries_of(&first_events).is_empty());
    assert!(started.elapsed() >= Duration::from_secs(1));
    // All 5 siblings waited on the shared gate instead of sending doomed RPM
    // requests during the 1s window.
    assert_eq!(
        refusals.load(Ordering::SeqCst),
        1,
        "only the first request hit 429; 5 siblings waited on shared backoff"
    );
}

/// Per-pod / replica capacity refusal (`503 busy`, `Retry-After: 0`) from a
/// service that names no repeatable header, so every 503 may be repeated:
/// retried past the normal 2-attempt budget as an outage, within the outage
/// window, across all 4 wire APIs.
#[tokio::test]
async fn per_pod_busy_503_retries_past_attempt_budget_as_an_outage_on_all_clients() {
    for api in ["responses", "messages", "interactions", "chat"] {
        let calls = Arc::new(AtomicUsize::new(0));
        let api_owned = api.to_owned();
        let app = Router::new().fallback({
            let calls = calls.clone();
            move || {
                let calls = calls.clone();
                let api = api_owned.clone();
                async move {
                    if calls.fetch_add(1, Ordering::SeqCst) < 5 {
                        return Response::builder()
                            .status(StatusCode::SERVICE_UNAVAILABLE)
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(header::RETRY_AFTER, "0")
                            .body(Body::from(
                                json!({
                                    "error": {
                                        "code": "busy",
                                        "message": "Service is busy; retry shortly",
                                        "retryable": true,
                                        "retry_after_seconds": 0
                                    }
                                })
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(completed_sse(&api)))
                        .unwrap()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let shared = Arc::new(SharedBackoff::with_timings(
            Duration::from_secs(30),
            Duration::from_millis(5),
        ));
        let policy = RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(10),
            rate_limit_window: Duration::from_secs(30),
            ..RetryPolicy::default()
        };
        let client = build_client(api, base_url, policy, Some(shared), Some("Example"));
        let (result, events) = run_stream(client.as_ref()).await;
        let completion = result.unwrap_or_else(|error| panic!("{api}: {error:#}"));
        assert_eq!(
            completion.items[0].assistant_text().as_deref(),
            Some("done")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 6, "{api}");
        let retries = retries_of(&events);
        assert_eq!(retries.len(), 5, "{api}: {retries:?}");
        assert!(retries.iter().all(|retry| {
            retry.max_attempts == 0
                && retry.unreachable_since.is_some()
                && retry.provider.as_deref() == Some("Example")
                && retry.busy_scope.is_none()
        }));
    }
}

/// Global pause (`503 service_paused`, `retryable: false`, no `Retry-After`)
/// never retries on any wire API, wakes sleeping backoff waiters immediately,
/// suppresses hammering across parallel agents during the cooldown, and
/// recovers cleanly once unpaused after cooldown.
#[tokio::test]
async fn global_pause_pre_stream_never_retries_and_suppresses_hammering_until_cooldown() {
    let paused = Arc::new(AtomicBool::new(true));
    let requests = Arc::new(AtomicUsize::new(0));
    let app = Router::new().fallback({
        let paused = paused.clone();
        let requests = requests.clone();
        move || {
            let paused = paused.clone();
            let requests = requests.clone();
            async move {
                requests.fetch_add(1, Ordering::SeqCst);
                if paused.load(Ordering::SeqCst) {
                    return Response::builder()
                        .status(StatusCode::SERVICE_UNAVAILABLE)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "error": {
                                    "code": "service_paused",
                                    "message": "Free tier is temporarily paused. Try again later, or add your own provider in Settings meanwhile.",
                                    "retryable": false,
                                    "retry_after_seconds": null
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(completed_sse("responses")))
                    .unwrap()
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // Every wire API tries exactly once and classifies as `RequestError::Paused`.
    for api in ["responses", "messages", "interactions", "chat"] {
        let before = requests.load(Ordering::SeqCst);
        let client = build_client(api, base_url.clone(), RetryPolicy::default(), None, None);
        let (result, events) = run_stream(client.as_ref()).await;
        let error = result
            .unwrap_err()
            .downcast::<RequestError>()
            .expect("RequestError");
        assert!(
            matches!(error, RequestError::Paused { ref message, .. } if message.contains("temporarily paused")),
            "{api}: {error:?}"
        );
        assert_eq!(
            requests.load(Ordering::SeqCst),
            before + 1,
            "{api}: no retry"
        );
        assert!(retries_of(&events).is_empty(), "{api}: no retry status");
    }

    // Shared pause cooldown suppresses 9 sibling agents completely (zero HTTP calls).
    // Pre-build every client before starting the cooldown so client/TLS construction
    // under load cannot outrun the pause window.
    let shared = Arc::new(SharedBackoff::new());
    let lead = build_client(
        "responses",
        base_url.clone(),
        RetryPolicy::default(),
        Some(shared.clone()),
        Some("Example"),
    );
    let sibling_clients: Vec<_> = (0..9)
        .map(|_| {
            build_client(
                "responses",
                base_url.clone(),
                RetryPolicy::default(),
                Some(shared.clone()),
                Some("Example"),
            )
        })
        .collect();
    let recovered = build_client(
        "responses",
        base_url,
        RetryPolicy::default(),
        Some(shared.clone()),
        Some("Example"),
    );
    let before = requests.load(Ordering::SeqCst);
    let (res, _) = run_stream(lead.as_ref()).await;
    assert!(matches!(
        res.unwrap_err().downcast_ref::<RequestError>(),
        Some(RequestError::Paused { .. })
    ));
    assert_eq!(requests.load(Ordering::SeqCst), before + 1);

    let mut siblings = Vec::with_capacity(sibling_clients.len());
    for client in sibling_clients {
        siblings.push(tokio::spawn(
            async move { run_stream(client.as_ref()).await },
        ));
    }
    for task in siblings {
        let (res, events) = task.await.unwrap();
        assert!(matches!(
            res.unwrap_err().downcast_ref::<RequestError>(),
            Some(RequestError::Paused { .. })
        ));
        assert!(retries_of(&events).is_empty());
    }
    assert_eq!(
        requests.load(Ordering::SeqCst),
        before + 1,
        "9 sibling agents during pause cooldown sent zero HTTP requests"
    );

    // Once unpaused and cooldown elapses, the same gate recovers cleanly.
    assert!(shared.is_paused());
    paused.store(false, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(
        river_pilot_harness::backoff::DEFAULT_PAUSE_COOLDOWN + Duration::from_secs(1),
    )
    .await;
    tokio::time::resume();
    let (res, _) = run_stream(recovered.as_ref()).await;
    res.unwrap();
    assert!(!shared.is_paused());
}

/// Mid-stream cut across 8 active SSE streams (simulating the 30s pause sweep
/// closing open connections) followed by `503 service_paused`:
/// - Partial streamed text and tool calls are discarded (`discard: true`) and
///   no `Completed` / `Usage` event is emitted;
/// - When the first post-cut probe hits `service_paused`, sleeping siblings
///   wake immediately out of backoff via the shared pause gate and fail fast
///   without sending another HTTP request.
#[tokio::test]
async fn mid_stream_cut_into_service_paused_discards_partial_output_and_stops_without_hammering() {
    let paused = Arc::new(AtomicBool::new(false));
    let post_pause_requests = Arc::new(AtomicUsize::new(0));
    let (siblings_cut_tx, siblings_cut_rx) = watch::channel(false);
    let (probe_cut_tx, probe_cut_rx) = watch::channel(false);

    let make_handler = |cut_rx: watch::Receiver<bool>| {
        let paused = paused.clone();
        let post_pause_requests = post_pause_requests.clone();
        move || {
            let paused = paused.clone();
            let post_pause_requests = post_pause_requests.clone();
            let cut_rx = cut_rx.clone();
            async move {
                if paused.load(Ordering::SeqCst) {
                    post_pause_requests.fetch_add(1, Ordering::SeqCst);
                    return Response::builder()
                        .status(StatusCode::SERVICE_UNAVAILABLE)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "error": {
                                    "code": "service_paused",
                                    "message": "Inference is temporarily paused.",
                                    "retryable": false,
                                    "retry_after_seconds": null
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap();
                }
                let stream = futures_util::stream::unfold(
                    (0u8, Some(cut_rx)),
                    move |(step, ctx)| async move {
                        match step {
                            0 => Some((
                                Ok::<_, std::io::Error>(concat!(
                                    "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\",\"id\":\"partial-msg\",\"role\":\"assistant\",\"content\":[]}}\n\n",
                                    "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"partial-msg\",\"delta\":\"partial\"}\n\n"
                                ).to_owned()),
                                (1, ctx),
                            )),
                            1 => {
                                let mut cut_rx = ctx.unwrap();
                                let _ = cut_rx.wait_for(|cut| *cut).await;
                                Some((
                                    Err(std::io::Error::new(
                                        std::io::ErrorKind::ConnectionReset,
                                        "stream cut",
                                    )),
                                    (2, None),
                                ))
                            }
                            _ => None,
                        }
                    },
                );
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(stream))
                    .unwrap()
            }
        }
    };

    let app = Router::new()
        .route("/probe/responses", post(make_handler(probe_cut_rx)))
        .route("/sibling/responses", post(make_handler(siblings_cut_rx)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let probe_base_url = format!("http://{addr}/probe");
    let sibling_base_url = format!("http://{addr}/sibling");
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let shared = Arc::new(SharedBackoff::with_timings(
        Duration::from_secs(30),
        Duration::from_millis(100),
    ));
    let probe_policy = RetryPolicy {
        attempts: 4,
        base_delay: Duration::ZERO,
        ..RetryPolicy::default()
    };
    let sibling_policy = RetryPolicy {
        attempts: 4,
        base_delay: Duration::from_secs(30),
        ..RetryPolicy::default()
    };

    let (partial_tx, mut partial_rx) = mpsc::channel::<()>(8);
    let (sibling_retrying_tx, mut sibling_retrying_rx) = mpsc::channel::<()>(7);

    let mut tasks = Vec::with_capacity(8);
    for idx in 0..8 {
        let is_probe = idx == 0;
        let client = build_client(
            "responses",
            if is_probe {
                probe_base_url.clone()
            } else {
                sibling_base_url.clone()
            },
            if is_probe {
                probe_policy.clone()
            } else {
                sibling_policy.clone()
            },
            Some(shared.clone()),
            Some("Example"),
        );
        let partial_tx = partial_tx.clone();
        let retry_tx = (!is_probe).then(|| sibling_retrying_tx.clone());
        tasks.push(tokio::spawn(async move {
            let request = say();
            let (sink, mut rx) = mpsc::channel(256);
            let mut saw_partial = false;
            let mut saw_retry = false;
            let (result, events) = tokio::join!(client.stream(&request, sink), async move {
                let mut collected = Vec::new();
                while let Some(event) = rx.recv().await {
                    if !saw_partial
                        && matches!(&event, StreamEvent::TextDelta { delta, .. } if delta == "partial")
                    {
                        saw_partial = true;
                        let _ = partial_tx.try_send(());
                    }
                    if !saw_retry
                        && matches!(&event, StreamEvent::Retry { discard: true, retry: Some(_), .. })
                    {
                        saw_retry = true;
                        if let Some(tx) = &retry_tx {
                            let _ = tx.try_send(());
                        }
                    }
                    collected.push(event);
                }
                collected
            });
            (result, events)
        }));
    }

    // Wait until every client has observed partial output before cutting streams,
    // so a TCP RST cannot overtake unread partial frames.
    for _ in 0..8 {
        tokio::time::timeout(Duration::from_secs(5), partial_rx.recv())
            .await
            .expect("all 8 streams received partial output")
            .expect("partial channel open");
    }

    // Flip pause and cut the 7 sibling streams so they enter their 30s backoff wait.
    paused.store(true, Ordering::SeqCst);
    let _ = siblings_cut_tx.send(true);
    for _ in 0..7 {
        tokio::time::timeout(Duration::from_secs(5), sibling_retrying_rx.recv())
            .await
            .expect("all 7 siblings observed cut and entered retry backoff")
            .expect("retry channel open");
    }

    // Cut the probe stream: it hits `503 service_paused`, records the shared pause,
    // and wakes all 7 sleeping siblings immediately without waiting out 30s.
    let _ = probe_cut_tx.send(true);

    for (idx, task) in tasks.into_iter().enumerate() {
        let (result, events) = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("shared pause woke sleeping sibling before its 30s backoff")
            .unwrap();
        assert!(
            matches!(
                result.unwrap_err().downcast_ref::<RequestError>(),
                Some(RequestError::Paused { .. })
            ),
            "stream {idx} should end as Paused"
        );
        assert!(
            events.iter().any(
                |event| matches!(event, StreamEvent::TextDelta { delta, .. } if delta == "partial")
            ),
            "stream {idx} observed partial output before cut"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, StreamEvent::Retry { discard: true, .. })),
            "stream {idx} discarded partial output"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, StreamEvent::Completed { .. })),
            "stream {idx} never reported Completed usage"
        );
    }

    assert_eq!(
        post_pause_requests.load(Ordering::SeqCst),
        1,
        "only the single probe hit the paused server while all 7 sleeping siblings woke and exited without HTTP requests"
    );
}

/// Mid-stream SSE rate-limit failure (`response.failed` with
/// `rate_limit_exceeded` on Responses, `error` with `overloaded_error` on
/// Messages) discards partial output, shares backoff, and recovers on retry
/// with only the successful attempt's usage.
#[tokio::test]
async fn mid_stream_sse_rate_limit_discards_partial_output_and_recovers() {
    for (api, partial_then_error, expected_scope) in [
        (
            "responses",
            concat!(
                "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\",\"id\":\"partial\",\"role\":\"assistant\",\"content\":[]}}\n\n",
                "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"partial\",\"delta\":\"partial\"}\n\n",
                "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"busy\"}}}\n\n"
            ),
            BusyScope::Account,
        ),
        (
            "messages",
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"partial\",\"usage\":{\"input_tokens\":10}}}\n\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
                "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"overloaded\"}}\n\n"
            ),
            BusyScope::Service,
        ),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let api_owned = api.to_owned();
        let app = Router::new().fallback({
            let calls = calls.clone();
            move || {
                let calls = calls.clone();
                let api = api_owned.clone();
                async move {
                    let body = if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        partial_then_error.to_owned()
                    } else {
                        completed_sse(&api)
                    };
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(body))
                        .unwrap()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let shared = Arc::new(SharedBackoff::with_timings(
            Duration::from_secs(30),
            Duration::from_millis(5),
        ));
        let policy = RetryPolicy {
            base_delay: Duration::from_millis(10),
            rate_limit_window: Duration::from_secs(10),
            ..RetryPolicy::default()
        };
        let client = build_client(api, base_url, policy, Some(shared), Some("Example"));
        let (result, events) = run_stream(client.as_ref()).await;
        let completion = result.unwrap();
        assert_eq!(completion.items.len(), 1, "{api}");
        assert_eq!(
            completion.items[0].assistant_text().as_deref(),
            Some("done")
        );
        assert_eq!(completion.usage.total_tokens, 15, "{api}");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "{api}");
        let retries = retries_of(&events);
        assert_eq!(retries.len(), 1, "{api}: {retries:?}");
        assert_eq!(retries[0].busy_scope, Some(expected_scope), "{api}");
        assert_eq!(retries[0].provider.as_deref(), Some("Example"), "{api}");
        let completed_count = events
            .iter()
            .filter(|event| matches!(event, StreamEvent::Completed { .. }))
            .count();
        assert_eq!(
            completed_count, 1,
            "{api}: only final attempt reports usage"
        );
        assert!(events.iter().any(|event| {
            matches!(
                event,
                StreamEvent::Retry {
                    retry: Some(_),
                    discard: true
                }
            )
        }));
    }
}

/// Consecutive mid-stream SSE rate-limit failures (`200 OK` followed by
/// `response.failed` / `rate_limit_exceeded`) preserve `busy_streak` and back
/// off exponentially rather than resetting to streak 1 on HTTP 200 headers.
#[tokio::test]
async fn consecutive_mid_stream_sse_rate_limits_escalate_exponentially_with_shared_backoff() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/v1/responses",
        post({
            let calls = calls.clone();
            move || {
                let calls = calls.clone();
                async move {
                    let body = if calls.fetch_add(1, Ordering::SeqCst) < 4 {
                        concat!(
                            "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\",\"id\":\"partial\",\"role\":\"assistant\",\"content\":[]}}\n\n",
                            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"busy\"}}}\n\n"
                        )
                        .to_owned()
                    } else {
                        completed_sse("responses")
                    };
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(body))
                        .unwrap()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let shared = Arc::new(SharedBackoff::with_timings(
        Duration::from_secs(30),
        Duration::from_millis(5),
    ));
    let policy = RetryPolicy {
        base_delay: Duration::from_millis(60),
        rate_limit_window: Duration::from_secs(30),
        ..RetryPolicy::default()
    };
    let client = build_client("responses", base_url, policy, Some(shared), Some("Example"));
    let (res, events) = run_stream(client.as_ref()).await;
    res.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    let retries = retries_of(&events);
    assert_eq!(retries.len(), 4, "{retries:?}");
    // Attempt 1 (streak 1): (30ms, 60ms]; attempt 4 (streak 4, step 480ms): (240ms, 480ms].
    assert!(
        retries[3].delay >= Duration::from_millis(200),
        "expected exponential escalation across consecutive SSE 429s: {retries:?}"
    );
    assert!(
        retries[3].delay > retries[0].delay * 2,
        "delay did not grow exponentially: {retries:?}"
    );
    let first_since = retries[0].rate_limited_since.unwrap();
    assert!(
        retries
            .iter()
            .all(|retry| retry.rate_limited_since == Some(first_since)),
        "rate_limited_since stayed pinned across consecutive SSE failures: {retries:?}"
    );
}

/// A stale in-flight 429 arriving after another thread recorded `service_paused`
/// must never clear the active pause cooldown, and `with_retries_with` must exit
/// immediately as `Paused` without looping or sending another request.
#[tokio::test]
async fn stale_rate_limit_response_never_clears_a_newer_service_pause() {
    use river_pilot_harness::backoff::{Gate, RateLimitRecord};
    use river_pilot_harness::responses::with_retries_with;

    let shared = Arc::new(SharedBackoff::with_timings(
        Duration::from_secs(30),
        Duration::from_millis(50),
    ));
    // Two concurrent requests start in generation 0.
    let Gate::Proceed { generation: gen_a } = shared.before_attempt() else {
        panic!("expected Proceed");
    };
    let Gate::Proceed { generation: gen_b } = shared.before_attempt() else {
        panic!("expected Proceed");
    };
    assert_eq!((gen_a, gen_b), (0, 0));

    // Request A returns `service_paused` first.
    shared.record_paused("Inference is temporarily paused.".into());
    assert!(shared.is_paused());

    // Request B's earlier 429 arrives milliseconds later with stale `gen_b = 0`.
    let outcome = shared.record_rate_limit(
        gen_b,
        Some(Duration::from_secs(5)),
        Duration::from_millis(50),
        BusyScope::Account,
        "stale 429".into(),
    );
    assert_eq!(
        outcome,
        RateLimitRecord::Paused {
            message: "Inference is temporarily paused.".into(),
            refusal_generation: 1,
        }
    );
    assert!(
        shared.is_paused(),
        "stale 429 must not clear active pause cooldown"
    );
    assert!(matches!(
        shared.before_attempt(),
        Gate::Paused { ref message, refusal_generation: 1 } if message == "Inference is temporarily paused."
    ));

    // End-to-end through `with_retries_with`: a caller already in flight when
    // pause hits exits immediately with `Paused` on its stale 429 (1 attempt).
    let shared = Arc::new(SharedBackoff::with_timings(
        Duration::from_secs(30),
        Duration::from_millis(50),
    ));
    let attempts = Arc::new(AtomicUsize::new(0));
    let (sink, mut rx) = mpsc::channel(16);
    let shared_clone = shared.clone();
    let attempts_clone = attempts.clone();
    let result: anyhow::Result<()> = with_retries_with(
        &RetryPolicy::default(),
        Some(&sink),
        Some(shared.as_ref()),
        Some("Example"),
        "m",
        move |_| {
            attempts_clone.fetch_add(1, Ordering::SeqCst);
            let shared = shared_clone.clone();
            async move {
                // Sibling records pause while this attempt is in flight.
                shared.record_paused("Paused now.".into());
                Err(RequestError::RateLimited {
                    message: "stale 429".into(),
                    after: Some(Duration::from_secs(5)),
                    scope: BusyScope::Account,
                })
            }
        },
    )
    .await;
    drop(sink);
    let err = result.unwrap_err().downcast::<RequestError>().unwrap();
    assert!(matches!(
        err,
        RequestError::Paused {
            ref message,
            refusal_generation: Some(1),
        } if message == "Paused now."
    ));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(shared.is_paused());
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    assert!(retries_of(&events).is_empty());
}

/// Generic fallbacks for unknown error codes:
/// - unknown `429` (`retryable: true`, `Retry-After: 1`) → bounded backoff honoring `Retry-After`;
/// - unknown `429` (`retryable: false`) → terminal, no retry;
/// - unknown `503` (`retryable: true`, `Retry-After: 1`) → bounded backoff honoring `Retry-After`;
/// - unknown `403` (`retryable: false`) → refused without retry, carrying the service's message.
#[tokio::test]
async fn generic_fallbacks_for_unknown_429_5xx_and_403_refusals() {
    async fn serve_once_then_ok(
        status: StatusCode,
        retry_after: Option<&'static str>,
        body: Value,
    ) -> (String, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let body_text = body.to_string();
        let app = Router::new().fallback({
            let calls = calls.clone();
            move || {
                let calls = calls.clone();
                let body_text = body_text.clone();
                async move {
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        let mut builder = Response::builder()
                            .status(status)
                            .header(header::CONTENT_TYPE, "application/json");
                        if let Some(ra) = retry_after {
                            builder = builder.header(header::RETRY_AFTER, ra);
                        }
                        return builder.body(Body::from(body_text)).unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(completed_sse("responses")))
                        .unwrap()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base_url, calls)
    }

    // 1. Unknown retryable 429 honors Retry-After and recovers.
    let (base_url, calls) = serve_once_then_ok(
        StatusCode::TOO_MANY_REQUESTS,
        Some("1"),
        json!({"error": {"code": "future_limit", "message": "Slow down.", "retryable": true, "retry_after_seconds": 1}}),
    )
    .await;
    let started = Instant::now();
    let client = build_client(
        "responses",
        base_url,
        RetryPolicy::default(),
        Some(Arc::new(SharedBackoff::new())),
        Some("Example"),
    );
    let (res, _) = run_stream(client.as_ref()).await;
    res.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(started.elapsed() >= Duration::from_secs(1));

    // 2. Unknown non-retryable 429 does NOT retry.
    let (base_url, calls) = serve_once_then_ok(
        StatusCode::TOO_MANY_REQUESTS,
        None,
        json!({"error": {"code": "future_cap", "message": "Cap reached for today.", "retryable": false}}),
    )
    .await;
    let client = build_client("responses", base_url, RetryPolicy::default(), None, None);
    let (res, _) = run_stream(client.as_ref()).await;
    let err = res.unwrap_err().downcast::<RequestError>().unwrap();
    assert!(
        matches!(err, RequestError::Terminal(ref msg) if msg.starts_with("Cap reached for today."))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 3. Unknown retryable 503 honors Retry-After and recovers.
    let (base_url, calls) = serve_once_then_ok(
        StatusCode::SERVICE_UNAVAILABLE,
        Some("1"),
        json!({"error": {"code": "future_503", "message": "Try again.", "retryable": true}}),
    )
    .await;
    let started = Instant::now();
    let client = build_client("responses", base_url, RetryPolicy::default(), None, None);
    let (res, _) = run_stream(client.as_ref()).await;
    res.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(started.elapsed() >= Duration::from_secs(1));

    // 4. Unknown non-retryable 403 does NOT retry and preserves clear refusal message.
    let (base_url, calls) = serve_once_then_ok(
        StatusCode::FORBIDDEN,
        None,
        json!({"error": {"code": "future_block", "message": "Access from this location is blocked.", "retryable": false}}),
    )
    .await;
    let client = build_client("responses", base_url, RetryPolicy::default(), None, None);
    let (res, _) = run_stream(client.as_ref()).await;
    let err = res.unwrap_err().downcast::<RequestError>().unwrap();
    assert!(matches!(
        err,
        RequestError::Refused { ref code, ref message, url: None, .. }
            if code == "future_block" && message == "Access from this location is blocked."
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 5. 403 `client_required` (`retryable: false`) is non-retryable across all wire APIs.
    for api in ["responses", "messages", "interactions", "chat"] {
        let (base_url, calls) = serve_once_then_ok(
            StatusCode::FORBIDDEN,
            None,
            json!({"error": {"code": "client_required", "message": "Use an official client.", "retryable": false}}),
        )
        .await;
        let client = build_client(api, base_url, RetryPolicy::default(), None, None);
        let (res, _) = run_stream(client.as_ref()).await;
        let err = res.unwrap_err().downcast::<RequestError>().unwrap();
        assert!(
            matches!(
                err,
                RequestError::Refused { ref code, ref message, url: None, .. }
                    if code == "client_required" && message == "Use an official client."
            ),
            "{api}: {err:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{api}: never retried");
    }
}

/// Consecutive `429` responses carrying a short `Retry-After: 1` (or malformed
/// `Retry-After`) escalate exponentially across all 4 wire adapters — both with
/// and without [`SharedBackoff`] — rather than staying pinned at 1-2s.
#[tokio::test]
async fn short_and_malformed_retry_after_escalate_exponentially_across_all_clients() {
    let short_tasks = ["responses", "messages", "interactions", "chat"]
        .into_iter()
        .flat_map(|api| [(api, false), (api, true)])
        .map(|(api, with_shared)| async move {
            let calls = Arc::new(AtomicUsize::new(0));
            let api_owned = api.to_owned();
            let app = Router::new().fallback({
                let calls = calls.clone();
                move || {
                    let calls = calls.clone();
                    let api = api_owned.clone();
                    async move {
                        if calls.fetch_add(1, Ordering::SeqCst) < 3 {
                            return Response::builder()
                                .status(StatusCode::TOO_MANY_REQUESTS)
                                .header(header::CONTENT_TYPE, "application/json")
                                .header(header::RETRY_AFTER, "1")
                                .body(Body::from(
                                    json!({
                                        "error": {
                                            "code": "capacity_busy",
                                            "message": "Capacity is busy; retry shortly.",
                                            "retryable": true,
                                            "retry_after_seconds": 1
                                        }
                                    })
                                    .to_string(),
                                ))
                                .unwrap();
                        }
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(completed_sse(&api)))
                            .unwrap()
                    }
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            let shared = with_shared.then(|| Arc::new(SharedBackoff::new()));
            let policy = RetryPolicy {
                base_delay: Duration::from_secs(1),
                rate_limit_window: Duration::from_secs(30),
                ..RetryPolicy::default()
            };
            let client = build_client(api, base_url, policy, shared, Some("Example"));
            let (result, events) = run_stream(client.as_ref()).await;
            let completion =
                result.unwrap_or_else(|error| panic!("{api} shared={with_shared}: {error:#}"));
            assert_eq!(
                completion.items[0].assistant_text().as_deref(),
                Some("done"),
                "{api} shared={with_shared}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 4, "{api} shared={with_shared}");
            let retries = retries_of(&events);
            assert_eq!(retries.len(), 3, "{api} shared={with_shared}: {retries:?}");
            assert!(
                retries[0].delay > Duration::from_secs(1)
                    && retries[0].delay <= Duration::from_secs(2),
                "{api} shared={with_shared}: first retry honours Retry-After: 1: {retries:?}"
            );
            // Attempt 3 has exp_step = 4s -> (2s, 4s], strictly above Retry-After: 1 (+1s jitter).
            assert!(
                retries[2].delay > Duration::from_secs(2)
                    && retries[2].delay <= Duration::from_secs(4),
                "{api} shared={with_shared}: 3rd retry must escalate past Retry-After: 1: {retries:?}"
            );
        });

    let malformed_tasks = ["responses", "messages", "interactions", "chat"]
        .into_iter()
        .map(|api| async move {
            let calls = Arc::new(AtomicUsize::new(0));
            let api_owned = api.to_owned();
            let app = Router::new().fallback({
                let calls = calls.clone();
                move || {
                    let calls = calls.clone();
                    let api = api_owned.clone();
                    async move {
                        if calls.fetch_add(1, Ordering::SeqCst) < 4 {
                            return Response::builder()
                                .status(StatusCode::TOO_MANY_REQUESTS)
                                .header(header::CONTENT_TYPE, "application/json")
                                .header(header::RETRY_AFTER, "not-a-delay")
                                .body(Body::from(
                                    json!({
                                        "error": {
                                            "message": "rate limited"
                                        }
                                    })
                                    .to_string(),
                                ))
                                .unwrap();
                        }
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(completed_sse(&api)))
                            .unwrap()
                    }
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            let shared = Some(Arc::new(SharedBackoff::with_timings(
                Duration::from_secs(30),
                Duration::from_millis(5),
            )));
            let policy = RetryPolicy {
                base_delay: Duration::from_millis(40),
                rate_limit_window: Duration::from_secs(30),
                ..RetryPolicy::default()
            };
            let client = build_client(api, base_url, policy, shared, Some("Example"));
            let (result, events) = run_stream(client.as_ref()).await;
            let completion = result.unwrap_or_else(|error| panic!("{api}: {error:#}"));
            assert_eq!(
                completion.items[0].assistant_text().as_deref(),
                Some("done"),
                "{api}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 5, "{api}");
            let retries = retries_of(&events);
            assert_eq!(retries.len(), 4, "{api}: {retries:?}");
            assert!(
                retries[0].delay > Duration::from_millis(20)
                    && retries[0].delay <= Duration::from_millis(40),
                "{api}: malformed Retry-After falls back to plain backoff: {retries:?}"
            );
            assert!(
                retries[3].delay > Duration::from_millis(160)
                    && retries[3].delay <= Duration::from_millis(320),
                "{api}: malformed Retry-After escalates exponentially: {retries:?}"
            );
        });

    futures_util::future::join_all(short_tasks).await;
    futures_util::future::join_all(malformed_tasks).await;
}
