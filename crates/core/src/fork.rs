use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::debug;
use uuid::Uuid;

use crate::{
    app::Core,
    model::{ForkSource, Placement, Setup, SetupState, Status, Thread},
    store::{Store, ThreadCache, rows},
};

impl Store {
    pub fn fork(&mut self, source: &str, at_item: Option<&str>) -> Result<Thread> {
        let mut fork = self.prepare_fork(source, at_item)?;
        self.place_fork(&mut fork)?;
        let id = fork.thread.id.clone();
        if let Err(error) = self.fill_fork(&fork) {
            crate::records::delete_thread_rows(&self.conn, &id)?;
            return Err(error.context(format!("Copying history into fork {id}")));
        }
        self.set_setup(&id, None)
    }

    /// Reads what a fork of `source` needs from one read snapshot: the source
    /// row, the message it forks at, its fork point and its workspace.
    pub(crate) fn prepare_fork(
        &mut self,
        source: &str,
        at_item: Option<&str>,
    ) -> Result<PreparedFork> {
        let tx = self.conn.transaction()?;
        let body: String = tx
            .query_row("SELECT body FROM threads WHERE id=?1", [source], |row| {
                row.get(0)
            })
            .with_context(|| format!("Reading fork source thread {source}"))?;
        let mut thread: Thread = serde_json::from_str(&body)?;
        crate::delegation::unpinned(&thread)?;
        if thread.setup.is_some() {
            bail!("Finish workspace setup before forking thread {source}");
        }
        let selected: Option<Value> = at_item
            .map(|id| -> Result<_> {
                let body: String = tx
                    .query_row(
                        "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
                        params![source, id],
                        |row| row.get(0),
                    )
                    .with_context(|| format!("Reading fork message {id} in thread {source}"))?;
                let item: Value = serde_json::from_str(&body)?;
                if !matches!(item["kind"].as_str(), Some("user" | "assistant"))
                    || item["state"] != "complete"
                {
                    bail!("Only completed user or assistant messages can be forked");
                }
                Ok(item)
            })
            .transpose()?;
        let boundary: i64 = if let Some(id) = at_item {
            let hot: Option<i64> = tx.query_row("SELECT seq FROM events WHERE thread_id=?1 AND json_extract(body,'$.item.id')=?2 AND (json_extract(body,'$.kind')='notification' OR (json_extract(body,'$.kind')='modelItem' AND json_extract(body,'$.item.type')='message')) ORDER BY seq DESC LIMIT 1", params![source, id], |row| row.get(0))
                .optional()?;
            // The message's events may be archived (`crate::events_archive`).
            let cold = match crate::events_archive::newest_cold_seq(&tx, source)? {
                Some(newest) if hot.is_none_or(|hot| hot < newest) => {
                    crate::events_archive::newest_message_seq(&tx, source, id)?
                }
                _ => None,
            };
            hot.max(cold)
                .with_context(|| format!("Message {id} has no saved model history to fork yet"))?
        } else if thread.status == Status::Idle {
            tx.query_row(
                "SELECT coalesce(max(seq),0) FROM events WHERE thread_id=?1",
                [source],
                |row| row.get(0),
            )?
        } else {
            tx.query_row("SELECT coalesce(max(seq),0) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='status' AND json_extract(body,'$.status')='idle'", [source], |row| row.get(0))?
        };
        let whole_idle = at_item.is_none() && thread.status == Status::Idle;
        let history: i64 = tx.query_row(
            "SELECT count(*) FROM events WHERE thread_id=?1 AND seq<=?2",
            params![source, boundary],
            |row| row.get::<_, i64>(0),
        )? + crate::events_archive::count_through(&tx, source, boundary)?;
        let inherited_flags = crate::modules::inherited_thread_flags(&thread);
        thread.id = Uuid::new_v4().to_string();
        thread.title = format!("{} (fork)", thread.title);
        fresh_identity(&mut thread);
        thread.flags.extend(inherited_flags);
        thread.placement = Placement::Active;
        thread.hold.clear();
        thread.draft.clear();
        thread.document.clear();
        thread.scroll = 0.0;
        thread.scroll_anchor = None;
        thread.instructions.clear();
        thread.instructions_file = None;
        thread.style = crate::style::ThreadStyle::default();
        thread.unread = false;
        thread.untitled = false;
        thread.forked_from = Some(ForkSource {
            thread_id: source.to_owned(),
            event_seq: boundary,
        });
        let workspace: Option<String> = tx
            .query_row(
                "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
                [source],
                |row| row.get(0),
            )
            .optional()?;
        tx.commit()?;
        Ok(PreparedFork {
            source: source.to_owned(),
            thread,
            selected,
            boundary,
            history,
            whole_idle,
            workspace,
        })
    }

    /// Builds the fork's history in this connection's temp tables from the
    /// source's rows up to the fork point, without the write lock.
    pub(crate) fn stage_history(&mut self, fork: &PreparedFork) -> Result<()> {
        let PreparedFork {
            source,
            thread,
            selected,
            boundary,
            history,
            whole_idle,
            ..
        } = fork;
        let source = source.as_str();
        let tx = self.conn.transaction()?;
        // The source's events with those archived since (`crate::events_archive`).
        let events = crate::events_archive::fork_source(&tx, source, *boundary)?;
        let now: i64 = tx.query_row(
            &format!("SELECT count(*) FROM {events} WHERE thread_id=?1 AND seq<=?2"),
            params![source, boundary],
            |row| row.get(0),
        )?;
        if now != *history {
            bail!(
                "Thread {source}'s history changed while it was being forked ({history} events up to the fork point, now {now}); fork it again"
            );
        }
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS fork_events(n INTEGER PRIMARY KEY,
                at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')), body TEXT NOT NULL,
                seq INTEGER);
             CREATE TEMP TABLE IF NOT EXISTS fork_items(id TEXT PRIMARY KEY, body TEXT NOT NULL,
                n INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS temp.fork_items_n ON fork_items(n);
             DELETE FROM temp.fork_events; DELETE FROM temp.fork_items;",
        )?;
        tx.execute(
            &format!("WITH model_ids AS MATERIALIZED (
                SELECT coalesce(json_extract(body,'$.item.call_id'),json_extract(body,'$.item.id')) AS id
                FROM {events} WHERE thread_id=?2 AND seq<=?3 AND json_extract(body,'$.kind')='modelItem'
                UNION ALL
                SELECT coalesce(json_extract(body,'$.item.block.tool_use_id'),json_extract(body,'$.item.block.id'),json_extract(body,'$.item.id'))
                FROM {events} WHERE thread_id=?2 AND seq<=?3 AND json_extract(body,'$.kind')='hostedItem'
             )
             INSERT INTO temp.fork_events(at,body)
             SELECT at,CASE WHEN json_extract(body,'$.kind') IN ('item','notification') THEN
                json_set(json_remove(body,'$.item.request'),'$.threadId',?1,'$.item.threadId',?1,
                    '$.item.originThreadId',coalesce(json_extract(body,'$.item.originThreadId'),?2),
                    '$.item.state',CASE WHEN json_extract(body,'$.item.state') IN ('running','pending')
                        THEN 'resolved' ELSE json_extract(body,'$.item.state') END)
             ELSE json_set(body,'$.threadId',?1,'$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?2)) END
             FROM {events} WHERE thread_id=?2 AND seq<=?3 AND
                (json_extract(body,'$.kind') IN ('modelItem','durableItem','memoryItem','workspaceItem','hostedItem','tickFolded','compaction','notification') OR
                (json_extract(body,'$.kind')='item' AND
                    (json_extract(body,'$.item.kind')='compaction' OR
                    (json_extract(body,'$.item.kind') IN ('user','assistant','reasoning','tool') AND
                     json_extract(body,'$.item.id') IN (SELECT id FROM model_ids)))))
             ORDER BY seq"),
            params![thread.id, source, boundary],
        )?;
        if let Some(mut item) = selected.clone() {
            item["threadId"] = json!(thread.id);
            if item["originThreadId"].is_null() {
                item["originThreadId"] = json!(source);
            }
            item.as_object_mut()
                .context("Fork message must be an object")?
                .remove("request");
            tx.execute(
                "INSERT INTO temp.fork_events(body) VALUES(?1)",
                [json!({"kind":"item","threadId":thread.id,"item":item}).to_string()],
            )?;
        }
        if *whole_idle {
            tx.execute(
                "INSERT INTO temp.fork_events(body)
                 SELECT json_object('kind','item','threadId',?1,'item',json_set(json_remove(body,'$.request'),
                    '$.threadId',?1,'$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?2),
                    '$.state',CASE WHEN json_extract(body,'$.state') IN ('running','pending')
                        THEN 'resolved' ELSE json_extract(body,'$.state') END))
                 FROM items WHERE thread_id=?2 AND
                    (json_extract(body,'$.kind')='compaction' OR
                    (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool') AND id IN (
                        SELECT coalesce(json_extract(body,'$.item.call_id'),json_extract(body,'$.item.id'))
                        FROM temp.fork_events WHERE json_extract(body,'$.kind')='modelItem'
                        UNION ALL
                        SELECT coalesce(json_extract(body,'$.item.block.tool_use_id'),json_extract(body,'$.item.block.id'),json_extract(body,'$.item.id'))
                        FROM temp.fork_events WHERE json_extract(body,'$.kind')='hostedItem'
                    )))
                 ORDER BY seq",
                params![thread.id, source],
            )?;
        }
        tx.execute(
            "INSERT INTO temp.fork_items(id,body,n)
             SELECT id,body,first_n FROM (
                SELECT json_extract(body,'$.item.id') AS id,json_extract(body,'$.item') AS body,
                    min(n) OVER (PARTITION BY json_extract(body,'$.item.id')) AS first_n,
                    row_number() OVER (PARTITION BY json_extract(body,'$.item.id') ORDER BY n DESC) AS revision
                FROM temp.fork_events WHERE json_extract(body,'$.kind') IN ('item','notification')
             ) WHERE revision=1",
            [],
        )?;
        let pending = rows(
            &tx,
            "SELECT call.body FROM temp.fork_events AS call
             WHERE json_extract(call.body,'$.kind')='modelItem'
                AND json_extract(call.body,'$.item.type')='function_call'
                AND json_extract(call.body,'$.item.call_id') NOT IN (
                    SELECT json_extract(body,'$.item.call_id') FROM temp.fork_events
                        WHERE json_extract(body,'$.kind')='modelItem'
                        AND json_extract(body,'$.item.type')='function_call_output'
                        AND json_extract(body,'$.item.output') NOT IN (?1, ?2)
                ) ORDER BY call.n",
            params![
                river_pilot_harness::compaction::NOT_YET_AVAILABLE,
                river_pilot_harness::context::RUNNING_PLACEHOLDER
            ],
        )?;
        for call in pending {
            let call_id = call["item"]["call_id"]
                .as_str()
                .context("Fork tool call has no call_id")?;
            let owner = call["originThreadId"].as_str().unwrap_or(source);
            let output = format!(
                "This call belongs to source thread {owner}. Its result was not available at the fork point. It may still run or have side effects in the shared workspace. It is not running in this fork; do not repeat it without checking the source and obtaining authorization."
            );
            tx.execute(
                "INSERT INTO temp.fork_events(body) VALUES(?1)",
                [json!({"kind":"modelItem","threadId":thread.id,
                    "item":river_pilot_harness::Item::function_call_output(call_id, &output)})
                .to_string()],
            )?;
            tx.execute(
                "UPDATE temp.fork_items SET body=json_set(body,'$.state','resolved','$.text',?2,'$.tool.output',?2)
                 WHERE id=?1",
                params![call_id, output],
            )?;
            tx.execute(
                "INSERT INTO temp.fork_events(body)
                 SELECT json_object('kind','item','threadId',?1,'item',json(body))
                 FROM temp.fork_items WHERE id=?2",
                params![thread.id, call_id],
            )?;
        }
        tx.execute(
            "INSERT INTO temp.fork_events(body) VALUES(?1)",
            [json!({"kind":"status","threadId":thread.id,"status":"idle"}).to_string()],
        )?;
        if events != "main.events" {
            tx.execute(&format!("DELETE FROM {events}"), [])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Places the fork in the sidebar in one short transaction, marked as
    /// copying its history until `fill_fork` and its caller finish.
    pub(crate) fn place_fork(&mut self, fork: &mut PreparedFork) -> Result<Duration> {
        let thread = &mut fork.thread;
        let started = Instant::now();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The source may have begun a setup, or worktree cleanup may have
        // begun removing its worktree, since `prepare_fork` read it. The
        // fence stays held through the commit (`worktree_cleanup::admit_held`).
        let source_setup: Option<String> = tx.query_row(
            "SELECT json_extract(body,'$.setup') FROM threads WHERE id=?1",
            [&fork.source],
            |row| row.get(0),
        )?;
        if source_setup.is_some() {
            bail!(
                "Finish workspace setup before forking thread {}",
                fork.source
            );
        }
        let _admitted = crate::worktree_cleanup::admit_held(&thread.cwd)?;
        thread.position = tx.query_row(
            "SELECT coalesce(
                (SELECT max(json_extract(body,'$.position')) FROM threads WHERE json_extract(body,'$.placement')='active' AND json_extract(body,'$.warp')=?1),
                (SELECT max(json_extract(body,'$.position')) FROM threads WHERE json_extract(body,'$.placement')='active'),-1)+1",
            [&thread.warp], |row| row.get(0),
        )?;
        tx.execute("UPDATE threads SET body=json_set(body,'$.position',json_extract(body,'$.position')+1) WHERE json_extract(body,'$.placement')='active' AND json_extract(body,'$.position')>=?1", [thread.position])?;
        thread.last_used_at =
            tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| {
                row.get(0)
            })?;
        thread.setup = Some(Setup {
            state: SetupState::Preparing,
            detail: COPYING.to_owned(),
            reason: None,
        });
        tx.execute(
            "INSERT INTO threads VALUES(?1,?2)",
            params![thread.id, serde_json::to_string(&thread)?],
        )?;
        if let Some(workspace) = &fork.workspace {
            tx.execute(
                "INSERT INTO workspaces(thread_id,body) VALUES(?1,?2)",
                params![thread.id, workspace],
            )?;
        }
        tx.execute(
            "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'forked',?2,?3)",
            params![
                thread.id,
                thread.title,
                serde_json::to_string(&thread.forked_from)?
            ],
        )?;
        // What the source's model saw of the memory layer, its responses
        // may carry: the fork needs the same sharing decision before it
        // is published, wherever the fork point lies.
        if let Some(fork_source) = &thread.forked_from {
            let source = fork_source.thread_id.clone();
            let exposed: i64 = tx.query_row(
                "SELECT (SELECT count(*) FROM journal WHERE thread_id=?1 AND kind=?2)
                      + (SELECT count(*) FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind')=?3)",
                params![source, crate::memory::MEMORY_EXPOSURE, crate::agent::MEMORY_ITEM],
                |row| row.get(0),
            )?;
            if exposed > 0 {
                tx.execute(
                    "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,?2,?3,?4)",
                    params![
                        thread.id,
                        crate::memory::MEMORY_EXPOSURE,
                        "Memories were injected into this thread's model calls",
                        json!({"from": source}).to_string()
                    ],
                )?;
            }
        }
        crate::store::sync_flag_schema_version_for_change(&tx, false, !thread.flags.is_empty())?;
        tx.commit()?;
        crate::store::record_flagged_thread(&self.host, &thread.id, &thread.flags);
        Ok(started.elapsed())
    }

    /// Stages and copies the fork's history into its placed row, in
    /// transactions of at most `CHUNK_BYTES` or `CHUNK_ROWS`. Returns the
    /// longest of them.
    pub(crate) fn fill_fork(&mut self, fork: &PreparedFork) -> Result<Duration> {
        self.stage_history(fork)?;
        self.copy_staged_history(&fork.thread.id)
    }

    fn copy_staged_history(&mut self, id: &str) -> Result<Duration> {
        let mut longest = Duration::ZERO;
        let mut pause = false;
        for (start, end) in chunks(&rows_and_sizes(&self.conn, "fork_events")?) {
            if pause {
                std::thread::sleep(CHUNK_PAUSE);
            }
            pause = true;
            let started = Instant::now();
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let inserted = i64::try_from(tx.execute(
                "INSERT INTO events(at,thread_id,body)
                 SELECT at,?1,body FROM temp.fork_events WHERE n BETWEEN ?2 AND ?3 ORDER BY n",
                params![id, start, end],
            )?)?;
            let first = tx.last_insert_rowid() - inserted + 1;
            let stored: i64 = tx.query_row(
                "SELECT count(*) FROM events WHERE thread_id=?1 AND seq BETWEEN ?2 AND ?3",
                params![id, first, first + inserted - 1],
                |row| row.get(0),
            )?;
            if inserted != end - start + 1 || stored != inserted {
                bail!(
                    "Fork events {start}..={end} were written out of order: {stored} of {inserted} at seq {first}"
                );
            }
            tx.execute(
                "UPDATE temp.fork_events SET seq=?1+n-?2 WHERE n BETWEEN ?2 AND ?3",
                params![first, start, end],
            )?;
            tx.commit()?;
            longest = longest.max(started.elapsed());
        }
        for (start, end) in chunks(&rows_and_sizes(&self.conn, "fork_items")?) {
            if pause {
                std::thread::sleep(CHUNK_PAUSE);
            }
            pause = true;
            let started = Instant::now();
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO items(thread_id,id,body,seq)
                 SELECT ?1,item.id,item.body,event.seq FROM temp.fork_items AS item
                 JOIN temp.fork_events AS event ON event.n=item.n
                 WHERE item.n BETWEEN ?2 AND ?3 ORDER BY item.n",
                params![id, start, end],
            )?;
            tx.commit()?;
            longest = longest.max(started.elapsed());
        }
        Ok(longest)
    }
}

/// What a fork shows while its history is copied; a fork still showing it
/// at startup is a partial copy a crash left.
const COPYING: &str = "Copying history";

/// Whether `thread` is a fork whose history is still being copied.
pub(crate) fn copying(thread: &Thread) -> bool {
    thread.forked_from.is_some()
        && thread
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Preparing && setup.detail == COPYING)
}
const CHUNK_BYTES: i64 = 1 << 20;
const CHUNK_ROWS: usize = 500;

/// Longer than SQLite's longest busy-handler sleep (100 ms), so a writer
/// waiting on the lock gets it between chunks.
const CHUNK_PAUSE: Duration = Duration::from_millis(120);

pub(crate) struct PreparedFork {
    source: String,
    pub(crate) thread: Thread,
    selected: Option<Value>,
    boundary: i64,
    /// Source events at or before `boundary` when the fork was prepared.
    history: i64,
    whole_idle: bool,
    workspace: Option<String>,
}

pub(crate) fn rows_and_sizes(conn: &Connection, table: &str) -> Result<Vec<(i64, i64)>> {
    let mut statement = conn.prepare(&format!(
        "SELECT n,length(CAST(body AS BLOB)) FROM temp.{table} ORDER BY n"
    ))?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

struct Chunk {
    start: i64,
    end: i64,
    bytes: i64,
    rows: usize,
}

/// Splits rows, given as `(n, bytes)` in `n` order, into inclusive `n`
/// ranges of at most `CHUNK_BYTES` (or one larger row) and `CHUNK_ROWS` rows.
pub(crate) fn chunks(rows: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut ranges = Vec::new();
    let mut open: Option<Chunk> = None;
    for &(n, bytes) in rows {
        open = Some(match open {
            Some(chunk) if chunk.bytes + bytes <= CHUNK_BYTES && chunk.rows < CHUNK_ROWS => Chunk {
                end: n,
                bytes: chunk.bytes + bytes,
                rows: chunk.rows + 1,
                ..chunk
            },
            Some(chunk) => {
                ranges.push((chunk.start, chunk.end));
                Chunk {
                    start: n,
                    end: n,
                    bytes,
                    rows: 1,
                }
            }
            None => Chunk {
                start: n,
                end: n,
                bytes,
                rows: 1,
            },
        });
    }
    ranges.extend(open.map(|chunk| (chunk.start, chunk.end)));
    ranges
}

/// Removes the forks a crash left half-copied: those still marked as
/// copying their history.
pub(crate) fn remove_partial(conn: &Connection, host: &str) -> Result<usize> {
    let ids: Vec<String> = {
        let mut statement = conn.prepare(
            "SELECT id FROM threads WHERE json_extract(body,'$.forkedFrom') IS NOT NULL
             AND json_extract(body,'$.setup.state')='preparing' AND json_extract(body,'$.setup.detail')=?1
             AND coalesce(json_extract(body,'$.host'),'') IN ('',?2)",
        )?;
        let ids = statement.query_map([COPYING, host], |row| row.get(0))?;
        ids.collect::<rusqlite::Result<_>>()?
    };
    for id in &ids {
        crate::records::delete_thread_rows(conn, id)
            .with_context(|| format!("Removing partial fork {id}"))?;
    }
    Ok(ids.len())
}

/// Forks `source`, returning as soon as the fork's row is placed. Its history
/// copies in the background; until then the fork is marked as copying it, so
/// a turn or a delivery to it waits.
pub async fn execute(core: &Core, source: String, at_item: Option<String>) -> Result<Thread> {
    let connection = ForkConnection::of(core)?;
    let placing = connection.clone();
    let fork = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut store = placing.open()?;
        let mut fork = store.prepare_fork(&source, at_item.as_deref())?;
        let id = fork.thread.id.clone();
        hide(&id);
        if let Err(error) = store.place_fork(&mut fork) {
            reveal(&id);
            return Err(error);
        }
        Ok(fork)
    })
    .await
    .context("Fork thread worker failed")??;
    let thread = fork.thread.clone();
    let shifted: Vec<Thread> = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .filter(|other| {
            other.id == thread.id
                || (other.placement == Placement::Active && other.position > thread.position)
        })
        .collect();
    crate::warps::emit_threads(core, &shifted)?;
    let core = core.clone();
    tokio::spawn(async move {
        let id = fork.thread.id.clone();
        let filled = tokio::task::spawn_blocking(move || -> Result<()> {
            let mut store = connection.open()?;
            let longest = store.fill_fork(&fork)?;
            debug!(thread = %fork.thread.id, longest_ms = longest.as_millis(), "copied fork history");
            Ok(())
        })
        .await
        .context("Fork history worker failed")
        .and_then(|filled| filled);
        reveal(&id);
        match filled.and_then(|()| core.state.store.lock().set_setup(&id, None)) {
            Ok(thread) => {
                if let Err(error) = announce(&core, &thread) {
                    crate::errors::report(
                        &core,
                        None,
                        &format!("Announcing fork {id} after its history copied: {error:#}"),
                    );
                }
            }
            Err(error) => abandon(&core, &id, &error),
        }
    });
    Ok(thread)
}

/// The manifest of a fork of `source`, through `at_item` when given, for
/// another host to keep: the fork is made the way `execute` makes one, out
/// of the sidebar and hidden from the window, read whole, and deleted here
/// again, whether or not that worked. It keeps the source's saved
/// instructions and warp, and its title says it came from `from`.
pub(crate) async fn manifest_for_host(
    core: &Core,
    source: String,
    at_item: Option<String>,
    from: String,
) -> Result<Value> {
    let connection = ForkConnection::of(core)?;
    tokio::task::spawn_blocking(move || -> Result<Value> {
        let mut store = connection.open()?;
        let original = store.thread(&source)?;
        let mut fork = store.prepare_fork(&source, at_item.as_deref())?;
        fork.thread.warp = None;
        fork.thread.placement = Placement::Retired;
        // No host owns the staged fork, so no peer is ever sent its rows.
        fork.thread.host.clear();
        let id = fork.thread.id.clone();
        hide(&id);
        let built = (|| {
            store.place_fork(&mut fork)?;
            store.fill_fork(&fork)?;
            store.manifest(&id)
        })();
        let removed = crate::records::delete_thread_rows(&store.conn, &id);
        reveal(&id);
        let mut manifest = built.with_context(|| format!("Forking {source} for another host"))?;
        removed.with_context(|| format!("Removing {id}, the fork made for another host"))?;
        let thread = &mut manifest["details"]["thread"];
        thread["title"] = json!(format!("{} (from {from})", original.title));
        thread["instructions"] = json!(original.instructions);
        thread["placement"] = json!(Placement::Active);
        thread["setup"] = Value::Null;
        if let Some(warp) = &original.warp {
            thread["warp"] = json!(warp);
            manifest["warp"] = json!(store.warp(warp).ok());
        }
        Ok(manifest)
    })
    .await
    .context("Fork for another host worker failed")?
}

pub(crate) fn announce(core: &Core, thread: &Thread) -> Result<()> {
    let deleted = {
        let _order = crate::warps::ANNOUNCE.lock();
        let mut event = {
            let store = core.state.store.lock();
            match store.find_thread(&thread.id)? {
                Some(stored) if stored.deleted => crate::warps::thread_event(&store, &stored)?,
                Some(_) => crate::warps::thread_event(&store, thread)?,
                None => return Ok(()),
            }
        };
        let deleted = event["thread"]["deleted"] == true;
        if !deleted {
            // An empty `items`, not none: a desktop rereads a loaded fork's transcript only when it is present.
            event["items"] = json!([]);
        }
        core.emit("river-pilot-event", event)?;
        deleted
    };
    if deleted {
        return Ok(());
    }
    core.state.agent.wake_peer(core, &thread.id)
}

/// Forks this daemon is copying the history of. A peer without
/// `FORK_COMPLETION` is not shown them until the copy completes: it would
/// keep a transcript it read mid-copy as complete.
// COMPAT(fork completion): removed once no supported daemon lacks FORK_COMPLETION.
static HIDDEN: parking_lot::Mutex<Vec<String>> = parking_lot::const_mutex(Vec::new());

#[derive(Deserialize)]
struct EventHead {
    event: String,
    #[serde(default)]
    payload: Option<PayloadHead>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PayloadHead {
    thread_id: Option<String>,
}

pub(crate) fn hide(id: &str) {
    HIDDEN.lock().push(id.to_owned());
}

pub(crate) fn reveal(id: &str) {
    HIDDEN.lock().retain(|hidden| hidden != id);
}

/// Whether the broadcast frame `line` is an event of a fork whose history
/// is still being copied.
pub(crate) fn hidden_in(line: &str) -> bool {
    if !HIDDEN.lock().iter().any(|id| line.contains(id.as_str())) {
        return false;
    }
    let Some(thread) = serde_json::from_str::<EventHead>(line)
        .ok()
        .filter(|head| head.event == "river-pilot-event")
        .and_then(|head| head.payload?.thread_id)
    else {
        return false;
    };
    HIDDEN.lock().contains(&thread)
}

/// `snapshot` without the forks still copying their history, for a peer
/// without `FORK_COMPLETION`.
pub(crate) fn hide_copying(snapshot: &mut Value) {
    if let Some(threads) = snapshot["threads"].as_array_mut() {
        threads.retain(|thread| {
            thread["forkedFrom"].is_null()
                || thread["setup"]["state"] != "preparing"
                || thread["setup"]["detail"] != COPYING
        });
    }
}

/// Whether the linked peer `host` rereads a fork's transcript once the
/// fork's copy completes; a peer this daemon does not know is taken not to.
pub(crate) fn peer_reads_completed_forks(core: &Core, host: &str) -> bool {
    core.state.peers.get(host).is_some_and(|peer| {
        peer.session.state()["daemon"]["capabilities"]
            .as_array()
            .is_some_and(|capabilities| {
                capabilities
                    .iter()
                    .any(|capability| capability == crate::link::FORK_COMPLETION)
            })
    })
}

/// How long a fork asked for by a peer without `FORK_COMPLETION` waits for
/// its copy before the answer: under that peer's 30 s call timeout.
pub(crate) const LEGACY_FORK_WAIT: Duration = Duration::from_secs(25);

fn abandon(core: &Core, id: &str, error: &anyhow::Error) {
    let removed = {
        let _order = crate::warps::ANNOUNCE.lock();
        let removed = crate::records::delete_thread_rows(&core.state.store.lock().conn, id);
        if removed.is_ok()
            && let Err(emit) = core.emit(
                "river-pilot-event",
                json!({"kind":"threadDeleted","threadId":id}),
            )
        {
            tracing::error!(thread = %id, error = %format!("{emit:#}"), "announcing a removed fork");
        }
        removed
    };
    let mut message = format!("Copying history into fork {id} failed: {error:#}");
    if let Err(cleanup) = removed {
        message.push_str(&format!(
            "; removing the partial fork failed too: {cleanup:#}"
        ));
    }
    crate::errors::report(core, None, &message);
}

/// What a held fork writer says it got there with, and what it waits on.
#[cfg(test)]
pub(crate) type WriterHold = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

/// A fork's writer, held once its connection is open, for a test: by the
/// database's path.
#[cfg(test)]
pub(crate) static WRITER_HOLDS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<PathBuf, WriterHold>>,
> = std::sync::LazyLock::new(Default::default);

/// What opens a second connection to the thread database for a fork, so its
/// work never holds the daemon's own connection. It carries the store's
/// lock, so the work it does holds the lock until it ends, even after
/// whatever started it is gone.
#[derive(Clone)]
struct ForkConnection {
    path: PathBuf,
    archive: PathBuf,
    host: String,
    replicas: std::sync::Arc<parking_lot::Mutex<std::collections::HashMap<String, String>>>,
    shared_pin_epochs: std::sync::Arc<parking_lot::Mutex<std::collections::HashMap<String, u64>>>,
    lock: Option<crate::store::StoreLock>,
    wal_notifier: Option<crate::store::WalCommitNotifier>,
    normal_sync: bool,
}

impl ForkConnection {
    fn of(core: &Core) -> Result<Self> {
        let store = core.state.store.lock();
        if store.is_shutdown_fenced() {
            bail!("Store is shutting down");
        }
        Ok(Self {
            path: PathBuf::from(
                store
                    .conn
                    .path()
                    .context("Thread database has no file path")?,
            ),
            archive: store.archive.clone(),
            host: store.host.clone(),
            replicas: store.replicas.clone(),
            shared_pin_epochs: store.shared_pin_epochs.clone(),
            lock: store.lock(),
            wal_notifier: store.wal_commit_notifier(),
            normal_sync: store.uses_normal_sync(),
        })
    }

    fn open(self) -> Result<Store> {
        let mut conn =
            crate::store::connect(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE, self.lock)
                .with_context(|| format!("Opening fork database {}", self.path.display()))?;
        #[cfg(test)]
        if let Some((reached, held)) = WRITER_HOLDS.lock().remove(&self.path) {
            let _ = reached.send(());
            let _ = held.recv();
        }
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        // Match `Store::open_with`: use synchronous=NORMAL whenever WAL is
        // active and the main store has boot-state tracking armed (honoring
        // `synchronous=FULL` fallback), and hand WAL commits to the main
        // store's background checkpointer so forks neither stall on sync
        // auto-checkpoints nor leave uncheckpointed frames past the <=10 s
        // durability bound.
        let use_normal = if self.normal_sync {
            let journal_mode: String =
                conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
            journal_mode.eq_ignore_ascii_case("wal")
        } else {
            false
        };
        if use_normal {
            conn.pragma_update(None, "synchronous", "NORMAL")?;
        } else {
            #[cfg(target_os = "macos")]
            conn.pragma_update(None, "fullfsync", true)?;
        }
        conn.pragma_update(None, "journal_size_limit", crate::store::JOURNAL_SIZE_LIMIT)?;
        if let Some(notifier) = self.wal_notifier {
            let guard = notifier.try_register_auxiliary_writer()?;
            conn.attach_auxiliary_writer(guard);
            crate::log::watch_commits_with(&mut conn, notifier.into_hook())?;
        }
        let store_id = crate::store::next_store_id();
        crate::store::install_privacy_epoch_triggers(&conn, &self.host, store_id)?;
        Ok(Store {
            threads: ThreadCache::watch(&mut conn)?,
            conn,
            archive: self.archive,
            archived: Default::default(),
            archived_at: Default::default(),
            viewing: None,
            host: self.host,
            restart: None,
            watch_outbox: Vec::new(),
            settled_outbox: None,
            needs_outbox: Default::default(),
            pending_share_revokes: Default::default(),
            nudge_after_secs: crate::config::Nudge::default().after_secs(),
            ticks: crate::config::Ticks::default(),
            replicas: self.replicas,
            shared_pin_epochs: self.shared_pin_epochs,
            boot_tail_key: std::sync::Arc::new(crate::sync::BootTailKey::random()),
            store_id,
        })
    }
}

/// Turns `thread`, a copy of another thread about to be stored under a new
/// id, into a fresh identity's state: none of its source's runtime, stop,
/// scheduling, delegation or ownership state goes with it. Every path that
/// copies a thread under a new id calls it: `Store::fork` (a whole thread, at
/// a message, or a fork of a fork) and an import that diverges from the local
/// copy (`Store::import_thread`). Each then sets its own title, lineage,
/// placement and pause.
pub(crate) fn fresh_identity(thread: &mut Thread) {
    // The copy has run no turn.
    thread.status = Status::Idle;
    thread.active_turn = false;
    thread.compacting = false;
    thread.running_tools.clear();
    thread.waiting_on_tools = false;
    thread.failed_on = None;
    thread.dreaming = false;
    // A stop's marks each mean a pause, and Stop All's interruption a turn
    // that ran: the copy has neither, so Resume All leaves it alone.
    thread.queue_paused = false;
    thread.stopped_by_user = false;
    thread.stopped_by_all = false;
    thread.interrupted_by_all = false;
    // Nothing armed for the source wakes the copy.
    thread.sleep = None;
    thread.reminder = None;
    thread.retry = None;
    thread.nudge = None;
    thread.persistent = None;
    thread.retire_on_idle = false;
    // The copy answers to no caller, acts for no one and holds no grant.
    thread.parent = None;
    thread.delegation = None;
    thread.request_id = None;
    thread.peer_only = false;
    thread.publication = None;
    thread.published = None;
    thread.role = None;
    thread.delegate = false;
    thread.allowed.clear();
    thread.moved_to = None;
    // Nor does it report to its source's captain, which would then hear
    // from it and hold authority over it.
    thread.reports_to = None;
    // A copy of the memory agent is an ordinary thread: its identity is a
    // journal row, which a copy does not take, and the flags that mirror it
    // go with it.
    thread.memory_agent = false;
    thread.memory_hold = false;
}
