use std::{future::Future, path::Path, pin::Pin, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    model::Workspace,
    peers::Peer,
    session::{Request, handle_in},
    store::Store,
    workflow::execute,
};

fn workspace() -> Workspace {
    Workspace {
        cwd: "/workspace".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn thread(store: &mut Store, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(&id, title, workspace())?;
    Ok(id)
}

#[test]
fn a_brief_round_trips_through_the_store() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = thread(&mut store, "Owner")?;
    let created = store.create_brief(
        &owner,
        json!({"title":"Research state","summary":"Where it stands","text":"# Findings"}),
    )?;
    assert_eq!(created["kind"], "brief");
    assert_eq!(created["revision"], 1);
    let id = created["id"].as_str().unwrap();

    let stale = store.update_brief(&owner, json!({"id":id,"revision":0,"text":"lost"}));
    assert!(stale.unwrap_err().to_string().contains("changed since"));
    let other = thread(&mut store, "Other")?;
    assert!(
        store
            .update_brief(&other, json!({"id":id,"revision":1,"text":"theirs"}))
            .is_err()
    );

    let updated = store.update_brief(&owner, json!({"id":id,"revision":1,"text":"# Revised"}))?;
    assert_eq!(updated["revision"], 2);
    assert_eq!(updated["title"], "Research state");

    let saved = store.plan(id)?;
    assert_eq!(saved["text"], "# Revised");
    assert_eq!(store.revisions(&owner, id)?.len(), 2);

    let plan = store.create_plan(
        &owner,
        json!({"name":"Plan","overview":"Overview","plan":"Steps"}),
    )?;
    let refused = store.update_brief(
        &owner,
        json!({"id":plan["id"],"revision":plan["revision"],"text":"x"}),
    );
    assert!(refused.unwrap_err().to_string().contains("not a brief"));
    Ok(())
}

#[tokio::test]
async fn agent_tools_create_update_and_list_briefs() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = {
        let mut store = core.state.store.lock();
        let id = thread(&mut store, "Writer")?;
        let mut writer = store.thread(&id)?;
        writer.active_turn = true;
        store.save_thread(&writer)?;
        store.create_plan(
            &id,
            json!({"name":"Plan","overview":"Overview","plan":"Steps"}),
        )?;
        id
    };

    let created = execute(
        &core,
        &id,
        "create_brief",
        json!({"title":"Hourly brief","summary":"Quiet hour","text":"Nothing moved."}),
        true,
    )
    .await?;
    assert!(
        created.get("text").is_none(),
        "the agent gets no echo of its body"
    );
    let brief = created["id"].as_str().unwrap().to_owned();

    let updated = execute(
        &core,
        &id,
        "update_brief",
        json!({"id":brief,"revision":1,"summary":"One merge"}),
        true,
    )
    .await?;
    assert_eq!(updated["revision"], 2);

    let listed = execute(&core, &id, "read_brief", json!({}), true).await?;
    let briefs = listed["briefs"].as_array().unwrap();
    assert_eq!(briefs.len(), 1, "plans are not listed: {listed}");
    assert_eq!(briefs[0]["id"], brief);
    assert_eq!(briefs[0]["summary"], "One merge");
    assert!(briefs[0].get("text").is_none());

    let read = execute(&core, &id, "read_brief", json!({"id":brief}), true).await?;
    assert_eq!(read["text"], "Nothing moved.");
    core.state.agent.shutdown();
    Ok(())
}

struct Quiet;

impl Events for Quiet {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn core(root: &Path) -> Result<Core> {
    let state = Arc::new(State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        Store::open(root)?,
        Config::default(),
        None,
    )?);
    Ok(Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform)))
}

fn activate_turn(store: &mut Store, id: &str) -> Result<()> {
    let mut t = store.thread(id)?;
    t.active_turn = true;
    store.save_thread(&t)?;
    Ok(())
}

fn insert_artifact(store: &Store, id: &str, thread_id: &str, kind: &str, text: &str) -> Result<()> {
    let body = json!({
        "id": id,
        "threadId": thread_id,
        "kind": kind,
        "revision": 1,
        "title": format!("{kind} {id}"),
        "summary": format!("Summary for {id}"),
        "text": text,
        "at": "2026-12-01T00:00:00Z",
    });
    store.conn.execute(
        "INSERT INTO artifacts(id,thread_id,body) VALUES(?1,?2,?3)",
        rusqlite::params![id, thread_id, body.to_string()],
    )?;
    Ok(())
}

fn add_unlinked_replica(store: &mut Store, host: &str) -> Result<()> {
    let remote_id = Uuid::new_v4().to_string();
    let mut remote = store.new_thread(&remote_id, "Stale replica", &workspace())?;
    remote.host = host.into();
    store.replica_put_thread(&remote)?;
    Ok(())
}

#[tokio::test]
async fn local_briefs_read_by_prefix_and_scheme_even_with_unlinked_peer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let brief_id = "136f81e9-a0a7-4769-bd0e-b7a3d36da0b8";
    let same_prefix_plan_id = "136f81e9-1111-4769-bd0e-b7a3d36da0b8";
    let second_brief_id = "136f81e9-2222-4769-bd0e-b7a3d36da0b8";

    let (reader_id, author_id) = {
        let mut store = core.state.store.lock();
        let author = thread(&mut store, "Author")?;
        let reader = thread(&mut store, "Reader")?;
        activate_turn(&mut store, &reader)?;
        insert_artifact(&store, brief_id, &author, "brief", "Local findings.")?;
        insert_artifact(&store, same_prefix_plan_id, &author, "plan", "Plan steps.")?;
        add_unlinked_replica(&mut store, "3ebbefe1-0000-0000-0000-000000000000")?;
        (reader, author)
    };

    for query in [
        brief_id,
        "136f81e9",
        "136F81E9",
        "brief:136f81e9",
        "  brief:136f81e9-a0a7-4769-bd0e-b7a3d36da0b8  ",
    ] {
        let read = execute(&core, &reader_id, "read_brief", json!({"id": query}), true).await?;
        assert_eq!(read["id"], brief_id, "query={query}");
        assert_eq!(read["text"], "Local findings.", "query={query}");
    }

    for wildcard in ["________", "%%%%%%%%", "136f81e%", "brief:136f81e_"] {
        let error = execute(
            &core,
            &reader_id,
            "read_brief",
            json!({"id": wildcard}),
            true,
        )
        .await
        .expect_err("SQL LIKE wildcards must not match a brief");
        assert!(
            format!("{error:#}").contains("3ebbefe1 unreachable"),
            "wildcard={wildcard} fell through without matching local brief: {error:#}"
        );
    }

    {
        let store = core.state.store.lock();
        insert_artifact(
            &store,
            second_brief_id,
            &author_id,
            "brief",
            "Second brief.",
        )?;
    }
    let error = execute(
        &core,
        &reader_id,
        "read_brief",
        json!({"id": "136f81e9"}),
        true,
    )
    .await
    .expect_err("two local briefs sharing an 8-char prefix are ambiguous");
    assert!(format!("{error:#}").contains("ambiguous"), "{error:#}");
    let exact = execute(
        &core,
        &reader_id,
        "read_brief",
        json!({"id": brief_id}),
        true,
    )
    .await?;
    assert_eq!(exact["id"], brief_id);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_peer_brief_reads_by_prefix_even_with_unrelated_unlinked_peer() -> Result<()> {
    struct PeerSession {
        owner: Core,
        hub: String,
    }
    impl crate::peers::Session for PeerSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                handle_in(&self.owner, Actor::Peer(self.hub.clone()), request, None).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({})
        }
    }

    let hub_root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let hub = core(hub_root.path())?;
    let peer = core(peer_root.path())?;

    let remote_brief_id = "39dcbd15-1eef-4649-81b9-1ef6478f1c48";
    let peer_thread = {
        let mut store = peer.state.store.lock();
        let tid = thread(&mut store, "Peer author")?;
        insert_artifact(&store, remote_brief_id, &tid, "brief", "Remote findings.")?;
        store.thread(&tid)?
    };
    let reader_id = {
        let mut store = hub.state.store.lock();
        store.replica_put_thread(&peer_thread)?;
        add_unlinked_replica(&mut store, "3ebbefe1-0000-0000-0000-000000000000")?;
        let reader = thread(&mut store, "Hub reader")?;
        activate_turn(&mut store, &reader)?;
        reader
    };
    let peer_host = peer.state.store.lock().host.clone();
    let hub_host = hub.state.store.lock().host.clone();
    hub.state.peers.register(Arc::new(Peer::new(
        peer_host,
        "vm-peer".into(),
        Arc::new(PeerSession {
            owner: peer.clone(),
            hub: hub_host,
        }),
    )))?;

    for query in ["39dcbd15", "brief:39dcbd15", remote_brief_id] {
        let read = execute(&hub, &reader_id, "read_brief", json!({"id": query}), true).await?;
        assert_eq!(read["id"], remote_brief_id, "query={query}");
        assert_eq!(read["text"], "Remote findings.", "query={query}");
    }

    let missing = execute(
        &hub,
        &reader_id,
        "read_brief",
        json!({"id": "deadbeef"}),
        true,
    )
    .await
    .expect_err("missing prefix still reports unlinked peer");
    assert!(
        format!("{missing:#}").contains("3ebbefe1 unreachable"),
        "{missing:#}"
    );

    let local_colliding_brief_id = "39dcbd15-9999-4649-81b9-1ef6478f1c48";
    {
        let store = hub.state.store.lock();
        insert_artifact(
            &store,
            local_colliding_brief_id,
            &reader_id,
            "brief",
            "Local colliding findings.",
        )?;
    }
    let ambiguous_brief = execute(
        &hub,
        &reader_id,
        "read_brief",
        json!({"id": "39dcbd15"}),
        true,
    )
    .await
    .expect_err("cross-host brief prefix collision must be ambiguous");
    assert!(
        format!("{ambiguous_brief:#}").contains("ambiguous"),
        "{ambiguous_brief:#}"
    );
    let ambiguous_plan = crate::peer_reads::plan(&hub, "39dcbd15", crate::peer_reads::READ_BOUND)
        .await
        .expect_err("cross-host plan prefix collision must be ambiguous");
    assert!(
        format!("{ambiguous_plan:#}").contains("ambiguous"),
        "{ambiguous_plan:#}"
    );
    let exact_local = execute(
        &hub,
        &reader_id,
        "read_brief",
        json!({"id": local_colliding_brief_id}),
        true,
    )
    .await?;
    assert_eq!(exact_local["text"], "Local colliding findings.");
    let exact_remote = execute(
        &hub,
        &reader_id,
        "read_brief",
        json!({"id": remote_brief_id}),
        true,
    )
    .await?;
    assert_eq!(exact_remote["text"], "Remote findings.");

    let legacy_prefix_rpc = handle_in(
        &peer,
        Actor::Peer(hub.state.store.lock().host.clone()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "plan".into(),
            input: Some(json!({"id": "39dcbd15", "local": true})),
        },
        None,
    )
    .await?;
    assert_eq!(
        legacy_prefix_rpc,
        Value::Null,
        "peer-local plan RPC stays exact-ID-only for legacy hubs"
    );
    let legacy_exact_rpc = handle_in(
        &peer,
        Actor::Peer(hub.state.store.lock().host.clone()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "plan".into(),
            input: Some(json!({"id": remote_brief_id, "local": true})),
        },
        None,
    )
    .await?;
    assert_eq!(legacy_exact_rpc["id"], remote_brief_id);

    hub.state.agent.shutdown();
    peer.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn prefix_lookup_rejects_offline_or_hanging_linked_peer_while_full_id_succeeds() -> Result<()>
{
    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Offline,
        Hangs,
    }
    struct FailingSession {
        mode: Mode,
    }
    impl crate::peers::Session for FailingSession {
        fn request(&self, _: Request) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let mode = self.mode;
            Box::pin(async move {
                if mode == Mode::Hangs {
                    std::future::pending::<()>().await;
                }
                anyhow::bail!("vm-peer is offline")
            })
        }
        fn connected(&self) -> bool {
            self.mode != Mode::Offline
        }
        fn state(&self) -> Value {
            json!({})
        }
    }

    for mode in [Mode::Offline, Mode::Hangs] {
        let hub_root = tempfile::tempdir()?;
        let hub = core(hub_root.path())?;
        let local_brief_id = "39dcbd15-9999-4649-81b9-1ef6478f1c48";
        let _owner = {
            let mut store = hub.state.store.lock();
            let reader = thread(&mut store, "Hub reader")?;
            activate_turn(&mut store, &reader)?;
            insert_artifact(&store, local_brief_id, &reader, "brief", "Local findings.")?;
            reader
        };
        hub.state.peers.register(Arc::new(Peer::new(
            "peer-host-1".into(),
            "vm-peer".into(),
            Arc::new(FailingSession { mode }),
        )))?;

        let bound = Duration::from_millis(100);
        let brief_err = crate::briefs::read_with_bound(&hub, json!({"id": "39dcbd15"}), bound)
            .await
            .expect_err("incomplete linked-peer enumeration must reject prefix brief lookup");
        assert!(
            format!("{brief_err:#}").contains("vm-peer unreachable"),
            "{brief_err:#}"
        );

        let plan_err = crate::peer_reads::plan(&hub, "39dcbd15", bound)
            .await
            .expect_err("incomplete linked-peer enumeration must reject prefix plan lookup");
        assert!(
            format!("{plan_err:#}").contains("vm-peer unreachable"),
            "{plan_err:#}"
        );

        let exact_brief =
            crate::briefs::read_with_bound(&hub, json!({"id": local_brief_id}), bound).await?;
        assert_eq!(exact_brief["text"], "Local findings.");
        let exact_plan = crate::peer_reads::plan(&hub, local_brief_id, bound).await?;
        assert_eq!(exact_plan["text"], "Local findings.");

        hub.state.agent.shutdown();
    }
    Ok(())
}

#[tokio::test]
async fn brief_unread_and_archived_state_updates_in_place_and_rejects_agents() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state.clone(), Arc::new(Quiet), Arc::new(NoopPlatform));
    let owner = {
        let mut store = state.store.lock();
        let id = thread(&mut store, "Owner")?;
        let mut t = store.thread(&id)?;
        t.status = crate::model::Status::Running;
        t.active_turn = true;
        store.save_thread(&t)?;
        id
    };

    let created = execute(
        &core,
        &owner,
        "create_brief",
        json!({"title":"Hourly brief","summary":"Status","text":"# Body"}),
        true,
    )
    .await?;
    let id = created["id"].as_str().unwrap().to_owned();
    let created_at = created["at"].as_str().unwrap().to_owned();
    assert_eq!(created["unread"], true);
    assert_eq!(created["archived"], false);

    // Agents cannot toggle read/archive state.
    let agent_err = execute(
        &core,
        &owner,
        "set_brief_state",
        json!({"id": id, "unread": false}),
        true,
    )
    .await
    .expect_err("agents must not update brief read/archive state");
    assert!(agent_err.to_string().contains("not an agent tool"));

    // User marks brief read and archived in place without changing revision or timestamp.
    let updated = execute(
        &core,
        &owner,
        "set_brief_state",
        json!({"id": id, "unread": false, "archived": true}),
        false,
    )
    .await?;
    assert_eq!(updated["unread"], false);
    assert_eq!(updated["archived"], true);
    assert_eq!(updated["revision"], 1);
    assert_eq!(updated["at"], created_at);

    // Repeating the same state (or an empty patch) is a no-op with no new change-log row.
    let before_changes: i64 =
        state
            .reader
            .lock()
            .conn
            .query_row("SELECT coalesce(max(seq), 0) FROM log", [], |row| {
                row.get(0)
            })?;
    let noop = execute(
        &core,
        &owner,
        "set_brief_state",
        json!({"id": id, "unread": false, "archived": true}),
        false,
    )
    .await?;
    assert_eq!(noop["unread"], false);
    assert_eq!(noop["archived"], true);
    let after_changes: i64 =
        state
            .reader
            .lock()
            .conn
            .query_row("SELECT coalesce(max(seq), 0) FROM log", [], |row| {
                row.get(0)
            })?;
    assert_eq!(before_changes, after_changes);

    // Plan summaries carry unread and archived through.
    let summaries = state.reader.lock().plan_summaries()?;
    let summary = summaries["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap();
    assert_eq!(summary["unread"], false);
    assert_eq!(summary["archived"], true);

    // Updating the brief preserves archived and marks it unread again.
    let revised = execute(
        &core,
        &owner,
        "update_brief",
        json!({"id": id, "revision": 1, "summary": "Updated status"}),
        true,
    )
    .await?;
    assert_eq!(revised["revision"], 2);
    assert_eq!(revised["unread"], true);
    assert_eq!(revised["archived"], true);

    // User edits via update_note preserve both unread and archived.
    let read_again = execute(
        &core,
        &owner,
        "set_brief_state",
        json!({"id": id, "unread": false}),
        false,
    )
    .await?;
    assert_eq!(read_again["unread"], false);
    let edited = execute(
        &core,
        &owner,
        "update_note",
        json!({"id": id, "revision": 2, "name": "Renamed brief"}),
        false,
    )
    .await?;
    assert_eq!(edited["unread"], false);
    assert_eq!(edited["archived"], true);

    // Plans are rejected by set_brief_state.
    let plan = state.store.lock().create_plan(
        &owner,
        json!({"name":"Plan","overview":"Overview","plan":"Steps"}),
    )?;
    let err = execute(
        &core,
        &owner,
        "set_brief_state",
        json!({"id": plan["id"], "archived": true}),
        false,
    )
    .await
    .expect_err("plans must be rejected by set_brief_state");
    assert!(err.to_string().contains("not a brief"));

    state.agent.shutdown();
    Ok(())
}

#[test]
fn brief_state_changes_invalidate_thread_archive_and_survive_restore() -> Result<()> {
    let source_root = tempfile::tempdir()?;
    let mut store = Store::open(source_root.path())?;
    let owner = thread(&mut store, "Archive owner")?;
    let created = store.create_brief(
        &owner,
        json!({"title":"Daily digest","summary":"All green","text":"# Digest"}),
    )?;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["revision"], 1);
    assert_eq!(created["unread"], true);
    assert_eq!(created["archived"], false);

    // Initial sweep archives the thread; a repeat sweep is a no-op.
    assert!(store.archive_changed()?.contains(&owner));
    assert!(store.archive_changed()?.is_empty());

    // Mutate only brief read/archive flags in place (without bumping revision).
    let updated =
        store.set_brief_state(&owner, json!({"id": id, "unread": false, "archived": true}))?;
    assert_eq!(updated["revision"], 1);

    // The archive sweep detects the flag change and rewrites the archive.
    assert!(store.archive_changed()?.contains(&owner));
    assert!(store.archive_changed()?.is_empty());

    // Restoring that archive into a fresh store preserves the updated flags.
    let restore_root = tempfile::tempdir()?;
    let mut restored = Store::open(restore_root.path())?;
    restored.restore_archive(&store.archive_dir(&owner))?;
    let restored_brief = restored.plan(&id)?;
    assert_eq!(restored_brief["revision"], 1);
    assert_eq!(restored_brief["unread"], false);
    assert_eq!(restored_brief["archived"], true);
    Ok(())
}

#[test]
fn brief_format_detection_distinguishes_html_documents_from_markdown_with_html() {
    use crate::briefs::{BriefFormat, detect_brief_format, is_html_brief};

    // True self-contained HTML briefs.
    for html in [
        "<!DOCTYPE html><html><body><h1>Report</h1></body></html>",
        "  \n<!doctype html>\n<html lang=\"en\" data-theme=\"light\"><body>Hi</body></html>",
        "\u{FEFF}<!DOCTYPE html><html><head><style>body{}</style></head><body>ok</body></html>",
        "<!-- generated brief -->\n<!DOCTYPE html><html><body>ok</body></html>",
        "<html lang=\"en\"><body><svg viewBox=\"0 0 10 10\"></svg></body></html>",
        "<html><body>minimal</body></html>",
        "<head><style>body{color:var(--ink)}</style></head><body>Hi</body>",
        "<body class=\"sheet\"><h1>Hi</h1></body>",
        "<style>:root{--bg:#fff}</style>\n<main><h1>Styled fragment</h1></main>",
        "<!-- header -->\n<STYLE type=\"text/css\">.k{}</STYLE><section><p>KPI</p></section>",
    ] {
        assert!(is_html_brief(html), "expected HTML for: {html:?}");
        assert_eq!(detect_brief_format(html), BriefFormat::Html);
    }

    // Markdown briefs (including inline HTML tags and fenced HTML blocks) must stay Markdown.
    for markdown in [
        "",
        "   \n\t  ",
        "# Weekly Status\n\nAll checks green.",
        "```html\n<!DOCTYPE html>\n<html><body>Example</body></html>\n```",
        "# Report\n\nHere is an example:\n\n```html\n<!DOCTYPE html><html></html>\n```",
        "The rendered page begins with `<!DOCTYPE html>` and `<html lang=\"en\">`.",
        "<details><summary>Details</summary>\n\n- item 1\n</details>",
        "<div align=\"center\">\n\n# Centered Heading\n\n</div>",
        "<table><tr><th>A</th></tr><tr><td>1</td></tr></table>",
        "<img src=\"chart.png\" alt=\"chart\">\n\n# Findings",
        "<!-- note -->\n# Heading after comment",
        "<html-widget>custom element in markdown</html-widget>",
        "<html",
        "<!DOCTYPE xml><root/>",
        "<style>body{}</style>\n# Markdown heading after style",
    ] {
        assert!(
            !is_html_brief(markdown),
            "expected Markdown for: {markdown:?}"
        );
        assert_eq!(detect_brief_format(markdown), BriefFormat::Markdown);
    }
}

#[test]
fn html_briefs_persist_html_alongside_markdown_fallback_for_older_readers_and_rollback()
-> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = thread(&mut store, "Author")?;
    let raw_html = r##"<!DOCTYPE html>
<html lang="en">
<head>
  <title>Ignored Head Title</title>
  <style>:root { --bg: #fff; } .hidden { display: none; }</style>
  <script>alert('xss')</script>
</head>
<body>
  <main>
    <h1>Storage Architecture</h1>
    <p>Throughput improved 2.4x. See <a href="thread:11111111-1111-1111-1111-111111111111">Bench Thread</a>,
       <a href="brief:22222222-2222-2222-2222-222222222222">Prior Brief</a>,
       <a href="src/storage.rs#L42">storage.rs</a>,
       <a href="https://example.com/spec">Spec</a>,
       <a href="#top">Top</a>, and
       <a href="javascript:alert(1)">Unsafe</a>.</p>
    <svg viewBox="0 0 100 40"><defs><style>.a{}</style></defs><text>Ingest Pipeline</text></svg>
    <table>
      <tr><th>Metric</th><th>Value</th></tr>
      <tr><td>Latency</td><td>12 ms</td></tr>
    </table>
    <details><summary>Details</summary><ul><li>Item one</li><li>Item two</li></ul></details>
  </main>
</body>
</html>"##;

    let created = store.create_brief(
        &owner,
        json!({
            "title": "Storage Architecture",
            "summary": "2.4x throughput gain",
            "text": raw_html,
        }),
    )?;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["html"], raw_html);

    // Older desktop/mobile readers and rolled-back builds read `text` as Markdown.
    let fallback = created["text"].as_str().unwrap();
    assert!(
        !fallback.contains("<!DOCTYPE") && !fallback.contains("<style>"),
        "fallback text must be readable Markdown, not raw HTML: {fallback}"
    );
    assert!(fallback.contains("# Storage Architecture"), "{fallback}");
    assert!(
        fallback.contains("[Bench Thread](thread:11111111-1111-1111-1111-111111111111)"),
        "{fallback}"
    );

    // Declarative inline `<section data-rp-questions>` JSON is also extracted
    // into persisted Markdown `text` for Windows, mobile, and legacy readers.
    let q_html = r##"<!DOCTYPE html>
<html><body>
  <h1>Release Decision</h1>
  <section data-rp-questions>
    <script type="application/json">
    {
      "id": "rel-1",
      "questions": [
        {
          "id": "mode",
          "question": "Which rollout mode?",
          "options": ["Canary first", "Full rollout"]
        }
      ]
    }
    </script>
  </section>
</body></html>"##;
    let q_brief = store.create_brief(
        &owner,
        json!({
            "title": "Release Decision",
            "summary": "Pick rollout mode",
            "text": q_html,
        }),
    )?;
    let q_fallback = q_brief["text"].as_str().unwrap();
    assert!(
        q_fallback.contains("**Which rollout mode?**"),
        "{q_fallback}"
    );
    assert!(q_fallback.contains("- Canary first"), "{q_fallback}");
    assert!(q_fallback.contains("- Full rollout"), "{q_fallback}");

    // When static fallback HTML is also present alongside the JSON inside
    // `<section data-rp-questions>` (for older scriptless HTML renderers and
    // older daemons), do not duplicate the questions in Markdown.
    let q_with_fallback = r##"<!DOCTYPE html>
<html><body>
  <section data-rp-questions>
    <p><strong>Which rollout mode?</strong></p>
    <ul><li>Canary first</li><li>Full rollout</li></ul>
    <script type="application/json">
    {"id":"rel-2","questions":[{"id":"mode","question":"Which rollout mode?","options":["Canary first","Full rollout"]}]}
    </script>
  </section>
</body></html>"##;
    let q_brief2 = store.create_brief(
        &owner,
        json!({
            "title": "Release Decision 2",
            "summary": "Pick rollout mode",
            "text": q_with_fallback,
        }),
    )?;
    let q_fallback2 = q_brief2["text"].as_str().unwrap();
    assert_eq!(
        q_fallback2.matches("Which rollout mode?").count(),
        1,
        "{q_fallback2}"
    );
    assert_eq!(
        q_fallback2.matches("Canary first").count(),
        1,
        "{q_fallback2}"
    );

    // When a container has only a heading or partial static fallback text,
    // keep the static text and append only the missing JSON questions.
    let q_partial = r##"<!DOCTYPE html>
<html><body>
  <section data-rp-questions>
    <h3>Decisions</h3>
    <p><strong>First question?</strong></p>
    <ul><li>Yes</li><li>No</li></ul>
    <script type="application/json">
    {"id":"rel-3","questions":[
      {"id":"q1","question":"First question?","options":["Yes","No"]},
      {"id":"q2","question":"Second missing question?","options":["Alpha","Beta"]}
    ]}
    </script>
  </section>
</body></html>"##;
    let q_brief3 = store.create_brief(
        &owner,
        json!({
            "title": "Release Decision 3",
            "summary": "Partial fallback",
            "text": q_partial,
        }),
    )?;
    let q_fallback3 = q_brief3["text"].as_str().unwrap();
    assert!(q_fallback3.contains("### Decisions"), "{q_fallback3}");
    assert_eq!(
        q_fallback3.matches("First question?").count(),
        1,
        "{q_fallback3}"
    );
    assert!(
        q_fallback3.contains("**Second missing question?**"),
        "{q_fallback3}"
    );
    assert!(q_fallback3.contains("- Alpha"), "{q_fallback3}");

    // Shrinking `out` via `ensure_blank_line` inside a `<code>` block must never panic.
    let q_code_wrap = r##"<!DOCTYPE html><html><body><code>    <section data-rp-questions><script type="application/json">[{"id":"q1","question":"Inside code?","options":["Ok"]}]</script></section></code></body></html>"##;
    let q_code_md = crate::briefs::brief_html_to_markdown(q_code_wrap, "Code", "Wrap");
    assert!(q_code_md.contains("**Inside code?**"), "{q_code_md}");

    // Static prompt without static options still preserves JSON options even when an option
    // label ("No") is a substring of the prompt ("Not ready?").
    let q_prompt_only = r##"<!DOCTYPE html><html><body><section data-rp-questions><p>Not ready?</p><script type="application/json">{"questions":[{"id":"r","question":"Not ready?","options":["No","Yes"]}]}</script></section></body></html>"##;
    let q_prompt_md = crate::briefs::brief_html_to_markdown(q_prompt_only, "Ready", "Pick");
    assert_eq!(
        q_prompt_md.matches("Not ready?").count(),
        1,
        "{q_prompt_md}"
    );
    assert!(q_prompt_md.contains("- No"), "{q_prompt_md}");
    assert!(q_prompt_md.contains("- Yes"), "{q_prompt_md}");

    // Partial multi-question static fallback with shared option labels ("Yes"/"No"):
    // 1) Two static headings + only Q2's static options: Q1 must NOT have its options
    //    suppressed by Q2's labels, and must emit a complete labeled block (`**Ship it?**`
    //    + options) rather than appending bare bullets under Q2.
    let q_shared_q1_missing = r##"<!DOCTYPE html><html><body>
  <section data-rp-questions>
    <p><strong>Ship it?</strong></p>
    <p><strong>Freeze deps?</strong></p>
    <ul><li>Yes</li><li>No</li></ul>
    <script type="application/json">
    {"id":"shared-1","questions":[
      {"id":"q1","question":"Ship it?","options":["Yes","No"]},
      {"id":"q2","question":"Freeze deps?","options":["Yes","No"]}
    ]}
    </script>
  </section>
</body></html>"##;
    let q_shared_q1_md =
        crate::briefs::brief_html_to_markdown(q_shared_q1_missing, "Shared", "Q1 missing");
    assert_eq!(
        q_shared_q1_md.matches("- Yes").count(),
        2,
        "{q_shared_q1_md}"
    );
    assert_eq!(
        q_shared_q1_md.matches("- No").count(),
        2,
        "{q_shared_q1_md}"
    );
    let q2_idx = q_shared_q1_md
        .find("Freeze deps?")
        .expect("Q2 heading missing from fallback");
    let appended_q1 = q_shared_q1_md[q2_idx..].find("**Ship it?**");
    assert!(
        appended_q1.is_some(),
        "Q1's appended options must be preceded by its own heading after Q2: {q_shared_q1_md}"
    );
    let after_appended_q1 = &q_shared_q1_md[q2_idx + appended_q1.unwrap()..];
    assert!(
        after_appended_q1.contains("- Yes") && after_appended_q1.contains("- No"),
        "appended Q1 block must carry its options: {q_shared_q1_md}"
    );

    // 2) Q1 static heading + options, Q2 static heading only, shared option labels:
    //    Q2's options must not be suppressed by Q1's static `<li>` items.
    let q_shared_q2_missing = r##"<!DOCTYPE html><html><body>
  <section data-rp-questions>
    <p><strong>Ship it?</strong></p>
    <ul><li>Yes</li><li>No</li></ul>
    <p><strong>Freeze deps?</strong></p>
    <script type="application/json">
    {"id":"shared-2","questions":[
      {"id":"q1","question":"Ship it?","options":["Yes","No"]},
      {"id":"q2","question":"Freeze deps?","options":["Yes","No"]}
    ]}
    </script>
  </section>
</body></html>"##;
    let q_shared_q2_md =
        crate::briefs::brief_html_to_markdown(q_shared_q2_missing, "Shared", "Q2 missing");
    assert_eq!(
        q_shared_q2_md.matches("Ship it?").count(),
        1,
        "{q_shared_q2_md}"
    );
    assert_eq!(
        q_shared_q2_md.matches("Freeze deps?").count(),
        1,
        "{q_shared_q2_md}"
    );
    let after_q2 = &q_shared_q2_md[q_shared_q2_md.find("Freeze deps?").unwrap()..];
    assert!(
        after_q2.contains("- Yes") && after_q2.contains("- No"),
        "Q2 must keep its own options despite Q1 sharing labels: {q_shared_q2_md}"
    );

    // 3) Q1 has partial static options before Q2: emit a complete labeled block for Q1
    //    so its missing option never lands under Q2.
    let q_partial_before_q2 = r##"<!DOCTYPE html><html><body>
  <section data-rp-questions>
    <p><strong>Rollout mode?</strong></p>
    <ul><li>Canary</li></ul>
    <p><strong>Freeze deps?</strong></p>
    <ul><li>Yes</li><li>No</li></ul>
    <script type="application/json">
    {"id":"shared-3","questions":[
      {"id":"q1","question":"Rollout mode?","options":["Canary","Full rollout"]},
      {"id":"q2","question":"Freeze deps?","options":["Yes","No"]}
    ]}
    </script>
  </section>
</body></html>"##;
    let q_partial_before_q2_md =
        crate::briefs::brief_html_to_markdown(q_partial_before_q2, "Shared", "Partial Q1");
    let q2_pos = q_partial_before_q2_md
        .find("Freeze deps?")
        .expect("Q2 heading missing from fallback");
    let labeled_q1 = q_partial_before_q2_md[q2_pos..]
        .find("**Rollout mode?**")
        .expect("partial Q1 before Q2 must emit a labeled block");
    let labeled_q1_tail = &q_partial_before_q2_md[q2_pos + labeled_q1..];
    assert!(
        labeled_q1_tail.contains("- Canary") && labeled_q1_tail.contains("- Full rollout"),
        "{q_partial_before_q2_md}"
    );
    assert!(
        fallback.contains("[Prior Brief](brief:22222222-2222-2222-2222-222222222222)"),
        "{fallback}"
    );
    assert!(
        fallback.contains("[storage.rs](src/storage.rs#L42)"),
        "{fallback}"
    );
    assert!(
        fallback.contains("[Spec](https://example.com/spec)"),
        "{fallback}"
    );
    assert!(
        !fallback.contains("javascript:"),
        "unsafe hrefs must not become Markdown links: {fallback}"
    );
    assert!(fallback.contains("Ingest Pipeline"), "{fallback}");
    assert!(fallback.contains("| Metric | Value |"), "{fallback}");
    assert!(fallback.contains("| Latency | 12 ms |"), "{fallback}");
    assert!(fallback.contains("- Item one"), "{fallback}");

    // Plan summaries strip both `text` and `html` bodies.
    let summaries = store.plan_summaries()?;
    let summary_row = summaries["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert!(summary_row.get("text").is_none());
    assert!(summary_row.get("html").is_none());

    // Renaming via update_note preserves both `html` and Markdown `text`.
    let renamed = store.update_note(
        &owner,
        &json!({"id": id, "revision": 1, "name": "Storage Architecture v2"}),
    )?;
    assert_eq!(renamed["html"], raw_html);
    assert_eq!(renamed["text"], fallback);

    // Editing HTML via update_note updates both `html` and Markdown `text`.
    let updated_html = "<!DOCTYPE html><html><body><h1>Updated</h1><p>Fresh</p></body></html>";
    let edited = store.update_note(
        &owner,
        &json!({"id": id, "revision": 2, "name": "Storage Architecture v2", "plan": updated_html}),
    )?;
    assert_eq!(edited["html"], updated_html);
    assert!(edited["text"].as_str().unwrap().contains("# Updated"));

    // Converting back to plain Markdown clears `html`.
    let converted = store.update_brief(
        &owner,
        json!({"id": id, "revision": 3, "text": "# Plain Markdown\n\nConverted."}),
    )?;
    assert!(converted.get("html").is_none());
    assert_eq!(converted["text"], "# Plain Markdown\n\nConverted.");
    assert!(store.plan(&id)?.get("html").is_none());

    // Advertises `rich_html_briefs` capability so desktop clients know HTML saves
    // preserve the Markdown fallback.
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::RICH_HTML_BRIEFS));
    Ok(())
}

#[test]
fn html_briefs_survive_legacy_client_edits_and_rolled_back_daemon_renames() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = thread(&mut store, "Author")?;
    let raw_html = "<!DOCTYPE html><html><body><h1>Architecture</h1><p>Diagram</p></body></html>";

    let created = store.create_brief(
        &owner,
        json!({"title": "Architecture", "summary": "With SVG", "text": raw_html}),
    )?;
    let id = created["id"].as_str().unwrap().to_owned();
    let fallback_text = created["text"].as_str().unwrap().to_owned();

    // 1. Older desktop client editing the fallback text via `update_note` without
    // explicit `format: "markdown"` must be refused rather than silently dropping `html`.
    let legacy_edit = store.update_note(
        &owner,
        &json!({
            "id": id,
            "revision": 1,
            "name": "Architecture",
            "plan": "# Architecture\n\nMinor typo fix",
        }),
    );
    assert!(
        legacy_edit.unwrap_err().to_string().contains("HTML brief"),
        "legacy update_note without format conversion must not erase html"
    );
    assert_eq!(store.plan(&id)?["html"], raw_html);

    // 2. Simulate a rolled-back daemon (`ff215656`) performing a title-only rename:
    // its `update_artifact` writes revision 2 with identical `text` and drops `html`.
    let rolled_back_body = json!({
        "id": id,
        "threadId": owner,
        "kind": "brief",
        "title": "Architecture (Renamed on Rollback)",
        "text": fallback_text,
        "summary": "With SVG",
        "todos": [],
        "revision": 2,
        "at": "2026-12-06T03:00:00Z",
        "unread": false,
        "archived": false,
    });
    store.conn.execute(
        "UPDATE artifacts SET body=?2 WHERE id=?1",
        rusqlite::params![id, rolled_back_body.to_string()],
    )?;
    store.conn.execute(
        "INSERT INTO artifact_revisions VALUES(?1, 2, ?2)",
        rusqlite::params![id, rolled_back_body.to_string()],
    )?;

    // Upgraded daemon recovers `html` transparently on `plan()` and `plans_matching()`.
    let recovered = store.plan(&id)?;
    assert_eq!(recovered["title"], "Architecture (Renamed on Rollback)");
    assert_eq!(recovered["html"], raw_html);
    let matched = store.plans_matching(&id[..8])?;
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["html"], raw_html);
    let upper_matched = store.plans_matching(&id.to_ascii_uppercase())?;
    assert_eq!(upper_matched.len(), 1);
    assert_eq!(upper_matched[0]["html"], raw_html);

    // Subsequent title-only rename on the upgraded daemon re-persists `html`.
    let renamed_again = store.update_note(
        &owner,
        &json!({"id": id, "revision": 2, "name": "Architecture v3"}),
    )?;
    assert_eq!(renamed_again["html"], raw_html);
    assert_eq!(renamed_again["revision"], 3);

    // 3. Explicit conversion (`format: "markdown"`) via `update_note` clears `html`
    // permanently and must not be resurrected by revision recovery.
    let converted = store.update_note(
        &owner,
        &json!({
            "id": id,
            "revision": 3,
            "name": "Architecture v3",
            "plan": fallback_text,
            "format": "markdown",
        }),
    )?;
    assert!(converted.get("html").is_none());
    assert_eq!(converted["format"], "markdown");
    assert!(store.plan(&id)?.get("html").is_none());
    assert!(store.plan(&id)?.get("recoveredHtml").is_none());

    // 4. Rollback fallback-body edit sequence: create HTML brief, roll back to
    // older daemon, edit one word of fallback `text` (dropping `html`), then
    // upgrade. The prior HTML must stay exposed as `recoveredHtml`, legacy
    // writes without explicit conversion must remain blocked, and callers can
    // either restore HTML or explicitly convert to Markdown.
    let created2 = store.create_brief(
        &owner,
        json!({"title": "Rollout", "summary": "With diagram", "text": raw_html}),
    )?;
    let id2 = created2["id"].as_str().unwrap().to_owned();
    let edited_fallback = "# Architecture\n\nDiagram (typo fixed during rollback)";
    let rollback_edited = json!({
        "id": id2,
        "threadId": owner,
        "kind": "brief",
        "title": "Rollout",
        "text": edited_fallback,
        "summary": "With diagram",
        "todos": [],
        "revision": 2,
        "at": "2026-12-06T03:05:00Z",
        "unread": false,
        "archived": false,
    });
    store.conn.execute(
        "UPDATE artifacts SET body=?2 WHERE id=?1",
        rusqlite::params![id2, rollback_edited.to_string()],
    )?;
    store.conn.execute(
        "INSERT INTO artifact_revisions VALUES(?1, 2, ?2)",
        rusqlite::params![id2, rollback_edited.to_string()],
    )?;

    let after_upgrade = store.plan(&id2)?;
    assert_eq!(after_upgrade["text"], edited_fallback);
    assert!(after_upgrade.get("html").is_none());
    assert_eq!(after_upgrade["recoveredHtml"], raw_html);
    assert_eq!(after_upgrade["recoveredHtmlRevision"], 1);

    // Title-only rename while recovery is unresolved must preserve `recoveredHtml`
    // in the returned artifact so the UI keeps Restore HTML / Keep Markdown visible.
    let renamed_unresolved = store.update_note(
        &owner,
        &json!({"id": id2, "revision": 2, "name": "Rollout Renamed"}),
    )?;
    assert_eq!(renamed_unresolved["revision"], 3);
    assert_eq!(renamed_unresolved["title"], "Rollout Renamed");
    assert_eq!(renamed_unresolved["recoveredHtml"], raw_html);
    assert_eq!(renamed_unresolved["recoveredHtmlRevision"], 1);

    // Legacy `update_note` without explicit `format: "markdown"` still refuses
    // to discard `recoveredHtml`.
    assert!(
        store
            .update_note(
                &owner,
                &json!({"id": id2, "revision": 3, "name": "Rollout Renamed", "plan": "# Another edit"}),
            )
            .is_err()
    );

    // Restoring the recovered HTML puts it back in `html` and clears `recoveredHtml`.
    let restored = store.update_note(
        &owner,
        &json!({"id": id2, "revision": 3, "name": "Rollout Renamed", "plan": raw_html}),
    )?;
    assert_eq!(restored["html"], raw_html);
    assert!(restored.get("recoveredHtml").is_none());
    let reread = store.plan(&id2)?;
    assert_eq!(reread["html"], raw_html);
    assert!(reread.get("recoveredHtml").is_none());

    // Conversely, confirming Markdown conversion after a rollback body edit
    // clears `recoveredHtml` permanently.
    let rollback_edited2 = json!({
        "id": id2,
        "threadId": owner,
        "kind": "brief",
        "title": "Rollout Renamed",
        "text": edited_fallback,
        "summary": "With diagram",
        "todos": [],
        "revision": 5,
        "at": "2026-12-06T03:06:00Z",
        "unread": false,
        "archived": false,
    });
    store.conn.execute(
        "UPDATE artifacts SET body=?2 WHERE id=?1",
        rusqlite::params![id2, rollback_edited2.to_string()],
    )?;
    store.conn.execute(
        "INSERT INTO artifact_revisions VALUES(?1, 5, ?2)",
        rusqlite::params![id2, rollback_edited2.to_string()],
    )?;
    assert_eq!(store.plan(&id2)?["recoveredHtml"], raw_html);
    let kept_md = store.update_note(
        &owner,
        &json!({
            "id": id2,
            "revision": 5,
            "name": "Rollout Renamed",
            "plan": edited_fallback,
            "format": "markdown",
        }),
    )?;
    assert!(kept_md.get("html").is_none());
    assert_eq!(kept_md["format"], "markdown");
    let final_read = store.plan(&id2)?;
    assert!(final_read.get("html").is_none());
    assert!(final_read.get("recoveredHtml").is_none());
    Ok(())
}

#[test]
fn html_brief_markdown_fallback_handles_malformed_attrs_indentation_and_large_ampersands()
-> Result<()> {
    use crate::briefs::brief_html_to_markdown;

    // Malformed anchor attributes (`/`, `=`) must terminate cleanly without hanging.
    let malformed = r#"<!DOCTYPE html><html><body><a / href="https://example.com/a">A</a> <a =x / href="https://example.com/b">B</a></body></html>"#;
    let md = brief_html_to_markdown(malformed, "Malformed", "Summary");
    assert!(md.contains("[A](https://example.com/a)"), "{md}");
    assert!(md.contains("[B](https://example.com/b)"), "{md}");

    // Indentation inside `<pre>` fenced blocks (including indented first lines
    // such as YAML snippets) must be preserved verbatim.
    let code_html = "<!DOCTYPE html><html><body><h1>Example</h1><pre><code>def run(ready):\n    if ready:\n        return 1\n</code></pre><pre>  first: 1\n  second: 2</pre></body></html>";
    let code_md = brief_html_to_markdown(code_html, "Example", "Code");
    assert!(
        code_md.contains("def run(ready):\n    if ready:\n        return 1"),
        "expected preserved Python indentation in fallback:\n{code_md}"
    );
    assert!(
        code_md.contains("```\n  first: 1\n  second: 2\n```"),
        "expected preserved first-line indentation in <pre>:\n{code_md}"
    );

    // Preformatted blocks containing triple backticks must use a longer outer
    // fence so embedded YAML indentation and following prose/citations survive.
    let nested_fence_html = r#"<!DOCTYPE html><html><body><pre>```yaml
  a: 1
  b: 2
```</pre><p>After <a href="https://example.com/ok">Citation</a></p></body></html>"#;
    let nested_md = brief_html_to_markdown(nested_fence_html, "Nested", "Summary");
    assert!(
        nested_md.contains("````\n```yaml\n  a: 1\n  b: 2\n```\n````"),
        "expected 4-backtick outer fence preserving embedded indentation:\n{nested_md}"
    );
    assert!(
        nested_md.contains("After [Citation](https://example.com/ok)"),
        "expected following citation outside code fence:\n{nested_md}"
    );

    // Inline descendant tags (like `<a href="...">`) inside `<pre>` must stay
    // in place inside the code block rather than flushing outside it.
    let pre_link_html = r#"<!DOCTYPE html><html><body><pre>curl <a href="https://example.com">https://example.com</a> -I</pre></body></html>"#;
    let pre_link_md = brief_html_to_markdown(pre_link_html, "PreLink", "Summary");
    assert!(
        pre_link_md.contains("```\ncurl https://example.com -I\n```"),
        "expected linked text preserved in place inside <pre>:\n{pre_link_md}"
    );

    // Many literal ampersands without semicolons must decode in linear time.
    let ampersands = format!(
        "<!DOCTYPE html><html><body><p>{}</p></body></html>",
        "&".repeat(100_000)
    );
    let decoded = brief_html_to_markdown(&ampersands, "Amp", "Summary");
    assert_eq!(decoded.len(), 100_000);

    // Raw-text `<style>` containing `<` and quotes (e.g. CSS `content: '<'`)
    // must not swallow the rest of the document.
    let css_lt = r#"<!DOCTYPE html><html><head><style>.chevron::before { content: '<'; }</style></head><body><h1>Report</h1><p>Body preserved. See <a href="app/(main)/page.tsx">Page</a>.</p><p><strong>North</strong> <em>America</em> — <code>42</code> <span>ms</span> <a href="https://a.test">A</a> <a href="https://b.test">B</a></p></body></html>"#;
    let css_md = brief_html_to_markdown(css_lt, "Report", "Summary");
    assert!(css_md.contains("# Report"), "{css_md}");
    assert!(css_md.contains("Body preserved."), "{css_md}");
    // Parenthesized paths encode both `(` and `)` so Markdown links stay balanced.
    assert!(
        css_md.contains("[Page](app/%28main%29/page.tsx)"),
        "expected balanced encoded parens in Markdown link: {css_md}"
    );
    // Whitespace separators between adjacent inline elements must never be dropped.
    assert!(
        css_md.contains("North America"),
        "expected space between adjacent inline tags: {css_md}"
    );
    assert!(
        css_md.contains("`42` ms"),
        "expected space between adjacent code/span values: {css_md}"
    );
    assert!(
        css_md.contains("[A](https://a.test) [B](https://b.test)"),
        "expected space between adjacent inline links: {css_md}"
    );

    // Block elements inside table cells must separate values instead of concatenating.
    let cell_blocks = "<!DOCTYPE html><html><body><table><tr><th>Metric</th><th>Values</th></tr><tr><td>Throughput</td><td><div>10</div><div>20</div></td></tr></table></body></html>";
    let cell_md = brief_html_to_markdown(cell_blocks, "Table", "Summary");
    assert!(
        cell_md.contains("| Throughput | 10 20 |"),
        "expected separated block values in table cell: {cell_md}"
    );

    // Tables with spanning headers (`colspan`) or wider body rows must normalize
    // header and separator column counts so GFM never drops trailing cells.
    let spanning = r#"<!DOCTYPE html><html><body><table><thead><tr><th colspan="2">Metrics</th></tr></thead><tbody><tr><td>Latency</td><td>12 ms</td></tr></tbody></table></body></html>"#;
    let spanning_md = brief_html_to_markdown(spanning, "Spanning", "Summary");
    assert!(
        spanning_md.contains("| Metrics |  |\n| --- | --- |\n| Latency | 12 ms |"),
        "expected 2-column normalized GFM table:\n{spanning_md}"
    );
    let wider_body = "<!DOCTYPE html><html><body><table><tr><th>Group</th></tr><tr><td>Latency</td><td>12 ms</td><td>p99</td></tr></table></body></html>";
    let wider_md = brief_html_to_markdown(wider_body, "Wider", "Summary");
    assert!(
        wider_md.contains("| Group |  |  |\n| --- | --- | --- |\n| Latency | 12 ms | p99 |"),
        "expected 3-column normalized GFM table:\n{wider_md}"
    );

    // `rowspan` cells (including HTML5 `rowspan="0"` spanning the rest of a
    // row group without crossing into `<tfoot>`) must preserve column alignment.
    let rowspan_html = r#"<!DOCTYPE html><html><body><table><thead><tr><th>Region</th><th>Latency</th></tr></thead><tbody><tr><td rowspan="2">US</td><td>10 ms</td></tr><tr><td>20 ms</td></tr></tbody></table></body></html>"#;
    let rowspan_md = brief_html_to_markdown(rowspan_html, "Rowspan", "Summary");
    assert!(
        rowspan_md.contains("| Region | Latency |\n| --- | --- |\n| US | 10 ms |\n|  | 20 ms |"),
        "expected 20 ms aligned under Latency column:\n{rowspan_md}"
    );
    let rowspan_zero = r#"<!DOCTYPE html><html><body><table><thead><tr><th>Region</th><th>Latency</th></tr></thead><tbody><tr><td rowspan="0">US</td><td>10 ms</td></tr><tr><td>20 ms</td></tr><tr><td>30 ms</td></tr></tbody><tfoot><tr><td>Total</td><td>60 ms</td></tr></tfoot></table></body></html>"#;
    let rowspan_zero_md = brief_html_to_markdown(rowspan_zero, "RowspanZero", "Summary");
    assert!(
        rowspan_zero_md.contains(
            "| Region | Latency |\n| --- | --- |\n| US | 10 ms |\n|  | 20 ms |\n|  | 30 ms |\n| Total | 60 ms |"
        ),
        "expected rowspan=0 to span tbody and reset at tfoot:\n{rowspan_zero_md}"
    );

    // Empty `<tr></tr>` rows must advance active rowspans so subsequent rows align.
    let empty_row_span = r#"<!DOCTYPE html><html><body><table><thead><tr><th>Region</th><th>Latency</th></tr></thead><tbody><tr><td rowspan="2">US</td><td>10 ms</td></tr><tr></tr><tr><td>EU</td><td>20 ms</td></tr></tbody></table></body></html>"#;
    let empty_row_md = brief_html_to_markdown(empty_row_span, "EmptyRow", "Summary");
    assert!(
        empty_row_md
            .contains("| Region | Latency |\n| --- | --- |\n| US | 10 ms |\n| EU | 20 ms |"),
        "expected empty <tr></tr> to consume rowspan so EU aligns under Region:\n{empty_row_md}"
    );

    // Adversarial wide/tall spanning table must stay within bounded memory/output
    // (falling back to a linear row list rather than expanding to GBs of pipes).
    let mut wide_row = String::from("<tr>");
    for _ in 0..1_000 {
        wide_row.push_str(r#"<td colspan="64">x</td>"#);
    }
    wide_row.push_str("</tr>");
    let mut tall_rows = String::new();
    for _ in 0..10_000 {
        tall_rows.push_str("<tr><td>v</td></tr>");
    }
    let adversarial =
        format!("<!DOCTYPE html><html><body><table>{wide_row}{tall_rows}</table></body></html>");
    let bounded_md = brief_html_to_markdown(&adversarial, "Adversarial", "Summary");
    assert!(
        bounded_md.len() < 512 * 1024,
        "adversarial table fallback must stay bounded, got {} bytes",
        bounded_md.len()
    );
    assert!(bounded_md.contains("- v"), "cell content must be preserved");

    // Optional HTML end tags (`<td>`, `<th>`, `<tr>`, `<dt>`, `<dd>`) must flush
    // implicitly closed cells and rows instead of discarding them.
    let omitted_end_tags = "<!DOCTYPE html><html><body><table><thead><tr><th>A<th>B<tbody><tr><td>10<td>20<tr><td>30<td>40</table><dl><dt>Latency<dd>12 ms</dl></body></html>";
    let omitted_md = brief_html_to_markdown(omitted_end_tags, "Omitted", "Summary");
    assert!(omitted_md.contains("| A | B |"), "{omitted_md}");
    assert!(omitted_md.contains("| 10 | 20 |"), "{omitted_md}");
    assert!(omitted_md.contains("| 30 | 40 |"), "{omitted_md}");
    assert!(
        omitted_md.contains("Latency")
            && omitted_md.contains("12 ms")
            && !omitted_md.contains("Latency12"),
        "{omitted_md}"
    );

    // Omitting `</head>` (and even `<body>`) is valid HTML5 and must preserve
    // the document body (and SVG `<title>` labels) in persisted Markdown.
    let omitted_head_end = "<!DOCTYPE html><html><head><title>Report</title><body><p>12 ms</p><svg><title>Flow</title><text>Ingest</text></svg></body></html>";
    let omitted_both = "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Report</title><style>p{color:red}</style><h1>Metrics</h1><p>42 ms</p></html>";
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = thread(&mut store, "Author")?;
    let saved_head = store.create_brief(
        &owner,
        json!({"title": "Report", "summary": "Summary", "text": omitted_head_end}),
    )?;
    let saved_head_md = saved_head["text"].as_str().unwrap();
    assert!(saved_head_md.contains("12 ms"), "{saved_head_md}");
    assert!(saved_head_md.contains("Flow"), "{saved_head_md}");
    assert!(saved_head_md.contains("Ingest"), "{saved_head_md}");
    assert!(
        !saved_head_md.contains("Report"),
        "document <title> must not leak into body: {saved_head_md}"
    );
    let saved_both = store.create_brief(
        &owner,
        json!({"title": "Metrics", "summary": "Summary", "text": omitted_both}),
    )?;
    let saved_both_md = saved_both["text"].as_str().unwrap();
    assert!(
        saved_both_md.contains("# Metrics") && saved_both_md.contains("42 ms"),
        "{saved_both_md}"
    );

    // Oversized HTML briefs are rejected before conversion.
    let oversized = format!(
        "<!DOCTYPE html><html><body>{}</body></html>",
        "x".repeat(2 * 1024 * 1024)
    );
    let err = store
        .create_brief(
            &owner,
            json!({"title": "Huge", "summary": "Too big", "text": oversized}),
        )
        .unwrap_err();
    assert!(err.to_string().contains("2 MiB"), "{err}");
    Ok(())
}

#[tokio::test]
async fn agent_create_brief_tool_response_strips_html_alongside_text() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = {
        let mut store = core.state.store.lock();
        let id = thread(&mut store, "Writer")?;
        let mut writer = store.thread(&id)?;
        writer.active_turn = true;
        store.save_thread(&writer)?;
        id
    };
    let html = "<!DOCTYPE html><html><body><h1>Status</h1><p>Green</p></body></html>";
    let created = execute(
        &core,
        &id,
        "create_brief",
        json!({"title": "HTML status", "summary": "All green", "text": html}),
        true,
    )
    .await?;
    assert!(created.get("text").is_none());
    assert!(created.get("html").is_none());
    let stored = core
        .state
        .store
        .lock()
        .plan(created["id"].as_str().unwrap())?;
    assert_eq!(stored["html"], html);
    assert!(stored["text"].as_str().unwrap().contains("# Status"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn brief_state_updates_succeed_for_retired_killed_and_published_conversation_threads()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (retired_tid, killed_tid, published_tid) = {
        let mut store = core.state.store.lock();
        let retired = thread(&mut store, "Retired author")?;
        let mut t = store.thread(&retired)?;
        t.placement = crate::model::Placement::Retired;
        store.save_thread(&t)?;

        let killed = thread(&mut store, "Killed author")?;
        let mut t = store.thread(&killed)?;
        t.status = crate::model::Status::Killed;
        t.stopped_by_user = true;
        store.save_thread(&t)?;

        let published = thread(&mut store, "Team conversation")?;
        let mut t = store.thread(&published)?;
        t.published = Some(crate::model::Published {
            agent: "helper".into(),
            conversation: "conv-1".into(),
            caller: crate::model::Caller {
                login: "teammate@example.com".into(),
                host: "peer-caller-host".into(),
                host_name: "teammate-laptop".into(),
            },
        });
        store.save_thread(&t)?;
        (retired, killed, published)
    };

    let (b_retired, b_killed, b_published, plan_id) = {
        let mut store = core.state.store.lock();
        let b1 = store.create_brief(
            &retired_tid,
            json!({"title":"Retired brief","summary":"Done","text":"# Body"}),
        )?;
        let b2 = store.create_brief(
            &killed_tid,
            json!({"title":"Killed brief","summary":"Stopped","text":"# Body"}),
        )?;
        let b3 = store.create_brief(
            &published_tid,
            json!({"title":"Conversation brief","summary":"Shared","text":"# Body"}),
        )?;
        let plan = store.create_plan(
            &retired_tid,
            json!({"name":"Not a brief","overview":"Overview","plan":"Steps"}),
        )?;
        (
            b1["id"].as_str().unwrap().to_owned(),
            b2["id"].as_str().unwrap().to_owned(),
            b3["id"].as_str().unwrap().to_owned(),
            plan["id"].as_str().unwrap().to_owned(),
        )
    };

    // Single set_brief_state succeeds on retired, killed, and published conversation threads.
    for (tid, bid) in [
        (&retired_tid, &b_retired),
        (&killed_tid, &b_killed),
        (&published_tid, &b_published),
    ] {
        let updated = handle_in(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "set_brief_state".into(),
                input: Some(json!({"id": bid, "unread": false, "archived": true})),
            },
            None,
        )
        .await?;
        assert_eq!(updated["unread"], false, "thread={tid}");
        assert_eq!(updated["archived"], true, "thread={tid}");
    }

    // Batch set_brief_states unarchives and marks unread across all three thread states while
    // isolating a non-brief plan in `failed` without aborting the valid briefs.
    let batch = handle_in(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "set_brief_states".into(),
            input: Some(json!({
                "updates": [
                    {"id": b_retired, "threadId": retired_tid, "unread": true, "archived": false},
                    {"id": b_killed, "threadId": killed_tid, "unread": true, "archived": false},
                    {"id": b_published, "threadId": published_tid, "unread": true, "archived": false},
                    {"id": plan_id, "threadId": retired_tid, "archived": true},
                ]
            })),
        },
        None,
    )
    .await?;
    assert_eq!(batch["updated"].as_array().unwrap().len(), 3, "{batch:#}");
    assert_eq!(batch["unsupported"].as_array().unwrap().len(), 0);
    let failed = batch["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["id"], plan_id);
    assert!(failed[0]["error"].as_str().unwrap().contains("not a brief"));

    for bid in [&b_retired, &b_killed, &b_published] {
        let saved = core.state.reader.lock().plan(bid)?;
        assert_eq!(saved["unread"], true);
        assert_eq!(saved["archived"], false);
    }

    // Agents cannot call set_brief_states.
    {
        let mut store = core.state.store.lock();
        let active = thread(&mut store, "Agent caller")?;
        activate_turn(&mut store, &active)?;
        drop(store);
        let err = execute(
            &core,
            &active,
            "set_brief_states",
            json!({"updates": [{"id": b_retired, "archived": true}]}),
            true,
        )
        .await
        .expect_err("agents must not call set_brief_states");
        assert!(err.to_string().contains("not an agent tool"), "{err:#}");
    }

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_set_brief_states_across_160_briefs_and_mixed_version_peers() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ForwardSession {
        owner: Core,
        hub: String,
    }
    impl crate::peers::Session for ForwardSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                handle_in(&self.owner, Actor::Peer(self.hub.clone()), request, None).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({})
        }
    }

    struct PreBatchSession {
        owner: Core,
        hub: String,
    }
    impl crate::peers::Session for PreBatchSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                if let Request::Workflow { ref operation, .. } = request
                    && operation == "set_brief_states"
                {
                    anyhow::bail!("Unknown River Pilot operation: set_brief_states");
                }
                handle_in(&self.owner, Actor::Peer(self.hub.clone()), request, None).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({})
        }
    }

    struct LegacyPreRenameSession {
        calls: Arc<AtomicUsize>,
    }
    impl crate::peers::Session for LegacyPreRenameSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let calls = self.calls.clone();
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let op = match request {
                    Request::Workflow { operation, .. } => operation,
                    other => other.name().to_owned(),
                };
                anyhow::bail!("Unknown LegacyDaemon operation: {op}")
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({})
        }
    }

    let hub_root = tempfile::tempdir()?;
    let peer_a_root = tempfile::tempdir()?;
    let peer_b_root = tempfile::tempdir()?;
    let hub = core(hub_root.path())?;
    let peer_a = core(peer_a_root.path())?;
    let peer_b = core(peer_b_root.path())?;

    let hub_host = hub.state.store.lock().host.clone();
    let peer_a_host = peer_a.state.store.lock().host.clone();
    let peer_b_host = peer_b.state.store.lock().host.clone();
    let peer_c_host = "legacy-peer-host-id".to_owned();

    // Hub: 60 local briefs across 2 threads (one active, one retired).
    let mut updates = Vec::new();
    let mut local_ids = Vec::new();
    {
        let mut store = hub.state.store.lock();
        let t_active = thread(&mut store, "Devbox Chief")?;
        let t_retired = thread(&mut store, "Old bench")?;
        let mut retired = store.thread(&t_retired)?;
        retired.placement = crate::model::Placement::Retired;
        store.save_thread(&retired)?;
        for i in 0..60 {
            let owner = if i % 2 == 0 { &t_active } else { &t_retired };
            let b = store.create_brief(
                owner,
                json!({"title": format!("Local {i}"), "summary": "S", "text": "T"}),
            )?;
            let id = b["id"].as_str().unwrap().to_owned();
            local_ids.push(id.clone());
            updates.push(json!({"id": id, "threadId": owner, "unread": false, "archived": true}));
        }
    }

    // Peer A (upgraded River Pilot): 50 briefs across 2 threads (1 replicated, 1 unreplicated!).
    let mut peer_a_ids = Vec::new();
    let unreplicated_brief_id;
    let unreplicated_tid;
    {
        let mut store = peer_a.state.store.lock();
        let t_replicated = thread(&mut store, "Formal captain")?;
        unreplicated_tid = thread(&mut store, "Unreplicated formal worker")?;
        let replicated_row = store.thread(&t_replicated)?;
        hub.state.store.lock().replica_put_thread(&replicated_row)?;
        for i in 0..50 {
            let owner = if i < 40 {
                &t_replicated
            } else {
                &unreplicated_tid
            };
            let b = store.create_brief(
                owner,
                json!({"title": format!("PeerA {i}"), "summary": "S", "text": "T"}),
            )?;
            let id = b["id"].as_str().unwrap().to_owned();
            peer_a_ids.push(id.clone());
            // Include `host` as returned by `peer_reads::plans` for unreplicated threads.
            updates.push(json!({
                "id": id,
                "threadId": owner,
                "host": peer_a_host,
                "unread": false,
                "archived": true,
            }));
        }
        unreplicated_brief_id = peer_a_ids[45].clone();
    }

    // Peer B (pre-batch River Pilot): 20 briefs.
    let mut peer_b_ids = Vec::new();
    {
        let mut store = peer_b.state.store.lock();
        let tid = thread(&mut store, "Pre-batch worker")?;
        let row = store.thread(&tid)?;
        hub.state.store.lock().replica_put_thread(&row)?;
        for i in 0..20 {
            let b = store.create_brief(
                &tid,
                json!({"title": format!("PeerB {i}"), "summary": "S", "text": "T"}),
            )?;
            let id = b["id"].as_str().unwrap().to_owned();
            peer_b_ids.push(id.clone());
            updates.push(json!({
                "id": id,
                "threadId": tid,
                "host": peer_b_host,
                "unread": false,
                "archived": true,
            }));
        }
    }

    // Peer C (legacy pre-rename daemon): 30 briefs.
    let peer_c_calls = Arc::new(AtomicUsize::new(0));
    let mut peer_c_ids = Vec::new();
    for i in 0..30 {
        let id = format!("legacy-brief-{i}");
        peer_c_ids.push(id.clone());
        updates.push(json!({
            "id": id,
            "threadId": "legacy-thread",
            "host": peer_c_host,
            "unread": false,
            "archived": true,
        }));
    }

    hub.state.peers.register(Arc::new(Peer::new(
        peer_a_host.clone(),
        "eda-upgraded".into(),
        Arc::new(ForwardSession {
            owner: peer_a.clone(),
            hub: hub_host.clone(),
        }),
    )))?;
    hub.state.peers.register(Arc::new(Peer::new(
        peer_b_host.clone(),
        "vm-prebatch".into(),
        Arc::new(PreBatchSession {
            owner: peer_b.clone(),
            hub: hub_host.clone(),
        }),
    )))?;
    hub.state.peers.register(Arc::new(Peer::new(
        peer_c_host.clone(),
        "eda-legacy".into(),
        Arc::new(LegacyPreRenameSession {
            calls: peer_c_calls.clone(),
        }),
    )))?;

    // Verify `peer_reads::plans` attaches `host` on remote summaries, even for unreplicated threads.
    let listed = crate::peer_reads::plans(&hub, crate::peer_reads::READ_BOUND, true).await?;
    let unreplicated_summary = listed["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == unreplicated_brief_id)
        .expect("unreplicated peer brief is listed");
    assert_eq!(unreplicated_summary["host"], peer_a_host);
    // Reset call counter after `plans` so we strictly count `set_brief_states` RPCs to Peer C.
    peer_c_calls.store(0, Ordering::SeqCst);

    // One bulk `set_brief_states` across all 160 briefs.
    let reply = handle_in(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "set_brief_states".into(),
            input: Some(json!({ "updates": updates })),
        },
        None,
    )
    .await?;
    assert_eq!(reply["updated"].as_array().unwrap().len(), 130, "{reply:#}");
    assert_eq!(
        reply["unsupported"].as_array().unwrap().len(),
        30,
        "{reply:#}"
    );
    assert_eq!(reply["failed"].as_array().unwrap().len(), 0, "{reply:#}");

    // Legacy peer got 1 batch probe + 1 single probe = 2 RPCs total, NOT 30!
    assert_eq!(peer_c_calls.load(Ordering::SeqCst), 2);

    // Every local, Peer A (including unreplicated!), and Peer B brief persisted in SQLite.
    for id in &local_ids {
        let saved = hub.state.reader.lock().plan(id)?;
        assert_eq!(saved["unread"], false);
        assert_eq!(saved["archived"], true);
    }
    for id in &peer_a_ids {
        let saved = peer_a.state.reader.lock().plan(id)?;
        assert_eq!(saved["unread"], false);
        assert_eq!(saved["archived"], true);
    }
    for id in &peer_b_ids {
        let saved = peer_b.state.reader.lock().plan(id)?;
        assert_eq!(saved["unread"], false);
        assert_eq!(saved["archived"], true);
    }

    // Single `set_brief_state` with `host` also routes cleanly for an unreplicated peer thread!
    let single = handle_in(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: unreplicated_tid,
            operation: "set_brief_state".into(),
            input: Some(json!({
                "id": unreplicated_brief_id,
                "host": peer_a_host,
                "unread": true,
                "archived": false,
            })),
        },
        None,
    )
    .await?;
    assert_eq!(single["unread"], true);
    assert_eq!(single["archived"], false);

    // Pre-batch peer update with omitted `threadId` resolves its thread from the local
    // replica artifact so `call_single_on_peer` still supplies the real thread ID.
    {
        let peer_b_brief = peer_b.state.reader.lock().plan(&peer_b_ids[0])?;
        let peer_b_tid = peer_b_brief["threadId"].as_str().unwrap().to_owned();
        let store = hub.state.store.lock();
        insert_artifact(&store, &peer_b_ids[0], &peer_b_tid, "brief", "Replica")?;
    }
    let omitted_tid_reply = handle_in(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "set_brief_states".into(),
            input: Some(json!({
                "updates": [{"id": peer_b_ids[0], "unread": true, "archived": false}]
            })),
        },
        None,
    )
    .await?;
    assert_eq!(
        omitted_tid_reply["updated"].as_array().unwrap().len(),
        1,
        "{omitted_tid_reply:#}"
    );
    let refreshed_b0 = peer_b.state.reader.lock().plan(&peer_b_ids[0])?;
    assert_eq!(refreshed_b0["unread"], true);
    assert_eq!(refreshed_b0["archived"], false);

    // Explicit-host update with omitted `threadId` and NO local replica artifact also
    // resolves its owning thread on pre-batch Peer B before falling back to `set_brief_state`.
    let explicit_host_omitted_tid = handle_in(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "set_brief_states".into(),
            input: Some(json!({
                "updates": [{
                    "id": peer_b_ids[1],
                    "host": peer_b_host,
                    "unread": true,
                    "archived": false,
                }]
            })),
        },
        None,
    )
    .await?;
    assert_eq!(
        explicit_host_omitted_tid["updated"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{explicit_host_omitted_tid:#}"
    );
    let refreshed_b1 = peer_b.state.reader.lock().plan(&peer_b_ids[1])?;
    assert_eq!(refreshed_b1["unread"], true);
    assert_eq!(refreshed_b1["archived"], false);

    hub.state.agent.shutdown();
    peer_a.state.agent.shutdown();
    peer_b.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_client_set_brief_states_never_forwards_to_linked_peers() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingSession {
        calls: Arc<AtomicUsize>,
    }
    impl crate::peers::Session for CountingSession {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let calls = self.calls.clone();
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"updated": [], "unsupported": [], "failed": []}))
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({})
        }
    }

    let hub_root = tempfile::tempdir()?;
    let hub = core(hub_root.path())?;
    let (local_tid, local_brief_id) = {
        let mut store = hub.state.store.lock();
        let tid = thread(&mut store, "Local shared thread")?;
        let b = store.create_brief(
            &tid,
            json!({"title": "Local brief", "summary": "S", "text": "T"}),
        )?;
        (tid, b["id"].as_str().unwrap().to_owned())
    };
    let peer_calls = Arc::new(AtomicUsize::new(0));
    let peer_host = "linked-peer-host".to_owned();
    hub.state.peers.register(Arc::new(Peer::new(
        peer_host.clone(),
        "remote-peer".into(),
        Arc::new(CountingSession {
            calls: peer_calls.clone(),
        }),
    )))?;

    // A shared-daemon client (`shared_client = true`) runs `set_brief_states` locally only:
    // local briefs update, remote-host briefs fail locally, and the linked peer is never called.
    let reply = crate::session::handle_in_with_session_policy(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "set_brief_states".into(),
            input: Some(json!({
                "updates": [
                    {"id": local_brief_id, "threadId": local_tid, "archived": true},
                    {"id": "remote-brief-1", "threadId": "remote-thread-1", "host": peer_host, "archived": true},
                ]
            })),
        },
        None,
        crate::session::CallPolicy::default(),
        true,
    )
    .await?;

    assert_eq!(peer_calls.load(Ordering::SeqCst), 0);
    assert_eq!(reply["updated"].as_array().unwrap().len(), 1, "{reply:#}");
    assert_eq!(reply["updated"][0]["id"], local_brief_id);
    assert_eq!(reply["failed"].as_array().unwrap().len(), 1, "{reply:#}");
    assert_eq!(reply["failed"][0]["id"], "remote-brief-1");
    assert_eq!(
        hub.state.reader.lock().plan(&local_brief_id)?["archived"],
        true
    );

    hub.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_set_brief_states_enforces_thread_flags_and_never_mutates_replicas() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (private_tid, private_brief_id) = {
        let mut store = core.state.store.lock();
        let tid = thread(&mut store, "Private thread")?;
        let mut t = store.thread(&tid)?;
        t.flags.insert("private".into());
        store.save_thread(&t)?;
        let b = store.create_brief(
            &tid,
            json!({"title":"Private brief","summary":"Secret","text":"# Body"}),
        )?;
        (tid, b["id"].as_str().unwrap().to_owned())
    };

    // Peer lacking `private` flag capability is refused.
    let refused = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("other-host".into()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "set_brief_states".into(),
            input: Some(json!({
                "updates": [{"id": private_brief_id, "threadId": private_tid, "archived": true}]
            })),
        },
        None,
        crate::session::CallPolicy {
            require_simulator_probe: false,
            peer_supports_thread_flags: false,
            peer_supported_flags: std::collections::BTreeSet::new(),
            peer_supports_warp_orders: false,
        },
    )
    .await
    .expect_err("peer without private flag must not mutate private brief");
    assert!(
        format!("{refused:#}").contains("flag"),
        "expected flag refusal, got: {refused:#}"
    );

    // Peer supporting `private` flag succeeds.
    let ok = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("other-host".into()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "set_brief_states".into(),
            input: Some(json!({
                "updates": [{"id": private_brief_id, "threadId": private_tid, "archived": true}]
            })),
        },
        None,
        crate::session::CallPolicy {
            require_simulator_probe: false,
            peer_supports_thread_flags: true,
            peer_supported_flags: std::collections::BTreeSet::from(["private".into()]),
            peer_supports_warp_orders: false,
        },
    )
    .await?;
    assert_eq!(ok["updated"].as_array().unwrap().len(), 1);

    // Local `Store::set_brief_states` refuses to mutate a non-owned replica row.
    {
        let mut store = core.state.store.lock();
        let replica_tid = "00000000-0000-4000-8000-00000000aaaa";
        let mut remote = store.new_thread(replica_tid, "Remote replica", &workspace())?;
        remote.host = "remote-owner-host".into();
        store.replica_put_thread(&remote)?;
        let replica_brief = "00000000-0000-4000-8000-00000000bbbb";
        insert_artifact(&store, replica_brief, replica_tid, "brief", "Replica")?;
        let outcome = store.set_brief_states(&[crate::briefs::BriefStateUpdate {
            id: replica_brief.into(),
            thread_id: Some(replica_tid.into()),
            host: None,
            unread: None,
            archived: Some(true),
        }])?;
        assert!(outcome.updated.is_empty());
        assert_eq!(outcome.failed.len(), 1);
        assert!(
            outcome.failed[0]["error"]
                .as_str()
                .unwrap()
                .contains("belongs to host")
        );
    }

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_read_brief_does_not_deadlock_the_reader_pool() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let brief_id = {
        let mut store = core.state.store.lock();
        let tid = thread(&mut store, "Brief owner")?;
        let brief = store.create_brief(
            &tid,
            json!({"title": "Concurrent brief", "summary": "No deadlock", "text": "# Body"}),
        )?;
        brief["id"].as_str().unwrap().to_owned()
    };

    // Hold 3 of the 4 reader connections on background OS threads so only 1
    // connection remains free. Any nested `reader.lock()` inside `briefs::read`
    // would either panic under the debug/test guard or deadlock deterministically.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let mut releases = Vec::new();
    let mut holders = Vec::new();
    for _ in 0..3 {
        let core = core.clone();
        let locked_tx = locked_tx.clone();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        releases.push(release_tx);
        holders.push(std::thread::spawn(move || {
            let _guard = core.state.reader.lock();
            let _ = locked_tx.send(());
            let _ = release_rx.recv();
        }));
    }
    for _ in 0..3 {
        locked_rx.recv()?;
    }

    let exact = tokio::time::timeout(
        Duration::from_secs(5),
        crate::briefs::read(&core, json!({"id": brief_id})),
    )
    .await
    .context("exact brief read timed out with 3/4 reader connections held")??;
    assert_eq!(exact["id"], brief_id);
    assert_eq!(exact["text"], "# Body");

    let prefix = &brief_id[..8];
    let by_prefix = tokio::time::timeout(
        Duration::from_secs(5),
        crate::briefs::read(&core, json!({"id": prefix})),
    )
    .await
    .context("prefix brief read timed out with 3/4 reader connections held")??;
    assert_eq!(by_prefix["id"], brief_id);

    for tx in releases {
        let _ = tx.send(());
    }
    for holder in holders {
        holder.join().expect("reader holder thread panicked");
    }

    // Also fan out 8 concurrent exact brief reads (> pool size 4) simultaneously.
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let core = core.clone();
        let id = brief_id.clone();
        tasks.spawn(async move { crate::briefs::read(&core, json!({"id": id})).await });
    }
    while let Some(res) = tokio::time::timeout(Duration::from_secs(5), tasks.join_next())
        .await
        .context("concurrent brief reads timed out")?
    {
        let reply = res??;
        assert_eq!(reply["id"], brief_id);
    }

    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn update_brief_supports_atomic_partial_edits() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let owner = thread(&mut store, "Author")?;
    let created = store.create_brief(
        &owner,
        json!({
            "title": "Latency report",
            "summary": "Initial numbers",
            "text": "# Latency\n\n- p50: 12 ms\n- p99: 48 ms\n\nNote: beta build.\nRepeat: beta build.\nUnique marker: SENTINEL_BODY_TEXT"
        }),
    )?;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["revision"], 1);

    // 1. Single edit.
    let rev2 = store.update_brief(
        &owner,
        json!({
            "id": id,
            "revision": 1,
            "edits": [{"old_string": "- p50: 12 ms", "new_string": "- p50: 9 ms"}],
        }),
    )?;
    assert_eq!(rev2["revision"], 2);
    assert!(rev2["text"].as_str().unwrap().contains("- p50: 9 ms"));
    assert!(rev2["text"].as_str().unwrap().contains("- p99: 48 ms"));

    // 2. Multiple ordered edits (second edit builds on the first) + replace_all + summary update.
    let rev3 = store.update_brief(
        &owner,
        json!({
            "id": id,
            "revision": 2,
            "summary": "After tuning",
            "edits": [
                {"old_string": "- p99: 48 ms", "new_string": "- p99: 31 ms\n- max: 60 ms"},
                {"old_string": "- max: 60 ms", "new_string": "- max: 55 ms"},
                {"old_string": "beta build", "new_string": "release build", "replace_all": true},
            ],
        }),
    )?;
    assert_eq!(rev3["revision"], 3);
    assert_eq!(rev3["summary"], "After tuning");
    let body3 = rev3["text"].as_str().unwrap();
    assert!(body3.contains("- p99: 31 ms\n- max: 55 ms"), "{body3}");
    assert!(!body3.contains("beta build"), "{body3}");
    assert_eq!(body3.matches("release build").count(), 2, "{body3}");

    // 3. Not-found on edit 2 of 2 fails atomically (neither edit 1 nor title applies,
    // and the error names the failing edit without dumping the brief body).
    let missing = store
        .update_brief(
            &owner,
            json!({
                "id": id,
                "revision": 3,
                "title": "Must not apply",
                "edits": [
                    {"old_string": "- p50: 9 ms", "new_string": "- p50: 1 ms"},
                    {"old_string": "nonexistent line", "new_string": "x"},
                ],
            }),
        )
        .unwrap_err()
        .to_string();
    assert!(missing.contains("edit 2 of 2"), "{missing}");
    assert!(missing.contains("not found"), "{missing}");
    assert!(
        !missing.contains("SENTINEL_BODY_TEXT"),
        "error must not dump brief body: {missing}"
    );
    let unchanged = store.plan(&id)?;
    assert_eq!(unchanged["revision"], 3);
    assert_eq!(unchanged["title"], "Latency report");
    assert!(unchanged["text"].as_str().unwrap().contains("- p50: 9 ms"));

    // 4. Ambiguous match (multiple occurrences without replace_all) fails atomically.
    let ambiguous = store
        .update_brief(
            &owner,
            json!({
                "id": id,
                "revision": 3,
                "edits": [
                    {"old_string": "- p50: 9 ms", "new_string": "- p50: 2 ms"},
                    {"old_string": "release build", "new_string": "ga build"},
                ],
            }),
        )
        .unwrap_err()
        .to_string();
    assert!(ambiguous.contains("edit 2 of 2"), "{ambiguous}");
    assert!(ambiguous.contains("matches 2 times"), "{ambiguous}");
    assert!(ambiguous.contains("replace_all"), "{ambiguous}");
    assert!(
        !ambiguous.contains("SENTINEL_BODY_TEXT"),
        "error must not dump brief body: {ambiguous}"
    );
    assert_eq!(store.plan(&id)?["revision"], 3);
    assert!(
        store.plan(&id)?["text"]
            .as_str()
            .unwrap()
            .contains("- p50: 9 ms")
    );

    // 5. Mixing `text` and `edits` is rejected without mutating the brief.
    let mixed = store
        .update_brief(
            &owner,
            json!({
                "id": id,
                "revision": 3,
                "text": "full replacement",
                "edits": [{"old_string": "- p50: 9 ms", "new_string": "- p50: 3 ms"}],
            }),
        )
        .unwrap_err()
        .to_string();
    assert!(
        mixed.contains("both text and edits"),
        "expected mutual-exclusion error: {mixed}"
    );
    assert_eq!(store.plan(&id)?["revision"], 3);

    // 6. Empty `edits`, empty `old_string`, and unknown fields inside an edit are rejected.
    let empty_edits = store
        .update_brief(&owner, json!({"id": id, "revision": 3, "edits": []}))
        .unwrap_err()
        .to_string();
    assert!(empty_edits.contains("not be empty"), "{empty_edits}");

    let empty_old = store
        .update_brief(
            &owner,
            json!({"id": id, "revision": 3, "edits": [{"old_string": "", "new_string": "x"}]}),
        )
        .unwrap_err()
        .to_string();
    assert!(empty_old.contains("edit 1 of 1"), "{empty_old}");
    assert!(empty_old.contains("not be empty"), "{empty_old}");

    let unknown_field = store
        .update_brief(
            &owner,
            json!({
                "id": id,
                "revision": 3,
                "edits": [{"old_string": "release build", "new_string": "ga", "replaceAll": true}],
            }),
        )
        .unwrap_err()
        .to_string();
    assert!(unknown_field.contains("edit 1 of 1"), "{unknown_field}");
    assert!(unknown_field.contains("replaceAll"), "{unknown_field}");

    let malformed_second = store
        .update_brief(
            &owner,
            json!({
                "id": id,
                "revision": 3,
                "edits": [
                    {"old_string": "- p50: 9 ms", "new_string": "- p50: 1 ms"},
                    {"old_string": "release build"},
                ],
            }),
        )
        .unwrap_err()
        .to_string();
    assert!(
        malformed_second.contains("edit 2 of 2"),
        "{malformed_second}"
    );
    assert!(
        malformed_second.contains("new_string"),
        "{malformed_second}"
    );
    assert!(
        !malformed_second.contains("SENTINEL_BODY_TEXT"),
        "error must not dump brief body: {malformed_second}"
    );
    assert_eq!(store.plan(&id)?["revision"], 3);

    // 6b. Exceeding the 2 MiB artifact limit on an edit names the failing edit and leaves the brief unchanged.
    let oversized = "x".repeat(2 * 1024 * 1024 + 1);
    let too_big = store
        .update_brief(
            &owner,
            json!({
                "id": id,
                "revision": 3,
                "edits": [{"old_string": "- p50: 9 ms", "new_string": oversized}],
            }),
        )
        .unwrap_err()
        .to_string();
    assert!(too_big.contains("edit 1 of 1"), "{too_big}");
    assert!(too_big.contains("2 MiB"), "{too_big}");
    assert!(
        !too_big.contains("SENTINEL_BODY_TEXT"),
        "error must not dump brief body: {too_big}"
    );
    assert_eq!(store.plan(&id)?["revision"], 3);
    assert!(
        store.plan(&id)?["text"]
            .as_str()
            .unwrap()
            .contains("- p50: 9 ms")
    );

    // 7. Stale revision is rejected before applying edits (even if old_string wouldn't match).
    let stale = store
        .update_brief(
            &owner,
            json!({
                "id": id,
                "revision": 2,
                "edits": [{"old_string": "nonexistent", "new_string": "x"}],
            }),
        )
        .unwrap_err()
        .to_string();
    assert!(stale.contains("changed since"), "{stale}");
    assert_eq!(store.plan(&id)?["revision"], 3);
    assert_eq!(store.revisions(&owner, &id)?.len(), 3);

    // 8. Successive high-match-count replace_all edits (both adjacent and non-adjacent)
    // complete in linear time without quadratic span remapping.
    let contiguous = store.create_brief(
        &owner,
        json!({"title": "Dense", "summary": "High match count", "text": "a".repeat(100_000)}),
    )?;
    let contiguous_id = contiguous["id"].as_str().unwrap().to_owned();
    let started = std::time::Instant::now();
    let contiguous_rev2 = store.update_brief(
        &owner,
        json!({
            "id": contiguous_id,
            "revision": 1,
            "edits": [
                {"old_string": "a", "new_string": "bb", "replace_all": true},
                {"old_string": "bb", "new_string": "c", "replace_all": true},
            ],
        }),
    )?;
    assert_eq!(contiguous_rev2["revision"], 2);
    assert_eq!(
        contiguous_rev2["text"].as_str().unwrap(),
        "c".repeat(100_000)
    );

    let spaced = store.create_brief(
        &owner,
        json!({"title": "Spaced", "summary": "Non-adjacent matches", "text": "a ".repeat(50_000)}),
    )?;
    let spaced_id = spaced["id"].as_str().unwrap().to_owned();
    let spaced_rev2 = store.update_brief(
        &owner,
        json!({
            "id": spaced_id,
            "revision": 1,
            "edits": [
                {"old_string": "a", "new_string": "bb", "replace_all": true},
                {"old_string": "bb", "new_string": "c", "replace_all": true},
            ],
        }),
    )?;
    assert_eq!(spaced_rev2["revision"], 2);
    assert_eq!(spaced_rev2["text"].as_str().unwrap(), "c ".repeat(50_000));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "high-match-count replace_all edits took too long: {:?}",
        started.elapsed()
    );
    Ok(())
}

#[tokio::test]
async fn update_brief_partial_edits_work_on_html_briefs_and_live_refresh() -> Result<()> {
    struct RecordingEvents(parking_lot::Mutex<Vec<(String, Value)>>);
    impl Events for RecordingEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let events = Arc::new(RecordingEvents(parking_lot::Mutex::new(Vec::new())));
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));
    let owner = {
        let mut store = core.state.store.lock();
        let id = thread(&mut store, "HTML Writer")?;
        let mut row = store.thread(&id)?;
        row.active_turn = true;
        store.save_thread(&row)?;
        id
    };

    let initial_html = concat!(
        "<!DOCTYPE html><html lang=\"en\"><head><style>body{margin:0}</style></head>",
        "<body><h1>Throughput</h1><p>Current: 120 tok/s</p>",
        "<p>Target: 200 tok/s</p><p>Status: amber</p><p>Owner: amber</p>",
        "<!-- HTML_SENTINEL --></body></html>"
    );
    let created = execute(
        &core,
        &owner,
        "create_brief",
        json!({"title": "Perf", "summary": "Baseline", "text": initial_html}),
        true,
    )
    .await?;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["revision"], 1);
    events.0.lock().clear();

    // Agent edits the HTML source directly; Markdown fallback is re-derived, agent reply
    // strips `text`/`html` and returns revision 2, and `river-pilot-changed` fires.
    let updated = execute(
        &core,
        &owner,
        "update_brief",
        json!({
            "id": id,
            "revision": 1,
            "edits": [
                {"old_string": "<p>Current: 120 tok/s</p>", "new_string": "<p>Current: 185 tok/s</p>"},
                {"old_string": "amber", "new_string": "green", "replace_all": true},
            ],
        }),
        true,
    )
    .await?;
    assert_eq!(updated["revision"], 2);
    assert!(updated.get("text").is_none());
    assert!(updated.get("html").is_none());
    assert!(
        events
            .0
            .lock()
            .iter()
            .any(|(name, payload)| name == "river-pilot-changed" && payload == &json!(owner)),
        "expected river-pilot-changed so Briefs pane refreshes live"
    );

    let stored = core.state.store.lock().plan(&id)?;
    let stored_html = stored["html"].as_str().unwrap();
    let stored_md = stored["text"].as_str().unwrap();
    assert!(
        stored_html.contains("<p>Current: 185 tok/s</p>"),
        "{stored_html}"
    );
    assert!(
        stored_html.contains("<p>Status: green</p>"),
        "{stored_html}"
    );
    assert!(stored_html.contains("<p>Owner: green</p>"), "{stored_html}");
    assert!(stored_md.contains("Current: 185 tok/s"), "{stored_md}");
    assert!(stored_md.contains("Status: green"), "{stored_md}");
    assert!(!stored_md.contains("120 tok/s"), "{stored_md}");

    // Matching only against the derived Markdown fallback fails with an actionable hint
    // without dumping the HTML body or mutating the brief.
    let fallback_err = execute(
        &core,
        &owner,
        "update_brief",
        json!({
            "id": id,
            "revision": 2,
            "edits": [{"old_string": "# Throughput", "new_string": "# New"}],
        }),
        true,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(fallback_err.contains("edit 1 of 1"), "{fallback_err}");
    assert!(fallback_err.contains("brief HTML"), "{fallback_err}");
    assert!(fallback_err.contains("html field"), "{fallback_err}");
    assert!(
        !fallback_err.contains("HTML_SENTINEL"),
        "error must not dump brief HTML: {fallback_err}"
    );
    assert_eq!(core.state.store.lock().plan(&id)?["revision"], 2);

    // Partial edits cannot accidentally strip the HTML document root and corrupt the brief
    // into raw HTML stored as Markdown.
    let stripped_root = execute(
        &core,
        &owner,
        "update_brief",
        json!({
            "id": id,
            "revision": 2,
            "edits": [{"old_string": "<!DOCTYPE html><html lang=\"en\"><head><style>body{margin:0}</style></head><body>", "new_string": "<div>"}],
        }),
        true,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        stripped_root.contains("HTML document root"),
        "{stripped_root}"
    );
    let still_html = core.state.store.lock().plan(&id)?;
    assert_eq!(still_html["revision"], 2);
    assert_eq!(still_html["html"], stored_html);

    // Combined HTML + derived Markdown fallback exceeding 2 MiB (even when HTML alone is
    // under 2 MiB) reports the failing edit index and leaves the brief unchanged.
    let combined_overflow = format!("<p>{}</p>", "a".repeat(1_100_000));
    let combined_err = execute(
        &core,
        &owner,
        "update_brief",
        json!({
            "id": id,
            "revision": 2,
            "edits": [
                {"old_string": "<p>Target: 200 tok/s</p>", "new_string": "<p>Target: 250 tok/s</p>"},
                {"old_string": "<p>Owner: green</p>", "new_string": combined_overflow},
            ],
        }),
        true,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(combined_err.contains("edit 2 of 2"), "{combined_err}");
    assert!(combined_err.contains("2 MiB"), "{combined_err}");
    assert!(
        !combined_err.contains("HTML_SENTINEL"),
        "error must not dump brief HTML: {combined_err}"
    );
    let after_overflow = core.state.store.lock().plan(&id)?;
    assert_eq!(after_overflow["revision"], 2);
    assert_eq!(after_overflow["html"], stored_html);

    // Unresolved rollback recovery (`recoveredHtml` present, no `html`) refuses partial edits
    // so they cannot silently convert the brief to Markdown and drop recovery.
    let edited_fallback = "# Throughput\n\nCurrent: 185 tok/s (rollback edit)";
    let rollback_row = json!({
        "id": id,
        "threadId": owner,
        "kind": "brief",
        "title": "Perf",
        "text": edited_fallback,
        "summary": "Baseline",
        "todos": [],
        "revision": 3,
        "at": "2026-12-06T03:05:00Z",
        "unread": false,
        "archived": false,
    });
    {
        let store = core.state.store.lock();
        store.conn.execute(
            "UPDATE artifacts SET body=?2 WHERE id=?1",
            rusqlite::params![id, rollback_row.to_string()],
        )?;
        store.conn.execute(
            "INSERT INTO artifact_revisions VALUES(?1, 3, ?2)",
            rusqlite::params![id, rollback_row.to_string()],
        )?;
    }
    let recovery_err = execute(
        &core,
        &owner,
        "update_brief",
        json!({
            "id": id,
            "revision": 3,
            "edits": [{"old_string": "rollback edit", "new_string": "typo fix"}],
        }),
        true,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(recovery_err.contains("recovered HTML"), "{recovery_err}");
    let preserved = core.state.store.lock().plan(&id)?;
    assert_eq!(preserved["revision"], 3);
    assert_eq!(preserved["text"], edited_fallback);
    assert_eq!(preserved["recoveredHtml"], stored_html);
    assert!(preserved.get("format").is_none());

    core.state.agent.shutdown();
    Ok(())
}
