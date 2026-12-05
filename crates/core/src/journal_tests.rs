use std::panic::{AssertUnwindSafe, catch_unwind};

use anyhow::{Result, bail};
use rusqlite::params;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    delegation::Caller,
    journal::JournalActor,
    model::{Delegation, Placement, Role, Workspace},
    store::{Store, rows},
};

fn create(store: &mut Store) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Task",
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
    Ok(id)
}

fn journal(store: &Store, id: &str) -> Result<Vec<Value>> {
    rows(
        &store.conn,
        "SELECT data FROM journal WHERE thread_id=?1 ORDER BY id",
        [id],
    )
}

fn last_actor(store: &Store, id: &str) -> Result<Value> {
    Ok(rows(
        &store.conn,
        "SELECT json_array(json_extract(data,'$.actorKind'),json_extract(data,'$.actorThread')) FROM journal WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
        [id],
    )?.pop().unwrap())
}

fn request(store: &mut Store, id: &str, caller: Caller) -> Result<()> {
    let (message, _) =
        store.enqueue_request(id, "Work".into(), Vec::new(), Vec::new(), caller, None)?;
    store.claim_queued(id, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Work"}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(())
}

fn finish_reply(store: &mut Store, id: &str) -> Result<()> {
    let item = Uuid::new_v4().to_string();
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":item,"threadId":id,"kind":"assistant","state":"complete","text":"Complete"}}))?;
    store.event(
        &json!({"kind":"reply","threadId":id,"inputId":store.thread(id)?.request_id,"itemId":item}),
    )?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(())
}

#[test]
fn scoped_actors_restore_after_nested_errors_and_panics() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    assert_eq!(last_actor(&store, &id)?, json!(["unknown", null]));
    store.with_journal_actor(JournalActor::Human, |store| {
        store.journal(&id, "settings", "Outer", json!({}))?;
        assert_eq!(last_actor(store, &id)?, json!(["human", null]));
        let failed: Result<()> =
            store.with_journal_actor(JournalActor::Thread(id.clone()), |store| {
                store.journal(&id, "settings", "Inner", json!({}))?;
                bail!("Fixture error")
            });
        assert!(failed.is_err());
        assert_eq!(last_actor(store, &id)?, json!(["thread", id]));
        store.journal(&id, "settings", "Restored", json!({}))?;
        assert_eq!(last_actor(store, &id)?, json!(["human", null]));
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _: Result<()> = store.with_journal_actor(JournalActor::System, |store| {
                store.journal(&id, "settings", "Panicking", json!({}))?;
                panic!("Fixture panic")
            });
        }));
        assert!(panic.is_err());
        store.journal(&id, "settings", "After panic", json!({}))?;
        assert_eq!(last_actor(store, &id)?, json!(["human", null]));
        Ok(())
    })?;
    store.journal(&id, "settings", "Unscoped", json!({}))?;
    assert_eq!(last_actor(&store, &id)?, json!(["unknown", null]));
    assert!(
        journal(&store, &id)?
            .iter()
            .all(|data| data.get("actorThread").is_some())
    );
    Ok(())
}

#[test]
fn explicit_row_actors_override_scoped_actors() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.with_journal_actor(JournalActor::Human, |store| {
        for (data, expected) in [
            (
                json!({"actorKind":"system","actorThread":null}),
                json!(["system", null]),
            ),
            (json!({"actorThread":id}), json!(["thread", id])),
            (json!({"actorThread":null}), json!(["unknown", null])),
            (json!({"actorKind":"unknown"}), json!(["unknown", null])),
        ] {
            store.journal(&id, "settings", "Explicit", data)?;
            assert_eq!(last_actor(store, &id)?, expected);
        }
        Ok(())
    })
}

#[test]
fn schema_reopen_removes_persistent_triggers_and_does_not_duplicate_events() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store)?;
    store.conn.execute_batch("CREATE TRIGGER main.journal_thread_placement AFTER UPDATE OF body ON threads WHEN json_extract(old.body,'$.placement') IS NOT json_extract(new.body,'$.placement') BEGIN INSERT INTO journal(thread_id,kind,text,data) VALUES(new.id,'settings','Legacy','{}'); END;")?;
    drop(store);
    let mut store = Store::open(root.path())?;
    crate::journal::schema(&store.conn)?;
    let before = journal(&store, &id)?.len();
    store.patch(json!({"id":id,"placement":"backlog"}))?;
    assert_eq!(journal(&store, &id)?.len(), before + 1);
    assert_eq!(last_actor(&store, &id)?, json!(["unknown", null]));
    assert_eq!(store.conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='trigger' AND name IN ('journal_thread_placement','journal_thread_warp')",
        [], |row| row.get::<_, i64>(0),
    )?, 0);
    Ok(())
}

#[test]
fn family_placement_and_warp_changes_keep_the_initiating_actor() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store)?;
    let child = create(&mut store)?;
    let actor = create(&mut store)?;
    let warp = store.create_warp("Family")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &parent)?;
    store.with_journal_actor(JournalActor::Human, |store| {
        store.patch(json!({"id":parent,"placement":"backlog"}))
    })?;
    for id in [&parent, &child] {
        assert_eq!(last_actor(&store, id)?, json!(["human", null]));
    }
    let other = store.create_warp("Other")?;
    store.with_journal_actor(JournalActor::Thread(actor.clone()), |store| {
        store.assign_warp(&parent, Some(&other.id))
    })?;
    for id in [&parent, &child] {
        assert_eq!(last_actor(&store, id)?, json!(["thread", actor]));
    }
    Ok(())
}

#[test]
fn delayed_retirement_captures_request_caller_before_completion() -> Result<()> {
    for requested_by_thread in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let caller = create(&mut store)?;
        let worker = create(&mut store)?;
        request(
            &mut store,
            &worker,
            if requested_by_thread {
                Caller::Thread {
                    thread: caller.clone(),
                }
            } else {
                Caller::User
            },
        )?;
        assert!(store.retire_after_reply(&worker)?.retire_on_idle);
        finish_reply(&mut store, &worker)?;
        assert_eq!(store.thread(&worker)?.placement, Placement::Retired);
        assert_eq!(
            last_actor(&store, &worker)?,
            json!([
                "thread",
                if requested_by_thread {
                    &caller
                } else {
                    &worker
                }
            ])
        );
        assert_eq!(
            store.retirement_journal_actor(&worker)?,
            JournalActor::Unknown
        );
    }
    Ok(())
}

#[test]
fn peer_only_retirement_does_not_credit_a_completed_request_caller() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = create(&mut store)?;
    let worker = create(&mut store)?;
    request(
        &mut store,
        &worker,
        Caller::Thread {
            thread: caller.clone(),
        },
    )?;
    finish_reply(&mut store, &worker)?;
    assert_eq!(
        store.current_caller(&worker)?,
        Some(Caller::Thread {
            thread: caller.clone()
        })
    );
    store.post_peer(
        &worker,
        &caller,
        None,
        crate::delegation::PeerKind::Message,
        "Update",
    )?;
    let thread = crate::agent::prepare_peer_wake(&store, &worker)?.unwrap();
    assert!(thread.peer_only);
    store.take_peers(&worker, None)?;
    assert!(store.retire_after_reply(&worker)?.retire_on_idle);
    finish_reply(&mut store, &worker)?;
    assert_eq!(store.thread(&worker)?.placement, Placement::Retired);
    assert_eq!(last_actor(&store, &worker)?, json!(["thread", worker]));
    Ok(())
}

#[test]
fn canceled_retirement_does_not_leak_into_later_retirement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = create(&mut store)?;
    let worker = create(&mut store)?;
    request(
        &mut store,
        &worker,
        Caller::Thread {
            thread: caller.clone(),
        },
    )?;
    store.retire_after_reply(&worker)?;
    assert_eq!(
        store.retirement_journal_actor(&worker)?,
        JournalActor::Thread(caller)
    );
    store.enqueue_request(
        &worker,
        "New work".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        None,
    )?;
    assert!(!store.thread(&worker)?.retire_on_idle);
    assert_eq!(
        store.retirement_journal_actor(&worker)?,
        JournalActor::Unknown
    );
    finish_reply(&mut store, &worker)?;
    assert_eq!(store.thread(&worker)?.placement, Placement::Active);
    Ok(())
}

#[test]
fn reviewer_retirement_is_system_and_acceptance_records_the_accepting_actor() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store)?;
    let reviewer = create(&mut store)?;
    let mut thread = store.thread(&reviewer)?;
    thread.role = Some(Role::Reviewer {
        author: parent.clone(),
    });
    store.save_thread(&thread)?;
    request(
        &mut store,
        &reviewer,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    finish_reply(&mut store, &reviewer)?;
    assert_eq!(store.thread(&reviewer)?.placement, Placement::Retired);
    assert_eq!(last_actor(&store, &reviewer)?, json!(["system", null]));
    let warp = store.create_warp("Delegation")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    for human in [false, true] {
        let child = create(&mut store)?;
        store.assign_warp(&child, Some(&warp.id))?;
        store.delegate(&child, &parent)?;
        let mut thread = store.thread(&child)?;
        thread.delegation = Some(Delegation::ResultReady);
        store.save_thread(&thread)?;
        store.finish_delegation(&child, (!human).then_some(parent.as_str()))?;
        assert_eq!(
            last_actor(&store, &child)?,
            if human {
                json!(["human", null])
            } else {
                json!(["thread", parent])
            }
        );
    }
    Ok(())
}

#[test]
fn imported_history_keeps_provenance_and_missing_actors_stay_unknown() -> Result<()> {
    let source = tempfile::tempdir()?;
    let destination = tempfile::tempdir()?;
    let mut store = Store::open(source.path())?;
    let id = create(&mut store)?;
    store.conn.execute("UPDATE journal SET data=json_remove(data,'$.actorKind','$.actorThread') WHERE thread_id=?1", [&id])?;
    store.with_journal_actor(JournalActor::Thread(id.clone()), |store| {
        store.journal(&id, "settings", "Authored", json!({"value":42}))
    })?;
    store.archive_thread(&id)?;
    let mut restored = Store::open(destination.path())?;
    restored.with_journal_actor(JournalActor::Human, |restored| {
        restored.restore_archive(&store.archive_dir(&id))
    })?;
    let entries = journal(&restored, &id)?;
    assert_eq!(entries[0]["actorKind"], "unknown");
    assert!(entries[0]["actorThread"].is_null());
    assert_eq!(entries[1]["actorKind"], "thread");
    assert_eq!(entries[1]["actorThread"], id);
    assert_eq!(entries[1]["value"], 42);
    Ok(())
}

#[test]
fn pr_attachment_credits_attacher_but_merge_observation_is_system() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store)?;
    let child = create(&mut store)?;
    let warp = store.create_warp("PR")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &parent)?;
    store.with_journal_actor(JournalActor::Human, |store| {
        store.save_pr(&child, json!({"id":"https://github.com/acme/repo/pull/1","url":"https://github.com/acme/repo/pull/1","title":"Change","number":1,"state":"MERGED","mergedAt":"2026-01-01T00:00:00Z"}))
    })?;
    let entries = rows(
        &store.conn,
        "SELECT json_object('kind',kind,'data',json(data)) FROM journal WHERE thread_id=?1 AND kind IN ('pr','merged') ORDER BY id",
        params![parent],
    )?;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["data"]["actorThread"], child);
    assert_eq!(entries[1]["data"]["actorKind"], "system");
    assert!(entries[1]["data"]["actorThread"].is_null());
    Ok(())
}
