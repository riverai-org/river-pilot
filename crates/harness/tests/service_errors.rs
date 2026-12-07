//! Every client honours a refusal that says itself whether trying again can
//! help (`{"error": {"code", "message", "retryable"}}`), whichever provider
//! sends it and whatever its status, before it falls back to the status.
//! Vendors' own error bodies, which carry no `retryable`, still go by the
//! status.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    body::Body,
    http::{StatusCode, header},
    response::Response,
};
use river_pilot_harness::{
    AuthScheme, ChatClient, Credential, Endpoint, HttpClient, InteractionsClient, Item,
    MessagesClient, ResponsesClient, RetryPolicy,
    responses::{Request, RequestError},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// A server that answers every request with `status` and `body`, counting
/// them.
async fn serve(status: StatusCode, body: Value) -> (String, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let body = body.to_string();
    let app = Router::new().fallback(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        let body = body.clone();
        async move {
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://127.0.0.1:{port}/v1"), requests)
}

/// Two answered attempts at most, quickly, so a retried failure shows as
/// two requests.
fn retry() -> RetryPolicy {
    RetryPolicy {
        attempts: 2,
        base_delay: std::time::Duration::from_millis(5),
        ..RetryPolicy::default()
    }
}

const CLIENTS: [&str; 4] = ["responses", "messages", "chat", "interactions"];

/// The client for `api` at `base_url`, with no dialect flags at all.
fn client(api: &str, base_url: String) -> Box<dyn ResponsesClient> {
    let endpoint = Endpoint {
        base_url,
        auth: AuthScheme::Bearer,
        credential: Credential::Token("key".into()),
    };
    match api {
        "responses" => Box::new(HttpClient::new(endpoint, retry()).unwrap()),
        "messages" => Box::new(MessagesClient::new(endpoint, retry()).unwrap()),
        "chat" => Box::new(ChatClient::new(endpoint, retry()).unwrap()),
        "interactions" => Box::new(InteractionsClient::new(endpoint, retry()).unwrap()),
        other => unreachable!("{other}"),
    }
}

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

/// What `api`'s client made of an answer of `status` with `body`, and how
/// many requests it sent.
async fn outcome(api: &str, status: StatusCode, body: Value) -> (RequestError, usize) {
    let (base_url, requests) = serve(status, body).await;
    let (sink, _events) = mpsc::channel(256);
    let error = client(api, base_url)
        .stream(&say(), sink)
        .await
        .expect_err("the request fails");
    let error = error
        .downcast::<RequestError>()
        .unwrap_or_else(|error| panic!("{api}: an unclassified error: {error:#}"));
    (error, requests.load(Ordering::SeqCst))
}

#[tokio::test]
async fn a_5xx_whose_body_says_not_retryable_is_tried_once() {
    let body = json!({"error": {
        "code": "upstream_auth_failed",
        "message": "The service could not reach the model provider.",
        "retryable": false,
    }});
    for api in CLIENTS {
        for status in [StatusCode::BAD_GATEWAY, StatusCode::SERVICE_UNAVAILABLE] {
            let (error, requests) = outcome(api, status, body.clone()).await;
            assert!(
                matches!(error, RequestError::Terminal(_)),
                "{api} {status}: {error:?}"
            );
            assert_eq!(requests, 1, "{api} {status}: one attempt only");
        }
    }
}

#[tokio::test]
async fn a_5xx_whose_body_says_retryable_is_retried() {
    let body = json!({"error": {"code": "busy", "message": "Try again.", "retryable": true}});
    for api in CLIENTS {
        let (error, requests) = outcome(api, StatusCode::BAD_GATEWAY, body.clone()).await;
        assert!(
            matches!(error, RequestError::Exhausted { .. }),
            "{api}: {error:?}"
        );
        assert_eq!(requests, 2, "{api}: retried");
    }
}

#[tokio::test]
async fn vendors_own_error_bodies_still_go_by_the_status() {
    for (vendor, body) in [
        (
            "OpenAI",
            json!({"error": {"message": "The server had an error while processing your request.", "type": "server_error", "param": null, "code": "server_error"}}),
        ),
        (
            "Anthropic",
            json!({"type": "error", "error": {"type": "api_error", "message": "Internal server error"}}),
        ),
        (
            "Google",
            json!({"error": {"code": 502, "message": "Bad gateway.", "status": "UNAVAILABLE"}}),
        ),
    ] {
        for api in CLIENTS {
            // A 5xx is retried, as its status says.
            let (error, requests) = outcome(api, StatusCode::BAD_GATEWAY, body.clone()).await;
            assert!(
                matches!(error, RequestError::Exhausted { .. }),
                "{vendor} via {api}: {error:?}"
            );
            assert_eq!(requests, 2, "{vendor} via {api}: retried");
        }
    }
    // A 4xx with a vendor's own body stays final, as its status says.
    let openai = json!({"error": {"message": "Incorrect API key provided.", "type": "invalid_request_error", "param": null, "code": "invalid_api_key"}});
    for api in CLIENTS {
        let (error, requests) = outcome(api, StatusCode::FORBIDDEN, openai.clone()).await;
        assert!(
            matches!(error, RequestError::Terminal(_)),
            "{api}: {error:?}"
        );
        assert_eq!(requests, 1, "{api}");
    }
}
