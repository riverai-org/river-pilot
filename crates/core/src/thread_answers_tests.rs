use std::sync::Arc;

use anyhow::Result;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::Core,
    link::{self, Lane},
    model::{Item, Workspace},
    peers::{Peer, Session},
    session::{Request, handle},
    session_tests::{Origins, core_with},
    store::Store,
    thread_answers::{AnswerAckUpdate, ThreadAnswerKind, ThreadAnswerSource, ThreadAnswersReply},
    workflow,
};

fn workspace(cwd: &str) -> Workspace {
    Workspace {
        cwd: cwd.into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn insert_raw_item(store: &Store, thread_id: &str, id: &str, seq: i64, body: Value) -> Result<()> {
    store.conn.execute(
        "INSERT INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)",
        params![thread_id, id, body.to_string(), seq],
    )?;
    Ok(())
}

#[test]
fn thread_answers_pairs_replies_notifications_questions_and_respects_pre_upgrade_default()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let tid = Uuid::new_v4().to_string();
    store.create(&tid, "Answers test", workspace("/tmp/ws"))?;

    // 1. Pre-upgrade historical turn (absent `unacked` -> defaults to acked = true).
    insert_raw_item(
        &store,
        &tid,
        "u-old",
        1,
        json!({
            "id": "u-old",
            "threadId": tid,
            "kind": "user",
            "text": "Old historical question?",
            "state": "complete",
            "at": "2026-12-01T10:00:00Z"
        }),
    )?;
    insert_raw_item(
        &store,
        &tid,
        "tool-1",
        2,
        json!({
            "id": "tool-1",
            "threadId": tid,
            "kind": "tool",
            "text": "",
            "state": "complete"
        }),
    )?;
    insert_raw_item(
        &store,
        &tid,
        "a-old",
        3,
        json!({
            "id": "a-old",
            "threadId": tid,
            "kind": "assistant",
            "text": "Old historical answer.",
            "state": "complete",
            "reply": true,
            "display": "reply",
            "at": "2026-12-01T10:01:00Z"
        }),
    )?;

    // Background prose and peer-addressed reply must be excluded.
    insert_raw_item(
        &store,
        &tid,
        "a-bg",
        4,
        json!({
            "id": "a-bg",
            "threadId": tid,
            "kind": "assistant",
            "text": "Working on it...",
            "state": "complete",
            "reply": true,
            "display": "background"
        }),
    )?;
    insert_raw_item(
        &store,
        &tid,
        "a-peer",
        5,
        json!({
            "id": "a-peer",
            "threadId": tid,
            "kind": "assistant",
            "text": "Reply to captain.",
            "state": "complete",
            "reply": true,
            "to": "other-thread"
        }),
    )?;

    // 2. Standalone proactive notify_user (no question paired, unacked = true).
    insert_raw_item(
        &store,
        &tid,
        "a-proactive",
        6,
        json!({
            "id": "a-proactive",
            "threadId": tid,
            "kind": "assistant",
            "text": "CI finished green on #33084.",
            "state": "complete",
            "notification": true,
            "unacked": true,
            "at": "2026-12-10T10:00:00Z"
        }),
    )?;

    // 3. Mid-turn notify_user answering a user prompt (`item.answers`), unacked = true.
    insert_raw_item(
        &store,
        &tid,
        "u-mid",
        7,
        json!({
            "id": "u-mid",
            "threadId": tid,
            "kind": "user",
            "text": "Does the migration need a restart?",
            "state": "complete",
            "at": "2026-12-10T10:05:00Z"
        }),
    )?;
    insert_raw_item(
        &store,
        &tid,
        "a-mid",
        8,
        json!({
            "id": "a-mid",
            "threadId": tid,
            "kind": "assistant",
            "text": "No restart required.",
            "state": "complete",
            "notification": true,
            "answers": "u-mid",
            "unacked": true,
            "at": "2026-12-10T10:06:00Z"
        }),
    )?;

    // 4. Resolved & pending agent ask_question cards + dismissed card (skipped).
    insert_raw_item(
        &store,
        &tid,
        "q-resolved",
        9,
        json!({
            "id": "q-resolved",
            "threadId": tid,
            "kind": "question",
            "text": "Pick layout",
            "state": "resolved",
            "request": {
                "id": "q-resolved",
                "question": true,
                "questions": [{
                    "id": "q1",
                    "question": "Pick layout?",
                    "options": ["Variant A", "Variant B"],
                    "answer": {"selected": ["Variant A"], "text": ""}
                }]
            },
            "doneAt": "2026-12-10T10:10:00Z"
        }),
    )?;
    insert_raw_item(
        &store,
        &tid,
        "q-dismissed",
        10,
        json!({
            "id": "q-dismissed",
            "threadId": tid,
            "kind": "question",
            "text": "Dismissed question",
            "state": "resolved",
            "request": {
                "id": "q-dismissed",
                "question": true,
                "dismissed": true,
                "questions": [{"id": "qd", "question": "Dismissed?"}]
            }
        }),
    )?;
    insert_raw_item(
        &store,
        &tid,
        "q-pending",
        11,
        json!({
            "id": "q-pending",
            "threadId": tid,
            "kind": "question",
            "text": "Ship behind toggle?",
            "state": "pending",
            "request": {
                "id": "q-pending",
                "question": true,
                "questions": [{
                    "id": "qp",
                    "question": "Ship behind toggle?",
                    "options": ["Default on", "Behind toggle"]
                }]
            },
            "at": "2026-12-10T10:12:00Z"
        }),
    )?;

    // 5. Unanswered in-flight user question at the top of the thread.
    insert_raw_item(
        &store,
        &tid,
        "u-inflight",
        12,
        json!({
            "id": "u-inflight",
            "threadId": tid,
            "kind": "user",
            "text": "Did cache hit rate recover?",
            "state": "complete",
            "at": "2026-12-10T10:15:00Z"
        }),
    )?;

    let reply = store.thread_answers_synced(&tid, 50, None)?;
    assert_eq!(reply.total_answers, 3);
    assert_eq!(reply.unacked_count, 2);
    assert!(!reply.has_more);

    let ids: Vec<&str> = reply.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "u-inflight",
            "q-pending",
            "q-resolved",
            "a-mid",
            "a-proactive",
            "a-old",
        ]
    );

    let inflight = &reply.entries[0];
    assert_eq!(inflight.kind, ThreadAnswerKind::UserQuestion);
    assert_eq!(inflight.source, ThreadAnswerSource::InProgress);
    assert!(inflight.pending);
    assert!(!inflight.ackable);

    let q_pending = &reply.entries[1];
    assert_eq!(q_pending.kind, ThreadAnswerKind::AgentQuestion);
    assert!(q_pending.pending);
    assert_eq!(
        q_pending.answer.as_deref(),
        Some("Options: Default on · Behind toggle")
    );

    let q_resolved = &reply.entries[2];
    assert_eq!(q_resolved.kind, ThreadAnswerKind::AgentQuestion);
    assert!(!q_resolved.pending);
    assert_eq!(q_resolved.answer.as_deref(), Some("Variant A"));

    let a_mid = &reply.entries[3];
    assert_eq!(a_mid.kind, ThreadAnswerKind::Answer);
    assert_eq!(a_mid.source, ThreadAnswerSource::NotifyUser);
    assert_eq!(a_mid.question_item_id.as_deref(), Some("u-mid"));
    assert_eq!(
        a_mid.question.as_deref(),
        Some("Does the migration need a restart?")
    );
    assert!(!a_mid.acked);
    assert_eq!(a_mid.raw_unacked, Some(true));

    let a_proactive = &reply.entries[4];
    assert_eq!(a_proactive.question_item_id, None);
    assert_eq!(a_proactive.question, None);
    assert!(!a_proactive.acked);

    let a_old = &reply.entries[5];
    assert_eq!(a_old.question_item_id.as_deref(), Some("u-old"));
    assert!(
        a_old.acked,
        "pre-upgrade answer without unacked defaults to acked"
    );
    assert_eq!(a_old.raw_unacked, None);

    // Manually un-acking a pre-upgrade answer works and raises unacked_count.
    let outcome = store.set_answer_acks(
        &tid,
        &[AnswerAckUpdate {
            id: "a-old".into(),
            acked: false,
        }],
        false,
    )?;
    assert!(outcome.changed);
    assert!(outcome.failed.is_empty());
    let after = store.thread_answers_synced(&tid, 50, None)?;
    assert_eq!(after.unacked_count, 3);
    assert!(!after.entries.last().unwrap().acked);
    assert_eq!(after.entries.last().unwrap().raw_unacked, Some(true));

    Ok(())
}

#[test]
fn record_event_stamps_unacked_and_reply_to_and_on_conflict_preserves_ack() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let tid = Uuid::new_v4().to_string();
    store.create(&tid, "Stamping", workspace("/tmp/ws"))?;

    let (msg, _) = store.enqueue_request(
        &tid,
        "How does ack sync work?".into(),
        Vec::new(),
        Vec::new(),
        crate::delegation::Caller::User,
        None,
    )?;
    store.event(&json!({
        "kind": "status",
        "threadId": tid,
        "status": "running",
        "turn": true
    }))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": tid,
        "item": {"id": msg.id, "role": "user"}
    }))?;

    // Emit a mid-turn notify_user notification while the turn is running.
    store.event(&json!({
        "kind": "notification",
        "threadId": tid,
        "inputId": msg.id,
        "item": {
            "id": "notif-1",
            "threadId": tid,
            "kind": "assistant",
            "text": "Mid-turn heads-up.",
            "state": "complete",
            "notification": true
        }
    }))?;

    // Stream & complete an assistant item, then emit the human reply event.
    store.event(&json!({
        "kind": "item",
        "threadId": tid,
        "item": {
            "id": "reply-1",
            "threadId": tid,
            "kind": "assistant",
            "text": "It rides on items.body.",
            "state": "complete"
        }
    }))?;
    store.event(&json!({
        "kind": "reply",
        "threadId": tid,
        "inputId": msg.id,
        "itemId": "reply-1",
        "human": true
    }))?;

    let initial = store.thread_answers_synced(&tid, 50, None)?;
    assert_eq!(initial.unacked_count, 2);
    let reply_entry = initial.entries.iter().find(|e| e.id == "reply-1").unwrap();
    assert_eq!(
        reply_entry.question_item_id.as_deref(),
        Some(msg.id.as_str())
    );
    assert!(!reply_entry.acked);

    // User acks `reply-1`; a replayed item write must NOT clobber `unacked: false` or `replyTo`.
    store.set_answer_acks(
        &tid,
        &[AnswerAckUpdate {
            id: "reply-1".into(),
            acked: true,
        }],
        false,
    )?;
    store.event(&json!({
        "kind": "item",
        "threadId": tid,
        "item": {
            "id": "reply-1",
            "threadId": tid,
            "kind": "assistant",
            "text": "It rides on items.body.",
            "state": "complete",
            "reply": true
        }
    }))?;

    let after = store.thread_answers_synced(&tid, 50, None)?;
    assert_eq!(after.unacked_count, 1);
    let reply_entry = after.entries.iter().find(|e| e.id == "reply-1").unwrap();
    assert!(reply_entry.acked, "ON CONFLICT must preserve unacked=false");
    assert_eq!(
        reply_entry.question_item_id.as_deref(),
        Some(msg.id.as_str())
    );

    Ok(())
}

#[test]
fn set_answer_acks_handles_ack_all_preserves_seq_and_rejects_non_answers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let tid = Uuid::new_v4().to_string();
    store.create(&tid, "Batch ack", workspace("/tmp/ws"))?;

    insert_raw_item(
        &store,
        &tid,
        "u1",
        10,
        json!({"id":"u1","threadId":tid,"kind":"user","text":"Q1","state":"complete"}),
    )?;
    insert_raw_item(
        &store,
        &tid,
        "a1",
        20,
        json!({"id":"a1","threadId":tid,"kind":"assistant","text":"A1","state":"complete","reply":true,"unacked":true}),
    )?;
    insert_raw_item(
        &store,
        &tid,
        "a2",
        30,
        json!({"id":"a2","threadId":tid,"kind":"assistant","text":"A2","state":"complete","notification":true,"unacked":true}),
    )?;

    // Rejects non-answer (`u1`) and missing item without aborting valid update.
    let mixed = store.set_answer_acks(
        &tid,
        &[
            AnswerAckUpdate {
                id: "u1".into(),
                acked: true,
            },
            AnswerAckUpdate {
                id: "missing".into(),
                acked: true,
            },
            AnswerAckUpdate {
                id: "a1".into(),
                acked: true,
            },
        ],
        false,
    )?;
    assert_eq!(mixed.updated.len(), 1);
    assert_eq!(mixed.failed.len(), 2);

    // Confirm item `seq` did not move.
    let seq_a1: i64 = store.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='a1'",
        [&tid],
        |row| row.get(0),
    )?;
    assert_eq!(seq_a1, 20);
    let moves: Option<i64> = store
        .conn
        .query_row(
            "SELECT moves FROM items_moved WHERE thread_id=?1",
            [&tid],
            |row| row.get(0),
        )
        .ok();
    assert_eq!(moves, None);

    // `ack_all` clears remaining unacked (`a2`), returns its ID for Undo, and returns authoritative counts.
    let all = store.set_answer_acks(&tid, &[], true)?;
    assert!(all.changed);
    assert_eq!(all.updated.len(), 1);
    assert_eq!(all.updated[0]["id"], "a2");
    assert_eq!(all.total_answers, 2);
    assert_eq!(all.unacked_count, 0);
    assert_eq!(store.thread_answers(&tid, 50, None)?.unacked_count, 0);

    // Undo restores unacked_count authoritatively.
    let undo = store.set_answer_acks(
        &tid,
        &[
            AnswerAckUpdate {
                id: "a1".into(),
                acked: false,
            },
            AnswerAckUpdate {
                id: "a2".into(),
                acked: false,
            },
        ],
        false,
    )?;
    assert_eq!(undo.total_answers, 2);
    assert_eq!(undo.unacked_count, 2);

    Ok(())
}

#[test]
fn thread_answers_uses_projection_indexes_and_paginates_with_accurate_unacked_count() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let tid = Uuid::new_v4().to_string();
    store.create(&tid, "Pagination", workspace("/tmp/ws"))?;

    for i in 1..=6 {
        let u_id = format!("u-{i}");
        let a_id = format!("a-{i}");
        insert_raw_item(
            &store,
            &tid,
            &u_id,
            i * 10,
            json!({"id":u_id,"threadId":tid,"kind":"user","text":format!("Question {i}"),"state":"complete"}),
        )?;
        insert_raw_item(
            &store,
            &tid,
            &a_id,
            i * 10 + 1,
            json!({
                "id": a_id,
                "threadId": tid,
                "kind": "assistant",
                "text": format!("Answer {i}"),
                "state": "complete",
                "reply": true,
                "replyTo": u_id,
                "unacked": true
            }),
        )?;
    }

    store.sync_thread_answers_index(&tid)?;

    // Verify SQLite uses the projection covering indexes (never a full-table scan).
    for (sql, expected_idx) in [
        (
            "EXPLAIN QUERY PLAN
             SELECT count(*) FROM thread_answers_items INDEXED BY thread_answers_items_eligible
             WHERE thread_id=?1 AND eligible=1",
            "thread_answers_items_eligible",
        ),
        (
            "EXPLAIN QUERY PLAN
             SELECT item_id FROM thread_answers_items INDEXED BY thread_answers_items_unacked
             WHERE thread_id=?1 AND eligible=1 AND unacked=1
             ORDER BY seq DESC LIMIT 64",
            "thread_answers_items_unacked",
        ),
        (
            "EXPLAIN QUERY PLAN
             SELECT item_id, seq FROM thread_answers_items INDEXED BY thread_answers_items_seq
             WHERE thread_id=?1 ORDER BY seq DESC LIMIT 50",
            "thread_answers_items_seq",
        ),
    ] {
        let plan: String = store.conn.query_row(sql, [&tid], |row| row.get(3))?;
        assert!(
            plan.contains(expected_idx) && !plan.contains("SCAN"),
            "expected {expected_idx} index search in query plan, got: {plan}"
        );
    }

    let page1 = store.thread_answers(&tid, 2, None)?;
    assert_eq!(page1.entries.len(), 2);
    assert_eq!(page1.entries[0].id, "a-6");
    assert_eq!(page1.entries[1].id, "a-5");
    assert_eq!(page1.total_answers, 6);
    assert_eq!(page1.unacked_count, 6);
    assert!(page1.has_more);
    assert_eq!(page1.next_before_seq, Some(page1.entries[1].seq));

    let page2 = store.thread_answers(&tid, 2, page1.next_before_seq)?;
    assert_eq!(page2.entries.len(), 2);
    assert_eq!(page2.entries[0].id, "a-4");
    assert_eq!(page2.entries[1].id, "a-3");
    assert_eq!(page2.unacked_count, 6);
    assert!(page2.has_more);

    Ok(())
}

#[tokio::test]
async fn large_tool_heavy_transcript_stays_indexed_and_bounded_on_reads_and_ack_all() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let core = core_with(root.path(), Arc::new(Origins::default()))?;
    let tid = Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(&tid, "Large transcript", workspace("/tmp/ws"))?;
        let payload = "x".repeat(4096);
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<16000)
             INSERT INTO items(thread_id,id,body,seq)
             SELECT ?1,'tool-'||x,json_object('id','tool-'||x,'threadId',?1,'kind','tool','state','complete','tool',json_object('output',?2)),x
             FROM n",
            rusqlite::params![tid, payload],
        )?;
        for i in 1..=6i64 {
            let base = 20_000 + i * 10;
            let u_id = format!("u-{i}");
            let a_id = format!("a-{i}");
            insert_raw_item(
                &store,
                &tid,
                &u_id,
                base,
                json!({"id":u_id,"threadId":tid,"kind":"user","text":format!("Question {i}"),"state":"complete"}),
            )?;
            insert_raw_item(
                &store,
                &tid,
                &a_id,
                base + 1,
                json!({
                    "id": a_id,
                    "threadId": tid,
                    "kind": "assistant",
                    "text": format!("Answer {i}"),
                    "state": "complete",
                    "reply": true,
                    "replyTo": u_id,
                    "unacked": i > 3
                }),
            )?;
        }
    }

    // Warm the projection off the store lock (bounded windows).
    let indexed = crate::thread_answers::catch_up(&core, &tid)?;
    assert_eq!(
        indexed, 12,
        "only the 12 conversational rows should be projected, never the 16,000 tool rows"
    );

    // Subsequent page read uses the small projection and skips all 16,000 tool items.
    let reply: ThreadAnswersReply = serde_json::from_value(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 3})),
            },
        )
        .await?,
    )?;
    assert_eq!(reply.total_answers, 6);
    assert_eq!(reply.unacked_count, 3);
    assert_eq!(reply.entries.len(), 3);
    let projected_rows: i64 = core.state.reader.lock().conn.query_row(
        "SELECT count(*) FROM thread_answers_items WHERE thread_id=?1",
        [&tid],
        |row| row.get(0),
    )?;
    assert_eq!(projected_rows, 12);

    // Ack all reads only the 3 rows from `thread_answers_items_unacked` and returns authoritative counts.
    let ack_res = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "set_answer_acks".into(),
            input: Some(json!({"ackAll": true})),
        },
    )
    .await?;
    assert_eq!(ack_res["updated"].as_array().map(Vec::len), Some(3));
    assert_eq!(ack_res["totalAnswers"], 6);
    assert_eq!(ack_res["unackedCount"], 0);

    // Incremental catch-up after 1 new answer updates only that single delta row.
    {
        let store = core.state.store.lock();
        insert_raw_item(
            &store,
            &tid,
            "a-7",
            30_000,
            json!({
                "id": "a-7",
                "threadId": tid,
                "kind": "assistant",
                "text": "Fresh incremental reply",
                "state": "complete",
                "reply": true,
                "replyTo": "u-6",
                "unacked": true
            }),
        )?;
    }
    let delta_written = crate::thread_answers::catch_up(&core, &tid)?;
    assert_eq!(delta_written, 1);
    let after = core.state.reader.lock().thread_answers(&tid, 10, None)?;
    assert_eq!(after.total_answers, 7);
    assert_eq!(after.unacked_count, 1);
    assert_eq!(after.entries[0].id, "a-7");

    Ok(())
}

#[test]
fn wire_contract_and_legacy_item_decoding_compatibility() -> Result<()> {
    let read_req = Request::Workflow {
        thread_id: "t1".into(),
        operation: "thread_answers".into(),
        input: None,
    };
    assert_eq!(read_req.lane(), Lane::Data);
    assert_eq!(read_req.requires(), Some(link::THREAD_ANSWERS));

    let write_req = Request::Workflow {
        thread_id: "t1".into(),
        operation: "set_answer_acks".into(),
        input: Some(json!({"updates": [{"id": "a1", "acked": true}]})),
    };
    assert_eq!(write_req.lane(), Lane::Control);
    assert_eq!(write_req.requires(), Some(link::THREAD_ANSWERS));

    assert!(crate::peers::DIAL_CAPABILITIES.contains(&link::THREAD_ANSWERS));
    assert!(!workflow::agent_may("thread_answers"));
    assert!(!workflow::agent_may("set_answer_acks"));

    // Legacy client struct without `unacked` or `replyTo` ignores the additive fields.
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct LegacyItem {
        id: String,
        text: String,
        #[serde(default)]
        reply: bool,
    }
    let item: Item = serde_json::from_value(json!({
        "id": "a1",
        "threadId": "t1",
        "kind": "assistant",
        "text": "Hello",
        "state": "complete",
        "reply": true,
        "replyTo": "u1",
        "unacked": true
    }))?;
    assert_eq!(item.unacked, Some(true));
    assert_eq!(item.reply_to.as_deref(), Some("u1"));
    let serialized = serde_json::to_string(&item)?;
    let legacy: LegacyItem = serde_json::from_str(&serialized)?;
    assert_eq!(legacy.id, "a1");
    assert_eq!(legacy.text, "Hello");
    assert!(legacy.reply);

    Ok(())
}

#[tokio::test]
async fn mixed_version_peer_routing_forwards_to_capable_peer_and_falls_back_on_old_peer()
-> Result<()> {
    let (hub_root, new_peer_root, old_peer_root) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let hub = core_with(hub_root.path(), Arc::new(Origins::default()))?;
    let new_peer = core_with(new_peer_root.path(), Arc::new(Origins::default()))?;
    let old_peer = core_with(old_peer_root.path(), Arc::new(Origins::default()))?;
    let hub_host = hub.state.store.lock().host.clone();
    let new_host = new_peer.state.store.lock().host.clone();
    let old_host = old_peer.state.store.lock().host.clone();

    let new_tid = Uuid::new_v4().to_string();
    {
        let mut store = new_peer.state.store.lock();
        store.create(&new_tid, "New peer thread", workspace("/work/new"))?;
        insert_raw_item(
            &store,
            &new_tid,
            "u1",
            1,
            json!({"id":"u1","threadId":new_tid,"kind":"user","text":"New Q","state":"complete"}),
        )?;
        insert_raw_item(
            &store,
            &new_tid,
            "a1",
            2,
            json!({"id":"a1","threadId":new_tid,"kind":"assistant","text":"New A","state":"complete","reply":true,"unacked":true}),
        )?;
    }

    let old_tid = Uuid::new_v4().to_string();
    {
        let mut store = old_peer.state.store.lock();
        store.create(&old_tid, "Old peer thread", workspace("/work/old"))?;
        insert_raw_item(
            &store,
            &old_tid,
            "u-old",
            1,
            json!({"id":"u-old","threadId":old_tid,"kind":"user","text":"Old Q","state":"complete"}),
        )?;
        insert_raw_item(
            &store,
            &old_tid,
            "a-old",
            2,
            json!({"id":"a-old","threadId":old_tid,"kind":"assistant","text":"Old A","state":"complete","reply":true}),
        )?;
    }

    struct Bridge {
        to: Core,
        from: String,
        caps: Vec<&'static str>,
        reject_new_ops: bool,
        online: std::sync::atomic::AtomicBool,
    }
    impl Session for Bridge {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async move {
                if !self.online.load(std::sync::atomic::Ordering::SeqCst) {
                    anyhow::bail!("{}peer is offline", link::LINK_ERROR);
                }
                if self.reject_new_ops
                    && let Request::Workflow { ref operation, .. } = request
                    && matches!(operation.as_str(), "thread_answers" | "set_answer_acks")
                {
                    anyhow::bail!("Unknown River Pilot operation: {operation}");
                }
                handle(&self.to, Actor::Peer(self.from.clone()), request).await
            })
        }
        fn connected(&self) -> bool {
            self.online.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn state(&self) -> Value {
            json!({
                "state": if self.connected() { "connected" } else { "offline" },
                "daemon": { "capabilities": self.caps },
            })
        }
    }

    let new_bridge = Arc::new(Bridge {
        to: new_peer.clone(),
        from: hub_host.clone(),
        caps: vec![link::THREAD_ANSWERS],
        reject_new_ops: false,
        online: std::sync::atomic::AtomicBool::new(true),
    });
    let old_bridge = Arc::new(Bridge {
        to: old_peer.clone(),
        from: hub_host,
        caps: vec![],
        reject_new_ops: true,
        online: std::sync::atomic::AtomicBool::new(true),
    });

    hub.state.peers.register(Arc::new(Peer::new(
        new_host.clone(),
        "new-peer".into(),
        new_bridge.clone(),
    )))?;
    hub.state.peers.register(Arc::new(Peer::new(
        old_host.clone(),
        "old-peer".into(),
        old_bridge.clone(),
    )))?;

    // Replicate only thread metadata onto the read-through hub (NO local items copied for `old_tid`).
    let snap_new = handle(&new_peer, Actor::Peer(String::new()), Request::Snapshot).await?;
    crate::replica::apply_snapshot_to(&mut hub.state.store.lock(), &new_host, &snap_new)?;
    let snap_old = handle(&old_peer, Actor::Peer(String::new()), Request::Snapshot).await?;
    crate::replica::apply_snapshot_to(&mut hub.state.store.lock(), &old_host, &snap_old)?;
    {
        let hub_store = hub.state.store.lock();
        hub_store
            .conn
            .execute("DELETE FROM items WHERE thread_id=?1", [&old_tid])?;
        hub_store.conn.execute(
            "INSERT OR REPLACE INTO replica_through(host) VALUES(?1)",
            [&old_host],
        )?;
    }

    // 1. Capable peer: reads and writes route to `new_peer` and persist on `new_peer`.
    let new_reply: ThreadAnswersReply = serde_json::from_value(
        handle(
            &hub,
            Actor::User,
            Request::Workflow {
                thread_id: new_tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({})),
            },
        )
        .await?,
    )?;
    assert_eq!(new_reply.unacked_count, 1);

    let ack_reply = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: new_tid.clone(),
            operation: "set_answer_acks".into(),
            input: Some(json!({"updates": [{"id": "a1", "acked": true}]})),
        },
    )
    .await?;
    assert_eq!(ack_reply["updated"].as_array().map(Vec::len), Some(1));
    assert_eq!(ack_reply["unackedCount"], 0);
    assert_eq!(
        new_peer
            .state
            .store
            .lock()
            .thread_answers(&new_tid, 50, None)?
            .unacked_count,
        0
    );

    // 1b. Disconnecting the capable owner must fail set_answer_acks with a retryable
    //     offline error (NEVER `unsupported` / `unsupportedAll` local-only fallback),
    //     and reconnecting must persist writes cleanly on the owner.
    new_bridge
        .online
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let offline_single = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: new_tid.clone(),
            operation: "set_answer_acks".into(),
            input: Some(json!({"updates": [{"id": "a1", "acked": false}]})),
        },
    )
    .await?;
    assert_eq!(offline_single["updated"], json!([]));
    assert_eq!(offline_single["unsupported"], json!([]));
    assert_eq!(offline_single["unsupportedAll"], json!(false));
    assert!(
        offline_single["failed"][0]["error"]
            .as_str()
            .is_some_and(|e| e.contains("offline")),
        "expected offline failure on single ack, got: {offline_single}"
    );

    let offline_all = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: new_tid.clone(),
            operation: "set_answer_acks".into(),
            input: Some(json!({"updates": [], "ackAll": true})),
        },
    )
    .await?;
    assert_eq!(offline_all["updated"], json!([]));
    assert_eq!(offline_all["unsupported"], json!([]));
    assert_eq!(offline_all["unsupportedAll"], json!(false));
    assert!(
        offline_all["failed"][0]["error"]
            .as_str()
            .is_some_and(|e| e.contains("offline")),
        "expected offline failure on ackAll, got: {offline_all}"
    );

    new_bridge
        .online
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let reconnected_write = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: new_tid.clone(),
            operation: "set_answer_acks".into(),
            input: Some(json!({"updates": [{"id": "a1", "acked": false}]})),
        },
    )
    .await?;
    assert_eq!(
        reconnected_write["updated"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(reconnected_write["failed"], json!([]));
    assert_eq!(reconnected_write["unackedCount"], 1);
    assert_eq!(
        new_peer
            .state
            .store
            .lock()
            .thread_answers(&new_tid, 50, None)?
            .unacked_count,
        1
    );

    // 2. Online legacy peer lacking `thread_answers` with EMPTY hub replica:
    //    hub projects answers from bounded legacy `TranscriptPage` RPCs (never returns an empty local fallback).
    let old_reply: ThreadAnswersReply = serde_json::from_value(
        handle(
            &hub,
            Actor::User,
            Request::Workflow {
                thread_id: old_tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({})),
            },
        )
        .await?,
    )?;
    assert_eq!(old_reply.entries.len(), 1);
    assert_eq!(old_reply.entries[0].id, "a-old");
    assert_eq!(old_reply.entries[0].question.as_deref(), Some("Old Q"));
    assert!(
        !old_reply.counts_partial,
        "small legacy thread fitting within page 1 has complete counts"
    );

    // 3. Offline read-through peer with incomplete/empty hub replica returns a LINK_ERROR offline failure
    //    instead of silently serving an empty local replica.
    old_bridge
        .online
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let offline_err = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: old_tid.clone(),
            operation: "thread_answers".into(),
            input: Some(json!({})),
        },
    )
    .await
    .expect_err("offline read-through peer must fail instead of returning empty replica");
    assert!(
        format!("{offline_err:#}").contains("offline"),
        "expected offline error, got: {offline_err:#}"
    );
    old_bridge
        .online
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let old_write = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: old_tid.clone(),
            operation: "set_answer_acks".into(),
            input: Some(json!({"updates": [{"id": "a-old", "acked": false}]})),
        },
    )
    .await?;
    assert_eq!(old_write["unsupported"], json!(["a-old"]));
    assert_eq!(old_write["failed"], json!([]));

    // 3. Local Store::set_answer_acks refuses to mutate a non-owned replica row.
    let err = hub
        .state
        .store
        .lock()
        .set_answer_acks(
            &old_tid,
            &[AnswerAckUpdate {
                id: "a-old".into(),
                acked: false,
            }],
            false,
        )
        .expect_err("hub must never mutate a non-owned replica thread directly");
    assert!(err.to_string().contains("belongs to host"));

    // 4. Multi-page legacy peer (120 answers) marks `counts_partial = true` so page-local
    //    totals are never treated as authoritative thread-wide counts.
    let big_old_tid = Uuid::new_v4().to_string();
    {
        let mut store = old_peer.state.store.lock();
        store.create(
            &big_old_tid,
            "Big legacy thread",
            workspace("/work/old-big"),
        )?;
        for i in 1..=120i64 {
            let aid = format!("old-a-{i}");
            insert_raw_item(
                &store,
                &big_old_tid,
                &aid,
                i,
                json!({
                    "id": aid,
                    "threadId": big_old_tid,
                    "kind": "assistant",
                    "text": format!("Legacy answer {i}"),
                    "state": "complete",
                    "reply": true,
                    "unacked": true
                }),
            )?;
        }
    }
    let snap_big = handle(&old_peer, Actor::Peer(String::new()), Request::Snapshot).await?;
    crate::replica::apply_snapshot_to(&mut hub.state.store.lock(), &old_host, &snap_big)?;
    hub.state
        .store
        .lock()
        .conn
        .execute("DELETE FROM items WHERE thread_id=?1", [&big_old_tid])?;

    let legacy_p1: ThreadAnswersReply = serde_json::from_value(
        handle(
            &hub,
            Actor::User,
            Request::Workflow {
                thread_id: big_old_tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 50})),
            },
        )
        .await?,
    )?;
    assert_eq!(legacy_p1.entries.len(), 50);
    assert_eq!(legacy_p1.total_answers, 50);
    assert_eq!(legacy_p1.unacked_count, 50);
    assert!(legacy_p1.has_more);
    assert!(legacy_p1.counts_partial);

    let legacy_p2: ThreadAnswersReply = serde_json::from_value(
        handle(
            &hub,
            Actor::User,
            Request::Workflow {
                thread_id: big_old_tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 50, "beforeSeq": legacy_p1.next_before_seq})),
            },
        )
        .await?,
    )?;
    assert_eq!(legacy_p2.entries.len(), 50);
    assert_eq!(legacy_p2.total_answers, 50);
    assert_eq!(legacy_p2.unacked_count, 50);
    assert!(legacy_p2.counts_partial);

    Ok(())
}

#[tokio::test]
async fn streaming_updates_do_not_trigger_full_rescan_and_stale_read_never_scans_items()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with(root.path(), Arc::new(Origins::default()))?;
    let tid = Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(&tid, "Streaming test", workspace("/tmp/ws"))?;
        let payload = "y".repeat(2048);
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<8000)
             INSERT INTO items(thread_id,id,body,seq)
             SELECT ?1,'tool-'||x,json_object('id','tool-'||x,'threadId',?1,'kind','tool','state','complete','tool',json_object('output',?2)),x
             FROM n",
            rusqlite::params![tid, payload],
        )?;
        insert_raw_item(
            &store,
            &tid,
            "a-1",
            9_000,
            json!({"id":"a-1","threadId":tid,"kind":"assistant","text":"Done","state":"complete","reply":true,"unacked":true}),
        )?;
        insert_raw_item(
            &store,
            &tid,
            "stream-1",
            9_001,
            json!({"id":"stream-1","threadId":tid,"kind":"assistant","text":"Start","state":"running"}),
        )?;
    }

    assert_eq!(crate::thread_answers::catch_up(&core, &tid)?, 1);
    let head_before = crate::log::head(&core.state.reader.lock().conn)?.0;

    // Emit a running -> running streaming delta (suppressed in `log`, increments `items_changes`).
    core.state.store.lock().conn.execute(
        "UPDATE items SET body=json_set(body,'$.text','Start + delta') WHERE thread_id=?1 AND id='stream-1'",
        [&tid],
    )?;
    let head_after = crate::log::head(&core.state.reader.lock().conn)?.0;
    assert_eq!(
        head_before, head_after,
        "running -> running update must stay suppressed in change log"
    );
    assert!(
        crate::thread_answers::is_index_current(&core.state.reader.lock().conn, &tid)?,
        "streaming update must NOT mark projection stale or trigger FullRescan"
    );
    assert_eq!(crate::thread_answers::catch_up(&core, &tid)?, 0);

    // Even if a concurrent write lands before a direct reader call (without catch_up),
    // Store::thread_answers reads ONLY the indexed projection and never scans `items`.
    {
        let store = core.state.store.lock();
        insert_raw_item(
            &store,
            &tid,
            "a-2",
            9_002,
            json!({"id":"a-2","threadId":tid,"kind":"assistant","text":"Concurrent","state":"complete","reply":true,"unacked":true}),
        )?;
    }
    let stale_read = core.state.reader.lock().thread_answers(&tid, 10, None)?;
    assert_eq!(
        stale_read.entries.len(),
        1,
        "direct reader reads strictly from the indexed projection without scanning items"
    );
    {
        let reader = core.state.reader.lock();
        let mut probe = reader.conn.prepare(
            "SELECT item_id FROM thread_answers_items INDEXED BY thread_answers_items_seq WHERE thread_id=?1 ORDER BY seq DESC LIMIT 10",
        )?;
        let _: Vec<String> = probe
            .query_map([&tid], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(probe.get_status(rusqlite::StatementStatus::FullscanStep), 0);
        assert!(probe.get_status(rusqlite::StatementStatus::VmStep) < 200);
    }

    // The workflow `read` path retries off-lock catch_up and sees `a-2` via incremental delta.
    let fresh_read: ThreadAnswersReply = serde_json::from_value(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 10})),
            },
        )
        .await?,
    )?;
    assert_eq!(fresh_read.total_answers, 2);
    assert_eq!(fresh_read.entries[0].id, "a-2");

    Ok(())
}

#[tokio::test]
async fn cold_backfill_on_one_thread_does_not_block_unrelated_warm_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with(root.path(), Arc::new(Origins::default()))?;
    let cold_tid = Uuid::new_v4().to_string();
    let warm_tid = Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(&cold_tid, "Cold huge thread", workspace("/tmp/ws-cold"))?;
        store.create(&warm_tid, "Warm thread", workspace("/tmp/ws-warm"))?;
        // 2,560 answers => 40 write chunks * 5ms CHUNK_PAUSE >= ~200ms backfill duration.
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<2560)
             INSERT INTO items(thread_id,id,body,seq)
             SELECT ?1,'cold-a-'||x,json_object('id','cold-a-'||x,'threadId',?1,'kind','assistant','text','Cold '||x,'state','complete','reply',json('true'),'unacked',json('true')),x
             FROM n",
            [&cold_tid],
        )?;
        insert_raw_item(
            &store,
            &warm_tid,
            "warm-a-1",
            1,
            json!({"id":"warm-a-1","threadId":warm_tid,"kind":"assistant","text":"Warm reply","state":"complete","reply":true,"unacked":true}),
        )?;
    }

    // Warm `warm_tid` before holding indexing locks.
    assert_eq!(crate::thread_answers::catch_up(&core, &warm_tid)?, 1);

    // Deterministically prove isolation with zero wall-clock flake by holding
    // `cold_tid`'s and `warm_tid`'s per-thread index locks on dedicated OS threads.
    let hold_lock = |lock: Arc<parking_lot::Mutex<()>>| {
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _guard = lock.lock();
            let _ = locked_tx.send(());
            let _ = release_rx.recv();
        });
        locked_rx.recv().expect("holder acquired lock");
        (release_tx, handle)
    };

    let (release_cold, cold_holder) = hold_lock(crate::thread_answers::thread_index_lock(
        &core.state.host,
        &cold_tid,
    ));
    let (release_warm, warm_holder) = hold_lock(crate::thread_answers::thread_index_lock(
        &core.state.host,
        &warm_tid,
    ));

    // 1. With BOTH locks held, `warm_tid`'s pre-lock currency fast path completes immediately.
    let warm_reply: ThreadAnswersReply = serde_json::from_value(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: warm_tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 10})),
            },
        )
        .await?,
    )?;
    assert_eq!(warm_reply.entries.len(), 1);
    assert_eq!(warm_reply.entries[0].id, "warm-a-1");

    // 2. Release `warm_tid`'s lock while still holding `cold_tid`'s lock, append a
    //    new answer on `warm_tid`, and verify incremental catch-up on `warm_tid`
    //    completes without waiting on `cold_tid`'s lock.
    let _ = release_warm.send(());
    warm_holder.join().expect("warm lock holder joined");
    {
        let store = core.state.store.lock();
        insert_raw_item(
            &store,
            &warm_tid,
            "warm-a-2",
            2,
            json!({"id":"warm-a-2","threadId":warm_tid,"kind":"assistant","text":"Warm reply 2","state":"complete","reply":true,"unacked":true}),
        )?;
    }
    let warm_after: ThreadAnswersReply = serde_json::from_value(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: warm_tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 10})),
            },
        )
        .await?,
    )?;
    assert_eq!(warm_after.entries.len(), 2);
    assert_eq!(warm_after.entries[0].id, "warm-a-2");

    // 3. Releasing `cold_tid`'s lock lets its own backfill finish cleanly.
    let _ = release_cold.send(());
    cold_holder.join().expect("cold lock holder joined");
    let cold_written = crate::thread_answers::catch_up(&core, &cold_tid)?;
    assert_eq!(cold_written, 2560);

    // 4. Verify explicit `answerTo` lookup resolves answers with non-synthetic IDs.
    {
        let store = core.state.store.lock();
        insert_raw_item(
            &store,
            &warm_tid,
            "q-explicit",
            10,
            json!({
                "id": "q-explicit",
                "threadId": warm_tid,
                "kind": "question",
                "text": "Pick rollout window?",
                "state": "resolved",
                "request": { "id": "q-explicit", "questions": [{"id": "q1", "question": "Pick rollout window?"}] }
            }),
        )?;
        insert_raw_item(
            &store,
            &warm_tid,
            "answer-explicit",
            11,
            json!({
                "id": "answer-explicit",
                "threadId": warm_tid,
                "kind": "user",
                "text": "Ship Tuesday morning",
                "state": "complete",
                "answerTo": "q-explicit"
            }),
        )?;
    }
    let q_reply: ThreadAnswersReply = serde_json::from_value(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: warm_tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 10})),
            },
        )
        .await?,
    )?;
    let q_entry = q_reply
        .entries
        .iter()
        .find(|e| e.id == "q-explicit")
        .expect("resolved question entry present");
    assert_eq!(q_entry.answer.as_deref(), Some("Ship Tuesday morning"));

    // 5. Fully pruned empty `log` with a watermark behind `log::head` forces a full
    //    rescan instead of treating the stale projection as current.
    {
        let store = core.state.store.lock();
        insert_raw_item(
            &store,
            &warm_tid,
            "warm-a-pruned",
            20,
            json!({"id":"warm-a-pruned","threadId":warm_tid,"kind":"assistant","text":"Landed before full log prune","state":"complete","reply":true,"unacked":true}),
        )?;
        // Empty `log` completely while keeping `sqlite_sequence` ahead of `thread_answers_through.through`.
        store.conn.execute("DELETE FROM log", [])?;
    }
    assert!(
        !crate::thread_answers::is_index_current(&core.state.reader.lock().conn, &warm_tid)?,
        "fully pruned log behind sqlite_sequence head must mark projection stale"
    );
    let after_prune: ThreadAnswersReply = serde_json::from_value(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: warm_tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 10})),
            },
        )
        .await?,
    )?;
    assert_eq!(after_prune.entries[0].id, "warm-a-pruned");

    // 6. Skipped resolved question card (no inline answer or skipReason) followed by
    //    8,000 tool rows resolves via O(1) projection lookup without scanning `items`.
    {
        let store = core.state.store.lock();
        insert_raw_item(
            &store,
            &warm_tid,
            "q-skipped",
            25,
            json!({
                "id": "q-skipped",
                "threadId": warm_tid,
                "kind": "question",
                "text": "Optional check?",
                "state": "resolved",
                "request": { "id": "q-skipped", "questions": [{"id": "qs1", "question": "Optional check?"}] }
            }),
        )?;
        let payload = "z".repeat(2048);
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<8000)
             INSERT INTO items(thread_id,id,body,seq)
             SELECT ?1,'post-q-tool-'||x,json_object('id','post-q-tool-'||x,'threadId',?1,'kind','tool','state','complete','tool',json_object('output',?2)),100+x
             FROM n",
            rusqlite::params![warm_tid, payload],
        )?;
    }
    let skipped_reply: ThreadAnswersReply = serde_json::from_value(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: warm_tid.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 10})),
            },
        )
        .await?,
    )?;
    let skipped_entry = skipped_reply
        .entries
        .iter()
        .find(|e| e.id == "q-skipped")
        .expect("skipped question present");
    assert_eq!(skipped_entry.answer, None);
    {
        use rusqlite::OptionalExtension;
        let reader = core.state.reader.lock();
        let mut probe = reader.conn.prepare(
            "SELECT item_id FROM thread_answers_items INDEXED BY thread_answers_items_paired
             WHERE thread_id=?1 AND paired_user_id=?2 AND kind='question_answer'
             ORDER BY seq ASC LIMIT 1",
        )?;
        let found: Option<String> = probe
            .query_row(rusqlite::params![&warm_tid, "q-skipped"], |r| r.get(0))
            .optional()?;
        assert_eq!(found, None);
        assert_eq!(probe.get_status(rusqlite::StatementStatus::FullscanStep), 0);
        assert!(probe.get_status(rusqlite::StatementStatus::VmStep) < 100);
    }

    Ok(())
}

#[tokio::test]
async fn thread_deletion_and_purge_clear_answers_projection() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with(root.path(), Arc::new(Origins::default()))?;
    let t1 = Uuid::new_v4().to_string();
    let t2 = Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(&t1, "Reimported thread", workspace("/tmp/ws-1"))?;
        insert_raw_item(
            &store,
            &t1,
            "a-old-1",
            1,
            json!({"id":"a-old-1","threadId":t1,"kind":"assistant","text":"Old 1","state":"complete","reply":true,"unacked":true}),
        )?;
        insert_raw_item(
            &store,
            &t1,
            "a-old-2",
            2,
            json!({"id":"a-old-2","threadId":t1,"kind":"assistant","text":"Old 2","state":"complete","reply":true,"unacked":true}),
        )?;

        store.create(&t2, "Purged thread", workspace("/tmp/ws-2"))?;
        insert_raw_item(
            &store,
            &t2,
            "p-1",
            1,
            json!({"id":"p-1","threadId":t2,"kind":"assistant","text":"Purge 1","state":"complete","reply":true,"unacked":true}),
        )?;
        insert_raw_item(
            &store,
            &t2,
            "p-2",
            2,
            json!({"id":"p-2","threadId":t2,"kind":"assistant","text":"Purge 2","state":"complete","reply":true,"unacked":true}),
        )?;
    }

    assert_eq!(crate::thread_answers::catch_up(&core, &t1)?, 2);
    assert_eq!(crate::thread_answers::catch_up(&core, &t2)?, 2);

    let counts = |tid: &str| -> Result<(i64, i64)> {
        let reader = core.state.reader.lock();
        let items: i64 = reader.conn.query_row(
            "SELECT count(*) FROM thread_answers_items WHERE thread_id=?1",
            [tid],
            |r| r.get(0),
        )?;
        let through: i64 = reader.conn.query_row(
            "SELECT count(*) FROM thread_answers_through WHERE thread_id=?1",
            [tid],
            |r| r.get(0),
        )?;
        Ok((items, through))
    };
    assert_eq!(counts(&t1)?, (2, 1));
    assert_eq!(counts(&t2)?, (2, 1));

    // 1. `delete_thread_rows` (used by re-import and replica eviction) removes both projection tables,
    //    so a thread re-created under the same ID never inherits stale rows or ghost badge counts.
    {
        let mut store = core.state.store.lock();
        crate::records::delete_thread_rows(&store.conn, &t1)?;
        assert_eq!(
            store.conn.query_row(
                "SELECT (SELECT count(*) FROM thread_answers_items WHERE thread_id=?1)
                    + (SELECT count(*) FROM thread_answers_through WHERE thread_id=?1)",
                [&t1],
                |r| r.get::<_, i64>(0),
            )?,
            0,
            "delete_thread_rows must clear thread_answers_items and thread_answers_through"
        );
        store.create(&t1, "Reimported thread v2", workspace("/tmp/ws-1"))?;
        insert_raw_item(
            &store,
            &t1,
            "a-new-1",
            1,
            json!({"id":"a-new-1","threadId":t1,"kind":"assistant","text":"Fresh","state":"complete","reply":true,"unacked":true}),
        )?;
    }
    let reimported: ThreadAnswersReply = serde_json::from_value(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: t1.clone(),
                operation: "thread_answers".into(),
                input: Some(json!({"limit": 10})),
            },
        )
        .await?,
    )?;
    assert_eq!(reimported.total_answers, 1);
    assert_eq!(reimported.unacked_count, 1);
    assert_eq!(reimported.entries.len(), 1);
    assert_eq!(reimported.entries[0].id, "a-new-1");
    assert_eq!(counts(&t1)?, (1, 1));

    // 2. User-facing thread deletion + `purge::purge` removes both projection tables too.
    core.state.store.lock().delete_thread(&t2)?;
    assert!(crate::purge::purge(&core, &t2, usize::MAX)?);
    assert_eq!(
        counts(&t2)?,
        (0, 0),
        "purge::purge must clear thread_answers_items and thread_answers_through"
    );

    Ok(())
}
