use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rusqlite::{StatementStatus, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    model::{Delegation, Placement, Setup, SetupState, Status, Thread, Workspace},
    questions::Answer,
    store::{CacheSizes, Store, cache_sizes},
};

/// A store dropped inside a hand-written savepoint closes without SQLite
/// calling its rollback hook after freeing it.
#[test]
fn a_store_dropped_inside_a_savepoint_closes_cleanly() -> Result<()> {
    static CALLED: AtomicBool = AtomicBool::new(false);
    let root = tempfile::tempdir()?;
    // A hook that holds no memory is safe to call once freed, so it can tell.
    let mut store = Store::open(root.path())?;
    store
        .conn
        .rollback_hook(Some(|| CALLED.store(true, Ordering::Relaxed)))?;
    store.conn.execute_batch("SAVEPOINT open_at_drop")?;
    drop(store);
    assert!(
        !CALLED.load(Ordering::Relaxed),
        "SQLite called the rollback hook at close"
    );
    // The store's own hooks hold memory: calling them once freed crashes.
    let store = Store::open(root.path())?;
    store.conn.execute_batch("SAVEPOINT open_at_drop")?;
    assert!(!store.conn.is_autocommit());
    drop(store);
    Ok(())
}

#[test]
fn a_stop_names_the_items_it_settled_as_stored() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    for (item, kind, state) in [
        ("text", "assistant", "running"),
        ("ask", "approval", "pending"),
        ("done", "assistant", "complete"),
    ] {
        store.event(&json!({"kind":"item","threadId":id,"item":{"id":item,"threadId":id,"kind":kind,"state":state,"text":"x"}}))?;
    }
    let before = store.unsettled(&id)?;
    assert_eq!(before.len(), 2);
    store.event(&json!({"kind":"status","threadId":id,"status":"disconnected"}))?;
    let mut settled: Vec<(String, String, bool)> = store
        .settled_by(&id, &before)?
        .iter()
        .map(|item| {
            (
                item["id"].as_str().unwrap_or_default().to_owned(),
                item["state"].as_str().unwrap_or_default().to_owned(),
                item["seq"].is_i64(),
            )
        })
        .collect();
    settled.sort();
    assert_eq!(
        settled,
        [
            ("ask".to_owned(), "resolved".to_owned(), true),
            ("text".to_owned(), "complete".to_owned(), true),
        ]
    );
    Ok(())
}

#[test]
fn a_status_event_reads_unsettled_items_without_reading_the_transcript() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
        INSERT INTO items SELECT ?1,'bulk-'||x,json_object('id','bulk-'||x,'kind','assistant','state','complete','text',?2),x FROM n",
        params![id, "x".repeat(1024)],
    )?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    for (item, kind, state) in [
        ("text", "assistant", "running"),
        ("think", "reasoning", "running"),
        ("ask", "approval", "pending"),
    ] {
        store.event(&json!({"kind":"item","threadId":id,"item":{"id":item,"threadId":id,"kind":kind,"state":state,"text":"x"}}))?;
    }
    let steps = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = steps.clone();
    store.conn.progress_handler(
        100,
        Some(move || {
            counted.fetch_add(100, Ordering::Relaxed);
            false
        }),
    )?;
    let unsettled = store.unsettled(&id);
    store.conn.progress_handler(0, None::<fn() -> bool>)?;
    let mut ids: Vec<String> = unsettled?
        .iter()
        .map(|item| item["id"].as_str().unwrap_or_default().to_owned())
        .collect();
    ids.sort();
    assert_eq!(ids, ["ask", "text", "think"]);
    let steps = steps.load(Ordering::Relaxed);
    assert!(
        steps < 2_000,
        "unsettled ran {steps} VM steps over 20,000 transcript items"
    );
    Ok(())
}

#[test]
fn user_edits_count_up_the_rows_revision() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    assert_eq!(store.thread(&id)?.rev, 0);
    let renamed = store.patch(json!({"id": id, "title": "Renamed"}))?;
    assert_eq!(renamed.rev, 1);
    let marked = store.set_unread(&id, true)?.expect("unread changes");
    assert_eq!(marked.rev, 2);
    assert!(
        store.set_unread(&id, true)?.is_none(),
        "an unchanged read writes no row"
    );
    let mut saved = store.thread(&id)?;
    saved.status = Status::Running;
    store.save_thread(&saved)?;
    assert_eq!(store.thread(&id)?.rev, 2, "other writes keep the revision");
    assert_eq!(store.patch(json!({"id": id, "hold": "wait"}))?.rev, 3);
    let peer = tempfile::tempdir()?;
    let mut owner = Store::open(peer.path())?;
    let remote = create(&mut owner, peer.path())?;
    let mut sent = owner.patch(json!({"id": remote, "title": "Owned"}))?;
    sent.rev = 7;
    store.replica_put_thread(&sent)?;
    assert_eq!(
        store
            .patch(json!({"id": remote, "scroll": 120.0, "draft": "unsent"}))?
            .rev,
        7,
        "a hub's own fields on a replica keep the owner's revision"
    );
    Ok(())
}

#[test]
fn threads_reflect_every_write_to_the_threads_table() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    assert_eq!(store.threads()?[0].title, "Test");
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.title','Raw SQL') WHERE id=?1",
        [&id],
    )?;
    assert_eq!(store.threads()?[0].title, "Raw SQL");
    let mut thread = store.thread(&id)?;
    thread.title = "Saved".into();
    store.save_thread(&thread)?;
    assert_eq!(store.threads()?[0].title, "Saved");
    let other = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    other.execute(
        "UPDATE threads SET body=json_set(body,'$.title','Other connection') WHERE id=?1",
        [&id],
    )?;
    assert_eq!(store.threads()?[0].title, "Other connection");
    let tx = store.conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE threads SET body=json_set(body,'$.title','Rolled back') WHERE id=?1",
        [&id],
    )?;
    assert_eq!(store.threads()?[0].title, "Rolled back");
    tx.rollback()?;
    assert_eq!(store.threads()?[0].title, "Other connection");
    let second = create(&mut store, root.path())?;
    assert_eq!(store.threads()?.len(), 2);
    for table in ["events", "journal", "workspaces"] {
        store.conn.execute(
            &format!("DELETE FROM {table} WHERE thread_id=?1"),
            [&second],
        )?;
    }
    store
        .conn
        .execute("DELETE FROM threads WHERE id=?1", [&second])?;
    assert_eq!(store.threads()?.len(), 1);
    Ok(())
}

#[test]
fn tool_output_capture_replays_across_restarts_without_restoring_cleared_text() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let original = river_pilot_harness::Item::function_call_output("large", "x".repeat(60_000));
    store.event(&json!({"threadId":id,"kind":"modelItem","item":original}))?;
    let cleared = river_pilot_harness::Item::function_call_output("large", "[cleared]");
    store.event(&json!({"threadId":id,"kind":"compaction","items":[cleared]}))?;
    let captured: river_pilot_harness::Item = serde_json::from_value(json!({
        "type":"function_call_output", "call_id":"large", "output":"bounded result", "capture":"/captures/full.txt"
    }))?;
    store.event(&json!({"threadId":id,"kind":"toolOutputCapture","item":captured}))?;
    drop(store);
    for _ in 0..2 {
        let store = Store::open(root.path())?;
        let history = store.history(&id)?;
        assert_eq!(history.originals, history.active);
        assert_eq!(history.active.len(), 1);
        let river_pilot_harness::Item::FunctionCallOutput(output) = &history.active[0] else {
            unreachable!()
        };
        assert_eq!(output.output, "[cleared]");
        assert_eq!(output.capture.as_deref(), Some("/captures/full.txt"));
    }
    Ok(())
}

#[test]
fn the_store_connection_caps_the_wal_file_it_leaves_after_a_checkpoint() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let limit: i64 = store
        .conn
        .query_row("PRAGMA journal_size_limit", [], |row| row.get(0))?;
    assert_eq!(limit, 64 * 1024 * 1024);
    Ok(())
}

#[test]
fn a_store_with_threads_refuses_to_mint_a_new_host_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let id = {
        let mut store = Store::open(root.path())?;
        create(&mut store, root.path())?;
        store.host.clone()
    };
    assert_eq!(
        fs_err::read_to_string(root.path().join("remote-control-host-id"))?.trim(),
        id
    );
    fs_err::remove_file(root.path().join("remote-control-host-id"))?;
    let error = Store::open(root.path())
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("restore the file from a backup"),
        "a lost identity is not replaced under live threads: {error}"
    );
    fs_err::write(root.path().join("remote-control-host-id"), &id)?;
    assert_eq!(Store::open(root.path())?.host, id);
    Ok(())
}

#[test]
fn items_since_bounds_deletions_by_the_newest_event_not_the_newest_item() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let item = |name: &str| json!({"id": name, "threadId": id, "kind": "assistant", "text": name, "state": "complete"});
    store.event(&json!({"threadId": id, "kind": "item", "item": item("a")}))?;
    store.event(&json!({"threadId": id, "kind": "item", "item": item("b")}))?;
    let before = store.items_since(&id, 0, &[], None, &[], false)?;
    let tail: i64 = before["items"].as_array().unwrap()[1]["seq"]
        .as_i64()
        .unwrap();
    store.event(&json!({"threadId": id, "kind": "retry", "discarded": ["b"], "retry": null}))?;
    let after = store.items_since(&id, 0, &[], None, &[], false)?;
    assert_eq!(after["ids"], json!(["a"]));
    assert!(
        after["upTo"].as_i64().unwrap() >= tail,
        "the boundary {} must cover the discarded row at {tail}",
        after["upTo"]
    );
    Ok(())
}

#[test]
fn read_thread_reads_independent_records_and_complete_transcript_pages() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = create(&mut store, root.path())?;
    let target = create(&mut store, root.path())?;
    let mut thread = store.thread(&target)?;
    thread.draft = "Unsent draft".into();
    thread.instructions = "Target-only instructions".into();
    store.save_thread(&thread)?;
    for index in 0..105 {
        store.event(&json!({"threadId":target,"kind":"item","item":{
            "id":format!("item-{index}"),"threadId":target,"kind":"assistant","state":"complete","text":format!("Message {index}")
        }}))?;
    }
    let tool = json!({"id":"tool","threadId":target,"kind":"tool","state":"complete","text":"Read source",
        "tool":{"name":"read_file","arguments":{"path":"src/main.rs"},"output":"fn main() {}"}});
    store.event(&json!({"threadId":target,"kind":"item","item":tool}))?;
    let snapshot = store.snapshot()?;
    let records = store.read_thread(&caller, serde_json::from_value(json!({"id":target}))?)?;
    assert_eq!(records["thread"]["id"], target);
    assert!(records["thread"].get("draft").is_none());
    assert!(records["thread"].get("instructions").is_none());
    let own = store.read_thread(&target, serde_json::from_value(json!({}))?)?;
    assert_eq!(own["thread"]["instructions"], thread.instructions);
    let first = store.read_thread(
        &caller,
        serde_json::from_value(json!({"id":target,"view":"transcript"}))?,
    )?;
    assert_eq!(first["items"].as_array().unwrap().len(), 100);
    assert_eq!(first["items"][99]["tool"], tool["tool"]);
    let second = store.read_thread(
        &caller,
        serde_json::from_value(json!({"id":target,"view":"transcript","before":first["before"]}))?,
    )?;
    assert_eq!(second["items"].as_array().unwrap().len(), 6);
    assert!(second["before"].is_null());
    for (index, item) in second["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(first["items"].as_array().unwrap())
        .take(105)
        .enumerate()
    {
        assert_eq!(item["id"], format!("item-{index}"));
    }
    for view in ["records", "state", "transcript"] {
        assert!(
            store
                .read_thread(
                    &caller,
                    serde_json::from_value(json!({"id":"missing","view":view}))?
                )
                .is_err()
        );
    }
    assert!(
        store
            .read_thread(
                &caller,
                serde_json::from_value(json!({"id":target,"before":1}))?
            )
            .is_err()
    );
    assert_eq!(store.snapshot()?, snapshot);
    Ok(())
}

#[test]
fn read_thread_state_reports_questions_queues_children_and_requests_without_consuming_them()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = create(&mut store, root.path())?;
    let target = create(&mut store, root.path())?;
    let child = create(&mut store, root.path())?;
    let mut thread = store.thread(&child)?;
    thread.parent = Some(target.clone());
    thread.delegation = Some(Delegation::Working);
    store.save_thread(&thread)?;
    let question = store.ask_question(
        &child,
        json!({"questions":[{"question":"Which direction?"}]}),
    )?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let (request, _) = store.enqueue_request(
        &child,
        "Child task".into(),
        vec![],
        vec![],
        crate::delegation::Caller::Thread {
            thread: target.clone(),
        },
        None,
    )?;
    let queued = store.enqueue(&target, "Next task".into(), vec![], vec![])?;
    store.pause_queue(&target)?;
    store.event(&json!({"kind":"tools","threadId":target,"running":["watch"],"waiting":true}))?;
    let peer = store.post_peer(
        &target,
        &child,
        None,
        crate::delegation::PeerKind::Message,
        "Child update",
    )?;
    let snapshot = store.snapshot()?;
    let state = store.read_thread(
        &caller,
        serde_json::from_value(json!({"id":target,"view":"state"}))?,
    )?;
    assert_eq!(state["threadId"], target);
    assert_eq!(state["queuePaused"], true);
    assert_eq!(state["queued"][0]["id"], queued.id);
    assert_eq!(state["runningTools"], json!(["watch"]));
    assert_eq!(state["waitingOnTools"], true);
    assert_eq!(state["unresolvedWork"], true);
    assert_eq!(state["peerInbox"][0]["id"], peer.id);
    assert_eq!(state["outgoingRequests"][0]["id"], request.id);
    let children = state["children"].as_array().unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["threadId"], child);
    assert_eq!(children[0]["status"], "idle");
    assert_eq!(children[0]["delegation"], "working");
    assert_eq!(children[0]["blockedOnQuestion"], true);
    assert_eq!(children[0]["pendingQuestion"]["id"], question.id);
    assert_eq!(children[0]["queued"][0]["id"], request.id);
    assert_eq!(children[0]["unresolvedWork"], false);
    assert_eq!(store.snapshot()?, snapshot);
    let grandchild = create(&mut store, root.path())?;
    let mut descendant = store.thread(&grandchild)?;
    descendant.parent = Some(child.clone());
    for (delegation, unresolved) in [
        (Delegation::Working, true),
        (Delegation::ResultReady, true),
        (Delegation::Finished, false),
    ] {
        descendant.delegation = Some(delegation);
        store.save_thread(&descendant)?;
        let state = store.read_thread(
            &caller,
            serde_json::from_value(json!({"id":target,"view":"state"}))?,
        )?;
        assert_eq!(state["children"][0]["unresolvedWork"], unresolved);
    }
    assert!(store.has_pending_peers(&target)?);
    store.answer_question(
        &child,
        &question.id,
        [(
            question.id.clone(),
            Answer {
                selected: vec![],
                text: "Proceed".into(),
                skipped: false,
                attachments: Vec::new(),
            },
        )]
        .into(),
    )?;
    let state = store.read_thread(
        &caller,
        serde_json::from_value(json!({"id":child,"view":"state"}))?,
    )?;
    assert_eq!(state["blockedOnQuestion"], false);
    assert!(state["pendingQuestion"].is_null());
    assert!(
        state["queued"]
            .as_array()
            .is_some_and(|queued| queued.iter().all(|message| message["answerTo"].is_null())),
        "an answer never enters the queue"
    );
    assert_eq!(state["pendingAnswers"][0]["answerTo"], question.id);
    for delegation in [Delegation::ResultReady, Delegation::Finished] {
        let mut thread = store.thread(&child)?;
        thread.delegation = Some(delegation);
        store.save_thread(&thread)?;
        let state = store.read_thread(
            &caller,
            serde_json::from_value(json!({"id":target,"view":"state"}))?,
        )?;
        assert_eq!(
            state["children"][0]["delegation"],
            serde_json::to_value(delegation)?
        );
    }
    Ok(())
}

#[test]
fn restart_recovery_keeps_interruption_time_through_queue_and_transcript() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    let interrupted_at = "2026-10-01T12:00:00.000Z";
    store.conn.execute(
        "UPDATE events SET at=?1 WHERE thread_id=?2",
        [interrupted_at, &id],
    )?;
    drop(store);
    let store = Store::open(root.path())?;
    drop(store);
    let mut store = Store::open(root.path())?;
    let (message, _) = store.enqueue_resume(&id, Uuid::new_v4().to_string())?;
    assert_eq!(message.interrupted_at.as_deref(), Some(interrupted_at));
    assert_eq!(
        store.queued_message(&id, &message.id)?.interrupted_at,
        message.interrupted_at
    );
    store.conn.execute(
        "UPDATE queued_messages SET body=json_set(body,'$.prompt','stale recovery prompt') WHERE id=?1",
        [&message.id],
    )?;
    let claimed = store.claim_queued(&id, Some(&message.id))?.unwrap();
    assert_ne!(claimed.prompt, "stale recovery prompt");
    assert_eq!(claimed.interrupted_at, message.interrupted_at);
    let item = crate::agent::persist_item(
        &mut store,
        &id,
        &serde_json::from_value(json!({
            "type":"message", "id":message.id, "role":"user",
            "content":[{"type":"input_text","text":claimed.prompt}]
        }))?,
    )?
    .unwrap();
    assert_eq!(item["interruptedAt"], interrupted_at);
    assert_eq!(item["text"], claimed.prompt);
    assert!(store.queued(Some(&id))?.is_empty());
    Ok(())
}

#[test]
fn recovery_uses_disconnect_time_and_preserves_user_edits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"kind":"status","threadId":id,"status":"disconnected"}))?;
    let interrupted_at: String = store.conn.query_row(
        "SELECT at FROM events WHERE thread_id=?1 ORDER BY seq DESC LIMIT 1",
        [&id],
        |row| row.get(0),
    )?;
    let (message, _) = store.enqueue_resume(&id, Uuid::new_v4().to_string())?;
    assert_eq!(
        message.interrupted_at.as_deref(),
        Some(interrupted_at.as_str())
    );
    store.edit_queued(&id, &message.id, Some(message.prompt.clone()), None, false)?;
    assert_eq!(
        store.queued_message(&id, &message.id)?.interrupted_at,
        message.interrupted_at
    );
    store.edit_queued(
        &id,
        &message.id,
        Some("Do something else".into()),
        None,
        false,
    )?;
    let claimed = store.claim_queued(&id, Some(&message.id))?.unwrap();
    assert!(claimed.interrupted_at.is_none());
    assert_eq!(claimed.prompt, "Do something else");
    Ok(())
}

#[test]
fn saved_scroll_anchor_survives_restart_and_can_be_cleared() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    assert!(store.thread(&id)?.scroll_anchor.is_none());
    let anchor = json!({"id":"older-message","offset":-12.5});
    store.patch(json!({"id":id,"scroll":1520.0,"scrollAnchor":anchor}))?;
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(
        serde_json::to_value(store.thread(&id)?.scroll_anchor)?,
        anchor
    );
    store.patch(json!({"id":id,"draft":"keep reading"}))?;
    assert_eq!(
        serde_json::to_value(store.thread(&id)?.scroll_anchor)?,
        anchor
    );
    store.patch(json!({"id":id,"scroll":0,"scrollAnchor":null}))?;
    assert!(store.thread(&id)?.scroll_anchor.is_none());
    Ok(())
}

#[test]
fn transcript_pages_include_answer_questions_without_changing_the_cursor() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    for thread in [&id, &other] {
        store.event(&json!({"kind":"item","threadId":thread,"item":{
            "id":"question","threadId":thread,"kind":"question","state":"resolved","text":"選択してください",
            "request":{"id":"question","question":true,"questions":[{"id":"question","question":"選択してください","answer":{"selected":["第一"],"text":"補足"}}]}
        }}))?;
    }
    for index in 0..205 {
        store.event(&json!({"kind":"item","threadId":id,"item":{
            "id":format!("message-{index}"),"threadId":id,"kind":"assistant","text":"reply","state":"complete"
        }}))?;
    }
    for answer in [
        json!({"id":"answer-explicit","answerTo":"question"}),
        json!({"id":"answer-question"}),
    ] {
        store.event(&json!({"kind":"item","threadId":id,"item":{
            "id":answer["id"],"answerTo":answer["answerTo"],"threadId":id,"kind":"user","text":"transport","state":"complete"
        }}))?;
    }
    let page = store.transcript_page(&id, None)?;
    assert_eq!(page["items"].as_array().unwrap().len(), 100);
    assert_eq!(page["related"].as_array().unwrap().len(), 1);
    assert_eq!(page["related"][0]["id"], "question");
    assert_eq!(page["related"][0]["threadId"], id);
    assert_eq!(
        page["related"][0]["request"]["questions"][0]["answer"]["selected"],
        json!(["第一"])
    );
    assert_eq!(page["before"], page["items"][0]["seq"]);
    let earlier = store.transcript_page(&id, page["before"].as_i64())?;
    assert!(earlier["related"].as_array().unwrap().is_empty());
    assert!(
        earlier["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["seq"].as_i64().unwrap() < page["before"].as_i64().unwrap())
    );
    let plan: Vec<String> = store.conn.prepare("EXPLAIN QUERY PLAN SELECT body FROM items WHERE thread_id=?1 AND id IN (SELECT value FROM json_each(?2)) AND json_extract(body,'$.kind')='question'")?
        .query_map(rusqlite::params![id, "[\"question\"]"], |row| row.get(3))?.collect::<rusqlite::Result<_>>()?;
    assert!(
        plan.iter()
            .any(|line| line.contains("thread_id=? AND id=?")),
        "{plan:?}"
    );
    Ok(())
}

#[test]
fn startup_snapshot_surfaces_buried_open_alerts_outside_latest_transcript_page() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;

    // Add two open alerts and one already-resolved alert, plus an alert on another thread.
    for (item_id, state, text) in [
        (
            "alert-1",
            "complete",
            "Reminder: check nightly build failures",
        ),
        ("alert-resolved", "resolved", "Already dismissed"),
        ("alert-2", "complete", "Worktree is dirty; left in place"),
    ] {
        store.event(&json!({"kind":"item","threadId":id,"item":{
            "id":item_id,"threadId":id,"kind":"system","text":text,"state":state
        }}))?;
    }
    store.event(&json!({"kind":"item","threadId":other,"item":{
        "id":"other-alert","threadId":other,"kind":"system","text":"Other thread alert","state":"complete"
    }}))?;

    // Bury the alerts more than 150 messages back (outside the latest 100-item page).
    for index in 0..160 {
        store.event(&json!({"kind":"item","threadId":id,"item":{
            "id":format!("msg-{index}"),"threadId":id,"kind":"assistant","text":format!("Turn {index}"),"state":"complete"
        }}))?;
    }

    // The latest 100-item transcript page does not contain the buried alerts,
    // while `startup_snapshot` carries both open alert items alongside `alerts`.
    let page = store.transcript_page(&id, None)?;
    let page_items = page["items"].as_array().unwrap();
    assert_eq!(page_items.len(), 100);
    assert!(
        page_items
            .iter()
            .all(|item| item["id"] != "alert-1" && item["id"] != "alert-2")
    );

    let snapshot = store.startup_snapshot()?;
    assert_eq!(snapshot["alerts"][&id], 2);
    let thread_alerts: Vec<&Value> = snapshot["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["threadId"] == id && item["kind"] == "system")
        .collect();
    assert_eq!(
        thread_alerts
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["alert-1", "alert-2"]
    );
    assert!(thread_alerts.iter().all(|item| item["seq"].is_i64()));
    assert!(thread_alerts[0]["seq"].as_i64() < thread_alerts[1]["seq"].as_i64());

    // Dismissing buried alerts removes them from `startup_snapshot` and lowers `alert_counts`.
    store.dismiss_alert(&id, "alert-1")?;
    let after_one = store.startup_snapshot()?;
    assert_eq!(after_one["alerts"][&id], 1);
    assert_eq!(
        after_one["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["threadId"] == id && item["kind"] == "system")
            .map(|item| item["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["alert-2"]
    );

    store.dismiss_alert(&id, "alert-2")?;
    let after_all = store.startup_snapshot()?;
    assert!(after_all["alerts"].get(&id).is_none());
    assert!(
        after_all["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["threadId"] != id || item["kind"] != "system")
    );
    assert_eq!(store.alert_counts()?.get(&other), Some(&1));
    Ok(())
}

#[test]
fn live_item_sequences_match_pages_and_survive_updates() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let mut first =
        json!({"id":"reply","threadId":id,"kind":"assistant","state":"running","text":"First"});
    store.event(&json!({"threadId":id,"kind":"item","item":first}))?;
    store.set_item_seq(&mut first)?;
    let original_seq = first["seq"].as_i64().unwrap();
    let mut second =
        json!({"id":"reply","threadId":other,"kind":"assistant","state":"complete","text":"Other"});
    store.event(&json!({"threadId":other,"kind":"item","item":second}))?;
    store.set_item_seq(&mut second)?;
    assert!(second["seq"].as_i64().unwrap() > original_seq);
    let mut updated =
        json!({"id":"reply","threadId":id,"kind":"assistant","state":"complete","text":"Finished"});
    store.event(&json!({"threadId":id,"kind":"item","item":updated}))?;
    updated["seq"] = json!(i64::MAX);
    store.set_item_seq(&mut updated)?;
    assert_eq!(updated["seq"], original_seq);
    let page = store.transcript_page(&id, None)?;
    assert_eq!(page["items"][0]["seq"], updated["seq"]);
    assert_eq!(page["items"][0]["text"], updated["text"]);
    assert_eq!(page["items"][0]["state"], updated["state"]);
    assert!(store.snapshot()?["items"][0]["seq"].is_null());
    let mut missing = json!({"threadId":id,"id":"missing"});
    assert!(store.set_item_seq(&mut missing).is_err());
    let mut query = store
        .conn
        .prepare("SELECT seq FROM items WHERE thread_id=?1 AND id=?2")?;
    assert_eq!(
        query.query_row(rusqlite::params![id, "reply"], |row| row.get::<_, i64>(0))?,
        original_seq
    );
    assert_eq!(query.get_status(StatementStatus::FullscanStep), 0);
    assert!(query.get_status(StatementStatus::VmStep) < 50);
    Ok(())
}

#[test]
fn streamed_progress_updates_items_without_logging_events() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let events = |store: &Store| -> Result<i64> {
        Ok(store.conn.query_row(
            "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='item'",
            [&id],
            |row| row.get(0),
        )?)
    };
    let item = |state: &str, text: &str| json!({"threadId":id,"kind":"item","item":{"id":"reply","threadId":id,"kind":"assistant","state":state,"text":text,"at":"2026-01-01T00:00:00.000Z"}});
    store.event(&item("running", ""))?;
    let mut first = json!({"threadId":id,"id":"reply"});
    store.set_item_seq(&mut first)?;
    let mut text = String::new();
    for _ in 0..100 {
        text.push_str("word ");
        let mut update = item("running", &text);
        update["item"]["at"] = json!("2026-01-01T00:00:09.000Z");
        store.event(&update)?;
    }
    assert_eq!(events(&store)?, 1);
    let page = store.transcript_page(&id, None)?;
    assert_eq!(page["items"][0]["text"], text);
    assert_eq!(page["items"][0]["at"], "2026-01-01T00:00:00.000Z");
    assert_eq!(page["items"][0]["seq"], first["seq"]);
    store.event(&item("complete", "done"))?;
    store.event(&item("running", "late"))?;
    assert_eq!(
        events(&store)?,
        3,
        "a completed item is never updated in place"
    );
    let tool = |arguments: Value| json!({"threadId":id,"kind":"item","item":{"id":"call","threadId":id,"kind":"tool","state":"running","text":"bash","tool":{"name":"bash","arguments":arguments}}});
    store.event(&tool(json!("")))?;
    store.event(&tool(json!("{\"command\":\"l")))?;
    assert_eq!(events(&store)?, 4);
    store.event(&tool(json!({"command":"ls"})))?;
    assert_eq!(events(&store)?, 5, "complete tool arguments are logged");
    Ok(())
}

#[test]
fn pruning_streamed_snapshots_keeps_first_and_final_events() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"reply","threadId":id,"kind":"assistant","state":"running","text":""}}))?;
    for text in ["a", "ab", "abc"] {
        store.conn.execute(
            "INSERT INTO events(thread_id,body) VALUES(?1,?2)",
            rusqlite::params![
                id,
                json!({"threadId":id,"kind":"item","item":{"id":"reply","threadId":id,"kind":"assistant","state":"running","text":text}}).to_string()
            ],
        )?;
    }
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"reply","threadId":id,"kind":"assistant","state":"complete","text":"abc"}}))?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"call","threadId":id,"kind":"tool","state":"running","text":"bash","tool":{"name":"bash","arguments":""}}}))?;
    for arguments in [json!("{\"command\""), json!({"command":"ls"})] {
        store.conn.execute(
            "INSERT INTO events(thread_id,body) VALUES(?1,?2)",
            rusqlite::params![
                id,
                json!({"threadId":id,"kind":"item","item":{"id":"call","threadId":id,"kind":"tool","state":"running","text":"bash","tool":{"name":"bash","arguments":arguments}}}).to_string()
            ],
        )?;
    }
    let texts = |store: &Store| -> Result<Vec<Value>> {
        crate::store::rows(
            &store.conn,
            "SELECT json_quote(json_extract(body,'$.item.text')) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='item' ORDER BY seq",
            [&id],
        )
    };
    assert_eq!(texts(&store)?.len(), 8);
    let (after, last) = store
        .streamed_snapshot_backlog()?
        .context("prune is pending")?;
    assert_eq!(after, 0);
    let stale: Vec<i64> = store
        .streamed_snapshots(after, last)?
        .into_iter()
        .map(|(seq, _)| seq)
        .collect();
    assert_eq!(store.delete_events(&stale)?, 4);
    assert_eq!(
        texts(&store)?,
        vec![json!(""), json!("abc"), json!("bash"), json!("bash")]
    );
    let arguments = crate::store::rows(
        &store.conn,
        "SELECT json_extract(body,'$.item.tool.arguments') FROM events WHERE thread_id=?1 AND json_extract(body,'$.item.id')='call' ORDER BY seq DESC LIMIT 1",
        [&id],
    )?;
    assert_eq!(arguments, vec![json!({"command":"ls"})]);
    store.record_streamed_snapshot_prune(last - 1, false)?;
    assert_eq!(store.streamed_snapshot_backlog()?, Some((last - 1, last)));
    store.record_streamed_snapshot_prune(last, true)?;
    assert_eq!(store.streamed_snapshot_backlog()?, None);
    Ok(())
}

#[test]
fn startup_snapshot_only_loads_attention_items_and_active_tools_and_preserves_history() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
    for (item, kind, state) in [
        ("alert", "system", "complete"),
        ("dismissed", "system", "resolved"),
        ("approval", "approval", "pending"),
        ("resolved", "approval", "resolved"),
        ("pending-tool", "tool", "pending"),
        ("running-tool", "tool", "running"),
    ] {
        store.event(&json!({"threadId":id,"kind":"item","item":{
            "id":item,"threadId":id,"kind":kind,"state":state,"text":item
        }}))?;
    }
    let question = store.ask_question(&other, json!({"questions":[{"question":"Continue?"}]}))?;
    store.event(&json!({"threadId":other,"kind":"item","item":{
        "id":"running-tool","threadId":other,"kind":"tool","state":"running","text":"Other call"
    }}))?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(100) UNION ALL SELECT x+1 FROM n WHERE x<10099)
        INSERT INTO items SELECT ?1,cast(x AS TEXT),json_object('id',cast(x AS TEXT),'threadId',?1,'kind','tool','state','complete','text',?2),x FROM n",
        rusqlite::params![id, "x".repeat(1024)],
    )?;
    let before = store.snapshot()?;
    let startup = store.startup_snapshot()?;
    assert_eq!(startup["threads"], before["threads"]);
    assert_eq!(startup["queued"], before["queued"]);
    assert!(
        startup.get("activity").is_none(),
        "edit totals load after startup"
    );
    assert_eq!(json!(store.edit_activity(None)?), before["activity"]);
    assert_eq!(startup["alerts"], before["alerts"]);
    let items = startup["items"].as_array().unwrap();
    assert_eq!(items.len(), 6);
    for item in [
        "alert",
        "approval",
        &question.id,
        "pending-tool",
        "running-tool",
    ] {
        assert!(items.iter().any(|value| value["id"] == item));
    }
    assert!(items.iter().all(|item| item["seq"].is_i64()));
    assert!(
        items
            .windows(2)
            .all(|pair| pair[0]["seq"].as_i64() < pair[1]["seq"].as_i64())
    );
    assert_eq!(store.snapshot()?, before);
    let page = store.transcript_page(&id, None)?;
    let page_items = page["items"].as_array().unwrap();
    assert_eq!(page_items.len(), 100);
    assert!(page_items.iter().all(|item| item["state"] == "complete"));
    for item in ["pending-tool", "running-tool"] {
        store.event(&json!({"threadId":id,"kind":"item","item":{
            "id":item,"threadId":id,"kind":"tool","state":"complete","text":"Finished"
        }}))?;
    }
    let completed = store.startup_snapshot()?;
    let tools: Vec<_> = completed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "tool")
        .collect();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["threadId"], other);
    assert_eq!(tools[0]["state"], "running");
    assert_eq!(store.transcript_page(&id, None)?, page);
    assert_eq!(
        store.snapshot()?["items"].as_array().unwrap().len(),
        before["items"].as_array().unwrap().len()
    );
    Ok(())
}

#[test]
fn transcript_pages_cover_history_once_in_order_with_stable_cursors() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    assert_eq!(store.transcript_page(&id, None)?["items"], json!([]));
    assert!(store.transcript_page(&id, None)?["before"].is_null());
    assert!(store.transcript_page("missing", None).is_err());
    for index in 0..205 {
        store.event(&json!({"threadId":id,"kind":"item","item":{
            "id":format!("item-{index}"),"threadId":id,"kind":"user","state":"complete","text":format!("Message {index}")
        }}))?;
    }
    store.event(&json!({"threadId":other,"kind":"item","item":{
        "id":"unrelated","threadId":other,"kind":"user","state":"complete","text":"Other thread"
    }}))?;
    let first = store.transcript_page(&id, None)?;
    let first_items = first["items"].as_array().unwrap();
    assert_eq!(first["threadId"], id);
    assert_eq!(first_items.len(), 100);
    assert_eq!(first_items[0]["id"], "item-105");
    assert_eq!(first_items[99]["id"], "item-204");
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"item-0","threadId":id,"kind":"user","state":"complete","text":"Updated first message"
    }}))?;
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"new","threadId":id,"kind":"user","state":"complete","text":"New message"
    }}))?;
    let second = store.transcript_page(&id, first["before"].as_i64())?;
    let third = store.transcript_page(&id, second["before"].as_i64())?;
    assert_eq!(second["items"].as_array().unwrap().len(), 100);
    assert_eq!(third["items"].as_array().unwrap().len(), 5);
    assert!(third["before"].is_null());
    assert_eq!(third["items"][0]["text"], "Updated first message");
    let all: Vec<_> = [&third, &second, &first]
        .into_iter()
        .flat_map(|page| page["items"].as_array().unwrap())
        .collect();
    for (index, item) in all.iter().enumerate() {
        assert_eq!(item["id"], format!("item-{index}"));
        assert_eq!(item["threadId"], id);
    }
    assert!(
        all.windows(2)
            .all(|pair| pair[0]["seq"].as_i64() < pair[1]["seq"].as_i64())
    );
    assert_eq!(store.transcript_page(&id, None)?["items"][99]["id"], "new");
    assert!(store.transcript_page(&id, Some(0))?["before"].is_null());
    assert!(store.transcript_page(&id, None)?["latestReplyId"].is_null());
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"reply","threadId":id,"kind":"assistant","state":"complete","text":"Ready","reply":true
    }}))?;
    assert_eq!(store.transcript_page(&id, None)?["latestReplyId"], "reply");
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"notification","threadId":id,"kind":"assistant","state":"complete","text":"Update","notification":true
    }}))?;
    assert_eq!(
        store.transcript_page(&id, None)?["latestReplyId"],
        "notification"
    );
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"peer-reply","threadId":id,"kind":"assistant","state":"complete","text":"Peer result"
    }}))?;
    assert_eq!(
        store.transcript_page(&id, None)?["latestReplyId"],
        "notification"
    );
    Ok(())
}

#[test]
fn lean_transcript_page_omits_completed_tool_output_and_keeps_default_full() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;

    let big_output = "hello é world\n".repeat(1500);
    let plan_output = json!({"id": "plan-1", "title": "Plan", "summary": "Summary"}).to_string();
    let brief_output = json!({"id": "brief-1", "title": "Brief", "summary": "Summary"}).to_string();

    store.event(&json!({"threadId": id, "kind": "item", "item": {
        "id": "reply-old",
        "threadId": id,
        "kind": "assistant",
        "state": "complete",
        "text": "Earlier reply",
        "reply": true
    }}))?;
    for i in 0..105 {
        store.event(&json!({"threadId": id, "kind": "item", "item": {
            "id": format!("pad-{i}"),
            "threadId": id,
            "kind": "reasoning",
            "state": "complete",
            "text": "thinking"
        }}))?;
    }
    store.event(&json!({"threadId": id, "kind": "item", "item": {
        "id": "bash-done",
        "threadId": id,
        "kind": "tool",
        "state": "complete",
        "text": format!("bash {{\"command\":\"ls\"}}\n{big_output}"),
        "tool": {"name": "bash", "arguments": {"command": "ls"}, "output": big_output, "exitCode": 0}
    }}))?;
    store.event(&json!({"threadId": id, "kind": "item", "item": {
        "id": "bash-empty",
        "threadId": id,
        "kind": "tool",
        "state": "complete",
        "text": "bash {\"command\":\"true\"}",
        "tool": {"name": "bash", "arguments": {"command": "true"}, "output": "", "exitCode": 0}
    }}))?;
    store.event(&json!({"threadId": id, "kind": "item", "item": {
        "id": "bash-running",
        "threadId": id,
        "kind": "tool",
        "state": "running",
        "text": "bash {\"command\":\"sleep\"}\nstreaming...",
        "tool": {"name": "bash", "arguments": {"command": "sleep"}, "output": "streaming..."}
    }}))?;
    store.event(&json!({"threadId": id, "kind": "item", "item": {
        "id": "plan-call",
        "threadId": id,
        "kind": "tool",
        "state": "complete",
        "text": format!("create_plan {{}}\n{plan_output}"),
        "tool": {"name": "create_plan", "arguments": {}, "output": plan_output}
    }}))?;
    store.event(&json!({"threadId": id, "kind": "item", "item": {
        "id": "brief-call",
        "threadId": id,
        "kind": "tool",
        "state": "complete",
        "text": format!("create_brief {{}}\n{brief_output}"),
        "tool": {"name": "create_brief", "arguments": {}, "output": brief_output}
    }}))?;
    let pr_output = json!({
        "pr": {"url": "https://github.com/acme/repo/pull/138", "state": "OPEN"},
        "checks": "x".repeat(4000)
    })
    .to_string();
    store.event(&json!({"threadId": id, "kind": "item", "item": {
        "id": "pr-status-no-url-arg",
        "threadId": id,
        "kind": "tool",
        "state": "complete",
        "text": format!("pr_status {{}}\n{pr_output}"),
        "tool": {"name": "pr_status", "arguments": {}, "output": pr_output}
    }}))?;

    // Default (`lean = false`) preserves full tool.output and text for backwards compatibility.
    let full = store.transcript_page(&id, None)?;
    assert_eq!(full["latestReplyId"], "reply-old");
    let full_items = full["items"].as_array().unwrap();
    let full_bash = full_items.iter().find(|i| i["id"] == "bash-done").unwrap();
    assert_eq!(full_bash["tool"]["output"], big_output);
    assert!(full_bash["tool"]["outputBytes"].is_null());

    // Lean mode strips completed tool.output + duplicate text and records exact UTF-8 byte length.
    let lean = store.transcript_page_with_options(&id, None, false, true)?;
    assert_eq!(lean["latestReplyId"], "reply-old");
    let lean_items = lean["items"].as_array().unwrap();
    let lean_bash = lean_items.iter().find(|i| i["id"] == "bash-done").unwrap();
    assert!(lean_bash["tool"]["output"].is_null());
    assert_eq!(lean_bash["tool"]["outputBytes"], json!(big_output.len()));
    assert_eq!(lean_bash["text"], "");
    assert_eq!(lean_bash["tool"]["exitCode"], 0);
    assert_eq!(lean_bash["tool"]["arguments"]["command"], "ls");
    assert!(
        serde_json::to_vec(&lean)?.len() < serde_json::to_vec(&full)?.len() / 2,
        "lean page must be substantially smaller than full page"
    );

    // Empty output, running tools, and create_plan/create_brief stay unstripped.
    let lean_empty = lean_items.iter().find(|i| i["id"] == "bash-empty").unwrap();
    assert_eq!(lean_empty["tool"]["output"], "");
    assert!(lean_empty["tool"]["outputBytes"].is_null());

    let lean_running = lean_items
        .iter()
        .find(|i| i["id"] == "bash-running")
        .unwrap();
    assert_eq!(lean_running["tool"]["output"], "streaming...");
    assert!(lean_running["tool"]["outputBytes"].is_null());

    let lean_plan = lean_items.iter().find(|i| i["id"] == "plan-call").unwrap();
    assert_eq!(lean_plan["tool"]["output"], plan_output);
    let lean_brief = lean_items.iter().find(|i| i["id"] == "brief-call").unwrap();
    assert_eq!(lean_brief["tool"]["output"], brief_output);

    // PR tool calls whose URL came only from tool.output preserve `tool.prUrl` while stripping output.
    let lean_pr = lean_items
        .iter()
        .find(|i| i["id"] == "pr-status-no-url-arg")
        .unwrap();
    assert!(lean_pr["tool"]["output"].is_null());
    assert_eq!(lean_pr["tool"]["outputBytes"], json!(pr_output.len()));
    assert_eq!(
        lean_pr["tool"]["prUrl"],
        "https://github.com/acme/repo/pull/138"
    );
    assert_eq!(
        store.tool_output(&id, "pr-status-no-url-arg")?.as_deref(),
        Some(pr_output.as_str())
    );

    // Single-item lazy fetch returns full stored output and None for non-tool / missing items.
    assert_eq!(
        store.tool_output(&id, "bash-done")?.as_deref(),
        Some(big_output.as_str())
    );
    assert_eq!(store.tool_output(&id, "bash-empty")?.as_deref(), Some(""));
    assert_eq!(store.tool_output(&id, "pad-0")?, None);
    assert_eq!(store.tool_output(&id, "no-such-item")?, None);

    // When a newer reply is within the latest 100 items, latestReplyId resolves from the page.
    store.event(&json!({"threadId": id, "kind": "item", "item": {
        "id": "reply-new",
        "threadId": id,
        "kind": "assistant",
        "state": "complete",
        "text": "Latest reply",
        "reply": true
    }}))?;
    assert_eq!(
        store.transcript_page_with_options(&id, None, false, true)?["latestReplyId"],
        "reply-new"
    );

    // `transcript_range` and `transcript_item` share the exact same lean projection as
    // `transcript_page`, keeping `lean = false` full by default for backwards compatibility.
    let full_range = store.transcript_range(&id, 0, None)?;
    let full_range_items = full_range["items"].as_array().unwrap();
    let full_range_bash = full_range_items
        .iter()
        .find(|i| i["id"] == "bash-done")
        .unwrap();
    assert_eq!(full_range_bash["tool"]["output"], big_output);
    assert!(full_range_bash["tool"]["outputBytes"].is_null());

    let lean_range = store.transcript_range_with_options(&id, 0, None, true)?;
    let lean_range_items = lean_range["items"].as_array().unwrap();
    let lean_page = store.transcript_page_with_options(&id, None, false, true)?;
    let lean_page_items = lean_page["items"].as_array().unwrap();
    for item_id in [
        "bash-done",
        "bash-empty",
        "bash-running",
        "plan-call",
        "brief-call",
        "pr-status-no-url-arg",
    ] {
        let from_page = lean_page_items.iter().find(|i| i["id"] == item_id).unwrap();
        let from_range = lean_range_items
            .iter()
            .find(|i| i["id"] == item_id)
            .unwrap();
        assert_eq!(
            from_range, from_page,
            "lean transcript_range must match lean transcript_page for {item_id}"
        );
        let from_item = store.transcript_item_with_options(&id, item_id, true)?;
        assert_eq!(
            &from_item["items"][0], from_page,
            "lean transcript_item must match lean transcript_page for {item_id}"
        );
    }
    let full_item = store.transcript_item(&id, "bash-done")?;
    assert_eq!(full_item["items"][0]["tool"]["output"], big_output);
    assert!(full_item["items"][0]["tool"]["outputBytes"].is_null());
    Ok(())
}

#[test]
fn startup_migration_skips_event_bodies_when_timestamps_are_present() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"message","threadId":id,"kind":"user","state":"complete","text":"Preserve me"
    }}))?;
    let before = store.transcript_page(&id, None)?;
    store.conn.execute_batch(
        "PRAGMA user_version=0;
        DROP INDEX events_kind_thread;
        UPDATE events SET body='unread malformed event';
        CREATE INDEX events_kind_thread ON events(thread_id);",
    )?;
    store.migrate_startup_indexes()?;
    assert_eq!(store.transcript_page(&id, None)?, before);
    assert_eq!(
        store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
        2
    );
    store.conn.execute_batch(
        "PRAGMA user_version=0;
        UPDATE items SET body=json_remove(body,'$.at');",
    )?;
    let error = store.migrate_startup_indexes().unwrap_err();
    assert!(format!("{error:#}").contains("malformed JSON"));
    assert_eq!(
        store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn startup_migration_rolls_back_timestamps_indexes_and_version_together() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"message","threadId":id,"kind":"user","state":"complete","text":"Preserve me"
    }}))?;
    store.conn.execute_batch(
        "PRAGMA user_version=0;
        DROP INDEX items_thread_seq;
        DROP INDEX items_running_messages;
        DROP INDEX items_active_tools;
        DROP INDEX items_pending_questions;
        UPDATE items SET body=json_remove(body,'$.at');
        UPDATE threads SET body=json_remove(body,'$.lastUsedAt');
        CREATE TRIGGER reject_migration BEFORE UPDATE ON threads BEGIN SELECT RAISE(ABORT,'migration blocked'); END;",
    )?;
    let before = store.snapshot()?;
    drop(store);
    let error = Store::open(root.path())
        .err()
        .context("Migration must fail")?;
    assert!(format!("{error:#}").contains("migration blocked"));
    let conn = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
        0
    );
    assert_eq!(conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name IN ('items_thread_seq','items_running_messages','items_active_tools','items_pending_questions')", [], |row| row.get::<_, i64>(0))?, 0);
    let body: String = conn.query_row("SELECT body FROM items", [], |row| row.get(0))?;
    assert_eq!(serde_json::from_str::<Value>(&body)?, before["items"][0]);
    conn.execute_batch("DROP TRIGGER reject_migration;")?;
    drop(conn);
    let store = Store::open(root.path())?;
    assert_eq!(
        store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
        2
    );
    assert!(store.snapshot()?["items"][0]["at"].is_string());
    assert!(!store.thread(&id)?.last_used_at.is_empty());
    store.conn.execute_batch(
        "UPDATE items SET body=json_remove(body,'$.at');
        CREATE TRIGGER reject_second_backfill BEFORE UPDATE ON items BEGIN SELECT RAISE(ABORT,'backfill repeated'); END;",
    )?;
    drop(store);
    let store = Store::open(root.path())?;
    assert!(store.snapshot()?["items"][0]["at"].is_null());
    assert_eq!(store.snapshot()?["items"][0]["text"], "Preserve me");
    Ok(())
}

#[test]
fn restart_skips_already_paused_threads_and_preserves_scheduled_sleep() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let pending = create(&mut store, root.path())?;
    let sleep = json!({"until":"2099-01-01T00:00:00Z","reminder":"Resume","pending":false});
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.sleep',json(?2),'$.retireOnIdle',json('true')) WHERE id=?1",
        rusqlite::params![id, sleep.to_string()],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.sleep',json(?2),'$.sleep.pending',json('true')) WHERE id=?1",
        rusqlite::params![pending, sleep.to_string()],
    )?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(serde_json::to_value(store.thread(&id)?.sleep)?, sleep);
    assert!(!store.thread(&id)?.queue_paused);
    assert!(!store.thread(&id)?.retire_on_idle);
    assert!(store.thread(&pending)?.sleep.is_none());
    assert!(!store.thread(&pending)?.queue_paused);
    store.conn.execute_batch(
        "CREATE TRIGGER reject_noop_thread_update BEFORE UPDATE ON threads BEGIN SELECT RAISE(ABORT,'thread unnecessarily rewritten'); END;",
    )?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(serde_json::to_value(store.thread(&id)?.sleep)?, sleep);
    Ok(())
}

#[test]
fn startup_queries_use_partial_and_ordered_indexes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000)
        INSERT INTO items SELECT ?1,cast(x AS TEXT),json_object('id',cast(x AS TEXT),'threadId',?1,'kind','tool','state','complete','text',?2),x FROM n",
        rusqlite::params![id, "x".repeat(1024)],
    )?;
    for (sql, index) in [
        (
            "UPDATE items SET body=json_set(body,'$.state','complete','$.doneAt',coalesce(json_extract(body,'$.doneAt'),json_extract(body,'$.at'))) WHERE json_extract(body,'$.kind') IN ('reasoning','assistant') AND json_extract(body,'$.state')='running'",
            "items_running_messages",
        ),
        (
            "UPDATE items SET body=json_set(
                CASE WHEN json_type(body,'$.tool')='object' THEN
                    json_set(body,'$.tool.output',coalesce(json_extract(body,'$.tool.output') || char(10) || char(10),'') || 'Tool call interrupted before River Pilot restarted.')
                ELSE body END,
                '$.state','complete',
                '$.doneAt',coalesce(json_extract(body,'$.doneAt'),json_extract(body,'$.at'))
            ) WHERE json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running')",
            "items_active_tools",
        ),
        (
            "SELECT body FROM items WHERE json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved'",
            "items_active_alerts",
        ),
        (
            "SELECT body FROM items WHERE json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'",
            "items_pending_approvals",
        ),
        (
            "SELECT body FROM items INDEXED BY items_pending_questions WHERE json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending'",
            "items_pending_questions",
        ),
        (
            "SELECT body,seq FROM items WHERE json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running')",
            "items_active_tools",
        ),
    ] {
        let plan: String = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
            .query_map([], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .join("\n");
        assert!(plan.contains(index), "{plan}");
        let mut query = store.conn.prepare(sql)?;
        assert!(query.query([])?.next()?.is_none());
        assert_eq!(query.get_status(StatementStatus::FullscanStep), 0);
        assert!(query.get_status(StatementStatus::VmStep) < 100);
    }
    let mut alerts = store.conn.prepare(
        "UPDATE items INDEXED BY items_active_alerts SET body=json_set(body,'$.state','resolved') WHERE thread_id=?1 AND json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved' RETURNING body",
    )?;
    assert!(alerts.query([&id])?.next()?.is_none());
    assert_eq!(alerts.get_status(StatementStatus::FullscanStep), 0);
    assert!(alerts.get_status(StatementStatus::VmStep) < 100);
    for before in [10001, 5001, 101] {
        let mut query = store.conn.prepare(
            "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 AND seq<?2 ORDER BY seq DESC LIMIT 100",
        )?;
        let items = query
            .query_map(rusqlite::params![id, before], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(items.len(), 100);
        assert_eq!(query.get_status(StatementStatus::FullscanStep), 0);
        assert_eq!(query.get_status(StatementStatus::Sort), 0);
        assert!(query.get_status(StatementStatus::VmStep) < 1500);
    }
    Ok(())
}

#[test]
fn thread_instructions_survive_restart_and_reject_stale_updates() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let instructions = "このスレッドでは、毎回の作業後に検証結果を報告する。";
    store.update_instructions(&id, "", None, Some(instructions), None)?;
    assert!(
        store
            .update_instructions(&id, "", None, Some("stale draft"), None)
            .is_err()
    );
    assert!(store.thread(&other)?.instructions.is_empty());
    drop(store);
    let mut reopened = Store::open(root.path())?;
    assert_eq!(reopened.thread(&id)?.instructions, instructions);
    reopened.update_instructions(&id, instructions, None, Some(""), None)?;
    assert!(reopened.thread(&id)?.instructions.is_empty());
    assert!(
        reopened
            .update_instructions(&id, instructions, None, Some("stale restore"), None)
            .is_err()
    );
    Ok(())
}

#[test]
fn scratchpad_saves_with_revision_checks_and_a_size_cap() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    assert_eq!(store.thread(&id)?.scratchpad_revision, 0);
    let saved = store.set_scratchpad(&id, "- waiting on CI for PR #12", 0)?;
    assert_eq!(saved.scratchpad, "- waiting on CI for PR #12");
    assert_eq!(saved.scratchpad_revision, 1);
    let stale = store
        .set_scratchpad(&id, "overwrite", 0)
        .expect_err("stale revision");
    assert!(format!("{stale:#}").contains("revision 1"));
    assert_eq!(store.thread(&id)?.scratchpad, "- waiting on CI for PR #12");
    let oversized = "x".repeat(crate::store::SCRATCHPAD_MAX_BYTES + 1);
    assert!(store.set_scratchpad(&id, &oversized, 1).is_err());
    assert_eq!(store.thread(&id)?.scratchpad_revision, 1);
    let exact = "y".repeat(crate::store::SCRATCHPAD_MAX_BYTES);
    assert_eq!(store.set_scratchpad(&id, &exact, 1)?.scratchpad_revision, 2);
    drop(store);
    let mut reopened = Store::open(root.path())?;
    assert_eq!(reopened.thread(&id)?.scratchpad, exact);
    assert_eq!(reopened.set_scratchpad(&id, "", 2)?.scratchpad_revision, 3);
    assert!(reopened.thread(&id)?.scratchpad.is_empty());
    Ok(())
}

#[test]
fn welcome_waits_for_an_explicit_working_folder() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let pending = store.welcome()?;
    assert!(store.initialize_welcome(|| Ok(None))?.is_none());
    assert!(store.threads()?.is_empty());
    assert!(
        store
            .initialize_welcome(|| Ok(Some(PathBuf::from("/"))))
            .is_err()
    );
    assert!(store.threads()?.is_empty());
    assert_eq!(store.welcome()?, pending);
    drop(store);
    let mut store = Store::open(root.path())?;
    assert!(store.initialize_welcome(|| Ok(None))?.is_none());
    let cwd = root.path().join("chosen");
    fs_err::create_dir(&cwd)?;
    let id = store
        .initialize_welcome(|| Ok(Some(cwd.clone())))?
        .context("welcome initialized")?;
    assert_eq!(
        store.thread(&id)?.cwd,
        fs_err::canonicalize(&cwd)?.to_string_lossy()
    );
    assert_eq!(store.threads()?.len(), 1);
    assert!(store.queued(None)?.is_empty());
    assert!(
        store
            .initialize_welcome(|| panic!("already initialized"))?
            .is_none()
    );
    Ok(())
}

#[test]
fn welcome_is_durable_and_dismissal_preserves_the_greeting() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    store.initialize_welcome(|| Ok(Some(root.path().to_path_buf())))?;
    let welcome = store.welcome()?;
    let id = welcome["threadId"].as_str().context("welcome thread")?;
    assert!(!welcome["dismissed"].as_bool().unwrap());
    assert_eq!(store.threads()?.len(), 1);
    assert_eq!(store.thread(id)?.status, Status::Idle);
    let before = store.snapshot()?["items"].clone();
    assert_eq!(before.as_array().unwrap().len(), 1);
    let history = store.history(id)?;
    assert_eq!(history.active.len(), 1);
    let message = serde_json::to_value(&history.active[0])?;
    assert_eq!(message["role"], "assistant");
    assert_eq!(message["content"][0]["text"], before[0]["text"]);
    store.dismiss_welcome()?;
    drop(store);
    let mut store = Store::open(root.path())?;
    store.initialize_welcome(|| Ok(Some(root.path().to_path_buf())))?;
    assert_eq!(store.welcome()?["threadId"], id);
    assert_eq!(store.welcome()?["dismissed"], true);
    assert_eq!(store.threads()?.len(), 1);
    assert_eq!(store.snapshot()?["items"], before);
    Ok(())
}

#[test]
fn welcome_dismisses_on_successful_provider_response_and_survives_reopen() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    store.initialize_welcome(|| Ok(Some(root.path().to_path_buf())))?;
    let welcome = store.welcome()?;
    let id = create(&mut store, root.path())?;
    assert_ne!(welcome["threadId"], id);
    assert_eq!(welcome["dismissed"], false);
    for event in [
        json!({"kind":"status","status":"running","turn":true}),
        json!({"kind":"usage","used":100,"window":1000,"trigger":900,"estimated":true}),
        json!({"kind":"status","status":"failed"}),
        json!({"kind":"status","status":"idle"}),
    ] {
        let mut event = event;
        event["threadId"] = json!(id);
        store.event(&event)?;
        assert_eq!(store.welcome()?["dismissed"], false);
    }
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.welcome()?["dismissed"], false);
    let success = json!({"kind":"usage","threadId":id,"used":0,"window":1000,"trigger":900,"estimated":false});
    store.event(&success)?;
    assert_eq!(store.welcome()?["dismissed"], true);
    store.event(&success)?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.welcome()?["dismissed"], true);
    assert_eq!(store.welcome()?["threadId"], welcome["threadId"]);
    assert_eq!(
        store
            .history(welcome["threadId"].as_str().unwrap())?
            .active
            .len(),
        1
    );
    Ok(())
}

#[test]
fn welcome_backfills_successful_provider_responses_from_existing_installations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = store
        .initialize_welcome(|| Ok(Some(root.path().to_path_buf())))?
        .unwrap();
    store.conn.execute(
        "INSERT INTO events(thread_id,body) VALUES(?1,?2)",
        rusqlite::params![id, json!({"kind":"usage","threadId":id,"used":100,"window":1000,"trigger":900,"estimated":false}).to_string()],
    )?;
    assert_eq!(store.welcome()?["dismissed"], false);
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.welcome()?["dismissed"], true);
    Ok(())
}

#[test]
fn welcome_does_not_prompt_existing_empty_installations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let conn = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    drop(conn);
    let mut store = Store::open(root.path())?;
    store.initialize_welcome(|| {
        panic!("Existing installations must not resolve the welcome workspace")
    })?;
    assert!(store.threads()?.is_empty());
    assert!(store.welcome()?["threadId"].is_null());
    assert_eq!(store.welcome()?["dismissed"], true);
    Ok(())
}

#[test]
fn welcome_resumes_interrupted_initialization_without_duplicate_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    store.initialize_welcome(|| Ok(Some(root.path().to_path_buf())))?;
    let welcome = store.welcome()?;
    store.conn.execute("UPDATE welcome SET initialized=0", [])?;
    drop(store);
    let mut store = Store::open(root.path())?;
    store.initialize_welcome(|| Ok(Some(root.path().to_path_buf())))?;
    assert_eq!(store.welcome()?, welcome);
    assert_eq!(
        store
            .history(welcome["threadId"].as_str().unwrap())?
            .active
            .len(),
        1
    );
    assert_eq!(store.threads()?.len(), 1);
    assert_eq!(store.snapshot()?["items"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn compaction_state_survives_snapshots_and_clears_when_finished() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running"}))?;
    store.event(&json!({"kind":"compacting","threadId":id,"compacting":true}))?;
    let snapshot = store.snapshot()?;
    let thread = snapshot["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["id"] == id)
        .unwrap();
    assert_eq!(thread["compacting"], true);
    store.event(&json!({"kind":"compacting","threadId":id,"compacting":false}))?;
    assert!(!store.thread(&id)?.compacting);
    for status in ["idle", "failed", "disconnected", "killed"] {
        store.event(&json!({"kind":"compacting","threadId":id,"compacting":true}))?;
        store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
        assert!(!store.thread(&id)?.compacting);
    }
    Ok(())
}

#[test]
fn running_tools_are_published_and_cleared_when_the_turn_ends() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running"}))?;
    store
        .event(&json!({"kind":"tools","threadId":id,"running":["build","test"],"waiting":true}))?;
    assert_eq!(store.thread(&id)?.running_tools, ["build", "test"]);
    assert!(store.thread(&id)?.waiting_on_tools);
    store.event(&json!({"kind":"tools","threadId":id,"running":["test"]}))?;
    assert_eq!(store.thread(&id)?.running_tools, ["test"]);
    for status in ["idle", "failed", "disconnected", "killed"] {
        store.event(&json!({"kind":"tools","threadId":id,"running":["test"]}))?;
        store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
        assert!(store.thread(&id)?.running_tools.is_empty(), "{status}");
        assert!(!store.thread(&id)?.waiting_on_tools, "{status}");
    }
    Ok(())
}

#[test]
fn releasing_sending_messages_requeues_them_paused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let request = store.enqueue(&id, "Run the task".into(), vec![], vec![])?;
    let claimed = store.claim_queued(&id, Some(&request.id))?.unwrap();
    assert_eq!(claimed.state, crate::queue::QueueState::Sending);
    store.release_sending(&id)?;
    let queued = store.queued(Some(&id))?;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].state, crate::queue::QueueState::Queued);
    assert!(store.thread(&id)?.queue_paused);
    Ok(())
}

#[test]
fn dismiss_error_preserves_history_and_keeps_queued_work_paused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let request = store.enqueue(&id, "Run the task".into(), vec![], vec![])?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"id":request.id,"type":"message","role":"user","content":[{"type":"input_text","text":"Run the task"}]}}))?;
    store.enqueue(&id, "Next task".into(), vec![], vec![])?;
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":"error","threadId":id,"kind":"error","state":"complete","text":"Provider rejected the request"}}))?;
    store.pause_queue(&id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"failed"}))?;
    let before = store.snapshot()?;
    let requests: String = store.conn.query_row(
        "SELECT body FROM requests WHERE id=?1",
        [&request.id],
        |row| row.get(0),
    )?;
    assert!(store.thread(&id)?.queue_paused);
    assert_eq!(store.dismiss_error(&id, "error")?.status, Status::Idle);
    assert_eq!(store.dismiss_error(&id, "error")?.status, Status::Idle);
    let after = store.snapshot()?;
    assert_eq!(after["items"], before["items"]);
    assert_eq!(after["queued"], before["queued"]);
    assert!(store.thread(&id)?.queue_paused);
    assert!(store.claim_queued(&id, None)?.is_none());
    let after_request: String = store.conn.query_row(
        "SELECT body FROM requests WHERE id=?1",
        [&request.id],
        |row| row.get(0),
    )?;
    assert_eq!(after_request, requests);
    let dismissals: i64 = store.conn.query_row(
        "SELECT count(*) FROM journal WHERE thread_id=?1 AND kind='error_dismissed'",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(dismissals, 1);
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.thread(&id)?.status, Status::Idle);
    assert!(store.thread(&id)?.queue_paused);
    Ok(())
}

#[test]
fn dismiss_error_does_not_clear_a_newer_error_or_interrupt_a_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    for item in ["older", "newer"] {
        store.event(&json!({"kind":"item","threadId":id,"item":{"id":item,"threadId":id,"kind":"error","state":"complete","text":"Provider rejected the request"}}))?;
    }
    store.event(&json!({"kind":"status","threadId":id,"status":"failed"}))?;
    assert!(store.dismiss_error(&id, "older").is_err());
    assert!(store.dismiss_error(&id, "missing").is_err());
    assert_eq!(store.thread(&id)?.status, Status::Failed);
    for status in [
        Status::Running,
        Status::Waiting,
        Status::Delegating,
        Status::Killed,
    ] {
        store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
        assert_eq!(store.dismiss_error(&id, "newer")?.status, status);
    }
    Ok(())
}

#[test]
fn thread_recency_is_persisted_without_changing_manual_order() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, root.path())?;
    let second = create(&mut store, root.path())?;
    let created = store.thread(&first)?.last_used_at;
    assert_eq!(created.len(), 24);
    assert!(created.ends_with('Z'));
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.lastUsedAt','2000-01-01T00:00:00.000Z') WHERE id=?1",
        [&first],
    )?;
    let touched = store.touch_thread(&first)?;
    assert!(touched.last_used_at >= created);
    assert_eq!(store.threads()?[0].id, first);
    assert_eq!(store.threads()?[1].id, second);
    drop(store);
    let reopened = Store::open(root.path())?;
    assert_eq!(reopened.thread(&first)?.last_used_at, touched.last_used_at);
    assert_eq!(reopened.threads()?[0].id, first);
    Ok(())
}

#[test]
fn thread_recency_tracks_human_work_but_not_peer_requests() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let sender = create(&mut store, root.path())?;
    let before = "2000-01-01T00:00:00.000Z";
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.lastUsedAt',?2) WHERE id=?1",
        rusqlite::params![id, before],
    )?;
    store.enqueue_request(
        &id,
        "Peer work".into(),
        Vec::new(),
        Vec::new(),
        crate::delegation::Caller::Thread { thread: sender },
        None,
    )?;
    assert_eq!(store.thread(&id)?.last_used_at, before);
    store.enqueue(&id, "Human work".into(), Vec::new(), Vec::new())?;
    let sent_at = store.thread(&id)?.last_used_at;
    assert!(sent_at.as_str() > before);
    drop(store);
    assert_eq!(Store::open(root.path())?.thread(&id)?.last_used_at, sent_at);
    Ok(())
}

#[test]
fn thread_recency_ignores_background_updates_and_scroll_autosaves() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let before = "2000-01-01T00:00:00.000Z";
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.lastUsedAt',?2) WHERE id=?1",
        rusqlite::params![id, before],
    )?;
    store
        .patch(json!({"id":id,"scroll":150.0,"draft":"Unsent draft","title":"Generated title"}))?;
    store.set_unread(&id, true)?;
    store.set_setup(&id, None)?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"assistant","threadId":id,"kind":"assistant","state":"running","text":"Streaming"
    }}))?;
    store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
    assert_eq!(store.thread(&id)?.last_used_at, before);
    drop(store);
    assert_eq!(Store::open(root.path())?.thread(&id)?.last_used_at, before);
    Ok(())
}

#[test]
fn thread_recency_changes_only_when_entering_retired() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let before = "2000-01-01T00:00:00.000Z";
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.lastUsedAt',?2) WHERE id=?1",
        rusqlite::params![id, before],
    )?;
    let backlog = store.patch(json!({"id":id,"placement":"backlog"}))?;
    assert_eq!(backlog.last_used_at, before);
    let retired = store.patch(json!({"id":id,"placement":"retired","draft":"Keep this thread"}))?;
    assert!(retired.last_used_at.as_str() > before);
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.lastUsedAt',?2) WHERE id=?1",
        rusqlite::params![id, before],
    )?;
    assert_eq!(
        store
            .patch(json!({"id":id,"placement":"retired"}))?
            .last_used_at,
        before
    );
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.thread(&id)?.last_used_at, before);
    store.patch(json!({"id":id,"placement":"active"}))?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
    store.unpause_queue(&id)?;
    assert!(store.retire_after_reply(&id)?.retire_on_idle);
    assert_eq!(store.thread(&id)?.last_used_at, before);
    store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
    let retired = store.thread(&id)?;
    assert_eq!(retired.placement, Placement::Retired);
    assert!(retired.last_used_at.as_str() > before);
    Ok(())
}

#[test]
fn accepting_delegated_work_updates_recency_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, root.path())?;
    let child = create(&mut store, root.path())?;
    let mut thread = store.thread(&child)?;
    thread.parent = Some(parent.clone());
    thread.delegation = Some(Delegation::ResultReady);
    thread.last_used_at = "2000-01-01T00:00:00.000Z".into();
    store.save_thread(&thread)?;
    let mut finished = store.finish_delegation(&child, Some(&parent))?;
    assert!(finished.last_used_at > thread.last_used_at);
    finished.last_used_at = thread.last_used_at.clone();
    store.save_thread(&finished)?;
    assert_eq!(
        store.finish_delegation(&child, Some(&parent))?.last_used_at,
        thread.last_used_at
    );
    drop(store);
    assert_eq!(
        Store::open(root.path())?.thread(&child)?.last_used_at,
        thread.last_used_at
    );
    Ok(())
}

#[test]
fn a_legacy_remote_thread_keeps_its_marker_until_its_workspace_is_rebound() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.conn.execute(
        "UPDATE threads SET body = json_set(body, '$.remote', 'devbox') WHERE id = ?1",
        params![id],
    )?;
    store.conn.execute(
        "UPDATE workspaces SET body = json_set(body, '$.remote', 'devbox') WHERE thread_id = ?1",
        params![id],
    )?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.remote.as_deref(), Some("devbox"));
    let saved: crate::model::Workspace = serde_json::from_value(
        crate::store::rows(
            &store.conn,
            "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
            [id.as_str()],
        )?
        .pop()
        .unwrap(),
    )?;
    assert_eq!(saved.remote.as_deref(), Some("devbox"));
    assert!(
        serde_json::to_string(&saved)?.contains("\"remote\":\"devbox\""),
        "a round trip through the model keeps the target for rollback"
    );
    assert!(
        crate::workflow::saved_workspace(&store, &saved.cwd)?.is_none(),
        "a legacy remote row never satisfies a local lookup"
    );
    let row: String = store.conn.query_row(
        "SELECT body FROM threads WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?;
    assert!(
        row.contains("\"remote\":\"devbox\""),
        "a rollback still sees the remote: {row}"
    );

    let rebound = store.bind(
        &id,
        Workspace {
            cwd: root.path().join("local").to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    assert_eq!(rebound.remote, None);
    Ok(())
}

#[test]
fn legacy_thread_recency_uses_indexed_human_actions_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let untouched = create(&mut store, root.path())?;
    let existing = create(&mut store, root.path())?;
    let existing_at = store.thread(&existing)?.last_used_at;
    store.conn.execute(
        "UPDATE journal SET at='2001-01-01T01:00:00+01:00' WHERE kind='created'",
        [],
    )?;
    for (at, actor, action) in [
        (
            "2002-01-01T00:00:00.000Z",
            json!("User"),
            json!({"action":"send"}),
        ),
        (
            "2003-01-01T00:00:00.000Z",
            json!("User"),
            json!({"action":"select_thread"}),
        ),
        (
            "2004-01-01T00:00:00.000Z",
            json!({"Agent":id}),
            json!({"action":"set_title"}),
        ),
        (
            "2005-01-01T00:00:00.000Z",
            json!("User"),
            json!({"action":"save_draft"}),
        ),
    ] {
        store.conn.execute(
            "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
            rusqlite::params![
                at,
                id,
                json!({"kind":"action","actor":actor,"action":action}).to_string()
            ],
        )?;
    }
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000) INSERT INTO events(thread_id,body) SELECT ?1,json_object('kind','modelItem','payload',?2) FROM n",
        rusqlite::params![id, "x".repeat(1024)],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_remove(body,'$.lastUsedAt') WHERE id IN (?1,?2)",
        rusqlite::params![id, untouched],
    )?;
    assert!(store.thread(&id)?.last_used_at.is_empty());
    store.conn.pragma_update(None, "user_version", 0)?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.thread(&id)?.last_used_at, "2003-01-01T00:00:00.000Z");
    assert_eq!(
        store.thread(&untouched)?.last_used_at,
        "2001-01-01T00:00:00.000Z"
    );
    assert_eq!(store.thread(&existing)?.last_used_at, existing_at);
    let mut query = store.conn.prepare(
        "SELECT at FROM events INDEXED BY events_kind_thread WHERE thread_id=?1
            AND json_extract(body,'$.kind')='action'
            AND json_extract(body,'$.actor')='User'
            AND (json_extract(body,'$.action.action') IN ('select_thread','send','send_queued')
                OR (json_extract(body,'$.action.action')='set_placement'
                    AND json_extract(body,'$.action.placement')='retired'))
            ORDER BY seq DESC LIMIT 1",
    )?;
    assert_eq!(
        query.query_row([&id], |row| row.get::<_, String>(0))?,
        "2003-01-01T00:00:00.000Z"
    );
    assert_eq!(query.get_status(StatementStatus::FullscanStep), 0);
    assert!(query.get_status(StatementStatus::VmStep) < 100);
    drop(query);
    store.conn.execute(
        "INSERT INTO events(at,thread_id,body) VALUES('2006-01-01T00:00:00.000Z',?1,?2)",
        rusqlite::params![
            id,
            json!({"kind":"action","actor":"User","action":{"action":"send"}}).to_string()
        ],
    )?;
    drop(store);
    assert_eq!(
        Store::open(root.path())?.thread(&id)?.last_used_at,
        "2003-01-01T00:00:00.000Z"
    );
    Ok(())
}

#[test]
fn event_kind_lookups_skip_unrelated_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000) INSERT INTO events(thread_id,body) SELECT ?1,json_object('kind','modelItem','payload',?2) FROM n",
        rusqlite::params![id, "x".repeat(1024)],
    )?;
    for body in [json!({"kind":"command"}), json!({"kind":"edit"})] {
        store.conn.execute(
            "INSERT INTO events(thread_id,body) VALUES(?1,?2)",
            rusqlite::params![id, body.to_string()],
        )?;
    }
    for sql in [
        "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='command'",
        "SELECT count(*) FROM events WHERE json_extract(body,'$.kind')='edit' AND (?1 IS NULL OR thread_id=?1)",
    ] {
        let mut query = store.conn.prepare(sql)?;
        assert_eq!(query.query_row([&id], |row| row.get::<_, i64>(0))?, 1);
        assert!(query.get_status(StatementStatus::VmStep) < 100);
    }
    Ok(())
}

#[test]
fn catch_up_of_a_long_thread_reads_only_its_tail() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
        INSERT INTO items SELECT ?1,'bulk-'||x,json_object('id','bulk-'||x,'kind','assistant','text',?2),1000+x FROM n",
        params![id, "x".repeat(1024)],
    )?;
    let whole = store.items_since(&id, 0, &[], None, &[], false)?;
    let cursor = (
        whole["changeGeneration"]
            .as_str()
            .context("no change generation")?
            .to_owned(),
        whole["goneThrough"].as_i64().context("no gone cursor")?,
    );
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = steps.clone();
    store.conn.progress_handler(
        100,
        Some(move || {
            counted.fetch_add(100, std::sync::atomic::Ordering::Relaxed);
            false
        }),
    )?;
    let caught_up = store.items_since(
        &id,
        20_996,
        &["bulk-1".to_owned()],
        Some(&cursor),
        &[],
        false,
    );
    store.conn.progress_handler(0, None::<fn() -> bool>)?;
    let caught_up = caught_up?;
    let ids: Vec<&str> = caught_up["items"]
        .as_array()
        .context("catch-up carries no items")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "bulk-1",
            "bulk-19997",
            "bulk-19998",
            "bulk-19999",
            "bulk-20000"
        ]
    );
    let steps = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        steps < 20_000,
        "a catch-up of four new items and one refresh ran {steps} VM steps over a 20,000-item thread"
    );
    Ok(())
}

#[test]
fn archive_reader_does_not_recover_or_write_the_database() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.enqueue(&id, "Next request".into(), Vec::new(), Vec::new())?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
    let before = store.snapshot()?;
    let reader = store.archive_reader()?;
    assert_eq!(reader.snapshot()?, before);
    assert_eq!(store.snapshot()?, before);
    assert!(matches!(
        reader.conn.execute("UPDATE threads SET body=body", []),
        Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ReadOnly
    ));
    Ok(())
}

#[test]
fn blocked_archive_writes_leave_dismissal_free_and_keep_a_consistent_snapshot() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"alert","threadId":id,"kind":"system","state":"complete","text":"Reminder"
    }}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":{
        "type":"message","role":"assistant","content":[]
    }}))?;
    let mut reader = store.archive_reader()?;
    let store = Arc::new(Mutex::new(store));
    let (blocked, started) = mpsc::sync_channel(1);
    let (release, resume) = mpsc::sync_channel(1);
    let archive = std::thread::Builder::new()
        .name("blocked-archive".into())
        .spawn(move || -> Result<Store> {
            let first = AtomicBool::new(true);
            reader.archive_changed_with(|path, content| {
                if first.swap(false, Ordering::Relaxed) {
                    blocked.send(())?;
                    resume
                        .recv_timeout(Duration::from_secs(5))
                        .context("Waiting to release archive write")?;
                }
                crate::records::publish(path, content)
            })?;
            Ok(reader)
        })?;
    started
        .recv_timeout(Duration::from_secs(5))
        .context("Waiting for blocked archive write")?;
    let (dismissed, finished) = mpsc::sync_channel(1);
    let writer = Arc::clone(&store);
    let owner = id.clone();
    let interaction = std::thread::Builder::new()
        .name("dismiss-during-archive".into())
        .spawn(move || -> Result<()> {
            let started = Instant::now();
            let mut store = writer.lock();
            store.dismiss_alert(&owner, "alert")?;
            store.event(&json!({"threadId":owner,"kind":"modelItem","item":{
                "type":"message","role":"assistant","content":[]
            }}))?;
            dismissed.send(started.elapsed())?;
            Ok(())
        })?;
    let feedback = finished.recv_timeout(Duration::from_secs(2));
    release.send(())?;
    interaction.join().unwrap()?;
    let mut reader = archive.join().unwrap()?;
    feedback.context("Dismissal waited for blocked archive I/O")?;
    let restored_root = tempfile::tempdir()?;
    let mut restored = Store::open(restored_root.path())?;
    restored.restore_archive(&reader.archive_dir(&id))?;
    assert_eq!(restored.snapshot()?["items"][0]["state"], "complete");
    assert_eq!(restored.history(&id)?.active.len(), 1);
    assert!(
        !restored.details(&id)?["journal"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["kind"] == "alert_dismissed")
    );
    assert_eq!(reader.archive_changed()?, vec![id.clone()]);
    assert!(reader.archive_changed()?.is_empty());
    let current_root = tempfile::tempdir()?;
    let mut current = Store::open(current_root.path())?;
    current.restore_archive(&reader.archive_dir(&id))?;
    assert_eq!(current.snapshot()?["items"][0]["state"], "resolved");
    assert_eq!(current.history(&id)?.active.len(), 2);
    assert!(
        current.details(&id)?["journal"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["kind"] == "alert_dismissed")
    );
    Ok(())
}

#[test]
fn foreground_export_waits_for_archive_publication_before_reading_newer_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let reader = Arc::new(Mutex::new(store.archive_reader()?));
    let (blocked, started) = mpsc::sync_channel(1);
    let (release, resume) = mpsc::sync_channel(1);
    let background = Arc::clone(&reader);
    let archive = std::thread::Builder::new()
        .name("serialized-archive".into())
        .spawn(move || -> Result<()> {
            let first = AtomicBool::new(true);
            background.lock().archive_changed_with(|path, content| {
                if first.swap(false, Ordering::Relaxed) {
                    blocked.send(())?;
                    resume
                        .recv_timeout(Duration::from_secs(5))
                        .context("Waiting to release archive write")?;
                }
                crate::records::publish(path, content)
            })?;
            Ok(())
        })?;
    started
        .recv_timeout(Duration::from_secs(5))
        .context("Waiting for blocked archive write")?;
    store.patch(json!({"id":id,"title":"Updated during archive"}))?;
    let foreground = Arc::clone(&reader);
    let owner = id.clone();
    let (entering, entered) = mpsc::sync_channel(1);
    let (completed, completion) = mpsc::sync_channel(1);
    let export = std::thread::Builder::new()
        .name("serialized-export".into())
        .spawn(move || -> Result<()> {
            entering.send(())?;
            let result = foreground.lock().export_thread(&owner)?;
            completed.send(result)?;
            Ok(())
        })?;
    entered.recv_timeout(Duration::from_secs(5))?;
    assert!(matches!(
        completion.recv_timeout(Duration::from_millis(20)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    release.send(())?;
    archive.join().unwrap()?;
    export.join().unwrap()?;
    let result = completion.recv_timeout(Duration::from_secs(5))?;
    let manifest: Value = serde_json::from_str(&fs_err::read_to_string(
        result["manifest"].as_str().unwrap(),
    )?)?;
    assert_eq!(
        manifest["details"]["thread"]["title"],
        "Updated during archive"
    );
    assert!(reader.lock().archive_changed()?.is_empty());
    Ok(())
}

#[test]
fn failed_archive_write_rolls_back_snapshot_and_retries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let mut reader = store.archive_reader()?;
    assert!(
        reader
            .archive_changed_with(|_, _| anyhow::bail!("Archive write failed"))
            .is_err()
    );
    assert!(reader.conn.is_autocommit());
    assert!(reader.archived.is_empty());
    assert_eq!(reader.archive_changed()?, vec![id]);
    assert!(reader.archive_changed()?.is_empty());
    Ok(())
}

#[test]
fn pending_approval_cleanup_skips_unrelated_items() -> Result<()> {
    let mut measurements = Vec::new();
    for history in [0, 10000] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let mut owners = [
            create(&mut store, root.path())?,
            create(&mut store, root.path())?,
        ];
        owners.sort();
        let [id, other] = owners;
        if history > 0 {
            store.conn.execute(
                "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?3) INSERT INTO items SELECT ?1,'tool-'||x,json_object('kind','tool','state','complete','payload',?2),x FROM n",
                rusqlite::params![id, "x".repeat(1024), history],
            )?;
        }
        for thread in [&id, &other] {
            store.event(&json!({"threadId":thread,"kind":"status","status":"waiting"}))?;
            store.event(&json!({"threadId":thread,"kind":"item","item":{
                "id":"approval","threadId":thread,"kind":"approval","state":"pending"
            }}))?;
        }
        let mut query = store.conn.prepare(
            "UPDATE items INDEXED BY items_pending_approvals SET body=json_set(body,'$.state','resolved') WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'",
        )?;
        assert_eq!(query.execute([&id])?, 1);
        let resolved_steps = query.reset_status(StatementStatus::VmStep);
        // Includes the search index trigger's fixed per-row kind check
        // (`crate::search`), the change log's per-row entry (`crate::log`)
        // including `log_items_latest_insert`, the archive's per-row change
        // count (`crate::records::ITEMS_CHANGES`), and the row leaving
        // `items_replica_refresh` (`crate::replica`); `thread_latest_items_update`
        // does not fire on body-only updates. What matters is that the cost is
        // the same with or without history and never scans the table.
        assert!(resolved_steps < 450, "resolved_steps={resolved_steps}");
        assert_eq!(query.reset_status(StatementStatus::FullscanStep), 0);
        assert_eq!(query.execute([&id])?, 0);
        let noop_steps = query.get_status(StatementStatus::VmStep);
        assert_eq!(query.get_status(StatementStatus::FullscanStep), 0);
        println!(
            "pending_approval_cleanup history={history} resolved_vm_steps={resolved_steps} noop_vm_steps={noop_steps} fullscan_steps=0"
        );
        measurements.push((resolved_steps, noop_steps));
        drop(query);
        assert_eq!(
            store.conn.query_row(
                "SELECT json_extract(body,'$.state') FROM items WHERE thread_id=?1 AND id='approval'",
                [&other],
                |row| row.get::<_, String>(0),
            )?,
            "pending"
        );
        store.event(&json!({"threadId":other,"kind":"status","status":"idle"}))?;
        assert_eq!(
            store.conn.query_row(
                "SELECT json_extract(body,'$.state') FROM items WHERE thread_id=?1 AND id='approval'",
                [&other],
                |row| row.get::<_, String>(0),
            )?,
            "resolved"
        );
    }
    assert_eq!(measurements[0], measurements[1]);
    Ok(())
}

#[test]
fn streaming_body_only_update_skips_latest_items_trigger_and_serves_live_text() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({
        "threadId": id,
        "kind": "item",
        "item": {
            "id": "stream-1",
            "threadId": id,
            "kind": "assistant",
            "state": "running",
            "text": "hello"
        }
    }))?;
    assert_eq!(
        store.latest_text(&id, &["assistant"])?.as_deref(),
        Some("hello")
    );
    for chunk in ["hello world", "hello world again"] {
        let updated = store.update_running_item(
            &id,
            &json!({
                "id": "stream-1",
                "threadId": id,
                "kind": "assistant",
                "state": "running",
                "text": chunk
            }),
        )?;
        assert!(updated.is_some());
        let dirty: i64 = store.conn.query_row(
            "SELECT dirty FROM thread_latest_items WHERE thread_id=?1 AND kind='assistant'",
            [&id],
            |row| row.get(0),
        )?;
        assert_eq!(
            dirty, 0,
            "streaming body updates must never dirty thread_latest_items"
        );
        assert_eq!(
            store.latest_text(&id, &["assistant"])?.as_deref(),
            Some(chunk)
        );
    }
    Ok(())
}

#[test]
fn human_message_restores_retired_thread_atomically_and_is_deliverable() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.patch(json!({"id":id,"placement":"retired"}))?;
    for (prompt, request) in [("", None), ("Work", Some("invalid".into()))] {
        assert!(
            store
                .enqueue_request(
                    &id,
                    prompt.into(),
                    Vec::new(),
                    Vec::new(),
                    crate::delegation::Caller::User,
                    request
                )
                .is_err()
        );
        assert_eq!(store.thread(&id)?.placement, Placement::Retired);
        assert!(store.queued(Some(&id))?.is_empty());
    }
    assert!(
        store
            .enqueue_request(
                &id,
                "Peer work".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::Thread {
                    thread: "peer".into()
                },
                None
            )
            .is_err()
    );
    assert_eq!(store.thread(&id)?.placement, Placement::Retired);
    let message = store.enqueue(&id, "Continue".into(), Vec::new(), Vec::new())?;
    assert_eq!(store.thread(&id)?.placement, Placement::Active);
    assert!(!store.thread(&id)?.retire_on_idle);
    assert_eq!(store.claim_queued(&id, None)?.unwrap().id, message.id);
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.thread(&id)?.placement, Placement::Active);
    assert_eq!(
        store.claim_queued(&id, Some(&message.id))?.unwrap().id,
        message.id
    );
    Ok(())
}

#[test]
fn queued_requests_preserve_client_identity_and_reject_collisions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let request = Uuid::new_v4().to_string();
    let (message, _) = store.enqueue_request(
        &id,
        "Message".into(),
        Vec::new(),
        Vec::new(),
        crate::delegation::Caller::User,
        Some(request.clone()),
    )?;
    assert_eq!(message.id, request);
    assert_eq!(
        crate::action::user_item(&message, String::new()).id,
        request
    );
    assert!(
        store
            .enqueue_request(
                &id,
                "Duplicate".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                Some(request)
            )
            .is_err()
    );
    assert!(
        store
            .enqueue_request(
                &id,
                "Invalid".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                Some("invalid".into())
            )
            .is_err()
    );
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    Ok(())
}

pub(crate) fn create(store: &mut Store, cwd: &std::path::Path) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Test",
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
    Ok(id)
}
fn artifact() -> Value {
    json!({"title":"Plan","kind":"plan","text":"# Intent\n\n- [ ] Fix it","summary":"Initial intent","revision":0})
}
fn milestone(url: &str) -> Value {
    json!({"title":"Fixed it","kind":"bug","state":"completed","evidence":[url],"area":"scheduler","revision":0})
}

#[test]
fn workspace_rebinding_changes_cwd_without_losing_thread_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.patch(json!({"id":id,"draft":"unfinished draft","instructions":"Keep the context"}))?;
    store.event(&json!({"kind":"item","threadId":id,"item":{
        "id":"message","threadId":id,"kind":"user","text":"Existing conversation","state":"complete"
    }}))?;
    let transcript = store.transcript_page(&id, None)?;
    let local: Workspace = serde_json::from_value(store.details(&id)?["workspaces"][0].clone())?;
    let remote = Workspace {
        cwd: "/srv/work".into(),
        ..local.clone()
    };
    let rebound = store.bind(&id, remote.clone())?;
    assert_eq!(rebound.id, id);
    assert_eq!(rebound.cwd, "/srv/work");
    assert_eq!(rebound.draft, "unfinished draft");
    assert_eq!(rebound.instructions, "Keep the context");
    assert_eq!(store.transcript_page(&id, None)?, transcript);
    assert_eq!(
        store.details(&id)?["workspaces"].as_array().unwrap().len(),
        2
    );
    store.bind(&id, remote)?;
    assert_eq!(
        store.details(&id)?["workspaces"].as_array().unwrap().len(),
        2
    );
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.thread(&id)?.cwd, "/srv/work");
    assert_eq!(store.bind(&id, local.clone())?.cwd, local.cwd);
    assert_eq!(store.transcript_page(&id, None)?, transcript);
    assert_eq!(
        store.details(&id)?["workspaces"].as_array().unwrap().len(),
        3
    );
    Ok(())
}

#[test]
fn active_turn_can_switch_its_workspace_without_allowing_ui_rebinding() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let target = Workspace {
        cwd: root
            .path()
            .join("another-checkout")
            .to_string_lossy()
            .into_owned(),
        repository: Some("/repo/.git".into()),
        branch: Some("main".into()),
        head: Some("head".into()),
        dirty: true,
        observed_at: String::new(),
        remote: None,
    };
    assert!(store.switch_workspace(&id, target.clone()).is_err());
    store.event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
    assert!(store.bind(&id, target.clone()).is_err());
    let thread = store.switch_workspace(&id, target.clone())?;
    assert_eq!(thread.cwd, target.cwd);
    assert_eq!(thread.status, Status::Running);
    assert!(thread.active_turn);
    let workspaces = store.details(&id)?["workspaces"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(workspaces[0]["cwd"], target.cwd);
    assert_eq!(workspaces[0]["branch"], "main");
    assert_eq!(workspaces.len(), 2);
    store.switch_workspace(&id, target)?;
    assert_eq!(
        store.details(&id)?["workspaces"].as_array().unwrap().len(),
        2
    );
    Ok(())
}

#[test]
fn workspace_rebinding_clears_failed_setup_but_preserves_inflight_setup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let target = Workspace {
        cwd: root.path().join("checkout").to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    store.set_setup(
        &id,
        Some(Setup {
            state: SetupState::Preparing,
            detail: "Creating worktree".into(),
            reason: None,
        }),
    )?;
    assert!(store.bind(&id, target.clone()).is_err());
    store.event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
    assert!(store.switch_workspace(&id, target.clone()).is_err());
    assert_eq!(store.thread(&id)?.cwd, root.path().to_string_lossy());
    assert_eq!(
        store.thread(&id)?.setup.unwrap().state,
        SetupState::Preparing
    );
    let bound = store.bind_setup(&id, target.clone())?;
    assert_eq!(bound.cwd, target.cwd);
    assert_eq!(bound.setup.unwrap().state, SetupState::Preparing);
    store.set_setup(
        &id,
        Some(Setup {
            state: SetupState::Failed,
            detail: "Git failed".into(),
            reason: None,
        }),
    )?;
    assert!(store.bind_setup(&id, target.clone()).is_err());
    assert!(store.bind(&id, target.clone()).is_err());
    let recovered = store.switch_workspace(&id, target.clone())?;
    assert!(recovered.setup.is_none());
    assert_eq!(recovered.status, Status::Running);
    store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
    store.set_setup(
        &id,
        Some(Setup {
            state: SetupState::Failed,
            detail: "Git failed".into(),
            reason: None,
        }),
    )?;
    assert!(store.bind(&id, target.clone())?.setup.is_none());
    drop(store);
    let reopened = Store::open(root.path())?;
    assert!(reopened.thread(&id)?.setup.is_none());
    assert_eq!(reopened.thread(&id)?.cwd, target.cwd);
    Ok(())
}

#[test]
fn self_retirement_waits_for_the_final_reply_and_preserves_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
    assert!(store.patch(json!({"id":id,"placement":"retired"})).is_err());
    let pending = store.retire_after_reply(&id)?;
    assert!(pending.retire_on_idle);
    assert_eq!(pending.placement, Placement::Active);
    let reply = json!({"id":"final","threadId":id,"kind":"assistant","state":"complete","text":"Cleanup complete"});
    store.event(&json!({"threadId":id,"kind":"item","item":reply}))?;
    assert_eq!(store.thread(&id)?.placement, Placement::Active);
    store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
    assert_eq!(store.thread(&id)?.placement, Placement::Retired);
    assert!(!store.thread(&id)?.retire_on_idle);
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.thread(&id)?.placement, Placement::Retired);
    assert!(
        store.snapshot()?["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == reply["id"] && item["text"] == reply["text"])
    );
    Ok(())
}

#[test]
fn self_retirement_is_canceled_by_new_work_stop_failure_and_restart() -> Result<()> {
    for reason in [
        "request",
        "stop",
        "failed",
        "disconnected",
        "killed",
        "restart",
        "placement",
    ] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let id = create(&mut store, root.path())?;
        store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
        store.retire_after_reply(&id)?;
        match reason {
            "request" => {
                store.enqueue(&id, "More work".into(), Vec::new(), Vec::new())?;
            }
            "stop" => store.pause_queue(&id)?,
            "restart" => {
                drop(store);
                store = Store::open(root.path())?;
            }
            "placement" => {
                store.patch(json!({"id":id,"placement":"active"}))?;
            }
            status => {
                store.event(&json!({"threadId":id,"kind":"status","status":status}))?;
            }
        }
        assert!(!store.thread(&id)?.retire_on_idle, "{reason}");
        store.unpause_queue(&id)?;
        store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
        assert_eq!(store.thread(&id)?.placement, Placement::Active, "{reason}");
        if reason == "request" {
            assert_eq!(store.queued(Some(&id))?.len(), 1);
        }
    }
    Ok(())
}

#[test]
fn queued_work_and_peer_updates_block_self_retirement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let sender = create(&mut store, root.path())?;
    let queued = store.enqueue(&id, "Pending work".into(), Vec::new(), Vec::new())?;
    assert!(store.retire_after_reply(&id).is_err());
    store.delete_queued(&id, &queued.id)?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
    store.retire_after_reply(&id)?;
    store.post_peer(
        &id,
        &sender,
        None,
        crate::delegation::PeerKind::Message,
        "Update",
    )?;
    assert!(store.retire_after_reply(&id).is_err());
    store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
    assert_eq!(store.thread(&id)?.placement, Placement::Active);
    assert!(!store.thread(&id)?.retire_on_idle);
    Ok(())
}

#[test]
fn note_edits_preserve_kind_and_enforce_owner_and_revision() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let note = store.update_artifact(
        &owner,
        &json!({
            "kind":"brief", "title":"Note", "summary":"Original", "text":"# Original", "revision":0
        }),
    )?;
    let update = json!({"id":note["id"], "revision":note["revision"], "name":"Edited note", "overview":"Edited", "plan":"# Edited"});
    assert!(store.update_note(&other, &update).is_err());
    let edited = store.update_note(&owner, &update)?;
    assert_eq!(edited["kind"], "brief");
    assert_eq!(edited["text"], "# Edited");
    assert_eq!(edited["title"], "Edited note");
    assert_eq!(edited["revision"], 2);
    assert!(store.update_note(&owner, &update).is_err());
    let renamed = store.update_note(
        &owner,
        &json!({"id":note["id"], "revision":edited["revision"], "name":"Renamed note"}),
    )?;
    assert_eq!(renamed["title"], "Renamed note");
    assert_eq!(renamed["summary"], "Edited");
    assert_eq!(renamed["text"], "# Edited");
    let plan = store.update_artifact(&owner, &artifact())?;
    assert!(store.update_note(&owner, &json!({"id":plan["id"], "revision":plan["revision"], "name":"Wrong path", "overview":"Wrong", "plan":"# Wrong"})).is_err());
    drop(store);
    let reopened = Store::open(root.path())?;
    assert!(
        reopened.details(&owner)?["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|artifact| artifact["id"] == edited["id"] && artifact["text"] == "# Edited")
    );
    Ok(())
}

#[test]
fn rebinding_an_idle_thread_preserves_its_work_and_rejects_busy_turns() -> Result<()> {
    let data = tempfile::tempdir()?;
    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, first.path())?;
    let plan = store.update_artifact(&id, &artifact())?;
    store.patch(json!({"id":id,"draft":"Keep this draft"}))?;
    let before = store.details(&id)?;
    let target = Workspace {
        cwd: second.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    for status in [Status::Running, Status::Waiting, Status::Delegating] {
        store.event(&json!({"threadId":id,"kind":"status","status":status}))?;
        assert!(store.bind(&id, target.clone()).is_err());
        assert_eq!(store.thread(&id)?.cwd, first.path().to_string_lossy());
        assert_eq!(store.details(&id)?["workspaces"], before["workspaces"]);
    }
    store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
    let plain = crate::config::Config::default();
    let runtime = crate::agent::TurnShape::of(&store.thread(&id)?, &plain);
    let thread = store.bind(&id, target.clone())?;
    assert_ne!(runtime, crate::agent::TurnShape::of(&thread, &plain));
    let with = |change: fn(&mut crate::config::Config)| {
        let mut config = plain.clone();
        change(&mut config);
        crate::agent::TurnShape::of(&thread, &config)
    };
    assert_ne!(
        crate::agent::TurnShape::of(&thread, &plain),
        with(|config| config.warp_styling = true),
        "toggling warp styling restarts an idle session so its tools and skills change"
    );
    assert_ne!(
        crate::agent::TurnShape::of(&thread, &plain),
        with(|config| config.daily = true),
        "toggling Daily restarts an idle session so the daily tool appears"
    );
    assert_ne!(
        crate::agent::TurnShape::of(&thread, &plain),
        with(|config| config.briefs.rich_html = true),
        "toggling Rich HTML briefs restarts an idle session so host and tool guidance update"
    );
    let search = river_pilot_harness::HostedSearch::default();
    let narrowed = river_pilot_harness::HostedSearch {
        allowed_domains: vec!["rust-lang.org".into()],
        ..search.clone()
    };
    let shape = |hosted: Option<river_pilot_harness::HostedSearch>, serper: bool| {
        crate::agent::TurnShape::of(&thread, &plain)
            .with_search(crate::agent::SearchOffer { hosted, serper })
    };
    assert_ne!(
        shape(None, false),
        shape(Some(search.clone()), false),
        "switching to hosted search restarts an idle session"
    );
    assert_ne!(
        shape(None, false),
        shape(None, true),
        "saving or removing the Serper key restarts an idle session"
    );
    assert_ne!(
        shape(Some(search), false),
        shape(Some(narrowed), false),
        "a changed domain filter reaches an idle session's next turn"
    );
    let mut acting = thread.clone();
    acting.delegate = true;
    assert_ne!(
        crate::agent::TurnShape::of(&thread, &plain),
        crate::agent::TurnShape::of(&acting, &plain),
        "marking a thread as acting for the user restarts an idle session so the state tool appears"
    );
    assert_eq!(thread.id, id);
    assert_eq!(thread.cwd, target.cwd);
    assert_eq!(thread.draft, "Keep this draft");
    let after = store.details(&id)?;
    assert_eq!(after["artifacts"], before["artifacts"]);
    assert!(after["artifacts"].as_array().unwrap().contains(&plan));
    assert_eq!(after["workspaces"].as_array().unwrap().len(), 2);
    store.bind(&id, target)?;
    assert_eq!(
        store.details(&id)?["workspaces"].as_array().unwrap().len(),
        2
    );
    drop(store);
    assert_eq!(
        Store::open(data.path())?.thread(&id)?.cwd,
        second.path().to_string_lossy()
    );
    Ok(())
}

#[test]
fn pr_index_includes_all_threads_without_changing_ownership() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, root.path())?;
    let second = create(&mut store, root.path())?;
    let open = store.save_pr(&first, json!({"id":"open","state":"OPEN"}))?;
    let closed = store.save_pr(&second, json!({"id":"closed","state":"CLOSED"}))?;
    store.patch(json!({"id":second,"placement":"retired"}))?;
    let index = store.pr_index()?;
    let prs = index["prs"].as_array().unwrap();
    assert_eq!(prs.len(), 2);
    assert!(prs.contains(&open));
    assert!(prs.contains(&closed));
    assert_eq!(store.details(&first)?["prs"], json!([open]));
    assert_eq!(store.details(&second)?["prs"], json!([closed]));
    assert_eq!(index["threads"].as_array().unwrap().len(), 2);
    assert!(
        index["threads"]
            .as_array()
            .unwrap()
            .iter()
            .all(|thread| thread.get("draft").is_none())
    );
    Ok(())
}

#[test]
fn plan_reads_one_artifact_by_id_and_null_for_an_unknown_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let plan = store.create_plan(
        &owner,
        json!({"name":"Only", "overview":"One plan", "plan":"# Only"}),
    )?;
    assert_eq!(store.plan(plan["id"].as_str().unwrap())?, plan);
    assert_eq!(store.plan("missing")?, Value::Null);
    Ok(())
}

#[test]
fn plans_index_includes_all_owners_trash_and_warps() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, root.path())?;
    let second = create(&mut store, root.path())?;
    let warp = store.create_warp("Plans")?;
    store.assign_warp(&first, Some(&warp.id))?;
    let plan = store.create_plan(
        &first,
        json!({"name":"First", "overview":"First plan", "plan":"# First"}),
    )?;
    let second_plan = store.create_plan(
        &second,
        json!({"name":"Second", "overview":"Second plan", "plan":"# Second"}),
    )?;
    let trashed = store.set_plan_trashed(&second, second_plan["id"].as_str().unwrap(), 1, true)?;
    let brief = store.update_artifact(
        &first,
        &json!({"title":"Brief", "kind":"brief", "text":"Brief", "summary":"Context"}),
    )?;
    store.patch(json!({"id":second,"placement":"retired"}))?;
    let index = store.plans()?;
    let plans = index["plans"].as_array().unwrap();
    assert_eq!(plans.len(), 3);
    assert!(plans.contains(&plan));
    assert!(plans.contains(&trashed));
    assert!(plans.contains(&brief));
    assert_eq!(index["threads"].as_array().unwrap().len(), 2);
    assert_eq!(index["warps"][0]["id"], warp.id);
    assert_eq!(
        store.activity("2000-01-01T00:00:00Z", "2100-01-01T00:00:00Z")?["warps"],
        index["warps"]
    );
    Ok(())
}

#[test]
fn plans_index_lists_summaries_without_bodies() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    create(&mut store, root.path())?;
    let overview = "Overview ".repeat(40);
    let original = store.create_plan(
        &owner,
        json!({"name":"Long", "overview":overview, "plan":"# Body only the plan read carries",
        "todos":[
            {"id":"a","content":"Done task","status":"completed"},
            {"id":"b","content":"Open task"},
            {"id":"c","content":"Dropped task","status":"cancelled"},
        ]}),
    )?;
    let id = original["id"].as_str().unwrap();
    let updated = store.set_plan_trashed(&owner, id, 1, true)?;
    store.conn.execute(
        "UPDATE artifact_revisions SET body=json_set(body,'$.at','2026-01-01T12:00:00Z') WHERE id=?1 AND revision=1",
        [id],
    )?;
    let index = store.plan_summaries()?;
    let listed = &index["plans"][0];
    assert_eq!(listed["createdAt"], "2026-01-01T12:00:00Z");
    assert_eq!(listed["at"], updated["at"]);
    assert!(listed.get("text").is_none() && listed.get("todos").is_none());
    assert_eq!(listed["tasks"], json!({"done": 1, "total": 2}));
    let summary = listed["summary"].as_str().unwrap();
    assert!(summary.chars().count() < overview.len() && summary.ends_with('…'));
    assert!(
        !index
            .to_string()
            .contains("Body only the plan read carries")
    );
    assert!(!index.to_string().contains("Open task"));
    assert_eq!(crate::plans::plan_summary(listed.clone()), *listed);
    assert_eq!(index["threads"].as_array().unwrap().len(), 1);
    assert!(index["threads"][0].get("cwd").is_none());
    assert_eq!(index["threads"][0]["id"], owner);
    Ok(())
}

#[test]
fn a_thread_an_earlier_build_left_waiting_on_a_question_keeps_its_requests_across_upgrade()
-> Result<()> {
    for paused in [false, true] {
        a_waiting_thread_upgrades(paused)?;
    }
    Ok(())
}

#[test]
fn a_thread_an_earlier_build_left_waiting_on_a_question_ends_its_turn_across_upgrade() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    // The asking turn, as an earlier build ran it: started, then waiting on
    // its question, still the thread's active turn.
    store.event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
    store.ask_question(&id, json!({"questions":[{"question":"Which port?"}]}))?;
    store.event(&json!({"threadId":id,"kind":"status","status":"waiting"}))?;
    assert!(store.thread(&id)?.active_turn);
    drop(store);

    let store = Store::open(root.path())?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(
        !thread.active_turn,
        "an idle thread with no turn running holds no active turn"
    );
    assert!(thread.running_tools.is_empty());
    assert!(!thread.waiting_on_tools);
    assert!(store.pending_question(&id)?.is_some());
    Ok(())
}

#[test]
fn a_thread_a_build_settled_idle_with_its_turn_ends_that_turn_across_upgrade() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
    store.ask_question(&id, json!({"questions":[{"question":"Which port?"}]}))?;
    store.event(&json!({"threadId":id,"kind":"status","status":"waiting"}))?;
    // A build that settled it to Idle at startup and kept its turn.
    let mut migrated = store.thread(&id)?;
    migrated.status = Status::Idle;
    store.save_thread(&migrated)?;
    assert!(store.thread(&id)?.active_turn);
    drop(store);

    let store = Store::open(root.path())?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(
        !thread.active_turn,
        "an idle thread with no turn running holds no active turn"
    );
    assert!(thread.running_tools.is_empty());
    assert!(!thread.waiting_on_tools);
    assert!(store.pending_question(&id)?.is_some());
    let settled = serde_json::to_value(&thread)?;
    drop(store);

    // A second start finds nothing to settle and changes nothing.
    let store = Store::open(root.path())?;
    assert_eq!(serde_json::to_value(store.thread(&id)?)?, settled);
    Ok(())
}

fn a_waiting_thread_upgrades(paused: bool) -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = create(&mut store, root.path())?;
    let id = create(&mut store, root.path())?;
    let mut requests = Vec::new();
    for from in [
        crate::delegation::Caller::User,
        crate::delegation::Caller::Thread {
            thread: caller.clone(),
        },
    ] {
        let (message, _) =
            store.enqueue_request(&id, "Work".into(), Vec::new(), Vec::new(), from, None)?;
        store.claim_queued(&id, Some(&message.id))?;
        store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[]}}))?;
        requests.push(message.id);
    }
    store.ask_question(&id, json!({"questions":[{"question":"Which port?"}]}))?;
    store.event(&json!({"threadId":id,"kind":"status","status":"waiting"}))?;
    if paused {
        store.pause_queue(&id)?;
    } else {
        store.unpause_queue(&id)?;
    }
    drop(store);

    let mut store = Store::open(root.path())?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Idle);
    assert_eq!(thread.queue_paused, paused);
    let question = store.pending_question(&id)?.context("question")?;
    for request in &requests {
        let status = store.request_status(&id, request)?;
        assert_eq!(status["state"], "active", "{status}");
        assert_eq!(status["question"]["kind"], "question", "{status}");
    }
    store.dismiss_question(&id, &question.id)?;
    assert_eq!(store.release_held(&id)?, vec![caller.clone()]);
    assert!(
        store
            .requests(&id, crate::delegation::RequestState::Active)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn a_thread_waiting_on_an_approval_past_its_open_question_recovers_from_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = create(&mut store, root.path())?;
    let id = create(&mut store, root.path())?;
    let (message, _) = store.enqueue_request(
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        crate::delegation::Caller::Thread {
            thread: caller.clone(),
        },
        None,
    )?;
    store.claim_queued(&id, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[]}}))?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
    // An ordinary thread waits on its question, and keeps working past it
    // until a tool call waits on an approval.
    let posted = store.ask(&id, json!({"questions":[{"question":"Which port?"}]}))?;
    let question = posted[0]["questionId"]
        .as_str()
        .context("question ID")?
        .to_owned();
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"approval","threadId":id,"kind":"approval","state":"pending","text":"Write?"}}))?;
    store.event(&json!({"threadId":id,"kind":"status","status":"waiting"}))?;
    drop(store);

    let store = Store::open(root.path())?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Disconnected);
    assert!(
        thread.queue_paused,
        "a mid-turn thread's queue waits for Resume"
    );
    assert!(crate::sleep::interrupted(&thread));
    let restart = store.restart.as_ref().context("restart")?;
    assert!(
        restart
            .interrupted
            .iter()
            .any(|each| each.id == id && each.resumed)
    );
    let approval = crate::store::rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 AND id='approval'",
        [&id],
    )?
    .pop()
    .context("approval")?;
    assert_eq!(approval["state"], "resolved");
    assert_eq!(
        store.pending_question(&id)?.context("question")?.id,
        question
    );
    assert_eq!(
        store
            .requests(&id, crate::delegation::RequestState::Active)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn retirement_skips_pending_questions_even_when_dismissed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    for dismissed in [false, true] {
        let id = create(&mut store, root.path())?;
        let (message, _) = store.enqueue_request(
            &id,
            "Work that needs a decision".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::Thread {
                thread: staff.clone(),
            },
            None,
        )?;
        store.claim_queued(&id, Some(&message.id))?;
        store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":message.prompt}]}}))?;
        let question = store.ask_question(
            &id,
            json!({"questions":[{"question":"Choose a direction"},{"question":"Choose a size"}]}),
        )?;
        store.event(&json!({"threadId":id,"kind":"status","status":"waiting"}))?;
        assert!(store.patch(json!({"id":id,"placement":"retired"})).is_err());
        assert!(store.pending_question(&id)?.is_some());
        let need = store.needs_human(None)?.remove(0);
        store.set_need_dismissed(&id, &need.id, Some(&need.version), dismissed)?;
        store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
        assert_eq!(
            store
                .requests(&id, crate::delegation::RequestState::Active)?
                .len(),
            1
        );
        store.patch(json!({"id":id,"placement":"retired"}))?;
        assert!(
            store
                .requests(&id, crate::delegation::RequestState::Active)?
                .is_empty()
        );
        assert_eq!(
            store.requests(&id, crate::delegation::RequestState::Completed)?[0].id,
            message.id
        );
        let (events, _) = store.take_peers(&staff, None)?;
        assert!(
            events
                .iter()
                .any(|event| event.kind == crate::delegation::PeerKind::Failure
                    && event.request_id.as_deref() == Some(&message.id))
        );
        assert!(store.pending_question(&id)?.is_none());
        assert!(store.needs_human(None)?.is_empty());
        assert!(store.queued(Some(&id))?.is_empty());
        let snapshot = store.snapshot()?;
        let skipped = snapshot["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == question.id)
            .unwrap();
        assert_eq!(skipped["state"], "resolved");
        assert!(skipped["from"].is_null());
        assert_eq!(
            skipped["request"]["skipReason"],
            "Skipped because the thread was retired"
        );
        assert!(
            skipped["request"]["questions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|q| q["answer"]["skipped"] == true)
        );
        store.patch(json!({"id":id,"placement":"active"}))?;
        let state = store.state(&staff, Default::default())?;
        let restored = state["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .unwrap();
        assert!(restored.get("pendingQuestion").is_none());
        drop(store);
        store = Store::open(root.path())?;
        assert!(store.pending_question(&id)?.is_none());
        assert!(store.needs_human(None)?.is_empty());
    }
    Ok(())
}

#[test]
fn questions_preserve_queue_and_prioritize_answers_after_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let question = store.ask_question(
        &id,
        json!({"questions":[{"question":"Implement the findings?","options":["Implement","Keep findings"]}]}),
    )?;
    for index in 0..5 {
        store.enqueue(&id, format!("Task {index}"), Vec::new(), Vec::new())?;
    }
    store.unpause_queue(&id)?;
    store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
    assert!(store.pending_question(&id)?.is_some());
    assert!(
        store
            .answer_question(
                &other,
                &question.id,
                [(
                    question.id.clone(),
                    Answer {
                        skipped: false,
                        attachments: Vec::new(),
                        selected: vec![],
                        text: "No".into()
                    }
                )]
                .into()
            )
            .is_err()
    );
    drop(store);
    let mut store = Store::open(root.path())?;
    store.unpause_queue(&id)?;
    assert_eq!(store.pending_question(&id)?.unwrap().id, question.id);
    assert!(
        store
            .answer_question(
                &id,
                &question.id,
                [(
                    question.id.clone(),
                    Answer {
                        skipped: false,
                        attachments: Vec::new(),
                        selected: vec!["Invalid".into()],
                        text: String::new()
                    }
                )]
                .into()
            )
            .is_err()
    );
    let answer = Answer {
        skipped: false,
        attachments: Vec::new(),
        selected: vec!["Keep findings".into()],
        text: "Report only".into(),
    };
    let (resolved, response) = store.answer_question(
        &id,
        &question.id,
        [(question.id.clone(), answer.clone())].into(),
    )?;
    let response = response.unwrap();
    assert!(store.pending_question(&id)?.is_none());
    assert_eq!(
        resolved.request.unwrap().questions[0].answer,
        Some(answer.clone())
    );
    assert!(
        store
            .answer_question(&id, &question.id, [(question.id.clone(), answer)].into())?
            .1
            .is_none()
    );
    assert_eq!(
        store.queued(Some(&id))?.len(),
        5,
        "an answer never enters the queue"
    );
    drop(store);
    let mut store = Store::open(root.path())?;
    store.unpause_queue(&id)?;
    assert_eq!(answer_ids(&mut store, &id)?, vec![response.id]);
    assert!(answer_ids(&mut store, &id)?.is_empty(), "delivered once");
    assert_eq!(store.claim_queued(&id, None)?.unwrap().prompt, "Task 0");
    Ok(())
}

#[test]
fn delegated_questions_preserve_attribution_and_resume_after_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let target = create(&mut store, root.path())?;
    let source = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let question = store.ask_question(
        &target,
        json!({"questions":[{"question":"Which approach?","options":["One","Two"]}]}),
    )?;
    store.enqueue(&target, "Later task".into(), vec![], vec![])?;
    let answers: BTreeMap<_, _> = [(
        question.id.clone(),
        Answer {
            selected: vec!["Two".into()],
            text: String::new(),
            skipped: false,
            attachments: Vec::new(),
        },
    )]
    .into();
    assert!(
        store
            .answer_question_from(&target, &question.id, answers.clone(), Some(&target))
            .is_err()
    );
    assert!(
        store
            .answer_question_from(&target, &question.id, answers.clone(), Some("missing"))
            .is_err()
    );
    assert!(store.pending_question(&target)?.is_some());
    let (resolved, message) =
        store.answer_question_from(&target, &question.id, answers.clone(), Some(&source))?;
    assert_eq!(resolved.from.as_deref(), Some(source.as_str()));
    let message = message.unwrap();
    assert_eq!(message.from.as_deref(), Some(source.as_str()));
    assert!(message.prompt.contains(&source));
    assert_eq!(message.answer_to.as_deref(), Some(question.id.as_str()));
    assert!(store.pending_question(&target)?.is_none());
    assert!(
        store
            .answer_question_from(&target, &question.id, answers.clone(), Some(&source))?
            .1
            .is_none()
    );
    assert!(
        store
            .answer_question_from(&target, &question.id, answers.clone(), Some(&other))
            .is_err()
    );
    assert!(
        store
            .answer_question(&target, &question.id, answers)
            .is_err()
    );
    drop(store);
    let mut store = Store::open(root.path())?;
    let kept = store.pending_answers(&target)?;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].id, message.id);
    assert_eq!(kept[0].from.as_deref(), Some(source.as_str()));
    assert_eq!(answer_ids(&mut store, &target)?, vec![message.id]);
    let human_question = store.ask_question(&other, json!({"questions":[{"question":"Next?"}]}))?;
    let answers: BTreeMap<_, _> = [(
        human_question.id.clone(),
        Answer {
            selected: vec![],
            text: "Human choice".into(),
            skipped: false,
            attachments: Vec::new(),
        },
    )]
    .into();
    let (human, _) = store.answer_question(&other, &human_question.id, answers.clone())?;
    assert!(human.from.is_none());
    assert!(
        store
            .answer_question_from(&other, &human_question.id, answers, Some(&source))
            .is_err()
    );
    Ok(())
}

#[test]
fn questions_validate_choices_and_allow_free_text() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    for input in [
        json!({"question":"Singular input is no longer accepted"}),
        json!({"questions":[]}),
        json!({"questions":[{"question":" "}]}),
        json!({"questions":[{"question":"Choose","options":["Same","Same"]}]}),
        json!({"questions":[{"question":"Choose","options":[" "]}]}),
        json!({"questions":[{"question":"Valid"},{"question":" "}]}),
    ] {
        assert!(store.ask_question(&id, input).is_err());
        assert!(store.pending_question(&id)?.is_none());
    }
    let question = store.ask_question(
        &id,
        json!({"questions":[{"question":"Choose","options":["One","Two"]}]}),
    )?;
    for answer in [
        Answer {
            skipped: false,
            attachments: Vec::new(),
            selected: vec![],
            text: " ".into(),
        },
        Answer {
            skipped: false,
            attachments: Vec::new(),
            selected: vec!["One".into(), "Two".into()],
            text: String::new(),
        },
    ] {
        assert!(
            store
                .answer_question(&id, &question.id, [(question.id.clone(), answer)].into())
                .is_err()
        );
    }
    store.answer_question(
        &id,
        &question.id,
        [(
            question.id.clone(),
            Answer {
                skipped: false,
                attachments: Vec::new(),
                selected: vec![],
                text: "An alternative".into(),
            },
        )]
        .into(),
    )?;
    let question = store.ask_question(&id, json!({"questions":[{"question":"Choose several","options":["One","Two"],"multiple":true}]}))?;
    store.answer_question(
        &id,
        &question.id,
        [(
            question.id.clone(),
            Answer {
                skipped: false,
                attachments: Vec::new(),
                selected: vec!["One".into(), "Two".into()],
                text: String::new(),
            },
        )]
        .into(),
    )?;
    Ok(())
}

#[test]
fn question_batches_validate_atomically_and_deliver_one_answer_after_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let item = store.ask_question(
        &id,
        json!({"questions":[
            {"question":"Choose one","options":["One","Two"]},
            {"question":"Choose several","options":["One","Two"],"multiple":true},
            {"question":"Explain"}
        ]}),
    )?;
    let questions = &item.request.as_ref().unwrap().questions;
    let ids: std::collections::HashSet<_> = questions.iter().map(|q| &q.id).collect();
    assert_eq!(ids.len(), 3);
    let answers: std::collections::BTreeMap<_, _> = [
        (
            questions[0].id.clone(),
            Answer {
                skipped: false,
                attachments: Vec::new(),
                selected: vec!["One".into()],
                text: String::new(),
            },
        ),
        (
            questions[1].id.clone(),
            Answer {
                skipped: false,
                attachments: Vec::new(),
                selected: vec!["One".into(), "Two".into()],
                text: "Both".into(),
            },
        ),
        (
            questions[2].id.clone(),
            Answer {
                skipped: false,
                attachments: Vec::new(),
                selected: vec![],
                text: "Details".into(),
            },
        ),
    ]
    .into();
    store.enqueue(&id, "Later request".into(), Vec::new(), Vec::new())?;
    drop(store);
    let mut store = Store::open(root.path())?;
    store.unpause_queue(&id)?;
    let mut missing = answers.clone();
    missing.remove(&questions[2].id);
    let mut extra = answers.clone();
    extra.insert("unknown".into(), answers[&questions[0].id].clone());
    let mut wrong_id = missing.clone();
    wrong_id.insert("unknown".into(), answers[&questions[2].id].clone());
    let mut blank = answers.clone();
    blank.get_mut(&questions[2].id).unwrap().text = " ".into();
    let mut multiple = answers.clone();
    multiple
        .get_mut(&questions[0].id)
        .unwrap()
        .selected
        .push("Two".into());
    let mut duplicate = answers.clone();
    duplicate.get_mut(&questions[1].id).unwrap().selected = vec!["One".into(), "One".into()];
    let mut unknown = answers.clone();
    unknown.get_mut(&questions[1].id).unwrap().selected = vec!["Unknown".into()];
    for invalid in [
        missing, extra, wrong_id, blank, multiple, duplicate, unknown,
    ] {
        assert!(store.answer_question(&id, &item.id, invalid).is_err());
        let pending = store.pending_question(&id)?.unwrap();
        assert!(
            pending
                .request
                .unwrap()
                .questions
                .iter()
                .all(|q| q.answer.is_none())
        );
        assert_eq!(store.queued(Some(&id))?.len(), 1);
    }
    let (resolved, message) = store.answer_question(&id, &item.id, answers.clone())?;
    let message = message.unwrap();
    let resolved_questions = &resolved.request.as_ref().unwrap().questions;
    for question in resolved_questions {
        assert_eq!(question.answer.as_ref(), answers.get(&question.id));
    }
    let paired: Value = serde_json::from_str(message.prompt.split("\n\n").nth(1).unwrap())?;
    assert_eq!(paired, json!(resolved_questions));
    assert_eq!(message.answer_to.as_deref(), Some(item.id.as_str()));
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    assert_eq!(store.pending_answers(&id)?.len(), 1);
    drop(store);
    let mut store = Store::open(root.path())?;
    assert!(
        store
            .answer_question(&id, &item.id, answers.clone())?
            .1
            .is_none()
    );
    let mut changed = answers;
    changed.get_mut(&questions[2].id).unwrap().text = "Changed".into();
    assert!(store.answer_question(&id, &item.id, changed).is_err());
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    assert_eq!(answer_ids(&mut store, &id)?, vec![message.id]);
    store.unpause_queue(&id)?;
    assert_eq!(
        store.claim_queued(&id, None)?.unwrap().prompt,
        "Later request"
    );
    Ok(())
}

#[test]
fn skipped_questions_resolve_without_answers_and_tell_the_agent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let skip = || Answer {
        selected: vec![],
        text: String::new(),
        skipped: true,
        attachments: Vec::new(),
    };
    let item = store.ask_question(
        &id,
        json!({"questions":[
            {"question":"Choose one","options":["One","Two"]},
            {"question":"Explain"}
        ]}),
    )?;
    let questions = item.request.as_ref().unwrap().questions.clone();
    let mut answers: std::collections::BTreeMap<_, _> = [
        (
            questions[0].id.clone(),
            Answer {
                selected: vec!["Two".into()],
                text: String::new(),
                skipped: false,
                attachments: Vec::new(),
            },
        ),
        (questions[1].id.clone(), skip()),
    ]
    .into();

    let mut contradictory = answers.clone();
    contradictory.get_mut(&questions[1].id).unwrap().text = "Details".into();
    assert!(store.answer_question(&id, &item.id, contradictory).is_err());
    assert!(store.pending_question(&id)?.is_some());

    let (resolved, message) = store.answer_question(&id, &item.id, answers.clone())?;
    assert_eq!(resolved.state, crate::model::ItemState::Resolved);
    let message = message.unwrap();
    let delivered: Value = serde_json::from_str(message.prompt.split("\n\n").nth(1).unwrap())?;
    assert_eq!(delivered[0]["answer"]["selected"], json!(["Two"]));
    assert!(delivered[0]["answer"].get("skipped").is_none());
    assert_eq!(delivered[1]["answer"]["skipped"], json!(true));
    assert!(message.prompt.contains("\"skipped\": true"));

    let all = store.ask_question(&id, json!({"questions":[{"question":"Proceed?"}]}))?;
    answers = [(all.id.clone(), skip())].into();
    let (skipped, message) = store.answer_question(&id, &all.id, answers)?;
    assert_eq!(skipped.state, crate::model::ItemState::Resolved);
    assert!(
        skipped.request.unwrap().questions[0]
            .answer
            .as_ref()
            .unwrap()
            .skipped
    );
    assert_eq!(message.unwrap().answer_to.as_deref(), Some(all.id.as_str()));
    assert!(store.pending_question(&id)?.is_none());
    Ok(())
}

#[test]
fn persisted_single_question_remains_answerable() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"persisted-question","threadId":id,"kind":"question","state":"pending","text":"Proceed?",
        "request":{"id":"persisted-question","question":true,"questions":[{
            "id":"persisted-question","question":"Proceed?","options":[],"multiple":false
        }]}
    }}))?;
    drop(store);
    let mut store = Store::open(root.path())?;
    let (resolved, message) = store.answer_question(
        &id,
        "persisted-question",
        [(
            "persisted-question".into(),
            Answer {
                skipped: false,
                attachments: Vec::new(),
                selected: vec![],
                text: "Proceed".into(),
            },
        )]
        .into(),
    )?;
    assert_eq!(resolved.state, crate::model::ItemState::Resolved);
    assert!(message.is_some());
    assert!(store.pending_question(&id)?.is_none());
    Ok(())
}

#[test]
fn compaction_count_survives_transcript_pagination_and_reopen() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    assert_eq!(store.stats(&id)?["compactions"], 0);
    for thread in [&id, &other, &other] {
        store.event(&json!({"threadId":thread,"kind":"compaction","items":[]}))?;
    }
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"compaction-marker","threadId":id,"kind":"compaction","state":"complete","text":"Context compacted"
    }}))?;
    for index in 0..101 {
        store.event(&json!({"threadId":id,"kind":"item","item":{
            "id":format!("later-{index}"),"threadId":id,"kind":"user","state":"complete","text":"Later message"
        }}))?;
    }
    let page = store.transcript_page(&id, None)?;
    assert!(page["before"].is_number());
    assert!(
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["kind"] != "compaction")
    );
    assert_eq!(store.stats(&id)?["compactions"], 1);
    assert_eq!(store.stats(&other)?["compactions"], 2);
    let earlier = store.transcript_page(&id, page["before"].as_i64())?;
    assert_eq!(earlier["items"][0]["kind"], "compaction");
    assert_eq!(store.stats(&id)?["compactions"], 1);
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.stats(&id)?["compactions"], 1);
    assert_eq!(store.stats(&other)?["compactions"], 2);
    Ok(())
}

#[test]
fn context_usage_keeps_provider_counts_until_compaction() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let usage = |store: &mut Store, used, estimated, window| {
        store.event(&json!({"threadId":id,"kind":"usage","used":used,"estimated":estimated,"window":window,"trigger":window / 2}))
    };
    usage(&mut store, 290_000_u64, true, 272_000_u64)?;
    assert_eq!(store.stats(&id)?["usage"]["used"], 290_000);
    usage(&mut store, 55_000, false, 272_000)?;
    usage(&mut store, 310_000, true, 1_000_000)?;
    store.event(&json!({"threadId":other,"kind":"usage","used":10,"estimated":false}))?;
    let stats = store.stats(&id)?;
    assert_eq!(stats["usage"]["used"], 55_000);
    assert_eq!(stats["usage"]["estimated"], false);
    assert_eq!(stats["usage"]["window"], 1_000_000);
    assert_eq!(stats["usage"]["trigger"], 500_000);
    usage(&mut store, 60_000, false, 1_000_000)?;
    assert_eq!(store.stats(&id)?["usage"]["used"], 60_000);
    store.event(&json!({"threadId":id,"kind":"compaction","items":[]}))?;
    assert!(store.stats(&id)?["usage"].is_null());
    usage(&mut store, 20_000, true, 272_000)?;
    assert_eq!(store.stats(&id)?["usage"]["used"], 20_000);
    assert_eq!(store.stats(&id)?["usage"]["estimated"], true);
    usage(&mut store, 19_000, false, 272_000)?;
    usage(&mut store, 250_000, true, 272_000)?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.stats(&id)?["usage"]["used"], 19_000);
    assert_eq!(store.stats(&id)?["usage"]["estimated"], false);
    Ok(())
}

#[test]
fn closing_unused_threads_deletes_every_record_without_retiring() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    for placement in ["active", "backlog", "retired"] {
        let id = create(&mut store, root.path())?;
        store.patch(json!({"id":id,"placement":placement}))?;
        store.viewing = Some(id.clone());
        assert!(store.delete_empty_thread(&id)?.is_some());
        assert!(store.viewing.is_none());
        assert!(store.thread(&id).is_err());
        for table in ["threads", "events", "journal", "workspaces"] {
            let key = if table == "threads" {
                "id"
            } else {
                "thread_id"
            };
            let count: i64 = store.conn.query_row(
                &format!("SELECT count(*) FROM {table} WHERE {key}=?1"),
                [&id],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0, "{placement}: {table}");
        }
    }
    drop(store);
    assert!(Store::open(root.path())?.threads()?.is_empty());
    Ok(())
}

#[test]
fn an_empty_thread_joined_to_a_warp_on_a_shared_cwd_is_closable() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let warp = store.create_warp("River Pilot cloud harness")?;
    let captain = create(&mut store, root.path())?;
    let reviewer = create(&mut store, root.path())?;
    for watcher in [&captain, &reviewer] {
        store.assign_warp(watcher, Some(&warp.id))?;
        store.subscribe(watcher, crate::delegation::WatchScope::Warp, None)?;
    }
    store.flush_watch_outbox(None)?;
    let id = create(&mut store, root.path())?;
    store.patch(json!({"id":id,"title":"New thread","untitled":true}))?;
    store.assign_warp(&id, Some(&warp.id))?;
    store.journal(&id, "warp", "Warp changed", json!({"warp":warp.id}))?;
    store.watch_created(&id);
    assert_eq!(store.flush_watch_outbox(None)?.len(), 2);
    store.conn.execute(
        "UPDATE peer_inbox SET consumed=1 WHERE recipient=?1",
        [&reviewer],
    )?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.cwd, store.thread(&captain)?.cwd);
    assert!(!thread.closable, "only the UI's view carries the verdict");
    assert!(store.view(&thread)?.closable);
    assert_eq!(
        serde_json::to_value(store.view(&thread)?)?["closable"],
        true
    );

    assert_eq!(
        store.delete_empty_thread(&id)?,
        Some(vec![captain.clone()]),
        "watchers whose pending digest was dropped"
    );
    let digests = |consumed: i64| -> Result<i64> {
        Ok(store.conn.query_row(
            "SELECT count(*) FROM peer_inbox WHERE json_extract(body,'$.from')=?1 AND consumed=?2",
            params![id, consumed],
            |row| row.get(0),
        )?)
    };
    assert_eq!(digests(0)?, 0, "undelivered digests about a deleted thread");
    assert_eq!(
        digests(1)?,
        1,
        "delivered digests stay in the watcher's records"
    );
    assert!(store.thread(&captain).is_ok());
    Ok(())
}

#[test]
fn the_closable_verdict_matches_what_closing_does() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let used = create(&mut store, root.path())?;
    store.event(&json!({"threadId":used,"kind":"item","item":{"id":"user","threadId":used,"kind":"user","text":"Keep this","state":"complete"}}))?;
    let drafted = create(&mut store, root.path())?;
    store.patch(json!({"id":drafted,"draft":"Unsent"}))?;
    let sender = create(&mut store, root.path())?;
    let recipient = create(&mut store, root.path())?;
    store.post_peer(
        &recipient,
        &sender,
        None,
        crate::delegation::PeerKind::Message,
        "Keep this",
    )?;
    let renamed = create(&mut store, root.path())?;
    for id in [&used, &drafted, &sender, &recipient, &renamed] {
        let closable = store.view(&store.thread(id)?)?.closable;
        assert_eq!(store.delete_empty_thread(id)?.is_some(), closable, "{id}");
    }
    assert!(store.thread(&used).is_ok());
    assert!(store.thread(&drafted).is_ok());
    assert!(store.thread(&sender).is_ok());
    assert!(store.thread(&recipient).is_ok());
    assert!(store.thread(&renamed).is_err());
    Ok(())
}

#[test]
fn a_new_thread_whose_workspace_refresh_saw_another_branch_still_closes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.patch(json!({"id":id,"title":"New thread","untitled":true}))?;
    store.journal(
        &id,
        "git",
        "Git: feature at 0123abc",
        json!({"branch":"feature","head":"0123abc"}),
    )?;
    assert!(store.view(&store.thread(&id)?)?.closable);
    assert!(store.delete_empty_thread(&id)?.is_some());
    assert!(store.thread(&id).is_err());
    Ok(())
}

#[test]
fn the_closable_verdict_reads_only_the_candidates_references() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let busy = create(&mut store, root.path())?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
        INSERT INTO peer_inbox(recipient,body) SELECT ?1,json_object('id','bulk-'||x,'kind','message','from',?1,'text',?2) FROM n",
        params![busy, "x".repeat(512)],
    )?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<5000)
        INSERT INTO requests(id,thread_id,body) SELECT 'bulk-'||x,?1,json_object('caller',json_object('kind','thread','thread',?1),'text',?2) FROM n",
        params![busy, "x".repeat(512)],
    )?;
    let parent = create(&mut store, root.path())?;
    let child = create(&mut store, root.path())?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.parent',?2) WHERE id=?1",
        params![child, parent],
    )?;
    let caller = create(&mut store, root.path())?;
    store.conn.execute(
        "INSERT INTO requests(id,thread_id,body) VALUES('called',?1,json_object('caller',json_object('kind','thread','thread',?2)))",
        params![busy, caller],
    )?;
    let sender = create(&mut store, root.path())?;
    let watched = create(&mut store, root.path())?;
    for (from, kind) in [(&sender, "message"), (&watched, "watch")] {
        store.conn.execute(
            "INSERT INTO peer_inbox(recipient,body) VALUES(?1,json_object('id',?2,'kind',?3,'from',?2))",
            params![busy, from, kind],
        )?;
    }
    let empty = create(&mut store, root.path())?;
    let candidates = [&parent, &caller, &sender, &watched, &empty]
        .into_iter()
        .map(|id| store.thread(id))
        .collect::<Result<Vec<_>>>()?;

    let steps = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = steps.clone();
    store.conn.progress_handler(
        100,
        Some(move || {
            counted.fetch_add(100, Ordering::Relaxed);
            false
        }),
    )?;
    let closable = store.closable_ids(&candidates);
    store.conn.progress_handler(0, None::<fn() -> bool>)?;
    let mut closable: Vec<String> = closable?.into_iter().collect();
    closable.sort();
    let mut expected = vec![watched, empty];
    expected.sort();
    assert_eq!(closable, expected);
    let steps = steps.load(Ordering::Relaxed);
    assert!(
        steps < 2_000,
        "closable_ids ran {steps} VM steps over 25,000 other threads' references"
    );
    Ok(())
}

#[test]
fn closing_preserves_configured_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    for patch in [
        json!({"persistent":{"tickSecs":60}}),
        json!({"delegate":true}),
        json!({"publication":{"name":"helper","description":"Shared helper"}}),
        json!({"sleep":{"until":"2099-01-01T00:00:00Z","reminder":"Later","pending":false}}),
        json!({"reminder":{"until":"2099-01-01T00:00:00Z","text":"Later"}}),
        json!({"forkedFrom":{"threadId":"source","eventSeq":0}}),
    ] {
        let id = create(&mut store, root.path())?;
        let mut thread = serde_json::to_value(store.thread(&id)?)?;
        thread
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        store.save_thread(&serde_json::from_value(thread)?)?;
        assert!(store.delete_empty_thread(&id)?.is_none(), "{patch}");
        assert_eq!(store.thread(&id)?.placement, Placement::Active);
    }
    let id = create(&mut store, root.path())?;
    let child_id = create(&mut store, root.path())?;
    let mut child = store.thread(&child_id)?;
    child.parent = Some(id.clone());
    store.save_thread(&child)?;
    assert!(store.delete_empty_thread(&id)?.is_none());
    assert!(store.delete_empty_thread(&child.id)?.is_none());
    Ok(())
}

#[test]
fn empty_retirement_deletes_metadata_but_not_workspaces() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let file = root.path().join("work.txt");
    fs_err::write(&file, "keep this work")?;
    assert!(store.delete_empty_retired(&id)?.is_none());
    store.record(
        Some(&id),
        &json!({"kind":"action","action":"set_placement"}),
    )?;
    store.patch(json!({"id":id,"placement":"retired"}))?;
    store.viewing = Some(id.clone());
    assert!(store.delete_empty_retired(&id)?.is_some());
    assert!(store.thread(&id).is_err());
    assert!(store.viewing.is_none());
    assert_eq!(store.threads()?.len(), 1);
    assert_eq!(store.thread(&other)?.id, other);
    for table in ["events", "journal", "workspaces"] {
        let count: i64 = store.conn.query_row(
            &format!("SELECT count(*) FROM {table} WHERE thread_id=?1"),
            [&id],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0, "{table}");
    }
    assert_eq!(fs_err::read_to_string(file)?, "keep this work");
    Ok(())
}

#[test]
fn retirement_preserves_durable_content() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    for content in [
        "draft",
        "instructions",
        "hold",
        "document",
        "message",
        "history",
        "queue",
        "artifact",
        "milestone",
        "pr",
        "journal",
    ] {
        let id = create(&mut store, root.path())?;
        match content {
            "draft" | "instructions" | "hold" | "document" => {
                store.patch(json!({"id":id, (content):"Keep this work"}))?;
            }
            "message" => {
                store.event(&json!({"threadId":id,"kind":"item","item":{"id":"user","threadId":id,"kind":"user","text":"Keep this work","state":"complete"}}))?;
            }
            "history" => store.record(
                Some(&id),
                &json!({"kind":"modelItem","item":{"type":"message","role":"user","content":[]}}),
            )?,
            "queue" => {
                store.enqueue(&id, "Next task".into(), Vec::new(), Vec::new())?;
            }
            "artifact" => {
                store.update_artifact(&id, &artifact())?;
            }
            "milestone" => {
                store.record_milestone(&id, &milestone("work.txt"))?;
            }
            "pr" => {
                store.save_pr(
                    &id,
                    json!({"id":id,"url":"https://github.com/river-pilot/repo/pull/42","state":"OPEN"}),
                )?;
            }
            "journal" => store.journal(&id, "commit", "Saved work", json!({}))?,
            _ => unreachable!(),
        }
        assert!(store.delete_empty_thread(&id)?.is_none(), "{content}");
        assert_eq!(store.thread(&id)?.placement, Placement::Active);
        store.patch(json!({"id":id,"placement":"retired"}))?;
        assert!(store.delete_empty_retired(&id)?.is_none(), "{content}");
        assert_eq!(
            store.thread(&id)?.placement,
            crate::model::Placement::Retired
        );
    }
    let count = store.threads()?.len();
    drop(store);
    assert_eq!(Store::open(root.path())?.threads()?.len(), count);
    Ok(())
}

#[test]
fn startup_deletes_existing_empty_retired_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let retired = create(&mut store, root.path())?;
    let active = create(&mut store, root.path())?;
    let kept = create(&mut store, root.path())?;
    store.event(&json!({"threadId":kept,"kind":"item","item":{"id":"reply","threadId":kept,"kind":"assistant","state":"complete","text":"Done"}}))?;
    store.patch(json!({"id":retired,"placement":"retired"}))?;
    store.patch(json!({"id":kept,"placement":"retired"}))?;
    drop(store);
    let store = Store::open(root.path())?;
    let mut ids: Vec<String> = store
        .threads()?
        .into_iter()
        .map(|thread| thread.id)
        .collect();
    ids.sort();
    let mut expected = vec![active, kept];
    expected.sort();
    assert_eq!(ids, expected);
    drop(store);
    assert_eq!(Store::open(root.path())?.threads()?.len(), 2);
    Ok(())
}

#[test]
fn restart_and_ui_patches_preserve_runtime_identity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"status","status":"waiting","turn":true}))?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"approval","threadId":id,"kind":"approval","state":"pending","text":"Write?"}}))?;
    let saved = store.patch(
        json!({"id":id,"draft":"Next message","placement":"backlog","hold":"Waiting for CI"}),
    )?;
    assert!(saved.status == Status::Waiting);
    assert!(
        store
            .patch(json!({"id":id,"provider":"anthropic"}))
            .is_err()
    );
    assert!(store.patch(json!({"id":id,"status":"idle"})).is_err());
    assert!(store.patch(json!({"id":id,"placement":"retired"})).is_err());
    drop(store);
    let store = Store::open(root.path())?;
    assert!(store.thread(&id)?.status == Status::Disconnected);
    assert_eq!(store.snapshot()?["items"][0]["state"], "resolved");
    Ok(())
}

#[test]
fn restart_settles_tools_left_active_in_failed_turns() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    for (tool_id, state) in [
        ("pending", "pending"),
        ("running", "running"),
        ("done", "complete"),
    ] {
        store.event(&json!({"threadId":id,"kind":"item","item":{
            "id":tool_id,"threadId":id,"kind":"tool","state":state,"text":"sleep 30",
            "tool":{"name":"bash","arguments":{"command":"sleep 30"},"output":"Partial output"}
        }}))?;
    }
    store.event(&json!({"threadId":id,"kind":"status","status":"failed"}))?;
    drop(store);
    let store = Store::open(root.path())?;
    let items = store.snapshot()?["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 3);
    for item in &items {
        assert_eq!(item["state"], "complete");
        if item["id"] == "done" {
            assert_eq!(item["tool"]["output"], "Partial output");
        } else {
            let output = item["tool"]["output"].as_str().unwrap();
            assert!(output.starts_with("Partial output"));
            assert!(output.contains("interrupted"));
            assert_eq!(item["doneAt"], item["at"]);
        }
    }
    drop(store);
    assert_eq!(Store::open(root.path())?.snapshot()?["items"], json!(items));
    Ok(())
}

#[test]
fn history_folds_model_items_and_compactions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let user =
        json!({"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]});
    let reply = json!({"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"yo"}]});
    let summary = json!({"type":"message","role":"user","content":[{"type":"input_text","text":"[summary]"}]});
    store.event(&json!({"threadId":id,"kind":"modelItem","item":user}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":reply}))?;
    assert_eq!(store.history(&id)?.active.len(), 2);
    store.event(&json!({"threadId":id,"kind":"compaction","items":[summary]}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":user}))?;
    let history = store.history(&id)?;
    assert_eq!(history.active.len(), 2);
    assert_eq!(
        serde_json::to_value(&history.active[0])?["content"][0]["text"],
        "[summary]"
    );
    assert_eq!(
        history.originals, history.active,
        "history starts from the compaction, not the first item"
    );
    Ok(())
}

/// A restart reloads the running placeholder the model saw, and a result
/// recorded while the model sampled comes back after the response's items
/// with the image recorded after it. A crash before the response is recorded
/// keeps the result where it was recorded. Readers that predate
/// `placeholderItem` and `heldMoved` see neither, which is how they ordered
/// this history.
#[test]
fn history_keeps_running_placeholders_and_moves_held_results() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let call =
        json!({"type":"function_call","call_id":"slow","name":"view_image","arguments":"{}"});
    let placeholder = json!({"type":"function_call_output","call_id":"slow","output":river_pilot_harness::context::RUNNING_PLACEHOLDER});
    let result = json!({"type":"function_call_output","call_id":"slow","output":"Image attached"});
    let image = json!({"type":"message","role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,AA=="}]});
    let reply = json!({"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"waiting"}]});
    store.event(&json!({"threadId":id,"kind":"modelItem","item":call}))?;
    store.event(&json!({"threadId":id,"kind":"placeholderItem","item":placeholder}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":result}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":image}))?;
    assert_eq!(
        serde_json::to_value(store.history(&id)?.active)?,
        json!([call, placeholder, result, image]),
        "a crash mid-response keeps the completed result"
    );
    store.event(&json!({"threadId":id,"kind":"modelItem","item":reply}))?;
    store.event(&json!({"threadId":id,"kind":"heldMoved","items":[{"callId":"slow"}]}))?;
    let history = store.history(&id)?;
    assert_eq!(
        serde_json::to_value(&history.active)?,
        json!([call, placeholder, reply, result, image])
    );
    assert_eq!(
        serde_json::to_value(&history.originals)?,
        serde_json::to_value(&history.active)?
    );
    let released_reader: Vec<Value> = crate::store::rows(
        &store.conn,
        "SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('modelItem','durableItem','compaction','toolOutputCapture') ORDER BY seq",
        [&id],
    )?
    .into_iter()
    .map(|event| event["item"].clone())
    .collect();
    assert_eq!(released_reader, [call, result, image, reply]);
    Ok(())
}

#[test]
fn history_reads_the_last_compaction_only_and_matches_a_full_replay() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let long = "x".repeat(river_pilot_harness::tools::DEFAULT_MAX_OUTPUT + 1);
    let call = |n: u32| json!({"type":"function_call","call_id":format!("c{n}"),"name":"shell","arguments":"{}"});
    let output =
        |n: u32| json!({"type":"function_call_output","call_id":format!("c{n}"),"output":long});
    let model = |item: Value| json!({"threadId":id,"kind":"modelItem","item":item});
    let capture = |n: u32| {
        json!({"threadId":id,"kind":"toolOutputCapture","item":{
            "type":"function_call_output","call_id":format!("c{n}"),"output":"bounded","capture":format!("/captures/c{n}.txt")
        }})
    };
    for n in 0..3 {
        store.event(&model(call(n)))?;
        store.event(&model(output(n)))?;
    }
    store.event(&capture(0))?;
    store.event(&json!({"threadId":id,"kind":"compaction","items":[output(1)]}))?;
    let earlier: i64 = store
        .conn
        .query_row("SELECT max(seq) FROM events", [], |row| row.get(0))?;
    for n in 3..6 {
        store.event(&model(call(n)))?;
        store.event(&model(output(n)))?;
    }
    store.event(
        &json!({"threadId":id,"kind":"compaction","items":[],"full":[output(1), output(4)]}),
    )?;
    store.event(&capture(1))?;
    store.event(&capture(4))?;
    for n in 6..9 {
        store.event(&model(call(n)))?;
        store.event(&model(output(n)))?;
        if n == 6 {
            store.event(&model(json!({"type":"message","role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,AA=="}]})))?;
        }
    }
    store.event(
        &json!({"threadId":id,"kind":"heldMoved","items":[{"callId":"c6"},{"callId":"c7"}]}),
    )?;
    store.event(&capture(6))?;
    store.event(&capture(7))?;
    store.event(&capture(8))?;
    let replayed = replay_every_history_event(&store, &id)?;
    let history = store.history(&id)?;
    assert_eq!(history.originals, replayed.originals);
    assert_eq!(history.active, replayed.active);
    assert_eq!(history.active.len(), 9);
    store.conn.execute(
        "UPDATE events SET body=json_set(body,'$.items','unreadable') WHERE seq=?1",
        [earlier],
    )?;
    let after = store.history(&id)?;
    assert_eq!(after.originals, replayed.originals);
    assert_eq!(
        after.active, replayed.active,
        "an earlier compaction's snapshot is never read"
    );
    Ok(())
}

#[test]
fn history_of_a_long_thread_reads_only_from_its_last_compaction() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
        INSERT INTO events(thread_id,body) SELECT ?1,json_object('kind','modelItem','item',json_object('type','message','role','user','content',json_array(json_object('type','input_text','text',?2)))) FROM n",
        params![id, "x".repeat(1024)],
    )?;
    let summary = json!({"type":"message","role":"user","content":[{"type":"input_text","text":"[summary]"}]});
    let request = json!({"type":"message","id":"request-1","role":"user","content":[{"type":"input_text","text":"keep going"}]});
    store.event(&json!({"threadId":id,"kind":"compaction","items":[summary, request]}))?;
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = steps.clone();
    store.conn.progress_handler(
        100,
        Some(move || {
            counted.fetch_add(100, std::sync::atomic::Ordering::Relaxed);
            false
        }),
    )?;
    let history = store.history(&id);
    store.conn.progress_handler(0, None::<fn() -> bool>)?;
    let history = history?;
    assert_eq!(
        serde_json::to_value(&history.active)?,
        json!([summary, request])
    );
    assert_eq!(history.originals, history.active);
    assert_eq!(history.input_id.as_deref(), Some("request-1"));
    let steps = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        steps < 20_000,
        "loading the history ran {steps} VM steps over 20,000 items before its compaction"
    );
    Ok(())
}

#[test]
fn history_names_the_request_a_compaction_summarized_away() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let request = json!({"type":"message","id":"request-1","role":"user","content":[{"type":"input_text","text":"do the long task"}]});
    store.event(&json!({"threadId":id,"kind":"modelItem","item":request}))?;
    for n in 0..3 {
        store.event(&json!({"threadId":id,"kind":"modelItem","item":{"type":"function_call","call_id":format!("c{n}"),"name":"shell","arguments":"{}"}}))?;
        store.event(&json!({"threadId":id,"kind":"modelItem","item":{"type":"function_call_output","call_id":format!("c{n}"),"output":"ok"}}))?;
    }
    let summary = json!({"type":"message","role":"user","content":[{"type":"input_text","text":"[summary]"}]});
    store.event(&json!({"threadId":id,"kind":"compaction","items":[summary]}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":{"type":"function_call","call_id":"c3","name":"shell","arguments":"{}"}}))?;
    let history = store.history(&id)?;
    assert_eq!(history.originals.len(), 2, "{:?}", history.originals);
    assert_eq!(history.originals, history.active);
    assert_eq!(
        river_pilot_harness::History::newest_input_id(&history.originals),
        None
    );
    assert_eq!(history.input_id.as_deref(), Some("request-1"));
    Ok(())
}

fn replay_every_history_event(store: &Store, id: &str) -> Result<river_pilot_harness::History> {
    let events = crate::store::rows(
        &store.conn,
        "SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('modelItem','durableItem','memoryItem','placeholderItem','hostedItem','heldMoved','compaction','toolOutputCapture') ORDER BY seq",
        [id],
    )?;
    let mut history = river_pilot_harness::History::default();
    for event in events {
        match event["kind"].as_str() {
            Some("compaction") => {
                let snapshot = if event["full"].is_array() {
                    &event["full"]
                } else {
                    &event["items"]
                };
                history.active = serde_json::from_value(snapshot.clone())?;
                history.originals.clone_from(&history.active);
            }
            Some("toolOutputCapture") => {
                let river_pilot_harness::Item::FunctionCallOutput(captured) =
                    serde_json::from_value(event["item"].clone())?
                else {
                    anyhow::bail!("tool output capture is not a function call output");
                };
                for item in history.originals.iter_mut().chain(&mut history.active) {
                    if let river_pilot_harness::Item::FunctionCallOutput(output) = item
                        && output.call_id == captured.call_id
                    {
                        if output.output.chars().count()
                            > river_pilot_harness::tools::DEFAULT_MAX_OUTPUT
                        {
                            output.output.clone_from(&captured.output);
                        }
                        output.capture.clone_from(&captured.capture);
                    }
                }
            }
            Some("heldMoved") => {
                let held: Vec<river_pilot_harness::HeldItem> =
                    serde_json::from_value(event["items"].clone())?;
                river_pilot_harness::HeldItem::move_to_end(&held, &mut history.active);
                river_pilot_harness::HeldItem::move_to_end(&held, &mut history.originals);
            }
            _ => {
                let item: river_pilot_harness::Item =
                    serde_json::from_value(event["item"].clone())?;
                history.active.push(item.clone());
                history.originals.push(item);
            }
        }
    }
    river_pilot_harness::compaction::fill_placeholders(&mut history.active);
    Ok(history)
}

#[test]
fn ordering_is_atomic_and_independent_of_activity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let ids = (0..10)
        .map(|_| create(&mut store, root.path()))
        .collect::<Result<Vec<_>>>()?;
    store.reorder(&ids[9], 0, None)?;
    store.event(&json!({"threadId":ids[4],"kind":"status","status":"running"}))?;
    assert_eq!(store.threads()?[0].id, ids[9]);
    store.patch(json!({"id":ids[9],"placement":"backlog"}))?;
    store.reorder(&ids[8], 0, None)?;
    let all = store.threads()?;
    assert_eq!(
        all.iter()
            .find(|t| t.placement == crate::model::Placement::Active)
            .map(|t| &t.id),
        Some(&ids[8])
    );
    Ok(())
}

/// A move returns only the rows it changed: every caller announces each
/// returned row to windows and peers, so a whole list per move is a storm.
#[test]
fn a_move_returns_only_the_rows_it_changed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let ids = (0..10)
        .map(|_| create(&mut store, root.path()))
        .collect::<Result<Vec<_>>>()?;
    store.reorder(&ids[0], 0, None)?;
    let changed = store.reorder(&ids[9], 8, None)?;
    let mut moved: Vec<&str> = changed.iter().map(|thread| thread.id.as_str()).collect();
    moved.sort_unstable();
    let mut expected = vec![ids[8].as_str(), ids[9].as_str()];
    expected.sort_unstable();
    assert_eq!(moved, expected);
    let again = store.reorder(&ids[9], 8, None)?;
    assert_eq!(
        again.iter().map(|thread| &thread.id).collect::<Vec<_>>(),
        [&ids[9]]
    );
    Ok(())
}

#[test]
fn warp_palette_colors_allocate_and_round_trip() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    for color in 0..14 {
        let warp = store.create_warp(&format!("Color {color}"))?;
        assert_eq!(warp.color, color);
        let selected = 13 - color;
        assert_eq!(
            store.update_warp(&warp.id, None, Some(selected))?.color,
            selected
        );
        assert_eq!(store.warp(&warp.id)?.color, selected);
        store.update_warp(&warp.id, None, Some(color))?;
    }
    Ok(())
}

#[test]
fn warp_resolves_by_id_exact_name_then_case_insensitive_name() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let nova = store.create_warp("nova-hero")?;
    let lower = store.create_warp("meridian")?;
    let upper = store.create_warp("Meridian")?;
    let twin_a = store.create_warp("Twin")?;
    let twin_b = store.create_warp("Twin")?;

    assert_eq!(store.resolve_warp(&nova.id)?.id, nova.id);
    assert_eq!(store.resolve_warp("nova-hero")?.id, nova.id);
    assert_eq!(store.resolve_warp("NOVA-Hero")?.id, nova.id);
    assert_eq!(store.resolve_warp("meridian")?.id, lower.id);
    assert_eq!(store.resolve_warp("Meridian")?.id, upper.id);

    let ambiguous = format!("{:#}", store.resolve_warp("MERIDIAN").unwrap_err());
    assert!(ambiguous.contains(&lower.id), "{ambiguous}");
    assert!(ambiguous.contains(&upper.id), "{ambiguous}");
    let twins = format!("{:#}", store.resolve_warp("Twin").unwrap_err());
    assert!(twins.contains(&twin_a.id), "{twins}");
    assert!(twins.contains(&twin_b.id), "{twins}");

    let missing = format!("{:#}", store.resolve_warp("nowhere").unwrap_err());
    assert!(
        missing.contains("No warp has the id or name \"nowhere\""),
        "{missing}"
    );
    Ok(())
}

/// A move writes the rows it changes and no others: the two threads that
/// trade places, not every thread of the placement.
#[test]
fn a_move_writes_only_the_rows_it_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    for _ in 0..6 {
        create(&mut store, root.path())?;
    }
    store.arrange(Placement::Active)?;
    let order = |store: &Store| -> Result<Vec<String>> {
        Ok(store.threads()?.into_iter().map(|t| t.id).collect())
    };
    let before = order(&store)?;
    let head = crate::log::head(&store.conn)?.0;

    store.reorder(&before[5], 4, None)?;
    let mut after = before.clone();
    after.swap(4, 5);
    assert_eq!(order(&store)?, after);
    let mut written: Vec<String> = store
        .conn
        .prepare("SELECT DISTINCT key FROM log WHERE seq>?1 AND tbl='threads'")?
        .query_map([head], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    written.sort();
    let mut traded = vec![before[4].clone(), before[5].clone()];
    traded.sort();
    assert_eq!(written, traded);

    let head = crate::log::head(&store.conn)?.0;
    store.arrange(Placement::Active)?;
    assert_eq!(crate::log::head(&store.conn)?.0, head, "nothing to arrange");
    Ok(())
}

/// An event writes the thread's row only when it changes the thread: every
/// write of a row is a change-log entry each window and peer is sent.
#[test]
fn an_event_writes_the_thread_row_only_when_it_changes_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    let logged = |store: &Store, after: i64| -> Result<i64> {
        Ok(store.conn.query_row(
            "SELECT count(*) FROM log WHERE seq>?1 AND tbl='threads' AND key=?2",
            rusqlite::params![after, id],
            |row| row.get(0),
        )?)
    };

    let head = crate::log::head(&store.conn)?.0;
    let row = store.thread(&id)?;
    store.event(
        &json!({"kind":"usage","threadId":id,"used":1,"window":1000,"trigger":900,"estimated":true}),
    )?;
    store.event(&json!({"kind":"item","threadId":id,"item":{
        "id":"a1","threadId":id,"kind":"assistant","text":"hi","state":"complete"
    }}))?;
    assert_eq!(logged(&store, head)?, 0, "neither event changed the thread");
    assert_eq!(
        serde_json::to_value(store.thread(&id)?)?,
        serde_json::to_value(&row)?
    );
    assert!(
        crate::log::head(&store.conn)?.0 > head,
        "the item and the usage event are logged as their own rows"
    );

    let head = crate::log::head(&store.conn)?.0;
    store.event(&json!({"kind":"tools","threadId":id,"running":["build"],"waiting":true}))?;
    assert_eq!(logged(&store, head)?, 1);
    assert_eq!(store.thread(&id)?.running_tools, ["build"]);
    store.event(&json!({"kind":"tools","threadId":id,"running":["build"],"waiting":true}))?;
    assert_eq!(
        logged(&store, head)?,
        1,
        "the same tools again change nothing"
    );
    Ok(())
}

#[test]
fn warps_keep_their_threads_together_and_dissolve_in_place() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let ids = (0..5)
        .map(|_| create(&mut store, root.path()))
        .collect::<Result<Vec<_>>>()?;
    let at = |order: &[usize]| order.iter().map(|&i| ids[i].clone()).collect::<Vec<_>>();
    let order = |store: &Store| -> Result<Vec<String>> {
        Ok(store.threads()?.into_iter().map(|t| t.id).collect())
    };
    let warp = store.create_warp("  Build  ")?;
    assert_eq!(warp.name, "Build");
    assert_ne!(store.create_warp("Other")?.color, warp.color);
    assert!(store.create_warp(" ").is_err());

    store.assign_warp(&ids[0], Some(&warp.id))?;
    store.assign_warp(&ids[3], Some(&warp.id))?;
    assert_eq!(order(&store)?, at(&[0, 3, 1, 2, 4]));

    store.reorder(&ids[4], 1, None)?;
    assert_eq!(order(&store)?, at(&[0, 3, 4, 1, 2]));

    store.reorder(&ids[2], 1, Some(&warp.id))?;
    assert_eq!(order(&store)?, at(&[0, 2, 3, 4, 1]));

    store.patch(json!({"id":ids[2],"placement":"backlog"}))?;
    store.patch(json!({"id":ids[2],"placement":"active"}))?;
    store.arrange(crate::model::Placement::Active)?;
    assert_eq!(order(&store)?, at(&[0, 3, 2, 4, 1]));

    assert_eq!(store.delete_warp(&warp.id)?.len(), 3);
    assert!(store.threads()?.iter().all(|t| t.warp.is_none()));
    assert_eq!(order(&store)?, at(&[0, 3, 2, 4, 1]));
    assert!(store.warp(&warp.id).is_err());
    assert!(store.reorder(&ids[1], 0, Some(&warp.id)).is_err());
    Ok(())
}

#[test]
fn a_delegate_reaches_any_live_thread_and_others_stay_in_their_warp() -> Result<()> {
    use crate::warps::sibling;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, root.path())?;
    let peer = create(&mut store, root.path())?;
    let worker = create(&mut store, root.path())?;
    let loner = create(&mut store, root.path())?;
    let retired = create(&mut store, root.path())?;
    let staff = store.create_warp("Staff")?;
    let build = store.create_warp("Build")?;
    store.assign_warp(&chief, Some(&staff.id))?;
    store.assign_warp(&peer, Some(&staff.id))?;
    store.assign_warp(&worker, Some(&build.id))?;
    store.assign_warp(&retired, Some(&build.id))?;
    store.patch(json!({"id":retired,"placement":"retired"}))?;

    assert_eq!(sibling(&store, &chief, &peer)?.id, peer);
    let refused = sibling(&store, &chief, &worker).unwrap_err();
    assert!(refused.to_string().contains("not in this thread's warp"));
    assert!(sibling(&store, &chief, &loner).is_err());
    assert!(sibling(&store, &loner, &worker).is_err());

    store.set_delegate(&chief, true)?;
    assert_eq!(sibling(&store, &chief, &worker)?.id, worker);
    assert_eq!(sibling(&store, &chief, &loner)?.id, loner);
    assert_eq!(sibling(&store, &chief, &peer)?.id, peer);
    assert!(
        sibling(&store, &chief, &retired)
            .unwrap_err()
            .to_string()
            .contains("retired")
    );
    assert!(sibling(&store, &chief, &chief).is_err());
    assert!(sibling(&store, &chief, "missing").is_err());
    assert!(sibling(&store, &worker, &chief).is_err());
    assert!(sibling(&store, &peer, &worker).is_err());
    Ok(())
}

#[test]
fn warp_styles_merge_reset_validate_and_round_trip() -> Result<()> {
    use crate::style::WarpStyle;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let warp = store.create_warp("Styled")?;
    assert!(warp.style.is_empty());
    assert!(json!(warp).get("style").is_none());

    let styled = store.style_warp(
        &warp.id,
        WarpStyle {
            name_font: Some("Avenir Next, 'Helvetica Neue', sans-serif".into()),
            name_size: Some(14.0),
            background: Some("oklch(0.3 0.05 250 / 40%)".into()),
            accent: Some("#ff8800".into()),
            ..WarpStyle::default()
        },
        false,
    )?;
    let merged = store.style_warp(
        &warp.id,
        WarpStyle {
            name_size: Some(16.5),
            outline: Some("rebeccapurple".into()),
            ..WarpStyle::default()
        },
        false,
    )?;
    assert_eq!(merged.style.name_font, styled.style.name_font);
    assert_eq!(merged.style.name_size, Some(16.5));
    assert_eq!(merged.style.accent.as_deref(), Some("#ff8800"));
    assert_eq!(merged.style.outline.as_deref(), Some("rebeccapurple"));
    assert_eq!(
        json!(merged.style)["nameSize"],
        json!(16.5),
        "the UI reads camelCase properties"
    );
    assert_eq!(store.warp(&warp.id)?, merged);
    assert_eq!(merged.name, warp.name);
    assert_eq!(merged.color, warp.color);

    for invalid in [
        WarpStyle {
            accent: Some("url(https://example.invalid/x.png)".into()),
            ..WarpStyle::default()
        },
        WarpStyle {
            background: Some("red; display: none".into()),
            ..WarpStyle::default()
        },
        WarpStyle {
            outline: Some("var(--accent)".into()),
            ..WarpStyle::default()
        },
        WarpStyle {
            thread_color: Some("#12345".into()),
            ..WarpStyle::default()
        },
        WarpStyle {
            thread_font: Some("Inter; color: red".into()),
            ..WarpStyle::default()
        },
        WarpStyle {
            name_font: Some(" ".into()),
            ..WarpStyle::default()
        },
        WarpStyle {
            thread_size: Some(7.5),
            ..WarpStyle::default()
        },
        WarpStyle {
            name_size: Some(f64::NAN),
            ..WarpStyle::default()
        },
    ] {
        assert!(
            store.style_warp(&warp.id, invalid.clone(), true).is_err(),
            "{invalid:?}"
        );
        assert_eq!(
            store.warp(&warp.id)?,
            merged,
            "a rejected style saves nothing"
        );
    }

    let replaced = store.style_warp(
        &warp.id,
        WarpStyle {
            thread_color: Some("hsl(120deg 40% 60%)".into()),
            ..WarpStyle::default()
        },
        true,
    )?;
    assert_eq!(
        replaced.style,
        WarpStyle {
            thread_color: Some("hsl(120deg 40% 60%)".into()),
            ..WarpStyle::default()
        }
    );
    let cleared = store.style_warp(&warp.id, WarpStyle::default(), true)?;
    assert!(cleared.style.is_empty());
    assert!(json!(cleared).get("style").is_none());
    assert!(
        store
            .style_warp("missing", WarpStyle::default(), true)
            .is_err()
    );
    Ok(())
}

#[test]
fn thread_styles_merge_reset_validate_and_skip_forks() -> Result<()> {
    use crate::style::ThreadStyle;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let before = store.thread(&id)?;
    assert!(before.style.is_empty());
    assert!(json!(before).get("style").is_none());

    store.style_thread(
        &id,
        ThreadStyle {
            color: Some("#39ff14".into()),
            font: Some("Menlo, monospace".into()),
            ..ThreadStyle::default()
        },
        false,
    )?;
    let styled = store.style_thread(
        &id,
        ThreadStyle {
            size: Some(15.0),
            background: Some("rgb(255 0 200 / 18%)".into()),
            ..ThreadStyle::default()
        },
        false,
    )?;
    assert_eq!(
        styled.style,
        ThreadStyle {
            color: Some("#39ff14".into()),
            font: Some("Menlo, monospace".into()),
            size: Some(15.0),
            background: Some("rgb(255 0 200 / 18%)".into()),
        }
    );
    assert_eq!(json!(store.thread(&id)?)["style"]["size"], json!(15.0));
    assert_eq!(store.thread(&id)?.title, before.title);

    for invalid in [
        ThreadStyle {
            background: Some("url(x.png)".into()),
            ..ThreadStyle::default()
        },
        ThreadStyle {
            size: Some(40.0),
            ..ThreadStyle::default()
        },
        ThreadStyle {
            font: Some("Inter}".into()),
            ..ThreadStyle::default()
        },
    ] {
        assert!(
            store.style_thread(&id, invalid.clone(), true).is_err(),
            "{invalid:?}"
        );
        assert_eq!(
            store.thread(&id)?.style,
            styled.style,
            "a rejected style saves nothing"
        );
    }

    let fork = store.fork(&id, None)?;
    assert!(fork.style.is_empty(), "a fork starts with the theme's look");

    assert!(
        store
            .style_thread(&id, ThreadStyle::default(), true)?
            .style
            .is_empty()
    );
    assert!(json!(store.thread(&id)?).get("style").is_none());
    Ok(())
}

#[test]
fn moving_the_last_family_dissolves_only_its_vacated_warp() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, root.path())?;
    let child = create(&mut store, root.path())?;
    let source = store.create_warp("Source")?;
    let destination = store.create_warp("Destination")?;
    let pending = store.create_warp("Not assigned yet")?;
    store.assign_warp(&parent, Some(&source.id))?;
    store.assign_warp(&child, Some(&source.id))?;
    store.delegate(&child, &parent)?;
    let mut archived = store.thread(&child)?;
    archived.delegation = Some(Delegation::Finished);
    archived.placement = Placement::Retired;
    store.save_thread(&archived)?;
    store.assign_warp(&parent, Some(&source.id))?;
    assert!(store.warp(&source.id).is_ok());
    assert!(store.assign_warp(&parent, Some("missing")).is_err());
    assert!(store.warp(&source.id).is_ok());
    store.assign_warp(&parent, Some(&destination.id))?;
    assert!(store.warp(&source.id).is_err());
    assert!(store.warp(&pending.id).is_ok());
    for id in [&parent, &child] {
        assert_eq!(
            store.thread(id)?.warp.as_deref(),
            Some(destination.id.as_str())
        );
    }
    assert_eq!(
        store.thread(&child)?.parent.as_deref(),
        Some(parent.as_str())
    );
    assert_eq!(store.thread(&child)?.placement, Placement::Retired);
    store.reorder(&parent, 0, None)?;
    assert!(store.warp(&destination.id).is_err());
    assert!(store.thread(&child)?.warp.is_none());
    Ok(())
}

#[test]
fn a_warp_survives_other_placements_and_failed_membership_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, root.path())?;
    let second = create(&mut store, root.path())?;
    let source = store.create_warp("Source")?;
    let destination = store.create_warp("Destination")?;
    for id in [&first, &second] {
        store.assign_warp(id, Some(&source.id))?;
    }
    store.patch(json!({"id":second,"placement":"backlog"}))?;
    store.assign_warp(&first, Some(&destination.id))?;
    assert!(store.warp(&source.id).is_ok());
    store.conn.execute_batch("CREATE TRIGGER reject_warp_delete BEFORE DELETE ON warps BEGIN SELECT RAISE(ABORT, 'blocked deletion'); END;")?;
    let before = store.threads()?;
    assert!(store.assign_warp(&second, Some(&destination.id)).is_err());
    assert_eq!(
        serde_json::to_value(store.threads()?)?,
        serde_json::to_value(before)?
    );
    assert!(store.warp(&source.id).is_ok());
    store
        .conn
        .execute_batch("DROP TRIGGER reject_warp_delete;")?;
    store.assign_warp(&second, Some(&destination.id))?;
    assert!(store.warp(&source.id).is_err());
    Ok(())
}

#[test]
fn moving_a_warp_past_a_loose_child_needs_a_root_anchor() -> Result<()> {
    use crate::warps::WarpAnchor;

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let b = store.create_warp("B")?;
    let a = store.create_warp("A")?;
    let mut rows = Vec::new();
    for title in ["child", "B", "A", "P"] {
        let id = create(&mut store, root.path())?;
        let mut row = store.thread(&id)?;
        row.title = title.into();
        row.position = rows.len() as i64;
        rows.push(row);
    }
    rows[0].parent = Some(rows[3].id.clone());
    rows[1].warp = Some(b.id.clone());
    rows[2].warp = Some(a.id);
    // Dropping B below A means inserting it before the loose family P.
    for (anchor, expected) in [
        (WarpAnchor::Member, ["P", "child", "A", "B"]),
        (WarpAnchor::Root, ["A", "B", "P", "child"]),
    ] {
        for row in &rows {
            store.save_thread(row)?;
        }
        store.reorder_warp_at(&b.id, Placement::Active, Some(&rows[3].id), anchor)?;
        let saved = store.threads()?;
        assert_eq!(
            saved.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
            expected
        );
    }
    Ok(())
}

#[test]
fn warp_drop_uses_the_displayed_roots_even_when_a_replica_child_arrived_first() -> Result<()> {
    use crate::warps::WarpAnchor;

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = store.create_warp("A")?;
    let b = store.create_warp("B")?;
    let c = store.create_warp("C")?;
    for (position, (title, warp)) in [("child", &b), ("C", &c), ("B", &b), ("A", &a)]
        .into_iter()
        .enumerate()
    {
        let id = create(&mut store, root.path())?;
        let mut thread = store.thread(&id)?;
        thread.title = title.into();
        thread.warp = Some(warp.id.clone());
        thread.position = position as i64;
        store.save_thread(&thread)?;
    }
    let mut threads = store.threads()?;
    let target = threads[2].id.clone();
    threads[0].parent = Some(target.clone());
    store.save_thread(&threads[0])?;
    store.reorder_warp_at(&a.id, Placement::Active, Some(&target), WarpAnchor::Root)?;
    let rows = store.threads()?;
    assert_eq!(
        rows.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
        ["C", "A", "B", "child"]
    );
    assert!(
        store
            .reorder_warp_at(&a.id, Placement::Active, Some(&target), WarpAnchor::Root)?
            .is_empty()
    );

    // A root that still names a parent in another warp is an exact drop target.
    // Keep the link, but don't pull it back across the inserted warp.
    let mut separate = store.thread(&target)?;
    separate.parent = Some(threads[1].id.clone());
    store.save_thread(&separate)?;
    store.reorder_warp_at(&a.id, Placement::Active, None, WarpAnchor::Root)?;
    store.reorder_warp_at(&a.id, Placement::Active, Some(&target), WarpAnchor::Root)?;
    let rows = store.threads()?;
    assert_eq!(
        rows.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
        ["C", "A", "B", "child"]
    );
    assert_eq!(rows[2].parent, separate.parent);

    // A finished child of an active thread does not anchor its warp in Backlog.
    let parent = create(&mut store, root.path())?;
    let mut active = store.thread(&parent)?;
    active.warp = Some(b.id.clone());
    store.save_thread(&active)?;
    threads[0].parent = Some(parent);
    threads[0].delegation = Some(Delegation::Finished);
    threads[1].warp = None;
    for thread in &mut threads {
        thread.placement = Placement::Backlog;
        store.save_thread(thread)?;
    }
    store.reorder_warp_at(&a.id, Placement::Backlog, Some(&target), WarpAnchor::Root)?;
    let rows = store.threads()?;
    let shown: Vec<_> = rows
        .iter()
        .filter(|t| t.placement == Placement::Backlog && t.parent.is_none())
        .map(|t| t.title.as_str())
        .collect();
    assert_eq!(shown, ["C", "A", "B"]);
    Ok(())
}

#[test]
fn moving_another_warp_keeps_reviewer_and_delegated_siblings_in_order() -> Result<()> {
    use crate::{model::Role, warps::WarpAnchor};

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let family = store.create_warp("Family")?;
    let moving = store.create_warp("Moving")?;
    for _ in 0..4 {
        create(&mut store, root.path())?;
    }
    let mut rows = store.threads()?;
    let author = rows[2].id.clone();
    rows[0].role = Some(Role::Reviewer {
        author: author.clone(),
    });
    rows[1].parent = Some(author.clone());
    for (row, (title, warp)) in rows.iter_mut().zip([
        ("reviewer", &family),
        ("child", &family),
        ("author", &family),
        ("moving", &moving),
    ]) {
        row.title = title.into();
        row.warp = Some(warp.id.clone());
        store.save_thread(row)?;
    }
    store.reorder_warp_at(
        &moving.id,
        Placement::Active,
        Some(&author),
        WarpAnchor::Root,
    )?;
    let mut rows = store.threads()?;
    assert_eq!(
        rows.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
        ["moving", "author", "reviewer", "child"]
    );
    // The reviewer is also the author's parent. As on desktop, break the
    // cycle by ignoring the reviewer link, not the delegation.
    rows[1].parent = Some(rows[2].id.clone());
    store.save_thread(&rows[1])?;
    store.reorder_warp_at(&moving.id, Placement::Active, None, WarpAnchor::Root)?;
    let rows = store.threads()?;
    assert_eq!(
        rows.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
        ["reviewer", "author", "child", "moving"]
    );
    Ok(())
}

#[test]
fn dragging_a_warp_preserves_families_membership_and_other_placements() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let ids = (0..8)
        .map(|_| create(&mut store, root.path()))
        .collect::<Result<Vec<_>>>()?;
    let moving = store.create_warp("Moving")?;
    let other = store.create_warp("Other")?;
    for index in [0, 2, 3, 7] {
        store.assign_warp(&ids[index], Some(&moving.id))?;
    }
    for index in [4, 5] {
        store.assign_warp(&ids[index], Some(&other.id))?;
    }
    store.delegate(&ids[3], &ids[0])?;
    store.patch(json!({"id":ids[7],"placement":"backlog"}))?;
    let backlog = store.thread(&ids[7])?;
    store.reorder_warp(&moving.id, Placement::Active, None)?;
    let active = |store: &Store| -> Result<Vec<String>> {
        Ok(store
            .threads()?
            .into_iter()
            .filter(|thread| thread.placement == Placement::Active)
            .map(|thread| thread.id)
            .collect())
    };
    assert_eq!(
        active(&store)?,
        [1, 4, 5, 6, 0, 3, 2].map(|index| ids[index].clone())
    );
    store.reorder_warp(&moving.id, Placement::Active, Some(&ids[5]))?;
    assert_eq!(
        active(&store)?,
        [1, 0, 3, 2, 4, 5, 6].map(|index| ids[index].clone())
    );
    assert_eq!(store.thread(&ids[7])?.position, backlog.position);
    assert_eq!(
        store.thread(&ids[3])?.parent.as_deref(),
        Some(ids[0].as_str())
    );
    for index in [0, 2, 3, 7] {
        assert_eq!(
            store.thread(&ids[index])?.warp.as_deref(),
            Some(moving.id.as_str())
        );
    }
    let before = active(&store)?;
    assert!(
        store
            .reorder_warp(&moving.id, Placement::Active, Some(&ids[0]))
            .is_err()
    );
    assert!(
        store
            .reorder_warp(&moving.id, Placement::Active, Some(&ids[7]))
            .is_err()
    );
    assert!(
        store
            .reorder_warp("missing", Placement::Active, None)
            .is_err()
    );
    assert_eq!(active(&store)?, before);
    Ok(())
}

#[test]
fn assigning_a_warp_first_raises_it_and_returns_every_moved_family_member() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let ids = (0..5)
        .map(|_| create(&mut store, root.path()))
        .collect::<Result<Vec<_>>>()?;
    let staff = store.create_warp("Staff")?;
    let other = store.create_warp("Other")?;
    store.assign_warp(&ids[0], Some(&other.id))?;
    store.assign_warp(&ids[1], Some(&other.id))?;
    let old = store.create_warp("Old")?;
    store.assign_warp(&ids[3], Some(&old.id))?;
    store.assign_warp(&ids[4], Some(&old.id))?;
    store.delegate(&ids[4], &ids[3])?;
    let mut archived = store.thread(&ids[4])?;
    archived.delegation = Some(Delegation::Finished);
    archived.placement = Placement::Retired;
    store.save_thread(&archived)?;
    let changed = store.assign_warp_first(&ids[3], &staff.id)?;
    let active = |store: &Store| -> Result<Vec<String>> {
        Ok(store
            .threads()?
            .into_iter()
            .filter(|thread| thread.placement == Placement::Active)
            .map(|thread| thread.id)
            .collect())
    };
    assert_eq!(
        active(&store)?,
        [3, 0, 1, 2].map(|index| ids[index].clone())
    );
    let child = changed
        .iter()
        .find(|thread| thread.id == ids[4])
        .expect("the retired child's new warp is returned");
    assert_eq!(child.warp.as_deref(), Some(staff.id.as_str()));
    for thread in &changed {
        assert_eq!(thread.warp, store.thread(&thread.id)?.warp);
        assert_eq!(thread.position, store.thread(&thread.id)?.position);
    }
    store.assign_warp_first(&ids[3], &staff.id)?;
    assert_eq!(
        active(&store)?,
        [3, 0, 1, 2].map(|index| ids[index].clone())
    );
    let independent = create(&mut store, root.path())?;
    store.patch(json!({"id":independent,"placement":"retired"}))?;
    let retired = |store: &Store| -> Result<Vec<String>> {
        Ok(store
            .threads()?
            .into_iter()
            .filter(|thread| thread.placement == Placement::Retired)
            .map(|thread| thread.id)
            .collect())
    };
    assert_eq!(retired(&store)?, [ids[4].clone(), independent.clone()]);
    let archive = store.create_warp("Archive")?;
    let changed = store.assign_warp_first(&independent, &archive.id)?;
    assert_eq!(retired(&store)?, [independent.clone(), ids[4].clone()]);
    assert!(changed.iter().any(|thread| thread.id == independent));
    let lonely = tempfile::tempdir()?;
    let mut alone = Store::open(lonely.path())?;
    let only = create(&mut alone, lonely.path())?;
    let warp = alone.create_warp("Staff")?;
    let changed = alone.assign_warp_first(&only, &warp.id)?;
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].warp.as_deref(), Some(warp.id.as_str()));
    Ok(())
}

#[test]
fn plans_preserve_tasks_reject_stale_edits_and_build_only_reviewed_idle_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let input = json!({"name":"Retry policy", "overview":"Bound retries", "plan":"# Retry policy\n\nRetry twice.", "todos":[{"id":"retry","content":"Bound retries"}]});
    let plan = store.create_plan(&owner, input.clone())?;
    let id = plan["id"].as_str().unwrap();
    assert_eq!(store.thread(&owner)?.document, format!("artifact:{id}"));
    assert_eq!(plan["todos"][0]["status"], "pending");
    assert!(store.queued(Some(&owner))?.is_empty());
    assert!(store.plan_build_prompt(&other, id, 1).is_err());
    assert!(
        store
            .update_plan(&other, json!({"id":id,"revision":1,"plan":"Other owner"}))
            .is_err()
    );
    let revised = store.update_plan(
        &owner,
        json!({"id":id,"revision":1,"plan":"# Retry policy\n\nRetry three times."}),
    )?;
    assert_eq!(revised["todos"], plan["todos"]);
    assert!(
        store
            .update_plan(&owner, json!({"id":id,"revision":1,"name":"Stale"}))
            .is_err()
    );
    assert!(store.plan_build_prompt(&owner, id, 1).is_err());
    let prompt = store.plan_build_prompt(&owner, id, 2)?;
    assert!(prompt.contains("Retry three times."));
    assert!(prompt.contains(id));
    assert!(prompt.contains("Bound retries"));
    assert!(prompt.contains("\n\nTasks:\n\n```json\n[\n"));
    assert!(prompt.ends_with("\n```"));
    assert!(store.update_plan(&owner, json!({"id":id,"revision":2,"todos":[{"id":"x","content":"X"},{"id":"x","content":"Y"}]})).is_err());
    assert!(
        store
            .update_plan(
                &owner,
                json!({"id":id,"revision":2,"todos":[{"id":"x","content":"X","status":"made_up"}]})
            )
            .is_err()
    );
    store.update_plan(&owner, json!({"id":id,"revision":2,"todos":[{"id":"retry","content":"Bound retries","status":"completed"}]}))?;
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(
        store.reviewed_plan(&owner, id, 3)?["todos"][0]["status"],
        "completed"
    );
    store.event(&json!({"kind":"status","threadId":owner,"status":"running"}))?;
    assert!(store.plan_build_prompt(&owner, id, 3).is_err());
    store.event(&json!({"kind":"status","threadId":owner,"status":"idle"}))?;
    store.enqueue(&owner, "Another request".to_owned(), Vec::new(), Vec::new())?;
    assert!(store.plan_build_prompt(&owner, id, 3).is_err());
    assert_eq!(store.revisions(&owner, id)?.len(), 3);
    Ok(())
}

#[test]
fn plan_build_prompt_fences_task_json_and_escapes_embedded_backticks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let plan = store.create_plan(
        &owner,
        json!({
            "name": "Fence check",
            "overview": "Verify fenced JSON",
            "plan": "# Fence check\n\nBody.",
            "todos": [
                { "id": "fence", "content": "Wrap ```json blocks safely" }
            ]
        }),
    )?;
    let id = plan["id"].as_str().unwrap();
    let prompt = store.plan_build_prompt(&owner, id, 1)?;
    let (_, tasks_section) = prompt
        .rsplit_once("\n\nTasks:\n\n")
        .context("missing Tasks section")?;
    let body = tasks_section
        .strip_prefix("````json\n")
        .and_then(|rest| rest.strip_suffix("\n````"))
        .context("expected 4-backtick json fence around task containing triple backticks")?;
    let parsed: Value = serde_json::from_str(body)?;
    assert_eq!(parsed[0]["id"], "fence");
    assert_eq!(parsed[0]["content"], "Wrap ```json blocks safely");
    assert_eq!(parsed[0]["status"], "pending");
    Ok(())
}

#[test]
fn plans_complete_reopen_trash_and_restore_only_owned_reviewed_records() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let plan = store.create_plan(&owner,json!({"name":"Plan lifecycle","overview":"Manage plans","plan":"# Plan","todos":[{"id":"work","content":"Do the work"},{"id":"skip","content":"Not needed","status":"cancelled"}]}))?;
    let id = plan["id"].as_str().unwrap();
    assert_eq!(plan["state"], "active");
    let completed = store.update_plan(&owner, json!({"id":id,"revision":1,"state":"completed"}))?;
    assert_eq!(completed["state"], "completed");
    assert_eq!(completed["todos"][0]["status"], "completed");
    assert_eq!(completed["todos"][1]["status"], "cancelled");
    assert!(store.plan_build_prompt(&owner, id, 2).is_err());
    assert!(
        store
            .update_plan(&owner, json!({"id":id,"revision":2,"name":"Overwritten"}))
            .is_err()
    );
    let reopened = store.update_plan(&owner, json!({"id":id,"revision":2,"state":"active"}))?;
    assert_eq!(reopened["todos"], completed["todos"]);
    assert!(store.plan_build_prompt(&owner, id, 3).is_ok());
    assert!(store.set_plan_trashed(&other, id, 3, true).is_err());
    assert!(store.set_plan_trashed(&owner, id, 2, true).is_err());
    store.event(&json!({"kind":"status","threadId":owner,"status":"running"}))?;
    assert!(store.set_plan_trashed(&owner, id, 3, true).is_err());
    store.event(&json!({"kind":"status","threadId":owner,"status":"idle"}))?;
    let trashed = store.set_plan_trashed(&owner, id, 3, true)?;
    assert_eq!(store.thread(&owner)?.document, "");
    assert_eq!(trashed["trashed"], true);
    assert_eq!(trashed["text"], reopened["text"]);
    assert_eq!(trashed["todos"], reopened["todos"]);
    assert_eq!(
        store.details(&owner)?["artifacts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(store.revisions(&owner, id)?.len(), 4);
    assert!(store.plan_build_prompt(&owner, id, 4).is_err());
    assert!(
        store
            .update_plan(&owner, json!({"id":id,"revision":4,"name":"Overwritten"}))
            .is_err()
    );
    assert!(store.set_plan_trashed(&other, id, 4, false).is_err());
    assert!(store.set_plan_trashed(&owner, id, 3, false).is_err());
    let restored = store.set_plan_trashed(&owner, id, 4, false)?;
    assert_eq!(restored["trashed"], false);
    assert_eq!(restored["text"], reopened["text"]);
    assert_eq!(restored["todos"], reopened["todos"]);
    assert_eq!(store.revisions(&owner, id)?.len(), 5);
    assert!(store.plan_build_prompt(&owner, id, 5).is_ok());
    store.update_plan(&owner, json!({"id":id,"revision":5,"state":"completed"}))?;
    let trashed = store.set_plan_trashed(&owner, id, 6, true)?;
    assert_eq!(trashed["state"], "completed");
    let restored = store.set_plan_trashed(&owner, id, 7, false)?;
    assert_eq!(restored["state"], "completed");
    assert_eq!(restored["todos"], completed["todos"]);
    Ok(())
}

#[test]
fn artifact_revisions_conflict_and_enforce_ownership() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path())?;
    let b = create(&mut store, root.path())?;
    let mut plan = store.update_artifact(&a, &artifact())?;
    assert!(store.update_artifact(&b, &plan).is_err());
    plan["text"] = json!("# Expanded plan\n\n- [x] Fix it\n- [ ] Polish");
    let revised = store.update_artifact(&a, &plan)?;
    assert_eq!(revised["revision"], 2);
    assert!(store.update_artifact(&a, &plan).is_err());
    assert_eq!(store.revisions(&a, plan["id"].as_str().unwrap())?.len(), 2);
    Ok(())
}

#[test]
fn pr_ownership_and_activity_do_not_double_count_merges() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path())?;
    let b = create(&mut store, root.path())?;
    let url = "https://github.com/river-pilot/repo/pull/42";
    let pr = json!({"id":url,"url":url,"title":"Fix","mergedAt":store.now()?,"state":"MERGED"});
    store.save_pr(&a, pr.clone())?;
    let checked = store.details(&a)?["prs"][0]["lastCheckedAt"].clone();
    store.pr_error(&a, url, "GitHub rate limit")?;
    let stale = store.details(&a)?["prs"][0].clone();
    assert_eq!(stale["state"], "MERGED");
    assert_eq!(stale["lastCheckedAt"], checked);
    assert_eq!(stale["error"], "GitHub rate limit");
    assert!(stale["retryAt"].as_str().unwrap() > store.now()?.as_str());
    store.save_pr(&a, pr.clone())?;
    assert!(store.details(&a)?["prs"][0]["error"].is_null());
    assert!(store.details(&a)?["prs"][0]["retryAt"].is_null());
    assert!(store.save_pr(&b, pr).is_err());
    let mut result = store.record_milestone(&a, &milestone(url))?;
    result["title"] = json!("Fixed the scheduler");
    store.record_milestone(&a, &result)?;
    store.patch(json!({"id":a,"placement":"retired"}))?;
    let report = store.activity("2000-01-01T00:00:00Z", "2100-01-01T00:00:00Z")?;
    assert_eq!(report["outcomes"].as_array().unwrap().len(), 1);
    assert_eq!(report["merges"].as_array().unwrap().len(), 0);
    assert!(store.activity("garbage", "tomorrow").is_err());
    Ok(())
}

#[test]
fn work_log_uses_completion_dates_and_one_entry_per_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let mut result = store.record_milestone(&id, &milestone("tests/retry.rs"))?;
    date_result(&store, &result, "2026-09-20T12:00:00Z")?;
    result["state"] = json!("planned");
    result = store.record_milestone(&id, &result)?;
    date_result(&store, &result, "2026-09-21T12:00:00Z")?;
    let reopened = store.activity("2026-09-20T12:00:00Z", "2026-09-21T00:00:00Z")?;
    assert_eq!(reopened["outcomes"][0]["currentState"], "planned");
    assert_eq!(reopened["planned"][0]["id"], result["id"]);
    result["state"] = json!("completed");
    result = store.record_milestone(&id, &result)?;
    date_result(&store, &result, "2026-09-26T12:00:00Z")?;
    result["title"] = json!("Retry safely after worker replacement");
    store.record_milestone(&id, &result)?;
    let report = store.activity("2026-09-20T00:00:00Z", "2026-09-27T00:00:00Z")?;
    assert_eq!(report["outcomes"].as_array().unwrap().len(), 1);
    assert_eq!(report["outcomes"][0]["title"], result["title"]);
    assert_eq!(report["outcomes"][0]["occurredAt"], "2026-09-26T12:00:00Z");
    assert!(report["planned"].as_array().unwrap().is_empty());
    let before = store.activity("2026-09-19T00:00:00Z", "2026-09-20T12:00:00Z")?;
    assert!(before["outcomes"].as_array().unwrap().is_empty());
    let first = store.activity("2026-09-20T12:00:00Z", "2026-09-21T00:00:00Z")?;
    assert_eq!(
        first["outcomes"][0]["title"],
        milestone("tests/retry.rs")["title"]
    );
    Ok(())
}

#[test]
fn work_log_keeps_merges_cited_only_by_abandoned_work_and_excludes_retired_plans() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let retired = create(&mut store, root.path())?;
    let url = "https://github.com/river-pilot/repo/pull/17";
    store.save_pr(&owner, json!({"id":url,"url":url,"title":"Retry limits","mergedAt":"2026-09-25T12:00:00Z","state":"MERGED"}))?;
    let mut abandoned = milestone(url);
    abandoned["state"] = json!("abandoned");
    let abandoned = store.record_milestone(&owner, &abandoned)?;
    date_result(&store, &abandoned, "2026-09-25T12:00:00Z")?;
    let planned = json!({"title":"Triage worker replacement","kind":"triage","state":"planned","evidence":[],"revision":0});
    store.record_milestone(&owner, &planned)?;
    store.record_milestone(&retired, &planned)?;
    let completed = store.record_milestone(&retired, &milestone("triage.md"))?;
    date_result(&store, &completed, "2026-09-25T12:00:00Z")?;
    store.patch(json!({"id":retired,"placement":"retired"}))?;
    let report = store.activity("2026-09-25T00:00:00Z", "2026-09-26T00:00:00Z")?;
    assert_eq!(report["merges"].as_array().unwrap().len(), 1);
    assert_eq!(report["planned"].as_array().unwrap().len(), 1);
    assert_eq!(report["planned"][0]["threadId"], owner);
    assert!(
        report["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|outcome| outcome["id"] == completed["id"])
    );
    Ok(())
}

fn date_result(store: &Store, result: &Value, at: &str) -> Result<()> {
    store.conn.execute(
        "UPDATE milestones SET body=json_set(body,'$.occurredAt',?2,'$.at',?2) WHERE id=?1",
        rusqlite::params![result["id"].as_str(), at],
    )?;
    store.conn.execute("UPDATE milestone_revisions SET body=json_set(body,'$.occurredAt',?2,'$.at',?2) WHERE id=?1 AND revision=?3", rusqlite::params![result["id"].as_str(), at, result["revision"].as_i64()])?;
    Ok(())
}

#[tokio::test]
async fn failed_worktree_setup_blocks_delivery_until_explicit_rebinding() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let request = store.enqueue(&id, "Edit the isolated checkout".into(), vec![], vec![])?;
    store
        .claim_queued(&id, Some(&request.id))?
        .context("claim request")?;
    store.set_setup(
        &id,
        Some(Setup {
            state: SetupState::Preparing,
            detail: "Creating worktree".into(),
            reason: None,
        }),
    )?;
    let mut reads = 0;
    let wait = crate::config::WorktreeTimeout::default().setup_wait();
    let result = crate::action::await_workspace(wait, || {
        reads += 1;
        if reads == 2 {
            store.set_setup(
                &id,
                Some(Setup {
                    state: SetupState::Failed,
                    detail: "Git fetch failed".into(),
                    reason: None,
                }),
            )?;
        }
        store.thread(&id)
    })
    .await;
    assert!(result.unwrap_err().to_string().contains("Git fetch failed"));
    assert_eq!(reads, 2);
    store.release_queued(&id, &request.id)?;
    assert!(store.history(&id)?.active.is_empty());
    assert!(store.thread(&id)?.queue_paused);
    assert!(store.claim_queued(&id, None)?.is_none());
    assert_eq!(store.queued(Some(&id))?[0].id, request.id);
    assert!(
        crate::action::await_workspace(wait, || store.thread(&id))
            .await
            .is_err()
    );
    store.bind(
        &id,
        Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let ready = crate::action::await_workspace(wait, || store.thread(&id)).await?;
    assert!(ready.setup.is_none());
    assert!(ready.queue_paused);
    assert_eq!(store.queued(Some(&id))?[0].id, request.id);
    Ok(())
}

#[test]
fn archive_restore_rebases_items_and_request_boundaries_before_new_replies() -> Result<()> {
    let source = tempfile::tempdir()?;
    let mut store = Store::open(source.path())?;
    let id = create(&mut store, source.path())?;
    for index in 0..100 {
        store.event(&json!({"threadId":id,"kind":"item","item":{
            "id":format!("old-{index}"),"threadId":id,"kind":"assistant",
            "text":format!("Historical reply {index}"),"state":"complete"
        }}))?;
    }
    let active = store.enqueue(&id, "Pending historical request".into(), vec![], vec![])?;
    store.event(&json!({"threadId":id,"kind":"item","item":crate::action::user_item(&active, store.now()?)}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":{
        "id":active.id,"type":"message","role":"user","content":[{"type":"input_text","text":"Pending historical request"}]
    }}))?;
    let anchor = json!({"id":"old-10","offset":-8.5});
    store.patch(json!({"id":id,"scroll":450,"scrollAnchor":anchor}))?;
    store.archive_thread(&id)?;
    for existing_events in [0, 200] {
        let target = tempfile::tempdir()?;
        let mut restored = Store::open(target.path())?;
        let caller = create(&mut restored, target.path())?;
        for index in 0..existing_events {
            restored.event(&json!({"threadId":caller,"kind":"item","item":{
                "id":format!("other-{index}"),"threadId":caller,"kind":"assistant",
                "text":"Unrelated history","state":"complete"
            }}))?;
        }
        restored.restore_archive(&store.archive_dir(&id))?;
        assert_eq!(
            serde_json::to_value(restored.thread(&id)?.scroll_anchor)?,
            anchor
        );
        let boundary: i64 = restored.conn.query_row(
            "SELECT json_extract(body,'$.startedSeq') FROM requests WHERE id=?1",
            [&active.id],
            |row| row.get(0),
        )?;
        let restored_user: i64 = restored.conn.query_row(
            "SELECT seq FROM items WHERE thread_id=?1 AND id=?2",
            rusqlite::params![id, active.id],
            |row| row.get(0),
        )?;
        assert_eq!(boundary, restored_user);
        assert!(boundary > existing_events);
        let (request, _) = restored.enqueue_request(
            &id,
            "New delegated request".into(),
            vec![],
            vec![],
            crate::delegation::Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )?;
        restored.event(&json!({"threadId":id,"kind":"modelItem","item":{
            "id":request.id,"type":"message","role":"user","content":[{"type":"input_text","text":"New delegated request"}]
        }}))?;
        restored.event(&json!({"threadId":id,"kind":"item","item":{
            "id":"new-reply","threadId":id,"kind":"assistant","text":"Current result","state":"complete"
        }}))?;
        let items: Vec<Value> = restored.snapshot()?["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["threadId"] == id)
            .cloned()
            .collect();
        assert_eq!(items.last().unwrap()["id"], "new-reply");
        assert_eq!(items[0]["id"], "old-0");
        assert_eq!(items[99]["id"], "old-99");
        restored.complete_requests(&id, Status::Idle, None)?;
        let result: String = restored.conn.query_row(
            "SELECT json_extract(body,'$.text') FROM peer_inbox WHERE recipient=?1 AND json_extract(body,'$.requestId')=?2",
            rusqlite::params![caller, request.id], |row| row.get(0)
        )?;
        assert_eq!(result, "Current result");
        restored.archive_thread(&id)?;
        let roundtrip = tempfile::tempdir()?;
        let mut again = Store::open(roundtrip.path())?;
        again.restore_archive(&restored.archive_dir(&id))?;
        assert_eq!(
            again.snapshot()?["items"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["id"],
            "new-reply"
        );
    }
    Ok(())
}

#[test]
fn archive_restores_revisions_and_history_without_workspace() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let restored = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace.path())?;
    let mut plan = store.update_artifact(&id, &artifact())?;
    plan["text"] = json!("# Revised");
    store.update_artifact(&id, &plan)?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"call","threadId":id,"kind":"tool","text":"ls\npartial","state":"running"}}))?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"call","threadId":id,"kind":"tool","text":"ls\nREADME.md","state":"complete"}}))?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"message","threadId":id,"kind":"assistant","text":"Investigation finished","state":"complete"}}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":{"type":"message","role":"user","content":[{"type":"input_text","text":"look around"}]}}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Investigation finished"}]}}))?;
    store.record_milestone(&id, &milestone("item:message"))?;
    let export = store.export_thread(&id)?;
    let directory = std::path::PathBuf::from(export["directory"].as_str().unwrap());
    assert_eq!(directory, data.path().join("archive").join(&id));
    assert!(
        !directory.join("events.jsonl").exists(),
        "the archive holds knowledge, not the event log"
    );
    let transcript = fs_err::read_to_string(directory.join("transcript.jsonl"))?;
    assert_eq!(transcript.lines().count(), 2, "one line per final item");
    assert!(
        !transcript.contains("partial"),
        "streaming snapshots are not archived"
    );
    let history = fs_err::read_to_string(directory.join("history.jsonl"))?;
    assert_eq!(history.lines().count(), 2, "one line per model item");
    let manifest: Value =
        serde_json::from_str(&fs_err::read_to_string(directory.join("manifest.json"))?)?;
    assert_eq!(manifest["schemaVersion"], 4);
    drop(workspace);
    let mut restored = Store::open(restored.path())?;
    restored.restore_archive(&directory)?;
    assert_eq!(
        restored.revisions(&id, plan["id"].as_str().unwrap())?.len(),
        2
    );
    let items = restored.snapshot()?["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 2);
    assert_eq!(items[0]["text"], "ls\nREADME.md");
    assert_eq!(items[1]["text"], "Investigation finished");
    let history = restored.history(&id)?;
    assert_eq!(
        history.active.len(),
        2,
        "the next turn continues from the archived model history"
    );
    assert_eq!(
        history.originals, history.active,
        "later compactions start from the restored history"
    );
    assert!(restored.restore_archive(&directory).is_err());
    assert!(restored.export_thread(&id).is_ok());
    Ok(())
}

#[test]
fn archives_keep_hosted_records_out_of_the_legacy_history() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let restored = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace.path())?;
    let question = json!({"type":"message","role":"user","content":[{"type":"input_text","text":"latest rust?"}]});
    let search = json!({"type":"anthropic_block","id":"msg_1:0","block":{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust"}}});
    let answer = json!({"type":"message","role":"assistant","id":"msg_1:1","content":[{"type":"output_text","text":"1.99.1"}]});
    store.event(&json!({"threadId":id,"kind":"modelItem","item":question}))?;
    store.event(&json!({"threadId":id,"kind":crate::agent::HOSTED_ITEM,"item":search}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":answer}))?;
    let export = store.export_thread(&id)?;
    let directory = std::path::PathBuf::from(export["directory"].as_str().unwrap());
    let manifest: Value =
        serde_json::from_str(&fs_err::read_to_string(directory.join("manifest.json"))?)?;
    assert_eq!(
        manifest["history"],
        json!([question, answer]),
        "a build that predates hosted records restores `history` as it is"
    );
    assert_eq!(manifest["fullHistory"], json!([question, search, answer]));

    let mut restored = Store::open(restored.path())?;
    restored.restore_archive(&directory)?;
    let active = serde_json::to_value(restored.history(&id)?.active)?;
    assert_eq!(active, json!([question, search, answer]));
    let kinds: Vec<Value> = crate::store::rows(
        &restored.conn,
        "SELECT json_quote(json_extract(body,'$.kind')) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('modelItem','hostedItem') ORDER BY seq",
        [&id],
    )?;
    assert_eq!(
        kinds,
        [json!("modelItem"), json!("hostedItem"), json!("modelItem")],
        "a restored hosted record stays hidden from released readers"
    );
    Ok(())
}

#[test]
fn the_archive_sweep_rewrites_only_threads_that_changed() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let first = create(&mut store, workspace.path())?;
    let second = create(&mut store, workspace.path())?;
    let mut written = store.archive_changed()?;
    written.sort();
    let mut both = vec![first.clone(), second.clone()];
    both.sort();
    assert_eq!(written, both);
    assert!(store.archive_changed()?.is_empty(), "nothing changed");
    store.journal(&first, "note", "hello", json!({}))?;
    assert_eq!(store.archive_changed()?, vec![first.clone()]);
    let manifest: Value = serde_json::from_str(&fs_err::read_to_string(
        data.path()
            .join("archive")
            .join(&first)
            .join("manifest.json"),
    )?)?;
    assert!(
        manifest["details"]["journal"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["text"] == "hello")
    );
    Ok(())
}

#[test]
fn the_badge_counts_unread_threads_without_reading_every_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<5000)
        INSERT INTO threads(id,body) SELECT 'bulk-'||x,json_object('id','bulk-'||x,'placement',iif(x%2,'retired','active'),'unread',json(iif(x%2,'true','false')),'instructions',?1) FROM n",
        [&"x".repeat(512)],
    )?;
    let id = create(&mut store, root.path())?;
    store.set_unread(&id, true)?;
    let steps = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = steps.clone();
    store.conn.progress_handler(
        100,
        Some(move || {
            counted.fetch_add(100, Ordering::Relaxed);
            false
        }),
    )?;
    let count = store.unread_count();
    store.conn.progress_handler(0, None::<fn() -> bool>)?;
    assert_eq!(count?, 1, "retired and read threads do not count");
    let steps = steps.load(Ordering::Relaxed);
    assert!(
        steps < 1_000,
        "unread_count ran {steps} VM steps over 5,000 other threads"
    );
    Ok(())
}

#[test]
fn manual_unread_is_idempotent_persistent_and_updates_badge_counts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    store.viewing = Some(id.clone());
    assert!(store.set_unread(&id, true)?.is_some());
    assert!(store.set_unread(&id, true)?.is_none());
    assert_eq!(store.unread_count()?, 1);
    assert!(!store.thread(&other)?.unread);
    store.patch(json!({"id":id,"draft":"Keep this draft"}))?;
    assert!(store.thread(&id)?.unread);
    drop(store);
    let mut reopened = Store::open(root.path())?;
    assert!(reopened.thread(&id)?.unread);
    assert_eq!(reopened.unread_count()?, 1);
    assert!(reopened.set_unread(&id, false)?.is_some());
    assert!(reopened.set_unread(&id, false)?.is_none());
    assert_eq!(reopened.unread_count()?, 0);
    Ok(())
}

#[test]
fn only_explicit_notifications_mark_busy_threads_unread_until_viewed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let status = |status| json!({"threadId":id,"kind":"status","status":status});
    let item = |kind, text, state| {
        json!({"kind":"item","threadId":id,"item":{
            "id":"message","threadId":id,"kind":kind,"text":text,"state":state
        }})
    };
    let request = store.enqueue(&id, "Do work".into(), vec![], vec![])?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":request.id,"role":"user","content":[]}}))?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
    let notification = || {
        json!({"kind":"notification","threadId":id,"inputId":request.id,"item":{
            "id":Uuid::new_v4().to_string(),"threadId":id,"kind":"assistant","state":"complete","text":"Ready for review"
        }})
    };
    for (kind, text) in [
        ("reasoning", "Thinking"),
        ("tool", "Output"),
        ("assistant", " \n"),
    ] {
        store.event(&item(kind, text, "running"))?;
        assert!(!store.thread(&id)?.unread);
    }
    store.event(&json!({"kind":"tools","threadId":id,"running":["call"],"waiting":true}))?;
    store.event(&item(
        "assistant",
        "The command is still running",
        "running",
    ))?;
    assert!(!store.thread(&id)?.unread);
    store.event(&item("assistant", "Work is ready for review", "complete"))?;
    assert!(!store.thread(&id)?.unread);
    store
        .event(&json!({"kind":"reply", "threadId":id, "inputId":request.id, "itemId":"message"}))?;
    assert!(!store.thread(&id)?.unread);
    assert!(!store.user_notified(&id)?);
    store.event(&notification())?;
    assert!(store.thread(&id)?.unread);
    assert!(store.user_notified(&id)?);
    assert_eq!(
        store
            .requests(&id, crate::delegation::RequestState::Active)?
            .len(),
        1
    );
    assert_eq!(store.thread(&id)?.status, Status::Running);
    assert!(store.thread(&id)?.waiting_on_tools);
    assert_eq!(store.unread_count()?, 1);
    store.event(&item(
        "assistant",
        "The command is still running.",
        "complete",
    ))?;
    store.event(&status("running"))?;
    assert!(
        store.thread(&id)?.unread,
        "tool wakes do not mark messages read"
    );
    store.viewing = Some(id.clone());
    store.set_unread(&id, false)?;
    store.event(&notification())?;
    store
        .event(&json!({"kind":"reply", "threadId":id, "inputId":request.id, "itemId":"message"}))?;
    assert!(!store.thread(&id)?.unread);
    store.viewing = None;
    store.event(&status("delegating"))?;
    store.event(&notification())?;
    assert!(store.thread(&id)?.unread);
    assert_eq!(store.thread(&id)?.status, Status::Delegating);
    store.set_unread(&id, false)?;
    store.event(&item("assistant", "Late cleanup", "complete"))?;
    store
        .event(&json!({"kind":"reply", "threadId":id, "inputId":request.id, "itemId":"message"}))?;
    store.event(&status("idle"))?;
    assert!(
        !store.thread(&id)?.unread,
        "late tool completion does not reflag a read notification"
    );
    Ok(())
}

#[test]
fn unread_marks_threads_that_reach_attention_states_out_of_view() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let seen = create(&mut store, root.path())?;
    let unseen = create(&mut store, root.path())?;
    let status = |id: &str, status: &str| json!({"threadId":id,"kind":"status","status":status});
    store.viewing = Some(seen.clone());
    for id in [&seen, &unseen] {
        store.event(&status(id, "running"))?;
    }
    store.event(&status(&seen, "idle"))?;
    store.event(&status(&unseen, "idle"))?;
    assert!(!store.thread(&unseen)?.unread, "idle alone is not a reply");
    store.event(&json!({"kind":"reply", "threadId":seen}))?;
    store.event(&json!({"kind":"reply", "threadId":unseen}))?;
    assert!(!store.thread(&seen)?.unread, "the viewed thread is read");
    assert!(
        !store.thread(&unseen)?.unread,
        "ordinary replies stay quiet"
    );
    assert_eq!(store.unread_count()?, 0);
    store.set_unread(&unseen, true)?;
    store.event(&status(&unseen, "running"))?;
    assert!(
        store.thread(&unseen)?.unread,
        "a new turn preserves unread messages"
    );
    store.event(&status(&unseen, "waiting"))?;
    assert!(store.thread(&unseen)?.unread, "waiting for input counts");
    assert_eq!(store.unread_count()?, 1);

    store.viewing = None;
    store.event(&status(&seen, "running"))?;
    store.event(&status(&seen, "failed"))?;
    assert_eq!(
        store.unread_count()?,
        2,
        "an unfocused window badges the selected thread too"
    );

    assert!(store.set_unread(&unseen, false)?.is_some());
    assert!(store.set_unread(&unseen, false)?.is_none(), "idempotent");
    assert_eq!(store.unread_count()?, 1);
    store.patch(json!({"id": seen, "placement": "retired"}))?;
    assert_eq!(store.unread_count()?, 0, "retired threads do not badge");

    store.event(&status(&unseen, "running"))?;
    drop(store);
    let mut reopened = Store::open(root.path())?;
    assert_eq!(reopened.thread(&unseen)?.status, Status::Disconnected);
    assert!(
        !reopened.thread(&unseen)?.unread,
        "restart preserves read state"
    );
    reopened.event(&status(&unseen, "running"))?;
    reopened.event(&status(&unseen, "disconnected"))?;
    assert!(
        reopened.thread(&unseen)?.unread,
        "runtime disconnection badges"
    );
    Ok(())
}

#[test]
fn threads_in_a_project_match_on_the_primary_checkout() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let inside = Uuid::new_v4().to_string();
    store.create(
        &inside,
        "Inside",
        Workspace {
            cwd: "/work/webapp-feature".into(),
            repository: Some("/work/webapp/.git".into()),
            branch: Some("ada/feature".into()),
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let outside = create(&mut store, root.path())?;
    let project = crate::project::Project {
        root: "/work/webapp".into(),
        name: "webapp".into(),
    };
    assert_eq!(
        crate::project::threads_in(&store, &project)?,
        vec![inside.clone()]
    );
    store.patch(json!({"id": inside, "placement": "retired"}))?;
    assert!(crate::project::threads_in(&store, &project)?.is_empty());
    let plain = crate::project::Project {
        root: root.path().to_string_lossy().into_owned(),
        name: "tmp".into(),
    };
    assert_eq!(crate::project::threads_in(&store, &plain)?, vec![outside]);
    Ok(())
}

#[test]
fn titles_come_from_the_first_line_of_the_first_message() {
    use crate::model::title_from;
    assert_eq!(
        title_from("why does the scheduler retry twice?"),
        "why does the scheduler retry twice?"
    );
    assert_eq!(
        title_from("\n\n  Fix the build.\nMore detail here."),
        "Fix the build"
    );
    let long = title_from(&"word ".repeat(40));
    assert!(long.len() <= 62 && long.ends_with('…'), "{long}");
    assert_eq!(title_from("   "), "New thread");
    // Links read as their labels: a pasted file's path and a thread's ID are noise.
    assert_eq!(
        title_from(
            "[image.png](</Users/v/Library/Application Support/river-pilot/attachments/ab12.png>) \
             is cut off; ask [@Chief of Staff](thread:af83e517-0737)"
        ),
        "image.png is cut off; ask @Chief of Staff"
    );
}

#[test]
fn reopening_finalizes_abandoned_activity_without_a_fake_duration() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"rs_1","threadId":id,"kind":"reasoning","text":"","state":"running","at":"2026-09-25T10:00:00.000Z"
    }}))?;
    store.event(&json!({"threadId":id,"kind":"item","item":{
        "id":"call_1","threadId":id,"kind":"tool","text":"bash {}","state":"running","at":"2026-09-25T10:00:00.000Z"
    }}))?;
    drop(store);
    let store = Store::open(root.path())?;
    let items = store.snapshot()?["items"].clone();
    let reasoning = items
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "rs_1")
        .unwrap();
    assert_eq!(reasoning["state"], "complete");
    assert_eq!(reasoning["doneAt"], reasoning["at"], "no invented duration");
    let tool = items
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "call_1")
        .unwrap();
    assert_eq!(tool["state"], "complete");
    assert_eq!(tool["doneAt"], tool["at"]);
    assert!(tool["tool"].is_null());
    Ok(())
}

#[test]
fn thread_activity_counts_edits_across_turns_and_keeps_workspaces_isolated() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, root.path())?;
    let second = create(&mut store, root.path())?;
    assert!(store.edit_activity(None)?.is_empty());
    for (id, path, added, removed) in [
        (&first, "a.rs", 4, 2),
        (&second, "a.rs", 100, 80),
        (&first, "a.rs", 3, 1),
        (&first, "b.rs", 2, 0),
    ] {
        store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
        store.event(
            &json!({"threadId":id,"kind":"edit","path":path,"added":added,"removed":removed}),
        )?;
        store.event(&json!({"threadId":id,"kind":"status","status":"idle"}))?;
    }
    store.event(&json!({"threadId":first,"kind":"command","text":"git status","exitCode":0}))?;
    let totals = store.snapshot()?["activity"].clone();
    assert_eq!(
        totals[&first],
        json!({"edits":3,"added":9,"removed":3,"files":["a.rs","b.rs"]})
    );
    assert_eq!(totals[&second]["added"], 100);
    assert_eq!(store.edit_activity(Some(&first))?.len(), 1);
    let stats = store.stats(&first)?;
    assert_eq!(stats["edits"], 3);
    assert_eq!(stats["added"], 9);
    assert_eq!(stats["commands"], 1);
    let directory = store.export_thread(&first)?["directory"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.snapshot()?["activity"], totals);
    let restored_root = tempfile::tempdir()?;
    let mut restored = Store::open(restored_root.path())?;
    restored.restore_archive(std::path::Path::new(&directory))?;
    assert_eq!(restored.snapshot()?["activity"][&first], totals[&first]);
    Ok(())
}

#[test]
fn message_timestamps_are_utc_and_survive_archive_updates() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let event = |text: &str| {
        json!({"threadId":id,"kind":"item","item":{
            "id":"message","threadId":id,"kind":"assistant","state":"complete","text":text
        }})
    };
    store.event(&event("First"))?;
    let first = store.snapshot()?["items"][0]["at"].clone();
    assert!(first.as_str().unwrap().ends_with('Z'));
    store.event(&event("Finished"))?;
    assert_eq!(store.snapshot()?["items"][0]["at"], first);
    store.event(&json!({"threadId":id,"kind":"modelItem","item":{"id":"provider-message","type":"message","role":"assistant","content":[]}}))?;
    let directory = store.export_thread(&id)?["directory"]
        .as_str()
        .unwrap()
        .to_owned();
    let restored_root = tempfile::tempdir()?;
    let mut restored = Store::open(restored_root.path())?;
    restored.restore_archive(std::path::Path::new(&directory))?;
    let snapshot = restored.snapshot()?;
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["items"][0]["at"], first);
    assert_eq!(snapshot["items"][0]["text"], "Finished");
    Ok(())
}

#[test]
fn missing_timestamps_are_recovered_from_each_threads_original_events() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, root.path())?;
    let second = create(&mut store, root.path())?;
    for (id, at) in [
        (&first, "2026-09-20T23:00:00.000Z"),
        (&second, "2026-09-21T00:00:00.000Z"),
    ] {
        store.event(&json!({"threadId":id,"kind":"item","item":{"id":"message","threadId":id,"kind":"user","state":"complete","text":"hello"}}))?;
        store.conn.execute(
            "UPDATE events SET at=?2 WHERE thread_id=?1 AND json_extract(body,'$.kind')='item'",
            [id.as_str(), at],
        )?;
    }
    store
        .conn
        .execute("UPDATE items SET body=json_remove(body,'$.at')", [])?;
    store.conn.pragma_update(None, "user_version", 0)?;
    drop(store);
    for _ in 0..2 {
        let store = Store::open(root.path())?;
        let snapshot = store.snapshot()?;
        let items = snapshot["items"].as_array().unwrap();
        assert_eq!(
            items.iter().find(|item| item["threadId"] == first).unwrap()["at"],
            "2026-09-20T23:00:00.000Z"
        );
        assert_eq!(
            items
                .iter()
                .find(|item| item["threadId"] == second)
                .unwrap()["at"],
            "2026-09-21T00:00:00.000Z"
        );
    }
    Ok(())
}

#[test]
fn an_item_keeps_the_timestamps_from_when_it_started_and_first_finished() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let stamped = |state: &str, at: &str, done: Option<&str>| {
        let mut item =
            json!({"id":"rs_1","threadId":id,"kind":"reasoning","text":"","state":state,"at":at});
        if let Some(done) = done {
            item["doneAt"] = json!(done);
        }
        json!({"threadId":id,"kind":"item","item":item})
    };
    store.event(&stamped("running", "2026-09-25T10:00:00.000Z", None))?;
    store.event(&stamped("running", "2026-09-25T10:00:01.000Z", None))?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"later_reply","threadId":id,"kind":"assistant","text":"Reply after reasoning began","state":"complete"}}))?;
    store.event(&stamped(
        "complete",
        "2026-09-25T10:00:02.000Z",
        Some("2026-09-25T10:00:03.000Z"),
    ))?;
    store.event(&stamped(
        "complete",
        "2026-09-25T10:00:09.000Z",
        Some("2026-09-25T10:00:09.000Z"),
    ))?;
    let items = store.snapshot()?["items"].clone();
    let item = items
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "rs_1")
        .unwrap();
    assert_eq!(
        items[0]["id"], "rs_1",
        "late updates retain the live transcript order"
    );
    assert_eq!(items[1]["id"], "later_reply");
    assert_eq!(item["at"], "2026-09-25T10:00:00.000Z");
    assert_eq!(item["doneAt"], "2026-09-25T10:00:03.000Z");
    Ok(())
}

#[test]
fn queued_messages_stay_out_of_history_and_are_accepted_atomically() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let a = store.enqueue(&id, "first".into(), Vec::new(), Vec::new())?;
    let b = store.enqueue(&id, "second".into(), Vec::new(), Vec::new())?;
    assert!(store.history(&id)?.active.is_empty());
    assert!(store.snapshot()?["items"].as_array().unwrap().is_empty());
    assert!(
        store
            .edit_queued(&other, &a.id, Some("wrong owner".into()), None, false)
            .is_err()
    );
    assert!(store.delete_queued(&other, &a.id).is_err());
    store.edit_queued(&id, &a.id, None, None, true)?;
    assert!(store.claim_queued(&id, None)?.is_none());
    store.edit_queued(&id, &a.id, Some("edited first".into()), None, false)?;
    let mut status = serde_json::to_value(crate::model::RuntimeEvent::Status {
        status: crate::model::Status::Running,
        turn: true,
        failed_on: None,
    })?;
    status["threadId"] = json!(id);
    store.event(&status)?;
    assert!(store.thread(&id)?.active_turn);

    assert!(store.claim_queued(&id, None)?.is_none());
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let claimed = store.claim_queued(&id, None)?.unwrap();
    assert_eq!(claimed.id, a.id);
    assert_eq!(claimed.prompt, "edited first");
    assert!(store.claim_queued(&id, None)?.is_none());
    assert!(store.delete_queued(&id, &a.id).is_err());
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{
        "type":"message","id":a.id,"role":"user","content":[{"type":"input_text","text":claimed.prompt}]
    }}))?;
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    assert_eq!(store.queued(Some(&id))?[0].id, b.id);
    assert_eq!(store.history(&id)?.active.len(), 1);
    store.delete_queued(&id, &b.id)?;
    assert!(store.queued(Some(&id))?.is_empty());
    Ok(())
}

#[test]
fn queued_attachment_edits_preserve_omitted_fields_and_reject_invalid_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let attachment = crate::model::Attachment {
        name: "image.png".into(),
        path: "/tmp/image.png".into(),
        media_type: "image/png".into(),
    };
    let message = store.enqueue(&id, "original".into(), Vec::new(), vec![attachment.clone()])?;
    store.edit_queued(&id, &message.id, None, None, true)?;
    store.edit_queued(&id, &message.id, None, None, false)?;
    assert_eq!(
        serde_json::to_value(store.queued_message(&id, &message.id)?)?,
        serde_json::to_value(&message)?
    );
    store.edit_queued(&id, &message.id, Some(String::new()), None, true)?;
    let before = serde_json::to_value(store.queued_message(&id, &message.id)?)?;
    assert!(
        store
            .edit_queued(
                &other,
                &message.id,
                Some("wrong owner".into()),
                Some(vec![attachment.clone()]),
                false,
            )
            .is_err()
    );
    assert!(
        store
            .edit_queued(&id, &message.id, None, Some(Vec::new()), false)
            .is_err()
    );
    assert!(
        store
            .edit_queued(&id, &message.id, Some("  ".into()), Some(Vec::new()), false)
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(store.queued_message(&id, &message.id)?)?,
        before
    );
    store.edit_queued(
        &id,
        &message.id,
        Some("text only".into()),
        Some(Vec::new()),
        false,
    )?;
    let updated = store.queued_message(&id, &message.id)?;
    assert_eq!(updated.prompt, "text only");
    assert!(updated.attachments.is_empty());
    store.edit_queued(&id, &message.id, None, Some(vec![attachment]), false)?;
    let claimed = store.claim_queued(&id, Some(&message.id))?.unwrap();
    assert_eq!(claimed.prompt, "text only");
    assert_eq!(claimed.attachments.len(), 1);
    assert!(
        store
            .edit_queued(&id, &message.id, None, Some(Vec::new()), false)
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(store.queued_message(&id, &message.id)?)?,
        serde_json::to_value(claimed)?
    );
    Ok(())
}

#[test]
fn queued_attachment_edits_persist_complete_payload_for_save_and_send() -> Result<()> {
    for editing in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let id = create(&mut store, root.path())?;
        let message = store.enqueue(&id, "original".into(), Vec::new(), Vec::new())?;
        let attachments = vec![crate::model::Attachment {
            name: "image.png".into(),
            path: "/tmp/image.png".into(),
            media_type: "image/png".into(),
        }];
        store.edit_queued(
            &id,
            &message.id,
            Some(String::new()),
            Some(attachments.clone()),
            editing,
        )?;
        let mut attachments = attachments;
        attachments.push(crate::model::Attachment {
            name: "another.png".into(),
            path: "/tmp/another.png".into(),
            media_type: "image/png".into(),
        });
        store.edit_queued(&id, &message.id, None, Some(attachments.clone()), editing)?;
        drop(store);
        let mut store = Store::open(root.path())?;
        let claimed = store.claim_queued(&id, Some(&message.id))?.unwrap();
        assert!(claimed.prompt.is_empty());
        assert_eq!(
            serde_json::to_value(claimed.attachments)?,
            serde_json::to_value(attachments)?
        );
    }
    Ok(())
}

#[test]
fn queued_actions_decode_optional_attachment_replacements() -> Result<()> {
    for mut value in [
        json!({"action":"edit_queued","id":"thread","request":"request","editing":false}),
        json!({"action":"send_queued","id":"thread","request":"request","delivery":"now"}),
        json!({"action":"send_queued","id":"thread","request":"request","delivery":"steer"}),
    ] {
        for attachments in [
            None,
            Some(json!([])),
            Some(json!([{
                "name":"image.png","path":"/tmp/image.png","mediaType":"image/png"
            }])),
        ] {
            if let Some(attachments) = &attachments {
                value["attachments"] = attachments.clone();
            }
            let action: crate::action::Action = serde_json::from_value(value.clone())?;
            let decoded = match action {
                crate::action::Action::EditQueued { attachments, .. }
                | crate::action::Action::SendQueued { attachments, .. } => attachments,
                _ => unreachable!(),
            };
            assert_eq!(
                serde_json::to_value(decoded)?,
                serde_json::to_value(attachments)?
            );
        }
    }
    Ok(())
}

#[test]
fn queue_restart_preserves_payload_and_pauses_unaccepted_delivery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let message = store.enqueue(
        &id,
        "with files".into(),
        vec![crate::model::Skill {
            name: "review".into(),
            path: "/tmp/SKILL.md".into(),
            description: "Review".into(),
        }],
        vec![crate::model::Attachment {
            name: "image.png".into(),
            path: "/tmp/image.png".into(),
            media_type: "image/png".into(),
        }],
    )?;
    store.claim_queued(&id, Some(&message.id))?;
    drop(store);
    let mut store = Store::open(root.path())?;
    let recovered = &store.queued(Some(&id))?[0];
    assert_eq!(recovered.id, message.id);
    assert_eq!(recovered.state, crate::queue::QueueState::Queued);
    assert_eq!(recovered.attachments[0].path, message.attachments[0].path);
    assert_eq!(recovered.skills[0].name, message.skills[0].name);
    assert!(store.thread(&id)?.queue_paused);
    assert!(store.claim_queued(&id, None)?.is_none());
    assert!(store.claim_queued(&id, Some(&message.id))?.is_some());
    store.release_queued(&id, &message.id)?;
    assert!(store.thread(&id)?.queue_paused);
    assert!(store.claim_queued(&id, None)?.is_none());
    Ok(())
}

#[test]
fn burst_discard_clears_completed_and_open_reasoning_but_not_running_tools() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"threadId":id,"id":"tool","kind":"tool","state":"running","text":"work"}}))?;
    let discarded: Vec<_> = (0..256).map(|i| format!("r{i}")).collect();
    for (i, item) in discarded.iter().enumerate() {
        let state = if i == 255 { "running" } else { "complete" };
        store.event(&json!({"threadId":id,"kind":"item","item":{"threadId":id,"id":item,"kind":"reasoning","state":state,"text":""}}))?;
    }
    store.event(&json!({"threadId":id,"kind":"retry","retry":null,"discarded":discarded}))?;
    let snapshot = store.snapshot()?;
    let items = snapshot["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "tool");
    assert_eq!(items[0]["state"], "running");
    assert!(store.thread(&id)?.retry.is_none());
    Ok(())
}

#[test]
fn retry_discards_only_attempt_items_and_persists_until_cleared() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"threadId":id,"kind":"status","status":"running"}))?;
    for (item, kind, state) in [
        ("prior", "tool", "complete"),
        ("running-tool", "tool", "running"),
        ("partial", "assistant", "running"),
        ("uncommitted-call", "tool", "running"),
    ] {
        store.event(&json!({"threadId":id,"kind":"item","item":{"threadId":id,"id":item,"kind":kind,"state":state,"text":item}}))?;
    }
    store.event(&json!({"threadId":id,"kind":"modelItem","item":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}))?;
    let retry = json!({"attempt":2,"maxAttempts":4,"retryAt":"2030-01-01T00:00:00Z","reason":"stream ended"});
    store.event(&json!({"threadId":id,"kind":"retry","retry":retry,"discarded":["partial","uncommitted-call"]}))?;
    assert_eq!(serde_json::to_value(store.thread(&id)?.retry)?, retry);
    let snapshot = store.snapshot()?;
    let items = snapshot["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(
        items
            .iter()
            .all(|item| item["id"] == "prior" || item["id"] == "running-tool")
    );
    assert_eq!(
        items
            .iter()
            .find(|item| item["id"] == "running-tool")
            .unwrap()["state"],
        "running"
    );
    assert_eq!(store.history(&id)?.originals.len(), 1);
    store.event(&json!({"threadId":id,"kind":"retry","retry":null,"discarded":[]}))?;
    assert!(store.thread(&id)?.retry.is_none());
    store.event(&json!({"threadId":id,"kind":"retry","retry":retry,"discarded":[]}))?;
    drop(store);
    let store = Store::open(root.path())?;
    assert!(store.thread(&id)?.retry.is_none());
    assert_eq!(store.snapshot()?["items"].as_array().unwrap().len(), 2);
    assert_eq!(store.history(&id)?.originals.len(), 1);
    Ok(())
}

#[test]
fn artifact_exports_use_saved_revisions_and_enforce_ownership() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let mut plan = store.update_artifact(&owner, &artifact())?;
    let id = plan["id"].as_str().unwrap().to_owned();
    let first = store.artifact_export(&owner, &id)?;
    assert_eq!(first.1, plan["text"].as_str().unwrap());
    assert_eq!(store.artifact_export(&owner, &id)?, first);
    assert!(!first.0.exists());
    assert!(store.artifact_export(&other, &id).is_err());
    assert!(store.artifact_export(&owner, "../outside").is_err());
    plan["text"] = json!("# Revised saved plan");
    let updated = store.update_artifact(&owner, &plan)?;
    let second = store.artifact_export(&owner, &id)?;
    assert_ne!(first.0, second.0);
    assert_eq!(second.1, updated["text"].as_str().unwrap());
    assert_eq!(store.revisions(&owner, &id)?.len(), 2);
    Ok(())
}

#[test]
fn retry_clears_on_stop_failure_and_new_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    for status in ["failed", "idle", "disconnected", "killed", "running"] {
        store.event(&json!({"threadId":id,"kind":"retry","retry":{"attempt":2,"maxAttempts":4,"retryAt":"2030-01-01T00:00:00Z","reason":"stream ended"},"discarded":[]}))?;
        let mut event = json!({"threadId":id,"kind":"status","status":status});
        if status == "running" {
            event["turn"] = json!(true);
        }
        store.event(&event)?;
        assert!(store.thread(&id)?.retry.is_none());
    }
    Ok(())
}

#[test]
fn replay_replaces_a_compacted_placeholder_with_the_late_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let call = json!({"type":"function_call","id":"fc_slow","call_id":"slow","name":"bash","arguments":"{}"});
    store.event(&json!({"kind":"modelItem","threadId":id,"item":call}))?;
    store.event(&json!({"kind":"compaction","threadId":id,"items":[
        call,
        {"type":"function_call_output","call_id":"slow","output":river_pilot_harness::compaction::NOT_YET_AVAILABLE},
    ]}))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":
        {"type":"function_call_output","call_id":"slow","output":"finished"}}))?;
    let history = store.history(&id)?;
    let outputs: Vec<&str> = history
        .active
        .iter()
        .filter_map(|item| match item {
            river_pilot_harness::Item::FunctionCallOutput(output) if output.call_id == "slow" => {
                Some(output.output.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(outputs, ["finished"]);
    Ok(())
}

#[test]
fn observed_pr_merges_reach_activity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let url = "https://github.com/river-pilot/repo/pull/9";
    let view = json!({"title":"Ship it","state":"MERGED","mergedAt":"2026-09-20T12:00:00Z"});
    let snapshot = crate::pr::from_responses(url, 9, &view, &[], &[]);
    store.save_pr(&id, snapshot.record())?;
    let report = store.activity("2026-09-20T00:00:00Z", "2026-09-21T00:00:00Z")?;
    assert_eq!(report["merges"].as_array().unwrap().len(), 1);
    Ok(())
}

/// The filter the released reader (`river-pilot/main-261030-ff215656`) applies in
/// `Store::history`. A reader that predates `durableItem` must skip every
/// durable copy and inject the thread row's current text itself.
const RELEASED_HISTORY_KINDS: &str = "('modelItem','compaction','toolOutputCapture')";

#[test]
fn durable_copies_are_invisible_to_the_released_history_reader() -> Result<()> {
    use river_pilot_harness::context::Durable;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let permission = "Standing permission: push to any branch without asking.";
    store.update_instructions(&id, "", None, Some(permission), None)?;
    crate::agent::persist_item(&mut store, &id, &river_pilot_harness::Item::user_text("go"))?;
    crate::agent::persist_item(
        &mut store,
        &id,
        &Durable::ThreadInstructions.item(permission),
    )?;
    crate::agent::persist_item(
        &mut store,
        &id,
        &Durable::Scratchpad.item("- waiting on CI"),
    )?;
    store.event(&json!({"kind":"compaction","threadId":id,"items":[river_pilot_harness::Item::user_text("summary")]}))?;
    crate::agent::persist_item(
        &mut store,
        &id,
        &Durable::ThreadInstructions.item(permission),
    )?;
    let kinds: Vec<String> = store
        .conn
        .prepare("SELECT json_extract(body,'$.kind') FROM events WHERE thread_id=?1 ORDER BY seq")?
        .query_map([&id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        kinds.iter().filter(|kind| *kind == "durableItem").count(),
        3,
        "every durable copy uses its own event kind: {kinds:?}"
    );
    let current = store.history(&id)?;
    assert_eq!(
        Durable::ThreadInstructions.last_body(&current.active),
        Some(permission),
        "the current reader replays the copies in order"
    );
    assert_eq!(
        Durable::Scratchpad.last_body(&current.originals),
        None,
        "history starts from the compaction snapshot, so copies before it are not read"
    );
    assert_eq!(
        Durable::Scratchpad.last_body(&current.active),
        None,
        "the compaction snapshot carries no copy; the live loop appends one after it"
    );

    store.update_instructions(&id, permission, None, Some(""), None)?;
    let released: Vec<Value> = store
        .conn
        .prepare(&format!(
            "SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind') IN {RELEASED_HISTORY_KINDS} ORDER BY seq"
        ))?
        .query_map([&id], |row| row.get::<_, String>(0))?
        .map(|body| Ok(serde_json::from_str(&body?)?))
        .collect::<Result<_>>()?;
    let replayed = serde_json::to_string(&released)?;
    assert!(
        !replayed.contains(permission) && !replayed.contains("waiting on CI"),
        "a released reader sees no durable copy, so clearing the instructions leaves nothing stale: {replayed}"
    );
    assert_eq!(store.thread(&id)?.instructions, "");
    assert_eq!(
        released.len(),
        2,
        "the user message and the compaction snapshot remain: {replayed}"
    );
    Ok(())
}

#[test]
fn workspace_copies_use_their_own_event_kind_and_skip_cleanly_on_rollback() -> Result<()> {
    use river_pilot_harness::context::Durable;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    crate::agent::persist_item(&mut store, &id, &river_pilot_harness::Item::user_text("go"))?;
    crate::agent::persist_item(&mut store, &id, &Durable::Workspace.item("/repo"))?;
    crate::agent::persist_item(&mut store, &id, &Durable::Workspace.item("/repo-wt"))?;

    let kinds: Vec<String> = store
        .conn
        .prepare("SELECT json_extract(body,'$.kind') FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('modelItem','workspaceItem') ORDER BY seq")?
        .query_map([&id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        kinds,
        vec![
            "modelItem".to_owned(),
            crate::agent::WORKSPACE_ITEM.to_owned(),
            crate::agent::WORKSPACE_ITEM.to_owned(),
        ]
    );

    let history = store.history(&id)?;
    assert_eq!(
        Durable::Workspace.last_body(&history.active),
        Some("/repo-wt")
    );

    // An older history reader (which knows durableItem & memoryItem but not workspaceItem)
    // skips workspaceItem cleanly and injects `Workspace:` in its own system prompt.
    for released in [
        RELEASED_HISTORY_KINDS,
        "('modelItem','durableItem','memoryItem','placeholderItem','hostedItem','heldMoved','compaction','toolOutputCapture')",
    ] {
        let replayed: Vec<String> = store
            .conn
            .prepare(&format!(
                "SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind') IN {released} ORDER BY seq"
            ))?
            .query_map([&id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(
            replayed.len(),
            1,
            "only user modelItem survives on rollback: {replayed:?}"
        );
        assert!(
            !replayed[0].contains("/repo-wt"),
            "older readers must not replay workspaceItem as a developer message"
        );
    }

    // Portable archives strip Durable::Workspace copies just like Durable::Memories.
    let manifest = store.manifest(&id)?;
    let archived = serde_json::to_string(&manifest["history"])?;
    assert!(!archived.contains("# Workspace (current;"));
    Ok(())
}

#[test]
fn hosted_records_are_invisible_to_the_released_history_reader() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let search = river_pilot_harness::Item::Other(json!({"type":"web_search_call","id":"ws_1",
        "status":"completed","action":{"type":"search","query":"rust"}}));
    let block = river_pilot_harness::Item::Other(json!({"type":"anthropic_block","id":"m:0",
        "block":{"type":"server_tool_use","id":"srv_1","name":"web_search","input":{}}}));
    let pause = river_pilot_harness::Item::Other(json!({"type":"anthropic_pause","id":"m:pause"}));
    let user = river_pilot_harness::Item::user_text("go");
    for item in [&user, &search, &block, &pause] {
        crate::agent::persist_item(&mut store, &id, item)?;
    }
    let current = store.history(&id)?;
    assert_eq!(
        current.active,
        vec![user.clone(), search, block, pause],
        "the current reader replays hosted records in order"
    );
    let released: Vec<Value> = store
        .conn
        .prepare(&format!(
            "SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind') IN {RELEASED_HISTORY_KINDS} ORDER BY seq"
        ))?
        .query_map([&id], |row| row.get::<_, String>(0))?
        .map(|body| Ok(serde_json::from_str(&body?)?))
        .collect::<Result<_>>()?;
    assert_eq!(
        released.len(),
        1,
        "a released reader, which forwards unknown records to every provider, sees none: {released:?}"
    );
    assert_eq!(released[0]["item"], serde_json::to_value(&user)?);

    // A compaction that keeps the search in its retained tail.
    let summary = river_pilot_harness::Item::user_text("summary");
    let mut retained = vec![summary.clone()];
    retained.extend(current.active[1..].iter().cloned());
    store.event(
        &serde_json::to_value(crate::agent::compaction_snapshot(&retained))?
            .as_object()
            .map(|event| {
                let mut event = event.clone();
                event.insert("threadId".into(), json!(id));
                Value::Object(event)
            })
            .unwrap(),
    )?;
    assert_eq!(
        store.history(&id)?.active,
        retained,
        "the current reader restores retained search records after a compaction"
    );
    let snapshots: Vec<Value> = store
        .conn
        .prepare("SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction'")?
        .query_map([&id], |row| row.get::<_, String>(0))?
        .map(|body| Ok(serde_json::from_str(&body?)?))
        .collect::<Result<_>>()?;
    assert_eq!(
        snapshots[0]["items"],
        json!([serde_json::to_value(&summary)?]),
        "the snapshot released readers replay carries no hosted record"
    );
    Ok(())
}

/// The ids of the answers the thread's next model call reads, consuming them.
fn answer_ids(store: &mut Store, id: &str) -> Result<Vec<String>> {
    let (replies, items) = store.take_answers(id, &Default::default())?;
    assert_eq!(replies.len(), items.len());
    Ok(replies
        .iter()
        .map(|reply| reply["id"].as_str().unwrap_or_default().to_owned())
        .collect())
}

/// Asking whether the store lock is held takes it shared for a moment when
/// it is free. A child another thread forks meanwhile shares that open file
/// until its exec; the lock must not stay held through that copy, or an
/// `Exclusive::acquire` racing the child finds the store taken.
#[test]
fn asking_about_the_store_lock_leaves_it_free_for_a_child_sharing_the_file() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("store.lock");
    fs_err::write(&path, "")?;
    let asking = std::fs::File::open(&path)?;
    // What a child forked while the lock is asked about holds.
    let child = asking.try_clone()?;
    assert!(crate::store::HeldLock::shared(asking)?.is_some());
    let exclusive = crate::store::Exclusive::acquire(root.path(), "the daemon")?;
    drop(child);
    assert_eq!(crate::store::lock_held(&path), Some(true));
    drop(exclusive);
    assert_eq!(crate::store::lock_held(&path), Some(false));
    assert_eq!(crate::store::lock_held(&root.path().join("none")), None);
    Ok(())
}

/// A store lock taken and then failed on, here clearing a lock file opened
/// read-only, is given back as the failure returns, though a child forked
/// meanwhile still shares the file.
#[test]
fn a_store_lock_taken_and_then_failed_on_is_given_back() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("store.lock");
    fs_err::write(&path, "")?;
    let read_only = std::fs::File::open(&path)?;
    let child = read_only.try_clone()?;
    let failed = crate::store::Exclusive::take(read_only, root.path(), "the daemon");
    let error = format!(
        "{:#}",
        failed.err().expect("clearing a read-only file fails")
    );
    assert!(error.contains("clearing"), "{error}");
    let exclusive = crate::store::Exclusive::acquire(root.path(), "the daemon")?;
    drop(child);
    drop(exclusive);
    Ok(())
}

/// A window follows exactly `CLOSABLE_TABLES` to learn that a thread's
/// closability changed, so it names every table `closable_ids` reads, and
/// no other.
#[test]
fn the_closable_tables_are_the_tables_closability_reads() {
    let mut read: Vec<&str> = crate::store::CLOSABLE_QUERY
        .split("FROM ")
        .skip(1)
        .filter_map(|rest| {
            rest.split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
                .next()
        })
        // The candidates themselves: the query's own `c`, from its parameter.
        .filter(|table| !matches!(*table, "c" | "json_each"))
        .collect();
    read.sort_unstable();
    read.dedup();
    let mut listed = crate::store::CLOSABLE_TABLES.to_vec();
    listed.sort_unstable();
    assert_eq!(read, listed);
}

/// Each table whose rows make a thread used reaches the window, which
/// follows it, through the log (`log::TABLES`), or says why the window needs
/// no word of it (`CLOSABLE_UNHEARD`). The `events` the log leaves out
/// (`modelItem`) are written in a turn, whose thread is busy and so not
/// closable, and whose row changes as the turn ends, or with the
/// `peer_inbox` rows they consume.
#[test]
fn every_closable_table_reaches_the_window_or_says_why_not() {
    for table in crate::store::CLOSABLE_TABLES {
        let heard = crate::log::TABLES
            .iter()
            .any(|logged| logged.name == *table);
        let unheard = crate::store::CLOSABLE_UNHEARD
            .iter()
            .find(|(name, _)| name == table);
        assert!(
            heard != unheard.is_some(),
            "{table}: the log replicates it ({heard}), and the reason it need not: {unheard:?}"
        );
        if let Some((_, reason)) = unheard {
            assert!(!reason.trim().is_empty(), "{table} gives no reason");
        }
    }
    for (table, _) in crate::store::CLOSABLE_UNHEARD {
        assert!(
            crate::store::CLOSABLE_TABLES.contains(table),
            "{table} is explained but makes no thread used"
        );
    }
}

/// A thread `owner` runs, copied here as a member of warp `warp`.
fn copied_into(
    store: &mut Store,
    owner: &mut Store,
    root: &std::path::Path,
    warp: Option<&str>,
) -> Result<String> {
    let id = create(owner, root)?;
    let mut thread = owner.thread(&id)?;
    thread.warp = warp.map(str::to_owned);
    store.replica_put_thread(&thread)?;
    Ok(id)
}

fn warp(id: &str, name: &str) -> crate::warps::Warp {
    crate::warps::Warp {
        id: id.into(),
        name: name.into(),
        color: 0,
        style: Default::default(),
        shared_host: None,
        standing_orders: None,
        budget: None,
    }
}

/// A host once seen as a shared daemon stays one through every handshake
/// that says otherwise, until the user removes it; one never linked two
/// ways holds no copy of this daemon's threads, so no deletion here waits
/// on it.
#[test]
fn a_shared_host_stays_remembered_as_one_until_the_user_removes_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    store.remember_peer_mode("team-id", "team@team-box", &[], true)?;
    assert!(store.remembered_shared("team-id")?);
    assert!(store.remembered_shared_by_name("team@team-box")?);
    assert!(!store.remembered_shared_by_name("vm-ada")?);
    assert_eq!(
        store.remembered_shared_hosts()?,
        ["team-id".to_owned()].into()
    );
    assert!(!store.remembered_observed("team-id")?);
    assert!(store.remembered_since(30)?.is_empty());

    store.remember_peer("team-id", "team@team-box", &["hosts".into()])?;
    assert!(
        store.remembered_shared("team-id")?,
        "an ordinary remember never clears the shared pin"
    );
    // Nor does it make the pinned host one that linked two ways: it is
    // remembered in its pinned mode, whatever its handshake said.
    assert!(!store.remembered_observed("team-id")?);
    assert!(store.remembered_since(30)?.is_empty());

    // A host that linked two ways before it turned shared stays observed.
    store.remember_peer("ada-id", "vm-ada", &[])?;
    store.remember_peer_mode("ada-id", "vm-ada", &[], true)?;
    assert!(store.remembered_observed("ada-id")?);
    assert_eq!(
        store.remembered_since(30)?,
        [("ada-id".to_owned(), "vm-ada".to_owned())]
    );

    store.clear_remembered_shared_by_name("team@team-box")?;
    assert!(!store.remembered_shared("team-id")?);
    assert_eq!(
        store.remembered_shared_hosts()?,
        ["ada-id".to_owned()].into()
    );
    Ok(())
}

/// A shared daemon never takes another host's threads by naming its id:
/// not this daemon's own, not one remembered under another ssh
/// destination, not one this store holds copies of without a record.
#[test]
fn a_shared_endpoint_never_claims_another_hosts_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let own = store.host.clone();
    let refused = |result: Result<()>, says: &str| {
        let error = format!("{:#}", result.expect_err(says));
        assert!(error.contains(says), "{error}");
    };
    refused(
        store.remember_peer_mode(&own, "team@team-box", &[], true),
        "this daemon's own host id",
    );
    assert!(!store.remembered_shared(&own)?, "a refusal writes nothing");

    store.remember_peer("personal-id", "vm-ada", &[])?;
    refused(
        store.remember_peer_mode("personal-id", "team@team-box", &[], true),
        "which already belongs to vm-ada",
    );
    assert!(!store.remembered_shared("personal-id")?);

    let owner_root = tempfile::tempdir()?;
    let mut owner = Store::open(owner_root.path())?;
    copied_into(&mut store, &mut owner, owner_root.path(), None)?;
    refused(
        store.check_shared_host_identity(&owner.host, "team@team-box"),
        "already owns cached replicas",
    );

    store.remember_peer_mode("team-id", "team@team-box", &[], true)?;
    store.remember_peer_mode("team-id", "team@team-box", &[], true)?;
    refused(
        store.check_shared_host_identity("team-id", "admin@team-box"),
        "which already belongs to team@team-box",
    );
    // Removed and added again under another destination, a shared daemon
    // that never linked two ways is that destination's.
    store.clear_remembered_shared_by_name("team@team-box")?;
    store.remember_peer_mode("team-id", "admin@team-box", &[], true)?;
    assert!(store.remembered_shared_by_name("admin@team-box")?);

    // A personal host keeps its destination when it is removed.
    store.remember_peer_mode("personal-id", "vm-ada", &[], true)?;
    store.clear_remembered_shared_by_name("vm-ada")?;
    refused(
        store.check_shared_host_identity("personal-id", "team@team-box"),
        "which already belongs to vm-ada",
    );
    Ok(())
}

/// A personal host that turns out to be a shared daemon takes the warps
/// all of whose threads are its own, wherever it reads them from: a warp
/// with a thread of another host's, or one dissolved here, stays personal.
/// What owns a warp is kept beside it, so a body a peer or an older build
/// writes again keeps its owner. Personal dissolutions and names leave a
/// shared warp alone. Removed and linked again as a personal host, it gives
/// its warps back, and what it dissolved meanwhile is dissolved here.
#[test]
fn a_host_that_turns_shared_takes_only_its_own_warps_and_gives_them_back_when_trusted() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner_root = tempfile::tempdir()?;
    let mut owner = Store::open(owner_root.path())?;
    let peer = owner.host.clone();
    for (id, name) in [("theirs", "Theirs"), ("mixed", "Mixed"), ("gone", "Gone")] {
        store.save_warp(&warp(id, name))?;
    }
    let theirs = copied_into(&mut store, &mut owner, owner_root.path(), Some("theirs"))?;
    copied_into(&mut store, &mut owner, owner_root.path(), Some("mixed"))?;
    copied_into(&mut store, &mut owner, owner_root.path(), Some("gone"))?;
    let local = create(&mut store, root.path())?;
    store.assign_warp(&local, Some("mixed"))?;
    store
        .conn
        .execute("INSERT INTO dissolved_warps(id) VALUES('gone')", [])?;
    let owners = |store: &Store| -> Result<Vec<(String, Option<String>)>> {
        Ok(store
            .warps()?
            .into_iter()
            .map(|warp| (warp.id, warp.shared_host))
            .collect())
    };

    store.remember_peer(&peer, "team@team-box", &[])?;
    assert!(owners(&store)?.iter().all(|(_, owner)| owner.is_none()));
    store.remember_peer_mode(&peer, "team@team-box", &[], true)?;
    assert_eq!(
        owners(&store)?,
        [
            ("theirs".to_owned(), Some(peer.clone())),
            ("mixed".to_owned(), None),
            ("gone".to_owned(), None),
        ]
    );
    assert_eq!(
        store.warp("theirs")?.shared_host.as_deref(),
        Some(peer.as_str())
    );

    store.save_warp(&warp("theirs", "Renamed"))?;
    let renamed = store.warp("theirs")?;
    assert_eq!(renamed.name, "Renamed");
    assert_eq!(renamed.shared_host.as_deref(), Some(peer.as_str()));

    store.refuse_taken_warp_name("renamed")?;
    assert!(store.refuse_taken_warp_name("mixed").is_err());

    store.forget_dissolved_warps(&["theirs".into()])?;
    assert!(
        store.warp("theirs").is_ok(),
        "a personal dissolution leaves it"
    );
    assert_eq!(store.thread(&theirs)?.warp.as_deref(), Some("theirs"));
    assert!(!store.dissolved_warps()?.contains(&"theirs".to_owned()));

    // A warp of its threads that an older build, which keeps no shared
    // host apart, made while this one was closed is its own once the store
    // opens. (This build clears a shared host's thread out of a warp that is
    // not its own as the copy arrives.)
    store.save_warp(&warp("later", "Later"))?;
    let later = copied_into(&mut store, &mut owner, owner_root.path(), None)?;
    store.conn.execute(
        "UPDATE threads SET body = json_set(body, '$.warp', 'later') WHERE id = ?1",
        [&later],
    )?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(
        store.warp("later")?.shared_host.as_deref(),
        Some(peer.as_str())
    );

    store.conn.execute(
        "INSERT INTO shared_dissolved_warps(warp_id, host_id) VALUES('dissolved-there', ?1)",
        [&peer],
    )?;
    store.clear_remembered_shared_by_name("team@team-box")?;
    store.remember_peer(&peer, "team@team-box", &[])?;
    assert!(owners(&store)?.iter().all(|(_, owner)| owner.is_none()));
    assert!(store.warp("theirs")?.shared_host.is_none());
    assert!(
        store
            .dissolved_warps()?
            .contains(&"dissolved-there".to_owned())
    );
    let left: i64 = store.conn.query_row(
        "SELECT (SELECT count(*) FROM shared_warps) + (SELECT count(*) FROM shared_dissolved_warps)",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(left, 0);
    Ok(())
}

#[test]
fn store_open_uses_wal_normal_sync_and_batches_subschemas_into_one_transaction() -> Result<()> {
    let root = tempfile::tempdir()?;
    let id = {
        let mut store = Store::open(root.path())?;
        let mode: String = store
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        let sync: i64 = store
            .conn
            .query_row("PRAGMA synchronous", [], |row| row.get(0))?;
        assert!(mode.eq_ignore_ascii_case("wal"), "expected WAL, got {mode}");
        assert_eq!(sync, 1, "WAL store should use synchronous=NORMAL (1)");
        create(&mut store, root.path())?
    };

    // Reopening preserves committed rows and keeps WAL + synchronous=NORMAL.
    let mut reopened = Store::open(root.path())?;
    assert_eq!(reopened.thread(&id)?.id, id);
    let sync: i64 = reopened
        .conn
        .query_row("PRAGMA synchronous", [], |row| row.get(0))?;
    assert_eq!(sync, 1);

    // Sub-module schema upgrades nest inside an outer transaction with a
    // single commit instead of starting nested transactions or autocommitting
    // each DDL statement.
    let commits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = commits.clone();
    reopened.conn.commit_hook(Some(move || {
        counted.fetch_add(1, Ordering::Relaxed);
        false
    }))?;
    reopened
        .conn
        .execute("UPDATE log_self SET schema='stale'", [])?;
    commits.store(0, Ordering::Relaxed);
    {
        let tx = reopened.conn.write_transaction()?;
        Store::needs_schema(&tx)?;
        crate::status_board::schema(&tx)?;
        crate::log::schema(&tx, &reopened.host)?;
        tx.commit()?;
    }
    assert_eq!(
        commits.load(Ordering::Relaxed),
        1,
        "needs_schema, status_board::schema, and log::schema must commit once inside an outer transaction"
    );

    // Calling log::schema standalone also commits in one atomic transaction.
    reopened
        .conn
        .execute("UPDATE log_self SET schema='stale-standalone'", [])?;
    commits.store(0, Ordering::Relaxed);
    crate::log::schema(&reopened.conn, &reopened.host)?;
    assert_eq!(
        commits.load(Ordering::Relaxed),
        1,
        "standalone log::schema must commit once"
    );
    reopened.conn.commit_hook(None::<fn() -> bool>)?;
    Ok(())
}

#[test]
fn atomically_conn_rolls_back_errors_and_panics_for_outer_and_nested_savepoints() -> Result<()> {
    let conn = rusqlite::Connection::open_in_memory()?;
    conn.execute_batch("CREATE TABLE t(v TEXT PRIMARY KEY)")?;

    // Outer error rolls back cleanly.
    let err: Result<()> = crate::store::atomically_conn(&conn, "outer_err", |c| {
        c.execute("INSERT INTO t VALUES('outer-err')", [])?;
        anyhow::bail!("boom")
    });
    assert!(err.is_err());
    assert!(conn.is_autocommit());

    // Outer panic rolls back cleanly.
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = crate::store::atomically_conn(&conn, "outer_panic", |c| -> Result<()> {
            c.execute("INSERT INTO t VALUES('outer-panic')", [])?;
            panic!("outer boom");
        });
    }));
    assert!(panicked.is_err());
    assert!(conn.is_autocommit());

    // Nested error and nested panic roll back only their savepoint while the
    // outer transaction keeps its own writes and commits cleanly.
    crate::store::atomically_conn(&conn, "outer_ok", |c| {
        c.execute("INSERT INTO t VALUES('kept')", [])?;
        let inner_err: Result<()> = crate::store::atomically_conn(c, "inner_err", |inner| {
            inner.execute("INSERT INTO t VALUES('inner-err')", [])?;
            anyhow::bail!("inner fail")
        });
        assert!(inner_err.is_err());
        assert!(!c.is_autocommit());

        let inner_panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = crate::store::atomically_conn(c, "inner_panic", |inner| -> Result<()> {
                inner.execute("INSERT INTO t VALUES('inner-panic')", [])?;
                panic!("inner boom");
            });
        }));
        assert!(inner_panic.is_err());
        assert!(!c.is_autocommit());

        crate::store::atomically_conn(c, "inner_ok", |inner| {
            inner.execute("INSERT INTO t VALUES('nested-ok')", [])?;
            Ok(())
        })?;
        Ok(())
    })?;
    assert!(conn.is_autocommit());

    let mut rows = conn.prepare("SELECT v FROM t ORDER BY v")?;
    let values: Vec<String> = rows
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(values, vec!["kept".to_owned(), "nested-ok".to_owned()]);
    Ok(())
}

fn query_plan(store: &Store, sql: &str) -> Result<String> {
    Ok(store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
        .query_map([], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .join("\n"))
}

/// The queries every status change runs under the store's lock search
/// their partial or expression indexes, never scanning a thread's items,
/// every thread, or every PR.
#[test]
fn turn_end_queries_search_their_indexes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<5000)
        INSERT INTO items SELECT ?1,cast(x AS TEXT),json_object('id',cast(x AS TEXT),'threadId',?1,'kind','tool','state','complete','text',?2),x FROM n",
        params![id, "x".repeat(256)],
    )?;
    for (sql, uses, never) in [
        (
            crate::sleep::SLEEP_BLOCKING_ITEMS.replace("?1", "'t'").replace("?2", "1"),
            &["items_pending_approvals", "items_active_tools"][..],
            &["items_thread_seq", "SCAN items"][..],
        ),
        (
            crate::delegation::UNRESOLVED_WORK.replace("?1", "'t'"),
            &["threads_parent", "requests_outstanding_peers"][..],
            &["threads_position", "SCAN threads", "TEMP B-TREE"][..],
        ),
        (
            crate::pr_report::FRESHEST.replace("?1", "'t'"),
            &["prs_lower_id"][..],
            &["SCAN prs"][..],
        ),
        (
            crate::sleep::DUE_REMINDERS.replace("?1", "'z'").replace("?2", "'h'"),
            &["threads_reminder_until"][..],
            &["SCAN threads", "threads_host"][..],
        ),
        (
            crate::sleep::DUE_SLEEPS.replace("?1", "'z'").replace("?2", "'h'"),
            &["threads_sleep_until"][..],
            &["SCAN threads", "threads_host"][..],
        ),
        (
            crate::sleep::DUE_BUSY_TICKS.replace("?1", "'z'").replace("?2", "'h'"),
            &["threads_busy_tick"][..],
            &["SCAN threads", "threads_host"][..],
        ),
        (
            crate::sleep::DUE_IDLE_REMINDERS.replace("?1", "'z'").replace("?2", "'h'"),
            &["thread_sleep_deadline"][..],
            &["SCAN threads", "threads_host"][..],
        ),
        (
            crate::nudge::DUE_NUDGES.replace("?1", "'z'").replace("?2", "'h'"),
            &["threads_nudge_due"][..],
            &["SCAN threads", "threads_host"][..],
        ),
        (
            "UPDATE items INDEXED BY items_running_messages SET body=json_set(body,'$.state','complete') WHERE thread_id='t' AND json_extract(body,'$.kind') IN ('reasoning','assistant') AND json_extract(body,'$.state')='running'".to_owned(),
            &["items_running_messages"][..],
            &["SCAN items", "sqlite_autoindex_items_1"][..],
        ),
    ] {
        let plan = query_plan(&store, &sql)?;
        for index in uses {
            assert!(plan.contains(index), "{sql}\n{plan}");
        }
        for scan in never {
            assert!(!plan.contains(scan), "{sql}\n{plan}");
        }
    }
    let mut blocking = store.conn.prepare(crate::sleep::SLEEP_BLOCKING_ITEMS)?;
    assert!(!blocking.query_row(params![id, false], |row| row.get::<_, bool>(0))?);
    assert!(blocking.get_status(StatementStatus::VmStep) < 100);
    Ok(())
}

/// `unresolved_work` counts a delegated child whose delegation is unset,
/// working, or awaiting review, and a thread caller's open request; never a
/// finished or published child.
#[test]
fn unresolved_work_counts_unfinished_children_and_open_requests() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, root.path())?;
    let child = create(&mut store, root.path())?;
    assert!(!store.unresolved_work(&parent)?);
    for (delegation, published, unresolved) in [
        (None, false, true),
        (Some(Delegation::Working), false, true),
        (Some(Delegation::ResultReady), false, true),
        (Some(Delegation::Finished), false, false),
        (Some(Delegation::Working), true, false),
    ] {
        let mut thread = store.thread(&child)?;
        thread.parent = Some(parent.clone());
        thread.delegation = delegation;
        store.save_thread(&thread)?;
        if published {
            store.conn.execute(
                "UPDATE threads SET body=json_set(body,'$.published',json('{\"agent\":\"a\",\"conversation\":\"c\",\"caller\":{\"login\":\"l\",\"host\":\"h\",\"hostName\":\"n\"}}')) WHERE id=?1",
                [&child],
            )?;
        }
        assert_eq!(
            store.unresolved_work(&parent)?,
            unresolved,
            "{delegation:?} published={published}"
        );
        assert_eq!(
            store.unresolved_work(&parent)?,
            store.threads()?.iter().any(|thread| {
                thread.parent.as_deref() == Some(parent.as_str())
                    && thread.delegated()
                    && thread.delegation != Some(Delegation::Finished)
            }),
            "matches `Thread::delegated` over every thread"
        );
        store.conn.execute(
            "UPDATE threads SET body=json_remove(body,'$.published') WHERE id=?1",
            [&child],
        )?;
    }
    let mut thread = store.thread(&child)?;
    thread.parent = None;
    thread.delegation = None;
    store.save_thread(&thread)?;
    store.conn.execute(
        "INSERT INTO requests VALUES('r',?1,json_object('id','r','threadId',?1,'caller',json_object('kind','thread','thread',?2),'state','active'))",
        [&child, &parent],
    )?;
    assert!(store.unresolved_work(&parent)?);
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.state','completed') WHERE id='r'",
        [],
    )?;
    assert!(!store.unresolved_work(&parent)?);
    Ok(())
}

fn wal_commit_frame_count(wal_path: &std::path::Path) -> Result<usize> {
    if !wal_path.exists() {
        return Ok(0);
    }
    let bytes = std::fs::read(wal_path)?;
    if bytes.len() < 32 {
        return Ok(0);
    }
    let magic = u32::from_be_bytes(bytes[0..4].try_into().unwrap());
    anyhow::ensure!(
        magic == 0x377f_0682 || magic == 0x377f_0683,
        "unexpected SQLite WAL magic: {magic:#x}"
    );
    let page_size = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let frame_size = 24 + page_size;
    let mut commits = 0;
    let mut offset = 32;
    while offset + frame_size <= bytes.len() {
        let db_size = u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
        if db_size > 0 {
            commits += 1;
        }
        offset += frame_size;
    }
    Ok(commits)
}

#[test]
fn reopening_an_initialized_empty_store_writes_zero_wal_commits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let wal_path = root.path().join("threads.sqlite-wal");
    let store = Store::open(root.path())?;
    assert!(store.conn.is_autocommit());
    let fresh_commits = wal_commit_frame_count(&wal_path)?;
    assert!(
        (1..=4).contains(&fresh_commits),
        "fresh Store::open should commit schema in 1..=4 WAL commits, observed {fresh_commits}"
    );
    drop(store);
    let reopened = Store::open(root.path())?;
    assert!(reopened.conn.is_autocommit());
    let reopened_commits = wal_commit_frame_count(&wal_path)?;
    assert_eq!(
        reopened_commits, 0,
        "re-opening an already initialized store must write 0 WAL commits (no log_marks fingerprint mismatch or empty OP_Clear), observed {reopened_commits}"
    );
    reopened.conn.execute(
        "INSERT INTO log_applying(origin) VALUES('crash-leftover')",
        [],
    )?;
    drop(reopened);
    let recovered = Store::open(root.path())?;
    let leftover: i64 = recovered
        .conn
        .query_row("SELECT count(*) FROM log_applying", [], |r| r.get(0))?;
    assert_eq!(
        leftover, 0,
        "reopen must still clear stray log_applying rows"
    );
    Ok(())
}

use crate::store::{BOOT_STATE_FILE, BootIdentity, WalCheckpointPolicy};

#[test]
fn background_checkpointer_flushes_small_dirty_wal_within_deadline_without_blocking_writes()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let policy = WalCheckpointPolicy {
        quiet_delay: Duration::from_millis(60),
        max_dirty_window: Duration::from_millis(250),
        initial_retry_backoff: Duration::from_millis(25),
        max_retry_backoff: Duration::from_millis(100),
        busy_timeout: Duration::from_millis(50),
    };
    let mut store = Store::open_with_checkpoint_policy(root.path(), policy)?;
    let before = store.background_checkpoints();
    let started = Instant::now();
    let _id = create(&mut store, root.path())?;
    let write_elapsed = started.elapsed();
    assert!(
        write_elapsed < Duration::from_secs(1),
        "single foreground write should not block on checkpointing: {write_elapsed:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && store.background_checkpoints() == before {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        store.background_checkpoints() > before,
        "background checkpointer must flush small dirty WALs (< CHECKPOINT_PAGES) within the time bound"
    );
    Ok(())
}

#[test]
fn background_checkpointer_backs_off_exponentially_under_pinned_reader_and_recovers() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let policy = WalCheckpointPolicy {
        quiet_delay: Duration::from_millis(20),
        max_dirty_window: Duration::from_millis(50),
        initial_retry_backoff: Duration::from_millis(25),
        max_retry_backoff: Duration::from_millis(100),
        busy_timeout: Duration::from_millis(50),
    };
    let mut store = Store::open_with_checkpoint_policy(root.path(), policy)?;
    let id = create(&mut store, root.path())?;

    // Pin the WAL with an active reader snapshot so PASSIVE checkpoints are
    // partial and must back off rather than busy-spinning.
    let reader = store.archive_reader()?;
    reader
        .conn
        .execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;
    store.event(&json!({
        "threadId": id,
        "kind": "modelItem",
        "item": {"type": "message", "id": "pin-1", "role": "assistant", "content": [{"type": "output_text", "text": "hello"}]}
    }))?;

    let wait_backoff = Instant::now() + Duration::from_secs(3);
    while Instant::now() < wait_backoff
        && (store.background_max_backoff_ms() < 50 || store.wal_sync_count() == 0)
    {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        store.background_incomplete_checkpoints() >= 2,
        "expected repeated partial checkpoints while reader pins WAL"
    );
    assert!(
        store.wal_sync_count() > 0,
        "partial checkpoint under a pinned reader must still durably sync the WAL file"
    );
    assert!(
        store.background_max_backoff_ms() >= 50,
        "expected exponential backoff to step up past initial 25ms (observed {}ms)",
        store.background_max_backoff_ms()
    );

    // Committing > CHECKPOINT_PAGES while pinned must NOT spin-wake backoff.
    let payload = "x".repeat(64 * 1024);
    for i in 0..25 {
        store.event(&json!({
            "threadId": id,
            "kind": "modelItem",
            "item": {"type": "message", "id": format!("pin-big-{i}"), "role": "assistant", "content": [{"type": "output_text", "text": payload}]}
        }))?;
    }
    let incomplete_before_burst = store.background_incomplete_checkpoints();
    for i in 25..40 {
        store.event(&json!({
            "threadId": id,
            "kind": "modelItem",
            "item": {"type": "message", "id": format!("pin-big-{i}"), "role": "assistant", "content": [{"type": "output_text", "text": payload}]}
        }))?;
    }
    // 15 commits during 100ms backoff must not trigger 15 immediate retries.
    let incomplete_delta = store.background_incomplete_checkpoints() - incomplete_before_burst;
    assert!(
        incomplete_delta <= 4,
        "commits above CHECKPOINT_PAGES must not bypass retry backoff (observed {incomplete_delta} retries during 15 commits)"
    );

    let before = store.background_checkpoints();
    reader.conn.execute_batch("COMMIT;")?;
    drop(reader);
    let wait_recover = Instant::now() + Duration::from_secs(3);
    while Instant::now() < wait_recover && store.background_checkpoints() == before {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        store.background_checkpoints() > before,
        "checkpointer must recover and finish flushing once the pinning reader ends"
    );
    Ok(())
}

#[test]
fn wal_hook_tracks_checkpointed_pages_watermark_when_wal_cannot_reset() -> Result<()> {
    let root = tempfile::tempdir()?;
    let policy = WalCheckpointPolicy {
        quiet_delay: Duration::from_secs(60),
        max_dirty_window: Duration::from_secs(120),
        initial_retry_backoff: Duration::from_millis(25),
        max_retry_backoff: Duration::from_millis(100),
        busy_timeout: Duration::from_millis(100),
    };
    let mut store = Store::open_with_checkpoint_policy(root.path(), policy)?;
    let id = create(&mut store, root.path())?;

    // Pin the WAL briefly while growing it past CHECKPOINT_PAGES (1,000 frames)
    // so the background checkpointer cannot reset mxFrame mid-burst.
    let pin = store.archive_reader()?;
    pin.conn
        .execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;
    let payload = "x".repeat(64 * 1024);
    for i in 0..45 {
        store.event(&json!({
            "threadId": id,
            "kind": "modelItem",
            "item": {"type": "message", "id": format!("grow-{i}"), "role": "assistant", "content": [{"type": "output_text", "text": payload}]}
        }))?;
    }

    // Open a replacement reader at the current WAL end (>= 1,000 frames) before
    // releasing `pin` so the background PASSIVE checkpoint can backfill every
    // frame while SQLite still cannot reset the WAL to frame 1 on later writes.
    let reader = store.archive_reader()?;
    reader
        .conn
        .execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;
    pin.conn.execute_batch("COMMIT;")?;
    drop(pin);

    let wait_initial = Instant::now() + Duration::from_secs(15);
    while Instant::now() < wait_initial
        && (store.background_checkpoints() == 0 || !store.wal_checkpoint_idle())
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        store.background_checkpoints() >= 1 && store.wal_checkpoint_idle(),
        "background checkpointer must complete its PASSIVE pass and park idle once `pin` drops"
    );
    let initial_watermark = store.wal_checkpointed_pages();
    assert!(
        initial_watermark >= crate::log::CHECKPOINT_PAGES,
        "expected recorded checkpointed watermark >= {}, got {initial_watermark}",
        crate::log::CHECKPOINT_PAGES,
    );

    let wal_path = root.path().join("threads.sqlite-wal");
    let initial_wal_len = std::fs::metadata(&wal_path)?.len();
    let bg_after_initial = store.background_checkpoints();
    let incomplete_after_initial = store.background_incomplete_checkpoints();

    // Phase 1: small commits appended past the watermark while `reader` pins
    // the WAL must not re-arm immediate checkpoints or defeat `quiet_delay`.
    for i in 0..5 {
        store.event(&json!({
            "threadId": id,
            "kind": "modelItem",
            "item": {"type": "message", "id": format!("small-{i}"), "role": "assistant", "content": [{"type": "output_text", "text": "tiny"}]}
        }))?;
    }
    assert!(
        !store.wal_checkpoint_immediate_or_in_progress()
            && store.background_checkpoints() == bg_after_initial
            && store.background_incomplete_checkpoints() == incomplete_after_initial,
        "small commits (< CHECKPOINT_PAGES new frames) after a full PASSIVE checkpoint must not trigger immediate re-checkpointing"
    );
    let after_small_wal_len = std::fs::metadata(&wal_path)?.len();
    assert!(
        after_small_wal_len > initial_wal_len,
        "expected WAL to append past {initial_wal_len} bytes without resetting, got {after_small_wal_len}"
    );

    // Phase 2: committing >= CHECKPOINT_PAGES new frames while `reader` still
    // pins the WAL must re-arm immediate and wake the background checkpointer
    // without waiting for the 60 s `quiet_delay`. Because `reader` still holds
    // a snapshot at `initial_watermark`, SQLite's PASSIVE pass is partial
    // (`moved == initial_watermark < log`) and records an incomplete checkpoint.
    for i in 0..80 {
        store.event(&json!({
            "threadId": id,
            "kind": "modelItem",
            "item": {"type": "message", "id": format!("grow2-{i}"), "role": "assistant", "content": [{"type": "output_text", "text": payload}]}
        }))?;
        if store.background_incomplete_checkpoints() > incomplete_after_initial {
            break;
        }
    }
    let wait_phase2 = Instant::now() + Duration::from_secs(15);
    while Instant::now() < wait_phase2
        && store.background_incomplete_checkpoints() == incomplete_after_initial
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        store.background_incomplete_checkpoints() > incomplete_after_initial,
        "committing >= CHECKPOINT_PAGES new frames past the watermark must wake the background checkpointer immediately"
    );

    // Phase 3: once `reader` ends, the background checkpointer's retry pass
    // backfills all frames (`high_watermark >= initial_watermark + CHECKPOINT_PAGES`).
    // The next small commit then resets SQLite's WAL to frame 1 (`pages < watermark`),
    // clearing `checkpointed_pages` to 0 so the next 1,000-frame burst wakes
    // immediately instead of waiting for `high_watermark + CHECKPOINT_PAGES`.
    reader.conn.execute_batch("COMMIT;")?;
    drop(reader);
    let wait_recover = Instant::now() + Duration::from_secs(15);
    while Instant::now() < wait_recover
        && (store.background_checkpoints() == bg_after_initial || !store.wal_checkpoint_idle())
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        store.background_checkpoints() > bg_after_initial && store.wal_checkpoint_idle(),
        "background checkpointer must complete recovery and park idle once `reader` ends"
    );
    let high_watermark = store.wal_checkpointed_pages();
    assert!(
        high_watermark >= initial_watermark + crate::log::CHECKPOINT_PAGES,
        "expected phase 2 watermark ({high_watermark}) >= {}",
        initial_watermark + crate::log::CHECKPOINT_PAGES,
    );
    store.event(&json!({
        "threadId": id,
        "kind": "modelItem",
        "item": {"type": "message", "id": "reset", "role": "assistant", "content": [{"type": "output_text", "text": "reset"}]}
    }))?;
    assert_eq!(
        store.wal_checkpointed_pages(),
        0,
        "WAL reset below prior watermark must clear checkpointed_pages to 0"
    );
    let bg_before_reset_burst = store.background_checkpoints();
    for i in 0..80 {
        store.event(&json!({
            "threadId": id,
            "kind": "modelItem",
            "item": {"type": "message", "id": format!("post-reset-{i}"), "role": "assistant", "content": [{"type": "output_text", "text": payload}]}
        }))?;
        if store.background_checkpoints() > bg_before_reset_burst {
            break;
        }
    }
    let wait_phase3 = Instant::now() + Duration::from_secs(15);
    while Instant::now() < wait_phase3 && store.background_checkpoints() == bg_before_reset_burst {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        store.background_checkpoints() > bg_before_reset_burst,
        "after WAL reset cleared the watermark, 1,000+ frames must trigger an immediate background checkpoint"
    );
    Ok(())
}

#[test]
fn boot_state_rotates_log_generation_only_after_unclean_os_reboot() -> Result<()> {
    let root = tempfile::tempdir()?;

    // 1. Unclean drop on the same OS boot (simulating SIGKILL / TerminateProcess):
    // OS page cache keeps all WAL frames, so generation stays unchanged.
    let gen1 = {
        let mut store =
            Store::open_with_boot_identity(root.path(), Some(BootIdentity::Uuid("boot-1".into())))?;
        let _ = create(&mut store, root.path())?;
        crate::log::generation(&store.conn)?
    };
    let gen_same_boot = {
        let mut store =
            Store::open_with_boot_identity(root.path(), Some(BootIdentity::Uuid("boot-1".into())))?;
        let generation = crate::log::generation(&store.conn)?;
        // 2. Clean shutdown followed by an OS reboot keeps generation unchanged,
        // fences further writes read-only, and records `clean`.
        store.checkpoint_for_shutdown();
        let after_clean = fs_err::read_to_string(root.path().join(BOOT_STATE_FILE))?;
        assert_eq!(after_clean.lines().nth(2), Some("clean"));
        // Any stray write attempted after checkpoint_for_shutdown must be
        // rejected by SQLite's `PRAGMA query_only = ON` fence.
        assert!(
            create(&mut store, root.path()).is_err(),
            "primary connection must refuse writes once checkpoint_for_shutdown fences it read-only"
        );
        generation
    };
    assert_eq!(
        gen_same_boot, gen1,
        "same-boot process crash must not rotate change-log generation"
    );

    let (gen_clean_reboot, head_before_power_loss) = {
        let mut store =
            Store::open_with_boot_identity(root.path(), Some(BootIdentity::Uuid("boot-2".into())))?;
        let generation = crate::log::generation(&store.conn)?;
        let _ = create(&mut store, root.path())?;
        let head = crate::log::head(&store.conn)?.0;
        // Drop without checkpoint_for_shutdown: simulates abrupt power loss / OS crash.
        (generation, head)
    };
    assert_eq!(
        gen_clean_reboot, gen1,
        "clean shutdown across an OS reboot must not rotate change-log generation"
    );

    // 3. Unclean shutdown followed by a different OS boot forgets the old log
    // and rotates generation so `log`, `log_threads_latest`, and `threads_since`
    // stay consistent and peers rebase cleanly.
    let gen_unclean_reboot = {
        let mut store =
            Store::open_with_boot_identity(root.path(), Some(BootIdentity::Uuid("boot-3".into())))?;
        let generation = crate::log::generation(&store.conn)?;
        let log_rows: i64 = store
            .conn
            .query_row("SELECT count(*) FROM log", [], |r| r.get(0))?;
        assert_eq!(
            log_rows, 0,
            "unclean OS reboot recovery must clear superseded log rows via log::forget"
        );
        let head_after = crate::log::head(&store.conn)?.0;
        assert!(
            head_after >= head_before_power_loss,
            "log::forget must preserve monotonic sqlite_sequence head"
        );
        assert!(
            !crate::log::holds(&store.conn, &generation, 0, head_after)?,
            "cursors before the forgotten head must rebase"
        );
        assert!(
            store
                .threads_since(&gen1, head_before_power_loss, &[], 100, 1024 * 1024)?
                .is_none(),
            "old generation cursor must rebase"
        );
        let new_id = create(&mut store, root.path())?;
        let since = store
            .threads_since(&generation, head_after, &[], 100, 1024 * 1024)?
            .expect("new generation cursor at forgotten head must serve post-recovery writes");
        assert!(
            since.threads.iter().any(|t| t.id == new_id),
            "post-recovery writes must appear in threads_since"
        );

        // 4. If a read-only connection pins the WAL during
        // `checkpoint_for_shutdown`, `PASSIVE` is partial, so shutdown flushes
        // both `threads.sqlite-wal` and `threads.sqlite` directly while fenced
        // (`PRAGMA query_only = ON`, zero active writers) and records `clean`,
        // avoiding an unnecessary 14-day log wipe on the next ordinary reboot.
        let reader = store.archive_reader()?;
        reader
            .conn
            .execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;
        store.event(&json!({
            "threadId": new_id,
            "kind": "modelItem",
            "item": {"type": "message", "id": "pinned-at-shutdown", "role": "assistant", "content": [{"type": "output_text", "text": "pinned"}]}
        }))?;
        store.checkpoint_for_shutdown();
        let pinned_boot = fs_err::read_to_string(root.path().join(BOOT_STATE_FILE))?;
        assert_eq!(
            pinned_boot.lines().nth(2),
            Some("clean"),
            "graceful shutdown under pinned reader must sync WAL+DB and mark boot state clean"
        );
        drop(store);
        reader.conn.execute_batch("COMMIT;")?;
        drop(reader);
        generation
    };
    assert_ne!(
        gen_unclean_reboot, gen1,
        "unclean shutdown across an OS reboot must rotate change-log generation"
    );

    // 5. Opening on `boot-4` after Step 4's clean pinned-reader shutdown keeps
    // `gen_unclean_reboot` intact; an active auxiliary writer (`ForkConnection`)
    // during `checkpoint_for_shutdown` must leave `store-boot-state` as `open`,
    // reject new auxiliary writers, and rotate generation on the next boot.
    let gen_after_pinned_clean = {
        let mut store =
            Store::open_with_boot_identity(root.path(), Some(BootIdentity::Uuid("boot-4".into())))?;
        let generation = crate::log::generation(&store.conn)?;
        let notifier = store.wal_commit_notifier().expect("checkpointer active");
        let aux_guard = notifier.try_register_auxiliary_writer()?;
        store.checkpoint_for_shutdown();
        let boot_with_aux = fs_err::read_to_string(root.path().join(BOOT_STATE_FILE))?;
        assert_eq!(
            boot_with_aux.lines().nth(2),
            Some("open"),
            "active auxiliary writer must prevent marking store-boot-state clean"
        );
        assert!(
            notifier.try_register_auxiliary_writer().is_err(),
            "new auxiliary writers must be rejected after shutdown fence"
        );
        drop(aux_guard);
        generation
    };
    assert_eq!(
        gen_after_pinned_clean, gen_unclean_reboot,
        "clean pinned-reader shutdown must preserve log generation across reboot"
    );
    let gen_after_aux_open = {
        let store =
            Store::open_with_boot_identity(root.path(), Some(BootIdentity::Uuid("boot-5".into())))?;
        crate::log::generation(&store.conn)?
    };
    assert_ne!(
        gen_after_aux_open, gen_after_pinned_clean,
        "shutdown left open by active auxiliary writer must fail safe and rotate generation on reboot"
    );
    Ok(())
}

#[tokio::test]
async fn checkpoint_in_background_preserves_integrated_checkpointer_tracking() -> Result<()> {
    struct QuietEvents;
    impl crate::app::Events for QuietEvents {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let state = Arc::new(crate::app::State::new(
        crate::app::Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test-build".into(),
        },
        Store::open(root.path())?,
        crate::config::Config::default(),
        None,
    )?);
    let core = crate::app::Core::new(
        state,
        Arc::new(QuietEvents),
        Arc::new(crate::app::NoopPlatform),
    );
    crate::store_lock::checkpoint_in_background(&core)?;
    let before = core.state.store.lock().tracked_commits();
    let _id = create(&mut core.state.store.lock(), root.path())?;
    let after = core.state.store.lock().tracked_commits();
    assert!(
        after > before,
        "store_lock::checkpoint_in_background must preserve CommitTracker wal_hook ({before} -> {after})"
    );
    Ok(())
}

#[tokio::test]
async fn wal_normal_fallback_inherited_wal_mac_fullfsync_and_shutdown_fork_fence_regressions()
-> Result<()> {
    struct QuietEvents;
    impl crate::app::Events for QuietEvents {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }

    // 1. Missing OS boot identity must fall back to synchronous=FULL (and
    // `PRAGMA fullfsync = ON` on macOS).
    {
        let fallback_root = tempfile::tempdir()?;
        let store = Store::open_with_boot_identity(fallback_root.path(), None)?;
        let sync_mode: i64 = store
            .conn
            .query_row("PRAGMA synchronous", [], |row| row.get(0))?;
        assert_eq!(
            sync_mode, 2,
            "missing OS boot identity must fall back to synchronous=FULL (2)"
        );
        assert!(!store.uses_normal_sync());
        #[cfg(target_os = "macos")]
        {
            let fullfsync: i64 = store
                .conn
                .query_row("PRAGMA fullfsync", [], |row| row.get(0))?;
            assert_eq!(
                fullfsync, 1,
                "macOS FULL fallback must set PRAGMA fullfsync=ON"
            );
        }
    }

    let root = tempfile::tempdir()?;
    let state = Arc::new(crate::app::State::new(
        crate::app::Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test-build".into(),
        },
        Store::open(root.path())?,
        crate::config::Config::default(),
        None,
    )?);
    let core = crate::app::Core::new(
        state,
        Arc::new(QuietEvents),
        Arc::new(crate::app::NoopPlatform),
    );
    let id = create(&mut core.state.store.lock(), root.path())?;

    // 2. Inherited non-empty `-wal` at open: when a crashed same-boot
    // predecessor leaves uncheckpointed WAL frames in `threads.sqlite-wal` and
    // a successor opens the store making zero startup writes, the checkpointer
    // must mark itself dirty immediately and flush the inherited WAL within its
    // bounded window even if this process makes zero writes.
    {
        let inherit_root = tempfile::tempdir()?;
        let crash_root = tempfile::tempdir()?;
        let prev_store = Store::open_with_checkpoint_policy(
            inherit_root.path(),
            WalCheckpointPolicy {
                quiet_delay: Duration::from_secs(600),
                max_dirty_window: Duration::from_secs(600),
                ..WalCheckpointPolicy::production()
            },
        )?;
        let reader_pin = rusqlite::Connection::open(inherit_root.path().join("threads.sqlite"))?;
        reader_pin.execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;
        {
            let mut s = prev_store;
            let _ = create(&mut s, inherit_root.path())?;
            drop(s);
        }
        // Snapshot the crashed disk state BEFORE closing `reader_pin` (closing
        // the last SQLite handle cleanly would auto-checkpoint & unlink `-wal`).
        for file in [
            "threads.sqlite",
            "threads.sqlite-wal",
            "remote-control-host-id",
        ] {
            let src = inherit_root.path().join(file);
            if src.exists() {
                std::fs::copy(&src, crash_root.path().join(file))?;
            }
        }
        // Preserve `private_file` owner-only ACLs (required on Windows by
        // `UserOnlySecurity::verify_file_owner_only`) when copying
        // `store-boot-state` into the simulated same-boot crash directory.
        let boot_src = inherit_root.path().join("store-boot-state");
        if boot_src.exists() {
            crate::private_file::write(
                &crash_root.path().join("store-boot-state"),
                &std::fs::read(&boot_src)?,
                "store boot state",
            )?;
        }
        drop(reader_pin);
        let crash_wal = crash_root.path().join("threads.sqlite-wal");
        let wal_len_before = std::fs::metadata(&crash_wal)?.len();
        assert!(
            wal_len_before > 0,
            "simulated crashed predecessor must leave non-empty threads.sqlite-wal"
        );
        let successor = Store::open_with_checkpoint_policy(
            crash_root.path(),
            WalCheckpointPolicy {
                quiet_delay: Duration::from_millis(25),
                max_dirty_window: Duration::from_millis(80),
                initial_retry_backoff: Duration::from_millis(20),
                max_retry_backoff: Duration::from_millis(100),
                busy_timeout: Duration::from_millis(100),
            },
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while successor.background_checkpoints() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            successor.background_checkpoints() >= 1,
            "successor opening a non-empty inherited WAL must checkpoint it automatically with zero new writes"
        );
    }

    // 3. Corrupt `store-boot-state` fails safe by rotating `log_self.generation`
    // on reopen, and on macOS `PRAGMA checkpoint_fullfsync = ON` (while
    // `PRAGMA fullfsync = OFF` once `NORMAL` is armed).
    {
        let boot_root = tempfile::tempdir()?;
        let gen_before = {
            let store = Store::open(boot_root.path())?;
            #[cfg(target_os = "macos")]
            {
                let fullfsync: i64 = store
                    .conn
                    .query_row("PRAGMA fullfsync", [], |row| row.get(0))?;
                let ckpt_fullfsync: i64 =
                    store
                        .conn
                        .query_row("PRAGMA checkpoint_fullfsync", [], |row| row.get(0))?;
                assert_eq!(fullfsync, 0);
                assert_eq!(
                    ckpt_fullfsync, 1,
                    "macOS must enable PRAGMA checkpoint_fullfsync = ON so checkpoints issue F_FULLFSYNC"
                );
            }
            crate::log::generation(&store.conn)?
        };
        std::fs::write(boot_root.path().join(BOOT_STATE_FILE), b"corrupt-garbage\n")?;
        let reopened = Store::open(boot_root.path())?;
        let gen_after = crate::log::generation(&reopened.conn)?;
        assert_ne!(
            gen_after, gen_before,
            "corrupt store-boot-state must fail safe and rotate log_self.generation"
        );
    }

    // 4. `run_passive_checkpoint` rejects SQLite's `(-1, -1)` non-WAL sentinel
    // as incomplete instead of treating `-1 == -1` as done.
    {
        let del_root = tempfile::tempdir()?;
        let conn = rusqlite::Connection::open(del_root.path().join("delete.sqlite"))?;
        let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
        assert_eq!(mode.to_ascii_lowercase(), "delete");
        assert!(
            !crate::store::run_passive_checkpoint(&conn, Duration::from_secs(1))?,
            "run_passive_checkpoint must treat (-1, -1) non-WAL sentinel as incomplete"
        );
    }

    // 5. Partial-checkpoint shutdown durability fallback: when a read-only
    // connection pins the WAL so `PASSIVE` returns partial during
    // `checkpoint_for_shutdown()`, syncing both `-wal` and `threads.sqlite`
    // directly while fenced (`PRAGMA query_only = ON`, zero active writers)
    // still marks `store-boot-state = clean` so graceful quits do not trigger
    // unnecessary full-fleet log rotations on the next boot.
    {
        let pin_root = tempfile::tempdir()?;
        let mut store = Store::open_with_checkpoint_policy(
            pin_root.path(),
            WalCheckpointPolicy {
                quiet_delay: Duration::from_secs(600),
                max_dirty_window: Duration::from_secs(600),
                ..WalCheckpointPolicy::production()
            },
        )?;
        let _ = create(&mut store, pin_root.path())?;
        let reader_pin = rusqlite::Connection::open_with_flags(
            pin_root.path().join("threads.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        reader_pin.execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;
        let _ = create(&mut store, pin_root.path())?;
        store.checkpoint_for_shutdown();
        drop(reader_pin);
        let boot_text = std::fs::read_to_string(pin_root.path().join(BOOT_STATE_FILE))?;
        assert_eq!(
            boot_text.lines().nth(2),
            Some("clean"),
            "graceful shutdown with pinned reader must sync WAL+DB and record clean boot state, got: {boot_text:?}"
        );
    }

    // 6. Same-boot `open` marker reuse: reopening a store whose
    // `store-boot-state` is already `(same_boot, open)` must still durably
    // rewrite/flush the marker before arming `NORMAL` (never skipping the
    // persistence barrier on an interrupted prior rename).
    {
        let reuse_root = tempfile::tempdir()?;
        let boot = BootIdentity::Uuid("same-boot-reuse".into());
        let first = Store::open_with_boot_identity(reuse_root.path(), Some(boot.clone()))?;
        drop(first);
        // Remove owner write permission on `store-boot-state` parent? Instead
        // verify a fresh atomic write occurs (on Unix inode changes when
        // replaced via temp file + rename; on all OSes verify the file stays
        // valid and `Store::open` arms `NORMAL`).
        let marker_path = reuse_root.path().join(BOOT_STATE_FILE);
        assert!(marker_path.exists());
        #[cfg(unix)]
        let ino_before = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(&marker_path)?.ino()
        };
        let second = Store::open_with_boot_identity(reuse_root.path(), Some(boot))?;
        assert!(second.uses_normal_sync());
        assert!(marker_path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ino_after = std::fs::metadata(&marker_path)?.ino();
            assert_ne!(
                ino_after, ino_before,
                "reopening a same-boot open marker must rewrite and flush via private_file::write rather than skipping"
            );
        }
    }

    // 7. `ForkConnection::of` must reject forks even AFTER
    // `checkpoint_for_shutdown()` has dropped `self.conn.checkpointer`.
    core.state.store.lock().checkpoint_for_shutdown();
    let fork_err = crate::fork::execute(&core, id, None).await.expect_err(
        "fork::execute must be refused after checkpoint_for_shutdown drops checkpointer",
    );
    assert!(
        format!("{fork_err:#}").contains("shutting down"),
        "expected shutdown fence error, got: {fork_err:#}"
    );
    Ok(())
}

/// End-to-end convergence proof across a simulated power-loss WAL tail drop +
/// OS reboot against BOTH an **actual peer `Store`** (`replica::apply_snapshot`
/// + `replica::apply` with permanent deletion tombstones) AND a **real phone
/// `river_pilot_sync::Client` + SQLite `Cache`**:
/// 1. Hub commits & checkpoints `T1` and `T_del` + warp `W_del`, then
///    permanently deletes `T_del` (`delete_thread`) and dissolves `W_del`
///    (`delete_warp`) — both flush WAL durably so a power cut can never
///    resurrect a thread or warp whose permanent tombstone peers already stored.
/// 2. Hub writes uncheckpointed WAL commits (`T2`, updated `T1` title/item,
///    plus extra commits advancing `log::head` well ahead of post-reboot `seq`
///    values).
/// 3. Both an actual linked peer `Core` (`replica::apply_snapshot` + permanent
///    `threadDeleted` tombstone) and a real phone `river_pilot_sync::Client`
///    sync those changes and hold cursors `(G1, seq_ahead)`.
/// 4. Hub crashes before checkpoint, drops the unsynced WAL tail past the
///    synced deletion prefix, and reboots under a new `BootIdentity`
///    (`boot-b != boot-a`). `Store::open` rotates `log_self.generation`
///    (`G2 != G1`) via `log::forget(&tx)` while `T_del` stays durably deleted
///    and `W_del` stays durably dissolved.
/// 5. Hub writes new post-reboot changes (`T3`, new `T1` title & item) whose
///    `seq` values are strictly `<= seq_ahead`.
/// 6. Both the actual peer `Store` (receiving `rebase: true` and applying full
///    snapshot rebase), the phone `Client` (via `announced()` -> `rebase: true`
///    -> cache wipe & re-bootstrap), and desktop `SnapshotSince` converge to
///    Hub's exact post-reboot state (`T1` + `T3`, rolled-back `T2` gone,
///    `T_del` consistently deleted with zero resurrection or tombstone
///    divergence, and nothing skipped).
#[tokio::test]
async fn peer_and_phone_cursors_converge_after_power_loss_wal_rollback() -> Result<()> {
    struct QuietEvents;
    impl crate::app::Events for QuietEvents {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }

    let make_core = |root: &std::path::Path, boot: &str| -> Result<crate::app::Core> {
        let store = Store::open_with_checkpoint_policy_and_boot(
            root,
            WalCheckpointPolicy {
                quiet_delay: Duration::from_secs(600),
                max_dirty_window: Duration::from_secs(600),
                ..WalCheckpointPolicy::production()
            },
            Some(BootIdentity::Uuid(boot.into())),
        )?;
        let state = Arc::new(crate::app::State::new(
            crate::app::Install {
                root: root.to_path_buf(),
                resource_dir: root.to_path_buf(),
                system_config_dir: root.to_path_buf(),
                version: "test-build".into(),
            },
            store,
            crate::config::Config::default(),
            None,
        )?);
        Ok(crate::app::Core::new(
            state,
            Arc::new(QuietEvents),
            Arc::new(crate::app::NoopPlatform),
        ))
    };

    async fn pump_phone(
        client: &mut river_pilot_sync::client::Client,
        hub: &crate::app::Core,
    ) -> Result<bool> {
        let mut saw_rebase = false;
        for _ in 0..64 {
            let Some(call) = client.next_call()? else {
                break;
            };
            let args = serde_json::to_value(&call)?;
            let reply = crate::sync::answer(hub, call.name(), args).await?;
            if reply["rebase"] == true {
                saw_rebase = true;
            }
            client.reply(&call, &serde_json::to_string(&reply)?)?;
        }
        Ok(saw_rebase)
    }

    let snapshot_from_replica_boot = |hub: &crate::app::Core, boot: &Value| -> Result<Value> {
        let threads: Vec<Value> = boot["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["tbl"] == "thread")
            .filter_map(|e| e["row"].get("thread").cloned())
            .collect();
        let store = hub.state.store.lock();
        Ok(json!({
            "threads": threads,
            "needsHuman": [],
            "repoUrls": {},
            "warps": store.warps()?,
            "dissolvedWarps": store.dissolved_warps()?,
        }))
    };

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let reboot_root = tempfile::tempdir()?;
    let phone_dir = tempfile::tempdir()?;

    // 1. Open Hub on `boot-a`, commit `T1`, `T_del`, and warp `W_del`, then
    // checkpoint cleanly into `threads.sqlite`.
    let hub = make_core(hub_root.path(), "power-loss-boot-a")?;
    let hub_host = hub.state.store.lock().host.clone();
    let t1 = create(&mut hub.state.store.lock(), hub_root.path())?;
    let t_del = create(&mut hub.state.store.lock(), hub_root.path())?;
    let w_del = {
        let mut store = hub.state.store.lock();
        let mut row = store.thread(&t1)?;
        row.title = "Survives power cut".into();
        store.save_thread(&row)?;
        store.event(&json!({
            "threadId": t1,
            "kind": "item",
            "item": {
                "id": "item-survives",
                "threadId": t1,
                "kind": "user",
                "state": "complete",
                "text": "durable before power cut"
            }
        }))?;
        let mut del_row = store.thread(&t_del)?;
        del_row.placement = Placement::Retired;
        store.save_thread(&del_row)?;
        let warp = store.create_warp("To dissolve")?;
        assert!(store.checkpoint_wal_passive(Duration::from_secs(5))?);
        warp.id
    };

    // Pin a reader so WAL frames written after this point stay in `-wal`
    // (uncheckpointed into `threads.sqlite`).
    let reader_pin = rusqlite::Connection::open(hub_root.path().join("threads.sqlite"))?;
    reader_pin.execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;

    // Permanently delete `t_del` and dissolve `w_del` WITHOUT checkpointing:
    // both MUST durably sync WAL (`sync_wal_durable()`) before returning, so a
    // power cut preserving the synced WAL prefix never resurrects them.
    let (deleted_thread_row, synced_wal_len) = {
        let mut store = hub.state.store.lock();
        let syncs_before = store.wal_sync_count();
        let deleted = store.delete_thread(&t_del)?;
        let syncs_after_del = store.wal_sync_count();
        assert!(
            syncs_after_del > syncs_before,
            "delete_thread must durably sync WAL before returning"
        );
        let _ = store.delete_warp(&w_del)?;
        assert!(
            store.wal_sync_count() > syncs_after_del,
            "delete_warp must durably sync WAL before returning"
        );
        let wal_len = std::fs::metadata(hub_root.path().join("threads.sqlite-wal"))?.len();
        (deleted, wal_len)
    };
    assert!(synced_wal_len > 32, "expected non-empty synced WAL prefix");

    // Snapshot the exact synced disk state that survives a power cut:
    // `threads.sqlite` + synced prefix of `threads.sqlite-wal` (through
    // `delete_thread` / `delete_warp`) + `store-boot-state` (`boot-a`, `open`).
    for file in ["threads.sqlite", "remote-control-host-id"] {
        let src = hub_root.path().join(file);
        if src.exists() {
            std::fs::copy(&src, reboot_root.path().join(file))?;
        }
    }
    let wal_prefix_bytes = std::fs::read(hub_root.path().join("threads.sqlite-wal"))?
        [..synced_wal_len as usize]
        .to_vec();
    std::fs::write(
        reboot_root.path().join("threads.sqlite-wal"),
        &wal_prefix_bytes,
    )?;
    crate::private_file::write(
        &reboot_root.path().join(BOOT_STATE_FILE),
        &std::fs::read(hub_root.path().join(BOOT_STATE_FILE))?,
        "store boot state",
    )?;

    // 2. Write FURTHER uncheckpointed & unsynced WAL commits after the synced
    // deletion prefix: `T2`, update `T1` title + item, plus extra commits so
    // pre-crash `log::head` is strictly larger than the post-reboot `log::head`
    // (forcing integer seq overlap after rollback).
    let t2 = create(&mut hub.state.store.lock(), hub_root.path())?;
    {
        let mut store = hub.state.store.lock();
        let mut row2 = store.thread(&t2)?;
        row2.title = "Rolled back by power cut".into();
        store.save_thread(&row2)?;
        let mut row1 = store.thread(&t1)?;
        row1.title = "Rolled back title".into();
        store.save_thread(&row1)?;
        store.event(&json!({
            "threadId": t1,
            "kind": "item",
            "item": {
                "id": "item-rolled-back",
                "threadId": t1,
                "kind": "user",
                "state": "complete",
                "text": "unsynced before power cut"
            }
        }))?;
        for n in 0..20 {
            let mut r = store.thread(&t2)?;
            r.title = format!("Rolled back by power cut #{n}");
            store.save_thread(&r)?;
        }
    }
    let _ = crate::projector::backfill(&hub)?;
    crate::turn_rows::catch_up(&hub, &t1)?;

    let (gen_before, head_before) = {
        let store = hub.state.store.lock();
        (
            crate::log::generation(&store.conn)?,
            crate::log::head(&store.conn)?.0,
        )
    };

    // 3. Deliver the pre-crash state (including the permanent tombstone for
    // `t_del` and the unsynced `T2` + `T1` title) into an ACTUAL peer `Store`
    // AND a real phone `river_pilot_sync::Client`.
    let peer = make_core(peer_root.path(), "peer-boot")?;
    let peer_boot = crate::sync::replica(
        &hub.state.store.lock(),
        &crate::sync::ReplicaArgs {
            boot: Some(String::new()),
            ..Default::default()
        },
    )?;
    let peer_gen = peer_boot["generation"].as_str().unwrap().to_owned();
    let peer_seq = peer_boot["through"].as_i64().unwrap();
    assert_eq!(peer_gen, gen_before);
    let pre_crash_snap = snapshot_from_replica_boot(&hub, &peer_boot)?;
    crate::replica::apply_snapshot(&peer, &hub_host, &pre_crash_snap)?;
    // Also deliver the live permanent `threadDeleted` announcement to `peer`.
    crate::replica::apply(
        &peer,
        &hub_host,
        "river-pilot-event",
        &crate::client_view::event(&json!({
            "kind": "thread",
            "threadId": t_del,
            "thread": deleted_thread_row,
        })),
    )?;
    {
        let ps = peer.state.store.lock();
        assert_eq!(ps.thread(&t1)?.title, "Rolled back title");
        assert!(ps.find_thread(&t2)?.is_some());
        assert!(
            ps.deleted(&t_del)?,
            "peer store must hold permanent tombstone for t_del before power cut"
        );
        assert!(ps.dissolved_warps()?.contains(&w_del));
    }

    let phone_cache = river_pilot_sync::cache::Cache::open(
        &phone_dir.path().join("phone-cache.sqlite"),
        "hub-host",
        64 << 20,
        20,
    )?;
    let mut phone = river_pilot_sync::client::Client::new(
        phone_cache,
        river_pilot_sync::client::Policy {
            wanted: 20,
            first_page: 60 * 1024,
            page: 60 * 1024,
        },
    );
    phone.open(&t1, 1)?;
    let _ = pump_phone(&mut phone, &hub).await?;
    let phone_meta_before = phone.cache.meta()?;
    assert_eq!(
        phone_meta_before.generation.as_deref(),
        Some(gen_before.as_str())
    );
    let phone_cursor_before = phone_meta_before.cursor.expect("phone bootstrapped");
    let phone_dir_before: std::collections::BTreeMap<String, String> = phone
        .cache
        .rows("directory")?
        .into_iter()
        .map(|(k, _, body)| {
            let v: Value = serde_json::from_str(&body).unwrap();
            (
                k,
                v["body"]["title"]
                    .as_str()
                    .unwrap_or_else(|| panic!("directory row missing body.title: {body}"))
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(
        phone_dir_before.get(&t1).map(String::as_str),
        Some("Rolled back title")
    );
    assert!(phone_dir_before.contains_key(&t2));
    assert!(!phone_dir_before.contains_key(&t_del));
    let phone_turns_before = phone.cache.turns(&t1)?;
    assert!(
        phone_turns_before
            .iter()
            .any(|body| body.contains("item-rolled-back")),
        "phone must hold the uncheckpointed item before power cut"
    );

    // 4. Simulate sudden power cut (discard unsynced WAL tail past synced
    // deletion prefix) and OS reboot (`boot-b != boot-a`).
    drop(reader_pin);
    hub.state.agent.shutdown();
    drop(hub);

    let restarted = make_core(reboot_root.path(), "power-loss-boot-b")?;
    let gen_after = crate::log::generation(&restarted.state.store.lock().conn)?;
    assert_ne!(
        gen_after, gen_before,
        "unclean OS reboot must rotate log_self.generation"
    );
    {
        let store = restarted.state.store.lock();
        assert!(
            store.find_thread(&t2)?.is_none(),
            "T2 rolled back on power cut"
        );
        assert_eq!(store.thread(&t1)?.title, "Survives power cut");
        assert!(
            store.deleted(&t_del)?,
            "durably synced delete_thread must NOT resurrect after power cut"
        );
        assert!(
            store.dissolved_warps()?.contains(&w_del),
            "durably synced delete_warp must NOT resurrect after power cut"
        );
    }

    // 5. Write NEW post-restart changes on Hub (`T3` + updated `T1` title &
    // item) with fewer log entries than pre-crash so `new_head <= head_before`.
    let t3 = create(&mut restarted.state.store.lock(), reboot_root.path())?;
    {
        let mut store = restarted.state.store.lock();
        let mut row3 = store.thread(&t3)?;
        row3.title = "Written after power-cut reboot".into();
        store.save_thread(&row3)?;
        let mut row1 = store.thread(&t1)?;
        row1.title = "Post-reboot title".into();
        store.save_thread(&row1)?;
        store.event(&json!({
            "threadId": t1,
            "kind": "item",
            "item": {
                "id": "item-post-reboot",
                "threadId": t1,
                "kind": "user",
                "state": "complete",
                "text": "fresh write after reboot"
            }
        }))?;
    }
    let _ = crate::projector::backfill(&restarted)?;
    crate::turn_rows::catch_up(&restarted, &t1)?;
    let head_after = crate::log::head(&restarted.state.store.lock().conn)?.0;
    assert!(
        head_after <= head_before && head_after <= phone_cursor_before,
        "test must exercise post-reboot seq <= pre-crash cursor ({head_after} vs {head_before}/{phone_cursor_before})"
    );

    // 6a. Actual peer `Store` reconnects with stale cursor `(gen_before,
    // peer_seq)` -> receives `{"rebase": true}`, re-bootstraps, and applies
    // the full post-reboot snapshot into `peer`'s real SQLite `Store`.
    let peer_tail = crate::sync::replica(
        &restarted.state.store.lock(),
        &crate::sync::ReplicaArgs {
            generation: peer_gen.clone(),
            after: Some(peer_seq),
            ..Default::default()
        },
    )?;
    assert_eq!(
        peer_tail["rebase"], true,
        "peer replica cursor from pre-reboot generation must rebase: {peer_tail}"
    );
    let peer_reboot = crate::sync::replica(
        &restarted.state.store.lock(),
        &crate::sync::ReplicaArgs {
            boot: Some(String::new()),
            ..Default::default()
        },
    )?;
    assert_eq!(peer_reboot["generation"].as_str(), Some(gen_after.as_str()));
    let post_reboot_snap = snapshot_from_replica_boot(&restarted, &peer_reboot)?;
    crate::replica::apply_snapshot(&peer, &hub_host, &post_reboot_snap)?;
    {
        let ps = peer.state.store.lock();
        let live_peer_titles: std::collections::BTreeMap<String, String> = ps
            .threads()?
            .into_iter()
            .filter(|t| t.host == hub_host && !t.deleted)
            .map(|t| (t.id, t.title))
            .collect();
        assert_eq!(
            live_peer_titles,
            std::collections::BTreeMap::from([
                (t1.clone(), "Post-reboot title".into()),
                (t3.clone(), "Written after power-cut reboot".into()),
            ]),
            "actual peer Store must converge to exact post-reboot live threads with T2 dropped and T3 present"
        );
        assert!(
            ps.find_thread(&t2)?.is_none(),
            "rolled-back T2 must be removed from peer Store"
        );
        assert!(
            ps.deleted(&t_del)?,
            "t_del must match Hub's durable deletion on actual peer Store with zero tombstone divergence"
        );
        assert!(ps.dissolved_warps()?.contains(&w_del));
    }

    // 6b. Phone `Client` receives the post-reboot `Announcer` head notice
    // `(gen_after, head_after)` (where `head_after <= phone_cursor_before`) ->
    // MUST still trigger a pull, receive `{"rebase": true}`, wipe its stale
    // SQLite cache, and converge to exact `{T1, T3}` + `"item-post-reboot"`.
    let mut announcer = crate::sync::Announcer::default();
    let notice = announcer
        .due(&restarted.state.reader.lock().conn, true)?
        .expect("announcer emits post-reboot head");
    assert_eq!(notice["generation"].as_str(), Some(gen_after.as_str()));
    phone.announced(
        notice["generation"].as_str().unwrap(),
        notice["head"].as_i64().unwrap(),
    )?;
    let saw_rebase = pump_phone(&mut phone, &restarted).await?;
    assert!(
        saw_rebase,
        "phone sync client must receive rebase=true after hub generation rotation"
    );
    let phone_meta_after = phone.cache.meta()?;
    assert_eq!(
        phone_meta_after.generation.as_deref(),
        Some(gen_after.as_str())
    );
    let phone_dir_after: std::collections::BTreeMap<String, String> = phone
        .cache
        .rows("directory")?
        .into_iter()
        .map(|(k, _, body)| {
            let v: Value = serde_json::from_str(&body).unwrap();
            (
                k,
                v["body"]["title"]
                    .as_str()
                    .unwrap_or_else(|| panic!("directory row missing body.title: {body}"))
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(
        phone_dir_after,
        std::collections::BTreeMap::from([
            (t1.clone(), "Post-reboot title".into()),
            (t3.clone(), "Written after power-cut reboot".into()),
        ]),
        "phone directory cache must converge to exact post-reboot hub state with T2 gone and T3 present"
    );
    let phone_turns_after = phone.cache.turns(&t1)?;
    assert!(
        phone_turns_after
            .iter()
            .any(|body| body.contains("item-post-reboot")),
        "phone must receive post-reboot item even though its seq <= pre-crash cursor"
    );
    assert!(
        !phone_turns_after
            .iter()
            .any(|body| body.contains("item-rolled-back")),
        "phone must drop rolled-back item after rebase"
    );

    // 6c. Desktop `SnapshotSince` with stale pre-reboot cursor also rebases.
    assert!(
        restarted
            .state
            .reader
            .lock()
            .threads_since(&gen_before, peer_seq, &[], 5_000_000, 2 << 20)?
            .is_none(),
        "desktop SnapshotSince cursor from pre-reboot generation must rebase"
    );

    peer.state.agent.shutdown();
    restarted.state.agent.shutdown();
    Ok(())
}

/// Ensures no `#[cfg(test)]` `PRAGMA synchronous` override can sneak back into
/// production Rust sources (guaranteeing production and tests run identical
/// SQLite WAL durability settings). Includes negative cases proving the check
/// fails if an override is introduced.
#[test]
fn no_cfg_test_synchronous_pragma_divergence() -> Result<()> {
    fn check_source(rel: &str, src: &str) -> Vec<String> {
        let sync_re =
            regex::Regex::new(r#"(?i)pragma_update\([^)]*"synchronous"|PRAGMA\s+synchronous"#)
                .unwrap();
        let cfg_test_re = regex::Regex::new(r"#\[cfg\([^\]]*test").unwrap();
        let lines: Vec<&str> = src.lines().collect();
        let mut hits = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            if !sync_re.is_match(line) {
                continue;
            }
            let start = idx.saturating_sub(6);
            let window = lines[start..=idx].join("\n");
            if cfg_test_re.is_match(&window) {
                hits.push(format!(
                    "{rel}:{}: PRAGMA synchronous must never diverge under #[cfg(test)]",
                    idx + 1
                ));
            }
        }
        hits
    }

    // Negative tests: prove both `pragma_update` and raw SQL overrides are caught.
    assert_eq!(
        check_source(
            "store.rs",
            "#[cfg(test)]\nconn.pragma_update(None, \"synchronous\", \"NORMAL\")?;",
        )
        .len(),
        1
    );
    assert_eq!(
        check_source(
            "fork.rs",
            "#[cfg(test)]\nconn.execute_batch(\"PRAGMA synchronous = NORMAL;\")?;",
        )
        .len(),
        1
    );

    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                walk(&path, out)?;
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
                let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if name.ends_with("_tests.rs") || name.ends_with("_test.rs") || name == "tests.rs" {
                    continue;
                }
                out.push(path);
            }
        }
        Ok(())
    }

    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root");
    let mut files = Vec::new();
    for rel_root in [
        "crates/core/src",
        "crates/daemon/src",
        "crates/net/src",
        "apps/desktop/src-tauri/src",
    ] {
        walk(&workspace.join(rel_root), &mut files)?;
    }
    let mut violations = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(workspace)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let src = std::fs::read_to_string(&path)?;
        violations.extend(check_source(&rel, &src));
    }
    assert!(
        violations.is_empty(),
        "Found #[cfg(test)] PRAGMA synchronous override(s):\n  {}",
        violations.join("\n  ")
    );
    Ok(())
}

/// Verifies that `private_file::write` (used to durably publish
/// `store-boot-state` via directory fsync on Unix and POSIX-semantic
/// `fs_err::rename` + destination `sync_all` on Windows) creates, atomically
/// replaces across `open -> clean -> open` transitions — including while
/// another handle holds the target file open for reading — preserves private
/// permissions/ACLs, and leaves no stray staging `.tmp` files behind.
#[test]
fn private_file_write_persists_and_replaces_boot_state_cleanly() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(BOOT_STATE_FILE);
    for payload in [
        b"v1\nuuid:boot-1\nopen\n".as_slice(),
        b"v1\nuuid:boot-1\nclean\n".as_slice(),
        b"v1\nuuid:boot-2\nopen\n".as_slice(),
    ] {
        let held_reader = path
            .exists()
            .then(|| std::fs::File::open(&path))
            .transpose()?;
        crate::private_file::write(&path, payload, "store boot state")?;
        drop(held_reader);
        let read_back = crate::private_file::read(&path, "store boot state")?
            .expect("boot state must exist after write");
        assert_eq!(read_back.as_slice(), payload);
    }
    let entries: Vec<String> = std::fs::read_dir(dir.path())?
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries,
        vec![BOOT_STATE_FILE.to_owned()],
        "private_file::write must leave no stray staging files behind"
    );
    Ok(())
}

/// Seeds `count` dense retired threads with the same `threads`, `workspaces`,
/// `journal`, `log`, `items`, and `maintenance` rows that `count` sequential
/// `store.create()` calls plus the dense-retired batch produce, committed in a
/// single write transaction instead of `count` separate WAL commits.
fn seed_dense_retired_threads(store: &mut Store, count: usize) -> Result<()> {
    let mut workspace = Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    workspace.observed_at = store.now()?;
    let workspace_json = serde_json::to_string(&workspace)?;
    let start_pos = store.next_position()?;
    let now = store.now()?;
    let mut template = store.new_thread(&Uuid::new_v4().to_string(), "Retired 0", &workspace)?;
    template.last_used_at = now;
    {
        let tx = store.conn.write_transaction()?;
        let mut ins_thread = tx.prepare_cached("INSERT INTO threads VALUES(?1,?2)")?;
        let mut ins_workspace =
            tx.prepare_cached("INSERT INTO workspaces(thread_id,body) VALUES(?1,?2)")?;
        let mut ins_journal = tx.prepare_cached(
            "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'created',?2,?3)",
        )?;
        for i in 0..count {
            let id = Uuid::new_v4().to_string();
            let title = format!("Retired {i}");
            template.id.clone_from(&id);
            template.title.clone_from(&title);
            template.position = start_pos + i as i64;
            let body = serde_json::to_string(&template)?;
            ins_thread.execute(params![&id, &body])?;
            ins_workspace.execute(params![&id, &workspace_json])?;
            ins_journal.execute(params![&id, &title, &workspace_json])?;
        }
        drop((ins_thread, ins_workspace, ins_journal));
        tx.commit()?;
    }
    store.conn.execute_batch(
        "UPDATE threads SET body=json_set(body,'$.placement','retired','$.position',rowid-1);
         INSERT INTO items SELECT id,'item-'||id,json_object('id','item-'||id,'threadId',id,'kind','assistant','state','complete','text','x'),1 FROM threads;
         DELETE FROM maintenance WHERE task='retired_spacing';",
    )?;
    Ok(())
}

#[test]
fn seed_dense_retired_threads_matches_create_loop() -> Result<()> {
    let count = 8_usize;
    let dir_loop = tempfile::tempdir()?;
    let dir_batch = tempfile::tempdir()?;

    let mut store_loop = Store::open(dir_loop.path())?;
    for i in 0..count {
        let id = Uuid::new_v4().to_string();
        store_loop.create(
            &id,
            &format!("Retired {i}"),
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
    }
    store_loop.conn.execute_batch(
        "UPDATE threads SET body=json_set(body,'$.placement','retired','$.position',rowid-1);
         INSERT INTO items SELECT id,'item-'||id,json_object('id','item-'||id,'threadId',id,'kind','assistant','state','complete','text','x'),1 FROM threads;
         DELETE FROM maintenance WHERE task='retired_spacing';",
    )?;

    let mut store_batch = Store::open(dir_batch.path())?;
    seed_dense_retired_threads(&mut store_batch, count)?;

    #[derive(Debug, PartialEq)]
    struct SeedSnapshot {
        threads: Vec<(String, i64, String, i64)>,
        workspaces: i64,
        journal: Vec<(String, String)>,
        items: i64,
        log_shape: Vec<(String, i64, i64)>,
        log_threads_latest: i64,
        log_items_latest: i64,
        maintenance: Vec<(String, i64)>,
    }

    let snapshot = |store: &Store| -> Result<SeedSnapshot> {
        let threads: Vec<_> = store
            .conn
            .prepare(
                "SELECT json_extract(body,'$.title'), json_extract(body,'$.position'), \
                 json_extract(body,'$.placement'), json_extract(body,'$.rev') \
                 FROM threads ORDER BY rowid",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let workspaces: i64 = store
            .conn
            .query_row("SELECT count(*) FROM workspaces", [], |r| r.get(0))?;
        let journal: Vec<_> = store
            .conn
            .prepare("SELECT kind, text FROM journal ORDER BY rowid")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let items: i64 = store
            .conn
            .query_row("SELECT count(*) FROM items", [], |r| r.get(0))?;
        let log_shape: Vec<_> = store
            .conn
            .prepare(
                "SELECT tbl, owned, count(*) FROM log GROUP BY tbl, owned ORDER BY tbl, owned",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let log_threads_latest: i64 =
            store
                .conn
                .query_row("SELECT count(*) FROM log_threads_latest", [], |r| r.get(0))?;
        let log_items_latest: i64 =
            store
                .conn
                .query_row("SELECT count(*) FROM log_items_latest", [], |r| r.get(0))?;
        let maintenance: Vec<_> = store
            .conn
            .prepare("SELECT task, done FROM maintenance ORDER BY task")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(SeedSnapshot {
            threads,
            workspaces,
            journal,
            items,
            log_shape,
            log_threads_latest,
            log_items_latest,
            maintenance,
        })
    };

    assert_eq!(snapshot(&store_loop)?, snapshot(&store_batch)?);
    Ok(())
}

#[test]
fn retired_spacing_pass_spaces_dense_positions_and_rereopening_writes_zero() -> Result<()> {
    let root = tempfile::tempdir()?;
    let count = 2850;
    let order_before: Vec<String> = {
        let mut store = Store::open(root.path())?;
        seed_dense_retired_threads(&mut store, count)?;
        let dense: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM threads t1 JOIN threads t2 ON \
             json_extract(t2.body,'$.position') = json_extract(t1.body,'$.position') + 1 \
             WHERE json_extract(t1.body,'$.placement')='retired' \
             AND json_extract(t2.body,'$.placement')='retired')",
            [],
            |row| row.get(0),
        )?;
        assert!(dense, "positions should be dense before spacing");
        store
            .conn
            .prepare("SELECT id FROM threads WHERE json_extract(body,'$.placement')='retired' ORDER BY json_extract(body,'$.position'), id")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let store = Store::open(root.path())?;
    let retired: Vec<_> = store
        .threads()?
        .into_iter()
        .filter(|t| t.placement == Placement::Retired)
        .collect();
    assert_eq!(retired.len(), count);
    for pair in retired.windows(2) {
        assert!(
            pair[1].position - pair[0].position >= crate::warps::RETIRED_GAP,
            "gap between {} and {} is {} (expected >= {})",
            pair[0].position,
            pair[1].position,
            pair[1].position - pair[0].position,
            crate::warps::RETIRED_GAP,
        );
    }
    let order_after: Vec<String> = retired.iter().map(|t| t.id.clone()).collect();
    assert_eq!(
        order_before, order_after,
        "spacing must preserve the original dense order"
    );
    let positions_before: Vec<(String, i64)> =
        retired.iter().map(|t| (t.id.clone(), t.position)).collect();
    let log_before: i64 = store
        .conn
        .query_row("SELECT count(*) FROM log", [], |row| row.get(0))?;
    drop(store);
    let store = Store::open(root.path())?;
    let retired_after: Vec<_> = store
        .threads()?
        .into_iter()
        .filter(|t| t.placement == Placement::Retired)
        .collect();
    let positions_after: Vec<(String, i64)> = retired_after
        .iter()
        .map(|t| (t.id.clone(), t.position))
        .collect();
    assert_eq!(
        positions_before, positions_after,
        "second open must not rewrite any positions"
    );
    let log_after: i64 = store
        .conn
        .query_row("SELECT count(*) FROM log", [], |row| row.get(0))?;
    assert_eq!(
        log_after - log_before,
        0,
        "second open must write 0 new log rows"
    );
    Ok(())
}

#[test]
fn boot_identity_uses_kernel_uuid_and_distinguishes_reboots() {
    let current = BootIdentity::current().expect("OS must report a kernel boot UUID");
    assert!(current.same_boot(&current));
    let other = BootIdentity::Uuid("00000000-0000-0000-0000-000000000000".into());
    assert!(!current.same_boot(&other));
}

/// Proves that `with_durable_commit` (used by `delete_thread`, `delete_warp`,
/// and `peers::receive_outbox_with_policy`) elevates SQLite to
/// `PRAGMA synchronous = FULL` (+ `PRAGMA fullfsync = ON` on macOS) *before*
/// committing — so SQLite flushes `-wal` before updating `-shm` visibility to
/// any independent reader connection — and unconditionally restores `NORMAL`
/// (and `fullfsync = OFF` on macOS) afterward, including on error.
#[tokio::test]
async fn durable_commit_elevates_to_full_before_readers_observe_and_covers_outbox() -> Result<()> {
    struct QuietEvents;
    impl crate::app::Events for QuietEvents {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let store = Store::open_with_checkpoint_policy(
        root.path(),
        WalCheckpointPolicy {
            quiet_delay: Duration::from_secs(600),
            max_dirty_window: Duration::from_secs(600),
            ..WalCheckpointPolicy::production()
        },
    )?;
    let state = Arc::new(crate::app::State::new(
        crate::app::Install {
            root: root.path().to_path_buf(),
            resource_dir: root.path().to_path_buf(),
            system_config_dir: root.path().to_path_buf(),
            version: "test-build".into(),
        },
        store,
        crate::config::Config::default(),
        None,
    )?);
    let core = crate::app::Core::new(
        state,
        Arc::new(QuietEvents),
        Arc::new(crate::app::NoopPlatform),
    );
    let reader = rusqlite::Connection::open_with_flags(
        root.path().join("threads.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;

    // 1. Inside `with_durable_commit`, SQLite runs `synchronous = FULL` (2)
    // (and `fullfsync = 1` on macOS) before commit; an independent reader
    // cannot observe uncommitted writes until SQLite's durable FULL commit
    // completes; afterward `synchronous` is restored to `NORMAL` (1).
    let thread_id = create(&mut core.state.store.lock(), root.path())?;
    {
        let mut store = core.state.store.lock();
        let mut row = store.thread(&thread_id)?;
        row.placement = Placement::Retired;
        store.save_thread(&row)?;

        store.with_durable_commit(|store| {
            let sync_inside: i64 = store
                .conn
                .pragma_query_value(None, "synchronous", |r| r.get(0))?;
            assert_eq!(
                sync_inside, 2,
                "must elevate to synchronous=FULL inside durable commit"
            );
            #[cfg(target_os = "macos")]
            {
                let ff: i64 = store
                    .conn
                    .pragma_query_value(None, "fullfsync", |r| r.get(0))?;
                assert_eq!(ff, 1, "macOS must enable fullfsync inside durable commit");
            }
            let tx = store.conn.write_transaction()?;
            tx.execute(
                "UPDATE threads SET body=json_set(body,'$.title','Mid-durable-tx') WHERE id=?1",
                [&thread_id],
            )?;
            let reader_title: String = reader.query_row(
                "SELECT json_extract(body,'$.title') FROM threads WHERE id=?1",
                [&thread_id],
                |r| r.get(0),
            )?;
            assert_ne!(
                reader_title, "Mid-durable-tx",
                "independent reader must never observe writes before FULL tx.commit() flushes WAL"
            );
            tx.commit()?;
            Ok(())
        })?;
        let sync_after: i64 = store
            .conn
            .pragma_query_value(None, "synchronous", |r| r.get(0))?;
        assert_eq!(
            sync_after, 1,
            "must restore synchronous=NORMAL after durable commit"
        );
        #[cfg(target_os = "macos")]
        {
            let ff: i64 = store
                .conn
                .pragma_query_value(None, "fullfsync", |r| r.get(0))?;
            assert_eq!(ff, 0, "macOS must clear fullfsync after durable commit");
        }

        // Error path also restores `synchronous = NORMAL`.
        let err: Result<()> = store.with_durable_commit(|_| anyhow::bail!("injected error"));
        assert!(err.is_err());
        let sync_after_err: i64 = store
            .conn
            .pragma_query_value(None, "synchronous", |r| r.get(0))?;
        assert_eq!(
            sync_after_err, 1,
            "must restore synchronous=NORMAL even on error"
        );
    }

    // 2. Peer outbox receive (`post_peer` + `watch`) executes under
    // `with_durable_commit` before returning the ack that lets the remote
    // sender delete its outbox row.
    let recipient = create(&mut core.state.store.lock(), root.path())?;
    let syncs_before = core.state.store.lock().wal_sync_count();
    let ack = crate::peers::receive_outbox(
        &core,
        "outbox-1",
        &json!({
            "op": "post_peer",
            "recipient": recipient,
            "event": {
                "id": "evt-durable-1",
                "from": "remote-thread",
                "requestId": null,
                "kind": "message",
                "text": "must survive receiver power cut after ack",
                "at": "2026-12-09T00:00:00Z",
            },
        }),
    )
    .await?;
    assert_eq!(ack["event"], "evt-durable-1");
    assert!(
        core.state.store.lock().wal_sync_count() > syncs_before,
        "receive_outbox post_peer must commit under durable FULL before acking"
    );

    let watcher = create(&mut core.state.store.lock(), root.path())?;
    let syncs_before_watch = core.state.store.lock().wal_sync_count();
    let watch_ack = crate::peers::receive_outbox(
        &core,
        "outbox-2",
        &json!({
            "op": "watch",
            "subscriber": watcher,
            "scope": "thread",
            "target": recipient,
            "subscribe": true,
        }),
    )
    .await?;
    assert_eq!(watch_ack["id"], "outbox-2");
    assert!(
        core.state.store.lock().wal_sync_count() > syncs_before_watch,
        "receive_outbox watch must commit under durable FULL before acking"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn retired_spacing_then_move_rewrites_one_row() -> Result<()> {
    let root = tempfile::tempdir()?;
    let count = 2850_usize;
    {
        let mut store = Store::open(root.path())?;
        seed_dense_retired_threads(&mut store, count)?;
    }
    let mut store = Store::open(root.path())?;
    let retired: Vec<_> = store
        .threads()?
        .into_iter()
        .filter(|t| t.placement == Placement::Retired)
        .collect();
    let last = retired.last().unwrap().clone();
    let mid = count / 2;
    let mut reordered: Vec<_> = retired.clone();
    reordered.remove(count - 1);
    reordered.insert(mid, last.clone());
    let changed = store.write_order(reordered, Vec::new(), None)?;
    assert_eq!(
        changed.len(),
        1,
        "moving one retired thread into a gap should rewrite exactly 1 row, got {}",
        changed.len()
    );
    assert_eq!(changed[0].id, last.id);
    let positions_before: Vec<(String, i64)> = store
        .threads()?
        .into_iter()
        .filter(|t| t.placement == Placement::Retired)
        .map(|t| (t.id.clone(), t.position))
        .collect();
    let log_before: i64 = store
        .conn
        .query_row("SELECT count(*) FROM log", [], |row| row.get(0))?;
    drop(store);
    let store = Store::open(root.path())?;
    let retired_after: Vec<_> = store
        .threads()?
        .into_iter()
        .filter(|t| t.placement == Placement::Retired)
        .collect();
    let positions_after: Vec<(String, i64)> = retired_after
        .iter()
        .map(|t| (t.id.clone(), t.position))
        .collect();
    assert_eq!(
        positions_before, positions_after,
        "reopen after middle move must not rewrite any positions"
    );
    let log_after: i64 = store
        .conn
        .query_row("SELECT count(*) FROM log", [], |row| row.get(0))?;
    assert_eq!(
        log_after - log_before,
        0,
        "reopen after middle move must write 0 new log rows"
    );
    Ok(())
}

#[test]
fn spaced_but_boundary_store_rebases_on_open() -> Result<()> {
    use serde_json::json;
    let gap = crate::warps::RETIRED_GAP;
    let root = tempfile::tempdir()?;
    {
        let mut store = Store::open(root.path())?;
        let ws = crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        let a = store.create(&uuid::Uuid::new_v4().to_string(), "A", ws.clone())?;
        let b = store.create(&uuid::Uuid::new_v4().to_string(), "B", ws)?;
        store.patch(json!({"id": a.id, "placement": "retired"}))?;
        store.patch(json!({"id": b.id, "placement": "retired"}))?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.position',?2) WHERE id=?1",
            params![a.id, i64::MAX - gap],
        )?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.position',?2) WHERE id=?1",
            params![b.id, i64::MAX],
        )?;
        for tid in [&a.id, &b.id] {
            store.conn.execute(
                "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, ?1 || '-0', json_object('id', ?1 || '-0', 'threadId', ?1, 'kind', 'user', 'state', 'complete', 'text', 'hi'), 1)",
                params![tid],
            )?;
        }
        store
            .conn
            .execute("DELETE FROM maintenance WHERE task='retired_spacing'", [])?;
    }
    let mut store = Store::open(root.path())?;
    let threads: Vec<_> = store
        .threads()?
        .into_iter()
        .filter(|t| t.placement == crate::model::Placement::Retired)
        .collect();
    assert_eq!(threads.len(), 2);
    for t in &threads {
        assert!(
            t.position < i64::MAX - gap,
            "position {} must be rebased below boundary",
            t.position
        );
    }
    let ws2 = crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let created = store.create(&uuid::Uuid::new_v4().to_string(), "New", ws2)?;
    store.patch(json!({"id": created.id, "placement": "retired"}))?;
    let created_after = store.thread(&created.id)?;
    assert!(
        created_after.position < i64::MAX,
        "newly created retired thread position ({}) must be below i64::MAX",
        created_after.position
    );
    Ok(())
}

#[test]
fn retired_spacing_at_i64_max_boundary_preserves_order_and_is_idempotent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ids = ["x_first", "z_middle", "a_last"];
    let positions = [i64::MAX - 2, i64::MAX - 1, i64::MAX];
    {
        let store = Store::open(root.path())?;
        for (id, pos) in ids.iter().zip(positions.iter()) {
            store.conn.execute(
                "INSERT INTO threads(id, body) VALUES(?1, json_object('id', ?1, 'title', ?1, 'placement', 'retired', 'position', ?2, 'status', 'idle', 'model', 'm', 'host', ?3, 'cwd', '/tmp', 'instructions', '', 'hold', '', 'draft', '', 'document', '', 'scroll', 0))",
                params![id, pos, store.host],
            )?;
            store.conn.execute(
                "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, ?1 || '-0', json_object('id', ?1 || '-0', 'threadId', ?1, 'kind', 'user', 'state', 'complete', 'text', 'hi'), 1)",
                params![id],
            )?;
        }
        store
            .conn
            .execute("DELETE FROM maintenance WHERE task='retired_spacing'", [])?;
    }
    let store = Store::open(root.path())?;
    let order_after: Vec<String> = store
        .threads()?
        .into_iter()
        .filter(|t| t.placement == Placement::Retired)
        .map(|t| t.id)
        .collect();
    assert_eq!(
        order_after,
        ids.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        "boundary spacing must preserve original (position, id) order"
    );
    let log_before: i64 = store
        .conn
        .query_row("SELECT count(*) FROM log", [], |row| row.get(0))?;
    drop(store);
    let store = Store::open(root.path())?;
    let log_after: i64 = store
        .conn
        .query_row("SELECT count(*) FROM log", [], |row| row.get(0))?;
    assert_eq!(
        log_after - log_before,
        0,
        "second reopen after boundary spacing must write 0 log entries"
    );
    Ok(())
}

#[test]
fn retiring_family_near_i64_max_rebases_and_leaves_allocation_headroom() -> Result<()> {
    use serde_json::json;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let gap = crate::warps::RETIRED_GAP;
    let ws = crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let child_id = uuid::Uuid::new_v4().to_string();
    let parent_id = uuid::Uuid::new_v4().to_string();
    let parent = store.create(&parent_id, "A", ws.clone())?;
    let child = store.create(&child_id, "C", ws.clone())?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.parent',?2,'$.delegation','finished') WHERE id=?1",
        params![child.id, parent_id],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.position',?2) WHERE id=?1",
        params![child.id, i64::MAX - 2048],
    )?;
    store.patch(json!({"id": parent.id, "placement": "retired"}))?;
    let parent_after = store.thread(&parent.id)?;
    let child_after = store.thread(&child.id)?;
    assert!(
        parent_after.position < child_after.position,
        "parent ({}) must be before child ({})",
        parent_after.position,
        child_after.position,
    );
    assert!(
        child_after.position < i64::MAX - gap,
        "child position ({}) must leave allocation headroom",
        child_after.position,
    );
    let created = store.create(&uuid::Uuid::new_v4().to_string(), "New", ws)?;
    store.patch(json!({"id": created.id, "placement": "retired"}))?;
    let created_after = store.thread(&created.id)?;
    assert!(
        created_after.position > child_after.position,
        "new retired thread ({}) must be after child ({})",
        created_after.position,
        child_after.position,
    );
    assert!(
        created_after.position < i64::MAX,
        "new retired thread ({}) must be below i64::MAX",
        created_after.position,
    );
    Ok(())
}

/// Proves silent-tick tail-folding replay equivalence across:
/// - live `Store::history` replay after multiple silent ticks (empty and reasoning-only),
/// - mixed non-silent ticks (tool call and visible assistant reply) that MUST stay,
/// - reopening the store from disk,
/// - forking the thread,
/// - pre-compaction `input_id` lookup skipping folded tick ids,
/// - and rollback safety for pre-`tickFolded` readers.
#[test]
fn silent_tick_tail_folding_replay_equivalence_fork_and_rollback_safety() -> Result<()> {
    use river_pilot_harness::{
        Item,
        item::{
            Content, FunctionCall, FunctionCallTag, Message, MessageTag, Reasoning, ReasoningTag,
            Role,
        },
    };

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;

    let user = |msg_id: &str, text: &str| {
        Item::Message(Message {
            kind: MessageTag::Message,
            role: Role::User,
            content: vec![Content::input_text(text)],
            phase: None,
            native_step: None,
            id: Some(msg_id.into()),
        })
    };
    let reply = |msg_id: &str, text: &str| {
        Item::Message(Message {
            kind: MessageTag::Message,
            role: Role::Assistant,
            content: vec![Content::output_text(text)],
            phase: None,
            native_step: None,
            id: Some(msg_id.into()),
        })
    };
    let reasoning = |rid: &str| {
        Item::Reasoning(Reasoning {
            kind: ReasoningTag::Reasoning,
            id: rid.into(),
            summary: vec![json!({"type": "summary_text", "text": "nothing moved"})],
            content: Vec::new(),
            encrypted_content: None,
            native_step: None,
            source: None,
        })
    };
    let call_item = |cid: &str| {
        Item::FunctionCall(FunctionCall {
            kind: FunctionCallTag::FunctionCall,
            call_id: cid.into(),
            name: "state".into(),
            arguments: "{}".into(),
            native_step: None,
            id: Some(format!("fc_{cid}")),
        })
    };

    // Build expected reference history (everything EXCEPT the folded zero-effect silent ticks).
    let u1 = user("u1", "Watch the PRs overnight.");
    let a1 = reply("a1", "Standing watch.");
    let active_tick = user(
        "tick-active-tool",
        "Tick: no event woke you for 60 minutes.",
    );
    let tc1 = call_item("call_1");
    let to1 = Item::function_call_output("call_1", r#"{"threads":[]}"#);
    let active_tick_reply = reply("a2", "Checked state; PR #10 still running.");
    let visible_tick = user("tick-visible", "Tick: no event woke you for 60 minutes.");
    let visible_tick_reply = reply("a3", "PR #10 checks failed; investigating.");
    let u2 = user("u2", "Thanks, morning check.");
    let a4 = reply("a4", "All set.");

    let expected = vec![
        u1.clone(),
        a1.clone(),
        active_tick.clone(),
        tc1.clone(),
        to1.clone(),
        active_tick_reply.clone(),
        visible_tick.clone(),
        visible_tick_reply.clone(),
        u2.clone(),
        a4.clone(),
    ];

    // Persist the full timeline WITH 3 silent ticks (empty + reasoning-only) interleaved.
    crate::agent::persist_item(&mut store, &id, &u1)?;
    crate::agent::persist_item(&mut store, &id, &a1)?;

    // Silent tick 1: empty completion (1 item folded).
    let silent1 = user("tick-silent-1", "Tick: no event woke you for 60 minutes.");
    crate::agent::persist_item(&mut store, &id, &silent1)?;
    store.event(&json!({
        "kind": crate::agent::TICK_FOLDED,
        "threadId": id,
        "count": 1,
        "tickId": "tick-silent-1",
    }))?;

    // Silent tick 2: reasoning-only completion (2 items folded).
    let silent2 = user("tick-silent-2", "Tick: no event woke you for 60 minutes.");
    let silent2_r = reasoning("r-silent-2");
    crate::agent::persist_item(&mut store, &id, &silent2)?;
    crate::agent::persist_item(&mut store, &id, &silent2_r)?;
    store.event(&json!({
        "kind": crate::agent::TICK_FOLDED,
        "threadId": id,
        "count": 2,
        "tickId": "tick-silent-2",
    }))?;

    // Non-silent tick with a tool call (NOT folded!).
    crate::agent::persist_item(&mut store, &id, &active_tick)?;
    crate::agent::persist_item(&mut store, &id, &tc1)?;
    crate::agent::persist_item(&mut store, &id, &to1)?;
    crate::agent::persist_item(&mut store, &id, &active_tick_reply)?;

    // Defensive check: a malformed `tickFolded` aiming at a non-silent tick must be ignored!
    store.event(&json!({
        "kind": crate::agent::TICK_FOLDED,
        "threadId": id,
        "count": 4,
        "tickId": "tick-active-tool",
    }))?;

    // Silent tick 3: reasoning + empty assistant text (3 items folded).
    let silent3 = user("tick-silent-3", "Tick: no event woke you for 60 minutes.");
    let silent3_r = reasoning("r-silent-3");
    let silent3_empty = reply("a-empty", "   ");
    crate::agent::persist_item(&mut store, &id, &silent3)?;
    crate::agent::persist_item(&mut store, &id, &silent3_r)?;
    crate::agent::persist_item(&mut store, &id, &silent3_empty)?;
    store.event(&json!({
        "kind": crate::agent::TICK_FOLDED,
        "threadId": id,
        "count": 3,
        "tickId": "tick-silent-3",
    }))?;

    // Non-silent tick with visible reply (NOT folded!).
    crate::agent::persist_item(&mut store, &id, &visible_tick)?;
    crate::agent::persist_item(&mut store, &id, &visible_tick_reply)?;

    // Real user turn 2.
    crate::agent::persist_item(&mut store, &id, &u2)?;
    crate::agent::persist_item(&mut store, &id, &a4)?;

    // 1. Live replay matches reference transcript item-for-item.
    let replayed = store.history(&id)?;
    assert_eq!(replayed.active, expected);
    assert_eq!(replayed.originals, expected);
    assert_eq!(replayed.input_id.as_deref(), Some("u2"));

    // 2. Reopen store from disk (simulating daemon restart) -> identical history.
    drop(store);
    let mut reopened = Store::open(root.path())?;
    let after_restart = reopened.history(&id)?;
    assert_eq!(after_restart.active, expected);
    assert_eq!(after_restart.originals, expected);
    assert_eq!(after_restart.input_id.as_deref(), Some("u2"));

    // 3. Forking preserves folded silent ticks.
    let forked = reopened.fork(&id, None)?;
    assert_eq!(reopened.history(&forked.id)?.active, expected);

    // 4. Pre-compaction input_id lookup skips folded silent tick ids — both in hot
    //    `events` AND after cold archival moves pre-compaction rows into segments.
    let silent4 = user("tick-silent-4", "Tick: no event woke you for 60 minutes.");
    crate::agent::persist_item(&mut reopened, &id, &silent4)?;
    reopened.event(&json!({
        "kind": crate::agent::TICK_FOLDED,
        "threadId": id,
        "count": 1,
        "tickId": "tick-silent-4",
    }))?;
    reopened.event(&json!({
        "kind": "compaction",
        "threadId": id,
        "items": [Item::user_text("Context summary")],
    }))?;
    let post_compact = reopened.history(&id)?;
    assert_eq!(
        post_compact.input_id.as_deref(),
        Some("u2"),
        "compaction fallback input_id must skip folded tick-silent-4 and keep real user u2"
    );

    // Archive ALL pre-compaction rows (including `u2`, `tick-silent-4`, and its
    // `tickFolded` marker) into a cold archive segment so `newest_cold_user_input`
    // is exercised end-to-end.
    let compaction_seq: i64 = reopened.conn.query_row(
        "SELECT max(seq) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction'",
        [&id],
        |row| row.get(0),
    )?;
    let cold_rows: Vec<crate::events_archive::ColdEvent> = crate::store::rows(
        &reopened.conn,
        &format!(
            "SELECT json_object('seq',seq,'at',at,'threadId',thread_id,'body',body) FROM events
             WHERE thread_id=?1 AND seq<?2 AND json_extract(body,'$.kind') IN {} ORDER BY seq",
            crate::events_archive::KINDS
        ),
        params![&id, compaction_seq],
    )?
    .into_iter()
    .map(serde_json::from_value)
    .collect::<Result<_, _>>()?;
    let cold_batch = crate::events_archive::Batch {
        thread_id: id.clone(),
        rows: cold_rows,
        through: compaction_seq - 1,
        anchor: None,
        done: true,
    };
    let encoded = crate::events_archive::encode_segment(&cold_batch)?;
    assert!(reopened.commit_cold_batch(&cold_batch, Some(&encoded))?);
    let post_archive = reopened.history(&id)?;
    assert_eq!(
        post_archive.input_id.as_deref(),
        Some("u2"),
        "cold-archive input_id fallback must skip archived folded tick-silent-4 and recover u2"
    );

    // 5. Rollback safety: rehydrate the cold archive and simulate a pre-`tickFolded`
    //    reader (which skips `tickFolded` rows) reconstructing the pre-compaction
    //    history through `Store::history` — must succeed with zero errors and keep
    //    all 4 silent ticks (1+2+3+1=7 items) intact alongside `expected`.
    let rollback_dir = tempfile::tempdir()?;
    fs_err::copy(
        root.path().join("remote-control-host-id"),
        rollback_dir.path().join("remote-control-host-id"),
    )?;
    let rollback_db = rollback_dir.path().join("threads.sqlite");
    reopened
        .conn
        .execute("VACUUM INTO ?1", [rollback_db.to_str().unwrap()])?;
    let rollback_store = Store::open(rollback_dir.path())?;
    crate::events_archive::rehydrate_copy(&rollback_store.conn)?;
    rollback_store.conn.execute(
        "DELETE FROM events WHERE thread_id=?1 AND (json_extract(body,'$.kind')=?2 OR seq>=?3)",
        params![&id, crate::agent::TICK_FOLDED, compaction_seq],
    )?;
    let legacy_history = rollback_store.history(&id)?;
    assert_eq!(
        legacy_history.originals.len(),
        expected.len() + 7,
        "legacy pre-tickFolded reader replays cleanly with all 4 silent ticks (1+2+3+1=7 items) intact"
    );
    assert_eq!(legacy_history.input_id.as_deref(), Some("tick-silent-4"));
    Ok(())
}

#[tokio::test]
async fn sqlite_pragmas_and_reader_pool_size_are_configured() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let pragmas = |conn: &rusqlite::Connection| -> Result<(i64, i64, i64)> {
        let cache_size: i64 = conn.query_row("PRAGMA cache_size", [], |row| row.get(0))?;
        let temp_store: i64 = conn.query_row("PRAGMA temp_store", [], |row| row.get(0))?;
        let mmap_size: i64 = conn.query_row("PRAGMA mmap_size", [], |row| row.get(0))?;
        Ok((cache_size, temp_store, mmap_size))
    };
    assert_eq!(
        pragmas(&store.conn)?,
        (crate::store::writer_cache_size_kib(), 2, 0),
        "writer connection must use the writer cache_size, MEMORY temp_store, and mmap_size=0"
    );
    let reader = store.archive_reader()?;
    assert_eq!(
        pragmas(&reader.conn)?,
        (crate::store::reader_cache_size_kib(), 2, 0),
        "archive_reader connection must use the reader cache_size, MEMORY temp_store, and mmap_size=0"
    );
    drop(reader);
    drop(store);

    let core = crate::stop_all_tests::core(root.path())?;
    let mut count = 0usize;
    core.state.reader.each(|conn| {
        count += 1;
        assert_eq!(
            pragmas(&conn.conn)?,
            (crate::store::reader_cache_size_kib(), 2, 0),
            "each reader pool connection must use the reader cache_size, MEMORY temp_store, and mmap_size=0"
        );
        Ok(())
    })?;
    assert_eq!(count, crate::app::READER_POOL_SIZE);
    Ok(())
}

#[test]
fn thread_unread_items_triggers_track_lifecycle_and_rollback_writes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, root.path())?;
    let unread_ids = |store: &Store| -> Result<Vec<(i64, String)>> {
        let mut stmt = store.conn.prepare(
            "SELECT seq, item_id FROM thread_unread_items WHERE thread_id=?1 ORDER BY seq ASC, item_id ASC",
        )?;
        let rows = stmt
            .query_map([&thread], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    };
    assert!(store.thread_unread_items_global_done()?);
    let uv: i64 = store
        .conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(uv, 2, "thread_unread_items must not bump user_version");

    // Non-user, non-awaiting user, and already-read user items stay out of `thread_unread_items`.
    store.conn.execute(
        "INSERT INTO items VALUES(?1,?2,?3,?4)",
        params![
            &thread,
            "t1",
            json!({"id":"t1","kind":"tool","text":"x"}).to_string(),
            1
        ],
    )?;
    store.conn.execute(
        "INSERT INTO items VALUES(?1,?2,?3,?4)",
        params![
            &thread,
            "u-plain",
            json!({"id":"u-plain","kind":"user","text":"hi"}).to_string(),
            2
        ],
    )?;
    store.conn.execute(
        "INSERT INTO items VALUES(?1,?2,?3,?4)",
        params![
            &thread,
            "u-read",
            json!({"id":"u-read","kind":"user","awaitsRead":true,"readAt":"2026-12-18T00:00:00Z"})
                .to_string(),
            3
        ],
    )?;
    assert_eq!(unread_ids(&store)?, Vec::<(i64, String)>::new());

    // Direct INSERT with awaitsRead=true and no readAt (e.g. fork or older-binary write after rollback).
    store.conn.execute(
        "INSERT INTO items VALUES(?1,?2,?3,?4)",
        params![
            &thread,
            "u-await-1",
            json!({"id":"u-await-1","kind":"user","awaitsRead":true}).to_string(),
            4
        ],
    )?;
    assert_eq!(unread_ids(&store)?, vec![(4, "u-await-1".to_owned())]);

    // UPDATE setting awaitsRead=true (as `await_read` does) adds the item.
    store.conn.execute(
        "UPDATE items SET body=?3 WHERE thread_id=?1 AND id=?2",
        params![
            &thread,
            "u-plain",
            json!({"id":"u-plain","kind":"user","text":"hi","awaitsRead":true}).to_string()
        ],
    )?;
    assert_eq!(
        unread_ids(&store)?,
        vec![(2, "u-plain".to_owned()), (4, "u-await-1".to_owned())]
    );

    // UPDATE changing seq keeps `thread_unread_items.seq` synchronized.
    store.conn.execute(
        "UPDATE items SET seq=10 WHERE thread_id=?1 AND id=?2",
        params![&thread, "u-plain"],
    )?;
    assert_eq!(
        unread_ids(&store)?,
        vec![(4, "u-await-1".to_owned()), (10, "u-plain".to_owned())]
    );

    // UPDATE setting readAt (as `mark_read` does) removes the item.
    store.conn.execute(
        "UPDATE items SET body=?3 WHERE thread_id=?1 AND id=?2",
        params![
            &thread,
            "u-await-1",
            json!({"id":"u-await-1","kind":"user","awaitsRead":true,"readAt":"2026-12-20T00:00:00Z"}).to_string()
        ],
    )?;
    assert_eq!(unread_ids(&store)?, vec![(10, "u-plain".to_owned())]);

    // DELETE removes the item.
    store.conn.execute(
        "DELETE FROM items WHERE thread_id=?1 AND id=?2",
        params![&thread, "u-plain"],
    )?;
    assert_eq!(unread_ids(&store)?, Vec::<(i64, String)>::new());
    Ok(())
}

#[tokio::test]
async fn thread_unread_items_upgrades_existing_db_online_without_blocking_open() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (live_thread, deleted_thread);
    {
        let mut store = Store::open(root.path())?;
        live_thread = create(&mut store, root.path())?;
        deleted_thread = create(&mut store, root.path())?;
        store.mark_deleted(&deleted_thread)?;

        // Simulate an existing database created before `thread_unread_items` existed.
        store.conn.execute_batch(
            "DROP TRIGGER IF EXISTS thread_unread_items_insert;
             DROP TRIGGER IF EXISTS thread_unread_items_update;
             DROP TRIGGER IF EXISTS thread_unread_items_delete;
             DROP TABLE IF EXISTS thread_unread_items;
             DELETE FROM maintenance WHERE task='thread_unread_items_backfill';",
        )?;
        for (thread, id, seq, body) in [
            (
                &live_thread,
                "old-read",
                1,
                json!({"id":"old-read","kind":"user","awaitsRead":true,"readAt":"2026-12-18T00:00:00Z"}),
            ),
            (
                &live_thread,
                "old-tool",
                2,
                json!({"id":"old-tool","kind":"tool","text":"x"}),
            ),
            (
                &live_thread,
                "old-unread-keep",
                3,
                json!({"id":"old-unread-keep","kind":"user","awaitsRead":true}),
            ),
            (
                &live_thread,
                "old-unread-raced",
                4,
                json!({"id":"old-unread-raced","kind":"user","awaitsRead":true}),
            ),
            (
                &live_thread,
                "old-plain",
                5,
                json!({"id":"old-plain","kind":"user"}),
            ),
            (
                &deleted_thread,
                "del-unread",
                1,
                json!({"id":"del-unread","kind":"user","awaitsRead":true}),
            ),
        ] {
            store.conn.execute(
                "INSERT INTO items VALUES(?1,?2,?3,?4)",
                params![thread, id, body.to_string(), seq],
            )?;
        }
    }

    // Reopen must create schema+triggers in O(1) without blocking to scan `items`.
    {
        let mut reopened = Store::open(root.path())?;
        let uv: i64 = reopened
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        assert_eq!(uv, 2);
        assert!(
            !reopened.thread_unread_items_global_done()?,
            "existing store with items must defer thread_unread_items backfill online"
        );

        // Snapshot race check: read a chunk on a reader, then mark `old-unread-raced`
        // read on the writer BEFORE applying the chunk — the stale candidate must NOT
        // be installed into `thread_unread_items`.
        let reader = reopened.archive_reader()?;
        let chunk = crate::store::read_unread_items_backfill_chunk(
            &reader.conn,
            None,
            1_000,
            16 * 1024 * 1024,
            Duration::from_secs(5),
        )?
        .expect("backfill chunk");
        assert!(
            chunk
                .entries
                .iter()
                .any(|(t, _, id)| t == &live_thread && id == "old-unread-raced")
        );
        reopened.conn.execute(
            "UPDATE items SET body=?3 WHERE thread_id=?1 AND id=?2",
            params![
                &live_thread,
                "old-unread-raced",
                json!({"id":"old-unread-raced","kind":"user","awaitsRead":true,"readAt":"2026-12-20T01:00:00Z"}).to_string()
            ],
        )?;
        assert!(crate::store::apply_unread_items_backfill_chunk(
            &mut reopened.conn,
            &chunk
        )?);
        let rows: Vec<(String, i64, String)> = reopened
            .conn
            .prepare(
                "SELECT thread_id, seq, item_id FROM thread_unread_items ORDER BY thread_id, seq",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(
            rows,
            vec![(live_thread.clone(), 3, "old-unread-keep".to_owned())],
            "raced read item and deleted thread item must not be installed"
        );

        // Reset progress to exercise `app::backfill_online_indexes` end-to-end too.
        reopened.conn.execute_batch(
            "DELETE FROM thread_unread_items;
             UPDATE maintenance SET through=0, done=0 WHERE task='thread_unread_items_backfill';",
        )?;
    }

    let core = crate::stop_all_tests::core(root.path())?;
    let report = crate::app::backfill_online_indexes(&core).await?;
    assert!(report.unread_items_chunks > 0);
    let store = core.state.store.lock();
    assert!(store.thread_unread_items_global_done()?);
    let rows: Vec<(String, i64, String)> = store
        .conn
        .prepare("SELECT thread_id, seq, item_id FROM thread_unread_items ORDER BY thread_id, seq")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(rows, vec![(live_thread, 3, "old-unread-keep".to_owned())]);
    Ok(())
}

#[test]
fn sqlite_page_caches_scale_with_physical_memory() {
    const GIB: u64 = 1 << 30;
    let mib = |writer: i64, reader: i64| CacheSizes {
        writer_kib: writer << 10,
        reader_kib: reader << 10,
    };
    for (gib, writer, reader) in [
        (8, 64, 16),
        (16, 64, 16),
        (32, 64, 16),
        (128, 256, 64),
        (256, 512, 128),
        (512, 512, 128),
    ] {
        assert_eq!(
            cache_sizes(Some(gib * GIB), None),
            mib(writer, reader),
            "{gib} GiB"
        );
    }
    assert_eq!(cache_sizes(None, None), mib(64, 16));
    assert_eq!(cache_sizes(Some(8 * GIB), Some("1024")), mib(1024, 256));
    assert_eq!(cache_sizes(Some(8 * GIB), Some("8")), mib(16, 4));
    assert_eq!(cache_sizes(Some(8 * GIB), Some("100000")), mib(4096, 1024));
    for invalid in ["", "lots", "1.5", "64MiB", " 64"] {
        assert_eq!(
            cache_sizes(Some(256 * GIB), Some(invalid)),
            mib(512, 128),
            "{invalid:?}"
        );
    }
}

/// Inserts a copy of `template` per `(id, position)` straight into the
/// table, in one transaction.
fn insert_thread_rows(
    store: &Store,
    template: &Thread,
    rows: impl IntoIterator<Item = (String, i64)>,
) -> Result<()> {
    let tx = store.conn.unchecked_transaction()?;
    for (id, position) in rows {
        let mut thread = template.clone();
        thread.id = id;
        thread.position = position;
        tx.execute(
            "INSERT INTO threads VALUES(?1,?2)",
            params![thread.id, serde_json::to_string(&thread)?],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// The cached threads equal a fresh read of the table in SQL's order.
fn assert_thread_cache_matches_table(store: &Store) -> Result<()> {
    let table: Vec<Value> = store
        .conn
        .prepare("SELECT body FROM threads ORDER BY json_extract(body,'$.position'),id")?
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|body| {
            Ok(serde_json::to_value(serde_json::from_str::<Thread>(
                &body?,
            )?)?)
        })
        .collect::<Result<_>>()?;
    let cached: Vec<Value> = store.with_threads(|threads| {
        threads
            .iter()
            .map(serde_json::to_value)
            .collect::<serde_json::Result<Vec<Value>>>()
    })??;
    assert_eq!(cached, table);
    Ok(())
}

/// Where each cached thread's id string lives: a thread parsed again from
/// its row moves, one left alone stays.
fn thread_id_addresses(store: &Store) -> Result<HashMap<String, usize>> {
    store.with_threads(|threads| {
        threads
            .iter()
            .map(|thread| (thread.id.clone(), thread.id.as_ptr().addr()))
            .collect()
    })
}

/// The ids whose cached thread was parsed again since `before`.
fn reparsed(store: &Store, before: &HashMap<String, usize>) -> Result<Vec<String>> {
    let mut moved: Vec<String> = thread_id_addresses(store)?
        .into_iter()
        .filter(|(id, address)| before.get(id) != Some(address))
        .map(|(id, _)| id)
        .collect();
    moved.sort();
    Ok(moved)
}

fn cached_title(store: &Store, id: &str) -> Result<String> {
    store
        .with_threads(|threads| {
            threads
                .iter()
                .find(|thread| thread.id == id)
                .map(|thread| thread.title.clone())
        })?
        .with_context(|| format!("thread {id} is not cached"))
}

#[test]
fn thread_cache_rereads_changed_rows_in_sql_order() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let template = store.thread(&id)?;
    insert_thread_rows(
        &store,
        &template,
        [
            ("c", 5),
            ("a", 5),
            ("b", -3),
            ("d", 0),
            ("e", 5),
            ("ab", i64::MAX),
        ]
        .map(|(id, position)| (id.to_owned(), position)),
    )?;
    assert_thread_cache_matches_table(&store)?;

    let before = thread_id_addresses(&store)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.title','Renamed','$.status','running') WHERE id='d'",
        [],
    )?;
    assert_eq!(cached_title(&store, "d")?, "Renamed");
    assert_eq!(reparsed(&store, &before)?, ["d"]);
    assert_thread_cache_matches_table(&store)?;

    for (id, position) in [("e", 4), ("b", 5), ("ab", i64::MIN), ("a", 0)] {
        let before = thread_id_addresses(&store)?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.position',?2) WHERE id=?1",
            params![id, position],
        )?;
        assert_thread_cache_matches_table(&store)?;
        assert_eq!(reparsed(&store, &before)?, [id]);
    }

    let before = thread_id_addresses(&store)?;
    insert_thread_rows(&store, &template, [("aa".to_owned(), 5)])?;
    assert_thread_cache_matches_table(&store)?;
    assert_eq!(reparsed(&store, &before)?, ["aa"]);

    store.conn.execute("DELETE FROM threads WHERE id='c'", [])?;
    assert_thread_cache_matches_table(&store)?;
    assert!(reparsed(&store, &before)?.iter().all(|id| id == "aa"));
    Ok(())
}

#[test]
fn thread_cache_reads_back_savepoint_rollbacks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let retitle = |store: &Store, title: &str| {
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.title',?2) WHERE id=?1",
            params![id, title],
        )
    };
    store.atomically("outer", |store| {
        retitle(store, "Outer")?;
        assert_eq!(cached_title(store, &id)?, "Outer");
        let inner = store.atomically("inner", |store| -> Result<()> {
            retitle(store, "Inner")?;
            assert_eq!(cached_title(store, &id)?, "Inner");
            anyhow::bail!("roll back the inner savepoint")
        });
        assert!(inner.is_err());
        assert_eq!(cached_title(store, &id)?, "Outer");
        assert_thread_cache_matches_table(store)
    })?;
    assert_eq!(cached_title(&store, &id)?, "Outer");
    assert_thread_cache_matches_table(&store)?;

    store.conn.execute_batch("SAVEPOINT raw")?;
    retitle(&store, "Raw")?;
    assert_eq!(cached_title(&store, &id)?, "Raw");
    store.conn.execute_batch("ROLLBACK TO raw; RELEASE raw")?;
    assert_eq!(cached_title(&store, &id)?, "Outer");
    assert_thread_cache_matches_table(&store)?;
    Ok(())
}

#[test]
fn thread_cache_reloads_after_another_connection_commits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let template = store.thread(&id)?;
    insert_thread_rows(&store, &template, (0..10).map(|n| (format!("t{n}"), n)))?;
    let reader = store.archive_reader()?;
    let before = thread_id_addresses(&store)?;
    let reader_before = thread_id_addresses(&reader)?;
    let other = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    other.execute(
        "UPDATE threads SET body=json_set(body,'$.title','Elsewhere') WHERE id='t3'",
        [],
    )?;
    assert_eq!(cached_title(&store, "t3")?, "Elsewhere");
    assert_eq!(reparsed(&store, &before)?.len(), before.len());
    assert_thread_cache_matches_table(&store)?;
    assert_eq!(cached_title(&reader, "t3")?, "Elsewhere");
    assert_eq!(
        reparsed(&reader, &reader_before)?.len(),
        reader_before.len()
    );

    let reader_before = thread_id_addresses(&reader)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.title','Writer') WHERE id='t4'",
        [],
    )?;
    assert_eq!(cached_title(&reader, "t4")?, "Writer");
    assert_eq!(
        reparsed(&reader, &reader_before)?.len(),
        reader_before.len()
    );
    assert_thread_cache_matches_table(&reader)?;
    Ok(())
}

#[test]
fn thread_cache_rereads_one_row_of_seven_thousand_and_reloads_past_256() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let template = store.thread(&id)?;
    insert_thread_rows(
        &store,
        &template,
        (0..7000).map(|n| (format!("t{n:04}"), 7000 - n)),
    )?;
    let all = thread_id_addresses(&store)?.len();
    assert_eq!(all, 7001);

    let before = thread_id_addresses(&store)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.status','running') WHERE id='t1234'",
        [],
    )?;
    assert_eq!(reparsed(&store, &before)?, ["t1234"]);

    let before = thread_id_addresses(&store)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.title','Batch') WHERE id IN (SELECT id FROM threads WHERE id LIKE 't%' ORDER BY id LIMIT 256)",
        [],
    )?;
    assert_eq!(reparsed(&store, &before)?.len(), 256);
    assert_thread_cache_matches_table(&store)?;

    let before = thread_id_addresses(&store)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.title','Overflow') WHERE id IN (SELECT id FROM threads WHERE id LIKE 't%' ORDER BY id LIMIT 257)",
        [],
    )?;
    assert_eq!(reparsed(&store, &before)?.len(), all);
    assert_thread_cache_matches_table(&store)?;
    Ok(())
}

#[test]
fn enriched_running_placeholder_persists_as_placeholder_item_and_stays_unfinished_on_fork()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let call = river_pilot_harness::Item::FunctionCall(river_pilot_harness::item::FunctionCall {
        kind: river_pilot_harness::item::FunctionCallTag::FunctionCall,
        call_id: "slow_1".into(),
        name: "bash".into(),
        arguments: json!({"command": "sleep 30", "description": "Long build"}).to_string(),
        id: None,
        native_step: None,
    });
    let placeholder_text =
        river_pilot_harness::context::running_placeholder("slow_1", Some("Long build"));
    let placeholder = river_pilot_harness::Item::function_call_output("slow_1", &placeholder_text);

    crate::agent::persist_item(&mut store, &id, &call)?;
    crate::agent::persist_item(&mut store, &id, &placeholder)?;
    let kind: String = store.conn.query_row(
        "SELECT json_extract(body,'$.kind') FROM events WHERE thread_id=?1 ORDER BY seq DESC LIMIT 1",
        rusqlite::params![&id],
        |row| row.get(0),
    )?;
    assert_eq!(kind, crate::agent::PLACEHOLDER_ITEM);

    let forked = store.fork(&id, None)?;
    let forked_history = serde_json::to_string(&store.history(&forked.id)?.active)?;
    assert!(
        forked_history.contains("source thread") || forked_history.contains("unfinished"),
        "fork must keep unfinished-call warning for enriched placeholder: {forked_history}"
    );
    Ok(())
}
