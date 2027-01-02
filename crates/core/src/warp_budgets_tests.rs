//! Integration and unit tests for per-warp token budgets (PR 1a, pre-call wait gate).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use anyhow::Result;
use parking_lot::Mutex;
use river_pilot_harness::{
    ResponsesClient,
    responses::{Request, Usage},
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::{
    action::{Action, Actor, dispatch},
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::{PeerKind, RequestState},
    model::{Persistence, Status, ThreadSleep, Workspace},
    peers::{Peer, Session as PeerSession},
    session::Request as SessionRequest,
    stop_all_tests::{
        ModelServer, core, core_with_model, create, locked_store, reopen_with, until,
    },
    store::Store,
    warp_budgets::{
        MAX_WARP_BUDGET_TOKENS, MIN_WARP_BUDGET_TOKENS, WARP_BUDGETS_EVENT, WarpBudget,
        WarpBudgetPatch, counted_tokens, format_tokens,
    },
};

struct RecordingWire(Mutex<Vec<SessionRequest>>);

impl RecordingWire {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(Vec::new())))
    }
}

impl PeerSession for RecordingWire {
    fn request(
        &self,
        request: SessionRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            self.0.lock().push(request);
            Ok(json!({}))
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
    }
}

struct CaptureEvents(Mutex<Vec<(String, Value)>>);

impl Events for CaptureEvents {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.0.lock().push((name.to_owned(), payload));
        Ok(())
    }
}

async fn read_full_http(stream: &mut tokio::net::TcpStream) -> String {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 16_384];
    let mut expected: Option<usize> = None;
    loop {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if expected.is_none()
            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&raw[..pos]);
            let cl = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            expected = Some(pos + 4 + cl);
        }
        if expected.is_some_and(|need| raw.len() >= need) {
            break;
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

fn sse_model(
    handler: impl Fn(usize, &str) -> String + Send + Sync + 'static,
) -> Result<(ModelServer, Arc<AtomicUsize>)> {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let handler = Arc::new(handler);
    let server = ModelServer::start("warp-budget-sse", move |mut stream| {
        let calls = counted.clone();
        let handler = handler.clone();
        async move {
            let req = read_full_http(&mut stream).await;
            let idx = calls.fetch_add(1, Ordering::SeqCst);
            let body = handler(idx, &req);
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    })?;
    Ok((server, calls))
}

fn sse_text_reply(id: &str, text: &str, input_tokens: u64, output_tokens: u64) -> String {
    let item = json!({
        "type": "message",
        "id": format!("msg_{id}"),
        "role": "assistant",
        "content": [{"type": "output_text", "text": text}]
    });
    let completed = json!({
        "type": "response.completed",
        "response": {
            "id": format!("resp_{id}"),
            "status": "completed",
            "output": [item],
            "usage": {
                "input_tokens": input_tokens,
                "output_tokens": output_tokens,
                "total_tokens": input_tokens + output_tokens
            }
        }
    });
    format!(
        "event: response.output_item.done\ndata: {}\n\nevent: response.completed\ndata: {}\n\n",
        json!({"type": "response.output_item.done", "item": item}),
        completed
    )
}

fn sse_tool_call_reply(
    id: &str,
    call_id: &str,
    name: &str,
    arguments: &str,
    input_tokens: u64,
    output_tokens: u64,
) -> String {
    let item = json!({
        "type": "function_call",
        "id": format!("fc_{id}"),
        "call_id": call_id,
        "name": name,
        "arguments": arguments
    });
    let completed = json!({
        "type": "response.completed",
        "response": {
            "id": format!("resp_{id}"),
            "status": "completed",
            "output": [item],
            "usage": {
                "input_tokens": input_tokens,
                "output_tokens": output_tokens,
                "total_tokens": input_tokens + output_tokens
            }
        }
    });
    format!(
        "event: response.output_item.done\ndata: {}\n\nevent: response.completed\ndata: {}\n\n",
        json!({"type": "response.output_item.done", "item": item}),
        completed
    )
}

fn make_thread_in_dir(store: &mut Store, title: &str, cwd: &std::path::Path) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        title,
        Workspace {
            cwd: cwd.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let mut t = store.thread(&id)?;
    t.model = "test/model".into();
    store.save_thread(&t)?;
    Ok(id)
}

fn core_capturing(root: &std::path::Path, base_url: &str) -> Result<(Core, Arc<CaptureEvents>)> {
    let config = Config {
        providers: vec![crate::provider::Provider::new(
            "test",
            crate::provider::Api::Responses,
            base_url,
            river_pilot_harness::Credential::Token("test-key".into()),
        )],
        ..Config::default()
    };
    let events = Arc::new(CaptureEvents(Mutex::new(Vec::new())));
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        locked_store(root)?,
        config,
        None,
    )?;
    Ok((
        Core::new(Arc::new(state), events.clone(), Arc::new(NoopPlatform)),
        events,
    ))
}

/// Invariant 1: Clearing (and raising/resetting) a spent budget releases parked
/// threads immediately, withdraws the Needs-you card, and finishes the turn.
#[tokio::test]
async fn clearing_and_raising_spent_budget_releases_parked_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("README.md"), "hello")?;
    let (model, calls) = sse_model(|idx, _| {
        if idx == 0 {
            // Tool call consumes 1,000 tokens (> 500 budget). Local read_file finishes,
            // then the next model call parks in Status::Waiting at the pre-call gate.
            sse_tool_call_reply(
                "0",
                "call_0",
                "read_file",
                r#"{"path":"README.md"}"#,
                800,
                200,
            )
        } else {
            sse_text_reply(&idx.to_string(), "Continued after clear", 100, 50)
        }
    })?;
    let (core, events) = core_capturing(root.path(), &model.url)?;
    let t1 = make_thread_in_dir(&mut core.state.store.lock(), "Worker 1", root.path())?;
    let warp_id = dispatch(
        &core,
        Actor::User,
        Action::CreateWarp {
            name: "Alpha".into(),
            color: None,
            threads: vec![t1.clone()],
            budget_limit: Some(500),
        },
    )
    .await?["id"]
        .as_str()
        .unwrap()
        .to_owned();

    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: t1.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Inspect README".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;

    until(
        "t1 finishes local read_file and parks while staying Status::Running",
        || {
            let store = core.state.store.lock();
            let t = store.thread(&t1)?;
            Ok(store.warp_budget(&warp_id)?.is_some_and(|b| b.is_spent())
                && t.status == Status::Running
                && core.state.agent.is_budget_parked(&t1))
        },
    )
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        core.state
            .notices
            .lock()
            .iter()
            .any(|n| n.edit_warp.as_deref() == Some(warp_id.as_str()))
    );

    // Clear the spent budget -> immediately withdraws card, emits [], and releases t1!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: warp_id.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Clear),
        },
    )
    .await?;

    assert!(
        core.state
            .notices
            .lock()
            .iter()
            .all(|n| n.edit_warp.as_deref() != Some(warp_id.as_str()))
    );
    assert!(core.state.store.lock().warp_budget(&warp_id)?.is_none());
    let last_budget_event = events
        .0
        .lock()
        .iter()
        .rev()
        .find(|(name, _)| name == WARP_BUDGETS_EVENT)
        .map(|(_, payload)| payload.clone());
    assert_eq!(last_budget_event, Some(json!([])));

    until("t1 resumes from park and finishes cleanly", || {
        let store = core.state.store.lock();
        Ok(calls.load(Ordering::SeqCst) >= 2
            && store.thread(&t1)?.status == Status::Idle
            && !core.state.agent.is_budget_parked(&t1))
    })
    .await?;

    core.state.agent.shutdown();
    Ok(())
}

/// Invariant 1 companions: dissolving a warp, replicated dissolution (`DISSOLVED_WARPS`),
/// and moving a parked thread out of a spent warp all release parked threads immediately.
#[tokio::test]
async fn dissolving_replicated_dissolution_and_move_out_release_parked_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, calls) = sse_model(|idx, _| sse_text_reply(&idx.to_string(), "Released", 50, 20))?;
    let core = core_with_model(root.path(), &model.url)?;
    let (t_move, t_dissolve, t_rep, w1, w2) = {
        let mut store = core.state.store.lock();
        let t_move = make_thread_in_dir(&mut store, "MoveOut", root.path())?;
        let t_dissolve = make_thread_in_dir(&mut store, "Dissolve", root.path())?;
        let t_rep = make_thread_in_dir(&mut store, "RepDissolve", root.path())?;
        let w1 = store.create_warp("W1")?;
        let w2 = store.create_warp("W2")?;
        store.assign_warp(&t_move, Some(&w1.id))?;
        store.assign_warp(&t_dissolve, Some(&w1.id))?;
        store.assign_warp(&t_rep, Some(&w2.id))?;
        store.set_warp_budget_in(&w1.id, 100, false)?;
        store.add_warp_budget_usage(&t_move, 100)?;
        store.set_warp_budget_in(&w2.id, 100, false)?;
        store.add_warp_budget_usage(&t_rep, 100)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        (t_move, t_dissolve, t_rep, w1.id, w2.id)
    };

    for tid in [&t_move, &t_dissolve, &t_rep] {
        dispatch(
            &core,
            Actor::User,
            Action::Send {
                id: tid.clone(),
                request: Some(Uuid::new_v4().to_string()),
                prompt: "Park on spent budget".into(),
                skills: Vec::new(),
                attachments: Vec::new(),
                delivery: crate::queue::Delivery::Now,
                page: None,
            },
        )
        .await?;
    }
    until(
        "all three threads parked while staying Status::Running",
        || {
            let store = core.state.store.lock();
            Ok([&t_move, &t_dissolve, &t_rep].iter().all(|id| {
                store.thread(id).is_ok_and(|t| t.status == Status::Running)
                    && core.state.agent.is_budget_parked(id)
            }))
        },
    )
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 1. User moves t_move out of w1 -> t_move releases and finishes while t_dissolve stays parked.
    dispatch(
        &core,
        Actor::User,
        Action::AssignWarp {
            id: t_move.clone(),
            warp: None,
        },
    )
    .await?;
    until("t_move finishes after leaving w1", || {
        Ok(core.state.store.lock().thread(&t_move)?.status == Status::Idle)
    })
    .await?;
    assert_eq!(
        core.state.store.lock().thread(&t_dissolve)?.status,
        Status::Running
    );
    assert!(core.state.agent.is_budget_parked(&t_dissolve));

    // 2. User dissolves w1 -> t_dissolve releases and finishes!
    dispatch(&core, Actor::User, Action::DeleteWarp { warp: w1.clone() }).await?;
    until("t_dissolve finishes after w1 dissolved", || {
        Ok(core.state.store.lock().thread(&t_dissolve)?.status == Status::Idle)
    })
    .await?;

    // 3. Replicated DISSOLVED_WARPS from a peer MUST NOT dissolve locally budgeted w2!
    // (Prevents an agent on a linked peer from dissolving a budgeted warp.)
    crate::replica::apply(
        &core,
        "remote-peer",
        crate::warps::DISSOLVED_WARPS,
        &json!([w2]),
    )?;
    {
        let store = core.state.store.lock();
        assert!(
            store.warp(&w2).is_ok(),
            "locally budgeted warp must resist peer dissolution"
        );
        assert!(store.warp_budget(&w2)?.is_some());
        assert_eq!(store.thread(&t_rep)?.status, Status::Running);
        assert!(core.state.agent.is_budget_parked(&t_rep));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Local human DeleteWarp on w2 still dissolves and releases t_rep!
    dispatch(&core, Actor::User, Action::DeleteWarp { warp: w2.clone() }).await?;
    until("t_rep finishes after local user DeleteWarp", || {
        Ok(core.state.store.lock().thread(&t_rep)?.status == Status::Idle)
    })
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    core.state.agent.shutdown();
    Ok(())
}

/// Invariant 2: A delegated child parks at the budget gate while keeping its
/// parent's active request open; raising the budget completes and delivers the reply.
#[tokio::test]
async fn delegated_child_parks_and_keeps_parent_request_open() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("a.txt"), "data")?;
    let (model, calls) = sse_model(|idx, _| {
        if idx == 0 {
            sse_tool_call_reply(
                "c0",
                "call_c0",
                "read_file",
                r#"{"path":"a.txt"}"#,
                700,
                100,
            )
        } else {
            sse_text_reply("c1", "Child final answer", 80, 20)
        }
    })?;
    let core = core_with_model(root.path(), &model.url)?;
    let (parent, child, warp_id) = {
        let mut store = core.state.store.lock();
        let parent = make_thread_in_dir(&mut store, "Parent", root.path())?;
        let child = make_thread_in_dir(&mut store, "Child", root.path())?;
        let warp = store.create_warp("Team")?;
        store.assign_warp(&parent, Some(&warp.id))?;
        store.pause_queue(&parent)?;
        store.assign_warp(&child, Some(&warp.id))?;
        store.delegate(&child, &parent)?;
        store.set_warp_budget_in(&warp.id, 500, false)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        (parent, child, warp.id)
    };

    let (req_id, _) = crate::queue::submit(
        &core,
        &child,
        "Analyze a.txt".into(),
        Vec::new(),
        Vec::new(),
        crate::queue::Delivery::Now,
        crate::queue::RequestOrigin::Send {
            from: Some(parent.clone()),
            request: None,
        },
        core.state.agent.epochs(&child),
    )?;

    until(
        "child parks while staying Status::Running with parent request still open",
        || {
            let store = core.state.store.lock();
            Ok(store.thread(&child)?.status == Status::Running
                && core.state.agent.is_budget_parked(&child))
        },
    )
    .await?;

    {
        let store = core.state.store.lock();
        assert!(
            store
                .requests(&child, RequestState::Active)?
                .iter()
                .any(|r| r.id == req_id)
        );
        assert!(!store.has_pending_peers(&parent)?);
    }

    // Raise budget -> child unparks in place and delivers real reply to parent!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: warp_id.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 5_000,
                reset_used: false,
            }),
        },
    )
    .await?;

    until("child delivers reply to parent", || {
        let store = core.state.store.lock();
        Ok(calls.load(Ordering::SeqCst) >= 2
            && store.requests(&child, RequestState::Active)?.is_empty()
            && store.has_pending_peers(&parent)?)
    })
    .await?;

    let peers = core.state.store.lock().take_peers(&parent, None)?.0;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].kind, PeerKind::Result);
    assert!(peers[0].text.contains("Child final answer"));

    core.state.agent.shutdown();
    Ok(())
}

/// Invariant 2: FIFO queue order behind a parked turn is preserved; Stop while
/// parked cancels cleanly; persistent ticks skip spent warps without steering/re-parking.
#[tokio::test]
async fn fifo_queue_stop_while_parked_and_persistent_tick_skip() -> Result<()> {
    let root = tempfile::tempdir()?;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let cap = seen.clone();
    let (model, calls) = sse_model(move |idx, req| {
        cap.lock().push(req.to_owned());
        sse_text_reply(&idx.to_string(), &format!("Reply {idx}"), 50, 20)
    })?;
    let core = core_with_model(root.path(), &model.url)?;
    let (t_queue, t_stop, t_tick, warp_id) = {
        let mut store = core.state.store.lock();
        let t_queue = make_thread_in_dir(&mut store, "Queued", root.path())?;
        let t_stop = make_thread_in_dir(&mut store, "Stoppable", root.path())?;
        let t_tick = make_thread_in_dir(&mut store, "Persistent", root.path())?;
        let warp = store.create_warp("QueueWarp")?;
        for id in [&t_queue, &t_stop, &t_tick] {
            store.assign_warp(id, Some(&warp.id))?;
        }
        // Persistent thread with an already-due tick while budget is spent.
        let mut pt = store.thread(&t_tick)?;
        pt.persistent = Some(Persistence::new(60));
        pt.sleep = Some(ThreadSleep {
            until: "2020-01-01T00:00:00Z".into(),
            reminder: String::new(),
            pending: false,
            tick: true,
            failures: 0,
            interval_secs: Some(60),
        });
        store.save_thread(&pt)?;
        store.set_warp_budget_in(&warp.id, 100, false)?;
        store.add_warp_budget_usage(&t_queue, 100)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        (t_queue, t_stop, t_tick, warp.id)
    };

    // Persistent tick must be skipped while warp budget is spent!
    let woke = core
        .state
        .store
        .lock()
        .wake_requests_due("2030-01-01T00:00:00Z")?;
    assert!(
        woke.iter().all(|(t, _)| t.id != t_tick),
        "persistent tick must not fire while warp budget is spent"
    );

    // Park t_queue on Q1, then queue Q2 and Q3 behind it; also park t_stop.
    for (tid, prompt, delivery) in [
        (&t_queue, "FIRST_PROMPT", crate::queue::Delivery::Now),
        (&t_stop, "STOP_ME", crate::queue::Delivery::Now),
    ] {
        dispatch(
            &core,
            Actor::User,
            Action::Send {
                id: tid.clone(),
                request: Some(Uuid::new_v4().to_string()),
                prompt: prompt.into(),
                skills: Vec::new(),
                attachments: Vec::new(),
                delivery,
                page: None,
            },
        )
        .await?;
    }
    until("t_queue and t_stop parked in Status::Waiting", || {
        Ok(core.state.agent.is_budget_parked(&t_queue)
            && core.state.agent.is_budget_parked(&t_stop))
    })
    .await?;

    for prompt in ["SECOND_PROMPT", "THIRD_PROMPT"] {
        dispatch(
            &core,
            Actor::User,
            Action::Send {
                id: t_queue.clone(),
                request: Some(Uuid::new_v4().to_string()),
                prompt: prompt.into(),
                skills: Vec::new(),
                attachments: Vec::new(),
                delivery: crate::queue::Delivery::Queue,
                page: None,
            },
        )
        .await?;
    }

    // Stop while parked cancels cleanly without hanging or staying Waiting!
    dispatch(&core, Actor::User, Action::Stop { id: t_stop.clone() }).await?;
    until("t_stop cancels cleanly", || {
        let store = core.state.store.lock();
        Ok(store.thread(&t_stop)?.status == Status::Idle
            && !core.state.agent.is_budget_parked(&t_stop))
    })
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Reset used -> Q1, Q2, Q3 execute in exact FIFO order; t_stop stays stopped!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: warp_id.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 1_000,
                reset_used: true,
            }),
        },
    )
    .await?;

    until("all three FIFO prompts complete", || {
        let store = core.state.store.lock();
        Ok(calls.load(Ordering::SeqCst) >= 3
            && store.queued(Some(&t_queue))?.is_empty()
            && store.thread(&t_queue)?.status == Status::Idle)
    })
    .await?;

    let prompts: Vec<String> = seen
        .lock()
        .iter()
        .filter(|req| req.contains(&t_queue))
        .cloned()
        .collect();
    assert_eq!(prompts.len(), 3, "expected 3 FIFO calls for t_queue");
    assert!(prompts[0].contains("FIRST_PROMPT") && !prompts[0].contains("SECOND_PROMPT"));
    assert!(prompts[1].contains("SECOND_PROMPT") && !prompts[1].contains("THIRD_PROMPT"));
    assert!(prompts[2].contains("THIRD_PROMPT"));
    assert!(core.state.store.lock().thread(&t_stop)?.stopped_by_user);

    // Now that budget has headroom, the persistent tick is eligible again!
    let woke_after = core
        .state
        .store
        .lock()
        .wake_requests_due("2030-01-01T00:00:00Z")?;
    assert!(woke_after.iter().any(|(t, _)| t.id == t_tick));

    core.state.agent.shutdown();
    Ok(())
}

/// Invariant 3 + Risk 2 guards: Needs-you card and parked state survive daemon
/// restart (including a parked thread with a concurrent non-blocking question
/// AND a `peer_only` thread via `release_peer_only`).
#[tokio::test]
async fn notice_parked_question_and_peer_only_survive_daemon_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, calls) =
        sse_model(|idx, _| sse_text_reply(&idx.to_string(), "Post-restart", 40, 10))?;
    let core1 = core_with_model(root.path(), &model.url)?;
    let (warp_id, q_thread, peer_thread) = {
        let mut store = core1.state.store.lock();
        let q_thread = make_thread_in_dir(&mut store, "QuestionParked", root.path())?;
        let peer_thread = make_thread_in_dir(&mut store, "PeerOnlyParked", root.path())?;
        let warp = store.create_warp("RestartWarp")?;
        store.assign_warp(&q_thread, Some(&warp.id))?;
        store.assign_warp(&peer_thread, Some(&warp.id))?;
        store.set_warp_budget_in(&warp.id, 100, false)?;
        store.add_warp_budget_usage(&q_thread, 100)?;
        crate::warp_budgets::sync_active_count(&core1, &store);

        // Record a non-blocking pending question on q_thread while it is parked mid-turn.
        store.ask_question(
            &q_thread,
            json!({
                "questions": [{
                    "question": "Pick a color?",
                    "options": ["Red", "Blue"],
                    "context": "Checking non-blocking question survival"
                }]
            }),
        )?;
        // Park q_thread via normal Send.
        (warp.id, q_thread, peer_thread)
    };

    dispatch(
        &core1,
        Actor::User,
        Action::Send {
            id: q_thread.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Keep working alongside question".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;

    // Start a peer_only turn on peer_thread so it also parks in Status::Waiting.
    {
        let mut store = core1.state.store.lock();
        let mut pt = store.thread(&peer_thread)?;
        pt.peer_only = true;
        store.save_thread(&pt)?;
        store.post_peer(&peer_thread, "sender", None, PeerKind::Message, "Peer wake")?;
    }
    core1.state.agent.wake_peer(&core1, &peer_thread)?;

    until(
        "both q_thread and peer_thread park while staying Status::Running",
        || {
            let store = core1.state.store.lock();
            Ok(store.thread(&q_thread)?.status == Status::Running
                && store.thread(&peer_thread)?.status == Status::Running
                && core1.state.agent.is_budget_parked(&q_thread)
                && core1.state.agent.is_budget_parked(&peer_thread))
        },
    )
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Simulate daemon restart while budget is STILL spent!
    let core2 = reopen_with(core1, || core_with_model(root.path(), &model.url)).await?;
    // Both threads must have been marked Disconnected (NOT settled Idle despite q_thread's question!).
    {
        let store = core2.state.store.lock();
        assert_eq!(store.thread(&q_thread)?.status, Status::Disconnected);
        assert_eq!(store.thread(&peer_thread)?.status, Status::Disconnected);
    }
    crate::warp_budgets::reconcile_startup(&core2)?;
    crate::sleep::resume_interrupted(&core2)?;

    // Notice must be re-emitted on startup, and BOTH threads re-park cleanly on the wait gate!
    assert!(
        core2
            .state
            .notices
            .lock()
            .iter()
            .any(|n| n.edit_warp.as_deref() == Some(warp_id.as_str()))
    );
    until("both threads re-park cleanly after restart", || {
        let store = core2.state.store.lock();
        Ok(store.thread(&q_thread)?.status == Status::Running
            && store.thread(&peer_thread)?.status == Status::Running
            && core2.state.agent.is_budget_parked(&q_thread)
            && core2.state.agent.is_budget_parked(&peer_thread))
    })
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Raising budget after restart finishes BOTH threads cleanly!
    dispatch(
        &core2,
        Actor::User,
        Action::UpdateWarp {
            warp: warp_id.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 1_000,
                reset_used: false,
            }),
        },
    )
    .await?;
    until(
        "both threads finish after budget raised post-restart",
        || {
            let store = core2.state.store.lock();
            Ok(calls.load(Ordering::SeqCst) >= 2
                && store.thread(&q_thread)?.status == Status::Idle
                && store.thread(&peer_thread)?.status == Status::Idle)
        },
    )
    .await?;

    core2.state.agent.shutdown();
    Ok(())
}

/// Invariant 4: No remote-host spawn escape, no agent dissolve/move-out/cross-warp
/// escape, no RemoteControl budget mutation, and no cross-host warp additions in 1a.
#[tokio::test]
async fn agent_cannot_escape_budgeted_warp_or_spawn_remotely() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let wire = RecordingWire::new();
    core.state.peers.register(Arc::new(Peer::new(
        "remote-host".into(),
        "Remote Box".into(),
        wire.clone(),
    )))?;

    let (warp_id, other_warp_id, agent_id, remote_thread_id) = {
        let mut store = core.state.store.lock();
        let agent_id = create(&mut store, "Delegate Agent")?;
        let mut a = store.thread(&agent_id)?;
        a.delegate = true;
        store.save_thread(&a)?;
        let warp = store.create_warp("Capped")?;
        let other = store.create_warp("Uncapped")?;
        store.assign_warp(&agent_id, Some(&warp.id))?;
        store.set_warp_budget_in(&warp.id, 10_000, false)?;
        crate::warp_budgets::sync_active_count(&core, &store);

        let remote_id = create(&mut store, "Remote Thread")?;
        let mut rt = store.thread(&remote_id)?;
        rt.host = "remote-host".into();
        store.save_thread(&rt)?;
        (warp.id, other.id, agent_id, remote_id)
    };

    // Remote-host spawn from budgeted warp -> refused BEFORE foreign_target forwards!
    let err = crate::warps::execute(
        &core,
        &agent_id,
        json!({"op": "spawn", "title": "Escapee", "prompt": "hi", "host": "remote-host"}),
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("token budget"), "{err:#}");
    assert!(
        wire.0.lock().is_empty(),
        "must refuse before forwarding RPC"
    );

    // Local cross-warp spawn, Dissolve, Assign, Act move_thread -> all refused!
    for input in [
        json!({"op": "spawn", "title": "Other", "prompt": "hi", "warp": other_warp_id, "relationship": "top_level"}),
        json!({"op": "spawn", "title": "New", "prompt": "hi", "new_warp": "Escape", "relationship": "top_level"}),
        json!({"op": "dissolve", "warp": warp_id}),
        json!({"op": "assign", "warp": null}),
        json!({"op": "act", "thread": agent_id, "action": {"action": "move_thread", "position": 0, "warp": null}}),
    ] {
        assert!(
            crate::warps::execute(&core, &agent_id, input)
                .await
                .is_err()
        );
    }

    // Actor::RemoteControl cannot mutate budget, but can rename the warp.
    assert!(
        dispatch(
            &core,
            Actor::RemoteControl,
            Action::UpdateWarp {
                warp: warp_id.clone(),
                name: None,
                color: None,
                standing_orders: None,
                budget: Some(WarpBudgetPatch::Clear),
            },
        )
        .await
        .is_err()
    );
    dispatch(
        &core,
        Actor::RemoteControl,
        Action::UpdateWarp {
            warp: warp_id.clone(),
            name: Some("Capped Renamed".into()),
            color: None,
            standing_orders: None,
            budget: None,
        },
    )
    .await?;

    // Cross-host additions (fork_to_host, AssignWarp) and remote-host budget creation refused in 1a.
    assert!(
        crate::handoff::fork_to_host(&core, &agent_id, None, "remote-host")
            .await
            .is_err()
    );
    assert!(
        dispatch(
            &core,
            Actor::User,
            Action::AssignWarp {
                id: remote_thread_id.clone(),
                warp: Some(warp_id.clone()),
            },
        )
        .await
        .is_err()
    );
    {
        let store = core.state.store.lock();
        let mut rt = store.thread(&remote_thread_id)?;
        rt.warp = Some(other_warp_id.clone());
        store.save_thread(&rt)?;
    }
    let multi_err = dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: other_warp_id.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 1_000,
                reset_used: false,
            }),
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{multi_err:#}").contains("linked to other computers"),
        "{multi_err:#}"
    );

    core.state.agent.shutdown();
    Ok(())
}

/// Invariant 5: Concurrent steps + context-limit retry compaction park cleanly
/// (zero Status::Failed / zero error items), late completions don't churn notices,
/// and `.background()` calls fail fast without parking.
#[tokio::test]
async fn concurrent_steps_compaction_background_and_late_completions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let spend_hook: Arc<Mutex<Option<(Core, String)>>> = Arc::new(Mutex::new(None));
    let hook = spend_hook.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let server = ModelServer::start("ctx-limit-wait", move |mut stream| {
        let calls = counted.clone();
        let hook = hook.clone();
        async move {
            let _ = read_full_http(&mut stream).await;
            let idx = calls.fetch_add(1, Ordering::SeqCst);
            if idx == 0
                && let Some((core, tid)) = hook.lock().clone()
            {
                crate::warp_budgets::record_model_usage(
                    &core,
                    &tid,
                    &Usage {
                        input_tokens: 100,
                        output_tokens: 0,
                        total_tokens: 100,
                        ..Usage::default()
                    },
                );
            }
            let (status, ct, body) = if idx == 0 {
                (
                    "400 Bad Request",
                    "application/json",
                    json!({"error": {"code": "context_length_exceeded", "message": "context_length_exceeded"}}).to_string(),
                )
            } else {
                (
                    "200 OK",
                    "text/event-stream",
                    sse_text_reply(&idx.to_string(), "Summary or answer", 20, 10),
                )
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    })?;
    let core = core_with_model(root.path(), &server.url)?;
    let (t_compact, t_sibling, warp_id) = {
        let mut store = core.state.store.lock();
        let t_compact = make_thread_in_dir(&mut store, "Compactor", root.path())?;
        let mut tc = store.thread(&t_compact)?;
        // Window 120k -> proactive trigger ~80k, target ~48k; seeding ~40k tokens + system
        // stays below proactive trigger so call 0 hits the server and retry compaction runs Summary::Model.
        tc.window = 120_000;
        store.save_thread(&tc)?;
        for i in 0..10 {
            store.event(&json!({
                "kind": "modelItem", "threadId": t_compact,
                "item": {"type": "message", "id": format!("u{i}"), "role": "user", "content": [{"type": "input_text", "text": "x".repeat(8000)}]}
            }))?;
            store.event(&json!({
                "kind": "modelItem", "threadId": t_compact,
                "item": {"type": "message", "id": format!("a{i}"), "role": "assistant", "content": [{"type": "output_text", "text": "y".repeat(8000)}]}
            }))?;
        }
        let t_sibling = make_thread_in_dir(&mut store, "Sibling", root.path())?;
        let warp = store.create_warp("CompactWarp")?;
        store.assign_warp(&t_compact, Some(&warp.id))?;
        store.assign_warp(&t_sibling, Some(&warp.id))?;
        store.set_warp_budget_in(&warp.id, 100, false)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        (t_compact, t_sibling, warp.id)
    };
    *spend_hook.lock() = Some((core.clone(), t_compact.clone()));

    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: t_compact.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Trigger retry compaction".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;

    until(
        "t_compact parks during context-limit retry compaction",
        || {
            let store = core.state.store.lock();
            Ok(store.thread(&t_compact)?.status == Status::Running
                && core.state.agent.is_budget_parked(&t_compact))
        },
    )
    .await?;

    // Send to sibling while spent -> also parks cleanly in Status::Waiting!
    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: t_sibling.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Sibling work".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;
    until("t_sibling also parks", || {
        Ok(core.state.agent.is_budget_parked(&t_sibling))
    })
    .await?;

    // Exactly 1 Needs-you card; dismissing it + recording late in-flight usage does NOT re-pop it!
    let count_cards = || {
        core.state
            .notices
            .lock()
            .iter()
            .filter(|n| n.edit_warp.as_deref() == Some(warp_id.as_str()))
            .count()
    };
    assert_eq!(count_cards(), 1);
    let card_id = core.state.notices.lock()[0].id.clone();
    crate::errors::dismiss(&core, &card_id)?;
    crate::warp_budgets::record_model_usage(
        &core,
        &t_sibling,
        &Usage {
            input_tokens: 40,
            output_tokens: 10,
            total_tokens: 50,
            ..Usage::default()
        },
    );
    assert_eq!(
        core.state
            .store
            .lock()
            .warp_budget(&warp_id)?
            .unwrap()
            .used_tokens,
        150
    );
    assert_eq!(count_cards(), 0);

    // Background RoutedClient fails fast without parking or changing idle thread status.
    let idle_t = make_thread_in_dir(&mut core.state.store.lock(), "IdleBg", root.path())?;
    core.state
        .store
        .lock()
        .assign_warp(&idle_t, Some(&warp_id))?;
    let bg = crate::providers::RoutedClient::new(core.clone())
        .with_thread(idle_t.clone())
        .background();
    let (sink, _rx) = tokio::sync::mpsc::channel(4);
    assert!(
        bg.stream(
            &Request {
                model: "test/model".into(),
                instructions: String::new(),
                input: Vec::new(),
                tools: Vec::new(),
                effort: None,
                thread: None,
                tools_read_only: false,
                force_tools_none: false,
                web_search: None,
            },
            sink,
        )
        .await
        .is_err()
    );
    assert!(!core.state.agent.is_budget_parked(&idle_t));
    assert_eq!(
        core.state.store.lock().thread(&idle_t)?.status,
        Status::Idle
    );

    // Raise budget -> both t_compact (finishing compaction + retry) and t_sibling complete with 0 errors!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: warp_id.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 5_000,
                reset_used: false,
            }),
        },
    )
    .await?;
    until("both t_compact and t_sibling finish cleanly", || {
        let store = core.state.store.lock();
        Ok(store.thread(&t_compact)?.status == Status::Idle
            && store.thread(&t_sibling)?.status == Status::Idle)
    })
    .await?;
    for tid in [&t_compact, &t_sibling] {
        let errs: Vec<String> = core
            .state
            .store
            .lock()
            .conn
            .prepare("SELECT json_extract(body,'$.text') FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='error'")?
            .query_map([tid], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(errs.is_empty(), "unexpected errors on {tid}: {errs:?}");
    }

    core.state.agent.shutdown();
    Ok(())
}

/// Invariant 6: Consistent numeric bounds across validation and SQL clamp,
/// no overflow on huge deltas, no `PRAGMA user_version` bump, and zero writes
/// for unbudgeted warps.
#[tokio::test]
async fn budget_bounds_sql_clamp_and_rollback_safety() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let tid = create(&mut core.state.store.lock(), "Bounds")?;

    for bad in [0, MAX_WARP_BUDGET_TOKENS + 1] {
        assert!(
            dispatch(
                &core,
                Actor::User,
                Action::CreateWarp {
                    name: format!("Bad{bad}"),
                    color: None,
                    threads: vec![tid.clone()],
                    budget_limit: Some(bad),
                },
            )
            .await
            .is_err()
        );
    }

    let warp_id = dispatch(
        &core,
        Actor::User,
        Action::CreateWarp {
            name: "MaxWarp".into(),
            color: None,
            threads: vec![tid.clone()],
            budget_limit: Some(MIN_WARP_BUDGET_TOKENS),
        },
    )
    .await?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: warp_id.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: MAX_WARP_BUDGET_TOKENS,
                reset_used: false,
            }),
        },
    )
    .await?;

    let user_version: i64 =
        core.state
            .store
            .lock()
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(user_version, 2);

    for _ in 0..3 {
        let (b, _) = core
            .state
            .store
            .lock()
            .add_warp_budget_usage(&tid, u64::MAX)?
            .expect("budget row exists");
        assert_eq!(b.used_tokens, MAX_WARP_BUDGET_TOKENS);
        assert!(b.is_spent());
    }

    assert_eq!(
        counted_tokens(&Usage {
            input_tokens: 900,
            cached_input_tokens: 800,
            output_tokens: 100,
            total_tokens: 1_000,
            ..Usage::default()
        }),
        1_000
    );
    assert_eq!(
        counted_tokens(&Usage {
            total_tokens: 42,
            ..Usage::default()
        }),
        42
    );
    assert_eq!(format_tokens(5_000_000), "5.00M");
    assert_eq!(format_tokens(12_400_000), "12.4M");
    assert_eq!(format_tokens(250_000), "250k");

    let free_t = create(&mut core.state.store.lock(), "Free")?;
    assert!(
        core.state
            .store
            .lock()
            .add_warp_budget_usage(&free_t, 500)?
            .is_none()
    );

    let snapshot: Vec<WarpBudget> = core.state.store.lock().warp_budgets()?;
    assert_eq!(snapshot.len(), 1);
    let val = serde_json::to_value(&snapshot[0])?;
    assert_eq!(val["warpId"], warp_id);
    assert_eq!(val["limitTokens"], MAX_WARP_BUDGET_TOKENS);

    core.state.agent.shutdown();
    Ok(())
}

/// End-to-end: `Stop` + immediate `Send` while parked, and `Steer` while parked,
/// keep stored status `Status::Running` while parked and release cleanly on raise.
#[tokio::test]
async fn stop_immediate_send_and_preempt_steer_while_parked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, calls) = sse_model(|idx, _| sse_text_reply(&idx.to_string(), "Done", 20, 10))?;
    let core = core_with_model(root.path(), &model.url)?;
    let (t_stop_send, t_steer, warp_id) = {
        let mut store = core.state.store.lock();
        let t_stop_send = make_thread_in_dir(&mut store, "StopSend", root.path())?;
        let t_steer = make_thread_in_dir(&mut store, "PreemptSteer", root.path())?;
        let warp = store.create_warp("TokenWarp")?;
        for id in [&t_stop_send, &t_steer] {
            store.assign_warp(id, Some(&warp.id))?;
        }
        store.set_warp_budget_in(&warp.id, 100, false)?;
        store.add_warp_budget_usage(&t_stop_send, 100)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        (t_stop_send, t_steer, warp.id)
    };

    // End-to-end: Stop, then immediate Send, while parked.
    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: t_stop_send.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "First parked".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;
    until("t_stop_send parks while staying Status::Running", || {
        Ok(core.state.agent.is_budget_parked(&t_stop_send)
            && core.state.store.lock().thread(&t_stop_send)?.status == Status::Running)
    })
    .await?;
    dispatch(
        &core,
        Actor::User,
        Action::Stop {
            id: t_stop_send.clone(),
        },
    )
    .await?;
    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: t_stop_send.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Immediate second send".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;
    until("t_stop_send re-parks cleanly in Status::Running", || {
        Ok(core.state.agent.is_budget_parked(&t_stop_send)
            && core.state.store.lock().thread(&t_stop_send)?.status == Status::Running)
    })
    .await?;

    // End-to-end: Preempting steer while parked.
    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: t_steer.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Initial parked prompt".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;
    until("t_steer parks", || {
        Ok(core.state.agent.is_budget_parked(&t_steer)
            && core.state.store.lock().thread(&t_steer)?.status == Status::Running)
    })
    .await?;
    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: t_steer.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Steer while parked".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Steer,
            page: None,
        },
    )
    .await?;
    until("t_steer remains cleanly parked in Status::Running", || {
        Ok(core.state.agent.is_budget_parked(&t_steer)
            && core.state.store.lock().thread(&t_steer)?.status == Status::Running)
    })
    .await?;

    // Raising the budget releases both cleanly to Idle.
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: warp_id.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 5_000,
                reset_used: false,
            }),
        },
    )
    .await?;
    until("both threads release and finish", || {
        let store = core.state.store.lock();
        Ok(calls.load(Ordering::SeqCst) >= 2
            && store.thread(&t_stop_send)?.status == Status::Idle
            && store.thread(&t_steer)?.status == Status::Idle
            && !core.state.agent.is_budget_parked(&t_stop_send)
            && !core.state.agent.is_budget_parked(&t_steer))
    })
    .await?;

    core.state.agent.shutdown();
    Ok(())
}

/// Review Item 3 & 6: Moving a parked thread from spent W1 -> spent W2 re-subscribes
/// to W2 (clearing W2 releases it); `Action::CreateWarp` wakes prior warps; and a
/// refused `Action::DeleteWarp` on a pinned thread preserves the warp's budget.
#[tokio::test]
async fn spent_to_spent_move_create_warp_wake_and_refused_delete_preserve_budget() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, calls) = sse_model(|idx, _| sse_text_reply(&idx.to_string(), "Released", 20, 10))?;
    let core = core_with_model(root.path(), &model.url)?;
    let (t_w1_w2, t_create, t_pinned, w2, w_pin) = {
        let mut store = core.state.store.lock();
        let t_w1_w2 = make_thread_in_dir(&mut store, "W1ToW2", root.path())?;
        let t_create = make_thread_in_dir(&mut store, "CreateOut", root.path())?;
        let t_pinned = make_thread_in_dir(&mut store, "PinnedChief", root.path())?;

        let w1 = store.create_warp("Spent1")?;
        let w2 = store.create_warp("Spent2")?;
        let w_pin = store.create_warp("PinnedWarp")?;
        store.assign_warp(&t_w1_w2, Some(&w1.id))?;
        store.assign_warp(&t_create, Some(&w1.id))?;
        store.assign_warp(&t_pinned, Some(&w_pin.id))?;
        store.set_delegate(&t_pinned, true)?;
        for (wid, tid) in [
            (&w1.id, &t_w1_w2),
            (&w2.id, &t_w1_w2),
            (&w_pin.id, &t_pinned),
        ] {
            store.set_warp_budget_in(wid, 100, false)?;
            if wid == &w2.id {
                store.conn.execute(
                    "UPDATE warp_budgets SET used_tokens=100, spent_at='2027-01-01T00:00:00Z' WHERE warp_id=?1",
                    [wid],
                )?;
            } else {
                store.add_warp_budget_usage(tid, 100)?;
            }
        }
        crate::warp_budgets::sync_active_count(&core, &store);
        (t_w1_w2, t_create, t_pinned, w2.id, w_pin.id)
    };

    for tid in [&t_w1_w2, &t_create] {
        dispatch(
            &core,
            Actor::User,
            Action::Send {
                id: tid.clone(),
                request: Some(Uuid::new_v4().to_string()),
                prompt: "Park on w1".into(),
                skills: Vec::new(),
                attachments: Vec::new(),
                delivery: crate::queue::Delivery::Now,
                page: None,
            },
        )
        .await?;
    }
    until("both park on w1", || {
        Ok(core.state.agent.is_budget_parked(&t_w1_w2)
            && core.state.agent.is_budget_parked(&t_create))
    })
    .await?;

    // 1. Move t_w1_w2 from spent w1 -> spent w2, then clear w2 -> must release!
    dispatch(
        &core,
        Actor::User,
        Action::AssignWarp {
            id: t_w1_w2.clone(),
            warp: Some(w2.clone()),
        },
    )
    .await?;
    // Give the woken task a tick to re-subscribe to w2 before clearing w2.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(core.state.agent.is_budget_parked(&t_w1_w2));
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: w2.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Clear),
        },
    )
    .await?;
    until("t_w1_w2 releases when w2 is cleared", || {
        Ok(core.state.store.lock().thread(&t_w1_w2)?.status == Status::Idle)
    })
    .await?;

    // 2. Action::CreateWarp moving parked t_create out of spent w1 -> wakes w1 and releases t_create!
    dispatch(
        &core,
        Actor::User,
        Action::CreateWarp {
            name: "FreshUnbudgeted".into(),
            color: None,
            threads: vec![t_create.clone()],
            budget_limit: None,
        },
    )
    .await?;
    until(
        "t_create releases after CreateWarp pulls it out of w1",
        || Ok(core.state.store.lock().thread(&t_create)?.status == Status::Idle),
    )
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // 3. Refused Action::DeleteWarp on pinned Chief of Staff preserves warp AND its budget!
    assert!(
        dispatch(
            &core,
            Actor::User,
            Action::DeleteWarp {
                warp: w_pin.clone(),
            },
        )
        .await
        .is_err()
    );
    assert_eq!(
        core.state.store.lock().thread(&t_pinned)?.warp.as_deref(),
        Some(w_pin.as_str())
    );
    assert!(core.state.store.lock().warp(&w_pin).is_ok());
    assert!(core.state.store.lock().warp_budget(&w_pin)?.is_some());

    // 4. Atomic UpdateWarp: invalid budget + rename rolls back BOTH!
    assert!(
        dispatch(
            &core,
            Actor::User,
            Action::UpdateWarp {
                warp: w_pin.clone(),
                name: Some("ShouldNotRename".into()),
                color: None,
                standing_orders: None,
                budget: Some(WarpBudgetPatch::Set {
                    limit_tokens: 0,
                    reset_used: false,
                }),
            },
        )
        .await
        .is_err()
    );
    assert_eq!(core.state.store.lock().warp(&w_pin)?.name, "PinnedWarp");
    assert_eq!(
        core.state
            .store
            .lock()
            .warp_budget(&w_pin)?
            .unwrap()
            .limit_tokens,
        100
    );

    core.state.agent.shutdown();
    Ok(())
}

/// Review Item 5: Routed session `AssignWarp`/`MoveThread` (by ID or name) and
/// `WarpOp::Assign` refuse cross-host joins before forwarding to peers, and
/// `Request::Snapshot` hides `warpBudgets` from `Actor::Peer`.
#[tokio::test]
async fn routed_session_assign_and_peer_snapshots_respect_local_budgets() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let wire = RecordingWire::new();
    core.state.peers.register(Arc::new(Peer::new(
        "remote-host".into(),
        "Remote Box".into(),
        wire.clone(),
    )))?;

    let (warp_id, local_agent, remote_tid) = {
        let mut store = core.state.store.lock();
        let local_agent = create(&mut store, "LocalAgent")?;
        let warp = store.create_warp("LocalBudgeted")?;
        store.assign_warp(&local_agent, Some(&warp.id))?;
        store.set_warp_budget_in(&warp.id, 5_000, false)?;
        crate::warp_budgets::sync_active_count(&core, &store);

        let remote_tid = create(&mut store, "RemotePeerThread")?;
        let mut rt = store.thread(&remote_tid)?;
        rt.host = "remote-host".into();
        store.save_thread(&rt)?;
        store
            .replicas
            .lock()
            .insert(remote_tid.clone(), "remote-host".into());
        (warp.id, local_agent, remote_tid)
    };

    // 1. Routed Request::Act(AssignWarp) for peer-owned thread targeting locally budgeted warp -> refused, 0 peer RPCs!
    assert!(
        crate::session::handle(
            &core,
            Actor::User,
            SessionRequest::Act {
                action: Action::AssignWarp {
                    id: remote_tid.clone(),
                    warp: Some(warp_id.clone()),
                },
            },
        )
        .await
        .is_err()
    );
    // 2. Action::MoveThread by warp NAME targeting locally budgeted warp -> refused, 0 peer RPCs!
    assert!(
        dispatch(
            &core,
            Actor::User,
            Action::MoveThread {
                id: remote_tid.clone(),
                position: 0,
                warp: Some("LocalBudgeted".into()),
                raise_only: false,
            },
        )
        .await
        .is_err()
    );
    // 3. WarpOp::Assign moving peer-owned thread into locally budgeted warp -> refused, 0 peer RPCs!
    assert!(
        crate::warps::execute(
            &core,
            &local_agent,
            json!({"op": "assign", "thread": remote_tid, "warp": "LocalBudgeted"}),
        )
        .await
        .is_err()
    );
    assert!(
        wire.0.lock().is_empty(),
        "no RPC should be forwarded to remote-host when joining a locally budgeted warp"
    );

    // 4. Snapshot exposes warpBudgets to Actor::User, NEVER to Actor::Peer!
    let user_snap = crate::session::handle(&core, Actor::User, SessionRequest::Snapshot).await?;
    assert_eq!(user_snap["warpBudgets"].as_array().map(Vec::len), Some(1));
    let peer_snap = crate::session::handle(
        &core,
        Actor::Peer("remote-host".into()),
        SessionRequest::Snapshot,
    )
    .await?;
    assert!(
        peer_snap.get("warpBudgets").is_none(),
        "peers must never receive local warpBudgets in snapshots"
    );

    core.state.agent.shutdown();
    Ok(())
}

/// Best-effort `keep_awake` exclusion: a budget-parked thread stays `Status::Running`
/// yet does not hold `keep_awake` once it has no running local tools, while another
/// unparked running thread or a running local tool still keeps the machine awake.
#[tokio::test]
async fn keep_awake_excludes_budget_parked_threads_without_running_tools() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (t_parked, t_active) = {
        let mut store = core.state.store.lock();
        let t_parked = create(&mut store, "ParkedOnly")?;
        let t_active = create(&mut store, "ActiveOther")?;
        store.event(&json!({
            "kind": "status", "threadId": t_parked, "status": "running", "turn": true
        }))?;
        (t_parked, t_active)
    };

    // Unparked running thread keeps machine awake.
    assert!(
        core.state
            .reader
            .lock()
            .any_agent_working_excluding(&core.state.agent.budget_parked_threads())?
    );

    // Parking t_parked excludes it from keep_awake while Status remains Running.
    core.state.agent.enter_budget_park(&t_parked);
    assert_eq!(
        core.state.store.lock().thread(&t_parked)?.status,
        Status::Running
    );
    assert!(
        !core
            .state
            .reader
            .lock()
            .any_agent_working_excluding(&core.state.agent.budget_parked_threads())?
    );

    // Another running thread (not parked) keeps machine awake.
    core.state.store.lock().event(&json!({
        "kind": "status", "threadId": t_active, "status": "running", "turn": true
    }))?;
    assert!(
        core.state
            .reader
            .lock()
            .any_agent_working_excluding(&core.state.agent.budget_parked_threads())?
    );

    // Refcounted overlap: a second enter + first leave keeps t_parked excluded until final leave.
    core.state.agent.enter_budget_park(&t_parked);
    core.state.agent.leave_budget_park(&t_parked);
    assert!(core.state.agent.is_budget_parked(&t_parked));
    core.state.agent.leave_budget_park(&t_parked);
    assert!(!core.state.agent.is_budget_parked(&t_parked));

    core.state.agent.shutdown();
    Ok(())
}

/// Round 2 Items 3 & 4:
/// - `sync_budget_notice` always reflects current SQLite state (delayed show after Clear
///   does not recreate a card; delayed withdraw after re-exhaustion does not erase the card).
/// - A rolled-back Clear inside `store.atomically` keeps `active_warp_budgets > 0` intact.
#[tokio::test]
async fn sync_budget_notice_and_rolled_back_clear_preserve_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (tid, wid) = {
        let mut store = core.state.store.lock();
        let tid = create(&mut store, "NoticeTx")?;
        let warp = store.create_warp("NoticeWarp")?;
        store.assign_warp(&tid, Some(&warp.id))?;
        store.set_warp_budget_in(&warp.id, 100, false)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        (tid, warp.id)
    };

    // 1. Rolled-back Clear inside store.atomically must NOT disable active_warp_budgets!
    let rb: Result<()> = core
        .state
        .store
        .lock()
        .atomically("simulated_failed_clear", |st| {
            let _ = crate::warp_budgets::apply_patch_in(st, &wid, WarpBudgetPatch::Clear, true)?;
            anyhow::bail!("simulated commit failure")
        });
    assert!(rb.is_err());
    assert!(
        crate::warp_budgets::has_active_budgets(&core),
        "rolled-back clear must leave active_warp_budgets enabled"
    );
    assert!(core.state.store.lock().warp_budget(&wid)?.is_some());

    // 2. Exhaust budget -> sync_budget_notice shows the card.
    core.state.store.lock().add_warp_budget_usage(&tid, 100)?;
    crate::warp_budgets::sync_budget_notice(&core, &wid);
    let count_cards = || {
        core.state
            .notices
            .lock()
            .iter()
            .filter(|n| n.edit_warp.as_deref() == Some(wid.as_str()))
            .count()
    };
    assert_eq!(count_cards(), 1);

    // Clear budget -> card withdrawn; a delayed sync_budget_notice call does NOT recreate it!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: wid.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Clear),
        },
    )
    .await?;
    assert_eq!(count_cards(), 0);
    crate::warp_budgets::sync_budget_notice(&core, &wid);
    assert_eq!(
        count_cards(),
        0,
        "delayed notice sync after Clear must not recreate card"
    );

    // Re-create & exhaust budget -> a delayed sync_budget_notice from an earlier non-spent
    // state still reads current SQLite state and keeps the exhaustion card present!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: wid.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 100,
                reset_used: false,
            }),
        },
    )
    .await?;
    core.state.store.lock().add_warp_budget_usage(&tid, 100)?;
    crate::warp_budgets::sync_budget_notice(&core, &wid);
    assert_eq!(count_cards(), 1);
    crate::warp_budgets::sync_budget_notice(&core, &wid);
    assert_eq!(
        count_cards(),
        1,
        "delayed notice sync after re-exhaustion must keep card"
    );

    core.state.agent.shutdown();
    Ok(())
}

/// Round 2 Item 5: When this computer has any linked peer, setting or raising/resetting
/// a token budget is refused with plain wording, while reducing or clearing is allowed.
#[tokio::test]
async fn linked_host_refuses_set_or_raise_budget_but_allows_reduce_and_clear() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    // Link a peer first (simulating a pre-existing linked host).
    let wire = RecordingWire::new();
    core.state.peers.register(Arc::new(Peer::new(
        "linked-box".into(),
        "Linked Box".into(),
        wire,
    )))?;
    let (existing_wid, fresh_wid) = {
        let mut store = core.state.store.lock();
        let tid = create(&mut store, "LocalOnly")?;
        let existing = store.create_warp("PreLinkedBudget")?;
        let fresh = store.create_warp("FreshNoBudget")?;
        store.assign_warp(&tid, Some(&existing.id))?;
        store.set_warp_budget_in(&existing.id, 10_000, false)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        (existing.id, fresh.id)
    };

    // 1. CreateWarp with a budget is refused.
    let err = dispatch(
        &core,
        Actor::User,
        Action::CreateWarp {
            name: "Blocked".into(),
            color: None,
            threads: Vec::new(),
            budget_limit: Some(5_000),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        format!("{err:#}"),
        "Token budgets aren't available yet on computers linked to other computers."
    );

    // 2. Setting a new budget on an unbudgeted warp is refused.
    assert!(
        dispatch(
            &core,
            Actor::User,
            Action::UpdateWarp {
                warp: fresh_wid.clone(),
                name: None,
                color: None,
                standing_orders: None,
                budget: Some(WarpBudgetPatch::Set {
                    limit_tokens: 5_000,
                    reset_used: false,
                }),
            },
        )
        .await
        .is_err()
    );

    // 3. Raising or resetting an existing budget is refused.
    for patch in [
        WarpBudgetPatch::Set {
            limit_tokens: 20_000,
            reset_used: false,
        },
        WarpBudgetPatch::Set {
            limit_tokens: 10_000,
            reset_used: true,
        },
    ] {
        assert!(
            dispatch(
                &core,
                Actor::User,
                Action::UpdateWarp {
                    warp: existing_wid.clone(),
                    name: None,
                    color: None,
                    standing_orders: None,
                    budget: Some(patch),
                },
            )
            .await
            .is_err()
        );
    }

    // 4. Reducing an existing budget succeeds!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: existing_wid.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 4_000,
                reset_used: false,
            }),
        },
    )
    .await?;
    assert_eq!(
        core.state
            .store
            .lock()
            .warp_budget(&existing_wid)?
            .unwrap()
            .limit_tokens,
        4_000
    );

    // 5. Clearing an existing budget succeeds!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: existing_wid.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Clear),
        },
    )
    .await?;
    assert!(
        core.state
            .store
            .lock()
            .warp_budget(&existing_wid)?
            .is_none()
    );

    core.state.agent.shutdown();
    Ok(())
}

/// Round 3 Item 1: `warp_token_budgets` capability is advertised in `DIAL_CAPABILITIES`
/// and `pong`, and required only by budget-carrying `CreateWarp`/`UpdateWarp` actions.
#[tokio::test]
async fn warp_token_budgets_capability_gates_budget_mutations() -> Result<()> {
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::WARP_TOKEN_BUDGETS));
    let pong = crate::session::pong("h", "0.1.0", "now".into());
    assert!(
        pong["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == crate::link::WARP_TOKEN_BUDGETS)
    );

    let plain_create = SessionRequest::Act {
        action: Action::CreateWarp {
            name: "Plain".into(),
            color: None,
            threads: Vec::new(),
            budget_limit: None,
        },
    };
    let budgeted_create = SessionRequest::Act {
        action: Action::CreateWarp {
            name: "Capped".into(),
            color: None,
            threads: Vec::new(),
            budget_limit: Some(5_000),
        },
    };
    let plain_update = SessionRequest::Act {
        action: Action::UpdateWarp {
            warp: "w1".into(),
            name: Some("Renamed".into()),
            color: None,
            standing_orders: None,
            budget: None,
        },
    };
    let budgeted_update = SessionRequest::Act {
        action: Action::UpdateWarp {
            warp: "w1".into(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 5_000,
                reset_used: false,
            }),
        },
    };
    assert_eq!(plain_create.requires(), None);
    assert_eq!(plain_update.requires(), None);
    assert_eq!(
        budgeted_create.requires(),
        Some(crate::link::WARP_TOKEN_BUDGETS)
    );
    assert_eq!(
        budgeted_update.requires(),
        Some(crate::link::WARP_TOKEN_BUDGETS)
    );
    Ok(())
}

/// Round 3 Item 2: While any local warp token budget exists, linking another computer
/// is refused in BOTH directions (`admit` inbound, `register` & `add_host` outbound)
/// with the plain refusal, and succeeds once the budget is cleared.
#[tokio::test]
async fn active_budget_refuses_linking_peers_both_directions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let wid = {
        let mut store = core.state.store.lock();
        let tid = create(&mut store, "BudgetOwner")?;
        let warp = store.create_warp("ActiveBudget")?;
        store.assign_warp(&tid, Some(&warp.id))?;
        warp.id
    };
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: wid.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 5_000,
                reset_used: false,
            }),
        },
    )
    .await?;

    let expected = crate::warp_budgets::ERR_REMOVE_BUDGETS_TO_LINK;
    let peer = || {
        Arc::new(Peer::new(
            "peer-1".into(),
            "Peer One".into(),
            RecordingWire::new(),
        ))
    };

    // 1. Outbound registration refused.
    assert_eq!(
        format!("{:#}", core.state.peers.register(peer()).unwrap_err()),
        expected
    );
    // 2. Inbound admission refused immediately (no stale wait).
    assert_eq!(
        format!("{:#}", core.state.peers.admit(peer()).await.unwrap_err()),
        expected
    );
    // 3. `add_host` backend RPC refused before touching hosts.toml.
    let add_err = crate::session::backend(
        &core,
        &Actor::User,
        "add_host",
        json!({"name": "peer-1", "command": []}),
    )
    .await
    .unwrap_err();
    assert_eq!(format!("{add_err:#}"), expected);

    // 4. Clearing the budget unblocks linking!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: wid.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Clear),
        },
    )
    .await?;
    core.state.peers.admit(peer()).await?;
    assert!(core.state.peers.has_linked_peer());

    core.state.agent.shutdown();
    Ok(())
}

/// Round 3 Item 3: Moving the last member out (via `AssignWarp` or `CreateWarp`) or
/// purging a vacated warp cleans up its orphaned budget row, active count, and notice.
#[tokio::test]
async fn moving_or_purging_last_member_reconciles_orphaned_budget() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (t1, w1, t2, w2, t3, w3) = {
        let mut store = core.state.store.lock();
        let t1 = create(&mut store, "Sole1")?;
        let t2 = create(&mut store, "Sole2")?;
        let t3 = create(&mut store, "Sole3")?;
        let w1 = store.create_warp("EmptyByAssign")?;
        let w2 = store.create_warp("EmptyByCreate")?;
        let w3 = store.create_warp("EmptyByPurge")?;
        store.assign_warp(&t1, Some(&w1.id))?;
        store.assign_warp(&t2, Some(&w2.id))?;
        store.assign_warp(&t3, Some(&w3.id))?;
        for (wid, tid) in [(&w1.id, &t1), (&w2.id, &t2), (&w3.id, &t3)] {
            store.set_warp_budget_in(wid, 100, false)?;
            store.add_warp_budget_usage(tid, 100)?;
        }
        crate::warp_budgets::sync_active_count(&core, &store);
        (t1, w1.id, t2, w2.id, t3, w3.id)
    };
    for wid in [&w1, &w2, &w3] {
        crate::warp_budgets::sync_budget_notice(&core, wid);
    }
    assert_eq!(core.state.notices.lock().len(), 3);

    // 1. Move sole member t1 out of w1 via AssignWarp(None) -> w1 deleted, budget & notice cleaned!
    dispatch(
        &core,
        Actor::User,
        Action::AssignWarp {
            id: t1.clone(),
            warp: None,
        },
    )
    .await?;
    assert!(core.state.store.lock().warp(&w1).is_err());
    assert!(core.state.store.lock().warp_budget(&w1)?.is_none());
    assert!(
        !core
            .state
            .notices
            .lock()
            .iter()
            .any(|n| n.edit_warp.as_deref() == Some(w1.as_str()))
    );

    // 2. Pull sole member t2 out of w2 via CreateWarp -> w2 deleted, budget & notice cleaned!
    dispatch(
        &core,
        Actor::User,
        Action::CreateWarp {
            name: "NewHome".into(),
            color: None,
            threads: vec![t2.clone()],
            budget_limit: None,
        },
    )
    .await?;
    assert!(core.state.store.lock().warp(&w2).is_err());
    assert!(core.state.store.lock().warp_budget(&w2)?.is_none());
    assert!(
        !core
            .state
            .notices
            .lock()
            .iter()
            .any(|n| n.edit_warp.as_deref() == Some(w2.as_str()))
    );

    // 3. Delete & purge sole member t3 of w3 -> w3 dropped by purge, budget & notice cleaned,
    //    and active_warp_budgets returns to 0!
    {
        let store = core.state.store.lock();
        let mut t = store.thread(&t3)?;
        t.placement = crate::model::Placement::Retired;
        t.deleted = true;
        t.warp = None;
        store.save_thread(&t)?;
        store.conn.execute(
            "INSERT INTO journal(thread_id, at, kind, text, data) VALUES(?1, '2027-01-01T00:00:00Z', 'warp', '', ?2)",
            rusqlite::params![&t3, json!({"warp": w3}).to_string()],
        )?;
    }
    crate::purge::purge(&core, &t3, 100)?;
    assert!(core.state.store.lock().warp(&w3).is_err());
    assert!(core.state.store.lock().warp_budget(&w3)?.is_none());
    assert!(!crate::warp_budgets::has_active_budgets(&core));
    assert!(!core.state.peers.has_budgets());
    assert!(core.state.notices.lock().is_empty());

    core.state.agent.shutdown();
    Ok(())
}

/// Final review fixes:
/// 1. `State::new` seeds `peers.has_budgets` immediately on restart (before `reconcile_startup`),
///    so inbound peer admissions are refused from the very first frame.
/// 2. `Peers::begin_budget_activation` blocks concurrent peer admission while a budget write
///    is in flight and releases cleanly on failed `CreateWarp`.
/// 3. Restarting after lifting a budget while a parked thread with an open non-blocking
///    `ask_question` is still in `Status::Waiting` recovers it as `Disconnected { resuming: true }`
///    instead of stranding it in `Status::Idle`.
#[tokio::test]
async fn startup_has_budgets_atomic_activation_and_post_lift_restart_recovery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, calls) =
        sse_model(|idx, _| sse_text_reply(&idx.to_string(), "Recovered after lift", 10, 5))?;
    let core1 = core_with_model(root.path(), &model.url)?;

    // 1. In-flight activation guard blocks concurrent peer admission and rolls back on drop.
    {
        let guard = core1.state.peers.begin_budget_activation()?;
        let peer = Arc::new(Peer::new(
            "racer".into(),
            "Racer".into(),
            RecordingWire::new(),
        ));
        assert!(core1.state.peers.register(peer.clone()).is_err());
        assert!(core1.state.peers.admit(peer).await.is_err());
        drop(guard);
        assert!(!core1.state.peers.has_budgets());
    }
    // Failed CreateWarp with budget_limit rolls back activation cleanly (leaving linking allowed).
    assert!(
        dispatch(
            &core1,
            Actor::User,
            Action::CreateWarp {
                name: "WillFail".into(),
                color: None,
                threads: vec!["nonexistent-thread-id".into()],
                budget_limit: Some(5_000),
            },
        )
        .await
        .is_err()
    );
    assert!(!core1.state.peers.has_budgets());

    // 2. Park a thread that ALSO has an open non-blocking `ask_question`, then simulate
    //    a crash in the window AFTER the budget was cleared in SQLite but BEFORE WaitGuard
    //    wrote Status::Running!
    let (tid, wid) = {
        let mut store = core1.state.store.lock();
        let tid = make_thread_in_dir(&mut store, "LiftCrashQ", root.path())?;
        let warp = store.create_warp("LiftCrashWarp")?;
        store.assign_warp(&tid, Some(&warp.id))?;
        store.set_warp_budget_in(&warp.id, 100, false)?;
        store.add_warp_budget_usage(&tid, 100)?;
        crate::warp_budgets::sync_active_count(&core1, &store);
        store.ask_question(
            &tid,
            json!({
                "questions": [{
                    "question": "Continue?",
                    "options": ["Yes"],
                    "context": "Checking post-lift restart recovery"
                }]
            }),
        )?;
        (tid, warp.id)
    };
    dispatch(
        &core1,
        Actor::User,
        Action::Send {
            id: tid.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Ask and continue".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;
    until(
        "thread parks with open question while staying Status::Running",
        || {
            let store = core1.state.store.lock();
            Ok(store.thread(&tid)?.status == Status::Running
                && store.pending_question(&tid)?.is_some()
                && core1.state.agent.is_budget_parked(&tid))
        },
    )
    .await?;

    // Persist a second budgeted warp so we also verify `State::new` seeds `peers.has_budgets`
    // immediately on restart before `reconcile_startup` runs!
    {
        let mut store = core1.state.store.lock();
        let keep = store.create_warp("PersistedBudget")?;
        store.set_warp_budget_in(&keep.id, 5_000, false)?;
    }

    // Simulate crash right after clearing `wid`'s budget in SQLite while `tid` is still Running.
    {
        let store = core1.state.store.lock();
        store
            .conn
            .execute("DELETE FROM warp_budgets WHERE warp_id=?1", [&wid])?;
        assert!(store.warp_budget(&wid)?.is_none());
        assert_eq!(store.thread(&tid)?.status, Status::Running);
    }

    // Reopen daemon:
    // (a) `State::new` immediately sets `peers.has_budgets == true` BEFORE `reconcile_startup`!
    // (b) Because parked turns stay `Status::Running`, `Store::open` converts `tid` to `Disconnected`
    //     (NOT `Idle`) even with a pending question and after `wid`'s budget was lifted!
    let core2 = reopen_with(core1, || core_with_model(root.path(), &model.url)).await?;
    assert!(
        core2.state.peers.has_budgets(),
        "State::new must seed peers.has_budgets from persisted warp_budgets immediately"
    );
    assert!(
        core2
            .state
            .peers
            .admit(Arc::new(Peer::new(
                "early-peer".into(),
                "Early Peer".into(),
                RecordingWire::new(),
            )))
            .await
            .is_err()
    );
    assert_eq!(
        core2.state.store.lock().thread(&tid)?.status,
        Status::Disconnected,
        "thread parked when budget was lifted before crash must recover as Disconnected, not Idle"
    );

    crate::warp_budgets::reconcile_startup(&core2)?;
    crate::sleep::resume_interrupted(&core2)?;
    until("tid resumes and completes after post-lift restart", || {
        Ok(calls.load(Ordering::SeqCst) >= 1
            && core2.state.store.lock().thread(&tid)?.status == Status::Idle)
    })
    .await?;

    core2.state.agent.shutdown();
    Ok(())
}

/// P1 & P2 regression:
/// 1. When a sibling exhausts the warp budget while another thread is in HTTP retry
///    backoff, `preflight` aborts the retry before sending and `RoutedClient::stream`
///    parks in `Status::Waiting` until the budget lifts.
/// 2. `workflow::create_thread` revalidates the creator's budget under `store.lock()`
///    so a budget enabled during async spawn setup still blocks cross-warp spawns.
#[tokio::test]
async fn retry_preflight_parks_on_exhaustion_and_create_thread_revalidates_budget() -> Result<()> {
    let root = tempfile::tempdir()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let budget_trigger = Arc::new(std::sync::Mutex::new(None::<(Core, String)>));
    let trigger_for_server = budget_trigger.clone();
    let calls_for_server = calls.clone();

    let server = {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let calls = calls_for_server.clone();
                let trigger = trigger_for_server.clone();
                tokio::spawn(async move {
                    let _ = read_full_http(&mut stream).await;
                    let idx = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if idx == 1 {
                        // Emit partial SSE output then drop the stream mid-response so the
                        // transport discards partial output and enters retry backoff while a
                        // sibling exhausts the shared budget!
                        if let Some((c, tid)) = trigger.lock().unwrap().clone() {
                            let _ = c.state.store.lock().add_warp_budget_usage(&tid, 100);
                        }
                        let partial = concat!(
                            "event: response.output_text.delta\n",
                            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial \"}\n\n"
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{partial}"
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    } else {
                        let body = sse_text_reply(&idx.to_string(), "Retried after raise", 10, 5);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), task)
    };

    let core = core_with_model(root.path(), &server.0)?;
    let (tid, wid, other_wid) = {
        let mut store = core.state.store.lock();
        let tid = make_thread_in_dir(&mut store, "RetryThread", root.path())?;
        let warp = store.create_warp("RetryWarp")?;
        let other = store.create_warp("OtherWarp")?;
        store.assign_warp(&tid, Some(&warp.id))?;
        store.set_warp_budget_in(&warp.id, 100, false)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        (tid, warp.id, other.id)
    };
    *budget_trigger.lock().unwrap() = Some((core.clone(), tid.clone()));

    // 1. Send starts attempt 1 (budget not yet spent), server returns 503 + exhausts budget ->
    //    retry preflight blocks attempt 2 and parks thread in Status::Waiting!
    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: tid.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Trigger retry then park".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;
    until(
        "retry parks while staying Status::Running without sending attempt 2",
        || {
            let store = core.state.store.lock();
            Ok(calls.load(Ordering::SeqCst) == 1
                && store.thread(&tid)?.status == Status::Running
                && core.state.agent.is_budget_parked(&tid))
        },
    )
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Raising the budget releases the parked retry cleanly!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: wid.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 5_000,
                reset_used: false,
            }),
        },
    )
    .await?;
    until("parked retry finishes after budget raised", || {
        Ok(calls.load(Ordering::SeqCst) >= 2
            && core.state.store.lock().thread(&tid)?.status == Status::Idle)
    })
    .await?;

    // 2. Direct `workflow::create_thread` with creator in budgeted warp targeting another warp
    //    is refused under `store.lock()` and creates no thread!
    let escaped_id = Uuid::new_v4().to_string();
    let spawn_err = crate::workflow::create_thread(
        &core,
        &escaped_id,
        json!({
            "title": "EscapedChild",
            "cwd": root.path().to_string_lossy(),
            "warp": other_wid,
            "creator": tid,
        }),
        true,
        false,
        &crate::team_sharing::WarpWriteAuth::new_unshared_warp(),
        |_| Ok(()),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{spawn_err:#}").contains("only spawn inside that warp"),
        "{spawn_err:#}"
    );
    assert!(core.state.store.lock().find_thread(&escaped_id)?.is_none());

    // 3. Direct `Store::delete_warp` under a non-human journal actor refuses dissolving
    //    a budgeted warp atomically under `store.lock()`.
    {
        let mut store = core.state.store.lock();
        let del_err = store
            .with_journal_actor(crate::journal::JournalActor::Thread(tid.clone()), |s| {
                s.delete_warp(&wid)
            })
            .unwrap_err();
        assert!(
            format!("{del_err:#}").contains("Only the user can dissolve"),
            "{del_err:#}"
        );
        assert!(store.warp(&wid).is_ok());
        assert!(store.warp_budget(&wid)?.is_some());
    }

    server.1.abort();
    core.state.agent.shutdown();
    Ok(())
}

/// Regression: a pending `sleep_thread` reminder scheduled right before exhausting the
/// warp budget survives parking in `Status::Waiting` and activates once the budget lifts.
#[tokio::test]
async fn pending_sleep_reminder_survives_budget_wait_and_activates_on_release() -> Result<()> {
    let root = tempfile::tempdir()?;
    let until_at = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let sleep_args = json!({
        "until": until_at,
        "reminder": "Check build results"
    })
    .to_string();
    let (model, calls) = sse_model(move |idx, _| {
        if idx == 0 {
            sse_tool_call_reply("s1", "call_sleep", "sleep_thread", &sleep_args, 80, 40)
        } else {
            sse_text_reply("s2", "Scheduled reminder and sleeping now.", 10, 5)
        }
    })?;
    let core = core_with_model(root.path(), &model.url)?;
    let (tid, wid) = {
        let mut store = core.state.store.lock();
        let tid = make_thread_in_dir(&mut store, "SleepBudget", root.path())?;
        let warp = store.create_warp("SleepWarp")?;
        store.assign_warp(&tid, Some(&warp.id))?;
        store.set_warp_budget_in(&warp.id, 100, false)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        (tid, warp.id)
    };

    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: tid.clone(),
            request: Some(Uuid::new_v4().to_string()),
            prompt: "Remind me in two hours".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Now,
            page: None,
        },
    )
    .await?;

    until(
        "parks while staying Running with pending sleep preserved",
        || {
            let store = core.state.store.lock();
            let t = store.thread(&tid)?;
            Ok(t.status == Status::Running
                && core.state.agent.is_budget_parked(&tid)
                && t.sleep.as_ref().is_some_and(|s| s.pending))
        },
    )
    .await?;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Raise budget -> step 2 completes and activates the sleep reminder!
    dispatch(
        &core,
        Actor::User,
        Action::UpdateWarp {
            warp: wid.clone(),
            name: None,
            color: None,
            standing_orders: None,
            budget: Some(WarpBudgetPatch::Set {
                limit_tokens: 5_000,
                reset_used: false,
            }),
        },
    )
    .await?;
    until("finishes turn and activates sleep reminder", || {
        let store = core.state.store.lock();
        let t = store.thread(&tid)?;
        Ok(calls.load(Ordering::SeqCst) == 2
            && t.status == Status::Idle
            && t.sleep
                .as_ref()
                .is_some_and(|s| !s.pending && s.reminder == "Check build results"))
    })
    .await?;

    core.state.agent.shutdown();
    Ok(())
}

/// Regression: concurrent `Clear`, reducing `Set`, and peer admission can never leave
/// a local budget active alongside a linked peer, and concurrent `begin_budget_activation`
/// + `Peers::summary()` never deadlock.
#[tokio::test]
async fn concurrent_clear_reduce_peer_admission_and_summary_stay_consistent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let wid = {
        let mut store = core.state.store.lock();
        let tid = create(&mut store, "ConcurrentOwner")?;
        let warp = store.create_warp("ConcurrentWarp")?;
        store.assign_warp(&tid, Some(&warp.id))?;
        store.set_warp_budget_in(&warp.id, 10_000, false)?;
        crate::warp_budgets::sync_active_count(&core, &store);
        warp.id
    };

    // 1. Unguarded reducing Set after a concurrent Clear MUST refuse rather than reactivate.
    {
        let mut store = core.state.store.lock();
        let cleared =
            crate::warp_budgets::apply_patch_in(&mut store, &wid, WarpBudgetPatch::Clear, false)?;
        drop(store);
        crate::warp_budgets::finish_patch(&core, &wid, cleared);
    }
    let reactivate_err = {
        let mut store = core.state.store.lock();
        crate::warp_budgets::apply_patch_in(
            &mut store,
            &wid,
            WarpBudgetPatch::Set {
                limit_tokens: 4_000,
                reset_used: false,
            },
            false,
        )
        .err()
    };
    assert!(
        reactivate_err.is_some(),
        "unguarded Set must never recreate a concurrently cleared budget"
    );
    assert!(core.state.store.lock().warp_budget(&wid)?.is_none());

    // 2. Concurrent Clear + reducing UpdateWarp + peer admission + Peers::summary() stress:
    //    never deadlocks and never leaves BOTH a linked peer AND an active local budget.
    let mut handles = Vec::new();
    for round in 0..20 {
        let c = core.clone();
        let w = wid.clone();
        handles.push(tokio::spawn(async move {
            let _ = c.state.peers.summary();
            if round % 3 == 0 {
                let _ = dispatch(
                    &c,
                    Actor::User,
                    Action::UpdateWarp {
                        warp: w,
                        name: None,
                        color: None,
                        standing_orders: None,
                        budget: Some(WarpBudgetPatch::Set {
                            limit_tokens: 5_000 - (round as u64 * 10),
                            reset_used: false,
                        }),
                    },
                )
                .await;
            } else if round % 3 == 1 {
                let _ = dispatch(
                    &c,
                    Actor::User,
                    Action::UpdateWarp {
                        warp: w,
                        name: None,
                        color: None,
                        standing_orders: None,
                        budget: Some(WarpBudgetPatch::Clear),
                    },
                )
                .await;
            } else {
                let peer = Arc::new(Peer::new(
                    format!("peer-{round}"),
                    format!("Peer {round}"),
                    RecordingWire::new(),
                ));
                let _ = c.state.peers.admit(peer).await;
            }
        }));
    }
    for h in handles {
        h.await?;
    }
    let has_peer = core.state.peers.has_linked_peer();
    let has_budget = !core.state.store.lock().warp_budgets()?.is_empty();
    assert!(
        !(has_peer && has_budget),
        "must never end with both a linked peer ({has_peer}) and an active local budget ({has_budget})"
    );

    core.state.agent.shutdown();
    Ok(())
}
