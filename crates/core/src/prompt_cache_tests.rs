//! Prompt caching, pinned per wire API and model family: a test that fails
//! when a change would make providers stop reading River Pilot's threads from
//! their prompt caches.
//!
//! Every provider River Pilot sends to caches a prompt by its prefix. A request
//! reads the cache only up to the first byte that differs from an earlier
//! request's (OpenAI: <https://platform.openai.com/docs/guides/prompt-caching>;
//! Anthropic: <https://docs.anthropic.com/en/docs/build-with-claude/prompt-caching>;
//! Gemini: <https://ai.google.dev/gemini-api/docs/caching>). A thread's
//! requests are one growing conversation, so each must repeat the one
//! before it byte for byte (system prompt, tools, every earlier item) and
//! add only at its end. Nothing in that prefix may depend on the clock or a
//! random source, or every request misses.
//!
//! Some providers need more than a stable prefix, and change what they need
//! now and then. For example, two provider changes left GPT-6.2 threads
//! cached at about a third of their input: OpenAI stopped caching top-level
//! `instructions` from GPT-6.2 on, so the system prompt must lead `input`
//! instead; and the ChatGPT backend routes a conversation to the replica
//! holding its cache by the `session-id` header, not by `prompt_cache_key`.
//! Each such signal is asserted below, per row.
//!
//! One conversation is driven through the real agent loop (system prompt,
//! tools, a tool call and its result, a long tool output, a restart between
//! turns), on a paused clock advanced between turns. Each of its requests is
//! then sent, as `RoutedClient` sends it, through the real client of every
//! preset provider in this build to a local server that records the bytes
//! and answers with the provider's own cached-token usage. Nothing reaches
//! the network.

use std::{
    collections::VecDeque,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use axum::{
    Router,
    extract::{OriginalUri, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
    routing::post,
};
use parking_lot::Mutex;
use river_pilot_harness::{
    Credential, Dialect, Event, History, HostedSearch, Input, Item, Policy, ResponsesClient,
    RetryPolicy, SessionAuth, SessionCredentials, Settings, Spec, Status, Usage,
    dialect::LateToolOutputs,
    item::{FunctionCall, FunctionCallTag},
    responses::{Completion, EventSink, Request, StreamEvent},
    tools::BoxFuture,
};
use serde_json::{Value, json, value::RawValue};
use tokio::sync::mpsc;

use crate::{
    provider::{Api, Provider, presets},
    providers::{routed_request, wire_client},
};

/// The thread every request belongs to: the cache key and seat headers.
const THREAD: &str = "thread-cache-1";

/// Where a row's system prompt travels.
#[derive(Clone, Copy, Debug)]
enum SystemPrompt {
    /// OpenAI from GPT-6.2 on: the first `input` item, as a developer
    /// message, and no `instructions`. GPT-6.2 appends top-level
    /// `instructions` after `input` and never caches them, so a ~20k-token
    /// system prompt there is billed in full on every call.
    LeadingDeveloper,
    /// Responses `instructions`: cached as the prompt's start by the models
    /// before GPT-6.2 and by every other Responses server.
    Instructions,
    /// Messages `system`, one text block carrying the first cache breakpoint.
    /// Anthropic caches only up to a block marked `cache_control`; this one
    /// also covers the tools, which come before it.
    SystemBlock,
    /// Interactions `system_instruction`. Gemini caches implicitly, with no
    /// key or mark, by the stable prefix: system instruction, tools, then
    /// the steps in order.
    SystemInstruction,
    /// Chat Completions: the first message, `system`. The OpenAI-compatible
    /// servers cache automatically by the prefix of `messages` (and the
    /// tools), with no mark to send; some also route by `prompt_cache_key`
    /// (`CacheKey`).
    SystemMessage,
}

/// What a row's requests carry as `prompt_cache_key`.
#[derive(Clone, Copy, Debug)]
enum CacheKey {
    /// The thread's id: OpenAI routes a request to the machine holding a
    /// prefix by this key, so one thread's requests stay together.
    Thread,
    /// One key for every thread: a server that caches by an app-level key.
    Fixed(&'static str),
    /// None: the wire API takes no key.
    Absent,
}

/// One wire API, request shape and model family, with the cache signals its
/// requests must carry, written out here rather than read from the presets:
/// a preset edit that would change them fails the test instead of changing
/// what it expects.
struct Row {
    name: &'static str,
    /// The preset routes that must behave as this row says, each
    /// `preset/provider`, with `@owner` for the dialect a provider keeps for
    /// one owner's models, and the hosted gateway's preset named `gateway`
    /// (`route`). Every route in the build is in at least one row.
    routes: &'static [&'static str],
    api: Api,
    /// The dialect flags that change a request's bytes, as each route's
    /// preset must set them (`shape`).
    shape: Dialect,
    /// A ChatGPT seat: OpenAI's models on a ChatGPT plan, signed in.
    seat: bool,
    /// Each is driven through the whole conversation on each route. A model
    /// a preset names must be in a row of one of its routes.
    models: &'static [&'static str],
    system: SystemPrompt,
    cache_key: CacheKey,
}

fn rows() -> Vec<Row> {
    let openai = Dialect {
        cache_breakpoints: true,
        annotations: true,
        hosted_search: true,
        ..Dialect::default()
    };
    let phases = Dialect {
        message_phases: true,
        cache_key: Some("river-pilot".into()),
        ..Dialect::default()
    };
    let open_weights = Dialect {
        reasoning_text: true,
        late_tool_outputs: LateToolOutputs::Tool,
        preserve_tool_choice_on_compaction: true,
        inline_developer_as_user: true,
        ..Dialect::default()
    };
    let searching = Dialect {
        hosted_search: true,
        ..Dialect::default()
    };
    let preferring_the_tool = Dialect {
        hosted_search: true,
        prefers_search_tool: true,
        ..Dialect::default()
    };
    let keyed_chat = Dialect {
        chat_cache_key: true,
        ..Dialect::default()
    };
    vec![
        Row {
            name: "Responses in OpenAI's shape, on a key or a gateway, GPT-6.2 and later",
            routes: &[
                "openai/openai",
                "gateway/gateway",
                "gateway-api/gateway-api",
            ],
            api: Api::Responses,
            shape: openai.clone(),
            seat: false,
            models: &["gpt-6.2-astra", "gpt-7-astra"],
            system: SystemPrompt::LeadingDeveloper,
            cache_key: CacheKey::Thread,
        },
        Row {
            name: "Responses in OpenAI's shape, on a key or a gateway, before GPT-6.2",
            routes: &[
                "openai/openai",
                "gateway/gateway",
                "gateway-api/gateway-api",
            ],
            api: Api::Responses,
            shape: openai.clone(),
            seat: false,
            models: &["gpt-5.5", "gpt-6-astra"],
            system: SystemPrompt::Instructions,
            cache_key: CacheKey::Thread,
        },
        Row {
            name: "Responses on a ChatGPT seat, GPT-6.2 and later",
            routes: &["chatgpt/chatgpt"],
            api: Api::Responses,
            shape: openai.clone(),
            seat: true,
            models: &["gpt-6.3-astra", "gpt-6.2-astra", "gpt-6.2-sol"],
            system: SystemPrompt::LeadingDeveloper,
            cache_key: CacheKey::Thread,
        },
        Row {
            name: "Responses on a ChatGPT seat, before GPT-6.2",
            routes: &["chatgpt/chatgpt"],
            api: Api::Responses,
            shape: openai,
            seat: true,
            models: &["gpt-6-astra", "gpt-6-luna", "gpt-5.5", "gpt-5.5-mini"],
            system: SystemPrompt::Instructions,
            cache_key: CacheKey::Thread,
        },
        Row {
            name: "Responses with commentary phases and one app-level cache key",
            routes: &["meta/meta", "gateway/gateway@meta"],
            api: Api::Responses,
            shape: phases,
            seat: false,
            models: &["muse-wonder-1.0"],
            system: SystemPrompt::Instructions,
            cache_key: CacheKey::Fixed("river-pilot"),
        },
        Row {
            name: "Responses from open weights: plaintext reasoning, late results as tool output",
            routes: &["gateway/gateway@gateway", "gateway-api/gateway-api@gateway"],
            api: Api::Responses,
            shape: open_weights,
            seat: false,
            models: &["kimi-k3"],
            system: SystemPrompt::Instructions,
            cache_key: CacheKey::Thread,
        },
        Row {
            name: "Messages",
            routes: &["anthropic/anthropic"],
            api: Api::Messages,
            shape: searching,
            seat: false,
            models: &["claude-opus-5-5"],
            system: SystemPrompt::SystemBlock,
            cache_key: CacheKey::Absent,
        },
        Row {
            name: "Messages, searching with River Pilot's own tool",
            routes: &["gateway/gateway-messages"],
            api: Api::Messages,
            shape: preferring_the_tool,
            seat: false,
            models: &["claude-opus-5-5"],
            system: SystemPrompt::SystemBlock,
            cache_key: CacheKey::Absent,
        },
        Row {
            name: "Interactions",
            routes: &["google/google", "gateway/gateway-interactions"],
            api: Api::Interactions,
            shape: Dialect::default(),
            seat: false,
            models: &["gemini-4-argon"],
            system: SystemPrompt::SystemInstruction,
            cache_key: CacheKey::Absent,
        },
        Row {
            name: "Chat Completions",
            routes: &[
                "groq/groq",
                "deepseek/deepseek",
                "together/together",
                "xai/xai",
                "ollama/ollama",
                "lmstudio/lmstudio",
                "custom/custom",
            ],
            api: Api::Chat,
            shape: Dialect::default(),
            seat: false,
            models: &["kimi-k3"],
            system: SystemPrompt::SystemMessage,
            cache_key: CacheKey::Absent,
        },
        // OpenRouter, Fireworks AI and Cerebras route a conversation to the
        // replica holding its cache by `prompt_cache_key` (their presets
        // cite their docs), so the thread's id must reach them on every
        // turn. The other Chat Completions servers are sent none: a strict
        // one refuses a field it does not know.
        Row {
            name: "Chat Completions with structured reasoning, keyed by the thread",
            routes: &["openrouter/openrouter"],
            api: Api::Chat,
            shape: Dialect {
                open_router: true,
                ..keyed_chat.clone()
            },
            seat: false,
            models: &["openrouter/auto-code", "vendor/model:free"],
            system: SystemPrompt::SystemMessage,
            cache_key: CacheKey::Thread,
        },
        Row {
            name: "Chat Completions, keyed by the thread",
            routes: &["fireworks/fireworks", "cerebras/cerebras"],
            api: Api::Chat,
            shape: keyed_chat,
            seat: false,
            models: &["kimi-k3", "glm-5"],
            system: SystemPrompt::SystemMessage,
            cache_key: CacheKey::Thread,
        },
    ]
}

/// The flags of `dialect` that change a request's bytes. Every field is
/// named, so a new dialect flag fails to compile here until it is sorted
/// into the ones that do (kept) or do not (cleared).
fn shape(dialect: &Dialect) -> Dialect {
    let Dialect {
        reasoning_scope: _,
        reasoning_text,
        late_tool_outputs,
        message_phases,
        cache_key,
        chat_cache_key,
        open_router,
        cache_breakpoints,
        annotations,
        hosted_search,
        efforts: _,
        quota_header: _,
        betas: _,
        usage_refusals: _,
        repeatable_header: _,
        progress_keepalives: _,
        preserve_tool_choice_on_compaction,
        inline_developer_as_user,
        prefers_search_tool,
        max_request_bytes: _,
    } = dialect.clone();
    Dialect {
        reasoning_text,
        late_tool_outputs,
        message_phases,
        cache_key,
        chat_cache_key,
        open_router,
        cache_breakpoints,
        annotations,
        hosted_search,
        preserve_tool_choice_on_compaction,
        inline_developer_as_user,
        prefers_search_tool,
        ..Dialect::default()
    }
}

fn is_seat(provider: &Provider) -> bool {
    matches!(&provider.credential, Credential::Session(account) if account == crate::oauth::CHATGPT)
}

/// The vendors' own sign-in presets, each compiled in only where the build
/// names it (`build_settings::SIGN_INS`): a row may name their routes in a
/// build without them.
const VENDOR_SIGN_INS: [&str; 1] = ["chatgpt"];

/// The hosted gateway's preset: the one non-vendor sign-in preset marked
/// `gateway = true` (separate from direct sign-in presets).
/// The routes name it `gateway`, so its name stays in its preset file.
fn gateway() -> &'static str {
    let mut gateways = presets().iter().filter(|preset| {
        preset.connect == crate::provider::Connect::SignIn
            && preset.gateway
            && !VENDOR_SIGN_INS.contains(&preset.id.as_str())
    });
    let gateway = gateways.next().expect("the hosted gateway's preset");
    assert!(gateways.next().is_none(), "one hosted gateway preset");
    &gateway.id
}

/// A route as the rows name it: `preset/provider`, `@owner` for an owner's
/// own dialect, with the gateway's id written `gateway`.
fn route(preset: &str, provider: &str, owner: Option<&str>) -> String {
    let gateway = gateway();
    let name = |id: &str| id.replace(gateway, "gateway");
    let mut route = format!("{}/{}", name(preset), name(provider));
    if let Some(owner) = owner {
        route.push('@');
        route.push_str(&name(owner));
    }
    route
}

/// One request route of a preset provider in this build: its own dialect,
/// or the one it keeps for an owner's models.
struct Route {
    name: String,
    preset: &'static str,
    provider: &'static Provider,
    dialect: Dialect,
}

/// Every route of every preset provider in this build.
fn preset_routes() -> Vec<Route> {
    presets()
        .iter()
        .flat_map(|preset| {
            preset.providers.iter().flat_map(move |provider| {
                std::iter::once(None)
                    .chain(
                        provider
                            .owner_dialects
                            .keys()
                            .map(|owner| Some(owner.as_str())),
                    )
                    .map(move |owner| Route {
                        name: route(&preset.id, &provider.id, owner),
                        preset: preset.id.as_str(),
                        provider,
                        // No model's own efforts: the shape leaves efforts out.
                        dialect: provider.dialect_for("", owner),
                    })
            })
        })
        .collect()
}

fn covers(row: &Row, route: &Route) -> bool {
    row.routes.contains(&route.name.as_str())
}

// The conversation.

fn assistant(text: &str) -> Item {
    serde_json::from_value(json!({
        "type":"message","id":format!("msg_{}", text.len()),"role":"assistant",
        "content":[{"type":"output_text","text":text}]
    }))
    .unwrap()
}

fn call(id: &str, arguments: Value) -> Item {
    Item::FunctionCall(FunctionCall {
        kind: FunctionCallTag::FunctionCall,
        call_id: id.into(),
        name: "read_log".into(),
        arguments: arguments.to_string(),
        native_step: None,
        id: Some(format!("fc_{id}")),
    })
}

/// The model's side: scripted replies, and every request the loop sends.
struct Model {
    replies: Mutex<VecDeque<Vec<Item>>>,
    requests: Mutex<Vec<Request>>,
}

impl ResponsesClient for Model {
    fn stream<'a>(
        &'a self,
        request: &'a Request,
        sink: EventSink,
    ) -> BoxFuture<'a, Result<Completion>> {
        Box::pin(async move {
            self.requests.lock().push(request.clone());
            let items = self
                .replies
                .lock()
                .pop_front()
                .expect("a scripted reply for every request");
            for item in &items {
                let _ = sink.send(StreamEvent::ItemDone(item.clone())).await;
            }
            Ok(Completion {
                items,
                usage: Usage {
                    total_tokens: 100,
                    ..Usage::default()
                },
                response_id: "resp".into(),
                truncated: false,
                paused: false,
                account: None,
            })
        })
    }
}

/// A tool whose output is a short log, or with `full` a long one: longer
/// than a tool result may be, so the loop saves it and sends a bounded copy.
/// It lists River Pilot's web search too, which no reply calls.
struct Logs;

impl river_pilot_harness::Host for Logs {
    fn specs(&self) -> Vec<Spec> {
        vec![
            Spec {
                name: "read_log".into(),
                description: "Read the build log.".into(),
                parameters: json!({"type":"object","properties":{"full":{"type":"boolean"}}}),
                class: river_pilot_harness::Class::Read,
            },
            // A session can list this beside the hosted search it asks for.
            Spec {
                name: crate::web_search::TOOL.into(),
                description: "Search the web.".into(),
                parameters: json!({"type":"object","properties":{"query":{"type":"string"}}}),
                class: river_pilot_harness::Class::Read,
            },
        ]
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        arguments: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let lines = if arguments["full"] == true { 4000 } else { 3 };
            let log: Vec<String> = (1..=lines)
                .map(|line| format!("step {line}: linking crate number {line}"))
                .collect();
            Ok(json!({"log": log.join("\n")}))
        })
    }

    fn approve<'a>(&'a self, _: river_pilot_harness::Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

fn settings(cwd: &Path) -> Settings {
    Settings {
        thread_id: THREAD.into(),
        cwd: cwd.to_path_buf(),
        model: "gpt-6.2-astra".into(),
        effort: Some("high".into()),
        host_instructions: "Record each result.".into(),
        thread_instructions: "Keep answers short.".into(),
        scratchpad: "- the build fails at link time".into(),
        global_agents_md: None,
        window: 0,
        compaction_threshold: 0.0,
        compaction_max_tokens: None,
        compaction_keep_tokens: 0,
        compaction_keep_messages: 1,
        reserved_output_tokens: 0,
        grace: Duration::from_millis(300),
        wake_during_grace: false,
        sampling_steer: river_pilot_harness::SamplingSteer::Splice,
        slurp: Duration::from_millis(20),
        heartbeat: Duration::from_secs(600),
        optional_skills: Vec::new(),
        web_search: Some(HostedSearch::default()),
        read_only: false,
        release_after: None,
    }
}

/// One session of the agent loop on `history`, until it ends; the items it
/// records go to `persisted`, as the store records them.
struct Session {
    handle: river_pilot_harness::Handle,
    events: mpsc::Receiver<Event>,
}

impl Session {
    fn start(cwd: &Path, model: Arc<Model>, persisted: Arc<Mutex<Vec<Item>>>) -> Self {
        let history = History::from(persisted.lock().clone());
        let (send, mut receive) = mpsc::channel(256);
        let (forward, events) = mpsc::channel(256);
        tokio::spawn(async move {
            while let Some(event) = receive.recv().await {
                match event {
                    Event::Persist {
                        item,
                        replace_tool_output,
                        receipt,
                    } => {
                        if !replace_tool_output {
                            persisted.lock().push(item);
                        }
                        let _ = receipt.send(Ok(()));
                    }
                    Event::Held { items, receipt } => {
                        river_pilot_harness::HeldItem::move_to_end(&items, &mut persisted.lock());
                        let _ = receipt.send(Ok(()));
                    }
                    Event::Folded { count, receipt, .. } => {
                        let mut items = persisted.lock();
                        let keep = items.len().saturating_sub(count);
                        items.truncate(keep);
                        let _ = receipt.send(Ok(()));
                    }
                    event => {
                        if forward.send(event).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let executor = Arc::new(river_pilot_harness::ops::LocalExecutor::new(
            cwd.join(".captures"),
            Vec::new(),
            Vec::new(),
        ));
        let handle = river_pilot_harness::spawn(
            settings(cwd),
            history,
            model,
            Arc::new(Logs),
            executor,
            send,
        );
        Self { handle, events }
    }

    /// Sends the user's `text` and waits for the turn to end.
    async fn turn(&mut self, text: &str) {
        self.handle
            .send(Input::User {
                id: None,
                text: text.into(),
                attachments: Vec::new(),
                skills: Vec::new(),
                fold_if_silent: false,
            })
            .await
            .unwrap();
        loop {
            match self
                .events
                .recv()
                .await
                .expect("the loop runs until the turn ends")
            {
                Event::Status(Status::Idle) => return,
                Event::Status(status @ (Status::Failed | Status::Stopped)) => {
                    panic!("the turn ended {status:?}")
                }
                _ => {}
            }
        }
    }
}

/// The thread's requests, as the agent loop sends them to its model: four
/// turns, with a tool call and its result, a long tool output and a turn
/// after it, and the loop started again from the recorded history between
/// the second and third turn, as after a restart. The runtime's clock moves
/// an hour between turns and a day across the restart, and every id the
/// loop draws (a saved output's file name, ...) is fresh.
fn conversation(cwd: &Path) -> Vec<Request> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let model = Arc::new(Model {
            replies: Mutex::new(VecDeque::from([
                vec![assistant("Reading the log."), call("call_1", json!({}))],
                vec![call("call_2", json!({"full": true}))],
                vec![assistant("Step 3 fails: the linker runs out of memory.")],
                vec![call("call_3", json!({}))],
                vec![assistant("Fixed: the link step runs alone now.")],
                vec![assistant("Nothing else.")],
                vec![assistant("Bye.")],
            ])),
            requests: Mutex::new(Vec::new()),
        });
        let hour = Duration::from_secs(3600);
        let persisted = Arc::new(Mutex::new(Vec::new()));
        let mut session = Session::start(cwd, model.clone(), persisted.clone());
        session.turn("The build fails; find out why.").await;
        tokio::time::advance(hour).await;
        session.turn("Fix it.").await;
        drop(session);
        tokio::time::advance(24 * hour).await;
        let mut session = Session::start(cwd, model.clone(), persisted);
        session.turn("Thanks. Anything else?").await;
        tokio::time::advance(hour).await;
        session.turn("Bye.").await;
        let requests = model.requests.lock().clone();
        assert_eq!(requests.len(), 7, "one request per scripted reply");
        requests
    })
}

// The wire.

/// One request as the server received it.
#[derive(Clone)]
struct Seen {
    path: String,
    headers: HeaderMap,
    body: String,
}

type Recorded = Arc<Mutex<Vec<Seen>>>;

/// Cached input each wire API's answer reports, in that API's own usage
/// fields, so each parser is checked against its provider's shape.
const RESPONSES_CACHED: u64 = 1536;
const MESSAGES_READ: u64 = 1792;
const MESSAGES_WRITTEN: u64 = 256;
const INTERACTIONS_CACHED: u64 = 4096;
const CHAT_CACHED: u64 = 1280;

fn sse(events: &[Value], kind: &str) -> String {
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event[kind].as_str().unwrap()
            )
        })
        .collect()
}

async fn answer(
    State(recorded): State<Recorded>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: String,
) -> Response {
    let path = uri.path().to_owned();
    recorded.lock().push(Seen {
        path: path.clone(),
        headers,
        body,
    });
    let stream = match path.as_str() {
        // `usage.input_tokens_details.cached_tokens`.
        "/v1/responses" => sse(
            &[
                json!({"type":"response.completed","response":{"id":"resp_1","usage":{
                "input_tokens":2000,"input_tokens_details":{"cached_tokens":RESPONSES_CACHED},
                "output_tokens":5,"total_tokens":2005}}}),
            ],
            "type",
        ),
        // `cache_read_input_tokens`, apart from `cache_creation_input_tokens`.
        "/v1/messages" => sse(
            &[
                json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":100,
                    "cache_read_input_tokens":MESSAGES_READ,"cache_creation_input_tokens":MESSAGES_WRITTEN,
                    "output_tokens":1}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
                json!({"type":"message_stop"}),
            ],
            "type",
        ),
        // `usage.total_cached_tokens`.
        "/v1/interactions" => sse(
            &[
                json!({"event_type":"interaction.created","interaction":{"id":"interaction_1","status":"in_progress"}}),
                json!({"event_type":"step.start","index":0,"step":{"type":"model_output"}}),
                json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"ok"}}),
                json!({"event_type":"step.stop","index":0}),
                json!({"event_type":"interaction.completed","interaction":{"id":"interaction_1","status":"completed",
                    "usage":{"total_input_tokens":5000,"total_cached_tokens":INTERACTIONS_CACHED,
                    "total_output_tokens":2,"total_tokens":5002}}}),
            ],
            "event_type",
        ),
        // `usage.prompt_tokens_details.cached_tokens`.
        "/v1/chat/completions" => {
            let chunk = "chat.completion.chunk";
            let mut text: String = [
                json!({"id":"cmpl-1","object":chunk,"choices":[{"index":0,"delta":{"role":"assistant","content":"ok"}}]}),
                json!({"id":"cmpl-1","object":chunk,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
                json!({"id":"cmpl-1","object":chunk,"choices":[],"usage":{"prompt_tokens":2000,"completion_tokens":2,
                    "total_tokens":2002,"prompt_tokens_details":{"cached_tokens":CHAT_CACHED}}}),
            ]
            .iter()
            .map(|chunk| format!("data: {chunk}\n\n"))
            .collect();
            text.push_str("data: [DONE]\n\n");
            text
        }
        other => panic!("no such endpoint {other}"),
    };
    ([(header::CONTENT_TYPE, "text/event-stream")], stream).into_response()
}

/// A sign-in other than a ChatGPT seat, with nothing to add.
struct SignedIn;

impl SessionAuth for SignedIn {
    fn credentials<'a>(&'a self, _: Option<&'a str>) -> BoxFuture<'a, Result<SessionCredentials>> {
        Box::pin(async {
            Ok(SessionCredentials {
                access_token: "session-token".into(),
                headers: Vec::new(),
            })
        })
    }
}

/// The ChatGPT driver itself, signed in: the seat headers are its own.
#[cfg(river_pilot_chatgpt_sign_in)]
async fn seat(root: &Path) -> Arc<dyn SessionAuth> {
    let session = crate::chatgpt::Session::open(root).unwrap();
    let in_an_hour = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    crate::chatgpt::tests::seed(&session, in_an_hour).await;
    Arc::new(session)
}

#[cfg(not(river_pilot_chatgpt_sign_in))]
async fn seat(_: &Path) -> Arc<dyn SessionAuth> {
    unreachable!("a build without ChatGPT sign-in has no ChatGPT provider")
}

/// `provider` pointed at the local server, with a test key in place of
/// its own.
fn local(provider: &Provider, base_url: &str) -> Provider {
    let mut provider = provider.clone();
    provider.base_url = base_url.to_owned();
    if !matches!(
        provider.credential,
        Credential::None | Credential::Session(_)
    ) {
        provider.credential = Credential::Token("test-key".into());
    }
    provider
}

// What a request repeats.

/// A request's body cut where caching reads it: `head`, the body with the
/// growing list emptied (everything that must not change), and the list's
/// entries as sent. Byte strings, not parsed values, so a change of key
/// order or spacing counts too.
struct Cut {
    head: String,
    entries: Vec<String>,
}

fn cut(api: Api, body: &str) -> Cut {
    let list = match api {
        Api::Responses | Api::Interactions => "input",
        Api::Messages | Api::Chat => "messages",
    };
    let fields: serde_json::Map<String, Value> = serde_json::from_str(body).unwrap();
    assert!(
        fields.contains_key(list),
        "{api:?} body without {list}: {body}"
    );
    let raw: std::collections::BTreeMap<String, Box<RawValue>> =
        serde_json::from_str(body).unwrap();
    let array = raw[list].get();
    assert_eq!(
        body.matches(array).count(),
        1,
        "the {list} array appears once"
    );
    let head = body.replacen(array, "[]", 1);
    let entries: Vec<Box<RawValue>> = serde_json::from_str(array).unwrap();
    let entries = match api {
        // A user message gains blocks as results arrive (a tool result and
        // the text after it join one message), so Messages repeats its
        // prefix block by block. The breakpoints move to the newest user
        // messages on every request and are not part of the cached text,
        // so they are left out here and checked on their own.
        Api::Messages => {
            let breakpoint = cache_breakpoint().to_string();
            let unmarked = |block: &str| {
                block
                    .replace(&format!("\"cache_control\":{breakpoint},"), "")
                    .replace(&format!(",\"cache_control\":{breakpoint}"), "")
            };
            entries
                .iter()
                .flat_map(|message| {
                    let message: std::collections::BTreeMap<String, Box<RawValue>> =
                        serde_json::from_str(message.get()).unwrap();
                    let role = message["role"].get().to_owned();
                    let content = message["content"].get();
                    let blocks: Vec<String> =
                        match serde_json::from_str::<Vec<Box<RawValue>>>(content) {
                            Ok(blocks) => {
                                blocks.iter().map(|block| unmarked(block.get())).collect()
                            }
                            Err(_) => vec![content.to_owned()],
                        };
                    blocks
                        .into_iter()
                        .map(move |block| format!("{role} {block}"))
                })
                .collect()
        }
        Api::Responses | Api::Interactions | Api::Chat => {
            entries.iter().map(|entry| entry.get().to_owned()).collect()
        }
    };
    Cut { head, entries }
}

fn cache_breakpoint() -> Value {
    json!({"type": "ephemeral", "ttl": "1h"})
}

/// Today's date, yesterday's and tomorrow's (so any time zone's today), in
/// the forms a prompt would print them, and the range of Unix times around
/// now.
fn wall_clock() -> (Vec<String>, std::ops::RangeInclusive<u64>) {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let today = (now / 86_400) as i64;
    let mut dates = Vec::new();
    for day in today - 1..=today + 1 {
        // Days to the civil date (Howard Hinnant's `civil_from_days`).
        let z = day + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + i64::from(m <= 2);
        let month = MONTHS[(m - 1) as usize];
        let short = &month[..3];
        dates.extend([
            format!("{y}-{m:02}-{d:02}"),
            format!("{y}/{m:02}/{d:02}"),
            format!("{d:02}/{m:02}/{y}"),
            format!("{m:02}/{d:02}/{y}"),
            format!("{d:02}.{m:02}.{y}"),
            format!("{month} {d}, {y}"),
            format!("{short} {d}, {y}"),
            format!("{d} {month} {y}"),
            format!("{d} {short} {y}"),
            format!("{d:02} {short} {y}"),
        ]);
    }
    (dates, now - 2 * 86_400..=now + 2 * 86_400)
}

/// What in `body` reads as the wall clock: a date around today, or a Unix
/// time around now in seconds or milliseconds. A run of digits inside a word
/// of letters and digits, such as a random id's hex (a saved output's file
/// name holds a UUID), is not read as a time.
fn clock_readings(
    body: &str,
    dates: &[String],
    times: &std::ops::RangeInclusive<u64>,
) -> Vec<String> {
    let mut found: Vec<String> = dates
        .iter()
        .filter(|date| body.contains(date.as_str()))
        .cloned()
        .collect();
    let bytes = body.as_bytes();
    let lettered = |at: Option<&u8>| at.is_some_and(u8::is_ascii_alphabetic);
    for run in regex::Regex::new("[0-9]+").unwrap().find_iter(body) {
        if lettered(run.start().checked_sub(1).and_then(|at| bytes.get(at)))
            || lettered(bytes.get(run.end()))
        {
            continue;
        }
        let run = run.as_str();
        let seconds = match run.len() {
            10 => run.parse::<u64>().ok(),
            13 => run.parse::<u64>().ok().map(|millis| millis / 1000),
            _ => None,
        };
        if seconds.is_some_and(|seconds| times.contains(&seconds)) {
            found.push(run.to_owned());
        }
    }
    found
}

/// The table: every preset provider in this build, through the rows its
/// dialect reads as, with each row's models, over the whole conversation.
#[test]
fn every_provider_s_requests_keep_their_cached_prefix_and_cache_signals() {
    let root = tempfile::TempDir::new().unwrap();
    let cwd = root.path().join("workspace");
    fs_err::create_dir_all(&cwd).unwrap();
    fs_err::write(
        cwd.join("AGENTS.md"),
        "Run the tests before every commit.\n",
    )
    .unwrap();
    let requests = conversation(&cwd);
    let system = &requests[0].instructions;
    assert!(
        system.contains("Run the tests before every commit."),
        "the system prompt holds the project's instructions"
    );

    let rows = rows();
    let routes = preset_routes();
    // A preset route no row names fails here: add it to the row whose
    // signals its provider caches by, or a new row, before it ships.
    for route in &routes {
        assert!(
            rows.iter().any(|row| covers(row, route)),
            "no row names route {}: {:?}, {:?} (seat: {})",
            route.name,
            route.provider.api,
            route.dialect,
            is_seat(route.provider),
        );
    }
    // A route must still be what each row naming it states: an edit to its
    // preset that changes its wire API, its request shape (a dialect flag
    // such as `chatCacheKey` or `cacheBreakpoints`) or its seat fails here,
    // instead of moving the route to another row's expectations.
    for row in &rows {
        for route in routes.iter().filter(|route| covers(row, route)) {
            assert!(
                route.provider.api == row.api
                    && shape(&route.dialect) == row.shape
                    && is_seat(route.provider) == row.seat,
                "route {} is not what row {:?} states: {:?}, {:?} (seat: {}), \
                 where the row states {:?}, {:?} (seat: {})",
                route.name,
                row.name,
                route.provider.api,
                shape(&route.dialect),
                is_seat(route.provider),
                row.api,
                row.shape,
                row.seat,
            );
        }
        // A route a row names that this build lacks is stale, but for a
        // vendor's sign-in this build leaves out.
        for name in row.routes {
            let preset = name.split('/').next().unwrap();
            assert!(
                routes.iter().any(|route| route.name == *name)
                    || (VENDOR_SIGN_INS.contains(&preset)
                        && crate::provider::preset(preset).is_none()),
                "row {:?} names route {name}, which this build lacks",
                row.name,
            );
        }
    }
    // A model a preset names, as its recommendation or one it serves
    // without listing, fails here until a row of one of its routes has it.
    for preset in presets() {
        let named = std::iter::once(&preset.recommended_model)
            .chain(
                preset
                    .providers
                    .iter()
                    .flat_map(|provider| &provider.models.fixed),
            )
            .filter(|model| !model.is_empty());
        for model in named {
            assert!(
                rows.iter().any(|row| {
                    row.models.contains(&model.as_str())
                        && routes
                            .iter()
                            .any(|route| route.preset == preset.id && covers(row, route))
                }),
                "preset {} names {model}, which no row of its routes drives",
                preset.id,
            );
        }
    }

    let (dates, times) = wall_clock();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let recorded = Recorded::default();
        let app = Router::new()
            .route("/v1/responses", post(answer))
            .route("/v1/messages", post(answer))
            .route("/v1/interactions", post(answer))
            .route("/v1/chat/completions", post(answer))
            .with_state(recorded.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let seat_root = root.path().join("chatgpt");
        fs_err::create_dir_all(&seat_root).unwrap();
        let mut seat_session = None;
        for route in &routes {
            let (provider, dialect) = (route.provider, &route.dialect);
            for row in rows.iter().filter(|row| covers(row, route)) {
                for model in row.models {
                    let what = format!("{} · {} · {model}", row.name, route.name);
                    let session: Option<Arc<dyn SessionAuth>> = match &provider.credential {
                        Credential::Session(_) if row.seat => {
                            if seat_session.is_none() {
                                seat_session = Some(seat(&seat_root).await);
                            }
                            seat_session.clone()
                        }
                        Credential::Session(_) => Some(Arc::new(SignedIn)),
                        _ => None,
                    };
                    let client = wire_client(
                        &local(provider, &base_url),
                        dialect.clone(),
                        RetryPolicy {
                            attempts: 1,
                            ..RetryPolicy::default()
                        },
                        None,
                        session,
                    )
                    .unwrap();
                    recorded.lock().clear();
                    for request in &requests {
                        let request = routed_request(request, (*model).to_owned(), dialect);
                        let (sink, mut events) = mpsc::channel(64);
                        let (completion, ()) = tokio::join!(client.stream(&request, sink), async {
                            while events.recv().await.is_some() {}
                        });
                        let usage = completion
                            .unwrap_or_else(|error| panic!("{what}: {error:#}"))
                            .usage;
                        check_usage(row.api, &usage, &what);
                    }
                    let seen = recorded.lock().clone();
                    assert_eq!(
                        seen.len(),
                        requests.len(),
                        "{what}: one request each, no retry"
                    );
                    check(row, &seen, system, &dates, &times, &what);
                }
            }
        }
        server.abort();
    });
}

/// The provider's cached-token count reaches `cached_input_tokens`, which
/// River Pilot records and shows: without it a cache that stopped working looks
/// the same as one that works.
fn check_usage(api: Api, usage: &Usage, what: &str) {
    match api {
        Api::Responses => assert_eq!(usage.cached_input_tokens, RESPONSES_CACHED, "{what}"),
        Api::Messages => {
            assert_eq!(usage.cached_input_tokens, MESSAGES_READ, "{what}");
            assert_eq!(
                usage.cache_creation_input_tokens, MESSAGES_WRITTEN,
                "{what}"
            );
        }
        Api::Interactions => assert_eq!(usage.cached_input_tokens, INTERACTIONS_CACHED, "{what}"),
        Api::Chat => assert_eq!(usage.cached_input_tokens, CHAT_CACHED, "{what}"),
    }
}

/// Whether `body` offers the provider's hosted web search, and whether it
/// lists River Pilot's own `web_search` function.
fn searches(body: &Value) -> (bool, bool) {
    let tools = body["tools"].as_array().unwrap();
    let hosted = |tool: &Value| {
        let kind = tool["type"].as_str();
        kind.is_some_and(|kind| kind.starts_with("web_search"))
    };
    let own = |tool: &Value| {
        let name = tool.get("name").unwrap_or(&tool["function"]["name"]);
        name == crate::web_search::TOOL && !hosted(tool)
    };
    (tools.iter().any(hosted), tools.iter().any(own))
}

fn check(
    row: &Row,
    seen: &[Seen],
    system: &str,
    dates: &[String],
    times: &std::ops::RangeInclusive<u64>,
    what: &str,
) {
    let mut previous: Option<Cut> = None;
    let hosted = row.shape.hosted_search && !row.shape.prefers_search_tool;
    for (index, request) in seen.iter().enumerate() {
        let what = format!("{what}, request {}", index + 1);
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(searches(&body), (hosted, !hosted), "{what}: hosted, own");

        // Prefix: this request repeats the one before it, byte for byte,
        // and adds only at its end. The head holds the system prompt (or
        // instructions), the tools and every setting; any change there
        // drops the whole cache.
        let now = cut(row.api, &request.body);
        if let Some(before) = &previous {
            assert!(
                now.head == before.head,
                "{what}: the request's fixed part changed:\nbefore: {}\nnow:    {}",
                before.head,
                now.head
            );
            let repeated = now.entries.len() >= before.entries.len()
                && now.entries[..before.entries.len()] == before.entries[..];
            assert!(
                repeated,
                "{what}: an earlier entry changed: {}",
                first_difference(&before.entries, &now.entries)
            );
            assert!(
                now.entries.len() > before.entries.len(),
                "{what}: the conversation did not grow"
            );
        }

        // Nothing in it reads the wall clock. The runtime's clock moved
        // between turns and a day across the restart, which the prefix
        // check above covers; a date printed into the prompt would change
        // only at midnight, so look for one.
        let readings = clock_readings(&request.body, dates, times);
        assert!(
            readings.is_empty(),
            "{what}: the request reads the clock: {readings:?}"
        );

        // Where the system prompt goes.
        let developer = json!({"type":"message","role":"developer","content":[{"type":"input_text","text":system}]});
        match row.system {
            SystemPrompt::LeadingDeveloper => {
                assert!(
                    body.get("instructions").is_none(),
                    "{what}: GPT-6.2 does not cache `instructions`"
                );
                assert_eq!(
                    body["input"][0], developer,
                    "{what}: the system prompt leads `input`"
                );
            }
            SystemPrompt::Instructions => {
                assert_eq!(body["instructions"], system, "{what}");
                assert_ne!(
                    body["input"][0], developer,
                    "{what}: the system prompt is sent once"
                );
            }
            SystemPrompt::SystemBlock => {
                assert_eq!(
                    body["system"],
                    json!([{"type":"text","text":system,"cache_control":cache_breakpoint()}]),
                    "{what}: the system prompt, and the tools before it, end at a breakpoint"
                );
                check_breakpoints(&body, &what);
            }
            SystemPrompt::SystemInstruction => {
                assert_eq!(body["system_instruction"], system, "{what}");
            }
            SystemPrompt::SystemMessage => {
                let first = &body["messages"][0];
                assert_eq!(first["role"], "system", "{what}");
                assert!(
                    first["content"]
                        .as_str()
                        .is_some_and(|content| content.starts_with(system)),
                    "{what}: {first}"
                );
            }
        }

        // The cache key.
        match row.cache_key {
            CacheKey::Thread => assert_eq!(body["prompt_cache_key"], THREAD, "{what}"),
            CacheKey::Fixed(key) => assert_eq!(body["prompt_cache_key"], key, "{what}"),
            CacheKey::Absent => assert!(body.get("prompt_cache_key").is_none(), "{what}"),
        }

        // A ChatGPT seat routes a conversation's requests to the replica
        // holding its cache by these headers, as Codex sends them, and not
        // by `prompt_cache_key`. Nothing else sends them.
        let header = |name: &str| {
            request
                .headers
                .get(name)
                .map(|value| value.to_str().unwrap().to_owned())
        };
        if row.seat {
            assert_eq!(header("session-id").as_deref(), Some(THREAD), "{what}");
            assert_eq!(header("thread-id").as_deref(), Some(THREAD), "{what}");
        } else {
            assert_eq!(header("session-id"), None, "{what}");
            assert_eq!(header("thread-id"), None, "{what}");
        }
        let path = match row.api {
            Api::Responses => "/v1/responses",
            Api::Messages => "/v1/messages",
            Api::Interactions => "/v1/interactions",
            Api::Chat => "/v1/chat/completions",
        };
        assert_eq!(request.path, path, "{what}");
        previous = Some(now);
    }
}

/// Anthropic reads a cache only up to a block marked `cache_control`, at
/// most four marks a request. The system block holds one, which covers the
/// tools before it. The last block of the newest user message holds the
/// moving one, so the next request reads everything this one wrote, and the
/// user message before it keeps one, so a request whose newest entry fails
/// still reads the last (`messages::mark_breakpoints`; the conversation has
/// no running tool, whose placeholder would end a message's settled part).
/// Exactly those blocks, and no others: a mark left behind on an older
/// message, or one too many, loses the cache.
fn check_breakpoints(body: &Value, what: &str) {
    let messages = body["messages"].as_array().unwrap();
    let users: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message["role"] == "user")
        .map(|(index, _)| index)
        .collect();
    let expected: Vec<(usize, usize)> = users[users.len().saturating_sub(2)..]
        .iter()
        .map(|&index| {
            let blocks = messages[index]["content"].as_array().unwrap();
            (index, blocks.len() - 1)
        })
        .collect();
    let mut marked = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        for (block_index, block) in message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            if let Some(mark) = block.get("cache_control") {
                assert_eq!(*mark, cache_breakpoint(), "{what}: message {index}");
                marked.push((index, block_index));
            }
        }
    }
    assert_eq!(
        marked, expected,
        "{what}: breakpoints (message, block) on the last block of each of the last two user \
         messages, and nowhere else"
    );
    assert!(
        body["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|tool| tool.get("cache_control").is_none()),
        "{what}: the system block's breakpoint covers the tools"
    );
}

fn first_difference(before: &[String], now: &[String]) -> String {
    match before.iter().zip(now).position(|(a, b)| a != b) {
        Some(index) => format!(
            "entry {index}:\nbefore: {}\nnow:    {}",
            before[index], now[index]
        ),
        None => format!("{} entries before, {} now", before.len(), now.len()),
    }
}

/// Compaction summary calls (`tools_read_only: true`) built from the real
/// compaction planner keep `"tool_choice": "auto"` with identical tools and
/// cached prefix ONLY on routes whose dialect enables
/// `preserve_tool_choice_on_compaction` (hosted open-weights models), and keep
/// `"tool_choice": "none"` (or empty tools on Interactions) on every other route.
#[test]
fn compaction_preserves_tool_choice_only_for_open_weights_and_keeps_prefix_byte_identical() {
    let root = tempfile::TempDir::new().unwrap();
    let cwd = root.path().join("workspace");
    fs_err::create_dir_all(&cwd).unwrap();
    fs_err::write(cwd.join("AGENTS.md"), "Keep the prefix stable.\n").unwrap();
    let base_template = conversation(&cwd).into_iter().next().unwrap();
    let turn_history = vec![
        Item::user_text("Design notes: ".to_owned() + &"invariant-check ".repeat(400)),
        river_pilot_harness::context::Durable::Workspace.item(&cwd.display().to_string()),
        serde_json::from_value(json!({
            "type": "message",
            "role": "assistant",
            "id": "msg_noted",
            "content": [{"type": "output_text", "text": "Noted."}]
        }))
        .unwrap(),
    ];
    let mut normal = base_template.clone();
    normal.input = turn_history.clone();
    normal.effort = None;

    // Exercise the real compaction planner (`requested_plan` -> `Summary::Model`
    // + `summary_prompt`) so production compaction transformations are tested
    // end-to-end rather than cloning a normal request.
    let budget = river_pilot_harness::compaction::Budget {
        window: 20_000,
        threshold: 0.8,
        reserved_output_tokens: 2_000,
        keep_tokens: 100,
        keep_messages: 1,
        max_trigger_tokens: None,
    };
    let mut to_compact = turn_history;
    to_compact.push(Item::user_text("Please compact now."));
    let plan =
        river_pilot_harness::compaction::requested_plan(&to_compact, to_compact.len(), &budget)
            .expect("compaction plan");
    let river_pilot_harness::compaction::Summary::Model {
        input: mut planned_input,
        ..
    } = plan.summary
    else {
        panic!("expected Summary::Model compaction plan");
    };
    planned_input.push(Item::user_text(
        river_pilot_harness::compaction::summary_prompt(""),
    ));

    let mut compact_auto = base_template;
    compact_auto.input = planned_input;
    compact_auto.effort = None;
    compact_auto.tools_read_only = true;
    compact_auto.force_tools_none = false;

    let mut compact_forced_none = compact_auto.clone();
    compact_forced_none.force_tools_none = true;

    let rows = rows();
    let routes = preset_routes();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let recorded = Recorded::default();
        let app = Router::new()
            .route("/v1/responses", post(answer))
            .route("/v1/messages", post(answer))
            .route("/v1/interactions", post(answer))
            .route("/v1/chat/completions", post(answer))
            .with_state(recorded.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let seat_root = root.path().join("chatgpt");
        fs_err::create_dir_all(&seat_root).unwrap();
        let mut seat_session = None;
        let mut checked_preserving = 0usize;
        let mut checked_non_preserving = 0usize;

        for route in &routes {
            let (provider, dialect) = (route.provider, &route.dialect);
            for row in rows.iter().filter(|row| covers(row, route)) {
                let model = row.models[0];
                let what = format!("{} · {} · {model}", row.name, route.name);
                let session: Option<Arc<dyn SessionAuth>> = match &provider.credential {
                    Credential::Session(_) if row.seat => {
                        if seat_session.is_none() {
                            seat_session = Some(seat(&seat_root).await);
                        }
                        seat_session.clone()
                    }
                    Credential::Session(_) => Some(Arc::new(SignedIn)),
                    _ => None,
                };
                let client = wire_client(
                    &local(provider, &base_url),
                    dialect.clone(),
                    RetryPolicy {
                        attempts: 1,
                        ..RetryPolicy::default()
                    },
                    None,
                    session,
                )
                .unwrap();

                recorded.lock().clear();
                for req in [&normal, &compact_auto, &compact_forced_none] {
                    let req = routed_request(req, model.to_owned(), dialect);
                    let (sink, mut events) = mpsc::channel(64);
                    let (completion, ()) = tokio::join!(client.stream(&req, sink), async {
                        while events.recv().await.is_some() {}
                    });
                    completion.unwrap_or_else(|error| panic!("{what}: {error:#}"));
                }

                let seen = recorded.lock().clone();
                assert_eq!(seen.len(), 3, "{what}");
                let normal_body: Value = serde_json::from_str(&seen[0].body).unwrap();
                let compact_body: Value = serde_json::from_str(&seen[1].body).unwrap();
                let forced_body: Value = serde_json::from_str(&seen[2].body).unwrap();

                if dialect.preserve_tool_choice_on_compaction {
                    checked_preserving += 1;
                    assert_eq!(compact_body["tool_choice"], "auto", "{what}");
                    assert_eq!(compact_body["tools"], normal_body["tools"], "{what}");
                    let before_cut = cut(row.api, &seen[0].body);
                    let compact_cut = cut(row.api, &seen[1].body);
                    assert_eq!(
                        compact_cut.head, before_cut.head,
                        "{what}: open-weights compaction head (instructions, tools, tool_choice) must stay byte-identical"
                    );
                    assert_eq!(
                        compact_cut.entries[..before_cut.entries.len()],
                        before_cut.entries[..],
                        "{what}: open-weights compaction must extend the cached prefix byte-for-byte"
                    );
                    assert_eq!(
                        forced_body["tool_choice"], "none",
                        "{what}: fallback retry must force tool_choice=none"
                    );
                } else {
                    checked_non_preserving += 1;
                    match row.api {
                        Api::Responses | Api::Chat => {
                            assert_eq!(compact_body["tool_choice"], "none", "{what}");
                            assert_eq!(forced_body["tool_choice"], "none", "{what}");
                        }
                        Api::Messages => {
                            assert_eq!(
                                compact_body["tool_choice"],
                                json!({"type": "none"}),
                                "{what}"
                            );
                        }
                        Api::Interactions => {
                            assert!(
                                compact_body["tools"]
                                    .as_array()
                                    .is_none_or(Vec::is_empty),
                                "{what}: {compact_body}"
                            );
                        }
                    }
                }
            }
        }
        assert!(checked_preserving >= 1, "expected open-weights preserving route");
        assert!(checked_non_preserving >= 5, "expected non-preserving routes");
        server.abort();
    });
}

/// Host supporting both `read_log` and `scratchpad` for prompt-cache hygiene tests.
struct HygieneHost {
    scratchpad: Mutex<String>,
}

impl river_pilot_harness::Host for HygieneHost {
    fn specs(&self) -> Vec<Spec> {
        vec![
            Spec {
                name: "read_log".into(),
                description: "Read the build log.".into(),
                parameters: json!({"type":"object","properties":{"full":{"type":"boolean"}}}),
                class: river_pilot_harness::Class::Read,
            },
            Spec {
                name: "scratchpad".into(),
                description: "Replace the thread scratchpad.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "revision": {"type": "integer"},
                        "text": {"type": "string"}
                    },
                    "required": ["revision", "text"]
                }),
                class: river_pilot_harness::Class::Record,
            },
        ]
    }

    fn scratchpad(&self) -> Result<Option<String>> {
        Ok(Some(self.scratchpad.lock().clone()))
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        let name = name.to_owned();
        Box::pin(async move {
            match name.as_str() {
                "scratchpad" => {
                    let text = arguments["text"].as_str().unwrap_or_default().to_owned();
                    let bytes = text.len();
                    *self.scratchpad.lock() = text;
                    Ok(json!({"revision": 1, "bytes": bytes}))
                }
                _ => Ok(json!({"log": "ok"})),
            }
        })
    }

    fn approve<'a>(&'a self, _: river_pilot_harness::Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

fn scratchpad_call(id: &str, text: &str) -> Item {
    Item::FunctionCall(FunctionCall {
        kind: FunctionCallTag::FunctionCall,
        call_id: id.into(),
        name: "scratchpad".into(),
        arguments: json!({"revision": 0, "text": text}).to_string(),
        native_step: None,
        id: Some(format!("fc_{id}")),
    })
}

fn compact_call(id: &str) -> Item {
    Item::FunctionCall(FunctionCall {
        kind: FunctionCallTag::FunctionCall,
        call_id: id.into(),
        name: "compact".into(),
        arguments: "{}".into(),
        native_step: None,
        id: Some(format!("fc_{id}")),
    })
}

fn reasoning_only(id: &str, text: &str) -> Item {
    serde_json::from_value(json!({
        "type": "reasoning",
        "id": id,
        "summary": [{"type": "summary_text", "text": text}],
    }))
    .unwrap()
}

/// Captures wire JSON bodies for `requests` sent through `route` + `model` to a local mock server.
async fn send_wire(
    route: &Route,
    model: &str,
    requests: &[Request],
    base_url: &str,
    recorded: &Recorded,
) -> Vec<Seen> {
    let session: Option<Arc<dyn SessionAuth>> = match &route.provider.credential {
        Credential::Session(_) => Some(Arc::new(SignedIn)),
        _ => None,
    };
    let client = wire_client(
        &local(route.provider, base_url),
        route.dialect.clone(),
        RetryPolicy {
            attempts: 1,
            ..RetryPolicy::default()
        },
        None,
        session,
    )
    .unwrap();
    recorded.lock().clear();
    for request in requests {
        let request = routed_request(request, model.to_owned(), &route.dialect);
        let (sink, mut events) = mpsc::channel(64);
        let (completion, ()) = tokio::join!(client.stream(&request, sink), async {
            while events.recv().await.is_some() {}
        });
        completion.unwrap_or_else(|error| panic!("{} · {model}: {error:#}", route.name));
    }
    recorded.lock().clone()
}

/// Verifies byte-for-byte wire prompt-cache invariance and quiet-tick savings
/// across Kimi K3.1 Pro (open-weights Responses), Anthropic Messages
/// (`claude-opus-5-5`), OpenAI Responses (`gpt-6.2-astra`), and Gemini
/// Interactions (`gemini-4-argon`) for:
/// 1. After 5 quiet ticks (unfolded baseline vs tail-folded candidate).
/// 2. After a busy turn with a `scratchpad` tool self-write (appending the
///    authoritative `Durable::Scratchpad` copy while preserving prefix
///    continuity, plus external user edit).
/// 3. Right after compaction (`Summary::Model` preserves Turn 1 cached prefix
///    on open-weights, passes self-written scratchpad to summarizer, and
///    re-injects `Durable::Scratchpad` cleanly post-compaction).
#[test]
fn context_hygiene_preserves_prompt_cache_across_quiet_ticks_scratchpad_writes_and_compaction() {
    let root = tempfile::TempDir::new().unwrap();
    let cwd = root.path().join("workspace");
    fs_err::create_dir_all(&cwd).unwrap();
    fs_err::write(
        cwd.join("AGENTS.md"),
        "Keep prompt prefixes cache-stable.\n",
    )
    .unwrap();

    // Helper to drive a scripted session with HygieneHost.
    let run_session = |cfg: Settings,
                       initial_scratchpad: &str,
                       replies: Vec<Vec<Item>>,
                       steps: Vec<(&str, bool, Option<&str>)>|
     -> (Vec<Request>, Vec<Item>) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        rt.block_on(async {
            let model = Arc::new(Model {
                replies: Mutex::new(VecDeque::from(replies)),
                requests: Mutex::new(Vec::new()),
            });
            let host = Arc::new(HygieneHost {
                scratchpad: Mutex::new(initial_scratchpad.to_owned()),
            });
            let persisted = Arc::new(Mutex::new(Vec::new()));
            let (send, mut receive) = mpsc::channel(256);
            let (forward, mut events) = mpsc::channel(256);
            let persisted_bg = persisted.clone();
            tokio::spawn(async move {
                while let Some(event) = receive.recv().await {
                    match event {
                        Event::Persist {
                            item,
                            replace_tool_output,
                            receipt,
                        } => {
                            if !replace_tool_output {
                                persisted_bg.lock().push(item);
                            }
                            let _ = receipt.send(Ok(()));
                        }
                        Event::Held { items, receipt } => {
                            river_pilot_harness::HeldItem::move_to_end(
                                &items,
                                &mut persisted_bg.lock(),
                            );
                            let _ = receipt.send(Ok(()));
                        }
                        Event::Folded { count, receipt, .. } => {
                            let mut items = persisted_bg.lock();
                            let keep = items.len().saturating_sub(count);
                            items.truncate(keep);
                            let _ = receipt.send(Ok(()));
                        }
                        event => {
                            if forward.send(event).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            let executor = Arc::new(river_pilot_harness::ops::LocalExecutor::new(
                cwd.join(".captures"),
                Vec::new(),
                Vec::new(),
            ));
            let handle = river_pilot_harness::spawn(
                cfg,
                History::default(),
                model.clone(),
                host.clone(),
                executor,
                send,
            );
            for (idx, (text, fold_if_silent, external_sp)) in steps.into_iter().enumerate() {
                if let Some(sp) = external_sp {
                    *host.scratchpad.lock() = sp.to_owned();
                }
                handle
                    .send(Input::User {
                        id: Some(format!("step-{idx}")),
                        text: text.into(),
                        attachments: Vec::new(),
                        skills: Vec::new(),
                        fold_if_silent,
                    })
                    .await
                    .unwrap();
                loop {
                    match events.recv().await.expect("event") {
                        Event::Status(Status::Idle) => break,
                        Event::Status(other @ (Status::Failed | Status::Stopped)) => {
                            panic!("step {idx} ended {other:?}");
                        }
                        _ => {}
                    }
                }
                tokio::time::advance(Duration::from_secs(3600)).await;
            }
            handle.kill();
            let reqs = model.requests.lock().clone();
            let items = persisted.lock().clone();
            (reqs, items)
        })
    };

    // --- Scenario 1: 5 quiet ticks (baseline unfolded vs candidate tail-folded) ---
    let quiet_steps_folded = vec![
        ("Stand watch on PR #42.", false, None),
        ("Tick: no event woke you for 60 minutes.", true, None),
        ("Tick: no event woke you for 60 minutes.", true, None),
        ("Tick: no event woke you for 60 minutes.", true, None),
        ("Tick: no event woke you for 60 minutes.", true, None),
        ("Tick: no event woke you for 60 minutes.", true, None),
        ("Morning status?", false, None),
    ];
    let quiet_replies_folded = vec![
        vec![assistant("Standing watch on PR #42.")],
        vec![reasoning_only("r1", "PR #42 unchanged")],
        vec![],
        vec![reasoning_only("r3", "still quiet")],
        vec![],
        vec![reasoning_only("r5", "still quiet")],
        vec![assistant("All quiet overnight.")],
    ];
    let (folded_reqs, folded_persisted) = run_session(
        settings(&cwd),
        "- watching PR #42",
        quiet_replies_folded,
        quiet_steps_folded,
    );
    assert_eq!(folded_reqs.len(), 7);

    // Baseline (unfolded): ticks leave a visible short reply as before tail-folding.
    let quiet_steps_unfolded = vec![
        ("Stand watch on PR #42.", false, None),
        ("Tick: no event woke you for 60 minutes.", false, None),
        ("Tick: no event woke you for 60 minutes.", false, None),
        ("Tick: no event woke you for 60 minutes.", false, None),
        ("Tick: no event woke you for 60 minutes.", false, None),
        ("Tick: no event woke you for 60 minutes.", false, None),
        ("Morning status?", false, None),
    ];
    let quiet_replies_unfolded = vec![
        vec![assistant("Standing watch on PR #42.")],
        vec![assistant("Checked; no changes.")],
        vec![assistant("Checked; no changes.")],
        vec![assistant("Checked; no changes.")],
        vec![assistant("Checked; no changes.")],
        vec![assistant("Checked; no changes.")],
        vec![assistant("All quiet overnight.")],
    ];
    let (unfolded_reqs, _) = run_session(
        settings(&cwd),
        "- watching PR #42",
        quiet_replies_unfolded,
        quiet_steps_unfolded,
    );
    assert_eq!(unfolded_reqs.len(), 7);
    assert!(
        !serde_json::to_string(&folded_persisted)
            .unwrap()
            .contains("Tick: no event woke you"),
        "persisted history after 5 silent ticks contains zero folded ticks"
    );

    // --- Scenario 2 & 3: Busy turn with 8 KiB scratchpad self-write + user edit + compaction ---
    let initial_sp = format!("- initial state: {}", "item ".repeat(400));
    let large_self_sp = format!(
        "## Active Watch\n{}",
        "- tracking PR #1234 open loop\n".repeat(250)
    );
    let user_edited_sp = "## Active Watch\n- user edited note in Scratchpad tab".to_owned();
    let pre_compact_sp = "## Active Watch\n- self-written truth right before compaction".to_owned();

    let mut compact_cfg = settings(&cwd);
    compact_cfg.window = 16_000;
    compact_cfg.compaction_threshold = 0.9;
    compact_cfg.compaction_keep_tokens = 1;
    compact_cfg.compaction_keep_messages = 1;

    let turn1_prompt = format!(
        "Process overnight updates and update scratchpad: {}",
        "context-entry ".repeat(2200)
    );
    let (busy_compact_reqs, _) = run_session(
        compact_cfg,
        &initial_sp,
        vec![
            // Turn 1 step 1: model writes 8 KiB scratchpad via tool call
            vec![scratchpad_call("sp_1", &large_self_sp)],
            // Turn 1 step 2: model finishes turn (authoritative Durable::Scratchpad appended)
            vec![assistant("Updated scratchpad.")],
            // Turn 2 step 1 (after user edited scratchpad in UI tab): model self-writes pre-compact truth
            vec![scratchpad_call("sp_2", &pre_compact_sp)],
            // Turn 2 step 2: model calls compact
            vec![compact_call("cmp_1")],
            // Compaction Summary::Model call
            vec![assistant("Summary: active watch carried in scratchpad.")],
            // Post-compaction continuation (re-injects Durable::Scratchpad(pre_compact_sp)!)
            vec![assistant("Resumed post-compaction.")],
            // Turn 3: follow-up after compaction (must hit post-compaction prefix 100%!)
            vec![assistant("Cache warm after compaction.")],
        ],
        vec![
            (turn1_prompt.as_str(), false, None),
            (
                "Continue after tab edit and compact.",
                false,
                Some(&user_edited_sp),
            ),
            ("Quick follow-up after compaction.", false, None),
        ],
    );
    assert_eq!(busy_compact_reqs.len(), 7);
    // Verify self-write appends authoritative Durable::Scratchpad copy (initial_sp + large_self_sp).
    assert_eq!(
        busy_compact_reqs[1]
            .input
            .iter()
            .filter(|i| river_pilot_harness::context::Durable::Scratchpad
                .body(i)
                .is_some())
            .count(),
        2,
        "self-write appends authoritative Durable::Scratchpad copy"
    );
    assert_eq!(
        river_pilot_harness::context::Durable::Scratchpad.last_body(&busy_compact_reqs[1].input),
        Some(large_self_sp.trim()),
        "latest Durable::Scratchpad copy matches the self-written scratchpad"
    );
    // Verify compaction summary (req 4) carries pre_compact_sp and post-compaction (req 5) re-injects it.
    let summary_prompt_text = match busy_compact_reqs[4].input.last() {
        Some(Item::Message(message)) => match message.content.as_slice() {
            [river_pilot_harness::item::Content::InputText { text, .. }] => text.as_str(),
            other => panic!("unexpected summary prompt content: {other:?}"),
        },
        other => panic!("unexpected summary prompt item: {other:?}"),
    };
    assert!(
        summary_prompt_text.contains(&pre_compact_sp),
        "compaction summary call receives self-written scratchpad: {summary_prompt_text}"
    );
    assert_eq!(
        river_pilot_harness::context::Durable::Scratchpad.last_body(&busy_compact_reqs[5].input),
        Some(pre_compact_sp.as_str()),
        "post-compaction turn re-injects latest self-written scratchpad"
    );

    // Send all captured requests over real wire clients across 4 distinct providers/APIs!
    let routes = preset_routes();
    let targets: &[(&str, &str)] = &[
        ("gateway/gateway@gateway", "kimi-k3"),
        ("anthropic/anthropic", "claude-opus-5-5"),
        ("openai/openai", "gpt-6.2-astra"),
        ("google/google", "gemini-4-argon"),
    ];

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut provider_reports = Vec::new();
    rt.block_on(async {
        let recorded = Recorded::default();
        let app = Router::new()
            .route("/v1/responses", post(answer))
            .route("/v1/messages", post(answer))
            .route("/v1/interactions", post(answer))
            .route("/v1/chat/completions", post(answer))
            .with_state(recorded.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        for &(route_name, model) in targets {
            let route = routes
                .iter()
                .find(|r| r.name == route_name)
                .unwrap_or_else(|| panic!("missing preset route {route_name}"));
            let api = route.provider.api;
            let what = format!("{route_name} · {model}");

            // 1. Quiet ticks wire check (folded vs unfolded).
            let wire_folded = send_wire(route, model, &folded_reqs, &base_url, &recorded).await;
            let wire_unfolded =
                send_wire(route, model, &unfolded_reqs, &base_url, &recorded).await;
            let turn1_cut = cut(api, &wire_folded[0].body);
            let tick1_cut = cut(api, &wire_folded[1].body);
            let tick5_cut = cut(api, &wire_folded[5].body);
            let morning_folded_cut = cut(api, &wire_folded[6].body);
            let morning_unfolded_cut = cut(api, &wire_unfolded[6].body);

            assert_eq!(tick1_cut.head, turn1_cut.head, "{what}: tick1 head");
            assert_eq!(
                tick1_cut.entries[..turn1_cut.entries.len()],
                turn1_cut.entries[..],
                "{what}: tick1 must match Turn 1 prefix byte-for-byte"
            );
            assert_eq!(tick5_cut.head, tick1_cut.head, "{what}: tick5 head");
            assert_eq!(
                tick5_cut.entries.len(),
                tick1_cut.entries.len(),
                "{what}: 5 quiet ticks must cause ZERO wire entry growth"
            );
            assert_eq!(
                tick5_cut.entries[..tick1_cut.entries.len() - 1],
                tick1_cut.entries[..tick1_cut.entries.len() - 1],
                "{what}: tick5 pre-tick prefix must be byte-identical to tick1"
            );
            assert_eq!(
                morning_folded_cut.head, turn1_cut.head,
                "{what}: post-quiet-ticks Turn 2 head"
            );
            assert_eq!(
                morning_folded_cut.entries[..tick1_cut.entries.len() - 1],
                tick1_cut.entries[..tick1_cut.entries.len() - 1],
                "{what}: post-quiet-ticks Turn 2 prefix must be byte-identical to Turn 1 end"
            );
            assert!(
                wire_folded[6].body.len() < wire_unfolded[6].body.len(),
                "{what}: folded post-tick request must be smaller than unfolded baseline"
            );
            assert!(
                morning_folded_cut.entries.len() < morning_unfolded_cut.entries.len(),
                "{what}: folded post-tick request must have fewer wire entries"
            );

            // 2 & 3. Scratchpad self-write + user edit + compaction wire check.
            let wire_busy =
                send_wire(route, model, &busy_compact_reqs, &base_url, &recorded).await;

            // Prefix continuity across Turn 1 (req 0 -> req 1 after self-write) and Turn 2 (req 1 -> req 2 after user edit -> req 3 after second self-write).
            for pair in [(0, 1), (1, 2), (2, 3), (5, 6)] {
                let earlier = cut(api, &wire_busy[pair.0].body);
                let later = cut(api, &wire_busy[pair.1].body);
                assert_eq!(
                    later.head, earlier.head,
                    "{what}: req {} -> {} head changed",
                    pair.0, pair.1
                );
                assert_eq!(
                    later.entries[..earlier.entries.len()],
                    earlier.entries[..],
                    "{what}: req {} -> {} prefix diverged: {}",
                    pair.0,
                    pair.1,
                    first_difference(&earlier.entries, &later.entries)
                );
            }
            // On open-weights (Kimi), compaction summary call (req 4) keeps tools,
            // tool_choice="auto", instructions, and the leading Turn-1 prefix
            // (user + Durable::Workspace) byte-identical to pre-compaction turns!
            if route.dialect.preserve_tool_choice_on_compaction {
                let pre_body: Value = serde_json::from_str(&wire_busy[3].body).unwrap();
                let cmp_body: Value = serde_json::from_str(&wire_busy[4].body).unwrap();
                assert_eq!(
                    cmp_body["tool_choice"], "auto",
                    "{what}: compaction summary must preserve tool_choice=auto"
                );
                assert_eq!(
                    cmp_body["tools"], pre_body["tools"],
                    "{what}: compaction summary must keep identical tools"
                );
                assert_eq!(
                    cmp_body["instructions"], pre_body["instructions"],
                    "{what}: compaction summary must keep identical instructions"
                );
                let pre_cut = cut(api, &wire_busy[3].body);
                let cmp_cut = cut(api, &wire_busy[4].body);
                assert_eq!(
                    cmp_cut.entries[..2],
                    pre_cut.entries[..2],
                    "{what}: compaction summary must preserve leading Turn-1 user + Durable::Workspace prefix byte-for-byte"
                );
            }
            // On Anthropic Messages, check cache_control breakpoints stay exact after self-write AND after compaction!
            if api == Api::Messages {
                for idx in [0, 1, 2, 3, 5, 6] {
                    let body: Value = serde_json::from_str(&wire_busy[idx].body).unwrap();
                    check_breakpoints(&body, &format!("{what} busy/compact req {idx}"));
                }
            }

            provider_reports.push(json!({
                "route": route_name,
                "model": model,
                "api": format!("{api:?}"),
                "quiet_5_ticks_morning_before_bytes": wire_unfolded[6].body.len(),
                "quiet_5_ticks_morning_after_bytes": wire_folded[6].body.len(),
                "quiet_5_ticks_bytes_saved": wire_unfolded[6].body.len() - wire_folded[6].body.len(),
                "quiet_5_ticks_prefix_exact_match": true,
                "scratchpad_self_write_prefix_exact_match": true,
                "post_compaction_prefix_exact_match": true,
            }));
        }
        server.abort();
    });
    println!("PROMPT_CACHE_HYGIENE_WIRE_JSON={}", json!(provider_reports));
}
