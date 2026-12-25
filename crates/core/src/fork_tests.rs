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
    // Only post-compaction items are eagerly copied; pre-compaction items stay on
    // `source` and are served on demand through `transcript_page`.
    let copied = items(&store, &fork.id)?;
    assert_eq!(copied.len(), 1);
    assert_eq!(copied[0]["id"], "after compaction");
    assert!(
        copied
            .iter()
            .all(|item| item["threadId"] == fork.id && item["originThreadId"] == source)
    );
    let page = store.transcript_page(&fork.id, None)?;
    let visible = page["items"].as_array().unwrap();
    assert_eq!(visible.len(), 2);
    assert_eq!(visible[0]["id"], "before compaction");
    assert_eq!(visible[1]["id"], "after compaction");
    assert!(
        visible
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
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;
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
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;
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
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;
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
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;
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
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;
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
        let (a, g) = crate::team_sharing::tool::test_gate();
        store.place_fork(&mut prepared, (&a, &g))?;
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

/// Copying a long thread's history into a fork must not emit every copied item
/// into `log` (which would stream the entire transcript from seq 1 to attached
/// windows), while still recording one latest item seq on completion for peer
/// sync, triggering a single projector turn fold, and logging subsequent live
/// items normally.
#[tokio::test(flavor = "multi_thread")]
async fn a_fork_does_not_stream_copied_items_through_the_change_log() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    for index in 0..120 {
        message(&mut store, &source, &format!("before-{index}"))?;
    }
    store.event(&json!({
        "kind": "compaction",
        "threadId": source,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    for index in 0..130 {
        message(&mut store, &source, &format!("after-{index}"))?;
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
    let core = Core::new(
        Arc::new(state),
        Arc::new(Recorder::default()),
        Arc::new(NoopPlatform),
    );
    let before = crate::log::head(&core.state.store.lock().conn)?;
    let fork = crate::fork::execute(&core, source.clone(), None).await?;
    let ready = crate::action::await_setup(&core, &fork.id).await?;
    assert!(ready.setup.is_none());

    {
        let store = core.state.store.lock();
        // Only the 130 post-compaction items are eagerly copied; the 120
        // pre-compaction items stay on `source` and load on demand via `transcript_page`.
        let copied = items(&store, &fork.id)?;
        assert_eq!(copied.len(), 130);

        let page = store.transcript_page(&fork.id, None)?;
        let page_items = page["items"].as_array().unwrap();
        assert_eq!(page_items.len(), 100);
        assert_eq!(page_items[0]["text"], "after-30");
        assert_eq!(page_items[99]["text"], "after-129");
        let page2 = store.transcript_page(&fork.id, page["before"].as_i64())?;
        let page2_items = page2["items"].as_array().unwrap();
        assert_eq!(page2_items.len(), 100);
        assert_eq!(page2_items[0]["text"], "before-50");
        assert_eq!(page2_items[99]["text"], "after-29");
        let page3 = store.transcript_page(&fork.id, page2["before"].as_i64())?;
        let page3_items = page3["items"].as_array().unwrap();
        assert_eq!(page3_items.len(), 50);
        assert_eq!(page3_items[0]["text"], "before-0");
        assert_eq!(page3_items[49]["text"], "before-49");
        assert!(page3["before"].is_null());
        assert!(
            page["before"].as_i64().is_some(),
            "older history stays behind the page cursor"
        );
        assert_eq!(page_items[0]["id"], "after-30");
        assert_eq!(page_items[99]["id"], "after-129");

        // Current window tails (`skip_fork_items: true`) must omit all copied
        // fork items while still delivering the fork's thread row.
        let mut cursor = before;
        let mut saw_ready_thread = false;
        for _ in 0..10 {
            let tail = crate::log::tail_batch(
                &store.conn,
                cursor,
                crate::log::Scope::Window {
                    turns: false,
                    skip_fork_items: true,
                },
                crate::log::Limits {
                    rows: 1_000,
                    bytes: 4 << 20,
                },
            )?;
            assert!(
                !tail
                    .entries
                    .iter()
                    .any(|entry| entry.tbl == "items" && entry.thread.as_deref() == Some(&fork.id)),
                "current window tail must not replay copied fork items"
            );
            if tail
                .entries
                .iter()
                .any(|entry| entry.tbl == "threads" && entry.key == fork.id)
            {
                saw_ready_thread = true;
            }
            if tail.through == cursor {
                break;
            }
            cursor = tail.through;
        }
        assert!(
            saw_ready_thread,
            "window tail still delivers the fork thread row"
        );

        // Legacy/rollback tails (`skip_fork_items: false`) and peer sync still
        // see the intact `log` entries and `log_items_latest`.
        let legacy = crate::log::tail_batch(
            &store.conn,
            before,
            crate::log::Scope::Window {
                turns: false,
                skip_fork_items: false,
            },
            crate::log::Limits {
                rows: 1_000,
                bytes: 4 << 20,
            },
        )?;
        assert_eq!(
            legacy
                .entries
                .iter()
                .filter(|entry| entry.tbl == "items" && entry.thread.as_deref() == Some(&fork.id))
                .count(),
            130,
            "legacy/rollback window tails retain the intact log entries for copied post-compaction items"
        );

        let latest_item_seq: Option<i64> = store
            .conn
            .query_row(
                "SELECT seq FROM log_items_latest WHERE thread_id=?1",
                [&fork.id],
                |row| row.get(0),
            )
            .ok();
        assert!(
            latest_item_seq.is_some_and(|seq| seq > before.0),
            "log_items_latest must record fork completion for peer sync"
        );
    }

    let (_, _, written) = crate::projector::tail(&core, before)?;
    assert!(
        written.contains(&fork.id),
        "projector must schedule a turn fold once the fork finishes copying"
    );

    // Subsequent live messages on the completed fork stream through current window tails normally.
    let after_copy = crate::log::head(&core.state.store.lock().conn)?;
    message(&mut core.state.store.lock(), &fork.id, "live-after-fork")?;
    let live_tail = crate::log::tail_batch(
        &core.state.store.lock().conn,
        after_copy,
        crate::log::Scope::Window {
            turns: false,
            skip_fork_items: true,
        },
        crate::log::Limits {
            rows: 1_000,
            bytes: 4 << 20,
        },
    )?;
    assert_eq!(
        live_tail
            .entries
            .iter()
            .filter(|entry| entry.tbl == "items" && entry.thread.as_deref() == Some(&fork.id))
            .count(),
        1,
        "live items written after fork completion must reach current window tails"
    );
    Ok(())
}

/// A `turns` read that happens while a fork is still copying persists an empty
/// or partial `turns_through` position. Completing the fork must invalidate
/// that position so `sync::turns`, `projector::tail`, and startup recovery
/// (`turn_rows::behind`) all refold the full copied history.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_fold_made_while_copying_is_invalidated_when_the_fork_completes() -> Result<()> {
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
    let core = Core::new(
        Arc::new(state),
        Arc::new(Recorder::default()),
        Arc::new(NoopPlatform),
    );
    let mut prepared = {
        let mut store = core.state.store.lock();
        let mut prepared = store.prepare_fork(&source, None)?;
        let (a, g) = crate::team_sharing::tool::test_gate();
        store.place_fork(&mut prepared, (&a, &g))?;
        prepared
    };
    let fork_id = prepared.thread.id.clone();

    // Put the copying fork into `directory` and simulate an older desktop/iOS
    // client reading `turns` before any items have been copied.
    let _ = crate::projector::backfill(&core)?;
    let mid_copy = crate::sync::turns(
        &core,
        crate::sync::TurnsArgs {
            thread_id: Some(fork_id.clone()),
            thread_ids: Vec::new(),
            before: None,
            limit_bytes: None,
            limit_rows: None,
            full: false,
        },
    )?;
    assert_eq!(mid_copy["entries"].as_array().unwrap().len(), 0);
    assert!(
        crate::turn_rows::position(&core.state.store.lock().conn, &fork_id)?.is_some(),
        "mid-copy turns read persisted a turns_through position"
    );

    let before_complete = crate::log::head(&core.state.store.lock().conn)?;
    {
        let mut store = core.state.store.lock();
        store.fill_fork(&prepared)?;
        prepared.thread = store.set_setup(&fork_id, None)?;
    }

    {
        let store = core.state.store.lock();
        let head = crate::log::head(&store.conn)?;
        assert!(
            crate::turn_rows::stale(&store.conn, &fork_id, head)?.is_some(),
            "fork completion must mark the mid-copy turn fold stale"
        );
        assert!(
            crate::turn_rows::behind(&store.conn, &store.host)?.contains(&fork_id),
            "startup recovery must consider the completed fork behind until refolded"
        );
    }

    let (_, _, written) = crate::projector::tail(&core, before_complete)?;
    assert!(
        written.contains(&fork_id),
        "projector::tail must schedule a refold when the fork completes"
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let after = crate::sync::turns(
            &core,
            crate::sync::TurnsArgs {
                thread_id: Some(fork_id.clone()),
                thread_ids: Vec::new(),
                before: None,
                limit_bytes: None,
                limit_rows: None,
                full: false,
            },
        )?;
        let serialized = after.to_string();
        if ["first", "second", "third"]
            .iter()
            .all(|text| serialized.contains(text))
        {
            break;
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "completed fork turns must include all copied items after background catch_up: {serialized}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn fork_deduplicates_streamed_item_snapshots_and_whole_idle_copies() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let request = store.enqueue(&source, "prompt".into(), vec![], vec![])?;
    message(&mut store, &source, &request.id)?;
    store
        .event(&json!({"kind": "status", "threadId": source, "status": "running", "turn": true}))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": source,
        "item": {
            "type": "message",
            "id": "reply-1",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "final answer"}]
        }
    }))?;
    // Multiple streaming snapshots for the same item plus a completed snapshot.
    for (state, text) in [
        ("running", "fin"),
        ("running", "final "),
        ("complete", "final answer"),
    ] {
        store.event(&json!({
            "kind": "item",
            "threadId": source,
            "item": {
                "id": "reply-1",
                "threadId": source,
                "kind": "assistant",
                "state": state,
                "text": text
            }
        }))?;
    }
    store.event(&json!({
        "kind": "notification",
        "threadId": source,
        "inputId": request.id,
        "item": {
            "id": "notice-1",
            "threadId": source,
            "kind": "assistant",
            "state": "complete",
            "notification": true,
            "text": "milestone"
        }
    }))?;
    store.event(&json!({"kind": "status", "threadId": source, "status": "idle", "turn": false}))?;

    let fork = store.fork(&source, None)?;
    let refork = store.fork(&fork.id, None)?;

    for tid in [&fork.id, &refork.id] {
        let copied = items(&store, tid)?;
        let summary: Vec<(&str, &str)> = copied
            .iter()
            .map(|item| {
                (
                    item["id"].as_str().unwrap_or_default(),
                    item["text"].as_str().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (request.id.as_str(), request.id.as_str()),
                ("reply-1", "final answer"),
                ("notice-1", "milestone"),
            ]
        );
        let item_events: i64 = store.conn.query_row(
            "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='item'",
            [tid],
            |row| row.get(0),
        )?;
        let notification_events: i64 = store.conn.query_row(
            "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='notification'",
            [tid],
            |row| row.get(0),
        )?;
        assert_eq!(
            item_events, 2,
            "only one final kind='item' event per non-notification item should be copied"
        );
        assert_eq!(
            notification_events, 1,
            "notification events must be preserved without adding duplicate item rows"
        );
    }
    Ok(())
}

#[test]
fn chunk_pause_guarantees_long_yield_for_backed_off_writers_even_under_fast_chunks() {
    assert_eq!(
        crate::fork::chunk_pause(Duration::from_millis(8), Duration::from_millis(100)),
        Duration::from_millis(5),
        "fast uncontended chunks use the short yield within the long-yield interval"
    );
    assert_eq!(
        crate::fork::chunk_pause(Duration::from_millis(8), Duration::from_millis(500)),
        Duration::from_millis(120),
        "bounded long yield (>100 ms SQLite max busy sleep) fires once interval elapses even when every chunk is <50 ms"
    );
    assert_eq!(
        crate::fork::chunk_pause(Duration::from_millis(50), Duration::from_millis(10)),
        Duration::from_millis(120),
        "contended or slow chunks immediately trigger the long yield"
    );
}

#[test]
fn competing_writer_in_backoff_completes_under_fast_fork_chunks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let pad = "x".repeat(4000);
    store.conn.execute(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<3999)
         INSERT INTO events(thread_id,body)
         SELECT ?1, json_object('kind','modelItem','threadId',?1,'item',
            json_object('type','message','id','m'||i,'role','user','content',
                json_array(json_object('type','input_text','text',?2))))
         FROM n",
        rusqlite::params![&source, &pad],
    )?;
    let mut prepared = store.prepare_fork(&source, None)?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;

    let writer = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    writer.busy_timeout(Duration::from_secs(5))?;
    writer.pragma_update(None, "wal_autocheckpoint", 0)?;
    let done = Arc::new(AtomicBool::new(false));
    let writing = {
        let done = done.clone();
        std::thread::spawn(move || {
            let (mut ok, mut failed, mut slowest) = (0u64, 0u64, Duration::ZERO);
            while !done.load(Ordering::Relaxed) {
                let started = Instant::now();
                match writer.execute(
                    "INSERT INTO journal(kind,text,data) VALUES('test','competing','{}')",
                    [],
                ) {
                    Ok(_) => ok += 1,
                    Err(_) => failed += 1,
                }
                slowest = slowest.max(started.elapsed());
                std::thread::sleep(Duration::from_millis(2));
            }
            (ok, failed, slowest)
        })
    };

    let longest = store.fill_fork(&prepared)?;
    done.store(true, Ordering::Relaxed);
    let (ok, failed, slowest) = writing
        .join()
        .map_err(|_| anyhow::anyhow!("competing writer panicked"))?;
    assert_eq!(failed, 0, "no competing write may fail with SQLITE_BUSY");
    assert!(ok > 0, "competing writer must make progress during copy");
    assert!(
        slowest < Duration::from_secs(2),
        "bounded long yields keep competing writer latency well under 5 s timeout (slowest {slowest:?}, longest chunk {longest:?})"
    );
    Ok(())
}

#[test]
fn fork_copy_completes_under_high_duty_cycle_competing_writer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let pad = "x".repeat(4000);
    store.conn.execute(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<1999)
         INSERT INTO events(thread_id,body)
         SELECT ?1, json_object('kind','modelItem','threadId',?1,'item',
            json_object('type','message','id','m'||i,'role','user','content',
                json_array(json_object('type','input_text','text',?2))))
         FROM n",
        rusqlite::params![&source, &pad],
    )?;
    let mut prepared = store.prepare_fork(&source, None)?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;

    let mut writer = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    writer.busy_timeout(Duration::from_secs(5))?;
    writer.pragma_update(None, "synchronous", "NORMAL")?;
    writer.pragma_update(None, "wal_autocheckpoint", 0)?;
    let started = Arc::new(std::sync::Barrier::new(2));
    let done = Arc::new(AtomicBool::new(false));
    let writing = {
        let started = started.clone();
        let done = done.clone();
        std::thread::spawn(move || {
            let (mut ok, mut failed) = (0u64, 0u64);
            let mut signaled = false;
            while !done.load(Ordering::Relaxed) {
                match writer.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
                    Ok(tx) => {
                        let inserted = tx.execute(
                            "INSERT INTO journal(kind,text,data) VALUES('test','heavy','{}')",
                            [],
                        );
                        if !signaled {
                            started.wait();
                            signaled = true;
                        }
                        // Hold the WAL write lock for 90 ms with only a 1 ms release gap
                        // (~99% lock duty cycle), reproducing slow NTFS fsyncs or bursty
                        // daemon batches that starve SQLite's 100 ms default busy backoff.
                        std::thread::sleep(Duration::from_millis(90));
                        match inserted.and_then(|_| tx.commit()) {
                            Ok(()) => ok += 1,
                            Err(_) => failed += 1,
                        }
                    }
                    Err(_) => {
                        if !signaled {
                            started.wait();
                            signaled = true;
                        }
                        failed += 1;
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if !signaled {
                started.wait();
            }
            (ok, failed)
        })
    };

    started.wait();
    let filled = store.fill_fork(&prepared);
    done.store(true, Ordering::Relaxed);
    let (ok, failed) = writing
        .join()
        .map_err(|_| anyhow::anyhow!("competing writer panicked"))?;
    filled?;
    assert_eq!(failed, 0, "no competing write may fail with SQLITE_BUSY");
    assert!(ok > 0, "competing writer must make progress during copy");
    let copied: i64 = store.conn.query_row(
        "SELECT count(*) FROM events WHERE thread_id=?1",
        [&prepared.thread.id],
        |row| row.get(0),
    )?;
    assert_eq!(
        copied, 2001,
        "all 2000 source events plus idle status copied"
    );
    let timeout_ms: i64 = store
        .conn
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
    assert_eq!(
        timeout_ms, 5_000,
        "chunk copy must restore the connection's busy_timeout"
    );
    Ok(())
}

#[test]
fn fork_copy_busy_handler_restores_timeout_and_preserves_custom_handlers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "hello")?;
    let mut prepared = store.prepare_fork(&source, None)?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;
    let db_path = root.path().join("threads.sqlite");

    // 1. Failing with SQLITE_BUSY still restores the prior PRAGMA busy_timeout.
    let other = rusqlite::Connection::open(&db_path)?;
    other.execute_batch("BEGIN IMMEDIATE")?;
    store.conn.busy_timeout(Duration::from_millis(40))?;
    let err = store.fill_fork(&prepared).unwrap_err();
    assert_eq!(
        err.downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
    let restored: i64 = store
        .conn
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
    assert_eq!(restored, 40, "busy_timeout restored after SQLITE_BUSY");

    // 2. An explicit zero busy_timeout stays non-blocking and stays zero.
    store.conn.busy_timeout(Duration::ZERO)?;
    let err = store.fill_fork(&prepared).unwrap_err();
    assert_eq!(
        err.downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
    let zero: i64 = store
        .conn
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
    assert_eq!(zero, 0, "zero busy_timeout left untouched");
    other.execute_batch("COMMIT")?;

    // 3. A caller-installed custom busy_handler (where PRAGMA busy_timeout == 0)
    //    is preserved rather than overwritten.
    other.execute_batch("BEGIN IMMEDIATE")?;
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_guard = release_tx.clone();
    let waited = Arc::new(AtomicBool::new(false));
    let waited_in_handler = waited.clone();
    store.conn.busy_handler(Some(move |retries| {
        waited_in_handler.store(true, Ordering::SeqCst);
        let _ = release_tx.send(());
        std::thread::sleep(Duration::from_millis(5));
        retries < 1_000
    }))?;
    let release = std::thread::spawn(move || -> rusqlite::Result<()> {
        let _ = release_rx.recv();
        other.execute_batch("COMMIT")
    });
    let outcome = store.fill_fork(&prepared);
    let _ = release_guard.send(());
    let joined = release.join().expect("release thread joined");
    store.conn.busy_timeout(Duration::from_secs(5))?;
    joined?;
    outcome?;
    assert!(
        waited.load(Ordering::SeqCst),
        "caller-installed custom busy_handler must remain active during copy"
    );
    Ok(())
}

#[test]
fn copying_fork_transcript_page_serves_latest_source_messages_immediately() -> Result<()> {
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    for i in 1..=120 {
        message(&mut store, &source, &format!("msg-{i:03}"))?;
    }
    // Source-only control items must not appear on the fork's preview page.
    store.event(&json!({
        "kind": "item",
        "threadId": source,
        "item": {
            "id": "source-question",
            "threadId": source,
            "kind": "question",
            "state": "pending",
            "text": "Should not leak to fork"
        }
    }))?;

    // Whole-thread fork still copying (before `fill_fork` has written any fork items).
    let mut whole_prepared = store.prepare_fork(&source, None)?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut whole_prepared, (&a, &g))?;
    let whole_id = whole_prepared.thread.id.clone();

    // Non-preview callers (`Store::transcript_page`, used by `read_thread` and external
    // team transcript pagination) never receive `forkPreview` or source-seq cursors.
    let external_mid = store.transcript_page(&whole_id, None)?;
    assert!(external_mid["forkPreview"].is_null());
    assert_eq!(external_mid["items"].as_array().map(Vec::len), Some(0));
    assert!(external_mid["before"].is_null());

    // Desktop/peer latest-page reads receive the exact latest 100 items immediately
    // with `before: null` so no source-seq cursor can break across completion.
    let latest = store.transcript_page_with_preview(&whole_id, None, true)?;
    assert_eq!(latest["forkPreview"], true);
    assert!(latest["before"].is_null());
    let latest_items = latest["items"].as_array().context("preview latest items")?;
    assert_eq!(latest_items.len(), 100);
    assert_eq!(latest_items[0]["text"], "msg-021");
    assert_eq!(latest_items[99]["text"], "msg-120");
    assert!(
        latest_items
            .iter()
            .all(|item| item["threadId"] == whole_id && item["originThreadId"] == source)
    );
    assert!(
        !latest_items
            .iter()
            .any(|item| item["id"] == "source-question")
    );

    // Mid-message fork stops cleanly at the selected message boundary.
    let mut mid_prepared = store.prepare_fork(&source, Some("msg-050"))?;
    store.place_fork(&mut mid_prepared, (&a, &g))?;
    let mid_id = mid_prepared.thread.id.clone();
    let mid_page = store.transcript_page_with_preview(&mid_id, None, true)?;
    assert_eq!(mid_page["forkPreview"], true);
    assert!(mid_page["before"].is_null());
    let mid_items = mid_page["items"].as_array().context("mid preview items")?;
    assert_eq!(mid_items.len(), 50);
    assert_eq!(mid_items[0]["text"], "msg-001");
    assert_eq!(mid_items[49]["text"], "msg-050");

    // Once copying completes, both preview-enabled and external callers paginate cleanly
    // across the fork's own sequence numbers without skipping history.
    store.fill_fork(&whole_prepared)?;
    store.set_setup(&whole_id, None)?;
    let final_page = store.transcript_page_with_preview(&whole_id, None, true)?;
    assert!(final_page["forkPreview"].is_null());
    let final_items = final_page["items"].as_array().context("final items")?;
    assert_eq!(final_items.len(), 100);
    assert_eq!(final_items[0]["text"], "msg-021");
    assert_eq!(final_items[99]["text"], "msg-120");
    let cursor = final_page["before"].as_i64().context("final cursor")?;
    let earlier_external = store.transcript_page(&whole_id, Some(cursor))?;
    let earlier_items = earlier_external["items"]
        .as_array()
        .context("earlier external items")?;
    assert_eq!(earlier_items.len(), 20);
    assert_eq!(earlier_items[0]["text"], "msg-001");
    assert_eq!(earlier_items[19]["text"], "msg-020");
    assert!(earlier_external["before"].is_null());
    Ok(())
}

#[test]
fn copying_fork_preview_matches_boundary_for_later_tool_results_and_streamed_ahead_messages()
-> Result<()> {
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "first")?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": source,
        "item": {"type": "function_call", "call_id": "tool", "name": "bash", "arguments": "{}"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": source,
        "item": {
            "id": "tool",
            "threadId": source,
            "kind": "tool",
            "text": "Running",
            "state": "running",
            "tool": {"name": "bash", "arguments": {}}
        }
    }))?;
    // UI message streamed ahead of its `modelItem`, plus a second streamed-ahead
    // message whose `modelItem` lands after the fork point.
    for id in ["reply", "ahead"] {
        store.event(&json!({
            "kind": "item",
            "threadId": source,
            "item": {"id": id, "threadId": source, "kind": "assistant", "text": id, "state": "complete"}
        }))?;
    }
    store.event(&json!({
        "kind": "modelItem",
        "threadId": source,
        "item": {"type": "message", "id": "reply", "role": "assistant", "content": [{"type": "output_text", "text": "reply"}]}
    }))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": source,
        "item": {"type": "message", "id": "ahead", "role": "assistant", "content": [{"type": "output_text", "text": "ahead"}]}
    }))?;
    // Tool finishes AFTER the fork point ("reply"); preview must not leak "Later result".
    store.event(&json!({
        "kind": "modelItem",
        "threadId": source,
        "item": {"type": "function_call_output", "call_id": "tool", "output": "Later result"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": source,
        "item": {
            "id": "tool",
            "threadId": source,
            "kind": "tool",
            "text": "Later result",
            "state": "complete",
            "tool": {"name": "bash", "arguments": {}, "output": "Later result"}
        }
    }))?;

    let mut prepared = store.prepare_fork(&source, Some("reply"))?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;
    let fork_id = prepared.thread.id.clone();

    let preview = store.transcript_page_with_preview(&fork_id, None, true)?;
    let preview_items = preview["items"].as_array().context("preview items")?;

    store.fill_fork(&prepared)?;
    store.set_setup(&fork_id, None)?;
    let final_page = store.transcript_page(&fork_id, None)?;
    let final_items = final_page["items"].as_array().context("final items")?;

    let normalize = |rows: &[Value]| -> Vec<(String, String, String)> {
        rows.iter()
            .map(|item| {
                (
                    item["id"].as_str().unwrap_or_default().to_owned(),
                    item["state"].as_str().unwrap_or_default().to_owned(),
                    item["text"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect()
    };
    assert_eq!(normalize(preview_items), normalize(final_items));
    assert!(
        !preview_items
            .iter()
            .any(|item| item["id"] == "ahead" || item["text"] == "Later result"),
        "preview must exclude streamed-ahead messages and post-boundary tool outputs"
    );
    Ok(())
}

#[test]
fn copying_fork_preview_includes_archived_boundary_message_whose_item_follows_model_event()
-> Result<()> {
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "first")?;
    message(&mut store, &source, "archived-boundary")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": source,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &source, "after-compaction")?;
    let report = store.archive_cold_events(&crate::events_archive::Limits {
        rows: 1000,
        bytes: 1 << 20,
        min_age: Duration::ZERO,
    })?;
    assert!(
        report.rows > 0,
        "pre-compaction events including the boundary modelItem must be archived"
    );

    let mut prepared = store.prepare_fork(&source, Some("archived-boundary"))?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;
    let fork_id = prepared.thread.id.clone();

    let preview = store.transcript_page_with_preview(&fork_id, None, true)?;
    let preview_items = preview["items"]
        .as_array()
        .context("archived preview items")?;
    let ids: Vec<&str> = preview_items
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["first", "archived-boundary"]);
    Ok(())
}

#[test]
fn copying_fork_preview_handles_hosted_tools_without_scanning_archived_history() -> Result<()> {
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "old")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": source,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    for i in 0..160 {
        message(&mut store, &source, &format!("recent-{i:03}"))?;
    }
    store.event(&json!({
        "kind": "hostedItem",
        "threadId": source,
        "item": {
            "block": {"type": "server_tool_use", "id": "hosted-search", "name": "web_search"}
        }
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": source,
        "item": {
            "id": "hosted-search",
            "threadId": source,
            "kind": "tool",
            "state": "complete",
            "text": "Search results",
            "tool": {"name": "web_search", "arguments": {}, "output": "Search results"}
        }
    }))?;
    let report = store.archive_cold_events(&crate::events_archive::Limits {
        rows: 1000,
        bytes: 1 << 20,
        min_age: Duration::ZERO,
    })?;
    assert!(report.rows > 0);
    // Corrupt archived segment payload so any unnecessary decompression of cold
    // history during a hot hosted-tool preview immediately fails the test.
    store.conn.execute(
        "UPDATE events_archive_segments SET data = X'00010203' WHERE thread_id=?1",
        [&source],
    )?;

    let mut prepared = store.prepare_fork(&source, None)?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&a, &g))?;
    let fork_id = prepared.thread.id.clone();

    let preview = store.transcript_page_with_preview(&fork_id, None, true)?;
    assert_eq!(preview["forkPreview"], true);
    let preview_items = preview["items"]
        .as_array()
        .context("hosted preview items")?;
    let hosted = preview_items
        .iter()
        .find(|item| item["id"] == "hosted-search")
        .context("hosted tool present in preview")?;
    assert_eq!(hosted["text"], "Search results");
    assert_eq!(hosted["state"], "complete");
    Ok(())
}

#[test]
fn copying_fork_preview_bounds_hot_history_rows_examined() -> Result<()> {
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "before-filler")?;
    // Seed 3,000 non-matching hot events (beyond the 2,000-row raw scan cap)
    // directly in SQL so preview must stop at the cap instead of scanning
    // arbitrarily deep hot history.
    {
        let tx = store.conn.transaction()?;
        let mut insert = tx.prepare("INSERT INTO events(thread_id, body) VALUES(?1, ?2)")?;
        let filler = json!({"kind": "status", "threadId": source, "status": "idle"}).to_string();
        for _ in 0..3_000 {
            insert.execute(rusqlite::params![&source, &filler])?;
        }
        drop(insert);
        tx.commit()?;
    }
    message(&mut store, &source, "after-filler")?;

    // Verify SQLite uses the `events_thread` index directly with no temp sort.
    let plan: String = store.conn.query_row(
        "EXPLAIN QUERY PLAN
         SELECT body FROM events INDEXED BY events_thread
         WHERE thread_id=?1 AND seq<=?2
         ORDER BY seq DESC LIMIT ?3",
        rusqlite::params![&source, 10_000_i64, 2_000_i64],
        |row| row.get(3),
    )?;
    assert!(
        plan.contains("events_thread") && !plan.contains("TEMP B-TREE"),
        "preview event query must walk events_thread directly without sorting: {plan}"
    );

    // Whole-thread fork: `after-filler` resolves immediately at the tail and
    // the 3,000 intervening status events stop the scan at the 2,000-row cap
    // instead of scanning all the way back to `before-filler`.
    let mut whole = store.prepare_fork(&source, None)?;
    let (a, g) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut whole, (&a, &g))?;
    let whole_id = whole.thread.id.clone();

    let whole_preview = store.transcript_page_with_preview(&whole_id, None, true)?;
    assert_eq!(whole_preview["forkPreview"], true);
    let whole_items = whole_preview["items"]
        .as_array()
        .context("bounded whole preview items")?;
    assert_eq!(
        whole_items
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect::<Vec<_>>(),
        vec!["after-filler"],
        "bounded 2,000-row scan must stop before crossing 3,000 intervening hot events"
    );

    // Mid-message fork where post-boundary events exist (`source_head > boundary`):
    // both the model-membership and snapshot scans stay within the 2,000-row cap.
    message(&mut store, &source, "post-boundary")?;
    let mut mid = store.prepare_fork(&source, Some("after-filler"))?;
    store.place_fork(&mut mid, (&a, &g))?;
    let mid_id = mid.thread.id.clone();
    let mid_preview = store.transcript_page_with_preview(&mid_id, None, true)?;
    assert_eq!(
        mid_preview["items"]
            .as_array()
            .context("bounded mid preview items")?
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect::<Vec<_>>(),
        vec!["after-filler"],
        "mid-message preview resolves the selected boundary message without crossing the 2,000-row cap"
    );
    Ok(())
}

#[test]
fn fork_skips_pre_compaction_copy_and_reads_parent_on_demand_across_chains() -> Result<()> {
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path().to_str().unwrap())?;
    for i in 0..120 {
        message(&mut store, &a, &format!("a-pre-{i:03}"))?;
    }
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary-a")]
    }))?;
    for i in 0..30 {
        message(&mut store, &a, &format!("a-post-{i:03}"))?;
    }

    let b = store.fork(&a, None)?;
    let has_inheritance: bool = store.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fork_inheritance WHERE thread_id=?1)",
        [&b.id],
        |row| row.get(0),
    )?;
    assert!(
        has_inheritance,
        "local fork after compaction must record fork_inheritance instead of copying pre-compaction history"
    );
    let version: i64 = store
        .conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(
        version, 11,
        "stores holding fork_inheritance links must fence older writers at user_version 11"
    );
    assert_eq!(
        items(&store, &b.id)?.len(),
        30,
        "only post-compaction items should be copied into B"
    );
    assert_eq!(store.history(&b.id)?.active, store.history(&a)?.active);
    assert_eq!(store.history(&b.id)?.input_id, store.history(&a)?.input_id);

    // Page 1 spans B's 30 own items plus 70 on-demand items from A; Page 2 finishes A.
    let mut seen_b = Vec::new();
    let mut cursor = None;
    loop {
        let page = store.transcript_page(&b.id, cursor)?;
        let chunk = page["items"].as_array().context("B page items")?;
        assert!(
            chunk
                .iter()
                .all(|item| item["threadId"] == b.id && item["originThreadId"] == a)
        );
        seen_b.splice(
            0..0,
            chunk
                .iter()
                .filter_map(|item| item["id"].as_str().map(str::to_owned)),
        );
        cursor = page["before"].as_i64();
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen_b.len(), 150);
    assert_eq!(seen_b.first().map(String::as_str), Some("a-pre-000"));
    assert_eq!(seen_b.last().map(String::as_str), Some("a-post-029"));

    // Extend B, compact B, and fork C from B: C chains C -> B -> A seamlessly.
    for i in 0..10 {
        message(&mut store, &b.id, &format!("b-mid-{i:03}"))?;
    }
    store.event(&json!({
        "kind": "compaction",
        "threadId": b.id,
        "items": [river_pilot_harness::Item::user_text("summary-b")]
    }))?;
    for i in 0..20 {
        message(&mut store, &b.id, &format!("b-post-{i:03}"))?;
    }
    let c = store.fork(&b.id, None)?;
    assert_eq!(items(&store, &c.id)?.len(), 20);
    let mut seen_c = Vec::new();
    let mut cursor_c = None;
    loop {
        let page = store.transcript_page(&c.id, cursor_c)?;
        let chunk = page["items"].as_array().context("C page items")?;
        seen_c.splice(
            0..0,
            chunk
                .iter()
                .filter_map(|item| item["id"].as_str().map(str::to_owned)),
        );
        cursor_c = page["before"].as_i64();
        if cursor_c.is_none() {
            break;
        }
    }
    assert_eq!(seen_c.len(), 180);
    assert_eq!(seen_c.first().map(String::as_str), Some("a-pre-000"));
    assert_eq!(seen_c.last().map(String::as_str), Some("b-post-019"));

    // Reforking C at an inherited message residing only on A resolves across the chain.
    let d = store.fork(&c.id, Some("a-pre-010"))?;
    let d_page = store.transcript_page(&d.id, None)?;
    let d_ids: Vec<&str> = d_page["items"]
        .as_array()
        .context("D items")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(d_ids.len(), 11);
    assert_eq!(d_ids.first().copied(), Some("a-pre-000"));
    assert_eq!(d_ids.last().copied(), Some("a-pre-010"));

    // Deleting A leaves B's own post-compaction items and model context intact.
    let mut a_row = store.thread(&a)?;
    a_row.placement = Placement::Retired;
    store.save_thread(&a_row)?;
    store.delete_thread(&a)?;
    let after_del = store.transcript_page(&b.id, None)?;
    let after_del_items = after_del["items"]
        .as_array()
        .context("B items after parent delete")?;
    assert_eq!(after_del_items.len(), 60);
    assert_eq!(after_del_items[0]["id"], "a-post-000");
    assert_eq!(after_del_items[59]["id"], "b-post-019");
    assert!(after_del["before"].is_null());
    assert!(!store.history(&b.id)?.active.is_empty());
    Ok(())
}

#[test]
fn fork_after_compaction_preserves_pre_compaction_input_id_without_copying_old_items() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &source, "user-before-compaction")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": source,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    // No post-compaction user messages — `Store::history` must fall back to the
    // pre-compaction user message's id.
    let source_history = store.history(&source)?;
    assert_eq!(
        source_history.input_id.as_deref(),
        Some("user-before-compaction")
    );
    let fork = store.fork(&source, None)?;
    assert_eq!(items(&store, &fork.id)?.len(), 0);
    let fork_history = store.history(&fork.id)?;
    assert_eq!(fork_history.active, source_history.active);
    assert_eq!(fork_history.input_id, source_history.input_id);
    let page = store.transcript_page(&fork.id, None)?;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["id"], "user-before-compaction");
    Ok(())
}

#[test]
fn fork_after_compaction_never_decompresses_archived_pre_compaction_segments() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    for i in 0..40 {
        message(&mut store, &source, &format!("old-{i:02}"))?;
    }
    store.event(&json!({
        "kind": "compaction",
        "threadId": source,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    for i in 0..5 {
        message(&mut store, &source, &format!("new-{i:02}"))?;
    }
    let report = store.archive_cold_events(&crate::events_archive::Limits {
        rows: 1000,
        bytes: 1 << 20,
        min_age: Duration::ZERO,
    })?;
    assert!(report.rows > 0);
    // Corrupt archived segment bytes so any attempt by local fork to decompress
    // pre-compaction cold history fails immediately.
    store.conn.execute(
        "UPDATE events_archive_segments SET data = X'00010203' WHERE thread_id=?1",
        [&source],
    )?;

    let fork = store.fork(&source, None)?;
    assert_eq!(items(&store, &fork.id)?.len(), 5);
    let page = store.transcript_page(&fork.id, None)?;
    let visible = page["items"].as_array().unwrap();
    assert_eq!(visible.len(), 45);
    assert_eq!(visible[0]["id"], "old-00");
    assert_eq!(visible[44]["id"], "new-04");
    Ok(())
}

#[test]
fn fork_inheritance_enforces_flag_and_import_isolation_and_dedups_intermediate_ancestors()
-> Result<()> {
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;

    // 1. Imported manifests cannot spoof local inheritance links.
    let secret = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &secret, "secret-msg")?;
    store.set_flag(&secret, "private", true)?;
    let other_root = tempfile::tempdir()?;
    let mut other = Store::open(other_root.path())?;
    let foreign = create(&mut other, other_root.path().to_str().unwrap())?;
    message(&mut other, &foreign, "foreign-msg")?;
    let mut manifest = other.manifest(&foreign)?;
    manifest["details"]["thread"]["forkedFrom"] = json!({
        "threadId": secret,
        "eventSeq": 999_999,
        "inheritedBefore": 999_999,
    });
    let (_, imported) = store.import_thread(&manifest, &other.host, "Other")?;
    let imported_page = store.transcript_page(&imported.id, None)?;
    let imported_ids: Vec<&str> = imported_page["items"]
        .as_array()
        .context("imported page")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(imported_ids, vec!["foreign-msg"]);
    assert!(store.fork(&imported.id, Some("secret-msg")).is_err());

    // 2. If a parent gains a stricter flag than its child, traversal refuses it.
    let parent = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &parent, "parent-pre")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": parent,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &parent, "parent-post")?;
    let child = store.fork(&parent, None)?;
    assert_eq!(
        store.transcript_page(&child.id, None)?["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    store.set_flag(&parent, "private", true)?;
    let gated_page = store.transcript_page(&child.id, None)?;
    let gated_ids: Vec<&str> = gated_page["items"]
        .as_array()
        .context("gated page")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        gated_ids,
        vec!["parent-post"],
        "unflagged child must not read items from a newly private ancestor"
    );
    assert!(store.fork(&child.id, Some("parent-pre")).is_err());

    // 3. Intermediate ancestor deduplication across A -> B -> C (including
    //    continuation checks when A only holds shadowed items).
    let a = create(&mut store, root.path().to_str().unwrap())?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": a,
        "item": {"type": "function_call", "call_id": "shared-tool", "name": "bash", "arguments": "{}"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "shared-tool",
            "threadId": a,
            "kind": "tool",
            "state": "running",
            "text": "Old running state",
            "tool": {"name": "bash", "arguments": {}}
        }
    }))?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary-a")]
    }))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": a,
        "item": {"type": "function_call_output", "call_id": "shared-tool", "output": "Completed output"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "shared-tool",
            "threadId": a,
            "kind": "tool",
            "state": "complete",
            "text": "Completed output",
            "tool": {"name": "bash", "arguments": {}, "output": "Completed output"}
        }
    }))?;
    message(&mut store, &a, "a-post")?;
    let b = store.fork(&a, None)?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": b.id,
        "items": [river_pilot_harness::Item::user_text("summary-b")]
    }))?;
    for i in 0..100 {
        message(&mut store, &b.id, &format!("b-post-{i:03}"))?;
    }
    let c = store.fork(&b.id, None)?;
    let mut all_c = Vec::new();
    let mut cursor = None;
    loop {
        let page = store.transcript_page(&c.id, cursor)?;
        let chunk = page["items"].as_array().context("C chunk")?;
        all_c.splice(0..0, chunk.iter().cloned());
        cursor = page["before"].as_i64();
        if cursor.is_none() {
            break;
        }
    }
    let shared_copies: Vec<&Value> = all_c
        .iter()
        .filter(|item| item["id"] == "shared-tool")
        .collect();
    assert_eq!(
        shared_copies.len(),
        1,
        "shared-tool copied into intermediate ancestor B must not duplicate from A"
    );
    assert_eq!(shared_copies[0]["text"], "Completed output");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_inheritance_exports_replicates_and_materializes_cleanly_for_rollback() -> Result<()> {
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path().to_str().unwrap())?;
    for i in 0..15 {
        message(&mut store, &a, &format!("pre-{i:02}"))?;
    }
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    for i in 0..5 {
        message(&mut store, &a, &format!("post-{i:02}"))?;
    }
    let b = store.fork(&a, None)?;
    assert_eq!(items(&store, &b.id)?.len(), 5);

    // 1. Portable `manifest` and `stage_transcript` both materialize all 20 items.
    let manifest = store.manifest(&b.id)?;
    let manifest_ids: Vec<&str> = manifest["transcript"]
        .as_array()
        .context("manifest transcript")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(manifest_ids.len(), 20);
    assert_eq!(manifest_ids[0], "pre-00");
    assert_eq!(manifest_ids[19], "post-04");

    let archive_dir = tempfile::tempdir()?;
    let manifest_around = store.manifest_around(&b.id)?;
    let staged = store.stage_transcript(&b.id, archive_dir.path())?;
    let written_jsonl = std::cell::RefCell::new(String::new());
    crate::records::write_archive(
        archive_dir.path(),
        &manifest_around,
        &staged,
        &|path, body| {
            if path.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl")
                && let crate::records::Archived::Staged(file) = body
            {
                *written_jsonl.borrow_mut() = std::fs::read_to_string(file)?;
            }
            Ok(())
        },
    )?;
    assert_eq!(written_jsonl.borrow().lines().count(), 20);

    // 2. Replica consumers (`items_page` with tight byte budget and `items_since`)
    //    receive all 20 logical items in seq order.
    let mut paged = Vec::new();
    let mut after = 0;
    loop {
        let page = store.items_page(&b.id, after, 400)?;
        let chunk = page["items"].as_array().context("items_page chunk")?;
        for item in chunk {
            after = item["seq"].as_i64().context("item seq")?;
            paged.push(item["id"].as_str().unwrap().to_owned());
        }
        if page["more"] != true {
            break;
        }
    }
    assert_eq!(paged.len(), 20);
    assert_eq!(paged[0], "pre-00");
    assert_eq!(paged[19], "post-04");

    let since = store.items_since(&b.id, 0, &[], None, &[], false)?;
    assert_eq!(since["items"].as_array().unwrap().len(), 20);
    assert_eq!(since["ids"].as_array().unwrap().len(), 20);
    let log_gen = crate::log::generation(&store.conn)?;
    let head = crate::log::head(&store.conn)?.0;
    let confirm_pre = store.items_since(
        &b.id,
        0,
        &[],
        Some(&(log_gen, head)),
        &["pre-00".to_owned()],
        false,
    )?;
    assert_eq!(
        confirm_pre["gone"].as_array().map(Vec::len),
        Some(0),
        "inherited item passed in confirm must not be reported as gone"
    );

    // 3. Cross-host handoff (`manifest_for_host`) of local fork B exports all 20 items.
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
    let handoff =
        crate::fork::manifest_for_host(&core, b.id.clone(), None, "Host A".into()).await?;
    let handoff_ids: Vec<&str> = handoff["transcript"]
        .as_array()
        .context("handoff transcript")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(handoff_ids.len(), 20);
    assert_eq!(handoff_ids[0], "pre-00");
    assert_eq!(handoff_ids[19], "post-04");

    // 4. Safe rollback materialization writes all inherited items into B.items,
    //    drops user_version back to 2, and survives deleting parent A.
    {
        let mut store = core.state.store.lock();
        let ver_before: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        assert_eq!(ver_before, 11);
        let materialized = store.materialize_all_fork_inheritance()?;
        assert_eq!(materialized, 15);
        let ver_after: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        assert_eq!(ver_after, 2);
        let mut a_row = store.thread(&a)?;
        a_row.placement = Placement::Retired;
        store.save_thread(&a_row)?;
        store.delete_thread(&a)?;
        let page = store.transcript_page(&b.id, None)?;
        assert_eq!(page["items"].as_array().unwrap().len(), 20);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_inheritance_supports_phone_apis_unchanged_reimport_and_ancestor_deltas() -> Result<()>
{
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &a, "pre-msg")?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": a,
        "item": {"type": "function_call", "call_id": "pre-tool", "name": "bash", "arguments": "{}"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "pre-tool",
            "threadId": a,
            "kind": "tool",
            "state": "running",
            "text": "initial",
            "tool": {"name": "bash", "arguments": {}, "output": "initial"}
        }
    }))?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &a, "post-msg")?;

    let b = store.fork(&a, None)?;

    // 1. Reimporting an unchanged fork manifest returns `Unchanged` (no divergent fork).
    let manifest = store.manifest(&b.id)?;
    assert!(
        store.holding(&manifest)?.is_some(),
        "holding must match the complete logical transcript"
    );
    let (outcome, _) = store.import_thread(&manifest, &store.host.clone(), "Self")?;
    assert_eq!(outcome, crate::records::Import::Unchanged);

    // 2. Phone APIs: `projector::tail` / `turn_rows::fold` folds inherited turns,
    //    `item_pages::stored_headers` lists inherited items, and `item_pages::body`
    //    serves inherited item text/output.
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
    crate::projector::tail(&core, crate::log::Seq(0))?;
    crate::turn_rows::fold(&core, &b.id, || {})?;
    {
        let mut store = core.state.store.lock();
        let headers = crate::item_pages::stored_headers(
            &store.conn,
            crate::item_pages::ItemsArgs {
                thread_id: b.id.clone(),
                from: 0,
                through: i64::MAX,
                limit_bytes: None,
            },
        )?;
        let header_ids: Vec<&str> = headers["items"]
            .as_array()
            .context("phone header items")?
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(header_ids, vec!["pre-msg", "pre-tool", "post-msg"]);
        let body = crate::item_pages::body(
            &store.conn,
            crate::item_pages::BodyArgs {
                thread_id: b.id.clone(),
                item_id: "pre-msg".into(),
                part: crate::item_pages::Part::Text,
                offset: 0,
                limit_bytes: None,
            },
        )?;
        assert_eq!(body["text"], "pre-msg");
        let turn_count: i64 = store.conn.query_row(
            "SELECT count(*) FROM turns WHERE thread_id=?1",
            [&b.id],
            |row| row.get(0),
        )?;
        assert!(
            turn_count >= 2,
            "turn_rows must fold inherited pre-compaction turns too (got {turn_count})"
        );
        // 3. Ancestor item updates and ancestor removals surface in `items_since` deltas.
        let log_gen = crate::log::generation(&store.conn)?;
        let before_edit = crate::log::head(&store.conn)?.0;
        let b_head_seq: i64 = store.conn.query_row(
            "SELECT coalesce(max(seq),0) FROM items WHERE thread_id=?1",
            [&b.id],
            |row| row.get(0),
        )?;
        store.event(&json!({
            "kind": "item",
            "threadId": a,
            "item": {
                "id": "pre-tool",
                "threadId": a,
                "kind": "tool",
                "state": "complete",
                "text": "updated-on-parent",
                "tool": {"name": "bash", "arguments": {}, "output": "updated-on-parent"}
            }
        }))?;
        let delta = store.items_since(
            &b.id,
            b_head_seq,
            &[],
            Some(&(log_gen.clone(), before_edit)),
            &[],
            true,
        )?;
        let delta_items = delta["items"].as_array().context("ancestor edit delta")?;
        assert!(
            delta_items
                .iter()
                .any(|item| item["id"] == "pre-tool" && item["text"] == "updated-on-parent"),
            "ancestor item edit must appear in changed items_since delta: {delta}"
        );

        // Deleting parent A triggers `rebase: true` for changed `items_since` so replicas
        // drop no-longer-authorized inherited items.
        let before_delete = crate::log::head(&store.conn)?.0;
        let mut a_row = store.thread(&a)?;
        a_row.placement = Placement::Retired;
        store.save_thread(&a_row)?;
        store.delete_thread(&a)?;
        let after_delete = store.items_since(
            &b.id,
            b_head_seq,
            &[],
            Some(&(log_gen, before_delete)),
            &[],
            true,
        )?;
        assert_eq!(
            after_delete["rebase"], true,
            "deleting parent A must invalidate changed replica deltas: {after_delete}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_inheritance_propagates_ancestor_changes_to_turns_snapshot_since_and_archives()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &a, "a-pre")?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": a,
        "item": {"type": "function_call", "call_id": "a-tool", "name": "bash", "arguments": "{}"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "a-tool",
            "threadId": a,
            "kind": "tool",
            "state": "running",
            "text": "v1",
            "tool": {"name": "bash", "arguments": {}, "output": "v1"}
        }
    }))?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &a, "a-post")?;
    let b = store.fork(&a, None)?;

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
    let (tail_cursor, _, _) = crate::projector::tail(&core, crate::log::Seq(0))?;
    crate::turn_rows::fold(&core, &b.id, || {})?;

    // Baseline archive fingerprint & log cursor before editing ancestor A.
    let (fp_before, log_gen, before_edit) = {
        let store = core.state.store.lock();
        let fp = store.archive_fingerprint(&b.id)?;
        let g = crate::log::generation(&store.conn)?;
        let h = crate::log::head(&store.conn)?.0;
        (fp, g, h)
    };

    // 1. Ancestor-only item edit: `projector::tail` schedules B, `threads_since`
    //    lists B in `item_changed`, and `archive_fingerprint(&b.id)` changes.
    core.state.store.lock().event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "a-tool",
            "threadId": a,
            "kind": "tool",
            "state": "complete",
            "text": "v2",
            "tool": {"name": "bash", "arguments": {}, "output": "v2"}
        }
    }))?;
    let (tail_after_edit, _, scheduled) = crate::projector::tail(&core, tail_cursor)?;
    assert!(
        scheduled.contains(&b.id),
        "ancestor-only edit must schedule dependent fork B in projector::tail"
    );
    {
        let store = core.state.store.lock();
        let fp_after_edit = store.archive_fingerprint(&b.id)?;
        assert_ne!(
            fp_before, fp_after_edit,
            "archive_fingerprint must change when an ancestor item changes"
        );
        let since = store
            .threads_since(&log_gen, before_edit, &[], 1_000, 1 << 20)?
            .expect("threads_since window");
        assert!(
            since.item_changed.iter().any(|id| id == &b.id),
            "threads_since must include dependent fork B in item_changed after ancestor edit"
        );
    }

    // 2. Simultaneous parent restriction (`private`) + child item edit:
    //    `turn_rows::fold` must refold from `i64::MIN` and purge A's cached turn,
    //    and `archive_fingerprint` must change again.
    let (fp_before_private, before_private) = {
        let store = core.state.store.lock();
        (
            store.archive_fingerprint(&b.id)?,
            crate::log::head(&store.conn)?.0,
        )
    };
    {
        let mut store = core.state.store.lock();
        store.set_flag(&a, "private", true)?;
        message(&mut store, &b.id, "b-child-edit")?;
    }
    let (_, _, scheduled_priv) = crate::projector::tail(&core, tail_after_edit)?;
    assert!(scheduled_priv.contains(&b.id));
    crate::turn_rows::fold(&core, &b.id, || {})?;
    {
        let store = core.state.store.lock();
        let turn_bodies: Vec<String> = store
            .conn
            .prepare("SELECT body FROM turns WHERE thread_id=?1 ORDER BY seq")?
            .query_map([&b.id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            !turn_bodies.iter().any(|body| body.contains("a-pre")),
            "turn_rows must purge restricted ancestor turns even when child also received an item: {turn_bodies:?}"
        );
        assert!(turn_bodies.iter().any(|body| body.contains("b-child-edit")));
        let fp_after_private = store.archive_fingerprint(&b.id)?;
        assert_ne!(
            fp_before_private, fp_after_private,
            "archive_fingerprint must change when an ancestor becomes restricted"
        );
        let since_priv = store
            .threads_since(&log_gen, before_private, &[], 1_000, 1 << 20)?
            .expect("threads_since window after parent private");
        assert!(since_priv.item_changed.iter().any(|id| id == &b.id));
    }

    // 3. Restoring access (`private -> unflagged` on A) triggers `rebase: true`
    //    on B so replicas re-fetch the newly restored prefix.
    let before_restore = crate::log::head(&core.state.store.lock().conn)?.0;
    core.state.store.lock().set_flag(&a, "private", false)?;
    {
        let store = core.state.store.lock();
        let b_head_seq: i64 = store.conn.query_row(
            "SELECT coalesce(max(seq),0) FROM items WHERE thread_id=?1",
            [&b.id],
            |row| row.get(0),
        )?;
        let restored = store.items_since(
            &b.id,
            b_head_seq,
            &[],
            Some(&(log_gen.clone(), before_restore)),
            &[],
            true,
        )?;
        assert_eq!(
            restored["rebase"], true,
            "restoring ancestor visibility must trigger rebase so replicas recover the prefix"
        );
    }

    // 4. `dependent_forks_conn` still includes B when both A and B are in seeds
    //    (e.g. A has a tool update while B is renamed in the same interval).
    {
        let store = core.state.store.lock();
        let deps = crate::fork::dependent_forks_conn(&store.conn, [a.clone(), b.id.clone()])?;
        assert!(
            deps.iter().any(|id| id == &b.id),
            "dependent fork B must remain in affected descendants even when also a seed: {deps:?}"
        );
    }

    // 5. Clearing a private fork's own `private` flag invalidates its cached turns
    //    and purges private parent A's turns.
    {
        let mut store = core.state.store.lock();
        store.set_flag(&a, "private", true)?;
        store.set_flag(&b.id, "private", true)?;
    }
    let (tail_before_clear, _, _) = crate::projector::tail(&core, tail_after_edit)?;
    crate::turn_rows::fold(&core, &b.id, || {})?;
    core.state.store.lock().set_flag(&b.id, "private", false)?;
    let (_, _, scheduled_clear) = crate::projector::tail(&core, tail_before_clear)?;
    assert!(
        scheduled_clear.contains(&b.id),
        "clearing fork B's own private flag must schedule B in projector::tail"
    );
    crate::turn_rows::fold(&core, &b.id, || {})?;
    {
        let store = core.state.store.lock();
        let turn_bodies: Vec<String> = store
            .conn
            .prepare("SELECT body FROM turns WHERE thread_id=?1 ORDER BY seq")?
            .query_map([&b.id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            !turn_bodies.iter().any(|body| body.contains("a-pre")),
            "clearing B's own private flag must purge private parent A's turns: {turn_bodies:?}"
        );
    }

    // 6. Replacing parent A via longer manifest import materializes dependent
    //    forks (including transitive descendants A -> B -> C) before replacing A.
    {
        let mut store = core.state.store.lock();
        store.set_flag(&a, "private", false)?;
        let c = store.fork(&b.id, None)?;
        let mut longer_manifest = store.manifest(&a)?;
        longer_manifest["transcript"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": "a-extra-imported",
                "threadId": a,
                "kind": "user",
                "state": "complete",
                "text": "a-extra-imported"
            }));
        let host = store.host.clone();
        let (outcome, _) = store.import_thread(&longer_manifest, &host, "Peer")?;
        assert_eq!(outcome, crate::records::Import::Replaced);
        let b_ids: Vec<String> = store.transcript_page(&b.id, None)?["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect();
        assert!(
            b_ids.iter().any(|id| id == "a-pre"),
            "dependent fork B must retain its inherited prefix after parent A is replaced: {b_ids:?}"
        );
        let c_ids: Vec<String> = store.transcript_page(&c.id, None)?["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect();
        assert!(
            c_ids.iter().any(|id| id == "a-pre"),
            "transitive dependent fork C must retain its inherited prefix after parent A is replaced: {c_ids:?}"
        );
    }

    // 7. After materialization (from parent replacement above), a subsequent
    //    cross-host `manifest_for_host(&b.id)` still carries B's full prefix.
    let handoff_after_mat =
        crate::fork::manifest_for_host(&core, b.id.clone(), None, "Host A".into()).await?;
    let handoff_ids: Vec<&str> = handoff_after_mat["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(
        handoff_ids.contains(&"a-pre"),
        "cross-host handoff after materialization must retain materialized prefix: {handoff_ids:?}"
    );

    // 8. Forking (locally and cross-host) at a materialized pre-compaction message
    //    succeeds and preserves its history up to that message.
    {
        let mut store = core.state.store.lock();
        let refork = store.fork(&b.id, Some("a-pre"))?;
        let refork_ids: Vec<String> = store.transcript_page(&refork.id, None)?["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(refork_ids, vec!["a-pre"]);
        assert!(!store.history(&refork.id)?.active.is_empty());
    }
    let cross_at_mat =
        crate::fork::manifest_for_host(&core, b.id.clone(), Some("a-pre".into()), "Host A".into())
            .await?;
    let cross_ids: Vec<&str> = cross_at_mat["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(cross_ids, vec!["a-pre"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_materialization_preserves_tool_model_history_cross_host_boundaries_and_desktop_tail_invalidation()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &a, "user-q")?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": a,
        "item": {"type": "function_call", "call_id": "t1", "name": "bash", "arguments": "{\"cmd\":\"ls\"}"}
    }))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": a,
        "item": {"type": "function_call_output", "call_id": "t1", "output": "README.md"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "t1",
            "threadId": a,
            "kind": "tool",
            "state": "complete",
            "text": "README.md",
            "tool": {"name": "bash", "arguments": {"cmd": "ls"}, "output": "README.md"}
        }
    }))?;
    message(&mut store, &a, "assistant-reply")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &a, "after-compaction")?;
    let b = store.fork(&a, None)?;

    // 1. Desktop window tail (`link::tail::stale_forks_in_batch`) invalidates open
    //    fork B when an ancestor item changes on A.
    let before_tail = crate::log::head(&store.conn)?;
    store.event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "t1",
            "threadId": a,
            "kind": "tool",
            "state": "complete",
            "text": "README.md updated",
            "tool": {"name": "bash", "arguments": {"cmd": "ls"}, "output": "README.md updated"}
        }
    }))?;
    let batch = crate::link::tail::app_batch(&store.conn, before_tail, false)?;
    let stale = crate::link::tail::stale_forks_in_batch(&store.conn, &batch, before_tail, true)?;
    assert!(
        stale.inherited.iter().any(|id| id == &b.id),
        "owner desktop window tail must classify ancestor edit as inherited invalidation (so new windows get TRANSCRIPT_STALE and older windows without TRANSCRIPT_STALE_RESET get Rebase): {:?}",
        stale.inherited
    );

    // 2. Materialize B (preserving real pre-compaction events including tool call
    //    + output), then refork B at `assistant-reply`: the resumed model history
    //    must contain the real `function_call` and `function_call_output`.
    store.materialize_fork_inheritance(&b.id)?;
    let refork = store.fork(&b.id, Some("assistant-reply"))?;
    let history = store.history(&refork.id)?.active;
    assert!(
        history.iter().any(|item| matches!(
            item,
            river_pilot_harness::Item::FunctionCallOutput(out)
                if out.call_id == "t1" && out.output == "README.md"
        )),
        "reforking at a materialized message must preserve real tool model history: {history:?}"
    );

    // 3. Cross-host handoff (`manifest_for_host`) respects model boundaries even
    //    when UI items precede their model events (no leaking later messages).
    let streamed = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &streamed, "prompt")?;
    for id in ["first", "second"] {
        store.event(&json!({
            "kind": "item",
            "threadId": streamed,
            "item": {"id": id, "threadId": streamed, "kind": "assistant", "state": "complete", "text": id}
        }))?;
    }
    for id in ["first", "second"] {
        store.event(&json!({
            "kind": "modelItem",
            "threadId": streamed,
            "item": {"type": "message", "id": id, "role": "assistant", "content": [{"type": "output_text", "text": id}]}
        }))?;
    }
    let copied = store.fork(&streamed, None)?;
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
    let cross = crate::fork::manifest_for_host(
        &core,
        copied.id.clone(),
        Some("first".into()),
        "Host A".into(),
    )
    .await?;
    let cross_ids: Vec<&str> = cross["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        cross_ids,
        vec!["prompt", "first"],
        "cross-host handoff must not leak streamed-ahead message `second` past `first`"
    );
    Ok(())
}

#[test]
fn fork_materialization_handles_archived_fork_multilevel_rollback_and_carried_input_boundary()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;

    // 1. Carried `input_id` boundary: A has user U, assistant R, compaction
    //    (with no post-compaction user message). Materializing B drops the
    //    `forkInputCarry` marker so reforking B at U stops at U (excluding R).
    let a = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &a, "user-u")?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": a,
        "item": {"type": "message", "id": "asst-r", "role": "assistant", "content": [{"type": "output_text", "text": "asst-r"}]}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {"id": "asst-r", "threadId": a, "kind": "assistant", "state": "complete", "text": "asst-r"}
    }))?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary-a")]
    }))?;
    let b = store.fork(&a, None)?;
    assert_eq!(store.history(&b.id)?.input_id.as_deref(), Some("user-u"));
    // Nested A -> B -> C with no post-compaction user input on B either.
    store.event(&json!({
        "kind": "compaction",
        "threadId": b.id,
        "items": [river_pilot_harness::Item::user_text("summary-b")]
    }))?;
    let c = store.fork(&b.id, None)?;
    assert_eq!(store.history(&c.id)?.input_id.as_deref(), Some("user-u"));
    store.materialize_fork_inheritance(&b.id)?;
    let refork_u = store.fork(&b.id, Some("user-u"))?;
    let u_ids: Vec<String> = store.transcript_page(&refork_u.id, None)?["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        u_ids,
        vec!["user-u"],
        "reforking materialized B at user-u must not include assistant reply asst-r"
    );
    let refork_c_u = store.fork(&c.id, Some("user-u"))?;
    let c_u_ids: Vec<String> = store.transcript_page(&refork_c_u.id, None)?["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        c_u_ids,
        vec!["user-u"],
        "reforking materialized nested C at user-u must strip B's carried input marker and exclude asst-r"
    );

    // 2. Multi-level A -> B -> C rollback materialization (and archived own events on B):
    //    B has archived cold events of its own AND child C inherits from B -> A.
    //    `materialize_all_fork_inheritance` preserves exact chronological order on B
    //    and preserves A..B..C on C regardless of UUID order.
    let p = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &p, "p-pre")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": p,
        "items": [river_pilot_harness::Item::user_text("summary-p")]
    }))?;
    message(&mut store, &p, "p-post")?;
    let m = store.fork(&p, None)?;
    message(&mut store, &m.id, "m-old")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": m.id,
        "items": [river_pilot_harness::Item::user_text("summary-m")]
    }))?;
    message(&mut store, &m.id, "m-new")?;
    let archived = store.archive_cold_events(&crate::events_archive::Limits {
        rows: 1000,
        bytes: 1 << 20,
        min_age: Duration::ZERO,
    })?;
    assert!(archived.rows > 0);
    let leaf = store.fork(&m.id, None)?;

    store.materialize_all_fork_inheritance()?;
    let m_ids: Vec<String> = store.transcript_page(&m.id, None)?["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        m_ids,
        vec!["p-pre", "p-post", "m-old", "m-new"],
        "materializing fork M with archived cold events must preserve chronological order"
    );
    let leaf_ids: Vec<String> = store.transcript_page(&leaf.id, None)?["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        leaf_ids,
        vec!["p-pre", "p-post", "m-old", "m-new"],
        "rollback materialization of P -> M -> Leaf must preserve full inherited chain on Leaf"
    );
    let refork_m_old = store.fork(&m.id, Some("m-old"))?;
    let m_old_ids: Vec<String> = store.transcript_page(&refork_m_old.id, None)?["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        m_old_ids,
        vec!["p-pre", "p-post", "m-old"],
        "reforking materialized M at its formerly archived message m-old must keep full prefix up to m-old"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_inheritance_recovers_flag_invalidation_after_restart_and_remaps_active_request_seq()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &a, "restricted-pre")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &a, "post-msg")?;
    store.set_flag(&a, "private", true)?;
    let b = store.fork(&a, None)?;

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
    crate::projector::tail(&core, crate::log::Seq(0))?;
    crate::turn_rows::fold(&core, &b.id, || {})?;

    // 1. Clear B's private flag and simulate restart BEFORE any live fold runs:
    //    `save_thread` must have purged A's restricted turns immediately, and
    //    `turn_rows::behind` must schedule B for recovery on startup.
    core.state.store.lock().set_flag(&b.id, "private", false)?;
    {
        let store = core.state.store.lock();
        let cached: Vec<String> = store
            .conn
            .prepare("SELECT body FROM turns WHERE thread_id=?1")?
            .query_map([&b.id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            !cached.iter().any(|body| body.contains("restricted-pre")),
            "clearing B's private flag must purge cached restricted turns immediately before any restart/backfill: {cached:?}"
        );
        let behind = crate::turn_rows::behind(&store.conn, &store.host)?;
        assert!(
            behind.iter().any(|id| id == &b.id),
            "turn_rows::behind must schedule B on startup after flag change: {behind:?}"
        );
    }

    // 2. Parent replacement while fork B has an active peer request:
    //    materializing B must remap `requests.startedSeq` so the earlier idle
    //    status event on B does not falsely mark the running request ended.
    {
        let mut store = core.state.store.lock();
        store.set_flag(&a, "private", false)?;
        let caller = create(&mut store, root.path().to_str().unwrap())?;
        let started_seq: i64 = store.conn.query_row(
            "SELECT coalesce(max(seq), 0) FROM events WHERE thread_id=?1",
            [&b.id],
            |row| row.get(0),
        )?;
        store.conn.execute(
            "INSERT INTO requests(thread_id, id, body) VALUES(?1, ?2, ?3)",
            rusqlite::params![
                &b.id,
                "req-active",
                json!({
                    "id": "req-active",
                    "threadId": b.id,
                    "caller": {"kind": "thread", "thread": caller},
                    "state": "active",
                    "startedSeq": started_seq,
                    "prompt": "do work"
                })
                .to_string()
            ],
        )?;
        let mut longer_a = store.manifest(&a)?;
        longer_a["transcript"].as_array_mut().unwrap().push(json!({
            "id": "a-extra-req",
            "threadId": a,
            "kind": "user",
            "state": "complete",
            "text": "a-extra-req"
        }));
        let host = store.host.clone();
        let (outcome, _) = store.import_thread(&longer_a, &host, "Peer")?;
        assert_eq!(outcome, crate::records::Import::Replaced);

        let remapped_start: i64 = store.conn.query_row(
            "SELECT json_extract(body,'$.startedSeq') FROM requests WHERE thread_id=?1 AND id='req-active'",
            [&b.id],
            |row| row.get(0),
        )?;
        let idle_after_start: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE thread_id=?1 AND seq>?2 AND json_extract(body,'$.kind')='status' AND json_extract(body,'$.status')='idle')",
            rusqlite::params![&b.id, remapped_start],
            |row| row.get(0),
        )?;
        assert!(
            !idle_after_start,
            "remapped startedSeq ({remapped_start}) must keep B's earlier idle status <= startedSeq so active peer requests stay live"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_inheritance_invalidates_turns_on_zero_row_materialization_and_notifies_live_sync()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &a, "secret-pre")?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": a,
        "item": {"type": "function_call", "call_id": "sync-tool", "name": "bash", "arguments": "{}"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "sync-tool",
            "threadId": a,
            "kind": "tool",
            "state": "running",
            "text": "old",
            "tool": {"name": "bash", "arguments": {}, "output": "old"}
        }
    }))?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &a, "post")?;
    store.set_flag(&a, "private", true)?;
    let b = store.fork(&a, None)?;
    assert!(b.flags.iter().any(|f| f == "private"));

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
    crate::projector::tail(&core, crate::log::Seq(0))?;
    crate::turn_rows::fold(&core, &b.id, || {})?;

    // 1. Live `sync::replica` propagates ancestor item edits to dependent fork B
    //    with `itemsChanged: true`.
    let (log_gen, before_sync_edit) = {
        let store = core.state.store.lock();
        (
            crate::log::generation(&store.conn)?,
            crate::log::head(&store.conn)?.0,
        )
    };
    core.state.store.lock().event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "sync-tool",
            "threadId": a,
            "kind": "tool",
            "state": "complete",
            "text": "new",
            "tool": {"name": "bash", "arguments": {}, "output": "new"}
        }
    }))?;
    {
        let store = core.state.store.lock();
        let reply = crate::sync::replica(
            &store,
            &crate::sync::ReplicaArgs {
                after: Some(before_sync_edit),
                generation: log_gen,
                limit_bytes: Some(1 << 20),
                inherited_invalidation: true,
                ..Default::default()
            },
        )?;
        let synced_b = reply["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["tbl"] == "thread" && entry["row"]["thread"]["id"] == b.id);
        assert!(
            synced_b.is_some(),
            "sync::replica must include dependent fork B after ancestor tool edit: {reply}"
        );
        assert_eq!(
            synced_b.unwrap()["row"]["items"],
            json!(true),
            "sync::replica must mark dependent fork B's items changed: {reply}"
        );
    }

    // 2. Capture an in-flight `turn_rows::pending` fold while B still sees private A,
    //    then clear B's private flag and replace parent A BEFORE `hold` writes:
    //    - `hold` must refuse to write the stale private turns,
    //    - `sync::replica` and `items_since` must still invalidate B after zero-row materialization.
    let (before_zero_mat, log_gen2) = {
        let store = core.state.store.lock();
        (
            crate::log::head(&store.conn)?.0,
            crate::log::generation(&store.conn)?,
        )
    };
    core.state
        .store
        .lock()
        .conn
        .execute("DELETE FROM turns_through WHERE thread_id=?1", [&b.id])?;
    let (stale_changes, stale_at) =
        crate::turn_rows::pending(&core, &b.id)?.expect("pending fold before materialization");
    {
        let mut store = core.state.store.lock();
        store.set_flag(&b.id, "private", false)?;
        let mut longer_a = store.manifest(&a)?;
        longer_a["details"]["thread"]["flags"] = json!([]);
        longer_a["transcript"].as_array_mut().unwrap().push(json!({
            "id": "a-extra",
            "threadId": a,
            "kind": "user",
            "state": "complete",
            "text": "a-extra"
        }));
        let host = store.host.clone();
        let (outcome, _) = store.import_thread(&longer_a, &host, "Peer")?;
        assert_eq!(outcome, crate::records::Import::Replaced);
    }
    crate::turn_rows::hold(&core, &b.id, &stale_changes, false, Some(stale_at))?;
    {
        let store = core.state.store.lock();
        let turn_bodies: Vec<String> = store
            .conn
            .prepare("SELECT body FROM turns WHERE thread_id=?1 ORDER BY seq")?
            .query_map([&b.id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            !turn_bodies.iter().any(|body| body.contains("secret-pre")),
            "in-flight fold after zero-row materialization must not restore purged private turns: {turn_bodies:?}"
        );
        let sync_after_mat = crate::sync::replica(
            &store,
            &crate::sync::ReplicaArgs {
                after: Some(before_zero_mat),
                generation: log_gen2.clone(),
                limit_bytes: Some(1 << 20),
                inherited_invalidation: true,
                ..Default::default()
            },
        )?;
        let mat_entry = sync_after_mat["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["tbl"] == "thread" && entry["row"]["thread"]["id"] == b.id);
        assert_eq!(
            mat_entry.and_then(|e| e["row"]["items"].as_bool()),
            Some(true),
            "zero-row materialization must mark B items changed in sync::replica: {sync_after_mat}"
        );
        let b_head_seq: i64 = store.conn.query_row(
            "SELECT coalesce(max(seq),0) FROM items WHERE thread_id=?1",
            [&b.id],
            |row| row.get(0),
        )?;
        let delta_after_mat = store.items_since(
            &b.id,
            b_head_seq,
            &[],
            Some(&(log_gen2.clone(), before_zero_mat)),
            &[],
            true,
        )?;
        assert_eq!(
            delta_after_mat["rebase"], true,
            "zero-row materialization must trigger rebase in items_since: {delta_after_mat}"
        );
    }

    // 3. Multiple dependent forks sharing an ancestor's log seq make strict
    //    forward progress under a tight `sync::replica` byte limit.
    {
        let mut store = core.state.store.lock();
        let p = create(&mut store, root.path().to_str().unwrap())?;
        message(&mut store, &p, "p-pre")?;
        store.event(&json!({
            "kind": "compaction",
            "threadId": p,
            "items": [river_pilot_harness::Item::user_text("summary")]
        }))?;
        message(&mut store, &p, "p-post")?;
        let d1 = store.fork(&p, None)?;
        let d2 = store.fork(&p, None)?;
        let d3 = store.fork(&p, None)?;
        let cursor_before = crate::log::head(&store.conn)?.0;
        let gen3 = crate::log::generation(&store.conn)?;
        // Edit a pre-compaction inherited item on `p` so `d1`, `d2`, and `d3`
        // all share `p`'s log seq as an inherited invalidation trigger.
        store.event(&json!({
            "kind": "item",
            "threadId": p,
            "item": {
                "id": "p-pre",
                "threadId": p,
                "kind": "user",
                "state": "complete",
                "text": "p-pre-edited"
            }
        }))?;
        let tight = crate::sync::replica(
            &store,
            &crate::sync::ReplicaArgs {
                after: Some(cursor_before),
                generation: gen3,
                limit_bytes: Some(500),
                inherited_invalidation: true,
                ..Default::default()
            },
        )?;
        let through = tight["through"].as_i64().unwrap();
        assert!(
            through > cursor_before,
            "tight byte-limited sync::replica must advance past shared-seq dependent group: {tight}"
        );
        let entry_ids: std::collections::HashSet<&str> = tight["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["tbl"] == "thread")
            .filter_map(|e| e["row"]["thread"]["id"].as_str())
            .collect();
        for dep in [&d1.id, &d2.id, &d3.id] {
            assert!(
                entry_ids.contains(dep.as_str()),
                "shared-seq dependent group must include {dep}: {entry_ids:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn fork_materialization_defers_while_copying_and_keeps_carry_input_when_oldest_ancestor_gone()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;

    // 1. In-flight background fork copy: `place_fork` marks `fork_copy_log.through = i64::MAX`
    //    between event copying and item copying. Parent replacement and materialization must
    //    refuse cleanly while any dependent fork is still copying.
    let parent = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &parent, "parent-pre")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": parent,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &parent, "parent-post")?;
    let mut prepared = store.prepare_fork(&parent, None)?;
    let copying_id = prepared.thread.id.clone();
    let (auth, gate) = crate::team_sharing::tool::test_gate();
    store.place_fork(&mut prepared, (&auth, &gate))?;
    let mut longer_parent = store.manifest(&parent)?;
    longer_parent["transcript"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "parent-extra",
            "threadId": parent,
            "kind": "user",
            "state": "complete",
            "text": "parent-extra"
        }));
    let host = store.host.clone();
    assert!(
        store.import_thread(&longer_parent, &host, "Peer").is_err(),
        "replacing parent while a dependent fork is still copying must fail cleanly"
    );
    assert!(
        store.materialize_fork_inheritance(&copying_id).is_err(),
        "direct materialization of a fork still copying must fail cleanly"
    );
    assert!(
        store.materialize_all_fork_inheritance().is_err(),
        "whole-store materialization while a fork is still copying must fail cleanly"
    );
    // Once copying finishes, parent replacement succeeds and preserves full history.
    store.stage_history(&prepared)?;
    store.fill_fork(&prepared)?;
    store.set_setup(&prepared.thread.id, None)?;
    let (outcome, _) = store.import_thread(&longer_parent, &host, "Peer")?;
    assert_eq!(outcome, crate::records::Import::Replaced);

    // 2. A -> B -> C with carried user input U and no later user messages;
    //    A is deleted (inaccessible) before C is materialized: C must retain
    //    `input_id == Some("user-u")` instead of losing it to None.
    let a = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &a, "user-u")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary-a")]
    }))?;
    let b = store.fork(&a, None)?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": b.id,
        "items": [river_pilot_harness::Item::user_text("summary-b")]
    }))?;
    let c = store.fork(&b.id, None)?;
    assert_eq!(store.history(&c.id)?.input_id.as_deref(), Some("user-u"));
    let mut a_row = store.thread(&a)?;
    a_row.placement = Placement::Retired;
    store.save_thread(&a_row)?;
    store.delete_thread(&a)?;

    store.materialize_fork_inheritance(&c.id)?;
    assert_eq!(
        store.history(&c.id)?.input_id.as_deref(),
        Some("user-u"),
        "materializing nested fork C after oldest ancestor A is deleted must preserve carried input_id"
    );

    // 3. Materialization between assistant reply completion and idle remaps
    //    `items.completedSeq` and `requests.readSeq` consistently with the
    //    renumbered turn-start event so reply watchers and unread checks stay aligned.
    let p2 = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &p2, "p2-pre")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": p2,
        "items": [river_pilot_harness::Item::user_text("summary-p2")]
    }))?;
    message(&mut store, &p2, "p2-post")?;
    let f2 = store.fork(&p2, None)?;
    store.event(&json!({
        "kind": "status",
        "threadId": f2.id,
        "status": "running"
    }))?;
    let turn_start_seq: i64 = store.conn.query_row(
        "SELECT max(seq) FROM events WHERE thread_id=?1",
        [&f2.id],
        |row| row.get(0),
    )?;
    store.event(&json!({
        "kind": "item",
        "threadId": f2.id,
        "item": {
            "id": "reply-1",
            "threadId": f2.id,
            "kind": "assistant",
            "state": "complete",
            "text": "done"
        }
    }))?;
    let reply_completed_seq: i64 = store.conn.query_row(
        "SELECT max(seq) FROM events WHERE thread_id=?1",
        [&f2.id],
        |row| row.get(0),
    )?;
    store.conn.execute(
        "INSERT INTO requests(thread_id, id, body) VALUES(?1, ?2, ?3)",
        rusqlite::params![
            &f2.id,
            "req-r",
            json!({
                "id": "req-r",
                "threadId": f2.id,
                "caller": {"kind": "human"},
                "state": "active",
                "startedSeq": turn_start_seq,
                "readSeq": turn_start_seq,
                "completionReplyId": "reply-1"
            })
            .to_string()
        ],
    )?;
    assert!(reply_completed_seq > turn_start_seq);
    store.materialize_fork_inheritance(&f2.id)?;
    let new_turn_start: i64 = store.conn.query_row(
        "SELECT seq FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='status' AND json_extract(body,'$.status')='running' ORDER BY seq DESC LIMIT 1",
        [&f2.id],
        |row| row.get(0),
    )?;
    let (new_completed_seq, new_read_seq): (i64, i64) = store.conn.query_row(
        "SELECT json_extract(i.body,'$.completedSeq'), json_extract(r.body,'$.readSeq')
         FROM items i JOIN requests r ON r.thread_id=i.thread_id AND r.id='req-r'
         WHERE i.thread_id=?1 AND i.id='reply-1'",
        [&f2.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert!(
        new_completed_seq > new_turn_start,
        "remapped completedSeq ({new_completed_seq}) must remain > remapped turn start ({new_turn_start})"
    );
    assert_eq!(
        new_read_seq, new_turn_start,
        "remapped readSeq ({new_read_seq}) must track remapped turn start ({new_turn_start})"
    );

    // 4. Live `sync::replica` marks `inheritedChanged: true` on a running fork
    //    when its ancestor changes so linked hosts force transcript invalidation
    //    even while the peer fork is selected and streaming.
    let p3 = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &p3, "p3-pre")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": p3,
        "items": [river_pilot_harness::Item::user_text("summary-p3")]
    }))?;
    message(&mut store, &p3, "p3-post")?;
    let f3 = store.fork(&p3, None)?;
    store.event(&json!({
        "kind": "status",
        "threadId": f3.id,
        "status": "running"
    }))?;
    let before_anc = crate::log::head(&store.conn)?.0;
    let gen4 = crate::log::generation(&store.conn)?;
    store.set_flag(&p3, "private", true)?;
    // Older `PEER_TAIL` hubs (without `inherited_invalidation: true`) receive
    // `{"rebase": true}` so they never retain stale inherited prefixes while
    // streaming, while current hubs receive surgical `inheritedChanged: true`.
    let legacy_reply = crate::sync::replica(
        &store,
        &crate::sync::ReplicaArgs {
            after: Some(before_anc),
            generation: gen4.clone(),
            limit_bytes: Some(1 << 20),
            inherited_invalidation: false,
            ..Default::default()
        },
    )?;
    assert_eq!(
        legacy_reply["rebase"],
        json!(true),
        "older PEER_TAIL hub without inheritedInvalidation must receive rebase on inherited change: {legacy_reply}"
    );
    let sync_reply = crate::sync::replica(
        &store,
        &crate::sync::ReplicaArgs {
            after: Some(before_anc),
            generation: gen4,
            limit_bytes: Some(1 << 20),
            inherited_invalidation: true,
            ..Default::default()
        },
    )?;
    let f3_entry = sync_reply["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["tbl"] == "thread" && e["row"]["thread"]["id"] == f3.id)
        .expect("running fork f3 must appear in sync::replica after ancestor flag change");
    assert_eq!(
        f3_entry["row"]["inheritedChanged"],
        json!(true),
        "sync::replica must flag inheritedChanged on dependent fork even while running: {f3_entry}"
    );

    // 5. Replacing an inheriting fork B itself after restricting parent A
    //    preserves a durable `fork_inheritance_cleared` marker so replicas that
    //    cached A's prefix still receive `rebase: true` when polling B.
    let p4 = create(&mut store, root.path().to_str().unwrap())?;
    message(&mut store, &p4, "p4-secret")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": p4,
        "items": [river_pilot_harness::Item::user_text("summary-p4")]
    }))?;
    message(&mut store, &p4, "p4-post")?;
    let f4 = store.fork(&p4, None)?;
    let gen5 = crate::log::generation(&store.conn)?;
    let before_self_replace = crate::log::head(&store.conn)?.0;
    let f4_head_seq: i64 = store.conn.query_row(
        "SELECT coalesce(max(seq),0) FROM items WHERE thread_id=?1",
        [&f4.id],
        |row| row.get(0),
    )?;
    // Restrict parent A, then import a longer authorized manifest for B itself.
    store.set_flag(&p4, "private", true)?;
    let mut longer_f4 = store.manifest(&f4.id)?;
    longer_f4["transcript"].as_array_mut().unwrap().push(json!({
        "id": "f4-extra",
        "threadId": f4.id,
        "kind": "user",
        "state": "complete",
        "text": "f4-extra"
    }));
    let host = store.host.clone();
    let (outcome, _) = store.import_thread(&longer_f4, &host, "Peer")?;
    assert_eq!(outcome, crate::records::Import::Replaced);
    let after_self_replace = store.items_since(
        &f4.id,
        f4_head_seq,
        &[],
        Some(&(gen5, before_self_replace)),
        &[],
        true,
    )?;
    assert_eq!(
        after_self_replace["rebase"],
        json!(true),
        "replacing an inheriting fork itself must preserve a durable cleared marker so replicas rebase: {after_self_replace}"
    );

    // 6. Legacy `changed = false` replica polling receives parent tool edits
    //    AND restored inherited item bodies, and rollback materialization after
    //    parent deletion rotates `log_self.generation` before releasing fence 11
    //    back to version 2 so offline legacy replicas run full `ids` reconciliation.
    let rb_root = tempfile::tempdir()?;
    let mut rb_store = Store::open(rb_root.path())?;
    let p5 = create(&mut rb_store, rb_root.path().to_str().unwrap())?;
    rb_store.event(&json!({
        "kind": "modelItem",
        "threadId": p5,
        "item": {"type": "function_call", "call_id": "p5-tool", "name": "bash", "arguments": "{}"}
    }))?;
    rb_store.event(&json!({
        "kind": "item",
        "threadId": p5,
        "item": {
            "id": "p5-tool",
            "threadId": p5,
            "kind": "tool",
            "state": "running",
            "text": "v1",
            "tool": {"name": "bash", "arguments": {}, "output": "v1"}
        }
    }))?;
    rb_store.event(&json!({
        "kind": "compaction",
        "threadId": p5,
        "items": [river_pilot_harness::Item::user_text("summary-p5")]
    }))?;
    message(&mut rb_store, &p5, "p5-post")?;
    let f5 = rb_store.fork(&p5, None)?;
    let f5_head: i64 = rb_store.conn.query_row(
        "SELECT coalesce(max(seq),0) FROM items WHERE thread_id=?1",
        [&f5.id],
        |row| row.get(0),
    )?;
    let gen6 = crate::log::generation(&rb_store.conn)?;
    let before_p5_edit = crate::log::head(&rb_store.conn)?.0;
    rb_store.event(&json!({
        "kind": "item",
        "threadId": p5,
        "item": {
            "id": "p5-tool",
            "threadId": p5,
            "kind": "tool",
            "state": "complete",
            "text": "v2-legacy",
            "tool": {"name": "bash", "arguments": {}, "output": "v2-legacy"}
        }
    }))?;
    let legacy_edit = rb_store.items_since(
        &f5.id,
        f5_head,
        &[],
        Some(&(gen6.clone(), before_p5_edit)),
        &[],
        false,
    )?;
    assert!(
        legacy_edit["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "p5-tool" && item["text"] == "v2-legacy"),
        "legacy changed=false items_since must return parent tool completion: {legacy_edit}"
    );
    // Restrict then restore p5: legacy changed=false gets full `ids` + restored item body.
    rb_store.set_flag(&p5, "private", true)?;
    let before_p5_restore = crate::log::head(&rb_store.conn)?.0;
    rb_store.set_flag(&p5, "private", false)?;
    let legacy_restored = rb_store.items_since(
        &f5.id,
        f5_head,
        &[],
        Some(&(gen6.clone(), before_p5_restore)),
        &[],
        false,
    )?;
    assert!(
        legacy_restored["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "p5-tool"),
        "legacy changed=false items_since after restored access must return missing inherited item bodies: {legacy_restored}"
    );
    assert!(legacy_restored["ids"].as_array().is_some());

    // Delete parent p5, then run rollback `materialize_all_fork_inheritance`:
    // generation must rotate and user_version drop to 2 so an offline replica
    // polling with pre-rollback `(gen6, cursor)` gets full `ids` without `p5-tool`.
    let offline_cursor = crate::log::head(&rb_store.conn)?.0;
    let mut p5_row = rb_store.thread(&p5)?;
    p5_row.placement = Placement::Retired;
    rb_store.save_thread(&p5_row)?;
    rb_store.delete_thread(&p5)?;
    rb_store.materialize_all_fork_inheritance()?;
    let ver_after_rb: i64 = rb_store
        .conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(ver_after_rb, 2);
    let gen_after_rb = crate::log::generation(&rb_store.conn)?;
    assert_ne!(
        gen_after_rb, gen6,
        "rollback materialization must rotate log generation so offline legacy replicas reconcile"
    );
    let offline_poll = rb_store.items_since(
        &f5.id,
        f5_head,
        &[],
        Some(&(gen6, offline_cursor)),
        &[],
        false,
    )?;
    let remaining_ids: Vec<&str> = offline_poll["ids"]
        .as_array()
        .expect("offline legacy replica must receive full ids reconciliation after rollback")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(remaining_ids, vec!["p5-post"]);

    // 7. Expired legacy cursor (`changed = false`, stale generation) still returns
    //    all authorized inherited item bodies alongside `ids`, boot `sync::replica`
    //    marks `inheritedChanged: true`, and same-ID replacement of the last
    //    inheriting fork keeps `user_version == 11` until rollback materialization.
    let exp_root = tempfile::tempdir()?;
    let mut exp_store = Store::open(exp_root.path())?;
    let p6 = create(&mut exp_store, exp_root.path().to_str().unwrap())?;
    message(&mut exp_store, &p6, "p6-pre")?;
    exp_store.event(&json!({
        "kind": "compaction",
        "threadId": p6,
        "items": [river_pilot_harness::Item::user_text("summary-p6")]
    }))?;
    message(&mut exp_store, &p6, "p6-post")?;
    let f6 = exp_store.fork(&p6, None)?;
    let f6_head: i64 = exp_store.conn.query_row(
        "SELECT coalesce(max(seq),0) FROM items WHERE thread_id=?1",
        [&f6.id],
        |row| row.get(0),
    )?;
    let expired_poll = exp_store.items_since(
        &f6.id,
        f6_head,
        &[],
        Some(&("expired-generation".into(), 0)),
        &[],
        false,
    )?;
    assert!(
        expired_poll["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "p6-pre"),
        "expired legacy cursor must return authorized inherited bodies alongside ids: {expired_poll}"
    );
    let boot_reply = crate::sync::replica(
        &exp_store,
        &crate::sync::ReplicaArgs {
            boot: Some(String::new()),
            limit_bytes: Some(1 << 20),
            inherited_invalidation: true,
            ..Default::default()
        },
    )?;
    let boot_f6 = boot_reply["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["tbl"] == "thread" && e["row"]["thread"]["id"] == f6.id)
        .expect("boot sync::replica must include f6");
    assert_eq!(
        boot_f6["row"]["inheritedChanged"],
        json!(true),
        "boot sync::replica must mark inheritedChanged on forks with inheritance so reconnect/boot resets cached pages"
    );
    // Delete unflagged parent p6, then replace the last inheriting fork f6 itself:
    // user_version must remain fenced at 11 until rollback materialization rotates generation.
    let mut p6_row = exp_store.thread(&p6)?;
    p6_row.placement = Placement::Retired;
    exp_store.save_thread(&p6_row)?;
    exp_store.delete_thread(&p6)?;
    let mut longer_f6 = exp_store.manifest(&f6.id)?;
    longer_f6["transcript"].as_array_mut().unwrap().push(json!({
        "id": "f6-extra",
        "threadId": f6.id,
        "kind": "user",
        "state": "complete",
        "text": "f6-extra"
    }));
    let exp_host = exp_store.host.clone();
    let (outcome_f6, _) = exp_store.import_thread(&longer_f6, &exp_host, "Peer")?;
    assert_eq!(outcome_f6, crate::records::Import::Replaced);
    let ver_after_self_replace: i64 =
        exp_store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(
        ver_after_self_replace, 11,
        "replacing the last inheriting fork must keep user_version fenced at 11 while fork_inheritance_cleared is pending"
    );
    exp_store.materialize_all_fork_inheritance()?;
    let ver_after_exp_rb: i64 = exp_store
        .conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(ver_after_exp_rb, 2);

    // 8. Durable remote invalidation replay on a hub: recording a cleared marker
    //    for a remote peer's thread (`host != hub.host`) writes `owned = 0` so
    //    the hub never advertises the foreign thread as owned in `sync::replica`,
    //    while `link::tail::stale_forks_in_batch` replays `id` across a
    //    disconnected desktop window's saved cursor `(saved_after, through]`
    //    (covering both interrupted multi-page catch-ups and desktop reconnects).
    let hub_root = tempfile::tempdir()?;
    let mut hub_store = Store::open(hub_root.path())?;
    let remote_id = create(&mut hub_store, hub_root.path().to_str().unwrap())?;
    let mut remote_fork = hub_store.thread(&remote_id)?;
    remote_fork.host = "remote-owner-host".into();
    hub_store.save_thread(&remote_fork)?;
    let desktop_saved_cursor = crate::log::head(&hub_store.conn)?;
    let hub_gen = crate::log::generation(&hub_store.conn)?;
    crate::fork::record_inheritance_cleared_conn(&hub_store.conn, &remote_id)?;
    let hub_batch = crate::link::tail::app_batch(&hub_store.conn, desktop_saved_cursor, false)?;
    assert!(
        hub_batch.through > desktop_saved_cursor,
        "remote invalidation marker must advance window batch.through past desktop_saved_cursor"
    );
    let hub_stale = crate::link::tail::stale_forks_in_batch(
        &hub_store.conn,
        &hub_batch,
        desktop_saved_cursor,
        true,
    )?;
    assert!(
        hub_stale.inherited.iter().any(|id| id == &remote_id),
        "reconnecting desktop window must replay remote inherited invalidation: {:?}",
        hub_stale.inherited
    );
    let hub_own_sync = crate::sync::replica(
        &hub_store,
        &crate::sync::ReplicaArgs {
            after: Some(desktop_saved_cursor.0),
            generation: hub_gen,
            limit_bytes: Some(1 << 20),
            inherited_invalidation: true,
            ..Default::default()
        },
    )?;
    assert!(
        !hub_own_sync["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["key"] == remote_id),
        "hub sync::replica must never advertise a foreign peer's thread as owned: {hub_own_sync}"
    );

    // 9. Copying-fork preview enforces the same ancestor authorization checks:
    //    if parent A becomes `private` while fork B is still copying and
    //    unflagged, `transcript_page_with_preview(..., true)` must not serve A's
    //    restricted rows.
    let prev_root = tempfile::tempdir()?;
    let mut prev_store = Store::open(prev_root.path())?;
    let prev_parent = create(&mut prev_store, prev_root.path().to_str().unwrap())?;
    message(&mut prev_store, &prev_parent, "prev-secret")?;
    prev_store.event(&json!({
        "kind": "compaction",
        "threadId": prev_parent,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut prev_store, &prev_parent, "prev-post")?;
    let mut prev_prepared = prev_store.prepare_fork(&prev_parent, None)?;
    let prev_fork_id = prev_prepared.thread.id.clone();
    let (auth2, gate2) = crate::team_sharing::tool::test_gate();
    prev_store.place_fork(&mut prev_prepared, (&auth2, &gate2))?;
    let open_preview = prev_store.transcript_page_with_preview(&prev_fork_id, None, true)?;
    assert!(
        open_preview["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "prev-secret"),
        "preview before parent restriction should serve parent rows"
    );
    prev_store.set_flag(&prev_parent, "private", true)?;
    let gated_preview = prev_store.transcript_page_with_preview(&prev_fork_id, None, true)?;
    assert!(
        !gated_preview["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "prev-secret" || item["id"] == "prev-post"),
        "copying-fork preview must not serve rows from a newly private parent: {gated_preview}"
    );

    // 10. Cutoff-aware intermediate-ancestor deduplication: tool `span-tool`
    //     starts before A's compaction, message `mid-m` is saved after A's
    //     compaction, and `span-tool` completes AFTER `mid-m`. Fork A -> B,
    //     then fork B at `mid-m` into C: B's copy of `span-tool` sits AFTER
    //     C's cutoff on B and is not copied into C, so C MUST still see A's
    //     original `span-tool` across transcript_page, items_page, manifest,
    //     and materialization.
    let cut_root = tempfile::tempdir()?;
    let mut cut_store = Store::open(cut_root.path())?;
    let ca = create(&mut cut_store, cut_root.path().to_str().unwrap())?;
    cut_store.event(&json!({
        "kind": "modelItem",
        "threadId": ca,
        "item": {"type": "function_call", "call_id": "span-tool", "name": "bash", "arguments": "{}"}
    }))?;
    cut_store.event(&json!({
        "kind": "item",
        "threadId": ca,
        "item": {
            "id": "span-tool",
            "threadId": ca,
            "kind": "tool",
            "state": "running",
            "text": "running",
            "tool": {"name": "bash", "arguments": {}}
        }
    }))?;
    cut_store.event(&json!({
        "kind": "compaction",
        "threadId": ca,
        "items": [river_pilot_harness::Item::user_text("summary-ca")]
    }))?;
    message(&mut cut_store, &ca, "mid-m")?;
    cut_store.event(&json!({
        "kind": "modelItem",
        "threadId": ca,
        "item": {"type": "function_call_output", "call_id": "span-tool", "output": "late-output"}
    }))?;
    cut_store.event(&json!({
        "kind": "item",
        "threadId": ca,
        "item": {
            "id": "span-tool",
            "threadId": ca,
            "kind": "tool",
            "state": "complete",
            "text": "late-output",
            "tool": {"name": "bash", "arguments": {}, "output": "late-output"}
        }
    }))?;
    let cb = cut_store.fork(&ca, None)?;
    // Fork B at `mid-m` -> C inherits from B (cutoff < B's copy of span-tool) -> A.
    let cc = cut_store.fork(&cb.id, Some("mid-m"))?;
    let cc_page_ids: Vec<String> = cut_store.transcript_page(&cc.id, None)?["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert!(
        cc_page_ids.iter().any(|id| id == "span-tool"),
        "C must still see A's span-tool when B's copy lies past C's cutoff on B: {cc_page_ids:?}"
    );
    let cc_manifest_ids: Vec<String> = cut_store.manifest(&cc.id)?["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert!(
        cc_manifest_ids.iter().any(|id| id == "span-tool"),
        "C manifest must include A's span-tool: {cc_manifest_ids:?}"
    );
    let cc_items_page = cut_store.items_page(&cc.id, 0, 1 << 20)?;
    assert!(
        cc_items_page["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "span-tool"),
        "C items_page must include A's span-tool"
    );
    cut_store.materialize_fork_inheritance(&cc.id)?;
    let cc_after_mat_ids: Vec<String> = cut_store.transcript_page(&cc.id, None)?["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert!(
        cc_after_mat_ids.iter().any(|id| id == "span-tool"),
        "C after materialization must retain A's span-tool: {cc_after_mat_ids:?}"
    );

    // Also compact B after `span-tool` finished and fork C2 from B:
    // before AND after materializing C2, the ordered transcript must remain
    // `[mid-m, span-tool, b2-after]` (never moving shadowed A's earlier
    // `span-tool` ahead of `mid-m`).
    cut_store.event(&json!({
        "kind": "compaction",
        "threadId": cb.id,
        "items": [river_pilot_harness::Item::user_text("summary-cb")]
    }))?;
    message(&mut cut_store, &cb.id, "b2-after")?;
    let cc2 = cut_store.fork(&cb.id, None)?;
    let before_mat_order: Vec<String> = cut_store.transcript_page(&cc2.id, None)?["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(before_mat_order, vec!["mid-m", "span-tool", "b2-after"]);
    cut_store.materialize_fork_inheritance(&cc2.id)?;
    let after_mat_order: Vec<String> = cut_store.transcript_page(&cc2.id, None)?["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        after_mat_order, before_mat_order,
        "materializing nested fork with shadowed ancestor item must preserve exact transcript order"
    );
    Ok(())
}

#[tokio::test]
async fn active_parent_routine_activity_does_not_refold_or_stale_forks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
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
    let cwd = root.path().to_str().unwrap();

    let (parent, fork_id) = {
        let mut store = core.state.store.lock();
        let parent = create(&mut store, cwd)?;
        message(&mut store, &parent, "pre-1")?;
        message(&mut store, &parent, "pre-2")?;
        store.event(&json!({
            "kind": "compaction",
            "threadId": parent,
            "items": [river_pilot_harness::Item::user_text("summary")]
        }))?;
        message(&mut store, &parent, "post-1")?;
        let fork = store.fork(&parent, None)?;
        (parent, fork.id)
    };

    // Initial fold and directory backfill so the fork is completely caught up.
    let mut proj_cursor = crate::projector::backfill(&core)?;
    crate::turn_rows::catch_up(&core, &fork_id)?;
    let (cursor_before, gen_before, last_item_seq) = {
        let store = core.state.store.lock();
        let last_seq: i64 = store.conn.query_row(
            "SELECT coalesce(max(seq), 0) FROM items WHERE thread_id=?1",
            [&fork_id],
            |row| row.get(0),
        )?;
        (
            crate::log::head(&store.conn)?,
            crate::log::generation(&store.conn)?,
            last_seq,
        )
    };

    // Routine activity on the active parent (status/title updates + post-cutoff
    // messages) and routine metadata update on the fork itself must NOT trigger
    // full refolds, stale desktop notices, or peer rebases.
    {
        let mut store = core.state.store.lock();
        let mut p_row = store.thread(&parent)?;
        p_row.title = "Active parent renamed".into();
        p_row.last_used_at = "2026-12-21T19:30:00Z".into();
        store.save_thread(&p_row)?;
        message(&mut store, &parent, "post-2-after-fork")?;
        message(&mut store, &parent, "post-3-after-fork")?;
        let mut f_row = store.thread(&fork_id)?;
        f_row.title = "Fork renamed".into();
        store.save_thread(&f_row)?;
    }

    // 1. Projector tail must not wake `turn_rows` for the fork.
    let (next_cursor, _, written) = crate::projector::tail(&core, proj_cursor)?;
    proj_cursor = next_cursor;
    assert!(
        !written.contains(&fork_id),
        "routine parent/child updates must not schedule turn refolds for {fork_id}: {written:?}"
    );

    {
        let store = core.state.store.lock();
        let head = crate::log::head(&store.conn)?;

        // 2. `turn_rows::stale` and `turn_rows::behind` must both consider the fork current.
        assert_eq!(
            crate::turn_rows::stale(&store.conn, &fork_id, head)?,
            None,
            "routine parent activity must not make fork turns stale"
        );
        assert!(
            !crate::turn_rows::behind(&store.conn, &store.host)?.contains(&fork_id),
            "routine parent activity must not mark fork behind at startup"
        );

        // 3. Desktop `link::tail` must not emit `TRANSCRIPT_STALE` for the fork.
        let batch = crate::link::tail::app_batch(&store.conn, cursor_before, false)?;
        let stale =
            crate::link::tail::stale_forks_in_batch(&store.conn, &batch, cursor_before, true)?;
        assert!(
            !stale.inherited.contains(&fork_id),
            "routine parent activity must not emit desktop TRANSCRIPT_STALE: {:?}",
            stale.inherited
        );

        // 4. `sync::replica` must stay quiet for both upgraded and legacy hubs.
        for inherited_invalidation in [true, false] {
            let delta = crate::sync::replica(
                &store,
                &crate::sync::ReplicaArgs {
                    after: Some(cursor_before.0),
                    generation: gen_before.clone(),
                    inherited_invalidation,
                    ..Default::default()
                },
            )?;
            assert!(
                delta.get("rebase").is_none(),
                "routine parent activity must not force legacy rebase (cap={inherited_invalidation}): {delta}"
            );
            let fork_entry = delta["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["tbl"] == "thread" && e["row"]["thread"]["id"] == fork_id);
            if let Some(entry) = fork_entry {
                assert!(
                    entry["row"].get("inheritedChanged").is_none(),
                    "routine parent/child metadata update must not set inheritedChanged: {entry}"
                );
            }
        }

        // 5. `threads_since_changes` and `items_since` must not flag the fork as item-changed or rebase.
        let since = Store::threads_since_changes(&store.conn, cursor_before.0, true)?;
        assert!(
            !since.item_changed.contains(&fork_id),
            "routine parent activity must not mark fork item_changed: {:?}",
            since.item_changed
        );
        let cursor_pair = (gen_before.clone(), cursor_before.0);
        let delta_items =
            store.items_since(&fork_id, last_item_seq, &[], Some(&cursor_pair), &[], true)?;
        assert!(
            delta_items.get("rebase").is_none(),
            "routine parent/child metadata update must not rebase items_since: {delta_items}"
        );
    }

    // 6. A new message on the fork itself must fold incrementally (from > i64::MIN),
    //    NOT refold all inherited parent items from i64::MIN.
    {
        let mut store = core.state.store.lock();
        message(&mut store, &fork_id, "fork-own-reply")?;
        let head = crate::log::head(&store.conn)?;
        let (from, _) = crate::turn_rows::stale(&store.conn, &fork_id, head)?
            .expect("fork's own new message should be stale");
        assert!(
            from > i64::MIN,
            "new message on fork must fold incrementally instead of full i64::MIN refold (got {from})"
        );
    }
    crate::turn_rows::catch_up(&core, &fork_id)?;

    // 7. A real pre-cutoff item edit on the parent MUST still propagate across all paths.
    let before_edit = {
        let store = core.state.store.lock();
        crate::log::head(&store.conn)?
    };
    {
        let mut store = core.state.store.lock();
        store.event(&json!({
            "kind": "item",
            "threadId": parent,
            "item": {
                "id": "pre-1",
                "threadId": parent,
                "kind": "user",
                "state": "complete",
                "text": "pre-1-updated"
            }
        }))?;
    }
    let (next_cursor, _, written_edit) = crate::projector::tail(&core, proj_cursor)?;
    proj_cursor = next_cursor;
    assert!(
        written_edit.contains(&fork_id),
        "pre-cutoff ancestor item edit must wake projector for fork"
    );
    {
        let store = core.state.store.lock();
        let head = crate::log::head(&store.conn)?;
        assert_eq!(
            crate::turn_rows::stale(&store.conn, &fork_id, head)?.map(|(from, _)| from),
            Some(i64::MIN),
            "pre-cutoff ancestor item edit must refold fork from i64::MIN"
        );
        let batch = crate::link::tail::app_batch(&store.conn, before_edit, false)?;
        let stale =
            crate::link::tail::stale_forks_in_batch(&store.conn, &batch, before_edit, true)?;
        assert!(
            stale.inherited.contains(&fork_id),
            "pre-cutoff ancestor item edit must emit desktop TRANSCRIPT_STALE"
        );
        let legacy = crate::sync::replica(
            &store,
            &crate::sync::ReplicaArgs {
                after: Some(before_edit.0),
                generation: gen_before.clone(),
                inherited_invalidation: false,
                ..Default::default()
            },
        )?;
        assert_eq!(
            legacy["rebase"], true,
            "pre-cutoff ancestor item edit must rebase legacy hubs"
        );
    }
    crate::turn_rows::catch_up(&core, &fork_id)?;

    // 8. A real visibility change (`flags`) on the parent MUST still invalidate
    //    turns, desktop tail, live peer sync, and `items_since`.
    let before_flag = {
        let store = core.state.store.lock();
        crate::log::head(&store.conn)?
    };
    {
        let mut store = core.state.store.lock();
        store.set_flag(&parent, "private", true)?;
    }
    let (_, _, written_flag) = crate::projector::tail(&core, proj_cursor)?;
    assert!(
        written_flag.contains(&fork_id),
        "parent flag change must wake projector for fork"
    );
    {
        let store = core.state.store.lock();
        let batch = crate::link::tail::app_batch(&store.conn, before_flag, false)?;
        let stale =
            crate::link::tail::stale_forks_in_batch(&store.conn, &batch, before_flag, true)?;
        assert!(
            stale.inherited.contains(&fork_id),
            "parent flag change must emit desktop TRANSCRIPT_STALE"
        );
        let upgraded = crate::sync::replica(
            &store,
            &crate::sync::ReplicaArgs {
                after: Some(before_flag.0),
                generation: gen_before.clone(),
                inherited_invalidation: true,
                ..Default::default()
            },
        )?;
        assert!(
            upgraded["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["tbl"] == "thread"
                    && e["row"]["thread"]["id"] == fork_id
                    && e["row"]["inheritedChanged"] == true),
            "parent flag change must set inheritedChanged=true: {upgraded}"
        );
        let flag_pair = (gen_before.clone(), before_flag.0);
        let items_rebase =
            store.items_since(&fork_id, last_item_seq, &[], Some(&flag_pair), &[], true)?;
        assert_eq!(
            items_rebase["rebase"], true,
            "parent flag change must rebase items_since"
        );
    }

    Ok(())
}

#[test]
fn fork_inheritance_upgrade_and_rollback_reconciles_pre_transition_visibility_changes() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().unwrap();

    // Seed parent A (with pre-compaction item `old-pre`) and fork B.
    let (fork_id, peer_cursor_before_restrict, log_gen, fork_last_item_seq) = {
        let mut store = Store::open(root.path())?;
        let parent = create(&mut store, cwd)?;
        message(&mut store, &parent, "old-pre")?;
        store.event(&json!({
            "kind": "compaction",
            "threadId": parent,
            "items": [river_pilot_harness::Item::user_text("summary")]
        }))?;
        message(&mut store, &parent, "old-post")?;
        let fork = store.fork(&parent, None)?;
        let last_seq: i64 = store.conn.query_row(
            "SELECT coalesce(max(seq), 0) FROM items WHERE thread_id=?1",
            [&fork.id],
            |row| row.get(0),
        )?;
        let cursor = crate::log::head(&store.conn)?.0;
        let generation = crate::log::generation(&store.conn)?;

        // Simulate an older inheritance-aware build (e.g. `4b161b5a`):
        // - Its `log_self.schema` fingerprint differs from this build's.
        // - When parent A becomes `private`, it updates `threads` and clears
        //   B's turns WITHOUT writing a `fork_inheritance_cleared` watermark.
        store
            .conn
            .execute("UPDATE log_self SET schema='old-inheritance-build-v11'", [])?;
        let mut p_row = store.thread(&parent)?;
        p_row.flags.insert("private".into());
        store.conn.execute(
            "UPDATE threads SET body=?2 WHERE id=?1",
            rusqlite::params![&parent, serde_json::to_string(&p_row)?],
        )?;
        store
            .conn
            .execute("DELETE FROM turns WHERE thread_id=?1", [&fork.id])?;
        store
            .conn
            .execute("DELETE FROM turns_through WHERE thread_id=?1", [&fork.id])?;
        assert!(
            !crate::fork::inheritance_cleared_after_conn(&store.conn, &fork.id, cursor)?,
            "old writer leaves no fork_inheritance_cleared row"
        );
        (fork.id, cursor, generation, last_seq)
    };

    // 1. Upgrade: reopening with this build must detect the schema transition
    //    and force reconciliation for pre-upgrade peer cursors (both upgraded
    //    and legacy hubs, plus direct `items_since` callers).
    let cursor_after_upgrade = {
        let store = Store::open(root.path())?;
        assert_eq!(
            crate::log::generation(&store.conn)?,
            log_gen,
            "normal upgrade keeps log generation intact"
        );
        let upgraded = crate::sync::replica(
            &store,
            &crate::sync::ReplicaArgs {
                after: Some(peer_cursor_before_restrict),
                generation: log_gen.clone(),
                inherited_invalidation: true,
                ..Default::default()
            },
        )?;
        assert!(
            upgraded["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["tbl"] == "thread"
                    && e["row"]["thread"]["id"] == fork_id
                    && e["row"]["inheritedChanged"] == true),
            "upgraded peer must receive inheritedChanged for pre-upgrade restriction: {upgraded}"
        );
        let legacy = crate::sync::replica(
            &store,
            &crate::sync::ReplicaArgs {
                after: Some(peer_cursor_before_restrict),
                generation: log_gen.clone(),
                inherited_invalidation: false,
                ..Default::default()
            },
        )?;
        assert_eq!(
            legacy["rebase"], true,
            "legacy peer must receive rebase for pre-upgrade restriction: {legacy}"
        );
        let cursor_pair = (log_gen.clone(), peer_cursor_before_restrict);
        let rebase_items = store.items_since(
            &fork_id,
            fork_last_item_seq,
            &[],
            Some(&cursor_pair),
            &[],
            true,
        )?;
        assert_eq!(
            rebase_items["rebase"], true,
            "items_since(changed=true) must rebase for pre-upgrade restriction: {rebase_items}"
        );
        let legacy_items = store.items_since(
            &fork_id,
            fork_last_item_seq,
            &[],
            Some(&cursor_pair),
            &[],
            false,
        )?;
        assert!(
            !legacy_items["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == "old-pre"),
            "legacy items_since(changed=false) must omit revoked ancestor prefix: {legacy_items}"
        );
        let cur = crate::log::head(&store.conn)?.0;

        // 2. Rollback to the old build and restore access (`B` also becomes
        //    `private`, again without writing `fork_inheritance_cleared`).
        store
            .conn
            .execute("UPDATE log_self SET schema='old-inheritance-build-v11'", [])?;
        let mut f_row = store.thread(&fork_id)?;
        f_row.flags.insert("private".into());
        store.conn.execute(
            "UPDATE threads SET body=?2 WHERE id=?1",
            rusqlite::params![&fork_id, serde_json::to_string(&f_row)?],
        )?;
        assert!(
            !crate::fork::inheritance_cleared_after_conn(&store.conn, &fork_id, cur)?,
            "old writer during rollback leaves no newer watermark"
        );
        cur
    };

    // 3. Re-upgrade: reopening with this build must reconcile the restored
    //    prefix across upgraded peers, legacy peers, and `items_since`.
    let cursor_after_reupgrade = {
        let store = Store::open(root.path())?;
        let upgraded = crate::sync::replica(
            &store,
            &crate::sync::ReplicaArgs {
                after: Some(cursor_after_upgrade),
                generation: log_gen.clone(),
                inherited_invalidation: true,
                ..Default::default()
            },
        )?;
        assert!(
            upgraded["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["tbl"] == "thread"
                    && e["row"]["thread"]["id"] == fork_id
                    && e["row"]["inheritedChanged"] == true),
            "re-upgrade must emit inheritedChanged after rollback access restoration: {upgraded}"
        );
        let legacy = crate::sync::replica(
            &store,
            &crate::sync::ReplicaArgs {
                after: Some(cursor_after_upgrade),
                generation: log_gen.clone(),
                inherited_invalidation: false,
                ..Default::default()
            },
        )?;
        assert_eq!(
            legacy["rebase"], true,
            "re-upgrade must rebase legacy peer after rollback access restoration: {legacy}"
        );
        let cursor_pair = (log_gen.clone(), cursor_after_upgrade);
        let restored_legacy = store.items_since(
            &fork_id,
            fork_last_item_seq,
            &[],
            Some(&cursor_pair),
            &[],
            false,
        )?;
        assert!(
            restored_legacy["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == "old-pre"),
            "legacy items_since(changed=false) must restore ancestor prefix body after re-upgrade: {restored_legacy}"
        );
        crate::log::head(&store.conn)?.0
    };

    // 4. Normal restart of this build must NOT bump `fork_inheritance_cleared`
    //    or trigger spurious invalidations.
    let store = Store::open(root.path())?;
    assert!(
        !crate::fork::inheritance_cleared_after_conn(
            &store.conn,
            &fork_id,
            cursor_after_reupgrade
        )?,
        "normal restart on same schema must not bump fork_inheritance_cleared"
    );
    let steady = crate::sync::replica(
        &store,
        &crate::sync::ReplicaArgs {
            after: Some(cursor_after_reupgrade),
            generation: log_gen,
            inherited_invalidation: false,
            ..Default::default()
        },
    )?;
    assert!(
        steady.get("rebase").is_none(),
        "normal restart must not force peer rebase: {steady}"
    );
    Ok(())
}

#[test]
fn sync_replica_preserves_inherited_item_invalidations_across_paginated_boundaries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cwd = root.path().to_str().unwrap();

    // Ensure `log_items_latest` / `log_threads_latest` fast path is active,
    // since latest-write coalescing happens on those materialized tables.
    store.conn.execute(
        "INSERT OR REPLACE INTO maintenance(task, through, done) VALUES(?1, 0, 1)",
        [crate::log::LOG_LATEST_BACKFILL],
    )?;

    // Helper: drain every page of `sync::replica` under a tight byte limit and
    // return `(saw_inherited_changed, total_pages)` for `target_fork`.
    let drain_pages = |store: &Store,
                       mut after: i64,
                       generation: &str,
                       limit_bytes: usize,
                       target_fork: &str|
     -> Result<(bool, usize)> {
        let mut saw_inherited = false;
        let mut pages = 0usize;
        loop {
            pages += 1;
            assert!(pages <= 20, "paginated sync::replica failed to terminate");
            let page = crate::sync::replica(
                store,
                &crate::sync::ReplicaArgs {
                    after: Some(after),
                    generation: generation.to_owned(),
                    limit_bytes: Some(limit_bytes),
                    inherited_invalidation: true,
                    ..Default::default()
                },
            )?;
            let through = page["through"].as_i64().unwrap();
            assert!(
                through > after || page["more"] != true,
                "each page must advance through: after={after}, page={page}"
            );
            for entry in page["entries"].as_array().unwrap() {
                if entry["tbl"] == "thread"
                    && entry["row"]["thread"]["id"] == target_fork
                    && entry["row"]["inheritedChanged"] == true
                {
                    saw_inherited = true;
                }
            }
            after = through;
            if page["more"] != true {
                break;
            }
        }
        Ok((saw_inherited, pages))
    };

    // 1. Latest-write coalescing across a byte-limited page boundary:
    //    parent A edits a pre-cutoff item (`pre-edit`), an unrelated thread T
    //    writes a large title, and parent A then writes a post-cutoff message
    //    (coalescing `log_items_latest(A)` past T). Paginated `sync::replica`
    //    must still deliver `inheritedChanged: true` for fork B.
    let parent1 = create(&mut store, cwd)?;
    message(&mut store, &parent1, "p1-pre")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": parent1,
        "items": [river_pilot_harness::Item::user_text("summary-1")]
    }))?;
    message(&mut store, &parent1, "p1-post")?;
    let fork1 = store.fork(&parent1, None)?;
    let filler1 = create(&mut store, cwd)?;
    let gen1 = crate::log::generation(&store.conn)?;
    let after1 = crate::log::head(&store.conn)?.0;

    store.event(&json!({
        "kind": "item",
        "threadId": parent1,
        "item": {
            "id": "p1-pre",
            "threadId": parent1,
            "kind": "user",
            "state": "complete",
            "text": "p1-pre-edited"
        }
    }))?;
    let mut f1 = store.thread(&filler1)?;
    f1.title = "F".repeat(1200);
    store.save_thread(&f1)?;
    message(&mut store, &parent1, "p1-post-after-edit")?;

    let (saw1, pages1) = drain_pages(&store, after1, &gen1, 1400, &fork1.id)?;
    assert!(
        pages1 >= 2,
        "expected multi-page replica sync for coalescing test, got {pages1} page(s)"
    );
    assert!(
        saw1,
        "paginated sync::replica must not lose fork1 inheritedChanged when log_items_latest coalesces parent1 past a page boundary"
    );

    // 2. Fork with a later metadata entry across a page boundary:
    //    parent A edits a pre-cutoff item, unrelated thread T writes, and fork
    //    B then gets a metadata rename. Moving B back to the ancestor edit's
    //    seq guarantees the byte limit cannot advance past A's edit without
    //    delivering B's `inheritedChanged: true`.
    let parent2 = create(&mut store, cwd)?;
    message(&mut store, &parent2, "p2-pre")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": parent2,
        "items": [river_pilot_harness::Item::user_text("summary-2")]
    }))?;
    message(&mut store, &parent2, "p2-post")?;
    let fork2 = store.fork(&parent2, None)?;
    let filler2 = create(&mut store, cwd)?;
    let after2 = crate::log::head(&store.conn)?.0;

    store.event(&json!({
        "kind": "item",
        "threadId": parent2,
        "item": {
            "id": "p2-pre",
            "threadId": parent2,
            "kind": "user",
            "state": "complete",
            "text": "p2-pre-edited"
        }
    }))?;
    let mut f2 = store.thread(&filler2)?;
    f2.title = "G".repeat(1200);
    store.save_thread(&f2)?;
    let mut b2 = store.thread(&fork2.id)?;
    b2.title = "Fork2 renamed after parent edit".into();
    store.save_thread(&b2)?;

    let (saw2, pages2) = drain_pages(&store, after2, &gen1, 1400, &fork2.id)?;
    assert!(
        pages2 >= 2,
        "expected multi-page replica sync for later-metadata test, got {pages2} page(s)"
    );
    assert!(
        saw2,
        "paginated sync::replica must not lose fork2 inheritedChanged when fork2 has a later metadata entry"
    );
    Ok(())
}

/// Materializing a fork renumbers its events and replies; a watcher that
/// heard a reply before must not hear it again on the fork's next silent turn.
#[test]
fn materializing_a_fork_keeps_a_heard_reply_heard() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cwd = root.path().to_str().unwrap();
    let parent = create(&mut store, cwd)?;
    message(&mut store, &parent, "before")?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": parent,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &parent, "after")?;
    let fork = store.fork(&parent, None)?.id;
    let watcher = create(&mut store, cwd)?;
    store.subscribe(&watcher, crate::delegation::WatchScope::Thread, Some(&fork))?;
    let turn = |store: &mut Store, reply: Option<&str>| -> Result<usize> {
        store.event(&json!({"kind":"status","threadId":fork,"status":"running","turn":true}))?;
        if let Some(text) = reply {
            store.event(&json!({"kind":"item","threadId":fork,"item":{
                "id":Uuid::new_v4().to_string(),"threadId":fork,"kind":"assistant","state":"complete","text":text
            }}))?;
        }
        store.event(&json!({"kind":"status","threadId":fork,"status":"idle"}))?;
        let status = crate::model::RuntimeEvent::Status {
            status: Status::Idle,
            turn: false,
            failed_on: None,
        };
        Ok(store.watch_event(&fork, Status::Running, &status)?.len())
    };
    assert_eq!(turn(&mut store, Some("Done"))?, 1);
    store.materialize_fork_inheritance(&fork)?;
    assert_eq!(
        turn(&mut store, None)?,
        0,
        "a silent turn after materializing does not repeat the reply"
    );
    assert_eq!(turn(&mut store, Some("Done again"))?, 1);
    Ok(())
}

/// A fork's rows fold the items it inherits from its parent. Reading them
/// whole, reading a span of their work, and finding one by id must reach
/// those items in the parent, as `turns` and `transcript_page` do.
#[tokio::test(flavor = "multi_thread")]
async fn a_forks_whole_rows_spans_and_item_reads_reach_the_items_it_inherits() -> Result<()> {
    use anyhow::Context as _;
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = create(&mut store, root.path().to_str().unwrap())?;
    let long = "inherited prose. ".repeat(200);
    store.event(&json!({"kind":"modelItem","threadId":a,"item":{"type":"message","id":"pre-msg","role":"user","content":[{"type":"input_text","text":long}]}}))?;
    store.event(&json!({"kind":"item","threadId":a,"item":{"id":"pre-msg","threadId":a,"kind":"user","text":long,"state":"complete","message":{"type":"text","text":long}}}))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": a,
        "item": {"type": "function_call", "call_id": "pre-tool", "name": "bash", "arguments": "{}"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": a,
        "item": {
            "id": "pre-tool",
            "threadId": a,
            "kind": "tool",
            "state": "complete",
            "text": "done",
            "tool": {"name": "bash", "arguments": {}, "output": "done"}
        }
    }))?;
    store.event(&json!({"kind":"item","threadId":a,"item":{"id":"pre-reply","threadId":a,"kind":"assistant","text":"Answer","reply":true,"state":"complete"}}))?;
    store.event(&json!({
        "kind": "compaction",
        "threadId": a,
        "items": [river_pilot_harness::Item::user_text("summary")]
    }))?;
    message(&mut store, &a, "post-msg")?;
    let b = store.fork(&a, None)?;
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
    crate::projector::tail(&core, crate::log::Seq(0))?;
    crate::turn_rows::fold(&core, &b.id, || {})?;

    let page = crate::sync::turns(
        &core,
        crate::sync::TurnsArgs {
            thread_id: Some(b.id.clone()),
            thread_ids: Vec::new(),
            before: None,
            limit_bytes: None,
            limit_rows: None,
            full: true,
        },
    )?;
    let entries: Vec<Value> = page["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| {
            entry["row"]["body"]["entries"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    let asked = entries
        .iter()
        .find(|entry| entry["id"] == "pre-msg")
        .context("the inherited prompt is a row entry")?;
    assert_eq!(
        asked["text"],
        json!(long),
        "the inherited prompt reads whole"
    );
    assert!(asked["textBytes"].is_null());
    assert_eq!(
        page["latestReplyId"],
        json!("pre-reply"),
        "the latest reply a fork inherits is the one it pages back to"
    );
    let work = entries
        .iter()
        .find(|entry| entry["kind"] == "work")
        .context("the inherited call is work")?;

    let store = core.state.store.lock();
    let range = store.transcript_range(
        &b.id,
        work["seq"].as_i64().unwrap(),
        work["through"].as_i64(),
    )?;
    let ids: Vec<&str> = range["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(
        ids.contains(&"pre-tool"),
        "a span reads the call it inherits: {ids:?}"
    );
    let call = &range["items"][ids.iter().position(|id| *id == "pre-tool").unwrap()];
    assert_eq!(call["threadId"], json!(b.id));
    assert_eq!(call["originThreadId"], json!(a));
    assert_eq!(call["tool"]["output"], json!("done"));

    let found = store.transcript_item(&b.id, "pre-tool")?;
    assert_eq!(found["items"][0]["seq"], work["seq"]);
    Ok(())
}
