use std::{sync::Arc, time::Duration};

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::json;
use uuid::Uuid;

use crate::{
    action::{Action, Actor, permitted},
    app::{Core, Events, Install, NoopPlatform, State},
    delegation::{Caller, PeerKind, RequestState},
    model::{Delegation, ItemKind, Persistence, Placement, Status, Workspace},
    queue::QueueState,
    sleep::{phase, resume_persistent, tick_delay, tick_interval},
    store::Store,
};

const FAR: &str = "2099-06-15T16:00:00.000Z";
const TICK: Persistence = Persistence {
    tick_secs: 600,
    failures: 0,
    last_failure: None,
};

#[test]
fn idle_arms_the_tick_and_wake_delivers_a_request_not_an_alert() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let armed = store.set_persistent(&id, Some(TICK))?;
    let sleep = armed.sleep.clone().expect("idle persistent thread arms");
    assert!(sleep.tick && !sleep.pending);
    assert!(armed.armed_tick());
    assert!(store.caller_available(&id));
    let until = DateTime::parse_from_rfc3339(&sleep.until)?.with_timezone(&Utc);
    let delay = (until - Utc::now()).num_seconds();
    let expected = tick_delay(&store.host, &id, &TICK).as_secs() as i64;
    assert!((expected - 10..=expected).contains(&delay), "{delay}");
    assert!(store.wake_due(FAR)?.is_empty());
    let woke = store.wake_requests_due(FAR)?;
    assert_eq!(woke.len(), 1);
    assert!(
        woke[0]
            .1
            .prompt
            .starts_with("Tick: no event woke you for 10 minutes.")
    );
    assert!(woke[0].1.from.is_none());
    assert!(woke[0].1.scheduled);
    assert!(store.queued(Some(&id))?[0].scheduled);
    let thread = store.thread(&id)?;
    assert!(thread.sleep.is_none());
    assert!(!thread.unread);
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    assert_eq!(store.requests(&id, RequestState::Queued)?.len(), 1);
    assert_eq!(store.snapshot()?["items"].as_array().unwrap().len(), 0);
    assert!(store.wake_requests_due(FAR)?.is_empty());
    let claimed = store.claim_queued(&id, None)?.expect("tick request starts");
    assert_eq!(claimed.id, woke[0].1.id);
    Ok(())
}

#[test]
fn persistent_child_ticks_after_completion_without_repeating_the_caller_result() -> Result<()> {
    for restart in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let parent = create(&mut store)?;
        let child = child(&mut store, &parent)?;
        let caller = create(&mut store)?;
        store.set_persistent(&child, Some(TICK))?;
        assert!(store.thread(&child)?.sleep.is_none());
        let request = accept(
            &mut store,
            &child,
            Caller::Thread {
                thread: caller.clone(),
            },
        )?;
        store.event(&json!({"kind":"item","threadId":child,"item":{
            "id":"child-result","threadId":child,"kind":"assistant","state":"complete","text":"Ready"
        }}))?;
        store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
        let ready = store.thread(&child)?;
        assert_eq!(ready.delegation, Some(Delegation::ResultReady));
        assert!(ready.armed_tick(), "restart={restart}");
        assert!(!ready.unread);
        assert!(store.requests(&child, RequestState::Active)?.is_empty());
        assert!(store.unresolved_children(&parent)?);
        assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
        let results = store.take_peers(&caller, None)?.0;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].kind, PeerKind::Result);
        assert_eq!(results[0].request_id.as_deref(), Some(request.as_str()));
        assert_eq!(results[0].text, "Ready");
        assert!(!store.has_pending_peers(&parent)?);

        if restart {
            drop(store);
            store = Store::open(root.path())?;
            assert_eq!(store.thread(&child)?.sleep, ready.sleep);
        }
        let woke = store.wake_requests_due(FAR)?;
        assert_eq!(woke.len(), 1);
        assert_eq!(woke[0].0.id, child);
        assert!(woke[0].1.scheduled);
        assert!(woke[0].1.from.is_none());
        assert_eq!(store.thread(&child)?.delegation, Some(Delegation::Working));
        assert!(store.wake_requests_due(FAR)?.is_empty());
        assert!(store.finish_delegation(&child, Some(&parent)).is_err());
        consume(&mut store, &child)?;
        running(&mut store, &child)?;
        assert_eq!(store.current_caller(&child)?, Some(Caller::User));
        store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
        let rearmed = store.thread(&child)?;
        assert!(rearmed.armed_tick());
        assert!(!rearmed.unread);
        assert_eq!(rearmed.delegation, Some(Delegation::ResultReady));
        assert_eq!(store.requests(&child, RequestState::Completed)?.len(), 2);
        assert!(!store.has_pending_peers(&caller)?);
        assert!(!store.has_pending_peers(&parent)?);
        let finished = store.finish_delegation(&child, Some(&parent))?;
        assert_eq!(finished.placement, Placement::Retired);
        assert_eq!(finished.delegation, Some(Delegation::Finished));
        assert!(finished.sleep.is_none());
        assert!(store.wake_requests_due(FAR)?.is_empty());
    }
    Ok(())
}

#[test]
fn persistent_child_tick_respects_stop_hold_and_retirement() -> Result<()> {
    for gate in ["stop", "hold", "retirement"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let parent = create(&mut store)?;
        let child = child(&mut store, &parent)?;
        store.set_persistent(&child, Some(TICK))?;
        accept(
            &mut store,
            &child,
            Caller::Thread {
                thread: parent.clone(),
            },
        )?;
        match gate {
            "stop" => {
                store.pause_queue(&child)?;
            }
            "hold" => {
                store.patch(json!({"id":child,"hold":"Blocked"}))?;
            }
            "retirement" => {
                store.retire_after_reply(&child)?;
            }
            _ => unreachable!(),
        }
        store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
        assert_eq!(
            store.thread(&child)?.delegation,
            Some(Delegation::ResultReady)
        );
        assert!(store.thread(&child)?.sleep.is_none(), "{gate}");
        assert!(store.wake_requests_due(FAR)?.is_empty(), "{gate}");
        if gate == "retirement" {
            store.finish_delegation(&child, Some(&parent))?;
        } else {
            store.unpause_queue(&child)?;
            store.patch(json!({"id":child,"hold":""}))?;
            store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
            assert!(store.thread(&child)?.armed_tick(), "{gate}");
            store.pause_queue(&child)?;
            assert!(store.thread(&child)?.sleep.is_none(), "{gate}");
            assert!(store.wake_requests_due(FAR)?.is_empty(), "{gate}");
        }
    }
    Ok(())
}

#[test]
fn persistent_child_waits_for_its_own_children_before_arming_a_tick() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store)?;
    let worker = child(&mut store, &parent)?;
    let grandchild = child(&mut store, &worker)?;
    store.set_persistent(&worker, Some(TICK))?;
    accept(
        &mut store,
        &worker,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    accept(
        &mut store,
        &grandchild,
        Caller::Thread {
            thread: worker.clone(),
        },
    )?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    assert_eq!(store.thread(&worker)?.status, Status::Delegating);
    assert!(store.thread(&worker)?.sleep.is_none());
    assert!(store.wake_requests_due(FAR)?.is_empty());
    assert_eq!(store.requests(&worker, RequestState::Active)?.len(), 1);
    assert!(!store.has_pending_peers(&parent)?);
    store.event(&json!({"kind":"status","threadId":grandchild,"status":"idle"}))?;
    assert!(!store.sleep_ready(&store.thread(&grandchild)?, false)?);
    store.take_peers(&worker, None)?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    assert_eq!(store.thread(&worker)?.status, Status::Delegating);
    assert!(store.thread(&worker)?.sleep.is_none());
    store.finish_delegation(&grandchild, Some(&worker))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    assert!(store.thread(&worker)?.armed_tick());
    assert_eq!(store.take_peers(&parent, None)?.0.len(), 1);
    assert!(store.requests(&worker, RequestState::Active)?.is_empty());
    Ok(())
}

/// A coordinator always has a worker running. The user's request, and a
/// Needs-you answer delivered into its turn, settle when the turn ends on a
/// persistent top-level thread that acts for the user or is published, which
/// still reports the worker's result in the turn it wakes for, even when the
/// result came before the earlier turn's end was recorded. Elsewhere the
/// request waits for the worker, since it is what lets the thread report.
#[test]
fn user_requests_on_a_persistent_coordinator_settle_while_workers_run() -> Result<()> {
    for (persistent, reach, delegated, early) in [
        (true, "acts for you", false, false),
        (true, "acts for you", false, true),
        (true, "published", false, false),
        (true, "neither", false, false),
        (false, "acts for you", false, false),
        (true, "published", true, false),
    ] {
        let case =
            format!("persistent={persistent} reach={reach} delegated={delegated} early={early}");
        let settles = persistent && reach != "neither" && !delegated;
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let coordinator = create(&mut store)?;
        if delegated {
            let boss = create(&mut store)?;
            let warp = store.create_warp("Boss")?.id;
            store.assign_warp(&boss, Some(&warp))?;
            store.assign_warp(&coordinator, Some(&warp))?;
            store.delegate(&coordinator, &boss)?;
            accept(&mut store, &coordinator, Caller::Thread { thread: boss })?;
        }
        let worker = child(&mut store, &coordinator)?;
        if reach == "acts for you" {
            store.set_delegate(&coordinator, true)?;
        }
        if reach == "published" {
            let mut published = store.thread(&coordinator)?;
            published.publication = Some(crate::model::Publication {
                name: "coordinator".into(),
                description: String::new(),
                audience: Vec::new(),
                instructions: String::new(),
            });
            store.save_thread(&published)?;
        }
        if persistent {
            store.set_persistent(&coordinator, Some(TICK))?;
        }
        accept(
            &mut store,
            &worker,
            Caller::Thread {
                thread: coordinator.clone(),
            },
        )?;
        let decision = serde_json::from_value(json!({
            "kind":"decision","url":format!("thread:{coordinator}"),"title":"Ship it?",
            "question":"Ship it?","options":["Yes","No"],"blocked_on":"Choose an option",
        }))?;
        accept(&mut store, &coordinator, Caller::User)?;
        store.declare_needs(&coordinator, Some("notify"), &[decision])?;
        let question = crate::store::rows(
            &store.conn,
            "SELECT json_quote(id) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='question'",
            [&coordinator],
        )?
        .pop()
        .expect("question");
        let question = question.as_str().expect("question id");
        store.answer_question(
            &coordinator,
            question,
            serde_json::from_value(json!({(question): {"selected": ["Yes"]}}))?,
        )?;
        store.take_answers(&coordinator, &Default::default())?;
        if early {
            finish(&mut store, &worker)?;
            crate::agent::prepare_peer_wake(&store, &coordinator)?;
        }
        store.event(&json!({"kind":"status","threadId":coordinator,"status":"idle"}))?;
        assert_eq!(
            store.thread(&coordinator)?.status,
            Status::Delegating,
            "{case}"
        );
        assert!(store.unresolved_work(&coordinator)?, "{case}");
        let user_request = store.thread(&coordinator)?.request_id;
        let active = store.requests(&coordinator, RequestState::Active)?;
        assert_eq!(
            !active
                .iter()
                .any(|request| Some(&request.id) == user_request.as_ref()),
            settles,
            "{case}"
        );
        assert_eq!(
            active.len(),
            usize::from(!settles) + usize::from(delegated),
            "{case}"
        );

        if !early {
            finish(&mut store, &worker)?;
        }
        let woken = crate::agent::prepare_peer_wake(&store, &coordinator)?
            .expect("the worker's result wakes the coordinator");
        store.event(
            &json!({"kind":"status","threadId":coordinator,"status":"running","turn":true}),
        )?;
        let input: String = store.conn.query_row(
            "SELECT coalesce((SELECT json_extract(body,'$.inputId') FROM requests WHERE id=?1 AND json_extract(body,'$.state')='active'),'')",
            [&woken.request_id],
            |row| row.get(0),
        )?;
        store.event(&json!({"kind":"notification","threadId":coordinator,"inputId":input,"item":{
            "id":Uuid::new_v4().to_string(),"threadId":coordinator,"kind":"assistant","state":"complete","text":"The worker is done"
        }}))?;
        assert_eq!(
            store.answers_nobody(&store.thread(&coordinator)?)?,
            settles,
            "{case}: a turn that answers nobody may end without a reply"
        );
    }
    Ok(())
}

fn finish(store: &mut Store, worker: &str) -> Result<()> {
    store.event(&json!({"kind":"item","threadId":worker,"item":{
        "id":"worker-result","threadId":worker,"kind":"assistant","state":"complete","text":"Done"
    }}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    Ok(())
}

#[test]
fn reminder_accepts_open_work_and_the_thread_keeps_waking_on_events() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let other = create(&mut store)?;
    let child = create(&mut store)?;
    store.set_delegate(&id, true)?;
    store.set_persistent(&id, Some(TICK))?;
    let armed = store.thread(&id)?.sleep.clone().expect("tick armed");
    let mut worker = store.thread(&child)?;
    worker.parent = Some(id.clone());
    worker.delegation = Some(crate::model::Delegation::Working);
    store.save_thread(&worker)?;
    store.post_peer(&id, &other, None, PeerKind::Message, "Update")?;
    assert!(store.unresolved_work(&id)?);
    assert!(store.has_pending_peers(&id)?);
    assert!(!store.sleep_ready(&store.thread(&id)?, false)?);

    let accepted =
        store.sleep_thread(&id, "2099-06-15T09:00:00-07:00", "Check the rollout", false)?;
    let reminder = accepted.reminder.clone().expect("reminder stored");
    assert_eq!(reminder.until, FAR);
    assert_eq!(reminder.text, "Check the rollout");
    assert_eq!(accepted.sleep, Some(armed));
    assert!(accepted.armed_tick());
    assert!(store.unresolved_work(&id)?);
    assert!(store.has_pending_peers(&id)?);
    let state = store.state(&id, Default::default())?;
    let listed = state["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap();
    assert_eq!(
        listed["reminder"],
        json!({"until": FAR, "text": "Check the rollout"})
    );
    assert!(listed.get("sleep").is_none());

    let woke = crate::agent::prepare_peer_wake(&store, &id)?.expect("peer still wakes");
    assert_eq!(woke.status, Status::Running);
    assert!(woke.sleep.is_none());
    assert_eq!(woke.reminder.as_ref(), Some(&reminder));
    running(&mut store, &id)?;
    store.enqueue(&id, "More work".into(), Vec::new(), Vec::new())?;
    let replaced = store.sleep_thread(&id, "2099-06-15T10:00:00-07:00", "Check it again", true)?;
    assert_eq!(
        replaced.reminder,
        Some(crate::model::ThreadReminder {
            until: "2099-06-15T17:00:00.000Z".into(),
            text: "Check it again".into(),
        })
    );
    store
        .conn
        .execute("UPDATE peer_inbox SET consumed=1 WHERE recipient=?1", [&id])?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let delegating = store.thread(&id)?;
    assert_eq!(delegating.status, Status::Delegating);
    assert!(delegating.sleep.is_none());
    assert_eq!(delegating.reminder, replaced.reminder);

    let (woken, resumed) = store.wake_thread(&id)?;
    assert!(resumed.is_none());
    assert!(woken.reminder.is_none());
    assert!(store.thread(&id)?.reminder.is_none());

    store.set_persistent(&id, None)?;
    worker.delegation = Some(crate::model::Delegation::Finished);
    store.save_thread(&worker)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert_eq!(store.thread(&id)?.status, Status::Idle);
    store.post_peer(&id, &other, None, PeerKind::Message, "Another update")?;
    let error = store
        .sleep_thread(&id, "2099-06-15T09:00:00-07:00", "Check the rollout", false)
        .unwrap_err();
    assert!(error.to_string().contains("delegated work"), "{error:#}");
    assert!(store.thread(&id)?.reminder.is_none());
    Ok(())
}

#[test]
fn reminder_fires_as_a_scheduled_request_in_place_of_the_tick_and_idle_rearms() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    store.sleep_thread(&id, "2099-06-15T09:00:00-07:00", "Check the rollout", false)?;
    assert!(store.thread(&id)?.armed_tick());
    let ticked = store.wake_requests_due("2099-06-15T15:59:59Z")?;
    assert_eq!(ticked.len(), 1);
    assert!(ticked[0].1.prompt.starts_with("Tick:"));
    assert!(ticked[0].0.reminder.is_some());
    consume(&mut store, &id)?;
    running(&mut store, &id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert!(store.thread(&id)?.armed_tick());
    assert!(store.wake_due(FAR)?.is_empty());
    let woke = store.wake_requests_due(FAR)?;
    assert_eq!(woke.len(), 1);
    let (thread, message) = &woke[0];
    assert_eq!(message.prompt, "Reminder: Check the rollout");
    assert!(message.scheduled);
    assert!(message.from.is_none());
    assert!(thread.reminder.is_none());
    assert!(thread.sleep.is_none());
    assert!(store.wake_requests_due(FAR)?.is_empty());
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    assert!(
        !store.snapshot()?["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "system")
    );
    consume(&mut store, &id)?;
    running(&mut store, &id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let rearmed = store.thread(&id)?;
    assert!(rearmed.armed_tick());
    assert!(rearmed.reminder.is_none());
    Ok(())
}

#[test]
fn reminder_fires_while_the_thread_delegates() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let child = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    let mut worker = store.thread(&child)?;
    worker.parent = Some(id.clone());
    worker.delegation = Some(crate::model::Delegation::Working);
    store.save_thread(&worker)?;
    running(&mut store, &id)?;
    store.sleep_thread(&id, "2099-06-15T09:00:00-07:00", "Check the rollout", true)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert_eq!(store.thread(&id)?.status, Status::Delegating);
    assert!(store.thread(&id)?.sleep.is_none());
    let woke = store.wake_requests_due(FAR)?;
    assert_eq!(woke.len(), 1);
    assert_eq!(woke[0].0.status, Status::Delegating);
    assert_eq!(woke[0].1.prompt, "Reminder: Check the rollout");
    assert!(woke[0].1.scheduled);
    assert!(store.thread(&id)?.reminder.is_none());
    assert!(store.unresolved_work(&id)?);
    let claimed = store
        .claim_queued(&id, Some(&woke[0].1.id))?
        .expect("reminder steers into the delegating thread");
    assert_eq!(claimed.id, woke[0].1.id);
    Ok(())
}

#[test]
fn event_wakes_clear_the_armed_tick_and_idle_rearms() -> Result<()> {
    for wake in ["message", "peer"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let id = create(&mut store)?;
        let other = create(&mut store)?;
        store.set_persistent(&id, Some(TICK))?;
        assert!(store.thread(&id)?.armed_tick());
        match wake {
            "message" => {
                store.enqueue(&id, "New request".into(), Vec::new(), Vec::new())?;
                assert!(store.thread(&id)?.sleep.is_none());
                consume(&mut store, &id)?;
            }
            "peer" => {
                store.post_peer(&id, &other, None, PeerKind::Message, "Update")?;
                let woke = crate::agent::prepare_peer_wake(&store, &id)?.expect("peer wakes");
                assert_eq!(woke.status, Status::Running);
                assert!(woke.sleep.is_none());
                assert!(store.thread(&id)?.sleep.is_none());
            }
            _ => unreachable!(),
        }
        running(&mut store, &id)?;
        assert!(store.thread(&id)?.sleep.is_none(), "{wake}");
        assert!(store.wake_requests_due(FAR)?.is_empty(), "{wake}");
        if wake == "peer" {
            store
                .conn
                .execute("UPDATE peer_inbox SET consumed=1 WHERE recipient=?1", [&id])?;
        }
        store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
        assert!(store.thread(&id)?.armed_tick(), "{wake}");
    }
    Ok(())
}

#[test]
fn stop_pauses_persistence_and_resume_rearms() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    store.pause_queue(&id)?;
    let paused = store.thread(&id)?;
    assert!(paused.queue_paused && paused.sleep.is_none());
    assert!(paused.persistent.is_some());
    assert!(store.wake_requests_due(FAR)?.is_empty());
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert!(store.thread(&id)?.sleep.is_none());
    store.enqueue(&id, "Continue".into(), Vec::new(), Vec::new())?;
    store.unpause_queue(&id)?;
    consume(&mut store, &id)?;
    running(&mut store, &id)?;
    assert!(!store.thread(&id)?.queue_paused);
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert!(store.thread(&id)?.armed_tick());
    Ok(())
}

#[test]
fn failure_rearms_with_backoff_until_a_successful_idle() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(
        &id,
        Some(Persistence {
            tick_secs: 300,
            failures: 0,
            last_failure: None,
        }),
    )?;
    let mut intervals = Vec::new();
    for _ in 0..5 {
        running(&mut store, &id)?;
        store.event(&json!({"kind":"status","threadId":id,"status":"failed"}))?;
        let thread = store.thread(&id)?;
        assert_eq!(thread.status, Status::Failed);
        assert!(thread.armed_tick());
        intervals.push(tick_interval(&thread.persistent.unwrap()));
        let woke = store.wake_requests_due(FAR)?;
        assert_eq!(woke.len(), 1);
        assert!(woke[0].1.prompt.starts_with("Tick:"));
        consume(&mut store, &id)?;
    }
    assert_eq!(intervals, vec![60, 120, 240, 300, 300]);
    running(&mut store, &id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let thread = store.thread(&id)?;
    let persistent = thread.persistent.expect("persistent");
    assert_eq!(persistent.failures, 0);
    assert_eq!(tick_interval(&persistent), 300);
    Ok(())
}

#[test]
fn an_idle_turn_end_resets_failures_and_keeps_the_last_failure() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    for _ in 0..2 {
        running(&mut store, &id)?;
        store.event(&json!({"kind":"item","threadId":id,"item":{
            "id":Uuid::new_v4().to_string(),"threadId":id,"kind":"error","state":"complete",
            "text":"Gateway returned 503"
        }}))?;
        store.event(&json!({"kind":"status","threadId":id,"status":"failed"}))?;
    }
    let failed = store.thread(&id)?.persistent.expect("persistent");
    assert_eq!(failed.failures, 2);
    let last = failed.last_failure.expect("failure recorded");
    assert_eq!(last.reason, "Gateway returned 503");
    DateTime::parse_from_rfc3339(&last.at)?;
    let records = store.read_thread(&id, serde_json::from_value(json!({}))?)?;
    assert_eq!(records["thread"]["persistent"]["lastFailure"], json!(last));

    child(&mut store, &id)?;
    running(&mut store, &id)?;
    store.sleep_thread(&id, FAR, "Check the child", true)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Delegating);
    assert!(thread.reminder.is_some());
    let persistent = thread.persistent.expect("persistent");
    assert_eq!(persistent.failures, 0);
    assert_eq!(persistent.last_failure, Some(last));
    Ok(())
}

#[test]
fn persistence_without_a_last_failure_reads_and_writes_as_before() -> Result<()> {
    let old = json!({"tickSecs": 600, "failures": 2});
    let persistent: Persistence = serde_json::from_value(old.clone())?;
    assert_eq!(persistent.last_failure, None);
    assert_eq!(serde_json::to_value(&persistent)?, old);
    Ok(())
}

#[test]
fn restart_keeps_a_persistent_thread_running_and_a_stopped_one_paused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let armed = create(&mut store)?;
    let queued = create(&mut store)?;
    let stopped = create(&mut store)?;
    let plain = create(&mut store)?;
    for id in [&armed, &queued, &stopped] {
        store.set_persistent(id, Some(TICK))?;
    }
    let armed_until = store.thread(&armed)?.sleep.unwrap().until;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.sleep.until','2000-01-01T00:00:00.000Z') WHERE id=?1",
        [&queued],
    )?;
    let tick = store.wake_requests_due("2000-01-02T00:00:00Z")?;
    assert_eq!(tick.len(), 1);
    store.pause_queue(&stopped)?;
    drop(store);
    let mut store = Store::open(root.path())?;
    let thread = store.thread(&armed)?;
    assert!(!thread.queue_paused && thread.armed_tick());
    assert_eq!(thread.sleep.unwrap().until, armed_until);
    assert!(store.caller_available(&armed));
    let thread = store.thread(&queued)?;
    assert!(!thread.queue_paused && thread.sleep.is_none());
    let claimed = store
        .claim_queued(&queued, None)?
        .expect("queued tick delivers");
    assert_eq!(claimed.id, tick[0].1.id);
    assert!(store.thread(&stopped)?.queue_paused);
    assert!(store.thread(&stopped)?.sleep.is_none());
    assert!(store.claim_queued(&stopped, None)?.is_none());
    assert!(!store.thread(&plain)?.queue_paused);
    Ok(())
}

#[test]
fn restart_pauses_only_a_non_persistent_thread_that_was_mid_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let idle = create(&mut store)?;
    let busy = create(&mut store)?;
    let sender = create(&mut store)?;
    accept(&mut store, &busy, Caller::User)?;
    drop(store);
    let mut store = Store::open(root.path())?;
    let thread = store.thread(&idle)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(!thread.queue_paused);
    assert!(store.caller_available(&idle));
    let thread = store.thread(&busy)?;
    assert_eq!(thread.status, Status::Disconnected);
    assert!(thread.queue_paused);
    assert!(!store.caller_available(&busy));
    for id in [&idle, &busy] {
        store.post_peer(
            id,
            &sender,
            None,
            PeerKind::Message,
            "Please retire yourself",
        )?;
    }
    let woke = crate::agent::prepare_peer_wake(&store, &idle)?.expect("peer message wakes");
    assert_eq!(woke.status, Status::Running);
    assert!(woke.peer_only);
    assert!(crate::agent::prepare_peer_wake(&store, &busy)?.is_none());
    Ok(())
}

#[test]
fn restart_rearms_an_interrupted_persistent_thread_with_the_recovery_prompt() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    store.enqueue(&id, "Keep watch".into(), Vec::new(), Vec::new())?;
    consume(&mut store, &id)?;
    running(&mut store, &id)?;
    store.sleep_thread(&id, FAR, "Later", true)?;
    drop(store);
    let mut store = Store::open(root.path())?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Disconnected);
    assert!(!thread.queue_paused && !thread.active_turn);
    assert!(thread.armed_tick());
    let persistent = thread.persistent.expect("persistent");
    assert_eq!(persistent.failures, 1);
    assert_eq!(tick_interval(&persistent), 60);
    assert_eq!(
        persistent.last_failure.expect("restart recorded").reason,
        "River Pilot restarted during a turn"
    );
    assert!(store.claim_queued(&id, None)?.is_none());
    let woke = store.wake_requests_due(FAR)?;
    assert_eq!(woke.len(), 1);
    assert!(
        woke[0].1.prompt.starts_with("Interrupted ~"),
        "{}",
        woke[0].1.prompt
    );
    assert!(woke[0].1.interrupted_at.is_some());
    let claimed = store
        .claim_queued(&id, None)?
        .expect("recovery request delivers");
    assert_eq!(claimed.id, woke[0].1.id);
    assert!(claimed.prompt.contains("Resume unfinished work"));
    Ok(())
}

#[test]
fn disconnected_and_killed_rearm_with_backoff_unless_the_user_did_it() -> Result<()> {
    for status in ["disconnected", "killed"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let id = create(&mut store)?;
        store.set_persistent(&id, Some(TICK))?;
        running(&mut store, &id)?;
        store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
        let thread = store.thread(&id)?;
        assert!(thread.armed_tick(), "{status}");
        assert_eq!(tick_interval(&thread.persistent.unwrap()), 60, "{status}");
        running(&mut store, &id)?;
        store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
        assert_eq!(
            tick_interval(&store.thread(&id)?.persistent.unwrap()),
            120,
            "{status}"
        );
        assert_eq!(store.wake_requests_due(FAR)?.len(), 1, "{status}");
        consume(&mut store, &id)?;
        running(&mut store, &id)?;
        store.pause_queue(&id)?;
        store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
        assert!(store.thread(&id)?.sleep.is_none(), "{status}");
        assert!(store.wake_requests_due(FAR)?.is_empty(), "{status}");
    }
    Ok(())
}

#[test]
fn peer_message_wakes_a_restarted_persistent_thread_but_not_a_stopped_one() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let restarted = create(&mut store)?;
    let stopped = create(&mut store)?;
    let sender = create(&mut store)?;
    store.set_persistent(&restarted, Some(TICK))?;
    store.set_persistent(&stopped, Some(TICK))?;
    store.pause_queue(&stopped)?;
    drop(store);
    let mut store = Store::open(root.path())?;
    for id in [&restarted, &stopped] {
        store.post_peer(id, &sender, None, PeerKind::Message, "Update")?;
    }
    let woke = crate::agent::prepare_peer_wake(&store, &restarted)?.expect("peer wakes");
    assert_eq!(woke.status, Status::Running);
    assert!(crate::agent::prepare_peer_wake(&store, &stopped)?.is_none());
    Ok(())
}

#[test]
fn set_persistent_is_user_or_owner_only() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store)?;
    let second = create(&mut store)?;
    let action: Action = serde_json::from_value(
        json!({"action":"set_persistent","id":first,"persistent":{"tickSecs":60}}),
    )?;
    assert!(permitted(&Actor::User, &action));
    assert!(permitted(&Actor::Agent(first.clone()), &action));
    assert!(!permitted(&Actor::Agent(second), &action));
    assert!(!permitted(&Actor::RemoteControl, &action));
    Ok(())
}

#[test]
fn retirement_clears_persistence_and_disabling_disarms() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    let disabled = store.set_persistent(&id, None)?;
    assert!(disabled.persistent.is_none() && disabled.sleep.is_none());
    store.set_persistent(&id, Some(TICK))?;
    let retired = store.patch(json!({"id":id,"placement":"retired"}))?;
    assert!(retired.persistent.is_none() && retired.sleep.is_none());
    assert!(store.set_persistent(&id, Some(TICK)).is_err());
    assert!(store.wake_requests_due(FAR)?.is_empty());
    let mut old = serde_json::to_value(store.thread(&id)?)?;
    old.as_object_mut().unwrap().remove("persistent");
    let decoded: crate::model::Thread = serde_json::from_value(old)?;
    assert!(decoded.persistent.is_none());
    Ok(())
}

#[test]
fn non_persistent_reminders_still_post_alerts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.sleep_thread(&id, "2099-06-15T09:00:00-07:00", "Review", false)?;
    assert!(store.wake_requests_due(FAR)?.is_empty());
    let woke = store.wake_due(FAR)?;
    assert_eq!(woke.len(), 1);
    assert!(matches!(woke[0].1.kind, ItemKind::System));
    Ok(())
}

#[test]
fn restart_downtime_counts_from_the_daemon_stopping_not_its_last_activity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    create(&mut store)?;
    let idle_since = |store: &Store| -> Result<()> {
        let long_ago = "2000-01-01T00:00:00.000Z";
        store.conn.execute("UPDATE events SET at=?1", [long_ago])?;
        store.conn.execute("UPDATE journal SET at=?1", [long_ago])?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.lastUsedAt',?1)",
            [long_ago],
        )?;
        Ok(())
    };
    let down = |store: &Store| store.restart.as_ref().and_then(|restart| restart.down_secs);
    idle_since(&store)?;
    drop(store);
    let (core, _runtime) = reopen(root.path())?;
    idle_since(&core.state.store.lock())?;
    assert!(down(&core.state.store.lock()) > Some(3600));
    // What the daemon does as it stops.
    crate::process::record_stop(&core);
    let store = Store::open(root.path())?;
    assert!(
        down(&store).is_some_and(|secs| secs < 60),
        "{:?}",
        down(&store)
    );
    Ok(())
}

/// A build without a telemetry endpoint keeps no process sample, so its
/// downtime counts from the daemon's own mark that it ran: from its stop,
/// or, when it was killed, from its last minute's tick. Neither leaves a
/// sample to send.
#[tokio::test]
async fn a_default_builds_restart_downtime_counts_from_the_stop_or_the_last_tick_before_a_kill()
-> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    create(&mut core.state.store.lock())?;
    let long_ago = "2000-01-01T00:00:00.000Z";
    let idle = |store: &Store| -> Result<()> {
        store.conn.execute("UPDATE events SET at=?1", [long_ago])?;
        store.conn.execute("UPDATE journal SET at=?1", [long_ago])?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.lastUsedAt',?1)",
            [long_ago],
        )?;
        Ok(())
    };
    let down = |store: &Store| store.restart.as_ref().and_then(|restart| restart.down_secs);
    let samples = |store: &Store| -> Result<i64> {
        Ok(store
            .conn
            .query_row("SELECT count(*) FROM process_samples", [], |row| row.get(0))?)
    };
    idle(&core.state.store.lock())?;
    assert!(
        down(&Store::open(root.path())?) > Some(3600),
        "nothing marks when the daemon ran yet"
    );

    // Stopped.
    crate::process::record_stop(&core);
    idle(&core.state.store.lock())?;
    let stopped = Store::open(root.path())?;
    assert!(
        down(&stopped).is_some_and(|secs| secs < 60),
        "{:?}",
        down(&stopped)
    );
    assert_eq!(samples(&stopped)?, 0, "the stop keeps no sample to send");

    // Killed 45 s after its last tick: nothing ran at the stop.
    core.state
        .store
        .lock()
        .conn
        .execute("DELETE FROM daemon_ran", [])?;
    let (mut floor, mut freed) = (None, 0);
    crate::process::tick(&core, &mut floor, &mut freed).await;
    idle(&core.state.store.lock())?;
    core.state.store.lock().conn.execute(
        "UPDATE daemon_ran SET at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-45 seconds')",
        [],
    )?;
    let killed = Store::open(root.path())?;
    assert!(
        down(&killed).is_some_and(|secs| (45..60).contains(&secs)),
        "{:?}",
        down(&killed)
    );
    assert_eq!(samples(&killed)?, 0, "the tick keeps no sample to send");
    Ok(())
}

#[test]
fn restart_sends_each_unpaused_persistent_thread_one_notice_naming_interrupted_threads()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let watcher = create(&mut store)?;
    let first = create(&mut store)?;
    let second = create(&mut store)?;
    store.set_persistent(&watcher, Some(TICK))?;
    for id in [&first, &second] {
        accept(&mut store, id, Caller::User)?;
    }
    accept(
        &mut store,
        &second,
        Caller::Thread {
            thread: watcher.clone(),
        },
    )?;
    drop(store);
    let (core, runtime) = reopen(root.path())?;
    {
        let _runtime = runtime.enter();
        resume_persistent(&core)?;
    }
    let store = core.state.store.lock();
    let queued = store.queued(Some(&watcher))?;
    assert_eq!(queued.len(), 1);
    let notice = &queued[0];
    assert!(notice.scheduled);
    assert!(notice.from.is_none());
    assert!(notice.interrupted_at.is_none());
    assert_eq!(notice.state, QueueState::Sending);
    assert!(
        notice.prompt.starts_with("River Pilot restarted at "),
        "{}",
        notice.prompt
    );
    assert!(notice.prompt.contains("(down ~"), "{}", notice.prompt);
    assert!(
        notice.prompt.contains(&format!("Persist test ({first})")),
        "{}",
        notice.prompt
    );
    assert!(
        notice
            .prompt
            .contains(&format!("Persist test ({second}) × 2")),
        "{}",
        notice.prompt
    );
    assert!(
        notice.prompt.contains(&format!(
            "Persistent threads: Persist test ({watcher}): resumed."
        )),
        "{}",
        notice.prompt
    );
    assert!(
        notice
            .prompt
            .contains("River Pilot resumed these interrupted threads: "),
        "{}",
        notice.prompt
    );
    assert!(
        notice
            .prompt
            .ends_with("Nothing needs doing because of the restart."),
        "{}",
        notice.prompt
    );
    assert_eq!(store.thread(&watcher)?.status, Status::Running);
    for id in [&first, &second] {
        assert_eq!(store.thread(id)?.status, Status::Disconnected);
        assert!(store.queued(Some(id))?.is_empty());
    }
    assert!(store.restart.is_none());
    drop(store);
    core.state.agent.shutdown();
    drop(runtime);
    Ok(())
}

#[test]
fn ticks_wait_a_fixed_phase_per_host_and_thread_and_never_fire_early() {
    for failures in 0..4 {
        let persistent = Persistence { failures, ..TICK };
        let interval = Duration::from_secs(tick_interval(&persistent));
        let delay = tick_delay("vm-ada", "thread", &persistent);
        assert_eq!(delay, tick_delay("vm-ada", "thread", &persistent));
        assert!(
            delay >= interval && delay < interval * 2,
            "{failures} failures: {delay:?} for a {interval:?} interval"
        );
    }
    let hourly = Persistence {
        tick_secs: crate::sleep::DEFAULT_TICK_SECS,
        failures: 0,
        last_failure: None,
    };
    let delays: Vec<Duration> = (0..50)
        .map(|host| tick_delay(&format!("host-{host}"), "thread", &hourly))
        .collect();
    let hour = Duration::from_secs(60 * 60);
    assert!(
        delays
            .iter()
            .all(|delay| *delay >= hour && *delay < hour + Duration::from_secs(600)),
        "{delays:?}"
    );
    let distinct: std::collections::BTreeSet<Duration> = delays.iter().copied().collect();
    assert!(distinct.len() >= 45, "{delays:?}");
    assert_ne!(
        tick_delay("vm-ada", "one", &hourly),
        tick_delay("vm-ada", "two", &hourly)
    );
    assert_eq!(phase("vm-ada", "thread", Duration::ZERO), Duration::ZERO);
}

#[test]
fn restart_notice_replaces_the_interrupted_prompt_of_a_running_persistent_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    accept(&mut store, &id, Caller::User)?;
    drop(store);
    let (core, runtime) = reopen(root.path())?;
    {
        let _runtime = runtime.enter();
        resume_persistent(&core)?;
    }
    let mut store = core.state.store.lock();
    let queued = store.queued(Some(&id))?;
    assert_eq!(queued.len(), 1);
    assert!(queued[0].scheduled);
    assert!(queued[0].interrupted_at.is_none());
    assert!(queued[0].prompt.starts_with("River Pilot restarted at "));
    assert!(
        queued[0]
            .prompt
            .contains(&format!("Persist test ({id}) (this thread)")),
        "{}",
        queued[0].prompt
    );
    assert!(!queued[0].prompt.contains("Interrupted ~"));
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Running);
    assert!(thread.sleep.is_none());
    assert!(store.wake_requests_due(FAR)?.is_empty());
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    drop(store);
    core.state.agent.shutdown();
    drop(runtime);
    Ok(())
}

#[test]
fn restart_sends_a_stopped_persistent_thread_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let stopped = create(&mut store)?;
    let watcher = create(&mut store)?;
    let worker = create(&mut store)?;
    store.set_persistent(&stopped, Some(TICK))?;
    store.set_persistent(&watcher, Some(TICK))?;
    store.pause_queue(&stopped)?;
    accept(&mut store, &worker, Caller::User)?;
    drop(store);
    let (core, runtime) = reopen(root.path())?;
    {
        let _runtime = runtime.enter();
        resume_persistent(&core)?;
    }
    let store = core.state.store.lock();
    assert!(store.queued(Some(&stopped))?.is_empty());
    assert_eq!(store.thread(&stopped)?.status, Status::Idle);
    assert!(store.thread(&stopped)?.queue_paused);
    let queued = store.queued(Some(&watcher))?;
    assert_eq!(queued.len(), 1);
    assert!(
        queued[0]
            .prompt
            .contains(&format!("Persist test ({stopped}): paused")),
        "{}",
        queued[0].prompt
    );
    assert!(
        queued[0]
            .prompt
            .contains(&format!("Persist test ({watcher}): resumed")),
        "{}",
        queued[0].prompt
    );
    drop(store);
    core.state.agent.shutdown();
    drop(runtime);
    Ok(())
}

#[test]
fn restart_keeps_resuming_requests_and_coalesces_the_rest_into_one_failure_per_caller() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = create(&mut store)?;
    let other = create(&mut store)?;
    store.set_persistent(&caller, Some(TICK))?;
    let mut workers = Vec::new();
    for _ in 0..3 {
        let worker = create(&mut store)?;
        let request = accept(
            &mut store,
            &worker,
            Caller::Thread {
                thread: caller.clone(),
            },
        )?;
        workers.push((worker, request));
    }
    // Two workers will not resume: one held, one stopped by the user.
    let mut held = store.thread(&workers[1].0)?;
    held.hold = "Waiting on a review".into();
    store.save_thread(&held)?;
    let mut stopped = store.thread(&workers[2].0)?;
    stopped.stopped_by_user = true;
    store.save_thread(&stopped)?;
    let persistent = create(&mut store)?;
    store.set_persistent(&persistent, Some(TICK))?;
    let persistent_request = accept(
        &mut store,
        &persistent,
        Caller::Thread {
            thread: other.clone(),
        },
    )?;
    let lone = create(&mut store)?;
    let lone_request = accept(
        &mut store,
        &lone,
        Caller::Thread {
            thread: other.clone(),
        },
    )?;
    drop(store);
    let mut store = Store::open(root.path())?;
    let (events, _) = store.take_peers(&caller, None)?;
    assert_eq!(events.len(), 1, "{events:?}");
    let failure = &events[0];
    assert_eq!(failure.kind, PeerKind::Failure);
    assert!(failure.request_id.is_none());
    assert!(
        failure
            .text
            .starts_with("River Pilot restarted; 2 requests ended with status Disconnected: "),
        "{}",
        failure.text
    );
    for (worker, request) in &workers[1..] {
        assert!(
            failure
                .text
                .contains(&format!("{request} in Persist test ({worker})")),
            "{}",
            failure.text
        );
        assert!(store.requests(worker, RequestState::Active)?.is_empty());
    }
    let (resuming, request) = &workers[0];
    assert!(!failure.text.contains(request), "{}", failure.text);
    assert_eq!(store.requests(resuming, RequestState::Active)?.len(), 1);
    let (events, _) = store.take_peers(&other, None)?;
    assert!(
        events.is_empty(),
        "a resuming thread's caller is told nothing: {events:?}"
    );
    assert_eq!(store.requests(&lone, RequestState::Active)?.len(), 1);
    assert!(store.requests(&lone, RequestState::Active)?[0].id == lone_request);
    let kept = store.requests(&persistent, RequestState::Active)?;
    assert_eq!(
        kept.len(),
        1,
        "a persistent thread resumes through its restart notice"
    );
    assert_eq!(kept[0].id, persistent_request);
    Ok(())
}

fn reopen(root: &std::path::Path) -> Result<(Core, tokio::runtime::Runtime)> {
    struct Silent;
    impl Events for Silent {
        fn emit(&self, _: &str, _: serde_json::Value) -> Result<()> {
            Ok(())
        }
    }
    let store = Store::open(root)?;
    let install = Install {
        root: root.to_path_buf(),
        resource_dir: root.to_path_buf(),
        system_config_dir: root.to_path_buf(),
        version: "test".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        store,
        crate::config::Config::default(),
        None,
    )?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let core =
        runtime.block_on(async { Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform)) });
    Ok((core, runtime))
}

/// Starts a request in `id` and leaves the thread mid-turn, the way a
/// restart finds it.
fn accept(store: &mut Store, id: &str, caller: Caller) -> Result<String> {
    let (message, _) =
        store.enqueue_request(id, "Do work".into(), Vec::new(), Vec::new(), caller, None)?;
    store.claim_queued(id, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Do work"}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(message.id)
}

/// Starts the oldest queued message as the model's user input, the way an
/// agent session does.
fn consume(store: &mut Store, id: &str) -> Result<()> {
    let message = store.claim_queued(id, None)?.expect("queued message");
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{
        "type":"message","id":message.id,"role":"user","content":[]
    }}))?;
    Ok(())
}

fn child(store: &mut Store, parent: &str) -> Result<String> {
    let child = create(store)?;
    let warp = match store.thread(parent)?.warp {
        Some(warp) => warp,
        None => {
            let warp = store.create_warp("Persistent family")?;
            store.assign_warp(parent, Some(&warp.id))?;
            warp.id
        }
    };
    store.assign_warp(&child, Some(&warp))?;
    store.delegate(&child, parent)?;
    Ok(child)
}

fn create(store: &mut Store) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Persist test",
        Workspace {
            cwd: "/tmp".into(),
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

fn running(store: &mut Store, id: &str) -> Result<()> {
    store.unpause_queue(id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(())
}

#[test]
fn restart_notices_report_what_river_pilot_did_and_coalesce_within_ten_minutes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let paused = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    store.set_persistent(&paused, Some(TICK))?;
    store.pause_queue(&paused)?;
    drop(store);
    let (core, runtime) = reopen(root.path())?;
    let _runtime = runtime.enter();
    let notices = || -> Result<Vec<String>> {
        Ok(core
            .state
            .store
            .lock()
            .queued(Some(&id))?
            .into_iter()
            .map(|message| message.prompt)
            .filter(|prompt| prompt.starts_with("River Pilot restarted at "))
            .collect())
    };
    let restart = |minutes: i64| -> Result<()> {
        let at = (Utc::now() + chrono::Duration::minutes(minutes))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        core.state.store.lock().restart = Some(crate::sleep::Restart {
            at,
            down_secs: Some(3),
            interrupted: Vec::new(),
        });
        resume_persistent(&core)
    };

    resume_persistent(&core)?;
    let first = notices()?;
    assert_eq!(first.len(), 1);
    assert!(
        first[0].contains("No requests were interrupted."),
        "{}",
        first[0]
    );
    assert!(
        first[0].contains(&format!("Persist test ({paused}): paused, stays paused")),
        "{}",
        first[0]
    );
    assert!(first[0].ends_with("Nothing needs doing because of the restart."));

    core.state.store.lock().conn.execute(
        "UPDATE queued_messages SET body=json_set(body,'$.state','queued')",
        [],
    )?;
    let draft = core.state.store.lock().enqueue(
        &id,
        "A draft the user is editing".into(),
        Vec::new(),
        Vec::new(),
    )?;
    core.state
        .store
        .lock()
        .edit_queued(&id, &draft.id, None, None, true)?;
    restart(1)?;
    let order: Vec<String> = core
        .state
        .store
        .lock()
        .queued(Some(&id))?
        .into_iter()
        .map(|message| message.prompt)
        .collect();
    assert!(
        order[0].starts_with("River Pilot restarted at "),
        "the rewritten notice keeps its place ahead of the draft: {order:?}"
    );
    core.state.store.lock().delete_queued(&id, &draft.id)?;
    assert_eq!(
        notices()?.len(),
        1,
        "an unread notice is replaced, not doubled"
    );

    core.state
        .store
        .lock()
        .conn
        .execute("DELETE FROM queued_messages", [])?;
    restart(5)?;
    assert!(
        notices()?.is_empty(),
        "a read notice covers restarts within ten minutes"
    );

    restart(12)?;
    assert_eq!(
        notices()?.len(),
        1,
        "a restart ten minutes later notifies again"
    );
    assert!(core.state.store.lock().queued(Some(&paused))?.is_empty());
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn a_second_restart_rewrites_the_unread_notice_and_delivers_it_without_a_recovery_tick()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    accept(&mut store, &id, Caller::User)?;
    drop(store);
    let (core, runtime) = reopen(root.path())?;
    {
        let _runtime = runtime.enter();
        resume_persistent(&core)?;
    }
    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&id)?.status, Status::Running);
        assert_eq!(store.queued(Some(&id))?.len(), 1);
    }
    core.state.agent.shutdown();
    drop(core);
    drop(runtime);

    let (core, runtime) = reopen(root.path())?;
    {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert!(
            thread.armed_tick(),
            "the launch arms the recovery tick on the interrupted thread"
        );
    }
    {
        let _runtime = runtime.enter();
        resume_persistent(&core)?;
    }
    let mut store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(thread.sleep.is_none(), "{:?}", thread.sleep);
    let queued = store.queued(Some(&id))?;
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert!(queued[0].prompt.starts_with("River Pilot restarted at "));
    assert!(store.wake_requests_due(FAR)?.is_empty());
    assert!(
        store
            .queued(Some(&id))?
            .iter()
            .all(|message| !message.prompt.starts_with("Interrupted ~"))
    );
    drop(store);
    core.state.agent.shutdown();
    drop(runtime);
    Ok(())
}
