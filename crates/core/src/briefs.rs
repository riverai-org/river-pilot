use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use futures_util::{
    future::join_all,
    stream::{self, StreamExt},
};
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    app::Core,
    link::LINK_ERROR,
    peer_reads::{self, READ_BOUND},
    records::is_id_prefix,
    session::Request,
    store::{Store, rows},
};

#[derive(Deserialize, JsonSchema)]
pub struct CreateBrief {
    pub title: String,
    /// One sentence the Briefs list shows under the title.
    pub summary: String,
    /// The brief's Markdown body.
    pub text: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateBrief {
    pub id: String,
    pub revision: u64,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ReadBrief {
    /// The brief to read in full; omit to list every brief, newest first.
    pub id: Option<String>,
}

#[derive(Deserialize)]
pub struct SetBriefState {
    pub id: String,
    pub unread: Option<bool>,
    pub archived: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BriefStateUpdate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBriefStates {
    pub updates: Vec<BriefStateUpdate>,
    #[serde(default)]
    pub local: bool,
}

#[derive(Default)]
pub struct BriefStateBatchOutcome {
    pub updated: Vec<Value>,
    pub changed_threads: Vec<String>,
    pub failed: Vec<Value>,
}

const PEER_FALLBACK_CONCURRENCY: usize = 8;

/// Matches `"Unknown <product> operation: <operation>"` from both current
/// River Pilot daemons and older pre-rename daemons without hardcoding legacy
/// product names.
fn is_unknown_operation(error: &str, operation: &str) -> bool {
    let suffix = format!(" operation: {operation}");
    error.split("Unknown ").skip(1).any(|tail| {
        tail.find(&suffix).is_some_and(|idx| {
            let product = &tail[..idx];
            !product.is_empty()
                && product
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_'))
                && tail[idx + suffix.len()..]
                    .bytes()
                    .next()
                    .is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
        })
    })
}

fn brief_state_summary(id: &str, thread_id: &str, brief: &Value) -> Value {
    json!({
        "id": id,
        "threadId": thread_id,
        "unread": brief["unread"],
        "archived": brief["archived"],
    })
}

impl Store {
    pub fn create_brief(&mut self, owner: &str, input: Value) -> Result<Value> {
        let input: CreateBrief = serde_json::from_value(input).context("Invalid brief")?;
        self.update_artifact(
            owner,
            &json!({
                "kind": "brief", "revision": 0, "title": input.title,
                "summary": input.summary, "text": input.text,
                "unread": true, "archived": false,
            }),
        )
    }

    pub fn update_brief(&mut self, owner: &str, input: Value) -> Result<Value> {
        let input: UpdateBrief = serde_json::from_value(input).context("Invalid brief update")?;
        let mut brief = rows(
            &self.conn,
            "SELECT body FROM artifacts WHERE id=?1 AND thread_id=?2",
            params![input.id, owner],
        )?
        .pop()
        .context("Brief not found in this thread")?;
        if brief["kind"] != "brief" {
            bail!("{} is not a brief", input.id);
        }
        if brief["revision"].as_u64() != Some(input.revision) {
            bail!("This brief changed since you read it. Read the latest revision before saving.");
        }
        for (field, value) in [
            ("title", input.title),
            ("summary", input.summary),
            ("text", input.text),
        ] {
            if let Some(value) = value {
                brief[field] = json!(value);
            }
        }
        // A new revision from the agent brings new content to read while keeping archive status.
        brief["unread"] = json!(true);
        self.update_artifact(owner, &brief)
    }

    /// Updates a brief's read/archived state in place without creating a new
    /// revision or changing its timestamp, so users can triage briefs while
    /// the owning thread is busy.
    pub fn set_brief_state(&mut self, owner: &str, input: Value) -> Result<Value> {
        self.writable(owner)?;
        let input: SetBriefState =
            serde_json::from_value(input).context("Invalid brief state update")?;
        let mut brief = rows(
            &self.conn,
            "SELECT body FROM artifacts WHERE id=?1 AND thread_id=?2",
            params![input.id, owner],
        )?
        .pop()
        .context("Brief not found in this thread")?;
        if brief["kind"] != "brief" {
            bail!("{} is not a brief", input.id);
        }
        let mut changed = false;
        if let Some(unread) = input.unread
            && brief["unread"].as_bool() != Some(unread)
        {
            brief["unread"] = json!(unread);
            changed = true;
        }
        if let Some(archived) = input.archived
            && brief["archived"].as_bool() != Some(archived)
        {
            brief["archived"] = json!(archived);
            changed = true;
        }
        if !changed {
            return Ok(brief);
        }
        self.conn.execute(
            "UPDATE artifacts SET body=?2 WHERE id=?1",
            params![input.id, brief.to_string()],
        )?;
        Ok(brief)
    }

    /// Updates read/archived flags for a batch of locally owned briefs in one
    /// SQLite transaction without bumping revisions or timestamps. Per-brief
    /// failures (such as a missing or non-brief artifact, deleted thread, or
    /// non-owned replica) are reported in `failed` without aborting the rest.
    pub fn set_brief_states(
        &mut self,
        updates: &[BriefStateUpdate],
    ) -> Result<BriefStateBatchOutcome> {
        let mut outcome = BriefStateBatchOutcome::default();
        if updates.is_empty() {
            return Ok(outcome);
        }
        let own_host = self.host.clone();
        let tx = self.conn.transaction()?;
        let mut updated_by_id: BTreeMap<String, Value> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut changed_threads: BTreeSet<String> = BTreeSet::new();
        for update in updates {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT thread_id, body FROM artifacts WHERE id=?1",
                    [&update.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((thread_id, body)) = row else {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": "Brief not found",
                }));
                continue;
            };
            if let Some(expected) = update.thread_id.as_deref()
                && !expected.is_empty()
                && expected != thread_id
            {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": "Brief not found in this thread",
                }));
                continue;
            }
            if let Err(error) = crate::store::writable(&tx, &thread_id) {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": format!("{error:#}"),
                }));
                continue;
            }
            let owner_host: Option<String> = tx
                .query_row(
                    "SELECT json_extract(body, '$.host') FROM threads WHERE id=?1",
                    [&thread_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if let Some(host) = owner_host
                && !host.is_empty()
                && host != own_host
            {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": format!("Brief belongs to host {host}"),
                }));
                continue;
            }
            let mut brief: Value = match serde_json::from_str(&body) {
                Ok(brief) => brief,
                Err(error) => {
                    outcome.failed.push(json!({
                        "id": update.id,
                        "error": format!("Invalid brief record: {error}"),
                    }));
                    continue;
                }
            };
            if brief["kind"] != "brief" {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": format!("{} is not a brief", update.id),
                }));
                continue;
            }
            let mut changed = false;
            if let Some(unread) = update.unread
                && brief["unread"].as_bool() != Some(unread)
            {
                brief["unread"] = json!(unread);
                changed = true;
            }
            if let Some(archived) = update.archived
                && brief["archived"].as_bool() != Some(archived)
            {
                brief["archived"] = json!(archived);
                changed = true;
            }
            if changed {
                tx.execute(
                    "UPDATE artifacts SET body=?2 WHERE id=?1",
                    params![update.id, brief.to_string()],
                )?;
                changed_threads.insert(thread_id.clone());
            }
            if !updated_by_id.contains_key(&update.id) {
                order.push(update.id.clone());
            }
            updated_by_id.insert(
                update.id.clone(),
                brief_state_summary(&update.id, &thread_id, &brief),
            );
        }
        tx.commit()?;
        for id in order {
            if let Some(entry) = updated_by_id.remove(&id) {
                outcome.updated.push(entry);
            }
        }
        outcome.changed_threads = changed_threads.into_iter().collect();
        Ok(outcome)
    }
}

/// Updates read/archived flags for a batch of briefs across this host and its
/// linked peers. Local briefs commit in one SQLite transaction; peer briefs
/// batch one RPC per peer and fall back gracefully on peers that predate
/// `set_brief_states` or `set_brief_state` (including older pre-rename daemons).
pub async fn set_states(core: &Core, input: Value) -> Result<Value> {
    let parsed: SetBriefStates =
        serde_json::from_value(input).context("Invalid brief state batch")?;
    if parsed.updates.is_empty() {
        return Ok(json!({
            "updated": [],
            "unsupported": [],
            "failed": [],
        }));
    }
    if parsed.local {
        let outcome = core.state.store.lock().set_brief_states(&parsed.updates)?;
        for thread_id in &outcome.changed_threads {
            core.emit("river-pilot-changed", thread_id)?;
        }
        return Ok(json!({
            "updated": outcome.updated,
            "unsupported": [],
            "failed": outcome.failed,
        }));
    }

    let own_host = core.state.host.clone();
    let mut local_updates = Vec::new();
    let mut peer_updates: BTreeMap<String, Vec<BriefStateUpdate>> = BTreeMap::new();
    let mut failed: Vec<Value> = Vec::new();

    for update in parsed.updates {
        let resolved_owner = update
            .thread_id
            .as_deref()
            .filter(|tid| !tid.is_empty())
            .map(|tid| crate::peers::owner(core, tid));
        match resolved_owner {
            Some(crate::peers::Owner::Here) => local_updates.push(update),
            Some(crate::peers::Owner::Peer(host)) => {
                peer_updates.entry(host).or_default().push(update);
            }
            Some(crate::peers::Owner::Unknown) | None => {
                if let Some(host) = update.host.as_deref().filter(|h| !h.is_empty()) {
                    if host == own_host {
                        local_updates.push(update);
                    } else if let Some(peer) = core
                        .state
                        .peers
                        .get(host)
                        .or_else(|| core.state.peers.by_name(host))
                    {
                        peer_updates
                            .entry(peer.host.clone())
                            .or_default()
                            .push(update);
                    } else {
                        failed.push(json!({
                            "id": update.id,
                            "error": format!(
                                "{}{host} is not linked to this daemon; add it in Settings → Hosts or wait for it to come back",
                                LINK_ERROR
                            ),
                        }));
                    }
                } else {
                    // Check if the brief exists locally when `threadId` was omitted.
                    let local_thread = core
                        .state
                        .reader
                        .lock()
                        .plan(&update.id)
                        .ok()
                        .and_then(|plan| plan["threadId"].as_str().map(str::to_owned));
                    match local_thread
                        .as_deref()
                        .map(|tid| (tid, crate::peers::owner(core, tid)))
                    {
                        Some((tid, crate::peers::Owner::Peer(host))) => {
                            let mut update = update;
                            if update.thread_id.as_deref().is_none_or(str::is_empty) {
                                update.thread_id = Some(tid.to_owned());
                            }
                            peer_updates.entry(host).or_default().push(update);
                        }
                        _ => local_updates.push(update),
                    }
                }
            }
        }
    }

    let mut updated = Vec::new();
    let mut unsupported: Vec<String> = Vec::new();

    if !local_updates.is_empty() {
        let local_outcome = core.state.store.lock().set_brief_states(&local_updates)?;
        for thread_id in &local_outcome.changed_threads {
            core.emit("river-pilot-changed", thread_id)?;
        }
        updated.extend(local_outcome.updated);
        failed.extend(local_outcome.failed);
    }

    let peer_results = join_all(
        peer_updates
            .into_iter()
            .map(|(host, updates)| async move { set_states_on_peer(core, host, updates).await }),
    )
    .await;

    for (peer_updated, peer_unsupported, peer_failed) in peer_results {
        updated.extend(peer_updated);
        unsupported.extend(peer_unsupported);
        failed.extend(peer_failed);
    }

    Ok(json!({
        "updated": updated,
        "unsupported": unsupported,
        "failed": failed,
    }))
}

async fn set_states_on_peer(
    core: &Core,
    host: String,
    updates: Vec<BriefStateUpdate>,
) -> (Vec<Value>, Vec<String>, Vec<Value>) {
    let Some(peer) = core.state.peers.get(&host) else {
        let error = format!("{LINK_ERROR}thread's host {host} is not linked to this daemon");
        let failed = updates
            .into_iter()
            .map(|u| json!({"id": u.id, "error": error}))
            .collect();
        return (Vec::new(), Vec::new(), failed);
    };
    let required_flags = {
        let store = core.state.store.lock();
        let ids: Vec<&str> = updates
            .iter()
            .filter_map(|u| u.thread_id.as_deref())
            .filter(|tid| !tid.is_empty())
            .collect();
        match crate::warps::union_local_flags(&store, &ids) {
            Ok(flags) => flags,
            Err(error) => {
                let message = format!("{error:#}");
                let failed = updates
                    .into_iter()
                    .map(|u| json!({"id": u.id, "error": message}))
                    .collect();
                return (Vec::new(), Vec::new(), failed);
            }
        }
    };
    let request = Request::Workflow {
        thread_id: String::new(),
        operation: "set_brief_states".to_owned(),
        input: Some(json!({
            "updates": updates,
            "local": true,
        })),
    };
    match peer
        .call_requiring_flags(request, required_flags.clone())
        .await
    {
        Ok(reply) => {
            let updated = reply["updated"].as_array().cloned().unwrap_or_default();
            let unsupported = reply["unsupported"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let failed = reply["failed"].as_array().cloned().unwrap_or_default();
            (updated, unsupported, failed)
        }
        Err(error) => {
            let message = format!("{error:#}");
            if !is_unknown_operation(&message, "set_brief_states") {
                let failed = updates
                    .into_iter()
                    .map(|u| json!({"id": u.id, "error": message}))
                    .collect();
                return (Vec::new(), Vec::new(), failed);
            }
            // Peer predates `set_brief_states`: resolve any omitted `thread_id`s
            // (so explicit-host updates like `{id, host, archived: true}` match
            // upgraded-peer behavior against pre-batch peers), then probe once
            // with `set_brief_state` so a legacy pre-rename daemon short-circuits
            // after one refusal instead of receiving N doomed RPCs.
            let mut updates = updates;
            let mut required_flags = required_flags;
            if updates
                .iter()
                .any(|u| u.thread_id.as_deref().is_none_or(str::is_empty))
            {
                resolve_missing_peer_thread_ids(core, &peer, &mut updates).await;
                let store = core.state.store.lock();
                let ids: Vec<&str> = updates
                    .iter()
                    .filter_map(|u| u.thread_id.as_deref())
                    .filter(|tid| !tid.is_empty())
                    .collect();
                if let Ok(flags) = crate::warps::union_local_flags(&store, &ids) {
                    required_flags.extend(flags);
                }
            }
            let mut iter = updates.into_iter();
            let Some(first) = iter.next() else {
                return (Vec::new(), Vec::new(), Vec::new());
            };
            let rest: Vec<BriefStateUpdate> = iter.collect();
            let mut updated = Vec::new();
            let mut unsupported = Vec::new();
            let mut failed = Vec::new();

            match call_single_on_peer(&peer, &first, &required_flags).await {
                Ok(brief) => {
                    let tid = first
                        .thread_id
                        .as_deref()
                        .or_else(|| brief["threadId"].as_str())
                        .unwrap_or_default();
                    updated.push(brief_state_summary(&first.id, tid, &brief));
                }
                Err(probe_err) => {
                    let probe_msg = format!("{probe_err:#}");
                    if is_unknown_operation(&probe_msg, "set_brief_state") {
                        unsupported.push(first.id);
                        unsupported.extend(rest.into_iter().map(|u| u.id));
                        return (updated, unsupported, failed);
                    }
                    failed.push(json!({"id": first.id, "error": probe_msg}));
                }
            }

            let peer_unsupported = Arc::new(AtomicBool::new(false));
            let results: Vec<(BriefStateUpdate, Option<Result<Value>>)> = stream::iter(rest)
                .map(|update| {
                    let peer = peer.clone();
                    let flags = required_flags.clone();
                    let stop = peer_unsupported.clone();
                    async move {
                        if stop.load(Ordering::Acquire) {
                            return (update, None);
                        }
                        let res = call_single_on_peer(&peer, &update, &flags).await;
                        if let Err(ref err) = res
                            && is_unknown_operation(&format!("{err:#}"), "set_brief_state")
                        {
                            stop.store(true, Ordering::Release);
                        }
                        (update, Some(res))
                    }
                })
                .buffer_unordered(PEER_FALLBACK_CONCURRENCY)
                .collect()
                .await;

            for (update, result) in results {
                match result {
                    None => unsupported.push(update.id),
                    Some(Ok(brief)) => {
                        let tid = update
                            .thread_id
                            .as_deref()
                            .or_else(|| brief["threadId"].as_str())
                            .unwrap_or_default();
                        updated.push(brief_state_summary(&update.id, tid, &brief));
                    }
                    Some(Err(err)) => {
                        let msg = format!("{err:#}");
                        if is_unknown_operation(&msg, "set_brief_state") {
                            unsupported.push(update.id);
                        } else {
                            failed.push(json!({"id": update.id, "error": msg}));
                        }
                    }
                }
            }
            (updated, unsupported, failed)
        }
    }
}

async fn resolve_missing_peer_thread_ids(
    core: &Core,
    peer: &crate::peers::Peer,
    updates: &mut [BriefStateUpdate],
) {
    let mut still_missing = false;
    {
        let reader = core.state.reader.lock();
        for update in updates.iter_mut() {
            if !update.thread_id.as_deref().is_none_or(str::is_empty) {
                continue;
            }
            if let Ok(plan) = reader.plan(&update.id)
                && let Some(tid) = plan["threadId"].as_str()
                && !tid.is_empty()
            {
                update.thread_id = Some(tid.to_owned());
            } else {
                still_missing = true;
            }
        }
    }
    if !still_missing {
        return;
    }
    let request = Request::Workflow {
        thread_id: String::new(),
        operation: "plans".to_owned(),
        input: Some(json!({"local": true, "summaries": true})),
    };
    let Ok(Ok(index)) = tokio::time::timeout(READ_BOUND, peer.call(request)).await else {
        return;
    };
    let Some(plans) = index["plans"].as_array() else {
        return;
    };
    let mut owners: BTreeMap<&str, &str> = BTreeMap::new();
    for plan in plans {
        if let (Some(id), Some(tid)) = (plan["id"].as_str(), plan["threadId"].as_str())
            && !tid.is_empty()
        {
            owners.insert(id, tid);
        }
    }
    for update in updates.iter_mut() {
        if update.thread_id.as_deref().is_none_or(str::is_empty)
            && let Some(tid) = owners.get(update.id.as_str())
        {
            update.thread_id = Some((*tid).to_owned());
        }
    }
}

async fn call_single_on_peer(
    peer: &crate::peers::Peer,
    update: &BriefStateUpdate,
    required_flags: &BTreeSet<String>,
) -> Result<Value> {
    let mut body = serde_json::Map::new();
    body.insert("id".into(), json!(update.id));
    if let Some(unread) = update.unread {
        body.insert("unread".into(), json!(unread));
    }
    if let Some(archived) = update.archived {
        body.insert("archived".into(), json!(archived));
    }
    let request = Request::Workflow {
        thread_id: update.thread_id.clone().unwrap_or_default(),
        operation: "set_brief_state".to_owned(),
        input: Some(Value::Object(body)),
    };
    peer.call_requiring_flags(request, required_flags.clone())
        .await
}

/// One brief in full by `id` (or unique prefix / `brief:<id>`), or every
/// brief on this host and its linked peers, newest first, without bodies.
pub async fn read(core: &Core, input: Value) -> Result<Value> {
    read_for(core, None, input).await
}

/// Like [`read`], applying any extension-supplied thread read scope for `caller`.
pub async fn read_for(core: &Core, caller: Option<&str>, input: Value) -> Result<Value> {
    read_for_with_bound(core, caller, input, READ_BOUND).await
}

#[cfg(test)]
pub(crate) async fn read_with_bound(core: &Core, input: Value, bound: Duration) -> Result<Value> {
    read_for_with_bound(core, None, input, bound).await
}

#[cfg(test)]
static TEST_BRIEFS_MID_TX_HOOK: parking_lot::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    parking_lot::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_test_briefs_mid_tx_hook(hook: Box<dyn FnOnce() + Send>) {
    *TEST_BRIEFS_MID_TX_HOOK.lock() = Some(hook);
}

#[cfg(test)]
fn run_test_briefs_mid_tx_hook() {
    let hook = TEST_BRIEFS_MID_TX_HOOK.lock().take();
    if let Some(hook) = hook {
        hook();
    }
}

async fn read_for_with_bound(
    core: &Core,
    caller: Option<&str>,
    input: Value,
    bound: Duration,
) -> Result<Value> {
    let input: ReadBrief = serde_json::from_value(input).context("Invalid brief read")?;
    if let Some(id) = input.id {
        return read_one(core, caller, &id, bound).await;
    }
    let (allowed, local_index) = {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let allowed = match caller {
            Some(caller) => crate::modules::readable_threads(&reader, caller)?,
            None => None,
        };
        #[cfg(test)]
        run_test_briefs_mid_tx_hook();
        let mut local_index = reader.plan_summaries()?;
        if allowed.is_some() {
            crate::workflow::filter_restricted_plan_index(&reader, &mut local_index)?;
        }
        (allowed, local_index)
    };
    let restricted = allowed.is_some();
    let host_filter = allowed.as_ref().map(|threads| remote_owners(core, threads));
    let mut index = peer_reads::plans_scoped_from_local(
        core,
        local_index,
        bound,
        true,
        host_filter.as_ref(),
        restricted,
    )
    .await?
    .index;
    let briefs: Vec<Value> = index["plans"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|artifact| artifact["kind"] == "brief")
        .filter(|artifact| {
            allowed.as_ref().is_none_or(|threads| {
                artifact["threadId"]
                    .as_str()
                    .is_some_and(|thread| threads.contains(thread))
            })
        })
        .cloned()
        .collect();
    Ok(json!({"briefs": briefs, "unreachable": index["unreachable"].take()}))
}

fn remote_owners(core: &Core, threads: &HashSet<String>) -> HashSet<String> {
    threads
        .iter()
        .filter_map(|thread| peer_reads::remote_owner(core, thread))
        .collect()
}

async fn read_one(core: &Core, caller: Option<&str>, raw: &str, bound: Duration) -> Result<Value> {
    let raw = raw.trim();
    let id = strip_brief_scheme(raw);
    if id.is_empty() {
        bail!("No brief {raw}");
    }
    let is_prefix = is_id_prefix(id) && id.len() < 36;
    let mut local_briefs = Vec::new();
    let mut blocked_exact = false;
    let mut exact_non_brief = false;
    let mut exact_peer: Option<(String, String, String, bool)> = None;
    let (allowed, prefix_local_index) = {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let allowed = match caller {
            Some(caller) => crate::modules::readable_threads(&reader, caller)?,
            None => None,
        };
        let restricted = allowed.is_some();
        #[cfg(test)]
        run_test_briefs_mid_tx_hook();
        let local_matches = reader.plans_matching(id)?;
        for item in local_matches {
            let Some(thread) = item["threadId"].as_str() else {
                continue;
            };
            let exact = item["id"]
                .as_str()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(id));
            let is_brief = item["kind"] == "brief";
            match crate::peers::owner(core, thread) {
                crate::peers::Owner::Here => {
                    if is_brief {
                        if allowed
                            .as_ref()
                            .is_none_or(|threads| threads.contains(thread))
                        {
                            if restricted {
                                let local_thread = reader.find_thread(thread)?;
                                let Some(local_thread) = local_thread else {
                                    if exact {
                                        blocked_exact = true;
                                    }
                                    continue;
                                };
                                if crate::modules::allow_restricted_flags(&local_thread.flags)
                                    .is_err()
                                {
                                    if exact {
                                        blocked_exact = true;
                                    }
                                    continue;
                                }
                            }
                            if exact {
                                return Ok(item);
                            }
                            local_briefs.push(item);
                        } else if exact {
                            blocked_exact = true;
                        }
                    } else if exact {
                        exact_non_brief = true;
                    }
                }
                crate::peers::Owner::Peer(host) if exact => {
                    if let Some(full_id) = item["id"].as_str() {
                        exact_peer = Some((host, full_id.to_owned(), thread.to_owned(), is_brief));
                    }
                }
                crate::peers::Owner::Peer(_) => {}
                crate::peers::Owner::Unknown => {
                    if !restricted {
                        if is_brief {
                            if exact {
                                return Ok(item);
                            }
                            local_briefs.push(item);
                        } else if exact {
                            exact_non_brief = true;
                        }
                    }
                }
            }
        }
        let prefix_index = if is_prefix {
            let mut idx = reader.plan_summaries()?;
            if restricted {
                crate::workflow::filter_restricted_plan_index(&reader, &mut idx)?;
            }
            Some(idx)
        } else {
            None
        };
        (allowed, prefix_index)
    };
    let restricted = allowed.is_some();
    if local_briefs.len() > 1 {
        bail!("Brief prefix {id} is ambiguous");
    }
    if blocked_exact {
        bail!("Brief {id} is outside this session's readable scope");
    }
    if exact_non_brief {
        bail!("No brief {id}");
    }
    if let Some((host, full_id, thread, is_brief)) = exact_peer {
        if let Some(ref threads) = allowed
            && !threads.contains(&thread)
        {
            if is_brief {
                bail!("Brief {id} is outside this session's readable scope");
            }
            bail!("No brief {id}");
        }
        let brief =
            peer_reads::plan_from_host_scoped(core, &host, &full_id, bound, restricted).await?;
        return validate_remote_brief(brief, id, allowed.as_ref());
    }

    let host_filter = allowed.as_ref().map(|threads| remote_owners(core, threads));
    if let Some(prefix_index) = prefix_local_index {
        if local_briefs.len() == 1 && !peer_reads::has_linked_peers(core, host_filter.as_ref()) {
            return Ok(local_briefs.remove(0));
        }
        if host_filter.as_ref().is_some_and(HashSet::is_empty) {
            bail!("No brief {id}");
        }
        let scoped = peer_reads::plans_scoped_from_local(
            core,
            prefix_index,
            bound,
            true,
            host_filter.as_ref(),
            restricted,
        )
        .await?;
        let needle = id.to_ascii_lowercase();
        let matches: Vec<&Value> = scoped.index["plans"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|artifact| artifact["kind"] == "brief")
            .filter(|artifact| {
                allowed.as_ref().is_none_or(|threads| {
                    artifact["threadId"]
                        .as_str()
                        .is_some_and(|thread| threads.contains(thread))
                })
            })
            .filter(|artifact| {
                artifact["id"]
                    .as_str()
                    .is_some_and(|candidate| candidate.to_ascii_lowercase().starts_with(&needle))
            })
            .collect();
        return match matches.len() {
            0 => {
                if let Some(error) = peer_reads::unreachable_error(&scoped.index["unreachable"]) {
                    bail!("{error}");
                }
                bail!("No brief {id}");
            }
            1 => {
                if !scoped.peer_failures.is_empty() {
                    bail!("{}", scoped.peer_failures.join("; "));
                }
                let full_id = matches[0]["id"].as_str().unwrap_or(id);
                if local_briefs.len() == 1 && local_briefs[0]["id"].as_str() == Some(full_id) {
                    return Ok(local_briefs.remove(0));
                }
                let brief = if let Some(host) = matches[0]["threadId"]
                    .as_str()
                    .and_then(|thread| peer_reads::remote_owner(core, thread))
                {
                    peer_reads::plan_from_host_scoped(core, &host, full_id, bound, restricted)
                        .await?
                } else {
                    peer_reads::plan_from_peers_scoped(
                        core,
                        full_id,
                        bound,
                        host_filter.as_ref(),
                        restricted,
                    )
                    .await?
                };
                validate_remote_brief(brief, id, allowed.as_ref())
            }
            _ => bail!("Brief prefix {id} is ambiguous"),
        };
    }
    if local_briefs.len() == 1 {
        return Ok(local_briefs.remove(0));
    }
    if host_filter.as_ref().is_some_and(HashSet::is_empty) {
        bail!("No brief {id}");
    }
    let lookup_id = if is_id_prefix(id) {
        id.to_ascii_lowercase()
    } else {
        id.to_owned()
    };
    let brief = peer_reads::plan_from_peers_scoped(
        core,
        &lookup_id,
        bound,
        host_filter.as_ref(),
        restricted,
    )
    .await?;
    validate_remote_brief(brief, id, allowed.as_ref())
}

fn strip_brief_scheme(id: &str) -> &str {
    match id.get(..6) {
        Some(prefix) if prefix.eq_ignore_ascii_case("brief:") => id[6..].trim(),
        _ => id,
    }
}

fn validate_remote_brief(
    brief: Value,
    id: &str,
    allowed: Option<&HashSet<String>>,
) -> Result<Value> {
    if brief["kind"] != "brief" {
        bail!("No brief {id}");
    }
    if let Some(threads) = allowed
        && !brief["threadId"]
            .as_str()
            .is_some_and(|thread| threads.contains(thread))
    {
        bail!("Brief {id} is outside this session's readable scope");
    }
    Ok(brief)
}
