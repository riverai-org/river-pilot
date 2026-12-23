use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    model::{Item, Placement, Role, Status, Thread},
    store::Store,
};

pub const EXCERPT_CHARS: usize = 300;

#[derive(Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct StateQuery {
    /// Narrow the result. Omit for every non-retired thread.
    #[serde(default)]
    pub filter: Option<StateFilter>,
}

#[derive(Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StateFilter {
    /// Warp id or name: only its threads and its entry in warps.
    pub warp: Option<String>,
    pub placement: Option<FilterPlacement>,
    /// Keep threads whose status is one of these.
    #[serde(default)]
    pub status: Vec<Status>,
    pub unread: Option<bool>,
    /// true keeps threads with an undismissed Needs you item; false drops them.
    pub needs_human: Option<bool>,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum FilterPlacement {
    Active,
    Backlog,
}

/// Read-only `sidebar_scoped_with_ids` projection bundle.
pub(crate) struct ScopedSidebar {
    pub sidebar: Value,
    pub scoped_ids: HashSet<String>,
    pub prs_by_thread: HashMap<String, Vec<Value>>,
}

impl Store {
    /// What the user sees in the sidebar and thread headers, as data, for a
    /// thread that acts for them.
    pub fn state(&self, caller: &str, query: StateQuery) -> Result<Value> {
        if !self.thread(caller)?.delegate {
            bail!("state is only available to a thread that acts for the user");
        }
        let mut state = self.sidebar(query)?;
        state["thread"] = json!(caller);
        Ok(state)
    }

    /// The sidebar as data: what `state` returns, for the user's own
    /// clients (`river-pilot thread list`).
    pub fn sidebar(&self, query: StateQuery) -> Result<Value> {
        self.reconcile_needs()?;
        self.sidebar_scoped(query, false)
    }

    /// Read-only sidebar projection (callers reconcile needs before taking the
    /// reader lock so `state` never holds the exclusive write lock). When
    /// `owned_only` is true, scopes threads, needs, alerts, and stats to
    /// threads owned by this daemon so a hub can fan out and merge live remote
    /// state across linked hosts.
    pub fn sidebar_scoped(&self, query: StateQuery, owned_only: bool) -> Result<Value> {
        Ok(self.sidebar_scoped_with_ids(query, owned_only)?.sidebar)
    }

    pub(crate) fn sidebar_scoped_filtered(
        &self,
        query: StateQuery,
        owned_only: bool,
        withheld: &HashSet<String>,
    ) -> Result<Value> {
        Ok(self
            .sidebar_scoped_with_ids_filtered(query, owned_only, withheld)?
            .sidebar)
    }

    /// Read-only projection returning the sidebar JSON, every live thread ID
    /// matching `query.filter` prior to excluding `Placement::Retired` (so
    /// callers merging Needs-you cards preserve open decisions on retired hub
    /// and offline-peer threads), and all locally recorded PR summaries keyed
    /// by `thread_id`.
    pub(crate) fn sidebar_scoped_with_ids(
        &self,
        query: StateQuery,
        owned_only: bool,
    ) -> Result<ScopedSidebar> {
        self.sidebar_scoped_with_ids_filtered(query, owned_only, &HashSet::new())
    }

    fn sidebar_scoped_with_ids_filtered(
        &self,
        query: StateQuery,
        owned_only: bool,
        withheld: &HashSet<String>,
    ) -> Result<ScopedSidebar> {
        let filter = query.filter.unwrap_or_default();
        let warps = match filter.warp.as_deref() {
            Some(wanted) => match self.resolve_warp(wanted) {
                Ok(warp) => vec![warp],
                Err(_) if owned_only => {
                    // A linked host that has not yet replicated or joined a
                    // filtered warp has no owned threads in it, but `stats` is
                    // host-global and must still carry this host's real totals.
                    let stats =
                        crate::status_board::stats(&self.conn, Some(self.host.as_str()), None)?;
                    return Ok(ScopedSidebar {
                        sidebar: json!({
                            "localTime": crate::sleep::local_time(),
                            "threads": [],
                            "warps": [],
                            "unwarped": [],
                            "alerts": {},
                            "needsHuman": [],
                            "resolvedNeeds": [],
                            "stats": stats,
                        }),
                        scoped_ids: HashSet::new(),
                        prs_by_thread: HashMap::new(),
                    });
                }
                Err(error) => return Err(error),
            },
            None => self.warps()?,
        };
        let warp_ids: HashSet<&str> = warps.iter().map(|warp| warp.id.as_str()).collect();
        let scoped_threads: Vec<Thread> = self
            .live_threads()?
            .into_iter()
            .filter(|thread| !owned_only || thread.host == self.host)
            .filter(|thread| {
                filter.warp.is_none()
                    || thread
                        .warp
                        .as_deref()
                        .is_some_and(|warp| warp_ids.contains(warp))
            })
            .filter(|thread| match filter.placement {
                Some(FilterPlacement::Active) => thread.placement == Placement::Active,
                Some(FilterPlacement::Backlog) => thread.placement == Placement::Backlog,
                None => true,
            })
            .filter(|thread| filter.status.is_empty() || filter.status.contains(&thread.status))
            .filter(|thread| filter.unread.is_none_or(|unread| thread.unread == unread))
            .collect();
        let scoped_ids: HashSet<&str> = scoped_threads.iter().map(|t| t.id.as_str()).collect();

        let questions = items_by_thread(
            self,
            "SELECT thread_id,body FROM items INDEXED BY items_pending_questions WHERE json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending' AND json_extract(body,'$.request.blocking') IS NOT 0 AND NOT EXISTS(SELECT 1 FROM dismissed_needs WHERE kind='decision' AND version=items.id) ORDER BY seq DESC",
        )?;
        let approvals = items_by_thread(
            self,
            "SELECT thread_id,body FROM items INDEXED BY items_pending_approvals WHERE json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending'",
        )?;
        let queued = counts(
            self,
            "SELECT thread_id,count(*) FROM queued_messages WHERE json_extract(body,'$.answerTo') IS NULL GROUP BY thread_id",
        )?;
        let inbox = self.inbox_counts()?;
        let mut prs: HashMap<String, Vec<Value>> = HashMap::new();
        for (thread, pr) in values_by_thread(self, "SELECT thread_id,body FROM prs ORDER BY rowid")?
        {
            if !withheld.is_empty()
                && (withheld.contains(&thread)
                    || pr["via"].as_str().is_some_and(|v| withheld.contains(v)))
            {
                continue;
            }
            let mut summary = json!({
                "number": pr["number"],
                "url": pr["url"],
                "state": pr["state"],
                "mergeable": pr["mergeable"],
                "checks": pr["checks"],
                "reviewDecision": pr["reviewDecision"],
            });
            if let Some(checked) = pr["lastCheckedAt"].as_str().filter(|s| !s.is_empty()) {
                summary["lastCheckedAt"] = json!(checked);
            }
            prs.entry(thread).or_default().push(summary);
        }
        let workspaces: HashMap<String, Value> = values_by_thread(
            self,
            "SELECT thread_id,body FROM workspaces WHERE id IN (SELECT max(id) FROM workspaces GROUP BY thread_id)",
        )?
        .into_iter()
        .collect();

        let mut needs_human: Vec<_> = self
            .listed_needs(None)?
            .into_iter()
            .filter(|need| scoped_ids.contains(need.thread_id.as_str()))
            .collect();
        let withheld_pr_keys = if withheld.is_empty() {
            HashSet::new()
        } else {
            self.withheld_pr_url_keys(withheld)?
        };
        if !withheld.is_empty() {
            needs_human.retain(|need| {
                !(withheld.contains(&need.thread_id)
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
        }
        let owned_scoped_ids: HashSet<String> =
            scoped_ids.iter().map(|tid| (*tid).to_owned()).collect();
        let threads_with_needs: HashSet<&str> = needs_human
            .iter()
            .filter(|need| !need.dismissed)
            .map(|need| need.thread_id.as_str())
            .collect();
        let threads: Vec<_> = scoped_threads
            .into_iter()
            .filter(|thread| thread.placement != Placement::Retired)
            .collect();
        let active_ids: Vec<&str> = threads.iter().map(|t| t.id.as_str()).collect();
        let last_messages = last_messages_by_thread(self, &active_ids)?;
        let mut listed = Vec::with_capacity(threads.len());
        for thread in &threads {
            let question = questions.get(&thread.id);
            let approval = approvals.get(&thread.id);
            if filter
                .needs_human
                .is_some_and(|needs| needs != threads_with_needs.contains(thread.id.as_str()))
            {
                continue;
            }
            let mut entry = json!({
                "id": thread.id,
                "title": thread.title,
                "host": thread.host,
                "warp": thread.warp,
                "parent": thread.parent,
                "placement": thread.placement,
                "status": thread.status,
                "activeTurn": thread.active_turn,
                "unread": thread.unread,
                "cwd": thread.cwd,
                "model": thread.model,
                "effort": thread.effort,
                "contextWindow": thread.context_window,
                "window": thread.window,
                "queued": queued.get(&thread.id).copied().unwrap_or(0),
                "runningTools": thread.running_tools.len(),
                "lastUsedAt": thread.last_used_at,
            });
            if thread.persistent.is_some() {
                entry["persistent"] = json!(true);
            }
            if thread.queue_paused {
                entry["queuePaused"] = json!(true);
            }
            if let Some(pending) = inbox.get(&thread.id) {
                entry["inboxPending"] = json!(pending);
            }
            if thread.delegate {
                entry["delegate"] = json!(true);
            }
            if let Some(task) = thread
                .nudge
                .as_ref()
                .map(|nudge| nudge.task.as_str())
                .filter(|task| !task.is_empty())
            {
                entry["openTask"] = json!(task);
            }
            // Not for what: that can name a hidden thread or its pull request.
            if thread.waiting_for.is_some() && thread.status == Status::Idle {
                entry["waiting"] = json!(true);
            }
            if let Some(sleep) = thread.sleep.as_ref().filter(|sleep| !sleep.tick) {
                entry["sleep"] = json!({
                    "until": sleep.until,
                    "reminder": sleep.reminder,
                    "resumes": thread.persistent.is_some() || self.sleep_resumes(&thread.id)?,
                });
            } else if let Some(sleep) = thread.sleep.as_ref().filter(|_| thread.armed_tick()) {
                entry["nextTickAt"] = json!(sleep.until);
            } else if let Some(until) = thread
                .persistent
                .as_ref()
                .and_then(|persistent| persistent.busy_tick.as_ref())
            {
                entry["nextTickAt"] = json!(until);
            }
            if let Some(reminder) = &thread.reminder {
                entry["reminder"] = json!({"until": reminder.until, "text": reminder.text});
            }
            if let Some(Role::Reviewer { author }) = &thread.role {
                entry["role"] = json!("reviewer");
                entry["author"] = json!(author);
            }
            if thread.memory_agent {
                entry["role"] = json!("memory");
            }
            if let Some(workspace) = workspaces.get(&thread.id) {
                entry["branch"] = workspace["branch"].clone();
                entry["head"] = workspace["head"].clone();
            }
            if let Some(question) = question {
                let questions: Vec<Value> = question
                    .request
                    .iter()
                    .flat_map(|request| &request.questions)
                    .map(|q| json!({"id": q.id, "question": q.question, "options": q.options}))
                    .collect();
                entry["pendingQuestion"] =
                    json!({"id": question.id, "at": question.at, "questions": questions});
            }
            if let Some(approval) = approval {
                entry["pendingApproval"] = json!({
                    "id": approval.id,
                    "text": excerpt(&approval.text),
                    "at": approval.at,
                });
            }
            if let Some(prs) = prs.get(&thread.id) {
                entry["prs"] = json!(prs);
            }
            if let Some(last) = last_messages.get(&thread.id) {
                entry["lastMessage"] =
                    json!({"at": last.at, "kind": last.kind, "excerpt": excerpt(&last.text)});
            }
            listed.push(entry);
        }
        // Scope `resolvedNeeds` to the active threads that survived every filter
        // (excluding retired threads and applying `filter.needs_human`), bounded
        // to the newest `RESOLVED_NEEDS_LIMIT` (50) in lean shape.
        let listed_ids: HashSet<&str> = listed
            .iter()
            .filter_map(|thread| thread["id"].as_str())
            .collect();
        let mut resolved_needs = self.listed_resolutions_for_threads(&listed_ids)?;
        if !withheld_pr_keys.is_empty() {
            resolved_needs.retain(|entry| {
                !entry["url"]
                    .as_str()
                    .or_else(|| entry["prUrl"].as_str())
                    .or_else(|| entry["declaration"]["url"].as_str())
                    .is_some_and(|u| {
                        crate::pr_mentions::pr_url_is_withheld_in_keys(u, &withheld_pr_keys)
                    })
            });
        }

        let mut warp_counts: HashMap<&str, [u64; 4]> = HashMap::new();
        let mut live_ids: HashSet<&str> = HashSet::with_capacity(threads.len());
        for thread in &threads {
            live_ids.insert(thread.id.as_str());
            if let Some(warp) = thread.warp.as_deref() {
                let counts = warp_counts.entry(warp).or_default();
                let idx = match thread.status {
                    Status::Running | Status::Delegating => 0,
                    Status::Waiting => 1,
                    Status::Idle if questions.contains_key(&thread.id) => 1,
                    Status::Idle => 2,
                    Status::Failed | Status::Disconnected | Status::Killed => 3,
                };
                counts[idx] += 1;
            }
        }
        let warps: Vec<Value> = warps
            .iter()
            .map(|warp| {
                let [running, waiting, idle, failed] =
                    warp_counts.get(warp.id.as_str()).copied().unwrap_or_default();
                json!({
                    "id": warp.id,
                    "name": warp.name,
                    "counts": {"running": running, "waiting": waiting, "idle": idle, "failed": failed}
                })
            })
            .collect();
        let unwarped: Vec<Value> = listed
            .iter()
            .filter(|thread| thread["warp"].is_null() && thread["parent"].is_null())
            .map(unwarped_pointer)
            .collect();
        let alerts: HashMap<String, i64> = self
            .alert_counts()?
            .into_iter()
            .filter(|(thread, _)| live_ids.contains(thread.as_str()))
            .collect();
        let stats_owner = owned_only.then_some(self.host.as_str());
        Ok(ScopedSidebar {
            sidebar: json!({
                "localTime": crate::sleep::local_time(),
                "threads": listed,
                "warps": warps,
                "unwarped": unwarped,
                "alerts": alerts,
                "needsHuman": needs_human,
                "resolvedNeeds": resolved_needs,
                "stats": crate::status_board::stats(&self.conn, stats_owner, None)?,
            }),
            scoped_ids: owned_scoped_ids,
            prs_by_thread: prs,
        })
    }
}

/// Returns true when `candidate` represents a fresher PR observation than
/// `existing`: compares RFC3339 `lastCheckedAt` timestamps first, breaking
/// ties (or missing timestamps) in favor of terminal states (`MERGED`/`CLOSED`)
/// over `OPEN`.
pub(crate) fn pr_is_newer(candidate: &Value, existing: &Value) -> bool {
    let cand_ts = candidate["lastCheckedAt"]
        .as_str()
        .filter(|s| !s.is_empty());
    let exist_ts = existing["lastCheckedAt"].as_str().filter(|s| !s.is_empty());
    let is_terminal = |pr: &Value| {
        matches!(
            pr["state"].as_str().map(str::to_ascii_uppercase).as_deref(),
            Some("MERGED" | "CLOSED")
        )
    };
    match (cand_ts, exist_ts) {
        (Some(c), Some(e)) => match (
            chrono::DateTime::parse_from_rfc3339(c),
            chrono::DateTime::parse_from_rfc3339(e),
        ) {
            (Ok(ct), Ok(et)) => {
                if ct != et {
                    ct > et
                } else {
                    is_terminal(candidate) && !is_terminal(existing)
                }
            }
            _ if c != e => c > e,
            _ => is_terminal(candidate) && !is_terminal(existing),
        },
        (Some(_), None) => !is_terminal(existing) || is_terminal(candidate),
        (None, Some(_)) => false,
        (None, None) => is_terminal(candidate) && !is_terminal(existing),
    }
}

/// Merges fresh remote peer `sidebar_scoped(..., true)` replies into the hub's
/// local `state` answer, replacing stale replica rows for every peer that
/// answered, folding in `fallback_needs` (`peers::merged_needs`) for any peer
/// that did not answer, recomputing warp counts, and naming any `staleHosts`.
///
/// Enforces per-host isolation: a remote answer may only supply threads whose
/// `host` matches that peer and whose `id` is not owned locally or by another
/// host, and may only supply `needsHuman`, `resolvedNeeds`, and `alerts` for
/// threads belonging to that peer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_remote_state(
    mut local: Value,
    own_host: &str,
    all_thread_hosts: &HashMap<String, String>,
    scoped_unanswered_ids: &HashSet<String>,
    local_prs_by_tid: &HashMap<String, Vec<Value>>,
    base_stats: Option<Value>,
    answers: Vec<(String, Value)>,
    stale_hosts: Vec<String>,
    fallback_needs: Value,
    filter: &StateFilter,
) -> Value {
    let answered: HashSet<String> = answers.iter().map(|(host, _)| host.clone()).collect();
    let mut threads: Vec<Value> = local["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| {
            t["host"]
                .as_str()
                .is_none_or(|host| !answered.contains(host))
        })
        .cloned()
        .collect();
    let mut seen_ids: HashSet<String> = threads
        .iter()
        .filter_map(|t| t["id"].as_str().map(str::to_owned))
        .collect();
    let mut accepted_remote_ids: HashMap<String, HashSet<String>> = HashMap::new();

    for (host, answer) in &answers {
        let entry = accepted_remote_ids.entry(host.clone()).or_default();
        if let Some(remote_threads) = answer["threads"].as_array() {
            for t in remote_threads {
                let Some(tid) = t["id"].as_str() else {
                    continue;
                };
                // Reject spoofed threads claiming another host or colliding with
                // a thread owned locally or by a different host.
                if t["host"].as_str() != Some(host.as_str()) {
                    continue;
                }
                if all_thread_hosts
                    .get(tid)
                    .is_some_and(|known| known != host && !known.is_empty())
                {
                    continue;
                }
                if !seen_ids.insert(tid.to_owned()) {
                    continue;
                }
                entry.insert(tid.to_owned());
                let mut merged_thread = t.clone();
                if let Some(local_prs) = local_prs_by_tid.get(tid) {
                    let mut prs = merged_thread["prs"].as_array().cloned().unwrap_or_default();
                    let mut url_index: HashMap<String, usize> = prs
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, p)| {
                            p["url"]
                                .as_str()
                                .filter(|u| !u.is_empty())
                                .map(|u| (u.to_owned(), idx))
                        })
                        .collect();
                    for pr in local_prs {
                        if let Some(url) = pr["url"].as_str().filter(|u| !u.is_empty()) {
                            if let Some(&idx) = url_index.get(url) {
                                if pr_is_newer(pr, &prs[idx]) {
                                    prs[idx] = pr.clone();
                                }
                            } else {
                                url_index.insert(url.to_owned(), prs.len());
                                prs.push(pr.clone());
                            }
                        } else {
                            prs.push(pr.clone());
                        }
                    }
                    merged_thread["prs"] = json!(prs);
                }
                threads.push(merged_thread);
            }
        }
    }

    let filter_active = filter.warp.is_some()
        || filter.placement.is_some()
        || !filter.status.is_empty()
        || filter.unread.is_some();

    // Merge needsHuman: keep local/cached needs ONLY for threads belonging to
    // hub or unanswered hosts (never answered hosts' retired/filtered threads),
    // plus validated needs from answering peers, then deduplicate PR cards.
    let mut needs_human: Vec<Value> = fallback_needs
        .as_array()
        .into_iter()
        .flatten()
        .filter(|need| {
            let tid = need["threadId"].as_str().unwrap_or_default();
            let owner_host = need["ownerHost"]
                .as_str()
                .or_else(|| all_thread_hosts.get(tid).map(String::as_str))
                .unwrap_or(own_host);
            if answered.contains(owner_host) {
                return false;
            }
            !filter_active || scoped_unanswered_ids.contains(tid)
        })
        .cloned()
        .collect();
    for (host, answer) in &answers {
        let valid_ids = accepted_remote_ids.get(host);
        if let Some(remote_needs) = answer["needsHuman"].as_array() {
            for need in remote_needs {
                let tid = need["threadId"].as_str().unwrap_or_default();
                if tid.is_empty() {
                    continue;
                }
                let owned_by_peer = valid_ids.is_some_and(|ids| ids.contains(tid))
                    || all_thread_hosts.get(tid).map(String::as_str) == Some(host.as_str());
                let foreign = all_thread_hosts.get(tid).is_some_and(|known| known != host)
                    || accepted_remote_ids
                        .iter()
                        .any(|(other, ids)| other != host && ids.contains(tid));
                if !foreign && (owned_by_peer || !filter_active) {
                    needs_human.push(need.clone());
                }
            }
        }
    }
    let needs_human = crate::peers::one_item_per_pr(needs_human);

    if let Some(want_needs) = filter.needs_human {
        let with_needs: HashSet<&str> = needs_human
            .iter()
            .filter(|n| n["dismissed"] != true)
            .filter_map(|n| n["threadId"].as_str())
            .collect();
        threads.retain(|t| {
            let host = t["host"].as_str().unwrap_or_default();
            if answered.contains(host) {
                return true;
            }
            let tid = t["id"].as_str().unwrap_or_default();
            want_needs == with_needs.contains(tid)
        });
    }

    let final_thread_ids: HashSet<&str> = threads.iter().filter_map(|t| t["id"].as_str()).collect();
    let mut resolved_needs: Vec<Value> = local["resolvedNeeds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|need| {
            let tid = need["threadId"].as_str().unwrap_or_default();
            final_thread_ids.contains(tid)
                && all_thread_hosts
                    .get(tid)
                    .is_none_or(|h| !answered.contains(h))
        })
        .cloned()
        .map(crate::needs_human::lean_resolved_need)
        .collect();
    let mut alerts = local["alerts"].as_object().cloned().unwrap_or_default();
    alerts.retain(|tid, _| {
        all_thread_hosts
            .get(tid)
            .is_none_or(|h| !answered.contains(h))
    });
    for (host, answer) in &answers {
        let valid_ids = accepted_remote_ids.get(host);
        if let Some(remote_resolved) = answer["resolvedNeeds"].as_array() {
            for need in remote_resolved {
                let tid = need["threadId"].as_str().unwrap_or_default();
                let foreign = all_thread_hosts.get(tid).is_some_and(|known| known != host);
                if !foreign
                    && final_thread_ids.contains(tid)
                    && (valid_ids.is_some_and(|ids| ids.contains(tid))
                        || all_thread_hosts.get(tid).map(String::as_str) == Some(host.as_str()))
                {
                    resolved_needs.push(crate::needs_human::lean_resolved_need(need.clone()));
                }
            }
        }
        if let Some(remote_alerts) = answer["alerts"].as_object() {
            for (tid, count) in remote_alerts {
                if valid_ids.is_some_and(|ids| ids.contains(tid)) {
                    alerts.insert(tid.clone(), count.clone());
                }
            }
        }
    }
    let resolved_needs = finalize_resolved_needs(resolved_needs);

    // Merge remote-only warps (not yet replicated locally), then recompute
    // counts across all merged threads.
    let mut warp_counts: HashMap<String, [u64; 4]> = HashMap::new();
    for t in &threads {
        if let Some(warp) = t["warp"].as_str() {
            let counts = warp_counts.entry(warp.to_owned()).or_default();
            let idx = match t["status"].as_str().unwrap_or_default() {
                "running" | "delegating" => 0,
                "waiting" => 1,
                "idle" if t.get("pendingQuestion").is_some_and(|v| !v.is_null()) => 1,
                "idle" => 2,
                _ => 3,
            };
            counts[idx] += 1;
        }
    }
    if let Some(warps) = local["warps"].as_array_mut() {
        let mut known_warps: HashSet<String> = warps
            .iter()
            .filter_map(|w| w["id"].as_str().map(str::to_owned))
            .collect();
        for (_, answer) in &answers {
            if let Some(remote_warps) = answer["warps"].as_array() {
                for w in remote_warps {
                    if let Some(wid) = w["id"].as_str()
                        && known_warps.insert(wid.to_owned())
                    {
                        warps.push(json!({
                            "id": wid,
                            "name": w["name"],
                            "counts": {"running": 0, "waiting": 0, "idle": 0, "failed": 0},
                        }));
                    }
                }
            }
        }
        for warp in warps {
            let wid = warp["id"].as_str().unwrap_or_default();
            let [running, waiting, idle, failed] =
                warp_counts.get(wid).copied().unwrap_or_default();
            warp["counts"] = json!({
                "running": running,
                "waiting": waiting,
                "idle": idle,
                "failed": failed,
            });
        }
    }
    let unwarped: Vec<Value> = threads
        .iter()
        .filter(|t| t["warp"].is_null() && t["parent"].is_null())
        .map(unwarped_pointer)
        .collect();

    if !answers.is_empty() {
        let base = base_stats.as_ref().unwrap_or(&local["stats"]);
        let stats = crate::status_board::merge_stats(
            std::iter::once(base).chain(answers.iter().map(|(_, a)| &a["stats"])),
        );
        local["stats"] = stats;
    }
    local["threads"] = json!(threads);
    local["unwarped"] = json!(unwarped);
    local["alerts"] = Value::Object(alerts);
    local["needsHuman"] = json!(needs_human);
    local["resolvedNeeds"] = json!(resolved_needs);
    if !stale_hosts.is_empty() {
        local["staleHosts"] = json!(stale_hosts);
    }
    local
}

fn last_messages_by_thread(store: &Store, ids: &[&str]) -> Result<HashMap<String, Item>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut query = store.conn.prepare(
        "SELECT j.value,
                (SELECT body FROM items INDEXED BY items_thread_seq
                 WHERE thread_id=j.value
                   AND json_extract(body,'$.kind') IN ('user','assistant','question','error')
                 ORDER BY seq DESC LIMIT 1)
         FROM json_each(?1) j",
    )?;
    let mut out = HashMap::with_capacity(ids.len());
    for row in query.query_map([serde_json::to_string(ids)?], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })? {
        let (tid, body) = row?;
        if let Some(body) = body {
            let item: Item = serde_json::from_str(&body).context("decoding last message")?;
            out.insert(tid, item);
        }
    }
    Ok(out)
}

fn values_by_thread(store: &Store, sql: &str) -> Result<Vec<(String, Value)>> {
    let mut query = store.conn.prepare(sql)?;
    query
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .map(|row| {
            let (thread, body) = row?;
            Ok((thread, serde_json::from_str(&body)?))
        })
        .collect()
}

fn items_by_thread(store: &Store, sql: &str) -> Result<HashMap<String, Item>> {
    values_by_thread(store, sql)?
        .into_iter()
        .map(|(thread, body)| Ok((thread, serde_json::from_value(body)?)))
        .collect()
}

fn counts(store: &Store, sql: &str) -> Result<HashMap<String, i64>> {
    let mut query = store.conn.prepare(sql)?;
    Ok(query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Normalize, deduplicate, sort newest-first, and bound `resolvedNeeds` to
/// `RESOLVED_NEEDS_LIMIT`.
pub(crate) fn finalize_resolved_needs(entries: Vec<Value>) -> Vec<Value> {
    let mut resolved: Vec<Value> = entries
        .into_iter()
        .map(crate::needs_human::lean_resolved_need)
        .collect();
    let mut seen = HashSet::new();
    resolved.retain(|entry| {
        seen.insert((
            entry["id"].as_str().unwrap_or_default().to_owned(),
            entry["resolvedAt"].as_str().unwrap_or_default().to_owned(),
        ))
    });
    resolved.sort_by(|a, b| {
        b["resolvedAt"]
            .as_str()
            .unwrap_or_default()
            .cmp(a["resolvedAt"].as_str().unwrap_or_default())
            .then_with(|| {
                b["id"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(a["id"].as_str().unwrap_or_default())
            })
    });
    resolved.truncate(crate::needs_human::RESOLVED_NEEDS_LIMIT);
    resolved
}

/// Compact pointer for `state.unwarped`: the full thread object already lives
/// in `state.threads`.
fn unwarped_pointer(thread: &Value) -> Value {
    json!({
        "id": thread["id"],
        "title": thread["title"],
        "status": thread["status"],
    })
}

fn excerpt(text: &str) -> String {
    let trimmed = text.trim();
    match trimmed.char_indices().nth(EXCERPT_CHARS) {
        Some((end, _)) => format!("{}…", &trimmed[..end]),
        None => trimmed.to_owned(),
    }
}
