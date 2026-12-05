//! A fake model endpoint and an isolated core for headless tests.

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use axum::{
    Json, Router,
    body::Body,
    http::{StatusCode, header},
    response::Response,
    routing::post,
};
use parking_lot::Mutex;
use river_pilot_core::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    provider::{self, Api},
    store::Store,
};
use river_pilot_harness::{AuthScheme, Credential, Endpoint};
use serde_json::{Value, json};

pub const WAIT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Collected(pub Mutex<Vec<(String, Value)>>);

impl Events for Collected {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.0.lock().push((name.to_owned(), payload));
        Ok(())
    }
}

impl Collected {
    pub fn statuses(&self, thread_id: &str) -> Vec<String> {
        self.0
            .lock()
            .iter()
            .filter(|(name, payload)| {
                name == "river-pilot-event"
                    && payload["kind"] == "status"
                    && payload["threadId"] == thread_id
            })
            .filter_map(|(_, payload)| payload["status"].as_str().map(str::to_owned))
            .collect()
    }
}

/// Makes `config` this test process's config directory, whatever profile
/// or directories the shell running the tests names
/// (`river_pilot_harness::fixture::PROFILE_VARIABLES`), and fails the test unless
/// it is.
///
/// # Safety
///
/// As `std::env::set_var`: no other thread may read the environment while
/// it runs.
pub unsafe fn own_config(config: &Path) {
    // SAFETY: the caller's.
    unsafe {
        river_pilot_harness::fixture::unset_profile();
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", config);
    }
    assert_eq!(
        river_pilot_core::config::directory(),
        config,
        "the config directory is not the test's own"
    );
}

/// A model endpoint that answers every turn at once with `reply <n>`.
#[derive(Clone, Default)]
pub struct Provider {
    pub requests: Arc<Mutex<Vec<Value>>>,
}

async fn responses(
    axum::extract::State(provider): axum::extract::State<Provider>,
    Json(body): Json<Value>,
) -> Response {
    let turn = {
        let mut requests = provider.requests.lock();
        requests.push(body.clone());
        requests.len()
    };
    let text = format!("reply {turn}");
    let id = format!("msg_{turn}");
    let events = [
        json!({"type":"response.created","response":{"id":format!("resp_{turn}")}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":id,"role":"assistant","content":[]}}),
        json!({"type":"response.output_text.delta","item_id":id,"delta":text}),
        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","id":id,"role":"assistant","content":[{"type":"output_text","text":text}]}}),
        json!({"type":"response.completed","response":{"id":format!("resp_{turn}"),"model":body["model"],"usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}}),
    ];
    let sse: String = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse))
        .unwrap()
}

pub async fn serve(provider: Provider) -> Endpoint {
    let app = Router::new()
        .route("/v1/responses", post(responses))
        .with_state(provider);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Endpoint {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        auth: AuthScheme::Bearer,
        credential: Credential::Token("headless".into()),
    }
}

/// A core over a fresh store in `root`, every model on `endpoint`.
pub fn core(root: &Path, endpoint: Endpoint, events: Arc<dyn Events>) -> Result<Core> {
    let mut provider = provider::Provider::new(
        "headless",
        Api::Responses,
        endpoint.base_url,
        endpoint.credential,
    );
    provider.auth = endpoint.auth;
    let mut config = Config {
        default_model: "gpt-headless".to_owned(),
        providers: vec![provider],
        keep_awake: false,
        ..Config::default()
    };
    config.harness.grace_ms = 100;
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "headless".to_owned(),
    };
    let state = Arc::new(State::new(install, Store::open(root)?, config, None)?);
    Ok(Core::new(state, events, Arc::new(NoopPlatform)))
}

pub async fn eventually(what: &str, check: impl Fn() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if check()? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    anyhow::bail!("Timed out after {}s waiting for {what}", WAIT.as_secs())
}

pub fn assistant_texts(store: &Store, thread_id: &str) -> Result<Vec<String>> {
    Ok(store.transcript_page(thread_id, None)?["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["kind"] == "assistant")
        .filter_map(|item| item["text"].as_str().map(str::to_owned))
        .collect())
}
