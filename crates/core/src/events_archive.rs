//! Cold thread events. A thread's model reads its history from its latest
//! compaction on (`Store::history`), so the payload events before that
//! compaction are read again only by a fork at an earlier message, a whole
//! fork, a snapshot and a rehydration. This module moves those events out of
//! the `events` table into zstd-compressed segments of JSON lines, kept in
//! the host-local `events_archive_segments` table of the same database, and
//! reads them back for those readers, so every reader sees the same rows it
//! saw before. Being in the database, a segment travels with every copy of
//! it (a snapshot, a backup, a `VACUUM INTO`), whatever build makes the copy.
//!
//! What moves, and what never does:
//!
//! - Only rows of [`KINDS`] of a thread this host owns, written here
//!   (`origin IS NULL`), before the newest of the thread's compactions that
//!   is older than [`Limits::min_age`]. None of these kinds is in the change
//!   log (`log::TABLES` logs `events` only for the stats kinds), so no peer
//!   and no `SnapshotSince` ever reads them.
//! - Never a `compaction`, `memoryItem`, status, usage or any other control
//!   or stats row: counts, the latest of a kind, `max(seq)` and analytics read
//!   those.
//! - Never the welcome message's `modelItem`, nor the newest user `modelItem`
//!   before the latest compaction, which `Store::history` names as the input
//!   when the compaction summarized every user message away. A build that
//!   cannot read the archive therefore still reads the same model history.
//!
//! One short write transaction records a segment, compressed beforehand,
//! and deletes exactly its rows, or changes nothing when any of them is gone.
//! A reader reads the segments and the hot rows in one read transaction, so
//! each row is seen once. A pass and a rehydration never run at once.
//!
//! Nothing archives in the background yet: this build reads archived rows
//! wherever they are, and [`Store::archive_cold_events`] archives on request,
//! so that once every build a host may roll back to reads them a later one
//! can archive on its own. While any row is archived the store's
//! `PRAGMA user_version` is 4 ([`fence`]), which every build from before the
//! archive refuses to open; [`Store::rehydrate_cold_events`] puts every row
//! back and the version drops again.

use std::{
    io::BufRead,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::store::Store;

/// The local tables that hold what is archived: each segment, its bytes
/// included, and how far each thread's rows were considered. Neither is replicated (`log::LOCAL`).
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS events_archive_segments(thread_id TEXT NOT NULL, first_seq INTEGER NOT NULL, last_seq INTEGER NOT NULL, rows INTEGER NOT NULL, bytes INTEGER NOT NULL, stored INTEGER NOT NULL, sha256 TEXT NOT NULL, data BLOB NOT NULL, PRIMARY KEY(thread_id, first_seq));
    CREATE TABLE IF NOT EXISTS events_archive_threads(thread_id TEXT PRIMARY KEY, through INTEGER NOT NULL, anchor INTEGER);";

/// The event kinds that may move to the archive, as an SQL list.
pub const KINDS: &str = "('modelItem','durableItem','workspaceItem','placeholderItem','hostedItem','heldMoved','tickFolded','toolOutputCapture','item','notification')";

/// The zstd level segments are written at.
const LEVEL: i32 = 9;

/// How much one archived segment, and so one write transaction, holds, and
/// how old a compaction must be before the rows before it move.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub rows: usize,
    pub bytes: usize,
    pub min_age: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            rows: 128,
            bytes: 256 << 10,
            min_age: Duration::from_secs(3_600),
        }
    }
}

/// One archived event: the `events` row as it was.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColdEvent {
    pub seq: i64,
    pub at: String,
    pub thread_id: String,
    pub body: String,
}

/// A segment's row in `events_archive_segments`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub thread_id: String,
    pub first_seq: i64,
    pub last_seq: i64,
    pub rows: i64,
    /// The rows' body bytes.
    pub bytes: i64,
    /// The compressed bytes' size.
    pub stored: i64,
    /// SHA-256 of the compressed bytes.
    pub sha256: String,
}

/// A segment and its compressed bytes, ready to record.
#[derive(Debug)]
pub struct Encoded {
    pub segment: Segment,
    pub data: Vec<u8>,
}

/// Rows read for one segment, or none when the thread's scan reached its
/// bound with nothing left to move.
#[derive(Debug)]
pub struct Batch {
    pub thread_id: String,
    pub rows: Vec<ColdEvent>,
    /// Every row of the thread before this seq was considered.
    pub through: i64,
    /// The input `Store::history` names, which stays in `events`.
    pub anchor: Option<i64>,
    /// Whether the scan reached its bound.
    pub done: bool,
}

/// What a pass moved, and how long each write transaction held the store.
#[derive(Debug, Default)]
pub struct Report {
    pub threads: usize,
    pub segments: usize,
    pub rows: usize,
    pub bytes: i64,
    pub stored: i64,
    pub holds: Vec<Duration>,
}

impl Report {
    /// The `p`th percentile write-lock hold, `0.0..=1.0`.
    pub fn hold_percentile(&self, p: f64) -> Duration {
        let mut holds = self.holds.clone();
        holds.sort();
        let Some(last) = holds.len().checked_sub(1) else {
            return Duration::ZERO;
        };
        holds[((last as f64) * p).round() as usize]
    }
}

/// What one `reclaim_cold_pages` step did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reclaimed {
    /// Whether the store reclaims pages incrementally (`auto_vacuum =
    /// INCREMENTAL`); a store made before it reuses freed pages instead.
    pub incremental: bool,
    pub freed: i64,
    /// Free pages left.
    pub free: i64,
}

/// The `PRAGMA user_version` a store holding archived events needs: 4, which
/// every build from before the archive refuses to open ("older than the
/// store"), so none reads a store whose forks and snapshots would miss rows.
/// 0 when none is archived. `store::ensure_flag_schema_version_conn` keeps
/// the version at least this.
pub fn fence(conn: &Connection) -> Result<i64> {
    if !has_schema(conn)? {
        return Ok(0);
    }
    let archived: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM events_archive_segments)",
        [],
        |row| row.get(0),
    )?;
    Ok(if archived { 4 } else { 0 })
}

fn has_schema(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='events_archive_segments')",
        [],
        |row| row.get(0),
    )?)
}

fn segment(row: &rusqlite::Row<'_>) -> rusqlite::Result<Segment> {
    Ok(Segment {
        thread_id: row.get(0)?,
        first_seq: row.get(1)?,
        last_seq: row.get(2)?,
        rows: row.get(3)?,
        bytes: row.get(4)?,
        stored: row.get(5)?,
        sha256: row.get(6)?,
    })
}

const SEGMENT_COLUMNS: &str = "thread_id, first_seq, last_seq, rows, bytes, stored, sha256";

/// `thread`'s segments holding a row at or before `through`, in seq order.
pub fn segments(conn: &Connection, thread: &str, through: i64) -> Result<Vec<Segment>> {
    let mut statement = conn.prepare_cached(&format!(
        "SELECT {SEGMENT_COLUMNS} FROM events_archive_segments WHERE thread_id=?1 AND first_seq<=?2 ORDER BY first_seq"
    ))?;
    let segments = statement.query_map(params![thread, through], segment)?;
    Ok(segments.collect::<rusqlite::Result<_>>()?)
}

/// The newest archived seq of `thread`, if any row of it is archived.
pub fn newest_cold_seq(conn: &Connection, thread: &str) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT max(last_seq) FROM events_archive_segments WHERE thread_id=?1",
        [thread],
        |row| row.get(0),
    )?)
}

/// Encodes `rows` as a segment's bytes, checked to decode back to them.
fn encode(rows: &[ColdEvent]) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut raw, row)?;
        raw.push(b'\n');
    }
    let compressed = zstd::bulk::compress(&raw, LEVEL).context("compressing cold events")?;
    let back = zstd::bulk::decompress(&compressed, raw.len())
        .context("checking compressed cold events")?;
    ensure!(back == raw, "compressed cold events do not decode back");
    Ok(compressed)
}

/// Reads `segment`'s rows and checks they are the ones recorded.
pub fn load(conn: &Connection, segment: &Segment) -> Result<Vec<ColdEvent>> {
    let what = || {
        format!(
            "archived events {}..={} of thread {}",
            segment.first_seq, segment.last_seq, segment.thread_id
        )
    };
    let bytes: Vec<u8> = conn
        .query_row(
            "SELECT data FROM events_archive_segments WHERE thread_id=?1 AND first_seq=?2",
            params![segment.thread_id, segment.first_seq],
            |row| row.get(0),
        )
        .with_context(what)?;
    ensure!(
        bytes.len() as i64 == segment.stored
            && hex::encode(Sha256::digest(&bytes)) == segment.sha256,
        "{} are not the bytes recorded for them",
        what()
    );
    let mut rows = Vec::with_capacity(usize::try_from(segment.rows).unwrap_or_default());
    let decoder = zstd::stream::Decoder::new(&bytes[..])?;
    for line in std::io::BufReader::new(decoder).lines() {
        let row: ColdEvent = serde_json::from_str(&line?).with_context(what)?;
        rows.push(row);
    }
    ensure!(
        rows.len() as i64 == segment.rows
            && rows.first().map(|row| row.seq) == Some(segment.first_seq)
            && rows.last().map(|row| row.seq) == Some(segment.last_seq)
            && rows.iter().all(|row| row.thread_id == segment.thread_id),
        "{} do not hold the rows recorded for them",
        what()
    );
    Ok(rows)
}

/// Calls `each` with every archived row of `thread` whose seq is in `seqs`,
/// a segment at a time in the order of their first seqs, reading only the
/// segments that overlap them. A segment holding a former input anchor
/// overlaps others, so rows are in seq order within a segment, not across
/// them: a caller after the newest match uses [`newest`].
pub fn for_each(
    conn: &Connection,
    thread: &str,
    seqs: std::ops::RangeInclusive<i64>,
    mut each: impl FnMut(ColdEvent) -> Result<()>,
) -> Result<()> {
    if !has_schema(conn)? {
        return Ok(());
    }
    let segments: Vec<Segment> = segments(conn, thread, *seqs.end())?
        .into_iter()
        .filter(|segment| segment.last_seq >= *seqs.start())
        .collect();
    for segment in segments {
        for row in load(conn, &segment)? {
            if seqs.contains(&row.seq) {
                each(row)?;
            }
        }
    }
    Ok(())
}

/// How many archived rows of `thread` lie at or before `through`, reading
/// only the segments that straddle it.
pub fn count_through(conn: &Connection, thread: &str, through: i64) -> Result<i64> {
    if !has_schema(conn)? {
        return Ok(0);
    }
    let mut count = 0;
    let mut straddling = Vec::new();
    for segment in segments(conn, thread, through)? {
        if segment.last_seq <= through {
            count += segment.rows;
        } else {
            straddling.push(segment);
        }
    }
    for segment in straddling {
        count += load(conn, &segment)?
            .iter()
            .filter(|row| row.seq <= through)
            .count() as i64;
    }
    Ok(count)
}

/// The table a fork reads `thread`'s events through `through` from: `events`
/// itself, or, when some of them are archived, `temp.fork_source` holding
/// the archived and the hot rows, each once. Read in the caller's read
/// transaction, so a segment moving meanwhile is seen once.
pub fn fork_source(conn: &Connection, thread: &str, through: i64) -> Result<&'static str> {
    if !has_schema(conn)? || segments(conn, thread, through)?.is_empty() {
        return Ok("main.events");
    }
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS fork_source(seq INTEGER PRIMARY KEY, at TEXT NOT NULL,
            thread_id TEXT, body TEXT NOT NULL);
         DELETE FROM temp.fork_source;",
    )?;
    {
        let mut insert = conn.prepare_cached(
            "INSERT OR IGNORE INTO temp.fork_source(seq,at,thread_id,body) VALUES(?1,?2,?3,?4)",
        )?;
        for_each(conn, thread, 0..=through, |row| {
            insert.execute(params![row.seq, row.at, row.thread_id, row.body])?;
            Ok(())
        })?;
    }
    conn.execute(
        "INSERT OR REPLACE INTO temp.fork_source(seq,at,thread_id,body)
         SELECT seq,at,thread_id,body FROM main.events WHERE thread_id=?1 AND seq<=?2",
        params![thread, through],
    )?;
    Ok("temp.fork_source")
}

/// The archived row of `thread` with the highest seq in `seqs` whose body
/// `matches`, reading segments newest first and stopping at the first that
/// cannot hold a newer one.
pub fn newest(
    conn: &Connection,
    thread: &str,
    seqs: std::ops::RangeInclusive<i64>,
    matches: impl Fn(&Value) -> bool,
) -> Result<Option<ColdEvent>> {
    if !has_schema(conn)? {
        return Ok(None);
    }
    let mut segments: Vec<Segment> = segments(conn, thread, *seqs.end())?
        .into_iter()
        .filter(|segment| segment.last_seq >= *seqs.start())
        .collect();
    segments.sort_by_key(|segment| std::cmp::Reverse(segment.last_seq));
    let mut newest: Option<ColdEvent> = None;
    for segment in segments {
        if newest
            .as_ref()
            .is_some_and(|newest| newest.seq > segment.last_seq)
        {
            break;
        }
        for row in load(conn, &segment)? {
            if seqs.contains(&row.seq)
                && newest.as_ref().is_none_or(|newest| row.seq > newest.seq)
                && matches(&serde_json::from_str(&row.body)?)
            {
                newest = Some(row);
            }
        }
    }
    Ok(newest)
}

/// The newest archived user `modelItem` of `thread` in `seqs` whose id is not
/// in `hot_folded` or recorded by an archived `tickFolded` event. Reads
/// segments newest-first and stops on the first matching segment (a tick's
/// `tickFolded` event always has a higher seq than its tick `modelItem`, so
/// accumulating `tickFolded` ids per segment newest-first is exact).
pub fn newest_unfolded_user_input(
    conn: &Connection,
    thread: &str,
    seqs: std::ops::RangeInclusive<i64>,
    hot_folded: &std::collections::HashSet<String>,
) -> Result<Option<ColdEvent>> {
    if !has_schema(conn)? {
        return Ok(None);
    }
    let mut segments: Vec<Segment> = segments(conn, thread, *seqs.end())?
        .into_iter()
        .filter(|segment| segment.last_seq >= *seqs.start())
        .collect();
    segments.sort_by_key(|segment| std::cmp::Reverse(segment.last_seq));
    let mut folded = hot_folded.clone();
    let mut newest: Option<ColdEvent> = None;
    for segment in segments {
        if newest
            .as_ref()
            .is_some_and(|newest| newest.seq > segment.last_seq)
        {
            break;
        }
        let rows = load(conn, &segment)?;
        for row in &rows {
            if seqs.contains(&row.seq)
                && let Ok(body) = serde_json::from_str::<Value>(&row.body)
                && body["kind"] == "tickFolded"
                && let Some(id) = body["tickId"].as_str()
            {
                folded.insert(id.to_owned());
            }
        }
        for row in rows {
            if seqs.contains(&row.seq) && newest.as_ref().is_none_or(|newest| row.seq > newest.seq)
            {
                let body: Value = serde_json::from_str(&row.body)?;
                if body["kind"] == "modelItem"
                    && body["item"]["role"] == "user"
                    && body["item"]["id"]
                        .as_str()
                        .is_some_and(|id| !folded.contains(id))
                {
                    newest = Some(row);
                }
            }
        }
    }
    Ok(newest)
}

/// The newest archived event of `thread` that a fork at message `item`
/// starts from: its `notification`, or its `modelItem` message.
pub fn newest_message_seq(conn: &Connection, thread: &str, item: &str) -> Result<Option<i64>> {
    Ok(newest(conn, thread, 0..=i64::MAX, |body| {
        let kind = body["kind"].as_str();
        body["item"]["id"].as_str() == Some(item)
            && (kind == Some("notification")
                || (kind == Some("modelItem") && body["item"]["type"] == "message"))
    })?
    .map(|row| row.seq))
}

/// Compresses `batch`'s rows as a segment. Holds no lock.
pub fn encode_segment(batch: &Batch) -> Result<Encoded> {
    let (Some(first), Some(last)) = (batch.rows.first(), batch.rows.last()) else {
        bail!("an empty batch has no segment");
    };
    let data = encode(&batch.rows)?;
    Ok(Encoded {
        segment: Segment {
            thread_id: batch.thread_id.clone(),
            first_seq: first.seq,
            last_seq: last.seq,
            rows: batch.rows.len() as i64,
            bytes: batch.rows.iter().map(|row| row.body.len() as i64).sum(),
            stored: data.len() as i64,
            sha256: hex::encode(Sha256::digest(&data)),
        },
        data,
    })
}

impl Store {
    /// The threads whose cold events may move: this host's, not deleted,
    /// not being set up or copied, with a compaction.
    pub fn cold_event_candidates(&self) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT id FROM threads t WHERE json_extract(body,'$.host')=?1
                AND coalesce(json_extract(body,'$.deleted'),0)=0
                AND json_extract(body,'$.setup') IS NULL
                AND EXISTS(SELECT 1 FROM events INDEXED BY events_kind_thread
                    WHERE json_extract(body,'$.kind')='compaction' AND thread_id=t.id)
             ORDER BY id",
        )?;
        let ids = statement.query_map([&self.host], |row| row.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    /// The next rows of `thread` to archive, in one read transaction: at
    /// most `limits.rows` rows and about `limits.bytes` of bodies. `None`
    /// when nothing is new since the last pass.
    pub fn next_cold_batch(&self, thread: &str, limits: &Limits) -> Result<Option<Batch>> {
        let _snapshot = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        let bound: Option<i64> = self
            .conn
            .query_row(
                "SELECT seq FROM events INDEXED BY events_kind_thread
                 WHERE json_extract(body,'$.kind')='compaction' AND thread_id=?1
                    AND julianday(at) <= julianday('now', ?2)
                 ORDER BY seq DESC LIMIT 1",
                params![thread, format!("-{} seconds", limits.min_age.as_secs())],
                |row| row.get(0),
            )
            .optional()?;
        let Some(bound) = bound else {
            return Ok(None);
        };
        let (considered, kept): (i64, Option<i64>) = self
            .conn
            .query_row(
                "SELECT through, anchor FROM events_archive_threads WHERE thread_id=?1",
                [thread],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or((0, None));
        if considered >= bound {
            return Ok(None);
        }
        // `Store::history`'s input when the latest compaction summarized
        // every user message away.
        let anchor: Option<i64> = self
            .conn
            .query_row(
                "SELECT seq FROM events INDEXED BY events_kind_thread
                 WHERE json_extract(body,'$.kind')='modelItem' AND thread_id=?1
                    AND seq<(SELECT coalesce(max(seq),0) FROM events INDEXED BY events_kind_thread
                        WHERE json_extract(body,'$.kind')='compaction' AND thread_id=?1)
                    AND json_extract(body,'$.item.role')='user' AND json_extract(body,'$.item.id') IS NOT NULL
                    AND NOT EXISTS(SELECT 1 FROM events f INDEXED BY events_kind_thread
                        WHERE f.thread_id=?1 AND json_extract(f.body,'$.kind')='tickFolded'
                            AND json_extract(f.body,'$.tickId')=json_extract(events.body,'$.item.id'))
                 ORDER BY seq DESC LIMIT 1",
                [thread],
                |row| row.get(0),
            )
            .optional()?;
        let event = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ColdEvent> {
            Ok(ColdEvent {
                seq: row.get(0)?,
                at: row.get(1)?,
                thread_id: row.get(2)?,
                body: row.get(3)?,
            })
        };
        let mut rows = Vec::new();
        let mut bytes = 0;
        // The input an earlier pass kept, which a later compaction replaced.
        // One before the rows already considered is read alone, ahead of
        // the rest; one after them comes with the rest.
        if let Some(former) = kept.filter(|former| Some(*former) != anchor && *former < considered)
        {
            let row = self
                .conn
                .query_row(
                    "SELECT seq, at, thread_id, body FROM events WHERE seq=?1 AND thread_id=?2 AND origin IS NULL",
                    params![former, thread],
                    event,
                )
                .optional()?;
            if let Some(row) = row {
                bytes += row.body.len();
                rows.push(row);
            }
        }
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT seq, at, thread_id, body FROM events INDEXED BY events_thread
             WHERE thread_id=?1 AND seq>=?2 AND seq<?3 AND origin IS NULL
                AND json_extract(body,'$.kind') IN {KINDS} AND seq IS NOT ?4
                AND NOT (json_extract(body,'$.kind')='modelItem' AND json_extract(body,'$.source') IS 'welcome')
             ORDER BY seq"
        ))?;
        let mut found = statement.query(params![thread, considered, bound, anchor])?;
        while let Some(row) = found.next()? {
            if rows.len() >= limits.rows || (!rows.is_empty() && bytes >= limits.bytes) {
                let through = row.get(0)?;
                return Ok(Some(Batch {
                    thread_id: thread.to_owned(),
                    rows,
                    through,
                    anchor,
                    done: false,
                }));
            }
            let row = event(row)?;
            bytes += row.body.len();
            rows.push(row);
        }
        Ok(Some(Batch {
            thread_id: thread.to_owned(),
            rows,
            through: bound,
            anchor,
            done: true,
        }))
    }

    /// Records `encoded`, made from `batch`, and deletes exactly its rows, in
    /// one write transaction. False, with nothing changed, when a row is gone
    /// or the thread deleted meanwhile.
    pub fn commit_cold_batch(&mut self, batch: &Batch, encoded: Option<&Encoded>) -> Result<bool> {
        let tx = self.conn.write_transaction()?;
        let live: bool = tx
            .query_row(
                "SELECT coalesce(json_extract(body,'$.deleted'),0)=0 FROM threads WHERE id=?1",
                [&batch.thread_id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if !live {
            return Ok(false);
        }
        if let Some(Encoded { segment, data }) = encoded {
            {
                let mut delete = tx.prepare_cached(
                    "DELETE FROM events WHERE seq=?1 AND thread_id=?2 AND origin IS NULL",
                )?;
                for row in &batch.rows {
                    if delete.execute(params![row.seq, row.thread_id])? != 1 {
                        return Ok(false);
                    }
                }
            }
            tx.execute(
                &format!(
                    "INSERT INTO events_archive_segments({SEGMENT_COLUMNS}, data) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)"
                ),
                params![
                    segment.thread_id,
                    segment.first_seq,
                    segment.last_seq,
                    segment.rows,
                    segment.bytes,
                    segment.stored,
                    segment.sha256,
                    data
                ],
            )?;
            crate::store::ensure_flag_schema_version_conn(&tx, 4)?;
        }
        tx.execute(
            "INSERT INTO events_archive_threads(thread_id, through, anchor) VALUES(?1,?2,?3)
             ON CONFLICT(thread_id) DO UPDATE SET through=max(through, excluded.through), anchor=excluded.anchor",
            params![batch.thread_id, batch.through, batch.anchor],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Puts every archived event back into `events`, a segment per short
    /// write transaction: the inverse of archiving. A deleted thread's
    /// segments are left to its purge. Once none is left the store's version
    /// drops below the archive's fence, so a build from before the archive
    /// opens it again. Returns the rows put back.
    pub fn rehydrate_cold_events(&mut self) -> Result<usize> {
        let _exclusive = EXCLUSIVE.lock();
        let mut restored = 0;
        loop {
            let next = {
                let _snapshot = self.conn.unchecked_transaction()?;
                let next = self
                    .conn
                    .query_row(
                        &format!(
                            "SELECT {SEGMENT_COLUMNS} FROM events_archive_segments
                             WHERE thread_id NOT IN (SELECT id FROM threads INDEXED BY threads_deleted WHERE json_extract(body,'$.deleted')=1)
                             ORDER BY thread_id, first_seq LIMIT 1"
                        ),
                        [],
                        segment,
                    )
                    .optional()?;
                next.map(|segment| Ok::<_, anyhow::Error>((load(&self.conn, &segment)?, segment)))
                    .transpose()?
            };
            let Some((rows, segment)) = next else {
                return Ok(restored);
            };
            if self.restore_segment(&segment, &rows)? {
                restored += rows.len();
            }
        }
    }

    /// Puts `rows`, read from `segment`, back into `events` and forgets the
    /// segment, in one write transaction. False, with nothing changed, when
    /// the segment is no longer recorded.
    fn restore_segment(&mut self, segment: &Segment, rows: &[ColdEvent]) -> Result<bool> {
        let tx = self.conn.write_transaction()?;
        // A deleted thread's rows are purged, not put back.
        if crate::store::deleted(&tx, &segment.thread_id)? {
            return Ok(false);
        }
        if tx.execute(
            "DELETE FROM events_archive_segments WHERE thread_id=?1 AND first_seq=?2",
            params![segment.thread_id, segment.first_seq],
        )? != 1
        {
            return Ok(false);
        }
        {
            let mut insert = tx.prepare_cached(
                "INSERT OR IGNORE INTO events(seq,at,thread_id,body) VALUES(?1,?2,?3,?4)",
            )?;
            for row in rows {
                insert.execute(params![row.seq, row.at, row.thread_id, row.body])?;
            }
        }
        // The thread's cursor and anchor go with its last segment.
        tx.execute(
            "DELETE FROM events_archive_threads WHERE thread_id=?1
                AND NOT EXISTS(SELECT 1 FROM events_archive_segments WHERE thread_id=?1)",
            [&segment.thread_id],
        )?;
        crate::store::sync_flag_schema_version_conn(&tx)?;
        tx.commit()?;
        Ok(true)
    }

    /// Returns up to `pages` free pages to the file system when the store
    /// reclaims incrementally (`auto_vacuum = INCREMENTAL`, every store made
    /// since cold events were archived); a store made before reuses its free
    /// pages for new rows instead, and would need a whole `VACUUM` to shrink.
    pub fn reclaim_cold_pages(&mut self, pages: i64) -> Result<Reclaimed> {
        let free = |conn: &Connection| -> Result<i64> {
            Ok(conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?)
        };
        let mode: i64 = self
            .conn
            .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
        let before = free(&self.conn)?;
        if mode != 2 || before == 0 || pages <= 0 {
            return Ok(Reclaimed {
                incremental: mode == 2,
                freed: 0,
                free: before,
            });
        }
        {
            let mut statement = self
                .conn
                .prepare(&format!("PRAGMA incremental_vacuum({pages})"))?;
            let mut stepped = statement.query([])?;
            while stepped.next()?.is_some() {}
        }
        let after = free(&self.conn)?;
        Ok(Reclaimed {
            incremental: true,
            freed: before - after,
            free: after,
        })
    }

    /// Moves every thread's cold events to segments, a segment per short
    /// write transaction.
    pub fn archive_cold_events(&mut self, limits: &Limits) -> Result<Report> {
        let _exclusive = EXCLUSIVE.lock();
        let mut report = Report::default();
        for thread in self.cold_event_candidates()? {
            let mut moved = false;
            while let Some(batch) = self.next_cold_batch(&thread, limits)? {
                let encoded = if batch.rows.is_empty() {
                    None
                } else {
                    Some(encode_segment(&batch)?)
                };
                let started = Instant::now();
                let committed = self.commit_cold_batch(&batch, encoded.as_ref())?;
                report.holds.push(started.elapsed());
                if let Some(Encoded { segment, .. }) = encoded.as_ref().filter(|_| committed) {
                    moved = true;
                    report.segments += 1;
                    report.rows += batch.rows.len();
                    report.bytes += segment.bytes;
                    report.stored += segment.stored;
                }
                if batch.done || !committed {
                    break;
                }
            }
            report.threads += usize::from(moved);
        }
        Ok(report)
    }
}

/// Held by a pass and a rehydration, so neither undoes the other's work
/// part way.
static EXCLUSIVE: parking_lot::Mutex<()> = parking_lot::const_mutex(());

/// Puts every archived event of `copy`, a snapshot's copy of a store, back
/// into its `events` and forgets the segments there, so the copy holds every
/// row hot and unfenced, for a restore by any build. Returns the rows put
/// back.
pub fn rehydrate_copy(copy: &Connection) -> Result<usize> {
    if !has_schema(copy)? {
        return Ok(0);
    }
    let all: Vec<Segment> = {
        let mut statement = copy.prepare(&format!(
            "SELECT {SEGMENT_COLUMNS} FROM events_archive_segments ORDER BY thread_id, first_seq"
        ))?;
        let rows = statement.query_map([], segment)?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let tx = copy.unchecked_transaction()?;
    let mut restored = 0;
    {
        let mut insert =
            tx.prepare("INSERT OR IGNORE INTO events(seq,at,thread_id,body) VALUES(?1,?2,?3,?4)")?;
        for segment in &all {
            for row in load(&tx, segment)? {
                restored += insert.execute(params![row.seq, row.at, row.thread_id, row.body])?;
            }
        }
    }
    tx.execute_batch("DELETE FROM events_archive_segments; DELETE FROM events_archive_threads;")?;
    crate::store::sync_flag_schema_version_conn(&tx)?;
    tx.commit()?;
    Ok(restored)
}
