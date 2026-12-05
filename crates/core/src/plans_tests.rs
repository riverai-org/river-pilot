use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    delegation::{Caller, RequestState},
    model::{Delegation, Workspace},
    plans::DelegatePlan,
    store::Store,
};

fn source(store: &mut Store) -> Result<(String, Value)> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Source",
        Workspace {
            cwd: "/workspace".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    store.patch(
        json!({"id":id,"model":"model","effort":"high","window":123,"instructions":"source only"}),
    )?;
    let plan = store.create_plan(
        &id,
        json!({
            "name":"Plan", "overview":"Overview", "plan":"# Work",
            "todos":[{"id":"task","content":"Work","status":"in_progress"}],
        }),
    )?;
    Ok((id, plan))
}

fn handoff(plan: &Value, relationship: &str) -> Result<DelegatePlan> {
    Ok(serde_json::from_value(json!({
        "plan":plan["id"],"revision":plan["revision"],
        "prompt":"Continue reviewing this plan without implementing it.",
        "relationship":relationship,
    }))?)
}

#[test]
fn delegation_rejects_an_inherited_long_title_without_transferring_the_plan() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let (owner, mut plan) = source(&mut store)?;
    plan["title"] = json!("a".repeat(41));
    let plan = store.update_artifact(&owner, &plan)?;
    let before = store.details(&owner)?;
    assert_eq!(
        store
            .delegate_plan(&owner, handoff(&plan, "child")?)
            .unwrap_err()
            .to_string(),
        "title is 41 chars; keep thread titles to ≤40 (a name, not a brief — put details in the prompt)",
    );
    assert_eq!(store.threads()?.len(), 1);
    assert_eq!(store.details(&owner)?["artifacts"], before["artifacts"]);
    assert!(store.warps()?.is_empty());
    let mut input = handoff(&plan, "child")?;
    input.title = Some("Short name".into());
    let delegated = store.delegate_plan(&owner, input)?;
    assert_eq!(delegated["thread"]["title"], "Short name");
    Ok(())
}

#[test]
fn delegated_plan_archives_restore_ownership_history_and_reject_foreign_revisions() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let (owner, original) = source(&mut store)?;
    let first = store.delegate_plan(&owner, handoff(&original, "child")?)?;
    let middle = first["thread"]["id"].as_str().unwrap();
    let second = store.delegate_plan(middle, handoff(&first["plan"], "top_level")?)?;
    let target = second["thread"]["id"].as_str().unwrap();
    for id in [&owner, middle, target] {
        store.archive_thread(id)?;
    }
    let fresh = tempfile::tempdir()?;
    let mut restored = Store::open(fresh.path())?;
    for id in [target, middle, &owner] {
        restored.restore_archive(&store.archive_dir(id))?;
    }
    assert_eq!(
        restored.details(target)?["artifacts"],
        json!([second["plan"]])
    );
    for id in [&owner, middle] {
        assert!(
            restored.details(id)?["artifacts"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            restored.details(id)?["delegatedPlans"],
            json!([second["plan"]])
        );
    }
    let revisions = crate::store::rows(
        &restored.conn,
        "SELECT body FROM artifact_revisions WHERE id=?1 ORDER BY revision",
        [original["id"].as_str().unwrap()],
    )?;
    assert_eq!(
        revisions,
        vec![original, first["plan"].clone(), second["plan"].clone()]
    );
    let path = store.archive_dir(target).join("manifest.json");
    let archive: Value = serde_json::from_str(&fs_err::read_to_string(&path)?)?;
    for field in ["threadId", "id"] {
        let mut corrupt = archive.clone();
        corrupt["artifactRevisions"][0][field] = json!(Uuid::new_v4().to_string());
        fs_err::write(&path, serde_json::to_vec(&corrupt)?)?;
        let fresh = tempfile::tempdir()?;
        let mut rejected = Store::open(fresh.path())?;
        assert!(rejected.restore_archive(&path).is_err());
        assert!(rejected.thread(target).is_err());
    }
    Ok(())
}

#[test]
fn delegated_plan_uses_the_requested_context_window_not_the_sources_override() -> Result<()> {
    for context_window in [None, Some(1_000_000)] {
        let data = tempfile::tempdir()?;
        let mut store = Store::open(data.path())?;
        let (owner, plan) = source(&mut store)?;
        store.patch(json!({"id": owner, "contextWindow": 272_000}))?;
        let mut input = handoff(&plan, "top_level")?;
        input.context_window = context_window;
        let result = store.delegate_plan(&owner, input)?;
        let target = result["thread"]["id"].as_str().unwrap();
        let thread = store.thread(target)?;
        assert_eq!(thread.model, store.thread(&owner)?.model);
        assert_eq!(thread.context_window, context_window);
        assert_eq!(thread.window, 0);
        assert_eq!(
            store.details(target)?["thread"]["contextWindow"],
            json!(context_window)
        );
    }
    Ok(())
}

#[test]
fn delegate_plan_moves_ownership_history_and_queues_a_peer_request() -> Result<()> {
    for relationship in ["top_level", "child"] {
        let data = tempfile::tempdir()?;
        let mut store = Store::open(data.path())?;
        let (owner, original) = source(&mut store)?;
        let result = store.delegate_plan(&owner, handoff(&original, relationship)?)?;
        let target = result["thread"]["id"].as_str().unwrap();
        let thread = store.thread(target)?;
        assert_eq!(
            thread.parent.as_deref(),
            (relationship == "child").then_some(owner.as_str())
        );
        assert_eq!(
            thread.delegation,
            (relationship == "child").then_some(Delegation::Working)
        );
        assert_eq!(thread.warp, store.thread(&owner)?.warp);
        assert!(thread.warp.is_some());
        assert_eq!(thread.cwd, "/workspace");
        assert_eq!(thread.model, "model");
        assert_eq!(thread.effort, "high");
        assert_eq!(thread.window, 0);
        assert_eq!(thread.context_window, None);
        assert!(thread.instructions.is_empty());
        assert_eq!(
            thread.document,
            format!("artifact:{}", original["id"].as_str().unwrap())
        );
        assert!(store.thread(&owner)?.document.is_empty());
        let plan = &result["plan"];
        assert_eq!(plan["id"], original["id"]);
        assert_eq!(plan["todos"], original["todos"]);
        assert_eq!(plan["text"], original["text"]);
        assert_eq!(
            plan["revision"].as_u64(),
            original["revision"].as_u64().map(|r| r + 1)
        );
        assert_eq!(plan["previousOwners"], json!([owner]));
        assert!(
            store.details(&owner)?["artifacts"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.details(&owner)?["delegatedPlans"], json!([plan]));
        assert_eq!(store.details(target)?["artifacts"], json!([plan]));
        let old_revision: String = store.conn.query_row(
            "SELECT body FROM artifact_revisions WHERE id=?1 AND revision=?2",
            rusqlite::params![original["id"].as_str(), original["revision"].as_i64()],
            |row| row.get(0),
        )?;
        assert_eq!(serde_json::from_str::<Value>(&old_revision)?, original);
        assert!(
            store
                .update_plan(
                    &owner,
                    json!({"id":plan["id"],"revision":plan["revision"],"name":"Stolen"})
                )
                .is_err()
        );
        assert!(
            store
                .plan_build_prompt(
                    &owner,
                    plan["id"].as_str().unwrap(),
                    plan["revision"].as_u64().unwrap()
                )
                .is_err()
        );
        let updated = store.update_plan(
            target,
            json!({"id":plan["id"],"revision":plan["revision"],"overview":"Updated"}),
        )?;
        assert_eq!(updated["previousOwners"], json!([owner]));
        let requests = store.requests(target, RequestState::Queued)?;
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].caller,
            Caller::Thread {
                thread: owner.clone()
            }
        );
        assert_eq!(requests[0].id, result["requestId"]);
        assert!(store.unresolved_work(&owner)?);
        assert_eq!(
            store.queued(Some(target))?[0].from.as_deref(),
            Some(owner.as_str())
        );
        drop(store);
        let reopened = Store::open(data.path())?;
        assert_eq!(
            reopened.details(&owner)?["delegatedPlans"][0]["threadId"],
            target
        );
        assert_eq!(reopened.requests(target, RequestState::Queued)?.len(), 1);
    }
    Ok(())
}

#[test]
fn delegate_plan_rejects_invalid_handoffs_without_side_effects() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let (owner, plan) = source(&mut store)?;
    let mut stale = handoff(&plan, "top_level")?;
    stale.revision += 1;
    assert!(store.delegate_plan(&owner, stale).is_err());
    let mut blank = handoff(&plan, "top_level")?;
    blank.prompt.clear();
    assert!(store.delegate_plan(&owner, blank).is_err());
    let mut title = handoff(&plan, "top_level")?;
    title.title = Some(" ".into());
    assert!(store.delegate_plan(&owner, title).is_err());
    let completed = store.update_plan(
        &owner,
        json!({"id":plan["id"],"revision":plan["revision"],"state":"completed"}),
    )?;
    assert!(
        store
            .delegate_plan(&owner, handoff(&completed, "child")?)
            .is_err()
    );
    let active = store.update_plan(
        &owner,
        json!({"id":plan["id"],"revision":completed["revision"],"state":"active"}),
    )?;
    let trashed = store.set_plan_trashed(
        &owner,
        plan["id"].as_str().unwrap(),
        active["revision"].as_u64().unwrap(),
        true,
    )?;
    assert!(
        store
            .delegate_plan(&owner, handoff(&trashed, "child")?)
            .is_err()
    );
    assert_eq!(store.threads()?.len(), 1);
    assert!(store.warps()?.is_empty());
    assert!(store.queued(None)?.is_empty());
    Ok(())
}

#[test]
fn delegate_plan_rolls_back_thread_plan_warp_and_request_together() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let (owner, plan) = source(&mut store)?;
    store.conn.execute_batch("CREATE TRIGGER reject_request BEFORE INSERT ON requests BEGIN SELECT RAISE(ABORT,'request failed'); END;")?;
    assert!(
        store
            .delegate_plan(&owner, handoff(&plan, "child")?)
            .is_err()
    );
    assert_eq!(store.threads()?.len(), 1);
    assert!(store.warps()?.is_empty());
    assert!(store.queued(None)?.is_empty());
    assert_eq!(store.details(&owner)?["artifacts"], json!([plan]));
    assert!(store.thread(&owner)?.warp.is_none());
    assert!(!store.thread(&owner)?.document.is_empty());
    store.conn.execute_batch("DROP TRIGGER reject_request;")?;
    store.delegate_plan(&owner, handoff(&plan, "child")?)?;
    assert!(
        store
            .delegate_plan(&owner, handoff(&plan, "child")?)
            .is_err()
    );
    assert_eq!(store.threads()?.len(), 2);
    Ok(())
}

#[test]
fn delegate_plan_keeps_backlinks_across_transfers_and_preserves_family_order() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let (owner, plan) = source(&mut store)?;
    let first = store.delegate_plan(&owner, handoff(&plan, "child")?)?;
    let child = first["thread"]["id"].as_str().unwrap();
    let second = store.delegate_plan(child, handoff(&first["plan"], "child")?)?;
    let grandchild = second["thread"]["id"].as_str().unwrap();
    let warp = store.thread(&owner)?.warp.unwrap();
    store.delete_warp(&warp)?;
    let other = store.create_plan(
        child,
        json!({"name":"Other", "overview":"Other", "plan":"# Other"}),
    )?;
    let third = store.delegate_plan(child, handoff(&other, "top_level")?)?;
    let independent = third["thread"]["id"].as_str().unwrap();
    assert!(store.thread(independent)?.parent.is_none());
    let new_warp = store.thread(independent)?.warp;
    for id in [&owner, child, grandchild] {
        assert_eq!(store.thread(id)?.warp, new_warp);
    }
    let order: Vec<String> = store
        .threads()?
        .into_iter()
        .map(|thread| thread.id)
        .collect();
    assert_eq!(
        order,
        [
            owner.clone(),
            child.to_owned(),
            grandchild.to_owned(),
            independent.to_owned()
        ]
    );
    assert_eq!(
        store.details(&owner)?["delegatedPlans"][0]["threadId"],
        grandchild
    );
    let updated = store.update_plan(
        grandchild,
        json!({"id":plan["id"],"revision":second["plan"]["revision"],"state":"completed"}),
    )?;
    assert_eq!(updated["previousOwners"], json!([owner, child]));
    Ok(())
}

#[test]
fn a_document_saved_as_a_bare_plan_id_becomes_the_plan() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (id, plan) = {
        let mut store = Store::open(root.path())?;
        source(&mut store)?
    };
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    {
        let mut store = Store::open(root.path())?;
        let mut thread = store.thread(&id)?;
        thread.document = plan_id.clone();
        store.save_thread(&thread)?;
        for document in [Uuid::new_v4().to_string(), "docs/notes.md".to_owned()] {
            let (other, _) = source(&mut store)?;
            let mut other = store.thread(&other)?;
            other.document = document;
            store.save_thread(&other)?;
        }
    }
    let store = Store::open(root.path())?;
    assert_eq!(store.thread(&id)?.document, format!("artifact:{plan_id}"));
    let others: Vec<_> = store
        .threads()?
        .into_iter()
        .filter(|thread| thread.id != id)
        .collect();
    assert!(
        others.iter().any(|thread| thread.document.is_empty()),
        "an unknown bare id is cleared"
    );
    assert!(
        others
            .iter()
            .any(|thread| thread.document == "docs/notes.md"),
        "a file path is left for the window to open"
    );
    Ok(())
}

#[test]
fn opening_a_plan_by_its_bare_id_saves_the_artifact_reference() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (_, plan) = source(&mut store)?;
    let plan_id = plan["id"].as_str().unwrap();
    assert_eq!(store.document_ref(plan_id)?, format!("artifact:{plan_id}"));
    assert_eq!(store.document_ref("docs/notes.md")?, "docs/notes.md");
    assert_eq!(store.document_ref("needs")?, "needs");
    assert!(store.document_ref(&Uuid::new_v4().to_string()).is_err());
    Ok(())
}
