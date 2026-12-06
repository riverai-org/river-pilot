use std::{future::Future, path::Path, pin::Pin, sync::Arc, time::Duration};

use anyhow::Result;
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
