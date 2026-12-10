use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    model::{Placement, Thread, Workspace},
    replica::CatchUp,
    store::{Store, rows},
};

const PEER: &str = "peer-host";
const T1: &str = "11111111-1111-4111-8111-111111111111";
const T2: &str = "22222222-2222-4222-8222-222222222222";
const OLD: &str = "33333333-3333-4333-8333-333333333333";
const THEIRS: &str = "44444444-4444-4444-8444-444444444444";
const OWN: &str = "55555555-5555-4555-8555-555555555555";

fn workspace() -> Workspace {
    Workspace {
        cwd: "/tmp/replica".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn store() -> Result<(tempfile::TempDir, Store)> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    Ok((root, store))
}

fn peer_thread(store: &Store, id: &str) -> Thread {
    let mut thread = store
        .new_thread(id, "Remote", &workspace())
        .expect("a thread");
    thread.host = PEER.into();
    thread
}

fn item(id: &str, seq: i64, state: &str) -> serde_json::Value {
    json!({"id": id, "threadId": T1, "kind": "assistant", "text": id, "state": state, "seq": seq})
}

#[test]
fn a_peer_thread_is_a_replica_and_an_owned_thread_is_not() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    let replica = store.thread(T1)?;
    assert!(!store.owns(&replica));
    assert_eq!(store.replicas_of(PEER)?.len(), 1);

    let own = store.create(OWN, "Mine", workspace())?;
    assert!(store.owns(&own));
    assert!(store.replica_put_thread(&own).is_err());
    assert!(store.replica_delete_thread(OWN).is_err());
    Ok(())
}

#[test]
fn a_replica_takes_the_owners_document_and_keeps_its_own_draft() -> Result<()> {
    let (_root, mut store) = store()?;
    let mut first = peer_thread(&store, T1);
    first.document = "/Users/ada/code/old-checkout".into();
    store.replica_put_thread(&first)?;
    store.patch(json!({"id": T1, "draft": "unsent here"}))?;
    let mut update = first.clone();
    update.document = "artifact:plan-a".into();
    update.draft = "the owner's draft".into();
    store.replica_put_thread(&update)?;
    let replica = store.thread(T1)?;
    assert_eq!(replica.document, "artifact:plan-a");
    assert_eq!(replica.draft, "unsent here");
    Ok(())
}

#[test]
fn replica_items_keep_the_owners_seq_and_catch_up_names_unfinished_ones() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    store.replica_put_items(
        T1,
        &[item("a", 10, "complete"), item("b", 12, "running")],
        false,
    )?;
    assert!(
        store.replica_catch_up(T1)?.full(),
        "rows never completed from the owner are no cursor"
    );
    store.replica_mark_complete(T1)?;
    assert_eq!(
        store.replica_catch_up(T1)?,
        CatchUp {
            after_seq: 12,
            refresh: vec!["b".into()],
            gone_after: None,
            confirm: Vec::new(),
        }
    );
    store.replica_put_items(T1, &[item("b", 12, "complete")], false)?;
    assert_eq!(
        store.replica_catch_up(T1)?.refresh,
        vec!["b".to_owned()],
        "the newest assistant item not yet marked as the reply is refetched: its marker can land after it completed"
    );
    store.replica_mark_reply(T1, "b")?;
    assert_eq!(store.replica_catch_up(T1)?.refresh, Vec::<String>::new());
    store.replica_put_items(T1, &[item("d", 14, "running")], false)?;
    store.replica_put_items(T1, &[item("c", 13, "complete")], true)?;
    let ids: Vec<Value> = rows(
        &store.conn,
        "SELECT json_quote(id) FROM items WHERE thread_id=?1 ORDER BY seq",
        [T1],
    )?;
    assert_eq!(
        ids,
        vec![json!("c"), json!("d")],
        "a catch-up from the start replaces the rows up to its newest seq; a row that arrived live past it stays"
    );

    store.replica_put_items(T1, &[], true)?;
    let count: i64 = store.conn.query_row(
        "SELECT count(*) FROM items WHERE thread_id=?1",
        [T1],
        |row| row.get(0),
    )?;
    assert_eq!(count, 2, "an answer with no items replaces nothing");
    store.replica_delete_items(T1, &["d"])?;
    let count: i64 = store.conn.query_row(
        "SELECT count(*) FROM items WHERE thread_id=?1",
        [T1],
        |row| row.get(0),
    )?;
    assert_eq!(count, 1, "a discarded item is gone from the replica");
    store.replica_put_items(T1, &[item("d", 14, "running")], false)?;

    let since = store.items_since(T1, 10, &["c".into()], None, &[], false)?;
    let ids: Vec<&str> = since["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["c", "d"]);
    assert_eq!(since["ids"], json!(["c", "d"]));
    assert!(since["upTo"].is_i64());

    store.replica_put_items(T1, &[item("e", 15, "running")], false)?;
    assert_eq!(
        store.replica_retain_items(T1, &["d"], 14)?,
        vec!["c".to_owned()]
    );
    let ids: Vec<Value> = rows(
        &store.conn,
        "SELECT json_quote(id) FROM items WHERE thread_id=?1 ORDER BY seq",
        [T1],
    )?;
    assert_eq!(ids, vec![json!("d"), json!("e")]);

    store.replica_mark_reply(T1, "d")?;
    let marked: String = store.conn.query_row(
        "SELECT json_extract(body,'$.display') FROM items WHERE thread_id=?1 AND id='d'",
        [T1],
        |row| row.get(0),
    )?;
    assert_eq!(marked, "reply");
    Ok(())
}

#[test]
fn retain_drops_replicas_the_owner_no_longer_lists() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    store.replica_put_thread(&peer_thread(&store, T2))?;
    store.replica_put_items(T2, &[item("x", 1, "complete")], false)?;
    assert_eq!(
        store.replica_retain(PEER, &[T1.into()])?,
        vec![T2.to_owned()]
    );
    assert!(store.thread(T2).is_err());
    assert!(store.thread(T1).is_ok());
    Ok(())
}

#[test]
fn a_snapshot_writes_the_peers_threads_and_lists_what_to_catch_up() -> Result<()> {
    let (_root, mut store) = store()?;
    let mut retired = peer_thread(&store, OLD);
    retired.placement = Placement::Retired;
    let mut foreign = peer_thread(&store, THEIRS);
    foreign.host = "someone-else".into();
    let snapshot = json!({"threads": [peer_thread(&store, T1), retired, foreign], "warps": []});
    let crate::replica::Applied {
        catch_up,
        dropped,
        unwarped,
        ..
    } = crate::replica::apply_snapshot_to(&mut store, PEER, &snapshot)?;
    assert!(dropped.is_empty());
    assert!(unwarped.is_none());
    assert_eq!(catch_up.len(), 1);
    assert_eq!(catch_up[0].0, T1);
    assert!(store.thread(OLD).is_ok());
    assert!(store.thread(THEIRS).is_err());
    Ok(())
}

/// A snapshot since a cursor counts the rows an event wrote since the last
/// snapshot, and how many of them the owner's copy changed.
#[test]
fn a_snapshot_since_a_cursor_counts_the_rows_it_confirms_and_changes() -> Result<()> {
    let (_root, mut store) = store()?;
    let (first, second) = (peer_thread(&store, T1), peer_thread(&store, T2));
    let whole = json!({"threads": [first, second], "warps": []});
    let applied = crate::replica::apply_snapshot_to(&mut store, PEER, &whole)?;
    assert_eq!(applied.confirmed, None, "a whole snapshot confirms no row");

    let mut stale = first.clone();
    stale.title = "an older event's title".into();
    store.replica_put_thread(&stale)?;
    let mut current = second.clone();
    current.title = "the newest event's title".into();
    store.replica_put_thread(&current)?;

    let mut owners = first.clone();
    owners.title = "the owner's title".into();
    let since = json!({"partial": true, "threads": [owners, current], "warps": []});
    let applied = crate::replica::apply_snapshot_to(&mut store, PEER, &since)?;
    assert_eq!(
        applied.confirmed,
        Some((2, 1)),
        "both rows were an event's; the owner's copy changed one"
    );
    let again = crate::replica::apply_snapshot_to(&mut store, PEER, &since)?;
    assert_eq!(
        again.confirmed,
        Some((0, 0)),
        "a confirmed row is not counted again"
    );
    Ok(())
}

/// Marks a replica complete as a build from before `replica_mark_complete`
/// refused copying forks did.
fn stored_complete_by_an_older_build(store: &Store, id: &str) -> Result<()> {
    store.conn.execute(
        "INSERT OR IGNORE INTO replica_complete(thread_id) VALUES(?1)",
        [id],
    )?;
    Ok(())
}

#[test]
fn a_fork_replica_read_while_copying_is_never_stored_complete() -> Result<()> {
    let (_root, mut store) = store()?;
    let mut fork = peer_thread(&store, OLD);
    fork.forked_from = Some(crate::model::ForkSource {
        thread_id: T1.into(),
        event_seq: 9,
    });
    fork.setup = Some(crate::model::Setup {
        state: crate::model::SetupState::Preparing,
        detail: "Copying history".into(),
        reason: None,
    });
    store.replica_put_thread(&fork)?;
    store.replica_put_items(
        OLD,
        &[
            item("copied-a", 1, "complete"),
            item("live", 10, "complete"),
        ],
        false,
    )?;
    store.replica_mark_complete(OLD)?;
    assert!(
        store.replica_catch_up(OLD)?.full(),
        "a hub rolled back to a build that never invalidates a copied fork still fetches it whole"
    );
    fork.setup = None;
    store.replica_put_thread(&fork)?;
    store.replica_mark_complete(OLD)?;
    assert!(
        store.replica_complete(OLD)?,
        "a copied fork is stored complete"
    );
    Ok(())
}

#[test]
fn a_snapshot_of_a_copied_fork_reads_history_below_a_live_items_cursor_again() -> Result<()> {
    let (_root, mut store) = store()?;
    let mut fork = peer_thread(&store, OLD);
    fork.forked_from = Some(crate::model::ForkSource {
        thread_id: T1.into(),
        event_seq: 9,
    });
    fork.setup = Some(crate::model::Setup {
        state: crate::model::SetupState::Preparing,
        detail: "Copying history".into(),
        reason: None,
    });
    store.replica_put_thread(&fork)?;
    store.replica_put_items(
        OLD,
        &[
            item("copied-a", 1, "complete"),
            item("live", 10, "complete"),
        ],
        false,
    )?;
    stored_complete_by_an_older_build(&store, OLD)?;
    assert_eq!(store.replica_catch_up(OLD)?.after_seq, 10);
    fork.setup = None;
    let snapshot = json!({"threads": [fork], "warps": []});
    let applied = crate::replica::apply_snapshot_to(&mut store, PEER, &snapshot)?;
    let (_, catch_up) = applied
        .catch_up
        .iter()
        .find(|(id, _)| id == OLD)
        .expect("the active fork is caught up");
    assert!(
        catch_up.full(),
        "the rows copied below the live item's cursor are fetched: {catch_up:?}"
    );
    Ok(())
}

#[test]
fn a_reconnect_reads_a_retired_fork_again_after_a_missed_copy_completion() -> Result<()> {
    let (_root, mut store) = store()?;
    let mut fork = peer_thread(&store, OLD);
    fork.forked_from = Some(crate::model::ForkSource {
        thread_id: T1.into(),
        event_seq: 9,
    });
    fork.setup = Some(crate::model::Setup {
        state: crate::model::SetupState::Preparing,
        detail: "Copying history".into(),
        reason: None,
    });
    store.replica_put_thread(&fork)?;
    stored_complete_by_an_older_build(&store, OLD)?;
    fork.setup = None;
    fork.placement = Placement::Retired;
    let snapshot = json!({"threads": [fork], "warps": []});
    let applied = crate::replica::apply_snapshot_to(&mut store, PEER, &snapshot)?;
    assert!(
        applied.catch_up.is_empty(),
        "a retired thread waits for its first reader"
    );
    assert!(
        !store.replica_complete(OLD)?,
        "the copy read before the link dropped is read again"
    );
    Ok(())
}

#[test]
fn a_failed_snapshot_leaves_no_rows_and_no_replica_owners() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, OLD))?;
    let snapshot = json!({
        "threads": [peer_thread(&store, T1)],
        "warps": [],
        "queued": [{"threadId": T1, "prompt": "a queued message without an id"}],
    });
    assert!(crate::replica::apply_snapshot_to(&mut store, PEER, &snapshot).is_err());
    assert!(store.thread(T1).is_err());
    assert!(store.thread(OLD).is_ok());
    let owners = store.replicas.lock().clone();
    assert_eq!(owners.get(T1), None);
    assert_eq!(owners.get(OLD).map(String::as_str), Some(PEER));
    Ok(())
}

#[test]
fn a_snapshot_that_fills_the_disk_leaves_no_rows_and_no_replica_owners() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, OLD))?;
    let threads: Vec<Thread> = (0..2000)
        .map(|_| peer_thread(&store, &uuid::Uuid::new_v4().to_string()))
        .collect();
    let first = threads[0].id.clone();
    let snapshot = json!({"threads": threads, "warps": []});
    let pages: i64 = store
        .conn
        .query_row("PRAGMA page_count", [], |row| row.get(0))?;
    store
        .conn
        .execute_batch(&format!("PRAGMA max_page_count={}", pages + 4))?;
    let Err(failed) = crate::replica::apply_snapshot_to(&mut store, PEER, &snapshot) else {
        panic!("the snapshot outgrows the page cap");
    };
    assert!(format!("{failed:#}").contains("full"), "{failed:#}");
    store
        .conn
        .execute_batch(&format!("PRAGMA max_page_count={}", i32::MAX))?;
    assert!(store.conn.is_autocommit());
    assert!(store.thread(&first).is_err());
    assert!(store.thread(OLD).is_ok());
    let owners = store.replicas.lock().clone();
    assert_eq!(owners.get(&first), None);
    assert_eq!(owners.get(OLD).map(String::as_str), Some(PEER));
    Ok(())
}

#[test]
fn an_external_write_is_seen_by_the_next_read() -> Result<()> {
    let (root, mut store) = store()?;
    let id = uuid::Uuid::new_v4().to_string();
    store.create(&id, "External", workspace())?;
    assert!(store.thread(&id)?.persistent.is_none());
    let other = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    other.busy_timeout(std::time::Duration::from_secs(5))?;
    other.execute(
        "UPDATE threads SET body=json_patch(body,'{\"persistent\":{\"tickSecs\":3600}}') WHERE id=?1",
        [&id],
    )?;
    assert!(
        store.thread(&id)?.persistent.is_some(),
        "a patch from another connection is visible"
    );
    assert!(
        store
            .threads()?
            .iter()
            .any(|thread| thread.persistent.is_some())
    );
    Ok(())
}

#[test]
fn a_watch_of_a_replica_is_queued_for_its_owner_and_the_owner_records_it() -> Result<()> {
    let (_root, mut hub) = store()?;
    hub.replica_put_thread(&peer_thread(&hub, T1))?;
    hub.create(OWN, "Mine", workspace())?;
    let watch = hub.subscribe(OWN, crate::delegation::WatchScope::Thread, Some(T1))?;
    assert!(hub.mirror_watch(&watch, true)?);
    let queued = hub.peer_outbox_pending(PEER)?;
    assert_eq!(queued.len(), 1);
    let body = &queued[0].1;
    assert_eq!(body["op"], "watch");
    assert_eq!(body["subscriber"], OWN);
    assert_eq!(body["target"], T1);

    let (_their_root, mut theirs) = store()?;
    let mut mine = theirs.new_thread(OWN, "Mine", &workspace())?;
    mine.host = "hub-host".into();
    theirs.replica_put_thread(&mine)?;
    theirs.mirrored_watch(body)?;
    let watchers = theirs.watchers(T1).unwrap_or_default();
    assert!(watchers.is_empty(), "the owner has no thread {T1} yet");
    theirs.create(T1, "Theirs", workspace())?;
    assert_eq!(theirs.watchers(T1)?, vec![OWN.to_owned()]);
    theirs.mirrored_watch(&json!({"op": "watch", "subscribe": false, "subscriber": OWN, "scope": "thread", "target": T1}))?;
    assert!(theirs.watchers(T1)?.is_empty());

    let everything = hub.subscribe(OWN, crate::delegation::WatchScope::All, None)?;
    assert!(hub.mirror_watch(&everything, true)?);
    assert_eq!(hub.peer_outbox_pending(PEER)?.len(), 2);
    Ok(())
}

#[test]
fn a_request_open_on_a_peer_keeps_its_caller_here_unresolved() -> Result<()> {
    let (_root, mut hub) = store()?;
    hub.replica_put_thread(&peer_thread(&hub, T1))?;
    hub.create(OWN, "Mine", workspace())?;
    assert!(!hub.unresolved_work(OWN)?);
    let open = json!([{"id": "r1", "callerId": OWN, "threadId": T1, "state": "active"}]);
    hub.replica_put_requests(PEER, open.as_array().unwrap())?;
    assert!(hub.unresolved_work(OWN)?);
    assert_eq!(hub.outstanding_requests()?.len(), 1);
    hub.replica_put_requests(PEER, &[])?;
    assert!(!hub.unresolved_work(OWN)?);
    let stale = json!([{"id": "r2", "callerId": OWN, "threadId": OWN, "state": "active"}]);
    hub.replica_put_requests(PEER, stale.as_array().unwrap())?;
    assert!(
        !hub.unresolved_work(OWN)?,
        "a request on a thread the peer does not own is not its to report"
    );
    Ok(())
}

#[test]
fn the_sidebar_order_this_hub_chose_survives_the_owners_events_snapshots_and_a_restart()
-> Result<()> {
    const LOCAL_A: &str = "a0000000-0000-4000-8000-000000000001";
    const LOCAL_B: &str = "a0000000-0000-4000-8000-000000000002";
    const VM_A: &str = "b0000000-0000-4000-8000-000000000001";
    const VM_B: &str = "b0000000-0000-4000-8000-000000000002";
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    store.create(LOCAL_A, "Local A", workspace())?;
    store.create(LOCAL_B, "Local B", workspace())?;
    let owners_copy = |store: &Store, id: &str, position: i64| {
        let mut thread = store.thread(id).unwrap_or_else(|_| peer_thread(store, id));
        thread.position = position;
        thread
    };
    let snapshot = |store: &Store| {
        json!({
            "threads": [owners_copy(store, VM_A, 0), owners_copy(store, VM_B, 1)],
            "warps": [],
        })
    };
    let fresh = snapshot(&store);
    crate::replica::apply_snapshot_to(&mut store, PEER, &fresh)?;
    let order = |store: &Store| -> Result<Vec<String>> {
        Ok(store
            .threads()?
            .into_iter()
            .filter(|thread| thread.placement == Placement::Active)
            .map(|thread| thread.title)
            .collect())
    };
    let first = store.threads()?.len();
    assert_eq!(first, 4);

    store.reorder(VM_B, 0, None)?;
    store.reorder(LOCAL_B, 1, None)?;
    store.reorder(VM_A, 2, None)?;
    let warp = store.create_warp("Mixed")?;
    store.assign_warp(LOCAL_A, Some(&warp.id))?;
    store.reorder_warp(&warp.id, Placement::Active, Some(VM_B))?;
    let chosen = order(&store)?;
    assert_eq!(chosen, ["Local A", "Remote", "Local B", "Remote"]);
    let ids = |store: &Store| -> Result<Vec<String>> {
        Ok(store
            .threads()?
            .into_iter()
            .map(|thread| thread.id)
            .collect())
    };
    let chosen_ids = ids(&store)?;

    let mut event = owners_copy(&store, VM_B, 1);
    event.title = "Remote".into();
    store.replica_put_thread(&event)?;
    assert_eq!(
        ids(&store)?,
        chosen_ids,
        "an owner's event keeps this hub's order"
    );
    let fresh = snapshot(&store);
    crate::replica::apply_snapshot_to(&mut store, PEER, &fresh)?;
    assert_eq!(
        ids(&store)?,
        chosen_ids,
        "a catch-up snapshot keeps this hub's order"
    );
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(ids(&store)?, chosen_ids, "a restart keeps this hub's order");
    Ok(())
}

#[test]
fn a_host_linked_later_learns_each_watch_and_every_host_sent_one_hears_its_end() -> Result<()> {
    let (_root, mut hub) = store()?;
    hub.create(OWN, "Mine", workspace())?;
    let all = hub.subscribe(OWN, crate::delegation::WatchScope::All, None)?;
    assert!(
        !hub.mirror_watch(&all, true)?,
        "no peer's threads are here yet"
    );
    assert!(
        hub.resend_watches(PEER)?,
        "a host that links later still learns the watch"
    );
    let sent = hub.peer_outbox_pending(PEER)?;
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (
            sent[0].1["scope"].as_str(),
            sent[0].1["subscribe"].as_bool()
        ),
        (Some("all"), Some(true))
    );
    hub.peer_outbox_delete(&sent[0].0)?;
    hub.unsubscribe(OWN, crate::delegation::WatchScope::All, Some(&all.target))?;
    assert!(
        hub.mirror_watch(&all, false)?,
        "the end reaches the host the watch went to, though none of its threads are here"
    );
    let ended = hub.peer_outbox_pending(PEER)?;
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].1["subscribe"], false);
    assert!(
        !hub.resend_watches(PEER)?,
        "an ended watch is not sent again"
    );
    Ok(())
}

#[test]
fn a_watch_an_older_daemon_ended_is_ended_on_every_host_it_went_to() -> Result<()> {
    let (_root, mut hub) = store()?;
    hub.create(OWN, "Mine", workspace())?;
    let all = hub.subscribe(OWN, crate::delegation::WatchScope::All, None)?;
    hub.resend_watches(PEER)?;
    for (id, _) in hub.peer_outbox_pending(PEER)? {
        hub.peer_outbox_delete(&id)?;
    }
    hub.conn.execute(
        "DELETE FROM watches WHERE subscriber=?1 AND scope='all'",
        [OWN],
    )?;
    assert!(
        hub.resend_watches(PEER)?,
        "a rollback ended the watch without telling this host"
    );
    let ended = hub.peer_outbox_pending(PEER)?;
    assert_eq!(ended.len(), 1);
    assert_eq!(
        (
            ended[0].1["target"].as_str(),
            ended[0].1["subscribe"].as_bool()
        ),
        (Some(all.target.as_str()), Some(false))
    );
    for (id, _) in ended {
        hub.peer_outbox_delete(&id)?;
    }
    assert!(!hub.resend_watches(PEER)?, "it is ended once");
    Ok(())
}

#[test]
fn a_warp_its_last_thread_here_left_is_no_tombstone() -> Result<()> {
    let (_root, mut store) = store()?;
    let own = store.create(OWN, "Mine", workspace())?;
    let shared = store.create_warp("Shared")?;
    store.assign_warp(&own.id, Some(&shared.id))?;
    store.assign_warp(&own.id, None)?;
    assert!(store.warp(&shared.id).is_err());
    assert!(store.dissolved_warps()?.is_empty());
    // A peer whose threads are still in it sends it back.
    store.replica_put_warps(std::slice::from_ref(&shared))?;
    assert_eq!(store.warps()?, vec![shared]);
    Ok(())
}

#[test]
fn a_snapshot_dissolves_the_warps_its_host_dissolved() -> Result<()> {
    let (_root, mut store) = store()?;
    let warp = store.create_warp("Gone")?;
    let own = store.create(OWN, "Mine", workspace())?;
    store.assign_warp(&own.id, Some(&warp.id))?;
    let snapshot = json!({"threads": [], "warps": [warp], "dissolvedWarps": [warp.id]});
    let applied = crate::replica::apply_snapshot_to(&mut store, PEER, &snapshot)?;
    assert_eq!(applied.unwarped.map(|threads| threads.len()), Some(1));
    assert!(store.warps()?.is_empty());
    assert_eq!(store.thread(OWN)?.warp, None);
    let again = crate::replica::apply_snapshot_to(&mut store, PEER, &snapshot)?;
    assert!(
        again.unwarped.is_none(),
        "a repeated snapshot changes nothing"
    );
    Ok(())
}

#[test]
fn a_warp_an_older_build_put_back_is_dissolved_again_on_open() -> Result<()> {
    let root = tempfile::tempdir()?;
    let warp = {
        let mut store = Store::open(root.path())?;
        let own = store.create(OWN, "Mine", workspace())?;
        let warp = store.create_warp("Research Scout")?;
        store.assign_warp(&own.id, Some(&warp.id))?;
        store.delete_warp(&warp.id)?;
        // What an older build does with a peer's copy and a stale event.
        store.conn.execute(
            "INSERT INTO warps VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            rusqlite::params![warp.id, serde_json::to_string(&warp)?],
        )?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.warp',?2) WHERE id=?1",
            rusqlite::params![OWN, warp.id],
        )?;
        warp
    };
    let mut store = Store::open(root.path())?;
    assert!(store.warp(&warp.id).is_err());
    assert_eq!(store.thread(OWN)?.warp, None);
    store.refuse_taken_warp_name("Research Scout")?;
    assert!(store.forget_dissolved_warps(&[warp.id])?.is_none());
    Ok(())
}

fn items_of(store: &Store, thread: &str) -> Result<Vec<(String, i64)>> {
    let mut statement = store
        .conn
        .prepare("SELECT id, seq FROM items WHERE thread_id=?1 ORDER BY seq")?;
    let rows = statement.query_map([thread], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[test]
fn a_burst_of_peer_events_is_written_in_one_commit() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = commits.clone();
    store.conn.commit_hook(Some(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        false
    }))?;
    // A streamed reply, one event per chunk, with a thread change in the middle.
    let mut events: Vec<Value> = (1..=200)
        .map(|seq| json!({"kind": "item", "threadId": T1, "item": item(&format!("i{seq}"), seq, "running")}))
        .collect();
    let mut renamed = store.thread(T1)?;
    renamed.title = "Renamed".into();
    events.insert(
        100,
        json!({"kind": "thread", "threadId": T1, "thread": renamed}),
    );

    let written = crate::replica::write_runtime_run(&mut store, PEER, &mut events);

    assert!(written.iter().all(Result::is_ok));
    assert_eq!(commits.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(store.conn.is_autocommit());
    assert_eq!(store.thread(T1)?.title, "Renamed");
    let items = items_of(&store, T1)?;
    assert_eq!(items.len(), 200);
    assert_eq!(items.first(), Some(&("i1".to_owned(), 1)));
    assert_eq!(items.last(), Some(&("i200".to_owned(), 200)));
    Ok(())
}

#[test]
fn a_peer_event_that_fails_in_a_burst_leaves_the_others_written() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    let mut events = vec![
        json!({"kind": "item", "threadId": T1, "item": item("a", 1, "complete")}),
        json!({"kind": "items", "threadId": T1, "items": [{"threadId": T1, "seq": 2}]}),
        json!({"kind": "item", "threadId": T1, "item": item("c", 3, "complete")}),
    ];

    let written = crate::replica::write_runtime_run(&mut store, PEER, &mut events);

    assert!(written[0].is_ok());
    assert!(
        format!(
            "{:#}",
            written[1].as_ref().expect_err("an item without an id")
        )
        .contains("id")
    );
    assert!(written[2].is_ok());
    assert!(store.conn.is_autocommit());
    assert_eq!(
        items_of(&store, T1)?,
        vec![("a".to_owned(), 1), ("c".to_owned(), 3)]
    );
    Ok(())
}

/// A compaction on the owner reaches a hub as an event whose `items` are
/// the model history it kept, not transcript rows: a user message has no
/// id, and no history item has a seq. Each one failed to write, so the
/// hub's windows never heard of the compaction, and a linked host
/// logged an error for every compaction of the remote threads.
#[test]
fn a_compaction_writes_no_transcript_rows_and_is_shown() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    let user = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Do work"}]});
    let reply = json!({"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": "Done"}]});
    let mut events = vec![
        json!({"kind": "item", "threadId": T1, "item": item("a", 1, "complete")}),
        // The history begins with a user message, which has no id ...
        json!({"kind": "compaction", "threadId": T1, "items": [user.clone(), reply.clone()], "compactions": 1}),
        // ... or with an item that has one, and no seq.
        json!({"kind": "compaction", "threadId": T1, "items": [reply, user], "compactions": 2}),
        json!({"kind": "item", "threadId": T1, "item": item("c", 3, "complete")}),
    ];

    let written = crate::replica::write_runtime_run(&mut store, PEER, &mut events);

    for (event, written) in events.iter().zip(&written) {
        assert!(
            matches!(written, Ok(crate::replica::Written::Shown)),
            "{event}: {written:?}"
        );
    }
    assert_eq!(
        items_of(&store, T1)?,
        vec![("a".to_owned(), 1), ("c".to_owned(), 3)]
    );
    Ok(())
}

#[test]
fn a_run_sqlite_rolls_back_midway_is_written_again_in_its_order() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    // An item that makes SQLite roll the whole transaction back, as an I/O
    // error can.
    store.conn.execute_batch(
        "CREATE TEMP TRIGGER fails BEFORE INSERT ON items WHEN json_extract(NEW.body,'$.text')='fails'
         BEGIN SELECT RAISE(ROLLBACK, 'an I/O error'); END;",
    )?;
    let (first, second) = (
        "66666666-6666-4666-8666-666666666666",
        "77777777-7777-4777-8777-777777777777",
    );
    let mut thread = store.thread(T1)?;
    thread.id = first.into();
    let mut later = thread.clone();
    later.id = second.into();
    let mut events = vec![
        json!({"kind": "thread", "threadId": first, "thread": thread}),
        json!({"kind": "item", "threadId": T1, "item": item("fails", 1, "complete")}),
        json!({"kind": "thread", "threadId": second, "thread": later}),
    ];

    let written = crate::replica::write_runtime_run(&mut store, PEER, &mut events);

    assert!(written[0].is_ok() && written[1].is_err() && written[2].is_ok());
    assert!(store.conn.is_autocommit());
    // The thread that came first is placed first, as when each event is
    // written on its own.
    assert!(store.thread(first)?.position < store.thread(second)?.position);
    assert!(items_of(&store, T1)?.is_empty());
    Ok(())
}

/// What `replica_catch_up` refreshed before `items_replica_refresh`: every
/// row of the thread read through its body.
const REFRESH_BY_SCAN: &str = "SELECT json_quote(id) FROM items WHERE thread_id=?1 AND (json_extract(body,'$.state') IN ('running','pending') OR (json_extract(body,'$.kind') IN ('system','question','approval') AND json_extract(body,'$.state')!='resolved') OR (json_extract(body,'$.kind')='assistant' AND json_extract(body,'$.reply') IS NULL AND seq=(SELECT max(seq) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='assistant'))) ORDER BY seq";

fn refresh_by_scan(store: &Store, thread_id: &str) -> Result<Vec<String>> {
    Ok(rows(&store.conn, REFRESH_BY_SCAN, [thread_id])?
        .into_iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect())
}

/// Every kind in every state, with and without a reply marker, as rows of
/// one thread from `seq` on.
fn every_row(thread_id: &str, seq: i64) -> Vec<Value> {
    let kinds = [
        "system",
        "user",
        "peer",
        "assistant",
        "reasoning",
        "tool",
        "error",
        "approval",
        "question",
        "compaction",
    ];
    let states = [
        Some("running"),
        Some("complete"),
        Some("pending"),
        Some("resolved"),
        None,
    ];
    let mut rows = Vec::new();
    for kind in kinds {
        for state in states {
            for reply in [false, true] {
                let seq = seq + rows.len() as i64;
                let mut row = json!({"id": format!("r{seq}"), "threadId": thread_id, "kind": kind, "seq": seq});
                if let Some(state) = state {
                    row["state"] = json!(state);
                }
                if reply {
                    row["reply"] = json!(true);
                }
                rows.push(row);
            }
        }
    }
    rows
}

#[test]
fn catch_up_refreshes_through_the_index_what_a_scan_of_every_row_did() -> Result<()> {
    let (_root, mut store) = store()?;
    for id in [T1, T2] {
        store.replica_put_thread(&peer_thread(&store, id))?;
        store.replica_mark_complete(id)?;
    }
    let check = |store: &Store, step: &str| -> Result<()> {
        for id in [T1, T2] {
            assert_eq!(
                store.replica_catch_up(id)?.refresh,
                refresh_by_scan(store, id)?,
                "{step}: {id}"
            );
        }
        Ok(())
    };
    check(&store, "no rows")?;

    let rows = every_row(T1, 1);
    store.replica_put_items(T1, &rows, false)?;
    check(&store, "every kind and state")?;
    assert!(
        !store.replica_catch_up(T1)?.refresh.is_empty(),
        "the matrix holds unfinished rows"
    );

    // The newest assistant row: unmarked, then marked, then a newer one
    // arriving running and completing, then the newest row of the thread
    // not an assistant one.
    let next = rows.len() as i64 + 1;
    let assistant = |id: &str, seq: i64, state: &str| json!({"id": id, "threadId": T1, "kind": "assistant", "state": state, "seq": seq});
    store.replica_put_items(T1, &[assistant("a1", next, "complete")], false)?;
    check(&store, "newest assistant unmarked")?;
    store.replica_mark_reply(T1, "a1")?;
    check(&store, "newest assistant marked")?;
    store.replica_put_items(T1, &[assistant("a2", next + 1, "running")], false)?;
    check(&store, "a newer assistant running")?;
    store.replica_put_items(T1, &[assistant("a2", next + 1, "complete")], false)?;
    check(&store, "the newer assistant complete")?;
    store.replica_put_items(
        T1,
        &[json!({"id": "t1", "threadId": T1, "kind": "tool", "state": "running", "seq": next + 2})],
        false,
    )?;
    check(&store, "a running tool after it")?;

    // Rows that finish, resolve, or reopen in place leave or join the index.
    let mut changed = rows.clone();
    for row in &mut changed {
        row["state"] = match row["state"].as_str() {
            Some("running") | Some("pending") => json!("complete"),
            Some("complete") => json!("resolved"),
            _ => json!("pending"),
        };
    }
    store.replica_put_items(T1, &changed, false)?;
    check(&store, "every row changed state in place")?;

    let ids: Vec<String> = store.replica_catch_up(T1)?.refresh;
    let some: Vec<&str> = ids.iter().step_by(2).map(String::as_str).collect();
    store.replica_delete_items(T1, &some)?;
    check(&store, "half the refreshed rows deleted")?;

    // A thread with no assistant row at all, and one whose newest is far back.
    let tools = |thread: &str, from: i64, count: i64| -> Vec<Value> {
        (from..from + count)
            .map(|seq| json!({"id": format!("tool{seq}"), "threadId": thread, "kind": "tool", "state": "complete", "seq": seq}))
            .collect()
    };
    store.replica_put_items(T2, &tools(T2, 1, 500), false)?;
    check(&store, "no assistant row")?;
    store.replica_put_items(T2, &[json!({"id": "early", "threadId": T2, "kind": "assistant", "state": "complete", "seq": 501})], false)?;
    store.replica_put_items(T2, &tools(T2, 502, 500), false)?;
    check(&store, "the newest assistant row 500 rows back")?;

    // A catch-up from the start replaces rows; another thread's rows stay its own.
    store.replica_put_items(T2, &every_row(T2, 1), false)?;
    store.replica_put_items(T1, &every_row(T1, 1)[..10], true)?;
    check(&store, "rows replaced from the start, a second thread")?;

    assert!(
        store.replica_catch_up(OLD)?.full(),
        "a missing thread is fetched whole"
    );
    store.replica_put_thread(&peer_thread(&store, OLD))?;
    store.replica_put_items(OLD, &every_row(OLD, 1), false)?;
    assert_eq!(
        store.replica_catch_up(OLD)?,
        CatchUp::default(),
        "a replica never completed from its owner is fetched whole"
    );
    Ok(())
}

#[test]
fn catch_up_reads_the_unfinished_rows_not_the_history() -> Result<()> {
    use rusqlite::StatementStatus;
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
        INSERT INTO items SELECT ?1,'i'||x,json_object('id','i'||x,'kind',CASE x%3 WHEN 0 THEN 'assistant' ELSE 'tool' END,'state','complete','reply',json('true'),'text',?2),x FROM n",
        rusqlite::params![T1, "x".repeat(1024)],
    )?;
    store.replica_put_items(
        T1,
        &[
            json!({"id": "running", "kind": "tool", "state": "running", "seq": 20001}),
            json!({"id": "reply", "kind": "assistant", "state": "complete", "seq": 20002}),
        ],
        false,
    )?;
    let plan: String = store
        .conn
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            crate::replica::REFRESH_IDS
        ))?
        .query_map([T1], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .join("\n");
    assert!(plan.contains("items_replica_refresh"), "{plan}");
    let mut query = store.conn.prepare(crate::replica::REFRESH_IDS)?;
    let ids: Vec<String> = query
        .query_map([T1], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(ids, vec!["\"running\"", "\"reply\""]);
    assert_eq!(query.get_status(StatementStatus::FullscanStep), 0);
    assert!(
        query.get_status(StatementStatus::VmStep) < 1000,
        "read {} steps for two rows",
        query.get_status(StatementStatus::VmStep)
    );
    Ok(())
}

#[test]
fn reconcile_open_items_delete_uses_partial_index_not_history_scan() -> Result<()> {
    use rusqlite::StatementStatus;
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
        INSERT INTO items SELECT ?1,'i'||x,json_object('id','i'||x,'kind',CASE x%3 WHEN 0 THEN 'assistant' ELSE 'tool' END,'state','complete','text',?2),x FROM n",
        rusqlite::params![T1, "x".repeat(512)],
    )?;
    store.replica_put_items(
        T1,
        &[
            json!({"id": "stale-alert", "kind": "system", "state": "active", "seq": 20001}),
            json!({"id": "stale-approval", "kind": "approval", "state": "pending", "seq": 20002}),
            json!({"id": "stale-question", "kind": "question", "state": "pending", "seq": 20003}),
            json!({"id": "stale-tool-run", "kind": "tool", "state": "running", "seq": 20004}),
            json!({"id": "stale-tool-pend", "kind": "tool", "state": "pending", "seq": 20005}),
            json!({"id": "kept-question", "kind": "question", "state": "pending", "seq": 20006}),
            json!({"id": "running-assistant", "kind": "assistant", "state": "running", "seq": 20007}),
            json!({"id": "resolved-alert", "kind": "system", "state": "resolved", "seq": 20008}),
            json!({"id": "resolved-question", "kind": "question", "state": "resolved", "seq": 20009}),
        ],
        false,
    )?;

    let keep = serde_json::to_string(&["kept-question"])?;
    let plan: String = store
        .conn
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            crate::replica::RECONCILE_OPEN_ITEMS_DELETE
        ))?
        .query_map(rusqlite::params![T1, &keep], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .join("\n");
    assert!(
        plan.contains("items_replica_refresh"),
        "expected items_replica_refresh in plan:\n{plan}"
    );
    assert!(
        !plan.contains("items_thread_seq"),
        "must not fall back to items_thread_seq:\n{plan}"
    );

    let mut stmt = store
        .conn
        .prepare(crate::replica::RECONCILE_OPEN_ITEMS_DELETE)?;
    let deleted = stmt.execute(rusqlite::params![T1, &keep])?;
    assert_eq!(deleted, 5);
    assert_eq!(stmt.get_status(StatementStatus::FullscanStep), 0);
    assert!(
        stmt.get_status(StatementStatus::VmStep) < 2000,
        "deleted 5 rows in {} VM steps (likely scanned full history)",
        stmt.get_status(StatementStatus::VmStep)
    );

    let remaining: Vec<String> = store
        .conn
        .prepare("SELECT id FROM items WHERE thread_id=?1 AND seq > 20000 ORDER BY seq")?
        .query_map([T1], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        remaining,
        vec![
            "kept-question",
            "running-assistant",
            "resolved-alert",
            "resolved-question",
        ]
    );
    Ok(())
}

#[test]
fn unfinished_item_threads_scans_partial_index_only() -> Result<()> {
    use rusqlite::StatementStatus;
    let (_root, mut store) = store()?;
    for id in [T1, T2] {
        let mut thread = peer_thread(&store, id);
        thread.placement = Placement::Retired;
        store.replica_put_thread(&thread)?;
    }
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
        INSERT INTO items SELECT ?1,'i'||x,json_object('id','i'||x,'kind','tool','state','complete'),x FROM n",
        [T1],
    )?;
    store.replica_put_items(
        T2,
        &[json!({"id": "open-q", "kind": "question", "state": "pending", "seq": 1})],
        false,
    )?;

    let plan: String = store
        .conn
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            crate::replica::UNFINISHED_ITEM_THREADS
        ))?
        .query_map([], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .join("\n");
    assert!(
        plan.contains("items_replica_refresh"),
        "expected items_replica_refresh in plan:\n{plan}"
    );

    let mut stmt = store
        .conn
        .prepare(crate::replica::UNFINISHED_ITEM_THREADS)?;
    let threads: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(threads, vec![T2]);
    assert!(
        stmt.get_status(StatementStatus::VmStep) < 1000,
        "read {} steps for one unfinished row",
        stmt.get_status(StatementStatus::VmStep)
    );
    Ok(())
}

#[test]
fn snapshot_reconciles_deferred_and_retired_open_items_via_partial_index() -> Result<()> {
    let (_root, mut store) = store()?;
    let mut retired_stale = peer_thread(&store, T1);
    retired_stale.placement = Placement::Retired;
    let mut retired_incoming = peer_thread(&store, T2);
    retired_incoming.placement = Placement::Retired;
    let mut retired_clean = peer_thread(&store, OLD);
    retired_clean.placement = Placement::Retired;
    let deferred_active = peer_thread(&store, THEIRS);

    for thread in [
        &retired_stale,
        &retired_incoming,
        &retired_clean,
        &deferred_active,
    ] {
        store.replica_put_thread(thread)?;
    }
    store.replica_put_items(
        T1,
        &[
            json!({"id": "done-1", "kind": "assistant", "state": "complete", "seq": 1}),
            json!({"id": "stale-q", "kind": "question", "state": "pending", "seq": 2}),
        ],
        false,
    )?;
    store.replica_put_items(
        OLD,
        &[json!({"id": "done-old", "kind": "assistant", "state": "complete", "seq": 1})],
        false,
    )?;
    store.replica_put_items(
        THEIRS,
        &[
            json!({"id": "done-active", "kind": "assistant", "state": "complete", "seq": 1}),
            json!({"id": "stale-tool", "kind": "tool", "state": "running", "seq": 2}),
        ],
        false,
    )?;

    let eager = std::collections::HashSet::new();
    let partial = json!({
        "partial": true,
        "emitSeq": 10,
        "threadCount": 4,
        "threads": [],
        "warps": [],
        "itemChangedThreads": [THEIRS],
        "openItems": [
            {"id": "new-alert", "threadId": T2, "kind": "system", "state": "active", "seq": 5},
            {"id": "new-approval", "threadId": THEIRS, "kind": "approval", "state": "pending", "seq": 6},
        ],
    });
    let applied = crate::replica::apply_snapshot_to_mode(
        &mut store,
        PEER,
        &partial,
        false,
        None,
        Some(&eager),
        None,
    )?;
    assert!(applied.open_items_changed);
    assert!(applied.catch_up.is_empty());
    assert_eq!(applied.deferred.len(), 1);
    assert_eq!(applied.deferred[0].0, THEIRS);

    let ids_of = |store: &Store, tid: &str| -> Result<Vec<String>> {
        Ok(store
            .conn
            .prepare("SELECT id FROM items WHERE thread_id=?1 ORDER BY seq")?
            .query_map([tid], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    assert_eq!(ids_of(&store, T1)?, vec!["done-1"]);
    assert_eq!(ids_of(&store, T2)?, vec!["new-alert"]);
    assert_eq!(ids_of(&store, OLD)?, vec!["done-old"]);
    assert_eq!(ids_of(&store, THEIRS)?, vec!["done-active", "new-approval"]);

    // Clearing all open items deletes them and reports a change; a subsequent
    // empty partial snapshot is then a no-op with zero open-item changes.
    let cleared = json!({
        "partial": true,
        "emitSeq": 11,
        "threadCount": 4,
        "threads": [],
        "warps": [],
        "itemChangedThreads": [],
        "openItems": [],
    });
    let cleared_applied = crate::replica::apply_snapshot_to_mode(
        &mut store,
        PEER,
        &cleared,
        false,
        None,
        Some(&eager),
        None,
    )?;
    assert!(cleared_applied.open_items_changed);
    assert_eq!(ids_of(&store, T2)?, Vec::<String>::new());
    assert_eq!(ids_of(&store, THEIRS)?, vec!["done-active"]);

    let again = crate::replica::apply_snapshot_to_mode(
        &mut store,
        PEER,
        &cleared,
        false,
        None,
        Some(&eager),
        None,
    )?;
    assert!(!again.open_items_changed);
    Ok(())
}

#[test]
fn snapshot_with_flags_writes_digest_into_peer_cursors() -> Result<()> {
    let (_root, mut store) = store()?;
    let thread = peer_thread(&store, T1);
    store.replica_put_thread(&thread)?;
    let snapshot = json!({
        "changeGeneration": "gen-1",
        "changeThrough": 42,
        "threads": [thread],
        "warps": [],
    });
    crate::replica::apply_snapshot_to_mode(
        &mut store,
        PEER,
        &snapshot,
        false,
        None,
        None,
        Some("peer=flag_a;hub=flag_b"),
    )?;
    let (generation, seq, flags) = store.peer_cursor(PEER)?.expect("cursor exists");
    assert_eq!(generation, "gen-1");
    assert_eq!(seq, 42);
    assert_eq!(flags.as_deref(), Some("peer=flag_a;hub=flag_b"));
    Ok(())
}

#[test]
fn snapshot_without_flags_stores_null_digest() -> Result<()> {
    let (_root, mut store) = store()?;
    let thread = peer_thread(&store, T1);
    store.replica_put_thread(&thread)?;
    let snapshot = json!({
        "changeGeneration": "gen-1",
        "changeThrough": 42,
        "threads": [thread],
        "warps": [],
    });
    crate::replica::apply_snapshot_to_mode(&mut store, PEER, &snapshot, false, None, None, None)?;
    let (_, _, flags) = store.peer_cursor(PEER)?.expect("cursor exists");
    assert!(flags.is_none(), "no flags without a digest");
    Ok(())
}

#[test]
fn snapshot_with_flags_overwrites_stale_digest() -> Result<()> {
    let (_root, mut store) = store()?;
    let thread = peer_thread(&store, T1);
    store.replica_put_thread(&thread)?;
    let thread_json = serde_json::to_value(&thread)?;
    let snapshot = json!({
        "changeGeneration": "gen-1",
        "changeThrough": 42,
        "threads": [thread_json.clone()],
        "warps": [],
    });
    crate::replica::apply_snapshot_to_mode(
        &mut store,
        PEER,
        &snapshot,
        false,
        None,
        None,
        Some("peer=old;hub=old"),
    )?;
    assert_eq!(
        store.peer_cursor(PEER)?.unwrap().2.as_deref(),
        Some("peer=old;hub=old")
    );
    let snapshot2 = json!({
        "changeGeneration": "gen-1",
        "changeThrough": 50,
        "threads": [thread_json],
        "warps": [],
    });
    crate::replica::apply_snapshot_to_mode(
        &mut store,
        PEER,
        &snapshot2,
        false,
        None,
        None,
        Some("peer=new;hub=new"),
    )?;
    assert_eq!(
        store.peer_cursor(PEER)?.unwrap().2.as_deref(),
        Some("peer=new;hub=new"),
        "the new digest replaces the old one"
    );
    Ok(())
}

/// A fetch that begins while another ends its swap keeps its staging: the
/// ending swap fails instead of reporting it ended, so its caller does not
/// mark the replica complete and wipe the newer fetch's pages.
#[test]
fn a_swap_ending_under_a_newer_fetch_fails_and_leaves_its_staging() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    let cursor = ("gen".to_owned(), 0);
    let staged: Vec<Value> = (1..=3)
        .map(|n| item(&format!("i{n}"), n, "complete"))
        .collect();
    store.replica_stage((T1, "old"), &staged, Some(&cursor), (3, true))?;
    let answer = json!({
        "threadId": T1, "items": [], "gone": [], "changeGeneration": "gen", "goneThrough": 0, "upTo": 3,
    });
    let mut swap = store
        .replica_swap_begin((T1, "old"), &answer)?
        .expect("the thread is held");
    let past = std::time::Instant::now();
    while fetches(&store)? > 0 {
        assert!(!store.replica_swap_chunk(&mut swap, past)?);
    }
    store.replica_stage((T1, "new"), &staged[..1], Some(&cursor), (1, false))?;

    assert!(store.replica_swap_chunk(&mut swap, past).is_err());
    assert!(store.replica_fetch(T1)?.is_some(), "the newer fetch stays");
    assert_eq!(
        rows(
            &store.conn,
            "SELECT json_quote(id) FROM replica_pages WHERE thread_id=?1",
            [T1]
        )?,
        [json!("i1")]
    );
    Ok(())
}

fn fetches(store: &Store) -> Result<i64> {
    Ok(store.conn.query_row(
        "SELECT count(*) FROM replica_fetch WHERE thread_id=?1",
        [T1],
        |row| row.get(0),
    )?)
}

/// A swap claims its fetch's staging: a fetch of the same thread that
/// resumes meanwhile finds none to continue and cannot stage into it, and
/// one that begins anew replaces it, so the swap stops. The replica is not
/// complete from the swap's first chunk on, even when it was before.
#[test]
fn a_swap_under_way_owns_its_staging_and_leaves_the_replica_incomplete() -> Result<()> {
    let (_root, mut store) = store()?;
    store.replica_put_thread(&peer_thread(&store, T1))?;
    store.replica_mark_complete(T1)?;
    let cursor = ("gen".to_owned(), 0);
    let staged: Vec<Value> = (1..=600)
        .map(|n| item(&format!("i{n:04}"), n, "complete"))
        .collect();
    store.replica_stage((T1, "old"), &staged, Some(&cursor), (600, true))?;
    let answer = json!({
        "threadId": T1, "items": [], "gone": [], "changeGeneration": "gen", "goneThrough": 0, "upTo": 600,
    });
    let mut swap = store
        .replica_swap_begin((T1, "old"), &answer)?
        .expect("the thread is held");
    assert!(!store.replica_complete(T1)?);
    assert!(!store.replica_swap_chunk(&mut swap, std::time::Instant::now())?);

    assert!(store.replica_fetch(T1)?.is_none(), "nothing to resume");
    assert!(
        store
            .replica_stage((T1, "old"), &staged[..1], None, (600, true))
            .is_err()
    );
    store.replica_stage((T1, "new"), &staged[..1], Some(&cursor), (1, false))?;
    assert!(
        store
            .replica_swap_chunk(&mut swap, std::time::Instant::now())
            .is_err()
    );
    assert!(!store.replica_complete(T1)?);
    assert_eq!(
        store.replica_fetch(T1)?.map(|(token, ..)| token),
        Some("new".to_owned())
    );
    Ok(())
}
