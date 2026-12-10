use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    model::{Placement, Workspace},
    state::EXCERPT_CHARS,
    store::Store,
    store_tests::create,
};

fn query(filter: Value) -> crate::state::StateQuery {
    serde_json::from_value(json!({"filter": filter})).unwrap()
}

fn status(store: &mut Store, id: &str, status: &str) -> Result<()> {
    store.event(&json!({"threadId":id,"kind":"status","status":status}))?;
    Ok(())
}

#[test]
fn state_tool_is_offered_only_to_a_delegate() {
    let names = |delegate: bool| -> Vec<String> {
        crate::tools::specs(
            false,
            false,
            crate::memory::Participation::NONE,
            delegate,
            false,
        )
        .into_iter()
        .map(|spec| spec.name)
        .collect()
    };
    assert!(!names(false).iter().any(|name| name == "state"));
    assert!(names(true).iter().any(|name| name == "state"));
}

#[test]
fn state_refuses_a_thread_that_does_not_act_for_the_user() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = create(&mut store, root.path())?;
    let error = store.state(&caller, query(json!({}))).unwrap_err();
    assert!(error.to_string().contains("acts for the user"), "{error:#}");
    store.set_delegate(&caller, true)?;
    assert!(store.state(&caller, query(json!({}))).is_ok());
    Ok(())
}

#[test]
fn state_lists_questions_prs_and_unwarped_threads_and_filters() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    store.patch(json!({"id": staff, "model": "gpt-6-astra", "contextWindow": 1_000_000}))?;
    let warp = store.create_warp("Project")?;
    store.assign_warp(&staff, Some(&warp.id))?;

    let asker = create(&mut store, root.path())?;
    store.assign_warp(&asker, Some(&warp.id))?;
    status(&mut store, &asker, "running")?;
    let question = store.ask_question(
        &asker,
        json!({"questions":[{"question":"Choose a direction","options":["First","Second"]}]}),
    )?;
    status(&mut store, &asker, "waiting")?;

    let shipper = create(&mut store, root.path())?;
    store.assign_warp(&shipper, Some(&warp.id))?;
    store.save_pr(
        &shipper,
        json!({"id":"pr","url":"https://github.com/river-pilot/repo/pull/42","number":42,"state":"OPEN","mergeable":"MERGEABLE","checks":"passed","reviewDecision":"APPROVED"}),
    )?;
    store.declare_needs(
        &shipper,
        Some("merge"),
        &[serde_json::from_value(json!({"kind":"pr_approval","url":"https://github.com/river-pilot/repo/pull/42","title":"Merge it"}))?],
    )?;
    store.bind(
        &shipper,
        Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: Some("ada/feature".into()),
            head: Some("abc123".into()),
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let long = "x".repeat(EXCERPT_CHARS + 50);
    store.event(&json!({"threadId":shipper,"kind":"item","item":{"id":"reply","threadId":shipper,"kind":"assistant","state":"complete","text":long,"at":"2026-01-01T00:00:00Z"}}))?;
    store.enqueue(&shipper, "Next".into(), vec![], vec![])?;
    store.event(&json!({"threadId":shipper,"kind":"item","item":{"id":"alert","threadId":shipper,"kind":"system","state":"complete","text":"Reminder"}}))?;

    let child = create(&mut store, root.path())?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &shipper)?;
    status(&mut store, &child, "waiting")?;
    store.event(&json!({"threadId":child,"kind":"item","item":{"id":"approval","threadId":child,"kind":"approval","state":"pending","text":"Run rm -rf build?","at":"2026-01-01T00:00:01Z"}}))?;

    let loner = create(&mut store, root.path())?;
    let retired = create(&mut store, root.path())?;
    let mut thread = store.thread(&retired)?;
    thread.placement = Placement::Retired;
    store.save_thread(&thread)?;

    let state = store.state(&staff, query(json!({})))?;
    let threads = state["threads"].as_array().unwrap();
    let find = |id: &str| threads.iter().find(|t| t["id"] == id).cloned().unwrap();
    assert_eq!(threads.len(), 5);
    assert!(!threads.iter().any(|t| t["id"] == retired));

    let asking = find(&asker);
    assert_eq!(asking["status"], "waiting");
    assert_eq!(asking["pendingQuestion"]["id"], question.id);
    assert_eq!(
        asking["pendingQuestion"]["questions"][0]["question"],
        "Choose a direction"
    );
    assert_eq!(
        asking["pendingQuestion"]["questions"][0]["options"],
        json!(["First", "Second"])
    );
    assert_eq!(asking["lastMessage"]["kind"], "question");

    let shipping = find(&shipper);
    assert_eq!(shipping["prs"][0]["number"], 42);
    assert_eq!(shipping["prs"][0]["checks"], "passed");
    assert_eq!(shipping["prs"][0]["reviewDecision"], "APPROVED");
    assert_eq!(shipping["branch"], "ada/feature");
    assert_eq!(shipping["head"], "abc123");
    assert_eq!(shipping["queued"], 1);
    assert_eq!(shipping["lastMessage"]["kind"], "assistant");
    let excerpt = shipping["lastMessage"]["excerpt"].as_str().unwrap();
    assert_eq!(excerpt.chars().count(), EXCERPT_CHARS + 1);
    assert!(excerpt.ends_with('…'));
    assert!(shipping.get("pendingQuestion").is_none());
    assert_eq!(
        state["alerts"],
        json!({&shipper: 1}),
        "{}",
        store.alert_counts()?.len()
    );

    let delegated = find(&child);
    assert_eq!(delegated["parent"], shipper);
    assert_eq!(delegated["pendingApproval"]["text"], "Run rm -rf build?");

    let staffed = find(&staff);
    assert_eq!(staffed["delegate"], true);
    assert_eq!(staffed["model"], "gpt-6-astra");
    assert_eq!(staffed["contextWindow"], 1_000_000);
    assert_eq!(staffed["warp"], warp.id);

    assert_eq!(state["unwarped"].as_array().unwrap().len(), 1);
    assert_eq!(state["unwarped"][0]["id"], loner);
    assert_eq!(state["warps"].as_array().unwrap().len(), 1);
    assert_eq!(state["warps"][0]["name"], "Project");
    assert_eq!(
        state["warps"][0]["counts"],
        json!({"running": 0, "waiting": 2, "idle": 2, "failed": 0})
    );

    let by_name = store.state(&staff, query(json!({"warp": "Project"})))?;
    assert_eq!(by_name["threads"].as_array().unwrap().len(), 4);
    assert!(by_name["unwarped"].as_array().unwrap().is_empty());
    let by_id = store.state(&staff, query(json!({"warp": warp.id})))?;
    assert_eq!(by_id["threads"], by_name["threads"]);
    assert!(store.state(&staff, query(json!({"warp": "Nope"}))).is_err());

    let needs = store.state(&staff, query(json!({"needsHuman": true})))?;
    let mut ids: Vec<&str> = needs["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    ids.sort();
    let mut expected = vec![asker.as_str(), child.as_str(), shipper.as_str()];
    expected.sort();
    assert_eq!(ids, expected);
    let calm = store.state(&staff, query(json!({"needsHuman": false})))?;
    assert_eq!(calm["threads"].as_array().unwrap().len(), 2);
    let waiting = store.state(
        &staff,
        query(json!({"status": ["waiting"], "needsHuman": false})),
    )?;
    assert!(waiting["threads"].as_array().unwrap().is_empty());
    let idle = store.state(&staff, query(json!({"status": ["idle"]})))?;
    assert_eq!(idle["threads"].as_array().unwrap().len(), 3);
    Ok(())
}

#[test]
fn state_filters_active_needs_but_keeps_dismissed_items_and_pending_questions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    let asker = create(&mut store, root.path())?;
    let question = store.ask_question(&asker, json!({"questions":[{"question":"Choose"}]}))?;
    let need = store.needs_human(None)?.remove(0);
    store.set_need_dismissed(&asker, &need.id, None, true)?;
    let active = store.state(&staff, query(json!({"needsHuman":true})))?;
    assert!(active["threads"].as_array().unwrap().is_empty());
    assert_eq!(active["needsHuman"][0]["dismissed"], true);
    let calm = store.state(&staff, query(json!({"needsHuman":false})))?;
    let asking = calm["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["id"] == asker)
        .unwrap();
    assert_eq!(asking["pendingQuestion"]["id"], question.id);
    assert_eq!(calm["needsHuman"][0]["dismissed"], true);
    store.set_need_dismissed(&asker, &need.id, None, false)?;
    let restored = store.state(&staff, query(json!({"needsHuman":true})))?;
    assert_eq!(restored["threads"].as_array().unwrap().len(), 1);
    assert_eq!(restored["threads"][0]["id"], asker);
    assert_eq!(restored["needsHuman"][0]["dismissed"], false);
    Ok(())
}

#[test]
fn state_for_five_hundred_threads_stays_under_a_mebibyte() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    let warps: Vec<String> = (0..10)
        .map(|index| Ok(store.create_warp(&format!("Warp {index}"))?.id))
        .collect::<Result<_>>()?;
    for index in 0..500 {
        let id = create(&mut store, root.path())?;
        let mut thread = store.thread(&id)?;
        thread.title = format!("Worker {index}: a reasonably long sidebar title for the row");
        if index % 5 != 0 {
            thread.warp = Some(warps[index % 10].clone());
        }
        store.save_thread(&thread)?;
        store.save_pr(
            &id,
            json!({"id":format!("pr-{index}"),"url":format!("https://github.com/acme/app/pull/{index}"),"number":index,"state":"OPEN","mergeable":"MERGEABLE","checks":"pending","reviewDecision":""}),
        )?;
        store.event(&json!({"threadId":id,"kind":"item","item":{"id":"reply","threadId":id,"kind":"assistant","state":"complete","text":"y".repeat(2000),"at":"2026-01-01T00:00:00Z"}}))?;
        if index % 3 == 0 {
            store.ask_question(
                &id,
                json!({"questions":[{"question":"Choose a direction","options":["First","Second"]}]}),
            )?;
        }
    }
    // One renumbering for all 400 warp members: assign_warp renumbers every
    // thread on each call, which made this setup quadratic.
    store.arrange(Placement::Active)?;
    let started = std::time::Instant::now();
    let state = store.state(&staff, query(json!({})))?;
    let elapsed = started.elapsed();
    assert_eq!(state["threads"].as_array().unwrap().len(), 501);
    let bytes = serde_json::to_string(&state)?.len();
    assert!(
        bytes < 1 << 20,
        "{bytes} bytes for 501 threads in {elapsed:?}"
    );
    Ok(())
}

#[test]
fn state_slims_resolved_needs_and_unwarped_and_scopes_to_active_filtered_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    let warp = store.create_warp("Ops")?;
    store.assign_warp(&staff, Some(&warp.id))?;

    let active_with_need = create(&mut store, root.path())?;
    store.assign_warp(&active_with_need, Some(&warp.id))?;
    let active_calm = create(&mut store, root.path())?;
    store.assign_warp(&active_calm, Some(&warp.id))?;
    let loner = create(&mut store, root.path())?;
    let retired = create(&mut store, root.path())?;

    let big_context = "detailed decision context ".repeat(40);
    // Resolve 55 needs on active_calm, 4 on active_with_need (59 active > RESOLVED_NEEDS_LIMIT = 50), and 6 on retired.
    for index in 0..55 {
        let title = format!("Calm decision {index:02}");
        let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "decision",
            "url": format!("thread:{active_calm}"),
            "title": title,
            "question": format!("Calm question {index:02}?"),
            "blocked_on": "Choose one",
            "context": big_context,
            "options": ["Option A", "Option B", "Option C"],
            "recommendation": "Option A",
            "priority": "p1",
        }))?;
        let declared = store.declare_needs(&active_calm, Some("n"), &[need])?;
        let need_id = declared[0]["id"].as_str().unwrap().to_owned();
        store.resolve_need(
            &active_calm,
            crate::needs_human::ResolveNeed { need: need_id },
        )?;
    }
    for index in 0..4 {
        let title = format!("Active need decision {index:02}");
        let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "decision",
            "url": format!("thread:{active_with_need}"),
            "title": title,
            "question": format!("Active question {index:02}?"),
            "blocked_on": "Pick one",
            "context": big_context,
            "options": ["Yes", "No"],
        }))?;
        let declared = store.declare_needs(&active_with_need, Some("n"), &[need])?;
        let need_id = declared[0]["id"].as_str().unwrap().to_owned();
        store.resolve_need(
            &active_with_need,
            crate::needs_human::ResolveNeed { need: need_id },
        )?;
    }
    for index in 0..6 {
        let title = format!("Retired decision {index:02}");
        let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "decision",
            "url": format!("thread:{retired}"),
            "title": title,
            "question": format!("Retired question {index:02}?"),
            "blocked_on": "Retired choice",
            "context": big_context,
        }))?;
        let declared = store.declare_needs(&retired, Some("n"), &[need])?;
        let need_id = declared[0]["id"].as_str().unwrap().to_owned();
        store.resolve_need(&retired, crate::needs_human::ResolveNeed { need: need_id })?;
    }
    // Retire `retired` AFTER its resolved needs are recorded (so its resolvedAt timestamps are newest).
    let mut retired_thread = store.thread(&retired)?;
    retired_thread.placement = Placement::Retired;
    store.save_thread(&retired_thread)?;

    // Open one active decision on `active_with_need`.
    let open_need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
        "kind": "decision",
        "url": format!("thread:{active_with_need}"),
        "title": "Still open",
        "question": "Still open?",
        "blocked_on": "Answer",
        "context": "Still waiting",
    }))?;
    store.declare_needs(&active_with_need, Some("open"), &[open_need])?;

    // 1. Unfiltered `state`: bounded to newest 50 active threads' resolved needs, retired excluded, lean shape keeping `question`.
    let state = store.state(&staff, query(json!({})))?;
    let resolved = state["resolvedNeeds"].as_array().unwrap();
    assert_eq!(resolved.len(), crate::needs_human::RESOLVED_NEEDS_LIMIT);
    assert_eq!(resolved.len(), 50);
    for entry in resolved {
        assert_ne!(
            entry["threadId"], retired,
            "retired threads must not contribute to state.resolvedNeeds"
        );
        assert_eq!(entry["resolved"], true);
        assert!(entry["id"].is_string());
        assert!(entry["kind"].is_string());
        assert!(entry["threadId"].is_string());
        assert!(entry["threadTitle"].is_string());
        assert!(entry["title"].is_string());
        assert!(entry["url"].is_string());
        assert!(entry["resolution"].is_string());
        assert!(entry["resolvedAt"].is_string());
        assert!(entry["questionId"].is_string());
        assert!(
            entry["question"].as_str().is_some_and(|q| q.ends_with('?')),
            "resolvedNeeds entry must preserve question: {entry}"
        );
        for stripped in [
            "declaration",
            "context",
            "body",
            "pr",
            "options",
            "blockedOn",
            "recommendation",
            "recommendations",
        ] {
            assert!(
                entry.get(stripped).is_none(),
                "resolvedNeeds entry must strip `{stripped}`: {entry}"
            );
        }
    }

    // 2. `unwarped` carries only compact `{id, title, status}` pointers.
    let unwarped = state["unwarped"].as_array().unwrap();
    assert_eq!(unwarped.len(), 1);
    assert_eq!(unwarped[0]["id"], loner);
    let obj = unwarped[0].as_object().unwrap();
    assert_eq!(
        obj.len(),
        3,
        "unwarped pointer has only id/title/status: {obj:?}"
    );
    assert!(obj.contains_key("id"));
    assert!(obj.contains_key("title"));
    assert!(obj.contains_key("status"));

    // 3. `filter.needsHuman = true` scopes resolvedNeeds to matching active threads only.
    let needs_only = store.state(&staff, query(json!({"needsHuman": true})))?;
    let filtered_resolved = needs_only["resolvedNeeds"].as_array().unwrap();
    assert_eq!(filtered_resolved.len(), 4);
    assert!(
        filtered_resolved
            .iter()
            .all(|entry| entry["threadId"] == active_with_need)
    );

    // 4. When no active threads match `needsHuman: true`, `resolvedNeeds` is empty.
    let open = store.needs_human(Some(&active_with_need))?.remove(0);
    store.set_need_dismissed(&active_with_need, &open.id, Some(&open.version), true)?;
    let none_matching = store.state(&staff, query(json!({"needsHuman": true})))?;
    assert!(none_matching["threads"].as_array().unwrap().is_empty());
    assert!(
        none_matching["resolvedNeeds"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    Ok(())
}

#[test]
fn lean_resolved_need_preserves_question_and_strips_bloat() {
    // 1. Raw stored row: no top-level `question`, falls back to `declaration.question`.
    let raw = json!({
        "id": "decision:t1:q1",
        "kind": "decision",
        "threadId": "t1",
        "threadTitle": "Worker",
        "title": "Rollout",
        "url": "thread:t1",
        "resolution": "answered",
        "resolvedAt": "2026-12-09T10:00:00Z",
        "resolved": true,
        "questionId": "q-1",
        "answer": {"selected": ["Yes"], "text": ""},
        "context": "Big context blob",
        "blockedOn": "Decide",
        "options": ["Yes", "No"],
        "recommendation": "Yes",
        "recommendations": ["Yes"],
        "priority": "p1",
        "body": "Body blob",
        "pr": {"number": 1},
        "declaration": {
            "kind": "decision",
            "question": "Proceed with rollout?",
            "context": "Duplicate context blob",
        },
    });
    let leaned = crate::needs_human::lean_resolved_need(raw);
    assert_eq!(leaned["question"], "Proceed with rollout?");
    assert_eq!(leaned["answer"], json!({"selected": ["Yes"], "text": ""}));
    assert_eq!(leaned["questionId"], "q-1");
    for stripped in [
        "declaration",
        "context",
        "body",
        "options",
        "recommendation",
        "recommendations",
        "blockedOn",
        "priority",
        "pr",
    ] {
        assert!(leaned.get(stripped).is_none(), "must strip `{stripped}`");
    }

    // 2. Idempotent on already-leaned row (top-level `question` preserved without `declaration`).
    assert_eq!(
        crate::needs_human::lean_resolved_need(leaned.clone()),
        leaned
    );

    // 3. Blank top-level `question` falls back to `declaration.question`.
    let blank_top = json!({
        "id": "decision:t1:q2",
        "kind": "decision",
        "threadId": "t1",
        "threadTitle": "Worker",
        "title": "Rollout 2",
        "url": "thread:t1",
        "resolution": "answered",
        "resolvedAt": "2026-12-09T10:01:00Z",
        "resolved": true,
        "question": "   ",
        "declaration": {"kind": "decision", "question": "Fallback question?"},
    });
    assert_eq!(
        crate::needs_human::lean_resolved_need(blank_top)["question"],
        "Fallback question?"
    );

    // 4. PR approval without a question omits `question` cleanly.
    let pr_approval = json!({
        "id": "pr_approval:t1:https://github.com/acme/repo/pull/1:PR #1",
        "kind": "decision",
        "threadId": "t1",
        "threadTitle": "Worker",
        "title": "PR #1",
        "url": "https://github.com/acme/repo/pull/1",
        "resolution": "merged",
        "resolvedAt": "2026-12-09T10:02:00Z",
        "resolved": true,
        "prState": "MERGED",
        "declaration": {"kind": "pr_approval", "title": "PR #1"},
    });
    let leaned_pr = crate::needs_human::lean_resolved_need(pr_approval);
    assert!(leaned_pr.get("question").is_none());
    assert_eq!(leaned_pr["prState"], "MERGED");
}

#[test]
fn merge_remote_state_slims_unwarped_and_bounds_resolved_needs() {
    let mut all_hosts = std::collections::HashMap::new();
    all_hosts.insert("local-1".into(), "hub".into());
    all_hosts.insert("local-2".into(), "hub".into());
    all_hosts.insert("remote-1".into(), "peer-a".into());
    let make_full_resolved = |i: usize, tid: &str, top_level_question: bool| {
        let q = format!("Question {tid} #{i:02}?");
        let mut entry = json!({
            "id": format!("dec-{tid}-{i:02}"),
            "kind": "decision",
            "threadId": tid,
            "threadTitle": format!("Thread {tid}"),
            "title": format!("Title {i}"),
            "url": format!("thread:{tid}"),
            "resolution": "answered",
            "resolvedAt": format!("2026-12-09T{:02}:{:02}:00Z", 10 + i / 60, i % 60),
            "resolved": true,
            "questionId": format!("q-{i}"),
            "context": "huge context ".repeat(50),
            "declaration": {
                "kind": "decision",
                "question": q,
                "context": "huge duplicate ".repeat(50),
            },
        });
        if top_level_question {
            entry["question"] = json!(q);
        }
        entry
    };
    let local_state = json!({
        "threads": [
            {"id": "local-1", "title": "Local 1", "host": "hub", "status": "running", "warp": null, "parent": null, "cwd": "/repo", "model": "m"},
            {"id": "local-2", "title": "Local 2", "host": "hub", "status": "idle", "warp": null, "parent": null, "cwd": "/repo", "model": "m"}
        ],
        "warps": [],
        "unwarped": [],
        "alerts": {},
        "needsHuman": [],
        "resolvedNeeds": (0..30).map(|i| make_full_resolved(i, "local-1", false))
            .chain((30..40).map(|i| make_full_resolved(i, "local-2", false)))
            .collect::<Vec<_>>(),
        "stats": {"threads": {"running": 1, "waiting": 0, "idle": 1, "failed": 0}, "questionsPending": 0, "workersSpawnedToday": 0, "details": {"prs": [], "waiting": [], "running": []}},
    });
    let remote_state = json!({
        "threads": [
            {"id": "remote-1", "title": "Remote 1", "host": "peer-a", "status": "idle", "warp": null, "parent": null, "cwd": "/remote", "model": "m"}
        ],
        "warps": [],
        "unwarped": [],
        "alerts": {},
        "needsHuman": [{"id": "n-remote", "threadId": "remote-1", "dismissed": false}],
        "resolvedNeeds": (40..70).map(|i| make_full_resolved(i, "remote-1", true)).collect::<Vec<_>>(),
        "stats": {"threads": {"running": 0, "waiting": 0, "idle": 1, "failed": 0}, "questionsPending": 0, "workersSpawnedToday": 0, "details": {"prs": [], "waiting": [], "running": []}},
    });
    let merged = crate::state::merge_remote_state(
        local_state,
        "hub",
        &all_hosts,
        &std::collections::HashSet::from(["local-1".into(), "local-2".into()]),
        &std::collections::HashMap::new(),
        None,
        vec![("peer-a".into(), remote_state)],
        Vec::new(),
        json!([{"id": "n-local", "threadId": "local-1", "ownerHost": "hub", "dismissed": false}]),
        &crate::state::StateFilter {
            needs_human: Some(true),
            ..Default::default()
        },
    );
    let threads = merged["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 2, "local-2 filtered out by needsHuman=true");
    let unwarped = merged["unwarped"].as_array().unwrap();
    assert_eq!(unwarped.len(), 2);
    for ptr in unwarped {
        assert_eq!(ptr.as_object().unwrap().len(), 3, "compact pointer: {ptr}");
        assert!(ptr.get("cwd").is_none());
    }
    let resolved = merged["resolvedNeeds"].as_array().unwrap();
    assert_eq!(resolved.len(), crate::needs_human::RESOLVED_NEEDS_LIMIT);
    assert_eq!(resolved.len(), 50);
    assert!(
        resolved.iter().all(|r| r["threadId"] != "local-2"),
        "filtered-out thread's resolved needs must be excluded"
    );
    assert!(
        resolved
            .iter()
            .all(|r| r.get("declaration").is_none() && r.get("context").is_none()),
        "older peer resolvedNeeds blobs must also be stripped"
    );
    assert!(
        resolved.iter().all(|r| r["question"]
            .as_str()
            .is_some_and(|q| q.starts_with("Question "))),
        "both top-level and declaration.question must be preserved after merge"
    );
    // Sorted newest first: remote-1 69..40 (30 entries) + local-1 29..10 (20 entries) = 50.
    assert_eq!(resolved[0]["resolvedAt"], "2026-12-09T11:09:00Z");
    assert_eq!(resolved[0]["question"], "Question remote-1 #69?");
    assert_eq!(resolved[49]["resolvedAt"], "2026-12-09T10:10:00Z");
    assert_eq!(resolved[49]["question"], "Question local-1 #10?");
}

/// Pure-Rust before-vs-after payload benchmark on a realistic multi-thread CoS
/// store (25 active threads, 10 retired threads, 50 resolved needs, 20 PRs
/// with 32 checks each, 50 requests, 100 journal entries, 20 questions).
#[test]
fn state_and_read_thread_payload_hygiene_benchmark() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cos = create(&mut store, root.path())?;
    store.set_delegate(&cos, true)?;
    let warps: Vec<String> = (0..3)
        .map(|i| Ok(store.create_warp(&format!("Warp {i}"))?.id))
        .collect::<Result<_>>()?;
    store.assign_warp(&cos, Some(&warps[0]))?;

    let mut active_threads = vec![cos.clone()];
    for i in 0..24 {
        let tid = create(&mut store, root.path())?;
        let mut t = store.thread(&tid)?;
        t.title = format!("Worker {i:02}: ship module {i} and watch CI");
        if i >= 10 {
            t.warp = Some(warps[i % warps.len()].clone());
        }
        store.save_thread(&t)?;
        store.event(&json!({
            "threadId": tid,
            "kind": "item",
            "item": {
                "id": format!("reply-{i}"),
                "threadId": tid,
                "kind": "assistant",
                "state": "complete",
                "text": "Finished implementing changes and running full validation checks. ".repeat(8),
                "at": format!("2026-12-09T10:{:02}:00Z", i)
            }
        }))?;
        active_threads.push(tid);
    }
    let mut retired_threads = Vec::new();
    for _ in 0..10 {
        let tid = create(&mut store, root.path())?;
        retired_threads.push(tid);
    }

    // Seed 50 resolved needs across active and retired threads with realistic context/options/declaration blobs.
    let context_blob = "Situation: overnight worker finished validation and hit a policy boundary. Problem: deploying directly requires confirmation. Proposed fix: approve the staged rollout after checking the diff and canary metrics. ".repeat(3);
    for i in 0..50 {
        let tid = if i < 30 {
            &active_threads[i % active_threads.len()]
        } else {
            &retired_threads[(i - 30) % retired_threads.len()]
        };
        let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "decision",
            "url": format!("thread:{tid}"),
            "title": format!("Approve rollout step #{i:02}"),
            "question": format!("Approve staged rollout step #{i:02}?"),
            "blocked_on": "Confirm whether to proceed with the staged rollout.",
            "context": context_blob,
            "options": ["Approve staged rollout", "Hold for manual review", "Rollback"],
            "recommendation": "Approve staged rollout",
            "priority": "p1",
        }))?;
        let declared = store.declare_needs(tid, Some(&format!("n-{i}")), &[need])?;
        let need_id = declared[0]["id"].as_str().unwrap().to_owned();
        store.resolve_need(tid, crate::needs_human::ResolveNeed { need: need_id })?;
    }
    for tid in &retired_threads {
        let mut t = store.thread(tid)?;
        t.placement = Placement::Retired;
        store.save_thread(&t)?;
    }

    // Seed 20 PRs (each with 30 passed checks + 2 failing/pending checks), 50 requests, 100 journal entries, 20 questions on `cos`.
    let checks: Vec<Value> = (0..30)
        .map(|c| {
            json!({
                "name": format!("ci/check-{c:02}-ubuntu-latest-rust-clippy-and-unit-tests"),
                "state": "passed",
                "required": c < 15,
                "url": format!("https://github.com/acme/repo/actions/runs/900000{c}/job/123456{c}")
            })
        })
        .chain([
            json!({"name": "ci/required-build", "state": "pending", "required": true, "url": "https://github.com/acme/repo/actions/runs/9000099/job/1"}),
            json!({"name": "ci/lint", "state": "failed", "required": true, "url": "https://github.com/acme/repo/actions/runs/9000099/job/2"}),
        ])
        .collect();
    for p in 0..20 {
        let url = format!("https://github.com/acme/repo/pull/{}", 1000 + p);
        store.save_pr(
            &cos,
            json!({
                "id": url,
                "url": url,
                "number": 1000 + p,
                "title": format!("Feature PR #{p}"),
                "state": "OPEN",
                "mergeable": "MERGEABLE",
                "checks": "failed",
                "reviewDecision": "APPROVED",
                "checkDetails": checks,
            }),
        )?;
    }
    for r in 0..50 {
        let req_id = format!("req-{r:02}");
        let state_str = if r < 45 { "completed" } else { "active" };
        let body = json!({
            "id": req_id,
            "threadId": cos,
            "caller": {"kind": "user"},
            "state": state_str,
            "startedSeq": r + 1,
            "inputId": format!("in-{r:02}"),
            "outcome": if r < 45 { Value::String("replied".into()) } else { Value::Null },
        });
        store.conn.execute(
            "INSERT INTO requests(id,thread_id,body) VALUES(?1,?2,?3)",
            rusqlite::params![req_id, cos, body.to_string()],
        )?;
    }
    for j in 0..100 {
        store.journal(
            &cos,
            "note",
            &format!("Journal entry #{j:03}: observed worker progress and CI check transition"),
            json!({"step": j, "detail": "status update"}),
        )?;
    }
    for q in 0..20 {
        let item = store.ask_question(
            &cos,
            json!({"questions": [{"question": format!("Decision question #{q:02}?"), "options": ["A", "B"]}]}),
        )?;
        if q < 18 {
            store.conn.execute(
                "UPDATE items SET body=json_set(body,'$.state','resolved') WHERE thread_id=?1 AND id=?2",
                rusqlite::params![cos, item.id],
            )?;
        }
    }

    // Measure AFTER payloads.
    let state_all = store.state(&cos, query(json!({})))?;
    let state_needs = store.state(&cos, query(json!({"needsHuman": true})))?;
    let read_records = store.read_thread(
        &cos,
        crate::records::ReadThread {
            id: None,
            view: Some(crate::records::ThreadView::Records),
            before: None,
        },
    )?;
    let full_details = store.details(&cos)?;

    // Reconstruct exact pre-change (baseline) `state` payloads on the same store for apples-to-apples comparison.
    let all_raw_resolved: Vec<Value> = crate::store::rows(
        &store.conn,
        "SELECT body FROM human_decisions WHERE json_extract(body,'$.resolved')=1 ORDER BY json_extract(body,'$.resolvedAt') DESC LIMIT 100",
        [],
    )?;
    let mut baseline_state_all = state_all.clone();
    baseline_state_all["resolvedNeeds"] = json!(all_raw_resolved);
    let baseline_unwarped: Vec<Value> = state_all["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["warp"].is_null() && t["parent"].is_null())
        .cloned()
        .collect();
    baseline_state_all["unwarped"] = json!(baseline_unwarped);

    let mut baseline_state_needs = state_needs.clone();
    baseline_state_needs["resolvedNeeds"] = json!(all_raw_resolved);
    let baseline_needs_unwarped: Vec<Value> = state_needs["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["warp"].is_null() && t["parent"].is_null())
        .cloned()
        .collect();
    baseline_state_needs["unwarped"] = json!(baseline_needs_unwarped);

    // Reconstruct exact pre-change (baseline) `read_thread(view=records)` (full details + raw resolvedNeeds + needsHuman).
    let mut baseline_read_records = full_details.clone();
    baseline_read_records["needsHuman"] = read_records["needsHuman"].clone();
    let cos_raw_resolved: Vec<Value> = crate::store::rows(
        &store.conn,
        "SELECT body FROM human_decisions WHERE thread_id=?1 AND json_extract(body,'$.resolved')=1 ORDER BY json_extract(body,'$.resolvedAt') DESC LIMIT 100",
        [&cos],
    )?;
    baseline_read_records["resolvedNeeds"] = json!(cos_raw_resolved);

    let bytes = |v: &Value| serde_json::to_string(v).unwrap().len();
    let (state_before, state_after) = (bytes(&baseline_state_all), bytes(&state_all));
    let (needs_before, needs_after) = (bytes(&baseline_state_needs), bytes(&state_needs));
    let (records_before, records_after) = (bytes(&baseline_read_records), bytes(&read_records));

    let report = json!({
        "state_unfiltered": {
            "before_bytes": state_before,
            "after_bytes": state_after,
            "before_est_tokens": state_before.div_ceil(4),
            "after_est_tokens": state_after.div_ceil(4),
            "reduction_pct": ((state_before - state_after) as f64 * 100.0 / state_before as f64),
        },
        "state_needs_human_true": {
            "before_bytes": needs_before,
            "after_bytes": needs_after,
            "before_est_tokens": needs_before.div_ceil(4),
            "after_est_tokens": needs_after.div_ceil(4),
            "reduction_pct": ((needs_before - needs_after) as f64 * 100.0 / needs_before as f64),
        },
        "read_thread_records": {
            "before_bytes": records_before,
            "after_bytes": records_after,
            "before_est_tokens": records_before.div_ceil(4),
            "after_est_tokens": records_after.div_ceil(4),
            "reduction_pct": ((records_before - records_after) as f64 * 100.0 / records_before as f64),
        },
    });
    println!("PAYLOAD_HYGIENE_BENCHMARK_JSON={report}");

    // Assert dramatic payload reductions and strict bounds.
    assert!(
        state_after * 2 < state_before,
        "expected >50% reduction in unfiltered state: {report}"
    );
    assert!(
        needs_after * 2 < needs_before,
        "expected >50% reduction in needsHuman=true state: {report}"
    );
    assert!(
        records_after * 3 < records_before,
        "expected >66% reduction in read_thread(view=records): {report}"
    );
    assert_eq!(read_records["requests"].as_array().unwrap().len(), 10);
    assert_eq!(
        read_records["journal"].as_array().unwrap().len(),
        crate::records::READ_THREAD_JOURNAL_LIMIT
    );
    assert_eq!(read_records["questions"].as_array().unwrap().len(), 7);
    assert_eq!(
        read_records["prs"][0]["checkDetails"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // `Store::details()` stays full and untouched for archives/exports (20 standalone + 2 decision questions = 22).
    assert_eq!(full_details["requests"].as_array().unwrap().len(), 50);
    assert!(full_details["journal"].as_array().unwrap().len() >= 100);
    assert_eq!(full_details["questions"].as_array().unwrap().len(), 22);
    assert_eq!(
        full_details["prs"][0]["checkDetails"]
            .as_array()
            .unwrap()
            .len(),
        32
    );
    Ok(())
}

#[test]
fn resolved_decision_keeps_recorded_answer_in_state_and_read_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    let worker = create(&mut store, root.path())?;

    let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
        "kind": "decision",
        "url": format!("thread:{worker}"),
        "title": "Rollout target",
        "question": "Which channel should we target?",
        "blocked_on": "Choose the rollout channel.",
        "context": "Full context paragraph ".repeat(30),
        "options": ["Canary", "Stable"],
        "recommendation": "Canary",
        "priority": "p1",
    }))?;
    store.declare_needs(&worker, Some("n"), &[need])?;
    let open = store.needs_human(Some(&worker))?.remove(0);
    let q_item: crate::model::Item = serde_json::from_value(open.question.clone().unwrap())?;
    let qid = q_item.request.unwrap().questions[0].id.clone();
    store.answer_question(
        &worker,
        &q_item.id,
        std::collections::BTreeMap::from([(
            qid,
            serde_json::from_value(json!({
                "selected": ["Canary"],
                "text": "Run 30m soak first"
            }))?,
        )]),
    )?;

    let state = store.state(&staff, query(json!({})))?;
    let state_resolved = &state["resolvedNeeds"][0];
    assert_eq!(state_resolved["id"], open.id);
    assert_eq!(
        state_resolved["question"],
        "Which channel should we target?"
    );
    assert_eq!(state_resolved["resolution"], "answered");
    assert_eq!(
        state_resolved["answer"],
        json!({"selected": ["Canary"], "text": "Run 30m soak first"}),
        "state.resolvedNeeds must preserve the user's recorded answer"
    );
    assert!(state_resolved.get("declaration").is_none());
    assert!(state_resolved.get("context").is_none());

    let records = store.read_thread(
        &worker,
        crate::records::ReadThread {
            id: None,
            view: Some(crate::records::ThreadView::Records),
            before: None,
        },
    )?;
    let rec_resolved = &records["resolvedNeeds"][0];
    assert_eq!(rec_resolved, state_resolved);
    assert!(
        records["humanDecisions"]
            .as_array()
            .unwrap()
            .contains(rec_resolved),
        "read_thread(view=records).humanDecisions keeps recorded answer and matches resolvedNeeds"
    );
    Ok(())
}

/// Regression through the production `workflow::execute` entry point:
/// `workflow.rs` clears `local_query.filter.needs_human` before calling
/// `sidebar_scoped_with_ids` so `merge_remote_state` can apply the filter
/// against merged needs. When calm threads have >50 newer resolutions,
/// `state { filter: { needsHuman: true } }` must still return the matching
/// thread's older resolutions rather than crowding them out before filtering.
#[tokio::test]
async fn workflow_state_needs_human_filter_applies_resolution_limit_after_final_filtering()
-> Result<()> {
    struct Silent;
    impl crate::app::Events for Silent {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    store.event(&json!({"kind":"status","threadId":staff,"status":"running","turn":true}))?;
    let active_with_need = create(&mut store, root.path())?;
    let calm = create(&mut store, root.path())?;

    // First resolve 4 decisions on `active_with_need` (older resolvedAt).
    for i in 0..4 {
        let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "decision",
            "url": format!("thread:{active_with_need}"),
            "title": format!("Older matching decision {i:02}"),
            "question": format!("Older Q {i:02}?"),
            "blocked_on": "Decide",
            "context": "Context",
        }))?;
        let declared = store.declare_needs(&active_with_need, Some("n"), &[need])?;
        let need_id = declared[0]["id"].as_str().unwrap().to_owned();
        store.resolve_need(
            &active_with_need,
            crate::needs_human::ResolveNeed { need: need_id },
        )?;
    }
    // Open one active decision on `active_with_need` so it matches `needsHuman: true`.
    let open: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
        "kind": "decision",
        "url": format!("thread:{active_with_need}"),
        "title": "Currently open",
        "question": "Still open?",
        "blocked_on": "Answer",
        "context": "Waiting",
    }))?;
    store.declare_needs(&active_with_need, Some("open"), &[open])?;

    // Now resolve 55 NEWER decisions on `calm` (> RESOLVED_NEEDS_LIMIT = 50, does NOT match `needsHuman: true`).
    for i in 0..55 {
        let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "decision",
            "url": format!("thread:{calm}"),
            "title": format!("Newer calm decision {i:02}"),
            "question": format!("Calm Q {i:02}?"),
            "blocked_on": "Decide",
            "context": "Context",
        }))?;
        let declared = store.declare_needs(&calm, Some("n"), &[need])?;
        let need_id = declared[0]["id"].as_str().unwrap().to_owned();
        store.resolve_need(&calm, crate::needs_human::ResolveNeed { need: need_id })?;
    }

    let state = crate::app::State::new(
        crate::app::Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let core = crate::app::Core::new(
        std::sync::Arc::new(state),
        std::sync::Arc::new(Silent),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );

    let reply = crate::workflow::execute(
        &core,
        &staff,
        crate::tools::STATE,
        json!({"filter": {"needsHuman": true}}),
        true,
    )
    .await?;
    let threads = reply["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["id"], active_with_need);
    let resolved = reply["resolvedNeeds"].as_array().unwrap();
    assert_eq!(
        resolved.len(),
        4,
        "55 newer calm resolutions must not crowd out active_with_need's 4 resolutions: {resolved:?}"
    );
    assert!(resolved.iter().all(|entry| {
        entry["threadId"] == active_with_need
            && entry["question"]
                .as_str()
                .is_some_and(|q| q.starts_with("Older Q "))
    }));
    Ok(())
}
