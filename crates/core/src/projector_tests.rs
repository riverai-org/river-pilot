use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    link::tail::app_batch,
    log::{self, Limits, Scope, Seq},
    model::Workspace,
    projector::{Folds, TABLE, backfill, row, tail},
    store::Store,
};

const PEER: &str = "peer-host";

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

pub(crate) fn core(root: &Path) -> Result<Core> {
    core_with(root, Arc::new(Silent))
}

/// A test core whose events go to `events`.
pub(crate) fn core_with(root: &Path, events: Arc<dyn Events>) -> Result<Core> {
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
    Ok(Core::new(Arc::new(state), events, Arc::new(NoopPlatform)))
}

pub(crate) fn thread(core: &Core, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        title,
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

fn bodies(core: &Core, table: &str) -> Result<BTreeMap<String, Value>> {
    let store = core.state.store.lock();
    let mut statement = store
        .conn
        .prepare(&format!("SELECT id, body FROM {table}"))?;
    let mut rows = statement.query([])?;
    let mut bodies = BTreeMap::new();
    while let Some(found) = rows.next()? {
        let body: String = found.get(1)?;
        bodies.insert(found.get(0)?, serde_json::from_str(&body)?);
    }
    Ok(bodies)
}

/// Every thread row projected in one pass: what the table must hold once
/// the projector has caught up.
fn folded(core: &Core) -> Result<BTreeMap<String, Value>> {
    let host = core.state.store.lock().host.clone();
    Ok(bodies(core, "threads")?
        .into_iter()
        .filter_map(|(id, thread)| Some((id, row(&thread, &host)?)))
        .collect())
}

fn logged(core: &Core) -> Result<i64> {
    Ok(core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM log WHERE tbl=?1",
        [TABLE],
        |row| row.get(0),
    )?)
}

/// Runs passes as the projector does until one reads no entry: a fold's
/// own rows are entries of the next pass, which writes what the thread's
/// directory row shows of them.
pub(crate) fn caught_up(core: &Core, mut after: Seq) -> Result<Seq> {
    loop {
        let (through, _, written) = tail(core, after)?;
        for thread in &written {
            crate::turn_rows::catch_up(core, thread)?;
        }
        if through == after {
            return Ok(after);
        }
        after = through;
    }
}

#[tokio::test]
async fn a_directory_row_follows_every_write_of_its_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    let kept = thread(&core, "Kept")?;
    let gone = thread(&core, "Gone")?;
    after = caught_up(&core, after)?;
    let host = core.state.store.lock().host.clone();
    let directory = bodies(&core, TABLE)?;
    assert_eq!(directory, folded(&core)?);
    assert_eq!(
        directory[&kept],
        json!({"id":kept,"host":host,"title":"Kept","placement":"active","position":directory[&kept]["position"],"warp":null,"parent":null,"status":"idle","compacting":false}),
        "a row carries what a client lists a thread with and nothing else"
    );

    core.state
        .store
        .lock()
        .patch(json!({"id":kept,"title":"Renamed","placement":"retired"}))?;
    core.state.store.lock().mark_deleted(&gone)?;
    after = caught_up(&core, after)?;
    let directory = bodies(&core, TABLE)?;
    assert_eq!(directory, folded(&core)?);
    assert_eq!(directory[&kept]["title"], "Renamed");
    assert_eq!(directory[&kept]["placement"], "retired");
    assert!(
        !directory.contains_key(&gone),
        "a deleted thread has no row"
    );

    let written = logged(&core)?;
    core.state
        .store
        .lock()
        .patch(json!({"id":kept,"draft":"a draft no client lists"}))?;
    let through = caught_up(&core, after)?;
    assert!(through > after, "the thread's write was read");
    assert_eq!(
        logged(&core)?,
        written,
        "a write that changes no directory field writes no row"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_start_repairs_rows_the_log_no_longer_explains() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mine = thread(&core, "Mine")?;
    let retired = thread(&core, "Retired")?;
    backfill(&core)?;
    let host = {
        let mut store = core.state.store.lock();
        store.patch(json!({"id":retired,"placement":"retired"}))?;
        store.conn.execute(
            "INSERT INTO threads VALUES('replica', json_object('id','replica','host',?1,'title','Theirs'))",
            [PEER],
        )?;
        store.conn.execute_batch(&format!(
            "INSERT INTO directory VALUES('restored', json_object('id','restored','host','{PEER}','title','Gone'));
            INSERT INTO directory VALUES('stale', json_object('id','stale','host',(SELECT host FROM log_self),'title','Stale'));"
        ))?;
        store.conn.execute(
            "UPDATE directory SET body=json_set(body,'$.title','Old','$.host',?2) WHERE id=?1",
            params![mine, PEER],
        )?;
        log::forget(&store.conn)?;
        store.host.clone()
    };

    let head = backfill(&core)?;
    let directory = bodies(&core, TABLE)?;
    assert_eq!(directory[&mine]["title"], "Mine");
    assert_eq!(directory[&retired]["placement"], "retired");
    assert_eq!(
        directory[&mine]["host"], host,
        "a row a restore left under the source host is this host's again"
    );
    assert!(
        !directory.contains_key("stale") && !directory.contains_key("restored"),
        "a row with no thread goes, whatever host it names"
    );
    assert!(
        !directory.contains_key("replica"),
        "another host's thread gets no row here"
    );
    assert_eq!(directory, folded(&core)?);

    let written = logged(&core)?;
    assert_eq!(backfill(&core)?, caught_up(&core, head)?);
    assert_eq!(
        logged(&core)?,
        written,
        "a second start finds nothing to write"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn an_app_tail_carries_no_directory_rows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Listed")?;
    caught_up(&core, after)?;
    let store = core.state.store.lock();
    let all = log::tail_batch(
        &store.conn,
        after,
        Scope::Owned,
        Limits {
            rows: 1_000,
            bytes: usize::MAX,
        },
    )?;
    assert!(
        all.entries
            .iter()
            .any(|entry| entry.tbl == TABLE && entry.key == id),
        "the directory row is logged as this host's own"
    );
    let app = app_batch(&store.conn, after, true)?;
    assert!(app.entries.iter().all(|entry| entry.tbl != TABLE));
    assert!(
        app.entries
            .iter()
            .any(|entry| entry.tbl == "threads" && entry.key == id)
    );
    assert!(app.through < all.through);
    let next = app_batch(&store.conn, app.through, true)?;
    assert_eq!(
        (next.entries.len(), next.through),
        (0, app.through),
        "a directory write alone gives a window no batch"
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_directory_write_leaves_a_retired_threads_change_signal_alone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core, "Retired")?;
    core.state
        .store
        .lock()
        .patch(json!({"id":id,"placement":"retired"}))?;
    let before = core.state.store.lock().retired_change_seqs()?;
    assert!(before.1.contains_key(&id));

    let head = backfill(&core)?;
    caught_up(&core, head)?;
    assert_eq!(bodies(&core, TABLE)?[&id]["placement"], "retired");
    assert_eq!(
        core.state.store.lock().retired_change_seqs()?,
        before,
        "a hub that holds the thread whole does not fetch it again"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// The log may drop its oldest entries. A tail from a cursor older than
/// the oldest kept fails and writes nothing, so `follow` compares every
/// row again; one from the oldest kept reads on.
#[tokio::test]
async fn a_tail_older_than_the_oldest_kept_entry_fails() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let dropped = thread(&core, "Its entry is dropped")?;
    let kept = thread(&core, "Its entry is kept")?;
    let oldest: i64 = {
        let store = core.state.store.lock();
        store.conn.execute(
            "DELETE FROM log WHERE seq<(SELECT min(seq) FROM log WHERE tbl='threads' AND key=?1)",
            [&kept],
        )?;
        store
            .conn
            .query_row("SELECT min(seq) FROM log", [], |row| row.get(0))?
    };
    assert!(
        oldest > after.0 + 1,
        "an entry after the cursor was dropped"
    );

    assert!(
        tail(&core, after).is_err(),
        "a tail passed over a dropped entry"
    );
    assert!(bodies(&core, TABLE)?.is_empty(), "a failed tail wrote rows");

    tail(&core, crate::log::Seq(oldest - 1))?;
    let directory = bodies(&core, TABLE)?;
    assert!(directory.contains_key(&kept) && !directory.contains_key(&dropped));
    backfill(&core)?;
    assert!(bodies(&core, TABLE)?.contains_key(&dropped));
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn a_thread_is_folded_once_a_pass_and_rests_as_its_fold_took() {
    let start = tokio::time::Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut folds = Folds::default();
    assert_eq!(folds.next(), None);
    folds.changed("long".into(), at(0));
    folds.changed("long".into(), at(0));
    folds.changed("short".into(), at(0));
    assert_eq!(folds.next(), Some(at(0)));
    assert_eq!(folds.due(at(0)), ["long", "short"]);
    assert_eq!(folds.next(), None, "nothing waits after a fold");
    folds.folded("long".into(), at(0), at(300));
    folds.folded("short".into(), at(300), at(305));

    folds.changed("long".into(), at(400));
    folds.changed("long".into(), at(600));
    folds.changed("short".into(), at(600));
    assert_eq!(folds.due(at(600)), ["short"], "a short fold rests 15 ms");
    assert_eq!(folds.next(), Some(at(1200)), "a 300 ms fold rests 900 ms");
    assert_eq!(folds.due(at(1199)), Vec::<String>::new());
    assert_eq!(folds.due(at(1200)), ["long"]);
}
