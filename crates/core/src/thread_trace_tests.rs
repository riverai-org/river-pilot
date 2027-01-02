//! End-to-end tests for narrow per-thread one-way `no-trace` isolation (Option B).

use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::Result;
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::stream;
use parking_lot::Mutex;
use river_pilot_harness::{
    Credential, Item, ResponsesClient,
    compaction::{self, Summarize},
    responses::Request,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State as AppState},
    config::Config,
    model::Workspace,
    provider::{Api, Connect, Preset, Provider, Sharing, Wallet},
    providers::RoutedClient,
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

const TRACE_REQ_HEADER: &str = "x-river-pilot-trace";
const NO_TRACE_RESP_HEADER: &str = "x-river-pilot-no-trace";
const TRACE_STATE_RESP_HEADER: &str = "x-river-pilot-trace-state";

#[derive(Clone, Debug)]
struct RecordedHit {
    route: String,
    trace_headers: Vec<String>,
}

#[derive(Clone)]
enum ResponseMode {
    Normal {
        text: String,
    },
    EmitNoTrace {
        text: String,
    },
    MissingTraceHeaders {
        text: String,
    },
    EmitTraceStateNoStoreOnly {
        text: String,
    },
    EmitTraceStateDuplicate {
        text: String,
    },
    HttpErrorWithNoTrace {
        status: StatusCode,
    },
    DropMidStreamWithNoTraceOnce {
        headers_observed: Arc<Notify>,
        dropped: Arc<std::sync::atomic::AtomicBool>,
    },
}

struct BackendState {
    hits: Vec<RecordedHit>,
    mode: ResponseMode,
}

impl Default for BackendState {
    fn default() -> Self {
        Self {
            hits: Vec::new(),
            mode: ResponseMode::Normal {
                text: "ok".to_owned(),
            },
        }
    }
}

struct TraceStand {
    origin: String,
    preset: Preset,
    backend: Arc<Mutex<BackendState>>,
    _server: tokio::task::JoinHandle<()>,
}

impl Drop for TraceStand {
    fn drop(&mut self) {
        self._server.abort();
    }
}

fn trace_header_values(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(TRACE_REQ_HEADER)
        .iter()
        .map(|v| v.to_str().unwrap_or("<non-utf8>").to_owned())
        .collect()
}

fn sse_responses(text: &str) -> String {
    let item = json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "content": [{"type": "output_text", "text": text}],
    });
    let completed = json!({
        "type": "response.completed",
        "response": {
            "id": "resp_1",
            "status": "completed",
            "output": [item],
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }
    });
    let done = json!({
        "type": "response.output_item.done",
        "item": {
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": text}],
        }
    });
    format!(
        "event: response.output_item.done\ndata: {done}\n\nevent: response.completed\ndata: {completed}\n\n"
    )
}

fn sse_messages(text: &str) -> String {
    let start = json!({
        "type": "message_start",
        "message": {
            "id": "msg_m1",
            "type": "message",
            "role": "assistant",
            "model": "claude-haiku-test",
            "content": [],
            "stop_reason": null,
            "usage": {"input_tokens": 10, "output_tokens": 1}
        }
    });
    let block_start = json!({
        "type": "content_block_start",
        "index": 0,
        "content_block": {"type": "text", "text": ""}
    });
    let delta = json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": {"type": "text_delta", "text": text}
    });
    let block_stop = json!({"type": "content_block_stop", "index": 0});
    let msg_delta = json!({
        "type": "message_delta",
        "delta": {"stop_reason": "end_turn"},
        "usage": {"output_tokens": 5}
    });
    let msg_stop = json!({"type": "message_stop"});
    format!(
        "event: message_start\ndata: {start}\n\n\
         event: content_block_start\ndata: {block_start}\n\n\
         event: content_block_delta\ndata: {delta}\n\n\
         event: content_block_stop\ndata: {block_stop}\n\n\
         event: message_delta\ndata: {msg_delta}\n\n\
         event: message_stop\ndata: {msg_stop}\n\n"
    )
}

fn sse_interactions(text: &str) -> String {
    let events = [
        json!({"event_type": "interaction.created", "interaction": {"id": "int_1", "status": "in_progress"}}),
        json!({"event_type": "step.start", "index": 0, "step": {"type": "model_output"}}),
        json!({"event_type": "step.delta", "index": 0, "delta": {"type": "text", "text": text}}),
        json!({"event_type": "step.stop", "index": 0}),
        json!({
            "event_type": "interaction.completed",
            "interaction": {
                "id": "int_1",
                "status": "completed",
                "usage": {"total_input_tokens": 10, "total_output_tokens": 5}
            }
        }),
    ];
    events
        .into_iter()
        .map(|ev| {
            format!(
                "event: {}\ndata: {ev}\n\n",
                ev["event_type"].as_str().unwrap()
            )
        })
        .collect()
}

fn sse_chat(text: &str) -> String {
    let chunk = json!({
        "id": "chatcmpl_1",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": {"role": "assistant", "content": text},
            "finish_reason": null
        }]
    });
    let end = json!({
        "id": "chatcmpl_1",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5}
    });
    format!("data: {chunk}\n\ndata: {end}\n\ndata: [DONE]\n\n")
}

fn sse_for(route: &str, text: &str) -> String {
    match route {
        "/v1/responses" => sse_responses(text),
        "/v1/messages" => sse_messages(text),
        "/v1beta/interactions" => sse_interactions(text),
        "/v1/chat/completions" => sse_chat(text),
        other => panic!("unexpected route {other}"),
    }
}

fn handle_inference(
    state: &Arc<Mutex<BackendState>>,
    route: &str,
    headers: &HeaderMap,
) -> Response {
    let mode = {
        let mut locked = state.lock();
        locked.hits.push(RecordedHit {
            route: route.to_owned(),
            trace_headers: trace_header_values(headers),
        });
        locked.mode.clone()
    };
    let stamp_no_trace = |resp: &mut Response| {
        resp.headers_mut().insert(
            HeaderName::from_static(NO_TRACE_RESP_HEADER),
            HeaderValue::from_static("1"),
        );
        resp.headers_mut().insert(
            HeaderName::from_static(TRACE_STATE_RESP_HEADER),
            HeaderValue::from_static("no-store"),
        );
    };
    match mode {
        ResponseMode::Normal { text } => {
            let mut resp = (
                StatusCode::OK,
                [("content-type", "text/event-stream")],
                sse_for(route, &text),
            )
                .into_response();
            resp.headers_mut().insert(
                HeaderName::from_static(TRACE_STATE_RESP_HEADER),
                HeaderValue::from_static("allow"),
            );
            resp
        }
        ResponseMode::MissingTraceHeaders { text } => (
            StatusCode::OK,
            [("content-type", "text/event-stream")],
            sse_for(route, &text),
        )
            .into_response(),
        ResponseMode::EmitNoTrace { text } => {
            let mut resp = (
                StatusCode::OK,
                [("content-type", "text/event-stream")],
                sse_for(route, &text),
            )
                .into_response();
            stamp_no_trace(&mut resp);
            resp
        }
        ResponseMode::EmitTraceStateNoStoreOnly { text } => {
            let mut resp = (
                StatusCode::OK,
                [("content-type", "text/event-stream")],
                sse_for(route, &text),
            )
                .into_response();
            resp.headers_mut().insert(
                HeaderName::from_static(TRACE_STATE_RESP_HEADER),
                HeaderValue::from_static("no-store"),
            );
            resp
        }
        ResponseMode::EmitTraceStateDuplicate { text } => {
            let mut resp = (
                StatusCode::OK,
                [("content-type", "text/event-stream")],
                sse_for(route, &text),
            )
                .into_response();
            resp.headers_mut().append(
                HeaderName::from_static(TRACE_STATE_RESP_HEADER),
                HeaderValue::from_static("allow"),
            );
            resp.headers_mut().append(
                HeaderName::from_static(TRACE_STATE_RESP_HEADER),
                HeaderValue::from_static("allow"),
            );
            resp
        }
        ResponseMode::HttpErrorWithNoTrace { status } => {
            let mut resp = (
                status,
                Json(json!({"error": {"message": "bad request", "type": "invalid_request_error"}})),
            )
                .into_response();
            stamp_no_trace(&mut resp);
            resp
        }
        ResponseMode::DropMidStreamWithNoTraceOnce {
            headers_observed,
            dropped,
        } => {
            if !dropped.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let failing = stream::unfold((0u8, headers_observed), |(step, gate)| async move {
                    match step {
                        0 => Some((
                            Ok::<_, std::io::Error>(axum::body::Bytes::from_static(
                                b": partial\n\n",
                            )),
                            (1, gate),
                        )),
                        1 => {
                            gate.notified().await;
                            Some((
                                Err(std::io::Error::new(
                                    std::io::ErrorKind::ConnectionReset,
                                    "mid-stream drop",
                                )),
                                (2, gate),
                            ))
                        }
                        _ => None,
                    }
                });
                let mut resp = Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(failing))
                    .unwrap();
                stamp_no_trace(&mut resp);
                resp
            } else {
                (
                    StatusCode::OK,
                    [("content-type", "text/event-stream")],
                    sse_for(route, "recovered"),
                )
                    .into_response()
            }
        }
    }
}

async fn start_stand(preset_id: &str, with_sharing: bool, with_wallet: bool) -> TraceStand {
    let backend = Arc::new(Mutex::new(BackendState::default()));
    let app = Router::new()
        .route(
            "/v1/models",
            get(
                |State(st): State<Arc<Mutex<BackendState>>>, headers: HeaderMap| async move {
                    st.lock().hits.push(RecordedHit {
                        route: "/v1/models".to_owned(),
                        trace_headers: trace_header_values(&headers),
                    });
                    Json(json!({
                        "data": [
                            {"id": "gpt-test-mini", "owned_by": "openai"},
                            {"id": "claude-haiku-test", "owned_by": "anthropic"},
                            {"id": "gemini-4-flash", "owned_by": "gemini"},
                            {"id": "chat-test", "owned_by": "chatvendor"}
                        ]
                    }))
                },
            ),
        )
        .route(
            "/v1/responses",
            post(
                |State(st): State<Arc<Mutex<BackendState>>>, headers: HeaderMap| async move {
                    handle_inference(&st, "/v1/responses", &headers)
                },
            ),
        )
        .route(
            "/v1/messages",
            post(
                |State(st): State<Arc<Mutex<BackendState>>>, headers: HeaderMap| async move {
                    handle_inference(&st, "/v1/messages", &headers)
                },
            ),
        )
        .route(
            "/v1beta/interactions",
            post(
                |State(st): State<Arc<Mutex<BackendState>>>, headers: HeaderMap| async move {
                    handle_inference(&st, "/v1beta/interactions", &headers)
                },
            ),
        )
        .route(
            "/v1/chat/completions",
            post(
                |State(st): State<Arc<Mutex<BackendState>>>, headers: HeaderMap| async move {
                    handle_inference(&st, "/v1/chat/completions", &headers)
                },
            ),
        )
        .with_state(backend.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let make_provider = |id: String, api: Api, base_path: &str| {
        let mut provider = Provider::new(
            &id,
            api,
            format!("{origin}{base_path}"),
            Credential::Session(preset_id.to_owned()),
        );
        provider.name = id;
        provider.preset = preset_id.to_owned();
        provider.models.url = Some(format!("{origin}/v1/models"));
        provider
    };

    let responses = make_provider(preset_id.to_owned(), Api::Responses, "/v1");
    let mut messages = make_provider(format!("{preset_id}-messages"), Api::Messages, "/v1");
    messages.models.owned_by = vec!["anthropic".into()];
    let mut interactions = make_provider(
        format!("{preset_id}-interactions"),
        Api::Interactions,
        "/v1beta",
    );
    interactions.models.owned_by = vec!["gemini".into()];
    let mut chat = make_provider(format!("{preset_id}-chat"), Api::Chat, "/v1");
    chat.models.owned_by = vec!["chatvendor".into()];

    let preset = Preset {
        id: preset_id.to_owned(),
        name: "Hosted Test".into(),
        description: "Test hosted preset".into(),
        connect: Connect::SignIn,
        key_url: String::new(),
        key_prefixes: Vec::new(),
        sign_in: preset_id.to_owned(),
        oauth: Some(crate::oauth::SignInConfig {
            name: "Hosted Test".into(),
            issuer: format!("{origin}/oauth/river-pilot"),
            client_id: "river-pilot".into(),
            scopes: Vec::new(),
            endpoints: Some(crate::oauth::Endpoints {
                authorization: format!("{origin}/oauth/authorize"),
                token: format!("{origin}/oauth/token"),
                revocation: None,
            }),
            redirect: None,
            code_redirect: None,
            authorize_parameters: BTreeMap::new(),
            state_in_token_request: false,
        }),
        default: false,
        recommended_model: String::new(),
        first_run: with_sharing,
        order: 5,
        experimental: false,
        notice: String::new(),
        notice_url: String::new(),
        offer: None,
        icon: String::new(),
        ios_app_url: String::new(),
        appeal_url: String::new(),
        sharing: with_sharing.then(|| Sharing {
            url: format!("{origin}/v1/account/sharing"),
            trace_header: TRACE_REQ_HEADER.to_owned(),
            no_trace_response_header: NO_TRACE_RESP_HEADER.to_owned(),
            trace_state_response_header: TRACE_STATE_RESP_HEADER.to_owned(),
        }),
        limits: None,
        referral: None,
        search: None,
        wallet: with_wallet.then(|| Wallet {
            url: format!("{origin}/v1/wallet"),
            checkout_url: String::new(),
            saved_card_url: String::new(),
        }),
        billing: None,
        team: None,
        public_shares: None,
        chat_cache_key: false,
        open_router: false,
        repeatable_header: None,
        model_efforts: BTreeMap::new(),
        progress_keepalive_owners: Vec::new(),
        preserve_tool_choice_on_compaction_owners: Vec::new(),
        inline_developer_as_user_owners: Vec::new(),
        search_tool_owners: Vec::new(),
        native_pdf_providers: Vec::new(),
        gateway: false,
        model_offer_field: None,
        providers: vec![responses, messages, interactions, chat],
    };

    TraceStand {
        origin,
        preset,
        backend,
        _server: server,
    }
}

fn test_jwt(sub: &str, jti: &str) -> String {
    use base64::Engine as _;
    let h = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"alg":"EdDSA","typ":"at+jwt"}"#);
    let p = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(json!({"sub": sub, "jti": jti}).to_string());
    format!("{h}.{p}.sig")
}

fn seed_session_with_token(root: &Path, preset: &Preset, token: &str, epoch: u64) {
    let oauth_cfg = preset.oauth.as_ref().unwrap();
    let dir = root.join("sign-ins");
    fs_err::create_dir_all(&dir).unwrap();
    let payload = json!({
        "issuer": oauth_cfg.issuer,
        "client_id": oauth_cfg.client_id,
        "access_token": token,
        "refresh_token": "test-refresh-token",
        "expires_at": 4_000_000_000u64,
        "epoch": epoch,
    });
    crate::private_file::write(
        &dir.join(format!("{}.json", preset.sign_in)),
        payload.to_string().as_bytes(),
        "test session",
    )
    .unwrap();
}

fn seed_session(root: &Path, preset: &Preset) {
    seed_session_with_token(root, preset, &test_jwt("acct-a", "jti-1"), 1);
}

fn open_core_existing_session(root: &Path, providers: Vec<Provider>, presets: &[Preset]) -> Core {
    let mut config = Config {
        providers,
        ..Config::default()
    };
    for preset in presets {
        if let Some(oauth) = &preset.oauth {
            config
                .sign_ins
                .insert(preset.sign_in.clone(), oauth.clone());
        }
    }
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "test".into(),
    };
    let state = Arc::new(AppState::new(install, Store::open(root).unwrap(), config, None).unwrap());
    Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform))
}

fn open_core(root: &Path, providers: Vec<Provider>, presets: &[Preset]) -> Core {
    let mut config = Config {
        providers,
        ..Config::default()
    };
    for preset in presets {
        if let Some(oauth) = &preset.oauth {
            seed_session(root, preset);
            config
                .sign_ins
                .insert(preset.sign_in.clone(), oauth.clone());
        }
    }
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "test".into(),
    };
    let state = Arc::new(AppState::new(install, Store::open(root).unwrap(), config, None).unwrap());
    Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform))
}

fn workspace(path: &Path) -> Workspace {
    Workspace {
        cwd: path.to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: "2026-12-31T00:00:00Z".into(),
        remote: None,
    }
}

fn create_thread(core: &Core, ws: &Path, title: &str, model: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    let mut store = core.state.store.lock();
    store.create(&id, title, workspace(ws))?;
    store.patch(json!({"id": id, "model": model}))?;
    Ok(id)
}

fn simple_request(model: &str, text: &str) -> Request {
    Request {
        model: model.to_owned(),
        instructions: "Be brief.".to_owned(),
        input: vec![Item::user_text(text)],
        tools: Vec::new(),
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    }
}

async fn run_stream(
    client: &RoutedClient,
    req: &Request,
) -> Result<river_pilot_harness::responses::Completion> {
    let (tx, mut rx) = mpsc::channel(64);
    let (res, ()) = tokio::join!(client.stream(req, tx), async {
        while rx.recv().await.is_some() {}
    });
    res
}

#[tokio::test(flavor = "multi_thread")]
async fn existing_and_clean_threads_default_allow_and_lock_one_way_on_positive_signals()
-> Result<()> {
    let ws = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let stand = start_stand("hosted", true, false).await;
    let presets = vec![stand.preset.clone()];
    let core = open_core(root.path(), stand.preset.providers.clone(), &presets);

    // 1. Unlocked threads (existing and newly created) omit `x-river-pilot-trace` so the
    //    service decides by account (free accounts keep tracing; paid accounts fail closed via auto_no_trace).
    let tid = create_thread(&core, ws.path(), "Clean Thread", "hosted/gpt-test-mini")?;
    let client = RoutedClient::new(core.clone())
        .with_thread(tid.clone())
        .with_presets(presets.clone());
    stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
    run_stream(&client, &simple_request("hosted/gpt-test-mini", "hello")).await?;
    assert!(
        stand
            .backend
            .lock()
            .hits
            .last()
            .unwrap()
            .trace_headers
            .is_empty(),
        "unlocked threads must omit x-river-pilot-trace rather than sending allow"
    );
    assert!(!core.state.store.lock().is_no_trace(&tid)?);

    // 2. Rollback safety: answered 200 omitting both `x-river-pilot-no-trace` and
    //    `x-river-pilot-trace-state` never sets `no_trace`, and subsequent turns omit
    //    `x-river-pilot-trace` (free accounts keep tracing; paid accounts fail closed via auto_no_trace).
    let rollback_tid = create_thread(&core, ws.path(), "Rollback Thread", "hosted/gpt-test-mini")?;
    let rollback_client = RoutedClient::new(core.clone())
        .with_thread(rollback_tid.clone())
        .with_presets(presets.clone());
    stand.backend.lock().mode = ResponseMode::MissingTraceHeaders {
        text: "during rollback".into(),
    };
    run_stream(
        &rollback_client,
        &simple_request("hosted/gpt-test-mini", "rollback"),
    )
    .await?;
    assert!(!core.state.store.lock().is_no_trace(&rollback_tid)?);
    stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
    run_stream(
        &rollback_client,
        &simple_request("hosted/gpt-test-mini", "after rollback"),
    )
    .await?;
    assert!(
        stand
            .backend
            .lock()
            .hits
            .last()
            .unwrap()
            .trace_headers
            .is_empty(),
        "turn after missing response headers must omit x-river-pilot-trace without setting no_trace"
    );
    assert!(!core.state.store.lock().is_no_trace(&rollback_tid)?);

    // 2b. Pre-header crash/disconnect: a request dropped before any response headers arrive
    //     clears `traceClean` without setting `no_trace`; after restart and switching to a
    //     traceable model, the next turn omits `x-river-pilot-trace` instead of sending `allow`.
    let pre_hdr_root = tempfile::tempdir()?;
    let pre_hdr_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let pre_hdr_origin = format!("http://{}", pre_hdr_listener.local_addr()?);
    let accepted = Arc::new(Notify::new());
    let accepted_srv = accepted.clone();
    let hold_before_headers = tokio::spawn(async move {
        if let Ok((_stream, _)) = pre_hdr_listener.accept().await {
            accepted_srv.notify_one();
            std::future::pending::<()>().await;
        }
    });
    let mut pre_hdr_preset = stand.preset.clone();
    pre_hdr_preset.id = "dropper".into();
    pre_hdr_preset.sign_in = "dropper".into();
    pre_hdr_preset.sharing.as_mut().unwrap().url = format!("{pre_hdr_origin}/v1/account/sharing");
    let mut dropper_prov = stand.preset.providers[0].clone();
    dropper_prov.id = "dropper".into();
    dropper_prov.preset = "dropper".into();
    dropper_prov.base_url = format!("{pre_hdr_origin}/v1");
    dropper_prov.credential = Credential::Session("dropper".into());
    pre_hdr_preset.providers = vec![dropper_prov.clone()];
    let mut drop_providers = stand.preset.providers.clone();
    drop_providers.push(dropper_prov);
    let mut drop_presets = presets.clone();
    drop_presets.push(pre_hdr_preset);
    let pre_hdr_tid = {
        let pre_hdr_core = open_core(pre_hdr_root.path(), drop_providers, &drop_presets);
        let pre_hdr_tid = create_thread(
            &pre_hdr_core,
            ws.path(),
            "PreHeader",
            "dropper/gpt-test-mini",
        )?;
        let pre_hdr_client = RoutedClient::new(pre_hdr_core.clone())
            .with_thread(pre_hdr_tid.clone())
            .with_presets(drop_presets);
        let in_flight = tokio::spawn(async move {
            let _ = run_stream(
                &pre_hdr_client,
                &simple_request("dropper/gpt-test-mini", "aborted before headers"),
            )
            .await;
        });
        accepted.notified().await;
        in_flight.abort();
        let _ = in_flight.await;
        hold_before_headers.abort();
        assert!(!pre_hdr_core.state.store.lock().is_no_trace(&pre_hdr_tid)?);
        drop(pre_hdr_core);
        pre_hdr_tid
    };
    // Simulate restart + model switch onto the traceable hosted stand: next turn omits header.
    let pre_hdr_restarted = open_core(
        pre_hdr_root.path(),
        stand.preset.providers.clone(),
        &presets,
    );
    let pre_hdr_after = RoutedClient::new(pre_hdr_restarted.clone())
        .with_thread(pre_hdr_tid.clone())
        .with_presets(presets.clone());
    stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
    stand.backend.lock().hits.clear();
    run_stream(
        &pre_hdr_after,
        &simple_request("hosted-chat/chat-test", "after crash + model switch"),
    )
    .await?;
    assert!(
        stand
            .backend
            .lock()
            .hits
            .last()
            .unwrap()
            .trace_headers
            .is_empty(),
        "next turn after pre-header disconnect must omit x-river-pilot-trace rather than sending allow"
    );
    assert!(
        !pre_hdr_restarted
            .state
            .store
            .lock()
            .is_no_trace(&pre_hdr_tid)?
    );
    drop(pre_hdr_after);
    drop(pre_hdr_restarted);

    // 3. `GET /models` never attaches `x-river-pilot-trace`.
    stand.backend.lock().hits.clear();
    let cfg = core.state.config.lock().clone();
    let _ = crate::app::models(&cfg, &core.state.catalog, true).await;
    let model_hit = stand
        .backend
        .lock()
        .hits
        .iter()
        .find(|h| h.route == "/v1/models")
        .cloned()
        .expect("GET /models must hit stand");
    assert!(
        model_hit.trace_headers.is_empty(),
        "GET /models must never send x-river-pilot-trace"
    );

    // 4. Positive `x-river-pilot-no-trace: 1` locks `tid` permanently across all routes,
    //    compaction, title generation, Tab suggestions, and restart.
    stand.backend.lock().mode = ResponseMode::EmitNoTrace {
        text: "paid turn".into(),
    };
    run_stream(&client, &simple_request("hosted/gpt-test-mini", "paid")).await?;
    assert!(core.state.store.lock().is_no_trace(&tid)?);

    stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
    for (model, route) in [
        ("hosted/gpt-test-mini", "/v1/responses"),
        ("hosted-messages/claude-haiku-test", "/v1/messages"),
        ("hosted-interactions/gemini-4-flash", "/v1beta/interactions"),
        ("hosted-chat/chat-test", "/v1/chat/completions"),
    ] {
        stand.backend.lock().hits.clear();
        run_stream(&client, &simple_request(model, "follow-up")).await?;
        let hit = stand.backend.lock().hits.last().unwrap().clone();
        assert_eq!(hit.route, route);
        assert_eq!(
            hit.trace_headers,
            vec!["no-store".to_string()],
            "locked thread must send no-store on {model}"
        );
    }

    // Compaction on locked thread sends `no-store`.
    stand.backend.lock().hits.clear();
    let _ = compaction::summarize_reporting(
        &client,
        Summarize {
            model: "hosted/gpt-test-mini",
            instructions: "Instructions",
            tools: &[],
            scratchpad: "",
            input: &[Item::user_text("paid context")],
            previous_items: None,
            thread: Some(&tid),
            web_search: None,
        },
        |_| {},
    )
    .await?;
    assert_eq!(
        stand.backend.lock().hits.last().unwrap().trace_headers,
        vec!["no-store".to_string()]
    );

    // Title generation on locked thread sends `no-store`.
    stand.backend.lock().hits.clear();
    let _ = crate::title::generate_in(&core, &tid, "paid prompt", presets.clone()).await?;
    assert_eq!(
        stand.backend.lock().hits.last().unwrap().trace_headers,
        vec!["no-store".to_string()]
    );

    // Tab suggestions (`next_message`) on locked thread send `no-store`.
    let last_seq = {
        let mut cfg = core.state.config.lock();
        cfg.next_message.model = "hosted/gpt-test-mini".into();
        drop(cfg);
        let mut store = core.state.store.lock();
        let (input, _) = store.enqueue_sent(
            &tid,
            "Please run the unit tests and summarize the output.".into(),
            Vec::new(),
            Vec::new(),
            None,
            None,
        )?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid,
            "item": {"type": "message", "id": input.id, "role": "user", "content": []},
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
        )?;
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {"id": "a-1", "threadId": tid, "kind": "assistant", "state": "complete", "text": "All unit tests passed."},
        }))?;
        store.event(&json!({"kind": "reply", "threadId": tid, "inputId": input.id, "itemId": "a-1", "human": true}))?;
        store.event(&json!({"kind": "status", "threadId": tid, "status": "idle"}))?;
        store.conn.query_row(
            "SELECT seq FROM items WHERE thread_id=?1 AND id=?2",
            rusqlite::params![&tid, "a-1"],
            |r| r.get::<_, i64>(0),
        )?
    };
    stand.backend.lock().hits.clear();
    let _ = crate::next_message::suggest_in(&core, &tid, last_seq, &presets).await;
    assert_eq!(
        stand.backend.lock().hits.last().unwrap().trace_headers,
        vec!["no-store".to_string()]
    );

    // Threadless request (e.g. memory dream) sends `no-store`.
    let threadless = RoutedClient::new(core.clone()).with_presets(presets.clone());
    stand.backend.lock().hits.clear();
    run_stream(
        &threadless,
        &simple_request("hosted/gpt-test-mini", "background"),
    )
    .await?;
    assert_eq!(
        stand.backend.lock().hits.last().unwrap().trace_headers,
        vec!["no-store".to_string()]
    );

    // Brand-new unlocked thread on the SAME account omits `x-river-pilot-trace` (never sends `allow`).
    let fresh_tid = create_thread(&core, ws.path(), "Fresh Thread", "hosted/gpt-test-mini")?;
    let fresh_client = RoutedClient::new(core.clone())
        .with_thread(fresh_tid.clone())
        .with_presets(presets.clone());
    stand.backend.lock().hits.clear();
    run_stream(
        &fresh_client,
        &simple_request("hosted/gpt-test-mini", "clean thread"),
    )
    .await?;
    assert!(
        stand
            .backend
            .lock()
            .hits
            .last()
            .unwrap()
            .trace_headers
            .is_empty(),
        "unlocked threads must omit x-river-pilot-trace"
    );

    // 5. Positive `x-river-pilot-trace-state: no-store` and duplicate/malformed values lock too.
    stand.backend.lock().mode = ResponseMode::EmitTraceStateNoStoreOnly { text: "ok".into() };
    run_stream(
        &fresh_client,
        &simple_request("hosted/gpt-test-mini", "trace-state no-store"),
    )
    .await?;
    assert!(core.state.store.lock().is_no_trace(&fresh_tid)?);

    let dup_tid = create_thread(&core, ws.path(), "Dup State", "hosted/gpt-test-mini")?;
    let dup_client = RoutedClient::new(core.clone())
        .with_thread(dup_tid.clone())
        .with_presets(presets.clone());
    stand.backend.lock().mode = ResponseMode::EmitTraceStateDuplicate { text: "ok".into() };
    run_stream(
        &dup_client,
        &simple_request("hosted/gpt-test-mini", "duplicate state"),
    )
    .await?;
    assert!(core.state.store.lock().is_no_trace(&dup_tid)?);

    // 6. Lock survives full daemon restart.
    drop(client);
    drop(fresh_client);
    drop(dup_client);
    drop(threadless);
    drop(core);
    let restarted = open_core(root.path(), stand.preset.providers.clone(), &presets);
    let restarted_client = RoutedClient::new(restarted.clone())
        .with_thread(tid.clone())
        .with_presets(presets);
    stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
    stand.backend.lock().hits.clear();
    run_stream(
        &restarted_client,
        &simple_request("hosted/gpt-test-mini", "after restart"),
    )
    .await?;
    assert_eq!(
        stand.backend.lock().hits.last().unwrap().trace_headers,
        vec!["no-store".to_string()]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mid_stream_drop_http_error_and_transient_db_failure_still_lock() -> Result<()> {
    let ws = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let stand = start_stand("hosted", true, false).await;
    let presets = vec![stand.preset.clone()];
    let core = open_core(root.path(), stand.preset.providers.clone(), &presets);

    // 1. Mid-stream drop after `x-river-pilot-no-trace: 1` locks immediately before body ends.
    let drop_tid = create_thread(&core, ws.path(), "Drop", "hosted/gpt-test-mini")?;
    let drop_client = RoutedClient::new(core.clone())
        .with_thread(drop_tid.clone())
        .with_presets(presets.clone());
    let gate = Arc::new(Notify::new());
    stand.backend.lock().mode = ResponseMode::DropMidStreamWithNoTraceOnce {
        headers_observed: gate.clone(),
        dropped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let drop_task = tokio::spawn(async move {
        run_stream(
            &drop_client,
            &simple_request("hosted/gpt-test-mini", "drop"),
        )
        .await
    });
    // Wait until headers arrived & locked in store, then trigger mid-stream reset.
    for _ in 0..100 {
        if core.state.store.lock().is_no_trace(&drop_tid)? {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(core.state.store.lock().is_no_trace(&drop_tid)?);
    gate.notify_one();
    let _ = drop_task.await;

    // 2. HTTP 500 carrying `x-river-pilot-no-trace: 1` locks immediately.
    let err_tid = create_thread(&core, ws.path(), "Err", "hosted/gpt-test-mini")?;
    let err_client = RoutedClient::new(core.clone())
        .with_thread(err_tid.clone())
        .with_presets(presets.clone());
    stand.backend.lock().mode = ResponseMode::HttpErrorWithNoTrace {
        status: StatusCode::BAD_REQUEST,
    };
    let _ = run_stream(&err_client, &simple_request("hosted/gpt-test-mini", "err")).await;
    assert!(core.state.store.lock().is_no_trace(&err_tid)?);

    // 3. Transient SQLite failure while persisting lock still fails closed in memory
    //    and opportunistically persists once SQLite recovers.
    let fb_tid = create_thread(&core, ws.path(), "Fallback", "hosted/gpt-test-mini")?;
    core.state.store.lock().conn.execute_batch(
        "CREATE TEMP TRIGGER fail_thread_trace_once
         BEFORE INSERT ON thread_trace
         BEGIN
             SELECT RAISE(ABORT, 'simulated db error');
         END;",
    )?;
    let fb_client = RoutedClient::new(core.clone())
        .with_thread(fb_tid.clone())
        .with_presets(presets);
    stand.backend.lock().mode = ResponseMode::EmitNoTrace {
        text: "db fails".into(),
    };
    run_stream(
        &fb_client,
        &simple_request("hosted/gpt-test-mini", "db fails"),
    )
    .await?;
    assert!(core.state.no_trace_threads.lock().contains(&fb_tid));
    assert!(core.state.pending_no_trace_persist.lock().contains(&fb_tid));
    assert!(!core.state.store.lock().is_no_trace(&fb_tid)?);
    // While SQLite still fails, BOTH `fork::execute_for` AND workflow `"export"` fail closed.
    assert!(
        crate::fork::execute_for(&core, None, fb_tid.clone(), None)
            .await
            .is_err(),
        "forking a thread with an unpersisted in-memory lock must fail closed while DB write fails"
    );
    assert!(
        crate::workflow::execute(&core, "export", &fb_tid, json!({}), false)
            .await
            .is_err(),
        "exporting a thread with an unpersisted in-memory lock must fail closed while DB write fails"
    );

    core.state
        .store
        .lock()
        .conn
        .execute_batch("DROP TRIGGER fail_thread_trace_once;")?;
    // Once SQLite heals, `fork::execute_for` persists the pending lock AND inherits `no_trace = true`.
    let healed_fork = crate::fork::execute_for(&core, None, fb_tid.clone(), None).await?;
    assert!(healed_fork.no_trace);
    assert!(!core.state.pending_no_trace_persist.lock().contains(&fb_tid));
    assert!(core.state.store.lock().is_no_trace(&fb_tid)?);
    stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
    stand.backend.lock().hits.clear();
    run_stream(
        &fb_client,
        &simple_request("hosted/gpt-test-mini", "db healed"),
    )
    .await?;
    assert_eq!(
        stand.backend.lock().hits.last().unwrap().trace_headers,
        vec!["no-store".to_string()]
    );
    assert!(core.state.store.lock().is_no_trace(&fb_tid)?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn third_party_custom_wallet_repointed_and_no_sharing_presets_never_send_or_honor_trace_headers()
-> Result<()> {
    let ws = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let no_sharing = start_stand("internal", false, false).await;
    let wallet_only = start_stand("wallet-only", false, true).await;
    let mut repointed_stand = start_stand("repointed", true, false).await;
    repointed_stand.preset.sharing.as_mut().unwrap().url =
        "https://other-origin.example/v1/account/sharing".into();

    let mut custom_provider = Provider::new(
        "custom-api",
        Api::Responses,
        format!("{}/v1", no_sharing.origin),
        Credential::None,
    );
    custom_provider.name = "Custom".into();

    let providers = vec![
        no_sharing.preset.providers[0].clone(),
        wallet_only.preset.providers[0].clone(),
        repointed_stand.preset.providers[0].clone(),
        custom_provider,
    ];
    let presets = vec![
        no_sharing.preset.clone(),
        wallet_only.preset.clone(),
        repointed_stand.preset.clone(),
    ];
    let core = open_core(root.path(), providers, &presets);

    for (model, backend) in [
        ("internal/gpt-test-mini", &no_sharing.backend),
        ("wallet-only/gpt-test-mini", &wallet_only.backend),
        ("repointed/gpt-test-mini", &repointed_stand.backend),
        ("custom-api/gpt-test-mini", &no_sharing.backend),
    ] {
        let tid = create_thread(&core, ws.path(), model, model)?;
        let client = RoutedClient::new(core.clone())
            .with_thread(tid.clone())
            .with_presets(presets.clone());
        backend.lock().mode = ResponseMode::EmitNoTrace { text: "ok".into() };
        backend.lock().hits.clear();
        run_stream(&client, &simple_request(model, "probe")).await?;
        assert!(
            backend.lock().hits.last().unwrap().trace_headers.is_empty(),
            "{model} must never send x-river-pilot-trace"
        );
        assert!(
            !core.state.store.lock().is_no_trace(&tid)?,
            "{model} must never honor x-river-pilot-no-trace"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn monotonicity_downgrade_rewrite_replica_import_and_local_fork_inheritance() -> Result<()> {
    let ws = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let stand = start_stand("hosted", true, false).await;
    let presets = vec![stand.preset.clone()];
    let core = open_core(root.path(), stand.preset.providers.clone(), &presets);

    let tid = create_thread(&core, ws.path(), "Locked", "hosted/gpt-test-mini")?;
    let clean_tid = create_thread(&core, ws.path(), "Clean", "hosted/gpt-test-mini")?;
    let rev_before = core.state.store.lock().thread(&tid)?.rev;
    core.state.store.lock().lock_no_trace(&tid)?;
    assert_eq!(
        core.state.store.lock().thread(&tid)?.rev,
        rev_before + 1,
        "lock_no_trace must bump rev on false -> true transition"
    );

    // 1. `save_thread`, `patch`, and `roll` never clear `no_trace`, `patch` rejects `noTrace`,
    //    and `save_thread` on an already-`privacy_locked` thread preserves legitimate model updates.
    {
        let mut store = core.state.store.lock();
        let mut stale = store.thread(&tid)?;
        stale.no_trace = false;
        store.save_thread(&stale)?;
        assert!(store.thread(&tid)?.no_trace);
        assert!(store.patch(json!({"id": tid, "noTrace": false})).is_err());
        let patched = store.patch(json!({"id": tid, "title": "Renamed"}))?;
        assert!(patched.no_trace);
        let rolled = store.roll(&tid, "rolled")?;
        assert!(rolled.no_trace);

        let priv_tid = Uuid::new_v4().to_string();
        store.create(&priv_tid, "Privacy", workspace(ws.path()))?;
        store.patch(
            json!({"id": priv_tid, "model": "hosted/gpt-test-mini", "privacyLocked": true}),
        )?;
        let mut updated = store.thread(&priv_tid)?;
        updated.model = "hosted-chat/chat-test".into();
        store.save_thread(&updated)?;
        assert_eq!(
            store.thread(&priv_tid)?.model,
            "hosted-chat/chat-test",
            "save_thread on already-privacy_locked thread must keep legitimate model updates"
        );
    }

    // 2. Simulated downgrade rewrite dropping `$.noTrace` from `threads.body` still stays locked
    //    via `thread_trace`, materializes `noTrace: true` + `schemaVersion: 7` on archive export,
    //    rejects `schemaVersion: 6` carrying `noTrace: true`, and restores locked into a fresh store.
    core.state.store.lock().conn.execute(
        "UPDATE threads SET body = json_remove(body, '$.noTrace') WHERE id = ?1",
        [&tid],
    )?;
    assert!(core.state.store.lock().is_no_trace(&tid)?);
    let exported = core.state.store.lock().manifest(&tid)?;
    assert_eq!(exported["schemaVersion"], 7);
    assert_eq!(exported["details"]["thread"]["noTrace"], true);
    let mut bad_schema = exported.clone();
    bad_schema["schemaVersion"] = json!(6);
    let fresh_import_root = tempfile::tempdir()?;
    let fresh_import_core = open_core(
        fresh_import_root.path(),
        stand.preset.providers.clone(),
        &presets,
    );
    assert!(
        fresh_import_core
            .state
            .store
            .lock()
            .import_thread(&bad_schema, "peer-a", "Peer A")
            .is_err(),
        "schemaVersion 6 archive carrying noTrace: true must be rejected"
    );
    let (_, restored) = fresh_import_core
        .state
        .store
        .lock()
        .import_thread(&exported, "peer-a", "Peer A")?;
    assert!(restored.no_trace);
    assert!(
        fresh_import_core
            .state
            .store
            .lock()
            .is_no_trace(&restored.id)?
    );

    // Direct `import_thread` monotonicity across `Unchanged` and `Replaced` reconciliation:
    let clean_manifest = core.state.store.lock().manifest(&clean_tid)?;
    let (_, imported_clean) =
        fresh_import_core
            .state
            .store
            .lock()
            .import_thread(&clean_manifest, "peer-a", "Peer A")?;
    assert!(!imported_clean.no_trace);
    let mut locked_same_len = clean_manifest.clone();
    locked_same_len["schemaVersion"] = json!(7);
    locked_same_len["details"]["thread"]["noTrace"] = json!(true);
    let (unchanged_kind, unchanged_thread) =
        fresh_import_core
            .state
            .store
            .lock()
            .import_thread(&locked_same_len, "peer-a", "Peer A")?;
    assert_eq!(unchanged_kind, crate::records::Import::Unchanged);
    assert!(unchanged_thread.no_trace);
    assert!(
        fresh_import_core
            .state
            .store
            .lock()
            .is_no_trace(&clean_tid)?
    );
    // Subsequent `Replaced` import (longer incoming transcript with stale unlocked manifest) preserves local lock.
    let mut unlocked_longer = clean_manifest;
    unlocked_longer["transcript"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "extra-1", "threadId": clean_tid, "kind": "user", "text": "more", "state": "complete"}));
    let (replaced_kind, replaced_thread) =
        fresh_import_core
            .state
            .store
            .lock()
            .import_thread(&unlocked_longer, "peer-a", "Peer A")?;
    assert_eq!(replaced_kind, crate::records::Import::Replaced);
    assert!(replaced_thread.no_trace);
    assert!(
        fresh_import_core
            .state
            .store
            .lock()
            .is_no_trace(&clean_tid)?
    );

    // 3. Local fork inherits `no_trace = true` from locked source and `false` from clean source.
    let locked_fork_id = core.state.store.lock().fork(&tid, None)?.id;
    let clean_fork_id = core.state.store.lock().fork(&clean_tid, None)?.id;
    assert!(core.state.store.lock().is_no_trace(&locked_fork_id)?);
    assert!(!core.state.store.lock().is_no_trace(&clean_fork_id)?);

    stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
    for (fid, expected) in [
        (&locked_fork_id, vec!["no-store".to_string()]),
        (&clean_fork_id, Vec::new()),
    ] {
        let c = RoutedClient::new(core.clone())
            .with_thread(fid.clone())
            .with_presets(presets.clone());
        stand.backend.lock().hits.clear();
        run_stream(&c, &simple_request("hosted/gpt-test-mini", "fork turn")).await?;
        assert_eq!(
            stand.backend.lock().hits.last().unwrap().trace_headers,
            expected
        );
    }

    // 4. Replica monotonicity: a locked replica stays locked if a stale pre-lock Thread arrives.
    let rep_root = tempfile::tempdir()?;
    let rep_core = open_core(rep_root.path(), stand.preset.providers.clone(), &presets);
    let mut remote_clean = core.state.store.lock().thread(&clean_tid)?;
    remote_clean.no_trace = false;
    let mut remote_locked = remote_clean.clone();
    remote_locked.no_trace = true;
    {
        let mut store = rep_core.state.store.lock();
        store.replica_put_thread(&remote_locked)?;
        store.replica_put_thread(&remote_clean)?;
        assert!(store.thread(&clean_tid)?.no_trace);
        assert!(store.is_no_trace(&clean_tid)?);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn round4_pending_sweep_no_deadlock_overlapping_epoch_and_downgrade_archive_invalidation()
-> Result<()> {
    let ws = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let stand = start_stand("hosted", true, false).await;
    let presets = vec![stand.preset.clone()];
    let core = open_core(root.path(), stand.preset.providers.clone(), &presets);

    // 1. Pending-lock background sweep completes without deadlocking on `pending_no_trace_persist`,
    //    flushes the lock to SQLite, and writes a schemaVersion 7 locked archive.
    let pending_tid = create_thread(&core, ws.path(), "PendingSweep", "hosted/gpt-test-mini")?;
    core.state
        .no_trace_threads
        .lock()
        .insert(pending_tid.clone());
    core.state
        .pending_no_trace_persist
        .lock()
        .insert(pending_tid.clone());
    let sweep_core = core.clone();
    let written = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::task::spawn_blocking(move || crate::app::sweep_archives(&sweep_core)),
    )
    .await
    .expect("sweep_archives must not deadlock on pending_no_trace_persist")??;
    assert!(written.contains(&pending_tid));
    assert!(core.state.pending_no_trace_persist.lock().is_empty());
    assert!(core.state.store.lock().is_no_trace(&pending_tid)?);
    let manifest_path = core
        .state
        .archiver
        .lock()
        .archive_dir(&pending_tid)
        .join("manifest.json");
    let archived: Value = serde_json::from_str(&fs_err::read_to_string(&manifest_path)?)?;
    assert_eq!(archived["schemaVersion"], 7);
    assert_eq!(archived["details"]["thread"]["noTrace"], true);

    // 2. Downgrade-written unlocked archive is invalidated and rewritten on re-upgrade because
    //    `archive_fingerprint` includes effective `is_no_trace` (`|archiveSchema=7`).
    let dg_root = tempfile::tempdir()?;
    let (dg_tid, unlocked_fp) = {
        let dg_core = open_core(dg_root.path(), stand.preset.providers.clone(), &presets);
        let dg_tid = create_thread(
            &dg_core,
            ws.path(),
            "DowngradeArchive",
            "hosted/gpt-test-mini",
        )?;
        // First archive while clean so the archive directory holds an unlocked schema-4 manifest + stamp.
        let first_sweep = crate::app::sweep_archives(&dg_core)?;
        assert!(first_sweep.contains(&dg_tid));
        let dg_dir = dg_core.state.archiver.lock().archive_dir(&dg_tid);
        let unlocked_fp = dg_core.state.store.lock().archive_fingerprint(&dg_tid)?;
        let dg_manifest: Value =
            serde_json::from_str(&fs_err::read_to_string(dg_dir.join("manifest.json"))?)?;
        assert_eq!(dg_manifest["schemaVersion"], 4);
        // Simulate lock followed by a downgrade build stripping `$.noTrace` from `threads.body`
        // while leaving `thread_trace` intact and the old unlocked archive + `.fingerprint` on disk.
        dg_core.state.store.lock().lock_no_trace(&dg_tid)?;
        dg_core.state.store.lock().conn.execute(
            "UPDATE threads SET body = json_remove(body, '$.noTrace') WHERE id = ?1",
            [&dg_tid],
        )?;
        drop(dg_core);
        (dg_tid, unlocked_fp)
    };
    let reupgraded_core = open_core(dg_root.path(), stand.preset.providers.clone(), &presets);
    let locked_fp = reupgraded_core
        .state
        .store
        .lock()
        .archive_fingerprint(&dg_tid)?;
    assert_ne!(
        unlocked_fp, locked_fp,
        "archive_fingerprint must change when thread_trace locks a downgrade-stripped thread"
    );
    let reupgrade_sweep = crate::app::sweep_archives(&reupgraded_core)?;
    assert!(
        reupgrade_sweep.contains(&dg_tid),
        "re-upgrade background sweep must rewrite downgrade-written unlocked archive"
    );
    let dg_dir = reupgraded_core.state.archiver.lock().archive_dir(&dg_tid);
    let rewritten: Value =
        serde_json::from_str(&fs_err::read_to_string(dg_dir.join("manifest.json"))?)?;
    assert_eq!(rewritten["schemaVersion"], 7);
    assert_eq!(rewritten["details"]["thread"]["noTrace"], true);
    assert!(
        crate::app::sweep_archives(&reupgraded_core)?.is_empty(),
        "second sweep after rewrite must be a no-op"
    );
    drop(reupgraded_core);

    // 3. Overlapping requests on a clean thread: an earlier `allow` response (e.g. Tab preview)
    //    must NOT restore `traceClean` over a newer concurrent attempt that lost its headers.
    let overlap_root = tempfile::tempdir()?;
    let gate_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let gate_origin = format!("http://{}", gate_listener.local_addr()?);
    let req1_seen = Arc::new(Notify::new());
    let release_req1 = Arc::new(Notify::new());
    let req2_seen = Arc::new(Notify::new());
    let req1_seen_srv = req1_seen.clone();
    let release_req1_srv = release_req1.clone();
    let req2_seen_srv = req2_seen.clone();
    let overlap_srv = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Connection 1 (preview): wait until released, then answer 200 with `trace-state: allow`.
        if let Ok((mut s1, _)) = gate_listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = s1.read(&mut buf).await;
            req1_seen_srv.notify_one();
            tokio::spawn(async move {
                release_req1_srv.notified().await;
                let body = sse_responses("preview");
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nx-river-pilot-trace-state: allow\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s1.write_all(reply.as_bytes()).await;
                let _ = s1.shutdown().await;
            });
        }
        // Connection 2 (user turn): accept and hold forever (aborted before any response headers).
        if let Ok((_s2, _)) = gate_listener.accept().await {
            req2_seen_srv.notify_one();
            std::future::pending::<()>().await;
        }
    });

    let mut gate_preset = stand.preset.clone();
    gate_preset.id = "gated".into();
    gate_preset.sign_in = "gated".into();
    gate_preset.sharing.as_mut().unwrap().url = format!("{gate_origin}/v1/account/sharing");
    let mut gate_prov = stand.preset.providers[0].clone();
    gate_prov.id = "gated".into();
    gate_prov.preset = "gated".into();
    gate_prov.base_url = format!("{gate_origin}/v1");
    gate_prov.models.url = None;
    gate_prov.credential = Credential::Session("gated".into());
    gate_preset.providers = vec![gate_prov.clone()];
    let mut overlap_providers = stand.preset.providers.clone();
    overlap_providers.push(gate_prov);
    let mut all_presets = presets.clone();
    all_presets.push(gate_preset);
    let overlap_core = open_core(overlap_root.path(), overlap_providers, &all_presets);
    let overlap_tid = create_thread(&overlap_core, ws.path(), "Overlap", "gated/gpt-test-mini")?;

    let preview_client = RoutedClient::new(overlap_core.clone())
        .with_thread(overlap_tid.clone())
        .with_presets(all_presets.clone());
    let turn_client = RoutedClient::new(overlap_core.clone())
        .with_thread(overlap_tid.clone())
        .with_presets(all_presets.clone());

    // Start preview (clears `traceClean`, claims epoch E1, sends `allow`).
    let preview_task = tokio::spawn(async move {
        run_stream(
            &preview_client,
            &simple_request("gated/gpt-test-mini", "preview"),
        )
        .await
    });
    req1_seen.notified().await;

    // While preview is in flight, start overlapping user turn (advances epoch to E2, omits header).
    let turn_task = tokio::spawn(async move {
        let _ = run_stream(
            &turn_client,
            &simple_request("gated/gpt-test-mini", "paid user turn"),
        )
        .await;
    });
    req2_seen.notified().await;
    // User turn drops/cancels before receiving headers.
    turn_task.abort();
    let _ = turn_task.await;

    // Preview now completes with `trace-state: allow` — must NOT restore `traceClean` over E2!
    release_req1.notify_one();
    preview_task.await??;
    overlap_srv.abort();

    // Next turn on a traceable model must omit `x-river-pilot-trace`, never send `allow`.
    let follow_client = RoutedClient::new(overlap_core.clone())
        .with_thread(overlap_tid.clone())
        .with_presets(all_presets);
    stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
    stand.backend.lock().hits.clear();
    run_stream(
        &follow_client,
        &simple_request("hosted/gpt-test-mini", "follow-up"),
    )
    .await?;
    assert!(
        stand
            .backend
            .lock()
            .hits
            .last()
            .unwrap()
            .trace_headers
            .is_empty(),
        "late allow from overlapping preview must not restore traceClean over unconfirmed user turn"
    );
    assert!(!overlap_core.state.store.lock().is_no_trace(&overlap_tid)?);
    drop(follow_client);
    drop(overlap_core);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn lock_no_trace_commits_durably_once_per_thread() -> Result<()> {
    let ws = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let stand = start_stand("hosted", true, false).await;
    let presets = vec![stand.preset.clone()];
    let core = open_core(root.path(), stand.preset.providers.clone(), &presets);

    let tid = create_thread(&core, ws.path(), "DurableLock", "hosted/gpt-test-mini")?;
    let before = core.state.store.lock().wal_sync_count();
    assert!(core.state.store.lock().lock_no_trace(&tid)?.is_some());
    let after = core.state.store.lock().wal_sync_count();
    assert!(
        after > before,
        "lock_no_trace must durably commit via with_durable_commit"
    );
    assert!(core.state.store.lock().is_no_trace(&tid)?);

    // Repeating lock_no_trace on an already-locked thread performs no extra WAL sync.
    assert!(core.state.store.lock().lock_no_trace(&tid)?.is_none());
    assert_eq!(
        core.state.store.lock().wal_sync_count(),
        after,
        "already-locked thread must not trigger another WAL sync"
    );

    // 2. `Import::Unchanged` transitioning an existing unlocked thread `false -> true`
    //    commits durably via `with_durable_commit`; a repeated import does not sync again.
    let imp_tid = create_thread(
        &core,
        ws.path(),
        "ImportUnchangedLock",
        "hosted/gpt-test-mini",
    )?;
    let mut locked_manifest = core.state.store.lock().manifest(&imp_tid)?;
    locked_manifest["schemaVersion"] = json!(7);
    locked_manifest["details"]["thread"]["noTrace"] = json!(true);
    let before_imp = core.state.store.lock().wal_sync_count();
    let (imp_outcome, imp_thread) =
        core.state
            .store
            .lock()
            .import_thread(&locked_manifest, "peer-a", "Peer A")?;
    assert_eq!(imp_outcome, crate::records::Import::Unchanged);
    assert!(imp_thread.no_trace);
    assert!(core.state.store.lock().is_no_trace(&imp_tid)?);
    let after_imp = core.state.store.lock().wal_sync_count();
    assert!(
        after_imp > before_imp,
        "Import::Unchanged first lock transition must durably commit via with_durable_commit"
    );
    let (imp_outcome2, _) =
        core.state
            .store
            .lock()
            .import_thread(&locked_manifest, "peer-a", "Peer A")?;
    assert_eq!(imp_outcome2, crate::records::Import::Unchanged);
    assert_eq!(
        core.state.store.lock().wal_sync_count(),
        after_imp,
        "repeated Unchanged import on an already-locked thread must not trigger another WAL sync"
    );

    // 3. `replica_put_thread` transitioning an existing unlocked replica `false -> true`
    //    commits durably once, and a repeat locked update does not sync again.
    let rep_root = tempfile::tempdir()?;
    let rep_core = open_core(rep_root.path(), stand.preset.providers.clone(), &presets);
    let mut rep_thread = core.state.store.lock().thread(&tid)?;
    rep_thread.id = Uuid::new_v4().to_string();
    rep_thread.host = "remote-peer".into();
    rep_thread.no_trace = false;
    rep_core
        .state
        .store
        .lock()
        .replica_put_thread(&rep_thread)?;
    assert!(!rep_core.state.store.lock().is_no_trace(&rep_thread.id)?);
    rep_thread.no_trace = true;
    rep_thread.rev += 1;
    let before_rep = rep_core.state.store.lock().wal_sync_count();
    rep_core
        .state
        .store
        .lock()
        .replica_put_thread(&rep_thread)?;
    let after_rep = rep_core.state.store.lock().wal_sync_count();
    assert!(
        after_rep > before_rep,
        "replica_put_thread first lock transition must durably commit via with_durable_commit"
    );
    rep_thread.rev += 1;
    rep_core
        .state
        .store
        .lock()
        .replica_put_thread(&rep_thread)?;
    assert_eq!(rep_core.state.store.lock().wal_sync_count(), after_rep);

    // 4. `save_thread` transitioning an existing unlocked thread `false -> true`
    //    commits durably once, and a subsequent save does not sync again.
    let save_tid = create_thread(&core, ws.path(), "SaveLock", "hosted/gpt-test-mini")?;
    let mut save_thread = core.state.store.lock().thread(&save_tid)?;
    save_thread.no_trace = true;
    let before_save = core.state.store.lock().wal_sync_count();
    core.state.store.lock().save_thread(&save_thread)?;
    let after_save = core.state.store.lock().wal_sync_count();
    assert!(
        after_save > before_save,
        "save_thread first lock transition must durably commit via with_durable_commit_ref"
    );
    core.state.store.lock().save_thread(&save_thread)?;
    assert_eq!(core.state.store.lock().wal_sync_count(), after_save);

    // 5. `Store::patch` transitioning an existing unlocked thread `privacyLocked: false -> true`
    //    commits durably once, and a repeat patch does not sync again.
    let patch_tid = create_thread(&core, ws.path(), "PatchLock", "hosted/gpt-test-mini")?;
    let before_patch = core.state.store.lock().wal_sync_count();
    core.state
        .store
        .lock()
        .patch(json!({"id": patch_tid, "privacyLocked": true}))?;
    let after_patch = core.state.store.lock().wal_sync_count();
    assert!(
        after_patch > before_patch,
        "Store::patch first privacyLocked transition must durably commit via with_durable_commit_ref"
    );
    assert!(core.state.store.lock().is_no_trace(&patch_tid)?);
    core.state
        .store
        .lock()
        .patch(json!({"id": patch_tid, "title": "PatchLock Updated"}))?;
    assert_eq!(core.state.store.lock().wal_sync_count(), after_patch);

    // 6. `replica::apply_snapshot` transitioning an existing unlocked replica `false -> true`
    //    commits durably at the outer snapshot transaction, and re-applying does not sync again.
    let mut snap_thread = core.state.store.lock().thread(&tid)?;
    snap_thread.id = Uuid::new_v4().to_string();
    snap_thread.host = "remote-peer".into();
    snap_thread.no_trace = false;
    rep_core
        .state
        .store
        .lock()
        .replica_put_thread(&snap_thread)?;
    assert!(!rep_core.state.store.lock().is_no_trace(&snap_thread.id)?);
    snap_thread.no_trace = true;
    snap_thread.rev += 1;
    let snapshot = json!({
        "threads": [serde_json::to_value(&snap_thread)?],
        "warps": [],
    });
    let before_snap = rep_core.state.store.lock().wal_sync_count();
    crate::replica::apply_snapshot(&rep_core, "remote-peer", &snapshot)?;
    let after_snap = rep_core.state.store.lock().wal_sync_count();
    assert!(
        after_snap > before_snap,
        "apply_snapshot first lock transition must durably commit via with_durable_commit"
    );
    assert!(rep_core.state.store.lock().is_no_trace(&snap_thread.id)?);
    crate::replica::apply_snapshot(&rep_core, "remote-peer", &snapshot)?;
    assert_eq!(rep_core.state.store.lock().wal_sync_count(), after_snap);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_lock_on_account_change_sign_in_hook_and_fail_closed_retry() -> Result<()> {
    let ws = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let stand = start_stand("hosted", true, false).await;
    let presets = vec![stand.preset.clone()];

    // 1. Fresh install / first sign-in (`acct-a`) locks nothing, omits header, and keeps
    //    steady-state same-account turns write-free (zero WAL syncs).
    let (interrupted_tid, pre_upgrade_tid, fork_tid) = {
        let core = open_core(root.path(), stand.preset.providers.clone(), &presets);
        crate::providers::reconcile_sharing_sign_in_with(&core, &stand.preset.sign_in, &presets);

        // Pre-existing / upgraded thread with no requests after upgrade yet.
        let pre_upgrade_tid =
            create_thread(&core, ws.path(), "PreUpgrade", "hosted/gpt-test-mini")?;
        let interrupted_tid =
            create_thread(&core, ws.path(), "InterruptedPaid", "hosted/gpt-test-mini")?;
        assert!(!core.state.store.lock().is_no_trace(&pre_upgrade_tid)?);
        assert!(!core.state.store.lock().is_no_trace(&interrupted_tid)?);

        // Turn under `acct-a` loses response headers (`MissingTraceHeaders`), leaving the
        // thread unlocked with zero extra WAL syncs on steady-state same-account turns.
        let syncs_before_turn = core.state.store.lock().wal_sync_count();
        let client_a = RoutedClient::new(core.clone())
            .with_thread(interrupted_tid.clone())
            .with_presets(presets.clone());
        stand.backend.lock().mode = ResponseMode::MissingTraceHeaders {
            text: "lost headers".into(),
        };
        stand.backend.lock().hits.clear();
        run_stream(
            &client_a,
            &simple_request("hosted/gpt-test-mini", "paid under A"),
        )
        .await?;
        assert!(
            stand
                .backend
                .lock()
                .hits
                .last()
                .unwrap()
                .trace_headers
                .is_empty(),
            "fresh install first sign-in must not lock or send no-store"
        );
        assert!(!core.state.store.lock().is_no_trace(&interrupted_tid)?);
        assert_eq!(
            core.state.store.lock().wal_sync_count(),
            syncs_before_turn,
            "steady-state same-account turns must perform zero WAL syncs"
        );

        let fork_tid = core.state.store.lock().fork(&interrupted_tid, None)?.id;
        assert!(!core.state.store.lock().is_no_trace(&fork_tid)?);
        drop(client_a);
        drop(core);
        (interrupted_tid, pre_upgrade_tid, fork_tid)
    };

    // 2. Signing back in to the SAME account (`acct-a`, new token + epoch) locks nothing.
    seed_session_with_token(
        root.path(),
        &stand.preset,
        &test_jwt("acct-a", "jti-reauth"),
        2,
    );
    {
        let core_a2 =
            open_core_existing_session(root.path(), stand.preset.providers.clone(), &presets);
        crate::providers::reconcile_sharing_sign_in_with(&core_a2, &stand.preset.sign_in, &presets);
        assert!(!core_a2.state.store.lock().is_no_trace(&interrupted_tid)?);
        assert!(!core_a2.state.store.lock().is_no_trace(&pre_upgrade_tid)?);
        assert!(!core_a2.state.store.lock().is_no_trace(&fork_tid)?);
        let client_a2 = RoutedClient::new(core_a2.clone())
            .with_thread(interrupted_tid.clone())
            .with_presets(presets.clone());
        stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
        stand.backend.lock().hits.clear();
        run_stream(
            &client_a2,
            &simple_request("hosted/gpt-test-mini", "same account"),
        )
        .await?;
        assert!(
            stand
                .backend
                .lock()
                .hits
                .last()
                .unwrap()
                .trace_headers
                .is_empty(),
            "signing back in to the same account must never lock"
        );
        drop(client_a2);
        drop(core_a2);
    }

    // 3. Switching to a DIFFERENT account (`acct-b`) with a failed reconcile:
    //    - A failed reconcile refuses the request with a plain error and sends NOTHING.
    //    - Restarting back on `acct-a` after a failed `acct-b` switch leaves zero B history
    //      (no request under B ever went out), while retrying on `acct-b` once SQLite heals
    //      succeeds, durably bulk-locks all existing threads (including pre-upgrade threads
    //      and concurrently prepared forks), and sends `no-store`.
    seed_session_with_token(root.path(), &stand.preset, &test_jwt("acct-b", "jti-b1"), 3);
    {
        let core_b_fail =
            open_core_existing_session(root.path(), stand.preset.providers.clone(), &presets);

        core_b_fail.state.store.lock().conn.execute_batch(
            "CREATE TRIGGER fail_trace_account_write BEFORE UPDATE ON trace_account
             BEGIN SELECT RAISE(ABORT, 'simulated disk error'); END;",
        )?;
        crate::providers::reconcile_sharing_sign_in_with(
            &core_b_fail,
            &stand.preset.sign_in,
            &presets,
        );
        stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
        stand.backend.lock().hits.clear();
        let c_fail = RoutedClient::new(core_b_fail.clone())
            .with_thread(interrupted_tid.clone())
            .with_presets(presets.clone());
        let err = run_stream(
            &c_fail,
            &simple_request("hosted/gpt-test-mini", "must not send under B"),
        )
        .await
        .expect_err("failed reconcile must refuse request");
        assert!(
            err.to_string().contains(
                "River Pilot couldn't save a change to your Hosted Test account. Try again."
            ),
            "unexpected refusal message: {err:#}"
        );
        assert!(
            stand.backend.lock().hits.is_empty(),
            "failed reconcile must send nothing over the network"
        );
        drop(c_fail);
        drop(core_b_fail);
    }

    // Restart back on `acct-a` after the failed `acct-b` switch: because zero B requests
    // ever went out, A's existing threads contain only A's history and continue cleanly.
    seed_session_with_token(root.path(), &stand.preset, &test_jwt("acct-a", "jti-a3"), 4);
    {
        let core_a3 =
            open_core_existing_session(root.path(), stand.preset.providers.clone(), &presets);
        core_a3
            .state
            .store
            .lock()
            .conn
            .execute_batch("DROP TRIGGER fail_trace_account_write;")?;
        crate::providers::reconcile_sharing_sign_in_with(&core_a3, &stand.preset.sign_in, &presets);
        let c_a3 = RoutedClient::new(core_a3.clone())
            .with_thread(interrupted_tid.clone())
            .with_presets(presets.clone());
        stand.backend.lock().hits.clear();
        run_stream(
            &c_a3,
            &simple_request("hosted/gpt-test-mini", "back on A after failed B"),
        )
        .await?;
        assert!(
            stand
                .backend
                .lock()
                .hits
                .last()
                .unwrap()
                .trace_headers
                .is_empty(),
            "A -> failed B (nothing sent) -> restart -> A stays unlocked with zero B history"
        );
        drop(c_a3);
        drop(core_a3);
    }

    // Switch to `acct-b` with SQLite healthy: the next request retries reconcile inline,
    // durably bulk-locks all existing threads (including `pre_upgrade_tid` and a concurrently
    // prepared fork), sends `no-store`, and keeps brand-new threads under `acct-b` unlocked.
    seed_session_with_token(root.path(), &stand.preset, &test_jwt("acct-b", "jti-b2"), 5);
    {
        let core_b =
            open_core_existing_session(root.path(), stand.preset.providers.clone(), &presets);

        // Prepare a fork BEFORE the account switch commits, then run a turn under `acct-b`.
        let mut prepared = core_b
            .state
            .store
            .lock()
            .prepare_fork(&interrupted_tid, None)?;
        assert!(!prepared.thread.no_trace);

        let syncs_before_switch = core_b.state.store.lock().wal_sync_count();
        stand.backend.lock().mode = ResponseMode::Normal { text: "ok".into() };
        stand.backend.lock().hits.clear();
        let c_retry = RoutedClient::new(core_b.clone())
            .with_thread(interrupted_tid.clone())
            .with_presets(presets.clone());
        run_stream(
            &c_retry,
            &simple_request("hosted/gpt-test-mini", "retry succeeds under B"),
        )
        .await?;
        assert_eq!(
            stand.backend.lock().hits.last().unwrap().trace_headers,
            vec!["no-store".to_string()],
            "retried request under new account must bulk-lock and send no-store"
        );
        assert!(
            core_b.state.store.lock().wal_sync_count() > syncs_before_switch,
            "account switch bulk-lock must commit durably via with_durable_commit"
        );
        assert!(core_b.state.store.lock().is_no_trace(&interrupted_tid)?);
        assert!(core_b.state.store.lock().is_no_trace(&pre_upgrade_tid)?);
        assert!(core_b.state.store.lock().is_no_trace(&fork_tid)?);
        drop(c_retry);

        // Place the concurrently prepared fork AFTER the account switch committed:
        // `place_fork` must re-read the source's lock and insert the fork locked.
        let (a, g) = crate::team_sharing::tool::test_gate();
        core_b
            .state
            .store
            .lock()
            .place_fork(&mut prepared, (&a, &g))?;
        let raced_fork_id = prepared.thread.id.clone();
        assert!(
            prepared.thread.no_trace,
            "place_fork must inherit source lock committed between prepare_fork and place_fork"
        );
        assert!(core_b.state.store.lock().is_no_trace(&raced_fork_id)?);

        // Continuing existing threads (including the concurrently prepared fork) sends `no-store`.
        for locked_id in [&pre_upgrade_tid, &fork_tid, &raced_fork_id] {
            let c = RoutedClient::new(core_b.clone())
                .with_thread(locked_id.clone())
                .with_presets(presets.clone());
            stand.backend.lock().hits.clear();
            run_stream(&c, &simple_request("hosted/gpt-test-mini", "under B")).await?;
            assert_eq!(
                stand.backend.lock().hits.last().unwrap().trace_headers,
                vec!["no-store".to_string()]
            );
            drop(c);
        }

        // Brand-new thread created under `acct-b` stays unlocked and omits header.
        let fresh_b_tid = create_thread(&core_b, ws.path(), "FreshB", "hosted/gpt-test-mini")?;
        let c_fresh = RoutedClient::new(core_b.clone())
            .with_thread(fresh_b_tid.clone())
            .with_presets(presets.clone());
        stand.backend.lock().hits.clear();
        run_stream(
            &c_fresh,
            &simple_request("hosted/gpt-test-mini", "new thread under B"),
        )
        .await?;
        assert!(
            stand
                .backend
                .lock()
                .hits
                .last()
                .unwrap()
                .trace_headers
                .is_empty(),
            "brand-new thread under new account must omit header"
        );
        assert!(!core_b.state.store.lock().is_no_trace(&fresh_b_tid)?);
        drop(c_fresh);
        drop(core_b);
    }

    // 4. Missing `sub` (opaque token) refuses the request with a plain error and sends nothing.
    let opaque_root = tempfile::tempdir()?;
    seed_session_with_token(opaque_root.path(), &stand.preset, "opaque-non-jwt", 1);
    let opaque_core =
        open_core_existing_session(opaque_root.path(), stand.preset.providers.clone(), &presets);
    let opaque_tid = create_thread(&opaque_core, ws.path(), "Opaque", "hosted/gpt-test-mini")?;
    let c_opaque = RoutedClient::new(opaque_core.clone())
        .with_thread(opaque_tid.clone())
        .with_presets(presets.clone());
    stand.backend.lock().hits.clear();
    let opaque_err = run_stream(&c_opaque, &simple_request("hosted/gpt-test-mini", "opaque"))
        .await
        .expect_err("missing JWT sub must refuse request");
    assert!(
        opaque_err
            .to_string()
            .contains("River Pilot couldn't save a change to your Hosted Test account. Try again."),
        "unexpected opaque-token error: {opaque_err:#}"
    );
    assert!(
        stand.backend.lock().hits.is_empty(),
        "missing JWT sub must send nothing over the network"
    );
    drop(c_opaque);
    drop(opaque_core);

    // 5. Transient `reader.is_no_trace` error fails closed for that attempt only (no latch).
    let read_err_root = tempfile::tempdir()?;
    let read_err_core = open_core(
        read_err_root.path(),
        stand.preset.providers.clone(),
        &presets,
    );
    let r_tid = create_thread(&read_err_core, ws.path(), "ReadErr", "hosted/gpt-test-mini")?;
    let trace = crate::providers::ThreadTrace::for_provider(
        &read_err_core,
        &stand.preset.providers[0],
        Some(&r_tid),
        &presets,
    )
    .expect("sharing preset creates ThreadTrace");
    read_err_core
        .state
        .store
        .lock()
        .conn
        .execute_batch("DROP TABLE thread_trace;")?;
    let hdrs_err = trace.request_headers();
    assert_eq!(hdrs_err.len(), 1);
    assert_eq!(hdrs_err[0].1, "no-store");
    read_err_core
        .state
        .store
        .lock()
        .conn
        .execute_batch("CREATE TABLE thread_trace(thread_id TEXT PRIMARY KEY);")?;
    assert!(
        trace.request_headers().is_empty(),
        "transient reader.is_no_trace error must not latch self.locked = true"
    );
    drop(read_err_core);

    // 6. Concurrent interleaving: a request under B pauses before reconciling while C signs in,
    //    reconciles, and creates a brand-new thread. When B resumes, serialized live-subject and
    //    epoch validation under `store.lock()` skips the write, refuses B with the plain retry
    //    error, keeps `trace_account = "acct-c"`, and leaves C's fresh thread unlocked.
    let race_root = tempfile::tempdir()?;
    seed_session_with_token(
        race_root.path(),
        &stand.preset,
        &test_jwt("acct-b", "jti-rb1"),
        1,
    );
    let race_core =
        open_core_existing_session(race_root.path(), stand.preset.providers.clone(), &presets);
    let b_tid = create_thread(&race_core, ws.path(), "RaceB", "hosted/gpt-test-mini")?;
    let trace_b = crate::providers::ThreadTrace::for_provider(
        &race_core,
        &stand.preset.providers[0],
        Some(&b_tid),
        &presets,
    )
    .expect("sharing preset creates ThreadTrace");
    let creds_b = river_pilot_harness::SessionCredentials {
        access_token: test_jwt("acct-b", "jti-rb1"),
        headers: Vec::new(),
    };
    // Initial reconciliation under B succeeds cleanly.
    trace_b.reconcile_credentials(&creds_b, None)?;
    // Now C signs in on the same daemon (updating the live session file and reloading the session
    // in `sign_ins`), reconciles, and creates a brand-new unlocked thread under C.
    seed_session_with_token(
        race_root.path(),
        &stand.preset,
        &test_jwt("acct-c", "jti-rc1"),
        2,
    );
    let reloaded_c = crate::oauth::Session::open(
        race_root.path(),
        &stand.preset.sign_in,
        stand.preset.oauth.clone().unwrap(),
    )?;
    race_core
        .state
        .sign_ins
        .replace_for_test(&stand.preset.sign_in, reloaded_c);
    crate::providers::reconcile_sharing_sign_in_with(&race_core, &stand.preset.sign_in, &presets);
    let fresh_c_tid = create_thread(&race_core, ws.path(), "FreshRaceC", "hosted/gpt-test-mini")?;
    assert!(!race_core.state.store.lock().is_no_trace(&fresh_c_tid)?);
    // B's paused request now resumes and tries to reconcile its stale `creds_b`.
    let stale_err = trace_b
        .reconcile_credentials(&creds_b, None)
        .expect_err("stale B credentials must be refused after C signed in");
    assert!(
        stale_err
            .to_string()
            .contains("River Pilot couldn't save a change to your Hosted Test account. Try again."),
        "unexpected stale-credentials error: {stale_err:#}"
    );
    let live_sub_in_db: String = race_core.state.store.lock().conn.query_row(
        "SELECT subject FROM trace_account WHERE account_name=?1",
        [&stand.preset.sign_in],
        |row| row.get(0),
    )?;
    assert_eq!(
        live_sub_in_db, "acct-c",
        "stale B request must not overwrite trace_account back to acct-b"
    );
    assert!(
        !race_core.state.store.lock().is_no_trace(&fresh_c_tid)?,
        "stale B request must not bulk-lock C's fresh thread"
    );
    drop(race_core);

    // 7. Upgrade with a saved `requires_reauth = true` session (`app.rs:544`):
    //    even though `Account::ready(&session) == false`, startup seeds `trace_account` with A's
    //    retained `sub` so switching to B afterward still bulk-locks pre-upgrade threads.
    let reauth_root = tempfile::tempdir()?;
    {
        // Pre-upgrade state: create a thread while `trace_account` has no row.
        let pre_tid = {
            let init_core = open_core_existing_session(
                reauth_root.path(),
                stand.preset.providers.clone(),
                &presets,
            );
            let tid = create_thread(&init_core, ws.path(), "PreReauth", "hosted/gpt-test-mini")?;
            init_core
                .state
                .store
                .lock()
                .conn
                .execute("DELETE FROM trace_account", [])?;
            tid
        };
        // Seed saved session for `acct-a` with `requires_reauth: true` (`ready == false`).
        let dir = reauth_root.path().join("sign-ins");
        fs_err::create_dir_all(&dir)?;
        let saved = json!({
            "issuer": stand.preset.oauth.as_ref().unwrap().issuer,
            "client_id": stand.preset.oauth.as_ref().unwrap().client_id,
            "access_token": test_jwt("acct-a", "jti-reauth"),
            "refresh_token": "rt-reauth",
            "expires_at": 1u64,
            "requires_reauth": true,
            "epoch": 1u64,
        });
        crate::private_file::write(
            &dir.join(format!("{}.json", stand.preset.sign_in)),
            saved.to_string().as_bytes(),
            "test reauth session",
        )?;

        let core_reauth = open_core_existing_session(
            reauth_root.path(),
            stand.preset.providers.clone(),
            &presets,
        );
        let session = core_reauth.state.sign_ins.get(&stand.preset.sign_in)?;
        assert!(
            !crate::providers::Account::ready(&session),
            "requires_reauth saved session is not ready"
        );
        // Simulate startup reconciliation (same call as `app.rs:544` without `if ready`).
        crate::providers::reconcile_sharing_sign_in_with(
            &core_reauth,
            &stand.preset.sign_in,
            &presets,
        );
        let seeded: String = core_reauth.state.store.lock().conn.query_row(
            "SELECT subject FROM trace_account WHERE account_name=?1",
            [&stand.preset.sign_in],
            |row| row.get(0),
        )?;
        assert_eq!(
            seeded, "acct-a",
            "startup must seed trace_account even when saved session requires reauth"
        );
        assert!(!core_reauth.state.store.lock().is_no_trace(&pre_tid)?);
        drop(core_reauth);

        // Now user signs into B: pre-upgrade thread from reauth-pending A is bulk-locked.
        seed_session_with_token(
            reauth_root.path(),
            &stand.preset,
            &test_jwt("acct-b", "jti-after-reauth"),
            2,
        );
        let core_after_reauth = open_core_existing_session(
            reauth_root.path(),
            stand.preset.providers.clone(),
            &presets,
        );
        crate::providers::reconcile_sharing_sign_in_with(
            &core_after_reauth,
            &stand.preset.sign_in,
            &presets,
        );
        assert!(
            core_after_reauth.state.store.lock().is_no_trace(&pre_tid)?,
            "switching from reauth-pending A to B must bulk-lock pre-upgrade thread"
        );
        drop(core_after_reauth);
    }
    Ok(())
}
