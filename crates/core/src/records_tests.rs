use std::{path::Path, time::Instant};

use anyhow::{Result, bail};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    model::{Delegation, Placement, Setup, SetupState, Workspace},
    needs_human::{DeclaredKind, DeclaredNeed, NeedKind, NeedsHuman},
    records::{Archived, TRANSCRIPT_ITEMS, atomic_write, publish, required, write_archive},
    store::{Store, rows},
};

fn workspace(cwd: &Path) -> Workspace {
    Workspace {
        cwd: cwd.to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn create(store: &mut Store, cwd: &Path) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(&id, "Test", workspace(cwd))?;
    Ok(id)
}

fn manifest(store: &Store, id: &str) -> Result<Value> {
    Ok(serde_json::from_str(&fs_err::read_to_string(
        store.archive_dir(id).join("manifest.json"),
    )?)?)
}

pub(crate) fn exchange(store: &mut Store, id: &str, n: u32) -> Result<()> {
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":format!("reply-{n}"),"threadId":id,"kind":"assistant","text":format!("Reply {n}"),"state":"complete"}}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":{"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("Reply {n}")}]}}))?;
    Ok(())
}

#[test]
fn archive_carries_the_scratchpad_and_restores_it() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let fresh = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    store.set_scratchpad(&id, "## Open loops\n\n- PR #7 awaiting review", 0)?;
    store.archive_thread(&id)?;
    let manifest = manifest(&store, &id)?;
    assert_eq!(
        manifest["details"]["thread"]["scratchpad"],
        "## Open loops\n\n- PR #7 awaiting review"
    );
    assert_eq!(manifest["details"]["thread"]["scratchpadRevision"], 1);
    let record = fs_err::read_to_string(store.archive_dir(&id).join("record.md"))?;
    assert!(
        record.contains("## Scratchpad\n\n## Open loops"),
        "{record}"
    );
    let mut restored = Store::open(fresh.path())?;
    restored.restore_archive(&store.archive_dir(&id))?;
    let thread = restored.thread(&id)?;
    assert_eq!(
        thread.scratchpad,
        "## Open loops\n\n- PR #7 awaiting review"
    );
    assert_eq!(thread.scratchpad_revision, 1);
    assert!(restored.set_scratchpad(&id, "next", 0).is_err());
    assert_eq!(
        restored.set_scratchpad(&id, "next", 1)?.scratchpad_revision,
        2
    );
    Ok(())
}

fn archive_needs_fixture(store: &mut Store, id: &str, first_pr: u64) -> Result<Vec<NeedsHuman>> {
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"item","threadId":id,"item":{
        "id":"approval","threadId":id,"kind":"approval","state":"pending","text":"Approve operation"
    }}))?;
    let approval = store.needs_human(Some(id))?.remove(0);
    assert_eq!(approval.kind, NeedKind::Approval);
    store.set_need_dismissed(id, &approval.id, Some(&approval.version), true)?;
    assert!(store.needs_human(Some(id))?[0].dismissed);
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert!(store.needs_human(Some(id))?.is_empty());
    store.declare_needs(
        id,
        Some("notification"),
        &[DeclaredNeed {
            kind: DeclaredKind::Decision,
            url: format!("thread:{id}"),
            title: "Choose an approach".into(),
            question: Some("Which approach should I use?".into()),
            blocked_on: Some("Choose an approach".into()),
            context: Some("Two approaches fit; they trade speed for safety.".into()),
            recommendation: None,
            recommendations: Vec::new(),
            priority: None,
            options: Vec::new(),
            multiple: false,
            body: None,
            due: None,
            memory: None,
            questions: Vec::new(),
        }],
    )?;
    store.event(&json!({"kind":"item","threadId":id,"item":{
        "id":"question","threadId":id,"kind":"question","state":"pending","text":"Choose an approach"
    }}))?;
    for (offset, kind) in [NeedKind::PrApproval, NeedKind::PrFailed]
        .into_iter()
        .enumerate()
    {
        let url = format!(
            "https://github.com/river-pilot/repo/pull/{}",
            first_pr + offset as u64
        );
        store.save_pr(
            id,
            json!({
                "id":url,"url":url,"state":"OPEN","headRefOid":"head-1",
                "checks":if kind == NeedKind::PrFailed { "failed" } else { "passed" },
                "mergeable":"MERGEABLE","reviewDecision":"APPROVED","mergeStateStatus":"CLEAN","unresolvedReviews":0
            }),
        )?;
    }
    let url = format!("https://github.com/river-pilot/repo/pull/{first_pr}");
    let merge: DeclaredNeed =
        serde_json::from_value(json!({"kind":"pr_approval","url":url,"title":"Merge it"}))?;
    store.declare_needs(id, Some("approve"), &[merge])?;
    let mut needs = store.needs_human(Some(id))?;
    needs.push(approval);
    Ok(needs)
}

#[test]
fn archive_roundtrip_preserves_owned_versioned_need_dismissals() -> Result<()> {
    let data = tempfile::tempdir()?;
    let fresh = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = create(&mut store, data.path())?;
    let other = create(&mut store, data.path())?;
    let original = archive_needs_fixture(&mut store, &owner, 1)?;
    archive_needs_fixture(&mut store, &other, 10)?;
    assert_eq!(original.len(), 4);
    let fingerprint = store.archive_fingerprint(&owner)?;
    for need in store.needs_human(Some(&other))? {
        store.set_need_dismissed(&other, &need.id, Some(&need.version), true)?;
    }
    assert_eq!(store.archive_fingerprint(&owner)?, fingerprint);
    store.archive_changed()?;
    for need in original
        .iter()
        .filter(|need| need.kind != NeedKind::Approval)
    {
        store.set_need_dismissed(&owner, &need.id, Some(&need.version), true)?;
    }
    assert_ne!(store.archive_fingerprint(&owner)?, fingerprint);
    assert_eq!(store.archive_changed()?, vec![owner.clone()]);
    assert!(store.archive_changed()?.is_empty());
    let archived = manifest(&store, &owner)?;
    assert_eq!(archived["dismissedNeeds"].as_array().unwrap().len(), 4);

    let mut restored = Store::open(fresh.path())?;
    restored.restore_archive(&store.archive_dir(&owner))?;
    let needs = restored.needs_human(None)?;
    assert_eq!(needs.len(), 3, "resolved approvals stay out of Needs you");
    for need in &needs {
        assert_eq!(need.thread_id, owner);
        assert!(need.dismissed, "{need:?}");
        let before = original.iter().find(|before| before.id == need.id).unwrap();
        assert_eq!(need.kind, before.kind);
        assert_eq!(need.version, before.version);
    }
    restored.archive_thread(&owner)?;
    assert_eq!(
        manifest(&restored, &owner)?["dismissedNeeds"],
        archived["dismissedNeeds"]
    );
    let count: i64 =
        restored
            .conn
            .query_row("SELECT count(*) FROM dismissed_needs", [], |row| row.get(0))?;
    assert_eq!(count, 4, "unrelated thread dismissals must not be imported");
    for need in &needs {
        restored.set_need_dismissed(&owner, &need.id, Some(&need.version), false)?;
    }
    assert!(
        restored
            .needs_human(None)?
            .iter()
            .all(|need| !need.dismissed)
    );
    assert_eq!(restored.archive_changed()?, vec![owner.clone()]);
    assert_eq!(
        manifest(&restored, &owner)?["dismissedNeeds"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let ready = needs
        .iter()
        .find(|need| need.kind == NeedKind::PrApproval)
        .unwrap();
    restored.set_need_dismissed(&owner, &ready.id, Some(&ready.version), true)?;
    let mut pr = restored.details(&owner)?["prs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pr| pr["url"] == ready.url)
        .unwrap()
        .clone();
    pr["headRefOid"] = json!("head-2");
    restored.save_pr(&owner, pr)?;
    let changed = restored
        .needs_human(None)?
        .into_iter()
        .find(|need| need.id == ready.id)
        .unwrap();
    assert!(
        changed.dismissed,
        "a declared item stays dismissed when its PR changes"
    );
    Ok(())
}

#[test]
fn archive_fingerprint_reads_dismissals_without_reading_the_transcript() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = create(&mut store, data.path())?;
    let other = create(&mut store, data.path())?;
    archive_needs_fixture(&mut store, &owner, 1)?;
    archive_needs_fixture(&mut store, &other, 10)?;
    for thread in [&owner, &other] {
        for need in store.needs_human(Some(thread))? {
            store.set_need_dismissed(thread, &need.id, Some(&need.version), true)?;
        }
    }
    let gone = format!("item:{owner}:gone");
    store.conn.execute(
        "INSERT INTO dismissed_needs VALUES('question',?1,'gone')",
        [&gone],
    )?;
    let ids = |store: &Store, thread: &str| -> Result<Vec<String>> {
        Ok(store
            .archived_need_dismissals(thread)?
            .iter()
            .map(|dismissal| format!("{}:{}", dismissal["kind"], dismissal["id"]))
            .collect())
    };
    let owned = ids(&store, &owner)?;
    assert_eq!(owned.len(), 4, "{owned:?}");
    for (kind, id) in [
        ("approval", format!("item:{owner}:approval")),
        ("question", format!("item:{owner}:question")),
    ] {
        assert!(owned.contains(&format!("\"{kind}\":\"{id}\"")), "{owned:?}");
    }
    assert!(
        !owned
            .iter()
            .any(|id| id.contains(&other) || id.contains(&gone))
    );

    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
        INSERT INTO items SELECT ?1,'bulk-'||x,json_object('id','bulk-'||x,'kind','assistant','text',?2),1000+x FROM n",
        rusqlite::params![owner, "x".repeat(1024)],
    )?;
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = steps.clone();
    store.conn.progress_handler(
        100,
        Some(move || {
            counted.fetch_add(100, std::sync::atomic::Ordering::Relaxed);
            false
        }),
    )?;
    let fingerprinted = store.archive_fingerprint(&owner);
    store.conn.progress_handler(0, None::<fn() -> bool>)?;
    fingerprinted?;
    let steps = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        steps < 20_000,
        "the fingerprint ran {steps} VM steps over 20,000 transcript items"
    );
    assert_eq!(ids(&store, &owner)?, owned);
    Ok(())
}

#[test]
fn archive_sweep_skips_threads_whose_only_change_is_their_position() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let warp = store.create_warp("Alpha")?;
    let mut retired = Vec::new();
    for _ in 0..3 {
        let id = create(&mut store, data.path())?;
        store.patch(json!({"id":id,"placement":"retired"}))?;
        retired.push(id);
    }
    store.assign_warp(&retired[0], Some(&warp.id))?;
    store.archive_changed()?;
    assert!(store.archive_changed()?.is_empty());

    let positions = |store: &Store| -> Result<Vec<(String, i64)>> {
        Ok(store
            .threads()?
            .into_iter()
            .map(|thread| (thread.id, thread.position))
            .collect())
    };
    let before = positions(&store)?;
    let joining = create(&mut store, data.path())?;
    store.assign_warp(&joining, Some(&warp.id))?;
    store.patch(json!({"id":joining,"placement":"retired"}))?;
    assert!(store.arrange(Placement::Retired)?.is_empty());
    let after = positions(&store)?;
    assert!(
        before.iter().all(|position| after.contains(position)),
        "retiring a warp member moves no other retired thread: {before:?} -> {after:?}"
    );
    let last = before.iter().map(|(_, position)| *position).max();
    assert!(store.thread(&joining)?.position > last.unwrap_or(-1));
    assert_eq!(store.archive_changed()?, vec![joining.clone()]);

    let shifted = store.reorder(&joining, 0, Some(&warp.id))?;
    assert_eq!(
        shifted
            .iter()
            .map(|thread| thread.id.as_str())
            .collect::<Vec<_>>(),
        [joining.as_str()],
        "moving a thread to the top moves only it"
    );
    assert!(store.archive_changed()?.is_empty());
    Ok(())
}

#[test]
fn archive_rejects_unowned_dismissals_and_accepts_schema4_without_them() -> Result<()> {
    let data = tempfile::tempdir()?;
    let fresh = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = create(&mut store, data.path())?;
    let other = create(&mut store, data.path())?;
    archive_needs_fixture(&mut store, &other, 1)?;
    for need in store.needs_human(Some(&other))? {
        store.set_need_dismissed(&other, &need.id, Some(&need.version), true)?;
    }
    store.archive_thread(&owner)?;
    store.archive_thread(&other)?;
    let mut archived = manifest(&store, &owner)?;
    let path = store.archive_dir(&owner).join("manifest.json");
    let mut restored = Store::open(fresh.path())?;
    restored.restore_archive(&store.archive_dir(&other))?;
    for dismissal in manifest(&store, &other)?["dismissedNeeds"]
        .as_array()
        .unwrap()
    {
        archived["dismissedNeeds"] = json!([dismissal]);
        atomic_write(&path, &archived.to_string())?;
        let error = restored.restore_archive(&path).unwrap_err();
        assert!(
            error.to_string().contains("does not belong to thread"),
            "{error:#}"
        );
        assert!(restored.thread(&owner).is_err(), "restore must roll back");
    }
    archived.as_object_mut().unwrap().remove("dismissedNeeds");
    atomic_write(&path, &archived.to_string())?;
    restored.restore_archive(&path)?;
    assert!(restored.needs_human(Some(&owner))?.is_empty());
    assert!(
        restored
            .needs_human(Some(&other))?
            .iter()
            .all(|need| need.dismissed)
    );
    Ok(())
}

#[test]
fn restored_preparing_setup_becomes_a_rebindable_failure() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let fresh = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    store.set_setup(
        &id,
        Some(Setup {
            state: SetupState::Preparing,
            detail: "Creating worktree".into(),
            reason: None,
        }),
    )?;
    store.archive_thread(&id)?;
    let mut restored = Store::open(fresh.path())?;
    restored.restore_archive(&store.archive_dir(&id))?;
    let thread = restored.thread(&id)?;
    assert_eq!(
        thread.setup.map(|setup| setup.state),
        Some(SetupState::Failed)
    );
    let bound = restored.bind(&id, workspace(workspace_dir.path()))?;
    assert!(bound.setup.is_none());
    Ok(())
}

#[test]
fn pr_refresh_only_updates_currently_owned_attachments() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = create(&mut store, data.path())?;
    let reader = create(&mut store, data.path())?;
    let url = "https://github.com/river-pilot/repo/pull/42";
    let pr = json!({"id":url,"url":url,"title":"Fix","state":"OPEN"});
    assert!(!store.refresh_pr(&reader, pr.clone())?);
    assert!(store.pr_index()?["prs"].as_array().unwrap().is_empty());
    store.save_pr(&owner, pr.clone())?;
    let mut updated = pr.clone();
    updated["title"] = json!("Reviewed fix");
    assert!(!store.refresh_pr(&reader, updated.clone())?);
    store.pr_error(&reader, url, "Stale reader")?;
    assert_eq!(store.details(&owner)?["prs"][0]["title"], "Fix");
    assert!(store.details(&owner)?["prs"][0]["error"].is_null());
    assert!(store.refresh_pr(&owner, updated)?);
    assert_eq!(store.details(&owner)?["prs"][0]["title"], "Reviewed fix");
    assert!(store.detach_pr(&owner, url)?);
    assert!(!store.refresh_pr(&owner, pr.clone())?);
    store.pr_error(&owner, url, "Refresh finished after detach")?;
    assert!(store.pr_index()?["prs"].as_array().unwrap().is_empty());
    store.save_pr(&reader, pr.clone())?;
    assert!(!store.refresh_pr(&owner, pr)?);
    store.pr_error(&owner, url, "Former owner")?;
    assert!(store.details(&reader)?["prs"][0]["error"].is_null());
    Ok(())
}

fn lineage(store: &mut Store, cwd: &Path) -> Result<(String, String, String)> {
    let root = create(store, cwd)?;
    let child = create(store, cwd)?;
    let grandchild = create(store, cwd)?;
    let warp = store.create_warp("Lineage")?;
    for id in [&root, &child, &grandchild] {
        store.assign_warp(id, Some(&warp.id))?;
    }
    store.delegate(&child, &root)?;
    store.delegate(&grandchild, &child)?;
    Ok((root, child, grandchild))
}

#[test]
fn prs_attached_by_delegated_threads_belong_to_the_top_level_ancestor() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let (root, child, grandchild) = lineage(&mut store, data.path())?;
    store.patch(json!({"id": grandchild, "title": "Deep worker"}))?;
    let url = "https://github.com/river-pilot/repo/pull/42";
    let saved = store.save_pr(&grandchild, json!({"id":url,"url":url,"state":"OPEN"}))?;
    assert_eq!(saved["threadId"], root);
    assert_eq!(saved["via"], grandchild);
    assert_eq!(store.details(&root)?["prs"], json!([saved]));
    assert!(store.details(&child)?["prs"].as_array().unwrap().is_empty());
    assert!(
        store.details(&grandchild)?["prs"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let journal = store.details(&root)?["journal"].clone();
    assert!(
        journal
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["text"] == format!("Attached {url} via Deep worker")),
        "{journal}"
    );
    for caller in [&root, &child, &grandchild] {
        assert_eq!(store.attached_pr(caller)?.as_deref(), Some(url));
    }

    let mut refreshed = json!({"id":url,"url":url,"state":"OPEN","title":"Refreshed"});
    assert!(store.refresh_pr(&child, refreshed.clone())?);
    assert_eq!(store.details(&root)?["prs"][0]["title"], "Refreshed");
    assert_eq!(store.details(&root)?["prs"][0]["via"], grandchild);
    refreshed["title"] = json!("Root refresh");
    assert!(store.refresh_pr(&root, refreshed)?);
    assert_eq!(store.details(&root)?["prs"][0]["via"], grandchild);

    for (id, parent) in [(&grandchild, &child), (&child, &root)] {
        let mut thread = store.thread(id)?;
        thread.delegation = Some(Delegation::ResultReady);
        store.save_thread(&thread)?;
        assert_eq!(
            store.finish_delegation(id, Some(parent))?.placement,
            Placement::Retired
        );
    }
    assert_eq!(store.details(&root)?["prs"][0]["url"], url);
    assert_eq!(store.attached_pr(&grandchild)?.as_deref(), Some(url));

    let sibling = create(&mut store, data.path())?;
    let other = "https://github.com/river-pilot/repo/pull/43";
    store.save_pr(&sibling, json!({"id":other,"url":other,"state":"OPEN"}))?;
    assert!(
        store
            .save_pr(&child, json!({"id":other,"url":other,"state":"OPEN"}))
            .is_err()
    );
    assert!(store.detach_pr(&sibling, url).is_err());
    assert!(store.detach_pr(&grandchild, url)?);
    assert!(store.details(&root)?["prs"].as_array().unwrap().is_empty());
    assert_eq!(store.attached_pr(&root)?, None);
    store.save_pr(&child, json!({"id":url,"url":url,"state":"OPEN"}))?;
    assert!(store.detach_pr(&root, url)?);
    assert!(store.details(&root)?["prs"].as_array().unwrap().is_empty());
    Ok(())
}

#[test]
fn attached_pr_prefers_the_callers_own_pr_over_its_siblings() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let (root, child, grandchild) = lineage(&mut store, data.path())?;
    let first = "https://github.com/river-pilot/repo/pull/41";
    let second = "https://github.com/river-pilot/repo/pull/42";
    store.save_pr(&child, json!({"id":first,"url":first,"state":"OPEN"}))?;
    store.save_pr(
        &grandchild,
        json!({"id":second,"url":second,"state":"OPEN"}),
    )?;
    assert_eq!(store.attached_pr(&child)?.as_deref(), Some(first));
    assert_eq!(store.attached_pr(&grandchild)?.as_deref(), Some(second));
    assert_eq!(store.attached_pr(&root)?.as_deref(), Some(second));
    Ok(())
}

#[test]
fn opening_the_store_reowns_delegated_prs_once() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let (root, child, grandchild) = lineage(&mut store, data.path())?;
    let deep = "https://github.com/river-pilot/repo/pull/42";
    let shallow = "https://github.com/river-pilot/repo/pull/43";
    let own = "https://github.com/river-pilot/repo/pull/44";
    for (thread, url) in [(&grandchild, deep), (&child, shallow), (&root, own)] {
        let body = json!({"id":url,"url":url,"state":"OPEN","threadId":thread});
        store.conn.execute(
            "INSERT INTO prs VALUES(?1,?2,?3)",
            rusqlite::params![url, thread, body.to_string()],
        )?;
    }
    drop(store);
    let mut store = Store::open(data.path())?;
    assert_eq!(store.migrate_pr_owners()?, 0);
    let prs = store.details(&root)?["prs"].clone();
    let find = |url: &str| {
        prs.as_array()
            .unwrap()
            .iter()
            .find(|pr| pr["url"] == url)
            .cloned()
            .unwrap()
    };
    assert_eq!(find(deep)["via"], grandchild);
    assert_eq!(find(shallow)["via"], child);
    assert_eq!(find(deep)["threadId"], root);
    assert!(find(own).get("via").is_none());
    assert!(store.details(&child)?["prs"].as_array().unwrap().is_empty());
    assert!(
        store.details(&grandchild)?["prs"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    Ok(())
}

#[test]
fn pr_detach_is_owner_scoped_repeatable_and_audited() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = create(&mut store, data.path())?;
    let other = create(&mut store, data.path())?;
    let url = "https://github.com/river-pilot/repo/pull/42";
    let retained = "https://github.com/river-pilot/repo/pull/43";
    for url in [url, retained] {
        store.save_pr(&owner, json!({"id":url,"url":url,"state":"OPEN"}))?;
    }
    assert!(store.detach_pr(&other, url).is_err());
    assert_eq!(store.details(&owner)?["prs"].as_array().unwrap().len(), 2);
    assert!(store.detach_pr(&owner, url)?);
    assert!(!store.detach_pr(&owner, url)?);
    let details = store.details(&owner)?;
    assert_eq!(details["prs"].as_array().unwrap().len(), 1);
    assert_eq!(details["prs"][0]["url"], retained);
    let journal = details["journal"].as_array().unwrap();
    let detached: Vec<_> = journal
        .iter()
        .filter(|entry| entry["data"]["action"] == "detach")
        .collect();
    assert_eq!(detached.len(), 1);
    assert_eq!(detached[0]["data"]["url"], url);
    assert_eq!(
        journal.iter().filter(|entry| entry["kind"] == "pr").count(),
        3
    );
    store.archive_thread(&owner)?;
    assert_eq!(manifest(&store, &owner)?["details"]["prs"], details["prs"]);
    Ok(())
}

#[test]
fn archive_sweep_sees_equal_length_pr_changes_and_warp_edits() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    let warp = store.create_warp("Alpha")?;
    store.assign_warp(&id, Some(&warp.id))?;
    let url = "https://github.com/river-pilot/repo/pull/7";
    let pr = |head: &str, updated: &str| json!({"id":url,"url":url,"headRefOid":head,"updatedAt":updated,"state":"OPEN"});
    store.save_pr(&id, pr("aaaaaaaa", "2026-09-30T10:00:00Z"))?;
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    store.save_pr(&id, pr("aaaaaaaa", "2026-09-30T10:00:00Z"))?;
    assert!(
        store.archive_changed()?.is_empty(),
        "a poll that changes nothing is not a change"
    );
    store.save_pr(&id, pr("bbbbbbbb", "2026-09-30T11:00:00Z"))?;
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    let prs = &manifest(&store, &id)?["details"]["prs"];
    assert_eq!(prs[0]["headRefOid"], "bbbbbbbb");
    assert_eq!(prs[0]["updatedAt"], "2026-09-30T11:00:00Z");
    store.update_warp(&warp.id, Some("Omega"), None)?;
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    assert_eq!(manifest(&store, &id)?["warp"]["name"], "Omega");
    store.update_warp(&warp.id, None, Some(warp.color + 1))?;
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    assert_eq!(manifest(&store, &id)?["warp"]["color"], warp.color + 1);
    assert!(store.archive_changed()?.is_empty());
    Ok(())
}

#[test]
fn archive_sweep_after_a_restart_rewrites_only_changed_threads() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let idle = create(&mut store, data.path())?;
    let changed = create(&mut store, data.path())?;
    exchange(&mut store, &idle, 1)?;
    exchange(&mut store, &changed, 1)?;
    store.archive_changed()?;
    drop(store);

    let mut store = Store::open(data.path())?;
    assert!(store.archived.is_empty());
    exchange(&mut store, &changed, 2)?;
    let written = std::cell::RefCell::new(Vec::new());
    let archived = store.archive_changed_with(|path, content| {
        written.borrow_mut().push(path.to_owned());
        publish(path, content)
    })?;
    assert_eq!(archived, vec![changed.clone()]);
    let idle_dir = store.archive_dir(&idle);
    assert!(
        !written
            .borrow()
            .iter()
            .any(|path| path.starts_with(&idle_dir)),
        "an unchanged archive is not rewritten after a restart"
    );
    assert_eq!(
        manifest(&store, &changed)?["transcript"][1]["text"],
        "Reply 2"
    );
    assert!(store.archive_changed()?.is_empty());
    store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.text','Edited without an event') WHERE thread_id=?1",
        [&idle],
    )?;
    drop(store);

    let mut store = Store::open(data.path())?;
    assert_eq!(
        store.archive_changed()?,
        vec![idle.clone()],
        "a transcript change no event recorded is archived after a restart"
    );
    assert_eq!(
        manifest(&store, &idle)?["transcript"][0]["text"],
        "Edited without an event"
    );
    Ok(())
}

#[test]
fn archive_sweep_sees_in_place_transcript_and_history_only_changes() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    exchange(&mut store, &id, 1)?;
    store.archive_changed()?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"reply-1","threadId":id,"kind":"assistant","text":"Revised reply","state":"complete"}}))?;
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    assert_eq!(
        manifest(&store, &id)?["transcript"][0]["text"],
        "Revised reply"
    );
    store.event(&json!({"threadId":id,"kind":"compaction","items":[]}))?;
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    assert_eq!(manifest(&store, &id)?["history"], json!([]));
    assert!(store.archive_changed()?.is_empty());
    Ok(())
}

#[test]
fn archive_sweep_republishes_v3_as_an_atomic_v4_snapshot() -> Result<()> {
    let data = tempfile::tempdir()?;
    let fresh = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    exchange(&mut store, &id, 1)?;
    store.archive_thread(&id)?;
    let mut old = manifest(&store, &id)?;
    old["schemaVersion"] = json!(3);
    old.as_object_mut().unwrap().remove("transcript");
    old.as_object_mut().unwrap().remove("history");
    atomic_write(
        &store.archive_dir(&id).join("manifest.json"),
        &old.to_string(),
    )?;
    let mut restored = Store::open(fresh.path())?;
    assert!(restored.restore_archive(&store.archive_dir(&id)).is_err());
    let mut reader = store.archive_reader()?;
    assert_eq!(reader.archive_changed()?, vec![id.clone()]);
    assert_eq!(manifest(&reader, &id)?["schemaVersion"], 4);
    restored.restore_archive(&reader.archive_dir(&id))?;
    assert_eq!(restored.history(&id)?.active.len(), 1);
    assert!(reader.archive_changed()?.is_empty());
    Ok(())
}

#[test]
fn failed_manifest_publication_keeps_the_previous_archive_restorable() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    exchange(&mut store, &id, 1)?;
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    exchange(&mut store, &id, 2)?;
    let failed = store.archive_changed_with(|path, content| {
        if path.file_name().is_some_and(|name| name == "manifest.json") {
            bail!("Archive manifest write failed");
        }
        publish(path, content)
    });
    assert!(failed.is_err());
    let directory = store.archive_dir(&id);
    let transcript = fs_err::read_to_string(directory.join("transcript.jsonl"))?;
    assert_eq!(
        transcript.lines().count(),
        2,
        "the readable copy already holds the newer generation"
    );
    for source in [directory.clone(), directory.join("transcript.jsonl")] {
        let fresh = tempfile::tempdir()?;
        let mut restored = Store::open(fresh.path())?;
        restored.restore_archive(&source)?;
        let items = restored.snapshot()?["items"].clone();
        let texts: Vec<&str> = items
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["text"].as_str())
            .collect();
        assert_eq!(texts, ["Reply 1"]);
        assert_eq!(restored.history(&id)?.active.len(), 1);
    }
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    let fresh = tempfile::tempdir()?;
    let mut restored = Store::open(fresh.path())?;
    restored.restore_archive(&directory)?;
    assert_eq!(restored.history(&id)?.active.len(), 2);
    Ok(())
}

#[test]
fn threads_record_their_origin_host_on_first_save() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    assert!(!store.host.is_empty());
    let id = create(&mut store, workspace_dir.path())?;
    assert_eq!(store.thread(&id)?.host, store.host);
    store.conn.execute(
        "UPDATE threads SET body=json_remove(body,'$.origin') WHERE id=?1",
        [&id],
    )?;
    drop(store);
    let reopened = Store::open(data.path())?;
    assert_eq!(reopened.thread(&id)?.host, reopened.host);
    assert_eq!(
        fs_err::read_to_string(data.path().join("remote-control-host-id"))?.trim(),
        reopened.host
    );
    Ok(())
}

fn transcript(store: &Store, id: &str) -> Result<Vec<Value>> {
    crate::store::rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 ORDER BY seq",
        [id],
    )
}

#[test]
fn export_import_round_trip_keeps_transcript_and_model_history() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    for n in 1..=3 {
        exchange(&mut store, &id, n)?;
    }
    store.set_scratchpad(&id, "open loop", 0)?;
    let manifest = store.manifest(&id)?;
    let mut destination = Store::open(other.path())?;
    let (outcome, thread) = destination.import_thread(&manifest, "h1", "Laptop")?;
    assert_eq!(outcome, crate::records::Import::Created);
    assert_eq!(thread.id, id);
    assert_eq!(
        thread.host, destination.host,
        "an imported thread runs where it landed"
    );
    assert!(thread.moved_to.is_none());
    assert_eq!(transcript(&destination, &id)?, transcript(&store, &id)?);
    assert_eq!(
        json!(destination.history(&id)?.active),
        json!(store.history(&id)?.active)
    );
    assert_eq!(
        destination.manifest(&id)?["details"]["thread"]["scratchpad"],
        "open loop"
    );
    assert_eq!(
        destination.manifest(&id)?["transcript"],
        manifest["transcript"]
    );
    assert_eq!(destination.manifest(&id)?["history"], manifest["history"]);
    Ok(())
}

#[test]
fn identical_import_is_a_no_op_and_a_longer_one_extends_in_place() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    exchange(&mut store, &id, 1)?;
    let mut destination = Store::open(other.path())?;
    destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    let before = transcript(&destination, &id)?;
    let (outcome, _) = destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    assert_eq!(outcome, crate::records::Import::Unchanged);
    assert_eq!(destination.threads()?.len(), 1);
    assert_eq!(transcript(&destination, &id)?, before);
    exchange(&mut store, &id, 2)?;
    let (outcome, thread) = destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    assert_eq!(outcome, crate::records::Import::Replaced);
    assert_eq!(thread.id, id);
    assert_eq!(destination.threads()?.len(), 1);
    assert_eq!(transcript(&destination, &id)?, transcript(&store, &id)?);
    assert_eq!(
        json!(destination.history(&id)?.active),
        json!(store.history(&id)?.active)
    );
    let shorter = {
        let mut manifest = store.manifest(&id)?;
        manifest["transcript"].as_array_mut().unwrap().pop();
        manifest["history"].as_array_mut().unwrap().pop();
        manifest
    };
    let (outcome, _) = destination.import_thread(&shorter, "h1", "Laptop")?;
    assert_eq!(outcome, crate::records::Import::Unchanged);
    assert_eq!(transcript(&destination, &id)?, transcript(&store, &id)?);
    Ok(())
}

#[test]
fn diverging_import_forks_at_the_common_prefix() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    exchange(&mut store, &id, 1)?;
    let mut destination = Store::open(other.path())?;
    destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    exchange(&mut destination, &id, 2)?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"elsewhere","threadId":id,"kind":"assistant","text":"Elsewhere","state":"complete"}}))?;
    store.event(&json!({"threadId":id,"kind":"modelItem","item":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Elsewhere"}]}}))?;
    let (outcome, fork) = destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    assert_eq!(outcome, crate::records::Import::Forked);
    assert_ne!(fork.id, id);
    assert_eq!(fork.title, "Test (from Laptop)");
    let source = fork.forked_from.expect("fork points at the local copy");
    assert_eq!(source.thread_id, id);
    let common: i64 = destination.conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='reply-1'",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(source.event_seq, common);
    let forked = transcript(&destination, &fork.id)?;
    assert_eq!(
        forked
            .iter()
            .map(|item| item["id"].clone())
            .collect::<Vec<_>>(),
        vec![json!("reply-1"), json!("elsewhere")]
    );
    assert!(forked.iter().all(|item| item["threadId"] == fork.id));
    assert_eq!(
        json!(destination.history(&fork.id)?.active),
        json!(store.history(&id)?.active)
    );
    assert_eq!(
        transcript(&destination, &id)?
            .iter()
            .map(|item| item["id"].clone())
            .collect::<Vec<_>>(),
        vec![json!("reply-1"), json!("reply-2")]
    );
    assert_eq!(destination.threads()?.len(), 2);
    Ok(())
}

#[test]
fn a_moved_thread_refuses_input_until_it_moves_back() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    exchange(&mut store, &id, 1)?;
    let before = store.manifest(&id)?;
    let mut back = give_away(&mut store, &id, "h2")?;
    back["details"]["thread"]["lease"] = json!(2);
    let mut thread = store.thread(&id)?;
    thread.moved_to.as_mut().unwrap().name = "Desk".into();
    store.save_thread(&thread)?;
    let refused = store
        .enqueue(&id, "hello".into(), Vec::new(), Vec::new())
        .unwrap_err()
        .to_string();
    assert!(refused.contains("moved to Desk (h2)"), "{refused}");
    assert!(refused.contains("move it back"), "{refused}");
    assert!(store.claim_queued(&id, None)?.is_none());
    let (outcome, stale) = store.import_thread(&before, "h2", "Desk")?;
    assert_eq!(outcome, crate::records::Import::Unchanged);
    assert!(stale.moved_to.is_some());
    let (outcome, thread) = store.import_thread(&back, "h2", "Desk")?;
    assert_eq!(outcome, crate::records::Import::Replaced);
    assert!(thread.moved_to.is_none());
    store.enqueue(&id, "hello".into(), Vec::new(), Vec::new())?;
    Ok(())
}

#[test]
fn import_refuses_a_thread_running_here() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    exchange(&mut store, &id, 1)?;
    let manifest = store.manifest(&id)?;
    exchange(&mut store, &id, 2)?;
    let longer = store.manifest(&id)?;
    let data2 = tempfile::tempdir()?;
    let mut destination = Store::open(data2.path())?;
    destination.import_thread(&manifest, "h2", "Desk")?;
    destination.event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
    let error = destination
        .import_thread(&longer, "h2", "Desk")
        .unwrap_err()
        .to_string();
    assert!(error.contains("running here"), "{error}");
    let (outcome, _) = destination.import_thread(&manifest, "h2", "Desk")?;
    assert_eq!(
        outcome,
        crate::records::Import::Unchanged,
        "a repeated import of a move that already landed is accepted while the thread runs"
    );
    Ok(())
}

fn thread_rows(store: &Store, id: &str) -> Result<Value> {
    Ok(json!({
        "thread": store.thread(id)?.title,
        "transcript": transcript(store, id)?,
        "history": store.history(id)?.active,
        "milestones": crate::store::rows(&store.conn, "SELECT body FROM milestones WHERE thread_id=?1", [id])?,
        "journal": crate::store::rows(&store.conn, "SELECT json_quote(text) FROM journal WHERE thread_id=?1 ORDER BY id", [id])?,
    }))
}

#[test]
fn a_failed_replacement_import_keeps_the_original_thread_and_records() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    exchange(&mut store, &id, 1)?;
    let mut destination = Store::open(other.path())?;
    destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    destination.record_milestone(&id, &json!({"revision":0,"title":"Kept result","kind":"feature","state":"completed","area":"test","evidence":["file.rs"]}))?;
    let bystander = create(&mut destination, workspace_dir.path())?;
    let foreign = destination.record_milestone(&bystander, &json!({"revision":0,"title":"Other thread's result","kind":"feature","state":"completed","area":"test","evidence":["file.rs"]}))?;
    let before = thread_rows(&destination, &id)?;
    exchange(&mut store, &id, 2)?;
    let longer = store.manifest(&id)?;

    let mut missing_history = longer.clone();
    missing_history.as_object_mut().unwrap().remove("history");
    let mut collision = longer.clone();
    let mut colliding = foreign.clone();
    colliding["threadId"] = json!(id);
    collision["details"]["milestones"] = json!([colliding]);
    let mut stranger_item = longer.clone();
    stranger_item["transcript"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap()["threadId"] = json!(bystander);
    for (case, manifest) in [
        ("missing history", missing_history),
        ("owned-record collision", collision),
        ("insertion failure", stranger_item),
    ] {
        assert!(
            destination
                .import_thread(&manifest, "h1", "Laptop")
                .is_err(),
            "{case} was accepted"
        );
        assert_eq!(thread_rows(&destination, &id)?, before, "{case}");
    }
    assert_eq!(
        crate::store::rows(
            &destination.conn,
            "SELECT body FROM milestones WHERE thread_id=?1",
            [&bystander]
        )?,
        vec![foreign]
    );
    let (outcome, _) = destination.import_thread(&longer, "h1", "Laptop")?;
    assert_eq!(outcome, crate::records::Import::Replaced);
    assert_eq!(transcript(&destination, &id)?, transcript(&store, &id)?);
    Ok(())
}

#[test]
fn a_takeback_with_an_equal_transcript_keeps_edits_made_on_the_other_host() -> Result<()> {
    let a_data = tempfile::tempdir()?;
    let b_data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut a = Store::open(a_data.path())?;
    let id = create(&mut a, workspace_dir.path())?;
    exchange(&mut a, &id, 1)?;
    let mut b = Store::open(b_data.path())?;
    let to_b = give_away(&mut a, &id, "b")?;
    b.import_thread(&to_b, "a", "A")?;

    b.patch(json!({"id": id, "title": "Renamed on B"}))?;
    b.set_scratchpad(&id, "written on B", 0)?;
    b.record_milestone(&id, &json!({"revision":0,"title":"Done on B","kind":"feature","state":"completed","area":"test","evidence":["file.rs"]}))?;
    let to_a = give_away(&mut b, &id, "a")?;
    let (outcome, thread) = a.import_thread(&to_a, "b", "B")?;
    assert_eq!(outcome, crate::records::Import::Replaced);
    assert!(thread.moved_to.is_none());
    assert_eq!(a.thread(&id)?.title, "Renamed on B");
    assert_eq!(a.thread(&id)?.scratchpad, "written on B");
    let milestones = crate::store::rows(
        &a.conn,
        "SELECT json_quote(json_extract(body,'$.title')) FROM milestones WHERE thread_id=?1",
        [&id],
    )?;
    assert_eq!(milestones, vec![json!("Done on B")]);
    assert_eq!(transcript(&a, &id)?, transcript(&b, &id)?);
    a.enqueue(&id, "back home".into(), Vec::new(), Vec::new())?;

    let (outcome, _) = a.import_thread(&to_b, "b", "B")?;
    assert_eq!(
        outcome,
        crate::records::Import::Unchanged,
        "a copy holding the lease ignores an older manifest"
    );
    assert!(a.thread(&id)?.moved_to.is_none());
    Ok(())
}

fn give_away(store: &mut Store, id: &str, to: &str) -> Result<Value> {
    let mut thread = store.thread(id)?;
    thread.lease += 1;
    thread.moved_to = Some(crate::model::MovedTo {
        host: to.into(),
        name: to.into(),
        at: store.now()?,
        pending: false,
    });
    store.save_thread(&thread)?;
    store.manifest(id)
}

#[test]
fn a_thread_returns_through_a_third_host_and_stale_copies_stay_moved() -> Result<()> {
    let [a_data, b_data, c_data] = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let workspace_dir = tempfile::tempdir()?;
    let mut a = Store::open(a_data.path())?;
    let mut b = Store::open(b_data.path())?;
    let mut c = Store::open(c_data.path())?;
    let id = create(&mut a, workspace_dir.path())?;
    exchange(&mut a, &id, 1)?;
    let to_b = give_away(&mut a, &id, "b")?;
    b.import_thread(&to_b, "a", "A")?;
    let to_c = give_away(&mut b, &id, "c")?;
    c.import_thread(&to_c, "b", "B")?;
    let to_a = give_away(&mut c, &id, "a")?;

    let (outcome, thread) = a.import_thread(&to_a, "c", "C")?;
    assert_eq!(outcome, crate::records::Import::Replaced);
    assert!(
        thread.moved_to.is_none(),
        "A acknowledged the return but stayed moved"
    );
    a.enqueue(&id, "home again".into(), Vec::new(), Vec::new())?;

    let (outcome, stale) = b.import_thread(&to_b, "a", "A")?;
    assert_eq!(outcome, crate::records::Import::Unchanged);
    assert!(
        stale.moved_to.is_some(),
        "an old manifest took the lease back on a copy that moved on"
    );
    Ok(())
}

#[test]
fn a_moved_thread_takes_no_peer_events_and_never_wakes() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    let sender = create(&mut store, workspace_dir.path())?;
    store.post_peer(
        &id,
        &sender,
        None,
        crate::delegation::PeerKind::Message,
        "before the move",
    )?;
    assert!(store.caller_available(&id));
    let mut thread = store.thread(&id)?;
    thread.moved_to = Some(crate::model::MovedTo {
        host: "h2".into(),
        name: "Desk".into(),
        at: store.now()?,
        pending: false,
    });
    store.save_thread(&thread)?;

    let refused = store
        .post_peer(
            &id,
            &sender,
            None,
            crate::delegation::PeerKind::Message,
            "after the move",
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains("moved to Desk"), "{refused}");
    assert!(
        store
            .post_parts(
                &id,
                &sender,
                "key",
                crate::delegation::PeerKind::Message,
                "parts"
            )
            .is_err()
    );
    assert!(!store.caller_available(&id));
    assert!(crate::agent::prepare_peer_wake(&store, &id)?.is_none());
    assert_eq!(store.thread(&id)?.status, crate::model::Status::Idle);
    Ok(())
}

mod moves {
    use std::sync::Arc;

    use anyhow::{Result, anyhow};
    use serde_json::Value;

    use super::{create, exchange};
    use crate::{
        app::{Core, Events, Install, NoopPlatform, State},
        store::Store,
    };

    struct Silent;
    impl Events for Silent {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }

    fn core(root: &std::path::Path) -> Result<(Core, String)> {
        let mut store = Store::open(root)?;
        let id = create(&mut store, root)?;
        exchange(&mut store, &id, 1)?;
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
        Ok((
            Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform)),
            id,
        ))
    }

    struct Failing;
    impl Events for Failing {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Err(anyhow!("the window is gone"))
        }
    }

    #[tokio::test]
    async fn a_committed_import_is_accepted_even_when_the_ui_cannot_be_told() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (quiet, id) = core(root.path())?;
        let manifest = quiet.state.store.lock().manifest(&id)?;
        quiet.state.agent.shutdown();
        let other = tempfile::tempdir()?;
        let state = Arc::new(State::new(
            Install {
                root: other.path().to_path_buf(),
                resource_dir: other.path().to_path_buf(),
                system_config_dir: other.path().to_path_buf(),
                version: "test".to_owned(),
            },
            Store::open(other.path())?,
            crate::config::Config::default(),
            None,
        )?);
        let core = Core::new(state, Arc::new(Failing), Arc::new(NoopPlatform));
        let answer = crate::remote_control::import_answer(
            crate::remote_control::take_in(&core, &manifest, "a", "A").map(
                |(outcome, thread)| serde_json::json!({"outcome": outcome, "threadId": thread.id}),
            ),
        );
        assert_eq!(answer["outcome"], "created", "{answer}");
        assert!(core.state.store.lock().thread(&id).is_ok());
        core.state.agent.shutdown();
        Ok(())
    }

    #[derive(Default)]
    struct Recorded(parking_lot::Mutex<Vec<Value>>);
    impl Events for Recorded {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            if name == "river-pilot-event" {
                self.0.lock().push(payload);
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn an_import_tells_watching_clients_about_its_queued_messages() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (source, id) = core(root.path())?;
        let queued =
            source
                .state
                .store
                .lock()
                .enqueue(&id, "next step".into(), Vec::new(), Vec::new())?;
        let manifest = source.state.store.lock().manifest(&id)?;
        source.state.agent.shutdown();
        let other = tempfile::tempdir()?;
        let events = Arc::new(Recorded::default());
        let state = Arc::new(State::new(
            Install {
                root: other.path().to_path_buf(),
                resource_dir: other.path().to_path_buf(),
                system_config_dir: other.path().to_path_buf(),
                version: "test".to_owned(),
            },
            Store::open(other.path())?,
            crate::config::Config::default(),
            None,
        )?);
        let destination = Core::new(state, events.clone(), Arc::new(NoopPlatform));
        crate::remote_control::take_in(&destination, &manifest, "a", "A")?;
        let announced = events
            .0
            .lock()
            .iter()
            .filter(|event| event["threadId"] == id.as_str())
            .filter_map(|event| event["queued"].as_array().cloned())
            .flatten()
            .filter_map(|message| message["id"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        assert_eq!(
            announced,
            vec![queued.id],
            "watching clients never learned of the queued message"
        );
        destination.state.agent.shutdown();
        Ok(())
    }

    #[tokio::test]
    async fn a_takeback_replaces_the_cached_session_with_the_imported_history() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, id) = core(root.path())?;
        let other = tempfile::tempdir()?;
        let mut b = Store::open(other.path())?;
        b.import_thread(&core.state.store.lock().manifest(&id)?, "a", "A")?;
        let mut moved = core.state.store.lock().thread(&id)?;
        core.state.agent.session(&core, &moved, None)?;
        assert!(core.state.agent.has_session(&id));
        moved.moved_to = Some(crate::model::MovedTo {
            host: "b".into(),
            name: "B".into(),
            at: "2026-10-27T00:00:00Z".into(),
            pending: false,
        });
        core.state.store.lock().save_thread(&moved)?;

        exchange(&mut b, &id, 2)?;
        let (outcome, _) = crate::remote_control::take_in(&core, &b.manifest(&id)?, "b", "B")?;
        assert_eq!(outcome, crate::records::Import::Replaced);
        assert!(
            !core.state.agent.has_session(&id),
            "the session kept the history from before the move"
        );
        let history = core.state.store.lock().history(&id)?.active;
        assert_eq!(
            serde_json::json!(history),
            serde_json::json!(b.history(&id)?.active)
        );
        core.state.agent.shutdown();
        Ok(())
    }

    #[tokio::test]
    async fn a_delivery_that_did_not_see_a_kill_starts_no_session_after_it() -> Result<()> {
        for tools in [false, true] {
            let root = tempfile::tempdir()?;
            let (core, id) = core(root.path())?;
            let thread = core.state.store.lock().thread(&id)?;
            let agent = &core.state.agent;
            let epoch = agent.kill_epoch(&id);
            if tools {
                agent.kill_and_wait(&id).await?;
            } else {
                agent.kill(&id);
            }
            let turn = crate::agent::Turn {
                id: "late".into(),
                prompt: "late".into(),
                skills: Vec::new(),
                attachments: Vec::new(),
                fold_if_silent: false,
            };
            assert!(!agent.send(&core, &thread, turn, epoch)?);
            assert!(
                !agent.has_session(&id),
                "the late delivery registered a session"
            );
            assert!(agent.session(&core, &thread, Some(epoch))?.is_none());
            agent.shutdown();
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_delivery_in_flight_never_reads_as_a_refusal() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, id) = core(root.path())?;
        let held = core.state.store.lock().manifest(&id)?;
        let other = tempfile::tempdir()?;
        let mut b = Store::open(other.path())?;
        b.import_thread(&held, "a", "A")?;
        exchange(&mut b, &id, 2)?;
        let longer = b.manifest(&id)?;
        let delivery = core.state.agent.lock_delivery(&id).await?;

        let (outcome, _) = crate::remote_control::take_in(&core, &held, "b", "B")?;
        assert_eq!(
            outcome,
            crate::records::Import::Unchanged,
            "a repeated import of a manifest this copy holds must answer unchanged even mid-delivery"
        );
        let answer = crate::remote_control::import_answer(
            crate::remote_control::take_in(&core, &longer, "b", "B").map(
                |(outcome, thread)| serde_json::json!({"outcome": outcome, "threadId": thread.id}),
            ),
        );
        assert_eq!(answer["outcome"], "busy", "{answer}");
        drop(delivery);
        let (outcome, _) = crate::remote_control::take_in(&core, &longer, "b", "B")?;
        assert_eq!(outcome, crate::records::Import::Replaced);
        core.state.agent.shutdown();
        Ok(())
    }
}

#[test]
fn an_open_pr_index_lists_open_prs_as_lean_rows_and_only_their_threads() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = create(&mut store, data.path())?;
    let other = create(&mut store, data.path())?;
    let checks = json!([
        {"name":"build","state":"passed","link":"","required":true},
        {"name":"lint","state":"failed","link":"","required":true}
    ]);
    let open = "https://github.com/river-pilot/repo/pull/1";
    let merged = "https://github.com/river-pilot/repo/pull/2";
    store.save_pr(
        &owner,
        json!({"id":open,"url":open,"title":"Open","state":"OPEN","checkDetails":checks}),
    )?;
    store.save_pr(
        &other,
        json!({"id":merged,"url":merged,"title":"Merged","state":"MERGED","checkDetails":checks}),
    )?;
    let index = store.open_pr_index()?;
    let prs = index["prs"].as_array().unwrap();
    assert_eq!(prs.len(), 1, "open PRs only: {prs:?}");
    assert_eq!(prs[0]["url"], open);
    assert_eq!(
        prs[0]["checkDetails"],
        json!([checks[1]]),
        "failing and pending checks only"
    );
    assert_eq!(
        index["threads"],
        json!([{"id":owner,"title":store.thread(&owner)?.title}])
    );
    assert_eq!(
        store.pr_index()?["prs"].as_array().unwrap().len(),
        2,
        "this host's own index is whole"
    );
    Ok(())
}

#[test]
fn pr_index_page_bounds_every_page_under_64kib_leans_closed_rows_and_uses_index() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let chief = create(&mut store, data.path())?;
    let mut threads = vec![chief.clone()];
    // Seed a link-budget-shaped store: 250 threads and 872 PRs (7 OPEN + 865 MERGED, 34 checks each).
    store.conn.execute_batch("BEGIN IMMEDIATE")?;
    let template: Value = serde_json::from_str(&store.conn.query_row(
        "SELECT body FROM threads WHERE id=?1",
        [&chief],
        |r| r.get::<_, String>(0),
    )?)?;
    for n in 0..250 {
        let id = uuid::Uuid::new_v4().to_string();
        let mut body = template.clone();
        body["id"] = json!(id);
        body["title"] = json!(format!("Worker {n}"));
        store.conn.execute(
            "INSERT INTO threads(id, body) VALUES(?1, ?2)",
            rusqlite::params![id, body.to_string()],
        )?;
        threads.push(id);
    }
    let checks: Vec<Value> = (0..34)
        .map(|n| {
            json!({
                "name": format!("River Pilot / Linux desktop scenarios ({n}) and friends"),
                "state": "passed",
                "link": format!("https://github.com/acme/repo/actions/runs/41971720771/job/1270626350{n:02}"),
                "required": n % 5 == 0,
            })
        })
        .collect();
    let open_indices = [0usize, 1, 2, 100, 200, 300, 400];
    for n in 0..872usize {
        let owner = if n < 8 {
            &chief
        } else {
            &threads[1 + (n % 250)]
        };
        let state = if open_indices.contains(&n) {
            "OPEN"
        } else {
            "MERGED"
        };
        let mut row_checks = checks.clone();
        if state == "OPEN" && (14000 + n) % 2 == 1 {
            row_checks[3]["state"] = json!("failed");
            row_checks[9]["state"] = json!("pending");
        }
        let url = format!("https://github.com/acme/repo/pull/{}", 14000 + n);
        let checked = format!("2026-12-10T{:02}:{:02}:00.000Z", (n / 60) % 24, n % 60);
        let body = json!({
            "id": url,
            "url": url,
            "number": 14000 + n,
            "title": format!("Synthetic change {}", 14000 + n),
            "state": state,
            "isDraft": false,
            "headRefOid": format!("{n:032x}"),
            "checks": if state == "OPEN" && (14000 + n) % 2 == 1 { "failed" } else { "passed" },
            "checkDetails": row_checks,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "reviewDecision": "REVIEW_REQUIRED",
            "unresolvedReviews": 0,
            "error": null,
            "threadId": owner,
            "lastCheckedAt": checked,
            "mergedAt": if state == "OPEN" { Value::Null } else { json!("2026-12-09T00:00:00.000Z") },
        });
        store.conn.execute(
            "INSERT INTO prs(id, thread_id, body) VALUES(?1, ?2, ?3)",
            rusqlite::params![url, owner, body.to_string()],
        )?;
    }
    store.conn.execute_batch("COMMIT")?;

    // Verify SQLite uses the primary key / partial index with no temp B-tree sort.
    for (label, sql, expected_plan) in [
        (
            "all first page",
            "EXPLAIN QUERY PLAN SELECT id, thread_id, body FROM prs ORDER BY id ASC",
            "sqlite_autoindex_prs_1",
        ),
        (
            "all next page",
            "EXPLAIN QUERY PLAN SELECT id, thread_id, body FROM prs WHERE id > 'https://github.com/acme/repo/pull/14100' ORDER BY id ASC",
            "sqlite_autoindex_prs_1",
        ),
        (
            "open first page",
            "EXPLAIN QUERY PLAN SELECT id, thread_id, body FROM prs WHERE json_extract(body,'$.state')='OPEN' ORDER BY id ASC",
            "prs_open_id",
        ),
        (
            "open next page",
            "EXPLAIN QUERY PLAN SELECT id, thread_id, body FROM prs WHERE json_extract(body,'$.state')='OPEN' AND id > 'https://github.com/acme/repo/pull/14100' ORDER BY id ASC",
            "prs_open_id",
        ),
    ] {
        let mut stmt = store.conn.prepare(sql)?;
        let plan: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        let joined = plan.join(" | ");
        assert!(
            joined.contains(expected_plan),
            "{label} should use {expected_plan}: {joined}"
        );
        assert!(
            !joined.contains("TEMP B-TREE"),
            "{label} must not allocate a temp B-tree sort: {joined}"
        );
    }

    // Walk every page of the full index, refreshing an unread PR on a later page mid-walk
    // (`lastCheckedAt` jumps to newest) to prove immutable `id ASC` pagination never drops rows.
    let empty = std::collections::HashSet::new();
    let refreshed_url = "https://github.com/acme/repo/pull/14800";
    let mut cursor: Option<String> = None;
    let mut seen_ids = Vec::new();
    let mut expected_refreshed_at = None;
    let mut seen_refreshed_at = None;
    let mut seen_refreshed_title = None;
    let mut pages = 0usize;
    let mut max_page_bytes = 0usize;
    loop {
        let page = store.pr_index_page(
            false,
            cursor.as_deref(),
            crate::records::PR_INDEX_PAGE_DEFAULT_BYTES,
            &empty,
        )?;
        let bytes = serde_json::to_vec(&page)?.len();
        max_page_bytes = max_page_bytes.max(bytes);
        assert!(
            bytes <= 56 * 1024,
            "page {pages} exceeded 56 KiB budget ({bytes} B)"
        );
        let prs = page["prs"].as_array().unwrap();
        assert!(!prs.is_empty(), "never emit an empty trailing page");
        for pr in prs {
            let checks = pr["checkDetails"].as_array().unwrap();
            if pr["state"] == "OPEN" {
                assert!(
                    checks
                        .iter()
                        .all(|c| matches!(c["state"].as_str(), Some("failed" | "pending"))),
                    "open PR keeps only failing/pending checks"
                );
            } else {
                assert!(
                    checks.is_empty(),
                    "closed/merged PRs drop checkDetails in lean index rows: {checks:?}"
                );
            }
            if pr["id"] == refreshed_url {
                seen_refreshed_at = pr["lastCheckedAt"].as_str().map(str::to_owned);
                seen_refreshed_title = pr["title"].as_str().map(str::to_owned);
            }
            seen_ids.push(pr["id"].as_str().unwrap().to_owned());
        }
        if pages == 0 {
            // Refresh PR #14800 (still unread on a later page) so its lastCheckedAt jumps ahead.
            assert!(
                !seen_ids.iter().any(|id| id == refreshed_url),
                "refreshed PR should not be on page 0"
            );
            let owner = &threads[1 + (800 % 250)];
            let saved = store.save_pr(
                owner,
                json!({
                    "id": refreshed_url,
                    "url": refreshed_url,
                    "number": 14800,
                    "title": "Refreshed mid-walk",
                    "state": "MERGED",
                    "checks": "passed",
                    "checkDetails": checks,
                    "mergedAt": "2026-12-09T00:00:00.000Z",
                }),
            )?;
            expected_refreshed_at = saved["lastCheckedAt"].as_str().map(str::to_owned);
        }
        pages += 1;
        match page["nextCursor"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => break,
        }
    }
    assert!(pages > 1, "872 lean PRs must split across multiple pages");
    let mut expected_ids: Vec<String> = store.pr_index()?["prs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pr| pr["id"].as_str().unwrap().to_owned())
        .collect();
    expected_ids.sort();
    assert_eq!(seen_ids.len(), 872);
    assert_eq!(
        seen_ids, expected_ids,
        "paginated walk returns every PR in id ASC order"
    );
    assert_eq!(
        seen_refreshed_at, expected_refreshed_at,
        "PR refreshed mid-walk must not be skipped"
    );
    assert_eq!(seen_refreshed_title.as_deref(), Some("Refreshed mid-walk"));
    assert!(max_page_bytes <= 56 * 1024);

    // Open-only paged index returns all 7 open PRs on one small page.
    let open_page = store.pr_index_page(
        true,
        None,
        crate::records::PR_INDEX_PAGE_DEFAULT_BYTES,
        &empty,
    )?;
    assert_eq!(open_page["prs"].as_array().unwrap().len(), 7);
    assert!(open_page["nextCursor"].is_null());
    Ok(())
}

#[test]
fn pr_index_page_trims_oversized_single_pr_row_to_budget() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = create(&mut store, data.path())?;
    let huge_checks: Vec<Value> = (0..400)
        .map(|n| {
            json!({
                "name": format!("Check {n} with a long descriptive label for budget trimming"),
                "state": "failed",
                "link": format!("https://github.com/acme/repo/actions/runs/99999/job/{n:012}"),
                "required": n < 5,
            })
        })
        .collect();
    let url = "https://github.com/acme/repo/pull/999";
    store.save_pr(
        &owner,
        json!({
            "id": url,
            "url": url,
            "number": 999,
            "title": "Huge open PR",
            "state": "OPEN",
            "checks": "failed",
            "checkDetails": huge_checks,
            "lastCheckedAt": "2026-12-10T00:00:00.000Z",
        }),
    )?;
    let page = store.pr_index_page(
        false,
        None,
        crate::records::PR_INDEX_PAGE_DEFAULT_BYTES,
        &std::collections::HashSet::new(),
    )?;
    let bytes = serde_json::to_vec(&page)?.len();
    assert!(
        bytes <= 56 * 1024,
        "oversized single PR trimmed to fit ({bytes} B)"
    );
    assert_eq!(page["prs"].as_array().unwrap().len(), 1);
    let kept = page["prs"][0]["checkDetails"].as_array().unwrap();
    assert_eq!(kept.len(), 5, "required checks kept before optional ones");
    assert!(kept.iter().all(|c| c["required"] == true));

    // Also verify oversized non-check fields (70 KiB thread title, 70 KiB PR title, and
    // a 70 KiB extra field) stay strictly inside the 56 KiB page ceiling.
    let huge_owner = create(&mut store, data.path())?;
    store.patch(json!({"id": huge_owner, "title": "T".repeat(70 * 1024)}))?;
    let huge_title_url = "https://github.com/acme/repo/pull/9999";
    store.save_pr(
        &huge_owner,
        json!({
            "id": huge_title_url,
            "url": huge_title_url,
            "number": 9999,
            "title": "P".repeat(70 * 1024),
            "state": "MERGED",
            "checks": "passed",
            "additions": 412,
            "deletions": 89,
            "changedFiles": 11,
            "extraBlob": "X".repeat(70 * 1024),
            "lastCheckedAt": "2026-12-10T01:00:00.000Z",
        }),
    )?;
    let huge_page = store.pr_index_page(
        false,
        Some(url),
        crate::records::PR_INDEX_PAGE_DEFAULT_BYTES,
        &std::collections::HashSet::new(),
    )?;
    let huge_bytes = serde_json::to_vec(&huge_page)?.len();
    assert!(
        huge_bytes <= 56 * 1024,
        "oversized thread/PR titles and extra fields must fit in budget ({huge_bytes} B)"
    );
    assert_eq!(huge_page["prs"].as_array().unwrap().len(), 1);
    assert_eq!(huge_page["prs"][0]["url"], huge_title_url);
    assert_eq!(huge_page["prs"][0]["additions"], 412);
    assert_eq!(huge_page["prs"][0]["deletions"], 89);
    assert_eq!(huge_page["prs"][0]["changedFiles"], 11);
    assert!(
        huge_page["threads"][0]["title"].as_str().unwrap().len() <= 256,
        "thread title clipped in bounded pr_index page"
    );

    // An immutable PR identity (`id`/`url`) exceeding the page budget cannot be silently mutated
    // or sent over 64 KiB: it is skipped so subsequent normal PRs still fit within budget.
    let huge_id_url = format!(
        "https://github.com/acme/repo/pull/99990/{}",
        "z".repeat(70 * 1024)
    );
    let after_huge_url = "https://github.com/acme/repo/pull/99991";
    store.save_pr(
        &owner,
        json!({
            "id": huge_id_url,
            "url": huge_id_url,
            "number": 99990,
            "title": "Oversized URL",
            "state": "OPEN",
        }),
    )?;
    store.save_pr(
        &owner,
        json!({
            "id": after_huge_url,
            "url": after_huge_url,
            "number": 99991,
            "title": "Normal PR after oversized URL",
            "state": "OPEN",
        }),
    )?;
    let skipped_page = store.pr_index_page(
        false,
        Some(huge_title_url),
        crate::records::PR_INDEX_PAGE_DEFAULT_BYTES,
        &std::collections::HashSet::new(),
    )?;
    let skipped_bytes = serde_json::to_vec(&skipped_page)?.len();
    assert!(
        skipped_bytes <= 56 * 1024,
        "page after skipping >budget immutable PR id stays within budget ({skipped_bytes} B)"
    );
    let skipped_prs = skipped_page["prs"].as_array().unwrap();
    assert_eq!(skipped_prs.len(), 1);
    assert_eq!(skipped_prs[0]["url"], after_huge_url);
    assert!(skipped_page["nextCursor"].is_null());
    Ok(())
}

#[tokio::test]
async fn pr_index_paged_supports_since_deltas_capability_gating_and_withheld_threads() -> Result<()>
{
    use crate::link::{Lane, PR_INDEX_PAGED};
    use crate::session::Request;

    // 1. Mixed-version capability gating: opt-in only when maxBytes or cursor is sent.
    let legacy_all = Request::Workflow {
        thread_id: String::new(),
        operation: "pr_index".into(),
        input: Some(json!({})),
    };
    let legacy_open = Request::Workflow {
        thread_id: String::new(),
        operation: "pr_index".into(),
        input: Some(json!({"openOnly": true})),
    };
    let paged_req = Request::Workflow {
        thread_id: String::new(),
        operation: "pr_index".into(),
        input: Some(json!({"maxBytes": 49152})),
    };
    let cursor_req = Request::Workflow {
        thread_id: String::new(),
        operation: "pr_index".into(),
        input: Some(json!({"cursor": "2026-12-10T00:00:00Z\x1furl"})),
    };
    assert_eq!(legacy_all.requires(), None);
    assert_eq!(legacy_open.requires(), None);
    assert_eq!(paged_req.requires(), Some(PR_INDEX_PAGED));
    assert_eq!(cursor_req.requires(), Some(PR_INDEX_PAGED));
    assert_eq!(paged_req.lane(), Lane::Data);
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&PR_INDEX_PAGED));

    // 2. Live `since` delta on paged pr_index returns a tiny unchanged delta.
    let data = tempfile::tempdir()?;
    let core = crate::projector_tests::core(data.path())?;
    let (visible, hidden) = {
        let mut store = core.state.store.lock();
        let visible = create(&mut store, data.path())?;
        let hidden = create(&mut store, data.path())?;
        store.save_pr(
            &visible,
            json!({
                "id": "https://github.com/acme/repo/pull/10",
                "url": "https://github.com/acme/repo/pull/10",
                "number": 10,
                "title": "Visible",
                "state": "MERGED",
                "lastCheckedAt": "2026-12-10T02:00:00.000Z",
            }),
        )?;
        store.save_pr(
            &hidden,
            json!({
                "id": "https://github.com/acme/repo/pull/11",
                "url": "https://github.com/acme/repo/pull/11",
                "number": 11,
                "title": "Hidden",
                "state": "OPEN",
                "lastCheckedAt": "2026-12-10T03:00:00.000Z",
            }),
        )?;
        (visible, hidden)
    };
    let first =
        crate::workflow::execute(&core, "", "pr_index", json!({"maxBytes": 49152}), false).await?;
    assert_eq!(first["prs"].as_array().unwrap().len(), 2);
    assert!(first["nextCursor"].is_null());
    let token = first["token"].as_str().expect("token on first reply");
    let second = crate::workflow::execute(
        &core,
        "",
        "pr_index",
        json!({"maxBytes": 49152, "since": token}),
        false,
    )
    .await?;
    assert_eq!(second["delta"], json!(true));
    assert_eq!(second["token"], json!(token));
    assert_eq!(second["changes"], json!({}));
    assert!(
        serde_json::to_vec(&second)?.len() < 120,
        "unchanged since delta should be tiny: {second}"
    );

    // 3. Old client without maxBytes/cursor receives unpaged reply without nextCursor.
    let unpaged = crate::workflow::execute(&core, "", "pr_index", json!({}), false).await?;
    assert!(unpaged.get("nextCursor").is_none());
    assert_eq!(unpaged["prs"].as_array().unwrap().len(), 2);

    // 4. Peer withheld-thread filtering routes through the central peer filter, omits
    //    restricted threads, marks `filtered: true`, skips reply_delta reuse, and never leaks
    //    a withheld PR URL in `token` or `nextCursor`.
    {
        let store = core.state.store.lock();
        let mut h = store.thread(&hidden)?;
        h.flags.insert("private".into());
        store.save_thread(&h)?;
    }
    let oss_policy = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
    };
    let filtered = crate::session::handle_in_with_policy(
        &core,
        crate::action::Actor::Peer("remote-peer".into()),
        crate::session::Request::Workflow {
            thread_id: String::new(),
            operation: "pr_index".into(),
            input: Some(json!({"maxBytes": 49152, "since": token})),
        },
        None,
        oss_policy,
    )
    .await?;
    assert!(
        filtered.get("delta").is_none(),
        "stolen local reply_delta token must never match peer paged ETag: {filtered}"
    );
    let peer_etag = filtered["token"]
        .as_str()
        .expect("paged peer pr_index returns stateless post-filter ETag");
    assert!(
        peer_etag.starts_with("pg-") && peer_etag != token,
        "peer paged ETag must be distinct from global reply_delta token: {peer_etag}"
    );
    assert_eq!(filtered["filtered"], json!(true));
    assert!(filtered["nextCursor"].is_null());
    let filtered_prs = filtered["prs"].as_array().unwrap();
    assert_eq!(filtered_prs.len(), 1);
    assert_eq!(filtered_prs[0]["threadId"], visible);
    assert!(
        filtered["threads"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["id"] != hidden)
    );

    // 5. Paged `since` delta falls back to the whole page when a full membership
    //    churn makes the delta (changed rows + `order` array) larger than the whole page.
    {
        let mut store = core.state.store.lock();
        store.conn.execute("DELETE FROM prs", [])?;
        for n in 100..112 {
            let url = format!("https://github.com/acme/repo/pull/{n}");
            store.save_pr(
                &visible,
                json!({
                    "id": url,
                    "url": url,
                    "number": n,
                    "title": format!("Old {n}"),
                    "state": "MERGED",
                }),
            )?;
        }
    }
    let before =
        crate::workflow::execute(&core, "", "pr_index", json!({"maxBytes": 4096}), false).await?;
    let before_token = before["token"].as_str().expect("token").to_owned();
    {
        let mut store = core.state.store.lock();
        store.conn.execute("DELETE FROM prs", [])?;
        for n in 200..212 {
            let url = format!("https://github.com/acme/repo/pull/{n}");
            store.save_pr(
                &visible,
                json!({
                    "id": url,
                    "url": url,
                    "number": n,
                    "title": format!("New {n}"),
                    "state": "MERGED",
                }),
            )?;
        }
    }
    let churned = crate::workflow::execute(
        &core,
        "",
        "pr_index",
        json!({"maxBytes": 4096, "since": before_token}),
        false,
    )
    .await?;
    assert!(
        churned.get("delta").is_none(),
        "full-page membership churn should fall back to whole page instead of larger delta: {churned}"
    );
    assert!(churned["token"].is_string());
    assert!(
        serde_json::to_vec(&churned)?.len() <= 5 * 1024,
        "fallback whole page stays bounded"
    );
    Ok(())
}

#[tokio::test]
async fn pr_index_for_peer_fails_closed_across_mid_read_privacy_transitions() -> Result<()> {
    struct HookGuard(String);
    impl Drop for HookGuard {
        fn drop(&mut self) {
            crate::session::set_peer_workflow_post_hook(&self.0, None);
        }
    }

    let data = tempfile::tempdir()?;
    let core = crate::projector_tests::core(data.path())?;
    let (visible, priv_a, priv_b) = {
        let mut store = core.state.store.lock();
        let visible = create(&mut store, data.path())?;
        let priv_a = create(&mut store, data.path())?;
        let priv_b = create(&mut store, data.path())?;
        for (tid, num) in [(&visible, 1), (&priv_a, 2), (&priv_b, 3)] {
            let url = format!("https://github.com/acme/repo/pull/{num}");
            store.save_pr(
                tid,
                json!({
                    "id": url,
                    "url": url,
                    "number": num,
                    "title": format!("PR {num}"),
                    "state": "MERGED",
                }),
            )?;
        }
        (visible, priv_a, priv_b)
    };

    let _guard = HookGuard(core.state.host.clone());
    let oss_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
    };
    let req = || crate::session::Request::Workflow {
        thread_id: String::new(),
        operation: "pr_index".into(),
        input: Some(json!({"maxBytes": 49152})),
    };

    // First mid-read privacy transition (`priv_a` flagged after snapshot): central epoch guard
    // fails closed with a retryable error carrying zero thread/PR data.
    for (label, target_tid) in [
        ("first transition", &priv_a),
        ("second transition", &priv_b),
    ] {
        let hook_core = core.clone();
        let tid = target_tid.clone();
        crate::session::set_peer_workflow_post_hook(
            &core.state.host,
            Some(Box::new(move || {
                let store = hook_core.state.store.lock();
                let mut thread = store.thread(&tid).expect("thread exists");
                thread.flags.insert("private".into());
                store.save_thread(&thread).expect("flag thread");
            })),
        );
        let err = crate::session::handle_in_with_policy(
            &core,
            crate::action::Actor::Peer("remote-peer".into()),
            req(),
            None,
            oss_peer.clone(),
        )
        .await
        .expect_err("mid-read privacy transition must fail closed with retryable error");
        let msg = err.to_string();
        assert!(
            msg.contains("privacy changed while reading pr_index; retry")
                && !msg.contains(target_tid)
                && !msg.contains("acme/repo"),
            "{label} must fail closed generically: {msg}"
        );
    }

    // Immediate retry after both transitions returns ONLY `visible`, marked `filtered: true`.
    let reply = crate::session::handle_in_with_policy(
        &core,
        crate::action::Actor::Peer("remote-peer".into()),
        req(),
        None,
        oss_peer,
    )
    .await?;
    assert!(
        reply.get("delta").is_none(),
        "initial paged peer reply returns full page, not delta: {reply}"
    );
    assert!(
        reply["token"]
            .as_str()
            .is_some_and(|t| t.starts_with("pg-")),
        "paged peer reply carries stateless post-filter ETag: {reply}"
    );
    assert_eq!(reply["filtered"], json!(true));
    assert!(reply["nextCursor"].is_null());
    let prs = reply["prs"].as_array().unwrap();
    assert_eq!(prs.len(), 1, "only visible PR survives: {prs:?}");
    assert_eq!(prs[0]["threadId"], visible);
    let threads = reply["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["id"], visible);
    Ok(())
}

/// Every peer `pr_index` path (unpaged full, unpaged `openOnly`, paged full, paged `openOnly`),
/// for both old peers (`peer_supports_thread_flags: false`) and newer OSS peers
/// (`peer_supports_thread_flags: true` without `"private"`), must never return a private
/// thread, any PR owned by it, or any PR attached `via` it.
#[tokio::test]
async fn peer_pr_index_withholds_private_threads_and_via_prs_on_every_path() -> Result<()> {
    let data = tempfile::tempdir()?;
    let core = crate::projector_tests::core(data.path())?;
    let (visible, private_owner, private_child) = {
        let mut store = core.state.store.lock();
        let visible = create(&mut store, data.path())?;
        let private_owner = create(&mut store, data.path())?;
        let private_child = create(&mut store, data.path())?;
        for private_id in [&private_owner, &private_child] {
            let mut thread = store.thread(private_id)?;
            thread.flags.insert("private".into());
            store.save_thread(&thread)?;
        }
        // Public OPEN + MERGED PRs on `visible`.
        store.save_pr(
            &visible,
            json!({
                "id": "https://github.com/acme/repo/pull/101",
                "url": "https://github.com/acme/repo/pull/101",
                "number": 101,
                "title": "Public open",
                "state": "OPEN",
            }),
        )?;
        store.save_pr(
            &visible,
            json!({
                "id": "https://github.com/acme/repo/pull/102",
                "url": "https://github.com/acme/repo/pull/102",
                "number": 102,
                "title": "Public merged",
                "state": "MERGED",
            }),
        )?;
        // Private OPEN + MERGED PRs owned directly by `private_owner`.
        store.save_pr(
            &private_owner,
            json!({
                "id": "https://github.com/acme/repo/pull/201",
                "url": "https://github.com/acme/repo/pull/201",
                "number": 201,
                "title": "Private open",
                "state": "OPEN",
            }),
        )?;
        store.save_pr(
            &private_owner,
            json!({
                "id": "https://github.com/acme/repo/pull/202",
                "url": "https://github.com/acme/repo/pull/202",
                "number": 202,
                "title": "Private merged",
                "state": "MERGED",
            }),
        )?;
        // PR owned by `visible` but attached `via` `private_child` must also be withheld.
        store.save_pr(
            &visible,
            json!({
                "id": "https://github.com/acme/repo/pull/301",
                "url": "https://github.com/acme/repo/pull/301",
                "number": 301,
                "title": "Attached via private child",
                "state": "OPEN",
                "via": private_child,
            }),
        )?;
        (visible, private_owner, private_child)
    };

    let old_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: false,
        peer_supported_flags: std::collections::BTreeSet::new(),
    };
    let oss_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
    };
    let private_urls = [
        "https://github.com/acme/repo/pull/201",
        "https://github.com/acme/repo/pull/202",
        "https://github.com/acme/repo/pull/301",
    ];
    for (peer_label, policy) in [("old peer", &old_peer), ("oss peer", &oss_peer)] {
        for (req_label, input, expected_urls) in [
            (
                "unpaged full",
                json!({}),
                vec![
                    "https://github.com/acme/repo/pull/101",
                    "https://github.com/acme/repo/pull/102",
                ],
            ),
            (
                "unpaged openOnly",
                json!({"openOnly": true}),
                vec!["https://github.com/acme/repo/pull/101"],
            ),
            (
                "paged full",
                json!({"maxBytes": 49152}),
                vec![
                    "https://github.com/acme/repo/pull/101",
                    "https://github.com/acme/repo/pull/102",
                ],
            ),
            (
                "paged openOnly",
                json!({"maxBytes": 49152, "openOnly": true}),
                vec!["https://github.com/acme/repo/pull/101"],
            ),
        ] {
            let reply = crate::session::handle_in_with_policy(
                &core,
                crate::action::Actor::Peer("remote-peer".into()),
                crate::session::Request::Workflow {
                    thread_id: String::new(),
                    operation: "pr_index".into(),
                    input: Some(input),
                },
                None,
                policy.clone(),
            )
            .await?;
            let encoded = reply.to_string();
            assert!(
                !encoded.contains(&private_owner) && !encoded.contains(&private_child),
                "{peer_label} / {req_label} leaked private thread id: {reply}"
            );
            for url in private_urls {
                assert!(
                    !encoded.contains(url),
                    "{peer_label} / {req_label} leaked private PR {url}: {reply}"
                );
            }
            let mut urls: Vec<&str> = reply["prs"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|pr| pr["url"].as_str())
                .collect();
            urls.sort_unstable();
            assert_eq!(urls, expected_urls, "{peer_label} / {req_label}");
            let thread_ids: Vec<&str> = reply["threads"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t["id"].as_str())
                .collect();
            assert_eq!(
                reply["filtered"],
                json!(true),
                "{peer_label} / {req_label} must mark filtered=true for Gap 2"
            );
            assert_eq!(
                thread_ids,
                vec![visible.as_str()],
                "{peer_label} / {req_label}"
            );
        }
    }
    Ok(())
}

#[test]
fn a_sweep_that_fails_on_one_thread_keeps_the_archives_it_already_wrote() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let ids = [
        create(&mut store, workspace_dir.path())?,
        create(&mut store, workspace_dir.path())?,
    ];
    let order = store.archive_candidates()?;
    let (first, second) = (order[0].clone(), order[1].clone());
    assert_eq!(order.len(), ids.len());
    let failing = store.archive_dir(&second);
    let failed = store.archive_changed_with(|path, content| {
        if path.starts_with(&failing) {
            bail!("Archive write failed");
        }
        publish(path, content)
    });
    assert!(failed.is_err());
    assert!(store.conn.is_autocommit(), "no snapshot outlives the sweep");
    assert_eq!(
        store.archive_changed()?,
        vec![second],
        "the thread archived before the failure is not written again"
    );
    assert!(manifest(&store, &first).is_ok());
    Ok(())
}

#[test]
fn archive_sweep_pace_is_proportional_to_bytes_written() {
    assert_eq!(crate::records::pace(0), std::time::Duration::ZERO);
    assert_eq!(
        crate::records::pace(480_000_000),
        std::time::Duration::from_secs(24)
    );
}

#[test]
fn archive_sweep_sleeps_only_after_rewritten_archives() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let idle = create(&mut store, data.path())?;
    let changed = create(&mut store, data.path())?;
    exchange(&mut store, &idle, 1)?;
    exchange(&mut store, &changed, 1)?;
    store.archive_changed()?;
    exchange(&mut store, &changed, 2)?;
    let archive = crate::store_lock::TimedMutex::new(store);
    let bytes = std::cell::Cell::new(0_u64);
    let mut sleeps = Vec::new();
    let archived = crate::records::archive_changed_paced(
        &archive,
        std::time::Duration::ZERO,
        |path, content| {
            bytes.set(bytes.get() + content.bytes()?);
            publish(path, content)
        },
        &|| false,
        |duration| sleeps.push(duration),
    )?;
    assert_eq!(archived, vec![changed.clone()]);
    assert!(bytes.get() > 0);
    assert_eq!(sleeps, vec![crate::records::pace(bytes.get())]);

    exchange(&mut archive.lock(), &changed, 3)?;
    let stopped = crate::records::archive_changed_paced(
        &archive,
        std::time::Duration::ZERO,
        publish,
        &|| true,
        |_| panic!("a stopping sweep does not sleep"),
    )?;
    assert!(stopped.is_empty(), "a stopping sweep writes nothing");
    Ok(())
}

/// The background sweep rewrites an idle thread's archive at most every
/// `ARCHIVE_EVERY`: a change soon after a rewrite waits for the next sweep
/// past it, while a retired thread's change and an export are written at
/// once.
#[test]
fn the_background_sweep_rewrites_an_archive_at_most_every_archive_every() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let busy = create(&mut store, data.path())?;
    let retired = create(&mut store, data.path())?;
    exchange(&mut store, &busy, 1)?;
    exchange(&mut store, &retired, 1)?;
    let archive = crate::store_lock::TimedMutex::new(store);
    let sweep = |archive: &crate::store_lock::TimedMutex<Store>| {
        crate::records::archive_changed_paced(
            archive,
            crate::records::ARCHIVE_EVERY,
            publish,
            &|| false,
            |_| {},
        )
    };
    let mut first = sweep(&archive)?;
    first.sort();
    let mut both = vec![busy.clone(), retired.clone()];
    both.sort();
    assert_eq!(first, both, "a first sweep writes every changed archive");

    exchange(&mut archive.lock(), &busy, 2)?;
    {
        let store = archive.lock();
        let mut thread = store.thread(&retired)?;
        thread.placement = Placement::Retired;
        store.save_thread(&thread)?;
    }
    assert_eq!(
        sweep(&archive)?,
        vec![retired.clone()],
        "the retired thread is written at once, the recent one waits"
    );
    assert_eq!(
        manifest(&archive.lock(), &busy)?["transcript"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "the waiting archive still holds what it held"
    );

    archive.lock().archive_thread(&busy)?;
    assert_eq!(
        manifest(&archive.lock(), &busy)?["transcript"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "an export writes the change at once"
    );
    assert_eq!(
        archive.lock().archive_changed()?,
        Vec::<String>::new(),
        "after the export nothing is left to write"
    );

    exchange(&mut archive.lock(), &busy, 3)?;
    archive
        .lock()
        .archived_at
        .insert(busy.clone(), Instant::now() - crate::records::ARCHIVE_EVERY);
    assert_eq!(
        sweep(&archive)?,
        vec![busy.clone()],
        "past ARCHIVE_EVERY the change is written"
    );
    Ok(())
}

/// A rewrite ends its read of the database before it publishes a file. Only
/// `transcript.jsonl` is written during the read, which is the read of the
/// transcript; the files made from it are written afterwards. So the
/// write-ahead log can be checkpointed while the rest of a large archive is
/// written: a checkpoint that must wait for every reader succeeds as each
/// file is published.
#[test]
fn an_archive_rewrite_publishes_its_files_outside_a_read_transaction() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    exchange(&mut store, &id, 1)?;
    let path = store.conn.path().map(str::to_owned).expect("a file store");
    let checkpointer = rusqlite::Connection::open(path)?;
    let busy = std::cell::RefCell::new(Vec::new());
    let written = store.archive_changed_with(|file, content| {
        let (blocked, _, _): (i64, i64, i64) =
            checkpointer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        busy.borrow_mut().push(blocked);
        publish(file, content)
    })?;
    assert_eq!(written, vec![id]);
    let busy = busy.into_inner();
    assert!(!busy.is_empty());
    assert!(
        busy.iter().all(|blocked| *blocked == 0),
        "no reader held the log as any file was published: {busy:?}"
    );
    Ok(())
}

/// A daemon's stop waits for its blocking work, and the archive sweep reads
/// a whole thread on the archive connection: on a large store with a cold page
/// cache, one thread's read can take tens of seconds, and the stop would wait
/// for it. Once the process shuts down, a read on that connection
/// ends at its next check, and a sweep whose read ends that way stops with
/// no error and writes nothing.
#[tokio::test]
async fn shutdown_ends_the_archive_sweeps_read_under_way() -> Result<()> {
    let data = tempfile::tempdir()?;
    let core = crate::projector_tests::core(data.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, data.path())?;
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
            INSERT INTO items SELECT ?1,'bulk-'||x,json_object('id','bulk-'||x,'kind','assistant','state','complete','text','x'),x FROM n",
            [&id],
        )?;
        exchange(&mut store, &id, 1)?;
        id
    };
    assert!(
        core.state.archive.lock().manifest(&id).is_ok(),
        "a read before the shutdown finishes"
    );
    // A sweep under way when the stop comes has listed its threads.
    assert!(
        core.state
            .archiver
            .lock()
            .archive_candidates()?
            .contains(&id)
    );

    core.state.agent.shutdown();
    let error = core
        .state
        .archive
        .lock()
        .manifest(&id)
        .expect_err("a read once the process shuts down ends");
    assert_eq!(
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<rusqlite::Error>())
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::OperationInterrupted),
        "{error:#}"
    );
    // The sweep reaches the thread before it sees the shutdown, as one
    // under way when the stop comes does, and its read is cut short.
    let checks = std::cell::Cell::new(0);
    let swept = crate::records::archive_changed_paced(
        &core.state.archiver,
        std::time::Duration::ZERO,
        publish,
        &|| {
            checks.set(checks.get() + 1);
            checks.get() > 1
        },
        |_| panic!("an interrupted sweep wrote nothing to pace"),
    )?;
    assert!(swept.is_empty(), "an interrupted sweep wrote {swept:?}");
    assert!(
        !core
            .state
            .archive
            .lock()
            .archive_dir(&id)
            .join("manifest.json")
            .exists(),
        "an interrupted sweep wrote no archive"
    );
    Ok(())
}

/// The background sweep rewrites archives on a connection of its own
/// (`State::archiver`): a large thread's rewrite took tens of seconds, and
/// on the shared `archive` connection every read queued behind it, such as
/// a peer's transcript read or a search. While a rewrite is under way, a
/// read on `archive` goes ahead, while an export of the thread and removing
/// its archive wait for the rewrite to finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_on_the_archive_connection_never_wait_for_the_archive_sweep() -> Result<()> {
    let data = tempfile::tempdir()?;
    let core = crate::projector_tests::core(data.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, data.path())?;
        exchange(&mut store, &id, 1)?;
        id
    };
    let (writing, rewrite_started) = std::sync::mpsc::channel();
    let (finish, finished) = std::sync::mpsc::channel::<()>();
    let sweeper = core.clone();
    let sweep = std::thread::spawn(move || {
        let writing = std::sync::Mutex::new(Some(writing));
        crate::records::archive_changed_paced(
            &sweeper.state.archiver,
            std::time::Duration::ZERO,
            |path, content| {
                if let Some(writing) = writing.lock().unwrap().take() {
                    writing.send(()).unwrap();
                    finished.recv().ok();
                }
                publish(path, content)
            },
            &|| false,
            |_| {},
        )
    });
    rewrite_started.recv()?;

    let reader = core.clone();
    let read_id = id.clone();
    let read = tokio::task::spawn_blocking(move || reader.state.archive.lock().manifest(&read_id));
    let read = tokio::time::timeout(std::time::Duration::from_secs(5), read)
        .await
        .expect("a read on the archive connection waited for the sweep's rewrite")??;
    assert_eq!(read["transcript"].as_array().map(Vec::len), Some(1));

    let exporter = core.clone();
    let exported_id = id.clone();
    let export = tokio::spawn(async move {
        crate::workflow::execute(&exporter, &exported_id, "export", json!({}), false).await
    });
    let remover = core.clone();
    let removed_id = id.clone();
    let (removed, removing) = std::sync::mpsc::channel();
    let remove = std::thread::spawn(move || {
        let directory = remover
            .state
            .archiver
            .lock()
            .forget_thread_archive(&removed_id);
        removed.send(()).unwrap();
        directory
    });
    assert!(
        removing
            .recv_timeout(std::time::Duration::from_millis(200))
            .is_err(),
        "removing the archive waits for the rewrite under way"
    );
    assert!(
        !export.is_finished(),
        "an export waits for the rewrite under way"
    );
    finish.send(())?;
    assert_eq!(sweep.join().expect("sweep")?, vec![id.clone()]);
    let directory = remove.join().expect("remove");
    assert!(directory.join("manifest.json").exists());
    export.await??;
    core.state.agent.shutdown();
    Ok(())
}

/// Gives thread `id` every kind of state that belongs to a thread's own
/// life, not its content: a turn under way, a stop with its pause and marks,
/// Stop All's interruption, everything scheduled, a caller and delegation,
/// grants, and the memory agent's flags.
/// A thread that acts for the user cannot be forked (`delegation::unpinned`).
fn unpin(store: &mut Store, id: &str) -> Result<()> {
    let mut thread = store.thread(id)?;
    thread.delegate = false;
    store.save_thread(&thread)
}

fn give_live_state(store: &mut Store, id: &str) -> Result<()> {
    let mut thread = store.thread(id)?;
    thread.status = crate::model::Status::Running;
    thread.active_turn = true;
    thread.compacting = true;
    thread.running_tools = vec!["call-1".into()];
    thread.waiting_on_tools = true;
    thread.failed_on = Some(crate::model::FailedOn::Gateway {
        base_url: "https://gateway.example".into(),
        since: "2026-01-01T00:00:00Z".into(),
        attempts: 2,
    });
    thread.dreaming = true;
    thread.queue_paused = true;
    thread.stopped_by_user = true;
    thread.stopped_by_all = true;
    thread.interrupted_by_all = true;
    thread.sleep = Some(crate::model::ThreadSleep {
        until: "2099-01-01T00:00:00Z".into(),
        reminder: "Later".into(),
        pending: false,
        tick: false,
        failures: 0,
        interval_secs: None,
    });
    thread.reminder = Some(crate::model::ThreadReminder {
        until: "2099-01-01T00:00:00Z".into(),
        text: "Remember".into(),
        failures: 0,
    });
    thread.retry = Some(crate::model::ThreadRetry {
        attempt: 1,
        max_attempts: 3,
        retry_at: "2099-01-01T00:00:00Z".into(),
        reason: "outage".into(),
        unreachable_since: None,
        rate_limited_since: None,
        provider: None,
        busy_scope: None,
    });
    thread.nudge = Some(crate::model::Nudge {
        task: "Finish the task".into(),
        due: Some("2099-01-01T00:00:00Z".into()),
        ..Default::default()
    });
    thread.persistent = Some(crate::model::Persistence::new(3600));
    thread.retire_on_idle = true;
    thread.request_id = Some("request-1".into());
    thread.peer_only = true;
    thread.delegation = Some(Delegation::Working);
    thread.delegate = true;
    thread.role = Some(crate::model::Role::Reviewer {
        author: "someone".into(),
    });
    thread.memory_agent = true;
    thread.memory_hold = true;
    thread.parent = Some("a-parent".into());
    thread.reports_to = Some("a-captain".into());
    thread.allowed = vec![
        crate::model::ApprovalRule::Edits,
        crate::model::ApprovalRule::Shell,
    ];
    thread.publication = Some(crate::model::Publication {
        name: "agent".into(),
        description: "Answers questions".into(),
        audience: vec!["@example.com".into()],
        instructions: String::new(),
    });
    thread.published = Some(crate::model::Published {
        agent: "someone/agent".into(),
        conversation: "conversation-1".into(),
        caller: crate::model::Caller {
            login: "someone@example.com".into(),
            host: "host-1".into(),
            host_name: "Laptop".into(),
        },
    });
    thread.moved_to = Some(crate::model::MovedTo {
        host: "host-2".into(),
        name: "Desktop".into(),
        at: "2026-01-01T00:00:00Z".into(),
        pending: false,
    });
    store.save_thread(&thread)?;
    Ok(())
}

/// What no copy under a new id may keep of its source's own life.
fn assert_fresh(thread: &crate::model::Thread, path: &str) {
    assert_eq!(thread.status, crate::model::Status::Idle, "{path}");
    assert!(
        !thread.active_turn
            && !thread.compacting
            && thread.running_tools.is_empty()
            && !thread.waiting_on_tools
            && thread.failed_on.is_none()
            && !thread.dreaming,
        "{path}: no turn under way"
    );
    assert!(
        !thread.stopped_by_user && !thread.stopped_by_all && !thread.interrupted_by_all,
        "{path}: no stop marks"
    );
    assert!(
        thread.sleep.is_none()
            && thread.reminder.is_none()
            && thread.retry.is_none()
            && thread.nudge.is_none()
            && thread.persistent.is_none()
            && !thread.retire_on_idle,
        "{path}: nothing scheduled"
    );
    assert!(
        thread.request_id.is_none()
            && !thread.peer_only
            && thread.parent.is_none()
            && thread.delegation.is_none()
            && !thread.delegate
            && thread.role.is_none()
            && thread.allowed.is_empty()
            && thread.reports_to.is_none(),
        "{path}: no caller, captain, delegation or grant"
    );
    assert!(
        thread.publication.is_none() && thread.published.is_none() && thread.moved_to.is_none(),
        "{path}: not published, not a teammate's conversation, not moved"
    );
    assert!(
        !thread.memory_agent && !thread.memory_hold,
        "{path}: not the memory agent"
    );
}

/// Every path that copies a thread under a new id (a whole fork, a fork at
/// a message, a fork of a fork, and an import that diverges from the local
/// copy) starts the copy with a fresh identity's state, keeping none of its
/// source's stop, queue, scheduling or ownership state.
#[test]
fn every_copy_under_a_new_id_starts_with_a_fresh_identitys_state() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    exchange(&mut store, &id, 1)?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":"ask","role":"user","content":[{"type":"input_text","text":"Ask"}]}}))?;
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":"ask","threadId":id,"kind":"user","text":"Ask","state":"complete"}}))?;
    exchange(&mut store, &id, 2)?;
    give_live_state(&mut store, &id)?;
    unpin(&mut store, &id)?;

    let whole = store.fork(&id, None)?;
    let whole = store.thread(&whole.id)?;
    assert_fresh(&whole, "a whole fork");
    assert!(!whole.queue_paused, "a whole fork: unpaused");
    assert_eq!(store.queued(Some(&whole.id))?.len(), 0, "a whole fork");

    let at = store.fork(&id, Some("ask"))?;
    let at = store.thread(&at.id)?;
    assert_fresh(&at, "a fork at a message");
    assert!(!at.queue_paused, "a fork at a message: unpaused");

    give_live_state(&mut store, &whole.id)?;
    unpin(&mut store, &whole.id)?;
    let refork = store.fork(&whole.id, None)?;
    let refork = store.thread(&refork.id)?;
    assert_fresh(&refork, "a fork of a fork");
    assert!(!refork.queue_paused, "a fork of a fork: unpaused");

    let source = store.thread(&id)?;
    assert!(
        source.stopped_by_all && source.interrupted_by_all && source.queue_paused,
        "the source keeps its own state"
    );

    // An import that diverges from the local copy becomes a new thread. It
    // is paused as every import is (`insert_manifest`), with no stop marks.
    let mut source = source;
    source.delegate = true;
    store.save_thread(&source)?;
    let mut destination = Store::open(other.path())?;
    destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    exchange(&mut destination, &id, 3)?;
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":"elsewhere","threadId":id,"kind":"assistant","text":"Elsewhere","state":"complete"}}))?;
    let (outcome, imported) = destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    assert_eq!(outcome, crate::records::Import::Forked);
    let imported = destination.thread(&imported.id)?;
    assert_fresh(&imported, "a diverging import");
    assert!(imported.queue_paused, "paused, as every import is");
    assert_eq!(destination.queued(Some(&imported.id))?.len(), 0);
    Ok(())
}

/// A thread's details list every peer event it received, oldest first,
/// consumed or not. SQLite sorts nothing to produce them: the rows come from
/// the search of `peer_inbox_pending`, which is not in `seq` order, and are
/// ordered in memory, so a long inbox writes no temporary sort file.
#[test]
fn details_list_the_peer_inbox_oldest_first_without_a_sort_in_sqlite() -> Result<()> {
    use rusqlite::StatementStatus;
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    let other = create(&mut store, data.path())?;
    // Consumed and unconsumed events interleave, among another thread's.
    let received = [(&id, 1), (&id, 0), (&other, 0), (&id, 1), (&id, 0)];
    for (n, (recipient, consumed)) in received.into_iter().enumerate() {
        store.conn.execute(
            "INSERT INTO peer_inbox(recipient,body,consumed) VALUES(?1,json_object('id',?2,'kind','message','from',?1,'text','hi'),?3)",
            rusqlite::params![recipient, format!("event-{n}"), consumed],
        )?;
    }

    let details = store.details(&id)?;
    let listed: Vec<(&str, i64)> = details["peerInbox"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["event"]["id"].as_str().unwrap(),
                entry["consumed"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("event-0", 1),
            ("event-1", 0),
            ("event-3", 1),
            ("event-4", 0)
        ]
    );

    let mut query = store.conn.prepare(crate::records::PEER_INBOX_HISTORY)?;
    let unordered: Vec<i64> = query
        .query_map([&id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(unordered.len(), 4);
    assert!(
        !unordered.is_sorted(),
        "the index's own order is by consumption first, so the test would not notice a missing sort: {unordered:?}"
    );
    assert_eq!(
        query.get_status(StatementStatus::Sort),
        0,
        "SQLite sorted the inbox"
    );
    assert_eq!(
        query.get_status(StatementStatus::FullscanStep),
        0,
        "reading one thread's inbox scanned every thread's"
    );
    Ok(())
}

#[test]
fn materialized_thread_stats_match_events_across_upgrade_backfill_and_deletes() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let a = create(&mut store, workspace_dir.path())?;
    let b = create(&mut store, workspace_dir.path())?;

    store.event(
        &json!({"threadId": a, "kind": "edit", "path": "src/a.rs", "added": 10, "removed": 3}),
    )?;
    store.event(
        &json!({"threadId": a, "kind": "edit", "path": "src/a.rs", "added": 2, "removed": 1}),
    )?;
    store.event(
        &json!({"threadId": a, "kind": "edit", "path": "src/b.rs", "added": 5, "removed": 0}),
    )?;
    store.event(&json!({"threadId": a, "kind": "edit", "added": 1, "removed": 2}))?;
    store
        .event(&json!({"threadId": a, "kind": "command", "text": "cargo check", "exitCode": 0}))?;
    store.event(&json!({"threadId": a, "kind": "command", "text": "cargo test", "exitCode": 0}))?;
    store.event(&json!({"threadId": a, "kind": "skillRead", "path": "skills/one.md"}))?;
    store.event(&json!({"threadId": a, "kind": "skillRead", "path": "skills/one.md"}))?;
    store.event(&json!({"threadId": a, "kind": "skillRead", "path": "skills/two.md"}))?;
    store.event(
        &json!({"threadId": a, "kind": "context", "breakdown": {"system": 100, "tools": 50}}),
    )?;
    store
        .event(&json!({"threadId": a, "kind": "head", "oid": "abc123", "subject": "Fix stalls"}))?;
    store.event(&json!({"threadId": a, "kind": "usage", "used": 50_000, "window": 200_000, "trigger": 150_000, "estimated": false}))?;
    store.event(&json!({"threadId": a, "kind": "usage", "used": 80_000, "window": 1_000_000, "trigger": 500_000, "estimated": true}))?;
    store.event(
        &json!({"threadId": b, "kind": "edit", "path": "src/other.rs", "added": 7, "removed": 4}),
    )?;
    store.event(&json!({"threadId": b, "kind": "compaction", "items": []}))?;
    store.event(&json!({"threadId": b, "kind": "usage", "used": 12_000, "window": 200_000, "trigger": 150_000, "estimated": true}))?;

    let stats_a = store.stats(&a)?;
    assert_eq!(stats_a["edits"], 4);
    assert_eq!(stats_a["added"], 18);
    assert_eq!(stats_a["removed"], 6);
    assert_eq!(stats_a["commands"], 2);
    assert_eq!(stats_a["compactions"], 0);
    assert_eq!(stats_a["files"], json!(["src/a.rs", "src/b.rs"]));
    assert_eq!(
        stats_a["skillsRead"],
        json!(["skills/one.md", "skills/two.md"])
    );
    assert_eq!(stats_a["context"], json!({"system": 100, "tools": 50}));
    assert_eq!(
        stats_a["head"],
        json!({"oid": "abc123", "subject": "Fix stalls"})
    );
    assert_eq!(
        stats_a["usage"],
        json!({"used": 50_000, "window": 1_000_000, "trigger": 500_000, "estimated": false})
    );

    let stats_b = store.stats(&b)?;
    assert_eq!(stats_b["compactions"], 1);
    assert_eq!(
        stats_b["usage"],
        json!({"used": 12_000, "window": 200_000, "trigger": 150_000, "estimated": true})
    );
    let activity_fresh = store.edit_activity(None)?;

    // Simulate opening an upgraded store with pre-existing events and no materialized rows.
    store.conn.execute_batch(
        "DELETE FROM thread_stats;
         DELETE FROM thread_edit_files;
         DELETE FROM thread_skills;
         DELETE FROM maintenance WHERE task='thread_stats_backfill';",
    )?;
    drop(store);

    let mut store = Store::open(data.path())?;
    let done: bool = store.conn.query_row(
        "SELECT done FROM maintenance WHERE task='thread_stats_backfill'",
        [],
        |row| row.get(0),
    )?;
    assert!(!done, "upgraded store must not block startup to backfill");
    assert_eq!(store.stats(&a)?, stats_a);
    assert_eq!(store.stats(&b)?, stats_b);
    assert_eq!(json!(store.edit_activity(None)?), json!(activity_fresh));

    // Chunked backfill processes bounded event slices and preserves concurrent live writes.
    assert!(!store.backfill_thread_stats_chunk(4)?);
    store.event(&json!({"threadId": a, "kind": "command", "text": "echo hi", "exitCode": 0}))?;
    assert_eq!(store.stats(&a)?["commands"], 3);
    while !store.backfill_thread_stats_chunk(4)? {}
    let done: bool = store.conn.query_row(
        "SELECT done FROM maintenance WHERE task='thread_stats_backfill'",
        [],
        |row| row.get(0),
    )?;
    assert!(done);
    assert_eq!(store.stats(&a)?["commands"], 3);
    assert_eq!(store.stats(&b)?, stats_b);

    // Deleting an event marks the thread dirty, falls back accurately, and chunked repair
    // via `backfill_thread_stats_chunk` / `record_ran` preserves live `compaction`,
    // `context`, `head`, and `command` updates inserted between repair chunks.
    store.conn.execute(
        "DELETE FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='command'",
        [&a],
    )?;
    assert_eq!(store.stats(&a)?["commands"], 0);
    assert_eq!(store.edit_activity(Some(&a))?[&a].edits, 4);
    assert!(!store.backfill_thread_stats_chunk(3)?);
    store.event(&json!({"threadId": a, "kind": "command", "text": "concurrent", "exitCode": 0}))?;
    store.event(&json!({"threadId": a, "kind": "compaction", "items": []}))?;
    store.event(&json!({"threadId": a, "kind": "context", "breakdown": {"system": 999}}))?;
    store
        .event(&json!({"threadId": a, "kind": "head", "oid": "new999", "subject": "Live head"}))?;
    store.record_ran()?;
    let still_dirty: bool = store.conn.query_row(
        "SELECT dirty FROM thread_stats WHERE thread_id=?1",
        [&a],
        |row| row.get(0),
    )?;
    assert!(!still_dirty);
    let repaired_a = store.stats(&a)?;
    assert_eq!(repaired_a["commands"], 1);
    assert_eq!(repaired_a["edits"], 4);
    assert_eq!(repaired_a["compactions"], 1);
    assert!(
        repaired_a["usage"].is_null(),
        "live compaction between repair chunks must not be overwritten by historical usage"
    );
    assert_eq!(repaired_a["context"], json!({"system": 999}));
    assert_eq!(
        repaired_a["head"],
        json!({"oid": "new999", "subject": "Live head"})
    );

    // Deleting the thread's rows removes its local materialized rows too.
    crate::records::delete_thread_rows(&store.conn, &b)?;
    let leftover: i64 = store.conn.query_row(
        "SELECT count(*) FROM thread_stats WHERE thread_id=?1",
        [&b],
        |row| row.get(0),
    )?;
    assert_eq!(leftover, 0);
    Ok(())
}

#[tokio::test]
async fn production_purge_removes_materialized_thread_stats_tables() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, workspace_dir.path())?;
    store.event(
        &json!({"threadId": id, "kind": "edit", "path": "src/p.rs", "added": 4, "removed": 1}),
    )?;
    store.event(&json!({"threadId": id, "kind": "skillRead", "path": "skills/p.md"}))?;
    let mut thread = store.thread(&id)?;
    thread.placement = Placement::Retired;
    store.save_thread(&thread)?;
    store.delete_thread(&id)?;

    struct SilentEvents;
    impl crate::app::Events for SilentEvents {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let install = crate::app::Install {
        root: data.path().to_path_buf(),
        resource_dir: std::path::PathBuf::new(),
        system_config_dir: std::path::PathBuf::new(),
        version: "test".into(),
    };
    let state = std::sync::Arc::new(crate::app::State::new(
        install,
        store,
        Default::default(),
        None,
    )?);
    let core = crate::app::Core::new(
        state,
        std::sync::Arc::new(SilentEvents),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    assert!(crate::purge::purge(&core, &id, 100)?);

    let store = core.state.store.lock();
    for table in ["thread_stats", "thread_edit_files", "thread_skills"] {
        let count: i64 = store.conn.query_row(
            &format!("SELECT count(*) FROM {table} WHERE thread_id=?1"),
            [&id],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0, "{table} must be empty after production purge");
    }
    Ok(())
}

#[test]
fn sqlite_stall_hot_paths_stay_submillisecond_at_scale() -> Result<()> {
    use rusqlite::{StatementStatus, params};

    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let hot = create(&mut store, workspace_dir.path())?;
    let other = create(&mut store, workspace_dir.path())?;

    // Seed 50,000 events on `hot` plus 20,000 tool items after an assistant and error item.
    store.conn.execute_batch(&format!(
        "BEGIN IMMEDIATE;
         WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<50000)
         INSERT INTO events(thread_id, body)
         SELECT '{hot}',
             CASE
                 WHEN x % 25 = 0 THEN json_object('kind','edit','path',printf('src/file_%d.rs', x % 40),'added',3,'removed',1)
                 WHEN x % 50 = 1 THEN json_object('kind','command','text','cargo check','exitCode',0)
                 WHEN x % 1000 = 2 THEN json_object('kind','compaction','items',json_array())
                 WHEN x % 100 = 3 THEN json_object('kind','usage','used',x,'window',200000,'trigger',150000,'estimated',json('false'))
                 WHEN x % 500 = 4 THEN json_object('kind','context','breakdown',json_object('system',100,'history',x))
                 WHEN x % 500 = 5 THEN json_object('kind','head','oid',printf('oid-%d',x),'subject','commit')
                 WHEN x % 250 = 6 THEN json_object('kind','skillRead','path',printf('skills/s%d.md', x % 10))
                 ELSE json_object('kind','modelItem','item',json_object('type','message','text','payload'))
             END
         FROM n;
         INSERT INTO items(thread_id, id, body, seq)
         VALUES('{hot}', 'assistant-1', json_object('id','assistant-1','threadId','{hot}','kind','assistant','state','complete','text','latest assistant reply'), 1);
         INSERT INTO items(thread_id, id, body, seq)
         VALUES('{hot}', 'error-1', json_object('id','error-1','threadId','{hot}','kind','error','state','complete','text','latest error text'), 2);
         WITH RECURSIVE n(x) AS (VALUES(3) UNION ALL SELECT x+1 FROM n WHERE x<20003)
         INSERT INTO items(thread_id, id, body, seq)
         SELECT '{hot}', printf('tool-%d', x),
             json_object('id',printf('tool-%d', x),'threadId','{hot}','kind','tool','state','complete','text',printf('tool output %0200d', x)),
             x
         FROM n;
         COMMIT;"
    ))?;
    let generation = crate::log::generation(&store.conn)?;
    let cursor = crate::log::head(&store.conn)?.0;
    store.event(&json!({"threadId": other, "kind": "status", "status": "running"}))?;

    // Verify blocking full-table indexes are NOT created on open, and that
    // materialized lookup plans use PK/seq indexes with zero full-table scans.
    for index in ["items_thread_kind_seq", "log_tbl_seq"] {
        let exists: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
            [index],
            |row| row.get(0),
        )?;
        assert!(!exists, "{index} must not be created synchronously on open");
    }
    let latest_plan: Vec<String> = store
        .conn
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT t.seq, t.dirty, i.id, json_quote(json_extract(i.body,'$.text'))
             FROM thread_latest_items AS t
             LEFT JOIN items AS i ON i.thread_id=t.thread_id AND i.id=t.item_id
             WHERE t.thread_id=?1 AND t.kind IN (?2,?3,?4,?5)",
        )?
        .query_map(
            params![&hot, "assistant", "assistant", "assistant", "assistant"],
            |row| row.get(3),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let latest_plan_joined = latest_plan.join(" | ");
    assert!(
        latest_plan_joined.contains("thread_latest_items")
            && !latest_plan_joined.contains("SCAN")
            && !latest_plan_joined.contains("TEMP B-TREE"),
        "unexpected latest_text plan: {latest_plan_joined}"
    );
    let log_threads_plan: String = store.conn.query_row(
        "EXPLAIN QUERY PLAN SELECT key, owned FROM log_threads_latest WHERE seq>?1",
        [cursor],
        |row| row.get(3),
    )?;
    assert!(
        log_threads_plan.contains("log_threads_latest_seq")
            && !log_threads_plan.contains("SCAN")
            && !log_threads_plan.contains("TEMP B-TREE"),
        "unexpected threads_since threads plan: {log_threads_plan}"
    );
    let log_items_plan: String = store.conn.query_row(
        "EXPLAIN QUERY PLAN SELECT thread_id FROM log_items_latest WHERE seq>?1",
        [cursor],
        |row| row.get(3),
    )?;
    assert!(
        log_items_plan.contains("log_items_latest_seq")
            && !log_items_plan.contains("SCAN")
            && !log_items_plan.contains("TEMP B-TREE"),
        "unexpected threads_since items plan: {log_items_plan}"
    );

    let mut latest_stmt = store.conn.prepare(
        "SELECT t.seq, t.dirty, i.id, json_quote(json_extract(i.body,'$.text'))
         FROM thread_latest_items AS t
         LEFT JOIN items AS i ON i.thread_id=t.thread_id AND i.id=t.item_id
         WHERE t.thread_id=?1 AND t.kind IN (?2,?3,?4,?5)",
    )?;
    let (_, _, _, quoted): (i64, i64, Option<String>, Option<String>) = latest_stmt.query_row(
        params![&hot, "assistant", "assistant", "assistant", "assistant"],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    assert_eq!(quoted.as_deref(), Some("\"latest assistant reply\""));
    assert_eq!(latest_stmt.get_status(StatementStatus::FullscanStep), 0);
    assert_eq!(latest_stmt.get_status(StatementStatus::Sort), 0);
    assert!(latest_stmt.get_status(StatementStatus::VmStep) < 100);

    // Measure before (unindexed/events-scan baseline) vs after (materialized/indexed).
    let baseline_stats_start = Instant::now();
    let _: i64 = store.conn.query_row(
        "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='edit'",
        [&hot],
        |row| row.get(0),
    )?;
    let _: i64 = store.conn.query_row(
        "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='command'",
        [&hot],
        |row| row.get(0),
    )?;
    let _: Option<String> = store
        .conn
        .query_row(
            "SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='head' ORDER BY seq DESC LIMIT 1",
            [&hot],
            |row| row.get(0),
        )
        .ok();
    let baseline_stats = baseline_stats_start.elapsed();

    let after_stats_start = Instant::now();
    let stats = store.stats(&hot)?;
    let after_stats = after_stats_start.elapsed();
    assert_eq!(stats["edits"], 2000);
    assert_eq!(stats["commands"], 1000);
    assert_eq!(stats["compactions"], 50);

    let baseline_activity_start = Instant::now();
    let _: Vec<(String, i64)> = store
        .conn
        .prepare(
            "SELECT thread_id, count(*) FROM events WHERE json_extract(body,'$.kind')='edit' GROUP BY thread_id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let baseline_activity = baseline_activity_start.elapsed();

    let after_activity_start = Instant::now();
    let activity = store.edit_activity(None)?;
    let after_activity = after_activity_start.elapsed();
    assert_eq!(activity[&hot].edits, 2000);

    let baseline_latest_start = Instant::now();
    let _: Option<String> = store
        .conn
        .query_row(
            "SELECT json_quote(json_extract(body,'$.text')) FROM items INDEXED BY items_thread_seq WHERE thread_id=?1 AND json_extract(body,'$.kind')='assistant' ORDER BY seq DESC LIMIT 1",
            [&hot],
            |row| row.get(0),
        )
        .ok();
    let baseline_latest = baseline_latest_start.elapsed();

    let after_latest_start = Instant::now();
    let latest = store.latest_text(&hot, &["assistant"])?;
    let after_latest = after_latest_start.elapsed();
    assert_eq!(latest.as_deref(), Some("latest assistant reply"));
    assert_eq!(
        store.latest_text(&hot, &["error"])?.as_deref(),
        Some("latest error text")
    );

    let after_since_start = Instant::now();
    let since = store
        .threads_since(&generation, cursor, &[], 1_000_000, usize::MAX)?
        .expect("cursor in window");
    let after_since = after_since_start.elapsed();
    assert!(since.threads.iter().any(|t| t.id == other));

    eprintln!(
        "sqlite-stalls bench (50k events, 20k tool items): stats {:?} -> {:?}, edit_activity(None) {:?} -> {:?}, latest_text {:?} -> {:?}, threads_since {:?}",
        baseline_stats,
        after_stats,
        baseline_activity,
        after_activity,
        baseline_latest,
        after_latest,
        after_since
    );
    Ok(())
}

#[test]
fn wal_checkpoint_runs_off_the_write_path_and_releases_store_lock() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let exclusive = crate::store::Exclusive::acquire(data.path(), "wal-checkpoint-test")?;
    let mut store = Store::open_locked(data.path(), crate::store::StoreLock::new(exclusive))?;
    let id = create(&mut store, workspace_dir.path())?;

    let autocheckpoint: i64 = store
        .conn
        .query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))?;
    assert_eq!(
        autocheckpoint, 0,
        "write connection must disable sync autocheckpoint"
    );

    // Hold a reader snapshot so the first background PASSIVE checkpoint hits busy.
    let reader = store.archive_reader()?;
    reader
        .conn
        .execute_batch("BEGIN DEFERRED; SELECT count(*) FROM threads;")?;

    // Commit >1,200 WAL pages across separate commits (crossing CHECKPOINT_PAGES = 1000).
    let payload = "x".repeat(64 * 1024);
    let mut max_commit = std::time::Duration::ZERO;
    for i in 0..90 {
        let started = Instant::now();
        store.event(&json!({
            "threadId": id,
            "kind": "modelItem",
            "item": {"type": "message", "id": format!("m-{i}"), "role": "assistant", "content": [{"type": "output_text", "text": payload}]}
        }))?;
        max_commit = max_commit.max(started.elapsed());
    }
    eprintln!("wal-checkpoint bench (90 x 64KiB commits): max_commit={max_commit:?}");

    // Wait until the worker observes at least one partial/busy checkpoint while
    // the reader pins older WAL frames, then release the reader and verify full
    // completion with zero additional writes.
    let wait_partial = Instant::now() + std::time::Duration::from_secs(5);
    while Instant::now() < wait_partial && store.background_incomplete_checkpoints() == 0 {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        store.background_incomplete_checkpoints() > 0,
        "background checkpointer must observe a partial/busy checkpoint while reader pins WAL"
    );
    let before_checkpoints = store.background_checkpoints();
    reader.conn.execute_batch("COMMIT;")?;
    drop(reader);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while Instant::now() < deadline && store.background_checkpoints() == before_checkpoints {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        store.background_checkpoints() > before_checkpoints,
        "background checkpointer must recover from partial/busy and finish checkpointing with no further writes"
    );

    // Drop the store and verify the background checkpointer releases the exclusive store lock.
    drop(store);
    let reacquired = crate::store::Exclusive::acquire(data.path(), "after-drop")?;
    drop(reacquired);
    Ok(())
}

#[tokio::test]
async fn online_latest_items_and_log_backfill_resume_across_restart_and_handle_live_writes()
-> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let (t1, t2, cursor_mid) = {
        let mut store = Store::open(data.path())?;
        let t1 = create(&mut store, workspace_dir.path())?;
        let t2 = create(&mut store, workspace_dir.path())?;
        for seq in 1..=30_i64 {
            let kind = match seq % 5 {
                0 => "assistant",
                1 => "question",
                2 => "approval",
                3 => "error",
                _ => "tool",
            };
            let tid = if seq % 2 == 0 { &t1 } else { &t2 };
            store.conn.execute(
                "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, ?2, ?3, ?4)",
                rusqlite::params![
                    tid,
                    format!("hist-{seq}"),
                    json!({
                        "id": format!("hist-{seq}"),
                        "threadId": tid,
                        "kind": kind,
                        "state": "complete",
                        "text": format!("{kind}-text-{seq}")
                    })
                    .to_string(),
                    seq
                ],
            )?;
        }
        let mid = crate::log::head(&store.conn)?.0 / 2;
        store.event(&json!({"threadId": t1, "kind": "status", "status": "idle"}))?;

        // Simulate upgrading from a pre-backfill database: strip the new local
        // tables, triggers, and maintenance markers so Store::open must seed
        // online backfills without building blocking full-table indexes.
        store.conn.execute_batch(
            "DROP TRIGGER IF EXISTS thread_latest_items_insert;
             DROP TRIGGER IF EXISTS thread_latest_items_update;
             DROP TRIGGER IF EXISTS thread_latest_items_delete;
             DROP TABLE IF EXISTS thread_latest_items;
             DROP TRIGGER IF EXISTS log_threads_latest_insert;
             DROP TRIGGER IF EXISTS log_items_latest_insert;
             DROP TRIGGER IF EXISTS log_latest_forget;
             DROP TABLE IF EXISTS log_threads_latest;
             DROP TABLE IF EXISTS log_items_latest;
             DROP INDEX IF EXISTS items_thread_kind_seq;
             DROP INDEX IF EXISTS log_tbl_seq;
             DELETE FROM maintenance WHERE task IN ('thread_latest_items_backfill','log_latest_backfill','thread_stats_backfill');
             UPDATE log_self SET schema='pre-online-backfill';",
        )?;
        (t1, t2, mid)
    };

    // First reopen: blocking indexes must not be created; backfills start at done=0.
    let mut store = Store::open(data.path())?;
    for index in ["items_thread_kind_seq", "log_tbl_seq"] {
        let exists: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
            [index],
            |row| row.get(0),
        )?;
        assert!(!exists, "{index} must not be created on upgrade open");
    }
    let items_done: bool = store.conn.query_row(
        "SELECT done FROM maintenance WHERE task='thread_latest_items_backfill'",
        [],
        |row| row.get(0),
    )?;
    let log_done: bool = store.conn.query_row(
        "SELECT done FROM maintenance WHERE task='log_latest_backfill'",
        [],
        |row| row.get(0),
    )?;
    assert!(!items_done && !log_done);

    // Fallback queries before backfill completes must match ground truth.
    assert_eq!(
        store.latest_text(&t1, &["assistant"])?.as_deref(),
        Some("assistant-text-30")
    );
    assert_eq!(
        store.latest_text(&t2, &["error"])?.as_deref(),
        Some("error-text-23")
    );
    let generation = crate::log::generation(&store.conn)?;
    let before_since = store
        .threads_since(&generation, cursor_mid, &[], 1_000_000, usize::MAX)?
        .expect("cursor in window");

    // Advance only partial chunks, record mid-flight cursors, perform live writes
    // and deletes, then simulate crash/restart by dropping and reopening Store.
    assert!(!store.backfill_latest_items_chunk(5)?);
    assert!(!store.backfill_log_latest_chunk(5)?);
    let mid_items_through: i64 = store.conn.query_row(
        "SELECT through FROM maintenance WHERE task='thread_latest_items_backfill'",
        [],
        |row| row.get(0),
    )?;
    let mid_log_through: i64 = store.conn.query_row(
        "SELECT through FROM maintenance WHERE task='log_latest_backfill'",
        [],
        |row| row.get(0),
    )?;
    assert!(mid_items_through > 0 && mid_log_through > 0);

    // Live insert on t1 + delete of latest error on t2 while backfill is paused.
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'live-asst', ?2, 100)",
        rusqlite::params![
            &t1,
            json!({
                "id": "live-asst",
                "threadId": t1,
                "kind": "assistant",
                "state": "complete",
                "text": "live-reply-100"
            })
            .to_string()
        ],
    )?;
    store.conn.execute(
        "DELETE FROM items WHERE thread_id=?1 AND id='hist-23'",
        [&t2],
    )?;
    drop(store);

    // Reopen after crash: cursors must NOT reset.
    let store = Store::open(data.path())?;
    let resumed_items_through: i64 = store.conn.query_row(
        "SELECT through FROM maintenance WHERE task='thread_latest_items_backfill'",
        [],
        |row| row.get(0),
    )?;
    let resumed_log_through: i64 = store.conn.query_row(
        "SELECT through FROM maintenance WHERE task='log_latest_backfill'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(resumed_items_through, mid_items_through);
    assert_eq!(resumed_log_through, mid_log_through);

    // Finish online backfill via the production background worker (`Core` + reader + lock_fair).
    struct SilentTestEvents;
    impl crate::app::Events for SilentTestEvents {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let install = crate::app::Install {
        root: data.path().to_path_buf(),
        resource_dir: std::path::PathBuf::new(),
        system_config_dir: std::path::PathBuf::new(),
        version: "test".into(),
    };
    let state = std::sync::Arc::new(crate::app::State::new(
        install,
        store,
        Default::default(),
        None,
    )?);
    let core = crate::app::Core::new(
        state,
        std::sync::Arc::new(SilentTestEvents),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    let report = crate::app::backfill_online_indexes(&core).await?;
    assert!(report.log_latest_chunks > 0);
    assert!(report.latest_items_chunks > 0);

    let store = core.state.store.lock();
    assert!(store.thread_latest_items_global_done()?);
    assert!(crate::log::latest_backfill_done(&store.conn)?);
    assert_eq!(
        store.latest_text(&t1, &["assistant"])?.as_deref(),
        Some("live-reply-100")
    );
    // hist-23 was deleted mid-backfill; latest error on t2 must fall back to hist-13.
    assert_eq!(
        store.latest_text(&t2, &["error"])?.as_deref(),
        Some("error-text-13")
    );
    let after_since = store
        .threads_since(&generation, cursor_mid, &[], 1_000_000, usize::MAX)?
        .expect("cursor in window");
    let before_tids: std::collections::BTreeSet<_> =
        before_since.threads.iter().map(|t| t.id.as_str()).collect();
    let after_tids: std::collections::BTreeSet<_> =
        after_since.threads.iter().map(|t| t.id.as_str()).collect();
    assert!(before_tids.is_subset(&after_tids));
    assert!(after_since.item_changed.contains(&t1));
    assert!(after_since.item_changed.contains(&t2));
    Ok(())
}

#[tokio::test]
async fn property_fallback_and_materialized_paths_match_across_mutations() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let threads: Vec<String> = (0..6)
        .map(|_| create(&mut store, workspace_dir.path()))
        .collect::<Result<_>>()?;

    struct SilentTestEvents;
    impl crate::app::Events for SilentTestEvents {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let install = crate::app::Install {
        root: data.path().to_path_buf(),
        resource_dir: std::path::PathBuf::new(),
        system_config_dir: std::path::PathBuf::new(),
        version: "test".into(),
    };
    let state = std::sync::Arc::new(crate::app::State::new(
        install,
        store,
        Default::default(),
        None,
    )?);
    let core = crate::app::Core::new(
        state,
        std::sync::Arc::new(SilentTestEvents),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );

    let mut rng: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_u64 = || {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng
    };
    let kinds = ["assistant", "question", "approval", "error", "tool", "user"];
    let mut live_items: Vec<(String, String, String, i64)> = Vec::new();
    let mut next_seq = 10_i64;
    let mut item_counter = 0_u64;
    let mut now_ts = 1_700_000_000_i64;

    let check_invariants = |store: &Store, threads: &[String]| -> Result<()> {
        let subsets: &[&[&str]] = &[
            &["assistant"],
            &["question", "approval"],
            &["error"],
            &["assistant", "error"],
            &["assistant", "question", "approval", "error"],
            &["user"],
        ];
        for tid in threads {
            for subset in subsets {
                let mat = store.latest_text(tid, subset)?;
                let raw = store.latest_text_from_items(tid, subset)?;
                assert_eq!(
                    mat, raw,
                    "latest_text mismatch for thread={tid} kinds={subset:?}"
                );
            }
        }
        let snapshot = store.conn.unchecked_transaction()?;
        let head = crate::log::head(&snapshot)?.0;
        let min_seq: i64 =
            snapshot.query_row("SELECT coalesce(min(seq), 0) FROM log", [], |r| r.get(0))?;
        let min_cursor = (min_seq - 1).max(0);
        let cursors = [
            min_cursor,
            (min_cursor + head) / 2,
            head.saturating_sub(1),
            head,
        ];
        for after in cursors {
            let mat = Store::threads_since_changes(&snapshot, after, true)?;
            let raw = Store::threads_since_changes(&snapshot, after, false)?;
            let mat_t: std::collections::BTreeMap<_, _> = mat.changed.into_iter().collect();
            let raw_t: std::collections::BTreeMap<_, _> = raw.changed.into_iter().collect();
            let mat_i: std::collections::BTreeSet<_> = mat.item_changed.into_iter().collect();
            let raw_i: std::collections::BTreeSet<_> = raw.item_changed.into_iter().collect();
            assert_eq!(
                mat_t, raw_t,
                "threads_since threads mismatch at after={after}"
            );
            assert_eq!(
                mat_i, raw_i,
                "threads_since items mismatch at after={after}"
            );
        }
        Ok(())
    };

    for step in 0..220 {
        let op = next_u64() % 100;
        if op < 45 {
            // Insert item (including occasional out-of-order seq like replica catch-up).
            let tid = threads[(next_u64() as usize) % threads.len()].clone();
            let kind = kinds[(next_u64() as usize) % kinds.len()];
            item_counter += 1;
            let id = format!("prop-{item_counter}");
            let seq = if next_u64() % 5 == 0 {
                // Out-of-order lower seq.
                ((next_u64() % next_seq.max(1) as u64) as i64).max(1)
            } else {
                next_seq += 1;
                next_seq
            };
            let body = json!({
                "id": id,
                "threadId": tid,
                "kind": kind,
                "state": "running",
                "text": format!("v-{step}-{kind}-{seq}")
            })
            .to_string();
            core.state.store.lock().conn.execute(
                "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, ?2, ?3, ?4)",
                rusqlite::params![&tid, &id, body, seq],
            )?;
            live_items.push((tid, id, kind.to_owned(), seq));
        } else if op < 65 && !live_items.is_empty() {
            // Streaming body-only update (must keep dirty=0 and reflect new text immediately).
            let idx = (next_u64() as usize) % live_items.len();
            let (tid, id, kind, _) = &live_items[idx];
            let store = core.state.store.lock();
            store.conn.execute(
                "UPDATE items SET body=json_set(body,'$.text',?3) WHERE thread_id=?1 AND id=?2",
                rusqlite::params![tid, id, format!("stream-{step}-{kind}")],
            )?;
        } else if op < 75 && !live_items.is_empty() {
            // Re-sequence item (fires thread_latest_items_update).
            let idx = (next_u64() as usize) % live_items.len();
            next_seq += 1;
            let new_seq = if next_u64() % 2 == 0 { next_seq } else { 1 };
            let (tid, id, _, seq) = &mut live_items[idx];
            *seq = new_seq;
            core.state.store.lock().conn.execute(
                "UPDATE items SET seq=?3 WHERE thread_id=?1 AND id=?2",
                rusqlite::params![tid.as_str(), id.as_str(), new_seq],
            )?;
        } else if op < 87 && !live_items.is_empty() {
            // Delete item (exercises dirty flag + fallback + repair).
            let idx = (next_u64() as usize) % live_items.len();
            let (tid, id, _, _) = live_items.swap_remove(idx);
            core.state.store.lock().conn.execute(
                "DELETE FROM items WHERE thread_id=?1 AND id=?2",
                rusqlite::params![tid, id],
            )?;
        } else if op < 92 && !live_items.is_empty() {
            // INSERT OR REPLACE (same key, potentially lower seq).
            let idx = (next_u64() as usize) % live_items.len();
            let (tid, id, kind, seq) = &mut live_items[idx];
            *seq = (*seq - 3).max(1);
            let body = json!({
                "id": id,
                "threadId": tid,
                "kind": kind,
                "state": "complete",
                "text": format!("replaced-{step}")
            })
            .to_string();
            core.state.store.lock().conn.execute(
                "INSERT OR REPLACE INTO items(thread_id, id, body, seq) VALUES(?1, ?2, ?3, ?4)",
                rusqlite::params![tid.as_str(), id.as_str(), body, *seq],
            )?;
        } else if op < 96 {
            // Prune aged log entries.
            let store = core.state.store.lock();
            crate::log::mark(&store.conn, now_ts)?;
            now_ts += crate::log::KEEP + 7200;
            crate::log::prune(&store.conn, now_ts, 50)?;
        } else if op < 98 {
            // Forget log (generation reset via log_latest_forget trigger).
            let store = core.state.store.lock();
            crate::log::forget(&store.conn)?;
        } else {
            // Touch thread row so log_threads_latest tracks thread updates too.
            let tid = &threads[(next_u64() as usize) % threads.len()];
            core.state
                .store
                .lock()
                .event(&json!({"threadId": tid, "kind": "status", "status": "idle"}))?;
        }

        // Verify parity BEFORE dirty repair runs (fallback + live triggers).
        {
            let store = core.state.store.lock();
            check_invariants(&store, &threads)?;
        }
        // Periodically drain dirty rows via the background reader-offloaded
        // repair loop and re-verify parity.
        if step % 7 == 0 {
            crate::app::repair_dirty_latest_items(&core, 64).await?;
            let store = core.state.store.lock();
            check_invariants(&store, &threads)?;
        }
    }

    // Exercise deleted-thread purge and verify thread_latest_items is emptied too.
    let doomed = threads[0].clone();
    {
        let mut store = core.state.store.lock();
        let mut thread = store.thread(&doomed)?;
        thread.placement = Placement::Retired;
        store.save_thread(&thread)?;
        store.delete_thread(&doomed)?;
    }
    assert!(crate::purge::purge(&core, &doomed, 100)?);
    {
        let store = core.state.store.lock();
        let remaining: i64 = store.conn.query_row(
            "SELECT count(*) FROM thread_latest_items WHERE thread_id=?1",
            [&doomed],
            |row| row.get(0),
        )?;
        assert_eq!(remaining, 0, "purge must clear thread_latest_items");
        check_invariants(&store, &threads)?;
    }
    Ok(())
}

#[tokio::test]
async fn rollback_to_older_build_and_roll_forward_stays_consistent() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;

    // Phase 1: new build opens DB with pre-existing rows and completes only PARTIAL backfill.
    let (t1, t2, t_deleted) = {
        let mut store = Store::open(data.path())?;
        let t1 = create(&mut store, workspace_dir.path())?;
        let t2 = create(&mut store, workspace_dir.path())?;
        let t_deleted = create(&mut store, workspace_dir.path())?;
        for seq in 1..=12_i64 {
            for (tid, label) in [(&t1, "t1"), (&t2, "t2"), (&t_deleted, "del")] {
                store.conn.execute(
                    "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, ?2, ?3, ?4)",
                    rusqlite::params![
                        tid,
                        format!("{label}-{seq}"),
                        json!({
                            "id": format!("{label}-{seq}"),
                            "threadId": tid,
                            "kind": "assistant",
                            "state": "complete",
                            "text": format!("{label}-asst-{seq}")
                        })
                        .to_string(),
                        seq
                    ],
                )?;
            }
        }
        // Reset markers so backfill starts from scratch, then advance only 1 small chunk.
        store.conn.execute_batch(
            "DELETE FROM thread_latest_items;
             DELETE FROM log_threads_latest;
             DELETE FROM log_items_latest;
             DELETE FROM maintenance WHERE task IN ('thread_latest_items_backfill','log_latest_backfill');",
        )?;
        drop(store);
        let mut store = Store::open(data.path())?;
        assert!(!store.backfill_latest_items_chunk(4)?);
        assert!(!store.backfill_log_latest_chunk(4)?);
        (t1, t2, t_deleted)
    };

    // Phase 2: simulate rolling BACK to a supported older build (running its
    // startup schema/migration/cleanup DDL plus live writes, deletes, thread
    // deletion, and log::forget) with PRAGMA foreign_keys=ON and zero knowledge
    // of `thread_latest_items`, `log_threads_latest`, or `log_items_latest`.
    {
        let old_conn = rusqlite::Connection::open(data.path().join("threads.sqlite"))?;
        old_conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS items(thread_id TEXT REFERENCES threads(id), id TEXT, body TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY(thread_id,id));
             CREATE INDEX IF NOT EXISTS items_thread_seq ON items(thread_id,seq);
             CREATE INDEX IF NOT EXISTS items_running_messages ON items(thread_id) WHERE json_extract(body,'$.kind') IN ('reasoning','assistant') AND json_extract(body,'$.state')='running';
             CREATE INDEX IF NOT EXISTS events_kind_thread ON events(json_extract(body,'$.kind'),thread_id);
             CREATE TABLE IF NOT EXISTS log(seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT NOT NULL, key TEXT NOT NULL, thread_id TEXT, owned INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS log_owned ON log(seq) WHERE owned;
             CREATE INDEX IF NOT EXISTS log_thread ON log(thread_id, seq);
             CREATE TABLE IF NOT EXISTS maintenance(task TEXT PRIMARY KEY, through INTEGER NOT NULL, done INTEGER NOT NULL);",
        )?;
        let user_version: i64 = old_conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        assert_eq!(user_version, 2, "older builds require user_version == 2");
        // Older build's log::schema() fingerprint differs and updates log_self.schema
        // without touching triggers on `log` itself; startup cleanups also run cleanly.
        old_conn.execute("UPDATE log_self SET schema='older-build-fingerprint'", [])?;
        old_conn.execute(
            "UPDATE items SET body=json_set(body,'$.state','complete')
             WHERE json_extract(body,'$.kind') IN ('reasoning','assistant') AND json_extract(body,'$.state')='running'",
            [],
        )?;
        old_conn.execute(
            "DELETE FROM events WHERE json_extract(body,'$.kind')='raw'",
            [],
        )?;
        // Older build inserts a newer assistant item on t1.
        old_conn.execute(
            "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'old-build-item', ?2, 50)",
            rusqlite::params![
                &t1,
                json!({
                    "id": "old-build-item",
                    "threadId": t1,
                    "kind": "assistant",
                    "state": "complete",
                    "text": "written-while-rolled-back"
                })
                .to_string()
            ],
        )?;
        // Older build deletes the newest item on t2.
        old_conn.execute("DELETE FROM items WHERE thread_id=?1 AND id='t2-12'", [&t2])?;
        // Older build deletes thread `t_deleted` without touching our new tables
        // (proving no foreign-key failure on threads(id)).
        old_conn.execute("DELETE FROM items WHERE thread_id=?1", [&t_deleted])?;
        old_conn.execute("DELETE FROM events WHERE thread_id=?1", [&t_deleted])?;
        old_conn.execute("DELETE FROM journal WHERE thread_id=?1", [&t_deleted])?;
        old_conn.execute("DELETE FROM workspaces WHERE thread_id=?1", [&t_deleted])?;
        old_conn.execute("DELETE FROM threads WHERE id=?1", [&t_deleted])?;
        // Older build runs log::forget() (DELETE FROM log + generation bump).
        old_conn.execute("DELETE FROM log", [])?;
        old_conn.execute("UPDATE log_self SET generation='old-build-gen'", [])?;
        // Older build writes a thread update after forget().
        old_conn.execute(
            "UPDATE threads SET body=json_set(body,'$.title','Edited on old build') WHERE id=?1",
            [&t1],
        )?;
    }

    // Phase 3: roll FORWARD again to the new build; backfill must resume,
    // repair dirty rows, and match ground truth on both latest_text and threads_since.
    struct SilentTestEvents;
    impl crate::app::Events for SilentTestEvents {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let store = Store::open(data.path())?;
    let install = crate::app::Install {
        root: data.path().to_path_buf(),
        resource_dir: std::path::PathBuf::new(),
        system_config_dir: std::path::PathBuf::new(),
        version: "test".into(),
    };
    let state = std::sync::Arc::new(crate::app::State::new(
        install,
        store,
        Default::default(),
        None,
    )?);
    let core = crate::app::Core::new(
        state,
        std::sync::Arc::new(SilentTestEvents),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    crate::app::backfill_online_indexes(&core).await?;

    let store = core.state.store.lock();
    assert!(store.thread_latest_items_global_done()?);
    assert!(crate::log::latest_backfill_done(&store.conn)?);
    assert_eq!(
        store.latest_text(&t1, &["assistant"])?.as_deref(),
        Some("written-while-rolled-back")
    );
    assert_eq!(
        store.latest_text(&t2, &["assistant"])?.as_deref(),
        Some("t2-asst-11")
    );
    assert_eq!(store.latest_text(&t_deleted, &["assistant"])?, None);
    let stale_deleted_rows: i64 = store.conn.query_row(
        "SELECT count(*) FROM thread_latest_items WHERE thread_id=?1",
        [&t_deleted],
        |row| row.get(0),
    )?;
    assert_eq!(
        stale_deleted_rows, 0,
        "dirty repair must remove deleted thread's stale row"
    );

    let generation = crate::log::generation(&store.conn)?;
    assert_eq!(generation, "old-build-gen");
    let min_seq: i64 = store
        .conn
        .query_row("SELECT coalesce(min(seq), 1) FROM log", [], |r| r.get(0))?;
    let since = store
        .threads_since(&generation, min_seq - 1, &[], 1_000_000, usize::MAX)?
        .expect("cursor in window after old-build forget");
    assert!(since.threads.iter().any(|t| t.id == t1));
    assert!(!since.threads.iter().any(|t| t.id == t2));
    Ok(())
}

#[test]
fn preexisting_fallback_indexes_are_preserved_and_used_during_backfill() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let tid = {
        let mut store = Store::open(data.path())?;
        let tid = create(&mut store, workspace_dir.path())?;
        store.conn.execute(
            "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'a1', ?2, 1)",
            rusqlite::params![
                &tid,
                json!({
                    "id": "a1",
                    "threadId": tid,
                    "kind": "assistant",
                    "state": "complete",
                    "text": "from-preexisting-index-db"
                })
                .to_string()
            ],
        )?;
        // Simulate a database that already created the fallback indexes.
        store.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS items_thread_kind_seq
                ON items(thread_id, json_extract(body,'$.kind'), seq)
                WHERE json_extract(body,'$.kind') IN ('assistant','question','approval','error');
             CREATE INDEX IF NOT EXISTS log_tbl_seq ON log(tbl, seq);
             DELETE FROM thread_latest_items;
             DELETE FROM log_threads_latest;
             DELETE FROM log_items_latest;
             DELETE FROM maintenance WHERE task IN ('thread_latest_items_backfill','log_latest_backfill');",
        )?;
        tid
    };

    let mut store = Store::open(data.path())?;
    for index in ["items_thread_kind_seq", "log_tbl_seq"] {
        let exists: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
            [index],
            |row| row.get(0),
        )?;
        assert!(exists, "startup must never drop pre-existing {index}");
    }
    // Before backfill completes, fallback uses pre-existing index cleanly.
    assert!(!store.thread_latest_items_global_done()?);
    assert_eq!(
        store.latest_text(&tid, &["assistant"])?.as_deref(),
        Some("from-preexisting-index-db")
    );
    // After backfill completes, materialized tables serve the same exact result.
    while !store.backfill_latest_items_chunk(100)? {}
    while !store.backfill_log_latest_chunk(100)? {}
    assert_eq!(
        store.latest_text(&tid, &["assistant"])?.as_deref(),
        Some("from-preexisting-index-db")
    );
    Ok(())
}

#[test]
fn dirty_latest_item_repair_rejects_aba_reused_dirty_counter() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let t1 = create(&mut store, workspace_dir.path())?;
    let t2 = create(&mut store, workspace_dir.path())?;

    let insert_asst = |store: &Store, tid: &str, id: &str, seq: i64, text: &str| -> Result<()> {
        store.conn.execute(
            "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, ?2, ?3, ?4)",
            rusqlite::params![
                tid,
                id,
                json!({
                    "id": id,
                    "threadId": tid,
                    "kind": "assistant",
                    "state": "complete",
                    "text": text
                })
                .to_string(),
                seq
            ],
        )?;
        Ok(())
    };

    // Variant A (Some(latest) ABA): dirty transitions 1 -> 0 -> 1 while a stale
    // reader snapshot holds (A, seq=10, dirty=1, rev=R1).
    insert_asst(&store, &t1, "a1", 10, "stale-A")?;
    insert_asst(&store, &t1, "b1", 20, "deleted-B")?;
    store
        .conn
        .execute("DELETE FROM items WHERE thread_id=?1 AND id='b1'", [&t1])?;
    let reader = store.archive_reader()?;
    let stale_repair =
        crate::records::read_dirty_latest_item(&reader.conn)?.expect("dirty row for t1");
    assert_eq!(stale_repair.thread_id, t1);
    assert_eq!(stale_repair.dirty_snap, 1);
    assert_eq!(stale_repair.latest, Some(("a1".to_owned(), 10)));

    // Another repair clears dirty -> 0, then live writes insert C(30) and D(40),
    // and delete D so `dirty` returns to 1 (same integer counter, fresh `rev`).
    assert!(crate::records::apply_dirty_latest_item(
        &mut store.conn,
        &stale_repair
    )?);
    insert_asst(&store, &t1, "c1", 30, "live-C")?;
    insert_asst(&store, &t1, "d1", 40, "deleted-D")?;
    store
        .conn
        .execute("DELETE FROM items WHERE thread_id=?1 AND id='d1'", [&t1])?;
    let dirty_now: i64 = store.conn.query_row(
        "SELECT dirty FROM thread_latest_items WHERE thread_id=?1 AND kind='assistant'",
        [&t1],
        |row| row.get(0),
    )?;
    assert_eq!(dirty_now, 1, "dirty counter must have cycled back to 1");

    // Stale repair MUST be rejected by `rev` CAS and must not overwrite with stale A.
    assert!(
        !crate::records::apply_dirty_latest_item(&mut store.conn, &stale_repair)?,
        "stale ABA repair must be rejected"
    );
    assert_eq!(
        store.latest_text(&t1, &["assistant"])?.as_deref(),
        Some("live-C")
    );
    // Fresh repair succeeds and installs live-C cleanly.
    let fresh_repair =
        crate::records::read_dirty_latest_item(&reader.conn)?.expect("fresh repair for t1");
    assert!(crate::records::apply_dirty_latest_item(
        &mut store.conn,
        &fresh_repair
    )?);
    assert_eq!(
        store.latest_text(&t1, &["assistant"])?.as_deref(),
        Some("live-C")
    );

    // Variant B (None delete-and-reinsert ABA): row is deleted by repair #1,
    // recreated by live writes, and dirtied back to dirty=1; stale None repair
    // must NOT delete the newly created row.
    insert_asst(&store, &t2, "x1", 10, "only-X")?;
    store
        .conn
        .execute("DELETE FROM items WHERE thread_id=?1 AND id='x1'", [&t2])?;
    let stale_none =
        crate::records::read_dirty_latest_item(&reader.conn)?.expect("dirty empty row for t2");
    assert_eq!(stale_none.thread_id, t2);
    assert_eq!(stale_none.dirty_snap, 1);
    assert_eq!(stale_none.latest, None);

    assert!(crate::records::apply_dirty_latest_item(
        &mut store.conn,
        &stale_none
    )?);
    insert_asst(&store, &t2, "y1", 20, "live-Y")?;
    insert_asst(&store, &t2, "z1", 30, "deleted-Z")?;
    store
        .conn
        .execute("DELETE FROM items WHERE thread_id=?1 AND id='z1'", [&t2])?;
    assert!(
        !crate::records::apply_dirty_latest_item(&mut store.conn, &stale_none)?,
        "stale delete repair must not delete recreated row"
    );
    let row_exists: bool = store.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM thread_latest_items WHERE thread_id=?1 AND kind='assistant')",
        [&t2],
        |row| row.get(0),
    )?;
    assert!(row_exists);
    assert_eq!(
        store.latest_text(&t2, &["assistant"])?.as_deref(),
        Some("live-Y")
    );
    Ok(())
}

#[tokio::test]
async fn backfill_chunk_commit_does_not_resurrect_purged_or_soft_deleted_thread() -> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let alive = create(&mut store, workspace_dir.path())?;
    let doomed = create(&mut store, workspace_dir.path())?;

    for (tid, id, text) in [
        (&alive, "a1", "alive-reply"),
        (&doomed, "d1", "doomed-reply"),
    ] {
        store.conn.execute(
            "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, ?2, ?3, 1)",
            rusqlite::params![
                tid,
                id,
                json!({
                    "id": id,
                    "threadId": tid,
                    "kind": "assistant",
                    "state": "complete",
                    "text": text
                })
                .to_string()
            ],
        )?;
    }
    // Reset backfill marker to simulate an upgrade scan in flight.
    store.conn.execute_batch(
        "DELETE FROM thread_latest_items;
         INSERT INTO maintenance(task, through, done) VALUES('thread_latest_items_backfill', 0, 0)
         ON CONFLICT(task) DO UPDATE SET through=0, done=0;",
    )?;

    struct SilentTestEvents;
    impl crate::app::Events for SilentTestEvents {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let install = crate::app::Install {
        root: data.path().to_path_buf(),
        resource_dir: std::path::PathBuf::new(),
        system_config_dir: std::path::PathBuf::new(),
        version: "test".into(),
    };
    let state = std::sync::Arc::new(crate::app::State::new(
        install,
        store,
        Default::default(),
        None,
    )?);
    let core = crate::app::Core::new(
        state,
        std::sync::Arc::new(SilentTestEvents),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );

    // Reader snapshots `doomed`'s items BEFORE purge runs.
    let chunk = {
        let archive = core.state.archive.lock();
        crate::records::read_latest_items_backfill_chunk(
            &archive.conn,
            None,
            100,
            4 * 1024 * 1024,
            std::time::Duration::from_secs(1),
        )?
        .expect("backfill chunk")
    };
    assert!(
        chunk
            .entries
            .contains_key(&(doomed.clone(), "assistant".to_owned()))
    );

    // Soft-delete and purge `doomed` concurrently before the chunk commits.
    {
        let mut store = core.state.store.lock();
        let mut thread = store.thread(&doomed)?;
        thread.placement = Placement::Retired;
        store.save_thread(&thread)?;
        store.delete_thread(&doomed)?;
    }
    assert!(crate::purge::purge(&core, &doomed, 100)?);

    // Committing the pre-purge chunk must NOT resurrect any row for `doomed`.
    {
        let mut store = core.state.store.lock();
        assert!(crate::records::apply_latest_items_backfill_chunk(
            &mut store.conn,
            &chunk
        )?);
        let resurrected: i64 = store.conn.query_row(
            "SELECT count(*) FROM thread_latest_items WHERE thread_id=?1",
            [&doomed],
            |row| row.get(0),
        )?;
        assert_eq!(resurrected, 0, "purged thread must not be resurrected");
        assert_eq!(
            store.latest_text(&alive, &["assistant"])?.as_deref(),
            Some("alive-reply")
        );
    }
    Ok(())
}

#[test]
fn latest_text_falls_back_on_insert_or_replace_kind_change_and_matches_equal_seq_tiebreak()
-> Result<()> {
    let data = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let tid = create(&mut store, workspace_dir.path())?;

    // Two items with equal seq: higher rowid must win on both materialized and fallback paths.
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'a-first', ?2, 10)",
        rusqlite::params![
            &tid,
            json!({
                "id": "a-first",
                "threadId": tid,
                "kind": "assistant",
                "state": "complete",
                "text": "first-at-10"
            })
            .to_string()
        ],
    )?;
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'a-second', ?2, 10)",
        rusqlite::params![
            &tid,
            json!({
                "id": "a-second",
                "threadId": tid,
                "kind": "assistant",
                "state": "complete",
                "text": "second-at-10"
            })
            .to_string()
        ],
    )?;
    assert_eq!(
        store.latest_text(&tid, &["assistant"])?,
        store.latest_text_from_items(&tid, &["assistant"])?
    );
    assert_eq!(
        store.latest_text(&tid, &["assistant"])?.as_deref(),
        Some("second-at-10")
    );

    // Works cleanly when called inside an explicit caller transaction (no nested tx error).
    {
        let generation = crate::log::generation(&store.conn)?;
        let _tx = store.conn.unchecked_transaction()?;
        assert_eq!(
            store.latest_text(&tid, &["assistant"])?.as_deref(),
            Some("second-at-10")
        );
        assert!(
            store
                .threads_since(&generation, 0, &[], 1_000_000, usize::MAX)?
                .is_some()
        );
    }

    // Cross-kind equal-seq tie-breaking (`["question", "approval"]`): higher rowid
    // must win consistently across materialized, items_thread_seq fallback, and
    // legacy items_thread_kind_seq fallback for BOTH insertion orders.
    for (first_kind, second_kind) in [("approval", "question"), ("question", "approval")] {
        let tid_cross = create(&mut store, workspace_dir.path())?;
        store.conn.execute(
            "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'k1', ?2, 10)",
            rusqlite::params![
                &tid_cross,
                json!({
                    "id": "k1",
                    "threadId": tid_cross,
                    "kind": first_kind,
                    "state": "pending",
                    "text": format!("{first_kind}-first")
                })
                .to_string()
            ],
        )?;
        store.conn.execute(
            "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'k2', ?2, 10)",
            rusqlite::params![
                &tid_cross,
                json!({
                    "id": "k2",
                    "threadId": tid_cross,
                    "kind": second_kind,
                    "state": "pending",
                    "text": format!("{second_kind}-second")
                })
                .to_string()
            ],
        )?;
        let expected = format!("{second_kind}-second");
        assert_eq!(
            store
                .latest_text(&tid_cross, &["question", "approval"])?
                .as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            store
                .latest_text_from_items(&tid_cross, &["question", "approval"])?
                .as_deref(),
            Some(expected.as_str())
        );
        // Also verify legacy `items_thread_kind_seq` fallback agrees.
        store.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS items_thread_kind_seq
                ON items(thread_id, json_extract(body,'$.kind'), seq)
                WHERE json_extract(body,'$.kind') IN ('assistant','question','approval','error');",
        )?;
        assert_eq!(
            store
                .latest_text_from_items(&tid_cross, &["question", "approval"])?
                .as_deref(),
            Some(expected.as_str())
        );
        store
            .conn
            .execute_batch("DROP INDEX IF EXISTS items_thread_kind_seq;")?;
    }

    // Equal-seq items spanning multiple 1-row backfill chunks must also pick the
    // highest rowid (matching `items_thread_seq ORDER BY seq DESC LIMIT 1`),
    // while never letting an earlier historical chunk overwrite a higher-rowid
    // live write at the same seq.
    let tid_chunks = create(&mut store, workspace_dir.path())?;
    for (id, text) in [("c-first", "chunk-1-at-10"), ("c-second", "chunk-2-at-10")] {
        store.conn.execute(
            "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, ?2, ?3, 10)",
            rusqlite::params![
                &tid_chunks,
                id,
                json!({
                    "id": id,
                    "threadId": tid_chunks,
                    "kind": "assistant",
                    "state": "complete",
                    "text": text
                })
                .to_string()
            ],
        )?;
    }
    store.conn.execute_batch(
        "DELETE FROM thread_latest_items;
         INSERT INTO maintenance(task, through, done) VALUES('thread_latest_items_backfill', 0, 0)
         ON CONFLICT(task) DO UPDATE SET through=0, done=0;",
    )?;
    // Backfill one row at a time so `c-first` and `c-second` land in separate chunks.
    while !store.backfill_latest_items_chunk(1)? {}
    assert_eq!(
        store.latest_text(&tid_chunks, &["assistant"])?,
        store.latest_text_from_items(&tid_chunks, &["assistant"])?
    );
    assert_eq!(
        store.latest_text(&tid_chunks, &["assistant"])?.as_deref(),
        Some("chunk-2-at-10")
    );

    // Now test against a live write at the SAME seq with a higher rowid while
    // historical chunks are still being replayed.
    let tid_live = create(&mut store, workspace_dir.path())?;
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'hist-at-10', ?2, 10)",
        rusqlite::params![
            &tid_live,
            json!({
                "id": "hist-at-10",
                "threadId": tid_live,
                "kind": "assistant",
                "state": "complete",
                "text": "historical-at-10"
            })
            .to_string()
        ],
    )?;
    let hist_max_rowid: i64 = store
        .conn
        .query_row("SELECT max(rowid) FROM items", [], |r| r.get(0))?;
    store.conn.execute_batch(
        "DELETE FROM thread_latest_items;
         INSERT INTO maintenance(task, through, done) VALUES('thread_latest_items_backfill', 0, 0)
         ON CONFLICT(task) DO UPDATE SET through=0, done=0;",
    )?;
    // Live insert arrives BEFORE backfill scans `hist-at-10`, at the SAME seq=10.
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'live-at-10', ?2, 10)",
        rusqlite::params![
            &tid_live,
            json!({
                "id": "live-at-10",
                "threadId": tid_live,
                "kind": "assistant",
                "state": "complete",
                "text": "live-winner-at-10"
            })
            .to_string()
        ],
    )?;
    // Replay historical rows up to `hist_max_rowid` in 1-row chunks; `hist-at-10`
    // must NOT clobber `live-at-10`.
    loop {
        let Some(chunk) = crate::records::read_latest_items_backfill_chunk(
            &store.conn,
            Some(hist_max_rowid),
            1,
            4 * 1024 * 1024,
            std::time::Duration::from_secs(1),
        )?
        else {
            break;
        };
        if crate::records::apply_latest_items_backfill_chunk(&mut store.conn, &chunk)? {
            break;
        }
    }
    assert_eq!(
        store.latest_text(&tid_live, &["assistant"])?,
        store.latest_text_from_items(&tid_live, &["assistant"])?
    );
    assert_eq!(
        store.latest_text(&tid_live, &["assistant"])?.as_deref(),
        Some("live-winner-at-10")
    );

    // Raw INSERT OR REPLACE changing the tracked winner's kind (without recursive_triggers):
    // LEFT JOIN kind validation must detect the mismatch and fall back to `a-first`.
    store.conn.execute(
        "INSERT OR REPLACE INTO items(thread_id, id, body, seq) VALUES(?1, 'a-second', ?2, 10)",
        rusqlite::params![
            &tid,
            json!({
                "id": "a-second",
                "threadId": tid,
                "kind": "tool",
                "state": "complete",
                "text": "wrong-kind-tool-text"
            })
            .to_string()
        ],
    )?;
    assert_eq!(
        store.latest_text(&tid, &["assistant"])?.as_deref(),
        Some("first-at-10")
    );
    Ok(())
}

/// `read_thread`'s default view leaves out the delivered peer events the
/// transcript view shows: a busy thread's whole inbox made every result tens
/// of megabytes. It still lists the ones not yet delivered, and a delivered
/// one an older store's queue held, which has no transcript item and could
/// be read nowhere else. An archive's details list every event, which a
/// restore needs.
#[test]
fn read_thread_records_leave_out_the_delivered_peer_events_the_transcript_shows() -> Result<()> {
    use crate::delegation::PeerKind;
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    let sender = create(&mut store, data.path())?;
    let legacy = json!({"id":"legacy","threadId":id,"prompt":"Queued by an older store","from":sender,"state":"queued","skills":[],"attachments":[]});
    store.conn.execute(
        "INSERT INTO queued_messages VALUES('legacy',?1,?2)",
        rusqlite::params![id, legacy.to_string()],
    )?;
    let delivered = store.post_peer(&id, &sender, None, PeerKind::Message, "delivered")?;
    drop(store);
    // Opening the store moves the older queue's message into the inbox.
    let mut store = Store::open(data.path())?;
    assert_eq!(store.take_peers(&id, None)?.0.len(), 2);
    let waiting = store.post_peer(&id, &sender, None, PeerKind::Message, "waiting")?;

    let listed = |records: &Value| -> Vec<(String, i64)> {
        records["peerInbox"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["event"]["id"].as_str().unwrap().to_owned(),
                    entry["consumed"].as_i64().unwrap(),
                )
            })
            .collect()
    };
    let records = store.read_thread(&id, serde_json::from_value(json!({}))?)?;
    assert_eq!(
        listed(&records),
        [("legacy".to_owned(), 1), (waiting.id.clone(), 0)]
    );
    let transcript =
        store.read_thread(&id, serde_json::from_value(json!({"view":"transcript"}))?)?;
    let shown: Vec<&str> = transcript["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(shown.contains(&delivered.id.as_str()), "{shown:?}");
    assert!(!shown.contains(&"legacy"), "{shown:?}");
    assert_eq!(
        listed(&store.details(&id)?),
        [(delivered.id, 1), ("legacy".to_owned(), 1), (waiting.id, 0)]
    );
    Ok(())
}

/// The archive writer as it was while it held a thread whole in memory:
/// `manifest` carries the transcript, and each file is built as one string.
/// What it writes is the archive format, so the writer that takes the
/// transcript an item at a time is held to it byte for byte.
fn write_archive_in_memory(directory: &Path, manifest: &Value) -> Result<()> {
    let details = &manifest["details"];
    fs_err::create_dir_all(directory)?;
    let mut record = format!(
        "# {}\n\n",
        details["thread"]["title"].as_str().unwrap_or("Record")
    );
    if let Some(scratchpad) = details["thread"]["scratchpad"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
    {
        record.push_str(&format!("## Scratchpad\n\n{}\n\n", scratchpad.trim()));
    }
    for artifact in details["artifacts"].as_array().into_iter().flatten() {
        let path = directory.join(format!("{}.md", required(artifact, "id")?));
        atomic_write(&path, required(artifact, "text")?)?;
        record.push_str(&format!(
            "## {}\n\n{}\n\n",
            required(artifact, "title")?,
            required(artifact, "text")?
        ));
    }
    record.push_str("## Journal\n\n");
    for entry in details["journal"].as_array().into_iter().flatten().rev() {
        record.push_str(&format!(
            "- {} — {}\n",
            required(entry, "at")?,
            required(entry, "text")?
        ));
    }
    atomic_write(&directory.join("record.md"), &record)?;
    let items = manifest["transcript"].as_array().unwrap();
    atomic_write(
        &directory.join("transcript.jsonl"),
        &items
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )?;
    let transcript = items
        .iter()
        .map(|v| {
            format!(
                "## {} · {} · {}\n\n{}\n",
                v["kind"].as_str().unwrap_or("item"),
                v["id"].as_str().unwrap_or(""),
                v["state"].as_str().unwrap_or(""),
                v["text"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    atomic_write(&directory.join("transcript.md"), &transcript)?;
    atomic_write(
        &directory.join("history.jsonl"),
        &manifest["history"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )?;
    atomic_write(
        &directory.join("manifest.json"),
        &serde_json::to_string(manifest)?,
    )
}

/// Every file in `directory`, by name.
fn files(directory: &Path) -> Result<std::collections::BTreeMap<String, Vec<u8>>> {
    fs_err::read_dir(directory)?
        .map(|entry| {
            let entry = entry?;
            Ok((
                entry.file_name().to_string_lossy().into_owned(),
                fs_err::read(entry.path())?,
            ))
        })
        .collect()
}

/// Writes thread `id`'s archive with the writer in use and with
/// `write_archive_in_memory`, from one reading of the thread (a manifest
/// carries the time it was read), and holds every file to be the same.
/// Returns the names of the files compared.
fn assert_written_alike(store: &Store, id: &str) -> Result<Vec<String>> {
    let (streamed, in_memory) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let around = store.manifest_around(id)?;
    let transcript = store.stage_transcript(id, streamed.path())?;
    write_archive(streamed.path(), &around, &transcript, &publish)?;
    drop(transcript);
    let mut whole = around;
    whole["transcript"] = Value::Array(rows(&store.conn, TRANSCRIPT_ITEMS, [id])?);
    write_archive_in_memory(in_memory.path(), &whole)?;
    let (streamed, in_memory) = (files(streamed.path())?, files(in_memory.path())?);
    assert_eq!(
        streamed.keys().collect::<Vec<_>>(),
        in_memory.keys().collect::<Vec<_>>()
    );
    for (name, bytes) in &in_memory {
        assert!(
            streamed[name] == *bytes,
            "{name} differs: {} bytes written an item at a time, {} built in memory",
            streamed[name].len(),
            bytes.len()
        );
    }
    Ok(in_memory.into_keys().collect())
}

/// Text of about `bytes` bytes that a JSON writer has to escape throughout.
fn awkward_text(bytes: usize) -> String {
    let line = "naïve \"quoted\" \\ back\tslash — 日本語 🙂 \u{2028}\u{7} end\n";
    line.repeat(bytes / line.len() + 1)
}

/// Adds a transcript item straight to the table, as its stored text: the
/// text need not be what `serde_json` would write for it.
fn stored(store: &Store, id: &str, item: &str, seq: i64, body: &str) -> Result<()> {
    store.conn.execute(
        "INSERT INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)",
        rusqlite::params![id, item, body, seq],
    )?;
    Ok(())
}

#[test]
fn an_archive_written_an_item_at_a_time_is_the_one_built_in_memory() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;

    let empty = create(&mut store, data.path())?;
    let names = assert_written_alike(&store, &empty)?;
    assert_eq!(
        names,
        [
            "history.jsonl",
            "manifest.json",
            "record.md",
            "transcript.jsonl",
            "transcript.md"
        ]
    );

    let one = create(&mut store, data.path())?;
    exchange(&mut store, &one, 1)?;
    assert_written_alike(&store, &one)?;

    let id = create(&mut store, data.path())?;
    store.set_scratchpad(&id, "## Open loops\n\n- one", 0)?;
    let brief = store.create_brief(
        &id,
        json!({"title":"Findings","summary":"One line","text":"# Findings\n\nBody — with a dash"}),
    )?;
    for n in 1..=3 {
        exchange(&mut store, &id, n)?;
    }
    // Items whose stored text is not what `serde_json` writes: spaced out,
    // keys out of order and repeated, escapes it would not use, and numbers
    // it prints another way or cannot hold exactly.
    stored(
        &store,
        &id,
        "spaced",
        1_000_001,
        "{ \"zeta\" : 1 ,\n\t\"alpha\" : { \"b\" : [ 1.50 , 1E2 , 0.1e1 , -0.0 , 1e300 ] , \"a\" : \"\" } , \"id\" : \"spaced\" , \"kind\" : \"tool\" }",
    )?;
    stored(
        &store,
        &id,
        "escaped",
        1_000_002,
        r#"{"text":"caf\u00e9 \ud83d\ude42 \/ \u2028 \u0007 line\nbreak","state":"complete","kind":"assistant","id":"escaped","id":"escaped"}"#,
    )?;
    stored(
        &store,
        &id,
        "numbers",
        1_000_003,
        r#"{"id":"numbers","big":123456789012345678901234567890,"wide":18446744073709551615,"low":-9223372036854775808,"tiny":4.9e-324,"kind":7,"text":null,"state":["not","a","string"]}"#,
    )?;
    stored(&store, &id, "bare", 1_000_004, "\"a bare string\"")?;
    stored(&store, &id, "empty", 1_000_005, "{}")?;
    // Large items, of more than the writer's and the reader's buffers.
    for (n, megabytes) in [(1, 1), (2, 5)] {
        store.event(&json!({"threadId":id,"kind":"item","item":{"id":format!("large-{n}"),"threadId":id,"kind":"tool","text":awkward_text(megabytes << 20),"state":"complete"}}))?;
    }
    stored(
        &store,
        &id,
        "large-stored",
        1_000_006,
        &json!({"kind":"assistant","id":"large-stored","text":awkward_text(3 << 20)}).to_string(),
    )?;
    let names = assert_written_alike(&store, &id)?;
    assert!(
        names.contains(&format!("{}.md", brief["id"].as_str().unwrap())),
        "{names:?}"
    );

    // The archive on disk holds the transcript the store hands to another
    // host as one document.
    store.archive_thread(&id)?;
    let (archived, whole) = (manifest(&store, &id)?, store.manifest(&id)?);
    assert!(
        archived["transcript"] == whole["transcript"],
        "archive_thread wrote another transcript"
    );
    assert_eq!(archived["history"], whole["history"]);
    assert_eq!(
        archived.as_object().unwrap().keys().collect::<Vec<_>>(),
        whole.as_object().unwrap().keys().collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn a_thread_with_large_items_restores_from_its_archive() -> Result<()> {
    let data = tempfile::tempdir()?;
    let fresh = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    exchange(&mut store, &id, 1)?;
    for (n, megabytes) in [(1, 2), (2, 6)] {
        store.event(&json!({"threadId":id,"kind":"item","item":{"id":format!("large-{n}"),"threadId":id,"kind":"tool","text":awkward_text(megabytes << 20),"state":"complete"}}))?;
    }
    exchange(&mut store, &id, 2)?;
    store.archive_thread(&id)?;
    let before = store.manifest(&id)?;
    assert_eq!(before["transcript"].as_array().unwrap().len(), 4);

    let mut restored = Store::open(fresh.path())?;
    restored.restore_archive(&store.archive_dir(&id))?;
    let after = restored.manifest(&id)?;
    assert!(
        after["transcript"] == before["transcript"],
        "the restored transcript differs"
    );
    assert_eq!(after["history"], before["history"]);
    assert_eq!(
        after["details"]["thread"]["title"],
        before["details"]["thread"]["title"]
    );
    Ok(())
}

#[test]
fn a_failed_archive_leaves_no_unpublished_file() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    let directory = store.archive_dir(&id);
    for (n, failing) in (1_u32..).zip([
        "record.md",
        "transcript.jsonl",
        "transcript.md",
        "history.jsonl",
        "manifest.json",
    ]) {
        exchange(&mut store, &id, n)?;
        let failed = store.archive_changed_with(|path, content| {
            if path.file_name().is_some_and(|name| name == failing) {
                bail!("Archive write failed");
            }
            publish(path, content)
        });
        assert!(failed.is_err(), "{failing}");
        let left: Vec<String> = files(&directory)?
            .into_keys()
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "{failing} failed and left {left:?}");
    }
    assert_eq!(store.archive_changed()?, vec![id.clone()]);
    assert_eq!(
        manifest(&store, &id)?["transcript"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    Ok(())
}

/// The files that hold a thread's transcript reach the publishing function
/// as files, never as one text in memory, and each tells it its size, which
/// paces the background sweep.
#[test]
fn the_files_holding_a_transcript_are_handed_over_as_files() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    exchange(&mut store, &id, 1)?;
    let handed = std::cell::RefCell::new(std::collections::BTreeMap::new());
    store.archive_changed_with(|path, content| {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let staged = matches!(content, Archived::Staged(_));
        handed.borrow_mut().insert(name, (staged, content.bytes()?));
        publish(path, content)
    })?;
    let directory = store.archive_dir(&id);
    let handed = handed.into_inner();
    assert_eq!(
        handed
            .iter()
            .filter(|(_, (staged, _))| *staged)
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["manifest.json", "transcript.jsonl", "transcript.md"]
    );
    for (name, (_, size)) in handed {
        assert!(size > 0, "{name}");
        if name != ".fingerprint" {
            assert_eq!(
                size,
                fs_err::metadata(directory.join(&name))?.len(),
                "{name}"
            );
        }
    }
    Ok(())
}

/// How much memory writing one large thread's archive takes, for the writer
/// in use (`RIVER_PILOT_ARCHIVE_WRITER=streaming`, the default) or the one
/// that built the thread in memory (`in_memory`). A measurement, not a check:
/// it prints the peak resident memory of the write. Run each writer in its
/// own process, on Linux:
///
/// ```text
/// RIVER_PILOT_ARCHIVE_WRITER=in_memory RIVER_PILOT_ARCHIVE_MB=500 cargo test --release -p river-pilot-core --lib \
///     archive_writer_peak_memory -- --ignored --nocapture --test-threads=1
/// ```
#[test]
#[ignore = "a measurement run by hand: it writes a thread of hundreds of megabytes"]
#[cfg(target_os = "linux")]
fn archive_writer_peak_memory() -> Result<()> {
    fn megabytes(name: &str) -> Result<u64> {
        let status = fs_err::read_to_string("/proc/self/status")?;
        Ok(crate::process::kilobytes(&status, name)? >> 20)
    }
    let size: usize = std::env::var("RIVER_PILOT_ARCHIVE_MB")
        .ok()
        .and_then(|size| size.parse().ok())
        .unwrap_or(500);
    let writer = std::env::var("RIVER_PILOT_ARCHIVE_WRITER").unwrap_or_else(|_| "streaming".into());
    let data = tempfile::tempdir()?;
    let out = tempfile::tempdir()?;
    let id;
    {
        let mut store = Store::open(data.path())?;
        id = create(&mut store, data.path())?;
        // Items of 2 KB to 2 MB, most of the bytes in the large ones, as a
        // long thread's tool results are.
        let insert = store.conn.unchecked_transaction()?;
        let (mut written, mut n) = (0_usize, 0_i64);
        while written < size << 20 {
            let bytes = [2 << 10, 20 << 10, 200 << 10, 2 << 20][n as usize % 4];
            let body = json!({"id":format!("item-{n}"),"threadId":id,"kind":"tool","state":"complete","text":awkward_text(bytes)}).to_string();
            written += body.len();
            stored(&store, &id, &format!("item-{n}"), n + 1, &body)?;
            n += 1;
        }
        insert.commit()?;
        println!("thread: {n} items, {} MB of stored text", written >> 20);
    }
    // A fresh connection, and the peak counted from here.
    let store = Store::open(data.path())?;
    fs_err::write("/proc/self/clear_refs", "5")?;
    let before = megabytes("VmRSS")?;
    let started = Instant::now();
    let snapshot = store.conn.unchecked_transaction()?;
    let read;
    if writer == "in_memory" {
        let manifest = store.manifest(&id)?;
        snapshot.commit()?;
        read = started.elapsed();
        write_archive_in_memory(out.path(), &manifest)?;
    } else {
        let around = store.manifest_around(&id)?;
        let transcript = store.stage_transcript(&id, out.path())?;
        snapshot.commit()?;
        read = started.elapsed();
        write_archive(out.path(), &around, &transcript, &publish)?;
    }
    let peak = megabytes("VmHWM")?;
    let mut written = 0;
    for entry in fs_err::read_dir(out.path())? {
        written += entry?.metadata()?.len();
    }
    println!(
        "writer={writer} resident_before={before} MB peak={peak} MB rise={} MB snapshot_open={:.1} s total={:.1} s files={} MB",
        peak.saturating_sub(before),
        read.as_secs_f64(),
        started.elapsed().as_secs_f64(),
        written >> 20,
    );
    Ok(())
}

#[test]
fn read_thread_records_bounds_history_and_leans_prs_while_details_and_state_stay_complete()
-> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;

    // 20 completed + 2 active requests.
    for i in 0..22 {
        let req_id = format!("req-{i:02}");
        let state = if i < 20 { "completed" } else { "active" };
        let body = json!({
            "id": req_id,
            "threadId": id,
            "caller": {"kind": "user"},
            "state": state,
            "startedSeq": i + 1,
        });
        store.conn.execute(
            "INSERT INTO requests(id,thread_id,body) VALUES(?1,?2,?3)",
            rusqlite::params![req_id, id, body.to_string()],
        )?;
    }

    // 55 resolved + 2 open decisions (55 > RESOLVED_NEEDS_LIMIT = 50).
    for i in 0..57 {
        let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "decision",
            "url": format!("thread:{id}"),
            "title": format!("Decision {i:02}"),
            "question": format!("Question {i:02}?"),
            "blocked_on": "Reply",
            "context": "Large decision context ".repeat(20),
            "options": ["One", "Two"],
        }))?;
        let declared = store.declare_needs(&id, Some(&format!("n-{i}")), &[need])?;
        if i < 55 {
            let need_id = declared[0]["id"].as_str().unwrap().to_owned();
            store.resolve_need(&id, crate::needs_human::ResolveNeed { need: need_id })?;
        }
    }

    // 12 resolved + 2 pending standalone questions (plus the 57 decision questions above -> total 67 resolved + 4 pending).
    for i in 0..14 {
        let item = store.ask_question(
            &id,
            json!({"questions": [{"question": format!("Standalone Q {i:02}?")}]}),
        )?;
        if i < 12 {
            store.conn.execute(
                "UPDATE items SET body=json_set(body,'$.state','resolved') WHERE thread_id=?1 AND id=?2",
                rusqlite::params![id, item.id],
            )?;
        }
    }

    // 120 journal entries (> READ_THREAD_JOURNAL_LIMIT = 100).
    for i in 0..120 {
        store.journal(&id, "note", &format!("Entry {i:03}"), json!({"i": i}))?;
    }

    // PR with 10 passed + 1 pending + 1 failed check.
    let checks: Vec<Value> = (0..10)
        .map(|c| json!({"name": format!("pass-{c}"), "state": "passed", "required": true}))
        .chain([
            json!({"name": "pending-check", "state": "pending", "required": true}),
            json!({"name": "failed-check", "state": "failed", "required": true}),
        ])
        .collect();
    let url = "https://github.com/acme/repo/pull/77";
    store.save_pr(
        &id,
        json!({"id": url, "url": url, "number": 77, "state": "OPEN", "checks": "failed", "checkDetails": checks}),
    )?;

    let records = store.read_thread(
        &id,
        crate::records::ReadThread {
            id: None,
            view: Some(crate::records::ThreadView::Records),
            before: None,
        },
    )?;
    // Requests: 2 active + 5 newest completed = 7, oldest-to-newest.
    let reqs = records["requests"].as_array().unwrap();
    assert_eq!(reqs.len(), 7);
    let req_ids: Vec<&str> = reqs.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(
        req_ids,
        vec![
            "req-15", "req-16", "req-17", "req-18", "req-19", "req-20", "req-21"
        ]
    );

    // Journal: newest 100 (`READ_THREAD_JOURNAL_LIMIT`).
    assert_eq!(
        records["journal"].as_array().unwrap().len(),
        crate::records::READ_THREAD_JOURNAL_LIMIT
    );

    // Human decisions: 2 open (full) + 50 newest resolved (lean with `question`, matching resolvedNeeds).
    let decisions = records["humanDecisions"].as_array().unwrap();
    let resolved_needs = records["resolvedNeeds"].as_array().unwrap();
    assert_eq!(
        resolved_needs.len(),
        crate::needs_human::RESOLVED_NEEDS_LIMIT
    );
    assert_eq!(
        decisions.len(),
        2 + crate::needs_human::RESOLVED_NEEDS_LIMIT
    );
    for resolved in resolved_needs {
        assert!(
            decisions.contains(resolved),
            "resolvedNeeds entry must match humanDecisions entry: {resolved}"
        );
        assert!(
            resolved["question"]
                .as_str()
                .is_some_and(|q| q.starts_with("Question ") && q.ends_with('?')),
            "lean resolved need must preserve question: {resolved}"
        );
        assert!(resolved.get("declaration").is_none());
        assert!(resolved.get("context").is_none());
    }
    let open_decisions: Vec<&Value> = decisions.iter().filter(|d| d["resolved"] != true).collect();
    assert_eq!(open_decisions.len(), 2);
    assert!(
        open_decisions
            .iter()
            .all(|d| d.get("declaration").is_some() && d.get("context").is_some()),
        "open humanDecisions keep their full declaration and context"
    );

    // Questions: all pending + newest 5 resolved.
    let questions = records["questions"].as_array().unwrap();
    let pending_qs = questions
        .iter()
        .filter(|q| q["state"] != "resolved")
        .count();
    let resolved_qs = questions
        .iter()
        .filter(|q| q["state"] == "resolved")
        .count();
    assert_eq!(pending_qs, 4);
    assert_eq!(resolved_qs, 5);

    // PRs: lean `checkDetails` (only failed + pending).
    let pr_checks = records["prs"][0]["checkDetails"].as_array().unwrap();
    assert_eq!(pr_checks.len(), 2);
    assert!(
        pr_checks
            .iter()
            .all(|c| matches!(c["state"].as_str(), Some("failed" | "pending")))
    );

    // `Store::details()` remains completely untouched for exports/archives.
    let full = store.details(&id)?;
    assert_eq!(full["requests"].as_array().unwrap().len(), 22);
    assert_eq!(full["humanDecisions"].as_array().unwrap().len(), 57);
    assert_eq!(full["questions"].as_array().unwrap().len(), 71);
    assert!(full["journal"].as_array().unwrap().len() >= 120);
    assert_eq!(full["prs"][0]["checkDetails"].as_array().unwrap().len(), 12);

    // `view=state` keeps every state field intact.
    let view_state = store.read_thread(
        &id,
        crate::records::ReadThread {
            id: None,
            view: Some(crate::records::ThreadView::State),
            before: None,
        },
    )?;
    for key in [
        "threadId",
        "title",
        "status",
        "activeTurn",
        "placement",
        "queued",
        "runningTools",
        "waitingOnTools",
        "unresolvedWork",
        "requests",
        "peerInbox",
        "pendingAnswers",
        "children",
        "outgoingRequests",
        "needsHuman",
        "resolvedNeeds",
    ] {
        assert!(view_state.get(key).is_some(), "view=state missing `{key}`");
    }
    assert_eq!(view_state["requests"].as_array().unwrap().len(), 2);
    assert_eq!(
        view_state["resolvedNeeds"].as_array().unwrap().len(),
        crate::needs_human::RESOLVED_NEEDS_LIMIT
    );
    Ok(())
}

#[test]
fn read_thread_records_backfills_legacy_decision_answers_past_question_cap() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let staff = create(&mut store, data.path())?;
    store.set_delegate(&staff, true)?;
    let worker = create(&mut store, data.path())?;

    // Answer 7 decisions (> READ_THREAD_RESOLVED_QUESTIONS_LIMIT = 5, within RESOLVED_NEEDS_LIMIT = 50).
    let mut expected_ids = Vec::new();
    for i in 0..7 {
        let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "decision",
            "url": format!("thread:{worker}"),
            "title": format!("Legacy choice {i:02}"),
            "question": format!("Legacy question {i:02}?"),
            "blocked_on": "Pick an option.",
            "context": "Legacy decision context.",
            "options": ["Ship", "Hold"],
        }))?;
        store.declare_needs(&worker, Some(&format!("n-{i}")), &[need])?;
        let open = store.needs_human(Some(&worker))?.remove(0);
        let q_item: crate::model::Item = serde_json::from_value(open.question.clone().unwrap())?;
        let qid = q_item.request.unwrap().questions[0].id.clone();
        store.answer_question(
            &worker,
            &q_item.id,
            std::collections::BTreeMap::from([(
                qid,
                serde_json::from_value(json!({
                    "selected": ["Ship"],
                    "text": format!("Note #{i:02}"),
                }))?,
            )]),
        )?;
        expected_ids.push((
            open.id,
            format!("Legacy question {i:02}?"),
            format!("Note #{i:02}"),
        ));
    }

    // Simulate legacy rows persisted before `resolve_need_row` wrote `$.answer` onto `human_decisions`:
    // the recorded answer now lives ONLY on the referenced question item in `items`.
    store.conn.execute(
        "UPDATE human_decisions SET body=json_remove(body,'$.answer') WHERE thread_id=?1",
        [&worker],
    )?;

    let records = store.read_thread(
        &worker,
        crate::records::ReadThread {
            id: None,
            view: Some(crate::records::ThreadView::Records),
            before: None,
        },
    )?;
    // Question history is bounded to newest 5, trimming the oldest 2 question items.
    assert_eq!(
        records["questions"].as_array().unwrap().len(),
        crate::records::READ_THREAD_RESOLVED_QUESTIONS_LIMIT
    );
    let resolved_needs = records["resolvedNeeds"].as_array().unwrap();
    let human_decisions = records["humanDecisions"].as_array().unwrap();
    assert_eq!(resolved_needs.len(), 7);
    assert_eq!(human_decisions.len(), 7);

    let state = store.state(&staff, Default::default())?;
    let state_resolved = state["resolvedNeeds"].as_array().unwrap();
    assert_eq!(state_resolved.len(), 7);

    // Every decision — including the oldest 2 whose question items were trimmed from `questions` —
    // must retain its backfilled recorded `answer` and `question` across `resolvedNeeds`,
    // `humanDecisions`, and `state.resolvedNeeds`.
    for (id, question, note) in expected_ids {
        let rec_entry = resolved_needs
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("missing {id} in read_thread.resolvedNeeds"));
        assert_eq!(rec_entry["question"], question);
        assert_eq!(
            rec_entry["answer"],
            json!({"selected": ["Ship"], "text": note}),
            "legacy decision {id} must backfill its recorded answer"
        );
        assert!(
            human_decisions.contains(rec_entry),
            "read_thread.humanDecisions must match backfilled resolvedNeeds entry for {id}"
        );
        let state_entry = state_resolved
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("missing {id} in state.resolvedNeeds"));
        assert_eq!(state_entry, rec_entry);
    }
    Ok(())
}

/// Regression test for the second-batch privacy re-check in `pr_index_for_workflow`: when a
/// page requires a second candidate batch and `withheld_pr_keys` grows between batch 1 and
/// batch 2 (while `withheld` itself stays identical — an already-withheld thread attaches PR U
/// and a public thread records a row for U past batch 1), `pr_index_for_workflow` must fail
/// closed via BOTH the SQLite privacy watermark and the `k2.is_subset(&withheld_pr_keys)` check.
#[tokio::test]
async fn pr_index_second_batch_fails_closed_when_withheld_pr_keys_grow_between_batches()
-> Result<()> {
    struct HookGuard(String);
    impl Drop for HookGuard {
        fn drop(&mut self) {
            crate::records::set_pr_index_second_batch_hook(&self.0, None);
        }
    }

    let oss_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
    };
    let peer_actor = crate::action::Actor::Peer("remote-peer".into());

    // Run both scenarios:
    // 1) Normal PR attach by withheld thread (triggers SQLite privacy watermark + grows k2).
    // 2) Watermark table cleared after attach so ONLY `k2.is_subset(&withheld_pr_keys)` can catch it.
    for (label, clear_watermark) in [("watermark_and_keys", false), ("keys_subset_only", true)] {
        let data = tempfile::tempdir()?;
        let core = crate::projector_tests::core(data.path())?;
        let (public_id, private_id) = {
            let mut store = core.state.store.lock();
            let public_id = create(&mut store, data.path())?;
            let private_id = create(&mut store, data.path())?;
            let mut p = store.thread(&private_id)?;
            p.flags.insert("private".into());
            store.save_thread(&p)?;
            // Seed 84 oversized PR rows on `public_id` (candidate_cap at maxBytes=4096 is
            // `4096 / 80 + 32 = 83`) so all 83 rows in batch 1 are skipped while row #84 sets
            // `more_in_db = true`, forcing batch 2 cleanly.
            let pad = "a".repeat(4200);
            for i in 0..84u32 {
                let id = format!("https://github.com/acme/oversized-{i:03}-{pad}/pull/{i}");
                store.save_pr(
                    &public_id,
                    json!({
                        "id": id,
                        "url": id,
                        "number": i,
                        "title": "Oversized row",
                        "state": "OPEN",
                    }),
                )?;
            }
            (public_id, private_id)
        };

        let _guard = HookGuard(core.state.host.clone());
        let hook_core = core.clone();
        let hook_public = public_id.clone();
        let hook_private = private_id.clone();
        crate::records::set_pr_index_second_batch_hook(
            &core.state.host,
            Some(Box::new(move || {
                let mut store = hook_core.state.store.lock();
                let secret_url = "https://github.com/zzz-secret-batch2/repo/pull/777";
                // Existing withheld thread attaches `secret_url` (`withheld` set unchanged;
                // `withheld_pr_keys` grows!).
                store
                    .save_pr(
                        &hook_private,
                        json!({
                            "id": "https://github.com/zzz-secret-batch2/repo/pull/777#priv",
                            "url": secret_url,
                            "number": 777,
                            "title": "SECRET_BATCH2_PRIVATE_PR",
                            "state": "OPEN",
                        }),
                    )
                    .unwrap();
                // Public thread also holds a row pointing to `secret_url` past batch 1's id.
                store
                    .save_pr(
                        &hook_public,
                        json!({
                            "id": "https://github.com/zzz-secret-batch2/repo/pull/777",
                            "url": secret_url,
                            "number": 777,
                            "title": "PUBLIC_ROW_FOR_SECRET_BATCH2_PR",
                            "state": "OPEN",
                        }),
                    )
                    .unwrap();
                if clear_watermark {
                    store
                        .conn
                        .execute("DELETE FROM flagged_deletions", [])
                        .unwrap();
                }
            })),
        );

        let err = crate::records::pr_index_for_workflow(
            &core,
            &json!({"maxBytes": 4096}),
            Some((&peer_actor, &oss_peer)),
        )
        .await
        .expect_err("second batch must fail closed when withheld_pr_keys grows between batches");
        let msg = err.to_string();
        assert!(
            msg.contains("privacy changed while reading pr_index; retry")
                && !msg.contains("zzz-secret-batch2"),
            "{label}: expected generic retryable privacy error, got: {msg}"
        );
    }
    Ok(())
}

#[test]
fn manifest_around_activity_query_uses_events_kind_thread_index() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    let other = create(&mut store, data.path())?;

    // Seed mixed event kinds across two threads so both indexes have real rows.
    for n in 1..=20 {
        exchange(&mut store, &id, n)?;
    }
    store.event(&json!({
        "kind": "edit",
        "threadId": id,
        "path": "src/a.rs",
        "added": 3,
        "removed": 1
    }))?;
    store.event(&json!({
        "kind": "command",
        "threadId": id,
        "command": "cargo test"
    }))?;
    store.event(&json!({
        "kind": "edit",
        "threadId": other,
        "path": "src/other.rs",
        "added": 1,
        "removed": 0
    }))?;

    let mut plan = store.conn.prepare(&format!(
        "EXPLAIN QUERY PLAN {}",
        crate::records::ARCHIVE_ACTIVITY_SQL
    ))?;
    let steps: Vec<String> = plan
        .query_map([&id], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<_>>()?;
    let joined = steps.join(" | ");
    assert!(
        steps
            .iter()
            .any(|step| step.contains("USING INDEX events_kind_thread")),
        "expected ARCHIVE_ACTIVITY_SQL to use events_kind_thread, got: {joined}"
    );
    assert!(
        !steps.iter().any(|step| step.contains("events_thread")),
        "ARCHIVE_ACTIVITY_SQL must not fall back to events_thread: {joined}"
    );
    assert!(
        !steps.iter().any(|step| step.starts_with("SCAN events")),
        "ARCHIVE_ACTIVITY_SQL must not scan events: {joined}"
    );

    let around = store.manifest_around(&id)?;
    let activity = around["activity"]
        .as_array()
        .expect("manifest_around activity array");
    let kinds: Vec<&str> = activity
        .iter()
        .filter_map(|entry| entry["body"]["kind"].as_str())
        .collect();
    assert_eq!(kinds, vec!["edit", "command"]);
    assert_eq!(activity[0]["body"]["path"], "src/a.rs");
    assert_eq!(activity[1]["body"]["command"], "cargo test");
    Ok(())
}

#[test]
fn large_active_thread_archive_is_throttled_while_retirement_and_export_stay_immediate()
-> Result<()> {
    let base = crate::records::ARCHIVE_EVERY;
    assert_eq!(crate::records::archive_min_age(base, 0), base);
    assert_eq!(
        crate::records::archive_min_age(base, crate::records::LARGE_ARCHIVE_BYTES - 1),
        base
    );
    assert_eq!(
        crate::records::archive_min_age(base, crate::records::LARGE_ARCHIVE_BYTES),
        base * 4
    );
    assert_eq!(
        crate::records::archive_min_age(base, crate::records::HUGE_ARCHIVE_BYTES),
        base * 16
    );
    assert_eq!(
        crate::records::archive_min_age(
            std::time::Duration::ZERO,
            crate::records::HUGE_ARCHIVE_BYTES
        ),
        std::time::Duration::ZERO
    );

    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    // Seed a transcript item large enough that compact manifest.json >= LARGE_ARCHIVE_BYTES.
    let big_text = "x".repeat(crate::records::LARGE_ARCHIVE_BYTES as usize + 64 * 1024);
    store.event(&json!({
        "threadId": id,
        "kind": "item",
        "item": {
            "id": "big-1",
            "threadId": id,
            "kind": "tool",
            "state": "complete",
            "text": big_text
        }
    }))?;
    let archive = crate::store_lock::TimedMutex::new(store);
    let sweep = |archive: &crate::store_lock::TimedMutex<Store>| {
        crate::records::archive_changed_paced(archive, base, publish, &|| false, |_| {})
    };

    assert_eq!(sweep(&archive)?, vec![id.clone()], "initial archive writes");
    let manifest_len =
        fs_err::metadata(archive.lock().archive_dir(&id).join("manifest.json"))?.len();
    assert!(
        manifest_len >= crate::records::LARGE_ARCHIVE_BYTES,
        "expected manifest >= LARGE_ARCHIVE_BYTES, got {manifest_len}"
    );
    let throttled_age = crate::records::archive_min_age(base, manifest_len);
    assert!(throttled_age > base);

    // Mutate the thread, then advance `archived_at` just past base `ARCHIVE_EVERY`:
    // large active threads stay throttled past `ARCHIVE_EVERY`.
    exchange(&mut archive.lock(), &id, 1)?;
    archive.lock().archived_at.insert(
        id.clone(),
        Instant::now() - base - std::time::Duration::from_secs(1),
    );
    assert!(
        sweep(&archive)?.is_empty(),
        "large active thread should remain throttled past base ARCHIVE_EVERY"
    );

    // Explicit export still writes immediately regardless of size.
    archive.lock().archive_thread(&id)?;
    assert_eq!(
        manifest(&archive.lock(), &id)?["transcript"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "explicit export must bypass large-archive throttling"
    );

    // Another mutation waits until `throttled_age` elapses.
    exchange(&mut archive.lock(), &id, 2)?;
    archive
        .lock()
        .archived_at
        .insert(id.clone(), Instant::now() - throttled_age);
    assert_eq!(
        sweep(&archive)?,
        vec![id.clone()],
        "large active thread writes once throttled interval elapses"
    );

    // Retirement writes immediately even right after an archive.
    exchange(&mut archive.lock(), &id, 3)?;
    {
        let store = archive.lock();
        let mut thread = store.thread(&id)?;
        thread.placement = Placement::Retired;
        store.save_thread(&thread)?;
    }
    assert_eq!(
        sweep(&archive)?,
        vec![id.clone()],
        "retiring a large thread must archive immediately"
    );
    Ok(())
}

#[test]
fn lean_prs_strips_closed_and_merged_check_details_in_sql_and_matches_pr_lean() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;

    let huge_checks: Vec<Value> = (0..200)
        .map(|i| {
            json!({
                "name": format!("ci/check-{i:03}"),
                "state": "passed",
                "url": format!("https://github.com/acme/repo/actions/runs/{i}"),
                "summary": "x".repeat(512),
            })
        })
        .collect();
    let prs_to_seed = [
        json!({
            "id": "https://github.com/acme/repo/pull/1",
            "url": "https://github.com/acme/repo/pull/1",
            "number": 1,
            "state": "MERGED",
            "title": "Merged PR",
            "body": "Long merged PR description".repeat(100),
            "checkDetails": huge_checks,
        }),
        json!({
            "id": "https://github.com/acme/repo/pull/2",
            "url": "https://github.com/acme/repo/pull/2",
            "number": 2,
            "state": "CLOSED",
            "title": "Closed PR with checks",
            "body": "Closed body",
            "checkDetails": [
                {"name": "ci/fail", "state": "failed"},
                {"name": "ci/pending", "state": "pending"}
            ],
        }),
        json!({
            "id": "https://github.com/acme/repo/pull/3",
            "url": "https://github.com/acme/repo/pull/3",
            "number": 3,
            "state": "CLOSED",
            "title": "Closed PR without checkDetails",
            "body": "Closed body 2",
        }),
        json!({
            "id": "https://github.com/acme/repo/pull/4",
            "url": "https://github.com/acme/repo/pull/4",
            "number": 4,
            "state": "OPEN",
            "title": "Open PR",
            "body": "Open body",
            "checkDetails": [
                {"name": "ci/pass", "state": "passed"},
                {"name": "ci/fail", "state": "failed"},
                {"name": "ci/pending", "state": "pending"}
            ],
        }),
        json!({
            "id": "https://github.com/acme/repo/pull/5",
            "url": "https://github.com/acme/repo/pull/5",
            "number": 5,
            "title": "Missing state PR",
            "body": "Missing state body",
            "checkDetails": [{"name": "ci/fail", "state": "failed"}],
        }),
    ];
    for pr in prs_to_seed {
        store.save_pr(&id, pr)?;
    }

    // Verify SQLite strips the huge merged checkDetails payload BEFORE Rust reads the row.
    let raw_sql_rows: Vec<String> = store
        .conn
        .prepare(crate::records::LEAN_PRS_SQL)?
        .query_map([&id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    let merged_raw = raw_sql_rows
        .iter()
        .find(|row| row.contains("\"Merged PR\""))
        .expect("merged PR row present");
    assert!(
        merged_raw.len() < 1024,
        "merged PR SQL projection should be compact (<1 KiB), got {} bytes",
        merged_raw.len()
    );
    assert!(
        !merged_raw.contains("ci/check-000"),
        "merged PR SQL projection must strip checkDetails in SQL"
    );
    assert!(
        !merged_raw.contains("Long merged PR description"),
        "SQL projection must strip body in SQL"
    );

    // Exact parity with `store.prs().map(crate::pr::lean)`.
    let expected: Vec<Value> = store.prs(&id)?.into_iter().map(crate::pr::lean).collect();
    let actual = store.lean_prs(&id)?;
    assert_eq!(actual, expected);

    // Header details carries lean PRs; full details still carries full PRs for archives/exports.
    let header = store.header_details(&id, true, None)?;
    assert_eq!(header["prs"], json!(expected));
    let open_pr = header["prs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pr| pr["number"] == 4)
        .unwrap();
    assert_eq!(open_pr["checkDetails"].as_array().unwrap().len(), 2);
    let merged_pr = header["prs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pr| pr["number"] == 1)
        .unwrap();
    assert_eq!(merged_pr["checkDetails"], json!([]));
    assert!(merged_pr.get("body").is_none());

    let full = store.details(&id)?;
    let full_merged = full["prs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pr| pr["number"] == 1)
        .unwrap();
    assert_eq!(full_merged["checkDetails"].as_array().unwrap().len(), 200);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn details_rpc_reads_without_waiting_for_store_write_lock() -> Result<()> {
    let data = tempfile::tempdir()?;
    let core = crate::projector_tests::core(data.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, data.path())?;
        exchange(&mut store, &id, 1)?;
        id
    };

    // Hold the global write lock on a background thread across both header and full `details` RPCs.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder_core = core.clone();
    let holder = std::thread::spawn(move || {
        let _guard = holder_core.state.store.lock();
        locked_tx.send(()).unwrap();
        release_rx.recv().ok();
    });
    locked_rx.recv()?;

    let header = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::workflow::execute(
            &core,
            &id,
            "details",
            json!({"milestones": "newest"}),
            false,
        ),
    )
    .await
    .expect("header details RPC blocked on state.store write lock")?;
    assert_eq!(header["thread"]["id"], id);

    let full = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::workflow::execute(&core, &id, "details", json!({"view": "full"}), false),
    )
    .await
    .expect("full details RPC blocked on state.store write lock")?;
    assert_eq!(full["thread"]["id"], id);

    release_tx.send(()).ok();
    holder.join().expect("write-lock holder thread");
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn read_thread_state_batches_queries_independently_of_child_count_and_skips_unrelated_threads()
-> Result<()> {
    use crate::delegation::{Caller, PeerKind};
    use crate::model::Delegation;
    use crate::records::{ReadThread, ThreadView};

    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let captain = create(&mut store, data.path())?;
    let other_peer = create(&mut store, data.path())?;
    let warp = store.create_warp("batch-test")?.id;
    store.assign_warp(&captain, Some(&warp))?;

    // Verify every batched query uses its index (zero full-table SCANs).
    let explain = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> Result<String> {
        let mut stmt = store.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let lines: Vec<String> = stmt
            .query_map(params, |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(lines.join("\n"))
    };
    let ids_param = serde_json::to_string(&[&captain])?;
    assert!(
        explain(crate::records::DIRECT_CHILDREN_SQL, &[&captain])?
            .contains("USING INDEX threads_parent")
    );
    assert!(
        explain(crate::records::BATCH_PENDING_QUESTIONS_SQL, &[&ids_param])?
            .contains("USING INDEX items_pending_questions")
    );
    assert!(
        explain(crate::records::BATCH_ACTIVE_REQUESTS_SQL, &[&ids_param])?
            .contains("USING INDEX requests_pending_by_thread")
    );
    assert!(
        explain(
            crate::records::BATCH_UNCONSUMED_PEER_INBOX_SQL,
            &[&ids_param]
        )?
        .contains("USING INDEX peer_inbox_pending")
    );
    assert!(
        explain(crate::records::BATCH_QUEUED_MESSAGES_SQL, &[&ids_param])?
            .contains("USING INDEX queued_messages_thread")
    );
    assert!(
        explain(crate::records::BATCH_UNRESOLVED_CHILDREN_SQL, &[&ids_param])?
            .contains("USING INDEX threads_parent")
    );
    assert!(
        explain(crate::records::BATCH_UNRESOLVED_OUTGOING_SQL, &[&ids_param])?
            .contains("USING INDEX requests_outstanding_peers")
    );

    // Helper to count SQL `SELECT` statements prepared during a closure.
    fn count_selects(
        store: &mut Store,
        run: impl FnOnce(&Store) -> Result<Value>,
    ) -> Result<(usize, Value)> {
        let selects = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = selects.clone();
        store
            .conn
            .authorizer(Some(move |ctx: rusqlite::hooks::AuthContext<'_>| {
                if matches!(ctx.action, rusqlite::hooks::AuthAction::Select) {
                    counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                rusqlite::hooks::Authorization::Allow
            }))?;
        let res = run(store);
        store.conn.authorizer(
            None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>,
        )?;
        Ok((selects.load(std::sync::atomic::Ordering::Relaxed), res?))
    }

    // Seed 2 delegated children first, then grow to 40 and assert constant query count.
    let spawn_child = |store: &mut Store, idx: usize| -> Result<String> {
        let cid = create(store, data.path())?;
        store.assign_warp(&cid, Some(&warp))?;
        store.delegate(&cid, &captain)?;
        if idx.is_multiple_of(4) {
            // Pending blocking question.
            store.ask_question(
                &cid,
                json!({"questions": [{"question": format!("Q-{idx}?")}]}),
            )?;
        }
        if idx % 4 == 1 {
            // Active request + queued message + unconsumed peer inbox event.
            store.enqueue_request(
                &cid,
                format!("work-{idx}"),
                vec![],
                vec![],
                Caller::Thread {
                    thread: captain.clone(),
                },
                None,
            )?;
            store.post_peer(
                &cid,
                &other_peer,
                None,
                PeerKind::Message,
                &format!("msg-{idx}"),
            )?;
        }
        if idx % 4 == 2 {
            // Grandchild makes `unresolvedWork = true`.
            let grand = create(store, data.path())?;
            store.assign_warp(&grand, Some(&warp))?;
            store.delegate(&grand, &cid)?;
        }
        if idx % 4 == 3 {
            // Finished grandchild makes `unresolvedWork = false`, unless outgoing request exists.
            let grand = create(store, data.path())?;
            store.assign_warp(&grand, Some(&warp))?;
            store.delegate(&grand, &cid)?;
            let mut g = store.thread(&grand)?;
            g.delegation = Some(Delegation::Finished);
            store.save_thread(&g)?;
            if idx == 3 {
                store.enqueue_request(
                    &other_peer,
                    "outgoing-from-child-3".into(),
                    vec![],
                    vec![],
                    Caller::Thread {
                        thread: cid.clone(),
                    },
                    None,
                )?;
            }
        }
        Ok(cid)
    };

    let mut child_ids = Vec::new();
    for i in 0..2 {
        child_ids.push(spawn_child(&mut store, i)?);
    }

    let read_state = |store: &Store| {
        store.read_thread(
            "",
            ReadThread {
                id: Some(captain.clone()),
                view: Some(ThreadView::State),
                before: None,
            },
        )
    };
    let batch_only = |store: &Store| {
        let parent = store.thread(&captain)?;
        let children = store.direct_children(&captain)?;
        let mut targets: Vec<&crate::model::Thread> = Vec::with_capacity(1 + children.len());
        targets.push(&parent);
        targets.extend(children.iter());
        Ok(json!(store.thread_states_for(&targets, false, &|_| true)?))
    };

    let (batch_selects_2, _) = count_selects(&mut store, batch_only)?;
    let (selects_2, state_2) = count_selects(&mut store, read_state)?;
    assert_eq!(state_2["children"].as_array().unwrap().len(), 2);

    // Add 38 more children (indices 2..40) with questions, requests, peer inbox,
    // queued messages, grandchildren, and outgoing requests.
    for i in 2..40 {
        child_ids.push(spawn_child(&mut store, i)?);
    }

    // Insert an undecodable unrelated thread row so any full `store.threads()` scan fails loudly.
    store.conn.execute(
        "INSERT INTO threads(id, body) VALUES('undecodable-unrelated', '{}')",
        [],
    )?;
    assert!(
        store.threads().is_err(),
        "undecodable row catches accidental store.threads() calls"
    );

    let (batch_selects_40, _) = count_selects(&mut store, batch_only)?;
    assert_eq!(
        batch_selects_40, batch_selects_2,
        "thread_states_for SQL query count must be strictly constant regardless of child count (2 children: {batch_selects_2}, 40 children: {batch_selects_40})"
    );

    let (selects_40, state_40) = count_selects(&mut store, read_state)?;
    // Adding 38 children (9 with pending Needs-you questions) adds at most 1 owner
    // PK lookup per open Needs-you question in `listed_needs`, zero per child in `view=state`.
    let added_questions = (2_usize..40).filter(|idx| idx.is_multiple_of(4)).count();
    assert_eq!(
        selects_40,
        selects_2 + added_questions,
        "read_thread(view=state) must not scale with child count (2 children: {selects_2}, 40 children: {selects_40}, added open questions: {added_questions})"
    );

    let children = state_40["children"].as_array().unwrap();
    assert_eq!(children.len(), 40);
    assert_eq!(state_40["unresolvedWork"], true);

    // Verify per-child state parity across all 40 children.
    let by_id: std::collections::HashMap<&str, &Value> = children
        .iter()
        .map(|c| (c["threadId"].as_str().unwrap(), c))
        .collect();
    for (idx, cid) in child_ids.iter().enumerate() {
        let entry = by_id[cid.as_str()];
        assert_eq!(
            entry["blockedOnQuestion"],
            idx.is_multiple_of(4),
            "child {idx}"
        );
        assert_eq!(
            entry["pendingQuestion"].is_object(),
            idx.is_multiple_of(4),
            "child {idx}"
        );
        assert_eq!(
            entry["queued"].as_array().unwrap().len(),
            usize::from(idx % 4 == 1),
            "child {idx}"
        );
        assert_eq!(
            entry["peerInbox"].as_array().unwrap().len(),
            usize::from(idx % 4 == 1),
            "child {idx}"
        );
        assert_eq!(
            entry["requests"].as_array().unwrap().len(),
            usize::from(idx % 4 == 1),
            "child {idx}"
        );
        let expected_unresolved = idx % 4 == 2 || idx == 3;
        assert_eq!(
            entry["unresolvedWork"], expected_unresolved,
            "child {idx} unresolvedWork mismatch"
        );
    }
    // Verify agent-scoped `read_thread` also succeeds without touching unrelated threads.
    let scoped_state = store.read_thread(
        &captain,
        ReadThread {
            id: None,
            view: Some(ThreadView::State),
            before: None,
        },
    )?;
    assert_eq!(scoped_state["children"].as_array().unwrap().len(), 40);
    assert_eq!(scoped_state["children"], state_40["children"]);
    Ok(())
}

#[tokio::test]
async fn peer_inbox_outstanding_uses_indexed_fast_path_and_tracks_orphans_across_upgrade_and_restore()
-> Result<()> {
    use crate::delegation::PeerKind;

    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = create(&mut store, data.path())?;
    let sender = create(&mut store, data.path())?;

    // Check EXPLAIN QUERY PLAN for both indexed paths.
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
    let fast_plan = explain(&store.conn, crate::records::PEER_INBOX_UNCONSUMED, &[&id])?;
    assert!(
        fast_plan.contains("USING INDEX peer_inbox_pending (recipient=? AND consumed=?)"),
        "expected peer_inbox_pending seek, got: {fast_plan}"
    );
    let bounded_plan = explain(
        &store.conn,
        crate::records::PEER_INBOX_OUTSTANDING_BOUNDED,
        &[&id, &5_i64],
    )?;
    assert!(
        bounded_plan
            .contains("USING INDEX peer_inbox_pending (recipient=? AND consumed=? AND seq<?)")
            || bounded_plan
                .contains("USING INDEX peer_inbox_pending (recipient=? AND consumed=? AND seq<=?)"),
        "expected bounded seq seek on peer_inbox_pending, got: {bounded_plan}"
    );

    // Fresh store: 200 modern consumed events keep orphan bound at Some(0) and
    // `read_thread(view=records)` scans zero consumed rows.
    for i in 0..200 {
        store.post_peer(
            &id,
            &sender,
            None,
            PeerKind::Message,
            &format!("modern-{i}"),
        )?;
    }
    let mut consumed_total = 0;
    loop {
        let taken = store.take_peers(&id, None)?.0.len();
        if taken == 0 {
            break;
        }
        consumed_total += taken;
    }
    assert_eq!(consumed_total, 200);
    assert_eq!(store.peer_inbox_orphan_bound()?, Some(0));

    let steps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = steps.clone();
    store.conn.progress_handler(
        50,
        Some(move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            false
        }),
    )?;
    let records = store.read_thread(&id, serde_json::from_value(json!({}))?)?;
    store.conn.progress_handler(0, None::<fn() -> bool>)?;
    assert_eq!(records["peerInbox"], json!([]));
    assert!(
        steps.load(std::sync::atomic::Ordering::Relaxed) < 50,
        "fast path must not scan 200 consumed rows (got {} progress ticks)",
        steps.load(std::sync::atomic::Ordering::Relaxed)
    );

    // Restoring a modern archive preserves `Some(0)`.
    store.archive_thread(&id)?;
    let archive_dir = store.archive_dir(&id);
    let restored_dir = tempfile::tempdir()?;
    let mut restored = Store::open(restored_dir.path())?;
    restored.restore_archive(&archive_dir)?;
    assert_eq!(restored.peer_inbox_orphan_bound()?, Some(0));

    // Deleting an item belonging to a soft-deleted thread (as `purge` does) must
    // NOT raise the orphan bound.
    let doomed = create(&mut store, data.path())?;
    let doomed_ev = store.post_peer(&doomed, &sender, None, PeerKind::Message, "doomed")?;
    store.take_peers(&doomed, None)?;
    store.delete_thread(&doomed)?;
    store.conn.execute(
        "DELETE FROM items WHERE thread_id=?1 AND id=?2",
        rusqlite::params![&doomed, &doomed_ev.id],
    )?;
    assert_eq!(store.peer_inbox_orphan_bound()?, Some(0));

    // Simulate an upgraded store with pre-existing `peer_inbox` rows (no maintenance marker):
    // reopening leaves `peer_inbox_orphan_bound() == None`, fallback still works, and
    // `verify_peer_inbox_orphans_if_needed` transitions it to `Some(max_orphan_seq)`.
    store.conn.execute(
        "INSERT INTO peer_inbox(recipient, body, consumed) VALUES(?1, json_object('id','legacy-orphan','kind','message','from',?2,'text','legacy','at','2026-01-01T00:00:00Z'), 1)",
        rusqlite::params![&id, &sender],
    )?;
    let orphan_seq: i64 = store.conn.last_insert_rowid();
    // Add 50 more modern consumed rows AFTER the legacy orphan.
    for i in 0..50 {
        store.post_peer(&id, &sender, None, PeerKind::Message, &format!("after-{i}"))?;
    }
    while !store.take_peers(&id, None)?.0.is_empty() {}
    store.conn.execute(
        "DELETE FROM maintenance WHERE task=?1",
        [crate::records::PEER_INBOX_ORPHANS_TASK],
    )?;
    drop(store);

    let core = crate::projector_tests::core(data.path())?;
    assert_eq!(core.state.reader.lock().peer_inbox_orphan_bound()?, None);

    // Calling `read_thread` via workflow ("details" with agentRead=true) triggers the
    // one-time chunked verification and returns the exact legacy orphan row.
    let via_workflow = crate::workflow::execute(
        &core,
        &id,
        "details",
        json!({"id": id, "view": "records", "agentRead": true}),
        false,
    )
    .await?;
    assert_eq!(
        core.state.reader.lock().peer_inbox_orphan_bound()?,
        Some(orphan_seq)
    );
    let inbox_ids: Vec<&str> = via_workflow["peerInbox"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["event"]["id"].as_str())
        .collect();
    assert_eq!(inbox_ids, vec!["legacy-orphan"]);
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn pr_context_projects_only_urls_using_indexes_and_ignores_non_string_urls() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = create(&mut store, data.path())?;
    let child = create(&mut store, data.path())?;
    let warp = store.create_warp("pr-ctx")?.id;
    store.assign_warp(&owner, Some(&warp))?;
    store.assign_warp(&child, Some(&warp))?;
    store.delegate(&child, &owner)?;

    store.save_pr(
        &owner,
        json!({
            "id": "https://github.com/acme/repo/pull/10",
            "url": "https://github.com/acme/repo/pull/10",
            "number": 10,
            "state": "MERGED",
            "checkDetails": [{"name": "huge", "summary": "x".repeat(4096)}],
        }),
    )?;
    store.save_pr(
        &child,
        json!({
            "id": "https://github.com/acme/repo/pull/11",
            "url": "https://github.com/acme/repo/pull/11",
            "number": 11,
            "state": "OPEN",
        }),
    )?;
    // Malformed row with non-string `$.url` must be skipped cleanly, not error.
    store.conn.execute(
        "INSERT INTO prs(id, thread_id, body) VALUES('bad-pr', ?1, '{\"url\":123}')",
        [&owner],
    )?;

    assert_eq!(
        store.pr_context(&owner)?,
        crate::pr_report::PrContext::Known(vec![
            "https://github.com/acme/repo/pull/11".into(),
            "https://github.com/acme/repo/pull/10".into(),
        ])
    );
    assert_eq!(
        store.pr_context(&child)?,
        crate::pr_report::PrContext::Known(vec!["https://github.com/acme/repo/pull/11".into(),])
    );
    Ok(())
}
