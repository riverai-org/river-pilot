use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::{Action, Actor, AgentAction, permitted},
    delegation::{PeerKind, RequestState},
    model::{ItemKind, Status, Workspace},
    store::Store,
};

const FUTURE: &str = "2099-06-15T09:00:00-07:00";
const DUE: &str = "2099-06-15T16:00:00.000Z";

#[test]
fn sleep_persists_and_restart_wakes_once_without_requests_or_model_items() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let original = store.sleep_thread(&id, FUTURE, "Review the rollout", false)?;
    assert_eq!(original.status, Status::Idle);
    assert_eq!(original.sleep.as_ref().unwrap().until, DUE);
    assert!(!original.sleep.as_ref().unwrap().pending);
    assert!(!store.caller_available(&id));
    assert!(store.claim_queued(&id, None)?.is_none());
    assert!(store.wake_due("2099-06-15T15:59:59Z")?.is_empty());
    drop(store);

    let mut store = Store::open(root.path())?;
    assert_eq!(store.thread(&id)?.sleep, original.sleep);
    let woke = store.wake_due(DUE)?;
    assert_eq!(woke.len(), 1);
    assert!(matches!(woke[0].1.kind, ItemKind::System));
    assert_eq!(woke[0].1.text, "Review the rollout");
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(thread.unread);
    assert!(thread.sleep.is_none());
    assert!(store.wake_due(DUE)?.is_empty());
    assert!(store.queued(Some(&id))?.is_empty());
    assert!(store.requests(&id, RequestState::Queued)?.is_empty());
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    assert!(!store.has_pending_peers(&id)?);
    assert!(store.history(&id)?.active.is_empty());
    drop(store);

    let mut store = Store::open(root.path())?;
    assert!(store.wake_due(DUE)?.is_empty());
    assert_eq!(store.snapshot()?["items"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn sleep_wake_transition_rolls_back_as_one_transaction() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.sleep_thread(&id, FUTURE, "Review", false)?;
    store.conn.execute_batch("CREATE TRIGGER fail_reminder BEFORE INSERT ON items BEGIN SELECT RAISE(ABORT,'test reminder failure'); END;")?;
    assert!(store.wake_due(DUE).is_err());
    assert!(store.thread(&id)?.sleep.is_some());
    assert!(!store.thread(&id)?.unread);
    assert!(store.snapshot()?["items"].as_array().unwrap().is_empty());
    let events: i64 = store
        .conn
        .query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
    assert_eq!(events, 0);
    store.conn.execute_batch("DROP TRIGGER fail_reminder;")?;
    assert_eq!(store.wake_due(DUE)?.len(), 1);
    Ok(())
}

#[test]
fn manual_wake_and_human_submission_cancel_without_reminders() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.sleep_thread(&id, FUTURE, "Review", false)?;
    let (woke, resumed) = store.wake_thread(&id)?;
    assert!(woke.sleep.is_none());
    assert!(resumed.is_none());
    assert_eq!(woke.status, Status::Idle);
    assert!(store.wake_due(DUE)?.is_empty());
    assert!(store.requests(&id, RequestState::Queued)?.is_empty());
    store.sleep_thread(&id, FUTURE, "Review", false)?;
    store.enqueue(&id, "New request".into(), Vec::new(), Vec::new())?;
    assert!(store.thread(&id)?.sleep.is_none());
    assert!(store.wake_due(DUE)?.is_empty());
    assert!(store.claim_queued(&id, None)?.is_some());
    Ok(())
}

#[test]
fn human_submission_dismisses_fired_alerts_only_in_its_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let other = create(&mut store)?;
    for thread in [&id, &id, &other] {
        store.sleep_thread(thread, FUTURE, "Review", false)?;
        store.wake_due(DUE)?;
    }
    let original = store.snapshot()?["items"].clone();
    let (_, dismissed) = store.enqueue_request(
        &id,
        "Peer request".into(),
        vec![],
        vec![],
        crate::delegation::Caller::Thread {
            thread: other.clone(),
        },
        None,
    )?;
    assert!(dismissed.is_empty());
    assert_eq!(store.alert_counts()?.get(&id), Some(&2));
    let (message, dismissed) = store.enqueue_request(
        &id,
        "Continue".into(),
        vec![],
        vec![],
        crate::delegation::Caller::User,
        None,
    )?;
    assert_eq!(dismissed.len(), 2);
    for item in &dismissed {
        let mut expected = original
            .as_array()
            .unwrap()
            .iter()
            .find(|original| original["id"] == item["id"])
            .unwrap()
            .clone();
        expected["state"] = json!("resolved");
        assert_eq!(*item, expected);
    }
    assert!(!store.alert_counts()?.contains_key(&id));
    assert_eq!(store.alert_counts()?.get(&other), Some(&1));
    assert!(
        store
            .queued(Some(&id))?
            .iter()
            .any(|queued| queued.id == message.id)
    );
    let events = crate::store::rows(
        &store.conn,
        "SELECT body FROM events WHERE thread_id=?1",
        [&id],
    )?;
    for item in dismissed {
        assert!(
            events
                .iter()
                .any(|event| event["kind"] == "item" && event["item"] == item)
        );
    }
    drop(store);
    let store = Store::open(root.path())?;
    assert!(!store.alert_counts()?.contains_key(&id));
    assert_eq!(store.alert_counts()?.get(&other), Some(&1));
    Ok(())
}

#[test]
fn failed_submission_preserves_fired_alerts_and_does_not_queue_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.sleep_thread(&id, FUTURE, "Review", false)?;
    store.wake_due(DUE)?;
    let before = store.snapshot()?;
    assert!(store.enqueue(&id, String::new(), vec![], vec![]).is_err());
    assert_eq!(store.snapshot()?, before);
    store.conn.execute_batch("CREATE TRIGGER fail_submission BEFORE INSERT ON journal BEGIN SELECT RAISE(ABORT,'test submission failure'); END;")?;
    assert!(
        store
            .enqueue(&id, "Continue".into(), vec![], vec![])
            .is_err()
    );
    assert_eq!(store.snapshot()?, before);
    assert!(store.queued(Some(&id))?.is_empty());
    assert!(store.requests(&id, RequestState::Queued)?.is_empty());
    store.conn.execute_batch("DROP TRIGGER fail_submission;")?;
    store.enqueue(&id, "Continue".into(), vec![], vec![])?;
    assert!(!store.alert_counts()?.contains_key(&id));
    Ok(())
}

#[test]
fn pending_sleep_activates_only_after_idle_and_overdue_sleep_wakes_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    running(&mut store, &id)?;
    assert!(store.sleep_thread(&id, FUTURE, "Review", false).is_err());
    let armed = store.sleep_thread(&id, FUTURE, "Review", true)?;
    assert!(armed.sleep.as_ref().unwrap().pending);
    assert_eq!(armed.status, Status::Running);
    assert!(store.wake_due(DUE)?.is_empty());
    store.conn.execute("UPDATE threads SET body=json_set(body,'$.sleep.until','2000-01-01T00:00:00.000Z') WHERE id=?1", [&id])?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let sleeping = store.thread(&id)?;
    assert!(!sleeping.sleep.unwrap().pending);
    assert!(!sleeping.unread);
    let now = store.now()?;
    assert_eq!(store.wake_due(&now)?.len(), 1);
    assert!(store.wake_due(&now)?.is_empty());
    Ok(())
}

#[test]
fn pending_sleep_cancels_on_stop_failure_restart_and_new_work() -> Result<()> {
    for reason in [
        "stop",
        "failed",
        "disconnected",
        "restart",
        "request",
        "peer",
        "question",
        "error",
        "child",
    ] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let id = create(&mut store)?;
        running(&mut store, &id)?;
        store.sleep_thread(&id, FUTURE, "Review", true)?;
        match reason {
            "stop" => store.pause_queue(&id)?,
            "failed" | "disconnected" => {
                store.event(&json!({"kind":"status","threadId":id,"status":reason}))?;
            }
            "restart" => {
                drop(store);
                store = Store::open(root.path())?;
            }
            "request" => {
                store.enqueue(&id, "New request".into(), Vec::new(), Vec::new())?;
            }
            "peer" => {
                store.post_peer(&id, &id, None, PeerKind::Message, "Update")?;
            }
            "question" => {
                store.ask_question(&id, json!({"questions":[{"question":"Which option?"}]}))?;
                store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
            }
            "error" => {
                store.event(&json!({"kind":"item","threadId":id,"item":{
                    "id":"error","threadId":id,"kind":"error","state":"complete","text":"Turn error"
                }}))?;
            }
            "child" => {
                let child = create(&mut store)?;
                let mut thread = store.thread(&child)?;
                thread.parent = Some(id.clone());
                thread.delegation = Some(crate::model::Delegation::Working);
                store.save_thread(&thread)?;
                store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
            }
            _ => unreachable!(),
        }
        assert!(store.thread(&id)?.sleep.is_none(), "{reason}");
        assert!(store.wake_due(DUE)?.is_empty(), "{reason}");
    }
    Ok(())
}

#[test]
fn sleep_refuses_invalid_dates_and_unresolved_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    for until in [
        "tomorrow",
        "2099-06-15T09:00:00",
        "2099-02-30T09:00:00Z",
        "2000-01-01T00:00:00Z",
    ] {
        assert!(
            store.sleep_thread(&id, until, "Review", false).is_err(),
            "{until}"
        );
    }
    assert!(store.sleep_thread(&id, FUTURE, "  ", false).is_err());
    for reason in [
        "queue", "peer", "question", "child", "tool", "approval", "hold", "retired", "setup",
    ] {
        let id = create(&mut store)?;
        match reason {
            "queue" => {
                store.enqueue(&id, "Queued".into(), Vec::new(), Vec::new())?;
            }
            "peer" => {
                store.post_peer(&id, &id, None, PeerKind::Message, "Update")?;
            }
            "question" => {
                store.ask_question(&id, json!({"questions":[{"question":"Which option?"}]}))?;
            }
            "child" => {
                let child = create(&mut store)?;
                let mut thread = store.thread(&child)?;
                thread.parent = Some(id.clone());
                thread.delegation = Some(crate::model::Delegation::ResultReady);
                store.save_thread(&thread)?;
            }
            "tool" | "approval" => {
                running(&mut store, &id)?;
                store.event(&json!({"kind":"item","threadId":id,"item":{
                    "id":Uuid::new_v4().to_string(),"threadId":id,"kind":reason,"state":"pending","text":"Pending"
                }}))?;
            }
            "hold" => {
                store.patch(json!({"id":id,"hold":"Blocked"}))?;
            }
            "retired" => {
                store.patch(json!({"id":id,"placement":"retired"}))?;
            }
            "setup" => {
                store.set_setup(
                    &id,
                    Some(crate::model::Setup {
                        state: crate::model::SetupState::Preparing,
                        detail: "Preparing".into(),
                        reason: None,
                    }),
                )?;
            }
            _ => unreachable!(),
        }
        assert!(
            store
                .sleep_thread(&id, FUTURE, "Review", matches!(reason, "tool" | "approval"))
                .is_err(),
            "{reason}"
        );
    }
    Ok(())
}

#[test]
fn retirement_clears_sleep_and_older_threads_default_to_awake() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let mut old = serde_json::to_value(store.thread(&id)?)?;
    old.as_object_mut().unwrap().remove("sleep");
    let decoded: crate::model::Thread = serde_json::from_value(old)?;
    assert!(decoded.sleep.is_none());
    store.sleep_thread(&id, FUTURE, "Review", false)?;
    assert!(
        store
            .patch(json!({"id":id,"placement":"retired"}))?
            .sleep
            .is_none()
    );
    assert!(store.wake_due(DUE)?.is_empty());
    Ok(())
}

#[test]
fn alerts_persist_and_reading_does_not_dismiss_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.sleep_thread(&id, FUTURE, "Review the rollout", false)?;
    store.wake_due(DUE)?;
    store
        .conn
        .execute_batch("DROP INDEX items_active_alerts;")?;
    drop(store);

    let mut store = Store::open(root.path())?;
    assert_eq!(store.alert_counts()?.get(&id), Some(&1));
    assert_eq!(store.snapshot()?["alerts"], json!({&id:1}));
    store.viewing = Some(id.clone());
    store.set_unread(&id, false)?;
    assert!(!store.thread(&id)?.unread);
    assert_eq!(store.alert_counts()?.get(&id), Some(&1));
    assert_eq!(store.thread(&id)?.status, Status::Idle);
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    assert!(store.requests(&id, RequestState::Queued)?.is_empty());
    let plan: String = store.conn.query_row(
        "EXPLAIN QUERY PLAN SELECT thread_id,count(*) FROM items WHERE json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved' GROUP BY thread_id",
        [], |row| row.get(3),
    )?;
    assert!(plan.contains("items_active_alerts"), "{plan}");
    Ok(())
}

#[test]
fn alerts_dismiss_individually_without_content_loss_and_archive_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let other = create(&mut store)?;
    let mut alerts = Vec::new();
    for (thread, reminder) in [
        (&id, "Review rollout"),
        (&id, "Check metrics"),
        (&other, "Other alert"),
    ] {
        store.sleep_thread(thread, FUTURE, reminder, false)?;
        let woke = store.wake_due(DUE)?;
        alerts.push(serde_json::to_value(&woke[0].1)?);
    }
    store.archive_changed()?;
    let fingerprint = store.archive_fingerprint(&id)?;
    let before = store.snapshot()?["items"].clone();
    assert_eq!(
        store.alert_counts()?,
        serde_json::from_value(json!({&id:2,&other:1}))?
    );
    let item_id = alerts[0]["id"].as_str().unwrap();
    let resolved = store.dismiss_alert(&id, item_id)?;
    let mut expected = before
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == item_id)
        .unwrap()
        .clone();
    expected["state"] = json!("resolved");
    assert_eq!(resolved, expected);
    assert_eq!(store.alert_counts()?.get(&id), Some(&1));
    assert!(store.thread(&id)?.unread);
    assert_eq!(store.thread(&id)?.status, Status::Idle);
    assert_ne!(store.archive_fingerprint(&id)?, fingerprint);
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    let archive = store.archive_dir(&id);
    let archived: Vec<Value> = fs_err::read_to_string(archive.join("transcript.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?;
    assert_eq!(
        archived.iter().find(|item| item["id"] == item_id),
        Some(&resolved)
    );
    let event_count: i64 = store
        .conn
        .query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
    let fingerprint = store.archive_fingerprint(&id)?;
    assert_eq!(store.dismiss_alert(&id, item_id)?, resolved);
    assert_eq!(store.archive_fingerprint(&id)?, fingerprint);
    assert!(store.archive_changed()?.is_empty());
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM events", [], |row| row
                .get::<_, i64>(0))?,
        event_count
    );
    assert_eq!(
        store.conn.query_row(
            "SELECT count(*) FROM journal WHERE kind='alert_dismissed'",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );
    store.dismiss_alert(&id, alerts[1]["id"].as_str().unwrap())?;
    assert_eq!(
        store.alert_counts()?,
        serde_json::from_value(json!({&other:1}))?
    );
    assert_eq!(store.snapshot()?["items"].as_array().unwrap().len(), 3);
    assert!(store.history(&id)?.active.is_empty());
    store.archive_changed()?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(
        store.alert_counts()?,
        serde_json::from_value(json!({&other:1}))?
    );
    let restored_root = tempfile::tempdir()?;
    let mut restored = Store::open(restored_root.path())?;
    restored.restore_archive(&archive)?;
    assert!(restored.alert_counts()?.is_empty());
    assert_eq!(restored.snapshot()?["items"].as_array().unwrap().len(), 2);
    Ok(())
}

#[test]
fn alerts_reject_non_system_items_other_owners_and_agent_actions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let other = create(&mut store)?;
    store.sleep_thread(&id, FUTURE, "Review", false)?;
    let alert = store.wake_due(DUE)?.remove(0).1;
    assert!(store.dismiss_alert(&other, &alert.id).is_err());
    assert!(store.dismiss_alert(&id, "missing").is_err());
    for kind in ["user", "assistant", "error", "question", "approval", "tool"] {
        store.event(&json!({"kind":"item","threadId":id,"item":{
            "id":kind,"threadId":id,"kind":kind,"state":"complete","text":"Review"
        }}))?;
        assert!(store.dismiss_alert(&id, kind).is_err());
    }
    assert_eq!(store.alert_counts()?.get(&id), Some(&1));
    let action_json = json!({"action":"dismiss_alert","id":id,"item":alert.id});
    let action: Action = serde_json::from_value(action_json.clone())?;
    assert!(permitted(&Actor::User, &action));
    assert!(!permitted(&Actor::Agent(id), &action));
    assert!(!permitted(&Actor::Agent(other), &action));
    assert!(serde_json::from_value::<AgentAction>(action_json).is_err());
    Ok(())
}

#[test]
fn alert_dismissal_rolls_back_item_event_and_journal_together() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.sleep_thread(&id, FUTURE, "Review", false)?;
    let alert = store.wake_due(DUE)?.remove(0).1;
    let snapshot = store.snapshot()?;
    let fingerprint = store.archive_fingerprint(&id)?;
    let event_count: i64 = store
        .conn
        .query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
    store.conn.execute_batch("CREATE TRIGGER fail_dismissal BEFORE UPDATE ON items BEGIN SELECT RAISE(ABORT,'test dismissal failure'); END;")?;
    assert!(store.dismiss_alert(&id, &alert.id).is_err());
    assert_eq!(store.snapshot()?, snapshot);
    assert_eq!(store.archive_fingerprint(&id)?, fingerprint);
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM events", [], |row| row
                .get::<_, i64>(0))?,
        event_count
    );
    store.conn.execute_batch("DROP TRIGGER fail_dismissal;")?;
    assert_eq!(store.dismiss_alert(&id, &alert.id)?["state"], "resolved");
    Ok(())
}

fn create(store: &mut Store) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Sleep test",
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

#[test]
fn sleep_tool_can_arm_current_request_but_cannot_hide_other_tools() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    let request = store.enqueue(&id, "Remind me later".into(), Vec::new(), Vec::new())?;
    running(&mut store, &id)?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{
        "id":request.id,"role":"user","type":"message","content":[]
    }}))?;
    let tool = json!({"id":"sleep-call","threadId":id,"kind":"tool","state":"running","text":"Sleep",
        "tool":{"name":"sleep_thread","arguments":{}}});
    store.event(&json!({"kind":"item","threadId":id,"item":tool}))?;
    store.sleep_thread(&id, FUTURE, "Review", true)?;
    assert_eq!(store.requests(&id, RequestState::Active)?.len(), 1);
    let mut other = tool.clone();
    other["id"] = json!("other-call");
    other["tool"]["name"] = json!("bash");
    store.event(&json!({"kind":"item","threadId":id,"item":other}))?;
    assert!(store.sleep_thread(&id, FUTURE, "Review", true).is_err());
    for mut item in [tool, other] {
        item["state"] = json!("complete");
        store.event(&json!({"kind":"item","threadId":id,"item":item}))?;
    }
    store.event(&json!({"kind":"item","threadId":id,"item":{
        "id":"final","threadId":id,"kind":"assistant","state":"complete","text":"Reminder scheduled."
    }}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert!(!store.thread(&id)?.sleep.unwrap().pending);
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    assert_eq!(store.requests(&id, RequestState::Completed)?.len(), 1);
    Ok(())
}

fn running(store: &mut Store, id: &str) -> Result<()> {
    store.unpause_queue(id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(())
}

fn worker_request(store: &mut Store, parent: &str, child: &str, text: &str) -> Result<String> {
    let (message, _) = store.enqueue_request(
        child,
        text.into(),
        Vec::new(),
        Vec::new(),
        crate::delegation::Caller::Thread {
            thread: parent.to_owned(),
        },
        None,
    )?;
    store.claim_queued(child, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":child,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":text}]}}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"running","turn":true}))?;
    Ok(message.id)
}

fn idle(store: &mut Store, id: &str, text: &str) -> Result<()> {
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":Uuid::new_v4().to_string(),"threadId":id,"kind":"assistant","state":"complete","text":text}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(())
}

fn pending_pr(store: &mut Store, id: &str) -> Result<()> {
    let url = "https://github.com/river-pilot/repo/pull/41";
    store.save_pr(
        id,
        json!({"id":url,"url":url,"number":41,"title":"Change 41","state":"OPEN","checks":"pending","mergedAt":null}),
    )?;
    Ok(())
}

#[test]
fn reminder_resumes_a_thread_that_sleeps_on_a_thread_callers_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store)?;
    let child = create(&mut store)?;
    store.set_delegate(&parent, true)?;
    let request = worker_request(&mut store, &parent, &child, "Watch the rollout.")?;
    store.sleep_thread(&child, FUTURE, "Poll the rollout again", true)?;
    idle(&mut store, &child, "Sleeping until the next poll.")?;
    let sleeping = store.thread(&child)?;
    assert_eq!(sleeping.status, Status::Idle);
    assert!(!sleeping.sleep.as_ref().unwrap().pending);
    assert!(sleeping.nudge.is_none());
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    assert!(!store.has_pending_peers(&parent)?);
    let state = store.state(&parent, Default::default())?;
    let listed = state["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == child)
        .unwrap();
    assert_eq!(
        listed["sleep"],
        json!({"until": DUE, "reminder": "Poll the rollout again", "resumes": true})
    );
    assert!(store.wake_requests_due("2099-06-15T15:59:59Z")?.is_empty());
    assert!(store.wake_due(DUE)?.is_empty());
    assert!(store.thread(&child)?.sleep.is_some());
    let woke = store.wake_requests_due(DUE)?;
    assert_eq!(woke.len(), 1);
    let (thread, message) = &woke[0];
    assert_eq!(thread.id, child);
    assert!(thread.sleep.is_none());
    assert!(!thread.unread);
    assert!(message.scheduled);
    assert!(message.from.is_none());
    assert_eq!(message.prompt, "Reminder: Poll the rollout again");
    assert!(
        !store.snapshot()?["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "system")
    );
    assert!(store.wake_requests_due(DUE)?.is_empty());
    let claimed = store.claim_queued(&child, None)?.expect("reminder starts");
    assert_eq!(claimed.id, message.id);
    store.event(&json!({"kind":"modelItem","threadId":child,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":message.prompt}]}}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"running","turn":true}))?;
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 2);
    idle(&mut store, &child, "Rollout finished; done.")?;
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    let completed = store.requests(&child, RequestState::Completed)?;
    assert!(completed.iter().any(|r| r.id == request));
    let results = crate::store::rows(
        &store.conn,
        "SELECT body FROM peer_inbox WHERE recipient=?1 ORDER BY seq",
        [&parent],
    )?;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["kind"], "result");
    assert_eq!(results[0]["text"], "Rollout finished; done.");
    Ok(())
}

#[test]
fn reminder_resumes_a_thread_whose_pr_is_still_checking() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    pending_pr(&mut store, &id)?;
    store.sleep_thread(&id, FUTURE, "Check CI", false)?;
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    assert!(store.wake_due(DUE)?.is_empty());
    let woke = store.wake_requests_due(DUE)?;
    assert_eq!(woke.len(), 1);
    assert_eq!(woke[0].1.prompt, "Reminder: Check CI");
    assert!(woke[0].1.scheduled);
    assert!(store.thread(&id)?.sleep.is_none());
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    assert!(store.snapshot()?["items"].as_array().unwrap().is_empty());
    Ok(())
}

#[test]
fn reminder_without_an_open_task_posts_a_card_and_no_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.set_delegate(&id, true)?;
    let request = store.enqueue(&id, "Remind me tomorrow".into(), Vec::new(), Vec::new())?;
    running(&mut store, &id)?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":request.id,"role":"user","content":[]}}))?;
    store.sleep_thread(&id, FUTURE, "Review the rollout", true)?;
    idle(&mut store, &id, "Reminder set.")?;
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    let state = store.state(&id, Default::default())?;
    let listed = state["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap();
    assert_eq!(
        listed["sleep"],
        json!({"until": DUE, "reminder": "Review the rollout", "resumes": false})
    );
    assert!(store.wake_requests_due(DUE)?.is_empty());
    assert!(store.thread(&id)?.sleep.is_some());
    let woke = store.wake_due(DUE)?;
    assert_eq!(woke.len(), 1);
    assert!(matches!(woke[0].1.kind, ItemKind::System));
    assert_eq!(woke[0].1.text, "Review the rollout");
    let thread = store.thread(&id)?;
    assert!(thread.unread);
    assert!(thread.sleep.is_none());
    assert!(store.queued(Some(&id))?.is_empty());
    assert!(store.requests(&id, RequestState::Queued)?.is_empty());
    Ok(())
}

#[test]
fn wake_now_delivers_the_reminder_to_a_thread_with_an_open_task() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store)?;
    let child = create(&mut store)?;
    worker_request(&mut store, &parent, &child, "Watch the rollout.")?;
    store.sleep_thread(&child, FUTURE, "Poll again", true)?;
    idle(&mut store, &child, "Sleeping.")?;
    let (thread, resumed) = store.wake_thread(&child)?;
    assert!(thread.sleep.is_none());
    let message = resumed.expect("open task resumes on wake");
    assert!(message.scheduled);
    assert_eq!(message.prompt, "Reminder: Poll again");
    assert_eq!(store.queued(Some(&child))?.len(), 1);
    let plain = create(&mut store)?;
    store.sleep_thread(&plain, FUTURE, "Review", false)?;
    let (thread, resumed) = store.wake_thread(&plain)?;
    assert!(thread.sleep.is_none());
    assert!(resumed.is_none());
    assert!(store.queued(Some(&plain))?.is_empty());
    Ok(())
}

#[test]
fn periodic_scans_skip_moved_copies_and_keep_scanning_the_rest() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let persistent = create(&mut store)?;
    let sleeper = create(&mut store)?;
    let staying = create(&mut store)?;
    let nudged = create(&mut store)?;
    store.set_persistent(
        &persistent,
        Some(crate::model::Persistence {
            tick_secs: 600,
            failures: 0,
            last_failure: None,
        }),
    )?;
    store.sleep_thread(&sleeper, FUTURE, "Check the rollout", false)?;
    store.sleep_thread(&staying, FUTURE, "Still here", false)?;
    for (id, pending) in [(&persistent, false), (&sleeper, true), (&nudged, false)] {
        let mut thread = store.thread(id)?;
        thread.moved_to = Some(crate::model::MovedTo {
            host: "h2".into(),
            name: "Desk".into(),
            at: store.now()?,
            pending,
        });
        store.save_thread(&thread)?;
    }
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.nudge',json('{\"due\":\"2000-01-01T00:00:00.000Z\",\"task\":\"Merge the PR\"}')) WHERE id=?1",
        [&nudged],
    )?;

    let ticked = store.wake_requests_due(DUE)?;
    assert!(
        ticked.is_empty(),
        "{:?}",
        ticked.iter().map(|(t, _)| &t.id).collect::<Vec<_>>()
    );
    assert!(store.wake_nudges_due(DUE)?.is_empty());
    let woke = store.wake_due(DUE)?;
    assert_eq!(
        woke.iter()
            .map(|(thread, _)| thread.id.as_str())
            .collect::<Vec<_>>(),
        [staying.as_str()]
    );
    assert!(
        store.snapshot()?["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["threadId"] != json!(sleeper)),
        "a reminder was appended to a moved copy"
    );
    Ok(())
}

/// A test restart reopens the store holding the lock it held: the store's
/// lock goes with the store across the reopen, as it does across a launch,
/// and is not let go while the core still runs.
#[cfg(feature = "desktop-test")]
#[tokio::test]
async fn a_test_restart_keeps_the_store_locked() -> Result<()> {
    use std::sync::Arc;

    let root = tempfile::tempdir()?;
    let lock = crate::store::Exclusive::acquire(root.path(), "river-pilot-daemon")?;
    let store = Store::open_locked(root.path(), crate::store::StoreLock::new(lock))?;
    let state = Arc::new(crate::app::State::new(
        crate::app::Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test-build".into(),
        },
        store,
        crate::config::Config::default(),
        None,
    )?);
    let core = crate::app::Core::new(
        state,
        Arc::new(crate::link::serve::Broadcast::default()),
        Arc::new(crate::app::NoopPlatform),
    );
    crate::sleep::test_restart(&core, &json!({}))?;
    assert!(
        core.state.store.lock().lock().is_some(),
        "the reopened store holds the lock"
    );
    let lock_file = root.path().join("store.lock");
    assert_eq!(crate::store::lock_held(&lock_file), Some(true));
    drop(core);
    Ok(())
}
