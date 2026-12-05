//! What a client with a cache of its own reads: the thread directory by
//! page, a thread's turns by page, then the change log's entries for the
//! tables it holds, after its cursor. A client pages `directory`, keeps
//! the `through` of its first page, and from then on calls `tail` from
//! its cursor; a row that changed while it paged has a later entry. It
//! names a thread in `want` before it pages that thread's `turns`, so no
//! change falls between the page and the tail. Every reply is bounded in
//! bytes and says whether more waits, so no call restarts from zero.

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use crate::{
    app::Core,
    log::{self, Entry, Limits, Seq},
    turn_rows,
};

/// The tables `tail` serves whole.
pub const TABLES: &[&str] = &[crate::projector::TABLE];
/// The tables `tail` serves for the threads in `want` alone.
pub const BY_THREAD: &[&str] = &[turn_rows::TABLE];
/// The most threads one `tail` may want.
pub const WANT: usize = 512;

const DEFAULT_BYTES: usize = 16 * 1024;
const MIN_BYTES: usize = 1024;
/// The largest `limitBytes`. A reply passes its limit by at most one row.
const MAX_BYTES: usize = 60 * 1024;
const ROWS: usize = 512;
/// How many folds of a thread one `turns` call waits for.
const FOLDS: usize = 3;

/// What a host tells its clients so each knows when to call `tail`: the
/// store's generation and the log seq of the newest entry `tail` serves.
/// A client whose cursor is below `head`, or of another generation, pulls.
#[derive(Default)]
pub struct Announcer {
    sent: Option<(String, Seq)>,
    /// The seq the last look read the log through: the next reads on from it.
    seen: Seq,
}

impl Announcer {
    /// The `river-pilot-sync` payload to send: when the head moved since the
    /// last one, and always when `repeat`, so a payload a relay dropped is
    /// sent again.
    pub fn due(&mut self, conn: &Connection, repeat: bool) -> Result<Option<Value>> {
        let tx = conn.unchecked_transaction()?;
        let through = log::head(&tx)?;
        self.look(&tx, through, repeat)
    }

    /// `due` for a log read through `through`. A look reads the entries
    /// after the last look's `through` up to its own and no further, so an
    /// entry committed while it runs is the next look's to find.
    pub(crate) fn look(
        &mut self,
        conn: &Connection,
        through: Seq,
        repeat: bool,
    ) -> Result<Option<Value>> {
        let generation = log::generation(conn)?;
        let head = match &self.sent {
            Some((sent, head)) if *sent == generation => {
                let newer: Option<i64> = conn.query_row(
                    "SELECT max(seq) FROM log WHERE seq>?1 AND seq<=?2
                        AND tbl IN (SELECT value FROM json_each(?3))",
                    params![
                        self.seen.0,
                        through.0,
                        serde_json::to_string(&[TABLES, BY_THREAD].concat())?
                    ],
                    |row| row.get(0),
                )?;
                newer.map_or(*head, Seq)
            }
            _ => through,
        };
        self.seen = through;
        let moved = self.sent.as_ref().is_none_or(|(_, sent)| *sent != head);
        self.sent = Some((generation.clone(), head));
        Ok((moved || repeat).then(|| json!({"generation": generation, "head": head.0})))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryArgs {
    /// Retired threads instead of the ones a sidebar lists.
    #[serde(default)]
    pub retired: bool,
    /// The `next` of the page before this one.
    #[serde(default)]
    pub after: Option<(i64, String)>,
    #[serde(default)]
    pub limit_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailArgs {
    /// The store the cursor counts in (`log::Batch::generation`).
    pub generation: String,
    pub after: i64,
    /// The threads whose turns the client holds.
    #[serde(default)]
    pub want: Vec<String>,
    #[serde(default)]
    pub limit_bytes: Option<usize>,
}

/// The `args` of a `turns` pull. Its thread fields are marked for the
/// window's registry of thread references (`thread_refs`).
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnsArgs {
    /// One thread to page.
    #[serde(default)]
    #[schemars(transform = crate::thread_refs::mark)]
    pub thread_id: Option<String>,
    /// Several threads, for the newest `limit_rows` rows of each.
    #[serde(default)]
    #[schemars(transform = crate::thread_refs::mark)]
    pub thread_ids: Vec<String>,
    /// The `before` of the page after this one; none for the newest rows.
    #[serde(default)]
    pub before: Option<i64>,
    #[serde(default)]
    pub limit_bytes: Option<usize>,
    /// The most rows wanted, when fewer than `limit_bytes` would hold.
    #[serde(default)]
    pub limit_rows: Option<usize>,
}

/// The relay call `call`, one of `directory`, `sync` and `turns`.
pub async fn answer(core: &Core, call: &str, args: Value) -> Result<Value> {
    let core = core.clone();
    match call {
        "directory" => {
            let args = serde_json::from_value::<Option<_>>(args)?.unwrap_or_default();
            crate::projector::compared(&core).await?;
            tokio::task::spawn_blocking(move || directory(&core.state.reader.lock().conn, args))
                .await
                .context("joining a directory page")?
        }
        "sync" => {
            let args = serde_json::from_value(args)?;
            crate::projector::compared(&core).await?;
            tokio::task::spawn_blocking(move || tail_folded(&core, args))
                .await
                .context("joining a sync read")?
        }
        "turns" => {
            let args = serde_json::from_value(args)?;
            tokio::task::spawn_blocking(move || turns(&core, args))
                .await
                .context("joining a turns page")?
        }
        _ => bail!("{call} is not a sync call; they are directory, sync and turns"),
    }
}

pub(crate) fn bytes(asked: Option<usize>) -> usize {
    asked.unwrap_or(DEFAULT_BYTES).clamp(MIN_BYTES, MAX_BYTES)
}

/// The query of a directory page: the rows of one placement in sidebar
/// order, after a cursor when `seek`, read in order from the
/// `directory_order` index, whose expressions these repeat. The cursor's
/// position is its own term, which is what lets the index seek to it.
pub(crate) fn page_sql(seek: bool) -> String {
    const POSITION: &str = "coalesce(json_extract(body,'$.position'),0)";
    format!(
        "SELECT id, json_object('id',id,'body',json(body)), {POSITION} FROM directory
            WHERE coalesce(json_extract(body,'$.placement')='retired',0)=?1{}
            ORDER BY {POSITION}, id",
        if seek {
            format!(" AND {POSITION}>=?2 AND ({POSITION}>?2 OR id>?3)")
        } else {
            String::new()
        }
    )
}

/// One page of directory rows in sidebar order, as entries at the log
/// head the page was read at, with `next` when more rows follow.
pub fn directory(conn: &Connection, args: DirectoryArgs) -> Result<Value> {
    let limit = bytes(args.limit_bytes);
    let tx = conn.unchecked_transaction()?;
    let through = log::head(&tx)?;
    let mut statement = tx.prepare_cached(&page_sql(args.after.is_some()))?;
    let mut rows = match &args.after {
        Some((position, id)) => statement.query(params![args.retired, position, id])?,
        None => statement.query(params![args.retired])?,
    };
    let mut entries = Vec::new();
    let mut held = 0;
    let mut last = None;
    let mut next = None;
    while let Some(row) = rows.next()? {
        if held >= limit {
            next = last;
            break;
        }
        let key: String = row.get(0)?;
        let body: String = row.get(1)?;
        held += body.len() + key.len() + crate::projector::TABLE.len() + log::ENTRY_JSON;
        last = Some((row.get::<_, i64>(2)?, key.clone()));
        entries.push(Entry {
            seq: through,
            tbl: crate::projector::TABLE.to_owned(),
            thread: None,
            key,
            row: Some(RawValue::from_string(body)?),
        });
    }
    Ok(json!({
        "entries": entries,
        "through": through,
        "generation": log::generation(&tx)?,
        "next": next,
    }))
}

/// One page of turns, newest first, as entries at the log head they
/// were read at (`asOf`). For `thread_id`, the rows before `before`, with
/// `before` in the reply when older rows follow. For `thread_ids`, the
/// newest `limit_rows` rows of each thread in turn, fewer of the thread
/// the page fills at, with the threads it did not reach in `rest`. A
/// thread with no
/// rows of this store generation, such as a retired one nothing has
/// read, is folded first.
pub fn turns(core: &Core, args: TurnsArgs) -> Result<Value> {
    let limit = bytes(args.limit_bytes);
    let mut page = Page::default();
    let (before, rest) = match (&args.thread_id, args.thread_ids.as_slice()) {
        (Some(thread), []) => {
            ensure!(
                listed(&core.state.reader.lock().conn, thread)?,
                "This host lists no thread {thread}"
            );
            let before = page.read(core, thread, args.before, limit, args.limit_rows)?;
            (before, &[][..])
        }
        (None, threads) => {
            ensure!(
                threads.len() <= WANT,
                "A turns call names {} threads; the most is {WANT}",
                threads.len()
            );
            let rows = args
                .limit_rows
                .context("A turns call for several threads needs limitRows")?;
            let mut read = 0;
            for thread in threads {
                if read > 0 && page.held >= limit {
                    break;
                }
                if listed(&core.state.reader.lock().conn, thread)? {
                    page.read(core, thread, None, limit, Some(rows))?;
                }
                read += 1;
            }
            (None, &threads[read..])
        }
        (Some(_), _) => bail!("A turns call names threadId or threadIds, not both"),
    };
    let reader = core.state.reader.lock();
    Ok(json!({
        "entries": page.entries,
        "asOf": match page.as_of {
            Some(as_of) => as_of,
            None => log::head(&reader.conn)?,
        },
        "generation": log::generation(&reader.conn)?,
        "before": before,
        "rest": rest,
    }))
}

fn listed(conn: &Connection, thread: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM directory WHERE id=?1)",
        [thread],
        |row| row.get(0),
    )?)
}

/// The query of a page of a thread's turns, newest first: before a seq
/// when `seek`, which is a term of its own so the primary key seeks to it.
pub(crate) fn turns_sql(seek: bool) -> String {
    format!(
        "SELECT seq, json_array(thread_id,seq),
                json_object('thread_id',thread_id,'seq',seq,'through',through,'items',items,'shown',shown,'body',json(body))
            FROM turns WHERE thread_id=?1{} ORDER BY seq DESC",
        if seek { " AND seq<?2" } else { "" }
    )
}

#[derive(Default)]
struct Page {
    entries: Vec<Entry>,
    held: usize,
    /// The log head the first rows were read at: the oldest of the page.
    as_of: Option<Seq>,
}

impl Page {
    /// Adds a page of `thread`'s rows, once they are rows of one fold. A
    /// listed thread with no position has none yet, or has rows of two
    /// folds while one is written (`turn_rows::write`): its fold is run,
    /// or waited for, first. So is one whose rows are behind its items:
    /// the projector folds a thread a while after its items change, and
    /// a window that paints the thread from these rows while its items
    /// load would leave out what was said since, the reply that ended
    /// the turn among it. One fold this call ran is enough: what changes
    /// after it reaches the window by the tail. The position is read in
    /// the page's snapshot.
    fn read(
        &mut self,
        core: &Core,
        thread: &str,
        before: Option<i64>,
        limit: usize,
        limit_rows: Option<usize>,
    ) -> Result<Option<i64>> {
        let mut folded = false;
        for _ in 0..FOLDS {
            let reader = core.state.reader.lock();
            let tx = reader.conn.unchecked_transaction()?;
            let current = match turn_rows::position(&tx, thread)? {
                Some(_) => folded || turn_rows::stale(&tx, thread, log::head(&tx)?)?.is_none(),
                None => !listed(&tx, thread)?,
            };
            if current {
                return self.page(&tx, thread, before, limit, limit_rows);
            }
            drop(tx);
            drop(reader);
            turn_rows::catch_up(core, thread)?;
            folded = true;
        }
        bail!(
            "Thread {thread}'s turns were being written again on {FOLDS} reads in a row; ask again"
        )
    }

    /// Adds `thread`'s rows before `before`, newest first, until the page
    /// holds `limit` bytes or `limit_rows` rows of it. Returns the
    /// `before` of the rows that follow, when some do.
    fn page(
        &mut self,
        tx: &Connection,
        thread: &str,
        before: Option<i64>,
        limit: usize,
        limit_rows: Option<usize>,
    ) -> Result<Option<i64>> {
        let as_of = log::head(tx)?;
        self.as_of.get_or_insert(as_of);
        let mut statement = tx.prepare_cached(&turns_sql(before.is_some()))?;
        let mut rows = match before {
            Some(before) => statement.query(params![thread, before])?,
            None => statement.query(params![thread])?,
        };
        let (mut read, mut last) = (0, None);
        while let Some(row) = rows.next()? {
            if self.held >= limit || limit_rows.is_some_and(|rows| read >= rows.max(1)) {
                return Ok(last);
            }
            let key: String = row.get(1)?;
            let body: String = row.get(2)?;
            self.held += body.len() + key.len() + turn_rows::TABLE.len() + log::ENTRY_JSON;
            last = Some(row.get::<_, i64>(0)?);
            read += 1;
            self.entries.push(Entry {
                seq: as_of,
                tbl: turn_rows::TABLE.to_owned(),
                thread: None,
                key,
                row: Some(RawValue::from_string(body)?),
            });
        }
        Ok(None)
    }
}

/// `tail`, read while no fold is half written: `turn_rows::write` writes a
/// long fold in several holds of the store lock under `turn_rows::FOLDING`,
/// and a read between two holds would answer with rows of two folds of one
/// thread. Taken before the reader, in the order a fold takes them. A
/// wanted thread with no position, such as one a write cut short left with
/// rows of two folds, is folded first, as `turns` folds the thread it reads.
pub(crate) fn tail_folded(core: &Core, args: TailArgs) -> Result<Value> {
    for thread in &args.want {
        let unfolded = {
            let reader = core.state.reader.lock();
            listed(&reader.conn, thread)? && turn_rows::position(&reader.conn, thread)?.is_none()
        };
        if unfolded {
            turn_rows::catch_up(core, thread)?;
        }
    }
    let _folding = turn_rows::FOLDING.lock();
    tail(&core.state.reader.lock().conn, args)
}

/// The entries of `TABLES`, and of `BY_THREAD` for the threads in `want`,
/// after the client's cursor, with `more` when the reply was cut short,
/// or `rebase` when the cursor names another store or entries the log no
/// longer keeps: the client then drops what it holds and pages `directory`
/// again.
pub fn tail(conn: &Connection, args: TailArgs) -> Result<Value> {
    ensure!(
        args.want.len() <= WANT,
        "A sync wants {} threads; the most is {WANT}",
        args.want.len()
    );
    let limits = Limits {
        rows: ROWS,
        bytes: bytes(args.limit_bytes),
    };
    let (batch, more) = log::tail_tables(
        conn,
        Seq(args.after),
        TABLES,
        (BY_THREAD, &args.want),
        limits,
    )?;
    // Asked after the read: entries that went between the two would cut the batch short unseen.
    if !log::holds(conn, &args.generation, args.after, log::head(conn)?.0)? {
        return Ok(json!({"rebase": true}));
    }
    let mut reply = serde_json::to_value(batch)?;
    reply["more"] = json!(more);
    Ok(reply)
}
