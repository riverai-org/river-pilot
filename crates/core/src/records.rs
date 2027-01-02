#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    journal::JournalActor,
    model::{Setup, SetupState, Thread, ThreadActivity},
    plans::{plan_summary, thread_summary},
    store::{DELETED_IDS, Store, rows},
};

/// Default byte budget for one paged `pr_index` reply, well below the 64 KiB wire limit.
pub(crate) const PR_INDEX_PAGE_DEFAULT_BYTES: usize = 48 * 1024;
/// Hard ceiling on a single paged `pr_index` reply so envelope + cursor stay under 64 KiB.
pub(crate) const PR_INDEX_PAGE_MAX_BYTES: usize = 52 * 1024;
/// Floor on `maxBytes` so a single PR row plus thread title can fit without stalling.
pub(crate) const PR_INDEX_PAGE_MIN_BYTES: usize = 4 * 1024;
/// Maximum byte length of a thread or PR string field kept inside a byte-bounded `pr_index` page.
const PR_INDEX_TITLE_MAX_BYTES: usize = 256;

fn clip_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

#[cfg(test)]
type PrIndexSecondBatchHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static PR_INDEX_SECOND_BATCH_HOOKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, PrIndexSecondBatchHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Test-only hook invoked inside `pr_index_for_workflow` between batch 1 and batch 2 (after
/// batch 1's reader lock drops and before batch 2 opens its snapshot).
#[cfg(test)]
pub(crate) fn set_pr_index_second_batch_hook(host: &str, hook: Option<PrIndexSecondBatchHook>) {
    let mut map = PR_INDEX_SECOND_BATCH_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match hook {
        Some(f) => {
            map.insert(host.to_owned(), f);
        }
        None => {
            map.remove(host);
        }
    }
}

#[cfg(test)]
fn run_pr_index_second_batch_hook(host: &str) {
    let hook = PR_INDEX_SECOND_BATCH_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(host);
    if let Some(f) = hook {
        f();
    }
}

pub(crate) async fn pr_index_for_workflow(
    core: &crate::app::Core,
    input: &Value,
    peer_policy: Option<(&crate::action::Actor, &crate::session::CallPolicy)>,
) -> Result<(Value, Option<HashSet<String>>)> {
    let open_only = input["openOnly"] == true;
    let has_max_bytes = input.get("maxBytes").is_some_and(|value| !value.is_null());
    let has_cursor = input.get("cursor").is_some_and(|value| !value.is_null());
    let paged = has_max_bytes || has_cursor;
    let max_bytes = match input.get("maxBytes") {
        None | Some(Value::Null) => PR_INDEX_PAGE_DEFAULT_BYTES,
        Some(value) => {
            let bytes = value
                .as_u64()
                .context("pr_index maxBytes must be a non-negative integer")?;
            usize::try_from(bytes).unwrap_or(usize::MAX)
        }
    };
    let cursor = match input.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(raw.clone()),
        Some(_) => bail!("pr_index cursor must be a string"),
    };
    let is_peer = peer_policy.is_some();
    let since = if is_peer {
        None
    } else {
        input["since"].as_str().map(str::to_owned)
    };
    let peer_ctx = peer_policy.map(|(a, p)| (a.clone(), p.clone()));
    let core = core.clone();
    tokio::task::spawn_blocking(move || {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let (withheld, withheld_pr_keys, deletion_seq_before, peer_lacks_local_flags) =
            match peer_ctx.as_ref() {
                Some((pa, pp)) => {
                    let deletion_seq = reader.max_flagged_deletion_seq()?;
                    let (w, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
                    let pr_keys = reader.withheld_pr_url_keys(&w)?;
                    let local_flags: std::collections::BTreeSet<String> =
                        crate::modules::supported_thread_flags_for_host(&core.state.host)
                            .into_iter()
                            .collect();
                    let lacks_flags = !pp.peer_supports_thread_flags
                        || !local_flags.is_subset(&pp.peer_supported_flags);
                    (w, pr_keys, deletion_seq, lacks_flags)
                }
                None => (HashSet::new(), HashSet::new(), 0, false),
            };
        let mut index = if paged {
            let mut builder = PrIndexPageBuilder::new(max_bytes);
            let mut batch = reader.fetch_pr_index_page_candidates(
                open_only,
                cursor.as_deref(),
                builder.budget,
                &withheld,
                &withheld_pr_keys,
            )?;
            drop(_snapshot);
            drop(reader);
            loop {
                let last_scanned = batch.last_scanned_id.clone();
                let more_in_db = batch.more_in_db;
                // All JSON parsing, `pr::lean`, trimming, and byte sizing run outside `reader.lock()`.
                let page_full = builder.push_batch(batch)?;
                if page_full || !more_in_db {
                    break builder.finish(page_full || more_in_db);
                }
                #[cfg(test)]
                run_pr_index_second_batch_hook(&core.state.host);
                let reader = core.state.reader.lock();
                let _snapshot = reader
                    .conn
                    .is_autocommit()
                    .then(|| reader.conn.unchecked_transaction())
                    .transpose()?;
                if let Some((pa, pp)) = peer_ctx.as_ref() {
                    if crate::store::privacy_epoch_moved_since(
                        &core.state.host,
                        deletion_seq_before,
                        &reader,
                        |flags| pp.require_thread_flags(pa, flags).is_err(),
                    )? {
                        bail!("Peer thread privacy changed while reading pr_index; retry");
                    }
                    let (w2, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
                    if !w2.is_subset(&withheld) {
                        bail!("Peer thread privacy changed while reading pr_index; retry");
                    }
                    let k2 = reader.withheld_pr_url_keys(&withheld)?;
                    if !k2.is_subset(&withheld_pr_keys) {
                        bail!("Peer thread privacy changed while reading pr_index; retry");
                    }
                }
                batch = reader.fetch_pr_index_page_candidates(
                    open_only,
                    last_scanned.as_deref(),
                    builder.budget,
                    &withheld,
                    &withheld_pr_keys,
                )?;
            }
        } else {
            let idx = if open_only {
                reader.open_pr_index()?
            } else {
                reader.pr_index()?
            };
            drop(_snapshot);
            drop(reader);
            idx
        };
        if (!withheld.is_empty() || !withheld_pr_keys.is_empty()) && !paged {
            filter_pr_index_withheld(&mut index, &withheld, &withheld_pr_keys);
        }
        // Gap 2: mark the index `filtered: true` whenever the peer cannot enforce every thread
        // flag this daemon supports (independent of whether any private thread currently exists,
        // avoiding an existence oracle), whenever any thread is withheld, or whenever a page
        // skipped an oversized row. Clients never treat a filtered index as complete for bare `#N`.
        if (peer_lacks_local_flags || !withheld.is_empty())
            && let Some(obj) = index.as_object_mut()
        {
            obj.insert("filtered".into(), Value::Bool(true));
        }
        if is_peer {
            return Ok((index, Some(withheld)));
        }
        let whole_len = if paged && since.is_some() {
            serde_json::to_vec(&index)?.len()
        } else {
            0
        };
        let reply = crate::reply_delta::reply(
            index.clone(),
            since.as_deref(),
            crate::workflow::INDEX_ROWS,
            &[],
        );
        if paged && reply["delta"] == true && serde_json::to_vec(&reply)?.len() > whole_len + 32 {
            let mut whole = index;
            if let (Some(obj), Some(token)) = (whole.as_object_mut(), reply.get("token")) {
                obj.insert("token".into(), token.clone());
            }
            return Ok((whole, None));
        }
        Ok((reply, None))
    })
    .await
    .context("Joining pr_index read")?
}

fn filter_pr_index_withheld(
    index: &mut Value,
    withheld: &HashSet<String>,
    withheld_pr_keys: &HashSet<String>,
) {
    if let Some(prs) = index.get_mut("prs").and_then(Value::as_array_mut) {
        prs.retain(|entry| {
            entry["threadId"]
                .as_str()
                .is_none_or(|id| !withheld.contains(id))
                && entry["via"]
                    .as_str()
                    .is_none_or(|id| !withheld.contains(id))
                && (withheld_pr_keys.is_empty()
                    || (entry["url"].as_str().is_none_or(|u| {
                        !crate::pr_mentions::pr_url_is_withheld_in_keys(u, withheld_pr_keys)
                    }) && entry["id"].as_str().is_none_or(|u| {
                        !crate::pr_mentions::pr_url_is_withheld_in_keys(u, withheld_pr_keys)
                    })))
        });
    }
    if let Some(threads) = index.get_mut("threads").and_then(Value::as_array_mut) {
        threads.retain(|entry| entry["id"].as_str().is_none_or(|id| !withheld.contains(id)));
    }
}

struct PrIndexCandidate {
    id: String,
    thread_id: String,
    owner_title: String,
    via_id: Option<String>,
    via_title: Option<String>,
    body_json: String,
}

struct PrIndexCandidateBatch {
    rows: Vec<PrIndexCandidate>,
    last_scanned_id: Option<String>,
    more_in_db: bool,
}

/// Assembles one byte-bounded `pr_index` page from pre-filtered SQLite candidate rows without
/// holding `reader.lock()` during `serde_json::from_str`, `pr::lean`, trimming, or serialization.
struct PrIndexPageBuilder {
    budget: usize,
    used_bytes: usize,
    prs: Vec<Value>,
    threads: Vec<(String, Value)>,
    included_threads: HashSet<String>,
    last_id: Option<String>,
    skipped_oversized: bool,
}

impl PrIndexPageBuilder {
    fn new(max_bytes: usize) -> Self {
        Self {
            budget: max_bytes.clamp(PR_INDEX_PAGE_MIN_BYTES, PR_INDEX_PAGE_MAX_BYTES),
            // Reserve envelope overhead for `{"prs":[],"threads":[],"nextCursor":...,"filtered":true,"token":...}`.
            used_bytes: 512,
            prs: Vec::new(),
            threads: Vec::new(),
            included_threads: HashSet::new(),
            last_id: None,
            skipped_oversized: false,
        }
    }

    /// Consumes a batch of visible candidates. Returns `Ok(true)` once the page reached `budget`
    /// with at least one unconsumed visible candidate remaining (`has_more = true`).
    fn push_batch(&mut self, batch: PrIndexCandidateBatch) -> Result<bool> {
        for cand in batch.rows {
            let mut pr = crate::pr::lean(serde_json::from_str(&cand.body_json)?);
            let mut new_threads: Vec<(String, Value)> = Vec::new();
            let mut thread_bytes: usize = 0;
            if !self.included_threads.contains(&cand.thread_id) {
                let entry = json!({"id": cand.thread_id, "title": cand.owner_title});
                thread_bytes += serde_json::to_vec(&entry)?.len() + 1;
                new_threads.push((cand.thread_id.clone(), entry));
            }
            if let (Some(via), Some(via_title)) =
                (cand.via_id.as_deref(), cand.via_title.as_deref())
                && via != cand.thread_id
                && !self.included_threads.contains(via)
            {
                let entry = json!({"id": via, "title": via_title});
                thread_bytes += serde_json::to_vec(&entry)?.len() + 1;
                new_threads.push((via.to_owned(), entry));
            }
            let mut pr_bytes = serde_json::to_vec(&pr)?.len() + 1;
            let cursor_bytes = serde_json::to_vec(&cand.id)?.len() + 32;
            if !self.prs.is_empty()
                && self.used_bytes + pr_bytes + thread_bytes + cursor_bytes > self.budget
            {
                return Ok(true);
            }
            if self.prs.is_empty()
                && self.used_bytes + pr_bytes + thread_bytes + cursor_bytes > self.budget
            {
                let row_budget = self
                    .budget
                    .saturating_sub(self.used_bytes + thread_bytes + cursor_bytes);
                trim_pr_row_to_budget(&mut pr, row_budget)?;
                pr_bytes = serde_json::to_vec(&pr)?.len() + 1;
                if self.used_bytes + pr_bytes + thread_bytes + cursor_bytes > self.budget {
                    tracing::warn!(
                        thread = %cand.thread_id,
                        id_bytes = cand.id.len(),
                        row_bytes = pr_bytes,
                        budget = self.budget,
                        "skipping oversized pr_index row whose immutable identity exceeds the page budget"
                    );
                    self.skipped_oversized = true;
                    continue;
                }
            }
            self.used_bytes += pr_bytes + thread_bytes;
            for (tid, entry) in new_threads {
                self.included_threads.insert(tid.clone());
                self.threads.push((tid, entry));
            }
            self.last_id = Some(cand.id);
            self.prs.push(pr);
        }
        Ok(false)
    }

    fn finish(mut self, has_more: bool) -> Value {
        self.threads.sort_by(|(a, _), (b, _)| a.cmp(b));
        let thread_values: Vec<Value> = self.threads.into_iter().map(|(_, entry)| entry).collect();
        let next_cursor = has_more.then_some(self.last_id).flatten();
        let mut page = json!({
            "prs": self.prs,
            "threads": thread_values,
            "nextCursor": next_cursor,
        });
        if self.skipped_oversized
            && let Some(obj) = page.as_object_mut()
        {
            obj.insert("filtered".into(), Value::Bool(true));
        }
        page
    }
}

fn trim_pr_row_to_budget(pr: &mut Value, budget: usize) -> Result<()> {
    if serde_json::to_vec(pr)?.len() < budget {
        return Ok(());
    }
    if let Some(checks) = pr.get_mut("checkDetails").and_then(Value::as_array_mut) {
        checks.retain(|check| check["required"] == true);
    }
    while serde_json::to_vec(pr)?.len() >= budget {
        let Some(checks) = pr.get_mut("checkDetails").and_then(Value::as_array_mut) else {
            break;
        };
        if checks.pop().is_none() {
            break;
        }
    }
    if serde_json::to_vec(pr)?.len() < budget {
        return Ok(());
    }
    for field in [
        "title",
        "error",
        "requiredChecksError",
        "headRefName",
        "baseRefName",
    ] {
        if let Some(text) = pr
            .get(field)
            .and_then(Value::as_str)
            .map(|value| clip_utf8(value, PR_INDEX_TITLE_MAX_BYTES))
            && let Some(object) = pr.as_object_mut()
        {
            object.insert(field.into(), Value::String(text));
        }
    }
    if serde_json::to_vec(pr)?.len() < budget {
        return Ok(());
    }
    if let Some(object) = pr.as_object_mut() {
        object.retain(|key, _| {
            matches!(
                key.as_str(),
                "id" | "url"
                    | "number"
                    | "title"
                    | "state"
                    | "threadId"
                    | "via"
                    | "checks"
                    | "lastCheckedAt"
                    | "mergedAt"
                    | "closedAt"
                    | "additions"
                    | "deletions"
                    | "changedFiles"
                    | "isDraft"
                    | "readyToMerge"
            )
        });
    }
    if serde_json::to_vec(pr)?.len() >= budget
        && let Some(text) = pr
            .get("title")
            .and_then(Value::as_str)
            .map(|value| clip_utf8(value, 128))
        && let Some(object) = pr.as_object_mut()
    {
        object.insert("title".into(), Value::String(text));
    }
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
pub struct ReadThread {
    /// Any thread ID. Omit for this thread; no shared warp is required.
    pub id: Option<String>,
    /// Records (default), live state including children and queued work, or transcript history.
    #[serde(default)]
    pub view: Option<ThreadView>,
    /// Transcript cursor returned by the previous page. Omit for the latest 100 items.
    pub before: Option<i64>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadView {
    #[default]
    Records,
    State,
    Transcript,
}

/// Bounds for `read_thread` (`view=records`) payloads; `Store::details()`
/// keeps the full history for exports and archives.
pub(crate) const READ_THREAD_JOURNAL_LIMIT: usize = 100;
pub(crate) const READ_THREAD_COMPLETED_REQUESTS_LIMIT: usize = 5;
pub(crate) const READ_THREAD_RESOLVED_QUESTIONS_LIMIT: usize = 5;

/// Indexed predicate matching artifacts whose owning thread is not deleted.
/// Uses `NOT EXISTS` on `threads(id)` primary key instead of scanning every
/// thread row via `NOT IN (SELECT id FROM threads WHERE ...)`.
const LIVE_ARTIFACT_PREDICATE: &str = "NOT EXISTS(\
    SELECT 1 FROM threads t WHERE t.id=artifacts.thread_id AND json_extract(t.body,'$.deleted')=1\
)";

/// Whether `id` may match an artifact by UUID prefix: at least 8 ASCII hex
/// digits or hyphens (matching `PlanReference.tsx`), with no SQL LIKE wildcards.
pub(crate) fn is_id_prefix(id: &str) -> bool {
    id.len() >= 8 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

#[cfg(test)]
type RecordsMidTxHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static TEST_RECORDS_MID_TX_HOOKS: std::sync::LazyLock<
    crate::test_hooks::ScopedHooks<(String, String), RecordsMidTxHook>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_test_records_mid_tx_hook(
    host: &str,
    thread_id: &str,
    hook: RecordsMidTxHook,
) -> crate::test_hooks::ScopedHookGuard<(String, String), RecordsMidTxHook> {
    TEST_RECORDS_MID_TX_HOOKS.set((host.to_owned(), thread_id.to_owned()), hook)
}

#[cfg(test)]
fn run_test_records_mid_tx_hook(host: &str, thread_id: &str) {
    TEST_RECORDS_MID_TX_HOOKS.run_with(|| (host.to_owned(), thread_id.to_owned()));
}

impl Store {
    pub fn read_thread(&self, caller: &str, input: ReadThread) -> Result<Value> {
        self.read_thread_with_scope(caller, false, input)
    }

    pub(crate) fn read_thread_with_scope(
        &self,
        caller: &str,
        restricted_remote: bool,
        input: ReadThread,
    ) -> Result<Value> {
        self.read_thread_with_scope_filtered(
            caller,
            restricted_remote,
            input,
            &std::collections::HashSet::new(),
        )
    }

    pub(crate) fn read_thread_with_scope_filtered(
        &self,
        caller: &str,
        restricted_remote: bool,
        input: ReadThread,
        withheld: &std::collections::HashSet<String>,
    ) -> Result<Value> {
        let _snapshot = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        let id = input.id.as_deref().unwrap_or(caller);
        if self.deleted(id)? {
            return Err(crate::store::Deleted(id.to_owned()).into());
        }
        let view = input.view.unwrap_or_default();
        if input.before.is_some() && !matches!(view, ThreadView::Transcript) {
            bail!("before is only supported with view=transcript");
        }
        let target_thread = self.thread(id)?;
        if !caller.is_empty() {
            crate::modules::allow_thread_read(self, caller, id)?;
        } else if restricted_remote {
            crate::modules::allow_restricted_flags_for_host(&self.host, &target_thread.flags)?;
        }
        #[cfg(test)]
        run_test_records_mid_tx_hook(&self.host, id);
        let scoped = !caller.is_empty() || restricted_remote;
        let readable_set = if !caller.is_empty() {
            crate::modules::readable_threads(self, caller)?
        } else {
            None
        };
        let can_read_cache = RefCell::new(HashMap::<String, bool>::new());
        let can_read = |target: &str| -> bool {
            if let Some(allowed) = &readable_set {
                allowed.contains(target)
            } else if !caller.is_empty() {
                if let Some(&cached) = can_read_cache.borrow().get(target) {
                    return cached;
                }
                let ok = crate::modules::allow_thread_read(self, caller, target).is_ok();
                can_read_cache.borrow_mut().insert(target.to_owned(), ok);
                ok
            } else if restricted_remote {
                if let Some(&cached) = can_read_cache.borrow().get(target) {
                    return cached;
                }
                let ok = self
                    .find_thread(target)
                    .ok()
                    .flatten()
                    .is_some_and(|thread| {
                        crate::modules::allow_restricted_flags_for_host(&self.host, &thread.flags)
                            .is_ok()
                    });
                can_read_cache.borrow_mut().insert(target.to_owned(), ok);
                ok
            } else {
                true
            }
        };
        let decision_ok = |entry: &Value| {
            entry["threadId"].as_str().is_none_or(&can_read)
                && entry["url"]
                    .as_str()
                    .and_then(|url| url.strip_prefix("thread:"))
                    .is_none_or(&can_read)
        };
        let mut result = match view {
            ThreadView::Records => {
                let mut details = self.recorded_filtered(id, RecordScope::Agent, withheld)?;
                if scoped {
                    if let Some(plans) = details["delegatedPlans"].as_array_mut() {
                        plans.retain(|plan| plan["threadId"].as_str().is_none_or(&can_read));
                    }
                    if let Some(requests) = details["requests"].as_array_mut() {
                        requests
                            .retain(|row| row["caller"]["thread"].as_str().is_none_or(&can_read));
                    }
                    if let Some(queued) = details["queued"].as_array_mut() {
                        queued.retain(|row| row["from"].as_str().is_none_or(&can_read));
                    }
                    if let Some(inbox) = details["peerInbox"].as_array_mut() {
                        inbox.retain(|entry| entry["event"]["from"].as_str().is_none_or(&can_read));
                    }
                    if let Some(decisions) = details["humanDecisions"].as_array_mut() {
                        decisions.retain(&decision_ok);
                    }
                    if let Some(completed) = details["completedNeeds"].as_array_mut() {
                        completed.retain(|entry| decision_ok(&entry["declaration"]));
                    }
                }
                details
            }
            ThreadView::Transcript => {
                let mut page = self.transcript_page(id, input.before)?;
                if caller.is_empty() {
                    page["threadFlags"] = json!(target_thread.flags);
                }
                page
            }
            ThreadView::State => {
                let mut direct_children = self.direct_children(id)?;
                if scoped {
                    direct_children.retain(|thread| {
                        if caller.is_empty() && restricted_remote {
                            let ok = crate::modules::allow_restricted_flags_for_host(
                                &self.host,
                                &thread.flags,
                            )
                            .is_ok();
                            can_read_cache.borrow_mut().insert(thread.id.clone(), ok);
                            ok
                        } else {
                            can_read(&thread.id)
                        }
                    });
                }
                let mut targets: Vec<&Thread> = Vec::with_capacity(1 + direct_children.len());
                targets.push(&target_thread);
                targets.extend(direct_children.iter());
                let mut states = self.thread_states_for(&targets, scoped, &can_read)?;
                let mut state = states.remove(0);
                state["children"] = json!(states);
                let outgoing: Vec<Value> = rows(
                    &self.conn,
                    "SELECT CASE WHEN json_extract(body,'$.threadId') IS NULL THEN json_set(body,'$.threadId',thread_id) ELSE body END FROM requests INDEXED BY requests_outstanding_peers WHERE json_extract(body,'$.caller.kind')='thread' AND json_extract(body,'$.caller.thread')=?1 AND json_extract(body,'$.state')!='completed' ORDER BY rowid",
                    [id],
                )?
                .into_iter()
                .filter(|row| row["threadId"].as_str().is_none_or(&can_read))
                .collect();
                state["outgoingRequests"] = json!(outgoing);
                state
            }
        };
        let mut needs = self.listed_needs(Some(id))?;
        let mut resolved = self.listed_resolutions(Some(id))?;
        if scoped {
            needs.retain(|need| {
                can_read(&need.thread_id) && need.url.strip_prefix("thread:").is_none_or(&can_read)
            });
            resolved.retain(&decision_ok);
        }
        if !withheld.is_empty() {
            let withheld_pr_keys = self.withheld_pr_url_keys(withheld)?;
            needs.retain(|need| {
                !(withheld.contains(&need.thread_id)
                    || need
                        .url
                        .strip_prefix("thread:")
                        .is_some_and(|tid| withheld.contains(tid))
                    || (!need.url.is_empty()
                        && crate::pr_mentions::pr_url_is_withheld_in_keys(
                            &need.url,
                            &withheld_pr_keys,
                        ))
                    || need.pr.as_ref().is_some_and(|pr| {
                        pr["threadId"]
                            .as_str()
                            .is_some_and(|tid| withheld.contains(tid))
                            || pr["via"].as_str().is_some_and(|tid| withheld.contains(tid))
                    }))
            });
            resolved.retain(|entry| {
                !(entry["threadId"]
                    .as_str()
                    .is_some_and(|tid| withheld.contains(tid))
                    || entry["url"]
                        .as_str()
                        .and_then(|u| u.strip_prefix("thread:"))
                        .is_some_and(|tid| withheld.contains(tid))
                    || entry["url"]
                        .as_str()
                        .or_else(|| entry["prUrl"].as_str())
                        .or_else(|| entry["declaration"]["url"].as_str())
                        .is_some_and(|u| {
                            crate::pr_mentions::pr_url_is_withheld_in_keys(u, &withheld_pr_keys)
                        }))
            });
        }
        result["needsHuman"] = json!(needs);
        result["resolvedNeeds"] = json!(resolved);
        if self.is_running_external_team_turn(caller)? {
            return Ok(crate::team_sharing::project_external_read_thread(
                view, &result,
            ));
        }
        if id != caller {
            let can_inspect_orders = self.find_thread(id)?.is_some_and(|target| {
                self.authority_over(caller, &target)
                    .ok()
                    .flatten()
                    .is_some()
            });
            if let Some(thread) = result["thread"].as_object_mut() {
                thread.remove("draft");
                thread.remove("instructions");
                if !can_inspect_orders {
                    thread.remove("instructionsFile");
                    thread.remove("standingOrders");
                }
            }
            if !can_inspect_orders
                && let Some(journal) = result.get_mut("journal").and_then(Value::as_array_mut)
            {
                journal.retain(|entry| {
                    let kind = entry["kind"].as_str().unwrap_or("");
                    let data = &entry["data"];
                    let text = entry["text"].as_str().unwrap_or("");
                    !(kind == "settings"
                        && (data.get("instructions").is_some()
                            || data.get("instructionsFile").is_some()
                            || data.get("standingOrders").is_some()
                            || text.starts_with("instructions:")
                            || text.starts_with("instructionsFile:")
                            || text.starts_with("standingOrders:")))
                });
            }
        }
        Ok(result)
    }

    /// Direct children of `parent`, in the same sidebar `(position, id)` order
    /// as `Store::threads`, using `threads_parent` without reading unrelated
    /// threads.
    pub(crate) fn direct_children(&self, parent: &str) -> Result<Vec<Thread>> {
        let mut stmt = self.conn.prepare(DIRECT_CHILDREN_SQL)?;
        stmt.query_map([parent], |row| row.get::<_, String>(0))?
            .map(|body| Ok(serde_json::from_str(&body?)?))
            .collect()
    }

    /// Builds `view=state` snapshots for every thread in `targets` using a
    /// constant number of batched indexed SQL queries regardless of how many
    /// children are inspected, preserving exact per-thread output order and
    /// scope filtering.
    pub(crate) fn thread_states_for(
        &self,
        targets: &[&Thread],
        scoped: bool,
        can_read: &impl Fn(&str) -> bool,
    ) -> Result<Vec<Value>> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<&str> = targets.iter().map(|thread| thread.id.as_str()).collect();
        let ids_json = serde_json::to_string(&ids)?;

        // 1. First pending blocking (non-dismissed) question per thread.
        let mut questions: HashMap<String, crate::model::Item> = HashMap::new();
        {
            let mut stmt = self.conn.prepare(BATCH_PENDING_QUESTIONS_SQL)?;
            for row in stmt.query_map([&ids_json], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (tid, body) = row?;
                if let std::collections::hash_map::Entry::Vacant(entry) = questions.entry(tid) {
                    let item: crate::model::Item =
                        serde_json::from_str(&body).context("Reading unanswered question")?;
                    entry.insert(item);
                }
            }
        }

        // 2. Non-completed requests per thread, ordered by rowid.
        let mut requests_by_thread: HashMap<String, Vec<Value>> = HashMap::new();
        {
            let mut stmt = self.conn.prepare(BATCH_ACTIVE_REQUESTS_SQL)?;
            for row in stmt.query_map([&ids_json], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (tid, body) = row?;
                let value: Value = serde_json::from_str(&body)?;
                if !scoped || value["caller"]["thread"].as_str().is_none_or(can_read) {
                    requests_by_thread.entry(tid).or_default().push(value);
                }
            }
        }

        // 3. Unconsumed peer inbox events per thread, ordered by seq.
        let mut peer_inbox_by_thread: HashMap<String, Vec<(i64, Value)>> = HashMap::new();
        {
            let mut stmt = self.conn.prepare(BATCH_UNCONSUMED_PEER_INBOX_SQL)?;
            for row in stmt.query_map([&ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })? {
                let (tid, seq, body) = row?;
                let value: Value = serde_json::from_str(&body)?;
                if !scoped || value["from"].as_str().is_none_or(can_read) {
                    peer_inbox_by_thread
                        .entry(tid)
                        .or_default()
                        .push((seq, value));
                }
            }
        }
        for events in peer_inbox_by_thread.values_mut() {
            events.sort_unstable_by_key(|(seq, _)| *seq);
        }

        // 4. Queued messages and pending answers per thread in one query, ordered by rowid.
        let mut queued_by_thread: HashMap<String, Vec<crate::queue::QueuedMessage>> =
            HashMap::new();
        let mut answers_by_thread: HashMap<String, Vec<crate::queue::QueuedMessage>> =
            HashMap::new();
        {
            let mut stmt = self.conn.prepare(BATCH_QUEUED_MESSAGES_SQL)?;
            for row in stmt.query_map([&ids_json], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (tid, body) = row?;
                let msg: crate::queue::QueuedMessage = serde_json::from_str(&body)?;
                if scoped && !msg.from.as_deref().is_none_or(can_read) {
                    continue;
                }
                if msg.answer_to.is_some() {
                    answers_by_thread.entry(tid).or_default().push(msg);
                } else {
                    queued_by_thread.entry(tid).or_default().push(msg);
                }
            }
        }

        // 5. Unresolved work per thread: unfinished delegated children OR active outgoing requests.
        let mut unresolved: HashSet<String> = HashSet::new();
        {
            let mut stmt = self.conn.prepare(BATCH_UNRESOLVED_CHILDREN_SQL)?;
            for row in stmt.query_map([&ids_json], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (parent_id, child_id) = row?;
                if unresolved.contains(&parent_id) {
                    continue;
                }
                if !scoped || can_read(&child_id) {
                    unresolved.insert(parent_id);
                }
            }
        }
        {
            let mut stmt = self.conn.prepare(BATCH_UNRESOLVED_OUTGOING_SQL)?;
            for row in stmt.query_map([&ids_json], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (caller_id, callee_id) = row?;
                if unresolved.contains(&caller_id) {
                    continue;
                }
                if !scoped || can_read(&callee_id) {
                    unresolved.insert(caller_id);
                }
            }
        }

        let mut out = Vec::with_capacity(targets.len());
        for thread in targets {
            let id = thread.id.as_str();
            let question = questions.remove(id);
            let requests = requests_by_thread.remove(id).unwrap_or_default();
            let peer_inbox: Vec<Value> = peer_inbox_by_thread
                .remove(id)
                .unwrap_or_default()
                .into_iter()
                .map(|(_, value)| value)
                .collect();
            let queued = queued_by_thread.remove(id).unwrap_or_default();
            let pending_answers = answers_by_thread.remove(id).unwrap_or_default();
            out.push(json!({
                "threadId": id,
                "title": thread.title,
                "status": thread.status,
                "activeTurn": thread.active_turn,
                "placement": thread.placement,
                "parent": thread.parent,
                "warp": thread.warp,
                "flags": thread.flags,
                "delegation": thread.delegation,
                "delivery": thread.delivery,
                "requestId": thread.request_id,
                "queuePaused": thread.queue_paused,
                "blockedOnQuestion": question.is_some(),
                "pendingQuestion": question,
                "queued": queued,
                "runningTools": thread.running_tools,
                "waitingOnTools": thread.waiting_on_tools,
                "compacting": thread.compacting,
                "setup": thread.setup,
                "sleep": thread.sleep,
                "reminder": thread.reminder,
                "retry": thread.retry,
                "unresolvedWork": unresolved.contains(id),
                "requests": requests,
                "peerInbox": peer_inbox,
                "pendingAnswers": pending_answers,
            }));
        }
        Ok(out)
    }

    /// The PRs attached to thread `id`, newest first.
    pub fn prs(&self, id: &str) -> Result<Vec<Value>> {
        rows(
            &self.conn,
            "SELECT body FROM prs WHERE thread_id=?1 ORDER BY rowid DESC",
            [id],
        )
    }

    /// The PRs attached to thread `id`, newest first, with `body` removed and
    /// closed/merged `checkDetails` cleared in SQL before deserialization, then
    /// open PR `checkDetails` trimmed via [`crate::pr::lean`].
    pub(crate) fn lean_prs(&self, id: &str) -> Result<Vec<Value>> {
        Ok(rows(&self.conn, LEAN_PRS_SQL, [id])?
            .into_iter()
            .map(crate::pr::lean)
            .collect())
    }

    /// Everything recorded about a thread, for exports and archives.
    pub fn details(&self, id: &str) -> Result<Value> {
        self.details_filtered(id, &std::collections::HashSet::new())
    }

    pub(crate) fn details_filtered(
        &self,
        id: &str,
        withheld: &std::collections::HashSet<String>,
    ) -> Result<Value> {
        self.recorded_filtered(id, RecordScope::Archive, withheld)
    }

    /// What is recorded about a thread, scoped to either full archive export
    /// (`RecordScope::Archive`) or bounded agent inspection (`RecordScope::Agent`).
    /// An archive must restore every record. `read_thread`'s records view
    /// keeps every active/open record, bounds historical completed/resolved
    /// lists, trims PR `checkDetails` to failing/pending via `pr::lean`, and
    /// leaves out already-delivered peer events that `view=transcript` shows.
    fn recorded_filtered(
        &self,
        id: &str,
        scope: RecordScope,
        withheld: &std::collections::HashSet<String>,
    ) -> Result<Value> {
        let mut details = self.header_details_filtered(id, false, None, withheld)?;
        details["workspaces"] = json!(rows(
            &self.conn,
            "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC",
            [id]
        )?);
        details["artifacts"] = json!(rows(
            &self.conn,
            "SELECT body FROM artifacts WHERE thread_id=?1 ORDER BY rowid",
            [id]
        )?);
        details["delegatedPlans"] = json!(rows(
            &self.conn,
            &format!(
                "SELECT body FROM artifacts WHERE thread_id!=?1 AND thread_id NOT IN {DELETED_IDS} AND EXISTS (SELECT 1 FROM json_each(artifacts.body,'$.previousOwners') WHERE value=?1) ORDER BY rowid"
            ),
            [id]
        )?);
        details["milestones"] = json!(rows(
            &self.conn,
            "SELECT body FROM milestones WHERE thread_id=?1 ORDER BY rowid DESC",
            [id]
        )?);
        if matches!(scope, RecordScope::Archive) {
            details["prs"] = json!(self.prs(id)?);
        }
        let journal_limit = match scope {
            RecordScope::Archive => 200_i64,
            RecordScope::Agent => READ_THREAD_JOURNAL_LIMIT as i64,
        };
        let mut journal: Vec<Value> = rows(
            &self.conn,
            "SELECT json_object('id',id,'at',at,'kind',kind,'text',text,'data',json(data)) FROM journal WHERE thread_id=?1 ORDER BY id DESC LIMIT ?2",
            params![id, journal_limit],
        )?;
        let withheld_pr_keys = if withheld.is_empty() {
            std::collections::HashSet::new()
        } else {
            self.withheld_pr_url_keys(withheld)?
        };
        if !withheld_pr_keys.is_empty() {
            journal.retain(|entry| {
                let data = &entry["data"];
                !data["url"]
                    .as_str()
                    .or_else(|| data["prUrl"].as_str())
                    .or_else(|| data["declaration"]["url"].as_str())
                    .is_some_and(|u| {
                        crate::pr_mentions::pr_url_is_withheld_in_keys(u, &withheld_pr_keys)
                    })
            });
        }
        details["journal"] = json!(journal);
        details["queued"] = json!(
            self.queued(Some(id))?
                .into_iter()
                .chain(self.pending_answers(id)?)
                .collect::<Vec<_>>()
        );
        details["requests"] = json!(match scope {
            RecordScope::Archive => rows(
                &self.conn,
                "SELECT body FROM requests WHERE thread_id=?1 ORDER BY rowid",
                [id]
            )?,
            RecordScope::Agent => rows(
                &self.conn,
                "SELECT body FROM requests WHERE thread_id=?1 AND (json_extract(body,'$.state') IS NOT 'completed' OR rowid IN (SELECT rowid FROM requests WHERE thread_id=?1 AND json_extract(body,'$.state')='completed' ORDER BY rowid DESC LIMIT ?2)) ORDER BY rowid",
                params![id, READ_THREAD_COMPLETED_REQUESTS_LIMIT as i64]
            )?,
        });
        details["peerInbox"] = json!(self.peer_inbox(
            id,
            match scope {
                RecordScope::Archive => PeerEvents::All,
                RecordScope::Agent => PeerEvents::Outstanding,
            },
        )?);
        let mut human_decisions: Vec<Value> = match scope {
            RecordScope::Archive => rows(
                &self.conn,
                "SELECT body FROM human_decisions WHERE thread_id=?1 ORDER BY rowid",
                [id],
            )?,
            RecordScope::Agent => rows(
                &self.conn,
                "SELECT body FROM human_decisions WHERE thread_id=?1 AND (json_extract(body,'$.resolved') IS NOT 1 OR id IN (SELECT id FROM human_decisions WHERE thread_id=?1 AND json_extract(body,'$.resolved')=1 ORDER BY json_extract(body,'$.resolvedAt') DESC, rowid DESC LIMIT ?2)) ORDER BY rowid",
                params![id, crate::needs_human::RESOLVED_NEEDS_LIMIT as i64],
            )?
            .into_iter()
            .map(|row| {
                if row["resolved"] == true {
                    self.compact_resolved_need(row)
                } else {
                    Ok(row)
                }
            })
            .collect::<Result<Vec<_>>>()?,
        };
        // The user's Done on the thread's cards travels with them, so a
        // restore keeps a completed card done through a re-declaration.
        let mut completed_needs: Vec<Value> = rows(
            &self.conn,
            "SELECT json_object('id', c.id, 'declaration', json(c.declaration)) FROM completed_needs c JOIN human_decisions d ON d.id=c.id WHERE d.thread_id=?1 ORDER BY c.id",
            [id],
        )?;
        if !withheld_pr_keys.is_empty() {
            human_decisions.retain(|entry| {
                !entry["url"]
                    .as_str()
                    .or_else(|| entry["prUrl"].as_str())
                    .or_else(|| entry["declaration"]["url"].as_str())
                    .is_some_and(|u| {
                        crate::pr_mentions::pr_url_is_withheld_in_keys(u, &withheld_pr_keys)
                    })
            });
            completed_needs.retain(|entry| {
                !entry["declaration"]["url"]
                    .as_str()
                    .or_else(|| entry["url"].as_str())
                    .is_some_and(|u| {
                        crate::pr_mentions::pr_url_is_withheld_in_keys(u, &withheld_pr_keys)
                    })
            });
        }
        details["humanDecisions"] = json!(human_decisions);
        details["completedNeeds"] = json!(completed_needs);
        details["questions"] = json!(match scope {
            RecordScope::Archive => rows(
                &self.conn,
                "SELECT body FROM items INDEXED BY items_questions WHERE thread_id=?1 AND json_extract(body,'$.kind')='question' ORDER BY seq",
                [id]
            )?,
            RecordScope::Agent => rows(
                &self.conn,
                "SELECT body FROM items INDEXED BY items_questions WHERE thread_id=?1 AND json_extract(body,'$.kind')='question' AND (json_extract(body,'$.state') IS NOT 'resolved' OR seq IN (SELECT seq FROM items INDEXED BY items_questions WHERE thread_id=?1 AND json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='resolved' ORDER BY seq DESC LIMIT ?2)) ORDER BY seq",
                params![id, READ_THREAD_RESOLVED_QUESTIONS_LIMIT as i64]
            )?,
        });
        Ok(details)
    }

    /// The peer events thread `id` received, oldest first, each with whether
    /// it was consumed. Ordered here, not by SQLite: the one index on a
    /// recipient's rows is `peer_inbox_pending` (recipient, consumed, seq), so
    /// `ORDER BY seq` sorted every row together with its body, and SQLite
    /// writes a sort that outgrows its memory to a temporary file. A thread
    /// that had received 29 MB of events wrote that file on every call.
    fn peer_inbox(&self, id: &str, events: PeerEvents) -> Result<Vec<Value>> {
        let mut events = match events {
            PeerEvents::All => {
                let mut query = self.conn.prepare(PEER_INBOX_HISTORY)?;
                query
                    .query_map([id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })?
                    .map(|row| {
                        let (seq, event) = row?;
                        Ok((seq, serde_json::from_str::<Value>(&event)?))
                    })
                    .collect::<Result<Vec<_>>>()?
            }
            PeerEvents::Outstanding => match self.peer_inbox_orphan_bound()? {
                Some(0) => {
                    let mut query = self.conn.prepare(PEER_INBOX_UNCONSUMED)?;
                    query
                        .query_map([id], |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                        })?
                        .map(|row| {
                            let (seq, event) = row?;
                            Ok((seq, serde_json::from_str::<Value>(&event)?))
                        })
                        .collect::<Result<Vec<_>>>()?
                }
                Some(max_orphan_seq) => {
                    let mut query = self.conn.prepare(PEER_INBOX_OUTSTANDING_BOUNDED)?;
                    query
                        .query_map(params![id, max_orphan_seq], |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                        })?
                        .map(|row| {
                            let (seq, event) = row?;
                            Ok((seq, serde_json::from_str::<Value>(&event)?))
                        })
                        .collect::<Result<Vec<_>>>()?
                }
                None => {
                    let mut query = self.conn.prepare(PEER_INBOX_OUTSTANDING)?;
                    query
                        .query_map([id], |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                        })?
                        .map(|row| {
                            let (seq, event) = row?;
                            Ok((seq, serde_json::from_str::<Value>(&event)?))
                        })
                        .collect::<Result<Vec<_>>>()?
                }
            },
        };
        events.sort_unstable_by_key(|(seq, _)| *seq);
        Ok(events.into_iter().map(|(_, event)| event).collect())
    }

    /// Returns `Some(max_orphan_seq)` once the one-time historical check of
    /// `peer_inbox` has completed (`0` when no consumed row lacks a transcript
    /// item), or `None` while historical verification is still pending.
    pub(crate) fn peer_inbox_orphan_bound(&self) -> Result<Option<i64>> {
        let marker: Option<(i64, bool)> = self
            .conn
            .query_row(
                "SELECT through, done FROM maintenance WHERE task=?1",
                [PEER_INBOX_ORPHANS_TASK],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(match marker {
            Some((max_orphan_seq, true)) => Some(max_orphan_seq),
            _ => None,
        })
    }

    /// What a window's thread header and record pane show; it refetches on
    /// every change to the thread over links as slow as 50 KB/s, so it
    /// carries only what a window reads: the newest workspaces and recorded
    /// commits, and lean PR rows. A window that asks for `newest`
    /// milestones gets the newest 20 and `milestone`; an older one gets all.
    pub fn header_details(&self, id: &str, newest: bool, milestone: Option<&str>) -> Result<Value> {
        self.header_details_filtered(id, newest, milestone, &std::collections::HashSet::new())
    }

    pub(crate) fn header_details_filtered(
        &self,
        id: &str,
        newest: bool,
        milestone: Option<&str>,
        withheld: &std::collections::HashSet<String>,
    ) -> Result<Value> {
        let prs = self.lean_prs(id)?;
        let reference_prs = if self.has_withheld_pr_context(id, withheld)? {
            crate::pr_report::PrContext::Unknown
        } else {
            self.pr_context(id)?
        };
        Ok(json!({
            "thread":self.thread(id)?,
            "localTime":crate::sleep::local_time(),
            "workspaces":rows(&self.conn,"SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 5",[id])?,
            "milestones":rows(&self.conn,"SELECT body FROM milestones WHERE thread_id=?1 AND (NOT ?3 OR rowid IN (SELECT rowid FROM milestones WHERE thread_id=?1 ORDER BY rowid DESC LIMIT 20) OR id=?2) ORDER BY rowid DESC",params![id, milestone, newest])?,
            "prs":prs,
            // What its chat resolves references against (`PrContext`): every
            // PR it attached, `via` its ancestor too, or `null` from a replica
            // or when any attachment involves a withheld thread.
            "referencePrs":reference_prs.to_json(),
            "journal":rows(&self.conn,"SELECT json_object('id',id,'at',at,'kind',kind,'text',text,'data',json(data)) FROM journal WHERE thread_id=?1 AND kind='commit' ORDER BY id DESC LIMIT 20",[id])?,
            "stats":self.stats(id)?,
        }))
    }

    pub fn stats(&self, id: &str) -> Result<Value> {
        if let Some(row) = self.read_materialized_stats(id)? {
            let files: Vec<String> = self
                .conn
                .prepare("SELECT path FROM thread_edit_files WHERE thread_id=?1 ORDER BY path")?
                .query_map([id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let skills: Vec<Value> = self
                .conn
                .prepare("SELECT path FROM thread_skills WHERE thread_id=?1 ORDER BY path")?
                .query_map([id], |row| row.get::<_, String>(0))?
                .map(|path| Ok(Value::String(path?)))
                .collect::<Result<_>>()?;
            let usage = format_usage(row.usage_latest.as_deref(), row.usage_measured.as_deref())?;
            let context = row
                .context
                .as_deref()
                .map(serde_json::from_str::<Value>)
                .transpose()?
                .map(|c| c["breakdown"].clone());
            let head = row
                .head
                .as_deref()
                .map(serde_json::from_str::<Value>)
                .transpose()?
                .map(|h| json!({"oid": h["oid"], "subject": h["subject"]}));
            return Ok(json!({
                "usage": usage,
                "context": context,
                "compactions": row.compactions,
                "edits": row.edits,
                "added": row.added,
                "removed": row.removed,
                "commands": row.commands,
                "files": files,
                "skillsRead": skills,
                "head": head,
            }));
        }
        let activity = self
            .edit_activity_from_events(Some(id))?
            .remove(id)
            .unwrap_or_default();
        let commands: i64 = self.conn.query_row(
            "SELECT count(*) FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind')='command'",
            [id], |row| row.get(0),
        )?;
        let last = |kind: &str| -> Result<Option<Value>> {
            Ok(rows(
                &self.conn,
                "SELECT body FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind')=?2 ORDER BY seq DESC LIMIT 1",
                params![id, kind],
            )?
            .pop())
        };
        let usage = self.context_usage(id)?.map(|u| {
            json!({"used":u["used"],"window":u["window"],"trigger":u["trigger"],"estimated":u["estimated"].as_bool().unwrap_or(false)})
        });
        let context = last("context")?.map(|c| c["breakdown"].clone());
        let head = last("head")?.map(|h| json!({"oid":h["oid"],"subject":h["subject"]}));
        let skills: Vec<Value> = rows(
            &self.conn,
            "SELECT DISTINCT json_quote(json_extract(body,'$.path')) FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind')='skillRead'",
            [id],
        )?;
        Ok(json!({
            "usage": usage,
            "context": context,
            "compactions": self.compaction_count_from_events(id)?,
            "edits": activity.edits,
            "added": activity.added,
            "removed": activity.removed,
            "commands": commands,
            "files": activity.files,
            "skillsRead": skills,
            "head": head,
        }))
    }

    pub fn compaction_count(&self, id: &str) -> Result<i64> {
        if let Some(row) = self.read_materialized_stats(id)? {
            return Ok(row.compactions);
        }
        self.compaction_count_from_events(id)
    }

    fn compaction_count_from_events(&self, id: &str) -> Result<i64> {
        self.conn
            .query_row(
                "SELECT count(*) FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction'",
                [id],
                |row| row.get(0),
            )
            .context("Counting thread compactions")
    }

    pub(crate) fn thread_latest_items_global_done(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT done FROM maintenance WHERE task=?1",
                [THREAD_LATEST_ITEMS_BACKFILL],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Drives one bounded backfill chunk or dirty-row repair for
    /// `thread_latest_items` on this store connection. Returns `true` once the
    /// global backfill is complete and no dirty rows remain.
    pub fn backfill_latest_items_chunk(&mut self, limit_rows: usize) -> Result<bool> {
        const BYTE_BUDGET: usize = 32 * 1024 * 1024;
        const TIME_BUDGET: Duration = Duration::from_millis(150);
        if let Some(chunk) = read_latest_items_backfill_chunk(
            &self.conn,
            None,
            limit_rows,
            BYTE_BUDGET,
            TIME_BUDGET,
        )? {
            let global_done = apply_latest_items_backfill_chunk(&mut self.conn, &chunk)?;
            if !global_done {
                return Ok(false);
            }
        }
        if let Some(repair) = read_dirty_latest_item(&self.conn)? {
            apply_dirty_latest_item(&mut self.conn, &repair)?;
        }
        let has_dirty: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM thread_latest_items WHERE dirty > 0)",
            [],
            |row| row.get(0),
        )?;
        Ok(self.thread_latest_items_global_done()? && !has_dirty)
    }

    fn thread_stats_global_done(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT done FROM maintenance WHERE task=?1",
                [THREAD_STATS_BACKFILL],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    fn read_materialized_stats(&self, id: &str) -> Result<Option<ThreadStatsRow>> {
        let row: Option<ThreadStatsRow> = self
            .conn
            .query_row(
                "SELECT edits, added, removed, commands, compactions, usage_latest, usage_measured, context, head, backfilled, dirty
                 FROM thread_stats WHERE thread_id=?1",
                [id],
                |row| {
                    Ok(ThreadStatsRow {
                        edits: row.get(0)?,
                        added: row.get(1)?,
                        removed: row.get(2)?,
                        commands: row.get(3)?,
                        compactions: row.get(4)?,
                        usage_latest: row.get(5)?,
                        usage_measured: row.get(6)?,
                        context: row.get(7)?,
                        head: row.get(8)?,
                        backfilled: row.get(9)?,
                        dirty: row.get(10)?,
                    })
                },
            )
            .optional()?;
        match row {
            Some(row) if !row.dirty && (row.backfilled || self.thread_stats_global_done()?) => {
                Ok(Some(row))
            }
            None if self.thread_stats_global_done()? => Ok(Some(ThreadStatsRow::default())),
            _ => Ok(None),
        }
    }

    /// Recomputes and stores materialized stats for thread `id` from `events`.
    pub fn backfill_thread_stats(&mut self, id: &str) -> Result<()> {
        let tx = self.conn.write_transaction()?;
        backfill_thread_stats_in(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    /// Drives one event-bounded backfill or dirty-row repair chunk on periodic
    /// ticks (`Store::record_ran`) without taking a write transaction when
    /// already complete and clean.
    pub(crate) fn maintain_thread_stats(&mut self, limit_events: usize) -> Result<bool> {
        let global_done = self.thread_stats_global_done()?;
        let has_dirty: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM thread_stats WHERE dirty=1)",
            [],
            |row| row.get(0),
        )?;
        if global_done && !has_dirty {
            return Ok(true);
        }
        self.backfill_thread_stats_chunk(limit_events)
    }

    /// Processes at most `limit_events` historical `events` rows (and at most
    /// 2 MiB / 25 ms) toward either the global upgrade backfill or one dirty
    /// thread's resumable repair, so every call holds the store lock for a
    /// bounded slice of work. Returns `true` when the global backfill is
    /// complete and no dirty rows remain.
    pub fn backfill_thread_stats_chunk(&mut self, limit_events: usize) -> Result<bool> {
        const BYTE_BUDGET: usize = 2 * 1024 * 1024;
        const TIME_BUDGET: Duration = Duration::from_millis(25);
        let limit = limit_events.max(1) as i64;
        let started = Instant::now();
        let tx = self.conn.write_transaction()?;
        let progress: Option<(i64, bool)> = tx
            .query_row(
                "SELECT through, done FROM maintenance WHERE task=?1",
                [THREAD_STATS_BACKFILL],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((through, false)) = progress {
            let mut stmt = tx.prepare(
                "SELECT seq, thread_id,
                    CASE WHEN json_valid(body)
                        AND json_extract(body,'$.kind') IN ('usage','context','compaction','edit','command','head','skillRead')
                    THEN body ELSE NULL END
                 FROM events WHERE seq <= ?1 ORDER BY seq DESC LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![through, limit])?;
            let mut min_seq = through;
            let mut seen = 0_i64;
            let mut bytes = 0_usize;
            let mut exhausted = true;
            let mut deltas: BTreeMap<String, (i64, i64, i64, i64, i64)> = BTreeMap::new();
            let mut edit_files: Vec<(String, String)> = Vec::new();
            let mut skills: Vec<(String, String)> = Vec::new();
            let mut latest_context: BTreeMap<String, String> = BTreeMap::new();
            let mut latest_head: BTreeMap<String, String> = BTreeMap::new();
            let mut usage_events: BTreeMap<String, Vec<(bool, Option<String>)>> = BTreeMap::new();
            while let Some(row) = rows.next()? {
                let seq: i64 = row.get(0)?;
                let thread_id: Option<String> = row.get(1)?;
                let body: Option<String> = row.get(2)?;
                min_seq = min_seq.min(seq);
                seen += 1;
                if let (Some(thread_id), Some(body)) = (thread_id, body) {
                    bytes += body.len();
                    if let Ok(value) = serde_json::from_str::<Value>(&body) {
                        match value["kind"].as_str() {
                            Some("edit") => {
                                let entry = deltas.entry(thread_id.clone()).or_default();
                                entry.0 += 1;
                                entry.1 += value["added"].as_i64().unwrap_or(0);
                                entry.2 += value["removed"].as_i64().unwrap_or(0);
                                if let Some(path) = value["path"].as_str() {
                                    edit_files.push((thread_id, path.to_owned()));
                                }
                            }
                            Some("command") => {
                                deltas.entry(thread_id).or_default().3 += 1;
                            }
                            Some("compaction") => {
                                deltas.entry(thread_id.clone()).or_default().4 += 1;
                                usage_events
                                    .entry(thread_id)
                                    .or_default()
                                    .push((true, None));
                            }
                            Some("usage") => {
                                let estimated = value["estimated"] == true;
                                usage_events
                                    .entry(thread_id)
                                    .or_default()
                                    .push((estimated, Some(body)));
                            }
                            Some("context") => {
                                latest_context.entry(thread_id).or_insert(body);
                            }
                            Some("head") => {
                                latest_head.entry(thread_id).or_insert(body);
                            }
                            Some("skillRead") => {
                                if let Some(path) = value["path"].as_str() {
                                    skills.push((thread_id, path.to_owned()));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if seen >= limit || bytes >= BYTE_BUDGET || started.elapsed() >= TIME_BUDGET {
                    exhausted = false;
                    break;
                }
            }
            drop(rows);
            drop(stmt);
            for (thread_id, (edits, added, removed, commands, compactions)) in deltas {
                tx.execute(
                    "INSERT INTO thread_stats(thread_id, edits, added, removed, commands, compactions)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(thread_id) DO UPDATE SET
                         edits = edits + excluded.edits,
                         added = added + excluded.added,
                         removed = removed + excluded.removed,
                         commands = commands + excluded.commands,
                         compactions = compactions + excluded.compactions",
                    params![thread_id, edits, added, removed, commands, compactions],
                )?;
            }
            for (thread_id, path) in edit_files {
                tx.execute(
                    "INSERT INTO thread_edit_files(thread_id, path) VALUES(?1, ?2)
                     ON CONFLICT(thread_id, path) DO NOTHING",
                    params![thread_id, path],
                )?;
            }
            for (thread_id, path) in skills {
                tx.execute(
                    "INSERT INTO thread_skills(thread_id, path) VALUES(?1, ?2)
                     ON CONFLICT(thread_id, path) DO NOTHING",
                    params![thread_id, path],
                )?;
            }
            for (thread_id, body) in latest_context {
                tx.execute(
                    "INSERT INTO thread_stats(thread_id, context) VALUES(?1, ?2)
                     ON CONFLICT(thread_id) DO UPDATE SET
                         context = coalesce(thread_stats.context, excluded.context)",
                    params![thread_id, body],
                )?;
            }
            for (thread_id, body) in latest_head {
                tx.execute(
                    "INSERT INTO thread_stats(thread_id, head) VALUES(?1, ?2)
                     ON CONFLICT(thread_id) DO UPDATE SET
                         head = coalesce(thread_stats.head, excluded.head)",
                    params![thread_id, body],
                )?;
            }
            for (thread_id, events) in usage_events {
                let current: Option<(Option<String>, Option<String>, bool)> = tx
                    .query_row(
                        "SELECT usage_latest, usage_measured, usage_sealed FROM thread_stats WHERE thread_id=?1",
                        [&thread_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                let (mut latest, mut measured, mut sealed) = current.unwrap_or((None, None, false));
                for (flag, body) in events {
                    if sealed {
                        break;
                    }
                    match body {
                        None => {
                            sealed = true;
                        }
                        Some(body) => {
                            if latest.is_none() {
                                latest = Some(body.clone());
                            }
                            if !flag {
                                if measured.is_none() {
                                    measured = Some(body);
                                }
                                sealed = true;
                            }
                        }
                    }
                }
                tx.execute(
                    "INSERT INTO thread_stats(thread_id, usage_latest, usage_measured, usage_sealed)
                     VALUES(?1, ?2, ?3, ?4)
                     ON CONFLICT(thread_id) DO UPDATE SET
                         usage_latest = excluded.usage_latest,
                         usage_measured = excluded.usage_measured,
                         usage_sealed = excluded.usage_sealed",
                    params![thread_id, latest, measured, i64::from(sealed)],
                )?;
            }
            let next_through = if exhausted { 0 } else { min_seq - 1 };
            let done = next_through <= 0;
            tx.execute(
                "INSERT INTO maintenance(task, through, done) VALUES(?1, ?2, ?3)
                 ON CONFLICT(task) DO UPDATE SET through=excluded.through, done=excluded.done",
                params![THREAD_STATS_BACKFILL, next_through.max(0), i64::from(done)],
            )?;
            let has_dirty: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM thread_stats WHERE dirty=1)",
                [],
                |row| row.get(0),
            )?;
            tx.commit()?;
            return Ok(done && !has_dirty);
        }

        let dirty_row: Option<(String, i64)> = tx
            .query_row(
                "SELECT thread_id, dirty_cursor FROM thread_stats
                 WHERE dirty=1 ORDER BY thread_id LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((id, mut cursor)) = dirty_row else {
            tx.commit()?;
            return Ok(true);
        };
        if cursor <= -2 {
            let deleted_files = tx.execute(
                "DELETE FROM thread_edit_files WHERE rowid IN
                 (SELECT rowid FROM thread_edit_files WHERE thread_id=?1 LIMIT ?2)",
                params![&id, limit],
            )? as i64;
            let deleted_skills = tx.execute(
                "DELETE FROM thread_skills WHERE rowid IN
                 (SELECT rowid FROM thread_skills WHERE thread_id=?1 LIMIT ?2)",
                params![&id, limit],
            )? as i64;
            if deleted_files >= limit || deleted_skills >= limit {
                tx.commit()?;
                return Ok(false);
            }
            cursor = -1;
        }
        if cursor == -1 {
            let through: i64 = tx.query_row(
                "SELECT coalesce(max(seq), 0) FROM events INDEXED BY events_thread WHERE thread_id=?1",
                [&id],
                |row| row.get(0),
            )?;
            cursor = through;
            tx.execute(
                "UPDATE thread_stats
                 SET edits=0, added=0, removed=0, commands=0, compactions=0,
                     usage_latest=NULL, usage_measured=NULL, usage_sealed=0,
                     context=NULL, head=NULL,
                     dirty_cursor=?2, dirty_through=?2
                 WHERE thread_id=?1",
                params![&id, through],
            )?;
        }
        let mut stmt = tx.prepare(
            "SELECT seq,
                CASE WHEN json_valid(body)
                    AND json_extract(body,'$.kind') IN ('usage','context','compaction','edit','command','head','skillRead')
                THEN body ELSE NULL END
             FROM events INDEXED BY events_thread
             WHERE thread_id=?1 AND seq <= ?2
             ORDER BY seq DESC LIMIT ?3",
        )?;
        let mut rows = stmt.query(params![&id, cursor, limit])?;
        let mut seen = 0_i64;
        let mut bytes = 0_usize;
        let mut exhausted = true;
        let mut min_seq = cursor;
        let (mut edits, mut added, mut removed, mut commands, mut compactions) = (0, 0, 0, 0, 0);
        let mut edit_files: Vec<String> = Vec::new();
        let mut skills: Vec<String> = Vec::new();
        let mut chunk_context: Option<String> = None;
        let mut chunk_head: Option<String> = None;
        let mut usage_events: Vec<(bool, Option<String>)> = Vec::new();
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let body: Option<String> = row.get(1)?;
            min_seq = min_seq.min(seq);
            seen += 1;
            if let Some(body) = body {
                bytes += body.len();
                if let Ok(value) = serde_json::from_str::<Value>(&body) {
                    match value["kind"].as_str() {
                        Some("edit") => {
                            edits += 1;
                            added += value["added"].as_i64().unwrap_or(0);
                            removed += value["removed"].as_i64().unwrap_or(0);
                            if let Some(path) = value["path"].as_str() {
                                edit_files.push(path.to_owned());
                            }
                        }
                        Some("command") => commands += 1,
                        Some("compaction") => {
                            compactions += 1;
                            usage_events.push((true, None));
                        }
                        Some("usage") => {
                            let estimated = value["estimated"] == true;
                            usage_events.push((estimated, Some(body)));
                        }
                        Some("context") => {
                            if chunk_context.is_none() {
                                chunk_context = Some(body);
                            }
                        }
                        Some("head") => {
                            if chunk_head.is_none() {
                                chunk_head = Some(body);
                            }
                        }
                        Some("skillRead") => {
                            if let Some(path) = value["path"].as_str() {
                                skills.push(path.to_owned());
                            }
                        }
                        _ => {}
                    }
                }
            }
            if seen >= limit || bytes >= BYTE_BUDGET || started.elapsed() >= TIME_BUDGET {
                exhausted = false;
                break;
            }
        }
        drop(rows);
        drop(stmt);
        let (mut usage_latest, mut usage_measured, mut usage_sealed): (
            Option<String>,
            Option<String>,
            bool,
        ) = tx.query_row(
            "SELECT usage_latest, usage_measured, usage_sealed FROM thread_stats WHERE thread_id=?1",
            [&id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        for (flag, body) in usage_events {
            if usage_sealed {
                break;
            }
            match body {
                None => {
                    usage_sealed = true;
                }
                Some(body) => {
                    if usage_latest.is_none() {
                        usage_latest = Some(body.clone());
                    }
                    if !flag {
                        if usage_measured.is_none() {
                            usage_measured = Some(body);
                        }
                        usage_sealed = true;
                    }
                }
            }
        }
        let next_cursor = if exhausted { 0 } else { min_seq - 1 };
        let finished = next_cursor <= 0;
        tx.execute(
            "UPDATE thread_stats
             SET edits = edits + ?2,
                 added = added + ?3,
                 removed = removed + ?4,
                 commands = commands + ?5,
                 compactions = compactions + ?6,
                 usage_latest = ?7,
                 usage_measured = ?8,
                 usage_sealed = ?9,
                 context = coalesce(context, ?10),
                 head = coalesce(head, ?11),
                 backfilled = CASE WHEN ?12 THEN 1 ELSE backfilled END,
                 dirty = CASE WHEN ?12 THEN 0 ELSE 1 END,
                 dirty_cursor = CASE WHEN ?12 THEN 0 ELSE ?13 END,
                 dirty_through = CASE WHEN ?12 THEN 0 ELSE dirty_through END
             WHERE thread_id=?1",
            params![
                &id,
                edits,
                added,
                removed,
                commands,
                compactions,
                usage_latest,
                usage_measured,
                i64::from(usage_sealed),
                chunk_context,
                chunk_head,
                finished,
                next_cursor
            ],
        )?;
        for path in edit_files {
            tx.execute(
                "INSERT INTO thread_edit_files(thread_id, path) VALUES(?1, ?2)
                 ON CONFLICT(thread_id, path) DO NOTHING",
                params![&id, path],
            )?;
        }
        for path in skills {
            tx.execute(
                "INSERT INTO thread_skills(thread_id, path) VALUES(?1, ?2)
                 ON CONFLICT(thread_id, path) DO NOTHING",
                params![&id, path],
            )?;
        }
        let has_more_dirty: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM thread_stats WHERE dirty=1)",
            [],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok(!has_more_dirty)
    }

    fn context_usage(&self, id: &str) -> Result<Option<Value>> {
        let latest = rows(
            &self.conn,
            "SELECT body FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('usage','compaction') ORDER BY seq DESC LIMIT 1",
            [id],
        )?.pop();
        let Some(mut usage) = latest.filter(|event| event["kind"] == "usage") else {
            return Ok(None);
        };
        if usage["estimated"] == true {
            let measured = rows(
                &self.conn,
                "SELECT body FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('usage','compaction') AND json_extract(body,'$.estimated') IS NOT 1 ORDER BY seq DESC LIMIT 1",
                [id],
            )?.pop();
            if let Some(measured) = measured.filter(|event| event["kind"] == "usage") {
                usage["used"] = measured["used"].clone();
                usage["estimated"] = json!(false);
            }
        }
        Ok(Some(usage))
    }

    pub fn edit_activity(
        &self,
        thread_id: Option<&str>,
    ) -> Result<BTreeMap<String, ThreadActivity>> {
        if let Some(id) = thread_id {
            if let Some(row) = self.read_materialized_stats(id)? {
                let mut activity = BTreeMap::new();
                if row.edits > 0 {
                    let files: Vec<String> = self
                        .conn
                        .prepare(
                            "SELECT path FROM thread_edit_files WHERE thread_id=?1 ORDER BY path",
                        )?
                        .query_map([id], |row| row.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    activity.insert(
                        id.to_owned(),
                        ThreadActivity {
                            edits: row.edits as u64,
                            added: row.added as u64,
                            removed: row.removed as u64,
                            files,
                        },
                    );
                }
                return Ok(activity);
            }
            return self.edit_activity_from_events(Some(id));
        }
        if self.thread_stats_global_done()? {
            let mut activity = BTreeMap::new();
            let mut query = self.conn.prepare(
                "SELECT thread_id, edits, added, removed FROM thread_stats WHERE dirty=0 AND edits>0",
            )?;
            let stat_rows = query.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            for row in stat_rows {
                let (id, edits, added, removed) = row?;
                activity.insert(
                    id,
                    ThreadActivity {
                        edits: edits as u64,
                        added: added as u64,
                        removed: removed as u64,
                        files: Vec::new(),
                    },
                );
            }
            let mut file_query = self.conn.prepare(
                "SELECT thread_id, path FROM thread_edit_files ORDER BY thread_id, path",
            )?;
            let file_rows = file_query.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in file_rows {
                let (id, path) = row?;
                if let Some(entry) = activity.get_mut(&id) {
                    entry.files.push(path);
                }
            }
            let dirty: Vec<String> = self
                .conn
                .prepare("SELECT thread_id FROM thread_stats WHERE dirty=1")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for id in dirty {
                if let Some(entry) = self.edit_activity_from_events(Some(&id))?.remove(&id) {
                    activity.insert(id, entry);
                }
            }
            return Ok(activity);
        }
        self.edit_activity_from_events(None)
    }

    fn edit_activity_from_events(
        &self,
        thread_id: Option<&str>,
    ) -> Result<BTreeMap<String, ThreadActivity>> {
        let filter = if thread_id.is_some() {
            "AND thread_id=?1"
        } else {
            ""
        };
        let mut query = self.conn.prepare(&format!(
            "SELECT thread_id,json_object('edits',count(*),
                'added',coalesce(sum(json_extract(body,'$.added')),0),
                'removed',coalesce(sum(json_extract(body,'$.removed')),0),
                'files',json_group_array(DISTINCT json_extract(body,'$.path'))
                    FILTER (WHERE json_extract(body,'$.path') IS NOT NULL))
             FROM events INDEXED BY events_kind_thread WHERE json_extract(body,'$.kind')='edit'
                 {filter} GROUP BY thread_id"
        ))?;
        let rows = query.query_map(rusqlite::params_from_iter(thread_id), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut activity = BTreeMap::new();
        for row in rows {
            let (id, body) = row?;
            activity.insert(
                id,
                serde_json::from_str(&body).context("decoding thread edit totals")?,
            );
        }
        Ok(activity)
    }

    pub fn artifact_export(&self, owner: &str, id: &str) -> Result<(PathBuf, String)> {
        let artifact = self
            .owned("artifacts", owner, &json!({"id": id}))?
            .context("Document not found in this thread")?;
        let id = Uuid::parse_str(id).context("Invalid document ID for Markdown export")?;
        let revision = artifact["revision"]
            .as_u64()
            .context("Document has no revision")?;
        let path = self
            .archive
            .join("exports")
            .join(format!("{id}-r{revision}.md"));
        Ok((path, required(&artifact, "text")?.to_owned()))
    }

    pub fn update_note(&mut self, owner: &str, input: &Value) -> Result<Value> {
        required(input, "id")?;
        let existing = self.owned("artifacts", owner, input)?;
        check_revision(&existing, input)?;
        let mut note = existing.context("Note not found in this thread")?;
        if note["kind"] == "plan" {
            bail!("Use update_plan to edit a plan");
        }
        if note["kind"] == "brief" {
            note = self.restore_brief_html(note)?;
        }
        note["title"] = json!(required(input, "name")?);
        if let Some(overview) = input.get("overview") {
            note["summary"] = overview.clone();
        }
        if let Some(text) = input.get("plan") {
            if note["kind"] == "brief"
                && let Some(raw) = text.as_str()
            {
                let had_html = note
                    .get("html")
                    .or_else(|| note.get("recoveredHtml"))
                    .and_then(Value::as_str)
                    .is_some_and(|h| !h.is_empty());
                let explicit_markdown =
                    input.get("format").and_then(Value::as_str) == Some("markdown");
                let title = note["title"].as_str().unwrap_or("");
                let summary = note["summary"].as_str().unwrap_or("");
                let (markdown, html) = crate::briefs::split_brief_body(raw, title, summary)?;
                if had_html && html.is_none() && !explicit_markdown {
                    bail!(
                        "This brief is an HTML brief; update River Pilot to edit its HTML source or explicitly convert it to Markdown."
                    );
                }
                note["text"] = json!(markdown);
                if let Some(html) = html {
                    note["html"] = Value::String(html);
                    note["format"] = Value::Null;
                } else {
                    note["html"] = Value::Null;
                    if had_html {
                        note["format"] = json!("markdown");
                    }
                }
            } else {
                note["text"] = text.clone();
            }
        }
        let saved = self.update_artifact(owner, &note)?;
        if saved["kind"] == "brief" {
            self.restore_brief_html(saved)
        } else {
            Ok(saved)
        }
    }

    pub fn update_artifact(&mut self, owner: &str, input: &Value) -> Result<Value> {
        self.writable(owner)?;
        self.thread(owner)?;
        let title = required(input, "title")?;
        let text = required(input, "text")?;
        let summary = required(input, "summary")?;
        let html_len = input
            .get("html")
            .and_then(Value::as_str)
            .map_or(0, str::len);
        if text.len().saturating_add(html_len) > 2 * 1024 * 1024 {
            bail!("Artifact exceeds the 2 MiB limit");
        }
        let kind = required(input, "kind")?;
        if !["plan", "brief", "benchmark", "handoff"].contains(&kind) {
            bail!("Unknown artifact kind: {kind}");
        }
        let existing = self.owned("artifacts", owner, input)?;
        let revision = check_revision(&existing, input)?;
        let id = existing
            .as_ref()
            .and_then(|v| v["id"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let mut artifact = json!({"id":id,"threadId":owner,"kind":kind,"title":title,"text":text,"summary":summary,"todos":input.get("todos").cloned().unwrap_or_else(|| json!([])),"revision":revision,"at":self.now()?});
        if kind == "plan" {
            if let Some(previous_owners) = existing
                .as_ref()
                .and_then(|value| value.get("previousOwners"))
            {
                artifact["previousOwners"] = previous_owners.clone();
            }
            for key in ["builtRevision", "buildRequest"] {
                if let Some(value) = existing.as_ref().and_then(|existing| existing.get(key)) {
                    artifact[key] = value.clone();
                }
            }
            let state: crate::plans::PlanState = serde_json::from_value(
                input
                    .get("state")
                    .or_else(|| existing.as_ref().and_then(|v| v.get("state")))
                    .cloned()
                    .unwrap_or_else(|| json!("active")),
            )?;
            artifact["state"] = json!(state);
            artifact["trashed"] = input
                .get("trashed")
                .or_else(|| existing.as_ref().and_then(|v| v.get("trashed")))
                .cloned()
                .unwrap_or(json!(false));
        } else if kind == "brief" {
            for key in ["unread", "archived"] {
                if let Some(value) = input
                    .get(key)
                    .or_else(|| existing.as_ref().and_then(|v| v.get(key)))
                    .and_then(Value::as_bool)
                {
                    artifact[key] = json!(value);
                }
            }
            match input.get("html") {
                Some(Value::String(html)) if !html.is_empty() => {
                    artifact["html"] = json!(html);
                }
                Some(Value::Null) => {}
                Some(_) => {}
                None => {
                    if let Some(Value::String(html)) = existing.as_ref().and_then(|v| v.get("html"))
                        && !html.is_empty()
                    {
                        artifact["html"] = json!(html);
                    }
                }
            }
            if artifact.get("html").is_none() {
                let format = match input.get("format") {
                    Some(Value::String(fmt)) if fmt == "markdown" => Some("markdown"),
                    Some(_) => None,
                    None => existing
                        .as_ref()
                        .and_then(|v| v.get("format"))
                        .and_then(Value::as_str)
                        .filter(|fmt| *fmt == "markdown"),
                };
                if let Some(fmt) = format {
                    artifact["format"] = json!(fmt);
                }
            }
        }
        let write_artifact = |store: &mut Self| -> Result<usize> {
            let tx = store.conn.transaction()?;
            tx.execute("INSERT INTO artifacts VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET body=excluded.body",params![id,owner,artifact.to_string()])?;
            let mut revoked_shares = 0usize;
            if artifact["trashed"] == true {
                tx.execute("UPDATE threads SET body=json_set(body,'$.document','') WHERE id=?1 AND json_extract(body,'$.document')=?2", params![owner,format!("artifact:{id}")])?;
                revoked_shares =
                    crate::artifact_shares::mark_target_shares_pending_revoke_conn(&tx, kind, &id)?;
                if revoked_shares > 0 {
                    crate::store::sync_flag_schema_version_conn(&tx)?;
                }
            }
            tx.execute(
                "INSERT INTO artifact_revisions VALUES(?1,?2,?3)",
                params![id, revision, artifact.to_string()],
            )?;
            tx.execute(
                "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'artifact',?2,?3)",
                params![owner, format!("{title}: {summary}"), artifact.to_string()],
            )?;
            tx.commit()?;
            Ok(revoked_shares)
        };
        let revoked_shares = if self.conn.is_autocommit()
            && artifact["trashed"] == true
            && crate::artifact_shares::target_has_active_or_in_flight_shares_conn(
                &self.conn, kind, &id,
            )? {
            self.with_durable_commit(write_artifact)?
        } else {
            write_artifact(self)?
        };
        if revoked_shares > 0 {
            self.queue_target_share_revoke_notify(kind, &id);
        }
        Ok(artifact)
    }

    pub fn record_milestone(&mut self, owner: &str, input: &Value) -> Result<Value> {
        self.writable(owner)?;
        self.thread(owner)?;
        let title = required(input, "title")?;
        let kind = required(input, "kind")?;
        let state = required(input, "state")?;
        if ![
            "feature",
            "bug",
            "investigation",
            "triage",
            "benchmark",
            "cleanup",
        ]
        .contains(&kind)
        {
            bail!("Unknown milestone kind: {kind}");
        }
        if !["planned", "completed", "abandoned"].contains(&state) {
            bail!("Unknown milestone state: {state}");
        }
        let evidence: Vec<String> = serde_json::from_value(input["evidence"].clone())
            .context("Evidence must be an array of references")?;
        if state == "completed"
            && (evidence.is_empty() || evidence.iter().any(|s| s.trim().is_empty()))
        {
            bail!("A completed milestone needs an evidence reference");
        }
        let existing = self.owned("milestones", owner, input)?;
        let revision = check_revision(&existing, input)?;
        let id = existing
            .as_ref()
            .and_then(|v| v["id"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let now = self.now()?;
        let occurred = existing
            .as_ref()
            .filter(|v| v["state"] == state)
            .map(|v| v["occurredAt"].clone())
            .unwrap_or_else(|| json!(now));
        let milestone = json!({"id":id,"threadId":owner,"title":title,"kind":kind,"state":state,"evidence":evidence,"area":input["area"].as_str().unwrap_or(""),"at":now,"occurredAt":occurred,"revision":revision});
        let tx = self.conn.transaction()?;
        tx.execute("INSERT INTO milestones VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET body=excluded.body",params![id,owner,milestone.to_string()])?;
        tx.execute(
            "INSERT INTO milestone_revisions VALUES(?1,?2,?3)",
            params![id, revision, milestone.to_string()],
        )?;
        tx.execute(
            "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'milestone',?2,?3)",
            params![owner, format!("{state}: {title}"), milestone.to_string()],
        )?;
        tx.commit()?;
        Ok(milestone)
    }

    fn owned(&self, table: &str, owner: &str, input: &Value) -> Result<Option<Value>> {
        let Some(id) = input["id"].as_str().filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        let value = rows(
            &self.conn,
            &format!("SELECT body FROM {table} WHERE id=?1"),
            [id],
        )?
        .pop()
        .context("Owned item not found")?;
        if value["threadId"].as_str() != Some(owner) {
            bail!("This item belongs to another thread; references do not grant ownership");
        }
        Ok(Some(value))
    }

    pub fn revisions(&self, owner: &str, id: &str) -> Result<Vec<Value>> {
        self.owned("artifacts", owner, &json!({"id":id}))?;
        rows(
            &self.conn,
            "SELECT body FROM artifact_revisions WHERE id=?1 ORDER BY revision DESC",
            [id],
        )
    }

    /// The thread that owns PRs attached from `id`: its top-level ancestor
    /// when it does delegated work, otherwise `id` itself. A published
    /// thread's conversation keeps its own PRs.
    pub fn pr_owner(&self, id: &str) -> Result<String> {
        let mut thread = self.thread(id)?;
        let mut seen = std::collections::HashSet::from([thread.id.clone()]);
        while thread.delegated()
            && let Some(parent) = thread.parent.as_deref()
            && seen.insert(parent.to_owned())
            && let Ok(ancestor) = self.thread(parent)
        {
            thread = ancestor;
        }
        Ok(thread.id)
    }

    /// The open PR a tool call from `caller` means when it names none: the
    /// one `caller` attached itself, else the first open PR its owner holds.
    pub fn attached_pr(&self, caller: &str) -> Result<Option<String>> {
        let owner = self.pr_owner(caller)?;
        let mut open: Vec<Value> = rows(
            &self.conn,
            "SELECT body FROM prs WHERE thread_id=?1 AND json_extract(body,'$.state')='OPEN' ORDER BY rowid DESC",
            [&owner],
        )?;
        open.sort_by_key(|pr| pr["via"] != caller);
        open.first()
            .map(|pr| Ok(required(pr, "url")?.to_owned()))
            .transpose()
    }

    pub fn save_pr(&mut self, attacher: &str, mut pr: Value) -> Result<Value> {
        let owner = self.pr_owner(attacher)?;
        self.writable(&owner)?;
        let id = required(&pr, "id")?.to_owned();
        let existing: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT thread_id, json_extract(body,'$.via') FROM prs WHERE id=?1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let via = match &existing {
            Some((current, _)) if *current != owner => {
                bail!("PR already belongs to thread {current}; detach it there first")
            }
            Some((_, via)) => via.clone(),
            None => (attacher != owner).then(|| attacher.to_owned()),
        };
        pr["threadId"] = json!(owner);
        if let Some(via) = &via {
            pr["via"] = json!(via);
        }
        let now = self.now()?;
        let previous = rows(&self.conn, "SELECT body FROM prs WHERE id=?1", [&id])?.pop();
        pr["lastCheckedAt"] = json!(now);
        // Mirror `requiredChecksError` into legacy `error` on persisted rows so
        // pre-upgrade relay daemons (`mobile_dashboard::format_peer_dashboard`
        // reading `pr_index`) and rollback builds emit `checkUnavailable: true`
        // instead of letting phone clients classify unknown-required-checks PRs
        // as Ready to merge. New readers distinguish this degraded lookup from
        // a full PR fetch failure via `requiredChecksError`.
        pr["error"] = pr["requiredChecksError"]
            .as_str()
            .filter(|e| !e.is_empty())
            .map(|e| json!(e))
            .unwrap_or(Value::Null);
        crate::needs_human::mark_unknown_since(&mut pr, previous.as_ref(), &now);
        let kind = crate::needs_human::pr_kind(&pr);
        pr["needsHumanSince"] = if kind.is_some()
            && previous
                .as_ref()
                .is_some_and(|previous| crate::needs_human::pr_kind(previous) == kind)
        {
            previous
                .as_ref()
                .and_then(|previous| previous["needsHumanSince"].as_str())
                .map(|since| json!(since))
                .unwrap_or_else(|| json!(now))
        } else if kind.is_some() {
            json!(now)
        } else {
            Value::Null
        };
        self.observe_needs_pr(&pr)?;
        let mut stored_pr = pr.clone();
        if stored_pr["requiredChecksError"]
            .as_str()
            .is_some_and(|e| !e.is_empty())
        {
            let failures = previous
                .as_ref()
                .and_then(|prev| prev["failures"].as_i64())
                .unwrap_or(0)
                .saturating_add(1)
                .clamp(1, 6);
            let delay = chrono::TimeDelta::seconds(((60_u64 << failures).min(3600)) as i64);
            if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(&now) {
                let retry_at = (parsed.with_timezone(&chrono::Utc) + delay)
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                stored_pr["failures"] = json!(failures);
                stored_pr["retryAt"] = json!(retry_at);
            }
        }
        let attached = match (&existing, &via) {
            (Some(_), _) => None,
            (None, Some(via)) => Some(format!(
                "Attached {} via {}",
                pr["url"].as_str().unwrap_or_default(),
                self.thread(via)?.title
            )),
            (None, None) => Some(format!(
                "Attached {}",
                pr["url"].as_str().unwrap_or_default()
            )),
        };
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO prs VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            params![id, owner, stored_pr.to_string()],
        )?;
        if let Some(text) = attached {
            let mut data = pr.clone();
            if let Some(object) = data.as_object_mut() {
                object.remove("body");
            }
            data["actorKind"] = json!("thread");
            data["actorThread"] = json!(attacher);
            tx.execute(
                "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'pr',?2,?3)",
                params![owner, text, data.to_string()],
            )?;
        }
        if let Some(at) = pr["mergedAt"].as_str() {
            let mut data = pr.clone();
            if let Some(object) = data.as_object_mut() {
                object.remove("body");
            }
            data["actorKind"] = json!("system");
            data["actorThread"] = Value::Null;
            tx.execute("INSERT OR IGNORE INTO journal(at,thread_id,kind,text,data,source) VALUES(?1,?2,'merged',?3,?4,?5)",params![at,owner,pr["title"].as_str().unwrap_or_default(),data.to_string(),format!("merge:{id}:{at}")])?;
        }
        tx.commit()?;
        Ok(pr)
    }

    pub fn refresh_pr(&mut self, caller: &str, pr: Value) -> Result<bool> {
        let owner = self.pr_owner(caller)?;
        let id = required(&pr, "id")?;
        let attached: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM prs WHERE id=?1 AND thread_id=?2)",
            params![id, owner],
            |row| row.get(0),
        )?;
        if !attached {
            return Ok(false);
        }
        self.save_pr(&owner, pr)?;
        Ok(true)
    }

    pub fn detach_pr(&mut self, caller: &str, url: &str) -> Result<bool> {
        let owner = self.pr_owner(caller)?;
        self.writable(&owner)?;
        let tx = self.conn.write_transaction()?;
        let current: Option<String> = tx
            .query_row("SELECT thread_id FROM prs WHERE id=?1", [url], |row| {
                row.get(0)
            })
            .optional()?;
        let Some(current) = current else {
            return Ok(false);
        };
        if current != owner {
            bail!("PR {url} belongs to thread {current}, not {owner}");
        }
        tx.execute(
            "DELETE FROM prs WHERE id=?1 AND thread_id=?2",
            params![url, owner],
        )?;
        tx.execute(
            "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'pr',?2,?3)",
            params![
                owner,
                format!("Detached {url}"),
                json!({"url": url, "action": "detach", "by": caller}).to_string()
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn migrate_pr_owners(&mut self) -> Result<usize> {
        let rows: Vec<(String, String)> = self
            .conn
            .prepare("SELECT id, thread_id FROM prs")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut moves = Vec::new();
        for (id, current) in rows {
            let owner = self.pr_owner(&current)?;
            if owner != current {
                moves.push((id, current, owner));
            }
        }
        let tx = self.conn.transaction()?;
        for (id, current, owner) in &moves {
            tx.execute(
                "UPDATE prs SET thread_id=?2, body=json_set(body,'$.threadId',?2,'$.via',coalesce(json_extract(body,'$.via'),?3)) WHERE id=?1",
                params![id, owner, current],
            )?;
        }
        tx.commit()?;
        Ok(moves.len())
    }

    pub fn pr_error(&mut self, caller: &str, id: &str, error: &str) -> Result<()> {
        let owner = self.pr_owner(caller)?;
        self.writable(&owner)?;
        let Some(current) = rows(
            &self.conn,
            "SELECT body FROM prs WHERE id=?1 AND thread_id=?2",
            [id, &owner],
        )?
        .pop() else {
            return Ok(());
        };
        let failures = current["failures"]
            .as_i64()
            .unwrap_or(0)
            .saturating_add(1)
            .clamp(1, 6);
        let delay = format!("+{} seconds", (60_u64 << failures).min(3600));
        self.conn.execute("UPDATE prs SET body=json_set(body,'$.error',?2,'$.failures',?3,'$.retryAt',strftime('%Y-%m-%dT%H:%M:%fZ','now',?4)) WHERE id=?1",params![id,error,failures,delay])?;
        if let Some(url) = current["url"].as_str().and_then(crate::needs_human::pr_url) {
            self.conn.execute(
                "UPDATE human_decisions SET body=json_set(body,'$.pr.error',?2) WHERE json_extract(body,'$.prUrl')=?1 AND json_extract(body,'$.resolved') IS NOT 1 AND json_extract(body,'$.pr') IS NOT NULL AND thread_id NOT IN (SELECT id FROM threads WHERE json_extract(body,'$.deleted')=1)",
                params![url, error],
            )?;
        }
        Ok(())
    }

    fn live_thread_titles(&self) -> Result<Vec<Value>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, COALESCE(json_extract(body,'$.title'),'') \
             FROM threads \
             WHERE json_extract(body,'$.deleted') IS NOT 1 \
             ORDER BY json_extract(body,'$.position'), id",
        )?;
        stmt.query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "title": row.get::<_, String>(1)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
    }

    fn thread_titles_by_ids(&self, ids: &HashSet<String>) -> Result<Vec<Value>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut sorted: Vec<&str> = ids.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        let mut stmt = self.conn.prepare(
            "SELECT id, COALESCE(json_extract(body,'$.title'),'') \
             FROM threads \
             WHERE id=?1 AND json_extract(body,'$.deleted') IS NOT 1",
        )?;
        let mut threads = Vec::with_capacity(sorted.len());
        for id in sorted {
            if let Some((tid, title)) = stmt
                .query_row([id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .optional()?
            {
                threads.push(json!({"id": tid, "title": title}));
            }
        }
        Ok(threads)
    }

    pub fn pr_index(&self) -> Result<Value> {
        let prs: Vec<Value> = rows(
            &self.conn,
            &format!(
                "SELECT CASE WHEN json_valid(body) AND json_extract(body,'$.state')!='OPEN' \
                              AND json_type(body,'$.checkDetails')='array' \
                             THEN json_set(body,'$.checkDetails',json('[]')) ELSE body END \
                 FROM prs WHERE thread_id NOT IN {DELETED_IDS} \
                 ORDER BY COALESCE(json_extract(body,'$.lastCheckedAt'),'') DESC, id ASC"
            ),
            [],
        )?
        .into_iter()
        .map(crate::pr::lean)
        .collect();
        Ok(json!({
            "prs": prs,
            "threads": self.live_thread_titles()?,
        }))
    }

    /// `pr_index` for a view that lists open PRs only: lean rows, and the
    /// threads they name.
    pub fn open_pr_index(&self) -> Result<Value> {
        let prs: Vec<Value> = rows(
            &self.conn,
            &format!(
                "SELECT body FROM prs \
                 WHERE json_extract(body,'$.state')='OPEN' AND thread_id NOT IN {DELETED_IDS} \
                 ORDER BY COALESCE(json_extract(body,'$.lastCheckedAt'),'') DESC, id ASC"
            ),
            [],
        )?
        .into_iter()
        .map(crate::pr::lean)
        .collect();
        let named: HashSet<String> = prs
            .iter()
            .flat_map(|pr| [pr["threadId"].as_str(), pr["via"].as_str()])
            .flatten()
            .map(str::to_owned)
            .collect();
        Ok(json!({"prs": prs, "threads": self.thread_titles_by_ids(&named)?}))
    }

    /// One byte-bounded page of `pr_index`, ordered by immutable primary key `id ASC`
    /// strictly after `cursor`, with lean PR rows and only the clipped thread titles
    /// named by the rows on this page. Ordering by immutable `id` ensures concurrent
    /// refreshes (`lastCheckedAt` updates) never skip rows across pages and keeps
    /// unchanged pages stable for `since` deltas; callers sort combined rows by
    /// `(lastCheckedAt DESC, id ASC)`.
    pub fn pr_index_page(
        &self,
        open_only: bool,
        cursor: Option<&str>,
        max_bytes: usize,
        withheld: &HashSet<String>,
    ) -> Result<Value> {
        let withheld_pr_keys = self.withheld_pr_url_keys(withheld)?;
        let mut builder = PrIndexPageBuilder::new(max_bytes);
        let mut scan_cursor = cursor.map(str::to_owned);
        loop {
            let batch = self.fetch_pr_index_page_candidates(
                open_only,
                scan_cursor.as_deref(),
                builder.budget,
                withheld,
                &withheld_pr_keys,
            )?;
            let last_scanned = batch.last_scanned_id.clone();
            let more_in_db = batch.more_in_db;
            let page_full = builder.push_batch(batch)?;
            if page_full || !more_in_db {
                return Ok(builder.finish(page_full || more_in_db));
            }
            scan_cursor = last_scanned;
        }
    }

    /// Reads one bounded batch of pre-filtered candidate PR rows directly from SQLite without
    /// invoking `serde_json` under `reader.lock()`. Filters withheld `thread_id`, `via`, and
    /// `withheld_pr_keys` using string lookups before counting toward the candidate cap so
    /// withheld rows never affect page boundaries or `more_in_db`.
    fn fetch_pr_index_page_candidates(
        &self,
        open_only: bool,
        cursor: Option<&str>,
        budget: usize,
        withheld: &HashSet<String>,
        withheld_pr_keys: &HashSet<String>,
    ) -> Result<PrIndexCandidateBatch> {
        // Every lean PR JSON row is well over 80 bytes; fetching `budget / 80 + 32` visible
        // candidates (up to 512) fills the page in one short SQL read unless oversized rows skip.
        let candidate_cap = (budget / 80 + 32).min(512);
        let mut rows_out: Vec<PrIndexCandidate> = Vec::with_capacity(candidate_cap.min(128));
        let mut thread_cache: std::collections::HashMap<String, Option<String>> =
            std::collections::HashMap::new();
        let mut thread_stmt = self.conn.prepare(
            "SELECT COALESCE(json_extract(body,'$.deleted'),0), COALESCE(json_extract(body,'$.title'),'') \
             FROM threads WHERE id=?1",
        )?;
        let mut lookup_title = |tid: &str| -> Result<Option<String>> {
            if withheld.contains(tid) {
                return Ok(None);
            }
            if let Some(cached) = thread_cache.get(tid) {
                return Ok(cached.clone());
            }
            let found = thread_stmt
                .query_row([tid], |row| {
                    let deleted: i64 = row.get(0)?;
                    let title: String = row.get(1)?;
                    Ok((deleted, title))
                })
                .optional()?
                .and_then(|(deleted, title)| {
                    (deleted != 1).then(|| clip_utf8(&title, PR_INDEX_TITLE_MAX_BYTES))
                });
            thread_cache.insert(tid.to_owned(), found.clone());
            Ok(found)
        };

        let sql = match (open_only, cursor.is_some()) {
            (true, false) => {
                "SELECT id, thread_id, \
                        COALESCE(json_extract(body,'$.via'),''), \
                        COALESCE(json_extract(body,'$.url'),''), \
                        body \
                 FROM prs \
                 WHERE json_extract(body,'$.state')='OPEN' \
                 ORDER BY id ASC"
            }
            (true, true) => {
                "SELECT id, thread_id, \
                        COALESCE(json_extract(body,'$.via'),''), \
                        COALESCE(json_extract(body,'$.url'),''), \
                        body \
                 FROM prs \
                 WHERE json_extract(body,'$.state')='OPEN' AND id > ?1 \
                 ORDER BY id ASC"
            }
            (false, false) => {
                "SELECT id, thread_id, \
                        COALESCE(json_extract(body,'$.via'),''), \
                        COALESCE(json_extract(body,'$.url'),''), \
                        CASE WHEN json_valid(body) AND json_extract(body,'$.state')!='OPEN' \
                                  AND json_type(body,'$.checkDetails')='array' \
                             THEN json_set(body,'$.checkDetails',json('[]')) ELSE body END \
                 FROM prs \
                 ORDER BY id ASC"
            }
            (false, true) => {
                "SELECT id, thread_id, \
                        COALESCE(json_extract(body,'$.via'),''), \
                        COALESCE(json_extract(body,'$.url'),''), \
                        CASE WHEN json_valid(body) AND json_extract(body,'$.state')!='OPEN' \
                                  AND json_type(body,'$.checkDetails')='array' \
                             THEN json_set(body,'$.checkDetails',json('[]')) ELSE body END \
                 FROM prs \
                 WHERE id > ?1 \
                 ORDER BY id ASC"
            }
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mut rows_iter = match cursor {
            Some(cursor_id) => stmt.query(params![cursor_id])?,
            None => stmt.query([])?,
        };
        let mut last_scanned_id: Option<String> = None;
        let mut more_in_db = false;
        while let Some(row) = rows_iter.next()? {
            let id: String = row.get(0)?;
            let thread_id: String = row.get(1)?;
            let Some(owner_title) = lookup_title(&thread_id)? else {
                continue;
            };
            if !withheld_pr_keys.is_empty()
                && crate::pr_mentions::pr_url_is_withheld_in_keys(&id, withheld_pr_keys)
            {
                continue;
            }
            let via_raw: String = row.get(2)?;
            let via_id = (!via_raw.is_empty()).then_some(via_raw);
            if via_id.as_deref().is_some_and(|via| withheld.contains(via)) {
                continue;
            }
            let url_raw: String = row.get(3)?;
            if !withheld_pr_keys.is_empty()
                && !url_raw.is_empty()
                && crate::pr_mentions::pr_url_is_withheld_in_keys(&url_raw, withheld_pr_keys)
            {
                continue;
            }
            if rows_out.len() >= candidate_cap {
                more_in_db = true;
                break;
            }
            let via_title = match via_id.as_deref() {
                Some(via) if via != thread_id => lookup_title(via)?,
                _ => None,
            };
            let body_json: String = row.get(4)?;
            last_scanned_id = Some(id.clone());
            rows_out.push(PrIndexCandidate {
                id,
                thread_id,
                owner_title,
                via_id,
                via_title,
                body_json,
            });
        }
        Ok(PrIndexCandidateBatch {
            rows: rows_out,
            last_scanned_id,
            more_in_db,
        })
    }

    pub fn plans(&self) -> Result<Value> {
        Ok(json!({
            "plans": rows(&self.conn, &format!("SELECT body FROM artifacts WHERE thread_id NOT IN {DELETED_IDS} ORDER BY json_extract(body,'$.at') DESC, rowid DESC"), [])?,
            "threads": self.live_threads()?,
            "warps": self.warps()?,
        }))
    }

    /// `plans` as a plan list reads it: each plan as a `plan_summary`, and
    /// only the threads that own one, as a `thread_summary`. A plan's body
    /// comes from `plan`.
    pub fn plan_summaries(&self) -> Result<Value> {
        let plans: Vec<Value> = rows(
            &self.conn,
            &format!("SELECT json_set(json_remove(a.body,'$.text','$.html'),'$.createdAt',json_extract(r.body,'$.at'))
                FROM artifacts a LEFT JOIN artifact_revisions r ON r.id=a.id AND r.revision=1
                WHERE a.thread_id NOT IN {DELETED_IDS} ORDER BY json_extract(a.body,'$.at') DESC, a.rowid DESC"),
            [],
        )?
        .into_iter()
        .map(plan_summary)
        .collect();
        let owners: HashSet<&str> = plans
            .iter()
            .filter_map(|plan| plan["threadId"].as_str())
            .collect();
        let threads = self
            .threads()?
            .iter()
            .filter(|thread| owners.contains(thread.id.as_str()))
            .map(|thread| Ok(thread_summary(&serde_json::to_value(thread)?)))
            .collect::<Result<Vec<Value>>>()?;
        Ok(json!({"plans": plans, "threads": threads, "warps": self.warps()?}))
    }

    /// Recovers a brief's `html` field from `artifact_revisions` when a
    /// rolled-back daemon rewrote the artifact without preserving `html`.
    /// Uses a single bounded `LIMIT 1` lookup so ordinary Markdown brief reads
    /// never deserialize revision history.
    ///
    /// - If `text` is unchanged since the prior HTML revision (e.g. a title-only
    ///   rename on rollback), restores `html` directly.
    /// - If `text` changed during rollback without an explicit `format: "markdown"`
    ///   conversion, preserves the edited Markdown in `text` while exposing the
    ///   prior rich source as `recoveredHtml` (and `recoveredHtmlRevision`) so
    ///   callers can restore HTML or explicitly confirm conversion to Markdown.
    pub(crate) fn restore_brief_html(&self, mut artifact: Value) -> Result<Value> {
        if artifact["kind"] != "brief"
            || artifact
                .get("html")
                .and_then(Value::as_str)
                .is_some_and(|h| !h.is_empty())
            || artifact.get("format").and_then(Value::as_str) == Some("markdown")
        {
            return Ok(artifact);
        }
        let Some(id) = artifact["id"].as_str() else {
            return Ok(artifact);
        };
        let Some(current_rev) = artifact["revision"].as_i64() else {
            return Ok(artifact);
        };
        if current_rev <= 1 {
            return Ok(artifact);
        }
        let Some(current_text) = artifact["text"].as_str() else {
            return Ok(artifact);
        };
        struct PriorBriefRevision {
            html: Option<String>,
            text: Option<String>,
            format: Option<String>,
            revision: i64,
        }
        let prior = self
            .conn
            .query_row(
                "SELECT json_extract(body, '$.html'), json_extract(body, '$.text'), json_extract(body, '$.format'), revision
                 FROM artifact_revisions
                 WHERE id=?1 AND revision<?2
                   AND (json_extract(body, '$.html') IS NOT NULL OR json_extract(body, '$.format')='markdown')
                 ORDER BY revision DESC LIMIT 1",
                params![id, current_rev],
                |r| {
                    Ok(PriorBriefRevision {
                        html: r.get(0)?,
                        text: r.get(1)?,
                        format: r.get(2)?,
                        revision: r.get(3)?,
                    })
                },
            )
            .optional()?;
        if let Some(PriorBriefRevision {
            html: Some(prev_html),
            text: prev_text,
            format: prev_format,
            revision: prev_rev,
        }) = prior
            && !prev_html.is_empty()
            && prev_format.as_deref() != Some("markdown")
        {
            if prev_text.as_deref() == Some(current_text) {
                artifact["html"] = json!(prev_html);
            } else {
                artifact["recoveredHtml"] = json!(prev_html);
                artifact["recoveredHtmlRevision"] = json!(prev_rev);
            }
        }
        Ok(artifact)
    }

    /// Plans and notes matching `id`: an exact match, else every live artifact
    /// whose id begins with `id` when `is_id_prefix(id)` holds.
    pub fn plans_matching(&self, id: &str) -> Result<Vec<Value>> {
        let exact = rows(
            &self.conn,
            &format!("SELECT body FROM artifacts WHERE id=?1 AND {LIVE_ARTIFACT_PREDICATE}"),
            [id],
        )?;
        if !exact.is_empty() || !is_id_prefix(id) {
            return exact
                .into_iter()
                .map(|item| self.restore_brief_html(item))
                .collect();
        }
        // Full 36-char UUIDs cannot match as shorter prefixes; only retry a
        // lowercase exact lookup if the caller supplied uppercase hex (all
        // stored artifact UUIDs are lowercase).
        if id.len() >= 36 {
            if !id.bytes().any(|b| b.is_ascii_uppercase()) {
                return Ok(Vec::new());
            }
            let lower = id.to_ascii_lowercase();
            return rows(
                &self.conn,
                &format!("SELECT body FROM artifacts WHERE id=?1 AND {LIVE_ARTIFACT_PREDICATE}"),
                [lower],
            )?
            .into_iter()
            .map(|item| self.restore_brief_html(item))
            .collect();
        }
        let pattern = format!("{}%", id.to_ascii_lowercase());
        rows(
            &self.conn,
            &format!(
                "SELECT body FROM artifacts WHERE lower(id) LIKE ?1 AND {LIVE_ARTIFACT_PREDICATE}"
            ),
            [pattern],
        )?
        .into_iter()
        .map(|item| self.restore_brief_html(item))
        .collect()
    }

    /// One plan or note by exact id, or `null` when no artifact has that id.
    pub fn plan(&self, id: &str) -> Result<Value> {
        let Some(item) = rows(
            &self.conn,
            &format!("SELECT body FROM artifacts WHERE id=?1 AND {LIVE_ARTIFACT_PREDICATE}"),
            [id],
        )?
        .pop() else {
            return Ok(Value::Null);
        };
        self.restore_brief_html(item)
    }

    pub fn activity(&self, from: &str, to: &str) -> Result<Value> {
        self.activity_scoped(from, to, false)
    }

    pub fn activity_scoped(&self, from: &str, to: &str, owned_only: bool) -> Result<Value> {
        let valid: bool = self.conn.query_row(
            "SELECT COALESCE(julianday(?1)<julianday(?2),0)",
            params![from, to],
            |r| r.get(0),
        )?;
        if !valid {
            bail!("Activity requires a valid start before end (ISO 8601)");
        }
        let owned_filter = if owned_only {
            " AND EXISTS(SELECT 1 FROM threads t WHERE t.id=json_extract(r.body,'$.threadId') AND json_extract(t.body,'$.host')=?3)"
        } else {
            ""
        };
        let records = if owned_only {
            rows(
                &self.conn,
                &format!(
                    "SELECT r.body FROM milestone_revisions r WHERE json_extract(r.body,'$.threadId') NOT IN {DELETED_IDS} AND json_extract(r.body,'$.state') IN ('completed','abandoned') AND julianday(json_extract(r.body,'$.occurredAt'))>=julianday(?1) AND julianday(json_extract(r.body,'$.occurredAt'))<julianday(?2){owned_filter} ORDER BY julianday(json_extract(r.body,'$.occurredAt')) DESC, r.revision DESC"
                ),
                params![from, to, self.host],
            )?
        } else {
            rows(
                &self.conn,
                &format!(
                    "SELECT r.body FROM milestone_revisions r WHERE json_extract(r.body,'$.threadId') NOT IN {DELETED_IDS} AND json_extract(r.body,'$.state') IN ('completed','abandoned') AND julianday(json_extract(r.body,'$.occurredAt'))>=julianday(?1) AND julianday(json_extract(r.body,'$.occurredAt'))<julianday(?2) ORDER BY julianday(json_extract(r.body,'$.occurredAt')) DESC, r.revision DESC"
                ),
                params![from, to],
            )?
        };
        let mut seen = HashSet::new();
        let mut evidence = HashSet::new();
        let mut outcomes = Vec::new();
        for mut value in records {
            let key = value["id"]
                .as_str()
                .context("milestone missing id")?
                .to_owned();
            if !seen.insert(key) {
                continue;
            }
            for reference in value["evidence"]
                .as_array()
                .filter(|_| value["state"] == "completed")
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                evidence.insert(reference.to_owned());
            }
            let current = rows(
                &self.conn,
                "SELECT body FROM milestones WHERE id=?1",
                [value["id"].as_str().context("milestone missing id")?],
            )?
            .pop();
            value["currentState"] = current.map(|v| v["state"].clone()).unwrap_or(Value::Null);
            outcomes.push(value);
        }
        let merges = if owned_only {
            rows(
                &self.conn,
                &format!(
                    "SELECT json_set(data,'$.eventId',id,'$.occurredAt',at,'$.threadId',coalesce(json_extract(data,'$.threadId'),thread_id)) FROM journal WHERE kind='merged' AND thread_id NOT IN {DELETED_IDS} AND julianday(at)>=julianday(?1) AND julianday(at)<julianday(?2) AND (EXISTS(SELECT 1 FROM threads t WHERE t.id=journal.thread_id AND json_extract(t.body,'$.host')=?3) OR EXISTS(SELECT 1 FROM threads tv WHERE tv.id=json_extract(journal.data,'$.via') AND tv.id NOT IN {DELETED_IDS} AND json_extract(tv.body,'$.host')=?3)) ORDER BY at DESC"
                ),
                params![from, to, self.host],
            )?
        } else {
            rows(
                &self.conn,
                &format!(
                    "SELECT json_set(data,'$.eventId',id,'$.occurredAt',at,'$.threadId',coalesce(json_extract(data,'$.threadId'),thread_id)) FROM journal WHERE kind='merged' AND thread_id NOT IN {DELETED_IDS} AND julianday(at)>=julianday(?1) AND julianday(at)<julianday(?2) ORDER BY at DESC"
                ),
                params![from, to],
            )?
        };
        let merges: Vec<_> = merges
            .into_iter()
            .filter(|v| !evidence.contains(v["url"].as_str().unwrap_or_default()))
            .collect();
        let planned = if owned_only {
            rows(
                &self.conn,
                "SELECT m.body FROM milestones m JOIN threads t ON t.id=m.thread_id WHERE json_extract(m.body,'$.state')='planned' AND json_extract(t.body,'$.placement') IS NOT 'retired' AND json_extract(t.body,'$.host')=?1 ORDER BY json_extract(m.body,'$.at') DESC",
                [&self.host],
            )?
        } else {
            rows(
                &self.conn,
                "SELECT m.body FROM milestones m JOIN threads t ON t.id=m.thread_id WHERE json_extract(m.body,'$.state')='planned' AND json_extract(t.body,'$.placement') IS NOT 'retired' ORDER BY json_extract(m.body,'$.at') DESC",
                [],
            )?
        };
        let threads: Vec<Thread> = if owned_only {
            self.live_threads()?
                .into_iter()
                .filter(|t| t.host == self.host)
                .collect()
        } else {
            self.live_threads()?
        };
        Ok(
            json!({"from":from,"to":to,"outcomes":outcomes,"merges":merges,"planned":planned,"threads":threads,"warps":self.warps()?,"coverage":"Recorded completions and observed PR merges. A merge does not confirm deployment."}),
        )
    }

    /// Restores every thread under an archive root (each subdirectory holding a
    /// `manifest.json`), skipping threads already present. A path to a single
    /// thread's directory or manifest restores just that one.
    pub(crate) fn restore_archives_authorized(
        &mut self,
        path: &Path,
        gate: crate::team_sharing::WarpGate<'_>,
    ) -> Result<Vec<crate::model::Thread>> {
        if !path.is_dir() || path.join("manifest.json").exists() {
            return Ok(vec![self.restore_archive_authorized(path, gate)?]);
        }
        let mut restored = Vec::new();
        let mut entries: Vec<_> = fs_err::read_dir(path)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|entry| entry.join("manifest.json").exists())
            .collect();
        entries.sort();
        for entry in entries {
            let id = entry
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if self.thread(id).is_ok() {
                continue;
            }
            restored.push(
                self.restore_archive_authorized(&entry, gate)
                    .with_context(|| format!("restoring {}", entry.display()))?,
            );
        }
        if restored.is_empty() {
            bail!("No archived threads to restore in {}", path.display());
        }
        Ok(restored)
    }

    /// Rebuilds a thread from an archive directory's `manifest.json`, or from
    /// a path to any file in that directory.
    pub(crate) fn restore_archive_authorized(
        &mut self,
        path: &Path,
        gate: crate::team_sharing::WarpGate<'_>,
    ) -> Result<crate::model::Thread> {
        let directory = if path.is_dir() {
            path.to_path_buf()
        } else {
            path.parent()
                .context("archive path has no parent")?
                .to_path_buf()
        };
        let manifest_path = directory.join("manifest.json");
        let archive: Value = serde_json::from_str(&fs_err::read_to_string(&manifest_path)?)
            .with_context(|| format!("decoding {}", manifest_path.display()))?;
        let thread = archived_thread(&archive, &self.host)?;
        crate::modules::require_recognized_flags_for_host(&self.host, &thread.flags)?;
        self.writable(&thread.id)?;
        if self.thread(&thread.id).is_ok() {
            bail!("This thread already exists; restore into a separate data directory");
        }
        if self.conn.is_autocommit() && (thread.no_trace || thread.privacy_locked) {
            self.with_durable_commit(|store| store.insert_manifest(&archive, thread, gate))
        } else {
            self.insert_manifest(&archive, thread, gate)
        }
    }

    /// Takes a thread in from another host's manifest, atomically: on any
    /// error the store is as it was. The thread id is kept: a new id is
    /// created, and a known id whose transcript is a prefix of the incoming
    /// one is replaced in place, as is a moved copy taking the lease back
    /// with an equal transcript from a manifest whose `lease` is newer than
    /// its own. Any other identical
    /// or longer local transcript is left alone, even while it runs, so a
    /// repeated import of a move that already landed answers `Unchanged`. A
    /// diverging one gets a fork at the common prefix.
    pub(crate) fn import_thread_authorized(
        &mut self,
        archive: &Value,
        from_host: &str,
        from_name: &str,
        gate: crate::team_sharing::WarpGate<'_>,
    ) -> Result<(Import, crate::model::Thread)> {
        let incoming = archived_thread(archive, &self.host)?;
        crate::modules::require_recognized_flags_for_host(&self.host, &incoming.flags)?;
        let needs_durable_lock = self.conn.is_autocommit()
            && (incoming.no_trace || incoming.privacy_locked)
            && !self.is_no_trace(&incoming.id)?;
        let run = |store: &mut Self| {
            store.atomically("import_thread", |store| {
                store.import_thread_unatomic(archive, from_host, from_name, gate)
            })
        };
        if needs_durable_lock {
            self.with_durable_commit(run)
        } else {
            run(self)
        }
    }

    /// The local copy of `archive`'s thread when it already holds the
    /// lease and every incoming transcript item: an import of `archive`
    /// would answer `Unchanged`.
    pub fn holding(&self, archive: &Value) -> Result<Option<crate::model::Thread>> {
        let incoming = archived_thread(archive, &self.host)?;
        let Ok(local) = self.thread(&incoming.id) else {
            return Ok(None);
        };
        if local.moved_to.is_some() {
            return Ok(None);
        }
        let incoming_ids: Vec<&str> = archive["transcript"]
            .as_array()
            .context("Archive transcript missing")?
            .iter()
            .map(|item| required(item, "id"))
            .collect::<Result<_>>()?;
        let mut local_ids: Vec<String> =
            crate::fork::inherited_item_ids_and_seqs_conn(&self.conn, &local.id)?
                .into_iter()
                .map(|(item_id, _)| item_id)
                .collect();
        local_ids.extend(
            self.conn
                .prepare("SELECT id FROM items WHERE thread_id=?1 ORDER BY seq")?
                .query_map([&local.id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?,
        );
        let holds = incoming_ids.len() <= local_ids.len()
            && (!incoming.no_trace || local.no_trace)
            && (!incoming.privacy_locked || local.privacy_locked)
            && incoming_ids
                .iter()
                .zip(&local_ids)
                .all(|(incoming, local)| incoming == local);
        Ok(holds.then_some(local))
    }

    fn import_thread_unatomic(
        &mut self,
        archive: &Value,
        from_host: &str,
        from_name: &str,
        gate: crate::team_sharing::WarpGate<'_>,
    ) -> Result<(Import, crate::model::Thread)> {
        let mut incoming = archived_thread(archive, &self.host)?;
        let Ok(local) = self.thread(&incoming.id) else {
            incoming.moved_to = None;
            let thread = self.insert_manifest(archive, incoming, gate)?;
            self.journal(
                &thread.id,
                "imported",
                &format!("Imported from {from_name}"),
                json!({"host": from_host, "name": from_name}),
            )?;
            return Ok((Import::Created, thread));
        };
        self.writable(&local.id)?;
        let incoming_ids: Vec<&str> = archive["transcript"]
            .as_array()
            .context("Archive transcript missing")?
            .iter()
            .map(|item| required(item, "id"))
            .collect::<Result<_>>()?;
        let mut local_items: Vec<(String, i64)> =
            crate::fork::inherited_item_ids_and_seqs_conn(&self.conn, &local.id)?;
        local_items.extend(
            self.conn
                .prepare("SELECT id,seq FROM items WHERE thread_id=?1 ORDER BY seq")?
                .query_map([&local.id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(String, i64)>>>()?,
        );
        let common = local_items
            .iter()
            .zip(&incoming_ids)
            .take_while(|((id, _), incoming)| id == *incoming)
            .count();
        let takeback = local.moved_to.is_some()
            && incoming.lease > local.lease
            && incoming_ids.len() == local_items.len();
        if common == local_items.len() && (incoming_ids.len() > local_items.len() || takeback) {
            if local.status.busy() {
                bail!(
                    "Thread {} is running here; stop it before importing a copy",
                    local.title
                );
            }
            let flags_changed = local.flags != incoming.flags;
            let mut thread = incoming;
            thread.moved_to = None;
            if local.no_trace || local.privacy_locked || self.is_no_trace(&local.id)? {
                thread.no_trace = true;
            }
            if local.privacy_locked {
                thread.privacy_locked = true;
            }
            // Materialize any dependent forks before replacing `thread.id`,
            // since `insert_manifest` assigns fresh item sequences that would
            // invalidate existing `fork_inheritance.inherited_before` cutoffs.
            crate::fork::materialize_dependents_conn(&self.conn, &thread.id)?;
            // Preserve a durable reconciliation marker when replacing a thread
            // that previously held inherited history so replicas that cached
            // the old inherited prefix still rebase after `delete_thread_rows`.
            let had_inheritance = crate::fork::has_inheritance_conn(&self.conn, &thread.id)?
                || crate::fork::inheritance_cleared_after_conn(&self.conn, &thread.id, 0)?;
            delete_thread_rows(&self.conn, &thread.id)?;
            let thread = self.insert_manifest(archive, thread, gate)?;
            if had_inheritance {
                crate::fork::record_inheritance_cleared_conn(&self.conn, &thread.id)?;
                crate::store::sync_flag_schema_version_conn(&self.conn)?;
            }
            if flags_changed {
                crate::delegation::relog_owned_requests_for_flag_change(
                    &self.conn, &thread.id, &self.host,
                )?;
            }
            let text = if takeback {
                format!("Moved back from {from_name}")
            } else {
                format!("Moved here from {from_name}")
            };
            self.journal(
                &thread.id,
                "moved",
                &text,
                json!({"host": from_host, "name": from_name}),
            )?;
            return Ok((Import::Replaced, thread));
        }
        if common == incoming_ids.len() {
            if (incoming.no_trace && !local.no_trace)
                || (incoming.privacy_locked && !local.privacy_locked)
            {
                let mut updated = local;
                if incoming.no_trace {
                    updated.no_trace = true;
                }
                if incoming.privacy_locked {
                    updated.privacy_locked = true;
                }
                self.save_thread(&updated)?;
                return Ok((Import::Unchanged, updated));
            }
            return Ok((Import::Unchanged, local));
        }
        let boundary = common
            .checked_sub(1)
            .map_or(0, |index| local_items[index].1);
        let mut fork = incoming;
        fork.id = Uuid::new_v4().to_string();
        fork.title = format!("{} (from {from_name})", fork.title);
        crate::fork::fresh_identity(&mut fork);
        fork.forked_from = Some(crate::model::ForkSource {
            thread_id: local.id.clone(),
            event_seq: boundary,
        });
        fork.placement = crate::model::Placement::Active;
        fork.position = self
            .threads()?
            .iter()
            .map(|thread| thread.position)
            .max()
            .unwrap_or(-1)
            + 1;
        let forked = forked_manifest(archive, &fork.id)?;
        let thread = self.insert_manifest(&forked, fork, gate)?;
        // The incoming history is the exposed one, whatever the local copy
        // it diverged from saw.
        if archive["details"]["journal"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["kind"] == crate::memory::MEMORY_EXPOSURE)
            })
        {
            self.journal(
                &thread.id,
                crate::memory::MEMORY_EXPOSURE,
                "Memories were injected into this thread's model calls",
                json!({"from": archive["details"]["thread"]["id"]}),
            )?;
        }
        self.journal(
            &thread.id,
            "forked",
            &format!("Diverged from the copy on {from_name}"),
            json!({"host": from_host, "name": from_name, "source": local.id, "eventSeq": boundary}),
        )?;
        Ok((Import::Forked, thread))
    }

    fn insert_manifest(
        &mut self,
        archive: &Value,
        thread: crate::model::Thread,
        gate: crate::team_sharing::WarpGate<'_>,
    ) -> Result<crate::model::Thread> {
        let tgt = crate::team_sharing::WarpWriteTarget::Create(&thread.flags);
        crate::team_sharing::authorize_warp_write(self, gate, tgt, thread.warp.as_deref())?;
        self.with_journal_actor(JournalActor::Unknown, |store| {
            store.insert_manifest_unattributed(archive, thread)
        })
    }

    fn insert_manifest_unattributed(
        &mut self,
        archive: &Value,
        mut thread: crate::model::Thread,
    ) -> Result<crate::model::Thread> {
        let items = archive["transcript"]
            .as_array()
            .context("Archive transcript missing")?
            .clone();
        // `fullHistory` adds provider-hosted records that `history` leaves
        // out for builds that predate them.
        let history = archive["fullHistory"]
            .as_array()
            .or_else(|| archive["history"].as_array())
            .context("Archive model history missing")?
            .clone();
        let details = &archive["details"];
        thread.host = self.host.clone();
        thread.status = crate::model::Status::Idle;
        thread.queue_paused = true;
        // The memory agent's identity is its journal row: the flag follows
        // the archive's journal, not the archived thread (a build from
        // before the flag wrote none), and this host has one agent.
        thread.memory_agent = details["journal"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["kind"] == crate::memory_agent::JOURNAL_KIND)
        });
        // Memory's hold is the agent's alone: a thread that is not the
        // agent here (an archive from before the agent, a divergent import
        // whose journal was not carried) runs its queue.
        if !thread.memory_agent {
            thread.memory_hold = false;
        }
        if thread.memory_agent
            && let Some(agent) = crate::memory_agent::thread(self)?
            && agent.id != thread.id
        {
            bail!(
                "this host already has a memory agent ({}); restoring another is refused",
                agent.id
            );
        }
        // A result that became reviewable before deliveries had ids gets
        // one here, as `Store::open` gives owned rows; existing ids stay.
        if thread.delegated()
            && thread.delegation == Some(crate::model::Delegation::ResultReady)
            && thread.delivery.is_none()
            && thread.acknowledged.is_none()
        {
            thread.delivery = Some(Uuid::new_v4().to_string());
        }
        if thread
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Preparing)
        {
            thread.setup = Some(Setup {
                state: SetupState::Failed,
                detail:
                    "Workspace setup was interrupted by archiving; choose a workspace to continue"
                        .to_owned(),
                reason: None,
            });
        }
        let mut restore_warp: Option<crate::warps::Warp> = None;
        if let Some(warp) = thread.warp.clone()
            && self.warp(&warp).is_err()
        {
            match serde_json::from_value::<crate::warps::Warp>(archive["warp"].clone()) {
                Ok(saved) if saved.id == warp && !self.dissolved_warps()?.contains(&warp) => {
                    restore_warp = Some(saved);
                }
                _ => thread.warp = None,
            }
        }
        crate::worktree_cleanup::admit(&thread.cwd)?;
        let tx = self.conn.savepoint()?;
        if let Some(saved) = &restore_warp {
            tx.execute(
                "INSERT INTO warps VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
                params![saved.id, serde_json::to_string(saved)?],
            )?;
        }
        tx.execute(
            "INSERT INTO threads VALUES(?1,?2)",
            params![thread.id, serde_json::to_string(&thread)?],
        )?;
        if thread.no_trace || thread.privacy_locked {
            crate::store::lock_thread_trace_conn(&tx, &thread.id)?;
        }
        if !thread.flags.is_empty() {
            crate::delegation::relog_owned_requests_for_flag_change(&tx, &thread.id, &self.host)?;
        }
        for value in details["workspaces"]
            .as_array()
            .context("Archive workspaces missing")?
            .iter()
            .rev()
        {
            let workspace: crate::model::Workspace = serde_json::from_value(value.clone())?;
            tx.execute(
                "INSERT INTO workspaces(thread_id,body) VALUES(?1,?2)",
                params![thread.id, serde_json::to_string(&workspace)?],
            )?;
        }
        for table in ["artifacts", "milestones", "prs"] {
            for value in details[table]
                .as_array()
                .context("Archive owned records missing")?
            {
                if value["threadId"] != thread.id {
                    bail!("Archive record has a different owner");
                }
                let id = required(value, "id")?;
                if table != "prs" {
                    Uuid::parse_str(id)?;
                }
                tx.execute(
                    &format!("INSERT INTO {table} VALUES(?1,?2,?3)"),
                    params![id, thread.id, value.to_string()],
                )?;
            }
        }
        for value in details
            .get("humanDecisions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let need: crate::needs_human::NeedsHuman = serde_json::from_value(value.clone())?;
            if need.thread_id != thread.id {
                bail!("Archived decision has a different owner");
            }
            tx.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                params![need.id, thread.id, value.to_string()],
            )?;
        }
        for value in details
            .get("completedNeeds")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(id), Some(declaration)) = (value["id"].as_str(), value.get("declaration"))
            else {
                continue;
            };
            // A completion is of one of this thread's own action cards,
            // restored above; an archive naming another thread's card is
            // refused whole.
            let owned: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM human_decisions WHERE id=?1 AND thread_id=?2 AND json_extract(body,'$.declaredAction') IS 1)",
                params![id, thread.id],
                |row| row.get(0),
            )?;
            if !owned {
                bail!("Archived completion {id} is not of this thread's action cards");
            }
            tx.execute(
                "INSERT INTO completed_needs VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET declaration=excluded.declaration",
                params![id, declaration.to_string()],
            )?;
        }
        // A link names a question of this thread, which `resolved_decisions`
        // reads from the thread the link is restored under: an archive whose
        // link names a question its transcript lacks is refused whole, so it
        // cannot take a link another thread's question holds or will hold.
        let questions: HashSet<&str> = items
            .iter()
            .filter(|item| item["kind"] == "question")
            .filter_map(|item| item["id"].as_str())
            .collect();
        for value in details
            .get("briefLinks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(brief), Some(question)) =
                (value["briefId"].as_str(), value["questionId"].as_str())
            else {
                continue;
            };
            if !questions.contains(question) {
                bail!("Archived brief link names question {question}, which is not this thread's");
            }
            tx.execute(
                "INSERT OR IGNORE INTO brief_links VALUES(?1,?2,?3,?4)",
                params![brief, question, thread.id, value["card"].to_string()],
            )?;
        }
        // Archives from before `brief_links` carry their cards in
        // `humanDecisions` without `briefLinks`; link any decision card whose
        // question belongs to this thread so `resolved_decisions` finds it
        // through `brief_links` without scanning `human_decisions`.
        for value in details
            .get("humanDecisions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let is_decision = value["declaredKind"].as_str().unwrap_or("decision") == "decision"
                && value["declaredAction"] != true;
            if is_decision
                && value["questionId"]
                    .as_str()
                    .is_some_and(|qid| questions.contains(qid))
            {
                crate::needs_human::link_briefs_if_missing(&tx, value, &thread.id)?;
            }
        }
        let mut quiesced_external_ids: Vec<String> = Vec::new();
        for value in details
            .get("requests")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let request: crate::delegation::WorkRequest = serde_json::from_value(value.clone())?;
            if request.thread_id != thread.id {
                bail!("Archived request has a different owner");
            }
            if matches!(
                request.caller,
                crate::delegation::Caller::ExternalTeam { .. }
            ) {
                bail!("Cannot import a thread with unsettled external team requests");
            }
            let mut stored_value = value.clone();
            if matches!(
                request.effective_caller(),
                crate::delegation::Caller::ExternalTeam { .. }
            ) && !matches!(
                stored_value["outcome"].as_str(),
                Some("replied" | "retired")
            ) {
                stored_value["outcome"] = json!("canceled");
                quiesced_external_ids.push(request.id.clone());
            }
            tx.execute(
                "INSERT INTO requests VALUES(?1,?2,?3)",
                params![request.id, thread.id, stored_value.to_string()],
            )?;
        }
        for value in details
            .get("queued")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let mut message: crate::queue::QueuedMessage = serde_json::from_value(value.clone())?;
            if message.thread_id != thread.id {
                bail!("Archived queued message has a different owner");
            }
            if quiesced_external_ids.iter().any(|id| id == &message.id) {
                continue;
            }
            if message.state == crate::queue::QueueState::Sending {
                message.state = crate::queue::QueueState::Queued;
            }
            tx.execute(
                "INSERT INTO queued_messages VALUES(?1,?2,?3)",
                params![message.id, thread.id, serde_json::to_string(&message)?],
            )?;
        }
        if !quiesced_external_ids.is_empty() {
            let cleared = crate::delegation::clear_interrupted_thread_resumability_conn(
                &tx,
                &thread.id,
                &quiesced_external_ids,
            )?;
            if cleared > 0 {
                thread.status = crate::model::Status::Idle;
                thread.stopped_by_user = true;
                thread.interrupted_by_all = false;
                thread.stopped_by_all = false;
                thread.failed_on = None;
            }
        }
        for (key, table, records) in [
            ("artifactRevisions", "artifact_revisions", "artifacts"),
            ("milestoneRevisions", "milestone_revisions", "milestones"),
        ] {
            for value in archive[key]
                .as_array()
                .context("Archive revisions missing")?
            {
                let id = required(value, "id")?;
                let record = details[records]
                    .as_array()
                    .context("Archive owned records missing")?
                    .iter()
                    .find(|record| record["id"] == id)
                    .with_context(|| {
                        format!("Archive revision {id} has no owned {records} record")
                    })?;
                let previous_owner = records == "artifacts"
                    && record["kind"] == "plan"
                    && record["previousOwners"]
                        .as_array()
                        .is_some_and(|owners| owners.contains(&value["threadId"]));
                if value["threadId"] != thread.id && !previous_owner {
                    bail!("Archive revision {id} has an owner outside its ownership history");
                }
                tx.execute(
                    &format!("INSERT INTO {table} VALUES(?1,?2,?3)"),
                    params![
                        id,
                        value["revision"].as_i64().context("revision missing")?,
                        value.to_string()
                    ],
                )?;
            }
        }
        for entry in details["journal"]
            .as_array()
            .context("Archive journal missing")?
        {
            tx.execute(
                "INSERT INTO journal(at,thread_id,kind,text,data,source) VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    required(entry, "at")?,
                    thread.id,
                    required(entry, "kind")?,
                    required(entry, "text")?,
                    entry["data"].to_string(),
                    entry["source"].as_str()
                ],
            )?;
        }
        for mut item in items {
            if item["threadId"] != thread.id {
                bail!("Archive item has a different owner");
            }
            if item["kind"] == "approval" {
                item["state"] = json!("resolved");
            }
            tx.execute(
                "INSERT INTO events(thread_id,body) VALUES(?1,?2)",
                params![
                    thread.id,
                    json!({"kind":"item","threadId":thread.id,"item":item}).to_string()
                ],
            )?;
            let seq = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO items VALUES(?1,?2,?3,?4)",
                params![thread.id, required(&item, "id")?, item.to_string(), seq],
            )?;
        }
        // Restored after `items` so `peer_inbox_orphan_insert` sees each
        // modern event's transcript item already present and only raises the
        // orphan bound for genuine itemless legacy events.
        for value in details
            .get("peerInbox")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let event: crate::delegation::PeerEvent =
                serde_json::from_value(value["event"].clone())?;
            tx.execute(
                "INSERT INTO peer_inbox(recipient,body,consumed) VALUES(?1,?2,?3)",
                params![
                    thread.id,
                    serde_json::to_string(&event)?,
                    value["consumed"]
                        .as_i64()
                        .context("Archived peer consumption state missing")?
                ],
            )?;
        }
        if let Some(dismissals) = archive.get("dismissedNeeds") {
            let mut owns_need = tx.prepare(&format!(
                "{ARCHIVE_NEED_OWNERS} SELECT EXISTS(SELECT 1 FROM owned_needs WHERE kind=?2 AND id=?3)"
            ))?;
            for dismissal in dismissals
                .as_array()
                .context("Archive dismissedNeeds must be an array")?
            {
                let kind = required(dismissal, "kind")?;
                let id = required(dismissal, "id")?;
                let version = dismissal["version"]
                    .as_str()
                    .context("Archived dismissal version must be a string")?;
                let owned: bool =
                    owns_need.query_row(params![thread.id, kind, id], |row| row.get(0))?;
                if !owned {
                    bail!(
                        "Archived dismissal {kind}:{id} does not belong to thread {}",
                        thread.id
                    );
                }
                tx.execute(
                    "INSERT OR IGNORE INTO dismissed_needs VALUES(?1,?2,?3)",
                    params![kind, id, version],
                )?;
            }
        }
        for entry in archive["activity"]
            .as_array()
            .context("Archive activity missing")?
        {
            if entry["body"]["threadId"] != thread.id {
                bail!("Archive activity has a different owner");
            }
            tx.execute(
                "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
                params![required(entry, "at")?, thread.id, entry["body"].to_string()],
            )?;
        }
        for item in history {
            let decoded = serde_json::from_value::<river_pilot_harness::Item>(item.clone()).ok();
            let kind = match &decoded {
                Some(item) if crate::agent::is_hosted(item) => crate::agent::HOSTED_ITEM,
                Some(item) if crate::agent::is_workspace_copy(item) => crate::agent::WORKSPACE_ITEM,
                Some(item) if crate::agent::is_memory_copy(item) => crate::agent::MEMORY_ITEM,
                _ => "modelItem",
            };
            tx.execute(
                "INSERT INTO events(thread_id,body) VALUES(?1,?2)",
                params![
                    thread.id,
                    json!({"kind":kind,"threadId":thread.id,"item":item}).to_string()
                ],
            )?;
        }
        tx.execute("UPDATE requests SET body=json_set(body,'$.startedSeq',coalesce((SELECT seq FROM items WHERE thread_id=requests.thread_id AND id=requests.id),(SELECT max(seq) FROM items WHERE thread_id=requests.thread_id),0)) WHERE thread_id=?1",[&thread.id])?;
        tx.execute(
            "INSERT INTO events(thread_id,body) VALUES(?1,?2)",
            params![
                thread.id,
                json!({"kind":"status","threadId":thread.id,"status":"idle"}).to_string()
            ],
        )?;
        crate::store::sync_flag_schema_version_conn(&tx)?;
        tx.commit()?;
        crate::store::record_flagged_thread(&self.host, &thread.id, &thread.flags);
        Ok(thread)
    }

    pub fn export_thread(&mut self, id: &str) -> Result<Value> {
        self.writable(id)?;
        self.archive_thread(id)
    }

    /// Rewrites the thread's archive directory. `manifest.json` alone holds
    /// what restore reads (the thread, its workspaces, records, PRs, journal,
    /// transcript, and model history) and is published last, in one rename.
    /// `transcript.jsonl` (every transcript item), `history.jsonl` (what the
    /// model would see on its next turn), `record.md`, the artifacts, and
    /// `transcript.md` are copies for reading.
    pub fn archive_thread(&mut self, id: &str) -> Result<Value> {
        if crate::fork::copying(&self.thread(id)?) {
            bail!(
                "Thread {id} is still copying its history from its fork source; archive it once the copy finishes"
            );
        }
        let directory = self.archive_dir(id);
        let snapshot = self.conn.unchecked_transaction()?;
        let manifest = self.manifest_around(id)?;
        let fingerprint = self.archive_fingerprint(id)?;
        let transcript = self.stage_transcript(id, &directory)?;
        snapshot.commit()?;
        let result = write_archive(&directory, &manifest, &transcript, &publish)?;
        self.write_fingerprint(id, &fingerprint, &publish)?;
        self.archived.insert(id.to_owned(), fingerprint);
        self.archived_at.insert(id.to_owned(), Instant::now());
        Ok(result)
    }

    /// Thread `id`'s transcript staged into temporary `transcript.jsonl` and
    /// `transcript.md` files in the archive `directory` in a single pass. The
    /// items go from the database to the files one at a time, so a thread's
    /// archive costs the memory of its largest item, not of its transcript.
    ///
    /// This is the one transcript read while the caller's snapshot of the
    /// database is open; `write_archive` publishes both files and streams
    /// `manifest.json` from the staged `transcript.jsonl` bytes after the
    /// snapshot ends, without re-parsing the transcript.
    pub(crate) fn stage_transcript(&self, id: &str, directory: &Path) -> Result<StagedTranscript> {
        let space = river_pilot_harness::disk::Space::of(directory)?;
        river_pilot_harness::disk::ensure_room(space, directory, "the thread's archive")?;
        fs_err::create_dir_all(directory)?;
        let jsonl = Staged::create(&directory.join("transcript.jsonl"))?;
        let markdown = Staged::create(&directory.join("transcript.md"))?;
        let mut jsonl_out = BufWriter::with_capacity(ARCHIVE_IO_BUFFER_BYTES, &jsonl.file);
        let mut md_out = BufWriter::with_capacity(ARCHIVE_IO_BUFFER_BYTES, &markdown.file);
        let mut first = true;
        let write_item = |item: &Value,
                          first: &mut bool,
                          jsonl_out: &mut BufWriter<&std::fs::File>,
                          md_out: &mut BufWriter<&std::fs::File>|
         -> Result<()> {
            if !*first {
                jsonl_out.write_all(b"\n")?;
                md_out.write_all(b"\n")?;
            }
            *first = false;
            serde_json::to_writer(&mut *jsonl_out, item)?;
            write!(
                md_out,
                "## {} · {} · {}\n\n{}\n",
                item["kind"].as_str().unwrap_or("item"),
                item["id"].as_str().unwrap_or(""),
                item["state"].as_str().unwrap_or(""),
                item["text"].as_str().unwrap_or("")
            )?;
            Ok(())
        };
        for item in crate::fork::inherited_transcript_items_conn(&self.conn, id, None, false)? {
            write_item(&item, &mut first, &mut jsonl_out, &mut md_out)?;
        }
        let mut query = self.conn.prepare(TRANSCRIPT_ITEMS)?;
        let mut items = query.query([id])?;
        while let Some(row) = items.next()? {
            // Parsed once and written to both `transcript.jsonl` (in canonical
            // compact form) and `transcript.md`: the stored text need not be in
            // the form `serde_json` writes, and `manifest.json` later streams
            // the already-canonical JSONL bytes without re-parsing.
            let item: Value = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
            write_item(&item, &mut first, &mut jsonl_out, &mut md_out)?;
        }
        jsonl_out
            .flush()
            .with_context(|| format!("writing {}", jsonl.temporary.display()))?;
        md_out
            .flush()
            .with_context(|| format!("writing {}", markdown.temporary.display()))?;
        drop(jsonl_out);
        drop(md_out);
        Ok(StagedTranscript { jsonl, markdown })
    }
}

/// Lean PR rows for header/agent surfaces: strips `body` for every PR and
/// clears `checkDetails` arrays on closed/merged PRs in SQLite before Rust
/// deserializes the JSON. Open PR `checkDetails` are still trimmed by
/// [`crate::pr::lean`].
pub(crate) const LEAN_PRS_SQL: &str = "SELECT CASE \
    WHEN json_extract(body, '$.state') IS NOT 'OPEN' \
         AND json_type(body, '$.checkDetails') = 'array' \
    THEN json_set(json_remove(body, '$.body'), '$.checkDetails', json('[]')) \
    ELSE json_remove(body, '$.body') \
    END \
    FROM prs WHERE thread_id=?1 ORDER BY rowid DESC";

/// A thread's `edit` and `command` activity events, oldest first.
/// Explicitly uses `events_kind_thread` so SQLite does not scan every event
/// (`item`, `modelItem`, etc.) of a large thread via `events_thread`.
pub(crate) const ARCHIVE_ACTIVITY_SQL: &str = "SELECT json_object('at',at,'body',json(body)) FROM events INDEXED BY events_kind_thread WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('edit','command') ORDER BY seq";

const ARCHIVE_IO_BUFFER_BYTES: usize = 64 * 1024;

/// A thread's transcript items, oldest first.
pub(crate) const TRANSCRIPT_ITEMS: &str = "SELECT body FROM items WHERE thread_id=?1 ORDER BY seq";

/// Writes the archive files of `manifest` into `directory`, `manifest.json`
/// last. `manifest` is the thread's manifest without its transcript
/// (`Store::manifest_around`), which is read from `transcript` an item at a
/// time for each file that holds it.
///
/// It reads nothing from the database, so a caller reads the manifest and
/// stages the transcript in a transaction and ends it before the files are
/// written: a large thread's archive takes long to write, and an open read
/// would keep the write-ahead log from being checkpointed past it for that
/// long.
pub(crate) fn write_archive(
    directory: &Path,
    manifest: &Value,
    transcript: &StagedTranscript,
    write: &impl Fn(&Path, Archived<'_>) -> Result<()>,
) -> Result<Value> {
    let details = &manifest["details"];
    let directory = directory.to_owned();
    let text = |path: &Path, text: &str| write(path, Archived::Text(text));
    let mut record = format!(
        "# {}\n\n",
        details["thread"]["title"].as_str().unwrap_or("Record")
    );
    if let Some(scratchpad) = details["thread"]["scratchpad"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
    {
        record.push_str(&format!("## Scratchpad\n\n{}\n\n", scratchpad.trim()));
    }
    for artifact in details["artifacts"].as_array().into_iter().flatten() {
        let path = directory.join(format!("{}.md", required(artifact, "id")?));
        text(&path, required(artifact, "text")?)?;
        record.push_str(&format!(
            "## {}\n\n{}\n\n",
            required(artifact, "title")?,
            required(artifact, "text")?
        ));
    }
    record.push_str("## Journal\n\n");
    for entry in details["journal"].as_array().into_iter().flatten().rev() {
        record.push_str(&format!(
            "- {} — {}\n",
            required(entry, "at")?,
            required(entry, "text")?
        ));
    }
    text(&directory.join("record.md"), &record)?;
    transcript.jsonl.publish(write)?;
    transcript.markdown.publish(write)?;
    text(
        &directory.join("history.jsonl"),
        &manifest["history"]
            .as_array()
            .context("manifest history")?
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )?;
    let whole = Staged::create(&directory.join("manifest.json"))?;
    let mut out = BufWriter::with_capacity(ARCHIVE_IO_BUFFER_BYTES, &whole.file);
    write_manifest_with_transcript(
        &mut out,
        manifest.as_object().context("archive manifest")?,
        transcript,
    )
    .with_context(|| format!("writing {}", whole.temporary.display()))?;
    out.flush()
        .with_context(|| format!("writing {}", whole.temporary.display()))?;
    drop(out);
    whole.publish(write)?;
    Ok(
        json!({"directory":directory,"record":directory.join("record.md"),"transcript":directory.join("transcript.jsonl"),"manifest":directory.join("manifest.json"),"archivedAt":manifest["archivedAt"]}),
    )
}

impl Store {
    /// The thread as one portable document: what `manifest.json` holds and
    /// what `restore_archive` and `import_thread` read.
    pub fn manifest(&self, id: &str) -> Result<Value> {
        let mut manifest = self.manifest_around(id)?;
        let mut transcript =
            crate::fork::inherited_transcript_items_conn(&self.conn, id, None, false)?;
        transcript.extend(rows(&self.conn, TRANSCRIPT_ITEMS, [id])?);
        manifest["transcript"] = Value::Array(transcript);
        Ok(manifest)
    }

    /// `manifest` with a null where the thread's transcript goes: everything
    /// an archive holds besides the transcript, which the archive writer
    /// takes from the database an item at a time (`stage_transcript`).
    pub(crate) fn manifest_around(&self, id: &str) -> Result<Value> {
        let mut details = self.details(id)?;
        // What it waits for names threads and pull requests of this store.
        if let Some(thread) = details["thread"].as_object_mut() {
            thread.remove("waitingFor");
        }
        // Never export unsettled or resumable external-team requests into
        // portable schema-4/5 archives (which pre-Team binaries could open and
        // resume without external authorization): quiesce any unfinished
        // external-team row and clear interruption markers on the exported copy.
        let mut quiesced_ids: Vec<String> = Vec::new();
        if let Some(reqs) = details.get_mut("requests").and_then(Value::as_array_mut) {
            for row in reqs.iter_mut() {
                let is_raw_ext = row["caller"]["kind"].as_str() == Some("external_team");
                let is_settled_ext = !row["externalTeamCaller"].is_null();
                if (is_raw_ext || is_settled_ext)
                    && !matches!(row["outcome"].as_str(), Some("replied" | "retired"))
                {
                    if is_raw_ext {
                        let ext = row["caller"].clone();
                        row["externalTeamCaller"] = json!({
                            "peerId": ext["peerId"],
                            "shareId": ext["shareId"],
                            "requestId": ext["requestId"],
                        });
                        row["caller"] = json!({"kind": "thread", "thread": ""});
                        row["state"] = json!("completed");
                    }
                    row["outcome"] = json!("canceled");
                    if let Some(rid) = row["id"].as_str() {
                        quiesced_ids.push(rid.to_owned());
                    }
                }
            }
        }
        if !quiesced_ids.is_empty() {
            if let Some(queued) = details.get_mut("queued").and_then(Value::as_array_mut) {
                queued.retain(|msg| {
                    msg["id"]
                        .as_str()
                        .is_none_or(|mid| !quiesced_ids.iter().any(|q| q == mid))
                });
            }
            if let Some(t) = details.get_mut("thread").and_then(Value::as_object_mut)
                && t.get("requestId")
                    .and_then(Value::as_str)
                    .is_some_and(|rid| quiesced_ids.iter().any(|q| q == rid))
            {
                t.insert("status".into(), json!("idle"));
                t.insert("stoppedByUser".into(), json!(true));
                t.insert("interruptedByAll".into(), json!(false));
                t.insert("stoppedByAll".into(), json!(false));
                t.remove("failedOn");
            }
        }
        // Which brief each of the thread's cards asked about travels with
        // them, so a brief still finds an answer after a restore or a move.
        details["briefLinks"] = json!(rows(
            &self.conn,
            "SELECT json_object('briefId',brief_id,'questionId',question_id,'card',json(card)) FROM brief_links WHERE thread_id=?1 ORDER BY rowid",
            [id]
        )?);
        details["journal"] = json!(rows(
            &self.conn,
            "SELECT json_object('id',id,'at',at,'kind',kind,'text',text,'data',json(data),'source',source) FROM journal WHERE thread_id=?1 ORDER BY id",
            [id]
        )?);
        let active = self.history(id)?.active;
        // Memory copies never travel: a build that predates them would
        // replay them as plain developer messages it cannot withdraw, and
        // a build that knows them appends the current layer at the next
        // call. That the thread consumed memory travels as a journal row
        // (`memory::MEMORY_EXPOSURE`), which every build's archive writer
        // and reader carries as it is, so the restored thread still needs
        // the sharing decision whichever builds archived and restored it.
        let full: Vec<river_pilot_harness::Item> = active
            .into_iter()
            .filter(|item| {
                !crate::agent::is_memory_copy(item) && !crate::agent::is_workspace_copy(item)
            })
            .collect();
        // Builds that predate hosted records import `history` as it is and
        // would forward them to any provider; current builds read
        // `fullHistory`.
        let history: Vec<&river_pilot_harness::Item> = full
            .iter()
            .filter(|item| !crate::agent::is_hosted(item))
            .collect();
        let full_history = (history.len() != full.len()).then_some(&full);
        let marked = details["journal"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["kind"] == crate::memory::MEMORY_EXPOSURE)
        });
        if !marked && self.consumed_memory(id)? {
            details["journal"]
                .as_array_mut()
                .context("archive journal")?
                .push(json!({
                    "at": self.now()?, "kind": crate::memory::MEMORY_EXPOSURE,
                    "text": "Memories were injected into this thread's model calls", "data": {},
                }));
        }
        let thread_row = self.thread(id)?;
        let effective_no_trace = thread_row.no_trace || self.is_no_trace(id)?;
        if effective_no_trace && let Some(thread) = details["thread"].as_object_mut() {
            thread.insert("noTrace".into(), json!(true));
        }
        let warp_row = thread_row
            .warp
            .as_deref()
            .and_then(|wid| self.warp(wid).ok());
        let has_standing_orders = !thread_row.standing_orders.is_empty()
            || warp_row
                .as_ref()
                .is_some_and(|w| !w.standing_orders_str().is_empty());
        let schema_version = if effective_no_trace {
            7
        } else if has_standing_orders {
            6
        } else if thread_row.flags.is_empty() {
            4
        } else {
            5
        };
        let warp = match warp_row {
            Some(warp) => json!(warp),
            None => Value::Null,
        };
        Ok(
            json!({"schemaVersion":schema_version,"archivedAt":self.now()?,"details":details,"warp":warp,"transcript":Value::Null,"history":history,"fullHistory":full_history,
            "dismissedNeeds":self.archived_need_dismissals(id)?,
            "activity":rows(&self.conn, ARCHIVE_ACTIVITY_SQL, [id])?,
            "artifactRevisions":rows(&self.conn,"SELECT body FROM artifact_revisions WHERE id IN (SELECT id FROM artifacts WHERE thread_id=?1) ORDER BY id,revision",[id])?,
            "milestoneRevisions":rows(&self.conn,"SELECT body FROM milestone_revisions WHERE id IN (SELECT id FROM milestones WHERE thread_id=?1) ORDER BY id,revision",[id])?}),
        )
    }

    /// The dismissals of needs thread `id` owns, as `ARCHIVE_NEED_OWNERS`
    /// defines them. It starts from `dismissed_needs` and looks each item up
    /// by key, so the archive fingerprint never reads the thread's items.
    pub(crate) fn archived_need_dismissals(&self, id: &str) -> Result<Vec<Value>> {
        rows(
            &self.conn,
            "SELECT json_object('kind',d.kind,'id',d.id,'version',d.version)
            FROM dismissed_needs d
            WHERE (d.kind='decision' AND d.id IN (SELECT id FROM human_decisions WHERE thread_id=?1))
                OR (d.kind IN ('question','approval') AND substr(d.id,1,length(?2))=?2
                    AND EXISTS(SELECT 1 FROM items i WHERE i.thread_id=?1
                        AND i.id=substr(d.id,length(?2)+1)
                        AND json_extract(i.body,'$.kind')=d.kind))
                OR (d.kind IN ('pr_approval','pr_failed','pr_blocked','pr_pending')
                    AND d.id IN (SELECT json_extract(body,'$.url') FROM prs WHERE thread_id=?1))
            ORDER BY d.kind,d.id,d.version",
            params![id, format!("item:{id}:")],
        )
    }

    /// Change detector for the archive: the content of the thread, its warp,
    /// and its small mutable rows, plus counts and high-water marks of the
    /// append-mostly tables and revision totals of revisioned records. A
    /// refresh that only moves `observedAt` or `lastCheckedAt` is not a change,
    /// nor is a thread's `position`, which `Store::arrange` renumbers across a
    /// whole placement when one thread moves.
    /// Returned as a SHA-256 hex digest.
    pub fn archive_fingerprint(&self, id: &str) -> Result<String> {
        let mut fingerprint = self.conn.query_row(
            "SELECT (SELECT json_remove(body,'$.position') FROM threads WHERE id=?1)
                || '|' || coalesce((SELECT body FROM warps WHERE id=(SELECT json_extract(body,'$.warp') FROM threads WHERE id=?1)),'')
                || '|' || (SELECT coalesce(max(seq),0) FROM events WHERE thread_id=?1)
                || '|' || (SELECT coalesce(group_concat(body,char(30)),'') FROM (SELECT json_remove(body,'$.observedAt') AS body FROM workspaces WHERE thread_id=?1 ORDER BY id))
                || '|' || (SELECT coalesce(group_concat(entry,char(30)),'') FROM (SELECT id||':'||coalesce(json_extract(body,'$.revision'),0)||':'||coalesce(json_extract(body,'$.unread'),'')||':'||coalesce(json_extract(body,'$.archived'),'') AS entry FROM artifacts WHERE thread_id=?1 ORDER BY id))
                || '|' || (SELECT count(*)||':'||coalesce(sum(json_extract(body,'$.revision')),0) FROM milestones WHERE thread_id=?1)
                || '|' || (SELECT coalesce(group_concat(body,char(30)),'') FROM (SELECT json_remove(body,'$.lastCheckedAt') AS body FROM prs WHERE thread_id=?1 ORDER BY id))
                || '|' || (SELECT coalesce(group_concat(body,char(30)),'') FROM (SELECT json_remove(body,'$.lastCheckedAt') AS body FROM human_decisions WHERE thread_id=?1 ORDER BY id))
                || '|' || (SELECT coalesce(group_concat(c.id||'='||c.declaration,char(30)),'') FROM (SELECT c.id, c.declaration FROM completed_needs c JOIN human_decisions d ON d.id=c.id WHERE d.thread_id=?1 ORDER BY c.id) c)
                || '|' || (SELECT count(*)||':'||coalesce(max(id),0) FROM journal WHERE thread_id=?1)
                || '|' || (SELECT coalesce(group_concat(body,char(30)),'') FROM (SELECT body FROM queued_messages WHERE thread_id=?1 ORDER BY id))
                || '|' || (SELECT coalesce(group_concat(body,char(30)),'') FROM (SELECT body FROM requests WHERE thread_id=?1 ORDER BY id))
                || '|' || (SELECT count(*)||':'||coalesce(max(seq),0)||':'||coalesce(sum(consumed),0) FROM peer_inbox WHERE recipient=?1)
                || '|' || coalesce((SELECT changes FROM items_changes WHERE thread_id=?1),0)",
            [id],
            |row| row.get::<_, String>(0),
        )?;
        fingerprint.push('|');
        fingerprint.push_str(&serde_json::to_string(&self.archived_need_dismissals(id)?)?);
        let inherited_chain = crate::fork::inherited_chain_conn(&self.conn, id)?;
        if !inherited_chain.is_empty() {
            fingerprint.push_str("|inherited=");
            for (ancestor_id, upper, _) in inherited_chain {
                let ancestor_changes: i64 = self
                    .conn
                    .query_row(
                        "SELECT coalesce(changes, 0) FROM items_changes WHERE thread_id=?1",
                        [&ancestor_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or(0);
                fingerprint.push_str(&format!("{ancestor_id}:{upper}:{ancestor_changes},"));
            }
        }
        let has_flags: bool = self.conn.query_row(
            "SELECT coalesce(json_array_length(json_extract(body,'$.flags')), 0) > 0 FROM threads WHERE id=?1",
            [id],
            |r| r.get(0),
        )?;
        if has_flags {
            fingerprint.push_str("|archiveSchema=5");
        }
        if self.is_no_trace(id)? {
            fingerprint.push_str("|archiveSchema=7");
        }
        Ok(hex::encode(Sha256::digest(fingerprint.as_bytes())))
    }

    /// Whether the archive of thread `id` already holds `fingerprint`. The
    /// `.fingerprint` file counts only beside the `manifest.json` it was
    /// written with, so a manifest another build rewrote is written again.
    fn archive_current(&self, id: &str, fingerprint: &str) -> bool {
        if let Some(known) = self.archived.get(id) {
            return known == fingerprint;
        }
        let directory = self.archive_dir(id);
        let Ok(recorded) = fs_err::read_to_string(directory.join(FINGERPRINT_FILE)) else {
            return false;
        };
        manifest_stamp(&directory).is_ok_and(|stamp| recorded == format!("{fingerprint} {stamp}"))
    }

    fn write_fingerprint(
        &self,
        id: &str,
        fingerprint: &str,
        write: &impl Fn(&Path, Archived<'_>) -> Result<()>,
    ) -> Result<()> {
        let directory = self.archive_dir(id);
        let stamp = manifest_stamp(&directory)?;
        write(
            &directory.join(FINGERPRINT_FILE),
            Archived::Text(&format!("{fingerprint} {stamp}")),
        )
    }

    /// Rewrites the archive of every idle thread that changed since it was
    /// last written. A busy thread waits for its turn to end, so a synced
    /// archive folder sees one rewrite per turn, not one per tool call.
    /// Returns the ids written.
    pub fn archive_changed(&mut self) -> Result<Vec<String>> {
        self.archive_changed_with(publish)
    }

    pub(crate) fn archive_changed_with(
        &mut self,
        write: impl Fn(&Path, Archived<'_>) -> Result<()>,
    ) -> Result<Vec<String>> {
        let mut written = Vec::new();
        for id in self.archive_candidates()? {
            if self.archive_if_changed(&id, Duration::ZERO, &write)? {
                written.push(id);
            }
        }
        Ok(written)
    }

    /// The threads whose archive `archive_if_changed` may rewrite: every
    /// one not deleted, busy, or a fork whose history is still copying.
    pub(crate) fn archive_candidates(&self) -> Result<Vec<String>> {
        Ok(self
            .threads()?
            .into_iter()
            .filter(archivable)
            .map(|thread| thread.id)
            .collect())
    }

    /// Rewrites the archive of thread `id` when it changed since it was
    /// last written and this store last wrote it at least `min_age` ago; a
    /// retired thread's is rewritten whenever it changed. The thread is read
    /// in one transaction of its own, ended before its files are published:
    /// a sweep holds no snapshot of the database longer than reading one
    /// thread takes. True when it was written.
    pub(crate) fn archive_if_changed(
        &mut self,
        id: &str,
        min_age: Duration,
        write: &impl Fn(&Path, Archived<'_>) -> Result<()>,
    ) -> Result<bool> {
        let snapshot = self.conn.unchecked_transaction()?;
        let Some(thread) = self.find_thread(id)?.filter(archivable) else {
            return Ok(false);
        };
        if !min_age.is_zero()
            && thread.placement != crate::model::Placement::Retired
            && let Some(at) = self.archived_at.get(id)
        {
            let elapsed = at.elapsed();
            if elapsed < min_age {
                return Ok(false);
            }
            let manifest_bytes = fs_err::metadata(self.archive_dir(id).join("manifest.json"))
                .map(|m| m.len())
                .unwrap_or(0);
            if elapsed < archive_min_age(min_age, manifest_bytes) {
                return Ok(false);
            }
        }
        let fingerprint = self.archive_fingerprint(id)?;
        if self.archive_current(id, &fingerprint) {
            snapshot.commit()?;
            self.archived.insert(id.to_owned(), fingerprint);
            return Ok(false);
        }
        let directory = self.archive_dir(id);
        let manifest = self.manifest_around(id)?;
        let transcript = self.stage_transcript(id, &directory)?;
        snapshot.commit()?;
        write_archive(&directory, &manifest, &transcript, write)?;
        self.write_fingerprint(id, &fingerprint, write)?;
        self.archived.insert(id.to_owned(), fingerprint);
        self.archived_at.insert(id.to_owned(), Instant::now());
        Ok(true)
    }
}

const FINGERPRINT_FILE: &str = ".fingerprint";

/// Direct children of a thread in `Store::threads` order, via `threads_parent`.
pub(crate) const DIRECT_CHILDREN_SQL: &str = "SELECT body FROM threads INDEXED BY threads_parent WHERE json_extract(body,'$.parent')=?1 ORDER BY json_extract(body,'$.position'), id";

/// Batched `view=state` queries across a thread and its direct children.
pub(crate) const BATCH_PENDING_QUESTIONS_SQL: &str = "SELECT thread_id, body FROM items INDEXED BY items_pending_questions WHERE thread_id IN (SELECT value FROM json_each(?1)) AND json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending' AND json_extract(body,'$.request.blocking') IS NOT 0 AND NOT EXISTS(SELECT 1 FROM dismissed_needs WHERE kind='decision' AND version=items.id) ORDER BY thread_id, seq";
pub(crate) const BATCH_ACTIVE_REQUESTS_SQL: &str = "SELECT thread_id, body FROM requests INDEXED BY requests_pending_by_thread WHERE thread_id IN (SELECT value FROM json_each(?1)) AND json_extract(body,'$.state')!='completed' ORDER BY rowid";
pub(crate) const BATCH_UNCONSUMED_PEER_INBOX_SQL: &str = "SELECT recipient, seq, body FROM peer_inbox INDEXED BY peer_inbox_pending WHERE recipient IN (SELECT value FROM json_each(?1)) AND consumed=0";
pub(crate) const BATCH_QUEUED_MESSAGES_SQL: &str = "SELECT thread_id, body FROM queued_messages INDEXED BY queued_messages_thread WHERE thread_id IN (SELECT value FROM json_each(?1)) ORDER BY rowid";
pub(crate) const BATCH_UNRESOLVED_CHILDREN_SQL: &str = "SELECT json_extract(body,'$.parent'), id FROM threads INDEXED BY threads_parent WHERE json_extract(body,'$.parent') IN (SELECT value FROM json_each(?1)) AND json_extract(body,'$.published') IS NULL AND coalesce(json_extract(body,'$.delegation'),'')!='finished'";
pub(crate) const BATCH_UNRESOLVED_OUTGOING_SQL: &str = "SELECT DISTINCT json_extract(body,'$.caller.thread'), coalesce(json_extract(body,'$.threadId'), thread_id) FROM requests INDEXED BY requests_outstanding_peers WHERE json_extract(body,'$.caller.thread') IN (SELECT value FROM json_each(?1)) AND json_extract(body,'$.caller.kind')='thread' AND json_extract(body,'$.state')!='completed'";

/// A recipient's peer events with their `seq`, in no stated order, so the
/// search of `peer_inbox_pending` answers it without a sort
/// (`Store::peer_inbox` orders them).
pub(crate) const PEER_INBOX_HISTORY: &str = "SELECT seq, json_object('event',json(body),'consumed',consumed) FROM peer_inbox WHERE recipient=?1";

/// Fast path for `PeerEvents::Outstanding` when `maintenance(PEER_INBOX_ORPHANS_TASK)`
/// proves no consumed row lacks a transcript item (`through == 0`, `done == 1`).
pub(crate) const PEER_INBOX_UNCONSUMED: &str = "SELECT seq, json_object('event',json(body),'consumed',consumed) FROM peer_inbox INDEXED BY peer_inbox_pending WHERE recipient=?1 AND consumed=0";

/// Bounded path for `PeerEvents::Outstanding` when itemless consumed rows exist
/// up to `seq <= ?2`: uses `peer_inbox_pending` on both branches and skips all
/// modern consumed rows past `?2`.
pub(crate) const PEER_INBOX_OUTSTANDING_BOUNDED: &str = "SELECT seq, json_object('event',json(body),'consumed',consumed) FROM peer_inbox INDEXED BY peer_inbox_pending WHERE recipient=?1 AND consumed=0 UNION ALL SELECT seq, json_object('event',json(body),'consumed',consumed) FROM peer_inbox INDEXED BY peer_inbox_pending WHERE recipient=?1 AND consumed=1 AND seq<=?2 AND NOT EXISTS (SELECT 1 FROM items WHERE items.thread_id=peer_inbox.recipient AND items.id=json_extract(peer_inbox.body,'$.id'))";

/// Fallback for `PeerEvents::Outstanding` before the one-time historical
/// verification of `peer_inbox` finishes on an upgraded store.
const PEER_INBOX_OUTSTANDING: &str = "SELECT seq, json_object('event',json(body),'consumed',consumed) FROM peer_inbox WHERE recipient=?1 AND (consumed=0 OR NOT EXISTS (SELECT 1 FROM items WHERE items.thread_id=peer_inbox.recipient AND items.id=json_extract(peer_inbox.body,'$.id')))";

pub(crate) const PEER_INBOX_ORPHANS_TASK: &str = "peer_inbox_orphans";

/// Guards the one-time chunked historical verification of `peer_inbox` orphans
/// so concurrent `read_thread` calls fall back cleanly instead of duplicating
/// the scan.
static PEER_INBOX_ORPHAN_VERIFY_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

const PEER_INBOX_ORPHAN_SCAN_CHUNK: i64 = 500;

/// Completes the one-time historical `peer_inbox` orphan check for upgraded
/// stores off `store.lock()`, releasing `reader.lock()` between bounded
/// 500-row chunks so interactive UI reads are never starved.
pub(crate) fn verify_peer_inbox_orphans_if_needed(core: &crate::app::Core) -> Result<()> {
    {
        let reader = core.state.reader.lock();
        if reader.peer_inbox_orphan_bound()?.is_some() {
            return Ok(());
        }
    }
    let Ok(_guard) = PEER_INBOX_ORPHAN_VERIFY_LOCK.try_lock() else {
        return Ok(());
    };
    let max_seq: i64 = {
        let reader = core.state.reader.lock();
        if reader.peer_inbox_orphan_bound()?.is_some() {
            return Ok(());
        }
        reader
            .conn
            .query_row("SELECT coalesce(max(seq), 0) FROM peer_inbox", [], |r| {
                r.get(0)
            })?
    };
    let mut cursor = 0_i64;
    let mut max_orphan = 0_i64;
    while cursor < max_seq {
        let (next, chunk_orphan): (Option<i64>, i64) = {
            let reader = core.state.reader.lock();
            reader.conn.query_row(
                "WITH batch AS (
                    SELECT seq, recipient, body, consumed FROM peer_inbox
                    WHERE seq > ?1 AND seq <= ?2
                    ORDER BY seq LIMIT ?3
                )
                SELECT
                    (SELECT max(seq) FROM batch),
                    (SELECT coalesce(max(seq), 0) FROM batch
                     WHERE consumed = 1
                       AND NOT EXISTS (
                           SELECT 1 FROM items
                           WHERE items.thread_id = batch.recipient
                             AND items.id = json_extract(batch.body, '$.id')
                       ))",
                params![cursor, max_seq, PEER_INBOX_ORPHAN_SCAN_CHUNK],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
        };
        max_orphan = max_orphan.max(chunk_orphan);
        let Some(next) = next else {
            break;
        };
        cursor = next;
    }
    let store = core.state.store.lock();
    store.conn.execute(
        "INSERT INTO maintenance(task, through, done) VALUES(?1, ?2, 1)
         ON CONFLICT(task) DO UPDATE SET through = max(through, excluded.through), done = 1",
        params![PEER_INBOX_ORPHANS_TASK, max_orphan],
    )?;
    Ok(())
}

/// Whether `Store::recorded` builds a full export/archive or a bounded view
/// for `read_thread` (`view=records`).
#[derive(Clone, Copy)]
enum RecordScope {
    Archive,
    Agent,
}

/// Which of the peer events a thread received a view of its records carries.
#[derive(Clone, Copy)]
enum PeerEvents {
    All,
    /// Those not yet delivered, and any delivered one with no transcript
    /// item: `migrate_peer_queue` moves an older store's queued peer
    /// messages into the inbox without one, so the inbox is the only place
    /// such an event can still be read.
    Outstanding,
}

/// `items_changes` counts, per thread, every write that changes a row of
/// `items`, so the archive fingerprint sees a transcript change that no
/// event recorded, such as a replica's catch-up. Triggers keep the count,
/// so no writer of `items` can leave it out.
// Not `INSERT OR IGNORE`: the statement that fires a trigger decides how a conflict inside it ends.
pub(crate) const ITEMS_CHANGES: &str = "
    CREATE TABLE IF NOT EXISTS items_changes(thread_id TEXT PRIMARY KEY, changes INTEGER NOT NULL);
    CREATE TRIGGER IF NOT EXISTS items_changes_insert AFTER INSERT ON items
        WHEN NEW.thread_id IS NOT NULL BEGIN
            INSERT INTO items_changes(thread_id,changes) VALUES(NEW.thread_id,1)
                ON CONFLICT(thread_id) DO UPDATE SET changes=changes+1; END;
    CREATE TRIGGER IF NOT EXISTS items_changes_update AFTER UPDATE OF body, seq ON items
        WHEN NEW.thread_id IS NOT NULL AND (OLD.body IS NOT NEW.body OR OLD.seq IS NOT NEW.seq) BEGIN
            INSERT INTO items_changes(thread_id,changes) VALUES(NEW.thread_id,1)
                ON CONFLICT(thread_id) DO UPDATE SET changes=changes+1; END;
    CREATE TRIGGER IF NOT EXISTS items_changes_delete AFTER DELETE ON items
        WHEN OLD.thread_id IS NOT NULL BEGIN
            INSERT INTO items_changes(thread_id,changes) VALUES(OLD.thread_id,1)
                ON CONFLICT(thread_id) DO UPDATE SET changes=changes+1; END;";

pub(crate) const THREAD_STATS_BACKFILL: &str = "thread_stats_backfill";
pub(crate) const THREAD_LATEST_ITEMS_BACKFILL: &str = "thread_latest_items_backfill";

/// Creates `thread_latest_items` and ensures its triggers match the current
/// SQL definitions. Kept current by triggers on `items` and backfilled online
/// in bounded chunks so opening a multi-GB store never runs a blocking
/// full-table `CREATE INDEX` over `items`.
///
/// `thread_latest_items_update` watches only `thread_id, id, seq` (items never
/// change `$.kind`), so streaming `UPDATE items SET body=...` incurs zero
/// trigger work; `latest_text` reads live `$.text` by primary key `(thread_id, id)`.
/// Every trigger write and repair refreshes the random 128-bit `rev` token so
/// optimistic dirty-repair CAS can never suffer an ABA match even across
/// `dirty: 1 -> 0 -> 1` or row delete-and-reinsert.
// Not `INSERT OR IGNORE`: the statement that fires a trigger decides how a conflict inside it ends.
pub(crate) fn ensure_latest_items_schema(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS thread_latest_items(
            thread_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            item_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            dirty INTEGER NOT NULL DEFAULT 0,
            rev TEXT NOT NULL DEFAULT '',
            PRIMARY KEY(thread_id, kind)
        );
        CREATE INDEX IF NOT EXISTS thread_latest_items_dirty
            ON thread_latest_items(thread_id, kind) WHERE dirty > 0;",
    )?;
    let has_rev: bool = conn
        .prepare("PRAGMA table_info(thread_latest_items)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .iter()
        .any(|col| col == "rev");
    if !has_rev {
        conn.execute(
            "ALTER TABLE thread_latest_items ADD COLUMN rev TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    let triggers = [
        (
            "thread_latest_items_insert",
            "CREATE TRIGGER thread_latest_items_insert AFTER INSERT ON items
                WHEN NEW.thread_id IS NOT NULL AND json_valid(NEW.body)
                    AND json_extract(NEW.body,'$.kind') IN ('assistant','question','approval','error') BEGIN
                    INSERT INTO thread_latest_items(thread_id, kind, item_id, seq, dirty, rev)
                    VALUES(NEW.thread_id, json_extract(NEW.body,'$.kind'), NEW.id, NEW.seq, 0, lower(hex(randomblob(16))))
                    ON CONFLICT(thread_id, kind) DO UPDATE SET
                        item_id = CASE
                            WHEN thread_latest_items.dirty = 0 AND excluded.seq >= thread_latest_items.seq THEN excluded.item_id
                            ELSE thread_latest_items.item_id
                        END,
                        seq = CASE
                            WHEN thread_latest_items.dirty = 0 AND excluded.seq >= thread_latest_items.seq THEN excluded.seq
                            ELSE thread_latest_items.seq
                        END,
                        dirty = CASE
                            WHEN thread_latest_items.dirty > 0 THEN thread_latest_items.dirty + 1
                            WHEN thread_latest_items.item_id = excluded.item_id AND excluded.seq < thread_latest_items.seq THEN 1
                            ELSE 0
                        END,
                        rev = lower(hex(randomblob(16)))
                    WHERE thread_latest_items.dirty > 0
                       OR excluded.seq >= thread_latest_items.seq
                       OR (thread_latest_items.item_id = excluded.item_id AND excluded.seq < thread_latest_items.seq);
                END",
        ),
        (
            "thread_latest_items_update",
            "CREATE TRIGGER thread_latest_items_update AFTER UPDATE OF thread_id, id, seq ON items
                WHEN OLD.thread_id IS NOT NEW.thread_id
                  OR OLD.id IS NOT NEW.id
                  OR OLD.seq IS NOT NEW.seq BEGIN
                    UPDATE thread_latest_items
                    SET dirty = dirty + 1, rev = lower(hex(randomblob(16)))
                    WHERE OLD.thread_id IS NOT NULL AND json_valid(OLD.body)
                      AND json_extract(OLD.body,'$.kind') IN ('assistant','question','approval','error')
                      AND thread_id = OLD.thread_id
                      AND kind = json_extract(OLD.body,'$.kind')
                      AND (dirty > 0 OR item_id = OLD.id);
                    INSERT INTO thread_latest_items(thread_id, kind, item_id, seq, dirty, rev)
                    SELECT NEW.thread_id, json_extract(NEW.body,'$.kind'), NEW.id, NEW.seq, 0, lower(hex(randomblob(16)))
                    WHERE NEW.thread_id IS NOT NULL AND json_valid(NEW.body)
                      AND json_extract(NEW.body,'$.kind') IN ('assistant','question','approval','error')
                    ON CONFLICT(thread_id, kind) DO UPDATE SET
                        item_id = CASE
                            WHEN thread_latest_items.dirty = 0 AND excluded.seq > thread_latest_items.seq THEN excluded.item_id
                            ELSE thread_latest_items.item_id
                        END,
                        seq = CASE
                            WHEN thread_latest_items.dirty = 0 AND excluded.seq > thread_latest_items.seq THEN excluded.seq
                            ELSE thread_latest_items.seq
                        END,
                        dirty = CASE
                            WHEN thread_latest_items.dirty > 0 THEN thread_latest_items.dirty + 1
                            WHEN excluded.seq = thread_latest_items.seq AND thread_latest_items.item_id != excluded.item_id THEN 1
                            ELSE 0
                        END,
                        rev = lower(hex(randomblob(16)))
                    WHERE thread_latest_items.dirty > 0 OR excluded.seq >= thread_latest_items.seq;
                END",
        ),
        (
            "thread_latest_items_delete",
            "CREATE TRIGGER thread_latest_items_delete AFTER DELETE ON items
                WHEN OLD.thread_id IS NOT NULL AND json_valid(OLD.body)
                    AND json_extract(OLD.body,'$.kind') IN ('assistant','question','approval','error') BEGIN
                    UPDATE thread_latest_items
                    SET dirty = dirty + 1, rev = lower(hex(randomblob(16)))
                    WHERE thread_id = OLD.thread_id
                      AND kind = json_extract(OLD.body,'$.kind')
                      AND (dirty > 0 OR item_id = OLD.id);
                END",
        ),
        // Tracks the highest `peer_inbox.seq` of any consumed event that lacks
        // a matching transcript row in `items` (`maintenance(peer_inbox_orphans)`).
        // Modern `post_peer` writes both in one transaction, so `through` stays
        // `0` and `PEER_INBOX_UNCONSUMED` skips every consumed row.
        (
            "peer_inbox_orphan_insert",
            "CREATE TRIGGER peer_inbox_orphan_insert AFTER INSERT ON peer_inbox
                WHEN NEW.consumed = 1
                 AND NOT EXISTS (SELECT 1 FROM items WHERE thread_id = NEW.recipient AND id = json_extract(NEW.body,'$.id')) BEGIN
                    INSERT INTO maintenance(task, through, done) VALUES('peer_inbox_orphans', NEW.seq, 0)
                    ON CONFLICT(task) DO UPDATE SET through = max(through, excluded.through);
                END",
        ),
        (
            "peer_inbox_orphan_update",
            "CREATE TRIGGER peer_inbox_orphan_update AFTER UPDATE OF consumed, recipient, body ON peer_inbox
                WHEN NEW.consumed = 1
                 AND NOT EXISTS (SELECT 1 FROM items WHERE thread_id = NEW.recipient AND id = json_extract(NEW.body,'$.id')) BEGIN
                    INSERT INTO maintenance(task, through, done) VALUES('peer_inbox_orphans', NEW.seq, 0)
                    ON CONFLICT(task) DO UPDATE SET through = max(through, excluded.through);
                END",
        ),
        (
            "peer_inbox_orphan_item_delete",
            "CREATE TRIGGER peer_inbox_orphan_item_delete AFTER DELETE ON items
                WHEN OLD.thread_id IS NOT NULL
                 AND EXISTS (SELECT 1 FROM peer_inbox WHERE json_extract(body,'$.id') = +OLD.id AND recipient = OLD.thread_id AND consumed = 1)
                 AND NOT EXISTS (SELECT 1 FROM threads WHERE id = OLD.thread_id AND json_extract(body,'$.deleted') = 1) BEGIN
                    INSERT INTO maintenance(task, through, done)
                    SELECT 'peer_inbox_orphans', seq, 0
                    FROM peer_inbox
                    WHERE json_extract(body,'$.id') = +OLD.id AND recipient = OLD.thread_id AND consumed = 1
                    ON CONFLICT(task) DO UPDATE SET through = max(through, excluded.through);
                END",
        ),
        (
            "peer_inbox_orphan_item_update",
            "CREATE TRIGGER peer_inbox_orphan_item_update AFTER UPDATE OF thread_id, id ON items
                WHEN OLD.thread_id IS NOT NULL
                 AND (OLD.thread_id IS NOT NEW.thread_id OR OLD.id IS NOT NEW.id)
                 AND EXISTS (SELECT 1 FROM peer_inbox WHERE json_extract(body,'$.id') = +OLD.id AND recipient = OLD.thread_id AND consumed = 1)
                 AND NOT EXISTS (SELECT 1 FROM threads WHERE id = OLD.thread_id AND json_extract(body,'$.deleted') = 1) BEGIN
                    INSERT INTO maintenance(task, through, done)
                    SELECT 'peer_inbox_orphans', seq, 0
                    FROM peer_inbox
                    WHERE json_extract(body,'$.id') = +OLD.id AND recipient = OLD.thread_id AND consumed = 1
                    ON CONFLICT(task) DO UPDATE SET through = max(through, excluded.through);
                END",
        ),
    ];
    for (name, sql) in triggers {
        let current: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        if current.as_deref() != Some(sql) {
            conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}; {sql};"))?;
        }
    }
    Ok(())
}

pub(crate) struct LatestItemsChunk {
    pub from_through: i64,
    pub next_through: i64,
    pub done: bool,
    /// `(thread_id, kind) -> (item_id, seq, rowid)` for the winning item in this slice.
    pub entries: BTreeMap<(String, String), (String, i64, i64)>,
}

pub(crate) struct DirtyLatestItemRepair {
    pub thread_id: String,
    pub kind: String,
    pub dirty_snap: i64,
    pub rev_snap: String,
    pub latest: Option<(String, i64)>,
}

/// Seeds `maintenance(THREAD_LATEST_ITEMS_BACKFILL)` once on open via an O(1)
/// right-edge seek on `items(rowid)`. Forward scans (`rowid > through`)
/// preserve OS sequential readahead across overflow pages.
pub(crate) fn seed_latest_items_backfill(conn: &rusqlite::Connection) -> Result<()> {
    let has_marker: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM maintenance WHERE task=?1)",
        [THREAD_LATEST_ITEMS_BACKFILL],
        |row| row.get(0),
    )?;
    if !has_marker {
        let max_rowid: i64 =
            conn.query_row("SELECT coalesce(max(rowid), 0) FROM items", [], |row| {
                row.get(0)
            })?;
        let done = i64::from(max_rowid == 0);
        conn.execute(
            "INSERT INTO maintenance(task, through, done) VALUES(?1, ?2, ?3)",
            params![THREAD_LATEST_ITEMS_BACKFILL, 0_i64, done],
        )?;
    }
    let has_peer_orphan_marker: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM maintenance WHERE task=?1)",
        [PEER_INBOX_ORPHANS_TASK],
        |row| row.get(0),
    )?;
    if !has_peer_orphan_marker {
        let has_peer_rows: bool =
            conn.query_row("SELECT EXISTS(SELECT 1 FROM peer_inbox)", [], |row| {
                row.get(0)
            })?;
        let done = i64::from(!has_peer_rows);
        conn.execute(
            "INSERT INTO maintenance(task, through, done) VALUES(?1, 0, ?2)",
            params![PEER_INBOX_ORPHANS_TASK, done],
        )?;
    }
    Ok(())
}

/// Reads one bounded slice of historical `items` rows forward by `rowid` on
/// `conn` (safe on a read-only connection, off `store.lock()`), returning the
/// highest `seq` item per `(thread_id, kind)` seen in the slice.
pub(crate) fn read_latest_items_backfill_chunk(
    conn: &rusqlite::Connection,
    target_rowid: Option<i64>,
    limit_rows: usize,
    byte_budget: usize,
    time_budget: Duration,
) -> Result<Option<LatestItemsChunk>> {
    const MAX_ENTRIES: usize = 1_024;
    let limit = limit_rows.max(1) as i64;
    let started = Instant::now();
    let tx = conn.unchecked_transaction()?;
    let progress: Option<(i64, bool)> = tx
        .query_row(
            "SELECT through, done FROM maintenance WHERE task=?1",
            [THREAD_LATEST_ITEMS_BACKFILL],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((after, false)) = progress else {
        return Ok(None);
    };
    let stop_rowid = match target_rowid {
        Some(target) => target,
        None => tx.query_row("SELECT coalesce(max(rowid), 0) FROM items", [], |row| {
            row.get(0)
        })?,
    };
    if after >= stop_rowid {
        return Ok(Some(LatestItemsChunk {
            from_through: after,
            next_through: stop_rowid.max(0),
            done: true,
            entries: BTreeMap::new(),
        }));
    }
    let mut stmt = tx.prepare_cached(
        "SELECT rowid, thread_id, id, seq, octet_length(body),
            CASE WHEN thread_id IS NOT NULL AND json_valid(body)
                THEN json_extract(body,'$.kind') ELSE NULL END
         FROM items
         WHERE rowid > ?1 AND rowid <= ?2
         ORDER BY rowid ASC
         LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![after, stop_rowid, limit])?;
    let mut max_rowid = after;
    let mut seen = 0_i64;
    let mut bytes = 0_usize;
    let mut exhausted = true;
    let mut entries: BTreeMap<(String, String), (String, i64, i64)> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let rowid: i64 = row.get(0)?;
        max_rowid = rowid;
        seen += 1;
        bytes += row.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as usize;
        if let Ok(kind) = row.get_ref(5)?.as_str()
            && matches!(kind, "assistant" | "question" | "approval" | "error")
            && let Some(thread_id) = row.get::<_, Option<String>>(1)?
        {
            let item_id: String = row.get(2)?;
            let seq: i64 = row.get(3)?;
            entries
                .entry((thread_id, kind.to_owned()))
                .and_modify(|(best_id, best_seq, best_rowid)| {
                    if seq > *best_seq || (seq == *best_seq && rowid > *best_rowid) {
                        *best_id = item_id.clone();
                        *best_seq = seq;
                        *best_rowid = rowid;
                    }
                })
                .or_insert((item_id, seq, rowid));
        }
        if seen >= limit
            || bytes >= byte_budget
            || entries.len() >= MAX_ENTRIES
            || (seen & 31 == 0 && started.elapsed() >= time_budget)
        {
            exhausted = false;
            break;
        }
    }
    drop(rows);
    drop(stmt);
    let next_through = if exhausted { stop_rowid } else { max_rowid };
    let done = exhausted || next_through >= stop_rowid;
    Ok(Some(LatestItemsChunk {
        from_through: after,
        next_through: next_through.max(0),
        done,
        entries,
    }))
}

/// Applies one pre-aggregated [`LatestItemsChunk`] atomically inside a short
/// write transaction, verifying each candidate still exists in `items` by PK so
/// concurrent deletes/updates between snapshot read and commit can never install
/// a stale item.
pub(crate) fn apply_latest_items_backfill_chunk(
    conn: &mut rusqlite::Connection,
    chunk: &LatestItemsChunk,
) -> Result<bool> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let progress: Option<(i64, bool)> = tx
        .query_row(
            "SELECT through, done FROM maintenance WHERE task=?1",
            [THREAD_LATEST_ITEMS_BACKFILL],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((through, false)) = progress else {
        tx.commit()?;
        return Ok(true);
    };
    if through != chunk.from_through {
        tx.commit()?;
        return Ok(false);
    }
    {
        let mut verify_thread = tx.prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM threads
                WHERE id=?1
                  AND coalesce(json_extract(body,'$.deleted'), 0) != 1
                  AND NOT EXISTS(SELECT 1 FROM purged_threads WHERE thread_id=?1)
            )",
        )?;
        let mut verify_item = tx.prepare_cached(
            "SELECT EXISTS(
                SELECT 1 FROM items
                WHERE thread_id=?1 AND id=?2 AND seq=?3
                  AND json_valid(body) AND json_extract(body,'$.kind')=?4
            )",
        )?;
        let mut upsert_clean = tx.prepare_cached(
            "INSERT INTO thread_latest_items(thread_id, kind, item_id, seq, dirty, rev)
             VALUES(?1, ?2, ?3, ?4, 0, lower(hex(randomblob(16))))
             ON CONFLICT(thread_id, kind) DO UPDATE SET
                 item_id = excluded.item_id,
                 seq = excluded.seq,
                 rev = lower(hex(randomblob(16)))
             WHERE thread_latest_items.dirty = 0
               AND (
                   excluded.seq > thread_latest_items.seq
                   OR (
                       excluded.seq = thread_latest_items.seq
                       AND ?5 > coalesce(
                           (SELECT rowid FROM items
                            WHERE thread_id=thread_latest_items.thread_id
                              AND id=thread_latest_items.item_id),
                           -1
                       )
                   )
               )",
        )?;
        let mut mark_dirty = tx.prepare_cached(
            "INSERT INTO thread_latest_items(thread_id, kind, item_id, seq, dirty, rev)
             VALUES(?1, ?2, '', 0, 1, lower(hex(randomblob(16))))
             ON CONFLICT(thread_id, kind) DO UPDATE SET
                 dirty = thread_latest_items.dirty + 1,
                 rev = lower(hex(randomblob(16)))",
        )?;
        for ((thread_id, kind), (item_id, seq, rowid)) in &chunk.entries {
            if !verify_thread.query_row([thread_id], |row| row.get::<_, bool>(0))? {
                continue;
            }
            let live: bool =
                verify_item.query_row(params![thread_id, item_id, seq, kind], |row| row.get(0))?;
            if live {
                upsert_clean.execute(params![thread_id, kind, item_id, seq, rowid])?;
            } else {
                mark_dirty.execute(params![thread_id, kind])?;
            }
        }
    }
    tx.execute(
        "INSERT INTO maintenance(task, through, done) VALUES(?1, ?2, ?3)
         ON CONFLICT(task) DO UPDATE SET through=excluded.through, done=excluded.done",
        params![
            THREAD_LATEST_ITEMS_BACKFILL,
            chunk.next_through,
            i64::from(chunk.done)
        ],
    )?;
    tx.commit()?;
    Ok(chunk.done)
}

/// Computes the exact replacement for one dirty `thread_latest_items` row on a
/// read-only connection, capturing `(dirty_snap, rev_snap)` for ABA-safe
/// optimistic CAS on commit.
pub(crate) fn read_dirty_latest_item(
    conn: &rusqlite::Connection,
) -> Result<Option<DirtyLatestItemRepair>> {
    let tx = conn.unchecked_transaction()?;
    let dirty_row: Option<(String, String, i64, String)> = tx
        .query_row(
            "SELECT thread_id, kind, dirty, rev FROM thread_latest_items
             WHERE dirty > 0 ORDER BY thread_id, kind LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((thread_id, kind, dirty_snap, rev_snap)) = dirty_row else {
        return Ok(None);
    };
    let latest: Option<(String, i64)> = tx
        .query_row(
            "SELECT id, seq FROM items INDEXED BY items_thread_seq
             WHERE thread_id=?1 AND json_valid(body) AND json_extract(body,'$.kind')=?2
             ORDER BY seq DESC LIMIT 1",
            params![&thread_id, &kind],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(Some(DirtyLatestItemRepair {
        thread_id,
        kind,
        dirty_snap,
        rev_snap,
        latest,
    }))
}

/// Commits one [`DirtyLatestItemRepair`] only if neither `dirty` nor the
/// non-repeating 128-bit `rev` token changed since the reader snapshot.
pub(crate) fn apply_dirty_latest_item(
    conn: &mut rusqlite::Connection,
    repair: &DirtyLatestItemRepair,
) -> Result<bool> {
    let tx = conn.transaction()?;
    let changed = match &repair.latest {
        Some((item_id, seq)) => tx.execute(
            "UPDATE thread_latest_items
             SET item_id=?3, seq=?4, dirty=0, rev=lower(hex(randomblob(16)))
             WHERE thread_id=?1 AND kind=?2 AND dirty=?5 AND rev=?6",
            params![
                &repair.thread_id,
                &repair.kind,
                item_id,
                seq,
                repair.dirty_snap,
                &repair.rev_snap
            ],
        )?,
        None => tx.execute(
            "DELETE FROM thread_latest_items
             WHERE thread_id=?1 AND kind=?2 AND dirty=?3 AND rev=?4",
            params![
                &repair.thread_id,
                &repair.kind,
                repair.dirty_snap,
                &repair.rev_snap
            ],
        )?,
    };
    tx.commit()?;
    Ok(changed > 0)
}

#[derive(Default)]
struct ThreadStatsRow {
    edits: i64,
    added: i64,
    removed: i64,
    commands: i64,
    compactions: i64,
    usage_latest: Option<String>,
    usage_measured: Option<String>,
    context: Option<String>,
    head: Option<String>,
    backfilled: bool,
    dirty: bool,
}

fn format_usage(usage_latest: Option<&str>, usage_measured: Option<&str>) -> Result<Option<Value>> {
    let Some(latest) = usage_latest else {
        return Ok(None);
    };
    let mut usage: Value = serde_json::from_str(latest)?;
    if usage["estimated"] == true
        && let Some(measured) = usage_measured
    {
        let measured: Value = serde_json::from_str(measured)?;
        usage["used"] = measured["used"].clone();
        usage["estimated"] = json!(false);
    }
    Ok(Some(json!({
        "used": usage["used"],
        "window": usage["window"],
        "trigger": usage["trigger"],
        "estimated": usage["estimated"].as_bool().unwrap_or(false),
    })))
}

/// Local materialized stats tables and triggers on `events`, kept in sync on
/// every insert/update/delete regardless of which path writes `events`.
// Not `INSERT OR IGNORE`: the statement that fires a trigger decides how a conflict inside it ends.
pub(crate) const THREAD_STATS_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS thread_stats(
        thread_id TEXT PRIMARY KEY,
        edits INTEGER NOT NULL DEFAULT 0,
        added INTEGER NOT NULL DEFAULT 0,
        removed INTEGER NOT NULL DEFAULT 0,
        commands INTEGER NOT NULL DEFAULT 0,
        compactions INTEGER NOT NULL DEFAULT 0,
        usage_latest TEXT,
        usage_measured TEXT,
        usage_sealed INTEGER NOT NULL DEFAULT 0,
        context TEXT,
        head TEXT,
        backfilled INTEGER NOT NULL DEFAULT 0,
        dirty INTEGER NOT NULL DEFAULT 0,
        dirty_cursor INTEGER NOT NULL DEFAULT 0,
        dirty_through INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS thread_edit_files(
        thread_id TEXT NOT NULL,
        path TEXT NOT NULL,
        PRIMARY KEY(thread_id, path)
    );
    CREATE TABLE IF NOT EXISTS thread_skills(
        thread_id TEXT NOT NULL,
        path TEXT NOT NULL,
        PRIMARY KEY(thread_id, path)
    );
    CREATE TRIGGER IF NOT EXISTS thread_stats_edit AFTER INSERT ON events
        WHEN NEW.thread_id IS NOT NULL AND json_valid(NEW.body) AND json_extract(NEW.body,'$.kind')='edit' BEGIN
            INSERT INTO thread_stats(thread_id, edits, added, removed)
            VALUES(NEW.thread_id, 1, coalesce(json_extract(NEW.body,'$.added'), 0), coalesce(json_extract(NEW.body,'$.removed'), 0))
            ON CONFLICT(thread_id) DO UPDATE SET
                edits = edits + 1,
                added = added + excluded.added,
                removed = removed + excluded.removed;
            INSERT INTO thread_edit_files(thread_id, path)
            SELECT NEW.thread_id, json_extract(NEW.body,'$.path')
            WHERE json_extract(NEW.body,'$.path') IS NOT NULL
            ON CONFLICT(thread_id, path) DO NOTHING;
        END;
    CREATE TRIGGER IF NOT EXISTS thread_stats_command AFTER INSERT ON events
        WHEN NEW.thread_id IS NOT NULL AND json_valid(NEW.body) AND json_extract(NEW.body,'$.kind')='command' BEGIN
            INSERT INTO thread_stats(thread_id, commands) VALUES(NEW.thread_id, 1)
            ON CONFLICT(thread_id) DO UPDATE SET commands = commands + 1;
        END;
    CREATE TRIGGER IF NOT EXISTS thread_stats_compaction AFTER INSERT ON events
        WHEN NEW.thread_id IS NOT NULL AND json_valid(NEW.body) AND json_extract(NEW.body,'$.kind')='compaction' BEGIN
            INSERT INTO thread_stats(thread_id, compactions, usage_latest, usage_measured, usage_sealed)
            VALUES(NEW.thread_id, 1, NULL, NULL, 1)
            ON CONFLICT(thread_id) DO UPDATE SET
                compactions = compactions + 1,
                usage_latest = NULL,
                usage_measured = NULL,
                usage_sealed = 1;
        END;
    CREATE TRIGGER IF NOT EXISTS thread_stats_usage AFTER INSERT ON events
        WHEN NEW.thread_id IS NOT NULL AND json_valid(NEW.body) AND json_extract(NEW.body,'$.kind')='usage' BEGIN
            INSERT INTO thread_stats(thread_id, usage_latest, usage_measured, usage_sealed)
            VALUES(
                NEW.thread_id,
                NEW.body,
                CASE WHEN json_extract(NEW.body,'$.estimated') IS NOT 1 THEN NEW.body ELSE NULL END,
                CASE WHEN json_extract(NEW.body,'$.estimated') IS NOT 1 THEN 1 ELSE 0 END
            )
            ON CONFLICT(thread_id) DO UPDATE SET
                usage_latest = excluded.usage_latest,
                usage_measured = coalesce(excluded.usage_measured, thread_stats.usage_measured),
                usage_sealed = max(thread_stats.usage_sealed, excluded.usage_sealed);
        END;
    CREATE TRIGGER IF NOT EXISTS thread_stats_context AFTER INSERT ON events
        WHEN NEW.thread_id IS NOT NULL AND json_valid(NEW.body) AND json_extract(NEW.body,'$.kind')='context' BEGIN
            INSERT INTO thread_stats(thread_id, context) VALUES(NEW.thread_id, NEW.body)
            ON CONFLICT(thread_id) DO UPDATE SET context = excluded.context;
        END;
    CREATE TRIGGER IF NOT EXISTS thread_stats_head AFTER INSERT ON events
        WHEN NEW.thread_id IS NOT NULL AND json_valid(NEW.body) AND json_extract(NEW.body,'$.kind')='head' BEGIN
            INSERT INTO thread_stats(thread_id, head) VALUES(NEW.thread_id, NEW.body)
            ON CONFLICT(thread_id) DO UPDATE SET head = excluded.head;
        END;
    CREATE TRIGGER IF NOT EXISTS thread_stats_skill AFTER INSERT ON events
        WHEN NEW.thread_id IS NOT NULL AND json_valid(NEW.body) AND json_extract(NEW.body,'$.kind')='skillRead' BEGIN
            INSERT INTO thread_skills(thread_id, path)
            SELECT NEW.thread_id, json_extract(NEW.body,'$.path')
            WHERE json_extract(NEW.body,'$.path') IS NOT NULL
            ON CONFLICT(thread_id, path) DO NOTHING;
        END;
    CREATE TRIGGER IF NOT EXISTS thread_stats_delete AFTER DELETE ON events
        WHEN OLD.thread_id IS NOT NULL AND json_valid(OLD.body)
            AND json_extract(OLD.body,'$.kind') IN ('usage','context','compaction','edit','command','head','skillRead') BEGIN
            INSERT INTO thread_stats(thread_id, dirty, dirty_cursor, dirty_through)
            VALUES(OLD.thread_id, 1, -2, 0)
            ON CONFLICT(thread_id) DO UPDATE SET dirty = 1, dirty_cursor = -2, dirty_through = 0;
        END;
    CREATE TRIGGER IF NOT EXISTS thread_stats_update AFTER UPDATE OF thread_id, body ON events
        WHEN (OLD.thread_id IS NOT NULL AND json_valid(OLD.body)
                AND json_extract(OLD.body,'$.kind') IN ('usage','context','compaction','edit','command','head','skillRead'))
            OR (NEW.thread_id IS NOT NULL AND json_valid(NEW.body)
                AND json_extract(NEW.body,'$.kind') IN ('usage','context','compaction','edit','command','head','skillRead')) BEGIN
            INSERT INTO thread_stats(thread_id, dirty, dirty_cursor, dirty_through)
            SELECT OLD.thread_id, 1, -2, 0 WHERE OLD.thread_id IS NOT NULL
            ON CONFLICT(thread_id) DO UPDATE SET dirty = 1, dirty_cursor = -2, dirty_through = 0;
            INSERT INTO thread_stats(thread_id, dirty, dirty_cursor, dirty_through)
            SELECT NEW.thread_id, 1, -2, 0 WHERE NEW.thread_id IS NOT NULL
            ON CONFLICT(thread_id) DO UPDATE SET dirty = 1, dirty_cursor = -2, dirty_through = 0;
        END;";

fn backfill_thread_stats_in(conn: &rusqlite::Connection, id: &str) -> Result<()> {
    let (edits, added, removed): (i64, i64, i64) = conn.query_row(
        "SELECT count(*), coalesce(sum(json_extract(body,'$.added')), 0), coalesce(sum(json_extract(body,'$.removed')), 0)
         FROM events INDEXED BY events_kind_thread
         WHERE thread_id=?1 AND json_extract(body,'$.kind')='edit'",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let commands: i64 = conn.query_row(
        "SELECT count(*) FROM events INDEXED BY events_kind_thread
         WHERE thread_id=?1 AND json_extract(body,'$.kind')='command'",
        [id],
        |row| row.get(0),
    )?;
    let compactions: i64 = conn.query_row(
        "SELECT count(*) FROM events INDEXED BY events_kind_thread
         WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction'",
        [id],
        |row| row.get(0),
    )?;
    let latest_uc: Option<(String, String)> = conn
        .query_row(
            "SELECT json_extract(body,'$.kind'), body FROM events INDEXED BY events_kind_thread
             WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('usage','compaction')
             ORDER BY seq DESC LIMIT 1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (usage_latest, usage_measured) = match latest_uc {
        Some((kind, body)) if kind == "usage" => {
            let measured: Option<(String, String)> = conn
                .query_row(
                    "SELECT json_extract(body,'$.kind'), body FROM events INDEXED BY events_kind_thread
                     WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('usage','compaction')
                       AND json_extract(body,'$.estimated') IS NOT 1
                     ORDER BY seq DESC LIMIT 1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let measured = measured.filter(|(k, _)| k == "usage").map(|(_, body)| body);
            (Some(body), measured)
        }
        _ => (None, None),
    };
    let context: Option<String> = conn
        .query_row(
            "SELECT body FROM events INDEXED BY events_kind_thread
             WHERE thread_id=?1 AND json_extract(body,'$.kind')='context'
             ORDER BY seq DESC LIMIT 1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let head: Option<String> = conn
        .query_row(
            "SELECT body FROM events INDEXED BY events_kind_thread
             WHERE thread_id=?1 AND json_extract(body,'$.kind')='head'
             ORDER BY seq DESC LIMIT 1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    conn.execute(
        "INSERT INTO thread_stats(thread_id, edits, added, removed, commands, compactions, usage_latest, usage_measured, context, head, backfilled, dirty)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, 0)
         ON CONFLICT(thread_id) DO UPDATE SET
             edits = excluded.edits,
             added = excluded.added,
             removed = excluded.removed,
             commands = excluded.commands,
             compactions = excluded.compactions,
             usage_latest = excluded.usage_latest,
             usage_measured = excluded.usage_measured,
             context = excluded.context,
             head = excluded.head,
             backfilled = 1,
             dirty = 0",
        params![
            id,
            edits,
            added,
            removed,
            commands,
            compactions,
            usage_latest,
            usage_measured,
            context,
            head
        ],
    )?;
    conn.execute("DELETE FROM thread_edit_files WHERE thread_id=?1", [id])?;
    conn.execute(
        "INSERT INTO thread_edit_files(thread_id, path)
         SELECT DISTINCT ?1, json_extract(body,'$.path')
         FROM events INDEXED BY events_kind_thread
         WHERE thread_id=?1 AND json_extract(body,'$.kind')='edit'
           AND json_extract(body,'$.path') IS NOT NULL",
        [id],
    )?;
    conn.execute("DELETE FROM thread_skills WHERE thread_id=?1", [id])?;
    conn.execute(
        "INSERT INTO thread_skills(thread_id, path)
         SELECT DISTINCT ?1, json_extract(body,'$.path')
         FROM events INDEXED BY events_kind_thread
         WHERE thread_id=?1 AND json_extract(body,'$.kind')='skillRead'
           AND json_extract(body,'$.path') IS NOT NULL",
        [id],
    )?;
    Ok(())
}

fn manifest_stamp(directory: &Path) -> Result<String> {
    let path = directory.join("manifest.json");
    let metadata = fs_err::metadata(&path)?;
    let modified = metadata
        .modified()
        .and_then(|time| {
            time.duration_since(UNIX_EPOCH)
                .map_err(std::io::Error::other)
        })
        .with_context(|| format!("reading the modification time of {}", path.display()))?;
    Ok(format!("{}:{}", metadata.len(), modified.as_nanos()))
}

fn archivable(thread: &crate::model::Thread) -> bool {
    !thread.deleted && !thread.status.busy() && !crate::fork::copying(thread)
}

/// `Store::archive_changed` on the archive sweep's own connection
/// (`State::archiver`), taken for one thread at a time: removing a deleted
/// thread's archive waits for at most one thread's rewrite, not a sweep of
/// every thread. No read waits for it: a large thread's rewrite holds the
/// connection for tens of seconds.
///
/// After each rewritten archive it sleeps, outside the lock, long enough
/// that the sweep writes at most `ARCHIVE_SWEEP_BYTES_PER_SECOND` on
/// average, so a sweep that rewrites every archive does not saturate the
/// disk. It stops early once `stopping` returns true, so a daemon shutting
/// down does not wait out the rest of the sweep; a read that shutdown
/// interrupts (`app::end_reads_at_shutdown`) stops it too, with no error.
pub fn archive_changed_shared(
    archive: &crate::store_lock::TimedMutex<Store>,
    stopping: &dyn Fn() -> bool,
) -> Result<Vec<String>> {
    archive_changed_paced(archive, ARCHIVE_EVERY, publish, stopping, |pause| {
        let until = Instant::now() + pause;
        while !stopping() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(PACE_POLL));
        }
    })
}

pub(crate) const ARCHIVE_SWEEP_BYTES_PER_SECOND: u64 = 20_000_000;

/// The least time between two rewrites of an idle thread's archive by the
/// background sweep. Each rewrite writes the whole thread (its manifest, its
/// transcript twice, and its model history), so a thread whose record
/// changes every few minutes, such as one in a busy warp, rewrote megabytes
/// to hundreds of megabytes each time: on a busy host with ~220 active
/// threads the sweep wrote over 100 MB/s. A retired thread's archive, and
/// one exported on request, are still written at once.
pub(crate) const ARCHIVE_EVERY: Duration = Duration::from_secs(15 * 60);
/// Existing `manifest.json` sizes at which background archive rewrites slow
/// down for active threads: rewriting 10–200 MB every 15 minutes burns SSD
/// and CPU while SQLite already holds the live record. Retired threads and
/// explicit exports still archive immediately.
pub(crate) const LARGE_ARCHIVE_BYTES: u64 = 10 * 1024 * 1024;
pub(crate) const HUGE_ARCHIVE_BYTES: u64 = 50 * 1024 * 1024;
const PACE_POLL: Duration = Duration::from_millis(100);

pub(crate) fn archive_min_age(base: Duration, manifest_bytes: u64) -> Duration {
    if manifest_bytes >= HUGE_ARCHIVE_BYTES {
        base.saturating_mul(16)
    } else if manifest_bytes >= LARGE_ARCHIVE_BYTES {
        base.saturating_mul(4)
    } else {
        base
    }
}

pub(crate) fn pace(bytes: u64) -> Duration {
    Duration::from_micros(bytes.saturating_mul(1_000_000) / ARCHIVE_SWEEP_BYTES_PER_SECOND)
}

pub(crate) fn archive_changed_paced(
    archive: &crate::store_lock::TimedMutex<Store>,
    min_age: Duration,
    write: impl Fn(&Path, Archived<'_>) -> Result<()>,
    stopping: &dyn Fn() -> bool,
    mut sleep: impl FnMut(Duration),
) -> Result<Vec<String>> {
    let candidates = match archive.lock().archive_candidates() {
        Err(_) if stopping() => return Ok(Vec::new()),
        candidates => candidates?,
    };
    let mut written = Vec::new();
    for id in candidates {
        if stopping() {
            break;
        }
        let bytes = Cell::new(0_u64);
        let counted = |path: &Path, content: Archived<'_>| {
            bytes.set(bytes.get() + content.bytes()?);
            write(path, content)
        };
        // A shutdown ends the read under way (`app::end_reads_at_shutdown`);
        // the sweep then stops as it would between two threads.
        let rewritten = match archive.lock().archive_if_changed(&id, min_age, &counted) {
            Err(_) if stopping() => break,
            rewritten => rewritten?,
        };
        if rewritten {
            written.push(id);
            sleep(pace(bytes.get()));
        }
    }
    Ok(written)
}

/// What `import_thread` did with a manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Import {
    Created,
    /// The local copy was replaced in place: the incoming transcript extends
    /// it, or the lease comes back with an equal transcript.
    Replaced,
    Unchanged,
    Forked,
}

fn archived_thread(archive: &Value, host: &str) -> Result<crate::model::Thread> {
    let schema_version = archive["schemaVersion"].as_u64();
    if !matches!(schema_version, Some(4..=7)) {
        bail!("Unsupported archive schema; expected version 4, 5, 6, or 7");
    }
    let thread: crate::model::Thread = serde_json::from_value(archive["details"]["thread"].clone())
        .context("decoding archived thread")?;
    if schema_version == Some(4) && !thread.flags.is_empty() {
        bail!("Flagged thread archives require schemaVersion 5");
    }
    if matches!(schema_version, Some(4 | 5)) && !thread.standing_orders.is_empty() {
        bail!("Thread archives with standing orders require schemaVersion 6");
    }
    if matches!(schema_version, Some(4..=6)) && thread.no_trace {
        bail!("No-trace thread archives require schemaVersion 7");
    }
    crate::modules::require_recognized_flags_for_host(host, &thread.flags)?;
    Uuid::parse_str(&thread.id).context("archived thread id")?;
    if crate::fork::copying(&thread) {
        bail!(
            "This archive holds fork {} before its history finished copying; it is incomplete",
            thread.id
        );
    }
    Ok(thread)
}

/// The transcript, model history, and workspaces of `archive` under a new
/// thread id. Records, queued work, requests, and the journal stay with the
/// original, as `Store::fork` leaves them.
fn forked_manifest(archive: &Value, id: &str) -> Result<Value> {
    let retitle = |value: &Value| -> Value {
        let mut value = value.clone();
        value["threadId"] = json!(id);
        value
    };
    let transcript: Vec<Value> = archive["transcript"]
        .as_array()
        .context("Archive transcript missing")?
        .iter()
        .map(|item| {
            let mut item = retitle(item);
            if let Some(object) = item.as_object_mut() {
                object.remove("request");
                if matches!(item["state"].as_str(), Some("running" | "pending")) {
                    item["state"] = json!("resolved");
                }
            }
            item
        })
        .collect();
    let activity: Vec<Value> = archive["activity"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let mut entry = entry.clone();
            entry["body"] = retitle(&entry["body"]);
            entry
        })
        .collect();
    Ok(json!({
        "schemaVersion": archive["schemaVersion"],
        "archivedAt": archive["archivedAt"],
        "details": {
            "thread": archive["details"]["thread"],
            "workspaces": archive["details"]["workspaces"],
            "artifacts": [], "milestones": [], "prs": [],
            "queued": [], "requests": [], "peerInbox": [], "journal": [],
        },
        "warp": archive["warp"],
        "transcript": transcript,
        "history": archive["history"],
        "fullHistory": archive["fullHistory"],
        "activity": activity,
        "artifactRevisions": [],
        "milestoneRevisions": [],
    }))
}

pub(crate) fn delete_thread_rows(conn: &rusqlite::Connection, id: &str) -> Result<()> {
    let outer = conn.is_autocommit();
    let (was_flagged, owner_host, local_host) = crate::store::atomically_conn(
        conn,
        "delete_thread_rows",
        |conn| {
            // A store from before completions, restored before its schema is
            // brought up, has no such table yet and nothing in it to delete.
            let has_completions: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='completed_needs')",
                [],
                |row| row.get(0),
            )?;
            if has_completions {
                conn.execute(
                    "DELETE FROM completed_needs WHERE id IN (SELECT id FROM human_decisions WHERE thread_id=?1)",
                    [id],
                )?;
            }
            let has_staff_log: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='staff_log')",
                [],
                |row| row.get(0),
            )?;
            if has_staff_log {
                conn.execute("DELETE FROM staff_log WHERE thread_id=?1", [id])?;
            }
            // Likewise where a memory agent's dreams had read to.
            let has_dream_read: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='memory_dream_read')",
                [],
                |row| row.get(0),
            )?;
            if has_dream_read {
                conn.execute("DELETE FROM memory_dream_read WHERE thread_id=?1", [id])?;
            }
            // And which brief each of its cards asked about.
            let has_brief_links: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='brief_links')",
                [],
                |row| row.get(0),
            )?;
            if has_brief_links {
                conn.execute("DELETE FROM brief_links WHERE thread_id=?1", [id])?;
            }
            let has_image_captures: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='image_captures')",
                [],
                |row| row.get(0),
            )?;
            if has_image_captures {
                conn.execute("DELETE FROM image_captures WHERE thread_id=?1", [id])?;
            }
            let has_fork_copy_log: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_copy_log')",
                [],
                |row| row.get(0),
            )?;
            if has_fork_copy_log {
                conn.execute("DELETE FROM fork_copy_log WHERE thread_id=?1", [id])?;
            }
            let has_fork_inheritance: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance')",
                [],
                |row| row.get(0),
            )?;
            if has_fork_inheritance {
                conn.execute("DELETE FROM fork_inheritance WHERE thread_id=?1", [id])?;
            }
            let has_fork_inheritance_cleared: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='fork_inheritance_cleared')",
                [],
                |row| row.get(0),
            )?;
            if has_fork_inheritance_cleared {
                conn.execute(
                    "DELETE FROM fork_inheritance_cleared WHERE thread_id=?1",
                    [id],
                )?;
            }
            let flags = crate::store::row_flags_for_delete(conn, id)?;
            let was_flagged = !flags.is_empty();
            let owner_host: Option<String> = conn
                .query_row(
                    "SELECT json_extract(body,'$.host') FROM threads WHERE id=?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let local_host: Option<String> = conn
                .query_row("SELECT host FROM log_self LIMIT 1", [], |row| row.get(0))
                .optional()?;
            let had_external_team: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM requests WHERE thread_id=?1 AND json_extract(body,'$.caller.kind')='external_team')",
                [id],
                |row| row.get(0),
            )?;
            crate::fork::invalidate_dependent_forks_conn(conn, id)?;
            for sql in [
                "DELETE FROM artifact_revisions WHERE id IN (SELECT id FROM artifacts WHERE thread_id=?1)",
                "DELETE FROM milestone_revisions WHERE id IN (SELECT id FROM milestones WHERE thread_id=?1)",
                "DELETE FROM artifacts WHERE thread_id=?1",
                "DELETE FROM milestones WHERE thread_id=?1",
                "DELETE FROM prs WHERE thread_id=?1",
                "DELETE FROM human_decisions WHERE thread_id=?1",
                "DELETE FROM queued_messages WHERE thread_id=?1",
                "DELETE FROM requests WHERE thread_id=?1",
                "DELETE FROM peer_inbox WHERE recipient=?1",
                "DELETE FROM items WHERE thread_id=?1",
                "DELETE FROM events WHERE thread_id=?1",
                "DELETE FROM journal WHERE thread_id=?1",
                "DELETE FROM workspaces WHERE thread_id=?1",
                "DELETE FROM threads WHERE id=?1",
            ] {
                conn.execute(sql, [id])?;
            }
            let has_thread_stats: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='thread_stats')",
                [],
                |row| row.get(0),
            )?;
            if has_thread_stats {
                conn.execute("DELETE FROM thread_edit_files WHERE thread_id=?1", [id])?;
                conn.execute("DELETE FROM thread_skills WHERE thread_id=?1", [id])?;
                conn.execute("DELETE FROM thread_stats WHERE thread_id=?1", [id])?;
            }
            let has_thread_latest_items: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='thread_latest_items')",
                [],
                |row| row.get(0),
            )?;
            if has_thread_latest_items {
                conn.execute("DELETE FROM thread_latest_items WHERE thread_id=?1", [id])?;
            }
            let has_thread_answers_items: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='thread_answers_items')",
                [],
                |row| row.get(0),
            )?;
            if has_thread_answers_items {
                conn.execute("DELETE FROM thread_answers_items WHERE thread_id=?1", [id])?;
            }
            let has_thread_answers_through: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='thread_answers_through')",
                [],
                |row| row.get(0),
            )?;
            if has_thread_answers_through {
                conn.execute(
                    "DELETE FROM thread_answers_through WHERE thread_id=?1",
                    [id],
                )?;
            }
            // Its archived events (`crate::events_archive`) are no longer its
            // history: a thread imported under the same id starts without them,
            // and the files go at the archive's next garbage collection.
            let has_events_archive: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='events_archive_segments')",
                [],
                |row| row.get(0),
            )?;
            if has_events_archive
                && conn.execute(
                    "DELETE FROM events_archive_segments WHERE thread_id=?1",
                    [id],
                )? + conn.execute(
                    "DELETE FROM events_archive_threads WHERE thread_id=?1",
                    [id],
                )? > 0
            {
                crate::store::sync_flag_schema_version_conn(conn)?;
            }
            crate::store::sync_flag_schema_version_for_change(conn, was_flagged, false)?;
            if had_external_team {
                crate::store::sync_flag_schema_version_conn(conn)?;
            }
            if was_flagged {
                if let Some(ref host) = local_host {
                    crate::store::record_flagged_deletion_conn(conn, host, id, &flags)?;
                }
                if let Some(ref host) = owner_host
                    && local_host.as_deref() != Some(host.as_str())
                {
                    crate::store::record_flagged_deletion_conn(conn, host, id, &flags)?;
                }
            }
            Ok((was_flagged, owner_host, local_host))
        },
    )?;
    // Only clear the in-memory flag cache after an outermost commit; inside an enclosing
    // transaction or savepoint a rollback must leave the thread's flags cached so live events
    // stay withheld from incompatible peers. Mark a deferred clear so the outermost commit reloads
    // the cache without adding cost to ordinary event transactions.
    if outer {
        if let Some(host) = owner_host {
            crate::store::clear_flagged_thread(&host, id);
        }
        if let Some(host) = local_host {
            crate::store::clear_flagged_thread(&host, id);
        }
    } else if was_flagged {
        crate::store::mark_deferred_flag_clear_conn(conn);
    }
    Ok(())
}

const ARCHIVE_NEED_OWNERS: &str = "WITH owned_needs(kind,id) AS (
    SELECT 'decision',id FROM human_decisions WHERE thread_id=?1
    UNION ALL
    SELECT json_extract(body,'$.kind'),'item:' || thread_id || ':' || id
        FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind') IN ('question','approval')
    UNION ALL
    SELECT kinds.value,json_extract(prs.body,'$.url') FROM prs,
        json_each('[\"pr_approval\",\"pr_failed\",\"pr_blocked\",\"pr_pending\"]') kinds
        WHERE prs.thread_id=?1
)";

fn check_revision(existing: &Option<Value>, input: &Value) -> Result<i64> {
    let current = existing
        .as_ref()
        .and_then(|v| v["revision"].as_i64())
        .unwrap_or(0);
    if input["revision"].as_i64().unwrap_or(0) != current {
        bail!("Revision conflict: current revision is {current}; reload before updating");
    }
    Ok(current + 1)
}

pub(crate) fn required<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("{key} must be a nonempty string"))
}

pub(crate) fn atomic_write(path: &Path, text: &str) -> Result<()> {
    atomic_write_bytes(path, text.as_bytes())
}

/// What an archive file holds, as it is handed to the function that
/// publishes it.
#[derive(Clone, Copy)]
pub(crate) enum Archived<'a> {
    /// The file's whole text.
    Text(&'a str),
    /// The finished file, beside its destination under a temporary name: a
    /// file that holds a thread's transcript is written an item at a time and
    /// never held whole in memory.
    Staged(&'a Path),
}

impl Archived<'_> {
    /// The size of the file.
    pub(crate) fn bytes(&self) -> Result<u64> {
        Ok(match self {
            Self::Text(text) => text.len() as u64,
            Self::Staged(temporary) => fs_err::metadata(temporary)?.len(),
        })
    }
}

/// Publishes an archive file as `path` in one rename.
pub(crate) fn publish(path: &Path, content: Archived<'_>) -> Result<()> {
    match content {
        Archived::Text(text) => atomic_write(path, text),
        Archived::Staged(temporary) => fs_err::rename(temporary, path)
            .with_context(|| format!("publishing {}", path.display())),
    }
}

/// A file being written beside `path` under a temporary name, as
/// `atomic_write` names one. Whatever is left of it is removed when this is
/// dropped: nothing once it was published, the file itself when writing or
/// publishing it failed.
struct Staged {
    path: PathBuf,
    temporary: PathBuf,
    file: std::fs::File,
}

impl Staged {
    fn create(path: &Path) -> Result<Self> {
        let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
        let file = fs_err::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temporary)?
            .into_file();
        Ok(Self {
            path: path.to_owned(),
            temporary,
            file,
        })
    }

    fn publish(&self, write: &impl Fn(&Path, Archived<'_>) -> Result<()>) -> Result<()> {
        write(&self.path, Archived::Staged(&self.temporary))
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        std::fs::remove_file(&self.temporary).ok();
    }
}

/// A thread's transcript staged as `transcript.jsonl` and `transcript.md`
/// (`Store::stage_transcript`).
pub(crate) struct StagedTranscript {
    jsonl: Staged,
    markdown: Staged,
}

impl StagedTranscript {
    /// Streams the staged `transcript.jsonl` lines into `out` as comma-separated
    /// compact JSON array elements. Each line was written by `serde_json::to_writer`
    /// in compact form, so `b'\n'` appears strictly between items and never inside
    /// an item; substituting `b'\n'` -> `b','` avoids re-parsing the transcript.
    /// The file stays readable through this handle after it is published.
    fn write_json_array_elements(&self, out: &mut impl Write) -> Result<()> {
        let mut file = &self.jsonl.file;
        file.seek(SeekFrom::Start(0))
            .with_context(|| format!("reading {}", self.jsonl.temporary.display()))?;
        let mut buf = vec![0_u8; ARCHIVE_IO_BUFFER_BYTES];
        loop {
            let n = file
                .read(&mut buf)
                .with_context(|| format!("reading {}", self.jsonl.temporary.display()))?;
            if n == 0 {
                break;
            }
            for byte in &mut buf[..n] {
                if *byte == b'\n' {
                    *byte = b',';
                }
            }
            out.write_all(&buf[..n])?;
        }
        Ok(())
    }
}

/// Writes `manifest` as compact JSON with `transcript` streamed straight from
/// `transcript.jsonl`'s already-canonical compact lines, key for key in the
/// manifest's own order.
fn write_manifest_with_transcript(
    out: &mut impl Write,
    manifest: &serde_json::Map<String, Value>,
    transcript: &StagedTranscript,
) -> Result<()> {
    out.write_all(b"{")?;
    let mut first = true;
    for (key, value) in manifest {
        if !first {
            out.write_all(b",")?;
        }
        first = false;
        serde_json::to_writer(&mut *out, key)?;
        out.write_all(b":")?;
        if key == "transcript" {
            out.write_all(b"[")?;
            transcript.write_json_array_elements(&mut *out)?;
            out.write_all(b"]")?;
        } else {
            serde_json::to_writer(&mut *out, value)?;
        }
    }
    out.write_all(b"}")?;
    Ok(())
}

pub(crate) fn ensure_dir(path: &Path) -> Result<()> {
    fs_err::create_dir_all(path)?;
    Ok(())
}

pub(crate) fn atomic_write_bytes(path: &Path, data: &[u8]) -> Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    if let Err(error) = fs_err::write(&temporary, data) {
        fs_err::remove_file(&temporary).ok();
        return Err(error).with_context(|| format!("writing {}", temporary.display()));
    }
    fs_err::rename(&temporary, path).with_context(|| format!("publishing {}", path.display()))?;
    Ok(())
}
