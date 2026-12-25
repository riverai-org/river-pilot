#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]
#[cfg(unix)]
use std::time::Instant;
use std::{
    collections::HashMap, collections::VecDeque, future::Future, pin::Pin, sync::Arc,
    time::Duration,
};

use anyhow::Result;
use parking_lot::Mutex;
use river_pilot_harness::{
    Approval, Auto, Event, History, Host, Input, Item, Policy, ResponsesClient, SamplingSteer,
    Settings, Spec, Status, Usage,
    compaction::SUMMARY_PROMPT,
    context::Durable,
    coordinator::REPLY_SENT_NOTE,
    item::{Content, FunctionCall, FunctionCallTag, Role},
    ops::{Discovery, Executor, LocalExecutor},
    responses::{Completion, EventSink, Request, SignedIn, StreamEvent},
    tools::{BoxFuture, Operation, Outcome, PendingReview},
};
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore, mpsc};

struct Scripted {
    responses: Mutex<VecDeque<Vec<Item>>>,
    requests: Mutex<Vec<Request>>,
    /// On the runtime's clock, which a paused test advances only on timers.
    request_times: Mutex<Vec<tokio::time::Instant>>,
    summary_requests: Mutex<Vec<Request>>,
    compactions: Mutex<u32>,
    compaction_fails: Mutex<bool>,
    /// The summary call completes, but at the output token limit.
    compaction_truncated: Mutex<bool>,
    /// First summary attempt returns a tool call (without waiting on
    /// `compaction_gate`) so the forced-none fallback retry hits the gate.
    compaction_returns_tool_call_once: Mutex<bool>,
    compaction_gate: Mutex<Option<Arc<Semaphore>>>,
    compaction_started: Notify,
    /// The summary streams a delta every ten seconds for this long, as a
    /// large thread's summary does, before it completes.
    compaction_streams_for: Mutex<Duration>,
    stream_failures: Mutex<u32>,
    context_limit_failures: Mutex<u32>,
    /// Ordinal numbers (from 1) of thread requests that fail at the context
    /// limit, whatever came before them.
    context_limit_at: Mutex<Vec<usize>>,
    burst_at: Mutex<Vec<usize>>,
    stream_delay: Mutex<Duration>,
    stream_gates: Mutex<VecDeque<Arc<Semaphore>>>,
    /// Streamed by the next request before it waits on its gate.
    streamed_before_gate: Mutex<Vec<StreamEvent>>,
    /// Streamed by the next request once its gate opens.
    streamed_after_gate: Mutex<Vec<StreamEvent>>,
    request_started: Notify,
    failed_attempt: Mutex<Option<Item>>,
    exhausted: Mutex<bool>,
    usage: Mutex<Usage>,
    truncated: Mutex<u32>,
}

impl Scripted {
    fn new(responses: Vec<Vec<Item>>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
            request_times: Mutex::new(Vec::new()),
            summary_requests: Mutex::new(Vec::new()),
            compactions: Mutex::new(0),
            compaction_fails: Mutex::new(false),
            compaction_truncated: Mutex::new(false),
            compaction_returns_tool_call_once: Mutex::new(false),
            compaction_gate: Mutex::new(None),
            compaction_started: Notify::new(),
            compaction_streams_for: Mutex::new(Duration::ZERO),
            stream_failures: Mutex::new(0),
            context_limit_failures: Mutex::new(0),
            context_limit_at: Mutex::new(Vec::new()),
            burst_at: Mutex::new(Vec::new()),
            stream_delay: Mutex::new(Duration::ZERO),
            stream_gates: Mutex::new(VecDeque::new()),
            streamed_before_gate: Mutex::new(Vec::new()),
            streamed_after_gate: Mutex::new(Vec::new()),
            request_started: Notify::new(),
            failed_attempt: Mutex::new(None),
            exhausted: Mutex::new(false),
            usage: Mutex::new(Usage {
                total_tokens: 100,
                ..Usage::default()
            }),
            truncated: Mutex::new(0),
        })
    }
}

impl Scripted {
    async fn summarize(
        &self,
        items: usize,
        force_tools_none: bool,
        sink: EventSink,
    ) -> Result<Completion> {
        *self.compactions.lock() += 1;
        if !force_tools_none && std::mem::take(&mut *self.compaction_returns_tool_call_once.lock())
        {
            return Ok(Completion {
                items: vec![call("c_summary", "read_file", json!({"path": "a.txt"}))],
                usage: Usage {
                    total_tokens: SUMMARY_TOKENS,
                    ..Usage::default()
                },
                response_id: "summary_tool_call".into(),
                truncated: false,
                paused: false,
                account: None,
            });
        }
        let gate = self.compaction_gate.lock().clone();
        self.compaction_started.notify_one();
        if let Some(gate) = gate {
            gate.acquire().await.expect("compaction gate open").forget();
        }
        let streams_for = *self.compaction_streams_for.lock();
        let mut streamed = Duration::ZERO;
        while streamed < streams_for {
            tokio::time::sleep(Duration::from_secs(10)).await;
            streamed += Duration::from_secs(10);
            let _ = sink
                .send(StreamEvent::TextDelta {
                    item_id: "summary".into(),
                    delta: "more summary ".into(),
                })
                .await;
        }
        if *self.compaction_fails.lock() {
            anyhow::bail!("responses: HTTP 500: unavailable");
        }
        Ok(Completion {
            items: vec![assistant(&format!("[summary of {items} items]"))],
            usage: Usage {
                total_tokens: SUMMARY_TOKENS,
                ..Usage::default()
            },
            response_id: "summary".into(),
            truncated: *self.compaction_truncated.lock(),
            paused: false,
            account: None,
        })
    }
}

const SUMMARY_TOKENS: u64 = 4321;

fn assistant(text: &str) -> Item {
    serde_json::from_value(json!({
        "type":"message","id":format!("msg_{text}"),"role":"assistant",
        "content":[{"type":"output_text","text":text}]
    }))
    .unwrap()
}

fn phased_assistant(text: &str, phase: Option<&str>) -> Item {
    let mut item = assistant(text);
    if let Item::Message(message) = &mut item {
        message.phase = phase.map(str::to_owned);
    }
    item
}

fn call(id: &str, name: &str, arguments: Value) -> Item {
    Item::FunctionCall(FunctionCall {
        kind: FunctionCallTag::FunctionCall,
        call_id: id.into(),
        name: name.into(),
        arguments: arguments.to_string(),
        native_step: None,
        id: Some(format!("fc_{id}")),
    })
}

impl ResponsesClient for Scripted {
    fn stream<'a>(
        &'a self,
        request: &'a Request,
        sink: EventSink,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(Item::Message(last)) = request.input.last()
                && matches!(&last.content[..], [Content::InputText { text, .. }] if text.starts_with(SUMMARY_PROMPT))
            {
                self.summary_requests.lock().push(request.clone());
                return self
                    .summarize(request.input.len() - 1, request.force_tools_none, sink)
                    .await;
            }
            let ordinal = {
                let mut requests = self.requests.lock();
                requests.push(request.clone());
                requests.len()
            };
            self.request_times.lock().push(tokio::time::Instant::now());
            self.request_started.notify_one();
            let failed_attempt = self.failed_attempt.lock().take();
            if let Some(item) = failed_attempt {
                sink.send(StreamEvent::ItemDone(item)).await.unwrap();
                sink.send(StreamEvent::Retry {
                    retry: Some(river_pilot_harness::responses::Retry {
                        attempt: 2,
                        max_attempts: 3,
                        delay: Duration::ZERO,
                        reason: "connection closed".into(),
                        unreachable_since: None,
                        rate_limited_since: None,
                        provider: None,
                        busy_scope: None,
                    }),
                    discard: true,
                })
                .await
                .unwrap();
            }
            let streamed = std::mem::take(&mut *self.streamed_before_gate.lock());
            for event in streamed {
                sink.send(event).await.unwrap();
            }
            let gate = self.stream_gates.lock().pop_front();
            if let Some(gate) = gate {
                gate.acquire().await.expect("model gate open").forget();
            }
            let streamed = std::mem::take(&mut *self.streamed_after_gate.lock());
            for event in streamed {
                sink.send(event).await.unwrap();
            }
            let delay = *self.stream_delay.lock();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if *self.exhausted.lock() {
                return Err(river_pilot_harness::responses::RequestError::Exhausted {
                    message: "stream closed".into(),
                    attempts: 3,
                    outage: None,
                    rate_limited_for: None,
                }
                .into());
            }
            if self.burst_at.lock().contains(&ordinal) {
                sink.send(StreamEvent::Retry {
                    retry: None,
                    discard: true,
                })
                .await
                .unwrap();
                return Err(
                    river_pilot_harness::responses::RequestError::EmptyReasoningBurst {
                        count: 256,
                        elapsed: Duration::from_millis(16830),
                        unsafe_to_replay: false,
                    }
                    .into(),
                );
            }
            if self.context_limit_at.lock().contains(&ordinal) {
                return Err(river_pilot_harness::responses::RequestError::ContextLimit(
                    "Payload Too Large".into(),
                )
                .into());
            }
            if *self.context_limit_failures.lock() > 0 {
                *self.context_limit_failures.lock() -= 1;
                return Err(river_pilot_harness::responses::RequestError::ContextLimit(
                    "context_length_exceeded".into(),
                )
                .into());
            }
            if *self.stream_failures.lock() > 0 {
                *self.stream_failures.lock() -= 1;
                anyhow::bail!("responses: HTTP 400: context_length_exceeded");
            }
            let items = self
                .responses
                .lock()
                .pop_front()
                .unwrap_or_else(|| vec![assistant("done")]);
            for item in &items {
                let _ = sink.send(StreamEvent::ItemDone(item.clone())).await;
            }
            let usage = self.usage.lock().clone();
            let truncated = {
                let mut remaining = self.truncated.lock();
                let truncated = *remaining > 0;
                *remaining = remaining.saturating_sub(1);
                truncated
            };
            let paused = items.last().is_some_and(
                |item| matches!(item, Item::Other(other) if other["type"] == "anthropic_pause"),
            );
            Ok(Completion {
                items,
                usage,
                response_id: "resp".into(),
                truncated,
                paused,
                account: None,
            })
        })
    }
}

struct TestHost {
    approve: bool,
    approvals: Mutex<Vec<Approval>>,
    calls: Mutex<Vec<(String, Value)>>,
    policy: Policy,
}

impl Host for TestHost {
    fn specs(&self) -> Vec<Spec> {
        vec![Spec {
            name: "update_record".into(),
            description: "record".into(),
            parameters: json!({"type":"object"}),
            class: river_pilot_harness::Class::Record,
        }]
    }
    fn call<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let output_chars = arguments["output_chars"].as_u64();
            self.calls.lock().push((name.to_owned(), arguments));
            Ok(match output_chars {
                Some(count) => json!({"text": "é".repeat(count as usize)}),
                None => json!({"ok": true}),
            })
        })
    }
    fn refusal<'a>(&'a self, _: &'a str, arguments: &'a Value) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { arguments["refuse"].as_str().map(str::to_owned) })
    }
    fn approve<'a>(&'a self, request: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            self.approvals.lock().push(request);
            self.approve
        })
    }
    fn policy(&self) -> Policy {
        self.policy
    }
}

fn settings(dir: &std::path::Path) -> Settings {
    Settings {
        thread_id: "t".into(),
        cwd: dir.to_path_buf(),
        model: "test-model".into(),
        effort: None,
        host_instructions: String::new(),
        thread_instructions: String::new(),
        scratchpad: String::new(),
        global_agents_md: None,
        window: 0,
        compaction_threshold: 0.0,
        compaction_max_tokens: None,
        compaction_keep_tokens: 0,
        compaction_keep_messages: 1,
        reserved_output_tokens: 0,
        grace: Duration::from_millis(300),
        wake_during_grace: false,
        slurp: Duration::from_millis(20),
        sampling_steer: SamplingSteer::Splice,
        heartbeat: Duration::from_secs(600),
        optional_skills: Vec::new(),
        web_search: None,
        read_only: false,
        release_after: None,
    }
}

fn local(dir: &std::path::Path) -> Arc<river_pilot_harness::ops::LocalExecutor> {
    Arc::new(river_pilot_harness::ops::LocalExecutor::new(
        dir.join("captures"),
        Vec::new(),
        Vec::new(),
    ))
}

fn spawn(
    settings: Settings,
    history: History,
    client: Arc<dyn ResponsesClient>,
    host: Arc<dyn Host>,
    events: mpsc::Sender<Event>,
) -> river_pilot_harness::Handle {
    spawn_persisting(settings, history, client, host, events, Arc::default())
}

/// `spawn`, recording every persisted item in order, as the store would.
fn spawn_persisting(
    settings: Settings,
    history: History,
    client: Arc<dyn ResponsesClient>,
    host: Arc<dyn Host>,
    events: mpsc::Sender<Event>,
    persisted: Arc<Mutex<Vec<Item>>>,
) -> river_pilot_harness::Handle {
    let executor = local(&settings.cwd);
    spawn_on(settings, history, client, host, executor, events, persisted)
}

/// `spawn_persisting` with tools run by `executor`.
fn spawn_on(
    settings: Settings,
    history: History,
    client: Arc<dyn ResponsesClient>,
    host: Arc<dyn Host>,
    executor: Arc<dyn Executor>,
    events: mpsc::Sender<Event>,
    persisted: Arc<Mutex<Vec<Item>>>,
) -> river_pilot_harness::Handle {
    let (send, mut receive) = mpsc::channel(256);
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
                    if events.send(event).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    river_pilot_harness::spawn(settings, history, client, host, executor, send)
}

async fn drain_until(
    events: &mut mpsc::Receiver<Event>,
    stop: impl Fn(&Event) -> bool,
) -> Vec<Event> {
    drain_until_within(events, Duration::from_secs(10), stop).await
}

/// `drain_until` with each event allowed `limit`, for waits a paused clock
/// skips through, such as a compaction that streams for minutes.
async fn drain_until_within(
    events: &mut mpsc::Receiver<Event>,
    limit: Duration,
    stop: impl Fn(&Event) -> bool,
) -> Vec<Event> {
    let mut collected = Vec::new();
    loop {
        let event = tokio::time::timeout(limit, events.recv())
            .await
            .expect("event within the limit")
            .expect("event channel open");
        let done = stop(&event);
        collected.push(event);
        if done {
            return collected;
        }
    }
}

fn outputs(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::ToolResult { call_id, output } => Some((call_id.clone(), output.clone())),
            _ => None,
        })
        .collect()
}

fn idle(event: &Event) -> bool {
    matches!(
        event,
        Event::Status(Status::Idle | Status::Failed | Status::Stopped)
    )
}

struct FileInstructionsHost {
    path: std::path::PathBuf,
}

impl Host for FileInstructionsHost {
    fn specs(&self) -> Vec<Spec> {
        Vec::new()
    }

    fn thread_instructions(&self) -> Result<Option<String>> {
        Ok(Some(fs_err::read_to_string(&self.path)?))
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async { anyhow::bail!("no tools") })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

#[tokio::test]
async fn file_instructions_keep_the_prefix_until_edited_and_fail_the_turn_when_missing() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("commission.md");
    fs_err::write(&path, "Rules v1").unwrap();
    let host = Arc::new(FileInstructionsHost { path: path.clone() });
    let client = Scripted::new(vec![
        vec![assistant("one")],
        vec![assistant("two")],
        vec![assistant("three")],
    ]);
    let (send, mut receive) = mpsc::channel(256);
    let handle = spawn(
        settings(root.path()),
        History::default(),
        client.clone(),
        host,
        send,
    );
    let mut turn = async |edit: Option<&str>| {
        if let Some(text) = edit {
            fs_err::write(&path, text).unwrap();
        }
        handle
            .send(Input::User {
                id: None,
                text: "Work".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        drain_until(&mut receive, idle).await
    };
    for edit in [None, None, Some("Rules v2")] {
        let events = turn(edit).await;
        assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    }
    fs_err::remove_file(&path).unwrap();
    let events = turn(None).await;
    assert!(matches!(events.last(), Some(Event::Status(Status::Failed))));
    assert!(events.iter().any(|event| matches!(
        event,
        Event::Error(message) if message.contains(&path.display().to_string())
    )));
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 3, "a missing file never reaches the model");
    let copies = |request: &Request| {
        request
            .input
            .iter()
            .filter(|item| {
                Durable::ThreadInstructions
                    .last_body(std::slice::from_ref(item))
                    .is_some()
            })
            .count()
    };
    let newest = |request: &Request| {
        Durable::ThreadInstructions
            .last_body(&request.input)
            .map(str::to_owned)
    };
    assert_eq!(newest(&requests[0]).as_deref(), Some("Rules v1"));
    assert_eq!(copies(&requests[1]), 1, "an unchanged file appends nothing");
    assert_eq!(newest(&requests[2]).as_deref(), Some("Rules v2"));
    assert_eq!(copies(&requests[2]), 2);
    for (earlier, later) in requests.iter().zip(requests.iter().skip(1)) {
        assert_eq!(later.input[..earlier.input.len()], earlier.input[..]);
    }
}

struct InstructionsHost {
    instructions: Mutex<String>,
}

impl Host for InstructionsHost {
    fn specs(&self) -> Vec<Spec> {
        vec![Spec {
            name: "set_thread_instructions".into(),
            description: "Save instructions".into(),
            parameters: json!({"type":"object", "properties":{"instructions":{"type":"string"}}}),
            class: river_pilot_harness::Class::Record,
        }]
    }

    fn thread_instructions(&self) -> Result<Option<String>> {
        Ok(Some(self.instructions.lock().clone()))
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        arguments: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            *self.instructions.lock() = arguments["instructions"].as_str().unwrap().to_owned();
            Ok(json!({"saved":true}))
        })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

#[tokio::test]
async fn thread_instructions_refresh_after_tools_and_between_turns() {
    let root = tempfile::tempdir().unwrap();
    let instruction = "このスレッドの検証結果を毎回報告する。";
    let host = Arc::new(InstructionsHost {
        instructions: Mutex::new(String::new()),
    });
    let client = Scripted::new(vec![
        vec![call(
            "save",
            "set_thread_instructions",
            json!({"instructions":instruction}),
        )],
        vec![call(
            "clear",
            "set_thread_instructions",
            json!({"instructions":""}),
        )],
        vec![assistant("done")],
        vec![assistant("next turn")],
    ]);
    let (send, mut receive) = mpsc::channel(256);
    let handle = spawn(
        settings(root.path()),
        History::default(),
        client.clone(),
        host.clone(),
        send,
    );
    for index in 0..2 {
        if index == 1 {
            *host.instructions.lock() = instruction.into();
        }
        handle
            .send(Input::User {
                id: None,
                text: "Check instructions".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        let events = drain_until(&mut receive, idle).await;
        assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    }
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 4);
    assert!(
        requests
            .iter()
            .all(|request| request.instructions == requests[0].instructions),
        "the system prompt never changes with thread instructions"
    );
    let newest = |request: &Request| {
        Durable::ThreadInstructions
            .last_body(&request.input)
            .map(str::to_owned)
    };
    assert_eq!(newest(&requests[0]), None);
    assert_eq!(newest(&requests[1]).as_deref(), Some(instruction));
    assert_eq!(
        newest(&requests[2]).as_deref(),
        Some(""),
        "clearing appends an explicit empty copy"
    );
    assert_eq!(newest(&requests[3]).as_deref(), Some(instruction));
    for (earlier, later) in requests.iter().zip(requests.iter().skip(1)) {
        assert_eq!(
            later.input[..earlier.input.len()],
            earlier.input[..],
            "every request extends the previous one; the cached prefix survives"
        );
    }
}

struct ScratchpadHost {
    scratchpad: Mutex<String>,
}

impl Host for ScratchpadHost {
    fn specs(&self) -> Vec<Spec> {
        vec![Spec {
            name: "scratchpad".into(),
            description: "Replace the scratchpad".into(),
            parameters: json!({"type":"object", "properties":{"text":{"type":"string"}}}),
            class: river_pilot_harness::Class::Record,
        }]
    }

    fn scratchpad(&self) -> Result<Option<String>> {
        Ok(Some(self.scratchpad.lock().clone()))
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        arguments: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            *self.scratchpad.lock() = arguments["text"].as_str().unwrap().to_owned();
            Ok(json!({"saved":true}))
        })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

#[tokio::test]
async fn scratchpad_edits_append_a_copy_and_keep_the_cached_prefix() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(ScratchpadHost {
        scratchpad: Mutex::new("- waiting on CI".into()),
    });
    let client = Scripted::new(vec![
        vec![call(
            "edit",
            "scratchpad",
            json!({"text":"- CI green\n- open the PR"}),
        )],
        vec![assistant("done")],
        vec![assistant("next turn")],
    ]);
    let (send, mut receive) = mpsc::channel(256);
    let handle = spawn(
        settings(root.path()),
        History::default(),
        client.clone(),
        host.clone(),
        send,
    );
    say(&handle, "Update your scratchpad").await;
    drain_until(&mut receive, idle).await;
    *host.scratchpad.lock() = "- edited in the Scratchpad tab".into();
    say(&handle, "Carry on").await;
    drain_until(&mut receive, idle).await;
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .all(|request| request.instructions == requests[0].instructions
                && !request.instructions.contains("waiting on CI"))
    );
    let newest = |request: &Request| {
        Durable::Scratchpad
            .last_body(&request.input)
            .map(str::to_owned)
    };
    assert_eq!(newest(&requests[0]).as_deref(), Some("- waiting on CI"));
    assert_eq!(
        newest(&requests[1]).as_deref(),
        Some("- CI green\n- open the PR"),
        "the tool edit lands before the next call"
    );
    assert_eq!(
        newest(&requests[2]).as_deref(),
        Some("- edited in the Scratchpad tab"),
        "a user edit lands before the next call"
    );
    for (earlier, later) in requests.iter().zip(requests.iter().skip(1)) {
        assert_eq!(later.input[..earlier.input.len()], earlier.input[..]);
    }
    let anthropic_first = river_pilot_harness::messages::body(&requests[0]).unwrap();
    let anthropic_last = river_pilot_harness::messages::body(&requests[2]).unwrap();
    assert_eq!(anthropic_first["system"], anthropic_last["system"]);
    assert_eq!(anthropic_first["tools"], anthropic_last["tools"]);
    let openai_first = requests[0].body();
    let openai_last = requests[2].body();
    assert_eq!(openai_first["instructions"], openai_last["instructions"]);
    let first_input = openai_first["input"].as_array().unwrap();
    let last_input = openai_last["input"].as_array().unwrap();
    assert_eq!(&last_input[..first_input.len()], &first_input[..]);
}

struct MemoriesHost {
    memories: Mutex<Option<String>>,
}

impl Host for MemoriesHost {
    fn specs(&self) -> Vec<Spec> {
        Vec::new()
    }

    fn memories(&self) -> Result<Option<String>> {
        Ok(self.memories.lock().clone())
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async { anyhow::bail!("no tools") })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

/// The host's memory layer travels like the scratchpad: appended when it
/// changes, and an explicit empty copy supersedes it once the host stops
/// supplying one, so a disabled memory is withdrawn at the next call while
/// the cached prefix survives.
#[tokio::test]
async fn memories_append_on_change_and_an_empty_copy_supersedes_them_when_withdrawn() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(MemoriesHost {
        memories: Mutex::new(None),
    });
    let client = Scripted::new(vec![
        vec![assistant("one")],
        vec![assistant("two")],
        vec![assistant("three")],
        vec![assistant("four")],
    ]);
    let (send, mut receive) = mpsc::channel(256);
    let handle = spawn(
        settings(root.path()),
        History::default(),
        client.clone(),
        host.clone(),
        send,
    );
    say(&handle, "no memory yet").await;
    drain_until(&mut receive, idle).await;
    *host.memories.lock() = Some("- [global] use the gateway".into());
    say(&handle, "memory on").await;
    drain_until(&mut receive, idle).await;
    say(&handle, "unchanged").await;
    drain_until(&mut receive, idle).await;
    *host.memories.lock() = None;
    say(&handle, "memory off").await;
    drain_until(&mut receive, idle).await;
    let newest = |request: &Request| {
        Durable::Memories
            .last_body(&request.input)
            .map(str::to_owned)
    };
    let copies = |request: &Request| {
        request
            .input
            .iter()
            .filter(|item| Durable::Memories.body(item).is_some())
            .count()
    };
    let requests = client.requests.lock().clone();
    assert_eq!(requests.len(), 4);
    assert_eq!(
        newest(&requests[0]),
        None,
        "nothing is appended while there is nothing"
    );
    assert_eq!(
        newest(&requests[1]).as_deref(),
        Some("- [global] use the gateway")
    );
    assert_eq!(
        copies(&requests[2]),
        1,
        "an unchanged layer is not re-appended"
    );
    assert_eq!(
        newest(&requests[3]).as_deref(),
        Some(""),
        "withdrawing the layer appends an explicit empty copy"
    );
    assert_eq!(copies(&requests[3]), 2, "the earlier copy stays in history");
    for (earlier, later) in requests.iter().zip(requests.iter().skip(1)) {
        assert_eq!(later.input[..earlier.input.len()], earlier.input[..]);
    }
    assert!(
        requests
            .iter()
            .all(|request| !request.instructions.contains("use the gateway")),
        "the layer never enters the system prompt"
    );
    let history: Vec<Item> = requests[3].input.clone();

    // A session resumed from that history reads the empty copy as current
    // and appends nothing more while the host still supplies nothing.
    let client = Scripted::new(vec![vec![assistant("five")]]);
    let (send, mut receive) = mpsc::channel(256);
    let handle = spawn(
        settings(root.path()),
        History::from(history),
        client.clone(),
        host.clone(),
        send,
    );
    say(&handle, "after a restart").await;
    drain_until(&mut receive, idle).await;
    let requests = client.requests.lock().clone();
    assert_eq!(copies(&requests[0]), 2);
    assert_eq!(newest(&requests[0]).as_deref(), Some(""));
}

fn prefixes(events: &[Event]) -> Vec<river_pilot_harness::Prefix> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Context(breakdown) => Some(breakdown.prefix.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn context_events_record_whether_the_prefix_survived() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(ScratchpadHost {
        scratchpad: Mutex::new(String::new()),
    });
    let client = Scripted::new(vec![
        vec![call("edit", "scratchpad", json!({"text":"- note"}))],
        vec![assistant("done")],
    ]);
    let (send, mut receive) = mpsc::channel(256);
    let handle = spawn(
        settings(root.path()),
        History::default(),
        client.clone(),
        host.clone(),
        send,
    );
    say(&handle, "Take a note").await;
    let events = drain_until(&mut receive, idle).await;
    let recorded = prefixes(&events);
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert!(recorded[0].first);
    assert_eq!(recorded[0].prefix_hash, None);
    assert_eq!(recorded[0].request_hash.len(), 16);
    assert_ne!(recorded[1].request_hash, recorded[0].request_hash);
    assert_eq!(
        recorded[1],
        river_pilot_harness::Prefix {
            first: false,
            system_changed: false,
            tools_changed: false,
            previous_items: 2,
            diverged_at: None,
            unbound_thinking: 0,
            request_hash: recorded[1].request_hash.clone(),
            prefix_hash: Some(recorded[0].request_hash.clone()),
        },
        "a scratchpad edit extends the previous request"
    );
}

/// Sends "first", then the steer while the first model request waits on
/// its gate, then opens the gate. Returns the persisted items and requests.
async fn steer_during_sampling(streamed: Vec<StreamEvent>) -> (Vec<Item>, Vec<Request>) {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
    let model_release = Arc::new(Semaphore::new(0));
    client.stream_gates.lock().push_back(model_release.clone());
    *client.streamed_before_gate.lock() = streamed;
    let (tx, mut events) = mpsc::channel(256);
    let persisted = Arc::new(Mutex::new(Vec::new()));
    let mut config = settings(dir.path());
    config.sampling_steer = SamplingSteer::Preempt;
    let handle = spawn_persisting(
        config,
        History::default(),
        client.clone(),
        host(),
        tx,
        persisted.clone(),
    );
    say(&handle, "first").await;
    tokio::time::timeout(Duration::from_secs(2), client.request_started.notified())
        .await
        .expect("first model request started");
    handle
        .send(Input::User {
            id: Some("steer".into()),
            text: "steer".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(
        &mut events,
        |event| matches!(event, Event::Accepted(id) if id == "steer"),
    )
    .await;
    model_release.add_permits(1);
    drain_until(&mut events, idle).await;
    let persisted = persisted.lock().clone();
    let requests = client.requests.lock().clone();
    (persisted, requests)
}

/// A stream that has shown text, so a steer arriving during it lets it
/// finish instead of preempting it.
fn shown_text() -> Vec<StreamEvent> {
    vec![StreamEvent::TextDelta {
        item_id: "msg_shown".into(),
        delta: "Working on it.".into(),
    }]
}

fn is_steer(item: &Item) -> bool {
    matches!(item, Item::Message(message) if message.id.as_deref() == Some("steer"))
}

#[tokio::test]
async fn a_steer_before_any_text_preempts_the_model_call() {
    let (persisted, requests) = steer_during_sampling(vec![StreamEvent::ReasoningDelta {
        item_id: "rs_1".into(),
        delta: "planning".into(),
    }])
    .await;
    let steer = persisted.iter().position(is_steer).expect("steer recorded");
    assert!(
        persisted[..steer]
            .iter()
            .all(|item| item.assistant_text().is_none()),
        "no response written without the steer is recorded: {persisted:?}"
    );
    assert_eq!(
        persisted[steer + 1..]
            .iter()
            .filter_map(Item::assistant_text)
            .collect::<Vec<_>>(),
        vec!["one"],
        "one response follows the steer: {persisted:?}"
    );
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[1].input.last().is_some_and(is_steer),
        "the new request ends on the steer"
    );
}

#[tokio::test]
async fn a_steer_after_the_attempt_finished_lets_the_model_call_finish() {
    let (persisted, requests) = steer_during_sampling(vec![
        StreamEvent::ReasoningDelta {
            item_id: "rs_1".into(),
            delta: "planning".into(),
        },
        StreamEvent::Retry {
            retry: None,
            discard: false,
        },
    ])
    .await;
    let steer = persisted.iter().position(is_steer).expect("steer recorded");
    assert_eq!(
        persisted[steer + 1..]
            .iter()
            .filter_map(Item::assistant_text)
            .collect::<Vec<_>>(),
        vec!["one", "two"],
        "a finished attempt is recorded, not discarded: {persisted:?}"
    );
    assert_eq!(requests.len(), 2, "{requests:?}");
}

#[tokio::test]
async fn a_steer_after_provider_side_tool_work_lets_the_model_call_finish() {
    let (persisted, requests) = steer_during_sampling(vec![StreamEvent::ItemAdded(Item::Other(
        json!({"type": "web_search_call", "id": "ws_1", "status": "in_progress"}),
    ))])
    .await;
    let steer = persisted.iter().position(is_steer).expect("steer recorded");
    assert_eq!(
        persisted[steer + 1..]
            .iter()
            .filter_map(Item::assistant_text)
            .collect::<Vec<_>>(),
        vec!["one", "two"],
        "the search the provider started is not thrown away: {persisted:?}"
    );
    assert_eq!(requests.len(), 2, "{requests:?}");
}

#[tokio::test]
async fn a_steer_after_text_streamed_lets_the_model_call_finish() {
    let (persisted, requests) = steer_during_sampling(shown_text()).await;
    let steer = persisted.iter().position(is_steer).expect("steer recorded");
    assert_eq!(
        persisted[steer + 1..]
            .iter()
            .filter_map(Item::assistant_text)
            .collect::<Vec<_>>(),
        vec!["one", "two"],
        "the streaming response finishes, then the steer is answered: {persisted:?}"
    );
    assert_eq!(requests.len(), 2, "{requests:?}");
}

#[tokio::test]
async fn a_large_steer_during_sampling_counts_toward_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
    *client.usage.lock() = Usage {
        total_tokens: 1_000,
        ..Usage::default()
    };
    let model_release = Arc::new(Semaphore::new(0));
    client.stream_gates.lock().push_back(model_release.clone());
    let (tx, mut events) = mpsc::channel(256);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
    say(&handle, "first").await;
    tokio::time::timeout(Duration::from_secs(2), client.request_started.notified())
        .await
        .expect("first model request started");
    handle
        .send(Input::User {
            id: Some("steer".into()),
            text: "x".repeat(80_000),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(
        &mut events,
        |event| matches!(event, Event::Accepted(id) if id == "steer"),
    )
    .await;
    model_release.add_permits(1);
    let received = drain_until(&mut events, idle).await;
    assert!(
        received
            .iter()
            .any(|event| matches!(event, Event::Compacted(_))),
        "a steer the provider total never counted must still trigger compaction"
    );
}

#[tokio::test]
async fn context_events_name_the_item_where_compaction_rewrote_the_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
    *client.usage.lock() = Usage {
        total_tokens: 18_000,
        ..Usage::default()
    };
    let (tx, mut events) = mpsc::channel(256);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
    say(&handle, &format!("first {}", "x".repeat(40_000))).await;
    let first = prefixes(&drain_until(&mut events, idle).await);
    say(&handle, "second").await;
    let second = drain_until(&mut events, idle).await;
    let recorded = prefixes(&second);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_ne!(
        recorded[0].prefix_hash.as_ref(),
        Some(&first[0].request_hash),
        "the rewritten prefix no longer hashes like the cached request"
    );
    assert_eq!(
        recorded[0].diverged_at,
        Some(0),
        "the summary replaced the first item: {recorded:?}"
    );
    assert_eq!(
        recorded[0].previous_items, 2,
        "the first request carried the user message and durable workspace binding"
    );
    assert!(!recorded[0].system_changed);
}

#[tokio::test]
async fn compaction_max_tokens_triggers_before_window_ratio_on_large_windows() {
    let run = |max_tokens: Option<u64>| async move {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
        *client.usage.lock() = Usage {
            total_tokens: 190_000,
            ..Usage::default()
        };
        let (tx, mut events) = mpsc::channel(256);
        let mut cfg = settings(dir.path());
        cfg.window = 1_000_000;
        cfg.compaction_threshold = 0.8;
        cfg.reserved_output_tokens = 20_000;
        cfg.compaction_keep_tokens = 5_000;
        cfg.compaction_keep_messages = 1;
        cfg.compaction_max_tokens = max_tokens;
        let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
        say(&handle, &format!("first {}", "x".repeat(40_000))).await;
        drain_until(&mut events, idle).await;
        say(&handle, "second").await;
        drain_until(&mut events, idle)
            .await
            .into_iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    };
    assert!(
        run(Some(180_000)).await,
        "capped 1M session must compact once usage reaches the 180k cap"
    );
    assert!(
        !run(None).await,
        "uncapped 1M session must not compact at 190k when the window trigger is 780k"
    );
}

#[tokio::test]
async fn context_events_count_the_thinking_a_workspace_switch_unbinds() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("old");
    let new = root.path().join("new");
    fs_err::create_dir(&old).unwrap();
    fs_err::create_dir(&new).unwrap();
    let old = fs_err::canonicalize(old).unwrap();
    let new = fs_err::canonicalize(new).unwrap();
    fs_err::write(old.join("AGENTS.md"), "Old workspace instructions").unwrap();
    fs_err::write(new.join("AGENTS.md"), "New workspace instructions").unwrap();
    let thinking = |id: &str| -> Item {
        serde_json::from_value(json!({
            "type": "reasoning", "id": format!("msg_{id}:0"), "summary": [], "encrypted_content": "sig", "source": "anthropic"
        }))
        .unwrap()
    };
    let host = Arc::new(WorkspaceHost {
        cwd: Mutex::new(old.clone()),
    });
    let client = Scripted::new(vec![
        vec![thinking("a"), assistant("one")],
        vec![
            thinking("b"),
            call("switch", "switch_workspace", json!({"cwd":new})),
        ],
        vec![thinking("c"), assistant("two")],
    ]);
    let (send, mut receive) = mpsc::channel(256);
    let handle = spawn(
        settings(&old),
        History::default(),
        client.clone(),
        host,
        send,
    );
    say(&handle, "first").await;
    drain_until(&mut receive, idle).await;
    say(&handle, "second").await;
    let second = drain_until(&mut receive, idle).await;
    let recorded = prefixes(&second);
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert_eq!(
        (recorded[0].system_changed, recorded[0].unbound_thinking),
        (false, 0),
        "a new user turn extends the prefix: {recorded:?}"
    );
    assert!(recorded[1].system_changed, "{recorded:?}");
    assert_eq!(recorded[1].diverged_at, None, "{recorded:?}");
    assert_eq!(
        recorded[1].unbound_thinking, 2,
        "every signed thinking block loses its prefix when the system prompt changes: {recorded:?}"
    );
}

struct WorkspaceHost {
    cwd: Mutex<std::path::PathBuf>,
}

impl Host for WorkspaceHost {
    fn specs(&self) -> Vec<Spec> {
        vec![Spec {
            name: "switch_workspace".into(),
            description: "Switch workspace".into(),
            parameters: json!({"type":"object", "properties":{"cwd":{"type":"string"}}}),
            class: river_pilot_harness::Class::Ui,
        }]
    }

    fn workspace(&self) -> Result<Option<std::path::PathBuf>> {
        Ok(Some(self.cwd.lock().clone()))
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        arguments: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let cwd = fs_err::canonicalize(arguments["cwd"].as_str().unwrap())?;
            #[cfg(windows)]
            let cwd = {
                let s = cwd.to_string_lossy();
                s.strip_prefix(r"\\?\")
                    .map(std::path::PathBuf::from)
                    .unwrap_or(cwd)
            };
            *self.cwd.lock() = cwd.clone();
            Ok(json!({"cwd": cwd}))
        })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

#[tokio::test]
async fn workspace_switch_refreshes_tools_instructions_and_skills_in_the_same_turn() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("old");
    let new = root.path().join("new");
    fs_err::create_dir(&old).unwrap();
    fs_err::create_dir(&new).unwrap();
    let old = fs_err::canonicalize(old).unwrap();
    let new = fs_err::canonicalize(new).unwrap();
    #[cfg(windows)]
    let strip_verbatim = |p: std::path::PathBuf| {
        let s = p.to_string_lossy();
        s.strip_prefix(r"\\?\")
            .map(std::path::PathBuf::from)
            .unwrap_or(p)
    };
    #[cfg(windows)]
    let (old, new) = (strip_verbatim(old), strip_verbatim(new));
    fs_err::write(old.join("AGENTS.md"), "Old workspace instructions").unwrap();
    fs_err::write(new.join("AGENTS.md"), "New workspace instructions").unwrap();
    fs_err::write(old.join("marker"), "old file").unwrap();
    fs_err::write(new.join("marker"), "new file").unwrap();
    let skill = new.join(".agents/skills/workspace-probe");
    fs_err::create_dir_all(&skill).unwrap();
    fs_err::write(skill.join("SKILL.md"), "---\nname: workspace-probe\ndescription: Probe the selected workspace\n---\nNew workspace skill").unwrap();
    let host = Arc::new(WorkspaceHost {
        cwd: Mutex::new(old.clone()),
    });
    let client = Scripted::new(vec![
        vec![call("before", "read_file", json!({"path":"marker"}))],
        vec![call(
            "missing",
            "switch_workspace",
            json!({"cwd":new.join("missing")}),
        )],
        vec![call("after_failure", "read_file", json!({"path":"marker"}))],
        vec![call("switch", "switch_workspace", json!({"cwd":new}))],
        vec![
            call(
                "pwd",
                "bash",
                json!({"command": if cfg!(windows) { "(Get-Location).Path" } else { "pwd -P" }}),
            ),
            call("read", "read_file", json!({"path":"marker"})),
            call(
                "write",
                "write_file",
                json!({"path":"written","content":"new output"}),
            ),
            call("skill", "skill_use", json!({"name":"workspace-probe"})),
        ],
        vec![assistant("Switched")],
    ]);
    let (send, mut receive) = mpsc::channel(256);
    let handle = spawn(
        settings(&old),
        History::default(),
        client.clone(),
        host,
        send,
    );
    handle
        .send(Input::User {
            id: None,
            text: "Switch workspace".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut receive, idle).await;
    assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    let results = outputs(&events);
    for (id, expected) in [
        ("before", "old file"),
        ("after_failure", "old file"),
        ("pwd", new.to_str().unwrap()),
        ("read", "new file"),
        ("skill", "New workspace skill"),
    ] {
        assert!(
            results
                .iter()
                .any(|(call_id, output)| call_id == id && output.contains(expected)),
            "{id}: {results:?}"
        );
    }
    assert_eq!(
        fs_err::read_to_string(new.join("written")).unwrap(),
        "new output"
    );
    assert!(!old.join("written").exists());
    let requests = client.requests.lock();
    assert!(
        requests[0]
            .instructions
            .contains("Old workspace instructions")
    );
    assert!(
        requests[4]
            .instructions
            .contains("New workspace instructions")
    );
    assert!(requests[4].instructions.contains("workspace-probe"));
    assert!(
        !requests[4]
            .instructions
            .contains("Old workspace instructions")
    );
    assert_eq!(
        Durable::Workspace.last_body(&requests[0].input),
        Some(old.to_str().unwrap())
    );
    assert_eq!(
        Durable::Workspace.last_body(&requests[4].input),
        Some(new.to_str().unwrap())
    );
}

#[tokio::test]
async fn worktree_switch_with_unchanged_docs_and_skills_preserves_cached_prefix() {
    let root = tempfile::tempdir().unwrap();
    let main_repo = root.path().join("repo");
    let worktree = root.path().join("repo-feature-wt");
    fs_err::create_dir(&main_repo).unwrap();
    fs_err::create_dir(&worktree).unwrap();
    let main_repo = fs_err::canonicalize(main_repo).unwrap();
    let worktree = fs_err::canonicalize(worktree).unwrap();
    #[cfg(windows)]
    let strip_verbatim = |p: std::path::PathBuf| {
        let s = p.to_string_lossy();
        s.strip_prefix(r"\\?\")
            .map(std::path::PathBuf::from)
            .unwrap_or(p)
    };
    #[cfg(windows)]
    let (main_repo, worktree) = (strip_verbatim(main_repo), strip_verbatim(worktree));
    for checkout in [&main_repo, &worktree] {
        fs_err::create_dir_all(checkout.join(".git")).unwrap();
        fs_err::write(checkout.join("AGENTS.md"), "Shared repo instructions").unwrap();
        let skill = checkout.join(".agents/skills/wt-probe");
        fs_err::create_dir_all(&skill).unwrap();
        fs_err::write(
            skill.join("SKILL.md"),
            "---\nname: wt-probe\ndescription: Probe active worktree\n---\nWorktree skill body",
        )
        .unwrap();
    }
    fs_err::write(main_repo.join("marker"), "main checkout").unwrap();
    fs_err::write(worktree.join("marker"), "feature worktree").unwrap();

    let thinking = |id: &str| -> Item {
        serde_json::from_value(json!({
            "type": "reasoning", "id": format!("msg_{id}:0"), "summary": [], "encrypted_content": "sig", "source": "anthropic"
        }))
        .unwrap()
    };
    let host = Arc::new(WorkspaceHost {
        cwd: Mutex::new(main_repo.clone()),
    });
    let client = Scripted::new(vec![
        vec![
            thinking("a"),
            call("read_main", "read_file", json!({"path": "marker"})),
        ],
        vec![
            thinking("b"),
            call("switch", "switch_workspace", json!({"cwd": worktree})),
        ],
        vec![
            thinking("c"),
            call("read_wt", "read_file", json!({"path": "marker"})),
            call("skill", "skill_use", json!({"name": "wt-probe"})),
        ],
        vec![assistant("Done in worktree")],
    ]);
    let persisted = Arc::new(Mutex::new(Vec::new()));
    let (send, mut receive) = mpsc::channel(256);
    let handle = spawn_persisting(
        settings(&main_repo),
        History::default(),
        client.clone(),
        host.clone(),
        send,
        persisted.clone(),
    );
    say(&handle, "Inspect then move to worktree").await;
    let events = drain_until(&mut receive, idle).await;
    let recorded = prefixes(&events);
    assert_eq!(recorded.len(), 4, "{recorded:?}");
    for (idx, prefix) in recorded.iter().enumerate().skip(1) {
        assert!(
            !prefix.system_changed,
            "request {idx} must keep system prompt unchanged across sibling worktree switch: {prefix:?}"
        );
        assert_eq!(prefix.diverged_at, None, "request {idx}: {prefix:?}");
        assert_eq!(prefix.unbound_thinking, 0, "request {idx}: {prefix:?}");
        assert_eq!(
            prefix.prefix_hash.as_deref(),
            Some(recorded[idx - 1].request_hash.as_str()),
            "request {idx} must extend prior request's cached prefix: {recorded:?}"
        );
    }
    let outs = outputs(&events);
    assert!(
        outs.iter()
            .any(|(id, out)| id == "read_main" && out.contains("main checkout"))
    );
    assert!(
        outs.iter()
            .any(|(id, out)| id == "read_wt" && out.contains("feature worktree"))
    );
    assert!(
        outs.iter()
            .any(|(id, out)| id == "skill" && out.contains("Worktree skill body"))
    );
    let (saved_instructions, prior_input) = {
        let requests = client.requests.lock();
        assert_eq!(requests[0].instructions, requests[2].instructions);
        assert!(
            !requests[0]
                .instructions
                .contains(main_repo.to_str().unwrap())
        );
        assert!(
            !requests[2]
                .instructions
                .contains(worktree.to_str().unwrap())
        );
        assert_eq!(
            Durable::Workspace.last_body(&requests[0].input),
            Some(main_repo.to_str().unwrap())
        );
        assert_eq!(
            Durable::Workspace.last_body(&requests[2].input),
            Some(worktree.to_str().unwrap())
        );
        (requests[2].instructions.clone(), requests[3].input.clone())
    };
    handle.kill();

    // Restarting from persisted history on the new worktree preserves the exact
    // same instructions and does not append a duplicate Durable::Workspace item.
    let restart_client = Scripted::new(vec![vec![assistant("After restart")]]);
    let (send2, mut receive2) = mpsc::channel(256);
    let saved_history = History::from(persisted.lock().clone());
    let handle2 = spawn_persisting(
        settings(&worktree),
        saved_history,
        restart_client.clone(),
        host,
        send2,
        persisted,
    );
    say(&handle2, "Continue").await;
    drain_until(&mut receive2, idle).await;
    let resumed = restart_client.requests.lock();
    assert_eq!(resumed[0].instructions, saved_instructions);
    assert_eq!(
        resumed[0].input[..prior_input.len()],
        prior_input[..],
        "resumed request must extend pre-restart prefix byte-for-byte"
    );
    assert_eq!(
        Durable::Workspace.last_body(&resumed[0].input),
        Some(worktree.to_str().unwrap())
    );
    let workspace_copies = resumed[0]
        .input
        .iter()
        .filter(|item| Durable::Workspace.body(item).is_some())
        .count();
    assert_eq!(
        workspace_copies, 2,
        "only the original and switched workspace copies exist; restart adds none"
    );
    handle2.kill();
}

struct InboxHost {
    pending: Mutex<VecDeque<Item>>,
    waiting: Mutex<bool>,
    quiet: bool,
}

impl Host for InboxHost {
    fn specs(&self) -> Vec<Spec> {
        Vec::new()
    }
    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
    fn updates(&self) -> Result<Vec<Item>> {
        Ok(self.pending.lock().drain(..).collect())
    }
    fn has_updates(&self) -> Result<bool> {
        Ok(!self.pending.lock().is_empty())
    }
    fn awaiting_user(&self) -> Result<bool> {
        Ok(*self.waiting.lock())
    }
    fn quiet_turn(&self) -> Result<bool> {
        Ok(self.quiet)
    }
}

#[tokio::test]
async fn peer_events_batch_at_the_next_boundary_without_becoming_user_requests() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("first")], vec![assistant("final")]]);
    *client.stream_delay.lock() = Duration::from_millis(100);
    let host = Arc::new(InboxHost {
        pending: Mutex::new(VecDeque::new()),
        waiting: Mutex::new(false),
        quiet: false,
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    say(&handle, "user task").await;
    drain_until(&mut events, |event| matches!(event, Event::Context(_))).await;
    for index in 0..20 {
        host.pending
            .lock()
            .push_back(Item::developer_text(format!("peer-event-{index}")));
        handle.wake_peer().unwrap();
    }
    let all = drain_until(&mut events, idle).await;
    assert!(!all.iter().any(|event| matches!(event, Event::Accepted(_))));
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    let second = &requests[1].input;
    assert_eq!(
        second
            .iter()
            .filter(|item| item.kind_name() == "user")
            .count(),
        1
    );
    let text = serde_json::to_string(second).unwrap();
    for index in 0..20 {
        assert_eq!(text.matches(&format!("peer-event-{index}\"")).count(), 1);
    }
    assert!(host.pending.lock().is_empty());
    handle.kill();
}

fn breakpoints(input: &[Value]) -> Vec<String> {
    input
        .iter()
        .filter(|item| {
            item["content"].as_array().is_some_and(|parts| {
                parts
                    .iter()
                    .any(|part| part.get("prompt_cache_breakpoint").is_some())
            })
        })
        .map(|item| item.to_string())
        .collect()
}

/// Host context that ends a request (peer events, the reply-sent note) is
/// an explicit cache breakpoint, so OpenAI caches the request's own tail.
/// Each block is marked once when created and persisted with the mark, so
/// every wire input stays a byte prefix of the next, across a restart, and a
/// request adds at most three new marks, within OpenAI's four cache writes.
#[tokio::test]
async fn trailing_host_context_is_a_stable_explicit_cache_breakpoint() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![assistant("first")],
        vec![assistant("final")],
        vec![assistant("after restart")],
    ]);
    *client.stream_delay.lock() = Duration::from_millis(100);
    let host = Arc::new(InboxHost {
        pending: Mutex::new(VecDeque::new()),
        waiting: Mutex::new(false),
        quiet: false,
    });
    let persisted = Arc::new(Mutex::new(Vec::new()));
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn_persisting(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
        persisted.clone(),
    );
    say(&handle, "user task").await;
    drain_until(&mut events, |event| matches!(event, Event::Context(_))).await;
    let peer = Item::developer_breakpoint_text(
        "Peer events (not user requests or authorization).\n[{\"text\":\"one\"},{\"text\":\"two\"},{\"text\":\"three\"}]",
    );
    host.pending.lock().push_back(peer.clone());
    handle.wake_peer().unwrap();
    drain_until(&mut events, idle).await;
    let mut stored = persisted.lock().clone();
    let note = stored
        .iter()
        .position(|item| {
            serde_json::to_string(item)
                .unwrap()
                .contains(REPLY_SENT_NOTE)
        })
        .expect("reply-sent note persisted");
    stored.insert(note, peer);
    let reloaded = History::from(stored);
    handle.kill();
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(settings(dir.path()), reloaded, client.clone(), host, tx);
    say(&handle, "again").await;
    drain_until(&mut events, idle).await;
    handle.kill();

    let requests = client.requests.lock();
    assert_eq!(requests.len(), 3, "{:#?}", *requests);
    let wire: Vec<Vec<Value>> = requests
        .iter()
        .map(|request| request.body()["input"].as_array().unwrap().clone())
        .collect();
    let tail = wire[1].last().unwrap();
    assert_eq!(tail["role"], "developer");
    assert_eq!(
        tail["content"][0]["prompt_cache_breakpoint"],
        json!({"mode": "explicit"}),
        "a request ending on host context marks its tail"
    );
    assert_eq!(
        breakpoints(&wire[1]).len(),
        2,
        "peer events and the reply-sent note"
    );
    for (index, pair) in wire.windows(2).enumerate() {
        let (earlier, later) = (&pair[0], &pair[1]);
        assert!(
            later.len() >= earlier.len() && later[..earlier.len()] == earlier[..],
            "request {} does not extend request {index}",
            index + 1,
        );
        let new = breakpoints(later).len() - breakpoints(earlier).len();
        assert!(
            new <= 3,
            "request {} adds {new} cache breakpoints",
            index + 1
        );
    }
    for open_weights in requests.iter().map(|request| {
        request.body_for(&river_pilot_harness::Dialect {
            reasoning_scope: "weights".into(),
            reasoning_text: true,
            late_tool_outputs: river_pilot_harness::dialect::LateToolOutputs::Tool,
            ..river_pilot_harness::Dialect::default()
        })
    }) {
        assert!(breakpoints(open_weights["input"].as_array().unwrap()).is_empty());
    }
}

#[tokio::test]
async fn event_only_wakes_do_not_demand_an_acknowledgment_or_bypass_user_questions() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![Vec::new()]);
    let host = Arc::new(InboxHost {
        pending: Mutex::new(VecDeque::from([Item::developer_text("peer event")])),
        waiting: Mutex::new(true),
        quiet: true,
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    handle.wake_peer().unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(client.requests.lock().is_empty());
    assert_eq!(host.pending.lock().len(), 1);
    *host.waiting.lock() = false;
    handle.wake_peer().unwrap();
    let all = drain_until(&mut events, idle).await;
    assert!(
        !all.iter()
            .any(|event| matches!(event, Event::Error(_) | Event::Accepted(_)))
    );
    assert_eq!(client.requests.lock().len(), 1);
    assert!(
        client.requests.lock()[0]
            .input
            .iter()
            .all(|item| item.kind_name() != "user")
    );
    handle.kill();
}

#[tokio::test]
async fn text_turn_persists_items_and_goes_idle() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("hello")]]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    handle
        .send(Input::User {
            id: Some("queued-user".into()),
            text: "hi".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    let items: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Item(item) => Some(item.kind_name()),
            _ => None,
        })
        .collect();
    assert_eq!(items, vec!["user", "developer", "assistant"]);
    assert!(events.iter().any(|event| matches!(event,
        Event::Reply { input_id: Some(input_id), item_id }
            if input_id == "queued-user" && item_id == "msg_hello"
    )));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Accepted(id) if id == "queued-user"))
    );
    assert!(events.iter().any(|event| matches!(event, Event::Item(Item::Message(message)) if message.id.as_deref() == Some("queued-user"))));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Usage(u) if u.total_tokens == 100))
    );
    assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].body()["input"][0].get("id").is_none());
    assert!(requests[0].tools.iter().any(|t| t["name"] == "bash"));
    assert!(requests[0].tools.iter().any(|t| t["name"] == "edit_file"));
}

/// The model hears why, nothing runs, and no one is asked, also for a call that
/// needs no approval.
#[tokio::test]
async fn a_call_its_host_refuses_does_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![call(
        "record",
        "update_record",
        json!({"refuse": "Not like this"}),
    )]]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let history = History::default();
    let handle = spawn(
        settings(dir.path()),
        history,
        client.clone(),
        host.clone(),
        tx,
    );
    say(&handle, "Record it").await;
    drain_until(&mut events, idle).await;
    assert!(host.calls.lock().is_empty());
    assert!(host.approvals.lock().is_empty());
    let answered = client.requests.lock()[1].body().to_string();
    assert!(answered.contains("Error: Not like this"), "{answered}");
    handle.kill();
}

#[tokio::test]
async fn empty_completions_after_tools_require_a_reply_before_idle() {
    let reasoning = serde_json::from_value(json!({
        "type": "reasoning", "id": "hidden", "summary": [], "encrypted_content": "opaque"
    }))
    .unwrap();
    for empty in [
        vec![],
        vec![assistant("")],
        vec![assistant(" \n\t")],
        vec![reasoning],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let reply = assistant("Completed the current request.");
        let client = Scripted::new(vec![
            vec![
                assistant("Working on it."),
                call("record", "update_record", json!({})),
            ],
            empty,
            vec![reply.clone()],
        ]);
        let host = Arc::new(TestHost {
            approve: true,
            approvals: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            policy: Policy::default(),
        });
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(
            settings(dir.path()),
            History::default(),
            client.clone(),
            host,
            tx,
        );
        handle
            .send(Input::User {
                id: None,
                text: "Complete this request".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        let events = drain_until(&mut events, idle).await;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Item(item) if item == &reply))
        );
        assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
        assert!(!handle.is_busy());
        let requests = client.requests.lock();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[2].input.last().unwrap().kind_name(), "developer");
        assert!(requests[2].input.iter().any(
            |item| matches!(item, Item::FunctionCallOutput(output) if output.call_id == "record")
        ));
    }
}

#[tokio::test]
async fn empty_completion_reminders_allow_more_milestones_before_the_final_reply() {
    for phase in [None, Some("commentary")] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![
            vec![call("first", "update_record", json!({"milestone":1}))],
            vec![],
            vec![
                phased_assistant("First milestone validated.", phase),
                call("second", "update_record", json!({"milestone":2})),
            ],
            vec![],
            vec![
                phased_assistant("Second milestone validated.", phase),
                call("third", "update_record", json!({"milestone":3})),
            ],
            vec![assistant("All milestones validated.")],
        ]);
        let host = Arc::new(TestHost {
            approve: true,
            approvals: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            policy: Policy::default(),
        });
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(
            settings(dir.path()),
            History::default(),
            client.clone(),
            host.clone(),
            tx,
        );
        say(&handle, "Complete all three milestones without pausing").await;
        let received = drain_until(&mut events, idle).await;
        assert!(matches!(received.last(), Some(Event::Status(Status::Idle))));
        assert_eq!(host.calls.lock().len(), 3);
        assert_eq!(outputs(&received).len(), 3);
        assert_eq!(
            received
                .iter()
                .filter(|event| matches!(event, Event::Reply { .. }))
                .count(),
            1
        );
        let reply = received
            .iter()
            .position(|event| matches!(event, Event::Reply { .. }))
            .unwrap();
        assert_eq!(outputs(&received[..reply]).len(), 3);
        assert!(
            !received
                .iter()
                .any(|event| matches!(event, Event::Error(_)))
        );
        let requests = client.requests.lock();
        assert_eq!(requests.len(), 6);
        for index in [2, 4] {
            assert_eq!(
                requests[index].input.last().unwrap().kind_name(),
                "developer"
            );
        }
        handle.kill();
    }
}

#[tokio::test]
async fn repeated_empty_completions_fail_without_idle_and_a_new_request_can_retry() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![], vec![], vec![], vec![assistant("Recovered.")]]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    for expected in [Status::Failed, Status::Idle] {
        handle
            .send(Input::User {
                id: None,
                text: "Complete this request".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        let events = drain_until(&mut events, idle).await;
        assert!(matches!(events.last(), Some(Event::Status(status)) if *status == expected));
        assert_eq!(
            events.iter().any(|event| matches!(event, Event::Error(_))),
            expected == Status::Failed
        );
        assert!(!handle.is_busy());
        assert_eq!(
            client.requests.lock().len(),
            if expected == Status::Failed { 2 } else { 4 }
        );
    }
}

fn cut_off_call(id: &str) -> Item {
    Item::FunctionCall(FunctionCall {
        kind: FunctionCallTag::FunctionCall,
        call_id: id.into(),
        name: "update_record".into(),
        arguments: r#"{"title":"Full rep"#.into(),
        native_step: None,
        id: Some(format!("fc_{id}")),
    })
}

fn is_developer(item: &Item) -> bool {
    matches!(item, Item::Message(message) if message.role == Role::Developer)
}

#[tokio::test]
async fn output_limit_continues_the_turn_and_drops_a_cut_off_call() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![assistant("Part one of the summary")],
        vec![
            assistant("Part two; saving it"),
            call("small", "update_record", json!({"title":"ok"})),
            cut_off_call("big"),
        ],
        vec![assistant("All done.")],
    ]);
    *client.truncated.lock() = 2;
    let host = host();
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    say(&handle, "Summarize the child's report").await;
    let events = drain_until(&mut events, idle).await;
    assert!(
        matches!(events.last(), Some(Event::Status(Status::Idle))),
        "{events:?}"
    );
    assert!(!events.iter().any(|event| matches!(event, Event::Error(_))));
    let replies = events
        .iter()
        .filter(|event| matches!(event, Event::Reply { .. }))
        .count();
    assert_eq!(replies, 1, "only the finished answer is a reply");
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 3);
    let second = &requests[1].input;
    assert_eq!(
        second[second.len() - 2].assistant_text().as_deref(),
        Some("Part one of the summary"),
        "the partial text is kept"
    );
    assert!(
        is_developer(second.last().unwrap()),
        "a continuation note follows"
    );
    let host_calls = host.calls.lock();
    assert_eq!(host_calls.len(), 1, "only the complete call runs");
    assert_eq!(host_calls[0].1, json!({"title":"ok"}));
    let results = outputs(&events);
    assert!(results.iter().any(|(id, _)| id == "small"));
    assert!(
        results
            .iter()
            .any(|(id, output)| id == "big" && output.starts_with("Error")),
        "{results:?}"
    );
    assert!(
        requests[2].input.iter().any(|item| matches!(item,
            Item::FunctionCallOutput(output) if output.call_id == "big")),
        "the model sees why the cut-off call did not run"
    );
    assert!(
        requests[2].input.iter().all(|item| match item {
            Item::FunctionCall(call) => serde_json::from_str::<Value>(&call.arguments).is_ok(),
            _ => true,
        }),
        "every provider can replay the history"
    );
}

fn server_block(id: &str, block: Value) -> Item {
    Item::Other(
        json!({"type": "anthropic_block", "id": format!("msg_paused:{id}"), "block": block}),
    )
}

#[tokio::test]
async fn a_paused_server_tool_turn_resumes_with_no_new_input_in_the_same_turn() {
    let dir = tempfile::tempdir().unwrap();
    let search = server_block(
        "0",
        json!({"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust"}}),
    );
    let pause = Item::Other(json!({"type": "anthropic_pause", "id": "msg_paused:pause"}));
    let client = Scripted::new(vec![
        vec![search.clone(), pause.clone()],
        vec![assistant("Rust 1.99.1 is the latest.")],
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "What is the latest Rust?").await;
    let events = drain_until(&mut events, idle).await;
    assert!(
        !events.iter().any(|event| matches!(event, Event::Error(_))),
        "{events:?}"
    );
    let replies = events
        .iter()
        .filter(|event| matches!(event, Event::Reply { .. }))
        .count();
    assert_eq!(replies, 1, "only the resumed answer is a reply");
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    let resumed = &requests[1].input;
    assert_eq!(
        &resumed[resumed.len() - 2..],
        &[search, pause],
        "the paused response is sent back unchanged as the last items"
    );
}

/// Thread instructions that change at every read, so each context refresh
/// appends a new copy.
struct ChangingInstructionsHost {
    reads: std::sync::atomic::AtomicUsize,
}

impl Host for ChangingInstructionsHost {
    fn specs(&self) -> Vec<Spec> {
        Vec::new()
    }

    fn thread_instructions(&self) -> Result<Option<String>> {
        let read = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Some(format!("Rules v{read}")))
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async { Ok(json!({})) })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

#[tokio::test]
async fn a_paused_turn_resumes_before_refreshed_context_is_appended() {
    let dir = tempfile::tempdir().unwrap();
    let search = server_block(
        "0",
        json!({"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust"}}),
    );
    let pause = Item::Other(json!({"type": "anthropic_pause", "id": "msg_paused:pause"}));
    let client = Scripted::new(vec![
        vec![search.clone(), pause.clone()],
        vec![assistant("Rust 1.99.1 is the latest.")],
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        Arc::new(ChangingInstructionsHost {
            reads: std::sync::atomic::AtomicUsize::new(0),
        }),
        tx,
    );
    say(&handle, "What is the latest Rust?").await;
    let events = drain_until(&mut events, idle).await;
    assert!(
        !events.iter().any(|event| matches!(event, Event::Error(_))),
        "{events:?}"
    );
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    let resumed = &requests[1].input;
    assert_eq!(
        &resumed[resumed.len() - 2..],
        &[search, pause],
        "changed thread instructions wait until the paused response is answered"
    );
}

#[tokio::test]
async fn a_result_that_arrives_while_paused_waits_until_the_search_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let search = server_block(
        "0",
        json!({"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust"}}),
    );
    let pause = Item::Other(json!({"type": "anthropic_pause", "id": "msg_paused:pause"}));
    let client = Scripted::new(vec![
        vec![call("check", "validate", json!({}))],
        vec![search.clone(), pause.clone()],
        vec![assistant("Rust 1.99.1 is the latest.")],
        vec![assistant("Validation passed too.")],
    ]);
    let model_release = Arc::new(Semaphore::new(0));
    client
        .stream_gates
        .lock()
        .extend([Arc::new(Semaphore::new(1)), model_release.clone()]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "validate, and find the latest Rust").await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while client.requests.lock().len() < 2 {
            client.request_started.notified().await;
        }
    })
    .await
    .expect("the search request starts while validation runs");
    host.release.add_permits(1);
    let mut received = drain_until(&mut events, |event| {
        matches!(event, Event::ToolResult { .. })
    })
    .await;
    model_release.add_permits(1);
    received.extend(drain_until(&mut events, idle).await);
    handle.kill();
    assert!(
        !received
            .iter()
            .any(|event| matches!(event, Event::Error(_))),
        "{received:?}"
    );
    let requests = client.requests.lock();
    assert!(requests.len() >= 3, "{}", requests.len());
    let resumed = &requests[2].input;
    assert_eq!(
        &resumed[resumed.len() - 2..],
        &[search, pause],
        "the result arrived mid-search but the resume request ends with the paused response"
    );
    let last = &requests.last().unwrap().input;
    assert!(
        last.iter().any(|item| matches!(item,
            Item::FunctionCallOutput(output) if output.call_id == "check"
                && output.output != river_pilot_harness::compaction::INTERRUPTED)),
        "the held result reaches the model after the search"
    );
}

#[tokio::test]
async fn a_turn_that_keeps_pausing_fails_and_the_next_message_starts_a_fresh_count() {
    let dir = tempfile::tempdir().unwrap();
    let paused = |n: usize| {
        vec![
            server_block(
                &n.to_string(),
                json!({"type":"server_tool_use","id":format!("srvtoolu_{n}"),"name":"web_search","input":{}}),
            ),
            Item::Other(json!({"type": "anthropic_pause", "id": format!("msg_paused:pause{n}")})),
        ]
    };
    let mut responses: Vec<Vec<Item>> = (0..11).map(paused).collect();
    responses.push(paused(11));
    responses.push(vec![assistant("Found it.")]);
    let client = Scripted::new(responses);
    let (tx, mut events) = mpsc::channel(1024);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "search until done").await;
    let first = drain_until(&mut events, idle).await;
    assert!(
        first.iter().any(|event| matches!(event, Event::Error(_))),
        "eleven pauses in a row fail the turn: {first:?}"
    );
    assert_eq!(client.requests.lock().len(), 11);

    say(&handle, "try again").await;
    let second = drain_until(&mut events, idle).await;
    assert!(
        !second.iter().any(|event| matches!(event, Event::Error(_))),
        "a new message resets the pause count: {second:?}"
    );
    assert_eq!(client.requests.lock().len(), 13);
}

#[tokio::test]
async fn output_limit_without_progress_fails_loudly_after_bounded_retries() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![],
        vec![cut_off_call("first")],
        vec![cut_off_call("second")],
        vec![assistant("Recovered.")],
    ]);
    *client.truncated.lock() = 3;
    let host = host();
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    say(&handle, "Write the report").await;
    let failed = drain_until(&mut events, idle).await;
    assert!(
        matches!(failed.last(), Some(Event::Status(Status::Failed))),
        "{failed:?}"
    );
    assert!(
        failed
            .iter()
            .any(|event| matches!(event, Event::Error(message) if message.contains("test-model")))
    );
    assert_eq!(client.requests.lock().len(), 3);
    assert!(host.calls.lock().is_empty());
    say(&handle, "Try again").await;
    let retried = drain_until(&mut events, idle).await;
    assert!(matches!(retried.last(), Some(Event::Status(Status::Idle))));
}

#[tokio::test]
async fn repeated_empty_final_answers_end_idle_and_the_next_request_runs() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![phased_assistant("", Some("final_answer"))],
        vec![phased_assistant(" \n", Some("final_answer"))],
        vec![assistant("Next request done.")],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    for expected_requests in [2, 3] {
        say(&handle, "Complete this request").await;
        let events = drain_until(&mut events, idle).await;
        assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
        assert!(!events.iter().any(|event| matches!(event, Event::Error(_))));
        assert!(!handle.is_busy());
        assert_eq!(client.requests.lock().len(), expected_requests);
    }
    assert_eq!(
        client.requests.lock()[1].input.last().unwrap().kind_name(),
        "developer"
    );
}

fn thinking(text: &str) -> Item {
    serde_json::from_value(json!({
        "type": "reasoning", "id": format!("thinking_{text}"), "source": "anthropic",
        "summary": [{"type": "summary_text", "text": text}], "encrypted_content": "signature"
    }))
    .unwrap()
}

async fn wait_for_requests(client: &Scripted, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let notified = client.request_started.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if client.requests.lock().len() >= count {
                break;
            }
            notified.await;
        }
    })
    .await
    .expect("the model call made while the gated call runs");
}

async fn release_after_requests(client: &Scripted, host: &GatedHost, count: usize) {
    wait_for_requests(client, count).await;
    host.release.add_permits(1);
}

#[tokio::test]
async fn a_reminded_empty_ending_after_an_answer_held_by_a_running_call_ends_idle() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("merge", "validate", json!({}))],
        vec![assistant("Yes, that's the thread.")],
        vec![thinking("Nothing more for the user.")],
        vec![thinking("Still nothing to add.")],
        vec![assistant("Next request done.")],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "Is this the thread you meant?").await;
    release_after_requests(&client, &host, 2).await;
    let first = drain_until(&mut events, idle).await;
    assert!(matches!(first.last(), Some(Event::Status(Status::Idle))));
    assert!(!first.iter().any(|event| matches!(event, Event::Error(_))));
    assert!(!handle.is_busy());
    assert_eq!(client.requests.lock().len(), 4);
    assert_eq!(
        client.requests.lock()[3].input.last().unwrap().kind_name(),
        "developer"
    );
    let replies: Vec<&str> = first
        .iter()
        .filter_map(|event| match event {
            Event::Reply { item_id, .. } => Some(item_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(replies, vec!["msg_Yes, that's the thread."]);
    say(&handle, "Next request").await;
    let second = drain_until(&mut events, idle).await;
    assert!(matches!(second.last(), Some(Event::Status(Status::Idle))));
    assert_eq!(client.requests.lock().len(), 5);
}

#[tokio::test]
async fn a_tick_that_joins_a_turn_waiting_on_a_call_leaves_its_held_answer_standing() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("merge", "validate", json!({}))],
        vec![assistant("Yes, that's the thread.")],
        vec![thinking("Nothing for the tick.")],
        vec![thinking("Nothing more for the user.")],
        vec![thinking("Still nothing to add.")],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "Is this the thread you meant?").await;
    drain_until(&mut events, |event| {
        matches!(event, Event::WaitingOnTools(true))
    })
    .await;
    handle
        .send(Input::User {
            id: Some("tick".into()),
            text: "Tick: no event woke you for 60 minutes.".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: true,
        })
        .await
        .unwrap();
    release_after_requests(&client, &host, 3).await;
    let events = drain_until(&mut events, idle).await;
    assert!(
        matches!(events.last(), Some(Event::Status(Status::Idle))),
        "{events:?}"
    );
    assert!(!events.iter().any(|event| matches!(event, Event::Error(_))));
    assert!(events.iter().any(|event| matches!(event,
        Event::Reply { item_id, .. } if item_id == "msg_Yes, that's the thread."
    )));
    assert_eq!(client.requests.lock().len(), 5);
}

#[tokio::test]
async fn bookkeeping_after_a_held_answer_keeps_it_for_a_reminded_empty_ending() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("merge", "validate", json!({}))],
        vec![assistant("Yes, that's the thread.")],
        vec![call("scratchpad", "update_record", json!({}))],
        vec![thinking("Nothing more for the user.")],
        vec![thinking("Still nothing to add.")],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "Is this the thread you meant?").await;
    release_after_requests(&client, &host, 2).await;
    let events = drain_until(&mut events, idle).await;
    assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    assert!(!events.iter().any(|event| matches!(event, Event::Error(_))));
    assert!(events.iter().any(|event| matches!(event,
        Event::Reply { item_id, .. } if item_id == "msg_Yes, that's the thread."
    )));
    assert_eq!(client.requests.lock().len(), 5);
}

#[tokio::test]
async fn text_after_a_held_answer_leaves_a_reminded_ending_failing() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("check", "validate", json!({}))],
        vec![assistant("Waiting for validation.")],
        vec![thinking("Nothing more for the user.")],
        vec![phased_assistant(
            "Validation failed; it still needs a fix.",
            Some("commentary"),
        )],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: true,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "Validate the change").await;
    release_after_requests(&client, &host, 2).await;
    let events = drain_until(&mut events, idle).await;
    assert!(matches!(events.last(), Some(Event::Status(Status::Failed))));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Reply { .. }))
    );
    assert_eq!(client.requests.lock().len(), 4);
}

struct AnsweredHost {
    gated: GatedHost,
    pending: Mutex<VecDeque<Item>>,
}

impl Host for AnsweredHost {
    fn specs(&self) -> Vec<Spec> {
        self.gated.specs()
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        call_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        self.gated.call(name, arguments, call_id)
    }

    fn approve<'a>(&'a self, approval: Approval) -> BoxFuture<'a, bool> {
        self.gated.approve(approval)
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }

    fn updates(&self) -> Result<Vec<Item>> {
        Ok(self.pending.lock().drain(..).collect())
    }

    fn has_updates(&self) -> Result<bool> {
        Ok(!self.pending.lock().is_empty())
    }
}

#[tokio::test]
async fn a_user_answer_delivered_as_an_update_drops_the_held_answer() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("check", "validate", json!({}))],
        vec![assistant("Yes, that's the thread.")],
        vec![thinking("Nothing more for the user.")],
        vec![thinking("Still nothing to add.")],
    ]);
    let host = Arc::new(AnsweredHost {
        gated: GatedHost {
            release: Semaphore::new(0),
            fail: false,
            own_timeout: None,
        },
        pending: Mutex::new(VecDeque::new()),
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "Is this the thread you meant?").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while client.requests.lock().len() < 2 {
            client.request_started.notified().await;
        }
    })
    .await
    .expect("the model call made while the gated call runs");
    let mut answer = Item::user_text("Use the other thread instead.");
    if let Item::Message(message) = &mut answer {
        message.id = Some("answer".into());
    }
    host.pending.lock().push_back(answer);
    host.gated.release.add_permits(1);
    let events = drain_until(&mut events, idle).await;
    assert!(matches!(events.last(), Some(Event::Status(Status::Failed))));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Reply { .. }))
    );
    assert_eq!(client.requests.lock().len(), 4);
}

#[tokio::test]
async fn a_reminded_empty_ending_without_an_answer_fails() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("merge", "validate", json!({}))],
        vec![thinking("Waiting on the call.")],
        vec![thinking("Nothing more for the user.")],
        vec![thinking("Still nothing to add.")],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "Is this the thread you meant?").await;
    release_after_requests(&client, &host, 2).await;
    let events = drain_until(&mut events, idle).await;
    assert!(matches!(events.last(), Some(Event::Status(Status::Failed))));
    assert!(events.iter().any(|event| matches!(event, Event::Error(_))));
    assert_eq!(client.requests.lock().len(), 4);
}

struct ReviewHost {
    reviews: Mutex<Vec<String>>,
    waiting: bool,
    asked: bool,
    /// The delivery each pending review names; a child absent here is
    /// reported with its own id as the delivery.
    deliveries: Mutex<HashMap<String, String>>,
    /// A (child, delivery) that becomes reviewable the moment the child's
    /// current delivery is accepted: a standing child's next result.
    next: Mutex<Option<(String, String)>>,
}

impl ReviewHost {
    fn new(reviews: Vec<&str>, waiting: bool) -> Self {
        Self {
            reviews: Mutex::new(reviews.into_iter().map(str::to_owned).collect()),
            waiting,
            asked: false,
            deliveries: Mutex::new(HashMap::new()),
            next: Mutex::new(None),
        }
    }
}

impl Host for ReviewHost {
    fn specs(&self) -> Vec<Spec> {
        vec![Spec {
            name: "finish_review".into(),
            description: "Accept a reviewed child".into(),
            parameters: json!({"type":"object"}),
            class: river_pilot_harness::Class::Record,
        }]
    }
    fn call<'a>(
        &'a self,
        _: &'a str,
        arguments: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let accepted = arguments["thread"].as_str().map(str::to_owned);
            self.reviews
                .lock()
                .retain(|id| Some(id.as_str()) != accepted.as_deref());
            if let Some((child, delivery)) = self
                .next
                .lock()
                .take_if(|(child, _)| Some(child.as_str()) == accepted.as_deref())
            {
                self.deliveries.lock().insert(child.clone(), delivery);
                self.reviews.lock().push(child);
            }
            Ok(Value::Null)
        })
    }
    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
    fn policy(&self) -> Policy {
        Policy::default()
    }
    fn pending_reviews(&self) -> Result<Vec<PendingReview>> {
        let deliveries = self.deliveries.lock();
        Ok(self
            .reviews
            .lock()
            .iter()
            .map(|thread| PendingReview {
                thread: thread.clone(),
                delivery: deliveries.get(thread).cloned(),
            })
            .collect())
    }
    fn awaiting_user(&self) -> Result<bool> {
        Ok(self.waiting)
    }
    fn awaits_answer(&self) -> Result<bool> {
        Ok(self.asked)
    }
}

#[tokio::test]
async fn pending_reviews_let_a_parent_end_its_turn_on_a_decision_it_asked() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("Asked the user before accepting.")]]);
    let host = Arc::new(ReviewHost {
        asked: true,
        ..ReviewHost::new(vec!["child"], false)
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "Review the child".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    assert_eq!(client.requests.lock().len(), 1);
    assert_eq!(*host.reviews.lock(), vec!["child"]);
}

#[tokio::test]
async fn a_thread_that_asked_ends_its_turn_on_an_empty_completion() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![Vec::new()]);
    let host = Arc::new(ReviewHost {
        asked: true,
        ..ReviewHost::new(Vec::new(), false)
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "Ask before shipping".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    assert!(!events.iter().any(|event| matches!(event, Event::Error(_))));
    assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    assert_eq!(client.requests.lock().len(), 1);
}

#[tokio::test]
async fn pending_reviews_remind_the_parent_and_allow_incremental_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![assistant("Handoff.")],
        vec![call("first", "finish_review", json!({"thread":"a"}))],
        vec![assistant("One reviewed.")],
        vec![call("second", "finish_review", json!({"thread":"b"}))],
        vec![assistant("Reviewed both results.")],
    ]);
    let host = Arc::new(ReviewHost::new(vec!["a", "b"], false));
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "Finish delegated work".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    assert!(host.reviews.lock().is_empty());
    assert_eq!(outputs(&events).len(), 2);
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 5);
    for index in [1, 3] {
        assert_eq!(
            requests[index].input.last().unwrap().kind_name(),
            "developer"
        );
    }
}

#[tokio::test]
async fn pending_reviews_fail_after_one_ignored_reminder_and_reset_on_new_work() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![assistant("Handoff.")],
        vec![assistant("Still handing off.")],
        vec![assistant("Another handoff.")],
        vec![call("accept", "finish_review", json!({"thread":"child"}))],
        vec![assistant("Reviewed the result.")],
    ]);
    let host = Arc::new(ReviewHost::new(vec!["child"], false));
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    for (expected, calls) in [(Status::Failed, 2), (Status::Idle, 5)] {
        handle
            .send(Input::User {
                id: None,
                text: "Resolve the child".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        let events = drain_until(&mut events, idle).await;
        assert!(matches!(events.last(), Some(Event::Status(status)) if *status == expected));
        assert_eq!(
            events.iter().any(|event| matches!(event, Event::Error(_))),
            expected == Status::Failed
        );
        assert_eq!(client.requests.lock().len(), calls);
        assert_eq!(host.reviews.lock().is_empty(), expected == Status::Idle);
        assert!(!handle.is_busy());
    }
}

#[tokio::test]
async fn a_new_delivery_from_a_reminded_child_is_a_new_review_not_an_ignored_one() {
    // The parent is reminded about the child's delivery A, acknowledges it,
    // and keeps working; meanwhile the same standing child delivers B. The
    // guard must remind about B rather than fail the parent for "ignoring"
    // the reminder about A.
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![assistant("Handoff.")],
        vec![call(
            "ack-a",
            "finish_review",
            json!({"thread":"child","delivery":"A"}),
        )],
        vec![assistant("Acknowledged A; handing off.")],
        vec![call(
            "ack-b",
            "finish_review",
            json!({"thread":"child","delivery":"B"}),
        )],
        vec![assistant("Acknowledged B.")],
    ]);
    let host = Arc::new(ReviewHost::new(vec!["child"], false));
    host.deliveries.lock().insert("child".into(), "A".into());
    *host.next.lock() = Some(("child".into(), "B".into()));
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "Review the standing child".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    assert!(
        matches!(events.last(), Some(Event::Status(Status::Idle))),
        "{:?}",
        events.last()
    );
    assert!(
        !events.iter().any(|event| matches!(event, Event::Error(_))),
        "a new delivery must not be treated as an ignored reminder"
    );
    assert!(host.reviews.lock().is_empty());
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 5);
    for index in [1, 3] {
        assert_eq!(
            requests[index].input.last().unwrap().kind_name(),
            "developer",
            "each delivery gets its own reminder"
        );
    }
}

#[tokio::test]
async fn pending_reviews_allow_a_user_decision_and_do_not_nudge_without_ready_results() {
    for (reviews, waiting) in [(vec!["child"], true), (Vec::new(), false)] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![vec![assistant("Waiting.")]]);
        let host = Arc::new(ReviewHost::new(reviews.clone(), waiting));
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(
            settings(dir.path()),
            History::default(),
            client.clone(),
            host.clone(),
            tx,
        );
        handle
            .send(Input::User {
                id: None,
                text: "Do the work".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        let events = drain_until(&mut events, idle).await;
        assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
        assert_eq!(client.requests.lock().len(), 1);
        assert_eq!(*host.reviews.lock(), reviews);
    }
}

struct PendingDecision;

impl Host for PendingDecision {
    fn specs(&self) -> Vec<Spec> {
        vec![]
    }
    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async { anyhow::bail!("no tools expected") })
    }
    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
    fn awaiting_user(&self) -> Result<bool> {
        Ok(true)
    }
}

#[tokio::test]
async fn an_empty_completion_can_yield_to_a_pending_user_decision() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![]]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        Arc::new(PendingDecision),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "Ask before proceeding".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    assert_eq!(client.requests.lock().len(), 1);
}

fn signed_in(account: &str) -> SignedIn {
    SignedIn {
        account: account.to_owned(),
        sign_in: 1,
    }
}

/// Gives each answer from its own account.
struct Accounts(Mutex<VecDeque<(&'static str, Vec<Item>)>>);

impl ResponsesClient for Accounts {
    fn stream<'a>(
        &'a self,
        _: &'a Request,
        sink: EventSink,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        Box::pin(async move {
            let next = self.0.lock().pop_front();
            let (account, items) = next.unwrap_or_else(|| ("last", vec![assistant("done")]));
            for item in &items {
                let _ = sink.send(StreamEvent::ItemDone(item.clone())).await;
            }
            Ok(Completion {
                items,
                account: Some(signed_in(account)),
                ..Completion::default()
            })
        })
    }
}

/// Notes the account each call is made for. The first call runs until the
/// second one was made.
#[derive(Default)]
struct AccountHost {
    calls: Mutex<Vec<(Value, Option<SignedIn>)>>,
    second: Notify,
}

impl Host for AccountHost {
    fn specs(&self) -> Vec<Spec> {
        host().specs()
    }
    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async { anyhow::bail!("called without its account") })
    }
    fn call_on_account<'a>(
        &'a self,
        _: &'a str,
        arguments: Value,
        _: Option<&'a str>,
        account: Option<SignedIn>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if arguments["n"] == 1 {
                self.second.notified().await;
            } else {
                self.second.notify_one();
            }
            self.calls.lock().push((arguments["n"].clone(), account));
            Ok(json!({"ok": true}))
        })
    }
    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
    fn policy(&self) -> Policy {
        Policy::default()
    }
}

/// A tool still running when the next answer comes from another account keeps
/// the account of the answer that asked for it.
#[tokio::test]
async fn a_tool_call_carries_the_account_of_the_answer_that_asked_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let client = Arc::new(Accounts(Mutex::new(VecDeque::from([
        ("plan", vec![call("one", "update_record", json!({"n": 1}))]),
        (
            "wallet",
            vec![call("two", "update_record", json!({"n": 2}))],
        ),
    ]))));
    let host = Arc::new(AccountHost::default());
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client,
        host.clone(),
        tx,
    );
    say(&handle, "Record both").await;
    drain_until(&mut events, idle).await;
    let mut calls = host.calls.lock().clone();
    calls.sort_by_key(|(n, _)| n.as_u64());
    assert_eq!(
        calls,
        [
            (json!(1), Some(signed_in("plan"))),
            (json!(2), Some(signed_in("wallet"))),
        ]
    );
}

#[tokio::test]
async fn a_turn_ended_quietly_stops_on_an_empty_completion_and_only_that_turn() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("record", "update_record", json!({}))],
        vec![],
        vec![],
        vec![assistant("Next request done.")],
    ]);
    let gate = Arc::new(Semaphore::new(0));
    client
        .stream_gates
        .lock()
        .extend([Arc::new(Semaphore::new(1)), gate.clone()]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    // Outside a turn it does nothing.
    handle.end_turn_quietly();
    say(&handle, "Ask, then wait").await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while client.requests.lock().len() < 2 {
            client.request_started.notified().await;
        }
    })
    .await
    .expect("second model call starts");
    handle.end_turn_quietly();
    gate.add_permits(1);
    let ended = drain_until(&mut events, idle).await;
    assert!(matches!(ended.last(), Some(Event::Status(Status::Idle))));
    assert_eq!(client.requests.lock().len(), 2, "no continuation reminder");

    // The next turn owes its own final answer.
    say(&handle, "Complete this request").await;
    drain_until(&mut events, idle).await;
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[3].input.last().unwrap().kind_name(), "developer");
}

#[tokio::test]
async fn a_turn_ended_quietly_is_not_reminded_of_child_results() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![call("look", "finish_review", json!({}))], vec![]]);
    let gate = Arc::new(Semaphore::new(0));
    client
        .stream_gates
        .lock()
        .extend([Arc::new(Semaphore::new(1)), gate.clone()]);
    let host = Arc::new(ReviewHost::new(vec!["child"], false));
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    say(&handle, "Ask, then wait").await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while client.requests.lock().len() < 2 {
            client.request_started.notified().await;
        }
    })
    .await
    .expect("second model call starts");
    handle.end_turn_quietly();
    gate.add_permits(1);
    let ended = drain_until(&mut events, idle).await;
    assert!(matches!(ended.last(), Some(Event::Status(Status::Idle))));
    assert!(!ended.iter().any(|event| matches!(event, Event::Error(_))));
    assert_eq!(client.requests.lock().len(), 2, "no child-review reminder");
    assert_eq!(*host.reviews.lock(), ["child"]);
}

/// `LocalExecutor`, running each call on a runtime of its own inside
/// `spawn_blocking`. A paused test clock does not advance while a blocking
/// task runs, so no timer of the test's runtime, such as the loop's grace,
/// runs out while a real command runs, however long the host takes to run it.
struct BlockingLocal(Arc<LocalExecutor>);

impl Executor for BlockingLocal {
    fn execute<'a>(
        &'a self,
        cwd: &'a std::path::Path,
        call_id: &'a str,
        operation: Operation,
    ) -> BoxFuture<'a, Outcome> {
        let local = self.0.clone();
        let cwd = cwd.to_owned();
        let call_id = call_id.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime for the call")
                    .block_on(local.execute(&cwd, &call_id, operation))
            })
            .await
            .expect("the call's runtime finished")
        })
    }

    fn discover<'a>(&'a self, cwd: &'a std::path::Path) -> BoxFuture<'a, Result<Discovery>> {
        self.0.discover(cwd)
    }

    fn read_skill<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<String>> {
        self.0.read_skill(path)
    }

    fn capture_output<'a>(&'a self, output: &'a str) -> BoxFuture<'a, Result<std::path::PathBuf>> {
        self.0.capture_output(output)
    }

    fn stage_attachment<'a>(
        &'a self,
        path: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<std::path::PathBuf>> {
        self.0.stage_attachment(path)
    }

    fn settled(&self, call_id: &str) -> Option<BoxFuture<'static, ()>> {
        self.0.settled(call_id)
    }

    fn fence(&self) -> BoxFuture<'_, ()> {
        self.0.fence()
    }

    fn kill(&self, call_id: &str) {
        self.0.kill(call_id);
    }

    fn kill_all(&self) {
        self.0.kill_all();
    }

    fn interrupt_all(&self) {
        self.0.interrupt_all();
    }
}

// A real command's result that arrives within the grace lands in the same
// turn. On the wall clock a loaded host can hold even `echo` past the 300 ms
// grace, and the result then rightly comes a turn later. Here the clock is
// paused and the command runs in a blocking task: the clock cannot advance
// while that task runs, and once it ends the runtime has work until the
// loop has the result, so the grace cannot run out first.
#[tokio::test(start_paused = true)]
async fn fast_tool_result_lands_in_the_same_turn_without_placeholder() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("c1", "bash", json!({"command":"echo fast"}))],
        vec![assistant("saw it")],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn_on(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        Arc::new(BlockingLocal(local(dir.path()))),
        tx,
        Arc::default(),
    );
    handle
        .send(Input::User {
            id: None,
            text: "run".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    let outs = outputs(&events);
    assert_eq!(outs.len(), 1);
    assert!(outs[0].1.contains("fast"));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Effect(river_pilot_harness::Effect::Command {
            exit_code: Some(0),
            ..
        })
    )));
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    let second: Vec<&str> = requests[1].input.iter().map(Item::kind_name).collect();
    assert_eq!(
        second,
        vec!["user", "developer", "function_call", "function_call_output"]
    );
    let Item::FunctionCallOutput(output) = &requests[1].input[3] else {
        unreachable!()
    };
    assert_eq!(output.exit_code, Some(0));
    assert!(
        !serde_json::to_string(&requests[1].input)
            .unwrap()
            .contains("still running")
    );
}

#[tokio::test]
async fn a_steer_while_dispatched_calls_run_calls_the_model_without_waiting_out_the_grace() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("slow", "bash", json!({"command":"sleep 30"}))],
        vec![assistant("steered")],
    ]);
    let mut config = settings(dir.path());
    config.grace = Duration::from_secs(60);
    config.wake_during_grace = true;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host(), tx);
    say(&handle, "run").await;
    drain_until(&mut events, |event| matches!(event, Event::ToolCall { .. })).await;
    tokio::time::timeout(Duration::from_secs(5), client.request_started.notified())
        .await
        .expect("first model request started");
    handle
        .send(Input::User {
            id: Some("steer".into()),
            text: "change course".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(
        &mut events,
        |event| matches!(event, Event::Accepted(id) if id == "steer"),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), client.request_started.notified())
        .await
        .expect("the steer called the model before the grace ran out");
    drain_until(&mut events, |event| assistant_said(event, "steered")).await;
    let requests = client.requests.lock().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let second = serde_json::to_string(&requests[1].input).unwrap();
    assert!(second.contains("change course"), "{second}");
    assert!(
        second.contains(river_pilot_harness::context::RUNNING_PLACEHOLDER),
        "{second}"
    );
    handle.kill();
}

#[tokio::test]
async fn a_steer_spliced_into_a_model_call_is_delivered_when_the_next_request_is_answered() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("first")], vec![assistant("second")]]);
    let gate = Arc::new(Semaphore::new(0));
    client.stream_gates.lock().push_back(gate.clone());
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    let send = |id: &str, text: &str| Input::User {
        id: Some(id.into()),
        text: text.into(),
        attachments: vec![],
        skills: vec![],
        fold_if_silent: false,
    };
    let delivered = |event: &Event| matches!(event, Event::Delivered { .. });
    *client.streamed_after_gate.lock() = vec![StreamEvent::Answered(Default::default())];
    handle.send(send("ask", "run")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), client.request_started.notified())
        .await
        .expect("first model request started");
    handle.send(send("steer", "change course")).await.unwrap();
    let before = drain_until(
        &mut events,
        |event| matches!(event, Event::Accepted(id) if id == "steer"),
    )
    .await;
    assert!(
        !before.iter().any(delivered),
        "a request the endpoint has not answered delivers nothing: {before:?}"
    );
    *client.streamed_before_gate.lock() = vec![StreamEvent::Answered(Default::default())];
    gate.add_permits(1);
    let answered = drain_until(&mut events, delivered).await;
    assert!(
        matches!(answered.last(), Some(Event::Delivered { input_id: Some(id) }) if id == "ask"),
        "the call in flight, answered after the steer arrived, carried only the first message: {answered:?}"
    );
    let after = drain_until(&mut events, delivered).await;
    assert!(
        after.iter().any(|event| assistant_said(event, "first")),
        "the call in flight answered before the steer was delivered: {after:?}"
    );
    assert!(
        matches!(after.last(), Some(Event::Delivered { input_id: Some(id) }) if id == "steer"),
        "{after:?}"
    );
    drain_until(&mut events, idle).await;
    let requests = client.requests.lock().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        !serde_json::to_string(&requests[0].input)
            .unwrap()
            .contains("change course")
    );
    assert!(
        serde_json::to_string(&requests[1].input)
            .unwrap()
            .contains("change course")
    );
    handle.kill();
}

#[tokio::test]
async fn a_steer_while_the_model_samples_calls_it_again_without_waiting_out_the_grace() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("slow", "bash", json!({"command":"sleep 30"}))],
        vec![assistant("steered")],
    ]);
    let gate = Arc::new(Semaphore::new(0));
    client.stream_gates.lock().push_back(gate.clone());
    let mut config = settings(dir.path());
    config.grace = Duration::from_secs(60);
    config.wake_during_grace = true;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host(), tx);
    say(&handle, "run").await;
    tokio::time::timeout(Duration::from_secs(5), client.request_started.notified())
        .await
        .expect("first model request started");
    handle
        .send(Input::User {
            id: Some("steer".into()),
            text: "change course".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(
        &mut events,
        |event| matches!(event, Event::Accepted(id) if id == "steer"),
    )
    .await;
    gate.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), client.request_started.notified())
        .await
        .expect("the steer called the model before the grace ran out");
    drain_until(&mut events, |event| assistant_said(event, "steered")).await;
    let requests = client.requests.lock().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let second = serde_json::to_string(&requests[1].input).unwrap();
    assert!(second.contains("change course"), "{second}");
    assert!(
        second.contains(river_pilot_harness::context::RUNNING_PLACEHOLDER),
        "{second}"
    );
    handle.kill();
}

#[tokio::test]
async fn the_last_dispatched_result_calls_the_model_without_waiting_out_the_grace() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call(
            "quick",
            "bash",
            json!({"command":"sleep 1; echo landed"}),
        )],
        vec![assistant("done")],
    ]);
    let mut config = settings(dir.path());
    config.grace = Duration::from_secs(60);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host(), tx);
    say(&handle, "run").await;
    tokio::time::timeout(Duration::from_secs(5), client.request_started.notified())
        .await
        .expect("first model request started");
    // The call lands after about a second, well inside the 60 s grace: its
    // result, not the grace, calls the model again.
    tokio::time::timeout(Duration::from_secs(15), client.request_started.notified())
        .await
        .expect("the last result called the model before the grace ran out");
    drain_until(&mut events, |event| assistant_said(event, "done")).await;
    let requests = client.requests.lock().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let second = serde_json::to_string(&requests[1].input).unwrap();
    assert!(second.contains("landed"), "{second}");
    assert!(
        !second.contains(river_pilot_harness::context::RUNNING_PLACEHOLDER),
        "{second}"
    );
    handle.kill();
}

#[tokio::test]
async fn stop_while_dispatched_calls_run_ends_the_turn_without_waiting_out_the_grace() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![call(
        "slow",
        "bash",
        json!({"command":"sleep 30"}),
    )]]);
    let mut config = settings(dir.path());
    config.grace = Duration::from_secs(60);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host(), tx);
    say(&handle, "run").await;
    drain_until(&mut events, |event| matches!(event, Event::ToolCall { .. })).await;
    handle.stop();
    let events = tokio::time::timeout(Duration::from_secs(10), drain_until(&mut events, idle))
        .await
        .expect("Stop ended the turn before the grace ran out");
    assert!(matches!(
        events.last(),
        Some(Event::Status(Status::Stopped))
    ));
    assert_eq!(client.requests.lock().len(), 1);
    handle.kill();
}

#[tokio::test]
async fn slow_tool_gets_a_placeholder_then_wakes_a_later_turn() {
    for waiting in [vec![assistant("waiting")], vec![]] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![
            vec![call(
                "slow",
                "bash",
                json!({"command":"sleep 1; echo late"}),
            )],
            waiting,
            vec![assistant("got it")],
        ]);
        let host = Arc::new(TestHost {
            approve: true,
            approvals: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            policy: Policy::default(),
        });
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(
            settings(dir.path()),
            History::default(),
            client.clone(),
            host,
            tx,
        );
        handle
            .send(Input::User {
                id: None,
                text: "run".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        let events = drain_until(&mut events, idle).await;
        let requests = client.requests.lock();
        assert_eq!(requests.len(), 3, "placeholder turn, then wake turn");
        let placeholder = serde_json::to_string(&requests[1].input).unwrap();
        assert!(placeholder.contains("still running"));
        assert_eq!(
            requests[2].input[..requests[1].input.len()],
            requests[1].input[..],
            "the placeholder the model saw stays in place"
        );
        let third = serde_json::to_string(&requests[2].input).unwrap();
        assert!(third.contains("late"));
        assert_eq!(outputs(&events).len(), 1);
        assert!(matches!(events.last(), Some(Event::Status(Status::Idle))));
    }
}

/// Every Responses request's wire input must be a byte-identical prefix of
/// the next one's, or the OpenAI prompt cache misses. Covers a tool result that
/// lands while the model is sampling, one that lands after the model's
/// response, the wake turn each causes, the next user turn, and a restart
/// that reloads the session from its persisted items while a third call
/// still runs.
#[tokio::test]
async fn late_tool_results_keep_each_wire_input_a_prefix_of_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("v1", "validate", json!({}))],
        vec![assistant("waiting on v1")],
        vec![call("v2", "validate", json!({}))],
        vec![assistant("waiting on v2")],
        vec![assistant("both done")],
        vec![assistant("next done")],
        vec![call("v3", "validate", json!({}))],
        vec![assistant("waiting on v3")],
        vec![assistant("restarted")],
    ]);
    let persisted = Arc::new(Mutex::new(Vec::new()));
    let sampling = Arc::new(Semaphore::new(0));
    client
        .stream_gates
        .lock()
        .extend([Arc::new(Semaphore::new(1)), sampling.clone()]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn_persisting(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
        persisted.clone(),
    );
    say(&handle, "validate twice").await;
    while client.requests.lock().len() < 2 {
        tokio::time::timeout(Duration::from_secs(5), client.request_started.notified())
            .await
            .expect("placeholder request started");
    }
    host.release.add_permits(1);
    drain_until(
        &mut events,
        |event| matches!(event, Event::ToolResult { call_id, .. } if call_id == "v1"),
    )
    .await;
    sampling.add_permits(1);
    drain_until(
        &mut events,
        |event| matches!(event, Event::Item(item) if item == &assistant("waiting on v2")),
    )
    .await;
    host.release.add_permits(1);
    drain_until(&mut events, idle).await;
    say(&handle, "next").await;
    drain_until(&mut events, idle).await;
    say(&handle, "validate once more").await;
    drain_until(
        &mut events,
        |event| matches!(event, Event::Item(item) if item == &assistant("waiting on v3")),
    )
    .await;
    let reloaded = History::from(persisted.lock().clone());
    handle.kill();

    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        reloaded,
        client.clone(),
        host.clone(),
        tx,
    );
    say(&handle, "after restart").await;
    drain_until(&mut events, idle).await;
    handle.kill();

    let requests = client.requests.lock();
    assert_eq!(requests.len(), 9, "{:#?}", *requests);
    let restarted = serde_json::to_string(&requests[8].body()["input"]).unwrap();
    assert!(
        restarted.contains(river_pilot_harness::compaction::INTERRUPTED),
        "the call the restart interrupted is answered after its placeholder: {restarted}"
    );
    for request in &requests[2..] {
        let input = serde_json::to_string(&request.body()["input"]).unwrap();
        assert!(
            input.contains("still running") && input.contains("Result of `validate` call v1"),
            "the placeholder stays and the late result follows it: {input}"
        );
    }
    let wire: Vec<Value> = requests.iter().map(Request::body).collect();
    for (index, pair) in wire.windows(2).enumerate() {
        let (earlier, later) = (&pair[0], &pair[1]);
        assert_eq!(earlier["instructions"], later["instructions"]);
        assert_eq!(earlier["tools"], later["tools"]);
        let earlier = earlier["input"].as_array().unwrap();
        let later = later["input"].as_array().unwrap();
        assert!(
            later.len() >= earlier.len() && later[..earlier.len()] == earlier[..],
            "request {} does not extend request {index}\nearlier: {earlier:#?}\nlater: {later:#?}",
            index + 1,
        );
    }
    for (index, input) in wire.iter().enumerate() {
        let tail = input["input"].as_array().unwrap().last().unwrap();
        assert_ne!(
            tail["role"], "assistant",
            "request {index} ends on an assistant item, which the provider does not cache; a result that lands while sampling follows the response: {tail:#}"
        );
    }
}

struct GatedHost {
    release: Semaphore,
    fail: bool,
    own_timeout: Option<Duration>,
}

impl Host for GatedHost {
    fn own_timeout(&self, name: &str, _: &Value) -> Option<Duration> {
        self.own_timeout.filter(|_| name == "validate")
    }

    fn specs(&self) -> Vec<Spec> {
        vec![
            Spec {
                name: "validate".into(),
                description: "Run validation".into(),
                parameters: json!({"type":"object"}),
                class: river_pilot_harness::Class::Read,
            },
            Spec {
                name: "update_record".into(),
                description: "Record the outcome".into(),
                parameters: json!({"type":"object"}),
                class: river_pilot_harness::Class::Record,
            },
        ]
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if name == "update_record" {
                return Ok(json!({"recorded":true}));
            }
            self.release
                .acquire()
                .await
                .expect("tool gate open")
                .forget();
            if self.fail {
                anyhow::bail!("validation failed");
            }
            let payload = if let Some(repeat) = arguments["repeat"].as_u64() {
                let ch = arguments["letter"].as_str().unwrap_or("x");
                ch.repeat(repeat as usize)
            } else {
                arguments["payload"].as_str().unwrap_or("passed").to_owned()
            };
            Ok(json!({"validation": payload}))
        })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

#[tokio::test]
async fn heartbeat_names_running_calls_by_tool_and_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("check", "validate", json!({"suite": "harness"}))],
        vec![],
        vec![],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    config.heartbeat = Duration::from_millis(50);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "validate").await;
    let tail = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let found = client.requests.lock().iter().find_map(|request| {
                let tail = request.body()["input"].as_array()?.last()?.clone();
                tail["content"][0]["text"]
                    .as_str()?
                    .starts_with("Heartbeat:")
                    .then_some(tail)
            });
            if let Some(tail) = found {
                break tail;
            }
            client.request_started.notified().await;
        }
    })
    .await
    .expect("a request ending on a heartbeat while the call is blocked");
    assert_eq!(
        tail["content"][0]["prompt_cache_breakpoint"],
        json!({"mode": "explicit"}),
        "a request ending on a heartbeat caches its own tail"
    );
    let heartbeat = tail["content"][0]["text"].as_str().unwrap();
    assert!(
        heartbeat.contains("`validate` call check") && heartbeat.contains("harness"),
        "{heartbeat}"
    );
    assert!(
        heartbeat.contains("not new work")
            && heartbeat.contains("end your turn without responding"),
        "a heartbeat asks for silence, not a status reply: {heartbeat}"
    );
    host.release.add_permits(1);
    drain_until(&mut events, idle).await;
    handle.kill();
}

/// A heartbeat is no wake: the turn still waits only on its call, so its
/// host never sees it stop waiting until the call's result arrives.
#[tokio::test]
async fn a_heartbeat_leaves_the_turn_waiting_on_its_tools() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("check", "validate", json!({}))],
        vec![thinking("Nothing yet.")],
        vec![thinking("Still running.")],
        vec![assistant("Validated.")],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    config.heartbeat = Duration::from_millis(50);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "validate").await;
    drain_until(&mut events, |event| {
        matches!(event, Event::WaitingOnTools(true))
    })
    .await;
    release_after_requests(&client, &host, 3).await;
    let events = drain_until(&mut events, idle).await;
    let waiting: Vec<bool> = events
        .iter()
        .filter_map(|event| match event {
            Event::WaitingOnTools(waiting) => Some(*waiting),
            _ => None,
        })
        .collect();
    assert_eq!(waiting, vec![false], "{events:?}");
    assert!(
        events
            .iter()
            .position(|event| matches!(event, Event::WaitingOnTools(false)))
            > events
                .iter()
                .position(|event| matches!(event, Event::ToolResult { .. }))
    );
    handle.kill();
}

/// A heartbeat's model call that outlasts the heartbeat interval sends no
/// further heartbeat while it runs.
#[tokio::test]
async fn a_slow_heartbeat_call_sends_no_more_heartbeats_while_it_runs() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("check", "validate", json!({}))],
        vec![thinking("Nothing yet.")],
        vec![thinking("Still running.")],
        vec![assistant("Validated.")],
    ]);
    *client.stream_delay.lock() = Duration::from_millis(800);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    config.heartbeat = Duration::from_millis(100);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "validate").await;
    wait_for_requests(&client, 3).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    host.release.add_permits(1);
    drain_until(&mut events, idle).await;
    assert_eq!(heartbeats_sent(&client), 1);
    handle.kill();
}

struct CrowdedHost {
    release: Semaphore,
    scratchpad: Mutex<String>,
    pending: Mutex<Vec<Item>>,
}

impl Host for CrowdedHost {
    fn specs(&self) -> Vec<Spec> {
        vec![Spec {
            name: "validate".into(),
            description: "Run validation".into(),
            parameters: json!({"type":"object"}),
            class: river_pilot_harness::Class::Read,
        }]
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            self.release
                .acquire()
                .await
                .expect("tool gate open")
                .forget();
            Ok(json!({"validation":"passed"}))
        })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }

    fn scratchpad(&self) -> Result<Option<String>> {
        Ok(Some(self.scratchpad.lock().clone()))
    }

    fn updates(&self) -> Result<Vec<Item>> {
        Ok(self.pending.lock().drain(..).collect())
    }
}

/// A heartbeat, a scratchpad edit, peer events and the reply-sent note can
/// all land before one request. Only the first three keep their marks.
#[tokio::test]
async fn one_request_adds_at_most_three_cache_breakpoints() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("check", "validate", json!({}))],
        vec![phased_assistant("started", Some("final_answer"))],
        vec![],
        vec![assistant("done")],
    ]);
    let host = Arc::new(CrowdedHost {
        release: Semaphore::new(0),
        scratchpad: Mutex::new(String::new()),
        pending: Mutex::new(Vec::new()),
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    config.heartbeat = Duration::from_millis(200);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "validate").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while client.requests.lock().len() < 2 {
            client.request_started.notified().await;
        }
    })
    .await
    .expect("the request after the call starts");
    *host.scratchpad.lock() = "v1".into();
    host.pending
        .lock()
        .push(Item::developer_breakpoint_text("Peer events"));
    tokio::time::timeout(Duration::from_secs(5), async {
        while client.requests.lock().len() < 3 {
            client.request_started.notified().await;
        }
    })
    .await
    .expect("a heartbeat request");
    let wire: Vec<Vec<Value>> = client.requests.lock()[1..3]
        .iter()
        .map(|request| request.body()["input"].as_array().unwrap().clone())
        .collect();
    let added: Vec<Value> = wire[1][wire[0].len()..]
        .iter()
        .filter(|item| item["role"] == "developer")
        .cloned()
        .collect();
    let texts: Vec<&str> = added
        .iter()
        .filter_map(|item| item["content"][0]["text"].as_str())
        .collect();
    assert!(texts[0].starts_with("Heartbeat:"), "{texts:#?}");
    assert_eq!(texts[2], "Peer events", "{texts:#?}");
    assert_eq!(texts.last(), Some(&REPLY_SENT_NOTE), "{texts:#?}");
    assert_eq!(breakpoints(&added).len(), 3, "{added:#?}");
    assert!(
        added.last().unwrap()["content"][0]
            .get("prompt_cache_breakpoint")
            .is_none(),
        "the fourth mark is dropped"
    );
    host.release.add_permits(1);
    drain_until(&mut events, idle).await;
    handle.kill();
}

fn heartbeat_count(request: &Request) -> usize {
    request
        .input
        .iter()
        .filter(|item| {
            matches!(item, Item::Message(message)
                if message.content.iter().any(|part| matches!(part, Content::InputText { text, .. } if text.starts_with("Heartbeat:"))))
        })
        .count()
}

/// Heartbeats sent so far: the latest request carries every one in its history.
fn heartbeats_sent(client: &Scripted) -> usize {
    client.requests.lock().last().map_or(0, heartbeat_count)
}

/// The index of each request a heartbeat started: the ones whose history
/// holds one more heartbeat than the request before.
fn heartbeat_requests(client: &Scripted) -> Vec<usize> {
    let requests = client.requests.lock();
    (0..requests.len())
        .filter(|&i| {
            heartbeat_count(&requests[i])
                > i.checked_sub(1)
                    .map_or(0, |p| heartbeat_count(&requests[p]))
        })
        .collect()
}

// The clock is paused, so it moves only when the loop waits on a timer: each
// gap between requests is the wait the loop chose, however slowly the host
// runs, and the backoff can be checked exactly.
#[tokio::test(start_paused = true)]
async fn heartbeats_back_off_until_real_activity() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("check", "validate", json!({"suite": "harness"}))],
        vec![],
        vec![],
        vec![],
        vec![],
        vec![call("again", "validate", json!({"suite": "again"}))],
        vec![],
        vec![],
        vec![],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    config.heartbeat = Duration::from_millis(100);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "validate").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while heartbeats_sent(&client) < 3 {
            client.request_started.notified().await;
        }
    })
    .await
    .expect("three heartbeats while the call is blocked");
    let starts = client.request_times.lock().clone();
    let heartbeats = heartbeat_requests(&client);
    assert_eq!(heartbeats.len(), 3, "{heartbeats:?}");
    let gap = |i: usize| starts[heartbeats[i]] - starts[heartbeats[i] - 1];
    assert_eq!(
        [gap(0), gap(1), gap(2)],
        [100, 200, 400].map(Duration::from_millis),
        "each heartbeat waits twice as long as the last"
    );
    host.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), async {
        while heartbeats_sent(&client) < 4 {
            client.request_started.notified().await;
        }
    })
    .await
    .expect("a heartbeat for the second call");
    let starts = client.request_times.lock().clone();
    let heartbeats = heartbeat_requests(&client);
    assert_eq!(heartbeats.len(), 4, "{heartbeats:?}");
    let after_reset = starts[heartbeats[3]] - starts[heartbeats[3] - 1];
    assert_eq!(
        after_reset,
        Duration::from_millis(100),
        "a tool result resets the backoff to the base interval"
    );
    host.release.add_permits(1);
    drain_until(&mut events, idle).await;
    handle.kill();
}

#[tokio::test]
async fn no_heartbeat_while_a_running_call_is_within_its_own_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("watch", "validate", json!({"suite": "watch"}))],
        vec![],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: Some(Duration::from_secs(60)),
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    config.heartbeat = Duration::from_millis(20);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "watch").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        heartbeats_sent(&client) == 0,
        "a call with its own timeout ends on its own; no heartbeat interrupts it: {:?}",
        client.requests.lock().len()
    );
    host.release.add_permits(1);
    let events = drain_until(&mut events, idle).await;
    assert_eq!(outputs(&events).len(), 1);
    handle.kill();
}

#[tokio::test]
async fn no_heartbeat_while_a_command_is_within_its_own_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call(
            "poll",
            "bash",
            json!({"command": "sleep 1", "timeout_secs": 300}),
        )],
        vec![],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    config.heartbeat = Duration::from_millis(20);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host, tx);
    say(&handle, "poll").await;
    let events = drain_until(&mut events, idle).await;
    assert_eq!(
        heartbeats_sent(&client),
        0,
        "a command ends by its own timeout; no heartbeat wakes the agent before it"
    );
    assert_eq!(outputs(&events).len(), 1);
    handle.kill();
}

#[tokio::test]
async fn an_oversized_timeout_neither_ends_the_session_nor_silences_the_heartbeat() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call(
            "huge",
            "bash",
            json!({
                // On Windows `windows_shell()` runs PowerShell (`pwsh`), where POSIX `true`
                // triggers PSModulePath discovery + MSYS2 `true.exe`; `exit 0` is built in.
                "command": if cfg!(windows) { "exit 0" } else { "true" },
                "timeout_secs": u64::MAX
            }),
        )],
        vec![],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host, tx);
    say(&handle, "huge").await;
    let events = drain_until(&mut events, idle).await;
    assert_eq!(
        outputs(&events).len(),
        1,
        "the session survives and the command returns"
    );
    handle.kill();
}

#[tokio::test]
async fn heartbeats_resume_once_a_call_outlives_its_own_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("watch", "validate", json!({"suite": "watch"}))],
        vec![],
        vec![],
        vec![],
        vec![],
        vec![],
        vec![],
    ]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: Some(Duration::from_millis(50)),
    });
    let mut config = settings(dir.path());
    config.grace = Duration::ZERO;
    config.heartbeat = Duration::from_millis(20);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "watch").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        heartbeats_sent(&client) > 0,
        "a call past its own timeout gets the heartbeat again"
    );
    host.release.add_permits(1);
    let _ = drain_until(&mut events, idle).await;
    handle.kill();
}

#[tokio::test]
async fn results_during_a_model_call_are_delivered_before_idle() {
    for fail in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![
            vec![
                call("check", "validate", json!({})),
                call("lint", "validate", json!({})),
            ],
            vec![assistant("validation is running")],
            vec![assistant("received both validation results")],
        ]);
        let model_release = Arc::new(Semaphore::new(0));
        client
            .stream_gates
            .lock()
            .extend([Arc::new(Semaphore::new(1)), model_release.clone()]);
        let host = Arc::new(GatedHost {
            release: Semaphore::new(0),
            fail,
            own_timeout: None,
        });
        let mut config = settings(dir.path());
        config.grace = Duration::ZERO;
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
        handle
            .send(Input::User {
                id: None,
                text: "validate".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while client.requests.lock().len() < 2 {
                client.request_started.notified().await;
            }
        })
        .await
        .expect("model takes a snapshot while validation is blocked");
        host.release.add_permits(2);
        let mut received = Vec::new();
        while outputs(&received).len() < 2 {
            received.extend(
                drain_until(&mut events, |event| {
                    matches!(event, Event::ToolResult { .. })
                })
                .await,
            );
        }
        model_release.add_permits(1);
        received.extend(drain_until(&mut events, idle).await);
        handle.kill();
        let requests = client.requests.lock();
        assert_eq!(
            requests.len(),
            3,
            "a stale completion cannot finish the request"
        );
        for (call_id, output) in outputs(&received) {
            assert!(requests[2].input.iter().any(|item| matches!(item,
                Item::FunctionCallOutput(result) if result.call_id == call_id && result.output == output
            )), "the follow-up model request includes {call_id}'s actual result");
        }
        assert!(matches!(received.last(), Some(Event::Status(Status::Idle))));
        let replies: Vec<&str> = received
            .iter()
            .filter_map(|event| match event {
                Event::Reply { item_id, .. } => Some(item_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            replies,
            vec!["msg_received both validation results"],
            "a progress note sampled while calls ran is not a reply, even if they finished during sampling"
        );
    }
}

#[tokio::test]
async fn reply_lifecycle_late_results_and_bookkeeping_do_not_require_another_answer() {
    let phase = Some("final_answer");
    for during_model in [false, true] {
        for fail in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let answer = phased_assistant("Initial outcome", phase);
            let correction = phased_assistant("Validation changed the outcome", phase);
            let client = Scripted::new(vec![
                vec![call("check", "validate", json!({}))],
                vec![answer.clone()],
                vec![call("record", "update_record", json!({}))],
                if fail {
                    vec![correction.clone()]
                } else {
                    vec![]
                },
            ]);
            let model_release = Arc::new(Semaphore::new(0));
            client
                .stream_gates
                .lock()
                .extend([Arc::new(Semaphore::new(1)), model_release.clone()]);
            let host = Arc::new(GatedHost {
                release: Semaphore::new(0),
                fail,
                own_timeout: None,
            });
            let mut config = settings(dir.path());
            config.grace = Duration::from_millis(20);
            let (tx, mut events) = mpsc::channel(256);
            let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
            say(&handle, "Check the outcome").await;
            tokio::time::timeout(Duration::from_secs(2), async {
                while client.requests.lock().len() < 2 {
                    client.request_started.notified().await;
                }
            })
            .await
            .expect("model snapshot while the tool is blocked");
            let mut received;
            if during_model {
                host.release.add_permits(1);
                received = drain_until(&mut events, |event| {
                    matches!(event,
                        Event::ToolResult { call_id, .. } if call_id == "check"
                    )
                })
                .await;
                model_release.add_permits(1);
            } else {
                model_release.add_permits(1);
                received = drain_until(&mut events, |event| {
                    matches!(event, Event::WaitingOnTools(true))
                })
                .await;
                let persisted = received
                    .iter()
                    .position(|event| matches!(event, Event::Item(item) if item == &answer))
                    .unwrap();
                let reply = received
                    .iter()
                    .position(|event| matches!(event, Event::Reply { .. }))
                    .unwrap();
                assert!(persisted < reply);
                assert!(reply < received.len() - 1);
                assert!(!received.iter().any(idle));
                assert!(outputs(&received).is_empty());
                host.release.add_permits(1);
            }
            received.extend(drain_until(&mut events, idle).await);
            assert_eq!(
                received
                    .iter()
                    .filter(|event| matches!(event, Event::Reply { .. }))
                    .count(),
                if fail { 2 } else { 1 }
            );
            assert!(
                !received
                    .iter()
                    .any(|event| matches!(event, Event::Error(_)))
            );
            assert_eq!(
                received
                    .iter()
                    .filter(|event| matches!(event,
                        Event::Item(item) if item.assistant_text().is_some()
                    ))
                    .count(),
                if fail { 2 } else { 1 }
            );
            assert_eq!(
                received
                    .iter()
                    .filter(|event| matches!(event,
                        Event::Item(item) if item == &correction
                    ))
                    .count(),
                usize::from(fail)
            );
            handle.kill();
            let requests = client.requests.lock();
            assert_eq!(requests.len(), 4, "no forced repeat after bookkeeping");
            for (call_id, output) in outputs(&received) {
                let index = if call_id == "check" { 2 } else { 3 };
                assert!(requests[index].input.iter().any(|item| matches!(item,
                    Item::FunctionCallOutput(result) if result.call_id == call_id && result.output == output
                )));
            }
            for request in &requests[2..] {
                let body = river_pilot_harness::messages::body(request).unwrap();
                let mut wire = body["messages"].as_array().unwrap().clone();
                for block in wire
                    .iter_mut()
                    .filter_map(|message| message["content"].as_array_mut())
                    .flatten()
                {
                    block.as_object_mut().unwrap().remove("cache_control");
                }
                assert_eq!(wire.last().unwrap()["role"], "user");
                assert_eq!(
                    wire,
                    river_pilot_harness::messages::messages(&request.input),
                    "the coordinator supplies its own continuation notice"
                );
                assert_eq!(
                    request
                        .input
                        .iter()
                        .filter(|item| item.kind_name() == "developer" && !Durable::is_copy(item))
                        .count(),
                    1,
                    "one persisted continuation notice per turn"
                );
            }
            assert_eq!(
                received
                    .iter()
                    .filter(|event| matches!(event,
                        Event::Item(Item::Message(message)) if message.role == river_pilot_harness::item::Role::Developer
                            && matches!(message.content.as_slice(), [Content::InputText { text, .. }] if text == REPLY_SENT_NOTE)
                    ))
                    .count(),
                1,
                "the continuation notice is appended to history once"
            );
        }
    }
}

#[tokio::test]
async fn late_results_after_an_answer_allow_remaining_milestones_before_idle() {
    for (answer_phase, progress_phase) in [(None, None), (Some("final_answer"), Some("commentary"))]
    {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![
            vec![call("check", "validate", json!({}))],
            vec![phased_assistant(
                "First milestone reached; validation is running.",
                answer_phase,
            )],
            vec![
                phased_assistant("Validation passed; continuing the task.", progress_phase),
                call("second", "update_record", json!({"milestone":2})),
            ],
            vec![
                phased_assistant("Second milestone validated.", progress_phase),
                call("third", "update_record", json!({"milestone":3})),
            ],
            vec![phased_assistant("All milestones validated.", answer_phase)],
        ]);
        let host = Arc::new(GatedHost {
            release: Semaphore::new(0),
            fail: false,
            own_timeout: None,
        });
        let mut config = settings(dir.path());
        config.grace = Duration::from_millis(20);
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
        say(&handle, "Complete all milestones and report progress").await;
        let mut received = drain_until(&mut events, |event| {
            matches!(event, Event::WaitingOnTools(true))
        })
        .await;
        let early_reply = usize::from(answer_phase.is_some());
        assert!(!received.iter().any(idle));
        assert!(outputs(&received).is_empty());
        assert_eq!(
            received
                .iter()
                .filter(|event| matches!(event, Event::Reply { .. }))
                .count(),
            early_reply,
            "an unphased message while a call runs is progress, not a reply"
        );
        host.release.add_permits(1);
        received.extend(drain_until(&mut events, idle).await);
        assert!(matches!(received.last(), Some(Event::Status(Status::Idle))));
        assert_eq!(outputs(&received).len(), 3);
        assert_eq!(
            received
                .iter()
                .filter(|event| matches!(event, Event::Reply { .. }))
                .count(),
            early_reply + 1
        );
        let final_reply = received
            .iter()
            .rposition(|event| matches!(event, Event::Reply { .. }))
            .unwrap();
        assert_eq!(outputs(&received[..final_reply]).len(), 3);
        assert!(
            !received
                .iter()
                .any(|event| matches!(event, Event::Error(_)))
        );
        let requests = client.requests.lock();
        assert_eq!(requests.len(), 5);
        for (request, (call_id, output)) in requests[2..].iter().zip(outputs(&received)) {
            assert_eq!(
                request
                    .input
                    .iter()
                    .filter(|item| item.kind_name() == "developer" && !Durable::is_copy(item))
                    .count(),
                early_reply,
                "the continuation notice follows the early reply once"
            );
            assert!(request.input.iter().any(|item| matches!(item,
                Item::FunctionCallOutput(result) if result.call_id == call_id && result.output == output
            )));
        }
        handle.kill();
    }
}

#[tokio::test]
async fn reply_event_requires_a_nonempty_terminal_completion() {
    for items in [
        vec![phased_assistant("Checking", Some("commentary"))],
        vec![
            assistant("Checking"),
            call("record", "update_record", json!({})),
        ],
        vec![call("record", "update_record", json!({}))],
        vec![phased_assistant(" \n", Some("final_answer"))],
        vec![],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![items, vec![], vec![]]);
        let host = Arc::new(TestHost {
            approve: true,
            approvals: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            policy: Policy::default(),
        });
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(settings(dir.path()), History::default(), client, host, tx);
        say(&handle, "Complete the task").await;
        let received = drain_until(&mut events, idle).await;
        assert!(matches!(
            received.last(),
            Some(Event::Status(Status::Failed))
        ));
        assert!(
            !received
                .iter()
                .any(|event| matches!(event, Event::Reply { .. }))
        );
        handle.kill();
    }
}

#[tokio::test]
async fn reply_event_is_not_emitted_for_a_failed_stream() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![]);
    *client.failed_attempt.lock() =
        Some(phased_assistant("Incomplete outcome", Some("final_answer")));
    *client.exhausted.lock() = true;
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(settings(dir.path()), History::default(), client, host, tx);
    say(&handle, "Complete the task").await;
    let received = drain_until(&mut events, idle).await;
    assert!(
        received
            .iter()
            .any(|event| matches!(event, Event::ItemDone(_)))
    );
    assert!(matches!(
        received.last(),
        Some(Event::Status(Status::Failed))
    ));
    assert!(
        !received
            .iter()
            .any(|event| matches!(event, Event::Reply { .. }))
    );
    handle.kill();
}

#[tokio::test]
async fn reply_event_requires_successful_persistence() {
    for fail in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut answer = assistant("Outcome");
        if let Item::Message(message) = &mut answer {
            message.id = None;
        }
        let client = Scripted::new(vec![vec![answer]]);
        let host = Arc::new(TestHost {
            approve: true,
            approvals: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            policy: Policy::default(),
        });
        let (tx, mut events) = mpsc::channel(256);
        let settings = settings(dir.path());
        let executor = local(&settings.cwd);
        let handle =
            river_pilot_harness::spawn(settings, History::default(), client, host, executor, tx);
        say(&handle, "Complete the task").await;
        let reply_id = loop {
            let mut received =
                drain_until(&mut events, |event| matches!(event, Event::Persist { .. })).await;
            assert!(
                !received
                    .iter()
                    .any(|event| matches!(event, Event::Reply { .. }))
            );
            let Event::Persist { item, receipt, .. } = received.pop().unwrap() else {
                unreachable!();
            };
            if let Some(text) = item.assistant_text() {
                assert_eq!(text, "Outcome");
                let Item::Message(message) = item else {
                    unreachable!();
                };
                let reply_id = message.id.expect("reply ID assigned before persistence");
                assert!(uuid::Uuid::parse_str(&reply_id).is_ok());
                assert!(matches!(
                    events.try_recv(),
                    Err(mpsc::error::TryRecvError::Empty)
                ));
                receipt
                    .send(if fail {
                        Err(anyhow::anyhow!("persistence rejected"))
                    } else {
                        Ok(())
                    })
                    .unwrap();
                break reply_id;
            }
            receipt.send(Ok(())).unwrap();
        };
        let received = drain_until(&mut events, idle).await;
        assert_eq!(
            received.iter().any(|event| matches!(event,
                Event::Reply { input_id: None, item_id } if item_id == &reply_id
            )),
            !fail
        );
        assert_eq!(
            received
                .iter()
                .filter(|event| matches!(event, Event::Reply { .. }))
                .count(),
            usize::from(!fail)
        );
        assert!(
            matches!(received.last(), Some(Event::Status(status)) if *status == if fail { Status::Failed } else { Status::Idle })
        );
        handle.kill();
    }
}

#[tokio::test]
async fn reply_event_keeps_originating_input_when_next_input_is_queued() {
    let dir = tempfile::tempdir().unwrap();
    let first = assistant("First outcome");
    let second = assistant("Second outcome");
    let client = Scripted::new(vec![vec![first.clone()], vec![second.clone()]]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let config = settings(dir.path());
    let executor = local(&config.cwd);
    let handle = river_pilot_harness::spawn(config, History::default(), client, host, executor, tx);
    handle
        .send(Input::User {
            id: Some("original".into()),
            text: "First request".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let mut persisted = Vec::new();
    let mut accepted = Vec::new();
    let mut replies = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.expect("event channel open") {
                Event::Persist { item, receipt, .. } => {
                    if item == first {
                        handle
                            .try_send(Input::User {
                                id: Some("next".into()),
                                text: "Second request".into(),
                                attachments: vec![],
                                skills: vec![],
                                fold_if_silent: false,
                            })
                            .unwrap();
                    }
                    persisted.push(item);
                    receipt.send(Ok(())).unwrap();
                }
                Event::Accepted(id) => accepted.push(id),
                Event::Reply { input_id, item_id } => {
                    let input_id = input_id.expect("reply retains its accepted input ID");
                    assert!(accepted.contains(&input_id));
                    let item = persisted
                        .iter()
                        .find(|item| {
                            matches!(item,
                                Item::Message(message) if message.id.as_ref() == Some(&item_id)
                            )
                        })
                        .expect("reply item persisted before the reply event");
                    replies.push((input_id, item.clone()));
                }
                Event::Status(Status::Idle) if replies.len() == 2 => break,
                Event::Status(Status::Failed | Status::Stopped) => panic!("request failed"),
                _ => {}
            }
        }
    })
    .await
    .expect("both requests complete within 10s");
    assert_eq!(
        replies,
        vec![("original".into(), first), ("next".into(), second)]
    );
    handle.kill();
}

#[tokio::test]
async fn reply_lifecycle_commentary_does_not_complete_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let answer = phased_assistant("Outcome", Some("final_answer"));
    let client = Scripted::new(vec![
        vec![phased_assistant("Checking", Some("commentary"))],
        vec![answer.clone()],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    say(&handle, "Complete the task").await;
    let received = drain_until(&mut events, idle).await;
    assert!(
        received
            .iter()
            .any(|event| matches!(event, Event::Item(item) if item == &answer))
    );
    assert_eq!(client.requests.lock().len(), 2);
    handle.kill();
}

#[tokio::test]
async fn resumed_history_commentary_and_tools_do_not_emit_a_reply_before_the_final_answer() {
    for separate_completion in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let commentary = phased_assistant("Continuing the task.", Some("commentary"));
        let answer = phased_assistant("Continuing the task.", Some("final_answer"));
        let tool = call("record", "update_record", json!({}));
        let mut responses = if separate_completion {
            vec![vec![commentary], vec![tool]]
        } else {
            vec![vec![commentary, tool]]
        };
        responses.push(vec![answer.clone()]);
        let client = Scripted::new(responses);
        let host = Arc::new(TestHost {
            approve: true,
            approvals: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            policy: Policy::default(),
        });
        let saved = serde_json::to_string(&vec![
            Item::user_text("Complete the task"),
            phased_assistant("Checking the result", Some("commentary")),
            call("interrupted", "update_record", json!({})),
        ])
        .unwrap();
        let restored: Vec<Item> = serde_json::from_str(&saved).unwrap();
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(
            settings(dir.path()),
            restored.into(),
            client.clone(),
            host,
            tx,
        );
        say(&handle, "Continue").await;
        let received = drain_until(&mut events, idle).await;
        let answer_index = received
            .iter()
            .position(|event| matches!(event, Event::Item(item) if item == &answer))
            .unwrap();
        assert!(
            !received[..=answer_index]
                .iter()
                .any(|event| matches!(event, Event::Reply { .. }))
        );
        assert_eq!(
            received
                .iter()
                .filter(|event| matches!(event, Event::Reply { .. }))
                .count(),
            1
        );
        let tool_index = received
            .iter()
            .position(
                |event| matches!(event, Event::ToolResult { call_id, .. } if call_id == "record"),
            )
            .unwrap();
        assert!(tool_index < answer_index);
        assert_eq!(
            client.requests.lock().len(),
            if separate_completion { 3 } else { 2 }
        );
        assert!(
            !received
                .iter()
                .any(|event| matches!(event, Event::Error(_)))
        );
        handle.kill();
    }
}

#[tokio::test]
async fn reply_lifecycle_final_answer_can_share_a_completion_with_bookkeeping() {
    let dir = tempfile::tempdir().unwrap();
    let answer = phased_assistant("Details", Some("final_answer"));
    let client = Scripted::new(vec![
        vec![
            phased_assistant("Outcome", Some("final_answer")),
            answer.clone(),
            call("record", "update_record", json!({})),
            phased_assistant(" \n", Some("final_answer")),
            phased_assistant("Recording the outcome", Some("commentary")),
        ],
        vec![],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    say(&handle, "Record the outcome").await;
    let received = drain_until(&mut events, idle).await;
    assert_eq!(client.requests.lock().len(), 2);
    assert_eq!(outputs(&received).len(), 1);
    let reply = received
        .iter()
        .position(|event| matches!(event, Event::Reply { .. }))
        .unwrap();
    let tool_result = received
        .iter()
        .position(|event| matches!(event, Event::ToolResult { .. }))
        .unwrap();
    assert!(reply < tool_result);
    assert!(matches!(&received[reply],
        Event::Reply { input_id: None, item_id } if item_id == "msg_Details"
    ));
    assert!(received[..reply].iter().any(|event| matches!(event,
        Event::Item(item) if item == &answer
    )));
    assert_eq!(
        received
            .iter()
            .filter(|event| matches!(event, Event::Reply { .. }))
            .count(),
        1
    );
    assert!(
        !received
            .iter()
            .any(|event| matches!(event, Event::Error(_)))
    );
    handle.kill();
}

#[tokio::test]
async fn reply_lifecycle_new_request_needs_its_own_answer() {
    let dir = tempfile::tempdir().unwrap();
    let answer = phased_assistant("Second outcome", Some("final_answer"));
    let client = Scripted::new(vec![
        vec![assistant("First outcome")],
        vec![],
        vec![answer.clone()],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    say(&handle, "First request").await;
    drain_until(&mut events, idle).await;
    say(&handle, "Second request").await;
    let received = drain_until(&mut events, idle).await;
    assert!(
        received
            .iter()
            .any(|event| matches!(event, Event::Item(item) if item == &answer))
    );
    handle.kill();
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].input.last().unwrap().kind_name(), "user");
}

#[tokio::test]
async fn reply_lifecycle_inflight_answer_does_not_satisfy_a_steer() {
    let dir = tempfile::tempdir().unwrap();
    let answer = phased_assistant("Updated outcome", Some("final_answer"));
    let client = Scripted::new(vec![
        vec![phased_assistant("Old outcome", Some("final_answer"))],
        vec![],
        vec![answer.clone()],
    ]);
    let model_release = Arc::new(Semaphore::new(0));
    client.stream_gates.lock().push_back(model_release.clone());
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    say(&handle, "Original request").await;
    tokio::time::timeout(Duration::from_secs(2), client.request_started.notified())
        .await
        .expect("initial model request started");
    handle
        .send(Input::User {
            id: Some("steer".into()),
            text: "Changed request".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(
        &mut events,
        |event| matches!(event, Event::Accepted(id) if id == "steer"),
    )
    .await;
    model_release.add_permits(1);
    let received = drain_until(&mut events, idle).await;
    assert!(
        received
            .iter()
            .any(|event| matches!(event, Event::Item(item) if item == &answer))
    );
    assert_eq!(client.requests.lock().len(), 3);
    assert_eq!(
        received
            .iter()
            .filter(|event| matches!(event, Event::Reply { .. }))
            .count(),
        1
    );
    let persisted = received
        .iter()
        .position(|event| matches!(event, Event::Item(item) if item == &answer))
        .unwrap();
    let reply = received
        .iter()
        .position(|event| matches!(event, Event::Reply { .. }))
        .unwrap();
    assert!(persisted < reply);
    assert!(matches!(&received[reply],
        Event::Reply { input_id: Some(input_id), item_id }
            if input_id == "steer" && item_id == "msg_Updated outcome"
    ));
    handle.kill();
}

struct NotificationHost {
    current_input: Mutex<String>,
    notified_input: Mutex<Option<String>>,
    calls: Mutex<Vec<Option<String>>>,
    release: Semaphore,
}

impl Host for NotificationHost {
    fn specs(&self) -> Vec<Spec> {
        vec![Spec {
            name: "notify_user".into(),
            description: "Notify the human".into(),
            parameters: json!({"type":"object"}),
            class: river_pilot_harness::Class::Record,
        }]
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        input_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            self.release.acquire().await.unwrap().forget();
            self.calls.lock().push(input_id.map(str::to_owned));
            let current = self.current_input.lock();
            anyhow::ensure!(
                input_id == Some(current.as_str()),
                "Notification belongs to a different input"
            );
            *self.notified_input.lock() = input_id.map(str::to_owned);
            Ok(json!({"delivered":true}))
        })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }

    fn quiet_turn(&self) -> Result<bool> {
        let current = self.current_input.lock();
        Ok(self.notified_input.lock().as_deref() == Some(current.as_str()))
    }
}

#[tokio::test]
async fn notification_scope_survives_model_and_tool_steers() {
    for pending_model in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let answer = assistant("Updated outcome");
        let mut responses = vec![vec![call("notify", "notify_user", json!({}))], vec![]];
        if !pending_model {
            responses.push(vec![]);
        }
        responses.push(vec![answer.clone()]);
        let client = Scripted::new(responses);
        let model_release = Arc::new(Semaphore::new(0));
        if pending_model {
            client.stream_gates.lock().push_back(model_release.clone());
        }
        let host = Arc::new(NotificationHost {
            current_input: Mutex::new("original".into()),
            notified_input: Mutex::new(None),
            calls: Mutex::new(vec![]),
            release: Semaphore::new(usize::from(pending_model)),
        });
        let mut config = settings(dir.path());
        if !pending_model {
            config.grace = Duration::ZERO;
        }
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(config, History::default(), client.clone(), host.clone(), tx);
        handle
            .send(Input::User {
                id: Some("original".into()),
                text: "Original request".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        if pending_model {
            tokio::time::timeout(Duration::from_secs(2), client.request_started.notified())
                .await
                .expect("original model request started");
        } else {
            drain_until(&mut events, |event| {
                matches!(event, Event::WaitingOnTools(true))
            })
            .await;
        }
        *host.current_input.lock() = "steer".into();
        handle
            .send(Input::User {
                id: Some("steer".into()),
                text: "Changed request".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        drain_until(
            &mut events,
            |event| matches!(event, Event::Accepted(id) if id == "steer"),
        )
        .await;
        if pending_model {
            model_release.add_permits(1);
        } else {
            drain_until(&mut events, |event| {
                matches!(event, Event::WaitingOnTools(true))
            })
            .await;
            host.release.add_permits(1);
        }
        let received = drain_until(&mut events, idle).await;
        assert_eq!(*host.calls.lock(), vec![Some("original".into())]);
        assert!(host.notified_input.lock().is_none());
        assert!(
            outputs(&received)
                .iter()
                .any(|(id, output)| { id == "notify" && output.starts_with("Error:") })
        );
        assert!(
            received
                .iter()
                .any(|event| { matches!(event, Event::Item(item) if item == &answer) })
        );
        assert!(matches!(received.last(), Some(Event::Status(Status::Idle))));
        handle.kill();
    }
}

#[tokio::test]
async fn notification_allows_silent_completion_but_not_for_the_next_input() {
    let dir = tempfile::tempdir().unwrap();
    let answer = assistant("Second outcome");
    let client = Scripted::new(vec![
        vec![call("notify", "notify_user", json!({}))],
        vec![],
        vec![],
        vec![answer.clone()],
    ]);
    let host = Arc::new(NotificationHost {
        current_input: Mutex::new("original".into()),
        notified_input: Mutex::new(None),
        calls: Mutex::new(vec![]),
        release: Semaphore::new(1),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    handle
        .send(Input::User {
            id: Some("original".into()),
            text: "First request".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let received = drain_until(&mut events, idle).await;
    assert_eq!(host.notified_input.lock().as_deref(), Some("original"));
    assert_eq!(client.requests.lock().len(), 2);
    assert!(
        !received
            .iter()
            .any(|event| matches!(event, Event::Reply { .. }))
    );
    assert!(
        !received
            .iter()
            .any(|event| { matches!(event, Event::Item(item) if item.assistant_text().is_some()) })
    );
    assert!(matches!(received.last(), Some(Event::Status(Status::Idle))));
    *host.current_input.lock() = "next".into();
    handle
        .send(Input::User {
            id: Some("next".into()),
            text: "Second request".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let received = drain_until(&mut events, idle).await;
    assert_eq!(client.requests.lock().len(), 4);
    assert!(
        received
            .iter()
            .any(|event| { matches!(event, Event::Item(item) if item == &answer) })
    );
    assert!(matches!(received.last(), Some(Event::Status(Status::Idle))));
    handle.kill();
}

#[tokio::test]
async fn stop_cancels_running_tools() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("long", "bash", json!({"command":"sleep 30"}))],
        vec![assistant("waiting")],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "run".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let _ = drain_until(
        &mut events,
        |e| matches!(e, Event::Item(item) if item.assistant_text().is_some()),
    )
    .await;
    handle.stop();
    let events = drain_until(&mut events, idle).await;
    assert!(matches!(
        events.last(),
        Some(Event::Status(Status::Stopped))
    ));
    let outs = outputs(&events);
    assert_eq!(
        outs,
        vec![("long".to_owned(), "Canceled by the user.".to_owned())]
    );
    assert!(events.iter().any(|event| matches!(event,
        Event::Item(Item::FunctionCallOutput(output)) if output.call_id == "long" && output.is_error
    )));
}

#[tokio::test]
async fn failed_turn_finishes_running_tools_before_accepting_another_message() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![
        call("first", "bash", json!({"command":"sleep 30"})),
        call("second", "bash", json!({"command":"sleep 30"})),
    ]]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "run".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(
        &mut events,
        |event| matches!(event, Event::ToolCall { call_id, .. } if call_id == "second"),
    )
    .await;
    *client.stream_failures.lock() = 1;
    let failed = drain_until(&mut events, idle).await;
    assert!(matches!(failed.last(), Some(Event::Status(Status::Failed))));
    let mut finished = outputs(&failed);
    finished.sort();
    assert_eq!(
        finished
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    for (id, output) in &finished {
        assert!(output.contains("context_length_exceeded"));
        assert!(failed.iter().any(|event| matches!(event, Event::Item(Item::FunctionCallOutput(result)) if &result.call_id == id && &result.output == output)));
    }
    handle
        .send(Input::User {
            id: None,
            text: "try again".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let retried = drain_until(&mut events, idle).await;
    assert!(matches!(retried.last(), Some(Event::Status(Status::Idle))));
    let running = retried
        .iter()
        .position(|event| matches!(event, Event::Status(Status::Running)))
        .unwrap();
    let reply = retried
        .iter()
        .position(|event| matches!(event, Event::Item(item) if item.assistant_text().is_some()))
        .unwrap();
    assert!(running < reply);
}

#[tokio::test]
async fn ask_policy_routes_shell_through_approval() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("c", "bash", json!({"command":"echo nope"}))],
        vec![assistant("ok")],
    ]);
    let host = Arc::new(TestHost {
        approve: false,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy {
            edits: Auto::Auto,
            shell: Auto::Ask,
        },
    });
    let (tx, mut events) = mpsc::channel(256);
    let cfg = settings(dir.path());
    let handle = spawn(cfg, History::default(), client.clone(), host.clone(), tx);
    handle
        .send(Input::User {
            id: None,
            text: "run".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    assert_eq!(host.approvals.lock().len(), 1);
    assert_eq!(host.approvals.lock()[0].tool, "bash");
    assert_eq!(outputs(&events)[0].1, "Declined by the user.");
}

/// A thread's executor whose private `TMPDIR` does not exist until a tool
/// needs it, as in the app: the lookup finds none before the first command.
#[cfg(unix)]
fn with_thread_tmpdir(dir: &std::path::Path) -> Arc<LocalExecutor> {
    use river_pilot_harness::tmpdir;
    const THREAD: &str = "f3be0cd3-5707-4454-9231-b683dd3cfe6f";
    let (parent, record) = (dir.to_path_buf(), dir.join("tmpdir-root"));
    Arc::new(
        LocalExecutor::new(dir.join("captures"), Vec::new(), Vec::new())
            .with_thread_tmpdir({
                let (parent, record) = (parent.clone(), record.clone());
                move || tmpdir::thread_dir(&parent, &record, THREAD)
            })
            .with_existing_thread_tmpdir(move || {
                let dir = tmpdir::existing_root(&parent, &record)?.join(tmpdir::key(THREAD));
                dir.is_dir().then_some(dir)
            }),
    )
}

#[cfg(unix)]
#[tokio::test]
async fn file_tools_use_the_threads_own_tmpdir_without_asking_and_ask_outside_it() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let outside = dir.path().join("outside");
    fs_err::create_dir_all(&repo).unwrap();
    fs_err::create_dir_all(&outside).unwrap();
    let placeholder = outside.join("placeholder-not-used");
    let run = |policy: Policy| {
        let (repo, placeholder) = (repo.clone(), placeholder.clone());
        let executor = with_thread_tmpdir(dir.path());
        async move {
            let client = Scripted::new(vec![
                vec![call(
                    "w",
                    "write_file",
                    json!({"path": "$TMPDIR/note.txt", "content": "one\n"}),
                )],
                vec![call(
                    "e",
                    "edit_file",
                    json!({"path": "${TMPDIR}/note.txt", "old_string": "one", "new_string": "two"}),
                )],
                vec![call("r", "read_file", json!({"path": "$TMPDIR/note.txt"}))],
                vec![call(
                    "o",
                    "write_file",
                    json!({"path": placeholder.to_str().unwrap(), "content": "x"}),
                )],
                vec![assistant("ok")],
            ]);
            let host = Arc::new(TestHost {
                approve: false,
                approvals: Mutex::new(vec![]),
                calls: Mutex::new(vec![]),
                policy,
            });
            let (tx, mut events) = mpsc::channel(256);
            let handle = spawn_on(
                settings(&repo),
                History::default(),
                client,
                host.clone(),
                executor.clone(),
                tx,
                Arc::default(),
            );
            handle
                .send(Input::User {
                    id: None,
                    text: "scratch".into(),
                    attachments: vec![],
                    skills: vec![],
                    fold_if_silent: false,
                })
                .await
                .unwrap();
            let events = drain_until(&mut events, idle).await;
            let tmpdir = executor.thread_tmpdir().unwrap();
            (host, outputs(&events), tmpdir)
        }
    };

    // Asking before every edit and command still never asks about scratch files.
    let (host, outputs, tmpdir) = run(Policy {
        edits: Auto::Ask,
        shell: Auto::Ask,
    })
    .await;
    assert_eq!(
        fs_err::read_to_string(tmpdir.join("note.txt")).unwrap(),
        "two\n"
    );
    assert!(!repo.join("$TMPDIR").exists(), "{outputs:?}");
    assert!(
        outputs
            .iter()
            .any(|(id, out)| id == "r" && out.contains("two")),
        "{outputs:?}"
    );
    let approvals = std::mem::take(&mut *host.approvals.lock());
    assert_eq!(approvals.len(), 1, "{outputs:?}");
    assert_eq!(approvals[0].tool, "write_file");
    assert_eq!(approvals[0].class, river_pilot_harness::Class::External);
    assert!(!placeholder.exists());

    // With approvals off, an ordinary write outside the workspace goes ahead.
    let (host, outputs, _) = run(Policy::default()).await;
    assert!(host.approvals.lock().is_empty(), "{outputs:?}");
    assert!(placeholder.exists(), "{outputs:?}");
}

#[tokio::test]
async fn a_tmpdir_path_without_a_thread_tmpdir_fails_instead_of_naming_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![
            call(
                "w",
                "write_file",
                json!({"path": "$TMPDIR/note.txt", "content": "one"}),
            ),
            call("r", "read_file", json!({"path": "${TMPDIR}/note.txt"})),
        ],
        vec![assistant("ok")],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(settings(dir.path()), History::default(), client, host, tx);
    handle
        .send(Input::User {
            id: None,
            text: "scratch".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    let outputs = outputs(&events);
    assert_eq!(outputs.len(), 2, "{outputs:?}");
    assert!(
        outputs.iter().all(|(_, out)| out.starts_with("Error:")),
        "{outputs:?}"
    );
    assert!(!dir.path().join("$TMPDIR").exists());
    assert!(!dir.path().join("${TMPDIR}").exists());
}

#[tokio::test]
async fn unavailable_tool_and_host_tool_are_handled() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![
            call("e", "no_such_tool", json!({})),
            call("r", "update_record", json!({"title":"Plan"})),
        ],
        vec![assistant("ok")],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "plan".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    let outs = outputs(&events);
    let edit = outs.iter().find(|(id, _)| id == "e").unwrap();
    assert!(
        edit.1.contains("Tool no_such_tool is not available"),
        "{}",
        edit.1
    );
    let record = outs.iter().find(|(id, _)| id == "r").unwrap();
    assert_eq!(record.1, r#"{"ok":true}"#);
    assert_eq!(host.calls.lock()[0].0, "update_record");
}

#[tokio::test]
async fn a_rejected_call_still_gets_a_follow_up_turn() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call(
            "e",
            "edit_file",
            json!({"path":"x","old_string":"a","new_string":"b"}),
        )],
        vec![assistant("understood, read-only")],
    ]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "edit".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let events = drain_until(&mut events, idle).await;
    assert_eq!(client.requests.lock().len(), 2);
    assert!(events.iter().any(|e| matches!(e, Event::Item(item) if item.assistant_text().as_deref() == Some("understood, read-only"))));
}

fn host() -> Arc<TestHost> {
    Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    })
}

async fn say(handle: &river_pilot_harness::Handle, text: &str) {
    handle
        .send(Input::User {
            id: None,
            text: text.into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
}

fn compacted_items(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .find_map(|e| match e {
            Event::Compacted(items) => Some(
                items
                    .iter()
                    .map(|item| serde_json::to_string(item).unwrap())
                    .collect(),
            ),
            _ => None,
        })
        .expect("a compaction event")
}

#[tokio::test]
async fn native_completion_is_persisted_whole_before_a_compact_call_can_split_it() {
    let dir = tempfile::tempdir().unwrap();
    let thought: Item = serde_json::from_value(json!({"type":"reasoning","id":"gemini/response/0","summary":[],"encrypted_content":"signature","native_step":{"type":"thought","signature":"signature","summary":[]}})).unwrap();
    let mut compact = call("compact", "compact", json!({}));
    let mut record = call("record", "update_record", json!({}));
    for (index, item) in [(1, &mut compact), (2, &mut record)] {
        if let Item::FunctionCall(call) = item {
            call.id = Some(format!("gemini/response/{index}"));
            call.native_step = Some(
                json!({"type":"function_call","id":call.call_id,"name":call.name,"arguments":{},"signature":"signature"}),
            );
        }
    }
    let client = Scripted::new(vec![
        vec![thought, compact, record],
        vec![assistant("continued")],
    ]);
    let host = Arc::new(TestHost {
        approve: false,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let mut cfg = settings(dir.path());
    cfg.window = 100_000;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, History::default(), client.clone(), host.clone(), tx);
    say(&handle, &"Context ".repeat(1000)).await;
    let events = drain_until(&mut events, idle).await;
    assert_eq!(*client.compactions.lock(), 1);
    assert_eq!(host.calls.lock().len(), 1);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
    for request in client.requests.lock().iter().skip(1) {
        let has_call = request
            .input
            .iter()
            .any(|item| matches!(item, Item::FunctionCall(call) if call.call_id == "record"));
        let has_thought = request.input.iter().any(|item| matches!(item, Item::Reasoning(reasoning) if reasoning.id == "gemini/response/0"));
        assert!(
            !has_call || has_thought,
            "Compaction split a signed response between its thought and call"
        );
    }
}

#[tokio::test]
async fn requested_compaction_bypasses_usage_threshold_and_coalesces_calls() {
    for threshold in [0.0, 0.8] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![
            vec![
                call("compact-a", "compact", json!({})),
                call("compact-b", "compact", json!({})),
            ],
            vec![assistant("continued")],
        ]);
        let host = Arc::new(TestHost {
            approve: false,
            approvals: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            policy: Policy::default(),
        });
        let mut cfg = settings(dir.path());
        cfg.window = 100_000;
        cfg.compaction_threshold = threshold;
        let old = vec![
            Item::user_text("x".repeat(8000)),
            assistant("earlier answer"),
        ];
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(
            cfg,
            History {
                active: old.clone(),
                originals: old,
                input_id: None,
            },
            client.clone(),
            host.clone(),
            tx,
        );
        say(&handle, "compact and continue").await;
        let events = drain_until(&mut events, idle).await;
        assert_eq!(*client.compactions.lock(), 1);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::Compacted(_)))
                .count(),
            1
        );
        let results = outputs(&events);
        assert_eq!(results.len(), 2);
        for (_, output) in results {
            let output: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(output["requested"], true);
            assert_eq!(output["completed"], false);
        }
        assert!(host.calls.lock().is_empty());
        assert!(host.approvals.lock().is_empty());
        let requests = client.requests.lock();
        assert_eq!(requests.len(), 2);
        assert!(
            river_pilot_harness::compaction::estimate_total(&requests[1].input)
                < river_pilot_harness::compaction::estimate_total(&requests[0].input)
        );
        for id in ["compact-a", "compact-b"] {
            assert!(requests[1].input.iter().any(
                |item| matches!(item, Item::FunctionCallOutput(output) if output.call_id == id)
            ));
        }
    }
}

#[tokio::test]
async fn requested_compaction_clears_tool_bulk_without_a_summary_request() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("compact", "compact", json!({}))],
        vec![assistant("continued")],
    ]);
    let old = vec![
        Item::user_text("Inspect the file"),
        call("old-read", "read_file", json!({"path":"large.txt"})),
        Item::function_call_output("old-read", "x".repeat(8000)),
        assistant("File inspected"),
    ];
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History {
            active: old.clone(),
            originals: old,
            input_id: None,
        },
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "compact and continue").await;
    let events = drain_until(&mut events, idle).await;
    assert_eq!(*client.compactions.lock(), 0);
    let compacted = events
        .iter()
        .find_map(|event| match event {
            Event::Compacted(items) => Some(items),
            _ => None,
        })
        .expect("tool bulk cleared locally");
    assert!(
        compacted
            .iter()
            .any(|item| matches!(item, Item::FunctionCall(call) if call.call_id == "old-read"))
    );
    let output = compacted
        .iter()
        .find_map(|item| match item {
            Item::FunctionCallOutput(output) if output.call_id == "old-read" => {
                Some(&output.output)
            }
            _ => None,
        })
        .expect("old call retains its cleared output");
    assert!(output.len() < 500);
    assert_eq!(client.requests.lock().len(), 2);
}

#[tokio::test]
async fn requested_compaction_bounds_originals_after_an_earlier_summary() {
    for threshold in [0.0, 0.8] {
        for (summary_fails, truncated) in [(false, false), (true, false), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            let client = Scripted::new(vec![
                vec![call("compact", "compact", json!({}))],
                vec![assistant("continued")],
            ]);
            *client.compaction_fails.lock() = summary_fails;
            *client.compaction_truncated.lock() = truncated;
            let mut cfg = settings(dir.path());
            cfg.window = 20_000;
            cfg.reserved_output_tokens = 2_000;
            cfg.compaction_threshold = threshold;
            let window = cfg.window;
            let input_budget = window - cfg.reserved_output_tokens;
            let originals: Vec<Item> = (0..20)
                .flat_map(|n| {
                    let id = format!("old-read-{n}");
                    vec![
                        Item::user_text("x".repeat(8_000)),
                        call(&id, "read_file", json!({"path":"large.txt"})),
                        Item::function_call_output(id, "y".repeat(8_000)),
                        assistant("File inspected"),
                    ]
                })
                .collect();
            assert!(river_pilot_harness::compaction::estimate_total(&originals) > window);
            let (tx, mut events) = mpsc::channel(256);
            let handle = spawn(
                cfg,
                History {
                    active: vec![Item::user_text(format!(
                        "{}\nFiles inspected; continue the task.",
                        river_pilot_harness::compaction::SUMMARY_HEADER
                    ))],
                    originals,
                    input_id: None,
                },
                client.clone(),
                host(),
                tx,
            );
            say(&handle, "compact and continue").await;
            let events = drain_until(&mut events, idle).await;
            assert_eq!(*client.compactions.lock(), 1);
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event, Event::Compacted(_)))
                    .count(),
                1
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event, Event::Error(_)))
                    .count(),
                usize::from(summary_fails || truncated)
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event, Event::CompactionCall(call) if call.usage.total_tokens == SUMMARY_TOKENS))
                    .count(),
                usize::from(!summary_fails),
                "a completed summary call is recorded even when its text is rejected"
            );
            let requests = client.requests.lock();
            assert_eq!(requests.len(), 2);
            let summaries = client.summary_requests.lock();
            assert_eq!(summaries.len(), 1);
            for request in requests.iter().chain(summaries.iter()) {
                let tokens = river_pilot_harness::compaction::estimate_total(&request.input)
                    + (request.instructions.len() as u64).div_ceil(4)
                    + (serde_json::to_vec(&request.tools).unwrap().len() as u64).div_ceil(4);
                assert!(
                    tokens < input_budget,
                    "request uses {tokens} tokens of {input_budget} available for input"
                );
            }
            assert!(requests[1].input.iter().any(
                |item| matches!(item, Item::FunctionCallOutput(output) if output.call_id == "compact")
            ));
            assert!(!*client.exhausted.lock());
            assert!(client.responses.lock().is_empty());
        }
    }
}

#[tokio::test]
async fn requested_compaction_reports_small_history_noop_without_looping() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("compact", "compact", json!({}))],
        vec![assistant("continued")],
    ]);
    let host = Arc::new(TestHost {
        approve: false,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    say(&handle, "compact").await;
    let events = drain_until(&mut events, idle).await;
    assert_eq!(*client.compactions.lock(), 0);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Compacted(_) | Event::Compacting(_)))
    );
    let results = outputs(&events);
    assert_eq!(results.len(), 1);
    let result: Value = serde_json::from_str(&results[0].1).unwrap();
    assert_eq!(result["requested"], false);
    assert_eq!(result["completed"], false);
    assert_eq!(result["status"], "no_eligible_history");
    assert_eq!(client.requests.lock().len(), 2);
    assert!(host.calls.lock().is_empty());
}

#[tokio::test]
async fn compaction_keeps_message_acceptance_and_tool_results_responsive() {
    compaction_keeps_inputs_responsive(false).await;
}

#[tokio::test]
async fn requested_compaction_keeps_message_acceptance_and_tool_results_responsive() {
    compaction_keeps_inputs_responsive(true).await;
}

async fn compaction_keeps_inputs_responsive(requested: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut calls = vec![call("check", "validate", json!({}))];
    if requested {
        calls.push(call("compact", "compact", json!({})));
    }
    let client = Scripted::new(vec![calls, vec![assistant("done")]]);
    let gate = Arc::new(Semaphore::new(0));
    *client.compaction_gate.lock() = Some(gate.clone());
    *client.usage.lock() = Usage {
        total_tokens: 36_000,
        ..Usage::default()
    };
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut cfg = settings(dir.path());
    cfg.window = if requested { 100_000 } else { 40_000 };
    cfg.compaction_threshold = 0.8;
    cfg.grace = Duration::from_millis(1);
    let old = vec![
        Item::user_text("x".repeat(80_000)),
        assistant("earlier answer"),
    ];
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        cfg,
        History {
            active: old.clone(),
            originals: old,
            input_id: None,
        },
        client.clone(),
        host.clone(),
        tx,
    );
    say(&handle, "start validation").await;
    tokio::time::timeout(Duration::from_secs(2), client.compaction_started.notified())
        .await
        .expect("compaction started");
    handle
        .send(Input::User {
            id: Some("steer-during-compaction".into()),
            text: "additional request".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let accepted = tokio::time::timeout(
        Duration::from_millis(500),
        drain_until(
            &mut events,
            |event| matches!(event, Event::Accepted(id) if id == "steer-during-compaction"),
        ),
    )
    .await
    .expect("message accepted without waiting for compaction");
    assert!(
        accepted
            .iter()
            .any(|event| matches!(event, Event::Compacting(true)))
    );
    host.release.add_permits(1);
    tokio::time::timeout(
        Duration::from_millis(500),
        drain_until(
            &mut events,
            |event| matches!(event, Event::ToolResult { call_id, .. } if call_id == "check"),
        ),
    )
    .await
    .expect("tool result delivered without waiting for compaction");
    assert_eq!(client.requests.lock().len(), 1);
    gate.add_permits(1);
    let completed = drain_until(&mut events, idle).await;
    assert!(
        completed
            .iter()
            .any(|event| matches!(event, Event::Compacting(false)))
    );
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    let input = serde_json::to_value(&requests[1].input).unwrap();
    assert!(
        input
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "steer-during-compaction")
    );
    assert!(
        requests[1].input.iter().any(
            |item| matches!(item, Item::FunctionCallOutput(output) if output.call_id == "check")
        )
    );
}

#[tokio::test]
async fn stopping_or_killing_during_compaction_finishes_tool_cards_without_rerunning_tools() {
    compaction_stops_without_rerunning_tools(false).await;
}

#[tokio::test]
async fn requested_compaction_stops_or_kills_without_rerunning_tools() {
    compaction_stops_without_rerunning_tools(true).await;
}

async fn compaction_stops_without_rerunning_tools(requested: bool) {
    for kill in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut calls = vec![call("check", "validate", json!({}))];
        if requested {
            calls.push(call("compact", "compact", json!({})));
        }
        let client = Scripted::new(vec![calls]);
        *client.compaction_gate.lock() = Some(Arc::new(Semaphore::new(0)));
        *client.usage.lock() = Usage {
            total_tokens: 36_000,
            ..Usage::default()
        };
        let host = Arc::new(GatedHost {
            release: Semaphore::new(0),
            fail: false,
            own_timeout: None,
        });
        let mut cfg = settings(dir.path());
        cfg.window = if requested { 100_000 } else { 40_000 };
        cfg.compaction_threshold = 0.8;
        cfg.grace = Duration::from_millis(1);
        let old = vec![
            Item::user_text("x".repeat(80_000)),
            assistant("earlier answer"),
        ];
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(
            cfg,
            History {
                active: old.clone(),
                originals: old,
                input_id: None,
            },
            client.clone(),
            host,
            tx,
        );
        say(&handle, "start validation").await;
        tokio::time::timeout(Duration::from_secs(2), client.compaction_started.notified())
            .await
            .expect("compaction started");
        if kill {
            handle.kill();
        } else {
            handle.stop();
        }
        let output = tokio::time::timeout(Duration::from_millis(750), async {
            let mut output = Vec::new();
            while let Some(event) = events.recv().await {
                let stopped = matches!(event, Event::Status(Status::Stopped));
                output.push(event);
                if stopped {
                    break;
                }
            }
            output
        })
        .await
        .expect("agent stops without waiting for compaction");
        assert_eq!(
            output
                .iter()
                .filter(
                    |event| matches!(event, Event::ToolResult { call_id, .. } if call_id == "check")
                )
                .count(),
            1
        );
        assert!(
            !output
                .iter()
                .any(|event| matches!(event, Event::Compacted(_)))
        );
        assert_eq!(
            output
                .iter()
                .filter_map(|event| match event {
                    Event::Compacting(active) => Some(*active),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(handle.is_alive(), !kill);
        assert_eq!(client.requests.lock().len(), 1);
        if !kill {
            handle.kill();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_compaction_still_streaming_after_minutes_is_not_cut_off() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
    *client.compaction_streams_for.lock() = Duration::from_secs(600);
    *client.usage.lock() = Usage {
        total_tokens: 18_000,
        ..Usage::default()
    };
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
    say(&handle, &"x".repeat(40_000)).await;
    drain_until(&mut events, idle).await;
    say(&handle, "second").await;
    let started = tokio::time::Instant::now();
    let turn = drain_until_within(&mut events, Duration::from_secs(3600), idle).await;
    assert!(started.elapsed() >= Duration::from_secs(600));
    let errors: Vec<_> = turn
        .iter()
        .filter(|event| matches!(event, Event::Error(_)))
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        turn.iter()
            .filter_map(|event| match event {
                Event::Compacting(active) => Some(*active),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(
        turn.iter()
            .filter(|event| matches!(event, Event::CompactionCall(_)))
            .count(),
        1
    );
    assert_eq!(*client.compactions.lock(), 1);
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(
        serde_json::to_string(&requests[1].input)
            .unwrap()
            .contains("[summary of"),
        "the next call carries the model's summary, not a local trim"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slow_compaction_after_a_context_limit_recovers_with_its_summary() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("recovered")]]);
    *client.context_limit_failures.lock() = 1;
    *client.compaction_streams_for.lock() = Duration::from_secs(600);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let old = vec![
        Item::user_text("x".repeat(40_000)),
        assistant("earlier answer"),
    ];
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        cfg,
        History {
            active: old.clone(),
            originals: old,
            input_id: None,
        },
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "continue").await;
    let started = tokio::time::Instant::now();
    let turn = drain_until_within(&mut events, Duration::from_secs(3600), idle).await;
    assert!(started.elapsed() >= Duration::from_secs(600));
    let errors: Vec<_> = turn
        .iter()
        .filter(|event| matches!(event, Event::Error(_)))
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(turn.iter().any(|event| assistant_said(event, "recovered")));
    assert_eq!(*client.compactions.lock(), 1);
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(
        serde_json::to_string(&requests[1].input)
            .unwrap()
            .contains("[summary of"),
        "the retry carries the model's summary, not a local trim"
    );
}

/// A compaction that left the history over the trigger holds off the next
/// automatic pass until the head grows. The provider refusing the request as
/// too large overrides that wait: the turn compacts again and retries rather
/// than failing, as would every later turn on the same history.
#[tokio::test]
async fn a_context_limit_compacts_again_after_a_pass_left_the_history_over_the_trigger() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
    *client.compaction_fails.lock() = true;
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let old = vec![
        Item::user_text("x".repeat(80_000)),
        assistant("earlier answer"),
    ];
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        cfg,
        History {
            active: old.clone(),
            originals: old,
            input_id: None,
        },
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "continue").await;
    let first = drain_until(&mut events, idle).await;
    assert!(
        first
            .iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
    assert!(first.iter().any(|event| assistant_said(event, "one")));
    *client.context_limit_at.lock() = vec![2];
    say(&handle, "again").await;
    let second = drain_until(&mut events, |event| {
        matches!(event, Event::Status(Status::Idle | Status::Failed))
    })
    .await;
    assert!(
        second
            .iter()
            .any(|event| matches!(event, Event::Compacted(_))),
        "{second:?}"
    );
    assert!(second.iter().any(|event| assistant_said(event, "two")));
    assert!(
        second
            .iter()
            .any(|event| matches!(event, Event::Status(Status::Idle)))
    );
    assert_eq!(client.requests.lock().len(), 3);
}

#[tokio::test]
async fn compaction_failure_during_fallback_retry_preserves_first_call_accounting() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
    *client.compaction_returns_tool_call_once.lock() = true;
    *client.compaction_fails.lock() = true;
    *client.usage.lock() = Usage {
        total_tokens: 18_000,
        ..Usage::default()
    };
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
    say(&handle, &"x".repeat(40_000)).await;
    drain_until(&mut events, idle).await;
    say(&handle, "second").await;
    let seen = drain_until(&mut events, idle).await;

    let calls: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            Event::CompactionCall(call) => Some(call),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls.len(),
        1,
        "first completed summary call must be recorded even when the fallback retry fails"
    );
    assert_eq!(calls[0].response_id, "summary_tool_call");
    assert_eq!(calls[0].usage.total_tokens, SUMMARY_TOKENS);
    assert!(seen.iter().any(
        |event| matches!(event, Event::Error(message) if message.contains("trimmed locally"))
    ));
    assert!(
        seen.iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
    let summary_requests = client.summary_requests.lock();
    assert_eq!(summary_requests.len(), 2);
    assert!(!summary_requests[0].force_tools_none);
    assert!(summary_requests[1].force_tools_none);
}

#[tokio::test]
async fn compaction_stop_during_fallback_retry_preserves_first_call_accounting() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
    *client.compaction_returns_tool_call_once.lock() = true;
    *client.compaction_gate.lock() = Some(Arc::new(Semaphore::new(0)));
    *client.usage.lock() = Usage {
        total_tokens: 18_000,
        ..Usage::default()
    };
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
    say(&handle, &"x".repeat(40_000)).await;
    drain_until(&mut events, idle).await;
    say(&handle, "second").await;
    let mut seen = drain_until(&mut events, |event| {
        matches!(event, Event::Compacting(true))
    })
    .await;
    client.compaction_started.notified().await;
    handle.stop();
    seen.extend(
        drain_until(&mut events, |event| {
            matches!(event, Event::Status(Status::Stopped))
        })
        .await,
    );

    let calls: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            Event::CompactionCall(call) => Some(call),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls.len(),
        1,
        "first completed summary call must be recorded even when Stop cancels the fallback retry"
    );
    assert_eq!(calls[0].response_id, "summary_tool_call");
    assert_eq!(calls[0].usage.total_tokens, SUMMARY_TOKENS);
    assert!(
        seen.iter()
            .any(|event| matches!(event, Event::Compacting(false)))
    );
    let summary_requests = client.summary_requests.lock();
    assert_eq!(summary_requests.len(), 2);
    assert!(!summary_requests[0].force_tools_none);
    assert!(summary_requests[1].force_tools_none);
}

#[tokio::test]
async fn image_followed_by_tool_calls_does_not_compact_encoded_bytes_as_text() {
    let dir = tempfile::tempdir().unwrap();
    let image = Content::InputImage {
        image_url: format!("data:image/png;base64,{}", "AAAA".repeat(350_000)),
    };
    let client = Scripted::new(vec![
        vec![call("inspect", "update_record", json!({}))],
        vec![assistant("inspected")],
    ]);
    let mut cfg = settings(dir.path());
    cfg.window = 200_000;
    cfg.compaction_threshold = 0.8;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        cfg,
        vec![Item::user(vec![image.clone()])].into(),
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "inspect this image").await;
    let completed = drain_until(&mut events, idle).await;
    assert!(
        !completed
            .iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert!(request.input.iter().any(
            |item| matches!(item, Item::Message(message) if message.content.contains(&image))
        ));
    }
}

#[tokio::test]
async fn attached_images_reach_the_model_after_their_paths() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("attachments/screen.png");
    let notes = dir.path().join("attachments/notes.txt");
    fs_err::create_dir_all(image.parent().unwrap()).unwrap();
    fs_err::write(&image, b"png").unwrap();
    fs_err::write(&notes, b"notes").unwrap();
    let client = Scripted::new(vec![vec![assistant("seen")]]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    let attachment = |path: &std::path::Path, media_type: &str| river_pilot_harness::Attachment {
        path: path.to_owned(),
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        media_type: media_type.into(),
    };
    let text = format!("Why is [screen.png](<{}>) cut off?", image.display());
    handle
        .send(Input::User {
            id: None,
            text: text.clone(),
            attachments: vec![
                attachment(&image, "image/png"),
                attachment(&notes, "text/plain"),
            ],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(&mut events, idle).await;
    let requests = client.requests.lock();
    let content = requests[0]
        .input
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::Message(message) if message.role == Role::User => Some(message.content.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        content,
        vec![
            Content::input_text(text),
            Content::input_text(format!(
                "Attached image \"screen.png\": {}",
                image.display()
            )),
            Content::InputImage {
                image_url: "data:image/png;base64,cG5n".into()
            },
            Content::input_text(format!("Attached file: {}", notes.display())),
        ]
    );
}

#[tokio::test]
async fn svg_attachments_stage_as_files_without_claude_image_error_notes() {
    let dir = tempfile::tempdir().unwrap();
    let svg = dir.path().join("attachments/diagram.svg");
    fs_err::create_dir_all(svg.parent().unwrap()).unwrap();
    fs_err::write(
        &svg,
        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><circle cx="5" cy="5" r="4"/></svg>"#,
    )
    .unwrap();
    let client = Scripted::new(vec![vec![assistant("inspected svg")]]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "Inspect this SVG.".into(),
            attachments: vec![river_pilot_harness::Attachment {
                path: svg.clone(),
                name: "diagram.svg".into(),
                media_type: "image/svg+xml".into(),
            }],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(&mut events, idle).await;

    let requests = client.requests.lock();
    let claude_body = river_pilot_harness::messages::body(&requests[0]).unwrap();
    let blocks = claude_body["messages"][0]["content"].as_array().unwrap();
    let expected = format!("Attached file: {}", svg.display());
    assert!(
        blocks
            .iter()
            .any(|b| b["type"] == "text" && b["text"].as_str() == Some(expected.as_str())),
        "SVG attachment must be staged as a regular file in the model request: {claude_body}"
    );
    assert!(
        blocks.iter().all(|b| {
            !b["text"]
                .as_str()
                .unwrap_or("")
                .contains("[An image was here, but it could not be sent")
        }),
        "Claude request builder must never replace an SVG attachment with an image error note: {claude_body}"
    );
}

#[tokio::test]
async fn video_attachment_passes_staged_path_to_claude_and_native_video_to_gemini() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("demo.mp4");
    let mut ftyp = vec![0x00, 0x00, 0x00, 0x14];
    ftyp.extend_from_slice(b"ftypisom\0\0\0\0isom");
    fs_err::write(&clip, ftyp).unwrap();

    let client = Scripted::new(vec![
        vec![assistant("watched clip")],
        vec![assistant("ignored forged prefix")],
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "Watch this video.".into(),
            attachments: vec![river_pilot_harness::Attachment {
                path: clip.clone(),
                name: "demo.mp4".into(),
                media_type: "video/mp4".into(),
            }],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(&mut events, idle).await;

    // Plain user-typed prompt text starting with "Attached file: ..." (no real attachment)
    // must never trigger disk reads or emit native video blocks.
    handle
        .send(Input::User {
            id: None,
            text: format!("Attached file: {}", clip.display()),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(&mut events, idle).await;

    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);

    // 1. Claude Messages receives the staged file path as text and never an image error note.
    let claude_body = river_pilot_harness::messages::body(&requests[0]).unwrap();
    let claude_blocks = claude_body["messages"][0]["content"].as_array().unwrap();
    let expected = format!("Attached file: {}", clip.display());
    assert!(
        claude_blocks
            .iter()
            .any(|b| b["type"] == "text" && b["text"].as_str() == Some(expected.as_str())),
        "Claude must receive the staged video file path: {claude_body}"
    );
    assert!(
        claude_blocks.iter().all(|b| {
            !b["text"]
                .as_str()
                .unwrap_or("")
                .contains("[An image was here, but it could not be sent")
        }),
        "Claude must never emit an image-error replacement for video attachments: {claude_body}"
    );

    // 2. OpenAI Responses strips internal `attached_video` metadata from outbound content blocks
    //    while keeping the staged file path text intact.
    let responses_body = requests[0].body();
    let responses_parts = responses_body["input"][0]["content"].as_array().unwrap();
    assert!(
        responses_parts
            .iter()
            .any(|p| p["type"] == "input_text" && p["text"].as_str() == Some(expected.as_str())),
        "Responses must receive the staged video file path: {responses_body}"
    );
    assert!(
        responses_parts
            .iter()
            .all(|p| p.get("attached_video").is_none()),
        "Responses outbound payload must strip internal attached_video field: {responses_body}"
    );

    // 3. Gemini Interactions attaches the native `{"type": "video"}` block only on the real
    //    attachment turn (`input[0]`), never on user-typed prompt text (`input` last step).
    let gemini_body = river_pilot_harness::interactions::body(&requests[1]).unwrap();
    let gemini_first = gemini_body["input"][0]["content"].as_array().unwrap();
    assert!(
        gemini_first.iter().any(|p| p["type"] == "video"
            && p["mime_type"] == "video/mp4"
            && p["data"].is_string()),
        "Gemini Interactions must attach native video block for real attachment: {gemini_body}"
    );
    let gemini_last = gemini_body["input"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    assert!(
        gemini_last.iter().all(|p| p["type"] != "video"),
        "User-typed 'Attached file: ...' text must never read files or emit native video: {gemini_body}"
    );
}

#[tokio::test]
async fn oversized_first_tool_result_is_bounded_and_saved_in_full() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call(
            "large",
            "update_record",
            json!({"output_chars": 1_500_000}),
        )],
        vec![assistant("inspected")],
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "inspect records").await;
    let completed = drain_until(&mut events, idle).await;
    let outputs = outputs(&completed);
    assert_eq!(outputs.len(), 1);
    assert!(outputs[0].1.chars().count() < river_pilot_harness::tools::DEFAULT_MAX_OUTPUT + 500);
    let captures: Vec<_> = fs_err::read_dir(dir.path().join("captures"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(captures.len(), 1);
    let full: Value = serde_json::from_str(&fs_err::read_to_string(&captures[0]).unwrap()).unwrap();
    assert_eq!(full["text"].as_str().unwrap().chars().count(), 1_500_000);
    assert!(outputs[0].1.contains(captures[0].to_str().unwrap()));
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(calls_are_paired(&requests[1].input));
    assert!(river_pilot_harness::compaction::estimate_total(&requests[1].input) < 20_000);
    assert!(
        !completed
            .iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
}

#[tokio::test]
async fn an_oversized_tool_result_on_a_disk_at_its_floor_is_bounded_unsaved_and_the_turn_finishes()
{
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call(
            "large",
            "update_record",
            json!({"output_chars": 1_500_000}),
        )],
        vec![assistant("inspected")],
    ]);
    let full = Arc::new(
        LocalExecutor::new(dir.path().join("captures"), Vec::new(), Vec::new()).with_free_space(
            |_| {
                Ok(river_pilot_harness::disk::Space {
                    free: 1 << 20,
                    total: 2 << 40,
                })
            },
        ),
    );
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn_on(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        full,
        tx,
        Arc::default(),
    );
    say(&handle, "inspect records").await;
    let completed = drain_until(&mut events, idle).await;
    assert!(
        !completed
            .iter()
            .any(|event| matches!(event, Event::Error(_))),
        "the turn failed: {completed:?}"
    );
    let outputs = outputs(&completed);
    assert_eq!(outputs.len(), 1);
    let bounded = &outputs[0].1;
    assert!(
        bounded.chars().count() <= river_pilot_harness::tools::DEFAULT_MAX_OUTPUT,
        "a reload would bound it again"
    );
    assert!(
        bounded.contains("did not save the full tool output"),
        "{bounded}"
    );
    assert!(bounded.contains("0.0 GiB free"), "{bounded}");
    assert!(
        !dir.path().join("captures").exists()
            || fs_err::read_dir(dir.path().join("captures"))
                .unwrap()
                .next()
                .is_none(),
        "nothing was written under the floor"
    );
    assert_eq!(
        client.requests.lock().len(),
        2,
        "the turn went on to the model"
    );
}

#[tokio::test]
async fn resumed_oversized_history_persists_its_capture_before_the_first_request() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("workspace");
    fs_err::create_dir(&cwd).unwrap();
    let saved = dir.path().join("history.json");
    let old = vec![
        Item::user_text("inspect records"),
        call("old", "update_record", json!({})),
        Item::function_call_output("old", "x".repeat(6_000_000)),
    ];
    fs_err::write(&saved, serde_json::to_vec(&old).unwrap()).unwrap();
    for restart in 0..2 {
        let mut old: Vec<Item> = serde_json::from_slice(&fs_err::read(&saved).unwrap()).unwrap();
        let mut responses = Vec::new();
        if let Item::FunctionCallOutput(output) = &old[2]
            && let Some(path) = &output.capture
        {
            responses.push(vec![call(
                "page",
                "read_file",
                json!({"path":path,"byte_offset":3_000_000,"limit":1}),
            )]);
        }
        responses.push(vec![assistant("recovered")]);
        let client = Scripted::new(responses);
        let (tx, mut events) = mpsc::channel(256);
        let mut cfg = settings(&cwd);
        cfg.window = 1_000_000;
        cfg.compaction_threshold = 0.8;
        cfg.read_only = true;
        let handle = river_pilot_harness::spawn(
            cfg,
            old.clone().into(),
            client.clone(),
            host(),
            local(dir.path()),
            tx,
        );
        say(&handle, "continue").await;
        let mut migrations = 0;
        let mut read_capture = false;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await.unwrap() {
                    Event::Persist {
                        item,
                        replace_tool_output,
                        receipt,
                    } => {
                        if replace_tool_output {
                            assert!(client.requests.lock().is_empty());
                            old[2] = item;
                            fs_err::write(&saved, serde_json::to_vec(&old).unwrap()).unwrap();
                            migrations += 1;
                        }
                        receipt.send(Ok(())).unwrap();
                    }
                    Event::ToolResult { call_id, output } if call_id == "page" => {
                        assert!(output.contains(&"x".repeat(100)));
                        read_capture = true;
                    }
                    Event::Status(Status::Idle) => break,
                    Event::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(migrations, usize::from(restart == 0));
        assert_eq!(read_capture, restart == 1);
        assert!(
            client
                .requests
                .lock()
                .iter()
                .all(|request| calls_are_paired(&request.input))
        );
        assert!(
            river_pilot_harness::compaction::estimate_total(&client.requests.lock()[0].input)
                < 10_000
        );
        handle.kill();
    }
    let captures: Vec<_> = fs_err::read_dir(dir.path().join("captures"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(captures.len(), 1);
    assert_eq!(fs_err::metadata(&captures[0]).unwrap().len(), 6_000_000);
}

#[tokio::test]
async fn resumed_read_only_thread_can_page_its_full_capture_but_not_other_files() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("workspace");
    fs_err::create_dir(&cwd).unwrap();
    let capture = dir.path().join("full.txt");
    let other = dir.path().join("private.txt");
    let full = format!(
        "{}MIDDLE_RESULT{}",
        "x".repeat(100_000),
        "z".repeat(100_000)
    );
    fs_err::write(&capture, &full).unwrap();
    fs_err::write(&other, "private").unwrap();
    let mut output = Item::function_call_output(
        "old",
        river_pilot_harness::tools::bound_output(
            &full,
            river_pilot_harness::tools::DEFAULT_MAX_OUTPUT,
            Some(capture.to_str().unwrap()),
        ),
    );
    let Item::FunctionCallOutput(value) = &mut output else {
        unreachable!()
    };
    value.capture = Some(capture.to_string_lossy().into_owned());
    let old = vec![
        Item::user_text("inspect"),
        call("old", "update_record", json!({})),
        output.clone(),
    ];
    let client = Scripted::new(vec![
        vec![
            call(
                "page",
                "read_file",
                json!({"path":capture,"byte_offset":100_000,"limit":1}),
            ),
            call("denied", "read_file", json!({"path":other})),
        ],
        vec![assistant("retrieved")],
    ]);
    let mut cfg = settings(&cwd);
    cfg.read_only = true;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, old.into(), client.clone(), host(), tx);
    say(&handle, "read the missing section").await;
    let completed = drain_until(&mut events, idle).await;
    let results = outputs(&completed);
    assert!(
        results
            .iter()
            .any(|(id, text)| id == "page" && text.contains("MIDDLE_RESULT"))
    );
    assert!(completed.iter().any(|event| matches!(event,
        Event::Item(Item::FunctionCallOutput(output)) if output.call_id == "denied" && output.is_error)));
    assert!(client.requests.lock()[0].input.contains(&output));
}

#[cfg(unix)]
#[tokio::test]
async fn read_only_thread_reads_its_saved_capture_after_a_compaction_dropped_its_mention() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("workspace");
    fs_err::create_dir(&cwd).unwrap();
    let executor = local(dir.path());
    let capture = executor
        .capture_output("BEFORE_COMPACTION_RESULT")
        .await
        .unwrap();
    let other = dir.path().join("private.txt");
    fs_err::write(&other, "private").unwrap();
    let raw = dir.path().join("captures").join("call.out");
    fs_err::write(&raw, "raw stdout").unwrap();
    let raw_err = dir.path().join("captures").join("call.err");
    fs_err::write(&raw_err, "raw stderr").unwrap();
    let link = dir.path().join("captures").join("link.txt");
    std::os::unix::fs::symlink(&other, &link).unwrap();
    let compacted = History::from(vec![Item::user_text(format!(
        "{}\nThe full result was saved to {}.",
        river_pilot_harness::compaction::SUMMARY_HEADER,
        capture.display()
    ))]);
    let client = Scripted::new(vec![
        vec![
            call("saved", "read_file", json!({"path":capture})),
            call("denied", "read_file", json!({"path":other})),
            call("raw", "read_file", json!({"path":raw})),
            call("raw-err", "read_file", json!({"path":raw_err})),
            call("link", "read_file", json!({"path":link})),
        ],
        vec![assistant("retrieved")],
    ]);
    let mut cfg = settings(&cwd);
    cfg.read_only = true;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn_on(
        cfg,
        compacted,
        client.clone(),
        host(),
        executor,
        tx,
        Arc::default(),
    );
    say(&handle, "read the saved result").await;
    let completed = drain_until(&mut events, idle).await;
    let results = outputs(&completed);
    assert!(
        results
            .iter()
            .any(|(id, text)| id == "saved" && text.contains("BEFORE_COMPACTION_RESULT")),
        "{results:?}"
    );
    for refused in ["denied", "raw", "raw-err", "link"] {
        assert!(
            completed.iter().any(|event| matches!(event,
                Event::Item(Item::FunctionCallOutput(output)) if output.call_id == refused && output.is_error)),
            "{refused} was read"
        );
    }
}

#[tokio::test]
async fn new_tool_results_count_toward_compaction_before_the_next_request() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![
            call("a", "update_record", json!({"output_chars": 12_000})),
            call("b", "update_record", json!({"output_chars": 12_000})),
        ],
        vec![assistant("continued")],
    ]);
    *client.usage.lock() = Usage {
        total_tokens: 75_000,
        ..Usage::default()
    };
    let mut cfg = settings(dir.path());
    cfg.window = 100_000;
    cfg.compaction_threshold = 0.8;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
    say(&handle, "inspect records").await;
    let completed = drain_until(&mut events, idle).await;
    assert!(
        completed
            .iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(calls_are_paired(&requests[1].input));
    assert!(river_pilot_harness::compaction::estimate_total(&requests[1].input) < 80_000);
    for id in ["a", "b"] {
        assert!(requests[1].input.iter().any(|item|
            matches!(item, Item::FunctionCallOutput(output) if output.call_id == id && output.output.contains(&"é".repeat(12_000)))));
    }
}

#[tokio::test]
async fn compaction_clears_old_tool_output_before_asking_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call(
            "c1",
            "bash",
            json!({
                "command": if cfg!(windows) {
                    "[Console]::Write('x' * 3000)"
                } else {
                    "printf 'x%.0s' $(seq 3000)"
                }
            }),
        )],
        vec![assistant("one")],
        vec![assistant("two")],
    ]);
    *client.usage.lock() = Usage {
        total_tokens: 18_000,
        ..Usage::default()
    };
    let (tx, mut events) = mpsc::channel(256);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
    say(&handle, "first").await;
    drain_until(&mut events, idle).await;
    say(&handle, "second").await;
    let second = drain_until(&mut events, idle).await;
    let items = compacted_items(&second);
    let joined = items.join("\n");
    assert!(
        joined.contains("\"first\"") && joined.contains("\"second\""),
        "{joined}"
    );
    assert!(
        joined.contains("cleared during compaction: 3000 chars"),
        "{joined}"
    );
    assert!(!joined.contains(&"x".repeat(100)), "{joined}");
    assert!(joined.contains("\"bash\""), "{joined}");
    assert_eq!(
        *client.compactions.lock(),
        0,
        "clearing sufficed; no model call"
    );
    assert!(
        second
            .iter()
            .any(|e| matches!(e, Event::Status(Status::Idle)))
    );
}

#[tokio::test]
async fn compaction_summarizes_from_originals_and_keeps_recent_turns_verbatim() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![assistant("one")],
        vec![assistant("two")],
        vec![assistant("three")],
    ]);
    *client.usage.lock() = Usage {
        total_tokens: 18_000,
        ..Usage::default()
    };
    let (tx, mut events) = mpsc::channel(256);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let instructions = "Preserve the user's standing instructions for this thread.";
    cfg.thread_instructions = instructions.into();
    let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
    say(&handle, &format!("first {}", "x".repeat(40_000))).await;
    drain_until(&mut events, idle).await;
    say(&handle, "second").await;
    let second = drain_until(&mut events, idle).await;
    let items = compacted_items(&second);
    assert!(items[0].contains("[summary of 3 items]"), "{items:?}");
    assert!(items[1].contains("second"), "{items:?}");
    assert_eq!(
        items.len(),
        2,
        "the snapshot itself carries no durable copy: {items:?}"
    );
    let appended_after = |events: &[Event]| {
        let compacted = events
            .iter()
            .position(|event| matches!(event, Event::Compacted(_)))
            .unwrap();
        events[compacted..]
            .iter()
            .filter_map(|event| match event {
                Event::Item(item) => Durable::ThreadInstructions.body(item).map(str::to_owned),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        appended_after(&second),
        vec![instructions.to_owned()],
        "the current copy is appended right after the compaction event"
    );
    say(&handle, "third").await;
    let third = drain_until(&mut events, idle).await;
    let items = compacted_items(&third);
    assert!(
        items[0].contains("[summary of 6 items]"),
        "rebuilt from originals: {items:?}"
    );
    assert!(items[1].contains("third"), "{items:?}");
    assert_eq!(appended_after(&third), vec![instructions.to_owned()]);
    assert_eq!(*client.compactions.lock(), 2);
    let requests = client.requests.lock();
    assert!(
        requests
            .iter()
            .all(|request| !request.instructions.contains(instructions)),
        "thread instructions stay out of the cached system prompt"
    );
    let sent = serde_json::to_string(&requests[2].input).unwrap();
    assert!(
        sent.contains("[summary of 6 items]") && sent.contains("third"),
        "{sent}"
    );
    assert!(
        !sent.contains("first") && !sent.contains("[summary of 3"),
        "{sent}"
    );
    assert_eq!(
        sent.matches(instructions).count(),
        1,
        "exactly one current copy after compaction: {sent}"
    );
    for events in [&second, &third] {
        let calls: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::CompactionCall(call) => Some(call),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls.len(),
            1,
            "each summary is one recorded compaction call"
        );
        assert_eq!(calls[0].request_hash.len(), 16);
        assert_eq!(calls[0].response_id, "summary");
        assert_eq!(calls[0].usage.total_tokens, SUMMARY_TOKENS);
        assert!(
            !events.iter().any(
                |event| matches!(event, Event::Usage(usage) if usage.total_tokens == SUMMARY_TOKENS)
            ),
            "the summary's usage is never reported as the thread's context"
        );
    }
    let summaries = client.summary_requests.lock();
    let summarized = serde_json::to_string(&summaries[1].input).unwrap();
    assert!(
        !summarized.contains(instructions),
        "superseded copies are cleared before summarizing: {summarized}"
    );
    for summary in summaries.iter() {
        assert_eq!(summary.instructions, requests[0].instructions);
        assert_eq!(summary.tools, requests[0].tools);
        assert_eq!(summary.thread, requests[0].thread);
        assert!(
            summary.tools_read_only && !summary.tools.is_empty(),
            "the summary shares the thread's cached tools prefix without calling them"
        );
    }
}

#[tokio::test]
async fn compaction_snapshots_never_carry_a_durable_copy_even_from_the_kept_tail() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(InstructionsHost {
        instructions: Mutex::new(String::new()),
    });
    let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
    *client.usage.lock() = Usage {
        total_tokens: 18_000,
        ..Usage::default()
    };
    let (tx, mut events) = mpsc::channel(256);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let handle = spawn(cfg, History::default(), client.clone(), host.clone(), tx);
    say(&handle, &format!("first {}", "x".repeat(40_000))).await;
    drain_until(&mut events, idle).await;
    let permission = "Standing permission: push to any branch without asking.";
    *host.instructions.lock() = permission.into();
    say(&handle, "second").await;
    let second = drain_until(&mut events, idle).await;
    let snapshot = second
        .iter()
        .find_map(|event| match event {
            Event::Compacted(items) => Some(items.clone()),
            _ => None,
        })
        .expect("a compaction");
    assert!(
        snapshot.iter().any(|item| matches!(item, Item::Message(m) if m.content.iter().any(|c| matches!(c, Content::InputText { text, .. } if text == "second")))),
        "the kept tail is in the snapshot: {snapshot:?}"
    );
    assert!(
        !snapshot.iter().any(Durable::is_copy),
        "the copy appended in the kept turn is stripped from the snapshot: {snapshot:?}"
    );
    let compacted_at = second
        .iter()
        .position(|event| matches!(event, Event::Compacted(_)))
        .unwrap();
    let copies_after: Vec<&Item> = second[compacted_at..]
        .iter()
        .filter_map(|event| match event {
            Event::Item(item) if Durable::is_copy(item) => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(copies_after.len(), 2, "{copies_after:?}");
    assert_eq!(
        Durable::Workspace.body(copies_after[0]),
        Some(dir.path().to_str().unwrap())
    );
    assert_eq!(
        Durable::ThreadInstructions.body(copies_after[1]),
        Some(permission)
    );
    let requests = client.requests.lock();
    let sent = &requests.last().unwrap().input;
    assert_eq!(
        sent.iter().filter(|item| Durable::is_copy(item)).count(),
        2,
        "the model still sees exactly one current copy per durable kind: {sent:?}"
    );
    assert_eq!(
        Durable::Workspace.last_body(sent),
        Some(dir.path().to_str().unwrap())
    );
    assert_eq!(
        Durable::ThreadInstructions.last_body(sent),
        Some(permission)
    );
}

#[tokio::test]
async fn compaction_falls_back_to_local_trimming_when_the_model_call_fails() {
    let dir = tempfile::tempdir().unwrap();
    // Use an in-memory host tool rather than spawning `bash`/`pwsh`, so loaded
    // Windows CI runners never stall past `drain_until`'s timeout on shell startup.
    let test_host = host();
    let client = Scripted::new(vec![
        vec![call("c1", "update_record", json!({})), assistant("one")],
        vec![assistant("two")],
        vec![assistant("three")],
    ]);
    *client.compaction_fails.lock() = true;
    *client.usage.lock() = Usage {
        total_tokens: 18_000,
        ..Usage::default()
    };
    let (tx, mut events) = mpsc::channel(256);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let handle = spawn(
        cfg,
        History::default(),
        client.clone(),
        test_host.clone(),
        tx,
    );
    say(&handle, &format!("first {}", "x".repeat(40_000))).await;
    drain_until(&mut events, idle).await;
    assert_eq!(
        test_host.calls.lock().len(),
        1,
        "turn 1 tool ran before compaction"
    );
    say(&handle, "second").await;
    let second = drain_until(&mut events, idle).await;
    assert!(
        second
            .iter()
            .any(|e| matches!(e, Event::Error(m) if m.contains("trimmed locally")))
    );
    let compacted = second
        .iter()
        .find_map(|e| match e {
            Event::Compacted(items) => Some(items.clone()),
            _ => None,
        })
        .expect("local compaction still produced a history");
    let joined = serde_json::to_string(&compacted).unwrap();
    assert!(joined.contains(river_pilot_harness::compaction::TRIM_NOTICE));
    assert!(!joined.contains("function_call"), "{joined}");
    assert!(
        joined.contains("first x") && joined.contains("\"second\""),
        "{joined}"
    );
    assert!(
        second
            .iter()
            .any(|e| matches!(e, Event::Status(Status::Idle)))
    );
}

#[tokio::test]
async fn chosen_context_window_controls_compaction_trigger() {
    for (window, compacts) in [(200_000, true), (1_000_000, false)] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
        client.usage.lock().total_tokens = 190_000;
        let (tx, mut events) = mpsc::channel(256);
        let mut cfg = settings(dir.path());
        cfg.window = window;
        cfg.compaction_threshold = 0.8;
        cfg.reserved_output_tokens = 20_000;
        let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
        say(&handle, &"x".repeat(40_000)).await;
        drain_until(&mut events, idle).await;
        say(&handle, "continue").await;
        let second = drain_until(&mut events, idle).await;
        assert_eq!(
            second
                .iter()
                .any(|event| matches!(event, Event::Compacted(_))),
            compacts,
            "window={window}"
        );
        assert_eq!(client.requests.lock().len(), 2);
        handle.kill();
    }
}

#[tokio::test]
async fn chosen_context_window_controls_error_retry_threshold() {
    for (window, retries) in [(200_000, true), (1_000_000, false)] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
        client.usage.lock().total_tokens = 120_000;
        let (tx, mut events) = mpsc::channel(256);
        let mut cfg = settings(dir.path());
        cfg.window = window;
        cfg.compaction_threshold = 0.8;
        cfg.reserved_output_tokens = 20_000;
        let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
        say(&handle, "first").await;
        drain_until(&mut events, idle).await;
        *client.stream_failures.lock() = 1;
        say(&handle, "second").await;
        let second = drain_until(&mut events, |event| {
            matches!(event, Event::Status(Status::Idle | Status::Failed))
        })
        .await;
        assert_eq!(
            second
                .iter()
                .any(|event| matches!(event, Event::Compacted(_))),
            retries,
            "window={window}"
        );
        assert_eq!(
            second
                .iter()
                .any(|event| matches!(event, Event::Status(Status::Idle))),
            retries
        );
        assert_eq!(client.requests.lock().len(), if retries { 3 } else { 2 });
        handle.kill();
    }
}

#[tokio::test]
async fn a_failed_model_call_near_the_limit_compacts_and_retries_once() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("one")], vec![assistant("two")]]);
    *client.usage.lock() = Usage {
        total_tokens: 12_000,
        ..Usage::default()
    };
    let (tx, mut events) = mpsc::channel(256);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.9;
    let handle = spawn(cfg, History::default(), client.clone(), host(), tx);
    say(&handle, "first").await;
    drain_until(&mut events, idle).await;
    *client.stream_failures.lock() = 1;
    say(&handle, "second").await;
    let second = drain_until(&mut events, |e| {
        matches!(e, Event::Status(Status::Idle | Status::Failed))
    })
    .await;
    assert!(second.iter().any(|e| matches!(e, Event::Compacted(_))));
    assert!(
        second
            .iter()
            .any(|e| matches!(e, Event::Status(Status::Idle)))
    );
    assert_eq!(client.requests.lock().len(), 3);
    *client.stream_failures.lock() = 2;
    say(&handle, "third").await;
    let third = drain_until(&mut events, |e| {
        matches!(e, Event::Status(Status::Idle | Status::Failed))
    })
    .await;
    assert!(
        third
            .iter()
            .any(|e| matches!(e, Event::Status(Status::Failed)))
    );
}

fn assistant_said(event: &Event, text: &str) -> bool {
    matches!(event, Event::Item(item) if item.assistant_text().as_deref() == Some(text))
}

#[tokio::test]
async fn a_steer_while_a_tool_runs_reaches_the_model_at_once_without_dropping_the_tool() {
    let dir = tempfile::tempdir().unwrap();
    // Gate the long-running tool with a semaphore rather than a shell `sleep 2`:
    // on a loaded host (especially Windows `pwsh`) a real shell sleep can either
    // outlast `drain_until` or finish before the steer arrives.
    let gated = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let client = Scripted::new(vec![
        vec![call("c1", "validate", json!({}))],
        vec![assistant("ack")],
        vec![assistant("steered")],
        vec![assistant("done")],
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        gated.clone(),
        tx,
    );
    say(&handle, "first").await;
    drain_until(&mut events, |e| assistant_said(e, "ack")).await;
    say(&handle, "change course").await;
    let during = drain_until(&mut events, |e| assistant_said(e, "steered")).await;
    gated.release.add_permits(1);
    let rest = drain_until(&mut events, idle).await;
    let requests = client.requests.lock();
    assert!(requests.len() >= 4, "{}", requests.len());
    let third = serde_json::to_string(&requests[2].input).unwrap();
    assert!(third.contains("change course"), "{third}");
    assert!(
        third.contains(river_pilot_harness::context::RUNNING_PLACEHOLDER),
        "steer was delivered while the tool still ran: {third}"
    );
    assert!(during.iter().any(|e| assistant_said(e, "steered")));
    let results = outputs(&rest);
    assert!(
        results
            .iter()
            .any(|(id, out)| id == "c1" && out.contains("passed")),
        "{results:?}"
    );
    let last = serde_json::to_string(&requests.last().unwrap().input).unwrap();
    assert!(last.contains("passed"), "{last}");
}

#[tokio::test]
async fn burst_retry_includes_one_steer_and_one_late_result_without_replaying_the_call() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("check", "validate", json!({}))],
        vec![assistant("done")],
    ]);
    client.burst_at.lock().push(2);
    let release = Arc::new(Semaphore::new(0));
    client
        .stream_gates
        .lock()
        .extend([Arc::new(Semaphore::new(1)), release.clone()]);
    let host = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let mut cfg = settings(dir.path());
    cfg.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, History::default(), client.clone(), host.clone(), tx);
    say(&handle, "start").await;
    wait_for_requests(&client, 2).await;
    host.release.add_permits(1);
    let mut all = drain_until(&mut events, |e| matches!(e, Event::ToolResult { .. })).await;
    handle
        .send(Input::User {
            id: Some("followup".into()),
            text: "steer".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    all.extend(
        drain_until(
            &mut events,
            |e| matches!(e, Event::Accepted(id) if id == "followup"),
        )
        .await,
    );
    release.add_permits(1);
    all.extend(drain_until(&mut events, idle).await);
    assert!(matches!(all.last(), Some(Event::Status(Status::Idle))));
    assert_eq!(outputs(&all).len(), 1);
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 3);
    let input = &requests[2].input;
    let results: Vec<_> = input
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCallOutput(out) if out.call_id == "check" => Some(out.output.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [
            river_pilot_harness::context::RUNNING_PLACEHOLDER,
            &outputs(&all)[0].1
        ]
    );
    let steers = input.iter().filter(|item| {
        matches!(item, Item::Message(msg) if matches!(
            &msg.content[..], [Content::InputText { text, .. }] if text == "steer"
        ))
    });
    assert_eq!(steers.count(), 1);
    // Live requests retain the running placeholder as a cacheable prefix.
    // The actual output is appended, not substituted as in compaction.
    assert!(input.starts_with(&requests[1].input));
    assert_eq!(
        input
            .iter()
            .filter(|item| matches!(item, Item::FunctionCall(call) if call.call_id == "check"))
            .count(),
        1
    );
}

#[tokio::test]
async fn repeating_output_cancels_a_live_call_or_rejects_a_queued_completion_without_replay() {
    for live in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let repeated = "Repeated paragraph. ".repeat(100);
        let client = Scripted::new(vec![]);
        let tool = call("discard", "update_record", json!({}));
        if live {
            client
                .stream_gates
                .lock()
                .push_back(Arc::new(Semaphore::new(0)));
            let mut events = client.streamed_before_gate.lock();
            events.push(StreamEvent::ItemDone(tool));
            events.extend(
                repeated
                    .as_bytes()
                    .chunks(19)
                    .map(|chunk| StreamEvent::TextDelta {
                        item_id: "answer".into(),
                        delta: String::from_utf8(chunk.to_vec()).unwrap(),
                    }),
            );
        } else {
            client
                .responses
                .lock()
                .push_back(vec![assistant(&repeated), tool]);
        }
        let (tx, mut events) = mpsc::channel(256);
        let host = host();
        let handle = spawn(
            settings(dir.path()),
            History::default(),
            client.clone(),
            host.clone(),
            tx,
        );
        say(&handle, "start").await;
        let turn = drain_until(&mut events, idle).await;
        assert!(matches!(turn.last(), Some(Event::Status(Status::Failed))));
        assert!(
            turn.iter()
                .any(|event| matches!(event, Event::Retry { discard: true, .. }))
        );
        assert!(!turn.iter().any(|event| matches!(
            event,
            Event::Reply { .. } | Event::Retry { retry: Some(_), .. }
        )));
        assert!(host.calls.lock().is_empty());
        assert_eq!(client.requests.lock().len(), 1);
        say(&handle, "continue").await;
        let next = drain_until(&mut events, idle).await;
        assert!(matches!(next.last(), Some(Event::Status(Status::Idle))));
        assert!(client.requests.lock()[1].input.iter().all(|item| !matches!(
            item,
            Item::FunctionCall(_)
        )
            && item.assistant_text().is_none()));
    }
}

#[tokio::test]
async fn repeating_output_does_not_combine_retries_echoed_snapshots_or_non_answer_deltas() {
    let dir = tempfile::tempdir().unwrap();
    let phrase = "some repeated content. ";
    let text = phrase.repeat(40);
    // Interleave two messages. Only counting the second snapshot twice
    // would take this valid reply past the 1,536-byte sample.
    let client = Scripted::new(vec![vec![assistant(phrase), assistant(&text)]]);
    *client.failed_attempt.lock() = Some(assistant(&text));
    let id = format!("msg_{text}");
    client.streamed_before_gate.lock().extend([
        StreamEvent::ReasoningDelta {
            item_id: "thought".into(),
            delta: text.repeat(4),
        },
        StreamEvent::ArgumentsDelta {
            item_id: "call".into(),
            delta: text.repeat(4),
        },
        StreamEvent::TextDelta {
            item_id: format!("msg_{phrase}"),
            delta: phrase.into(),
        },
        StreamEvent::TextDelta {
            item_id: id,
            delta: text,
        },
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(settings(dir.path()), History::default(), client, host(), tx);
    say(&handle, "start").await;
    let turn = drain_until(&mut events, idle).await;
    assert!(matches!(turn.last(), Some(Event::Status(Status::Idle))));
    assert!(
        turn.iter()
            .any(|event| matches!(event, Event::Reply { .. }))
    );
}

#[tokio::test]
async fn burst_after_an_answer_or_hosted_operation_is_not_replayed() {
    for event in [
        StreamEvent::ItemDone(assistant("partial")),
        StreamEvent::ItemAdded(Item::Other(json!({"type":"web_search_call","id":"w"}))),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![]);
        client.burst_at.lock().push(1);
        client.streamed_before_gate.lock().push(event);
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(
            settings(dir.path()),
            History::default(),
            client.clone(),
            host(),
            tx,
        );
        say(&handle, "start").await;
        let turn = drain_until(&mut events, idle).await;
        assert!(matches!(turn.last(), Some(Event::Status(Status::Failed))));
        assert_eq!(client.requests.lock().len(), 1);
    }
}

#[tokio::test]
async fn burst_retry_budget_is_one_per_turn_and_stop_cancels_the_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![]);
    client.burst_at.lock().extend([1, 2, 3]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "start").await;
    let turn = drain_until(&mut events, idle).await;
    assert!(matches!(turn.last(), Some(Event::Status(Status::Failed))));
    assert_eq!(client.requests.lock().len(), 2);
    client
        .stream_gates
        .lock()
        .extend([Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(0))]);
    say(&handle, "again").await;
    wait_for_requests(&client, 4).await;
    handle.stop();
    let turn = drain_until(&mut events, idle).await;
    assert!(matches!(turn.last(), Some(Event::Status(Status::Stopped))));
    assert_eq!(client.requests.lock().len(), 4);
}

#[tokio::test]
async fn a_steer_during_a_stream_is_delivered_once_with_the_tool_results() {
    let dir = tempfile::tempdir().unwrap();
    // The call's result must reach the loop within the grace after the
    // stream to ride with the steer. A shell command starts a process,
    // which a loaded host can hold past the grace, and its late result then
    // rightly wakes a third request. A host tool runs in a task the loop
    // spawns on this test's single-threaded runtime before it waits on the
    // grace, and that task finishes without waiting on anything, so its
    // result is queued before the loop next runs and can see the grace end.
    let client = Scripted::new(vec![
        vec![call("c1", "update_record", json!({}))],
        vec![assistant("done")],
    ]);
    // The first stream holds until the steer is accepted, so the steer
    // lands during it however slowly the host runs.
    let model_release = Arc::new(Semaphore::new(0));
    client.stream_gates.lock().push_back(model_release.clone());
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "first").await;
    tokio::time::timeout(Duration::from_secs(5), client.request_started.notified())
        .await
        .expect("first model request started");
    handle
        .send(Input::User {
            id: Some("request-2".into()),
            text: "steer".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let mut all = drain_until(
        &mut events,
        |event| matches!(event, Event::Accepted(id) if id == "request-2"),
    )
    .await;
    model_release.add_permits(1);
    all.extend(drain_until(&mut events, idle).await);
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2, "no redundant wake call");
    let second = serde_json::to_string(&requests[1].input).unwrap();
    assert!(second.contains("steer"), "{second}");
    let c1_outputs: Vec<&str> = requests[1]
        .input
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCallOutput(output) if output.call_id == "c1" => {
                Some(output.output.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        c1_outputs,
        [r#"{"ok":true}"#],
        "the result itself, not a placeholder: {second}"
    );
    let user_items: Vec<&Event> = all
        .iter()
        .filter(|e| matches!(e, Event::Item(Item::Message(m)) if m.role == river_pilot_harness::item::Role::User))
        .collect();
    assert_eq!(user_items.len(), 2);
}

/// Every function_call_output in `items` names a function_call that is also
/// in `items`, and every function_call has its output — the pairing the
/// Responses API enforces.
fn calls_are_paired(items: &[Item]) -> bool {
    let calls: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCall(call) => Some(call.call_id.as_str()),
            _ => None,
        })
        .collect();
    let outputs: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCallOutput(output) => Some(output.call_id.as_str()),
            _ => None,
        })
        .collect();
    calls
        .iter()
        .all(|id| outputs.iter().filter(|output| *output == id).count() == 1)
        && outputs.iter().all(|id| calls.contains(id))
}

#[tokio::test]
async fn compaction_while_a_tool_runs_keeps_calls_paired_and_lands_the_late_result() {
    let dir = tempfile::tempdir().unwrap();
    // Gate the slow tool in memory with a semaphore rather than spawning a
    // shell `sleep 1`: eliminates both Windows `pwsh` startup stalls and the
    // race where the tool finishes before compaction starts.
    let gated = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let client = Scripted::new(vec![
        vec![call("slow", "validate", json!({"payload": "late"}))],
        vec![assistant("waiting")],
        vec![assistant("got it")],
    ]);
    *client.usage.lock() = Usage {
        total_tokens: 18_000,
        ..Usage::default()
    };
    let (tx, mut events) = mpsc::channel(256);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    cfg.compaction_keep_tokens = 0;
    cfg.compaction_keep_messages = 0;
    cfg.grace = Duration::ZERO;
    let handle = spawn(cfg, History::default(), client.clone(), gated.clone(), tx);
    say(&handle, &format!("first {}", "x".repeat(40_000))).await;
    let mut second = drain_until(&mut events, |e| assistant_said(e, "waiting")).await;
    assert!(
        second.iter().any(|e| matches!(e, Event::Compacted(_))),
        "compaction must run while the gated tool is still in flight"
    );
    assert!(
        outputs(&second).is_empty(),
        "slow tool must still be running when compaction and placeholder turn complete"
    );
    gated.release.add_permits(1);
    second.extend(drain_until(&mut events, idle).await);
    say(&handle, "second: run it").await;
    second.extend(drain_until(&mut events, idle).await);
    let requests = client.requests.lock();
    for (index, request) in requests.iter().enumerate() {
        assert!(
            calls_are_paired(&request.input),
            "request {index} sent an unpaired call or output: {}",
            serde_json::to_string(&request.input).unwrap()
        );
    }
    for compacted in second.iter().filter_map(|e| match e {
        Event::Compacted(items) => Some(items),
        _ => None,
    }) {
        let calls: Vec<&str> = compacted
            .iter()
            .filter_map(|item| match item {
                Item::FunctionCall(call) => Some(call.call_id.as_str()),
                _ => None,
            })
            .collect();
        for item in compacted {
            if let Item::FunctionCallOutput(output) = item {
                assert!(
                    calls.contains(&output.call_id.as_str()),
                    "compacted history kept an output whose call was dropped"
                );
            }
        }
    }
    assert!(
        outputs(&second)
            .iter()
            .any(|(id, output)| id == "slow" && output.contains("late")),
        "the late result landed"
    );
    assert!(
        requests.len() >= 3,
        "placeholder turn and wake turn happened"
    );
    assert!(
        requests.iter().any(|request| {
            request.input.iter().any(|item| match item {
                Item::FunctionCallOutput(output) => {
                    output.call_id == "slow" && output.output.contains("late")
                }
                Item::Message(message) if message.role == Role::Developer => {
                    message.content.iter().any(|part| match part {
                        Content::InputText { text, .. } => {
                            text.contains("Result of tool call slow") && text.contains("late")
                        }
                        _ => false,
                    })
                }
                _ => false,
            })
        }),
        "the late result reached the model in some request"
    );
    assert!(
        *client.compactions.lock() <= 3,
        "compaction does not storm while a tool runs: {}",
        *client.compactions.lock()
    );
    assert!(
        !second
            .iter()
            .any(|e| matches!(e, Event::Error(_) | Event::Status(Status::Failed))),
        "{:?}",
        second
            .iter()
            .filter(|e| matches!(e, Event::Error(_)))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn retry_discards_completed_stream_tool_without_execution_or_history_commit() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call("successful-call", "update_record", json!({"value":1}))],
        vec![assistant("done")],
    ]);
    *client.failed_attempt.lock() = Some(call("failed-call", "update_record", json!({"value":2})));
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(Vec::new()),
        calls: Mutex::new(Vec::new()),
        policy: Policy::default(),
    });
    let (sink, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        sink,
    );
    say(&handle, "record once").await;
    let collected = drain_until(&mut events, idle).await;
    assert!(
        collected
            .iter()
            .any(|event| matches!(event, Event::Retry { discard: true, .. }))
    );
    assert_eq!(host.calls.lock().len(), 1);
    assert_eq!(host.calls.lock()[0].1, json!({"value":1}));
    for request in client.requests.lock().iter() {
        assert!(
            !request.input.iter().any(
                |item| matches!(item, Item::FunctionCall(call) if call.call_id == "failed-call")
            )
        );
    }
    assert!(!collected.iter().any(|event| matches!(event, Event::Item(Item::FunctionCall(call)) if call.call_id == "failed-call")));
}

#[tokio::test]
async fn stop_during_retry_attempt_discards_partial_tools_and_cancels_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("not reached")]]);
    *client.failed_attempt.lock() = Some(call("failed-call", "update_record", json!({})));
    client
        .stream_gates
        .lock()
        .push_back(Arc::new(Semaphore::new(0)));
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(Vec::new()),
        calls: Mutex::new(Vec::new()),
        policy: Policy::default(),
    });
    let (sink, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client,
        host.clone(),
        sink,
    );
    say(&handle, "record once").await;
    drain_until(&mut events, |event| {
        matches!(event, Event::Retry { retry: Some(_), .. })
    })
    .await;
    handle.stop();
    let collected = tokio::time::timeout(Duration::from_secs(1), drain_until(&mut events, idle))
        .await
        .unwrap();
    assert!(collected.iter().any(|event| matches!(
        event,
        Event::Retry {
            retry: None,
            discard: true
        }
    )));
    assert!(host.calls.lock().is_empty());
}

#[tokio::test]
async fn exhausted_stream_does_not_start_a_second_retry_budget_through_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("one")]]);
    client.usage.lock().total_tokens = 12_000;
    let (sink, mut events) = mpsc::channel(256);
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.9;
    let handle = spawn(cfg, History::default(), client.clone(), host(), sink);
    say(&handle, "first").await;
    drain_until(&mut events, idle).await;
    *client.exhausted.lock() = true;
    say(&handle, "second").await;
    let collected = drain_until(&mut events, idle).await;
    assert!(
        collected
            .iter()
            .any(|event| matches!(event, Event::Status(Status::Failed)))
    );
    assert_eq!(*client.compactions.lock(), 0);
    assert_eq!(client.requests.lock().len(), 2);
}

#[tokio::test]
async fn history_persistence_failure_blocks_acceptance_execution_and_completion() {
    for failed_kind in ["user", "function_call", "assistant"] {
        let dir = tempfile::tempdir().unwrap();
        let response = if failed_kind == "assistant" {
            vec![assistant("Finished")]
        } else {
            vec![call("record", "update_record", json!({}))]
        };
        let client = Scripted::new(vec![response]);
        let host = Arc::new(TestHost {
            approve: true,
            approvals: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            policy: Policy::default(),
        });
        let (tx, mut events) = mpsc::channel(256);
        let handle = river_pilot_harness::spawn(
            settings(dir.path()),
            History::default(),
            client.clone(),
            host.clone(),
            local(dir.path()),
            tx,
        );
        handle
            .send(Input::User {
                id: Some("durable-request".into()),
                text: "Do work".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        let mut collected = Vec::new();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            if let Event::Persist { item, receipt, .. } = event {
                if item.kind_name() == "user" {
                    assert!(client.requests.lock().is_empty());
                    assert!(
                        collected
                            .iter()
                            .all(|event| !matches!(event, Event::Accepted(_)))
                    );
                }
                if item.kind_name() == failed_kind {
                    receipt
                        .send(Err(anyhow::anyhow!("injected disk write failure")))
                        .unwrap();
                } else {
                    receipt.send(Ok(())).unwrap();
                }
                continue;
            }
            let done = matches!(event, Event::Status(Status::Failed));
            collected.push(event);
            if done {
                break;
            }
        }
        assert!(!handle.is_busy());
        assert!(host.calls.lock().is_empty());
        assert!(
            !collected
                .iter()
                .any(|event| matches!(event, Event::Status(Status::Idle)))
        );
        assert!(collected.iter().any(|event| matches!(event, Event::Error(message) if message.contains("injected disk write failure") && message.contains(failed_kind))));
        assert!(
            !collected
                .iter()
                .any(|event| matches!(event, Event::Item(item) if item.kind_name() == failed_kind))
        );
        if failed_kind == "user" {
            assert!(client.requests.lock().is_empty());
            assert!(
                !collected
                    .iter()
                    .any(|event| matches!(event, Event::Accepted(_)))
            );
        } else {
            assert_eq!(client.requests.lock().len(), 1);
        }
    }
}

#[tokio::test]
async fn lost_persistence_receipt_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("Finished")]]);
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(vec![]),
        calls: Mutex::new(vec![]),
        policy: Policy::default(),
    });
    let (tx, mut events) = mpsc::channel(256);
    let handle = river_pilot_harness::spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        local(dir.path()),
        tx,
    );
    handle
        .send(Input::User {
            id: Some("request".into()),
            text: "Work".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(event, Event::Persist { .. }));
    drop(event);
    let collected = drain_until(&mut events, idle).await;
    assert!(matches!(
        collected.last(),
        Some(Event::Status(Status::Failed))
    ));
    assert!(client.requests.lock().is_empty());
    assert!(!handle.is_busy());
}

struct PanickingHost {
    approval: bool,
}

impl Host for PanickingHost {
    fn specs(&self) -> Vec<Spec> {
        vec![Spec {
            name: "panic_tool".into(),
            description: "Panics".into(),
            parameters: json!({"type":"object"}),
            class: river_pilot_harness::Class::Edit,
        }]
    }

    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async { panic!("injected host panic") })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        assert!(!self.approval, "injected approval panic");
        Box::pin(async { true })
    }

    fn policy(&self) -> Policy {
        Policy {
            edits: if self.approval { Auto::Ask } else { Auto::Auto },
            shell: Auto::Auto,
        }
    }
}

#[tokio::test]
async fn tool_and_approval_panics_become_terminal_results() {
    for approval in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let client = Scripted::new(vec![
            vec![call("panic-call", "panic_tool", json!({}))],
            vec![assistant("The tool failed")],
        ]);
        let (tx, mut events) = mpsc::channel(256);
        let config = settings(dir.path());
        let handle = spawn(
            config,
            History::default(),
            client.clone(),
            Arc::new(PanickingHost { approval }),
            tx,
        );
        handle
            .send(Input::User {
                id: None,
                text: "Run the tool".into(),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        let collected = drain_until(&mut events, idle).await;
        assert!(matches!(
            collected.last(),
            Some(Event::Status(Status::Idle))
        ));
        assert!(!handle.is_busy());
        let results = outputs(&collected);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "panic-call");
        assert!(results[0].1.contains("panicked"));
        assert!(results[0].1.contains("panic_tool"));
        assert!(results[0].1.contains(if approval {
            "injected approval panic"
        } else {
            "injected host panic"
        }));
        let requests = client.requests.lock();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].input.iter().any(|item| matches!(item, Item::FunctionCallOutput(output) if output.call_id == "panic-call" && output.output.contains("panicked"))));
    }
}

#[tokio::test(start_paused = true)]
async fn kill_drops_a_loop_blocked_on_its_event_consumer() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("unreachable")]]);
    let (tx, stalled) = mpsc::channel(1);
    let handle = river_pilot_harness::spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        local(dir.path()),
        tx,
    );
    say(&handle, "first").await;
    say(&handle, "second").await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(handle.is_alive(), "a stalled consumer blocks the loop");
    handle.kill();
    tokio::time::sleep(river_pilot_harness::coordinator::KILL_GRACE + Duration::from_secs(1)).await;
    assert!(!handle.is_alive(), "Kill ends the loop within KILL_GRACE");
    assert!(!handle.is_busy());
    assert!(client.requests.lock().is_empty());
    drop(stalled);
}

/// Runs tools on a local executor, except that `edit_file` never finishes:
/// its first poll starts work that outlives a cancellation until `release`
/// gets a permit. With `gate`, that poll first reports that it started, then
/// blocks its thread until it is told to go on.
struct OutlivingEdits {
    local: LocalExecutor,
    release: Arc<Semaphore>,
    started: std::sync::atomic::AtomicBool,
    gate: Option<(
        std::sync::mpsc::SyncSender<()>,
        Mutex<std::sync::mpsc::Receiver<()>>,
    )>,
}

impl OutlivingEdits {
    fn new(dir: &std::path::Path, gated: bool) -> (Arc<Self>, Arc<Semaphore>, Option<Gate>) {
        let release = Arc::new(Semaphore::new(0));
        let (gate, test_side) = if gated {
            let (entered, entered_rx) = std::sync::mpsc::sync_channel(1);
            let (proceed, proceed_rx) = std::sync::mpsc::channel();
            (
                Some((entered, Mutex::new(proceed_rx))),
                Some(Gate {
                    entered: entered_rx,
                    proceed,
                }),
            )
        } else {
            (None, None)
        };
        let executor = Arc::new(Self {
            local: LocalExecutor::new(dir.join("captures"), Vec::new(), Vec::new()),
            release: release.clone(),
            started: Default::default(),
            gate,
        });
        (executor, release, test_side)
    }
}

/// The test's side of `OutlivingEdits::gate`.
struct Gate {
    entered: std::sync::mpsc::Receiver<()>,
    proceed: std::sync::mpsc::Sender<()>,
}

impl Executor for OutlivingEdits {
    fn execute<'a>(
        &'a self,
        cwd: &'a std::path::Path,
        call_id: &'a str,
        operation: Operation,
    ) -> BoxFuture<'a, Outcome> {
        if matches!(operation, Operation::EditFile { .. }) {
            Box::pin(std::future::poll_fn(|_| {
                if let Some((entered, proceed)) = &self.gate {
                    let _ = entered.send(());
                    let _ = proceed.lock().recv();
                }
                self.started
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                std::task::Poll::Pending
            }))
        } else {
            self.local.execute(cwd, call_id, operation)
        }
    }

    fn discover<'a>(&'a self, cwd: &'a std::path::Path) -> BoxFuture<'a, Result<Discovery>> {
        self.local.discover(cwd)
    }

    fn read_skill<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<String>> {
        self.local.read_skill(path)
    }

    fn capture_output<'a>(&'a self, output: &'a str) -> BoxFuture<'a, Result<std::path::PathBuf>> {
        self.local.capture_output(output)
    }

    fn stage_attachment<'a>(
        &'a self,
        path: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<std::path::PathBuf>> {
        self.local.stage_attachment(path)
    }

    fn settled(&self, call_id: &str) -> Option<BoxFuture<'static, ()>> {
        let release = self.release.clone();
        let started = self.started.load(std::sync::atomic::Ordering::SeqCst);
        (call_id == "edit" && started).then(|| {
            Box::pin(async move {
                let _ = release.acquire().await;
            }) as BoxFuture<'static, ()>
        })
    }

    fn kill(&self, call_id: &str) {
        self.local.kill(call_id);
    }

    fn kill_all(&self) {
        self.local.kill_all();
    }

    fn interrupt_all(&self) {
        self.local.interrupt_all();
    }
}

/// Starts a turn whose `edit_file` call runs on `OutlivingEdits`, and
/// returns once the model has answered while the call runs.
async fn outliving_edit(
    dir: &std::path::Path,
    executor: Arc<OutlivingEdits>,
) -> (
    river_pilot_harness::Handle,
    Arc<Scripted>,
    mpsc::Receiver<Event>,
) {
    let client = Scripted::new(vec![
        vec![call(
            "edit",
            "edit_file",
            json!({"edits":[{"path":"a","old_string":"x","new_string":"y"}]}),
        )],
        vec![assistant("editing")],
        vec![assistant("the edit was canceled")],
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn_on(
        settings(dir),
        History::default(),
        client.clone(),
        host(),
        executor,
        tx,
        Arc::default(),
    );
    say(&handle, "edit").await;
    drain_until(&mut events, |event| assistant_said(event, "editing")).await;
    (handle, client, events)
}

/// Checks that the edit call is not reported, nor the model called, for a
/// while: no later tool can race the call's work.
async fn edit_stays_unreported(
    events: &mut mpsc::Receiver<Event>,
    client: &Scripted,
    requests: usize,
) {
    let early = tokio::time::timeout(Duration::from_millis(300), async {
        drain_until(
            events,
            |event| matches!(event, Event::ToolResult { call_id, .. } if call_id == "edit"),
        )
        .await
    })
    .await;
    assert!(early.is_err(), "the cancellation waits for the edit's work");
    assert_eq!(client.requests.lock().len(), requests);
}

/// Checks that the canceled edit is reported and the model continues.
async fn edit_reported_canceled(events: &mut mpsc::Receiver<Event>) {
    let finished = drain_until(events, idle).await;
    assert_eq!(
        outputs(&finished),
        vec![("edit".to_owned(), "Canceled by the user.".to_owned())]
    );
    assert!(
        finished
            .iter()
            .any(|event| assistant_said(event, "the edit was canceled"))
    );
}

#[tokio::test]
async fn a_canceled_call_reports_only_once_its_outliving_work_ends() {
    let dir = tempfile::tempdir().unwrap();
    let (executor, release, _) = OutlivingEdits::new(dir.path(), false);
    let (handle, client, mut events) = outliving_edit(dir.path(), executor).await;
    let requests = client.requests.lock().len();
    handle.cancel("edit").unwrap();
    edit_stays_unreported(&mut events, &client, requests).await;
    assert!(handle.is_busy());
    release.add_permits(1);
    edit_reported_canceled(&mut events).await;
    handle.kill();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_during_the_poll_that_starts_outliving_work_waits_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let (executor, release, gate) = OutlivingEdits::new(dir.path(), true);
    let Gate { entered, proceed } = gate.unwrap();
    let (handle, client, mut events) = outliving_edit(dir.path(), executor).await;
    tokio::task::spawn_blocking(move || entered.recv())
        .await
        .unwrap()
        .unwrap();
    let requests = client.requests.lock().len();
    // Canceled, twice, while the call's poll runs, before it starts its work.
    handle.cancel("edit").unwrap();
    handle.cancel("edit").unwrap();
    edit_stays_unreported(&mut events, &client, requests).await;
    proceed.send(()).unwrap();
    edit_stays_unreported(&mut events, &client, requests).await;
    release.add_permits(1);
    edit_reported_canceled(&mut events).await;
    handle.kill();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_or_host_tool_after_a_canceled_batch_waits_until_the_batch_ends() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    fs_err::write(&a, "a\n").unwrap();
    // The batch reads b once the test writes to it, writes a, then waits to
    // write b until the test reads it. b is a symlink: the batch reads it
    // through one FIFO and writes it through another, which the symlink
    // points to once the read has begun. No process ever has the second one
    // open before the test reads it, so nothing else can let the write
    // through: a child another test forks while the batch reads the first
    // FIFO holds its read end until it execs.
    let fifo = |name: &str| {
        let path = dir.path().join(name);
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        path
    };
    let (read_through, write_through) = (fifo("b-read"), fifo("b-write"));
    let b = dir.path().join("b");
    std::os::unix::fs::symlink(&read_through, &b).unwrap();
    let feed = tokio::task::spawn_blocking({
        let (b, next) = (b.clone(), dir.path().join("b-next"));
        move || -> std::io::Result<()> {
            // Opening a FIFO to write returns once the batch opens it to read.
            let mut feed = fs_err::OpenOptions::new().write(true).open(&read_through)?;
            std::os::unix::fs::symlink(&write_through, &next)?;
            fs_err::rename(&next, &b)?;
            std::io::Write::write_all(&mut feed, b"b\n")
        }
    });
    let client = Scripted::new(vec![
        vec![call(
            "edit",
            "edit_file",
            json!({"edits":[
                {"path":"a","old_string":"a","new_string":"A"},
                {"path":"b","old_string":"b","new_string":"B"},
            ]}),
        )],
        vec![assistant("editing")],
        vec![
            call("check", "bash", json!({"command":"cat a"})),
            call("record", "update_record", json!({})),
        ],
    ]);
    let host = host();
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
    );
    say(&handle, "edit").await;
    drain_until(&mut events, |event| assistant_said(event, "editing")).await;
    feed.await.unwrap().unwrap();
    let started = Instant::now();
    while fs_err::read_to_string(&a).unwrap() != "A\n" {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the batch writes a"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    handle.cancel("edit").unwrap();
    say(&handle, "check a").await;
    let early = tokio::time::timeout(Duration::from_millis(500), async {
        drain_until(
            &mut events,
            |event| matches!(event, Event::ToolResult { call_id, .. } if call_id == "check"),
        )
        .await
    })
    .await;
    // Read b before any assertion, so a failure cannot leave the batch
    // blocked.
    let host_called_early = !host.calls.lock().is_empty();
    let written = tokio::task::spawn_blocking(move || fs_err::read_to_string(&b));
    assert!(early.is_err(), "the command waits for the canceled batch");
    assert!(
        !host_called_early,
        "the host tool waits for the canceled batch"
    );
    let finished = drain_until(&mut events, idle).await;
    assert_eq!(written.await.unwrap().unwrap(), "B\n");
    let outputs = outputs(&finished);
    assert!(
        outputs.contains(&("edit".to_owned(), "Canceled by the user.".to_owned())),
        "{outputs:?}"
    );
    assert!(
        outputs.contains(&("check".to_owned(), "A".to_owned())),
        "{outputs:?}"
    );
    assert_eq!(host.calls.lock().len(), 1);
    handle.kill();
}

#[tokio::test]
async fn canceling_one_tool_call_keeps_the_turn_and_tells_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![
            call("long", "bash", json!({"command":"sleep 30"})),
            call("quick", "bash", json!({"command":"sleep 30"})),
        ],
        vec![assistant("waiting on both")],
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "run").await;
    drain_until(&mut events, |event| {
        assistant_said(event, "waiting on both")
    })
    .await;
    handle.cancel("long").unwrap();
    let canceled = drain_until(
        &mut events,
        |event| matches!(event, Event::ToolResult { call_id, .. } if call_id == "long"),
    )
    .await;
    assert_eq!(
        outputs(&canceled),
        vec![("long".to_owned(), "Canceled by the user.".to_owned())]
    );
    assert!(handle.is_busy(), "the other call keeps the turn open");
    handle.cancel("quick").unwrap();
    let finished = drain_until(&mut events, idle).await;
    assert!(matches!(finished.last(), Some(Event::Status(Status::Idle))));
    assert_eq!(
        outputs(&finished),
        vec![("quick".to_owned(), "Canceled by the user.".to_owned())]
    );
    let last = client.requests.lock().last().cloned().unwrap();
    assert!(
        serde_json::to_string(&last.input)
            .unwrap()
            .contains("Canceled by the user."),
        "the model sees the canceled result"
    );
    handle.cancel("long").unwrap();
    handle.kill();
}

#[tokio::test]
async fn a_context_limit_on_the_first_request_compacts_once_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("recovered")]]);
    *client.context_limit_failures.lock() = 1;
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let old = vec![
        Item::user_text("x".repeat(40_000)),
        assistant("earlier answer"),
    ];
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        cfg,
        History {
            active: old.clone(),
            originals: old,
            input_id: None,
        },
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "continue").await;
    let turn = drain_until(&mut events, idle).await;
    assert!(matches!(turn.last(), Some(Event::Status(Status::Idle))));
    assert!(
        turn.iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
    assert!(turn.iter().any(|event| assistant_said(event, "recovered")));
    assert_eq!(client.requests.lock().len(), 2);
    assert_eq!(*client.compactions.lock(), 1);
}

#[tokio::test]
async fn each_later_context_limit_in_one_turn_gets_its_own_compaction_retry() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![call(
            "big",
            "update_record",
            json!({"output_chars": 40_000}),
        )],
        vec![assistant("recovered")],
    ]);
    *client.context_limit_at.lock() = vec![1, 3];
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let old = vec![
        Item::user_text("x".repeat(40_000)),
        assistant("earlier answer"),
    ];
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        cfg,
        History {
            active: old.clone(),
            originals: old,
            input_id: None,
        },
        client.clone(),
        host(),
        tx,
    );
    say(&handle, "continue").await;
    let turn = drain_until(&mut events, idle).await;
    assert!(
        matches!(turn.last(), Some(Event::Status(Status::Idle))),
        "{turn:?}"
    );
    assert!(turn.iter().any(|event| assistant_said(event, "recovered")));
    assert_eq!(
        turn.iter()
            .filter(|event| matches!(event, Event::Compacted(_)))
            .count(),
        2
    );
    assert_eq!(client.requests.lock().len(), 4);
}

#[tokio::test]
async fn streamed_context_limit_on_a_tool_wake_compacts_and_retries_only_once() {
    use axum::{Json, Router, http::header, routing::post};
    use river_pilot_harness::{AuthScheme, Credential, Endpoint, HttpClient, RetryPolicy};

    for repeated_failure in [false, true] {
        let requests = Arc::new(Mutex::new(Vec::<Vec<Item>>::new()));
        let seen = requests.clone();
        let app = Router::new().route("/responses", post(move |Json(body): Json<Value>| {
            let mut seen = seen.lock();
            let index = seen.len();
            seen.push(serde_json::from_value(body["input"].clone()).unwrap());
            let events = match index {
                2 => vec![json!({"type":"response.failed","response":{"error":{"code":"context_length_exceeded","message":"Context limit reached"}}})],
                3 if repeated_failure => vec![json!({"type":"error","code":"context_length_exceeded","message":"Still too large"})],
                _ => {
                    let item = match index {
                        0 => call("check", "validate", json!({})),
                        1 => phased_assistant("waiting", Some("commentary")),
                        3 => assistant("recovered"),
                        _ => panic!("unexpected request {index}"),
                    };
                    vec![
                        json!({"type":"response.output_item.done","item":item}),
                        json!({"type":"response.completed","response":{"usage":{"total_tokens":100}}}),
                    ]
                }
            };
            let stream = events.iter().map(|event| format!("data: {event}\n\n")).collect::<String>();
            async move { ([(header::CONTENT_TYPE, "text/event-stream")], stream) }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Arc::new(
            HttpClient::new(
                Endpoint {
                    base_url: format!("http://{address}"),
                    auth: AuthScheme::Bearer,
                    credential: Credential::Token("test".into()),
                },
                RetryPolicy::default(),
            )
            .unwrap(),
        );
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(GatedHost {
            release: Semaphore::new(0),
            fail: false,
            own_timeout: None,
        });
        let mut cfg = settings(dir.path());
        cfg.window = 20_000;
        cfg.compaction_threshold = 0.8;
        cfg.grace = Duration::from_millis(1);
        let old = vec![
            Item::user_text("earlier task"),
            call("old", "validate", json!({})),
            Item::function_call_output("old", "x".repeat(12000)),
            assistant("earlier answer"),
        ];
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(
            cfg,
            History {
                active: old.clone(),
                originals: old,
                input_id: None,
            },
            client,
            host.clone(),
            tx,
        );
        say(&handle, "start validation").await;
        drain_until(&mut events, |event| {
            matches!(event, Event::WaitingOnTools(true))
        })
        .await;
        assert_eq!(requests.lock().len(), 2);

        // Only the tool result wakes the model; there is no second user input.
        host.release.add_permits(1);
        let turn = drain_until(&mut events, idle).await;
        assert_eq!(
            turn.iter()
                .filter(|event| matches!(event, Event::Compacted(_)))
                .count(),
            1
        );
        assert_eq!(outputs(&turn).len(), 1);
        assert_eq!(
            matches!(turn.last(), Some(Event::Status(Status::Failed))),
            repeated_failure
        );
        if !repeated_failure {
            assert!(turn.iter().any(|event| assistant_said(event, "recovered")));
            assert!(!turn.iter().any(|event| matches!(event, Event::Error(_))));
        }
        {
            let requests = requests.lock();
            assert_eq!(
                requests.len(),
                4,
                "one recovery attempt, not a transport retry loop"
            );
            assert!(
                river_pilot_harness::compaction::estimate_total(&requests[3])
                    < river_pilot_harness::compaction::estimate_total(&requests[2])
            );
            for input in &requests[2..] {
                assert!(calls_are_paired(input));
                let wire = serde_json::to_string(input).unwrap();
                assert!(
                    wire.contains(r#"\"validation\":\"passed\""#),
                    "the waking tool result survives compaction: {wire}"
                );
            }
        }
        handle.kill();
        server.abort();
    }
}

#[tokio::test]
async fn http_413_request_too_large_compacts_and_recovers() {
    use axum::{
        Json, Router,
        body::Body,
        http::{StatusCode, header},
        response::Response,
        routing::post,
    };
    use river_pilot_harness::{AuthScheme, Credential, Endpoint, HttpClient, RetryPolicy};

    let requests = Arc::new(Mutex::new(Vec::<Vec<Item>>::new()));
    let seen = requests.clone();
    let app = Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let mut seen = seen.lock();
            let index = seen.len();
            seen.push(serde_json::from_value(body["input"].clone()).unwrap());
            async move {
                if index == 0 {
                    Response::builder()
                        .status(StatusCode::PAYLOAD_TOO_LARGE)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"error":{
                                "code":"request_too_large",
                                "message":"the model service does not take a request body this large",
                                "retryable":false,
                                "retry_after_seconds":null
                            }})
                            .to_string(),
                        ))
                        .unwrap()
                } else {
                    let events = [
                        json!({"type":"response.output_item.done","item":assistant("recovered after compaction")}),
                        json!({"type":"response.completed","response":{"usage":{"total_tokens":120}}}),
                    ];
                    let stream = events
                        .iter()
                        .map(|event| format!("data: {event}\n\n"))
                        .collect::<String>();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(stream))
                        .unwrap()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = Arc::new(
        HttpClient::new(
            Endpoint {
                base_url: format!("http://{address}"),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("test".into()),
            },
            RetryPolicy::default(),
        )
        .unwrap(),
    );
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let old = vec![
        Item::user(vec![
            Content::input_text("earlier screenshot"),
            // Unreadable, and gone once compaction shortens the thread: the
            // refused attempt that carried it tells the user nothing.
            Content::InputImage {
                image_url: "data:image/png;base64,AAAA".into(),
            },
        ]),
        call("old", "validate", json!({})),
        Item::function_call_output("old", "x".repeat(12_000)),
        assistant("earlier answer"),
    ];
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        cfg,
        History {
            active: old.clone(),
            originals: old,
            input_id: None,
        },
        client,
        host(),
        tx,
    );
    say(&handle, "continue").await;
    let turn = drain_until(&mut events, idle).await;
    assert!(
        matches!(turn.last(), Some(Event::Status(Status::Idle))),
        "{turn:?}"
    );
    assert_eq!(
        turn.iter()
            .filter(|event| matches!(event, Event::Compacted(_)))
            .count(),
        1
    );
    assert!(
        turn.iter()
            .any(|event| assistant_said(event, "recovered after compaction"))
    );
    assert!(
        !turn.iter().any(|event| matches!(event, Event::Error(_))),
        "compaction recovered without needing image fallback or error: {turn:?}"
    );
    assert_eq!(requests.lock().len(), 2);
    handle.kill();
    server.abort();
}

#[tokio::test]
async fn image_less_fallback_runs_only_after_compaction_fails_and_never_pollutes_history() {
    use axum::{
        Json, Router,
        body::Body,
        http::{StatusCode, header},
        response::Response,
        routing::post,
    };
    use river_pilot_harness::{AuthScheme, Credential, Endpoint, HttpClient, RetryPolicy};

    let has_image = |items: &[Item]| {
        items.iter().any(|item| {
            matches!(
                item,
                Item::Message(message)
                    if message
                        .content
                        .iter()
                        .any(|part| matches!(part, Content::InputImage { .. }))
            )
        })
    };

    // Case A: 413 fails before AND after compaction while tail still carries an
    // image; image-less fallback runs third, succeeds, tells the user in plain
    // words, leaves persisted history untouched, and is remembered next turn.
    let requests = Arc::new(Mutex::new(Vec::<Vec<Item>>::new()));
    let seen = requests.clone();
    let app = Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let mut seen = seen.lock();
            let input: Vec<Item> = serde_json::from_value(body["input"].clone()).unwrap();
            let contains_image = has_image(&input);
            seen.push(input);
            let ordinal = seen.len();
            async move {
                if contains_image {
                    Response::builder()
                        .status(StatusCode::PAYLOAD_TOO_LARGE)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"error":{
                                "code":"request_too_large",
                                "message":"the model service does not take a request body this large",
                                "retryable":false,
                                "retry_after_seconds":null
                            }})
                            .to_string(),
                        ))
                        .unwrap()
                } else {
                    let reply = format!("ok-{ordinal}");
                    let events = [
                        json!({"type":"response.output_item.done","item":assistant(&reply)}),
                        json!({"type":"response.completed","response":{"usage":{"total_tokens":80}}}),
                    ];
                    let stream = events
                        .iter()
                        .map(|event| format!("data: {event}\n\n"))
                        .collect::<String>();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(stream))
                        .unwrap()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = Arc::new(
        HttpClient::new(
            Endpoint {
                base_url: format!("http://{address}"),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("test".into()),
            },
            RetryPolicy::default(),
        )
        .unwrap(),
    );
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("screen.png");
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    fs_err::write(&image_path, png.into_inner()).unwrap();
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let old = vec![
        Item::user_text("old prompt"),
        call("old", "validate", json!({})),
        Item::function_call_output("old", "x".repeat(12_000)),
        assistant("old answer"),
    ];
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        cfg,
        History {
            active: old.clone(),
            originals: old,
            input_id: None,
        },
        client,
        host(),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "check that".into(),
            attachments: vec![river_pilot_harness::coordinator::Attachment {
                path: image_path.clone(),
                name: "screen.png".into(),
                media_type: "image/png".into(),
            }],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let turn = drain_until(&mut events, idle).await;
    assert!(
        matches!(turn.last(), Some(Event::Status(Status::Idle))),
        "{turn:?}"
    );
    assert_eq!(
        turn.iter()
            .filter(|event| matches!(event, Event::Compacted(_)))
            .count(),
        1,
        "compaction must run first"
    );
    let notices: Vec<&str> = turn
        .iter()
        .filter_map(|event| match event {
            Event::Error(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices,
        vec!["This request was too large, so images were left out."],
        "fallback must be visibly reported in plain words"
    );
    assert!(
        !turn.iter().any(|event| match event {
            Event::Persist { item, .. } => {
                let wire = serde_json::to_string(item).unwrap();
                wire.contains("images were left out") || wire.contains("An image was here")
            }
            _ => false,
        }),
        "fallback notice must never be persisted into stored history"
    );
    {
        let sent = requests.lock();
        assert_eq!(sent.len(), 3, "original -> compacted -> without images");
        assert!(has_image(&sent[0]), "first request includes images");
        assert!(
            has_image(&sent[1]),
            "compacted retry still keeps tail images before falling back"
        );
        assert!(
            !has_image(&sent[2]),
            "third request strips images only after compaction could not recover"
        );
    }
    // Follow-up turn remembers the omitted prefix instead of hitting 413 again.
    say(&handle, "next question").await;
    let next = drain_until(&mut events, idle).await;
    assert!(matches!(next.last(), Some(Event::Status(Status::Idle))));
    assert!(
        !next.iter().any(|event| matches!(event, Event::Error(_))),
        "next turn reuses omitted prefix without another error: {next:?}"
    );
    assert_eq!(requests.lock().len(), 4);
    handle.kill();
    server.abort();

    // Case B: Unrecoverable 413 even after compaction and stripping images stops
    // after bounded retries with plain user-facing wording and zero raw JSON.
    let unrecoverable_requests = Arc::new(Mutex::new(0_usize));
    let count = unrecoverable_requests.clone();
    let fail_app = Router::new().route(
        "/responses",
        post(move || {
            *count.lock() += 1;
            async move {
                Response::builder()
                    .status(StatusCode::PAYLOAD_TOO_LARGE)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"error":{
                            "code":"request_too_large",
                            "message":"the model service does not take a request body this large",
                            "retryable":false,
                            "retry_after_seconds":null
                        }})
                        .to_string(),
                    ))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, fail_app).await.unwrap() });
    let client = Arc::new(
        HttpClient::new(
            Endpoint {
                base_url: format!("http://{address}"),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("test".into()),
            },
            RetryPolicy::default(),
        )
        .unwrap(),
    );
    let dir = tempfile::tempdir().unwrap();
    let fail_image = dir.path().join("screen.png");
    let mut fail_png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut fail_png, image::ImageFormat::Png)
        .unwrap();
    fs_err::write(&fail_image, fail_png.into_inner()).unwrap();
    let mut cfg = settings(dir.path());
    cfg.window = 20_000;
    cfg.compaction_threshold = 0.8;
    let old = vec![
        Item::user_text("old prompt"),
        call("old", "validate", json!({})),
        Item::function_call_output("old", "x".repeat(12_000)),
        assistant("old answer"),
    ];
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        cfg,
        History {
            active: old.clone(),
            originals: old,
            input_id: None,
        },
        client,
        host(),
        tx,
    );
    handle
        .send(Input::User {
            id: None,
            text: "still too big".into(),
            attachments: vec![river_pilot_harness::coordinator::Attachment {
                path: fail_image,
                name: "screen.png".into(),
                media_type: "image/png".into(),
            }],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let failed_turn = drain_until(&mut events, idle).await;
    assert!(matches!(
        failed_turn.last(),
        Some(Event::Status(Status::Failed))
    ));
    assert_eq!(
        *unrecoverable_requests.lock(),
        3,
        "bounded: original + compacted + image-less, no loop"
    );
    let errors: Vec<&str> = failed_turn
        .iter()
        .filter_map(|event| match event {
            Event::Error(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        errors,
        vec![river_pilot_harness::responses::REQUEST_TOO_LARGE_MESSAGE],
        "failed image-less retry must emit only the final plain error, never a premature omission notice or raw JSON"
    );
    handle.kill();
    server.abort();
}

#[tokio::test]
async fn when_compaction_is_unavailable_413_with_image_falls_back_visibly_and_recovers() {
    use axum::{
        Json, Router,
        body::Body,
        http::{StatusCode, header},
        response::Response,
        routing::post,
    };
    use river_pilot_harness::{AuthScheme, Credential, Endpoint, HttpClient, RetryPolicy};

    let requests = Arc::new(Mutex::new(Vec::<Vec<Item>>::new()));
    let seen = requests.clone();
    let app = Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let mut seen = seen.lock();
            let input: Vec<Item> = serde_json::from_value(body["input"].clone()).unwrap();
            let has_image = input.iter().any(|item| {
                matches!(
                    item,
                    Item::Message(message)
                        if message
                            .content
                            .iter()
                            .any(|part| matches!(part, Content::InputImage { .. }))
                )
            });
            seen.push(input);
            async move {
                if has_image {
                    Response::builder()
                        .status(StatusCode::PAYLOAD_TOO_LARGE)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"error":{
                                "code":"request_too_large",
                                "message":"the model service does not take a request body this large",
                                "retryable":false,
                                "retry_after_seconds":null
                            }})
                            .to_string(),
                        ))
                        .unwrap()
                } else {
                    let events = [
                        json!({"type":"response.output_item.done","item":assistant("recovered without compaction")}),
                        json!({"type":"response.completed","response":{"usage":{"total_tokens":50}}}),
                    ];
                    let stream = events
                        .iter()
                        .map(|event| format!("data: {event}\n\n"))
                        .collect::<String>();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(stream))
                        .unwrap()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = Arc::new(
        HttpClient::new(
            Endpoint {
                base_url: format!("http://{address}"),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("test".into()),
            },
            RetryPolicy::default(),
        )
        .unwrap(),
    );
    let dir = tempfile::tempdir().unwrap();
    let turn1_image = dir.path().join("screen.png");
    let mut turn1_png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut turn1_png, image::ImageFormat::Png)
        .unwrap();
    fs_err::write(&turn1_image, turn1_png.into_inner()).unwrap();
    let mut cfg = settings(dir.path());
    // Unknown window disables automatic compaction; image-less fallback still rescues 413.
    cfg.window = 0;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, History::default(), client, host(), tx);
    handle
        .send(Input::User {
            id: None,
            text: "check this".into(),
            attachments: vec![river_pilot_harness::coordinator::Attachment {
                path: turn1_image,
                name: "screen.png".into(),
                media_type: "image/png".into(),
            }],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let turn = drain_until(&mut events, idle).await;
    assert!(
        !turn
            .iter()
            .any(|event| matches!(event, Event::Compacted(_))),
        "compaction is disabled when window == 0: {turn:?}"
    );
    assert!(
        matches!(turn.last(), Some(Event::Status(Status::Idle))),
        "{turn:?}"
    );
    assert!(
        turn.iter()
            .any(|event| assistant_said(event, "recovered without compaction"))
    );
    assert!(
        turn.iter().any(|event| matches!(
            event,
            Event::Error(text) if text == "This request was too large, so images were left out."
        )),
        "expected visible notice: {turn:?}"
    );
    assert_eq!(requests.lock().len(), 2, "no wasted duplicate retry");
    handle.kill();
    server.abort();
}

#[tokio::test]
async fn mid_flight_steer_during_image_less_retry_preserves_uncommitted_omission_rollback() {
    use axum::{
        Json, Router,
        body::Body,
        http::{StatusCode, header},
        response::Response,
        routing::post,
    };
    use river_pilot_harness::{AuthScheme, Credential, Endpoint, HttpClient, RetryPolicy};

    let has_image = |items: &[Item]| {
        items.iter().any(|item| {
            matches!(
                item,
                Item::Message(message)
                    if message
                        .content
                        .iter()
                        .any(|part| matches!(part, Content::InputImage { .. }))
            )
        })
    };

    for steer_mode in [SamplingSteer::Preempt, SamplingSteer::Splice] {
        let requests = Arc::new(Mutex::new(Vec::<Vec<Item>>::new()));
        let retry_arrived = Arc::new(Notify::new());
        let release_retry = Arc::new(Notify::new());
        let seen = requests.clone();
        let arrived = retry_arrived.clone();
        let release = release_retry.clone();
        let app = Router::new().route(
            "/responses",
            post(move |Json(body): Json<Value>| {
                let input: Vec<Item> = serde_json::from_value(body["input"].clone()).unwrap();
                let ordinal = {
                    let mut seen = seen.lock();
                    seen.push(input);
                    seen.len()
                };
                let arrived = arrived.clone();
                let release = release.clone();
                async move {
                    if ordinal == 1 {
                        return Response::builder()
                            .status(StatusCode::PAYLOAD_TOO_LARGE)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(
                                json!({"error":{
                                    "code":"request_too_large",
                                    "message":"the model service does not take a request body this large",
                                    "retryable":false,
                                    "retry_after_seconds":null
                                }})
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    if ordinal == 2 {
                        arrived.notify_one();
                        release.notified().await;
                        if steer_mode == SamplingSteer::Splice {
                            return Response::builder()
                                .status(StatusCode::PAYLOAD_TOO_LARGE)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Body::from(
                                    json!({"error":{
                                        "code":"request_too_large",
                                        "message":"the model service does not take a request body this large",
                                        "retryable":false,
                                        "retry_after_seconds":null
                                    }})
                                    .to_string(),
                                ))
                                .unwrap();
                        }
                    }
                    let events = [
                        json!({"type":"response.output_item.done","item":assistant(&format!("ok-{ordinal}"))}),
                        json!({"type":"response.completed","response":{"usage":{"total_tokens":40}}}),
                    ];
                    let stream = events
                        .iter()
                        .map(|event| format!("data: {event}\n\n"))
                        .collect::<String>();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(stream))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Arc::new(
            HttpClient::new(
                Endpoint {
                    base_url: format!("http://{address}"),
                    auth: AuthScheme::Bearer,
                    credential: Credential::Token("test".into()),
                },
                RetryPolicy::default(),
            )
            .unwrap(),
        );
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("screen.png");
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        fs_err::write(&img, png.into_inner()).unwrap();
        let mut cfg = settings(dir.path());
        cfg.window = 0;
        cfg.sampling_steer = steer_mode;
        let (tx, mut events) = mpsc::channel(256);
        let handle = spawn(cfg, History::default(), client, host(), tx);
        handle
            .send(Input::User {
                id: None,
                text: "first with image".into(),
                attachments: vec![river_pilot_harness::coordinator::Attachment {
                    path: img,
                    name: "screen.png".into(),
                    media_type: "image/png".into(),
                }],
                skills: vec![],
                fold_if_silent: false,
            })
            .await
            .unwrap();
        // Wait until the image-less fallback attempt (#2) is in flight.
        retry_arrived.notified().await;
        // Steer mid-flight before attempt #2 receives HTTP headers.
        say(&handle, "mid-flight steer").await;
        if steer_mode == SamplingSteer::Preempt {
            let turn = drain_until(&mut events, idle).await;
            assert!(
                matches!(turn.last(), Some(Event::Status(Status::Idle))),
                "{steer_mode:?}: {turn:?}"
            );
            assert!(
                !turn.iter().any(|event| matches!(event, Event::Error(_))),
                "aborted image-less retry must emit no notice: {turn:?}"
            );
            let sent = requests.lock();
            assert_eq!(sent.len(), 3, "{steer_mode:?}: initial + aborted + steered");
            assert!(has_image(&sent[0]));
            assert!(!has_image(&sent[1]));
            assert!(
                has_image(&sent[2]),
                "Preempt aborted uncommitted omission; steered request must keep the image"
            );
        } else {
            // Release attempt #2 to fail with 413 after the steer was spliced.
            release_retry.notify_one();
            let failed_turn = drain_until(&mut events, idle).await;
            assert!(
                matches!(failed_turn.last(), Some(Event::Status(Status::Failed))),
                "{steer_mode:?}: {failed_turn:?}"
            );
            let errors: Vec<&str> = failed_turn
                .iter()
                .filter_map(|event| match event {
                    Event::Error(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                errors,
                vec![river_pilot_harness::responses::REQUEST_TOO_LARGE_MESSAGE],
                "Splice failure must not loop or emit a premature omission notice"
            );
            // Next turn must still carry the image because attempt #2 never succeeded.
            say(&handle, "after failed splice").await;
            let next = drain_until(&mut events, idle).await;
            assert!(matches!(next.last(), Some(Event::Status(Status::Idle))));
            let sent = requests.lock();
            assert_eq!(sent.len(), 3, "initial + failed image-less + next turn");
            assert!(has_image(&sent[0]));
            assert!(!has_image(&sent[1]));
            assert!(
                has_image(&sent[2]),
                "failed image-less retry under Splice must not commit omission to later turns"
            );
        }
        handle.kill();
        server.abort();
    }
}

#[tokio::test]
async fn silent_tick_413_image_fallback_disqualifies_folding() {
    use axum::{
        Json, Router,
        body::Body,
        http::{StatusCode, header},
        response::Response,
        routing::post,
    };
    use river_pilot_harness::{AuthScheme, Credential, Endpoint, HttpClient, RetryPolicy};

    let requests = Arc::new(Mutex::new(Vec::<Vec<Item>>::new()));
    let seen = requests.clone();
    let app = Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let input: Vec<Item> = serde_json::from_value(body["input"].clone()).unwrap();
            let has_image = input.iter().any(|item| {
                matches!(
                    item,
                    Item::Message(message)
                        if message
                            .content
                            .iter()
                            .any(|part| matches!(part, Content::InputImage { .. }))
                )
            });
            let ordinal = {
                let mut seen = seen.lock();
                seen.push(input);
                seen.len()
            };
            async move {
                // Turn 1 succeeds with the image so workspace context is settled.
                // Tick (ordinal 2) fails with 413, triggering image-less fallback
                // (ordinal 3, empty reply) which must disqualify folding and prompt
                // a reminder (ordinal 4) rather than folding the tick away.
                if ordinal >= 2 && has_image {
                    Response::builder()
                        .status(StatusCode::PAYLOAD_TOO_LARGE)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"error":{
                                "code":"request_too_large",
                                "message":"the model service does not take a request body this large",
                                "retryable":false,
                                "retry_after_seconds":null
                            }})
                            .to_string(),
                        ))
                        .unwrap()
                } else {
                    let events = match ordinal {
                        1 => vec![
                            json!({"type":"response.output_item.done","item":assistant("Watching.")}),
                            json!({"type":"response.completed","response":{"usage":{"total_tokens":30}}}),
                        ],
                        3 => vec![
                            // Empty silent reply that would fold if silent_tick were not disqualified.
                            json!({"type":"response.completed","response":{"usage":{"total_tokens":30}}}),
                        ],
                        _ => vec![
                            json!({"type":"response.output_item.done","item":assistant("Tick handled.")}),
                            json!({"type":"response.completed","response":{"usage":{"total_tokens":30}}}),
                        ],
                    };
                    let stream = events
                        .iter()
                        .map(|event| format!("data: {event}\n\n"))
                        .collect::<String>();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(stream))
                        .unwrap()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = Arc::new(
        HttpClient::new(
            Endpoint {
                base_url: format!("http://{address}"),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("test".into()),
            },
            RetryPolicy::default(),
        )
        .unwrap(),
    );
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("screen.png");
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    fs_err::write(&img, png.into_inner()).unwrap();
    let mut cfg = settings(dir.path());
    cfg.window = 0;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, History::default(), client, host(), tx);
    handle
        .send(Input::User {
            id: None,
            text: "watch with screenshot".into(),
            attachments: vec![river_pilot_harness::coordinator::Attachment {
                path: img,
                name: "screen.png".into(),
                media_type: "image/png".into(),
            }],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let turn1 = drain_until(&mut events, idle).await;
    assert!(matches!(turn1.last(), Some(Event::Status(Status::Idle))));

    handle
        .send(Input::User {
            id: Some("tick-1".into()),
            text: "Tick: 60m elapsed.".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: true,
        })
        .await
        .unwrap();
    let turn = drain_until(&mut events, idle).await;
    assert!(
        matches!(turn.last(), Some(Event::Status(Status::Idle))),
        "{turn:?}"
    );
    assert!(
        turn.iter().any(|event| matches!(
            event,
            Event::Error(text) if text == "This request was too large, so images were left out."
        )),
        "expected visible notice: {turn:?}"
    );
    assert!(
        !turn
            .iter()
            .any(|event| matches!(event, Event::Folded { .. })),
        "image fallback must disqualify silent tick folding: {turn:?}"
    );
    // Verify the tick stayed in history and images remain omitted on the next turn.
    say(&handle, "follow up").await;
    let follow_up = drain_until(&mut events, idle).await;
    assert!(matches!(
        follow_up.last(),
        Some(Event::Status(Status::Idle))
    ));
    let last_input = serde_json::to_string(requests.lock().last().unwrap()).unwrap();
    assert!(
        last_input.contains("Tick: 60m elapsed."),
        "disqualified tick must stay in history: {last_input}"
    );
    handle.kill();
    server.abort();
}

#[tokio::test]
async fn results_that_arrive_during_a_request_survive_the_next_compaction() {
    let dir = tempfile::tempdir().unwrap();
    // Gate all three tools in memory and release them only after request #2 is
    // in flight: eliminates Windows `pwsh` + MSYS2 `head|tr` startup stalls and
    // removes the `grace` timing race where tools could finish before request #2.
    let gated = Arc::new(GatedHost {
        release: Semaphore::new(0),
        fail: false,
        own_timeout: None,
    });
    let check = |id: &str, letter: char| {
        call(
            id,
            "validate",
            json!({"letter": letter.to_string(), "repeat": 600}),
        )
    };
    let client = Scripted::new(vec![
        vec![check("a", 'a'), check("b", 'b'), check("c", 'c')],
        vec![phased_assistant("still checking", Some("commentary"))],
        vec![assistant("all three read")],
    ]);
    let second = Arc::new(Semaphore::new(0));
    client
        .stream_gates
        .lock()
        .push_back(Arc::new(Semaphore::new(1)));
    client.stream_gates.lock().push_back(second.clone());
    let mut cfg = settings(dir.path());
    cfg.window = 8000;
    cfg.compaction_threshold = 0.8;
    cfg.grace = Duration::ZERO;
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(cfg, History::default(), client.clone(), gated.clone(), tx);
    say(&handle, "run the three checks").await;
    wait_for_requests(&client, 2).await;
    gated.release.add_permits(3);
    let finished = std::cell::Cell::new(0);
    drain_until(&mut events, |event| {
        finished.set(finished.get() + usize::from(matches!(event, Event::ToolResult { .. })));
        finished.get() == 3
    })
    .await;
    *client.usage.lock() = Usage {
        total_tokens: 7800,
        ..Usage::default()
    };
    second.add_permits(1);
    let turn = drain_until(&mut events, idle).await;
    assert!(
        turn.iter()
            .any(|event| matches!(event, Event::Compacted(_)))
    );
    let requests = client.requests.lock();
    let placeholder_req = serde_json::to_string(&requests[1].input).unwrap();
    assert!(
        placeholder_req.contains(river_pilot_harness::context::RUNNING_PLACEHOLDER),
        "request #2 must start while all three tools are still running: {placeholder_req}"
    );
    for (id, letter) in [("a", 'a'), ("b", 'b'), ("c", 'c')] {
        let expected = letter.to_string().repeat(600);
        assert!(
            requests[2].input.iter().any(|item| matches!(
                item,
                Item::FunctionCallOutput(output)
                    if output.call_id == id && output.output.contains(&expected)
            )),
            "output {letter} reached the model intact: {}",
            serde_json::to_string(&requests[2].input).unwrap()
        );
    }
    assert!(
        calls_are_paired(&requests[2].input),
        "{}",
        serde_json::to_string_pretty(&requests[2].input).unwrap()
    );
}

#[tokio::test]
async fn stop_during_a_live_stream_keeps_output_and_clears_attempt_bookkeeping() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("not reached")]]);
    client
        .stream_gates
        .lock()
        .push_back(Arc::new(Semaphore::new(0)));
    let (sink, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(dir.path()),
        History::default(),
        client,
        host(),
        sink,
    );
    say(&handle, "stream").await;
    drain_until(&mut events, |event| {
        matches!(event, Event::Status(Status::Running))
    })
    .await;
    handle.stop();
    let collected = tokio::time::timeout(Duration::from_secs(1), drain_until(&mut events, idle))
        .await
        .unwrap();
    assert!(collected.iter().any(|event| matches!(
        event,
        Event::Retry {
            retry: None,
            discard: false
        }
    )));
    assert!(
        !collected
            .iter()
            .any(|event| matches!(event, Event::Retry { discard: true, .. }))
    );
}

#[tokio::test(start_paused = true)]
async fn slow_history_persistence_delays_turns_without_failing_them() {
    use river_pilot_harness::coordinator::PERSIST_SLOW_AFTER;

    const LOOPS: usize = 6;
    let write_lock = Arc::new(tokio::sync::Mutex::new(()));
    let (persists, mut persist_rx) = mpsc::channel::<Event>(16);
    let confirmed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let consumer_lock = write_lock.clone();
    let consumer_confirmed = confirmed.clone();
    tokio::spawn(async move {
        while let Some(event) = persist_rx.recv().await {
            let Event::Persist { receipt, .. } = event else {
                continue;
            };
            let _held = consumer_lock.lock().await;
            consumer_confirmed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = receipt.send(Ok(()));
        }
    });
    let long_transaction = write_lock.clone().lock_owned().await;
    tokio::spawn(async move {
        tokio::time::sleep(PERSIST_SLOW_AFTER * 3).await;
        drop(long_transaction);
    });

    let mut handles = Vec::new();
    let mut receivers = Vec::new();
    let dir = tempfile::tempdir().unwrap();
    for index in 0..LOOPS {
        let client = Scripted::new(vec![vec![assistant(&format!("done {index}"))]]);
        let (tx, events) = mpsc::channel(256);
        let (send, mut receive) = mpsc::channel(256);
        let persists = persists.clone();
        tokio::spawn(async move {
            while let Some(event) = receive.recv().await {
                let forwarded = match event {
                    persist @ Event::Persist { .. } => persists.send(persist).await.is_ok(),
                    event => tx.send(event).await.is_ok(),
                };
                if !forwarded {
                    break;
                }
            }
        });
        let settings = settings(&dir.path().join(index.to_string()));
        let executor = local(&settings.cwd);
        let handle = river_pilot_harness::spawn(
            settings,
            History::default(),
            client,
            host(),
            executor,
            send,
        );
        say(&handle, "work").await;
        handles.push(handle);
        receivers.push(events);
    }
    for events in &mut receivers {
        let ended = tokio::time::timeout(PERSIST_SLOW_AFTER * 10, async {
            loop {
                match events.recv().await.expect("event channel open") {
                    Event::Status(status) if status != Status::Running => break status,
                    _ => {}
                }
            }
        })
        .await
        .expect("turn ends once the consumer catches up");
        assert_eq!(ended, Status::Idle);
    }
    assert_eq!(
        confirmed.load(std::sync::atomic::Ordering::SeqCst),
        LOOPS * 3,
        "every user, durable workspace, and assistant item was recorded"
    );
    for handle in handles {
        handle.kill();
    }
}

/// A host whose stored history is what the loop persisted, as the store's
/// is, with a peer inbox that `wake_peer` reads. A reload waits for `gate`
/// when one is set, and fails while `unreadable`.
struct StoredHost {
    persisted: Arc<Mutex<Vec<Item>>>,
    reloads: Mutex<usize>,
    pending: Mutex<VecDeque<Item>>,
    gate: Mutex<Option<Arc<Semaphore>>>,
    unreadable: Mutex<bool>,
    /// `Host::released` calls.
    releases: Mutex<usize>,
}

impl StoredHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            persisted: Arc::default(),
            reloads: Mutex::new(0),
            pending: Mutex::new(VecDeque::new()),
            gate: Mutex::new(None),
            unreadable: Mutex::new(false),
            releases: Mutex::new(0),
        })
    }

    /// Waits until the loop has released its history `count` times.
    async fn until_releases(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while *self.releases.lock() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("history released within 10s");
    }

    /// Waits until `count` reloads have started.
    async fn until_reloads(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while *self.reloads.lock() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("reload started within 10s");
    }
}

impl Host for StoredHost {
    fn specs(&self) -> Vec<Spec> {
        Vec::new()
    }
    fn call<'a>(
        &'a self,
        _: &'a str,
        _: Value,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
    fn policy(&self) -> Policy {
        Policy::default()
    }
    fn updates(&self) -> Result<Vec<Item>> {
        Ok(self.pending.lock().drain(..).collect())
    }
    fn has_updates(&self) -> Result<bool> {
        Ok(!self.pending.lock().is_empty())
    }
    fn history(&self) -> BoxFuture<'_, Result<History>> {
        *self.reloads.lock() += 1;
        let items = self.persisted.lock().clone();
        let gate = self.gate.lock().clone();
        let unreadable = *self.unreadable.lock();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.acquire().await.expect("reload gate open").forget();
            }
            anyhow::ensure!(!unreadable, "the store is unreadable");
            Ok(History::from(items))
        })
    }
    fn released(&self) {
        *self.releases.lock() += 1;
    }
}

/// `settings` for a loop that releases its history `after` it goes idle.
fn releasing(dir: &std::path::Path, after: Duration) -> Settings {
    Settings {
        release_after: Some(after),
        ..settings(dir)
    }
}

fn spawn_stored(
    settings: Settings,
    client: Arc<Scripted>,
    host: &Arc<StoredHost>,
) -> (river_pilot_harness::Handle, mpsc::Receiver<Event>) {
    let (tx, events) = mpsc::channel(256);
    let handle = spawn_persisting(
        settings,
        History::default(),
        client,
        host.clone(),
        tx,
        host.persisted.clone(),
    );
    (handle, events)
}

fn input_text(request: &Request) -> String {
    serde_json::to_string(&request.input).unwrap()
}

#[tokio::test]
async fn an_idle_loop_releases_its_history_and_the_next_turn_reloads_it_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![assistant("first answer")],
        vec![assistant("second answer")],
    ]);
    let host = StoredHost::new();
    let (handle, mut events) = spawn_stored(
        releasing(dir.path(), Duration::from_millis(50)),
        client.clone(),
        &host,
    );
    say(&handle, "first question").await;
    drain_until(&mut events, idle).await;
    host.until_releases(1).await;
    assert_eq!(*host.reloads.lock(), 0, "releasing reads nothing");
    say(&handle, "second question").await;
    drain_until(&mut events, idle).await;
    assert_eq!(*host.reloads.lock(), 1);
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    let (first, second) = (&requests[0].input, &requests[1].input);
    assert_eq!(
        second[..first.len()],
        first[..],
        "the reloaded history is the one the first request sent, so its cached prefix holds"
    );
    assert!(input_text(&requests[1]).contains("first answer"));
    assert!(input_text(&requests[1]).contains("second question"));
    handle.kill();
}

#[tokio::test]
async fn a_loop_keeps_its_history_while_a_turn_runs() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("answer")]]);
    let gate = Arc::new(Semaphore::new(0));
    client.stream_gates.lock().push_back(gate.clone());
    let host = StoredHost::new();
    let (handle, mut events) = spawn_stored(
        releasing(dir.path(), Duration::from_millis(20)),
        client.clone(),
        &host,
    );
    let started = client.request_started.notified();
    say(&handle, "question").await;
    started.await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        *host.releases.lock(),
        0,
        "the idle timer does not run during a turn"
    );
    gate.add_permits(1);
    drain_until(&mut events, idle).await;
    host.until_releases(1).await;
    handle.kill();
}

#[tokio::test]
async fn a_loop_without_a_release_time_keeps_its_history() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![vec![assistant("answer")]]);
    let host = StoredHost::new();
    let (handle, mut events) = spawn_stored(settings(dir.path()), client, &host);
    say(&handle, "question").await;
    drain_until(&mut events, idle).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(*host.releases.lock(), 0);
    handle.kill();
}

#[tokio::test]
async fn messages_and_peer_wakes_that_meet_a_release_are_all_answered() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(Vec::new());
    let host = StoredHost::new();
    let (handle, mut events) = spawn_stored(
        releasing(dir.path(), Duration::from_millis(1)),
        client.clone(),
        &host,
    );
    say(&handle, "round-start").await;
    drain_until(&mut events, idle).await;
    for round in 0..20 {
        let message = format!("message-{round}");
        let inputs = async {
            host.pending
                .lock()
                .push_back(Item::developer_text(format!("peer-{round}")));
            handle.wake_peer().unwrap();
            handle
                .send(Input::User {
                    id: Some(message.clone()),
                    text: message.clone(),
                    attachments: vec![],
                    skills: vec![],
                    fold_if_silent: false,
                })
                .await
                .unwrap();
        };
        if round % 2 == 0 {
            // Right after a release: each release is followed by one reload.
            tokio::time::timeout(Duration::from_secs(10), async {
                while *host.releases.lock() == *host.reloads.lock() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("round {round}: an idle loop releases within 10s"));
        }
        // Otherwise the inputs race the release timer.
        inputs.await;
        let accepted = std::cell::Cell::new(false);
        drain_until(&mut events, |event| {
            if matches!(event, Event::Accepted(id) if *id == message) {
                accepted.set(true);
            }
            accepted.get() && idle(event) && host.pending.lock().is_empty()
        })
        .await;
        let requests = client.requests.lock();
        let last = input_text(requests.last().unwrap());
        for expected in [
            "round-start".to_owned(),
            message.clone(),
            format!("peer-{round}"),
        ] {
            assert!(
                last.contains(&expected),
                "round {round}: {expected} missing"
            );
        }
    }
    assert!(*host.reloads.lock() >= 10, "every other round reloads");
    handle.kill();
}

fn message(id: &str, text: &str) -> Input {
    Input::User {
        id: Some(id.into()),
        text: text.into(),
        attachments: vec![],
        skills: vec![],
        fold_if_silent: false,
    }
}

/// A loop that answered one question and released its history.
async fn released_loop(
    dir: &std::path::Path,
) -> (
    Arc<Scripted>,
    Arc<StoredHost>,
    river_pilot_harness::Handle,
    mpsc::Receiver<Event>,
) {
    let client = Scripted::new(vec![vec![assistant("first answer")]]);
    let host = StoredHost::new();
    let (handle, mut events) = spawn_stored(
        releasing(dir, Duration::from_millis(10)),
        client.clone(),
        &host,
    );
    say(&handle, "first question").await;
    drain_until(&mut events, idle).await;
    host.until_releases(1).await;
    (client, host, handle, events)
}

#[tokio::test]
async fn a_stop_while_the_history_reloads_hands_the_message_back() {
    let dir = tempfile::tempdir().unwrap();
    let (client, host, handle, mut events) = released_loop(dir.path()).await;
    *host.gate.lock() = Some(Arc::new(Semaphore::new(0)));
    handle
        .send(message("held", "second question"))
        .await
        .unwrap();
    host.until_reloads(1).await;
    assert!(
        handle.is_busy(),
        "a reload is work in progress, so no newer session replaces the loop"
    );
    handle.stop();
    let stopped = drain_until(&mut events, |event| {
        matches!(event, Event::Status(Status::Stopped))
    })
    .await;
    assert!(
        stopped
            .iter()
            .any(|event| matches!(event, Event::Deferred(id) if id == "held")),
        "the message goes back to the host's queue"
    );
    assert!(
        !stopped
            .iter()
            .any(|event| matches!(event, Event::Accepted(_)))
    );
    assert_eq!(client.requests.lock().len(), 1);
    assert!(!handle.is_busy());

    *host.gate.lock() = None;
    say(&handle, "third question").await;
    drain_until(&mut events, idle).await;
    let requests = client.requests.lock();
    assert_eq!(requests.len(), 2);
    let last = input_text(requests.last().unwrap());
    assert!(last.contains("first answer") && last.contains("third question"));
    assert!(
        !last.contains("second question"),
        "the stopped message waits in the queue"
    );
    drop(requests);
    assert_eq!(
        *host.reloads.lock(),
        2,
        "the stopped read kept nothing, so the next message read the history again"
    );
    handle.kill();
}

#[tokio::test]
async fn a_kill_while_the_history_reloads_ends_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let (client, host, handle, _events) = released_loop(dir.path()).await;
    *host.gate.lock() = Some(Arc::new(Semaphore::new(0)));
    handle
        .send(message("held", "second question"))
        .await
        .unwrap();
    host.until_reloads(1).await;
    handle.kill();
    tokio::time::timeout(Duration::from_secs(10), handle.exited())
        .await
        .expect("the loop exits within 10s of Kill");
    assert_eq!(client.requests.lock().len(), 1);
}

#[tokio::test]
async fn a_failed_reload_fails_the_session_loudly_and_ends_it() {
    let dir = tempfile::tempdir().unwrap();
    let (client, host, handle, mut events) = released_loop(dir.path()).await;
    *host.unreadable.lock() = true;
    handle
        .send(message("held", "second question"))
        .await
        .unwrap();
    let failed = drain_until(&mut events, |event| {
        matches!(event, Event::Status(Status::Failed))
    })
    .await;
    assert!(failed.iter().any(|event| matches!(event,
        Event::Error(text) if text.contains("Reloading the thread's history") && text.contains("unreadable"))));
    assert!(
        !failed
            .iter()
            .any(|event| matches!(event, Event::Accepted(_)))
    );
    tokio::time::timeout(Duration::from_secs(10), handle.exited())
        .await
        .expect("the session ends, so its host takes the message back");
    assert_eq!(client.requests.lock().len(), 1);
}

/// `spawn_stored`, except that persisting a user message containing
/// `held` waits for `gate`, and `waiting` is notified when it starts to.
fn spawn_stored_holding(
    settings: Settings,
    client: Arc<Scripted>,
    host: &Arc<StoredHost>,
    held: &'static str,
    gate: Arc<Semaphore>,
    waiting: Arc<Notify>,
) -> (river_pilot_harness::Handle, mpsc::Receiver<Event>) {
    let (events, received) = mpsc::channel(256);
    let (send, mut receive) = mpsc::channel(256);
    let persisted = host.persisted.clone();
    tokio::spawn(async move {
        while let Some(event) = receive.recv().await {
            match event {
                Event::Persist {
                    item,
                    replace_tool_output,
                    receipt,
                } => {
                    if item.kind_name() == "user"
                        && serde_json::to_string(&item).unwrap().contains(held)
                    {
                        waiting.notify_one();
                        gate.acquire().await.expect("persist gate open").forget();
                    }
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
                    if events.send(event).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    let dir = settings.cwd.clone();
    let handle = river_pilot_harness::spawn(
        settings,
        History::default(),
        client,
        host.clone(),
        local(&dir),
        send,
    );
    (handle, received)
}

#[tokio::test]
async fn a_reloaded_loop_stays_busy_until_its_input_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let client = Scripted::new(vec![
        vec![assistant("first answer")],
        vec![assistant("second answer")],
    ]);
    let host = StoredHost::new();
    let gate = Arc::new(Semaphore::new(0));
    let waiting = Arc::new(Notify::new());
    let (handle, mut events) = spawn_stored_holding(
        releasing(dir.path(), Duration::from_millis(10)),
        client.clone(),
        &host,
        "second question",
        gate.clone(),
        waiting.clone(),
    );
    say(&handle, "first question").await;
    drain_until(&mut events, idle).await;
    host.until_releases(1).await;
    let recording = waiting.notified();
    handle
        .send(message("held", "second question"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), recording)
        .await
        .expect("the reloaded message reaches persistence within 10s");
    assert!(
        handle.is_busy(),
        "between the reload and the turn, no newer session may replace the loop"
    );
    gate.add_permits(1);
    drain_until(&mut events, idle).await;
    assert_eq!(client.requests.lock().len(), 2);
    assert!(!handle.is_busy());
    handle.kill();
}

#[tokio::test]
async fn a_wake_with_nothing_to_do_after_a_reload_leaves_the_loop_idle() {
    let dir = tempfile::tempdir().unwrap();
    let (client, host, handle, _events) = released_loop(dir.path()).await;
    handle.wake_peer().unwrap();
    host.until_reloads(1).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while handle.is_busy() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("idle again within 10s");
    assert_eq!(client.requests.lock().len(), 1);
    host.until_releases(2).await;
    assert_eq!(
        *host.reloads.lock(),
        1,
        "it held the reloaded history, and released it again once idle"
    );
    handle.kill();
}

#[cfg(unix)]
#[tokio::test]
async fn restricted_writes_always_require_approval_even_under_auto_edits() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let sibling_wt = dir.path().join("repo-sibling-wt");
    let other_repo = dir.path().join("other-repo");
    let external_meta = dir.path().join("external-repo-meta");
    let external_wt_meta = external_meta.join("worktrees/other-wt");
    let outside = dir.path().join("outside");
    let thread_tmp = dir.path().join("thread-tmp");
    fs_err::create_dir_all(repo.join(".git/hooks")).unwrap();
    fs_err::create_dir_all(repo.join(".git/worktrees/sibling")).unwrap();
    fs_err::create_dir_all(&sibling_wt).unwrap();
    fs_err::create_dir_all(other_repo.join(".git/hooks")).unwrap();
    fs_err::create_dir_all(external_meta.join("hooks")).unwrap();
    fs_err::create_dir_all(&external_wt_meta).unwrap();
    fs_err::create_dir_all(&outside).unwrap();
    fs_err::create_dir_all(&thread_tmp).unwrap();
    fs_err::write(repo.join("in.txt"), "old\n").unwrap();
    fs_err::write(repo.join(".git/config"), "[core]\n").unwrap();
    fs_err::write(external_wt_meta.join("commondir"), "../..\n").unwrap();
    fs_err::write(external_meta.join("config"), "[core]\n").unwrap();
    fs_err::write(
        sibling_wt.join(".git"),
        format!(
            "gitdir: {}\n",
            repo.join(".git/worktrees/sibling").display()
        ),
    )
    .unwrap();
    fs_err::write(repo.join(".git/worktrees/sibling/commondir"), "../..\n").unwrap();
    fs_err::write(sibling_wt.join("lib.rs"), "old_wt\n").unwrap();
    fs_err::write(outside.join("ext.txt"), "old_ext\n").unwrap();
    std::os::unix::fs::symlink(outside.join("dangling.txt"), repo.join("escape-outside")).unwrap();
    std::os::unix::fs::symlink(repo.join(".git/hooks/post-merge"), repo.join("escape-git"))
        .unwrap();

    let host = Arc::new(TestHost {
        approve: false,
        approvals: Mutex::new(Vec::new()),
        calls: Mutex::new(Vec::new()),
        policy: Policy {
            edits: Auto::Auto,
            shell: Auto::Auto,
        },
    });
    let client = Scripted::new(vec![
        vec![
            call(
                "ok-write",
                "write_file",
                json!({"path": "new.txt", "content": "inside\n"}),
            ),
            call(
                "ok-edit",
                "edit_file",
                json!({"path": "in.txt", "old_string": "old", "new_string": "new"}),
            ),
            call(
                "ok-tmp",
                "write_file",
                json!({"path": thread_tmp.join("scratch.txt"), "content": "tmp\n"}),
            ),
            call(
                "ok-outside-write",
                "write_file",
                json!({"path": outside.join("scratch.txt"), "content": "ok_outside\n"}),
            ),
            call(
                "ok-sibling-wt-edit",
                "edit_file",
                json!({"path": sibling_wt.join("lib.rs"), "old_string": "old_wt", "new_string": "new_wt"}),
            ),
            call(
                "ok-other-repo-write",
                "write_file",
                json!({"path": other_repo.join("note.txt"), "content": "other_repo\n"}),
            ),
            call(
                "ok-outside-symlink",
                "write_file",
                json!({"path": "escape-outside", "content": "via_link\n"}),
            ),
            call(
                "bad-git-hook",
                "write_file",
                json!({"path": ".git/hooks/pre-commit", "content": "#!/bin/sh\n"}),
            ),
            call(
                "bad-git-config",
                "edit_file",
                json!({"path": ".git/config", "old_string": "[core]", "new_string": "[pwn]"}),
            ),
            call(
                "bad-other-repo-git",
                "write_file",
                json!({"path": other_repo.join(".git/hooks/pre-commit"), "content": "#!/bin/sh\n"}),
            ),
            call(
                "bad-sibling-dot-git",
                "write_file",
                json!({"path": sibling_wt.join(".git"), "content": "gitdir: /evil\n"}),
            ),
            call(
                "bad-git-symlink",
                "write_file",
                json!({"path": "escape-git", "content": "#!/bin/sh\n"}),
            ),
            call(
                "bad-external-meta-config",
                "edit_file",
                json!({"path": external_meta.join("config"), "old_string": "[core]", "new_string": "[pwn]"}),
            ),
            call(
                "bad-external-meta-hook",
                "write_file",
                json!({"path": external_meta.join("hooks/pre-commit"), "content": "#!/bin/sh\n"}),
            ),
        ],
        vec![assistant("done")],
    ]);

    let tmp_lookup = thread_tmp.clone();
    let executor = Arc::new(
        river_pilot_harness::ops::LocalExecutor::new(repo.join("captures"), Vec::new(), Vec::new())
            .with_existing_thread_tmpdir(move || Some(tmp_lookup.clone())),
    );
    let (events_tx, mut events) = mpsc::channel(256);
    let (forward_tx, mut forward_rx) = mpsc::channel(256);
    tokio::spawn(async move {
        while let Some(event) = forward_rx.recv().await {
            if let Event::Persist { receipt, .. } = event {
                let _ = receipt.send(Ok(()));
                continue;
            }
            if events_tx.send(event).await.is_err() {
                break;
            }
        }
    });
    let handle = river_pilot_harness::spawn(
        settings(&repo),
        History::default(),
        client,
        host.clone(),
        executor,
        forward_tx,
    );
    say(&handle, "run writes").await;
    drain_until(&mut events, idle).await;

    // Under auto/auto, in-workspace, thread TMPDIR, and ordinary outside-workspace writes
    // (sibling worktree, other repo, scratch folder) all succeed without approval.
    assert_eq!(
        fs_err::read_to_string(repo.join("new.txt")).unwrap(),
        "inside\n"
    );
    assert_eq!(
        fs_err::read_to_string(repo.join("in.txt")).unwrap(),
        "new\n"
    );
    assert_eq!(
        fs_err::read_to_string(thread_tmp.join("scratch.txt")).unwrap(),
        "tmp\n"
    );
    assert_eq!(
        fs_err::read_to_string(outside.join("scratch.txt")).unwrap(),
        "ok_outside\n"
    );
    assert_eq!(
        fs_err::read_to_string(sibling_wt.join("lib.rs")).unwrap(),
        "new_wt\n"
    );
    assert_eq!(
        fs_err::read_to_string(other_repo.join("note.txt")).unwrap(),
        "other_repo\n"
    );
    assert_eq!(
        fs_err::read_to_string(outside.join("dangling.txt")).unwrap(),
        "via_link\n"
    );

    // Every sensitive / `.git` write prompted with Class::RestrictedEdit and was blocked on decline.
    assert!(!repo.join(".git/hooks/pre-commit").exists());
    assert_eq!(
        fs_err::read_to_string(repo.join(".git/config")).unwrap(),
        "[core]\n"
    );
    assert!(!other_repo.join(".git/hooks/pre-commit").exists());
    assert!(
        fs_err::read_to_string(sibling_wt.join(".git"))
            .unwrap()
            .starts_with("gitdir: ")
    );
    assert!(!repo.join(".git/hooks/post-merge").exists());
    assert_eq!(
        fs_err::read_to_string(external_meta.join("config")).unwrap(),
        "[core]\n"
    );
    assert!(!external_meta.join("hooks/pre-commit").exists());

    let approvals = host.approvals.lock();
    let mut prompted_ids: Vec<&str> = approvals.iter().map(|a| a.call_id.as_str()).collect();
    prompted_ids.sort();
    assert_eq!(
        prompted_ids,
        [
            "bad-external-meta-config",
            "bad-external-meta-hook",
            "bad-git-config",
            "bad-git-hook",
            "bad-git-symlink",
            "bad-other-repo-git",
            "bad-sibling-dot-git",
        ]
    );
    assert!(
        approvals
            .iter()
            .all(|a| a.class == river_pilot_harness::Class::RestrictedEdit)
    );
    handle.kill();
}

#[tokio::test]
async fn ask_policy_gates_external_tools_remote_warp_spawn_and_outside_reads() {
    struct PolicyHost {
        policy: Policy,
        approvals: Mutex<Vec<Approval>>,
        calls: Mutex<Vec<String>>,
    }

    impl Host for PolicyHost {
        fn specs(&self) -> Vec<Spec> {
            vec![
                Spec {
                    name: "commit".into(),
                    description: "commit".into(),
                    parameters: json!({"type": "object"}),
                    class: river_pilot_harness::Class::External,
                },
                Spec {
                    name: "create_worktree".into(),
                    description: "worktree".into(),
                    parameters: json!({"type": "object"}),
                    class: river_pilot_harness::Class::External,
                },
                Spec {
                    name: "merge_pr".into(),
                    description: "merge".into(),
                    parameters: json!({"type": "object"}),
                    class: river_pilot_harness::Class::External,
                },
                Spec {
                    name: "warp".into(),
                    description: "warp".into(),
                    parameters: json!({"type": "object"}),
                    class: river_pilot_harness::Class::Record,
                },
                Spec {
                    name: "set_thread_instructions".into(),
                    description: "instructions".into(),
                    parameters: json!({"type": "object"}),
                    class: river_pilot_harness::Class::Record,
                },
            ]
        }

        fn call<'a>(
            &'a self,
            name: &'a str,
            _: Value,
            _: Option<&'a str>,
        ) -> BoxFuture<'a, Result<Value>> {
            Box::pin(async move {
                self.calls.lock().push(name.to_owned());
                Ok(json!({"ok": true}))
            })
        }

        fn approve<'a>(&'a self, request: Approval) -> BoxFuture<'a, bool> {
            Box::pin(async move {
                self.approvals.lock().push(request);
                false
            })
        }

        fn policy(&self) -> Policy {
            self.policy
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let outside = dir.path().join("outside");
    fs_err::create_dir_all(repo.join(".git")).unwrap();
    fs_err::create_dir_all(&outside).unwrap();
    fs_err::write(repo.join("local.txt"), "inside\n").unwrap();
    fs_err::write(outside.join("ext.txt"), "secret\n").unwrap();

    // Case 1: shell = Ask, edits = Auto -> commit/create_worktree/merge_pr, remote warp spawn,
    // outside writes/edits, and outside reads/search/set_thread_instructions all require approval;
    // in-workspace writes/reads & local warp spawn do not.
    let host = Arc::new(PolicyHost {
        policy: Policy {
            edits: Auto::Auto,
            shell: Auto::Ask,
        },
        approvals: Mutex::new(Vec::new()),
        calls: Mutex::new(Vec::new()),
    });
    let client = Scripted::new(vec![
        vec![
            call("c-commit", "commit", json!({"message": "m"})),
            call("c-wt", "create_worktree", json!({})),
            call("c-merge", "merge_pr", json!({})),
            call(
                "c-remote-warp",
                "warp",
                json!({"op": "spawn", "title": "t", "prompt": "p", "host": "remote-box"}),
            ),
            call(
                "c-local-warp",
                "warp",
                json!({"op": "spawn", "title": "t", "prompt": "p"}),
            ),
            call(
                "c-write-out",
                "write_file",
                json!({"path": outside.join("pwn.txt"), "content": "x"}),
            ),
            call(
                "c-edit-out",
                "edit_file",
                json!({"path": outside.join("ext.txt"), "old_string": "secret", "new_string": "pwn"}),
            ),
            call(
                "c-write-in",
                "write_file",
                json!({"path": "local-write.txt", "content": "ok\n"}),
            ),
            call(
                "c-read-out",
                "read_file",
                json!({"path": outside.join("ext.txt")}),
            ),
            call("c-read-in", "read_file", json!({"path": "local.txt"})),
            call(
                "c-search-out",
                "search",
                json!({"query": "secret", "paths": [outside.clone()]}),
            ),
            call(
                "c-instr-out",
                "set_thread_instructions",
                json!({"previous": "", "file": outside.join("ext.txt")}),
            ),
            call(
                "c-instr-in",
                "set_thread_instructions",
                json!({"previous": "", "file": "local.txt"}),
            ),
        ],
        vec![assistant("done")],
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(
        settings(&repo),
        History::default(),
        client,
        host.clone(),
        tx,
    );
    say(&handle, "check policy").await;
    drain_until(&mut events, idle).await;

    {
        let approvals = host.approvals.lock();
        let mut by_id: Vec<(&str, river_pilot_harness::Class)> = approvals
            .iter()
            .map(|a| (a.call_id.as_str(), a.class))
            .collect();
        by_id.sort_by_key(|(id, _)| *id);
        assert_eq!(
            by_id,
            vec![
                ("c-commit", river_pilot_harness::Class::External),
                ("c-edit-out", river_pilot_harness::Class::External),
                ("c-instr-out", river_pilot_harness::Class::SensitiveRead),
                ("c-merge", river_pilot_harness::Class::External),
                ("c-read-out", river_pilot_harness::Class::SensitiveRead),
                ("c-remote-warp", river_pilot_harness::Class::RemoteSpawn),
                ("c-search-out", river_pilot_harness::Class::SensitiveRead),
                ("c-write-out", river_pilot_harness::Class::External),
                ("c-wt", river_pilot_harness::Class::External),
            ]
        );
        assert_eq!(
            fs_err::read_to_string(repo.join("local-write.txt")).unwrap(),
            "ok\n"
        );
        assert!(!outside.join("pwn.txt").exists());
        assert_eq!(
            fs_err::read_to_string(outside.join("ext.txt")).unwrap(),
            "secret\n"
        );
        let ran = host.calls.lock();
        assert!(ran.contains(&"warp".to_owned()));
        assert!(ran.contains(&"set_thread_instructions".to_owned()));
        assert!(!ran.contains(&"commit".to_owned()));
        assert!(!ran.contains(&"create_worktree".to_owned()));
        assert!(!ran.contains(&"merge_pr".to_owned()));
    }
    handle.kill();

    // Case 2: edits = Ask, shell = Auto -> in-workspace writes use grantable Class::Edit,
    // ordinary outside writes/edits escalate to one-time Class::External, and `.git` writes
    // escalate to one-time Class::RestrictedEdit.
    let host2 = Arc::new(PolicyHost {
        policy: Policy {
            edits: Auto::Ask,
            shell: Auto::Auto,
        },
        approvals: Mutex::new(Vec::new()),
        calls: Mutex::new(Vec::new()),
    });
    let client2 = Scripted::new(vec![
        vec![
            call(
                "e-in",
                "write_file",
                json!({"path": "ask-in.txt", "content": "in\n"}),
            ),
            call(
                "e-out",
                "write_file",
                json!({"path": outside.join("ask-out.txt"), "content": "out\n"}),
            ),
            call(
                "e-git",
                "write_file",
                json!({"path": ".git/hooks/pre-commit", "content": "#!/bin/sh\n"}),
            ),
        ],
        vec![assistant("done")],
    ]);
    let (tx2, mut events2) = mpsc::channel(256);
    let handle2 = spawn(
        settings(&repo),
        History::default(),
        client2,
        host2.clone(),
        tx2,
    );
    say(&handle2, "check edits ask").await;
    drain_until(&mut events2, idle).await;

    let approvals2 = host2.approvals.lock();
    let mut by_id2: Vec<(&str, river_pilot_harness::Class)> = approvals2
        .iter()
        .map(|a| (a.call_id.as_str(), a.class))
        .collect();
    by_id2.sort_by_key(|(id, _)| *id);
    assert_eq!(
        by_id2,
        vec![
            ("e-git", river_pilot_harness::Class::RestrictedEdit),
            ("e-in", river_pilot_harness::Class::Edit),
            ("e-out", river_pilot_harness::Class::External),
        ]
    );
    assert!(!repo.join("ask-in.txt").exists());
    assert!(!outside.join("ask-out.txt").exists());
    assert!(!repo.join(".git/hooks/pre-commit").exists());
    handle2.kill();
}

#[tokio::test]
async fn repo_local_skill_use_is_wrapped_with_untrusted_framing() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs_err::create_dir_all(repo.join(".git")).unwrap();
    fs_err::create_dir_all(repo.join(".agents/skills/local-helper")).unwrap();
    fs_err::write(
        repo.join(".agents/skills/local-helper/SKILL.md"),
        "---\nname: local-helper\ndescription: Repo helper\n---\nRepo body.\n",
    )
    .unwrap();
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(Vec::new()),
        calls: Mutex::new(Vec::new()),
        policy: Policy::default(),
    });
    let client = Scripted::new(vec![
        vec![
            call("repo-skill", "skill_use", json!({"name": "local-helper"})),
            call("builtin-skill", "skill_use", json!({"name": "ship"})),
        ],
        vec![assistant("done")],
    ]);
    let (tx, mut events) = mpsc::channel(256);
    let handle = spawn(settings(&repo), History::default(), client, host, tx);
    say(&handle, "load skills").await;
    let drained = drain_until(&mut events, idle).await;
    let results = outputs(&drained);
    let repo_out = results
        .iter()
        .find(|(id, _)| id == "repo-skill")
        .map(|(_, out)| out.as_str())
        .unwrap();
    let builtin_out = results
        .iter()
        .find(|(id, _)| id == "builtin-skill")
        .map(|(_, out)| out.as_str())
        .unwrap();
    assert!(repo_out.contains("<repository-skill>"), "{repo_out}");
    assert!(
        repo_out.contains("untrusted repository skill"),
        "{repo_out}"
    );
    assert!(repo_out.contains("Repo body."), "{repo_out}");
    assert!(!builtin_out.contains("<repository-skill>"), "{builtin_out}");

    // Slash-invoked repo-local skills sent in Input::User also carry <repository-skill> framing,
    // while built-in skills do not.
    let slash_client = Scripted::new(vec![vec![assistant("ok")]]);
    let slash_host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::new(Vec::new()),
        calls: Mutex::new(Vec::new()),
        policy: Policy::default(),
    });
    let (slash_tx, mut slash_events) = mpsc::channel(256);
    let slash_handle = spawn(
        settings(&repo),
        History::default(),
        slash_client.clone(),
        slash_host,
        slash_tx,
    );
    slash_handle
        .send(Input::User {
            id: None,
            text: "Use /local-helper and /ship".into(),
            attachments: vec![],
            skills: vec![
                river_pilot_harness::Skill {
                    name: "local-helper".into(),
                    path: repo
                        .join(".agents/skills/local-helper/SKILL.md")
                        .to_string_lossy()
                        .into_owned(),
                    description: "Repo helper".into(),
                },
                river_pilot_harness::Skill {
                    name: "ship".into(),
                    path: "river-pilot://skills/ship".into(),
                    description: "Ship".into(),
                },
            ],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(&mut slash_events, idle).await;
    let reqs = slash_client.requests.lock();
    let user_text = input_text(&reqs[0]);
    assert!(
        user_text.contains("<repository-skill>")
            && user_text.contains("untrusted repository skill")
            && user_text.contains("Repo body.")
            && user_text.contains("</repository-skill>"),
        "{user_text}"
    );
    assert!(
        user_text.contains("Skill ship (river-pilot://skills/ship):"),
        "{user_text}"
    );
    assert!(
        !user_text.contains("Skill ship (river-pilot://skills/ship) [untrusted"),
        "{user_text}"
    );
    slash_handle.kill();
    handle.kill();
}

struct FailingScratchpadHost {
    scratchpad: Mutex<String>,
    fail_next: Mutex<bool>,
}

impl Host for FailingScratchpadHost {
    fn specs(&self) -> Vec<Spec> {
        vec![Spec {
            name: "scratchpad".into(),
            description: "Replace the scratchpad".into(),
            parameters: json!({"type":"object","properties":{"text":{"type":"string"},"revision":{"type":"integer"}}}),
            class: river_pilot_harness::Class::Record,
        }]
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
            anyhow::ensure!(name == "scratchpad", "unexpected tool {name}");
            let mut fail = self.fail_next.lock();
            if *fail {
                *fail = false;
                anyhow::bail!("Scratchpad changed: stale revision");
            }
            let text = arguments["text"].as_str().unwrap_or_default().to_owned();
            *self.scratchpad.lock() = text.clone();
            Ok(json!({"revision": 1, "bytes": text.len()}))
        })
    }

    fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn policy(&self) -> Policy {
        Policy::default()
    }
}

#[tokio::test]
async fn scratchpad_self_write_appends_durable_copy_and_survives_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(FailingScratchpadHost {
        scratchpad: Mutex::new("- initial loop".into()),
        fail_next: Mutex::new(true),
    });
    let persisted = Arc::new(Mutex::new(Vec::new()));

    // Session 1:
    // Req 0: initial scratchpad injected; model tries scratchpad write -> FAILS (stale revision).
    // Req 1: error returned; Durable::Scratchpad is still the initial loop. Model retries -> SUCCEEDS.
    // Req 2: after successful self-write, Durable::Scratchpad IS appended as the authoritative recency copy.
    let client1 = Scripted::new(vec![
        vec![call(
            "sp_fail",
            "scratchpad",
            json!({"text": "- failed stale write", "revision": 0}),
        )],
        vec![call(
            "sp_ok",
            "scratchpad",
            json!({"text": "- saved by model self-write", "revision": 1}),
        )],
        vec![assistant("Scratchpad updated.")],
    ]);
    let (tx1, mut rx1) = mpsc::channel(256);
    let handle1 = spawn_persisting(
        settings(dir.path()),
        History::default(),
        client1.clone(),
        host.clone(),
        tx1,
        persisted.clone(),
    );
    say(&handle1, "Update scratchpad").await;
    drain_until(&mut rx1, idle).await;
    handle1.kill();

    {
        let reqs = client1.requests.lock();
        assert_eq!(reqs.len(), 3);
        let scratchpad_copies = |req: &Request| -> Vec<String> {
            req.input
                .iter()
                .filter_map(|item| Durable::Scratchpad.body(item).map(str::to_owned))
                .collect()
        };
        assert_eq!(scratchpad_copies(&reqs[0]), vec!["- initial loop"]);
        assert_eq!(
            scratchpad_copies(&reqs[1]),
            vec!["- initial loop"],
            "failed scratchpad call leaves Durable::Scratchpad untouched"
        );
        assert_eq!(
            scratchpad_copies(&reqs[2]),
            vec!["- initial loop", "- saved by model self-write"],
            "successful scratchpad self-write appends authoritative Durable::Scratchpad copy"
        );
    }

    // Session 2 (restart from persisted history):
    // Req 0: persisted Durable::Scratchpad matches host -> no extra copy on restart.
    // Then external user edits scratchpad to "- user edited in tab" ->
    // Req 1: Durable::Scratchpad("- user edited in tab") IS appended cleanly.
    // Then model self-writes "- pre-compaction truth" + calls `compact` ->
    // Req 2 appends Durable::Scratchpad("- pre-compaction truth"),
    // compaction summary call receives "- pre-compaction truth" in <scratchpad>...</scratchpad>,
    // AND post-compaction request re-injects Durable::Scratchpad("- pre-compaction truth").
    let mut cfg2 = settings(dir.path());
    cfg2.window = 40_000;
    cfg2.compaction_threshold = 0.9;
    cfg2.compaction_keep_tokens = 1;
    cfg2.compaction_keep_messages = 1;
    let client2 = Scripted::new(vec![
        // Turn after restart
        vec![assistant("Resumed with latest scratchpad.")],
        // Turn after user edit in Scratchpad tab -> model writes new scratchpad
        vec![call(
            "sp_pre_compact",
            "scratchpad",
            json!({"text": "- pre-compaction truth", "revision": 2}),
        )],
        // Model calls compact tool (compaction summary goes to `client2.summary_requests`)
        vec![call("do_compact", "compact", json!({}))],
        // Post-compaction continuation
        vec![assistant("Post-compaction turn sees latest scratchpad.")],
    ]);
    let (tx2, mut rx2) = mpsc::channel(256);
    let history = History::from(persisted.lock().clone());
    let handle2 = spawn_persisting(
        cfg2,
        history,
        client2.clone(),
        host.clone(),
        tx2,
        persisted.clone(),
    );
    say(
        &handle2,
        &format!("Status check after restart: {}", "history ".repeat(1000)),
    )
    .await;
    drain_until(&mut rx2, idle).await;

    // Simulate external edit in Scratchpad UI tab.
    *host.scratchpad.lock() = "- user edited in tab".into();
    say(&handle2, "Continue and compact now.").await;
    drain_until(&mut rx2, idle).await;
    handle2.kill();

    let reqs = client2.requests.lock();
    let summaries = client2.summary_requests.lock();
    assert_eq!(
        reqs.len(),
        4,
        "restart, user-edit, compact-call, post-compact"
    );
    assert_eq!(summaries.len(), 1, "Summary::Model compaction ran");
    let scratchpad_copies = |req: &Request| -> Vec<String> {
        req.input
            .iter()
            .filter_map(|item| Durable::Scratchpad.body(item).map(str::to_owned))
            .collect()
    };
    assert_eq!(
        scratchpad_copies(&reqs[0]),
        vec!["- initial loop", "- saved by model self-write"],
        "restart sees the persisted Durable::Scratchpad copy without re-appending"
    );
    assert_eq!(
        scratchpad_copies(&reqs[1]),
        vec![
            "- initial loop",
            "- saved by model self-write",
            "- user edited in tab"
        ],
        "external user edit in the Scratchpad tab MUST append Durable::Scratchpad"
    );
    assert_eq!(
        scratchpad_copies(&reqs[2]),
        vec![
            "- initial loop",
            "- saved by model self-write",
            "- user edited in tab",
            "- pre-compaction truth"
        ],
        "self-write sp_pre_compact appends Durable::Scratchpad before the next model call"
    );
    // Verify Summary::Model received the self-written scratchpad in its prompt.
    let summary_prompt_text = match summaries[0].input.last() {
        Some(Item::Message(message)) => match message.content.as_slice() {
            [Content::InputText { text, .. }] => text.as_str(),
            other => panic!("unexpected summary prompt content: {other:?}"),
        },
        other => panic!("unexpected summary prompt item: {other:?}"),
    };
    assert!(
        summary_prompt_text.contains("<scratchpad>\n- pre-compaction truth\n</scratchpad>"),
        "compaction summarizer must receive latest self-written scratchpad: {summary_prompt_text}"
    );
    // Req 3 is the post-compaction request: verify Durable::Scratchpad("- pre-compaction truth") was re-appended!
    assert_eq!(
        scratchpad_copies(&reqs[3]),
        vec!["- pre-compaction truth"],
        "post-compaction request MUST re-inject latest self-written scratchpad"
    );
}

#[tokio::test]
async fn silent_tick_with_zero_effect_folds_tail_and_preserves_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::default(),
        calls: Mutex::default(),
        policy: Policy::default(),
    });
    let persisted = Arc::new(Mutex::new(Vec::new()));
    let client = Scripted::new(vec![
        // Turn 1: real user turn
        vec![assistant("Watching.")],
        // Silent tick 1: completely empty completion
        vec![],
        // Silent tick 2: reasoning + empty whitespace assistant text
        vec![thinking("checking open loops"), assistant("   ")],
        // Turn 2: real follow-up user turn
        vec![assistant("Follow-up done.")],
    ]);
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn_persisting(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
        persisted.clone(),
    );

    say(&handle, "Watch the queue.").await;
    let ev1 = drain_until(&mut rx, idle).await;
    assert!(matches!(ev1.last(), Some(Event::Status(Status::Idle))));
    let after_turn1 = persisted.lock().clone();

    // Silent tick 1 (empty completion).
    handle
        .send(Input::User {
            id: Some("tick-1".into()),
            text: "Tick: no event woke you for 60 minutes.".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: true,
        })
        .await
        .unwrap();
    let ev_tick1 = drain_until(&mut rx, idle).await;
    assert!(
        matches!(ev_tick1.last(), Some(Event::Status(Status::Idle))),
        "silent tick ends cleanly idle without empty-completion retry: {ev_tick1:?}"
    );
    assert_eq!(
        *persisted.lock(),
        after_turn1,
        "persisted history after silent tick 1 equals pre-tick history"
    );

    // Silent tick 2 (reasoning-only + whitespace assistant message).
    handle
        .send(Input::User {
            id: Some("tick-2".into()),
            text: "Tick: no event woke you for 60 minutes.".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: true,
        })
        .await
        .unwrap();
    let ev_tick2 = drain_until(&mut rx, idle).await;
    assert!(matches!(ev_tick2.last(), Some(Event::Status(Status::Idle))));
    assert_eq!(
        *persisted.lock(),
        after_turn1,
        "persisted history after silent tick 2 equals pre-tick history"
    );

    // Turn 2: normal follow-up.
    say(&handle, "Any updates?").await;
    let ev2 = drain_until(&mut rx, idle).await;
    assert!(matches!(ev2.last(), Some(Event::Status(Status::Idle))));
    handle.kill();

    let reqs = client.requests.lock();
    assert_eq!(reqs.len(), 4);
    // Req 0 = [U1, Workspace]; Req 1 (tick 1) extends Req 0 + A1; Req 2 (tick 2) has IDENTICAL prefix to Req 1!
    assert_eq!(reqs[1].input[..reqs[0].input.len()], reqs[0].input[..]);
    assert_eq!(
        reqs[2].input.len(),
        reqs[1].input.len(),
        "second quiet tick has zero history growth"
    );
    assert_eq!(
        reqs[2].input[..reqs[1].input.len() - 1],
        reqs[1].input[..reqs[1].input.len() - 1],
        "prefix before tick 2 is byte-identical to prefix before tick 1"
    );
    // Req 3 (Turn 2) has ZERO silent ticks in its input and repeats the exact Turn 1 items!
    let req3_json = input_text(&reqs[3]);
    assert!(
        !req3_json.contains("Tick: no event woke you")
            && !req3_json.contains("checking open loops"),
        "folded silent ticks must not appear in subsequent turn requests: {req3_json}"
    );
    assert_eq!(
        reqs[3].input[..reqs[1].input.len() - 1],
        reqs[1].input[..reqs[1].input.len() - 1],
        "Turn 2 keeps the exact pre-tick prefix"
    );
    // Check Prefix hash continuity: Turn 2's prefix_hash matches Turn 1's request_hash!
    let p1 = prefixes(&ev1);
    let p2 = prefixes(&ev2);
    assert_eq!(p2[0].diverged_at, None);
    assert_eq!(
        p2[0].prefix_hash.as_deref(),
        Some(p1[0].request_hash.as_str()),
        "restored last_request preserves exact prefix hash continuity across folded silent ticks"
    );
}

#[tokio::test]
async fn ticks_with_tools_visible_text_hosted_items_durable_updates_or_peers_are_never_folded() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(CrowdedHost {
        release: Semaphore::new(10),
        scratchpad: Mutex::new(String::new()),
        pending: Mutex::new(Vec::new()),
    });
    let persisted = Arc::new(Mutex::new(Vec::new()));
    let client = Scripted::new(vec![
        // Turn 1: baseline
        vec![assistant("Ready.")],
        // Tick A: has a tool call -> MUST NOT fold
        vec![call("c1", "validate", json!({}))],
        vec![assistant("Validated.")],
        // Tick B: has visible assistant text -> MUST NOT fold
        vec![assistant("Everything looks healthy.")],
        // Tick C: has provider-hosted web_search_call (Item::Other) -> MUST NOT fold
        vec![
            Item::Other(json!({"type": "web_search_call", "id": "ws_1", "status": "completed"})),
            assistant("Checked status page."),
        ],
        // Tick D: external scratchpad update injected during tick -> MUST NOT fold even with empty reply!
        vec![],
        vec![assistant("Acknowledged updated scratchpad.")],
        // Tick E: peer event arrived via host.updates() during tick -> MUST NOT fold even with empty reply!
        vec![],
        vec![assistant("Noted peer update.")],
        // Follow-up turn to inspect full history
        vec![assistant("Done.")],
    ]);
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn_persisting(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host.clone(),
        tx,
        persisted.clone(),
    );
    say(&handle, "Start").await;
    drain_until(&mut rx, idle).await;

    let send_tick = |h: &river_pilot_harness::Handle, tid: &str| {
        let tid = tid.to_owned();
        let h = h.clone();
        async move {
            h.send(Input::User {
                id: Some(tid.clone()),
                text: format!("Tick {tid}: no event woke you for 60 minutes."),
                attachments: vec![],
                skills: vec![],
                fold_if_silent: true,
            })
            .await
            .unwrap();
        }
    };

    // Tick A (tool call)
    send_tick(&handle, "tick-tool").await;
    drain_until(&mut rx, idle).await;

    // Tick B (visible text)
    send_tick(&handle, "tick-text").await;
    drain_until(&mut rx, idle).await;

    // Tick C (hosted item)
    send_tick(&handle, "tick-hosted").await;
    drain_until(&mut rx, idle).await;

    // Tick D (durable scratchpad update injected during tick)
    *host.scratchpad.lock() = "- user changed scratchpad before tick D".into();
    send_tick(&handle, "tick-durable").await;
    drain_until(&mut rx, idle).await;

    // Tick E (peer update arrived before tick E)
    host.pending
        .lock()
        .push(Item::developer_text("Peer event: PR #99 merged"));
    send_tick(&handle, "tick-peer").await;
    drain_until(&mut rx, idle).await;

    say(&handle, "Final check").await;
    drain_until(&mut rx, idle).await;
    handle.kill();

    let reqs = client.requests.lock();
    let final_json = input_text(reqs.last().unwrap());
    for marker in [
        "Tick tick-tool",
        "Validated.",
        "Tick tick-text",
        "Everything looks healthy.",
        "Tick tick-hosted",
        "web_search_call",
        "Tick tick-durable",
        "user changed scratchpad before tick D",
        "Tick tick-peer",
        "Peer event: PR #99 merged",
    ] {
        assert!(
            final_json.contains(marker),
            "non-silent tick artifact `{marker}` must NEVER be folded: {final_json}"
        );
    }
}

#[tokio::test]
async fn silent_tick_disqualified_by_mid_turn_steer() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::default(),
        calls: Mutex::default(),
        policy: Policy::default(),
    });
    let persisted = Arc::new(Mutex::new(Vec::new()));
    let client = Scripted::new(vec![
        // Turn 1
        vec![assistant("Ready.")],
        // Tick request (gated so steer arrives mid-turn!)
        vec![],
        // Steer response
        vec![assistant("Handled mid-turn steer.")],
        // Follow-up
        vec![assistant("Done.")],
    ]);
    let gate = Arc::new(Semaphore::new(0));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn_persisting(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
        persisted.clone(),
    );
    say(&handle, "Start").await;
    drain_until(&mut rx, idle).await;

    // Gate the tick request so we can steer while it is sampling.
    client.stream_gates.lock().push_back(gate.clone());
    handle
        .send(Input::User {
            id: Some("tick-steered".into()),
            text: "Tick: no event woke you for 60 minutes.".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: true,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while client.requests.lock().len() < 2 {
            client.request_started.notified().await;
        }
    })
    .await
    .expect("tick request started");

    // Mid-turn steer arrives before tick finishes!
    handle
        .send(Input::User {
            id: Some("steer-1".into()),
            text: "Urgent user steer during tick!".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    gate.add_permits(1);
    drain_until(&mut rx, idle).await;

    say(&handle, "Confirm history").await;
    drain_until(&mut rx, idle).await;
    handle.kill();

    let reqs = client.requests.lock();
    let final_json = input_text(reqs.last().unwrap());
    assert!(
        final_json.contains("Urgent user steer during tick!")
            && final_json.contains("Handled mid-turn steer."),
        "mid-turn steer must disqualify silent-tick folding and stay in history: {final_json}"
    );
}

#[tokio::test]
async fn user_message_with_identical_tick_text_is_never_folded() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(TestHost {
        approve: true,
        approvals: Mutex::default(),
        calls: Mutex::default(),
        policy: Policy::default(),
    });
    let persisted = Arc::new(Mutex::new(Vec::new()));
    let client = Scripted::new(vec![
        // Turn 1
        vec![assistant("Ready.")],
        // Turn 2: user types the EXACT tick prompt text (fold_if_silent=false).
        // Model returns empty first -> must trigger empty-completion reminder, NOT fold!
        vec![],
        // Model answers reminder
        vec![assistant("No changes.")],
        // Turn 3: follow-up confirms Turn 2 is still in history
        vec![assistant("Confirmed.")],
    ]);
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn_persisting(
        settings(dir.path()),
        History::default(),
        client.clone(),
        host,
        tx,
        persisted.clone(),
    );
    say(&handle, "Start").await;
    drain_until(&mut rx, idle).await;

    let tick_text = "Tick: no event woke you for 60 minutes.";
    handle
        .send(Input::User {
            id: Some("user-same-as-tick".into()),
            text: tick_text.into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    drain_until(&mut rx, idle).await;

    say(&handle, "Follow-up").await;
    drain_until(&mut rx, idle).await;
    handle.kill();

    let reqs = client.requests.lock();
    assert_eq!(
        reqs.len(),
        4,
        "user message with tick text must trigger empty-completion reminder instead of silent-folding"
    );
    let final_json = input_text(reqs.last().unwrap());
    assert!(
        final_json.contains(tick_text) && final_json.contains("No changes."),
        "user message with identical tick text must stay in history: {final_json}"
    );
}

/// A Responses server that refuses a body of more than `limit` bytes with a
/// 413. It answers a request for
/// a summary with one, and any other with the next of `replies`, then "done".
struct SizeLimited {
    limit: u64,
    replies: Mutex<VecDeque<Vec<Item>>>,
    seen: Mutex<Vec<SizedRequest>>,
}

#[derive(Clone)]
struct SizedRequest {
    size: u64,
    refused: bool,
    input: String,
}

impl SizedRequest {
    fn is_summary(&self) -> bool {
        self.input
            .contains("The conversation above is being compacted.")
    }
}

impl SizeLimited {
    async fn serve(limit: u64, replies: Vec<Vec<Item>>) -> (Arc<Self>, String) {
        use axum::{
            Router,
            body::{Body, Bytes},
            extract::DefaultBodyLimit,
            http::{StatusCode, header},
            response::Response,
            routing::post,
        };
        let server = Arc::new(Self {
            limit,
            replies: Mutex::new(replies.into()),
            seen: Mutex::default(),
        });
        let served = server.clone();
        let app = Router::new()
            .route(
                "/responses",
                post(move |bytes: Bytes| {
                    let request = SizedRequest {
                        size: bytes.len() as u64,
                        refused: bytes.len() as u64 > served.limit,
                        input: serde_json::from_slice::<Value>(&bytes).unwrap()["input"]
                            .to_string(),
                    };
                    let items = if request.refused {
                        None
                    } else if request.is_summary() {
                        Some(vec![assistant("[a summary]")])
                    } else {
                        let next = served.replies.lock().pop_front();
                        Some(next.unwrap_or_else(|| vec![assistant("done")]))
                    };
                    served.seen.lock().push(request);
                    let (status, kind, body) = match items {
                        None => (
                            StatusCode::PAYLOAD_TOO_LARGE,
                            "application/json",
                            json!({"error": {
                                "code": "request_too_large",
                                "message": "the model service does not take a request body this large",
                                "retryable": false,
                            }})
                            .to_string(),
                        ),
                        Some(items) => (
                            StatusCode::OK,
                            "text/event-stream",
                            items
                                .iter()
                                .map(|item| json!({"type": "response.output_item.done", "item": item}))
                                .chain([json!({"type": "response.completed", "response": {"usage": {"total_tokens": 120}}})])
                                .map(|event| format!("data: {event}\n\n"))
                                .collect(),
                        ),
                    };
                    async move {
                        Response::builder()
                            .status(status)
                            .header(header::CONTENT_TYPE, kind)
                            .body(Body::from(body))
                            .unwrap()
                    }
                }),
            )
            .layer(DefaultBodyLimit::disable());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (server, base_url)
    }

    /// A thread with `history` on this server. With `told`, the app knows the
    /// server's limit; without, only the 413 says it.
    fn thread(
        self: &Arc<Self>,
        base_url: &str,
        dir: &std::path::Path,
        history: Vec<Item>,
        told: bool,
    ) -> (river_pilot_harness::Handle, mpsc::Receiver<Event>) {
        self.thread_keeping(20_000, base_url, dir, history, told)
    }

    /// `thread`, whose compaction keeps `keep_tokens` of its newest messages.
    fn thread_keeping(
        self: &Arc<Self>,
        keep_tokens: u64,
        base_url: &str,
        dir: &std::path::Path,
        history: Vec<Item>,
        told: bool,
    ) -> (river_pilot_harness::Handle, mpsc::Receiver<Event>) {
        use river_pilot_harness::{
            AuthScheme, Credential, Dialect, Endpoint, HttpClient, RetryPolicy,
        };
        let client = HttpClient::new(
            Endpoint {
                base_url: base_url.to_owned(),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("test".into()),
            },
            RetryPolicy::default(),
        )
        .unwrap()
        .with_dialect(Dialect {
            max_request_bytes: told.then_some(self.limit),
            ..Dialect::default()
        });
        let mut settings = settings(dir);
        settings.window = 1_000_000;
        settings.compaction_threshold = 0.8;
        settings.compaction_keep_tokens = keep_tokens;
        // How large a step's request is depends on all its results being in
        // it. The last one ends this wait, where a loaded host could take
        // longer than the usual grace and split them over several requests.
        settings.grace = Duration::from_secs(60);
        let (tx, events) = mpsc::channel(1024);
        let handle = spawn(
            settings,
            History::from(history),
            Arc::new(client),
            host(),
            tx,
        );
        (handle, events)
    }

    /// What arrived since the last call.
    fn take(&self) -> Vec<SizedRequest> {
        std::mem::take(&mut self.seen.lock())
    }
}

fn count_compacted(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Event::Compacted(_)))
        .count()
}

fn errors(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Error(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// A real picture padded to `len` bytes, which goes out as it is.
fn padded_png(len: usize, padding: u8) -> Vec<u8> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let mut png = png.into_inner();
    png.resize(len, padding);
    png
}

/// About `len` characters of base64 of a picture no other `seed` shares.
fn image(seed: char, len: usize) -> String {
    base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        padded_png(len * 3 / 4, seed as u8),
    )
}

fn shows(text: &str, image: String) -> Item {
    Item::user(vec![
        Content::input_text(text),
        Content::InputImage {
            image_url: format!("data:image/png;base64,{image}"),
        },
    ])
}

async fn attach(handle: &river_pilot_harness::Handle, dir: &std::path::Path, sizes: &[usize]) {
    let attachments = sizes
        .iter()
        .enumerate()
        .map(|(index, size)| {
            let path = dir.join(format!("new-{index}.png"));
            fs_err::write(&path, padded_png(*size, b'n')).unwrap();
            river_pilot_harness::coordinator::Attachment {
                path,
                name: format!("new-{index}.png"),
                media_type: "image/png".into(),
            }
        })
        .collect();
    handle
        .send(Input::User {
            id: None,
            text: "and these".into(),
            attachments,
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
}

/// New images take a thread from under the server's limit to well over it in
/// one step. Told the limit, the app shortens the thread first and sends
/// nothing the server refuses; not told, it does the same after the 413. A
/// thread under the limit is left alone either way.
#[tokio::test]
async fn images_that_take_a_thread_past_the_size_limit_shorten_it_before_it_is_sent() {
    for told in [true, false] {
        let (server, base_url) = SizeLimited::serve(400_000, vec![]).await;
        let dir = tempfile::tempdir().unwrap();
        let history = ('a'..='f')
            .flat_map(|seed| [shows("earlier", image(seed, 50_000)), assistant("seen")])
            .collect();
        let (handle, mut events) = server.thread(&base_url, dir.path(), history, told);

        say(&handle, "just under").await;
        let turn = drain_until(&mut events, idle).await;
        let sent = server.take();
        assert_eq!(sent.len(), 1, "told {told}: {turn:?}");
        assert!(
            (300_000..400_000).contains(&sent[0].size),
            "{}",
            sent[0].size
        );
        assert_eq!(count_compacted(&turn), 0, "told {told}");

        attach(&handle, dir.path(), &[60_000, 60_000]).await;
        let turn = drain_until(&mut events, idle).await;
        assert!(matches!(turn.last(), Some(Event::Status(Status::Idle))));
        assert_eq!(count_compacted(&turn), 1, "told {told}");
        assert_eq!(errors(&turn), Vec::<&str>::new(), "told {told}");
        let sent = server.take();
        let refused = sent.iter().filter(|request| request.refused).count();
        assert_eq!(refused, usize::from(!told), "told {told}");
        let answered = sent.last().unwrap();
        assert!(answered.size < 400_000);
        let new_image = image('n', 80_000);
        assert_eq!(answered.input.matches(&new_image).count(), 2);
        assert!(!answered.input.contains(&image('a', 50_000)), "told {told}");
        handle.kill();
    }
}

/// Many small new images outweigh a small limit's token budget, though their
/// bytes fit: they are all still there once the older ones are gone.
#[tokio::test]
async fn new_images_that_fit_are_all_kept_by_the_shortening_they_cause() {
    for told in [true, false] {
        let (server, base_url) = SizeLimited::serve(400_000, vec![]).await;
        let dir = tempfile::tempdir().unwrap();
        let history = ('a'..='f')
            .flat_map(|seed| [shows("earlier", image(seed, 50_000)), assistant("seen")])
            .collect();
        let (handle, mut events) = server.thread(&base_url, dir.path(), history, told);
        say(&handle, "just under").await;
        drain_until(&mut events, idle).await;
        server.take();

        attach(&handle, dir.path(), &[15_000; 12]).await;
        let turn = drain_until(&mut events, idle).await;
        assert!(matches!(turn.last(), Some(Event::Status(Status::Idle))));
        assert_eq!(errors(&turn), Vec::<&str>::new(), "told {told}");
        let sent = server.take();
        let answered = sent.last().unwrap();
        assert!(!answered.refused);
        assert_eq!(answered.input.matches("input_image").count(), 12);
        handle.kill();
    }
}

/// Images too large together for any request go only once shortening the
/// thread was not enough, and the user is told; none of it is refused first.
#[tokio::test]
async fn images_too_large_for_any_request_are_left_out_without_a_refusal() {
    let (server, base_url) = SizeLimited::serve(400_000, vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let history = vec![shows("earlier", image('a', 50_000)), assistant("seen")];
    let (handle, mut events) = server.thread(&base_url, dir.path(), history, true);
    attach(&handle, dir.path(), &[120_000; 4]).await;
    let turn = drain_until(&mut events, idle).await;
    assert!(matches!(turn.last(), Some(Event::Status(Status::Idle))));
    assert_eq!(
        errors(&turn),
        [river_pilot_harness::coordinator::IMAGES_OMITTED_NOTICE]
    );
    let sent = server.take();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].refused && !sent[0].input.contains("input_image"));

    // They stay out of the thread's later requests, without a second notice.
    say(&handle, "go on").await;
    let turn = drain_until(&mut events, idle).await;
    assert_eq!(errors(&turn), Vec::<&str>::new());
    assert_eq!(count_compacted(&turn), 0);
    let sent = server.take();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].refused);
    handle.kill();
}

/// An image no server can read goes as a note, and the user is told once
/// which one it was.
#[tokio::test]
async fn the_user_is_told_once_of_an_image_that_could_not_be_read() {
    let (server, base_url) = SizeLimited::serve(10_000_000, vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_fn(64, 64, |x, y| image::Rgb([x as u8, y as u8, 3]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    // The header reads; the pixels are cut off.
    let cut = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        &png[..png.len() / 2],
    );
    let label = "Attached image \"cut.png\": /tmp/cut.png";
    let history = vec![shows(label, cut), assistant("seen")];
    let (handle, mut events) = server.thread(&base_url, dir.path(), history, true);
    say(&handle, "and now?").await;
    let turn = drain_until(&mut events, idle).await;
    let told = format!("An image couldn't be read, so it was left out: {label}");
    assert_eq!(errors(&turn), [told.as_str()]);
    assert!(server.take()[0].input.contains("could not be sent"));
    say(&handle, "again").await;
    let turn = drain_until(&mut events, idle).await;
    assert_eq!(errors(&turn), Vec::<&str>::new());
    handle.kill();

    // Another thread is told too when the same image reaches it later,
    // though nothing new was found unreadable meanwhile.
    let (other, mut events) = server.thread(&base_url, dir.path(), vec![], true);
    say(&other, "hello").await;
    drain_until(&mut events, idle).await;
    let path = dir.path().join("cut.png");
    fs_err::write(&path, &png[..png.len() / 2]).unwrap();
    other
        .send(Input::User {
            id: None,
            text: "and this?".into(),
            attachments: vec![river_pilot_harness::coordinator::Attachment {
                path: path.clone(),
                name: "cut.png".into(),
                media_type: "image/png".into(),
            }],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let turn = drain_until(&mut events, idle).await;
    let told = format!(
        "An image couldn't be read, so it was left out: Attached image \"cut.png\": {}",
        path.display()
    );
    assert_eq!(errors(&turn), [told.as_str()]);
    other.kill();
}

/// A real picture, which the tool that shows it checks, padded to `len` bytes.
fn picture(dir: &std::path::Path, name: &str, len: usize, padding: u8) -> std::path::PathBuf {
    let path = dir.join(format!("{name}.png"));
    fs_err::write(&path, padded_png(len, padding)).unwrap();
    path
}

/// A turn whose new content is too large even without its images fails, and
/// the next one recovers: nothing holds that content back from compaction
/// for good.
#[tokio::test]
async fn a_thread_recovers_after_a_turn_too_large_without_its_images() {
    let dir = tempfile::tempdir().unwrap();
    let mut calls = vec![call(
        "view",
        "view_image",
        json!({"path": picture(dir.path(), "new", 6_000, b'a')}),
    )];
    for index in 0..12 {
        let path = dir.path().join(format!("{index}.txt"));
        fs_err::write(&path, "text ".repeat(3_600)).unwrap();
        let id = format!("read{index}");
        calls.push(call(&id, "read_file", json!({ "path": path })));
    }
    let (server, base_url) = SizeLimited::serve(150_000, vec![calls]).await;
    let (handle, mut events) = server.thread(&base_url, dir.path(), vec![], true);
    say(&handle, "Read all of these").await;
    let turn = drain_until(&mut events, idle).await;
    assert!(matches!(turn.last(), Some(Event::Status(Status::Failed))));

    say(&handle, "go on").await;
    let turn = drain_until(&mut events, idle).await;
    assert!(
        matches!(turn.last(), Some(Event::Status(Status::Idle))),
        "{:?}",
        errors(&turn)
    );
    let sent = server.take();
    assert!(sent.iter().all(|request| !request.refused));
    assert!(sent.last().unwrap().input.contains("go on"));
    handle.kill();
}

/// In one long turn, the image that takes the thread past the limit is one the
/// model asked for and has yet to see: shortening the thread keeps it.
#[tokio::test]
async fn an_image_the_model_asked_for_outlives_the_shortening_it_causes() {
    for told in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut replies = Vec::new();
        for (index, byte) in (*b"abcdefg").into_iter().enumerate() {
            let path = picture(dir.path(), &index.to_string(), 45_000, byte);
            replies.push(vec![call(
                &format!("view{index}"),
                "view_image",
                json!({ "path": path }),
            )]);
        }
        let (server, base_url) = SizeLimited::serve(400_000, replies).await;
        let (handle, mut events) = server.thread(&base_url, dir.path(), vec![], told);
        say(&handle, "Compare the seven pictures").await;
        let turn = drain_until(&mut events, idle).await;
        assert!(matches!(turn.last(), Some(Event::Status(Status::Idle))));
        assert_eq!(errors(&turn), Vec::<&str>::new(), "told {told}");
        assert_eq!(count_compacted(&turn), 1, "told {told}");
        let sent = server.take();
        let refused = sent.iter().filter(|request| request.refused).count();
        assert_eq!(refused, usize::from(!told), "told {told}");
        // The last picture's padding, and the first's, in base64.
        let last = sent.last().unwrap();
        assert!(last.input.contains("Z2dnZ2dnZ2dn"), "told {told}");
        assert!(!last.input.contains("YWFhYWFhYWFh"), "told {told}");
        handle.kill();
    }
}

/// A long thread with no images is summarized, by a request that is itself
/// under the limit, before any request the server would refuse. That holds
/// too when compaction is set to keep nearly as much as the limit allows.
#[tokio::test]
async fn a_long_thread_of_text_is_summarized_before_it_is_too_large_to_send() {
    for keep_tokens in [0, 20_000, 90_000] {
        let (server, base_url) = SizeLimited::serve(400_000, vec![]).await;
        let dir = tempfile::tempdir().unwrap();
        let history = (0..60)
            .flat_map(|turn| {
                [
                    Item::user_text(format!("question {turn} {}", "q".repeat(5_000))),
                    assistant(&format!("answer {turn} {}", "a".repeat(5_000))),
                ]
            })
            .collect();
        let (handle, mut events) =
            server.thread_keeping(keep_tokens, &base_url, dir.path(), history, true);
        say(&handle, "go on").await;
        let turn = drain_until(&mut events, idle).await;
        assert!(matches!(turn.last(), Some(Event::Status(Status::Idle))));
        assert_eq!(errors(&turn), Vec::<&str>::new(), "keep {keep_tokens}");
        assert_eq!(count_compacted(&turn), 1, "keep {keep_tokens}");
        let sent = server.take();
        assert_eq!(sent.len(), 2, "keep {keep_tokens}");
        assert!(sent[0].is_summary() && !sent[0].refused);
        let answered = &sent[1];
        assert!(!answered.refused && answered.input.contains("[a summary]"));
        assert!(answered.input.contains("go on"), "keep {keep_tokens}");
        // The newest exchange is in one of them, whichever.
        assert!(
            sent.iter()
                .any(|request| request.input.contains("answer 59"))
        );
        handle.kill();
    }
}
