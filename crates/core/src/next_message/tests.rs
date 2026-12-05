use super::*;
use crate::{model::Workspace, store::Store};
use serde_json::Value;
use tempfile::TempDir;

const CHAT: &str = "f7fb5d90-e675-46fd-89e8-fdd7942bb5e7";

fn running_fixture(prompt: &str, attachments: Vec<Attachment>) -> Result<(TempDir, Store, String)> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = CHAT;
    store.create(
        id,
        "preview",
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
    store.patch(
        json!({"id":id,"instructions":"Solo diseño, sin implementar.","model":"gpt-main"}),
    )?;
    let (input, _) = store.enqueue_sent(id, prompt.into(), vec![], attachments, None, None)?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":input.id,"role":"user","content":[]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":"tool-log","threadId":id,"kind":"tool","state":"complete","text":"private-tool-marker"}}))?;
    Ok((root, store, input.id))
}

fn finish(store: &mut Store, input: &str, reply: &str) -> Result<i64> {
    finish_as(store, input, "final", reply)
}

fn finish_as(store: &mut Store, input: &str, reply_id: &str, reply: &str) -> Result<i64> {
    let id = CHAT;
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":reply_id,"threadId":id,"kind":"assistant","state":"complete","text":reply}}))?;
    store.event(
        &json!({"kind":"reply","threadId":id,"inputId":input,"itemId":reply_id,"human":true}),
    )?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(store.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id=?2",
        params![id, reply_id],
        |r| r.get(0),
    )?)
}

fn fixture() -> Result<(TempDir, Store, i64)> {
    let (root, mut store, input) = running_fixture("¿Qué falta verificar?", vec![])?;
    let seq = finish(&mut store, &input, "No he comprobado la rama principal.")?;
    Ok((root, store, seq))
}

fn screenshot() -> Attachment {
    Attachment {
        path: "/private-local-dir/attachments/private-image.png".into(),
        name: "private-display-name.png".into(),
        media_type: "image/png".into(),
    }
}

#[test]
fn an_image_only_turn_can_use_its_reply() -> Result<()> {
    let (_root, mut store, input) = running_fixture("", vec![screenshot()])?;
    let seq = finish(&mut store, &input, "The resized image is ready.")?;
    let candidate = exchange(&store.conn, &store.host, CHAT, seq)?.unwrap();
    assert!(candidate.request_has_images);
    assert!(candidate.request.is_empty());
    Ok(())
}

#[test]
fn non_image_and_mixed_attachments_are_scrubbed_and_stay_eligible() -> Result<()> {
    let image = Attachment {
        path: "/private-local-dir/attachments/report.png".into(),
        name: "report".into(),
        media_type: "image/png".into(),
    };
    let document = Attachment {
        path: "/private-local-dir/docs/report.pdf".into(),
        name: "report.pdf".into(),
        media_type: "application/pdf".into(),
    };
    let notes = Attachment {
        path: "/private-local-dir/docs/report.png.txt".into(),
        name: "report.png.txt".into(),
        media_type: "text/plain".into(),
    };
    let (_root, mut store, input) = running_fixture(
        "Review [report](</private-local-dir/attachments/report.png>), [report.pdf](</private-local-dir/docs/report.pdf>), and [report.png.txt](</private-local-dir/docs/report.png.txt>).",
        vec![image, document, notes],
    )?;
    let seq = finish(
        &mut store,
        &input,
        "Reviewed /private-local-dir/docs/report.png.txt, report.pdf, report.png, and report.",
    )?;
    let candidate = exchange(&store.conn, &store.host, CHAT, seq)?.unwrap();
    assert!(candidate.request_has_images);
    assert!(candidate.request_has_attachments);
    assert_eq!(
        candidate.request,
        "Review [image], [attachment], and [attachment]."
    );
    assert_eq!(
        candidate.reply,
        "Reviewed [attachment], [attachment], [image], and [image]."
    );
    let serialized = candidate.input();
    assert!(!serialized.contains("private-local-dir"));
    assert!(!serialized.contains("report"));
    let state: Value = serde_json::from_str(&serialized)?;
    assert_eq!(state["state"]["requestHasImages"], true);
    assert_eq!(state["state"]["requestHasAttachments"], true);
    Ok(())
}

#[test]
fn attachment_references_preserve_prose_and_unrelated_links() {
    let image = Attachment {
        name: "foto".into(),
        ..screenshot()
    };
    let scrubber = AttachmentScrubber::new(&[image]).unwrap();
    let mut text = "fotografía [unrelated](./other.png) [a chip](/other-host/private-image.png) foto data:image/png;base64,c2VjcmV0".to_owned();
    scrubber.scrub(&mut text);
    assert_eq!(
        text,
        "fotografía [unrelated](./other.png) [image] [image] [image]"
    );
}

#[test]
fn failed_pr_checks_still_allow_suggestions_while_other_open_tasks_block() -> Result<()> {
    let (_root, mut store, input) = running_fixture("Check why CI failed.", vec![])?;
    store.save_pr(
        CHAT,
        json!({
            "id": "pr-41",
            "url": "https://github.com/acme/repo/pull/41",
            "number": 41,
            "state": "OPEN",
            "isDraft": false,
            "checks": "failed"
        }),
    )?;
    let seq = finish(
        &mut store,
        &input,
        "Want me to rerun the failed jobs and watch until green?",
    )?;
    assert_eq!(
        store
            .thread(CHAT)?
            .nudge
            .as_ref()
            .map(|nudge| nudge.task.as_str()),
        Some("PR #41: checks failed")
    );
    assert!(exchange(&store.conn, &store.host, CHAT, seq)?.is_some());

    // A second attached failed PR still stays eligible.
    store.save_pr(
        CHAT,
        json!({
            "id": "pr-42",
            "url": "https://github.com/acme/repo/pull/42",
            "number": 42,
            "state": "OPEN",
            "isDraft": false,
            "checks": "failed"
        }),
    )?;
    store.refresh_open_task(CHAT)?;
    assert_eq!(
        store
            .thread(CHAT)?
            .nudge
            .as_ref()
            .map(|nudge| nudge.task.as_str()),
        Some("PR #41: checks failed / PR #42: checks failed")
    );
    assert!(exchange(&store.conn, &store.host, CHAT, seq)?.is_some());

    // A PR driven via this thread with failed checks is eligible; pending checks still block.
    const PARENT: &str = "11111111-1111-4111-8111-111111111111";
    store.create(
        PARENT,
        "parent",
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
    store.conn.execute_batch("SAVEPOINT via_pr")?;
    store.conn.execute("DELETE FROM prs", [])?;
    store.conn.execute(
        "UPDATE threads SET body=json_remove(body,'$.nudge') WHERE id=?1",
        [CHAT],
    )?;
    store.conn.execute(
        "INSERT INTO prs VALUES('via-failed',?1,json_object('number',99,'state','OPEN','isDraft',json('false'),'checks','failed','via',?2))",
        params![PARENT, CHAT],
    )?;
    assert!(exchange(&store.conn, &store.host, CHAT, seq)?.is_some());
    store.conn.execute(
        "UPDATE prs SET body=json_set(body,'$.checks','pending') WHERE id='via-failed'",
        [],
    )?;
    assert!(exchange(&store.conn, &store.host, CHAT, seq)?.is_none());
    store
        .conn
        .execute_batch("ROLLBACK TO via_pr; RELEASE via_pr")?;

    // Pending checks or any non-failed-PR nudge signal must keep blocking suggestions.
    for edit in [
        format!(
            "INSERT INTO prs VALUES('pending-pr','{CHAT}','{{\"number\":43,\"state\":\"OPEN\",\"checks\":\"pending\"}}')"
        ),
        format!(
            "UPDATE threads SET body=json_set(body,'$.nudge.task','PR #41: checks pending') WHERE id='{CHAT}'"
        ),
        format!(
            "UPDATE threads SET body=json_set(body,'$.nudge.task','PR #41: checks failed / PR #42: checks pending') WHERE id='{CHAT}'"
        ),
        format!(
            "UPDATE threads SET body=json_set(body,'$.nudge.task','worktree /tmp has an unfinished merge (1 conflicted files) / PR #41: checks failed') WHERE id='{CHAT}'"
        ),
        format!(
            "UPDATE threads SET body=json_set(body,'$.nudge.task','PR #41: checks failed / plan task \"fix\" in_progress') WHERE id='{CHAT}'"
        ),
        format!(
            "UPDATE threads SET body=json_set(body,'$.nudge.task','request from Parent (r1): check / PR #41: checks failed') WHERE id='{CHAT}'"
        ),
        format!("UPDATE threads SET body=json_set(body,'$.nudge.task','') WHERE id='{CHAT}'"),
    ] {
        store.conn.execute_batch("SAVEPOINT scenario")?;
        store.conn.execute(&edit, [])?;
        assert!(
            exchange(&store.conn, &store.host, CHAT, seq)?.is_none(),
            "{edit}"
        );
        store
            .conn
            .execute_batch("ROLLBACK TO scenario; RELEASE scenario")?;
    }
    Ok(())
}

#[test]
fn accepts_only_current_settled_typed_exchange() -> Result<()> {
    let (_root, store, seq) = fixture()?;
    let get = || exchange(&store.conn, &store.host, CHAT, seq);
    assert!(get()?.is_some());
    assert!(exchange(&store.conn, &store.host, CHAT, seq - 1)?.is_none());
    assert!(exchange(&store.conn, "replica", CHAT, seq)?.is_none());
    for edit in [
        "UPDATE requests SET body=json_remove(body,'$.typed')",
        "UPDATE requests SET body=json_set(body,'$.caller.kind','thread')",
        "UPDATE requests SET body=json_set(body,'$.outcome','stopped')",
        "UPDATE requests SET body=json_set(body,'$.inputId','other')",
        "UPDATE items SET body=json_set(body,'$.scheduled',1) WHERE json_extract(body,'$.kind')='user'",
        "UPDATE items SET body=json_set(body,'$.attachments',json('[{}]')) WHERE json_extract(body,'$.kind')='user'",
        "UPDATE threads SET body=json_set(body,'$.draft','restored')",
        "UPDATE threads SET body=json_set(body,'$.instructionsFile','AGENTS.md')",
        "UPDATE threads SET body=json_set(body,'$.activeTurn',json('true'))",
        "UPDATE threads SET body=json_set(body,'$.status','waiting')",
        "INSERT INTO queued_messages VALUES('next',(SELECT id FROM threads LIMIT 1),'{}')",
        "INSERT INTO artifacts VALUES('plan',(SELECT id FROM threads LIMIT 1),'{\"kind\":\"plan\",\"state\":\"active\",\"todos\":[{\"id\":\"t\",\"content\":\"work\",\"status\":\"in_progress\"}]}')",
        "INSERT INTO prs VALUES('pending-pr',(SELECT id FROM threads LIMIT 1),'{\"state\":\"OPEN\",\"checks\":\"pending\"}')",
        "INSERT INTO human_decisions VALUES('decision',(SELECT id FROM threads LIMIT 1),'{}')",
        "INSERT INTO items VALUES((SELECT id FROM threads LIMIT 1),'pending','{\"kind\":\"approval\",\"state\":\"pending\"}',0)",
        "INSERT INTO items VALUES((SELECT id FROM threads LIMIT 1),'question','{\"kind\":\"question\",\"state\":\"pending\"}',0)",
        "INSERT INTO items VALUES((SELECT id FROM threads LIMIT 1),'later','{\"kind\":\"peer\"}',999)",
        "INSERT INTO items VALUES((SELECT id FROM threads LIMIT 1),'later-tool-no-state','{\"kind\":\"tool\"}',999)",
        "INSERT INTO items VALUES((SELECT id FROM threads LIMIT 1),'later-no-kind','{\"state\":\"complete\"}',999)",
    ] {
        store.conn.execute_batch("SAVEPOINT scenario")?;
        store.conn.execute(edit, [])?;
        assert!(get()?.is_none(), "{edit}");
        store
            .conn
            .execute_batch("ROLLBACK TO scenario; RELEASE scenario")?;
    }
    Ok(())
}

// Pin the artifact's save between the composer input and delivery without relying
// on the fixture clock to advance. The plan itself uses the normal writer.
fn delivered_plan(store: &mut Store) -> Result<String> {
    let plan = store.create_plan(CHAT, json!({"name":"Migration","overview":"private-plan-summary","plan":"private-plan-body","todos":[{"id":"task","content":"private-task"}]}))?;
    let id = plan["id"].as_str().unwrap();
    store.conn.execute("UPDATE items SET body=json_set(body,'$.at','2026-03-01T00:00:00.000Z') WHERE thread_id=?1 AND json_extract(body,'$.kind')='user'", [CHAT])?;
    store.conn.execute("UPDATE items SET body=json_set(body,'$.at','2026-03-01T00:00:02.000Z') WHERE thread_id=?1 AND id='final'", [CHAT])?;
    store.conn.execute(
        "UPDATE artifacts SET body=json_set(body,'$.at','2026-03-01T00:00:01.000Z') WHERE id=?1",
        [id],
    )?;
    Ok(id.to_owned())
}

#[test]
fn an_unbuilt_plan_stays_reviewable_and_built_or_completed_plans_do_not_block() -> Result<()> {
    let (_root, mut store, seq) = fixture()?;
    let id = delivered_plan(&mut store)?;
    let current = || exchange(&store.conn, &store.host, CHAT, seq);
    let first = current()?.unwrap();
    assert_eq!(first.review_plans, vec![(id.clone(), 1)]);
    store.conn.execute(
        "UPDATE artifacts SET body=json_set(body,'$.revision',2) WHERE id=?1",
        [&id],
    )?;
    let revised = current()?.unwrap();
    assert_eq!(revised.review_plans, vec![(id.clone(), 2)]);
    assert!(first != revised);
    store.conn.execute(
        "UPDATE artifacts SET body=json_set(body,'$.at','2026-02-28T00:00:00.000Z')",
        [],
    )?;
    assert!(
        current()?.is_some_and(|followup| followup == revised),
        "a review reply need not edit the plan"
    );
    // Built or completed plans (with no in_progress tasks) and multiple plans keep suggestions
    // working; only an unbuilt plan sets hasUnbuiltPlan.
    for edit in [
        "UPDATE artifacts SET body=json_set(body,'$.builtRevision',1)",
        "UPDATE artifacts SET body=json_set(body,'$.buildRequest','started')",
        "UPDATE artifacts SET body=json_set(body,'$.todos[0].status','completed')",
    ] {
        store.conn.execute_batch("SAVEPOINT scenario")?;
        store.conn.execute(edit, [])?;
        let candidate = current()?.expect(edit);
        assert!(candidate.review_plans.is_empty(), "{edit}");
        store
            .conn
            .execute_batch("ROLLBACK TO scenario; RELEASE scenario")?;
    }
    // An in_progress plan task, an unbuilt plan missing/newer $.at, or an open decision/question still blocks suggestions.
    for edit in [
        "UPDATE artifacts SET body=json_remove(body,'$.at')",
        "UPDATE artifacts SET body=json_set(body,'$.at','2026-03-01T00:00:03.000Z')",
        "UPDATE artifacts SET body=json_set(body,'$.todos[0].status','in_progress')",
        "INSERT INTO human_decisions VALUES('decision',(SELECT id FROM threads LIMIT 1),'{}')",
        "INSERT INTO items VALUES((SELECT id FROM threads LIMIT 1),'question','{\"kind\":\"question\",\"state\":\"pending\"}',0)",
    ] {
        store.conn.execute_batch("SAVEPOINT scenario")?;
        store.conn.execute(edit, [])?;
        assert!(current()?.is_none(), "{edit}");
        store
            .conn
            .execute_batch("ROLLBACK TO scenario; RELEASE scenario")?;
    }
    // An open pr_approval board card does not block suggestions.
    store.conn.execute_batch("SAVEPOINT pr_approval_need")?;
    store.conn.execute(
        "INSERT INTO human_decisions VALUES('pr-need',(SELECT id FROM threads LIMIT 1),'{\"declaredKind\":\"pr_approval\"}')",
        [],
    )?;
    assert!(current()?.is_some());
    store
        .conn
        .execute_batch("ROLLBACK TO pr_approval_need; RELEASE pr_approval_need")?;
    // Multiple active unbuilt plans remain eligible and invalidate on revision change.
    store.conn.execute(
        "INSERT INTO artifacts SELECT 'other-plan',thread_id,body FROM artifacts",
        [],
    )?;
    let both = current()?.unwrap();
    assert_eq!(both.review_plans, vec![(id, 2), ("other-plan".into(), 2)]);
    Ok(())
}

const PLAN_REQUEST: &str = "Planifica la migración y explica cómo validarla.";
const REVISED_REPLY: &str =
    "Dejé abierta la decisión. El plan revisado añade una fase de validación.";

fn resumed_fixture(answer: Value) -> Result<(TempDir, Store, i64)> {
    let (root, mut store, input) = running_fixture(PLAN_REQUEST, vec![])?;
    let plan = store.create_plan(
        CHAT,
        json!({"name":"Migration","overview":"private-plan-summary","plan":"private-plan-body"}),
    )?;
    let decision = store.ask(CHAT, json!({"questions":[{"question":"private-question","options":["private-choice"],"context":"private-context"}]}))?;
    let question = decision[0]["questionId"].as_str().unwrap();
    store.event(&json!({"kind":"status","threadId":CHAT,"status":"idle"}))?;
    store.answer_question(
        CHAT,
        question,
        serde_json::from_value(json!({(question):answer}))?,
    )?;
    store.event(&json!({"kind":"status","threadId":CHAT,"status":"running","turn":true}))?;
    let (items, _) = store.take_answers(CHAT, &Default::default())?;
    let resumed = items[0]["id"].as_str().unwrap();
    assert_eq!(items[0]["answerTo"], question);
    assert_eq!(resumed, format!("answer-{question}"));
    store.update_plan(
        CHAT,
        json!({"id":plan["id"],"revision":1,"overview":"private-revision"}),
    )?;
    let seq = finish(&mut store, resumed, REVISED_REPLY)?;
    // Separate the millisecond timestamps deterministically, without changing
    // any of the request, answer, reply or plan identity fields the writers set.
    for (item, at) in [(&input[..], "00"), (resumed, "02"), ("final", "04")] {
        store.conn.execute(
            "UPDATE items SET body=json_set(body,'$.at',?2) WHERE id=?1",
            params![item, format!("2026-03-01T00:00:{at}.000Z")],
        )?;
    }
    store.conn.execute(
        "UPDATE artifacts SET body=json_set(body,'$.at','2026-03-01T00:00:03.000Z')",
        [],
    )?;
    Ok((root, store, seq))
}

#[test]
fn only_a_human_skip_followed_by_a_new_revision_enters_plan_review() -> Result<()> {
    let (_root, store, seq) = resumed_fixture(json!({"skipped":true}))?;
    let get = || exchange(&store.conn, &store.host, CHAT, seq);
    let candidate = get()?.unwrap();
    assert_eq!(candidate.review_plans.len(), 1);
    assert_eq!(candidate.review_plans[0].1, 2);
    assert_eq!(
        serde_json::from_str::<Value>(&candidate.input())?,
        json!({
            "history":[],"request":PLAN_REQUEST,"reply":REVISED_REPLY,"constraints":"Solo diseño, sin implementar.",
            "state":{"idle":true,"pendingWork":false,"unansweredDecisionCard":false,"hasUnbuiltPlan":true,"skippedDecision":true}
        })
    );
    for edit in [
        "UPDATE artifacts SET body=json_set(body,'$.kind','brief')",
        "UPDATE artifacts SET body=json_set(body,'$.at','2026-03-01T00:00:01.000Z')",
        "UPDATE artifacts SET body=json_set(body,'$.at','2026-03-01T00:00:02.000Z')",
        "UPDATE artifacts SET body=json_set(body,'$.revision',1)",
        "UPDATE artifacts SET body=json_set(body,'$.builtRevision',1)",
        "UPDATE items SET body=json_set(body,'$.request.skipReason','retired') WHERE json_extract(body,'$.kind')='question'",
        "UPDATE items SET body=json_set(body,'$.request.dismissed',json('true')) WHERE json_extract(body,'$.kind')='question'",
        "UPDATE items SET seq=0 WHERE json_extract(body,'$.kind')='question'",
        "UPDATE items SET body=json_set(body,'$.from','peer') WHERE json_extract(body,'$.answerTo') IS NOT NULL",
        "UPDATE items SET body=json_set(body,'$.message.from','peer') WHERE json_extract(body,'$.answerTo') IS NOT NULL",
        "UPDATE items SET body=json_set(body,'$.message.via','question') WHERE json_extract(body,'$.answerTo') IS NOT NULL",
        "UPDATE items SET body=json_remove(body,'$.answerTo') WHERE json_extract(body,'$.message.type')='answer'",
        "UPDATE items SET body=json_set(body,'$.request.id','unrelated') WHERE json_extract(body,'$.answerTo') IS NOT NULL",
        "UPDATE items SET body=json_remove(body,'$.request.question') WHERE json_extract(body,'$.answerTo') IS NOT NULL",
        "UPDATE human_decisions SET body=json_remove(body,'$.resolved')",
    ] {
        store.conn.execute_batch("SAVEPOINT scenario")?;
        store.conn.execute(edit, [])?;
        assert!(get()?.is_none(), "{edit}");
        store
            .conn
            .execute_batch("ROLLBACK TO scenario; RELEASE scenario")?;
    }
    // An empty batch, an unanswered non-skip, and inconsistent skip records stay rejected.
    let part = |answer: Value| json!({"id":"part","question":"private-question","answer":answer});
    let skipped = part(json!({"skipped":true,"selected":[],"text":""}));
    for parts in [
        json!([]),
        json!([part(json!({"skipped":false,"selected":[],"text":""}))]),
        json!([part(
            json!({"skipped":true,"selected":["private-choice"],"text":""})
        )]),
        json!([part(
            json!({"skipped":true,"selected":[],"text":"private-input"})
        )]),
    ] {
        store.conn.execute("UPDATE items SET body=json_set(body,'$.message.questions',json(?1),'$.request.questions',json(?1)) WHERE json_extract(body,'$.answerTo') IS NOT NULL", [parts.to_string()])?;
        assert!(get()?.is_none(), "{parts}");
    }
    // A mixed batch (one skipped, one answered) is eligible and preserves skippedDecision=true.
    let mixed = json!([
        skipped,
        part(json!({"selected":["private-choice"],"text":""}))
    ]);
    store.conn.execute("UPDATE items SET body=json_set(body,'$.message.questions',json(?1),'$.request.questions',json(?1)) WHERE json_extract(body,'$.answerTo') IS NOT NULL", [mixed.to_string()])?;
    let mixed_candidate = get()?.unwrap();
    assert!(mixed_candidate.skipped_decision);
    assert!(!mixed_candidate.input().contains("private-choice"));
    assert!(!mixed_candidate.input().contains("private-question"));
    Ok(())
}

#[test]
fn history_is_bounded_chronological_and_only_includes_visible_typed_pairs() -> Result<()> {
    let (_root, store, _) = fixture()?;
    let conn = &store.conn;
    for i in 1..=6 {
        let user = format!("u{i}");
        let assistant = format!("a{i}");
        conn.execute(
            "INSERT INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)",
            params![
                CHAT,
                user,
                json!({"kind":"user","message":{"type":"text"},"text":user}).to_string(),
                100 + i * 2
            ],
        )?;
        conn.execute("INSERT INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)", params![CHAT,assistant,json!({"kind":"assistant","state":"complete","reply":true,"display":"reply","text":assistant}).to_string(),101+i*2])?;
        conn.execute("INSERT INTO requests VALUES(?1,?2,?3)",params![user,CHAT,json!({"typed":true,"caller":{"kind":"user"},"state":"completed","outcome":"replied","inputId":user,"replyId":assistant,"completionReplyId":assistant}).to_string()])?;
    }
    let prior = || -> Result<Vec<(String, String)>> {
        Ok(conn
            .prepare(HISTORY_SQL)?
            .query_map(params![CHAT, "u6"], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    };
    assert_eq!(
        prior()?,
        (2..6)
            .map(|i| (format!("u{i}"), format!("a{i}")))
            .collect::<Vec<_>>()
    );
    for edit in [
        "UPDATE items SET body=json_set(body,'$.attachments',json('[{}]')) WHERE id='u5'",
        "UPDATE items SET body=json_set(body,'$.notification',1) WHERE id='a5'",
        "UPDATE items SET body=json_set(body,'$.text',printf('%0270000d',0)) WHERE id='a5'",
        "UPDATE items SET body=json_set(body,'$.display','background') WHERE id='a5'",
        "UPDATE requests SET body=json_set(body,'$.inputId','decision-answer') WHERE id='u5'",
        "UPDATE requests SET body=json_set(body,'$.caller.kind','thread') WHERE id='u5'",
        "UPDATE items SET seq=999 WHERE id='a5'",
    ] {
        conn.execute_batch("SAVEPOINT history")?;
        conn.execute(edit, [])?;
        assert_eq!(prior()?.len(), 3, "{edit}");
        conn.execute_batch("ROLLBACK TO history; RELEASE history")?;
    }
    // Each side of an earlier exchange is read up to 256 KiB (and excerpted
    // after); one byte more and the exchange is left out.
    for (reply, kept) in [(262_144, 4), (262_145, 3)] {
        conn.execute_batch("SAVEPOINT history")?;
        conn.execute(
            "UPDATE items SET body=json_set(body,'$.text',?1) WHERE id='a5'",
            ["r".repeat(reply)],
        )?;
        assert_eq!(prior()?.len(), kept, "{reply}");
        conn.execute_batch("ROLLBACK TO history; RELEASE history")?;
    }
    let steps = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {HISTORY_SQL}"))?
        .query_map(params![CHAT, "u6"], |r| r.get(3))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    assert!(
        steps.iter().any(|s| s.contains("requests_thread")),
        "{steps:?}"
    );
    assert!(
        steps
            .iter()
            .all(|s| !s.starts_with("SCAN ") || s == "SCAN recent"),
        "{steps:?}"
    );
    Ok(())
}

/// An earlier exchange longer than its bounds is sent as an excerpt, its
/// head and tail kept: `MAX_HISTORY_REQUEST_BYTES` of the request and
/// `MAX_HISTORY_REPLY_BYTES` of the reply.
#[test]
fn an_earlier_exchange_is_sent_as_a_bounded_excerpt() -> Result<()> {
    let (_root, mut store, first) =
        running_fixture(&format!("early-head{}early-tail", "q".repeat(5000)), vec![])?;
    finish_as(
        &mut store,
        &first,
        "early-reply",
        &format!("reply-head{}reply-tail", "r".repeat(9000)),
    )?;
    let (second, _) = store.enqueue_sent(CHAT, "Next.".into(), vec![], vec![], None, None)?;
    store.event(&json!({"kind":"modelItem","threadId":CHAT,"item":{"type":"message","id":second.id,"role":"user","content":[]}}))?;
    store.event(&json!({"kind":"status","threadId":CHAT,"status":"running","turn":true}))?;
    let seq = finish(&mut store, &second.id, "Done.")?;
    let candidate = exchange(&store.conn, &store.host, CHAT, seq)?.unwrap();
    let [earlier] = &candidate.history[..] else {
        panic!("{}", candidate.history.len());
    };
    assert!(earlier.request.len() <= MAX_HISTORY_REQUEST_BYTES);
    assert!(earlier.request.starts_with("early-head") && earlier.request.ends_with("early-tail"));
    assert!(earlier.reply.len() <= MAX_HISTORY_REPLY_BYTES);
    assert!(earlier.reply.starts_with("reply-head") && earlier.reply.ends_with("reply-tail"));
    Ok(())
}

#[test]
fn answering_a_decision_card_stays_eligible_without_leaking_card_text() -> Result<()> {
    let (_root, store, seq) = resumed_fixture(json!({"selected":["private-choice"],"text":""}))?;
    let candidate = exchange(&store.conn, &store.host, CHAT, seq)?.unwrap();
    assert!(!candidate.skipped_decision);
    assert_eq!(candidate.review_plans.len(), 1);
    assert_eq!(candidate.review_plans[0].1, 2);
    let serialized = candidate.input();
    assert!(!serialized.contains("private-choice"));
    assert!(!serialized.contains("private-question"));
    assert!(!serialized.contains("private-context"));
    assert!(!serialized.contains("private-plan-body"));
    let parsed: Value = serde_json::from_str(&serialized)?;
    assert_eq!(parsed["state"]["hasUnbuiltPlan"], true);
    assert!(parsed["state"].get("skippedDecision").is_none());

    // Free-text answers on non-plan threads are eligible too.
    let (_root2, mut store2, _) = running_fixture("Update the timeout.", vec![])?;
    let decision = store2.ask(
        CHAT,
        json!({"questions":[{"question":"private-timeout-q","options":["30s","60s"]}]}),
    )?;
    let question = decision[0]["questionId"].as_str().unwrap();
    store2.event(&json!({"kind":"status","threadId":CHAT,"status":"idle"}))?;
    store2.answer_question(
        CHAT,
        question,
        serde_json::from_value(json!({(question):{"selected":[],"text":"45s"}}))?,
    )?;
    store2.event(&json!({"kind":"status","threadId":CHAT,"status":"running","turn":true}))?;
    let (items, _) = store2.take_answers(CHAT, &Default::default())?;
    let resumed = items[0]["id"].as_str().unwrap();
    let seq2 = finish(&mut store2, resumed, "Updated the timeout to 45 seconds.")?;
    let candidate2 = exchange(&store2.conn, &store2.host, CHAT, seq2)?.unwrap();
    assert!(!candidate2.skipped_decision);
    assert!(candidate2.review_plans.is_empty());
    assert!(!candidate2.input().contains("private-timeout-q"));
    Ok(())
}

#[test]
fn build_plan_steers_skills_long_replies_notify_user_and_trailing_tools_stay_eligible() -> Result<()>
{
    // 1. Steered (joined) + /skill + long prompt/reply + trailing completed tool item.
    let long_request = format!("Start prompt. {} End prompt.", "x".repeat(6000));
    let long_reply = format!("Opening summary. {} Final handoff.", "y".repeat(8000));
    let (_root, mut store, input) = running_fixture(&long_request, vec![])?;
    store.mark_joined(CHAT, &input)?;
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.skills',json('[{\"name\":\"plan\",\"path\":\"river-pilot://skills/plan\",\"description\":\"Plan\"}]')) WHERE id=?1",
        [&input],
    )?;
    let seq = finish(&mut store, &input, &long_reply)?;
    store.event(&json!({"kind":"item","threadId":CHAT,"item":{"id":"trailing-milestone","threadId":CHAT,"kind":"tool","state":"complete","text":"recorded"}}))?;
    let candidate = exchange(&store.conn, &store.host, CHAT, seq)?.unwrap();
    assert!(candidate.request.len() <= MAX_REQUEST_BYTES);
    assert!(candidate.request.starts_with("Start prompt."));
    assert!(candidate.request.ends_with("End prompt."));
    assert!(candidate.reply.len() <= MAX_REPLY_BYTES);
    assert!(candidate.reply.starts_with("Opening summary."));
    assert!(candidate.reply.ends_with("Final handoff."));

    // 2. Plan Build completion uses concise plan title without leaking plan markdown.
    let (_root2, mut store2, _) = running_fixture("Make a plan.", vec![])?;
    let plan = store2.create_plan(
        CHAT,
        json!({"name":"Auth Refactor","overview":"private-overview","plan":"private-plan-markdown","todos":[{"id":"t1","content":"step","status":"pending"}]}),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    store2.event(&json!({"kind":"status","threadId":CHAT,"status":"idle"}))?;
    let build_prompt = store2.plan_build_prompt(CHAT, &plan_id, 1)?;
    let (build_msg, _) = store2.enqueue_request(
        CHAT,
        build_prompt,
        Vec::new(),
        Vec::new(),
        crate::delegation::Caller::User,
        None,
    )?;
    store2.mark_plan_built(&plan_id, 1, &build_msg.id)?;
    store2.event(&json!({"kind":"modelItem","threadId":CHAT,"item":{"type":"message","id":build_msg.id,"role":"user","content":[]}}))?;
    store2.event(&json!({"kind":"status","threadId":CHAT,"status":"running","turn":true}))?;
    store2.update_plan(
        CHAT,
        json!({"id":plan_id,"revision":1,"todos":[{"id":"t1","content":"step","status":"completed"}]}),
    )?;
    let build_seq = finish_as(
        &mut store2,
        &build_msg.id,
        "build-done",
        "Implemented Auth Refactor and ran tests.",
    )?;
    let built = exchange(&store2.conn, &store2.host, CHAT, build_seq)?.unwrap();
    assert_eq!(built.request, "Implement the plan: Auth Refactor");
    assert!(built.review_plans.is_empty());
    assert!(!built.input().contains("private-plan-markdown"));
    assert!(!built.input().contains("private-overview"));

    // 3. Turn that ends silently after notify_user (no duplicate final reply).
    let (_root3, mut store3, input3) = running_fixture("Open the PR.", vec![])?;
    store3.event(&json!({
        "kind": "notification",
        "threadId": CHAT,
        "inputId": input3,
        "item": {
            "id": "notify-1",
            "threadId": CHAT,
            "kind": "assistant",
            "state": "complete",
            "notification": true,
            "text": "Opened PR #42 and CI passed."
        }
    }))?;
    store3.event(&json!({"kind":"status","threadId":CHAT,"status":"idle"}))?;
    let notify_seq: i64 = store3.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='notify-1'",
        [CHAT],
        |r| r.get(0),
    )?;
    let notified = exchange(&store3.conn, &store3.host, CHAT, notify_seq)?.unwrap();
    assert_eq!(notified.reply, "Opened PR #42 and CI passed.");

    // 4. Multibyte UTF-8 characters (CJK + emoji) straddling excerpt boundaries stay valid UTF-8 and bounded.
    let cjk = format!("开始：{}🎉结束", "汉".repeat(2500));
    let excerpt = excerpt_head_tail(&cjk, MAX_REQUEST_BYTES, MAX_REQUEST_BYTES / 2);
    assert!(excerpt.len() <= MAX_REQUEST_BYTES);
    assert!(excerpt.starts_with("开始："));
    assert!(excerpt.ends_with("🎉结束"));
    let emoji = format!("A{}Z", "🚀".repeat(2000));
    let emoji_excerpt = excerpt_head_tail(&emoji, 100, 33);
    assert!(emoji_excerpt.len() <= 100);
    assert!(emoji_excerpt.starts_with("A🚀"));
    assert!(emoji_excerpt.ends_with("🚀Z"));
    Ok(())
}

#[test]
fn eligibility_does_not_scan_transcripts_requests_or_unrelated_threads() -> Result<()> {
    let (_root, store, seq) = fixture()?;
    let mut query = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {EXCHANGE_SQL}"))?;
    let steps: Vec<String> = query
        .query_map(params![CHAT, seq, "req", "req"], |r| r.get(3))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(
        steps
            .iter()
            .all(|step| !step.starts_with("SCAN ") || step.starts_with("SCAN part VIRTUAL TABLE")),
        "{steps:#?}"
    );
    let bg_steps: Vec<String> = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {BACKGROUND_EXCHANGE_SQL}"))?
        .query_map(params![CHAT, seq, "req", "req", 1], |r| r.get(3))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(
        bg_steps
            .iter()
            .all(|step| !step.starts_with("SCAN ") || step.starts_with("SCAN part VIRTUAL TABLE")),
        "{bg_steps:#?}"
    );
    for (sql, bg_params) in [
        (
            IS_RESUME_REQUEST_SQL,
            vec![CHAT.to_owned(), "req".to_owned()],
        ),
        (RESUME_ORIGIN_SQL, vec![CHAT.to_owned(), "req".to_owned()]),
        (
            BACKGROUND_TAIL_REPLY_SQL,
            vec![CHAT.to_owned(), "req".to_owned(), "req".to_owned()],
        ),
    ] {
        let mut stmt = store.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let plan_steps: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(bg_params), |r| r.get(3))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            plan_steps.iter().all(|step| !step.starts_with("SCAN ")),
            "{sql}\n{plan_steps:#?}"
        );
    }
    let steps = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {PLAN_SQL}"))?
        .query_map(params![CHAT, "start", "end", false], |r| r.get(3))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    assert!(
        steps.iter().any(|s| s.contains("artifacts_thread")),
        "{steps:#?}"
    );
    assert!(
        steps
            .iter()
            .all(|s| !s.starts_with("SCAN ") || s.starts_with("SCAN task VIRTUAL TABLE")),
        "{steps:#?}"
    );
    Ok(())
}

#[test]
fn only_one_short_json_string_or_silence() {
    assert_eq!(output(" null "), Generated::Silent);
    for raw in [
        "true",
        "{}",
        "[\"x\"]",
        "text",
        "\" \"",
        "\"two\\nlines\"",
        &json!("長".repeat(201)).to_string(),
    ] {
        assert_eq!(output(raw), Generated::Unavailable);
    }
    for invalid in [
        r#"{"question":"How many paired games should we run?"}"#,
        r#"{"prompt":"Review the results."}"#,
        r#"["Review the results."]"#,
        r#""Review the results.""#,
        "```json {} ```",
        "How many examples should I include?",
        "確認する方法は？",
        "¿Cómo lo compruebo?",
        "ماذا تختار؟",
    ] {
        assert_eq!(output(&json!(invalid).to_string()), Generated::Unavailable);
    }
    // Exactly 200 characters is a draft; 201 is not (above).
    let longest = "長".repeat(200);
    assert_eq!(
        output(&json!(longest).to_string()),
        Generated::Draft(longest.clone())
    );
    for sample in [
        "比較の手順を説明して。",
        "Compara los dos resultados.",
        "Explain the `?` operator.",
    ] {
        assert_eq!(
            output(&json!(sample).to_string()),
            Generated::Draft(sample.into())
        );
    }
}

#[test]
fn preview_requests_do_not_change_the_old_wire() -> Result<()> {
    let old: crate::session::Request =
        serde_json::from_value(json!({"request":"transcript_page","threadId":CHAT,"before":null}))?;
    assert!(old.requires().is_none());
    let request: crate::session::Request = serde_json::from_value(
        json!({"request":"suggest_next_message","threadId":CHAT,"replySeq":1}),
    )?;
    assert!(
        request
            .requires()
            .is_some_and(|cap| crate::peers::DIAL_CAPABILITIES.contains(&cap))
    );
    // Never sent twice, never after a restart, never held for a later
    // connection: a suggestion goes out once, for the reply shown now.
    assert_eq!(request.replay(), crate::session::Replay::Unsafe);
    assert!(request.only_while_connected());
    Ok(())
}

#[tokio::test]
async fn one_toolless_post_with_only_the_visible_exchange_and_no_draft_write() -> Result<()> {
    preview_stand(Change::None).await
}

#[tokio::test]
async fn a_late_completion_cannot_outlive_changed_constraints() -> Result<()> {
    preview_stand(Change::Instructions).await
}

#[tokio::test]
async fn a_late_completion_cannot_outlive_a_provider_change() -> Result<()> {
    preview_stand(Change::Endpoint).await
}

#[tokio::test]
async fn a_delivered_plan_sends_its_state_but_not_document_content() -> Result<()> {
    preview_stand(Change::ReviewPlan).await
}

#[tokio::test]
async fn a_skipped_decision_can_remain_silent_without_a_retry() -> Result<()> {
    preview_stand(Change::SkippedNoSuggestion).await
}

#[tokio::test]
async fn build_during_inference_invalidates_the_review() -> Result<()> {
    preview_stand(Change::BuildPlan).await
}

#[tokio::test]
async fn restoring_scroll_does_not_cancel_a_plan_review() -> Result<()> {
    preview_stand(Change::RestoreScroll).await
}

#[tokio::test]
async fn an_image_turn_sends_visible_prose_without_the_file_or_its_references() -> Result<()> {
    preview_stand(Change::Image).await
}

#[tokio::test]
async fn a_failed_preview_can_retry_after_an_upgrade_and_restart() -> Result<()> {
    preview_stand(Change::Recover).await
}

#[tokio::test]
async fn switching_the_model_drops_an_in_flight_preview_and_uses_the_new_selection() -> Result<()> {
    preview_stand(Change::Model).await
}

#[derive(Clone, Copy)]
enum Change {
    Model,
    SkippedNoSuggestion,
    Image,
    RestoreScroll,
    ReviewPlan,
    BuildPlan,
    None,
    Instructions,
    Endpoint,
    Recover,
}

/// A provider of `api` at `base_url`, with no credential.
fn provider(id: &str, api: &str, base_url: &str) -> Provider {
    serde_json::from_value(json!({"id": id, "api": api, "baseUrl": base_url})).unwrap()
}

/// A core on `store` with `providers`, its settings at `root`.
fn core_with(root: &TempDir, store: Store, providers: Vec<Provider>) -> Result<Core> {
    use crate::{
        app::{Install, NoopPlatform},
        link::serve::Broadcast,
    };
    let config = crate::config::load(&root.path().join("config.toml"))?;
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        config,
        None,
    )?;
    // After the state settles its providers from the settings, which a
    // test's own would not survive.
    state.config.lock().providers = providers;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Broadcast::default()),
        Arc::new(NoopPlatform),
    ))
}

/// One request a stand served: its path, headers and body.
type Served = (String, axum::http::HeaderMap, Value);

/// A server for every wire API, at `/v1`: it lists `models`, and holds each
/// model request until the test answers it with a status. Every request,
/// listings included, is told to `seen`.
async fn stand(
    models: &'static [&'static str],
    reply: &'static str,
) -> Result<(
    String,
    tokio::sync::mpsc::UnboundedReceiver<(
        Served,
        tokio::sync::oneshot::Sender<axum::http::StatusCode>,
    )>,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
)> {
    use axum::{
        Json, Router,
        extract::OriginalUri,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (tx, posted) = tokio::sync::mpsc::unbounded_channel();
    let seen = Arc::new(AtomicUsize::new(0));
    let listed = seen.clone();
    let answer = move |OriginalUri(uri): OriginalUri,
                       headers: HeaderMap,
                       Json(body): Json<Value>| {
        let tx = tx.clone();
        async move {
            let path = uri.path().to_owned();
            let (release, wait) = tokio::sync::oneshot::channel::<StatusCode>();
            tx.send(((path.clone(), headers, body), release)).unwrap();
            let status = wait.await.unwrap();
            if !status.is_success() {
                return (status, String::new());
            }
            // A model abstains with JSON `null`.
            let text = if reply == "__null__" {
                "null".to_owned()
            } else {
                json!(reply).to_string()
            };
            let events: Vec<Value> = if path.ends_with("/responses") {
                let item = json!({"type":"message","role":"assistant","id":"a","content":[{"type":"output_text","text":text}]});
                vec![
                    json!({"type":"response.output_item.done","item":item}),
                    json!({"type":"response.completed","response":{"id":"r"}}),
                ]
            } else if path.ends_with("/messages") {
                vec![
                    json!({"type":"message_start","message":{"id":"m","usage":{"input_tokens":1}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                    json!({"type":"message_stop"}),
                ]
            } else {
                vec![
                    json!({"event_type":"interaction.created","interaction":{"id":"i"}}),
                    json!({"event_type":"step.start","index":0,"step":{"type":"model_output","content":[{"type":"text","text":text}]}}),
                    json!({"event_type":"step.stop","index":0}),
                    json!({"event_type":"interaction.completed","interaction":{"id":"i","status":"completed"}}),
                ]
            };
            (
                status,
                events
                    .into_iter()
                    .map(|event| format!("data: {event}\n\n"))
                    .collect::<String>(),
            )
        }
    };
    let app = Router::new()
        .route(
            "/v1/models",
            get(move || {
                listed.fetch_add(1, Ordering::SeqCst);
                async move {
                    Json(json!({
                        "data": models.iter().map(|id| json!({"id": id, "owned_by": "vendor"})).collect::<Vec<_>>(),
                        "models": models.iter().map(|id| json!({"name": id, "supportedGenerationMethods": ["generateContent"]})).collect::<Vec<_>>(),
                    }))
                }
            }),
        )
        .route("/v1/responses", post(answer.clone()))
        .route("/v1/messages", post(answer.clone()))
        .route("/v1/interactions", post(answer.clone()))
        .route("/v1beta/interactions", post(answer));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Ok((url, posted, seen, server))
}

const STAND_MODELS: &[&str] = &[
    "gpt-main",
    "gpt-test-mini",
    "gpt-test-luna",
    "moonshotai/Kimi-K3.1-Pro",
];

async fn preview_stand(change: Change) -> Result<()> {
    use axum::http::StatusCode;
    let skipped = matches!(change, Change::SkippedNoSuggestion);
    let (root, mut store, seq) = if skipped {
        resumed_fixture(json!({"skipped":true}))?
    } else if matches!(change, Change::Image) {
        let image = screenshot();
        let request = format!(
            "Corrige [private-chip](<{}>) y explica el cambio.",
            image.path
        );
        let reply = format!("Corregido. Comprueba el cambio en {}.", image.name);
        let (root, mut store, previous) =
            running_fixture(&format!("Mira {}.", image.name), vec![])?;
        finish_as(
            &mut store,
            &previous,
            "first-reply",
            &format!("He revisado {}.", image.path),
        )?;
        store.patch(json!({"id":CHAT,"instructions":format!("Protege {}.",image.name)}))?;
        let (input, _) = store.enqueue_sent(CHAT, request, vec![], vec![image], None, None)?;
        store.event(&json!({"kind":"modelItem","threadId":CHAT,"item":{"type":"message","id":input.id,"role":"user","content":[]}}))?;
        store.event(&json!({"kind":"status","threadId":CHAT,"status":"running","turn":true}))?;
        let seq = finish(&mut store, &input.id, &reply)?;
        (root, store, seq)
    } else {
        fixture()?
    };
    let plan = if skipped {
        Some(
            store
                .conn
                .query_row("SELECT id FROM artifacts", [], |r| r.get(0))?,
        )
    } else if matches!(
        change,
        Change::ReviewPlan | Change::BuildPlan | Change::RestoreScroll
    ) {
        Some(delivered_plan(&mut store)?)
    } else {
        None
    };
    let path = root.path().join("config.toml");
    let reply = if skipped {
        "__null__"
    } else {
        "Describe cómo verificar el resultado."
    };
    let (url, mut posted, _, server) = stand(STAND_MODELS, reply).await?;
    let providers = vec![provider("stand", "responses", &url)];
    let core = core_with(&root, store, providers.clone())?;
    let select = |model: &str| -> Result<()> {
        core.state.config.lock().next_message =
            crate::config::patch_file(&path, json!({"nextMessage": {"model":model}}))?.next_message;
        Ok(())
    };
    // Off, and models never offered: nothing is sent.
    for small in [
        "",
        "stand/gpt-main",
        "stand/moonshotai/Kimi-K3.1-Pro",
        "stand/gpt-unknown-mini",
        "elsewhere/gpt-test-mini",
        "gpt-test-mini",
    ] {
        core.state.config.lock().next_message.model = small.to_owned();
        assert!(suggest(&core, CHAT, seq).await.is_none(), "{small}");
        assert!(posted.try_recv().is_err(), "{small}");
    }
    let small = if matches!(change, Change::Image) {
        "gpt-test-luna"
    } else {
        "gpt-test-mini"
    };
    select(&format!("stand/{small}"))?;
    let concurrent = matches!(change, Change::None | Change::SkippedNoSuggestion);
    let ((a, b), sent) = tokio::join!(
        async {
            tokio::join!(suggest(&core, CHAT, seq), async {
                if concurrent {
                    suggest(&core, CHAT, seq).await
                } else {
                    None
                }
            })
        },
        async {
            let ((_, _, sent), release) = tokio::time::timeout(DEADLINE, posted.recv())
                .await
                .unwrap()
                .unwrap();
            if matches!(change, Change::BuildPlan) {
                core.state
                    .store
                    .lock()
                    .mark_plan_built(plan.as_deref().unwrap(), 1, "build")
                    .unwrap();
            }
            if matches!(change, Change::RestoreScroll) {
                let mut store = core.state.store.lock();
                let revision = store.thread(CHAT).unwrap().rev;
                store.patch(json!({"id":CHAT,"scroll":42.0})).unwrap();
                assert_ne!(store.thread(CHAT).unwrap().rev, revision);
            }
            if matches!(change, Change::Model) {
                select("stand/gpt-test-luna").unwrap();
            }
            if matches!(change, Change::Endpoint) {
                core.state.config.lock().providers[0].base_url = "http://127.0.0.1:1/v1".into();
            }
            if matches!(change, Change::Instructions) {
                core.state
                    .store
                    .lock()
                    .patch(json!({"id":CHAT,"instructions":"保留更改。"}))
                    .unwrap();
            }
            release
                .send(if matches!(change, Change::Recover) {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::OK
                })
                .unwrap();
            sent
        }
    );
    assert_eq!(
        a.is_some(),
        matches!(
            change,
            Change::None | Change::ReviewPlan | Change::RestoreScroll | Change::Image
        )
    );
    if concurrent {
        assert_eq!(b, a, "both windows get the one provider result");
        assert_eq!(
            suggest(&core, CHAT, seq).await,
            a,
            "revisiting reuses a draft or an intentional null"
        );
    }
    assert_eq!(sent["model"], small);
    assert_eq!(sent["tools"], json!([]));
    assert_eq!(sent["tool_choice"], "none");
    assert_eq!(sent["store"], false);
    assert_eq!(sent["max_output_tokens"], 768);
    assert_eq!(sent["include"], json!([]));
    // Nothing ties a suggestion to the thread, or keeps it, at the provider.
    for field in [
        "prompt_cache_key",
        "user",
        "metadata",
        "previous_response_id",
    ] {
        assert!(sent.get(field).is_none(), "{field}: {sent}");
    }
    assert!(!sent.to_string().contains(CHAT));
    assert!(sent["reasoning"].get("summary").is_none());
    assert!(!sent.to_string().contains("private-"));
    let context: Value =
        serde_json::from_str(sent["input"][0]["content"][0]["text"].as_str().unwrap())?;
    if matches!(change, Change::Image) {
        assert_eq!(context["state"]["requestHasImages"], true);
        assert_eq!(context["request"], "Corrige [image] y explica el cambio.");
        assert_eq!(
            context["reply"],
            "Corregido. Comprueba el cambio en [image]."
        );
        assert_eq!(sent["input"][0]["content"].as_array().unwrap().len(), 1);
        assert_eq!(sent["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(context["constraints"], "Protege [image].");
        assert_eq!(
            context["history"],
            json!([{"request":"Mira [image].","reply":"He revisado [image]."}])
        );
    } else {
        assert_eq!(context["constraints"], "Solo diseño, sin implementar.");
    }
    assert_eq!(
        context["state"]["skippedDecision"].as_bool(),
        skipped.then_some(true)
    );
    assert_eq!(
        context["state"]["hasUnbuiltPlan"].as_bool(),
        plan.as_ref().map(|_| true)
    );
    assert_eq!(sent["instructions"], format!("{VOICE} {INSTRUCTIONS}"));
    if let Some(plan) = plan {
        assert!(!sent.to_string().contains(&plan));
    }
    assert!(core.state.store.lock().thread(CHAT)?.draft.is_empty());
    assert!(posted.try_recv().is_err());
    if matches!(change, Change::Model) {
        let (draft, ()) = tokio::join!(suggest(&core, CHAT, seq), async {
            let ((_, _, sent), release) = tokio::time::timeout(DEADLINE, posted.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(sent["model"], "gpt-test-luna");
            release.send(StatusCode::OK).unwrap();
        });
        assert!(draft.is_some());
        select("")?;
        assert!(suggest(&core, CHAT, seq).await.is_none());
        assert!(posted.try_recv().is_err());
    }
    if matches!(change, Change::Recover) {
        // A later visit recovers from a transient outage, and so does a
        // fresh daemon on the same database.
        let mut core = core;
        for restart in [false, true] {
            if restart {
                drop(core);
                core = core_with(&root, Store::open(root.path())?, providers.clone())?;
            }
            let (draft, ()) = tokio::join!(suggest(&core, CHAT, seq), async {
                let (_, release) = tokio::time::timeout(DEADLINE, posted.recv())
                    .await
                    .unwrap()
                    .unwrap();
                release.send(StatusCode::OK).unwrap();
            });
            assert!(draft.is_some());
        }
    }
    server.abort();
    Ok(())
}

/// Nothing at all is read or sent while no model is chosen, the default:
/// not the thread, not a listing, not a request.
#[tokio::test]
async fn off_by_default_nothing_is_listed_or_sent() -> Result<()> {
    use std::sync::atomic::Ordering;
    let (root, store, seq) = fixture()?;
    let (url, mut posted, seen, server) = stand(STAND_MODELS, "Verify it.").await?;
    let core = core_with(&root, store, vec![provider("stand", "responses", &url)])?;
    assert_eq!(core.state.config.lock().next_message.model, "");
    assert!(!root.path().join("next-message.toml").exists());
    assert!(suggest(&core, CHAT, seq).await.is_none());
    assert!(posted.try_recv().is_err());
    assert_eq!(seen.load(Ordering::SeqCst), 0, "no listing either");
    server.abort();
    Ok(())
}

/// The families offered, and nothing inferred for a name it does not know.
#[test]
fn only_fast_model_families_are_offered_by_name() {
    for fast in [
        "gpt-5.4-mini",
        "gpt-5-nano",
        "gpt-test-luna",
        "openai/gpt-5.4-mini",
        "claude-haiku-4-5",
        "claude-haiku-4-5-20251001",
        "gemini-3.5-flash",
        "gemini-4-flash-lite",
        "gemini-4-hydrogen",
    ] {
        assert!(fast_model(fast), "{fast}");
    }
    for other in [
        "gpt-5.5",
        "gpt-5.4-mini-2026-01-01",
        "gpt-4o-mini-transcribe",
        "claude-sonnet-4-6",
        "claude-opus-4-6",
        "gemini-2.5-flash",
        "gemini-4-pro",
        "gemini-4-carbon",
        "moonshotai/Kimi-K3.1-Pro",
        "llama-mini",
        "",
    ] {
        assert!(!fast_model(other), "{other}");
    }
}

/// An account for the tests: it pins when `pins`, to its key as it is now.
struct TestAccount {
    pins: bool,
    key: parking_lot::Mutex<String>,
}

impl SessionAuth for TestAccount {
    fn credentials<'a>(
        &'a self,
        _rejected: Option<&'a str>,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
    > {
        let key = self.key.lock().clone();
        Box::pin(async move {
            Ok(river_pilot_harness::SessionCredentials {
                access_token: key,
                headers: Vec::new(),
            })
        })
    }
}

/// A credential fixed at what it was pinned to.
struct Fixed(String);

impl SessionAuth for Fixed {
    fn credentials<'a>(
        &'a self,
        _rejected: Option<&'a str>,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
    > {
        Box::pin(async move {
            Ok(river_pilot_harness::SessionCredentials {
                access_token: self.0.clone(),
                headers: Vec::new(),
            })
        })
    }
}

impl crate::providers::Account for TestAccount {
    fn ready(&self) -> bool {
        true
    }

    fn label(&self) -> String {
        "Test".into()
    }

    fn pins(&self) -> bool {
        self.pins
    }

    fn pinned(self: Arc<Self>) -> Option<(Arc<dyn SessionAuth>, String)> {
        if !self.pins {
            return None;
        }
        let key = self.key.lock().clone();
        Some((Arc::new(Fixed(key.clone())), key))
    }

    fn identity(&self) -> Option<String> {
        self.pins.then(|| self.key.lock().clone())
    }
}

/// Settings' picker offers exactly what a suggestion may use: fast models
/// of a provider that is not Chat Completions, whose credential needs no
/// sign-in or names an account that can be pinned; a window override that
/// sends another model id or header takes a model out.
#[test]
fn the_picker_offers_only_models_a_suggestion_may_use() {
    let accounts = Accounts::default();
    accounts.register(
        "pinning",
        Arc::new(TestAccount {
            pins: true,
            key: parking_lot::Mutex::new("k".into()),
        }),
    );
    accounts.register(
        "loose",
        Arc::new(TestAccount {
            pins: false,
            key: parking_lot::Mutex::new("k".into()),
        }),
    );
    let mut config = Config::default();
    let plain = provider("plain", "responses", "http://127.0.0.1:1/v1");
    let chat = provider("chat", "chat", "http://127.0.0.1:1/v1");
    let pinned: Provider = serde_json::from_value(json!({"id":"pinned","api":"messages","baseUrl":"http://127.0.0.1:1/v1","credential":"session:pinning"})).unwrap();
    let loose: Provider = serde_json::from_value(json!({"id":"loose","api":"interactions","baseUrl":"http://127.0.0.1:1/v1","credential":"session:loose"})).unwrap();
    let missing: Provider = serde_json::from_value(json!({"id":"missing","api":"responses","baseUrl":"http://127.0.0.1:1/v1","credential":"session:nobody"})).unwrap();
    assert!(offered(&config, &accounts, &plain, "gpt-test-mini"));
    assert!(!offered(&config, &accounts, &plain, "gpt-main"));
    assert!(offered(&config, &accounts, &pinned, "claude-haiku-4-5"));
    // Never a Chat Completions provider, never an account that cannot be
    // pinned or is not there.
    assert!(!offered(&config, &accounts, &chat, "gpt-test-mini"));
    assert!(!offered(&config, &accounts, &loose, "gemini-3.5-flash"));
    assert!(!offered(&config, &accounts, &missing, "gpt-test-mini"));
    // A window override that sends another model id is not offered.
    config.models.insert(
        "plain/gpt-test-mini".into(),
        serde_json::from_value(json!({"windows":{"272000":{"modelId":"gpt-test-mini-big"}}}))
            .unwrap(),
    );
    let window = config.window("plain/gpt-test-mini", 0);
    if config
        .model_info("plain/gpt-test-mini")
        .windows
        .contains_key(&window.to_string())
    {
        assert!(!offered(&config, &accounts, &plain, "gpt-test-mini"));
    }
}

/// Chat Completions providers are never offered: no listing, no request.
#[tokio::test]
async fn a_chat_completions_provider_is_never_sent_a_suggestion() -> Result<()> {
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _, server) = stand(STAND_MODELS, "Verify it.").await?;
    let core = core_with(&root, store, vec![provider("chat", "chat", &url)])?;
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"chat/gpt-main"}))?;
    core.state.config.lock().next_message.model = "chat/gpt-test-mini".into();
    assert!(suggest(&core, CHAT, seq).await.is_none());
    assert!(posted.try_recv().is_err());
    server.abort();
    Ok(())
}

/// Strict: a thread's content goes only to the provider its own turns go
/// to. A thread on another provider gets no suggestion.
#[tokio::test]
async fn a_thread_on_another_provider_is_never_sent_elsewhere() -> Result<()> {
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _, server) = stand(STAND_MODELS, "Verify it.").await?;
    let (other_url, mut other_posted, _, other) = stand(STAND_MODELS, "Verify it.").await?;
    let core = core_with(
        &root,
        store,
        vec![
            provider("stand", "responses", &url),
            provider("private", "responses", &other_url),
        ],
    )?;
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"private/gpt-main"}))?;
    core.state.config.lock().next_message.model = "stand/gpt-test-mini".into();
    assert!(suggest(&core, CHAT, seq).await.is_none());
    assert!(posted.try_recv().is_err());
    assert!(other_posted.try_recv().is_err());
    // On its own provider it is.
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"stand/gpt-main"}))?;
    let (draft, ()) = tokio::join!(suggest(&core, CHAT, seq), async {
        let ((path, _, _), release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(path, "/v1/responses");
        release.send(axum::http::StatusCode::OK).unwrap();
    });
    assert_eq!(draft.as_deref(), Some("Verify it."));
    server.abort();
    other.abort();
    Ok(())
}

/// Each eligible turn kind, as a store and the reply's seq: answered
/// Needs-you cards (a choice, free text, and both), a plan Build's completion,
/// a steered /skill turn with a long request and reply and a completed tool
/// after the reply, a `notify_user` handoff, a non-image attachment, an open
/// `pr_approval` card, and several active plans.
fn newly_eligible() -> Result<Vec<(&'static str, TempDir, Store, i64)>> {
    let mut kinds = Vec::new();
    let (root, store, seq) = resumed_fixture(json!({"selected":["private-choice"],"text":""}))?;
    kinds.push(("an answered card: a choice", root, store, seq));
    let (root, store, seq) = resumed_fixture(json!({"selected":[],"text":"private-free-text"}))?;
    kinds.push(("an answered card: free text", root, store, seq));

    // Each question is a Needs-you card of its own here; one answered with a
    // choice and free text together.
    let (root, store, seq) =
        resumed_fixture(json!({"selected":["private-choice"],"text":"private-note"}))?;
    kinds.push(("an answered card: a choice and free text", root, store, seq));

    let (root, mut store, _) = running_fixture("Make a plan.", vec![])?;
    let plan = store.create_plan(
        CHAT,
        json!({"name":"Auth Refactor","overview":"private-overview","plan":"private-plan","todos":[{"id":"t1","content":"step","status":"pending"}]}),
    )?;
    let plan = plan["id"].as_str().unwrap().to_owned();
    store.event(&json!({"kind":"status","threadId":CHAT,"status":"idle"}))?;
    let prompt = store.plan_build_prompt(CHAT, &plan, 1)?;
    let (build, _) = store.enqueue_request(
        CHAT,
        prompt,
        Vec::new(),
        Vec::new(),
        crate::delegation::Caller::User,
        None,
    )?;
    store.mark_plan_built(&plan, 1, &build.id)?;
    store.event(&json!({"kind":"modelItem","threadId":CHAT,"item":{"type":"message","id":build.id,"role":"user","content":[]}}))?;
    store.event(&json!({"kind":"status","threadId":CHAT,"status":"running","turn":true}))?;
    store.update_plan(
        CHAT,
        json!({"id":plan,"revision":1,"todos":[{"id":"t1","content":"step","status":"completed"}]}),
    )?;
    let seq = finish_as(&mut store, &build.id, "build-done", "Implemented it.")?;
    kinds.push(("a plan Build's completion", root, store, seq));

    let request = format!("Start. {} End.", "x".repeat(6000));
    let (root, mut store, input) = running_fixture(&request, vec![])?;
    store.mark_joined(CHAT, &input)?;
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.skills',json('[{\"name\":\"plan\",\"path\":\"river-pilot://skills/plan\",\"description\":\"Plan\"}]')) WHERE id=?1",
        [&input],
    )?;
    let seq = finish(
        &mut store,
        &input,
        &format!("Done. {} Handoff.", "y".repeat(8000)),
    )?;
    store.event(&json!({"kind":"item","threadId":CHAT,"item":{"id":"trailing","threadId":CHAT,"kind":"tool","state":"complete","text":"recorded"}}))?;
    kinds.push((
        "a steered /skill turn, long, with a tool after the reply",
        root,
        store,
        seq,
    ));

    let (root, mut store, input) = running_fixture("Open the PR.", vec![])?;
    store.event(&json!({"kind":"notification","threadId":CHAT,"inputId":input,"item":{"id":"notify-1","threadId":CHAT,"kind":"assistant","state":"complete","notification":true,"text":"Opened the PR."}}))?;
    store.event(&json!({"kind":"status","threadId":CHAT,"status":"idle"}))?;
    let seq = store.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='notify-1'",
        [CHAT],
        |r| r.get(0),
    )?;
    kinds.push(("a notify_user handoff", root, store, seq));

    let document = Attachment {
        path: "/private-local-dir/docs/report.pdf".into(),
        name: "report.pdf".into(),
        media_type: "application/pdf".into(),
    };
    let (root, mut store, input) = running_fixture(
        "Review [report.pdf](</private-local-dir/docs/report.pdf>).",
        vec![document],
    )?;
    let seq = finish(&mut store, &input, "Reviewed report.pdf.")?;
    kinds.push(("a non-image attachment", root, store, seq));

    let (root, store, seq) = fixture()?;
    store.conn.execute(
        "INSERT INTO human_decisions VALUES('decision:merge',?1,json_object('declaredKind','pr_approval','title','Merge it','url','https://github.com/acme/app/pull/7'))",
        [CHAT],
    )?;
    kinds.push(("an open pr_approval card", root, store, seq));

    let (root, mut store, seq) = fixture()?;
    delivered_plan(&mut store)?;
    delivered_plan(&mut store)?;
    kinds.push(("several active plans", root, store, seq));
    Ok(kinds)
}

/// A thread whose own model is on another provider than the suggestion
/// model's is sent nothing, whatever kind of turn it ended; each kind, on the
/// suggestion model's own provider, is suggested for.
#[tokio::test]
async fn no_newly_eligible_turn_is_sent_to_another_provider() -> Result<()> {
    for (kind, root, store, seq) in newly_eligible()? {
        assert!(
            exchange(&store.conn, &store.host, CHAT, seq)?.is_some(),
            "{kind} is eligible"
        );
        let (url, mut posted, _, server) = stand(STAND_MODELS, "Verify it.").await?;
        let (other_url, mut other_posted, _, other) = stand(STAND_MODELS, "Verify it.").await?;
        let core = core_with(
            &root,
            store,
            vec![
                provider("stand", "responses", &url),
                provider("private", "responses", &other_url),
            ],
        )?;
        core.state.config.lock().next_message.model = "stand/gpt-test-mini".into();
        core.state
            .store
            .lock()
            .patch(json!({"id":CHAT,"model":"private/gpt-main"}))?;
        assert!(suggest(&core, CHAT, seq).await.is_none(), "{kind}");
        assert!(posted.try_recv().is_err(), "{kind}");
        assert!(other_posted.try_recv().is_err(), "{kind}");
        core.state
            .store
            .lock()
            .patch(json!({"id":CHAT,"model":"stand/gpt-main"}))?;
        let (draft, ()) = tokio::join!(suggest(&core, CHAT, seq), async {
            let ((path, _, body), release) = tokio::time::timeout(DEADLINE, posted.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(path, "/v1/responses", "{kind}");
            // No question, answer, plan, task, file path or tool output:
            // every fixture marks those `private-`.
            assert!(!body.to_string().contains("private-"), "{kind}: {body}");
            release.send(axum::http::StatusCode::OK).unwrap();
        });
        assert_eq!(draft.as_deref(), Some("Verify it."), "{kind}");
        assert!(other_posted.try_recv().is_err(), "{kind}");
        server.abort();
        other.abort();
    }
    Ok(())
}

/// Messages and Interactions previews: capped output, no tools, nothing
/// kept at the provider.
#[tokio::test]
async fn messages_and_interactions_previews_cap_output_and_keep_nothing() -> Result<()> {
    for (api, model, path) in [
        ("messages", "claude-haiku-4-5", "/v1/messages"),
        ("interactions", "gemini-3.5-flash", "/v1/interactions"),
    ] {
        let (root, store, seq) = fixture()?;
        let models: &'static [&'static str] = &["claude-haiku-4-5", "gemini-3.5-flash"];
        let (url, mut posted, _, server) = stand(models, "Verify the layout.").await?;
        let core = core_with(&root, store, vec![provider("vendor", api, &url)])?;
        core.state
            .store
            .lock()
            .patch(json!({"id":CHAT,"model":format!("vendor/{model}")}))?;
        core.state.config.lock().next_message.model = format!("vendor/{model}");
        let (draft, (seen, body)) = tokio::join!(suggest(&core, CHAT, seq), async {
            let ((seen, _, body), release) = tokio::time::timeout(DEADLINE, posted.recv())
                .await
                .unwrap()
                .unwrap();
            release.send(axum::http::StatusCode::OK).unwrap();
            (seen, body)
        });
        assert_eq!(seen, path, "{api}");
        assert_eq!(draft.as_deref(), Some("Verify the layout."), "{api}");
        assert!(!body.to_string().contains(CHAT), "{api}: {body}");
        assert!(!body.to_string().contains("private-"), "{api}: {body}");
        for field in ["metadata", "user", "previous_interaction_id"] {
            assert!(body.get(field).is_none(), "{api} {field}: {body}");
        }
        if api == "messages" {
            assert_eq!(body["max_tokens"], 768);
            assert_eq!(body["tools"], json!([]));
            assert!(body.get("thinking").is_none(), "{body}");
        } else {
            assert_eq!(body["generation_config"]["max_output_tokens"], 768);
            assert_eq!(body["store"], false);
        }
        server.abort();
    }
    Ok(())
}

/// A sign-in that cannot be pinned is not offered, and a pinned one whose
/// account changes while its request is out drops the result.
#[tokio::test]
async fn a_suggestion_never_crosses_accounts() -> Result<()> {
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _, server) = stand(STAND_MODELS, "Verify it.").await?;
    let session: Provider = serde_json::from_value(
        json!({"id":"stand","api":"responses","baseUrl":url,"credential":"session:test-account"}),
    )?;
    let core = core_with(&root, store, vec![session])?;
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"stand/gpt-main"}))?;
    core.state.config.lock().next_message.model = "stand/gpt-test-mini".into();
    let loose = Arc::new(TestAccount {
        pins: false,
        key: parking_lot::Mutex::new("key-a".into()),
    });
    core.state.catalog.accounts.register("test-account", loose);
    assert!(suggest(&core, CHAT, seq).await.is_none());
    assert!(
        posted.try_recv().is_err(),
        "an unpinnable sign-in is never used"
    );

    let account = Arc::new(TestAccount {
        pins: true,
        key: parking_lot::Mutex::new("key-a".into()),
    });
    core.state
        .catalog
        .accounts
        .register("test-account", account.clone());
    let (draft, auth) = tokio::join!(suggest(&core, CHAT, seq), async {
        let ((_, headers, _), release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        // The user signs into another account while the request is out.
        *account.key.lock() = "key-b".into();
        release.send(axum::http::StatusCode::OK).unwrap();
        headers["authorization"].to_str().unwrap().to_owned()
    });
    assert_eq!(
        auth, "Bearer key-a",
        "sent under the account it was asked under"
    );
    assert!(draft.is_none(), "a result for another account is dropped");
    let (draft, auth) = tokio::join!(suggest(&core, CHAT, seq), async {
        let ((_, headers, _), release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        release.send(axum::http::StatusCode::OK).unwrap();
        headers["authorization"].to_str().unwrap().to_owned()
    });
    assert_eq!(auth, "Bearer key-b");
    assert_eq!(draft.as_deref(), Some("Verify it."));
    server.abort();
    Ok(())
}

/// A failed request's error, which a provider may fill with the prompt,
/// never reaches a log: only the outcome does.
#[test]
fn a_failed_request_logs_only_its_outcome() {
    let source = include_str!("../next_message.rs").replace("\r\n", "\n");
    let generate = &source[source.find("async fn generate_with_trigger").unwrap()..];
    let generate = &generate[..generate.find("\n}\n").unwrap()];
    assert!(generate.contains("\"request_failed\""));
    let logged: Vec<&str> = generate
        .lines()
        .filter(|line| line.contains("tracing::"))
        .collect();
    assert_eq!(
        logged,
        ["            tracing::info!(outcome, \"next-message preview completed\");"]
    );
}

/// A ChatGPT seat: no output-token cap (it takes none), sent under the
/// account the suggestion was asked under, and dropped once the user signs
/// into another account while it is out; a pinned credential waiting on a
/// refresh across a switch of account fails rather than sending under it.
#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn a_chatgpt_seat_is_pinned_to_its_account() -> Result<()> {
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _, server) = stand(STAND_MODELS, "Verify it.").await?;
    let seat: Provider = serde_json::from_value(
        json!({"id":"seat","api":"responses","baseUrl":url,"credential":"session:chatgpt"}),
    )?;
    let core = core_with(&root, store, vec![seat])?;
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"seat/gpt-main"}))?;
    core.state.chatgpt.replace_test_account("acct-1", "token-1");
    core.state.config.lock().next_message.model = "seat/gpt-test-mini".into();
    let account = |headers: &axum::http::HeaderMap| {
        headers["chatgpt-account-id"].to_str().unwrap().to_owned()
    };
    let (stale, (sent_to, body)) = tokio::join!(suggest(&core, CHAT, seq), async {
        let ((_, headers, body), release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        core.state.chatgpt.replace_test_account("acct-2", "token-2");
        release.send(axum::http::StatusCode::OK).unwrap();
        (account(&headers), body)
    });
    assert_eq!(sent_to, "acct-1");
    assert!(body.get("max_output_tokens").is_none(), "{body}");
    assert!(
        stale.is_none(),
        "the result for acct-1 is not shown under acct-2"
    );
    let (draft, sent_to) = tokio::join!(suggest(&core, CHAT, seq), async {
        let ((_, headers, _), release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        release.send(axum::http::StatusCode::OK).unwrap();
        account(&headers)
    });
    assert_eq!(sent_to, "acct-2");
    assert_eq!(draft.as_deref(), Some("Verify it."));

    use crate::providers::Account;
    let (pinned, _) = core.state.chatgpt.clone().pinned().unwrap();
    let held = core.state.chatgpt.hold_refresh_for_test().await;
    let waiting = tokio::spawn(async move { pinned.credentials(Some("token-2")).await.is_ok() });
    tokio::task::yield_now().await;
    core.state.chatgpt.replace_test_account("acct-3", "token-3");
    drop(held);
    assert!(
        !waiting.await?,
        "a credential pinned to acct-2 never hands out acct-3's"
    );
    server.abort();
    Ok(())
}

#[test]
fn skip_reasons_distinguish_thread_plan_and_sql_gates_and_cap_diagnostics() -> Result<()> {
    let (_root, store, seq) = fixture()?;
    let check = |s: &Store| exchange_result(&s.conn, &s.host, CHAT, seq).unwrap();
    assert!(check(&store).is_ok());
    assert_eq!(
        exchange_result(&store.conn, "replica", CHAT, seq)?,
        Err(SkipReason::NotOwnerHost)
    );
    assert_eq!(
        exchange_result(&store.conn, &store.host, "missing-thread", seq)?,
        Err(SkipReason::ThreadNotFound)
    );

    // Persistent threads with an armed safety-net tick remain eligible after real human turns,
    // while scheduled turns (such as hourly ticks or restart notices) skip as ScheduledTurn.
    let (_p_root, mut p_store, p_seq) = fixture()?;
    let armed = p_store.set_persistent(
        CHAT,
        Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            last_failure: None,
        }),
    )?;
    assert!(armed.armed_tick());
    assert!(exchange_result(&p_store.conn, &p_store.host, CHAT, p_seq)?.is_ok());
    p_store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.scheduled',1) WHERE json_extract(body,'$.kind')='user'",
        [],
    )?;
    assert_eq!(
        exchange_result(&p_store.conn, &p_store.host, CHAT, p_seq)?,
        Err(SkipReason::ScheduledTurn)
    );
    assert_eq!(
        latest_reply_seq(&p_store.conn, &p_store.host, CHAT, true)?,
        Err(SkipReason::ScheduledTurn)
    );
    // Non-tick sleep and dated reminders on persistent threads still block suggestions.
    p_store.conn.execute(
        "UPDATE items SET body=json_remove(body,'$.scheduled') WHERE json_extract(body,'$.kind')='user'",
        [],
    )?;
    p_store.conn.execute_batch("SAVEPOINT non_tick_sleep")?;
    p_store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.sleep',json('{\"until\":\"2099-01-01T00:00:00Z\",\"reminder\":\"later\",\"pending\":false,\"tick\":false}')) WHERE id=?1",
        [CHAT],
    )?;
    assert_eq!(
        exchange_result(&p_store.conn, &p_store.host, CHAT, p_seq)?,
        Err(SkipReason::Sleeping)
    );
    p_store
        .conn
        .execute_batch("ROLLBACK TO non_tick_sleep; RELEASE non_tick_sleep")?;
    assert!(p_store.thread(CHAT)?.armed_tick());
    p_store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.reminder',json('{\"until\":\"2099-01-01T00:00:00Z\",\"text\":\"check\"}')) WHERE id=?1",
        [CHAT],
    )?;
    assert_eq!(
        exchange_result(&p_store.conn, &p_store.host, CHAT, p_seq)?,
        Err(SkipReason::HasReminder)
    );

    for (sql, expected) in [
        (
            "UPDATE threads SET body=json_set(body,'$.status','running')",
            SkipReason::NotIdle,
        ),
        (
            "UPDATE threads SET body=json_set(body,'$.placement','retired')",
            SkipReason::Retired,
        ),
        (
            "UPDATE items SET body=json_set(body,'$.scheduled',1) WHERE json_extract(body,'$.kind')='user'",
            SkipReason::ScheduledTurn,
        ),
        (
            "INSERT INTO items VALUES('f7fb5d90-e675-46fd-89e8-fdd7942bb5e7','q1','{\"kind\":\"question\",\"state\":\"pending\"}',0)",
            SkipReason::PendingQuestion,
        ),
        (
            "INSERT INTO items VALUES('f7fb5d90-e675-46fd-89e8-fdd7942bb5e7','a1','{\"kind\":\"approval\",\"state\":\"pending\"}',0)",
            SkipReason::PendingApproval,
        ),
        (
            "INSERT INTO human_decisions VALUES('d1','f7fb5d90-e675-46fd-89e8-fdd7942bb5e7','{\"declaredKind\":\"decision\"}')",
            SkipReason::OpenDecision,
        ),
        (
            "INSERT INTO prs VALUES('pr1','f7fb5d90-e675-46fd-89e8-fdd7942bb5e7','{\"state\":\"OPEN\",\"checks\":\"pending\"}')",
            SkipReason::PendingPrChecks,
        ),
        (
            "INSERT INTO queued_messages VALUES('m1','f7fb5d90-e675-46fd-89e8-fdd7942bb5e7','{}')",
            SkipReason::QueuedMessages,
        ),
        (
            "INSERT INTO artifacts VALUES('p1','f7fb5d90-e675-46fd-89e8-fdd7942bb5e7','{\"kind\":\"plan\",\"state\":\"active\",\"todos\":[{\"id\":\"t\",\"content\":\"x\",\"status\":\"in_progress\"}]}')",
            SkipReason::InProgressPlanTask,
        ),
    ] {
        store.conn.execute_batch("SAVEPOINT diag")?;
        store.conn.execute(sql, [])?;
        assert_eq!(check(&store), Err(expected), "{sql}");
        store.conn.execute_batch("ROLLBACK TO diag; RELEASE diag")?;
    }

    // Diagnostic map stays bounded to DIAGNOSTIC_LIMIT.
    let previews = Previews::default();
    for i in 0..(DIAGNOSTIC_LIMIT + 20) {
        previews.record_diagnostic(PreviewDiagnostic {
            thread_id: format!("thread-{i}"),
            reply_seq: Some(i as i64),
            phase: PreviewPhase::Ready,
            reason: None,
            detail: None,
            trigger: PreviewTrigger::Prefetch,
            cache_hit: false,
            model: Some("gpt-test-mini".into()),
            provider: Some("openai".into()),
            started_at: now_rfc3339(),
            completed_at: Some(now_rfc3339()),
            latency_ms: Some(10),
            state_flags: None,
            preview_text: Some("Run tests.".into()),
            updated_seq: 0,
        });
    }
    assert_eq!(
        previews.diagnostics.lock().by_thread.len(),
        DIAGNOSTIC_LIMIT
    );
    assert!(previews.get_diagnostic("thread-0").is_none());
    assert!(
        previews
            .get_diagnostic(&format!("thread-{}", DIAGNOSTIC_LIMIT + 19))
            .is_some()
    );

    // The Debug wire request needs NEXT_MESSAGE_DEBUG, which no static list
    // offers: only a development daemon adds it (`peers::dial_capabilities`).
    let debug_req: crate::session::Request = serde_json::from_value(
        json!({"request":"next_message_debug","threadId":CHAT,"refresh":false}),
    )?;
    assert_eq!(
        debug_req.requires(),
        Some(crate::link::wire::NEXT_MESSAGE_DEBUG)
    );
    assert!(!crate::peers::DIAL_CAPABILITIES.contains(&crate::link::wire::NEXT_MESSAGE_DEBUG));
    Ok(())
}

/// A release daemon (one not started as a development build, as every test
/// here is) neither offers the Debug inspector's capability nor answers its
/// request: refused as a call it does not know, to its own window and to a
/// linked computer alike, with nothing read, routed or asked of a provider.
#[tokio::test]
async fn a_release_daemon_neither_offers_nor_answers_the_debug_inspector() -> Result<()> {
    use crate::{action::Actor, session::Request};
    assert!(!crate::config::dev_build(), "tests run as a release daemon");
    assert!(!debug_served());
    let offered = crate::peers::dial_capabilities();
    assert!(
        !offered
            .iter()
            .any(|capability| capability == crate::link::wire::NEXT_MESSAGE_DEBUG),
        "{offered:?}"
    );
    for capability in crate::peers::DIAL_CAPABILITIES {
        assert!(
            offered.iter().any(|offer| offer == capability),
            "{capability}"
        );
    }
    let (root, store, _seq) = fixture()?;
    let (url, mut posted, seen, server) = stand(STAND_MODELS, "Verify it.").await?;
    let core = prefetching_core(&root, store, &url)?;
    for actor in [Actor::User, Actor::Peer("dev-peer".into())] {
        for (thread_id, refresh) in [(Some(CHAT.to_owned()), true), (None, false)] {
            let answer = crate::session::handle(
                &core,
                actor.clone(),
                Request::NextMessageDebug { thread_id, refresh },
            )
            .await;
            let error = answer.expect_err("a release daemon answers no inspector");
            assert_eq!(error.to_string(), "Unknown request: next_message_debug");
        }
    }
    assert!(
        posted.try_recv().is_err(),
        "no refresh was asked of a provider"
    );
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(core.state.previews.get_diagnostic(CHAT).is_none());
    server.abort();
    Ok(())
}

/// A core whose thread and chosen suggestion model are both on the stand at
/// `url`, so a suggestion may be made for it.
fn prefetching_core(root: &TempDir, store: Store, url: &str) -> Result<Core> {
    let core = core_with(root, store, vec![provider("stand", "responses", url)])?;
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"stand/gpt-main"}))?;
    core.state.config.lock().next_message.model = "stand/gpt-test-mini".into();
    Ok(core)
}

/// The stand's next model request, answered OK.
async fn answer_one(
    posted: &mut tokio::sync::mpsc::UnboundedReceiver<(
        Served,
        tokio::sync::oneshot::Sender<axum::http::StatusCode>,
    )>,
) {
    let ((path, _, _), release) = tokio::time::timeout(DEADLINE, posted.recv())
        .await
        .expect("a model request")
        .expect("the stand is up");
    assert_eq!(path, "/v1/responses");
    release.send(axum::http::StatusCode::OK).unwrap();
}

/// Background prefetch: nothing until the window opts in; then one request
/// a suggestion asked meanwhile joins, a cached result the next ask reuses,
/// a manual refresh that makes it again, a cancelled one that leaves no
/// "generating" behind, and nothing for a thread out of the active list.
#[tokio::test]
async fn daemon_prefetch_warms_cache_dedups_in_flight_and_debug_info_inspects_and_refreshes()
-> Result<()> {
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _seen, server) = stand(STAND_MODELS, "Run validation.").await?;
    let core = prefetching_core(&root, store, &url)?;

    // 1. Before any opt-in the inspector shows the thread idle, and prefetch
    //    starts nothing at all.
    let before = debug_info(&core, Some(CHAT), false).await;
    assert_eq!(before["configuredModel"], "stand/gpt-test-mini");
    assert_eq!(before["prefetchEnabled"], false);
    assert_eq!(before["thread"]["phase"], "idle");
    assert!(prefetch(&core, CHAT).is_none(), "not opted in: no task");
    assert!(posted.try_recv().is_err());

    // 2. Opted in, a prefetch is in flight; a suggestion asked meanwhile
    //    joins it: one request in all.
    core.state.previews.set_local_prefetch(true);
    let task = prefetch(&core, CHAT).expect("opted in");
    let ((path, _, _), release) = tokio::time::timeout(DEADLINE, posted.recv())
        .await?
        .expect("prefetch posted");
    assert_eq!(path, "/v1/responses");
    let during = debug_info(&core, Some(CHAT), false).await;
    assert_eq!(during["thread"]["phase"], "generating");
    assert_eq!(during["thread"]["trigger"], "prefetch");
    let (joined, ()) = tokio::join!(suggest(&core, CHAT, seq), async {
        release.send(axum::http::StatusCode::OK).unwrap();
    });
    assert_eq!(joined.as_deref(), Some("Run validation."));
    task.await?;
    assert!(posted.try_recv().is_err(), "one request in all");

    // 3. The next ask reuses it, and says so.
    assert_eq!(
        suggest(&core, CHAT, seq).await.as_deref(),
        Some("Run validation.")
    );
    assert!(posted.try_recv().is_err(), "cached");
    let after = debug_info(&core, Some(CHAT), false).await;
    assert_eq!(after["thread"]["phase"], "ready");
    assert_eq!(after["thread"]["cacheHit"], true);
    assert_eq!(after["thread"]["previewText"], "Run validation.");
    assert_eq!(after["thread"]["provider"], "stand");

    // 4. A manual refresh drops it and makes it again.
    let (refreshed, ()) =
        tokio::join!(debug_info(&core, Some(CHAT), true), answer_one(&mut posted));
    assert_eq!(refreshed["thread"]["phase"], "ready");
    assert_eq!(refreshed["thread"]["trigger"], "manual");

    // 5. No model chosen: the inspector no longer shows the old result.
    core.state.config.lock().next_message.model = String::new();
    let cleared = debug_info(&core, Some(CHAT), false).await;
    assert_eq!(cleared["thread"]["phase"], "ineligible");
    assert_eq!(cleared["thread"]["reason"], "no_model_configured");
    core.state.config.lock().next_message.model = "stand/gpt-test-mini".into();

    // 6. A suggestion cancelled while in flight leaves no "generating".
    core.state.previews.evict_thread(CHAT);
    let cancelled = tokio::spawn({
        let core = core.clone();
        async move { suggest(&core, CHAT, seq).await }
    });
    let held = tokio::time::timeout(DEADLINE, posted.recv())
        .await?
        .expect("third request posted");
    assert_eq!(
        debug_info(&core, Some(CHAT), false).await["thread"]["phase"],
        "generating"
    );
    cancelled.abort();
    let _ = cancelled.await;
    assert_eq!(
        debug_info(&core, Some(CHAT), false).await["thread"]["phase"],
        "idle"
    );

    // 7. A persistent thread whose safety-net tick is armed gets a prefetch
    //    after a human turn, and none after a scheduled one.
    let armed = core.state.store.lock().set_persistent(
        CHAT,
        Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            last_failure: None,
        }),
    )?;
    assert!(armed.armed_tick());
    core.state.previews.evict_thread(CHAT);
    let task = prefetch(&core, CHAT).expect("opted in");
    answer_one(&mut posted).await;
    task.await?;
    assert_eq!(
        debug_info(&core, Some(CHAT), false).await["thread"]["phase"],
        "ready"
    );
    core.state.store.lock().conn.execute(
        "UPDATE items SET body=json_set(body,'$.scheduled',1) WHERE thread_id=?1 AND json_extract(body,'$.kind')='user'",
        [CHAT],
    )?;
    core.state.previews.evict_thread(CHAT);
    prefetch(&core, CHAT).expect("opted in").await?;
    assert!(posted.try_recv().is_err(), "nothing for a scheduled turn");
    core.state.store.lock().conn.execute(
        "UPDATE items SET body=json_remove(body,'$.scheduled') WHERE thread_id=?1 AND json_extract(body,'$.kind')='user'",
        [CHAT],
    )?;

    // 8. A thread out of the active list gets no prefetch.
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"placement":"backlog"}))?;
    core.state.previews.evict_thread(CHAT);
    prefetch(&core, CHAT).expect("opted in").await?;
    assert!(posted.try_recv().is_err(), "nothing for a backlog thread");

    drop(held);
    server.abort();
    Ok(())
}

/// A prefetch follows the rule every suggestion does: a thread whose own
/// turns go to another provider is never sent to the suggestion model's, nor
/// anywhere else, and the inspector says why.
#[tokio::test]
async fn a_prefetch_never_sends_a_thread_to_another_provider() -> Result<()> {
    let (root, store, _seq) = fixture()?;
    let (url, mut posted, _seen, server) = stand(STAND_MODELS, "Verify it.").await?;
    let (other_url, mut other_posted, _other_seen, other) =
        stand(STAND_MODELS, "Verify it.").await?;
    let core = core_with(
        &root,
        store,
        vec![
            provider("stand", "responses", &url),
            provider("private", "responses", &other_url),
        ],
    )?;
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"private/gpt-main"}))?;
    core.state.config.lock().next_message.model = "stand/gpt-test-mini".into();
    core.state.previews.set_local_prefetch(true);
    prefetch(&core, CHAT).expect("opted in").await?;
    assert!(posted.try_recv().is_err(), "not to the suggestion model's");
    assert!(other_posted.try_recv().is_err(), "nor to the thread's own");
    let diagnostic = core.state.previews.get_diagnostic(CHAT).expect("recorded");
    assert_eq!(diagnostic.trigger, PreviewTrigger::Prefetch);
    assert_eq!(diagnostic.reason, Some(SkipReason::DifferentProvider));
    server.abort();
    other.abort();
    Ok(())
}

/// A draft being prepared in the background for a turn the thread then
/// moves past is discarded: never shown, and asking for that turn gives
/// nothing.
#[tokio::test]
async fn a_prefetched_draft_for_a_turn_the_thread_moved_past_is_discarded() -> Result<()> {
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _seen, server) = stand(STAND_MODELS, "Verify it.").await?;
    let core = prefetching_core(&root, store, &url)?;
    core.state.previews.set_local_prefetch(true);
    let task = prefetch(&core, CHAT).expect("opted in");
    let (_, release) = tokio::time::timeout(DEADLINE, posted.recv())
        .await?
        .expect("prefetch posted");
    // The thread moves on before the draft is back: the user sent more.
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":CHAT,"status":"running","turn":true}))?;
    release.send(axum::http::StatusCode::OK).unwrap();
    task.await?;
    let diagnostic = core.state.previews.get_diagnostic(CHAT).expect("recorded");
    assert_eq!(
        diagnostic.reason,
        Some(SkipReason::Invalidated),
        "{diagnostic:?}"
    );
    assert_eq!(diagnostic.preview_text, None);
    assert!(
        suggest(&core, CHAT, seq).await.is_none(),
        "the prepared draft is never shown"
    );
    assert!(posted.try_recv().is_err(), "nor made again");
    server.abort();
    Ok(())
}

/// Every bound on what a suggestion reads holds exactly at its value, and
/// past it there is no suggestion at all: nothing is cut short and sent.
#[test]
fn each_bound_holds_at_its_value_and_past_it_there_is_no_suggestion_or_an_excerpt() -> Result<()> {
    let (_root, mut store, seq) = fixture()?;
    let get = |store: &Store| exchange(&store.conn, &store.host, CHAT, seq);
    let set = |store: &Store, sql: &str, value: String| -> Result<()> {
        store.conn.execute(sql, params![value, CHAT])?;
        Ok(())
    };
    let instructions = "UPDATE threads SET body=json_set(body,'$.instructions',?1) WHERE id=?2";
    let request = "UPDATE items SET body=json_set(body,'$.text',?1) WHERE thread_id=?2 AND json_extract(body,'$.kind')='user'";
    let reply =
        "UPDATE items SET body=json_set(body,'$.text',?1) WHERE thread_id=?2 AND id='final'";
    for (sql, at, past) in [
        // The thread's instructions: up to 4,096 bytes.
        (instructions, 4096, Some(4097)),
        // The current request and reply are read up to 256 KiB; a reply
        // has at least a byte.
        (request, 262_144, Some(262_145)),
        (reply, 262_144, Some(262_145)),
        (reply, 1, Some(0)),
    ] {
        store.conn.execute_batch("SAVEPOINT bound")?;
        set(&store, sql, "b".repeat(at))?;
        assert!(get(&store)?.is_some(), "{at}: {sql}");
        if let Some(past) = past {
            set(&store, sql, "b".repeat(past))?;
            assert!(get(&store)?.is_none(), "{past}: {sql}");
        }
        store
            .conn
            .execute_batch("ROLLBACK TO bound; RELEASE bound")?;
    }

    // Past 4,096 bytes of request or 6,144 of reply, the head and tail are
    // kept, within those bounds.
    store.conn.execute_batch("SAVEPOINT excerpt")?;
    set(&store, request, format!("head{}tail", "b".repeat(9000)))?;
    set(&store, reply, format!("head{}tail", "b".repeat(9000)))?;
    let excerpt = get(&store)?.unwrap();
    for (text, bound) in [(&excerpt.request, 4096), (&excerpt.reply, 6144)] {
        assert!(text.len() <= bound, "{}", text.len());
        assert!(text.starts_with("head") && text.ends_with("tail"), "{text}");
        assert!(text.contains("\n…\n"));
    }
    store
        .conn
        .execute_batch("ROLLBACK TO excerpt; RELEASE excerpt")?;

    // A plan counts for review with up to 128 tasks; with more it is not
    // counted, and a second active plan no longer stops a suggestion.
    let plan = delivered_plan(&mut store)?;
    let tasks = |count: usize| {
        json!((0..count)
            .map(|i| json!({"id": format!("t{i}"), "content": "private-task", "status": "pending"}))
            .collect::<Vec<_>>())
        .to_string()
    };
    let todos = "UPDATE artifacts SET body=json_set(body,'$.todos',json(?1)) WHERE id=?2";
    store.conn.execute(todos, params![tasks(128), plan])?;
    assert!(get(&store)?.is_some_and(|exchange| exchange.review_plans.len() == 1));
    store.conn.execute(todos, params![tasks(129), plan])?;
    assert!(
        get(&store)?.is_some_and(|exchange| exchange.review_plans.is_empty()),
        "129 tasks"
    );
    store.conn.execute(todos, params![tasks(128), plan])?;
    store.conn.execute(
        "INSERT INTO artifacts SELECT 'second-plan',thread_id,body FROM artifacts",
        [],
    )?;
    assert!(
        get(&store)?.is_some_and(|exchange| exchange.review_plans.len() == 2),
        "two active plans"
    );
    Ok(())
}

/// A reply to a waiting question counts only when every choice was skipped,
/// for a batch of 1 to 32 questions whose answer item is at most 64 KiB.
#[test]
fn an_answered_batch_counts_up_to_32_questions_and_64_kib() -> Result<()> {
    let (_root, store, seq) = resumed_fixture(json!({"skipped":true}))?;
    let get = || exchange(&store.conn, &store.host, CHAT, seq);
    assert!(get()?.is_some());
    let answer = "UPDATE items SET body=json_set(body,'$.message.questions',json(?1),'$.request.questions',json(?1)) WHERE json_extract(body,'$.answerTo') IS NOT NULL";
    let batch = |count: usize| {
        json!((0..count)
            .map(|i| json!({"id": format!("q{i}"), "question": "private-question", "answer": {"skipped": true, "selected": [], "text": ""}}))
            .collect::<Vec<_>>())
        .to_string()
    };
    store.conn.execute_batch("SAVEPOINT batch")?;
    store.conn.execute(answer, [batch(32)])?;
    assert!(get()?.is_some(), "32 questions");
    store.conn.execute(answer, [batch(33)])?;
    assert!(get()?.is_none(), "33 questions");
    store
        .conn
        .execute_batch("ROLLBACK TO batch; RELEASE batch")?;

    // Grow the answer item to exactly 64 KiB, then one byte more.
    let item = "json_extract(body,'$.answerTo') IS NOT NULL";
    store.conn.execute(
        &format!("UPDATE items SET body=json_set(body,'$.pad','') WHERE {item}"),
        [],
    )?;
    let size: i64 = store.conn.query_row(
        &format!("SELECT length(CAST(body AS BLOB)) FROM items WHERE {item}"),
        [],
        |row| row.get(0),
    )?;
    let pad = format!("UPDATE items SET body=json_set(body,'$.pad',?1) WHERE {item}");
    let size = usize::try_from(size)?;
    store.conn.execute(&pad, ["p".repeat(65536 - size)])?;
    assert!(get()?.is_some(), "64 KiB");
    store.conn.execute(&pad, ["p".repeat(65537 - size)])?;
    assert!(get()?.is_none(), "64 KiB and a byte");
    Ok(())
}

/// Up to 64 suggestions are kept. One asked while all 64 are still being
/// made gets none; otherwise the oldest finished one makes room.
#[test]
fn up_to_64_suggestions_are_kept() {
    let previews = Previews::default();
    let key = |i: u8| [i; 32];
    let held: Vec<_> = (0..64)
        .map(|i| previews.entry(key(i), CHAT).unwrap().0)
        .collect();
    assert!(
        previews.entry(key(64), CHAT).is_none(),
        "all 64 still being made"
    );
    assert!(
        Arc::ptr_eq(&previews.entry(key(3), CHAT).unwrap().0, &held[3]),
        "the same suggestion is shared"
    );
    drop(held);
    let newest = previews.entry(key(64), CHAT).unwrap();
    assert_eq!(previews.cache.lock().len(), 64);
    assert!(
        !previews
            .cache
            .lock()
            .iter()
            .any(|entry| entry.key == key(0)),
        "the oldest made room"
    );
    drop(newest);
    previews.clear();
    assert!(previews.cache.lock().is_empty());
}

/// The host gives up on a suggestion at 8 seconds, never later.
#[tokio::test(start_paused = true)]
async fn a_suggestion_is_given_up_at_8_seconds() {
    let started = tokio::time::Instant::now();
    assert!(within_deadline(std::future::pending()).await.is_none());
    assert_eq!(started.elapsed(), Duration::from_secs(8));
    let just_in_time = async {
        tokio::time::sleep(Duration::from_secs(8) - Duration::from_millis(1)).await;
        Some("Verify it.".to_owned())
    };
    assert_eq!(
        within_deadline(just_in_time).await.as_deref(),
        Some("Verify it.")
    );
}

/// Only the user, or a linked host asking for its user, gets a suggestion:
/// an agent or a phone asking gets nothing, and nothing is sent.
#[tokio::test]
async fn only_the_user_or_a_linked_host_may_ask() -> Result<()> {
    use crate::{
        action::Actor,
        session::{Request, handle_in},
    };
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _, server) = stand(STAND_MODELS, "Verify it.").await?;
    let core = core_with(&root, store, vec![provider("stand", "responses", &url)])?;
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"stand/gpt-main"}))?;
    core.state.config.lock().next_message.model = "stand/gpt-test-mini".into();
    let ask = || Request::SuggestNextMessage {
        thread_id: CHAT.into(),
        reply_seq: seq,
    };
    for actor in [Actor::Agent(CHAT.into()), Actor::RemoteControl] {
        assert_eq!(handle_in(&core, actor, ask(), None).await?, Value::Null);
        assert!(posted.try_recv().is_err());
    }
    let (answer, ()) = tokio::join!(handle_in(&core, Actor::User, ask(), None), async {
        let (_, release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        release.send(axum::http::StatusCode::OK).unwrap();
    });
    assert_eq!(answer?, json!("Verify it."));
    server.abort();
    Ok(())
}

/// A provider configured with a fixed prompt cache key still sends none
/// with a suggestion, nor any header naming the thread.
#[tokio::test]
async fn a_suggestion_carries_no_cache_key_or_conversation_header() -> Result<()> {
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _, server) = stand(STAND_MODELS, "Verify it.").await?;
    let keyed: Provider = serde_json::from_value(
        json!({"id":"stand","api":"responses","baseUrl":url,"dialect":{"cacheKey":"fixed-key"}}),
    )?;
    let core = core_with(&root, store, vec![keyed])?;
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"stand/gpt-main"}))?;
    core.state.config.lock().next_message.model = "stand/gpt-test-mini".into();
    let (draft, (headers, body)) = tokio::join!(suggest(&core, CHAT, seq), async {
        let ((_, headers, body), release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        release.send(axum::http::StatusCode::OK).unwrap();
        (headers, body)
    });
    assert_eq!(draft.as_deref(), Some("Verify it."));
    assert!(body.get("prompt_cache_key").is_none(), "{body}");
    for name in ["session-id", "thread-id", "session_id", "conversation_id"] {
        assert!(headers.get(name).is_none(), "{name}");
    }
    assert!(
        headers
            .values()
            .all(|value| !value.to_str().unwrap_or_default().contains(CHAT))
    );
    server.abort();
    Ok(())
}

/// Deleting local history forgets every suggestion kept: each was made
/// from the history being deleted.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_local_history_forgets_every_suggestion() -> Result<()> {
    use crate::local_history::{self, Scope};
    let (root, core) = crate::session_tests::core()?;
    let settings = root.path().join("config");
    fs_err::create_dir_all(&settings)?;
    local_history::settings_for_test(&core, &settings);
    drop(core.state.previews.entry([7; 32], CHAT));
    assert_eq!(core.state.previews.cache.lock().len(), 1);
    core.state.previews.record_diagnostic(PreviewDiagnostic {
        thread_id: CHAT.into(),
        reply_seq: Some(1),
        phase: PreviewPhase::Ready,
        reason: None,
        detail: None,
        trigger: PreviewTrigger::Prefetch,
        cache_hit: false,
        model: None,
        provider: None,
        started_at: now_rfc3339(),
        completed_at: None,
        latency_ms: None,
        state_flags: None,
        preview_text: Some("private-draft".into()),
        updated_seq: 0,
    });
    let admitted =
        local_history::admit(&core, &uuid::Uuid::new_v4().to_string(), Scope::History).await;
    assert!(admitted.is_ok(), "{admitted:?}");
    assert!(core.state.previews.cache.lock().is_empty());
    assert!(
        core.state.previews.get_diagnostic(CHAT).is_none(),
        "nor what a suggestion said"
    );
    Ok(())
}

/// A credential the provider refuses is neither refreshed nor sent again:
/// one request, then no suggestion.
#[tokio::test]
async fn a_refused_credential_is_never_refreshed_or_sent_again() -> Result<()> {
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _, server) = stand(STAND_MODELS, "Verify it.").await?;
    let session: Provider = serde_json::from_value(
        json!({"id":"stand","api":"responses","baseUrl":url,"credential":"session:test-account"}),
    )?;
    let core = core_with(&root, store, vec![session])?;
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"stand/gpt-main"}))?;
    core.state.config.lock().next_message.model = "stand/gpt-test-mini".into();
    core.state.catalog.accounts.register(
        "test-account",
        Arc::new(TestAccount {
            pins: true,
            key: parking_lot::Mutex::new("key-a".into()),
        }),
    );
    let (draft, ()) = tokio::join!(suggest(&core, CHAT, seq), async {
        let (_, release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        release.send(axum::http::StatusCode::UNAUTHORIZED).unwrap();
    });
    assert!(draft.is_none());
    assert!(posted.try_recv().is_err(), "sent once, never again");
    server.abort();
    Ok(())
}

/// When anything a suggestion depends on changed before its request goes,
/// nothing is sent at all.
#[tokio::test]
async fn a_change_before_the_request_goes_sends_nothing() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_root, store, seq) = fixture()?;
    let (url, mut posted, _, server) = stand(STAND_MODELS, "Verify it.").await?;
    let original = exchange(&store.conn, &store.host, CHAT, seq)?.unwrap();
    let provider = provider("stand", "responses", &url);
    let route = Route {
        dialect: provider.dialect_for("gpt-test-mini", None),
        provider,
        model: "gpt-test-mini".into(),
        owned_by: None,
    };
    let checks = AtomicUsize::new(0);
    let pinned = Pinned {
        session: None,
        identity: None,
    };
    let previews = Previews::default();
    let changed = || {
        checks.fetch_add(1, Ordering::SeqCst);
        async { false }
    };
    let draft = tokio::time::timeout(
        Duration::from_secs(5),
        generate(&previews, &original, (CHAT, seq), &route, pinned, changed),
    )
    .await;
    assert_eq!(draft.ok(), Some(None), "answered at once, with nothing");
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    assert!(posted.try_recv().is_err(), "nothing was sent");
    server.abort();
    Ok(())
}

/// A window that only asks for suggestions (one from before prefetch) never
/// turns background prefetch on; a window's Tab choice reaches every linked
/// daemon that can take it, again on each reconnect, an older choice never
/// overrides a newer one, and a peer's replay never overrides this daemon's
/// own window.
#[tokio::test]
async fn legacy_suggest_does_not_enable_prefetch_and_linked_peers_sync_on_toggle_and_reconnect()
-> Result<()> {
    use crate::{
        action::Actor,
        peers::{Peer, Session},
        session::Request,
    };
    use std::pin::Pin;

    // Part 1: a suggestion asked by a window that never sends its Tab choice
    // leaves prefetch off.
    let (root, store, seq) = fixture()?;
    let (url, mut posted, _seen, server) = stand(STAND_MODELS, "Run checks.").await?;
    let hub = prefetching_core(&root, store, &url)?;
    assert!(!hub.state.previews.prefetch_enabled());
    let (draft, ()) = tokio::join!(suggest(&hub, CHAT, seq), answer_one(&mut posted));
    assert_eq!(draft.as_deref(), Some("Run checks."));
    assert!(
        !hub.state.previews.prefetch_enabled(),
        "asking for a suggestion never turns background prefetch on"
    );
    hub.state.previews.evict_thread(CHAT);
    assert!(prefetch(&hub, CHAT).is_none(), "and nothing is prefetched");
    assert!(posted.try_recv().is_err());

    // Part 2: linked daemons.
    struct PeerWire {
        target: Option<(Core, String)>,
        capabilities: parking_lot::Mutex<Vec<&'static str>>,
        sent: parking_lot::Mutex<Vec<(bool, u64)>>,
    }
    impl Session for PeerWire {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            if let Request::SetNextMessagePrefetch { enabled, seq } = &request {
                self.sent.lock().push((*enabled, *seq));
            }
            let target = self.target.clone();
            Box::pin(async move {
                if let Some((core, peer_id)) = target {
                    crate::session::handle(&core, Actor::Peer(peer_id), request).await
                } else {
                    Ok(json!({}))
                }
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": { "capabilities": *self.capabilities.lock() }
            })
        }
    }

    let owner_root = tempfile::tempdir()?;
    let owner_store = Store::open(owner_root.path())?;
    let owner = core_with(&owner_root, owner_store, Vec::new())?;
    let owner_host = owner.state.host.clone();
    let hub_host = hub.state.host.clone();
    let capable_wire = Arc::new(PeerWire {
        target: Some((owner.clone(), hub_host.clone())),
        capabilities: parking_lot::Mutex::new(crate::peers::DIAL_CAPABILITIES.to_vec()),
        sent: parking_lot::Mutex::new(Vec::new()),
    });
    let back_wire = Arc::new(PeerWire {
        target: Some((hub.clone(), owner_host.clone())),
        capabilities: parking_lot::Mutex::new(crate::peers::DIAL_CAPABILITIES.to_vec()),
        sent: parking_lot::Mutex::new(Vec::new()),
    });
    let legacy_wire = Arc::new(PeerWire {
        target: None,
        capabilities: parking_lot::Mutex::new(vec![crate::link::wire::SUGGEST_NEXT_MESSAGE]),
        sent: parking_lot::Mutex::new(Vec::new()),
    });
    let owner_on_hub = Arc::new(Peer::new(
        owner_host.clone(),
        "owner-vm".into(),
        capable_wire.clone(),
    ));
    let hub_on_owner = Arc::new(Peer::new(
        hub_host.clone(),
        "hub-mac".into(),
        back_wire.clone(),
    ));
    let legacy = Arc::new(Peer::new(
        "legacy-host".into(),
        "legacy-vm".into(),
        legacy_wire.clone(),
    ));
    hub.state.peers.register(owner_on_hub.clone())?;
    hub.state.peers.register(legacy)?;
    owner.state.peers.register(hub_on_owner.clone())?;

    // Turning it on in the hub's window reaches the owner, and skips the
    // daemon that cannot take it.
    crate::session::handle(
        &hub,
        Actor::User,
        Request::SetNextMessagePrefetch {
            enabled: true,
            seq: 0,
        },
    )
    .await?;
    assert!(hub.state.previews.prefetch_enabled());
    assert!(owner.state.previews.prefetch_enabled());
    let (enabled, enabled_seq) = capable_wire.sent.lock()[0];
    assert!(enabled);
    assert!(enabled_seq > 0);
    assert!(legacy_wire.sent.lock().is_empty());

    // The owner is unreachable while the hub's window turns it off.
    let disabled_seq = hub.state.previews.set_local_prefetch(false);
    assert!(disabled_seq > enabled_seq);
    assert!(!hub.state.previews.prefetch_enabled());
    assert!(owner.state.previews.prefetch_enabled());

    // The owner, with no window of its own, reconnects: it sends back no
    // choice of its own, so nothing is started (no task to wait for).
    crate::peers::control_opened(&owner, hub_on_owner.clone(), false);
    assert!(back_wire.sent.lock().is_empty());
    assert!(!hub.state.previews.prefetch_enabled());

    // The hub reconnects: it sends its window's off, which the owner takes.
    crate::peers::control_opened(&hub, owner_on_hub, false);
    tokio::time::timeout(Duration::from_secs(2), async {
        while owner.state.previews.prefetch_enabled() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert_eq!(
        capable_wire
            .sent
            .lock()
            .iter()
            .map(|(enabled, _)| *enabled)
            .collect::<Vec<_>>(),
        vec![true, false]
    );

    // An older on, delivered late, never overrides the newer off.
    crate::session::handle(
        &owner,
        Actor::Peer(hub_host.clone()),
        Request::SetNextMessagePrefetch {
            enabled: true,
            seq: enabled_seq,
        },
    )
    .await?;
    assert!(
        !owner.state.previews.prefetch_enabled(),
        "an older on never overrides a newer off"
    );

    // On again; then the hub goes back to a daemon that cannot send its
    // choice: on its reconnect the owner drops the on it had from it.
    crate::session::handle(
        &hub,
        Actor::User,
        Request::SetNextMessagePrefetch {
            enabled: true,
            seq: 0,
        },
    )
    .await?;
    assert!(owner.state.previews.prefetch_enabled());
    *back_wire.capabilities.lock() = vec![crate::link::wire::SUGGEST_NEXT_MESSAGE];
    crate::peers::control_opened(&owner, hub_on_owner.clone(), false);
    assert!(
        !owner.state.previews.prefetch_enabled(),
        "a peer that can no longer turn it off leaves it off"
    );

    // The owner's own window turns it on and replays that to the hub, whose
    // own window chose off: the hub's own choice stands.
    hub.state.previews.set_local_prefetch(false);
    *back_wire.capabilities.lock() = crate::peers::DIAL_CAPABILITIES.to_vec();
    owner.state.previews.set_local_prefetch(true);
    crate::peers::control_opened(&owner, hub_on_owner, false);
    tokio::time::timeout(Duration::from_secs(2), async {
        while back_wire.sent.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert!(back_wire.sent.lock()[0].0);
    assert!(
        !hub.state.previews.prefetch_enabled(),
        "a peer's replay never overrides this daemon's own window"
    );

    server.abort();
    Ok(())
}

/// An OAuth sign-in provider offers its fast models for Tab suggestions,
/// serves sibling wire-API routes created by the same sign-in preset on the
/// same origin, still blocks threads on another origin or account, and
/// surfaces live provider/account ineligibility in `debug_info`.
#[tokio::test]
async fn an_oauth_sign_in_provider_offers_fast_models_and_serves_sibling_preset_routes()
-> Result<()> {
    const HOSTED_MODELS: &[&str] = &["gpt-main", "claude-opus-5-5", "gemini-4-hydrogen"];
    let oauth_server = crate::oauth::tests::server().await;
    let oauth_root = tempfile::tempdir()?;
    let session = Arc::new(crate::oauth::tests::signed_in(&oauth_server, &oauth_root).await);

    let (url, mut posted, _, server) = stand(HOSTED_MODELS, "Run the tests.").await?;
    let (other_url, mut other_posted, _, other_server) =
        stand(HOSTED_MODELS, "Wrong host.").await?;
    let beta_url = url.replace("/v1", "/v1beta");

    let hosted_responses: Provider = serde_json::from_value(json!({
        "id": "hosted",
        "preset": "hosted",
        "api": "responses",
        "baseUrl": url,
        "credential": "session:hosted",
    }))?;
    let hosted_messages: Provider = serde_json::from_value(json!({
        "id": "hosted-messages",
        "preset": "hosted",
        "api": "messages",
        "baseUrl": url,
        "credential": "session:hosted",
    }))?;
    let hosted_interactions: Provider = serde_json::from_value(json!({
        "id": "hosted-interactions",
        "preset": "hosted",
        "api": "interactions",
        "baseUrl": beta_url,
        "credential": "session:hosted",
        "models": {"url": format!("{url}/models")},
    }))?;
    let other_origin: Provider = serde_json::from_value(json!({
        "id": "hosted-elsewhere",
        "preset": "hosted",
        "api": "responses",
        "baseUrl": other_url,
        "credential": "session:hosted",
    }))?;
    let private = provider("private", "responses", &other_url);

    let (root, store, seq) = fixture()?;
    let core = core_with(
        &root,
        store,
        vec![
            hosted_responses.clone(),
            hosted_messages.clone(),
            hosted_interactions.clone(),
            other_origin,
            private,
        ],
    )?;
    core.state.catalog.accounts.register(
        "hosted",
        Arc::clone(&session) as Arc<dyn crate::providers::Account>,
    );
    let config = core.state.config.lock().clone();
    assert!(offered(
        &config,
        &core.state.catalog.accounts,
        &hosted_interactions,
        "gemini-4-hydrogen",
    ));

    // A thread on a sibling wire-API route of the same preset, account, and
    // origin (e.g. Messages -> Interactions) gets a suggestion using the
    // pinned OAuth token.
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"hosted-messages/claude-opus-5-5"}))?;
    core.state.config.lock().next_message.model = "hosted-interactions/gemini-4-hydrogen".into();
    let (draft, ()) = tokio::join!(suggest(&core, CHAT, seq), async {
        let ((path, headers, _), release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(path, "/v1beta/interactions");
        assert_eq!(
            headers
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer access-1")
        );
        release.send(axum::http::StatusCode::OK).unwrap();
    });
    assert_eq!(draft.as_deref(), Some("Run the tests."));

    // A provider with a different origin (even sharing preset and account) or
    // another service is still refused, and debug_info reports it live.
    for blocked_model in ["hosted-elsewhere/gpt-main", "private/gpt-main"] {
        core.state
            .store
            .lock()
            .patch(json!({"id":CHAT,"model":blocked_model}))?;
        let diag = debug_info(&core, Some(CHAT), false).await;
        assert_eq!(diag["thread"]["phase"], "ineligible", "{blocked_model}");
        assert_eq!(
            diag["thread"]["reason"], "different_provider",
            "{blocked_model}"
        );
        assert!(suggest(&core, CHAT, seq).await.is_none(), "{blocked_model}");
        assert!(posted.try_recv().is_err(), "{blocked_model}");
        assert!(other_posted.try_recv().is_err(), "{blocked_model}");
    }

    // Signing out stops offering the model and debug_info reflects it live.
    core.state
        .store
        .lock()
        .patch(json!({"id":CHAT,"model":"hosted/gpt-main"}))?;
    session.sign_out().await?;
    assert!(!offered(
        &config,
        &core.state.catalog.accounts,
        &hosted_interactions,
        "gemini-4-hydrogen",
    ));
    let diag = debug_info(&core, Some(CHAT), false).await;
    assert_eq!(diag["thread"]["phase"], "ineligible");
    assert_eq!(diag["thread"]["reason"], "provider_unavailable");
    assert!(suggest(&core, CHAT, seq).await.is_none());
    assert!(posted.try_recv().is_err());

    server.abort();
    other_server.abort();
    Ok(())
}

#[test]
fn trailing_empty_assistant_items_and_legacy_split_reply_id_stay_eligible() -> Result<()> {
    let (_root, mut store, input) = running_fixture("Investigate scroll shift.", vec![])?;
    store.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {
            "id": "real-reply",
            "threadId": CHAT,
            "kind": "assistant",
            "state": "complete",
            "text": "Found the root cause. Let me know if you want me to implement it."
        }
    }))?;
    store.event(&json!({
        "kind": "reply",
        "threadId": CHAT,
        "inputId": input,
        "itemId": "real-reply",
        "human": true
    }))?;
    // Trailing silent empty assistant items from a post-timeout quiet ending.
    store.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {"id": "empty-1", "threadId": CHAT, "kind": "assistant", "state": "complete", "text": ""}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {"id": "empty-2", "threadId": CHAT, "kind": "assistant", "state": "complete", "text": " \n "}
    }))?;
    store.event(&json!({"kind": "status", "threadId": CHAT, "status": "idle"}))?;

    let seq: i64 = store.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='real-reply'",
        [CHAT],
        |r| r.get(0),
    )?;
    assert_eq!(
        latest_reply_seq(&store.conn, &store.host, CHAT, true)?,
        Ok(seq)
    );
    let candidate = exchange(&store.conn, &store.host, CHAT, seq)?.expect("eligible");
    assert_eq!(
        candidate.reply,
        "Found the root cause. Let me know if you want me to implement it."
    );
    assert!(!candidate.background_work);

    // Existing DBs settled before the delegation.rs fix had replyId pointing to the trailing empty item.
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.replyId','empty-2') WHERE id=?1",
        [&input],
    )?;
    assert!(exchange(&store.conn, &store.host, CHAT, seq)?.is_some());

    // A trailing non-empty assistant item still supersedes the earlier reply and is rejected.
    store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.text','Actually wait.') WHERE thread_id=?1 AND id='empty-2'",
        [CHAT],
    )?;
    assert!(exchange(&store.conn, &store.host, CHAT, seq)?.is_none());
    Ok(())
}

#[tokio::test]
async fn completed_reply_or_handoff_while_waiting_on_background_tools_or_delegating_stays_eligible()
-> Result<()> {
    // 1. Running + waitingOnTools with an earlier background tool still running and a completed reply at tail.
    let (root, mut store, _input) = running_fixture("Investigate scroll shift.", vec![])?;
    store.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {"id": "stuck-tool", "threadId": CHAT, "kind": "tool", "state": "running", "text": "swift repro"}
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {
            "id": "held-reply",
            "threadId": CHAT,
            "kind": "assistant",
            "state": "complete",
            "text": "Found the root cause. Let me know if you want me to implement the fix."
        }
    }))?;
    let held_seq: i64 = store.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='held-reply'",
        [CHAT],
        |r| r.get(0),
    )?;
    // While actively sampling (waitingOnTools = false), suggestions stay blocked.
    assert_eq!(
        exchange_result(&store.conn, &store.host, CHAT, held_seq)?,
        Err(SkipReason::NotIdle)
    );
    // Once the model stops sampling and waits on tools, the completed tail reply qualifies.
    store.event(&json!({
        "kind": "tools",
        "threadId": CHAT,
        "running": ["stuck-tool"],
        "waiting": true
    }))?;
    assert_eq!(
        latest_reply_seq(&store.conn, &store.host, CHAT, true)?,
        Ok(held_seq)
    );
    let candidate = exchange(&store.conn, &store.host, CHAT, held_seq)?.expect("eligible");
    assert!(candidate.background_work);
    let payload: Value = serde_json::from_str(&candidate.input())?;
    assert_eq!(payload["state"]["idle"], false);
    assert_eq!(payload["state"]["backgroundWork"], true);

    // Streaming output on the earlier running tool must not invalidate an in-flight suggestion.
    let (url, mut posted, _seen, server) = stand(STAND_MODELS, "Implement the fix.").await?;
    let core = prefetching_core(&root, store, &url)?;
    let (draft, ()) = tokio::join!(suggest(&core, CHAT, held_seq), async {
        let (_, release) = tokio::time::timeout(DEADLINE, posted.recv())
            .await
            .unwrap()
            .unwrap();
        core.state
            .store
            .lock()
            .conn
            .execute(
                "UPDATE items SET body=json_set(body,'$.text','swift repro\\nmore output') WHERE thread_id=?1 AND id='stuck-tool'",
                [CHAT],
            )
            .unwrap();
        release.send(axum::http::StatusCode::OK).unwrap();
    });
    assert_eq!(draft.as_deref(), Some("Implement the fix."));
    server.abort();

    // 2. Plain pre-tool narration followed by a running tool after it must NOT qualify.
    let (_root2, mut store2, _input2) = running_fixture("Run tests.", vec![])?;
    store2.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {"id": "narration", "threadId": CHAT, "kind": "assistant", "state": "complete", "text": "Running cargo test now."}
    }))?;
    store2.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {"id": "cargo-test", "threadId": CHAT, "kind": "tool", "state": "running", "text": "cargo test"}
    }))?;
    store2.event(&json!({
        "kind": "tools",
        "threadId": CHAT,
        "running": ["cargo-test"],
        "waiting": true
    }))?;
    let narration_seq: i64 = store2.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='narration'",
        [CHAT],
        |r| r.get(0),
    )?;
    assert_eq!(
        latest_reply_seq(&store2.conn, &store2.host, CHAT, true)?,
        Err(SkipReason::RunningTools)
    );
    assert_eq!(
        exchange_result(&store2.conn, &store2.host, CHAT, narration_seq)?,
        Err(SkipReason::RunningTools)
    );

    // 3. Explicit notify_user handoff followed by a running watch_pr tool (+ pending PR checks) qualifies.
    let (_root3, mut store3, input3) = running_fixture("Ship this PR.", vec![])?;
    store3.event(&json!({
        "kind": "notification",
        "threadId": CHAT,
        "inputId": input3,
        "item": {
            "id": "handoff",
            "threadId": CHAT,
            "kind": "assistant",
            "state": "complete",
            "notification": true,
            "text": "PR #617 is open and ready for review; watching CI."
        }
    }))?;
    store3.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {"id": "watch-pr", "threadId": CHAT, "kind": "tool", "state": "running", "text": "watch_pr"}
    }))?;
    store3.conn.execute(
        "INSERT INTO prs VALUES('pr-617',?1,'{\"state\":\"OPEN\",\"checks\":\"pending\"}')",
        [CHAT],
    )?;
    store3.event(&json!({
        "kind": "tools",
        "threadId": CHAT,
        "running": ["watch-pr"],
        "waiting": true
    }))?;
    let handoff_seq: i64 = store3.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='handoff'",
        [CHAT],
        |r| r.get(0),
    )?;
    assert_eq!(
        latest_reply_seq(&store3.conn, &store3.host, CHAT, true)?,
        Ok(handoff_seq)
    );
    let handoff_candidate = exchange(&store3.conn, &store3.host, CHAT, handoff_seq)?.unwrap();
    assert!(handoff_candidate.background_work);

    // 4. Delegating thread (finished reply while waiting on a child thread) qualifies.
    let (_root4, mut store4, input4) = running_fixture("Build and test in parallel.", vec![])?;
    let child = "11111111-1111-4111-8111-111111111111";
    store4.create(
        child,
        "Child",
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
    store4.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.parent',?1,'$.delegation','working') WHERE id=?2",
        params![CHAT, child],
    )?;
    let del_seq = finish(
        &mut store4,
        &input4,
        "Spawned child for full suite; core is ready.",
    )?;
    assert_eq!(store4.thread(CHAT)?.status, Status::Delegating);
    assert_eq!(
        latest_reply_seq(&store4.conn, &store4.host, CHAT, true)?,
        Ok(del_seq)
    );
    let del_candidate = exchange(&store4.conn, &store4.host, CHAT, del_seq)?.unwrap();
    assert!(del_candidate.background_work);
    Ok(())
}

#[test]
fn resumed_human_turn_after_interruption_uses_original_request_and_stays_eligible() -> Result<()> {
    // 1. Carried recovery after daemon restart (`resume: true`, original request keeps `replyId`,
    //    resume request holds `completionReplyId`).
    let (_root, mut store, orig_input) =
        running_fixture("Implement isolated simulator sharing.", vec![])?;
    let resume_id = "resume-1";
    store.conn.execute(
        "INSERT INTO requests(id,thread_id,body) VALUES(?1,?2,?3)",
        params![
            resume_id,
            CHAT,
            json!({
                "id": resume_id,
                "threadId": CHAT,
                "caller": {"kind": "user"},
                "state": "active",
                "resume": true,
                "inputId": resume_id,
                "startedSeq": 10
            })
            .to_string()
        ],
    )?;
    store.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {
            "id": resume_id,
            "threadId": CHAT,
            "kind": "user",
            "state": "complete",
            "interruptedAt": "2026-12-02T12:28:14.587Z",
            "message": {"type": "notice", "notice": {"kind": "interrupted", "since": "2026-12-02T12:28:14.587Z"}},
            "text": "Interrupted ~15s ago. Resume unfinished work; check state before repeating actions."
        }
    }))?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.requestId',?1) WHERE id=?2",
        params![resume_id, CHAT],
    )?;
    store.event(&json!({
        "kind": "item",
        "threadId": CHAT,
        "item": {
            "id": "resumed-reply",
            "threadId": CHAT,
            "kind": "assistant",
            "state": "complete",
            "text": "Implemented isolated simulator sharing and ran all validation."
        }
    }))?;
    store.event(&json!({
        "kind": "reply",
        "threadId": CHAT,
        "inputId": resume_id,
        "itemId": "resumed-reply",
        "human": true
    }))?;
    store.event(&json!({"kind": "status", "threadId": CHAT, "status": "idle"}))?;
    let resumed_seq: i64 = store.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='resumed-reply'",
        [CHAT],
        |r| r.get(0),
    )?;
    assert_eq!(
        latest_reply_seq(&store.conn, &store.host, CHAT, true)?,
        Ok(resumed_seq)
    );
    let candidate = exchange(&store.conn, &store.host, CHAT, resumed_seq)?.expect("eligible");
    assert_eq!(candidate.request, "Implement isolated simulator sharing.");
    assert_eq!(
        candidate.reply,
        "Implemented isolated simulator sharing and ran all validation."
    );
    assert!(candidate.history.is_empty());

    // 2. Gateway-outage recovery (`carried == false`: original request settled `outcome: 'failed'`,
    //    resume request settled `outcome: 'replied'`), including legacy `interruptedAt` items
    //    that predate `$.message` (must never produce SQLite NULL errors).
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.outcome','failed') WHERE id=?1",
        [&orig_input],
    )?;
    store.conn.execute(
        "UPDATE requests SET body=json_set(json_remove(body,'$.resume'),'$.outcome','replied','$.replyId','resumed-reply') WHERE id=?1",
        [resume_id],
    )?;
    assert_eq!(
        exchange(&store.conn, &store.host, CHAT, resumed_seq)?
            .expect("gateway recovery eligible")
            .request,
        "Implement isolated simulator sharing."
    );
    store.conn.execute_batch("SAVEPOINT legacy_notice")?;
    store.conn.execute(
        "UPDATE items SET body=json_remove(body,'$.message') WHERE thread_id=?1 AND id=?2",
        params![CHAT, resume_id],
    )?;
    assert_eq!(
        exchange(&store.conn, &store.host, CHAT, resumed_seq)?
            .expect("legacy interruptedAt notice without $.message stays eligible")
            .request,
        "Implement isolated simulator sharing."
    );
    store
        .conn
        .execute_batch("ROLLBACK TO legacy_notice; RELEASE legacy_notice")?;

    // 3. Post-resume Needs-you answers (`rr.body.$.inputId = 'answer-<qid>'`) must go through
    //    full decision-card validation and skip-only gates rather than falling back to `r.inputId`.
    store.conn.execute_batch("SAVEPOINT post_resume_answer")?;
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.outcome','replied','$.replyId','resumed-reply') WHERE id=?1",
        [&orig_input],
    )?;
    store.conn.execute(
        "UPDATE requests SET body=json_set(json_remove(body,'$.outcome','$.replyId'),'$.resume',json('true')) WHERE id=?1",
        [resume_id],
    )?;
    let q_id = "q-after-resume";
    let ans_id = format!("answer-{q_id}");
    let skipped_part = json!([{"id":"p1","question":"Proceed?","options":["Yes"],"answer":{"selected":[],"text":"","skipped":true}}]);
    let answered_part = json!([{"id":"p1","question":"Proceed?","options":["Yes"],"answer":{"selected":["Yes"],"text":"","skipped":false}}]);
    store.conn.execute(
        "INSERT INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)",
        params![
            CHAT,
            q_id,
            json!({"id":q_id,"threadId":CHAT,"kind":"question","state":"resolved","request":{"id":q_id,"questions":skipped_part}}).to_string(),
            resumed_seq - 1
        ],
    )?;
    store.conn.execute(
        "INSERT INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)",
        params![
            CHAT,
            ans_id,
            json!({
                "id": ans_id,
                "threadId": CHAT,
                "kind": "user",
                "state": "complete",
                "answerTo": q_id,
                "at": "2026-12-02T12:29:00.000Z",
                "message": {"type":"answer","via":"needs_you","question":q_id,"questions":skipped_part},
                "request": {"id":q_id,"question":true,"questions":skipped_part},
                "text": "Skipped"
            })
            .to_string(),
            resumed_seq
        ],
    )?;
    store.conn.execute(
        "UPDATE items SET seq=?3 WHERE thread_id=?1 AND id='resumed-reply'",
        params![CHAT, q_id, resumed_seq + 1],
    )?;
    let moved_reply_seq = resumed_seq + 1;
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.inputId',?2) WHERE id=?1",
        params![resume_id, ans_id],
    )?;
    // Skip-only post-resume answer with no revised plan is blocked (`SkipWithoutPlanRevision`).
    assert_eq!(
        exchange_result(&store.conn, &store.host, CHAT, moved_reply_seq)?,
        Err(SkipReason::SkipWithoutPlanRevision)
    );
    // Valid non-skipped post-resume human answer qualifies.
    store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.message.questions',json(?2),'$.request.questions',json(?2)) WHERE thread_id=?1 AND id=?3",
        params![CHAT, answered_part.to_string(), ans_id],
    )?;
    assert_eq!(
        exchange(&store.conn, &store.host, CHAT, moved_reply_seq)?
            .expect("valid post-resume answer eligible")
            .request,
        "Implement isolated simulator sharing."
    );
    // Peer-answered or dismissed post-resume question is rejected.
    store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.from','peer') WHERE thread_id=?1 AND id=?2",
        params![CHAT, ans_id],
    )?;
    assert!(exchange(&store.conn, &store.host, CHAT, moved_reply_seq)?.is_none());
    store.conn.execute(
        "UPDATE items SET body=json_remove(body,'$.from') WHERE thread_id=?1 AND id=?2",
        params![CHAT, ans_id],
    )?;
    store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.request.dismissed',json('true')) WHERE thread_id=?1 AND id=?2",
        params![CHAT, q_id],
    )?;
    assert!(exchange(&store.conn, &store.host, CHAT, moved_reply_seq)?.is_none());
    store
        .conn
        .execute_batch("ROLLBACK TO post_resume_answer; RELEASE post_resume_answer")?;

    // 4. A resumed scheduled tick stays ineligible.
    store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.scheduled',1) WHERE thread_id=?1 AND id=?2",
        params![CHAT, orig_input],
    )?;
    assert_eq!(
        latest_reply_seq(&store.conn, &store.host, CHAT, true)?,
        Err(SkipReason::ScheduledTurn)
    );
    assert_eq!(
        exchange_result(&store.conn, &store.host, CHAT, resumed_seq)?,
        Err(SkipReason::ScheduledTurn)
    );

    // 4. A resumed thread-caller request stays ineligible.
    store.conn.execute(
        "UPDATE items SET body=json_remove(body,'$.scheduled') WHERE thread_id=?1 AND id=?2",
        params![CHAT, orig_input],
    )?;
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.caller',json('{\"kind\":\"thread\",\"thread\":\"parent\"}')) WHERE id=?1",
        [&orig_input],
    )?;
    assert!(exchange(&store.conn, &store.host, CHAT, resumed_seq)?.is_none());
    Ok(())
}
