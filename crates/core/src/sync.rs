//! What a client with a cache of its own reads: the thread directory by
//! page, a thread's turns by page, then the change log's entries for the
//! tables it holds, after its cursor. A client pages `directory`, keeps
//! the `through` of its first page, and from then on calls `tail` from
//! its cursor; a row that changed while it paged has a later entry. It
//! names a thread in `want` before it pages that thread's `turns`, so no
//! change falls between the page and the tail. Every reply is bounded in
//! bytes and says whether more waits, so no call restarts from zero.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};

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
const REPLICA_BOOT_MAX_BYTES: usize = 256 * 1024;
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
    /// For a linked hub (`peer`): the entries that move its head are this
    /// host's own, of `PEER_HEAD_TABLES`; else those of `TABLES` and
    /// `BY_THREAD`, any host's.
    peer: bool,
}

/// The tables whose changes a hub's copies of this host's threads follow
/// (`replica`), with those of its cache of this host's rows
/// (`crate::peer_rows`): a `crate::peers::PEER_HEAD` notice goes out when
/// one of them changes.
pub const PEER_HEAD_TABLES: &[&str] = &[
    "threads",
    "queued_messages",
    "requests",
    "peer_inbox",
    "warps",
    "items",
    crate::projector::TABLE,
    turn_rows::TABLE,
];

impl Announcer {
    /// The announcer of a linked hub's notices: it follows this host's own
    /// entries of `PEER_HEAD_TABLES`.
    pub fn peer() -> Self {
        Self {
            peer: true,
            ..Self::default()
        }
    }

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
                let newer: Option<i64> = if self.peer {
                    conn.query_row(
                        "SELECT max(seq) FROM log INDEXED BY log_owned WHERE owned AND seq>?1 AND seq<=?2
                            AND tbl IN (SELECT value FROM json_each(?3))",
                        params![
                            self.seen.0,
                            through.0,
                            serde_json::to_string(PEER_HEAD_TABLES)?
                        ],
                        |row| row.get(0),
                    )?
                } else {
                    conn.query_row(
                        "SELECT max(seq) FROM log WHERE seq>?1 AND seq<=?2
                            AND tbl IN (SELECT value FROM json_each(?3))",
                        params![
                            self.seen.0,
                            through.0,
                            serde_json::to_string(&[TABLES, BY_THREAD].concat())?
                        ],
                        |row| row.get(0),
                    )?
                };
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
    /// Every entry other than `work` whole, as its item holds it, rather
    /// than cut at `turns::HEAD` (`link::TRANSCRIPT_ROWS`): for a window
    /// that shows the thread from its rows. One thread only; its owner
    /// answers it.
    #[serde(default)]
    pub full: bool,
}

/// The relay call `call`, one of `directory`, `sync` and `turns`.
pub async fn answer(core: &Core, call: &str, args: Value) -> Result<Value> {
    answer_for_peer(core, call, args, None).await
}

/// Like [`answer`], passing the peer's withheld thread ids into `sync::replica`
/// so content-hash checks (`needDigests` / `reposDigest`) evaluate strictly
/// over entries visible to the requesting peer.
pub(crate) async fn answer_for_peer(
    core: &Core,
    call: &str,
    args: Value,
    withheld: Option<HashSet<String>>,
) -> Result<Value> {
    let core = core.clone();
    match call {
        "directory" => {
            let args = serde_json::from_value::<Option<_>>(args)?.unwrap_or_default();
            crate::projector::compared(&core).await?;
            tokio::task::spawn_blocking(move || directory(&core.state.reader.lock().conn, args))
                .await
                .context("joining a directory page")?
        }
        "sync" if args["replica"] == true => {
            let args: ReplicaArgs = serde_json::from_value(args)?;
            tokio::task::spawn_blocking(move || {
                if replica_may_carry_needs(&core, &args)? {
                    crate::needs_human::reconcile(&core)?;
                }
                // Every event sent before this was read is covered by the
                // reply: a hub drops one it held that says no more.
                let emitted = core
                    .state
                    .emit_seq
                    .load(std::sync::atomic::Ordering::Acquire);
                let mut reply =
                    replica_for_peer(&core.state.reader.lock(), &args, withheld.as_ref())?;
                reply["emitSeq"] = json!(emitted);
                Ok(reply)
            })
            .await
            .context("joining a replica read")?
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

fn replica_bytes(asked: Option<usize>, boot: bool) -> usize {
    let max = if boot {
        REPLICA_BOOT_MAX_BYTES
    } else {
        MAX_BYTES
    };
    asked.unwrap_or(DEFAULT_BYTES).clamp(MIN_BYTES, max)
}

fn replica_may_carry_needs(core: &Core, args: &ReplicaArgs) -> Result<bool> {
    if args.full || args.check_needs || args.boot_tail.is_some() {
        return Ok(true);
    }
    let Some(boot) = &args.boot else {
        return Ok(false);
    };
    let reader = core.state.reader.lock();
    let count: i64 = reader.conn.query_row(
        "SELECT count(*) FROM (SELECT 1 FROM threads WHERE json_extract(body,'$.host')=?1 AND id>?2 ORDER BY id LIMIT ?3)",
        params![reader.host, boot, REPLICA_THREADS as i64],
        |row| row.get(0),
    )?;
    Ok(count < REPLICA_THREADS as i64)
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
    let mut whole = None;
    let (before, rest) = match (&args.thread_id, args.thread_ids.as_slice()) {
        (Some(thread), []) => {
            // A thread just created may not be listed yet: a window showing
            // it from its rows lists it now, rather than read it as empty.
            let unlisted = !listed(&core.state.reader.lock().conn, thread)?;
            if args.full && unlisted && unlisted_own(core, thread)? {
                crate::projector::reconcile(core, std::slice::from_ref(thread))?;
            }
            ensure!(
                listed(&core.state.reader.lock().conn, thread)?,
                "This host lists no thread {thread}"
            );
            let first = page.entries.len();
            let mut before = page.read(core, thread, args.before, limit, args.limit_rows)?;
            if args.full {
                let reader = core.state.reader.lock();
                // One snapshot: a fork's ancestors are authorized in the
                // snapshot their items are read in.
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                let (kept, related) =
                    restore(&reader.conn, thread, &mut page.entries[first..], limit)?;
                if first + kept < page.entries.len() {
                    page.entries.truncate(first + kept);
                    before = page.entries.last().map(row_seq).transpose()?;
                }
                whole = Some(Whole::read(&reader.conn, thread, related, args.before)?);
            }
            (before, &[][..])
        }
        (None, threads) => {
            ensure!(
                !args.full,
                "A turns call reads whole entries of one thread only"
            );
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
    let mut reply = json!({
        "entries": page.entries,
        "asOf": match page.as_of {
            Some(as_of) => as_of,
            None => log::head(&reader.conn)?,
        },
        "generation": log::generation(&reader.conn)?,
        "before": before,
        "rest": rest,
    });
    if let Some(whole) = whole {
        reply["related"] = json!(whole.related);
        if let Some(latest) = whole.latest_reply {
            reply["latestReplyId"] = json!(latest);
        }
    }
    Ok(reply)
}

/// What a whole read carries besides its rows, as `transcript_page` does.
struct Whole {
    /// The questions the page's answers reply to, wherever they are.
    related: Vec<Value>,
    /// On the newest page, the thread's latest reply or notification
    /// (`Some(None)` for none), which a window pages back to.
    latest_reply: Option<Option<String>>,
}

impl Whole {
    fn read(
        conn: &Connection,
        thread: &str,
        related: Vec<Value>,
        before: Option<i64>,
    ) -> Result<Self> {
        let latest_reply = match before {
            Some(_) => None,
            None => {
                let own: Option<String> = conn.query_row(
                    "SELECT id FROM items WHERE thread_id=?1 AND (json_extract(body,'$.reply')=1 OR json_extract(body,'$.notification')=1) ORDER BY seq DESC LIMIT 1",
                    [thread],
                    |row| row.get(0),
                )
                .optional()?;
                Some(match own {
                    Some(id) => Some(id),
                    None => crate::store::inherited_latest_reply(conn, thread)?,
                })
            }
        };
        Ok(Self {
            related,
            latest_reply,
        })
    }
}

/// The seq of the `turns` row a page entry carries.
fn row_seq(entry: &Entry) -> Result<i64> {
    let row = entry
        .row
        .as_ref()
        .context("a turns page entry with no row")?;
    serde_json::from_str::<Value>(row.get())?["seq"]
        .as_i64()
        .context("a turns row with no seq")
}

/// Puts each entry of `entries`, rows of `thread` newest first, other than
/// `work`, back whole, from its item: one read of the items the entries
/// name. An entry whose item is gone, which the next fold drops, stays as
/// the row has it. Returns how many rows, whole, with the questions their
/// answers reply to, fit in `limit` bytes (at least one, as a page always
/// holds a row), and those questions.
fn restore(
    conn: &Connection,
    thread: &str,
    entries: &mut [Entry],
    limit: usize,
) -> Result<(usize, Vec<Value>)> {
    let mut rows = entries
        .iter()
        .map(|entry| {
            let row = entry
                .row
                .as_ref()
                .context("a turns page entry with no row")?;
            Ok(serde_json::from_str::<Value>(row.get())?)
        })
        .collect::<Result<Vec<_>>>()?;
    let ids: Vec<&str> = rows
        .iter()
        .flat_map(|row| row["body"]["entries"].as_array().into_iter().flatten())
        .filter(|entry| entry["kind"] != "work")
        .filter_map(|entry| entry["id"].as_str())
        .collect();
    let mut items = HashMap::new();
    let mut statement = conn.prepare_cached(
        "SELECT id, seq, body FROM items WHERE thread_id=?1 AND id IN (SELECT value FROM json_each(?2))",
    )?;
    let mut found = statement.query(params![thread, serde_json::to_string(&ids)?])?;
    while let Some(row) = found.next()? {
        let (id, seq, body): (String, i64, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
        let mut item: Value = serde_json::from_str(&body)?;
        crate::store::with_needs(conn, thread, &mut item)?;
        items.insert(id, crate::turns::full_entry(item, seq));
    }
    // A fork's rows fold the items it inherits too.
    let inherited: Vec<&str> = ids
        .iter()
        .copied()
        .filter(|id| !items.contains_key(*id))
        .collect();
    if !inherited.is_empty() {
        for item in crate::store::inherited_items(conn, thread, i64::MIN, i64::MAX, &inherited)? {
            let (Some(id), Some(seq)) =
                (item["id"].as_str().map(str::to_owned), item["seq"].as_i64())
            else {
                continue;
            };
            items.insert(id, crate::turns::full_entry(item, seq));
        }
    }
    let (mut held, mut kept) = (0, 0);
    let mut related = Vec::new();
    let mut named = HashSet::new();
    for (entry, row) in entries.iter_mut().zip(&mut rows) {
        if kept > 0 && held >= limit {
            break;
        }
        let mut answers = Vec::new();
        for shown in row["body"]["entries"].as_array_mut().into_iter().flatten() {
            if shown["kind"] == "work" {
                continue;
            }
            if let Some(item) = shown["id"].as_str().and_then(|id| items.get(id)) {
                *shown = item.clone();
            }
            answers.push(shown.clone());
        }
        for question in crate::store::related_questions(conn, thread, &answers, &[])? {
            if named.insert(question["id"].as_str().unwrap_or_default().to_owned()) {
                held += question.to_string().len();
                related.push(question);
            }
        }
        let body = row.to_string();
        held += body.len() + entry.key.len() + turn_rows::TABLE.len() + log::ENTRY_JSON;
        entry.row = Some(RawValue::from_string(body)?);
        kept += 1;
    }
    Ok((kept, related))
}

/// Whether `thread` is one this host owns, whatever its directory lists.
fn unlisted_own(core: &Core, thread: &str) -> Result<bool> {
    let reader = core.state.reader.lock();
    Ok(reader
        .find_thread(thread)?
        .is_some_and(|found| !found.deleted && reader.owns(&found)))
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
    /// or waited for, first. A thread that already holds a position is
    /// served immediately from its existing coherent rows (preserving
    /// `asOf` and each row's `through` watermark so `fromTurns` overlays
    /// newer live items cleanly); if its rows are behind its items, an
    /// asynchronous background `turn_rows::catch_up` is scheduled
    /// (coalesced per thread) so `pull("turns")` never blocks the UI click
    /// path on a fold. The position is read in the page's snapshot.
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
            if turn_rows::position(&tx, thread)?.is_some() || !listed(&tx, thread)? {
                let stale = !folded && turn_rows::is_stale(&tx, thread, log::head(&tx)?)?;
                let next = self.page(&tx, thread, before, limit, limit_rows)?;
                drop(tx);
                drop(reader);
                if stale {
                    turn_rows::schedule_catch_up(core, thread);
                }
                return Ok(next);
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
    ensure!(
        args.want.len() <= WANT,
        "A sync wants {} threads; the most is {WANT}",
        args.want.len()
    );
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

/// How far behind the log's head a hub's replica cursor may be before it
/// takes this host's threads again from the start: about a week of a busy
/// host's log, as a catch-up since a cursor allows (`session::SINCE_SEQS`).
const REPLICA_SEQS: i64 = 5_000_000;
/// The changed threads one `replica` reply reads at most.
const REPLICA_THREADS: usize = 256;
/// A cursor further behind than this is sent the whole of the small
/// tables (queues, inboxes, requests and warps) rather than their changes,
/// which would read every entry since it.
const SMALL_SCAN: i64 = 100_000;
/// The tables a reply sends the changed threads' state of, or the whole of.
const SMALL_TABLES: &[&str] = &["queued_messages", "requests", "peer_inbox", "warps"];

/// The `args` of a `sync` pull with `replica`: what a hub that dialed this
/// host (`link::wire::PEER_TAIL`) asks to keep its copies of this host's
/// threads current. With `after`, the changes after that cursor of store
/// `generation`; with `boot`, a page of every thread of this host after
/// the id `boot` names (empty for the first page), read at the log head
/// `through` the first page said.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicaArgs {
    #[serde(default)]
    pub generation: String,
    #[serde(default)]
    pub after: Option<i64>,
    #[serde(default)]
    pub boot: Option<String>,
    #[serde(default)]
    pub through: Option<i64>,
    /// Send the whole of the small tables, the needs and the repository
    /// URLs: the first call after a link comes up.
    #[serde(default)]
    pub full: bool,
    /// Threads whose rows the hub asks for again whatever their age: its
    /// copies something other than this host's log wrote (`replica_unconfirmed`).
    #[serde(default)]
    pub refresh: Vec<String>,
    #[serde(default)]
    pub limit_bytes: Option<usize>,
    /// When true, the owner counts flagged and refresh rows toward
    /// `limitBytes` and returns any that did not fit in `extraRemaining`.
    /// Older owners ignore this field and return everything in one reply.
    #[serde(default)]
    pub paged_extra: bool,
    /// When true, the owner bounds boot tail tables (`request`, `warp`,
    /// `dissolved`, `need`, `repo`) to `limitBytes` using `bootTail` /
    /// `bootTailNext` continuation pages. Older owners ignore these fields
    /// and send the whole tail on the last boot page.
    #[serde(default)]
    pub paged_boot_tail: bool,
    /// Continuation cursor (`"<epoch>:<section>:<hmac>:<dup>"`) for boot tail
    /// entries after a boot reply sets `bootTailNext`.
    #[serde(default)]
    pub boot_tail: Option<String>,
    /// When true, the owner cursor-pages `full: true` flagged threads using
    /// `flaggedAfter` / `flaggedNext` (64 B cursor reserve instead of an
    /// `extraRemaining` UUID array) so every reply stays within `limitBytes`
    /// at any flagged count without rebasing unchanged threads.
    #[serde(default)]
    pub paged_flagged: bool,
    /// Continuation cursor from the previous reply's `flaggedNext`.
    #[serde(default)]
    pub flagged_after: Option<String>,
    /// When true, the hub honors `inheritedChanged: true` on `thread` entries
    /// (invalidating transcripts even while a selected peer fork is streaming).
    /// Older `PEER_TAIL` hubs omit this field and receive `{"rebase": true}`
    /// whenever an inherited fork invalidation occurs so they never retain
    /// edited or revoked ancestor content.
    #[serde(default)]
    pub inherited_invalidation: bool,
    /// Check needs and repository URLs even when `full` is false (used on brief
    /// `Data` reconnects so small tables stay incremental while broadcast-only
    /// needs and repo URLs are still reconciled against `need_digests` /
    /// `repos_digest`).
    #[serde(default)]
    pub check_needs: bool,
    /// Canonical 128-bit SHA-256 hex digest per need id currently held by the
    /// hub (`need_digest`), so unchanged needs (including embedded PR payloads)
    /// are omitted and only changed/added needs plus `needsRemoved` ids are sent.
    #[serde(default)]
    pub need_digests: Option<BTreeMap<String, String>>,
    /// Canonical 128-bit SHA-256 hex digest of the peer's `repo_urls` map
    /// currently held by the hub (`repos_digest`), so an unchanged map is
    /// omitted and acknowledged with `reposUnchanged: true`.
    #[serde(default)]
    pub repos_digest: Option<String>,
}

/// What a hub's copies of this host's threads need, as entries a peer's
/// pull filter can withhold by thread (`session::pull_for_session` nulls the
/// `row` of a thread the peer may not hold, and of a row whose `flags` it
/// cannot keep):
///
/// - `thread`, keyed by a thread id: `thread` its row (with `closable`)
///   and `openItems` the whole of its open items, or `gone` when this host
///   no longer has it; `items` when its items changed. A reply with `full`
///   names every thread with flags, which a hub may hold now and not
///   before.
/// - `queue` and `inbox`, by thread: its whole queue, as the `queued`
///   entries after it, and how many peer events wait for it, when either
///   changed. A boot page says `emptyUnnamed`: a thread of it with no
///   `queue` or `inbox` entry has an empty one.
/// - `request`, by request id, `thread` naming its callee and `flags` both
///   ends' flags: every outstanding request, when `requests` says so.
/// - `warp`, by warp id: every warp but a shared daemon's, and `dissolved`,
///   every warp this host dissolved, when `warps` says so.
/// - `need` and `repo`, by thread: the needs and repository URLs of this
///   host's threads, when `needs` says so.
///
/// Every entry in a reply (`thread`, `queue`, `queued`, `inbox`, `request`,
/// `warp`, `dissolved`, `need`, `repo`), the JSON envelope, and any
/// `extraRemaining` ids count toward `limitBytes`, so every reply stays within
/// the byte budget unless a single thread (or an unpaged legacy `refresh` /
/// `full` baseline) exceeds it on its own; at least one thread is always
/// included so paging never stalls. `queuedAll` and `inboxAll` say the reply
/// holds every non-empty queue and inbox, so a thread it names none of has an
/// empty one. A reply after a cursor says `through` and `more`, or `rebase`
/// when the cursor names another store or entries the log no longer keeps; a
/// boot page says `through` and the `next` page's id, none after the last.
pub fn replica(store: &crate::store::Store, args: &ReplicaArgs) -> Result<Value> {
    replica_for_peer(store, args, None)
}

/// Like [`replica`], filtering `needs` and `repo_urls` against `withheld`
/// before comparing `need_digests` and `repos_digest` so withheld threads never
/// affect digest matches or leak presence.
pub(crate) fn replica_for_peer(
    store: &crate::store::Store,
    args: &ReplicaArgs,
    withheld: Option<&HashSet<String>>,
) -> Result<Value> {
    let tx = store.conn.unchecked_transaction()?;
    let head = log::head(&tx)?;
    let generation = log::generation(&tx)?;
    let limit = replica_bytes(args.limit_bytes, args.boot.is_some());
    if let Some(boot) = &args.boot {
        let through = match args.through {
            None => head,
            Some(through) if args.generation == generation => Seq(through),
            Some(_) => return Ok(json!({"rebase": true})),
        };
        if let Some(cursor) = &args.boot_tail {
            if !cursor.is_empty() {
                let Some((cursor_epoch, _)) = cursor.split_once(':') else {
                    return Ok(json!({"rebase": true}));
                };
                if cursor_epoch != store.boot_tail_key.epoch {
                    return Ok(json!({"rebase": true}));
                }
            }
            let tail: Vec<(String, Value)> = boot_tail_entries(store)?
                .into_iter()
                .filter(|(key, _)| key.as_str() > cursor.as_str())
                .collect();
            let mut entries = Vec::new();
            let mut used = boot_tail_envelope_bytes(&generation, through);
            let mut last_cursor: Option<String> = None;
            let mut boot_tail_next: Option<String> = None;
            let total = tail.len();
            for (index, (key, entry)) in tail.into_iter().enumerate() {
                let cont = if index + 1 < total {
                    boot_tail_continuation_bytes(&key)
                } else {
                    0
                };
                if !entries.is_empty() && used + entry_bytes(&entry) + cont > limit {
                    boot_tail_next = last_cursor;
                    break;
                }
                used += entry_bytes(&entry);
                last_cursor = Some(key);
                entries.push(entry);
            }
            let last = boot_tail_next.is_none();
            let mut reply = json!({
                "entries": entries,
                "generation": generation,
                "through": through,
                "next": Value::Null,
                "requests": last,
                "warps": last,
                "needs": last,
                "emptyUnnamed": true,
                "boot": true,
            });
            if let Some(next_cursor) = boot_tail_next {
                reply["bootTailPartial"] = json!(true);
                reply["bootTailNext"] = json!(next_cursor);
            }
            return Ok(reply);
        }
        let ids: Vec<String> = tx
            .prepare_cached(
                "SELECT id FROM threads WHERE json_extract(body,'$.host')=?1 AND id>?2 ORDER BY id LIMIT ?3",
            )?
            .query_map(
                params![store.host, boot, REPLICA_THREADS as i64],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        let views = views(store, &ids)?;
        let mut entries = Vec::new();
        let mut used = boot_envelope_bytes(&generation, through, args.paged_boot_tail);
        let mut last_id = None;
        let mut next = None;
        for id in &ids {
            let inherited_changed = crate::fork::has_inheritance_conn(&tx, id)?
                || crate::fork::inheritance_cleared_after_conn(&tx, id, 0)?;
            let thread = thread_entry(store, id, views.get(id), true, false, inherited_changed)?;
            let queue = queue_entries(store, id, false)?;
            let inbox = inbox_entry(store, id, false)?;
            let cand = entry_bytes(&thread)
                + entries_bytes(&queue)
                + inbox.as_ref().map_or(0, entry_bytes);
            if last_id.is_some() && used + cand > limit {
                next = last_id.clone();
                break;
            }
            used += cand;
            last_id = Some(id.clone());
            entries.push(thread);
            entries.extend(queue);
            if let Some(inbox) = inbox {
                entries.push(inbox);
            }
        }
        if next.is_none() && ids.len() == REPLICA_THREADS {
            next = ids.last().cloned();
        }
        let mut last = next.is_none();
        let mut boot_tail_next: Option<String> = None;
        if last {
            if args.paged_boot_tail {
                let tail = boot_tail_entries(store)?;
                let tail_bytes: usize = tail.iter().map(|(_, entry)| entry_bytes(entry)).sum();
                if used + tail_bytes <= limit {
                    entries.extend(tail.into_iter().map(|(_, entry)| entry));
                } else {
                    let total = tail.len();
                    let mut last_cursor: Option<String> = None;
                    for (index, (key, entry)) in tail.into_iter().enumerate() {
                        let cont = if index + 1 < total {
                            boot_tail_continuation_bytes(&key)
                        } else {
                            0
                        };
                        if (last_id.is_some() || last_cursor.is_some())
                            && used + entry_bytes(&entry) + cont > limit
                        {
                            boot_tail_next = Some(last_cursor.unwrap_or_default());
                            last = false;
                            break;
                        }
                        used += entry_bytes(&entry);
                        last_cursor = Some(key);
                        entries.push(entry);
                    }
                }
            } else {
                let reqs = request_entries(store)?.entries;
                let warps = warp_entries(store)?;
                let needs = need_entries(store)?;
                let tail = entries_bytes(&reqs) + entries_bytes(&warps) + entries_bytes(&needs);
                if last_id.is_some() && used + tail > limit {
                    // Legacy hub fallback: defer requests/warps/needs to one final
                    // empty-thread boot page via `next` without altering reply shape.
                    next = last_id;
                    last = false;
                } else {
                    entries.extend(reqs);
                    entries.extend(warps);
                    entries.extend(needs);
                }
            }
        }
        let mut reply = json!({
            "entries": entries,
            "generation": generation,
            "through": through,
            "next": next,
            "requests": last,
            "warps": last,
            "needs": last,
            "emptyUnnamed": true,
            "boot": true,
        });
        if let Some(next_cursor) = boot_tail_next {
            reply["bootTailPartial"] = json!(true);
            reply["bootTailNext"] = json!(next_cursor);
        }
        return Ok(reply);
    }
    let Some(after) = args.after else {
        bail!("a replica read names a cursor (after) or a boot page (boot)");
    };
    if !log::holds(&tx, &args.generation, after, head.0)? || head.0 - after > REPLICA_SEQS {
        return Ok(json!({"rebase": true}));
    }
    if let Some(flagged_after) = &args.flagged_after {
        let asked: HashSet<&str> = HashSet::new();
        let mut budget = ReplicaBudget::new(
            store,
            &asked,
            incremental_envelope_bytes(&generation, after),
        );
        let flagged_next =
            emit_paged_flagged(store, &tx, &mut budget, flagged_after, limit, false)?;
        let (entries, requests, warps, _) = budget.finish();
        let mut reply = json!({
            "entries": entries,
            "generation": generation,
            "through": after,
            "more": head.0 > after,
            "requests": requests,
            "warps": warps,
            "needs": false,
            "queuedAll": false,
            "inboxAll": false,
        });
        if let Some(next_cursor) = flagged_next {
            reply["flaggedNext"] = json!(next_cursor);
        }
        return Ok(reply);
    }
    // Pre-collect extra candidates tracked in `extraRemaining` when
    // `args.paged_extra` is set. New hubs (`args.paged_flagged`) cursor-page
    // flagged threads via `flaggedNext` instead of listing every flagged UUID
    // in `extraRemaining`. Compatibility fallback for existing `pagedExtra`
    // hubs that do not send `pagedFlagged`: cap metadata deduction at
    // `limit / 2` so throughput never collapses to 1 thread per reply (remove
    // this fallback once no supported hub sends `pagedExtra` without
    // `pagedFlagged`).
    let flagged: Vec<String> = if args.full && !args.paged_flagged {
        owned_flagged_ids_after(&tx, &store.host, "", i64::MAX)?
    } else {
        Vec::new()
    };
    let mut extra_budget = if args.paged_extra {
        let mut all_extra = flagged.clone();
        all_extra.extend(args.refresh.iter().cloned());
        ExtraBudget::new(&all_extra)
    } else {
        ExtraBudget::default()
    };
    let extra_cap = limit / 2;
    // The changed threads, oldest change first, from the per-thread latest
    // tables once they are filled, else from the log itself.
    let (sql, cap) = if log::latest_backfill_done(&tx)? {
        (
            "SELECT seq, 0, key, owned FROM log_threads_latest WHERE seq>?1
                UNION ALL SELECT seq, 1, thread_id, 1 FROM log_items_latest WHERE seq>?1
                ORDER BY 1 LIMIT ?2",
            REPLICA_THREADS,
        )
    } else {
        (
            "SELECT seq, tbl='items', iif(tbl='items',thread_id,key), owned FROM log
                WHERE seq>?1 AND (tbl='threads' OR (tbl='items' AND owned=1 AND thread_id IS NOT NULL))
                ORDER BY seq LIMIT ?2",
            REPLICA_THREADS * 16,
        )
    };
    let changes: Vec<(i64, bool, String, bool)> = tx
        .prepare_cached(sql)?
        .query_map(params![after, cap as i64], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let cut = (changes.len() == cap)
        .then(|| changes.last().map(|(seq, ..)| *seq))
        .flatten();
    let mut through = cut.unwrap_or(head.0);
    let full = args.full || through - after > SMALL_SCAN;
    // Each changed thread at its first change, in the order the changes
    // came: a reply cut short by its bytes ends before the first thread it
    // left out, so the cursor moves past every thread it sent.
    let mut first: Vec<(i64, String)> = Vec::new();
    let mut wanted: HashMap<String, bool> = HashMap::new();
    for (seq, items, id, owned) in &changes {
        if !*items && !*owned && !moved_away(&tx, id, after)? {
            continue;
        }
        match wanted.get_mut(id) {
            Some(changed) => *changed |= *items,
            None => {
                wanted.insert(id.clone(), *items);
                first.push((*seq, id.clone()));
            }
        }
    }
    // Propagate pre-cutoff ancestor item edits/deletions and durable
    // inheritance invalidations (`fork_inheritance_cleared`) into live peer
    // sync (`sync::replica`). Inspect `fork_inheritance` and
    // `fork_inheritance_cleared` directly over `(after, through]` and move any
    // already-present fork entry in `first` back to `min(existing_seq,
    // trigger_seq)` so neither `log_items_latest` coalescing nor a later
    // metadata write on the fork can let a page cut advance `through` past an
    // undelivered invalidation.
    let mut inherited_stale: std::collections::HashSet<String> = std::collections::HashSet::new();
    if through > after {
        let mut need_sort = false;
        let mut trigger_fork = |dep_id: String, trigger_seq: i64| {
            inherited_stale.insert(dep_id.clone());
            match wanted.get_mut(&dep_id) {
                Some(changed) => {
                    *changed = true;
                    if let Some((existing_seq, _)) = first.iter_mut().find(|(_, id)| id == &dep_id)
                        && trigger_seq < *existing_seq
                    {
                        *existing_seq = trigger_seq;
                        need_sort = true;
                    }
                }
                None => {
                    wanted.insert(dep_id.clone(), true);
                    first.push((trigger_seq, dep_id));
                    need_sort = true;
                }
            }
        };
        for (dep_id, ancestor_seq) in
            crate::fork::affected_forks_in_range_conn(&tx, Some(&store.host), after, through)?
        {
            trigger_fork(dep_id, ancestor_seq);
        }
        for (dep_id, cleared_seq) in
            crate::fork::owned_inheritance_cleared_in_range_conn(&tx, &store.host, after, through)?
        {
            trigger_fork(dep_id, cleared_seq);
        }
        for (id, changed) in &mut wanted {
            if crate::fork::inheritance_cleared_after_conn(&tx, id, after)? {
                *changed = true;
                inherited_stale.insert(id.clone());
            }
        }
        if need_sort {
            first.sort_by_key(|(seq, _)| *seq);
        }
    }
    // Older `PEER_TAIL` hubs that do not advertise `inheritedInvalidation`
    // ignore `inheritedChanged` and suppress transcript refresh while a
    // selected fork streams; fall back to `rebase: true` so they resync cleanly.
    if !args.inherited_invalidation && !inherited_stale.is_empty() {
        return Ok(json!({"rebase": true}));
    }
    let mut more = cut.is_some();
    let ids: Vec<String> = first.iter().map(|(_, id)| id.clone()).collect();
    let changed = views(store, &ids)?;
    let asked: HashSet<&str> = args.refresh.iter().map(String::as_str).collect();
    let small_touches: Vec<(i64, String, Option<String>)> = if full {
        Vec::new()
    } else {
        let mut stmt = tx.prepare_cached(
            "SELECT MIN(seq), tbl, thread_id FROM log INDEXED BY log_owned
                WHERE owned AND seq>?1 AND seq<=?2 AND tbl IN (SELECT value FROM json_each(?3))
                GROUP BY tbl, thread_id
                ORDER BY 1",
        )?;
        let rows = stmt.query_map(
            params![after, through, serde_json::to_string(SMALL_TABLES)?],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut budget = ReplicaBudget::new(
        store,
        &asked,
        incremental_envelope_bytes(&generation, through),
    );
    let needs_diff = if args.full || args.check_needs {
        Some(budget.include_needs_filtered(
            args.need_digests.as_ref(),
            args.repos_digest.as_ref(),
            withheld,
        )?)
    } else {
        None
    };
    if args.check_needs && !full {
        budget.include_dissolved_warps()?;
    }
    if full {
        budget.include_requests()?;
        budget.include_warps()?;
        for message in store.queued(None)? {
            budget.include_queue(&message.thread_id)?;
        }
        for id in store.inbox_counts()?.into_keys() {
            budget.include_inbox(&id)?;
        }
    }
    let mut touch_idx = 0usize;
    let mut stopped_early = false;
    // Tracks whether any log-ordered change (a small-table touch or a thread
    // from `first`, each with seq > after) has been committed so cutting at
    // `next_seq - 1` always advances `through > after`. Baseline `full` tables
    // carry no seq and intentionally leave this false.
    let mut committed_any = false;
    let mut idx = 0usize;
    while idx < first.len() {
        let seq = first[idx].0;
        let mut group_end = idx + 1;
        while group_end < first.len() && first[group_end].0 == seq {
            group_end += 1;
        }
        while touch_idx < small_touches.len() && small_touches[touch_idx].0 < seq {
            let (tseq, tbl, tid) = &small_touches[touch_idx];
            let plan = budget.plan_small_touch(tbl, tid.as_deref())?;
            if committed_any && plan.projected + extra_budget.bytes().min(extra_cap) > limit {
                through = tseq - 1;
                more = true;
                stopped_early = true;
                break;
            }
            budget.commit_small_touch(plan);
            committed_any = true;
            touch_idx += 1;
        }
        if stopped_early {
            break;
        }
        // Threads sharing `seq` (an ancestor and its expanded dependent forks)
        // commit as one atomic group so cutting on the byte budget never stops
        // at `seq - 1` after committing part of the group and always advances
        // `through >= seq > after`.
        if committed_any {
            let mut group_projected = budget.bytes;
            let mut group_extra = extra_budget.bytes();
            for (_, id) in &first[idx..group_end] {
                let plan = budget.plan_thread(
                    id,
                    changed.get(id),
                    wanted[id],
                    inherited_stale.contains(id),
                )?;
                group_projected += plan.projected.saturating_sub(budget.bytes);
                group_extra = group_extra.min(extra_budget.bytes_without(id));
            }
            if group_projected + group_extra.min(extra_cap) > limit {
                through = seq - 1;
                more = true;
                stopped_early = true;
                break;
            }
        }
        for (_, id) in &first[idx..group_end] {
            let plan = budget.plan_thread(
                id,
                changed.get(id),
                wanted[id],
                inherited_stale.contains(id),
            )?;
            budget.commit_thread(plan);
            committed_any = true;
            extra_budget.resolve(id);
        }
        idx = group_end;
    }
    if !stopped_early {
        while touch_idx < small_touches.len() {
            let (tseq, tbl, tid) = &small_touches[touch_idx];
            let plan = budget.plan_small_touch(tbl, tid.as_deref())?;
            if committed_any && plan.projected + extra_budget.bytes().min(extra_cap) > limit {
                through = tseq - 1;
                more = true;
                break;
            }
            budget.commit_small_touch(plan);
            committed_any = true;
            touch_idx += 1;
        }
    }
    // The threads the hub asks for again, and, at link-up, every thread with
    // flags: one a hub could not hold under an earlier link's terms may be
    // one it can now, with no change to name it.
    let mut extra_remaining: Vec<String> = Vec::new();
    let refresh: Vec<String> = args
        .refresh
        .iter()
        .filter(|id| !budget.added.contains(id.as_str()))
        .cloned()
        .collect();
    let mut refresh_overflowed = false;
    for chunk in refresh.chunks(128) {
        if refresh_overflowed {
            extra_remaining.extend(chunk.iter().cloned());
            continue;
        }
        let views_chunk = views(store, chunk)?;
        for id in chunk {
            if budget.added.contains(id.as_str()) {
                extra_budget.resolve(id);
                continue;
            }
            if refresh_overflowed {
                extra_remaining.push(id.clone());
                continue;
            }
            let plan = budget.plan_thread(id, views_chunk.get(id), false, false)?;
            if args.paged_extra
                && (committed_any || !budget.added.is_empty())
                && plan.projected + extra_budget.bytes_without(id).min(extra_cap) > limit
            {
                extra_remaining.push(id.clone());
                refresh_overflowed = true;
                continue;
            }
            budget.commit_thread(plan);
            extra_budget.resolve(id);
        }
    }
    let mut flagged_next: Option<String> = None;
    if args.full && args.paged_flagged {
        let flagged_limit = limit.saturating_sub(extra_budget.bytes().min(extra_cap));
        flagged_next =
            emit_paged_flagged(store, &tx, &mut budget, "", flagged_limit, committed_any)?;
    } else if !flagged.is_empty() {
        let flagged: Vec<String> = flagged
            .into_iter()
            .filter(|id| !budget.added.contains(id.as_str()))
            .collect();
        let mut flagged_overflowed = false;
        for chunk in flagged.chunks(128) {
            if flagged_overflowed {
                extra_remaining.extend(chunk.iter().cloned());
                continue;
            }
            let views_chunk = views(store, chunk)?;
            for id in chunk {
                if budget.added.contains(id.as_str()) {
                    extra_budget.resolve(id);
                    continue;
                }
                if flagged_overflowed {
                    extra_remaining.push(id.clone());
                    continue;
                }
                let plan = budget.plan_thread(id, views_chunk.get(id), false, false)?;
                if args.paged_extra
                    && (committed_any || !budget.added.is_empty())
                    && plan.projected + extra_budget.bytes_without(id).min(extra_cap) > limit
                {
                    extra_remaining.push(id.clone());
                    flagged_overflowed = true;
                    continue;
                }
                budget.commit_thread(plan);
                extra_budget.resolve(id);
            }
        }
    }
    let (entries, requests, warps, added) = budget.finish();
    let needs_full = needs_diff.as_ref().is_some_and(|diff| diff.needs_full);
    let dissolved_only = args.check_needs && !full && !warps;
    let mut reply = json!({
        "entries": entries,
        "generation": generation,
        "through": through,
        "more": more,
        "requests": requests,
        "warps": warps,
        "needs": needs_full,
        "queuedAll": full,
        "inboxAll": full,
    });
    if dissolved_only {
        reply["dissolved"] = json!(true);
    }
    if let Some(diff) = needs_diff {
        if diff.needs_delta {
            reply["needsDelta"] = json!(true);
            if !diff.needs_removed.is_empty() {
                reply["needsRemoved"] = json!(diff.needs_removed);
            }
        }
        if diff.repos_unchanged {
            reply["reposUnchanged"] = json!(true);
        } else if diff.repos_full && !diff.needs_full {
            reply["repos"] = json!(true);
        }
    }
    if let Some(next_cursor) = flagged_next {
        reply["flaggedNext"] = json!(next_cursor);
    }
    if !extra_remaining.is_empty() {
        let mut seen_rem = HashSet::new();
        let still_remaining: Vec<String> = extra_remaining
            .into_iter()
            .filter(|id| !added.contains(id.as_str()) && seen_rem.insert(id.clone()))
            .collect();
        if !still_remaining.is_empty() {
            reply["extraRemaining"] = json!(still_remaining);
        }
    }
    Ok(reply)
}

/// Owned flagged thread ids strictly greater than `after`, ordered by `id`.
/// Uses the `threads_flagged` partial index without deserializing full thread
/// bodies.
fn owned_flagged_ids_after(
    conn: &rusqlite::Connection,
    host: &str,
    after: &str,
    limit: i64,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM threads
         WHERE json_type(body,'$.flags')='array'
           AND json_array_length(body,'$.flags')>0
           AND json_extract(body,'$.host')=?1
           AND id>?2
         ORDER BY id
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![host, after, limit], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Emits owned flagged threads with `id > after` in `id` order into `budget`
/// while staying within `limit` (reserving `FLAGGED_NEXT_BYTES` whenever more
/// flagged threads remain). Always emits at least one flagged thread when
/// nothing has been committed yet so an oversized row cannot stall pagination.
fn emit_paged_flagged(
    store: &crate::store::Store,
    tx: &rusqlite::Transaction<'_>,
    budget: &mut ReplicaBudget<'_>,
    after: &str,
    limit: usize,
    already_committed: bool,
) -> Result<Option<String>> {
    const FLAGGED_CHUNK: usize = 128;
    const FLAGGED_NEXT_BYTES: usize = 64;
    let mut scan_after = after.to_owned();
    let mut last_cursor = after.to_owned();
    let mut committed = already_committed || !budget.added.is_empty();
    loop {
        let batch =
            owned_flagged_ids_after(tx, &store.host, &scan_after, (FLAGGED_CHUNK + 1) as i64)?;
        let has_more_batches = batch.len() > FLAGGED_CHUNK;
        let page_ids = if has_more_batches {
            &batch[..FLAGGED_CHUNK]
        } else {
            &batch[..]
        };
        if page_ids.is_empty() {
            return Ok(None);
        }
        let pending: Vec<String> = page_ids
            .iter()
            .filter(|id| !budget.added.contains(id.as_str()))
            .cloned()
            .collect();
        let views_batch = views(store, &pending)?;
        for (idx, id) in page_ids.iter().enumerate() {
            let has_trailing = has_more_batches || idx + 1 < page_ids.len();
            if budget.added.contains(id.as_str()) {
                last_cursor.clone_from(id);
                continue;
            }
            let plan = budget.plan_thread(id, views_batch.get(id), false, false)?;
            let next_overhead = if has_trailing { FLAGGED_NEXT_BYTES } else { 0 };
            if committed && plan.projected + next_overhead > limit {
                return Ok(Some(last_cursor));
            }
            budget.commit_thread(plan);
            committed = true;
            last_cursor.clone_from(id);
        }
        if !has_more_batches {
            return Ok(None);
        }
        scan_after = last_cursor.clone();
    }
}

/// Whether thread `id`, whose newest change is not this host's, was this
/// host's after `after`: it moved to another host, and a hub's copy of it
/// as this host's is gone.
fn moved_away(conn: &Connection, id: &str, after: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM log INDEXED BY log_thread WHERE thread_id=?1 AND seq>?2 AND owned AND tbl='threads')",
        )?
        .query_row(params![id, after], |row| row.get(0))?)
}

/// For each sender thread id referenced by a queued message on this host,
/// the host's threads that have a message from that sender queued.
fn waiting_by_sender(conn: &Connection) -> Result<HashMap<String, Vec<String>>> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT thread_id, json_extract(body,'$.from') FROM queued_messages
            WHERE json_extract(body,'$.from') IS NOT NULL",
    )?;
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let thread_id: String = row.get(0)?;
        let from: String = row.get(1)?;
        map.entry(from).or_default().push(thread_id);
    }
    Ok(map)
}

fn owned_thread(store: &crate::store::Store, id: &str) -> Result<Option<crate::model::Thread>> {
    Ok(store
        .find_thread(id)?
        .filter(|thread| thread.host == store.host))
}

/// This host's threads among `ids` as a hub is sent them (`Store::views`),
/// read in one pass.
fn views(
    store: &crate::store::Store,
    ids: &[String],
) -> Result<HashMap<String, crate::model::Thread>> {
    let mut threads = Vec::new();
    for id in ids {
        threads.extend(owned_thread(store, id)?);
    }
    Ok(store
        .views(&threads)?
        .into_iter()
        .map(|thread| (thread.id.clone(), thread))
        .collect())
}

/// Serialized JSON size of one `entries` element plus one byte for its array
/// comma separator.
fn entry_bytes(entry: &Value) -> usize {
    crate::peers::json_bytes(entry) + 1
}

fn entries_bytes(entries: &[Value]) -> usize {
    entries.iter().map(entry_bytes).sum()
}

/// Upper-bound serialized size of a boot reply envelope with an empty
/// `entries` array (`false` is 1 byte longer than `true`, and a UUID `next` is
/// longer than `null`). When `paged_boot_tail` is true, reserves 16 extra bytes
/// so transitioning from a UUID `next` to `"next":null,"bootTailPartial":true,"bootTailNext":""`
/// on the last thread page never exceeds `limitBytes`.
fn boot_envelope_bytes(generation: &str, through: Seq, paged_boot_tail: bool) -> usize {
    let base = crate::peers::json_bytes(&json!({
        "entries": [],
        "generation": generation,
        "through": through,
        "next": "00000000-0000-0000-0000-000000000000",
        "requests": false,
        "warps": false,
        "needs": false,
        "emptyUnnamed": true,
        "boot": true,
    }));
    if paged_boot_tail { base + 16 } else { base }
}

/// Upper-bound serialized size of a boot tail continuation envelope (`next` is
/// always `null`).
fn boot_tail_envelope_bytes(generation: &str, through: Seq) -> usize {
    crate::peers::json_bytes(&json!({
        "entries": [],
        "generation": generation,
        "through": through,
        "next": Value::Null,
        "requests": false,
        "warps": false,
        "needs": false,
        "emptyUnnamed": true,
        "boot": true,
    }))
}

/// Exact extra bytes added when a boot reply carries `bootTailPartial` and
/// `bootTailNext` with `cursor`.
fn boot_tail_continuation_bytes(cursor: &str) -> usize {
    // ,"bootTailPartial":true,"bootTailNext":"<cursor>" (with JSON escaping margin).
    42 + crate::peers::json_bytes(&json!(cursor))
}

/// Upper-bound serialized size of an incremental reply envelope with an empty
/// `entries` array.
fn incremental_envelope_bytes(generation: &str, through: i64) -> usize {
    crate::peers::json_bytes(&json!({
        "entries": [],
        "generation": generation,
        "through": through,
        "more": false,
        "requests": false,
        "warps": false,
        "needs": false,
        "queuedAll": false,
        "inboxAll": false,
    }))
}

#[derive(Default)]
struct ExtraBudget {
    pending: HashSet<String>,
    id_bytes: usize,
}

impl ExtraBudget {
    fn new(ids: &[String]) -> Self {
        let mut pending = HashSet::with_capacity(ids.len());
        let mut id_bytes = 0;
        for id in ids {
            if pending.insert(id.clone()) {
                id_bytes += id.len() + 3;
            }
        }
        Self { pending, id_bytes }
    }

    fn resolve(&mut self, id: &str) {
        if self.pending.remove(id) {
            self.id_bytes -= id.len() + 3;
        }
    }

    fn bytes(&self) -> usize {
        if self.pending.is_empty() {
            0
        } else {
            20 + self.id_bytes
        }
    }

    fn bytes_without(&self, id: &str) -> usize {
        if !self.pending.contains(id) {
            return self.bytes();
        }
        if self.pending.len() == 1 {
            0
        } else {
            20 + self.id_bytes - (id.len() + 3)
        }
    }
}

struct PlannedThread {
    id: String,
    entry: Value,
    projected: usize,
    new_queues: Vec<String>,
    new_inboxes: Vec<String>,
    new_named: Vec<(String, Value)>,
}

struct PlannedTouch {
    projected: usize,
    requests: bool,
    warps: bool,
    new_queues: Vec<String>,
    new_inboxes: Vec<String>,
    new_named: Vec<(String, Value)>,
}

struct RequestCache {
    entries: Vec<Value>,
    bytes: usize,
    callees: Vec<String>,
    callers_by_callee: HashMap<String, Vec<String>>,
}

/// Tracks the exact serialized byte size of an incremental `sync::replica`
/// reply as candidate threads and small-table touches are considered, caching
/// per-thread `queue` and `inbox` entries so each is built and measured once.
struct ReplicaBudget<'a> {
    store: &'a crate::store::Store,
    asked: &'a HashSet<&'a str>,
    waiting_by_sender: Option<HashMap<String, Vec<String>>>,
    bytes: usize,
    thread_entries: Vec<Value>,
    added: HashSet<String>,
    named_threads: BTreeMap<String, Value>,
    queues: BTreeSet<String>,
    inboxes: BTreeSet<String>,
    requests: bool,
    warps: bool,
    queue_cache: HashMap<String, Vec<Value>>,
    inbox_cache: HashMap<String, Option<Value>>,
    request_cache: Option<RequestCache>,
    warp_cache: Option<Vec<Value>>,
    dissolved_entries: Vec<Value>,
    need_entries: Vec<Value>,
}

impl<'a> ReplicaBudget<'a> {
    fn new(
        store: &'a crate::store::Store,
        asked: &'a HashSet<&'a str>,
        envelope_bytes: usize,
    ) -> Self {
        Self {
            store,
            asked,
            waiting_by_sender: None,
            bytes: envelope_bytes,
            thread_entries: Vec::new(),
            added: HashSet::new(),
            named_threads: BTreeMap::new(),
            queues: BTreeSet::new(),
            inboxes: BTreeSet::new(),
            requests: false,
            warps: false,
            queue_cache: HashMap::new(),
            inbox_cache: HashMap::new(),
            request_cache: None,
            warp_cache: None,
            dissolved_entries: Vec::new(),
            need_entries: Vec::new(),
        }
    }

    fn waiting_for(&mut self, sender: &str) -> Result<Vec<String>> {
        if self.waiting_by_sender.is_none() {
            self.waiting_by_sender = Some(waiting_by_sender(&self.store.conn)?);
        }
        Ok(self
            .waiting_by_sender
            .as_ref()
            .and_then(|map| map.get(sender))
            .cloned()
            .unwrap_or_default())
    }

    fn queue_bytes(&mut self, id: &str) -> Result<usize> {
        if !self.queue_cache.contains_key(id) {
            let built = queue_entries(self.store, id, true)?;
            self.queue_cache.insert(id.to_owned(), built);
        }
        Ok(entries_bytes(&self.queue_cache[id]))
    }

    fn inbox_bytes(&mut self, id: &str) -> Result<usize> {
        if !self.inbox_cache.contains_key(id) {
            let built = inbox_entry(self.store, id, true)?;
            self.inbox_cache.insert(id.to_owned(), built);
        }
        Ok(self.inbox_cache[id].as_ref().map_or(0, entry_bytes))
    }

    fn ensure_request_cache(&mut self) -> Result<&RequestCache> {
        if self.request_cache.is_none() {
            self.request_cache = Some(request_entries(self.store)?);
        }
        Ok(self.request_cache.as_ref().unwrap())
    }

    fn load_warps(&mut self) -> Result<usize> {
        if self.warp_cache.is_none() {
            self.warp_cache = Some(warp_entries(self.store)?);
        }
        Ok(entries_bytes(self.warp_cache.as_ref().unwrap()))
    }

    fn build_named(&self, id: &str) -> Result<Option<Value>> {
        let Some(thread) = owned_thread(self.store, id)? else {
            return Ok(None);
        };
        let mut views = self.store.views(&[thread])?;
        let Some(view) = views.pop() else {
            return Ok(None);
        };
        Ok(Some(thread_entry(
            self.store,
            id,
            Some(&view),
            false,
            self.asked.contains(id),
            false,
        )?))
    }

    fn include_needs_filtered(
        &mut self,
        need_digests: Option<&BTreeMap<String, String>>,
        repos_digest_in: Option<&String>,
        withheld: Option<&HashSet<String>>,
    ) -> Result<NeedsDiff> {
        let diff = diff_needs_and_repos(self.store, need_digests, repos_digest_in, withheld)?;
        self.bytes += entries_bytes(&diff.entries);
        // Account for delta envelope flags and `needsRemoved` ids in the page budget.
        if diff.needs_delta {
            self.bytes += r#","needsDelta":true"#.len();
            if !diff.needs_removed.is_empty() {
                self.bytes += r#","needsRemoved":[]"#.len()
                    + diff
                        .needs_removed
                        .iter()
                        .map(|id| id.len() + 3)
                        .sum::<usize>();
            }
        }
        if diff.repos_unchanged {
            self.bytes += r#","reposUnchanged":true"#.len();
        } else if diff.repos_full && !diff.needs_full {
            self.bytes += r#","repos":true"#.len();
        }
        self.need_entries = diff.entries;
        Ok(NeedsDiff {
            entries: Vec::new(),
            needs_full: diff.needs_full,
            needs_delta: diff.needs_delta,
            needs_removed: diff.needs_removed,
            repos_full: diff.repos_full,
            repos_unchanged: diff.repos_unchanged,
        })
    }

    fn include_dissolved_warps(&mut self) -> Result<()> {
        let entries: Vec<Value> = self
            .store
            .dissolved_warps()?
            .into_iter()
            .map(|id| json!({"tbl": "dissolved", "key": id, "row": true}))
            .collect();
        self.bytes += entries_bytes(&entries) + r#","dissolved":true"#.len();
        self.dissolved_entries = entries;
        Ok(())
    }

    fn include_requests(&mut self) -> Result<()> {
        let plan = self.plan_small_touch("requests", None)?;
        self.commit_small_touch(plan);
        Ok(())
    }

    fn include_warps(&mut self) -> Result<()> {
        let plan = self.plan_small_touch("warps", None)?;
        self.commit_small_touch(plan);
        Ok(())
    }

    fn include_queue(&mut self, id: &str) -> Result<()> {
        let plan = self.plan_small_touch("queued_messages", Some(id))?;
        self.commit_small_touch(plan);
        Ok(())
    }

    fn include_inbox(&mut self, id: &str) -> Result<()> {
        let plan = self.plan_small_touch("peer_inbox", Some(id))?;
        self.commit_small_touch(plan);
        Ok(())
    }

    fn plan_named(
        &self,
        id: &str,
        excluding: Option<&str>,
        seen: &mut HashSet<String>,
        out: &mut Vec<(String, Value)>,
    ) -> Result<usize> {
        if excluding == Some(id)
            || self.added.contains(id)
            || self.named_threads.contains_key(id)
            || !seen.insert(id.to_owned())
        {
            return Ok(0);
        }
        if let Some(entry) = self.build_named(id)? {
            let cost = entry_bytes(&entry);
            out.push((id.to_owned(), entry));
            Ok(cost)
        } else {
            Ok(0)
        }
    }

    fn plan_thread(
        &mut self,
        id: &str,
        view: Option<&crate::model::Thread>,
        items: bool,
        inherited_changed: bool,
    ) -> Result<PlannedThread> {
        let entry = thread_entry(
            self.store,
            id,
            view,
            items,
            self.asked.contains(id),
            inherited_changed,
        )?;
        let mut projected = self.bytes + entry_bytes(&entry);
        if let Some(existing) = self.named_threads.get(id) {
            projected -= entry_bytes(existing);
        }
        let mut new_queues = Vec::new();
        let mut new_inboxes = Vec::new();
        let mut new_named = Vec::new();
        let mut seen_named = HashSet::new();
        if view.is_some() {
            let mut seen_q = HashSet::new();
            let waiting = self.waiting_for(id)?;
            for qid in std::iter::once(id.to_owned()).chain(waiting) {
                if !self.queues.contains(qid.as_str()) && seen_q.insert(qid.clone()) {
                    projected += self.queue_bytes(&qid)?;
                    projected +=
                        self.plan_named(&qid, Some(id), &mut seen_named, &mut new_named)?;
                    new_queues.push(qid);
                }
            }
            if !self.inboxes.contains(id) {
                projected += self.inbox_bytes(id)?;
                new_inboxes.push(id.to_owned());
            }
        }
        Ok(PlannedThread {
            id: id.to_owned(),
            entry,
            projected,
            new_queues,
            new_inboxes,
            new_named,
        })
    }

    fn commit_thread(&mut self, plan: PlannedThread) {
        self.named_threads.remove(&plan.id);
        self.added.insert(plan.id);
        self.thread_entries.push(plan.entry);
        for qid in plan.new_queues {
            self.queues.insert(qid);
        }
        for iid in plan.new_inboxes {
            self.inboxes.insert(iid);
        }
        for (nid, entry) in plan.new_named {
            self.named_threads.insert(nid, entry);
        }
        self.bytes = plan.projected;
    }

    fn plan_small_touch(&mut self, tbl: &str, thread: Option<&str>) -> Result<PlannedTouch> {
        let mut projected = self.bytes;
        let mut requests = false;
        let mut warps = false;
        let mut new_queues = Vec::new();
        let mut new_inboxes = Vec::new();
        let mut new_named = Vec::new();
        let mut seen_named = HashSet::new();
        match (tbl, thread) {
            // Full sync (`include_requests`, `thread == None`) sends all
            // outstanding requests along with every named callee and owned
            // caller thread so a hub catching up from a reconnect (including a
            // `shared = true` hub that validates caller ownership) receives
            // them whole.
            ("requests", None) if !self.requests => {
                requests = true;
                let (req_bytes, callees, callers_by_callee) = {
                    let cache = self.ensure_request_cache()?;
                    (
                        cache.bytes,
                        cache.callees.clone(),
                        cache.callers_by_callee.clone(),
                    )
                };
                projected += req_bytes;
                for tid in callees {
                    projected += self.plan_named(&tid, None, &mut seen_named, &mut new_named)?;
                    if let Some(callers) = callers_by_callee.get(&tid) {
                        for cid in callers {
                            projected +=
                                self.plan_named(cid, None, &mut seen_named, &mut new_named)?;
                        }
                    }
                }
            }
            // Incremental `requests` touches already know the changed callee
            // `tid`; send the request entries plus only `tid` and any owned
            // caller threads of its open requests instead of re-embedding every
            // unrelated thread with an open request (which otherwise blows past
            // `TAIL_PAGE` and collapses incremental sync to 1 thread per RPC).
            ("requests", Some(tid)) => {
                let (req_bytes, callers) = {
                    let cache = self.ensure_request_cache()?;
                    (
                        cache.bytes,
                        cache
                            .callers_by_callee
                            .get(tid)
                            .cloned()
                            .unwrap_or_default(),
                    )
                };
                if !self.requests {
                    requests = true;
                    projected += req_bytes;
                }
                projected += self.plan_named(tid, None, &mut seen_named, &mut new_named)?;
                for cid in callers {
                    projected += self.plan_named(&cid, None, &mut seen_named, &mut new_named)?;
                }
            }
            ("warps", _) if !self.warps => {
                warps = true;
                projected += self.load_warps()?;
            }
            ("queued_messages", Some(tid)) if !self.queues.contains(tid) => {
                projected += self.queue_bytes(tid)?;
                projected += self.plan_named(tid, None, &mut seen_named, &mut new_named)?;
                new_queues.push(tid.to_owned());
            }
            ("peer_inbox", Some(tid)) if !self.inboxes.contains(tid) => {
                projected += self.inbox_bytes(tid)?;
                projected += self.plan_named(tid, None, &mut seen_named, &mut new_named)?;
                new_inboxes.push(tid.to_owned());
            }
            _ => {}
        }
        Ok(PlannedTouch {
            projected,
            requests,
            warps,
            new_queues,
            new_inboxes,
            new_named,
        })
    }

    fn commit_small_touch(&mut self, plan: PlannedTouch) {
        if plan.requests {
            self.requests = true;
        }
        if plan.warps {
            self.warps = true;
        }
        for qid in plan.new_queues {
            self.queues.insert(qid);
        }
        for iid in plan.new_inboxes {
            self.inboxes.insert(iid);
        }
        for (nid, entry) in plan.new_named {
            self.named_threads.insert(nid, entry);
        }
        self.bytes = plan.projected;
    }

    fn finish(mut self) -> (Vec<Value>, bool, bool, HashSet<String>) {
        let mut entries = self.thread_entries;
        for (id, entry) in self.named_threads {
            self.added.insert(id);
            entries.push(entry);
        }
        for id in &self.queues {
            if let Some(q) = self.queue_cache.remove(id) {
                entries.extend(q);
            }
        }
        for id in &self.inboxes {
            if let Some(Some(i)) = self.inbox_cache.remove(id) {
                entries.push(i);
            }
        }
        if self.requests
            && let Some(cache) = self.request_cache.take()
        {
            entries.extend(cache.entries);
        }
        if self.warps
            && let Some(warps) = self.warp_cache.take()
        {
            entries.extend(warps);
        } else if !self.dissolved_entries.is_empty() {
            entries.extend(self.dissolved_entries);
        }
        entries.extend(self.need_entries);
        (entries, self.requests, self.warps, self.added)
    }
}

/// Every item of a thread that a catch-up asks for again (`replica.rs`'s
/// `unfinished`), through the index of exactly those rows.
const UNFINISHED: &str = "SELECT json_set(body,'$.seq',seq) FROM items INDEXED BY items_replica_refresh
    WHERE thread_id=?1 AND (json_extract(body,'$.state') IN ('running','pending')
        OR (json_extract(body,'$.kind') IN ('system','question','approval') AND json_extract(body,'$.state')!='resolved'))
    ORDER BY seq";

/// Whether `item` is open: an unresolved alert, a pending approval or
/// question, or a pending or running tool.
pub(crate) fn open_item(item: &Value) -> bool {
    let (kind, state) = (
        item["kind"].as_str().unwrap_or_default(),
        item["state"].as_str().unwrap_or_default(),
    );
    match kind {
        "system" => state != "resolved",
        "approval" | "question" => state == "pending",
        "tool" => matches!(state, "pending" | "running"),
        _ => false,
    }
}

/// A `thread` entry of thread `id`: `view`, its row as `views` read it, with
/// its open items, or `gone` when this host has none; `items` says its items
/// changed; `refreshed` marks a row the hub asked for again so it replaces a
/// copy regardless of revision.
fn thread_entry(
    store: &crate::store::Store,
    id: &str,
    view: Option<&crate::model::Thread>,
    items: bool,
    refreshed: bool,
    inherited_changed: bool,
) -> Result<Value> {
    let mut row = json!({});
    match view {
        Some(view) => {
            row["flags"] = json!(view.flags);
            row["thread"] = json!(view);
            if items {
                row["items"] = json!(true);
                if inherited_changed {
                    row["inheritedChanged"] = json!(true);
                }
                let max_seq: Option<i64> = store
                    .conn
                    .query_row(
                        "SELECT max(seq) FROM items INDEXED BY items_thread_seq WHERE thread_id=?1",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                if let Some(max_seq) = max_seq {
                    row["maxItemSeq"] = json!(max_seq);
                }
            }
            let open: Vec<Value> = crate::store::rows(&store.conn, UNFINISHED, [id])?
                .into_iter()
                .filter(open_item)
                .collect();
            row["openItems"] = json!(open);
        }
        None => row["gone"] = json!(true),
    }
    if refreshed {
        row["refreshed"] = json!(true);
    }
    Ok(json!({"tbl": "thread", "key": id, "thread": id, "row": row}))
}

/// The queue of this host's thread `id`: a `queue` entry, then one `queued`
/// entry per message, in order, each with the flags of the thread that sent
/// it, so a peer is sent none a thread it may not hold sent. An empty queue
/// has entries only when `empty`.
fn queue_entries(store: &crate::store::Store, id: &str, empty: bool) -> Result<Vec<Value>> {
    let Some(thread) = owned_thread(store, id)? else {
        return Ok(Vec::new());
    };
    let queued = store.queued(Some(id))?;
    if queued.is_empty() && !empty {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(1 + queued.len());
    out.push(json!({"tbl": "queue", "key": id, "thread": id, "row": {"flags": thread.flags}}));
    for message in queued {
        let mut message = serde_json::to_value(message)?;
        message["flags"] = json!(
            match message["from"].as_str() {
                Some(from) => store.find_thread(from)?.map(|from| from.flags),
                None => None,
            }
            .unwrap_or_default()
        );
        let key = message["id"].clone();
        out.push(json!({"tbl": "queued", "key": key, "thread": id, "row": message}));
    }
    Ok(out)
}

/// An `inbox` entry of this host's thread `id`: how many peer events wait for
/// it, when any do or when `empty`.
fn inbox_entry(store: &crate::store::Store, id: &str, empty: bool) -> Result<Option<Value>> {
    if owned_thread(store, id)?.is_none() {
        return Ok(None);
    }
    let pending = store.inbox_pending(id)?;
    if pending > 0 || empty {
        Ok(Some(
            json!({"tbl": "inbox", "key": id, "thread": id, "row": pending}),
        ))
    } else {
        Ok(None)
    }
}

fn request_entries(store: &crate::store::Store) -> Result<RequestCache> {
    let flags = |id: &Value| -> Result<BTreeSet<String>> {
        Ok(match id.as_str() {
            Some(id) => store
                .find_thread(id)?
                .map(|thread| thread.flags)
                .unwrap_or_default(),
            None => BTreeSet::new(),
        })
    };
    let mut entries = Vec::new();
    let mut callees = Vec::new();
    let mut seen_callees = HashSet::new();
    let mut callers_by_callee: HashMap<String, Vec<String>> = HashMap::new();
    for mut request in store.outstanding_requests()? {
        let key = request["id"].as_str().unwrap_or_default().to_owned();
        if let Some(tid) = request["threadId"].as_str()
            && owned_thread(store, tid)?.is_some()
        {
            if seen_callees.insert(tid.to_owned()) {
                callees.push(tid.to_owned());
            }
            if let Some(cid) = request["callerId"].as_str() {
                let callers = callers_by_callee.entry(tid.to_owned()).or_default();
                if !callers.iter().any(|existing| existing == cid) {
                    callers.push(cid.to_owned());
                }
            }
        }
        let callee = request["threadId"].clone();
        // The pull filter withholds a row by its `flags`: either end's.
        let mut both = flags(&callee)?;
        both.extend(flags(&request["callerId"])?);
        request["flags"] = json!(both);
        entries.push(json!({"tbl": "request", "key": key, "thread": callee, "row": request}));
    }
    let bytes = entries_bytes(&entries);
    Ok(RequestCache {
        entries,
        bytes,
        callees,
        callers_by_callee,
    })
}

fn warp_entries(store: &crate::store::Store) -> Result<Vec<Value>> {
    let mut entries = Vec::new();
    for warp in store.warps()? {
        if warp.shared_host.is_some() {
            continue;
        }
        entries.push(json!({"tbl": "warp", "key": warp.id, "row": warp}));
    }
    for id in store.dissolved_warps()? {
        entries.push(json!({"tbl": "dissolved", "key": id, "row": true}));
    }
    Ok(entries)
}

/// Canonical 128-bit SHA-256 hex digest of a single `NeedsHuman` JSON value,
/// ignoring `ownerHost` so live `river-pilot-needs-human` broadcasts and
/// `sync::replica` / `SnapshotSince` rows hash identically.
pub(crate) fn need_digest(need: &Value) -> String {
    let mut canonical = need.clone();
    if let Some(obj) = canonical.as_object_mut() {
        obj.remove("ownerHost");
    }
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    hex::encode(&digest[..16])
}

/// Canonical 128-bit SHA-256 hex digest of a peer's `thread_id -> repo_url` map.
pub(crate) fn repos_digest<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let sorted: BTreeMap<&str, &str> = entries.into_iter().collect();
    let mut hasher = Sha256::new();
    for (thread, url) in sorted {
        hasher.update((thread.len() as u64).to_be_bytes());
        hasher.update(thread.as_bytes());
        hasher.update((url.len() as u64).to_be_bytes());
        hasher.update(url.as_bytes());
    }
    let digest = hasher.finalize();
    hex::encode(&digest[..16])
}

struct NeedsDiff {
    entries: Vec<Value>,
    needs_full: bool,
    needs_delta: bool,
    needs_removed: Vec<String>,
    repos_full: bool,
    repos_unchanged: bool,
}

fn diff_needs_and_repos(
    store: &crate::store::Store,
    need_digests: Option<&BTreeMap<String, String>>,
    repos_digest_in: Option<&String>,
    withheld: Option<&HashSet<String>>,
) -> Result<NeedsDiff> {
    let mut entries = Vec::new();
    let is_withheld = |thread_id: &str| withheld.is_some_and(|w| w.contains(thread_id));

    let visible_needs: Vec<Value> = store
        .listed_needs(None)?
        .into_iter()
        .filter(|need| !is_withheld(&need.thread_id))
        .map(|need| {
            let mut val = serde_json::to_value(need)?;
            if val.get("ownerHost").is_none() {
                val["ownerHost"] = json!(store.host);
            }
            Ok(val)
        })
        .collect::<Result<Vec<_>>>()?;

    let (needs_full, needs_delta, needs_removed) = if let Some(client_digests) = need_digests {
        let mut live_ids = HashSet::with_capacity(visible_needs.len());
        for (index, need) in visible_needs.into_iter().enumerate() {
            let id = need["id"].as_str().unwrap_or_default().to_owned();
            let digest = need_digest(&need);
            live_ids.insert(id.clone());
            if client_digests.get(&id).map(String::as_str) != Some(digest.as_str()) {
                let thread = need["threadId"].clone();
                entries.push(
                    json!({"tbl": "need", "key": index.to_string(), "thread": thread, "row": need}),
                );
            }
        }
        let removed: Vec<String> = client_digests
            .keys()
            .filter(|id| !live_ids.contains(id.as_str()))
            .cloned()
            .collect();
        (false, true, removed)
    } else {
        for (index, need) in visible_needs.into_iter().enumerate() {
            let thread = need["threadId"].clone();
            entries.push(
                json!({"tbl": "need", "key": index.to_string(), "thread": thread, "row": need}),
            );
        }
        (true, false, Vec::new())
    };

    let visible_repos: Vec<(String, String)> = store
        .repo_urls()?
        .into_iter()
        .filter(|(thread, _)| !is_withheld(thread))
        .collect();
    let (repos_full, repos_unchanged) = if let Some(client_digest) = repos_digest_in {
        let current = repos_digest(
            visible_repos
                .iter()
                .map(|(thread, url)| (thread.as_str(), url.as_str())),
        );
        if current == *client_digest {
            (false, true)
        } else {
            for (thread, url) in visible_repos {
                entries.push(json!({"tbl": "repo", "key": thread, "thread": thread, "row": url}));
            }
            (true, false)
        }
    } else {
        for (thread, url) in visible_repos {
            entries.push(json!({"tbl": "repo", "key": thread, "thread": thread, "row": url}));
        }
        (true, false)
    };

    Ok(NeedsDiff {
        entries,
        needs_full,
        needs_delta,
        needs_removed,
        repos_full,
        repos_unchanged,
    })
}

fn need_entries(store: &crate::store::Store) -> Result<Vec<Value>> {
    Ok(diff_needs_and_repos(store, None, None, None)?.entries)
}

/// Per-store random epoch and HMAC-SHA256 secret used to key boot-tail
/// continuation cursors. Minted fresh whenever a daemon opens its store, so
/// peers lacking a thread's flag capability cannot test candidate private text
/// against `bootTailNext`, and any continuation cursor from before an owner
/// restart carries a mismatched epoch and triggers a fail-safe `{"rebase": true}`.
pub(crate) struct BootTailKey {
    /// 16-char random hex epoch identifying this daemon instance's cursor key.
    pub(crate) epoch: String,
    /// 32-byte secret key (244 OS-random bits from two v4 UUIDs).
    key: [u8; 32],
}

impl BootTailKey {
    pub(crate) fn random() -> Self {
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        let epoch = hex::encode(&uuid::Uuid::new_v4().as_bytes()[..8]);
        Self { epoch, key }
    }
}

/// RFC 2104 HMAC-SHA256 using a 32-byte server-only key.
pub(crate) fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for (i, &byte) in key.iter().enumerate() {
        ipad[i] ^= byte;
        opad[i] ^= byte;
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

/// Keyed, epoch-prefixed, content-free deterministic cursor for one boot-tail
/// entry: `"{epoch}:{section}:{hmac_sha256_hex}:{dup:06}"`. Computing
/// HMAC-SHA256 with a server-only random key over length-prefixed key
/// components prevents peers from verifying guesses about withheld private card
/// text via `bootTailNext` (which bypasses entry-row withholding in
/// `session::pull_for_session`), while the shared `epoch` prefix lets a
/// restarted owner detect stale-key cursors and answer `{"rebase": true}` while
/// preserving fixed-length lexicographic ordering within one process.
fn boot_tail_cursor(
    tail_key: &BootTailKey,
    section: u8,
    parts: &[&str],
    dups: &mut HashMap<(u8, String), usize>,
) -> String {
    let mut msg = Vec::new();
    msg.push(section);
    for part in parts {
        msg.extend_from_slice(&(part.len() as u64).to_be_bytes());
        msg.extend_from_slice(part.as_bytes());
    }
    let digest = hex::encode(hmac_sha256(&tail_key.key, &msg));
    let dup = dups.entry((section, digest.clone())).or_insert(0);
    let cursor = format!("{}:{section}:{digest}:{:06}", tail_key.epoch, *dup);
    *dup += 1;
    cursor
}

/// Every boot tail entry (`request`, `warp`, `dissolved`, `need`, `repo`)
/// paired with an epoch-prefixed, HMAC-keyed content-free cursor
/// (`"{epoch}:{section}:{hmac_sha256}:{dup:06}"`) and sorted by that exact
/// cursor string so `pagedBootTail` enumeration order and continuation
/// filtering (`key > cursor`) always agree.
fn boot_tail_entries(store: &crate::store::Store) -> Result<Vec<(String, Value)>> {
    let mut out: Vec<(String, Value)> = Vec::new();
    let mut dups: HashMap<(u8, String), usize> = HashMap::new();
    let tail_key = &store.boot_tail_key;

    let mut reqs = request_entries(store)?.entries;
    reqs.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
    for entry in reqs {
        let key = entry["key"].as_str().unwrap_or_default().to_owned();
        let cursor = boot_tail_cursor(tail_key, 0, &[&key], &mut dups);
        out.push((cursor, entry));
    }

    let mut warps = warp_entries(store)?;
    warps.sort_by(|a, b| {
        (a["tbl"].as_str(), a["key"].as_str()).cmp(&(b["tbl"].as_str(), b["key"].as_str()))
    });
    for entry in warps {
        let section = if entry["tbl"] == "warp" { 1 } else { 2 };
        let key = entry["key"].as_str().unwrap_or_default().to_owned();
        let cursor = boot_tail_cursor(tail_key, section, &[&key], &mut dups);
        out.push((cursor, entry));
    }

    let mut needs = store.listed_needs(None)?;
    needs.sort_by(|a, b| (&a.thread_id, &a.id, &a.title).cmp(&(&b.thread_id, &b.id, &b.title)));
    for (index, need) in needs.into_iter().enumerate() {
        let cursor = boot_tail_cursor(tail_key, 3, &[&need.thread_id, &need.id], &mut dups);
        let mut value = serde_json::to_value(need)?;
        if value.get("ownerHost").is_none() {
            value["ownerHost"] = json!(store.host);
        }
        let thread = value["threadId"].clone();
        out.push((
            cursor,
            json!({"tbl": "need", "key": index.to_string(), "thread": thread, "row": value}),
        ));
    }

    let mut repos: Vec<(String, String)> = store.repo_urls()?.into_iter().collect();
    repos.sort_by(|a, b| a.0.cmp(&b.0));
    for (thread, url) in repos {
        let cursor = boot_tail_cursor(tail_key, 4, &[&thread], &mut dups);
        out.push((
            cursor,
            json!({"tbl": "repo", "key": thread, "thread": thread, "row": url}),
        ));
    }

    // Sort by the exact cursor string used by `key.as_str() > cursor.as_str()`
    // so continuation filtering can never disagree with enumeration order.
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}
