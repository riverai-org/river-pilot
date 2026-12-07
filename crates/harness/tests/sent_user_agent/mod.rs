//! A model request through the client every provider's requests go
//! through, against a server that records its `User-Agent`: what a build
//! sends, shared by the tests of a published build and a development one,
//! each its own process since a build is named once per process.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::post,
};
use river_pilot_harness::{
    AuthScheme, Credential, Endpoint, HttpClient, Item, ResponsesClient, RetryPolicy,
    responses::Request,
};

type Seen = Arc<parking_lot::Mutex<Vec<String>>>;

async fn responses(State(seen): State<Seen>, headers: HeaderMap) -> Response {
    seen.lock().push(
        headers
            .get(header::USER_AGENT)
            .map(|agent| agent.to_str().unwrap_or("not text").to_owned())
            .unwrap_or_default(),
    );
    let completed = serde_json::json!({
        "type": "response.completed",
        "response": {"id": "resp_1", "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}},
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(format!(
            "event: response.completed\ndata: {completed}\n\n"
        )))
        .unwrap()
}

/// The `User-Agent` a model request from this process carries.
pub async fn sent_user_agent() -> String {
    let seen = Seen::default();
    let app = Router::new()
        .route("/v1/responses", post(responses))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = HttpClient::new(
        Endpoint {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            auth: AuthScheme::Bearer,
            credential: Credential::Token("test-key".into()),
        },
        RetryPolicy::default(),
    )
    .unwrap();
    let request = Request {
        model: "gpt-test".into(),
        instructions: "be brief".into(),
        input: vec![Item::user_text("hi")],
        tools: vec![],
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    client.stream(&request, tx).await.unwrap();
    let seen = seen.lock();
    assert_eq!(seen.len(), 1, "one request: {seen:?}");
    seen[0].clone()
}
