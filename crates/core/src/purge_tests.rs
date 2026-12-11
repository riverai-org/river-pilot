use std::{
    path::Path,
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    model::{Thread, Workspace},
    purge::{BATCH_BYTES, BATCH_ROWS, pending, purge},
    stop_all_tests::{locked_store, reopen_with},
    store::{Store, rows},
};

const PEER: &str = "peer-host";

#[derive(Default)]
struct Recorder(parking_lot::Mutex<Vec<Value>>);

impl Events for Recorder {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        if name == "river-pilot-event" {
            self.0.lock().push(payload);
        }
        Ok(())
    }
}

fn core(root: &Path) -> Result<Core> {
    core_with(root, Arc::new(Recorder::default()))
}

fn core_with(root: &Path, events: Arc<dyn Events>) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        locked_store(root)?,
        Config::default(),
        None,
    )?;
    Ok(Core::new(Arc::new(state), events, Arc::new(NoopPlatform)))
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

fn thread(core: &Core) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    core.state
        .store
        .lock()
        .create(&id, "Task", workspace("/tmp"))?;
    Ok(id)
}

fn peer_thread(core: &Core) -> Result<Thread> {
    let id = Uuid::new_v4().to_string();
    let mut store = core.state.store.lock();
    let mut thread = store.new_thread(&id, "Remote", &workspace("/tmp"))?;
    thread.host = PEER.into();
    store.replica_put_thread(&thread)?;
    Ok(thread)
}

fn count(core: &Core, sql: &str, id: &str) -> Result<i64> {
    Ok(core
        .state
        .store
        .lock()
        .conn
        .query_row(sql, [id], |row| row.get(0))?)
}

/// Rows of thread `id` left in every table the purge empties.
fn remaining(core: &Core, id: &str) -> Result<i64> {
    count(
        core,
        "SELECT (SELECT count(*) FROM items WHERE thread_id=?1)
            + (SELECT count(*) FROM events WHERE thread_id=?1)
            + (SELECT count(*) FROM journal WHERE thread_id=?1)
            + (SELECT count(*) FROM workspaces WHERE thread_id=?1)
            + (SELECT count(*) FROM artifacts WHERE thread_id=?1)
            + (SELECT count(*) FROM milestones WHERE thread_id=?1)
            + (SELECT count(*) FROM human_decisions WHERE thread_id=?1)
            + (SELECT count(*) FROM queued_messages WHERE thread_id=?1)
            + (SELECT count(*) FROM requests WHERE thread_id=?1)
            + (SELECT count(*) FROM peer_inbox WHERE recipient=?1)",
        id,
    )
}

fn scalar(core: &Core, sql: &str) -> Result<i64> {
    Ok(core
        .state
        .store
        .lock()
        .conn
        .query_row(sql, [], |row| row.get(0))?)
}

fn purged(core: &Core, id: &str) -> Result<bool> {
    Ok(count(
        core,
        "SELECT count(*) FROM purged_threads WHERE thread_id=?1",
        id,
    )? == 1)
}

async fn until(what: &str, done: impl Fn() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done()? {
        ensure!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// Adds `n` events of `bytes` bytes each to thread `id`.
fn events(core: &Core, id: &str, n: i64, bytes: i64) -> Result<()> {
    core.state.store.lock().conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?2)
        INSERT INTO events(thread_id,body) SELECT ?1,json_object('kind','usage','pad',substr(hex(zeroblob(?3)),1,?3)) FROM n",
        rusqlite::params![id, n, bytes],
    )?;
    Ok(())
}

/// Adds `n` transcript items of `bytes` bytes each to thread `id`.
fn items(core: &Core, id: &str, n: i64, bytes: i64) -> Result<()> {
    core.state.store.lock().conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?2)
        INSERT INTO items(thread_id,id,body,seq) SELECT ?1,'item-'||x,json_object('id','item-'||x,'threadId',?1,'kind','assistant','state','complete','text',substr(hex(zeroblob(?3)),1,?3)),x FROM n",
        rusqlite::params![id, n, bytes],
    )?;
    Ok(())
}

#[tokio::test]
async fn the_mark_writes_only_the_thread_row_and_the_purge_takes_the_rest() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core)?;
    {
        let mut store = core.state.store.lock();
        store.create_plan(
            &id,
            json!({"name":"Plan","overview":"Two steps","plan":"Do both"}),
        )?;
        store.record_milestone(
            &id,
            &json!({"title":"Done","kind":"feature","state":"completed","evidence":["https://github.com/acme/app/pull/1"],"area":"river-pilot"}),
        )?;
        store.conn.execute(
            "INSERT INTO human_decisions VALUES(?1,?2,json_object('id',?1,'threadId',?2,'title','Pick one'))",
            [Uuid::new_v4().to_string(), id.clone()],
        )?;
        store.patch(json!({"id":id,"placement":"retired"}))?;
    }
    events(&core, &id, 1, 2 << 20)?;
    events(&core, &id, 1, 900 << 10)?;
    let logged = scalar(&core, "SELECT coalesce(max(seq),0) FROM log")?;
    core.state.store.lock().mark_deleted(&id)?;
    let changed = rows(
        &core.state.store.lock().conn,
        "SELECT DISTINCT json_quote(tbl) FROM log WHERE seq>?1",
        [logged],
    )?;
    assert_eq!(
        changed,
        [json!("threads")],
        "the mark writes the thread row alone"
    );

    let events_left =
        |core: &Core| count(core, "SELECT count(*) FROM events WHERE thread_id=?1", &id);
    assert!(!purge(&core, &id, 1)?, "one batch does not finish");
    assert_eq!(
        count(
            &core,
            "SELECT count(*) FROM artifact_revisions WHERE id IN (SELECT id FROM artifacts WHERE thread_id=?1)",
            &id
        )?,
        0,
        "plans go first"
    );
    assert_eq!(events_left(&core)?, 2);
    while events_left(&core)? == 2 {
        assert!(!purge(&core, &id, 1)?);
    }
    assert_eq!(
        events_left(&core)?,
        1,
        "a 2 MiB row goes in a batch of its own"
    );
    assert!(purge(&core, &id, usize::MAX)?);
    assert_eq!(remaining(&core, &id)?, 0);
    let thread = core.state.store.lock().thread(&id)?;
    assert!(thread.deleted, "the row stays");
    assert!(pending(&core.state.store.lock())?.is_empty());
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_deleted_child_leaves_its_family_so_its_parent_can_be_deleted() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let parent = thread(&core)?;
    let child = thread(&core)?;
    let mut store = core.state.store.lock();
    let warp = store.create_warp("Family")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &parent)?;
    assert!(store.family(&parent)?.contains(&child));
    store.mark_deleted(&child)?;
    assert_eq!(
        store.family(&parent)?,
        std::collections::HashSet::from([parent.clone()])
    );
    assert!(!store.unresolved_children(&parent)?);
    let deleted = store.mark_deleted(&parent)?;
    assert!(deleted.deleted && deleted.parent.is_none());
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_purge_stopped_part_way_resumes_after_startup_and_survives_a_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let checkout = tempfile::tempdir()?;
    fs_err::write(checkout.path().join("untracked.txt"), "keep me")?;
    let events_of =
        |core: &Core, id: &str| count(core, "SELECT count(*) FROM events WHERE thread_id=?1", id);
    let (old, id, stopped) = {
        let core = core(root.path())?;
        let id = Uuid::new_v4().to_string();
        core.state.store.lock().create(
            &id,
            "Worker",
            workspace(&checkout.path().to_string_lossy()),
        )?;
        events(&core, &id, 3 * BATCH_ROWS, 16)?;
        core.state.store.lock().mark_deleted(&id)?;
        assert!(!purge(&core, &id, 2)?, "stopped at batch 2");
        let stopped = events_of(&core, &id)?;
        assert!(
            (BATCH_ROWS..3 * BATCH_ROWS).contains(&stopped),
            "two batches took some events: {stopped} left"
        );
        (core, id, stopped)
    };
    let core = reopen_with(old, || core(root.path())).await?;
    assert_eq!(
        events_of(&core, &id)?,
        stopped,
        "opening the store purges nothing"
    );
    assert!(!purged(&core, &id)?);

    crate::purge::spawn(&core);
    until("the resumed purge", || purged(&core, &id)).await?;
    assert_eq!(remaining(&core, &id)?, 0);
    assert_eq!(
        fs_err::read_to_string(checkout.path().join("untracked.txt"))?,
        "keep me",
        "the working directory is never touched"
    );
    assert_eq!(fs_err::read_dir(checkout.path())?.count(), 1);

    let store = reopen_with(core, || Store::open(root.path())).await?;
    assert!(
        store.thread(&id)?.deleted,
        "the purged row survives a restart"
    );
    assert!(pending(&store)?.is_empty(), "and is not purged again");
    Ok(())
}

#[tokio::test]
async fn the_archive_sweep_never_rewrites_a_deleted_thread_and_the_purge_removes_its_archive()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core)?;
    let directory = core.state.archive.lock().archive_dir(&id);
    assert!(core.state.archive.lock().archive_changed()?.contains(&id));
    assert!(directory.exists());
    core.state.store.lock().mark_deleted(&id)?;
    assert!(
        !core.state.archive.lock().archive_changed()?.contains(&id),
        "a deleted thread is not archived"
    );
    let exported = core.state.store.lock().export_thread(&id);
    assert!(
        matches!(&exported, Err(error) if error.is::<crate::store::Deleted>()),
        "{exported:?}"
    );
    assert!(purge(&core, &id, usize::MAX)?);
    assert!(!directory.exists());
    core.state.archive.lock().archive_changed()?;
    assert!(
        !directory.exists(),
        "a sweep after the purge leaves no archive"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_replica_takes_the_deleted_body_purges_it_and_ignores_everything_after() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut replica = peer_thread(&core)?;
    let id = replica.id.clone();
    core.state.store.lock().replica_put_items(
        &id,
        &[json!({"id":"a","threadId":id,"kind":"assistant","state":"complete","text":"Hello","seq":1})],
        false,
    )?;
    let older = replica.clone();
    replica.deleted = true;
    replica.title = "Deleted thread".into();
    let snapshot = json!({"threads":[replica],"warps":[],"queued":[],"inboxPending":{},"outstandingRequests":[]});
    crate::replica::apply_snapshot(&core, PEER, &snapshot)?;
    assert!(
        core.state.store.lock().thread(&id)?.deleted,
        "the snapshot installs the deleted row"
    );
    until("the replica's purge", || purged(&core, &id)).await?;
    assert_eq!(remaining(&core, &id)?, 0);

    crate::replica::apply(
        &core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"item","threadId":id,"item":{"id":"b","threadId":id,"kind":"assistant","state":"complete","text":"Late","seq":2}}),
    )?;
    crate::replica::apply(
        &core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"thread","threadId":id,"thread":older}),
    )?;
    assert_eq!(remaining(&core, &id)?, 0, "a replayed item leaves no item");
    let stored = core.state.store.lock().thread(&id)?;
    assert!(stored.deleted, "an older body does not undelete it");
    assert_eq!(stored.title, "Deleted thread");
    assert!(
        crate::log::TABLES
            .iter()
            .all(|table| table.name != "purged_threads"),
        "purge progress is never replicated"
    );
    assert_eq!(
        scalar(&core, "SELECT count(*) FROM log WHERE tbl='purged_threads'")?,
        0
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_live_event_starts_the_replica_purge_and_drops_requests_from_the_deleted_caller()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut gone = peer_thread(&core)?;
    let live = peer_thread(&core)?;
    assert!(!purged(&core, &gone.id)?);
    gone.deleted = true;
    crate::replica::apply(
        &core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"thread","threadId":gone.id,"thread":gone}),
    )?;
    until("the replica's purge", || purged(&core, &gone.id)).await?;

    let request = Uuid::new_v4().to_string();
    crate::replica::apply(
        &core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"queue","threadId":live.id,"queued":[],"outstandingRequests":[
            {"id":request,"threadId":live.id,"callerId":gone.id,"state":"active"}
        ]}),
    )?;
    assert_eq!(
        count(&core, "SELECT count(*) FROM requests WHERE id=?1", &request)?,
        0,
        "no request row names the deleted caller"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// One kind of row a purge of a big thread changes: the rows of it left,
/// and the bytes a batch counts for the smallest of them.
struct Kind {
    left: String,
    bytes: i64,
}

impl Kind {
    /// The rows `from` names for thread `?1`, each of `bytes` by the purge's measure.
    fn new(store: &Store, id: &str, from: &str, bytes: &str) -> Result<Self> {
        let smallest = format!("SELECT min({bytes}) FROM {from}");
        Ok(Self {
            left: format!("SELECT count(*) FROM {from}"),
            bytes: store.conn.query_row(&smallest, [id], |row| row.get(0))?,
        })
    }
}

/// What a purge has left of thread `id`, read under the lock in `store`.
#[derive(Clone, Copy, Debug)]
struct Left {
    rows: i64,
    /// The bytes of the rows a batch counts against `BATCH_BYTES`, each
    /// kind at its smallest; a row larger than that goes in a batch alone.
    bytes: i64,
    /// How many times the purge has taken the store lock.
    holds: u64,
}

fn left(core: &Core, store: &Store, kinds: &[Kind], id: &str) -> Result<Left> {
    let (mut rows, mut bytes) = (0, 0);
    for kind in kinds {
        let left: i64 = store.conn.query_row(&kind.left, [id], |row| row.get(0))?;
        rows += left;
        if kind.bytes <= BATCH_BYTES {
            bytes += left * kind.bytes;
        }
    }
    let holds = core
        .state
        .store
        .sites()
        .iter()
        .filter(|(site, _)| site.contains("/purge.rs:") || site.contains("\\purge.rs:"))
        .map(|(_, site)| site.count)
        .sum();
    Ok(Left { rows, bytes, holds })
}

/// A writer asking for the store lock while a big thread is purged gets it
/// after one batch: no hold of the purge changes more rows than one batch
/// takes, by row count or bytes, and the writer gets in between batches.
/// Counted in batches, not time, so a loaded runner cannot fail it.
#[tokio::test(flavor = "multi_thread")]
async fn purging_a_big_thread_never_holds_a_writer_off_for_long() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let big = thread(&core)?;
    let probe = thread(&core)?;
    crate::store_lock::checkpoint_in_background(&core)?;
    items(&core, &big, 5_000, 2_000)?;
    events(&core, &big, 5_000, 2_000)?;
    let small = count(
        &core,
        "SELECT max(rowid) FROM events WHERE thread_id=?1",
        &big,
    )?;
    events(&core, &big, 12, 2 << 20)?;
    core.state.store.lock().conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<1200)
        INSERT INTO requests(id,thread_id,body) SELECT 'opened-'||x,?2,json_object('id','opened-'||x,'threadId',?2,'caller',json_object('kind','thread','thread',?1),'state','queued') FROM n",
        [&big, &probe],
    )?;
    core.state.store.lock().conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<50)
        INSERT INTO queued_messages(id,thread_id,body) SELECT 'opened-'||x,?1,json_object('id','opened-'||x,'threadId',?1,'prompt',substr(hex(zeroblob(65536)),1,65536),'state','queued') FROM n",
        [&probe],
    )?;
    let reporters = (0..50).map(|_| thread(&core)).collect::<Result<Vec<_>>>()?;
    for reporter in &reporters {
        core.state.store.lock().conn.execute(
            "UPDATE threads SET body=json_set(body,'$.reportsTo',?2,'$.instructions',substr(hex(zeroblob(65536)),1,65536)) WHERE id=?1",
            [reporter, &big],
        )?;
    }
    core.state.store.lock().mark_deleted(&big)?;
    let kinds = {
        let store = core.state.store.lock();
        let body = "length(CAST(body AS BLOB))";
        let opened = "requests r WHERE json_extract(r.body,'$.caller.thread')=?1 AND json_extract(r.body,'$.state')!='completed'";
        let queued = "(SELECT length(CAST(q.body AS BLOB)) FROM queued_messages q WHERE q.id=r.id)";
        [
            Kind::new(&store, &big, "items WHERE thread_id=?1", body)?,
            Kind::new(
                &store,
                &big,
                &format!("events WHERE thread_id=?1 AND rowid<={small}"),
                body,
            )?,
            Kind::new(
                &store,
                &big,
                &format!("events WHERE thread_id=?1 AND rowid>{small}"),
                body,
            )?,
            Kind::new(
                &store,
                &big,
                &format!("{opened} AND {queued} IS NULL"),
                "length(CAST(r.body AS BLOB))",
            )?,
            Kind::new(
                &store,
                &big,
                &format!("{opened} AND {queued} IS NOT NULL"),
                &format!("length(CAST(r.body AS BLOB))+{queued}"),
            )?,
            Kind::new(
                &store,
                &big,
                "threads WHERE json_extract(body,'$.reportsTo')=?1",
                body,
            )?,
        ]
    };
    let kinds: Arc<[Kind]> = Arc::new(kinds);
    core.state.store.reset();
    let first = left(&core, &core.state.store.lock(), &kinds, &big)?;
    let done = Arc::new(AtomicBool::new(false));
    let started = Arc::new(Barrier::new(2));
    let writer = {
        let (core, done, started, probe, kinds, big) = (
            core.clone(),
            done.clone(),
            started.clone(),
            probe.clone(),
            kinds.clone(),
            big.clone(),
        );
        std::thread::Builder::new()
            .name("purge-probe-writer".into())
            .spawn(move || -> Result<Vec<Left>> {
                started.wait();
                let mut seen = Vec::new();
                while !done.load(Ordering::SeqCst) {
                    let mut store = core.state.store.lock();
                    store.journal(&probe, "probe", "Probe", json!({}))?;
                    seen.push(left(&core, &store, &kinds, &big)?);
                }
                Ok(seen)
            })?
    };
    started.wait();
    let finished = purge(&core, &big, usize::MAX);
    done.store(true, Ordering::SeqCst);
    let between = writer.join().expect("probe writer")?;
    ensure!(finished?, "the purge finished");
    let last = left(&core, &core.state.store.lock(), &kinds, &big)?;
    assert_eq!(last.rows, 0, "the purge left nothing");
    assert!(last.holds > 0, "the purge must record its store-lock holds");
    // The purge records each hold after it releases the lock, so the
    // newest hold before a reading may be missing from it: one more hold
    // than counted can lie between two readings.
    let seen = [vec![first], between, vec![last]].concat();
    for (n, pair) in seen.windows(2).enumerate() {
        let [before, after] = pair else {
            unreachable!()
        };
        let holds = (after.holds - before.holds + 1) as i64;
        assert!(
            before.rows - after.rows <= holds * BATCH_ROWS
                && before.bytes - after.bytes <= holds * BATCH_BYTES,
            "between readings {n} and {} of {}, at most {holds} holds of the purge changed {} rows and {} bytes",
            n + 1,
            seen.len(),
            before.rows - after.rows,
            before.bytes - after.bytes,
        );
    }
    let interleaved = seen
        .iter()
        .filter(|left| 0 < left.rows && left.rows < first.rows)
        .count();
    assert!(
        interleaved > 0,
        "the probe wrote {} times, never between two batches of the purge",
        seen.len() - 2
    );
    assert_eq!(remaining(&core, &big)?, 0);
    assert_eq!(
        count(
            &core,
            "SELECT count(*) FROM requests WHERE json_extract(body,'$.caller.thread')=?1 AND json_extract(body,'$.state')!='completed'",
            &big
        )?,
        0,
        "every request the deleted thread opened completed"
    );
    assert_eq!(
        count(
            &core,
            "SELECT count(*) FROM queued_messages WHERE thread_id=?1",
            &probe
        )?,
        0,
        "and left the recipient's queue"
    );
    for reporter in &reporters {
        assert_eq!(core.state.store.lock().thread(reporter)?.reports_to, None);
    }
    core.state.agent.shutdown();
    Ok(())
}

/// A replica of `PEER`'s thread holding one item and a draft typed here,
/// and the owner's deleted body for it.
fn deleted_replica(core: &Core) -> Result<(Thread, Thread)> {
    let replica = peer_thread(core)?;
    let id = replica.id.clone();
    let mut store = core.state.store.lock();
    store.replica_put_items(
        &id,
        &[json!({"id":"a","threadId":id,"kind":"assistant","state":"complete","text":"Hello","seq":1})],
        false,
    )?;
    store.patch(json!({"id":id,"draft":"unsent words typed here"}))?;
    let mut deleted = replica.clone();
    deleted.deleted = true;
    deleted.title = "Deleted thread".into();
    deleted.draft.clear();
    Ok((replica, deleted))
}

fn replay_stale(core: &Core, stale: &Thread) -> Result<()> {
    let id = &stale.id;
    crate::replica::apply(
        core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"thread","threadId":id,"thread":stale}),
    )?;
    crate::replica::apply(
        core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"item","threadId":id,"item":{"id":"b","threadId":id,"kind":"assistant","state":"complete","text":"Late","seq":2}}),
    )?;
    let snapshot = json!({"threads":[stale],"warps":[],"queued":[],"inboxPending":{},"outstandingRequests":[]});
    crate::replica::apply_snapshot(core, PEER, &snapshot)?;
    Ok(())
}

#[tokio::test]
async fn a_deleted_body_clears_the_draft_typed_on_the_hub() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (_, deleted) = deleted_replica(&core)?;
    crate::replica::apply(
        &core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"thread","threadId":deleted.id,"thread":deleted}),
    )?;
    let stored = core.state.store.lock().thread(&deleted.id)?;
    assert!(stored.deleted);
    assert_eq!(stored.draft, "", "no text typed here survives the delete");
    let (_, snapshotted) = deleted_replica(&core)?;
    let snapshot = json!({"threads":[snapshotted],"warps":[],"queued":[],"inboxPending":{},"outstandingRequests":[]});
    crate::replica::apply_snapshot(&core, PEER, &snapshot)?;
    let stored = core.state.store.lock().thread(&snapshotted.id)?;
    assert!(stored.deleted);
    assert_eq!(stored.draft, "", "nor through a snapshot");
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_thread_deleted_event_keeps_the_deleted_row_so_a_stale_replay_brings_nothing_back()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (stale, deleted) = deleted_replica(&core)?;
    let id = deleted.id.clone();
    crate::replica::apply(
        &core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"thread","threadId":id,"thread":deleted}),
    )?;
    until("the replica's purge", || purged(&core, &id)).await?;
    crate::replica::apply(
        &core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"threadDeleted","threadId":id}),
    )?;
    assert!(
        core.state.store.lock().thread(&id)?.deleted,
        "the row stays"
    );
    replay_stale(&core, &stale)?;
    let stored = core.state.store.lock().thread(&id)?;
    assert!(stored.deleted && stored.draft.is_empty());
    assert_eq!(
        remaining(&core, &id)?,
        0,
        "the stale replay left no content"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_snapshot_that_omits_a_deleted_replica_keeps_it_deleted() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (stale, deleted) = deleted_replica(&core)?;
    let id = deleted.id.clone();
    crate::replica::apply(
        &core,
        PEER,
        "river-pilot-event",
        &json!({"kind":"thread","threadId":id,"thread":deleted}),
    )?;
    until("the replica's purge", || purged(&core, &id)).await?;
    let empty =
        json!({"threads":[],"warps":[],"queued":[],"inboxPending":{},"outstandingRequests":[]});
    crate::replica::apply_snapshot(&core, PEER, &empty)?;
    assert!(
        core.state.store.lock().thread(&id)?.deleted,
        "the row stays"
    );
    replay_stale(&core, &stale)?;
    assert!(core.state.store.lock().thread(&id)?.deleted);
    assert_eq!(
        remaining(&core, &id)?,
        0,
        "the stale replay left no content"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_purge_publishes_the_threads_it_unlinks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let recorder = Arc::new(Recorder::default());
    let core = core_with(root.path(), recorder.clone())?;
    let gone = thread(&core)?;
    let survivor = thread(&core)?;
    let request = {
        let mut store = core.state.store.lock();
        store.pause_queue(&survivor)?;
        let (queued, _) = store.enqueue_request(
            &survivor,
            "Work for the deleted caller".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::Thread {
                thread: gone.clone(),
            },
            None,
        )?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.reportsTo',?2) WHERE id=?1",
            [&survivor, &gone],
        )?;
        store.mark_deleted(&gone)?;
        queued.id
    };
    recorder.0.lock().clear();
    assert!(purge(&core, &gone, usize::MAX)?);

    let stored = core.state.store.lock().thread(&survivor)?;
    assert_eq!(stored.reports_to, None);
    assert!(
        core.state
            .store
            .lock()
            .queued(Some(survivor.as_str()))?
            .is_empty()
    );
    let completed = rows(
        &core.state.store.lock().conn,
        "SELECT body FROM requests WHERE id=?1",
        [&request],
    )?;
    assert_eq!(completed[0]["state"], "completed");
    assert_eq!(completed[0]["deliveryError"], "caller deleted");
    let events = recorder.0.lock().clone();
    assert!(
        events.iter().any(|event| event["kind"] == "thread"
            && event["threadId"] == survivor.as_str()
            && event["thread"]["reportsTo"].is_null()),
        "the cleared reports_to was published: {events:?}"
    );
    assert!(
        events.iter().any(|event| event["kind"] == "queue"
            && event["threadId"] == survivor.as_str()
            && event["queued"] == json!([])),
        "the cancelled queue was published: {events:?}"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_purge_refuses_an_id_that_is_not_a_uuid_and_removes_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let outside = root.path().join("escape");
    fs_err::create_dir_all(&outside)?;
    fs_err::write(outside.join("kept.txt"), "kept")?;
    assert!(purge(&core, "../escape", usize::MAX).is_err());
    assert!(purge(&core, &outside.to_string_lossy(), usize::MAX).is_err());
    assert_eq!(fs_err::read_to_string(outside.join("kept.txt"))?, "kept");
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn pictures_copied_for_a_thread_purged_meanwhile_leave_no_captures() -> Result<()> {
    let root = tempfile::tempdir()?;
    let workspace_dir = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core)?;
    let picture = workspace_dir.path().join("shot.png");
    fs_err::write(&picture, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR")?;
    let since = std::time::SystemTime::now() - Duration::from_secs(1);
    let captures = root.path().join("captures").join(&id);
    // The thread is deleted and purged while its command's pictures are copied.
    core.state.store.lock().mark_deleted(&id)?;
    assert!(purge(&core, &id, usize::MAX)?);
    crate::agent::record_made_images_for_test(
        &core,
        &id,
        "call",
        since,
        vec![picture.display().to_string()],
    )
    .await;
    ensure!(
        !captures.exists(),
        "a copy that finished after the purge left {}",
        captures.display()
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_purge_removes_the_brief_links_of_the_thread_s_cards() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core)?;
    let links = |core: &Core| {
        count(
            core,
            "SELECT count(*) FROM brief_links WHERE thread_id=?1",
            &id,
        )
    };
    core.state.store.lock().declare_needs(
        &id,
        Some("card"),
        &[serde_json::from_value::<crate::needs_human::DeclaredNeed>(
            json!({
                "kind": "decision",
                "url": format!("thread:{id}"),
                "title": "Pick one",
                "question": "Pick one",
                "blocked_on": "Choose an option",
                "options": ["Canary", "Cutover"],
                "context": "Details: [Rollout](brief:a1b2c3d4-5678-4abc-9def-0123456789ab)",
            }),
        )?],
    )?;
    assert_eq!(links(&core)?, 1, "the card names one brief");
    core.state.store.lock().mark_deleted(&id)?;
    assert!(purge(&core, &id, usize::MAX)?);
    assert_eq!(links(&core)?, 0);
    core.state.agent.shutdown();
    Ok(())
}
