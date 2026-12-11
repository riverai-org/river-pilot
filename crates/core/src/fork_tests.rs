use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    model::{Placement, Setup, SetupState, Status, Workspace},
    store::{Store, rows},
};

fn create(store: &mut Store, cwd: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Source",
        Workspace {
            cwd: cwd.into(),
            repository: None,
            branch: None,
            head: None,
            dirty: true,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

fn message(store: &mut Store, id: &str, text: &str) -> Result<()> {
    store.event(
        &json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":text,"role":"user","content":[{"type":"input_text","text":text}]}}),
    )?;
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":text,"threadId":id,"kind":"user","text":text,"state":"complete"}}))?;
    Ok(())
}

fn items(store: &Store, id: &str) -> Result<Vec<Value>> {
    rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 ORDER BY seq",
        [id],
    )
}

#[test]
fn fork_preserves_notifications_and_their_message_boundaries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let request = store.enqueue(&source, "Do work".into(), vec![], vec![])?;
    message(&mut store, &source, &request.id)?;
    store.event(&json!({"kind":"status","threadId":source,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{
        "type":"function_call","call_id":"notify","name":"notify_user",
        "arguments":json!({"message":"PR ready"}).to_string()
    }}))?;
    store.event(&json!({"kind":"notification","threadId":source,"inputId":request.id,"item":{
        "id":"milestone","threadId":source,"kind":"assistant","text":"PR ready","state":"complete"
    }}))?;
    let expected = store.history(&source)?.active;
    let running_fork = store.fork(&source, Some("milestone"))?;
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{
        "type":"function_call_output","call_id":"notify","output":"published"
    }}))?;
    store.event(
        &json!({"kind":"notification","threadId":source,"inputId":request.id,"item":{
            "id":"later","threadId":source,"kind":"assistant","text":"CI passed","state":"complete"
        }}),
    )?;
    store.event(&json!({"kind":"status","threadId":source,"status":"idle","turn":false}))?;
    let whole = store.fork(&source, None)?;
    let whole_items = items(&store, &whole.id)?;
    assert_eq!(whole_items.len(), 3);
    assert_eq!(whole_items[1]["id"], "milestone");
    assert_eq!(whole_items[2]["id"], "later");
    assert_eq!(
        store.history(&whole.id)?.active,
        store.history(&source)?.active
    );
    for fork in [running_fork, store.fork(&whole.id, Some("milestone"))?] {
        let copied = items(&store, &fork.id)?;
        assert_eq!(copied.len(), 2);
        assert_eq!(copied[1]["id"], "milestone");
        assert_eq!(copied[1]["text"], "PR ready");
        assert_eq!(copied[1]["threadId"], fork.id);
        assert_eq!(copied[1]["originThreadId"], source);
        assert!(!fork.unread && !fork.active_turn);
        let mut history = store.history(&fork.id)?.active;
        assert_eq!(&history[..expected.len()], &expected);
        assert_eq!(history.len(), expected.len() + 1);
        let river_pilot_harness::Item::FunctionCallOutput(output) = history.last().unwrap() else {
            panic!("Fork must close the source notification call");
        };
        assert_eq!(output.call_id, "notify");
        assert!(output.output.contains(&source));
        assert_eq!(
            river_pilot_harness::compaction::repair(&mut history, &Default::default()),
            0
        );
        let refork = store.fork(&fork.id, None)?;
        assert_eq!(items(&store, &refork.id)?.len(), 2);
        assert_eq!(store.history(&refork.id)?.active, history);
    }
    Ok(())
}

#[test]
fn fork_copies_context_and_settings_without_ownership_or_live_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, root.path().to_str().unwrap())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let warp = store.create_warp("Shared work")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&source, Some(&warp.id))?;
    store.delegate(&source, &parent)?;
    store.patch(json!({"id":source,"model":"test-model","effort":"high","window":12345,"instructions":"Keep changes small","draft":"Unsent draft","document":"artifact:source","hold":"Review"}))?;
    message(&mut store, &source, "before compaction")?;
    store.event(&json!({"kind":"compaction","threadId":source,"items":[river_pilot_harness::Item::user_text("summary")]}))?;
    message(&mut store, &source, "after compaction")?;
    store
        .event(&json!({"kind":"edit","threadId":source,"path":"file.rs","added":3,"removed":1}))?;
    store.event(&json!({"kind":"command","threadId":source,"text":"cargo check","exitCode":0}))?;
    store.create_plan(
        &source,
        json!({"name":"Source plan","overview":"Source work","plan":"Implement it"}),
    )?;
    store.record_milestone(&source, &json!({"revision":0,"title":"Source result","kind":"feature","state":"completed","area":"test","evidence":["file.rs"]}))?;
    store.save_pr(
        &source,
        json!({"id":"source-pr","url":"https://github.com/river-pilot/repo/pull/42","state":"OPEN"}),
    )?;
    store.enqueue(&source, "Queued work".into(), vec![], vec![])?;
    store.event(&json!({"kind":"item","threadId":source,"item":{"id":"alert","threadId":source,"kind":"system","state":"complete","text":"Reminder"}}))?;
    let mut original = store.thread(&source)?;
    original.sleep = Some(crate::model::ThreadSleep {
        until: "2099-01-01T00:00:00Z".into(),
        reminder: "Reminder".into(),
        pending: false,
        tick: false,
        failures: 0,
        interval_secs: None,
    });
    original.scroll = 450.0;
    original.scroll_anchor = Some(crate::model::ScrollAnchor {
        id: "before compaction".into(),
        offset: -15.0,
    });
    original.retire_on_idle = true;
    original.peer_only = true;
    store.save_thread(&original)?;
    let before = store.details(&source)?;
    let history = store.history(&source)?;
    let fork = store.fork(&source, None)?;
    assert_ne!(fork.id, source);
    assert_eq!(fork.cwd, original.cwd);
    assert_eq!(fork.warp, original.warp);
    assert_eq!(fork.model, original.model);
    assert_eq!(fork.effort, original.effort);
    assert_eq!(fork.window, original.window);
    assert!(fork.instructions.is_empty());
    assert_eq!(fork.status, Status::Idle);
    assert_eq!(fork.placement, Placement::Active);
    assert!(fork.parent.is_none() && fork.delegation.is_none() && fork.request_id.is_none());
    assert!(
        fork.sleep.is_none() && fork.retry.is_none() && !fork.retire_on_idle && !fork.peer_only
    );
    assert!(fork.draft.is_empty() && fork.hold.is_empty() && fork.document.is_empty());
    assert_eq!(fork.scroll, 0.0);
    assert!(fork.scroll_anchor.is_none());
    assert_eq!(fork.forked_from.as_ref().unwrap().thread_id, source);
    assert_eq!(store.history(&fork.id)?.active, history.active);
    assert_eq!(store.history(&fork.id)?.originals, history.originals);
    let copied = items(&store, &fork.id)?;
    assert_eq!(copied.len(), 2);
    assert!(
        copied
            .iter()
            .all(|item| item["threadId"] == fork.id && item["originThreadId"] == source)
    );
    let details = store.details(&fork.id)?;
    for field in [
        "artifacts",
        "milestones",
        "prs",
        "queued",
        "requests",
        "questions",
        "peerInbox",
    ] {
        assert_eq!(details[field], json!([]), "{field}");
    }
    assert_eq!(details["stats"]["edits"], 0);
    assert_eq!(details["stats"]["commands"], 0);
    let after = store.details(&source)?;
    for field in [
        "thread",
        "queued",
        "requests",
        "artifacts",
        "milestones",
        "prs",
        "journal",
    ] {
        assert_eq!(after[field], before[field], "{field}");
    }
    message(&mut store, &source, "source only")?;
    assert_eq!(store.history(&fork.id)?.active, history.active);
    let refork = store.fork(&fork.id, None)?;
    assert!(
        items(&store, &refork.id)?
            .iter()
            .all(|item| item["originThreadId"] == source)
    );
    store.assign_warp(&fork.id, None)?;
    assert_eq!(store.thread(&source)?.warp, Some(warp.id));
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.thread(&fork.id)?.forked_from, fork.forked_from);
    assert_eq!(store.history(&fork.id)?.active, history.active);
    Ok(())
}

#[test]
fn fork_preserves_restored_history_during_the_first_follow_up_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut source_store = Store::open(root.path())?;
    let source = create(&mut source_store, root.path().to_str().unwrap())?;
    message(&mut source_store, &source, "archived")?;
    let history = source_store.history(&source)?.active;
    source_store.archive_thread(&source)?;
    let restored_root = tempfile::tempdir()?;
    let mut store = Store::open(restored_root.path())?;
    store.restore_archive(&source_store.archive_dir(&source))?;
    store.event(&json!({"kind":"status","threadId":source,"status":"running","turn":true}))?;
    message(&mut store, &source, "follow-up")?;
    let fork = store.fork(&source, None)?;
    assert_eq!(store.history(&fork.id)?.active, history);
    assert_eq!(items(&store, &fork.id)?.len(), 1);
    assert_eq!(store.history(&source)?.active.len(), 2);
    Ok(())
}

#[test]
fn fork_excludes_active_turns_and_preserves_inherited_context_on_a_refork() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "completed")?;
    store.event(&json!({"kind":"status","threadId":source,"status":"idle"}))?;
    let history = store.history(&source)?.active;
    store.event(&json!({"kind":"status","threadId":source,"status":"running"}))?;
    message(&mut store, &source, "in flight")?;
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{"type":"function_call","call_id":"pending","name":"bash","arguments":"{}"}}))?;
    let fork = store.fork(&source, None)?;
    assert_eq!(store.history(&fork.id)?.active, history);
    assert_eq!(items(&store, &fork.id)?.len(), 1);
    assert_eq!(store.thread(&source)?.status, Status::Running);
    store.event(&json!({"kind":"status","threadId":fork.id,"status":"running"}))?;
    message(&mut store, &fork.id, "fork in flight")?;
    let refork = store.fork(&fork.id, None)?;
    assert_eq!(store.history(&refork.id)?.active, history);
    assert_eq!(items(&store, &refork.id)?.len(), 1);
    Ok(())
}

#[test]
fn fork_at_message_excludes_later_results_and_compactions_even_when_reforked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "first")?;
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{"type":"function_call","call_id":"tool","name":"bash","arguments":"{}"}}))?;
    store.event(&json!({"kind":"item","threadId":source,"item":{"id":"tool","threadId":source,"kind":"tool","text":"Running","state":"running","tool":{"name":"bash","arguments":{}}}}))?;
    store.event(&json!({"kind":"item","threadId":source,"item":{"id":"reply","threadId":source,"kind":"assistant","text":"Partial","state":"running"}}))?;
    let reply = json!({"type":"message","id":"reply","role":"assistant","content":[{"type":"output_text","text":"Reply before tool result"}]});
    store.event(&json!({"kind":"modelItem","threadId":source,"item":reply}))?;
    store.event(&json!({"kind":"item","threadId":source,"item":{"id":"reply","threadId":source,"kind":"assistant","text":"Reply before tool result","state":"complete"}}))?;
    let expected = store.history(&source)?.active;
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{"type":"function_call_output","call_id":"tool","output":"Later result"}}))?;
    store.event(&json!({"kind":"item","threadId":source,"item":{"id":"tool","threadId":source,"kind":"tool","text":"Later result","state":"complete","tool":{"name":"bash","arguments":{},"output":"Later result"}}}))?;
    store.event(&json!({"kind":"compaction","threadId":source,"items":[river_pilot_harness::Item::user_text("Later summary")]}))?;
    message(&mut store, &source, "later")?;
    let whole = store.fork(&source, None)?;
    for id in [&source, &whole.id] {
        let fork = store.fork(id, Some("reply"))?;
        let mut history = store.history(&fork.id)?.active;
        assert_eq!(&history[..expected.len()], &expected);
        assert_eq!(history.len(), expected.len() + 1);
        let river_pilot_harness::Item::FunctionCallOutput(output) = history.last().unwrap() else {
            panic!("Fork must close source-owned calls without replaying them");
        };
        assert_eq!(output.call_id, "tool");
        assert!(output.output.contains(&source));
        assert_eq!(
            river_pilot_harness::compaction::repair(&mut history, &Default::default()),
            0
        );
        let copied = items(&store, &fork.id)?;
        assert_eq!(copied.len(), 3);
        assert_eq!(copied[2]["text"], "Reply before tool result");
        assert_eq!(copied[1]["state"], "resolved");
        assert!(
            copied[1]["tool"]["output"]
                .as_str()
                .unwrap()
                .contains(&source)
        );
        let user_fork = store.fork(&fork.id, Some("first"))?;
        assert_eq!(store.history(&user_fork.id)?.active.len(), 1);
        assert_eq!(items(&store, &user_fork.id)?.len(), 1);
    }
    Ok(())
}

#[test]
fn fork_uses_model_order_when_ui_messages_stream_ahead_and_clears_live_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "prompt")?;
    for id in ["first", "second"] {
        store.event(&json!({"kind":"item","threadId":source,"item":{
            "id":id,"threadId":source,"kind":"assistant","state":"complete","text":id
        }}))?;
    }
    store.event(&json!({"kind":"item","threadId":source,"item":{
        "id":"later-tool","threadId":source,"kind":"tool","state":"running","text":"Running",
        "tool":{"name":"bash","arguments":{}}
    }}))?;
    for id in ["first", "second"] {
        store.event(&json!({"kind":"modelItem","threadId":source,"item":{
            "type":"message","id":id,"role":"assistant","content":[{"type":"output_text","text":id}]
        }}))?;
    }
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{
        "type":"function_call","call_id":"later-tool","name":"bash","arguments":"{}"
    }}))?;
    let mut original = store.thread(&source)?;
    original.instructions = "Source-only instructions added after the fork point".into();
    original.status = Status::Running;
    original.active_turn = true;
    original.compacting = true;
    original.running_tools = vec!["later-tool".into()];
    original.waiting_on_tools = true;
    store.save_thread(&original)?;
    let fork = store.fork(&source, Some("first"))?;
    let copied = items(&store, &fork.id)?;
    assert_eq!(
        copied.iter().map(|item| &item["id"]).collect::<Vec<_>>(),
        vec![&json!("prompt"), &json!("first")]
    );
    assert_eq!(store.history(&fork.id)?.originals.len(), 2);
    assert_eq!(fork.status, Status::Idle);
    assert!(!fork.active_turn && !fork.compacting && !fork.waiting_on_tools);
    assert!(fork.running_tools.is_empty() && fork.instructions.is_empty());
    assert_eq!(
        serde_json::to_value(store.thread(&source)?)?,
        serde_json::to_value(original)?
    );
    Ok(())
}

#[test]
fn fork_closes_compacted_pending_calls_without_replaying_source_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "prompt")?;
    let call = json!({"type":"function_call","call_id":"pending","name":"bash","arguments":"{}"});
    store.event(&json!({"kind":"modelItem","threadId":source,"item":call}))?;
    store.event(&json!({"kind":"compaction","threadId":source,"items":[call,
        river_pilot_harness::Item::function_call_output("pending", river_pilot_harness::compaction::NOT_YET_AVAILABLE)
    ]}))?;
    message(&mut store, &source, "cutoff")?;
    let original = store.history(&source)?.active;
    let fork = store.fork(&source, Some("cutoff"))?;
    let mut history = store.history(&fork.id)?.active;
    let outputs: Vec<_> = history
        .iter()
        .filter_map(|item| match item {
            river_pilot_harness::Item::FunctionCallOutput(output) => Some(output),
            _ => None,
        })
        .collect();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].call_id, "pending");
    assert!(outputs[0].output.contains(&source));
    assert_eq!(
        river_pilot_harness::compaction::repair(&mut history, &Default::default()),
        0
    );
    assert_eq!(store.history(&source)?.active, original);
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.history(&fork.id)?.active, history);
    Ok(())
}

#[test]
fn fork_leaves_pending_questions_and_their_queue_gate_in_the_source() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "prompt")?;
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{
        "type":"function_call","call_id":"question-call","name":"ask_question","arguments":"{}"
    }}))?;
    let question = store.ask_question(
        &source,
        json!({"questions":[{"question":"Which workspace?"}]}),
    )?;
    store.event(&json!({"kind":"modelItem","threadId":source,"item":
        river_pilot_harness::Item::function_call_output("question-call", json!({"id":question.id,"status":"awaiting_answer"}).to_string())
    }))?;
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{
        "type":"message","id":"reply","role":"assistant","content":[{"type":"output_text","text":"Waiting for your choice"}]
    }}))?;
    store.event(&json!({"kind":"item","threadId":source,"item":{
        "id":"reply","threadId":source,"kind":"assistant","state":"complete","text":"Waiting for your choice"
    }}))?;
    store.pause_queue(&source)?;
    let fork = store.fork(&source, Some("reply"))?;
    assert!(store.pending_question(&fork.id)?.is_none());
    assert_eq!(store.pending_question(&source)?.unwrap().id, question.id);
    assert!(!fork.queue_paused && !fork.active_turn);
    assert_eq!(fork.status, Status::Idle);
    assert_eq!(
        store.history(&fork.id)?.active,
        store.history(&source)?.active
    );
    Ok(())
}

#[test]
fn fork_at_message_rejects_unsaved_streaming_and_foreign_messages() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let other = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &other, "foreign")?;
    for (id, kind, state) in [
        ("streaming", "assistant", "running"),
        ("unsaved", "assistant", "complete"),
        ("system", "system", "complete"),
    ] {
        store.event(&json!({"kind":"item","threadId":source,"item":{"id":id,"threadId":source,"kind":kind,"text":"Not a saved message","state":state}}))?;
    }
    let before = store.snapshot()?;
    for id in ["streaming", "unsaved", "system", "foreign", "missing"] {
        assert!(store.fork(&source, Some(id)).is_err(), "{id}");
    }
    assert_eq!(store.snapshot()?, before);
    Ok(())
}

#[test]
fn fork_empty_and_unfinished_sources_and_reject_unready_workspaces_atomically() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let empty = store.fork(&source, None)?;
    assert!(store.history(&empty.id)?.active.is_empty());
    store.event(&json!({"kind":"status","threadId":source,"status":"running"}))?;
    message(&mut store, &source, "unfinished first turn")?;
    let fork = store.fork(&source, None)?;
    assert!(store.history(&fork.id)?.active.is_empty());
    assert!(items(&store, &fork.id)?.is_empty());
    let mut thread = store.thread(&source)?;
    thread.setup = Some(Setup {
        state: SetupState::Preparing,
        detail: "Preparing workspace".into(),
        reason: None,
    });
    store.save_thread(&thread)?;
    let before = store.snapshot()?;
    assert!(store.fork(&source, None).is_err());
    assert!(store.fork("missing", None).is_err());
    assert_eq!(store.snapshot()?, before);
    Ok(())
}

#[test]
fn a_fork_of_a_moved_thread_is_writable_here() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "before the move")?;
    let mut thread = store.thread(&source)?;
    thread.moved_to = Some(crate::model::MovedTo {
        host: "h2".into(),
        name: "Desk".into(),
        at: store.now()?,
        pending: false,
    });
    store.save_thread(&thread)?;
    let fork = store.fork(&source, None)?;
    assert!(fork.moved_to.is_none());
    assert!(store.thread(&fork.id)?.moved_to.is_none());
    store.enqueue(&fork.id, "continue here".into(), Vec::new(), Vec::new())?;
    assert!(store.thread(&source)?.moved_to.is_some());
    Ok(())
}

#[test]
fn a_fork_reads_and_stages_its_source_without_the_write_lock() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "first")?;
    let other = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    other.execute_batch("BEGIN IMMEDIATE")?;
    store.conn.busy_timeout(std::time::Duration::ZERO)?;
    let mut prepared = store.prepare_fork(&source, None)?;
    other.execute_batch("COMMIT")?;
    store.place_fork(&mut prepared)?;
    other.execute_batch("BEGIN IMMEDIATE")?;
    store.stage_history(&prepared)?;
    other.execute_batch("COMMIT")?;
    store.fill_fork(&prepared)?;
    let fork = store.set_setup(&prepared.thread.id, None)?;
    let texts = |id: &str| -> Result<Vec<Value>> {
        Ok(items(&store, id)?
            .into_iter()
            .map(|item| item["text"].clone())
            .collect())
    };
    assert_eq!(texts(&fork.id)?, texts(&source)?);
    Ok(())
}

#[test]
fn write_transactions_wait_for_concurrent_writer_instead_of_failing_on_wal_upgrade() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, root.path().to_str().unwrap())?;
    let db_path = root.path().join("threads.sqlite");

    // Hold SQLite's WAL write lock with a real write from a second connection
    // (matching `fork::execute`'s background `ForkConnection`) and release it
    // only once `store.conn`'s `busy_handler` observes contention. A `DEFERRED`
    // read-then-write transaction fails immediately on WAL upgrade without
    // invoking `busy_handler`; an `IMMEDIATE` transaction invokes
    // `busy_handler`, waits for `other` to commit, and succeeds
    // deterministically without cross-thread timestamp comparisons.
    for mode in ["post_parts", "in_transaction"] {
        let other = rusqlite::Connection::open(&db_path)?;
        other.execute_batch("BEGIN IMMEDIATE")?;
        other.execute(
            "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'concurrent_writer_probe',?2,'{}')",
            rusqlite::params![&thread, mode],
        )?;
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_guard = release_tx.clone();
        let waited = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waited_in_handler = waited.clone();
        store.conn.busy_handler(Some(move |retries| {
            waited_in_handler.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = release_tx.send(());
            std::thread::sleep(std::time::Duration::from_millis(5));
            retries < 1_000
        }))?;
        let release = std::thread::spawn(move || -> rusqlite::Result<()> {
            let _ = release_rx.recv();
            other.execute_batch("COMMIT")
        });
        let outcome = (|| -> Result<()> {
            match mode {
                "post_parts" => {
                    let events = store.post_parts(
                        &thread,
                        "peer-child",
                        "concurrent-writer-key",
                        crate::delegation::PeerKind::Message,
                        "New conversation notice while fork writer holds WAL lock",
                    )?;
                    assert_eq!(events.len(), 1);
                }
                "in_transaction" => {
                    store.in_transaction(|store| {
                        let mut row = store.thread(&thread)?;
                        row.title = "Updated under concurrent writer".into();
                        store.save_thread(&row)
                    })?;
                    assert_eq!(
                        store.thread(&thread)?.title,
                        "Updated under concurrent writer"
                    );
                }
                _ => unreachable!(),
            }
            Ok(())
        })();
        // Always unblock `release` (even if `outcome` failed before invoking
        // `busy_handler`) and restore the store's normal `busy_timeout`.
        let _ = release_guard.send(());
        let joined = release.join().expect("writer thread joined");
        store.conn.busy_timeout(std::time::Duration::from_secs(5))?;
        joined?;
        outcome?;
        assert!(
            waited.load(std::sync::atomic::Ordering::SeqCst),
            "{mode} did not contend with the concurrent WAL writer via busy_handler"
        );
    }
    Ok(())
}

#[test]
fn in_transaction_preserves_nested_savepoint_and_cleans_up_on_error_and_panic() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, root.path().to_str().unwrap())?;

    // 1. Outer error rolls back completely and leaves autocommit clean.
    let err = store
        .in_transaction(|store| -> Result<()> {
            let mut row = store.thread(&thread)?;
            row.title = "Outer rolled back".into();
            store.save_thread(&row)?;
            let _ = store.threads()?;
            anyhow::bail!("abort outer");
        })
        .unwrap_err();
    assert!(format!("{err:#}").contains("abort outer"));
    assert!(store.conn.is_autocommit());
    assert_ne!(store.thread(&thread)?.title, "Outer rolled back");
    assert!(
        store
            .threads()?
            .iter()
            .all(|t| t.title != "Outer rolled back"),
        "ThreadCache must not retain outer rolled-back state"
    );

    // 2. Nested error rolls back ONLY the inner savepoint; outer commits cleanly
    //    and ThreadCache sees the outer commit without the inner rollback.
    store.in_transaction(|store| -> Result<()> {
        let mut row = store.thread(&thread)?;
        row.title = "Outer kept".into();
        store.save_thread(&row)?;

        let inner_err = store
            .in_transaction(|store| -> Result<()> {
                let mut inner = store.thread(&thread)?;
                inner.title = "Inner rolled back".into();
                store.save_thread(&inner)?;
                // Populate ThreadCache inside the inner savepoint before failing.
                assert_eq!(
                    store
                        .threads()?
                        .into_iter()
                        .find(|t| t.id == thread)
                        .expect("thread present")
                        .title,
                    "Inner rolled back"
                );
                anyhow::bail!("abort inner");
            })
            .unwrap_err();
        assert!(format!("{inner_err:#}").contains("abort inner"));
        assert!(!store.conn.is_autocommit());
        assert_eq!(store.thread(&thread)?.title, "Outer kept");
        assert_eq!(
            store
                .threads()?
                .into_iter()
                .find(|t| t.id == thread)
                .expect("thread present")
                .title,
            "Outer kept",
            "ThreadCache must invalidate after nested savepoint rollback"
        );
        Ok(())
    })?;
    assert!(store.conn.is_autocommit());
    assert_eq!(store.thread(&thread)?.title, "Outer kept");

    // 3. Panic unwinding inside `in_transaction` rolls back and leaves the
    //    connection clean for subsequent writes.
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = store.in_transaction(|store| -> Result<()> {
            let mut row = store.thread(&thread)?;
            row.title = "Panicked write".into();
            store.save_thread(&row)?;
            panic!("boom inside in_transaction");
        });
    }));
    assert!(panicked.is_err());
    assert!(store.conn.is_autocommit());
    assert_eq!(store.thread(&thread)?.title, "Outer kept");

    // Subsequent transaction succeeds cleanly on the same Store.
    store.in_transaction(|store| -> Result<()> {
        let mut row = store.thread(&thread)?;
        row.title = "After panic".into();
        store.save_thread(&row)
    })?;
    assert_eq!(store.thread(&thread)?.title, "After panic");
    Ok(())
}

#[derive(Default)]
struct Recorder(Mutex<Vec<Value>>);

impl Events for Recorder {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        if name == "river-pilot-event" {
            self.0.lock().push(payload);
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_fork_announces_only_itself_and_the_threads_it_moved() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cwd = root.path().to_str().unwrap();
    let source = create(&mut store, cwd)?;
    create(&mut store, cwd)?;
    create(&mut store, cwd)?;
    let state = State::new(
        Install {
            root: root.path().to_owned(),
            resource_dir: root.path().to_owned(),
            system_config_dir: root.path().to_owned(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    let events = Arc::new(Recorder::default());
    let core = Core::new(Arc::new(state), events.clone(), Arc::new(NoopPlatform));
    let fork = crate::fork::execute(&core, source, None).await?;
    let announced: Vec<String> = events
        .0
        .lock()
        .iter()
        .filter(|event| event["kind"] == "thread")
        .filter_map(|event| event["threadId"].as_str().map(str::to_owned))
        .collect();
    assert!(!announced.is_empty(), "the fork is announced");
    assert!(
        announced.iter().all(|id| *id == fork.id),
        "only the fork moved, so only the fork is announced: {announced:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_fork_announces_its_copied_history_without_its_items() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    for index in 0..200 {
        message(
            &mut store,
            &source,
            &format!("message {index}: {}", "x".repeat(200)),
        )?;
    }
    let state = State::new(
        Install {
            root: root.path().to_owned(),
            resource_dir: root.path().to_owned(),
            system_config_dir: root.path().to_owned(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    let events = Arc::new(Recorder::default());
    let core = Core::new(Arc::new(state), events.clone(), Arc::new(NoopPlatform));
    let fork = crate::fork::execute(&core, source, None).await?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let announced = loop {
        let copied = events
            .0
            .lock()
            .iter()
            .find(|event| {
                event["kind"] == "thread"
                    && event["threadId"] == fork.id.as_str()
                    && event["thread"]["setup"].is_null()
            })
            .cloned();
        if let Some(event) = copied {
            break event;
        }
        assert!(
            Instant::now() < deadline,
            "the fork's copied history is announced"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(items(&core.state.store.lock(), &fork.id)?.len(), 200);
    assert_eq!(announced["items"], json!([]));
    let bytes = announced.to_string().len();
    assert!(bytes < 4096, "the announcement is {bytes} bytes");
    Ok(())
}

#[test]
fn a_fork_a_crash_left_copying_its_history_is_removed_at_startup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (source, fork, preparing, replica) = {
        let mut store = Store::open(root.path())?;
        let cwd = root.path().to_str().unwrap();
        let source = create(&mut store, cwd)?;
        message(&mut store, &source, "first")?;
        let mut fork = store.fork(&source, None)?;
        fork.setup = Some(Setup {
            state: SetupState::Preparing,
            detail: "Copying history".into(),
            reason: None,
        });
        store.save_thread(&fork)?;
        let preparing = create(&mut store, cwd)?;
        let mut preparing = store.thread(&preparing)?;
        preparing.setup = Some(Setup {
            state: SetupState::Preparing,
            detail: "Preparing workspace".into(),
            reason: None,
        });
        store.save_thread(&preparing)?;
        let mut replica = store.fork(&source, None)?;
        replica.host = "another-daemon".into();
        replica.setup = Some(Setup {
            state: SetupState::Preparing,
            detail: "Copying history".into(),
            reason: None,
        });
        store.save_thread(&replica)?;
        (source, fork.id, preparing.id, replica.id)
    };
    let store = Store::open(root.path())?;
    assert!(
        store.find_thread(&fork)?.is_none(),
        "the partial fork is removed"
    );
    let leftover: i64 = store.conn.query_row(
        "SELECT (SELECT count(*) FROM events WHERE thread_id=?1)
            + (SELECT count(*) FROM items WHERE thread_id=?1)",
        [&fork],
        |row| row.get(0),
    )?;
    assert_eq!(leftover, 0, "the partial fork's rows are removed");
    assert!(store.find_thread(&source)?.is_some());
    assert!(
        store.find_thread(&preparing)?.is_some(),
        "a workspace setup in progress is not a partial fork"
    );
    assert!(
        store.find_thread(&replica)?.is_some(),
        "another daemon's fork, still copying there, is left for its owner"
    );
    Ok(())
}

#[test]
fn history_is_copied_in_chunks_of_at_most_500_rows_and_1_mib() {
    use crate::fork::chunks;
    let mib = 1 << 20;
    assert_eq!(chunks(&[]), Vec::<(i64, i64)>::new());
    assert_eq!(chunks(&[(1, 10), (2, 10), (3, 10)]), [(1, 3)]);
    assert_eq!(chunks(&[(1, mib), (2, 1), (5, 1)]), [(1, 1), (2, 5)]);
    assert_eq!(
        chunks(&[(1, 1), (2, mib * 2), (3, 1)]),
        [(1, 1), (2, 2), (3, 3)]
    );
    let many: Vec<(i64, i64)> = (1..=501).map(|n| (n, 1)).collect();
    assert_eq!(chunks(&many), [(1, 500), (501, 501)]);
    let sizes = [1, 700, 40_000, 300_000, 900_000, mib + 1, 3 * mib, 12];
    let mixed: Vec<(i64, i64)> = (1..=5_000)
        .map(|n| (n, sizes[(n as usize * 7 + n as usize / 3) % sizes.len()]))
        .collect();
    let ranges = chunks(&mixed);
    let mut next = 1;
    for (start, end) in ranges {
        assert_eq!(start, next, "chunks cover every row in order");
        let rows = &mixed[(start - 1) as usize..end as usize];
        let bytes: i64 = rows.iter().map(|(_, bytes)| bytes).sum();
        assert!(rows.len() <= 500, "{start}..={end} has {} rows", rows.len());
        assert!(
            bytes <= mib || rows.len() == 1,
            "{start}..={end} has {bytes} bytes in {} rows",
            rows.len()
        );
        next = end + 1;
    }
    assert_eq!(next, 5_001);
}

#[test]
fn a_fork_budgets_rows_by_bytes_and_copies_one_over_1_mib_alone() -> Result<()> {
    use crate::fork::{chunks, rows_and_sizes};
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let texts = [
        "é".repeat(300_000),
        "日本".repeat(100_000),
        "ascii".into(),
        "ü".repeat(600_000),
        "ok".into(),
    ];
    for (n, text) in texts.iter().enumerate() {
        let id = format!("m{n}");
        store.event(&json!({"kind":"modelItem","threadId":source,"item":{"type":"message","id":id,"role":"user","content":[{"type":"input_text","text":text}]}}))?;
        store.event(&json!({"kind":"item","threadId":source,"item":{"id":id,"threadId":source,"kind":"user","text":text,"state":"complete"}}))?;
    }
    let mut prepared = store.prepare_fork(&source, None)?;
    store.place_fork(&mut prepared)?;
    store.stage_history(&prepared)?;
    let mut oversized = 0;
    for table in ["fork_events", "fork_items"] {
        let bytes: HashMap<i64, usize> = store
            .conn
            .prepare(&format!("SELECT n,body FROM temp.{table}"))?
            .query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?.len())))?
            .collect::<rusqlite::Result<_>>()?;
        let mut alone = Vec::new();
        for (start, end) in chunks(&rows_and_sizes(&store.conn, table)?) {
            let rows: Vec<usize> = (start..=end)
                .filter_map(|n| bytes.get(&n).copied())
                .collect();
            let total: usize = rows.iter().sum();
            assert!(
                rows.len() <= 500,
                "{table} {start}..={end} copies {} rows",
                rows.len()
            );
            assert!(
                total <= 1 << 20 || rows.len() == 1,
                "{table} {start}..={end} copies {total} bytes in {} rows",
                rows.len()
            );
            if total > 1 << 20 {
                alone.push(start);
            }
        }
        let mut over: Vec<i64> = bytes
            .iter()
            .filter(|(_, bytes)| **bytes > 1 << 20)
            .map(|(n, _)| *n)
            .collect();
        over.sort_unstable();
        assert_eq!(alone, over, "each {table} row over 1 MiB is copied alone");
        oversized += over.len();
    }
    assert!(oversized >= 2, "the fork stages rows over 1 MiB");
    store.fill_fork(&prepared)?;
    let fork = store.set_setup(&prepared.thread.id, None)?;
    let texts_of = |id: &str| -> Result<Vec<String>> {
        Ok(items(&store, id)?
            .iter()
            .map(|item| item["text"].as_str().unwrap_or_default().to_owned())
            .collect())
    };
    assert_eq!(texts_of(&fork.id)?, texts);
    assert_eq!(texts_of(&fork.id)?, texts_of(&source)?);
    Ok(())
}

#[test]
fn a_fork_keeps_the_workspace_its_source_had_when_staged() -> Result<()> {
    let root = tempfile::tempdir()?;
    let elsewhere = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cwd = root.path().to_str().unwrap();
    let source = create(&mut store, cwd)?;
    message(&mut store, &source, "first")?;
    let mut prepared = store.prepare_fork(&source, None)?;
    store.bind(
        &source,
        Workspace {
            cwd: elsewhere.path().to_str().unwrap().into(),
            repository: None,
            branch: None,
            head: None,
            dirty: true,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    store.place_fork(&mut prepared)?;
    store.fill_fork(&prepared)?;
    let fork = store.set_setup(&prepared.thread.id, None)?;
    let saved: String = store.conn.query_row(
        "SELECT json_extract(body,'$.cwd') FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
        [&fork.id],
        |row| row.get(0),
    )?;
    assert_eq!(saved, cwd);
    assert_eq!(fork.cwd, cwd);
    Ok(())
}

#[test]
#[ignore = "seeds a thread whose fork copies about 450 MB; run on a rig with --ignored --nocapture"]
fn forking_a_long_thread_never_holds_the_write_lock_for_long() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let pad = "replace(hex(zeroblob(855)),'0','x')";
    store.conn.execute(
        &format!(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<27999),
                k(j) AS (VALUES(0),(1),(2),(3),(4))
             INSERT INTO events(thread_id,body) SELECT ?1, CASE j
                WHEN 0 THEN json_object('kind','modelItem','threadId',?1,'item',json_object('type','message','id','m'||i,'role','user','content',json_array(json_object('type','input_text','text',{pad}))))
                WHEN 1 THEN json_object('kind','item','threadId',?1,'item',json_object('id','m'||i,'threadId',?1,'kind','user','state','complete','text',{pad}))
                WHEN 2 THEN json_object('kind','modelItem','threadId',?1,'item',json_object('type','function_call','call_id','c'||i,'name','bash','arguments',{pad}))
                WHEN 3 THEN json_object('kind','modelItem','threadId',?1,'item',json_object('type','function_call_output','call_id','c'||i,'output',{pad}))
                ELSE json_object('kind','item','threadId',?1,'item',json_object('id','c'||i,'threadId',?1,'kind','tool','state','complete','text',{pad}))
             END FROM n, k ORDER BY i, j"
        ),
        [&source],
    )?;
    store.conn.execute(
        "INSERT INTO items(thread_id,id,body,seq)
         SELECT ?1,json_extract(body,'$.item.id'),json_extract(body,'$.item'),seq
         FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='item'",
        [&source],
    )?;
    let writer = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    writer.busy_timeout(Duration::from_secs(5))?;
    // The daemon's own connection leaves checkpoints to a background task.
    writer.pragma_update(None, "wal_autocheckpoint", 0)?;
    let done = Arc::new(AtomicBool::new(false));
    let writing = {
        let done = done.clone();
        std::thread::Builder::new()
            .name("steady-writer".into())
            .spawn(move || {
                let (mut written, mut failed, mut slowest) = (0u64, 0u64, Duration::ZERO);
                while !done.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    match writer.execute(
                        "INSERT INTO journal(kind,text,data) VALUES('test','steady write','{}')",
                        [],
                    ) {
                        Ok(_) => written += 1,
                        Err(_) => failed += 1,
                    }
                    slowest = slowest.max(started.elapsed());
                    std::thread::sleep(Duration::from_millis(5));
                }
                (written, failed, slowest)
            })?
    };
    let started = Instant::now();
    let mut prepared = store.prepare_fork(&source, None)?;
    store.place_fork(&mut prepared)?;
    let placed = started.elapsed();
    let longest = store.fill_fork(&prepared)?;
    let fork = store.set_setup(&prepared.thread.id, None)?;
    let total = started.elapsed();
    done.store(true, Ordering::Relaxed);
    let (written, failed, slowest) = writing
        .join()
        .map_err(|_| anyhow::anyhow!("the steady writer panicked"))?;
    let (events, items, megabytes): (i64, i64, i64) = store.conn.query_row(
        "SELECT (SELECT count(*) FROM events WHERE thread_id=?1),
            (SELECT count(*) FROM items WHERE thread_id=?1),
            ((SELECT coalesce(sum(length(body)),0) FROM events WHERE thread_id=?1)
                + (SELECT coalesce(sum(length(body)),0) FROM items WHERE thread_id=?1)) / 1048576",
        [&fork.id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    println!(
        "placed the fork in {placed:?}; copied {events} events and {items} items ({megabytes} MB) by {total:?}; longest write transaction {longest:?}; meanwhile another connection wrote {written} times, {failed} failed, slowest {slowest:?}"
    );
    assert!(events >= 140_000, "the whole history is copied");
    assert!(placed < Duration::from_secs(1), "placed in {placed:?}");
    assert_eq!(failed, 0, "no concurrent write fails");
    assert!(
        longest < Duration::from_secs(1),
        "longest write transaction {longest:?}"
    );
    Ok(())
}

#[test]
fn a_fork_still_copying_its_history_is_not_archived() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "first")?;
    let mut fork = store.fork(&source, None)?;
    fork.setup = Some(Setup {
        state: SetupState::Preparing,
        detail: "Copying history".into(),
        reason: None,
    });
    store.save_thread(&fork)?;
    assert!(
        store.archive_thread(&fork.id).is_err(),
        "an explicit export refuses a fork still copying its history"
    );
    let archived = store.archive_changed()?;
    assert!(archived.contains(&source), "a settled thread is archived");
    assert!(
        !archived.contains(&fork.id),
        "a fork still copying its history is not archived"
    );
    Ok(())
}

#[tokio::test]
async fn a_fork_returns_before_its_history_is_copied_and_waiting_work_sees_all_of_it() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    for text in ["first", "second", "third"] {
        message(&mut store, &source, text)?;
    }
    let state = State::new(
        Install {
            root: root.path().to_owned(),
            resource_dir: root.path().to_owned(),
            system_config_dir: root.path().to_owned(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    let events = Arc::new(Recorder::default());
    let core = Core::new(Arc::new(state), events.clone(), Arc::new(NoopPlatform));
    let fork = crate::fork::execute(&core, source.clone(), None).await?;
    assert!(
        fork.setup.is_some(),
        "the fork returns marked as copying its history"
    );
    let ready = crate::action::await_setup(&core, &fork.id).await?;
    assert!(ready.setup.is_none(), "the copy finishes");
    let texts = |id: &str| -> Result<Vec<Value>> {
        Ok(items(&core.state.store.lock(), id)?
            .into_iter()
            .map(|item| item["text"].clone())
            .collect())
    };
    assert_eq!(texts(&fork.id)?, texts(&source)?);
    Ok(())
}

/// The store's lock goes with the last connection to its database, not
/// with the store: a fork's writer, on a connection of its own, keeps the
/// lock after the fork that started it is cancelled and the store and every
/// core are gone, as when the runtime is shut down under it, until it ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_fork_writer_keeps_the_store_locked_after_the_store_is_gone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let lock = crate::store::Exclusive::acquire(root.path(), "river-pilot-daemon")?;
    let mut store = Store::open_locked(root.path(), crate::store::StoreLock::new(lock))?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "first")?;
    let database = std::path::PathBuf::from(
        store
            .conn
            .path()
            .ok_or_else(|| anyhow::anyhow!("no database path"))?,
    );
    let state = State::new(
        Install {
            root: root.path().to_owned(),
            resource_dir: root.path().to_owned(),
            system_config_dir: root.path().to_owned(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    let core = Core::new(
        Arc::new(state),
        Arc::new(Recorder::default()),
        Arc::new(NoopPlatform),
    );
    // The fork's writer opens its connection and holds there, mid-fork.
    let (reached, opened) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    crate::fork::WRITER_HOLDS
        .lock()
        .insert(database, (reached, held));
    let forking = tokio::spawn({
        let core = core.clone();
        async move { crate::fork::execute(&core, source, None).await }
    });
    tokio::task::spawn_blocking(move || opened.recv()).await??;
    // What started it is cancelled, and every holder of the store goes.
    forking.abort();
    let _ = forking.await;
    drop(core);
    let lock = root.path().join("store.lock");
    assert_eq!(
        crate::store::lock_held(&lock),
        Some(true),
        "held while the fork's writer still has its connection"
    );
    release.send(())?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while crate::store::lock_held(&lock) != Some(false) {
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "the lock outlived the fork's writer"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Ok(())
}

#[test]
fn a_source_whose_history_is_replaced_before_staging_is_not_forked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "first")?;
    let mut prepared = store.prepare_fork(&source, None)?;
    store.place_fork(&mut prepared)?;
    store.conn.execute_batch(&format!(
        "CREATE TEMP TABLE replaced AS SELECT at, body FROM events WHERE thread_id='{source}' ORDER BY seq;
         DELETE FROM events WHERE thread_id='{source}';
         INSERT INTO events(thread_id, at, body) SELECT '{source}', at, body FROM temp.replaced;"
    ))?;
    assert!(
        store.stage_history(&prepared).is_err(),
        "an import that renumbered the source's history between preparing and staging refuses the fork"
    );
    Ok(())
}

/// A linked peer daemon whose hello named `capabilities`.
struct Linked(&'static [&'static str]);

impl crate::peers::Session for Linked {
    fn request(
        &self,
        _: crate::session::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async { anyhow::bail!("this peer answers no calls") })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": self.0}})
    }
}

const LEGACY: &str = "legacy-host";
const LEGACY_CAPABILITIES: &[&str] = &[crate::session::HOSTS_CAPABILITY];
const CURRENT: &str = "current-host";
const CURRENT_CAPABILITIES: &[&str] = &[
    crate::session::HOSTS_CAPABILITY,
    crate::link::FORK_COMPLETION,
];

/// A daemon owning a source thread with history, linked to a peer without
/// `FORK_COMPLETION` and to one with it.
fn linked_owner(root: &std::path::Path) -> Result<(Core, String)> {
    let mut store = Store::open(root)?;
    let source = create(&mut store, root.to_str().unwrap())?;
    for text in ["first", "second", "third"] {
        message(&mut store, &source, text)?;
    }
    let state = State::new(
        Install {
            root: root.to_owned(),
            resource_dir: root.to_owned(),
            system_config_dir: root.to_owned(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    let core = Core::new(
        Arc::new(state),
        Arc::new(Recorder::default()),
        Arc::new(NoopPlatform),
    );
    for (host, capabilities) in [
        (LEGACY, LEGACY_CAPABILITIES),
        (CURRENT, CURRENT_CAPABILITIES),
    ] {
        core.state.peers.register(Arc::new(crate::peers::Peer::new(
            host.into(),
            host.into(),
            Arc::new(Linked(capabilities)),
        )))?;
    }
    Ok((core, source))
}

#[tokio::test]
async fn a_peer_without_fork_completion_gets_no_copying_fork_in_a_snapshot() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, source) = linked_owner(root.path())?;
    let fork = {
        let mut store = core.state.store.lock();
        let mut prepared = store.prepare_fork(&source, None)?;
        store.place_fork(&mut prepared)?;
        prepared.thread.id.clone()
    };
    let listed = |snapshot: &Value| {
        snapshot["threads"]
            .as_array()
            .is_some_and(|threads| threads.iter().any(|thread| thread["id"] == fork.as_str()))
    };
    for (host, shown) in [(LEGACY, false), (CURRENT, true)] {
        let snapshot = crate::session::handle(
            &core,
            crate::action::Actor::Peer(host.into()),
            crate::session::Request::Snapshot,
        )
        .await?;
        assert_eq!(listed(&snapshot), shown, "{host}");
    }
    core.state.store.lock().set_setup(&fork, None)?;
    let snapshot = crate::session::handle(
        &core,
        crate::action::Actor::Peer(LEGACY.into()),
        crate::session::Request::Snapshot,
    )
    .await?;
    assert!(listed(&snapshot), "the copied fork is listed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fork_a_peer_without_fork_completion_asks_for_is_answered_once_copied() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, source) = linked_owner(root.path())?;
    for (host, copied) in [(LEGACY, true), (CURRENT, false)] {
        let fork = crate::session::handle(
            &core,
            crate::action::Actor::Peer(host.into()),
            crate::session::Request::Act {
                action: crate::action::Action::ForkThread {
                    id: source.clone(),
                    item: None,
                },
            },
        )
        .await?;
        assert_eq!(fork["setup"].is_null(), copied, "{host}: {fork}");
        if copied {
            let id = fork["id"].as_str().unwrap();
            let store = core.state.store.lock();
            assert_eq!(
                items(&store, id)?.len(),
                items(&store, &source)?.len(),
                "the answer names a fork whose history is all there"
            );
        }
    }
    Ok(())
}

/// A fork of a stopped thread starts as a fresh one: it has run no turn, so
/// it carries neither its source's pause nor the marks that mean one (Stop's,
/// Stop All's and Stop All's interruption), and Resume All leaves it alone.
#[test]
fn a_fork_of_a_stopped_thread_carries_no_stop_marks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "work")?;
    let mut stopped = store.thread(&source)?;
    stopped.queue_paused = true;
    stopped.stopped_by_user = true;
    stopped.stopped_by_all = true;
    stopped.interrupted_by_all = true;
    store.save_thread(&stopped)?;
    let fork = store.fork(&source, None)?;
    let fork = store.thread(&fork.id)?;
    assert!(!fork.queue_paused);
    assert!(
        !fork.stopped_by_user && !fork.stopped_by_all && !fork.interrupted_by_all,
        "the fork carries no stop marks"
    );
    let source = store.thread(&source)?;
    assert!(
        source.queue_paused && source.stopped_by_all && source.interrupted_by_all,
        "the source stays as Stop All left it"
    );
    Ok(())
}
