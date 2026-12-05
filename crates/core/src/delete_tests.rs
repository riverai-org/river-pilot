use std::{future::Future, path::Path, pin::Pin, sync::Arc};

use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::{Caller, PeerEvent, PeerKind, Settled, Watch, WatchScope},
    machine::Machine,
    model::Workspace,
    peers::Peer,
    session::{Request, handle_in},
    store::{Deleted, Store, rows},
};

const PR: &str = "https://github.com/acme/app/pull/1";

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn core(root: &Path) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        Store::open(root)?,
        Config::default(),
        None,
    )?;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Silent),
        Arc::new(NoopPlatform),
    ))
}

fn workspace(cwd: &str) -> Workspace {
    Workspace {
        cwd: cwd.into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn thread(store: &mut Store) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(&id, "Task", workspace("/tmp"))?;
    Ok(id)
}

type Write<'a> = Box<dyn Fn(&mut Store) -> Result<()> + 'a>;

fn write<'a>(body: impl Fn(&mut Store) -> Result<()> + 'a) -> Write<'a> {
    Box::new(body)
}

fn refused(name: &str, result: Result<()>) {
    assert!(
        matches!(&result, Err(error) if error.is::<Deleted>()),
        "{name} must refuse a deleted thread: {result:?}"
    );
}

fn event(from: &str) -> PeerEvent {
    PeerEvent {
        id: Uuid::new_v4().to_string(),
        from: from.to_owned(),
        request_id: None,
        kind: PeerKind::Message,
        text: "Status update".into(),
        at: "2026-11-12T00:00:00.000Z".into(),
        part: None,
        parts: None,
        delegate: false,
        pr_status: None,
    }
}

/// Every row the store keeps for thread `id`, and every outbox row.
fn footprint(store: &Store, id: &str) -> Result<Vec<Value>> {
    rows(
        &store.conn,
        "SELECT json_array('threads',body) FROM threads WHERE id=?1
        UNION ALL SELECT json_array('items',id,body,seq) FROM items WHERE thread_id=?1
        UNION ALL SELECT json_array('events',seq,body) FROM events WHERE thread_id=?1
        UNION ALL SELECT json_array('journal',id,kind,text,data) FROM journal WHERE thread_id=?1
        UNION ALL SELECT json_array('workspaces',id,body) FROM workspaces WHERE thread_id=?1
        UNION ALL SELECT json_array('queued_messages',id,body) FROM queued_messages WHERE thread_id=?1
        UNION ALL SELECT json_array('requests',id,body) FROM requests WHERE thread_id=?1
        UNION ALL SELECT json_array('peer_inbox',seq,body,consumed) FROM peer_inbox WHERE recipient=?1
        UNION ALL SELECT json_array('human_decisions',id,body) FROM human_decisions WHERE thread_id=?1
        UNION ALL SELECT json_array('prs',id,body) FROM prs WHERE thread_id=?1
        UNION ALL SELECT json_array('artifacts',id,body) FROM artifacts WHERE thread_id=?1
        UNION ALL SELECT json_array('artifact_revisions',r.id,r.revision) FROM artifact_revisions r JOIN artifacts a ON a.id=r.id WHERE a.thread_id=?1
        UNION ALL SELECT json_array('milestones',id,body) FROM milestones WHERE thread_id=?1
        UNION ALL SELECT json_array('watches',scope,target) FROM watches WHERE subscriber=?1
        UNION ALL SELECT json_array('watch_sent',scope,target,host) FROM watch_sent WHERE subscriber=?1
        UNION ALL SELECT json_array('team_conversations',agent,conversation) FROM team_conversations WHERE thread_id=?1
        UNION ALL SELECT json_array('peer_outbox',id,body) FROM peer_outbox",
        [id],
    )
}

#[test]
fn every_store_writer_refuses_a_deleted_thread_and_changes_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store)?;
    let other = thread(&mut store)?;
    let remote = thread(&mut store)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','peer-host') WHERE id=?1",
        [&remote],
    )?;
    let (queued, _) = store.enqueue_request(
        &id,
        "Queued work".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread {
            thread: other.clone(),
        },
        None,
    )?;
    let plan = store.update_artifact(
        &id,
        &json!({"kind":"plan","title":"Plan","text":"Steps","summary":"Two steps"}),
    )?;
    let plan = plan["id"].as_str().unwrap_or_default().to_owned();
    let deleted = store.mark_deleted(&id)?;
    assert!(deleted.deleted && deleted.parent.is_none() && deleted.warp.is_none());
    let before = footprint(&store, &id)?;

    let host = store.host.clone();
    let writes: Vec<(&str, Write<'_>)> = vec![
        (
            "patch",
            write(|store| store.patch(json!({"id":id,"title":"Renamed"})).map(drop)),
        ),
        (
            "journal",
            write(|store| store.journal(&id, "note", "Note", json!({}))),
        ),
        (
            "write_workspace",
            write(|store| store.bind(&id, workspace("/var")).map(drop)),
        ),
        (
            "event",
            write(|store| {
                store
                    .event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))
                    .map(drop)
            }),
        ),
        (
            "update_running_item",
            write(|store| {
                store.event(&json!({"kind":"item","threadId":id,"item":{"id":"streaming","threadId":id,"kind":"assistant","state":"running","text":"Partial"}})).map(drop)
            }),
        ),
        (
            "record",
            write(|store| store.record(Some(id.as_str()), &json!({"kind":"usage"}))),
        ),
        (
            "set_setup",
            write(|store| store.set_setup(&id, None).map(drop)),
        ),
        (
            "set_unread",
            write(|store| store.set_unread(&id, true).map(drop)),
        ),
        (
            "dismiss_error",
            write(|store| store.dismiss_error(&id, "error").map(drop)),
        ),
        (
            "save_thread",
            write(|store| {
                let mut thread = store.thread(&id)?;
                thread.deleted = false;
                store.save_thread(&thread)
            }),
        ),
        (
            "insert_peer_event",
            write(|store| store.insert_peer_event(&id, &other, &event(&other))),
        ),
        (
            "insert_peer",
            write(|store| {
                let tx = store.conn.transaction()?;
                crate::delegation::insert_peer(&tx, &host, &id, &event(&other))
            }),
        ),
        (
            "insert_parts",
            write(|store| {
                let tx = store.conn.transaction()?;
                crate::delegation::insert_parts(&tx, &host, &id, &[event(&other)])
            }),
        ),
        (
            "subscribe",
            write(|store| store.subscribe(&id, WatchScope::All, None).map(drop)),
        ),
        (
            "mirrored_watch",
            write(|store| {
                store.mirrored_watch(
                    &json!({"subscriber":id,"scope":"all","target":"","subscribe":true}),
                )
            }),
        ),
        (
            "send_watch",
            write(|store| {
                let watch = Watch {
                    subscriber: id.clone(),
                    scope: WatchScope::All,
                    target: String::new(),
                };
                store.mirror_watch(&watch, true).map(drop)
            }),
        ),
        (
            "digest",
            write(|store| store.watch_digest(&id, Settled::Retired).map(drop)),
        ),
        (
            "take_peers",
            write(|store| store.take_peers(&id, None).map(drop)),
        ),
        (
            "request_delivery_failed",
            write(|store| store.request_delivery_failed(&id, &queued.id, "Could not start")),
        ),
        (
            "declare_needs",
            write(|store| store.declare_needs(&id, None, &[]).map(drop)),
        ),
        (
            "complete_need",
            write(|store| store.complete_need(&id, "need", None)),
        ),
        (
            "resolve_need_row",
            write(|store| {
                crate::needs_human::resolve_need_row(
                    &store.conn,
                    &json!({"id":"need","threadId":id}),
                    "gone",
                    "2026-11-12T00:00:00.000Z",
                )
                .map(drop)
            }),
        ),
        ("save_queued", write(|store| store.save_queued(&queued))),
        (
            "enqueue_request",
            write(|store| {
                store
                    .enqueue_request(
                        &id,
                        "More".into(),
                        Vec::new(),
                        Vec::new(),
                        Caller::User,
                        None,
                    )
                    .map(drop)
            }),
        ),
        (
            "enqueue_resume",
            write(|store| store.enqueue_resume(&id, "resume".into()).map(drop)),
        ),
        (
            "claim_queued",
            write(|store| store.claim_queued(&id, None).map(drop)),
        ),
        (
            "defer_queued",
            write(|store| store.defer_queued(&id, &queued.id)),
        ),
        (
            "release_queued",
            write(|store| store.release_queued(&id, &queued.id)),
        ),
        ("release_sending", write(|store| store.release_sending(&id))),
        (
            "delete_queued",
            write(|store| store.delete_queued(&id, &queued.id)),
        ),
        (
            "save_pr",
            write(|store| {
                store
                    .save_pr(&id, json!({"id":PR,"url":PR,"title":"Fix","state":"OPEN"}))
                    .map(drop)
            }),
        ),
        (
            "detach_pr",
            write(|store| store.detach_pr(&id, PR).map(drop)),
        ),
        (
            "pr_error",
            write(|store| store.pr_error(&id, PR, "unreachable")),
        ),
        (
            "record_milestone",
            write(|store| {
                store
                    .record_milestone(
                        &id,
                        &json!({"title":"Done","kind":"feature","state":"completed","evidence":[],"area":"river-pilot"}),
                    )
                    .map(drop)
            }),
        ),
        (
            "update_artifact",
            write(|store| {
                store
                    .update_artifact(
                        &id,
                        &json!({"kind":"brief","title":"Brief","text":"Text","summary":"Summary"}),
                    )
                    .map(drop)
            }),
        ),
        (
            "delegate_plan_attributed",
            write(|store| {
                store
                    .delegate_plan(
                        &id,
                        serde_json::from_value(
                            json!({"plan":plan,"revision":1,"prompt":"Build it"}),
                        )?,
                    )
                    .map(drop)
            }),
        ),
        (
            "mark_plan_built",
            write(|store| store.mark_plan_built(&plan, 1, "request")),
        ),
        (
            "take_answers",
            write(|store| store.take_answers(&id, &Default::default()).map(drop)),
        ),
    ];
    for (name, attempt) in &writes {
        refused(name, attempt(&mut store));
        assert_eq!(footprint(&store, &id)?, before, "{name} changed a row");
    }

    store.settle_retired_requests(&id)?;
    store.cancel_requests_from(&id)?;
    let digests = store.gateway_digest(&[deleted], |listing| listing.to_owned())?;
    assert!(digests.is_empty());
    assert_eq!(
        footprint(&store, &id)?,
        before,
        "a sweeper skips a deleted thread"
    );
    assert!(store.thread(&id)?.deleted);
    Ok(())
}

#[tokio::test]
async fn a_head_move_observed_after_the_thread_is_deleted_records_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let checkout = tempfile::tempdir()?;
    let git = |args: &[&str]| -> Result<()> {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(checkout.path())
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    };
    git(&["init", "-b", "trunk"])?;
    git(&["commit", "--allow-empty", "-m", "first"])?;
    let cwd = checkout
        .path()
        .canonicalize()?
        .to_string_lossy()
        .into_owned();
    let observed =
        crate::workflow::inspect_workspace(&Machine, &crate::credentials::Operation::new(), &cwd)
            .await?;
    let core = core(root.path())?;
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(&id, "Worker", observed)?;
    crate::git::observe_head(&core, &id).await;
    git(&["commit", "--allow-empty", "-m", "second"])?;
    crate::git::AFTER_BRANCH_NAME.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            core.state
                .store
                .lock()
                .mark_deleted(&id)
                .expect("deleting the thread");
        }));
    });
    crate::git::observe_head(&core, &id).await;
    assert!(
        crate::git::AFTER_BRANCH_NAME.with(|hook| hook.borrow().is_none()),
        "the thread was deleted while observe_head awaited branch_name"
    );
    let store = core.state.store.lock();
    let journaled: i64 = store.conn.query_row(
        "SELECT count(*) FROM journal WHERE thread_id=?1 AND kind='head'",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(journaled, 0, "no head row for a deleted thread");
    assert!(store.thread(&id)?.deleted);
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_request_to_a_deleted_thread_fails_at_once_and_writes_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (caller, id) = {
        let mut store = core.state.store.lock();
        let caller = thread(&mut store)?;
        let id = thread(&mut store)?;
        store.mark_deleted(&id)?;
        (caller, id)
    };
    let before = footprint(&core.state.store.lock(), &id)?;
    let sent = crate::warps::execute(
        &core,
        &caller,
        json!({"op":"send","thread":id,"text":"Do this","kind":"request"}),
    )
    .await;
    assert!(
        matches!(&sent, Err(error) if error.is::<Deleted>()),
        "{sent:?}"
    );
    let store = core.state.store.lock();
    assert_eq!(footprint(&store, &id)?, before);
    let opened: i64 = store.conn.query_row(
        "SELECT (SELECT count(*) FROM requests) + (SELECT count(*) FROM queued_messages)",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(opened, 0, "no request or queued message was recorded");
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A link to `owner`: each request runs on the owner's daemon as a
/// linked peer's would.
struct Session {
    owner: Core,
    from: String,
}

impl crate::peers::Session for Session {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            handle_in(&self.owner, Actor::Peer(self.from.clone()), request, None).await
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({})
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_event_to_a_deleted_thread_is_acked_and_dropped_and_the_outbox_moves_on()
-> Result<()> {
    let sender_root = tempfile::tempdir()?;
    let owner_root = tempfile::tempdir()?;
    let sender = core(sender_root.path())?;
    let owner = core(owner_root.path())?;
    let owner_host = owner.state.store.lock().host.clone();
    let sender_host = sender.state.store.lock().host.clone();
    let (gone, live) = {
        let mut store = owner.state.store.lock();
        let gone = thread(&mut store)?;
        let live = thread(&mut store)?;
        store.pause_queue(&live)?;
        (gone, live)
    };
    let from = {
        let mut store = sender.state.store.lock();
        for id in [&gone, &live] {
            let replica = owner.state.store.lock().thread(id)?;
            store.replica_put_thread(&replica)?;
        }
        let from = thread(&mut store)?;
        store.pause_queue(&from)?;
        store.post_peer(&gone, &from, None, PeerKind::Message, "First")?;
        store.post_peer(&live, &from, None, PeerKind::Message, "Second")?;
        from
    };
    owner.state.store.lock().mark_deleted(&gone)?;
    sender.state.peers.register(Arc::new(Peer::new(
        owner_host.clone(),
        "owner".into(),
        Arc::new(Session {
            owner: owner.clone(),
            from: sender_host,
        }),
    )))?;

    let delivered = crate::peers::deliver_outbox(&sender, &owner_host).await?;

    assert_eq!(delivered, 2, "both rows were taken");
    assert!(
        sender
            .state
            .store
            .lock()
            .peer_outbox_pending(&owner_host)?
            .is_empty(),
        "the outbox holds nothing after a deleted recipient"
    );
    let inbox = |id: &str| -> Result<Vec<Value>> {
        rows(
            &owner.state.store.lock().conn,
            "SELECT body FROM peer_inbox WHERE recipient=?1",
            [id],
        )
    };
    assert!(inbox(&gone)?.is_empty(), "the deleted thread got nothing");
    let received = inbox(&live)?;
    assert_eq!(received.len(), 1, "{received:?}");
    assert_eq!(received[0]["text"], "Second");
    let told = rows(
        &sender.state.store.lock().conn,
        "SELECT body FROM peer_inbox WHERE recipient=?1",
        [&from],
    )?;
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0]["from"], gone.as_str());
    assert_eq!(told[0]["kind"], "failure");

    let watched = crate::peers::receive_outbox(
        &owner,
        "watch",
        &json!({"op":"watch","subscriber":gone,"scope":"all","target":"","subscribe":true}),
    )
    .await?;
    assert_eq!(watched["deleted"], true);
    let watches: i64 = owner.state.store.lock().conn.query_row(
        "SELECT count(*) FROM watches WHERE subscriber=?1",
        [&gone],
        |row| row.get(0),
    )?;
    assert_eq!(watches, 0);
    sender.state.agent.shutdown();
    owner.state.agent.shutdown();
    Ok(())
}

#[test]
fn a_deleted_thread_is_never_closed_imported_or_restored() -> Result<()> {
    let source_root = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let mut source = Store::open(source_root.path())?;
    let id = thread(&mut source)?;
    let manifest = source.manifest(&id)?;
    let mut store = Store::open(root.path())?;
    store.import_thread(&manifest, "h1", "Laptop")?;
    store.mark_deleted(&id)?;
    let empty = thread(&mut store)?;
    let deleted = store.mark_deleted(&empty)?;
    assert!(!store.closable(&deleted)?, "a deleted row is never closed");
    drop(store);
    let mut store = Store::open(root.path())?;
    assert!(
        store.thread(&empty)?.deleted,
        "the startup cleanup of empty retired threads keeps a deleted row"
    );

    let imported = store.import_thread(&manifest, "h1", "Laptop");
    assert!(
        matches!(&imported, Err(error) if error.is::<Deleted>()),
        "{imported:?}"
    );
    let archive = tempfile::tempdir()?;
    fs_err::write(
        archive.path().join("manifest.json"),
        serde_json::to_string(&manifest)?,
    )?;
    let restored = store.restore_archive(archive.path());
    assert!(
        matches!(&restored, Err(error) if error.is::<Deleted>()),
        "{restored:?}"
    );
    let thread = store.thread(&id)?;
    assert!(thread.deleted);
    assert_eq!(thread.title, "Deleted thread");
    Ok(())
}

/// Whether `value`'s `threads` list names thread `id`.
fn listed(value: &Value, id: &str) -> bool {
    value["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|thread| thread["id"] == id)
}

#[test]
fn a_deleted_threads_plans_milestones_needs_and_prs_are_hidden_at_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store)?;
    let other = thread(&mut store)?;
    for (number, owner) in [&id, &other].into_iter().enumerate() {
        let url = format!("https://github.com/acme/app/pull/{}", number + 10);
        store.create_plan(
            owner,
            json!({"name":"Plan","overview":"Two steps","plan":"Do both"}),
        )?;
        store.record_milestone(
            owner,
            &json!({"title":"Shipped","kind":"feature","state":"completed","evidence":[PR],"area":"river-pilot"}),
        )?;
        store.declare_needs(
            owner,
            None,
            &[serde_json::from_value(
                json!({"kind":"action","title":"Sign in"}),
            )?],
        )?;
        store.save_pr(
            owner,
            json!({"id":url,"url":url,"title":"Fix","state":"OPEN"}),
        )?;
    }
    store.patch(json!({"id":id,"placement":"retired"}))?;
    let owners = |value: &Value, list: &str| -> Vec<String> {
        value[list]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["threadId"].as_str().map(str::to_owned))
            .collect()
    };
    let plan_of = |store: &Store, owner: &str| -> Result<String> {
        Ok(store.plans()?["plans"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|plan| plan["threadId"] == owner)
            .and_then(|plan| plan["id"].as_str())
            .unwrap_or_default()
            .to_owned())
    };
    let hidden = plan_of(&store, &id)?;
    let kept = plan_of(&store, &other)?;
    assert_ne!(store.plan(&hidden)?, Value::Null);

    store.delete_thread(&id)?;

    let plans = store.plans()?;
    assert_eq!(owners(&plans, "plans"), std::slice::from_ref(&other));
    assert_eq!(
        owners(&store.plan_summaries()?, "plans"),
        std::slice::from_ref(&other)
    );
    assert_eq!(
        store.plan(&hidden)?,
        Value::Null,
        "its plan no longer reads"
    );
    assert_ne!(
        store.plan(&kept)?,
        Value::Null,
        "a live thread's plan still does"
    );
    let activity = store.activity("2000-01-01T00:00:00Z", "2100-01-01T00:00:00Z")?;
    assert_eq!(owners(&activity, "outcomes"), std::slice::from_ref(&other));
    assert!(
        !listed(&activity, &id),
        "read_activity lists no deleted thread"
    );
    assert!(listed(&activity, &other));
    assert!(!listed(&store.plans()?, &id));
    assert!(!listed(&store.pr_index()?, &id));
    let needs = store.needs_human(None)?;
    assert!(
        needs.iter().all(|need| need.thread_id == other),
        "{needs:?}"
    );
    assert_eq!(needs.len(), 1);
    assert_eq!(
        owners(&store.pr_index()?, "prs"),
        std::slice::from_ref(&other)
    );
    assert_eq!(
        owners(&store.open_pr_index()?, "prs"),
        std::slice::from_ref(&other)
    );
    let read = store.read_thread(&other, serde_json::from_value(json!({"id":id}))?);
    assert!(
        matches!(&read, Err(error) if error.is::<Deleted>()),
        "{read:?}"
    );
    let found = crate::search::run(&store, &serde_json::from_value(json!({"query":"in:all"}))?)?;
    assert!(found.to_string().contains(&other), "{found}");
    assert!(!found.to_string().contains(&id), "search hides it: {found}");
    Ok(())
}

#[test]
fn delete_refuses_a_live_child_and_takes_a_child_then_its_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = thread(&mut store)?;
    let child = thread(&mut store)?;
    let warp = store.create_warp("Family")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &parent)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.placement','retired') WHERE id IN (?1,?2)",
        [&parent, &child],
    )?;

    let refused = store.delete_thread(&parent);
    assert!(
        refused
            .as_ref()
            .is_err_and(|error| error.to_string().contains("subthread")),
        "{refused:?}"
    );
    assert!(!store.deleted(&parent)?, "nothing was written");

    let deleted = store.delete_thread(&child)?;
    assert!(deleted.deleted && deleted.parent.is_none() && deleted.delegation.is_none());
    let deleted = store.delete_thread(&parent)?;
    assert!(deleted.deleted);
    assert_eq!(deleted.title, "Deleted thread");
    Ok(())
}

#[test]
fn delete_refuses_a_thread_that_is_not_retired_idle_owned_and_set_up() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let active = thread(&mut store)?;
    let refused = |store: &mut Store, id: &str, why: &str| {
        let result = store.delete_thread(id);
        assert!(result.is_err(), "{why}: {result:?}");
        assert!(
            !store.deleted(id).unwrap_or(true),
            "{why}: nothing was written"
        );
    };
    refused(&mut store, &active, "an active thread");

    let running = thread(&mut store)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.placement','retired','$.status','running') WHERE id=?1",
        [&running],
    )?;
    refused(&mut store, &running, "a running thread");

    let setting_up = thread(&mut store)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.placement','retired','$.setup',json('{\"state\":\"preparing\",\"detail\":\"Copying history\"}')) WHERE id=?1",
        [&setting_up],
    )?;
    refused(&mut store, &setting_up, "a thread being set up");

    let replica = thread(&mut store)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.placement','retired','$.host','peer-host') WHERE id=?1",
        [&replica],
    )?;
    refused(&mut store, &replica, "a replica");

    let retired_with = |store: &mut Store,
                        field: &str,
                        value: serde_json::Value|
     -> Result<String> {
        let id = thread(store)?;
        store.conn.execute(
            &format!(
                "UPDATE threads SET body=json_set(body,'$.placement','retired','$.{field}',json(?2)) WHERE id=?1"
            ),
            [&id, &value.to_string()],
        )?;
        Ok(id)
    };
    let published = retired_with(
        &mut store,
        "publication",
        json!({"name":"helper","description":"Helps"}),
    )?;
    refused(&mut store, &published, "publication");
    // A share an older build made, which no reader can reach now that the
    // relay is gone, does not hold the thread back.
    let shared = retired_with(
        &mut store,
        "share",
        json!({"audience":["ben@example.com"],"since":"2026-11-12T00:00:00Z"}),
    )?;
    assert!(store.delete_thread(&shared)?.deleted);
    Ok(())
}

#[test]
fn only_the_user_deletes_and_a_linked_owner_must_say_it_can() {
    let action = crate::action::Action::DeleteThread { id: "t".to_owned() };
    assert!(crate::action::permitted(&Actor::User, &action));
    assert!(crate::action::permitted(
        &Actor::Peer("hub".into()),
        &action
    ));
    assert!(!crate::action::permitted(
        &Actor::Agent("t".into()),
        &action
    ));
    assert!(!crate::action::permitted(&Actor::RemoteControl, &action));
    for authority in [
        crate::delegation::Authority::ActsForUser,
        crate::delegation::Authority::Parent,
    ] {
        assert!(!crate::action::on_behalf_permits(authority, &action));
    }
    assert_eq!(
        Request::Act { action }.requires(),
        Some(crate::link::DELETE_THREAD)
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::DELETE_THREAD));
}

#[tokio::test]
async fn delete_thread_marks_the_row_and_the_purge_follows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = thread(&mut store)?;
        store.journal(&id, "note", "Note", json!({}))?;
        store.patch(json!({"id":id,"placement":"retired"}))?;
        id
    };
    let answer = crate::action::dispatch(
        &core,
        Actor::User,
        crate::action::Action::DeleteThread { id: id.clone() },
    )
    .await?;
    assert_eq!(answer["deleted"], true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let purged: bool = core.state.store.lock().conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM purged_threads WHERE thread_id=?1)",
            [&id],
            |row| row.get(0),
        )?;
        if purged {
            break;
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "the purge never finished"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let store = core.state.store.lock();
    let journal: i64 = store.conn.query_row(
        "SELECT count(*) FROM journal WHERE thread_id=?1",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(journal, 0);
    assert!(store.thread(&id)?.deleted);
    let activity = store.activity("2000-01-01T00:00:00Z", "2100-01-01T00:00:00Z")?;
    assert!(!listed(&activity, &id), "nor after the purge");
    assert!(
        store.startup_snapshot()?.to_string().contains(&id),
        "the replication snapshot keeps the deleted row"
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn a_plan_handed_to_a_deleted_thread_leaves_its_old_owners_records_at_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = thread(&mut store)?;
    let plan = store.create_plan(
        &owner,
        json!({"name":"Plan","overview":"Two steps","plan":"Do both"}),
    )?;
    let handed = store.delegate_plan(
        &owner,
        serde_json::from_value(
            json!({"plan":plan["id"],"revision":plan["revision"],"prompt":"Build it"}),
        )?,
    )?;
    let worker = handed["thread"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let delegated = |store: &Store| -> Result<usize> {
        let records =
            store.read_thread(&owner, serde_json::from_value(json!({"view":"records"}))?)?;
        Ok(records["delegatedPlans"].as_array().map_or(0, Vec::len))
    };
    assert_eq!(delegated(&store)?, 1);
    store.patch(json!({"id":worker,"placement":"retired"}))?;
    store.delete_thread(&worker)?;
    assert_eq!(delegated(&store)?, 0, "hidden before the purge runs");
    Ok(())
}

/// A link to `name` that never connects, so it never says hello.
fn unlinked(name: &str) -> Arc<crate::link::Link> {
    crate::link::Link::new(
        name.into(),
        crate::link::Transport::Command {
            argv: vec!["false".into()],
        },
        crate::link::Side {
            host: String::new(),
            name: String::new(),
            capabilities: Vec::new(),
            events: Arc::new(Silent),
            platform: Arc::new(NoopPlatform),
            handler: None,
            broadcast: None,
        },
    )
}

/// A linked host that answered a hello listing `capabilities`.
struct Hello(Vec<&'static str>);

impl crate::peers::Session for Hello {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move { anyhow::bail!("{} is not served here", request.name()) })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": self.0}})
    }
}

#[tokio::test]
async fn delete_waits_until_every_linked_host_runs_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = thread(&mut store)?;
        store.patch(json!({"id":id,"placement":"retired"}))?;
        id
    };
    let delete = || {
        crate::action::dispatch(
            &core,
            Actor::User,
            crate::action::Action::DeleteThread { id: id.clone() },
        )
    };
    core.state.peers.register(Arc::new(Peer::new(
        "old-host-id".into(),
        "old-mac".into(),
        Arc::new(Hello(vec![crate::session::HOSTS_CAPABILITY])),
    )))?;
    let refused = delete().await;
    assert!(
        refused
            .as_ref()
            .is_err_and(|error| error.to_string().contains("old-mac")),
        "{refused:?}"
    );
    assert!(
        !core.state.store.lock().deleted(&id)?,
        "nothing was written"
    );

    core.state.peers.hang_up("old-mac");
    core.state.peers.register(Arc::new(Peer::new(
        "new-host-id".into(),
        "new-mac".into(),
        Arc::new(Hello(vec![
            crate::session::HOSTS_CAPABILITY,
            crate::link::DELETE_THREAD,
        ])),
    )))?;
    assert!(crate::peers::lacking(&core, crate::link::DELETE_THREAD).is_empty());
    delete().await?;
    assert!(core.state.store.lock().deleted(&id)?);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn an_automatic_close_waits_until_every_linked_host_runs_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = thread(&mut store)?;
        store.patch(json!({"id":id,"untitled":true}))?;
        id
    };
    let close = |if_untitled| {
        crate::action::dispatch(
            &core,
            Actor::User,
            crate::action::Action::CloseThread {
                id: id.clone(),
                if_untitled,
            },
        )
    };
    core.state.peers.register(Arc::new(Peer::new(
        "old-host-id".into(),
        "old-mac".into(),
        Arc::new(Hello(vec![crate::session::HOSTS_CAPABILITY])),
    )))?;
    assert_eq!(
        close(true).await?,
        json!({"kept": true}),
        "a window on the older host could not offer back its unsaved editor text"
    );
    assert!(core.state.store.lock().find_thread(&id)?.is_some());

    core.state.peers.hang_up("old-mac");
    core.state.peers.register(Arc::new(Peer::new(
        "new-host-id".into(),
        "new-mac".into(),
        Arc::new(Hello(vec![
            crate::session::HOSTS_CAPABILITY,
            crate::link::CLOSE_IF_UNTITLED,
        ])),
    )))?;
    // A configured host this daemon dials but that has not said hello yet,
    // as after a restart while it is offline, may run anything.
    core.state
        .peers
        .add_dialing("quiet-vm", unlinked("quiet-vm"));
    assert_eq!(close(true).await?, json!({"kept": true}));
    assert!(core.state.store.lock().find_thread(&id)?.is_some());

    core.state.peers.hang_up("quiet-vm");

    // A host seen linked in the last month counts while it is away, until
    // it is linked again on a build that runs it.
    assert_eq!(crate::link::tail::views(&core).await?["discards"], true);
    core.state.store.lock().remember_peer(
        "away-host-id",
        "away-mac",
        &[crate::session::HOSTS_CAPABILITY.to_owned()],
    )?;
    assert_eq!(close(true).await?, json!({"kept": true}));
    assert_eq!(
        crate::link::tail::views(&core).await?["discards"],
        false,
        "windows skip a close the owner would keep"
    );
    core.state.peers.register(Arc::new(Peer::new(
        "away-host-id".into(),
        "away-mac".into(),
        Arc::new(Hello(vec![
            crate::session::HOSTS_CAPABILITY,
            crate::link::CLOSE_IF_UNTITLED,
        ])),
    )))?;
    assert_eq!(close(true).await?, Value::Null);
    assert!(core.state.store.lock().find_thread(&id)?.is_none());
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn older_hosts_counts_hosts_from_before_records_and_while_they_are_away() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let older = || crate::peers::older_hosts(&core, crate::link::CLOSE_IF_UNTITLED);
    let capable = |host: &str, name: &str| {
        Arc::new(Peer::new(
            host.into(),
            name.into(),
            Arc::new(Hello(vec![
                crate::session::HOSTS_CAPABILITY,
                crate::link::CLOSE_IF_UNTITLED,
            ])),
        ))
    };
    // A store from before records were kept holds copies of one host's
    // threads, and a log position of another that owns none.
    {
        let mut store = core.state.store.lock();
        let copy = thread(&mut store)?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.host','copied-host-id') WHERE id=?1",
            [&copy],
        )?;
        store.conn.execute(
            "INSERT INTO peer_cursors(host,generation,seq) VALUES('cursor-host-id','g',3)",
            [],
        )?;
        store.seed_remembered_peers()?;
    }
    assert_eq!(
        older()?,
        vec!["copied-host-id".to_owned(), "cursor-host-id".to_owned()]
    );

    // Both link on a build that runs it: neither counts while linked.
    core.state.peers.register(capable("copied-host-id", "vm"))?;
    core.state
        .peers
        .register(capable("cursor-host-id", "phone-hub"))?;
    crate::peers::remember_linked(&core)?;
    assert!(older()?.is_empty());

    // One goes away. It may roll back while away, so it counts again, by
    // the name it linked with, until it is linked again or a month passes.
    core.state.peers.hang_up("vm");
    assert_eq!(older()?, vec!["vm".to_owned()]);
    core.state.store.lock().conn.execute(
        "UPDATE peers SET body=json_set(body,'$.seen',strftime('%Y-%m-%dT%H:%M:%fZ','now','-31 days')) WHERE host_id='copied-host-id'",
        [],
    )?;
    assert!(older()?.is_empty());

    // An older host linked for longer than a month still counts once it goes
    // away: it was seen while it was linked.
    core.state.store.lock().remember_peer(
        "long-host-id",
        "laptop",
        &[crate::session::HOSTS_CAPABILITY.to_owned()],
    )?;
    core.state.store.lock().conn.execute(
        "UPDATE peers SET body=json_set(body,'$.seen',strftime('%Y-%m-%dT%H:%M:%fZ','now','-31 days')) WHERE host_id='long-host-id'",
        [],
    )?;
    core.state.peers.register(Arc::new(Peer::new(
        "long-host-id".into(),
        "laptop".into(),
        Arc::new(Hello(vec![crate::session::HOSTS_CAPABILITY])),
    )))?;
    crate::peers::remember_linked(&core)?;
    core.state.peers.hang_up("laptop");
    assert_eq!(older()?, vec!["laptop".to_owned()]);
    core.state.agent.shutdown();
    Ok(())
}

/// A window learns which tables make a thread used from its daemon, in each
/// snapshot it reads, at bootstrap and as it resyncs: exactly
/// `store::CLOSABLE_TABLES`. A peer derives no views, and is sent none.
#[tokio::test(flavor = "multi_thread")]
async fn a_windows_snapshot_names_the_tables_that_make_a_thread_used() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let window = crate::session::handle(&core, Actor::User, Request::Snapshot).await?;
    assert_eq!(
        window["closableTables"],
        json!(crate::store::CLOSABLE_TABLES)
    );
    let peer = crate::session::handle(&core, Actor::Peer("peer".into()), Request::Snapshot).await?;
    assert!(peer.get("closableTables").is_none(), "{peer}");
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn clients_see_a_deleted_thread_as_gone_and_daemons_keep_the_tombstone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (kept, gone, before, deleted) = {
        let mut store = core.state.store.lock();
        let kept = thread(&mut store)?;
        let gone = thread(&mut store)?;
        store.patch(json!({"id":gone,"placement":"retired"}))?;
        let before = crate::log::head(&store.conn)?;
        let deleted = store.delete_thread(&gone)?;
        (kept, gone, before, deleted)
    };
    let removal = json!({"kind":"threadDeleted","threadId":gone,"deleted":true});

    let announced = json!({"kind":"thread","threadId":gone,"thread":deleted});
    assert_eq!(crate::client_view::event(&announced), removal);
    let live =
        json!({"kind":"thread","threadId":kept,"thread":core.state.store.lock().thread(&kept)?});
    assert_eq!(crate::client_view::event(&live), live);

    let frame = json!({"event":"river-pilot-event","payload":announced,"from":"peer"}).to_string();
    let shown: Value = serde_json::from_str(
        &crate::client_view::line(&frame).expect("a deleted thread's frame is rewritten"),
    )?;
    assert_eq!(shown["payload"], removal);
    assert_eq!(shown["from"], "peer");
    assert_eq!(
        crate::client_view::line(&json!({"event":"river-pilot-event","payload":live}).to_string()),
        None
    );

    let listed = |snapshot: &Value, id: &str| {
        snapshot["threads"]
            .as_array()
            .is_some_and(|threads| threads.iter().any(|thread| thread["id"] == id))
    };
    let listed_deleted = |snapshot: &Value, id: &str| {
        snapshot["deletedThreads"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|entry| entry == id))
    };
    for (actor, tombstone) in [(Actor::User, false), (Actor::Peer("peer".into()), true)] {
        let snapshot = crate::session::handle(&core, actor.clone(), Request::Snapshot).await?;
        assert!(listed(&snapshot, &kept), "{actor:?}");
        assert_eq!(listed(&snapshot, &gone), tombstone, "{actor:?}");
        assert_eq!(listed_deleted(&snapshot, &gone), !tombstone, "{actor:?}");
        assert!(!listed_deleted(&snapshot, &kept), "{actor:?}");
    }
    let phone = crate::remote_control::snapshot(&core.state.store.lock())?;
    assert!(listed(&phone, &kept) && !listed(&phone, &gone), "{phone}");
    assert!(phone.get("deletedThreads").is_none(), "{phone}");

    let thread_row = |batch: &crate::log::Batch, id: &str| {
        batch
            .entries
            .iter()
            .find(|entry| entry.tbl == "threads" && entry.key == id)
            .map(|entry| entry.row.is_some())
    };
    let booted: crate::log::Batch =
        serde_json::from_value(crate::session::handle(&core, Actor::User, Request::Rows).await?)?;
    assert_eq!(thread_row(&booted, &kept), Some(true));
    assert_eq!(
        thread_row(&booted, &gone),
        Some(false),
        "a removal, never the body"
    );
    let mut tail = crate::log::tail_batch(
        &core.state.store.lock().conn,
        before,
        crate::log::Scope::Owned,
        crate::log::Limits {
            rows: 512,
            bytes: 1 << 20,
        },
    )?;
    assert_eq!(
        thread_row(&tail, &gone),
        Some(true),
        "the log keeps the tombstone"
    );
    crate::client_view::rows(&mut tail)?;
    assert_eq!(thread_row(&tail, &gone), Some(false));
    assert!(
        tail.entries
            .iter()
            .filter(|entry| entry.thread.as_deref() == Some(gone.as_str()))
            .all(|entry| entry.row.is_none()),
        "no row of the deleted thread goes to a client"
    );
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
async fn a_stale_announcement_after_the_delete_announces_the_tombstone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let recorded = Arc::new(Recorded::default());
    let state = State::new(
        Install {
            root: root.path().to_path_buf(),
            resource_dir: root.path().to_path_buf(),
            system_config_dir: root.path().to_path_buf(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?;
    let core = Core::new(Arc::new(state), recorded.clone(), Arc::new(NoopPlatform));
    let stale = {
        let mut store = core.state.store.lock();
        let id = thread(&mut store)?;
        store.patch(json!({"id":id,"placement":"retired"}))?;
        let stale = store.thread(&id)?;
        store.delete_thread(&id)?;
        stale
    };
    recorded.0.lock().clear();
    crate::warps::emit_threads(&core, std::slice::from_ref(&stale))?;
    crate::fork::announce(&core, &stale)?;
    let events = recorded.0.lock().clone();
    assert_eq!(events.len(), 2, "{events:?}");
    for event in &events {
        assert_eq!(event["thread"]["deleted"], true, "{events:?}");
        assert_eq!(
            crate::client_view::event(event),
            json!({"kind":"threadDeleted","threadId":stale.id,"deleted":true}),
            "a phone hears the delete again, never the stale row"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_senders_pending_peer_events_are_found_without_reading_consumed_ones() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (sender, recipient) = {
        let mut store = core.state.store.lock();
        let [sender, recipient] = [Uuid::new_v4().to_string(), Uuid::new_v4().to_string()];
        for id in [&sender, &recipient] {
            store.create(id, "Task", workspace("/tmp"))?;
        }
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
            INSERT INTO peer_inbox(recipient,body,consumed) SELECT ?1,json_object('id','bulk-'||x,'kind','watch','from',?2,'text',?3),1 FROM n",
            rusqlite::params![recipient, sender, "x".repeat(512)],
        )?;
        (sender, recipient)
    };
    let steps = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = steps.clone();
    core.state.store.lock().conn.progress_handler(
        100,
        Some(move || {
            counted.fetch_add(100, std::sync::atomic::Ordering::Relaxed);
            false
        }),
    )?;
    let woken = core.state.agent.wake_recipients(&core, &sender);
    let deleted = core.state.store.lock().delete_empty_thread(&sender);
    core.state
        .store
        .lock()
        .conn
        .progress_handler(0, None::<fn() -> bool>)?;
    woken?;
    assert_eq!(
        deleted?,
        Some(Vec::new()),
        "the sender is deleted, and no recipient had its digest pending"
    );
    assert!(core.state.store.lock().find_thread(&recipient)?.is_some());
    let steps = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        steps < 5_000,
        "waking and deleting the sender ran {steps} VM steps over its 20,000 consumed peer events"
    );
    core.state.agent.shutdown();
    Ok(())
}
