// Changing files is the reset's concern only (`crates/core/clippy.toml`).
#![allow(clippy::disallowed_methods)]

#[allow(dead_code)]
mod common;

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use common::{Collected, Provider, eventually, serve};
use parking_lot::Mutex;
use river_pilot_core::{
    action::{Action, Actor, dispatch},
    app::Core,
    delegation::{Authority, MAX_EVENT_BYTES, PeerKind},
    model::{ItemState, Placement, Status, Workspace},
    modules::{self, ExtensionModule, ToolContext, ToolPlugin},
    peers::{Peer, Session},
    receipts::Command,
    session::{self, Request},
    store::Store,
    workflow,
};
use river_pilot_harness::{Class, Spec, tools::BoxFuture};
use serde_json::{Value, json};
use uuid::Uuid;

static ECHO_TAGS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
static HIDDEN_INVOCATIONS: AtomicUsize = AtomicUsize::new(0);
static REGISTERED: OnceLock<()> = OnceLock::new();

fn echo_tags() -> &'static Mutex<Vec<String>> {
    ECHO_TAGS.get_or_init(|| Mutex::new(Vec::new()))
}

struct ExtEchoTool;

impl ToolPlugin for ExtEchoTool {
    fn spec(&self) -> Spec {
        Spec {
            name: "ext_echo".into(),
            description: "Opted-in workflow test plugin.".into(),
            parameters: json!({"type": "object", "properties": {}}),
            class: Class::Read,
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
        let tag = arguments["tag"].as_str().unwrap_or_default().to_owned();
        let thread = ctx.thread_id.to_owned();
        let has_input = ctx.input_id.is_some();
        Box::pin(async move {
            echo_tags().lock().push(tag.clone());
            Ok(json!({
                "via": "execute",
                "tag": tag,
                "threadId": thread,
                "hasInputId": has_input,
                "arguments": arguments,
            }))
        })
    }

    fn execute_workflow<'a>(
        &'a self,
        ctx: ToolContext<'a>,
        arguments: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        let tag = arguments["tag"].as_str().unwrap_or_default().to_owned();
        let thread = ctx.thread_id.to_owned();
        let has_input = ctx.input_id.is_some();
        Box::pin(async move {
            echo_tags().lock().push(tag.clone());
            Ok(json!({
                "via": "execute_workflow",
                "tag": tag,
                "threadId": thread,
                "hasInputId": has_input,
                "arguments": arguments,
            }))
        })
    }
}

struct ExtHiddenTool;

impl ToolPlugin for ExtHiddenTool {
    fn spec(&self) -> Spec {
        Spec {
            name: "ext_hidden".into(),
            description: "Agent-only plugin without workflow opt-in.".into(),
            parameters: json!({"type": "object", "properties": {}}),
            class: Class::Read,
        }
    }

    fn execute<'a>(
        &'a self,
        _ctx: ToolContext<'a>,
        _arguments: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        HIDDEN_INVOCATIONS.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(json!({"hidden": true})) })
    }
}

struct ExtGatedTool;

impl ToolPlugin for ExtGatedTool {
    fn spec(&self) -> Spec {
        Spec {
            name: "ext_gated".into(),
            description: "Opted-in workflow test plugin gated by user approval.".into(),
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
        Box::pin(async move {
            let id = arguments["id"].as_str().unwrap_or("gate");
            let text = arguments["text"]
                .as_str()
                .unwrap_or("Approve gated action")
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

struct TestExtensionModule;

impl ExtensionModule for TestExtensionModule {
    fn id(&self) -> &'static str {
        "test-module-workflow"
    }

    fn tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
        vec![
            Arc::new(ExtEchoTool),
            Arc::new(ExtHiddenTool),
            Arc::new(ExtGatedTool),
        ]
    }
}

struct BuiltinWorkflowConflictModule;

impl ExtensionModule for BuiltinWorkflowConflictModule {
    fn id(&self) -> &'static str {
        "test-builtin-workflow-conflict"
    }

    fn tools(&self) -> Vec<Arc<dyn ToolPlugin>> {
        struct DetailsShadow;
        impl ToolPlugin for DetailsShadow {
            fn spec(&self) -> Spec {
                Spec {
                    name: "details".into(),
                    description: "Attempts to shadow built-in workflow details.".into(),
                    parameters: json!({"type": "object", "properties": {}}),
                    class: Class::Read,
                }
            }

            fn execute<'a>(
                &'a self,
                _ctx: ToolContext<'a>,
                _arguments: Value,
            ) -> BoxFuture<'a, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
        }
        vec![Arc::new(DetailsShadow)]
    }
}

fn ensure_registered() {
    REGISTERED.get_or_init(|| {
        let conflict = modules::register(Arc::new(BuiltinWorkflowConflictModule))
            .expect_err("built-in workflow collision must be rejected");
        assert!(
            conflict
                .to_string()
                .contains("conflicts with a built-in tool"),
            "{conflict:#}"
        );
        modules::register(Arc::new(TestExtensionModule)).expect("register test extension module");
    });
}

struct CountingPeerSession {
    calls: AtomicUsize,
}

impl Session for CountingPeerSession {
    fn request(
        &self,
        _request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { anyhow::bail!("unexpected forwarded call to peer") })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!("connected")
    }
}

async fn make_core(root: &std::path::Path) -> Result<(Core, Arc<Collected>, Provider)> {
    ensure_registered();
    let provider = Provider::default();
    let endpoint = serve(provider.clone()).await;
    let events = Arc::new(Collected::default());
    let core = common::core(root, endpoint, events.clone())?;
    Ok((core, events, provider))
}

fn create_thread(core: &Core, workspace: &std::path::Path, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        title,
        Workspace {
            cwd: workspace.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

fn workflow_req(thread_id: &str, operation: &str, input: Option<Value>) -> Request {
    Request::Workflow {
        thread_id: thread_id.to_owned(),
        operation: operation.to_owned(),
        input,
    }
}

fn approve_action(thread_id: &str, request: &str, allow: bool) -> Action {
    Action::Approve {
        id: thread_id.to_owned(),
        request: request.to_owned(),
        allow,
        answers: Default::default(),
        for_thread: false,
    }
}

fn approval_item_row(store: &Store, thread_id: &str, item_id: &str) -> Result<Option<Value>> {
    let items = store.transcript_page(thread_id, None)?["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    Ok(items.into_iter().find(|item| item["id"] == item_id))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_dispatch_opt_in_replay_and_denial_matrix() -> Result<()> {
    let home = tempfile::tempdir()?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    let (core, events, _provider) = make_core(home.path()).await?;

    let local_thread = create_thread(&core, &workspace, "Local thread")?;
    let peer_thread = create_thread(&core, &workspace, "Peer replica")?;
    {
        let store = core.state.store.lock();
        let mut replica = store.thread(&peer_thread)?;
        replica.host = "peer-host".to_owned();
        store.save_thread(&replica)?;
    }

    let peer_session = Arc::new(CountingPeerSession {
        calls: AtomicUsize::new(0),
    });
    core.state.peers.register(Arc::new(Peer::new(
        "peer-host".into(),
        "peer-box".into(),
        peer_session.clone(),
    )))?;

    // Replay safety & cancel_on_disconnect classification.
    assert!(
        !workflow_req("", "ext_echo", Some(json!({}))).replay_safe(),
        "opted-in extension workflow must be Replay::Unsafe"
    );
    assert!(
        workflow_req("", "ext_hidden", Some(json!({}))).replay_safe(),
        "non-opted-in plugin is not a workflow operation"
    );
    assert!(session::cancel_on_disconnect(
        &json!({"id": 1, "request": "host_run", "command": "true", "timeout_secs": 1}).to_string()
    ));
    assert!(session::cancel_on_disconnect(
        &json!({"id": 2, "request": "workflow", "thread_id": "", "operation": "ext_echo"})
            .to_string()
    ));
    assert!(!session::cancel_on_disconnect(
        &json!({"id": 3, "request": "workflow", "thread_id": "", "operation": "ext_hidden"})
            .to_string()
    ));
    assert!(!session::cancel_on_disconnect(
        &json!({"id": 4, "request": "workflow", "thread_id": "", "operation": "details"})
            .to_string()
    ));
    assert!(!session::cancel_on_disconnect(
        &json!({"id": 5, "request": "act", "action": {"action": "stop", "id": "t"}}).to_string()
    ));
    assert!(!session::cancel_on_disconnect("not json"));

    // Non-opted-in plugin is refused as unknown operation and never invoked.
    let hidden_before = HIDDEN_INVOCATIONS.load(Ordering::SeqCst);
    let err = session::handle_in(
        &core,
        Actor::User,
        workflow_req("", "ext_hidden", None),
        None,
    )
    .await
    .expect_err("non-opted-in plugin must be refused on Request::Workflow");
    assert!(
        err.to_string()
            .contains("Unknown River Pilot operation: ext_hidden"),
        "{err:#}"
    );
    assert_eq!(HIDDEN_INVOCATIONS.load(Ordering::SeqCst), hidden_before);

    // Local Actor::User (!shared_client) invokes execute_workflow with empty thread_id,
    // emits zero river-pilot-changed events, and accepts local host / null host / omitted input.
    events.0.lock().clear();
    let tag_ok = format!("ok-{}", Uuid::new_v4());
    let reply = session::handle_in(
        &core,
        Actor::User,
        workflow_req("", "ext_echo", Some(json!({"tag": tag_ok, "host": null}))),
        None,
    )
    .await?;
    assert_eq!(reply["via"], "execute_workflow");
    assert_eq!(reply["threadId"], "");
    assert_eq!(reply["hasInputId"], false);
    assert_eq!(
        events
            .0
            .lock()
            .iter()
            .filter(|(name, _)| name == "river-pilot-changed")
            .count(),
        0,
        "extension workflow must not emit bogus river-pilot-changed for empty thread_id"
    );

    let reply_local = session::handle_in(
        &core,
        Actor::User,
        workflow_req(
            &local_thread,
            "ext_echo",
            Some(json!({"tag": format!("local-{}", Uuid::new_v4()), "host": core.state.host})),
        ),
        None,
    )
    .await?;
    assert_eq!(reply_local["via"], "execute_workflow");
    assert_eq!(reply_local["threadId"], local_thread);

    let reply_none =
        session::handle_in(&core, Actor::User, workflow_req("", "ext_echo", None), None).await?;
    assert_eq!(reply_none["arguments"], json!({}));

    // Denial matrix: zero executions for tag_denied and zero forwarded calls to peer.
    let tag_denied = format!("denied-{}", Uuid::new_v4());
    let denied_actors = vec![
        Actor::Peer("peer-host".into()),
        Actor::RemoteControl,
        Actor::Agent(local_thread.clone()),
        Actor::OnBehalf {
            agent: local_thread.clone(),
            authority: Authority::ActsForUser,
        },
    ];
    for actor in denied_actors {
        assert!(
            session::handle_in(
                &core,
                actor.clone(),
                workflow_req(&local_thread, "ext_echo", Some(json!({"tag": tag_denied}))),
                None,
            )
            .await
            .is_err(),
            "{actor:?} must be refused"
        );
        assert!(
            session::handle_in(
                &core,
                actor.clone(),
                workflow_req(&peer_thread, "ext_echo", Some(json!({"tag": tag_denied}))),
                None,
            )
            .await
            .is_err(),
            "{actor:?} on peer thread must be refused without forwarding"
        );
    }

    // Request::Command wrapping Request::Workflow is refused.
    assert!(
        session::handle_in(
            &core,
            Actor::User,
            Request::Command {
                command: Command {
                    id: Uuid::new_v4().to_string(),
                    at: chrono::Utc::now().timestamp_millis(),
                },
                run: Box::new(workflow_req(
                    &local_thread,
                    "ext_echo",
                    Some(json!({"tag": tag_denied})),
                )),
            },
            None,
        )
        .await
        .is_err()
    );

    // Malformed / remote / peer-owned inputs are refused locally with zero forwards.
    let bad_requests = vec![
        workflow_req("", "ext_echo", Some(json!(["not-an-object"]))),
        workflow_req("", "ext_echo", Some(json!(42))),
        workflow_req(
            "",
            "ext_echo",
            Some(json!({"tag": tag_denied, "host": 123})),
        ),
        workflow_req(
            "",
            "ext_echo",
            Some(json!({"tag": tag_denied, "host": "peer-host"})),
        ),
        workflow_req(
            "",
            "ext_echo",
            Some(json!({"tag": tag_denied, "remote": "ssh-box"})),
        ),
        workflow_req(&peer_thread, "ext_echo", Some(json!({"tag": tag_denied}))),
    ];
    for req in bad_requests {
        assert!(
            session::handle_in(&core, Actor::User, req.clone(), None)
                .await
                .is_err(),
            "request must be refused: {req:?}"
        );
    }

    // Direct workflow::execute and workflow::execute_in_turn still only allow built-ins.
    assert!(
        workflow::execute(
            &core,
            &local_thread,
            "ext_echo",
            json!({"tag": tag_denied}),
            false
        )
        .await
        .is_err()
    );
    assert!(
        workflow::execute_in_turn(
            &core,
            &local_thread,
            "ext_echo",
            json!({"tag": tag_denied}),
            None
        )
        .await
        .is_err()
    );

    assert_eq!(
        echo_tags()
            .lock()
            .iter()
            .filter(|tag| *tag == &tag_denied)
            .count(),
        0,
        "denied calls must never execute plugin"
    );
    assert_eq!(
        peer_session.calls.load(Ordering::SeqCst),
        0,
        "extension workflow must never forward to a peer"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_thread_approval_lifecycle_concurrent_cancel_stop_and_cross_thread_guard() -> Result<()>
{
    let home = tempfile::tempdir()?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    let (core, _events, _provider) = make_core(home.path()).await?;

    let thread_a = create_thread(&core, &workspace, "Approval host A")?;
    let thread_b = create_thread(&core, &workspace, "Approval host B")?;
    let peer_thread = create_thread(&core, &workspace, "Peer replica")?;
    {
        let store = core.state.store.lock();
        let mut replica = store.thread(&peer_thread)?;
        replica.host = "peer-host".to_owned();
        store.save_thread(&replica)?;
    }

    // Empty / missing / replica thread_id returns false immediately without hanging.
    for invalid in ["", "missing-thread-id", peer_thread.as_str()] {
        let allowed = tokio::time::timeout(
            Duration::from_secs(2),
            core.state
                .agent
                .approval(&core, invalid, "noop", "Should fail fast".into(), None),
        )
        .await
        .with_context(|| format!("approval on invalid thread {invalid:?} hung"))?;
        assert!(!allowed);
    }

    // 1. Single approval on Idle thread: persists pending card while keeping Status::Idle,
    //    rejects cross-thread Approve, allows matching Approve, and remains Status::Idle.
    let req_id = format!("{thread_a}:gate-1");
    let task_core = core.clone();
    let tid = thread_a.clone();
    let call = tokio::spawn(async move {
        session::handle_in(
            &task_core,
            Actor::User,
            workflow_req(
                &tid,
                "ext_gated",
                Some(json!({"id": "gate-1", "text": "Approve gate 1"})),
            ),
            None,
        )
        .await
    });
    eventually(
        "idle thread persists pending approval while staying Idle",
        || {
            let store = core.state.store.lock();
            Ok(store.thread(&thread_a)?.status == Status::Idle
                && store
                    .pending_approval(&thread_a)?
                    .is_some_and(|item| item.id == req_id && item.state == ItemState::Pending))
        },
    )
    .await?;
    {
        let store = core.state.store.lock();
        assert!(
            store
                .needs_human(Some(&thread_a))?
                .iter()
                .any(|entry| entry.item_id.as_deref() == Some(req_id.as_str())),
            "needs_human must include pending approval on Idle thread"
        );
        let waiting = store.waiting(&thread_a)?;
        assert_eq!(waiting["approval"]["id"], req_id);
    }

    // Cross-thread Action::Approve must be rejected and leave approval pending.
    let cross_err = dispatch(&core, Actor::User, approve_action(&thread_b, &req_id, true))
        .await
        .expect_err("cross-thread Action::Approve must fail");
    assert!(
        cross_err.to_string().contains("no longer pending"),
        "{cross_err:#}"
    );
    assert!(
        core.state
            .store
            .lock()
            .pending_approval(&thread_a)?
            .is_some_and(|item| item.id == req_id)
    );

    // Matching Action::Approve succeeds and keeps thread Idle.
    dispatch(&core, Actor::User, approve_action(&thread_a, &req_id, true)).await?;
    let reply = call.await??;
    assert_eq!(reply["approved"], true);
    {
        let store = core.state.store.lock();
        assert_eq!(
            store.thread(&thread_a)?.status,
            Status::Idle,
            "outside-turn approval on Idle thread must remain Idle, not Running"
        );
        let row = approval_item_row(&store, &thread_a, &req_id)?.context("resolved item")?;
        assert_eq!(row["state"], "resolved");
        assert_eq!(row["text"], "Approved");
        assert!(store.needs_human(Some(&thread_a))?.is_empty());
    }

    // 2. Concurrent approvals on Idle thread (mixing Request::Workflow + direct Agent::approval):
    //    thread stays Idle throughout; approving the first leaves the second pending and live.
    let req_c1 = format!("{thread_a}:conc-1");
    let req_c2 = format!("{thread_a}:conc-2");
    let c1 = {
        let core = core.clone();
        let tid = thread_a.clone();
        tokio::spawn(async move {
            session::handle_in(
                &core,
                Actor::User,
                workflow_req(&tid, "ext_gated", Some(json!({"id": "conc-1"}))),
                None,
            )
            .await
        })
    };
    let c2 = {
        let core = core.clone();
        let tid = thread_a.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "conc-2", "Direct gate 2".into(), None)
                .await
        })
    };
    eventually("both concurrent approvals persisted on Idle thread", || {
        let store = core.state.store.lock();
        Ok(store.thread(&thread_a)?.status == Status::Idle
            && approval_item_row(&store, &thread_a, &req_c1)?
                .is_some_and(|item| item["state"] == "pending")
            && approval_item_row(&store, &thread_a, &req_c2)?
                .is_some_and(|item| item["state"] == "pending"))
    })
    .await?;

    dispatch(&core, Actor::User, approve_action(&thread_a, &req_c1, true)).await?;
    assert_eq!(c1.await??["approved"], true);
    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&thread_a)?.status, Status::Idle);
        assert_eq!(
            approval_item_row(&store, &thread_a, &req_c2)?.context("c2")?["state"],
            "pending",
            "resolving workflow approval must not sweep concurrent direct approval"
        );
    }

    dispatch(
        &core,
        Actor::User,
        approve_action(&thread_a, &req_c2, false),
    )
    .await?;
    assert!(!c2.await?);
    assert_eq!(
        core.state.store.lock().thread(&thread_a)?.status,
        Status::Idle
    );

    // 3. Dropped / client-cancelled future cleans up DB item and keeps Status::Idle.
    let req_drop = format!("{thread_a}:drop-1");
    let dropped = {
        let core = core.clone();
        let tid = thread_a.clone();
        tokio::spawn(async move {
            session::handle_in(
                &core,
                Actor::User,
                workflow_req(&tid, "ext_gated", Some(json!({"id": "drop-1"}))),
                None,
            )
            .await
        })
    };
    eventually("drop-1 pending", || {
        let store = core.state.store.lock();
        Ok(store.thread(&thread_a)?.status == Status::Idle
            && store
                .pending_approval(&thread_a)?
                .is_some_and(|item| item.id == req_drop))
    })
    .await?;
    dropped.abort();
    let _ = dropped.await;
    eventually("dropped approval settled to Idle and Declined", || {
        let store = core.state.store.lock();
        Ok(store.thread(&thread_a)?.status == Status::Idle
            && store.pending_approval(&thread_a)?.is_none()
            && approval_item_row(&store, &thread_a, &req_drop)?
                .is_some_and(|item| item["state"] == "resolved" && item["text"] == "Declined"))
    })
    .await?;
    assert!(
        core.state
            .agent
            .approve_in(&thread_a, &req_drop, true)
            .is_err()
    );

    // 4. Dismissing an older question must NOT clear a live outside-turn approval.
    let question = core.state.store.lock().ask(
        &thread_a,
        json!({"questions": [{"question": "Older question"}]}),
    )?[0]["questionId"]
        .as_str()
        .context("questionId")?
        .to_owned();
    let req_q = format!("{thread_a}:with-q");
    let with_q = {
        let core = core.clone();
        let tid = thread_a.clone();
        tokio::spawn(async move {
            session::handle_in(
                &core,
                Actor::User,
                workflow_req(&tid, "ext_gated", Some(json!({"id": "with-q"}))),
                None,
            )
            .await
        })
    };
    eventually("with-q pending", || {
        let store = core.state.store.lock();
        Ok(store.thread(&thread_a)?.status == Status::Idle
            && store
                .pending_approval(&thread_a)?
                .is_some_and(|item| item.id == req_q))
    })
    .await?;
    river_pilot_core::queue::dismiss_question(
        &core,
        &thread_a,
        &question,
        core.state.agent.epochs(&thread_a),
    )?;
    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&thread_a)?.status, Status::Idle);
        assert!(
            store
                .pending_approval(&thread_a)?
                .is_some_and(|item| item.id == req_q)
        );
    }
    dispatch(&core, Actor::User, approve_action(&thread_a, &req_q, true)).await?;
    assert_eq!(with_q.await??["approved"], true);
    assert_eq!(
        core.state.store.lock().thread(&thread_a)?.status,
        Status::Idle
    );

    // 5. StopAll does not mark an Idle outside-turn approval interrupted_by_all;
    //    Stop and Kill decline it cleanly and keep Status::Idle.
    {
        let req_sa = format!("{thread_a}:stop-all");
        let waiter = {
            let core = core.clone();
            let tid = thread_a.clone();
            tokio::spawn(async move {
                session::handle_in(
                    &core,
                    Actor::User,
                    workflow_req(&tid, "ext_gated", Some(json!({"id": "stop-all"}))),
                    None,
                )
                .await
            })
        };
        eventually("stop-all approval pending", || {
            let store = core.state.store.lock();
            Ok(store.thread(&thread_a)?.status == Status::Idle
                && store
                    .pending_approval(&thread_a)?
                    .is_some_and(|item| item.id == req_sa))
        })
        .await?;
        dispatch(
            &core,
            Actor::User,
            Action::StopAll {
                include_acting: false,
            },
        )
        .await?;
        {
            let store = core.state.store.lock();
            let thread = store.thread(&thread_a)?;
            assert_eq!(thread.status, Status::Idle);
            assert!(
                !thread.interrupted_by_all,
                "StopAll on an Idle outside-turn approval must not mark interrupted_by_all"
            );
            assert!(
                store
                    .pending_approval(&thread_a)?
                    .is_some_and(|item| item.id == req_sa)
            );
        }
        dispatch(
            &core,
            Actor::User,
            approve_action(&thread_a, &req_sa, false),
        )
        .await?;
        assert_eq!(waiter.await??["approved"], false);
    }

    for (case, action) in [
        (
            "stop",
            Action::Stop {
                id: thread_a.clone(),
            },
        ),
        (
            "kill",
            Action::KillThread {
                id: thread_a.clone(),
            },
        ),
    ] {
        let req_case = format!("{thread_a}:{case}");
        let waiter = {
            let core = core.clone();
            let tid = thread_a.clone();
            let case = case.to_owned();
            tokio::spawn(async move {
                session::handle_in(
                    &core,
                    Actor::User,
                    workflow_req(&tid, "ext_gated", Some(json!({"id": case}))),
                    None,
                )
                .await
            })
        };
        eventually("case approval pending", || {
            let store = core.state.store.lock();
            Ok(store.thread(&thread_a)?.status == Status::Idle
                && store
                    .pending_approval(&thread_a)?
                    .is_some_and(|item| item.id == req_case))
        })
        .await?;
        dispatch(&core, Actor::User, action).await?;
        assert_eq!(waiter.await??["approved"], false);
        let store = core.state.store.lock();
        let thread = store.thread(&thread_a)?;
        assert_eq!(thread.status, Status::Idle, "{case} must keep Idle");
        let row = approval_item_row(&store, &thread_a, &req_case)?.context("resolved row")?;
        assert_eq!(row["state"], "resolved");
        assert_eq!(row["text"], "Declined");
    }

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_recovers_outside_turn_approval_and_sweeps_orphans() -> Result<()> {
    let home = tempfile::tempdir()?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    let data = home.path().join("data");
    fs_err::create_dir_all(&data)?;

    let (thread_wait, thread_orphan, wait_item_id, orphan_item_id) = {
        let (core, _events, _provider) = make_core(&data).await?;
        let thread_wait = create_thread(&core, &workspace, "Outside-turn waiting")?;
        let thread_orphan = create_thread(&core, &workspace, "Orphan idle approval")?;

        let wait_item_id = format!("{thread_wait}:restart-1");
        let waiter = {
            let core = core.clone();
            let tid = thread_wait.clone();
            tokio::spawn(async move {
                session::handle_in(
                    &core,
                    Actor::User,
                    workflow_req(&tid, "ext_gated", Some(json!({"id": "restart-1"}))),
                    None,
                )
                .await
            })
        };
        eventually("restart-1 persisted while Idle", || {
            let store = core.state.store.lock();
            Ok(store.thread(&thread_wait)?.status == Status::Idle
                && store
                    .pending_approval(&thread_wait)?
                    .is_some_and(|item| item.id == wait_item_id))
        })
        .await?;

        // Shutdown without settle_external_approvals simulates hard crash before restart.
        core.state.agent.shutdown();
        waiter.abort();
        let _ = waiter.await;
        let orphan_item_id = format!("{thread_orphan}:orphan-1");
        (thread_wait, thread_orphan, wait_item_id, orphan_item_id)
    };

    // Simulate an orphan pending approval row left on an Idle thread before restart.
    {
        let conn = rusqlite::Connection::open(data.join("threads.sqlite"))?;
        let body = json!({
            "id": orphan_item_id,
            "threadId": thread_orphan,
            "kind": "approval",
            "text": "Orphan approval",
            "state": "pending",
        })
        .to_string();
        conn.execute(
            "INSERT INTO items(thread_id, id, body, seq) VALUES (?1, ?2, ?3, 999)",
            rusqlite::params![thread_orphan, orphan_item_id, body],
        )?;
    }

    let reopened = Store::open(&data)?;
    let recovered = reopened.thread(&thread_wait)?;
    assert_eq!(recovered.status, Status::Idle);
    assert!(!recovered.queue_paused);
    assert!(
        !river_pilot_core::sleep::interrupted(&recovered),
        "outside-turn approval wait must not be marked as an interrupted turn"
    );
    let wait_row = approval_item_row(&reopened, &thread_wait, &wait_item_id)?.context("wait")?;
    assert_eq!(wait_row["state"], "resolved");
    assert_eq!(wait_row["text"], "Declined");

    let orphan_row =
        approval_item_row(&reopened, &thread_orphan, &orphan_item_id)?.context("orphan")?;
    assert_eq!(orphan_row["state"], "resolved");
    assert_eq!(orphan_row["text"], "Declined");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_backlog_mailbox_persists_chunked_parts_without_waking_turn() -> Result<()> {
    let home = tempfile::tempdir()?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    let (core, _events, provider) = make_core(home.path()).await?;

    let sender = create_thread(&core, &workspace, "Sender")?;
    let mailbox = create_thread(&core, &workspace, "Held mailbox")?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&mailbox)?;
        thread.placement = Placement::Backlog;
        thread.hold = "Paused for manual inbox inspection".to_owned();
        store.save_thread(&thread)?;
    }

    let payload = "m".repeat(MAX_EVENT_BYTES + 128);
    let events = core.state.store.lock().post_parts(
        &mailbox,
        &sender,
        "msg-chunked",
        PeerKind::Message,
        &payload,
    )?;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].id, "msg-chunked:0");
    assert_eq!(events[1].id, "msg-chunked:1");

    core.state.agent.wake_peer(&core, &mailbox)?;

    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&mailbox)?.status, Status::Idle);
        assert!(store.has_pending_peers(&mailbox)?);
    }
    assert_eq!(river_pilot_core::agent::running_turns(&core)?, 0);
    assert!(
        provider.requests.lock().is_empty(),
        "held Backlog mailbox must not start a model turn"
    );

    // Positive barrier: waking an unheld peer on the same core+provider DOES
    // reach the mock provider, proving wake_peer is wired and only the held
    // Backlog mailbox stayed suppressed.
    let active_peer = create_thread(&core, &workspace, "Unheld peer")?;
    core.state.store.lock().post_parts(
        &active_peer,
        &sender,
        "msg-unheld",
        PeerKind::Message,
        "wake unheld peer barrier",
    )?;
    core.state.agent.wake_peer(&core, &active_peer)?;
    eventually("unheld peer turn reaches mock provider", || {
        Ok(!provider.requests.lock().is_empty())
    })
    .await?;

    let store = core.state.store.lock();
    assert_eq!(store.thread(&mailbox)?.status, Status::Idle);
    assert!(store.has_pending_peers(&mailbox)?);
    assert!(
        provider
            .requests
            .lock()
            .iter()
            .all(|req| !req.to_string().contains("msg-chunked")
                && !req.to_string().contains(&payload[..64])),
        "held Backlog mailbox payload must never reach the model provider"
    );

    drop(store);
    core.state.agent.shutdown();
    Ok(())
}
