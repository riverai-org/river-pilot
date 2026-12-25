use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Value, json};

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    delegation::Caller,
    model::{Item, ItemKind, ItemState, Persistence, Placement, Status},
    needs_human::{
        DecisionPriority, DeclaredKind, DeclaredNeed, NeedKind, NeedsHuman, ResolveNeed,
    },
    pr::{Check, CheckState},
    pr_tests::sticky_snapshot,
    records::{ReadThread, ThreadView},
    session::Request,
    store::Store,
    store_tests::create,
};

fn pr(number: u64) -> Value {
    let url = format!("https://github.com/acme/app/pull/{number}");
    json!({"id":url,"url":url,"number":number,"title":"Change","state":"OPEN","isDraft":false,"headRefOid":"head-1","checks":"passed","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","reviewDecision":"APPROVED","unresolvedReviews":0})
}

fn declaration(url: &str, title: &str) -> DeclaredNeed {
    serde_json::from_value(json!({"kind":"decision","url":url,"title":title,"question":title,"blocked_on":"Choose an option or provide details"})).unwrap()
}

fn stored_item(store: &Store, owner: &str, id: &str) -> Result<Item> {
    let body: String = store.conn.query_row(
        "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
        params![owner, id],
        |row| row.get(0),
    )?;
    Ok(serde_json::from_str(&body)?)
}

fn assert_resolution(store: &Store, owner: &str, id: &str, reason: &str) -> Result<()> {
    assert!(
        !store
            .needs_human(Some(owner))?
            .iter()
            .any(|need| need.id == id)
    );
    for view in [
        ThreadView::Records,
        ThreadView::State,
        ThreadView::Transcript,
    ] {
        let read = store.read_thread(
            owner,
            ReadThread {
                id: None,
                view: Some(view),
                before: None,
            },
        )?;
        let resolved = read["resolvedNeeds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|need| need["id"] == id)
            .unwrap();
        assert_eq!(resolved["resolved"], true);
        assert_eq!(resolved["resolution"], reason);
        assert!(resolved["resolvedAt"].as_str().is_some());
        if let Some(question) = resolved["questionId"].as_str() {
            let item = stored_item(store, owner, question)?;
            assert_eq!(item.state, ItemState::Resolved);
            assert!(item.done_at.is_some());
        }
        if matches!(view, ThreadView::Records) {
            assert!(
                read["humanDecisions"]
                    .as_array()
                    .unwrap()
                    .contains(resolved)
            );
        }
    }
    let count: i64 = store.conn.query_row(
        "SELECT count(*) FROM journal WHERE kind='resolved' AND json_extract(data,'$.id')=?1 AND json_extract(data,'$.resolution')=?2",
        params![id, reason], |row| row.get(0),
    )?;
    assert_eq!(count, 1);
    Ok(())
}

#[test]
fn an_attached_pr_alone_is_never_listed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let staff = create(&mut store, root.path())?;
    store.set_delegate(&staff, true)?;
    for decision in ["REVIEW_REQUIRED", "APPROVED"] {
        let mut value = pr(1);
        value["headRefOid"] = json!("d22594bf953132987cd025ed464d70137a0c2eab");
        value["reviewDecision"] = json!(decision);
        store.save_pr(&owner, value.clone())?;
        assert_eq!(
            crate::needs_human::pr_kind(&store.details(&owner)?["prs"][0])
                .unwrap()
                .0,
            NeedKind::PrApproval
        );
        for status in [Status::Idle, Status::Running, Status::Failed] {
            let mut thread = store.thread(&owner)?;
            thread.status = status;
            store.save_thread(&thread)?;
            let needs = store.needs_human(Some(&owner))?;
            let state = store.state(&staff, Default::default())?;
            assert_eq!(state["needsHuman"], json!(needs));
            assert!(needs.is_empty(), "an attached PR alone is never listed");
        }
    }
    Ok(())
}

#[test]
fn approval_readiness_requires_a_successful_recent_observation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    for decision in ["REVIEW_REQUIRED", "APPROVED"] {
        let mut value = pr(1);
        value["reviewDecision"] = json!(decision);
        let url = value["url"].as_str().unwrap().to_owned();
        let merge = decision == "APPROVED";
        store.save_pr(&owner, value.clone())?;
        assert_eq!(attached_label(&store, &owner)? == "merge", merge);
        store.pr_error(&owner, &url, "PR refresh unavailable")?;
        assert_ne!(attached_label(&store, &owner)?, "merge");
        store.save_pr(&owner, value.clone())?;
        assert_eq!(attached_label(&store, &owner)? == "merge", merge);
        for checked_at in [Value::Null, json!("invalid"), json!("2020-01-01T00:00:00Z")] {
            store.conn.execute(
                "UPDATE prs SET body=json_set(body,'$.lastCheckedAt',json(?2)) WHERE id=?1",
                params![url, checked_at.to_string()],
            )?;
            assert_ne!(attached_label(&store, &owner)?, "merge");
            store.save_pr(&owner, value.clone())?;
            assert_eq!(attached_label(&store, &owner)? == "merge", merge);
        }
    }
    Ok(())
}

#[test]
fn a_late_refresh_keeps_a_declared_approval_of_another_threads_pr() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let declarer = create(&mut store, root.path())?;
    let value = pr(106);
    let url = value["url"].as_str().unwrap().to_owned();
    store.save_pr(&owner, value)?;
    let approval: DeclaredNeed =
        serde_json::from_value(json!({"kind":"pr_approval","url":url,"title":"Merge it"}))?;
    store.declare_needs(&declarer, Some("n"), &[approval])?;
    store.conn.execute(
        "UPDATE prs SET body=json_set(body,'$.lastCheckedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now','-210 seconds'))",
        [],
    )?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1, "{needs:#?}");
    assert_eq!(needs[0].kind, NeedKind::PrApproval);
    assert_eq!(needs[0].pr.as_ref().unwrap()["readyToMerge"], true);
    Ok(())
}

struct DisplayedNeeds(tokio::sync::watch::Sender<Value>);

impl Events for DisplayedNeeds {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        if name == "river-pilot-needs-human" {
            self.0.send_replace(payload);
        }
        Ok(())
    }
}

#[test]
fn question_dismissal_does_not_answer_or_resume_and_new_questions_reappear() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let question = store.ask_question(&id, json!({"questions":[{"question":"Choose"}]}))?;
    let before = store.thread(&id)?;
    let need = store.needs_human(None)?.remove(0);
    store.set_need_dismissed(&id, &need.id, Some(&need.version), true)?;
    assert_eq!(store.pending_question(&id)?.unwrap().id, question.id);
    assert_eq!(store.thread(&id)?.status, before.status);
    assert_eq!(store.thread(&id)?.queue_paused, before.queue_paused);
    assert!(store.needs_human(None)?[0].dismissed);
    drop(store);
    let mut store = Store::open(root.path())?;
    assert!(store.needs_human(None)?[0].dismissed);
    store.set_need_dismissed(&id, &need.id, None, false)?;
    assert!(!store.needs_human(None)?[0].dismissed);
    store.set_need_dismissed(&id, &need.id, None, true)?;
    let answers = question
        .request
        .unwrap()
        .questions
        .into_iter()
        .map(|question| {
            Ok((
                question.id,
                serde_json::from_value(json!({"skipped":true}))?,
            ))
        })
        .collect::<Result<_>>()?;
    store.answer_question(&id, &question.id, answers)?;
    assert!(store.needs_human(None)?.is_empty());
    let next = store.ask_question(&id, json!({"questions":[{"question":"Choose"}]}))?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1);
    assert_eq!(needs[0].item_id.as_deref(), Some(next.id.as_str()));
    assert_ne!(needs[0].id, need.id);
    assert!(!needs[0].dismissed);
    Ok(())
}

#[test]
fn approval_dismissal_leaves_it_pending_and_new_approval_reappears() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    let approval = |item: &str, state: &str| json!({"kind":"item","threadId":id,"item":{"id":item,"threadId":id,"kind":"approval","state":state,"text":"Send team message?"}});
    store.event(&approval("first", "pending"))?;
    let before = store.thread(&id)?;
    let need = store.needs_human(None)?.remove(0);
    store.set_need_dismissed(&id, &need.id, None, true)?;
    assert!(store.needs_human(None)?[0].dismissed);
    assert_eq!(store.thread(&id)?.status, before.status);
    assert_eq!(store.thread(&id)?.active_turn, before.active_turn);
    store.set_need_dismissed(&id, &need.id, None, false)?;
    assert!(!store.needs_human(None)?[0].dismissed);
    store.set_need_dismissed(&id, &need.id, None, true)?;
    store.event(&approval("second", "pending"))?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 2);
    assert!(
        needs
            .iter()
            .any(|need| need.item_id.as_deref() == Some("first") && need.dismissed)
    );
    assert!(
        needs
            .iter()
            .any(|need| need.item_id.as_deref() == Some("second") && !need.dismissed)
    );
    store.event(&approval("first", "resolved"))?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1);
    assert!(!needs[0].dismissed);
    Ok(())
}

#[test]
fn legacy_decision_dismissals_migrate_and_redeclaration_creates_current_questions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let url = format!("thread:{id}");
    let need_id = format!("decision:{id}:{url}:Choose");
    let body = json!({
        "id":need_id,"kind":"decision","title":"Choose","url":url,
        "threadId":id,"threadTitle":"Legacy title","since":"2020-01-01T00:00:00Z",
        "dismissedAt":"2026-10-20T00:00:00Z"
    });
    store.conn.execute(
        "INSERT INTO human_decisions VALUES(?1,?2,?3)",
        params![need_id, id, body.to_string()],
    )?;
    drop(store);
    let store = Store::open(root.path())?;
    let legacy = store.needs_human(None)?.remove(0);
    assert!(legacy.dismissed);
    assert!(legacy.legacy);
    assert!(legacy.question.is_none());
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.needs_human(None)?, vec![legacy]);
    store.set_need_dismissed(&id, &need_id, None, false)?;
    drop(store);
    let mut store = Store::open(root.path())?;
    assert!(!store.needs_human(None)?[0].dismissed);
    store.set_need_dismissed(&id, &need_id, None, true)?;
    store.declare_needs(
        &id,
        Some("n2"),
        &[
            declaration(&url, "Choose"),
            declaration(&url, "New decision"),
        ],
    )?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 3);
    let legacy = needs.iter().find(|need| need.id == need_id).unwrap();
    assert!(legacy.dismissed && legacy.legacy && legacy.question.is_none());
    assert_eq!(
        needs
            .iter()
            .filter(|need| !need.dismissed && !need.legacy && need.question.is_some())
            .count(),
        2
    );
    Ok(())
}

#[test]
fn attached_prs_alone_never_reach_needs_you_and_a_required_review_needs_a_declaration() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    for number in [102, 103, 104, 105] {
        let mut value = pr(number);
        if number == 102 {
            value["reviewDecision"] = json!("APPROVED");
            value["mergeStateStatus"] = json!("CLEAN");
        }
        if number == 104 {
            value["reviewDecision"] = json!("REVIEW_REQUIRED");
            value["mergeStateStatus"] = json!("BLOCKED");
        }
        if number == 105 {
            value["state"] = json!("MERGED");
        }
        store.save_pr(&id, value)?;
    }
    assert!(store.needs_human(None)?.is_empty());
    store.declare_needs(
        &id,
        Some("review"),
        &[declaration(
            "https://github.com/acme/app/pull/104",
            "Provide the required review",
        )],
    )?;
    let decision = store
        .needs_human(None)?
        .into_iter()
        .find(|need| need.url.ends_with("/104"))
        .unwrap();
    assert_eq!(decision.kind, NeedKind::Decision);
    assert!(decision.question.is_some());
    let mut merged = pr(102);
    merged["state"] = json!("MERGED");
    store.save_pr(&id, merged)?;
    assert_eq!(store.needs_human(None)?.len(), 1);
    store.declare_needs(
        &id,
        Some("n"),
        &[DeclaredNeed {
            kind: DeclaredKind::PrApproval,
            ..declaration("https://github.com/acme/app/pull/102", "Merge it")
        }],
    )?;
    assert_eq!(
        store.needs_human(None)?.len(),
        1,
        "an approval of a merged PR resolves at once"
    );
    store.declare_needs(
        &id,
        Some("n2"),
        &[declaration(
            "https://github.com/acme/app/pull/102",
            "Revert it",
        )],
    )?;
    assert_eq!(
        store.needs_human(None)?.len(),
        2,
        "a decision on a merged PR stays open"
    );
    Ok(())
}

#[test]
fn an_armed_pr_awaits_approval_but_not_the_users_merge() {
    let mut value = pr(103);
    value["lastCheckedAt"] = json!(chrono::Utc::now().to_rfc3339());
    assert_eq!(
        crate::needs_human::pr_kind(&value),
        Some((NeedKind::PrApproval, "merge"))
    );
    value["autoMerge"] =
        json!({"enabledAt":"2026-10-28T16:00:00Z","enabledBy":"ada","mergeMethod":"SQUASH"});
    assert_eq!(crate::needs_human::pr_kind(&value), None);
    value["reviewDecision"] = json!("REVIEW_REQUIRED");
    value["mergeStateStatus"] = json!("BLOCKED");
    assert_eq!(
        crate::needs_human::pr_kind(&value),
        Some((NeedKind::PrApproval, "approve")),
        "auto-merge still waits for the required review"
    );
}

#[test]
fn excludes_prs_with_work_remaining_even_when_the_driver_is_idle_or_failed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    for (field, value) in [
        ("state", json!("CLOSED")),
        ("isDraft", json!(true)),
        ("checks", json!("pending")),
        ("checks", json!("none")),
        ("mergeable", json!("CONFLICTING")),
        ("mergeable", json!("UNKNOWN")),
        ("reviewDecision", json!("CHANGES_REQUESTED")),
        ("unresolvedReviews", json!(1)),
        ("mergeStateStatus", json!("BEHIND")),
    ] {
        let mut blocked = pr(1);
        blocked[field] = value;
        store.save_pr(&id, blocked)?;
        assert!(store.needs_human(None)?.is_empty(), "{field}");
    }
    let mut failed = pr(1);
    failed["checks"] = json!("failed");
    store.save_pr(&id, failed)?;
    assert!(store.needs_human(None)?.is_empty());
    for status in [
        Status::Idle,
        Status::Running,
        Status::Waiting,
        Status::Delegating,
        Status::Failed,
    ] {
        let mut thread = store.thread(&id)?;
        thread.status = status;
        store.save_thread(&thread)?;
        assert!(store.needs_human(None)?.is_empty());
    }
    Ok(())
}

#[test]
fn includes_questions_approvals_and_persisted_dismissible_decisions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let question = store.ask_question(
        &id,
        json!({"questions":[{"question":"Choose a direction"}]}),
    )?;
    let approval = create(&mut store, root.path())?;
    store.event(&json!({"kind":"status","threadId":approval,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"item","threadId":approval,"item":{"id":"approval","threadId":approval,"kind":"approval","state":"pending","text":"Send team message?"}}))?;
    store.declare_needs(
        &id,
        Some("notification"),
        &[declaration(&format!("thread:{id}"), "Choose next project")],
    )?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 3);
    assert!(needs.iter().any(
        |need| need.kind == NeedKind::Question && need.item_id.as_deref() == Some(&question.id)
    ));
    assert!(
        needs
            .iter()
            .any(|need| need.kind == NeedKind::Approval
                && need.item_id.as_deref() == Some("approval"))
    );
    let decision = needs
        .iter()
        .find(|need| need.kind == NeedKind::Decision)
        .unwrap();
    assert_eq!(decision.item_id.as_deref(), Some("notification"));
    store.set_need_dismissed(&id, &decision.id, None, true)?;
    store.set_need_dismissed(&id, &decision.id, None, true)?;
    store.declare_needs(
        &id,
        Some("notification-2"),
        &[declaration(&format!("thread:{id}"), "Choose next project")],
    )?;
    drop(store);
    let store = Store::open(root.path())?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 2);
    assert!(needs.iter().all(|need| !need.dismissed));
    assert!(needs.iter().any(
        |need| need.kind == NeedKind::Question && need.item_id.as_deref() == Some(&question.id)
    ));
    let current = needs
        .iter()
        .find(|need| need.kind == NeedKind::Decision)
        .unwrap();
    assert_eq!(current.id, decision.id);
    assert_eq!(current.item_id.as_deref(), Some("notification-2"));
    assert_ne!(
        current.question.as_ref().unwrap()["id"],
        decision.question.as_ref().unwrap()["id"]
    );
    Ok(())
}

#[test]
fn notifications_keep_individual_need_rows_through_dismissal_and_pr_closure() -> Result<()> {
    for stored_needs in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let owner = create(&mut store, root.path())?;
        let target = create(&mut store, root.path())?;
        let value = pr(1);
        let url = value["url"].as_str().unwrap();
        let declarations = vec![
            declaration(url, "Review change"),
            declaration(&format!("thread:{target}"), "Choose direction"),
        ];
        let notification = crate::notify::NotifyUser {
            message: "Two decisions".to_owned(),
            priority: crate::notify::Priority::Fyi,
            needs: declarations.clone(),
        }
        .into_item(&owner)?;
        let mut item = json!(notification);
        if !stored_needs {
            item.as_object_mut().unwrap().remove("needs");
        }
        store.event(&json!({"kind":"item","threadId":owner,"item":item}))?;
        store.declare_needs(&owner, Some(&notification.id), &declarations)?;
        let needs = store.needs_human(None)?;
        assert_eq!(needs.len(), 2);
        assert_ne!(needs[0].id, needs[1].id);
        for need in &needs {
            assert_eq!(need.item_id.as_deref(), Some(notification.id.as_str()));
            store.set_need_dismissed(&owner, &need.id, None, true)?;
        }
        let mut closed = value;
        closed["state"] = json!("CLOSED");
        store.observe_needs_pr(&closed)?;
        drop(store);
        let store = Store::open(root.path())?;
        let page = store.transcript_page(&owner, None)?;
        assert_eq!(page["items"][0]["needs"], json!(declarations));
        let found = store.transcript_item(&owner, &notification.id)?;
        assert_eq!(
            found["items"][0]["needs"],
            json!(declarations),
            "a single-item read names the needs as a page does"
        );
        let range = store.transcript_range(&owner, 0, None)?;
        assert_eq!(range["items"][0]["needs"], json!(declarations));
        let remaining = store.needs_human(None)?;
        assert_eq!(remaining.len(), 2, "a PR closing leaves decisions open");
        assert!(remaining.iter().all(|need| need.dismissed));
    }
    Ok(())
}

#[test]
fn pr_approvals_follow_pr_lifecycle_and_decisions_outlive_it() -> Result<()> {
    for state in ["MERGED", "CLOSED"] {
        for attached in [false, true] {
            let root = tempfile::tempdir()?;
            let mut store = Store::open(root.path())?;
            let owner = create(&mut store, root.path())?;
            store.set_delegate(&owner, true)?;
            let mut value = pr(1);
            let url = value["url"].as_str().unwrap().to_owned();
            let approval = DeclaredNeed {
                kind: DeclaredKind::PrApproval,
                ..declaration(&url, "Shape")
            };
            let declarations = [
                approval,
                declaration(&url, "Shape"),
                declaration(&url, "Other"),
                declaration(&format!("thread:{owner}"), "Keep this decision"),
            ];
            store.declare_needs(&owner, Some("notification"), &declarations)?;
            if attached {
                store.save_pr(&owner, value.clone())?;
            } else {
                store.observe_needs_pr(&value)?;
            }
            assert_eq!(store.needs_human(None)?.len(), 4);
            let approval: String = store.conn.query_row(
                "SELECT id FROM human_decisions WHERE json_extract(body,'$.declaredKind')='pr_approval'",
                [],
                |row| row.get(0),
            )?;
            value["state"] = json!(state);
            if attached {
                store.save_pr(&owner, value)?;
            } else {
                store.observe_needs_pr(&value)?;
            }
            let remaining = store.needs_human(None)?;
            assert_eq!(remaining.len(), 3);
            assert!(
                remaining
                    .iter()
                    .all(|need| need.declared_kind == Some(DeclaredKind::Decision))
            );
            drop(store);
            let store = Store::open(root.path())?;
            assert_eq!(store.needs_human(None)?, remaining);
            assert_resolution(
                &store,
                &owner,
                &approval,
                if state == "MERGED" {
                    "pr_merged"
                } else {
                    "pr_closed"
                },
            )?;
            let records = store.read_thread(
                &owner,
                ReadThread {
                    id: None,
                    view: Some(ThreadView::Records),
                    before: None,
                },
            )?;
            for decision in records["humanDecisions"].as_array().unwrap() {
                if decision["url"] == url {
                    assert_eq!(decision["prState"], state);
                    assert_eq!(
                        decision["resolved"] == true,
                        decision["id"] == approval.as_str()
                    );
                } else {
                    assert!(decision.get("prState").is_none());
                    assert!(decision.get("resolved").is_none());
                }
            }
            let resolved: Vec<_> = records["journal"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["kind"] == "resolved")
                .collect();
            assert_eq!(resolved.len(), 1);
            assert_eq!(resolved[0]["data"]["prState"], state);
        }
    }
    Ok(())
}

#[test]
fn decisions_stay_open_across_pr_close_reopen_and_merge() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut value = pr(1);
    let url = value["url"].as_str().unwrap().to_owned();
    store.declare_needs(
        &owner,
        Some("notification"),
        &[declaration(&url, "Before close")],
    )?;
    let titles = |store: &Store| -> Result<Vec<String>> {
        Ok(store
            .needs_human(None)?
            .into_iter()
            .map(|need| need.title)
            .collect())
    };
    for state in ["CLOSED", "OPEN", "MERGED"] {
        value["state"] = json!(state);
        value["closedAt"] = json!(store.now()?);
        store.observe_needs_pr(&value)?;
        assert_eq!(titles(&store)?, ["Before close"], "{state}");
    }
    store.declare_needs(
        &owner,
        Some("after"),
        &[
            declaration(&url, "Before close"),
            declaration(&url, "After merge"),
            DeclaredNeed {
                kind: DeclaredKind::PrApproval,
                ..declaration(&url, "Approve")
            },
        ],
    )?;
    store.observe_needs_pr(&value)?;
    drop(store);
    let store = Store::open(root.path())?;
    let mut open = titles(&store)?;
    open.sort();
    assert_eq!(open, ["After merge", "Before close"]);
    Ok(())
}

#[test]
fn decision_prs_leave_the_refresh_list_once_merged() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut value = pr(107);
    let url = value["url"].as_str().unwrap().to_owned();
    store.declare_needs(
        &owner,
        Some("before"),
        &[declaration(&url, "Before the merge")],
    )?;
    let due = |store: &Store| -> Result<Vec<String>> {
        store.conn.execute(
            "UPDATE human_decisions SET body=json_set(body,'$.lastCheckedAt','2020-01-01T00:00:00Z')",
            [],
        )?;
        Ok(store
            .decision_prs_to_refresh()?
            .into_iter()
            .map(|(url, _)| url)
            .collect())
    };
    assert_eq!(due(&store)?, std::slice::from_ref(&url));
    store.save_pr(&owner, value.clone())?;
    assert!(
        due(&store)?.is_empty(),
        "the attached-PR refresh polls open PRs"
    );
    value["state"] = json!("MERGED");
    store.save_pr(&owner, value.clone())?;
    assert_eq!(store.needs_human(None)?.len(), 1);
    assert!(due(&store)?.is_empty());

    store.declare_needs(
        &owner,
        Some("after"),
        &[declaration(&url, "After the merge")],
    )?;
    store.conn.execute(
        "UPDATE human_decisions SET body=json_remove(body,'$.pr') WHERE json_extract(body,'$.title')='After the merge'",
        [],
    )?;
    store.conn.execute("DELETE FROM prs", [])?;
    assert_eq!(
        due(&store)?,
        std::slice::from_ref(&url),
        "a decision on an ended PR it never fetched gets one fetch"
    );
    store.conn.execute(
        "UPDATE human_decisions SET body=json_set(body,'$.pr.error','gh: rate limited') WHERE json_extract(body,'$.title')='After the merge'",
        [],
    )?;
    assert_eq!(
        due(&store)?,
        std::slice::from_ref(&url),
        "a failed fetch is retried"
    );
    store.observe_needs_pr(&value)?;
    assert!(due(&store)?.is_empty());
    assert_eq!(store.needs_human(None)?.len(), 2);
    Ok(())
}

#[test]
fn dismissed_declared_approvals_return_when_the_queue_ejects_an_unattached_pr() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut value = pr(102);
    value["lastCheckedAt"] = json!(store.now()?);
    let url = value["url"].as_str().unwrap().to_owned();
    store.declare_needs(
        &owner,
        Some("n"),
        &[DeclaredNeed {
            kind: DeclaredKind::PrApproval,
            ..declaration(&url, "Merge it")
        }],
    )?;
    store.observe_needs_pr(&value)?;
    let card = |store: &Store| -> Result<Option<NeedsHuman>> {
        Ok(store
            .needs_human(None)?
            .into_iter()
            .find(|need| need.kind == NeedKind::PrApproval))
    };
    let need = card(&store)?.context("ready card")?;
    store.set_need_dismissed(&owner, &need.id, None, true)?;
    assert!(card(&store)?.unwrap().dismissed);

    value["mergeQueue"] = json!({"state":"queued","position":1,"entryState":"QUEUED","enqueuedAt":"2026-10-28T16:00:00Z"});
    store.observe_needs_pr(&value)?;
    let queued = card(&store)?.context("queued card")?;
    assert_eq!(queued.action.as_deref(), Some("queued"));
    assert!(queued.dismissed);

    value["mergeQueue"] =
        json!({"state":"ejected","reason":"failed_checks","at":"2026-10-28T16:05:00Z"});
    store.observe_needs_pr(&value)?;
    let returned = card(&store)?.context("ejected card")?;
    assert!(!returned.dismissed, "an ejection restores the card");
    store.set_need_dismissed(&owner, &returned.id, None, true)?;
    store.observe_needs_pr(&value)?;
    assert!(
        card(&store)?.unwrap().dismissed,
        "re-observing the same ejection keeps a new dismissal"
    );
    Ok(())
}

#[test]
fn startup_resolves_cached_pr_approvals_once_without_losing_decisions() -> Result<()> {
    for state in ["MERGED", "CLOSED"] {
        for attached in [false, true] {
            let root = tempfile::tempdir()?;
            let mut store = Store::open(root.path())?;
            let owner = create(&mut store, root.path())?;
            let value = pr(1);
            let url = format!("{}/files", value["url"].as_str().unwrap());
            store.declare_needs(
                &owner,
                Some("notification"),
                &[
                    DeclaredNeed {
                        kind: DeclaredKind::PrApproval,
                        ..declaration(&url, "Approve")
                    },
                    declaration(&url, "Decision"),
                    declaration(&format!("thread:{owner}"), "Keep"),
                ],
            )?;
            store.conn.execute(
                "UPDATE human_decisions SET body=json_remove(body,'$.prUrl')",
                [],
            )?;
            if attached {
                store.save_pr(&owner, value.clone())?;
                store
                    .conn
                    .execute("UPDATE prs SET body=json_set(body,'$.state',?1)", [state])?;
            } else {
                store.conn.execute("UPDATE human_decisions SET body=json_set(body,'$.prState',?1) WHERE json_extract(body,'$.url')=?2", [state, url.as_str()])?;
            }
            drop(store);
            for _ in 0..2 {
                let store = Store::open(root.path())?;
                let mut titles: Vec<_> = store
                    .needs_human(None)?
                    .into_iter()
                    .map(|need| need.title)
                    .collect();
                titles.sort();
                assert_eq!(titles, ["Decision", "Keep"]);
                let resolved: i64 = store.conn.query_row("SELECT count(*) FROM journal WHERE kind='resolved' AND json_extract(data,'$.prState')=?1", [state], |row| row.get(0))?;
                assert_eq!(resolved, 1);
            }
        }
    }
    Ok(())
}

#[test]
fn accepted_pr_url_variants_resolve_without_changing_declaration_identity() -> Result<()> {
    for restart in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let owner = create(&mut store, root.path())?;
        let mut value = pr(1);
        let url = value["url"].as_str().unwrap().to_owned();
        let variants = [
            format!("{url}/"),
            format!("{url}/files"),
            url.replace("acme/app", "ACME/App"),
        ];
        let declarations: Vec<_> = variants
            .iter()
            .flat_map(|url| {
                [
                    declaration(url, "Decision"),
                    DeclaredNeed {
                        kind: DeclaredKind::PrApproval,
                        ..declaration(url, "Approve")
                    },
                ]
            })
            .collect();
        store.declare_needs(&owner, Some("notification"), &declarations)?;
        assert_eq!(store.needs_human(None)?.len(), 2, "one item per PR");
        store.observe_needs_pr(&value)?;
        let before = store.needs_human(None)?;
        assert_eq!(before.len(), 2);
        assert_eq!(
            before.iter().filter(|need| need.question.is_some()).count(),
            1
        );
        store.set_need_dismissed(&owner, &before[0].id, None, true)?;
        let before = store.needs_human(None)?;
        if restart {
            store.conn.execute(
                "UPDATE human_decisions SET body=json_remove(body,'$.prUrl')",
                [],
            )?;
            drop(store);
            store = Store::open(root.path())?;
            assert_eq!(store.needs_human(None)?, before);
        }
        store.save_pr(&owner, value.clone())?;
        assert_eq!(store.needs_human(None)?.len(), 2);
        value["state"] = json!("MERGED");
        store.observe_needs_pr(&value)?;
        store.save_pr(&owner, value)?;
        let open = store.needs_human(None)?;
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].declared_kind, Some(DeclaredKind::Decision));
        let resolved: i64 = store.conn.query_row(
            "SELECT count(*) FROM journal WHERE kind='resolved' AND json_extract(data,'$.resolution')='pr_merged'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(resolved, 3);
        store.declare_needs(&owner, Some("notification-2"), &declarations)?;
        assert_eq!(store.needs_human(None)?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn published_pr_approvals_disappear_on_the_next_sweep() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut value = pr(1);
    let url = value["url"].as_str().unwrap();
    store.declare_needs(
        &owner,
        Some("notification"),
        &[
            DeclaredNeed {
                kind: DeclaredKind::PrApproval,
                ..declaration(url, "Approve")
            },
            declaration(url, "Decision"),
            declaration(&format!("thread:{owner}"), "Keep"),
        ],
    )?;
    store.observe_needs_pr(&value)?;
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, mut displayed) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );
    let publisher = crate::needs_human::publish_periodically(&core, Duration::from_millis(5));
    let observations = async {
        displayed
            .wait_for(|needs| needs.as_array().is_some_and(|needs| needs.len() == 3))
            .await?;
        value["state"] = json!("MERGED");
        core.state.store.lock().observe_needs_pr(&value)?;
        displayed
            .wait_for(|needs| {
                needs.as_array().is_some_and(|needs| {
                    needs.len() == 2 && needs.iter().all(|need| need["title"] != "Approve")
                })
            })
            .await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            result = observations => result,
            () = publisher => anyhow::bail!("Needs-you publisher stopped before resolution"),
        }
    })
    .await
    .context("Waiting for published PR-backed need resolution")??;
    Ok(())
}

#[test]
fn subtree_pr_ownership_state_and_read_thread_share_the_same_items() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, root.path())?;
    let child = create(&mut store, root.path())?;
    let unrelated = create(&mut store, root.path())?;
    let warp = store.create_warp("Project")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &parent)?;
    store.declare_needs(
        &child,
        Some("n"),
        &[approval(pr(1)["url"].as_str().unwrap(), "Merge")],
    )?;
    store.declare_needs(
        &unrelated,
        Some("n"),
        &[approval(pr(2)["url"].as_str().unwrap(), "Merge")],
    )?;
    let need = store.needs_human(Some(&child))?.remove(0);
    assert_eq!(need.thread_id, child);
    assert_eq!(store.needs_human(Some(&parent))?.len(), 1);
    store.set_delegate(&parent, true)?;
    assert_eq!(
        store.state(&parent, Default::default())?["needsHuman"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for view in [
        ThreadView::Records,
        ThreadView::State,
        ThreadView::Transcript,
    ] {
        let read = store.read_thread(
            &parent,
            ReadThread {
                id: None,
                view: Some(view),
                before: None,
            },
        )?;
        assert_eq!(read["needsHuman"], json!([need]));
    }
    assert_eq!(store.needs_human(None)?.len(), 2);
    let mut failed = pr(1);
    failed["checks"] = json!("failed");
    store.save_pr(&child, failed)?;
    assert_eq!(
        store.needs_human(Some(&child))?[0].action.as_deref(),
        Some("checks failed")
    );
    for active in [&parent, &child] {
        let mut thread = store.thread(active)?;
        thread.status = Status::Running;
        store.save_thread(&thread)?;
        assert_eq!(store.needs_human(Some(&child))?.len(), 1);
        thread.status = Status::Idle;
        store.save_thread(&thread)?;
    }
    Ok(())
}

#[test]
fn decision_identity_uses_thread_and_question_and_redeclaration_resets_dismissal() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, root.path())?;
    let second = create(&mut store, root.path())?;
    let value = pr(1);
    let url = value["url"].as_str().unwrap();
    let declarations = [declaration(url, "Shape"), declaration(url, "Other")];
    for id in [&first, &second] {
        store.declare_needs(id, Some("notification"), &declarations)?;
        store.declare_needs(id, Some("repeat"), &declarations)?;
    }
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 4);
    let need = needs
        .iter()
        .find(|need| need.thread_id == first && need.title == "Shape")
        .unwrap();
    assert!(
        store
            .set_need_dismissed(&second, &need.id, None, true)
            .is_err()
    );
    store.set_need_dismissed(&first, &need.id, None, true)?;
    store.declare_needs(&first, Some("repeat-dismissed"), &declarations)?;
    drop(store);
    let mut store = Store::open(root.path())?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 4);
    assert!(needs.iter().all(|need| !need.dismissed));
    let current = needs.iter().find(|item| item.id == need.id).unwrap();
    assert_eq!(current.item_id.as_deref(), Some("repeat-dismissed"));
    assert_ne!(current.question, need.question);
    store.set_need_dismissed(&first, &need.id, None, true)?;
    store.declare_needs(&first, Some("approve"), &[approval(url, "Merge it")])?;
    let attached = store
        .needs_human(None)?
        .into_iter()
        .find(|need| need.kind == NeedKind::PrApproval)
        .unwrap();
    store.set_need_dismissed(&first, &attached.id, None, true)?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 5);
    assert_eq!(needs.iter().filter(|need| need.dismissed).count(), 2);
    store.set_need_dismissed(&first, &need.id, None, false)?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.iter().filter(|need| need.dismissed).count(), 1);
    assert!(
        needs
            .iter()
            .find(|need| need.id == attached.id)
            .unwrap()
            .dismissed
    );
    Ok(())
}

#[test]
fn legacy_decisions_migrate_kinds_ids_and_dismissals_without_recreating_missing_rows() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.set_delegate(&owner, true)?;
    let value = pr(1);
    let url = value["url"].as_str().unwrap();
    let declarations = vec![
        DeclaredNeed {
            kind: DeclaredKind::PrApproval,
            ..declaration(url, "Approve")
        },
        declaration(url, "Shape"),
        declaration(url, "Missing"),
    ];
    let notification = crate::notify::NotifyUser {
        message: "Needs".to_owned(),
        priority: crate::notify::Priority::Fyi,
        needs: declarations.clone(),
    }
    .into_item(&owner)?;
    store.event(&json!({"kind":"item","threadId":owner,"item":notification}))?;
    for title in ["Approve", "Shape", "Unknown"] {
        let id = format!("decision:{owner}:{url}:{title}");
        let body = json!({
            "id":id, "kind":"decision", "title":title, "url":url,
            "threadId":owner, "threadTitle":"Legacy title", "since":"2026-10-20T00:00:00Z",
            "itemId":notification.id, "prState":"OPEN", "lastCheckedAt":"2026-10-20T00:00:00Z"
        });
        store.conn.execute(
            "INSERT INTO human_decisions VALUES(?1,?2,?3)",
            [&id, &owner, &body.to_string()],
        )?;
        if title == "Approve" {
            store.conn.execute(
                "INSERT INTO dismissed_needs VALUES('decision',?1,'')",
                [&id],
            )?;
        }
        if title == "Shape" {
            store.conn.execute("UPDATE human_decisions SET body=json_set(body,'$.dismissedAt','2026-10-20T00:00:00Z') WHERE id=?1", [&id])?;
        }
    }
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.needs_human(None)?.len(), 3);
    store.observe_needs_pr(&value)?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 3);
    let approval = needs.iter().find(|need| need.title == "Approve").unwrap();
    assert_eq!(approval.id, format!("pr_approval:{owner}:{url}:Approve"));
    assert_eq!(approval.declared_kind, Some(DeclaredKind::PrApproval));
    assert!(approval.dismissed);
    assert!(!approval.legacy);
    let shape = needs.iter().find(|need| need.title == "Shape").unwrap();
    assert_eq!(shape.id, format!("decision:{owner}:{url}:Shape"));
    assert_eq!(shape.declared_kind, Some(DeclaredKind::Decision));
    assert!(shape.dismissed);
    assert!(shape.legacy);
    assert!(shape.question.is_none());
    let unknown = needs.iter().find(|need| need.title == "Unknown").unwrap();
    assert_eq!(unknown.declared_kind, Some(DeclaredKind::Decision));
    assert!(!unknown.dismissed);
    assert!(unknown.legacy);
    assert!(unknown.question.is_none());
    assert_eq!(
        store.state(&owner, Default::default())?["needsHuman"],
        json!(needs)
    );
    assert_eq!(
        store.transcript_page(&owner, None)?["items"][0]["needs"],
        json!(declarations)
    );
    let obsolete: i64 = store.conn.query_row(
        "SELECT count(*) FROM dismissed_needs WHERE id=?1",
        [format!("decision:{owner}:{url}:Approve")],
        |row| row.get(0),
    )?;
    assert_eq!(obsolete, 0);
    store.set_need_dismissed(&owner, &approval.id, None, false)?;
    store.set_need_dismissed(&owner, &shape.id, None, false)?;
    drop(store);
    let mut store = Store::open(root.path())?;
    assert!(store.needs_human(None)?.iter().all(|need| !need.dismissed));
    let mut merged = value;
    merged["state"] = json!("MERGED");
    store.observe_needs_pr(&merged)?;
    let titles: Vec<_> = store
        .needs_human(None)?
        .into_iter()
        .map(|need| need.title)
        .collect();
    assert_eq!(titles.len(), 2);
    assert!(titles.iter().all(|title| title != "Approve"));
    Ok(())
}

#[tokio::test]
async fn retired_threads_keep_their_decisions_until_an_answer_restores_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.declare_needs(
        &owner,
        Some("notification"),
        &[declaration(&format!("thread:{owner}"), "Choose direction")],
    )?;
    let need = store.needs_human(None)?.remove(0);
    assert!(!need.retired);
    store.patch(json!({"id":owner,"placement":"retired"}))?;
    drop(store);
    let store = Store::open(root.path())?;
    let kept = store.needs_human(None)?.remove(0);
    assert_eq!(kept.id, need.id);
    assert!(kept.retired);
    assert_eq!(store.need_resolutions(None)?, Vec::<Value>::new());
    let item: Item = serde_json::from_value(kept.question.unwrap())?;
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, _displayed) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );
    let delivering = core
        .state
        .agent
        .try_lock_delivery(&owner)
        .context("no delivery in progress")?;
    let answers = serde_json::from_value(json!({(item.id.clone()):{"text":"North"}}))?;
    crate::queue::answer_question(
        &core,
        &owner,
        &item.id,
        answers,
        None,
        core.state.agent.epochs(&owner),
    )?;
    let store = core.state.store.lock();
    assert_resolution(&store, &owner, &need.id, "answered")?;
    assert_eq!(store.thread(&owner)?.placement, Placement::Active);
    drop(store);
    drop(delivering);
    Ok(())
}

/// A linked host's catch-up asks `snapshot_since` with a 30 s deadline; its
/// sweep of settled questions reads on a reader, so a writer held by other
/// work never delays it, and a settled question still resolves its need.
#[tokio::test]
async fn needs_reconcile_on_a_reader_and_take_the_writer_only_to_resolve() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.declare_needs(
        &owner,
        Some("notification"),
        &[declaration(&format!("thread:{owner}"), "Choose direction")],
    )?;
    let need = store.needs_human(None)?.remove(0);
    let question: Item =
        serde_json::from_value(need.question.clone().context("the need has no question")?)?;
    store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.state','resolved') WHERE thread_id=?1 AND id=?2",
        params![owner, question.id],
    )?;
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, _displayed) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );
    crate::needs_human::emit(&core)?;
    let resolution: Option<String> = core.state.store.lock().conn.query_row(
        "SELECT json_extract(body,'$.resolution') FROM human_decisions WHERE id=?1",
        [&need.id],
        |row| row.get(0),
    )?;
    assert_eq!(resolution.as_deref(), Some("answered"));

    let (generation, after) = {
        let store = core.state.store.lock();
        (
            crate::log::generation(&store.conn)?,
            crate::log::head(&store.conn)?.0,
        )
    };
    let (locked, held) = std::sync::mpsc::channel();
    let writer = {
        let core = core.clone();
        std::thread::Builder::new()
            .name("holds-the-writer".into())
            .spawn(move || {
                let _store = core.state.store.lock();
                locked.send(()).unwrap();
                std::thread::sleep(Duration::from_secs(3));
            })?
    };
    held.recv()?;
    let answered = tokio::time::timeout(Duration::from_secs(1), async {
        let since = crate::session::handle(
            &core,
            Actor::Peer("hub".into()),
            Request::SnapshotSince {
                generation,
                after,
                refresh: Vec::new(),
                need_digests: None,
                repos_digest: None,
            },
        )
        .await?;
        let whole =
            crate::session::handle(&core, Actor::Peer("hub".into()), Request::Snapshot).await?;
        Ok::<_, anyhow::Error>((since, whole))
    })
    .await;
    writer.join().unwrap();
    let (since, whole) = answered.context("a snapshot waited for the writer")??;
    assert_eq!(since["partial"], true, "{since}");
    assert!(
        whole["threads"]
            .as_array()
            .is_some_and(|threads| !threads.is_empty())
    );
    Ok(())
}

/// A citation marker a provider left unresolved.
const MARKER: &str = "\u{e200}cite\u{e202}turn310217search6\u{e201}";

#[tokio::test]
async fn notifications_validate_every_decision_before_publishing_or_creating_questions()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, displayed) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );
    let valid = json!(declaration(
        &format!("thread:{owner}"),
        "Choose a direction"
    ));
    let no_question = "A decision requires a question the user can answer";
    let empty_question = "Question must not be empty";
    let no_blocked_on = "A decision requires blocked_on: what must the user do or provide?";
    let no_title = "Needs-you title must not be empty";
    let bad_url = "Needs-you URL must be a thread:<id> link or a full GitHub pull request URL";
    let bad_choices = "Question choices must be nonempty and unique";
    for (field, invalid, refusal) in [
        ("question", Value::Null, no_question),
        ("question", json!(""), empty_question),
        ("question", json!(" \n"), empty_question),
        ("blocked_on", Value::Null, no_blocked_on),
        ("blocked_on", json!(""), no_blocked_on),
        ("blocked_on", json!(" \n"), no_blocked_on),
        ("title", json!(" \n"), no_title),
        ("url", json!("https://example.com/not-a-pr"), bad_url),
        ("options", json!(["Same", "Same"]), bad_choices),
        ("options", json!([" "]), bad_choices),
        // Empty, or the same, once an unresolved citation marker is left out.
        ("question", json!(MARKER), empty_question),
        ("blocked_on", json!(MARKER), no_blocked_on),
        ("title", json!(MARKER), no_title),
        ("options", json!([MARKER]), bad_choices),
        (
            "options",
            json!(["Same", format!("Same {MARKER}")]),
            bad_choices,
        ),
    ] {
        let mut need = valid.clone();
        need[field] = invalid;
        let error = crate::notify::publish(
            &core,
            &owner,
            Some("input"),
            json!({
                "message":"A decision is ready", "priority":"fyi", "needs":[valid, need]
            }),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), refusal, "{field}");
        let store = core.state.store.lock();
        assert!(store.needs_human(None)?.is_empty(), "{field}");
        assert!(
            store.transcript_page(&owner, None)?["items"]
                .as_array()
                .unwrap()
                .is_empty(),
            "{field}"
        );
        assert!(store.queued(Some(&owner))?.is_empty());
        assert!(!store.thread(&owner)?.queue_paused);
        assert!(displayed.borrow().is_null());
    }
    let approval: DeclaredNeed =
        serde_json::from_value(json!({"kind":"pr_approval","url":pr(1)["url"],"title":"Approve"}))?;
    approval.validate()?;
    Ok(())
}

#[tokio::test]
async fn notifications_create_one_nonblocking_question_per_decision_with_request_identity()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let request = store.enqueue(&owner, "Work".into(), vec![], vec![])?;
    store.event(&json!({"kind":"modelItem","threadId":owner,"item":{"type":"message","id":request.id,"role":"user","content":[]}}))?;
    store.event(&json!({"kind":"status","threadId":owner,"status":"running","turn":true}))?;
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, displayed) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );
    let declarations = [
        DeclaredNeed {
            options: vec!["First".into(), "Second".into()],
            multiple: true,
            ..declaration(&format!("thread:{owner}"), "Choose directions")
        },
        declaration(&format!("thread:{owner}"), "Provide details"),
    ];
    let published = crate::notify::publish(
        &core,
        &owner,
        Some(&request.id),
        json!({
            "message":"Two decisions", "priority":"fyi", "needs":declarations
        }),
    )?;
    let store = core.state.store.lock();
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 2);
    let mut owned = json!(needs);
    for need in owned.as_array_mut().unwrap() {
        need["ownerHost"] = json!(store.host);
    }
    assert_eq!(
        *displayed.borrow(),
        owned,
        "the window sees this host's needs, each naming its owner"
    );
    assert!(store.pending_question(&owner)?.is_none());
    let thread = store.thread(&owner)?;
    assert_eq!(thread.status, Status::Running);
    assert!(thread.active_turn);
    assert!(!thread.queue_paused);
    let stats = crate::status_board::stats(&store.conn, None, None)?;
    assert_eq!(stats["questionsPending"], 2);
    assert_eq!(stats["threads"]["waiting"], 0);
    assert_eq!(stats["threads"]["running"], 1);
    let records = store.read_thread(
        &owner,
        ReadThread {
            id: None,
            view: Some(ThreadView::Records),
            before: None,
        },
    )?;
    for need in needs {
        assert_eq!(need.kind, NeedKind::Decision);
        assert!(!need.legacy);
        assert_eq!(json!(need.item_id), published["id"]);
        let item: Item = serde_json::from_value(need.question.clone().unwrap())?;
        assert_eq!(item.kind, ItemKind::Question);
        assert_eq!(item.state, ItemState::Pending);
        let batch = item.request.unwrap();
        assert_eq!(batch.blocking, Some(false));
        assert_eq!(batch.questions.len(), 1);
        let declaration = declarations
            .iter()
            .find(|entry| entry.title == need.title)
            .unwrap();
        assert_eq!(
            Some(&batch.questions[0].question),
            declaration.question.as_ref()
        );
        assert_eq!(batch.questions[0].options, declaration.options);
        assert_eq!(batch.questions[0].multiple, declaration.multiple);
        assert_eq!(need.blocked_on, declaration.blocked_on);
        let row = records["humanDecisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == need.id)
            .unwrap();
        assert_eq!(row["questionId"], item.id);
    }
    let count: i64 = store.conn.query_row(
        "SELECT count(*) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='question'",
        [&owner],
        |row| row.get(0),
    )?;
    assert_eq!(count, 2);
    Ok(())
}

#[test]
fn answering_decisions_records_one_human_answer_and_resolves_without_pausing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.set_delegate(&owner, true)?;
    store.event(&json!({"kind":"status","threadId":owner,"status":"running","turn":true}))?;
    store.declare_needs(
        &owner,
        Some("notification"),
        &[DeclaredNeed {
            options: vec!["First".into(), "Second".into()],
            ..declaration(&format!("thread:{owner}"), "Choose a direction")
        }],
    )?;
    let need = store.needs_human(None)?.remove(0);
    let item: Item = serde_json::from_value(need.question.unwrap())?;
    assert!(store.pending_question(&owner)?.is_none());
    assert!(!store.thread(&owner)?.queue_paused);
    let queued = store.enqueue(&owner, "Unrelated work".into(), vec![], vec![])?;
    let answers = serde_json::from_value(
        json!({(item.id.clone()):{"selected":["First"],"text":"Use this direction"}}),
    )?;
    let (answered, message) = store.answer_question_from(&owner, &item.id, answers, None)?;
    let message = message.unwrap();
    assert_eq!(answered.state, ItemState::Resolved);
    assert!(answered.from.is_none());
    assert!(message.from.is_none());
    assert!(message.prompt.starts_with("User, via Needs you\n\n"));
    assert_eq!(message.answer_to.as_deref(), Some(item.id.as_str()));
    assert_eq!(message.thread_id, owner);
    assert!(!store.thread(&owner)?.queue_paused);
    assert_eq!(store.thread(&owner)?.status, Status::Running);
    assert!(store.pending_question(&owner)?.is_none());
    let messages = store.queued(Some(&owner))?;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].id, queued.id);
    let answers = store.pending_answers(&owner)?;
    assert_eq!(answers.len(), 1);
    assert_eq!(json!(answers[0]), json!(message));
    assert_resolution(&store, &owner, &need.id, "answered")?;
    assert_eq!(
        store.state(&owner, Default::default())?["resolvedNeeds"][0]["resolution"],
        "answered"
    );
    let answers = serde_json::from_value(
        json!({(item.id.clone()):{"selected":["First"],"text":"Use this direction"}}),
    )?;
    assert!(
        store
            .answer_question(&owner, &item.id, answers)?
            .1
            .is_none()
    );
    assert_eq!(store.queued(Some(&owner))?.len(), 1);
    assert_eq!(store.pending_answers(&owner)?.len(), 1);
    drop(store);
    let store = Store::open(root.path())?;
    assert_resolution(&store, &owner, &need.id, "answered")?;
    assert_eq!(
        store
            .pending_answers(&owner)?
            .iter()
            .filter(|entry| entry.answer_to.as_deref() == Some(item.id.as_str()))
            .count(),
        1
    );
    Ok(())
}

/// A decision answered while another message is being handed to the thread
/// is recorded at once, outside the queue, without waiting for that delivery.
#[tokio::test]
async fn answering_a_decision_during_another_delivery_records_it_at_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.set_delegate(&owner, true)?;
    store.declare_needs(
        &owner,
        Some("notification"),
        &[declaration(
            &format!("thread:{owner}"),
            "Choose a direction",
        )],
    )?;
    let need = store.needs_human(None)?.remove(0);
    let item: Item = serde_json::from_value(need.question.unwrap())?;
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, _displayed) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );
    let delivering = core
        .state
        .agent
        .try_lock_delivery(&owner)
        .context("no delivery in progress")?;
    let answers = serde_json::from_value(json!({(item.id.clone()):{"skipped":true}}))?;
    crate::queue::answer_question(
        &core,
        &owner,
        &item.id,
        answers,
        None,
        core.state.agent.epochs(&owner),
    )?;
    let store = core.state.store.lock();
    assert_resolution(&store, &owner, &need.id, "answered")?;
    assert!(store.queued(Some(&owner))?.is_empty());
    let answers = store.pending_answers(&owner)?;
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].answer_to.as_deref(), Some(item.id.as_str()));
    drop(store);
    drop(delivering);
    Ok(())
}

#[test]
fn blocking_questions_coexist_with_decisions_and_keep_their_own_pending_identity() -> Result<()> {
    for blocking_first in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let owner = create(&mut store, root.path())?;
        let input = json!({"questions":[{"question":"Blocking question"}]});
        let first = if blocking_first {
            Some(store.ask_question(&owner, input.clone())?)
        } else {
            None
        };
        store.declare_needs(
            &owner,
            Some("notification"),
            &[declaration(
                &format!("thread:{owner}"),
                "Nonblocking question",
            )],
        )?;
        let blocking = match first {
            Some(item) => item,
            None => store.ask_question(&owner, input)?,
        };
        let needs = store.needs_human(None)?;
        assert_eq!(needs.len(), 2);
        let decision = needs
            .iter()
            .find(|need| need.kind == NeedKind::Decision)
            .unwrap();
        let item: Item = serde_json::from_value(decision.question.clone().unwrap())?;
        assert_eq!(store.pending_question(&owner)?.unwrap().id, blocking.id);
        let stats = crate::status_board::stats(&store.conn, None, None)?;
        assert_eq!(stats["questionsPending"], 2);
        assert_eq!(stats["threads"]["waiting"], 1);
        let paused = store.thread(&owner)?.queue_paused;
        let answers = serde_json::from_value(json!({(item.id.clone()):{"text":"Proceed"}}))?;
        store.answer_question(&owner, &item.id, answers)?;
        assert_eq!(store.pending_question(&owner)?.unwrap().id, blocking.id);
        assert_eq!(store.thread(&owner)?.queue_paused, paused);
        assert_eq!(store.needs_human(None)?.len(), 1);
        assert_resolution(&store, &owner, &decision.id, "answered")?;
        let answers = serde_json::from_value(json!({(blocking.id.clone()):{"text":"Continue"}}))?;
        store.answer_question(&owner, &blocking.id, answers)?;
        assert!(store.pending_question(&owner)?.is_none());
        assert!(store.needs_human(None)?.is_empty());
    }
    Ok(())
}

#[test]
fn decisions_survive_the_thread_called_request_that_declared_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let caller = create(&mut store, root.path())?;
    let request = store
        .enqueue_request(
            &owner,
            "Blocker".into(),
            vec![],
            vec![],
            Caller::Thread { thread: caller },
            None,
        )?
        .0;
    store.event(&json!({"kind":"modelItem","threadId":owner,"item":{"type":"message","id":request.id,"role":"user","content":[]}}))?;
    store.event(&json!({"kind":"status","threadId":owner,"status":"running","turn":true}))?;
    store.declare_needs(
        &owner,
        Some("notification"),
        &[declaration(&format!("thread:{owner}"), "Choose direction")],
    )?;
    let need = store.needs_human(None)?.remove(0);
    store.event(&json!({"kind":"status","threadId":owner,"status":"idle"}))?;
    let completed: bool = store.conn.query_row("SELECT json_extract(body,'$.state')='completed' AND json_extract(body,'$.caller.kind')='thread' FROM requests WHERE id=?1", [&request.id], |row| row.get(0))?;
    assert!(completed);
    assert_eq!(store.needs_human(None)?, vec![need.clone()]);
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.needs_human(None)?, vec![need]);
    Ok(())
}

#[test]
fn completed_human_requests_keep_decisions_pending_including_threads_acting_for_the_user()
-> Result<()> {
    for acts_for_user in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let owner = create(&mut store, root.path())?;
        store.set_delegate(&owner, acts_for_user)?;
        let request = store.enqueue(&owner, "Work".into(), vec![], vec![])?;
        store.event(&json!({"kind":"modelItem","threadId":owner,"item":{"type":"message","id":request.id,"role":"user","content":[]}}))?;
        store.event(&json!({"kind":"status","threadId":owner,"status":"running","turn":true}))?;
        store.declare_needs(
            &owner,
            Some("notification"),
            &[declaration(
                &format!("thread:{owner}"),
                "Choose a direction",
            )],
        )?;
        let need = store.needs_human(Some(&owner))?.remove(0);
        store.event(&json!({"kind":"status","threadId":owner,"status":"idle"}))?;
        let completed: bool = store.conn.query_row("SELECT json_extract(body,'$.state')='completed' AND json_extract(body,'$.caller.kind')='user' FROM requests WHERE id=?1", [&request.id], |row| row.get(0))?;
        assert!(completed);
        assert_eq!(store.thread(&owner)?.status, Status::Idle);
        assert_eq!(store.needs_human(Some(&owner))?, vec![need.clone()]);
        assert!(store.pending_question(&owner)?.is_none());
        assert!(!store.thread(&owner)?.queue_paused);
        let read = store.read_thread(
            &owner,
            ReadThread {
                id: None,
                view: Some(ThreadView::State),
                before: None,
            },
        )?;
        assert_eq!(read["resolvedNeeds"], json!([]));
        drop(store);
        let store = Store::open(root.path())?;
        assert_eq!(store.needs_human(Some(&owner))?, vec![need]);
    }
    Ok(())
}

#[test]
fn decisions_older_than_seven_days_stay_until_answered() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.declare_needs(
        &owner,
        Some("notification"),
        &[declaration(&format!("thread:{owner}"), "Choose direction")],
    )?;
    store.conn.execute("UPDATE human_decisions SET body=json_set(body,'$.since',strftime('%Y-%m-%dT%H:%M:%fZ','now','-30 days'))", [])?;
    let need = store.needs_human(None)?.remove(0);
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.needs_human(None)?, vec![need.clone()]);
    let question = need.question.unwrap()["id"].as_str().unwrap().to_owned();
    let answers = serde_json::from_value(json!({(question.clone()):{"text":"North"}}))?;
    store.answer_question(&owner, &question, answers)?;
    assert_resolution(&store, &owner, &need.id, "answered")?;
    Ok(())
}

#[test]
fn startup_restores_recent_decisions_the_removed_sweeps_dropped() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let titles = ["Expired", "Completed", "Old", "Dismissed", "Answered"];
    store.declare_needs(
        &owner,
        Some("notification"),
        &titles.map(|title| declaration(&format!("thread:{owner}"), title)),
    )?;
    let needs = store.needs_human(None)?;
    let id = |title: &str| {
        needs
            .iter()
            .find(|need| need.title == title)
            .unwrap()
            .clone()
    };
    store.set_need_dismissed(&owner, &id("Dismissed").id, None, true)?;
    let answered: Item = serde_json::from_value(id("Answered").question.unwrap())?;
    let answers = serde_json::from_value(json!({(answered.id.clone()):{"text":"Yes"}}))?;
    store.answer_question(&owner, &answered.id, answers)?;
    store.reconcile_needs()?;
    let tx = store.conn.unchecked_transaction()?;
    for (title, reason, age) in [
        ("Expired", "expired", "-1 days"),
        ("Completed", "request_completed", "-6 days"),
        ("Old", "expired", "-8 days"),
        ("Dismissed", "expired", "-1 days"),
        ("Answered", "expired", "-1 days"),
    ] {
        let need = crate::store::rows(
            &tx,
            "SELECT body FROM human_decisions WHERE id=?1",
            [&id(title).id],
        )?
        .remove(0);
        if title != "Answered" {
            crate::needs_human::resolve_need_row(&tx, &need, reason, "2000-01-01T00:00:00Z")?;
        }
        tx.execute(
            "UPDATE human_decisions SET body=json_set(body,'$.resolution',?2,'$.resolvedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now',?3)) WHERE id=?1",
            params![id(title).id, reason, age],
        )?;
    }
    tx.commit()?;
    assert!(store.needs_human(None)?.is_empty());
    drop(store);
    let store = Store::open(root.path())?;
    let mut restored: Vec<_> = store
        .needs_human(None)?
        .into_iter()
        .map(|need| need.title)
        .collect();
    restored.sort();
    assert_eq!(restored, ["Completed", "Expired"]);
    let question: Item = serde_json::from_value(id("Expired").question.unwrap())?;
    let item = stored_item(&store, &owner, &question.id)?;
    assert_eq!(item.state, ItemState::Pending);
    assert!(item.request.unwrap().questions[0].answer.is_none());
    let answered = stored_item(&store, &owner, &answered.id)?;
    assert_eq!(answered.state, ItemState::Resolved);
    Ok(())
}

#[test]
fn same_question_replaces_title_url_options_and_dismissal_without_duplicate_cards() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let original = declaration(&format!("thread:{owner}"), "Choose direction");
    store.declare_needs(
        &owner,
        Some("notification"),
        std::slice::from_ref(&original),
    )?;
    let mut previous = store.needs_human(None)?.remove(0);
    let replacement = DeclaredNeed {
        title: "Updated title".into(),
        url: pr(1)["url"].as_str().unwrap().into(),
        options: vec!["First".into(), "Second".into()],
        multiple: true,
        blocked_on: Some("Choose the next directions".into()),
        ..original
    };
    for item in ["replacement", "same-declaration"] {
        store.set_need_dismissed(&owner, &previous.id, None, true)?;
        store.declare_needs(&owner, Some(item), std::slice::from_ref(&replacement))?;
        let needs = store.needs_human(None)?;
        assert_eq!(needs.len(), 1);
        let current = &needs[0];
        assert_eq!(current.id, previous.id);
        assert_ne!(current.version, previous.version);
        assert!(
            store
                .set_need_dismissed(&owner, &current.id, Some(&previous.version), true)
                .is_err()
        );
        assert!(!store.needs_human(None)?[0].dismissed);
        assert_eq!(current.title, replacement.title);
        assert_eq!(current.url, replacement.url);
        assert_eq!(current.blocked_on, replacement.blocked_on);
        assert_eq!(current.item_id.as_deref(), Some(item));
        assert!(!current.dismissed);
        assert!(!current.legacy);
        let old: Item = serde_json::from_value(previous.question.clone().unwrap())?;
        let question: Item = serde_json::from_value(current.question.clone().unwrap())?;
        assert_ne!(question.id, old.id);
        let batch = question.request.unwrap();
        assert_eq!(batch.blocking, Some(false));
        assert_eq!(batch.questions[0].options, replacement.options);
        assert!(batch.questions[0].multiple);
        let old = stored_item(&store, &owner, &old.id)?;
        assert_eq!(old.state, ItemState::Resolved);
        assert_eq!(
            old.request.unwrap().skip_reason.as_deref(),
            Some("Needs you: replaced")
        );
        let stale_answer =
            serde_json::from_value(json!({(old.id.clone()):{"text":"Stale answer"}}))?;
        assert!(
            store
                .answer_question(&owner, &old.id, stale_answer)
                .is_err()
        );
        assert!(store.pending_question(&owner)?.is_none());
        assert!(store.queued(Some(&owner))?.is_empty());
        previous = current.clone();
    }
    let rows: i64 = store.conn.query_row(
        "SELECT count(*) FROM human_decisions WHERE thread_id=?1",
        [&owner],
        |row| row.get(0),
    )?;
    assert_eq!(rows, 1);
    store.resolve_need(
        &owner,
        ResolveNeed {
            need: previous.id.clone(),
        },
    )?;
    assert_resolution(&store, &owner, &previous.id, "resolved_by_thread")?;
    store.declare_needs(&owner, Some("current-again"), &[replacement])?;
    let current = store.needs_human(None)?.remove(0);
    assert_eq!(current.id, previous.id);
    assert_ne!(current.question, previous.question);
    assert!(!current.dismissed);
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(store.needs_human(None)?, vec![current]);
    Ok(())
}

#[test]
fn failed_declaration_batch_preserves_replaced_questions_dismissals_and_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let original = declaration(&format!("thread:{owner}"), "Choose a direction");
    store.declare_needs(&owner, Some("original"), std::slice::from_ref(&original))?;
    let need = store.needs_human(None)?.remove(0);
    store.set_need_dismissed(&owner, &need.id, Some(&need.version), true)?;
    let before = store.needs_human(None)?;
    let transcript = store.transcript_page(&owner, None)?;
    let counts = |store: &Store| -> Result<Vec<i64>> {
        [
            "human_decisions",
            "items",
            "events",
            "journal",
            "dismissed_needs",
        ]
        .into_iter()
        .map(|table| {
            Ok(store
                .conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })?)
        })
        .collect()
    };
    let before_counts = counts(&store)?;
    let declarations = [
        declaration(&format!("thread:{owner}"), "Another decision"),
        DeclaredNeed {
            title: "Replacement".into(),
            options: vec!["First".into(), "Second".into()],
            ..original
        },
    ];
    store.conn.execute_batch("CREATE TEMP TRIGGER reject_replacement BEFORE INSERT ON human_decisions WHEN json_extract(NEW.body,'$.title')='Replacement' BEGIN SELECT RAISE(ABORT,'injected decision persistence failure'); END;")?;
    let error = store
        .declare_needs(&owner, Some("replacement"), &declarations)
        .unwrap_err();
    assert!(format!("{error:#}").contains("injected decision persistence failure"));
    assert_eq!(store.needs_human(None)?, before);
    assert_eq!(
        store.transcript_page(&owner, None)?["items"],
        transcript["items"]
    );
    assert_eq!(counts(&store)?, before_counts);
    let question: Item = serde_json::from_value(need.question.unwrap())?;
    let unchanged = stored_item(&store, &owner, &question.id)?;
    assert_eq!(unchanged.state, ItemState::Pending);
    assert!(unchanged.request.unwrap().skip_reason.is_none());
    store
        .conn
        .execute_batch("DROP TRIGGER reject_replacement;")?;
    store.declare_needs(&owner, Some("replacement"), &declarations)?;
    let current = store.needs_human(None)?;
    assert_eq!(current.len(), 2);
    assert!(current.iter().all(|need| !need.dismissed));
    let replaced = stored_item(&store, &owner, &question.id)?;
    assert_eq!(replaced.state, ItemState::Resolved);
    assert!(replaced.request.unwrap().questions.iter().all(|question| {
        question
            .answer
            .as_ref()
            .is_some_and(|answer| answer.skipped)
    }));
    Ok(())
}

#[test]
fn resolve_need_scopes_ids_and_titles_rejects_ambiguity_and_is_idempotent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let url = format!("thread:{owner}");
    store.declare_needs(
        &owner,
        Some("notification"),
        &[
            declaration(&url, "Same title"),
            DeclaredNeed {
                question: Some("Different question".into()),
                ..declaration(&url, "Same title")
            },
            declaration(&url, "Unique title"),
        ],
    )?;
    store.declare_needs(
        &other,
        Some("notification"),
        &[declaration(&url, "Same title")],
    )?;
    let needs = store.needs_human(Some(&owner))?;
    assert_eq!(needs.len(), 3);
    assert!(
        store
            .resolve_need(
                &owner,
                ResolveNeed {
                    need: "Same title".into()
                }
            )
            .is_err()
    );
    assert!(
        store
            .resolve_need(
                &owner,
                ResolveNeed {
                    need: "Missing".into()
                }
            )
            .is_err()
    );
    assert!(
        store
            .resolve_need(
                &other,
                ResolveNeed {
                    need: needs[0].id.clone()
                }
            )
            .is_err()
    );
    assert_eq!(store.needs_human(None)?.len(), 4);
    let unique = needs
        .iter()
        .find(|need| need.title == "Unique title")
        .unwrap();
    let result = store.resolve_need(
        &owner,
        ResolveNeed {
            need: unique.title.clone(),
        },
    )?;
    assert_eq!(result["id"], unique.id);
    assert_eq!(result["status"], "resolved");
    assert_eq!(
        store.resolve_need(
            &owner,
            ResolveNeed {
                need: unique.id.clone()
            }
        )?,
        result
    );
    assert_resolution(&store, &owner, &unique.id, "resolved_by_thread")?;
    let ambiguous = needs
        .iter()
        .find(|need| need.title == "Same title")
        .unwrap();
    store.resolve_need(
        &owner,
        ResolveNeed {
            need: ambiguous.id.clone(),
        },
    )?;
    assert_resolution(&store, &owner, &ambiguous.id, "resolved_by_thread")?;
    assert_eq!(store.needs_human(Some(&other))?.len(), 1);
    assert!(store.queued(None)?.is_empty());
    Ok(())
}

#[test]
fn failed_prs_show_only_the_linked_decision_question() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.set_delegate(&owner, true)?;
    let mut value = pr(1);
    value["checks"] = json!("failed");
    store.save_pr(&owner, value.clone())?;
    assert!(store.needs_human(None)?.is_empty());
    store.declare_needs(
        &owner,
        Some("notification"),
        &[declaration(
            value["url"].as_str().unwrap(),
            "Provide missing credentials",
        )],
    )?;
    for status in [Status::Idle, Status::Failed, Status::Running] {
        let mut thread = store.thread(&owner)?;
        thread.status = status;
        store.save_thread(&thread)?;
        let needs = store.needs_human(None)?;
        assert_eq!(needs.len(), 1);
        assert_eq!(needs[0].kind, NeedKind::Decision);
        assert!(needs[0].question.is_some());
        assert!(needs[0].blocked_on.is_some());
        assert!(needs[0].action.is_none());
        assert_eq!(
            store.state(&owner, Default::default())?["needsHuman"],
            json!(needs)
        );
    }
    let need = store.needs_human(None)?.remove(0);
    value["state"] = json!("CLOSED");
    store.save_pr(&owner, value)?;
    let open = store.needs_human(None)?;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, need.id);
    Ok(())
}

#[test]
fn merge_chips_require_settled_checks_and_accept_clean_prs_without_a_required_review() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    for (decision, review_ready) in [
        (json!("APPROVED"), true),
        (json!("REVIEW_REQUIRED"), false),
        (json!(""), true),
        (Value::Null, true),
    ] {
        for check in ["pending", "failed", "passed"] {
            let mut value = pr(1);
            value["reviewDecision"] = decision.clone();
            value["mergeStateStatus"] = json!("CLEAN");
            value["checkDetails"] = json!([
                {"name":"build","state":"passed","link":""},
                {"name":"review","state":check,"link":""},
            ]);
            store.save_pr(&owner, value.clone())?;
            assert_eq!(
                attached_label(&store, &owner)? == "merge",
                check == "passed" && review_ready,
                "{decision}: {check}"
            );
            value["mergeStateStatus"] = json!("BLOCKED");
            store.save_pr(&owner, value)?;
            assert_ne!(
                attached_label(&store, &owner)?,
                "merge",
                "blocked {decision}: {check}"
            );
        }
    }
    Ok(())
}

#[test]
fn decision_urls_are_validated() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    assert!(
        store
            .declare_needs(
                &id,
                Some("n"),
                &[declaration("javascript:alert(1)", "Unsafe")]
            )
            .is_err()
    );
    assert!(
        store
            .needs_human(None)?
            .iter()
            .all(|need| need.kind != NeedKind::Decision)
    );
    Ok(())
}

#[test]
fn a_question_about_another_thread_links_its_decision_to_that_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, root.path())?;
    let worker = create(&mut store, root.path())?;
    store.set_delegate(&chief, true)?;
    store.event(&json!({"kind":"status","threadId":chief,"status":"running","turn":true}))?;

    let unknown = store.ask(
        &chief,
        json!({"questions":[{"question":"Ship today?","about":"no-such-thread"}]}),
    );
    let Err(error) = unknown else {
        anyhow::bail!("a question about a thread that does not exist must be refused");
    };
    assert!(format!("{error:#}").contains("no-such-thread"), "{error:#}");
    assert!(store.needs_human(None)?.is_empty());

    store.ask(
        &chief,
        json!({"questions":[
            {"question":"Which port?","about":worker},
            {"question":"Ship today?"},
        ]}),
    )?;
    let needs = store.needs_human(None)?;
    let url_of = |question: &str| {
        needs
            .iter()
            .find(|need| need.title == question)
            .map(|need| (need.thread_id.clone(), need.url.clone()))
    };
    assert_eq!(
        url_of("Which port?"),
        Some((chief.clone(), format!("thread:{worker}")))
    );
    assert_eq!(
        url_of("Ship today?"),
        Some((chief.clone(), format!("thread:{chief}")))
    );
    Ok(())
}

#[test]
fn a_decision_carries_its_context_recommendation_and_priority_to_needs_you() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, root.path())?;
    store.set_delegate(&chief, true)?;

    let off_list = store.ask(
        &chief,
        json!({"questions":[{"question":"Which port?","options":["8080","9090"],"recommendation":"7070"}]}),
    );
    let Err(error) = off_list else {
        anyhow::bail!("a recommendation that is not one of the options must be refused");
    };
    assert!(format!("{error:#}").contains("recommendation"), "{error:#}");
    assert!(store.needs_human(None)?.is_empty());

    store.ask(
        &chief,
        json!({"questions":[
            {"question":"Which port?","options":["8080","9090"],"context":"Both are free; 9090 avoids the dev server.","recommendation":"9090","priority":"p1"},
            {"question":"Ship today?"},
        ]}),
    )?;
    let needs = store.needs_human(None)?;
    let need = |question: &str| needs.iter().find(|need| need.title == question).unwrap();
    let port = need("Which port?");
    assert_eq!(
        port.context.as_deref(),
        Some("Both are free; 9090 avoids the dev server.")
    );
    assert_eq!(port.recommendation.as_deref(), Some("9090"));
    assert_eq!(port.priority, Some(DecisionPriority::P1));
    // The decision points at the question it put in the transcript.
    assert_eq!(
        port.item_id,
        port.question
            .as_ref()
            .and_then(|item| item["id"].as_str())
            .map(str::to_owned)
    );
    // A question asked without them, as a caller from before them asks, still posts.
    let ship = need("Ship today?");
    assert_eq!(
        (&ship.context, &ship.recommendation, ship.priority),
        (&None, &None, None)
    );
    assert!(ship.recommendations.is_empty());
    assert_eq!(port.recommendations, vec!["9090"]);
    Ok(())
}

#[test]
fn multiple_recommendations_tag_all_choices_and_stay_backwards_compatible() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, root.path())?;
    store.set_delegate(&chief, true)?;

    // Refuses >1 distinct recommendation when multiple=false.
    let err = store
        .ask(
            &chief,
            json!({"questions":[{
                "question": "Which notes should we file?",
                "options": ["Option A", "Option B", "Option C"],
                "multiple": false,
                "recommendations": ["Option A", "Option B"]
            }]}),
        )
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("multiple recommendations require multiple=true"),
        "{err:#}"
    );
    assert!(store.needs_human(None)?.is_empty());

    // Refuses any recommendation not in options even when multiple=true.
    let off_list = store
        .ask(
            &chief,
            json!({"questions":[{
                "question": "Which notes should we file?",
                "options": ["Option A", "Option B", "Option C"],
                "multiple": true,
                "recommendations": ["Option A", "Option Z"]
            }]}),
        )
        .unwrap_err();
    assert!(
        format!("{off_list:#}").contains("recommendation"),
        "{off_list:#}"
    );

    // Blank entries inside recommendations are dropped rather than rejected, keeping
    // compatibility with models or older declarations that send "".
    store.ask(
        &chief,
        json!({"questions":[{
            "question": "Drop blank entry?",
            "options": ["Option A", "Option B"],
            "multiple": true,
            "recommendations": ["Option A", ""]
        }]}),
    )?;
    let blank_dropped = store
        .needs_human(None)?
        .into_iter()
        .find(|need| need.title == "Drop blank entry?")
        .unwrap();
    assert_eq!(blank_dropped.recommendation.as_deref(), Some("Option A"));
    assert_eq!(blank_dropped.recommendations, vec!["Option A"]);

    // Deduplicates identical entries so a single distinct choice is accepted on multiple=false.
    store.ask(
        &chief,
        json!({"questions":[{
            "question": "Single choice with duplicate?",
            "options": ["Option A", "Option B"],
            "multiple": false,
            "recommendations": ["Option A", "Option A"]
        }]}),
    )?;
    let deduped = store
        .needs_human(None)?
        .into_iter()
        .find(|need| need.title == "Single choice with duplicate?")
        .unwrap();
    assert_eq!(deduped.recommendation.as_deref(), Some("Option A"));
    assert_eq!(deduped.recommendations, vec!["Option A"]);

    // Accepts all 3 options via `recommendations` on multiple=true, and via `recommendation` list.
    store.ask(
        &chief,
        json!({"questions":[
            {
                "question": "File owner notes?",
                "options": ["Option A", "Option B", "Option C"],
                "multiple": true,
                "context": "File all three owner notes.",
                "recommendations": ["Option A", "Option B", "Option C"]
            },
            {
                "question": "Run suites?",
                "options": ["Unit", "Lint", "E2E"],
                "multiple": true,
                "recommendation": ["Unit", "Lint"]
            }
        ]}),
    )?;

    let needs = store.needs_human(None)?;
    let notes = needs
        .iter()
        .find(|need| need.title == "File owner notes?")
        .unwrap();
    assert_eq!(notes.recommendation.as_deref(), Some("Option A"));
    assert_eq!(
        notes.recommendations,
        vec!["Option A", "Option B", "Option C"]
    );
    // Persisted Question item carries both fields too.
    let q = &notes.question.as_ref().unwrap()["request"]["questions"][0];
    assert_eq!(q["recommendation"], json!("Option A"));
    assert_eq!(
        q["recommendations"],
        json!(["Option A", "Option B", "Option C"])
    );

    // Backwards-compat wire check: serialized NeedsHuman and DeclaredNeed keep `recommendation` as
    // a JSON string (never an array), so older clients/daemons deserialize safely.
    let wire_need = serde_json::to_value(notes)?;
    assert_eq!(wire_need["recommendation"], json!("Option A"));
    assert_eq!(
        wire_need["recommendations"],
        json!(["Option A", "Option B", "Option C"])
    );
    let legacy_need: LegacyNeedsHuman = serde_json::from_value(wire_need)?;
    assert_eq!(legacy_need.recommendation.as_deref(), Some("Option A"));

    let suites = needs
        .iter()
        .find(|need| need.title == "Run suites?")
        .unwrap();
    assert_eq!(suites.recommendation.as_deref(), Some("Unit"));
    assert_eq!(suites.recommendations, vec!["Unit", "Lint"]);

    // notify_user DeclaredNeed accepts `recommendation` as array and serializes `recommendation` as string.
    let declared_from_array: DeclaredNeed = serde_json::from_value(json!({
        "kind": "decision",
        "url": format!("thread:{chief}"),
        "title": "Pick checks",
        "question": "Which checks?",
        "blocked_on": "Choose checks.",
        "options": ["Unit", "Lint", "E2E"],
        "multiple": true,
        "recommendation": ["Unit", "E2E"]
    }))?;
    declared_from_array.validate()?;
    let wire_declared = serde_json::to_value(&declared_from_array)?;
    assert_eq!(wire_declared["recommendation"], json!("Unit"));
    assert_eq!(wire_declared["recommendations"], json!(["Unit", "E2E"]));

    // Old DB row with only `recommendation` (no `recommendations` field) backfills `recommendations`.
    store.conn.execute(
        "UPDATE human_decisions SET body = json_remove(body, '$.recommendations') WHERE id = ?1",
        [&deduped.id],
    )?;
    let from_old_row = store
        .needs_human(None)?
        .into_iter()
        .find(|need| need.id == deduped.id)
        .unwrap();
    assert_eq!(from_old_row.recommendation.as_deref(), Some("Option A"));
    assert_eq!(from_old_row.recommendations, vec!["Option A"]);

    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyNeedsHuman {
    #[serde(default)]
    recommendation: Option<String>,
}

#[tokio::test]
async fn ask_question_posts_decisions_without_pausing_any_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let delegate = create(&mut store, root.path())?;
    let persistent = create(&mut store, root.path())?;
    let plain = create(&mut store, root.path())?;
    store.set_delegate(&delegate, true)?;
    store.set_persistent(&persistent, Some(Persistence::new(600)))?;
    for id in [&delegate, &persistent, &plain] {
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    }
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, _) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );
    let ask = json!({"questions":[
        {"question":"Which port?","options":["8080","9090"],"blocked_on":"Pick the port"},
        {"question":"Ship today?"},
    ]});

    for id in [&delegate, &persistent, &plain] {
        let posted = crate::workflow::execute(&core, id, "ask_question", ask.clone(), true).await?;
        assert_eq!(posted["status"], "posted", "{posted}");
        let store = core.state.store.lock();
        assert_eq!(store.pending_question(id)?.is_some(), id == &plain);
        let thread = store.thread(id)?;
        assert_eq!(thread.status, Status::Running);
        assert!(!thread.queue_paused);
        let decisions = store.needs_human(Some(id))?;
        assert!(decisions.iter().all(|need| need.kind == NeedKind::Decision));
        assert_eq!(decisions.len(), 2);
        let port = decisions
            .iter()
            .find(|need| {
                need.question
                    .as_ref()
                    .is_some_and(|q| q["text"] == "Which port?")
            })
            .context("port decision")?;
        assert_eq!(port.blocked_on.as_deref(), Some("Pick the port"));
        assert_eq!(
            port.question.as_ref().context("question")?["request"]["questions"][0]["options"],
            json!(["8080", "9090"])
        );
        assert!(decisions.iter().all(|need| {
            need.blocked_on
                .as_ref()
                .is_some_and(|line| !line.trim().is_empty())
        }));
        let question = posted["needs"][0]["questionId"]
            .as_str()
            .context("posted question ID")?;
        let item = stored_item(&store, id, question)?;
        let asked = item.request.context("question request")?.questions[0]
            .id
            .clone();
        drop(store);
        let (_, message) = core.state.store.lock().answer_question(
            id,
            question,
            std::collections::BTreeMap::from([(
                asked,
                serde_json::from_value(json!({"selected":["8080"]}))?,
            )]),
        )?;
        let message = message.context("answer arrives as a message")?;
        assert!(message.from.is_none(), "{}", message.prompt);
        assert!(
            message.prompt.contains("via Needs you"),
            "{}",
            message.prompt
        );
    }
    Ok(())
}

#[test]
fn posted_questions_outlive_thread_requests_and_wake_an_idle_persistent_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let caller = create(&mut store, root.path())?;
    store.set_persistent(&owner, Some(Persistence::new(600)))?;
    let request = store
        .enqueue_request(
            &owner,
            "Task".into(),
            vec![],
            vec![],
            Caller::Thread { thread: caller },
            None,
        )?
        .0;
    store.event(&json!({"kind":"modelItem","threadId":owner,"item":{"type":"message","id":request.id,"role":"user","content":[]}}))?;
    store.event(&json!({"kind":"status","threadId":owner,"status":"running","turn":true}))?;
    let posted = store.ask(&owner, json!({"questions":[{"question":"Which port?"}]}))?;
    store.event(&json!({"kind":"status","threadId":owner,"status":"idle"}))?;
    assert!(store.thread(&owner)?.armed_tick());
    let need = store.needs_human(None)?.remove(0);
    assert_eq!(need.kind, NeedKind::Decision);

    let question = posted[0]["questionId"].as_str().context("question ID")?;
    let asked = stored_item(&store, &owner, question)?
        .request
        .context("question request")?
        .questions[0]
        .id
        .clone();
    let (_, message) = store.answer_question(
        &owner,
        question,
        std::collections::BTreeMap::from([(
            asked,
            serde_json::from_value(json!({"text":"8080"}))?,
        )]),
    )?;
    let message = message.context("answer message")?;
    assert!(store.thread(&owner)?.sleep.is_none());
    assert!(store.has_pending_answers(&owner)?);
    assert!(crate::agent::prepare_peer_wake(&store, &owner)?.is_some());
    assert_eq!(
        store.take_answers(&owner, &Default::default())?.0[0]["id"],
        json!(message.id)
    );
    Ok(())
}

struct PublishedNeeds(parking_lot::Mutex<Vec<Value>>);

impl Events for PublishedNeeds {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        if name == "river-pilot-needs-human" {
            self.0.lock().push(payload);
        }
        Ok(())
    }
}

#[tokio::test]
async fn needs_you_is_resent_only_when_it_changes_and_carries_only_listed_checks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut value = pr(1);
    value["checkDetails"] = json!([
        {"name":"build","state":"passed","link":"","required":true},
        {"name":"e2e","state":"pending","link":"","required":false}
    ]);
    let url = value["url"].as_str().unwrap().to_owned();
    store.save_pr(&owner, value.clone())?;
    store.declare_needs(&owner, Some("n"), &[declaration(&url, "Decide")])?;
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let published = Arc::new(PublishedNeeds(Default::default()));
    let core = Core::new(Arc::new(state), published.clone(), Arc::new(NoopPlatform));
    for _ in 0..3 {
        crate::needs_human::emit(&core)?;
    }
    let sent = published.0.lock().clone();
    assert_eq!(sent.len(), 1, "an unchanged list is sent once");
    let checks = &sent[0][0]["pr"]["checkDetails"];
    assert_eq!(checks.as_array().unwrap().len(), 1, "{checks}");
    assert_eq!(checks[0]["state"], "pending");
    core.state.store.lock().declare_needs(
        &owner,
        Some("m"),
        &[declaration(&url, "Decide again")],
    )?;
    crate::needs_human::emit(&core)?;
    assert_eq!(published.0.lock().len(), 2, "a changed list is sent");
    crate::peers::receive(&core, "another-host", "river-pilot-needs-human", &json!([]))?;
    assert_eq!(
        published.0.lock().len(),
        3,
        "the windows get the relayed list"
    );
    crate::needs_human::emit(&core)?;
    assert_eq!(
        published.0.lock().len(),
        4,
        "a relayed list reaches no peer, so the next publication is sent though unchanged"
    );
    Ok(())
}

fn attached_label(store: &Store, owner: &str) -> Result<&'static str> {
    Ok(crate::needs_human::pr_label(Some(
        &store.details(owner)?["prs"][0],
    )))
}

fn approval(url: &str, title: &str) -> DeclaredNeed {
    serde_json::from_value(json!({"kind":"pr_approval","url":url,"title":title})).unwrap()
}

#[test]
fn needs_you_lists_every_declared_pr_with_its_state_and_no_attached_pr_on_its_own() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let declarer = create(&mut store, root.path())?;
    let attached = pr(9002);
    store.save_pr(&owner, attached)?;
    let mut failing = pr(9001);
    failing["checks"] = json!("failed");
    let url = failing["url"].as_str().unwrap().to_owned();
    store.declare_needs(&declarer, Some("n"), &[approval(&url, "Merge the fix")])?;
    store.observe_needs_pr(&failing)?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1, "only the declared PR is listed: {needs:#?}");
    assert_eq!(needs[0].kind, NeedKind::PrApproval);
    assert_eq!(needs[0].url, url);
    assert_eq!(needs[0].action.as_deref(), Some("checks failed"));
    let mut running = pr(9001);
    running["checks"] = json!("pending");
    store.observe_needs_pr(&running)?;
    assert_eq!(
        store.needs_human(None)?[0].action.as_deref(),
        Some("pending")
    );
    store.observe_needs_pr(&pr(9001))?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs[0].action.as_deref(), Some("merge"));
    let mut queued = pr(9001);
    queued["mergeQueue"] = json!({"state":"queued"});
    store.observe_needs_pr(&queued)?;
    assert_eq!(
        store.needs_human(None)?[0].action.as_deref(),
        Some("queued")
    );
    Ok(())
}

#[test]
fn an_advisory_check_never_changes_the_checks_word() {
    let mut snapshot = sticky_snapshot("", None, "d22594bf953132987cd025ed464d70137a0c2eab");
    let check = |name: &str, state, required| Check {
        name: name.into(),
        state,
        link: String::new(),
        required,
    };
    snapshot.checks = vec![
        check("CI", CheckState::Passed, true),
        check("Terraform Gate", CheckState::Failed, false),
        check("Task generation (advisory)", CheckState::Pending, false),
    ];
    assert_eq!(snapshot.checks_word(), "passed");
    snapshot.checks[0].state = CheckState::Failed;
    assert_eq!(snapshot.checks_word(), "failed");
    snapshot.checks[0].state = CheckState::Passed;
    snapshot.expected_checks = vec!["Size Checks".into()];
    assert_eq!(snapshot.checks_word(), "pending");
    snapshot.expected_checks.clear();
    for check in &mut snapshot.checks {
        check.required = false;
    }
    assert_eq!(
        snapshot.checks_word(),
        "failed",
        "with no required checks, every check gates the merge"
    );
}

#[test]
fn redeclaring_a_resolved_pr_approval_reopens_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let declarer = create(&mut store, root.path())?;
    let value = pr(9003);
    let url = value["url"].as_str().unwrap().to_owned();
    let need = approval(&url, "Merge it");
    store.declare_needs(&declarer, Some("n"), std::slice::from_ref(&need))?;
    store.observe_needs_pr(&value)?;
    let id = store.needs_human(None)?[0].id.clone();
    store.set_need_dismissed(&declarer, &id, None, true)?;
    store.resolve_need(&declarer, ResolveNeed { need: id.clone() })?;
    assert!(store.needs_human(None)?.is_empty());
    store.declare_needs(&declarer, Some("n2"), &[need])?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1, "{needs:#?}");
    assert_eq!(needs[0].id, id);
    assert!(
        !needs[0].dismissed,
        "re-declaring also clears the dismissal"
    );
    assert_eq!(needs[0].action.as_deref(), Some("merge"));
    Ok(())
}

#[test]
fn needs_from_every_host_keep_one_item_per_pull_request() {
    let url = "https://github.com/acme/app/pull/9004";
    let merged = crate::peers::one_item_per_pr(vec![
        json!({"id":"pr_approval:a","kind":"pr_approval","url":url,"ownerHost":"mac"}),
        json!({"id":"pr_approval:b","kind":"pr_approval","url":"https://github.com/ACME/App/pull/9004/files","ownerHost":"vm"}),
        json!({"id":"decision:c","kind":"decision","url":url,"ownerHost":"vm"}),
        json!({"id":"pr_approval:d","kind":"pr_approval","url":"https://github.com/acme/app/pull/9005","ownerHost":"vm"}),
    ]);
    let ids: Vec<&str> = merged
        .iter()
        .map(|need| need["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["pr_approval:a", "decision:c", "pr_approval:d"]);
    let merged = crate::peers::one_item_per_pr(vec![
        json!({"id":"pr_approval:a","kind":"pr_approval","url":url,"dismissed":true}),
        json!({"id":"pr_approval:b","kind":"pr_approval","url":url,"dismissed":false}),
    ]);
    assert_eq!(merged.len(), 1);
    assert_eq!(
        merged[0]["id"], "pr_approval:b",
        "an active item beats a dismissed one"
    );
}

#[test]
fn a_dismissed_pr_item_never_hides_another_threads_active_one() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, root.path())?;
    let second = create(&mut store, root.path())?;
    let url = pr(9007)["url"].as_str().unwrap().to_owned();
    store.declare_needs(&first, Some("n"), &[approval(&url, "Merge it")])?;
    let dismissed = store.needs_human(None)?.remove(0);
    store.set_need_dismissed(&first, &dismissed.id, None, true)?;
    store.declare_needs(&second, Some("n"), &[approval(&url, "Merge it now")])?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1, "{needs:#?}");
    assert_eq!(needs[0].thread_id, second);
    assert!(!needs[0].dismissed);
    Ok(())
}

#[test]
fn an_attached_prs_chip_counts_its_passed_required_checks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut value = pr(9008);
    value["checkDetails"] = json!([
        {"name":"CI","state":"passed","link":"","required":true},
        {"name":"Terraform Gate","state":"pending","link":"","required":false},
    ]);
    let url = value["url"].as_str().unwrap().to_owned();
    store.save_pr(&owner, value)?;
    store.declare_needs(&owner, Some("n"), &[approval(&url, "Merge it")])?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs[0].action.as_deref(), Some("merge"));
    assert_eq!(needs[0].pr.as_ref().unwrap()["readyToMerge"], true);
    Ok(())
}

#[test]
fn an_action_needs_no_pr_or_question_and_stays_until_resolved() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let declarer = create(&mut store, root.path())?;
    let action: DeclaredNeed = serde_json::from_value(json!({
        "kind":"action",
        "title":"Mint a Tailscale auth key for the rig",
        "body":"1. Open the admin console\n2. Create a reusable key",
        "due":"2026-11-07T17:00:00Z"
    }))?;
    store.declare_needs(&declarer, Some("n"), &[action])?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1, "{needs:#?}");
    assert_eq!(needs[0].declared_kind, Some(DeclaredKind::Action));
    assert_eq!(needs[0].url, "");
    assert_eq!(needs[0].due.as_deref(), Some("2026-11-07T17:00:00Z"));
    assert!(needs[0].body.as_deref().unwrap().contains("reusable key"));
    assert!(needs[0].question.is_none());
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum PublishedKind {
        Decision,
        PrApproval,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PublishedNeed {
        declared_kind: Option<PublishedKind>,
    }
    for body in crate::store::rows(&store.conn, "SELECT body FROM human_decisions", [])? {
        let published: PublishedNeed = serde_json::from_value(body)?;
        assert!(matches!(
            published.declared_kind,
            Some(PublishedKind::Decision | PublishedKind::PrApproval)
        ));
    }
    let posted: DeclaredNeed =
        serde_json::from_value(json!({"kind":"action","title":"Mint the key"}))?;
    assert!(crate::needs_human::ensure_declarable(&posted).is_err());
    assert!(
        crate::needs_human::ensure_declarable(&declaration(
            &format!("thread:{declarer}"),
            "Which key?"
        ))
        .is_ok()
    );
    store.resolve_need(
        &declarer,
        ResolveNeed {
            need: "Mint a Tailscale auth key for the rig".into(),
        },
    )?;
    assert!(store.needs_human(None)?.is_empty());

    let late: DeclaredNeed =
        serde_json::from_value(json!({"kind":"action","title":"Renew","due":"tomorrow"}))?;
    assert!(store.declare_needs(&declarer, Some("n"), &[late]).is_err());
    let elsewhere: DeclaredNeed =
        serde_json::from_value(json!({"kind":"action","title":"Look","url":"ftp://host/x"}))?;
    assert!(
        store
            .declare_needs(&declarer, Some("n"), &[elsewhere])
            .is_err()
    );

    let value = pr(9006);
    let url = value["url"].as_str().unwrap().to_owned();
    let review: DeclaredNeed = serde_json::from_value(
        json!({"kind":"action","title":"Read the migration notes","url":url}),
    )?;
    store.declare_needs(&declarer, Some("n"), &[review])?;
    assert_eq!(store.needs_human(None)?.len(), 1);
    let mut merged = value;
    merged["state"] = json!("MERGED");
    store.observe_needs_pr(&merged)?;
    assert!(
        store.needs_human(None)?.is_empty(),
        "an action on a PR resolves when it merges"
    );
    Ok(())
}

#[test]
fn a_standing_threads_repeated_card_keeps_the_users_dismissal_and_their_done() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let declarer = create(&mut store, root.path())?;
    let action: DeclaredNeed = serde_json::from_value(json!({
        "kind":"action",
        "title":"Complete the check",
        "body":"1. Do the thing\n2. Reply here"
    }))?;
    let id = store.declare_needs(&declarer, None, std::slice::from_ref(&action))?[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The user dismisses it; the thread posts the same card again next
    // tick. The dismissal stands.
    let version = store.needs_human(None)?[0].version.clone();
    assert!(
        !version.is_empty(),
        "an action card is versioned by its content"
    );
    store.set_need_dismissed(&declarer, &id, Some(&version), true)?;
    store.declare_needs(&declarer, None, std::slice::from_ref(&action))?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1);
    assert!(
        needs[0].dismissed,
        "an unchanged re-declaration keeps the dismissal"
    );
    // A changed card is news: it comes back.
    let changed: DeclaredNeed = serde_json::from_value(json!({
        "kind":"action",
        "title":"Complete the check",
        "body":"1. Do the thing\n2. Reply here\n3. Then restart"
    }))?;
    store.declare_needs(&declarer, None, std::slice::from_ref(&changed))?;
    assert!(!store.needs_human(None)?[0].dismissed);
    // The user marks it done — at the version they saw: a Done aimed at the
    // earlier wording is refused — resolved, and the same card again does
    // not reopen it; a changed one does.
    assert!(store.complete_need(&declarer, &id, Some(&version)).is_err());
    let current = store.needs_human(None)?[0].version.clone();
    store.complete_need(&declarer, &id, Some(&current))?;
    assert!(store.needs_human(None)?.is_empty());
    store.declare_needs(&declarer, None, std::slice::from_ref(&changed))?;
    assert!(
        store.needs_human(None)?.is_empty(),
        "done stays done for the same card"
    );
    let changed_again: DeclaredNeed = serde_json::from_value(json!({
        "kind":"action",
        "title":"Complete the check",
        "body":"A new ask entirely."
    }))?;
    store.declare_needs(&declarer, None, std::slice::from_ref(&changed_again))?;
    assert_eq!(
        store.needs_human(None)?.len(),
        1,
        "a changed card is a new ask"
    );
    // The thread's own resolution is not sticky the same way: it resolves,
    // then re-adds the identical card deliberately, and it is back.
    store.resolve_need(
        &declarer,
        crate::needs_human::ResolveNeed { need: id.clone() },
    )?;
    assert!(store.needs_human(None)?.is_empty());
    store.declare_needs(&declarer, None, std::slice::from_ref(&changed_again))?;
    assert_eq!(store.needs_human(None)?.len(), 1);
    // A build from before Done, rolled back to, rewrites the row on an
    // identical re-declaration (it knows no completion) and reopens the
    // card there; back on this build the card is not listed, and the same
    // declaration again stays done.
    store.complete_need(&declarer, &id, None)?;
    assert!(store.needs_human(None)?.is_empty());
    let mut entry: serde_json::Value = serde_json::from_str(&store.conn.query_row(
        "SELECT body FROM human_decisions WHERE id=?1",
        [&id],
        |row| row.get::<_, String>(0),
    )?)?;
    entry.as_object_mut().unwrap().remove("resolved");
    entry.as_object_mut().unwrap().remove("resolution");
    store.conn.execute(
        "UPDATE human_decisions SET body=?2 WHERE id=?1",
        params![&id, entry.to_string()],
    )?;
    assert!(
        store.needs_human(None)?.is_empty(),
        "a Done the old build undid is still done here"
    );
    // And the row itself is put right, for the board and the archive.
    store.reconcile_completed_needs()?;
    let resolved: bool = store.conn.query_row(
        "SELECT json_extract(body,'$.resolved') IS 1 FROM human_decisions WHERE id=?1",
        [&id],
        |row| row.get(0),
    )?;
    assert!(resolved);
    store.declare_needs(&declarer, None, std::slice::from_ref(&changed_again))?;
    assert!(store.needs_human(None)?.is_empty());
    // A completion ends with any change in between, whoever made it: the
    // old build, rolled back to, declares a different card under the same
    // identity; back here, the ORIGINAL card again is a new ask.
    let other_words: DeclaredNeed = serde_json::from_value(json!({
        "kind":"action",
        "title":"Complete the check",
        "body":"Different steps, same title."
    }))?;
    let mut entry: serde_json::Value = serde_json::from_str(&store.conn.query_row(
        "SELECT body FROM human_decisions WHERE id=?1",
        [&id],
        |row| row.get::<_, String>(0),
    )?)?;
    entry["declaration"] = serde_json::to_value(&other_words)?;
    entry.as_object_mut().unwrap().remove("resolved");
    entry.as_object_mut().unwrap().remove("resolution");
    store.conn.execute(
        "UPDATE human_decisions SET body=?2 WHERE id=?1",
        params![&id, entry.to_string()],
    )?;
    store.declare_needs(&declarer, None, std::slice::from_ref(&changed_again))?;
    assert_eq!(
        store.needs_human(None)?.len(),
        1,
        "a card declared after a change is new"
    );
    store.complete_need(&declarer, &id, None)?;
    // The completion travels with the thread's archive: restored
    // elsewhere, the same card again stays done.
    store.archive_thread(&declarer)?;
    let fresh = tempfile::tempdir()?;
    let mut restored = Store::open(fresh.path())?;
    restored.restore_archive(&store.archive_dir(&declarer))?;
    assert!(restored.needs_human(None)?.is_empty());
    restored.declare_needs(&declarer, None, std::slice::from_ref(&changed_again))?;
    assert!(
        restored.needs_human(None)?.is_empty(),
        "done stays done after a restore"
    );
    // An archive whose completions name another thread's card is refused:
    // a completion is of the restored thread's own cards only.
    let other = create(&mut store, root.path())?;
    let others: DeclaredNeed = serde_json::from_value(json!({
        "kind":"action",
        "title":"Someone else's task",
        "body":"Theirs."
    }))?;
    let other_card = store.declare_needs(&other, None, std::slice::from_ref(&others))?[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let manifest_path = store.archive_dir(&declarer).join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&fs_err::read_to_string(&manifest_path)?)?;
    manifest["details"]["completedNeeds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": other_card, "declaration": others}));
    fs_err::write(&manifest_path, serde_json::to_string(&manifest)?)?;
    let elsewhere = tempfile::tempdir()?;
    let mut forged = Store::open(elsewhere.path())?;
    assert!(
        forged
            .restore_archive(&store.archive_dir(&declarer))
            .is_err()
    );
    assert!(forged.thread(&declarer).is_err(), "refused whole");
    // Only an action is marked done.
    let question: DeclaredNeed = declaration(&format!("thread:{declarer}"), "Which way?");
    let qid = store.declare_needs(&declarer, None, &[question])?[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(store.complete_need(&declarer, &qid, None).is_err());
    Ok(())
}

fn github_pr(number: u64) -> Value {
    let url = format!("https://github.com/acme/app/pull/{number}");
    json!({"id":url,"url":url,"number":number,"title":"Change","state":"OPEN","isDraft":false,"headRefName":"change","headRefOid":"5d9d49584c28c901dc171f6c327ff07411946b69","baseRefName":"main","reviewDecision":"APPROVED","mergeable":"UNKNOWN","mergeStateStatus":"UNKNOWN","mergeQueue":null,"autoMerge":null,"mergedAt":null,"closedAt":null,"checks":"passed","checkDetails":[
        {"name":"CI / CI","state":"passed","link":"","required":true},
        {"name":"Agentic Pre-Merge","state":"skipped","link":"","required":true},
        {"name":"Trivy","state":"passed","link":"","required":false},
    ],"lastCheckedAt":chrono::Utc::now().to_rfc3339()})
}

fn advisory_failure(pr: &mut Value) {
    pr["mergeable"] = json!("MERGEABLE");
    pr["mergeStateStatus"] = json!("UNSTABLE");
    pr["checkDetails"][2]["state"] = json!("failed");
}

#[test]
fn a_declared_prs_chip_names_its_github_state_and_never_says_not_ready() {
    let label = |edit: fn(&mut Value)| {
        let mut pr = github_pr(108);
        edit(&mut pr);
        crate::needs_human::pr_label(Some(&pr))
    };
    assert_eq!(
        label(|_| {}),
        "pending",
        "GitHub is still computing mergeability"
    );
    assert_eq!(
        label(advisory_failure),
        "merge",
        "only an advisory check failed"
    );
    assert_eq!(
        label(|pr| {
            advisory_failure(pr);
            pr["checkDetails"][0]["state"] = json!("failed");
            pr["checks"] = json!("failed");
        }),
        "checks failed"
    );
    assert_eq!(
        label(|pr| {
            advisory_failure(pr);
            pr["mergeQueue"] = json!({"state":"queued","position":1,"entryState":"AWAITING_CHECKS","enqueuedAt":"2026-11-12T18:57:42Z"});
        }),
        "queued"
    );
    assert_eq!(
        label(|pr| {
            pr["isDraft"] = json!(true);
            pr["mergeable"] = json!("MERGEABLE");
            pr["mergeStateStatus"] = json!("DRAFT");
        }),
        "draft"
    );
    assert_eq!(
        label(|pr| {
            pr["mergeable"] = json!("CONFLICTING");
            pr["mergeStateStatus"] = json!("DIRTY");
        }),
        "conflict"
    );
    assert_eq!(
        label(|pr| {
            advisory_failure(pr);
            pr["autoMerge"] = json!({"enabledAt":"2026-11-12T18:00:00Z","enabledBy":"ada","mergeMethod":"SQUASH"});
        }),
        "armed"
    );
    assert_eq!(
        label(|pr| {
            pr["mergeable"] = json!("MERGEABLE");
            pr["mergeStateStatus"] = json!("BLOCKED");
            pr["reviewDecision"] = json!("REVIEW_REQUIRED");
        }),
        "approve"
    );
    assert_eq!(
        label(|pr| {
            pr["mergeable"] = json!("MERGEABLE");
            pr["mergeStateStatus"] = json!("BLOCKED");
            pr["reviewDecision"] = json!("CHANGES_REQUESTED");
        }),
        "changes requested"
    );
    assert_eq!(label(|pr| pr["state"] = json!("MERGED")), "merged");
    assert_eq!(label(|pr| pr["state"] = json!("CLOSED")), "closed");
    assert_eq!(crate::needs_human::pr_label(None), "pending");
}

#[test]
fn a_declared_approval_of_an_unattached_pr_is_refreshed_and_shows_its_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let declarer = create(&mut store, root.path())?;
    let mut value = github_pr(108);
    let url = value["url"].as_str().unwrap().to_owned();
    store.declare_needs(&declarer, Some("n"), &[approval(&url, "Merge it")])?;
    assert_eq!(
        store.decision_prs_to_refresh()?,
        [(url.clone(), declarer.clone())],
        "a declared PR no thread attached gets its own status fetch"
    );
    store.observe_needs_pr(&value)?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1, "{needs:#?}");
    assert_eq!(needs[0].pr.as_ref().unwrap()["mergeable"], "UNKNOWN");
    assert_eq!(needs[0].action.as_deref(), Some("pending"));
    advisory_failure(&mut value);
    store.observe_needs_pr(&value)?;
    let needs = store.needs_human(None)?;
    assert_eq!(needs[0].action.as_deref(), Some("merge"));
    assert_eq!(needs[0].pr.as_ref().unwrap()["readyToMerge"], true);
    Ok(())
}

#[tokio::test]
async fn cached_pr_status_with_a_note_invalidates_an_unattached_approval() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let id = create(&mut core.state.store.lock(), root.path())?;
    let url = "https://github.com/Acme/App/pull/108";
    core.state
        .store
        .lock()
        .declare_needs(&id, Some("n"), &[approval(url, "Merge it")])?;
    let mut view = pr(108);
    view["statusCheckRollup"] = json!([{"name":"CI","status":"COMPLETED","conclusion":"SUCCESS"}]);
    let mut current = crate::pr_poller::Current {
        snapshot: Arc::new(crate::pr::from_responses(url, 108, &view, &[], &[])),
        note: None,
    };
    let card = || -> Result<Value> {
        Ok(core.state.store.lock().needs_human(Some(&id))?[0]
            .pr
            .clone()
            .unwrap())
    };
    crate::workflow::record_pr_status(&core, &id, url, &current)?;
    assert_eq!(card()?["readyToMerge"], true);
    current.note = Some("Polling paused".into());
    crate::workflow::record_pr_status(&core, &id, url, &current)?;
    let stale = card()?;
    assert_eq!(stale["error"], "Polling paused");
    assert_eq!(stale["readyToMerge"], false);
    current.note = None;
    crate::workflow::record_pr_status(&core, &id, url, &current)?;
    assert_eq!(card()?["readyToMerge"], true);
    Ok(())
}

#[test]
fn behind_is_ready_to_merge_only_under_a_merge_queue_and_blocked_stays_blocked() {
    let label = |edit: fn(&mut Value)| {
        let mut pr = github_pr(108);
        pr["mergeable"] = json!("MERGEABLE");
        edit(&mut pr);
        crate::needs_human::pr_label(Some(&pr))
    };
    assert_eq!(
        label(|pr| {
            pr["mergeStateStatus"] = json!("BEHIND");
            pr["mergeQueueEnabled"] = json!(true);
        }),
        "merge",
        "the merge queue brings the branch up to date itself"
    );
    assert_eq!(
        label(|pr| {
            pr["mergeStateStatus"] = json!("BEHIND");
            pr["mergeQueueEnabled"] = json!(true);
            pr["reviewDecision"] = Value::Null;
        }),
        "merge"
    );
    assert_eq!(
        label(|pr| {
            pr["mergeStateStatus"] = json!("BEHIND");
            pr["mergeQueueEnabled"] = json!(false);
        }),
        "behind"
    );
    assert_eq!(
        label(|pr| pr["mergeStateStatus"] = json!("BEHIND")),
        "behind",
        "an older daemon's record names no merge queue"
    );
    assert_eq!(
        label(|pr| {
            pr["mergeStateStatus"] = json!("BLOCKED");
            pr["mergeQueueEnabled"] = json!(true);
        }),
        "blocked",
        "another rule blocks a green, approved PR"
    );
}

#[test]
fn an_unknown_pr_is_read_again_within_the_short_window() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let declarer = create(&mut store, root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut value = github_pr(108);
    let url = value["url"].as_str().unwrap().to_owned();
    store.declare_needs(&declarer, Some("n"), &[approval(&url, "Merge it")])?;
    let read_ago = |store: &Store, seconds: i64| -> Result<Vec<(String, String)>> {
        let at = (chrono::Utc::now() - chrono::TimeDelta::seconds(seconds)).to_rfc3339();
        store.conn.execute(
            "UPDATE human_decisions SET body=json_set(body,'$.lastCheckedAt',?1)",
            [&at],
        )?;
        store.decision_prs_to_refresh()
    };
    store.observe_needs_pr(&value)?;
    assert_eq!(
        read_ago(&store, 15)?,
        [(url.clone(), declarer.clone())],
        "a stored UNKNOWN is due again after the short retry"
    );
    assert!(read_ago(&store, 5)?.is_empty());
    let since = store.needs_human(None)?[0].pr.as_ref().unwrap()["unknownSince"].clone();
    store.observe_needs_pr(&value)?;
    assert_eq!(
        store.needs_human(None)?[0].pr.as_ref().unwrap()["unknownSince"],
        since,
        "a run of UNKNOWN reads keeps its start"
    );
    store.conn.execute(
        "UPDATE human_decisions SET body=json_set(body,'$.pr.unknownSince','2020-01-01T00:00:00Z')",
        [],
    )?;
    assert!(
        read_ago(&store, 15)?.is_empty(),
        "after the retry window the normal cadence applies"
    );
    assert_eq!(read_ago(&store, 61)?.len(), 1);
    value["mergeable"] = json!("MERGEABLE");
    value["mergeStateStatus"] = json!("CLEAN");
    store.observe_needs_pr(&value)?;
    assert!(store.needs_human(None)?[0].pr.as_ref().unwrap()["unknownSince"].is_null());
    assert!(read_ago(&store, 15)?.is_empty());

    value["mergeable"] = json!("UNKNOWN");
    value["mergeStateStatus"] = json!("UNKNOWN");
    let saved = store.save_pr(&owner, value.clone())?;
    assert_eq!(
        crate::needs_human::refresh_interval(&saved),
        crate::needs_human::UNKNOWN_RETRY,
        "an attached UNKNOWN PR is read again soon too"
    );
    value["mergeable"] = json!("MERGEABLE");
    let saved = store.save_pr(&owner, value)?;
    assert_eq!(
        crate::needs_human::refresh_interval(&saved),
        crate::needs_human::REFRESH_INTERVAL
    );
    Ok(())
}

#[test]
fn read_thread_on_a_reader_leaves_a_settled_need_for_the_writer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    store.conn.execute(
        "INSERT INTO items VALUES(?1,'q1',json_object('id','q1','kind','question','state','resolved','text','Pick one'),1)",
        [&id],
    )?;
    let need_id = format!("decision:{id}:q1");
    let body = json!({
        "id":need_id,"kind":"decision","title":"Pick one","url":format!("thread:{id}"),
        "threadId":id,"threadTitle":"Task","since":"2020-01-01T00:00:00Z","questionId":"q1"
    });
    store.conn.execute(
        "INSERT INTO human_decisions VALUES(?1,?2,?3)",
        params![need_id, id, body.to_string()],
    )?;
    let reader = store.archive_reader()?;
    assert_eq!(reader.settled_needs()?.len(), 1);
    for view in [
        ThreadView::Records,
        ThreadView::State,
        ThreadView::Transcript,
    ] {
        reader.read_thread(
            &id,
            ReadThread {
                id: None,
                view: Some(view),
                before: None,
            },
        )?;
    }
    assert_eq!(reader.settled_needs()?.len(), 1);
    store.reconcile_needs()?;
    assert!(reader.settled_needs()?.is_empty());
    Ok(())
}

#[test]
fn background_pr_refresh_skips_retired_deleted_and_peer_host_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let active = create(&mut store, root.path())?;
    let retired = create(&mut store, root.path())?;
    let retired_with_need = create(&mut store, root.path())?;
    let deleted = create(&mut store, root.path())?;
    let remote = create(&mut store, root.path())?;

    let pr_json = |n: u64| {
        let url = format!("https://github.com/acme/repo/pull/{n}");
        json!({
            "id": url,
            "url": url,
            "number": n,
            "title": format!("PR {n}"),
            "state": "OPEN",
            "checks": "pending",
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
        })
    };
    store.save_pr(&active, pr_json(1))?;
    store.save_pr(&retired, pr_json(2))?;
    store.save_pr(&retired_with_need, pr_json(3))?;
    store.save_pr(&deleted, pr_json(4))?;
    store.save_pr(&remote, pr_json(5))?;

    let need_url = "https://github.com/acme/repo/pull/3".to_owned();
    store.declare_needs(
        &retired_with_need,
        Some("n1"),
        &[approval(&need_url, "Merge PR 3")],
    )?;
    let remote_need_url = "https://github.com/acme/repo/pull/5".to_owned();
    store.declare_needs(
        &remote,
        Some("n2"),
        &[approval(&remote_need_url, "Merge PR 5")],
    )?;

    store.patch(json!({"id": retired, "placement": "retired"}))?;
    store.patch(json!({"id": retired_with_need, "placement": "retired"}))?;
    store.patch(json!({"id": deleted, "placement": "retired"}))?;
    store.delete_thread(&deleted)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','other-host') WHERE id=?1",
        [&remote],
    )?;

    assert_eq!(
        store.pr_refresh_threads(true)?,
        vec![active.clone()],
        "only active local threads have their attached PRs polled in the background"
    );
    assert_eq!(
        store.decision_prs_to_refresh()?,
        vec![(need_url.clone(), retired_with_need.clone())],
        "a retired local thread's unresolved PR-linked need still refreshes, while remote-host and deleted ones do not"
    );

    // A fresher decision-PR observation is displayed even when an unrelated
    // retired thread still holds an older attached row for the same PR.
    let mut fresh = pr_json(3);
    fresh["checks"] = json!("passed");
    store.conn.execute(
        "UPDATE prs SET body=json_set(body,'$.lastCheckedAt','2020-01-01T00:00:00Z') WHERE id=?1",
        [&need_url],
    )?;
    store.observe_needs_pr(&fresh)?;
    let listed = store.needs_human(None)?;
    let card = listed
        .iter()
        .find(|item| item.url == need_url)
        .expect("need card for PR 3");
    assert_eq!(
        card.pr.as_ref().unwrap()["checks"],
        json!("passed"),
        "a fresher decision refresh must not be hidden by a stale attached PR row"
    );
    assert_eq!(card.pr.as_ref().unwrap()["readyToMerge"], json!(true));

    // A subsequent poll failure on the attached PR propagates to matching
    // decisions so merge readiness is cleared even though the decision's last
    // successful check is newer than the attachment's.
    store.pr_error(&retired_with_need, &need_url, "GitHub unavailable")?;
    let listed = store.needs_human(None)?;
    let card = listed
        .iter()
        .find(|item| item.url == need_url)
        .expect("need card for PR 3 after error");
    assert_eq!(
        card.pr.as_ref().unwrap()["error"],
        json!("GitHub unavailable"),
        "later attachment refresh failure must reach the displayed decision snapshot"
    );
    assert_eq!(card.pr.as_ref().unwrap()["readyToMerge"], json!(false));

    // Attach a green PR, declare a need, retire the thread, then fail its
    // first decision refresh (before `human_decisions.pr` has `lastCheckedAt`):
    // the failure must surface on the card and clear `readyToMerge`.
    let retired_green = create(&mut store, root.path())?;
    let mut green_pr = pr_json(7);
    green_pr["checks"] = json!("passed");
    let green_url = green_pr["url"].as_str().unwrap().to_owned();
    store.save_pr(&retired_green, green_pr)?;
    store.declare_needs(
        &retired_green,
        Some("n3"),
        &[approval(&green_url, "Merge PR 7")],
    )?;
    store.patch(json!({"id": retired_green, "placement": "retired"}))?;
    store.record_decision_pr_error(&green_url, "GitHub rate limited")?;
    let listed = store.needs_human(None)?;
    let card = listed
        .iter()
        .find(|item| item.url == green_url)
        .expect("need card for retired green PR 7 after first decision refresh fails");
    assert_eq!(
        card.pr.as_ref().unwrap()["error"],
        json!("GitHub rate limited"),
        "first failed decision refresh on a retired thread must not be hidden by its green attachment"
    );
    assert_eq!(card.pr.as_ref().unwrap()["readyToMerge"], json!(false));

    // A PR attached by a local delegated child (`$.via`) under an active
    // remote-owned parent stays in `pr_refresh_threads`.
    let local_child = create(&mut store, root.path())?;
    let mut via_pr = pr_json(6);
    via_pr["via"] = json!(local_child);
    store.save_pr(&remote, via_pr)?;
    let mut expected = vec![active, remote];
    expected.sort();
    let mut actual = store.pr_refresh_threads(true)?;
    actual.sort();
    assert_eq!(
        actual, expected,
        "local delegated child attachments under an active remote parent remain polled locally"
    );
    Ok(())
}

#[tokio::test]
async fn resolved_decisions_carry_recorded_answer_payload_and_backfill_legacy_rows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let pr_url = pr(9010)["url"].as_str().unwrap().to_owned();
    store.declare_needs(
        &owner,
        Some("n1"),
        &[
            DeclaredNeed {
                options: vec!["Option A".into(), "Option B".into()],
                context: Some("See brief:11111111-2222-3333-4444-555555555555".into()),
                ..declaration(&format!("thread:{owner}"), "Pick rollout strategy")
            },
            DeclaredNeed {
                options: vec!["Yes".into(), "No".into()],
                ..declaration(&format!("thread:{owner}"), "Skip this decision")
            },
            approval(&pr_url, "Merge PR"),
        ],
    )?;
    let open = store.needs_human(Some(&owner))?;
    let answered_need = open
        .iter()
        .find(|n| n.title == "Pick rollout strategy")
        .unwrap()
        .clone();
    let skipped_need = open
        .iter()
        .find(|n| n.title == "Skip this decision")
        .unwrap()
        .clone();
    let pr_need = open.iter().find(|n| n.title == "Merge PR").unwrap().clone();

    let ans_item: Item = serde_json::from_value(answered_need.question.clone().unwrap())?;
    let ans_qid = ans_item.request.unwrap().questions[0].id.clone();
    store.answer_question(
        &owner,
        &ans_item.id,
        std::collections::BTreeMap::from([(
            ans_qid,
            serde_json::from_value(json!({
                "selected": ["Option A"],
                "text": "Ship after soak"
            }))?,
        )]),
    )?;

    let skip_item: Item = serde_json::from_value(skipped_need.question.clone().unwrap())?;
    let skip_qid = skip_item.request.unwrap().questions[0].id.clone();
    store.answer_question(
        &owner,
        &skip_item.id,
        std::collections::BTreeMap::from([(
            skip_qid,
            serde_json::from_value(json!({
                "selected": [],
                "text": "",
                "skipped": true
            }))?,
        )]),
    )?;

    store.resolve_need(
        &owner,
        ResolveNeed {
            need: pr_need.id.clone(),
        },
    )?;

    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, _) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );

    let resolved =
        crate::workflow::execute(&core, &owner, "resolved_decisions", json!({}), false).await?;
    let list = resolved.as_array().unwrap();
    assert_eq!(
        list.len(),
        2,
        "resolved_decisions returns only decision cards, not pr_approval"
    );
    let first = list
        .iter()
        .find(|entry| entry["id"] == answered_need.id)
        .unwrap();
    assert_eq!(first["resolution"], "answered");
    assert_eq!(
        first["answer"],
        json!({"selected": ["Option A"], "text": "Ship after soak"})
    );
    let second = list
        .iter()
        .find(|entry| entry["id"] == skipped_need.id)
        .unwrap();
    assert_eq!(second["resolution"], "answered");
    assert_eq!(
        second["answer"],
        json!({"selected": [], "text": "", "skipped": true})
    );

    // Pre-upgrade resolved rows that lack `$.answer` on `human_decisions.body`
    // still backfill `answer` from the stored resolved question item.
    core.state.store.lock().conn.execute(
        "UPDATE human_decisions SET body = json_remove(body, '$.answer') WHERE id = ?1",
        [&answered_need.id],
    )?;
    let backfilled =
        crate::workflow::execute(&core, &owner, "resolved_decisions", json!({}), false).await?;
    let backfilled_first = backfilled
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == answered_need.id)
        .unwrap();
    assert_eq!(
        backfilled_first["answer"],
        json!({"selected": ["Option A"], "text": "Ship after soak"})
    );

    // Re-declaring an open decision overwrites its `human_decisions` row with a new
    // `questionId`, while `resolved_decisions` still returns a synthetic withdrawal
    // entry for the replaced `questionId` so `questionId`-bound briefs recover on reopen.
    core.state.store.lock().declare_needs(
        &owner,
        Some("n-redecl-1"),
        &[DeclaredNeed {
            options: vec!["Go".into(), "Stop".into()],
            ..declaration(&format!("thread:{owner}"), "Replaceable decision")
        }],
    )?;
    let old_q_id = core
        .state
        .store
        .lock()
        .needs_human(Some(&owner))?
        .into_iter()
        .find(|n| n.title == "Replaceable decision")
        .unwrap()
        .question
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    core.state.store.lock().declare_needs(
        &owner,
        Some("n-redecl-2"),
        &[DeclaredNeed {
            options: vec!["Go now".into(), "Stop".into()],
            ..declaration(&format!("thread:{owner}"), "Replaceable decision")
        }],
    )?;
    let after_replace =
        crate::workflow::execute(&core, &owner, "resolved_decisions", json!({}), false).await?;
    let replaced_entry = after_replace
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["questionId"] == old_q_id)
        .expect("replaced question ID must appear in resolved_decisions");
    assert_eq!(replaced_entry["resolution"], "resolved_by_thread");
    assert_eq!(
        replaced_entry["id"],
        format!("decision:{owner}:replaced:{old_q_id}")
    );

    // Answering Q1 and then re-declaring the same question as Q2 overwrites the
    // `human_decisions` row, while `resolved_decisions` still recovers Q1's recorded
    // answer under its distinct synthetic ID so `questionId`/`q.id`-bound briefs
    // hydrate Q1's answer and never fall through to Q2 after restart.
    let active_redecl = core
        .state
        .store
        .lock()
        .needs_human(Some(&owner))?
        .into_iter()
        .find(|n| n.title == "Replaceable decision")
        .unwrap()
        .question
        .unwrap();
    let answered_q_id = active_redecl["id"].as_str().unwrap().to_owned();
    let answered_field_id = active_redecl["request"]["questions"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    core.state.store.lock().answer_question(
        &owner,
        &answered_q_id,
        std::collections::BTreeMap::from([(
            answered_field_id,
            serde_json::from_value(json!({"selected": ["Go now"], "text": "Approved v1"}))?,
        )]),
    )?;
    core.state.store.lock().declare_needs(
        &owner,
        Some("n-redecl-3"),
        &[DeclaredNeed {
            options: vec!["Go v2".into(), "Stop".into()],
            ..declaration(&format!("thread:{owner}"), "Replaceable decision")
        }],
    )?;
    let after_redeclare_answered =
        crate::workflow::execute(&core, &owner, "resolved_decisions", json!({}), false).await?;
    let historical_answered = after_redeclare_answered
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["questionId"] == answered_q_id)
        .expect("answered Q1 must still appear in resolved_decisions after re-declaration as Q2");
    assert_eq!(historical_answered["resolution"], "answered");
    assert_eq!(
        historical_answered["answer"],
        json!({"selected": ["Go now"], "text": "Approved v1"})
    );
    assert_eq!(
        historical_answered["id"],
        format!("decision:{owner}:replaced:{answered_q_id}")
    );

    // Capability and replay contract for linked-host routing of `resolved_decisions`,
    // plus offline/older-peer fallback reading from the local replica without erroring.
    let remote_req = crate::session::Request::Workflow {
        thread_id: owner.clone(),
        operation: "resolved_decisions".into(),
        input: Some(json!({})),
    };
    assert_eq!(remote_req.requires(), Some(crate::link::RESOLVED_DECISIONS));
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::RESOLVED_DECISIONS));

    let hub_root = tempfile::tempdir()?;
    let mut hub_store = Store::open(hub_root.path())?;
    let remote_thread = core.state.store.lock().thread(&owner)?;
    hub_store.replica_put_thread(&remote_thread)?;
    let hub_state = State::new(
        Install {
            root: hub_root.path().into(),
            resource_dir: hub_root.path().into(),
            system_config_dir: hub_root.path().into(),
            version: "test".into(),
        },
        hub_store,
        Default::default(),
        None,
    )?;
    let (hub_events, _) = tokio::sync::watch::channel(Value::Null);
    let hub = Core::new(
        Arc::new(hub_state),
        Arc::new(DisplayedNeeds(hub_events)),
        Arc::new(NoopPlatform),
    );
    let offline_reply =
        crate::session::handle(&hub, crate::action::Actor::User, remote_req.clone()).await?;
    assert_eq!(
        offline_reply,
        json!([]),
        "an offline owning peer falls back cleanly to the local replica"
    );

    // Connected peer lacking `RESOLVED_DECISIONS` also falls back to local without calling peer;
    // a connected peer advertising `RESOLVED_DECISIONS` receives the forwarded call.
    struct MockPeer {
        caps: parking_lot::Mutex<Vec<&'static str>>,
        calls: std::sync::atomic::AtomicUsize,
    }
    impl crate::peers::Session for MockPeer {
        fn request(
            &self,
            _request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(json!([{"id": "remote-decision", "resolved": true}])) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": self.caps.lock().clone()}})
        }
    }

    let peer = Arc::new(MockPeer {
        caps: parking_lot::Mutex::new(vec![]),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        remote_thread.host.clone(),
        "remote-peer".into(),
        peer.clone(),
    )))?;
    let old_peer_reply =
        crate::session::handle(&hub, crate::action::Actor::User, remote_req.clone()).await?;
    assert_eq!(old_peer_reply, json!([]));
    assert_eq!(
        peer.calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a connected peer lacking RESOLVED_DECISIONS must not be asked"
    );

    peer.caps.lock().push(crate::link::RESOLVED_DECISIONS);
    let capable_reply =
        crate::session::handle(&hub, crate::action::Actor::User, remote_req).await?;
    assert_eq!(
        capable_reply,
        json!([{"id": "remote-decision", "resolved": true}])
    );
    assert_eq!(peer.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn resolved_decisions_brief_adds_cards_on_other_threads_naming_its_id() -> Result<()> {
    const BRIEF: &str = "a1b2c3d4-5678-4abc-9def-0123456789ab";
    const NEXT_BRIEF: &str = "f0e1d2c3-b4a5-4968-8776-655443322110";
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let lane = create(&mut store, root.path())?;
    let staff = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    let away = create(&mut store, root.path())?;
    let again = create(&mut store, root.path())?;
    let older = create(&mut store, root.path())?;
    let card = |title: &str, context: &str| DeclaredNeed {
        options: vec!["Canary".into(), "Cutover".into()],
        context: Some(context.into()),
        ..declaration(&format!("thread:{lane}"), title)
    };
    store.declare_needs(
        &staff,
        Some("staff-cards"),
        &[
            card(
                "Named in a link",
                &format!("Trade-offs.\n\nDetails: [Rollout brief](brief:{BRIEF})"),
            ),
            card("Named by prefix", &format!("See brief:{}", &BRIEF[..8])),
            card("Longer ID", &format!("See brief:{BRIEF}-v2")),
            card("Still open", &format!("Details: brief:{BRIEF}")),
        ],
    )?;
    store.declare_needs(
        &other,
        Some("other-cards"),
        &[card("Same question, no brief", "Unrelated")],
    )?;
    store.declare_needs(
        &away,
        Some("away-cards"),
        &[card("On a linked host", &format!("Details: brief:{BRIEF}"))],
    )?;
    let asked = card("Asked again", &format!("Details: brief:{BRIEF}"));
    store.declare_needs(&again, Some("again-1"), std::slice::from_ref(&asked))?;
    let before = card(
        "Asked before the upgrade",
        &format!("Details: brief:{BRIEF}"),
    );
    store.declare_needs(&older, Some("older-1"), std::slice::from_ref(&before))?;
    let mut first_ask = String::new();
    let mut older_ask = String::new();
    for (thread, title) in [
        (&staff, "Named in a link"),
        (&staff, "Named by prefix"),
        (&staff, "Longer ID"),
        (&other, "Same question, no brief"),
        (&away, "On a linked host"),
        (&again, "Asked again"),
        (&older, "Asked before the upgrade"),
    ] {
        let need = store
            .needs_human(Some(thread))?
            .into_iter()
            .find(|need| need.title == title)
            .context("declared card")?;
        let item: Item = serde_json::from_value(need.question.context("question item")?)?;
        if thread == &again {
            first_ask.clone_from(&item.id);
        }
        if thread == &older {
            older_ask.clone_from(&item.id);
        }
        let field = item.request.context("request")?.questions[0].id.clone();
        store.answer_question(
            thread,
            &item.id,
            std::collections::BTreeMap::from([(
                field,
                serde_json::from_value(json!({"selected": ["Canary"], "text": "Start at 5%"}))?,
            )]),
        )?;
    }
    // As a daemon from before `brief_links` left the older card: no link.
    store
        .conn
        .execute("DELETE FROM brief_links WHERE thread_id=?1", [&older])?;
    // Each asked again about the next brief: the new card overwrites the
    // answered one's row, which named this brief.
    for (thread, earlier) in [(&again, asked), (&older, before)] {
        let key = format!("{thread}-again");
        store.declare_needs(
            thread,
            Some(key.as_str()),
            &[DeclaredNeed {
                options: vec!["Canary v2".into(), "Cutover".into()],
                context: Some(format!("Republished: brief:{NEXT_BRIEF}")),
                ..earlier
            }],
        )?;
    }
    // A thread another host owns: that host answers for its cards.
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','linked-host') WHERE id=?1",
        [&away],
    )?;

    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, _) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );

    let linked = crate::workflow::execute(
        &core,
        &lane,
        "resolved_decisions",
        json!({"brief": BRIEF}),
        false,
    )
    .await?;
    let linked = linked.as_array().context("list")?;
    let on = |thread: &str| linked.iter().find(|need| need["threadId"] == thread);
    assert_eq!(linked.len(), 3, "{linked:?}");
    let named = on(staff.as_str()).context("the answered card naming the full ID")?;
    assert_eq!(named["title"], "Named in a link");
    assert_eq!(
        named["answer"],
        json!({"selected": ["Canary"], "text": "Start at 5%"})
    );
    // The earlier question of each re-pointed card, linked when declared or,
    // for the card from before `brief_links`, when its row was overwritten.
    for (thread, first) in [(&again, &first_ask), (&older, &older_ask)] {
        let earlier = on(thread.as_str()).context("the earlier question")?;
        assert_eq!(earlier["id"], format!("decision:{thread}:replaced:{first}"));
        assert_eq!(
            earlier["answer"],
            json!({"selected": ["Canary"], "text": "Start at 5%"})
        );
        assert_eq!(
            earlier["context"],
            json!(format!("Details: brief:{BRIEF}")),
            "named as the card that asked it was"
        );
    }
    let next = crate::workflow::execute(
        &core,
        &lane,
        "resolved_decisions",
        json!({"brief": NEXT_BRIEF}),
        false,
    )
    .await?;
    assert_eq!(
        next,
        json!([]),
        "the next brief's card is still open, and the earlier question never named it"
    );

    let own =
        crate::workflow::execute(&core, &lane, "resolved_decisions", json!({}), false).await?;
    assert_eq!(
        own,
        json!([]),
        "without `brief`, only the thread's own cards"
    );

    // The link travels with the card's thread through an archive.
    let archive = {
        let mut store = core.state.store.lock();
        store.archive_thread(&again)?;
        store.archive_dir(&again)
    };
    let fresh = tempfile::tempdir()?;
    let mut restored = Store::open(fresh.path())?;
    restored.restore_archive(&archive)?;
    let after = restored.resolved_decisions(&lane, Some(BRIEF))?;
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(
        after[0]["id"],
        format!("decision:{again}:replaced:{first_ask}")
    );
    assert_eq!(
        after[0]["answer"],
        json!({"selected": ["Canary"], "text": "Start at 5%"})
    );

    // An archive whose link names another thread's question is refused
    // whole, so the thread that asked it keeps its link.
    let forged_root = {
        let mut store = core.state.store.lock();
        store.archive_thread(&older)?;
        store.archive_dir(&older)
    };
    let manifest_path = forged_root.join("manifest.json");
    let mut manifest: Value = serde_json::from_str(&fs_err::read_to_string(&manifest_path)?)?;
    manifest["details"]["briefLinks"]
        .as_array_mut()
        .context("brief links")?
        .push(json!({"briefId": BRIEF, "questionId": first_ask, "card": {}}));
    fs_err::write(&manifest_path, serde_json::to_string(&manifest)?)?;
    assert!(restored.restore_archive(&forged_root).is_err());
    assert!(restored.thread(&older).is_err(), "refused whole");
    let kept = restored.resolved_decisions(&lane, Some(BRIEF))?;
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0]["threadId"], again.as_str());
    Ok(())
}

#[test]
fn listed_needs_reads_only_the_threads_its_needs_name() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let active_owner = create(&mut store, root.path())?;
    let retired_owner = create(&mut store, root.path())?;
    {
        let mut retired_thread = store.thread(&retired_owner)?;
        retired_thread.placement = Placement::Retired;
        store.save_thread(&retired_thread)?;
    }

    let template: String = store.conn.query_row(
        "SELECT body FROM threads WHERE id=?1",
        [&retired_owner],
        |row| row.get(0),
    )?;
    {
        let tx = store.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO threads(id, body) VALUES('undecodable', '{}')",
            [],
        )?;
        let foreign_tid = "foreign-0000-0000-4000-8000-000000000000";
        tx.execute(
            "INSERT INTO threads(id, body) VALUES(?1, json_set(?2, '$.id', ?1, '$.host', 'other-host', '$.title', 'Foreign'))",
            params![foreign_tid, &template],
        )?;
        tx.execute(
            "INSERT INTO human_decisions(id, thread_id, body) VALUES(?1, ?2, ?3)",
            params![
                format!("decision:{foreign_tid}:Ignore foreign"),
                foreign_tid,
                json!({
                    "id": format!("decision:{foreign_tid}:Ignore foreign"),
                    "kind": "decision",
                    "title": "Ignore foreign",
                    "url": format!("thread:{foreign_tid}"),
                    "threadId": foreign_tid,
                    "threadTitle": "Foreign",
                    "since": "2026-12-10T00:00:00Z",
                })
                .to_string(),
            ],
        )?;
        tx.commit()?;
    }

    store.declare_needs(
        &active_owner,
        None,
        &[declaration(
            &format!("thread:{active_owner}"),
            "Approve deploy window",
        )],
    )?;
    store.declare_needs(
        &retired_owner,
        None,
        &[declaration(
            &format!("thread:{retired_owner}"),
            "Confirm archive retention",
        )],
    )?;

    assert!(
        store.threads().is_err(),
        "the undecodable row fails any read of every thread"
    );
    let listed = store.listed_needs(None)?;
    assert_eq!(listed.len(), 2);
    let by_thread: std::collections::HashMap<&str, &NeedsHuman> = listed
        .iter()
        .map(|need| (need.thread_id.as_str(), need))
        .collect();
    let active_need = by_thread
        .get(active_owner.as_str())
        .context("missing active thread need")?;
    assert_eq!(active_need.title, "Approve deploy window");
    assert!(!active_need.retired);
    let retired_need = by_thread
        .get(retired_owner.as_str())
        .context("missing retired thread need")?;
    assert_eq!(retired_need.title, "Confirm archive retention");
    assert!(retired_need.retired);
    Ok(())
}

#[test]
fn unchanged_decision_pr_polls_produce_zero_log_writes_and_preserve_freshness() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut value = pr(701);
    let url = value["url"].as_str().unwrap().to_owned();

    // Create an open PR approval, an open decision linked to the same PR,
    // and a historical resolved card for the same PR.
    store.declare_needs(
        &owner,
        Some("n-open"),
        &[
            approval(&url, "Merge PR 701"),
            declaration(&url, "Confirm rollout of PR 701"),
            declaration(&url, "Old resolved note"),
        ],
    )?;
    let old_id = store
        .needs_human(None)?
        .into_iter()
        .find(|n| n.title == "Old resolved note")
        .context("old card")?
        .id;
    store.resolve_need_id(&old_id, "resolved_by_thread")?;

    let decision_logs = |store: &Store| -> Result<i64> {
        Ok(store.conn.query_row(
            "SELECT COUNT(*) FROM log WHERE tbl='human_decisions'",
            [],
            |row| row.get(0),
        )?)
    };
    let pr_logs = |store: &Store| -> Result<i64> {
        Ok(store
            .conn
            .query_row("SELECT COUNT(*) FROM log WHERE tbl='prs'", [], |row| {
                row.get(0)
            })?)
    };

    // First observation writes each matching row once (1 update per row, not 2).
    let before_first = decision_logs(&store)?;
    store.observe_needs_pr(&value)?;
    assert_eq!(
        decision_logs(&store)? - before_first,
        3,
        "initial observation should write each matching row once"
    );

    // Repeated unchanged observations must write zero `human_decisions` log rows
    // (neither open nor resolved rows).
    let before_noop = decision_logs(&store)?;
    value["lastCheckedAt"] = json!("2099-01-01T00:00:00Z");
    for _ in 0..3 {
        store.observe_needs_pr(&value)?;
    }
    assert_eq!(
        decision_logs(&store)?,
        before_noop,
        "unchanged PR observations must produce zero human_decisions log writes"
    );

    // Age persisted timestamps past OBSERVATION_LIFETIME (10m): claiming and
    // re-observing the unchanged PR must produce zero log writes while keeping
    // poll cadence and `readyToMerge` freshness accurate in memory.
    let stale_ts = (chrono::Utc::now() - chrono::TimeDelta::minutes(15)).to_rfc3339();
    store.conn.execute(
        "UPDATE human_decisions SET body=json_set(body,'$.lastCheckedAt',?1,'$.pr.lastCheckedAt',?1) WHERE json_extract(body,'$.resolved') IS NOT 1",
        [&stale_ts],
    )?;
    let before_claim = decision_logs(&store)?;
    assert_eq!(
        store.claim_decision_prs_to_refresh()?,
        vec![(url.clone(), owner.clone())]
    );
    assert_eq!(
        decision_logs(&store)?,
        before_claim,
        "claiming due decision PRs must not write to human_decisions/log"
    );
    assert!(
        store.decision_prs_to_refresh()?.is_empty(),
        "in-memory claim must hold poll cadence until REFRESH_INTERVAL elapses"
    );
    store.observe_needs_pr(&value)?;
    assert_eq!(
        decision_logs(&store)?,
        before_claim,
        "no-op re-observation after aging must still produce zero log writes"
    );
    let listed = store.needs_human(None)?;
    let card = listed
        .iter()
        .find(|n| n.kind == NeedKind::PrApproval)
        .context("approval card")?;
    assert_eq!(card.action.as_deref(), Some("merge"));
    assert_eq!(
        card.pr.as_ref().unwrap()["readyToMerge"],
        json!(true),
        "in-memory observation freshness keeps an unchanged ready PR mergeable past OBSERVATION_LIFETIME"
    );

    // Simulating a daemon restart clears in-memory poll timestamps, so the stale
    // DB row becomes due immediately on startup.
    crate::needs_human::clear_poll_cache_for_host(&store.host);
    assert_eq!(
        store.decision_prs_to_refresh()?,
        vec![(url.clone(), owner.clone())]
    );

    // A semantic change persists and replicates immediately.
    let before_change = decision_logs(&store)?;
    value["checks"] = json!("failed");
    store.observe_needs_pr(&value)?;
    assert_eq!(
        decision_logs(&store)? - before_change,
        2,
        "semantic PR change updates the 2 unresolved rows and leaves the resolved row untouched"
    );
    let failed_card = store
        .needs_human(None)?
        .into_iter()
        .find(|n| n.kind == NeedKind::PrApproval)
        .context("failed card")?;
    assert_eq!(failed_card.action.as_deref(), Some("checks failed"));

    // Repeated identical poll errors must write once and produce zero log rows thereafter.
    store.save_pr(&owner, value.clone())?;
    let before_err_dec = decision_logs(&store)?;
    let before_err_pr = pr_logs(&store)?;
    store.record_decision_pr_error(&url, "gh: rate limited")?;
    assert_eq!(decision_logs(&store)? - before_err_dec, 2);
    assert_eq!(pr_logs(&store)? - before_err_pr, 1);

    let after_first_dec = decision_logs(&store)?;
    let after_first_pr = pr_logs(&store)?;
    store.record_decision_pr_error(&url, "gh: rate limited")?;
    assert_eq!(
        decision_logs(&store)?,
        after_first_dec,
        "duplicate decision PR error must not rewrite human_decisions"
    );
    assert_eq!(
        pr_logs(&store)?,
        after_first_pr,
        "duplicate decision PR error must not rewrite prs"
    );
    Ok(())
}

#[tokio::test]
async fn workflow_record_pr_on_attached_pr_produces_zero_decision_log_writes_when_unchanged()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut raw = pr(702);
    let url = raw["url"].as_str().unwrap().to_owned();
    store.save_pr(&owner, raw.clone())?;
    store.declare_needs(
        &owner,
        Some("n-attached"),
        &[approval(&url, "Merge PR 702")],
    )?;

    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let (events, _) = tokio::sync::watch::channel(Value::Null);
    let core = Core::new(
        Arc::new(state),
        Arc::new(DisplayedNeeds(events)),
        Arc::new(NoopPlatform),
    );
    let decision_logs = || -> Result<i64> {
        Ok(core.state.store.lock().conn.query_row(
            "SELECT COUNT(*) FROM log WHERE tbl='human_decisions'",
            [],
            |row| row.get(0),
        )?)
    };

    // First `workflow::record_pr` runs `observe_needs_pr(raw)` followed by
    // `refresh_pr -> save_pr -> observe_needs_pr(enriched)`: normalizing away
    // attachment-only fields ensures only 1 `human_decisions` write happens.
    let before_first = decision_logs()?;
    crate::workflow::record_pr(&core, &owner, raw.clone())?;
    assert_eq!(
        decision_logs()? - before_first,
        1,
        "first workflow::record_pr must write human_decisions once, not twice"
    );

    // Subsequent unchanged `workflow::record_pr` polls must produce zero
    // `human_decisions` log rows across both raw and `save_pr`-enriched paths.
    let before_noop = decision_logs()?;
    for _ in 0..3 {
        crate::workflow::record_pr(&core, &owner, raw.clone())?;
    }
    assert_eq!(
        decision_logs()?,
        before_noop,
        "unchanged attached-PR refreshes through workflow::record_pr must write zero human_decisions log rows"
    );

    // A semantic change through `workflow::record_pr` still writes once (not twice).
    let before_change = decision_logs()?;
    raw["checks"] = json!("failed");
    crate::workflow::record_pr(&core, &owner, raw.clone())?;
    assert_eq!(
        decision_logs()? - before_change,
        1,
        "changed attached-PR refresh through workflow::record_pr must write human_decisions once"
    );

    // Even when `human_decisions.pr` is newer than a retired thread's attached
    // `prs` row, `listed_needs` still preserves `threadId` from the attachment.
    {
        let store = core.state.store.lock();
        store.conn.execute(
            "UPDATE prs SET body=json_set(body,'$.lastCheckedAt','2020-01-01T00:00:00Z') WHERE id=?1",
            [&url],
        )?;
        let listed = store.needs_human(None)?;
        let card = listed
            .iter()
            .find(|n| n.url == url)
            .context("attached PR card")?;
        assert_eq!(card.pr.as_ref().unwrap()["threadId"], json!(owner));
    }
    Ok(())
}

#[test]
fn peer_decision_timestamps_do_not_defeat_local_polling_cadence() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let local_thread = create(&mut store, root.path())?;
    let peer_thread = create(&mut store, root.path())?;

    let value = pr(703);
    let url = value["url"].as_str().unwrap().to_owned();
    store.declare_needs(
        &local_thread,
        Some("n-local"),
        &[approval(&url, "Merge PR 703")],
    )?;
    store.declare_needs(
        &peer_thread,
        Some("n-peer"),
        &[approval(&url, "Peer PR 703")],
    )?;
    // Mark `peer_thread` as a replica owned by another host.
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','remote-peer') WHERE id=?1",
        [&peer_thread],
    )?;

    // Initial observation populates both rows.
    store.observe_needs_pr(&value)?;

    // Age the local row past REFRESH_INTERVAL while giving the peer replica a
    // strictly newer timestamp, then also test a NULL peer timestamp.
    for (minutes_ago, peer_ts) in [(15, Some("2099-01-01T00:00:00Z")), (16, None)] {
        let stale_local =
            (chrono::Utc::now() - chrono::TimeDelta::minutes(minutes_ago)).to_rfc3339();
        store.conn.execute(
            "UPDATE human_decisions SET body=json_set(body,'$.lastCheckedAt',?1,'$.pr.lastCheckedAt',?1) WHERE thread_id=?2",
            params![&stale_local, &local_thread],
        )?;
        match peer_ts {
            Some(ts) => {
                store.conn.execute(
                    "UPDATE human_decisions SET body=json_set(body,'$.lastCheckedAt',?1) WHERE thread_id=?2",
                    params![ts, &peer_thread],
                )?;
            }
            None => {
                store.conn.execute(
                    "UPDATE human_decisions SET body=json_remove(body,'$.lastCheckedAt') WHERE thread_id=?1",
                    [&peer_thread],
                )?;
            }
        }

        // Local row is due once; after claiming and observing unchanged state,
        // the cached DB timestamp must match the local row so the PR is NOT
        // immediately due again on the next 10s tick.
        assert_eq!(
            store.claim_decision_prs_to_refresh()?,
            vec![(url.clone(), local_thread.clone())]
        );
        let before_logs: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM log WHERE tbl='human_decisions'",
            [],
            |row| row.get(0),
        )?;
        store.observe_needs_pr(&value)?;
        let after_logs: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM log WHERE tbl='human_decisions'",
            [],
            |row| row.get(0),
        )?;
        if peer_ts.is_some() {
            assert_eq!(
                after_logs, before_logs,
                "unchanged observation with newer peer timestamp must produce zero log writes"
            );
        }
        assert!(
            store.decision_prs_to_refresh()?.is_empty(),
            "differing peer timestamp ({peer_ts:?}) must not defeat local polling cadence"
        );
    }
    Ok(())
}

#[test]
fn resolved_decisions_and_listed_needs_use_indexed_plans_without_full_table_scans() -> Result<()> {
    const BRIEF: &str = "b1c2d3e4-5678-4abc-9def-0123456789ab";
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let lane = create(&mut store, root.path())?;
    let staff = create(&mut store, root.path())?;
    let legacy_thread = create(&mut store, root.path())?;

    // Check EXPLAIN QUERY PLAN for every hot query in `needs_human.rs`.
    let explain = |conn: &rusqlite::Connection,
                   sql: &str,
                   params: &[&dyn rusqlite::ToSql]|
     -> Result<String> {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let lines: Vec<String> = stmt
            .query_map(params, |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(lines.join("\n"))
    };
    let host = store.host.clone();
    let brief_like = format!("brief:{BRIEF}");

    assert!(
        explain(&store.conn, crate::needs_human::FAMILY_IDS_SQL, &[&lane])?
            .contains("USING INDEX threads_parent")
    );
    assert!(
        explain(
            &store.conn,
            crate::needs_human::LISTED_RESOLUTIONS_THREAD_SQL,
            &[&lane, &50_i64]
        )?
        .contains("USING INDEX human_decisions_resolved_thread")
    );
    assert!(
        explain(
            &store.conn,
            crate::needs_human::LISTED_RESOLUTIONS_ALL_SQL,
            &[&50_i64]
        )?
        .contains("USING INDEX human_decisions_resolved_at")
    );
    assert!(
        explain(
            &store.conn,
            crate::needs_human::RESOLVED_DECISIONS_THREAD_SQL,
            &[&lane]
        )?
        .contains("USING INDEX human_decisions_resolved_thread")
    );
    let brief_linked_plan = explain(
        &store.conn,
        crate::needs_human::RESOLVED_DECISIONS_BRIEF_LINKED_SQL,
        &[&BRIEF, &lane, &host],
    )?;
    assert!(
        brief_linked_plan.contains("USING INDEX sqlite_autoindex_brief_links_1 (brief_id=?)")
            && brief_linked_plan.contains("USING INDEX human_decisions_question"),
        "expected brief_links -> human_decisions_question plan, got: {brief_linked_plan}"
    );
    assert!(
        !brief_linked_plan.contains("SCAN human_decisions"),
        "brief_links query must not full-scan human_decisions: {brief_linked_plan}"
    );
    let legacy_plan = explain(
        &store.conn,
        crate::needs_human::RESOLVED_DECISIONS_BRIEF_LEGACY_SQL,
        &[&lane, &host, &brief_like],
    )?;
    assert!(
        legacy_plan.contains("USING INDEX human_decisions_resolved_legacy_no_question"),
        "expected partial index on legacy no-question cards, got: {legacy_plan}"
    );
    assert!(
        explain(
            &store.conn,
            crate::needs_human::RESOLVED_DECISIONS_HISTORICAL_ITEMS_SQL,
            &[&lane]
        )?
        .contains("USING INDEX items_questions")
    );
    let replaced_plan = explain(
        &store.conn,
        crate::needs_human::RESOLVED_DECISIONS_BRIEF_REPLACED_LINKS_SQL,
        &[&BRIEF, &lane, &host],
    )?;
    assert!(
        replaced_plan.contains("USING INDEX sqlite_autoindex_brief_links_1 (brief_id=?)"),
        "expected brief_links index seek, got: {replaced_plan}"
    );
    assert!(
        explain(
            &store.conn,
            "SELECT body FROM prs WHERE lower(json_extract(body,'$.url'))=?1 LIMIT 1",
            &[&"https://github.com/acme/repo/pull/1"]
        )?
        .contains("USING INDEX prs_lower_url")
    );
    assert!(
        explain(
            &store.conn,
            crate::needs_human::BRIEF_LINKS_BACKFILL_CANDIDATES_SQL,
            &[]
        )?
        .contains("USING INDEX human_decisions_brief_ref")
    );

    // 1) Pre-`brief_links` card (including one referencing the brief only in `declaration.context`):
    //    clearing `brief_links` and reopening `Store::open` must repair it without
    //    touching any maintenance marker.
    store.declare_needs(
        &staff,
        Some("s-1"),
        &[DeclaredNeed {
            context: Some(format!("Details in brief:{BRIEF}")),
            ..declaration(&format!("thread:{lane}"), "Pre-upgrade card")
        }],
    )?;
    let need = store.needs_human(Some(&staff))?.remove(0);
    store.resolve_need_id(&need.id, "answered")?;
    // Move the brief mention strictly into `declaration.context` and wipe `brief_links`.
    store.conn.execute(
        "UPDATE human_decisions SET body=json_set(body,'$.context','Summary only') WHERE id=?1",
        [&need.id],
    )?;
    store.conn.execute("DELETE FROM brief_links", [])?;

    // 2) Legacy card with `questionId: null` naming `brief:<BRIEF>` directly.
    store.conn.execute(
        "INSERT INTO human_decisions(id, thread_id, body) VALUES(?1, ?2, ?3)",
        params![
            format!("decision:{legacy_thread}:Legacy no-question"),
            &legacy_thread,
            json!({
                "id": format!("decision:{legacy_thread}:Legacy no-question"),
                "kind": "decision",
                "declaredKind": "decision",
                "title": "Legacy no-question",
                "url": format!("thread:{lane}"),
                "context": format!("Legacy ref brief:{BRIEF}"),
                "threadId": legacy_thread,
                "since": "2026-12-01T00:00:00Z",
                "resolved": true,
                "resolvedAt": "2026-12-02T00:00:00Z",
                "resolution": "answered",
            })
            .to_string(),
        ],
    )?;
    drop(store);

    let store = Store::open(root.path())?;
    // Insert undecodable unrelated thread row to verify `listed_needs(Some(&lane))` uses `FAMILY_IDS_SQL`.
    store.conn.execute(
        "INSERT INTO threads(id, body) VALUES('undecodable-family-check', '{}')",
        [],
    )?;
    assert!(store.threads().is_err());
    let _ = store.listed_needs(Some(&lane))?;
    store.conn.execute(
        "DELETE FROM threads WHERE id='undecodable-family-check'",
        [],
    )?;

    let resolved = store.resolved_decisions(&lane, Some(BRIEF))?;
    let titles: Vec<&str> = resolved
        .iter()
        .filter_map(|entry| entry["title"].as_str())
        .collect();
    assert!(
        titles.contains(&"Pre-upgrade card"),
        "brief_links repair on open must recover pre-upgrade cards: {titles:?}"
    );
    assert!(
        titles.contains(&"Legacy no-question"),
        "legacy cards without questionId must still be found via partial index: {titles:?}"
    );

    // 3) Upgrade -> rollback archive restore (inserting a question-backed resolved
    //    decision into `human_decisions` with NO `brief_links` row, leaving all
    //    maintenance rows untouched) -> upgrade again: `Store::open` must repair
    //    the missing `brief_links` row so cross-thread `resolved_decisions` sees it.
    let rollback_thread = "rollback-0000-0000-4000-8000-000000000001";
    let rollback_template: String =
        store
            .conn
            .query_row("SELECT body FROM threads WHERE id=?1", [&staff], |row| {
                row.get(0)
            })?;
    store.conn.execute(
        "INSERT INTO threads(id, body) VALUES(?1, json_set(?2, '$.id', ?1, '$.title', 'Rollback'))",
        params![rollback_thread, &rollback_template],
    )?;
    store.conn.execute(
        "INSERT INTO human_decisions(id, thread_id, body) VALUES(?1, ?2, ?3)",
        params![
            format!("decision:{rollback_thread}:Rollback restored card"),
            rollback_thread,
            json!({
                "id": format!("decision:{rollback_thread}:Rollback restored card"),
                "kind": "decision",
                "declaredKind": "decision",
                "title": "Rollback restored card",
                "url": format!("thread:{lane}"),
                "context": format!("Restored during rollback: brief:{BRIEF}"),
                "threadId": rollback_thread,
                "questionId": "rollback-q-1",
                "since": "2026-12-03T00:00:00Z",
                "resolved": true,
                "resolvedAt": "2026-12-04T00:00:00Z",
                "resolution": "answered",
            })
            .to_string(),
        ],
    )?;
    drop(store);

    let upgraded_again = Store::open(root.path())?;
    let after_reupgrade = upgraded_again.resolved_decisions(&lane, Some(BRIEF))?;
    let titles_after: Vec<&str> = after_reupgrade
        .iter()
        .filter_map(|entry| entry["title"].as_str())
        .collect();
    assert!(
        titles_after.contains(&"Rollback restored card"),
        "re-upgrading after a rollback archive restore must repair brief_links: {titles_after:?}"
    );
    Ok(())
}
