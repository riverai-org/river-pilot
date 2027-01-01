//! An app's data connection in tail mode: the change log in batches after
//! the app's cursor, the newest copy of each running item on the live
//! lane, and the few events that are not rows. Nothing here is a snapshot
//! and nothing resyncs: a reconnect resumes from the cursor.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, error, warn};

use super::{
    delta::Encoder,
    serve::{data_line, data_line_plain},
    wire::{DataMsg, Line, encode},
};
use crate::{
    app::Core,
    log::{self, Limits, Scope, Seq},
    session::REFUSED,
};

/// The capability an app says hello with to be served the log.
pub const TAIL: &str = "tail";
/// The capability an app says hello with to be served the `turns` rows of
/// this host's threads in its tail: its window paints a thread from them.
pub const TURNS: &str = "turns";

const BATCH: Limits = Limits {
    rows: 512,
    bytes: 256 * 1024,
};

/// Events an app still takes as events: state that is not in a table, and
/// the needs, repo URLs and link states merged across peers. A peer's
/// threads reach the app as they did before it tailed rows: its
/// `river-pilot-event` and `river-pilot-changed`, streaming items as deltas, while the
/// app's rows are this host's own and every warp, replicated ones included.
/// A peer whose log this daemon tails (`peers::tails`) is no different
/// here: each row its log brings is written to the replica as the runtime
/// event that says the same, and re-emitted as one.
pub(crate) const PASSED: &[&str] = &[
    "river-pilot-hosts",
    "river-pilot-peer-synced",
    crate::peers::TRANSCRIPT_STALE,
    "river-pilot-needs-human",
    "river-pilot-repo-urls",
    "river-pilot-config",
    "river-pilot-extension-metadata",
    "river-pilot-phones",
    "river-pilot-error",
    "river-pilot-notices",
    crate::warp_budget::EVENT,
    crate::provider_billing::VERSION_EVENT,
    "river-pilot-chatgpt",
    "river-pilot-sign-in",
    crate::linked_sign_in::EVENT,
    crate::host_install::EVENT,
    crate::peers::HOST_MODELS_CHANGED,
    "river-pilot-open-document",
    "river-pilot-open-project",
    "river-pilot-file-action",
    "file-changed",
    "river-pilot-daily",
    "river-pilot-memory",
    "river-pilot-activity",
    crate::artifact_shares::EVENT,
    crate::team_sharing::EVENT,
    REFUSED,
];

/// Of `PASSED`, the events whose newest copy replaces every older one.
pub(crate) const LATEST: &[&str] = &[
    "river-pilot-hosts",
    "river-pilot-needs-human",
    "river-pilot-notices",
    crate::warp_budget::EVENT,
    crate::provider_billing::VERSION_EVENT,
    "river-pilot-repo-urls",
    "river-pilot-config",
    "river-pilot-extension-metadata",
    "river-pilot-phones",
    "river-pilot-chatgpt",
    "river-pilot-activity",
    crate::linked_sign_in::EVENT,
];

/// What an app holds as rows, `(table, which rows)`: what its sidebar and
/// open items read. Transcripts load by page; other views are calls an
/// entry for their table invalidates.
const APP_ROWS: &[(&str, &str)] = &[
    ("threads", "1"),
    ("warps", "1"),
    ("queued_messages", "1"),
    ("peer_inbox", "consumed=0"),
    ("items", log::OPEN_ITEM),
];

/// The rows an app bootstraps from (`Request::Rows`).
pub async fn rows(core: &Core) -> Result<Value> {
    let reading = core.clone();
    core.runtime()
        .spawn_blocking(move || {
            let mut batch =
                log::bootstrap(&reading.state.reader.lock().conn, APP_ROWS, Scope::Owned)?;
            crate::client_view::rows(&mut batch)?;
            Ok(serde_json::to_value(batch)?)
        })
        .await
        .context("joining the rows an app bootstraps from")?
}

pub async fn views(core: &Core) -> Result<Value> {
    views_for(core, true).await
}

pub(crate) async fn views_for(core: &Core, include_hosted: bool) -> Result<Value> {
    let reading = core.clone();
    core.runtime()
        .spawn_blocking(move || {
            let discards =
                crate::peers::older_hosts(&reading, crate::link::CLOSE_IF_UNTITLED)?.is_empty();
            let (outstanding, closable, live_ids) = {
                let reader = reading.state.reader.lock();
                let threads = reader.threads()?;
                let mut closable: Vec<String> =
                    reader.closable_ids(&threads)?.into_iter().collect();
                closable.sort();
                let live_ids: HashSet<String> =
                    threads.into_iter().filter(|t| !t.deleted).map(|t| t.id).collect();
                (reader.outstanding_requests()?, closable, live_ids)
            };
            let hosted: Vec<Value> = if include_hosted && !reading.state.peers.is_shared() {
                crate::team_sharing::current_hosted_waits(&reading)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|w| w["callerId"].as_str().is_some_and(|id| live_ids.contains(id)))
                    .collect()
            } else {
                Vec::new()
            };
            Ok(json!({"outstandingRequests": outstanding, "hostedRequests": hosted, "closable": closable, "discards": discards}))
        })
        .await
        .context("joining the views an app derives")?
}

#[derive(Deserialize)]
struct Broadcast<'a> {
    event: Option<String>,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
    platform: Option<String>,
    /// The peer whose frame this daemon re-emitted.
    from: Option<String>,
}

/// Where an app's rows stand: a seq in one store generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub after: Seq,
    pub generation: String,
}

/// Feeds one app data connection until `frames` closes. `cursor` carries
/// each `Tail` the app sends; nothing is read before the first. With
/// `turns`, the tail carries `turns` rows (`TURNS`).
#[allow(clippy::too_many_arguments)]
pub async fn feed(
    core: Core,
    mut cursor: watch::Receiver<Option<Cursor>>,
    mut events: broadcast::Receiver<Arc<str>>,
    frames: mpsc::Sender<Arc<str>>,
    turns: bool,
    skip_fork_items: bool,
    delta_rev: bool,
    delta_tool: bool,
    stale_reset: bool,
    shared_client: bool,
) -> Result<()> {
    let mut out = Outgoing::default();
    let mut live = Live::default();
    let mut totals = Totals::default();
    let mut peers = Encoder::new(delta_rev, delta_tool);
    let host = core.state.host.clone();
    let mut at: Option<Cursor> = cursor.borrow_and_update().clone();
    let mut pre_batch: Option<Arc<str>> = None;
    let mut batch: Option<Arc<str>> = None;
    let mut stale = at.is_some();
    let mut wake = Box::pin(log::COMMITTED.notified());
    loop {
        if stale
            && pre_batch.is_none()
            && batch.is_none()
            && let Some(from) = at.clone()
        {
            wake = Box::pin(log::COMMITTED.notified());
            wake.as_mut().enable();
            stale = false;
            match read(&core, from.clone(), turns, skip_fork_items, stale_reset).await? {
                Read::Batch(next, _) if next.through == from.after => {}
                Read::Batch(next, forks) if next.entries.is_empty() && forks.is_empty() => {
                    at = Some(Cursor {
                        after: next.through,
                        generation: from.generation,
                    });
                    stale = true;
                    continue;
                }
                Read::Batch(next, forks) => {
                    // A frame sent before these rows committed waits in
                    // `events` by now. Take it first, so a row that shows
                    // its item finished drops the live copy the frame
                    // carries instead of the frame bringing it back.
                    loop {
                        match events.try_recv() {
                            Ok(line) => {
                                if super::serve::allow_platform_frame(
                                    core.state.peers.is_shared(),
                                    &line,
                                ) && super::serve::allow_share_event(shared_client, &line)
                                    && super::serve::allow_host_only_module_event(
                                        core.state.peers.is_shared(),
                                        shared_client,
                                        &line,
                                    )
                                {
                                    hear(
                                        &line,
                                        &host,
                                        stale_reset,
                                        &mut out,
                                        &mut live,
                                        &mut totals,
                                        &mut peers,
                                    )?;
                                }
                            }
                            Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                                return Err(lagged(missed));
                            }
                            Err(
                                broadcast::error::TryRecvError::Empty
                                | broadcast::error::TryRecvError::Closed,
                            ) => break,
                        }
                    }
                    // Deliver `TRANSCRIPT_STALE` strictly before `batch` so the
                    // client never advances its persisted resume cursor past a
                    // completed fork without having received the invalidation.
                    if !forks.is_empty() {
                        pre_batch = Some(
                            encode(&Line::Msg(DataMsg::Event {
                                name: crate::peers::TRANSCRIPT_STALE.into(),
                                payload: serde_json::value::to_raw_value(&json!({
                                    "host": host,
                                    "threads": forks.all(),
                                    "inherited": forks.inherited,
                                }))
                                .expect("a JSON object encodes"),
                            }))
                            .into(),
                        );
                    }
                    live.behind(&next);
                    at = Some(Cursor {
                        after: next.through,
                        generation: from.generation,
                    });
                    if !next.entries.is_empty() {
                        batch = Some(encode(&Line::Msg(DataMsg::Batch(next))).into());
                    }
                    stale = true;
                }
                Read::Rebase => {
                    warn!(
                        after = from.after.0,
                        generation = from.generation,
                        "an app's tail cursor names another store or entries no longer kept; it bootstraps again"
                    );
                    batch = Some(encode(&Line::Msg(DataMsg::Rebase)).into());
                    at = None;
                }
            }
        }
        let ready = out.ready() || pre_batch.is_some() || batch.is_some() || live.dirty();
        let due = out.due();
        tokio::select! {
            biased;
            permit = frames.reserve(), if ready => {
                let Ok(permit) = permit else { return Ok(()) };
                if let Some(line) = pre_batch
                    .take()
                    .or_else(|| batch.take())
                    .or_else(|| live.next_line())
                    .or_else(|| out.pop())
                {
                    permit.send(line);
                }
            }
            received = events.recv() => match received {
                Ok(line) => {
                    if super::serve::allow_platform_frame(core.state.peers.is_shared(), &line)
                        && super::serve::allow_share_event(shared_client, &line)
                        && super::serve::allow_host_only_module_event(
                            core.state.peers.is_shared(),
                            shared_client,
                            &line,
                        )
                    {
                        let queued = out.queue.len();
                        hear(
                            &line,
                            &host,
                            stale_reset,
                            &mut out,
                            &mut live,
                            &mut totals,
                            &mut peers,
                        )?;
                        stale |= at.is_some() && out.queue.len() > queued;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => return Err(lagged(missed)),
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            },
            changed = cursor.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                at = cursor.borrow_and_update().clone();
                pre_batch = None;
                batch = None;
                stale = at.is_some();
                live = Live::default();
            }
            () = wake.as_mut(), if !stale && at.is_some() => stale = true,
            () = tokio::time::sleep_until(due.unwrap_or_else(Instant::now).into()), if due.is_some() && !ready => {}
        }
    }
}

/// `take`, failing once the app has left more events unread than it may.
#[allow(clippy::too_many_arguments)]
fn hear(
    line: &str,
    host: &str,
    stale_reset: bool,
    out: &mut Outgoing,
    live: &mut Live,
    totals: &mut Totals,
    peers: &mut Encoder,
) -> Result<()> {
    take(line, host, stale_reset, out, live, totals, peers);
    if out.overflowed() {
        bail!(
            "an app's tail held {QUEUED} events it could not send; its connection closes so the app reconnects and reloads"
        );
    }
    Ok(())
}

fn lagged(missed: u64) -> anyhow::Error {
    anyhow::anyhow!(
        "an app's tail missed {missed} broadcast frames; its connection closes so the app reconnects and reloads"
    )
}

enum Read {
    Batch(log::Batch, StaleForks),
    Rebase,
}

async fn read(
    core: &Core,
    from: Cursor,
    turns: bool,
    skip_fork_items: bool,
    stale_reset: bool,
) -> Result<Read> {
    let reading = core.clone();
    core.runtime()
        .spawn_blocking(move || {
            let reader = reading.state.reader.lock();
            // Asked after the read: entries that went between the two would cut the batch short unseen.
            let batch = app_batch_for(&reader.conn, from.after, turns, skip_fork_items)?;
            let head = log::head(&reader.conn)?;
            if !log::holds(&reader.conn, &from.generation, from.after.0, head.0)? {
                return Ok(Read::Rebase);
            }
            let stale = stale_forks_in_batch(&reader.conn, &batch, from.after, skip_fork_items)?;
            // Older desktop windows without `TRANSCRIPT_STALE_RESET` preserve
            // overlapping older cached pages on `river-pilot-transcript-stale`,
            // so fall back to `Rebase` (`transcripts.reset()`) whenever an
            // inherited fork prefix changed or lost authorization.
            if !stale_reset && !stale.inherited.is_empty() {
                return Ok(Read::Rebase);
            }
            Ok(Read::Batch(batch, stale))
        })
        .await
        .context("joining a tail read")?
}

/// Fork thread IDs whose open desktop transcript cache must reload for one
/// window-tail batch, split between normal fork-copy completions and
/// inherited-prefix invalidations so older windows without
/// `TRANSCRIPT_STALE_RESET` fall back to `DataMsg::Rebase`.
pub(crate) struct StaleForks {
    pub(crate) copy_completed: Vec<String>,
    pub(crate) inherited: Vec<String>,
}

impl StaleForks {
    fn is_empty(&self) -> bool {
        self.copy_completed.is_empty() && self.inherited.is_empty()
    }

    fn all(&self) -> Vec<&String> {
        self.copy_completed
            .iter()
            .chain(
                self.inherited
                    .iter()
                    .filter(|id| !self.copy_completed.contains(id)),
            )
            .collect()
    }
}

pub(crate) fn stale_forks_in_batch(
    conn: &Connection,
    batch: &log::Batch,
    after: Seq,
    skip_fork_items: bool,
) -> Result<StaleForks> {
    let mut copy_completed: Vec<String> = Vec::new();
    let mut seen_copy: std::collections::HashSet<String> = std::collections::HashSet::new();
    if skip_fork_items && batch.through > after {
        let mut stmt = conn.prepare_cached(
            "SELECT thread_id FROM fork_copy_log
             WHERE through>?1 AND through<=?2 AND through<?3
             ORDER BY through, thread_id",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![after.0, batch.through.0, i64::MAX],
            |row| row.get::<_, String>(0),
        )?;
        for row in rows {
            let id = row?;
            if seen_copy.insert(id.clone()) {
                copy_completed.push(id);
            }
        }
    }
    let mut inherited: Vec<String> = Vec::new();
    let mut seen_inherited: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut push_inherited = |id: String| {
        if seen_inherited.insert(id.clone()) {
            inherited.push(id);
        }
    };
    if batch.through > after {
        for tid in crate::fork::inheritance_cleared_in_range_conn(conn, after.0, batch.through.0)? {
            push_inherited(tid);
        }
    }
    let mut item_seeds: Vec<String> = Vec::new();
    for entry in &batch.entries {
        if entry.tbl == "items"
            && let Some(tid) = &entry.thread
        {
            item_seeds.push(tid.clone());
        }
    }
    if !item_seeds.is_empty() && batch.through > after {
        for dep_id in crate::fork::affected_forks_for_ancestor_items_conn(
            conn,
            item_seeds,
            after.0,
            batch.through.0,
        )? {
            push_inherited(dep_id);
        }
    }
    Ok(StaleForks {
        copy_completed,
        inherited,
    })
}

/// The next batch of an app's tail, with `turns` rows when it holds them.
#[cfg(test)]
pub(crate) fn app_batch(conn: &Connection, after: Seq, turns: bool) -> Result<log::Batch> {
    app_batch_for(conn, after, turns, true)
}

fn app_batch_for(
    conn: &Connection,
    after: Seq,
    turns: bool,
    skip_fork_items: bool,
) -> Result<log::Batch> {
    let mut batch = log::tail_batch(
        conn,
        after,
        Scope::Window {
            turns,
            skip_fork_items,
        },
        BATCH,
    )?;
    crate::client_view::rows(&mut batch)?;
    Ok(batch)
}

#[allow(clippy::too_many_arguments)]
fn take(
    line: &str,
    host: &str,
    stale_reset: bool,
    out: &mut Outgoing,
    live: &mut Live,
    totals: &mut Totals,
    peers: &mut Encoder,
) {
    let Ok(frame) = serde_json::from_str::<Broadcast>(line) else {
        warn!("an undecodable broadcast frame");
        return;
    };
    if frame.platform.is_some() {
        if let Some(line) = data_line_plain(line) {
            out.push(None, line);
        }
        return;
    }
    let Some(event) = frame.event else {
        return;
    };
    // An event without data, such as `river-pilot-daily`, has a `null` payload,
    // which an `Option` reads as absent.
    let payload = frame.payload.unwrap_or(RawValue::NULL);
    let shown = crate::client_view::line(line);
    let shown = shown.as_deref().unwrap_or(line);
    if frame.from.is_some() && matches!(event.as_str(), "river-pilot-event" | "river-pilot-changed")
    {
        if let Some(line) = data_line(peers, shown) {
            out.push(None, line);
        }
        return;
    }
    if event == "river-pilot-event" {
        if about_a_peer_thread(payload, host)
            && let Some(line) = data_line(peers, shown)
        {
            out.push(None, line);
        }
        if totals.edit(payload) {
            out.push(Some(ACTIVITY.to_owned()), totals.line());
        }
        live.event(payload);
        return;
    }
    if event == ACTIVITY {
        totals.reset(payload);
        out.push(Some(ACTIVITY.to_owned()), totals.line());
        return;
    }
    // The repository URLs `repo_urls::publish` sends peers are not a window's,
    // and a host's phones status, Needs-you notices, and module-declared
    // host-only events are its own, never a peer's.
    let module_host_only = crate::modules::is_host_only_latest_event(&event);
    if (!PASSED.contains(&event.as_str()) && !module_host_only)
        || (event == crate::repo_urls::EVENT && frame.from.is_none())
        || ((module_host_only
            || matches!(
                event.as_str(),
                "river-pilot-phones"
                    | "river-pilot-notices"
                    | crate::warp_budget::EVENT
                    | crate::provider_billing::VERSION_EVENT
            ))
            && frame.from.is_some())
    {
        return;
    }
    // Older desktop windows without `TRANSCRIPT_STALE_RESET` preserve
    // overlapping older cached pages on `river-pilot-transcript-stale`, so
    // translate forwarded stale notices (including remote hub invalidations)
    // into `DataMsg::Rebase` (`transcripts.reset()`).
    if event == crate::peers::TRANSCRIPT_STALE && !stale_reset {
        out.push(None, encode(&Line::Msg(DataMsg::Rebase)).into());
        return;
    }
    if let Some(line) = data_line_plain(line) {
        let key = (LATEST.contains(&event.as_str()) || module_host_only).then_some(event);
        out.push(key, line);
    }
}

const ACTIVITY: &str = "river-pilot-activity";

#[derive(Deserialize)]
struct ThreadHost<'a> {
    #[serde(borrow)]
    thread: Option<HostOf<'a>>,
}

#[derive(Deserialize)]
struct HostOf<'a> {
    #[serde(borrow)]
    host: Option<&'a str>,
}

/// This host's change to a thread another host owns, such as its unread
/// flag or its place here: that thread's rows are not this app's, so the
/// change goes as the event.
fn about_a_peer_thread(payload: &RawValue, host: &str) -> bool {
    serde_json::from_str::<ThreadHost>(payload.get()).is_ok_and(|event| {
        event
            .thread
            .and_then(|thread| thread.host)
            .is_some_and(|owner| owner != host)
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edit {
    thread_id: String,
    activity: Option<Value>,
}

/// Every thread's edit totals as this connection last heard them. The
/// daemon adds a thread's totals to an edit event after it is stored and
/// sends the whole map when an app asks for a snapshot; the window always
/// gets the whole map and replaces what it holds, so order never matters.
#[derive(Default)]
struct Totals {
    threads: serde_json::Map<String, Value>,
    edited: HashSet<String>,
}

impl Totals {
    fn edit(&mut self, payload: &RawValue) -> bool {
        let Ok(Edit {
            thread_id,
            activity: Some(activity),
        }) = serde_json::from_str::<Edit>(payload.get())
        else {
            return false;
        };
        self.edited.insert(thread_id.clone());
        self.threads.insert(thread_id, activity);
        true
    }

    /// The daemon's whole map, read from the store; a thread edited since
    /// this connection opened keeps the newer totals its edit carried.
    fn reset(&mut self, payload: &RawValue) {
        let Ok(whole) = serde_json::from_str::<serde_json::Map<String, Value>>(payload.get())
        else {
            warn!("an undecodable river-pilot-activity map");
            return;
        };
        let edited: Vec<(String, Value)> = self
            .threads
            .iter()
            .filter(|(thread, _)| self.edited.contains(*thread))
            .map(|(thread, activity)| (thread.clone(), activity.clone()))
            .collect();
        self.threads = whole;
        self.threads.extend(edited);
    }

    fn line(&self) -> Arc<str> {
        encode(&Line::Msg(DataMsg::Event {
            name: ACTIVITY.into(),
            payload: serde_json::value::to_raw_value(&self.threads).expect("a JSON map encodes"),
        }))
        .into()
    }
}

/// Passed events and platform frames waiting for the window: in order,
/// each after the rows committed before it. A `LATEST` event goes at once when none went in
/// the last `SETTLE`; within it only the newest copy is held, and goes when
/// `SETTLE` has passed, so a burst sends at most two.
#[derive(Default)]
pub struct Outgoing {
    queue: VecDeque<Arc<str>>,
    overflowed: bool,
    held: HashMap<String, (Instant, Arc<str>)>,
    sent: HashMap<String, Instant>,
}

pub(crate) const SETTLE: Duration = Duration::from_millis(100);

/// The most events one app connection holds while the app is not reading.
pub const QUEUED: usize = 4096;

impl Outgoing {
    pub fn push(&mut self, latest: Option<String>, line: Arc<str>) {
        let Some(name) = latest else {
            self.enqueue(line);
            return;
        };
        let now = Instant::now();
        if let Some((_, held)) = self.held.get_mut(&name) {
            *held = line;
            return;
        }
        match self.sent.get(&name).map(|sent| *sent + SETTLE) {
            Some(due) if due > now => {
                self.held.insert(name, (due, line));
            }
            _ => {
                self.sent.insert(name, now);
                self.enqueue(line);
            }
        }
    }

    fn enqueue(&mut self, line: Arc<str>) {
        if self.queue.len() >= QUEUED {
            self.overflowed = true;
            return;
        }
        self.queue.push_back(line);
    }

    /// Whether a frame was dropped because `QUEUED` were waiting.
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    pub fn pop(&mut self) -> Option<Arc<str>> {
        if let Some(line) = self.queue.pop_front() {
            return Some(line);
        }
        let now = Instant::now();
        let name = self
            .held
            .iter()
            .find(|(_, (due, _))| now >= *due)
            .map(|(name, _)| name.clone())?;
        self.sent.insert(name.clone(), now);
        self.held.remove(&name).map(|(_, line)| line)
    }

    fn ready(&self) -> bool {
        let now = Instant::now();
        !self.queue.is_empty() || self.held.values().any(|(due, _)| now >= *due)
    }

    /// When the soonest held `LATEST` event is due.
    fn due(&self) -> Option<Instant> {
        self.held.values().map(|(due, _)| *due).min()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    thread_id: String,
    item: Option<Value>,
    status: Option<String>,
    #[serde(default)]
    discarded: Vec<String>,
}

/// The newest copy of every running item, and what this connection last
/// carried of each. Starts empty on every connection, so the first frame
/// of an item is whole.
#[derive(Default)]
pub struct Live {
    slots: HashMap<(String, String), Slot>,
    dirty: VecDeque<(String, String)>,
}

struct Slot {
    latest: Value,
    sent: Option<Value>,
}

impl Live {
    pub fn event(&mut self, payload: &RawValue) {
        let Ok(head) = serde_json::from_str::<Head>(payload.get()) else {
            return;
        };
        let thread = head.thread_id;
        match head.kind.as_str() {
            "item" | "notification" => {
                let Some(item) = head.item else { return };
                let Some(id) = item["id"].as_str().map(str::to_owned) else {
                    return;
                };
                let key = (thread, id);
                if item["state"] != "running" {
                    self.slots.remove(&key);
                    return;
                }
                match self.slots.get_mut(&key) {
                    Some(slot) => slot.latest = item,
                    None => {
                        self.slots.insert(
                            key.clone(),
                            Slot {
                                latest: item,
                                sent: None,
                            },
                        );
                    }
                }
                if !self.dirty.contains(&key) {
                    self.dirty.push_back(key);
                }
            }
            "threadDeleted" => self.slots.retain(|(owner, _), _| *owner != thread),
            "retry" => {
                for id in head.discarded {
                    self.slots.remove(&(thread.clone(), id));
                }
            }
            _ => {
                if head.status.is_some_and(|status| {
                    !matches!(status.as_str(), "running" | "waiting" | "delegating")
                }) {
                    self.slots.retain(|(owner, _), _| *owner != thread);
                }
            }
        }
    }

    /// A batch about to go carries rows for running items: one no longer
    /// running needs no live frame after it, and one still running gets its
    /// newest copy whole after it, since the row may be older than the text
    /// this connection already sent.
    pub fn behind(&mut self, batch: &log::Batch) {
        for entry in batch.entries.iter().filter(|entry| entry.tbl == "items") {
            let Ok(key) = serde_json::from_str::<(String, String)>(&entry.key) else {
                continue;
            };
            let running = entry.row.as_ref().is_some_and(|row| {
                serde_json::from_str::<Value>(row.get())
                    .is_ok_and(|row| row["body"]["state"] == "running")
            });
            if !running {
                self.slots.remove(&key);
            } else if let Some(slot) = self.slots.get_mut(&key) {
                slot.sent = None;
                if !self.dirty.contains(&key) {
                    self.dirty.push_back(key);
                }
            }
        }
    }

    pub fn dirty(&mut self) -> bool {
        let slots = &self.slots;
        self.dirty.retain(|key| slots.contains_key(key));
        !self.dirty.is_empty()
    }

    /// The next running item's frame: what its text gained since the copy
    /// this connection carried, or the whole item when anything else
    /// changed.
    pub fn next_line(&mut self) -> Option<Arc<str>> {
        while let Some(key) = self.dirty.pop_front() {
            let Some(slot) = self.slots.get_mut(&key) else {
                continue;
            };
            let msg = live_msg(&key, slot.sent.as_ref(), &slot.latest);
            slot.sent = Some(slot.latest.clone());
            return Some(encode(&Line::Msg(msg)).into());
        }
        None
    }
}

fn same_except_text_and_rev(a: &Value, b: &Value) -> bool {
    let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
        return a == b;
    };
    let mut a_count = 0usize;
    for (key, value) in a {
        if key == "text" || key == "rev" {
            continue;
        }
        a_count += 1;
        if b.get(key) != Some(value) {
            return false;
        }
    }
    let b_count = b
        .keys()
        .filter(|key| *key != "text" && *key != "rev")
        .count();
    a_count == b_count
}

fn live_msg((thread, item): &(String, String), sent: Option<&Value>, latest: &Value) -> DataMsg {
    if let Some(sent) = sent
        && let (Some(before), Some(after)) = (sent["text"].as_str(), latest["text"].as_str())
        && after.starts_with(before)
        && same_except_text_and_rev(sent, latest)
    {
        return DataMsg::Live {
            thread: thread.clone(),
            item: item.clone(),
            from: before.len() as u64,
            append: after[before.len()..].to_owned(),
            whole: None,
            rev: latest["rev"].as_u64(),
        };
    }
    DataMsg::Live {
        thread: thread.clone(),
        item: item.clone(),
        from: 0,
        append: String::new(),
        whole: serde_json::value::to_raw_value(latest)
            .inspect_err(|error| debug!(%error, "encoding a running item"))
            .ok(),
        rev: None,
    }
}

/// The receiving end of the live lane: rebuilds each running item from
/// whole frames and appends. Lives as long as one data connection.
#[derive(Default)]
pub struct Rebuilt {
    items: HashMap<(String, String), Value>,
}

impl Rebuilt {
    /// The whole item a `Live` frame stands for, or `None` after logging a
    /// frame that does not extend the copy held here.
    pub fn apply(
        &mut self,
        thread: String,
        item: String,
        from: u64,
        append: String,
        whole: Option<Box<RawValue>>,
        rev: Option<u64>,
    ) -> Option<Value> {
        let key = (thread, item);
        if let Some(whole) = whole {
            let value: Value = match serde_json::from_str(whole.get()) {
                Ok(value) => value,
                Err(error) => {
                    error!(%error, thread = key.0, item = key.1, "an undecodable live item");
                    return None;
                }
            };
            self.items.insert(key, value.clone());
            return Some(value);
        }
        let Some(held) = self.items.get_mut(&key) else {
            error!(
                thread = key.0,
                item = key.1,
                from,
                "a live append for an item this connection never carried whole"
            );
            return None;
        };
        let held_len = held["text"].as_str().map_or(0, str::len);
        if held_len as u64 != from {
            error!(
                thread = key.0,
                item = key.1,
                from,
                held = held_len,
                "a live append that does not extend the held text"
            );
            return None;
        }
        if let Some(Value::String(text)) = held.get_mut("text") {
            text.push_str(&append);
        } else {
            held["text"] = Value::String(append);
        }
        if let Some(rev) = rev {
            held["rev"] = rev.into();
        }
        Some(held.clone())
    }
}

impl Rebuilt {
    /// Forgets the items a batch shows finished or gone.
    pub fn settle(&mut self, batch: &log::Batch) {
        for entry in batch.entries.iter().filter(|entry| entry.tbl == "items") {
            let running = entry.row.as_ref().is_some_and(|row| {
                serde_json::from_str::<Value>(row.get())
                    .is_ok_and(|row| row["body"]["state"] == "running")
            });
            if running {
                continue;
            }
            if let Ok((thread, item)) = serde_json::from_str::<(String, String)>(&entry.key) {
                self.items.remove(&(thread, item));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passed(frame: &str) -> Vec<Arc<str>> {
        let mut out = Outgoing::default();
        take(
            frame,
            "mac",
            true,
            &mut out,
            &mut Live::default(),
            &mut Totals::default(),
            &mut Encoder::default(),
        );
        std::iter::from_fn(|| out.pop()).collect()
    }

    #[test]
    fn an_event_with_a_null_payload_still_reaches_the_app() {
        for event in ["river-pilot-daily", "river-pilot-chatgpt"] {
            let lines = passed(&format!(r#"{{"event":"{event}","payload":null}}"#));
            assert_eq!(lines.len(), 1, "{event} was dropped");
            assert!(lines[0].contains(event));
        }
    }

    #[test]
    fn an_event_this_host_does_not_pass_is_still_dropped() {
        assert!(passed(r#"{"event":"river-pilot-unknown","payload":null}"#).is_empty());
    }

    #[test]
    fn an_app_takes_the_repository_urls_for_windows_and_not_the_map_for_peers() {
        let urls = r#""payload":{"t":"https://github.com/o/a"}"#;
        assert!(passed(&format!(r#"{{"event":"river-pilot-repo-urls",{urls}}}"#)).is_empty());
        for from in ["mac", "vm"] {
            let frame = format!(r#"{{"event":"river-pilot-repo-urls",{urls},"from":"{from}"}}"#);
            assert_eq!(passed(&frame).len(), 1, "{frame}");
        }
    }

    #[test]
    fn a_new_revision_of_running_text_still_goes_as_an_append_and_carries_its_rev() {
        let key = ("thread".to_owned(), "item".to_owned());
        let sent = json!({"id":"item","state":"running","text":"he","rev":7});
        let latest = json!({"id":"item","state":"running","text":"hello","rev":9});
        let DataMsg::Live {
            thread,
            item,
            from,
            append,
            whole,
            rev,
        } = live_msg(&key, Some(&sent), &latest)
        else {
            panic!("a running item goes on the live lane");
        };
        assert_eq!(
            (from, append.as_str(), whole.is_none(), rev),
            (2, "llo", true, Some(9))
        );
        let mut rebuilt = Rebuilt::default();
        rebuilt.apply(
            thread.clone(),
            item.clone(),
            0,
            String::new(),
            serde_json::value::to_raw_value(&sent).ok(),
            None,
        );
        let held = rebuilt
            .apply(thread, item, from, append, whole, rev)
            .expect("the append extends the held text");
        assert_eq!((&held["text"], &held["rev"]), (&json!("hello"), &json!(9)));
    }

    #[test]
    fn live_msg_sends_whole_item_when_metadata_other_than_text_or_rev_changes() {
        let key = ("thread".to_owned(), "item".to_owned());
        let base = json!({"id":"item","state":"running","text":"he","rev":1});
        for changed in [
            json!({"id":"item","state":"running","text":"hello","rev":2,"phase":"final_answer"}),
            json!({"id":"item","text":"hello","rev":2}),
            json!({"id":"item","state":"complete","text":"hello","rev":2}),
        ] {
            let DataMsg::Live { whole, .. } = live_msg(&key, Some(&base), &changed) else {
                panic!("expected DataMsg::Live");
            };
            assert!(
                whole.is_some(),
                "metadata change must emit a whole frame: {changed}"
            );
        }
        assert!(same_except_text_and_rev(
            &json!({"id":"item","state":"running","text":"a","rev":1}),
            &json!({"id":"item","state":"running","text":"abcdef","rev":9}),
        ));
    }

    #[test]
    fn river_pilot_phones_and_notices_pass_locally_and_drop_remote_peer_frames() {
        assert!(
            crate::session::EVENTS.contains(&"river-pilot-phones"),
            "session::EVENTS must list river-pilot-phones"
        );
        assert!(
            crate::session::EVENTS.contains(&"river-pilot-notices"),
            "session::EVENTS must list river-pilot-notices"
        );
        for (event, payload) in [
            ("river-pilot-phones", r#"{"endpoint":{"state":"ready"}}"#),
            (
                "river-pilot-notices",
                r#"[{"id":"n1","title":"Another computer uses this connection key","text":"Reset"}]"#,
            ),
        ] {
            let local = format!(r#"{{"event":"{event}","payload":{payload}}}"#);
            let lines = passed(&local);
            assert_eq!(lines.len(), 1, "local {event} must pass tail mode");
            assert!(lines[0].contains(event), "{}", lines[0]);

            let remote =
                format!(r#"{{"event":"{event}","payload":{payload},"from":"remote-peer"}}"#);
            assert!(
                passed(&remote).is_empty(),
                "remote peer {event} must never pass tail mode"
            );
        }
    }

    #[test]
    fn river_pilot_phones_burst_coalesces_to_the_latest_snapshot() {
        let mut out = Outgoing::default();
        let mut live = Live::default();
        let mut totals = Totals::default();
        let mut peers = Encoder::default();
        for rev in 1..=3 {
            let frame = format!(r#"{{"event":"river-pilot-phones","payload":{{"rev":{rev}}}}}"#);
            take(
                &frame,
                "mac",
                true,
                &mut out,
                &mut live,
                &mut totals,
                &mut peers,
            );
        }
        // First snapshot goes immediately; rev 2 and rev 3 arrive inside SETTLE
        // and coalesce in place so only rev 3 is held.
        let first = out
            .pop()
            .expect("first river-pilot-phones frame goes at once");
        assert!(first.contains(r#""rev":1"#), "{first}");
        assert!(
            out.pop().is_none(),
            "burst frames inside SETTLE must coalesce under LATEST instead of queuing"
        );
        let due = out
            .due()
            .expect("coalesced river-pilot-phones snapshot must be held until SETTLE");
        std::thread::sleep(
            due.saturating_duration_since(Instant::now()) + Duration::from_millis(5),
        );
        let second = out
            .pop()
            .expect("latest coalesced river-pilot-phones frame must release after SETTLE");
        assert!(
            second.contains(r#""rev":3"#),
            "expected rev 3, got {second}"
        );
        assert!(
            !second.contains(r#""rev":2"#),
            "rev 2 must be coalesced: {second}"
        );
        assert!(out.pop().is_none(), "no extra frame should remain");
    }

    #[test]
    fn module_declared_host_only_latest_event_passes_locally_coalesces_and_drops_remote() {
        let _guard =
            crate::modules::register_test_host_only_latest_event("test-module-host-only-state");

        let local = r#"{"event":"test-module-host-only-state","payload":{"rev":1}}"#;
        let lines = passed(local);
        assert_eq!(
            lines.len(),
            1,
            "local module host-only event must pass tail"
        );
        assert!(lines[0].contains("test-module-host-only-state"));

        let remote =
            r#"{"event":"test-module-host-only-state","payload":{"rev":1},"from":"remote-peer"}"#;
        assert!(
            passed(remote).is_empty(),
            "remote peer module host-only event must never pass tail"
        );

        let mut out = Outgoing::default();
        let mut live = Live::default();
        let mut totals = Totals::default();
        let mut peers = Encoder::default();
        for rev in 1..=3 {
            let frame =
                format!(r#"{{"event":"test-module-host-only-state","payload":{{"rev":{rev}}}}}"#);
            take(
                &frame,
                "mac",
                true,
                &mut out,
                &mut live,
                &mut totals,
                &mut peers,
            );
        }
        let first = out.pop().expect("first module event goes immediately");
        assert!(first.contains(r#""rev":1"#), "{first}");
        assert!(
            out.pop().is_none(),
            "burst module events inside SETTLE must coalesce under LATEST"
        );
        let due = out
            .due()
            .expect("coalesced module event must be held until SETTLE");
        std::thread::sleep(
            due.saturating_duration_since(Instant::now()) + Duration::from_millis(5),
        );
        let second = out
            .pop()
            .expect("latest coalesced module event must release after SETTLE");
        assert!(second.contains(r#""rev":3"#), "{second}");
        assert!(!second.contains(r#""rev":2"#), "{second}");
        assert!(out.pop().is_none(), "no extra frame should remain");
    }

    #[tokio::test]
    async fn shared_host_empty_hello_reconnect_never_receives_module_host_only_events() -> Result<()>
    {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        use crate::{
            app::{Core, Install, State},
            config::Config,
            link::{
                serve::{Broadcast, Clients, Feed, Inbound, data},
                wire::{ClientId, DataMsg, Hello, LINK_LEVEL, Line, PROTOCOL, Role, encode},
            },
            store::Store,
        };

        let _guard =
            crate::modules::register_test_host_only_latest_event("test-shared-reconnect-telemetry");

        for (shared_daemon, use_tail) in
            [(true, false), (true, true), (false, false), (false, true)]
        {
            let root = tempfile::tempdir()?;
            let store = Store::open(root.path())?;
            let generation = crate::log::generation(&store.conn)?;
            let mut cfg = Config::default();
            cfg.shared_daemon.enabled = shared_daemon;
            let state = Arc::new(State::new(
                Install {
                    root: root.path().to_owned(),
                    resource_dir: root.path().to_owned(),
                    system_config_dir: root.path().to_owned(),
                    version: "test".into(),
                },
                store,
                cfg,
                None,
            )?);
            let broadcast = Arc::new(Broadcast::default());
            let core = Core::new(state, broadcast.clone(), broadcast.clone());
            core.state.peers.set_shared(shared_daemon);
            assert_eq!(core.state.peers.is_shared(), shared_daemon);

            let clients = Arc::new(Clients::default());
            let (daemon_end, client_end) = tokio::io::duplex(64 * 1024);
            let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
            let events = broadcast.subscribe();

            // Reproduces a teammate's personal daemon reconnecting to a shared host:
            // empty `Hello.host`, no `SHARED_CLIENT` capability, `Inbound::app()` (`shared_client = false`).
            let hello = Hello {
                role: Role::Data,
                client: ClientId::fresh(),
                protocol: PROTOCOL,
                host: String::new(),
                name: "reconnecting-peer".into(),
                version: "test".into(),
                instance: "i".into(),
                capabilities: if use_tail {
                    vec![TAIL.to_owned(), TURNS.to_owned()]
                } else {
                    Vec::new()
                },
                link_level: LINK_LEVEL,
                shared: false,
                os: None,
                home: None,
                iroh: None,
            };
            let serve_core = core.clone();
            let serve_clients = clients.clone();
            let server = tokio::spawn(async move {
                let feed: Feed<fn(&str) -> bool> = if use_tail {
                    Feed::Tail {
                        turns: true,
                        skip_fork_items: true,
                    }
                } else {
                    Feed::Events {
                        selected: |_| false,
                    }
                };
                data(
                    BufReader::new(daemon_read).lines(),
                    daemon_write,
                    hello,
                    &serve_core,
                    &serve_clients,
                    &Inbound::app(),
                    events,
                    feed,
                    || {},
                )
                .await
            });

            let (client_read, mut client_write) = tokio::io::split(client_end);
            let mut client_lines = BufReader::new(client_read).lines();
            client_write
                .write_all(encode(&Line::Msg(DataMsg::Credit { bytes: 65536 })).as_bytes())
                .await?;
            if use_tail {
                client_write
                    .write_all(
                        encode(&Line::Msg(DataMsg::Tail {
                            after: Seq(0),
                            generation,
                        }))
                        .as_bytes(),
                    )
                    .await?;
            }
            client_write.flush().await?;
            tokio::time::sleep(Duration::from_millis(25)).await;

            // Emit the host-only module telemetry followed by a sentinel event (`river-pilot-daily`).
            core.emit(
                "test-shared-reconnect-telemetry",
                json!({"state": "speaking"}),
            )?;
            core.emit("river-pilot-daily", json!(null))?;

            let mut received = Vec::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < deadline {
                let line = tokio::time::timeout(Duration::from_secs(2), client_lines.next_line())
                    .await??
                    .expect("client stream remained open");
                if let Ok(Line::Msg(DataMsg::Event { name, .. })) =
                    serde_json::from_str::<Line<DataMsg>>(&line)
                {
                    let is_sentinel = name == "river-pilot-daily";
                    received.push(name);
                    if is_sentinel {
                        break;
                    }
                }
            }
            drop(client_write);
            drop(client_lines);
            let _ = tokio::time::timeout(Duration::from_secs(2), server).await;

            let got_telemetry = received
                .iter()
                .any(|n| n == "test-shared-reconnect-telemetry");
            if shared_daemon {
                assert!(
                    !got_telemetry,
                    "shared daemon (use_tail={use_tail}) leaked host-only module event to empty-host reconnect: {received:?}"
                );
            } else {
                assert!(
                    got_telemetry,
                    "personal daemon (use_tail={use_tail}) dropped local owner host-only module event: {received:?}"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn tail_feed_forwards_local_phones_and_notices_coalesces_bursts_and_drops_peer_frames()
    -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        use crate::{
            app::{Core, Install, State},
            config::Config,
            link::{
                serve::{Broadcast, Clients, Feed, Inbound, data},
                wire::{ClientId, DataMsg, Hello, LINK_LEVEL, Line, PROTOCOL, Role, encode},
            },
            store::Store,
        };

        let root = tempfile::tempdir()?;
        let store = Store::open(root.path())?;
        let generation = crate::log::generation(&store.conn)?;
        let state = Arc::new(State::new(
            Install {
                root: root.path().to_owned(),
                resource_dir: root.path().to_owned(),
                system_config_dir: root.path().to_owned(),
                version: "test".into(),
            },
            store,
            Config::default(),
            None,
        )?);
        let broadcast = Arc::new(Broadcast::default());
        let core = Core::new(state, broadcast.clone(), broadcast.clone());
        let clients = Arc::new(Clients::default());
        let (daemon_end, client_end) = tokio::io::duplex(64 * 1024);
        let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
        let events = broadcast.subscribe();
        let hello = Hello {
            role: Role::Data,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: core.state.host.clone(),
            name: "local".into(),
            version: "test".into(),
            instance: "i".into(),
            capabilities: vec![TAIL.to_owned(), TURNS.to_owned()],
            link_level: LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
            iroh: None,
        };
        let serve_core = core.clone();
        let serve_clients = clients.clone();
        let server = tokio::spawn(async move {
            data(
                BufReader::new(daemon_read).lines(),
                daemon_write,
                hello,
                &serve_core,
                &serve_clients,
                &Inbound::app(),
                events,
                Feed::<fn(&str) -> bool>::Tail {
                    turns: true,
                    skip_fork_items: true,
                },
                || {},
            )
            .await
        });

        let (client_read, mut client_write) = tokio::io::split(client_end);
        let mut lines = BufReader::new(client_read).lines();
        // Wait for daemon hello, then start tailing from the store head.
        let hello_line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await??
            .context("tail hello")?;
        assert!(hello_line.contains(r#""hello":"#), "{hello_line}");
        let tail = encode(&Line::Msg(DataMsg::Tail {
            after: Seq(0),
            generation,
        }));
        client_write
            .write_all(format!("{tail}\n").as_bytes())
            .await?;

        // Emit a burst of local river-pilot-phones frames: each delivered copy leaves
        // at least `SETTLE` after the one before it under `LATEST`, so the
        // newest snapshot arrives and the rest are coalesced.
        const BURST: u64 = 200;
        let started = Instant::now();
        for rev in 1..=BURST {
            core.emit(
                "river-pilot-phones",
                json!({"endpoint": {"state": "ready"}, "rev": rev}),
            )?;
        }

        let mut phones_revs = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while phones_revs.last().copied() != Some(BURST) {
                let line = lines
                    .next_line()
                    .await?
                    .context("data stream closed while waiting for river-pilot-phones")?;
                if let Ok(Line::Msg(DataMsg::Event { name, payload })) =
                    serde_json::from_str::<Line<DataMsg>>(&line)
                    && name == "river-pilot-phones"
                {
                    let value: Value = serde_json::from_str(payload.get())?;
                    if let Some(rev) = value["rev"].as_u64() {
                        phones_revs.push(rev);
                    }
                }
            }
            anyhow::Ok(())
        })
        .await??;
        let elapsed = started.elapsed();
        let most = 1 + elapsed.as_millis() / SETTLE.as_millis();
        assert_eq!(
            phones_revs.last().copied(),
            Some(BURST),
            "newest river-pilot-phones snapshot must arrive: {phones_revs:?}"
        );
        assert!(
            phones_revs.len() as u128 <= most,
            "{} river-pilot-phones frames in {elapsed:?}, at most {most} under LATEST: {phones_revs:?}",
            phones_revs.len()
        );
        assert!(
            phones_revs.windows(2).all(|pair| pair[0] < pair[1]),
            "river-pilot-phones frames must arrive oldest first: {phones_revs:?}"
        );

        // Spoofed remote-peer river-pilot-phones and river-pilot-notices must be dropped,
        // while a local duplicate-key Needs-you notice reaches the tail client.
        core.emit_from(
            "remote-peer",
            "river-pilot-phones",
            json!({"endpoint": {"state": "failed"}, "spoofed": true}),
        )?;
        core.emit_from(
            "remote-peer",
            "river-pilot-notices",
            json!([{"id": "spoof", "title": "spoofed-peer-notice", "text": "spoofed"}]),
        )?;
        crate::errors::needs_you(
            &core,
            crate::phones::DUPLICATE_KEY_TITLE,
            "Reset the connection key in Settings.",
        );

        let notice = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let line = lines
                    .next_line()
                    .await?
                    .context("data stream closed while waiting for river-pilot-notices")?;
                let Ok(Line::Msg(DataMsg::Event { name, payload })) =
                    serde_json::from_str::<Line<DataMsg>>(&line)
                else {
                    continue;
                };
                let value: Value = serde_json::from_str(payload.get())?;
                assert_ne!(
                    value.get("spoofed"),
                    Some(&json!(true)),
                    "remote peer river-pilot-phones leaked through tail mode: {value}"
                );
                if name == "river-pilot-notices" {
                    let notices = value.as_array().context("notices array")?;
                    assert!(
                        !notices
                            .iter()
                            .any(|item| item["title"] == "spoofed-peer-notice"),
                        "remote peer river-pilot-notices leaked through tail mode: {value}"
                    );
                    if notices
                        .iter()
                        .any(|item| item["title"] == crate::phones::DUPLICATE_KEY_TITLE)
                    {
                        return anyhow::Ok(value);
                    }
                }
            }
        })
        .await??;
        assert!(
            notice.as_array().is_some_and(|list| list.len() == 1),
            "{notice}"
        );

        // Withdrawing the duplicate-key notice emits an empty river-pilot-notices live.
        crate::errors::withdraw(&core, crate::phones::DUPLICATE_KEY_TITLE);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let line = lines
                    .next_line()
                    .await?
                    .context("data stream closed while waiting for cleared river-pilot-notices")?;
                if let Ok(Line::Msg(DataMsg::Event { name, payload })) =
                    serde_json::from_str::<Line<DataMsg>>(&line)
                    && name == "river-pilot-notices"
                {
                    let value: Value = serde_json::from_str(payload.get())?;
                    if value == json!([]) {
                        return anyhow::Ok(());
                    }
                }
            }
        })
        .await??;

        drop(client_write);
        drop(lines);
        let _ = server.await;
        Ok(())
    }

    #[test]
    fn take_forwards_transcript_stale_without_coalescing_distinct_batches() {
        let mut out = Outgoing::default();
        let mut live = Live::default();
        let mut totals = Totals::default();
        let mut peers = Encoder::default();
        let first = format!(
            r#"{{"event":"{}","payload":{{"host":"remote","threads":["t1"]}},"from":"remote"}}"#,
            crate::peers::TRANSCRIPT_STALE
        );
        let second = format!(
            r#"{{"event":"{}","payload":{{"host":"remote","threads":["t2"]}},"from":"remote"}}"#,
            crate::peers::TRANSCRIPT_STALE
        );
        take(
            &first,
            "mac",
            true,
            &mut out,
            &mut live,
            &mut totals,
            &mut peers,
        );
        take(
            &second,
            "mac",
            true,
            &mut out,
            &mut live,
            &mut totals,
            &mut peers,
        );
        let one = out.pop().expect("first transcript-stale batch forwarded");
        let two = out
            .pop()
            .expect("second transcript-stale batch must not coalesce away");
        assert!(one.contains(r#""threads":["t1"]"#), "{one}");
        assert!(two.contains(r#""threads":["t2"]"#), "{two}");
        assert!(out.pop().is_none());

        // Older windows without `TRANSCRIPT_STALE_RESET` receive `Rebase` for
        // forwarded `TRANSCRIPT_STALE` notices so overlapping older cached pages
        // and earlier in-flight requests are dropped.
        take(
            &first,
            "mac",
            false,
            &mut out,
            &mut live,
            &mut totals,
            &mut peers,
        );
        let legacy = out
            .pop()
            .expect("legacy window receives Rebase on forwarded transcript-stale");
        assert!(
            legacy.contains(r#""msg":"rebase""#),
            "expected DataMsg::Rebase for legacy window, got {legacy}"
        );
        assert!(out.pop().is_none());
    }
}
