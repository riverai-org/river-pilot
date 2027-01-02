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
    team_sharing::{WarpGate, WarpWriteAuth, WarpWriteTarget, authorize_warp_write, rpcs},
};

impl Store {
    #[cfg(any(test, feature = "test-support"))]
    pub fn fork(&mut self, source: &str, at_item: Option<&str>) -> Result<Thread> {
        let mut fork = self.prepare_fork(source, at_item)?;
        let (a, g) = crate::team_sharing::tool::test_gate();
        self.place_fork(&mut fork, (&a, &g))?;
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
        self.prepare_fork_with_mode(source, at_item, false)
    }

    pub(crate) fn prepare_fork_with_mode(
        &mut self,
        source: &str,
        at_item: Option<&str>,
        full_history: bool,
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
        let mut history_source = source.to_owned();
        let mut history_source_thread = thread.clone();
        let mut ancestor_upper: Option<i64> = None;
        let selected: Option<Value> = at_item
            .map(|id| -> Result<_> {
                let mut cur_id = source.to_owned();
                let mut cur_thread = thread.clone();
                let mut upper: Option<i64> = None;
                let mut visited = std::collections::HashSet::from([cur_id.clone()]);
                loop {
                    let found: Option<String> = match upper {
                        Some(limit) => tx
                            .query_row(
                                "SELECT body FROM items WHERE thread_id=?1 AND id=?2 AND seq<?3",
                                params![&cur_id, id, limit],
                                |row| row.get(0),
                            )
                            .optional()?,
                        None => tx
                            .query_row(
                                "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
                                params![&cur_id, id],
                                |row| row.get(0),
                            )
                            .optional()?,
                    };
                    if let Some(body) = found {
                        let item: Value = serde_json::from_str(&body)?;
                        if !matches!(item["kind"].as_str(), Some("user" | "assistant"))
                            || item["state"] != "complete"
                        {
                            bail!("Only completed user or assistant messages can be forked");
                        }
                        history_source = cur_id;
                        history_source_thread = cur_thread;
                        ancestor_upper = upper;
                        return Ok(item);
                    }
                    let Some((parent, cutoff)) = authorized_fork_parent_conn(&tx, &cur_thread)?
                    else {
                        bail!("Reading fork message {id} in thread {source}: not found");
                    };
                    if !visited.insert(parent.id.clone()) {
                        bail!("Reading fork message {id} in thread {source}: not found");
                    }
                    upper = Some(upper.map_or(cutoff, |u| u.min(cutoff)));
                    cur_id = parent.id.clone();
                    cur_thread = parent;
                }
            })
            .transpose()?;
        let boundary: i64 = if let Some(id) = at_item {
            let hot: Option<i64> = match ancestor_upper {
                Some(limit) => tx
                    .query_row(
                        "SELECT seq FROM events WHERE thread_id=?1 AND seq<?3 AND json_extract(body,'$.item.id')=?2 AND (json_extract(body,'$.kind')='notification' OR (json_extract(body,'$.kind')='modelItem' AND json_extract(body,'$.item.type')='message')) ORDER BY seq DESC LIMIT 1",
                        params![&history_source, id, limit],
                        |row| row.get(0),
                    )
                    .optional()?,
                None => tx
                    .query_row(
                        "SELECT seq FROM events WHERE thread_id=?1 AND json_extract(body,'$.item.id')=?2 AND (json_extract(body,'$.kind')='notification' OR (json_extract(body,'$.kind')='modelItem' AND json_extract(body,'$.item.type')='message')) ORDER BY seq DESC LIMIT 1",
                        params![&history_source, id],
                        |row| row.get(0),
                    )
                    .optional()?,
            };
            // The message's events may be archived (`crate::events_archive`).
            let cold_upper = ancestor_upper.map_or(i64::MAX, |limit| limit.saturating_sub(1));
            let cold = match crate::events_archive::newest_cold_seq(&tx, &history_source)? {
                Some(newest) if hot.is_none_or(|hot| hot < newest) => {
                    crate::events_archive::newest(&tx, &history_source, 0..=cold_upper, |body| {
                        let kind = body["kind"].as_str();
                        body["item"]["id"] == id
                            && (kind == Some("notification")
                                || (kind == Some("modelItem") && body["item"]["type"] == "message"))
                    })?
                    .map(|row| row.seq)
                }
                _ => None,
            };
            hot.max(cold)
                .with_context(|| format!("Message {id} has no saved model history to fork yet"))?
        } else if thread.status == Status::Idle {
            tx.query_row(
                "SELECT coalesce(max(seq),0) FROM events WHERE thread_id=?1",
                [&history_source],
                |row| row.get(0),
            )?
        } else {
            tx.query_row("SELECT coalesce(max(seq),0) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='status' AND json_extract(body,'$.status')='idle'", [&history_source], |row| row.get(0))?
        };
        let whole_idle =
            at_item.is_none() && thread.status == Status::Idle && history_source == source;
        // For local forks, copy only from the latest compaction at or before
        // `boundary`; pre-compaction UI history stays on `history_source` and is
        // loaded on demand by `Store::transcript_page`.
        let floor_seq: i64 = if full_history {
            0
        } else {
            let hot_compaction: Option<i64> = tx
                .query_row(
                    "SELECT max(seq) FROM events INDEXED BY events_kind_thread
                     WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction' AND seq<=?2",
                    params![&history_source, boundary],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let cold_compaction =
                match crate::events_archive::newest_cold_seq(&tx, &history_source)? {
                    Some(newest) if hot_compaction.is_none_or(|hot| hot < newest) => {
                        crate::events_archive::newest(&tx, &history_source, 0..=boundary, |body| {
                            body["kind"] == "compaction"
                        })?
                        .map(|row| row.seq)
                    }
                    _ => None,
                };
            hot_compaction.max(cold_compaction).unwrap_or(0)
        };
        let parent_has_earlier = floor_seq > 0
            && (tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM items
                    WHERE thread_id=?1 AND seq<?2
                      AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                        OR json_extract(body,'$.notification')=1)
                 )",
                params![&history_source, floor_seq],
                |row| row.get::<_, bool>(0),
            )? || authorized_fork_parent_conn(&tx, &history_source_thread)?.is_some());
        let inherited_before = if full_history {
            None
        } else if parent_has_earlier {
            Some(floor_seq)
        } else {
            None
        };
        let cold_count = if crate::events_archive::newest_cold_seq(&tx, &history_source)?
            .is_some_and(|newest| newest >= floor_seq)
        {
            crate::events_archive::count_through(&tx, &history_source, boundary)?
                - if floor_seq > 0 {
                    crate::events_archive::count_through(&tx, &history_source, floor_seq - 1)?
                } else {
                    0
                }
        } else {
            0
        };
        let history: i64 = tx.query_row(
            "SELECT count(*) FROM events WHERE thread_id=?1 AND seq>=?2 AND seq<=?3",
            params![&history_source, floor_seq, boundary],
            |row| row.get::<_, i64>(0),
        )? + cold_count;
        let source_no_trace = thread.no_trace
            || thread.privacy_locked
            || crate::store::is_thread_trace_locked_conn(&tx, source)?;
        let inherited_flags = crate::modules::inherited_thread_flags(&self.host, &thread);
        thread.id = Uuid::new_v4().to_string();
        thread.title = format!("{} (fork)", thread.title);
        fresh_identity(&mut thread);
        thread.no_trace = source_no_trace;
        thread.flags.extend(inherited_flags);
        thread.placement = Placement::Active;
        thread.hold.clear();
        thread.draft.clear();
        thread.document.clear();
        thread.scroll = 0.0;
        thread.scroll_anchor = None;
        thread.instructions.clear();
        thread.instructions_file = None;
        thread.standing_orders.clear();
        thread.style = crate::style::ThreadStyle::default();
        thread.unread = false;
        thread.untitled = false;
        thread.forked_from = Some(ForkSource {
            thread_id: history_source.clone(),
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
            history_source,
            thread,
            selected,
            floor_seq,
            inherited_before,
            full_history,
            boundary,
            history,
            whole_idle,
            workspace,
        })
    }

    /// Builds the fork's history in this connection's temp tables from the
    /// source's rows in `floor_seq..=boundary`, without the write lock.
    pub(crate) fn stage_history(&mut self, fork: &PreparedFork) -> Result<()> {
        let PreparedFork {
            history_source,
            thread,
            selected,
            floor_seq,
            boundary,
            history,
            whole_idle,
            ..
        } = fork;
        let source = history_source.as_str();
        let tx = self.conn.transaction()?;
        // Only materialize archived cold segments when `floor_seq` actually
        // reaches into archived history; normal post-compaction local forks
        // live completely in hot `events` and skip archive decompression.
        let events = if crate::events_archive::newest_cold_seq(&tx, source)?
            .is_some_and(|newest| newest >= *floor_seq)
        {
            crate::events_archive::fork_source(&tx, source, *boundary)?
        } else {
            "main.events"
        };
        let now: i64 = tx.query_row(
            &format!("SELECT count(*) FROM {events} WHERE thread_id=?1 AND seq>=?2 AND seq<=?3"),
            params![source, floor_seq, boundary],
            |row| row.get(0),
        )?;
        if now != *history {
            bail!(
                "Thread {source}'s history changed while it was being forked ({history} events in {floor_seq}..={boundary}, now {now}); fork it again"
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
        // Cross-host handoffs (`full_history = true`) must produce a
        // self-contained transcript, so prepend any pre-compaction UI items
        // that `history_source` still inherits via `fork_inheritance`.
        if fork.full_history {
            for mut item in inherited_transcript_items_conn(&tx, source, Some(&thread.id), false)? {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("seq");
                }
                tx.execute(
                    "INSERT INTO temp.fork_events(body) VALUES(?1)",
                    [json!({"kind":"item","threadId":thread.id,"item":item}).to_string()],
                )?;
            }
        }
        // When `floor_seq` starts at a compaction that summarized away every
        // user message, carry the single newest unfolded user `modelItem`
        // before `floor_seq` so `Store::history(&fork_id)?.input_id` stays exact.
        if *floor_seq > 0 {
            let has_post_compaction_user: bool = tx.query_row(
                &format!(
                    "SELECT EXISTS(
                        SELECT 1 FROM {events} e
                        WHERE e.thread_id=?1 AND e.seq>=?2 AND e.seq<=?3
                          AND json_extract(e.body,'$.kind')='modelItem'
                          AND json_extract(e.body,'$.item.role')='user'
                          AND json_extract(e.body,'$.item.id') IS NOT NULL
                          AND NOT EXISTS(
                              SELECT 1 FROM {events} f
                              WHERE f.thread_id=?1 AND f.seq>=?2 AND f.seq<=?3
                                AND json_extract(f.body,'$.kind')='tickFolded'
                                AND json_extract(f.body,'$.tickId')=json_extract(e.body,'$.item.id')
                          )
                     )"
                ),
                params![source, floor_seq, boundary],
                |row| row.get(0),
            )?;
            if !has_post_compaction_user {
                let prior_hot: Option<(String, String)> = tx
                    .query_row(
                        "SELECT at, body FROM events INDEXED BY events_kind_thread
                         WHERE json_extract(body,'$.kind')='modelItem' AND thread_id=?1 AND seq<?2
                           AND json_extract(body,'$.item.role')='user'
                           AND json_extract(body,'$.item.id') IS NOT NULL
                           AND NOT EXISTS(
                               SELECT 1 FROM events f INDEXED BY events_kind_thread
                               WHERE f.thread_id=?1 AND json_extract(f.body,'$.kind')='tickFolded'
                                 AND f.seq<?2
                                 AND json_extract(f.body,'$.tickId')=json_extract(events.body,'$.item.id')
                           )
                         ORDER BY seq DESC LIMIT 1",
                        params![source, floor_seq],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let prior = match prior_hot {
                    Some(row) => Some(row),
                    None => {
                        let hot_folded: std::collections::HashSet<String> = {
                            let mut stmt = tx.prepare(
                                "SELECT json_extract(body,'$.tickId') FROM events INDEXED BY events_kind_thread
                                 WHERE thread_id=?1 AND json_extract(body,'$.kind')='tickFolded' AND seq<?2",
                            )?;
                            stmt.query_map(params![source, floor_seq], |row| {
                                row.get::<_, Option<String>>(0)
                            })?
                            .filter_map(|row| row.ok().flatten())
                            .collect()
                        };
                        crate::events_archive::newest_unfolded_user_input(
                            &tx,
                            source,
                            0..=(*floor_seq - 1),
                            &hot_folded,
                        )?
                        .map(|row| (row.at, row.body))
                    }
                };
                if let Some((at, raw)) = prior
                    && let Ok(mut body) = serde_json::from_str::<Value>(&raw)
                {
                    body["threadId"] = json!(thread.id);
                    if body["originThreadId"].is_null() {
                        body["originThreadId"] = json!(source);
                    }
                    // Tag this carried `input_id` marker so materialization drops it
                    // once the real pre-compaction events are restored in order.
                    body["forkInputCarry"] = json!(true);
                    tx.execute(
                        "INSERT INTO temp.fork_events(at,body) VALUES(?1,?2)",
                        params![at, body.to_string()],
                    )?;
                }
            }
        }
        tx.execute(
            &format!("WITH model_ids AS MATERIALIZED (
                SELECT coalesce(json_extract(body,'$.item.call_id'),json_extract(body,'$.item.id')) AS id
                FROM {events} WHERE thread_id=?2 AND seq>=?4 AND seq<=?3 AND json_extract(body,'$.kind')='modelItem'
                UNION ALL
                SELECT coalesce(json_extract(body,'$.item.block.tool_use_id'),json_extract(body,'$.item.block.id'),json_extract(body,'$.item.id'))
                FROM {events} WHERE thread_id=?2 AND seq>=?4 AND seq<=?3 AND json_extract(body,'$.kind')='hostedItem'
             )
             INSERT INTO temp.fork_events(at,body)
             SELECT at,CASE WHEN json_extract(body,'$.kind') IN ('item','notification') THEN
                json_set(json_remove(body,'$.item.request'),'$.threadId',?1,'$.item.threadId',?1,
                    '$.item.originThreadId',coalesce(json_extract(body,'$.item.originThreadId'),?2),
                    '$.item.state',CASE WHEN json_extract(body,'$.item.state') IN ('running','pending')
                        THEN 'resolved' ELSE json_extract(body,'$.item.state') END)
             ELSE json_set(body,'$.threadId',?1,'$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?2)) END
             FROM {events} WHERE thread_id=?2 AND seq>=?4 AND seq<=?3 AND
                (json_extract(body,'$.kind') IN ('modelItem','durableItem','memoryItem','workspaceItem','hostedItem','tickFolded','compaction','notification') OR
                (json_extract(body,'$.kind')='item' AND
                    (json_extract(body,'$.item.kind')='compaction' OR
                    (json_extract(body,'$.item.kind') IN ('user','assistant','reasoning','tool') AND
                     json_extract(body,'$.item.id') IN (SELECT id FROM model_ids)))))
             ORDER BY seq"),
            params![thread.id, source, boundary, floor_seq],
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
                 FROM items WHERE thread_id=?2 AND seq>=?3 AND
                    (json_extract(body,'$.kind')='compaction' OR
                    (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool') AND id IN (
                        SELECT coalesce(json_extract(body,'$.item.call_id'),json_extract(body,'$.item.id'))
                        FROM temp.fork_events WHERE json_extract(body,'$.kind')='modelItem'
                        UNION ALL
                        SELECT coalesce(json_extract(body,'$.item.block.tool_use_id'),json_extract(body,'$.item.block.id'),json_extract(body,'$.item.id'))
                        FROM temp.fork_events WHERE json_extract(body,'$.kind')='hostedItem'
                    )))
                 ORDER BY seq",
                params![thread.id, source, floor_seq],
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
        // Keep only the final snapshot of each `kind='item'` event at its first
        // sequence position so streaming snapshots and `whole_idle` re-inserts
        // are not copied redundantly into `events` on every fork.
        tx.execute(
            "UPDATE temp.fork_events
             SET body=json_object(
                'kind','item',
                'threadId',?1,
                'item',json((SELECT body FROM temp.fork_items WHERE n=temp.fork_events.n))
             )
             WHERE json_extract(body,'$.kind')='item'
                AND n IN (SELECT n FROM temp.fork_items)",
            [&thread.id],
        )?;
        tx.execute(
            "DELETE FROM temp.fork_events
             WHERE json_extract(body,'$.kind')='item'
                AND json_extract(body,'$.item.id') IS NOT NULL
                AND n NOT IN (SELECT n FROM temp.fork_items)",
            [],
        )?;
        // Close any unfinished `function_call` — both post-compaction `modelItem`
        // calls and calls carried inside the latest `compaction` event with a
        // placeholder output — so the fork never replays source-owned tool work.
        let mut pending_calls: Vec<(String, String)> = Vec::new();
        let mut seen_pending: std::collections::HashSet<String> = std::collections::HashSet::new();
        let completed_outputs: std::collections::HashSet<String> = {
            let mut stmt = tx.prepare(
                "SELECT json_extract(body,'$.item.call_id') FROM temp.fork_events
                 WHERE json_extract(body,'$.kind')='modelItem'
                   AND json_extract(body,'$.item.type')='function_call_output'
                   AND json_extract(body,'$.item.output') NOT IN (?1, ?2)
                   AND json_extract(body,'$.item.output') NOT LIKE (?2 || ' [call_id=%')",
            )?;
            stmt.query_map(
                params![
                    river_pilot_harness::compaction::NOT_YET_AVAILABLE,
                    river_pilot_harness::context::RUNNING_PLACEHOLDER
                ],
                |row| row.get::<_, Option<String>>(0),
            )?
            .filter_map(|row| row.ok().flatten())
            .collect()
        };
        if let Some(compaction_raw) = tx
            .query_row(
                "SELECT body FROM temp.fork_events WHERE json_extract(body,'$.kind')='compaction' ORDER BY n DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            && let Ok(compaction) = serde_json::from_str::<Value>(&compaction_raw)
        {
            let owner = compaction["originThreadId"]
                .as_str()
                .unwrap_or(source)
                .to_owned();
            let items_arr = compaction["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let mut compaction_done: std::collections::HashSet<&str> =
                std::collections::HashSet::new();
            for item in items_arr {
                if item["type"] == "function_call_output"
                    && let Some(call_id) = item["call_id"].as_str()
                {
                    let out = item["output"].as_str().unwrap_or_default();
                    if out != river_pilot_harness::compaction::NOT_YET_AVAILABLE
                        && !river_pilot_harness::context::is_running_placeholder(out)
                    {
                        compaction_done.insert(call_id);
                    }
                }
            }
            for item in items_arr {
                if item["type"] == "function_call"
                    && let Some(call_id) = item["call_id"].as_str()
                    && !compaction_done.contains(call_id)
                    && !completed_outputs.contains(call_id)
                    && seen_pending.insert(call_id.to_owned())
                {
                    pending_calls.push((call_id.to_owned(), owner.clone()));
                }
            }
        }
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
                        AND json_extract(body,'$.item.output') NOT LIKE (?2 || ' [call_id=%')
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
            let owner = call["originThreadId"].as_str().unwrap_or(source).to_owned();
            if seen_pending.insert(call_id.to_owned()) {
                pending_calls.push((call_id.to_owned(), owner));
            }
        }
        for (call_id, owner) in pending_calls {
            let output = format!(
                "This call belongs to source thread {owner}. Its result was not available at the fork point. It may still run or have side effects in the shared workspace. It is not running in this fork; do not repeat it without checking the source and obtaining authorization."
            );
            tx.execute(
                "INSERT INTO temp.fork_events(body) VALUES(?1)",
                [json!({"kind":"modelItem","threadId":thread.id,
                    "item":river_pilot_harness::Item::function_call_output(&call_id, &output)})
                .to_string()],
            )?;
            tx.execute(
                "UPDATE temp.fork_items SET body=json_set(body,'$.state','resolved','$.text',?2,'$.tool.output',?2)
                 WHERE id=?1",
                params![&call_id, output],
            )?;
            tx.execute(
                "INSERT INTO temp.fork_events(body)
                 SELECT json_object('kind','item','threadId',?1,'item',json(body))
                 FROM temp.fork_items WHERE id=?2",
                params![thread.id, &call_id],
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
    pub(crate) fn place_fork(
        &mut self,
        fork: &mut PreparedFork,
        g: WarpGate<'_>,
    ) -> Result<Duration> {
        let t = WarpWriteTarget::Create(&fork.thread.flags);
        authorize_warp_write(self, g, t, fork.thread.warp.as_deref())?;
        let thread = &mut fork.thread;
        let started = Instant::now();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The source may have begun a setup, or worktree cleanup may have
        // begun removing its worktree, since `prepare_fork` read it. The
        // fence stays held through the commit (`worktree_cleanup::admit_held`).
        let (source_setup, source_locked): (Option<String>, bool) = tx.query_row(
            "SELECT json_extract(t.body,'$.setup'),
                    coalesce(json_extract(t.body,'$.noTrace'),0)!=0
                    OR coalesce(json_extract(t.body,'$.privacyLocked'),0)!=0
                    OR tt.thread_id IS NOT NULL
             FROM threads t
             LEFT JOIN thread_trace tt ON tt.thread_id = t.id
             WHERE t.id=?1",
            [&fork.source],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if source_setup.is_some() {
            bail!(
                "Finish workspace setup before forking thread {}",
                fork.source
            );
        }
        if source_locked {
            thread.no_trace = true;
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
        if thread.no_trace || thread.privacy_locked {
            crate::store::lock_thread_trace_conn(&tx, &thread.id)?;
        }
        // Mark this fork's copied item log entries so current window tails
        // skip them without altering `log` for peers, turns, or rollbacks.
        tx.execute(
            "INSERT OR REPLACE INTO fork_copy_log(thread_id,through) VALUES(?1,?2)",
            params![thread.id, i64::MAX],
        )?;
        if let Some(cutoff) = fork.inherited_before {
            tx.execute(
                "INSERT OR REPLACE INTO fork_inheritance(thread_id,source_thread_id,inherited_before) VALUES(?1,?2,?3)",
                params![thread.id, &fork.history_source, cutoff],
            )?;
        }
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
        for mem_source in [&fork.source, &fork.history_source] {
            let exposed: i64 = tx.query_row(
                "SELECT (SELECT count(*) FROM journal WHERE thread_id=?1 AND kind=?2)
                      + (SELECT count(*) FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind')=?3)",
                params![mem_source, crate::memory::MEMORY_EXPOSURE, crate::agent::MEMORY_ITEM],
                |row| row.get(0),
            )?;
            if exposed > 0 {
                tx.execute(
                    "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,?2,?3,?4)",
                    params![
                        thread.id,
                        crate::memory::MEMORY_EXPOSURE,
                        "Memories were injected into this thread's model calls",
                        json!({"from": mem_source}).to_string()
                    ],
                )?;
                break;
            }
        }
        if fork.inherited_before.is_some() {
            crate::store::sync_flag_schema_version_conn(&tx)?;
        } else {
            crate::store::sync_flag_schema_version_for_change(
                &tx,
                false,
                !thread.flags.is_empty(),
            )?;
        }
        tx.commit()?;
        crate::store::record_flagged_thread(&self.host, &thread.id, &thread.flags);
        Ok(started.elapsed())
    }

    /// Stages and copies the fork's history into its placed row, in
    /// transactions of at most `CHUNK_BYTES` or `CHUNK_ROWS`. Returns the
    /// longest of them.
    pub(crate) fn fill_fork(&mut self, fork: &PreparedFork) -> Result<Duration> {
        #[cfg(test)]
        invoke_before_fill_fork_hook(&self.root);
        self.stage_history(fork)?;
        self.copy_staged_history(&fork.thread.id)
    }

    fn copy_staged_history(&mut self, id: &str) -> Result<Duration> {
        with_chunk_busy_handler(&mut self.conn, |conn| {
            let mut longest = Duration::ZERO;
            let mut prev_elapsed: Option<Duration> = None;
            let mut last_long_yield = Instant::now();
            let mut yield_between_chunks = |prev: Option<Duration>| {
                if let Some(elapsed) = prev {
                    let pause = chunk_pause(elapsed, last_long_yield.elapsed());
                    std::thread::sleep(pause);
                    if pause >= CHUNK_PAUSE_BUSY {
                        last_long_yield = Instant::now();
                    }
                }
            };
            for (start, end) in chunks(&rows_and_sizes(conn, "fork_events")?) {
                yield_between_chunks(prev_elapsed);
                let expected: i64 = conn.query_row(
                    "SELECT count(*) FROM temp.fork_events WHERE n BETWEEN ?1 AND ?2",
                    params![start, end],
                    |row| row.get(0),
                )?;
                let wait_started = Instant::now();
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let hold_started = Instant::now();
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
                if inserted != expected || stored != inserted {
                    bail!(
                        "Fork events {start}..={end} were written out of order: {stored} of {inserted} (expected {expected}) at seq {first}"
                    );
                }
                tx.commit()?;
                let hold_elapsed = hold_started.elapsed();
                let total_elapsed = wait_started.elapsed();
                conn.execute(
                    "WITH numbered AS (
                        SELECT n, ?1 + row_number() OVER (ORDER BY n) - 1 AS new_seq
                        FROM temp.fork_events WHERE n BETWEEN ?2 AND ?3
                     )
                     UPDATE temp.fork_events
                     SET seq=(SELECT new_seq FROM numbered WHERE numbered.n=temp.fork_events.n)
                     WHERE n BETWEEN ?2 AND ?3",
                    params![first, start, end],
                )?;
                longest = longest.max(hold_elapsed);
                prev_elapsed = Some(total_elapsed);
            }
            for (start, end) in chunks(&rows_and_sizes(conn, "fork_items")?) {
                yield_between_chunks(prev_elapsed);
                let wait_started = Instant::now();
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let hold_started = Instant::now();
                tx.execute(
                    "INSERT INTO items(thread_id,id,body,seq)
                     SELECT ?1,item.id,item.body,event.seq FROM temp.fork_items AS item
                     JOIN temp.fork_events AS event ON event.n=item.n
                     WHERE item.n BETWEEN ?2 AND ?3 ORDER BY item.n",
                    params![id, start, end],
                )?;
                tx.commit()?;
                let hold_elapsed = hold_started.elapsed();
                let total_elapsed = wait_started.elapsed();
                longest = longest.max(hold_elapsed);
                prev_elapsed = Some(total_elapsed);
            }
            Ok(longest)
        })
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

/// Brief yield between fast, uncontended chunks so a waiting writer can enter
/// on its first SQLite busy retry without stretching long forks into 45 s stalls.
const CHUNK_PAUSE_IDLE: Duration = Duration::from_millis(5);
/// Longer than SQLite's longest busy-handler sleep (100 ms), used whenever a
/// chunk ran slowly or `CHUNK_LONG_YIELD_INTERVAL` elapsed since the last long
/// yield so a writer already in busy backoff is guaranteed bounded progress
/// well below `DEFAULT_BUSY_TIMEOUT` (5 s).
const CHUNK_PAUSE_BUSY: Duration = Duration::from_millis(120);
const CHUNK_CONTENDED: Duration = Duration::from_millis(50);
const CHUNK_LONG_YIELD_INTERVAL: Duration = Duration::from_millis(500);

/// Short, varied busy-retry sleeps (in ms) used by fork chunk copy instead of
/// SQLite's default `busy_timeout` callback, which escalates to 100 ms sleeps
/// (~109 ms on Windows' 15.625 ms `Sleep` tick) after 228 ms and can miss brief
/// gaps between back-to-back competing commits for the full 5 s timeout. Uses
/// Rust's high-resolution `std::thread::sleep` and varies the stride to avoid
/// phase-locking with periodic writers.
const CHUNK_BUSY_DELAYS_MS: &[u64] = &[1, 1, 2, 1, 2, 3, 1, 2];

/// Runs `work` with a fine-grained SQLite busy handler matching the
/// connection's configured `PRAGMA busy_timeout`, restoring the timeout on
/// return or panic. Connections with `busy_timeout == 0` (explicitly disabled
/// or using a caller-installed custom busy handler) are left untouched.
fn with_chunk_busy_handler<T>(
    conn: &mut Connection,
    work: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<T> {
    let timeout_ms: i64 = conn.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
    let Ok(ms) = u64::try_from(timeout_ms) else {
        return work(conn);
    };
    if ms == 0 {
        return work(conn);
    }
    let timeout = Duration::from_millis(ms);
    struct RestoreBusyTimeout<'a> {
        conn: &'a mut Connection,
        timeout: Duration,
    }
    impl Drop for RestoreBusyTimeout<'_> {
        fn drop(&mut self) {
            let _ = self.conn.busy_timeout(self.timeout);
        }
    }
    let mut started = Instant::now();
    conn.busy_handler(Some(move |retries: i32| {
        if retries == 0 {
            started = Instant::now();
        }
        let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        let idx = usize::try_from(retries).unwrap_or(0) % CHUNK_BUSY_DELAYS_MS.len();
        let delay = Duration::from_millis(CHUNK_BUSY_DELAYS_MS[idx]).min(remaining);
        std::thread::sleep(delay);
        true
    }))?;
    let guard = RestoreBusyTimeout { conn, timeout };
    work(guard.conn)
}

pub(crate) fn chunk_pause(previous_chunk: Duration, since_long_yield: Duration) -> Duration {
    if previous_chunk >= CHUNK_CONTENDED || since_long_yield >= CHUNK_LONG_YIELD_INTERVAL {
        CHUNK_PAUSE_BUSY
    } else {
        CHUNK_PAUSE_IDLE
    }
}

pub(crate) struct PreparedFork {
    source: String,
    history_source: String,
    pub(crate) thread: Thread,
    selected: Option<Value>,
    floor_seq: i64,
    inherited_before: Option<i64>,
    full_history: bool,
    boundary: i64,
    /// Source events in `floor_seq..=boundary` when the fork was prepared.
    history: i64,
    whole_idle: bool,
    workspace: Option<String>,
}

/// The `PRAGMA user_version` a store holding local on-demand fork inheritance
/// references needs: `11`, so older builds that do not know `fork_inheritance`
/// refuse to open the store instead of serving truncated history or losing
/// inheritance guarantees. Returns `0` when none exist so clean stores stay at
/// version `2` and roll back seamlessly (`Store::materialize_all_fork_inheritance`).
pub(crate) fn inheritance_fence(conn: &Connection) -> Result<i64> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance')",
        [],
        |row| row.get(0),
    )?;
    if has_table {
        let active: bool =
            conn.query_row("SELECT EXISTS(SELECT 1 FROM fork_inheritance)", [], |row| {
                row.get(0)
            })?;
        if active {
            return Ok(11);
        }
    }
    let has_cleared: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance_cleared')",
        [],
        |row| row.get(0),
    )?;
    if has_cleared {
        let pending_cleared: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM fork_inheritance_cleared)",
            [],
            |row| row.get(0),
        )?;
        if pending_cleared {
            return Ok(11);
        }
    }
    Ok(0)
}

/// Resolves `child`'s immediate authorized on-demand parent from the local-only
/// `fork_inheritance` table. Enforces same owning host, non-deleted parent, and
/// flag subset (`parent.flags ⊆ child.flags`) so no imported or less-restricted
/// thread can read a protected ancestor.
pub(crate) fn authorized_fork_parent_conn(
    conn: &Connection,
    child: &Thread,
) -> Result<Option<(Thread, i64)>> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(None);
    }
    let link: Option<(String, i64)> = conn
        .query_row(
            "SELECT source_thread_id, inherited_before FROM fork_inheritance WHERE thread_id=?1",
            [&child.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((source_id, cutoff)) = link else {
        return Ok(None);
    };
    let Some(parent_body): Option<String> = conn
        .query_row(
            "SELECT body FROM threads WHERE id=?1",
            [&source_id],
            |row| row.get(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let parent: Thread = serde_json::from_str(&parent_body)?;
    if parent.deleted
        || parent.host != child.host
        || !parent.flags.iter().all(|flag| child.flags.contains(flag))
    {
        return Ok(None);
    }
    Ok(Some((parent, cutoff)))
}

pub(crate) type InheritedAncestor = (String, i64, Vec<(String, i64)>);

/// Walks `id`'s authorized local `fork_inheritance` chain from **oldest**
/// ancestor to **newest** ancestor, returning `(ancestor_id, upper_cutoff,
/// nearer)` for each ancestor — where `nearer` carries `(thread_id, upper_seq)`
/// pairs for `id` (`i64::MAX`) and every intermediate ancestor at its own
/// applicable cutoff — so callers deduplicate only against nearer rows that are
/// actually visible within their cutoffs.
pub(crate) fn inherited_chain_conn(conn: &Connection, id: &str) -> Result<Vec<InheritedAncestor>> {
    let Some(root_body): Option<String> = conn
        .query_row("SELECT body FROM threads WHERE id=?1", [id], |row| {
            row.get(0)
        })
        .optional()?
    else {
        return Ok(Vec::new());
    };
    let mut cur_thread: Thread = serde_json::from_str(&root_body)?;
    let mut visited = std::collections::HashSet::from([cur_thread.id.clone()]);
    let mut nearer = vec![(cur_thread.id.clone(), i64::MAX)];
    let mut upper = i64::MAX;
    let mut chain = Vec::new();
    while let Some((parent, cutoff)) = authorized_fork_parent_conn(conn, &cur_thread)? {
        if !visited.insert(parent.id.clone()) {
            break;
        }
        upper = upper.min(cutoff);
        chain.push((parent.id.clone(), upper, nearer.clone()));
        nearer.push((parent.id.clone(), upper));
        cur_thread = parent;
    }
    chain.reverse();
    Ok(chain)
}

/// Returns every local fork (direct or transitive) that inherits from any
/// thread in `seeds`, so ancestor item or visibility changes propagate to
/// dependent forks' turn caches, replica change signals, and archives.
/// Tracks traversal expansion separately from affected descendants so a
/// dependent fork that also appears in `seeds` (e.g. renamed in the same
/// interval) is still included.
pub(crate) fn dependent_forks_conn(
    conn: &Connection,
    seeds: impl IntoIterator<Item = String>,
) -> Result<Vec<String>> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(Vec::new());
    }
    let mut queue: std::collections::VecDeque<String> = seeds.into_iter().collect();
    if queue.is_empty() {
        return Ok(Vec::new());
    }
    let mut expanded: std::collections::HashSet<String> = queue.iter().cloned().collect();
    let mut affected: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut dependents = Vec::new();
    let mut stmt =
        conn.prepare_cached("SELECT thread_id FROM fork_inheritance WHERE source_thread_id=?1")?;
    while let Some(parent_id) = queue.pop_front() {
        let mut cursor = stmt.query([&parent_id])?;
        while let Some(row) = cursor.next()? {
            let child_id: String = row.get(0)?;
            if affected.insert(child_id.clone()) {
                dependents.push(child_id.clone());
            }
            if expanded.insert(child_id.clone()) {
                queue.push_back(child_id);
            }
        }
    }
    Ok(dependents)
}

/// Returns whether `id` has a row in `fork_inheritance`.
pub(crate) fn has_inheritance_conn(conn: &Connection, id: &str) -> Result<bool> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fork_inheritance WHERE thread_id=?1)",
        [id],
        |row| row.get(0),
    )?)
}

/// Records a durable `fork_inheritance_cleared` reconciliation marker and a
/// `log` entry (with `owned` matching whether this host owns `id`) so replicas
/// (for owned threads) and open or reconnecting desktop windows (for both owned
/// and remote replicated threads) replay hard transcript invalidations across
/// partial catch-up failures, disconnects, and same-ID replacements.
///
/// Both rows commit together, in the caller's transaction or one of their
/// own: a window tail that read through the `log` row before its marker
/// committed would move its cursor past the marker's seq and never replay it.
pub(crate) fn record_inheritance_cleared_conn(conn: &Connection, id: &str) -> Result<()> {
    crate::store::atomically_conn(conn, "inheritance_cleared", |conn| {
        conn.execute(
            "INSERT INTO log(tbl, key, thread_id, owned)
             VALUES(
                 'items',
                 json_array(?1, ''),
                 ?1,
                 coalesce(
                     (SELECT iif(json_valid(body), json_extract(body,'$.host'), NULL) FROM threads WHERE id=?1)
                     = (SELECT host FROM log_self),
                     0
                 )
             )",
            [id],
        )?;
        let cleared_seq = conn.last_insert_rowid();
        conn.execute(
            "INSERT OR REPLACE INTO fork_inheritance_cleared(thread_id, cleared_seq) VALUES(?1, ?2)",
            params![id, cleared_seq],
        )?;
        Ok(())
    })
}

/// Transactionally invalidates cached turns, bumps `items_moved.moves` (so any
/// in-flight `turn_rows::hold` aborts without restoring stale restricted rows),
/// removes `id`'s `fork_inheritance` row, records a durable reconciliation
/// watermark in `fork_inheritance_cleared`, and writes an owned `log` item entry
/// so `sync::replica`, `SnapshotSince`, `items_since`, and archives all
/// reconcile even when materialization copies zero rows.
pub(crate) fn finalize_materialized_inheritance_conn(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM fork_inheritance WHERE thread_id=?1", [id])?;
    conn.execute("DELETE FROM turns WHERE thread_id=?1", [id])?;
    conn.execute("DELETE FROM turns_through WHERE thread_id=?1", [id])?;
    conn.execute(
        "INSERT INTO items_moved(thread_id, moves, folded) VALUES(?1, 1, 0)
         ON CONFLICT(thread_id) DO UPDATE SET moves = moves + 1",
        [id],
    )?;
    conn.execute(
        "INSERT INTO items_changes(thread_id, changes) VALUES(?1, 1)
         ON CONFLICT(thread_id) DO UPDATE SET changes=changes+1",
        [id],
    )?;
    record_inheritance_cleared_conn(conn, id)?;
    Ok(())
}

/// Whether `id` had an inheritance link cleared or invalidated after log seq `after`.
pub(crate) fn inheritance_cleared_after_conn(
    conn: &Connection,
    id: &str,
    after: i64,
) -> Result<bool> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance_cleared')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fork_inheritance_cleared WHERE thread_id=?1 AND cleared_seq>?2)",
        params![id, after],
        |row| row.get(0),
    )?)
}

/// Returns every thread whose `fork_inheritance_cleared` watermark falls in
/// `(after, through]`, ordered by `(cleared_seq, thread_id)`.
pub(crate) fn inheritance_cleared_in_range_conn(
    conn: &Connection,
    after: i64,
    through: i64,
) -> Result<Vec<String>> {
    if through <= after {
        return Ok(Vec::new());
    }
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance_cleared')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT thread_id FROM fork_inheritance_cleared
         WHERE cleared_seq>?1 AND cleared_seq<=?2
         ORDER BY cleared_seq, thread_id",
    )?;
    let rows = stmt.query_map(params![after, through], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Returns every thread owned by `host` whose `fork_inheritance_cleared`
/// watermark falls in `(after, through]`, paired with its `cleared_seq`,
/// ordered by `(cleared_seq, thread_id)`.
pub(crate) fn owned_inheritance_cleared_in_range_conn(
    conn: &Connection,
    host: &str,
    after: i64,
    through: i64,
) -> Result<Vec<(String, i64)>> {
    if through <= after {
        return Ok(Vec::new());
    }
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance_cleared')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT c.thread_id, c.cleared_seq
         FROM fork_inheritance_cleared c
         JOIN threads t ON t.id=c.thread_id
         WHERE c.cleared_seq>?1 AND c.cleared_seq<=?2
           AND iif(json_valid(t.body), json_extract(t.body,'$.host'), NULL)=?3
         ORDER BY c.cleared_seq, c.thread_id",
    )?;
    let rows = stmt.query_map(params![after, through, host], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Returns the earliest `log.seq` in `(after, through]` at which `ancestor_id`
/// edited or deleted an item in the inherited prefix (`items.seq IS NULL OR
/// items.seq < cutoff`). Normal post-cutoff items written to an active parent
/// (`items.seq >= cutoff`) return `Ok(None)`.
pub(crate) fn ancestor_inherited_item_min_seq_conn(
    conn: &Connection,
    ancestor_id: &str,
    after: i64,
    through: i64,
    cutoff: i64,
) -> Result<Option<i64>> {
    if through <= after {
        return Ok(None);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT MIN(log.seq) FROM log INDEXED BY log_thread
         LEFT JOIN items ON items.thread_id=?1 AND items.id=json_extract(log.key,'$[1]')
         WHERE log.thread_id=?1 AND log.seq>?2 AND log.seq<=?3 AND log.tbl='items'
           AND (items.seq IS NULL OR items.seq<?4)",
    )?;
    Ok(
        stmt.query_row(params![ancestor_id, after, through, cutoff], |row| {
            row.get(0)
        })?,
    )
}

/// Returns whether `ancestor_id` had any item edited or deleted in the
/// inherited prefix (`items.seq IS NULL OR items.seq < cutoff`) in log range
/// `(after, through]`.
pub(crate) fn ancestor_inherited_item_changed_conn(
    conn: &Connection,
    ancestor_id: &str,
    after: i64,
    through: i64,
    cutoff: i64,
) -> Result<bool> {
    Ok(ancestor_inherited_item_min_seq_conn(conn, ancestor_id, after, through, cutoff)?.is_some())
}

/// Returns every local dependent fork (optionally filtered to `owner_host`)
/// whose authorized inherited prefix was affected by an ancestor item edit or
/// deletion in `(after, through]`, paired with the exact `MIN(log.seq)` of the
/// triggering ancestor item write. Inspects `fork_inheritance` directly so
/// `log_items_latest` coalescing cannot hide an earlier pre-cutoff edit behind
/// a later post-cutoff write across paginated sync boundaries.
pub(crate) fn affected_forks_in_range_conn(
    conn: &Connection,
    owner_host: Option<&str>,
    after: i64,
    through: i64,
) -> Result<Vec<(String, i64)>> {
    if through <= after {
        return Ok(Vec::new());
    }
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(Vec::new());
    }
    let forks: Vec<String> = if let Some(host) = owner_host {
        let mut stmt = conn.prepare_cached(
            "SELECT f.thread_id
             FROM fork_inheritance f
             JOIN threads t ON t.id=f.thread_id
             WHERE iif(json_valid(t.body), json_extract(t.body,'$.host'), NULL)=?1
             ORDER BY f.thread_id",
        )?;
        let rows = stmt.query_map([host], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    } else {
        let mut stmt =
            conn.prepare_cached("SELECT thread_id FROM fork_inheritance ORDER BY thread_id")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if forks.is_empty() {
        return Ok(Vec::new());
    }
    let mut cache: std::collections::HashMap<(String, i64), Option<i64>> =
        std::collections::HashMap::new();
    let mut out = Vec::new();
    for dep_id in forks {
        let mut earliest: Option<i64> = None;
        for (ancestor_id, cutoff, _) in inherited_chain_conn(conn, &dep_id)? {
            let key = (ancestor_id.clone(), cutoff);
            let min_seq = match cache.get(&key) {
                Some(&cached) => cached,
                None => {
                    let hit = ancestor_inherited_item_min_seq_conn(
                        conn,
                        &ancestor_id,
                        after,
                        through,
                        cutoff,
                    )?;
                    cache.insert(key, hit);
                    hit
                }
            };
            if let Some(seq) = min_seq {
                earliest = Some(earliest.map_or(seq, |prev| prev.min(seq)));
            }
        }
        if let Some(seq) = earliest {
            out.push((dep_id, seq));
        }
    }
    Ok(out)
}

/// Returns every dependent fork whose authorized inherited prefix was affected
/// by an item edit or deletion on any ancestor in `ancestor_seeds` within log
/// range `(after, through]`. Post-cutoff writes on active parents are ignored.
pub(crate) fn affected_forks_for_ancestor_items_conn(
    conn: &Connection,
    ancestor_seeds: impl IntoIterator<Item = String>,
    after: i64,
    through: i64,
) -> Result<Vec<String>> {
    if through <= after {
        return Ok(Vec::new());
    }
    let seed_set: std::collections::HashSet<String> = ancestor_seeds.into_iter().collect();
    if seed_set.is_empty() {
        return Ok(Vec::new());
    }
    let dependents = dependent_forks_conn(conn, seed_set.iter().cloned())?;
    if dependents.is_empty() {
        return Ok(Vec::new());
    }
    let mut cache: std::collections::HashMap<(String, i64), bool> =
        std::collections::HashMap::new();
    let mut out = Vec::new();
    for dep_id in dependents {
        let mut hit_any = false;
        for (ancestor_id, cutoff, _) in inherited_chain_conn(conn, &dep_id)? {
            if !seed_set.contains(&ancestor_id) {
                continue;
            }
            let key = (ancestor_id.clone(), cutoff);
            let changed = match cache.get(&key) {
                Some(&cached) => cached,
                None => {
                    let hit = ancestor_inherited_item_changed_conn(
                        conn,
                        &ancestor_id,
                        after,
                        through,
                        cutoff,
                    )?;
                    cache.insert(key, hit);
                    hit
                }
            };
            if changed {
                hit_any = true;
                break;
            }
        }
        if hit_any {
            out.push(dep_id);
        }
    }
    Ok(out)
}

fn invalidate_inherited_threads_conn(conn: &Connection, affected: &[String]) -> Result<()> {
    for tid in affected {
        conn.execute("DELETE FROM turns WHERE thread_id=?1", [tid])?;
        conn.execute("DELETE FROM turns_through WHERE thread_id=?1", [tid])?;
        conn.execute(
            "INSERT INTO items_moved(thread_id, moves, folded) VALUES(?1, 1, 0)
             ON CONFLICT(thread_id) DO UPDATE SET moves = moves + 1",
            [tid],
        )?;
        conn.execute(
            "INSERT INTO items_changes(thread_id, changes) VALUES(?1, 1)
             ON CONFLICT(thread_id) DO UPDATE SET changes = changes + 1",
            [tid],
        )?;
        record_inheritance_cleared_conn(conn, tid)?;
    }
    Ok(())
}

/// Transactionally purges cached `turns` and `turns_through`, bumps
/// `items_moved.moves` / `items_changes`, and records a durable
/// `fork_inheritance_cleared` watermark + `log` entry for `id` (when `id` has a
/// `fork_inheritance` row) and every transitive dependent fork of `id`. Called
/// inside `save_thread` (on `flags`/`deleted`/`host` changes) and `mark_deleted`
/// so visibility transitions invalidate folds, desktop windows, and replicas
/// without causing ordinary parent/child metadata updates to refold.
pub(crate) fn invalidate_inherited_turns_conn(conn: &Connection, id: &str) -> Result<()> {
    let mut affected = dependent_forks_conn(conn, [id.to_owned()])?;
    if has_inheritance_conn(conn, id)? {
        affected.push(id.to_owned());
    }
    invalidate_inherited_threads_conn(conn, &affected)
}

/// Invalidates only transitive dependent forks of `id` (not `id` itself), used
/// before hard-deleting `id`'s `threads` row.
pub(crate) fn invalidate_dependent_forks_conn(conn: &Connection, id: &str) -> Result<()> {
    let affected = dependent_forks_conn(conn, [id.to_owned()])?;
    invalidate_inherited_threads_conn(conn, &affected)
}

/// Reconciles every thread in `fork_inheritance` when `log::schema` detects a
/// schema-fingerprint transition (first upgrade from an older inheritance-aware
/// build or re-upgrade after a rollback to one). Older builds did not write
/// `fork_inheritance_cleared` markers on `flags`/`deleted`/`host` changes, so
/// recording one durable invalidation watermark per inheriting fork here ensures
/// any peer or window holding a pre-transition cursor reconciles restricted or
/// restored prefixes without affecting post-transition cursors or normal restarts.
pub(crate) fn reconcile_inherited_forks_on_upgrade_conn(conn: &Connection) -> Result<()> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(());
    }
    let mut stmt = conn.prepare("SELECT thread_id FROM fork_inheritance ORDER BY thread_id")?;
    let ids: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if ids.is_empty() {
        return Ok(());
    }
    invalidate_inherited_threads_conn(conn, &ids)
}

/// Snapshots the complete real pre-compaction events (including `modelItem`,
/// `hostedItem`, `compaction`, `notification`, and deduplicated `item` rows
/// from hot + archived history) for `id`'s authorized `fork_inheritance` chain
/// in chronological order, ready to prepend before `id`'s own events.
struct MaterializedPrefix {
    /// `(at, body)` rows to insert into `events` before `id`'s own events.
    events: Vec<(String, String)>,
    /// Deduplicated UI items `(item_id, body)` to insert into `items`.
    items: Vec<(String, Value)>,
    /// User `modelItem` IDs already present in `events` (either real restored
    /// originals or a single preserved carry marker when the oldest ancestor
    /// was inaccessible), so redundant `forkInputCarry` markers on `id` itself
    /// are dropped only when their input is already represented.
    covered_user_ids: std::collections::HashSet<String>,
}

fn ensure_no_copying_targets_conn(conn: &Connection, targets: &[String]) -> Result<()> {
    let has_copy_log: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_copy_log')",
        [],
        |row| row.get(0),
    )?;
    if !has_copy_log {
        return Ok(());
    }
    for tid in targets {
        let copying: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM fork_copy_log WHERE thread_id=?1 AND through=?2)",
            params![tid, i64::MAX],
            |row| row.get(0),
        )?;
        if copying {
            bail!(
                "Finish copying forked thread {tid} before materializing or replacing its ancestor"
            );
        }
    }
    Ok(())
}

fn snapshot_materialized_prefix_conn(conn: &Connection, id: &str) -> Result<MaterializedPrefix> {
    let chain = inherited_chain_conn(conn, id)?;
    if chain.is_empty() {
        return Ok(MaterializedPrefix {
            events: Vec::new(),
            items: Vec::new(),
            covered_user_ids: std::collections::HashSet::new(),
        });
    }
    let mut events_out: Vec<(String, String)> = Vec::new();
    let mut covered_user_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (ancestor_id, upper, nearer_ids) in &chain {
        let cutoff = upper.saturating_sub(1);
        let src_table = crate::events_archive::fork_source(conn, ancestor_id, cutoff)?;
        let nearer_json = serde_json::to_string(nearer_ids)?;
        let mut stmt = conn.prepare(&format!(
            "WITH model_ids AS MATERIALIZED (
                SELECT coalesce(json_extract(body,'$.item.call_id'),json_extract(body,'$.item.id')) AS id
                FROM {src_table} WHERE thread_id=?2 AND seq<?3 AND json_extract(body,'$.kind')='modelItem'
                UNION ALL
                SELECT coalesce(json_extract(body,'$.item.block.tool_use_id'),json_extract(body,'$.item.block.id'),json_extract(body,'$.item.id'))
                FROM {src_table} WHERE thread_id=?2 AND seq<?3 AND json_extract(body,'$.kind')='hostedItem'
             )
             SELECT ev.at, CASE WHEN json_extract(ev.body,'$.kind') IN ('item','notification') THEN
                json_set(json_remove(ev.body,'$.item.request'),'$.threadId',?1,'$.item.threadId',?1,
                    '$.item.originThreadId',coalesce(json_extract(ev.body,'$.item.originThreadId'),?2),
                    '$.item.state',CASE WHEN json_extract(ev.body,'$.item.state') IN ('running','pending')
                        THEN 'resolved' ELSE json_extract(ev.body,'$.item.state') END)
             ELSE json_set(ev.body,'$.threadId',?1,'$.originThreadId',coalesce(json_extract(ev.body,'$.originThreadId'),?2)) END
             FROM {src_table} AS ev
             WHERE ev.thread_id=?2 AND ev.seq<?3
               AND (
                json_extract(ev.body,'$.kind') IN ('modelItem','durableItem','memoryItem','workspaceItem','hostedItem','tickFolded','compaction','notification')
                OR (json_extract(ev.body,'$.kind')='item'
                    AND NOT EXISTS(
                        SELECT 1 FROM json_each(?4) AS n
                        JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                          AND own.id=json_extract(ev.body,'$.item.id')
                          AND own.seq<json_extract(n.value,'$[1]')
                    )
                    AND (json_extract(ev.body,'$.item.kind')='compaction'
                        OR (json_extract(ev.body,'$.item.kind') IN ('user','assistant','reasoning','tool')
                            AND json_extract(ev.body,'$.item.id') IN (SELECT id FROM model_ids))))
             )
             ORDER BY ev.seq ASC"
        ))?;
        let mut cursor = stmt.query(params![id, ancestor_id, upper, nearer_json])?;
        while let Some(row) = cursor.next()? {
            let at: String = row.get(0)?;
            let body: String = row.get(1)?;
            if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
                let is_carry = parsed["forkInputCarry"] == true;
                let user_id = (parsed["kind"] == "modelItem" && parsed["item"]["role"] == "user")
                    .then(|| parsed["item"]["id"].as_str().map(str::to_owned))
                    .flatten();
                if is_carry {
                    if let Some(uid) = user_id {
                        if !covered_user_ids.insert(uid) {
                            continue;
                        }
                    } else {
                        continue;
                    }
                } else if let Some(uid) = user_id {
                    covered_user_ids.insert(uid);
                }
            }
            events_out.push((at, body));
        }
        if src_table != "main.events" {
            conn.execute(&format!("DELETE FROM {src_table}"), [])?;
        }
    }
    let items_out = inherited_transcript_items_conn(conn, id, None, false)?
        .into_iter()
        .filter_map(|item| {
            let item_id = item["id"].as_str()?.to_owned();
            Some((item_id, item))
        })
        .collect();
    Ok(MaterializedPrefix {
        events: events_out,
        items: items_out,
        covered_user_ids,
    })
}

/// Applies a snapshotted `MaterializedPrefix` to `id` inside the active
/// transaction by prepending the real ancestor events before `id`'s own
/// re-inserted events (so all `events` + `items` are native, positive,
/// strictly ordered, and 100% reforkable / rollback-compatible).
fn apply_materialized_prefix_conn(
    conn: &Connection,
    id: &str,
    prefix: MaterializedPrefix,
) -> Result<usize> {
    if !prefix.events.is_empty() || !prefix.items.is_empty() {
        // Merge `id`'s own archived cold events and hot events in exact seq
        // order so materialization never orphans archived segments or reverses
        // item sequences, and drop a `forkInputCarry` marker ONLY when its
        // original user input (or an earlier preserved carry marker) is already
        // present in `prefix.covered_user_ids`.
        let mut own_by_seq: std::collections::BTreeMap<
            i64,
            (String, String, Option<String>, Option<String>),
        > = std::collections::BTreeMap::new();
        if crate::events_archive::newest_cold_seq(conn, id)?.is_some() {
            crate::events_archive::for_each(conn, id, 0..=i64::MAX, |row| {
                own_by_seq.insert(row.seq, (row.at, row.body, None, None));
                Ok(())
            })?;
        }
        {
            let mut stmt = conn.prepare(
                "SELECT seq, at, body, origin, origin_key FROM events WHERE thread_id=?1 ORDER BY seq ASC",
            )?;
            let mut cursor = stmt.query([id])?;
            while let Some(row) = cursor.next()? {
                own_by_seq.insert(
                    row.get(0)?,
                    (row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?),
                );
            }
        }
        let own_events: Vec<_> = own_by_seq
            .into_iter()
            .filter(|(_, (_, body, _, _))| {
                !serde_json::from_str::<Value>(body).ok().is_some_and(|v| {
                    v["forkInputCarry"] == true
                        && v["item"]["id"]
                            .as_str()
                            .is_some_and(|uid| prefix.covered_user_ids.contains(uid))
                })
            })
            .map(|(old_seq, (at, body, origin, origin_key))| {
                (old_seq, at, body, origin, origin_key)
            })
            .collect();
        let own_items: Vec<(String, String)> = {
            let mut stmt =
                conn.prepare("SELECT id, body FROM items WHERE thread_id=?1 ORDER BY seq ASC")?;
            stmt.query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        conn.execute("DELETE FROM events WHERE thread_id=?1", [id])?;
        let has_archive_segments: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='events_archive_segments')",
            [],
            |row| row.get(0),
        )?;
        if has_archive_segments {
            conn.execute(
                "DELETE FROM events_archive_segments WHERE thread_id=?1",
                [id],
            )?;
            conn.execute(
                "DELETE FROM events_archive_threads WHERE thread_id=?1",
                [id],
            )?;
        }
        conn.execute("DELETE FROM items WHERE thread_id=?1", [id])?;

        let mut item_first_seq: std::collections::HashMap<String, i64> =
            std::collections::HashMap::new();
        {
            let mut insert_ev =
                conn.prepare_cached("INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)")?;
            for (at, body) in &prefix.events {
                insert_ev.execute(params![at, id, body])?;
                let seq = conn.last_insert_rowid();
                if let Ok(parsed) = serde_json::from_str::<Value>(body)
                    && matches!(parsed["kind"].as_str(), Some("item" | "notification"))
                    && let Some(item_id) = parsed["item"]["id"].as_str()
                {
                    item_first_seq.entry(item_id.to_owned()).or_insert(seq);
                }
            }
        }
        let mut written = 0usize;
        {
            let mut insert_item = conn.prepare_cached(
                "INSERT OR IGNORE INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)",
            )?;
            let mut insert_fallback_ev =
                conn.prepare_cached("INSERT INTO events(thread_id,body) VALUES(?1,?2)")?;
            for (item_id, item) in &prefix.items {
                let seq = match item_first_seq.get(item_id) {
                    Some(&seq) => seq,
                    None => {
                        insert_fallback_ev.execute(params![
                            id,
                            json!({"kind": "item", "threadId": id, "item": item}).to_string()
                        ])?;
                        conn.last_insert_rowid()
                    }
                };
                written += insert_item.execute(params![id, item_id, item.to_string(), seq])?;
            }
        }
        let prefix_max_seq: i64 = conn.query_row(
            "SELECT coalesce(max(seq), 0) FROM events WHERE thread_id=?1",
            [id],
            |row| row.get(0),
        )?;

        let mut own_first_seq: std::collections::HashMap<String, i64> =
            std::collections::HashMap::new();
        let mut old_to_new: std::collections::BTreeMap<i64, i64> =
            std::collections::BTreeMap::new();
        {
            let mut insert_ev = conn.prepare_cached(
                "INSERT INTO events(at,thread_id,body,origin,origin_key) VALUES(?1,?2,?3,?4,?5)",
            )?;
            for (old_seq, at, body, origin, origin_key) in &own_events {
                insert_ev.execute(params![at, id, body, origin, origin_key])?;
                let seq = conn.last_insert_rowid();
                old_to_new.insert(*old_seq, seq);
                if let Ok(parsed) = serde_json::from_str::<Value>(body)
                    && matches!(parsed["kind"].as_str(), Some("item" | "notification"))
                    && let Some(item_id) = parsed["item"]["id"].as_str()
                {
                    own_first_seq.entry(item_id.to_owned()).or_insert(seq);
                }
            }
        }
        let remap_seq = |old_seq: i64| -> i64 {
            old_to_new
                .range(..=old_seq)
                .next_back()
                .map_or(prefix_max_seq, |(_, &new_seq)| new_seq)
        };
        // Remap `requests.startedSeq` and `requests.readSeq` transactionally
        // with the re-inserted own events so active peer requests and unread
        // completion checks preserve exact pre/post-event ordering.
        {
            let req_rows: Vec<(String, Option<i64>, Option<i64>)> = {
                let mut stmt = conn.prepare(
                    "SELECT id,
                            CASE WHEN json_type(body,'$.startedSeq')='integer'
                                 THEN json_extract(body,'$.startedSeq') END,
                            CASE WHEN json_type(body,'$.readSeq')='integer'
                                 THEN json_extract(body,'$.readSeq') END
                     FROM requests
                     WHERE thread_id=?1
                       AND (json_type(body,'$.startedSeq')='integer'
                         OR json_type(body,'$.readSeq')='integer')",
                )?;
                stmt.query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?
            };
            let mut update_start = conn.prepare_cached(
                "UPDATE requests SET body=json_set(body,'$.startedSeq',?3)
                 WHERE thread_id=?1 AND id=?2",
            )?;
            let mut update_read = conn.prepare_cached(
                "UPDATE requests SET body=json_set(body,'$.readSeq',?3)
                 WHERE thread_id=?1 AND id=?2",
            )?;
            for (req_id, old_start, old_read) in req_rows {
                if let Some(old_s) = old_start {
                    update_start.execute(params![id, &req_id, remap_seq(old_s)])?;
                }
                if let Some(old_r) = old_read {
                    update_read.execute(params![id, &req_id, remap_seq(old_r)])?;
                }
            }
        }
        {
            let mut insert_item = conn.prepare_cached(
                "INSERT OR REPLACE INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)",
            )?;
            let mut fallback_seq: i64 = conn.query_row(
                "SELECT coalesce(max(seq), 0) FROM events WHERE thread_id=?1",
                [id],
                |row| row.get(0),
            )?;
            for (item_id, body) in &own_items {
                let seq = match own_first_seq.get(item_id) {
                    Some(&seq) => seq,
                    None => {
                        fallback_seq += 1;
                        fallback_seq
                    }
                };
                // Remap `completedSeq` inside item bodies so reply-completion
                // watchers and unread notification checks stay aligned with
                // the renumbered event sequences.
                let body_out = if let Ok(mut parsed) = serde_json::from_str::<Value>(body)
                    && let Some(old_completed) = parsed["completedSeq"].as_i64()
                {
                    parsed["completedSeq"] = json!(remap_seq(old_completed));
                    parsed.to_string()
                } else {
                    body.clone()
                };
                insert_item.execute(params![id, item_id, body_out, seq])?;
            }
        }
        finalize_materialized_inheritance_conn(conn, id)?;
        return Ok(written);
    }
    finalize_materialized_inheritance_conn(conn, id)?;
    Ok(0)
}

/// Materializes `id` and every transitive descendant that inherits through `id`
/// inside the caller's active transaction, snapshotting every affected chain
/// BEFORE rewriting any sequences so descendant cutoffs are never invalidated.
pub(crate) fn materialize_thread_conn(conn: &Connection, id: &str) -> Result<usize> {
    let mut targets = vec![id.to_owned()];
    targets.extend(dependent_forks_conn(conn, [id.to_owned()])?);
    ensure_no_copying_targets_conn(conn, &targets)?;
    let mut snapshots: Vec<(String, MaterializedPrefix)> = Vec::with_capacity(targets.len());
    for tid in &targets {
        snapshots.push((tid.clone(), snapshot_materialized_prefix_conn(conn, tid)?));
    }
    let mut written = 0usize;
    for (tid, prefix) in snapshots {
        written += apply_materialized_prefix_conn(conn, &tid, prefix)?;
    }
    crate::store::sync_flag_schema_version_conn(conn)?;
    Ok(written)
}

/// Materializes every local fork holding a `fork_inheritance` row inside one
/// transaction, snapshotting every chain BEFORE rewriting any sequences so
/// multi-level chains (`A -> B -> C`) never lose inherited history regardless
/// of UUID ordering.
pub(crate) fn materialize_all_conn(conn: &Connection) -> Result<usize> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance')",
        [],
        |row| row.get(0),
    )?;
    let ids: Vec<String> = if has_table {
        let mut stmt = conn.prepare("SELECT thread_id FROM fork_inheritance ORDER BY thread_id")?;
        stmt.query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    } else {
        Vec::new()
    };
    let mut written = 0usize;
    if !ids.is_empty() {
        ensure_no_copying_targets_conn(conn, &ids)?;
        let mut snapshots: Vec<(String, MaterializedPrefix)> = Vec::with_capacity(ids.len());
        for id in &ids {
            snapshots.push((id.clone(), snapshot_materialized_prefix_conn(conn, id)?));
        }
        for (id, prefix) in snapshots {
            written += apply_materialized_prefix_conn(conn, &id, prefix)?;
        }
    }
    // Rotate the change-log generation and clear `fork_inheritance_cleared`
    // before dropping the schema fence back to version 2 so any offline legacy
    // replica holding pre-rollback cursors sees a generation mismatch and
    // performs a full `ids` reconciliation (purging removed inherited items).
    let has_cleared: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance_cleared')",
        [],
        |row| row.get(0),
    )?;
    if has_cleared {
        let any_cleared: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM fork_inheritance_cleared)",
            [],
            |row| row.get(0),
        )?;
        if any_cleared {
            crate::log::forget(conn)?;
            conn.execute("DELETE FROM fork_inheritance_cleared", [])?;
        }
    }
    crate::store::sync_flag_schema_version_conn(conn)?;
    Ok(written)
}

/// Materializes every transitive dependent fork of `parent_id` inside the
/// caller's active transaction before `parent_id` is replaced (e.g. by a
/// manifest import that reassigns `parent_id`'s item sequences).
pub(crate) fn materialize_dependents_conn(conn: &Connection, parent_id: &str) -> Result<usize> {
    let dependents = dependent_forks_conn(conn, [parent_id.to_owned()])?;
    if dependents.is_empty() {
        return Ok(0);
    }
    ensure_no_copying_targets_conn(conn, &dependents)?;
    let mut snapshots: Vec<(String, MaterializedPrefix)> = Vec::with_capacity(dependents.len());
    for dep_id in &dependents {
        snapshots.push((
            dep_id.clone(),
            snapshot_materialized_prefix_conn(conn, dep_id)?,
        ));
    }
    let mut written = 0usize;
    for (dep_id, prefix) in snapshots {
        written += apply_materialized_prefix_conn(conn, &dep_id, prefix)?;
    }
    crate::store::sync_flag_schema_version_conn(conn)?;
    Ok(written)
}

/// Collects `(item_id, seq)` pairs for all authorized inherited items of `id`
/// in ascending `seq` order without loading item bodies.
pub(crate) fn inherited_item_ids_and_seqs_conn(
    conn: &Connection,
    id: &str,
) -> Result<Vec<(String, i64)>> {
    let chain = inherited_chain_conn(conn, id)?;
    if chain.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for (ancestor_id, upper, nearer_ids) in chain {
        let nearer_json = serde_json::to_string(&nearer_ids)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, seq FROM items
             WHERE thread_id=?1 AND seq<?2
               AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                 OR json_extract(body,'$.notification')=1)
               AND NOT EXISTS(
                   SELECT 1 FROM json_each(?3) AS n
                   JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                     AND own.id=items.id
                     AND own.seq<json_extract(n.value,'$[1]')
               )
             ORDER BY seq ASC",
        )?;
        let mut cursor = stmt.query(params![&ancestor_id, upper, nearer_json])?;
        while let Some(row) = cursor.next()? {
            out.push((row.get(0)?, row.get(1)?));
        }
    }
    Ok(out)
}

/// Streams authorized inherited items for `id` with `seq > after_seq` in
/// ascending `seq` order, stopping as soon as the byte budget `limit` is
/// reached (after emitting at least one item) so paged replica fetches never
/// parse the entire inherited prefix per page.
pub(crate) fn inherited_items_page_conn(
    conn: &Connection,
    id: &str,
    after_seq: i64,
    limit: usize,
) -> Result<(Vec<Value>, usize, bool)> {
    let chain = inherited_chain_conn(conn, id)?;
    let (mut items, mut bytes, mut more) = (Vec::new(), 0usize, false);
    for (ancestor_id, upper, nearer_ids) in chain {
        if upper <= after_seq {
            continue;
        }
        let nearer_json = serde_json::to_string(&nearer_ids)?;
        let mut stmt = conn.prepare_cached(
            "SELECT json_set(
                json_remove(body,'$.request'),
                '$.seq',seq,
                '$.threadId',?4,
                '$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?1),
                '$.state',CASE WHEN json_extract(body,'$.state') IN ('running','pending')
                    THEN 'resolved' ELSE json_extract(body,'$.state') END
             ) FROM items
             WHERE thread_id=?1 AND seq>?2 AND seq<?3
               AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                 OR json_extract(body,'$.notification')=1)
               AND NOT EXISTS(
                   SELECT 1 FROM json_each(?5) AS n
                   JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                     AND own.id=items.id
                     AND own.seq<json_extract(n.value,'$[1]')
               )
             ORDER BY seq ASC",
        )?;
        let mut cursor = stmt.query(params![&ancestor_id, after_seq, upper, id, nearer_json])?;
        while let Some(row) = cursor.next()? {
            let encoded: String = row.get(0)?;
            if !items.is_empty() && bytes + encoded.len() > limit {
                more = true;
                return Ok((items, bytes, more));
            }
            bytes += encoded.len();
            items.push(serde_json::from_str::<Value>(&encoded)?);
        }
    }
    Ok((items, bytes, more))
}

/// Collects only the authorized inherited items needed for an incremental
/// `items_since` response: rows with `seq > after_seq`, explicitly listed in
/// `refresh`, or modified on an ancestor after `changed_after`. Returns an
/// empty `Vec` without reading item bodies for empty steady-state polls.
pub(crate) fn inherited_items_since_conn(
    conn: &Connection,
    id: &str,
    after_seq: i64,
    refresh: &[String],
    changed_after: i64,
) -> Result<Vec<Value>> {
    let chain = inherited_chain_conn(conn, id)?;
    if chain.is_empty() {
        return Ok(Vec::new());
    }
    let refresh_json = serde_json::to_string(refresh)?;
    let mut out = Vec::new();
    for (ancestor_id, upper, nearer_ids) in chain {
        if upper <= after_seq && refresh.is_empty() && changed_after == i64::MAX {
            continue;
        }
        let nearer_json = serde_json::to_string(&nearer_ids)?;
        let chunk = rows(
            conn,
            "WITH wanted(id) AS (
                SELECT id FROM items INDEXED BY items_thread_seq
                WHERE thread_id=?1 AND seq>?2 AND seq<?3
                UNION SELECT value FROM json_each(?4)
                UNION SELECT json_extract(key,'$[1]') FROM log INDEXED BY log_thread
                WHERE thread_id=?1 AND seq>?5 AND tbl='items'
             )
             SELECT json_set(
                json_remove(items.body,'$.request'),
                '$.seq',items.seq,
                '$.threadId',?6,
                '$.originThreadId',coalesce(json_extract(items.body,'$.originThreadId'),?1),
                '$.state',CASE WHEN json_extract(items.body,'$.state') IN ('running','pending')
                    THEN 'resolved' ELSE json_extract(items.body,'$.state') END
             ) FROM wanted
             CROSS JOIN items ON items.thread_id=?1 AND items.id=wanted.id
             WHERE items.seq<?3
               AND (json_extract(items.body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                 OR json_extract(items.body,'$.notification')=1)
               AND NOT EXISTS(
                   SELECT 1 FROM json_each(?7) AS n
                   JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                     AND own.id=items.id
                     AND own.seq<json_extract(n.value,'$[1]')
               )
             ORDER BY items.seq ASC",
            params![
                &ancestor_id,
                after_seq,
                upper,
                &refresh_json,
                changed_after,
                id,
                &nearer_json
            ],
        )?;
        out.extend(chunk);
    }
    Ok(out)
}

/// Collects all inherited pre-compaction transcript items for `id` across its
/// authorized `fork_inheritance` chain in ascending `seq` order, deduplicating
/// against `id` and every intermediate ancestor. When `include_seq` is true,
/// each item carries its source `seq` (strictly `< cutoff < fork_own_seqs`).
pub(crate) fn inherited_transcript_items_conn(
    conn: &Connection,
    id: &str,
    target_thread_id: Option<&str>,
    include_seq: bool,
) -> Result<Vec<Value>> {
    let chain = inherited_chain_conn(conn, id)?;
    if chain.is_empty() {
        return Ok(Vec::new());
    }
    let target_id = target_thread_id.unwrap_or(id);
    let mut out = Vec::new();
    for (ancestor_id, upper, nearer_ids) in chain {
        let nearer_json = serde_json::to_string(&nearer_ids)?;
        let sql = if include_seq {
            "SELECT json_set(
                json_remove(body,'$.request'),
                '$.seq',seq,
                '$.threadId',?3,
                '$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?1),
                '$.state',CASE WHEN json_extract(body,'$.state') IN ('running','pending')
                    THEN 'resolved' ELSE json_extract(body,'$.state') END
             ) FROM items
             WHERE thread_id=?1 AND seq<?2
               AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                 OR json_extract(body,'$.notification')=1)
               AND NOT EXISTS(
                   SELECT 1 FROM json_each(?4) AS n
                   JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                     AND own.id=items.id
                     AND own.seq<json_extract(n.value,'$[1]')
               )
             ORDER BY seq ASC"
        } else {
            "SELECT json_set(
                json_remove(body,'$.request'),
                '$.threadId',?3,
                '$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?1),
                '$.state',CASE WHEN json_extract(body,'$.state') IN ('running','pending')
                    THEN 'resolved' ELSE json_extract(body,'$.state') END
             ) FROM items
             WHERE thread_id=?1 AND seq<?2
               AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                 OR json_extract(body,'$.notification')=1)
               AND NOT EXISTS(
                   SELECT 1 FROM json_each(?4) AS n
                   JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                     AND own.id=items.id
                     AND own.seq<json_extract(n.value,'$[1]')
               )
             ORDER BY seq ASC"
        };
        out.extend(rows(
            conn,
            sql,
            params![&ancestor_id, upper, target_id, nearer_json],
        )?);
    }
    Ok(out)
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
    execute_for(core, None, source, at_item).await
}

/// Flushes any in-memory no-trace lock for `source` to SQLite before copying
/// or handing off `source`, failing closed if persistence still cannot commit.
pub(crate) fn ensure_no_trace_persisted(core: &Core, source: &str) -> Result<bool> {
    if !core.state.no_trace_threads.lock().contains(source) {
        return Ok(false);
    }
    if core.state.pending_no_trace_persist.lock().contains(source)
        || !core.state.store.lock().is_no_trace(source)?
    {
        let updated = core
            .state
            .store
            .lock()
            .lock_no_trace(source)
            .context("Persisting pending thread no-trace lock before copying thread")?;
        core.state.pending_no_trace_persist.lock().remove(source);
        if let Some(thread) = updated {
            let _ = crate::warps::emit_threads(core, std::slice::from_ref(&thread));
        }
    }
    Ok(true)
}

pub(crate) async fn execute_for(
    core: &Core,
    actor: Option<&crate::action::Actor>,
    source: String,
    at_item: Option<String>,
) -> Result<Thread> {
    ensure_no_trace_persisted(core, &source)?;
    let auth = match actor {
        Some(a) => WarpWriteAuth::for_actor(core, &core.state.reader.lock(), a),
        None => WarpWriteAuth::unshared_only(),
    };
    let connection = ForkConnection::of(core)?;
    let placing = connection.clone();
    let fork = tokio::task::spawn_blocking(move || -> Result<_> {
        let guard = rpcs::lock_share_mutations();
        let mut store = placing.open()?;
        let mut fork = store.prepare_fork(&source, at_item.as_deref())?;
        let id = fork.thread.id.clone();
        hide(&id);
        if let Err(error) = store.place_fork(&mut fork, (&auth, &guard)) {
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
    ensure_no_trace_persisted(core, &source)?;
    let connection = ForkConnection::of(core)?;
    tokio::task::spawn_blocking(move || -> Result<Value> {
        let mut store = connection.open()?;
        let original = store.thread(&source)?;
        let mut fork = store.prepare_fork_with_mode(&source, at_item.as_deref(), true)?;
        fork.thread.warp = None;
        fork.thread.placement = Placement::Retired;
        // No host owns the staged fork, so no peer is ever sent its rows.
        fork.thread.host.clear();
        let id = fork.thread.id.clone();
        hide(&id);
        let built = (|| {
            {
                let guard = rpcs::lock_share_mutations();
                store.place_fork(&mut fork, (&WarpWriteAuth::unshared_only(), &guard))?;
            }
            store.fill_fork(&fork)?;
            store.manifest(&id)
        })();
        let removed = crate::records::delete_thread_rows(&store.conn, &id).and_then(|()| {
            store
                .conn
                .execute("DELETE FROM thread_trace WHERE thread_id=?1", [&id])?;
            Ok(())
        });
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

#[cfg(test)]
type FillForkHook = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
static BEFORE_FILL_FORK_HOOKS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<PathBuf, FillForkHook>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) struct BeforeFillForkHookGuard(PathBuf);

#[cfg(test)]
impl Drop for BeforeFillForkHookGuard {
    fn drop(&mut self) {
        BEFORE_FILL_FORK_HOOKS.lock().remove(&self.0);
    }
}

#[cfg(test)]
pub(crate) fn set_before_fill_fork_hook(
    root: &std::path::Path,
    hook: impl Fn() + Send + Sync + 'static,
) -> BeforeFillForkHookGuard {
    BEFORE_FILL_FORK_HOOKS
        .lock()
        .insert(root.to_path_buf(), std::sync::Arc::new(hook));
    BeforeFillForkHookGuard(root.to_path_buf())
}

#[cfg(test)]
fn invoke_before_fill_fork_hook(root: &std::path::Path) {
    let hook = BEFORE_FILL_FORK_HOOKS.lock().get(root).cloned();
    if let Some(hook) = hook {
        hook();
    }
}

/// What opens a second connection to the thread database for a fork, so its
/// work never holds the daemon's own connection. It carries the store's
/// lock, so the work it does holds the lock until it ends, even after
/// whatever started it is gone.
#[derive(Clone)]
struct ForkConnection {
    path: PathBuf,
    root: PathBuf,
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
            root: store.root.clone(),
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
            root: self.root,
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
            background_replies: crate::config::BackgroundReplies::default(),
            replicas: self.replicas,
            shared_pin_epochs: self.shared_pin_epochs,
            boot_tail_key: std::sync::Arc::new(crate::sync::BootTailKey::random()),
            store_id,
            live_running: crate::store::LiveRunningItems::default(),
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
    thread.waiting_for = None;
    thread.persistent = None;
    thread.retire_on_idle = false;
    // The copy answers to no caller, acts for no one and holds no grant.
    thread.parent = None;
    thread.delegation = None;
    thread.request_id = None;
    thread.peer_only = false;
    thread.background_turn = false;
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
