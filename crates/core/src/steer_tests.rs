use std::sync::atomic::Ordering;

use anyhow::Result;
use serde_json::json;

use crate::{
    action::{Action, Actor, dispatch},
    app::Core,
    delegation::Caller,
    model::Status,
    queue::{Delivery, QueueState},
    stop_all_tests::{core_with_model, create, hanging_model, running, until},
    store::Store,
};

fn send(id: &str, prompt: &str, delivery: Delivery) -> Action {
    Action::Send {
        id: id.to_owned(),
        request: None,
        prompt: prompt.to_owned(),
        skills: Vec::new(),
        attachments: Vec::new(),
        delivery,
        page: None,
    }
}

fn waiting(core: &Core, id: &str, prompt: &str) -> Result<bool> {
    Ok(core
        .state
        .store
        .lock()
        .queued(Some(id))?
        .iter()
        .any(|message| message.prompt == prompt && message.state != QueueState::Sending))
}

/// The rowid of the first model item that mentions `text`, to order deliveries.
fn first_event(core: &Core, id: &str, text: &str) -> Result<i64> {
    Ok(core.state.store.lock().conn.query_row(
        "SELECT min(rowid) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='modelItem' AND instr(body, ?2) > 0",
        rusqlite::params![id, text],
        |row| row.get(0),
    )?)
}

fn end_turn(core: &Core, id: &str) -> Result<()> {
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":id,"status":"idle","turn":false}))?;
    Ok(())
}

async fn started(core: &Core, requests: &std::sync::atomic::AtomicUsize, id: &str) -> Result<()> {
    dispatch(core, Actor::User, send(id, "start", Delivery::Steer)).await?;
    until("the idle thread to start a turn", || {
        Ok(requests.load(Ordering::SeqCst) == 1
            && core.state.store.lock().thread(id)?.status == Status::Running)
    })
    .await
}

#[test]
fn claim_steer_takes_only_steers_oldest_first_and_each_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Inbox")?;
    let peer = create(&mut store, "Peer")?;
    let mut enqueue = |prompt: &str, caller: Caller, steer: bool| -> Result<_> {
        let (mut message, _) =
            store.enqueue_request(&id, prompt.into(), Vec::new(), Vec::new(), caller, None)?;
        message.steer = steer;
        store.save_queued(&message)?;
        Ok(message)
    };
    enqueue("first", Caller::User, true)?;
    enqueue("after the turn", Caller::User, false)?;
    enqueue("from a peer", Caller::Thread { thread: peer }, false)?;
    let second = enqueue(
        "second, being edited by a released client",
        Caller::User,
        true,
    )?;
    enqueue("third", Caller::User, true)?;
    store.edit_queued(&id, &second.id, None, None, true)?;
    store.pause_queue(&id)?;

    let mut claimed = Vec::new();
    while let Some(message) = store.claim_steer(&id)? {
        claimed.push(message.prompt);
    }
    assert_eq!(
        claimed,
        [
            "first",
            "second, being edited by a released client",
            "third"
        ]
    );
    let left: Vec<_> = store
        .queued(Some(&id))?
        .into_iter()
        .filter(|message| message.state == QueueState::Queued)
        .map(|message| message.prompt)
        .collect();
    assert_eq!(left, ["after the turn", "from a peer"]);
    Ok(())
}

#[tokio::test]
async fn a_steer_starts_an_idle_turn_and_joins_a_busy_one_while_queue_waits_for_the_turn()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "Steered")?;
    let core = core_with_model(root.path(), &model.url)?;
    started(&core, &requests, &id).await?;

    dispatch(&core, Actor::User, send(&id, "and also", Delivery::Steer)).await?;
    assert!(
        !waiting(&core, &id, "and also")?,
        "a steer to a busy thread is handed to its session at once"
    );
    let released = send(&id, "from a released client", Delivery::Queue);
    dispatch(&core, Actor::User, released).await?;
    assert!(
        waiting(&core, &id, "from a released client")?,
        "a queue send waits for the turn, as it did on the release that sent it"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1, "neither starts a turn");
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn messages_queued_before_the_upgrade_wait_for_the_turn_and_go_in_order() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Upgraded mid-turn")?;
    running(&mut store, &id)?;
    for prompt in ["queued one", "queued two"] {
        store.enqueue_request(
            &id,
            prompt.into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
    }
    drop(store);

    let core = core_with_model(root.path(), &model.url)?;
    crate::sleep::resume_interrupted(&core)?;
    until("the interrupted turn to resume", || {
        Ok(requests.load(Ordering::SeqCst) == 1)
    })
    .await?;
    assert!(waiting(&core, &id, "queued one")? && waiting(&core, &id, "queued two")?);
    assert!(core.state.store.lock().claim_steer(&id)?.is_none());

    end_turn(&core, &id)?;
    crate::queue::advance(
        &core,
        &id,
        None,
        Delivery::Queue,
        core.state.agent.epochs(&id),
    )
    .await??;
    assert!(
        !waiting(&core, &id, "queued one")?,
        "the end of the turn delivers the first"
    );
    assert!(waiting(&core, &id, "queued two")?, "and only the first");
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_kill_holds_untaken_steers_until_the_next_send_carries_them_first() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "Killed")?;
    let core = core_with_model(root.path(), &model.url)?;
    started(&core, &requests, &id).await?;
    {
        let mut store = core.state.store.lock();
        let (mut held, _) = store.enqueue_request(
            &id,
            "held-steer-alpha".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        held.steer = true;
        store.save_queued(&held)?;
    }

    let kill = serde_json::from_value(json!({"action": "kill_thread", "id": id}))?;
    dispatch(&core, Actor::User, kill).await?;
    until("the kill to end the turn", || {
        Ok(!core.state.store.lock().thread(&id)?.status.busy())
    })
    .await?;
    assert!(core.state.store.lock().thread(&id)?.queue_paused);
    crate::queue::advance(
        &core,
        &id,
        None,
        Delivery::Queue,
        core.state.agent.epochs(&id),
    )
    .await??;
    assert!(waiting(&core, &id, "held-steer-alpha")?, "a Kill holds it");
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "nothing restarts the thread"
    );

    let next = send(&id, "fresh-steer-bravo", Delivery::Steer);
    dispatch(&core, Actor::User, next).await?;
    until("the next send to carry the held steer", || {
        Ok(!waiting(&core, &id, "held-steer-alpha")? && !waiting(&core, &id, "fresh-steer-bravo")?)
    })
    .await?;
    until("both to reach the session", || {
        Ok(first_event(&core, &id, "fresh-steer-bravo").is_ok())
    })
    .await?;
    assert!(
        first_event(&core, &id, "held-steer-alpha")?
            < first_event(&core, &id, "fresh-steer-bravo")?
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_queue_send_waits_for_the_turn_and_no_steer_carries_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "After the turn")?;
    let core = core_with_model(root.path(), &model.url)?;
    started(&core, &requests, &id).await?;

    dispatch(&core, Actor::User, send(&id, "afterwards", Delivery::Queue)).await?;
    dispatch(&core, Actor::User, send(&id, "meanwhile", Delivery::Steer)).await?;
    until("the steer to reach the session", || {
        Ok(!waiting(&core, &id, "meanwhile")?)
    })
    .await?;
    assert!(
        waiting(&core, &id, "afterwards")?,
        "a steer does not carry it"
    );

    end_turn(&core, &id)?;
    crate::queue::advance(
        &core,
        &id,
        None,
        Delivery::Queue,
        core.state.agent.epochs(&id),
    )
    .await??;
    assert!(
        !waiting(&core, &id, "afterwards")?,
        "the end of the turn delivers it"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_queue_send_to_a_delegating_thread_is_delivered_at_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "Delegating")?;
    let core = core_with_model(root.path(), &model.url)?;
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":id,"status":"delegating","turn":false}))?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Delegating
    );

    let released = send(&id, "from a released client", Delivery::Queue);
    dispatch(&core, Actor::User, released).await?;
    assert!(
        !waiting(&core, &id, "from a released client")?,
        "a delegating thread takes a human message at once"
    );
    until("the message to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) == 1)
    })
    .await?;
    core.state.agent.shutdown();
    Ok(())
}

struct ClearWalHook(std::sync::Arc<crate::app::State>);

impl Drop for ClearWalHook {
    fn drop(&mut self) {
        let _ = self
            .0
            .store
            .lock()
            .conn
            .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>);
    }
}

/// Every WAL commit during `queue::submit_as` for a user steer send — including
/// `Status::Delegating` promotion and `RequestOrigin::PageReply` — must already
/// carry `steer == true` (and `PageReply`'s structured `page` payload) when
/// observed by a concurrent `core.state.reader` / `sync::replica` snapshot.
#[tokio::test]
async fn concurrent_reader_never_observes_steer_send_without_steer_flag_or_page_reply() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let (model, _requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "Atomic Steer")?;
    let core = core_with_model(root.path(), &model.url)?;
    // Keep the thread busy so the steer rows remain in `queued_messages` across
    // all commits without needing a real session turn to run.
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;

    let observed = std::sync::Arc::new(parking_lot::Mutex::new(
        Vec::<(String, bool, bool, bool)>::new(),
    ));
    let replica_seen_steered = std::sync::Arc::new(parking_lot::Mutex::new(
        std::collections::HashSet::<String>::new(),
    ));
    let replica_seen_unsteered = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let replica_errors = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    // Open an independent read-only connection via `archive_reader` so the WAL
    // hook exercises real concurrent SQLite snapshot isolation without running
    // startup recovery against the busy thread fixture.
    let reader_conn = core.state.store.lock().archive_reader()?;
    let reader = std::sync::Arc::new(parking_lot::Mutex::new(reader_conn));
    {
        let mut store = core.state.store.lock();
        let reader = reader.clone();
        let thread_id = id.clone();
        let observed = observed.clone();
        let replica_seen_steered = replica_seen_steered.clone();
        let replica_seen_unsteered = replica_seen_unsteered.clone();
        let replica_errors = replica_errors.clone();
        store.conn.wal_hook(Some(
            move |_: &mut rusqlite::hooks::Wal, _: i32| {
                let reader = reader.lock();
                if let Ok(queued) = reader.queued(Some(&thread_id)) {
                    for msg in queued {
                        let has_page = matches!(
                            msg.message,
                            Some(crate::message::Message::Text { page: Some(_), .. })
                        );
                        let typed: bool = reader
                            .conn
                            .query_row(
                                "SELECT coalesce(json_extract(body,'$.typed'),0) FROM requests WHERE id=?1",
                                [&msg.id],
                                |row| row.get(0),
                            )
                            .unwrap_or(false);
                        observed.lock().push((msg.id.clone(), msg.steer, has_page, typed));
                    }
                }
                match crate::sync::replica(
                    &reader,
                    &crate::sync::ReplicaArgs {
                        boot: Some(String::new()),
                        full: true,
                        ..Default::default()
                    },
                ) {
                    Ok(reply) => {
                        if let Some(entries) = reply["entries"].as_array() {
                            for entry in entries {
                                if entry["tbl"] == "queued"
                                    && entry["thread"] == thread_id
                                    && let Some(mid) = entry["key"].as_str()
                                {
                                    if entry["row"]["steer"].as_bool() == Some(true) {
                                        replica_seen_steered.lock().insert(mid.to_owned());
                                    } else {
                                        replica_seen_unsteered.lock().push(mid.to_owned());
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => replica_errors.lock().push(format!("{error:#}")),
                }
                Ok(())
            },
        ))?;
    }
    let _clear_hook = ClearWalHook(core.state.clone());

    // 1. Plain user steer send on a busy thread.
    let steer_id = uuid::Uuid::new_v4().to_string();
    let (_, handle1) = crate::queue::submit_as(
        &core,
        &id,
        "steer-one".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Steer,
        crate::queue::RequestOrigin::Send {
            request: Some(steer_id.clone()),
            from: None,
        },
        true,
        core.state.agent.epochs(&id),
    )?;
    let _ = handle1.await;

    // 2. PageReply sent as steer: both `steer: true` and `message.page: Some(_)`
    //    must be present on the very first committed snapshot.
    let page_id = uuid::Uuid::new_v4().to_string();
    let page = crate::message::PageReply {
        host: None,
        path: "briefs/report.html".into(),
        sha256: "a".repeat(64),
        text: "page-steer".into(),
        data: Some(json!({"ok": true})),
        reviewed: false,
    };
    let (_, handle2) = crate::queue::submit_as(
        &core,
        &id,
        "page-steer".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Steer,
        crate::queue::RequestOrigin::PageReply {
            request: Some(page_id.clone()),
            page,
        },
        true,
        core.state.agent.epochs(&id),
    )?;
    let _ = handle2.await;

    // 3. Delegating thread promotes a user `Delivery::Queue` send to `Steer`.
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":id,"status":"delegating","turn":false}))?;
    let delegating_id = uuid::Uuid::new_v4().to_string();
    let (_, handle3) = crate::queue::submit_as(
        &core,
        &id,
        "delegating-send".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Queue,
        crate::queue::RequestOrigin::Send {
            request: Some(delegating_id.clone()),
            from: None,
        },
        true,
        core.state.agent.epochs(&id),
    )?;
    let _ = handle3.await;

    drop(_clear_hook);

    let snapshots = observed.lock().clone();
    for expected_id in [&steer_id, &page_id, &delegating_id] {
        let rows_for_id: Vec<_> = snapshots
            .iter()
            .filter(|(mid, _, _, _)| mid == expected_id)
            .collect();
        assert!(
            !rows_for_id.is_empty(),
            "wal_hook must observe at least one committed snapshot containing {expected_id}"
        );
        for &(_, steer, _, typed) in &rows_for_id {
            assert!(
                steer,
                "concurrent reader observed {expected_id} committed with steer=false: {rows_for_id:?}"
            );
            assert!(
                typed,
                "concurrent reader observed {expected_id} committed with typed=false: {rows_for_id:?}"
            );
        }
        assert!(
            replica_seen_steered.lock().contains(expected_id),
            "sync::replica boot pull must observe {expected_id} with steer=true; saw {:?}",
            *replica_seen_steered.lock()
        );
    }
    let page_rows: Vec<_> = snapshots
        .iter()
        .filter(|(mid, _, _, _)| mid == &page_id)
        .collect();
    for &(_, _, has_page, _) in &page_rows {
        assert!(
            has_page,
            "concurrent reader observed PageReply {page_id} committed without page payload: {page_rows:?}"
        );
    }
    assert!(
        replica_errors.lock().is_empty(),
        "sync::replica must succeed during WAL snapshots: {:?}",
        *replica_errors.lock()
    );
    assert!(
        replica_seen_unsteered.lock().is_empty(),
        "sync::replica observed steer sends without steer=true: {:?}",
        *replica_seen_unsteered.lock()
    );
    core.state.agent.shutdown();
    Ok(())
}

/// If the process crashes immediately after the first SQLite commit of a user
/// `Delivery::Steer` send, reopening the store from that exact DB+WAL snapshot
/// must recover the row with `steer == true`, never persisted as a non-steer
/// queued send.
#[tokio::test]
async fn reopened_store_after_first_commit_of_steer_send_preserves_steer_flag() -> Result<()> {
    let root = tempfile::tempdir()?;
    let crash_dir = tempfile::tempdir()?;
    let (model, _requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "Crash Steer")?;
    let core = core_with_model(root.path(), &model.url)?;
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;

    let req_id = uuid::Uuid::new_v4().to_string();
    let captured = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mut store = core.state.store.lock();
        let state_arc = core.state.clone();
        let thread_id = id.clone();
        let target_id = req_id.clone();
        let src_dir = root.path().to_path_buf();
        let dst_dir = crash_dir.path().to_path_buf();
        let captured = captured.clone();
        store
            .conn
            .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _: i32| {
                if captured.load(Ordering::SeqCst) {
                    return Ok(());
                }
                let present = state_arc
                    .reader
                    .lock()
                    .queued(Some(&thread_id))
                    .map(|rows| rows.iter().any(|m| m.id == target_id))
                    .unwrap_or(false);
                if present {
                    for name in [
                        "remote-control-host-id",
                        "threads.sqlite",
                        "threads.sqlite-wal",
                    ] {
                        let src = src_dir.join(name);
                        if src.exists() {
                            let _ = std::fs::copy(&src, dst_dir.join(name));
                        }
                    }
                    captured.store(true, Ordering::SeqCst);
                }
                Ok(())
            }))?;
    }
    let _clear_hook = ClearWalHook(core.state.clone());

    let (_, handle) = crate::queue::submit_as(
        &core,
        &id,
        "crash-after-commit-1".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Steer,
        crate::queue::RequestOrigin::Send {
            request: Some(req_id.clone()),
            from: None,
        },
        true,
        core.state.agent.epochs(&id),
    )?;
    let _ = handle.await;
    drop(_clear_hook);
    assert!(
        captured.load(Ordering::SeqCst),
        "wal_hook must snapshot DB+WAL at the first commit containing {req_id}"
    );

    let reopened = Store::open(crash_dir.path())?;
    let recovered = reopened
        .queued(Some(&id))?
        .into_iter()
        .find(|m| m.id == req_id)
        .expect("reopened store must hold the committed steer send");
    assert!(
        recovered.steer,
        "reopened store after first commit lost steer=true: {recovered:?}"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Regression for `sleep::enqueue_reminder` and `sleep::wake_requests_due`:
/// a concurrent WAL reader must never observe a scheduled reminder/interrupted
/// notice committed with `scheduled == false`, a non-`Notice` message, missing
/// `interrupted_at`, or `thread.reminder == None` before the reminder request
/// is committed.
#[test]
fn concurrent_reader_never_observes_partial_reminder_or_lost_persistent_reminder() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Sleep Reminder")?;
    let persistent_id = create(&mut store, "Persistent Reminder")?;
    store.set_persistent(
        &persistent_id,
        Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            quiet_ticks: 0,
            tick_backoff_max_minutes: None,
            retry_after: None,
            last_failure: None,
            busy_tick: None,
        }),
    )?;
    store.sleep_thread(
        &persistent_id,
        "2099-01-01T00:00:00Z",
        "Check deployment",
        false,
    )?;

    let reader = std::sync::Arc::new(parking_lot::Mutex::new(store.archive_reader()?));
    let violations = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let reader = reader.clone();
        let violations = violations.clone();
        let commits = commits.clone();
        let id = id.clone();
        let persistent_id = persistent_id.clone();
        store
            .conn
            .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _: i32| {
                commits.fetch_add(1, Ordering::SeqCst);
                let r = reader.lock();
                if let Ok(queued) = r.queued(Some(&id)) {
                    for msg in queued {
                        if !msg.scheduled {
                            violations.lock().push(format!(
                                "enqueue_reminder committed {} with scheduled=false",
                                msg.id
                            ));
                        }
                        if !matches!(msg.message, Some(crate::message::Message::Notice { .. })) {
                            violations.lock().push(format!(
                                "enqueue_reminder committed {} without Notice message: {:?}",
                                msg.id, msg.message
                            ));
                        }
                        if matches!(
                            msg.message,
                            Some(crate::message::Message::Notice {
                                notice: crate::message::Notice::Interrupted { .. }
                            })
                        ) && msg.interrupted_at.is_none()
                        {
                            violations.lock().push(format!(
                                "enqueue_reminder committed Interrupted {} without interrupted_at",
                                msg.id
                            ));
                        }
                    }
                }
                if let Ok(t) = r.thread(&persistent_id) {
                    let queued = r.queued(Some(&persistent_id)).unwrap_or_default();
                    if t.reminder.is_none() && queued.is_empty() {
                        violations.lock().push(
                            "wake_requests_due cleared thread.reminder before committing queued reminder".into(),
                        );
                    }
                    for msg in queued {
                        if !msg.scheduled
                            || !matches!(msg.message, Some(crate::message::Message::Notice { .. }))
                        {
                            violations.lock().push(format!(
                                "wake_requests_due committed partial reminder {}: scheduled={} message={:?}",
                                msg.id, msg.scheduled, msg.message
                            ));
                        }
                    }
                }
                Ok(())
            }))?;
    }

    store.enqueue_reminder(
        &id,
        crate::message::Notice::Interrupted {
            since: "2026-12-11T00:00:00Z".into(),
        },
    )?;
    let woke = store.wake_requests_due("2099-01-01T00:01:00Z")?;
    store
        .conn
        .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>)?;

    assert_eq!(woke.len(), 1);
    assert!(commits.load(Ordering::SeqCst) > 0);
    assert!(
        violations.lock().is_empty(),
        "concurrent reader observed partial reminder commits: {:?}",
        *violations.lock()
    );
    Ok(())
}

/// Regression for `nudge::wake_nudges_due`: a concurrent WAL reader must never
/// observe a due nudge queued with `scheduled == false` or while `thread.nudge`
/// still carries its old `due` timestamp / lacks `request: Some(msg.id)`.
#[test]
fn concurrent_reader_never_observes_partial_due_nudge() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    store.set_nudge_after_secs(60)?;
    let id = create(&mut store, "Nudge Thread")?;
    let mut thread = store.thread(&id)?;
    thread.nudge = Some(crate::model::Nudge {
        task: "Finish PR".into(),
        due: Some("2026-01-01T00:00:00.000Z".into()),
        count: 0,
        request: None,
        failures: 0,
    });
    store.save_thread(&thread)?;

    let reader = std::sync::Arc::new(parking_lot::Mutex::new(store.archive_reader()?));
    let violations = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let reader = reader.clone();
        let violations = violations.clone();
        let commits = commits.clone();
        let id = id.clone();
        store
            .conn
            .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _: i32| {
                commits.fetch_add(1, Ordering::SeqCst);
                let r = reader.lock();
                if let (Ok(t), Ok(queued)) = (r.thread(&id), r.queued(Some(&id))) {
                    for msg in &queued {
                        if !msg.scheduled {
                            violations.lock().push(format!(
                                "wake_nudges_due committed {} with scheduled=false",
                                msg.id
                            ));
                        }
                        let nudge = t.nudge.as_ref();
                        if nudge.is_none_or(|n| {
                            n.due.is_some()
                                || n.request.as_deref() != Some(msg.id.as_str())
                                || n.count != 1
                        }) {
                            violations.lock().push(format!(
                                "wake_nudges_due committed queued {} while thread.nudge was stale: {:?}",
                                msg.id, nudge
                            ));
                        }
                    }
                }
                Ok(())
            }))?;
    }

    let woke = store.wake_nudges_due("2026-01-01T00:05:00Z")?;
    store
        .conn
        .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>)?;

    assert_eq!(woke.len(), 1);
    assert!(commits.load(Ordering::SeqCst) > 0);
    assert!(
        violations.lock().is_empty(),
        "concurrent reader observed partial due nudge commits: {:?}",
        *violations.lock()
    );
    Ok(())
}

/// Regression for `Store::enqueue_resume` quota path: a concurrent WAL reader
/// must never observe a quota recovery queued while `persistent.retry_after`
/// remains armed or `failures` / `quiet_ticks` are unreset.
#[test]
fn concurrent_reader_never_observes_quota_resume_with_stale_backoff() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Quota Persistent")?;
    store.set_persistent(
        &id,
        Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            quiet_ticks: 0,
            tick_backoff_max_minutes: None,
            retry_after: None,
            last_failure: None,
            busy_tick: None,
        }),
    )?;
    store.event(&json!({"kind":"status","threadId":id,"status":"failed","turn":false}))?;
    let mut thread = store.thread(&id)?;
    thread.persistent = Some(crate::model::Persistence {
        tick_secs: 3600,
        failures: 3,
        quiet_ticks: 2,
        tick_backoff_max_minutes: None,
        retry_after: Some("2099-01-01T00:00:00.000Z".into()),
        last_failure: None,
        busy_tick: None,
    });
    store.save_thread(&thread)?;

    let reader = std::sync::Arc::new(parking_lot::Mutex::new(store.archive_reader()?));
    let violations = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let reader = reader.clone();
        let violations = violations.clone();
        let commits = commits.clone();
        let id = id.clone();
        store
            .conn
            .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _: i32| {
                commits.fetch_add(1, Ordering::SeqCst);
                let r = reader.lock();
                if let (Ok(t), Ok(queued)) = (r.thread(&id), r.queued(Some(&id)))
                    && !queued.is_empty()
                    && let Some(p) = &t.persistent
                    && (p.retry_after.is_some() || p.failures != 0 || p.quiet_ticks != 0)
                {
                    violations.lock().push(format!(
                        "enqueue_resume committed queued recovery while persistent backoff remained set: {p:?}"
                    ));
                }
                Ok(())
            }))?;
    }

    let req_id = uuid::Uuid::new_v4().to_string();
    store.enqueue_resume(&id, req_id)?;
    store
        .conn
        .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>)?;

    assert!(commits.load(Ordering::SeqCst) > 0);
    assert!(
        violations.lock().is_empty(),
        "concurrent reader observed stale quota backoff during enqueue_resume: {:?}",
        *violations.lock()
    );
    Ok(())
}

/// Regression for `Store::delete_queued`: a concurrent WAL reader must never
/// observe `request_outcomes == "gone"` between deleting `queued_messages` and
/// marking `requests.outcome = 'canceled'`, nor a peer failure notice before
/// cancellation, nor a delegated child remaining `working` after its last
/// queued request is removed.
#[test]
fn concurrent_reader_never_observes_gone_outcome_or_stale_delegation_during_delete_queued()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, "Parent")?;
    let child = create(&mut store, "Child")?;
    let warp = store.create_warp("Delete Atomic")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &parent)?;
    let (msg, _) = store.enqueue_sent(
        &child,
        "Queued delegated work".into(),
        Vec::new(),
        Vec::new(),
        Some(parent.clone()),
        None,
    )?;

    let reader = std::sync::Arc::new(parking_lot::Mutex::new(store.archive_reader()?));
    let violations = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let reader = reader.clone();
        let violations = violations.clone();
        let commits = commits.clone();
        let parent = parent.clone();
        let child = child.clone();
        let req_id = msg.id.clone();
        store
            .conn
            .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _: i32| {
                commits.fetch_add(1, Ordering::SeqCst);
                let r = reader.lock();
                if let Ok(outcomes) = r.request_outcomes(&child, std::slice::from_ref(&req_id)) {
                    let state = outcomes
                        .get(&req_id)
                        .and_then(serde_json::Value::as_str);
                    if state != Some("queued") && state != Some("canceled") {
                        violations.lock().push(format!(
                            "delete_queued exposed invalid request_outcomes={state:?} for {req_id}"
                        ));
                    }
                    let has_peer = r.has_pending_peers(&parent).unwrap_or(false);
                    if has_peer && state != Some("canceled") {
                        violations.lock().push(format!(
                            "delete_queued posted caller failure peer event while outcome={state:?}"
                        ));
                    }
                    if state == Some("canceled")
                        && let Ok(t) = r.thread(&child)
                        && t.delegation != Some(crate::model::Delegation::ResultReady)
                    {
                        violations.lock().push(format!(
                            "delete_queued canceled last queued request while child delegation={:?}",
                            t.delegation
                        ));
                    }
                }
                Ok(())
            }))?;
    }

    store.delete_queued(&child, &msg.id)?;
    store
        .conn
        .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>)?;

    assert!(commits.load(Ordering::SeqCst) > 0);
    assert!(
        violations.lock().is_empty(),
        "concurrent reader observed partial delete_queued state: {:?}",
        *violations.lock()
    );
    Ok(())
}

/// Regression for `Store::enqueue_sent` + `workflow.rs` `typed_to` dedup: a
/// concurrent WAL reader must observe `userModelAt` updated in the same commit
/// as the user-typed `queued_messages` row.
#[test]
fn concurrent_reader_never_observes_enqueue_sent_without_updated_user_model_at() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Phone First Message")?;
    let stale_ts = "2020-01-01T00:00:00.000Z";
    store.patch(json!({"id": id, "userModelAt": stale_ts}))?;

    let reader = std::sync::Arc::new(parking_lot::Mutex::new(store.archive_reader()?));
    let violations = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let reader = reader.clone();
        let violations = violations.clone();
        let commits = commits.clone();
        let id = id.clone();
        store
            .conn
            .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _: i32| {
                commits.fetch_add(1, Ordering::SeqCst);
                let r = reader.lock();
                if let (Ok(t), Ok(queued)) = (r.thread(&id), r.queued(Some(&id)))
                    && !queued.is_empty()
                    && t.user_model_at.as_deref() == Some(stale_ts)
                {
                    violations.lock().push(
                        "enqueue_sent committed user-typed message before updating userModelAt"
                            .into(),
                    );
                }
                Ok(())
            }))?;
    }

    store.enqueue_sent(
        &id,
        "First message".into(),
        Vec::new(),
        Vec::new(),
        None,
        None,
    )?;
    store
        .conn
        .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>)?;

    assert!(commits.load(Ordering::SeqCst) > 0);
    assert!(
        violations.lock().is_empty(),
        "concurrent reader observed stale userModelAt after enqueue_sent: {:?}",
        *violations.lock()
    );
    Ok(())
}

/// Regression for `queue::build_plan`: a concurrent WAL reader must never
/// observe the Build request committed in `queued_messages` while the plan
/// artifact still has `builtRevision == null`.
#[tokio::test]
async fn concurrent_reader_never_observes_build_plan_queued_without_built_revision() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, _requests) = hanging_model()?;
    let (id, plan_id) = {
        let mut store = Store::open(root.path())?;
        let id = create(&mut store, "Plan Build")?;
        let plan = store.create_plan(
            &id,
            json!({
                "name": "Ship",
                "overview": "Overview",
                "plan": "Plan body",
                "todos": []
            }),
        )?;
        let plan_id = plan["id"].as_str().expect("plan id").to_owned();
        (id, plan_id)
    };
    let core = core_with_model(root.path(), &model.url)?;

    let reader = std::sync::Arc::new(parking_lot::Mutex::new(
        core.state.store.lock().archive_reader()?,
    ));
    let violations = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let mut store = core.state.store.lock();
        let reader = reader.clone();
        let violations = violations.clone();
        let commits = commits.clone();
        let id = id.clone();
        let plan_id = plan_id.clone();
        store
            .conn
            .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _: i32| {
                commits.fetch_add(1, Ordering::SeqCst);
                let r = reader.lock();
                if let Ok(queued) = r.queued(Some(&id))
                    && !queued.is_empty()
                {
                    let built: Option<i64> = r
                        .conn
                        .query_row(
                            "SELECT json_extract(body,'$.builtRevision') FROM artifacts WHERE id=?1",
                            [&plan_id],
                            |row| row.get(0),
                        )
                        .ok()
                        .flatten();
                    if built != Some(1) {
                        violations.lock().push(format!(
                            "build_plan committed queued request while builtRevision={built:?}"
                        ));
                    }
                }
                Ok(())
            }))?;
    }
    let _clear_hook = ClearWalHook(core.state.clone());

    crate::queue::build_plan(&core, &id, &plan_id, 1, core.state.agent.epochs(&id), true)?;
    drop(_clear_hook);

    assert!(commits.load(Ordering::SeqCst) > 0);
    assert!(
        violations.lock().is_empty(),
        "concurrent reader observed build_plan queued without builtRevision: {:?}",
        *violations.lock()
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Regression for `Store::set_unread`: a concurrent WAL reader must never
/// observe `requests.readSeq` updated while `thread.unread` is still `true`.
#[test]
fn concurrent_reader_never_observes_read_seq_updated_while_still_unread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Unread Thread")?;
    let (msg, _) = store.enqueue_sent(&id, "Hello".into(), Vec::new(), Vec::new(), None, None)?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": id,
        "item": { "type": "message", "id": msg.id, "role": "user", "content": [{ "type": "input_text", "text": "Hello" }] }
    }))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle","turn":false}))?;
    store.set_unread(&id, true)?;

    let reader = std::sync::Arc::new(parking_lot::Mutex::new(store.archive_reader()?));
    let violations = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let reader = reader.clone();
        let violations = violations.clone();
        let commits = commits.clone();
        let id = id.clone();
        let req_id = msg.id.clone();
        store
            .conn
            .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _: i32| {
                commits.fetch_add(1, Ordering::SeqCst);
                let r = reader.lock();
                if let Ok(t) = r.thread(&id) {
                    let read_seq: i64 = r
                        .conn
                        .query_row(
                            "SELECT coalesce(json_extract(body,'$.readSeq'),0) FROM requests WHERE id=?1 AND thread_id=?2",
                            rusqlite::params![req_id, id],
                            |row| row.get(0),
                        )
                        .unwrap_or(0);
                    if read_seq > 0 && t.unread {
                        violations.lock().push(format!(
                            "set_unread(false) committed readSeq={read_seq} while thread.unread remained true"
                        ));
                    }
                }
                Ok(())
            }))?;
    }

    store.set_unread(&id, false)?;
    store
        .conn
        .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>)?;

    assert!(commits.load(Ordering::SeqCst) > 0);
    assert!(
        violations.lock().is_empty(),
        "concurrent reader observed readSeq updated while unread=true: {:?}",
        *violations.lock()
    );
    Ok(())
}

/// Regression for per-reminder / per-nudge error isolation with exponential
/// capped backoff in `wake_requests_due` and `wake_nudges_due`: one reminder
/// (or nudge) whose enqueue fails persistently must roll back only itself,
/// back off exponentially, and never block healthy due reminders/nudges on
/// other threads from firing on time in the same pass.
#[test]
fn failing_due_reminder_and_nudge_back_off_without_blocking_other_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;

    // Build one persistently failing reminder: a persistent delegated child
    // (delegation = Finished) whose parent is retired, so `enqueue_request_with`
    // rejects it with "Restore the parent thread before sending a new delegated
    // request" on every attempt, alongside two healthy persistent threads.
    let retired_parent = create(&mut store, "Retired Parent")?;
    let bad_child = create(&mut store, "Bad Reminder Child")?;
    let warp = store.create_warp("Scheduler Isolation")?;
    store.assign_warp(&retired_parent, Some(&warp.id))?;
    store.assign_warp(&bad_child, Some(&warp.id))?;
    store.delegate(&bad_child, &retired_parent)?;
    store.set_persistent(&bad_child, Some(crate::model::Persistence::new(3600)))?;
    store.sleep_thread(
        &bad_child,
        "2099-01-01T00:00:00Z",
        "Bad child reminder",
        false,
    )?;
    // Place the child in the broken state (delegation=finished, parent retired)
    // directly in SQLite so `enqueue_request_with` fails persistently while its
    // due reminder remains armed.
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.delegation','finished') WHERE id=?1",
        [&bad_child],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.placement','retired') WHERE id=?1",
        [&retired_parent],
    )?;

    let healthy_a = create(&mut store, "Healthy Reminder A")?;
    let healthy_b = create(&mut store, "Healthy Reminder B")?;
    for id in [&healthy_a, &healthy_b] {
        store.set_persistent(id, Some(crate::model::Persistence::new(3600)))?;
        store.sleep_thread(id, "2099-01-01T00:00:00Z", "Healthy reminder", false)?;
    }

    // Pass 1 at t0: both healthy threads fire on time; bad_child fails without
    // clearing its reminder and backs off by +30s (failures = 1).
    let woke_1 = store.wake_requests_due("2099-01-01T00:00:00Z")?;
    let woke_ids: std::collections::HashSet<&str> =
        woke_1.iter().map(|(t, _)| t.id.as_str()).collect();
    assert_eq!(woke_ids.len(), 2);
    assert!(woke_ids.contains(healthy_a.as_str()));
    assert!(woke_ids.contains(healthy_b.as_str()));
    let bad_after_1 = store.thread(&bad_child)?;
    assert_eq!(
        bad_after_1.reminder.as_ref().map(|r| r.until.as_str()),
        Some("2099-01-01T00:00:30.000Z")
    );
    assert_eq!(bad_after_1.reminder.as_ref().map(|r| r.failures), Some(1));

    // Ordinary thread saves between wake failures (e.g. selecting/touching the
    // thread or toggling unread) must preserve `reminder.failures` so
    // exponential backoff does not reset to 30s.
    store.touch_thread(&bad_child)?;
    store.set_unread(&bad_child, true)?;
    assert_eq!(
        store
            .thread(&bad_child)?
            .reminder
            .as_ref()
            .map(|r| r.failures),
        Some(1)
    );

    // Pass 2 at t0 + 10s: bad_child is still backed off (skipped; failures stays 1).
    let woke_2 = store.wake_requests_due("2099-01-01T00:00:10Z")?;
    assert!(woke_2.is_empty());
    assert_eq!(
        store
            .thread(&bad_child)?
            .reminder
            .as_ref()
            .map(|r| r.failures),
        Some(1)
    );

    // Pass 3 at t0 + 30s: bad_child retries, fails again, and backs off by +60s
    // (failures = 2, until = t0 + 90s) — proving the counter survived the saves.
    let woke_3 = store.wake_requests_due("2099-01-01T00:00:30Z")?;
    assert!(woke_3.is_empty());
    let bad_after_3 = store.thread(&bad_child)?;
    assert_eq!(
        bad_after_3.reminder.as_ref().map(|r| r.until.as_str()),
        Some("2099-01-01T00:01:30.000Z")
    );
    assert_eq!(bad_after_3.reminder.as_ref().map(|r| r.failures), Some(2));

    // Verify the same per-row isolation + exponential backoff (surviving a
    // normal thread save) for `wake_nudges_due`: one failing due nudge
    // alongside two healthy due nudges.
    store.set_nudge_after_secs(60)?;
    let retired_nudge_parent = create(&mut store, "Retired Nudge Parent")?;
    let bad_nudge_child = create(&mut store, "Bad Nudge Child")?;
    store.assign_warp(&retired_nudge_parent, Some(&warp.id))?;
    store.assign_warp(&bad_nudge_child, Some(&warp.id))?;
    store.delegate(&bad_nudge_child, &retired_nudge_parent)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.delegation','finished') WHERE id=?1",
        [&bad_nudge_child],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.placement','retired') WHERE id=?1",
        [&retired_nudge_parent],
    )?;
    let healthy_nudge_a = create(&mut store, "Healthy Nudge A")?;
    let healthy_nudge_b = create(&mut store, "Healthy Nudge B")?;
    for id in [&bad_nudge_child, &healthy_nudge_a, &healthy_nudge_b] {
        let mut t = store.thread(id)?;
        t.nudge = Some(crate::model::Nudge {
            task: "Open task".into(),
            due: Some("2099-02-01T00:00:00.000Z".into()),
            count: 0,
            request: None,
            failures: 0,
        });
        store.save_thread(&t)?;
    }

    let nudged_1 = store.wake_nudges_due("2099-02-01T00:00:00Z")?;
    let nudged_ids: std::collections::HashSet<&str> =
        nudged_1.iter().map(|(t, _)| t.id.as_str()).collect();
    assert_eq!(nudged_ids.len(), 2);
    assert!(nudged_ids.contains(healthy_nudge_a.as_str()));
    assert!(nudged_ids.contains(healthy_nudge_b.as_str()));
    assert_eq!(
        store
            .thread(&bad_nudge_child)?
            .nudge
            .as_ref()
            .and_then(|n| n.due.as_deref()),
        Some("2099-02-01T00:00:30.000Z")
    );
    store.touch_thread(&bad_nudge_child)?;
    let nudged_2 = store.wake_nudges_due("2099-02-01T00:00:30Z")?;
    assert!(nudged_2.is_empty());
    let bad_nudge_after_2 = store.thread(&bad_nudge_child)?;
    assert_eq!(
        bad_nudge_after_2
            .nudge
            .as_ref()
            .and_then(|n| n.due.as_deref()),
        Some("2099-02-01T00:01:30.000Z")
    );
    assert_eq!(
        bad_nudge_after_2.nudge.as_ref().map(|n| n.failures),
        Some(2)
    );
    Ok(())
}
