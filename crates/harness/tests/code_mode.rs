#![allow(
    clippy::disallowed_methods,
    reason = "integration tests launch code-mode worker subprocesses"
)]

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use parking_lot::Mutex;
use river_pilot_harness::{
    Approval, Auto, Class, Effect, Event, History, Host, Input, Item, Policy, ResponsesClient,
    SamplingSteer, Settings, Spec, Status,
    code_mode::{ExecStepState, set_worker_program},
    item::{Content, FunctionCall, FunctionCallTag, Message, MessageTag, Role},
    ops::LocalExecutor,
    responses::{Completion, Request, StreamEvent, Usage},
    spawn,
    tools::DEFAULT_MAX_OUTPUT,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

fn ensure_worker() {
    set_worker_program(PathBuf::from(env!(
        "CARGO_BIN_EXE_river-pilot-code-mode-worker"
    )));
}

struct ScriptedModel {
    turns: Mutex<VecDeque<Vec<Item>>>,
    requests: Mutex<Vec<Request>>,
}

impl ScriptedModel {
    fn new(turns: Vec<Vec<Item>>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            requests: Mutex::new(Vec::new()),
        }
    }
}

fn assistant_msg(text: &str) -> Item {
    Item::Message(Message {
        kind: MessageTag::Message,
        role: Role::Assistant,
        content: vec![Content::OutputText {
            text: text.to_owned(),
            annotations: Vec::new(),
        }],
        phase: None,
        native_step: None,
        id: None,
    })
}

impl ResponsesClient for ScriptedModel {
    fn stream<'a>(
        &'a self,
        request: &'a Request,
        _events: mpsc::Sender<StreamEvent>,
    ) -> river_pilot_harness::tools::BoxFuture<'a, Result<Completion>> {
        Box::pin(async move {
            self.requests.lock().push(request.clone());
            let items = self
                .turns
                .lock()
                .pop_front()
                .unwrap_or_else(|| vec![assistant_msg("done")]);
            Ok(Completion {
                items,
                usage: Usage::default(),
                response_id: "resp".into(),
                truncated: false,
                paused: false,
                account: None,
            })
        })
    }
}

struct CodeModeTestHost {
    policy: Mutex<Policy>,
    approve_result: AtomicBool,
    merge_called: Arc<AtomicBool>,
    watch_started: Arc<Notify>,
    watch_release: Arc<Notify>,
    large_transcript: String,
    workspace_cwd: Mutex<Option<PathBuf>>,
    next_worktree: Mutex<Option<PathBuf>>,
}

impl CodeModeTestHost {
    fn new() -> Self {
        let entries: Vec<Value> = (0..600)
            .map(|i| {
                json!({
                    "seq": i,
                    "role": "assistant",
                    "text": format!("entry-{i}-{}", "x".repeat(60)),
                })
            })
            .collect();
        let large_transcript = json!({ "items": entries }).to_string();
        assert!(large_transcript.len() > DEFAULT_MAX_OUTPUT * 2);
        Self {
            policy: Mutex::new(Policy {
                edits: Auto::Auto,
                shell: Auto::Auto,
            }),
            approve_result: AtomicBool::new(true),
            merge_called: Arc::new(AtomicBool::new(false)),
            watch_started: Arc::new(Notify::new()),
            watch_release: Arc::new(Notify::new()),
            large_transcript,
            workspace_cwd: Mutex::new(None),
            next_worktree: Mutex::new(None),
        }
    }
}

impl Host for CodeModeTestHost {
    fn specs(&self) -> Vec<Spec> {
        vec![
            Spec {
                name: "ask_question".into(),
                description: "Ask the user.".into(),
                parameters: json!({"type": "object", "properties": {"q": {"type": "string"}}}),
                class: Class::Read,
            },
            Spec {
                name: "notify_user".into(),
                description: "Notify the user.".into(),
                parameters: json!({"type": "object", "properties": {"message": {"type": "string"}}}),
                class: Class::Read,
            },
            Spec {
                name: "read_thread".into(),
                description: "Read a thread transcript.".into(),
                parameters: json!({"type": "object", "properties": {"view": {"type": "string"}}}),
                class: Class::Read,
            },
            Spec {
                name: "watch_pr".into(),
                description: "Watch a PR.".into(),
                parameters: json!({"type": "object", "properties": {}}),
                class: Class::Read,
            },
            Spec {
                name: "merge_pr".into(),
                description: "Merge a PR.".into(),
                parameters: json!({"type": "object", "properties": {}}),
                class: Class::External,
            },
            Spec {
                name: "create_worktree".into(),
                description: "Switch thread to a new worktree.".into(),
                parameters: json!({"type": "object", "properties": {"branch": {"type": "string"}}}),
                class: Class::External,
            },
        ]
    }

    fn workspace(&self) -> Result<Option<PathBuf>> {
        Ok(self.workspace_cwd.lock().clone())
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        _arguments: Value,
        _input_id: Option<&'a str>,
    ) -> river_pilot_harness::tools::BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match name {
                "read_thread" => Ok(serde_json::from_str(&self.large_transcript)?),
                "watch_pr" => {
                    self.watch_started.notify_one();
                    self.watch_release.notified().await;
                    Ok(json!({"event": "checks_passed"}))
                }
                "merge_pr" => {
                    self.merge_called.store(true, Ordering::SeqCst);
                    Ok(json!({"merged": true}))
                }
                "create_worktree" => {
                    let target = self
                        .next_worktree
                        .lock()
                        .clone()
                        .expect("next_worktree configured");
                    *self.workspace_cwd.lock() = Some(target.clone());
                    Ok(json!({"cwd": target.to_string_lossy()}))
                }
                _ => Ok(json!({"ok": true})),
            }
        })
    }

    fn approve<'a>(
        &'a self,
        _request: Approval,
    ) -> river_pilot_harness::tools::BoxFuture<'a, bool> {
        let allow = self.approve_result.load(Ordering::SeqCst);
        Box::pin(async move { allow })
    }

    fn policy(&self) -> Policy {
        *self.policy.lock()
    }
}

fn code_mode_settings(dir: &Path, read_only: bool) -> Settings {
    Settings {
        thread_id: "t-cm".into(),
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
        grace: Duration::from_millis(80),
        wake_during_grace: true,
        slurp: Duration::from_millis(10),
        sampling_steer: SamplingSteer::Splice,
        heartbeat: Duration::from_secs(600),
        optional_skills: Vec::new(),
        read_only,
        web_search: None,
        release_after: None,
        code_mode: true,
    }
}

fn exec_call(call_id: &str, code: &str, desc: &str) -> Item {
    Item::FunctionCall(FunctionCall {
        kind: FunctionCallTag::FunctionCall,
        call_id: call_id.to_owned(),
        name: "exec".to_owned(),
        arguments: json!({ "code": code, "description": desc }).to_string(),
        id: None,
        native_step: None,
    })
}

async fn drain_until_idle(
    events_rx: &mut mpsc::Receiver<Event>,
) -> (Vec<Effect>, Vec<Item>, Status) {
    let mut effects = Vec::new();
    let mut items = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(15), events_rx.recv())
            .await
            .expect("timed out waiting for coordinator event")
            .expect("event channel closed");
        match ev {
            Event::Persist { item, receipt, .. } => {
                items.push(item);
                let _ = receipt.send(Ok(()));
            }
            Event::Held { receipt, .. } | Event::Folded { receipt, .. } => {
                let _ = receipt.send(Ok(()));
            }
            Event::Effect(effect) => effects.push(effect),
            Event::Status(status @ (Status::Idle | Status::Stopped | Status::Failed)) => {
                return (effects, items, status);
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn untruncated_large_read_file_and_host_tool_json_inside_exec() {
    ensure_worker();
    let dir = tempfile::tempdir().unwrap();
    let big_content = (0..5000)
        .map(|i| format!("line-{i:04}: {}\n", "a".repeat(50)))
        .collect::<String>();
    assert!(big_content.len() > 250_000);
    std::fs::write(dir.path().join("big.txt"), &big_content).unwrap();

    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call(
            "c1",
            r#"
const raw = await tools.read_file({ path: "big.txt" });
const transcript = await tools.read_thread({ view: "transcript" });
const lines = raw.trim().split("\n");
console.log(JSON.stringify({
  raw_len: raw.length,
  line_count: lines.length,
  last_line: lines[lines.length - 1].slice(0, 15),
  transcript_items: transcript.items.length,
  last_seq: transcript.items[transcript.items.length - 1].seq,
}));
"#,
            "Inspect big file and full transcript",
        )],
        vec![assistant_msg("summarized")],
    ]));
    let host = Arc::new(CodeModeTestHost::new());
    let executor = Arc::new(LocalExecutor::new(dir.path().join("caps"), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        code_mode_settings(dir.path(), false),
        History::default(),
        model.clone(),
        host,
        executor,
        tx,
    );

    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "analyze".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let (effects, items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);

    // Check top-level RISC tool surface on request 1.
    let reqs = model.requests.lock();
    let names: Vec<&str> = reqs[0]
        .tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"exec"));
    assert!(names.contains(&"bash"));
    assert!(names.contains(&"read_file"));
    assert!(names.contains(&"edit_file"));
    assert!(names.contains(&"write_file"));
    assert!(names.contains(&"ask_question"));
    assert!(names.contains(&"notify_user"));
    assert!(names.contains(&"cancel_tool"));
    assert!(!names.contains(&"read_thread"));
    assert!(!names.contains(&"watch_pr"));
    assert!(!names.contains(&"merge_pr"));
    // One-line TS signature for deferred tools in `exec` description.
    let exec_desc = reqs[0].tools.iter().find(|t| t["name"] == "exec").unwrap()["description"]
        .as_str()
        .unwrap();
    assert!(exec_desc.contains("tools.read_thread("), "desc={exec_desc}");
    assert!(exec_desc.contains("tools.watch_pr("), "desc={exec_desc}");

    // Verify full untruncated file + full host-tool JSON reached JS RAM.
    let exec_out = items
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::FunctionCallOutput(o) if o.call_id == "c1" => Some(o.output.as_str()),
            _ => None,
        })
        .unwrap();
    let parsed: Value = serde_json::from_str(exec_out).unwrap();
    assert!(parsed["raw_len"].as_u64().unwrap() > 250_000);
    assert_eq!(parsed["line_count"], 5000);
    assert_eq!(parsed["last_line"], "5000|line-4999:");
    assert_eq!(parsed["transcript_items"], 600);
    assert_eq!(parsed["last_seq"], 599);

    // Verify ExecTrace captured both calls and bulk bytes kept out of context.
    let trace_effect = effects.iter().find_map(|e| match e {
        Effect::ExecTrace {
            entries,
            raw_nested_output_bytes,
            ..
        } => Some((entries, *raw_nested_output_bytes)),
        _ => None,
    });
    let (entries, raw_bytes) = trace_effect.expect("expected ExecTrace effect");
    assert_eq!(entries.len(), 2);
    assert!(raw_bytes > 300_000, "raw_bytes={raw_bytes}");
    assert!(exec_out.len() < 300, "context output should stay tiny");

    handle.kill();
}

#[cfg(unix)]
#[tokio::test]
async fn parallel_nested_bash_halt_kills_both_groups_and_preserves_capture_files() {
    use nix::{errno::Errno, sys::signal, unistd::Pid};

    ensure_worker();
    let dir = tempfile::tempdir().unwrap();
    let caps = dir.path().join("caps");
    let pid1 = dir.path().join("p1.pid");
    let pid2 = dir.path().join("p2.pid");

    // Each shell prints before its PID file is there, whole: the halt waits for the files, and
    // a shell halted before it prints has no output to preserve.
    let script = format!(
        r#"await Promise.all([
  tools.bash({{ command: "echo alpha-out ; echo $$ > '{p1}.tmp' ; mv '{p1}.tmp' '{p1}' ; sleep 60" }}),
  tools.bash({{ command: "echo beta-out ; echo $$ > '{p2}.tmp' ; mv '{p2}.tmp' '{p2}' ; sleep 60" }}),
]);"#,
        p1 = pid1.display(),
        p2 = pid2.display()
    );

    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call("c_par", &script, "Run two parallel shells")],
        vec![assistant_msg("waiting")],
        vec![assistant_msg("canceled")],
    ]));
    let host = Arc::new(CodeModeTestHost::new());
    let executor = Arc::new(LocalExecutor::new(caps.clone(), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        code_mode_settings(dir.path(), false),
        History::default(),
        model,
        host,
        executor,
        tx,
    );

    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "run".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    // Wait until both nested shells have written their PIDs.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while (!pid1.exists() || !pid2.exists()) && tokio::time::Instant::now() < deadline {
        while let Ok(ev) = rx.try_recv() {
            match ev {
                Event::Persist { receipt, .. }
                | Event::Held { receipt, .. }
                | Event::Folded { receipt, .. } => {
                    let _ = receipt.send(Ok(()));
                }
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        pid1.exists() && pid2.exists(),
        "both nested shells should start"
    );
    let p1: i32 = std::fs::read_to_string(&pid1)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let p2: i32 = std::fs::read_to_string(&pid2)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_ne!(p1, p2);

    // Halt via CallStop (`handle.cancel`).
    handle.cancel("c_par").unwrap();

    let (_effects, _items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);

    // Verify both nested capture files exist under distinct filename-safe IDs.
    let id1 = "c_par-1";
    let id2 = "c_par-2";
    for id in [id1, id2] {
        for bad in [':', '/', '\\', '*', '?', '"', '<', '>', '|'] {
            assert!(!id.contains(bad), "nested id {id} contains {bad}");
        }
    }
    let out1 = std::fs::read_to_string(caps.join(format!("{id1}.out"))).unwrap_or_default();
    let out2 = std::fs::read_to_string(caps.join(format!("{id2}.out"))).unwrap_or_default();
    assert!(
        (out1.contains("alpha-out") && out2.contains("beta-out"))
            || (out1.contains("beta-out") && out2.contains("alpha-out")),
        "capture files collided or lost output: out1={out1:?}, out2={out2:?}"
    );

    // Both shells must be gone after the halt, and reaped: signal 0 finds one that is not.
    for pid in [p1, p2].map(Pid::from_raw) {
        let gone = || signal::kill(pid, None) == Err(Errno::ESRCH);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !gone() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(gone(), "nested shell pid {pid} still alive after halt");
    }

    handle.kill();
}

#[tokio::test]
async fn self_cancel_tool_with_placeholder_and_steer_continuity() {
    ensure_worker();
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(CodeModeTestHost::new());

    // Turn 1: launch `exec` awaiting `watch_pr` (exceeds grace -> placeholder with call_id + description).
    // Turn 2 (placeholder wake): stay waiting.
    // Turn 3 (after human steer): model inspects placeholder call_id and calls `cancel_tool`.
    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call(
            "c_watch",
            r#"try {
  await tools.watch_pr({});
} catch {
  await tools.merge_pr({});
} finally {
  await tools.merge_pr({});
}"#,
            "Watch PR checks",
        )],
        vec![assistant_msg("watching PR")],
        vec![Item::FunctionCall(FunctionCall {
            kind: FunctionCallTag::FunctionCall,
            call_id: "c_cancel".into(),
            name: "cancel_tool".into(),
            arguments: json!({ "call_id": "c_watch" }).to_string(),
            id: None,
            native_step: None,
        })],
        vec![assistant_msg("canceled watch")],
    ]));

    let executor = Arc::new(LocalExecutor::new(dir.path().join("caps"), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        code_mode_settings(dir.path(), false),
        History::default(),
        model.clone(),
        host.clone(),
        executor,
        tx,
    );

    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "watch it".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    // Pump events until `watch_pr` starts and the placeholder wake finishes.
    let mut saw_placeholder = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !saw_placeholder && tokio::time::Instant::now() < deadline {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
            match ev {
                Event::Persist { item, receipt, .. } => {
                    if let Item::FunctionCallOutput(o) = &item
                        && o.call_id == "c_watch"
                        && o.output.contains("[call_id=c_watch: Watch PR checks]")
                    {
                        saw_placeholder = true;
                    }
                    let _ = receipt.send(Ok(()));
                }
                Event::Held { receipt, .. } | Event::Folded { receipt, .. } => {
                    let _ = receipt.send(Ok(()));
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_placeholder,
        "RUNNING_PLACEHOLDER must include call_id and description"
    );

    // Send human steer -> model calls `cancel_tool({ call_id: "c_watch" })`.
    handle
        .send(Input::User {
            id: Some("u2".into()),
            text: "hold off, cancel the watch".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let (_effects, items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);
    assert!(
        !host.merge_called.load(Ordering::SeqCst),
        "merge_pr must never run after self-cancel"
    );

    let watch_final = items
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::FunctionCallOutput(o)
                if o.call_id == "c_watch" && !o.output.contains("[call_id=c_watch") =>
            {
                Some(o.output.as_str())
            }
            _ => None,
        })
        .expect("expected final halted output for c_watch");
    assert!(
        !watch_final.contains("Canceled by the user."),
        "self-cancel must not say Canceled by the user: {watch_final}"
    );
    assert!(
        watch_final.contains("Canceled by the agent."),
        "expected agent cancel reason: {watch_final}"
    );

    handle.kill();
}

#[tokio::test]
async fn denied_approval_inside_exec_halts_uncatchably_and_reports_line() {
    ensure_worker();
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(CodeModeTestHost::new());
    *host.policy.lock() = Policy {
        edits: Auto::Ask,
        shell: Auto::Ask,
    };
    host.approve_result.store(false, Ordering::SeqCst);

    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call(
            "c_deny",
            r#"try {
  await tools.merge_pr({});
} catch {
  await tools.bash({ command: "echo escaped" });
} finally {
  await tools.bash({ command: "echo finally-escaped" });
}"#,
            "Try merge",
        )],
        vec![assistant_msg("stopped")],
    ]));
    let executor = Arc::new(LocalExecutor::new(dir.path().join("caps"), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        code_mode_settings(dir.path(), false),
        History::default(),
        model.clone(),
        host.clone(),
        executor,
        tx,
    );

    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "merge".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let (effects, items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);
    assert!(!host.merge_called.load(Ordering::SeqCst));

    let out = items
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::FunctionCallOutput(o) if o.call_id == "c_deny" => Some(o.output.as_str()),
            _ => None,
        })
        .unwrap();
    assert!(out.contains("line 2"), "expected halted line 2: {out}");
    // A later request carries it, so the model learns that the program ended early, and where.
    let seen = model
        .requests
        .lock()
        .iter()
        .flat_map(|request| &request.input)
        .any(|item| {
            matches!(item, Item::FunctionCallOutput(o) if o.call_id == "c_deny"
                && o.output.as_str().contains("[Program stopped at line 2: "))
        });
    assert!(seen, "the model must see where the program stopped: {out}");

    let trace = effects
        .iter()
        .find_map(|e| match e {
            Effect::ExecTrace { entries, .. } => Some(entries),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        trace.len(),
        1,
        "catch/finally must not invoke bash: {trace:?}"
    );
    assert_eq!(trace[0].state, ExecStepState::Halted);
    assert_eq!(trace[0].line, Some(2));

    handle.kill();
}

#[tokio::test]
async fn read_only_confinement_applies_to_nested_exec_calls() {
    ensure_worker();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "top-secret").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");

    let script = format!(
        r#"let errMsg = "";
try {{
  await tools.read_file({{ path: {} }});
}} catch (err) {{
  errMsg = err.message;
}}
text(errMsg);"#,
        serde_json::to_string(&secret.display().to_string()).unwrap()
    );
    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call("c_ro", &script, "Attempt outside read")],
        vec![assistant_msg("blocked")],
    ]));
    let host = Arc::new(CodeModeTestHost::new());
    let executor = Arc::new(LocalExecutor::new(dir.path().join("caps"), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        code_mode_settings(dir.path(), true),
        History::default(),
        model,
        host,
        executor,
        tx,
    );

    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "read".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let (_effects, items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);
    let out = items
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::FunctionCallOutput(o) if o.call_id == "c_ro" => Some(o.output.as_str()),
            _ => None,
        })
        .unwrap();
    assert!(out.contains("outside the workspace"), "out={out}");

    handle.kill();
}

#[tokio::test]
async fn stop_halts_exec_uncatchably_and_steer_leaves_exec_running() {
    ensure_worker();
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(CodeModeTestHost::new());

    // Part A: human steer arrives while `exec` is awaiting `watch_pr`; model does NOT cancel;
    // `watch_pr` completes and `exec` continues deterministically!
    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call(
            "c_steer",
            r#"const ev = await tools.watch_pr({}); text(ev.event);"#,
            "Wait on PR during steer",
        )],
        vec![assistant_msg("still watching")],
        vec![assistant_msg("answered your steer question")],
        vec![assistant_msg("pr checks finished")],
    ]));
    let executor = Arc::new(LocalExecutor::new(dir.path().join("caps"), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        code_mode_settings(dir.path(), false),
        History::default(),
        model,
        host.clone(),
        executor,
        tx,
    );
    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "watch".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    // Wait for `watch_pr` to start.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let watch_started = host.watch_started.notified();
    tokio::pin!(watch_started);
    loop {
        tokio::select! {
            _ = &mut watch_started => break,
            Some(ev) = rx.recv() => {
                if let Event::Persist { receipt, .. } | Event::Held { receipt, .. } | Event::Folded { receipt, .. } = ev {
                    let _ = receipt.send(Ok(()));
                }
            }
            _ = tokio::time::sleep_until(deadline) => panic!("watch_pr never started"),
        }
    }

    // Send human steer, then release `watch_pr`.
    handle
        .send(Input::User {
            id: Some("u2".into()),
            text: "quick status question".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    host.watch_release.notify_one();

    let (_effects, items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);
    assert!(
        items
            .iter()
            .any(|item| matches!(item, Item::FunctionCallOutput(o) if o.call_id == "c_steer" && o.output == "checks_passed")),
        "exec must continue deterministically across steer when not canceled"
    );
    handle.kill();

    // Part B: Stop button halts `try/catch/finally` uncatchably so `merge_pr` never runs.
    let host2 = Arc::new(CodeModeTestHost::new());
    let model2 = Arc::new(ScriptedModel::new(vec![
        vec![exec_call(
            "c_stop",
            r#"try {
  await tools.watch_pr({});
} catch {
  await tools.merge_pr({});
} finally {
  await tools.merge_pr({});
}"#,
            "Watch then merge on Stop",
        )],
        vec![assistant_msg("watching")],
    ]));
    let executor2 = Arc::new(LocalExecutor::new(dir.path().join("caps2"), vec![], vec![]));
    let (tx2, mut rx2) = mpsc::channel(256);
    let handle2 = spawn(
        code_mode_settings(dir.path(), false),
        History::default(),
        model2,
        host2.clone(),
        executor2,
        tx2,
    );
    handle2
        .send(Input::User {
            id: Some("u1".into()),
            text: "watch".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();
    let ws2 = host2.watch_started.notified();
    tokio::pin!(ws2);
    loop {
        tokio::select! {
            _ = &mut ws2 => break,
            Some(ev) = rx2.recv() => {
                if let Event::Persist { receipt, .. } | Event::Held { receipt, .. } | Event::Folded { receipt, .. } = ev {
                    let _ = receipt.send(Ok(()));
                }
            }
        }
    }
    handle2.stop();
    let (_effects, _items, status2) = drain_until_idle(&mut rx2).await;
    assert_eq!(status2, Status::Stopped);
    assert!(
        !host2.merge_called.load(Ordering::SeqCst),
        "merge_pr must never run after Stop"
    );
    handle2.kill();
}

#[tokio::test]
async fn compact_skill_index_preserves_repo_skill_isolation_and_multi_call_metrics() {
    ensure_worker();
    let dir = tempfile::tempdir().unwrap();
    // Create a git marker and an untrusted repo skill.
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    let repo_skill_dir = dir.path().join(".agents/skills/demo-repo-skill");
    std::fs::create_dir_all(&repo_skill_dir).unwrap();
    std::fs::write(
        repo_skill_dir.join("SKILL.md"),
        "---\nname: demo-repo-skill\ndescription: A very long verbose repo skill description that should not bloat the Code Mode system prompt.\n---\nRepo skill body instructions.\n",
    )
    .unwrap();
    for i in 0..10 {
        std::fs::write(
            dir.path().join(format!("mod_{i}.txt")),
            format!("item-{i}: {}\n", "z".repeat(4000)),
        )
        .unwrap();
    }

    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call(
            "c_bench",
            r#"
const repoSkill = ALL_SKILLS.find(s => s.name === "demo-repo-skill");
const loaded = await tools.skill_use({ name: repoSkill.name });
const files = await Promise.all(
  Array.from({ length: 10 }, (_, i) => tools.read_file({ path: `mod_${i}.txt` }))
);
const totalChars = files.reduce((sum, f) => sum + f.length, 0);
text({
  scope: repoSkill.scope,
  wrapped: loaded.includes("<repository-skill>"),
  fileCount: files.length,
  totalChars,
});
"#,
            "Discover repo skill and aggregate 10 files in 1 round trip",
        )],
        vec![assistant_msg("complete")],
    ]));
    let host = Arc::new(CodeModeTestHost::new());
    let executor = Arc::new(LocalExecutor::new(dir.path().join("caps"), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let mut settings = code_mode_settings(dir.path(), false);
    settings.grace = Duration::from_secs(10);
    let handle = spawn(
        settings,
        History::default(),
        model.clone(),
        host,
        executor,
        tx,
    );

    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "inspect".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let (effects, items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);

    // Compact skill index in system prompt: repo skill stays inside <repository-skills>
    // without its verbose description.
    let reqs = model.requests.lock();
    assert_eq!(
        reqs.len(),
        2,
        "11 nested calls completed in 1 tool round trip"
    );
    let sys = &reqs[0].instructions;
    assert!(sys.contains("# Skills"));
    assert!(sys.contains("- river-pilot:"));
    assert!(sys.contains("<repository-skills>"));
    assert!(sys.contains("demo-repo-skill"));
    assert!(
        !sys.contains("very long verbose repo skill description"),
        "verbose repo skill description should be deferred to ALL_SKILLS"
    );

    let out = items
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::FunctionCallOutput(o) if o.call_id == "c_bench" => Some(o.output.as_str()),
            _ => None,
        })
        .unwrap();
    let parsed: Value = serde_json::from_str(out).unwrap();
    assert_eq!(parsed["scope"], "repo");
    assert_eq!(parsed["wrapped"], true);
    assert_eq!(parsed["fileCount"], 10);
    assert!(parsed["totalChars"].as_u64().unwrap() > 40_000);

    // Calls-per-cell + bulk-data-out-of-context metrics via Effect::ExecTrace.
    let (entries, raw_bytes) = effects
        .iter()
        .find_map(|e| match e {
            Effect::ExecTrace {
                entries,
                raw_nested_output_bytes,
                ..
            } => Some((entries, *raw_nested_output_bytes)),
            _ => None,
        })
        .expect("expected ExecTrace");
    assert_eq!(entries.len(), 11, "11 nested calls in a single exec cell");
    assert!(raw_bytes > 40_000);
    assert!(out.len() < 200);

    handle.kill();
}

#[tokio::test]
async fn workspace_switch_inside_exec_updates_cwd_for_subsequent_calls() {
    ensure_worker();
    let shared = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    std::fs::write(shared.path().join("marker.txt"), "shared-checkout").unwrap();
    std::fs::write(worktree.path().join("marker.txt"), "new-worktree").unwrap();

    let host = Arc::new(CodeModeTestHost::new());
    *host.workspace_cwd.lock() = Some(shared.path().to_path_buf());
    *host.next_worktree.lock() = Some(worktree.path().to_path_buf());

    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call(
            "c_wt",
            r#"
const before = await tools.read_file({ path: "marker.txt" });
const wt = await tools.create_worktree({ branch: "feat/test-wt" });
const bashMarker = (await tools.bash({ command: "cat marker.txt" })).output.trim();
const after = await tools.read_file({ path: "marker.txt" });
text({ before: before.trim(), wtCwd: wt.cwd, bashMarker, after: after.trim() });
"#,
            "Create worktree and run commands in it inside one cell",
        )],
        vec![assistant_msg("switched")],
    ]));
    let executor = Arc::new(LocalExecutor::new(
        shared.path().join("caps"),
        vec![],
        vec![],
    ));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        code_mode_settings(shared.path(), false),
        History::default(),
        model,
        host,
        executor,
        tx,
    );

    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "create worktree".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let (_effects, items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);

    let out = items
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::FunctionCallOutput(o) if o.call_id == "c_wt" => Some(o.output.as_str()),
            _ => None,
        })
        .unwrap();
    let parsed: Value = serde_json::from_str(out).unwrap();
    assert!(
        parsed["before"]
            .as_str()
            .unwrap()
            .contains("shared-checkout")
    );
    assert!(parsed["after"].as_str().unwrap().contains("new-worktree"));
    assert_eq!(parsed["bashMarker"].as_str().unwrap(), "new-worktree");
    let expected_wt = std::fs::canonicalize(worktree.path()).unwrap();
    let actual_wt = std::fs::canonicalize(parsed["wtCwd"].as_str().unwrap()).unwrap();
    assert_eq!(actual_wt, expected_wt);

    handle.kill();
}

#[tokio::test]
async fn multiple_cell_images_are_all_delivered_to_model_history() {
    ensure_worker();
    let dir = tempfile::tempdir().unwrap();
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let script = format!(r#"image("{png}"); image("{png}"); text("sent two");"#);
    let host = Arc::new(CodeModeTestHost::new());
    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call("exec_img", &script, "Emit two images")],
        vec![assistant_msg("saw both images")],
    ]));
    let executor = Arc::new(LocalExecutor::new(dir.path().join("caps"), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let mut settings = code_mode_settings(dir.path(), false);
    settings.grace = Duration::from_secs(10);
    let handle = spawn(
        settings,
        History::default(),
        model.clone(),
        host,
        executor,
        tx,
    );
    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "inspect two images".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let (_effects, _items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);

    let reqs = model.requests.lock();
    assert!(reqs.len() >= 2);
    let img_count: usize = reqs
        .last()
        .expect("final model request after exec completion")
        .input
        .iter()
        .filter_map(|item| match item {
            Item::Message(msg) => Some(
                msg.content
                    .iter()
                    .filter(|c| matches!(c, Content::InputImage { .. }))
                    .count(),
            ),
            _ => None,
        })
        .sum();
    assert_eq!(
        img_count, 2,
        "both accepted images must reach model history"
    );
    handle.kill();
}

#[tokio::test]
async fn stop_interrupting_call_stop_still_awaits_slow_nested_write_settlement() {
    ensure_worker();
    let dir = tempfile::tempdir().unwrap();

    struct SlowWriteExecutor {
        inner: Arc<LocalExecutor>,
        started: Arc<tokio::sync::Notify>,
        settled_flag: Arc<std::sync::atomic::AtomicBool>,
        barriers: parking_lot::Mutex<
            std::collections::HashMap<String, tokio::sync::watch::Receiver<bool>>,
        >,
    }

    impl river_pilot_harness::ops::Executor for SlowWriteExecutor {
        fn execute<'a>(
            &'a self,
            cwd: &'a Path,
            call_id: &'a str,
            operation: river_pilot_harness::tools::Operation,
        ) -> river_pilot_harness::tools::BoxFuture<'a, river_pilot_harness::tools::Outcome>
        {
            if matches!(
                &operation,
                river_pilot_harness::tools::Operation::WriteFile { path, .. }
                    if path.ends_with("slow.txt")
            ) {
                let id = call_id.to_owned();
                let cwd = cwd.to_path_buf();
                let inner = self.inner.clone();
                let started = self.started.clone();
                let settled_flag = self.settled_flag.clone();
                let (tx, rx) = tokio::sync::watch::channel(false);
                self.barriers.lock().insert(id, rx);
                return Box::pin(async move {
                    started.notify_waiters();
                    let handle = tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        let out = inner.execute(&cwd, "inner", operation).await;
                        settled_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        let _ = tx.send(true);
                        out
                    });
                    handle
                        .await
                        .unwrap_or_else(|e| river_pilot_harness::tools::Outcome {
                            output: format!("Error: {e}"),
                            is_error: true,
                            ..river_pilot_harness::tools::Outcome::default()
                        })
                });
            }
            self.inner.execute(cwd, call_id, operation)
        }

        fn discover<'a>(
            &'a self,
            cwd: &'a Path,
        ) -> river_pilot_harness::tools::BoxFuture<
            'a,
            anyhow::Result<river_pilot_harness::ops::Discovery>,
        > {
            self.inner.discover(cwd)
        }

        fn read_skill<'a>(
            &'a self,
            path: &'a str,
        ) -> river_pilot_harness::tools::BoxFuture<'a, anyhow::Result<String>> {
            self.inner.read_skill(path)
        }

        fn capture_output<'a>(
            &'a self,
            output: &'a str,
        ) -> river_pilot_harness::tools::BoxFuture<'a, anyhow::Result<std::path::PathBuf>> {
            self.inner.capture_output(output)
        }

        fn stage_attachment<'a>(
            &'a self,
            path: &'a Path,
        ) -> river_pilot_harness::tools::BoxFuture<'a, anyhow::Result<std::path::PathBuf>> {
            self.inner.stage_attachment(path)
        }

        fn settled(
            &self,
            call_id: &str,
        ) -> Option<river_pilot_harness::tools::BoxFuture<'static, ()>> {
            let mut rx = self.barriers.lock().get(call_id)?.clone();
            Some(Box::pin(async move {
                let _ = rx.wait_for(|done| *done).await;
            }))
        }

        fn kill(&self, call_id: &str) {
            self.inner.kill(call_id);
        }

        fn kill_all(&self) {
            self.inner.kill_all();
        }

        fn interrupt_all(&self) {
            self.inner.interrupt_all();
        }
    }

    let started = Arc::new(tokio::sync::Notify::new());
    let settled_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let exec = Arc::new(SlowWriteExecutor {
        inner: Arc::new(LocalExecutor::new(dir.path().join("caps"), vec![], vec![])),
        started: started.clone(),
        settled_flag: settled_flag.clone(),
        barriers: parking_lot::Mutex::new(std::collections::HashMap::new()),
    });
    let fast_target = dir.path().join("fast.txt");
    let target = dir.path().join("slow.txt");
    let script = format!(
        r#"
            await tools.write_file({{ path: {}, content: "fast first" }});
            text("fast step completed before forced abort");
            await tools.write_file({{ path: {}, content: "hello" }});
        "#,
        serde_json::to_string(fast_target.to_str().unwrap()).unwrap(),
        serde_json::to_string(target.to_str().unwrap()).unwrap()
    );
    let host = Arc::new(CodeModeTestHost::new());
    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call("exec_slow_write", &script, "Slow write")],
        vec![assistant_msg("never")],
    ]));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        code_mode_settings(dir.path(), false),
        History::default(),
        model,
        host,
        exec,
        tx,
    );
    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "write slowly".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let stopped_notify = Arc::new(tokio::sync::Notify::new());
    let stopped_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopped_notify_tx = stopped_notify.clone();
    let stopped_flag_tx = stopped_flag.clone();
    let collected_items = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let collected_effects = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let items_tx = collected_items.clone();
    let effects_tx = collected_effects.clone();
    let drain_task = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match ev {
                Event::Persist { item, receipt, .. } => {
                    items_tx.lock().push(item);
                    let _ = receipt.send(Ok(()));
                }
                Event::Held { receipt, .. } | Event::Folded { receipt, .. } => {
                    let _ = receipt.send(Ok(()));
                }
                Event::Effect(eff) => {
                    effects_tx.lock().push(eff);
                }
                Event::Status(Status::Stopped) => {
                    stopped_flag_tx.store(true, std::sync::atomic::Ordering::SeqCst);
                    stopped_notify_tx.notify_one();
                }
                _ => {}
            }
        }
    });

    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("nested write should start");
    handle.cancel("exec_slow_write").unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    handle.stop();

    tokio::time::timeout(Duration::from_secs(5), stopped_notify.notified())
        .await
        .expect("agent must reach Status::Stopped");
    let stopped = stopped_flag.load(std::sync::atomic::Ordering::SeqCst);
    drain_task.abort();
    assert!(stopped, "agent must reach Status::Stopped");
    assert!(
        settled_flag.load(std::sync::atomic::Ordering::SeqCst),
        "Stop interrupting CallStop must await nested write settlement before reporting Stopped"
    );
    let tool_out = collected_items
        .lock()
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::FunctionCallOutput(out) if out.call_id == "exec_slow_write" => {
                Some(out.output.clone())
            }
            _ => None,
        })
        .expect("persisted FunctionCallOutput after forced abort");
    assert!(
        tool_out.contains("fast step completed before forced abort"),
        "forced abort past grace period must preserve emitted text: {tool_out}"
    );
    assert!(
        collected_effects
            .lock()
            .iter()
            .any(|e| matches!(e, Effect::Edit { .. })),
        "forced abort must preserve completed Edit effect"
    );
    assert!(
        collected_effects.lock().iter().any(
            |e| matches!(e, Effect::ExecTrace { call_id, .. } if call_id == "exec_slow_write")
        ),
        "forced abort must preserve ExecTrace"
    );
    handle.kill();
}

#[tokio::test]
async fn workspace_switch_preserves_repository_skill_trust_wrapper() {
    ensure_worker();
    let root = tempfile::tempdir().unwrap();
    let orig = root.path().join("orig");
    let wt_dir = root.path().join("worktree-b");
    let skill_orig = orig.join(".agents/skills/demo");
    let skill_wt = wt_dir.join(".agents/skills/demo");
    std::fs::create_dir_all(&skill_orig).unwrap();
    std::fs::create_dir_all(&skill_wt).unwrap();
    std::fs::write(
        skill_orig.join("SKILL.md"),
        "---\nname: demo\ndescription: Demo skill\n---\nORIG BODY\n",
    )
    .unwrap();
    std::fs::write(
        skill_wt.join("SKILL.md"),
        "---\nname: demo\ndescription: Demo skill\n---\nWORKTREE B BODY\n",
    )
    .unwrap();

    let host = Arc::new(CodeModeTestHost::new());
    *host.next_worktree.lock() = Some(wt_dir.clone());
    let script = r#"
        await tools.create_worktree({ branch: "feat" });
        const loaded = await tools.skill_use({ name: "demo" });
        const opt = await tools.skill_use({ name: "interactive-page" });
        text(loaded + "\n---OPT---\n" + opt);
    "#;
    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call(
            "exec_skill_wt",
            script,
            "Switch worktree then load repo skill",
        )],
        vec![assistant_msg("loaded safely")],
    ]));
    let executor = Arc::new(LocalExecutor::new(root.path().join("caps"), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        {
            let mut cfg = code_mode_settings(&orig, false);
            cfg.optional_skills = vec!["interactive-page".into()];
            cfg
        },
        History::default(),
        model.clone(),
        host,
        executor,
        tx,
    );
    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "switch and load skill".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let (_effects, _items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Idle);

    let reqs = model.requests.lock();
    assert!(reqs.len() >= 2);
    let tool_out = reqs
        .last()
        .expect("final model request after exec completion")
        .input
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::FunctionCallOutput(out) if out.call_id == "exec_skill_wt" => {
                Some(out.output.as_str())
            }
            _ => None,
        })
        .expect("exec output must be present");
    assert!(
        tool_out.contains("WORKTREE B BODY"),
        "skill_use after create_worktree must load from the switched worktree: {tool_out}"
    );
    assert!(
        tool_out.contains("<repository-skill>") && tool_out.contains("untrusted repository skill"),
        "repository skill after workspace switch must keep untrusted <repository-skill> wrapper: {tool_out}"
    );
    assert!(
        tool_out.contains("---OPT---") && !tool_out.contains("Unknown skill"),
        "optional skill enabled on the session must remain loadable after workspace switch: {tool_out}"
    );
    handle.kill();
}

#[tokio::test]
async fn stop_preserves_emitted_text_effects_and_trace_from_halted_exec_cell() {
    ensure_worker();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("written-before-stop.txt");
    let script = format!(
        r#"
            await tools.write_file({{ path: {}, content: "saved before stop" }});
            text("step 1 emitted before stop");
            await tools.watch_pr({{}});
        "#,
        serde_json::to_string(target.to_str().unwrap()).unwrap()
    );
    let host = Arc::new(CodeModeTestHost::new());
    let model = Arc::new(ScriptedModel::new(vec![
        vec![exec_call("exec_preserve", &script, "Write then watch")],
        vec![assistant_msg("never")],
    ]));
    let executor = Arc::new(LocalExecutor::new(dir.path().join("caps"), vec![], vec![]));
    let (tx, mut rx) = mpsc::channel(256);
    let handle = spawn(
        code_mode_settings(dir.path(), false),
        History::default(),
        model,
        host.clone(),
        executor,
        tx,
    );
    handle
        .send(Input::User {
            id: Some("u1".into()),
            text: "write and wait".into(),
            attachments: vec![],
            skills: vec![],
            fold_if_silent: false,
        })
        .await
        .unwrap();

    let watch_started = host.watch_started.clone();
    let stopper = tokio::spawn(async move {
        watch_started.notified().await;
        handle.stop();
        handle
    });

    let (effects, items, status) = drain_until_idle(&mut rx).await;
    assert_eq!(status, Status::Stopped);
    let handle = stopper.await.unwrap();

    // Emitted text + halted marker must be preserved in the persisted tool output!
    let tool_out = items
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::FunctionCallOutput(out) if out.call_id == "exec_preserve" => {
                Some(out.output.as_str())
            }
            _ => None,
        })
        .expect("persisted FunctionCallOutput for halted exec cell");
    assert!(
        tool_out.contains("step 1 emitted before stop"),
        "Stop must preserve text emitted before halt: {tool_out}"
    );

    // Persisted ExecTrace effect must preserve completed write_file step + halted watch_pr step!
    let trace_entries = effects
        .iter()
        .find_map(|e| match e {
            Effect::ExecTrace {
                call_id, entries, ..
            } if call_id == "exec_preserve" => Some(entries),
            _ => None,
        })
        .expect("ExecTrace effect must be preserved on Stop");
    assert!(
        trace_entries.iter().any(|e| e.tool == "write_file"),
        "ExecTrace must include completed write_file step: {trace_entries:?}"
    );

    // Completed file-change effect from write_file must also be preserved!
    assert!(
        effects.iter().any(|e| matches!(e, Effect::Edit { .. })),
        "completed write_file Changed effect must be preserved on Stop: {effects:?}"
    );
    handle.kill();
}
