#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "integration tests run a real daemon and local sockets directly"
)]

use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use common::run;
use river_pilot_core::{
    action::Action,
    link::{
        Role, SHARED_CLIENT,
        wire::{ClientId, ControlMsg, Hello, Line, Outcome, PROTOCOL},
    },
    modules::{self, ExtensionModule, ToolContext, ToolPlugin},
    session::{Call, HOSTS_CAPABILITY, Request},
};
use river_pilot_daemon::Dirs;
use river_pilot_harness::{Class, Spec, tools::BoxFuture};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    time::timeout,
};

mod common;

const WAIT: Duration = Duration::from_secs(20);

static GATED_CALLS: AtomicUsize = AtomicUsize::new(0);
static ECHO_CALLS: AtomicUsize = AtomicUsize::new(0);
static REGISTERED: OnceLock<()> = OnceLock::new();

struct SocketGatedTool;

impl ToolPlugin for SocketGatedTool {
    fn spec(&self) -> Spec {
        Spec {
            name: "ext_socket_gated".into(),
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
        GATED_CALLS.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let id = arguments["id"].as_str().unwrap_or("gate");
            let text = arguments["text"]
                .as_str()
                .unwrap_or("Approve socket call")
                .to_owned();
            let approved = ctx
                .core
                .state
                .agent
                .approval(ctx.core, ctx.thread_id, id, text, None)
                .await;
            Ok(json!({ "approved": approved }))
        })
    }
}

struct SocketEchoTool;

impl ToolPlugin for SocketEchoTool {
    fn spec(&self) -> Spec {
        Spec {
            name: "ext_socket_echo".into(),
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
        ECHO_CALLS.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(json!({ "echo": arguments })) })
    }
}

struct SocketTestModule;

impl ExtensionModule for SocketTestModule {
    fn id(&self) -> &'static str {
        "test-module-workflow-socket"
    }

    fn tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
        vec![Arc::new(SocketGatedTool), Arc::new(SocketEchoTool)]
    }
}

async fn connect_socket(dirs: &Dirs) -> Result<UnixStream> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match UnixStream::connect(&dirs.socket).await {
            Ok(stream) => return Ok(stream),
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => return Err(error).context("daemon control socket never accepted"),
        }
    }
}

fn wire_call(id: u64, request: Request) -> Result<String> {
    Ok(format!(
        "{}\n",
        serde_json::to_string(&Call { id, request })?
    ))
}

async fn call_once(dirs: &Dirs, request: Request) -> Result<Value> {
    let stream = connect_socket(dirs).await?;
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    writer.write_all(wire_call(1, request)?.as_bytes()).await?;
    let line = timeout(WAIT, lines.next_line())
        .await
        .context("timed out waiting for control-socket reply")??
        .context("control socket closed before reply")?;
    let reply: Value = serde_json::from_str(&line)?;
    if let Some(error) = reply["error"].as_str() {
        bail!("{error}");
    }
    Ok(reply["ok"].clone())
}

async fn until(what: &str, mut check: impl AsyncFnMut() -> Result<bool>) -> Result<()> {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !check().await? {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(())
}

async fn thread_row(dirs: &Dirs, thread_id: &str) -> Result<Value> {
    let snapshot = call_once(dirs, Request::Snapshot).await?;
    snapshot["threads"]
        .as_array()
        .and_then(|threads| threads.iter().find(|t| t["id"] == thread_id).cloned())
        .with_context(|| format!("thread {thread_id} missing from snapshot"))
}

async fn item_row(dirs: &Dirs, thread_id: &str, item_id: &str) -> Result<Option<Value>> {
    let page = call_once(
        dirs,
        Request::TranscriptPage {
            thread_id: thread_id.to_owned(),
            before: None,
            allow_stale: false,
            lean: false,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_socket_extension_cancellation_pipelined_drain_race_and_shared_client() -> Result<()>
{
    REGISTERED.get_or_init(|| {
        modules::register(Arc::new(SocketTestModule)).expect("register socket test module");
    });

    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let root = home.path();
    let runtime = root.join("run");
    let workspace = root.join("workspace");
    for dir in [&runtime, &root.join("config"), &workspace] {
        fs_err::create_dir_all(dir)?;
    }
    // SAFETY: single test in this isolated integration test binary before
    // any daemon code reads environment variables.
    unsafe {
        common::seal(root);
        std::env::set_var("HOME", root);
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", root.join("config"));
        std::env::set_var("RIVER_PILOT_DATA_DIR", root.join("data"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, root);
    fs_err::write(
        &dirs.config,
        format!(
            "keepAwake = false\ndefaultWorkspace = {:?}\n[remoteControl]\nenabled = false\n",
            workspace.display()
        ),
    )?;

    let daemon_dirs = dirs.clone();
    let daemon = tokio::spawn(async move { run(&daemon_dirs).await });

    // Create a local Idle thread over the real control socket.
    let new_id = uuid::Uuid::new_v4().to_string();
    let created = call_once(
        &dirs,
        Request::Workflow {
            thread_id: new_id,
            operation: "create".into(),
            input: Some(json!({
                "title": "Socket Host",
                "cwd": workspace.to_string_lossy(),
            })),
        },
    )
    .await?;
    let thread_id = created["id"]
        .as_str()
        .context("created thread id")?
        .to_owned();

    // 1. Cancel after approval is persisted on the real control socket.
    let cancel_item = format!("{thread_id}:sock-cancel");
    let mut conn = connect_socket(&dirs).await?;
    conn.write_all(
        wire_call(
            1,
            Request::Workflow {
                thread_id: thread_id.clone(),
                operation: "ext_socket_gated".into(),
                input: Some(json!({"id": "sock-cancel", "text": "Cancel me"})),
            },
        )?
        .as_bytes(),
    )
    .await?;
    until("sock-cancel approval persisted", || async {
        Ok(thread_row(&dirs, &thread_id).await?["status"] == "idle"
            && item_row(&dirs, &thread_id, &cancel_item)
                .await?
                .is_some_and(|item| item["state"] == "pending"))
    })
    .await?;
    drop(conn);
    until(
        "sock-cancel settled Idle and Declined after EOF",
        || async {
            Ok(thread_row(&dirs, &thread_id).await?["status"] == "idle"
                && item_row(&dirs, &thread_id, &cancel_item)
                    .await?
                    .is_some_and(|item| item["state"] == "resolved" && item["text"] == "Declined"))
        },
    )
    .await?;

    // 2. Pipelined connection exceeding the 32-slot reply channel: gated
    //    extension call + 36 ordinary mutations interleaved with 2 held
    //    extension calls, followed by full close so broken-pipe writer failure
    //    MUST occur during drain while every retained ordinary mutation still runs.
    let calls_before = GATED_CALLS.load(Ordering::SeqCst);
    let pipe_item = format!("{thread_id}:pipe-1");
    let mut pipe = connect_socket(&dirs).await?;
    let mut batch: Vec<(u64, Request)> = vec![
        (
            10,
            Request::Workflow {
                thread_id: thread_id.clone(),
                operation: "ext_socket_gated".into(),
                input: Some(json!({"id": "pipe-1", "text": "Pipeline 1"})),
            },
        ),
        (
            11,
            Request::Act {
                action: Action::SetTitle {
                    id: thread_id.clone(),
                    title: "Mutation 1".into(),
                },
            },
        ),
        (
            12,
            Request::Workflow {
                thread_id: thread_id.clone(),
                operation: "ext_socket_gated".into(),
                input: Some(json!({"id": "pipe-2", "text": "Pipeline 2 (must skip)"})),
            },
        ),
    ];
    for idx in 1..=34_u64 {
        batch.push((
            12 + idx,
            Request::Act {
                action: Action::SaveDraft {
                    id: thread_id.clone(),
                    draft: Some(format!("Draft {idx}")),
                    scroll: None,
                    scroll_anchor: None,
                },
            },
        ));
    }
    batch.push((
        47,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_socket_gated".into(),
            input: Some(json!({"id": "pipe-3", "text": "Pipeline 3 (must skip)"})),
        },
    ));
    batch.push((
        48,
        Request::Act {
            action: Action::SetHold {
                id: thread_id.clone(),
                hold: "Hold 36".into(),
            },
        },
    ));
    let mut wire = String::new();
    for (id, request) in batch {
        wire.push_str(&wire_call(id, request)?);
    }
    pipe.write_all(wire.as_bytes()).await?;
    pipe.flush().await?;
    until("pipe-1 approval persisted", || async {
        Ok(thread_row(&dirs, &thread_id).await?["status"] == "idle"
            && item_row(&dirs, &thread_id, &pipe_item)
                .await?
                .is_some_and(|item| item["state"] == "pending"))
    })
    .await?;
    // Full close: triggers EOF cancellation of pipe-1 AND broken-pipe enqueue
    // failure across the 32-slot channel while draining all 36 retained mutations.
    drop(pipe);
    until(
        "all 36 retained mutations drained past broken pipe and pipe-1 cleaned up",
        || async {
            let row = thread_row(&dirs, &thread_id).await?;
            Ok(row["status"] == "idle"
                && row["title"] == "Mutation 1"
                && row["draft"] == "Draft 34"
                && row["hold"] == "Hold 36"
                && item_row(&dirs, &thread_id, &pipe_item)
                    .await?
                    .is_some_and(|item| item["state"] == "resolved" && item["text"] == "Declined"))
        },
    )
    .await?;
    assert_eq!(
        GATED_CALLS.load(Ordering::SeqCst),
        calls_before + 1,
        "held extension calls pipe-2 and pipe-3 must never execute after disconnect"
    );
    assert!(
        item_row(&dirs, &thread_id, &format!("{thread_id}:pipe-2"))
            .await?
            .is_none()
    );
    assert!(
        item_row(&dirs, &thread_id, &format!("{thread_id}:pipe-3"))
            .await?
            .is_none()
    );

    // 3a. Backpressured large reply on a real Unix socket (all Unix OSes):
    //     a 300 KiB echo reply exceeds both macOS's 8 KiB and Linux's ~180 KiB
    //     AF_UNIX socket buffers, leaving the writer task backpressured while
    //     the subsequent gated workflow persists its approval. Closing the
    //     client cancels the gated workflow and drains the trailing ordinary
    //     mutation without wedging on the stalled reply. (Cross-platform
    //     dead-writer cancellation without read EOF is verified
    //     deterministically in `control_calls_tests` because macOS XNU AF_UNIX
    //     `SHUT_RD` never signals EPIPE or `EVFILT_WRITE` wakeup to the peer.)
    let backpressure_item = format!("{thread_id}:writer-backpressure");
    let mut backpressured = connect_socket(&dirs).await?;
    let big_payload = "x".repeat(300 * 1024);
    let mut bp_wire = String::new();
    bp_wire.push_str(&wire_call(
        60,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_socket_echo".into(),
            input: Some(json!({"blob": big_payload})),
        },
    )?);
    bp_wire.push_str(&wire_call(
        61,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_socket_gated".into(),
            input: Some(json!({
                "id": "writer-backpressure",
                "text": "Cancel with backpressured writer",
            })),
        },
    )?);
    bp_wire.push_str(&wire_call(
        62,
        Request::Act {
            action: Action::SetTitle {
                id: thread_id.clone(),
                title: "After Backpressured Close".into(),
            },
        },
    )?);
    backpressured.write_all(bp_wire.as_bytes()).await?;
    backpressured.flush().await?;
    until("writer-backpressure approval persisted", || async {
        Ok(thread_row(&dirs, &thread_id).await?["status"] == "idle"
            && item_row(&dirs, &thread_id, &backpressure_item)
                .await?
                .is_some_and(|item| item["state"] == "pending"))
    })
    .await?;
    drop(backpressured);
    until(
        "backpressured close cancels gated workflow and drains trailing mutation",
        || async {
            let row = thread_row(&dirs, &thread_id).await?;
            Ok(row["status"] == "idle"
                && row["title"] == "After Backpressured Close"
                && item_row(&dirs, &thread_id, &backpressure_item)
                    .await?
                    .is_some_and(|item| item["state"] == "resolved" && item["text"] == "Declined"))
        },
    )
    .await?;

    // 3b. Linux AF_UNIX `Shutdown::Read` before writing: shutting down our read
    //     half before sending the echo request ensures Linux returns EPIPE on
    //     the first write (avoiding the race where a pre-filled buffer parks
    //     the writer in epoll_wait, which `SHUT_RD` does not wake) while our
    //     write half stays open (daemon sees NO read EOF).
    #[cfg(target_os = "linux")]
    {
        let writer_item = format!("{thread_id}:writer-dead");
        let std_stream = connect_socket(&dirs).await?.into_std()?;
        std_stream.shutdown(std::net::Shutdown::Read)?;
        std_stream.set_nonblocking(true)?;
        let mut half_closed = UnixStream::from_std(std_stream)?;
        let mut half_wire = String::new();
        half_wire.push_str(&wire_call(
            63,
            Request::Workflow {
                thread_id: thread_id.clone(),
                operation: "ext_socket_echo".into(),
                input: Some(json!({"ping": true})),
            },
        )?);
        half_wire.push_str(&wire_call(
            64,
            Request::Workflow {
                thread_id: thread_id.clone(),
                operation: "ext_socket_gated".into(),
                input: Some(json!({"id": "writer-dead", "text": "Cancel on dead writer"})),
            },
        )?);
        half_wire.push_str(&wire_call(
            65,
            Request::Act {
                action: Action::SetTitle {
                    id: thread_id.clone(),
                    title: "After Dead Writer".into(),
                },
            },
        )?);
        half_closed.write_all(half_wire.as_bytes()).await?;
        half_closed.flush().await?;
        until(
            "dead writer cancels gated workflow without read EOF and drains trailing mutation",
            || async {
                let row = thread_row(&dirs, &thread_id).await?;
                Ok(row["status"] == "idle"
                    && row["title"] == "After Dead Writer"
                    && item_row(&dirs, &thread_id, &writer_item)
                        .await?
                        .is_none_or(|item| {
                            item["state"] == "resolved" && item["text"] == "Declined"
                        }))
            },
        )
        .await?;
        drop(half_closed);
    }

    // 4a. Completion-first ordering: approve completes, client reads reply and
    //     immediately disconnects while a trailing retained mutation drains.
    let race_ok_item = format!("{thread_id}:race-ok");
    let race_ok = connect_socket(&dirs).await?;
    let (race_ok_reader, mut race_ok_writer) = race_ok.into_split();
    let mut race_ok_lines = BufReader::new(race_ok_reader).lines();
    let mut ok_wire = String::new();
    ok_wire.push_str(&wire_call(
        70,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_socket_gated".into(),
            input: Some(json!({"id": "race-ok", "text": "Approve before EOF"})),
        },
    )?);
    ok_wire.push_str(&wire_call(
        71,
        Request::Act {
            action: Action::SetTitle {
                id: thread_id.clone(),
                title: "After Approved".into(),
            },
        },
    )?);
    race_ok_writer.write_all(ok_wire.as_bytes()).await?;
    race_ok_writer.flush().await?;
    until("race-ok approval persisted", || async {
        Ok(thread_row(&dirs, &thread_id).await?["status"] == "idle"
            && item_row(&dirs, &thread_id, &race_ok_item)
                .await?
                .is_some_and(|item| item["state"] == "pending"))
    })
    .await?;
    call_once(
        &dirs,
        Request::Act {
            action: Action::Approve {
                id: thread_id.clone(),
                request: race_ok_item.clone(),
                allow: true,
                answers: Default::default(),
                for_thread: false,
            },
        },
    )
    .await?;
    let ok_reply: Value = serde_json::from_str(
        &timeout(WAIT, race_ok_lines.next_line())
            .await??
            .context("race-ok closed before reply")?,
    )?;
    assert_eq!(ok_reply["ok"]["approved"], true);
    drop(race_ok_lines);
    drop(race_ok_writer);
    until(
        "completion-first settled Approved and drained trailing mutation",
        || async {
            let row = thread_row(&dirs, &thread_id).await?;
            Ok(row["status"] == "idle"
                && row["title"] == "After Approved"
                && item_row(&dirs, &thread_id, &race_ok_item)
                    .await?
                    .is_some_and(|item| item["state"] == "resolved" && item["text"] == "Approved"))
        },
    )
    .await?;

    // 4b. EOF-first ordering: client disconnects before approval arrives; late
    //     Approve is rejected and trailing retained mutation still executes.
    let race_eof_item = format!("{thread_id}:race-eof");
    let mut race_eof = connect_socket(&dirs).await?;
    let mut eof_wire = String::new();
    eof_wire.push_str(&wire_call(
        80,
        Request::Workflow {
            thread_id: thread_id.clone(),
            operation: "ext_socket_gated".into(),
            input: Some(json!({"id": "race-eof", "text": "EOF before approve"})),
        },
    )?);
    eof_wire.push_str(&wire_call(
        81,
        Request::Act {
            action: Action::SetTitle {
                id: thread_id.clone(),
                title: "After EOF First".into(),
            },
        },
    )?);
    race_eof.write_all(eof_wire.as_bytes()).await?;
    race_eof.flush().await?;
    until("race-eof approval persisted", || async {
        Ok(thread_row(&dirs, &thread_id).await?["status"] == "idle"
            && item_row(&dirs, &thread_id, &race_eof_item)
                .await?
                .is_some_and(|item| item["state"] == "pending"))
    })
    .await?;
    drop(race_eof);
    until(
        "eof-first settled Declined and drained trailing mutation",
        || async {
            let row = thread_row(&dirs, &thread_id).await?;
            Ok(row["status"] == "idle"
                && row["title"] == "After EOF First"
                && item_row(&dirs, &thread_id, &race_eof_item)
                    .await?
                    .is_some_and(|item| item["state"] == "resolved" && item["text"] == "Declined"))
        },
    )
    .await?;
    assert!(
        call_once(
            &dirs,
            Request::Act {
                action: Action::Approve {
                    id: thread_id.clone(),
                    request: race_eof_item,
                    allow: true,
                    answers: Default::default(),
                    for_thread: false,
                },
            },
        )
        .await
        .is_err()
    );

    // 4. Real SHARED_CLIENT link handshake is refused opted-in extension workflows.
    let echo_before = ECHO_CALLS.load(Ordering::SeqCst);
    let link_stream = connect_socket(&dirs).await?;
    let (link_reader, mut link_writer) = link_stream.into_split();
    let mut link_lines = BufReader::new(link_reader).lines();
    let hello = Hello {
        role: Role::Control,
        client: ClientId::fresh(),
        protocol: PROTOCOL,
        host: String::new(),
        name: String::new(),
        version: String::new(),
        instance: String::new(),
        capabilities: vec![HOSTS_CAPABILITY.to_owned(), SHARED_CLIENT.to_owned()],
        link_level: river_pilot_core::link::wire::LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
    };
    link_writer
        .write_all(
            format!(
                "{}\n",
                serde_json::to_string(&Line::<ControlMsg>::Hello(hello))?
            )
            .as_bytes(),
        )
        .await?;
    let hello_reply: Value = serde_json::from_str(
        &timeout(WAIT, link_lines.next_line())
            .await??
            .context("link closed before hello reply")?,
    )?;
    ensure!(
        hello_reply.get("hello").is_some(),
        "expected link hello reply, got {hello_reply}"
    );
    let shared_req = serde_json::to_value(Request::Workflow {
        thread_id: thread_id.clone(),
        operation: "ext_socket_echo".into(),
        input: Some(json!({"ping": true})),
    })?;
    let shared_call = json!({
        "msg": {
            "call": {
                "id": 99,
                "request": shared_req,
            }
        }
    });
    link_writer
        .write_all(format!("{shared_call}\n").as_bytes())
        .await?;
    let shared_reply: Value = loop {
        let line: Value = serde_json::from_str(
            &timeout(WAIT, link_lines.next_line())
                .await??
                .context("link closed before shared_client reply")?,
        )?;
        if line["msg"]["reply"]["id"] == 99 {
            break line;
        }
    };
    let outcome: Outcome = serde_json::from_value(shared_reply["msg"]["reply"]["outcome"].clone())?;
    let Outcome::Refused(err_msg) = outcome else {
        bail!("expected SHARED_CLIENT refusal, got {shared_reply}");
    };
    ensure!(
        err_msg.contains("shared-daemon client"),
        "expected shared-daemon client refusal, got {err_msg}"
    );
    assert_eq!(
        ECHO_CALLS.load(Ordering::SeqCst),
        echo_before,
        "SHARED_CLIENT must never invoke extension workflow plugin"
    );

    daemon.abort();
    let _ = daemon.await;
    Ok(())
}
