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
    assert_eq!(updated.priority, Some(DecisionPriority::P2));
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
