//! Keeps the `directory` table in line with this host's threads, and
//! their `turns` rows in line with their items (`crate::turn_rows`), off
//! the write path. A task of its own reads the change log after each
//! commit and writes only the rows that changed, so no writer of a thread
//! waits for it and a row lags its source by one batch. The directory
//! keeps no cursor on disk: every start compares each row with its
//! thread, then follows the log from the head it read before comparing.
//! Between batches a start also folds the threads whose turns are behind.
//! A thread whose items changed is folded once however many of a pass's
//! entries name it, and then rests `REST` times as long as that fold took.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value};
use tokio::time::Instant;
use tracing::{debug, error};

use crate::{app::Core, log, store::Store, turn_rows};

/// The table of directory rows: what a client lists a thread with.
pub const TABLE: &str = "directory";

/// The fields of a thread's row a directory row carries. A row also
/// carries `last` and `working` from the thread's turns
/// (`turn_rows::summary`), `working` only while the thread runs.
const FIELDS: &[&str] = &[
    "id",
    "host",
    "title",
    "placement",
    "position",
    "warp",
    "parent",
    "status",
    "compacting",
    "flags",
    "publication",
];

/// The bytes of a title a directory row carries, so a row has a bound.
pub(crate) const TITLE: usize = 256;

/// Log entries read, and threads compared, per pass.
const BATCH: usize = 256;
/// How long commits gather before the next pass.
const SETTLE: Duration = Duration::from_millis(100);
const RETRY: Duration = Duration::from_secs(5);
/// How many times a fold's own duration a thread's turns rest after it:
/// a fold reads every item of its thread, so a long thread that changes
/// often is folded for at most one part in `REST + 1` of the time.
const REST: u32 = 3;
/// How long a reader waits for the start-up comparison.
const COMPARED_WAIT: Duration = Duration::from_secs(10);

/// A directory row to write, or `None` to delete it.
type Change = (String, Option<String>);

/// Starts the task that keeps the directory current for as long as the
/// daemon runs. A failed pass starts over from `backfill`.
pub fn spawn(core: &Core) {
    let worker = core.clone();
    core.runtime().spawn(async move {
        loop {
            if let Err(error) = follow(&worker).await {
                error!(
                    error = format!("{error:#}"),
                    "projecting the thread directory; starting over"
                );
            }
            tokio::time::sleep(RETRY).await;
        }
    });
}

async fn follow(core: &Core) -> Result<()> {
    let mut after = blocking(core, backfill).await?;
    let mut behind = blocking(core, behind).await?.into_iter();
    let mut folds = Folds::default();
    loop {
        let mut wake = Box::pin(log::COMMITTED.notified());
        wake.as_mut().enable();
        loop {
            let (through, more, written) = blocking(core, move |core| tail(core, after)).await?;
            after = through;
            let now = Instant::now();
            for thread in written {
                folds.changed(thread, now);
            }
            if !more {
                break;
            }
        }
        for thread in folds.due(Instant::now()) {
            let (began, folded) = (Instant::now(), thread.clone());
            blocking(core, move |core| project(core, thread)).await?;
            folds.folded(folded, began, Instant::now());
        }
        if let Some(thread) = behind.next() {
            blocking(core, move |core| project(core, thread)).await?;
            continue;
        }
        match folds.next() {
            Some(at) => tokio::select! {
                () = &mut wake => {}
                () = tokio::time::sleep_until(at) => {}
            },
            None => wake.await,
        }
        tokio::time::sleep(SETTLE).await;
    }
}

/// Folds `thread`'s turns, then writes what its directory row shows of them.
fn project(core: &Core, thread: String) -> Result<usize> {
    turn_rows::catch_up(core, &thread)?;
    reconcile(core, &[thread])
}

/// The threads whose items changed: for each, the earliest its turns may
/// be folded, and whether a change waits for that fold.
#[derive(Default)]
pub(crate) struct Folds(BTreeMap<String, (Instant, bool)>);

impl Folds {
    pub(crate) fn changed(&mut self, thread: String, now: Instant) {
        self.0.entry(thread).or_insert((now, true)).1 = true;
    }

    /// Takes the threads to fold at `now`, and forgets the rested ones.
    pub(crate) fn due(&mut self, now: Instant) -> Vec<String> {
        self.0.retain(|_, (at, waiting)| *waiting || *at > now);
        let mut due = Vec::new();
        for (thread, (at, waiting)) in &mut self.0 {
            if *at <= now {
                *waiting = false;
                due.push(thread.clone());
            }
        }
        due
    }

    /// `thread`'s fold ran from `began` to `ended`: it rests from there.
    pub(crate) fn folded(&mut self, thread: String, began: Instant, ended: Instant) {
        let rest = ended.saturating_duration_since(began).saturating_mul(REST);
        self.0.insert(thread, (ended + rest, false));
    }

    /// When the next waiting thread may be folded.
    pub(crate) fn next(&self) -> Option<Instant> {
        self.0
            .values()
            .filter_map(|(at, waiting)| waiting.then_some(*at))
            .min()
    }
}

async fn blocking<T: Send + 'static>(
    core: &Core,
    work: impl FnOnce(&Core) -> Result<T> + Send + 'static,
) -> Result<T> {
    let core = core.clone();
    tokio::task::spawn_blocking(move || work(&core))
        .await
        .context("joining a thread directory pass")?
}

/// Compares every thread of this host with its directory row, non-retired
/// threads first, and every other row with nothing, so a row whose thread
/// is gone goes whatever host it names: a restored store's rows name the
/// host it came from. Returns the log head read before comparing: a tail
/// from it misses no later change.
pub(crate) fn backfill(core: &Core) -> Result<log::Seq> {
    let (head, threads) = {
        let reader = core.state.reader.lock();
        let head = log::head(&reader.conn)?;
        let threads: Vec<String> = reader
            .conn
            .prepare(
                "SELECT id FROM (
                    SELECT id, coalesce(json_extract(body,'$.placement')='retired',0) AS retired
                        FROM threads WHERE json_extract(body,'$.host')=?1
                    UNION ALL
                    SELECT id, 1 FROM directory
                        WHERE id NOT IN (SELECT id FROM threads WHERE json_extract(body,'$.host')=?1)
                ) ORDER BY retired",
            )?
            .query_map([&reader.host], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        (head, threads)
    };
    let mut written = 0;
    for chunk in threads.chunks(BATCH) {
        written += reconcile(core, chunk)?;
    }
    debug!(
        threads = threads.len(),
        written, "compared the thread directory with its threads"
    );
    core.state.directory_compared.send_replace(true);
    Ok(head)
}

/// Waits until `backfill` has compared every directory row since this
/// start. Before that a row can be one an older build wrote: stale, or
/// longer than a row may be.
pub async fn compared(core: &Core) -> Result<()> {
    let mut compared = core.state.directory_compared.subscribe();
    match tokio::time::timeout(COMPARED_WAIT, compared.wait_for(|done| *done)).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) => bail!("the daemon stopped before comparing the thread directory"),
        Err(_) => bail!(
            "the thread directory's start-up comparison has not finished after {} seconds",
            COMPARED_WAIT.as_secs()
        ),
    }
}

/// The threads whose turns a start folds between batches, after the rows
/// of threads that are gone are forgotten.
fn behind(core: &Core) -> Result<Vec<String>> {
    let (orphans, behind) = {
        let reader = core.state.reader.lock();
        (
            turn_rows::orphans(&reader.conn, &reader.host)?,
            turn_rows::behind(&reader.conn, &reader.host)?,
        )
    };
    for thread in &orphans {
        turn_rows::forget(core, thread)?;
    }
    debug!(
        orphans = orphans.len(),
        behind = behind.len(),
        "threads whose turns are behind"
    );
    Ok(behind)
}

/// Reconciles the threads named by at most `BATCH` log entries after
/// `after`. Returns the seq it read through, whether more entries wait,
/// and the threads whose items those entries name: their turns to fold.
/// Fails when the log no longer keeps those entries, so `follow` starts
/// over from `backfill`.
pub(crate) fn tail(core: &Core, after: log::Seq) -> Result<(log::Seq, bool, BTreeSet<String>)> {
    let entries: Vec<(i64, String, String, Option<String>, bool)> = {
        let reader = core.state.reader.lock();
        let entries = reader
            .conn
            .prepare_cached(
                "SELECT seq, tbl, key, thread_id, owned FROM log WHERE seq>?1 ORDER BY seq LIMIT ?2",
            )?
            .query_map(params![after.0, BATCH as i64], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        // Asked after the read: entries that went between the two would be passed over unseen.
        if !log::kept_after(&reader.conn, after.0)? {
            bail!(
                "the log no longer keeps the entries after {}; every directory row is compared again",
                after.0
            );
        }
        entries
    };
    let Some(through) = entries.last().map(|entry| log::Seq(entry.0)) else {
        return Ok((after, false, BTreeSet::new()));
    };
    let more = entries.len() == BATCH;
    let (mut threads, mut written, mut ancestor_seeds) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for (_, tbl, key, thread, owned) in entries {
        match (tbl.as_str(), thread) {
            ("threads", _) => {
                ancestor_seeds.insert(key.clone());
                threads.insert(key)
            }
            ("items", Some(thread)) if owned => {
                ancestor_seeds.insert(thread.clone());
                written.insert(thread)
            }
            // A turns row anyone wrote, such as a first read's fold, changes what its directory row shows.
            (turn_rows::TABLE, _) => match serde_json::from_str::<(String, i64)>(&key) {
                Ok((thread, _)) => threads.insert(thread),
                Err(_) => false,
            },
            _ => false,
        };
    }
    if !ancestor_seeds.is_empty() {
        let (dependents, self_inherited) = {
            let reader = core.state.reader.lock();
            let mut self_inherited = Vec::new();
            for tid in &threads {
                if crate::fork::has_inheritance_conn(&reader.conn, tid)? {
                    self_inherited.push(tid.clone());
                }
            }
            (
                crate::fork::dependent_forks_conn(&reader.conn, ancestor_seeds)?,
                self_inherited,
            )
        };
        for fork_id in dependents.into_iter().chain(self_inherited) {
            written.insert(fork_id);
        }
    }
    reconcile(core, &threads.into_iter().collect::<Vec<_>>())?;
    Ok((through, more, written))
}

fn reconcile(core: &Core, threads: &[String]) -> Result<usize> {
    let changes = changes(&core.state.reader.lock(), threads)?;
    if !changes.is_empty() {
        core.state.store.lock_fair(|store| write(store, &changes))?;
    }
    for (thread, row) in &changes {
        if row.is_none() {
            turn_rows::forget(core, thread)?;
        }
    }
    Ok(changes.len())
}

fn changes(store: &Store, threads: &[String]) -> Result<Vec<Change>> {
    let mut thread = store
        .conn
        .prepare_cached("SELECT body FROM threads WHERE id=?1")?;
    let mut held = store
        .conn
        .prepare_cached("SELECT body FROM directory WHERE id=?1")?;
    let mut changes = Vec::new();
    for id in threads {
        let mut wanted = body(&mut thread, id)
            .with_context(|| format!("reading thread {id} for its directory row"))?
            .and_then(|thread| row(&thread, &store.host));
        if let Some(row) = &mut wanted {
            let (last, working) = turn_rows::summary(&store.conn, id)
                .with_context(|| format!("reading the newest turns of thread {id}"))?;
            if let Some(last) = last {
                row["last"] = last;
            }
            if let Some(working) = working.filter(|_| row["status"] == "running") {
                row["working"] = working;
            }
        }
        let held =
            body(&mut held, id).with_context(|| format!("reading the directory row of {id}"))?;
        if wanted != held {
            changes.push((id.clone(), wanted.map(|row| row.to_string())));
        }
    }
    Ok(changes)
}

fn body(statement: &mut rusqlite::CachedStatement<'_>, id: &str) -> Result<Option<Value>> {
    statement
        .query_row([id], |row| row.get::<_, String>(0))
        .optional()?
        .map(|body| serde_json::from_str(&body).context("decoding its body"))
        .transpose()
}

/// The directory row of the thread row `thread`, with its title cut to
/// `TITLE` bytes, or `None` for a thread another host owns or one that is
/// deleted.
pub(crate) fn row(thread: &Value, host: &str) -> Option<Value> {
    if thread["host"] != host || thread["deleted"] == true {
        return None;
    }
    let mut row: Map<String, Value> = FIELDS
        .iter()
        .filter_map(|field| Some(((*field).to_owned(), thread.get(*field)?.clone())))
        .collect();
    if let Some(Value::String(title)) = row.get_mut("title")
        && title.len() > TITLE
    {
        let end = title.floor_char_boundary(TITLE);
        title.truncate(end);
    }
    Some(Value::Object(row))
}

fn write(store: &mut Store, changes: &[Change]) -> Result<()> {
    let tx = store.conn.transaction()?;
    for (id, row) in changes {
        match row {
            Some(row) => tx
                .prepare_cached(
                    "INSERT INTO directory(id,body) VALUES(?1,?2)
                        ON CONFLICT(id) DO UPDATE SET body=excluded.body",
                )?
                .execute(params![id, row]),
            None => tx
                .prepare_cached("DELETE FROM directory WHERE id=?1")?
                .execute([id]),
        }
        .with_context(|| format!("writing the directory row of {id}"))?;
    }
    tx.commit()?;
    Ok(())
}
