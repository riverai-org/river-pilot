use std::{collections::HashSet, future::Future, pin::Pin, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use rusqlite::{StatementStatus, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    delegation::Caller,
    journal::JournalActor,
    model::Status,
    model::Workspace,
    peers::Peer,
    session::Request,
    status_board::{self, Cursor, Query},
    store::Store,
    style::WarpStyle,
};

fn create(store: &mut Store, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    create_with_id(store, &id, title)?;
    Ok(id)
}

fn create_with_id(store: &mut Store, id: &str, title: &str) -> Result<()> {
    store.create(
        id,
        title,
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
    Ok(())
}

fn events(store: &Store) -> Result<Vec<Value>> {
    Ok(
        status_board::page(&store.conn, &store.host, &Query::default())?["events"]
            .as_array()
            .unwrap()
            .clone(),
    )
}

#[test]
fn schema_rebuilds_changed_partial_indexes_without_rebuilding_current_indexes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    create(&mut store, "Indexed history")?;
    store.conn.execute_batch("DROP INDEX journal_status_board; CREATE INDEX journal_status_board ON journal(julianday(at),id) WHERE kind='created'; DROP INDEX items_status_board; CREATE INDEX items_status_board ON items(seq) WHERE json_extract(body,'$.kind')='question';")?;
    assert!(status_board::page(&store.conn, &store.host, &Query::default()).is_err());
    status_board::schema(&store.conn)?;
    assert_eq!(events(&store)?.len(), 1);
    let version: i64 = store
        .conn
        .query_row("PRAGMA schema_version", [], |row| row.get(0))?;
    status_board::schema(&store.conn)?;
    assert_eq!(
        store
            .conn
            .query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0))?,
        version
    );
    Ok(())
}

#[test]
fn failures_stay_in_stats_and_records_but_not_history_after_index_upgrade() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, "Failed work")?;
    store.event(&json!({"threadId":thread,"kind":"status","status":"failed"}))?;
    store.event(&json!({"threadId":thread,"kind":"item","item":{"id":"error","threadId":thread,"kind":"error","text":"Backend unavailable"}}))?;
    store.journal(&thread, "failed", "Backend unavailable", json!({}))?;
    store.conn.execute_batch("DROP INDEX items_status_board; CREATE INDEX items_status_board ON items(julianday(json_extract(body,'$.at')),seq) WHERE json_extract(body,'$.kind') IN ('question','error');")?;
    status_board::schema(&store.conn)?;
    let page = status_board::page(&store.conn, &store.host, &Query::default())?;
    assert_eq!(page["stats"]["threads"]["failed"], 1);
    assert!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["kind"] == "created")
    );
    let errors: i64 = store.conn.query_row(
        "SELECT count(*) FROM items WHERE json_extract(body,'$.kind')='error'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(errors, 1);
    Ok(())
}

#[test]
fn derives_each_kind_and_links_from_structured_records() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, "Coordinator")?;
    let child = create(&mut store, "Worker")?;
    let warp = store.create_warp("Project")?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.record_spawn(&parent, &child, "first-request")?;
    let destination = store.create_warp("Next project")?;
    store.assign_warp(&child, Some(&destination.id))?;
    let milestone = store.record_milestone(&child, &json!({"title":"Reduced query time","area":"database","kind":"benchmark","state":"completed","evidence":["bench.json"],"revision":0}))?;
    let pr = json!({"id":"https://github.com/org/repo/pull/12","url":"https://github.com/org/repo/pull/12","number":12,"title":"Ship the board","state":"OPEN","checks":"passed","mergeable":"MERGEABLE","reviewDecision":"REVIEW_REQUIRED"});
    store.save_pr(&child, pr.clone())?;
    let mut merged = pr.clone();
    merged["state"] = json!("MERGED");
    merged["mergedAt"] = json!(store.now()?);
    store.save_pr(&child, merged.clone())?;
    store.save_pr(&child, merged)?;
    for (id, kind, text) in [
        ("question", "question", "Choose a scope"),
        ("failure", "error", "Backend unavailable"),
    ] {
        store.event(&json!({"threadId":child,"kind":"item","item":{"id":id,"threadId":child,"kind":kind,"state":"pending","text":text,"request":{"id":id,"question":true,"questions":[{"id":"q1","question":"Which workspace?","options":[]}]}}}))?;
    }
    store.patch(json!({"id":child,"placement":"retired"}))?;
    let all = events(&store)?;
    for event in &all {
        let parts = event["parts"].as_array().unwrap();
        assert!(parts.len() >= 3, "missing actor, verb, or object: {event}");
        assert!(parts[0]["kind"] == "thread" || parts[0]["label"] == "you");
        for part in parts {
            assert!(!part["label"].as_str().unwrap().trim().is_empty());
        }
        assert_eq!(parts[1]["kind"], "text");
        let source_exists = if let Some(item) = event["itemId"].as_str() {
            store.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM items WHERE thread_id=?1 AND id=?2)",
                params![event["recordThreadId"].as_str(), item],
                |row| row.get::<_, bool>(0),
            )?
        } else {
            store.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM journal WHERE thread_id=?1 AND id=?2)",
                params![
                    event["recordThreadId"].as_str(),
                    event["journalId"].as_i64()
                ],
                |row| row.get::<_, bool>(0),
            )?
        };
        assert!(source_exists, "missing source: {event}");
    }
    for kind in [
        "created",
        "spawn",
        "move",
        "retire",
        "pr_open",
        "pr_merge",
        "milestone",
        "question",
    ] {
        assert!(
            all.iter().any(|event| event["kind"] == kind),
            "missing {kind}: {all:?}"
        );
    }
    assert_eq!(
        all.iter()
            .filter(|event| event["kind"] == "pr_merge")
            .count(),
        1
    );
    for (kind, state) in [("pr_open", "OPEN"), ("pr_merge", "MERGED")] {
        let event = all.iter().find(|event| event["kind"] == kind).unwrap();
        assert_eq!(event["parts"][2]["state"], state);
    }
    let spawn = all.iter().find(|event| event["kind"] == "spawn").unwrap();
    assert_eq!(spawn["actorThread"]["id"], parent);
    assert_eq!(spawn["parts"][2]["id"], child);
    assert_eq!(spawn["parts"][2]["itemId"], "first-request");
    assert_eq!(spawn["parts"][4]["id"], warp.id);
    assert_eq!(spawn["recordThreadId"], child);
    let recorded = all
        .iter()
        .find(|event| event["kind"] == "milestone")
        .unwrap();
    assert_eq!(recorded["parts"][2]["id"], milestone["id"]);
    assert_eq!(recorded["parts"][2]["threadId"], child);
    let question = all
        .iter()
        .find(|event| event["kind"] == "question")
        .unwrap();
    assert_eq!(question["itemId"], "question");
    assert_eq!(question["parts"][2]["label"], "Which workspace?");
    assert!(!all.iter().any(|event| event["kind"] == "failure"));
    assert!(
        !all.iter()
            .any(|event| event["kind"] == "created" && event["recordThreadId"] == child)
    );
    let created = all
        .iter()
        .find(|event| event["kind"] == "created" && event["recordThreadId"] == parent)
        .unwrap();
    assert_eq!(created["actorThread"]["id"], parent);
    assert_eq!(created["parts"][2]["label"], "itself");
    let retired = all.iter().find(|event| event["kind"] == "retire").unwrap();
    assert_eq!(retired["actorThread"]["id"], parent);
    assert_eq!(retired["parts"][2]["id"], child);
    let moved = all.iter().find(|event| event["kind"] == "move").unwrap();
    assert_eq!(moved["actorThread"]["id"], parent);
    assert_eq!(moved["parts"][2]["id"], child);
    assert_eq!(moved["parts"][4]["id"], destination.id);
    assert_eq!(moved["parts"][3]["label"], "to");
    let opened = all.iter().find(|event| event["kind"] == "pr_open").unwrap();
    assert_eq!(opened["parts"][2]["url"], pr["url"]);
    store.detach_pr(&child, pr["url"].as_str().unwrap())?;
    assert_eq!(
        events(&store)?
            .iter()
            .filter(|event| event["kind"] == "pr_open")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn git_rows_and_the_reason_a_need_resolved_reach_the_board() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = create(&mut store, "Worker")?;
    store.save_pr(&worker, json!({"id":PR,"url":PR,"number":7,"title":"Fan out the board","state":"OPEN","checks":"passed","mergeable":"MERGEABLE","reviewDecision":"REVIEW_REQUIRED"}))?;
    let journal = |store: &Store, kind: &str, text: &str, data: Value| {
        store.conn.execute(
            "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,?2,?3,?4)",
            params![worker, kind, text, data.to_string()],
        )
    };
    journal(
        &store,
        "commit",
        "Commit a1b2c3d4e5: Fan out the board",
        json!({"oid":"a1b2c3d4e5f6a7b8c9d0","subject":"Fan out the board"}),
    )?;
    journal(
        &store,
        "worktree",
        "Creating worktree work at /tmp/work",
        json!({"requestId":"r1","cwd":"/tmp","destination":"/tmp/work","branch":"work"}),
    )?;
    journal(
        &store,
        "worktree",
        "Worktree ready on work",
        json!({"cwd":"/tmp/work","repository":"/tmp/.git","branch":"work","head":"a1b2c3d4e5f6a7b8c9d0","dirty":false,"observedAt":""}),
    )?;
    journal(
        &store,
        "merge",
        "Queued on the merge queue",
        json!({"url":PR,"method":"--squash","outcome":"queued"}),
    )?;
    journal(
        &store,
        "merge",
        "Merged",
        json!({"url":PR,"method":"--squash","outcome":"merged"}),
    )?;
    journal(
        &store,
        "resolved",
        "Resolved Needs you item: pr_merged",
        json!({"id":"need-1","title":"Merge #7","url":PR,"resolution":"pr_merged","actorKind":"system","actorThread":null}),
    )?;
    let all = events(&store)?;
    let labels = |kind: &str| -> Vec<Vec<String>> {
        all.iter()
            .filter(|event| event["kind"] == kind)
            .map(|event| {
                event["parts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|part| part["label"].as_str().unwrap().to_owned())
                    .collect()
            })
            .collect()
    };
    let commit = labels("commit");
    assert_eq!(commit.len(), 1, "one commit row: {all:?}");
    assert_eq!(commit[0][1], "committed");
    assert_eq!(commit[0][2], "a1b2c3d4e5 Fan out the board");
    let worktree = labels("worktree");
    assert_eq!(worktree.len(), 1, "the ready row only: {all:?}");
    assert_eq!(worktree[0][1..], ["checked out", "work"]);
    let merge = labels("merge");
    assert_eq!(
        merge.len(),
        1,
        "queued shows; the merge itself is the poller's row: {all:?}"
    );
    assert_eq!(merge[0][1..], ["queued", "#7"]);
    let merged = all.iter().find(|event| event["kind"] == "merge").unwrap();
    assert_eq!(merged["parts"][2]["title"], "Fan out the board");
    for event in all.iter().filter(|event| {
        matches!(
            event["kind"].as_str(),
            Some("commit" | "worktree" | "merge")
        )
    }) {
        assert_eq!(
            event["actorThread"]["id"], worker,
            "the thread itself is the actor: {event}"
        );
        assert_eq!(event["recordThreadId"], worker);
        if event["kind"] != "merge" {
            assert_eq!(event["parts"][2]["threadId"], worker);
        }
    }
    let resolved = labels("resolved");
    assert_eq!(resolved[0][1..], ["resolved", "Merge #7", "merged"]);
    Ok(())
}

#[test]
fn plan_delegation_is_one_spawn_with_source_request_and_warp() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, "Planner")?;
    let plan = store.create_plan(
        &owner,
        json!({"name":"Work","overview":"Task","plan":"Build"}),
    )?;
    let result = store.delegate_plan(&owner, serde_json::from_value(json!({"plan":plan["id"],"revision":plan["revision"],"prompt":"Continue","relationship":"child"}))?)?;
    let all = events(&store)?;
    let spawned: Vec<_> = all
        .iter()
        .filter(|event| event["kind"] == "spawn")
        .collect();
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0]["actorThread"]["id"], owner);
    assert_eq!(spawned[0]["parts"][2]["id"], result["thread"]["id"]);
    assert_eq!(spawned[0]["parts"][2]["itemId"], result["requestId"]);
    assert_eq!(spawned[0]["parts"][4]["id"], result["thread"]["warp"]);
    assert_eq!(
        status_board::stats(&store.conn, None, None)?["workersSpawnedToday"],
        1
    );
    Ok(())
}

#[test]
fn creation_resolves_actors_and_collapses_top_level_plan_provenance() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, "Creator")?;
    let child = create(&mut store, "Child")?;
    let warp = store.create_warp("Work")?;
    store.assign_warp(&owner, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &owner)?;
    let plan = store.create_plan(
        &owner,
        json!({"name":"Work","overview":"Task","plan":"Build"}),
    )?;
    let result = store.delegate_plan(&owner, serde_json::from_value(json!({"plan":plan["id"],"revision":plan["revision"],"prompt":"Continue","relationship":"top_level"}))?)?;
    let independent = result["thread"]["id"].as_str().unwrap();
    assert!(store.thread(independent)?.parent.is_none());
    let all = events(&store)?;
    for thread in [owner.as_str(), child.as_str()] {
        let created = all
            .iter()
            .find(|event| event["kind"] == "created" && event["recordThreadId"] == thread)
            .unwrap();
        assert_eq!(created["parts"][2]["id"], thread);
        assert_eq!(created["actorThread"]["id"], owner);
        assert_eq!(created["parts"][0]["kind"], "thread");
    }
    assert!(
        !all.iter()
            .any(|event| event["kind"] == "created" && event["recordThreadId"] == independent)
    );
    let spawned = all.iter().find(|event| event["kind"] == "spawn").unwrap();
    assert_eq!(spawned["actorThread"]["id"], owner);
    assert_eq!(spawned["parts"][2]["id"], independent);
    assert_eq!(spawned["parts"][2]["itemId"], result["requestId"]);
    Ok(())
}

#[test]
fn activity_labels_stay_nonempty_and_only_explicit_actors_move_or_retire() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let actor = create(&mut store, "Actor")?;
    let thread = create(&mut store, "Subject")?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.title',' ') WHERE id=?1",
        [&thread],
    )?;
    for (kind, data) in [
        (
            "warp",
            json!({"warp":"warp-id","warpName":" ","actorThread":actor}),
        ),
        (
            "settings",
            json!({"placement":"retired","actorThread":actor}),
        ),
        ("milestone", json!({"id":"result","title":" "})),
        (
            "pr",
            json!({"url":"https://github.com/org/repo/pull/1","number":1,"title":" ","state":"OPEN"}),
        ),
    ] {
        store.journal(&thread, kind, "Source", data)?;
    }
    for kind in ["question", "error"] {
        store.event(&json!({"threadId":thread,"kind":"item","item":{"id":kind,"threadId":thread,"kind":kind,"state":"complete","text":" ","request":{"id":kind,"question":true,"questions":[{"id":"q1","question":" "}]}}}))?;
    }
    for event in events(&store)? {
        for link in event["parts"].as_array().unwrap() {
            assert!(!link["label"].as_str().unwrap().trim().is_empty());
        }
        if ["move", "retire"].contains(&event["kind"].as_str().unwrap()) {
            assert_eq!(event["actorThread"]["id"], actor);
            assert_eq!(event["parts"][2]["id"], thread);
            assert_eq!(event["parts"][2]["title"], thread);
            assert!(event["parts"][2]["label"].as_str().unwrap().chars().count() <= 27);
        }
    }
    Ok(())
}

#[test]
fn lifecycle_changes_record_once_including_family_and_saved_retirement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, "Parent")?;
    let child = create(&mut store, "Child")?;
    let first = store.create_warp("First")?;
    let second = store.create_warp("Second")?;
    store.assign_warp(&parent, Some(&first.id))?;
    store.assign_warp(&child, Some(&first.id))?;
    store.delegate(&child, &parent)?;
    store.assign_warp(&parent, Some(&second.id))?;
    store.assign_warp(&parent, Some(&second.id))?;
    let moves: Vec<_> = events(&store)?
        .into_iter()
        .filter(|event| event["kind"] == "move" && event["parts"][4]["id"] == second.id)
        .collect();
    assert_eq!(moves.len(), 2);
    let mut thread = store.thread(&child)?;
    thread.delegation = Some(crate::model::Delegation::ResultReady);
    store.save_thread(&thread)?;
    store.finish_delegation(&child, Some(&parent))?;
    store.patch(json!({"id":parent,"placement":"retired","title":"Retired parent"}))?;
    store.patch(json!({"id":parent,"placement":"retired"}))?;
    assert_eq!(
        events(&store)?
            .iter()
            .filter(|event| event["kind"] == "retire")
            .count(),
        2
    );
    store.assign_warp(&parent, None)?;
    let unwarped: Vec<_> = events(&store)?
        .into_iter()
        .filter(|event| event["kind"] == "move" && event["parts"][4]["kind"] == "text")
        .collect();
    assert_eq!(unwarped.len(), 2);
    for event in unwarped {
        assert_eq!(event["parts"][2]["id"], event["recordThreadId"]);
        assert_eq!(event["parts"][3]["label"], "to");
        assert!(event["warp"].is_null());
        assert_eq!(event["parts"][4]["label"], "Unwarped threads");
    }
    Ok(())
}

#[test]
fn dissolving_a_warp_records_one_entry_with_its_name_and_counts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, "Chief")?;
    let warp = store.create_warp("River Pilot cloud harness")?;
    let members = (0..3)
        .map(|index| create(&mut store, &format!("Worker {index}")))
        .collect::<Result<Vec<_>>>()?;
    for id in &members {
        store.assign_warp(id, Some(&warp.id))?;
    }
    for id in &members[..2] {
        store.patch(json!({"id":id,"placement":"retired"}))?;
    }
    let before = events(&store)?.len();
    let released = store.with_journal_actor(JournalActor::Thread(chief.clone()), |store| {
        store.delete_warp(&warp.id)
    })?;
    assert_eq!(released.len(), 3);
    let after = events(&store)?;
    assert_eq!(after.len(), before + 1);
    let event = &after[0];
    assert_eq!(event["kind"], "dissolve");
    assert_eq!(event["recordThreadId"], chief);
    assert_eq!(event["parts"][0]["id"], chief);
    assert_eq!(event["parts"][1]["label"], "dissolved");
    assert_eq!(event["parts"][2]["title"], "River Pilot cloud harness");
    assert_eq!(event["parts"][2]["id"], warp.id);
    assert_eq!(event["parts"][3]["label"], "(3 threads, 2 retired)");

    let solo = store.create_warp("Solo")?;
    store.assign_warp(&chief, Some(&solo.id))?;
    let before = events(&store)?.len();
    store.with_journal_actor(JournalActor::Human, |store| store.delete_warp(&solo.id))?;
    let after = events(&store)?;
    assert_eq!(after.len(), before + 1);
    let event = &after[0];
    assert_eq!(event["kind"], "dissolve");
    assert!(event["recordThreadId"].is_null());
    assert_eq!(event["actorKind"], "human");
    assert_eq!(event["parts"][0]["label"], "you");
    assert_eq!(event["parts"][2]["title"], "Solo");
    assert_eq!(event["parts"][3]["label"], "(1 thread, 0 retired)");

    assert!(store.delete_warp(&solo.id)?.is_empty());
    assert_eq!(events(&store)?.len(), after.len());
    Ok(())
}

#[test]
fn cursor_orders_timestamp_ties_and_preserves_pages_during_new_inserts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "History")?;
    store.conn.execute("DELETE FROM journal", [])?;
    for index in 1..=5 {
        store.conn.execute("INSERT INTO journal(at,thread_id,kind,text,data) VALUES(?1,?2,'created','Created','{}')", params!["2026-10-21T00:00:00.000Z",id])?;
        store.conn.execute("INSERT INTO items VALUES(?1,?2,?3,?4)", params![id,format!("q{index}"),json!({"id":format!("q{index}"),"kind":"question","threadId":id,"text":"Choose","at":"2026-10-20T17:00:00-07:00"}).to_string(),index])?;
    }
    let expected: Vec<_> = events(&store)?
        .iter()
        .map(|event| event["id"].clone())
        .collect();
    let mut cursor = None;
    let mut collected = Vec::new();
    loop {
        let page = status_board::page(
            &store.conn,
            &store.host,
            &Query {
                before: cursor,
                limit: Some(3),
                ..Default::default()
            },
        )?;
        collected.extend(
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|event| event["id"].clone()),
        );
        cursor = serde_json::from_value::<Option<Cursor>>(page["before"].clone())?;
        if cursor.is_none() {
            break;
        }
        if collected.len() == 3 {
            store.journal(&id, "created", "Newer", json!({}))?;
        }
    }
    assert_eq!(collected, expected);
    assert!(
        status_board::page(
            &store.conn,
            &store.host,
            &Query {
                before: Some(Cursor {
                    at: "not a date".into(),
                    source: 0,
                    id: 1
                }),
                limit: None,
                ..Default::default()
            }
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn a_hosts_page_lists_settled_prs_only_for_the_urls_the_hub_holds_open() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, "Parent")?;
    let url = |n: u32| format!("https://github.com/org/repo/pull/{n}");
    for n in 1..=3 {
        store.save_pr(&parent,json!({"id":format!("pr{n}"),"url":url(n),"number":n,"state":"MERGED","mergedAt":store.now()?}))?;
    }
    let settled =
        |open: Option<Vec<String>>| -> Result<Vec<String>> {
            let query = Query {
                local: true,
                open,
                ..Default::default()
            };
            Ok(status_board::page(&store.conn, &store.host, &query)?["stats"]["details"]["settled"]
            .as_array()
            .unwrap()
            .iter()
            .map(|done| done[0].as_str().unwrap().to_owned())
            .collect())
        };
    assert_eq!(
        settled(None)?.len(),
        3,
        "an older hub gets every settled PR"
    );
    assert_eq!(settled(Some(vec![url(2), url(9)]))?, [url(2)]);
    assert!(
        settled(Some(Vec::new()))?.is_empty(),
        "a hub with nothing open gets nothing"
    );
    Ok(())
}

#[test]
fn stats_count_active_threads_pending_questions_and_local_day_results() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, "Parent")?;
    let child = create(&mut store, "Child")?;
    let warp = store.create_warp("Work")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.record_spawn(&parent, &child, "request")?;
    store.event(&json!({"threadId":parent,"kind":"status","status":"running"}))?;
    store.event(&json!({"threadId":child,"kind":"item","item":{"id":"question","threadId":child,"kind":"question","state":"pending","text":"Choose"}}))?;
    store.event(&json!({"threadId":child,"kind":"status","status":"waiting"}))?;
    store.save_pr(&parent,json!({"id":"pr1","url":"https://github.com/org/repo/pull/1","number":1,"state":"OPEN","checks":"passed","mergeable":"MERGEABLE","reviewDecision":"REVIEW_REQUIRED"}))?;
    store.save_pr(&parent,json!({"id":"pr2","url":"https://github.com/org/repo/pull/2","number":2,"state":"MERGED","mergedAt":store.now()?}))?;
    let mut actual = status_board::stats(&store.conn, None, None)?;
    let details = actual.as_object_mut().unwrap().remove("details").unwrap();
    assert_eq!(
        details["running"],
        json!([{"kind":"thread","id":parent,"threadId":parent,"title":"Parent","label":"Parent","status":"running","warp":warp}])
    );
    assert_eq!(
        details["waiting"],
        json!([{"kind":"thread","id":child,"threadId":child,"title":"Child","label":"Child","status":"waiting","warp":null}])
    );
    assert_eq!(details["prs"].as_array().unwrap().len(), 1);
    assert_eq!(details["prs"][0]["owner"]["id"], parent);
    assert_eq!(details["prs"][0]["green"], true);
    assert_eq!(
        actual,
        json!({"threads":{"running":1,"waiting":1,"idle":0,"failed":0},"warpsActive":1,"prs":{"open":1,"green":1,"awaitingApproval":1,"rateLimited":0},"questionsPending":1,"workersSpawnedToday":1,"prsMergedToday":1})
    );
    store.conn.execute(
        "UPDATE journal SET at='2000-01-01T00:00:00Z' WHERE kind IN ('spawn','merged')",
        [],
    )?;
    let actual = status_board::stats(&store.conn, None, None)?;
    assert_eq!(actual["workersSpawnedToday"], 0);
    assert_eq!(actual["prsMergedToday"], 0);
    Ok(())
}

#[test]
fn waiting_counts_each_pending_question_thread_once_regardless_of_status() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let idle = create(&mut store, "Idle question")?;
    let running = create(&mut store, "Running question")?;
    let waiting = create(&mut store, "Waiting question")?;
    let waiting_without_question = create(&mut store, "Waiting without question")?;
    let retired = create(&mut store, "Retired question")?;
    let answered = create(&mut store, "Answered question")?;
    for (thread, status) in [
        (&running, "running"),
        (&waiting, "waiting"),
        (&waiting_without_question, "waiting"),
    ] {
        store.event(&json!({"threadId":thread,"kind":"status","status":status}))?;
    }
    for thread in [&idle, &running, &waiting, &retired] {
        for id in ["first", "second"] {
            store.event(&json!({"threadId":thread,"kind":"item","item":{"id":id,"threadId":thread,"kind":"question","state":"pending","text":"Choose","request":{"id":id,"question":true,"questions":[{"id":"q1","question":"Choose"}]}}}))?;
        }
    }
    store.event(&json!({"threadId":answered,"kind":"item","item":{"id":"answered","threadId":answered,"kind":"question","state":"complete","text":"Choose"}}))?;
    store.patch(json!({"id":retired,"placement":"retired"}))?;
    let actual = status_board::stats(&store.conn, None, None)?;
    assert_eq!(
        actual["threads"],
        json!({"running":0,"waiting":4,"idle":1,"failed":0})
    );
    assert_eq!(actual["questionsPending"], 6);
    store.set_delegate(&answered, true)?;
    let state = store.state(&answered, Default::default())?;
    assert_eq!(state["stats"], actual);
    Ok(())
}

#[test]
#[ignore = "requires an indexed, isolated large-store snapshot in RIVER_PILOT_STATUS_BENCH_ROOT"]
fn large_store_page_benchmark() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var("RIVER_PILOT_STATUS_BENCH_ROOT")?);
    let host = fs_err::read_to_string(root.join("remote-control-host-id"))?;
    let mut samples = Vec::new();
    for _ in 0..20 {
        let started = std::time::Instant::now();
        let page = status_board::read(&root, host.trim(), &Query::default())?;
        assert_eq!(page["events"].as_array().unwrap().len(), 100);
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    let result = json!({"bytes":fs_err::metadata(root.join("threads.sqlite"))?.len(),"pageWithStatsMs":samples});
    fs_err::write(
        root.join("rust-benchmark.json"),
        serde_json::to_string_pretty(&result)?,
    )?;
    println!("{result}");
    Ok(())
}

#[test]
fn feed_queries_seek_sparse_indexes_without_scanning_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Large history")?;
    store.conn.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000) INSERT INTO items SELECT ?1,cast(x AS TEXT),json_object('kind','assistant','text',?2,'at','2026-01-01T00:00:00Z'),x FROM n", params![id,"x".repeat(1024)])?;
    store.conn.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000) INSERT INTO journal(thread_id,kind,text,data) SELECT ?1,'command','Command','{}' FROM n", [&id])?;
    for source in [0, 1] {
        let mut statement = store.conn.prepare(&status_board::page_sql(source))?;
        statement
            .query_map(
                &params![
                    "9999-12-31T23:59:59Z",
                    1,
                    i64::MAX,
                    101,
                    store.host,
                    store.host
                ][..5 + usize::from(source == 0)],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(statement.get_status(StatementStatus::FullscanStep), 0);
        assert_eq!(statement.get_status(StatementStatus::Sort), 0);
        assert!(statement.get_status(StatementStatus::VmStep) < 200);
    }
    let mut warp = store.conn.prepare(&status_board::warp_sql())?;
    let result = warp
        .query_map(params![id, "9999-12-31T23:59:59Z", 0, i64::MAX], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert!(result.is_empty());
    assert_eq!(warp.get_status(StatementStatus::FullscanStep), 0);
    assert_eq!(warp.get_status(StatementStatus::Sort), 0);
    assert!(warp.get_status(StatementStatus::VmStep) < 100);
    Ok(())
}

#[test]
fn thread_chips_use_current_warp_while_move_chips_keep_the_recorded_destination() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, "Warp history")?;
    let first = store.create_warp("First")?;
    let second = store.create_warp("Second")?;
    for (warp, accent) in [(&first, "#ff8800"), (&second, "#8844ff")] {
        store.style_warp(
            &warp.id,
            WarpStyle {
                accent: Some(accent.into()),
                ..WarpStyle::default()
            },
            false,
        )?;
    }
    let resident = create(&mut store, "First warp member")?;
    store.assign_warp(&resident, Some(&first.id))?;
    store.record_milestone(&thread, &json!({"title":"Before assignment","area":"board","kind":"feature","state":"completed","evidence":["result"],"revision":0}))?;
    store.assign_warp(&thread, Some(&first.id))?;
    store.record_milestone(&thread, &json!({"title":"In first warp","area":"board","kind":"feature","state":"completed","evidence":["result"],"revision":0}))?;
    store.assign_warp(&thread, Some(&second.id))?;
    for event in events(&store)?
        .iter()
        .filter(|event| event["kind"] == "milestone")
    {
        assert!(event.get("warp").is_none());
        assert_eq!(event["parts"][0]["title"], "Warp history");
        assert_eq!(event["parts"][0]["status"], "idle");
        assert_eq!(event["parts"][0]["warp"]["id"], second.id);
        assert_eq!(event["parts"][0]["warp"]["name"], second.name);
        assert_eq!(event["parts"][0]["warp"]["color"], second.color);
        assert_eq!(event["parts"][0]["warp"]["style"]["accent"], "#8844ff");
    }
    let moves: Vec<_> = events(&store)?
        .into_iter()
        .filter(|event| event["kind"] == "move" && event["recordThreadId"] == thread)
        .collect();
    for (event, warp, accent) in [
        (&moves[0], &second, "#8844ff"),
        (&moves[1], &first, "#ff8800"),
    ] {
        let chip = &event["parts"][4];
        assert_eq!(chip["id"], warp.id);
        assert_eq!(chip["warp"]["id"], warp.id);
        assert_eq!(chip["warp"]["color"], warp.color);
        assert_eq!(chip["warp"]["style"]["accent"], accent);
    }
    store.assign_warp(&thread, None)?;
    assert!(
        events(&store)?
            .iter()
            .filter(|event| event["recordThreadId"] == thread)
            .all(|event| event["parts"][0]["warp"].is_null())
    );
    Ok(())
}

fn hundred_event_fixture(store: &mut Store) -> Result<()> {
    let chief = Uuid::from_u128(1).to_string();
    create_with_id(
        store,
        &chief,
        "Chief of Staff — coordinate projects and resolve blockers",
    )?;
    let mut records = Vec::new();
    for group in 0..5 {
        for reviewer in 0..3 {
            let id = Uuid::from_u128(100 + group * 3 + reviewer).to_string();
            create_with_id(
                store,
                &id,
                &format!(
                    "Review {group}.{reviewer}: check the full implementation and regression coverage"
                ),
            )?;
            let mut thread = store.thread(&id)?;
            thread.role = Some(crate::model::Role::Reviewer {
                author: chief.clone(),
            });
            thread.placement = crate::model::Placement::Retired;
            store.save_thread(&thread)?;
            for (kind, data) in [
                ("created", json!({"actorThread":chief})),
                (
                    "warp",
                    json!({"actorThread":chief,"warp":"ci","warpName":"CI"}),
                ),
                (
                    "spawn",
                    json!({"actorThread":chief,"warp":"ci","warpName":"CI"}),
                ),
                ("settings", json!({"placement":"retired"})),
            ] {
                records.push((id.clone(), kind, data));
            }
        }
        let id = Uuid::from_u128(10 + group).to_string();
        create_with_id(
            store,
            &id,
            &format!("Worker {group} — implement and validate the complete feature"),
        )?;
        for (kind, data) in [
            ("created", json!({"actorThread":chief})),
            (
                "warp",
                json!({"actorThread":chief,"warp":"ci","warpName":"CI"}),
            ),
            (
                "spawn",
                json!({"actorThread":chief,"warp":"ci","warpName":"CI","itemId":format!("request-{group}")}),
            ),
            (
                "pr",
                json!({"actorThread":id,"url":format!("https://github.com/org/repo/pull/{}",group+1),"number":group+1,"state":"OPEN","title":"Ship the completed change"}),
            ),
            (
                "merged",
                json!({"actorKind":"system","actorThread":null,"url":format!("https://github.com/org/repo/pull/{}",group+1),"number":group+1,"title":"Ship the completed change"}),
            ),
            (
                "milestone",
                json!({"actorThread":Uuid::from_u128(100 + group * 3).to_string(),"id":format!("verdict-{group}"),"title":"Reviewed the change"}),
            ),
            (
                "question",
                json!({"id":format!("question-{group}"),"text":"Choose the release target","request":{"questions":[{"question":"Choose the release target"}]}}),
            ),
            (
                "error",
                json!({"id":format!("failure-{group}"),"text":"Check failed"}),
            ),
        ] {
            records.push((id.clone(), kind, data));
        }
    }
    for (id, name, color) in [("ci", "CI", 0), ("planning", "Planning", 2)] {
        store.conn.execute(
            "INSERT INTO warps(id,body) VALUES(?1,?2)",
            params![id, json!({"id":id,"name":name,"color":color}).to_string()],
        )?;
    }
    store.conn.execute("UPDATE threads SET body=json_set(body,'$.warp',CASE WHEN id=?1 THEN 'planning' ELSE 'ci' END)", [&chief])?;
    store.conn.execute("DELETE FROM journal", [])?;
    store.conn.execute("DELETE FROM items", [])?;
    assert_eq!(records.len(), 100);
    for (index, (thread, kind, mut data)) in records.into_iter().enumerate() {
        let at = format!("2026-10-21T12:{:02}:{:02}.000Z", index / 60, index % 60);
        if kind == "question" || kind == "error" {
            data["kind"] = json!(kind);
            data["at"] = json!(at);
            data["threadId"] = json!(thread);
            store.conn.execute(
                "INSERT INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)",
                params![
                    thread,
                    data["id"].as_str(),
                    data.to_string(),
                    index as i64 + 1
                ],
            )?;
        } else {
            store.conn.execute(
                "INSERT INTO journal(id,at,thread_id,kind,text,data) VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    index as i64 + 1,
                    at,
                    thread,
                    kind,
                    format!("Fixture {kind}"),
                    data.to_string()
                ],
            )?;
        }
    }
    Ok(())
}

#[test]
fn collapses_a_hundred_lifecycle_records_to_twenty_five_useful_rows_before_pagination() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    hundred_event_fixture(&mut store)?;
    let expected = events(&store)?;
    assert_eq!(expected.len(), 25);
    assert!(!expected.iter().any(|event| event["kind"] == "failure"));
    for kind in ["spawn", "pr_open", "pr_merge", "milestone", "question"] {
        assert_eq!(
            expected
                .iter()
                .filter(|event| event["kind"] == kind)
                .count(),
            5,
            "{kind}"
        );
    }
    let mut actual = Vec::new();
    let mut before = None;
    loop {
        let page = status_board::page(
            &store.conn,
            &store.host,
            &Query {
                before,
                limit: Some(4),
                ..Default::default()
            },
        )?;
        let batch = page["events"].as_array().unwrap();
        assert!(!batch.is_empty());
        actual.extend(batch.iter().cloned());
        before = serde_json::from_value(page["before"].clone())?;
        if before.is_none() {
            break;
        }
        assert_eq!(page["before"], batch.last().unwrap()["cursor"]);
    }
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn chip_labels_use_the_first_clause_and_bound_unicode_without_losing_titles() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    for (index, (title, label)) in [
        ("Chief of Staff — coordinate projects", "Chief of Staff"),
        ("Reviewer: inspect all changes", "Reviewer"),
        ("Worker (all packages)", "Worker"),
        (
            "审查审查审查审查审查审查审查审查审查审查审查审查审查审查审查审查审查",
            "审查审查审查审查审查审查审查审查审查审查审查审查审查…",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let id = Uuid::from_u128(1000 + index as u128).to_string();
        create_with_id(&mut store, &id, title)?;
        store.journal(
            &id,
            "milestone",
            "Recorded",
            json!({"actorThread":id,"id":id,"title":"Result"}),
        )?;
        let page = events(&store)?;
        let record = page
            .iter()
            .find(|event| event["kind"] == "milestone" && event["recordThreadId"] == id)
            .unwrap();
        assert_eq!(record["actorThread"]["label"], label);
        assert_eq!(record["actorThread"]["title"], title);
        assert!(label.chars().count() <= 27);
    }
    Ok(())
}

#[test]
fn hundred_event_fixture_has_no_actorless_or_oversized_chip_lines() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    hundred_event_fixture(&mut store)?;
    let visible = events(&store)?;
    let actorless = visible
        .iter()
        .filter(|event| {
            event["parts"][0]["kind"] != "thread" && event["parts"][0]["label"] != "you"
        })
        .count();
    let oversized = visible
        .iter()
        .filter(|event| {
            event["parts"].as_array().unwrap().iter().any(|part| {
                let length = part["label"].as_str().unwrap().chars().count();
                match part["kind"].as_str().unwrap() {
                    "thread" => length + 1 > 28,
                    "pr" | "warp" => length > 28,
                    "text" => false,
                    other => panic!("Unsupported part kind {other}"),
                }
            })
        })
        .count();
    assert_eq!(actorless, 0);
    assert_eq!(oversized, 0);
    store
        .conn
        .execute("UPDATE threads SET body=json_remove(body,'$.role')", [])?;
    let all = events(&store)?;
    let retired: Vec<_> = all
        .iter()
        .filter(|event| event["kind"] == "retire")
        .collect();
    assert_eq!(retired.len(), 15);
    let self_retired = retired
        .iter()
        .filter(|event| event["parts"][2]["label"] == "itself")
        .count();
    assert_eq!(self_retired, 0);
    assert!(
        retired
            .iter()
            .all(|event| event["parts"][0]["id"] == Uuid::from_u128(1).to_string())
    );
    println!(
        "100-event fixture: {} visible rows, {actorless} actorless lines, {oversized} oversized-chip lines, {self_retired}/{} retired-itself fallbacks (including filtered reviewer retirements)",
        visible.len(),
        retired.len()
    );
    Ok(())
}

#[test]
fn retirement_prefers_request_caller_then_spawner_then_self() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, "Chief of Staff")?;
    let caller = create(&mut store, "Current caller")?;
    let child = create(&mut store, "Worker")?;
    store.record_spawn(&chief, &child, "spawn-request")?;
    store.conn.execute("INSERT INTO requests(id,thread_id,body) VALUES('current',?1,?2)", params![child,json!({"id":"current","threadId":child,"state":"active","caller":{"kind":"thread","thread":caller}}).to_string()])?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.requestId','current') WHERE id=?1",
        [&child],
    )?;
    store.patch(json!({"id":child,"placement":"retired"}))?;
    let retirement = || -> Result<Value> {
        Ok(events(&store)?
            .into_iter()
            .find(|event| event["kind"] == "retire")
            .unwrap())
    };
    assert_eq!(retirement()?["parts"][0]["id"], caller);
    store.conn.execute("UPDATE requests SET body=json_set(body,'$.caller',json('{\"kind\":\"user\"}')) WHERE id='current'", [])?;
    assert_eq!(retirement()?["parts"][0]["label"], "you");
    assert_eq!(retirement()?["parts"][2]["id"], child);
    store.conn.execute("DELETE FROM requests", [])?;
    assert_eq!(retirement()?["parts"][0]["id"], chief);
    store
        .conn
        .execute("DELETE FROM journal WHERE kind='spawn'", [])?;
    assert_eq!(retirement()?["parts"][0]["id"], child);
    assert_eq!(retirement()?["parts"][2]["label"], "itself");
    Ok(())
}

#[test]
fn text_objects_are_bounded_plain_text_with_full_titles_and_pr_evidence() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, "Recording thread")?;
    let title = "Extensive measured result ".repeat(8);
    let pr = "https://github.com/org/repo/pull/11119";
    store.record_milestone(&thread, &json!({"title":title,"area":"board","kind":"feature","state":"completed","evidence":[pr],"revision":0}))?;
    let event = events(&store)?
        .into_iter()
        .find(|event| event["kind"] == "milestone")
        .unwrap();
    assert_eq!(event["parts"][0]["id"], thread);
    assert_eq!(event["parts"][2]["kind"], "text");
    assert_eq!(event["parts"][2]["title"], title);
    assert_eq!(
        event["parts"][2]["label"].as_str().unwrap().chars().count(),
        72
    );
    assert_eq!(event["parts"][3]["kind"], "pr");
    assert_eq!(event["parts"][3]["label"], "#11119");
    assert_eq!(event["parts"][3]["url"], pr);
    Ok(())
}

#[test]
fn green_prs_exclude_drafts_and_conflicts_but_open_prs_keep_drafts_last() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, "PR owner")?;
    for (number, draft, mergeable, state) in [
        (1, true, "MERGEABLE", "CLEAN"),
        (2, false, "MERGEABLE", "DIRTY"),
        (3, false, "CONFLICTING", "UNKNOWN"),
        (4, false, "MERGEABLE", "CLEAN"),
    ] {
        let url = format!("https://github.com/org/repo/pull/{number}");
        store.save_pr(&thread, json!({"id":url,"url":url,"number":number,"title":"Prepared change","state":"OPEN","isDraft":draft,"checks":"passed","mergeable":mergeable,"mergeStateStatus":state}))?;
    }
    let stats = status_board::stats(&store.conn, None, None)?;
    assert_eq!(stats["prs"]["open"], 4);
    assert_eq!(stats["prs"]["green"], 1);
    let prs = stats["details"]["prs"].as_array().unwrap();
    assert_eq!(
        prs.iter()
            .filter(|pr| pr["green"] == true)
            .map(|pr| pr["number"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![4]
    );
    let draft = prs.last().unwrap();
    assert_eq!(draft["number"], 1);
    assert_eq!(draft["label"], "Prepared change (draft)");
    assert_eq!(draft["owner"]["label"], "PR owner");
    Ok(())
}

#[test]
#[ignore = "exports the isolated 100-event screenshot fixture"]
fn export_status_board_fixture() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    hundred_event_fixture(&mut store)?;
    let page = status_board::page(&store.conn, &store.host, &Query::default())?;
    let output = std::env::var("RIVER_PILOT_STATUS_FIXTURE_OUTPUT")?;
    fs_err::write(output, serde_json::to_string_pretty(&page)?)?;
    Ok(())
}

struct Host {
    root: std::path::PathBuf,
    host: String,
    state: Reachability,
    asked: Arc<std::sync::atomic::AtomicUsize>,
    gate: Option<Gate>,
}

/// Holds a host's answer: `arrived` fires when the call reaches it, the host
/// answers once `open` fires, and `answered` fires as it answers.
struct Gate {
    arrived: parking_lot::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    open: parking_lot::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    answered: parking_lot::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[derive(Clone, Copy)]
enum Reachability {
    Answers,
    Offline,
    Hangs,
    Outdated,
    Slow(Duration),
}

impl crate::peers::Session for Host {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            let Request::Workflow {
                operation, input, ..
            } = request
            else {
                anyhow::bail!("unexpected request");
            };
            assert_eq!(operation, "status_activity");
            let query: Query = serde_json::from_value(input.unwrap_or_default())?;
            assert!(query.local, "a peer is asked for its own page only");
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(gate) = &self.gate {
                if let Some(arrived) = gate.arrived.lock().take() {
                    let _ = arrived.send(());
                }
                let open = gate.open.lock().take();
                if let Some(open) = open {
                    let _ = open.await;
                }
            }
            let page = match self.state {
                Reachability::Hangs => std::future::pending().await,
                Reachability::Slow(delay) => {
                    tokio::time::sleep(delay).await;
                    status_board::read(&self.root, &self.host, &query)
                }
                Reachability::Outdated => {
                    let mut page = status_board::read(&self.root, &self.host, &query)?;
                    page.as_object_mut().unwrap().remove("host");
                    Ok(page)
                }
                _ => status_board::read(&self.root, &self.host, &query),
            };
            if let Some(gate) = &self.gate
                && let Some(answered) = gate.answered.lock().take()
            {
                let _ = answered.send(());
            }
            page
        })
    }

    fn connected(&self) -> bool {
        !matches!(self.state, Reachability::Offline)
    }

    fn state(&self) -> Value {
        json!({})
    }
}

fn peer(store: &Store, root: &std::path::Path, name: &str, state: Reachability) -> Arc<Peer> {
    counted_peer(store, root, name, state).0
}

fn counted_peer(
    store: &Store,
    root: &std::path::Path,
    name: &str,
    state: Reachability,
) -> (Arc<Peer>, Arc<std::sync::atomic::AtomicUsize>) {
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let peer = Arc::new(Peer::new(
        store.host.clone(),
        name.into(),
        Arc::new(Host {
            root: root.to_owned(),
            host: store.host.clone(),
            state,
            asked: asked.clone(),
            gate: None,
        }),
    ));
    (peer, asked)
}

/// A host whose answer is held by a `Gate`, with the ends the test drives.
struct GatedPeer {
    peer: Arc<Peer>,
    asked: Arc<std::sync::atomic::AtomicUsize>,
    arrived: tokio::sync::oneshot::Receiver<()>,
    open: tokio::sync::oneshot::Sender<()>,
    answered: tokio::sync::oneshot::Receiver<()>,
}

fn gated_peer(store: &Store, root: &std::path::Path, name: &str) -> GatedPeer {
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (arrive, arrived) = tokio::sync::oneshot::channel();
    let (open, opened) = tokio::sync::oneshot::channel();
    let (answer, answered) = tokio::sync::oneshot::channel();
    let peer = Arc::new(Peer::new(
        store.host.clone(),
        name.into(),
        Arc::new(Host {
            root: root.to_owned(),
            host: store.host.clone(),
            state: Reachability::Answers,
            asked: asked.clone(),
            gate: Some(Gate {
                arrived: parking_lot::Mutex::new(Some(arrive)),
                open: parking_lot::Mutex::new(Some(opened)),
                answered: parking_lot::Mutex::new(Some(answer)),
            }),
        }),
    ));
    GatedPeer {
        peer,
        asked,
        arrived,
        open,
        answered,
    }
}

async fn merged(
    hub: &Store,
    peers: Vec<Arc<Peer>>,
    query: &Query,
    bound: Duration,
) -> Result<Value> {
    let query = Query {
        hosts: true,
        ..query.clone()
    };
    let mut own_query = query.clone();
    if let Some(before) = status_board::host_before(&query, &hub.host) {
        own_query.before = Some(before);
    }
    let own = status_board::page(&hub.conn, &hub.host, &own_query)?;
    let open: Vec<String> = crate::store::rows(
        &hub.conn,
        "SELECT json_quote(json_extract(body,'$.url')) FROM prs WHERE json_extract(body,'$.state')='OPEN'",
        [],
    )?
    .into_iter()
    .filter_map(|url| url.as_str().map(str::to_owned))
    .collect();
    let answers = status_board::ask_peers_settling(&query, open, peers, bound).await;
    Ok(status_board::merge(own, answers, Vec::new(), &query))
}

#[tokio::test]
async fn a_merge_one_host_saw_retires_an_open_copy_another_host_holds() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let hub = Store::open(hub_root.path())?;
    let a_root = tempfile::tempdir()?;
    let mut a = Store::open(a_root.path())?;
    let b_root = tempfile::tempdir()?;
    let mut b = Store::open(b_root.path())?;
    let url = "https://github.com/acme/repo/pull/31";
    let row = |thread: &str, state: &str, checked: chrono::DateTime<chrono::Utc>| json!({"id":url,"url":url,"number":31,"title":"Copied","state":state,"checks":"passed","threadId":thread,"lastCheckedAt":checked.to_rfc3339()});
    let a_thread = create(&mut a, "Holds a stale copy")?;
    let b_thread = create(&mut b, "Saw the merge")?;
    let now = chrono::Utc::now();
    a.conn.execute(
        "INSERT INTO prs VALUES(?1,?2,?3)",
        params![
            url,
            a_thread,
            row(&a_thread, "OPEN", now - chrono::TimeDelta::hours(3)).to_string()
        ],
    )?;
    b.conn.execute(
        "INSERT INTO prs VALUES(?1,?2,?3)",
        params![url, b_thread, row(&b_thread, "MERGED", now).to_string()],
    )?;
    let peers = vec![
        peer(&a, a_root.path(), "a", Reachability::Answers),
        peer(&b, b_root.path(), "b", Reachability::Answers),
    ];
    let page = merged(&hub, peers, &Query::default(), Duration::from_secs(2)).await?;
    assert_eq!(
        page["stats"]["details"]["prs"],
        json!([]),
        "the hub holds no copy, so it asks again with the URL host a lists open"
    );
    assert_eq!(page["stats"]["prs"]["open"], 0);
    Ok(())
}

#[tokio::test]
async fn a_peers_own_open_pr_costs_one_ask_per_kept_page() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let hub = Store::open(hub_root.path())?;
    let a_root = tempfile::tempdir()?;
    let mut a = Store::open(a_root.path())?;
    let thread = create(&mut a, "Owns an open PR")?;
    a.save_pr(&thread, json!({"id":"pr40","url":"https://github.com/acme/repo/pull/40","number":40,"state":"OPEN","checks":"passed"}))?;
    let (a_peer, asked) = counted_peer(&a, a_root.path(), "a", Reachability::Answers);
    for _ in 0..3 {
        let page = merged(
            &hub,
            vec![a_peer.clone()],
            &Query::default(),
            Duration::from_secs(2),
        )
        .await?;
        assert_eq!(page["stats"]["prs"]["open"], 1);
    }
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the first reload asks again with the URL it learned; later ones reuse the kept page"
    );
    Ok(())
}

#[tokio::test]
async fn a_busy_peer_answers_once_while_the_window_reloads_and_catches_up_on_the_hub() -> Result<()>
{
    let (_hub_root, hub, vm_root, vm, _chief, worker) = two_hosts()?;
    for minute in 11..41 {
        vm.conn.execute(
            "INSERT INTO journal(at,thread_id,kind,text,data) VALUES(?1,?2,'milestone','Result',?3)",
            params![
                format!("2026-11-03T20:{minute:02}:00.000Z"),
                worker,
                json!({"id":format!("m{minute}"),"title":format!("Step {minute}")}).to_string()
            ],
        )?;
    }
    let (vm_peer, asked) = counted_peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers);
    let asks = || asked.load(std::sync::atomic::Ordering::SeqCst);
    let clock = status_board::stop_peer_page_clock();
    for _ in 0..5 {
        reload_and_catch_up(&hub, &vm_peer, &asked).await?;
    }
    assert_eq!(
        asks(),
        1,
        "five reloads in one kept window ask the peer once"
    );
    clock.advance(status_board::PEER_PAGE_KEPT - Duration::from_millis(1));
    reload_and_catch_up(&hub, &vm_peer, &asked).await?;
    assert_eq!(
        asks(),
        1,
        "the page is still kept just before the window ends"
    );
    clock.advance(Duration::from_millis(1));
    reload_and_catch_up(&hub, &vm_peer, &asked).await?;
    assert_eq!(asks(), 2, "the next window asks the peer once more");
    Ok(())
}

/// One board reload of the newest page, then the catch-up page the window
/// reads when the peer's newest rows end that page before the hub's own.
async fn reload_and_catch_up(
    hub: &Store,
    peer: &Arc<Peer>,
    asked: &std::sync::atomic::AtomicUsize,
) -> Result<()> {
    let newest = Query {
        limit: Some(100),
        paged: true,
        ..Default::default()
    };
    let page = merged(hub, vec![peer.clone()], &newest, Duration::from_secs(2)).await?;
    assert!(
        !page["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["host"].is_null()),
        "the peer's newest rows end the page before the hub's own row"
    );
    let catch_up: Query = serde_json::from_value(json!({
        "limit": 100,
        "paged": true,
        "cursor": {hub.host.as_str(): page["cursor"][hub.host.as_str()]},
    }))?;
    let before_catch_up = asked.load(std::sync::atomic::Ordering::SeqCst);
    merged(hub, vec![peer.clone()], &catch_up, Duration::from_secs(2)).await?;
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        before_catch_up,
        "catching up on the hub's own history reuses the reload's page of the peer"
    );
    Ok(())
}

#[tokio::test]
async fn a_reload_dropped_while_a_host_answers_leaves_no_call_behind() -> Result<()> {
    let (_hub_root, hub, vm_root, vm, _chief, _worker) = two_hosts()?;
    let GatedPeer {
        peer,
        asked,
        arrived,
        open,
        answered,
    } = gated_peer(&vm, vm_root.path(), "vm-ada");
    let _clock = status_board::stop_peer_page_clock();
    let query = Query {
        paged: true,
        ..Query::default()
    };
    let bound = Duration::from_secs(2);
    let mut reload = Box::pin(merged(&hub, vec![peer.clone()], &query, bound));
    tokio::select! {
        biased;
        reached = arrived => reached?,
        ended = &mut reload => panic!("the reload ended before the host answered: {ended:?}"),
    }
    drop(reload);
    assert_eq!(
        status_board::peer_asks_in_flight(&peer.host),
        1,
        "the dropped reload's call is still in flight"
    );
    open.send(())
        .map_err(|()| anyhow::anyhow!("the host stopped waiting for its gate"))?;
    tokio::time::timeout(Duration::from_secs(5), answered)
        .await
        .context("nothing drove the dropped reload's call to an answer")??;
    assert_eq!(
        status_board::peer_asks_in_flight(&peer.host),
        0,
        "the call leaves once it is done, with no reload waiting on it"
    );
    let page = merged(&hub, vec![peer.clone()], &query, bound).await?;
    assert!(
        page["unreachable"].as_array().is_none_or(Vec::is_empty),
        "{page:#}"
    );
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the dropped reload's kept page serves the next one"
    );
    Ok(())
}

const PR: &str = "https://github.com/acme/repo/pull/7";

/// A hub and a host it links to: the host owns `worker`, the hub owns
/// `chief` and holds a replica of `worker` with its question.
fn two_hosts() -> Result<(
    tempfile::TempDir,
    Store,
    tempfile::TempDir,
    Store,
    String,
    String,
)> {
    let hub_root = tempfile::tempdir()?;
    let mut hub = Store::open(hub_root.path())?;
    let vm_root = tempfile::tempdir()?;
    let mut vm = Store::open(vm_root.path())?;
    assert_ne!(hub.host, vm.host);
    let chief = create(&mut hub, "Chief of Staff")?;
    let worker = create(&mut vm, "Worker")?;
    hub.replica_put_thread(&vm.thread(&worker)?)?;
    vm.replica_put_thread(&hub.thread(&chief)?)?;
    hub.conn.execute("DELETE FROM journal", [])?;
    vm.conn.execute("DELETE FROM journal", [])?;
    let at = |minute: u32| format!("2026-11-03T20:{minute:02}:00.000Z");
    let journal =
        |store: &Store, minute: u32, thread: &str, kind: &str, text: &str, data: Value| {
            store.conn.execute(
                "INSERT INTO journal(at,thread_id,kind,text,data) VALUES(?1,?2,?3,?4,?5)",
                params![at(minute), thread, kind, text, data.to_string()],
            )
        };
    journal(
        &hub,
        1,
        &chief,
        "created",
        "Created",
        json!({"actorKind":"human"}),
    )?;
    journal(
        &vm,
        2,
        &worker,
        "spawn",
        "Worker spawned",
        json!({"actorThread":chief}),
    )?;
    journal(
        &vm,
        3,
        &worker,
        "pr",
        "PR",
        json!({"url":PR,"title":"Fan out","state":"OPEN"}),
    )?;
    journal(
        &vm,
        4,
        &worker,
        "milestone",
        "Result",
        json!({"id":"m1","title":"Fanned out"}),
    )?;
    journal(
        &hub,
        4,
        &chief,
        "milestone",
        "Result",
        json!({"id":"m0","title":"Same minute"}),
    )?;
    journal(
        &vm,
        5,
        &worker,
        "replied",
        "Done",
        json!({"actorThread":worker,"itemId":"r1","caller":chief}),
    )?;
    journal(
        &vm,
        6,
        &worker,
        "merged",
        "Merged",
        json!({"url":PR,"title":"Fan out"}),
    )?;
    journal(
        &vm,
        8,
        &worker,
        "warp",
        "Warp changed",
        json!({"actorThread":chief}),
    )?;
    journal(
        &hub,
        8,
        &worker,
        "warp",
        "Warp changed",
        json!({"actorThread":chief}),
    )?;
    journal(
        &vm,
        9,
        &worker,
        "resolved",
        "Resolved",
        json!({"id":"n1","title":"Review the fan-out"}),
    )?;
    journal(
        &vm,
        10,
        &worker,
        "settings",
        "Retired",
        json!({"placement":"retired","actorThread":chief}),
    )?;
    journal(
        &hub,
        10,
        &worker,
        "settings",
        "Retired",
        json!({"placement":"retired","actorThread":chief}),
    )?;
    let question =
        json!({"id":"q1","kind":"question","threadId":worker,"text":"Which host?","at":at(7)});
    for store in [&hub, &vm] {
        store.conn.execute(
            "INSERT INTO items VALUES(?1,'q1',?2,1)",
            params![worker, question.to_string()],
        )?;
    }
    Ok((hub_root, hub, vm_root, vm, chief, worker))
}

#[tokio::test]
async fn each_host_keeps_every_kind_and_the_hub_writes_no_replica_copies() -> Result<()> {
    let (_hub_root, hub, vm_root, vm, _chief, _worker) = two_hosts()?;
    let vm_peer = peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers);
    let page = merged(
        &hub,
        vec![vm_peer],
        &Query::default(),
        Duration::from_secs(2),
    )
    .await?;
    assert_eq!(page["unreachable"], json!([]));
    let kinds = |page: &Value| -> Vec<String> {
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["kind"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        kinds(&page),
        ["question", "milestone", "created"],
        "the hub's own history and the replica's question, without its trigger-written moves and retirements"
    );
    let owner = status_board::page(
        &vm.conn,
        &vm.host,
        &Query {
            local: true,
            ..Default::default()
        },
    )?;
    assert_eq!(
        kinds(&owner),
        [
            "retire",
            "resolved",
            "move",
            "question",
            "pr_merge",
            "reply",
            "milestone",
            "pr_open",
            "spawn"
        ]
    );
    let collected = owner["events"].as_array().unwrap().clone();
    let reply = collected.iter().find(|e| e["kind"] == "reply").unwrap();
    let labels: Vec<&str> = reply["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| part["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        ["Worker", "replied", "Done", "to", "Chief of Staff"]
    );
    Ok(())
}

#[tokio::test]
async fn a_peers_newest_history_rides_the_first_page_beside_the_hubs() -> Result<()> {
    let (_hub_root, hub, vm_root, vm, _chief, worker) = two_hosts()?;
    for minute in 11..41 {
        vm.conn.execute(
            "INSERT INTO journal(at,thread_id,kind,text,data) VALUES(?1,?2,'milestone',?3,?4)",
            params![
                format!("2026-11-03T20:{minute:02}:00.000Z"),
                worker,
                if minute == 40 {
                    "x".repeat(2_000)
                } else {
                    "Result".into()
                },
                json!({"id":format!("m{minute}"),"title":format!("Step {minute}")}).to_string()
            ],
        )?;
    }
    let vm_peer = peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers);
    status_board::forget_peer_page(&vm_peer.host);
    let page = merged(
        &hub,
        vec![vm_peer.clone()],
        &Query::default(),
        Duration::from_secs(2),
    )
    .await?;
    let kinds: Vec<&str> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["question", "milestone", "created"],
        "`events` stays the hub's own"
    );
    let theirs = page["peerEvents"].as_array().unwrap();
    assert_eq!(theirs.len(), status_board::PEER_HISTORY_ROWS);
    for event in theirs {
        assert_eq!(event["host"], vm.host);
        assert!(
            event["id"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{}:journal:", vm.host)),
            "{event}"
        );
    }
    assert_eq!(theirs[0]["at"], "2026-11-03T20:40:00.000Z");
    let text = theirs[0]["sourceText"].as_str().unwrap();
    assert_eq!(text.chars().count(), 500);
    assert!(text.ends_with('…'));

    status_board::forget_peer_page(&vm_peer.host);
    let older = merged(
        &hub,
        vec![vm_peer],
        &Query {
            before: Some(status_board::Cursor {
                at: "2026-11-03T20:05:00.000Z".into(),
                source: 1,
                id: i64::MAX,
            }),
            ..Default::default()
        },
        Duration::from_secs(2),
    )
    .await?;
    assert_eq!(
        older.get("peerEvents"),
        None,
        "older pages are the hub's own"
    );
    Ok(())
}

#[tokio::test]
async fn paging_the_hubs_history_reaches_every_peer_row_once_in_time_order() -> Result<()> {
    let (_hub_root, hub, vm_root, vm, _chief, worker) = two_hosts()?;
    for minute in 11..41 {
        vm.conn.execute(
            "INSERT INTO journal(at,thread_id,kind,text,data) VALUES(?1,?2,'milestone',?3,?4)",
            params![
                format!("2026-11-03T20:{minute:02}:00.000Z"),
                worker,
                if minute == 40 {
                    "x".repeat(2_000)
                } else {
                    "Result".into()
                },
                json!({"id":format!("m{minute}"),"title":format!("Step {minute}")}).to_string()
            ],
        )?;
    }
    let vm_peer = peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers);
    let everything = |store: &Store| -> Result<usize> {
        let page = status_board::page(
            &store.conn,
            &store.host,
            &Query {
                local: true,
                ..Default::default()
            },
        )?;
        Ok(page["events"].as_array().unwrap().len())
    };
    let expected = everything(&hub)? + everything(&vm)?;
    let mut query = Query {
        limit: Some(10),
        paged: true,
        ..Default::default()
    };
    let mut seen: Vec<Value> = Vec::new();
    for _ in 0..20 {
        status_board::forget_peer_page(&vm_peer.host);
        let page = merged(&hub, vec![vm_peer.clone()], &query, Duration::from_secs(2)).await?;
        let events = page["events"].as_array().unwrap();
        assert!(events.len() <= 10);
        seen.extend(events.iter().cloned());
        if page["before"].is_null() {
            break;
        }
        for cursor in page["cursor"].as_object().unwrap().values() {
            assert!(
                cursor["id"].as_i64().is_none_or(|id| id < 1 << 53),
                "a cursor id stays exact as a JavaScript number: {cursor}"
            );
        }
        query = serde_json::from_value(
            json!({"limit": 10, "paged": true, "cursor": page["cursor"], "before": page["before"]}),
        )?;
    }
    let ats: Vec<&str> = seen
        .iter()
        .map(|event| event["at"].as_str().unwrap())
        .collect();
    let mut newest_first = ats.clone();
    newest_first.sort_by(|left, right| right.cmp(left));
    assert_eq!(ats, newest_first, "rows arrive newest first across pages");
    let ids: HashSet<&str> = seen
        .iter()
        .map(|event| event["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), seen.len(), "no row arrives twice");
    let questions = seen
        .iter()
        .filter(|event| event["kind"] == "question")
        .count();
    assert_eq!(questions, 1, "a replicated question shows once");
    assert_eq!(seen.len(), expected, "every row of both hosts arrives");
    let peer_rows = seen
        .iter()
        .filter(|event| event["host"] == vm.host.as_str())
        .count();
    assert!(
        peer_rows >= 30,
        "every peer milestone arrives, not only its newest: {peer_rows}"
    );
    assert_eq!(seen[0]["at"], "2026-11-03T20:40:00.000Z");
    let text = seen[0]["sourceText"].as_str().unwrap();
    assert_eq!(text.chars().count(), 500);
    assert!(text.ends_with('…'));
    Ok(())
}

#[tokio::test]
async fn a_page_of_hidden_replica_questions_still_moves_the_hubs_history_on() -> Result<()> {
    let (_hub_root, hub, vm_root, vm, _chief, worker) = two_hosts()?;
    for index in 0..12 {
        let id = format!("rq{index}");
        let question = json!({"id":id,"kind":"question","threadId":worker,"text":"Which?","at":format!("2026-11-03T21:{index:02}:00.000Z")});
        for store in [&hub, &vm] {
            store.conn.execute(
                "INSERT INTO items VALUES(?1,?2,?3,?4)",
                params![worker, id, question.to_string(), 100 + index],
            )?;
        }
    }
    let vm_peer = peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers);
    let mut query = Query {
        limit: Some(5),
        paged: true,
        ..Default::default()
    };
    let mut seen = Vec::new();
    for _ in 0..20 {
        status_board::forget_peer_page(&vm_peer.host);
        let page = merged(&hub, vec![vm_peer.clone()], &query, Duration::from_secs(2)).await?;
        for event in page["events"].as_array().unwrap() {
            seen.push((
                event["host"].as_str().unwrap_or("hub").to_owned(),
                event["kind"].as_str().unwrap().to_owned(),
            ));
        }
        if page["before"].is_null() {
            break;
        }
        query = serde_json::from_value(
            json!({"limit": 5, "paged": true, "cursor": page["cursor"], "before": page["before"]}),
        )?;
    }
    assert!(
        seen.iter()
            .any(|(host, kind)| host == "hub" && kind == "created"),
        "the hub's own rows older than its replica questions arrive: {seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|(host, kind)| host == "hub" && kind == "question"),
        "the hub's copies of an answering owner's questions are not shown: {seen:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_peer_keeps_its_place_while_it_is_away_and_its_question_shows_once() -> Result<()> {
    let (_hub_root, hub, vm_root, vm, _chief, _worker) = two_hosts()?;
    let place = |at: &str| status_board::Cursor {
        at: at.into(),
        source: 0,
        id: 7,
    };
    let places = |hub_place: Value, vm_place: Value| {
        let mut map = serde_json::Map::new();
        map.insert(hub.host.clone(), hub_place);
        map.insert(vm.host.clone(), vm_place);
        Value::Object(map)
    };
    let query = |cursor: Value| -> Result<Query> {
        Ok(serde_json::from_value(
            json!({"limit": 100, "paged": true, "cursor": cursor, "before": place("2026-11-03T21:00:00.000Z")}),
        )?)
    };
    let away = merged(
        &hub,
        Vec::new(),
        &query(places(
            Value::Null,
            json!(place("2026-11-03T20:30:00.000Z")),
        ))?,
        Duration::from_secs(2),
    )
    .await?;
    assert_eq!(
        away["cursor"][&vm.host]["at"], "2026-11-03T20:30:00.000Z",
        "a peer that disconnected keeps its place: {away:#}"
    );

    let offline = peer(&vm, vm_root.path(), "vm-ada", Reachability::Offline);
    let done = merged(
        &hub,
        vec![offline.clone()],
        &query(places(Value::Null, Value::Null))?,
        Duration::from_millis(100),
    )
    .await?;
    assert!(
        done["before"].is_null() && done["cursor"][&vm.host].is_null(),
        "an exhausted peer that fails to answer stays exhausted: {done:#}"
    );

    status_board::forget_peer_page(&offline.host);
    let first = merged(
        &hub,
        vec![offline],
        &Query {
            paged: true,
            ..Default::default()
        },
        Duration::from_millis(100),
    )
    .await?;
    let online = peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers);
    status_board::forget_peer_page(&online.host);
    let second = merged(
        &hub,
        vec![online],
        &serde_json::from_value(
            json!({"paged": true, "cursor": first["cursor"], "before": first["before"]}),
        )?,
        Duration::from_secs(2),
    )
    .await?;
    let questions = [&first, &second]
        .iter()
        .flat_map(|page| page["events"].as_array().unwrap())
        .filter(|event| event["kind"] == "question")
        .count();
    assert_eq!(
        questions, 1,
        "the question shows once across an owner's recovery: {first:#} {second:#}"
    );

    let alone = merged(
        &hub,
        Vec::new(),
        &Query {
            paged: true,
            limit: Some(1),
            ..Default::default()
        },
        Duration::from_secs(2),
    )
    .await?;
    let back = peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers);
    status_board::forget_peer_page(&back.host);
    let rejoined = merged(
        &hub,
        vec![back],
        &serde_json::from_value(
            json!({"paged": true, "cursor": alone["cursor"], "before": alone["before"]}),
        )?,
        Duration::from_secs(2),
    )
    .await?;
    let questions = [&alone, &rejoined]
        .iter()
        .flat_map(|page| page["events"].as_array().unwrap())
        .filter(|event| event["kind"] == "question")
        .count();
    assert!(
        questions <= 1
            && rejoined["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|event| event["host"] != vm.host.as_str()),
        "an owner away at the first page waits for the next traversal: {alone:#} {rejoined:#}"
    );
    Ok(())
}

#[tokio::test]
async fn a_host_slower_than_the_bound_reaches_the_next_reload_of_the_same_query() -> Result<()> {
    let (_hub_root, hub, vm_root, vm, _chief, _worker) = two_hosts()?;
    let (peer, asked) = counted_peer(
        &vm,
        vm_root.path(),
        "vm-ada",
        Reachability::Slow(Duration::from_secs(1)),
    );
    let query = Query {
        paged: true,
        ..Query::default()
    };
    let bound = Duration::from_millis(100);
    let first = merged(&hub, vec![peer.clone()], &query, bound).await?;
    assert_eq!(first["unreachable"][0]["host"], vm.host, "{first:#}");
    assert!(
        first["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["host"] != vm.host.as_str())
    );
    let again = merged(&hub, vec![peer.clone()], &query, bound).await?;
    assert_eq!(again["unreachable"][0]["host"], vm.host, "{again:#}");
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a reload during the call waits on the same call"
    );
    let (replacement, asked_anew) = counted_peer(
        &vm,
        vm_root.path(),
        "vm-ada",
        Reachability::Slow(Duration::from_secs(1)),
    );
    let replaced = merged(&hub, vec![replacement], &query, bound).await?;
    assert_eq!(replaced["unreachable"][0]["host"], vm.host, "{replaced:#}");
    assert_eq!(
        asked_anew.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a new session of the same host is asked itself"
    );
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let late = merged(&hub, vec![peer.clone()], &query, bound).await?;
    assert!(
        late["unreachable"].as_array().is_none_or(Vec::is_empty),
        "{late:#}"
    );
    assert!(
        late["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["host"] == vm.host.as_str()),
        "the slow host's rows arrive with the next reload: {late:#}"
    );
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    let other = Query {
        paged: true,
        limit: Some(5),
        ..Query::default()
    };
    let moved = merged(&hub, vec![peer], &other, bound).await?;
    assert_eq!(moved["unreachable"][0]["host"], vm.host, "{moved:#}");
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "another query is its own call"
    );
    Ok(())
}

#[tokio::test]
async fn unreachable_hosts_are_named_and_never_hold_the_page() -> Result<()> {
    let (_hub_root, hub, vm_root, vm, _chief, _worker) = two_hosts()?;
    for (state, error) in [
        (Reachability::Offline, "offline"),
        (Reachability::Hangs, "did not answer"),
        (Reachability::Outdated, "update it"),
    ] {
        let started = std::time::Instant::now();
        let page = merged(
            &hub,
            vec![peer(&vm, vm_root.path(), "vm-ada", state)],
            &Query::default(),
            Duration::from_millis(100),
        )
        .await?;
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(page["unreachable"][0]["name"], "vm-ada");
        assert_eq!(page["unreachable"][0]["host"], vm.host);
        assert!(
            page["unreachable"][0]["error"]
                .as_str()
                .unwrap()
                .contains(error),
            "{page:#}"
        );
        let kinds: Vec<&str> = page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["question", "milestone", "created"],
            "the hub's own history page"
        );
        assert_eq!(page["stats"]["threads"]["idle"], 1);
    }
    let absent = status_board::unlinked([vm.host.clone()], &[]);
    let query = Query {
        hosts: true,
        ..Default::default()
    };
    let page = status_board::merge(
        status_board::page(&hub.conn, &hub.host, &query)?,
        Vec::new(),
        absent,
        &query,
    );
    assert_eq!(page["unreachable"][0]["name"], vm.host[..8]);
    assert_eq!(page["unreachable"][0]["host"], vm.host);
    let legacy = status_board::page(&hub.conn, &hub.host, &Query::default())?;
    let kinds: Vec<&str> = legacy["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"question"),
        "a client that does not ask for every host keeps the hub's own page: {kinds:?}"
    );
    Ok(())
}

#[tokio::test]
async fn pr_waits_and_thread_totals_come_from_every_host() -> Result<()> {
    let (_hub_root, mut hub, vm_root, vm, chief, worker) = two_hosts()?;
    hub.event(&json!({"threadId":chief,"kind":"status","status":"running"}))?;
    vm.conn.execute(
        "UPDATE items SET body=json_set(body,'$.state','pending','$.request.blocking',json('true'))",
        [],
    )?;
    let now = chrono::Utc::now();
    let fresh = &now.to_rfc3339();
    let older = &(now - chrono::TimeDelta::minutes(5)).to_rfc3339();
    let stale = &(now - chrono::TimeDelta::hours(3)).to_rfc3339();
    let pr = |number: u32, thread: &str, checked: &str, error: Option<&str>| json!({"id":format!("pr{number}"),"url":format!("https://github.com/acme/repo/pull/{number}"),"number":number,"title":"PR","state":"OPEN","checks":"passed","threadId":thread,"lastCheckedAt":checked,"error":error});
    for (store, body) in [
        (&hub, pr(1, &chief, fresh, None)),
        (&hub, pr(2, &chief, older, None)),
        (&vm, pr(2, &worker, fresh, None)),
        (&vm, pr(4, &chief, fresh, None)),
        (&hub, pr(5, &chief, older, None)),
        (
            &vm,
            pr(
                3,
                &worker,
                stale,
                Some("GraphQL: API rate limit exceeded for user ID 1."),
            ),
        ),
    ] {
        store.conn.execute(
            "INSERT INTO prs VALUES(?1,?2,?3)",
            params![
                body["id"].as_str(),
                body["threadId"].as_str(),
                body.to_string()
            ],
        )?;
    }
    let mut merged_five = pr(5, &chief, fresh, None);
    merged_five["state"] = json!("MERGED");
    vm.conn.execute(
        "INSERT INTO prs VALUES('pr5',?1,?2)",
        params![chief, merged_five.to_string()],
    )?;
    let aged = |days: i64| (now - chrono::TimeDelta::days(days)).to_rfc3339();
    hub.conn.execute(
        "INSERT INTO prs VALUES('pr6',?1,?2)",
        params![chief, pr(6, &chief, &aged(90), None).to_string()],
    )?;
    let mut closed_six = pr(6, &chief, &aged(60), None);
    closed_six["state"] = json!("CLOSED");
    vm.conn.execute(
        "INSERT INTO prs VALUES('pr6',?1,?2)",
        params![chief, closed_six.to_string()],
    )?;
    let page = merged(
        &hub,
        vec![peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers)],
        &Query::default(),
        Duration::from_secs(2),
    )
    .await?;
    let stats = &page["stats"];
    assert_eq!(
        stats["prs"]["open"], 4,
        "a delegated child's PR stored under its remote parent counts; #5 merged and #6 closed (60 days ago, after its 90-day-old open copy) on the VM: {stats:#}"
    );
    assert_eq!(
        stats["prs"]["green"], 4,
        "a rate-limited PR keeps its last known state"
    );
    assert_eq!(stats["prs"]["rateLimited"], 1);
    let pr2 = stats["details"]["prs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pr| pr["number"] == 2)
        .unwrap();
    assert_eq!(
        pr2["owner"]["title"], "Worker",
        "the newest copy of a PR wins"
    );
    assert_eq!(stats["threads"]["running"], 1);
    assert_eq!(stats["threads"]["waiting"], 1);
    assert_eq!(stats["questionsPending"], 1);
    assert_eq!(stats["details"]["waiting"][0]["title"], "Worker");
    Ok(())
}

#[test]
fn a_finished_request_records_one_reply_with_its_first_line() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, "Chief of Staff")?;
    let worker = create(&mut store, "Worker")?;
    let (message, _) = store.enqueue_request(
        &worker,
        "Fan out".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread {
            thread: chief.clone(),
        },
        None,
    )?;
    store.claim_queued(&worker, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":worker,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":message.prompt}]}}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"running","turn":true}))?;
    let at = store.now()?;
    store.event(&json!({"kind":"item","threadId":worker,"item":{"id":"r1","threadId":worker,"kind":"assistant","state":"complete","text":"\nShipped the fan-out.\nDetails follow.","at":at}}))?;
    store.complete_requests(&worker, Status::Idle, None)?;
    let replies: Vec<Value> = events(&store)?
        .into_iter()
        .filter(|event| event["kind"] == "reply")
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["itemId"], "r1");
    assert_eq!(replies[0]["parts"][2]["title"], "Shipped the fan-out.");
    assert_eq!(replies[0]["parts"][4]["id"], chief);
    Ok(())
}

#[tokio::test]
async fn a_merged_pr_leaves_open_prs_even_with_a_stale_hub_copy() -> Result<()> {
    let (_hub_root, hub, vm_root, mut vm, chief, worker) = two_hosts()?;
    let vm_peer = peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers);
    let url = "https://github.com/acme/repo/pull/8";
    let open =
        json!({"id":url,"url":url,"number":8,"title":"Moved","state":"OPEN","checks":"passed"});
    let three_hours_ago = (chrono::Utc::now() - chrono::TimeDelta::hours(3)).to_rfc3339();
    let mut left_behind = open.clone();
    left_behind["threadId"] = json!(worker);
    left_behind["lastCheckedAt"] = json!(three_hours_ago);
    hub.conn.execute(
        "INSERT INTO prs VALUES(?1,?2,?3)",
        params![url, worker, left_behind.to_string()],
    )?;
    let old_url = "https://github.com/acme/repo/pull/9";
    let old = json!({"id":old_url,"url":old_url,"number":9,"title":"Quiet","state":"OPEN","checks":"passed","threadId":chief,"lastCheckedAt":three_hours_ago});
    hub.conn.execute(
        "INSERT INTO prs VALUES(?1,?2,?3)",
        params![old_url, chief, old.to_string()],
    )?;
    vm.save_pr(&worker, open.clone())?;
    let open_prs = |page: &Value| -> Vec<(u64, String)> {
        page["stats"]["details"]["prs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pr| {
                (
                    pr["number"].as_u64().unwrap(),
                    pr["lastCheckedAt"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let bound = Duration::from_secs(2);
    let page = merged(&hub, vec![vm_peer.clone()], &Query::default(), bound).await?;
    let listed = open_prs(&page);
    assert_eq!(
        listed.iter().map(|(number, _)| *number).collect::<Vec<_>>(),
        [8, 9]
    );
    assert_ne!(
        listed[0].1, three_hours_ago,
        "the owner's fresh row, not the hub's leftover"
    );
    let mut merged_pr = open;
    merged_pr["state"] = json!("MERGED");
    merged_pr["mergedAt"] = json!(vm.now()?);
    vm.save_pr(&worker, merged_pr)?;
    let reused = merged(&hub, vec![vm_peer.clone()], &Query::default(), bound).await?;
    assert_eq!(
        open_prs(&reused),
        listed,
        "within ten seconds the host's last page is reused, not asked again"
    );
    let other_day = merged(
        &hub,
        vec![vm_peer.clone()],
        &Query {
            today: Some(status_board::Day {
                from: "2000-01-01T00:00:00Z".into(),
                to: "2000-01-02T00:00:00Z".into(),
            }),
            ..Default::default()
        },
        bound,
    )
    .await?;
    assert_eq!(
        open_prs(&other_day),
        [(9, three_hours_ago.clone())],
        "another query asks the host again"
    );
    status_board::forget_peer_page(&vm_peer.host);
    let page = merged(&hub, vec![vm_peer], &Query::default(), bound).await?;
    assert_eq!(open_prs(&page), [(9, three_hours_ago)]);
    assert_eq!(page["stats"]["prs"]["open"], 1);
    Ok(())
}

#[test]
fn applying_a_replica_records_no_move_or_retirement() -> Result<()> {
    let (_hub_root, hub, _vm_root, vm, _chief, worker) = two_hosts()?;
    let retire = "UPDATE threads SET body=json_set(body,'$.placement','retired') WHERE id=?1";
    let lifecycle = |store: &Store| -> Result<i64> {
        Ok(store.conn.query_row(
            "SELECT count(*) FROM journal WHERE thread_id=?1 AND kind='settings'",
            [&worker],
            |row| row.get(0),
        )?)
    };
    let (vm_before, hub_before) = (lifecycle(&vm)?, lifecycle(&hub)?);
    vm.conn.execute(retire, [&worker])?;
    hub.conn.execute(retire, [&worker])?;
    assert_eq!(
        lifecycle(&vm)? - vm_before,
        1,
        "the owner records the retirement"
    );
    assert_eq!(
        lifecycle(&hub)? - hub_before,
        0,
        "a replica's cache records nothing"
    );
    Ok(())
}

#[tokio::test]
async fn a_pr_merged_on_two_hosts_counts_once() -> Result<()> {
    let (_hub_root, mut hub, vm_root, mut vm, chief, worker) = two_hosts()?;
    let pr = |number: u32| json!({"id":format!("pr{number}"),"url":format!("https://github.com/acme/repo/pull/{number}"),"number":number,"title":"Merged","state":"MERGED","mergedAt":chrono::Utc::now().to_rfc3339()});
    hub.save_pr(&chief, pr(9))?;
    vm.save_pr(&worker, pr(9))?;
    vm.save_pr(&worker, pr(10))?;
    let own = status_board::page(&hub.conn, &hub.host, &Query::default())?;
    assert_eq!(own["stats"]["prsMergedToday"], 1);
    let page = merged(
        &hub,
        vec![peer(&vm, vm_root.path(), "vm-ada", Reachability::Answers)],
        &Query::default(),
        Duration::from_secs(2),
    )
    .await?;
    assert_eq!(
        page["stats"]["prsMergedToday"], 2,
        "#9 merged on both hosts counts once: {:#}",
        page["stats"]
    );
    Ok(())
}

fn actor_of(store: &Store, kind: &str, text: &str) -> Result<Value> {
    let event = events(store)?
        .into_iter()
        .find(|event| event["kind"] == kind && event["sourceText"] == text)
        .unwrap();
    Ok(event["actorThread"]["id"].clone())
}

#[test]
fn whitespace_only_actor_fields_fall_through_like_rust_trim() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, "Worker")?;
    store.journal(
        &thread,
        "milestone",
        "Whitespace actor",
        json!({"id":"m","title":"Result","actorKind":"thread","actorThread":"\t\n","via":"\u{3000}","threadId":"\u{a0}"}),
    )?;
    assert_eq!(actor_of(&store, "milestone", "Whitespace actor")?, thread);
    Ok(())
}

#[test]
fn facts_query_seeks_indexes_without_scanning_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Large history")?;
    store.conn.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000) INSERT INTO items SELECT ?1,cast(x AS TEXT),json_object('kind','assistant','at','2026-01-01T00:00:00Z'),x FROM n", [&id])?;
    store.conn.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000) INSERT INTO journal(thread_id,kind,text,data) SELECT ?1,'command','Command','{}' FROM n", [&id])?;
    store.conn.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<1000) INSERT INTO requests SELECT 'r' || x,?1,json_object('caller',json_object('kind','thread','thread',?1)) FROM n", [&id])?;
    for (kind, data) in [
        ("replied", json!({"itemId":"1"})),
        ("warp", json!({"id":id})),
        (
            "merge",
            json!({"url":"https://github.com/org/repo/pull/1","outcome":"queued"}),
        ),
    ] {
        let mut statement = store.conn.prepare(status_board::facts_query())?;
        let facts: String = statement.query_row(
            params![id, kind, data.to_string(), "2026-01-02T00:00:00.000Z", 1, 0],
            |row| row.get(0),
        )?;
        assert!(facts.starts_with('{'), "{kind}: {facts}");
        assert_eq!(
            statement.get_status(StatementStatus::FullscanStep),
            0,
            "{kind}"
        );
    }
    Ok(())
}

#[test]
fn an_actor_is_the_request_caller_at_the_record_time() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, "Worker")?;
    let first = create(&mut store, "First caller")?;
    let second = create(&mut store, "Second caller")?;
    for (request, caller, at) in [
        ("q1", &first, "2026-01-01T10:00:00.000Z"),
        ("q2", &second, "2026-01-01T12:00:00.000Z"),
    ] {
        store.conn.execute(
            "INSERT INTO requests VALUES(?1,?2,json_object('caller',json_object('kind','thread','thread',?3)))",
            params![request, thread, caller],
        )?;
        store.conn.execute(
            "INSERT INTO items VALUES(?1,?2,json_object('kind','user','at',?3),(SELECT coalesce(max(seq),0)+1 FROM items))",
            params![thread, request, at],
        )?;
    }
    for (text, at) in [
        ("Between", "2026-01-01T11:00:00.000Z"),
        ("After", "2026-01-01T12:30:00.000Z"),
    ] {
        store.conn.execute(
            "INSERT INTO journal(at,thread_id,kind,text,data) VALUES(?1,?2,'replied',?3,'{}')",
            params![at, thread, text],
        )?;
    }
    assert_eq!(actor_of(&store, "reply", "Between")?, first);
    assert_eq!(actor_of(&store, "reply", "After")?, second);
    Ok(())
}

#[test]
fn a_resolved_need_is_attributed_to_the_thread_that_declared_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, "Worker")?;
    let declaring = create(&mut store, "Declaring")?;
    store.conn.execute(
        "INSERT INTO human_decisions VALUES('need-1',?1,'{}')",
        [&declaring],
    )?;
    store.journal(
        &thread,
        "resolved",
        "Resolved need",
        json!({"id":"need-1","title":"Merge #7"}),
    )?;
    assert_eq!(actor_of(&store, "resolved", "Resolved need")?, declaring);
    Ok(())
}

#[test]
fn a_decision_a_thread_waits_on_counts_as_waiting_until_dismissed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = create(&mut store, "Worker")?;
    store.ask(&worker, json!({"questions":[{"question":"Ship it?"}]}))?;
    let stats = status_board::stats(&store.conn, None, None)?;
    assert_eq!(stats["threads"]["waiting"], 1);
    let need = store.needs_human(Some(&worker))?.remove(0);
    store.set_need_dismissed(&worker, &need.id, Some(&need.version), true)?;
    let stats = status_board::stats(&store.conn, None, None)?;
    assert_eq!(stats["threads"]["waiting"], 0);
    Ok(())
}
