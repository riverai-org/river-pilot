//! Keeps the `turns` table in line with the items of this host's threads,
//! for `crate::projector`. `turns_through` holds, per thread, the
//! change-log seq its rows are current to and the store generation they
//! were written in. A fold reads the log and the items in one snapshot on
//! a reader connection, off the store lock, and compares the rows it
//! folds with the ones held; only the rows that differ are written, under
//! the lock for at most `WRITES` rows at a time, with a pause between
//! holds. A fold begins at the row before the first item changed since
//! the thread's position, unless an item has left its place since
//! (`ITEMS_MOVED`) or the thread has no position: then it begins at the
//! first item, because the rows no longer say where the items were. A
//! row's `shown` counts its entries other than `work`, so the newest
//! thing said in a thread is found without reading its rows of tool calls.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::{
    app::Core,
    log,
    turns::{Fold, Row},
};

/// The table of folded rows.
pub const TABLE: &str = "turns";

/// Rows written per hold of the store lock.
const WRITES: usize = 16;
/// How long a write of many rows leaves the store lock to others between
/// holds: a whole fold of a long thread is background work.
const PAUSE: Duration = Duration::from_millis(5);

/// `items_moved` counts, per thread, the items deleted or given another
/// seq or thread (`moves`), and holds the count the thread's rows were
/// last folded at (`folded`). While the two are equal, no item of the
/// thread has left its place since that fold. A thread with no row has
/// not been folded while the triggers counted, by a build that had them,
/// so its rows are not known to say where its items are. Triggers keep
/// the count, so no writer of `items` can leave it out; a row replaced by
/// `INSERT OR REPLACE` fires none, and no writer of `items` uses it.
pub(crate) const ITEMS_MOVED: &str = "
    CREATE TABLE IF NOT EXISTS items_moved(thread_id TEXT PRIMARY KEY, moves INTEGER NOT NULL, folded INTEGER NOT NULL DEFAULT 0);
    CREATE TRIGGER IF NOT EXISTS items_moved_delete AFTER DELETE ON items
        WHEN OLD.thread_id IS NOT NULL BEGIN
            INSERT INTO items_moved(thread_id,moves) VALUES(OLD.thread_id,1)
                ON CONFLICT(thread_id) DO UPDATE SET moves=moves+1; END;
    CREATE TRIGGER IF NOT EXISTS items_moved_update AFTER UPDATE OF seq, thread_id ON items
        WHEN OLD.thread_id IS NOT NULL
            AND (OLD.seq IS NOT NEW.seq OR OLD.thread_id IS NOT NEW.thread_id) BEGIN
            INSERT INTO items_moved(thread_id,moves) VALUES(OLD.thread_id,1)
                ON CONFLICT(thread_id) DO UPDATE SET moves=moves+1; END;

    -- Older folds counted hidden thoughts, showed thread-to-thread requests
    -- and folded created plans into work. Invalidate only the positions
    -- once per change, leaving the projector to refold live threads and
    -- readers to refold retired threads on demand.
    UPDATE turns_through SET generation=''
        WHERE NOT EXISTS(SELECT 1 FROM maintenance WHERE task='turns_visible_events');
    INSERT OR IGNORE INTO maintenance(task,through,done) VALUES('turns_visible_events',0,1);
    UPDATE turns_through SET generation=''
        WHERE NOT EXISTS(SELECT 1 FROM maintenance WHERE task='turns_shown_like_updates');
    INSERT OR IGNORE INTO maintenance(task,through,done) VALUES('turns_shown_like_updates',0,1);";

/// What a fold read its thread at: the log's head and the thread's
/// `items_moved.moves`.
#[derive(Clone, Copy)]
pub(crate) struct At {
    through: log::Seq,
    moves: i64,
}

pub(crate) enum Change {
    Put(Row),
    Delete(i64),
}

/// One fold at a time: the projector and a reader's first `turns` call
/// may both ask for the same thread.
pub(crate) static FOLDING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[derive(Default)]
struct CatchUpQueue {
    /// Distinct threads queued for background `catch_up`, in FIFO order.
    pending: VecDeque<String>,
    /// Deduplication set matching the contents of `pending`.
    queued: HashSet<String>,
    /// Whether a single blocking worker is currently draining this store's queue.
    running: bool,
}

/// Per-store bounded background `catch_up` dispatcher for non-blocking
/// `pull("turns")` reads: at most one blocking worker per store drains queued
/// threads in FIFO order (since `fold()` serializes on `FOLDING` anyway), so
/// large `threadIds` batches and rapid clicks never flood Tokio's blocking pool.
static CATCH_UP_QUEUES: LazyLock<parking_lot::Mutex<HashMap<usize, CatchUpQueue>>> =
    LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

#[cfg(test)]
type BackgroundCatchUpObserver = Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(test)]
static TEST_BG_OBSERVERS: LazyLock<parking_lot::Mutex<HashMap<usize, BackgroundCatchUpObserver>>> =
    LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

#[cfg(test)]
pub(crate) fn set_test_background_catch_up_observer(
    core: &Core,
    observer: Option<BackgroundCatchUpObserver>,
) {
    let key = Arc::as_ptr(&core.state) as usize;
    let mut observers = TEST_BG_OBSERVERS.lock();
    match observer {
        Some(observer) => {
            observers.insert(key, observer);
        }
        None => {
            observers.remove(&key);
        }
    }
}

struct DispatcherGuard {
    state_key: usize,
    active: bool,
}

impl Drop for DispatcherGuard {
    fn drop(&mut self) {
        if self.active {
            CATCH_UP_QUEUES.lock().remove(&self.state_key);
        }
    }
}

/// Queues an asynchronous `catch_up` for `thread` behind a single per-store
/// background worker, coalescing duplicate requests for the same thread and
/// bounding blocking-pool usage across distinct threads to one worker.
pub(crate) fn schedule_catch_up(core: &Core, thread: &str) {
    if core.state.agent.shutting_down() {
        return;
    }
    let state_key = Arc::as_ptr(&core.state) as usize;
    let should_spawn = {
        let mut queues = CATCH_UP_QUEUES.lock();
        let queue = queues.entry(state_key).or_default();
        if queue.queued.insert(thread.to_owned()) {
            queue.pending.push_back(thread.to_owned());
        }
        if queue.running {
            false
        } else {
            queue.running = true;
            true
        }
    };
    if !should_spawn {
        return;
    }
    let worker = core.clone();
    core.runtime().spawn_blocking(move || {
        let mut guard = DispatcherGuard {
            state_key,
            active: true,
        };
        loop {
            let next = {
                let mut queues = CATCH_UP_QUEUES.lock();
                if worker.state.agent.shutting_down() {
                    queues.remove(&state_key);
                    guard.active = false;
                    return;
                }
                let Some(queue) = queues.get_mut(&state_key) else {
                    guard.active = false;
                    return;
                };
                match queue.pending.pop_front() {
                    Some(thread_id) => {
                        queue.queued.remove(&thread_id);
                        thread_id
                    }
                    None => {
                        queues.remove(&state_key);
                        guard.active = false;
                        return;
                    }
                }
            };
            #[cfg(test)]
            if let Some(observer) = TEST_BG_OBSERVERS.lock().get(&state_key).cloned() {
                observer(&next);
            }
            if let Err(error) = catch_up(&worker, &next) {
                if worker.state.agent.shutting_down() {
                    debug!(
                        thread = %next,
                        error = format!("{error:#}"),
                        "background turn catch-up stopped during shutdown"
                    );
                    let mut queues = CATCH_UP_QUEUES.lock();
                    queues.remove(&state_key);
                    guard.active = false;
                    return;
                }
                warn!(
                    thread = %next,
                    error = format!("{error:#}"),
                    "background turn catch-up failed"
                );
            }
        }
    });
}

/// Whether `thread` is listed and its `turns` rows are behind its items,
/// checked with bounded index lookups (stopping at the first changed item
/// rather than scanning all changed items to compute a refold starting seq).
pub(crate) fn is_stale(conn: &Connection, thread: &str, through: log::Seq) -> Result<bool> {
    let (listed, moves, folded): (bool, Option<i64>, Option<i64>) = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM directory WHERE id=?1),
            (SELECT moves FROM items_moved WHERE thread_id=?1),
            (SELECT folded FROM items_moved WHERE thread_id=?1)",
        [thread],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if !listed {
        return Ok(false);
    }
    let in_place = moves.is_some() && moves == folded;
    let Some(position) = position(conn, thread)?.filter(|_| in_place) else {
        return Ok(true);
    };
    if crate::fork::inheritance_cleared_after_conn(conn, thread, position)? {
        return Ok(true);
    }
    for (ancestor_id, cutoff, _) in crate::fork::inherited_chain_conn(conn, thread)? {
        if crate::fork::ancestor_inherited_item_changed_conn(
            conn,
            &ancestor_id,
            position,
            through.0,
            cutoff,
        )? {
            return Ok(true);
        }
    }
    let changed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM log
            WHERE thread_id=?1 AND tbl='items' AND seq>?2 AND seq<=?3)",
        params![thread, position, through.0],
        |row| row.get(0),
    )?;
    Ok(changed)
}

/// The log seq `thread`'s rows are current to, or `None` for a thread not
/// folded in this store generation.
pub(crate) fn position(conn: &Connection, thread: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT through FROM turns_through
                WHERE thread_id=?1 AND generation=(SELECT generation FROM log_self)",
            [thread],
            |row| row.get(0),
        )
        .optional()?)
}

/// Brings `thread`'s rows in line with its items. Returns how many rows
/// it wrote or deleted.
pub(crate) fn catch_up(core: &Core, thread: &str) -> Result<usize> {
    fold(core, thread, || std::thread::sleep(PAUSE))
}

/// `catch_up`, with what to do between two holds of its write.
pub(crate) fn fold(core: &Core, thread: &str, pause: impl FnMut()) -> Result<usize> {
    let _folding = FOLDING.lock();
    let Some((changes, at)) = pending(core, thread)? else {
        return Ok(0);
    };
    write(core, thread, &changes, at, pause)?;
    Ok(changes.len())
}

/// The rows to write for `thread` and what they are current to; `None`
/// when it is current. Every read is of one snapshot, so the items folded
/// are exactly the ones the log describes up to that seq: an item changed
/// since is found by the next fold, not half seen by this one.
pub(crate) fn pending(core: &Core, thread: &str) -> Result<Option<(Vec<Change>, At)>> {
    let reader = core.state.reader.lock();
    let snapshot = reader.conn.unchecked_transaction()?;
    let through = log::head(&snapshot)?;
    let Some((from, moves)) = stale(&snapshot, thread, through)? else {
        return Ok(None);
    };
    let changes = refold(&snapshot, thread, from)?;
    Ok(Some((changes, At { through, moves })))
}

/// The seq to fold `thread` from and its `items_moved.moves`, or `None`
/// when it has no directory row (it is not this host's, or is deleted),
/// or when no item has left its place since its rows were folded and the
/// log holds no item change after its position. A thread with no position
/// in this generation is folded from its first item. So is one with an
/// item that left its place since the last fold, or with no `items_moved`
/// row: the rows no longer say, or are not known to say, where its items
/// are. Otherwise every change since the position is an
/// item written at a seq it still has, and the fold begins at the last
/// row that starts before the first of them.
pub(crate) fn stale(
    conn: &Connection,
    thread: &str,
    through: log::Seq,
) -> Result<Option<(i64, i64)>> {
    let (listed, moves, folded): (bool, Option<i64>, Option<i64>) = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM directory WHERE id=?1),
            (SELECT moves FROM items_moved WHERE thread_id=?1),
            (SELECT folded FROM items_moved WHERE thread_id=?1)",
        [thread],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if !listed {
        return Ok(None);
    }
    let in_place = moves.is_some() && moves == folded;
    let moves = moves.unwrap_or(0);
    let Some(position) = position(conn, thread)?.filter(|_| in_place) else {
        return Ok(Some((i64::MIN, moves)));
    };
    // Visibility/deletion/host changes and materializations invalidate turns
    // transactionally via `invalidate_inherited_turns_conn` (clearing
    // `turns_through`, bumping `items_moved.moves`, and recording
    // `fork_inheritance_cleared`). Only check durable invalidation watermarks
    // and pre-cutoff ancestor item edits/deletions here so routine parent
    // activity never triggers full inherited refolds.
    if crate::fork::inheritance_cleared_after_conn(conn, thread, position)? {
        return Ok(Some((i64::MIN, moves)));
    }
    for (ancestor_id, cutoff, _) in crate::fork::inherited_chain_conn(conn, thread)? {
        if crate::fork::ancestor_inherited_item_changed_conn(
            conn,
            &ancestor_id,
            position,
            through.0,
            cutoff,
        )? {
            return Ok(Some((i64::MIN, moves)));
        }
    }
    let (changed, found, first): (i64, i64, Option<i64>) = conn.query_row(
        "SELECT count(*), count(items.seq), min(items.seq) FROM (
                SELECT DISTINCT json_extract(key,'$[1]') AS id FROM log
                    WHERE thread_id=?1 AND tbl='items' AND seq>?2 AND seq<=?3) AS changed
            LEFT JOIN items ON items.thread_id=?1 AND items.id=changed.id",
        params![thread, position, through.0],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if changed == 0 {
        return Ok(None);
    }
    let Some(first) = first.filter(|_| found == changed) else {
        return Ok(Some((i64::MIN, moves)));
    };
    let from: Option<i64> = conn.query_row(
        "SELECT max(seq) FROM turns WHERE thread_id=?1 AND seq<?2",
        params![thread, first],
        |row| row.get(0),
    )?;
    Ok(Some((from.unwrap_or(i64::MIN), moves)))
}

/// Folds `thread`'s items from seq `from` and compares the rows with the
/// ones held from there.
fn refold(conn: &Connection, thread: &str, from: i64) -> Result<Vec<Change>> {
    let mut fold = Fold::default();
    let mut rows = Vec::new();
    for (ancestor_id, upper, nearer_ids) in crate::fork::inherited_chain_conn(conn, thread)? {
        if upper <= from {
            continue;
        }
        let nearer_json = serde_json::to_string(&nearer_ids)?;
        let mut read = conn.prepare_cached(
            "SELECT seq, id, iif(
                json_valid(body),
                json_set(
                    json_remove(body,'$.request','$.tool.output'),
                    '$.threadId',?4,
                    '$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?1),
                    '$.state',CASE WHEN json_extract(body,'$.state') IN ('running','pending')
                        THEN 'resolved' ELSE json_extract(body,'$.state') END
                ),
                'null'
             )
             FROM items
             WHERE thread_id=?1 AND seq>=?2 AND seq<?3
               AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                 OR json_extract(body,'$.notification')=1)
               AND NOT EXISTS(
                   SELECT 1 FROM json_each(?5) AS n
                   JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                     AND own.id=items.id
                     AND own.seq<json_extract(n.value,'$[1]')
               )
             ORDER BY seq",
        )?;
        let mut items = read.query(params![&ancestor_id, from, upper, thread, nearer_json])?;
        while let Some(row) = items.next()? {
            let (seq, id, body): (i64, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            let item = serde_json::from_str(&body)
                .with_context(|| format!("decoding inherited item {id} of thread {thread}"))?;
            rows.extend(fold.push(seq, item));
        }
    }
    {
        let mut read = conn.prepare_cached(
            // A created document's output is its card (`turns::created_document`).
            "SELECT seq, id, iif(json_valid(body),
                    iif(json_extract(body,'$.tool.name') IN ('create_plan','create_brief'),
                        body,json_remove(body,'$.tool.output')),'null')
                FROM items WHERE thread_id=?1 AND seq>=?2 ORDER BY seq",
        )?;
        let mut items = read.query(params![thread, from])?;
        while let Some(row) = items.next()? {
            let (seq, id, body): (i64, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            let mut item = serde_json::from_str(&body)
                .with_context(|| format!("decoding item {id} of thread {thread}"))?;
            // A notification stored without its needs shows the ones it declared,
            // as every read of it does, so a refold keeps them.
            crate::store::with_needs(conn, thread, &mut item)?;
            rows.extend(fold.push(seq, item));
        }
    }
    rows.extend(fold.finish());
    let mut held: BTreeMap<i64, Row> = conn
        .prepare_cached(
            "SELECT seq, through, items, body FROM turns WHERE thread_id=?1 AND seq>=?2",
        )?
        .query_map(params![thread, from], |row| {
            let row = Row {
                seq: row.get(0)?,
                through: row.get(1)?,
                items: row.get(2)?,
                body: row.get(3)?,
            };
            Ok((row.seq, row))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut changes = Vec::new();
    for row in rows {
        if held.remove(&row.seq).as_ref() != Some(&row) {
            changes.push(Change::Put(row));
        }
    }
    changes.extend(held.into_keys().map(Change::Delete));
    Ok(changes)
}

/// Writes `changes` at most `WRITES` to a hold. Several holds clear the
/// position with the first and set it with the last: between them rows of
/// two folds stand side by side, and a reader that finds no position
/// waits for the fold (`crate::sync::turns`). A write cut short leaves
/// the thread with rows and no position, and a start folds it (`behind`).
fn write(
    core: &Core,
    thread: &str,
    changes: &[Change],
    at: At,
    mut pause: impl FnMut(),
) -> Result<()> {
    let mut chunks = changes.chunks(WRITES).peekable();
    let mut clear = chunks.len() > 1;
    loop {
        let chunk = chunks.next().unwrap_or_default();
        let last = chunks.peek().is_none();
        if !hold_guarded(
            core,
            thread,
            chunk,
            clear,
            last.then_some(at),
            Some(at.moves),
        )? {
            return Ok(());
        }
        if last {
            return Ok(());
        }
        clear = false;
        pause();
    }
}

/// One hold of the store lock: `chunk`, and the position cleared or set.
#[cfg(test)]
pub(crate) fn hold(
    core: &Core,
    thread: &str,
    chunk: &[Change],
    clear: bool,
    set: Option<At>,
) -> Result<()> {
    let expected = set.map(|at| at.moves);
    let _ = hold_guarded(core, thread, chunk, clear, set, expected)?;
    Ok(())
}

fn hold_guarded(
    core: &Core,
    thread: &str,
    chunk: &[Change],
    clear: bool,
    set: Option<At>,
    expected_moves: Option<i64>,
) -> Result<bool> {
    core.state
        .store
        .lock_fair(|store| -> Result<bool> {
            let tx = store.conn.transaction()?;
            if let Some(expected) = expected_moves {
                let current_moves: i64 = tx.query_row(
                    "SELECT coalesce((SELECT moves FROM items_moved WHERE thread_id=?1), 0)",
                    [thread],
                    |row| row.get(0),
                )?;
                if current_moves != expected {
                    // An item move or inheritance invalidation ran while this
                    // fold was in flight; discard stale rows and leave
                    // `turns_through` cleared so the next fold starts fresh.
                    tx.execute("DELETE FROM turns_through WHERE thread_id=?1", [thread])?;
                    tx.commit()?;
                    return Ok(false);
                }
            }
            for change in chunk {
                match change {
                    Change::Put(row) => tx
                        .prepare_cached(
                            "INSERT INTO turns(thread_id,seq,through,items,shown,body)
                                VALUES(?1,?2,?3,?4,(
                                    SELECT count(*) FROM json_each(?5,'$.entries')
                                        WHERE json_extract(value,'$.kind') IS NOT 'work'),?5)
                                ON CONFLICT(thread_id,seq) DO UPDATE SET
                                    through=excluded.through, items=excluded.items,
                                    shown=excluded.shown, body=excluded.body",
                        )?
                        .execute(params![thread, row.seq, row.through, row.items, row.body])?,
                    Change::Delete(seq) => tx
                        .prepare_cached("DELETE FROM turns WHERE thread_id=?1 AND seq=?2")?
                        .execute(params![thread, seq])?,
                };
            }
            if clear {
                tx.execute("DELETE FROM turns_through WHERE thread_id=?1", [thread])?;
            }
            if let Some(at) = set {
                tx.execute(
                    "INSERT INTO turns_through(thread_id,through,generation)
                        VALUES(?1,?2,(SELECT generation FROM log_self))
                        ON CONFLICT(thread_id) DO UPDATE SET
                            through=excluded.through, generation=excluded.generation",
                    params![thread, at.through.0],
                )?;
                tx.execute(
                    "INSERT INTO items_moved(thread_id,moves,folded) VALUES(?1,?2,?2)
                        ON CONFLICT(thread_id) DO UPDATE SET folded=excluded.folded",
                    params![thread, at.moves],
                )?;
            }
            tx.commit()?;
            Ok(true)
        })
        .with_context(|| format!("writing the turns of thread {thread}"))
}

/// Removes every row of `thread` and its position, after any fold of it
/// that is under way: a fold that began while the thread was listed
/// writes its rows before this removes them, not after.
pub(crate) fn forget(core: &Core, thread: &str) -> Result<()> {
    let _folding = FOLDING.lock();
    core.state.store.lock_fair(|store| {
        store
            .conn
            .execute("DELETE FROM turns_through WHERE thread_id=?1", [thread])?;
        store
            .conn
            .execute("DELETE FROM items_moved WHERE thread_id=?1", [thread])
    })?;
    loop {
        let gone = core.state.store.lock_fair(|store| {
            store.conn.execute(
                "DELETE FROM turns WHERE thread_id=?1 AND seq IN (
                    SELECT seq FROM turns WHERE thread_id=?1 LIMIT ?2)",
                params![thread, WRITES as i64],
            )
        })?;
        if gone < WRITES {
            return Ok(());
        }
        std::thread::sleep(PAUSE);
    }
}

const OURS: &str = "SELECT id FROM threads
    WHERE json_extract(body,'$.host')=?1 AND coalesce(json_extract(body,'$.deleted'),0)=0";

/// The threads with rows or a position and no thread of this host left
/// to fold: a start forgets them.
pub(crate) fn orphans(conn: &Connection, host: &str) -> Result<Vec<String>> {
    Ok(conn
        .prepare(&format!(
            "SELECT thread_id FROM turns_through WHERE thread_id NOT IN ({OURS})
            UNION SELECT DISTINCT thread_id FROM turns WHERE thread_id NOT IN ({OURS})"
        ))?
        .query_map([host], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The threads a start brings up to date, live ones first: each thread
/// that is not retired and has no position in this generation, each
/// thread with a logged item change after its position, and each thread
/// with rows and no position of any generation, retired or not: a write
/// of its rows was cut short between two holds.
pub(crate) fn behind(conn: &Connection, host: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = conn
        .prepare(&format!(
            "SELECT id FROM (
                SELECT id, coalesce(json_extract(body,'$.placement')='retired',0) AS retired, (
                    SELECT through FROM turns_through WHERE thread_id=threads.id
                        AND generation=(SELECT generation FROM log_self)) AS through
                FROM threads WHERE id IN ({OURS}))
            WHERE (through IS NULL AND NOT retired) OR EXISTS(
                SELECT 1 FROM log WHERE log.thread_id=id AND log.tbl='items' AND log.seq>through)
                OR (EXISTS(SELECT 1 FROM turns WHERE thread_id=id)
                    AND NOT EXISTS(SELECT 1 FROM turns_through WHERE thread_id=id))
            ORDER BY retired"
        ))?
        .query_map([host], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    // Also recover any owned inherited fork whose own thread row or any raw
    // ancestor had a logged change after its `turns_through` cursor.
    let has_inheritance: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance')",
        [],
        |row| row.get(0),
    )?;
    if has_inheritance {
        let mut seen: std::collections::HashSet<String> = out.iter().cloned().collect();
        let candidates: Vec<(String, i64)> = conn
            .prepare(&format!(
                "SELECT f.thread_id, tt.through
                 FROM fork_inheritance f
                 JOIN turns_through tt ON tt.thread_id=f.thread_id
                   AND tt.generation=(SELECT generation FROM log_self)
                 WHERE f.thread_id IN ({OURS})"
            ))?
            .query_map([host], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let head = log::head(conn)?.0;
        for (tid, through) in candidates {
            if seen.contains(&tid) {
                continue;
            }
            let mut needs_refold =
                crate::fork::inheritance_cleared_after_conn(conn, &tid, through)?;
            if !needs_refold {
                for (ancestor_id, cutoff, _) in crate::fork::inherited_chain_conn(conn, &tid)? {
                    if crate::fork::ancestor_inherited_item_changed_conn(
                        conn,
                        &ancestor_id,
                        through,
                        head,
                        cutoff,
                    )? {
                        needs_refold = true;
                        break;
                    }
                }
            }
            if needs_refold && seen.insert(tid.clone()) {
                out.push(tid);
            }
        }
    }
    Ok(out)
}

/// The bytes of text a thread list shows of an entry.
const PREVIEW: usize = 160;

/// What a thread list shows of a thread's conversation, from its turns:
/// the newest entry a row shows, as its `seq`, `kind`, `at` and the first
/// `PREVIEW` bytes of its `text`; and, when the newest entry of all is
/// work, the time that run of work started, as `since`. A run of work
/// spans rows: it starts after the newest entry shown.
pub(crate) fn summary(conn: &Connection, thread: &str) -> Result<(Option<Value>, Option<Value>)> {
    let row = |which: &str, seq: i64| -> Result<Option<(i64, Vec<Value>)>> {
        let found: Option<(i64, String)> = conn
            .prepare_cached(&format!(
                "SELECT seq, body FROM turns WHERE thread_id=?1 AND {which} LIMIT 1"
            ))?
            .query_row(params![thread, seq], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        let Some((seq, body)) = found else {
            return Ok(None);
        };
        let mut row: Value = serde_json::from_str(&body)?;
        let entries = row["entries"].as_array_mut().map(std::mem::take);
        Ok(Some((seq, entries.unwrap_or_default())))
    };
    let work = |entry: Option<&Value>| entry.filter(|entry| entry["kind"] == "work").cloned();
    let (after, shown) =
        row("shown>0 AND seq>=?2 ORDER BY seq DESC", i64::MIN)?.unwrap_or((i64::MIN, Vec::new()));
    // A row can hold no entry, when every item it counts is an assistant item that said nothing: the run of work is in the first row after `shown` that holds one.
    let run = match work(shown.last()) {
        Some(run) => Some(run),
        None => row(
            "seq>?2 AND json_array_length(body,'$.entries')>0 ORDER BY seq",
            after,
        )?
        .and_then(|(_, run)| work(run.first())),
    };
    let working = run.map(|run| json!({"since": run["startAt"]}));
    let last = shown
        .into_iter()
        .rfind(|entry| entry["kind"] != "work")
        .map(|entry| {
            let text = entry["text"].as_str().unwrap_or_default();
            let end = text.floor_char_boundary(text.len().min(PREVIEW));
            json!({"seq": entry["seq"], "kind": entry["kind"], "at": entry["at"], "text": text[..end]})
        });
    Ok((last, working))
}
