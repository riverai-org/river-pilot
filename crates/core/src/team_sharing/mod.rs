//! Core team-sharing primitives: collision-free sidecar config/database,
//! `local_only` flag, rollback-safe `user_version = 6` fence, and [`TeamDirectory`].

pub mod allowlist;
pub mod auth;
#[cfg(test)]
mod auth_dto_tests;
pub mod config;
pub mod db;
pub mod dto;
pub mod iroh_protocol;
#[cfg(test)]
mod iroh_tests;
pub mod iroh_transport;
#[cfg(test)]
mod iroh_transport_tests;
pub mod metrics;
pub mod peers_config;
pub mod routing;
pub mod rpcs;
#[cfg(test)]
mod tests;
pub mod tool;
#[cfg(test)]
mod tool_rpcs_routing_tests;
#[cfg(test)]
mod turns_allowlist_tests;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use anyhow::{Result, bail};
use river_pilot_harness::tools::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::{app::Core, model::Thread};

pub use river_pilot_net::{EndpointId, SecretKey};
pub(crate) use rpcs::request_directory_reconcile;
pub use rpcs::{
    DIRECTORY_RECONCILE_INTERVAL, stop_directory_reconcile_workers_for_root,
    subscribe_directory_reconcile_done, sync_directory_reconcile_worker,
};

pub use self::{
    allowlist::*, auth::*, config::*, db::*, dto::*, iroh_protocol::*, iroh_transport::*,
    metrics::*, peers_config::*, routing::*, tool::*,
};

pub const LOCAL_ONLY_FLAG: &str = "local_only";
pub const EVENT: &str = "river-pilot-team-shares-changed";
const FENCE_TASK: &str = "team_shares_active";
const HOSTED_OUTBOUND_FENCE_TASK: &str = "team_hosted_outbound_pending";
const FENCE_SQL: &str = "SELECT EXISTS(SELECT 1 FROM maintenance WHERE task=?1 AND done=1)";

pub fn is_local_only_flags(flags: &BTreeSet<String>) -> bool {
    flags.contains(LOCAL_ONLY_FLAG)
}

pub fn is_local_only(thread: &Thread) -> bool {
    is_local_only_flags(&thread.flags)
}

pub fn is_thread_shareable(thread: &Thread) -> bool {
    !crate::artifact_shares::is_thread_blocked_for_sharing(thread)
}

/// Explicit allowlist of `ItemKind` values permitted in external-team
/// transcript projections (`user`, `assistant`). Every other kind (`system`,
/// `peer`, `reasoning`, `tool`, `error`, `approval`, `question`, `compaction`,
/// and any future/unknown kind) is dropped by default.
pub(crate) const EXTERNAL_TEAM_ALLOWED_ITEM_KINDS: &[&str] = &["user", "assistant"];

/// Explicit allowlist of `journal` entry kinds permitted in external-team
/// record projections (`milestone`, `plan`, `brief`, `request_settled`). Every
/// other kind (`settings`, `created`, `worktree`, `workspace`, `setup`,
/// `memory_*`, `commit`, `git`, `forked`, `kill`, `stop_all`, `delivery_error`,
/// `acknowledged`, and any future/unknown kind) is dropped by default.
pub(crate) const EXTERNAL_TEAM_ALLOWED_JOURNAL_KINDS: &[&str] =
    &["milestone", "plan", "brief", "request_settled"];

fn pick_fields(value: &serde_json::Value, fields: &[&str]) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for field in fields {
        if let Some(v) = value.get(*field) {
            out.insert((*field).to_owned(), v.clone());
        }
    }
    serde_json::Value::Object(out)
}

fn project_array(
    value: Option<&serde_json::Value>,
    project: impl Fn(&serde_json::Value) -> Option<serde_json::Value>,
) -> serde_json::Value {
    serde_json::Value::Array(
        value
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(project)
            .collect(),
    )
}

/// Projects an answer item (`Message::Answer`) using ONLY the user's explicit
/// `selected` choices and free-text `text` from each answered question,
/// omitting generated question framing and `answer.attachments[].path` metadata.
/// Returns `None` for legacy/unstructured answer items that lack structured
/// `message.questions` or have no non-empty answer text/choices.
fn project_external_answer_text(item: &serde_json::Value) -> Option<String> {
    let questions = item.get("message")?.get("questions")?.as_array()?;
    let mut parts: Vec<String> = Vec::new();
    for q in questions {
        let Some(ans) = q.get("answer").and_then(serde_json::Value::as_object) else {
            continue;
        };
        if ans.get("skipped").and_then(serde_json::Value::as_bool) == Some(true) {
            continue;
        }
        let selected: Vec<&str> = ans
            .get("selected")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let text = ans
            .get("text")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        match (selected.is_empty(), text.is_empty()) {
            (false, false) => parts.push(format!("{}: {text}", selected.join(", "))),
            (false, true) => parts.push(selected.join(", ")),
            (true, false) => parts.push(text.to_owned()),
            (true, true) => {}
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Projects one transcript item for an external-team caller using a strict
/// deny-by-default allowlist of kinds and fields. Unknown or non-allowlisted
/// kinds (and scheduled system/tick/restart notices) return `None`.
/// Saved question answers (`Message::Answer` / `answerTo`) are projected from
/// structured `selected` choices and free-text `text` only (never copying
/// generated `answer_body` JSON or `attachments[].path` metadata).
pub(crate) fn project_external_item(item: &serde_json::Value) -> Option<serde_json::Value> {
    let kind = item["kind"].as_str()?;
    if !EXTERNAL_TEAM_ALLOWED_ITEM_KINDS.contains(&kind) {
        return None;
    }
    if item["scheduled"].as_bool() == Some(true)
        || item
            .get("message")
            .and_then(|m| m.get("type"))
            .and_then(serde_json::Value::as_str)
            == Some("notice")
        || item
            .get("interruptedAt")
            .and_then(serde_json::Value::as_str)
            .is_some()
    {
        return None;
    }
    let is_answer = item
        .get("message")
        .and_then(|m| m.get("type"))
        .and_then(serde_json::Value::as_str)
        == Some("answer")
        || item
            .get("answerTo")
            .and_then(serde_json::Value::as_str)
            .is_some();
    let mut projected = pick_fields(item, &["id", "seq", "kind", "text", "at", "state", "from"]);
    if projected
        .get("from")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|from| !from.starts_with("external:"))
        && let Some(obj) = projected.as_object_mut()
    {
        obj.remove("from");
    }
    if is_answer {
        let clean = project_external_answer_text(item)?;
        if let Some(obj) = projected.as_object_mut() {
            obj.insert("text".to_owned(), serde_json::Value::String(clean));
        }
    }
    Some(projected)
}

/// Projects one journal entry for an external-team caller using a strict
/// deny-by-default allowlist of kinds and fields (never emitting `data`).
/// Unknown or non-allowlisted kinds return `None`.
pub(crate) fn project_external_journal_entry(
    entry: &serde_json::Value,
) -> Option<serde_json::Value> {
    let kind = entry["kind"].as_str()?;
    if !EXTERNAL_TEAM_ALLOWED_JOURNAL_KINDS.contains(&kind) {
        return None;
    }
    Some(pick_fields(entry, &["id", "at", "kind", "text"]))
}

fn project_external_state(raw: &serde_json::Value) -> serde_json::Value {
    let mut out = match pick_fields(
        raw,
        &[
            "threadId",
            "title",
            "status",
            "placement",
            "warp",
            "parent",
            "activeTurn",
            "queuePaused",
            "blockedOnQuestion",
            "compacting",
        ],
    ) {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    out.insert(
        "children".to_owned(),
        project_array(raw.get("children"), |child| {
            Some(project_external_state(child))
        }),
    );
    serde_json::Value::Object(out)
}

/// Single deny-by-default serializer/filter for every `read_thread` response
/// (`Records`, `State`, `Transcript`) returned to a `Caller::ExternalTeam`
/// turn — used identically for local reads (`records.rs`) AND remote peer reads
/// (`workflow.rs::filter_remote_read_reply`). Only explicitly allowlisted
/// sections, item/journal kinds, and fields are emitted; unknown or future
/// kinds and owner-private fields (`cwd`, `worktree`, `draft`, `instructions`,
/// `scratchpad`, `workspaces`, `prs`, `evidence`, raw tool outputs,
/// `created`/`worktree`/`settings` journal entries) are dropped automatically.
pub(crate) fn project_external_read_thread(
    view: crate::records::ThreadView,
    raw: &serde_json::Value,
) -> serde_json::Value {
    match view {
        crate::records::ThreadView::Records => {
            let thread = raw
                .get("thread")
                .map(|t| {
                    pick_fields(
                        t,
                        &[
                            "id",
                            "title",
                            "status",
                            "placement",
                            "warp",
                            "parent",
                            "lastUsedAt",
                            "deleted",
                        ],
                    )
                })
                .unwrap_or(serde_json::Value::Null);
            let artifacts = project_array(raw.get("artifacts"), |doc| {
                if doc["trashed"].as_bool() == Some(true) {
                    return None;
                }
                Some(pick_fields(
                    doc,
                    &[
                        "id",
                        "kind",
                        "title",
                        "overview",
                        "plan",
                        "text",
                        "summary",
                        "revision",
                        "state",
                        "todos",
                        "at",
                        "createdAt",
                        "updatedAt",
                    ],
                ))
            });
            let milestones = project_array(raw.get("milestones"), |row| {
                Some(pick_fields(
                    row,
                    &[
                        "id",
                        "title",
                        "kind",
                        "state",
                        "area",
                        "revision",
                        "at",
                        "occurredAt",
                    ],
                ))
            });
            let journal = project_array(raw.get("journal"), project_external_journal_entry);
            let project_need = |need: &serde_json::Value| {
                Some(pick_fields(
                    need,
                    &[
                        "id",
                        "kind",
                        "title",
                        "question",
                        "blockedOn",
                        "context",
                        "options",
                        "priority",
                        "status",
                    ],
                ))
            };
            let needs_human = project_array(raw.get("needsHuman"), project_need);
            let resolved_needs = project_array(raw.get("resolvedNeeds"), project_need);
            serde_json::json!({
                "thread": thread,
                "artifacts": artifacts,
                "milestones": milestones,
                "journal": journal,
                "needsHuman": needs_human,
                "resolvedNeeds": resolved_needs,
                "workspaces": [],
                "prs": [],
            })
        }
        crate::records::ThreadView::State => project_external_state(raw),
        crate::records::ThreadView::Transcript => {
            let mut out = match pick_fields(raw, &["threadId", "before"]) {
                serde_json::Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            out.insert(
                "items".to_owned(),
                project_array(raw.get("items"), project_external_item),
            );
            serde_json::Value::Object(out)
        }
    }
}

pub fn preflight_share_thread(thread: &Thread) -> Result<()> {
    if thread.deleted {
        bail!("Deleted threads cannot be shared with a team");
    }
    if thread.memory_agent {
        bail!("The memory agent thread cannot be shared with a team");
    }
    if thread.published.is_some() {
        bail!("Team conversations cannot be shared with a team");
    }
    if thread.remote.is_some() {
        bail!("Remote threads cannot be shared with a team");
    }
    if is_local_only(thread) {
        bail!("Local-only threads cannot be shared with a team");
    }
    if crate::artifact_shares::is_thread_blocked_for_sharing(thread) {
        bail!("Private or restricted threads cannot be shared with a team");
    }
    Ok(())
}

/// Full share preflight checking thread flags AND personal-memory consent
/// (`store.memory_withheld`): refuses exposing histories that already consumed
/// personal memory without explicit `memory_shared` consent.
pub fn preflight_share_thread_with_store(
    store: &crate::store::Store,
    thread: &Thread,
) -> Result<()> {
    preflight_share_thread(thread)?;
    if store.memory_withheld(&thread.id)? {
        bail!(
            "Thread history already includes personal memory; allow sharing its memory before sharing with a team"
        );
    }
    Ok(())
}

/// Cancels any unsettled `Caller::ExternalTeam` requests bound to `share_id`
/// in `threads.sqlite` and unconditionally revokes `share_id` in the sidecar.
pub fn revoke_share_and_cancel_requests(
    root: &Path,
    store: &mut crate::store::Store,
    share_id: &str,
) -> Result<Option<ShareRevocation>> {
    let _ = store.cancel_external_team_requests_for_share(share_id)?;
    let Some(mut db) = TeamSharingDb::open_if_exists(root)? else {
        return Ok(None);
    };
    let rev = db.revoke_share(share_id)?;
    set_fence_durable(store, db.requires_active_share_fence()?)?;
    Ok(rev)
}

pub fn filter_shareable_warp_threads(threads: Vec<Thread>) -> Vec<Thread> {
    threads.into_iter().filter(is_thread_shareable).collect()
}

/// Production SQL for the non-quiescent external-team fence check
/// (uses the `requests_external_team_resumable` partial index).
///
/// Structural complement: fences at `user_version = 6` whenever ANY thread's
/// current request (`r.id = t.requestId`) is an external-team row whose
/// `outcome` is not `'replied'`/`'retired'` AND the thread is NOT cleanly
/// quiescent (`status <> 'idle'`, `interruptedByAll = 1`, `stoppedByAll = 1`,
/// or `failedOn IS NOT NULL`, regardless of placement). Covers `running`,
/// `waiting`, `disconnected`, `failed`, Stop All Threads, and retire/restore
/// without enumerating individual paths, while never falsely fencing unrelated
/// local turns after `t.requestId` moves on.
pub(crate) const RESUMABLE_EXTERNAL_TEAM_FENCE_SQL: &str = "SELECT EXISTS(
    SELECT 1 FROM requests r
    JOIN threads t ON t.id = r.thread_id
    WHERE json_extract(r.body,'$.externalTeamCaller') IS NOT NULL
      AND COALESCE(json_extract(r.body,'$.outcome'),'') NOT IN ('replied','retired')
      AND r.id = json_extract(t.body,'$.requestId')
      AND (
          COALESCE(json_extract(t.body,'$.status'),'') NOT IN ('idle','killed')
          OR COALESCE(json_extract(t.body,'$.interruptedByAll'),0) = 1
          OR COALESCE(json_extract(t.body,'$.stoppedByAll'),0) = 1
          OR json_extract(t.body,'$.failedOn') IS NOT NULL
      )
)";

/// Production SQL for the `local_only` thread fence check when `purged_threads`
/// is present (uses the `threads_flagged` partial index).
pub(crate) const LOCAL_ONLY_THREAD_FENCE_SQL: &str = "SELECT EXISTS(
    SELECT 1 FROM threads
    WHERE json_type(body,'$.flags')='array'
      AND json_array_length(body,'$.flags')>0
      AND EXISTS(
          SELECT 1 FROM json_each(json_extract(body,'$.flags'))
          WHERE value = ?1
      )
      AND NOT (
          json_extract(body,'$.deleted')=1
          AND id IN (SELECT thread_id FROM purged_threads)
      )
)";

/// Returns `true` if `share` currently covers `thread` (directly or via its warp).
pub fn share_covers_thread(share: &TeamShare, thread: &Thread) -> bool {
    match share.target_kind {
        ShareTargetKind::Thread => share.target_id == thread.id,
        ShareTargetKind::Warp => thread.warp.as_deref() == Some(share.target_id.as_str()),
    }
}

/// Single structural execution choke point invoked by `Agent::admit_turn`
/// (every turn start: `action::send`, `Agent::start_admitted` peer/delegation
/// wakes, `sleep::resume_persistent`, `RequestOrigin::Resume`, Stop-All resume)
/// and `RiverPilotHost::tool_unavailable` (every tool start).
///
/// Re-checks live authorization for:
/// - `request_id` (when provided and external-team, plus `thread.request_id` if
///   `request_id` is a `resume = true` recovery row), AND
/// - every currently active external-team request carried by `thread_id` (such
///   as a delegating/waiting turn woken by a peer event, or an active external
///   request carried across a persistent-thread restart notice).
///
/// For threads with no external-team requests returns `Ok(true)` with zero
/// sidecar I/O. If any external request is unauthorized (canceled, sharing
/// turned off, thread blocked/`local_only`, share revoked/missing/paused/Read-
/// only, target uncovered, or peer removed from ACL), atomically settles the
/// unauthorized external work as `'canceled'` (clearing thread resumability
/// only when `threads.requestId` matches) and returns `Ok(false)`.
pub fn authorize_external_team_turn(
    root: &Path,
    config: &TeamSharingConfig,
    store: &mut crate::store::Store,
    thread_id: &str,
    request_id: Option<&str>,
) -> Result<bool> {
    authorize_external_team_turn_for_owner(root, config, store, thread_id, request_id, None)
}

pub(crate) fn hosted_owner_check(core: &Core) -> Option<Option<String>> {
    directories()
        .into_iter()
        .find_map(|d| d.owner_subject(core))
}

pub fn authorize_external_team_turn_for_owner(
    root: &Path,
    config: &TeamSharingConfig,
    store: &mut crate::store::Store,
    thread_id: &str,
    request_id: Option<&str>,
    hosted_owner: Option<Option<&str>>,
) -> Result<bool> {
    let thread = store.thread(thread_id)?;
    let mut to_check: Vec<crate::delegation::ExternalTeamRequestMeta> = Vec::new();
    let mut request_is_external = false;
    let mut request_is_restart_notice = false;
    if let Some(rid) = request_id {
        if let Some(meta) = store.external_team_caller_for_request(thread_id, rid)? {
            request_is_external = true;
            to_check.push(meta);
        } else if store.queued_is_restart_notice(thread_id, rid)? {
            request_is_restart_notice = true;
        }
    } else if thread.status.busy()
        && !thread.peer_only
        && let Some(current_rid) = thread.request_id.as_deref()
        && let Some(meta) = store.external_team_caller_for_request(thread_id, current_rid)?
        && !matches!(meta.outcome.as_deref(), Some("replied" | "retired"))
    {
        // Key tool-gate & busy peer-wake checks off the running turn's own
        // unfinished/canceled `requestId` (ignoring finished `replied`/`retired`
        // rows and `peer_only` wakes so later owner wakes are never affected),
        // keeping repeated tool calls blocked until the canceled turn ends.
        request_is_external = true;
        to_check.push(meta);
    }
    let current_is_non_external = request_id.is_none()
        && !request_is_external
        && (thread.peer_only
            || thread.request_id.as_deref().is_some_and(|rid| {
                match store.external_team_caller_for_request(thread_id, rid) {
                    Ok(None) => true,
                    Ok(Some(meta)) => {
                        matches!(meta.outcome.as_deref(), Some("replied" | "retired"))
                    }
                    Err(_) => false,
                }
            }));
    for meta in store.active_external_team_requests(thread_id)? {
        if !to_check.iter().any(|existing| existing.id == meta.id) {
            to_check.push(meta);
        }
    }
    if let Some(meta) = store.interrupted_external_team_request(thread_id)?
        && !to_check.iter().any(|existing| existing.id == meta.id)
    {
        to_check.push(meta);
    }
    if to_check.is_empty() {
        return Ok(true);
    }

    let db = if config.iroh_enabled != Some(false) {
        TeamSharingDb::open_if_exists_read_only(root)?
    } else {
        None
    };

    let mut unauthorized_ids: Vec<String> = Vec::new();
    let mut cancel_current_too = false;
    for meta in &to_check {
        let ok = meta.outcome.as_deref() != Some("canceled")
            && match db.as_ref() {
                Some(db) => {
                    let caller = auth::ExternalCallerIdentity::from_stored_caller(&meta.caller);
                    match auth::evaluate_share_access(
                        store,
                        db,
                        config,
                        auth::ShareAccessRequest {
                            caller: &caller,
                            share_id: &meta.caller.share_id,
                            target_thread_id: thread_id,
                            mode: auth::ExternalAccessMode::Write,
                            min_share_set_version: None,
                        },
                    )? {
                        Ok(a) if a.share.audience_kind != AudienceKind::Peers => match hosted_owner
                        {
                            Some(sub) => {
                                config.hosted_directory_enabled
                                    && sub.is_some()
                                    && db.directory_owner_block_reason(sub)?.is_none()
                                    && db.directory_policy_freshness_error()?.is_none()
                            }
                            None => true,
                        },
                        Ok(_) => true,
                        Err(_) => false,
                    }
                }
                None => false,
            };
        if !ok {
            unauthorized_ids.push(meta.id.clone());
            if meta.resume {
                cancel_current_too = true;
            }
        }
    }
    if unauthorized_ids.is_empty() {
        return Ok(true);
    }
    if cancel_current_too
        && let Some(current_rid) = thread.request_id.as_deref()
        && !unauthorized_ids.iter().any(|id| id == current_rid)
        && store
            .external_team_caller_for_request(thread_id, current_rid)?
            .is_some()
    {
        unauthorized_ids.push(current_rid.to_owned());
    }
    // Only refuse the turn when THIS turn's own request is unauthorized (an
    // external request, a restart notice carrying revoked external work, or a
    // wake/tool check on an external turn). If an unrelated human message or
    // human turn merely carried a stale external row, we cleaned up the stale
    // row above and let the human's own work proceed without stranding it!
    let refuse_this_turn = match request_id {
        Some(rid) => {
            (request_is_external && unauthorized_ids.iter().any(|id| id == rid))
                || request_is_restart_notice
        }
        None => !current_is_non_external,
    };
    let was_paused = thread.queue_paused;
    for rid in &unauthorized_ids {
        store.cancel_external_team_request_by_id(thread_id, rid)?;
    }
    if !refuse_this_turn && !was_paused {
        // An owner turn/steer took over while writes were paused or revoked on
        // a persistent external turn: preserve the owner's unpaused queue state
        // so the owner's turn and subsequent ticks/messages stay unblocked!
        let mut refreshed = store.thread(thread_id)?;
        if refreshed.queue_paused {
            refreshed.queue_paused = false;
            store.save_thread(&refreshed)?;
        }
    }
    if refuse_this_turn
        && request_is_restart_notice
        && let Some(rid) = request_id
    {
        store.drop_queued_restart_notice(thread_id, rid)?;
    }
    Ok(!refuse_this_turn)
}

/// Convenience wrapper over [`authorize_external_team_turn`] for a single known
/// request ID.
pub fn authorize_external_team_request(
    root: &Path,
    config: &TeamSharingConfig,
    store: &mut crate::store::Store,
    thread_id: &str,
    request_id: &str,
) -> Result<bool> {
    authorize_external_team_turn(root, config, store, thread_id, Some(request_id))
}

/// Convenience wrapper over [`authorize_external_team_turn`] for thread-level
/// resume paths (`RequestOrigin::Resume`, Stop All Resume): re-checks live
/// authorization on `thread.request_id` and any carried active external work.
pub fn authorize_external_team_thread_resume(
    root: &Path,
    config: &TeamSharingConfig,
    store: &mut crate::store::Store,
    thread_id: &str,
) -> Result<bool> {
    authorize_external_team_thread_resume_for_owner(root, config, store, thread_id, None)
}

pub fn authorize_external_team_thread_resume_for_owner(
    root: &Path,
    config: &TeamSharingConfig,
    store: &mut crate::store::Store,
    thread_id: &str,
    hosted_owner: Option<Option<&str>>,
) -> Result<bool> {
    let req_id = store.thread(thread_id)?.request_id;
    authorize_external_team_turn_for_owner(
        root,
        config,
        store,
        thread_id,
        req_id.as_deref(),
        hosted_owner,
    )
}

fn set_maintenance_fence(conn: &rusqlite::Connection, task: &str, active: bool) -> Result<bool> {
    let q = "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='maintenance')";
    let has_m: bool = conn.query_row(q, [], |r| r.get(0))?;
    if !has_m || conn.query_row(FENCE_SQL, [task], |r| r.get::<_, bool>(0))? == active {
        return Ok(false);
    }
    let sql = if active {
        "INSERT OR REPLACE INTO maintenance(task,through,done) VALUES(?1,0,1)"
    } else {
        "DELETE FROM maintenance WHERE task=?1"
    };
    crate::store::atomically_conn(conn, "team_share_fence", |c| {
        c.execute(sql, [task])?;
        crate::store::sync_flag_schema_version_conn(c)
    })?;
    Ok(true)
}

pub(crate) fn set_active_shares_fence(conn: &rusqlite::Connection, active: bool) -> Result<bool> {
    set_maintenance_fence(conn, FENCE_TASK, active)
}

pub(crate) fn set_hosted_outbound_fence_durable(
    st: &mut crate::store::Store,
    active: bool,
) -> Result<()> {
    if st.with_durable_commit(|st| {
        set_maintenance_fence(&st.conn, HOSTED_OUTBOUND_FENCE_TASK, active)
    })? {
        let _ = st.checkpoint_wal_passive(std::time::Duration::from_secs(5));
    }
    Ok(())
}

pub(crate) fn lower_hosted_fence_if_idle(c: &Core, db: &TeamSharingDb, now: i64) {
    if !db.has_pending_hosted_request_routes(now).unwrap_or(true) {
        let mut st = c.state.store.lock();
        let _ = set_hosted_outbound_fence_durable(&mut st, false);
        drop(st);
        iroh_transport::wake_hosted_fence_reaper(&c.state.root);
    }
}

/// Indexed fence query matching `requests_external_team_undelivered` so `save_thread`
/// and status sync never scan the full `requests` history.
pub(crate) const UNDELIVERED_EXTERNAL_REPLY_FENCE_SQL: &str = "SELECT EXISTS(SELECT 1 FROM requests WHERE json_extract(body,'$.externalReplyDelivered')=0 AND COALESCE(json_extract(body,'$.outcome'),'')!='canceled' AND COALESCE(json_extract(body,'$.externalTeamCaller.requestId'),'')!='')";

/// Returns `10` while any unsettled/resumable/undelivered hosted `Caller::ExternalTeam`
/// row (`email` or `verifiedOrg`) or pending hosted outbound route exists (blocking
/// pre-3b-2b `2..=9` builds from deleting hosted replies when `team-peers.toml` lacks
/// the caller), `9` while OSS-only external requests/undelivered replies exist, `8`
/// while active team shares exist, `6` while any non-purged thread / peer-outbox row
/// persists `local_only`, else `2`.
pub(crate) fn external_caller_fence(conn: &rusqlite::Connection) -> Result<i64> {
    let q = "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)";
    let has = |t: &str| conn.query_row(q, [t], |r| r.get::<_, bool>(0));
    let ex =
        |sql: &str, p: &[&dyn rusqlite::ToSql]| conn.query_row(sql, p, |r| r.get::<_, bool>(0));
    let (has_req, has_th, has_maint) = (has("requests")?, has("threads")?, has("maintenance")?);
    if has_maint && ex(FENCE_SQL, &[&HOSTED_OUTBOUND_FENCE_TASK])? {
        return Ok(10);
    }
    const EXT_Q: &str = "SELECT EXISTS(SELECT 1 FROM requests WHERE json_extract(body,'$.caller.kind')='external_team')";
    const HOSTED_EXT_Q: &str = "SELECT EXISTS(SELECT 1 FROM requests WHERE json_extract(body,'$.caller.kind')='external_team' AND (json_extract(body,'$.caller.email') IS NOT NULL OR json_extract(body,'$.caller.verifiedOrg')=1))";
    const HOSTED_UNDELIV_Q: &str = "SELECT EXISTS(SELECT 1 FROM requests WHERE json_extract(body,'$.externalReplyDelivered')=0 AND COALESCE(json_extract(body,'$.outcome'),'')!='canceled' AND COALESCE(json_extract(body,'$.externalTeamCaller.requestId'),'')!='' AND (json_extract(body,'$.externalTeamCaller.email') IS NOT NULL OR json_extract(body,'$.externalTeamCaller.verifiedOrg')=1))";
    const HOSTED_RESUMABLE_Q: &str = "SELECT EXISTS(SELECT 1 FROM requests r JOIN threads t ON t.id=r.thread_id WHERE json_extract(r.body,'$.externalTeamCaller') IS NOT NULL AND COALESCE(json_extract(r.body,'$.outcome'),'') NOT IN ('replied','retired') AND (json_extract(r.body,'$.externalTeamCaller.email') IS NOT NULL OR json_extract(r.body,'$.externalTeamCaller.verifiedOrg')=1) AND (COALESCE(json_extract(r.body,'$.resume'),0)=1 OR (r.id=json_extract(t.body,'$.requestId') AND (COALESCE(json_extract(t.body,'$.status'),'') NOT IN ('idle','killed') OR COALESCE(json_extract(t.body,'$.interruptedByAll'),0)=1 OR COALESCE(json_extract(t.body,'$.stoppedByAll'),0)=1 OR json_extract(t.body,'$.failedOn') IS NOT NULL))))";
    if has_req {
        let any_ext = ex(EXT_Q, &[])?;
        let any_undeliv = ex(UNDELIVERED_EXTERNAL_REPLY_FENCE_SQL, &[])?;
        let any_res = has_th && ex(RESUMABLE_EXTERNAL_TEAM_FENCE_SQL, &[])?;
        if any_ext || any_undeliv || any_res {
            if (any_ext && ex(HOSTED_EXT_Q, &[])?)
                || (any_undeliv && ex(HOSTED_UNDELIV_Q, &[])?)
                || (any_res && ex(HOSTED_RESUMABLE_Q, &[])?)
            {
                return Ok(10);
            }
            return Ok(9);
        }
    }
    if has_maint && ex(FENCE_SQL, &[&FENCE_TASK])? {
        return Ok(8);
    }
    const TH_Q: &str = "SELECT EXISTS(SELECT 1 FROM threads WHERE json_type(body,'$.flags')='array' AND json_array_length(body,'$.flags')>0 AND EXISTS(SELECT 1 FROM json_each(json_extract(body,'$.flags')) WHERE value=?1))";
    let th_q = if has("purged_threads")? {
        LOCAL_ONLY_THREAD_FENCE_SQL
    } else {
        TH_Q
    };
    if has_th && ex(th_q, &[&LOCAL_ONLY_FLAG])? {
        return Ok(6);
    }
    const OB_Q: &str = "SELECT EXISTS(SELECT 1 FROM peer_outbox WHERE json_type(body,'$.sourceFlags')='array' AND json_array_length(body,'$.sourceFlags')>0 AND EXISTS(SELECT 1 FROM json_each(json_extract(body,'$.sourceFlags')) WHERE value=?1))";
    if has("peer_outbox")? && ex(OB_Q, &[&LOCAL_ONLY_FLAG])? {
        return Ok(6);
    }
    Ok(2)
}

pub(crate) fn set_fence_durable(st: &mut crate::store::Store, on: bool) -> Result<()> {
    let on = on || crate::local_history::hosted_history_delete_pending(&st.root);
    if st.with_durable_commit(|st| set_active_shares_fence(&st.conn, on))? {
        let _ = st.checkpoint_wal_passive(std::time::Duration::from_secs(5));
    }
    Ok(())
}

pub(crate) fn sync_active_shares_fence_at(root: &Path) -> Result<()> {
    let p = root.join("threads.sqlite");
    if p.exists() {
        let now = chrono::Utc::now().timestamp_millis();
        let (active, hosted_out) = match TeamSharingDb::open_if_exists_read_only(root)? {
            Some(d) => (
                d.requires_active_share_fence()?,
                d.has_pending_hosted_request_routes(now)?,
            ),
            None => (false, false),
        };
        let active = active || crate::local_history::hosted_history_delete_pending(root);
        let c = crate::store::connect(&p, rusqlite::OpenFlags::default(), None)?;
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        let changed = set_active_shares_fence(&c, active)?
            | set_maintenance_fence(&c, HOSTED_OUTBOUND_FENCE_TASK, hosted_out)?;
        if changed {
            let _ = c.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        }
    }
    Ok(())
}

pub(crate) fn needs_server_clear(root: &Path) -> Result<bool> {
    match TeamSharingDb::open_if_exists_read_only(root)? {
        Some(db) => db.needs_server_clear(),
        None => Ok(false),
    }
}

pub(crate) fn stamp_active_shares_fence(conn: &rusqlite::Connection) -> Result<()> {
    let _ = set_active_shares_fence(conn, true)?;
    Ok(())
}

pub(crate) fn stamp_active_shares_fence_at(root: &Path) -> Result<()> {
    set_active_shares_fence_at(root, true)
}

/// Stamps `team_shares_active` (`user_version = 8`) and truncates the WAL so
/// the main `threads.sqlite` file itself carries `v8` on disk before its WAL
/// sidecars are moved aside during a hosted history clear. Fails with a plain
/// error if an external reader blocks the checkpoint (`busy != 0`).
pub(crate) fn checkpoint_active_shares_fence_at(root: &Path, delete_journal: bool) -> Result<()> {
    let p = root.join("threads.sqlite");
    if p.exists() {
        let c = crate::store::connect(&p, rusqlite::OpenFlags::default(), None)?;
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        let _ = set_active_shares_fence(&c, true)?;
        let (busy, log, checkpointed): (i64, i64, i64) =
            c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        anyhow::ensure!(
            busy == 0 && (log <= 0 || checkpointed == log),
            "Another process is reading River Pilot's database; close it and try again"
        );
        if delete_journal {
            c.execute_batch("PRAGMA journal_mode=DELETE;")?;
        }
    }
    Ok(())
}

fn set_active_shares_fence_at(root: &Path, active: bool) -> Result<()> {
    let p = root.join("threads.sqlite");
    if p.exists() {
        let c = crate::store::connect(&p, rusqlite::OpenFlags::default(), None)?;
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        if set_active_shares_fence(&c, active)? {
            let _ = c.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        }
    }
    Ok(())
}

pub(crate) fn on_clear_local_history(root: &Path, keep_host_identity: bool) -> Result<()> {
    rpcs::stop_directory_reconcile_workers_for_root(root);
    let _g = rpcs::lock_share_mutations();
    if keep_host_identity {
        if let Some(mut db) = TeamSharingDb::open_if_exists(root)? {
            // Fence-before-commit: raise `threads.sqlite` `user_version = 8` durably BEFORE
            // writing `pending_host_clear_seq` to `team-sharing.sqlite`, so even a crash right
            // after replacing `threads.sqlite` never exposes pending clear state to pre-team-sharing
            // rollback binaries (`daeeaeb268d`) whose clear logic deletes `team_meta`.
            if db.needs_server_clear()? {
                set_active_shares_fence_at(root, true)?;
            }
            #[cfg(test)]
            rpcs::test_hook("before_history_clear_sidecar_commit", "clear");
            db.clear_history_preserving_identity().inspect_err(|_| {
                let _ = sync_active_shares_fence_at(root);
            })?;
        }
    } else {
        let _ob = iroh_transport::lock_outbox_db();
        db::remove_sidecars(root)?;
        remove_peers_file(root)?;
    }
    sync_active_shares_fence_at(root)?;
    // Update-then-revoke order: clear persisted/cached authorization BEFORE revoking live lines.
    shared_offers(root).cancel_offer();
    shared_lines(root).revoke_all(&river_pilot_net::Close::new(
        river_pilot_net::CloseCode::TEAM_REVOKED,
        "Team history cleared",
    ));
    clear_outbound_pool(root);
    Ok(())
}

pub(crate) fn enter_clearing_fence(core: &Core) -> rpcs::TeamClearingFence {
    rpcs::enter_team_clearing_fence(&core.state.root)
}

/// Best-effort bounded-timeout server-side host clear invoked before `Scope::Everything`
/// revokes OAuth sessions and wipes local state. Never blocks offline full reset.
pub(crate) async fn clear_hosted_directory_for_reset(core: &Core) {
    if !sharing_enabled(core)
        || !core
            .state
            .config
            .lock()
            .team_sharing
            .hosted_directory_enabled
    {
        return;
    }
    let _fence = enter_clearing_fence(core);
    rpcs::stop_directory_reconcile_workers_for_root(&core.state.root);
    let lock = rpcs::directory_host_clear_lock(&core.state.root);
    let res = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let _guard = lock.lock().await;
        // Drain every in-flight per-target share publication (`PUT /shares`, `PATCH /pause`,
        // `DELETE /shares/{id}`) while `_fence` blocks new publications, so nothing can commit
        // after our clear snapshot/call and survive session revocation.
        rpcs::drain_directory_target_locks(&core.state.root).await;
        let root = core.state.root.clone();
        let target = tokio::task::spawn_blocking(move || {
            TeamSharingDb::open_if_exists_read_only(&root)?
                .and_then(|db| db.reset_host_clear_target().transpose())
                .transpose()
        })
        .await
        .ok()
        .and_then(|r| r.ok())
        .flatten();
        let Some((host_id, clear_seq)) = target else {
            return;
        };
        let core_for_avail = core.clone();
        let avail: Vec<_> = tokio::task::spawn_blocking(move || {
            directories()
                .into_iter()
                .filter(|d| d.is_available(&core_for_avail))
                .collect()
        })
        .await
        .unwrap_or_default();
        for dir in avail {
            if let Err(err) = dir.clear_host(core, &host_id, clear_seq).await {
                tracing::warn!(
                    directory = dir.id(),
                    error = %format!("{err:#}"),
                    "best-effort hosted directory clear before full reset deferred"
                );
            }
        }
    })
    .await;
    if res.is_err() {
        tracing::warn!("best-effort hosted directory clear before full reset timed out");
    }
}

pub(crate) fn on_thread_purged(root: &Path, thread_id: &str) -> Result<()> {
    if let Some(mut db) = TeamSharingDb::open_if_exists(root)? {
        db.purge_thread(thread_id)?;
    }
    Ok(())
}

pub(crate) fn on_thread_blocked(root: &Path, thread_id: &str) -> Result<()> {
    if let Some(mut db) = TeamSharingDb::open_if_exists(root)? {
        let _ = db.revoke_by_target(ShareTargetKind::Thread, thread_id)?;
    }
    Ok(())
}

/// Affected threads and exact `(thread_id, revoked_request_id)` pairs for
/// actively running external-team turns so async callers emit queue updates
/// and stop ONLY the specific revoked external turn — never an owner turn or
/// an unrelated still-authorized thread-share turn.
#[derive(Default)]
pub(crate) struct RevokedExternalTurns {
    pub affected_threads: Vec<String>,
    pub running_external: Vec<(String, String)>,
}

impl RevokedExternalTurns {
    pub(crate) fn extend(&mut self, other: Self) {
        self.affected_threads.extend(other.affected_threads);
        self.running_external.extend(other.running_external);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.affected_threads.is_empty() && self.running_external.is_empty()
    }
}

/// Revokes any `ShareTargetKind::Warp` share for `warp_id`, cancels all
/// unsettled `Caller::ExternalTeam` requests bound to that share, and reports
/// affected threads plus exact `(thread_id, request_id)` pairs whose currently
/// running external-team turn belongs to THIS deleted warp share.
pub(crate) fn on_warp_deleted(
    root: &Path,
    store: &mut crate::store::Store,
    warp_id: &str,
) -> Result<RevokedExternalTurns> {
    let Some(mut db) = TeamSharingDb::open_if_exists(root)? else {
        return Ok(RevokedExternalTurns::default());
    };
    let Some(share) = db.get_share_by_target(ShareTargetKind::Warp, warp_id)? else {
        return Ok(RevokedExternalTurns::default());
    };
    let revoked = rpcs::cancel_reqs(store, &share.id, None)?;
    let _ = store.cancel_external_team_requests_for_share(&share.id)?;
    let _ = db.revoke_share(&share.id)?;
    set_fence_durable(store, db.requires_active_share_fence()?)?;
    Ok(revoked)
}

/// Emits queue updates for affected threads and stops each still-running
/// revoked external-team turn (re-checking the exact revoked `request_id`
/// under the delivery lock so neither an owner turn nor an unrelated
/// still-authorized external turn is ever stopped).
pub(crate) async fn finish_revoked_external_turns(core: &Core, revoked: &RevokedExternalTurns) {
    for tid in &revoked.affected_threads {
        let _ = crate::queue::emit(core, tid);
    }
    for (tid, revoked_rid) in &revoked.running_external {
        let _guard = match core.state.agent.lock_delivery(tid).await {
            Ok(guard) => guard,
            Err(error) => {
                tracing::warn!(
                    thread = %tid,
                    request = %revoked_rid,
                    error = %format!("{error:#}"),
                    "acquiring delivery lock to stop revoked external team turn"
                );
                continue;
            }
        };
        let still_same_external = {
            let store = core.state.store.lock();
            store
                .find_thread(tid)
                .ok()
                .flatten()
                .is_some_and(|t| t.request_id.as_deref() == Some(revoked_rid.as_str()))
                && store.is_running_external_team_turn(tid).unwrap_or(false)
        };
        if !still_same_external {
            continue;
        }
        if let Err(error) = core.state.agent.stop(core, tid).await {
            tracing::warn!(
                thread = %tid,
                request = %revoked_rid,
                error = %format!("{error:#}"),
                "stopping revoked external team turn"
            );
        }
    }
}

/// Parameters for [`enqueue_external_turn`].
pub struct ExternalTurnInput<'a> {
    pub caller: &'a ExternalCallerIdentity,
    pub share_id: &'a str,
    pub thread_id: &'a str,
    pub external_request_id: &'a str,
    pub kind: ExternalContextKind,
    pub text: &'a str,
    pub min_share_set_version: Option<i64>,
}

/// Snapshot of workspace paths and Git repositories covered by an active or
/// revoked team share, historical `external_team` request, or durable
/// `sandboxed-checkouts.json` write record.
#[derive(Debug, Clone)]
pub(crate) enum SandboxedGitCheck {
    #[cfg(test)]
    Never,
    Always,
    Scoped {
        root: std::path::PathBuf,
        generation: u64,
        targets: Vec<SandboxedGitTarget>,
    },
}

type BarrierInFlight = (u64, Option<std::path::PathBuf>, Vec<std::path::PathBuf>);
type BarrierDraining = (u64, std::path::PathBuf, Vec<std::path::PathBuf>);

struct UnsandboxedGitBarrierState {
    next_id: u64,
    draining: Vec<BarrierDraining>,
    generations: std::collections::BTreeMap<std::path::PathBuf, u64>,
    in_flight: Vec<BarrierInFlight>,
}

static UNSANDBOXED_GIT_BARRIER: LazyLock<(
    parking_lot::Mutex<UnsandboxedGitBarrierState>,
    tokio::sync::Notify,
)> = LazyLock::new(|| {
    (
        parking_lot::Mutex::new(UnsandboxedGitBarrierState {
            next_id: 1,
            draining: Vec::new(),
            generations: std::collections::BTreeMap::new(),
            in_flight: Vec::new(),
        }),
        tokio::sync::Notify::new(),
    )
});

/// RAII guard held across an unsandboxed background Git inspection or restore.
pub(crate) struct UnsandboxedGitGuard {
    id: u64,
}

impl Drop for UnsandboxedGitGuard {
    fn drop(&mut self) {
        let (lock, notify) = &*UNSANDBOXED_GIT_BARRIER;
        lock.lock().in_flight.retain(|(id, _, _)| *id != self.id);
        notify.notify_waiters();
    }
}

/// RAII guard held from draining in-flight unsandboxed inspections until
/// `record_sandboxed_checkouts_atomic` finishes persisting the checkout.
pub(crate) struct UnsandboxedGitDrainGuard {
    id: u64,
}

impl Drop for UnsandboxedGitDrainGuard {
    fn drop(&mut self) {
        UNSANDBOXED_GIT_BARRIER
            .0
            .lock()
            .draining
            .retain(|(id, _, _)| *id != self.id);
    }
}

fn canonical_root(root: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

fn paths_overlap(a: &[std::path::PathBuf], b: &[std::path::PathBuf]) -> bool {
    a.is_empty()
        || b.is_empty()
        || a.iter().any(|pa| {
            b.iter()
                .any(|pb| pa == pb || pa.starts_with(pb) || pb.starts_with(pa))
        })
}

fn scope_paths_for(cwds: &[&str], live_repo: Option<&str>, require_git: bool) -> Vec<PathBuf> {
    let mut set = BTreeSet::new();
    for raw in cwds
        .iter()
        .copied()
        .chain(live_repo)
        .filter(|s| !s.is_empty())
    {
        let norm = normalize_git_path(raw);
        if let Some(common) = git_common_dir_on_disk(&norm) {
            set.insert(river_pilot_installer::ipc::strip_windows_verbatim(common));
        } else if require_git {
            return Vec::new();
        }
        set.insert(norm);
    }
    set.into_iter().collect()
}

fn barrier_generation(canon_root: &Path) -> u64 {
    UNSANDBOXED_GIT_BARRIER
        .0
        .lock()
        .generations
        .get(canon_root)
        .copied()
        .unwrap_or(0)
}

fn bump_barrier_generation(root: &Path) {
    let mut state = UNSANDBOXED_GIT_BARRIER.0.lock();
    let epoch = state.generations.entry(canonical_root(root)).or_insert(0);
    *epoch = epoch.wrapping_add(1);
}

#[cfg(test)]
pub(crate) fn is_root_draining(root: &Path) -> bool {
    barrier_changed_or_draining(&canonical_root(root), 0, None).1
}

fn barrier_changed_or_draining(
    canon_root: &Path,
    snapshot_gen: u64,
    scope: Option<&[std::path::PathBuf]>,
) -> (bool, bool) {
    let state = UNSANDBOXED_GIT_BARRIER.0.lock();
    let changed = state.generations.get(canon_root).copied().unwrap_or(0) != snapshot_gen;
    let draining = state
        .draining
        .iter()
        .any(|(_, r, p)| r == canon_root && scope.is_none_or(|s| paths_overlap(p, s)));
    (changed, draining)
}

/// Marks `raw_paths` (or all of `root` when empty) draining against new
/// unsandboxed background Git inspections, invalidates pre-write snapshots,
/// and awaits overlapping in-flight inspections without blocking unrelated repos.
pub(crate) async fn fence_unsandboxed_git_and_drain_async(
    root: &Path,
    raw_paths: &[String],
) -> Result<UnsandboxedGitDrainGuard> {
    let (root_owned, raw_owned) = (root.to_path_buf(), raw_paths.to_vec());
    let (canon, drain_paths) = tokio::task::spawn_blocking(move || {
        let refs: Vec<&str> = raw_owned.iter().map(String::as_str).collect();
        (
            canonical_root(&root_owned),
            scope_paths_for(&refs, None, true),
        )
    })
    .await?;
    let (lock, notify) = &*UNSANDBOXED_GIT_BARRIER;
    let id = {
        let mut state = lock.lock();
        let id = state.next_id;
        state.next_id = id.wrapping_add(1);
        state
            .draining
            .push((id, canon.clone(), drain_paths.clone()));
        let epoch = state.generations.entry(canon.clone()).or_insert(0);
        *epoch = epoch.wrapping_add(1);
        id
    };
    let guard = UnsandboxedGitDrainGuard { id };
    tokio::time::timeout(std::time::Duration::from_secs(35), async {
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !lock.lock().in_flight.iter().any(|(_, r, p)| {
                r.as_ref().is_none_or(|r| r == &canon) && paths_overlap(p, &drain_paths)
            }) {
                return;
            }
            notified.await;
        }
    })
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "timed out waiting for in-flight background Git inspections to finish before external write"
        )
    })?;
    Ok(guard)
}

/// Single-profile durable list of checkout paths that have admitted
/// external-team writes or need pinned-binary/risky-repo protection across
/// thread deletion, rebinding, local-history clear, and restart.
pub(crate) const SANDBOXED_CHECKOUTS_FILE: &str = "sandboxed-checkouts.json";

static SANDBOXED_CHECKOUTS_LOCK: LazyLock<parking_lot::Mutex<()>> =
    LazyLock::new(|| parking_lot::Mutex::new(()));
static SYNCED_CHECKOUTS: LazyLock<parking_lot::Mutex<BTreeSet<(std::path::PathBuf, String)>>> =
    LazyLock::new(|| parking_lot::Mutex::new(BTreeSet::new()));

#[cfg(test)]
static FAIL_NEXT_SANDBOXED_DIR_SYNC: LazyLock<parking_lot::Mutex<BTreeSet<std::path::PathBuf>>> =
    LazyLock::new(|| parking_lot::Mutex::new(BTreeSet::new()));

#[cfg(test)]
pub(crate) fn fail_next_sandboxed_checkout_dir_sync(root: &Path) {
    FAIL_NEXT_SANDBOXED_DIR_SYNC
        .lock()
        .insert(canonical_root(root));
}

fn read_checkouts_file_unlocked(path: &Path) -> Result<Vec<String>> {
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err.into()),
        Ok(meta) => {
            if !meta.file_type().is_file() {
                bail!("{} is not a regular file", path.display());
            }
            let raw = fs_err::read_to_string(path)?;
            Ok(serde_json::from_str(&raw)?)
        }
    }
}

pub(crate) fn read_sandboxed_checkouts(root: &Path) -> Result<Vec<String>> {
    let _guard = SANDBOXED_CHECKOUTS_LOCK.lock();
    read_checkouts_file_unlocked(&root.join(SANDBOXED_CHECKOUTS_FILE))
}

fn write_checkouts_file_durable(
    dir: &Path,
    dest: &Path,
    additions: &BTreeSet<String>,
) -> Result<bool> {
    #[cfg(unix)]
    let created_parents: Vec<std::path::PathBuf> = {
        let mut missing = Vec::new();
        let mut cur = Some(dir);
        while let Some(p) = cur {
            if p.exists() {
                break;
            }
            if let Some(parent) = p.parent() {
                missing.push(parent.to_path_buf());
            }
            cur = p.parent();
        }
        missing
    };
    crate::reset_fs::make_root(dir)?;
    let canon_dir = canonical_root(dir);
    let mut existing: BTreeSet<String> = read_checkouts_file_unlocked(dest)?.into_iter().collect();
    let all_durable = {
        let synced = SYNCED_CHECKOUTS.lock();
        additions.iter().all(|entry| {
            existing.contains(entry) && synced.contains(&(canon_dir.clone(), entry.clone()))
        })
    };
    if all_durable {
        return Ok(false);
    }
    existing.extend(additions.iter().cloned());
    let owned = crate::reset_fs::Owned::resolve(dir, None)?;
    let tmp = dir.join(format!(
        "sandboxed-checkouts.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let payload = serde_json::to_vec_pretty(&existing.into_iter().collect::<Vec<_>>())?;
    let write_res = (|| -> Result<()> {
        use std::io::Write as _;
        let mut file = fs_err::File::create(&tmp)?;
        file.write_all(&payload)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        crate::reset_fs::rename_owned_write_through(&owned, &tmp, dest)?;
        #[cfg(test)]
        if FAIL_NEXT_SANDBOXED_DIR_SYNC.lock().remove(&canon_dir) {
            bail!("injected parent directory sync_all failure");
        }
        #[cfg(unix)]
        {
            fs_err::File::open(dir)?.sync_all()?;
            for parent in &created_parents {
                if let Ok(parent_file) = fs_err::File::open(parent) {
                    let _ = parent_file.sync_all();
                }
            }
        }
        Ok(())
    })();
    if write_res.is_err() {
        let _ = crate::reset_fs::remove_owned(&owned, &tmp);
        return write_res.map(|()| false);
    }
    let mut synced = SYNCED_CHECKOUTS.lock();
    for entry in additions {
        synced.insert((canon_dir.clone(), entry.clone()));
    }
    Ok(true)
}

fn expand_sandboxed_checkout_entries(raw_paths: &[String]) -> BTreeSet<String> {
    let mut additions: BTreeSet<String> = BTreeSet::new();
    for raw in raw_paths {
        if raw.is_empty() {
            continue;
        }
        additions.insert(raw.clone());
        let norm = normalize_git_path(raw);
        additions.insert(norm.to_string_lossy().into_owned());
        if let Some(common) = git_common_dir_on_disk(&norm) {
            additions.insert(common.to_string_lossy().into_owned());
        }
    }
    additions
}

/// Returns `true` when every entry for `raw_paths` has already been durably
/// recorded in `<root>/sandboxed-checkouts.json` and registered in this
/// process, so repeat external writes do not re-drain in-flight inspections or
/// invalidate fresh `Scoped` snapshots.
///
/// Invariant: `SYNCED_CHECKOUTS` implies the checkout was already drained
/// because every in-daemon `record_sandboxed_checkouts_atomic` call runs under
/// `fence_unsandboxed_git_and_drain_async` (and `snapshot::restore` runs
/// offline under `store::Exclusive`).
pub(crate) fn checkouts_already_sandboxed(root: &Path, raw_paths: &[String]) -> bool {
    let additions = expand_sandboxed_checkout_entries(raw_paths);
    if additions.is_empty() {
        return true;
    }
    let canon_dir = canonical_root(root);
    let in_mem = {
        let synced = SYNCED_CHECKOUTS.lock();
        additions
            .iter()
            .all(|entry| synced.contains(&(canon_dir.clone(), entry.clone())))
    };
    if !in_mem {
        return false;
    }
    let _guard = SANDBOXED_CHECKOUTS_LOCK.lock();
    let Ok(on_disk) = read_checkouts_file_unlocked(&root.join(SANDBOXED_CHECKOUTS_FILE)) else {
        return false;
    };
    additions.iter().all(|entry| on_disk.contains(entry))
}

/// Crash-atomically records `raw_paths` (plus canonical forms and Git common
/// dirs) in `<root>/sandboxed-checkouts.json` and registers each checkout root
/// with `harness::environment::register_shared_workspace`.
pub(crate) fn record_sandboxed_checkouts_atomic(root: &Path, raw_paths: &[String]) -> Result<()> {
    let additions = expand_sandboxed_checkout_entries(raw_paths);
    for raw in raw_paths {
        if !raw.is_empty() {
            let expanded = std::path::PathBuf::from(crate::machine::expand_home(raw));
            river_pilot_harness::environment::register_shared_workspace(&expanded);
            let norm = normalize_git_path(raw);
            river_pilot_harness::environment::register_shared_workspace(&norm);
        }
    }
    if additions.is_empty() {
        return Ok(());
    }
    let _guard = SANDBOXED_CHECKOUTS_LOCK.lock();
    let result =
        write_checkouts_file_durable(root, &root.join(SANDBOXED_CHECKOUTS_FILE), &additions);
    if !matches!(result, Ok(false)) {
        bump_barrier_generation(root);
    }
    result.map(|_| ())
}

fn register_persisted_workspaces(root: &Path) -> Result<Vec<String>> {
    match read_sandboxed_checkouts(root) {
        Ok(list) => {
            for raw in &list {
                if !raw.is_empty() {
                    // Register unresolved expanded path so symlink aliases stay
                    // in `SHARED_WORKSPACE_RAW` alongside canonical roots.
                    river_pilot_harness::environment::register_shared_workspace(
                        std::path::PathBuf::from(crate::machine::expand_home(raw)),
                    );
                }
            }
            river_pilot_harness::environment::set_shared_workspaces_fail_closed(false);
            Ok(list)
        }
        Err(err) => {
            river_pilot_harness::environment::set_shared_workspaces_fail_closed(true);
            Err(err)
        }
    }
}

fn read_sidecar_shares(root: &Path) -> Result<(Vec<TeamShare>, Vec<RevokedTarget>)> {
    let Some(db) = TeamSharingDb::open_if_exists_read_only(root)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    Ok((db.list_shares()?, db.list_revoked_targets()?))
}

fn register_all_known_workspaces_conservatively(conn: &rusqlite::Connection) {
    let mut cwds = BTreeSet::new();
    let mut ok = false;
    if let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT json_extract(body,'$.cwd') FROM workspaces WHERE json_valid(body) AND COALESCE(json_extract(body,'$.cwd'),'') != ''",
    ) && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
    {
        ok = true;
        for row in rows {
            match row {
                Ok(cwd) if !cwd.is_empty() => {
                    cwds.insert(cwd);
                }
                Ok(_) => {}
                Err(_) => {
                    ok = false;
                }
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT json_extract(body,'$.cwd') FROM threads WHERE json_valid(body) AND COALESCE(json_extract(body,'$.cwd'),'') != ''",
    ) && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
    {
        for row in rows.flatten() {
            if !row.is_empty() {
                cwds.insert(row);
            }
        }
    }
    for cwd in cwds {
        river_pilot_harness::environment::register_shared_workspace(std::path::PathBuf::from(
            crate::machine::expand_home(&cwd),
        ));
    }
    if !ok {
        river_pilot_harness::environment::set_shared_workspaces_fail_closed(true);
    }
}

fn register_workspace_paths(paths: Vec<String>) {
    for raw in paths {
        if !raw.is_empty() {
            river_pilot_harness::environment::register_shared_workspace(std::path::PathBuf::from(
                crate::machine::expand_home(&raw),
            ));
        }
    }
}

/// Synchronous twin of [`load_sandboxed_git_check`] for startup seeding in
/// `State::new` and offline `migrate` / `snapshot::restore` callers that
/// already hold a SQLite connection.
pub(crate) fn load_sandboxed_git_check_from_conn(
    root: &Path,
    conn: &rusqlite::Connection,
) -> SandboxedGitCheck {
    let canon_root = canonical_root(root);
    let generation = barrier_generation(&canon_root);
    let (persisted, persisted_err) = match register_persisted_workspaces(root) {
        Ok(list) => (list, false),
        Err(err) => {
            tracing::warn!(
                error = %format!("{err:#}"),
                "reading sandboxed-checkouts.json failed; failing closed on git/gh/ssh resolution"
            );
            (Vec::new(), true)
        }
    };
    let (shares, revoked, sidecar_err) = match read_sidecar_shares(root) {
        Ok((s, r)) => (s, r, false),
        Err(err) => {
            tracing::warn!(
                error = %format!("{err:#}"),
                "reading team-sharing sidecar failed; failing closed to sandboxed git inspection"
            );
            (Vec::new(), Vec::new(), true)
        }
    };
    let (check, to_register) = collect_sandboxed_git_check_conn(
        &canon_root,
        generation,
        conn,
        &shares,
        &revoked,
        &persisted,
    );
    register_workspace_paths(to_register);
    if persisted_err || sidecar_err {
        SandboxedGitCheck::Always
    } else {
        check
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidecarFileState {
    Absent,
    Present,
    Error,
}

fn sidecar_file_state(path: &Path) -> SidecarFileState {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => SidecarFileState::Present,
        Ok(_) => SidecarFileState::Error,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => SidecarFileState::Absent,
        Err(_) => SidecarFileState::Error,
    }
}

/// O(1) existence check backed strictly by the three disjoint covering partial
/// indexes on `requests` (`requests_external_team_caller_thread`,
/// `requests_external_team_resumable`, `requests_external_team_finished_thread`).
pub(crate) const HAS_ANY_EXTERNAL_TEAM_HISTORY_SQL: &str = "
    SELECT
        EXISTS(SELECT 1 FROM requests WHERE json_extract(body,'$.caller.kind')='external_team')
        OR EXISTS(SELECT 1 FROM requests WHERE json_extract(body,'$.externalTeamCaller') IS NOT NULL AND COALESCE(json_extract(body,'$.outcome'),'') NOT IN ('replied','retired'))
        OR EXISTS(SELECT 1 FROM requests WHERE json_extract(body,'$.externalTeamCaller') IS NOT NULL AND COALESCE(json_extract(body,'$.outcome'),'') IN ('replied','retired'))
";

/// Registers `thread.cwd` in `harness::environment`'s shared-workspace registry
/// off the store lock after a thread binds or switches workspace so newly bound
/// shared checkouts (including descendant threads of shared threads or warps)
/// take effect immediately without filesystem/sidecar I/O or full-table scans
/// under `store.lock()`. When this daemon root has no team-sharing data at all
/// (no `team-sharing.sqlite`, no `sandboxed-checkouts.json`, and no external
/// request history), returns without registering regardless of lineage depth.
/// Fails conservatively by registering `thread.cwd` if sharing data exists (or
/// cannot be stat'd) and cannot be read.
pub(crate) fn refresh_sandboxed_workspaces_for_thread(
    root: &Path,
    store: &crate::store_lock::StoreLock,
    thread: &crate::model::Thread,
) {
    if thread.cwd.is_empty() {
        return;
    }
    let register = || {
        river_pilot_harness::environment::register_shared_workspace(std::path::PathBuf::from(
            crate::machine::expand_home(&thread.cwd),
        ));
    };
    // 0) Off `store.lock()`: check whether this daemon root has any
    //    team-sharing files on disk (`team-sharing.sqlite` or
    //    `sandboxed-checkouts.json`). Missing files (`NotFound`) are not read
    //    errors; stat errors and unreadable existing files fail conservatively.
    let db_state = sidecar_file_state(&db::db_path(root));
    let checkouts_state = sidecar_file_state(&root.join(SANDBOXED_CHECKOUTS_FILE));
    if db_state == SidecarFileState::Error || checkouts_state == SidecarFileState::Error {
        register();
        return;
    }
    let has_sidecar_files =
        db_state == SidecarFileState::Present || checkouts_state == SidecarFileState::Present;
    if checkouts_state == SidecarFileState::Present && read_sandboxed_checkouts(root).is_err() {
        register();
        return;
    }
    // 1) Briefly acquire `store.lock()` only for covering partial-index probes,
    //    indexed primary-key ancestor lookups, and a lineage-scoped `requests`
    //    check (no filesystem I/O, no sidecar open, no full-table scan).
    let (lineage, lineage_warps, lineage_complete, has_external_history) = {
        let store = store.lock();
        let conn = &store.conn;
        if !has_sidecar_files {
            match conn.query_row(HAS_ANY_EXTERNAL_TEAM_HISTORY_SQL, [], |r| {
                r.get::<_, bool>(0)
            }) {
                Ok(false) => return,
                Ok(true) => {}
                Err(_) => {
                    drop(store);
                    register();
                    return;
                }
            }
        }
        let mut lineage = BTreeSet::from([thread.id.clone()]);
        let mut lineage_warps: BTreeSet<String> = thread.warp.iter().cloned().collect();
        let mut cur_parent = thread.parent.clone();
        let mut complete = true;
        for _ in 0..32 {
            let Some(pid) = cur_parent.take() else {
                break;
            };
            if !lineage.insert(pid.clone()) {
                break;
            }
            cur_parent = match conn.query_row(
                "SELECT json_extract(body,'$.parent'), json_extract(body,'$.warp') FROM threads WHERE id=?1",
                [&pid],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
            ) {
                Ok((parent, warp)) => {
                    if let Some(w) = warp {
                        lineage_warps.insert(w);
                    }
                    parent
                }
                Err(rusqlite::Error::QueryReturnedNoRows) => None,
                Err(_) => {
                    complete = false;
                    break;
                }
            };
        }
        if cur_parent.is_some() {
            complete = false;
        }
        let has_ext = if !complete {
            true
        } else {
            let mut found = false;
            for tid in &lineage {
                let exists: rusqlite::Result<bool> = conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM requests
                        WHERE thread_id = ?1
                          AND (
                              json_extract(body,'$.caller.kind') = 'external_team'
                              OR json_extract(body,'$.externalTeamCaller') IS NOT NULL
                          )
                    )",
                    [tid],
                    |r| r.get(0),
                );
                match exists {
                    Ok(true) => {
                        found = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => {
                        found = true;
                        break;
                    }
                }
            }
            found
        };
        (lineage, lineage_warps, complete, has_ext)
    };
    // 2) Off `store.lock()`: read `team-sharing.sqlite` and register cwd if
    //    covered (or on any read error).
    if !lineage_complete || has_external_history {
        register();
        return;
    }
    let (shares, revoked) = match read_sidecar_shares(root) {
        Ok(data) => data,
        Err(_) => {
            register();
            return;
        }
    };
    let covered_by_share = shares.iter().any(|share| {
        (share.target_kind == ShareTargetKind::Thread && lineage.contains(&share.target_id))
            || (share.target_kind == ShareTargetKind::Warp
                && lineage_warps.contains(&share.target_id))
    }) || revoked.iter().any(|(kind, target_id)| {
        (*kind == ShareTargetKind::Thread && lineage.contains(target_id))
            || (*kind == ShareTargetKind::Warp && lineage_warps.contains(target_id))
    });
    if covered_by_share {
        register();
    }
}

/// Seeds `harness::environment`'s shared-workspace registry synchronously
/// during daemon startup (`State::new`).
pub(crate) fn seed_sandboxed_workspaces_from_conn(root: &Path, conn: &rusqlite::Connection) {
    let check = load_sandboxed_git_check_from_conn(root, conn);
    if matches!(check, SandboxedGitCheck::Always) {
        register_all_known_workspaces_conservatively(conn);
    }
}

/// Seeds `harness::environment`'s shared-workspace registry for standalone CLI
/// entry points such as `onboard doctor` that spawn `gh` without `State::new`.
pub fn seed_sandboxed_workspaces_from_root(root: &Path) -> Result<()> {
    let db_path = root.join("threads.sqlite");
    let conn = if db_path.is_file() {
        Some(crate::store::connect(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            None,
        )?)
    } else {
        None
    };
    seed_sandboxed_workspaces_from_root_with_conn(root, conn.as_deref()).map(drop)
}

/// Variant of [`seed_sandboxed_workspaces_from_root`] that reuses an already
/// opened read-only `threads.sqlite` connection (preserving its busy timeout)
/// and returns the loaded [`SandboxedGitCheck`].
pub(crate) fn seed_sandboxed_workspaces_from_root_with_conn(
    root: &Path,
    conn: Option<&rusqlite::Connection>,
) -> Result<SandboxedGitCheck> {
    let canon_root = canonical_root(root);
    let generation = barrier_generation(&canon_root);
    let persisted = register_persisted_workspaces(root)?;
    let Some(conn) = conn else {
        let targets = if persisted.is_empty() {
            Vec::new()
        } else {
            vec![SandboxedGitTarget {
                thread_id: String::new(),
                cwds: persisted.clone(),
                repositories: persisted,
            }]
        };
        return Ok(SandboxedGitCheck::Scoped {
            root: canon_root,
            generation,
            targets,
        });
    };
    let (shares, revoked) = match read_sidecar_shares(root) {
        Ok(data) => data,
        Err(err) => {
            river_pilot_harness::environment::set_shared_workspaces_fail_closed(true);
            return Err(err);
        }
    };
    let (check, to_register) = collect_sandboxed_git_check_conn(
        &canon_root,
        generation,
        conn,
        &shares,
        &revoked,
        &persisted,
    );
    register_workspace_paths(to_register);
    if matches!(check, SandboxedGitCheck::Always) {
        river_pilot_harness::environment::set_shared_workspaces_fail_closed(true);
        bail!(
            "could not verify team-sharing sandbox state for {}",
            root.display()
        );
    }
    Ok(check)
}

#[derive(Debug, Clone)]
pub(crate) struct SandboxedGitTarget {
    thread_id: String,
    cwds: Vec<String>,
    repositories: Vec<String>,
}

/// SQL query backed strictly by disjoint covering partial indexes
/// (`requests_external_team_caller_thread`, `requests_external_team_resumable`,
/// and `requests_external_team_finished_thread` — zero full-table scan of
/// `requests` when no external turns exist).
pub(crate) const EXTERNAL_TEAM_HISTORY_THREADS_SQL: &str = "
    SELECT thread_id FROM requests WHERE json_extract(body,'$.caller.kind')='external_team'
    UNION
    SELECT thread_id FROM requests WHERE json_extract(body,'$.externalTeamCaller') IS NOT NULL AND COALESCE(json_extract(body,'$.outcome'),'') NOT IN ('replied','retired')
    UNION
    SELECT thread_id FROM requests WHERE json_extract(body,'$.externalTeamCaller') IS NOT NULL AND COALESCE(json_extract(body,'$.outcome'),'') IN ('replied','retired')
";

type RevokedTarget = (ShareTargetKind, String);

type SidecarSnapshot = (
    std::path::PathBuf,
    u64,
    Vec<TeamShare>,
    Vec<RevokedTarget>,
    Vec<String>,
);

/// Loads [`SandboxedGitCheck`] without performing filesystem canonicalization
/// or opening `team-sharing.sqlite` while holding `store.lock()`.
pub(crate) async fn load_sandboxed_git_check(
    root: &Path,
    store: &crate::store_lock::StoreLock,
) -> SandboxedGitCheck {
    let root_owned = root.to_path_buf();
    let sidecar = tokio::task::spawn_blocking(move || -> Result<SidecarSnapshot> {
        let canon_root = canonical_root(&root_owned);
        let generation = barrier_generation(&canon_root);
        let persisted = register_persisted_workspaces(&root_owned)?;
        let (shares, revoked) = read_sidecar_shares(&root_owned)?;
        Ok((canon_root, generation, shares, revoked, persisted))
    })
    .await;
    let (canon_root, generation, shares, revoked, persisted) = match sidecar {
        Ok(Ok(data)) => data,
        Ok(Err(err)) => {
            tracing::warn!(error = %format!("{err:#}"), "reading team-sharing sidecar failed; failing closed to sandboxed git inspection");
            return SandboxedGitCheck::Always;
        }
        Err(err) => {
            tracing::warn!(error = %err, "team-sharing sidecar task panicked; failing closed to sandboxed git inspection");
            return SandboxedGitCheck::Always;
        }
    };
    let (check, to_register) = {
        let store = store.lock();
        collect_sandboxed_git_check_with(
            &canon_root,
            generation,
            &store.conn,
            &shares,
            &revoked,
            &persisted,
            || store.threads().ok(),
        )
    };
    // Register canonicalized shared workspaces AFTER dropping `store.lock()`
    // so `canonicalize_clean` filesystem calls never run under the store lock.
    if !to_register.is_empty() {
        let _ = tokio::task::spawn_blocking(move || register_workspace_paths(to_register)).await;
    }
    check
}

fn collect_sandboxed_git_check_conn(
    canon_root: &Path,
    generation: u64,
    conn: &rusqlite::Connection,
    shares: &[TeamShare],
    revoked: &[RevokedTarget],
    persisted_checkouts: &[String],
) -> (SandboxedGitCheck, Vec<String>) {
    collect_sandboxed_git_check_with(
        canon_root,
        generation,
        conn,
        shares,
        revoked,
        persisted_checkouts,
        || {
            let mut stmt = conn.prepare("SELECT body FROM threads").ok()?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0)).ok()?;
            let mut out = Vec::new();
            for row in rows {
                let body = row.ok()?;
                out.push(serde_json::from_str::<crate::model::Thread>(&body).ok()?);
            }
            Some(out)
        },
    )
}

fn collect_sandboxed_git_check_with(
    canon_root: &Path,
    generation: u64,
    conn: &rusqlite::Connection,
    shares: &[TeamShare],
    revoked: &[RevokedTarget],
    persisted_checkouts: &[String],
    load_threads: impl FnOnce() -> Option<Vec<crate::model::Thread>>,
) -> (SandboxedGitCheck, Vec<String>) {
    let mut targets = Vec::new();
    if !persisted_checkouts.is_empty() {
        targets.push(SandboxedGitTarget {
            thread_id: String::new(),
            cwds: persisted_checkouts.to_vec(),
            repositories: persisted_checkouts.to_vec(),
        });
    }
    let ext_threads: BTreeSet<String> = match conn.prepare(EXTERNAL_TEAM_HISTORY_THREADS_SQL) {
        Ok(mut stmt) => match stmt.query_map([], |row| row.get::<_, String>(0)) {
            Ok(rows) => match rows.collect::<rusqlite::Result<BTreeSet<_>>>() {
                Ok(set) => set,
                Err(_) => return (SandboxedGitCheck::Always, Vec::new()),
            },
            Err(_) => return (SandboxedGitCheck::Always, Vec::new()),
        },
        Err(_) => return (SandboxedGitCheck::Always, Vec::new()),
    };
    if ext_threads.is_empty() && shares.is_empty() && revoked.is_empty() {
        return (
            SandboxedGitCheck::Scoped {
                root: canon_root.to_path_buf(),
                generation,
                targets,
            },
            Vec::new(),
        );
    }
    let Some(all_threads) = load_threads() else {
        return (SandboxedGitCheck::Always, Vec::new());
    };
    let parents: std::collections::HashMap<&str, Option<&str>> = all_threads
        .iter()
        .map(|t| (t.id.as_str(), t.parent.as_deref()))
        .collect();
    let warps: std::collections::HashMap<&str, Option<&str>> = all_threads
        .iter()
        .map(|t| (t.id.as_str(), t.warp.as_deref()))
        .collect();
    let any_ancestor = |start_id: &str, pred: &dyn Fn(&str) -> bool| {
        let mut cur = parents.get(start_id).copied().flatten();
        let mut seen = BTreeSet::from([start_id]);
        while let Some(parent_id) = cur {
            if pred(parent_id) {
                return true;
            }
            if !seen.insert(parent_id) {
                break;
            }
            cur = parents.get(parent_id).copied().flatten();
        }
        false
    };
    let in_warp_or_ancestor = |start_id: &str, warp_id: &str| {
        warps.get(start_id).copied().flatten() == Some(warp_id)
            || any_ancestor(start_id, &|tid| {
                warps.get(tid).copied().flatten() == Some(warp_id)
            })
    };
    let ext_history = ext_threads.clone();
    let mut covered_ids: BTreeSet<String> = ext_threads;
    let mut to_register = Vec::new();
    for candidate in &all_threads {
        let covered = covered_ids.contains(&candidate.id)
            || any_ancestor(&candidate.id, &|pid| ext_history.contains(pid))
            || shares.iter().any(|share| match share.target_kind {
                ShareTargetKind::Thread => {
                    candidate.id == share.target_id
                        || any_ancestor(&candidate.id, &|pid| pid == share.target_id)
                }
                ShareTargetKind::Warp => in_warp_or_ancestor(&candidate.id, &share.target_id),
            })
            || revoked.iter().any(|(kind, tid)| match kind {
                ShareTargetKind::Thread => {
                    candidate.id == *tid || any_ancestor(&candidate.id, &|pid| pid == tid)
                }
                ShareTargetKind::Warp => in_warp_or_ancestor(&candidate.id, tid),
            });
        if covered {
            covered_ids.remove(&candidate.id);
            let (mut cwds, repositories) = all_thread_workspaces_conn(conn, &candidate.id);
            if !candidate.cwd.is_empty() && !cwds.contains(&candidate.cwd) {
                cwds.push(candidate.cwd.clone());
            }
            to_register.extend(cwds.iter().cloned());
            targets.push(SandboxedGitTarget {
                thread_id: candidate.id.clone(),
                cwds,
                repositories,
            });
        }
    }
    for remaining_tid in covered_ids {
        let (cwds, repositories) = all_thread_workspaces_conn(conn, &remaining_tid);
        if !cwds.is_empty() || !repositories.is_empty() {
            to_register.extend(cwds.iter().cloned());
            targets.push(SandboxedGitTarget {
                thread_id: remaining_tid,
                cwds,
                repositories,
            });
        }
    }
    (
        SandboxedGitCheck::Scoped {
            root: canon_root.to_path_buf(),
            generation,
            targets,
        },
        to_register,
    )
}

fn normalize_git_path(raw: &str) -> std::path::PathBuf {
    let expanded = crate::machine::expand_home(raw);
    let path =
        std::fs::canonicalize(&expanded).unwrap_or_else(|_| std::path::PathBuf::from(expanded));
    river_pilot_installer::ipc::strip_windows_verbatim(path)
}

impl SandboxedGitCheck {
    /// Returns `true` when this check cannot fast-path to unshared `Never` or
    /// fresh empty `Scoped` (so initial `rev-parse` probes also pass
    /// `SANDBOXED_GIT_ENVS`).
    pub(crate) fn may_require_sandbox(&self) -> bool {
        match self {
            #[cfg(test)]
            Self::Never => false,
            Self::Always => true,
            Self::Scoped {
                root,
                generation,
                targets,
            } => {
                let (changed, draining) = barrier_changed_or_draining(root, *generation, None);
                !targets.is_empty() || changed || draining
            }
        }
    }

    /// Acquires an unsandboxed guard for async callers iff none of `cwds`
    /// matches this sandbox policy and the barrier is not draining/stale.
    pub(crate) async fn enter_unsandboxed_async(
        &self,
        thread_id: Option<&str>,
        cwds: &[&str],
        live_repo: Option<&str>,
    ) -> Option<UnsandboxedGitGuard> {
        if matches!(self, Self::Always) {
            return None;
        }
        let policy = self.clone();
        let tid = thread_id.map(str::to_owned);
        let cwds_owned: Vec<String> = cwds.iter().map(|s| (*s).to_owned()).collect();
        let repo = live_repo.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            let refs: Vec<&str> = cwds_owned.iter().map(String::as_str).collect();
            policy.enter_unsandboxed_with(tid.as_deref(), &refs, repo.as_deref())
        })
        .await
        .ok()
        .flatten()
    }

    /// Synchronous twin of [`Self::enter_unsandboxed_async`].
    pub(crate) fn enter_unsandboxed(&self, cwds: &[&str]) -> Option<UnsandboxedGitGuard> {
        self.enter_unsandboxed_with(None, cwds, None)
    }

    fn enter_unsandboxed_with(
        &self,
        thread_id: Option<&str>,
        cwds: &[&str],
        live_repo: Option<&str>,
    ) -> Option<UnsandboxedGitGuard> {
        if cwds
            .iter()
            .any(|cwd| self.matches(thread_id, cwd, live_repo))
        {
            return None;
        }
        self.try_enter_unsandboxed_scoped(scope_paths_for(cwds, live_repo, false))
    }

    #[cfg(test)]
    pub(crate) fn try_enter_unsandboxed(&self) -> Option<UnsandboxedGitGuard> {
        self.try_enter_unsandboxed_scoped(Vec::new())
    }

    fn try_enter_unsandboxed_scoped(
        &self,
        paths: Vec<std::path::PathBuf>,
    ) -> Option<UnsandboxedGitGuard> {
        let (key, expected_gen) = match self {
            Self::Always => return None,
            #[cfg(test)]
            Self::Never => (None, None),
            Self::Scoped {
                root, generation, ..
            } => (Some(root.clone()), Some(*generation)),
        };
        let mut state = UNSANDBOXED_GIT_BARRIER.0.lock();
        if let (Some(canon), Some(snap_gen)) = (&key, expected_gen)
            && (state.generations.get(canon).copied().unwrap_or(0) != snap_gen
                || state
                    .draining
                    .iter()
                    .any(|(_, r, p)| r == canon && paths_overlap(p, &paths)))
        {
            return None;
        }
        let id = state.next_id;
        state.next_id = id.wrapping_add(1);
        state.in_flight.push((id, key, paths));
        Some(UnsandboxedGitGuard { id })
    }

    /// Runs [`Self::matches`] off async worker threads (via `spawn_blocking`)
    /// when filesystem canonicalization is needed.
    pub(crate) async fn matches_async(
        &self,
        thread_id: Option<&str>,
        cwd: &str,
        live_repo: Option<&str>,
    ) -> bool {
        match self {
            #[cfg(test)]
            Self::Never => false,
            Self::Always => true,
            Self::Scoped {
                root,
                generation,
                targets,
            } => {
                let (gen_changed, has_draining) =
                    barrier_changed_or_draining(root, *generation, None);
                if gen_changed {
                    return true;
                }
                if !has_draining && targets.is_empty() {
                    return false;
                }
                let (policy, tid, cwd, repo) = (
                    self.clone(),
                    thread_id.map(str::to_owned),
                    cwd.to_owned(),
                    live_repo.map(str::to_owned),
                );
                tokio::task::spawn_blocking(move || {
                    policy.matches(tid.as_deref(), &cwd, repo.as_deref())
                })
                .await
                .unwrap_or(true)
            }
        }
    }

    /// Evaluates outside the store lock whether inspecting `cwd` (and optional
    /// live `git_common_dir` / `thread_id`) must disable repository Git helpers.
    pub(crate) fn matches(
        &self,
        thread_id: Option<&str>,
        cwd: &str,
        live_repo: Option<&str>,
    ) -> bool {
        let targets = match self {
            #[cfg(test)]
            Self::Never => return false,
            Self::Always => return true,
            Self::Scoped {
                root,
                generation,
                targets,
            } => {
                let (gen_changed, has_draining) =
                    barrier_changed_or_draining(root, *generation, None);
                if gen_changed
                    || (has_draining
                        && barrier_changed_or_draining(
                            root,
                            *generation,
                            Some(&scope_paths_for(&[cwd], live_repo, false)),
                        )
                        .1)
                {
                    return true;
                }
                if targets.is_empty() {
                    return false;
                }
                targets
            }
        };
        let target_cwd = normalize_git_path(cwd);
        let target_repo = live_repo
            .filter(|r| !r.is_empty())
            .map(normalize_git_path)
            .or_else(|| {
                git_common_dir_on_disk(&target_cwd)
                    .map(river_pilot_installer::ipc::strip_windows_verbatim)
            });
        for item in targets {
            if !item.thread_id.is_empty() && thread_id.is_some_and(|tid| item.thread_id == tid) {
                return true;
            }
            for raw_cwd in &item.cwds {
                let cand_cwd = normalize_git_path(raw_cwd);
                if cand_cwd == target_cwd
                    || cand_cwd.starts_with(&target_cwd)
                    || target_cwd.starts_with(&cand_cwd)
                {
                    return true;
                }
                if let Some(ref repo) = target_repo
                    && git_common_dir_on_disk(&cand_cwd)
                        .map(river_pilot_installer::ipc::strip_windows_verbatim)
                        .as_ref()
                        == Some(repo)
                {
                    return true;
                }
            }
            if let Some(ref repo) = target_repo
                && item
                    .repositories
                    .iter()
                    .any(|cand_repo| normalize_git_path(cand_repo) == *repo)
            {
                return true;
            }
        }
        false
    }
}

/// Resolves a checkout's Git common directory directly from `.git` on disk by
/// walking `cwd` and its ancestor directories (handling regular `.git/`
/// directories, linked worktree `.git` files, and subdirectories such as
/// `/repo/src`) when no `workspaces.repository` value is stored yet.
fn git_common_dir_on_disk(cwd: &Path) -> Option<std::path::PathBuf> {
    for dir in cwd.ancestors() {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return std::fs::canonicalize(&dot_git).ok();
        }
        let Ok(text) = std::fs::read_to_string(&dot_git) else {
            continue;
        };
        let Some(rel) = text.lines().next().and_then(|l| l.strip_prefix("gitdir:")) else {
            continue;
        };
        let rel = rel.trim();
        let git_dir = if Path::new(rel).is_absolute() {
            std::path::PathBuf::from(rel)
        } else {
            dir.join(rel)
        };
        let common_file = git_dir.join("commondir");
        let resolved = if let Ok(common_rel) = std::fs::read_to_string(&common_file) {
            let common_rel = common_rel.trim();
            if Path::new(common_rel).is_absolute() {
                std::path::PathBuf::from(common_rel)
            } else {
                git_dir.join(common_rel)
            }
        } else {
            git_dir
        };
        if let Ok(canon) = std::fs::canonicalize(&resolved) {
            return Some(canon);
        }
    }
    None
}

fn all_thread_workspaces_conn(
    conn: &rusqlite::Connection,
    thread_id: &str,
) -> (Vec<String>, Vec<String>) {
    let mut cwds = BTreeSet::new();
    let mut repos = BTreeSet::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT json_extract(body,'$.cwd'), json_extract(body,'$.repository')
         FROM workspaces WHERE thread_id=?1",
    ) && let Ok(rows) = stmt.query_map([thread_id], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
        ))
    }) {
        for (cwd, repo) in rows.flatten() {
            if let Some(cwd) = cwd.filter(|c| !c.is_empty()) {
                cwds.insert(cwd);
            }
            if let Some(repo) = repo.filter(|r| !r.is_empty()) {
                repos.insert(repo);
            }
        }
    }
    (cwds.into_iter().collect(), repos.into_iter().collect())
}

/// Derives a deterministic RFC 4122 UUID scoped strictly to
/// `(peer_id, share_id, thread_id, external_request_id)` so retries from the
/// same authenticated caller deduplicate idempotently without colliding across
/// callers, shares, or target threads.
fn external_turn_request_uuid(
    peer_id: &str,
    share_id: &str,
    thread_id: &str,
    external_request_id: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in [
        "river-pilot-ext-turn-v1",
        peer_id,
        share_id,
        thread_id,
        external_request_id,
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// Maximum raw UTF-8 byte length accepted for a single external teammate
/// request or message in [`enqueue_external_turn`] (well below the 256 KiB
/// wire frame cap so one peer cannot bloat persisted thread queues).
pub const EXTERNAL_TURN_TEXT_MAX_BYTES: usize = 64 * 1024;

/// Authorized, queued ingress for an external teammate's `warp(op="send", kind="request")`
/// or `kind="message"`.
///
/// Always checks [`evaluate_share_access`] in `Write` mode inside `store.lock()`,
/// frames the body with [`frame_external_context`], deduplicates retries by
/// `(caller.peer_id, share_id, thread_id, external_request_id)` (returning the
/// existing ID for identical retries and rejecting conflicting payloads),
/// queues strictly with `Delivery::Queue` (never `Delivery::Steer`), and
/// advances the queue at turn boundaries.
pub fn enqueue_external_turn(
    core: &Core,
    input: ExternalTurnInput<'_>,
) -> Result<AuthOutcome<String>> {
    if !matches!(
        input.kind,
        ExternalContextKind::Request | ExternalContextKind::Message
    ) {
        bail!("External turn kind must be request or message");
    }
    if input.external_request_id.trim().is_empty() {
        bail!("External team request ID must not be empty");
    }
    if input.text.trim().is_empty() {
        bail!("External team message must not be empty");
    }
    if input.text.len() > EXTERNAL_TURN_TEXT_MAX_BYTES {
        bail!(
            "External team message exceeds maximum size of {} bytes",
            EXTERNAL_TURN_TEXT_MAX_BYTES
        );
    }
    let epochs = core.state.agent.epochs(input.thread_id);
    let config = core.state.config.lock().team_sharing;
    if config.iroh_enabled == Some(false) {
        return Ok(Err(AuthDenyReason::SharingOff));
    }
    let Some(db) = TeamSharingDb::open_if_exists_read_only(&core.state.root)? else {
        return Ok(Err(AuthDenyReason::ShareNotFound));
    };
    let request_uuid = external_turn_request_uuid(
        &input.caller.peer_id,
        input.share_id,
        input.thread_id,
        input.external_request_id,
    );
    let (queued_id, newly_enqueued) = {
        let mut store = core.state.store.lock();
        if let Err(reason) = evaluate_share_access(
            &store,
            &db,
            &config,
            ShareAccessRequest {
                caller: input.caller,
                share_id: input.share_id,
                target_thread_id: input.thread_id,
                mode: ExternalAccessMode::Write,
                min_share_set_version: input.min_share_set_version,
            },
        )? {
            return Ok(Err(reason));
        }
        let framed = frame_external_context(
            input.kind,
            &input.caller.peer_id,
            input.share_id,
            input.text,
        );
        if let Some(existing) = store.queued_or_delivered(input.thread_id, &request_uuid)? {
            if existing.prompt == framed {
                (existing.id, false)
            } else {
                bail!(
                    "Conflicting payload for external request `{}`",
                    input.external_request_id
                );
            }
        } else if store
            .external_team_caller_for_request(input.thread_id, &request_uuid)?
            .is_some()
        {
            bail!(
                "External request `{}` was already settled and cannot be reused",
                input.external_request_id
            );
        } else {
            // Carry external request_id on Caller only for `Request` turns; `Message` turns
            // never expect a DeliverResult reply (dedup still uses `request_uuid` above).
            let reply_req_id = if input.kind == ExternalContextKind::Request {
                input.external_request_id
            } else {
                ""
            };
            let (msg, _) = store.with_durable_commit(|store| {
                store.enqueue_request(
                    input.thread_id,
                    framed,
                    Vec::new(),
                    Vec::new(),
                    crate::delegation::Caller::external_team(
                        input.caller,
                        input.share_id,
                        reply_req_id,
                    ),
                    Some(request_uuid),
                )
            })?;
            (msg.id, true)
        }
    };
    if newly_enqueued {
        crate::queue::emit(core, input.thread_id)?;
        crate::queue::advance(
            core,
            input.thread_id,
            None,
            crate::queue::Delivery::Queue,
            epochs,
        );
    }
    Ok(Ok(queued_id))
}

pub(crate) fn blocking_move_state(root: &Path) -> Result<Vec<String>> {
    let mut out = match TeamSharingDb::open_if_exists(root)? {
        Some(db) => db.blocking_move_entries()?,
        None => Vec::new(),
    };
    if crate::local_history::hosted_history_delete_pending(root) {
        out.push("1 pending hosted local-history deletion".into());
    }
    Ok(out)
}

pub(crate) fn clear_blocking_move_state(root: &Path) -> Result<Vec<String>> {
    let _g = rpcs::lock_share_mutations();
    let cleared = match TeamSharingDb::open_if_exists(root)? {
        Some(mut db) => db.clear_move_entries()?,
        None => Vec::new(),
    };
    sync_active_shares_fence_at(root)?;
    Ok(cleared)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryPeer {
    pub peer_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryShare {
    pub share_id: String,
    pub owner_id: String,
    pub target_kind: ShareTargetKind,
    pub target_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience_kind: Option<AudienceKind>,
    pub host_ids: Vec<String>,
    pub permission: SharePermission,
    pub version: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct DirectoryHost {
    pub host_id: String,
    pub host_name: String,
    pub endpoint_id: String,
    pub relays: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub addrs: Vec<String>,
    pub applied_version: i64,
    pub last_seen_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedAttestation {
    pub caller: ExternalCallerIdentity,
    pub exp: i64,
}

#[derive(Clone, Debug)]
pub enum DirectoryShareMutation {
    Upsert {
        share: TeamShare,
        title: String,
        summary: String,
        expected_version: Option<i64>,
    },
    Pause {
        share_id: String,
        writes_paused: bool,
        expected_version: Option<i64>,
    },
    Revoke {
        share_id: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirectoryMutationAck {
    pub share_id: Option<String>,
    pub version: Option<i64>,
    pub revoked_version: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostClearOutcome {
    /// Exact local pending clear sequence confirmed by the server (`clear_seq`, or a bumped
    /// sequence after catching up to a higher server watermark).
    pub applied_seq: i64,
    /// Server's durable `last_clear_seq` watermark after applying this clear.
    pub server_clear_seq: i64,
    pub already_applied: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct DirectorySyncStatus {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sync_ms: Option<i64>,
    pub share_set_version: i64,
    pub applied_version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Pluggable directory provider for discovering teammates and shared targets.
pub trait TeamDirectory: Send + Sync + 'static {
    fn id(&self) -> &'static str;
    fn label(&self) -> &'static str {
        self.id()
    }
    fn is_available(&self, core: &Core) -> bool;
    /// Account subject enforced by this directory: `None` if unbound/OSS,
    /// `Some(sub)` when account-bound (`Some(None)` while signed out).
    fn owner_subject(&self, _core: &Core) -> Option<Option<String>> {
        None
    }
    fn list_peers<'a>(&'a self, core: &'a Core) -> BoxFuture<'a, Result<Vec<DirectoryPeer>>>;
    fn list_shares<'a>(&'a self, core: &'a Core) -> BoxFuture<'a, Result<Vec<DirectoryShare>>>;
    fn resolve_owner_hosts<'a>(
        &'a self,
        _: &'a Core,
        _: &'a str,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<DirectoryHost>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Implementations MUST cache minted attestation tokens until near expiry so
    /// repeated hosted P2P RPCs reuse pooled connections instead of rotating per call.
    fn mint_attestation<'a>(
        &'a self,
        _: &'a Core,
        _: EndpointId,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async { Ok(None) })
    }
    fn verify_attestation<'a>(
        &'a self,
        _: &'a Core,
        _: EndpointId,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<VerifiedAttestation>>> {
        Box::pin(async { Ok(None) })
    }
    fn sync_share_mutation<'a>(
        &'a self,
        _core: &'a Core,
        _op: DirectoryShareMutation,
    ) -> BoxFuture<'a, Result<Option<DirectoryMutationAck>>> {
        Box::pin(async { Ok(None) })
    }
    /// Atomically clears this host's remote presence and detaches/revokes its hosted shares on
    /// the coordinator (using `POST /hosts/me/clear` when supported, or per-share detach +
    /// `DELETE /hosts/me` on older coordinators). Returns `Ok(None)` when the directory does not
    /// manage hosted host clears.
    fn clear_host<'a>(
        &'a self,
        _core: &'a Core,
        _host_id: &'a str,
        _clear_seq: i64,
    ) -> BoxFuture<'a, Result<Option<HostClearOutcome>>> {
        Box::pin(async { Ok(None) })
    }
    fn sync_now<'a>(&'a self, core: &'a Core) -> BoxFuture<'a, Result<DirectorySyncStatus>> {
        let s = self.status(core);
        Box::pin(async move { Ok(s) })
    }
    fn status(&self, core: &Core) -> DirectorySyncStatus {
        let enabled = core
            .state
            .config
            .lock()
            .team_sharing
            .hosted_directory_enabled;
        DirectorySyncStatus {
            id: self.id().to_owned(),
            label: self.label().to_owned(),
            enabled,
            available: self.is_available(core),
            ..Default::default()
        }
    }
}

pub fn directories() -> Vec<Arc<dyn TeamDirectory>> {
    crate::modules::team_directories()
}

pub(crate) fn encode_route_hosts(host_ids: &[String]) -> String {
    let c: Vec<&str> = host_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    match c.as_slice() {
        [] => String::new(),
        [only] => (*only).to_owned(),
        many => serde_json::to_string(many).unwrap_or_else(|_| many[0].to_owned()),
    }
}

pub(crate) fn decode_route_hosts(raw: &str) -> Vec<String> {
    let s = raw.trim();
    if s.starts_with('[')
        && let Ok(v) = serde_json::from_str::<Vec<String>>(s)
    {
        return v
            .into_iter()
            .map(|h| h.trim().to_owned())
            .filter(|h| !h.is_empty())
            .collect();
    }
    (!s.is_empty()).then(|| s.to_owned()).into_iter().collect()
}

/// Public HTTPS relay URLs currently reported by the unified Iroh endpoint (empty if not Ready).
pub fn current_team_relays() -> Vec<String> {
    crate::phone_endpoint::team_endpoint_info()
        .map(|(_, relays, _)| relays)
        .unwrap_or_default()
}

/// Signs the canonical team directory coordinator endpoint ownership proof
/// using this daemon's Iroh Ed25519 key (`iroh.key`), returning `(endpoint_id_hex, signature_hex)`.
pub fn sign_endpoint_proof(
    root: &Path,
    host: &str,
    owner_subject: &str,
    session_id: &str,
    proof_ts_ms: i64,
) -> Result<(String, String)> {
    anyhow::ensure!(
        ![owner_subject, session_id, host]
            .iter()
            .any(|s| s.is_empty() || s.contains('\n')),
        "Endpoint proof fields must be non-empty single lines"
    );
    let key = crate::iroh_key::load_or_create(root, host)?;
    let secret = river_pilot_net::SecretKey::from_bytes(key.bytes());
    let ep = secret.public().to_string();
    let msg = format!(
        "river-pilot-team-host-v1\n{owner_subject}\n{session_id}\n{host}\n{ep}\n{proof_ts_ms}"
    );
    Ok((ep, hex::encode(secret.sign(msg.as_bytes()).to_bytes())))
}

/// Typed error returned by [`verify_team_attest_jwt`] when an otherwise valid,
/// signature-verified EdDSA team attestation JWT failed only its `exp` check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamAttestationExpired;

impl std::fmt::Display for TeamAttestationExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Team attestation expired")
    }
}

impl std::error::Error for TeamAttestationExpired {}

/// Verifies a team directory coordinator attestation EdDSA JWT (`typ = river-pilot-team-attest+jwt`,
/// `aud = river-pilot-team-v1`) against a cached JWKS document, binding `claims.endpoint_id`
/// strictly to the QUIC-authenticated `expected_endpoint_id`.
pub fn verify_team_attest_jwt(
    token: &str,
    jwks: &serde_json::Value,
    allowed_issuers: &[&str],
    expected_endpoint_id: &str,
    owner_company_domain: Option<&str>,
    now_s: i64,
) -> Result<VerifiedAttestation> {
    use base64::Engine as _;
    use jsonwebtoken::{Algorithm, DecodingKey, Validation};
    #[derive(Deserialize)]
    struct Claims {
        email: String,
        company_domain: String,
        endpoint_id: String,
        exp: i64,
        #[serde(default)]
        nbf: Option<i64>,
    }
    anyhow::ensure!(!allowed_issuers.is_empty(), "Missing allowed issuers");
    let hdr = jsonwebtoken::decode_header(token)?;
    anyhow::ensure!(
        hdr.alg == Algorithm::EdDSA && hdr.typ.as_deref() == Some("river-pilot-team-attest+jwt"),
        "Invalid team attestation header"
    );
    let kid = hdr
        .kid
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Missing kid"))?;
    let x = jwks["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|k| {
            k["kid"].as_str() == Some(kid)
                && k["kty"].as_str() == Some("OKP")
                && k["crv"].as_str() == Some("Ed25519")
        })
        .and_then(|k| k["x"].as_str())
        .ok_or_else(|| anyhow::anyhow!("Unknown attestation kid"))?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(x)?;
    anyhow::ensure!(raw.len() == 32, "Invalid Ed25519 JWK");
    let mut v = Validation::new(Algorithm::EdDSA);
    v.set_issuer(allowed_issuers);
    v.set_audience(&["river-pilot-team-v1"]);
    v.set_required_spec_claims(&["iss", "aud", "sub", "exp"]);
    (v.validate_exp, v.leeway) = (false, 0);
    let c = jsonwebtoken::decode::<Claims>(token, &DecodingKey::from_ed_der(&raw), &v)?.claims;
    anyhow::ensure!(
        c.exp.saturating_sub(now_s) <= 3660,
        "Team attestation lifetime too long"
    );
    anyhow::ensure!(
        c.nbf.is_none_or(|n| n <= now_s + 60),
        "Team attestation not yet valid"
    );
    anyhow::ensure!(
        c.endpoint_id == expected_endpoint_id,
        "Attestation endpoint mismatch"
    );
    let (email, domain) = (
        c.email.trim().to_ascii_lowercase(),
        c.company_domain.trim().to_ascii_lowercase(),
    );
    anyhow::ensure!(
        !email.is_empty() && !domain.is_empty(),
        "Attestation missing identity claims"
    );
    if c.exp <= now_s {
        return Err(anyhow::Error::new(TeamAttestationExpired));
    }
    Ok(VerifiedAttestation {
        caller: ExternalCallerIdentity::hosted_staff(
            expected_endpoint_id.to_owned(),
            email,
            domain,
            owner_company_domain,
        ),
        exp: c.exp,
    })
}

/// Applies a Coordinator `/shares/mine` snapshot durably to `team-sharing.sqlite`,
/// raising the rollback fence BEFORE inserting new shares, lowering it ONLY after
/// durable removal, enforcing this host's membership in `host_ids`, and canceling
/// queued/running external turns for both revoked AND narrowed shares.
pub async fn apply_directory_reconciliation(
    core: &Core,
    remote_version: i64,
    shares: &[DirectorySnapshotShare],
    revocations: &[DirectorySnapshotRevocation],
) -> Result<AppliedDirectorySnapshot> {
    apply_directory_reconciliation_for_owner(core, None, remote_version, shares, revocations).await
}

pub async fn apply_directory_reconciliation_for_owner(
    core: &Core,
    owner: Option<&str>,
    remote_version: i64,
    shares: &[DirectorySnapshotShare],
    revocations: &[DirectorySnapshotRevocation],
) -> Result<AppliedDirectorySnapshot> {
    let (res, rev_turns) = {
        let (_g, mut st) = (rpcs::lock_share_mutations(), core.state.store.lock());
        let mut db = TeamSharingDb::open(&core.state.root, &core.state.host)?;
        if let Some(o) = owner
            && let Some(msg) = db.directory_owner_block_reason(Some(o))?
        {
            anyhow::bail!("{msg}");
        }
        if shares
            .iter()
            .any(|s| s.host_ids.iter().any(|h| h.trim() == core.state.host))
        {
            set_fence_durable(&mut st, true)?;
        }
        let res = db
            .apply_directory_snapshot_for_owner(
                &core.state.host,
                owner,
                remote_version,
                shares,
                revocations,
            )
            .inspect_err(|_| {
                let _ =
                    set_fence_durable(&mut st, db.requires_active_share_fence().unwrap_or(true));
            })?;
        set_fence_durable(&mut st, db.requires_active_share_fence()?)?;
        let mut rev = RevokedExternalTurns::default();
        for sid in &res.revoked_share_ids {
            rev.extend(rpcs::cancel_reqs(&mut st, sid, None)?);
            let _ = st.cancel_external_team_requests_for_share(sid)?;
        }
        for sid in &res.updated_share_ids {
            let cur = db.get_share(sid)?;
            rev.extend(rpcs::cancel_reqs(&mut st, sid, cur.as_ref())?);
        }
        (res, rev)
    };
    if !rev_turns.is_empty() {
        finish_revoked_external_turns(core, &rev_turns).await;
    }
    if !res.revoked_pending_targets.is_empty() {
        let labels: Vec<(ShareTargetKind, String)> = {
            let st = core.state.reader.lock();
            res.revoked_pending_targets
                .iter()
                .map(|(tk, tid)| {
                    let name = if *tk == ShareTargetKind::Thread {
                        st.find_thread(tid).ok().flatten().map(|t| t.title)
                    } else {
                        st.warp(tid).ok().map(|w| w.name)
                    }
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| tid.clone());
                    (*tk, name)
                })
                .collect()
        };
        for (tk, label) in labels {
            crate::errors::needs_you(
                core,
                "Team share conflict with remote revocation",
                &format!(
                    "Your pending share for {} \"{label}\" was cleared because it conflicted with a revocation on the team directory. Share it again if teammates should still have access.",
                    tk.as_str()
                ),
            );
        }
    }
    if res.changed {
        let _ = core.emit(
            EVENT,
            serde_json::json!({"shareSetVersion": res.share_set_version}),
        );
        crate::phones::configure(core);
    }
    Ok(res)
}
