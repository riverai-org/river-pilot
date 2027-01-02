//! A daemon's copy of the threads another daemon owns. The owner is the
//! only writer of a thread; every other daemon applies the owner's events
//! to its replica rows and otherwise never touches them. The app reads
//! replicas through the hub as it reads the hub's own threads, so a peer
//! going offline leaves its threads on screen, read from here.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use crate::{
    app::Core,
    model::Thread,
    store::{Store, rows},
    warps::Warp,
};

/// What the replica of one thread still needs from its owner after a
/// link comes back: the seq of its newest item, and the ids of items the
/// owner may have changed in place since.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatchUp {
    pub after_seq: i64,
    #[serde(default)]
    pub refresh: Vec<String>,
    /// The owner's log cursor this replica's items were last caught up at.
    #[serde(default)]
    pub gone_after: Option<(String, i64)>,
    /// The items held that no catch-up wrote, for the owner to say which
    /// it no longer has.
    #[serde(default)]
    pub confirm: Vec<String>,
}

impl CatchUp {
    /// Every item from the start: the rows held here came from somewhere
    /// other than the owner's stream, so none of them is a cursor.
    pub fn full(&self) -> bool {
        self.after_seq == 0
    }
}

/// The bytes of items one page of a whole fetch asks for: half of what a
/// link keeps in flight (`link::serve::WINDOW_MAX`), and over twice the
/// largest of a busy host's newest 200,000 items (220 KB; median 1.4 KB).
const ITEMS_PAGE: usize = 512 * 1024;

/// How long a fetch of a whole thread may take. Past it the fetch fails
/// and keeps the pages it staged; the next continues from them.
const FETCH_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

/// How long one chunk of a whole fetch's final write holds the store.
const SWAP_SLICE: std::time::Duration = std::time::Duration::from_millis(50);

/// How long whole fetches hold `peer.syncing` before they let a waiting log
/// pass go first: the fetches queued ahead of a pass share one slice
/// (`Peer::fetch_slice`), so a pass waits at most this and a page per fetch,
/// and fetches move for at least this between passes however busy the owner is.
pub(crate) const FETCH_SLICE: std::time::Duration = std::time::Duration::from_secs(2);

/// A thread's fields that belong to the hub showing it, not to its owner:
/// the sidebar order and the unsent draft and scroll place.
// COMPAT(hub-local fields): removed with the peer tail.
const HUB_LOCAL: [&str; 5] = ["position", "draft", "scroll", "scrollAnchor", "hubRev"];

/// `replica_unconfirmed` names the threads of other hosts whose row here
/// was written by something other than a snapshot of its owner: an event,
/// which can arrive after a newer one, or this hub itself. A catch-up asks
/// the owner for those rows again (`Request::SnapshotSince`), and the
/// snapshot that lists a thread removes it. Triggers add to it, so no
/// writer of `threads` can leave a row out; a write that changes only the
/// hub's own `HUB_LOCAL` fields adds nothing.
// Not `INSERT OR IGNORE`: the statement that fires a trigger decides how a conflict inside it ends.
pub(crate) fn unconfirmed_schema() -> String {
    let own = HUB_LOCAL.map(|field| format!("'$.{field}'")).join(",");
    format!(
        "CREATE TABLE IF NOT EXISTS replica_unconfirmed(thread_id TEXT PRIMARY KEY);
        CREATE TRIGGER IF NOT EXISTS replica_unconfirmed_insert AFTER INSERT ON threads
            WHEN iif(json_valid(NEW.body),json_extract(NEW.body,'$.host'),NULL) IS NOT (SELECT host FROM log_self) BEGIN
                INSERT INTO replica_unconfirmed(thread_id) SELECT NEW.id
                    WHERE NOT EXISTS (SELECT 1 FROM replica_unconfirmed WHERE thread_id=NEW.id); END;
        CREATE TRIGGER IF NOT EXISTS replica_unconfirmed_update AFTER UPDATE ON threads
            WHEN CASE WHEN json_valid(NEW.body) AND json_valid(OLD.body)
                THEN json_extract(NEW.body,'$.host') IS NOT (SELECT host FROM log_self)
                    AND json_remove(NEW.body,{own}) IS NOT json_remove(OLD.body,{own})
                ELSE 1 END BEGIN
                INSERT INTO replica_unconfirmed(thread_id) SELECT NEW.id
                    WHERE NOT EXISTS (SELECT 1 FROM replica_unconfirmed WHERE thread_id=NEW.id); END;
        CREATE TRIGGER IF NOT EXISTS replica_unconfirmed_delete AFTER DELETE ON threads BEGIN
            DELETE FROM replica_unconfirmed WHERE thread_id=OLD.id; END;"
    )
}

/// `replica_gone_unconfirmed` names the items of a replica with a deletion
/// cursor (`replica_gone`) that something other than a catch-up inserted:
/// an event, which can arrive after the catch-up that deleted the item. The
/// next catch-up asks the owner whether each still exists (`confirm`). A
/// trigger adds to it, so no writer of `items` can leave one out.
// Not `INSERT OR IGNORE`: the statement that fires a trigger decides how a conflict inside it ends.
pub(crate) const GONE_UNCONFIRMED_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS replica_gone_unconfirmed(thread_id TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(thread_id,id));
    CREATE TRIGGER IF NOT EXISTS replica_gone_unconfirmed_insert AFTER INSERT ON items
        WHEN EXISTS (SELECT 1 FROM replica_gone WHERE thread_id=NEW.thread_id) BEGIN
            INSERT INTO replica_gone_unconfirmed(thread_id,id) SELECT NEW.thread_id, NEW.id
                WHERE NOT EXISTS (SELECT 1 FROM replica_gone_unconfirmed WHERE thread_id=NEW.thread_id AND id=NEW.id); END;";

/// The rows a catch-up asks its owner for again whatever their seq
/// (`Store::replica_catch_up`): unfinished ones, and asks not yet resolved.
macro_rules! unfinished {
    () => {
        "json_extract(body,'$.state') IN ('running','pending') OR (json_extract(body,'$.kind') IN ('system','question','approval') AND json_extract(body,'$.state')!='resolved')"
    };
}

/// Indexes exactly the rows `unfinished!` names, so a catch-up reads those
/// rows and not the thread's whole history: a snapshot computes one for
/// every replica while it holds the store lock.
pub(crate) const REFRESH_SCHEMA: &str = concat!(
    "CREATE INDEX IF NOT EXISTS items_replica_refresh ON items(thread_id,seq) WHERE ",
    unfinished!(),
    ";"
);

/// The ids `Store::replica_catch_up` refreshes, in seq order: the rows
/// `unfinished!` names, through `items_replica_refresh`, and the newest
/// assistant item when it is not yet marked as the reply, found by reading
/// the thread back from its newest row. Both halves name their index: SQLite
/// 3.54 otherwise looks up the newest assistant row's seq through the
/// primary key, reading every row of the thread.
pub(crate) const REFRESH_IDS: &str = concat!(
    "SELECT json_quote(id) FROM (
        SELECT id,seq FROM items INDEXED BY items_replica_refresh WHERE thread_id=?1 AND (",
    unfinished!(),
    ")
        UNION
        SELECT id,seq FROM items INDEXED BY items_thread_seq WHERE thread_id=?1 AND json_extract(body,'$.kind')='assistant' AND json_extract(body,'$.reply') IS NULL
            AND seq=(SELECT seq FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='assistant' ORDER BY seq DESC LIMIT 1)
    ) ORDER BY seq"
);

/// A whole fetch of a replica arrives in pages, staged in `replica_pages`;
/// the replica's `items` change when it ends, a chunk at a time, and the
/// replica is complete only after the last (`Store::replica_swap_chunk`).
/// `replica_fetch` holds the fetch's `token`, the owner's log cursor its
/// first page was read at, the item seq its pages reach, and `whole`: 1
/// once its last page is staged, 2 once its swap claims it, when no other
/// fetch resumes or stages it any more. Every write names the token, so a fetch that
/// another replaced writes nothing. Triggers drop both tables' rows when
/// the replica becomes complete or its thread's row goes, whatever does
/// either, so no fetch continues from an earlier life of the replica.
pub(crate) const FETCH_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS replica_fetch(thread_id TEXT PRIMARY KEY, token TEXT NOT NULL, generation TEXT NOT NULL,
        seq INTEGER NOT NULL, after_seq INTEGER NOT NULL, whole INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS replica_pages(thread_id TEXT NOT NULL, id TEXT NOT NULL, seq INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(thread_id,id));
    CREATE TRIGGER IF NOT EXISTS replica_fetch_complete AFTER INSERT ON replica_complete BEGIN
        DELETE FROM replica_fetch WHERE thread_id=NEW.thread_id;
        DELETE FROM replica_pages WHERE thread_id=NEW.thread_id; END;
    CREATE TRIGGER IF NOT EXISTS replica_fetch_thread AFTER DELETE ON threads BEGIN
        DELETE FROM replica_fetch WHERE thread_id=OLD.id;
        DELETE FROM replica_pages WHERE thread_id=OLD.id; END;
    CREATE TABLE IF NOT EXISTS replica_deferred(thread_id TEXT PRIMARY KEY, catch_up TEXT NOT NULL);
    CREATE TRIGGER IF NOT EXISTS replica_deferred_complete AFTER INSERT ON replica_complete BEGIN
        DELETE FROM replica_deferred WHERE thread_id=NEW.thread_id; END;
    CREATE TRIGGER IF NOT EXISTS replica_deferred_thread AFTER DELETE ON threads BEGIN
        DELETE FROM replica_deferred WHERE thread_id=OLD.id; END;";

/// A fetch's token, the owner's log cursor its first page was read at, and
/// the item seq its staged pages reach.
pub type Staging = (String, (String, i64), i64);

/// Writes `items` over the rows staged for `thread_id`, skipping any item
/// whose nested `threadId` names a different thread.
fn stage(conn: &rusqlite::Connection, thread_id: &str, items: &[Value]) -> Result<()> {
    for item in items {
        if !nested_thread_id_valid(item, thread_id) {
            debug!(
                %thread_id,
                nested_is_string = item["threadId"].is_string(),
                "skipping a staged replica item that names another thread"
            );
            continue;
        }
        let id = item["id"].as_str().context("replica item missing id")?;
        let seq = item["seq"].as_i64().context("replica item missing seq")?;
        conn.execute(
            "INSERT INTO replica_pages VALUES(?1,?2,?3,?4) ON CONFLICT(thread_id,id) DO UPDATE SET seq=excluded.seq, body=excluded.body",
            params![thread_id, id, seq, item.to_string()],
        )?;
    }
    Ok(())
}

/// Fails unless the swap of the fetch `token` of `thread_id` still owns its
/// staging.
fn swap_owned(conn: &rusqlite::Connection, thread_id: &str, token: &str) -> Result<()> {
    let owned: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM replica_fetch WHERE thread_id=?1 AND token=?2 AND whole=2)",
        params![thread_id, token],
        |row| row.get(0),
    )?;
    if !owned {
        bail!("another fetch of {thread_id} replaced this one");
    }
    Ok(())
}

/// A whole fetch's staged rows becoming its replica's items, a chunk at a
/// time (`Store::replica_swap_chunk`).
pub struct Swap {
    thread_id: String,
    token: String,
    generation: String,
    through: i64,
    up_to: i64,
    step: SwapStep,
    /// How many rows were staged.
    pub staged: usize,
    /// The staged bodies that replaced another body held.
    pub replaced: Vec<Value>,
    /// The ids held up to `upTo` that the owner no longer has.
    pub discarded: Vec<Value>,
}

enum SwapStep {
    /// Writing the staged rows after this id.
    Write(String),
    /// Dropping the held rows not staged, after this id.
    Discard(String),
    /// Ending the fetch and setting the deletion cursor.
    Cursor,
    /// Dropping the staged rows.
    Pages,
}

/// `sent` with its `HUB_LOCAL` fields as `stored`, this hub's row, has them.
fn shown_here(stored: &Thread, sent: &Value) -> Result<Value> {
    let stored = serde_json::to_value(stored)?;
    let mut shown = sent.clone();
    for field in HUB_LOCAL {
        match stored.get(field) {
            Some(value) => shown[field] = value.clone(),
            None => {
                if let Some(fields) = shown.as_object_mut() {
                    fields.remove(field);
                }
            }
        }
    }
    Ok(shown)
}

/// Shows every thread in a peer's reply, at any depth, with the
/// `HUB_LOCAL` fields of its row here. A reply never adds a row: a thread
/// with none, such as one whose deletion arrived first, is left as sent.
/// `from` is the peer that answered: a shared daemon's reply, and a thread
/// of a shared daemon in any reply, links only to that daemon's threads and
/// warps.
pub fn receive_reply(core: &Core, from: Option<&str>, reply: &mut Value) -> Result<()> {
    // The daemon that answered decides, whatever host a thread in its answer
    // names: a shared daemon's answer links only to its own threads and warps.
    let from_shared = from.filter(|from| crate::peers::is_shared_host(core, from));
    receive_reply_from(core, from_shared, reply)
}

fn receive_reply_from(core: &Core, from_shared: Option<&str>, reply: &mut Value) -> Result<()> {
    match reply {
        Value::Object(fields) => {
            let thread = fields
                .contains_key("host")
                .then(|| serde_json::from_value::<Thread>(Value::Object(fields.clone())).ok());
            if let Some(Some(thread)) = thread {
                let owner = from_shared.map(str::to_owned).or_else(|| {
                    crate::peers::is_shared_host(core, &thread.host).then(|| thread.host.clone())
                });
                let store = core.state.store.lock();
                if let Some(owner) = owner {
                    sanitize_shared_thread_links(&store, &owner, None, reply)?;
                }
                if let Some(local) = store.find_thread(&thread.id)? {
                    *reply = shown_here(&local, reply)?;
                }
                return store.drop_dissolved_warp(reply);
            }
            for value in fields.values_mut() {
                receive_reply_from(core, from_shared, value)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                receive_reply_from(core, from_shared, value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn nested_thread_id_valid(entry: &Value, expected: &str) -> bool {
    match entry.get("threadId") {
        None | Some(Value::Null) => true,
        Some(Value::String(id)) => id == expected,
        _ => false,
    }
}

fn owned_by_peer(
    store: &Store,
    peer: &str,
    snapshot_ids: Option<&HashSet<String>>,
    id: &str,
) -> Result<bool> {
    if let Some(existing) = store.find_thread(id)? {
        return Ok(existing.host == peer);
    }
    Ok(snapshot_ids.is_some_and(|ids| ids.contains(id)))
}

fn warp_allowed_for_shared_peer(store: &Store, peer: &str, warp_id: &str) -> Result<bool> {
    if store.is_shared_dissolved_warp(warp_id)? {
        return Ok(false);
    }
    if let Some(owner) = store.shared_warp_owner(warp_id)? {
        return Ok(owner == peer);
    }
    if store.warp(warp_id).is_ok() {
        return Ok(false);
    }
    Ok(!store.warp_dissolved(warp_id)?)
}

/// Clears `parent`, `delegation`, `reports_to`, and non-peer `warp` references
/// on a shared-host thread when they reference any thread or warp not owned by
/// `peer`, preventing a shared host from injecting unresolved-work, delegation,
/// or warp dependencies onto personal threads.
fn sanitize_shared_thread(
    store: &Store,
    peer: &str,
    snapshot_ids: Option<&HashSet<String>>,
    thread: &mut Thread,
) -> Result<()> {
    if let Some(parent) = thread.parent.as_deref()
        && !owned_by_peer(store, peer, snapshot_ids, parent)?
    {
        warn!(
            thread = %thread.id,
            %parent,
            %peer,
            "clearing foreign parent reference on shared-host thread"
        );
        thread.parent = None;
        thread.delegation = None;
    }
    if let Some(reports_to) = thread.reports_to.as_deref()
        && !owned_by_peer(store, peer, snapshot_ids, reports_to)?
    {
        warn!(
            thread = %thread.id,
            %reports_to,
            %peer,
            "clearing foreign reportsTo reference on shared-host thread"
        );
        thread.reports_to = None;
    }
    if let Some(warp_id) = thread.warp.as_deref()
        && !warp_allowed_for_shared_peer(store, peer, warp_id)?
    {
        warn!(
            thread = %thread.id,
            warp = %warp_id,
            %peer,
            "clearing non-peer warp reference on shared-host thread"
        );
        thread.warp = None;
    }
    Ok(())
}

pub(crate) fn sanitize_shared_thread_links(
    store: &Store,
    peer: &str,
    snapshot_ids: Option<&HashSet<String>>,
    thread_json: &mut Value,
) -> Result<()> {
    let Some(obj) = thread_json.as_object_mut() else {
        return Ok(());
    };
    if let Some(parent) = obj.get("parent").and_then(Value::as_str)
        && !owned_by_peer(store, peer, snapshot_ids, parent)?
    {
        warn!(%parent, %peer, "clearing foreign parent reference on shared-host thread event");
        obj.insert("parent".into(), Value::Null);
        obj.insert("delegation".into(), Value::Null);
    }
    if let Some(reports_to) = obj.get("reportsTo").and_then(Value::as_str)
        && !owned_by_peer(store, peer, snapshot_ids, reports_to)?
    {
        warn!(%reports_to, %peer, "clearing foreign reportsTo reference on shared-host thread event");
        obj.insert("reportsTo".into(), Value::Null);
    }
    if let Some(warp_id) = obj.get("warp").and_then(Value::as_str)
        && !warp_allowed_for_shared_peer(store, peer, warp_id)?
    {
        warn!(warp = %warp_id, %peer, "clearing non-peer warp reference on shared-host thread event");
        obj.insert("warp".into(), Value::Null);
    }
    Ok(())
}

impl Store {
    /// Takes a thread a peer sent out of a warp dissolved here: an owner
    /// that has not heard of the dissolution still names it.
    fn drop_dissolved_warp(&self, thread: &mut Value) -> Result<()> {
        if let Some(warp) = thread["warp"].as_str() {
            let dissolved = if self.is_shared_warp(warp)? {
                self.is_shared_dissolved_warp(warp)?
            } else {
                self.warp_dissolved(warp)?
            };
            if dissolved {
                thread["warp"] = Value::Null;
            }
        }
        Ok(())
    }

    /// Whether this daemon runs `thread`'s agent loop.
    pub fn owns(&self, thread: &Thread) -> bool {
        thread.host == self.host
    }

    /// Rebuilds `replicas`, which host owns each replica thread, from the
    /// rows: on open, and after a rolled-back write left it out of step.
    pub(crate) fn reload_replica_owners(&self) -> Result<()> {
        let owners = self
            .threads()?
            .into_iter()
            .filter(|thread| thread.host != self.host)
            .map(|thread| (thread.id, thread.host))
            .collect();
        *self.replicas.lock() = owners;
        Ok(())
    }

    /// Every replica row for `host`, read through the `threads_host` index
    /// rather than loading every host's threads.
    pub fn replicas_of(&self, host: &str) -> Result<Vec<Thread>> {
        self.conn
            .prepare_cached(
                "SELECT body FROM threads WHERE json_extract(body,'$.host')=?1
                    ORDER BY json_extract(body,'$.position'), id",
            )?
            .query_map([host], |row| row.get::<_, String>(0))?
            .map(|body| Ok(serde_json::from_str(&body?)?))
            .collect()
    }

    /// Writes a peer's thread as this daemon last heard it; see
    /// `replica_receive`.
    pub fn replica_put_thread(&mut self, thread: &Thread) -> Result<()> {
        self.replica_receive(&serde_json::to_value(thread)?, true)
            .map(drop)
    }

    fn replica_put_thread_in_snapshot(
        &mut self,
        thread: &Thread,
        snapshot_ids: Option<&HashSet<String>>,
    ) -> Result<()> {
        self.replica_receive_inner(
            &serde_json::to_value(thread)?,
            true,
            snapshot_ids,
            true,
            false,
        )
        .map(drop)
    }

    /// The one way a thread a peer sent enters this hub, from an event, a
    /// snapshot, or a reply. The hub keeps its own `HUB_LOCAL` fields: an
    /// existing replica keeps them, and a new one goes last in the sidebar.
    /// With `overwrite` false an existing replica is left as it is. Returns
    /// `sent` with those fields as this hub stores them, which is what the
    /// window may be shown. Refuses a thread this daemon owns, which only
    /// its own agent loop writes. A fork whose history copy completed is no
    /// longer complete here: what was read of it mid-copy is read again.
    pub fn replica_receive(&mut self, sent: &Value, overwrite: bool) -> Result<Value> {
        let (shown, _) = self.replica_receive_inner(sent, overwrite, None, false, false)?;
        Ok(shown)
    }

    /// Applies a live or held thread event. When `has_emit_seq` is true (an
    /// event emitted by a daemon stamping `emitSeq` on its envelope), returns
    /// `None` if the stored replica on the same owner already holds a strictly
    /// newer revision (`local.rev > thread.rev`) so stale/replayed events
    /// neither regress SQLite nor re-emit to windows.
    fn replica_receive_event(&mut self, sent: &Value, has_emit_seq: bool) -> Result<Option<Value>> {
        let (shown, applied) = self.replica_receive_inner(sent, true, None, false, has_emit_seq)?;
        Ok(applied.then_some(shown))
    }

    fn replica_receive_inner(
        &mut self,
        sent: &Value,
        overwrite: bool,
        snapshot_ids: Option<&HashSet<String>>,
        from_snapshot: bool,
        has_emit_seq: bool,
    ) -> Result<(Value, bool)> {
        let mut sent = sent.clone();
        self.drop_dissolved_warp(&mut sent)?;
        let mut thread: Thread =
            serde_json::from_value(sent.clone()).context("decoding a thread a peer sent")?;
        if self.owns(&thread) {
            bail!(
                "thread {} is owned here; a peer cannot replace it",
                thread.id
            );
        }
        if thread.host.is_empty() {
            bail!("thread {} names no owning host", thread.id);
        }
        let shared = self.remembered_shared(&thread.host).unwrap_or(false);
        let local = self.find_thread(&thread.id)?;
        if let Some(local) = &local
            && self.owns(local)
        {
            bail!(
                "thread {} is owned here; {} holds a copy from an old move and cannot replace it",
                thread.id,
                thread.host
            );
        }
        if let Some(local) = &local
            && local.host != thread.host
            && shared
        {
            bail!(
                "thread {} is owned by {}; shared host {} cannot replace it",
                thread.id,
                local.host,
                thread.host
            );
        }
        if shared {
            let host = thread.host.clone();
            sanitize_shared_thread_links(self, &host, snapshot_ids, &mut sent)?;
            sanitize_shared_thread(self, &host, snapshot_ids, &mut thread)?;
        }
        let sent = &sent;
        if let Some(local) = &local
            && local.deleted
            && !thread.deleted
        {
            return Ok((shown_here(local, &serde_json::to_value(local)?)?, false));
        }
        if !from_snapshot
            && overwrite
            && has_emit_seq
            && let Some(local) = &local
            && !thread.deleted
            && local.host == thread.host
            && local.rev > thread.rev
        {
            debug!(
                thread = %thread.id,
                local_rev = local.rev,
                incoming_rev = thread.rev,
                "ignoring stale replica thread update with older revision"
            );
            return Ok((shown_here(local, &serde_json::to_value(local)?)?, false));
        }
        let stored = match local {
            Some(local) if !overwrite => local,
            Some(local) => {
                if crate::fork::copying(&local) && !crate::fork::copying(&thread) {
                    debug!(thread = %thread.id, "a fork's history copied; its transcript is read again");
                    self.replica_clear_complete(&thread.id)?;
                }
                let was_flagged = !local.flags.is_empty();
                let flags_changed =
                    local.flags != thread.flags || (!local.deleted && thread.deleted);
                if local.no_trace || local.privacy_locked || self.is_no_trace(&thread.id)? {
                    thread.no_trace = true;
                }
                if !thread.deleted {
                    thread.draft = local.draft;
                    thread.scroll_anchor = local.scroll_anchor;
                }
                thread.scroll = local.scroll;
                thread.position = local.position;
                thread.hub_rev = local.hub_rev;
                self.replica_write(&thread, was_flagged, flags_changed)?;
                thread
            }
            None => {
                thread.position = self.next_position()?;
                thread.hub_rev = 0;
                let flags_changed = !thread.flags.is_empty() || thread.deleted;
                self.replica_write(&thread, false, flags_changed)?;
                thread
            }
        };
        Ok((shown_here(&stored, sent)?, true))
    }

    fn replica_write(
        &mut self,
        thread: &Thread,
        was_flagged: bool,
        flags_changed: bool,
    ) -> Result<()> {
        let now_flagged = !thread.flags.is_empty();
        let blocked_for_sharing =
            crate::artifact_shares::is_thread_blocked_for_sharing_on_host(&self.host, thread);
        let incoming_locked = thread.no_trace || thread.privacy_locked;
        let write_fn = |store: &mut Self| -> Result<usize> {
            crate::store::atomically_conn(&store.conn, "replica_write", |conn| {
                let locked =
                    incoming_locked || crate::store::is_thread_trace_locked_conn(conn, &thread.id)?;
                let mut persisted = thread.clone();
                if locked {
                    persisted.no_trace = true;
                }
                let body = serde_json::to_string(&persisted)?;
                conn.execute(
                    "INSERT INTO threads VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
                    params![persisted.id, body],
                )?;
                if locked {
                    crate::store::lock_thread_trace_conn(conn, &persisted.id)?;
                }
                if flags_changed {
                    crate::delegation::relog_owned_requests_for_flag_change(
                        conn,
                        &persisted.id,
                        &store.host,
                    )?;
                }
                let marked = if blocked_for_sharing {
                    crate::artifact_shares::mark_thread_shares_pending_revoke_conn(
                        conn,
                        &persisted.id,
                    )?
                } else {
                    0
                };
                crate::store::sync_flag_schema_version_for_change(conn, was_flagged, now_flagged)?;
                if marked > 0 {
                    crate::store::sync_flag_schema_version_conn(conn)?;
                }
                Ok(marked)
            })
        };
        let needs_durable_lock = incoming_locked && !self.is_no_trace(&thread.id)?;
        let revoked_shares = if self.conn.is_autocommit()
            && (needs_durable_lock
                || (blocked_for_sharing
                    && crate::artifact_shares::thread_has_active_or_in_flight_shares_conn(
                        &self.conn, &thread.id,
                    )?)) {
            self.with_durable_commit(write_fn)?
        } else {
            write_fn(self)?
        };
        crate::store::record_flagged_thread(&self.host, &thread.id, &thread.flags);
        if revoked_shares > 0 {
            self.queue_share_revoke_notify(&thread.id);
        }
        self.replicas
            .lock()
            .insert(thread.id.clone(), thread.host.clone());
        Ok(())
    }

    /// Writes items of a replica thread with the seq the owner gave them,
    /// so `items_since` and the transcript pages read the same order the
    /// owner shows. `replace` is a fetch from the start: rows up to the
    /// newest seq it carries are its to replace; a row past that arrived
    /// live after the owner answered and stays.
    pub fn replica_put_items(
        &mut self,
        thread_id: &str,
        items: &[Value],
        replace: bool,
    ) -> Result<()> {
        self.replica_put_items_counted(thread_id, items, replace)
            .map(drop)
    }

    /// Writes items of a replica thread, returning how many items were written.
    /// When `replace` is false (live/held/incremental merges), enforces item
    /// monotonicity: a finished (`complete`/`resolved`) row is never downgraded
    /// back to `running`/`pending`, and a strictly older `rev` never overwrites
    /// a newer `rev`.
    fn replica_put_items_counted(
        &mut self,
        thread_id: &str,
        items: &[Value],
        replace: bool,
    ) -> Result<usize> {
        let thread = self.thread(thread_id)?;
        if self.owns(&thread) {
            bail!("thread {thread_id} is owned here; a peer cannot write its items");
        }
        if thread.deleted {
            return Ok(0);
        }
        let shared_owner = self.remembered_shared(&thread.host)?;
        crate::store::atomically_conn(&self.conn, "replica_put_items", |tx| {
            if replace
                && let Some(newest) = items.iter().filter_map(|item| item["seq"].as_i64()).max()
            {
                tx.execute(
                    "DELETE FROM items WHERE thread_id=?1 AND seq<=?2",
                    params![thread_id, newest],
                )?;
            }
            let mut written = 0usize;
            for item in items {
                if shared_owner && !nested_thread_id_valid(item, thread_id) {
                    debug!(
                        %thread_id,
                        nested_is_string = item["threadId"].is_string(),
                        "skipping a shared host's replica item that names another thread"
                    );
                    continue;
                }
                let id = item["id"].as_str().context("replica item missing id")?;
                let seq = item["seq"].as_i64().context("replica item missing seq")?;
                let mut body_to_write = None;
                if !replace
                    && let Some((existing_state, existing_rev, existing_reply)) = tx
                        .prepare_cached(
                            "SELECT json_extract(body,'$.state'),
                                    json_extract(body,'$.rev'),
                                    coalesce(json_extract(body,'$.reply'),0)
                             FROM items WHERE thread_id=?1 AND id=?2",
                        )?
                        .query_row(params![thread_id, id], |row| {
                            Ok((
                                row.get::<_, Option<String>>(0)?,
                                row.get::<_, Option<i64>>(1)?,
                                row.get::<_, bool>(2)?,
                            ))
                        })
                        .optional()?
                {
                    let incoming_state = item["state"].as_str().unwrap_or_default();
                    let existing_finished =
                        matches!(existing_state.as_deref(), Some("complete" | "resolved"));
                    let incoming_finished = matches!(incoming_state, "complete" | "resolved");
                    if (existing_finished && !incoming_finished)
                        || (existing_state.as_deref() == Some("resolved")
                            && incoming_state != "resolved")
                    {
                        debug!(
                            %thread_id,
                            item = %id,
                            existing_state = existing_state.as_deref().unwrap_or(""),
                            incoming_state,
                            "ignoring stale replica item downgrading finished/resolved state"
                        );
                        continue;
                    }
                    let existing_rev = existing_rev.and_then(|r| u64::try_from(r).ok());
                    let incoming_rev = item["rev"].as_u64();
                    if let (Some(held_rev), Some(new_rev)) = (existing_rev, incoming_rev)
                        && new_rev < held_rev
                        && !(incoming_finished && !existing_finished)
                    {
                        debug!(
                            %thread_id,
                            item = %id,
                            held_rev,
                            new_rev,
                            "ignoring stale replica item with older revision"
                        );
                        continue;
                    }
                    if existing_finished
                        && incoming_finished
                        && existing_reply
                        && item["reply"] != true
                        && (existing_rev.is_none() || incoming_rev == existing_rev)
                    {
                        let mut preserved = item.clone();
                        preserved["reply"] = json!(true);
                        preserved["display"] = json!("reply");
                        body_to_write = Some(preserved.to_string());
                    }
                }
                let body = body_to_write.unwrap_or_else(|| item.to_string());
                tx.prepare_cached(
                    "INSERT INTO items VALUES(?1,?2,?3,?4) ON CONFLICT(thread_id,id) DO UPDATE SET body=excluded.body, seq=excluded.seq",
                )?
                .execute(params![thread_id, id, body, seq])?;
                written += 1;
            }
            Ok(written)
        })
    }

    /// The whole fetch of this replica that is under way and no swap claims.
    pub fn replica_fetch(&self, thread_id: &str) -> Result<Option<Staging>> {
        let fetch = self.conn.query_row(
            "SELECT token, generation, seq, after_seq FROM replica_fetch WHERE thread_id=?1 AND whole<2",
            [thread_id],
            |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?), row.get(3)?)),
        );
        Ok(fetch.optional()?)
    }

    /// Drops what the fetch `token` staged, so the next starts from the first item.
    fn replica_fetch_restart(&mut self, thread_id: &str, token: &str) -> Result<()> {
        let tx = self.conn.savepoint()?;
        let own = tx.execute(
            "DELETE FROM replica_fetch WHERE thread_id=?1 AND token=?2",
            params![thread_id, token],
        )?;
        if own == 0 {
            bail!("another fetch of {thread_id} replaced this one");
        }
        tx.execute("DELETE FROM replica_pages WHERE thread_id=?1", [thread_id])?;
        Ok(tx.commit()?)
    }

    /// Stages one page of the fetch `token`, which reaches item seq
    /// `reached` and is the last when `whole`. `begins` is the owner's log
    /// cursor a first page was read at: a fetch that begins drops whatever
    /// an earlier one staged. A fetch another replaced stages nothing.
    pub(crate) fn replica_stage(
        &mut self,
        (thread_id, token): (&str, &str),
        items: &[Value],
        begins: Option<&(String, i64)>,
        (reached, whole): (i64, bool),
    ) -> Result<()> {
        let tx = self.conn.savepoint()?;
        if let Some((generation, seq)) = begins {
            tx.execute("DELETE FROM replica_pages WHERE thread_id=?1", [thread_id])?;
            tx.execute(
                "INSERT OR REPLACE INTO replica_fetch VALUES(?1,?2,?3,?4,0,0)",
                params![thread_id, token, generation, seq],
            )?;
        }
        let own = tx.execute(
            "UPDATE replica_fetch SET after_seq=?3, whole=?4 WHERE thread_id=?1 AND token=?2 AND whole<2",
            params![thread_id, token, reached, whole],
        )?;
        if own == 0 {
            bail!("another fetch of {thread_id} replaced this one");
        }
        stage(&tx, thread_id, items)?;
        Ok(tx.commit()?)
    }

    /// The staged items the owner may still change without a log entry.
    fn replica_staged_running(&self, thread_id: &str) -> Result<Vec<String>> {
        Ok(rows(
            &self.conn,
            "SELECT json_quote(id) FROM replica_pages WHERE thread_id=?1 AND json_extract(body,'$.state') IN ('running','pending')",
            [thread_id],
        )?
        .into_iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect())
    }

    /// Begins ending the fetch `token`. `answer` is what changed since its
    /// first page was read: it brings the staged pages to one point of the
    /// owner. `replica_swap_chunk` then makes the staged rows the replica's
    /// items up to the owner's `upTo` (a row past it arrived live and
    /// stays), and `goneThrough` its deletion cursor. `None` when the thread
    /// was deleted. A fetch another replaced, or whose last page is not
    /// staged, replaces nothing.
    pub fn replica_swap_begin(
        &mut self,
        (thread_id, token): (&str, &str),
        answer: &Value,
    ) -> Result<Option<Swap>> {
        let thread = self.thread(thread_id)?;
        if self.owns(&thread) {
            bail!("thread {thread_id} is owned here; a peer cannot write its items");
        }
        if thread.deleted {
            return Ok(None);
        }
        let listed = |field: &str| {
            answer[field]
                .as_array()
                .with_context(|| format!("the answer that ends a fetch carries no {field}"))
        };
        let cursor = (
            answer["changeGeneration"].as_str(),
            answer["goneThrough"].as_i64(),
            answer["upTo"].as_i64(),
        );
        let (Some(generation), Some(through), Some(up_to)) = cursor else {
            bail!("the answer that ends a fetch of {thread_id} names no cursor");
        };
        let tx = self.conn.savepoint()?;
        let claimed = tx.execute(
            "UPDATE replica_fetch SET whole=2 WHERE thread_id=?1 AND token=?2 AND whole=1",
            params![thread_id, token],
        )?;
        if claimed == 0 {
            bail!("another fetch of {thread_id} replaced this one");
        }
        // Complete only once the last chunk lands, also for a complete replica fetched whole after a rebase.
        tx.execute(
            "DELETE FROM replica_complete WHERE thread_id=?1",
            [thread_id],
        )?;
        stage(&tx, thread_id, listed("items")?)?;
        tx.execute(
            "DELETE FROM replica_pages WHERE thread_id=?1 AND id IN (SELECT value FROM json_each(?2))",
            params![thread_id, json!(listed("gone")?).to_string()],
        )?;
        // No deletion cursor while the rows go in: its trigger would mark each as one an event inserted.
        tx.execute("DELETE FROM replica_gone WHERE thread_id=?1", [thread_id])?;
        tx.commit()?;
        Ok(Some(Swap {
            thread_id: thread_id.to_owned(),
            token: token.to_owned(),
            generation: generation.to_owned(),
            through,
            up_to,
            step: SwapStep::Write(String::new()),
            staged: 0,
            replaced: Vec::new(),
            discarded: Vec::new(),
        }))
    }

    /// Moves `swap` on until `until`, in one commit; whether it has ended.
    /// The replica stays incomplete until it ends: a reader between two
    /// chunks may see some rows written, never a complete replica.
    pub fn replica_swap_chunk(
        &mut self,
        swap: &mut Swap,
        until: std::time::Instant,
    ) -> Result<bool> {
        const BATCH: i64 = 256;
        const PAGES_BATCH: i64 = BATCH * 2;
        let thread_id = swap.thread_id.clone();
        enum ChunkOutcome {
            Done,
            More,
            Replaced,
        }
        let outcome = crate::store::atomically_conn(&self.conn, "replica_swap_chunk", |tx| {
            loop {
                match &mut swap.step {
                    SwapStep::Write(after) => {
                        swap_owned(tx, &thread_id, &swap.token)?;
                        let (last, count): (Option<String>, i64) = tx
                            .prepare_cached(
                                "SELECT max(id), count(*) FROM (SELECT id FROM replica_pages
                                    WHERE thread_id=?1 AND id>?2 ORDER BY id LIMIT ?3)",
                            )?
                            .query_row(params![thread_id, after.as_str(), BATCH], |row| {
                                Ok((row.get(0)?, row.get(1)?))
                            })?;
                        if let Some(last) = last {
                            let range = params![thread_id, after.as_str(), last];
                            swap.replaced.extend(
                                rows(
                                    tx,
                                    "SELECT json_array(json(s.body), json(i.body)) FROM replica_pages s
                                        JOIN items i ON i.thread_id=s.thread_id AND i.id=s.id
                                        WHERE s.thread_id=?1 AND s.id>?2 AND s.id<=?3 AND i.body<>s.body",
                                    range,
                                )?
                                .into_iter()
                                .filter_map(|mut pair| (pair[0] != pair[1]).then(|| pair[0].take())),
                            );
                            tx.prepare_cached(
                                "INSERT INTO items(thread_id,id,body,seq)
                                    SELECT thread_id,id,body,seq FROM replica_pages WHERE thread_id=?1 AND id>?2 AND id<=?3
                                    ON CONFLICT(thread_id,id) DO UPDATE SET body=excluded.body, seq=excluded.seq
                                    WHERE items.body<>excluded.body OR items.seq<>excluded.seq",
                            )?
                            .execute(range)?;
                            swap.staged += usize::try_from(count)?;
                            *after = last;
                        } else {
                            swap.step = SwapStep::Discard(String::new());
                        }
                    }
                    SwapStep::Discard(after) => {
                        swap_owned(tx, &thread_id, &swap.token)?;
                        let last: Option<String> = tx
                            .prepare_cached(
                                "SELECT max(id) FROM (SELECT id FROM items
                                    WHERE thread_id=?1 AND id>?2 ORDER BY id LIMIT ?3)",
                            )?
                            .query_row(params![thread_id, after.as_str(), BATCH], |row| {
                                row.get(0)
                            })?;
                        if let Some(last) = last {
                            let gone: Vec<String> = tx
                                .prepare_cached(
                                    "SELECT id FROM items WHERE thread_id=?1 AND id>?2 AND id<=?3 AND seq<=?4
                                        AND NOT EXISTS (SELECT 1 FROM replica_pages p WHERE p.thread_id=?1 AND p.id=items.id)
                                        ORDER BY id",
                                )?
                                .query_map(
                                    params![thread_id, after.as_str(), last.as_str(), swap.up_to],
                                    |row| row.get(0),
                                )?
                                .collect::<rusqlite::Result<_>>()?;
                            for id in gone {
                                tx.prepare_cached(
                                    "DELETE FROM items WHERE thread_id=?1 AND id=?2",
                                )?
                                .execute(params![thread_id, id])?;
                                swap.discarded.push(json!(id));
                            }
                            *after = last;
                        } else {
                            swap.step = SwapStep::Cursor;
                        }
                    }
                    SwapStep::Cursor => {
                        let own = tx.execute(
                            "DELETE FROM replica_fetch WHERE thread_id=?1 AND token=?2 AND whole=2",
                            params![thread_id, swap.token],
                        )?;
                        if own == 0 {
                            bail!("another fetch of {thread_id} replaced this one");
                        }
                        tx.execute(
                            "INSERT INTO replica_gone(thread_id,generation,seq) VALUES(?1,?2,?3)",
                            params![thread_id, swap.generation, swap.through],
                        )?;
                        tx.execute(
                            "DELETE FROM replica_gone_unconfirmed WHERE thread_id=?1 AND id NOT IN (SELECT id FROM items WHERE thread_id=?1 AND seq>?2)",
                            params![thread_id, swap.up_to],
                        )?;
                        swap.step = SwapStep::Pages;
                    }
                    SwapStep::Pages => {
                        let dropped = tx.execute(
                            "DELETE FROM replica_pages WHERE rowid IN (SELECT rowid FROM replica_pages WHERE thread_id=?1 LIMIT ?2)
                                AND NOT EXISTS (SELECT 1 FROM replica_fetch WHERE thread_id=?1)",
                            params![thread_id, PAGES_BATCH],
                        )?;
                        if dropped == 0 {
                            let newer: bool = tx.query_row(
                                "SELECT EXISTS(SELECT 1 FROM replica_fetch WHERE thread_id=?1)",
                                [&thread_id],
                                |row| row.get(0),
                            )?;
                            return Ok(if newer {
                                ChunkOutcome::Replaced
                            } else {
                                ChunkOutcome::Done
                            });
                        }
                    }
                }
                if std::time::Instant::now() >= until {
                    return Ok(ChunkOutcome::More);
                }
            }
        })?;
        match outcome {
            ChunkOutcome::Done => Ok(true),
            ChunkOutcome::More => Ok(false),
            ChunkOutcome::Replaced => {
                bail!("another fetch of {thread_id} began as this one ended")
            }
        }
    }

    /// The bodies this replica holds for `ids`, or for every item of the
    /// thread when `ids` is `None`.
    pub fn replica_item_bodies(
        &self,
        thread_id: &str,
        ids: Option<&[String]>,
    ) -> Result<std::collections::HashMap<String, Value>> {
        let rows = match ids {
            Some([]) => return Ok(std::collections::HashMap::new()),
            Some(ids) => rows(
                &self.conn,
                "SELECT json_object('id',id,'body',json(body)) FROM items WHERE thread_id=?1 AND id IN (SELECT value FROM json_each(?2))",
                params![thread_id, json!(ids).to_string()],
            )?,
            None => rows(
                &self.conn,
                "SELECT json_object('id',id,'body',json(body)) FROM items WHERE thread_id=?1",
                [thread_id],
            )?,
        };
        Ok(rows
            .into_iter()
            .filter_map(|mut row| {
                let id = row["id"].as_str()?.to_owned();
                Some((id, row["body"].take()))
            })
            .collect())
    }

    /// Drops the rows the owner no longer has, up to `newest`: a retry
    /// while this end was away discarded them, and `items_since` names
    /// what remains. A row past `newest` arrived live after the owner
    /// answered and stays.
    pub fn replica_retain_items(
        &mut self,
        thread_id: &str,
        ids: &[&str],
        newest: i64,
    ) -> Result<Vec<String>> {
        let thread = self.thread(thread_id)?;
        if self.owns(&thread) {
            bail!("thread {thread_id} is owned here; a peer cannot delete its items");
        }
        let kept = serde_json::to_string(ids)?;
        let mut stmt = self.conn.prepare_cached(
            "DELETE FROM items WHERE thread_id=?1 AND seq<=?2 AND id NOT IN (SELECT value FROM json_each(?3)) RETURNING id",
        )?;
        let gone: Vec<String> = stmt
            .query_map(params![thread_id, newest, kept], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(gone)
    }

    /// Drops items the owner discarded (a retry threw away a partial
    /// response and its tool calls).
    pub fn replica_delete_items(&mut self, thread_id: &str, ids: &[&str]) -> Result<Vec<String>> {
        let thread = self.thread(thread_id)?;
        if self.owns(&thread) {
            bail!("thread {thread_id} is owned here; a peer cannot delete its items");
        }
        crate::store::atomically_conn(&self.conn, "replica_delete_items", |tx| {
            let mut stmt = tx.prepare_cached("DELETE FROM items WHERE thread_id=?1 AND id=?2")?;
            let mut deleted = Vec::new();
            for id in ids {
                if stmt.execute(params![thread_id, id])? > 0 {
                    deleted.push((*id).to_owned());
                }
            }
            Ok(deleted)
        })
    }

    /// Replaces a replica thread's queued messages with the owner's list.
    pub fn replica_put_queue(&mut self, thread_id: &str, queued: &[Value]) -> Result<()> {
        let thread = self.thread(thread_id)?;
        if self.owns(&thread) {
            bail!("thread {thread_id} is owned here; a peer cannot write its queue");
        }
        if thread.deleted {
            return Ok(());
        }
        let tx = self.conn.savepoint()?;
        tx.execute(
            "DELETE FROM queued_messages WHERE thread_id=?1",
            [thread_id],
        )?;
        for message in queued {
            let id = message["id"]
                .as_str()
                .context("replica queued message missing id")?;
            tx.execute(
                "INSERT INTO queued_messages VALUES(?1,?2,?3)",
                params![id, thread_id, message.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The requests open on `peer`'s threads, as its `outstandingRequests`
    /// lists them: a thread here that called one of them is still waiting
    /// on it (`unresolved_work`), and the window lists it.
    pub fn replica_put_requests(&mut self, peer: &str, outstanding: &[Value]) -> Result<()> {
        let shared = self.remembered_shared(peer)?;
        let tx = self.conn.savepoint()?;
        tx.execute(
            "DELETE FROM requests WHERE thread_id IN (SELECT id FROM threads WHERE json_extract(body,'$.host')=?1)",
            [peer],
        )?;
        for request in outstanding {
            let (Some(id), Some(thread_id), Some(caller)) = (
                request["id"].as_str(),
                request["threadId"].as_str(),
                request["callerId"].as_str(),
            ) else {
                continue;
            };
            let owner: Option<String> = tx
                .query_row(
                    "SELECT json_extract(body,'$.host') FROM threads WHERE id=?1",
                    [thread_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if owner.as_deref() != Some(peer)
                || crate::store::deleted(&tx, thread_id)?
                || crate::store::deleted(&tx, caller)?
            {
                continue;
            }
            if shared {
                let caller_owner: Option<String> = tx
                    .query_row(
                        "SELECT json_extract(body,'$.host') FROM threads WHERE id=?1",
                        [caller],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten();
                if caller_owner.as_deref() != Some(peer) {
                    warn!(
                        request_id = %id,
                        %thread_id,
                        %caller,
                        %peer,
                        "ignoring shared outstanding request referencing non-peer caller"
                    );
                    continue;
                }
            }
            let existing_owner: Option<String> = tx
                .query_row(
                    "SELECT json_extract(t.body,'$.host') FROM requests r JOIN threads t ON t.id = r.thread_id WHERE r.id=?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if existing_owner
                .as_deref()
                .is_some_and(|existing| existing != peer)
            {
                warn!(
                    request_id = %id,
                    %peer,
                    "refusing cross-owner request id collision from peer"
                );
                continue;
            }
            tx.execute(
                "INSERT OR REPLACE INTO requests(id,thread_id,body) VALUES(?1,?2,?3)",
                params![
                    id,
                    thread_id,
                    json!({
                        "id": id,
                        "threadId": thread_id,
                        "caller": {"kind": "thread", "thread": caller},
                        "state": request["state"],
                    })
                    .to_string()
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Drops a replica thread and everything under it. A deleted replica
    /// keeps its row, so a stale copy of the thread never comes back.
    pub fn replica_delete_thread(&mut self, thread_id: &str) -> Result<()> {
        for table in [
            "replica_complete",
            "replica_deferred",
            "replica_fetch",
            "replica_pages",
            "replica_gone",
            "replica_gone_unconfirmed",
        ] {
            self.conn.execute(
                &format!("DELETE FROM {table} WHERE thread_id=?1"),
                [thread_id],
            )?;
        }
        let Some(thread) = self.thread(thread_id).ok() else {
            return Ok(());
        };
        if self.owns(&thread) {
            bail!("thread {thread_id} is owned here; a peer cannot delete it");
        }
        if thread.deleted {
            return Ok(());
        }
        let has_shares = crate::artifact_shares::thread_has_active_or_in_flight_shares_conn(
            &self.conn, thread_id,
        )?;
        let delete_tx = |store: &mut Self| -> Result<usize> {
            store.atomically("replica_delete_thread", |store| {
                crate::records::delete_thread_rows(&store.conn, thread_id)?;
                let marked = crate::artifact_shares::mark_thread_shares_pending_revoke_conn(
                    &store.conn,
                    thread_id,
                )?;
                if marked > 0 {
                    crate::store::sync_flag_schema_version_conn(&store.conn)?;
                }
                Ok(marked)
            })
        };
        let revoked_shares = if self.conn.is_autocommit() && has_shares {
            self.with_durable_commit(delete_tx)?
        } else {
            delete_tx(self)?
        };
        self.replicas.lock().remove(thread_id);
        if revoked_shares > 0 {
            self.queue_share_revoke_notify(thread_id);
        }
        Ok(())
    }

    /// How far into `host`'s log this daemon's copies of its thread rows
    /// go: the store generation and seq its last snapshot, whole or since a
    /// cursor, was current to, with the flag capability digest that was
    /// current when the cursor was recorded. An owner that sends no
    /// `changeThrough` leaves none.
    pub fn peer_cursor(&self, host: &str) -> Result<Option<(String, i64, Option<String>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT generation, seq, flags FROM peer_cursors WHERE host=?1",
                [host],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?)
    }

    /// The replicas of `host` whose row a snapshot of it did not write
    /// (`unconfirmed_schema`).
    pub fn unconfirmed(&self, host: &str) -> Result<Vec<String>> {
        Ok(self
            .conn
            .prepare(
                "SELECT thread_id FROM replica_unconfirmed JOIN threads ON id=thread_id
                    WHERE json_extract(body,'$.host')=?1",
            )?
            .query_map([host], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Drops every replica of `host` whose id is not in `keep`: threads the
    /// owner deleted while the link was down. A deleted replica stays.
    pub fn replica_retain(&mut self, host: &str, keep: &[String]) -> Result<Vec<String>> {
        let kept: HashSet<&str> = keep.iter().map(String::as_str).collect();
        let mut dropped = Vec::new();
        for thread in self.replicas_of(host)? {
            if !kept.contains(thread.id.as_str()) && !thread.deleted {
                self.replica_delete_thread(&thread.id)?;
                dropped.push(thread.id);
            }
        }
        Ok(dropped)
    }

    /// Whether a replica's items were ever brought current from the owner.
    /// The catch-up after a snapshot does that for active threads; a
    /// retired one waits for its first reader.
    pub fn replica_complete(&self, thread_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM replica_complete WHERE thread_id=?1)",
            [thread_id],
            |row| row.get(0),
        )?)
    }

    pub fn replica_clear_complete(&self, thread_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM replica_complete WHERE thread_id=?1",
            [thread_id],
        )?;
        Ok(())
    }

    /// Records that this daemon reads `host`'s transcripts through
    /// (`peers::reads_through`), and that none of its copies of them is
    /// complete, nor becomes so while it does (`replica_mark_complete`): a
    /// daemon that copies them again reads each from its owner first.
    pub fn replica_read_through(&self, host: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO replica_through(host) VALUES(?1)",
            [host],
        )?;
        self.conn.execute(
            "DELETE FROM replica_complete WHERE thread_id IN (SELECT id FROM threads WHERE json_extract(body,'$.host')=?1)",
            [host],
        )?;
        Ok(())
    }

    /// Records that this daemon copies `host`'s transcripts.
    pub fn replica_copied(&self, host: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM replica_through WHERE host=?1", [host])?;
        Ok(())
    }

    /// Whether this daemon read `host`'s transcripts through when it last
    /// caught up with it (`replica_read_through`).
    pub fn replica_reads_through(&self, host: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM replica_through WHERE host=?1)",
            [host],
            |row| row.get(0),
        )?)
    }

    /// Records that a replica's items were brought current from the owner,
    /// unless it is a fork still copying its history: what was read of it is
    /// partial, and a build without the completion invalidation, after a
    /// rollback, would keep it as complete.
    pub fn replica_mark_complete(&self, thread_id: &str) -> Result<()> {
        let Some(thread) = self.find_thread(thread_id)? else {
            return Ok(());
        };
        if crate::fork::copying(&thread) || self.replica_reads_through(&thread.host)? {
            return Ok(());
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO replica_complete(thread_id) VALUES(?1)",
            [thread_id],
        )?;
        self.replica_clear_deferred(thread_id)
    }

    /// Persisted incremental catch-up cursor for an incomplete deferred replica.
    pub(crate) fn replica_deferred(&self, thread_id: &str) -> Result<Option<CatchUp>> {
        let body: Option<String> = self
            .conn
            .query_row(
                "SELECT catch_up FROM replica_deferred WHERE thread_id=?1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()?;
        body.map(|body| {
            serde_json::from_str(&body)
                .with_context(|| format!("reading deferred catch-up of {thread_id}"))
        })
        .transpose()
    }

    pub(crate) fn replica_clear_deferred(&self, thread_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM replica_deferred WHERE thread_id=?1",
            [thread_id],
        )?;
        Ok(())
    }

    /// Persists deferred incremental `CatchUp` cursors, merging with any
    /// earlier incremental cursor held for the same thread.
    pub(crate) fn replica_defer(&mut self, entries: Vec<(String, CatchUp)>) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let write = |store: &mut Store| -> Result<()> {
            let ids: Vec<&str> = entries.iter().map(|(id, _)| id.as_str()).collect();
            let mut statement = store.conn.prepare(
                "SELECT thread_id, catch_up FROM replica_deferred
                    WHERE thread_id IN (SELECT value FROM json_each(?1))",
            )?;
            let mut rows = statement.query([serde_json::to_string(&ids)?])?;
            let mut existing = HashMap::new();
            while let Some(row) = rows.next()? {
                existing.insert(row.get::<_, String>(0)?, row.get::<_, String>(1)?);
            }
            drop(rows);
            drop(statement);
            for (id, cu) in entries {
                let prior = existing
                    .get(&id)
                    .map(|raw| serde_json::from_str::<CatchUp>(raw))
                    .transpose()
                    .with_context(|| format!("reading deferred catch-up of {id}"))?;
                let kept = match prior {
                    Some(mut held) if !held.full() && !cu.full() => {
                        held.after_seq = held.after_seq.min(cu.after_seq);
                        for item in cu.refresh {
                            if !held.refresh.contains(&item) {
                                held.refresh.push(item);
                            }
                        }
                        for item in cu.confirm {
                            if !held.confirm.contains(&item) {
                                held.confirm.push(item);
                            }
                        }
                        held
                    }
                    Some(held) if !held.full() => continue,
                    _ => cu,
                };
                let encoded = serde_json::to_string(&kept)?;
                if existing.get(&id) != Some(&encoded) {
                    store.conn.execute(
                        "INSERT INTO replica_deferred(thread_id, catch_up) VALUES(?1, ?2)
                            ON CONFLICT(thread_id) DO UPDATE SET catch_up=excluded.catch_up",
                        params![id, encoded],
                    )?;
                }
            }
            Ok(())
        };
        if self.conn.is_autocommit() {
            self.atomically("replica_defer", write)
        } else {
            write(self)
        }
    }

    /// Whether `thread_id` currently has any in-flight `running` item whose
    /// in-place streaming updates bypass `log` triggers (`log.rs`).
    pub fn replica_has_running_item(&self, thread_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            concat!(
                "SELECT EXISTS(SELECT 1 FROM items INDEXED BY items_replica_refresh
                WHERE thread_id=?1 AND (",
                unfinished!(),
                ") AND json_extract(body,'$.state')='running')"
            ),
            [thread_id],
            |row| row.get(0),
        )?)
    }

    /// What `items_since` must be asked for to bring a replica thread
    /// current: every unfinished row, and the newest assistant item not yet
    /// marked as the reply, whose marker can arrive after it completed. A
    /// replica never completed from the owner (a copy `river-pilot move` left,
    /// or a snapshot's retired thread) is fetched whole: its rows are not
    /// the owner's stream, so their `seq` is no cursor.
    pub fn replica_catch_up(&self, thread_id: &str) -> Result<CatchUp> {
        if !self.replica_complete(thread_id)? {
            return Ok(CatchUp::default());
        }
        let after_seq: Option<i64> = self
            .conn
            .query_row(
                "SELECT max(seq) FROM items WHERE thread_id=?1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let refresh = rows(&self.conn, REFRESH_IDS, [thread_id])?
            .into_iter()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
        let gone_after = self
            .conn
            .query_row(
                "SELECT generation, seq FROM replica_gone WHERE thread_id=?1",
                [thread_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let confirm: Vec<String> = rows(
            &self.conn,
            "SELECT json_quote(id) FROM replica_gone_unconfirmed WHERE thread_id=?1 LIMIT ?2",
            params![thread_id, crate::store::GONE as i64 + 1],
        )?
        .into_iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect();
        // Too many to name: with no cursor the owner lists every id it has.
        let asks = confirm.len() <= crate::store::GONE;
        Ok(CatchUp {
            after_seq: after_seq.unwrap_or(0),
            refresh,
            gone_after: gone_after.filter(|_| asks),
            confirm: if asks { confirm } else { Vec::new() },
        })
    }

    /// Refreshes a saved deferred incremental `CatchUp` with current
    /// `replica_gone_unconfirmed` IDs so delayed completed-item events that
    /// arrived while deferred cannot resurrect items deleted before
    /// `gone_after`. Falls back to `CatchUp::default()` (full fetch) when the
    /// confirmation limit (`crate::store::GONE`) is exceeded.
    pub(crate) fn replica_refresh_deferred_catch_up(
        &self,
        thread_id: &str,
        mut cu: CatchUp,
    ) -> Result<CatchUp> {
        let confirm: Vec<String> = rows(
            &self.conn,
            "SELECT json_quote(id) FROM replica_gone_unconfirmed WHERE thread_id=?1 LIMIT ?2",
            params![thread_id, crate::store::GONE as i64 + 1],
        )?
        .into_iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect();
        if confirm.len() > crate::store::GONE {
            return Ok(CatchUp::default());
        }
        for id in confirm {
            if !cu.confirm.contains(&id) {
                cu.confirm.push(id);
            }
        }
        if cu.confirm.len() > crate::store::GONE {
            return Ok(CatchUp::default());
        }
        Ok(cu)
    }

    /// Queues `body` for the daemon that owns `host`'s threads; delivered
    /// by `peers::deliver_outbox` once that host's link is up.
    pub fn peer_outbox_push(&mut self, host: &str, body: &Value) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO peer_outbox(id,to_host,body) VALUES(?1,?2,?3)",
            params![id, host, body.to_string()],
        )?;
        Ok(id)
    }

    pub fn peer_outbox_pending(&self, host: &str) -> Result<Vec<(String, Value)>> {
        let mut statement = self.conn.prepare(
            "SELECT id, body FROM peer_outbox WHERE to_host=?1 ORDER BY created_at, rowid",
        )?;
        let rows = statement.query_map([host], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (id, body) = row?;
            Ok((id, serde_json::from_str(&body)?))
        })
        .collect()
    }

    pub fn peer_outbox_delete(&mut self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM peer_outbox WHERE id=?1", [id])?;
        crate::store::sync_flag_schema_version_if_fenced(&self.conn)?;
        Ok(())
    }

    /// Takes in a linked host's warps, except those dissolved here: a host
    /// keeps every warp it was ever sent, so it sends dissolved ones back.
    /// A shared daemon's warp is never written over by another host's copy
    /// of it, also one an older peer sends back without `sharedHost`.
    pub fn replica_put_warps(&mut self, warps: &[Warp]) -> Result<()> {
        let dissolved: HashSet<String> = self.dissolved_warps()?.into_iter().collect();
        let mut to_save: Vec<Warp> = Vec::new();
        for warp in warps.iter().filter(|warp| !dissolved.contains(&warp.id)) {
            if self.is_shared_warp(&warp.id)? || self.is_shared_dissolved_warp(&warp.id)? {
                continue;
            }
            let mut incoming = warp.clone();
            if let Ok(existing) = self.warp(&warp.id) {
                if existing.shared_host.is_some() {
                    continue;
                }
                if incoming.standing_orders.is_none() && existing.standing_orders.is_some() {
                    incoming.standing_orders = existing.standing_orders;
                }
            }
            to_save.push(incoming);
        }
        crate::store::atomically_conn(&self.conn, "replica_put_warps", |conn| {
            for incoming in &to_save {
                let body = serde_json::to_string(incoming)?;
                conn.execute(
                    "INSERT INTO warps VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
                    params![incoming.id, &body],
                )?;
            }
            crate::store::sync_flag_schema_version_conn(conn)?;
            Ok(())
        })?;
        Ok(())
    }

    /// Takes in the warps shared daemon `peer` sends, as its own: never one
    /// that is a personal warp here or another shared daemon's, nor one it
    /// dissolved, nor one colliding with a personal warp dissolved here.
    pub fn replica_put_warps_for_shared(&mut self, peer: &str, warps: &[Warp]) -> Result<()> {
        let dissolved: HashSet<String> = self.dissolved_warps()?.into_iter().collect();
        for warp in warps {
            if self.is_shared_dissolved_warp(&warp.id)? {
                continue;
            }
            let owner = self.shared_warp_owner(&warp.id)?;
            if let Ok(existing) = self.warp(&warp.id) {
                if existing.shared_host.as_deref() != Some(peer) {
                    debug!(%peer, "refusing a shared host's warp that is another's here");
                    continue;
                }
            } else if owner.as_deref().is_some_and(|owner| owner != peer) {
                debug!(%peer, "refusing a shared host's warp that another shared host owns");
                continue;
            } else if dissolved.contains(&warp.id) && owner.as_deref() != Some(peer) {
                debug!(%peer, "refusing a shared host's warp that names a dissolved personal warp");
                continue;
            }
            let mut scoped = warp.clone();
            scoped.shared_host = Some(peer.to_owned());
            if dissolved.contains(&scoped.id) {
                self.conn
                    .execute("DELETE FROM dissolved_warps WHERE id=?1", [&scoped.id])?;
            }
            self.save_warp(&scoped)?;
        }
        Ok(())
    }
}

/// Applies one event a peer sent to this daemon's replica of its threads,
/// then re-emits it to this daemon's clients. Events about threads the
/// peer does not own are ignored: a hub re-broadcasts everything it
/// hears, and a replica must never be copied from a copy.
pub fn apply(core: &Core, peer: &str, event: &str, payload: &Value) -> Result<()> {
    let shared = crate::peers::is_shared_host(core, peer);
    match event {
        "river-pilot-event" => apply_runtime(core, peer, vec![payload.clone()])
            .pop()
            .unwrap_or(Ok(())),
        "river-pilot-warps" => {
            let warps: Vec<Warp> = serde_json::from_value(payload.clone())?;
            let merged = {
                let mut store = core.state.store.lock();
                if shared {
                    store.reconcile_shared_warps_for_peer(peer)?;
                    store.replica_put_warps_for_shared(peer, &warps)?;
                } else {
                    store.replica_put_warps(&warps)?;
                }
                store.warps()?
            };
            core.emit_from(peer, event, json!(merged))
        }
        crate::warps::DISSOLVED_WARPS => {
            let dissolved: Vec<String> = serde_json::from_value(payload.clone())?;
            let (unwarped, dissolved_any, stop_external) = {
                let mut store = core.state.store.lock();
                let outcome = if shared {
                    store.forget_dissolved_warps_for_shared_with_ids(peer, &dissolved)?
                } else {
                    store.forget_dissolved_warps_with_ids(&dissolved)?
                };
                let (unwarped, accepted) = match outcome {
                    Some((members, accepted)) => (Some(members), accepted),
                    None => (None, Vec::new()),
                };
                let mut stop_external = crate::team_sharing::RevokedExternalTurns::default();
                for wid in &accepted {
                    match crate::team_sharing::on_warp_deleted(core, &mut store, wid) {
                        Ok(rev) => stop_external.extend(rev),
                        Err(error) => {
                            tracing::warn!(
                                warp = %wid,
                                error = %format!("{error:#}"),
                                "revoking team shares for peer-dissolved warp"
                            );
                        }
                    }
                }
                (unwarped, !accepted.is_empty(), stop_external)
            };
            if dissolved_any {
                crate::phones::configure(core);
            }
            for tid in &stop_external.affected_threads {
                let _ = crate::queue::emit(core, tid);
            }
            if !stop_external.running_external.is_empty() {
                let core = core.clone();
                core.runtime().spawn(async move {
                    crate::team_sharing::finish_revoked_external_turns(&core, &stop_external).await;
                });
            }
            let Some(unwarped) = unwarped else {
                return Ok(());
            };
            crate::warps::emit_threads(core, &unwarped)?;
            // Passed on to this host's other peers and phones; a host that
            // already holds every id changes nothing and sends nothing.
            crate::warps::emit_warps(core)
        }
        "river-pilot-activity" => {
            let owned: Vec<(String, Value)> = {
                let store = core.state.store.lock();
                payload
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(id, _)| store.thread(id).is_ok_and(|thread| thread.host == peer))
                    .map(|(id, activity)| (id.clone(), activity.clone()))
                    .collect()
            };
            for (thread_id, activity) in owned {
                core.emit_from(
                    peer,
                    "river-pilot-event",
                    json!({"kind":"edit","threadId":thread_id,"activity":activity}),
                )?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Applies events as `apply` applies each, in order; a run of runtime
/// events is written in one transaction (`apply_runtime`). Returns each
/// event's name with its result.
pub fn apply_all(
    core: &Core,
    peer: &str,
    events: impl IntoIterator<Item = (String, Value)>,
) -> Vec<(String, Result<()>)> {
    let mut results = Vec::new();
    let mut run = Vec::new();
    let flush = |run: &mut Vec<Value>, results: &mut Vec<(String, Result<()>)>| {
        for result in apply_runtime(core, peer, std::mem::take(run)) {
            results.push(("river-pilot-event".to_owned(), result));
        }
    };
    for (event, payload) in events {
        if event == "river-pilot-event" {
            run.push(payload);
            continue;
        }
        flush(&mut run, &mut results);
        let result = apply(core, peer, &event, &payload);
        results.push((event, result));
    }
    flush(&mut run, &mut results);
    results
}

/// What writing one runtime event into the replica did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Written {
    /// The event goes on to this daemon's clients.
    Shown,
    /// The event is about a thread deleted here and is dropped whole.
    Dropped,
    /// The event brought a deleted thread, which starts its purge.
    Deleted,
}

/// Applies a run of runtime events `peer` sent, in the order they came,
/// then re-emits each to this daemon's clients. The run is written under
/// one store lock and in one transaction, so a burst of events costs one
/// commit rather than one each. An event that fails keeps what it wrote,
/// as it would alone, and the rest still apply; if the transaction itself
/// fails, the events are written again one at a time. Returns one result
/// per event.
pub fn apply_runtime(core: &Core, peer: &str, mut payloads: Vec<Value>) -> Vec<Result<()>> {
    if payloads.is_empty() {
        return Vec::new();
    }
    let through = core
        .state
        .peers
        .get(peer)
        .filter(|_| crate::peers::reads_through(core));
    let Some(linked) = through else {
        return write_and_emit(core, peer, payloads, Items::Copied)
            .into_iter()
            .map(|shown| shown.map(drop))
            .collect();
    };
    let newest: Vec<Option<(String, i64)>> = payloads
        .iter()
        .map(|payload| {
            let seq = newest_seq(
                payload
                    .get("item")
                    .into_iter()
                    .chain(payload["items"].as_array().into_iter().flatten()),
            )?;
            Some((payload["threadId"].as_str()?.to_owned(), seq))
        })
        .collect();
    // A shared host's events take the ownership checks of `write_runtime`.
    let shown = if !linked.is_shared() && payloads.iter().all(writes_nothing) {
        pass_items(core, peer, std::mem::take(&mut payloads))
    } else {
        write_and_emit(core, peer, payloads, Items::Passed)
    };
    for (shown, newest) in shown.iter().zip(newest) {
        if let (Ok(true), Some((thread_id, seq))) = (shown, newest) {
            linked.passed(&thread_id, seq);
        }
    }
    shown.into_iter().map(|shown| shown.map(drop)).collect()
}

/// The highest transcript seq among `items`.
pub(crate) fn newest_seq<'a>(items: impl IntoIterator<Item = &'a Value>) -> Option<i64> {
    items
        .into_iter()
        .filter_map(|item| item["seq"].as_i64())
        .max()
}

/// Writes a run of runtime events from `peer` under one store lock, then
/// re-emits each that the store did not drop. Returns, per event, whether
/// it reached this daemon's clients.
fn write_and_emit(
    core: &Core,
    peer: &str,
    mut payloads: Vec<Value>,
    items: Items,
) -> Vec<Result<bool>> {
    let shared = crate::peers::is_shared_host(core, peer);
    let written = {
        let mut store = core.state.store.lock();
        write_runtime_run_mode(&mut store, peer, &mut payloads, shared, items)
    };
    if written
        .iter()
        .any(|written| matches!(written, Ok(Written::Deleted)))
    {
        crate::purge::spawn(core);
    }
    written
        .into_iter()
        .zip(payloads)
        .map(|(written, payload)| match written? {
            Written::Dropped => Ok(false),
            Written::Shown | Written::Deleted => core
                .emit_from(peer, "river-pilot-event", payload)
                .map(|()| true),
        })
        .collect()
}

/// What a hub does with the transcript items a peer's runtime event carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Items {
    /// Writes them into its copy of the thread.
    Copied,
    /// Writes only the ones that ask or alert the user (`asks_or_alerts`)
    /// and leaves the rest to its windows: the peer serves the thread's
    /// pages (`peers::reads_through`).
    Passed,
}

/// Whether `item` asks the user something or alerts them: an approval, a
/// question or a system item. A hub keeps these of a thread it reads
/// through, since its badges, notifications and phones read them from this
/// store; `link::serve::tail_peer_wants` forwards the same three kinds of
/// every thread.
pub(crate) fn asks_or_alerts(item: &Value) -> bool {
    matches!(
        item["kind"].as_str(),
        Some("approval" | "question" | "system")
    )
}

/// Whether a runtime event from a peer read through writes nothing here:
/// it carries transcript items that are not kept (`asks_or_alerts`) and no
/// thread, queue or requests.
fn writes_nothing(payload: &Value) -> bool {
    matches!(payload["kind"].as_str(), Some("item" | "notification"))
        && payload.get("thread").is_none_or(Value::is_null)
        && payload.get("queued").is_none()
        && payload.get("outstandingRequests").is_none()
        && !payload.get("item").is_some_and(asks_or_alerts)
        && !payload["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(asks_or_alerts))
}

/// Re-emits a run of events that write nothing here (`writes_nothing`),
/// from a peer this daemon reads through, without the store's write lock:
/// text that streams never waits on a write here. An event of a thread
/// deleted here is dropped, as `write_runtime` drops it. Returns, per
/// event, whether it reached this daemon's clients.
fn pass_items(core: &Core, peer: &str, payloads: Vec<Value>) -> Vec<Result<bool>> {
    let deleted: Vec<Result<bool>> = {
        let reader = core.state.reader.lock();
        payloads
            .iter()
            .map(|payload| {
                payload["threadId"]
                    .as_str()
                    .map_or(Ok(false), |thread_id| reader.deleted(thread_id))
            })
            .collect()
    };
    deleted
        .into_iter()
        .zip(payloads)
        .map(|(deleted, payload)| {
            if deleted? {
                return Ok(false);
            }
            core.emit_from(peer, "river-pilot-event", payload)
                .map(|()| true)
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn write_runtime_run(
    store: &mut Store,
    peer: &str,
    payloads: &mut [Value],
) -> Vec<Result<Written>> {
    let shared = store.remembered_shared(peer).unwrap_or(false);
    write_runtime_run_mode(store, peer, payloads, shared, Items::Copied)
}

fn write_runtime_run_mode(
    store: &mut Store,
    peer: &str,
    payloads: &mut [Value],
    shared: bool,
    items: Items,
) -> Vec<Result<Written>> {
    let one_by_one = |store: &mut Store, payloads: &mut [Value]| -> Vec<Result<Written>> {
        payloads
            .iter_mut()
            .map(|payload| write_runtime(store, peer, payload, shared, items))
            .collect()
    };
    if payloads.len() < 2 || !store.conn.is_autocommit() {
        return one_by_one(store, payloads);
    }
    if let Err(error) = store.conn.execute_batch("SAVEPOINT replica_events") {
        warn!(%peer, error = %format!("{error:#}"), "opening a transaction for a run of peer events; writing them one at a time");
        return one_by_one(store, payloads);
    }
    // An I/O error can make SQLite roll the whole transaction back on its
    // own; what the run wrote before it is gone then. The run stops there:
    // a later event written now would commit on its own, ahead of the run
    // written again below.
    let mut written = Vec::with_capacity(payloads.len());
    for payload in payloads.iter_mut() {
        written.push(write_runtime(store, peer, payload, shared, items));
        if store.conn.is_autocommit() {
            break;
        }
    }
    let committed = if store.conn.is_autocommit() {
        Err(anyhow!("SQLite rolled the transaction back"))
    } else {
        store
            .conn
            .execute_batch("RELEASE replica_events")
            .map_err(anyhow::Error::from)
    };
    match committed {
        Ok(()) => {
            if store.take_deferred_flag_clear() {
                let _ = store.reload_flagged_threads_cache();
            }
            store.flush_pending_share_revokes();
            written
        }
        // Writing a payload again is safe: the thread it carries already
        // holds this hub's own fields, which are taken from the row anew.
        Err(error) => {
            warn!(%peer, events = payloads.len(), error = %format!("{error:#}"), "committing a run of peer events; writing them one at a time");
            if !store.conn.is_autocommit() {
                let _ = store.conn.execute_batch("ROLLBACK");
            }
            store.clear_pending_share_revokes();
            let _ = store.reload_flagged_threads_cache();
            if let Err(error) = store.reload_replica_owners() {
                return payloads.iter().map(|_| Err(anyhow!("{error:#}"))).collect();
            }
            one_by_one(store, payloads)
        }
    }
}

/// Writes one runtime event into the replica, with as many of its
/// transcript items as `items` says. A thread in it is shown with this
/// hub's own `position`, which the owner does not know.
fn write_runtime(
    store: &mut Store,
    peer: &str,
    payload: &mut Value,
    shared: bool,
    items: Items,
) -> Result<Written> {
    let Some(thread_id) = payload["threadId"].as_str().map(str::to_owned) else {
        if shared {
            warn!(%peer, "dropping shared river-pilot-event without threadId");
            return Ok(Written::Dropped);
        }
        return Ok(Written::Shown);
    };
    let thread_id = thread_id.as_str();
    if shared
        && let Some(existing) = store.find_thread(thread_id)?
        && existing.host != peer
    {
        warn!(
            %thread_id,
            existing_host = %existing.host,
            %peer,
            "dropping event from a shared host for a thread owned by another host"
        );
        return Ok(Written::Dropped);
    }
    if payload["kind"] == "threadDeleted" {
        if let Ok(thread) = store.thread(thread_id) {
            if thread.host == peer {
                if thread.deleted {
                    return Ok(Written::Dropped);
                }
                if payload["deleted"] == true {
                    store.mark_deleted(thread_id)?;
                    return Ok(Written::Deleted);
                }
                store.replica_delete_thread(thread_id)?;
            }
        } else if payload["deleted"] == true {
            store.record_deleted_replica_tombstone(peer, thread_id)?;
            return Ok(Written::Deleted);
        }
        return Ok(Written::Shown);
    }
    if store.deleted(thread_id)? && payload["thread"]["deleted"] != true {
        debug!(%thread_id, %peer, "dropping an event for a thread deleted here");
        return Ok(Written::Dropped);
    }
    if let Some(thread) = payload.get("thread").filter(|thread| !thread.is_null()) {
        let thread: Thread = serde_json::from_value(thread.clone())
            .with_context(|| format!("decoding thread {thread_id} from {peer}"))?;
        if thread.host != peer || (shared && thread.id != thread_id) {
            if shared {
                warn!(
                    %thread_id,
                    embedded_id = %thread.id,
                    host = %thread.host,
                    %peer,
                    "dropping malformed or foreign-owned thread event from a shared host"
                );
                return Ok(Written::Dropped);
            }
            debug!(%thread_id, host = %thread.host, %peer, "ignoring a thread event a peer does not own");
            return Ok(Written::Shown);
        }
        if shared
            && let Some(existing) = store.find_thread(&thread.id)?
            && existing.host != peer
        {
            warn!(
                thread = %thread.id,
                existing_host = %existing.host,
                %peer,
                "dropping embedded thread takeover from a shared host"
            );
            return Ok(Written::Dropped);
        }
        if shared {
            sanitize_shared_thread_links(store, peer, None, &mut payload["thread"])?;
        }
        let has_emit_seq = payload.get("emitSeq").is_some();
        let Some(shown) = store.replica_receive_event(&payload["thread"], has_emit_seq)? else {
            return Ok(Written::Dropped);
        };
        payload["thread"] = shown;
        if thread.deleted {
            return Ok(Written::Deleted);
        }
    }
    let Ok(thread) = store.thread(thread_id) else {
        warn!(%thread_id, %peer, "event for a thread this daemon has no replica of");
        return Ok(if shared {
            Written::Dropped
        } else {
            Written::Shown
        });
    };
    if thread.host != peer {
        return Ok(if shared {
            Written::Dropped
        } else {
            Written::Shown
        });
    }
    if shared {
        if let Some(item) = payload.get("item").filter(|item| !item.is_null())
            && !nested_thread_id_valid(item, thread_id)
        {
            warn!(%thread_id, %peer, "dropping shared event with mismatched item.threadId");
            return Ok(Written::Dropped);
        }
        if let Some(items) = payload["items"].as_array()
            && items
                .iter()
                .any(|item| !nested_thread_id_valid(item, thread_id))
        {
            warn!(%thread_id, %peer, "dropping shared event with mismatched items[*].threadId");
            return Ok(Written::Dropped);
        }
        if let Some(queued) = payload["queued"].as_array()
            && queued
                .iter()
                .any(|entry| !nested_thread_id_valid(entry, thread_id))
        {
            warn!(%thread_id, %peer, "dropping shared event with mismatched queued[*].threadId");
            return Ok(Written::Dropped);
        }
        if let Some(outstanding) = payload["outstandingRequests"].as_array_mut() {
            outstanding.retain(|request| {
                let Some(tid) = request["threadId"].as_str() else {
                    return false;
                };
                let Some(caller) = request["callerId"].as_str() else {
                    return false;
                };
                store
                    .find_thread(tid)
                    .ok()
                    .flatten()
                    .is_some_and(|t| t.host == peer)
                    && store
                        .find_thread(caller)
                        .ok()
                        .flatten()
                        .is_some_and(|t| t.host == peer)
            });
        }
    }
    let mut owner = thread;
    let said = match payload["kind"].as_str() {
        Some("tools") => {
            owner.running_tools = serde_json::from_value(payload["running"].clone())
                .with_context(|| format!("decoding running tools of {thread_id} from {peer}"))?;
            owner.waiting_on_tools = payload["waiting"].as_bool().unwrap_or_default();
            true
        }
        Some("compacting") => {
            owner.compacting = payload["compacting"].as_bool().unwrap_or_default();
            true
        }
        Some("retry") => {
            if let Some(retry) = payload.get("retry") {
                owner.retry = serde_json::from_value(retry.clone())
                    .with_context(|| format!("decoding the retry of {thread_id} from {peer}"))?;
                true
            } else {
                // Fenced retry event stripped to its item deletions: preserve
                // the snapshot's stored `owner.retry` on disk and in windows.
                payload["retry"] = json!(owner.retry);
                false
            }
        }
        _ => false,
    };
    if said {
        store.replica_put_thread(&owner)?;
    }
    if payload["kind"] == "inbox" {
        store.conn.execute(
            "INSERT OR REPLACE INTO replica_inbox(thread_id,pending) VALUES(?1,?2)",
            rusqlite::params![thread_id, payload["pending"].as_i64().unwrap_or_default()],
        )?;
    }
    // A compaction's `items` are the model history it kept (`RuntimeEvent::
    // Compaction`), which no replica holds: they have no seq, and a user
    // message has no id either. Every other event's `items` are transcript
    // rows, the items a status event settled among them.
    let copied = items == Items::Copied;
    if payload["kind"] != "compaction"
        && let Some(sent) = payload["items"].as_array()
    {
        if copied {
            store.replica_put_items_counted(thread_id, sent, false)?;
        } else if sent.iter().any(asks_or_alerts) {
            let kept: Vec<Value> = sent
                .iter()
                .filter(|item| asks_or_alerts(item))
                .cloned()
                .collect();
            store.replica_put_items_counted(thread_id, &kept, false)?;
        }
    }
    if let Some(item) = payload
        .get("item")
        .filter(|item| item["seq"].is_i64() && (copied || asks_or_alerts(item)))
    {
        let applied =
            store.replica_put_items_counted(thread_id, std::slice::from_ref(item), false)?;
        if applied == 0 && matches!(payload["kind"].as_str(), Some("item" | "notification")) {
            return Ok(Written::Dropped);
        }
    }
    if let Some(queued) = payload["queued"].as_array() {
        store.replica_put_queue(thread_id, queued)?;
    }
    if let Some(outstanding) = payload["outstandingRequests"].as_array() {
        store.replica_put_requests(peer, outstanding)?;
    }
    if payload["kind"] == "retry"
        && let Some(discarded) = payload["discarded"].as_array()
    {
        let ids: Vec<&str> = discarded.iter().filter_map(Value::as_str).collect();
        store.replica_delete_items(thread_id, &ids)?;
    }
    if copied
        && payload["kind"] == "reply"
        && payload["marked"] == true
        && let Some(item_id) = payload["itemId"].as_str()
    {
        store.replica_mark_reply(thread_id, item_id)?;
    }
    Ok(Written::Shown)
}

/// Brings this daemon's replicas of `peer` to what `snapshot` says: every
/// thread and warp it lists is written, and replicas it no longer lists
/// are dropped. Returns the active and backlog threads whose items still
/// need `items_since`.
pub fn apply_snapshot(core: &Core, peer: &str, snapshot: &Value) -> Result<Vec<(String, CatchUp)>> {
    apply_snapshot_known(core, peer, snapshot, None, None)
}

/// Like `apply_snapshot`, with the set of replica thread ids that existed
/// before the snapshot request was sent so a stale shared-host snapshot cannot
/// tombstone a thread created after the snapshot request began.
pub fn apply_snapshot_known(
    core: &Core,
    peer: &str,
    snapshot: &Value,
    pre_existing: Option<&HashSet<String>>,
    flags: Option<&str>,
) -> Result<Vec<(String, CatchUp)>> {
    let shared = crate::peers::is_shared_host(core, peer);
    let mut eager = HashSet::new();
    if let Some(selected) = core.state.view.lock().selected.clone() {
        eager.insert(selected);
    }
    if let Some(peer_state) = core.state.peers.get(peer) {
        eager.extend(peer_state.fetching.lock().iter().cloned());
    }
    let (
        Applied {
            catch_up,
            dropped,
            tombstoned,
            unwarped,
            queue_changed,
            open_items_changed,
            dissolved_warps,
            ..
        },
        replicas,
        outstanding,
        purge,
        stop_external,
    ) = {
        let mut store = core.state.store.lock();
        let applied = apply_snapshot_to_mode(
            &mut store,
            peer,
            snapshot,
            shared,
            pre_existing,
            Some(&eager),
            flags,
        )?;
        let mut stop_external = crate::team_sharing::RevokedExternalTurns::default();
        for wid in &applied.dissolved_warps {
            match crate::team_sharing::on_warp_deleted(core, &mut store, wid) {
                Ok(rev) => stop_external.extend(rev),
                Err(error) => {
                    tracing::warn!(
                        warp = %wid,
                        error = %format!("{error:#}"),
                        "revoking team shares for snapshot-dissolved warp"
                    );
                }
            }
        }
        (
            applied,
            store.replicas_of(peer)?,
            store.outstanding_requests()?,
            !crate::purge::pending(&store)?.is_empty(),
            stop_external,
        )
    };
    if !dissolved_warps.is_empty() {
        crate::phones::configure(core);
    }
    for tid in &stop_external.affected_threads {
        let _ = crate::queue::emit(core, tid);
    }
    if !stop_external.running_external.is_empty() {
        let core = core.clone();
        core.runtime().spawn(async move {
            crate::team_sharing::finish_revoked_external_turns(&core, &stop_external).await;
        });
    }
    if purge {
        crate::purge::spawn(core);
    }
    // A snapshot since a cursor wrote only the rows it lists.
    let written: Option<HashSet<&str>> = (snapshot["partial"] == true).then(|| {
        snapshot["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|thread| thread["id"].as_str())
            .collect()
    });
    let (thread_events, queue_events) = {
        let store = core.state.store.lock();
        let to_emit: Vec<Thread> = replicas
            .iter()
            .filter(|thread| {
                !thread.deleted
                    && written
                        .as_ref()
                        .is_none_or(|written| written.contains(thread.id.as_str()))
            })
            .cloned()
            .collect();
        let thread_events: Vec<Value> = store
            .views(&to_emit)?
            .into_iter()
            .map(|thread| json!({"kind":"thread","threadId":thread.id,"thread":thread}))
            .collect();
        let mut by_thread: std::collections::HashMap<String, Vec<crate::queue::QueuedMessage>> =
            std::collections::HashMap::new();
        for message in store.queued(None)? {
            by_thread
                .entry(message.thread_id.clone())
                .or_default()
                .push(message);
        }
        let mut queue_events = Vec::new();
        let mut sent_outstanding = false;
        for thread in &replicas {
            if thread.deleted {
                continue;
            }
            let mine = by_thread.remove(&thread.id).unwrap_or_default();
            let touched = written
                .as_ref()
                .is_none_or(|written| written.contains(thread.id.as_str()));
            if !mine.is_empty()
                || touched
                || queue_changed.contains(&thread.id)
                || !sent_outstanding
            {
                let mut payload = json!({
                    "kind": "queue",
                    "threadId": thread.id,
                    "queued": mine,
                });
                if !sent_outstanding {
                    payload["outstandingRequests"] = json!(outstanding);
                    sent_outstanding = true;
                }
                queue_events.push(payload);
            }
        }
        (thread_events, queue_events)
    };
    for event in thread_events {
        core.emit_from(peer, "river-pilot-event", event)?;
    }
    for event in queue_events {
        core.emit_from(peer, "river-pilot-event", event)?;
    }
    for id in tombstoned {
        core.emit_from(
            peer,
            "river-pilot-event",
            json!({"kind": "threadDeleted", "threadId": id, "deleted": true}),
        )?;
    }
    for id in dropped {
        core.emit_from(
            peer,
            "river-pilot-event",
            json!({"kind": "threadDeleted", "threadId": id}),
        )?;
    }
    if let Some(unwarped) = unwarped {
        crate::warps::emit_threads(core, &unwarped)?;
        crate::warps::emit_warps(core)?;
    }
    let warps = core.state.store.lock().warps()?;
    core.emit_from(peer, "river-pilot-warps", json!(warps))?;
    if open_items_changed && catch_up.is_empty() {
        core.emit_from(peer, crate::session::RESYNC, Value::Null)?;
    }
    Ok(catch_up)
}

/// What a snapshot left to do: the catch-up each kept thread needs, and
/// the ids of replicas the snapshot no longer lists.
pub struct Applied {
    pub catch_up: Vec<(String, CatchUp)>,
    /// Non-retired replicas whose `replica_complete` marker was cleared on disk
    /// (for rollback safety) paired with their pre-reconciliation incremental
    /// `CatchUp` cursor so `complete_before_read` fetches incrementally.
    pub deferred: Vec<(String, CatchUp)>,
    pub dropped: Vec<String>,
    /// Replicas that transitioned to permanently deleted tombstones during this
    /// snapshot (either received with `deleted: true` or vanished on a shared host).
    pub tombstoned: Vec<String>,
    /// Threads that left a warp the snapshot says was dissolved, or `None`
    /// when the snapshot changed no warp.
    pub unwarped: Option<Vec<Thread>>,
    /// Ownership-verified warp IDs dissolved while applying this snapshot.
    pub dissolved_warps: Vec<String>,
    /// Threads whose queued messages changed during this snapshot (including
    /// untouched threads whose queue emptied on a partial `SnapshotSince`).
    pub queue_changed: HashSet<String>,
    /// Whether open control/tool items on any deferred replica thread changed.
    pub open_items_changed: bool,
    /// After a snapshot since a cursor: how many of the rows it wrote an
    /// event had written since the last snapshot (`unconfirmed_schema`),
    /// and how many of those the write changed.
    pub confirmed: Option<(usize, usize)>,
}

/// Writes `snapshot` in one transaction: a 1,100-thread snapshot written
/// row by row holds the store lock for seconds. A failed write or commit
/// restores the replica owners `Store::replicas` lists, then rolls back the
/// rows unless SQLite already rolled the transaction back itself.
pub fn apply_snapshot_to(store: &mut Store, peer: &str, snapshot: &Value) -> Result<Applied> {
    let shared = store.remembered_shared(peer).unwrap_or(false);
    apply_snapshot_to_mode(store, peer, snapshot, shared, None, None, None)
}

pub(crate) fn apply_snapshot_to_mode(
    store: &mut Store,
    peer: &str,
    snapshot: &Value,
    shared: bool,
    pre_existing: Option<&HashSet<String>>,
    eager: Option<&HashSet<String>>,
    flags: Option<&str>,
) -> Result<Applied> {
    let owners = store.replicas.lock().clone();
    let has_peer_shares = store.conn.is_autocommit()
        && crate::artifact_shares::host_replica_has_active_or_in_flight_shares_conn(
            &store.conn,
            peer,
        )?;
    let snapshot_adds_lock = store.conn.is_autocommit()
        && snapshot
            .get("threads")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    let locked = row.get("noTrace").and_then(Value::as_bool).unwrap_or(false)
                        || row
                            .get("privacyLocked")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                    locked
                        && row
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| !store.is_no_trace(id).unwrap_or(true))
                })
            });
    let run_snapshot = |store: &mut Store| -> Result<Applied> {
        store.conn.execute_batch("SAVEPOINT apply_snapshot")?;
        write_snapshot(store, peer, snapshot, shared, pre_existing, eager, flags).and_then(
            |applied| {
                store.conn.execute_batch("RELEASE apply_snapshot")?;
                Ok(applied)
            },
        )
    };
    let applied = if has_peer_shares || snapshot_adds_lock {
        store.with_durable_commit(run_snapshot)
    } else {
        run_snapshot(store)
    };
    let Err(error) = applied else {
        if store.conn.is_autocommit() && store.take_deferred_flag_clear() {
            let _ = store.reload_flagged_threads_cache();
        }
        store.flush_pending_share_revokes();
        if let Ok(Applied {
            confirmed: Some((refreshed, differed)),
            ..
        }) = &applied
        {
            info!(%peer, refreshed, differed, "peer rows confirmed at link-up");
        }
        return applied;
    };
    *store.replicas.lock() = owners;
    let rollback_res = if !store.conn.is_autocommit() {
        store
            .conn
            .execute_batch("ROLLBACK TO apply_snapshot; RELEASE apply_snapshot")
            .with_context(|| format!("rolling back a snapshot from {peer} that failed: {error:#}"))
    } else {
        Ok(())
    };
    store.clear_pending_share_revokes();
    if store.conn.is_autocommit() {
        let _ = store.reload_flagged_threads_cache();
    } else {
        let _ = store.merge_flagged_threads_cache();
    }
    rollback_res?;
    Err(error)
}

/// Deletes stale open control/tool items on a deferred or retired replica
/// thread while preserving ids listed in `?2`. Every open-item predicate below
/// implies `unfinished!()`, so naming `items_replica_refresh` avoids falling
/// back to `items_thread_seq` and scanning the thread's full item history
/// under the store lock.
pub(crate) const RECONCILE_OPEN_ITEMS_DELETE: &str = concat!(
    "DELETE FROM items INDEXED BY items_replica_refresh
     WHERE thread_id = ?1
       AND (",
    unfinished!(),
    ")
       AND (
         (json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved')
         OR (json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending')
         OR (json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending')
         OR (json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running'))
       )
       AND id NOT IN (SELECT value FROM json_each(?2))"
);

/// Distinct thread ids that currently hold at least one row in
/// `items_replica_refresh`, read in a single scan of that partial index so
/// `write_snapshot` skips per-thread open-item reconciliation for retired and
/// deferred threads that have neither local unfinished rows nor incoming open
/// items.
pub(crate) const UNFINISHED_ITEM_THREADS: &str = concat!(
    "SELECT DISTINCT thread_id FROM items INDEXED BY items_replica_refresh WHERE ",
    unfinished!()
);

fn unfinished_item_threads(store: &Store) -> Result<HashSet<String>> {
    let mut stmt = store.conn.prepare(UNFINISHED_ITEM_THREADS)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<HashSet<String>>>()?)
}

fn reconcile_deferred_open_items(
    store: &mut Store,
    thread_id: &str,
    open_items: Vec<Value>,
) -> Result<bool> {
    let keep_ids: Vec<&str> = open_items
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    let deleted = store.conn.execute(
        RECONCILE_OPEN_ITEMS_DELETE,
        rusqlite::params![thread_id, serde_json::to_string(&keep_ids)?],
    )?;
    let written = if open_items.is_empty() {
        0
    } else {
        store.replica_put_items_counted(thread_id, &open_items, false)?
    };
    Ok(deleted > 0 || written > 0)
}

fn write_snapshot(
    store: &mut Store,
    peer: &str,
    snapshot: &Value,
    shared: bool,
    pre_existing: Option<&HashSet<String>>,
    eager: Option<&HashSet<String>>,
    flags: Option<&str>,
) -> Result<Applied> {
    let threads: Vec<Thread> = serde_json::from_value(snapshot["threads"].clone())
        .with_context(|| format!("decoding the thread list from {peer}"))?;
    let warps: Vec<Warp> = serde_json::from_value(snapshot["warps"].clone()).unwrap_or_default();
    let queued: Vec<Value> = snapshot["queued"].as_array().cloned().unwrap_or_default();
    let partial = snapshot["partial"] == true;
    let unconfirmed: HashSet<String> = if partial {
        store.unconfirmed(peer)?.into_iter().collect()
    } else {
        HashSet::new()
    };
    let row = |store: &Store, id: &str| -> Result<String> {
        Ok(store
            .conn
            .query_row("SELECT body FROM threads WHERE id=?1", [id], |row| {
                row.get(0)
            })?)
    };
    let (mut refreshed, mut differed) = (0, 0);
    let mut listed = HashSet::new();
    let mut tombstoned = Vec::new();
    // A host that turned shared first takes the warps whose live threads are
    // all its own, before its threads' links are cleaned below: else its
    // threads would leave its own warps, which could then never be its.
    if shared {
        store.reconcile_shared_warps_for_peer(peer)?;
    }
    let peer_snapshot_ids: HashSet<String> = if shared {
        threads
            .iter()
            .filter(|thread| {
                thread.host == peer
                    && !store
                        .find_thread(&thread.id)
                        .ok()
                        .flatten()
                        .is_some_and(|existing| existing.host != peer)
            })
            .map(|thread| thread.id.clone())
            .collect()
    } else {
        HashSet::new()
    };
    for thread in threads.iter().filter(|thread| thread.host == peer) {
        if let Some(existing) = store.find_thread(&thread.id)? {
            if store.owns(&existing) {
                warn!(thread = %thread.id, %peer, "a thread this daemon owns also lives on a peer; keeping the local copy");
                continue;
            }
            if shared && existing.host != peer {
                warn!(
                    thread = %thread.id,
                    existing_host = %existing.host,
                    %peer,
                    "refusing cross-owner thread takeover from a shared host snapshot"
                );
                continue;
            }
        }
        let mut thread = thread.clone();
        if shared {
            sanitize_shared_thread(store, peer, Some(&peer_snapshot_ids), &mut thread)?;
        }
        let was_deleted = store.deleted(&thread.id)?;
        let held = match unconfirmed.contains(&thread.id) {
            true => Some(row(store, &thread.id)?),
            false => None,
        };
        store.replica_put_thread_in_snapshot(&thread, shared.then_some(&peer_snapshot_ids))?;
        if thread.deleted && !was_deleted {
            tombstoned.push(thread.id.clone());
        }
        if let Some(held) = held {
            refreshed += 1;
            differed += usize::from(held != row(store, &thread.id)?);
        }
        listed.insert(thread.id);
    }
    store.conn.execute(
        "DELETE FROM replica_unconfirmed WHERE thread_id IN (SELECT value FROM json_each(?1))",
        [serde_json::to_string(&listed)?],
    )?;
    let named: HashSet<&str> = ["deleted", "others"]
        .iter()
        .flat_map(|field| snapshot[*field].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    let mut queued_by_thread: std::collections::HashMap<String, Vec<Value>> =
        std::collections::HashMap::new();
    for message in queued {
        if let Some(tid) = message["threadId"].as_str() {
            queued_by_thread
                .entry(tid.to_owned())
                .or_default()
                .push(message);
        }
    }
    let item_changed: Option<HashSet<&str>> = if partial {
        snapshot["itemChangedThreads"]
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_str).collect::<HashSet<_>>())
    } else {
        None
    };
    let has_emit_seq = snapshot["emitSeq"].as_u64().is_some();
    let open_items_source = if partial {
        snapshot.get("openItems").and_then(Value::as_array)
    } else {
        snapshot.get("items").and_then(Value::as_array)
    };
    // Of a peer read through, only what asks or alerts is kept
    // (`asks_or_alerts`): no event would end a tool call written here.
    let through = store.replica_reads_through(peer)?;
    let mut open_by_thread: std::collections::HashMap<String, Vec<Value>> =
        std::collections::HashMap::new();
    if let Some(open_items) = open_items_source {
        for item in open_items {
            if through && !asks_or_alerts(item) {
                continue;
            }
            if let Some(tid) = item["threadId"].as_str() {
                open_by_thread
                    .entry(tid.to_owned())
                    .or_default()
                    .push(item.clone());
            }
        }
    }
    let local_unfinished: HashSet<String> = if has_emit_seq && open_items_source.is_some() {
        unfinished_item_threads(store)?
    } else {
        HashSet::new()
    };
    let snap_generation = snapshot["changeGeneration"].as_str();
    let snap_through = snapshot["changeThrough"].as_i64();
    let prior_cursor = store.peer_cursor(peer)?;
    let mut keep = Vec::new();
    let mut catch_up = Vec::new();
    let mut deferred = Vec::new();
    let mut queue_changed = HashSet::new();
    let mut open_items_changed = false;
    let mut prev_queued: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for message in store.queued(None)? {
        prev_queued
            .entry(message.thread_id.clone())
            .or_default()
            .push(serde_json::to_string(&message)?);
    }
    for thread in store.replicas_of(peer)? {
        if store.deleted(&thread.id)? {
            keep.push(thread.id.clone());
            continue;
        }
        let gone = if partial {
            named.contains(thread.id.as_str())
        } else {
            !listed.contains(thread.id.as_str())
        };
        if gone {
            if shared && !partial {
                if pre_existing.is_some_and(|known| !known.contains(&thread.id)) {
                    keep.push(thread.id.clone());
                } else {
                    store.mark_deleted(&thread.id)?;
                    keep.push(thread.id.clone());
                    tombstoned.push(thread.id.clone());
                }
            }
            continue;
        }
        keep.push(thread.id.clone());
        store.conn.execute(
            "INSERT OR REPLACE INTO replica_inbox(thread_id,pending) VALUES(?1,?2)",
            rusqlite::params![
                thread.id,
                snapshot["inboxPending"][&thread.id]
                    .as_i64()
                    .unwrap_or_default()
            ],
        )?;
        let mine = queued_by_thread.remove(&thread.id).unwrap_or_default();
        let before_queue = prev_queued.remove(&thread.id).unwrap_or_default();
        let after_queue: Vec<String> = mine.iter().map(Value::to_string).collect();
        if before_queue != after_queue {
            queue_changed.insert(thread.id.clone());
            store.replica_put_queue(&thread.id, &mine)?;
        }
        if thread.placement != crate::model::Placement::Retired {
            let cu = match store.replica_deferred(&thread.id)? {
                Some(cu) if !cu.full() && cu.gone_after.is_some() => {
                    store.replica_refresh_deferred_catch_up(&thread.id, cu)?
                }
                _ => store.replica_catch_up(&thread.id)?,
            };
            let needs_items = match &item_changed {
                Some(changed) => {
                    let gone_ok = cu.gone_after.as_ref().is_some_and(|(generation, seq)| {
                        Some(generation.as_str()) == snap_generation
                            && prior_cursor
                                .as_ref()
                                .is_some_and(|(pgen, pseq, _)| pgen == generation && *seq >= *pseq)
                    });
                    cu.full()
                        || changed.contains(thread.id.as_str())
                        || !cu.confirm.is_empty()
                        || !gone_ok
                        || store.replica_has_running_item(&thread.id)?
                }
                None => true,
            };
            if needs_items {
                let defer = has_emit_seq
                    && open_items_source.is_some()
                    && (through || eager.is_some_and(|eager| !eager.contains(&thread.id)));
                if defer {
                    store.replica_clear_complete(&thread.id)?;
                    deferred.push((thread.id.clone(), cu));
                    let incoming = open_by_thread.remove(&thread.id).unwrap_or_default();
                    if (!incoming.is_empty() || local_unfinished.contains(&thread.id))
                        && reconcile_deferred_open_items(store, &thread.id, incoming)?
                    {
                        open_items_changed = true;
                    }
                } else {
                    catch_up.push((thread.id.clone(), cu));
                }
            } else if let (Some(generation), Some(through)) = (snap_generation, snap_through) {
                store.conn.execute(
                    "INSERT INTO replica_gone(thread_id,generation,seq) VALUES(?1,?2,?3)
                        ON CONFLICT(thread_id) DO UPDATE SET generation=excluded.generation, seq=excluded.seq",
                    rusqlite::params![thread.id, generation, through],
                )?;
            }
        } else {
            store.replica_clear_complete(&thread.id)?;
            if has_emit_seq && open_items_source.is_some() {
                let incoming = open_by_thread.remove(&thread.id).unwrap_or_default();
                if (!incoming.is_empty() || local_unfinished.contains(&thread.id))
                    && reconcile_deferred_open_items(store, &thread.id, incoming)?
                {
                    open_items_changed = true;
                }
            }
        }
    }
    let dissolved: Vec<String> =
        serde_json::from_value(snapshot["dissolvedWarps"].clone()).unwrap_or_default();
    let (unwarped, dissolved_warps) = if shared {
        let outcome = store.forget_dissolved_warps_for_shared_with_ids(peer, &dissolved)?;
        store.replica_put_warps_for_shared(peer, &warps)?;
        match outcome {
            Some((members, accepted)) => (Some(members), accepted),
            None => (None, Vec::new()),
        }
    } else {
        let outcome = store.forget_dissolved_warps_with_ids(&dissolved)?;
        store.replica_put_warps(&warps)?;
        match outcome {
            Some((members, accepted)) => (Some(members), accepted),
            None => (None, Vec::new()),
        }
    };
    let dropped = store.replica_retain(peer, &keep)?;
    // After a snapshot since a cursor, the peer's count of its threads says whether the copies here are all of them.
    let whole = !partial || snapshot["threadCount"].as_u64() == Some(keep.len() as u64);
    match (
        snapshot["changeGeneration"].as_str(),
        snapshot["changeThrough"].as_i64(),
    ) {
        (Some(generation), Some(through)) if whole => store.conn.execute(
            "INSERT INTO peer_cursors(host,generation,seq,flags) VALUES(?1,?2,?3,?4)
                ON CONFLICT(host) DO UPDATE SET generation=excluded.generation, seq=excluded.seq, flags=excluded.flags",
            rusqlite::params![peer, generation, through, flags],
        )?,
        _ => store
            .conn
            .execute("DELETE FROM peer_cursors WHERE host=?1", [peer])?,
    };
    if let Some(outstanding) = snapshot["outstandingRequests"].as_array() {
        store.replica_put_requests(peer, outstanding)?;
    }
    store.replica_defer(deferred.clone())?;
    debug!(%peer, kept = keep.len(), dropped = dropped.len(), tombstoned = tombstoned.len(), "applied a peer snapshot");
    Ok(Applied {
        catch_up,
        deferred,
        dropped,
        tombstoned,
        unwarped,
        dissolved_warps,
        queue_changed,
        open_items_changed,
        confirmed: partial.then_some((refreshed, differed)),
    })
}

/// The `Request::ItemsSince` arguments for one catch-up; `page` asks for a
/// page of a whole fetch, `changed` for the answer that ends one.
pub fn items_since_request(
    thread_id: &str,
    catch_up: &CatchUp,
    page: Option<usize>,
    changed: bool,
) -> crate::session::Request {
    crate::session::Request::ItemsSince {
        thread_id: thread_id.to_owned(),
        after_seq: catch_up.after_seq,
        refresh: catch_up.refresh.clone(),
        gone_after: catch_up.gone_after.clone(),
        confirm: catch_up.confirm.clone(),
        limit_bytes: page,
        changed,
    }
}

/// What `fetch_items` brought for one replica; `apply_fetched` writes it.
pub struct Fetched {
    pub(crate) answer: Value,
    brought: Brought,
    pub bytes: usize,
}

impl Fetched {
    /// Whether this fetch returned every item edit (including in-place edits
    /// to already-completed items) up to `answer["emitSeq"]`, so buffered
    /// `"item"` / `"reply"` events at or before that fence are superseded.
    pub(crate) fn covers_all_changes(&self) -> bool {
        match self.brought {
            Brought::Whole | Brought::Staged(_) => true,
            Brought::Since => self.answer["changed"] == true,
        }
    }
}

enum Brought {
    /// The owner's answer to the caller's `CatchUp`.
    Since,
    /// Every item of the thread, in one answer of an owner without pages.
    Whole,
    /// The answer that ends the fetch of this token, whose pages are staged.
    Staged(String),
}

/// Asks the owner for what brings a replica's items to one point of it and
/// writes none of it to the replica's `items`; `None` when the thread is no
/// longer held. A complete replica asks once, as `catch_up` says. Any other
/// is fetched whole in pages of `ITEMS_PAGE`, staged as they arrive from
/// where an earlier fetch stopped, and then asks once for what changed
/// since its first page: pages are read at different points.
pub async fn fetch_items(
    core: &Core,
    peer: &crate::peers::Peer,
    thread_id: &str,
    catch_up: &CatchUp,
) -> Result<Option<Fetched>> {
    fetch(core, peer, thread_id, catch_up, None).await
}

/// A whole fetch stopped between its pages because a log pass waits for
/// `peer.syncing`; its pages stay staged and the next fetch continues them.
#[derive(Debug)]
struct YieldedToTail;

impl std::fmt::Display for YieldedToTail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a whole transcript fetch stopped for a waiting log pass")
    }
}

impl std::error::Error for YieldedToTail {}

/// `fetch_items`; past `yield_at`, a whole fetch stops after a staged page
/// while a log pass waits (`YieldedToTail`).
async fn fetch(
    core: &Core,
    peer: &crate::peers::Peer,
    thread_id: &str,
    catch_up: &CatchUp,
    yield_at: Option<tokio::time::Instant>,
) -> Result<Option<Fetched>> {
    let kept = |core: &Core| core.state.store.lock().thread(thread_id).is_ok();
    let fetched = |answer: Value, brought: Brought, bytes: usize| {
        Ok(kept(core).then_some(Fetched {
            bytes: bytes + crate::peers::json_bytes(&answer),
            answer,
            brought,
        }))
    };
    if !catch_up.full() && catch_up.gone_after.is_some() {
        let answer = peer
            .call(items_since_request(thread_id, catch_up, None, true))
            .await?;
        if answer["rebase"] != true {
            return fetched(answer, Brought::Since, 0);
        }
        // `{"rebase": true}` proves the owner supports `changed` and paged
        // whole fetches; fall through to re-fetch whole so offline in-place
        // edits to completed items are recovered before advancing `replica_gone`.
    } else if core.state.store.lock().replica_complete(thread_id)?
        && !peer.runs(crate::link::SNAPSHOT_SINCE)
    {
        let answer = peer
            .call(items_since_request(thread_id, catch_up, None, false))
            .await?;
        return fetched(answer, Brought::Since, 0);
    }
    let began = std::time::Instant::now();
    let ask = |catch_up: &CatchUp, page: Option<usize>, changed: bool| {
        let request = items_since_request(thread_id, catch_up, page, changed);
        async move {
            let left = FETCH_WAIT.saturating_sub(began.elapsed());
            match tokio::time::timeout(left, peer.call(request)).await {
                Ok(answer) => answer,
                Err(_) => bail!(
                    "{} is still sending {thread_id} after {}s; its pages are kept and the next read continues from them",
                    peer.name,
                    FETCH_WAIT.as_secs()
                ),
            }
        }
    };
    let mut staged = core.state.store.lock().replica_fetch(thread_id)?;
    let mut bytes = 0;
    let (token, cursor, reached) = loop {
        let after = staged.as_ref().map_or(0, |(.., reached)| *reached);
        let page = CatchUp {
            after_seq: after,
            ..CatchUp::default()
        };
        let answer = ask(&page, Some(ITEMS_PAGE), false).await?;
        let Some(more) = answer["more"].as_bool() else {
            // An owner without pages sent every item after `after_seq`, read at one point: the thread only when asked from its first.
            if let Some((token, ..)) = staged.take() {
                let mut store = core.state.store.lock();
                store.replica_fetch_restart(thread_id, &token)?;
                continue;
            }
            return fetched(answer, Brought::Whole, bytes);
        };
        if !kept(core) {
            return Ok(None);
        }
        bytes += crate::peers::json_bytes(&answer);
        let items = answer["items"]
            .as_array()
            .context("a page of items carries no items")?;
        let reached = items
            .iter()
            .filter_map(|item| item["seq"].as_i64())
            .max()
            .unwrap_or(after);
        let begins = staged.is_none();
        let (token, cursor) = match (
            staged.take(),
            answer["changeGeneration"].as_str(),
            answer["goneThrough"].as_i64(),
        ) {
            (Some((token, cursor, _)), _, _) => (token, cursor),
            (None, Some(generation), Some(seq)) => (
                uuid::Uuid::new_v4().to_string(),
                (generation.to_owned(), seq),
            ),
            _ => bail!("the first page of {thread_id} names no log cursor"),
        };
        core.state.store.lock().replica_stage(
            (thread_id, &token),
            items,
            begins.then_some(&cursor),
            (reached, !more),
        )?;
        if !more {
            break (token, cursor, reached);
        }
        if yield_at.is_some_and(|at| tokio::time::Instant::now() >= at) && peer.tail_waiting() {
            return Err(YieldedToTail.into());
        }
        staged = Some((token, cursor, reached));
    };
    let ends = CatchUp {
        after_seq: reached,
        refresh: core.state.store.lock().replica_staged_running(thread_id)?,
        gone_after: Some(cursor),
        confirm: Vec::new(),
    };
    let answer = ask(&ends, None, true).await?;
    if answer["changed"] != true {
        let mut store = core.state.store.lock();
        store.replica_fetch_restart(thread_id, &token)?;
        bail!(
            "{} could not say what changed in {thread_id} while its pages were read; its fetch starts over",
            peer.name
        );
    }
    fetched(answer, Brought::Staged(token), bytes)
}

/// Writes what `fetch_items` brought to the replica's `items`, tells the app
/// of what it may hold a stale copy of, and returns how many items arrived.
pub fn apply_fetched(
    core: &Core,
    peer: &str,
    fetched: &Fetched,
    catch_up: &CatchUp,
) -> Result<usize> {
    let answer = &fetched.answer;
    let token = match &fetched.brought {
        Brought::Since => return apply_items(core, peer, answer, catch_up),
        Brought::Whole => return apply_items(core, peer, answer, &CatchUp::default()),
        Brought::Staged(token) => token,
    };
    let thread_id = answer["threadId"]
        .as_str()
        .context("items_since answer names no thread")?;
    let (thread, swap) = {
        let mut store = core.state.store.lock();
        let thread = store.thread(thread_id)?;
        if thread.host != peer {
            bail!("thread {thread_id} is not {peer}'s");
        }
        (
            thread,
            store.replica_swap_begin((thread_id, token), answer)?,
        )
    };
    let Some(mut swap) = swap else {
        return Ok(0);
    };
    while !core.state.store.lock_fair(|store| {
        store.replica_swap_chunk(&mut swap, std::time::Instant::now() + SWAP_SLICE)
    })? {}
    let Swap {
        staged: items,
        replaced,
        discarded,
        ..
    } = swap;
    if !discarded.is_empty() {
        core.emit_from(
            peer,
            "river-pilot-event",
            json!({"kind":"retry","threadId":thread_id,"discarded":discarded,"retry":thread.retry}),
        )?;
    }
    for item in replaced {
        core.emit_from(
            peer,
            "river-pilot-event",
            json!({"kind":"item","threadId":thread_id,"item":item}),
        )?;
    }
    Ok(items)
}

/// Brings a replica's items current from the owner before a read, if the
/// catch-up never did (a thread that was retired when its host linked, or
/// retired while this end was away). Phones and agent tools pass through here.
pub async fn complete_before_read(core: &Core, thread_id: &str) -> Result<()> {
    let Some(peer) = incomplete_owner(core, thread_id)? else {
        return Ok(());
    };
    complete_from(core, &peer, thread_id).await
}

const READ_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);
const EMPTY_READ_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const COMPLETION_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);
const COMPLETION_ATTEMPTS: u32 = 5;

/// Interactive window variant of `complete_before_read`: never blocks on a
/// contended `peer.syncing` when cached items exist, bounds inline wait when
/// free, and emits `river-pilot-transcript-stale` once background completion
/// lands.
pub async fn complete_before_read_unless_syncing(core: &Core, thread_id: &str) -> Result<()> {
    complete_before_read_with_waits(core, thread_id, READ_WAIT, EMPTY_READ_WAIT).await
}

pub(crate) async fn complete_before_read_with_waits(
    core: &Core,
    thread_id: &str,
    cached_wait: std::time::Duration,
    empty_wait: std::time::Duration,
) -> Result<()> {
    let Some(peer) = incomplete_owner(core, thread_id)? else {
        return Ok(());
    };
    let copying = copying_fork(core, thread_id);
    if core
        .state
        .legacy_stale_windows
        .load(std::sync::atomic::Ordering::Acquire)
        > 0
        && peer.synced.load(std::sync::atomic::Ordering::Relaxed)
    {
        return complete_from(core, &peer, thread_id).await;
    }
    let has_cached_items: bool = core.state.reader.lock().conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM items WHERE thread_id=?1 LIMIT 1)",
        [thread_id],
        |row| row.get(0),
    )?;
    let free = peer.fetching.lock().contains(thread_id) || peer.syncing.try_lock().is_ok();
    if has_cached_items && !free {
        let _ = start_completion(core, &peer, thread_id, !copying);
        return Ok(());
    }
    let wait = if has_cached_items {
        cached_wait
    } else {
        empty_wait
    };
    let mut ended = start_completion(core, &peer, thread_id, false);
    if tokio::time::timeout(wait, ended.wait_for(|done| *done))
        .await
        .is_err()
        && !copying
    {
        let armed = if let Some(running) = peer.completing.lock().get_mut(thread_id) {
            running.notify_stale = true;
            true
        } else {
            false
        };
        if !armed && !peer.completion_failed.lock().contains_key(thread_id) {
            crate::peers::emit_transcript_stale(
                core,
                &peer.host,
                std::slice::from_ref(&thread_id.to_owned()),
            );
        }
    }
    Ok(())
}

pub(crate) struct Completion {
    ended: tokio::sync::watch::Receiver<bool>,
    again: bool,
    notify_stale: bool,
}

/// Starts a single-flight background completion for `thread_id` on `peer`,
/// respecting `COMPLETION_BACKOFF` after failures.
pub(crate) fn start_completion(
    core: &Core,
    peer: &std::sync::Arc<crate::peers::Peer>,
    thread_id: &str,
    notify_stale: bool,
) -> tokio::sync::watch::Receiver<bool> {
    start_completion_with_backoff(core, peer, thread_id, notify_stale, COMPLETION_BACKOFF)
}

pub(crate) fn start_completion_with_backoff(
    core: &Core,
    peer: &std::sync::Arc<crate::peers::Peer>,
    thread_id: &str,
    notify_stale: bool,
    backoff: std::time::Duration,
) -> tokio::sync::watch::Receiver<bool> {
    start_completion_attempt(core, peer, thread_id, notify_stale, backoff, 1)
}

fn start_completion_attempt(
    core: &Core,
    peer: &std::sync::Arc<crate::peers::Peer>,
    thread_id: &str,
    notify_stale: bool,
    backoff: std::time::Duration,
    attempt: u32,
) -> tokio::sync::watch::Receiver<bool> {
    let mut completing = peer.completing.lock();
    if let Some(running) = completing.get_mut(thread_id) {
        running.again = true;
        running.notify_stale |= notify_stale;
        return running.ended.clone();
    }
    if peer
        .completion_failed
        .lock()
        .get(thread_id)
        .is_some_and(|at| at.elapsed() < backoff)
    {
        return tokio::sync::watch::channel(true).1;
    }
    let (end, ended) = tokio::sync::watch::channel(false);
    completing.insert(
        thread_id.to_owned(),
        Completion {
            ended: ended.clone(),
            again: false,
            notify_stale,
        },
    );
    drop(completing);
    let (core, peer, thread_id) = (core.clone(), peer.clone(), thread_id.to_owned());
    core.runtime().clone().spawn(async move {
        loop {
            let failed = match complete_from(&core, &peer, &thread_id).await {
                Ok(()) => {
                    peer.completion_failed.lock().remove(&thread_id);
                    false
                }
                Err(error) => {
                    peer.completion_failed
                        .lock()
                        .insert(thread_id.clone(), std::time::Instant::now());
                    warn!(host = %peer.host, thread = %thread_id, error = %format!("{error:#}"), "completing a replica in the background");
                    true
                }
            };
            let notify = {
                let mut completing = peer.completing.lock();
                match completing.get_mut(&thread_id) {
                    Some(running) if running.again && !failed => {
                        running.again = false;
                        continue;
                    }
                    Some(running) => {
                        let notify = running.notify_stale && !failed;
                        completing.remove(&thread_id);
                        notify
                    }
                    None => false,
                }
            };
            if failed && attempt < COMPLETION_ATTEMPTS {
                let (core, peer, thread_id) = (core.clone(), peer.clone(), thread_id.clone());
                core.runtime().clone().spawn(async move {
                    tokio::time::sleep(backoff).await;
                    peer.completion_failed.lock().remove(&thread_id);
                    if let Some(current_peer) = incomplete_owner(&core, &thread_id).ok().flatten() {
                        current_peer.completion_failed.lock().remove(&thread_id);
                        drop(start_completion_attempt(
                            &core,
                            &current_peer,
                            &thread_id,
                            true,
                            backoff,
                            attempt + 1,
                        ));
                    } else if core
                        .state
                        .reader
                        .lock()
                        .replica_complete(&thread_id)
                        .unwrap_or(false)
                    {
                        crate::peers::emit_transcript_stale(
                            &core,
                            &peer.host,
                            std::slice::from_ref(&thread_id),
                        );
                    }
                });
            } else if notify && !copying_fork(&core, &thread_id) {
                crate::peers::emit_transcript_stale(
                    &core,
                    &peer.host,
                    std::slice::from_ref(&thread_id),
                );
            }
            break;
        }
        let _ = end.send(true);
    });
    ended
}

fn copying_fork(core: &Core, thread_id: &str) -> bool {
    core.state
        .reader
        .lock()
        .find_thread(thread_id)
        .ok()
        .flatten()
        .is_some_and(|thread| crate::fork::copying(&thread))
}

fn incomplete_owner(
    core: &Core,
    thread_id: &str,
) -> Result<Option<std::sync::Arc<crate::peers::Peer>>> {
    let host = {
        let store = core.state.store.lock();
        match store.thread(thread_id) {
            Ok(thread)
                if !store.owns(&thread)
                    && !thread.deleted
                    && !store.replica_complete(thread_id)? =>
            {
                thread.host
            }
            _ => return Ok(None),
        }
    };
    Ok(core
        .state
        .peers
        .get(&host)
        .filter(|peer| peer.session.connected() && !crate::peers::reads_through(core)))
}

async fn complete_from(
    core: &Core,
    peer: &std::sync::Arc<crate::peers::Peer>,
    thread_id: &str,
) -> Result<()> {
    let host = peer.host.clone();
    let peer = peer.clone();
    let fetching = std::time::Instant::now();
    let (one_at_a_time, mut ends, catch_up, generation, fetched) = loop {
        let one_at_a_time = peer.syncing.clone().lock_owned().await;
        let yield_at = {
            let mut slice = peer.fetch_slice.lock();
            match *slice {
                Some(at) if peer.tail_waiting() => at,
                _ => *slice.insert(tokio::time::Instant::now() + FETCH_SLICE),
            }
        };
        if core.state.store.lock().replica_complete(thread_id)? {
            return Ok(());
        }
        // Ends the fetch however this ends: cancelled (the window's call was
        // dropped during `fetch_items`), failed, or after the apply/drain task
        // finishes below.
        let ends = EndsFetch {
            peer: peer.clone(),
            thread_id: thread_id.to_owned(),
            armed: true,
        };
        let (catch_up, generation) = {
            let _held = peer.held.lock();
            peer.fetching.lock().insert(thread_id.to_owned());
            let store = core.state.store.lock();
            let catch_up = match store.replica_deferred(thread_id)? {
                Some(cu) if !cu.full() && cu.gone_after.is_some() => {
                    store.replica_refresh_deferred_catch_up(thread_id, cu)?
                }
                _ => store.replica_catch_up(thread_id)?,
            };
            (
                catch_up,
                peer.generation.load(std::sync::atomic::Ordering::Relaxed),
            )
        };
        let fetched = fetch(core, &peer, thread_id, &catch_up, Some(yield_at)).await;
        if fetched
            .as_ref()
            .is_err_and(|error| error.is::<YieldedToTail>())
        {
            debug!(%thread_id, "a whole transcript fetch let a waiting log pass go first");
            drop(ends);
            drop(one_at_a_time);
            continue;
        }
        break (one_at_a_time, ends, catch_up, generation, fetched);
    };
    let is_full = catch_up.full();
    if peer.generation.load(std::sync::atomic::Ordering::Relaxed) != generation {
        let mut held = peer.held.lock();
        peer.fetching.lock().remove(thread_id);
        ends.armed = false;
        let dropped = held.take_thread(thread_id).len();
        debug!(%thread_id, dropped, "a resync superseded a transcript fetch");
        return Ok(());
    }
    // Run apply + buffered-event replay inside a non-cancellable task that owns
    // both `peer.syncing` (`one_at_a_time`) and `EndsFetch`. Dropping the
    // caller's future (e.g. a disconnected window/peer read) can never drop
    // held events, clear `peer.fetching`, or release `peer.syncing` while
    // `apply_fetched` is still committing on the blocking pool.
    let task_core = core.clone();
    let task_peer = peer.clone();
    let task_host = host.clone();
    let task_tid = thread_id.to_owned();
    let finish = core.runtime().spawn(async move {
        let _one_at_a_time = one_at_a_time;
        let mut ends = ends;
        let raw_item_fence = fetched
            .as_ref()
            .ok()
            .and_then(|f| f.as_ref())
            .filter(|f| f.covers_all_changes())
            .and_then(|f| f.answer["emitSeq"].as_u64());
        let applied = match fetched {
            Ok(Some(fetched)) => {
                let apply_core = task_core.clone();
                let apply_peer = task_peer.clone();
                let apply_host = task_host.clone();
                let apply_tid = task_tid.clone();
                tokio::task::spawn_blocking(move || {
                    if apply_peer
                        .generation
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != generation
                    {
                        return Ok::<_, anyhow::Error>(None);
                    }
                    let items = apply_fetched(&apply_core, &apply_host, &fetched, &catch_up)?;
                    apply_core
                        .state
                        .store
                        .lock()
                        .replica_mark_complete(&apply_tid)?;
                    Ok(Some((items, fetched.bytes)))
                })
                .await
                .context("joining transcript fetch apply")?
            }
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        };
        // Only fence held item events when `apply_fetched` actually committed;
        // on apply failure keep held events intact so none are lost.
        let item_fence = if matches!(applied, Ok(Some(_))) {
            raw_item_fence
        } else {
            None
        };
        fn filter_item_fence(
            events: Vec<(String, Value)>,
            item_fence: Option<u64>,
        ) -> Vec<(String, Value)> {
            events
                .into_iter()
                .filter(|(event, payload)| {
                    // `complete_before_read` only fetches `items`, never
                    // `threads`, `tools`, `queue`, `retry`, or `threadDeleted`:
                    // only drop item-only events already included in
                    // `item_fence`.
                    !(event == "river-pilot-event"
                        && matches!(
                            payload["kind"].as_str(),
                            Some("item" | "reply" | "notification")
                        )
                        && item_fence.is_some_and(|fence| {
                            payload["emitSeq"]
                                .as_u64()
                                .is_some_and(|ev_seq| ev_seq <= fence)
                        }))
                })
                .collect()
        }
        // Drain bulk buffered events off `peer.held.lock()` while keeping
        // `thread_id` in `peer.fetching` so newer live events cannot jump
        // ahead, then atomically apply the final small tail and clear
        // `peer.fetching`.
        const MAX_OFF_LOCK_PASSES: usize = 8;
        const TAIL_LIMIT: usize = 32;
        enum DrainStep {
            Done,
            Superseded,
            Apply {
                batch: Vec<(String, Value)>,
                final_pass: bool,
            },
        }
        let mut superseded_fetch = false;
        for _ in 0..MAX_OFF_LOCK_PASSES {
            let step = {
                let mut held = task_peer.held.lock();
                if task_peer
                    .generation
                    .load(std::sync::atomic::Ordering::Relaxed)
                    != generation
                {
                    task_peer.fetching.lock().remove(&task_tid);
                    ends.armed = false;
                    let dropped = held.take_thread(&task_tid).len();
                    debug!(thread_id = %task_tid, dropped, "a resync superseded a transcript fetch");
                    DrainStep::Superseded
                } else {
                    let buffered = held.take_thread(&task_tid);
                    if buffered.is_empty() {
                        if let Some(fence) = item_fence {
                            task_peer.record_thread_item_fence(&task_tid, fence);
                        }
                        task_peer.fetching.lock().remove(&task_tid);
                        ends.armed = false;
                        DrainStep::Done
                    } else {
                        let final_pass = buffered.len() <= TAIL_LIMIT;
                        let filtered = filter_item_fence(buffered, item_fence);
                        if filtered.is_empty() && final_pass {
                            if let Some(fence) = item_fence {
                                task_peer.record_thread_item_fence(&task_tid, fence);
                            }
                            task_peer.fetching.lock().remove(&task_tid);
                            ends.armed = false;
                            DrainStep::Done
                        } else {
                            DrainStep::Apply {
                                batch: filtered,
                                final_pass,
                            }
                        }
                    }
                }
            };
            match step {
                DrainStep::Done => break,
                DrainStep::Superseded => {
                    superseded_fetch = true;
                    break;
                }
                DrainStep::Apply { batch, final_pass } => {
                    if !batch.is_empty() {
                        let apply_core = task_core.clone();
                        let apply_host = task_host.clone();
                        let apply_tid = task_tid.clone();
                        let results = tokio::task::spawn_blocking(move || {
                            apply_all(&apply_core, &apply_host, batch)
                        })
                        .await
                        .context("joining held transcript fetch events")?;
                        for (event, result) in results {
                            if let Err(error) = result {
                                warn!(thread_id = %apply_tid, event, error = %format!("{error:#}"), "applying an event held during a transcript fetch");
                            }
                        }
                    }
                    if final_pass {
                        break;
                    }
                }
            }
        }
        if superseded_fetch {
            return Ok(());
        }
        if ends.armed {
            let apply_core = task_core.clone();
            let apply_peer = task_peer.clone();
            let apply_host = task_host.clone();
            let apply_tid = task_tid.clone();
            let tail_superseded = tokio::task::spawn_blocking(move || {
                let mut held = apply_peer.held.lock();
                if apply_peer
                    .generation
                    .load(std::sync::atomic::Ordering::Relaxed)
                    != generation
                {
                    apply_peer.fetching.lock().remove(&apply_tid);
                    let dropped = held.take_thread(&apply_tid).len();
                    debug!(thread_id = %apply_tid, dropped, "a resync superseded a transcript fetch");
                    return true;
                }
                if let Some(fence) = item_fence {
                    apply_peer.record_thread_item_fence(&apply_tid, fence);
                }
                apply_peer.fetching.lock().remove(&apply_tid);
                let filtered = filter_item_fence(held.take_thread(&apply_tid), item_fence);
                for (event, result) in apply_all(&apply_core, &apply_host, filtered) {
                    if let Err(error) = result {
                        warn!(thread_id = %apply_tid, event, error = %format!("{error:#}"), "applying an event held during a transcript fetch");
                    }
                }
                false
            })
            .await
            .context("joining final transcript fetch tail")?;
            ends.armed = false;
            if tail_superseded {
                return Ok(());
            }
        }
        let Some((items, bytes)) = applied? else {
            return Ok(());
        };
        info!(
            host = %task_host,
            thread = %task_tid,
            full = is_full,
            items,
            bytes,
            ms = fetching.elapsed().as_millis(),
            "peer transcript completed before a read"
        );
        Ok(())
    });
    finish.await.context("joining transcript completion task")?
}

/// A transcript fetch `complete_before_read` began. Dropped while armed,
/// because the read was cancelled or failed before the fetch's own end, it
/// ends the fetch: the thread leaves `Peer::fetching`, so its events are no
/// longer held for a fetch that will never take them, and those held so far
/// are dropped. The thread's copy is not complete, so the next read fetches
/// them from its owner.
struct EndsFetch {
    peer: std::sync::Arc<crate::peers::Peer>,
    thread_id: String,
    armed: bool,
}

impl Drop for EndsFetch {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut held = self.peer.held.lock();
        self.peer.fetching.lock().remove(&self.thread_id);
        let dropped = held.take_thread(&self.thread_id).len();
        debug!(thread_id = %self.thread_id, dropped, "a transcript fetch ended before its answer");
    }
}

/// Applies the answer to `items_since_request`. A catch-up from the start
/// drops every row the answer does not carry. The app hears only of the
/// items it may hold a stale copy of: those this replica already had,
/// when the owner's copy differs. Everything new reaches it with the
/// resync that ends the sync.
pub fn apply_items(core: &Core, peer: &str, answer: &Value, catch_up: &CatchUp) -> Result<usize> {
    let thread_id = answer["threadId"]
        .as_str()
        .context("items_since answer names no thread")?;
    let items = answer["items"]
        .as_array()
        .context("items_since answer carries no items")?;
    let shared = crate::peers::is_shared_host(core, peer);
    let mut store = core.state.store.lock();
    let thread = store.thread(thread_id)?;
    if thread.host != peer {
        bail!("thread {thread_id} is not {peer}'s");
    }
    if thread.deleted {
        return Ok(0);
    }
    let items: Vec<Value> = if shared {
        items
            .iter()
            .filter(|item| nested_thread_id_valid(item, thread_id))
            .cloned()
            .collect()
    } else {
        items.clone()
    };
    let held = if catch_up.full() {
        store.replica_item_bodies(thread_id, None)?
    } else {
        let mut ids: Vec<String> = catch_up.refresh.clone();
        for item in &items {
            if let Some(id) = item["id"].as_str() {
                ids.push(id.to_owned());
            }
        }
        store.replica_item_bodies(thread_id, Some(&ids))?
    };
    store.replica_put_items(thread_id, &items, catch_up.full())?;
    let listed = |field: &str| -> Option<Vec<&str>> {
        Some(
            answer[field]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect(),
        )
    };
    let gone = match (listed("gone"), listed("ids"), answer["upTo"].as_i64()) {
        (Some(gone), _, _) => Some(store.replica_delete_items(thread_id, &gone)?),
        (None, Some(ids), Some(up_to)) => Some(store.replica_retain_items(thread_id, &ids, up_to)?),
        _ => None,
    };
    if let (Some(_), Some(generation), Some(through)) = (
        &gone,
        answer["changeGeneration"].as_str(),
        answer["goneThrough"].as_i64(),
    ) {
        store.conn.execute(
            "INSERT INTO replica_gone(thread_id,generation,seq) VALUES(?1,?2,?3)
                ON CONFLICT(thread_id) DO UPDATE SET generation=excluded.generation, seq=excluded.seq",
            params![thread_id, generation, through],
        )?;
        // What this answer settled: the items it carries, those it was asked to confirm, and with `ids` every item up to `upTo`.
        let settled: Vec<&str> = items
            .iter()
            .filter_map(|item| item["id"].as_str())
            .chain(catch_up.confirm.iter().map(String::as_str))
            .collect();
        let up_to = listed("gone").map_or(answer["upTo"].as_i64(), |_| None);
        store.conn.execute(
            "DELETE FROM replica_gone_unconfirmed WHERE thread_id=?1 AND (
                id IN (SELECT value FROM json_each(?2))
                OR id NOT IN (SELECT id FROM items WHERE thread_id=?1 AND seq>coalesce(?3,-1)))",
            params![thread_id, serde_json::to_string(&settled)?, up_to],
        )?;
    }
    if let Some(gone) = gone.filter(|gone| !gone.is_empty()) {
        debug!(%thread_id, %peer, gone = gone.len(), "dropped items the owner discarded while this end was away");
        core.emit_from(
            peer,
            "river-pilot-event",
            json!({"kind":"retry","threadId":thread_id,"discarded":gone,"retry":thread.retry}),
        )?;
    }
    drop(store);
    for item in items.iter().filter(|item| {
        item["id"]
            .as_str()
            .and_then(|id| held.get(id))
            .is_some_and(|before| before != *item)
    }) {
        core.emit_from(
            peer,
            "river-pilot-event",
            json!({"kind":"item","threadId":thread_id,"item":item}),
        )?;
    }
    Ok(items.len())
}
