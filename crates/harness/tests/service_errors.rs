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
    body::{Body, Bytes},
    http::{StatusCode, header},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use river_pilot_harness::{
    AuthScheme, ChatClient, Credential, Dialect, Endpoint, HttpClient, InteractionsClient, Item,
    MessagesClient, ResponsesClient, RetryPolicy,
    item::Content,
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
/// two requests. No outage window: a 503 the service calls
/// retryable counts against the same two attempts (`outage_tests` covers
/// waiting one out).
fn retry() -> RetryPolicy {
    RetryPolicy {
        attempts: 2,
        base_delay: std::time::Duration::from_millis(5),
        unreachable_window: std::time::Duration::ZERO,
        ..RetryPolicy::default()
    }
}

const CLIENTS: [&str; 4] = ["responses", "messages", "chat", "interactions"];

/// The client for `api` at `base_url`, with no dialect flags at all.
fn client(api: &str, base_url: String) -> Box<dyn ResponsesClient> {
    client_with(api, base_url, Dialect::default())
}

fn client_with(api: &str, base_url: String, dialect: Dialect) -> Box<dyn ResponsesClient> {
    let endpoint = Endpoint {
        base_url,
        auth: AuthScheme::Bearer,
        credential: Credential::Token("key".into()),
    };
    match api {
        "responses" => Box::new(
            HttpClient::new(endpoint, retry())
                .unwrap()
                .with_dialect(dialect),
        ),
        "messages" => Box::new(
            MessagesClient::new(endpoint, retry())
                .unwrap()
                .with_dialect(dialect)
                .unwrap(),
        ),
        "chat" => Box::new(
            ChatClient::new(endpoint, retry())
                .unwrap()
                .with_dialect(dialect),
        ),
        "interactions" => Box::new(
            InteractionsClient::new(endpoint, retry())
                .unwrap()
                .with_dialect(dialect),
        ),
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

#[tokio::test]
async fn a_413_request_too_large_service_error_is_a_context_limit_without_retry() {
    use river_pilot_harness::responses::REQUEST_TOO_LARGE_MESSAGE;

    let cases = [
        (
            "service 413 non-retryable",
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error": {
                "code": "request_too_large",
                "message": "the model service does not take a request body this large",
                "retryable": false,
                "retry_after_seconds": null,
            }})
            .to_string(),
        ),
        (
            "service 413 retryable",
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error": {
                "code": "request_too_large",
                "message": "the model service does not take a request body this large",
                "retryable": true,
                "retry_after_seconds": 1,
            }})
            .to_string(),
        ),
        (
            "service 400 request_too_large",
            StatusCode::BAD_REQUEST,
            json!({"error": {
                "code": "request_too_large",
                "message": "the model service does not take a request body this large",
                "retryable": false,
            }})
            .to_string(),
        ),
        (
            "vendor 413 JSON without retryable",
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"type": "error", "error": {
                "type": "request_too_large",
                "message": "Request exceeds the maximum size"
            }})
            .to_string(),
        ),
        (
            "proxy 413 HTML",
            StatusCode::PAYLOAD_TOO_LARGE,
            "<html><body><h1>413 Request Entity Too Large</h1></body></html>".to_owned(),
        ),
    ];
    for (label, status, raw) in cases {
        for api in CLIENTS {
            let requests = Arc::new(AtomicUsize::new(0));
            let counted = requests.clone();
            let raw_body = raw.clone();
            let app = Router::new().fallback(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                let body = raw_body.clone();
                async move {
                    Response::builder()
                        .status(status)
                        .body(Body::from(body))
                        .unwrap()
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let (sink, _events) = mpsc::channel(256);
            let error = client(api, format!("http://127.0.0.1:{port}/v1"))
                .stream(&say(), sink)
                .await
                .expect_err("the request fails")
                .downcast::<RequestError>()
                .unwrap_or_else(|error| panic!("{label} via {api}: unclassified: {error:#}"));
            assert!(
                matches!(&error, RequestError::ContextLimit(msg) if msg == REQUEST_TOO_LARGE_MESSAGE),
                "{label} via {api}: expected plain ContextLimit, got {error:?}"
            );
            assert_eq!(
                requests.load(Ordering::SeqCst),
                1,
                "{label} via {api}: one attempt only"
            );
            server.abort();
        }
    }
}

/// Every client measures the body it would send, images included. One of
/// exactly the service's limit goes out, one byte more does not, and a
/// provider with no limit is sent anything.
#[tokio::test]
async fn a_request_over_the_limit_is_never_sent() {
    // A real picture, padded, so that every client sends it.
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let mut png = png.into_inner();
    png.resize(6_000, 0);
    let mut request = say();
    // Quotes and line breaks grow when they are written as JSON.
    request.input = vec![Item::user(vec![
        Content::input_text("\"two\"\nlines"),
        Content::InputImage {
            image_url: format!("data:image/png;base64,{}", STANDARD.encode(png)),
        },
    ])];
    for api in CLIENTS {
        let sizes = Arc::new(Mutex::new(Vec::new()));
        let seen = sizes.clone();
        let app = Router::new().fallback(move |body: Bytes| {
            seen.lock().push(body.len() as u64);
            async { StatusCode::BAD_REQUEST }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let send = |max_request_bytes| {
            let dialect = Dialect {
                max_request_bytes,
                ..Dialect::default()
            };
            let client = client_with(api, base_url.clone(), dialect);
            let request = &request;
            async move {
                let (sink, _events) = mpsc::channel(256);
                let error = client.stream(request, sink).await.expect_err("it fails");
                error.downcast::<RequestError>().unwrap()
            }
        };
        assert!(
            matches!(send(None).await, RequestError::Terminal(_)),
            "{api}"
        );
        let size = sizes.lock()[0];
        assert!(size > 8_000, "{api}: sent without its image");
        let error = send(Some(size)).await;
        assert!(
            matches!(error, RequestError::Terminal(_)),
            "{api}: {error:?}"
        );
        assert_eq!(*sizes.lock(), [size, size], "{api}");
        let error = send(Some(size - 1)).await;
        assert!(
            matches!(error, RequestError::OverSizeLimit { size: s, limit } if s == size && limit == size - 1),
            "{api}: {error:?}"
        );
        assert_eq!(sizes.lock().len(), 2, "{api}: it was sent");
        server.abort();
    }
}

/// Serve a raw status, optional `Content-Type`, and body, counting requests.
async fn serve_raw(
    status: StatusCode,
    content_type: Option<&'static str>,
    body: &'static str,
) -> (
    String,
    String,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let app = Router::new().fallback(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        async move {
            let mut builder = Response::builder().status(status);
            if let Some(content_type) = content_type {
                builder = builder.header(header::CONTENT_TYPE, content_type);
            }
            builder.body(Body::from(body)).unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let host = format!("127.0.0.1:{}", addr.port());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{host}/v1"), host, requests, server)
}

#[tokio::test]
async fn html_403_becomes_a_plain_message_without_retrying_in_every_client() {
    let cases = [
        (
            "text/html edge 403",
            Some("text/html; charset=utf-8"),
            r#"<!doctype html><meta charset="utf-8"><meta name=viewport content="width=device-width, initial-scale=1"><title>403</title>403 Forbidden"#,
        ),
        (
            "xhtml 403",
            Some("application/xhtml+xml"),
            r#"<html><head><title>403</title></head><body>Access Denied</body></html>"#,
        ),
        (
            "unlabeled HTML document 403",
            Some("text/plain"),
            r#"<!DOCTYPE html><html><body><h1>403 Forbidden</h1></body></html>"#,
        ),
    ];
    for (label, content_type, body) in cases {
        for api in CLIENTS {
            let (base_url, host, requests, server) =
                serve_raw(StatusCode::FORBIDDEN, content_type, body).await;
            let (sink, _events) = mpsc::channel(256);
            let error = client(api, base_url)
                .stream(&say(), sink)
                .await
                .expect_err("the request fails")
                .downcast::<RequestError>()
                .unwrap_or_else(|error| panic!("{label} via {api}: unclassified: {error:#}"));
            let RequestError::Terminal(message) = error else {
                panic!("{label} via {api}: expected Terminal, got {error:?}");
            };
            assert_eq!(
                requests.load(Ordering::SeqCst),
                1,
                "{label} via {api}: 403 must not retry"
            );
            assert!(
                message.contains(&host) && message.contains("HTTP 403 Forbidden"),
                "{label} via {api}: expected host and status in {message:?}"
            );
            assert!(
                message.contains("blocked before it reached the service")
                    && message.contains("Check your network, VPN, or proxy, then try again."),
                "{label} via {api}: expected clear explanation and next step in {message:?}"
            );
            assert!(
                !message.contains('<') && !message.to_ascii_lowercase().contains("doctype"),
                "{label} via {api}: raw HTML leaked into {message:?}"
            );
            server.abort();
        }
    }
}

#[tokio::test]
async fn json_403_from_service_is_unchanged_even_if_mislabeled_as_html() {
    let body = r#"{"error":{"code":"blocked","message":"Access is disabled.","retryable":false}}"#;
    for content_type in [Some("application/json"), Some("text/html; charset=utf-8")] {
        for api in CLIENTS {
            let (base_url, _host, requests, server) =
                serve_raw(StatusCode::FORBIDDEN, content_type, body).await;
            let (sink, _events) = mpsc::channel(256);
            let error = client(api, base_url)
                .stream(&say(), sink)
                .await
                .expect_err("the request fails")
                .downcast::<RequestError>()
                .unwrap_or_else(|error| panic!("{content_type:?} via {api}: {error:#}"));
            assert!(
                matches!(
                    &error,
                    RequestError::Refused { code, message, .. }
                        if code == "blocked" && message == "Access is disabled."
                ),
                "{content_type:?} via {api}: expected Refused, got {error:?}"
            );
            assert_eq!(requests.load(Ordering::SeqCst), 1);
            server.abort();
        }
    }
}

#[tokio::test]
async fn non_403_html_error_pages_use_plain_wording_and_keep_retry_classification() {
    let html_502 = r#"<!doctype html><html><head><title>502 Bad Gateway</title></head><body>502</body></html>"#;
    let html_404 = r#"<html><body><h1>404 Not Found</h1></body></html>"#;
    for api in CLIENTS {
        // 502 HTML still retries and reports a plain message once attempts run out.
        let (base_url, host, requests, server) = serve_raw(
            StatusCode::BAD_GATEWAY,
            Some("text/html; charset=utf-8"),
            html_502,
        )
        .await;
        let (sink, _events) = mpsc::channel(256);
        let error = client(api, base_url)
            .stream(&say(), sink)
            .await
            .expect_err("502 fails")
            .downcast::<RequestError>()
            .unwrap();
        let RequestError::Exhausted {
            message, attempts, ..
        } = error
        else {
            panic!("502 HTML via {api}: expected Exhausted after retries, got {error:?}");
        };
        assert_eq!(attempts, 2, "502 HTML via {api}: must retry");
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert!(
            message.contains(&host) && message.contains("HTTP 502 Bad Gateway"),
            "502 HTML via {api}: expected host and status in {message:?}"
        );
        assert!(
            !message.contains('<') && !message.to_ascii_lowercase().contains("doctype"),
            "502 HTML via {api}: raw HTML leaked into {message:?}"
        );
        server.abort();

        // 404 HTML is terminal with a plain message.
        let (base_url, host, requests, server) =
            serve_raw(StatusCode::NOT_FOUND, Some("text/html"), html_404).await;
        let (sink, _events) = mpsc::channel(256);
        let error = client(api, base_url)
            .stream(&say(), sink)
            .await
            .expect_err("404 HTML fails")
            .downcast::<RequestError>()
            .unwrap();
        let RequestError::Terminal(message) = error else {
            panic!("404 HTML via {api}: expected Terminal, got {error:?}");
        };
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(
            message.contains(&host) && message.contains("HTTP 404 Not Found"),
            "404 HTML via {api}: expected host and status in {message:?}"
        );
        assert!(!message.contains('<'), "404 HTML via {api}: {message:?}");
        server.abort();

        // Empty-body 404 keeps its rolling-out-route retry behavior.
        let (base_url, _host, requests, server) =
            serve_raw(StatusCode::NOT_FOUND, Some("text/html"), "").await;
        let (sink, _events) = mpsc::channel(256);
        let error = client(api, base_url)
            .stream(&say(), sink)
            .await
            .expect_err("empty 404 fails")
            .downcast::<RequestError>()
            .unwrap();
        assert!(
            matches!(
                &error,
                RequestError::Exhausted { message, attempts: 2, .. }
                    if message.contains("does not serve this route yet")
            ),
            "empty 404 via {api}: expected rolling-out-route retry, got {error:?}"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        server.abort();
    }
}

#[tokio::test]
async fn interactions_model_listing_replaces_html_403_with_plain_message() {
    let (base_url, host, requests, server) = serve_raw(
        StatusCode::FORBIDDEN,
        Some("text/html; charset=utf-8"),
        r#"<!doctype html><meta charset="utf-8"><title>403</title>403 Forbidden"#,
    )
    .await;
    let endpoint = Endpoint {
        base_url,
        auth: AuthScheme::Bearer,
        credential: Credential::Token("key".into()),
    };
    let client = InteractionsClient::new(endpoint, retry()).unwrap();
    let err = client.models().await.expect_err("HTML 403 must fail");
    let message = format!("{err:#}");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(
        message.contains(&host)
            && message.contains("HTTP 403 Forbidden")
            && message.contains("blocked before it reached the service")
            && message.contains("Check your network, VPN, or proxy, then try again."),
        "expected plain 403 error from InteractionsClient::models(), got {message:?}"
    );
    assert!(
        !message.contains('<') && !message.to_ascii_lowercase().contains("doctype"),
        "raw HTML leaked from InteractionsClient::models(): {message:?}"
    );
    server.abort();
}
