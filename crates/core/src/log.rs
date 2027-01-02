//! The change log: one row per write to a replicated table, filled by
//! triggers, read by seq. A log row names the changed row by table and key;
//! a reader joins it to the current row, or reads a tombstone when the row
//! is gone. `owned` marks rows this host writes as their owner; only those
//! are served to peers, so a replica's rows never travel on.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    hash::{Hash, Hasher},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, hooks::Wal, params};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// A position in the log. Seqs only grow; one is never reused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seq(pub i64);

/// A replicated table and how a row names its thread, which decides
/// whether this host owns the row.
pub struct Table {
    pub name: &'static str,
    pub thread: ThreadOf,
    /// Which rows are logged, over the row named `ROW`; `None` logs all.
    only: Option<&'static str>,
}

pub enum ThreadOf {
    Itself,
    Column(&'static str),
    Parent(&'static str),
    Host,
}

const fn table(name: &'static str, thread: ThreadOf) -> Table {
    Table {
        name,
        thread,
        only: None,
    }
}

/// Every replicated table.
pub const TABLES: &[Table] = &[
    table("threads", ThreadOf::Itself),
    // Names no thread: a thread's newest seq is its change signal to a hub (`Store::retired_change_seqs`).
    table(crate::projector::TABLE, ThreadOf::Host),
    table(crate::turn_rows::TABLE, ThreadOf::Host),
    table("warps", ThreadOf::Host),
    table("repo_urls", ThreadOf::Host),
    table("queued_messages", ThreadOf::Column("thread_id")),
    table("requests", ThreadOf::Column("thread_id")),
    table("human_decisions", ThreadOf::Column("thread_id")),
    table("dismissed_needs", ThreadOf::Host),
    table("prs", ThreadOf::Column("thread_id")),
    table("artifacts", ThreadOf::Column("thread_id")),
    table("artifact_revisions", ThreadOf::Parent("artifacts")),
    table("milestones", ThreadOf::Column("thread_id")),
    table("milestone_revisions", ThreadOf::Parent("milestones")),
    table("workspaces", ThreadOf::Column("thread_id")),
    table("watches", ThreadOf::Column("subscriber")),
    table("journal", ThreadOf::Column("thread_id")),
    table("peer_inbox", ThreadOf::Column("recipient")),
    table("items", ThreadOf::Column("thread_id")),
    Table {
        name: "events",
        thread: ThreadOf::Column("thread_id"),
        only: Some(
            "iif(json_valid(ROW.body),json_extract(ROW.body,'$.kind'),NULL) IN ('usage','context','compaction','edit','command','head','skillRead')",
        ),
    },
];

/// The open items an app holds as rows: unresolved alerts, pending approvals
/// and questions, and pending or running tools. Each branch matches one of
/// the items table's partial indexes, so no history is scanned.
pub const OPEN_ITEM: &str = "r.rowid IN (
    SELECT rowid FROM items WHERE json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved'
    UNION ALL SELECT rowid FROM items WHERE json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'
    UNION ALL SELECT rowid FROM items WHERE json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending'
    UNION ALL SELECT rowid FROM items WHERE json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running'))";
/// Tables that stay on this host.
pub const LOCAL: &[&str] = &[
    // Local ledger of externally shared artifacts and crash-safe revocation tombstones (`crate::artifact_shares`).
    "artifact_shares",
    // Local-only, non-secret share provider state (owner bindings, remote IDs, revision watermarks; never secrets/tokens).
    "share_provider_state",
    // Receipts of the commands this host ran, so a repeat runs nothing.
    "command_receipts",
    "daily_blocks",
    "daily_carried",
    "daily_files",
    "daily_pages",
    "staff_log",
    // When this host's daemon last ran (`Store::record_ran`), which its
    // next launch's restart downtime counts from.
    "daemon_ran",
    // Ids of dissolved warps: a peer learns them from `river-pilot-dissolved-warps`
    // and the snapshot, never from the log.
    "dissolved_warps",
    // Which of this host's thread events moved to `archive/events`, and how
    // far each thread's were considered (`crate::events_archive`).
    "events_archive_segments",
    "events_archive_threads",
    // Per-host privacy tombstones for hard-deleted flagged threads; never replicated.
    "flagged_deletions",
    // Highest `log.seq` of bulk-copied items per forked thread (`i64::MAX` while
    // copying), so current window tails skip copied history without altering `log`.
    "fork_copy_log",
    // Local-only parent sequence cutoffs for forks whose pre-compaction UI
    // history stays on the parent and is served on demand.
    "fork_inheritance",
    // Change-log seqs at which a fork's inheritance link was removed or
    // materialized, so replicas still rebase after zero-row materialization.
    "fork_inheritance_cleared",
    // Receipts of `kill_request`s this host ran, so a repeat runs no kill.
    "kill_receipts",
    "maintenance",
    // A memory proposal card's memory: settled from this host's own memory
    // store, which a replica has not.
    "memory_proposal_cards",
    // Which question each decision card asked about each brief it named:
    // read by this host's own `resolved_decisions`, which answers for its
    // own threads.
    "brief_links",
    // Local index of inline Markdown images snapshotted into `<root>/captures/<thread_id>/`.
    "image_captures",
    // How far this host's dreams have read its own threads' transcripts,
    // in this database's own event numbers.
    "memory_dream_read",
    "completed_needs",
    // How many items of each thread were deleted or re-sequenced on this
    // host, and the count its `turns` rows were folded at.
    "items_moved",
    // How many writes changed each thread's items on this host, which the
    // archive fingerprint reads.
    "items_changes",
    // How far into each peer's log this host's copies of its threads go.
    "peer_cursors",
    // How far into its owner's log each replica's item deletions go.
    "replica_gone",
    // When this host's log head was at a seq (`mark`).
    "log_marks",
    // Latest change-log seq per thread for `Store::threads_since`, maintained by
    // triggers on `log` and backfilled online (`LOG_LATEST_BACKFILL`).
    "log_items_latest",
    "log_threads_latest",
    // Change-log entries of `TBL_ENTRIES` by table and seq, maintained by a
    // trigger on `log` and backfilled online (`LOG_TBL_ENTRIES_BACKFILL`).
    "log_tbl_entries",
    // A replica's whole fetch under way, and the pages it has staged.
    "replica_fetch",
    "replica_pages",
    // The items a replica holds that no catch-up of its owner wrote.
    "replica_gone_unconfirmed",
    // The copies of peers' threads a snapshot of their owner did not write.
    "replica_unconfirmed",
    "peer_outbox",
    "peers",
    // Active reversible Backlog/Retire undo entries owned by this host (`crate::placement_undo`).
    "placement_undos",
    "deferred_retirements",
    // `crate::process` samples of this host's own processes.
    "process_samples",
    // Deleted threads whose rows this host has purged; each host purges
    // its own copy (`crate::purge`).
    "purged_threads",
    // Per-host cache of GitHub PR previews and non-PR misses for the thread PRs
    // side panel (`crate::pr_mentions`); never replicated.
    "pr_preview_cache",
    // The phones paired with this daemon (`crate::phone_pairing`): each
    // pairs with one daemon, never with its peers.
    "paired_phones",
    // Durable computer-side revocations blocking silent direct re-pairing via
    // linked peers until manual interactive QR Allow (`crate::phone_pairing`).
    "phone_direct_revocations",
    "replica_complete",
    "replica_deferred",
    "replica_inbox",
    // The peers whose transcripts this host reads through (`peers::reads_through`).
    "replica_through",
    "search_settings",
    // Which shared daemon owns each of its warps here, and which of them it
    // dissolved (`warps.rs`): a personal host's copy, never replicated.
    "shared_dissolved_warps",
    "shared_warps",
    // Local-only record of explicitly locked `no_trace` thread IDs so a
    // temporary downgrade rewriting `threads.body` cannot drop the lock.
    "thread_trace",
    "trace_account",
    "team_conversations",
    "team_outbox",
    "warp_budgets",
    "thread_answers_items",
    "thread_answers_through",
    "thread_edit_files",
    "thread_latest_items",
    "thread_skills",
    "thread_stats",
    "thread_unread_items",
    // How far each thread's `turns` rows are folded on this host.
    "turns_through",
    "watch_sent",
    "welcome",
];

/// Woken after every commit on a store's write connection, once the
/// commit is visible to readers: a tail waits here for its next rows.
pub static COMMITTED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Woken when a commit grows the WAL to at least `CHECKPOINT_PAGES`, so a
/// background checkpointer can run `PRAGMA wal_checkpoint(PASSIVE)` off the
/// hot write path.
pub static WAL_CHECKPOINT_NEEDED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// WAL pages after which a commit signals the background checkpointer.
pub const CHECKPOINT_PAGES: i32 = 1000;

/// Wakes `COMMITTED` after each commit on `conn`, disables synchronous WAL
/// auto-checkpointing on the hot write path, and signals
/// `WAL_CHECKPOINT_NEEDED` once the WAL reaches `CHECKPOINT_PAGES`.
pub fn watch_commits(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "wal_autocheckpoint", 0)?;
    conn.wal_hook(Some(committed_and_signal))
}

/// Like `watch_commits`, and also invokes `on_commit(pages)` on every WAL
/// commit so a per-store background checkpointer can track dirty WAL age and
/// run `PRAGMA wal_checkpoint(PASSIVE)` off the write connection.
pub(crate) fn watch_commits_with(
    conn: &mut Connection,
    mut on_commit: impl FnMut(i32) + Send + 'static,
) -> rusqlite::Result<()> {
    conn.pragma_update(None, "wal_autocheckpoint", 0)?;
    conn.wal_hook(Some(move |_: &mut Wal, pages: i32| {
        // Record commit completion BEFORE waking readers on `COMMITTED` so
        // readers woken by this commit see the updated commit counter.
        on_commit(pages);
        COMMITTED.notify_waiters();
        if pages >= CHECKPOINT_PAGES {
            WAL_CHECKPOINT_NEEDED.notify_one();
        }
        Ok(())
    }))
}

/// `watch_commits` for a connection something else checkpoints.
pub fn watch_commits_only(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "wal_autocheckpoint", 0)?;
    conn.wal_hook(Some(committed))
}

fn committed(_: &mut Wal, _: i32) -> rusqlite::Result<()> {
    COMMITTED.notify_waiters();
    Ok(())
}

fn committed_and_signal(_: &mut Wal, pages: i32) -> rusqlite::Result<()> {
    COMMITTED.notify_waiters();
    if pages >= CHECKPOINT_PAGES {
        WAL_CHECKPOINT_NEEDED.notify_one();
    }
    Ok(())
}

/// The log's own tables.
pub const OWN: &[&str] = &["log", "log_self", "log_applying"];

/// One changed row: its current body, or `None` when it is gone.
#[derive(Debug, Serialize, Deserialize)]
pub struct Entry {
    pub seq: Seq,
    pub tbl: String,
    pub key: String,
    /// The thread the row belongs to, kept for a tombstone too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    pub row: Option<Box<RawValue>>,
}

/// The entries after a cursor, newest change per row, in log order.
/// `through` is the cursor for the next batch.
#[derive(Debug, Serialize, Deserialize)]
pub struct Batch {
    pub entries: Vec<Entry>,
    pub through: Seq,
    /// The store the seqs count in: a store replaced by a snapshot restore
    /// starts a new generation, and a cursor from another one is void.
    #[serde(default)]
    pub generation: String,
}

/// Which rows a reader may see: the app sees every row of its own daemon,
/// a peer only the rows this host owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    Owned,
    /// `Owned` without the directory, and without the turns unless `turns`:
    /// a window reads threads from their own rows, so a directory write
    /// alone moves no window's cursor, and only a window that paints from
    /// turn rows (`link::tail::TURNS`) is sent them. With `skip_fork_items`,
    /// bulk-copied fork items recorded in `fork_copy_log` are omitted so
    /// current windows do not replay copied history from seq 1.
    Window {
        turns: bool,
        skip_fork_items: bool,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub rows: usize,
    pub bytes: usize,
}

/// Maintenance task tracking the online backfill of `log_threads_latest` and
/// `log_items_latest` from historical `log` rows.
pub(crate) const LOG_LATEST_BACKFILL: &str = "log_latest_backfill";

/// Maintenance task tracking the online backfill of `log_tbl_entries` from
/// historical `log` rows.
pub(crate) const LOG_TBL_ENTRIES_BACKFILL: &str = "log_tbl_entries_backfill";

/// The tables whose entries `log_tbl_entries` holds: the ones `tail_tables`
/// and `crate::sync::replica` read by table.
pub(crate) const TBL_ENTRIES: &[&str] = &[
    "queued_messages",
    "requests",
    "peer_inbox",
    "warps",
    crate::projector::TABLE,
    crate::turn_rows::TABLE,
];

/// How the log's entries of one table are read in seq order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TblIndexMode {
    /// `log_tbl_entries` holds every entry of `TBL_ENTRIES`.
    Materialized,
    /// The backfill is under way, and the store keeps `log_tbl_seq` from a
    /// build that created it on open.
    LegacyIndex,
    /// Only a scan of the log by seq finds a table's entries.
    Fallback,
}

impl TblIndexMode {
    /// What `FROM` reads `tables`' entries by table and seq, or `None`
    /// when only a scan of the log does.
    pub(crate) fn source(self, tables: &[&str]) -> Result<Option<&'static str>> {
        match self {
            Self::Materialized => {
                if let Some(table) = tables.iter().find(|table| !TBL_ENTRIES.contains(*table)) {
                    bail!("log_tbl_entries does not hold the entries of table {table}");
                }
                Ok(Some("log_tbl_entries"))
            }
            Self::LegacyIndex => Ok(Some("log INDEXED BY log_tbl_seq")),
            Self::Fallback => Ok(None),
        }
    }
}

/// Which way `conn`'s store reads a table's entries in seq order.
pub(crate) fn tbl_index_mode(conn: &Connection) -> Result<TblIndexMode> {
    let (done, legacy): (bool, bool) = conn
        .prepare_cached(
            "SELECT coalesce((SELECT done FROM maintenance WHERE task=?1),0),
                EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='log_tbl_seq')",
        )?
        .query_row([LOG_TBL_ENTRIES_BACKFILL], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    Ok(match (done, legacy) {
        (true, _) => TblIndexMode::Materialized,
        (false, true) => TblIndexMode::LegacyIndex,
        (false, false) => TblIndexMode::Fallback,
    })
}

/// One entry of `log_tbl_entries`: `(tbl, seq, key, thread_id, owned)`.
pub(crate) type TblEntry = (String, i64, String, Option<String>, bool);

/// The `TBL_ENTRIES` entries of one bounded slice of historical `log` rows,
/// read on a read-only connection, ready to commit under `store.lock_fair`.
pub(crate) struct TblEntriesChunk {
    pub generation: String,
    pub from_through: i64,
    pub next_through: i64,
    pub done: bool,
    pub entries: Vec<TblEntry>,
}

/// Aggregated delta read from one bounded slice of historical `log` rows on a
/// read-only connection, ready to commit under `store.lock_fair`.
pub(crate) struct LogLatestChunk {
    pub generation: String,
    pub from_through: i64,
    pub next_through: i64,
    pub done: bool,
    pub threads: BTreeMap<String, (i64, i64)>,
    pub items: BTreeMap<String, i64>,
}

/// Creates the log and refreshes every trigger. Runs after every
/// replicated table exists. Rows written before the log existed are not
/// in it: an app reads them with `bootstrap`.
pub fn schema(conn: &Connection, host: &str) -> Result<()> {
    let wanted = fingerprint(conn, host)?;
    let current: Option<String> = conn
        .query_row("SELECT schema FROM log_self WHERE singleton=1", [], |row| {
            row.get(0)
        })
        .optional()
        .ok()
        .flatten();
    if current.as_deref() == Some(wanted.as_str()) {
        // Use a `WHERE` clause so SQLite skips its `OP_Clear` truncate path
        // when `log_applying` is already empty (which otherwise dirties its
        // root page and forces a WAL sync on every store reopen).
        conn.execute("DELETE FROM log_applying WHERE rowid IS NOT NULL", [])?;
        return Ok(());
    }
    crate::store::atomically_conn(conn, "log_schema", |conn| {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS log(seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT NOT NULL, key TEXT NOT NULL, thread_id TEXT, owned INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS log_owned ON log(seq) WHERE owned;
            CREATE INDEX IF NOT EXISTS log_thread ON log(thread_id, seq);
            CREATE TABLE IF NOT EXISTS log_threads_latest(key TEXT PRIMARY KEY, seq INTEGER NOT NULL, owned INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS log_threads_latest_seq ON log_threads_latest(seq);
            CREATE TABLE IF NOT EXISTS log_items_latest(thread_id TEXT PRIMARY KEY, seq INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS log_items_latest_seq ON log_items_latest(seq);
            CREATE TABLE IF NOT EXISTS log_tbl_entries(tbl TEXT NOT NULL, seq INTEGER NOT NULL, key TEXT NOT NULL, thread_id TEXT, owned INTEGER NOT NULL, PRIMARY KEY(tbl, seq)) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS log_self(singleton INTEGER PRIMARY KEY CHECK(singleton=1), host TEXT NOT NULL, generation TEXT NOT NULL, schema TEXT NOT NULL DEFAULT '');
            CREATE TABLE IF NOT EXISTS log_applying(origin TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS fork_copy_log(thread_id TEXT PRIMARY KEY, through INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS fork_inheritance(thread_id TEXT PRIMARY KEY, source_thread_id TEXT NOT NULL, inherited_before INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS fork_inheritance_source ON fork_inheritance(source_thread_id);
            CREATE TABLE IF NOT EXISTS fork_inheritance_cleared(thread_id TEXT PRIMARY KEY, cleared_seq INTEGER NOT NULL);
            DELETE FROM log_applying;",
        )?;
        let tbl_entries = tbl_entries_trigger();
        let reseed_tbl_entries =
            trigger_sql(conn, "log_tbl_entries_insert")?.as_deref() != Some(tbl_entries.as_str());
        for (name, sql) in [
            (
                "log_threads_latest_insert",
                "CREATE TRIGGER log_threads_latest_insert AFTER INSERT ON log
                WHEN NEW.tbl='threads' BEGIN
                    INSERT INTO log_threads_latest(key, seq, owned) VALUES(NEW.key, NEW.seq, NEW.owned)
                    ON CONFLICT(key) DO UPDATE SET seq=excluded.seq, owned=excluded.owned
                    WHERE excluded.seq >= log_threads_latest.seq;
                END",
            ),
            (
                "log_items_latest_insert",
                "CREATE TRIGGER log_items_latest_insert AFTER INSERT ON log
                WHEN NEW.tbl='items' AND NEW.owned=1 AND NEW.thread_id IS NOT NULL BEGIN
                    INSERT INTO log_items_latest(thread_id, seq) VALUES(NEW.thread_id, NEW.seq)
                    ON CONFLICT(thread_id) DO UPDATE SET seq=excluded.seq
                    WHERE excluded.seq > log_items_latest.seq;
                END",
            ),
            (
                "log_latest_forget",
                "CREATE TRIGGER log_latest_forget AFTER UPDATE OF generation ON log_self
                WHEN OLD.generation IS NOT NEW.generation BEGIN
                    DELETE FROM log_threads_latest;
                    DELETE FROM log_items_latest;
                    DELETE FROM fork_copy_log;
                    INSERT INTO maintenance(task, through, done) VALUES('log_latest_backfill', 0, 1)
                    ON CONFLICT(task) DO UPDATE SET through=0, done=1;
                    DELETE FROM log_tbl_entries;
                    INSERT INTO maintenance(task, through, done) VALUES('log_tbl_entries_backfill', 0, 1)
                    ON CONFLICT(task) DO UPDATE SET through=0, done=1;
                END",
            ),
            ("log_tbl_entries_insert", tbl_entries.as_str()),
        ] {
            if trigger_sql(conn, name)?.as_deref() != Some(sql) {
                conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}; {sql};"))?;
            }
        }
        if reseed_tbl_entries {
            // The log's entries before the trigger existed, or before it named
            // every table of `TBL_ENTRIES`, are missing until the backfill.
            let logged: bool =
                conn.query_row("SELECT EXISTS(SELECT 1 FROM log)", [], |row| row.get(0))?;
            conn.execute(
                "INSERT INTO maintenance(task, through, done) VALUES(?1, 0, ?2)
                    ON CONFLICT(task) DO UPDATE SET through=0, done=excluded.done",
                params![LOG_TBL_ENTRIES_BACKFILL, !logged],
            )?;
        }
        conn.execute(
            "INSERT INTO log_self(singleton,host,generation) VALUES(1,?1,?2) ON CONFLICT(singleton) DO UPDATE SET host=excluded.host",
            params![host, uuid::Uuid::new_v4().to_string()],
        )?;
        let mut shapes = HashMap::new();
        for table in TABLES {
            let mut shape = Shape::read(conn, table.name)?;
            if shape.local_id && !shape.has_origin {
                conn.execute_batch(&format!(
                    "ALTER TABLE {name} ADD COLUMN origin TEXT; ALTER TABLE {name} ADD COLUMN origin_key INTEGER;",
                    name = table.name
                ))?;
                shape.has_origin = true;
            }
            if shape.local_id {
                conn.execute_batch(&format!(
                    "CREATE UNIQUE INDEX IF NOT EXISTS {name}_origin ON {name}(origin, origin_key)",
                    name = table.name
                ))?;
            }
            shapes.insert(table.name, shape);
        }
        for table in TABLES {
            triggers(conn, table, &shapes[table.name])
                .with_context(|| format!("creating log triggers on {}", table.name))?;
        }
        // Any upgrade from (or re-upgrade after rolling back to) an older
        // inheritance-aware build changes `log_self.schema`; record durable
        // reconciliation watermarks for existing `fork_inheritance` rows so
        // pre-transition peer cursors cannot miss visibility changes that the
        // older build logged without writing `fork_inheritance_cleared`.
        crate::fork::reconcile_inherited_forks_on_upgrade_conn(conn)?;
        conn.execute("UPDATE log_self SET schema=?1", [fingerprint(conn, host)?])?;
        Ok(())
    })
}

fn trigger_sql(conn: &Connection, name: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1",
            [name],
            |row| row.get(0),
        )
        .optional()?)
}

fn tbl_entries_trigger() -> String {
    let tables = TBL_ENTRIES
        .iter()
        .map(|table| format!("'{table}'"))
        .collect::<Vec<_>>()
        .join(",");
    // `items` entries dominate the log: rule them out before the IN list, which builds an index per row.
    format!(
        "CREATE TRIGGER log_tbl_entries_insert AFTER INSERT ON log
                WHEN NEW.tbl<>'items' AND NEW.tbl IN ({tables}) BEGIN
                    INSERT OR REPLACE INTO log_tbl_entries(tbl, seq, key, thread_id, owned)
                    VALUES(NEW.tbl, NEW.seq, NEW.key, NEW.thread_id, NEW.owned);
                END"
    )
}

/// What the log's triggers are made from: this module's code, the host,
/// and the definitions of the replicated tables and the log's own. An open
/// that finds the same fingerprint has nothing to create.
fn fingerprint(conn: &Connection, host: &str) -> Result<String> {
    let tables: String = conn.query_row(
        "SELECT coalesce(group_concat(name || ':' || sql, ';'), '') FROM (SELECT name, sql FROM sqlite_master WHERE type IN ('table','trigger') AND (name IN (SELECT value FROM json_each(?1)) OR name LIKE 'log%') ORDER BY name)",
        [serde_json::to_string(&TABLES.iter().map(|table| table.name).collect::<Vec<_>>())?],
        |row| row.get(0),
    )?;
    let mut hasher = std::hash::DefaultHasher::new();
    (include_str!("log.rs"), host, tables).hash(&mut hasher);
    Ok(format!("{:016x}", hasher.finish()))
}

fn triggers(conn: &Connection, table: &Table, shape: &Shape) -> Result<()> {
    let name = table.name;
    let entry = |row: &str| {
        format!(
            "INSERT INTO log(tbl,key,thread_id,owned) VALUES('{name}', {key}, {thread}, {owned});",
            key = shape.key(row),
            thread = table.thread_expr(row),
            owned = table.owned_expr(row, shape),
        )
    };
    let (insert, update, rekey, delete) = (entry("NEW"), entry("NEW"), entry("OLD"), entry("OLD"));
    let (old_key, new_key) = (shape.key("OLD"), shape.key("NEW"));
    let (new_only, old_only) = (table.only_expr("NEW"), table.only_expr("OLD"));
    let streaming = if name == "items" {
        " AND NOT (iif(json_valid(OLD.body),json_extract(OLD.body,'$.state'),NULL) IS 'running' AND iif(json_valid(NEW.body),json_extract(NEW.body,'$.state'),NULL) IS 'running')"
    } else {
        ""
    };
    let wanted = [
        (
            format!("log_{name}_insert"),
            format!(
                "CREATE TRIGGER log_{name}_insert AFTER INSERT ON {name} WHEN {new_only} BEGIN {insert} END"
            ),
        ),
        (
            format!("log_{name}_update"),
            format!(
                "CREATE TRIGGER log_{name}_update AFTER UPDATE ON {name} WHEN {new_only}{streaming} BEGIN {update} END"
            ),
        ),
        (
            format!("log_{name}_rekey"),
            format!(
                "CREATE TRIGGER log_{name}_rekey AFTER UPDATE ON {name} WHEN {old_only} AND {old_key} IS NOT {new_key} BEGIN {rekey} END"
            ),
        ),
        (
            format!("log_{name}_delete"),
            format!(
                "CREATE TRIGGER log_{name}_delete AFTER DELETE ON {name} WHEN {old_only} BEGIN {delete} END"
            ),
        ),
    ];
    for (trigger, sql) in wanted {
        let current: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1",
                [&trigger],
                |row| row.get(0),
            )
            .optional()?;
        if current.as_deref() == Some(sql.as_str()) {
            continue;
        }
        conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {trigger}; {sql};"))?;
    }
    Ok(())
}

impl Table {
    pub(crate) fn only_expr(&self, row: &str) -> String {
        self.only
            .map_or_else(|| "1".to_owned(), |only| only.replace("ROW", row))
    }

    pub(crate) fn thread_expr(&self, row: &str) -> String {
        match self.thread {
            ThreadOf::Itself => format!("{row}.id"),
            ThreadOf::Column(column) => format!("{row}.{column}"),
            ThreadOf::Parent(parent) => {
                format!("(SELECT thread_id FROM {parent} WHERE id={row}.id)")
            }
            ThreadOf::Host => "NULL".into(),
        }
    }

    fn owned_expr(&self, row: &str, shape: &Shape) -> String {
        self.owned_by(row, shape, |thread| {
            format!("(SELECT iif(json_valid(body),json_extract(body,'$.host'),NULL) FROM threads WHERE id={thread})=(SELECT host FROM log_self)")
        })
    }

    fn owned_by(&self, row: &str, shape: &Shape, owns: impl Fn(&str) -> String) -> String {
        let local = if shape.local_id {
            format!(" AND {row}.origin IS NULL")
        } else {
            String::new()
        };
        let thread = match self.thread {
            ThreadOf::Itself => {
                format!(
                    "coalesce(iif(json_valid({row}.body),json_extract({row}.body,'$.host'),NULL)=(SELECT host FROM log_self),0)"
                )
            }
            ThreadOf::Column(_) | ThreadOf::Parent(_) => {
                let thread = self.thread_expr(row);
                format!("coalesce({},{thread} IS NULL)", owns(&thread))
            }
            ThreadOf::Host => "1".into(),
        };
        format!("(NOT EXISTS(SELECT 1 FROM log_applying) AND {thread}{local})")
    }
}

/// A table's columns as the log reads and writes them. A table keyed by a
/// host-local integer (`local_id`) keeps a replica row under a local id
/// and the owner's key in `origin_key`.
struct Shape {
    columns: Vec<String>,
    key: Vec<String>,
    local_id: bool,
    has_origin: bool,
    /// The row carries its `rowid`: the table's order is insertion order.
    ordered: bool,
}

impl Shape {
    fn read(conn: &Connection, table: &str) -> Result<Self> {
        let mut columns = Vec::new();
        let mut key = Vec::new();
        let mut integer_key = false;
        let mut has_origin = false;
        let mut info = conn.prepare("SELECT name, type, pk FROM pragma_table_info(?1)")?;
        let mut rows = info.query([table])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let kind: String = row.get(1)?;
            let pk: i64 = row.get(2)?;
            if name == "origin" || name == "origin_key" {
                has_origin = true;
                continue;
            }
            if pk > 0 {
                key.push((pk, name.clone()));
                integer_key = kind.eq_ignore_ascii_case("INTEGER");
            }
            columns.push(name);
        }
        if columns.is_empty() {
            bail!("replicated table {table} does not exist");
        }
        if key.is_empty() {
            bail!("replicated table {table} has no primary key");
        }
        key.sort();
        let local_id = key.len() == 1 && integer_key;
        Ok(Self {
            columns,
            key: key.into_iter().map(|(_, name)| name).collect(),
            local_id,
            has_origin,
            ordered: table == "queued_messages",
        })
    }

    fn key(&self, row: &str) -> String {
        match self.key.as_slice() {
            [column] => format!("{row}.{column}"),
            columns => format!(
                "json_array({})",
                columns
                    .iter()
                    .map(|column| format!("{row}.{column}"))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        }
    }

    fn matches_key(&self, param: &str) -> String {
        match self.key.as_slice() {
            [column] => format!("{column}={param}"),
            columns => columns
                .iter()
                .enumerate()
                .map(|(index, column)| format!("{column}=json_extract({param},'$[{index}]')"))
                .collect::<Vec<_>>()
                .join(" AND "),
        }
    }

    fn row_json(&self) -> String {
        let fields = self
            .columns
            .iter()
            .map(|column| {
                if column == "body" || column == "data" {
                    format!("'{column}',iif(json_valid({column}),json({column}),{column})")
                } else {
                    format!("'{column}',{column}")
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        let order = if self.ordered { ",'rowid',rowid" } else { "" };
        format!("json_object({fields}{order})")
    }
}

/// The current rows of `tables` (`(table, which rows)` over the row `r`)
/// as one batch through the log's head, read in one transaction: a tail
/// from `through` misses no change and repeats none older than the rows.
pub fn bootstrap(conn: &Connection, tables: &[(&str, &str)], scope: Scope) -> Result<Batch> {
    let tx = conn.unchecked_transaction()?;
    let through = head(&tx)?;
    let generation = generation(&tx)?;
    let mut entries = Vec::new();
    for (name, rows) in tables {
        let table = TABLES
            .iter()
            .find(|table| table.name == *name)
            .with_context(|| format!("{name} is not replicated"))?;
        let shape = Shape::read(&tx, name)?;
        let mut query = tx.prepare(&format!(
            "SELECT CAST({key} AS TEXT), {row}, {thread} FROM {name} AS r WHERE ({rows}) AND {owned}",
            key = shape.key("r"),
            row = shape.row_json(),
            thread = table.thread_expr("r"),
            owned = match scope {
                Scope::All => "1".to_owned(),
                Scope::Owned | Scope::Window { .. } => table.owned_expr("r", &shape),
            },
        ))?;
        let mut found = query.query([])?;
        while let Some(found) = found.next()? {
            let key: String = found.get(0)?;
            let row: String = found.get(1)?;
            entries.push(Entry {
                seq: through,
                tbl: (*name).to_owned(),
                key,
                thread: found.get(2)?,
                row: Some(RawValue::from_string(row)?),
            });
        }
    }
    tx.commit()?;
    Ok(Batch {
        entries,
        through,
        generation,
    })
}

/// Forgets every entry: a restored snapshot's entries name the source's
/// ownership.
pub fn forget(conn: &Connection) -> Result<()> {
    let logged: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='log')",
        [],
        |row| row.get(0),
    )?;
    if logged {
        conn.execute("DELETE FROM log", [])?;
        conn.execute(
            "UPDATE log_self SET generation=?1",
            [uuid::Uuid::new_v4().to_string()],
        )?;
    }
    Ok(())
}

/// The store's generation (`Batch::generation`).
pub fn generation(conn: &Connection) -> Result<String> {
    Ok(conn.query_row("SELECT generation FROM log_self", [], |row| row.get(0))?)
}

/// How long the log keeps an entry, in seconds.
pub const KEEP: i64 = 14 * 24 * 60 * 60;

/// The least seconds between two marks.
const MARK_EVERY: i64 = 60 * 60;

/// `log` has no time column, so `log_marks` dates a seq: a row holds the
/// head and the clock when it was made, and every entry at or before its
/// seq was written by its `at`.
pub(crate) const MARKS_SCHEMA: &str =
    "CREATE TABLE IF NOT EXISTS log_marks(seq INTEGER PRIMARY KEY, at INTEGER NOT NULL);";

/// Dates the head at `now`, unless a mark was made within `MARK_EVERY` or
/// the clock is behind the newest mark's.
pub fn mark(conn: &Connection, now: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO log_marks SELECT ?1, ?2
            WHERE NOT EXISTS(SELECT 1 FROM log_marks WHERE at>?2-?3)",
        params![head(conn)?.0, now, MARK_EVERY],
    )?;
    Ok(())
}

/// Drops at most `batch` of the oldest entries a mark dates `KEEP` or more
/// before `now`, and returns how many went. It stops before an `items`
/// entry its thread's turns are not folded through, which `turn_rows`
/// still reads. A wrong clock drops entries early or late; a reader whose
/// cursor they were after is told so (`kept_after`), never passed over.
pub fn prune(conn: &Connection, now: i64, batch: i64) -> Result<usize> {
    if batch <= 0 {
        return Ok(0);
    }
    crate::store::atomically_conn(conn, "log_prune", |conn| {
        let floor: Option<i64> = conn.query_row(
            "SELECT max(seq) FROM log_marks WHERE at<=?1",
            [now.saturating_sub(KEEP)],
            |row| row.get(0),
        )?;
        let oldest: Option<i64> =
            conn.query_row("SELECT min(seq) FROM log", [], |row| row.get(0))?;
        let (Some(floor), Some(oldest)) = (floor, oldest) else {
            return Ok(0);
        };
        let through = floor.min(oldest.saturating_add(batch - 1));
        let unfolded: Option<i64> = conn.query_row(
            "SELECT min(log.seq) FROM log JOIN turns_through ON turns_through.thread_id=log.thread_id
                WHERE log.seq<=?1 AND log.tbl='items' AND log.seq>turns_through.through
                    AND turns_through.generation=(SELECT generation FROM log_self)",
            [through],
            |row| row.get(0),
        )?;
        let through = unfolded.map_or(through, |seq| through.min(seq.saturating_sub(1)));
        let dropped = conn.execute("DELETE FROM log WHERE seq<=?1", [through])?;
        if dropped > 0 {
            conn.execute("DELETE FROM log_threads_latest WHERE seq<=?1", [through])?;
            conn.execute("DELETE FROM log_items_latest WHERE seq<=?1", [through])?;
            let mut forget =
                conn.prepare_cached("DELETE FROM log_tbl_entries WHERE tbl=?1 AND seq<=?2")?;
            for table in TBL_ENTRIES {
                forget.execute(params![table, through])?;
            }
        }
        conn.execute("DELETE FROM log_marks WHERE seq<?1", [floor])?;
        Ok(dropped)
    })
}

/// Seeds `maintenance(LOG_LATEST_BACKFILL)` once on open via an O(1) seek on
/// `log(seq)` without scanning historical rows. Forward scans (`seq > through`)
/// preserve sequential disk readahead.
pub(crate) fn seed_latest_backfill(conn: &Connection) -> Result<()> {
    let has_marker: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM maintenance WHERE task=?1)",
        [LOG_LATEST_BACKFILL],
        |row| row.get(0),
    )?;
    if !has_marker {
        let max_seq: i64 = conn.query_row("SELECT coalesce(max(seq), 0) FROM log", [], |row| {
            row.get(0)
        })?;
        let done = i64::from(max_seq == 0);
        conn.execute(
            "INSERT INTO maintenance(task, through, done) VALUES(?1, ?2, ?3)",
            params![LOG_LATEST_BACKFILL, 0_i64, done],
        )?;
    }
    Ok(())
}

/// Whether `log_threads_latest` and `log_items_latest` cover the full `log`.
pub(crate) fn latest_backfill_done(conn: &Connection) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT done FROM maintenance WHERE task=?1",
            [LOG_LATEST_BACKFILL],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// Reads one bounded slice of historical `log` rows forward by `seq` on `conn`
/// (safe on a read-only connection, off `store.lock()`), preserving OS
/// sequential readahead and aggregating the newest seq per thread for
/// `log_threads_latest` and `log_items_latest`.
pub(crate) fn read_latest_backfill_chunk(
    conn: &Connection,
    target_seq: Option<i64>,
    limit_rows: usize,
    time_budget: Duration,
) -> Result<Option<LogLatestChunk>> {
    const MAX_KEYS: usize = 2_048;
    let limit = limit_rows.max(1) as i64;
    let started = Instant::now();
    let tx = conn.unchecked_transaction()?;
    let progress: Option<(i64, bool)> = tx
        .query_row(
            "SELECT through, done FROM maintenance WHERE task=?1",
            [LOG_LATEST_BACKFILL],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((after, false)) = progress else {
        return Ok(None);
    };
    let generation = generation(&tx)?;
    let stop_seq = match target_seq {
        Some(target) => target,
        None => tx.query_row("SELECT coalesce(max(seq), 0) FROM log", [], |row| {
            row.get(0)
        })?,
    };
    if after >= stop_seq {
        return Ok(Some(LogLatestChunk {
            generation,
            from_through: after,
            next_through: stop_seq.max(0),
            done: true,
            threads: BTreeMap::new(),
            items: BTreeMap::new(),
        }));
    }
    let mut stmt = tx.prepare_cached(
        "SELECT seq, tbl, key, thread_id, owned
         FROM log
         WHERE seq > ?1 AND seq <= ?2
         ORDER BY seq ASC
         LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![after, stop_seq, limit])?;
    let mut max_seq = after;
    let mut seen = 0_i64;
    let mut exhausted = true;
    let mut threads: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut items: BTreeMap<String, i64> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        let tbl = row.get_ref(1)?.as_str().unwrap_or("");
        max_seq = seq;
        seen += 1;
        if tbl == "threads" {
            let key: String = row.get(2)?;
            let owned: i64 = row.get(4)?;
            threads.insert(key, (seq, owned));
        } else if tbl == "items" {
            let owned: i64 = row.get(4)?;
            if owned == 1
                && let Some(thread_id) = row.get::<_, Option<String>>(3)?
            {
                items.insert(thread_id, seq);
            }
        }
        if seen >= limit
            || threads.len() + items.len() >= MAX_KEYS
            || (seen & 255 == 0 && started.elapsed() >= time_budget)
        {
            exhausted = false;
            break;
        }
    }
    drop(rows);
    drop(stmt);
    let next_through = if exhausted { stop_seq } else { max_seq };
    let done = exhausted || next_through >= stop_seq;
    Ok(Some(LogLatestChunk {
        generation,
        from_through: after,
        next_through: next_through.max(0),
        done,
        threads,
        items,
    }))
}

/// Applies one pre-aggregated [`LogLatestChunk`] atomically inside a short
/// write transaction. Discards stale chunks if `log_self.generation` changed
/// (e.g., concurrent `log::forget`) or the cursor moved.
pub(crate) fn apply_latest_backfill_chunk(
    conn: &mut Connection,
    chunk: &LogLatestChunk,
) -> Result<bool> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let progress: Option<(i64, bool)> = tx
        .query_row(
            "SELECT through, done FROM maintenance WHERE task=?1",
            [LOG_LATEST_BACKFILL],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((through, false)) = progress else {
        tx.commit()?;
        return Ok(true);
    };
    if through != chunk.from_through || generation(&tx)? != chunk.generation {
        tx.commit()?;
        return Ok(false);
    }
    {
        let mut upsert_thread = tx.prepare_cached(
            "INSERT INTO log_threads_latest(key, seq, owned) VALUES(?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET seq=excluded.seq, owned=excluded.owned
             WHERE excluded.seq > log_threads_latest.seq",
        )?;
        for (key, (seq, owned)) in &chunk.threads {
            upsert_thread.execute(params![key, seq, owned])?;
        }
        let mut upsert_item = tx.prepare_cached(
            "INSERT INTO log_items_latest(thread_id, seq) VALUES(?1, ?2)
             ON CONFLICT(thread_id) DO UPDATE SET seq=excluded.seq
             WHERE excluded.seq > log_items_latest.seq",
        )?;
        for (thread_id, seq) in &chunk.items {
            upsert_item.execute(params![thread_id, seq])?;
        }
    }
    tx.execute(
        "INSERT INTO maintenance(task, through, done) VALUES(?1, ?2, ?3)
         ON CONFLICT(task) DO UPDATE SET through=excluded.through, done=excluded.done",
        params![
            LOG_LATEST_BACKFILL,
            chunk.next_through,
            i64::from(chunk.done)
        ],
    )?;
    tx.commit()?;
    Ok(chunk.done)
}

/// Reads one bounded slice of historical `log` rows forward by `seq` on `conn`
/// (safe on a read-only connection, off `store.lock()`), keeping the entries
/// of `TBL_ENTRIES` for `log_tbl_entries`.
pub(crate) fn read_tbl_entries_backfill_chunk(
    conn: &Connection,
    target_seq: Option<i64>,
    limit_rows: usize,
    time_budget: Duration,
) -> Result<Option<TblEntriesChunk>> {
    const MAX_ENTRIES: usize = 4_096;
    let limit = limit_rows.max(1) as i64;
    let started = Instant::now();
    let tx = conn.unchecked_transaction()?;
    let progress: Option<(i64, bool)> = tx
        .query_row(
            "SELECT through, done FROM maintenance WHERE task=?1",
            [LOG_TBL_ENTRIES_BACKFILL],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((after, false)) = progress else {
        return Ok(None);
    };
    let generation = generation(&tx)?;
    let stop_seq = match target_seq {
        Some(target) => target,
        None => tx.query_row("SELECT coalesce(max(seq), 0) FROM log", [], |row| {
            row.get(0)
        })?,
    };
    let mut stmt = tx.prepare_cached(
        "SELECT seq, tbl, key, thread_id, owned
         FROM log
         WHERE seq > ?1 AND seq <= ?2
         ORDER BY seq ASC
         LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![after, stop_seq, limit])?;
    let mut max_seq = after;
    let mut seen = 0_i64;
    let mut exhausted = true;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        max_seq = seq;
        seen += 1;
        let tbl = row.get_ref(1)?.as_str()?;
        if TBL_ENTRIES.contains(&tbl) {
            entries.push((tbl.to_owned(), seq, row.get(2)?, row.get(3)?, row.get(4)?));
        }
        if seen >= limit
            || entries.len() >= MAX_ENTRIES
            || (seen & 255 == 0 && started.elapsed() >= time_budget)
        {
            exhausted = false;
            break;
        }
    }
    drop(rows);
    drop(stmt);
    let next_through = if exhausted {
        stop_seq.max(after)
    } else {
        max_seq
    };
    Ok(Some(TblEntriesChunk {
        generation,
        from_through: after,
        next_through,
        done: next_through >= stop_seq,
        entries,
    }))
}

/// Applies one [`TblEntriesChunk`] atomically inside a short write
/// transaction. Discards a stale chunk when `log_self.generation` changed
/// (a concurrent `log::forget`) or the cursor moved, and skips an entry a
/// concurrent `prune` dropped since it was read.
pub(crate) fn apply_tbl_entries_backfill_chunk(
    conn: &mut Connection,
    chunk: &TblEntriesChunk,
) -> Result<bool> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let progress: Option<(i64, bool)> = tx
        .query_row(
            "SELECT through, done FROM maintenance WHERE task=?1",
            [LOG_TBL_ENTRIES_BACKFILL],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((through, false)) = progress else {
        tx.commit()?;
        return Ok(true);
    };
    if through != chunk.from_through || generation(&tx)? != chunk.generation {
        tx.commit()?;
        return Ok(false);
    }
    {
        let mut insert = tx.prepare_cached(
            "INSERT OR IGNORE INTO log_tbl_entries(tbl, seq, key, thread_id, owned)
             SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS(SELECT 1 FROM log WHERE seq=?2)",
        )?;
        for (tbl, seq, key, thread_id, owned) in &chunk.entries {
            insert.execute(params![tbl, seq, key, thread_id, owned])?;
        }
    }
    tx.execute(
        "INSERT INTO maintenance(task, through, done) VALUES(?1, ?2, ?3)
         ON CONFLICT(task) DO UPDATE SET through=excluded.through, done=excluded.done",
        params![LOG_TBL_ENTRIES_BACKFILL, chunk.next_through, chunk.done],
    )?;
    tx.commit()?;
    Ok(chunk.done)
}

/// Whether the log still holds every entry after `after` of store
/// `generation`: the cursor is this store's, not past the head `through`,
/// and not older than the oldest entry kept.
pub fn holds(conn: &Connection, generation: &str, after: i64, through: i64) -> Result<bool> {
    Ok(generation == self::generation(conn)? && after <= through && kept_after(conn, after)?)
}

/// Whether the log still holds every entry it ever had after `after`. A
/// reader that asks once it has read its entries learns whether it read
/// them all: entries go from the oldest end only. One statement, so the
/// oldest entry and an emptied log's head are read in one snapshot: an
/// entry committed between two reads would make a cursor at an empty
/// log's head look passed over.
pub fn kept_after(conn: &Connection, after: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT ?1>=coalesce(min(seq)-1,(SELECT seq FROM sqlite_sequence WHERE name='log'),0) FROM log",
        )?
        .query_row([after], |row| row.get(0))?)
}

/// The newest seq the log ever held: of an emptied log, the seq before
/// its next entry's, so a cursor read then is not behind that entry.
pub fn head(conn: &Connection) -> Result<Seq> {
    Ok(Seq(conn.query_row(
        "SELECT coalesce(max(seq),(SELECT seq FROM sqlite_sequence WHERE name='log'),0) FROM log",
        [],
        |row| row.get(0),
    )?))
}

/// The newest change per row after `after`, at most `limits.rows` log rows
/// and about `limits.bytes` of row bodies (always at least one entry).
pub fn tail_batch(conn: &Connection, after: Seq, scope: Scope, limits: Limits) -> Result<Batch> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?;
    let snapshot_head = head(conn)?;
    let sql = match scope {
        Scope::All => {
            "SELECT seq, tbl, key, thread_id FROM log WHERE seq>?1 AND seq<=?2 ORDER BY seq LIMIT ?3"
        }
        Scope::Owned => {
            "SELECT seq, tbl, key, thread_id FROM log INDEXED BY log_owned WHERE owned AND seq>?1 AND seq<=?2 ORDER BY seq LIMIT ?3"
        }
        Scope::Window {
            turns: false,
            skip_fork_items: false,
        } => {
            "SELECT seq, tbl, key, thread_id FROM log INDEXED BY log_owned WHERE owned AND tbl NOT IN ('directory','turns') AND seq>?1 AND seq<=?2 ORDER BY seq LIMIT ?3"
        }
        Scope::Window {
            turns: true,
            skip_fork_items: false,
        } => {
            "SELECT seq, tbl, key, thread_id FROM log INDEXED BY log_owned WHERE owned AND tbl!='directory' AND seq>?1 AND seq<=?2 ORDER BY seq LIMIT ?3"
        }
        Scope::Window {
            turns: false,
            skip_fork_items: true,
        } => {
            "SELECT seq, tbl, key, thread_id FROM log INDEXED BY log_owned WHERE owned AND tbl NOT IN ('directory','turns') AND seq>?1 AND seq<=?2 AND NOT (tbl='items' AND EXISTS(SELECT 1 FROM fork_copy_log WHERE thread_id=log.thread_id AND log.seq<=through)) ORDER BY seq LIMIT ?3"
        }
        Scope::Window {
            turns: true,
            skip_fork_items: true,
        } => {
            "SELECT seq, tbl, key, thread_id FROM log INDEXED BY log_owned WHERE owned AND tbl!='directory' AND seq>?1 AND seq<=?2 AND NOT (tbl='items' AND EXISTS(SELECT 1 FROM fork_copy_log WHERE thread_id=log.thread_id AND log.seq<=through)) ORDER BY seq LIMIT ?3"
        }
    };
    let raw: Vec<Logged> = conn
        .prepare_cached(sql)?
        .query_map(
            params![after.0, snapshot_head.0, limits.rows as i64],
            logged,
        )?
        .collect::<rusqlite::Result<_>>()?;
    if raw.is_empty() && matches!(scope, Scope::Window { .. }) && snapshot_head > after {
        // Advance only through skipped copied fork items and durable
        // `fork_inheritance_cleared` markers (including remote peer resets on
        // a hub) so directory/turns rows alone still never move a window's cursor.
        let skipped: Option<i64> = if matches!(
            scope,
            Scope::Window {
                skip_fork_items: true,
                ..
            }
        ) {
            conn.prepare_cached(
                "SELECT max(seq) FROM log INDEXED BY log_owned
                 WHERE owned AND tbl='items' AND seq>?1 AND seq<=?2
                   AND EXISTS(SELECT 1 FROM fork_copy_log WHERE thread_id=log.thread_id AND log.seq<=through)",
            )?
            .query_row(params![after.0, snapshot_head.0], |row| row.get(0))?
        } else {
            None
        };
        let cleared: Option<i64> = conn
            .prepare_cached(
                "SELECT max(cleared_seq) FROM fork_inheritance_cleared
                 WHERE cleared_seq>?1 AND cleared_seq<=?2",
            )?
            .query_row(params![after.0, snapshot_head.0], |row| row.get(0))?;
        if let Some(through) = skipped.max(cleared) {
            return Ok(Batch {
                entries: Vec::new(),
                through: Seq(through),
                generation: generation(conn)?,
            });
        }
    }
    newest(conn, raw, after, limits)
}

/// `tail_batch` over `tables` alone and every host's rows, for a reader
/// that holds no other table, with whether more waits. A table in
/// `by_thread` is keyed by a thread first, and only its rows of `threads`
/// are read. `through` is the log's head once nothing waits, so the next
/// call does not read the other tables' entries again.
pub fn tail_tables(
    conn: &Connection,
    after: Seq,
    tables: &[&str],
    (by_thread, threads): (&[&str], &[String]),
    limits: Limits,
) -> Result<(Batch, bool)> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?;
    let head = head(conn)?;
    let read: Vec<&str> = tables.iter().chain(by_thread).copied().collect();
    let raw: Vec<Logged> = match tbl_index_mode(conn)?.source(&read)? {
        Some(source) => merge_tables(
            conn,
            source,
            (after, head),
            tables,
            (by_thread, threads),
            limits.rows,
        )?,
        None => conn
            .prepare_cached(
                "SELECT seq, tbl, key, thread_id FROM log
                WHERE seq>?1 AND seq<=?2 AND (
                    tbl IN (SELECT value FROM json_each(?3))
                    OR (tbl IN (SELECT value FROM json_each(?4))
                        AND json_extract(key,'$[0]') IN (SELECT value FROM json_each(?5))))
                ORDER BY seq LIMIT ?6",
            )?
            .query_map(
                params![
                    after.0,
                    head.0,
                    serde_json::to_string(tables)?,
                    serde_json::to_string(by_thread)?,
                    serde_json::to_string(threads)?,
                    limits.rows as i64
                ],
                logged,
            )?
            .collect::<rusqlite::Result<_>>()?,
    };
    let last = raw.last().map(|(seq, _, _, _)| *seq);
    let full = raw.len() == limits.rows;
    let mut batch = newest(conn, raw, after, limits)?;
    let more = full || last.is_some_and(|last| batch.through < last);
    if !more {
        batch.through = head;
    }
    Ok((batch, more))
}

/// The entries of one table in `(after, through]`, in seq order, read from
/// `source` (`TblIndexMode::source`).
pub(crate) fn table_range_sql(source: &str) -> String {
    format!(
        "SELECT seq, tbl, key, thread_id FROM {source} WHERE tbl=?1 AND seq>?2 AND seq<=?3 ORDER BY seq"
    )
}

/// The first `rows` entries in `(after, through]` of `tables`, and of
/// `by_thread` for `threads`, in seq order: one cursor per table on
/// `source`, merged, each stepped only when its last entry was consumed, so
/// a page reads no further into the log than its last entry.
fn merge_tables(
    conn: &Connection,
    source: &str,
    (after, through): (Seq, Seq),
    tables: &[&str],
    (by_thread, threads): (&[&str], &[String]),
    rows: usize,
) -> Result<Vec<Logged>> {
    let wanted: HashSet<&str> = threads.iter().map(String::as_str).collect();
    let read: Vec<(&str, Option<&HashSet<&str>>)> = tables
        .iter()
        .map(|table| (*table, None))
        .chain(
            by_thread
                .iter()
                .filter(|_| !wanted.is_empty())
                .map(|table| (*table, Some(&wanted))),
        )
        .collect();
    let sql = table_range_sql(source);
    let mut statements = read
        .iter()
        .map(|_| conn.prepare(&sql))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut cursors = statements
        .iter_mut()
        .zip(&read)
        .map(|(statement, (table, _))| statement.query(params![table, after.0, through.0]))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut heads: Vec<Option<Logged>> = vec![None; cursors.len()];
    let mut open = vec![true; cursors.len()];
    let mut raw = Vec::new();
    while raw.len() < rows {
        for (index, cursor) in cursors.iter_mut().enumerate() {
            if open[index] && heads[index].is_none() {
                heads[index] = cursor.next()?.map(logged).transpose()?;
                open[index] = heads[index].is_some();
            }
        }
        let Some((_, index)) = heads
            .iter()
            .enumerate()
            .filter_map(|(index, head)| Some((head.as_ref()?.0, index)))
            .min()
        else {
            break;
        };
        let Some(entry) = heads[index].take() else {
            break;
        };
        let kept = read[index].1.is_none_or(|wanted| {
            key_thread(&entry.2).is_some_and(|thread| wanted.contains(thread.as_str()))
        });
        if kept {
            raw.push(entry);
        }
    }
    Ok(raw)
}

/// The thread a key keyed by a thread first names: the first element of its
/// JSON array, when that is a string.
fn key_thread(key: &str) -> Option<String> {
    let serde_json::Value::Array(parts) = serde_json::from_str::<serde_json::Value>(key).ok()?
    else {
        return None;
    };
    match parts.into_iter().next()? {
        serde_json::Value::String(thread) => Some(thread),
        _ => None,
    }
}

/// The first entry this host owns of each thread's rows of each of `tables`
/// in `(after, through]`, oldest first, read from `source`
/// (`TblIndexMode::source`): `(seq, tbl, thread_id)`.
pub(crate) fn first_owned_touches(
    conn: &Connection,
    source: &str,
    tables: &[&str],
    (after, through): (i64, i64),
) -> Result<Vec<(i64, String, Option<String>)>> {
    let mut statement = conn.prepare_cached(&format!(
        "SELECT min(seq), tbl, thread_id FROM {source}
            WHERE tbl=?1 AND owned AND seq>?2 AND seq<=?3 GROUP BY thread_id"
    ))?;
    let mut touches = Vec::new();
    for table in tables {
        let mut rows = statement.query(params![table, after, through])?;
        while let Some(row) = rows.next()? {
            touches.push((row.get(0)?, row.get(1)?, row.get(2)?));
        }
    }
    touches.sort_by_key(|(seq, ..)| *seq);
    Ok(touches)
}

type Logged = (Seq, String, String, Option<String>);

/// The most bytes of JSON an `Entry` adds around its fields' values.
pub const ENTRY_JSON: usize = 64;

fn logged(row: &rusqlite::Row<'_>) -> rusqlite::Result<Logged> {
    Ok((Seq(row.get(0)?), row.get(1)?, row.get(2)?, row.get(3)?))
}

/// The newest change per row of `raw`, read now, up to about
/// `limits.bytes` of row bodies (always at least one entry).
fn newest(conn: &Connection, raw: Vec<Logged>, after: Seq, limits: Limits) -> Result<Batch> {
    let Some(last) = raw.last().map(|(seq, _, _, _)| *seq) else {
        return Ok(Batch {
            entries: Vec::new(),
            through: after,
            generation: generation(conn)?,
        });
    };
    let mut seen = HashSet::new();
    let mut latest: Vec<Logged> = raw
        .into_iter()
        .rev()
        .filter(|(_, tbl, key, _)| seen.insert((tbl.clone(), key.clone())))
        .collect();
    latest.reverse();
    let mut lookups: HashMap<String, String> = HashMap::new();
    let mut entries = Vec::with_capacity(latest.len());
    let mut bytes = 0;
    for (seq, tbl, key, thread) in latest {
        let lookup = match lookups.get(&tbl) {
            Some(sql) => sql,
            None => {
                let shape = Shape::read(conn, &tbl)?;
                let sql = format!(
                    "SELECT {row} FROM {tbl} WHERE {matches}",
                    row = shape.row_json(),
                    matches = shape.matches_key("?1"),
                );
                lookups.entry(tbl.clone()).or_insert(sql)
            }
        };
        let row: Option<String> = conn
            .prepare_cached(lookup)?
            .query_row([&key], |row| row.get(0))
            .optional()
            .with_context(|| format!("reading {tbl} row {key} for log seq {}", seq.0))?;
        bytes += row.as_ref().map_or(0, String::len)
            + key.len()
            + tbl.len()
            + thread.as_ref().map_or(0, String::len)
            + ENTRY_JSON;
        let row = row.map(RawValue::from_string).transpose()?;
        entries.push(Entry {
            seq,
            tbl,
            key,
            thread,
            row,
        });
        if bytes >= limits.bytes {
            return Ok(Batch {
                entries,
                through: seq,
                generation: generation(conn)?,
            });
        }
    }
    Ok(Batch {
        entries,
        through: last,
        generation: generation(conn)?,
    })
}

/// Writes another host's entries into this store, in one transaction the
/// caller commits. Rows written here log as not owned, so they are never
/// served to a peer.
pub fn apply(conn: &Connection, origin: &str, entries: &[Entry]) -> Result<()> {
    conn.execute("INSERT INTO log_applying VALUES(?1)", [origin])?;
    conn.pragma_update(None, "defer_foreign_keys", true)?;
    let mut shapes: HashMap<&str, Shape> = HashMap::new();
    for entry in entries {
        let Some(table) = TABLES.iter().find(|table| table.name == entry.tbl) else {
            bail!(
                "log seq {} names table {}, which this host does not replicate",
                entry.seq.0,
                entry.tbl
            );
        };
        let shape = match shapes.get(table.name) {
            Some(shape) => shape,
            None => shapes
                .entry(table.name)
                .or_insert(Shape::read(conn, table.name)?),
        };
        apply_entry(conn, table.name, shape, origin, entry).with_context(|| {
            format!(
                "applying {} row {} from {origin} at seq {}",
                entry.tbl, entry.key, entry.seq.0
            )
        })?;
    }
    conn.execute("DELETE FROM log_applying", [])?;
    Ok(())
}

fn apply_entry(
    conn: &Connection,
    name: &str,
    shape: &Shape,
    origin: &str,
    entry: &Entry,
) -> Result<()> {
    let written: Vec<&String> = shape
        .columns
        .iter()
        .filter(|column| !(shape.local_id && shape.key.contains(column)))
        .collect();
    let values = |param: &str| {
        written
            .iter()
            .map(|column| format!("json_extract({param},'$.{column}')"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let updates = written
        .iter()
        .filter(|column| shape.local_id || !shape.key.contains(column))
        .map(|column| format!("{column}=excluded.{column}"))
        .collect::<Vec<_>>();
    let on_conflict = if updates.is_empty() {
        "DO NOTHING".to_owned()
    } else {
        format!("DO UPDATE SET {}", updates.join(","))
    };
    let columns = written
        .iter()
        .map(|column| column.as_str())
        .collect::<Vec<_>>()
        .join(",");
    match (&entry.row, shape.local_id) {
        (Some(row), true) => {
            conn.prepare_cached(&format!(
                "INSERT INTO {name}(origin,origin_key,{columns}) VALUES(?1,?2,{values}) ON CONFLICT(origin,origin_key) {on_conflict}",
                values = values("?3"),
            ))?
            .execute(params![origin, entry.key, row.get()])?;
        }
        (None, true) => {
            conn.prepare_cached(&format!(
                "DELETE FROM {name} WHERE origin=?1 AND origin_key=?2"
            ))?
            .execute(params![origin, entry.key])?;
        }
        (Some(row), false) => {
            conn.prepare_cached(&format!(
                "INSERT INTO {name}({columns}) VALUES({values}) ON CONFLICT({key}) {on_conflict}",
                values = values("?1"),
                key = shape.key.join(","),
            ))?
            .execute([row.get()])?;
        }
        (None, false) => {
            conn.prepare_cached(&format!(
                "DELETE FROM {name} WHERE {matches}",
                matches = shape.matches_key("?1"),
            ))?
            .execute([&entry.key])?;
        }
    }
    Ok(())
}
