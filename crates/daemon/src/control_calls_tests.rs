use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use parking_lot::Mutex;
use river_pilot_core::{
    action::{Action, Actor},
    app::{Core, Install, State},
    config::Config,
    link::serve::Broadcast,
    modules::{self, ExtensionModule, ToolContext, ToolPlugin},
    session::{self, Call, Request},
    store::Store,
};
use river_pilot_harness::{Class, Spec, tools::BoxFuture};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
};

use crate::run::serve_json_calls;

const WAIT: Duration = Duration::from_secs(10);

static GATED_CALLS_BY_ID: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
static REGISTERED: OnceLock<()> = OnceLock::new();

fn gated_calls_by_id() -> &'static Mutex<HashMap<String, usize>> {
    GATED_CALLS_BY_ID.get_or_init(|| Mutex::new(HashMap::new()))
}

fn gated_invocations(id: &str) -> usize {
    gated_calls_by_id().lock().get(id).copied().unwrap_or(0)
}

struct ControlCallsGatedTool;

impl ToolPlugin for ControlCallsGatedTool {
    fn spec(&self) -> Spec {
        Spec {
            name: "ext_control_calls_gated".into(),
            description: "Opted-in workflow tool waiting on local user approval.".into(),
            parameters: json!({"type": "object", "properties": {}}),
            class: Class::Shell,
        }
    }

    fn allow_workflow(&self) -> bool {
        true
    }

    fn execute<'a>(
        &'a self,
        ctx: ToolContext<'a>,
        arguments: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        let id = arguments["id"].as_str().unwrap_or("gate").to_owned();
        *gated_calls_by_id().lock().entry(id.clone()).or_default() += 1;
        Box::pin(async move {
            let text = arguments["text"]
                .as_str()
                .unwrap_or("Approve control call")
                .to_owned();
            let approved = ctx
                .core
                .state
                .agent
                .approval(ctx.core, ctx.thread_id, &id, text, None)
                .await;
            Ok(json!({ "approved": approved }))
        })
    }
}

struct ControlCallsEchoTool;

impl ToolPlugin for ControlCallsEchoTool {
    fn spec(&self) -> Spec {
        Spec {
            name: "ext_control_calls_echo".into(),
            description: "Opted-in workflow echo tool.".into(),
            parameters: json!({"type": "object", "properties": {}}),
            class: Class::Read,
        }
    }

    fn allow_workflow(&self) -> bool {
        true
    }

    fn execute<'a>(
        &'a self,
        _ctx: ToolContext<'a>,
        arguments: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move { Ok(json!({ "echo": arguments })) })
    }
}

struct ControlCallsTestModule;

impl ExtensionModule for ControlCallsTestModule {
    fn id(&self) -> &'static str {
        "test-control-calls"
    }

    fn tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
        vec![
            Arc::new(ControlCallsGatedTool),
            Arc::new(ControlCallsEchoTool),
        ]
    }
}

fn ensure_registered() {
    REGISTERED.get_or_init(|| {
        modules::register(Arc::new(ControlCallsTestModule)).expect("register control calls module");
    });
}

fn wire_call(id: u64, request: Request) -> Result<String> {
    Ok(format!(
        "{}\n",
        serde_json::to_string(&Call { id, request })?
    ))
}

async fn make_core(root: &std::path::Path) -> Result<(Core, String)> {
    let workspace = root.join("workspace");
    fs_err::create_dir_all(&workspace)?;
    let store = Store::open(&root.join("store.sqlite"))?;
    let install = Install {
        root: root.to_path_buf(),
        resource_dir: root.to_path_buf(),
        system_config_dir: root.to_path_buf(),
        version: "0.0.0".into(),
    };
    let state = Arc::new(State::new(install, store, Config::default(), None)?);
    let broadcast = Arc::new(Broadcast::for_daemon(tokio::runtime::Handle::current()));
    let core = Core::new(state, broadcast.clone(), broadcast);
    let created = session::handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: uuid::Uuid::new_v4().to_string(),
            operation: "create".into(),
            input: Some(json!({
                "title": "Control Calls Host",
                "cwd": workspace.to_string_lossy(),
            })),
        },
    )
    .await?;
    let thread_id = created["id"]
        .as_str()
        .context("created thread id")?
        .to_owned();
    Ok((core, thread_id))
}

async fn thread_row(core: &Core, thread_id: &str) -> Result<Value> {
    let snapshot = session::handle(core, Actor::User, Request::Snapshot).await?;
    snapshot["threads"]
        .as_array()
        .and_then(|threads| threads.iter().find(|t| t["id"] == thread_id).cloned())
        .with_context(|| format!("thread {thread_id} missing from snapshot"))
}

async fn item_row(core: &Core, thread_id: &str, item_id: &str) -> Result<Option<Value>> {
    let page = session::handle(
        core,
        Actor::User,
        Request::TranscriptPage {
            thread_id: thread_id.to_owned(),
            before: None,
            allow_stale: false,
        },
    )
    .await?;
    Ok(page["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["id"] == item_id)
        .cloned())
}

async fn until(what: &str, mut check: impl AsyncFnMut() -> Result<bool>) -> Result<()> {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !check().await? {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

/// Cross-platform deterministic proof of dead-writer cancellation without read
/// EOF (`out.closed()`): works identically on macOS, Linux, and Windows without
/// depending on OS-specific `AF_UNIX` `SHUT_RD` kernel semantics.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dead_writer_cancels_in_flight_gated_workflow_without_read_eof_and_drains_mutations()
-> Result<()> {
    ensure_registered();
    let dir = tempfile::tempdir()?;
    let (core, thread_id) = make_core(dir.path()).await?;

    let (mut client_tx, server_rx) = tokio::io::duplex(64 * 1024);
    let (out, mut outgoing) = mpsc::channel::<Arc<str>>(32);
    let (fail_tx, fail_rx) = oneshot::channel::<()>();
    let (got_first_reply_tx, got_first_reply_rx) = oneshot::channel::<()>();

    // Simulated socket writer task: accepts the echo reply, pauses until the
    // following gated workflow has persisted its pending approval, then exits
    // with `BrokenPipe` (dropping `outgoing` so `out.closed()` fires while
    // `client_tx` remains open with no read EOF).
    let writer_task = tokio::spawn(async move {
        let first_reply = outgoing
            .recv()
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "no reply"))?;
        if !first_reply.contains("\"echo\"") {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unexpected reply: {first_reply}"),
            ));
        }
        let _ = got_first_reply_tx.send(());
        let _ = fail_rx.await;
        drop(outgoing);
        Err::<(), std::io::Error>(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "simulated peer reader closed",
        ))
    });

    let in_flight_id = "dead-writer-midflight";
    let skipped_held_id = "dead-writer-held-skip";
    let skipped_later_id = "dead-writer-later-skip";
    let in_flight_item = format!("{thread_id}:{in_flight_id}");
    let skipped_held_item = format!("{thread_id}:{skipped_held_id}");
    let skipped_later_item = format!("{thread_id}:{skipped_later_id}");

    let mut wire = String::new();
    wire.push_str(&wire_call(
        1,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_control_calls_echo".into(),
            input: Some(json!({"ping": true})),
        },
    )?);
    wire.push_str(&wire_call(
        2,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_control_calls_gated".into(),
            input: Some(json!({
                "id": in_flight_id,
                "text": "Cancel when writer dies mid-flight",
            })),
        },
    )?);
    wire.push_str(&wire_call(
        3,
        Request::Act {
            action: Action::SetTitle {
                id: thread_id.clone(),
                title: "After Dead Writer".into(),
            },
        },
    )?);
    wire.push_str(&wire_call(
        4,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_control_calls_gated".into(),
            input: Some(json!({
                "id": skipped_held_id,
                "text": "Held gated call must skip",
            })),
        },
    )?);
    client_tx.write_all(wire.as_bytes()).await?;
    client_tx.flush().await?;

    let serve_core = core.clone();
    let serve_task = tokio::spawn(async move {
        let mut lines = BufReader::new(server_rx).lines();
        let first = lines
            .next_line()
            .await?
            .context("missing first call line")?;
        serve_json_calls(&serve_core, first, &mut lines, &out).await
    });

    // Wait until call 1's reply reached the writer task AND call 2's approval
    // is actively persisted as pending while `client_tx` stays open (no EOF).
    tokio::time::timeout(WAIT, got_first_reply_rx)
        .await
        .context("timed out waiting for writer to receive echo reply")??;
    until("in-flight gated approval persisted", || async {
        Ok(thread_row(&core, &thread_id).await?["status"] == "idle"
            && item_row(&core, &thread_id, &in_flight_item)
                .await?
                .is_some_and(|item| item["state"] == "pending"))
    })
    .await?;

    // Kill ONLY the writer (`BrokenPipe`); keep `client_tx` open (NO read EOF).
    let _ = fail_tx.send(());
    let writer_err = writer_task
        .await?
        .expect_err("writer must fail with BrokenPipe");
    assert_eq!(writer_err.kind(), std::io::ErrorKind::BrokenPipe);

    until(
        "dead writer cancels in-flight gated workflow without read EOF and drains trailing mutation",
        || async {
            let row = thread_row(&core, &thread_id).await?;
            Ok(row["status"] == "idle"
                && row["title"] == "After Dead Writer"
                && item_row(&core, &thread_id, &in_flight_item)
                    .await?
                    .is_some_and(|item| item["state"] == "resolved" && item["text"] == "Declined"))
        },
    )
    .await?;

    // Write half is still open (`read_closed == false`, `write_closed == true`):
    // ordinary mutations sent later still execute, while further gated calls
    // are skipped before spawning.
    let mut follow_up = String::new();
    follow_up.push_str(&wire_call(
        5,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_control_calls_gated".into(),
            input: Some(json!({
                "id": skipped_later_id,
                "text": "Later gated call must skip",
            })),
        },
    )?);
    follow_up.push_str(&wire_call(
        6,
        Request::Act {
            action: Action::SetHold {
                id: thread_id.clone(),
                hold: "Still Open After Dead Writer".into(),
            },
        },
    )?);
    client_tx.write_all(follow_up.as_bytes()).await?;
    client_tx.flush().await?;
    until(
        "follow-up ordinary mutation drained with write half still open",
        || async {
            Ok(thread_row(&core, &thread_id).await?["hold"] == "Still Open After Dead Writer")
        },
    )
    .await?;

    // Finally close the read stream and confirm `(read_closed, write_closed)`.
    drop(client_tx);
    let (read_closed, write_closed) = tokio::time::timeout(WAIT, serve_task)
        .await
        .context("timed out waiting for serve_json_calls to exit after client EOF")???;
    assert!(read_closed);
    assert!(write_closed);
    assert_eq!(gated_invocations(in_flight_id), 1);
    assert_eq!(
        gated_invocations(skipped_held_id),
        0,
        "held gated call must never execute after writer dies"
    );
    assert_eq!(
        gated_invocations(skipped_later_id),
        0,
        "subsequent gated call must never execute after writer dies"
    );
    assert!(
        item_row(&core, &thread_id, &skipped_held_item)
            .await?
            .is_none()
    );
    assert!(
        item_row(&core, &thread_id, &skipped_later_item)
            .await?
            .is_none()
    );
    Ok(())
}

/// When the writer task has already exited (`out.is_closed()`) before a queued
/// cancel-on-disconnect call begins, `serve_json_calls` must skip it without
/// spawning while still draining ordinary mutations.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn already_dead_writer_skips_queued_gated_workflow_before_spawning() -> Result<()> {
    ensure_registered();
    let dir = tempfile::tempdir()?;
    let (core, thread_id) = make_core(dir.path()).await?;

    let (mut client_tx, server_rx) = tokio::io::duplex(64 * 1024);
    let (out, outgoing) = mpsc::channel::<Arc<str>>(32);
    // Simulate a writer that already exited before the call loop processes the
    // queued gated workflow.
    drop(outgoing);

    let skipped_id = "already-dead-skip";
    let skipped_item = format!("{thread_id}:{skipped_id}");
    let mut wire = String::new();
    wire.push_str(&wire_call(
        10,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_control_calls_gated".into(),
            input: Some(json!({
                "id": skipped_id,
                "text": "Must never spawn",
            })),
        },
    )?);
    wire.push_str(&wire_call(
        11,
        Request::Act {
            action: Action::SetTitle {
                id: thread_id.clone(),
                title: "Drained On Pre-Closed Writer".into(),
            },
        },
    )?);
    client_tx.write_all(wire.as_bytes()).await?;
    client_tx.flush().await?;

    let serve_core = core.clone();
    let serve_task = tokio::spawn(async move {
        let mut lines = BufReader::new(server_rx).lines();
        let first = lines
            .next_line()
            .await?
            .context("missing first call line")?;
        serve_json_calls(&serve_core, first, &mut lines, &out).await
    });

    // Wait for the trailing ordinary mutation to run while `client_tx` is still
    // open (zero read EOF), proving the dead writer alone keeps call 10 from
    // executing.
    until(
        "ordinary mutation drained on pre-closed writer without read EOF",
        || async {
            Ok(thread_row(&core, &thread_id).await?["title"] == "Drained On Pre-Closed Writer")
        },
    )
    .await?;

    drop(client_tx);
    let (read_closed, write_closed) = tokio::time::timeout(WAIT, serve_task)
        .await
        .context("timed out waiting for serve_json_calls to exit after client EOF")???;
    assert!(read_closed);
    assert!(write_closed);
    assert_eq!(
        gated_invocations(skipped_id),
        0,
        "queued gated workflow must never execute when writer is already closed"
    );
    assert!(item_row(&core, &thread_id, &skipped_item).await?.is_none());
    Ok(())
}
