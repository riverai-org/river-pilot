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
    sleep::{
        DEFAULT_TICK_SECS, MAX_QUOTA_COOLDOWN_SECS, MIN_QUOTA_COOLDOWN_SECS, phase,
        resume_persistent, tick_delay, tick_interval,
    },
    store::Store,
};

const FAR: &str = "2099-06-15T16:00:00.000Z";
const TICK: Persistence = Persistence::new(600);
const BACKOFF_MAX_MINUTES: u64 = 8 * 60;
const BACKOFF_MAX_SECS: u64 = BACKOFF_MAX_MINUTES * 60;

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
    let expected = tick_delay(&store.host, &id, &TICK, BACKOFF_MAX_MINUTES).as_secs() as i64;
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
fn persistent_child_ticks_while_its_own_children_work_and_reports_once_they_finish() -> Result<()> {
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
    // Its own child keeps its caller's request open, not its tick.
    assert!(busy_tick(&store.thread(&worker)?).is_some());
    assert_eq!(store.requests(&worker, RequestState::Active)?.len(), 1);
    assert!(!store.has_pending_peers(&parent)?);
    store.event(&json!({"kind":"status","threadId":grandchild,"status":"idle"}))?;
    assert!(!store.sleep_ready(&store.thread(&grandchild)?, false)?);
    store.take_peers(&worker, None)?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    assert_eq!(store.thread(&worker)?.status, Status::Delegating);
    assert!(busy_tick(&store.thread(&worker)?).is_some());
    assert_eq!(store.requests(&worker, RequestState::Active)?.len(), 1);
    store.finish_delegation(&grandchild, Some(&worker))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    assert!(store.thread(&worker)?.armed_tick());
    assert_eq!(store.take_peers(&parent, None)?.0.len(), 1);
    assert!(store.requests(&worker, RequestState::Active)?.is_empty());
    Ok(())
}

/// A restart finds a persistent child delegating with its tick armed. The
/// tick is not a sleep, for this build or one from before it: its caller's
/// request stays open for the child to finish.
#[test]
fn a_restart_keeps_the_requests_of_a_delegating_thread_with_its_tick_armed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store)?;
    let worker = child(&mut store, &parent)?;
    let grandchild = child(&mut store, &worker)?;
    store.set_persistent(&worker, Some(TICK))?;
    let request = accept(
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
    let delegating = store.thread(&worker)?;
    assert_eq!(delegating.status, Status::Delegating);
    assert!(busy_tick(&delegating).is_some());
    // What any build checks as it relaunches.
    assert!(crate::sleep::interrupted(&crate::model::Thread {
        status: Status::Disconnected,
        ..delegating
    }));
    drop(store);
    let store = Store::open(root.path())?;
    let active = store.requests(&worker, RequestState::Active)?;
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, request);
    Ok(())
}

/// When the tick a delegating or tool-waiting thread has armed is due. It
/// is never its `sleep`, which clients read as the thread sleeping.
fn busy_tick(thread: &crate::model::Thread) -> Option<String> {
    assert!(thread.sleep.is_none(), "{thread:?}");
    let stored = serde_json::to_value(thread).expect("thread");
    stored["persistent"]["busyTick"].as_str().map(str::to_owned)
}

/// The tick armed on `id`, checked to be due one full quiet interval of
/// `interval` seconds after `quiet_since`, plus at most the fixed delay, and
/// not a millisecond earlier. Returns what fired it.
fn due_after_one_quiet_interval(
    store: &mut Store,
    id: &str,
    quiet_since: DateTime<Utc>,
    interval: u64,
) -> Result<(crate::model::Thread, crate::queue::QueuedMessage)> {
    let thread = store.thread(id)?;
    let due = match &thread.sleep {
        Some(sleep) if thread.armed_tick() => {
            assert_eq!(sleep.interval_secs, Some(interval));
            sleep.until.clone()
        }
        _ => busy_tick(&thread).unwrap_or_else(|| panic!("no tick armed: {thread:?}")),
    };
    let until = DateTime::parse_from_rfc3339(&due)?.with_timezone(&Utc);
    let since = DateTime::parse_from_rfc3339(
        &quiet_since.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    )?
    .with_timezone(&Utc);
    let interval = chrono::Duration::seconds(interval as i64);
    assert!(
        until >= since + interval,
        "{until} is before {since} + {interval}"
    );
    assert!(until <= Utc::now() + interval + chrono::Duration::minutes(10));
    let early = (until - chrono::Duration::milliseconds(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    assert!(store.wake_requests_due(&early)?.is_empty());
    let mut woke = store.wake_requests_due(&due)?;
    assert_eq!(woke.len(), 1);
    let (thread, message) = woke.remove(0);
    assert_eq!(thread.id, id);
    assert!(
        message.prompt.starts_with(&format!(
            "Tick: no event woke you for {} minutes.",
            interval.num_minutes()
        )),
        "{}",
        message.prompt
    );
    let fired = store.thread(id)?;
    assert!(!fired.armed_tick() && busy_tick(&fired).is_none());
    Ok((thread, message))
}

/// The agent session takes queued message `message` as the model's input.
fn model_input(store: &mut Store, id: &str, message: &str) -> Result<()> {
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{
        "type":"message","id":message,"role":"user","content":[]
    }}))?;
    Ok(())
}

/// Delivers queued message `message` to thread `id`'s session as
/// `action::send` does: claimed, its join decision recorded, then taken as
/// the model's input.
fn take(store: &mut Store, id: &str, message: &str) -> Result<()> {
    let claimed = store
        .claim_queued(id, Some(message))?
        .expect("the message is claimed");
    let thread = store.thread(id)?;
    crate::action::mark_joining(store, &thread, &claimed)?;
    model_input(store, id, message)
}

/// An open child neither holds the tick back nor brings it early: it is due
/// after a full quiet interval, steers into the delegating thread, and
/// silent ticks double the interval while the child keeps working.
#[test]
fn a_delegating_persistent_thread_ticks_after_each_quiet_interval_and_backs_off() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store)?;
    store.set_persistent(&parent, Some(TICK))?;
    let worker = child(&mut store, &parent)?;
    accept(
        &mut store,
        &worker,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    running(&mut store, &parent)?;
    for quiet_ticks in 0..3 {
        let ended = Utc::now();
        store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
        let persistent = store.thread(&parent)?.persistent.expect("persistent");
        assert_eq!(persistent.quiet_ticks, quiet_ticks);
        let (thread, tick) = due_after_one_quiet_interval(
            &mut store,
            &parent,
            ended,
            TICK.tick_secs << quiet_ticks,
        )?;
        assert_eq!(thread.status, Status::Delegating);
        take(&mut store, &parent, &tick.id)?;
        running(&mut store, &parent)?;
    }
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    let thread = store.thread(&parent)?;
    assert_eq!(thread.status, Status::Delegating);
    assert_eq!(thread.persistent.expect("persistent").quiet_ticks, 3);
    assert!(store.unresolved_work(&parent)?);

    // A tick that does work resets the interval to the base.
    let (_, tick) =
        due_after_one_quiet_interval(&mut store, &parent, Utc::now(), TICK.tick_secs << 3)?;
    take(&mut store, &parent, &tick.id)?;
    running(&mut store, &parent)?;
    tool_call(&mut store, &parent, "check", "read_thread", json!({}))?;
    let ended = Utc::now();
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    // A hold keeps the due tick from starting until it is lifted.
    store.patch(json!({"id": parent, "hold": "Waiting on review"}))?;
    assert!(store.wake_requests_due(FAR)?.is_empty());
    store.patch(json!({"id": parent, "hold": ""}))?;
    due_after_one_quiet_interval(&mut store, &parent, ended, TICK.tick_secs)?;
    Ok(())
}

/// A turn waiting on a long-running tool gets its tick after a full quiet
/// interval too. The tick joins that turn, never a second one, and settles
/// as it joins, so the turn's caller still gets the answer it held. A
/// silent answer to the tick doubles the interval; work in the turn resets it.
#[test]
fn a_persistent_thread_ticks_while_a_tool_runs_and_backs_off() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let caller = create(&mut store)?;
    let request = accept(
        &mut store,
        &id,
        Caller::Thread {
            thread: caller.clone(),
        },
    )?;
    store.event(&json!({"kind":"item","threadId":id,"item":{
        "id":"command","threadId":id,"kind":"tool","state":"running",
        "tool":{"name":"bash","arguments":{"command":"make"}}
    }}))?;
    // The answer, written while the command runs, is held for the caller.
    assistant_reply(&mut store, &id, "answer", "The build passed.")?;
    store.event(&json!({"kind":"reply","threadId":id,"inputId":request,"itemId":"answer"}))?;
    let waiting = |store: &mut Store, running: &[&str], waiting: bool| {
        store.event(&json!({"kind":"tools","threadId":id,"running":running,"waiting":waiting}))
    };
    let mut quiet_since = Utc::now();
    waiting(&mut store, &["command"], true)?;
    // Persist, turned on while the turn already waits, arms the tick at once.
    store.set_persistent(&id, Some(TICK))?;
    for quiet_ticks in 0..3 {
        let persistent = store.thread(&id)?.persistent.expect("persistent");
        assert_eq!(persistent.quiet_ticks, quiet_ticks);
        let (thread, tick) = due_after_one_quiet_interval(
            &mut store,
            &id,
            quiet_since,
            TICK.tick_secs << quiet_ticks,
        )?;
        assert_eq!(thread.status, Status::Running);
        take(&mut store, &id, &tick.id)?;
        // The session reports the tick accepted: the turn is still running.
        running(&mut store, &id)?;
        // The tick settles as it joins; the turn's request stays current.
        let thread = store.thread(&id)?;
        assert_eq!(thread.request_id.as_deref(), Some(request.as_str()));
        let active = store.requests(&id, RequestState::Active)?;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, request);
        waiting(&mut store, &["command"], false)?;
        assert!(store.wake_requests_due(FAR)?.is_empty());
        quiet_since = Utc::now();
        waiting(&mut store, &["command"], true)?;
        let thread = store.thread(&id)?;
        assert_eq!(thread.status, Status::Running);
        assert!(thread.active_turn);
    }
    assert_eq!(
        store
            .thread(&id)?
            .persistent
            .expect("persistent")
            .quiet_ticks,
        3
    );

    // A tool call in the turn restarts the interval at the base. The tick
    // waits while the model works and is due once the turn waits again.
    waiting(&mut store, &["command"], false)?;
    let worked = Utc::now();
    tool_call(&mut store, &id, "check", "read_file", json!({}))?;
    assert!(store.wake_requests_due(FAR)?.is_empty());
    waiting(&mut store, &["command"], true)?;
    let (_, tick) = due_after_one_quiet_interval(&mut store, &id, worked, TICK.tick_secs)?;
    take(&mut store, &id, &tick.id)?;

    // The command ends and the turn with it: the caller gets the held answer.
    waiting(&mut store, &[], false)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    let results = store.take_peers(&caller, None)?.0;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].request_id.as_deref(), Some(request.as_str()));
    assert_eq!(results[0].text, "The build passed.");
    Ok(())
}

/// A persistent thread's dated reminder that comes due while its turn waits
/// on a long-running tool arrives at its deadline, not a millisecond before,
/// and joins that turn: it settles as it joins, the turn's request stays
/// current, and the turn's caller still gets the answer it held. The memory
/// agent's turn, whose asks need an answer, waits for the tool instead.
#[test]
fn a_reminder_arrives_on_time_while_a_tool_runs_and_joins_the_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let caller = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    let request = accept(
        &mut store,
        &id,
        Caller::Thread {
            thread: caller.clone(),
        },
    )?;
    store.event(&json!({"kind":"item","threadId":id,"item":{
        "id":"watch","threadId":id,"kind":"tool","state":"running",
        "tool":{"name":"watch_pr","arguments":{"url":"https://example.com/pull/1"}}
    }}))?;
    assistant_reply(&mut store, &id, "answer", "Watching the PR.")?;
    store.event(&json!({"kind":"reply","threadId":id,"inputId":request,"itemId":"answer"}))?;
    store.sleep_thread(&id, "2099-06-15T09:00:00-07:00", "Check the alerts", true)?;
    // While the model works, nothing is due.
    assert!(store.wake_requests_due(FAR)?.is_empty());
    store.event(&json!({"kind":"tools","threadId":id,"running":["watch"],"waiting":true}))?;
    let deadline = store.thread(&id)?.reminder.expect("reminder").until;
    // The turn's own tick, backed off, falls due with the reminder.
    let mut waiting = store.thread(&id)?;
    if let Some(persistent) = &mut waiting.persistent {
        persistent.busy_tick = Some(deadline.clone());
        persistent.quiet_ticks = 2;
    }
    store.save_thread(&waiting)?;

    let early = (DateTime::parse_from_rfc3339(&deadline)? - chrono::Duration::milliseconds(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    assert!(store.wake_requests_due(&early)?.is_empty());
    // The reminder takes the tick's place: one wake, not two.
    let mut woke = store.wake_requests_due(&deadline)?;
    assert_eq!(woke.len(), 1);
    let (thread, reminder) = woke.remove(0);
    assert_eq!(thread.status, Status::Running);
    assert_eq!(reminder.prompt, "Reminder: Check the alerts");
    take(&mut store, &id, &reminder.id)?;
    running(&mut store, &id)?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.request_id.as_deref(), Some(request.as_str()));
    assert!(thread.reminder.is_none());
    let active = store.requests(&id, RequestState::Active)?;
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, request);
    assert!(
        store
            .requests(&id, RequestState::Completed)?
            .iter()
            .any(|completed| completed.id == reminder.id)
    );

    // The model answers it and the turn waits again: the reminder was an
    // event, so the tick restarts at the base interval.
    store.event(&json!({"kind":"tools","threadId":id,"running":["watch"],"waiting":false}))?;
    let answered = Utc::now();
    store.event(&json!({"kind":"tools","threadId":id,"running":["watch"],"waiting":true}))?;
    assert_eq!(
        store
            .thread(&id)?
            .persistent
            .expect("persistent")
            .quiet_ticks,
        0
    );
    due_after_one_quiet_interval(&mut store, &id, answered, TICK.tick_secs)?;

    // The tool finishes and the turn ends: the caller gets its answer.
    store.event(&json!({"kind":"tools","threadId":id,"running":[],"waiting":false}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let results = store.take_peers(&caller, None)?.0;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].request_id.as_deref(), Some(request.as_str()));
    assert_eq!(results[0].text, "Watching the PR.");

    // The memory agent's reminder waits for its turn to end.
    let mut memory = store.thread(&id)?;
    memory.memory_agent = true;
    store.save_thread(&memory)?;
    running(&mut store, &id)?;
    store.sleep_thread(&id, "2099-06-15T09:00:00-07:00", "File proposals", true)?;
    store.event(&json!({"kind":"tools","threadId":id,"running":["watch"],"waiting":true}))?;
    assert!(
        !store
            .wake_requests_due(FAR)?
            .iter()
            .any(|(_, message)| message.prompt.starts_with("Reminder:"))
    );
    assert!(store.thread(&id)?.reminder.is_some());

    // Nor does a held turn's, or one that retires when it ends.
    for (hold, retire_on_idle) in [("Paused for review", false), ("", true)] {
        let mut thread = store.thread(&id)?;
        thread.memory_agent = false;
        thread.hold = hold.to_owned();
        thread.retire_on_idle = retire_on_idle;
        store.save_thread(&thread)?;
        assert!(
            !store
                .wake_requests_due(FAR)?
                .iter()
                .any(|(_, message)| message.prompt.starts_with("Reminder:")),
            "hold={hold:?} retire_on_idle={retire_on_idle}"
        );
    }
    Ok(())
}

/// A reminder handed to a waiting turn joins it on the decision made at
/// delivery, even if Persist is turned off before the session takes it: the
/// turn's request stays current, so its answer still reaches its caller.
#[test]
fn a_joining_reminder_keeps_its_join_when_persist_is_turned_off_meanwhile() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let caller = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    let request = accept(&mut store, &id, Caller::Thread { thread: caller })?;
    store.event(&json!({"kind":"tools","threadId":id,"running":["watch"],"waiting":true}))?;
    let reminder = store.enqueue_reminder(
        &id,
        crate::message::Notice::Reminder {
            text: "Check the alerts".into(),
        },
    )?;
    let claimed = store
        .claim_queued(&id, Some(&reminder.id))?
        .expect("claimed");
    let thread = store.thread(&id)?;
    assert!(crate::action::mark_joining(&mut store, &thread, &claimed)?);
    store.set_persistent(&id, None)?;
    model_input(&mut store, &id, &reminder.id)?;
    assert_eq!(
        store.thread(&id)?.request_id.as_deref(),
        Some(request.as_str())
    );
    assert!(
        store
            .requests(&id, RequestState::Completed)?
            .iter()
            .any(|completed| completed.id == reminder.id)
    );
    Ok(())
}

/// An approval that lets a turn waiting on tools run again arms its tick
/// afresh; while the approval waits on the user, none is due.
#[test]
fn an_approval_rearms_the_tick_of_a_turn_waiting_on_tools() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    accept(&mut store, &id, Caller::User)?;
    store.event(&json!({"kind":"tools","threadId":id,"running":["command"],"waiting":true}))?;
    assert!(busy_tick(&store.thread(&id)?).is_some());
    store.event(&json!({"kind":"status","threadId":id,"status":"waiting"}))?;
    assert!(busy_tick(&store.thread(&id)?).is_none());
    assert!(store.wake_requests_due(FAR)?.is_empty());
    let approved = DateTime::parse_from_rfc3339(
        &Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    )?
    .with_timezone(&Utc);
    store.event(&json!({"kind":"status","threadId":id,"status":"running"}))?;
    let rearmed = busy_tick(&store.thread(&id)?).expect("tick re-armed on approval");
    assert!(
        DateTime::parse_from_rfc3339(&rearmed)?.with_timezone(&Utc)
            >= approved + chrono::Duration::seconds(TICK.tick_secs as i64)
    );

    // A reply while the tools still run, as a heartbeat's can be, is work:
    // it restarts the interval at the base.
    let mut backed_off = store.thread(&id)?;
    if let Some(persistent) = &mut backed_off.persistent {
        persistent.quiet_ticks = 2;
    }
    store.save_thread(&backed_off)?;
    let spoke = Utc::now();
    assistant_reply(&mut store, &id, "status", "Still building.")?;
    let thread = store.thread(&id)?;
    assert_eq!(
        thread.persistent.as_ref().expect("persistent").quiet_ticks,
        0
    );
    due_after_one_quiet_interval(&mut store, &id, spoke, TICK.tick_secs)?;
    Ok(())
}

/// A busy tick left on a thread that some repair path set idle without a
/// status event does not stand in for its idle tick.
#[test]
fn a_leftover_busy_tick_does_not_keep_an_idle_thread_from_ticking() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    let mut thread = store.thread(&id)?;
    thread.sleep = None;
    if let Some(persistent) = &mut thread.persistent {
        persistent.busy_tick = Some(FAR.to_owned());
    }
    store.save_thread(&thread)?;
    let idle = Utc::now();
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let thread = store.thread(&id)?;
    assert!(thread.armed_tick(), "{thread:?}");
    assert!(thread.persistent.expect("persistent").busy_tick.is_none());
    due_after_one_quiet_interval(&mut store, &id, idle, TICK.tick_secs)?;
    Ok(())
}

/// A tool that finishes while the model answers a joined tick is work: the
/// next wait restarts the interval at the base rather than counting the
/// tick as quiet.
#[test]
fn a_tool_finishing_while_a_joined_tick_is_answered_restarts_the_interval() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(TICK))?;
    accept(&mut store, &id, Caller::User)?;
    let tools = |store: &mut Store, running: &[&str], waiting: bool| {
        store.event(&json!({"kind":"tools","threadId":id,"running":running,"waiting":waiting}))
    };
    let waited = Utc::now();
    tools(&mut store, &["build", "test"], true)?;
    let (_, tick) = due_after_one_quiet_interval(&mut store, &id, waited, TICK.tick_secs)?;
    take(&mut store, &id, &tick.id)?;
    running(&mut store, &id)?;
    tools(&mut store, &["build", "test"], false)?;
    let finished = Utc::now();
    tools(&mut store, &["test"], false)?;
    tools(&mut store, &["test"], true)?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.persistent.expect("persistent").quiet_ticks, 0);
    due_after_one_quiet_interval(&mut store, &id, finished, TICK.tick_secs)?;
    Ok(())
}

/// A delegating thread keeps an earlier reminder's request open while its
/// child works. A peer's request that comes and settles in between has had
/// its answer, so a later quiet reminder turn may still end silently.
#[test]
fn a_settled_peer_request_leaves_a_delegating_thread_free_to_end_quietly() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store)?;
    let peer = create(&mut store)?;
    store.set_persistent(&parent, Some(TICK))?;
    let worker = child(&mut store, &parent)?;
    accept(
        &mut store,
        &worker,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let remind = |store: &mut Store| -> Result<String> {
        store.sleep_thread(&parent, "2099-06-15T09:00:00-07:00", "Sweep", true)?;
        let mut woke = store.wake_requests_due(FAR)?;
        assert_eq!(woke.len(), 1);
        let reminder = woke.remove(0).1;
        assert_eq!(reminder.prompt, "Reminder: Sweep");
        store.claim_queued(&parent, Some(&reminder.id))?;
        model_input(store, &parent, &reminder.id)?;
        running(store, &parent)?;
        Ok(reminder.id)
    };
    running(&mut store, &parent)?;
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    let first = remind(&mut store)?;
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    assert_eq!(store.thread(&parent)?.status, Status::Delegating);
    let open = |store: &Store, request: &str| -> Result<bool> {
        Ok(store
            .requests(&parent, RequestState::Active)?
            .iter()
            .any(|active| active.id == request))
    };
    assert!(open(&store, &first)?);

    let (request, _) = store.enqueue_request(
        &parent,
        "Check the rollout".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread { thread: peer },
        None,
    )?;
    take(&mut store, &parent, &request.id)?;
    running(&mut store, &parent)?;
    assistant_reply(&mut store, &parent, "peer-reply", "The rollout is healthy")?;
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    assert!(!open(&store, &request.id)?);
    assert!(open(&store, &first)?);

    remind(&mut store)?;
    assert!(store.requests_allow_silence(&parent)?);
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
            failures: 0,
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
    assert!(busy_tick(&store.thread(&id)?).is_some());
    // The reminder takes the tick's place.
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
    store.set_persistent(&id, Some(Persistence::new(300)))?;
    let mut intervals = Vec::new();
    for _ in 0..5 {
        running(&mut store, &id)?;
        store.event(&json!({"kind":"status","threadId":id,"status":"failed"}))?;
        let thread = store.thread(&id)?;
        assert_eq!(thread.status, Status::Failed);
        assert!(thread.armed_tick());
        intervals.push(tick_interval(
            &thread.persistent.unwrap(),
            BACKOFF_MAX_MINUTES,
        ));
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
    assert_eq!(tick_interval(&persistent, BACKOFF_MAX_MINUTES), 300);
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
    assert_eq!(tick_interval(&persistent, BACKOFF_MAX_MINUTES), 60);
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
        assert_eq!(
            tick_interval(&thread.persistent.unwrap(), BACKOFF_MAX_MINUTES),
            60,
            "{status}"
        );
        running(&mut store, &id)?;
        store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
        assert_eq!(
            tick_interval(&store.thread(&id)?.persistent.unwrap(), BACKOFF_MAX_MINUTES),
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
        let interval = Duration::from_secs(tick_interval(&persistent, BACKOFF_MAX_MINUTES));
        let delay = tick_delay("vm-ada", "thread", &persistent, BACKOFF_MAX_MINUTES);
        assert_eq!(
            delay,
            tick_delay("vm-ada", "thread", &persistent, BACKOFF_MAX_MINUTES)
        );
        assert!(
            delay >= interval && delay < interval * 2,
            "{failures} failures: {delay:?} for a {interval:?} interval"
        );
    }
    let hourly = Persistence::new(crate::sleep::DEFAULT_TICK_SECS);
    let delays: Vec<Duration> = (0..50)
        .map(|host| {
            tick_delay(
                &format!("host-{host}"),
                "thread",
                &hourly,
                BACKOFF_MAX_MINUTES,
            )
        })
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
        tick_delay("vm-ada", "one", &hourly, BACKOFF_MAX_MINUTES),
        tick_delay("vm-ada", "two", &hourly, BACKOFF_MAX_MINUTES)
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

/// Fires one due tick on `id`, runs `body` during the turn, and settles idle.
fn run_tick(
    store: &mut Store,
    id: &str,
    body: impl FnOnce(&mut Store, &str) -> Result<()>,
) -> Result<()> {
    let woke = store.wake_requests_due(FAR)?;
    assert!(
        woke.iter().any(|(thread, _)| thread.id == id),
        "expected {id} to wake on tick: {woke:?}"
    );
    consume(store, id)?;
    running(store, id)?;
    body(store, id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(())
}

fn status_event(status: Status) -> crate::model::RuntimeEvent {
    serde_json::from_value(json!({"kind": "status", "status": status})).expect("status event")
}

fn tool_call(
    store: &mut Store,
    id: &str,
    call_id: &str,
    name: &str,
    args: serde_json::Value,
) -> Result<()> {
    store.event(&json!({
        "kind": "item",
        "threadId": id,
        "item": {
            "id": call_id,
            "threadId": id,
            "kind": "tool",
            "state": "complete",
            "at": "2026-12-09T00:00:00.000Z",
            "tool": {
                "name": name,
                "arguments": args,
                "output": "ok"
            }
        }
    }))?;
    Ok(())
}

fn assistant_reply(store: &mut Store, id: &str, reply_id: &str, text: &str) -> Result<()> {
    store.event(&json!({
        "kind": "item",
        "threadId": id,
        "item": {
            "id": reply_id,
            "threadId": id,
            "kind": "assistant",
            "state": "complete",
            "at": "2026-12-09T00:00:00.000Z",
            "text": text
        }
    }))?;
    Ok(())
}

#[test]
fn quiet_ticks_back_off_exponentially_up_to_eight_hours() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;

    // Tick 1: completely silent quiet tick -> 1h -> 2h.
    run_tick(&mut store, &id, |_, _| Ok(()))?;
    let p = store.thread(&id)?.persistent.expect("persistent");
    assert_eq!(p.quiet_ticks, 1);
    assert_eq!(
        tick_interval(&p, BACKOFF_MAX_MINUTES),
        2 * DEFAULT_TICK_SECS
    );

    // Tick 2: another zero-tool silent tick -> 2h -> 4h. Notice::Tick reports 120 minutes.
    let woke = store.wake_requests_due(FAR)?;
    assert_eq!(woke.len(), 1);
    assert_eq!(woke[0].0.id, id);
    let queued = store.queued(Some(&id))?;
    assert!(
        queued[0]
            .prompt
            .starts_with("Tick: no event woke you for 120 minutes."),
        "{}",
        queued[0].prompt
    );
    consume(&mut store, &id)?;
    running(&mut store, &id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let p = store.thread(&id)?.persistent.expect("persistent");
    assert_eq!(p.quiet_ticks, 2);
    assert_eq!(
        tick_interval(&p, BACKOFF_MAX_MINUTES),
        4 * DEFAULT_TICK_SECS
    );

    // Tick 3: quiet -> 4h -> 8h cap.
    run_tick(&mut store, &id, |_, _| Ok(()))?;
    let p = store.thread(&id)?.persistent.expect("persistent");
    assert_eq!(p.quiet_ticks, 3);
    assert_eq!(tick_interval(&p, BACKOFF_MAX_MINUTES), BACKOFF_MAX_SECS);

    // Tick 4: stays capped at 8h.
    run_tick(&mut store, &id, |_, _| Ok(()))?;
    let p = store.thread(&id)?.persistent.expect("persistent");
    assert_eq!(p.quiet_ticks, 4);
    assert_eq!(tick_interval(&p, BACKOFF_MAX_MINUTES), BACKOFF_MAX_SECS);

    // Custom interval longer than 8h keeps its configured base interval.
    let slow = Persistence {
        quiet_ticks: 3,
        ..Persistence::new(12 * 3600)
    };
    assert_eq!(tick_interval(&slow, BACKOFF_MAX_MINUTES), 12 * 3600);
    Ok(())
}

#[test]
fn tick_backoff_doubles_any_interval_up_to_its_cap() {
    let quiet = |tick_secs, quiet_ticks, tick_backoff_max_minutes| Persistence {
        quiet_ticks,
        tick_backoff_max_minutes,
        ..Persistence::new(tick_secs)
    };
    assert_eq!(tick_interval(&quiet(60, 3, None), 480), 8 * 60);
    assert_eq!(tick_interval(&quiet(5 * 60, 2, None), 480), 20 * 60);
    assert_eq!(tick_interval(&quiet(3600, 10, None), 480), 8 * 3600);
    assert_eq!(tick_interval(&quiet(3600, 10, None), 120), 2 * 3600);
    assert_eq!(tick_interval(&quiet(3600, 3, None), 0), 3600);
    assert_eq!(tick_interval(&quiet(3600, 3, Some(0)), 480), 3600);
    assert_eq!(tick_interval(&quiet(3600, 3, Some(180)), 480), 3 * 3600);
    assert_eq!(tick_interval(&quiet(3600, 3, Some(24 * 60)), 0), 8 * 3600);
    assert_eq!(tick_interval(&quiet(12 * 3600, 3, None), 480), 12 * 3600);
}

#[test]
fn a_tick_reports_the_interval_it_was_armed_with_across_a_cap_change() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    store.ticks.tick_backoff_max_minutes = 90;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    run_tick(&mut store, &id, |_, _| Ok(()))?;
    run_tick(&mut store, &id, |_, _| Ok(()))?;
    let armed = store.thread(&id)?.sleep.expect("armed");
    assert_eq!(armed.interval_secs, Some(90 * 60));

    store.ticks.tick_backoff_max_minutes = 0;
    let woke = store.wake_requests_due(FAR)?;
    assert_eq!(woke.len(), 1);
    assert!(
        woke[0]
            .1
            .prompt
            .starts_with("Tick: no event woke you for 90 minutes."),
        "{}",
        woke[0].1.prompt
    );
    consume(&mut store, &id)?;
    running(&mut store, &id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let rearmed = store.thread(&id)?.sleep.expect("rearmed");
    assert_eq!(rearmed.interval_secs, Some(DEFAULT_TICK_SECS));
    Ok(())
}

#[test]
fn active_work_and_every_non_tick_wake_reset_quiet_backoff() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let peer = create(&mut store)?;
    store.set_persistent(&id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;

    let drive_quiet = |store: &mut Store| -> Result<()> {
        run_tick(store, &id, |_, _| Ok(()))?;
        run_tick(store, &id, |_, _| Ok(()))?;
        let p = store.thread(&id)?.persistent.expect("persistent");
        assert_eq!(p.quiet_ticks, 2);
        assert_eq!(
            tick_interval(&p, BACKOFF_MAX_MINUTES),
            4 * DEFAULT_TICK_SECS
        );
        Ok(())
    };

    // 1. Active tick with mutating tool calls resets backoff to base interval.
    for (call_id, name, args) in [
        (
            "m-pad",
            "scratchpad",
            json!({"revision": 0, "text": "updated"}),
        ),
        (
            "m-send",
            "warp",
            json!({"op": "send", "thread": peer, "text": "ping"}),
        ),
        ("m-bash", "bash", json!({"command": "echo hi"})),
        ("m-merge", "merge_pr", json!({})),
    ] {
        drive_quiet(&mut store)?;
        run_tick(&mut store, &id, |store, id| {
            tool_call(store, id, call_id, name, args)
        })?;
        let p = store.thread(&id)?.persistent.expect("persistent");
        assert_eq!(
            p.quiet_ticks, 0,
            "mutating tool {name} must reset quiet_ticks"
        );
        assert_eq!(tick_interval(&p, BACKOFF_MAX_MINUTES), DEFAULT_TICK_SECS);
    }

    // 2. User message wakes immediately (clears armed tick) and resets backoff.
    drive_quiet(&mut store)?;
    assert!(store.thread(&id)?.armed_tick());
    accept(&mut store, &id, Caller::User)?;
    assert!(store.thread(&id)?.sleep.is_none());
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert_eq!(store.thread(&id)?.persistent.expect("p").quiet_ticks, 0);

    // 3. Peer event wakes immediately and resets backoff.
    drive_quiet(&mut store)?;
    store.post_peer(&id, &peer, None, PeerKind::Message, "Heads up")?;
    let woke = crate::agent::prepare_peer_wake(&store, &id)?.expect("peer wakes");
    assert_eq!(woke.status, Status::Running);
    store.take_peers(&id, None)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert_eq!(store.thread(&id)?.persistent.expect("p").quiet_ticks, 0);

    // 4. Watch digest wakes immediately and resets backoff.
    drive_quiet(&mut store)?;
    store.post_peer(&id, &peer, None, PeerKind::Watch, "Worker settled")?;
    let woke = crate::agent::prepare_peer_wake(&store, &id)?.expect("watch wakes");
    assert_eq!(woke.status, Status::Running);
    store.take_peers(&id, None)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert_eq!(store.thread(&id)?.persistent.expect("p").quiet_ticks, 0);

    // 5. Dated reminder (`sleep_thread`) wakes and resets backoff.
    drive_quiet(&mut store)?;
    store.sleep_thread(&id, "2099-06-15T09:00:00-07:00", "Check deploy", false)?;
    let woke = store.wake_requests_due(FAR)?;
    assert_eq!(woke.len(), 1);
    assert_eq!(woke[0].0.id, id);
    consume(&mut store, &id)?;
    running(&mut store, &id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert_eq!(store.thread(&id)?.persistent.expect("p").quiet_ticks, 0);

    // 6. Answered question wakes immediately and resets backoff.
    drive_quiet(&mut store)?;
    let question = store.ask_question(&id, json!({"questions":[{"question":"Ship now?"}]}))?;
    let qid = question.request.expect("request").questions[0].id.clone();
    let answers = serde_json::from_value(json!({qid: {"selected": [], "text": "Yes"}}))?;
    store.answer_question(&id, &question.id, answers)?;
    let woke = crate::agent::prepare_peer_wake(&store, &id)?.expect("answer wakes");
    assert_eq!(woke.status, Status::Running);
    store.take_answers(&id, &Default::default())?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert_eq!(store.thread(&id)?.persistent.expect("p").quiet_ticks, 0);
    Ok(())
}

#[test]
fn only_zero_tool_ticks_back_off_and_short_tick_minutes_back_off_too() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;

    // Every tool call — including read-only pollers (`pr_status`, `read_file`,
    // `web_search`, `state`, `worktrees`, `warp list`) — must reset backoff so
    // active polling threads are never put into an 8h sleep.
    for (call_id, name, args) in [
        ("ro-pr", "pr_status", json!({})),
        ("ro-file", "read_file", json!({"path": "README.md"})),
        ("ro-web", "web_search", json!({"query": "status"})),
        ("ro-state", "state", json!({"filter": {"needsHuman": true}})),
        ("ro-wt", "worktrees", json!({})),
        ("ro-warp", "warp", json!({"op": "list"})),
    ] {
        run_tick(&mut store, &id, |_, _| Ok(()))?;
        run_tick(&mut store, &id, |_, _| Ok(()))?;
        let backed_off = store.thread(&id)?.persistent.expect("persistent");
        assert_eq!(backed_off.quiet_ticks, 2);
        assert_eq!(
            tick_interval(&backed_off, BACKOFF_MAX_MINUTES),
            4 * DEFAULT_TICK_SECS
        );

        run_tick(&mut store, &id, |store, id| {
            tool_call(store, id, call_id, name, args)
        })?;
        let p = store.thread(&id)?.persistent.expect("persistent");
        assert_eq!(
            p.quiet_ticks, 0,
            "tool call {name} must reset quiet_ticks instead of backing off"
        );
        assert_eq!(tick_interval(&p, BACKOFF_MAX_MINUTES), DEFAULT_TICK_SECS);
    }

    // Short intervals back off too, up to the cap, like any other.
    let short_id = create(&mut store)?;
    store.set_persistent(&short_id, Some(Persistence::new(5 * 60)))?;
    for (tick, expected) in [10 * 60, 20 * 60, 40 * 60].into_iter().enumerate() {
        run_tick(&mut store, &short_id, |_, _| Ok(()))?;
        let p = store.thread(&short_id)?.persistent.expect("persistent");
        assert_eq!(p.quiet_ticks, tick as u32 + 1);
        assert_eq!(tick_interval(&p, BACKOFF_MAX_MINUTES), expected);
    }
    Ok(())
}

#[test]
fn silent_quiet_tick_backs_off_without_watch_digest_while_text_reply_stays_active() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cos = create(&mut store)?;
    let janitor = create(&mut store)?;
    store.set_persistent(&cos, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    store.set_persistent(&janitor, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    store.subscribe(&cos, crate::delegation::WatchScope::Thread, Some(&janitor))?;

    // Zero-tool silent tick on Janitor (with NO assistant item) backs off and
    // emits NO `Settled::Replied` watch digest to wake CoS.
    run_tick(&mut store, &janitor, |_, _| Ok(()))?;
    let idle_event = status_event(Status::Idle);
    let digests = store.watch_event(&janitor, Status::Running, &idle_event)?;
    assert!(
        digests.is_empty(),
        "silent quiet tick must not wake watchers: {digests:?}"
    );
    assert!(!store.has_pending_peers(&cos)?);
    assert_eq!(
        store.thread(&janitor)?.persistent.expect("p").quiet_ticks,
        1
    );

    // An empty or whitespace-only assistant completion with no tools must
    // ALSO back off and NOT wake watchers with `Settled::Replied`.
    run_tick(&mut store, &janitor, |store, id| {
        assistant_reply(store, id, "j-empty-reply", "   \n\t ")
    })?;
    let digests = store.watch_event(&janitor, Status::Running, &idle_event)?;
    assert!(
        digests.is_empty(),
        "whitespace-only assistant item must not wake watchers: {digests:?}"
    );
    assert!(!store.has_pending_peers(&cos)?);
    assert_eq!(
        store.thread(&janitor)?.persistent.expect("p").quiet_ticks,
        2
    );

    // Silent read-only poller tick (`worktrees` with no reply text) still emits
    // NO false `Settled::Replied` watch digest, but resets backoff so active
    // pollers stay at `tick_secs`.
    run_tick(&mut store, &janitor, |store, id| {
        tool_call(store, id, "j-ro", "worktrees", json!({}))
    })?;
    let digests = store.watch_event(&janitor, Status::Running, &idle_event)?;
    assert!(
        digests.is_empty(),
        "silent tool-only tick must not emit Settled::Replied: {digests:?}"
    );
    assert!(!store.has_pending_peers(&cos)?);
    assert_eq!(
        store.thread(&janitor)?.persistent.expect("p").quiet_ticks,
        0
    );

    // Tick that emits a real text reply after a read-only check (e.g., Captain
    // reporting a failed PR from `pr_status`) is active: resets backoff AND
    // delivers `Settled::Replied` to CoS so nothing is silently lost.
    run_tick(&mut store, &janitor, |store, id| {
        tool_call(store, id, "j-pr", "pr_status", json!({}))?;
        assistant_reply(store, id, "j-report", "PR #42 CI failed on lint.")
    })?;
    let digests = store.watch_event(&janitor, Status::Running, &idle_event)?;
    assert_eq!(digests.len(), 1, "replying tick must notify watcher");
    assert_eq!(digests[0].0, cos);
    assert!(store.has_pending_peers(&cos)?);
    assert_eq!(
        store.thread(&janitor)?.persistent.expect("p").quiet_ticks,
        0
    );

    // Active tick on Janitor (runs a mutating tool) also resets backoff & notifies.
    run_tick(&mut store, &janitor, |store, id| {
        tool_call(
            store,
            id,
            "j-act",
            "bash",
            json!({"command": "git worktree prune"}),
        )?;
        assistant_reply(store, id, "j-act-reply", "Pruned stale worktree.")
    })?;
    let digests = store.watch_event(&janitor, Status::Running, &idle_event)?;
    assert_eq!(digests.len(), 1, "active tick must still notify watcher");
    assert_eq!(
        store.thread(&janitor)?.persistent.expect("p").quiet_ticks,
        0
    );
    Ok(())
}

#[test]
fn quota_exhausted_cools_down_until_reset_at_with_cap_and_no_watch_storm() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cos = create(&mut store)?;
    let worker = create(&mut store)?;
    store.set_persistent(&cos, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    store.set_persistent(&worker, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    store.subscribe(&cos, crate::delegation::WatchScope::Thread, Some(&worker))?;

    let fail_with = |store: &mut Store, id: &str, err_id: &str, text: &str| -> Result<()> {
        running(store, id)?;
        store.event(&json!({
            "kind": "item",
            "threadId": id,
            "item": {
                "id": err_id,
                "threadId": id,
                "kind": "error",
                "at": "2026-12-09T00:00:00.000Z",
                "text": text
            }
        }))?;
        store.event(&json!({"kind":"status","threadId":id,"status":"failed"}))?;
        Ok(())
    };

    // 1. First quota exhaustion with explicit `reset_at` 3h ahead: arms past
    //    `reset_at`, emits ONE `Settled::Failed` watch digest so CoS learns
    //    the worker is stalled, and suppresses subsequent repeat failure storms.
    let reset_rfc = (Utc::now() + chrono::Duration::hours(3))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let detail = format!(
        "5h trial limit reached.\n\n/v1/responses: HTTP 429: {{\"error\":{{\"code\":\"quota_exhausted\",\"type\":\"insufficient_quota\",\"reset_at\":\"{reset_rfc}\"}}}}"
    );
    fail_with(&mut store, &worker, "e1", &detail)?;
    let failed_event = status_event(Status::Failed);
    assert_eq!(
        store
            .watch_event(&worker, Status::Running, &failed_event)?
            .len(),
        1,
        "first quota failure must inform watcher once"
    );
    let t = store.thread(&worker)?;
    let sleep = t.sleep.clone().expect("armed cooldown tick");
    assert!(sleep.tick);
    let until = DateTime::parse_from_rfc3339(&sleep.until)?.with_timezone(&Utc);
    let reset = DateTime::parse_from_rfc3339(&reset_rfc)?.with_timezone(&Utc);
    let jitter = phase(&store.host, &worker, Duration::from_secs(10 * 60));
    assert_eq!(
        until,
        reset + chrono::Duration::from_std(jitter)?,
        "cooldown must target reset_at + phase"
    );
    assert!(t.persistent.as_ref().expect("p").retry_after.is_some());

    // When the quota cooldown tick wakes after ~3h, `Notice::Tick` reports
    // actual elapsed minutes (~180-191m), not the 60m base interval.
    let wake_at =
        (until + chrono::Duration::seconds(1)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let woke = store.wake_requests_due(&wake_at)?;
    let (_, worker_msg) = woke
        .iter()
        .find(|(thread, _)| thread.id == worker)
        .expect("worker cooldown tick woke");
    let Some(crate::message::Message::Notice {
        notice: crate::message::Notice::Tick { minutes },
    }) = worker_msg.message
    else {
        panic!("expected Notice::Tick, got {:?}", worker_msg.message);
    };
    assert!(
        (180..=192).contains(&minutes),
        "post-cooldown tick must report ~3h elapsed cooldown minutes, got {minutes}"
    );
    consume(&mut store, &worker)?;

    // Second repeat quota failure (streamed `stream_failure` format!) stays in
    // cooldown AND suppresses repeat `Settled::Failed` watch storms.
    let streamed_detail = format!(
        "no credit\n\nstream error: {{\"error\":{{\"code\":\"insufficient_quota\",\"message\":\"no credit\",\"reset_at\":\"{reset_rfc}\"}}}}"
    );
    fail_with(&mut store, &worker, "e1b", &streamed_detail)?;
    assert!(
        store
            .watch_event(&worker, Status::Running, &failed_event)?
            .is_empty(),
        "repeat persistent quota failures must suppress watch storms"
    );
    assert!(
        store
            .thread(&worker)?
            .persistent
            .as_ref()
            .expect("p")
            .retry_after
            .is_some(),
        "streamed quota failure must trigger quota cooldown"
    );

    // 2. Switching models clears quota cooldown immediately and re-arms a
    //    quick retry tick (`1m + phase`) instead of waiting hours for the old
    //    provider's reset window.
    let before_switch = Utc::now();
    store.patch(json!({"id": worker, "model": "anthropic/claude-sonnet-4-6"}))?;
    let switched = store.thread(&worker)?;
    let p = switched.persistent.as_ref().expect("p");
    assert!(p.retry_after.is_none());
    assert_eq!(p.failures, 1);
    assert_eq!(p.quiet_ticks, 0);
    let switched_until =
        DateTime::parse_from_rfc3339(&switched.sleep.expect("rearmed").until)?.with_timezone(&Utc);
    assert!(
        switched_until < before_switch + chrono::Duration::minutes(12),
        "model switch must leave the 3h quota cooldown for a quick retry: {switched_until}"
    );

    // 3. Past `reset_at` (already renewed or slight clock skew) falls back to
    //    normal short retry instead of waiting 8 hours.
    let past_reset = (Utc::now() - chrono::Duration::seconds(30))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let past_detail =
        format!("{{\"error\":{{\"code\":\"quota_exhausted\",\"reset_at\":\"{past_reset}\"}}}}");
    let now = Utc::now();
    fail_with(&mut store, &worker, "e1c", &past_detail)?;
    let t = store.thread(&worker)?;
    assert!(
        t.persistent.as_ref().expect("p").retry_after.is_none(),
        "past reset_at must not trigger 8h cooldown"
    );
    let until = DateTime::parse_from_rfc3339(&t.sleep.expect("sleep").until)?.with_timezone(&Utc);
    assert!(
        until < now + chrono::Duration::minutes(20),
        "past reset_at must retry quickly, got {until}"
    );

    // 4. Absurd `reset_at` (year 2099) is clamped at MAX_QUOTA_COOLDOWN_SECS (7d).
    let now = Utc::now();
    let absurd = "{\"error\":{\"code\":\"quota_exhausted\",\"reset_at\":\"2099-01-01T00:00:00Z\"}}";
    fail_with(&mut store, &worker, "e2", absurd)?;
    let t = store.thread(&worker)?;
    let until = DateTime::parse_from_rfc3339(&t.sleep.expect("sleep").until)?.with_timezone(&Utc);
    assert!(
        until
            <= now
                + chrono::Duration::seconds(MAX_QUOTA_COOLDOWN_SECS as i64)
                + chrono::Duration::minutes(11),
        "absurd reset_at must be capped at 7d + phase: {until}"
    );

    // 5. Missing `reset_at` uses the 8h cooldown floor instead of 1m retry loop.
    let now = Utc::now();
    let missing = "{\"error\":{\"code\":\"insufficient_quota\",\"message\":\"Limit reached\"}}";
    fail_with(&mut store, &worker, "e3", missing)?;
    let t = store.thread(&worker)?;
    let until = DateTime::parse_from_rfc3339(&t.sleep.expect("sleep").until)?.with_timezone(&Utc);
    assert!(
        until >= now + chrono::Duration::seconds(MIN_QUOTA_COOLDOWN_SECS as i64 - 5),
        "missing reset_at must wait at least 8h: {until}"
    );

    // 6. `retry_after_seconds` works when `reset_at` is omitted.
    let now = Utc::now();
    let retry_secs = "{\"error\":{\"code\":\"quota_exhausted\",\"retry_after_seconds\":7200}}";
    fail_with(&mut store, &worker, "e4", retry_secs)?;
    let t = store.thread(&worker)?;
    let until = DateTime::parse_from_rfc3339(&t.sleep.expect("sleep").until)?.with_timezone(&Utc);
    assert!(
        until >= now + chrono::Duration::seconds(7195)
            && until <= now + chrono::Duration::seconds(7200 + 610),
        "retry_after_seconds=7200 must schedule ~2h + phase: {until}"
    );

    // 6b. ChatGPT `usage_limit_reached` with Unix-seconds `resets_at` 10m ahead
    //     honors the 10-minute reset instead of falling back to an 8h floor.
    let chatgpt_reset = Utc::now() + chrono::Duration::minutes(10);
    let chatgpt_detail = format!(
        "Usage limit reached.\n\n/v1/responses: HTTP 429: {{\"error\":{{\"type\":\"usage_limit_reached\",\"resets_at\":{}}}}}",
        chatgpt_reset.timestamp()
    );
    fail_with(&mut store, &worker, "e4b", &chatgpt_detail)?;
    let t = store.thread(&worker)?;
    let until = DateTime::parse_from_rfc3339(&t.sleep.expect("sleep").until)?.with_timezone(&Utc);
    assert!(
        until >= chatgpt_reset - chrono::Duration::seconds(1)
            && until
                <= chatgpt_reset
                    + chrono::Duration::from_std(jitter)?
                    + chrono::Duration::seconds(5),
        "ChatGPT Unix-seconds resets_at (10m) must not fall back to 8h: {until} vs {chatgpt_reset}"
    );

    // 7. Transient non-quota error still uses 1m backoff AND fires Failed watch digest.
    let transient = create(&mut store)?;
    store.set_persistent(&transient, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    store.subscribe(
        &cos,
        crate::delegation::WatchScope::Thread,
        Some(&transient),
    )?;
    let now = Utc::now();
    fail_with(&mut store, &transient, "e5", "HTTP 502: bad gateway")?;
    let t = store.thread(&transient)?;
    assert!(t.persistent.as_ref().expect("p").retry_after.is_none());
    let until = DateTime::parse_from_rfc3339(&t.sleep.expect("sleep").until)?.with_timezone(&Utc);
    assert!(
        until < now + chrono::Duration::minutes(12),
        "transient failure keeps 1m + phase backoff: {until}"
    );
    let failed_transient = status_event(Status::Failed);
    assert_eq!(
        store
            .watch_event(&transient, Status::Running, &failed_transient)?
            .len(),
        1
    );

    // 8. A transient failure followed by a FIRST quota failure still notifies
    //    the watcher once (even though `failures == 2`), and only a repeat
    //    quota failure within the same failure streak is suppressed.
    fail_with(&mut store, &transient, "e6", &detail)?;
    assert_eq!(
        store
            .thread(&transient)?
            .persistent
            .as_ref()
            .expect("p")
            .failures,
        2
    );
    assert_eq!(
        store
            .watch_event(&transient, Status::Running, &failed_transient)?
            .len(),
        1,
        "first quota failure after an unrelated transient error must notify watcher"
    );
    fail_with(&mut store, &transient, "e7", &detail)?;
    assert!(
        store
            .watch_event(&transient, Status::Running, &failed_transient)?
            .is_empty(),
        "second consecutive quota failure in the same streak must be suppressed"
    );
    Ok(())
}

#[test]
fn mixed_version_persistence_fields_round_trip_cleanly() -> Result<()> {
    // New daemon reading an old store entry starts at the base interval and
    // omits new fields when at default values.
    let old_json = json!({"tickSecs": 3600});
    let parsed: Persistence = serde_json::from_value(old_json.clone())?;
    assert_eq!(parsed.quiet_ticks, 0);
    assert_eq!(parsed.retry_after, None);
    assert_eq!(tick_interval(&parsed, BACKOFF_MAX_MINUTES), 3600);
    assert_eq!(serde_json::to_value(&parsed)?, old_json);

    // Old daemon struct (without `quietTicks` or `retryAfter`) ignores the
    // new fields cleanly without failing deserialization.
    #[derive(serde::Deserialize, Debug, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct LegacyPersistence {
        tick_secs: u64,
        #[serde(default)]
        failures: u32,
    }
    let new_value = serde_json::to_value(Persistence {
        tick_secs: 3600,
        failures: 1,
        quiet_ticks: 3,
        tick_backoff_max_minutes: Some(120),
        retry_after: Some("2026-12-10T05:00:00.000Z".into()),
        last_failure: None,
        busy_tick: Some("2026-12-10T06:00:00.000Z".into()),
    })?;
    let legacy: LegacyPersistence = serde_json::from_value(new_value)?;
    assert_eq!(
        legacy,
        LegacyPersistence {
            tick_secs: 3600,
            failures: 1,
        }
    );

    // Rollback scheduling: a thread armed with quiet backoff or quota cooldown
    // stores a standard `ThreadSleep { tick: true, until }` that an older
    // daemon honors directly on downgrade without corrupting the thread row.
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    run_tick(&mut store, &id, |_, _| Ok(()))?;
    let armed = store.thread(&id)?;
    let sleep = armed.sleep.as_ref().expect("backed-off tick armed");
    assert!(sleep.tick && !sleep.pending);
    assert!(DateTime::parse_from_rfc3339(&sleep.until).is_ok());
    let raw_thread = serde_json::to_value(&armed)?;
    let decoded_legacy: LegacyPersistence =
        serde_json::from_value(raw_thread["persistent"].clone())?;
    assert_eq!(decoded_legacy.tick_secs, DEFAULT_TICK_SECS);
    assert_eq!(decoded_legacy.failures, 0);
    Ok(())
}

#[test]
fn state_exposes_next_tick_at_for_armed_persistent_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cos = create(&mut store)?;
    store.set_delegate(&cos, true)?;
    let armed = store.set_persistent(&cos, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    let expected = armed.sleep.expect("armed tick").until;
    let state = store.state(&cos, Default::default())?;
    let entry = state["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .find(|t| t["id"] == cos)
        .expect("cos entry");
    assert_eq!(entry["nextTickAt"], expected);
    assert!(entry.get("sleep").is_none());
    Ok(())
}

#[test]
fn e2e_overnight_multi_thread_cos_wake_count_before_and_after() -> Result<()> {
    // End-to-end 8-hour quiet-night simulation of a 3-thread CoS setup
    // (Chief of Staff watching Staff warp containing Janitor + Captain):
    // Before PR 1 (flat 60m ticks + watch cascade): 3*8 = 24 ticks + 16
    //   watch-cascade wakes on CoS = 40 LLM wakes/8h.
    // After PR 1 (60m -> 2h -> 4h -> 8h backoff + quiet watch suppression):
    //   each thread wakes at +1h, +3h, +7h = 3 ticks each, 0 watch cascades
    //   = 9 LLM wakes/8h (-77.5% wakes), and morning human message resets
    //   backoff to 60m immediately.
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = store.create_warp("Staff")?;
    let cos = create(&mut store)?;
    let janitor = create(&mut store)?;
    let captain = create(&mut store)?;
    for id in [&cos, &janitor, &captain] {
        store.assign_warp(id, Some(&staff.id))?;
        store.set_persistent(id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    }
    store.subscribe(&cos, crate::delegation::WatchScope::Warp, Some(&staff.id))?;

    // Pin every thread's initial armed tick to t = 0 + 60m to make the 8h
    // simulated clock deterministic (phase jitter is tested separately).
    let start = DateTime::parse_from_rfc3339("2026-12-09T23:00:00.000Z")?.with_timezone(&Utc);
    let initial_due = (start + chrono::Duration::seconds(DEFAULT_TICK_SECS as i64))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    for id in [&cos, &janitor, &captain] {
        let mut t = store.thread(id)?;
        t.sleep.as_mut().expect("armed").until = initial_due.clone();
        store.save_thread(&t)?;
    }

    let mut total_ticks = 0usize;
    let mut watch_cascade_wakes = 0usize;
    let end = start + chrono::Duration::hours(8);
    let mut now = start;
    while now < end {
        now += chrono::Duration::minutes(15);
        let now_rfc = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let woke = store.wake_requests_due(&now_rfc)?;
        for (thread, _) in woke {
            let id = &thread.id;
            consume(&mut store, id)?;
            running(&mut store, id)?;
            store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
            total_ticks += 1;
            let idle_event = status_event(Status::Idle);
            let digests = store.watch_event(id, Status::Running, &idle_event)?;
            watch_cascade_wakes += digests.len();
            // Re-pin armed tick relative to simulated clock `now` using the
            // real `tick_interval` computed by `Store`.
            let mut t = store.thread(id)?;
            let interval =
                tick_interval(t.persistent.as_ref().expect("p"), BACKOFF_MAX_MINUTES) as i64;
            t.sleep.as_mut().expect("rearmed").until = (now + chrono::Duration::seconds(interval))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            store.save_thread(&t)?;
        }
    }

    assert_eq!(
        total_ticks, 9,
        "3 threads * 3 backed-off ticks (+1h, +3h, +7h) in 8h"
    );
    assert_eq!(
        watch_cascade_wakes, 0,
        "quiet ticks must trigger 0 watch-cascade wakes"
    );
    for id in [&cos, &janitor, &captain] {
        let p = store.thread(id)?.persistent.expect("p");
        assert_eq!(p.quiet_ticks, 3);
        assert_eq!(tick_interval(&p, BACKOFF_MAX_MINUTES), BACKOFF_MAX_SECS);
    }

    // Morning human message wakes CoS immediately and resets backoff to 60m.
    accept(&mut store, &cos, Caller::User)?;
    store.event(&json!({"kind":"status","threadId":cos,"status":"idle"}))?;
    let morning = store.thread(&cos)?.persistent.expect("p");
    assert_eq!(morning.quiet_ticks, 0);
    assert_eq!(
        tick_interval(&morning, BACKOFF_MAX_MINUTES),
        DEFAULT_TICK_SECS
    );
    Ok(())
}

#[test]
fn harness_allows_silent_notices_but_requires_answers_to_work_requests() -> Result<()> {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use parking_lot::Mutex;
    use river_pilot_harness::{
        Event, History, Input, Item, ResponsesClient, Settings, Status as HarnessStatus, Usage,
        ops::LocalExecutor,
        responses::{Completion, EventSink, Request},
        tools::BoxFuture,
    };
    use tokio::sync::mpsc;

    struct ScriptedClient {
        replies: Mutex<VecDeque<Vec<Item>>>,
        calls: AtomicUsize,
    }

    impl ResponsesClient for ScriptedClient {
        fn stream<'a>(
            &'a self,
            _request: &'a Request,
            _events: EventSink,
        ) -> BoxFuture<'a, Result<Completion>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Completion {
                    items: self.replies.lock().pop_front().unwrap_or_default(),
                    usage: Usage::default(),
                    response_id: Uuid::new_v4().to_string(),
                    truncated: false,
                    paused: false,
                    account: None,
                })
            })
        }
    }

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    drop(store);

    let (core, runtime) = reopen(root.path())?;
    let peer = create(&mut core.state.store.lock())?;
    let start_tick = || -> Result<_> {
        let mut store = core.state.store.lock();
        let mut woke = store.wake_requests_due(FAR)?;
        assert_eq!(woke.len(), 1);
        consume(&mut store, &id)?;
        running(&mut store, &id)?;
        assert!(store.requests_allow_silence(&id)?);
        Ok(woke.pop().unwrap().1)
    };
    let tick = start_tick()?;
    let thread = core.state.store.lock().thread(&id)?;
    let host = crate::agent::test_river_pilot_host(&core, &thread);
    let assistant = |text: &str| -> Item {
        serde_json::from_value(json!({
            "type": "message", "id": Uuid::new_v4().to_string(), "role": "assistant",
            "content": [{"type": "output_text", "text": text}]
        }))
        .unwrap()
    };
    let client = Arc::new(ScriptedClient {
        replies: Mutex::new(VecDeque::new()),
        calls: AtomicUsize::new(0),
    });
    let executor = Arc::new(LocalExecutor::new(
        root.path().join("captures"),
        Vec::new(),
        Vec::new(),
    ));

    runtime.block_on(async {
        let (events_tx, mut events_rx) = mpsc::channel(64);
        let handle = river_pilot_harness::spawn(
            Settings {
                thread_id: id.clone(),
                cwd: root.path().to_path_buf(),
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
                grace: Duration::from_millis(10),
                wake_during_grace: false,
                sampling_steer: river_pilot_harness::SamplingSteer::Splice,
                slurp: Duration::from_millis(10),
                heartbeat: Duration::from_secs(600),
                optional_skills: Vec::new(),
                web_search: None,
                read_only: false,
                release_after: None,
            },
            History::default(),
            client.clone(),
            host,
            executor,
            events_tx,
        );

        let user = |id, text| Input::User {
            id: Some(id),
            text,
            attachments: Vec::new(),
            skills: Vec::new(),
            fold_if_silent: false,
        };
        let mut turn = async |input, mut update: Option<PeerKind>| {
            handle.send(input).await.unwrap();
            let mut replied = false;
            loop {
                match events_rx.recv().await.expect("turn ended without status") {
                    Event::Persist { item, receipt, .. } => {
                        // Deliver the digest after the model sampled but before the
                        // coordinator checks for more work. It must take one more call.
                        if item.assistant_text().is_some()
                            && let Some(kind) = update.take()
                        {
                            core.state.store.lock().post_peer(
                                &id,
                                &peer,
                                None,
                                kind,
                                "Worker settled",
                            )?;
                        }
                        receipt.send(Ok(())).unwrap();
                    }
                    Event::Held { receipt, .. } => receipt.send(Ok(())).unwrap(),
                    Event::Reply { .. } => replied = true,
                    Event::Status(status) if status != HarnessStatus::Running => {
                        assert!(update.is_none());
                        assert!(!core.state.store.lock().has_pending_peers(&id)?);
                        return Ok::<_, anyhow::Error>((
                            status,
                            client.calls.swap(0, Ordering::SeqCst),
                            replied,
                        ));
                    }
                    _ => {}
                }
            }
        };
        let settle = |status: Status| -> Result<_> {
            let mut store = core.state.store.lock();
            store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
            Ok(store.thread(&id)?.persistent.unwrap().quiet_ticks)
        };

        let silent = (HarnessStatus::Idle, 1, false);
        assert_eq!(turn(user(tick.id, tick.prompt), None).await?, silent);
        assert_eq!(settle(Status::Idle)?, 1);

        // A watch digest resets backoff but requires no reply, even without a phase.
        let tick = start_tick()?;
        client
            .replies
            .lock()
            .extend([vec![assistant("\n")], vec![assistant("")]]);
        assert_eq!(
            turn(user(tick.id, tick.prompt), Some(PeerKind::Watch)).await?,
            (HarnessStatus::Idle, 2, false)
        );
        assert_eq!(settle(Status::Idle)?, 0);

        let restart = {
            let mut store = core.state.store.lock();
            let notice = crate::message::Notice::Restart {
                text: "Restarted".into(),
            };
            let msg = store.enqueue_reminder(&id, notice)?;
            consume(&mut store, &id)?;
            running(&mut store, &id)?;
            msg
        };
        assert_eq!(turn(user(restart.id, restart.prompt), None).await?, silent);
        assert_eq!(settle(Status::Idle)?, 0);

        // A delegating thread's own reminder, which takes its tick's place,
        // may end as quietly as a tick.
        let mut worker = {
            let mut store = core.state.store.lock();
            let worker = create(&mut store)?;
            let mut worker = store.thread(&worker)?;
            worker.parent = Some(id.clone());
            worker.delegation = Some(crate::model::Delegation::Working);
            store.save_thread(&worker)?;
            running(&mut store, &id)?;
            store.sleep_thread(&id, "2099-06-15T09:00:00-07:00", "Sweep", true)?;
            store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
            assert_eq!(store.thread(&id)?.status, Status::Delegating);
            assert!(busy_tick(&store.thread(&id)?).is_some());
            worker
        };
        let reminder = {
            let mut store = core.state.store.lock();
            let mut woke = store.wake_requests_due(FAR)?;
            assert_eq!(woke.len(), 1);
            let message = woke.pop().unwrap().1;
            // The reminder steers into the delegating thread, as the agent
            // delivers it.
            store.claim_queued(&id, Some(&message.id))?;
            store.event(&json!({"kind":"modelItem","threadId":id,"item":{
                "type":"message","id":message.id,"role":"user","content":[]
            }}))?;
            running(&mut store, &id)?;
            assert!(store.requests_allow_silence(&id)?);
            // The memory agent's asks borrow the reminder notice and need
            // an answer even if the user made it persistent.
            let mut thread = store.thread(&id)?;
            thread.memory_agent = true;
            store.save_thread(&thread)?;
            assert!(!store.requests_allow_silence(&id)?);
            thread.memory_agent = false;
            store.save_thread(&thread)?;
            message
        };
        assert_eq!(
            turn(user(reminder.id, reminder.prompt), None).await?,
            silent
        );
        assert_eq!(settle(Status::Idle)?, 0);
        {
            let store = core.state.store.lock();
            let thread = store.thread(&id)?;
            assert_eq!(thread.status, Status::Delegating);
            assert!(!thread.queue_paused);
            worker.delegation = Some(crate::model::Delegation::Finished);
            store.save_thread(&worker)?;
        }
        assert_eq!(settle(Status::Idle)?, 0);
        assert!(
            core.state
                .store
                .lock()
                .requests(&id, RequestState::Active)?
                .is_empty()
        );

        // A request can stay open across sessions. On a peer wake, only the
        // store knows that the previous session already gave its final reply.
        for caller in [
            Caller::User,
            Caller::Thread {
                thread: peer.clone(),
            },
        ] {
            {
                let mut store = core.state.store.lock();
                let request = accept(&mut store, &id, caller)?;
                let reply = Uuid::new_v4().to_string();
                store.event(&json!({"kind":"item","threadId":id,"item":{
                    "id":reply,"threadId":id,"kind":"assistant","state":"complete","text":"Ready"
                }}))?;
                assert!(!store.requests_allow_silence(&id)?);
                store.event(
                    &json!({"kind":"reply","threadId":id,"inputId":request,"itemId":reply}),
                )?;
                store.post_peer(&id, &peer, None, PeerKind::Message, "Worker settled")?;
            }
            assert_eq!(turn(Input::PeerWake, None).await?, silent);
            assert_eq!(settle(Status::Idle)?, 0);
        }

        // An empty human response still gets one reminder and can recover.
        let human = accept(&mut core.state.store.lock(), &id, Caller::User)?;
        client
            .replies
            .lock()
            .extend([vec![], vec![assistant("All clear.")]]);
        assert_eq!(
            turn(user(human, "Do work".into()), None).await?,
            (HarnessStatus::Idle, 2, true)
        );
        assert_eq!(settle(Status::Idle)?, 0);

        // Repeated empty completions fail both a real human turn and a thread
        // request that joined an otherwise silent tick.
        for caller in [
            Caller::User,
            Caller::Thread {
                thread: peer.clone(),
            },
        ] {
            if matches!(caller, Caller::Thread { .. }) {
                start_tick()?;
            }
            let request = accept(&mut core.state.store.lock(), &id, caller)?;
            assert!(!core.state.store.lock().requests_allow_silence(&id)?);
            assert_eq!(
                turn(user(request, "Do work".into()), None).await?,
                (HarnessStatus::Failed, 2, false)
            );
            settle(Status::Failed)?;
        }

        // A reminder on a thread that is not persistent still needs an answer.
        let reminder = {
            let mut store = core.state.store.lock();
            store.set_persistent(&id, None)?;
            let message = store.enqueue_reminder(
                &id,
                crate::message::Notice::Reminder {
                    text: "Check the rollout".into(),
                },
            )?;
            consume(&mut store, &id)?;
            running(&mut store, &id)?;
            assert!(!store.requests_allow_silence(&id)?);
            message
        };
        assert_eq!(
            turn(user(reminder.id, reminder.prompt), None).await?,
            (HarnessStatus::Failed, 2, false)
        );
        Ok::<_, anyhow::Error>(())
    })?;
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn explicit_resume_and_resume_all_clear_quota_cooldown_through_action_path() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let direct_id = create(&mut store)?;
    let stop_all_id = create(&mut store)?;
    store.set_persistent(&direct_id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    store.set_persistent(&stop_all_id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;

    let reset = Utc::now() + chrono::Duration::hours(4);
    let reset_rfc = reset.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let detail = format!(
        "5h trial limit reached.\n\n/v1/responses: HTTP 429: {{\"error\":{{\"code\":\"quota_exhausted\",\"reset_at\":\"{reset_rfc}\"}}}}"
    );
    for (id, err_id) in [(&direct_id, "qe-direct"), (&stop_all_id, "qe-stopall")] {
        running(&mut store, id)?;
        store.event(&json!({
            "kind": "item",
            "threadId": id,
            "item": {
                "id": err_id,
                "threadId": id,
                "kind": "error",
                "at": "2026-12-09T00:00:00.000Z",
                "text": detail
            }
        }))?;
        store.event(&json!({"kind":"status","threadId":id,"status":"failed"}))?;
        let t = store.thread(id)?;
        assert!(t.persistent.as_ref().expect("p").retry_after.is_some());
        assert!(t.armed_tick());
    }
    drop(store);

    let (core, runtime) = reopen(root.path())?;
    let before_resume = Utc::now();

    // 1. Direct `Action::Resume` on a quota-exhausted thread clears cooldown
    //    and queues an immediate recovery request instead of rejecting the
    //    armed sleep.
    let direct_res = runtime.block_on(crate::action::dispatch(
        &core,
        Actor::User,
        Action::Resume {
            id: direct_id.clone(),
            request: Uuid::new_v4().to_string(),
        },
    ))?;
    assert!(direct_res.get("request").is_some(), "{direct_res}");
    {
        let store = core.state.store.lock();
        let t = store.thread(&direct_id)?;
        let p = t.persistent.as_ref().expect("p");
        assert!(p.retry_after.is_none());
        assert_eq!(p.failures, 0);
        assert_eq!(p.quiet_ticks, 0);
        assert!(t.sleep.is_none());
        assert!(
            !store.queued(Some(&direct_id))?.is_empty(),
            "direct Resume must enqueue recovery work immediately"
        );
    }

    // 2. `Action::StopAll` followed by `Action::ResumeAll` clears the stored
    //    4h quota cooldown and re-arms a quick recovery tick (~1m + phase)
    //    instead of reinstating the 4h `retry_after` deadline.
    runtime.block_on(crate::action::dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: true,
        },
    ))?;
    assert!(core.state.store.lock().thread(&stop_all_id)?.stopped_by_all);
    runtime.block_on(crate::action::dispatch(
        &core,
        Actor::User,
        Action::ResumeAll,
    ))?;
    {
        let store = core.state.store.lock();
        let t = store.thread(&stop_all_id)?;
        let p = t.persistent.as_ref().expect("p");
        assert!(p.retry_after.is_none());
        assert_eq!(p.quiet_ticks, 0);
        let until =
            DateTime::parse_from_rfc3339(&t.sleep.expect("rearmed").until)?.with_timezone(&Utc);
        assert!(
            until < before_resume + chrono::Duration::minutes(15),
            "ResumeAll must clear 4h quota cooldown and re-arm quickly, got {until}"
        );
    }

    // 3. A persistent thread whose turn began solely from a peer/script event
    //    (so `peer_only == true` and it has no request caller) must honor
    //    resume guards (e.g. hold) and then recover via peer-only Resume,
    //    clearing the quota cooldown without failing on `resume_caller`.
    let peer_only_id = {
        let mut store = core.state.store.lock();
        let peer_only_id = create(&mut store)?;
        store.set_persistent(&peer_only_id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
        store.post_peer(
            &peer_only_id,
            "script:alerts",
            None,
            PeerKind::Blocker,
            "disk 97%",
        )?;
        let woke = crate::agent::prepare_peer_wake(&store, &peer_only_id)?
            .expect("peer event starts peer-only turn");
        assert!(woke.peer_only);
        store.take_peers(&peer_only_id, None)?;
        store.event(&json!({
            "kind": "item",
            "threadId": peer_only_id,
            "item": {
                "id": "e-peer-quota",
                "threadId": peer_only_id,
                "kind": "error",
                "at": "2026-12-09T00:00:00.000Z",
                "text": detail
            }
        }))?;
        store.event(&json!({"kind":"status","threadId":peer_only_id,"status":"failed"}))?;
        let t = store.thread(&peer_only_id)?;
        assert!(t.peer_only);
        assert!(t.persistent.as_ref().expect("p").retry_after.is_some());
        assert!(t.armed_tick());
        store.patch(json!({"id": peer_only_id, "hold": "waiting on ops"}))?;
        peer_only_id
    };
    assert!(
        runtime
            .block_on(crate::action::dispatch(
                &core,
                Actor::User,
                Action::Resume {
                    id: peer_only_id.clone(),
                    request: Uuid::new_v4().to_string(),
                },
            ))
            .is_err(),
        "held peer-only quota thread must reject Resume before clearing cooldown"
    );
    {
        let mut store = core.state.store.lock();
        let t = store.thread(&peer_only_id)?;
        assert!(t.persistent.as_ref().expect("p").retry_after.is_some());
        store.patch(json!({"id": peer_only_id, "hold": ""}))?;
    }
    let peer_res = runtime.block_on(crate::action::dispatch(
        &core,
        Actor::User,
        Action::Resume {
            id: peer_only_id.clone(),
            request: Uuid::new_v4().to_string(),
        },
    ))?;
    assert_eq!(peer_res["resumed"], peer_only_id);
    {
        let store = core.state.store.lock();
        let t = store.thread(&peer_only_id)?;
        let p = t.persistent.as_ref().expect("p");
        assert!(p.retry_after.is_none());
        assert_eq!(p.failures, 0);
        assert_eq!(p.quiet_ticks, 0);
        assert!(t.sleep.is_none());
        assert!(
            store.queued(Some(&peer_only_id))?.is_empty(),
            "peer-only quota resume must stay peer-only instead of queueing a fake user request"
        );
        assert!(
            store.has_pending_peers(&peer_only_id)? || t.status == Status::Running,
            "peer-only quota resume must post recovery peer event or start peer turn"
        );
    }

    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn answer_delivered_during_tick_disables_silent_tick_and_deferred_quota_resume_is_idempotent()
-> Result<()> {
    // 1. A human answer delivered mid-tick replaces `requests.inputId` without
    //    creating a new request; `requests_allow_silence` must immediately return false
    //    so the harness still enforces a final answer.
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_persistent(&id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    let woke = store.wake_requests_due(FAR)?;
    let tick_msg = woke[0].1.clone();
    store.claim_queued(&id, Some(&tick_msg.id))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{
        "type":"message","id":tick_msg.id,"role":"user","content":[{"type":"input_text","text":tick_msg.prompt}]
    }}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    assert!(store.requests_allow_silence(&id)?);

    let question = store.ask_question(&id, json!({"questions":[{"question":"Proceed?"}]}))?;
    let qid = question.request.expect("request").questions[0].id.clone();
    let answers = serde_json::from_value(json!({qid: {"selected": [], "text": "Yes"}}))?;
    store.answer_question(&id, &question.id, answers)?;
    let _ = store.take_answers(&id, &Default::default())?;
    assert!(
        !store.requests_allow_silence(&id)?,
        "a human answer delivered during a tick must disable silent-tick completion"
    );

    // 2. Retrying a deferred quota resume (e.g., held during a drain while the
    //    thread remains `Failed` and `retry_after` was already cleared) must
    //    deduplicate cleanly under both the same and a fresh request ID, while
    //    still respecting a hold placed afterwards.
    let q_id = create(&mut store)?;
    store.set_persistent(&q_id, Some(Persistence::new(DEFAULT_TICK_SECS)))?;
    let reset = (Utc::now() + chrono::Duration::hours(3))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let detail = format!(
        "5h trial limit reached.\n\n/v1/responses: HTTP 429: {{\"error\":{{\"code\":\"quota_exhausted\",\"reset_at\":\"{reset}\"}}}}"
    );
    running(&mut store, &q_id)?;
    store.event(&json!({
        "kind": "item",
        "threadId": q_id,
        "item": {
            "id": "qe-drain",
            "threadId": q_id,
            "kind": "error",
            "at": "2026-12-09T00:00:00.000Z",
            "text": detail
        }
    }))?;
    store.event(&json!({"kind":"status","threadId":q_id,"status":"failed"}))?;

    let req1 = Uuid::new_v4().to_string();
    let (first, _) = store.enqueue_resume(&q_id, req1.clone())?;
    assert!(
        store
            .thread(&q_id)?
            .persistent
            .expect("p")
            .retry_after
            .is_none()
    );
    assert_eq!(store.thread(&q_id)?.status, Status::Failed);

    // Same request ID retry while still queued & Failed -> returns existing.
    let (same_retry, _) = store.enqueue_resume(&q_id, req1)?;
    assert_eq!(same_retry.id, first.id);

    // Fresh request ID retry while still queued & Failed -> returns existing.
    let (fresh_retry, _) = store.enqueue_resume(&q_id, Uuid::new_v4().to_string())?;
    assert_eq!(fresh_retry.id, first.id);
    assert_eq!(store.queued(Some(&q_id))?.len(), 1);

    // Hold placed later is still enforced by `resume_blocked`.
    store.patch(json!({"id": q_id, "hold": "Paused by user"}))?;
    assert!(
        store
            .enqueue_resume(&q_id, Uuid::new_v4().to_string())
            .is_err(),
        "hold must still block deferred quota resume retry"
    );
    Ok(())
}
