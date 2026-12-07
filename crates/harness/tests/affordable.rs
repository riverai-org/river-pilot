//! A gateway that reserves credit for the longest reply a request allows
//! (OpenRouter reserves a model's whole output budget when a request sets no
//! `max_tokens`) refuses a caller whose credit covers less with 402 "... can
//! only afford N". The request is then asked again for at most N, once.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{collections::VecDeque, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Response, StatusCode},
    routing::post,
};
use parking_lot::Mutex;
use river_pilot_harness::{
    AuthScheme, ChatClient, Credential, Endpoint, Item, ResponsesClient, RetryPolicy,
    messages::MessagesClient,
    responses::{Request, RequestError, StreamEvent},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[derive(Clone)]
struct Server {
    replies: Arc<Mutex<VecDeque<(StatusCode, String)>>>,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn reply(
    State(server): State<Server>,
    axum::Json(request): axum::Json<Value>,
) -> Response<Body> {
    server.requests.lock().push(request);
    let (status, body) = server
        .replies
        .lock()
        .pop_front()
        .expect("unexpected extra attempt");
    let kind = if status.is_success() {
        "text/event-stream"
    } else {
        "application/json"
    };
    Response::builder()
        .status(status)
        .header("content-type", kind)
        .body(Body::from(body))
        .unwrap()
}

/// OpenRouter's refusal when the credit covers `afford` reply tokens.
fn refusal(afford: Option<u64>) -> (StatusCode, String) {
    let message = match afford {
        Some(afford) => format!(
            "This request requires more credits, or fewer max_tokens. You requested up to 65536 tokens, but can only afford {afford}. To increase, visit https://openrouter.ai/settings/credits and add more credits"
        ),
        None => {
            "Insufficient credits. Add more using https://openrouter.ai/settings/credits".to_owned()
        }
    };
    (
        StatusCode::PAYMENT_REQUIRED,
        json!({"error": {"message": message, "code": 402, "metadata": {"limit_source": "openrouter_credits"}}})
            .to_string(),
    )
}

fn completed(messages: bool) -> (StatusCode, String) {
    let events = if messages {
        vec![
            json!({"type":"message_start","message":{"id":"m","usage":{}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"answered"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
            json!({"type":"message_stop"}),
        ]
    } else {
        vec![
            json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"answered"}}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        ]
    };
    let mut body: String = events
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    if !messages {
        body.push_str("data: [DONE]\n\n");
    }
    (StatusCode::OK, body)
}

async fn client(
    messages: bool,
    replies: Vec<(StatusCode, String)>,
) -> (Box<dyn ResponsesClient>, Server) {
    let server = Server {
        replies: Arc::new(Mutex::new(replies.into())),
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let router = Router::new()
        .route("/chat/completions", post(reply))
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
        idle_timeout: Duration::from_secs(5),
        ..RetryPolicy::default()
    };
    let client: Box<dyn ResponsesClient> = if messages {
        Box::new(MessagesClient::new(endpoint, policy).unwrap())
    } else {
        Box::new(ChatClient::new(endpoint, policy).unwrap())
    };
    (client, server)
}

fn request() -> Request {
    Request {
        model: "vendor/model".into(),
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
async fn a_refusal_naming_the_affordable_reply_is_asked_again_for_at_most_that() {
    for messages in [false, true] {
        let (client, server) =
            client(messages, vec![refusal(Some(13_333)), completed(messages)]).await;
        let (sink, mut events) = mpsc::channel(256);
        let completion = client
            .stream(&request(), sink)
            .await
            .unwrap_or_else(|error| panic!("messages {messages}: {error:#}"));
        // The refused attempt is discarded, then the second one stands.
        let mut ends = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let StreamEvent::Retry {
                retry: None,
                discard,
            } = event
            {
                ends.push(discard);
            }
        }
        assert_eq!(ends, [true, false], "messages {messages}");
        assert_eq!(
            completion.items[0].assistant_text().as_deref(),
            Some("answered")
        );
        let requests = server.requests.lock();
        assert_eq!(requests.len(), 2, "messages {messages}");
        if messages {
            // The Messages API always sends one: the model's whole budget.
            assert_eq!(requests[0]["max_tokens"], 128_000);
        } else {
            // Chat sends none, so the provider's own default applies.
            assert!(requests[0].get("max_tokens").is_none(), "{}", requests[0]);
        }
        assert_eq!(requests[1]["max_tokens"], 13_333, "messages {messages}");
        // Otherwise the request is the same.
        let mut second = requests[1].clone();
        second["max_tokens"] = requests[0]["max_tokens"].clone();
        if !messages {
            second.as_object_mut().unwrap().remove("max_tokens");
        }
        assert_eq!(second, requests[0], "messages {messages}");
    }
}

#[tokio::test]
async fn a_refusal_that_names_no_affordable_reply_or_repeats_stays_final() {
    for messages in [false, true] {
        // Out of credit altogether: nothing to ask for, so one request.
        let (broke, server) = client(messages, vec![refusal(None)]).await;
        let (sink, _events) = mpsc::channel(256);
        let error = broke.stream(&request(), sink).await.unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::Terminal(_))
            ),
            "{error:#}"
        );
        assert_eq!(server.requests.lock().len(), 1);
        // Refused again at the affordable length: asked once, then final.
        let (client, server) = client(messages, vec![refusal(Some(500)), refusal(Some(400))]).await;
        let (sink, _events) = mpsc::channel(256);
        let error = client.stream(&request(), sink).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("can only afford 400"),
            "{error:#}"
        );
        assert_eq!(server.requests.lock().len(), 2);
    }
    // A Messages request already asking for no more than the credit covers
    // is not asked again.
    let (enough, server) = client(
        true,
        vec![(
            StatusCode::PAYMENT_REQUIRED,
            json!({"error": {"message": "You requested up to 300000 tokens, but can only afford 200000.", "code": 402}})
                .to_string(),
        )],
    )
    .await;
    let (sink, _events) = mpsc::channel(256);
    enough.stream(&request(), sink).await.unwrap_err();
    assert_eq!(server.requests.lock().len(), 1);
}
