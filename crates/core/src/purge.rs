//! Removes a deleted thread's rows in short batches, each under one hold of
//! the store lock, then its capture and archive directories. The thread row
//! stays, retired and emptied. `purged_threads`, kept on each host and never
//! replicated, records that this host finished; a purge that stopped part
//! way resumes from the background task each startup spawns.
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::json;
use tracing::{debug, error, info};

use crate::{
    app::Core,
    store::{Store, rows},
};

/// The most rows one batch deletes.
pub const BATCH_ROWS: i64 = 500;
/// The most bytes one batch deletes, unless its one row is larger.
pub const BATCH_BYTES: i64 = 1 << 20;
/// How long one batch deletes rows before it commits what it has, so a
/// table with costly deletes (the transcript's search index) still holds
/// the store lock only briefly.
pub const BATCH_TIME: Duration = Duration::from_millis(20);

#[cfg(test)]
thread_local! {
    /// Replaces `BATCH_TIME` for purges run on this thread, so a test can
    /// make each batch's size depend on rows and bytes alone.
    pub(crate) static BATCH_TIME_ON_THIS_THREAD: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

fn batch_time() -> Duration {
    #[cfg(test)]
    if let Some(time) = BATCH_TIME_ON_THIS_THREAD.get() {
        return time;
    }
    BATCH_TIME
}

/// One kind of row a deleted thread leaves, and how a batch finds it. Each
/// lookup goes through an index on the thread, its parent, or the caller,
/// so a batch reads only the rows it deletes; `ReportsTo` alone scans the
/// threads table, one row per thread.
enum Owned {
    /// Rows of `table` whose `key` column names the thread.
    Keyed {
        table: &'static str,
        key: &'static str,
        bytes: &'static str,
    },
    /// The thread's `parent` rows, each after its `child` revisions.
    Parented {
        parent: &'static str,
        child: &'static str,
    },
    /// The thread's Needs-you rows, each with its completion and memory card.
    Decisions,
    /// `reports_to` on threads this host owns.
    ReportsTo,
    /// Requests the thread opened on threads this host owns.
    Opened,
}

const BODY: &str = "length(CAST(body AS BLOB))";

const fn keyed(table: &'static str, key: &'static str, bytes: &'static str) -> Owned {
    Owned::Keyed { table, key, bytes }
}

/// Everything a deleted thread leaves, in the order it is purged.
const OWNED: &[Owned] = &[
    Owned::Parented {
        parent: "artifacts",
        child: "artifact_revisions",
    },
    Owned::Parented {
        parent: "milestones",
        child: "milestone_revisions",
    },
    Owned::Decisions,
    keyed("prs", "thread_id", BODY),
    keyed("events", "thread_id", BODY),
    keyed("events_archive_segments", "thread_id", "stored"),
    keyed("events_archive_threads", "thread_id", "8"),
    keyed(
        "thread_edit_files",
        "thread_id",
        "length(CAST(path AS BLOB))",
    ),
    keyed("thread_skills", "thread_id", "length(CAST(path AS BLOB))"),
    keyed(
        "thread_stats",
        "thread_id",
        "coalesce(length(CAST(usage_latest AS BLOB)),0)+coalesce(length(CAST(usage_measured AS BLOB)),0)+coalesce(length(CAST(context AS BLOB)),0)+coalesce(length(CAST(head AS BLOB)),0)",
    ),
    keyed("items", "thread_id", BODY),
    keyed(
        "thread_latest_items",
        "thread_id",
        "length(CAST(kind AS BLOB))+length(CAST(item_id AS BLOB))",
    ),
    keyed(
        "thread_unread_items",
        "thread_id",
        "length(CAST(item_id AS BLOB))",
    ),
    keyed(
        "thread_answers_items",
        "thread_id",
        "length(CAST(item_id AS BLOB))+length(CAST(kind AS BLOB))+coalesce(length(CAST(paired_user_id AS BLOB)),0)+coalesce(length(CAST(extra_paired_ids AS BLOB)),0)",
    ),
    keyed(
        "thread_answers_through",
        "thread_id",
        "length(CAST(generation AS BLOB))",
    ),
    keyed(
        "journal",
        "thread_id",
        "length(CAST(text AS BLOB))+length(CAST(data AS BLOB))",
    ),
    keyed("workspaces", "thread_id", BODY),
    keyed("queued_messages", "thread_id", BODY),
    keyed("requests", "thread_id", BODY),
    keyed("peer_inbox", "recipient", BODY),
    keyed("watches", "subscriber", "0"),
    keyed("watch_sent", "subscriber", "0"),
    keyed("team_conversations", "thread_id", "0"),
    keyed("memory_dream_read", "thread_id", BODY),
    keyed("brief_links", "thread_id", "length(CAST(card AS BLOB))"),
    keyed(
        "image_captures",
        "thread_id",
        "length(CAST(ref_path AS BLOB))+length(CAST(canonical_path AS BLOB))+length(CAST(capture_name AS BLOB))",
    ),
    Owned::ReportsTo,
    Owned::Opened,
];

/// Starts a background purge of every deleted thread this host has not
/// purged yet. A purge already running for one of them is harmless: every
/// step deletes only what is left.
pub fn spawn(core: &Core) {
    let worker = core.clone();
    core.runtime().spawn(async move {
        let joined = tokio::task::spawn_blocking(move || resume(&worker)).await;
        if let Err(error) = joined.context("Joining the deleted-thread purge") {
            error!(error = format!("{error:#}"), "purging deleted threads");
        }
    });
}

fn resume(core: &Core) {
    let pending = pending(&core.state.store.lock());
    let pending = match pending {
        Ok(pending) => pending,
        Err(error) => {
            error!(
                error = format!("{error:#}"),
                "listing deleted threads to purge"
            );
            return;
        }
    };
    for id in pending {
        if let Err(error) = purge(core, &id, usize::MAX) {
            error!(thread = %id, error = format!("{error:#}"), "purging a deleted thread");
        }
    }
}

/// Deleted threads whose rows this host has not finished purging.
pub fn pending(store: &Store) -> Result<Vec<String>> {
    Ok(rows(
        &store.conn,
        "SELECT json_quote(id) FROM threads INDEXED BY threads_deleted
            WHERE json_extract(body,'$.deleted')=1
            AND id NOT IN (SELECT thread_id FROM purged_threads)",
        [],
    )?
    .into_iter()
    .filter_map(|id| id.as_str().map(str::to_owned))
    .collect())
}

/// Purges deleted thread `id` on this host, deleting at most `budget`
/// batches. True once every row and file is gone and the purge recorded.
pub fn purge(core: &Core, id: &str, budget: usize) -> Result<bool> {
    uuid::Uuid::parse_str(id)
        .with_context(|| format!("Refusing to purge thread {id:?}: its id is not a UUID"))?;
    let started = Instant::now();
    core.state
        .store
        .lock_fair(|store| drop_vacated_warps(store, id))?;
    let mut batches = 0;
    let mut longest = Duration::ZERO;
    let mut touched = Vec::new();
    for owned in OWNED {
        loop {
            if batches == budget {
                debug!(thread = %id, batches, "stopped a purge at its budget");
                return Ok(false);
            }
            let held = Instant::now();
            let removed = core
                .state
                .store
                .lock_fair(|store| batch(store, owned, id, &mut touched))
                .with_context(|| format!("Purging {} of deleted thread {id}", owned.name()))?;
            longest = longest.max(held.elapsed());
            if removed == 0 {
                break;
            }
            batches += 1;
        }
    }
    touched.sort();
    touched.dedup();
    for thread in &touched {
        crate::queue::emit(core, thread)?;
    }
    crate::needs_human::emit(core)?;
    remove_captures(core, id)?;
    crate::agent::sweep_tmpdirs(core);
    {
        let mut archiver = core.state.archiver.lock();
        let directory = archiver.forget_thread_archive(id);
        remove_dir(&directory)?;
    }
    crate::modules::on_thread_purged(&core.state.root, id)?;
    crate::team_sharing::on_thread_purged(&core.state.root, id)?;
    crate::team_sharing::rpcs::sync_share_fence(core)?;
    crate::phones::configure(core);
    crate::artifact_shares::on_thread_purged(core, id)?;
    crate::pr_poller::pollers().forget_caller(id);
    {
        let store = core.state.store.lock();
        crate::store::atomically_conn(&store.conn, "purge_mark", |conn| {
            conn.execute(
                "DELETE FROM peer_outbox
                 WHERE json_extract(body,'$.recipient')=?1
                    OR json_extract(body,'$.subscriber')=?1",
                [id],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO purged_threads(thread_id) VALUES(?1)",
                [id],
            )?;
            crate::store::sync_flag_schema_version_conn(conn)
        })?;
        crate::store::clear_flagged_thread(&store.host, id);
    }
    info!(
        thread = %id,
        batches,
        longest_hold_ms = longest.as_millis(),
        ms = started.elapsed().as_millis(),
        "purged a deleted thread"
    );
    Ok(true)
}

impl Owned {
    fn name(&self) -> &'static str {
        match self {
            Owned::Keyed { table, .. } => table,
            Owned::Parented { parent, .. } => parent,
            Owned::Decisions => "human_decisions",
            Owned::ReportsTo => "reports_to",
            Owned::Opened => "requests opened",
        }
    }
}

/// Deletes one batch of `owned` for deleted thread `id`, in one
/// transaction: at most `BATCH_ROWS` rows and `BATCH_BYTES` bytes, or one
/// larger row alone, and no more rows once `BATCH_TIME` has passed. Returns how many rows it changed, and adds to
/// `touched` the other threads whose rows it changed.
fn batch(store: &mut Store, owned: &Owned, id: &str, touched: &mut Vec<String>) -> Result<usize> {
    if !store.deleted(id)? {
        bail!("Thread {id} is not deleted; refusing to purge it");
    }
    let host = store.host.clone();
    let tx = store.conn.write_transaction()?;
    let changed = match owned {
        Owned::Keyed { table, key, bytes } => {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(0);
            }
            let picked = pick(
                &tx,
                &format!("SELECT rowid,{bytes} FROM {table} WHERE {key}=?1 LIMIT {BATCH_ROWS}"),
                [id],
            )?;
            delete(&tx, table, &picked)?
        }
        Owned::Parented { parent, child } => {
            let Some(row) = tx
                .query_row(
                    &format!("SELECT id FROM {parent} WHERE thread_id=?1 LIMIT 1"),
                    [id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            else {
                return Ok(0);
            };
            let picked = pick(
                &tx,
                &format!("SELECT rowid,{BODY} FROM {child} WHERE id=?1 LIMIT {BATCH_ROWS}"),
                [&row],
            )?;
            if picked.is_empty() {
                tx.execute(&format!("DELETE FROM {parent} WHERE id=?1"), [&row])?
            } else {
                delete(&tx, child, &picked)?
            }
        }
        Owned::Decisions => {
            let picked = pick(
                &tx,
                &format!(
                    "SELECT rowid,{BODY} FROM human_decisions WHERE thread_id=?1 LIMIT {BATCH_ROWS}"
                ),
                [id],
            )?;
            let needs =
                "(SELECT id FROM human_decisions WHERE rowid IN (SELECT value FROM json_each(?1)))";
            let rowids = json!(picked).to_string();
            tx.execute(
                &format!("DELETE FROM completed_needs WHERE id IN {needs}"),
                [&rowids],
            )?;
            tx.execute(
                &format!("DELETE FROM memory_proposal_cards WHERE need_id IN {needs}"),
                [&rowids],
            )?;
            delete(&tx, "human_decisions", &picked)?
        }
        Owned::ReportsTo => {
            let picked = pick(
                &tx,
                &format!(
                    "SELECT rowid,{BODY} FROM threads WHERE json_extract(body,'$.reportsTo')=?1 AND json_extract(body,'$.host')=?2 LIMIT {BATCH_ROWS}"
                ),
                params![id, host],
            )?;
            let mut clear = tx.prepare_cached(
                "UPDATE threads SET body=json_remove(body,'$.reportsTo') WHERE rowid=?1 RETURNING id",
            )?;
            each(&picked, |rowid| {
                let cleared: String = clear.query_row([rowid], |row| row.get(0))?;
                touched.push(cleared);
                Ok(1)
            })?
        }
        Owned::Opened => {
            let picked = pick(
                &tx,
                &format!(
                    "SELECT r.rowid,length(CAST(r.body AS BLOB))+coalesce((SELECT length(CAST(q.body AS BLOB)) FROM queued_messages q WHERE q.id=r.id),0)
                    FROM requests r INDEXED BY requests_outstanding_peers
                    WHERE json_extract(r.body,'$.caller.kind')='thread' AND json_extract(r.body,'$.caller.thread')=?1
                    AND json_extract(r.body,'$.state')!='completed'
                    AND EXISTS(SELECT 1 FROM threads t WHERE t.id=r.thread_id AND json_extract(t.body,'$.host')=?2)
                    AND NOT EXISTS(SELECT 1 FROM queued_messages q WHERE q.id=r.id AND json_extract(q.body,'$.state')='sending')
                    LIMIT {BATCH_ROWS}"
                ),
                params![id, host],
            )?;
            let mut complete = tx.prepare_cached(
                "UPDATE requests SET body=json_set(body,'$.state','completed','$.deliveryError','caller deleted') WHERE rowid=?1 RETURNING id,thread_id",
            )?;
            let mut dequeue = tx.prepare_cached("DELETE FROM queued_messages WHERE id=?1")?;
            each(&picked, |rowid| {
                let (request, recipient): (String, String) =
                    complete.query_row([rowid], |row| Ok((row.get(0)?, row.get(1)?)))?;
                dequeue.execute([&request])?;
                touched.push(recipient);
                Ok(1)
            })?
        }
    };
    tx.commit()?;
    Ok(changed)
}

/// Of the `(rowid, bytes)` rows `sql` finds for `key`, the first ones that
/// fit in `BATCH_BYTES`, or the first alone when it is larger.
fn pick(conn: &rusqlite::Connection, sql: &str, key: impl rusqlite::Params) -> Result<Vec<i64>> {
    let mut statement = conn.prepare_cached(sql)?;
    let mut found = statement.query(key)?;
    let mut picked = Vec::new();
    let mut bytes = 0;
    while let Some(row) = found.next()? {
        let size: i64 = row.get(1)?;
        if !picked.is_empty() && bytes + size > BATCH_BYTES {
            break;
        }
        picked.push(row.get(0)?);
        bytes += size;
        if bytes > BATCH_BYTES {
            break;
        }
    }
    Ok(picked)
}

fn delete(conn: &rusqlite::Connection, table: &str, rowids: &[i64]) -> Result<usize> {
    let mut statement = conn.prepare_cached(&format!("DELETE FROM {table} WHERE rowid=?1"))?;
    each(rowids, |rowid| Ok(statement.execute([rowid])?))
}

/// Applies `apply` to each of `rowids` in turn until `BATCH_TIME` has
/// passed; returns the rows it changed.
fn each(rowids: &[i64], mut apply: impl FnMut(i64) -> Result<usize>) -> Result<usize> {
    let batch_time = batch_time();
    let started = Instant::now();
    let mut changed = 0;
    for &rowid in rowids {
        changed += apply(rowid)?;
        if started.elapsed() >= batch_time {
            break;
        }
    }
    Ok(changed)
}

/// Drops the warps deleted thread `id` was the last member of here. The
/// mark cleared its `warp`, so its journal names them; this runs before the
/// journal is purged.
fn drop_vacated_warps(store: &mut Store, id: &str) -> Result<()> {
    if !store.deleted(id)? {
        bail!("Thread {id} is not deleted; refusing to purge it");
    }
    store.conn.execute(
        "DELETE FROM warps WHERE id IN (
            SELECT json_extract(data,'$.warp') FROM journal
            WHERE thread_id=?1 AND kind IN ('warp','spawn') AND json_type(data,'$.warp')='text')
        AND NOT EXISTS (SELECT 1 FROM threads WHERE json_extract(body,'$.warp')=warps.id)",
        [id],
    )?;
    Ok(())
}

/// Removes deleted thread `id`'s captures: here as it is purged, and by a
/// copy that finished writing there after the purge
/// (`agent::record_made_images`).
pub(crate) fn remove_captures(core: &Core, id: &str) -> Result<()> {
    remove_dir(&core.state.root.join("captures").join(id))
}

fn remove_dir(directory: &std::path::Path) -> Result<()> {
    match fs_err::remove_dir_all(directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        removed => removed.with_context(|| format!("Removing {}", directory.display())),
    }
}
