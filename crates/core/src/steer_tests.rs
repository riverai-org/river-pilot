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
    let replica_seen_unsteered = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    {
        let mut store = core.state.store.lock();
        let state_arc = core.state.clone();
        let thread_id = id.clone();
        let observed = observed.clone();
        let replica_seen_unsteered = replica_seen_unsteered.clone();
        store.conn.wal_hook(Some(
            move |_: &mut rusqlite::hooks::Wal, _: i32| {
                let reader = state_arc.reader.lock();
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
                if let Ok(reply) = crate::sync::replica(
                    &reader,
                    &crate::sync::ReplicaArgs {
                        full: true,
                        ..Default::default()
                    },
                ) && let Some(entries) = reply["entries"].as_array()
                {
                    for entry in entries {
                        if entry["tbl"] == "queued"
                            && entry["thread"] == thread_id
                            && entry["row"]["steer"].as_bool() != Some(true)
                            && let Some(mid) = entry["key"].as_str()
                        {
                            replica_seen_unsteered.lock().push(mid.to_owned());
                        }
                    }
                }
                Ok(())
            },
        ))?;
    }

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

    core.state
        .store
        .lock()
        .conn
        .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>)?;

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
    core.state
        .store
        .lock()
        .conn
        .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>)?;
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
