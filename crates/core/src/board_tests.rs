use std::sync::Arc;

use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    board::Board,
    needs_human::{DecisionPriority, DeclaredKind},
    store::Store,
    store_tests::create,
};

const PR: &str = "https://github.com/acme/app/pull/7";

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn board(store: &mut Store, thread: &str, call: Value) -> Result<Value> {
    let call: Board = serde_json::from_value(call)?;
    store.board(thread, call)
}

fn action_card(store: &mut Store, thread: &str, card: Value) -> Result<String> {
    let declared = store.declare_needs(thread, None, &[serde_json::from_value(card)?])?;
    Ok(declared[0]["id"].as_str().unwrap().to_owned())
}

fn resolution(store: &Store, id: &str) -> Result<Option<String>> {
    Ok(store.conn.query_row(
        "SELECT json_extract(body,'$.resolution') FROM human_decisions WHERE id=?1",
        [id],
        |row| row.get(0),
    )?)
}

fn listed(store: &Store, id: &str) -> Result<Option<DeclaredKind>> {
    Ok(store
        .needs_human(None)?
        .into_iter()
        .find(|need| need.id == id)
        .and_then(|need| need.declared_kind))
}

fn open_pr(state: &str) -> Value {
    json!({"id":PR,"url":PR,"number":7,"title":"Change","state":state,"isDraft":false,"headRefOid":"head-1","checks":"passed","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","reviewDecision":"APPROVED","unresolvedReviews":0})
}

#[test]
fn add_posts_each_kind_to_the_board_without_a_message() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let items = |store: &Store| -> Result<i64> {
        Ok(store.conn.query_row(
            "SELECT count(*) FROM items WHERE thread_id=?1",
            [&owner],
            |row| row.get(0),
        )?)
    };
    let before = items(&store)?;
    let merge = board(
        &mut store,
        &owner,
        json!({"op":"add","kind":"merge","title":"Merge #7","url":PR}),
    )?;
    assert_eq!(
        items(&store)?,
        before,
        "a merge item posts no transcript item"
    );
    let decision = board(
        &mut store,
        &owner,
        json!({"op":"add","kind":"decision","title":"Port","question":"Which port?","blocked_on":"Pick the port","options":["8080","9090"]}),
    )?;
    assert!(
        serde_json::from_value::<Board>(
            json!({"op":"add","kind":"action","title":"Mint Tailscale keys"})
        )
        .is_err(),
        "a thread posts no action card: what only the user can do is a decision"
    );
    let id = |posted: &Value| posted["item"]["id"].as_str().unwrap().to_owned();
    assert_eq!(listed(&store, &id(&merge))?, Some(DeclaredKind::PrApproval));
    assert_eq!(
        listed(&store, &id(&decision))?,
        Some(DeclaredKind::Decision)
    );
    assert!(
        board(
            &mut store,
            &owner,
            json!({"op":"add","kind":"merge","title":"No PR"})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn update_keeps_the_id_unless_its_identity_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let id = action_card(
        &mut store,
        &owner,
        json!({"kind":"action","title":"Mint keys","body":"Run `fleetctl auth`."}),
    )?;

    let same = board(&mut store, &owner, json!({"op":"update","item":id}))?;
    assert_eq!(same["item"]["id"], id.as_str());

    let renamed = board(
        &mut store,
        &owner,
        json!({"op":"update","item":id,"title":"Mint Tailscale keys"}),
    )?;
    let new_id = renamed["item"]["id"].as_str().unwrap();
    assert_ne!(new_id, id);
    assert_eq!(renamed["replaced"], id.as_str());
    assert_eq!(resolution(&store, &id)?.as_deref(), Some("replaced"));
    let listed = board(&mut store, &owner, json!({"op":"list"}))?;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed["items"][0]["kind"], "action");
    assert_eq!(listed["items"][0]["title"], "Mint Tailscale keys");
    assert_eq!(listed["items"][0]["body"], "Run `fleetctl auth`.");
    Ok(())
}

#[test]
fn update_changes_a_decisions_context_and_clears_its_recommendation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let added = board(
        &mut store,
        &owner,
        json!({"op":"add","kind":"decision","title":"Pick a region","question":"Which region?","blocked_on":"Pick one.","options":["us","eu"],"context":"Latency favours us.","recommendation":"us","priority":"p2"}),
    )?;
    let id = added["item"]["id"].as_str().unwrap().to_owned();
    let need = |store: &Store| {
        store
            .needs_human(None)
            .unwrap()
            .into_iter()
            .find(|need| need.title == "Pick a region")
            .unwrap()
    };
    assert_eq!(need(&store).recommendation.as_deref(), Some("us"));

    let dropped = board(
        &mut store,
        &owner,
        json!({"op":"update","item":id,"options":["eu","ap"]}),
    );
    assert!(
        dropped.is_err(),
        "options that drop the recommendation must be refused"
    );

    board(
        &mut store,
        &owner,
        json!({"op":"update","item":id,"context":"The EU customer signed.","recommendation":""}),
    )?;
    let updated = need(&store);
    assert_eq!(updated.context.as_deref(), Some("The EU customer signed."));
    assert_eq!(updated.recommendation, None);
    assert!(updated.recommendations.is_empty());
    assert_eq!(updated.priority, Some(DecisionPriority::P2));
    Ok(())
}

#[test]
fn board_supports_multiple_recommendations_and_clears_without_stale_entries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let need = |store: &Store| {
        store
            .needs_human(None)
            .unwrap()
            .into_iter()
            .find(|need| need.title == "File notes")
            .unwrap()
    };

    // Refuses multiple recommendations when multiple=false.
    let refused = board(
        &mut store,
        &owner,
        json!({
            "op": "add",
            "kind": "decision",
            "title": "File notes",
            "question": "Which notes?",
            "blocked_on": "Choose notes.",
            "options": ["A", "B", "C"],
            "multiple": false,
            "recommendations": ["A", "B"]
        }),
    );
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .contains("multiple recommendations require multiple=true")
    );

    let added = board(
        &mut store,
        &owner,
        json!({
            "op": "add",
            "kind": "decision",
            "title": "File notes",
            "question": "Which notes?",
            "blocked_on": "Choose notes.",
            "options": ["A", "B", "C"],
            "multiple": true,
            "recommendations": ["A", "B", "C"]
        }),
    )?;
    let id = added["item"]["id"].as_str().unwrap().to_owned();
    assert_eq!(need(&store).recommendation.as_deref(), Some("A"));
    assert_eq!(need(&store).recommendations, vec!["A", "B", "C"]);

    // Updating context preserves all recommendations.
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "context": "All three are ready."}),
    )?;
    assert_eq!(need(&store).recommendation.as_deref(), Some("A"));
    assert_eq!(need(&store).recommendations, vec!["A", "B", "C"]);

    // Dropping multiple=true while >1 recommendation exists is refused.
    assert!(
        board(
            &mut store,
            &owner,
            json!({"op": "update", "item": id, "multiple": false})
        )
        .is_err()
    );

    // Dropping an option that is recommended is refused.
    assert!(
        board(
            &mut store,
            &owner,
            json!({"op": "update", "item": id, "options": ["A", "B"]})
        )
        .is_err()
    );

    // Replacing with a single recommendation replaces both fields without leaving stale entries.
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "recommendation": "B"}),
    )?;
    assert_eq!(need(&store).recommendation.as_deref(), Some("B"));
    assert_eq!(need(&store).recommendations, vec!["B"]);

    // Replacing via recommendation array sets both fields.
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "recommendation": ["A", "C"]}),
    )?;
    assert_eq!(need(&store).recommendation.as_deref(), Some("A"));
    assert_eq!(need(&store).recommendations, vec!["A", "C"]);

    // Clearing via `recommendation: ""` clears both fields.
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "recommendation": ""}),
    )?;
    assert_eq!(need(&store).recommendation, None);
    assert!(need(&store).recommendations.is_empty());

    // Set again and clear via `recommendations: []` — both fields must be empty.
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "recommendations": ["A", "B"]}),
    )?;
    assert_eq!(need(&store).recommendations, vec!["A", "B"]);
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "recommendations": []}),
    )?;
    assert_eq!(need(&store).recommendation, None);
    assert!(need(&store).recommendations.is_empty());

    // Set again and clear via `recommendation: []` — both fields must be empty.
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "recommendations": ["B", "C"]}),
    )?;
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "recommendation": []}),
    )?;
    assert_eq!(need(&store).recommendation, None);
    assert!(need(&store).recommendations.is_empty());

    // Simulate an older DB declaration with only `recommendation` (no `recommendations` key):
    // updating context preserves it, dropping it from options is refused, and `recommendations: []` clears it.
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "recommendation": "A"}),
    )?;
    store.conn.execute(
        "UPDATE human_decisions SET body = json_remove(body, '$.recommendations', '$.declaration.recommendations') WHERE id = ?1",
        [&id],
    )?;
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "context": "Legacy row context update."}),
    )?;
    assert_eq!(need(&store).recommendation.as_deref(), Some("A"));
    assert_eq!(need(&store).recommendations, vec!["A"]);
    store.conn.execute(
        "UPDATE human_decisions SET body = json_remove(body, '$.recommendations', '$.declaration.recommendations') WHERE id = ?1",
        [&id],
    )?;
    assert!(
        board(
            &mut store,
            &owner,
            json!({"op": "update", "item": id, "options": ["B", "C"]})
        )
        .is_err()
    );
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": id, "recommendations": []}),
    )?;
    assert_eq!(need(&store).recommendation, None);
    assert!(need(&store).recommendations.is_empty());

    // Simulate an older DB declaration with `recommendation: ""` and no options:
    // updating only its context must still succeed and normalize recommendation to None.
    let free = board(
        &mut store,
        &owner,
        json!({
            "op": "add",
            "kind": "decision",
            "title": "Free text",
            "question": "Any preference?",
            "blocked_on": "Share preference.",
            "context": "Initial."
        }),
    )?;
    let free_id = free["item"]["id"].as_str().unwrap().to_owned();
    store.conn.execute(
        "UPDATE human_decisions SET body = json_set(body, '$.recommendation', '', '$.declaration.recommendation', '') WHERE id = ?1",
        [&free_id],
    )?;
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": free_id, "context": "Updated context."}),
    )?;
    let updated_free = store
        .needs_human(None)?
        .into_iter()
        .find(|need| need.id == free_id)
        .unwrap();
    assert_eq!(updated_free.context.as_deref(), Some("Updated context."));
    assert_eq!(updated_free.recommendation, None);
    assert!(updated_free.recommendations.is_empty());

    // A recommendation carrying citation markers is canonicalized to its exact matching option
    // before persistence so an older build validating `options.contains(recommendation)` after
    // rollback still accepts a context-only board update.
    let marker = "\u{E200}cite\u{E202}turn0view0\u{E201}";
    let cited = board(
        &mut store,
        &owner,
        json!({
            "op": "add",
            "kind": "decision",
            "title": "Cited choice",
            "question": "Which cited option?",
            "blocked_on": "Choose options.",
            "options": ["Alpha", "Beta"],
            "multiple": true,
            "recommendations": [format!("Alpha {marker}"), format!("Beta {marker}")]
        }),
    )?;
    let cited_id = cited["item"]["id"].as_str().unwrap().to_owned();
    let stored_decl: Value = serde_json::from_str(&store.conn.query_row(
        "SELECT json_extract(body, '$.declaration') FROM human_decisions WHERE id = ?1",
        [&cited_id],
        |row| row.get::<_, String>(0),
    )?)?;
    let stored_options: Vec<String> = serde_json::from_value(stored_decl["options"].clone())?;
    let stored_rec = stored_decl["recommendation"].as_str().unwrap().to_owned();
    assert_eq!(stored_rec, "Alpha");
    assert!(
        stored_options.contains(&stored_rec),
        "persisted declaration.recommendation must match options exactly for rollback"
    );
    assert_eq!(stored_decl["recommendations"], json!(["Alpha", "Beta"]));
    // Simulate an older daemon reading only `recommendation` (dropping `recommendations`) and
    // performing a context-only update using exact `options.contains(...)`.
    store.conn.execute(
        "UPDATE human_decisions SET body = json_remove(body, '$.recommendations', '$.declaration.recommendations') WHERE id = ?1",
        [&cited_id],
    )?;
    board(
        &mut store,
        &owner,
        json!({"op": "update", "item": cited_id, "context": "Updated after rollback."}),
    )?;
    let cited_after = store
        .needs_human(None)?
        .into_iter()
        .find(|need| need.id == cited_id)
        .unwrap();
    assert_eq!(
        cited_after.context.as_deref(),
        Some("Updated after rollback.")
    );
    assert_eq!(cited_after.recommendation.as_deref(), Some("Alpha"));

    Ok(())
}

#[test]
fn resolve_and_list_cover_only_this_threads_open_items() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let other = create(&mut store, root.path())?;
    action_card(
        &mut store,
        &owner,
        json!({"kind":"action","title":"Mint keys"}),
    )?;
    let kept = board(
        &mut store,
        &owner,
        json!({"op":"add","kind":"merge","title":"Merge #7","url":PR}),
    )?;
    action_card(
        &mut store,
        &other,
        json!({"kind":"action","title":"Someone else's"}),
    )?;
    assert!(
        board(
            &mut store,
            &other,
            json!({"op":"resolve","item":"Mint keys"})
        )
        .is_err()
    );

    let resolved = board(
        &mut store,
        &owner,
        json!({"op":"resolve","item":"Mint keys"}),
    )?;
    let id = resolved["id"].as_str().unwrap();
    assert_eq!(
        resolution(&store, id)?.as_deref(),
        Some("resolved_by_thread")
    );

    let listed = board(&mut store, &owner, json!({"op":"list"}))?;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{listed}");
    assert_eq!(items[0]["id"], kept["item"]["id"]);
    assert_eq!(items[0]["kind"], "pr_approval");
    Ok(())
}

#[tokio::test]
async fn a_merge_item_posted_by_board_resolves_when_its_pr_merges_without_attach_pr() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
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
    let core = Core::new(Arc::new(state), Arc::new(Silent), Arc::new(NoopPlatform));

    let posted = crate::workflow::execute(
        &core,
        &owner,
        "board",
        json!({"op":"add","kind":"merge","title":"Merge #7","url":PR}),
        true,
    )
    .await?;
    let id = posted["item"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        listed(&core.state.store.lock(), &id)?,
        Some(DeclaredKind::PrApproval)
    );
    crate::workflow::record_pr(&core, &owner, open_pr("MERGED"))?;
    let store = core.state.store.lock();
    assert_eq!(listed(&store, &id)?, None);
    assert_eq!(resolution(&store, &id)?.as_deref(), Some("pr_merged"));
    let attached: i64 = store
        .conn
        .query_row("SELECT count(*) FROM prs", [], |row| row.get(0))?;
    assert_eq!(attached, 0);
    Ok(())
}
