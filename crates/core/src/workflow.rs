#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{
    future::Future,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::{Duration, timeout};
use tracing::{debug, error, warn};
use uuid::Uuid;

use crate::{
    app::{Core, State},
    credentials::Operation,
    journal::JournalActor,
    machine::Machine,
    model::{Placement, Setup, SetupState, Workspace},
    records::required,
    session::Replay,
};

/// How many recent sessions first-run setup offers to import.
const RECENT_IMPORTS: usize = 30;

/// Keyed row lists in a `details` reply, for `reply_delta`.
const DETAILS_ROWS: &[(&str, &str)] = &[
    ("artifacts", "id"),
    ("delegatedPlans", "id"),
    ("milestones", "id"),
    ("prs", "id"),
    ("journal", "id"),
];

/// Keyed row lists in a `plans` or `pr_index` reply, for `reply_delta`.
pub(crate) const INDEX_ROWS: &[(&str, &str)] = &[
    ("plans", "id"),
    ("prs", "id"),
    ("threads", "id"),
    ("warps", "id"),
];

/// Every workflow operation's `Replay`, one entry for each operation
/// `execute` answers by name, behind the same `cfg` as its arm. It is also
/// the list of operations there are: `session::handle_in` refuses any name
/// `replay` does not know as unknown before anything dispatches it, and
/// `every_declared_method_is_answered` fails while an entry names an
/// operation nothing answers.
pub(crate) const REPLAY: &[(&str, Replay)] = &[
    #[cfg(river_pilot_chatgpt_sign_in)]
    ("chatgpt", Replay::Unsafe),
    ("restore", Replay::Unsafe),
    ("details", Replay::Safe),
    ("sleep_thread", Replay::Unsafe),
    ("thread_instructions", Replay::Unsafe),
    ("set_thread_instructions", Replay::Unsafe),
    ("scratchpad", Replay::Unsafe),
    ("wake_thread", Replay::Unsafe),
    ("persist", Replay::Unsafe),
    ("delegate", Replay::Unsafe),
    ("warp", Replay::Unsafe),
    ("watch", Replay::Unsafe),
    (crate::tools::STATE, Replay::Unsafe),
    (crate::tools::DAILY, Replay::Unsafe),
    (crate::tools::RECALL, Replay::Unsafe),
    (crate::tools::MEMORY_TREE, Replay::Unsafe),
    (crate::tools::MEMORY_READ, Replay::Unsafe),
    (crate::tools::FILE_MEMORY, Replay::Unsafe),
    (crate::tools::PROPOSE_MEMORY, Replay::Unsafe),
    (crate::tools::REVISE_MEMORY, Replay::Unsafe),
    (crate::tools::ACCEPT_MEMORY, Replay::Unsafe),
    (crate::tools::MEMORY_USAGE, Replay::Unsafe),
    (crate::tools::MEMORY_TRANSCRIPT, Replay::Unsafe),
    (crate::tools::DREAM_FINDINGS, Replay::Unsafe),
    (crate::tools::DREAM_REPORT, Replay::Unsafe),
    (crate::tools::REMEMBER, Replay::Unsafe),
    (crate::tools::FORGET, Replay::Unsafe),
    (crate::web_search::TOOL, Replay::Unsafe),
    (crate::tools::READ_PROVIDERS, Replay::Unsafe),
    // Boots, installs, taps and types on a device: never run twice.
    (crate::tools::SIMULATOR, Replay::Unsafe),
    (crate::tools::STYLE_WARP, Replay::Unsafe),
    (crate::tools::STYLE_THREAD, Replay::Unsafe),
    ("projects", Replay::Safe),
    ("project_root", Replay::Unsafe),
    ("worktrees", Replay::Unsafe),
    ("worktree_defaults", Replay::Unsafe),
    ("create_worktree", Replay::Unsafe),
    ("recreate_worktree", Replay::Unsafe),
    ("dismiss_setup", Replay::Unsafe),
    ("retry_setup", Replay::Unsafe),
    ("import_candidates", Replay::Unsafe),
    ("import", Replay::Unsafe),
    ("board", Replay::Unsafe),
    ("resolve_need", Replay::Unsafe),
    ("resolved_decisions", Replay::Safe),
    ("ask_question", Replay::Unsafe),
    ("answer_question", Replay::Safe),
    ("dismiss_question", Replay::Unsafe),
    ("commit", Replay::Unsafe),
    ("thread_diff", Replay::Safe),
    ("thread_prs", Replay::Safe),
    ("thread_answers", Replay::Safe),
    ("set_answer_acks", Replay::Unsafe),
    ("ui", Replay::Unsafe),
    ("create_plan", Replay::Unsafe),
    ("create_brief", Replay::Unsafe),
    ("update_brief", Replay::Unsafe),
    ("set_brief_state", Replay::Unsafe),
    ("set_brief_states", Replay::Unsafe),
    ("read_brief", Replay::Unsafe),
    ("export_artifact", Replay::Unsafe),
    ("plan", Replay::Unsafe),
    ("plans", Replay::Safe),
    ("pr_index", Replay::Safe),
    ("update_plan", Replay::Unsafe),
    ("update_note", Replay::Unsafe),
    ("trash_plan", Replay::Unsafe),
    ("restore_plan", Replay::Unsafe),
    ("build_plan", Replay::Unsafe),
    ("milestone", Replay::Unsafe),
    ("revisions", Replay::Unsafe),
    ("export", Replay::Unsafe),
    ("analytics", Replay::Safe),
    ("status_activity", Replay::Safe),
    ("activity", Replay::Safe),
    ("switch_workspace", Replay::Unsafe),
    ("workspace", Replay::Unsafe),
    ("bind", Replay::Unsafe),
    ("create", Replay::Unsafe),
    ("attach_pr", Replay::Unsafe),
    ("detach_pr", Replay::Unsafe),
    ("pr_preview", Replay::Safe),
    ("github_repositories", Replay::Safe),
    ("github_commits", Replay::Safe),
    ("pr_status", Replay::Unsafe),
    ("watch_pr", Replay::Unsafe),
    ("pr_check_log", Replay::Unsafe),
    ("merge_pr", Replay::Unsafe),
    ("discover_prs", Replay::Unsafe),
    ("refresh_prs", Replay::Unsafe),
    ("share_providers", Replay::Safe),
    ("share_list", Replay::Safe),
    ("share_preview", Replay::Safe),
    ("share_create", Replay::Unsafe),
    ("share_update", Replay::Unsafe),
    ("share_set_live_sync", Replay::Unsafe),
    ("share_revoke", Replay::Unsafe),
    ("share_refresh", Replay::Unsafe),
    ("share_forget_removed_provider", Replay::Unsafe),
    ("share_byo", Replay::Unsafe),
    (crate::tools::SHARE_ARTIFACT, Replay::Unsafe),
    (crate::tools::TEAM_SHARE, Replay::Unsafe),
];

/// Built-in workflow operation `operation`'s `Replay`; `None` for any name
/// outside [`REPLAY`].
pub(crate) fn builtin_replay(operation: &str) -> Option<Replay> {
    REPLAY
        .iter()
        .find(|(name, _)| *name == operation)
        .map(|(_, replay)| *replay)
}

/// Workflow operation `operation`'s `Replay`; `None` for a name that is no
/// operation. Extension workflow tools registered via [`crate::modules`] are
/// always [`Replay::Unsafe`].
pub(crate) fn replay(operation: &str) -> Option<Replay> {
    builtin_replay(operation)
        .or_else(|| crate::modules::has_workflow_tool(operation).then_some(Replay::Unsafe))
}

/// Refuses `operation` if no built-in table declares it (`REPLAY`,
/// `builtin_replay`), before anything runs it: `execute` and `execute_in_turn`
/// ask this first, so an operation answers only once declared, whoever calls it
/// (a link, the agent's own turn, a phone, the daemon itself), and
/// `session::handle_in` before it forwards one to another host.
pub(crate) fn declared(operation: &str) -> Result<()> {
    #[cfg(test)]
    let undeclared = undeclare::has(operation);
    #[cfg(not(test))]
    let undeclared = false;
    if builtin_replay(operation).is_some() && !undeclared {
        return Ok(());
    }
    Err(crate::session::refuse_undeclared(
        "workflow operation",
        operation,
        format!("Unknown River Pilot operation: {operation}"),
    ))
}

/// Takes declared operations out of their table for the test thread that
/// asks, as if their declarations were gone, to show what an undeclared one
/// gets on each path that dispatches it (`replay_tests`).
#[cfg(test)]
pub(crate) mod undeclare {
    use std::cell::RefCell;

    thread_local! {
        static NAMES: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    }

    /// Undeclares `names` on this thread until the guard drops.
    pub(crate) fn names(names: &[&'static str]) -> Guard {
        NAMES.with(|undeclared| undeclared.borrow_mut().extend_from_slice(names));
        Guard
    }

    pub(crate) fn has(operation: &str) -> bool {
        NAMES.with(|undeclared| undeclared.borrow().contains(&operation))
    }

    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            NAMES.with(|undeclared| undeclared.borrow_mut().clear());
        }
    }
}

/// Whether an agent's turn may run `operation`: the operations its tools route to.
pub(crate) fn agent_may(operation: &str) -> bool {
    AGENT_OPERATIONS.contains(&operation)
}

const AGENT_OPERATIONS: &[&str] = &[
    "ask_question",
    "answer_question",
    "board",
    "resolve_need",
    "set_thread_instructions",
    "scratchpad",
    "details",
    "activity",
    "ui",
    "pr_status",
    "watch_pr",
    "pr_check_log",
    "worktrees",
    "switch_workspace",
    "sleep_thread",
    "wake_thread",
    "persist",
    "chatgpt",
    "create_plan",
    "update_plan",
    "create_brief",
    "update_brief",
    "read_brief",
    "delegate",
    "warp",
    "watch",
    crate::tools::STATE,
    crate::tools::SIMULATOR,
    crate::tools::STYLE_WARP,
    crate::tools::STYLE_THREAD,
    crate::tools::DAILY,
    crate::tools::RECALL,
    crate::tools::REMEMBER,
    crate::tools::FORGET,
    crate::tools::MEMORY_TREE,
    crate::tools::MEMORY_READ,
    crate::tools::FILE_MEMORY,
    crate::tools::PROPOSE_MEMORY,
    crate::tools::REVISE_MEMORY,
    crate::tools::ACCEPT_MEMORY,
    crate::tools::MEMORY_USAGE,
    crate::tools::MEMORY_TRANSCRIPT,
    crate::tools::DREAM_FINDINGS,
    crate::tools::DREAM_REPORT,
    "milestone",
    "attach_pr",
    "detach_pr",
    "commit",
    "merge_pr",
    "create_worktree",
    crate::web_search::TOOL,
    crate::tools::READ_PROVIDERS,
    crate::tools::SHARE_ARTIFACT,
    crate::tools::TEAM_SHARE,
];

fn simulator_consent_lock(
    root: &std::path::Path,
    udid: &str,
) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};
    type Key = (PathBuf, String);
    static LOCKS: OnceLock<parking_lot::Mutex<HashMap<Key, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    LOCKS
        .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
        .lock()
        .entry((root.to_path_buf(), udid.to_owned()))
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn simulator_parent_or_author(thread: &crate::model::Thread) -> Option<String> {
    thread.parent.clone().or_else(|| match &thread.role {
        Some(crate::model::Role::Reviewer { author }) => Some(author.clone()),
        _ => None,
    })
}

fn simulator_live_ancestors(core: &Core, thread_id: &str) -> Vec<String> {
    let store = core.state.store.lock();
    let mut ancestors = Vec::new();
    let mut visited = std::collections::HashSet::new();
    visited.insert(thread_id.to_owned());
    let mut current = store
        .find_thread(thread_id)
        .ok()
        .flatten()
        .and_then(|thread| simulator_parent_or_author(&thread));
    while let Some(parent_id) = current {
        if !visited.insert(parent_id.clone()) {
            break;
        }
        match store.find_thread(&parent_id) {
            Ok(Some(parent)) => {
                let next = simulator_parent_or_author(&parent);
                if parent.placement != crate::model::Placement::Retired {
                    ancestors.push(parent_id);
                }
                current = next;
            }
            _ => break,
        }
    }
    ancestors
}

pub(crate) fn simulator_live_thread_fn(
    core: &Core,
) -> std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync> {
    let core = core.clone();
    std::sync::Arc::new(
        move |tid: &str| match core.state.store.lock().find_thread(tid) {
            Ok(Some(thread)) => thread.placement != crate::model::Placement::Retired,
            Ok(None) => false,
            Err(_) => true,
        },
    )
}

pub(crate) fn simulator_busy_thread_fn(
    core: &Core,
) -> std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync> {
    let core = core.clone();
    std::sync::Arc::new(move |tid: &str| {
        let store = core.state.store.lock();
        let Ok(all) = store.threads() else {
            return true;
        };
        let by_id: std::collections::HashMap<&str, &crate::model::Thread> =
            all.iter().map(|t| (t.id.as_str(), t)).collect();
        let Some(root) = by_id.get(tid) else {
            return false;
        };
        if root.placement == crate::model::Placement::Retired {
            return false;
        }
        if root.status.busy() || root.active_turn {
            return true;
        }
        // Treat `tid` as busy if any non-retired child or `role: "reviewer"` descendant (`parent`
        // or `Role::Reviewer { author }`) is actively running a turn.
        for candidate in &all {
            if candidate.id == tid
                || candidate.placement == crate::model::Placement::Retired
                || !(candidate.status.busy() || candidate.active_turn)
            {
                continue;
            }
            let mut visited = std::collections::HashSet::new();
            visited.insert(candidate.id.as_str());
            let mut next = simulator_parent_or_author(candidate);
            while let Some(ancestor_id) = next {
                if ancestor_id == tid {
                    return true;
                }
                let Some(ancestor) = by_id.get(ancestor_id.as_str()) else {
                    break;
                };
                if !visited.insert(ancestor.id.as_str()) {
                    break;
                }
                next = simulator_parent_or_author(ancestor);
            }
        }
        false
    })
}

pub(crate) async fn execute_simulator(
    core: &Core,
    id: &str,
    input: &Value,
    enforce_prompts: bool,
) -> Result<Value> {
    let consent_root = &core.state.root;
    if !crate::simulator::permissions::agent_tools_enabled(consent_root) {
        bail!(
            "Agent simulator access is disabled in River Pilot. Turn it back on in the Simulator pane."
        );
    }
    let mut operation: crate::simulator::tool::Operation =
        serde_json::from_value(input.clone()).context("Invalid simulator action")?;
    // Validate and canonicalize concrete device IDs before consent, locking, or execution
    // so `simctl` selectors like `"booted"` or `"all"` cannot bypass per-device consent.
    let target_udid = operation.normalize_udid()?;
    let is_boot = matches!(operation, crate::simulator::tool::Operation::Boot { .. });
    let is_launch = matches!(operation, crate::simulator::tool::Operation::Launch { .. });
    let is_shutdown = matches!(
        operation,
        crate::simulator::tool::Operation::Shutdown { .. }
    );
    let ancestors = simulator_live_ancestors(core, id);
    let is_live_thread = simulator_live_thread_fn(core);
    let is_busy_thread = simulator_busy_thread_fn(core);

    // Preflight thread-isolation ownership before popping any user approval cards so a thread
    // targeting another actively-running thread's isolated simulator fails fast without prompting,
    // while allowing auto-takeover when the previous owning thread is completely idle.
    if let Some(udid) = target_udid.as_deref() {
        let root_preflight = consent_root.clone();
        let udid_preflight = udid.to_owned();
        let caller = id.to_owned();
        let ancestors_preflight = ancestors.clone();
        let live_preflight = std::sync::Arc::clone(&is_live_thread);
        let busy_preflight = std::sync::Arc::clone(&is_busy_thread);
        let preflight = tokio::task::spawn_blocking(move || {
            let isolated =
                crate::simulator::permissions::is_device_isolated(&root_preflight, &udid_preflight);
            let access = crate::simulator::lifecycle::AgentAccess {
                owner: &caller,
                ancestors: &ancestors_preflight,
                isolated,
                is_live_thread: live_preflight.as_ref(),
                is_busy_thread: busy_preflight.as_ref(),
            };
            let kind = crate::simulator::lifecycle::at(&root_preflight).preflight_agent(
                &udid_preflight,
                &access,
                is_shutdown,
                &crate::simulator::Cancel::default(),
            )?;
            if let crate::simulator::lifecycle::LeaseKind::Borrowed { ref ancestor } = kind
                && !is_boot
                && crate::simulator::tool::is_owner_active_on_device(&udid_preflight, ancestor)
            {
                return Err(crate::simulator::Error::Input(format!(
                    "simulator {udid_preflight} is currently executing an action for parent thread \
                     {ancestor}; wait until the parent thread is idle before borrowing it"
                )));
            }
            Ok(())
        })
        .await
        .context("Checking simulator ownership")?;
        preflight?;
    }

    // First-time per-device consent before an agent controls or screenshots a device.
    // Serialized per `(root, canonical_udid)` so concurrent tool calls never emit duplicate cards.
    if let Some(udid) = target_udid.as_deref()
        && enforce_prompts
    {
        let gate = simulator_consent_lock(consent_root, udid);
        let _consent_guard = gate.lock().await;
        if !crate::simulator::permissions::agent_tools_enabled(consent_root) {
            bail!(
                "Agent simulator access is disabled in River Pilot. Turn it back on in the Simulator pane."
            );
        }
        if !crate::simulator::permissions::is_device_allowed(consent_root, udid) {
            let root_lookup = consent_root.clone();
            let lookup = udid.to_owned();
            let label = tokio::task::spawn_blocking(move || {
                crate::simulator::lifecycle::at(&root_lookup)
                    .devices(&crate::simulator::Cancel::default())
                    .ok()
                    .and_then(|list| {
                        list.into_iter()
                            .find(|d| crate::simulator::canonical_udid(&d.udid) == lookup)
                            .map(|d| d.name)
                    })
            })
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| udid.to_owned());
            let card = crate::simulator::permissions::device_consent_card(&label, udid);
            let allowed = core
                .state
                .agent
                .approval(
                    core,
                    id,
                    &format!("sim-device-{}", uuid::Uuid::new_v4()),
                    card,
                    Some(crate::model::ApprovalRule::SimulatorDevice),
                )
                .await;
            if !allowed {
                bail!(
                    "The user declined agent access to simulator {label} ({udid}). \
                     They can grant access later via 'Let agent use it' in the Simulator pane."
                );
            }
            crate::simulator::permissions::set_device_allowed(consent_root, udid, true)?;
        }
    }

    // Permission prompt for install, launch, and open_url (grantable for the thread).
    if let Some(card) = crate::simulator::permissions::action_approval_card(&operation)
        && enforce_prompts
    {
        let allowed = core
            .state
            .agent
            .approval(
                core,
                id,
                &format!("sim-action-{}", uuid::Uuid::new_v4()),
                card,
                Some(crate::model::ApprovalRule::SimulatorAction),
            )
            .await;
        if !allowed {
            bail!("The user declined this simulator action");
        }
    }

    let root_for_worker = consent_root.clone();
    let udid_for_worker = target_udid.clone();
    let validate_consent = move || -> crate::simulator::Result<()> {
        if !crate::simulator::permissions::agent_tools_enabled(&root_for_worker) {
            return Err(crate::simulator::Error::Input(
                "Agent simulator access was disabled in River Pilot. Turn it back on in the Simulator pane."
                    .into(),
            ));
        }
        if let Some(udid) = udid_for_worker.as_deref()
            && enforce_prompts
            && !crate::simulator::permissions::is_device_allowed(&root_for_worker, udid)
        {
            return Err(crate::simulator::Error::Input(format!(
                "Agent access to simulator {udid} was revoked. \
                 Re-enable it via 'Let agent use it' in the Simulator pane."
            )));
        }
        Ok(())
    };

    let result = crate::simulator::tool::run_authorized_with_context(
        operation,
        crate::simulator::tool::ToolRunContext {
            root: core.state.root.clone(),
            owner: id.to_owned(),
            ancestors,
            enforce_isolation: true,
            is_live_thread,
            is_busy_thread,
        },
        validate_consent,
    )
    .await?;

    if (is_boot || is_launch) && target_udid.is_some() {
        let _ = Box::pin(crate::action::dispatch(
            core,
            crate::action::Actor::Agent(id.to_owned()),
            crate::action::Action::OpenDocument {
                id: id.to_owned(),
                document: "simulator".to_owned(),
            },
        ))
        .await;
    }
    Ok(result)
}

/// Runs a tool the model of `id` called in its own turn. `input_id` is the
/// user message the originating model call answers; the memory tools read
/// that message's author from the transcript, never from the arguments.
pub async fn execute_in_turn(
    core: &Core,
    id: &str,
    operation: &str,
    input: Value,
    input_id: Option<&str>,
) -> Result<Value> {
    declared(operation)?;
    match operation {
        crate::tools::REMEMBER | crate::tools::FORGET => {
            crate::legacy::reject_remote_input(
                &input,
                &format!("The {operation} workflow request"),
            )?;
            let thread = core.state.store.lock().thread(id)?;
            if !thread.active_turn {
                bail!("No active turn owns this tool request");
            }
            if thread.published.is_some() {
                bail!("{operation} is not available in a published conversation");
            }
            if operation == crate::tools::REMEMBER {
                let args = serde_json::from_value(input).context("Invalid remember request")?;
                crate::memory::remember_for(core, id, input_id, args)
            } else {
                let args = serde_json::from_value(input).context("Invalid forget request")?;
                crate::memory::forget_for(core, id, input_id, args)
            }
        }
        _ => {
            let mut answer = execute(core, id, operation, input, true).await?;
            crate::waiting::leave_out(&mut answer);
            Ok(answer)
        }
    }
}

pub async fn execute(
    core: &Core,
    id: &str,
    operation: &str,
    input: Value,
    agent: bool,
) -> Result<Value> {
    Box::pin(execute_inner(
        core, id, operation, input, agent, false, None, None,
    ))
    .await
}

pub(crate) async fn execute_for_session(
    core: &Core,
    id: &str,
    operation: &str,
    input: Value,
    agent: bool,
    shared_client: bool,
) -> Result<Value> {
    if shared_client && crate::artifact_shares::is_share_workflow_op(operation) {
        bail!("Not available on this host");
    }
    Box::pin(execute_inner(
        core,
        id,
        operation,
        input,
        agent,
        shared_client,
        None,
        None,
    ))
    .await
}

#[derive(Default)]
pub(crate) struct PeerExecOut {
    pub(crate) watermark_deletion_seq: i64,
    pub(crate) snapshot_withheld: Option<std::collections::HashSet<String>>,
    pub(crate) resolved_pr_url: Option<String>,
    pub(crate) committed_mutation: Option<Value>,
}

pub(crate) async fn execute_for_peer(
    core: &Core,
    id: &str,
    operation: &str,
    input: Value,
    peer_actor: &crate::action::Actor,
    peer_policy: &crate::session::CallPolicy,
    out: &mut PeerExecOut,
) -> Result<Value> {
    if crate::artifact_shares::is_share_workflow_op(operation) {
        crate::artifact_shares::authorize_workflow_session(core, peer_actor, operation, false)?;
    }
    Box::pin(execute_inner(
        core,
        id,
        operation,
        input,
        false,
        false,
        Some((peer_actor, peer_policy)),
        Some(out),
    ))
    .await
}

fn read_snapshot(conn: &rusqlite::Connection) -> Result<Option<rusqlite::Transaction<'_>>> {
    Ok(conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?)
}

fn details_for_workflow(
    reader: &crate::store_lock::Readers,
    id: &str,
    peer_policy: Option<(&crate::action::Actor, &crate::session::CallPolicy)>,
    snapshot_withheld: Option<&mut Option<std::collections::HashSet<String>>>,
) -> Result<Value> {
    let reader = reader.lock();
    let _snapshot = read_snapshot(&reader.conn)?;
    let captured = match peer_policy {
        Some((pa, pp)) => {
            let (w, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
            if w.contains(id) {
                bail!("Peer does not support all flags on thread {id}");
            }
            Some(w)
        }
        None => None,
    };
    let empty = std::collections::HashSet::new();
    let reply = reader.details_filtered(id, captured.as_ref().unwrap_or(&empty))?;
    if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
        *slot = Some(w);
    }
    Ok(reply)
}

#[allow(clippy::too_many_arguments)]
async fn execute_inner(
    core: &Core,
    id: &str,
    operation: &str,
    input: Value,
    agent: bool,
    shared_client: bool,
    peer_policy: Option<(&crate::action::Actor, &crate::session::CallPolicy)>,
    peer_out: Option<&mut PeerExecOut>,
) -> Result<Value> {
    declared(operation)?;
    let (snapshot_withheld, resolved_pr_url, mut committed_mutation, watermark_deletion_seq) =
        match peer_out {
            Some(out) => (
                Some(&mut out.snapshot_withheld),
                Some(&mut out.resolved_pr_url),
                Some(&mut out.committed_mutation),
                out.watermark_deletion_seq,
            ),
            None => (None, None, None, 0),
        };
    let state = &core.state;
    crate::legacy::reject_remote_input(&input, &format!("The {operation} workflow request"))?;
    let capture_texts = if peer_policy.is_none() && (agent || !shared_client) {
        workflow_markdown_texts(operation, &input)
    } else {
        Vec::new()
    };
    if agent {
        let thread = state.store.lock().thread(id)?;
        if !thread.active_turn {
            bail!("No active turn owns this tool request");
        }
        let profile = crate::modules::session_profile(core, &thread);
        if let Some(allowed) = profile
            .as_ref()
            .and_then(|profile| profile.allowed_builtin_tools.as_ref())
        {
            let permitted = crate::tools::definitions().any(|def| {
                def.operation == operation && allowed.iter().any(|name| name == def.name)
            });
            if !permitted {
                bail!("{operation} is not available in this session");
            }
        } else if thread.published.is_some() {
            bail!("{operation} is not available in a published conversation");
        }
        let allowed = agent_may(operation);
        if !allowed {
            bail!("{operation} is not an agent tool");
        }
    }
    if !capture_texts.is_empty() {
        crate::markdown_images::capture(core, id, capture_texts).await;
    }
    let actor = if agent {
        JournalActor::Thread(id.to_owned())
    } else {
        JournalActor::Unknown
    };
    let result = match operation {
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt" => json!(
            state
                .chatgpt
                .execute(&*core.platform, serde_json::from_value(input.clone())?)
                .await?
        ),
        "restore" => {
            let path = required(&input, "path")?;
            let g = crate::team_sharing::rpcs::lock_share_mutations();
            let auth = warp_auth(
                core,
                agent,
                shared_client,
                true,
                peer_policy.map(|(a, _)| a),
            );
            let mut st = state.store.lock();
            let threads = st.restore_archives_authorized(Path::new(path), (&auth, &g))?;
            drop(st);
            crate::warps::emit_threads(core, &threads)?;
            json!(threads[0])
        }
        "details" if agent || input["agentRead"] == true => {
            let request: crate::records::ReadThread =
                serde_json::from_value(input.clone()).context("Invalid read_thread request")?;
            let target = request.id.clone().unwrap_or_else(|| id.to_owned());
            // Never trust a peer-supplied caller ID: remote agent reads always
            // pass `""` so `draft` and `instructions` are unconditionally stripped.
            let caller = if agent { id.to_owned() } else { String::new() };
            if agent {
                if let Some(r) =
                    crate::team_sharing::try_read_ext_thread(core, &caller, &target, &request)
                        .await?
                {
                    return Ok(r);
                }
                crate::modules::allow_thread_read(&state.reader.lock(), &caller, &target)?;
            }
            // When a local agent reads a thread owned by a personal linked
            // remote host, ask the owner directly when online and capable so
            // records (milestones, PRs, workspaces, artifacts, needsHuman),
            // live state, and transcript are always authoritative even while
            // replication catches up. Never forward to untrusted shared hosts.
            if agent && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, &target) {
                let restricted_caller =
                    crate::modules::readable_threads(&state.reader.lock(), &caller)?.is_some();
                let peer = state.peers.get(&host);
                let online = peer.as_ref().is_some_and(|peer| peer.session.connected());
                if let Some(peer) = peer.as_ref()
                    && !peer.is_shared()
                    && online
                    && peer.runs(crate::link::PEER_AGENT_READS)
                {
                    let peer_supports_flags = peer.runs(crate::link::THREAD_FLAGS);
                    let remote_req = crate::session::Request::Workflow {
                        thread_id: target.clone(),
                        operation: "details".to_owned(),
                        input: Some(json!({
                            "id": target,
                            "view": request.view,
                            "before": request.before,
                            "agentRead": true,
                            "restrictedRead": restricted_caller,
                        })),
                    };
                    match tokio::time::timeout(crate::peer_reads::READ_BOUND, peer.call(remote_req))
                        .await
                    {
                        Ok(Ok(mut remote_reply)) => {
                            let host_ok = remote_reply
                                .get("thread")
                                .and_then(|t| t["host"].as_str())
                                .is_none_or(|h| h == host);
                            if host_ok {
                                // Reconcile hub-local needs and merge locally
                                // recorded subtree needs/resolutions (all views)
                                // plus locally recorded PRs and bounded journal
                                // rows (`view=records`) attached on this host
                                // under the remote-owned ancestor (e.g. from a
                                // local delegated child).
                                let view = request.view.unwrap_or_default();
                                let is_records =
                                    matches!(view, crate::records::ThreadView::Records);
                                let is_state = matches!(view, crate::records::ThreadView::State);
                                let merge_core = core.clone();
                                let merge_tid = target.clone();
                                let merge_caller = caller.clone();
                                if let Ok(Ok((
                                    local_prs,
                                    local_journal,
                                    local_needs,
                                    local_resolved,
                                    local_children,
                                    local_outgoing,
                                    locally_owned_ids,
                                    locally_owned_req_ids,
                                ))) = tokio::task::spawn_blocking(move || {
                                    crate::needs_human::reconcile(&merge_core)?;
                                    let reader = merge_core.state.reader.lock();
                                    let (prs, journal) = if is_records {
                                        let prs = reader
                                            .prs(&merge_tid)?
                                            .into_iter()
                                            .map(crate::pr::lean)
                                            .collect();
                                        let mut stmt = reader.conn.prepare(
                                            "SELECT json_object('id',id,'at',at,'kind',kind,'text',text,'data',json(data)) FROM journal WHERE thread_id=?1 ORDER BY id DESC LIMIT ?2",
                                        )?;
                                        let mut journal = Vec::new();
                                        for row in stmt.query_map(
                                            rusqlite::params![
                                                &merge_tid,
                                                crate::records::READ_THREAD_JOURNAL_LIMIT as i64
                                            ],
                                            |row| row.get::<_, String>(0),
                                        )? {
                                            if let Ok(v) = serde_json::from_str::<Value>(&row?) {
                                                journal.push(v);
                                            }
                                        }
                                        (prs, journal)
                                    } else {
                                        (Vec::new(), Vec::new())
                                    };
                                    let (children, outgoing, owned_ids, owned_req_ids) = if is_state
                                    {
                                        let readable_set = if !merge_caller.is_empty() {
                                            crate::modules::readable_threads(
                                                &reader,
                                                &merge_caller,
                                            )?
                                        } else {
                                            None
                                        };
                                        let can_read_cache = std::cell::RefCell::new(
                                            std::collections::HashMap::<String, bool>::new(),
                                        );
                                        let can_read = |tid: &str| {
                                            if merge_caller.is_empty() {
                                                return true;
                                            }
                                            if let Some(allowed) = &readable_set {
                                                return allowed.contains(tid);
                                            }
                                            if let Some(&cached) = can_read_cache.borrow().get(tid)
                                            {
                                                return cached;
                                            }
                                            let ok = crate::modules::allow_thread_read(
                                                &reader,
                                                &merge_caller,
                                                tid,
                                            )
                                            .is_ok();
                                            can_read_cache
                                                .borrow_mut()
                                                .insert(tid.to_owned(), ok);
                                            ok
                                        };
                                        let mut owned_ids = std::collections::HashSet::new();
                                        {
                                            let mut stmt = reader.conn.prepare(
                                                "SELECT id FROM threads INDEXED BY threads_host_id WHERE json_extract(body,'$.host')=?1",
                                            )?;
                                            for row in stmt.query_map([&reader.host], |row| {
                                                row.get::<_, String>(0)
                                            })? {
                                                owned_ids.insert(row?);
                                            }
                                        }
                                        let local_children: Vec<crate::model::Thread> = reader
                                            .direct_children(&merge_tid)?
                                            .into_iter()
                                            .filter(|thread| {
                                                reader.owns(thread) && can_read(&thread.id)
                                            })
                                            .collect();
                                        let child_refs: Vec<&crate::model::Thread> =
                                            local_children.iter().collect();
                                        let children = reader.thread_states_for(
                                            &child_refs,
                                            !merge_caller.is_empty(),
                                            &can_read,
                                        )?;
                                        // Only select requests whose callee (`r.thread_id`) is
                                        // owned by this host: cached remote request rows are
                                        // non-authoritative and must never resurrect completed
                                        // remote work. Track every hub-owned request id (active
                                        // and completed) so stale remote stubs lacking `threadId`
                                        // (from older peers or pre-fix rows) are also dropped.
                                        let mut stmt = reader.conn.prepare(
                                            "SELECT r.id, r.thread_id, r.body, json_extract(r.body,'$.state')!='completed' FROM requests r JOIN threads t ON t.id=r.thread_id WHERE json_extract(r.body,'$.caller.kind')='thread' AND json_extract(r.body,'$.caller.thread')=?1 AND json_extract(t.body,'$.host')=?2 ORDER BY r.rowid",
                                        )?;
                                        let mut outgoing = Vec::new();
                                        let mut owned_req_ids = std::collections::HashSet::new();
                                        for row in stmt.query_map(
                                            rusqlite::params![&merge_tid, &reader.host],
                                            |row| {
                                                Ok((
                                                    row.get::<_, String>(0)?,
                                                    row.get::<_, String>(1)?,
                                                    row.get::<_, String>(2)?,
                                                    row.get::<_, bool>(3)?,
                                                ))
                                            },
                                        )? {
                                            let (req_id, callee_id, body, active) = row?;
                                            owned_req_ids.insert(req_id);
                                            if active
                                                && can_read(&callee_id)
                                                && let Ok(v) = serde_json::from_str::<Value>(&body)
                                            {
                                                outgoing.push(v);
                                            }
                                        }
                                        (children, outgoing, owned_ids, owned_req_ids)
                                    } else {
                                        (
                                            Vec::new(),
                                            Vec::new(),
                                            std::collections::HashSet::new(),
                                            std::collections::HashSet::new(),
                                        )
                                    };
                                    let needs = reader.listed_needs(Some(&merge_tid))?;
                                    let resolved =
                                        reader.listed_resolutions(Some(&merge_tid))?;
                                    Ok::<_, anyhow::Error>((
                                        prs,
                                        journal,
                                        json!(needs),
                                        resolved,
                                        children,
                                        outgoing,
                                        owned_ids,
                                        owned_req_ids,
                                    ))
                                })
                                .await
                                {
                                    if is_state {
                                        let mut children: Vec<Value> = remote_reply["children"]
                                            .as_array()
                                            .into_iter()
                                            .flatten()
                                            .filter(|c| {
                                                c["threadId"]
                                                    .as_str()
                                                    .is_none_or(|cid| !locally_owned_ids.contains(cid))
                                            })
                                            .cloned()
                                            .collect();
                                        children.extend(local_children);

                                        let mut outgoing: Vec<Value> = remote_reply["outgoingRequests"]
                                            .as_array()
                                            .into_iter()
                                            .flatten()
                                            .filter(|r| {
                                                let callee_is_local = r["threadId"]
                                                    .as_str()
                                                    .is_some_and(|cid| {
                                                        locally_owned_ids.contains(cid)
                                                    });
                                                let req_is_local = r["id"]
                                                    .as_str()
                                                    .is_some_and(|rid| {
                                                        locally_owned_req_ids.contains(rid)
                                                    });
                                                !callee_is_local && !req_is_local
                                            })
                                            .cloned()
                                            .collect();
                                        let mut seen_req: std::collections::HashSet<String> =
                                            outgoing
                                                .iter()
                                                .filter_map(|r| {
                                                    r["id"].as_str().map(str::to_owned)
                                                })
                                                .collect();
                                        for req in local_outgoing {
                                            if req["id"]
                                                .as_str()
                                                .is_none_or(|rid| seen_req.insert(rid.to_owned()))
                                            {
                                                outgoing.push(req);
                                            }
                                        }
                                        let unresolved = !outgoing.is_empty()
                                            || children.iter().any(|c| {
                                                matches!(
                                                    c["delegation"].as_str(),
                                                    Some("working" | "result_ready")
                                                )
                                            });
                                        remote_reply["children"] = json!(children);
                                        remote_reply["outgoingRequests"] = json!(outgoing);
                                        remote_reply["unresolvedWork"] = json!(unresolved);
                                    }
                                    if is_records
                                        && let Some(remote_prs) = remote_reply["prs"].as_array_mut()
                                    {
                                        for pr in remote_prs.iter_mut() {
                                            *pr = crate::pr::lean(pr.take());
                                        }
                                    }
                                    if !local_prs.is_empty() {
                                        let mut prs = remote_reply["prs"]
                                            .as_array()
                                            .cloned()
                                            .unwrap_or_default();
                                        let mut url_index: std::collections::HashMap<
                                            String,
                                            usize,
                                        > = prs
                                            .iter()
                                            .enumerate()
                                            .filter_map(|(idx, p)| {
                                                p["url"]
                                                    .as_str()
                                                    .filter(|u| !u.is_empty())
                                                    .map(|u| (u.to_owned(), idx))
                                            })
                                            .collect();
                                        let mut id_index: std::collections::HashMap<
                                            String,
                                            usize,
                                        > = prs
                                            .iter()
                                            .enumerate()
                                            .filter_map(|(idx, p)| {
                                                p["id"]
                                                    .as_str()
                                                    .filter(|i| !i.is_empty())
                                                    .map(|i| (i.to_owned(), idx))
                                            })
                                            .collect();
                                        for pr in local_prs {
                                            let url = pr["url"]
                                                .as_str()
                                                .filter(|u| !u.is_empty())
                                                .map(str::to_owned);
                                            let pid = pr["id"]
                                                .as_str()
                                                .filter(|i| !i.is_empty())
                                                .map(str::to_owned);
                                            let existing = url
                                                .as_deref()
                                                .and_then(|u| url_index.get(u).copied())
                                                .or_else(|| {
                                                    url.is_none()
                                                        .then(|| {
                                                            pid.as_deref().and_then(|i| {
                                                                id_index.get(i).copied()
                                                            })
                                                        })
                                                        .flatten()
                                                });
                                            if let Some(idx) = existing {
                                                if crate::state::pr_is_newer(&pr, &prs[idx]) {
                                                    prs[idx] = pr;
                                                }
                                            } else {
                                                let idx = prs.len();
                                                if let Some(u) = url {
                                                    url_index.insert(u, idx);
                                                }
                                                if let Some(i) = pid {
                                                    id_index.insert(i, idx);
                                                }
                                                prs.push(pr);
                                            }
                                        }
                                        remote_reply["prs"] = json!(prs);
                                    }
                                    if is_records
                                        && (remote_reply["journal"].is_array()
                                            || !local_journal.is_empty())
                                    {
                                        let mut journal = remote_reply["journal"]
                                            .as_array()
                                            .cloned()
                                            .unwrap_or_default();
                                        if !local_journal.is_empty() {
                                            let jkey = |entry: &Value| {
                                                (
                                                    entry["kind"]
                                                        .as_str()
                                                        .unwrap_or_default()
                                                        .to_owned(),
                                                    entry["at"]
                                                        .as_str()
                                                        .unwrap_or_default()
                                                        .to_owned(),
                                                    entry["data"]["url"]
                                                        .as_str()
                                                        .or_else(|| entry["text"].as_str())
                                                        .unwrap_or_default()
                                                        .to_owned(),
                                                )
                                            };
                                            let mut seen_journal: std::collections::HashSet<(
                                                String,
                                                String,
                                                String,
                                            )> = journal.iter().map(&jkey).collect();
                                            for row in local_journal {
                                                if seen_journal.insert(jkey(&row)) {
                                                    journal.push(row);
                                                }
                                            }
                                        }
                                        journal.sort_by(|a, b| {
                                            b["at"]
                                                .as_str()
                                                .unwrap_or_default()
                                                .cmp(a["at"].as_str().unwrap_or_default())
                                        });
                                        journal.truncate(crate::records::READ_THREAD_JOURNAL_LIMIT);
                                        remote_reply["journal"] = json!(journal);
                                    }
                                    if let Some(extra_needs) = local_needs.as_array()
                                        && !extra_needs.is_empty()
                                    {
                                        let mut needs = remote_reply["needsHuman"]
                                            .as_array()
                                            .cloned()
                                            .unwrap_or_default();
                                        let mut seen_nids: std::collections::HashSet<String> =
                                            needs
                                                .iter()
                                                .filter_map(|n| {
                                                    n["id"].as_str().map(str::to_owned)
                                                })
                                                .collect();
                                        for need in extra_needs {
                                            if need["id"]
                                                .as_str()
                                                .is_none_or(|i| seen_nids.insert(i.to_owned()))
                                            {
                                                needs.push(need.clone());
                                            }
                                        }
                                        remote_reply["needsHuman"] =
                                            json!(crate::peers::one_item_per_pr(needs));
                                    }
                                    if remote_reply["resolvedNeeds"].is_array()
                                        || !local_resolved.is_empty()
                                    {
                                        let mut resolved: Vec<Value> = remote_reply["resolvedNeeds"]
                                            .as_array()
                                            .into_iter()
                                            .flatten()
                                            .cloned()
                                            .map(crate::needs_human::lean_resolved_need)
                                            .collect();
                                        let rkey = |entry: &Value| {
                                            (
                                                entry["id"]
                                                    .as_str()
                                                    .unwrap_or_default()
                                                    .to_owned(),
                                                entry["resolvedAt"]
                                                    .as_str()
                                                    .unwrap_or_default()
                                                    .to_owned(),
                                            )
                                        };
                                        let mut seen_res: std::collections::HashSet<(
                                            String,
                                            String,
                                        )> = resolved.iter().map(&rkey).collect();
                                        for entry in local_resolved {
                                            let entry =
                                                crate::needs_human::lean_resolved_need(entry);
                                            if seen_res.insert(rkey(&entry)) {
                                                resolved.push(entry);
                                            }
                                        }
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
                                        remote_reply["resolvedNeeds"] = json!(resolved);
                                    }
                                }
                                filter_remote_read_reply(
                                    &state.reader.lock(),
                                    &caller,
                                    &target,
                                    view,
                                    peer_supports_flags,
                                    &mut remote_reply,
                                )?;
                                return Ok(remote_reply);
                            }
                        }
                        Ok(Err(error)) => {
                            let text = format!("{error:#}");
                            let fallback_err = text.contains(crate::link::LINK_ERROR)
                                || text.contains(crate::link::REPLAY_UNKNOWN)
                                || text.contains(crate::link::PEER_AGENT_READS)
                                || text.to_ascii_lowercase().contains("shared daemon");
                            if !fallback_err {
                                // Authoritative remote error (e.g. Deleted or
                                // invalid query): propagate instead of masking
                                // with a stale local replica.
                                return Err(error);
                            }
                        }
                        Err(_) => {}
                    }
                }
                if restricted_caller {
                    bail!(
                        "Cannot read remote thread {target} while its owner {host} is unreachable or cannot verify thread privacy"
                    );
                }
                if online
                    && matches!(request.view, Some(crate::records::ThreadView::Transcript))
                    && let Some(page) =
                        crate::peers::owner_page(core, &target, request.before).await?
                {
                    page
                } else {
                    if online {
                        let _ = crate::replica::complete_before_read(core, &target).await;
                    }
                    // This store holds no transcript of a thread read through, so its reply is stale.
                    let synced = peer.as_ref().is_some_and(|peer| {
                        online && peer.synced() && !crate::peers::reads_through(core)
                    });
                    let reconcile_core = core.clone();
                    tokio::task::spawn_blocking(move || {
                        crate::needs_human::reconcile(&reconcile_core)?;
                        if matches!(
                            request.view.unwrap_or_default(),
                            crate::records::ThreadView::Records
                        ) {
                            crate::records::verify_peer_inbox_orphans_if_needed(&reconcile_core)?;
                        }
                        let reader = reconcile_core.state.reader.lock();
                        let _snapshot = read_snapshot(&reader.conn)?;
                        reader.read_thread(&caller, request)
                    })
                    .await
                    .context("Joining read_thread")?
                    .map(|mut reply| {
                        if !synced {
                            reply["stale"] = json!(true);
                            if !online {
                                reply["ownerOffline"] = json!(true);
                            }
                        }
                        reply
                    })?
                }
            } else {
                if agent {
                    crate::replica::complete_before_read(core, &target).await?;
                }
                let require_owned = !agent;
                let restricted_remote = !agent && input["restrictedRead"] == true;
                let check_target = target.clone();
                let run_core = core.clone();
                let peer_ctx = peer_policy.map(|(a, p)| (a.clone(), p.clone()));
                let (reply, captured) = tokio::task::spawn_blocking(move || {
                    crate::needs_human::reconcile(&run_core)?;
                    if matches!(
                        request.view.unwrap_or_default(),
                        crate::records::ThreadView::Records
                    ) {
                        crate::records::verify_peer_inbox_orphans_if_needed(&run_core)?;
                    }
                    let reader = run_core.state.reader.lock();
                    let _snapshot = read_snapshot(&reader.conn)?;
                    if require_owned {
                        let thread = reader.thread(&check_target)?;
                        if !reader.owns(&thread) {
                            bail!("thread {check_target} is not owned by this daemon");
                        }
                    }
                    let captured = match &peer_ctx {
                        Some((pa, pp)) => {
                            let (w, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
                            if w.contains(&check_target) {
                                bail!("Peer does not support all flags on thread {check_target}");
                            }
                            Some(w)
                        }
                        None => None,
                    };
                    let empty = std::collections::HashSet::new();
                    let reply = reader.read_thread_with_scope_filtered(
                        &caller,
                        restricted_remote,
                        request,
                        captured.as_ref().unwrap_or(&empty),
                    )?;
                    Ok::<_, anyhow::Error>((reply, captured))
                })
                .await
                .context("Joining read_thread")??;
                if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                    *slot = Some(w);
                }
                reply
            }
        }
        "details" if input["view"] == "full" => {
            let run_state = state.clone();
            let thread_id = id.to_owned();
            let peer_ctx = peer_policy.map(|(a, p)| (a.clone(), p.clone()));
            let (details, captured) = tokio::task::spawn_blocking(move || {
                let reader = run_state.reader.lock();
                let _snapshot = read_snapshot(&reader.conn)?;
                let captured = match &peer_ctx {
                    Some((pa, pp)) => {
                        Some(crate::session::peer_withheld_threads(&reader, pa, pp)?.0)
                    }
                    None => None,
                };
                let empty = std::collections::HashSet::new();
                let details =
                    reader.details_filtered(&thread_id, captured.as_ref().unwrap_or(&empty))?;
                Ok::<_, anyhow::Error>((details, captured))
            })
            .await
            .context("Joining details read")??;
            if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                *slot = Some(w);
            }
            from_replica(core, id, details)
        }
        "details" => {
            let run_state = state.clone();
            let thread_id = id.to_owned();
            let newest = input["milestones"] == "newest";
            let milestone = input["milestone"].as_str().map(str::to_owned);
            let peer_ctx = peer_policy.map(|(a, p)| (a.clone(), p.clone()));
            let (details, captured) = tokio::task::spawn_blocking(move || {
                let reader = run_state.reader.lock();
                let _snapshot = read_snapshot(&reader.conn)?;
                let captured = match &peer_ctx {
                    Some((pa, pp)) => {
                        Some(crate::session::peer_withheld_threads(&reader, pa, pp)?.0)
                    }
                    None => None,
                };
                let empty = std::collections::HashSet::new();
                let details = reader.header_details_filtered(
                    &thread_id,
                    newest,
                    milestone.as_deref(),
                    captured.as_ref().unwrap_or(&empty),
                )?;
                Ok::<_, anyhow::Error>((details, captured))
            })
            .await
            .context("Joining details read")??;
            if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                *slot = Some(w);
            }
            let details = from_replica(core, id, details);
            crate::reply_delta::reply(
                details,
                input["since"].as_str(),
                DETAILS_ROWS,
                &["localTime"],
            )
        }
        "sleep_thread" => json!(state.store.lock().sleep_thread(
            id,
            required(&input, "until")?,
            required(&input, "reminder")?,
            agent,
        )?),
        "thread_instructions" => {
            let thread = state.store.lock().thread(id)?;
            let file = thread
                .instructions_file
                .clone()
                .context("This thread has no instructions file")?;
            let path = crate::instructions::resolve(&thread, &file)?;
            let text = crate::instructions::read_capped(&thread, &file);
            json!({
                "file": file,
                "path": path,
                "text": text.as_ref().ok(),
                "error": text.err().map(|error| format!("{error:#}")),
            })
        }
        "set_thread_instructions" => {
            let thread = state.store.lock().with_journal_actor(actor, |store| {
                store.update_instructions(
                    id,
                    input["previous"]
                        .as_str()
                        .context("previous must be a string")?,
                    input["previous_file"].as_str(),
                    input["instructions"].as_str(),
                    input["file"].as_str(),
                )
            })?;
            crate::warps::emit_thread(core, &thread)?;
            json!(thread)
        }
        "scratchpad" => {
            let thread = state.store.lock().set_scratchpad(
                id,
                input["text"].as_str().context("text must be a string")?,
                input["revision"]
                    .as_u64()
                    .context("revision must be an integer")?,
            )?;
            crate::warps::emit_thread(core, &thread)?;
            json!({"revision": thread.scratchpad_revision, "bytes": thread.scratchpad.len()})
        }
        "wake_thread" => {
            let epochs = state.agent.epochs(id);
            #[cfg(test)]
            crate::action::action_pause::at(id, "sampled").await;
            let (thread, resumed) = state.store.lock().wake_thread(id)?;
            if resumed.is_some() {
                crate::queue::emit(core, id)?;
                crate::queue::advance(core, id, None, crate::queue::Delivery::Queue, epochs);
            }
            json!(thread)
        }
        "persist" => {
            let persist: crate::tools::Persist =
                serde_json::from_value(input.clone()).context("Invalid persist request")?;
            let persistent = persist.enabled.then(|| crate::model::Persistence {
                tick_backoff_max_minutes: persist.tick_backoff_max_minutes,
                ..crate::model::Persistence::new(
                    persist
                        .tick_minutes
                        .map_or(crate::sleep::DEFAULT_TICK_SECS, |minutes| minutes * 60),
                )
            });
            Box::pin(crate::action::dispatch(
                core,
                crate::action::Actor::Agent(id.to_owned()),
                crate::action::Action::SetPersistent {
                    id: id.to_owned(),
                    persistent,
                },
            ))
            .await?
        }
        "delegate" => {
            let request: crate::plans::DelegatePlan =
                serde_json::from_value(input.clone()).context("Invalid delegate request")?;
            let model = state.store.lock().thread(id)?.model;
            {
                let config = state.config.lock();
                let model = if model.is_empty() {
                    &config.default_model
                } else {
                    &model
                };
                config.validate_context_window(model, request.context_window)?;
            }
            let auth = crate::team_sharing::tool::gate_delegate_plan(core, id, &request).await?;
            let result = {
                let guard = crate::team_sharing::rpcs::lock_share_mutations();
                state
                    .store
                    .lock()
                    .delegate_plan_authorized(id, request, (&auth, &guard))?
            };
            let target = required(&result["thread"], "id")?;
            let threads = {
                let mut store = state.store.lock();
                store.watch_created(target);
                let mut changed_ids = std::collections::HashSet::new();
                changed_ids.insert(id.to_owned());
                changed_ids.insert(target.to_owned());
                // `delegate_plan` assigns a newly created warp to the root
                // ancestor's entire family (`plans.rs:201-203, 284`), so emit
                // every member of that root family (ancestors, siblings, and
                // descendants) rather than only the caller's subtree.
                let root_id = store
                    .thread_lineage(id)?
                    .last()
                    .map(|t| t.id.clone())
                    .unwrap_or_else(|| id.to_owned());
                for member in store.family(&root_id)? {
                    changed_ids.insert(member);
                }
                let mut changed = Vec::with_capacity(changed_ids.len());
                for tid in changed_ids {
                    if let Some(thread) = store.find_thread(&tid)? {
                        changed.push(thread);
                    }
                }
                changed
            };
            crate::warps::emit_threads(core, &threads)?;
            crate::warps::emit_warps(core)?;
            crate::delegation::flush_watches(core, Some(id));
            crate::queue::emit(core, target)?;
            // A thread this delegation created: its counts start at zero, so
            // a Stop on it at any point after it appears applies.
            crate::queue::advance(
                core,
                target,
                None,
                crate::queue::Delivery::Queue,
                crate::agent::Epochs::NEW,
            );
            result
        }
        "warp" => Box::pin(crate::warps::execute(core, id, input.clone())).await?,
        "watch" => crate::delegation::watch(core, id, input.clone())?,
        crate::tools::SIMULATOR => {
            execute_simulator(
                core,
                id,
                &input,
                crate::simulator::permissions::enforce_interactive_prompts(),
            )
            .await?
        }
        crate::tools::STATE => {
            let mut query: crate::state::StateQuery =
                serde_json::from_value(input.clone()).context("Invalid state request")?;
            if !agent && input["local"] == true {
                let run_core = core.clone();
                let peer_ctx = peer_policy.map(|(a, p)| (a.clone(), p.clone()));
                let (sidebar, captured) = tokio::task::spawn_blocking(move || {
                    crate::needs_human::reconcile(&run_core)?;
                    let reader = run_core.state.reader.lock();
                    let _snapshot = read_snapshot(&reader.conn)?;
                    let captured = match &peer_ctx {
                        Some((pa, pp)) => {
                            Some(crate::session::peer_withheld_threads(&reader, pa, pp)?.0)
                        }
                        None => None,
                    };
                    let empty = std::collections::HashSet::new();
                    let sidebar = reader.sidebar_scoped_filtered(
                        query,
                        true,
                        captured.as_ref().unwrap_or(&empty),
                    )?;
                    Ok::<_, anyhow::Error>((sidebar, captured))
                })
                .await
                .context("Joining local state read")??;
                if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                    *slot = Some(w);
                }
                return Ok(sidebar);
            }
            let caller_id = id.to_owned();
            let wanted_warp = query.filter.as_ref().and_then(|f| f.warp.clone());
            let prep_core = core.clone();
            let resolved_warp = tokio::task::spawn_blocking(move || {
                let reader = prep_core.state.reader.lock();
                if !reader.thread(&caller_id)?.delegate {
                    bail!("state is only available to a thread that acts for the user");
                }
                let resolved = wanted_warp
                    .as_deref()
                    .and_then(|w| reader.resolve_warp(w).ok().map(|warp| warp.id));
                drop(reader);
                crate::needs_human::reconcile(&prep_core)?;
                Ok::<_, anyhow::Error>(resolved)
            })
            .await
            .context("Preparing state read")??;
            if let Some(warp_id) = resolved_warp
                && let Some(filter) = query.filter.as_mut()
            {
                filter.warp = Some(warp_id);
            }
            let filter_for_merge = query.filter.clone().unwrap_or_default();
            // Fan out only to personal linked peers (never untrusted shared daemons).
            let peers: Vec<_> = state
                .peers
                .all()
                .into_iter()
                .filter(|peer| !peer.is_shared())
                .collect();
            let remote_input = json!({
                "filter": query.filter,
                "local": true,
            });
            // Run local `sidebar_scoped` with `needs_human = None` so offline/legacy
            // peer threads are retained until `merge_remote_state` applies
            // `filter.needs_human` against the merged `peer.needs_human` set.
            let mut local_query = query.clone();
            if let Some(filter) = local_query.filter.as_mut() {
                filter.needs_human = None;
            }
            let local_state = state.clone();
            let local_task = tokio::task::spawn_blocking(move || {
                let reader = local_state.reader.lock();
                let _snapshot = read_snapshot(&reader.conn)?;
                let crate::state::ScopedSidebar {
                    sidebar,
                    scoped_ids,
                    prs_by_thread: local_prs,
                } = reader.sidebar_scoped_with_ids(local_query, false)?;
                let own_needs = json!(reader.listed_needs(None)?);
                let mut all_thread_hosts = std::collections::HashMap::new();
                let mut stmt = reader
                    .conn
                    .prepare("SELECT id, coalesce(json_extract(body,'$.host'),'') FROM threads")?;
                for row in stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })? {
                    let (tid, host) = row?;
                    all_thread_hosts.insert(tid, host);
                }
                Ok::<_, anyhow::Error>((
                    sidebar,
                    scoped_ids,
                    local_prs,
                    own_needs,
                    all_thread_hosts,
                    reader.host.clone(),
                ))
            });
            let remote_task = futures_util::future::join_all(peers.iter().map(|peer| {
                let peer = peer.clone();
                let remote_input = remote_input.clone();
                async move {
                    let host = peer.host.clone();
                    if !peer.session.connected() {
                        return (host, None, false, false);
                    }
                    if !peer.runs(crate::link::PEER_AGENT_READS) {
                        return (host, None, true, peer.synced());
                    }
                    let req = crate::session::Request::Workflow {
                        thread_id: String::new(),
                        operation: crate::tools::STATE.to_owned(),
                        input: Some(remote_input),
                    };
                    match tokio::time::timeout(crate::peer_reads::READ_BOUND, peer.call(req)).await
                    {
                        Ok(Ok(answer)) => (host, Some(answer), true, true),
                        _ => (host, None, true, peer.synced()),
                    }
                }
            }));
            let (local_res, remote_res) = tokio::join!(local_task, remote_task);
            let (local, local_scoped_ids, local_prs, own_needs, all_thread_hosts, own_host) =
                local_res.context("Joining state read")??;
            let mut answers = Vec::new();
            let mut stale_hosts = Vec::new();
            for (host, answer, online, synced) in remote_res {
                match answer {
                    Some(answer) => answers.push((host, answer)),
                    None if !online || !synced => stale_hosts.push(host),
                    None => {}
                }
            }
            let answered_hosts: std::collections::HashSet<String> =
                answers.iter().map(|(h, _)| h.clone()).collect();
            let base_stats = if !answered_hosts.is_empty() {
                let stats_state = state.clone();
                let exclude = answered_hosts.clone();
                Some(
                    tokio::task::spawn_blocking(move || {
                        let reader = stats_state.reader.lock();
                        crate::status_board::stats_excluding(&reader.conn, &exclude, None)
                    })
                    .await
                    .context("Joining state base stats")??,
                )
            } else {
                None
            };
            let scoped_unanswered_ids: std::collections::HashSet<String> = local_scoped_ids
                .into_iter()
                .filter(|tid| {
                    all_thread_hosts
                        .get(tid)
                        .is_none_or(|h| !answered_hosts.contains(h))
                })
                .collect();
            let fallback_needs = crate::peers::merged_needs(core, own_needs);
            let mut merged = crate::state::merge_remote_state(
                local,
                &own_host,
                &all_thread_hosts,
                &scoped_unanswered_ids,
                &local_prs,
                base_stats,
                answers,
                stale_hosts,
                fallback_needs,
                &filter_for_merge,
            );
            // `local_query` cleared `needs_human` and included replicas of answered
            // peers before its SQL `LIMIT 50` (`RESOLVED_NEEDS_LIMIT`), so non-matching
            // or answered-peer rows could have crowded out surviving local/unanswered
            // threads' resolutions.
            // Re-query local resolutions against the exact final surviving local set
            // before merging with answered peers' resolutions and applying the cap.
            if filter_for_merge.needs_human.is_some() || !answered_hosts.is_empty() {
                let surviving_local_ids: Vec<String> = merged["threads"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|thread| {
                        !thread["host"]
                            .as_str()
                            .is_some_and(|host| answered_hosts.contains(host))
                    })
                    .filter_map(|thread| thread["id"].as_str().map(str::to_owned))
                    .collect();
                let local_id_set: std::collections::HashSet<&str> =
                    surviving_local_ids.iter().map(String::as_str).collect();
                // Every entry in `merged["resolvedNeeds"]` was already validated
                // against `final_thread_ids` by `merge_remote_state`; anything
                // outside `surviving_local_ids` came from an answered peer
                // (including peer threads not yet replicated into `all_thread_hosts`).
                let remote_resolved: Vec<Value> = merged["resolvedNeeds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|need| {
                        need["threadId"]
                            .as_str()
                            .is_some_and(|tid| !local_id_set.contains(tid))
                    })
                    .cloned()
                    .collect();
                let res_state = state.clone();
                let local_resolved = tokio::task::spawn_blocking(move || {
                    let reader = res_state.reader.lock();
                    let id_refs: std::collections::HashSet<&str> =
                        surviving_local_ids.iter().map(String::as_str).collect();
                    reader.listed_resolutions_for_threads(&id_refs)
                })
                .await
                .context("Joining filtered resolvedNeeds read")??;
                let mut combined = local_resolved;
                combined.extend(remote_resolved);
                merged["resolvedNeeds"] = json!(crate::state::finalize_resolved_needs(combined));
            }
            merged["thread"] = json!(id);
            merged
        }
        crate::tools::DAILY => {
            let op = serde_json::from_value(input.clone()).context("Invalid daily request")?;
            crate::daily::execute(core, Some(id), op)?
        }
        crate::tools::RECALL => {
            // The model's tool, in its own turn: what memory holds for a
            // thread is read nowhere else through this path — not by the
            // window, which has the Memory tab, nor by a linked daemon.
            if !agent {
                bail!("recall is a tool of the thread's own turn");
            }
            let args = serde_json::from_value(input.clone()).context("Invalid recall request")?;
            crate::memory::recall_for(core, id, args)?
        }
        // The memory agent's tools, in its own turn only; each checks that
        // the thread is the agent.
        crate::tools::MEMORY_TREE
        | crate::tools::MEMORY_READ
        | crate::tools::FILE_MEMORY
        | crate::tools::PROPOSE_MEMORY
        | crate::tools::REVISE_MEMORY
        | crate::tools::ACCEPT_MEMORY
        | crate::tools::MEMORY_USAGE
        | crate::tools::MEMORY_TRANSCRIPT
        | crate::tools::DREAM_FINDINGS
        | crate::tools::DREAM_REPORT => {
            if !agent {
                bail!("{operation} is a tool of the memory agent's own turn");
            }
            let invalid = || format!("Invalid {operation} request");
            match operation {
                crate::tools::MEMORY_TREE => crate::memory_agent::tree(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
                crate::tools::MEMORY_READ => crate::memory_agent::read(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
                crate::tools::FILE_MEMORY => crate::memory_agent::file(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
                crate::tools::REVISE_MEMORY => crate::memory_agent::revise(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
                crate::tools::ACCEPT_MEMORY => crate::memory_agent::accept(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
                crate::tools::MEMORY_USAGE => crate::memory_agent::usage(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
                crate::tools::MEMORY_TRANSCRIPT => crate::memory_agent::transcript(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
                crate::tools::DREAM_REPORT => crate::memory_agent::dream_report(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
                crate::tools::DREAM_FINDINGS => crate::memory_agent::findings(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
                _ => crate::memory_agent::propose(
                    core,
                    id,
                    serde_json::from_value(input.clone()).with_context(invalid)?,
                )?,
            }
        }
        // Written only from the thread's own turn, which knows the user
        // message it answers (`execute_in_turn`); nothing else writes memory
        // through this path.
        crate::tools::REMEMBER | crate::tools::FORGET => {
            bail!("{operation} is a tool of the thread's own turn");
        }
        crate::web_search::TOOL => {
            let settings = state.config.lock().web_search.clone();
            // Analytics counts searches from these events
            // (`crate::analytics`); a failed record costs only the count.
            let record = || {
                let event = json!({"kind": "webSearch", "threadId": id});
                if let Err(error) = state.store.lock().event(&event) {
                    warn!(error = %format!("{error:#}"), "recording a web search failed");
                }
            };
            if state.web_search.configured() {
                state
                    .web_search
                    .search(&settings, id, input.clone(), record)
                    .await?
            } else {
                let query = crate::web_search::Query::parse(input.clone())?;
                crate::account_search::search_in_turn(core, &query, record).await?
            }
        }
        crate::tools::STYLE_WARP | crate::tools::STYLE_THREAD
            if !state.config.lock().warp_styling =>
        {
            bail!("Warp styling is off; turn it on in Settings or set warpStyling = true");
        }
        crate::tools::STYLE_THREAD => {
            let request: crate::style::StyleThread =
                serde_json::from_value(input.clone()).context("Invalid style_thread request")?;
            let thread = state.store.lock().style_thread(
                request.thread.as_deref().unwrap_or(id),
                request.style,
                request.reset,
            )?;
            crate::warps::emit_thread(core, &thread)?;
            json!({"id": thread.id, "title": thread.title, "style": thread.style})
        }
        crate::tools::STYLE_WARP => {
            let request: crate::style::StyleWarp =
                serde_json::from_value(input.clone()).context("Invalid style_warp request")?;
            let warp = {
                let mut store = state.store.lock();
                let warp = match request.warp {
                    Some(warp) => store.resolve_warp(&warp)?.id,
                    None => store
                        .thread(id)?
                        .warp
                        .context("This thread is not in a warp; pass a warp id or name")?,
                };
                store.style_warp(&warp, request.style, request.reset)?
            };
            crate::warps::emit_warps(core)?;
            json!(warp)
        }
        "projects" => {
            let (mut projects, captured) = crate::project::known_for_peer(core, peer_policy)?;
            if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                *slot = Some(w);
            }
            if let Some(launch) = state.launch_project.lock().clone()
                && !projects.iter().any(|p| p.root == launch.root)
            {
                projects.insert(0, launch);
            }
            json!(projects)
        }
        "project_root" => {
            json!(crate::project::root(&Machine, required(&input, "path")?).await?)
        }
        "worktrees" => {
            let project = match input["project"].as_str().filter(|p| !p.trim().is_empty()) {
                Some(project) => project.to_owned(),
                None => {
                    let thread = state.store.lock().thread(id)?;
                    crate::legacy::require_local(&thread, "Listing worktrees")?;
                    crate::project::root(&Machine, &thread.cwd).await?.root
                }
            };
            let (list, captured) =
                crate::project::worktrees_for_peer(core, &Machine, &project, peer_policy).await?;
            if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                *slot = Some(w);
            }
            json!(list)
        }
        "worktree_defaults" => {
            let settings = state.config.lock().worktrees.clone();
            json!(crate::project::defaults(
                required(&input, "project")?,
                input["title"].as_str().unwrap_or(""),
                &settings,
            )?)
        }
        "create_worktree" | "recreate_worktree" | "dismiss_setup" | "retry_setup"
        | "import_candidates" => {
            Box::pin(execute_workspace_setup(core, id, operation, input, agent)).await?
        }
        "import" => {
            Uuid::parse_str(id).context("invalid new thread ID")?;
            let source: river_pilot_harness::import::Source =
                serde_json::from_value(input["source"].clone()).context("import source")?;
            let path = required(&input, "path")?;
            let explicit_flags: Vec<String> = match input.get("flags") {
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map(str::to_owned)
                            .context("Thread flags must be strings")
                    })
                    .collect::<Result<Vec<_>>>()?,
                Some(Value::Null) | None => Vec::new(),
                Some(_) => bail!("Thread flags must be an array of strings"),
            };
            for flag in &explicit_flags {
                crate::modules::validate_thread_flag(core, None, flag, true)?;
            }
            let initial_flags: std::collections::BTreeSet<String> =
                explicit_flags.into_iter().collect();
            // A repeat of an import that landed, whose answer was lost: the thread it made. One
            // that stopped partway (the daemon went down mid-import) is cleared and made again.
            if let Some(thread) = state.store.lock().imported_thread(id, path)? {
                if !initial_flags.is_subset(&thread.flags) {
                    bail!("Existing imported thread {id} is missing requested flags");
                }
                return Ok(json!(thread));
            }
            state.store.lock().discard_unfinished_import(id, path)?;
            let mut imported = river_pilot_harness::import::load(source, Path::new(path))?;
            let cwd = input["cwd"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or(imported.cwd.clone())
                .context("workspace directory is required")?;
            let check =
                crate::team_sharing::load_sandboxed_git_check(&state.root, &state.store).await;
            let workspace =
                inspect_workspace_in_mode(&Machine, &Operation::new(), &cwd, Some((&check, None)))
                    .await?;
            let title = input["title"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&imported.title);
            let mut settings = model_settings(state, id, &input).await?;
            if !agent && input["humanCreated"] == true {
                settings["userModelAt"] = json!(crate::store::utc_now());
            }
            let mut calls = std::collections::HashMap::new();
            // Saved after the store lock drops: each one re-records its call's
            // item through the normal event path.
            let mut imported_images = Vec::new();
            // The thread with the proof, should this stop partway, that it is this import's to clear.
            state.store.lock().create_import_with_flags(
                id,
                title,
                workspace,
                json!(source),
                path,
                initial_flags,
            )?;
            let written = (|| -> Result<Value> {
                let thread = state.store.lock().patch(settings)?;
                let mut store = state.store.lock();
                for item in &mut imported.items {
                    if let river_pilot_harness::Item::Message(message) = item {
                        message.id.get_or_insert_with(|| Uuid::new_v4().to_string());
                    }
                    store.event(&json!({
                        "threadId": id,
                        "kind": "modelItem",
                        "item": item,
                    }))?;
                    let ui = crate::agent::ui_items(id, item, &mut calls, true);
                    let viewed = ui.viewed.clone();
                    for ui in ui {
                        let mut event = json!({"threadId": id, "kind": "item", "item": ui});
                        store.event(&event)?;
                        store.set_item_seq(&mut event["item"])?;
                        core.emit("river-pilot-event", &event)?;
                    }
                    if let Some(viewed) = viewed {
                        imported_images.push(viewed);
                    }
                }
                store.event(&json!({"threadId": id, "kind": "status", "status": "idle"}))?;
                store.journal(
                    id,
                    "import",
                    &format!(
                        "Imported {} items from {source:?} session {path}",
                        imported.items.len()
                    ),
                    json!({"source": source, "path": path, "model": imported.model}),
                )?;
                Ok(json!(thread))
            })();
            // A thread whose history did not all land is no import: it goes, and a retry makes it
            // whole.
            let thread = match written {
                Ok(thread) => thread,
                Err(error) => {
                    if let Err(cleanup) = state.store.lock().discard_unfinished_import(id, path) {
                        warn!(%cleanup, thread = id, "discarding an unfinished import");
                    }
                    return Err(error);
                }
            };
            for viewed in &imported_images {
                crate::agent::record_viewed_image(core, id, viewed)?;
            }
            crate::git::observe_head(core, id).await;
            json!(thread)
        }
        "board" => {
            let posted = state.store.lock().board(
                id,
                serde_json::from_value(input).context("Invalid board request")?,
            )?;
            crate::needs_human::emit(core)?;
            posted
        }
        "resolve_need" => {
            let resolved = state.store.lock().resolve_need(
                id,
                serde_json::from_value(input).context("Invalid resolve_need request")?,
            )?;
            crate::needs_human::emit(core)?;
            resolved
        }
        "resolved_decisions" => {
            let run_core = core.clone();
            let thread_id = id.to_owned();
            let brief = input["brief"].as_str().map(str::to_owned);
            let peer_ctx = peer_policy.map(|(a, p)| (a.clone(), p.clone()));
            let (decisions, captured) = tokio::task::spawn_blocking(move || {
                crate::needs_human::reconcile(&run_core)?;
                let reader = run_core.state.reader.lock();
                let _snapshot = read_snapshot(&reader.conn)?;
                let captured = match &peer_ctx {
                    Some((pa, pp)) => {
                        let (w, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
                        if !thread_id.is_empty() && w.contains(&thread_id) {
                            bail!("Peer does not support all flags on thread {thread_id}");
                        }
                        Some(w)
                    }
                    None => None,
                };
                let mut decisions = reader.resolved_decisions(&thread_id, brief.as_deref())?;
                if let Some(ref w) = captured
                    && !w.is_empty()
                {
                    let withheld_pr_keys = reader.withheld_pr_url_keys(w)?;
                    decisions.retain(|entry| {
                        !(entry["threadId"]
                            .as_str()
                            .is_some_and(|tid| w.contains(tid))
                            || entry["url"]
                                .as_str()
                                .and_then(|u| u.strip_prefix("thread:"))
                                .is_some_and(|tid| w.contains(tid))
                            || entry["url"]
                                .as_str()
                                .or_else(|| entry["prUrl"].as_str())
                                .or_else(|| entry["declaration"]["url"].as_str())
                                .is_some_and(|u| {
                                    crate::pr_mentions::pr_url_is_withheld_in_keys(
                                        u,
                                        &withheld_pr_keys,
                                    )
                                }))
                    });
                }
                Ok::<_, anyhow::Error>((decisions, captured))
            })
            .await
            .context("Joining resolved_decisions")??;
            if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                *slot = Some(w);
            }
            json!(decisions)
        }
        "ask_question" => {
            let needs = state.store.lock().ask(id, input)?;
            crate::needs_human::emit(core)?;
            crate::notify::input_needed(
                core,
                id,
                needs.first().and_then(|need| need["questionId"].as_str()),
            );
            json!({"needs":needs,"status":"posted","instruction":"Posted to Needs you; this thread is not paused. Keep working. Park only the work that waits on these answers and note it in the scratchpad; when nothing else remains, end your turn. Each answer arrives later as a human message."})
        }
        "answer_question" if agent => {
            if state.store.lock().is_running_external_team_turn(id)? {
                bail!("External team turns cannot read or answer another thread's questions");
            }
            let action: crate::questions::AnswerQuestion =
                serde_json::from_value(input).context("Invalid delegated question request")?;
            match action {
                crate::questions::AnswerQuestion::Read { thread } => {
                    let store = state.store.lock();
                    let target = store.thread(&thread)?;
                    json!({"thread": target.id, "title": target.title, "question": store.pending_question(&thread)?, "needsHuman": store.needs_human(Some(&thread))?})
                }
                crate::questions::AnswerQuestion::Answer {
                    thread,
                    id: question,
                    answers,
                } => {
                    // A replica's question is answered where its thread runs.
                    // An owner from before `link::PEER_ANSWER` is never sent
                    // the call: the link refuses it, and the question stays.
                    match crate::peers::owner(core, &thread) {
                        crate::peers::Owner::Peer(host) => {
                            crate::peers::forward(
                                core,
                                &host,
                                crate::session::Request::PeerAnswer {
                                    caller: id.to_owned(),
                                    thread_id: thread.clone(),
                                    id: question.clone(),
                                    answers,
                                },
                            )
                            .await?;
                        }
                        crate::peers::Owner::Here | crate::peers::Owner::Unknown => {
                            let epochs = state.agent.epochs(&thread);
                            crate::queue::answer_question(
                                core,
                                &thread,
                                &question,
                                answers,
                                Some(id),
                                epochs,
                            )?;
                        }
                    }
                    json!({"thread":thread,"id":question,"answeredBy":id,"status":"answered"})
                }
            }
        }
        "answer_question" => {
            let epochs = state.agent.epochs(id);
            #[cfg(test)]
            crate::action::action_pause::at(id, "sampled").await;
            crate::queue::answer_noted(
                core,
                id,
                required(&input, "id")?,
                serde_json::from_value(input["answers"].clone())
                    .context("Invalid question answers")?,
                input["note"].as_str().map(str::to_owned),
                None,
                epochs,
            )?;
            Value::Null
        }
        "dismiss_question" => {
            let epochs = state.agent.epochs(id);
            #[cfg(test)]
            crate::action::action_pause::at(id, "sampled").await;
            crate::queue::dismiss_question(core, id, required(&input, "id")?, epochs)?;
            Value::Null
        }
        "commit" => {
            let committed = crate::git::commit(core, id, &input).await?;
            if let Ok(Some(thread)) = state.reader.lock().find_thread(id) {
                state.workspace_cache.invalidate(&thread.cwd);
            }
            committed
        }
        // Reached only if the gate let an undeclared name through
        // (`replay_tests`).
        #[cfg(test)]
        "review_undeclared_workflow" => json!("dispatched"),
        "thread_diff" => crate::thread_diff::of_thread(core, id).await?,
        "thread_prs" => {
            let limit = input["limit"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(crate::pr_mentions::DEFAULT_LIMIT);
            let listed: Option<Vec<String>> = input["listed"].as_array().map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            });
            let bound_owned = input["boundOwned"].as_bool().unwrap_or(false);
            let include_not_pr = input["includeNotPr"].as_bool().unwrap_or(false);
            let run_core = core.clone();
            let thread_id = id.to_owned();
            let peer_ctx = peer_policy.map(|(a, p)| (a.clone(), p.clone()));
            let (reply, captured) = tokio::task::spawn_blocking(move || {
                let reader = run_core.state.reader.lock();
                let _snapshot = read_snapshot(&reader.conn)?;
                let captured = match &peer_ctx {
                    Some((pa, pp)) => {
                        let (w, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
                        if !thread_id.is_empty() && w.contains(&thread_id) {
                            bail!("Peer does not support all flags on thread {thread_id}");
                        }
                        Some(w)
                    }
                    None => None,
                };
                let repo_url = crate::repo_urls::for_thread(&run_core, &reader, &thread_id)?;
                let empty = std::collections::HashSet::new();
                let reply = reader.thread_prs_with_context_for_peer(
                    &thread_id,
                    limit,
                    repo_url,
                    listed.as_deref(),
                    captured.as_ref().unwrap_or(&empty),
                    bound_owned,
                    include_not_pr,
                )?;
                Ok::<_, anyhow::Error>((reply, captured))
            })
            .await
            .context("Reading thread pull requests")??;
            if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                *slot = Some(w);
            }
            serde_json::to_value(reply)?
        }
        "thread_answers" => {
            let limit = input["limit"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(crate::thread_answers::DEFAULT_LIMIT);
            let before_seq = input["beforeSeq"].as_i64();
            let (reply, captured) =
                crate::thread_answers::read(core, id, limit, before_seq, peer_policy).await?;
            if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                *slot = Some(w);
            }
            serde_json::to_value(reply)?
        }
        "set_answer_acks" => crate::thread_answers::set_acks(core, id, input).await?,
        "ui" => {
            let action: crate::action::AgentAction =
                serde_json::from_value(input.clone()).context("invalid ui action")?;
            Box::pin(crate::action::dispatch(
                core,
                crate::action::Actor::Agent(id.to_owned()),
                action.into_action(id.to_owned()),
            ))
            .await?
        }
        "create_plan" => {
            let plan = state
                .store
                .lock()
                .with_journal_actor(actor, |store| store.create_plan(id, input.clone()))?;
            core.emit("river-pilot-open-document", id)?;
            plan_result(plan, agent)
        }
        "create_brief" => plan_result(
            state
                .store
                .lock()
                .with_journal_actor(actor, |store| store.create_brief(id, input.clone()))?,
            agent,
        ),
        "update_brief" => {
            let (brief, edit_image_refs) =
                state.store.lock().with_journal_actor(actor, |store| {
                    store.update_brief_with_image_refs(id, input.clone())
                })?;
            if peer_policy.is_none() && (agent || !shared_client) && !edit_image_refs.is_empty() {
                crate::markdown_images::capture_refs(core, id, edit_image_refs).await;
            }
            if let Some(artifact_id) = brief["id"].as_str() {
                crate::artifact_shares::on_artifact_updated(
                    core,
                    id,
                    crate::artifact_shares::ShareTargetKind::Brief,
                    artifact_id,
                );
            }
            plan_result(brief, agent)
        }
        "set_brief_state" => state.store.lock().set_brief_state(id, input)?,
        "set_brief_states" => crate::briefs::set_states(core, input).await?,
        "read_brief" => crate::briefs::read_for(core, agent.then_some(id), input).await?,
        "export_artifact" => {
            let (path, text) = state
                .store
                .lock()
                .artifact_export(id, required(&input, "id")?)?;
            let path = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
                fs_err::create_dir_all(path.parent().context("Document export has no directory")?)?;
                crate::records::atomic_write(&path, &text)?;
                Ok(river_pilot_installer::ipc::strip_windows_verbatim(
                    fs_err::canonicalize(&path).context("Resolving exported document path")?,
                ))
            })
            .await
            .context("Exporting document as Markdown")??;
            json!(path)
        }
        "plan" if input["local"] == true => {
            let reader = state.reader.lock();
            let _snapshot = read_snapshot(&reader.conn)?;
            let plan = reader.plan(required(&input, "id")?)?;
            if input["restrictedRead"] == true && !plan.is_null() {
                let Some(thread_id) = plan["threadId"].as_str() else {
                    bail!("Artifact is missing its owning thread");
                };
                let Some(thread) = reader.find_thread(thread_id)? else {
                    bail!("Artifact's owning thread {thread_id} is unavailable");
                };
                crate::modules::allow_restricted_flags_for_host(&core.state.host, &thread.flags)?;
            }
            plan
        }
        "plan" => {
            crate::peer_reads::plan_hinted(
                core,
                required(&input, "id")?,
                input["threadId"].as_str(),
                crate::peer_reads::READ_BOUND,
            )
            .await?
        }
        "plans" if input["local"] == true && input["summaries"] == true => {
            let reader = state.reader.lock();
            let _snapshot = read_snapshot(&reader.conn)?;
            let mut index = reader.plan_summaries()?;
            if input["restrictedRead"] == true {
                filter_restricted_plan_index(&reader, &mut index)?;
            }
            index
        }
        "plans" if input["local"] == true => {
            let reader = state.reader.lock();
            let _snapshot = read_snapshot(&reader.conn)?;
            let mut index = reader.plans()?;
            if input["restrictedRead"] == true {
                filter_restricted_plan_index(&reader, &mut index)?;
            }
            index
        }
        "plans" => {
            let summaries = input["summaries"] == true;
            let mut plans =
                crate::peer_reads::plans(core, crate::peer_reads::READ_BOUND, summaries).await?;
            // The window shows every thread and warp this store has: rows plus snapshot replicas.
            if summaries && let Some(index) = plans.as_object_mut() {
                index.remove("threads");
                index.remove("warps");
            }
            crate::reply_delta::reply(plans, input["since"].as_str(), INDEX_ROWS, &[])
        }
        "pr_index" => {
            let (reply, captured) =
                crate::records::pr_index_for_workflow(core, &input, peer_policy).await?;
            if let (Some(slot), Some(w)) = (snapshot_withheld, captured) {
                *slot = Some(w);
            }
            reply
        }
        "update_plan" => {
            let plan = state
                .store
                .lock()
                .with_journal_actor(actor, |store| store.update_plan(id, input.clone()))?;
            if let Some(artifact_id) = plan["id"].as_str() {
                crate::artifact_shares::on_artifact_updated(
                    core,
                    id,
                    crate::artifact_shares::ShareTargetKind::Plan,
                    artifact_id,
                );
            }
            plan_result(plan, agent)
        }
        "update_note" => {
            if agent {
                bail!("Only the user can edit saved notes");
            }
            let saved = state.store.lock().update_note(id, &input)?;
            if saved["kind"] == "brief"
                && let Some(artifact_id) = saved["id"].as_str()
            {
                crate::artifact_shares::on_artifact_updated(
                    core,
                    id,
                    crate::artifact_shares::ShareTargetKind::Brief,
                    artifact_id,
                );
            }
            saved
        }
        "trash_plan" | "restore_plan" => {
            if agent {
                bail!("Only the user can move a plan to or from Trash");
            }
            let plan_id = required(&input, "id")?;
            let saved = state.store.lock().set_plan_trashed(
                id,
                plan_id,
                input["revision"]
                    .as_u64()
                    .context("Plan revision is required")?,
                operation == "trash_plan",
            )?;
            if operation == "trash_plan" {
                crate::artifact_shares::revoke_target_shares(
                    core,
                    crate::artifact_shares::ShareTargetKind::Plan,
                    plan_id,
                )?;
            }
            saved
        }
        "build_plan" => {
            let epochs = state.agent.epochs(id);
            #[cfg(test)]
            crate::action::action_pause::at(id, "sampled").await;
            crate::queue::build_plan(
                core,
                id,
                required(&input, "id")?,
                input["revision"]
                    .as_u64()
                    .context("Plan revision is required")?,
                epochs,
                !agent,
            )?;
            json!({})
        }
        "milestone" => state
            .store
            .lock()
            .with_journal_actor(actor, |store| store.record_milestone(id, &input))?,
        "revisions" => json!(state.store.lock().revisions(id, required(&input, "id")?)?),
        "export" => {
            crate::fork::ensure_no_trace_persisted(core, id)?;
            let core = core.clone();
            let id = id.to_owned();
            tokio::task::spawn_blocking(move || core.state.archiver.lock().export_thread(&id))
                .await
                .context("Exporting thread archive")??
        }
        "analytics" => {
            let query: crate::analytics::Query =
                serde_json::from_value(input.clone()).context("Invalid analytics query")?;
            let root = state.root.clone();
            let host = state.host.clone();
            let (quota, resolver) = {
                let config = state.config.lock();
                (
                    crate::analytics::Quota {
                        used: state.web_search.used_today().into(),
                        limit: config.web_search.daily_limit.into(),
                    },
                    crate::analytics::ProviderResolver::from_providers(&config.providers),
                )
            };
            let own = {
                let (host, query) = (host.clone(), query.clone());
                let lock = state.store.lock().lock();
                tokio::task::spawn_blocking(move || {
                    crate::analytics::read_holding(
                        &root,
                        lock,
                        &host,
                        &query,
                        chrono::Utc::now(),
                        quota,
                        &resolver,
                    )
                })
            };
            let peers = if query.hosts {
                state.peers.all()
            } else {
                Vec::new()
            };
            let (own, answers) = tokio::join!(
                own,
                crate::analytics::ask_peers(&input, peers, crate::status_board::PEER_BOUND)
            );
            let own = own.context("Reading analytics")??;
            if query.hosts {
                let mut answers = answers;
                answers.extend(state.peers.unlinked().into_iter().map(|name| {
                    let error = anyhow::anyhow!("{name} is not connected");
                    (name.clone(), name, Err(error))
                }));
                json!(crate::analytics::combine(
                    own,
                    crate::analytics::HostPart {
                        host,
                        name: crate::remote_control::computer_name(),
                        included: true,
                        reason: None,
                    },
                    answers,
                ))
            } else {
                json!(own)
            }
        }
        "status_activity" => {
            let mut query: crate::status_board::Query =
                serde_json::from_value(input.clone()).context("Invalid status board query")?;
            if query.today.is_none() {
                query.today = Some(crate::status_board::local_day()?);
            }
            let (host, replica_hosts) = {
                let store = state.store.lock();
                let hosts: Vec<String> = store.replicas.lock().values().cloned().collect();
                (store.host.clone(), hosts)
            };
            let fan_out = query.hosts && !query.local;
            let peers = if fan_out {
                state.peers.all()
            } else {
                Vec::new()
            };
            let absent = if fan_out {
                crate::status_board::unlinked(replica_hosts, &peers)
            } else {
                Vec::new()
            };
            let own = {
                let root = state.root.clone();
                let mut query = query.clone();
                if let Some(before) = crate::status_board::host_before(&query, &host) {
                    query.before = Some(before);
                }
                let lock = state.store.lock().lock();
                tokio::task::spawn_blocking(move || {
                    crate::status_board::read_holding(&root, lock, &host, &query)
                })
            };
            let open: Vec<String> = crate::store::rows(
                &state.reader.lock().conn,
                "SELECT json_quote(json_extract(body,'$.url')) FROM prs WHERE json_extract(body,'$.state')='OPEN'",
                [],
            )?
            .into_iter()
            .filter_map(|url| url.as_str().map(str::to_owned))
            .collect();
            let (own, answers) = tokio::join!(
                own,
                crate::status_board::ask_peers_settling(
                    &query,
                    open,
                    peers,
                    crate::status_board::PEER_BOUND
                )
            );
            let own = own.context("Reading status board activity")??;
            if fan_out {
                crate::status_board::merge(own, answers, absent, &query)
            } else {
                own
            }
        }
        "activity" => {
            if agent && state.store.lock().is_running_external_team_turn(id)? {
                bail!("External team turns cannot read cross-thread activity");
            }
            let from = required(&input, "from")?.to_owned();
            let to = required(&input, "to")?.to_owned();
            if !agent && input["local"] == true {
                let reader_state = state.clone();
                return tokio::task::spawn_blocking(move || {
                    let store = reader_state.reader.lock();
                    let _snapshot = read_snapshot(&store.conn)?;
                    let mut report = store.activity_scoped(&from, &to, true)?;
                    let ids: Vec<&str> = report["threads"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|thread| thread["id"].as_str())
                        .collect();
                    let mut statement = store.conn.prepare(
                        "SELECT value,
                            coalesce((SELECT max(seq) FROM items WHERE thread_id=json_each.value),0)
                        FROM json_each(?1)",
                    )?;
                    let mut last_seq = std::collections::HashMap::new();
                    for row in statement.query_map([serde_json::to_string(&ids)?], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })? {
                        let (tid, seq) = row?;
                        last_seq.insert(tid, seq);
                    }
                    let threads: Vec<_> = report["threads"]
                        .as_array()
                        .context("Work log threads missing")?
                        .iter()
                        .map(|thread| {
                            let tid = thread["id"].as_str().unwrap_or_default();
                            json!({
                                "id": thread["id"],
                                "title": thread["title"],
                                "cwd": thread["cwd"],
                                "placement": thread["placement"],
                                "warp": thread["warp"],
                                "host": thread["host"],
                                "ownHost": false,
                                "conversation": thread["published"].is_object(),
                                "lastSeq": last_seq.get(tid).copied().unwrap_or(0),
                            })
                        })
                        .collect();
                    report["threads"] = json!(threads);
                    Ok(report)
                })
                .await
                .context("Joining local activity read")?;
            }
            let local_state = state.clone();
            let from_local = from.clone();
            let to_local = to.clone();
            let local_task = tokio::task::spawn_blocking(move || {
                let store = local_state.reader.lock();
                let _snapshot = read_snapshot(&store.conn)?;
                let report = store.activity(&from_local, &to_local)?;
                let mut last_seq = std::collections::HashMap::new();
                let mut complete = std::collections::HashSet::new();
                let mut all_thread_hosts = std::collections::HashMap::new();
                if agent {
                    let mut host_stmt = store.conn.prepare(
                        "SELECT id, coalesce(json_extract(body,'$.host'),'') FROM threads",
                    )?;
                    for row in host_stmt.query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })? {
                        let (tid, host) = row?;
                        all_thread_hosts.insert(tid, host);
                    }
                    let ids: Vec<&str> = report["threads"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|thread| thread["id"].as_str())
                        .collect();
                    let mut statement = store.conn.prepare(
                        "SELECT value,
                            coalesce((SELECT max(seq) FROM items WHERE thread_id=json_each.value),0),
                            EXISTS(SELECT 1 FROM replica_complete WHERE thread_id=json_each.value)
                        FROM json_each(?1)",
                    )?;
                    for row in statement.query_map([serde_json::to_string(&ids)?], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, bool>(2)?,
                        ))
                    })? {
                        let (tid, seq, replica_complete) = row?;
                        if replica_complete {
                            complete.insert(tid.clone());
                        }
                        last_seq.insert(tid, seq);
                    }
                }
                Ok::<_, anyhow::Error>((
                    report,
                    last_seq,
                    complete,
                    all_thread_hosts,
                    store.host.clone(),
                ))
            });
            let peers: Vec<_> = state
                .peers
                .all()
                .into_iter()
                .filter(|peer| !peer.is_shared())
                .collect();
            let remote_task = async {
                if !agent {
                    return Vec::new();
                }
                futures_util::future::join_all(peers.iter().map(|peer| {
                    let peer = peer.clone();
                    let from = from.clone();
                    let to = to.clone();
                    async move {
                        let host = peer.host.clone();
                        if !peer.session.connected() || !peer.runs(crate::link::PEER_AGENT_READS) {
                            return (host, None);
                        }
                        let req = crate::session::Request::Workflow {
                            thread_id: String::new(),
                            operation: "activity".to_owned(),
                            input: Some(json!({"from": from, "to": to, "local": true})),
                        };
                        match tokio::time::timeout(crate::peer_reads::READ_BOUND, peer.call(req))
                            .await
                        {
                            Ok(Ok(answer)) => (host, Some(answer)),
                            _ => (host, None),
                        }
                    }
                }))
                .await
            };
            let (local_res, remote_answers) = tokio::join!(local_task, remote_task);
            let (mut report, last_seq, complete, all_thread_hosts, own_host) =
                local_res.context("Joining activity read")??;
            let answered_hosts: std::collections::HashSet<String> = remote_answers
                .iter()
                .filter_map(|(host, answer)| answer.as_ref().map(|_| host.clone()))
                .collect();
            if agent {
                let mut stale_hosts = std::collections::HashSet::new();
                for peer in &peers {
                    let online = peer.session.connected();
                    let syncing_or_unsynced = !online
                        || (peer.generation.load(std::sync::atomic::Ordering::Relaxed) > 0
                            && !peer.synced());
                    if syncing_or_unsynced {
                        stale_hosts.insert(peer.host.clone());
                    }
                }
                let mut threads: Vec<Value> = report["threads"]
                    .as_array()
                    .context("Work log threads missing")?
                    .iter()
                    .filter(|thread| {
                        thread["host"]
                            .as_str()
                            .is_none_or(|h| !answered_hosts.contains(h))
                    })
                    .map(|thread| {
                        let tid = thread["id"].as_str().unwrap_or_default();
                        let host = thread["host"].as_str().unwrap_or_default();
                        let is_own = host == own_host;
                        let current =
                            is_own || (complete.contains(tid) && !stale_hosts.contains(host));
                        let seq = if current {
                            json!(last_seq.get(tid).copied().unwrap_or(0))
                        } else {
                            Value::Null
                        };
                        json!({
                            "id": thread["id"],
                            "title": thread["title"],
                            "cwd": thread["cwd"],
                            "placement": thread["placement"],
                            "warp": thread["warp"],
                            "host": thread["host"],
                            "ownHost": is_own,
                            "conversation": thread["published"].is_object(),
                            "lastSeq": seq,
                        })
                    })
                    .collect();
                let mut seen_threads: std::collections::HashSet<String> = threads
                    .iter()
                    .filter_map(|t| t["id"].as_str().map(str::to_owned))
                    .collect();
                // Drop already-replicated milestone rows (`outcomes`/`planned`)
                // for hosts that answered live so replicated milestones are not
                // duplicated, while keeping ALL locally recorded journal
                // `merges` (a hub-local delegated child records its PR merge
                // under its top-level parent's `thread_id`, which may be owned
                // by an answering remote host whose own journal lacks that row)
                // and deduplicating remote merges by URL (or host-independent
                // fallback fields when URL is absent) below.
                let from_unanswered = |entry: &Value| {
                    entry["threadId"]
                        .as_str()
                        .and_then(|tid| all_thread_hosts.get(tid))
                        .is_none_or(|h| !answered_hosts.contains(h))
                };
                let mut outcomes: Vec<Value> = report["outcomes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|o| from_unanswered(o))
                    .cloned()
                    .collect();
                let mut merges: Vec<Value> = report["merges"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect();
                let mut planned: Vec<Value> = report["planned"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| from_unanswered(p))
                    .cloned()
                    .collect();
                let mut seen_outcomes: std::collections::HashSet<String> = outcomes
                    .iter()
                    .filter_map(|o| o["id"].as_str().map(str::to_owned))
                    .collect();
                let mut seen_planned: std::collections::HashSet<String> = planned
                    .iter()
                    .filter_map(|p| p["id"].as_str().map(str::to_owned))
                    .collect();
                let merge_fallback_key = |m: &Value| {
                    (
                        m["threadId"].as_str().unwrap_or_default().to_owned(),
                        m["occurredAt"].as_str().unwrap_or_default().to_owned(),
                        m["title"].as_str().unwrap_or_default().to_owned(),
                    )
                };
                let mut seen_merge_urls: std::collections::HashSet<String> = merges
                    .iter()
                    .filter_map(|m| {
                        m["url"]
                            .as_str()
                            .filter(|u| !u.is_empty())
                            .map(str::to_owned)
                    })
                    .collect();
                let mut seen_merge_fallback: std::collections::HashSet<(String, String, String)> =
                    merges
                        .iter()
                        .filter(|m| m["url"].as_str().is_none_or(str::is_empty))
                        .map(&merge_fallback_key)
                        .collect();
                let mut evidence: std::collections::HashSet<String> = outcomes
                    .iter()
                    .filter(|o| o["state"] == "completed")
                    .flat_map(|o| {
                        o["evidence"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                    })
                    .map(str::to_owned)
                    .collect();
                for (host, answer) in remote_answers {
                    let Some(answer) = answer else { continue };
                    let mut peer_threads = std::collections::HashSet::new();
                    if let Some(remote_threads) = answer["threads"].as_array() {
                        for t in remote_threads {
                            let Some(tid) = t["id"].as_str() else {
                                continue;
                            };
                            if t["host"].as_str() != Some(host.as_str()) {
                                continue;
                            }
                            if all_thread_hosts
                                .get(tid)
                                .is_some_and(|known| known != &host && !known.is_empty())
                            {
                                continue;
                            }
                            if !seen_threads.insert(tid.to_owned()) {
                                continue;
                            }
                            peer_threads.insert(tid.to_owned());
                            let mut entry = t.clone();
                            entry["ownHost"] = json!(false);
                            threads.push(entry);
                        }
                    }
                    let owned_by_peer = |tid: &str| {
                        let foreign = all_thread_hosts
                            .get(tid)
                            .is_some_and(|known| known != &host && !known.is_empty());
                        !foreign
                            && (peer_threads.contains(tid)
                                || all_thread_hosts.get(tid) == Some(&host))
                    };
                    let belongs_to_peer = |entry: &Value| {
                        entry["threadId"]
                            .as_str()
                            .filter(|tid| !tid.is_empty())
                            .is_some_and(&owned_by_peer)
                    };
                    let merge_belongs_to_peer = |entry: &Value| {
                        belongs_to_peer(entry)
                            || entry["via"]
                                .as_str()
                                .filter(|via| !via.is_empty())
                                .is_some_and(&owned_by_peer)
                    };
                    if let Some(remote_outcomes) = answer["outcomes"].as_array() {
                        for o in remote_outcomes {
                            if !belongs_to_peer(o) {
                                continue;
                            }
                            if let Some(oid) = o["id"].as_str()
                                && !seen_outcomes.insert(oid.to_owned())
                            {
                                continue;
                            }
                            if o["state"] == "completed" {
                                for r in o["evidence"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(Value::as_str)
                                {
                                    evidence.insert(r.to_owned());
                                }
                            }
                            outcomes.push(o.clone());
                        }
                    }
                    if let Some(remote_merges) = answer["merges"].as_array() {
                        for m in remote_merges {
                            if !merge_belongs_to_peer(m) {
                                continue;
                            }
                            if let Some(url) = m["url"].as_str().filter(|u| !u.is_empty()) {
                                if !seen_merge_urls.insert(url.to_owned()) {
                                    continue;
                                }
                            } else if !seen_merge_fallback.insert(merge_fallback_key(m)) {
                                continue;
                            }
                            merges.push(m.clone());
                        }
                    }
                    if let Some(remote_planned) = answer["planned"].as_array() {
                        for p in remote_planned {
                            if !belongs_to_peer(p) {
                                continue;
                            }
                            if let Some(pid) = p["id"].as_str()
                                && !seen_planned.insert(pid.to_owned())
                            {
                                continue;
                            }
                            planned.push(p.clone());
                        }
                    }
                }
                merges.retain(|m| !evidence.contains(m["url"].as_str().unwrap_or_default()));
                outcomes.sort_by(|a, b| {
                    b["occurredAt"]
                        .as_str()
                        .unwrap_or_default()
                        .cmp(a["occurredAt"].as_str().unwrap_or_default())
                });
                merges.sort_by(|a, b| {
                    b["occurredAt"]
                        .as_str()
                        .unwrap_or_default()
                        .cmp(a["occurredAt"].as_str().unwrap_or_default())
                });
                planned.sort_by(|a, b| {
                    b["at"]
                        .as_str()
                        .unwrap_or_default()
                        .cmp(a["at"].as_str().unwrap_or_default())
                });
                report["outcomes"] = json!(outcomes);
                report["merges"] = json!(merges);
                report["planned"] = json!(planned);
                report["threads"] = json!(threads);
            }
            let delegate = if agent {
                let reader_state = state.clone();
                let caller_id = id.to_owned();
                tokio::task::spawn_blocking(move || {
                    Ok::<_, anyhow::Error>(reader_state.reader.lock().thread(&caller_id)?.delegate)
                })
                .await
                .context("Checking delegate flag")??
            } else {
                false
            };
            if delegate {
                report["plans"] = active_plans(
                    &crate::peer_reads::plans(core, crate::peer_reads::READ_BOUND, true).await?,
                );
            }
            report
        }
        "switch_workspace" => {
            if !agent {
                bail!("Use bind to change an idle thread's workspace");
            }
            let path = input["cwd"]
                .as_str()
                .filter(|c| !c.is_empty())
                .context("cwd is required")?
                .to_owned();
            if !Path::new(&path).is_absolute() {
                bail!("Workspace path must be absolute: {path}");
            }
            let (thread, workspace) =
                bind_existing_workspace(&state.store, &state.root, id, &path, true).await?;
            state.workspace_cache.invalidate(&path);
            state.workspace_cache.invalidate(&workspace.cwd);
            crate::git::observe_head(core, id).await;
            json!({ "thread": thread, "workspace": workspace })
        }
        "workspace" | "bind" => {
            if operation == "bind" {
                let thread = crate::worktree_cleanup::with_intent(id, || {
                    begin_binding(&mut state.store.lock(), &state.root, id, &input)
                })?;
                state.workspace_cache.invalidate(&thread.cwd);
                if let Some(cwd) = input["cwd"].as_str() {
                    state.workspace_cache.invalidate(cwd);
                }
                spawn_setup(core.clone(), id.to_owned())?;
                json!(thread)
            } else {
                let (thread, setup_workspace) = {
                    let reader = state.reader.lock();
                    let thread = reader.thread(id)?;
                    let setup_workspace = if thread.setup.is_some() {
                        Some(
                            crate::store::rows(
                                &reader.conn,
                                "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
                                [id],
                            )?
                            .pop()
                            .unwrap_or(Value::Null),
                        )
                    } else {
                        None
                    };
                    (thread, setup_workspace)
                };
                if let Some(current) = setup_workspace {
                    return Ok(current);
                }
                if let Some(remote) = &thread.remote {
                    bail!(
                        "Thread {id} ran on {remote} over ssh in an earlier River Pilot; its workspace is not refreshed from this machine until it is rebound"
                    );
                }
                let force = input["force"].as_bool().unwrap_or(false);
                let mut workspace = inspect_workspace_cached(core, id, &thread.cwd, force).await?;

                // Fast path under reader lock: skip taking the exclusive write
                // lock and writing `UPDATE workspaces` when the observed
                // `(cwd, repository, branch, head, dirty, remote)` is unchanged.
                let unchanged_reply = {
                    let reader = state.reader.lock();
                    reader.writable(id)?;
                    let current = reader.thread(id)?;
                    if current.cwd != workspace.cwd {
                        workspace.observed_at = reader.now()?;
                        return Ok(json!(workspace));
                    }
                    let previous = crate::store::rows(
                        &reader.conn,
                        "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
                        [id],
                    )?
                    .pop();
                    previous.filter(|old| workspace_state_matches(old, &workspace))
                };
                if let Some(unchanged) = unchanged_reply {
                    return Ok(unchanged);
                }

                let store = state.store.lock();
                store.writable(id)?;
                workspace.observed_at = store.now()?;
                let current = store.thread(id)?;
                if current.cwd != workspace.cwd {
                    return Ok(json!(workspace));
                }
                let previous = crate::store::rows(
                    &store.conn,
                    "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
                    [id],
                )?
                .pop();
                if let Some(old) = previous.as_ref()
                    && workspace_state_matches(old, &workspace)
                {
                    return Ok(old.clone());
                }
                if previous.as_ref().is_some_and(|old| {
                    !old["repository"].is_null()
                        && (old["head"] != json!(workspace.head)
                            || old["branch"] != json!(workspace.branch))
                }) {
                    store.conn.execute(
                        "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'git',?2,?3)",
                        rusqlite::params![
                            id,
                            format!(
                                "Git: {} at {}",
                                workspace.branch.as_deref().unwrap_or("detached"),
                                workspace.head.as_deref().unwrap_or("unborn")
                            ),
                            serde_json::to_string(&workspace)?
                        ],
                    )?;
                }
                store.conn.execute(
                    "UPDATE workspaces SET body=?2 WHERE id=(SELECT MAX(id) FROM workspaces WHERE thread_id=?1)",
                    rusqlite::params![id, serde_json::to_string(&workspace)?],
                )?;
                json!(workspace)
            }
        }
        "create" => {
            let no_creator = input["creator"].as_str().is_none();
            let human = !agent && no_creator && input["humanCreated"] == true;
            let p = peer_policy.map(|(a, _)| a);
            let auth = warp_auth(core, agent || !no_creator, shared_client, human, p);
            create_thread(core, id, input, agent, human, &auth, |_| Ok(())).await?
        }
        "attach_pr" => {
            let (_, cwd) = gh_place(core, id).await?;
            let url = required(&input, "url")?;
            let pr = read_pr(&cwd, url, PR_STATUS_MAX_AGE)
                .await
                .inspect_err(|_| crate::github_cli::blocked(core))?;
            let saved = {
                let mut store = state.store.lock();
                if let Some((peer_actor, policy)) = peer_policy {
                    let changed = store.flagged_deletions_since(
                        &state.host,
                        watermark_deletion_seq,
                        |flags| policy.require_thread_flags(peer_actor, flags).is_err(),
                    )?;
                    if !changed.is_empty() {
                        bail!("Peer thread privacy changed while attaching pull request");
                    }
                    let (withheld, _) =
                        crate::session::peer_withheld_threads(&store, peer_actor, policy)?;
                    if store.pr_url_is_withheld(url, &withheld)? {
                        bail!("Peer does not support all flags on this pull request");
                    }
                }
                store.save_pr(id, pr)?
            };
            if let Some(owner) = saved["threadId"].as_str().filter(|owner| *owner != id) {
                core.emit("river-pilot-changed", owner)?;
            }
            let threads = state.store.lock().pr_threads(required(&saved, "id")?)?;
            crate::waiting::refresh(core, &threads)?;
            saved
        }
        "detach_pr" => {
            let url = required(&input, "url")?;
            crate::pr::parse_url(url)?;
            let (detached, owner, threads) = {
                let mut store = state.store.lock();
                let threads = store.pr_threads(url)?;
                let detached = store.with_journal_actor(actor, |store| store.detach_pr(id, url))?;
                (detached, store.pr_owner(id)?, threads)
            };
            crate::waiting::refresh(core, &threads)?;
            if owner != id {
                core.emit("river-pilot-changed", &owner)?;
            }
            json!({"url": url, "detached": detached})
        }
        "pr_preview" => {
            // What a PR link in the chat or the PRs pane shows. Reads the separate
            // `pr_preview_cache` first so terminal/cached previews cost no GitHub API
            // calls; on a miss it joins the shared poll and records nothing in `prs`.
            let url = required(&input, "url")?;
            let force = input["force"].as_bool().unwrap_or(false);
            let classify_not_pr = input["classifyNotPr"].as_bool().unwrap_or(false);
            crate::pr_mentions::preview_with_cache(core, url, force, classify_not_pr).await?
        }
        "github_repositories" => {
            let owner = crate::github_repositories::owner(required(&input, "owner")?)?;
            let cwd = state.root.to_string_lossy().into_owned();
            json!({"repositories": crate::github_repositories::list(&cwd, owner).await?})
        }
        "github_commits" => {
            let repository = required(&input, "repository")?;
            let shas: Vec<String> = serde_json::from_value(input["shas"].clone())
                .context("shas: a list of commit SHAs")?;
            let cwd = state.root.to_string_lossy().into_owned();
            json!({"commits": crate::github_commits::resolve(&cwd, repository, &shas).await?})
        }
        "pr_status" => {
            let url = resolve_pr(core, id, &input, peer_policy).await?;
            if let Some(slot) = resolved_pr_url {
                *slot = Some(url.clone());
            }
            let (_, cwd) = gh_place(core, id).await?;
            let current = crate::pr_poller::pollers()
                .current(&cwd, &url, PR_STATUS_MAX_AGE)
                .await
                .inspect_err(|error| record_pr_failure(core, id, &url, &format!("{error:#}")))?;
            record_pr_status(core, id, &url, &current)?;
            if agent {
                crate::pr_poller::pollers().remember_returned(id, &url, current.snapshot.clone());
            }
            json!({"summary": current.summary(), "pr": current.snapshot.as_ref()})
        }
        "watch_pr" => {
            let url = resolve_pr(core, id, &input, peer_policy).await?;
            if let Some(slot) = resolved_pr_url {
                *slot = Some(url.clone());
            }
            let (_, cwd) = gh_place(core, id).await?;
            let until: Vec<crate::pr::Event> = match input.get("until") {
                Some(Value::Array(items)) if !items.is_empty() => {
                    serde_json::from_value(Value::Array(items.clone()))
                        .context("until: unknown event name")?
                }
                _ => crate::pr::Event::ALL.to_vec(),
            };
            let minutes = input["timeout_minutes"].as_u64().unwrap_or(30).min(360);
            let owner = id.to_owned();
            crate::pr_poller::pollers()
                .watch_for(
                    agent.then_some(id),
                    &cwd,
                    &url,
                    &until,
                    Duration::from_secs(minutes * 60),
                    |snapshot| {
                        if let Err(error) = record_pr(core, &owner, snapshot.record()) {
                            warn!(%error, "recording watched PR state");
                        }
                        let _ = core.emit("river-pilot-changed", &owner);
                    },
                    |error| record_pr_failure(core, &owner, &url, error),
                )
                .await?
        }
        "pr_check_log" => {
            let url = resolve_pr(core, id, &input, peer_policy).await?;
            if let Some(slot) = resolved_pr_url {
                *slot = Some(url.clone());
            }
            let name = required(&input, "check")?;
            let (machine, cwd) = gh_place(core, id).await?;
            let snapshot = crate::pr_poller::pollers()
                .fresh(&cwd, &url, PR_STATUS_MAX_AGE)
                .await?;
            json!({"check": name, "head": snapshot.head, "log": crate::pr::check_log(&machine, &cwd, &snapshot, name).await?})
        }
        "merge_pr" => {
            if peer_policy.is_some() {
                let store = state.store.lock();
                let thread = store.thread(id)?;
                anyhow::ensure!(
                    store.owns(&thread),
                    "Thread {id} does not belong to host {}",
                    state.host
                );
            }
            let url = resolve_pr(core, id, &input, peer_policy).await?;
            if let Some(slot) = resolved_pr_url {
                *slot = Some(url.clone());
            }
            let (machine, cwd) = gh_place(core, id).await?;
            let method = match input["method"].as_str().unwrap_or("squash") {
                "squash" => "--squash",
                "rebase" => "--rebase",
                "merge" => "--merge",
                other => bail!("method must be squash, rebase, or merge, got {other:?}"),
            };
            let snapshot = crate::pr::fetch(&machine, &cwd, &url).await?.snapshot;
            let step = merge_step(&snapshot)?;
            let queued = match step {
                MergeStep::Report(_) => false,
                MergeStep::Merge | MergeStep::Arm => {
                    let (machine_ref, cwd_ref) = (&machine, cwd.as_str());
                    let queued = merge_with(
                        |args| async move {
                            let args: Vec<&str> = args.iter().map(String::as_str).collect();
                            gh_on(machine_ref, &Operation::new(), cwd_ref, &args).await
                        },
                        &snapshot,
                        method,
                        step,
                    )
                    .await?;
                    // Record the provisional GitHub outcome only when a merge/arm step actually
                    // ran (never `MergeStep::Report`), so a transient fetch error afterward never
                    // masks a completed merge as failed.
                    if let Some(slot) = committed_mutation.as_deref_mut() {
                        *slot = Some(json!({ "outcome": provisional_merge_outcome(step, queued) }));
                    }
                    queued
                }
            };
            let read_at = tokio::time::Instant::now();
            let merged = crate::pr::fetch(&machine, &cwd, &url).await?.snapshot;
            crate::pr_poller::pollers().publish(&url, merged.clone(), read_at);
            let outcome = confirm_merge_outcome(&snapshot, &merged, queued, committed_mutation)?;
            record_pr(core, id, merged.record())?;
            let journal = match outcome {
                MergeOutcome::Merged => format!("Merged {url}"),
                MergeOutcome::Queued => format!("Queued {url} on the merge queue"),
                MergeOutcome::Armed => format!("Armed auto-merge on {url}"),
            };
            if step != MergeStep::Report(outcome) {
                state.store.lock().with_journal_actor(actor, |store| {
                    store.journal(
                        id,
                        "merge",
                        &journal,
                        json!({"url": url, "method": method, "outcome": outcome}),
                    )
                })?;
            }
            let summary = merge_summary(outcome, &merged);
            if agent {
                crate::pr_poller::pollers().remember_returned(
                    id,
                    &url,
                    std::sync::Arc::new(merged.clone()),
                );
            }
            json!({"outcome": outcome, "summary": summary, "pr": merged})
        }
        "discover_prs" => {
            let mut discovered = discover_prs(core, id).await?;
            if let Some((pa, pp)) = peer_policy {
                let reader = state.reader.lock();
                let (withheld, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
                let withheld_pr_keys = reader.withheld_pr_url_keys(&withheld)?;
                if let Some(items) = discovered.as_array_mut() {
                    items.retain(|entry| {
                        !entry["url"].as_str().is_some_and(|u| {
                            crate::pr_mentions::pr_url_is_withheld_in_keys(u, &withheld_pr_keys)
                        })
                    });
                }
                if let Some(slot) = snapshot_withheld {
                    *slot = Some(withheld);
                }
            }
            discovered
        }
        "refresh_prs" => {
            let automatic = input["automatic"].as_bool().unwrap_or(false);
            let refreshed = refresh_thread_prs(core, id, automatic, peer_policy).await?;
            let details = details_for_workflow(&state.reader, id, peer_policy, snapshot_withheld);
            if refreshed.is_none() {
                // Another refresh of the thread is under way and announces what it reads.
                return details;
            }
            details?
        }
        "share_providers"
        | "share_list"
        | "share_preview"
        | "share_create"
        | "share_update"
        | "share_set_live_sync"
        | "share_revoke"
        | "share_refresh"
        | "share_forget_removed_provider"
        | "share_byo"
        | crate::tools::SHARE_ARTIFACT => {
            crate::artifact_shares::execute_workflow(
                core,
                id,
                operation,
                input,
                agent,
                shared_client,
                peer_policy,
                snapshot_withheld,
            )
            .await?
        }
        // An agent's own turn only: a linked computer or a shared client is told
        // nothing of this computer's accounts.
        crate::tools::READ_PROVIDERS => {
            if !agent {
                bail!("{operation} is a tool for this computer's own agents");
            }
            let request =
                serde_json::from_value(input).context("Invalid read_providers request")?;
            crate::provider_limits::agent::read(core, crate::provider::presets(), request).await?
        }
        crate::tools::TEAM_SHARE => {
            if shared_client || peer_policy.is_some() {
                bail!("team_share is not available to peers or shared-daemon clients");
            }
            crate::team_sharing::tool::execute_tool(core, id, input).await?
        }
        _ => bail!("Unknown River Pilot operation: {operation}"),
    };
    if ![
        "details",
        crate::tools::STATE,
        crate::tools::READ_PROVIDERS,
        "export_artifact",
        "plan",
        "plans",
        "set_brief_states",
        "read_brief",
        "pr_index",
        "pr_preview",
        "github_repositories",
        "github_commits",
        "revisions",
        "export",
        "activity",
        "analytics",
        "status_activity",
        "discover_prs",
        "import_candidates",
        "projects",
        "project_root",
        "worktrees",
        "worktree_defaults",
        "thread_diff",
        "thread_prs",
        "thread_answers",
        "set_answer_acks",
        "resolved_decisions",
        "share_providers",
        "share_list",
        "share_preview",
        "share_create",
        "share_update",
        "share_set_live_sync",
        "share_revoke",
        "share_refresh",
        "share_forget_removed_provider",
        "share_byo",
        crate::tools::SHARE_ARTIFACT,
        crate::tools::TEAM_SHARE,
    ]
    .contains(&operation)
    {
        announce_change(core, id, operation)?;
    }
    Ok(result)
}

/// The workspace setup and session-import listing operations, in a frame of
/// their own. Unoptimized, the frame that polls `execute_inner` holds every
/// arm's temporaries at once (several copies of a `Thread` for each `?` on
/// one), and an in-process call passed on to a linked computer nests a
/// second one on the same stack.
async fn execute_workspace_setup(
    core: &Core,
    id: &str,
    operation: &str,
    input: Value,
    agent: bool,
) -> Result<Value> {
    let state = &core.state;
    Ok(match operation {
        "create_worktree" => {
            let thread = state.store.lock().thread(id)?;
            crate::legacy::require_local(&thread, "Creating a worktree")?;
            if let Some(setup) = &thread.setup
                && setup.state == SetupState::Preparing
            {
                bail!("Workspace setup is already running for this thread");
            }
            let project = crate::project::root(&Machine, &thread.cwd).await?;
            let (branch, destination) =
                resolve_worktree(state, &project.root, &thread.title, &input).await?;
            if agent {
                let thread =
                    create_agent_worktree(core, id, &project.root, &branch, &destination).await?;
                state.workspace_cache.invalidate(&thread.cwd);
                state.workspace_cache.invalidate(&destination);
                json!({"cwd": thread.cwd, "branch": branch, "instruction": "Your shell commands now run in this worktree."})
            } else {
                begin_worktree(core, id, &project.root, &branch, &destination)?;
                state.workspace_cache.invalidate(&destination);
                json!(state.store.lock().thread(id)?)
            }
        }
        "recreate_worktree" => {
            // A worktree whose branch is gone: a fresh worktree at the same
            // path on a new branch off the default branch, so the thread
            // keeps its folder and the agent can carry on.
            let thread = state.store.lock().thread(id)?;
            crate::legacy::require_local(&thread, "Recreating a worktree")?;
            let intent = fs_err::read_to_string(intent_path(state, id))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .unwrap_or_default();
            let repository = input["repository"]
                .as_str()
                .or_else(|| intent["repository"].as_str())
                .map(str::to_owned)
                .or_else(|| {
                    let store = state.store.lock();
                    crate::store::rows(
                        &store.conn,
                        "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
                        [id],
                    )
                    .ok()?
                    .pop()?["repository"]
                        .as_str()
                        .and_then(crate::project::primary_checkout)
                })
                .context("The thread's repository is not recorded; choose a folder instead")?;
            let destination = input["cwd"]
                .as_str()
                .or_else(|| intent["cwd"].as_str())
                .unwrap_or(&thread.cwd)
                .to_owned();
            let old_branch = input["branch"]
                .as_str()
                .or_else(|| intent["branch"].as_str())
                .unwrap_or("work")
                .to_owned();
            let branch = match input["newBranch"].as_str() {
                Some(name) if !name.trim().is_empty() => name.trim().to_owned(),
                _ => format!("{old_branch}-2"),
            };
            if Path::new(&destination).exists() {
                bail!("{destination} already exists; choose a folder instead");
            }
            {
                let mut store = state.store.lock();
                if store
                    .thread(id)?
                    .setup
                    .as_ref()
                    .is_some_and(|setup| setup.state == SetupState::Preparing)
                {
                    bail!("Workspace setup is already running for this thread");
                }
                store.set_setup(id, None)?;
            }
            begin_worktree(core, id, &repository, &branch, &destination)?;
            if agent {
                let thread = crate::action::await_setup(core, id).await?;
                if let Some(setup) = &thread.setup {
                    bail!("Worktree not created: {}", setup.detail);
                }
                json!({"cwd": thread.cwd, "branch": branch, "instruction": "Your shell commands now run in this fresh worktree off the default branch."})
            } else {
                json!(state.store.lock().thread(id)?)
            }
        }
        "dismiss_setup" => {
            crate::worktree_cleanup::with_intent(id, || -> Result<()> {
                let mut store = state.store.lock();
                if store
                    .thread(id)?
                    .setup
                    .as_ref()
                    .is_some_and(|setup| setup.state == SetupState::Preparing)
                {
                    bail!("Wait for workspace setup to finish before dismissing it");
                }
                store.set_setup(id, None)?;
                remove_intent(&intent_path(state, id))
            })?;
            state.agent.wake_peer(core, id)?;
            json!(state.store.lock().thread(id)?)
        }
        "retry_setup" => {
            if let Some(thread) = crate::worktree_cleanup::claim(core, id)? {
                crate::worktree_cleanup::start_recreation(core, id)?;
                json!(thread)
            } else {
                let retryable = intent_path(state, id).exists();
                let mut store = state.store.lock();
                let thread = store.thread(id)?;
                if thread.setup.is_none() || thread.worktree_removed.is_some() || !retryable {
                    json!(thread)
                } else {
                    if thread
                        .setup
                        .as_ref()
                        .is_some_and(|setup| setup.state == SetupState::Preparing)
                    {
                        bail!("Workspace setup is already running for this thread");
                    }
                    let thread = restart_setup(&mut store, id)?;
                    drop(store);
                    spawn_setup(core.clone(), id.to_owned())?;
                    json!(thread)
                }
            }
        }
        // Without a folder: the newest Claude Code and Codex sessions from every project, for
        // first-run setup. A daemon from before this refuses the request for its missing `cwd`.
        "import_candidates" if input["cwd"].as_str().is_none_or(str::is_empty) => {
            let candidates = tokio::task::spawn_blocking(|| {
                river_pilot_harness::import::discover_recent(
                    &river_pilot_harness::import::Roots::from_env(),
                    RECENT_IMPORTS,
                )
            })
            .await
            .context("listing recent sessions")?;
            json!(candidates)
        }
        "import_candidates" => {
            let cwd = PathBuf::from(required(&input, "cwd")?);
            let database = match std::env::var_os("RIVER_PILOT_CURSOR_STATE_DB") {
                Some(path) => PathBuf::from(path),
                None => core
                    .state
                    .system_config_dir
                    .join("Cursor/User/globalStorage/state.vscdb"),
            };
            let candidates = tokio::task::spawn_blocking(move || {
                let mut candidates = river_pilot_harness::import::discover(
                    &river_pilot_harness::import::Roots::from_env(),
                    &cwd,
                );
                crate::cursor_import::name_sessions(&mut candidates, &database)?;
                Ok::<_, anyhow::Error>(candidates)
            })
            .await
            .context("listing importable sessions")??;
            json!(candidates)
        }
        _ => bail!("Unknown workspace setup operation: {operation}"),
    })
}

fn warp_auth(
    core: &Core,
    blocked: bool,
    shared: bool,
    human: bool,
    peer: Option<&crate::action::Actor>,
) -> crate::team_sharing::WarpWriteAuth {
    use crate::team_sharing::WarpWriteAuth as A;
    let act = peer.or(human.then_some(&crate::action::Actor::User));
    match (!blocked && !shared).then_some(act).flatten() {
        Some(a) => A::for_actor(core, &core.state.reader.lock(), a),
        None => A::unshared_only(),
    }
}

fn advance_if_queued(c: &Core, id: &str, req: &str, ep: crate::agent::Epochs) -> Result<()> {
    let q = crate::queue::QueueState::Queued;
    let wait = c
        .state
        .store
        .lock()
        .queued_message(id, req)
        .is_ok_and(|m| m.state == q);
    crate::queue::emit(c, id)?;
    if wait {
        crate::queue::advance(c, id, None, crate::queue::Delivery::Queue, ep);
    }
    Ok(())
}

pub(crate) async fn create_thread(
    core: &Core,
    id: &str,
    input: Value,
    agent: bool,
    human: bool,
    auth: &crate::team_sharing::WarpWriteAuth,
    post: impl FnOnce(&mut crate::store::Store) -> Result<()>,
) -> Result<Value> {
    let state = &core.state;
    Uuid::parse_str(id).context("invalid new thread ID")?;
    let pressed = state.agent.epochs(id);
    let first_message = if let Some(f) = input.get("firstMessage").filter(|f| !f.is_null()) {
        let att: Vec<crate::model::Attachment> = match f.get("attachments") {
            Some(v) if !v.is_null() => {
                serde_json::from_value(v.clone()).context("Invalid firstMessage attachments")?
            }
            _ => Vec::new(),
        };
        let p = f["prompt"].as_str().unwrap_or_default().to_owned();
        let (req, adv) = (required(f, "request")?.to_owned(), f["advance"] == true);
        anyhow::ensure!(
            !p.trim().is_empty() || !att.is_empty(),
            "A new thread needs a first message"
        );
        Some((p, req, att, adv))
    } else {
        None
    };
    let parse_flags = |v: &[Value], msg: &'static str| -> Result<std::collections::BTreeSet<_>> {
        v.iter()
            .map(|i| i.as_str().map(str::to_owned).context(msg))
            .collect()
    };
    let mut initial_flags = match input.get("flags") {
        Some(Value::Array(items)) => parse_flags(items, "Thread flags must be strings")?,
        Some(Value::Null) | None => Default::default(),
        Some(_) => bail!("Thread flags must be an array of strings"),
    };
    for flag in &initial_flags {
        crate::modules::validate_thread_flag(core, None, flag, true)?;
    }
    if let Some(Value::Array(items)) = input.get("inheritedFlags") {
        let inh = parse_flags(items, "Inherited thread flags must be strings")?;
        crate::modules::require_recognized_flags_for_host(&state.host, &inh)?;
        initial_flags.extend(inh);
    }
    let creator = input["creator"].as_str();
    if let Some(c) = creator
        && let Some(p) = state.store.lock().find_thread(c)?
    {
        initial_flags.extend(crate::modules::inherited_thread_flags(&state.host, &p));
    }
    let existing = state.store.lock().thread(id).ok();
    if let Some(thread) = existing {
        let ok = initial_flags.is_subset(&thread.flags);
        anyhow::ensure!(ok, "Existing thread {id} is missing requested flags");
        let adv = first_message.as_ref().filter(|f| f.3);
        if adv.is_some() {
            let same = thread.warp.as_deref() == input["warp"].as_str();
            let m = format!(
                "Thread {id} was started in another warp; start a new thread instead of reusing its ID"
            );
            anyhow::ensure!(same, "{m}");
        }
        finish_cut_short_creation(core, &thread, &input, agent).await?;
        let thread = state.store.lock().thread(id)?;
        if let Some((prompt, req, att, _)) = adv {
            let mut st = state.store.lock();
            if !crate::remote_control::first_message_sent_with(&st, id, req, prompt, att)? {
                st.enqueue_sent(
                    id,
                    prompt.clone(),
                    Vec::new(),
                    att.clone(),
                    None,
                    Some(req.clone()),
                )?;
            }
            drop(st);
            advance_if_queued(core, id, req, pressed)?;
            let st = state.store.lock();
            return Ok(json!(st.view(&st.thread(id)?)?));
        }
        return Ok(json!(thread));
    }
    let (title, warp) = (required(&input, "title")?, input["warp"].as_str());
    let named = input["fromThread"]
        .as_str()
        .or(input["projectOf"].as_str())
        .map(str::to_owned);
    let no_cwd = input["cwd"].as_str().is_none_or(str::is_empty);
    let parent = match (named, warp) {
        (None, Some(w)) if input["warpProject"] == true && no_cwd => warp_project(core, w)?,
        (named, _) => named,
    };
    let workspace = match parent.as_deref() {
        Some(parent) => {
            let ws = quick_workspace(&state.store.lock(), parent, warp)?;
            let m = format!("starting a thread in the project of thread {parent}");
            Machine.directory(&ws.cwd).await.context(m)?;
            ws
        }
        None => {
            let def = || state.config.lock().default_workspace.clone();
            let cwd = input["cwd"]
                .as_str()
                .filter(|c| !c.is_empty())
                .map_or_else(def, str::to_owned);
            let m1 = || no_folder(crate::instance::own_command());
            anyhow::ensure!(!cwd.is_empty(), m1());
            let path = Machine.directory(&cwd).await?;
            let m2 = "Choose a working folder, not the filesystem root";
            anyhow::ensure!(Path::new(&path).parent().is_some(), "{m2}");
            saved_workspace(&state.store.lock(), &path)?.unwrap_or(Workspace {
                cwd: path,
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            })
        }
    };
    let cwd = workspace.cwd.clone();
    let worktree = if input["newWorktree"] == true {
        let project = crate::project::root(&Machine, &cwd).await?;
        let (branch, dest) = resolve_worktree(state, &project.root, title, &input).await?;
        Some((project.root, branch, dest))
    } else {
        None
    };
    let mut settings = model_settings(state, id, &input).await?;
    let actor = match creator {
        Some(c) => JournalActor::Thread(c.to_owned()),
        None if human => JournalActor::Human,
        None => JournalActor::Unknown,
    };
    let default_code_mode = input["codeMode"]
        .as_bool()
        .unwrap_or_else(|| state.config.lock().code_mode);
    let (mut thread, moved) = {
        let guard = warp.map(|_| crate::team_sharing::rpcs::lock_share_mutations());
        state.store.lock().with_journal_actor(actor, |store| {
            store.atomically("create_thread_tx", |store| {
                if let Some(c) = creator
                    && let Some(p) = store.find_thread(c)?
                {
                    if !human {
                        crate::warp_budgets::check_spawn_destination(store, &p, warp)?;
                    }
                    initial_flags.extend(crate::modules::inherited_thread_flags(&store.host, &p));
                }
                let w_arg = warp.zip(guard.as_ref()).map(|(w, g)| (w, (auth, g)));
                store.create_with_flags_and_warp(id, title, workspace, w_arg, initial_flags)?;
                if human {
                    settings["userModelAt"] = json!(store.now()?);
                }
                if input["untitled"] == true {
                    settings["untitled"] = json!(true);
                }
                if default_code_mode {
                    settings["codeMode"] = json!(true);
                }
                store.patch(settings)?;
                if let Some((p, req, att, _)) = &first_message {
                    let (p, a, r) = (p.clone(), att.clone(), Some(req.clone()));
                    store.enqueue_sent(id, p, Vec::new(), a, None, r)?;
                }
                post(store)?;
                let thread = store.thread(id)?;
                let pos = thread.position;
                let keep = |o: &crate::model::Thread| {
                    o.id == id || (o.placement == Placement::Active && o.position >= pos)
                };
                let moved: Vec<_> = warp
                    .map(|_| {
                        store
                            .threads()
                            .map(|ts| ts.into_iter().filter(keep).collect())
                    })
                    .transpose()?
                    .unwrap_or_default();
                Ok((thread, moved))
            })
        })?
    };
    if !moved.is_empty() {
        crate::warps::emit_threads(core, &moved)?;
    }
    state.store.lock().watch_created(id);
    crate::delegation::flush_watches(core, creator);
    match worktree {
        Some((p, b, d)) => thread = begin_worktree(core, id, &p, &b, &d)?,
        None => {
            let (core, id) = (core.clone(), id.to_owned());
            spawn_owned(&core.clone(), &id.clone(), async move {
                if let Err(err) = refresh_created_workspace(&core, &id, &cwd).await {
                    error!(%id, error = %format!("{err:#}"), "refreshing new thread workspace");
                    let m = format!("Refreshing workspace {cwd} for thread {id}: {err:#}");
                    crate::errors::report(&core, Some(&id), &m);
                }
            });
        }
    }
    if let Some((_, req, _, true)) = &first_message {
        #[cfg(test)]
        crate::action::action_pause::at(id, "phone_created").await;
        advance_if_queued(core, id, req, pressed)?;
        thread = state.store.lock().thread(id)?;
    }
    let mut reply = json!(state.store.lock().view(&thread)?);
    reply[crate::peers::NEW_THREAD] = json!(true);
    Ok(reply)
}

/// Tells windows and peers that `operation` may have changed thread `id`.
pub(crate) fn announce_change(core: &Core, id: &str, operation: &str) -> Result<()> {
    core.emit("river-pilot-changed", id)?;
    crate::needs_human::emit(core)?;
    if matches!(
        operation,
        "create" | "switch_workspace" | "bind" | "workspace"
    ) {
        crate::repo_urls::schedule(core, id);
    }
    let thread = core.state.store.lock().thread(id).ok();
    if let Some(thread) = thread {
        crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
    }
    Ok(())
}

fn workflow_markdown_texts(operation: &str, input: &Value) -> Vec<String> {
    let mut texts = Vec::new();
    let mut push = |value: Option<&str>| {
        if let Some(text) = value
            && crate::markdown_images::has_candidate(text)
        {
            texts.push(text.to_owned());
        }
    };
    match operation {
        "create_brief" | "update_brief" => {
            push(input["text"].as_str());
            push(input["summary"].as_str());
        }
        "update_note" => {
            push(input["plan"].as_str());
            push(input["overview"].as_str());
            push(input["text"].as_str());
            push(input["summary"].as_str());
        }
        "create_plan" | "update_plan" => {
            push(input["overview"].as_str());
            push(input["plan"].as_str());
            if let Some(todos) = input["todos"].as_array() {
                for todo in todos {
                    push(todo["content"].as_str());
                }
            }
        }
        "board" => {
            push(input["context"].as_str());
            push(input["question"].as_str());
            push(input["blocked_on"].as_str());
        }
        "ask_question" => {
            push(input["form"]["title"].as_str());
            push(input["form"]["context"].as_str());
            push(input["form"]["blocked_on"].as_str());
            if let Some(questions) = input["questions"].as_array() {
                for question in questions {
                    push(question["context"].as_str());
                    push(question["question"].as_str());
                    push(question["blocked_on"].as_str());
                }
            }
        }
        _ => {}
    }
    texts
}

fn plan_result(mut plan: Value, agent: bool) -> Value {
    if agent && let Some(fields) = plan.as_object_mut() {
        fields.remove("text");
        fields.remove("html");
    }
    plan
}

/// The branch and folder a request asks for, defaulting from the thread title.
/// Refuses a folder that already exists; git rejects an existing branch later,
/// in the background setup.
async fn resolve_worktree(
    state: &State,
    project: &str,
    title: &str,
    input: &Value,
) -> Result<(String, String)> {
    let settings = state.config.lock().worktrees.clone();
    let defaults = crate::project::defaults(project, title, &settings)?;
    let branch = input["branch"]
        .as_str()
        .filter(|b| !b.trim().is_empty())
        .unwrap_or(&defaults.branch)
        .to_owned();
    let destination = input["destination"]
        .as_str()
        .filter(|d| !d.trim().is_empty())
        .unwrap_or(&defaults.destination)
        .to_owned();
    if Machine.stat(&destination).await?.exists {
        bail!("{destination} already exists; pick another folder or thread name");
    }
    Ok((branch, destination))
}

/// Records the intent to create `branch` at `destination` for the thread and
/// starts the background setup that binds the thread to it once git is done.
/// Creates a worktree an agent asked for and binds the thread to it. A
/// failure returns to the agent as its tool error and leaves the thread's
/// binding, setup state, and journal untouched; only the user's own setup
/// flow (`begin_worktree`) records a failed setup for the interface.
async fn create_agent_worktree(
    core: &Core,
    id: &str,
    project: &str,
    branch: &str,
    destination: &str,
) -> Result<crate::model::Thread> {
    let state = &core.state;
    let generation = state.store.lock().workspace_generation(id)?;
    let check = crate::team_sharing::load_sandboxed_git_check(&state.root, &state.store).await;
    let intent = json!({"cwd": project, "destination": destination, "branch": branch});
    let workspace = setup_worktree_with(
        &Machine,
        &intent,
        state.worktree_timeout.command_limit(),
        Some((&check, Some(id))),
    )
    .await
    .with_context(|| format!("Creating worktree {branch} at {destination}"))?;
    let thread = bind_agent_worktree(&mut state.store.lock(), id, generation, workspace, branch)?;
    crate::team_sharing::refresh_sandboxed_workspaces_for_thread(
        &state.root,
        &state.store,
        &thread,
    );
    crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
    let _ = core.emit("river-pilot-changed", id);
    crate::git::observe_head(core, id).await;
    Ok(thread)
}

/// Binds the thread to an agent's new worktree unless another workspace
/// operation bound it after `generation`, so a slow creation never replaces
/// a newer binding.
pub(crate) fn bind_agent_worktree(
    store: &mut crate::store::Store,
    id: &str,
    generation: i64,
    workspace: Workspace,
    branch: &str,
) -> Result<crate::model::Thread> {
    if store.workspace_generation(id)? != generation {
        let cwd = store.thread(id)?.cwd;
        bail!(
            "Worktree {branch} is ready at {}, but the thread's workspace changed to {cwd} while it was being created, so the thread stays on {cwd}; call switch_workspace to use the worktree",
            workspace.cwd
        );
    }
    let data = serde_json::to_value(&workspace)?;
    let thread = store.switch_workspace(id, workspace)?;
    store.journal(id, "worktree", &format!("Worktree ready on {branch}"), data)?;
    Ok(thread)
}

fn begin_worktree(
    core: &Core,
    id: &str,
    project: &str,
    branch: &str,
    destination: &str,
) -> Result<crate::model::Thread> {
    let intent = json!({
        "requestId": Uuid::new_v4().to_string(),
        "cwd": project,
        "destination": destination,
        "branch": branch,
    });
    begin_setup(
        core,
        id,
        intent,
        &format!("Creating worktree {branch} at {destination}"),
        Setup {
            state: SetupState::Preparing,
            detail: format!("Creating worktree {branch}"),
            reason: None,
        },
    )
}

/// Saves `intent` as thread `id`'s workspace setup, journals `journal`,
/// and sets `setup`: a Preparing one starts the setup worker, a failed one
/// waits for Retry or the thread's next message.
pub(crate) fn begin_setup(
    core: &Core,
    id: &str,
    intent: Value,
    journal: &str,
    setup: Setup,
) -> Result<crate::model::Thread> {
    let state = &core.state;
    let preparing = setup.state == SetupState::Preparing;
    // The only writer of the thread's intent meanwhile (`worktree_cleanup`).
    let thread = crate::worktree_cleanup::with_intent(id, || -> Result<_> {
        let mut store = state.store.lock();
        if store
            .thread(id)?
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Preparing)
        {
            bail!("Workspace setup is already running for this thread");
        }
        fs_err::write(
            intent_path(state, id),
            serde_json::to_string_pretty(&intent)?,
        )?;
        store.journal(id, "worktree", journal, intent)?;
        store.set_setup(id, Some(setup))
    })?;
    if preparing {
        spawn_setup(core.clone(), id.to_owned())?;
    }
    Ok(thread)
}

pub(crate) fn intent_path(state: &State, id: &str) -> PathBuf {
    state.root.join(format!("worktree-{id}.json"))
}

pub(crate) fn begin_binding(
    store: &mut crate::store::Store,
    root: &Path,
    id: &str,
    input: &Value,
) -> Result<crate::model::Thread> {
    let optional = |field: &str| -> Result<Option<&str>> {
        match input.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => {
                Ok(Some(value.as_str()).filter(|value| !value.is_empty()))
            }
            Some(_) => bail!("{field} must be a string"),
        }
    };
    let cwd = optional("cwd")?.context("cwd is required")?;
    if !Path::new(cwd).is_absolute() {
        bail!("Workspace path must be absolute: {cwd}");
    }
    let thread = store.thread(id)?;
    if thread.status.busy()
        || thread.active_turn
        || thread.compacting
        || !thread.running_tools.is_empty()
    {
        bail!("Stop the active turn before changing workspace");
    }
    if thread
        .setup
        .as_ref()
        .is_some_and(|setup| setup.state == SetupState::Preparing)
    {
        bail!("Workspace setup is already running for this thread");
    }
    let intent = json!({
        "operation": "bind",
        "requestId": Uuid::new_v4().to_string(),
        "cwd": cwd,
    });
    crate::records::atomic_write(
        &root.join(format!("worktree-{id}.json")),
        &serde_json::to_string_pretty(&intent)?,
    )?;
    let detail = format!("Preparing workspace {cwd}");
    store.journal(id, "setup", &detail, intent)?;
    store.set_setup(
        id,
        Some(Setup {
            state: SetupState::Preparing,
            detail,
            reason: None,
        }),
    )
}

pub(crate) fn retry_failed_setup(core: &Core, id: &str) -> Result<()> {
    // A worktree cleanup removed: claimed with its intent in place first,
    // so a concurrent retry sees it running and writes nothing.
    if let Some(thread) = crate::worktree_cleanup::claim(core, id)? {
        crate::worktree_cleanup::publish(core, std::slice::from_ref(&thread));
        return crate::worktree_cleanup::start_recreation(core, id);
    }
    let state = &core.state;
    let retryable = intent_path(state, id).exists();
    let mut store = state.store.lock();
    let thread = store.thread(id)?;
    // Not failed, a dormant thread whose recreation another call claimed,
    // or a failure with nothing to retry, whose detail says what to do.
    if !thread
        .setup
        .as_ref()
        .is_some_and(|setup| setup.state == SetupState::Failed)
        || thread.worktree_removed.is_some()
        || !retryable
    {
        return Ok(());
    }
    let thread = restart_setup(&mut store, id)?;
    drop(store);
    spawn_setup(core.clone(), id.to_owned())?;
    crate::warps::emit_threads(core, std::slice::from_ref(&thread))?;
    Ok(())
}

pub(crate) fn restart_setup(
    store: &mut crate::store::Store,
    id: &str,
) -> Result<crate::model::Thread> {
    let mut setup = store
        .thread(id)?
        .setup
        .context("No workspace setup to resume")?;
    setup.state = SetupState::Preparing;
    setup.detail = "Resuming workspace setup".to_owned();
    store.set_setup(id, Some(setup))
}

pub(crate) async fn bind_existing_workspace(
    store: &crate::store_lock::StoreLock,
    root: &Path,
    id: &str,
    path: &str,
    agent: bool,
) -> Result<(crate::model::Thread, Workspace)> {
    let check = crate::team_sharing::load_sandboxed_git_check(root, store).await;
    let workspace =
        inspect_workspace_in_mode(&Machine, &Operation::new(), path, Some((&check, Some(id))))
            .await?;
    let (thread, removed) = {
        let mut store = store.lock();
        let thread = if agent {
            store.switch_workspace(id, workspace.clone())?
        } else {
            store.bind(id, workspace.clone())?
        };
        let removed = remove_intent(&root.join(format!("worktree-{id}.json")));
        (thread, removed)
    };
    crate::team_sharing::refresh_sandboxed_workspaces_for_thread(root, store, &thread);
    removed.context("Workspace binding saved, but removing the old worktree intent failed")?;
    Ok((thread, workspace))
}

fn remove_intent(path: &Path) -> Result<()> {
    match fs_err::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("Removing worktree intent {}", path.display()))
        }
    }
}

/// Resumes durable workspace setups at startup. Each intent is read and
/// handed to its setup under the thread's intent lock, so worktree cleanup's
/// recovery, which may settle the thread and remove its intent meanwhile,
/// never races it (`worktree_cleanup::with_intent`). Returns the threads
/// whose setup it restarted.
pub fn resume_setups(core: &Core) -> Result<Vec<String>> {
    let state = &core.state;
    let mut restarted = Vec::new();
    for entry in fs_err::read_dir(&state.root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name
            .strip_prefix("worktree-")
            .and_then(|s| s.strip_suffix(".json"))
        else {
            continue;
        };
        let resumed = crate::worktree_cleanup::with_intent(id, || -> Result<bool> {
            if !entry.path().exists() {
                return Ok(false);
            }
            let mut store = state.store.lock();
            match store.thread(id) {
                // Parked on a worktree cleanup: its recovery settles it.
                Ok(thread)
                    if !thread.deleted
                        && thread
                            .worktree_removed
                            .as_ref()
                            .is_some_and(|removed| removed.removing) =>
                {
                    Ok(false)
                }
                Ok(thread)
                    if !thread.deleted
                        && thread.setup.is_some()
                        && crate::worktree_cleanup::dormant_note(&thread).is_none() =>
                {
                    restart_setup(&mut store, id)?;
                    drop(store);
                    spawn_setup(core.clone(), id.to_owned())?;
                    Ok(true)
                }
                _ => {
                    fs_err::remove_file(entry.path())?;
                    Ok(false)
                }
            }
        });
        match resumed {
            Ok(true) => restarted.push(id.to_owned()),
            Ok(false) => {}
            Err(error) => {
                error!(error = format!("{error:#}"), thread = %id, "resuming a workspace setup");
                // A record that is no file is the user's to fix: say which.
                if !entry.path().is_file() {
                    crate::errors::startup_problem(core, &entry.path());
                }
            }
        }
    }
    Ok(restarted)
}

pub(crate) fn spawn_setup(core: Core, id: String) -> Result<()> {
    let state = &core.state;
    let thread = state.store.lock().thread(&id)?;
    let path = intent_path(state, &id);
    let input = fs_err::read_to_string(&path)
        .context("Reading workspace setup intent")
        .and_then(|text| {
            serde_json::from_str::<Value>(&text).context("Decoding workspace setup intent")
        });
    spawn_owned(&core.clone(), &id.clone(), async move {
        let check =
            crate::team_sharing::load_sandboxed_git_check(&core.state.root, &core.state.store)
                .await;
        let outcome = match &input {
            Ok(input) => {
                setup(
                    input,
                    core.state.worktree_timeout.command_limit(),
                    Some((&check, Some(&id))),
                )
                .await
            }
            Err(error) => Err(anyhow::anyhow!("{error:#}")),
        };
        let state = &core.state;
        let result = finish_setup(
            &mut state.store.lock(),
            &path,
            &thread,
            input.as_ref().ok(),
            outcome,
        );
        let thread = match result {
            Ok(thread) => {
                if let Some(ref bound) = thread {
                    crate::team_sharing::refresh_sandboxed_workspaces_for_thread(
                        &state.root,
                        &state.store,
                        bound,
                    );
                }
                thread
            }
            Err(error) => {
                error!(%error, "recording workspace setup outcome");
                crate::errors::report(
                    &core,
                    Some(&id),
                    &format!("Recording workspace setup for {id}: {error:#}"),
                );
                let recovered = match state.store.lock().thread(&id) {
                    Ok(thread) => Some(thread),
                    Err(error) => {
                        error!(%error, "reading committed workspace setup outcome");
                        None
                    }
                };
                if let Some(ref bound) = recovered {
                    crate::team_sharing::refresh_sandboxed_workspaces_for_thread(
                        &state.root,
                        &state.store,
                        bound,
                    );
                }
                recovered
            }
        };
        if let Some(thread) = thread {
            let ready = thread.setup.is_none();
            if let Err(error) = crate::warps::emit_threads(&core, std::slice::from_ref(&thread)) {
                error!(%error, "publishing workspace setup outcome");
            }
            let _ = core.emit("river-pilot-changed", &id);
            if ready {
                if let Err(error) = state.agent.wake_peer(&core, &id) {
                    crate::errors::internal(
                        &core,
                        Some(&id),
                        "Resuming peer delivery after workspace setup failed",
                        &error,
                    );
                }
                crate::git::observe_head(&core, &id).await;
            }
        } else {
            debug!(thread = %id, "workspace setup no longer owns binding");
        }
    });
    Ok(())
}

fn flags_from_value(value: &Value) -> std::collections::BTreeSet<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|flag| flag.as_str().map(str::to_owned))
        .collect()
}

pub(crate) fn filter_remote_read_reply(
    store: &crate::store::Store,
    caller: &str,
    target: &str,
    view: crate::records::ThreadView,
    peer_supports_flags: bool,
    reply: &mut Value,
) -> Result<()> {
    if caller.is_empty() {
        return Ok(());
    }
    let readable = crate::modules::readable_threads(store, caller)?;
    let restricted = readable.is_some();
    if restricted {
        crate::modules::allow_thread_read(store, caller, target)?;
        let authoritative_flags = match view {
            crate::records::ThreadView::Records => {
                if peer_supports_flags && !reply["thread"].is_object() {
                    bail!("Remote thread records reply omitted authoritative thread metadata");
                }
                flags_from_value(&reply["thread"]["flags"])
            }
            crate::records::ThreadView::State => {
                if peer_supports_flags && !reply["flags"].is_array() {
                    bail!("Remote thread state reply omitted authoritative thread flags");
                }
                flags_from_value(&reply["flags"])
            }
            crate::records::ThreadView::Transcript => {
                if peer_supports_flags && !reply["threadFlags"].is_array() {
                    bail!("Remote thread transcript reply omitted authoritative thread flags");
                }
                flags_from_value(&reply["threadFlags"])
            }
        };
        crate::modules::allow_restricted_flags_for_host(&store.host, &authoritative_flags)?;
    }
    if let Some(obj) = reply.as_object_mut() {
        obj.remove("threadFlags");
    }
    let can_read = |tid: &str| {
        readable
            .as_ref()
            .is_none_or(|allowed| allowed.contains(tid))
            && (store.find_thread(tid).ok().flatten().is_none()
                || crate::modules::allow_thread_read(store, caller, tid).is_ok())
    };
    let field_ok = |id: Option<&str>| match id {
        Some(id) => can_read(id),
        None => !restricted,
    };
    let decision_ok = |entry: &Value| {
        field_ok(entry["threadId"].as_str())
            && entry["url"]
                .as_str()
                .and_then(|url| url.strip_prefix("thread:"))
                .is_none_or(&can_read)
    };
    match view {
        crate::records::ThreadView::State => {
            let mut filtered = false;
            if let Some(children) = reply["children"].as_array_mut() {
                let before = children.len();
                children.retain(|child| {
                    if !field_ok(child["threadId"].as_str()) {
                        return false;
                    }
                    if restricted {
                        if peer_supports_flags && !child["flags"].is_array() {
                            return false;
                        }
                        let flags = flags_from_value(&child["flags"]);
                        if crate::modules::allow_restricted_flags_for_host(&store.host, &flags)
                            .is_err()
                        {
                            return false;
                        }
                    }
                    true
                });
                filtered |= children.len() != before;
                for child in children.iter_mut() {
                    if let Some(inbox) = child["peerInbox"].as_array_mut() {
                        inbox.retain(|entry| entry["from"].as_str().is_none_or(&can_read));
                    }
                    if let Some(requests) = child["requests"].as_array_mut() {
                        requests
                            .retain(|row| row["caller"]["thread"].as_str().is_none_or(&can_read));
                    }
                    if let Some(queued) = child["queued"].as_array_mut() {
                        queued.retain(|row| row["from"].as_str().is_none_or(&can_read));
                    }
                    if let Some(answers) = child["pendingAnswers"].as_array_mut() {
                        answers.retain(|row| row["from"].as_str().is_none_or(&can_read));
                    }
                }
            }
            if let Some(outgoing) = reply["outgoingRequests"].as_array_mut() {
                let before = outgoing.len();
                outgoing.retain(|row| field_ok(row["threadId"].as_str()));
                filtered |= outgoing.len() != before;
            }
            if let Some(inbox) = reply["peerInbox"].as_array_mut() {
                inbox.retain(|entry| entry["from"].as_str().is_none_or(&can_read));
            }
            if let Some(requests) = reply["requests"].as_array_mut() {
                requests.retain(|row| row["caller"]["thread"].as_str().is_none_or(&can_read));
            }
            if let Some(queued) = reply["queued"].as_array_mut() {
                queued.retain(|row| row["from"].as_str().is_none_or(&can_read));
            }
            if let Some(answers) = reply["pendingAnswers"].as_array_mut() {
                answers.retain(|row| row["from"].as_str().is_none_or(&can_read));
            }
            if filtered || restricted {
                let has_outgoing = reply["outgoingRequests"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty());
                let has_active_child = reply["children"].as_array().is_some_and(|children| {
                    children.iter().any(|child| {
                        matches!(
                            child["delegation"].as_str(),
                            Some("working" | "result_ready")
                        )
                    })
                });
                reply["unresolvedWork"] = json!(has_outgoing || has_active_child);
            }
        }
        crate::records::ThreadView::Records => {
            if let Some(plans) = reply["delegatedPlans"].as_array_mut() {
                plans.retain(|plan| field_ok(plan["threadId"].as_str()));
            }
            if let Some(inbox) = reply["peerInbox"].as_array_mut() {
                inbox.retain(|entry| entry["event"]["from"].as_str().is_none_or(&can_read));
            }
            if let Some(requests) = reply["requests"].as_array_mut() {
                requests.retain(|row| row["caller"]["thread"].as_str().is_none_or(&can_read));
            }
            if let Some(queued) = reply["queued"].as_array_mut() {
                queued.retain(|row| row["from"].as_str().is_none_or(&can_read));
            }
            if let Some(decisions) = reply["humanDecisions"].as_array_mut() {
                decisions.retain(&decision_ok);
            }
            if let Some(completed) = reply["completedNeeds"].as_array_mut() {
                completed.retain(|entry| decision_ok(&entry["declaration"]));
            }
        }
        crate::records::ThreadView::Transcript => {}
    }
    if let Some(needs) = reply["needsHuman"].as_array_mut() {
        needs.retain(&decision_ok);
    }
    if let Some(resolved) = reply["resolvedNeeds"].as_array_mut() {
        resolved.retain(&decision_ok);
    }
    if store.is_running_external_team_turn(caller)? {
        *reply = crate::team_sharing::project_external_read_thread(view, reply);
    }
    Ok(())
}

pub(crate) fn filter_restricted_plan_index(
    reader: &crate::store::Store,
    index: &mut Value,
) -> Result<()> {
    let mut blocked = std::collections::HashSet::new();
    for (id, _, flags) in reader.flagged_threads()? {
        if crate::modules::allow_restricted_flags_for_host(&reader.host, &flags).is_err() {
            blocked.insert(id);
        }
    }
    let thread_allowed = |thread_id: Option<&str>| -> bool {
        let Some(thread_id) = thread_id else {
            return false;
        };
        if blocked.contains(thread_id) {
            return false;
        }
        reader
            .find_thread(thread_id)
            .ok()
            .flatten()
            .is_some_and(|thread| {
                crate::modules::allow_restricted_flags_for_host(&reader.host, &thread.flags).is_ok()
            })
    };
    if let Some(plans) = index["plans"].as_array_mut() {
        plans.retain(|artifact| thread_allowed(artifact["threadId"].as_str()));
    }
    if let Some(threads) = index["threads"].as_array_mut() {
        threads.retain(|thread| thread_allowed(thread["id"].as_str()));
    }
    Ok(())
}

pub(crate) fn finish_setup(
    store: &mut crate::store::Store,
    path: &Path,
    expected: &crate::model::Thread,
    input: Option<&Value>,
    outcome: Result<Workspace>,
) -> Result<Option<crate::model::Thread>> {
    let current = store.thread(&expected.id)?;
    if current.setup != expected.setup
        || current.cwd != expected.cwd
        || !current
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Preparing)
    {
        return Ok(None);
    }
    if let Some(input) = input {
        let saved = match fs_err::read_to_string(path) {
            Ok(text) => serde_json::from_str::<Value>(&text)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if saved != *input {
            return Ok(None);
        }
    }
    let id = &expected.id;
    // A workspace the store refuses to bind, as one in a folder worktree
    // cleanup is removing, fails the setup like any other error, so the
    // thread never stays Preparing with no worker; its intent stays for Retry.
    let outcome = outcome.and_then(|workspace| {
        let data = serde_json::to_value(&workspace)?;
        store.bind_setup(id, workspace)?;
        Ok(data)
    });
    match outcome {
        Ok(data) => {
            let thread = store.set_setup(id, None)?;
            if let Some(branch) = input.and_then(|input| input["branch"].as_str()) {
                store.journal(id, "worktree", &format!("Worktree ready on {branch}"), data)?;
            }
            remove_intent(path)?;
            Ok(Some(thread))
        }
        Err(error) => {
            warn!(error = %format!("{error:#}"), thread = %id, "workspace setup failed");
            store.journal(
                id,
                "setup",
                &format!("Workspace setup failed: {error:#}"),
                json!({}),
            )?;
            let mut setup = current.setup.context("Workspace setup missing")?;
            setup.state = SetupState::Failed;
            setup.detail = format!("{error:#}");
            setup.reason = if error.downcast_ref::<BranchDeleted>().is_some() {
                Some(crate::model::SetupFailure::BranchDeleted)
            } else if error.to_string().contains("is not on this machine") {
                Some(crate::model::SetupFailure::RepositoryMissing)
            } else {
                None
            };
            Ok(Some(store.set_setup(id, Some(setup))?))
        }
    }
}

async fn setup(
    input: &Value,
    limit: Duration,
    check: Option<(&crate::team_sharing::SandboxedGitCheck, Option<&str>)>,
) -> Result<Workspace> {
    crate::legacy::reject_remote_input(input, "A saved workspace setup")?;
    if input["operation"] == "bind" {
        return inspect_workspace_in_mode(
            &Machine,
            &Operation::new(),
            required(input, "cwd")?,
            check,
        )
        .await;
    }
    // A build without `fork` reads it as a create, which fails for want
    // of `destination` rather than ignore `from`.
    if input["operation"] == "recreate" || input["operation"] == "fork" {
        return recreate_worktree_with(&Machine, input, limit, check).await;
    }
    setup_worktree_with(&Machine, input, limit, check).await
}

/// The error `recreate_worktree` fails with when the branch is gone from
/// `origin`; `finish_setup` turns it into a `SetupFailure::BranchDeleted`
/// the interface can offer a remedy for.
pub(crate) struct BranchDeleted(pub String);

impl std::fmt::Display for BranchDeleted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is gone from origin (its pull request merged and the branch was deleted); recreate the worktree off the default branch or choose a folder",
            self.0
        )
    }
}

impl std::fmt::Debug for BranchDeleted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for BranchDeleted {}

/// Brings back a worktree a move could not: `cwd` is where it was,
/// `repository` the main checkout, `branch` its branch. If the directory
/// has since appeared on the right branch it is adopted; if `branch` is
/// on `origin` the worktree is added from it; a branch gone from `origin`
/// fails with `BranchDeleted`. With `from`, the worktree's `branch` starts
/// at origin's `from` instead.
#[cfg(test)]
pub(crate) async fn recreate_worktree(
    machine: &Machine,
    input: &Value,
    limit: Duration,
) -> Result<Workspace> {
    recreate_worktree_with(machine, input, limit, None).await
}

#[cfg(test)]
pub(crate) async fn recreate_worktree_in_mode(
    machine: &Machine,
    input: &Value,
    limit: Duration,
    check: Option<(&crate::team_sharing::SandboxedGitCheck, Option<&str>)>,
) -> Result<Workspace> {
    recreate_worktree_with(machine, input, limit, check).await
}

async fn run_recreate_git(
    machine: &Machine,
    operation: &Operation,
    limit: Duration,
    sandboxed: bool,
    cwd: &str,
    args: &[&str],
    allow_remote: bool,
) -> Result<String> {
    if sandboxed {
        crate::git::run_sandboxed_with_transport(operation, limit, cwd, args, allow_remote).await
    } else if args.first() == Some(&"ls-remote") {
        crate::git::run_inspect_within(machine, operation, limit, cwd, args).await
    } else {
        machine.run_within(operation, limit, "git", cwd, args).await
    }
}

async fn enter_worktree_git_mode(
    check: Option<(&crate::team_sharing::SandboxedGitCheck, Option<&str>)>,
    cwds: &[&str],
) -> Result<(Option<crate::team_sharing::UnsandboxedGitGuard>, bool)> {
    let mut guard = match check {
        Some((policy, tid)) => policy.enter_unsandboxed_async(tid, cwds, None).await,
        None => None,
    };
    let mut sandboxed = check.is_some() && guard.is_none();
    for cwd in cwds {
        if !sandboxed
            && Path::new(cwd).is_dir()
            && crate::git::checkout_risky_git_config_reason(Path::new(cwd), false)
                .await
                .is_some()
        {
            (sandboxed, guard) = (true, None);
        }
    }
    if sandboxed && let Err(reason) = crate::git::kernel_no_exec_supported() {
        bail!("{reason}");
    }
    Ok((guard, sandboxed))
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal worktree add helper forwarding command context"
)]
async fn worktree_add_checked(
    machine: &Machine,
    operation: &Operation,
    limit: Duration,
    sandboxed: bool,
    repository: &str,
    destination: &str,
    created_branch: Option<&str>,
    extra_args: &[&str],
) -> Result<()> {
    // When sandboxed, create the worktree with `--no-checkout` first so any
    // branch-conditional filters (e.g. `includeIf "onbranch:<branch>"`) are
    // discovered from the new worktree's own effective config before populating
    // working-tree files via `git reset --hard HEAD`.
    let run = async |cwd: &str, args: &[&str]| {
        run_recreate_git(machine, operation, limit, sandboxed, cwd, args, false).await
    };
    let mut args = Vec::with_capacity(extra_args.len() + 3);
    args.extend_from_slice(if sandboxed {
        &["worktree", "add", "--no-checkout"][..]
    } else {
        &["worktree", "add"][..]
    });
    args.extend_from_slice(extra_args);
    run(repository, &args).await?;
    if sandboxed && let Err(err) = run(destination, &["reset", "--hard", "HEAD"]).await {
        let _ = run(
            repository,
            &["worktree", "remove", "--force", "--", destination],
        )
        .await;
        if let Some(branch) = created_branch {
            let _ = run(repository, &["branch", "-D", "--", branch]).await;
        }
        return Err(err);
    }
    Ok(())
}

async fn recreate_worktree_with(
    machine: &Machine,
    input: &Value,
    limit: Duration,
    check: Option<(&crate::team_sharing::SandboxedGitCheck, Option<&str>)>,
) -> Result<Workspace> {
    // One operation: its git commands share one reading
    // (`crate::credentials::Operation`).
    let operation = Operation::new();
    let destination = required(input, "cwd")?;
    let repository = required(input, "repository")?;
    let branch = required(input, "branch")?;
    let from = input["from"].as_str().unwrap_or(branch);
    if !machine.stat(repository).await?.exists {
        bail!("{repository} is not on this machine; clone the repository there first");
    }
    let (unsandboxed_guard, sandboxed) =
        enter_worktree_git_mode(check, &[repository, destination]).await?;
    let run_git = async |cwd: &str, args: &[&str], remote: bool| {
        run_recreate_git(machine, &operation, limit, sandboxed, cwd, args, remote).await
    };
    if machine.stat(destination).await?.exists {
        // A checkout that is already here is adopted only once it is on
        // the branch and fast-forwarded to what origin has for it: a park
        // for a failed fetch or fast-forward is not cleared by accepting
        // the stale checkout as it stands.
        let observed = inspect_workspace_in_mode(machine, &operation, destination, check).await?;
        if observed.branch.as_deref() != Some(branch) {
            bail!("{destination} exists but is not on {branch}; choose a folder for this thread");
        }
        // `repository` is the main checkout; the observed identity is its
        // common git dir, so compare the source checkout's identity.
        let source = inspect_workspace_in_mode(machine, &operation, repository, check).await?;
        if observed.repository.is_none() || observed.repository != source.repository {
            bail!(
                "{destination} belongs to {} rather than {repository}; choose a folder for this thread",
                observed.repository.as_deref().unwrap_or("no repository")
            );
        }
        let refspec = format!("refs/heads/{from}");
        // Never into submodules: their remotes are not this repository's.
        run_git(
            destination,
            &["fetch", "--no-recurse-submodules", "origin", &refspec],
            true,
        )
        .await
        .with_context(|| format!("fetching {from} from origin for {destination}"))?;
        run_git(destination, &["merge", "--ff-only", "FETCH_HEAD"], false)
            .await
            .with_context(|| {
                format!("{destination} could not be fast-forwarded to origin's {from}")
            })?;
        drop(unsandboxed_guard);
        return inspect_workspace_in_mode(machine, &operation, destination, check).await;
    }
    let ls_ref = format!("refs/heads/{from}");
    let listed = run_git(
        repository,
        &["ls-remote", "--heads", "origin", &ls_ref],
        true,
    )
    .await?;
    if !lists_branch(&listed, from) {
        return Err(BranchDeleted(from.to_owned()).into());
    }
    let upstream = format!("origin/{from}");
    // An explicit destination: a single-branch clone's fetch mapping would
    // leave `origin/<from>` unwritten.
    let fetch_spec = format!("+refs/heads/{from}:refs/remotes/{upstream}");
    run_git(
        repository,
        &["fetch", "--no-recurse-submodules", "origin", &fetch_spec],
        true,
    )
    .await?;
    if let Some(parent) = Path::new(destination).parent() {
        machine.create_dir_all(&parent.to_string_lossy()).await?;
    }
    let local = format!("refs/heads/{branch}");
    let has_local = crate::git::run_inspect(
        machine,
        &operation,
        repository,
        &["show-ref", "--verify", "--quiet", &local],
    )
    .await
    .is_ok();
    if has_local {
        worktree_add_checked(
            machine,
            &operation,
            limit,
            sandboxed,
            repository,
            destination,
            None,
            &["--", destination, branch],
        )
        .await?;
        // The local branch may lag origin's; bring it to what was pushed.
        run_git(destination, &["merge", "--ff-only", &upstream], false)
            .await
            .with_context(|| {
                format!("{destination} could not be fast-forwarded to origin's {from}")
            })?;
    } else {
        worktree_add_checked(
            machine,
            &operation,
            limit,
            sandboxed,
            repository,
            destination,
            Some(branch),
            &["--no-track", "-b", branch, "--", destination, &upstream],
        )
        .await?;
        // `--track` refuses a start point outside the remote's fetch mapping.
        // When that mapping leaves `<from>` out (a single-branch clone of
        // another branch), the user's config is not widened to take it in:
        // the branch tracks `<from>` in its own config only, so
        // `@{upstream}` does not resolve, and only a fetch that names
        // `refs/remotes/origin/<from>` as its destination refreshes it.
        // River Pilot reads the tracking from config where it needs it
        // (`github_files`).
        let merge = format!("refs/heads/{from}");
        for (key, value) in [("remote", "origin"), ("merge", merge.as_str())] {
            let cfg_key = format!("branch.{branch}.{key}");
            run_recreate_git(
                machine,
                &operation,
                limit,
                sandboxed,
                repository,
                &["config", &cfg_key, value],
                false,
            )
            .await?;
        }
    }
    drop(unsandboxed_guard);
    inspect_workspace_in_mode(machine, &operation, destination, check).await
}

/// Setups that create or adopt a worktree, one at a time per destination,
/// so threads recreating one shared worktree do not race to create it: the
/// first creates it and the rest adopt it.
static DESTINATIONS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(Default::default);

/// Runs `work` holding `destination` as a worktree setup does, so it sees
/// the folder only before or after a setup creates it there. Takes no store
/// lock: never call it holding one.
pub(crate) async fn at_destination<T>(
    destination: &str,
    work: impl std::future::Future<Output = T>,
) -> T {
    let turn = DESTINATIONS
        .lock()
        .entry(destination.to_owned())
        .or_default()
        .clone();
    let held = turn.lock().await;
    let result = work.await;
    drop(held);
    let mut destinations = DESTINATIONS.lock();
    // Only the map and this caller hold it: no one else waits.
    if std::sync::Arc::strong_count(&turn) == 2 {
        destinations.remove(destination);
    }
    result
}

/// Whether `git ls-remote --heads` output lists exactly
/// `refs/heads/<branch>`; its pattern also matches longer names ending the
/// same way.
pub(crate) fn lists_branch(listed: &str, branch: &str) -> bool {
    let wanted = format!("refs/heads/{branch}");
    listed
        .lines()
        .any(|line| line.split('\t').nth(1) == Some(wanted.as_str()))
}

#[cfg(test)]
pub(crate) async fn setup_worktree(
    machine: &Machine,
    input: &Value,
    limit: Duration,
) -> Result<Workspace> {
    setup_worktree_with(machine, input, limit, None).await
}

async fn setup_worktree_with(
    machine: &Machine,
    input: &Value,
    limit: Duration,
    check: Option<(&crate::team_sharing::SandboxedGitCheck, Option<&str>)>,
) -> Result<Workspace> {
    let destination = required(input, "destination")?;
    at_destination(
        destination,
        setup_worktree_at(machine, input, destination, limit, check),
    )
    .await
}

async fn setup_worktree_at(
    machine: &Machine,
    input: &Value,
    destination: &str,
    limit: Duration,
    check: Option<(&crate::team_sharing::SandboxedGitCheck, Option<&str>)>,
) -> Result<Workspace> {
    // One operation: its git commands share one reading
    // (`crate::credentials::Operation`).
    let operation = Operation::new();
    let branch = required(input, "branch")?;
    let project = required(input, "cwd")?;
    if machine.stat(destination).await?.exists {
        let observed = inspect_workspace_in_mode(machine, &operation, destination, check).await?;
        let source = inspect_workspace_in_mode(machine, &operation, project, check).await?;
        if observed.branch.as_deref() != Some(branch) || observed.repository != source.repository {
            bail!(
                "{destination} already exists and is not a worktree of this repository on {branch}"
            );
        }
        if !checked_out(machine, &operation, destination).await {
            bail!(
                "{destination} is a worktree on {branch}, but checking out its files did not finish; remove the folder or choose another one"
            );
        }
        Ok(observed)
    } else {
        create_worktree_with(
            machine,
            &operation,
            project,
            destination,
            branch,
            limit,
            check,
        )
        .await
    }
}

/// Whether the worktree at `path` finished checking out its files. Git
/// creates the branch and the worktree's records first and writes its index
/// only when the checkout is done, so one that stopped part way has none. A
/// lock beside an index is ordinary work, as a commit, and does not count.
pub(crate) async fn checked_out(machine: &Machine, operation: &Operation, path: &str) -> bool {
    let Ok(index) = crate::git::run_inspect(
        machine,
        operation,
        path,
        &["rev-parse", "--git-path", "index"],
    )
    .await
    else {
        return false;
    };
    Path::new(path).join(index.trim()).is_file()
}

/// Says no folder is set for a new thread, naming the command of the `daemon`
/// this process is.
pub(crate) fn no_folder(daemon: Option<&str>) -> String {
    let command = daemon.map(|daemon| format!(", or with `{daemon} onboard workspace <folder>`,"));
    let command = command.unwrap_or_default();
    format!("Choose a default working folder in Settings{command} before starting a thread")
}

async fn model_settings(state: &State, id: &str, input: &Value) -> Result<Value> {
    let config = state.config.lock().clone();
    // An automatic default belongs to the computer running the thread.
    let model = match input["model"]
        .as_str()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .or_else(|| (input["humanCreated"] == true).then_some(config.default_model.as_str()))
    {
        Some(name) if input["pinnedProvider"] == true => {
            // A missing provider would make the whole reference a bare ID,
            // possibly at a different account. Never resolve a pin by nickname.
            if crate::provider::split(&config.providers, name).is_none() {
                bail!(
                    "The provider for {name} isn’t set up on {}. Add it there or choose another model in Settings.",
                    crate::remote_control::computer_name()
                );
            }
            name.to_owned()
        }
        Some(name) => {
            let use_default = name == config.default_model;
            let name = if use_default {
                state
                    .catalog
                    .served_default(&config, crate::providers::Asking::Known)
                    .await
            } else {
                name.to_owned()
            };
            // Before a listing is cached, as at the first create after a
            // start, a reference the last successful listing named, for a
            // provider configured as it was then, stands as given, and a
            // listing starts in the background. Anything else, a nickname
            // or a bare id say, waits on the listing that resolves it.
            if !state.catalog.listing_is_fresh(&config).await
                && state.catalog.listed_before(&config, &name)
            {
                state.catalog.refresh_listing(&config);
                name
            } else if use_default {
                // Listing can recover the account behind the original default.
                let human = input["humanCreated"] == true;
                state.catalog.default_for_thread(&config, human).await?
            } else {
                state.catalog.resolve(&config, &name).await?.unwrap_or(name)
            }
        }
        None => {
            state
                .catalog
                .served_default(&config, crate::providers::Asking::Known)
                .await
        }
    };
    let model = model.as_str();
    let effort = input["effort"]
        .as_str()
        .filter(|e| !e.trim().is_empty())
        .unwrap_or(&config.default_effort);
    let context_window = if let Some(value) = input.get("contextWindow") {
        serde_json::from_value::<Option<u64>>(value.clone())
            .context("contextWindow must be a positive token count or null")?
    } else {
        let window = serde_json::from_value::<Option<u64>>(input["window"].clone())
            .context("window must be a token count or null")?;
        window.filter(|window| *window > 0)
    };
    config.validate_context_window(model, context_window)?;
    Ok(
        json!({"id": id, "model": model, "effort": effort, "window": 0, "contextWindow": context_window}),
    )
}

/// Finishes, for a retried `create`, what creation records after the thread
/// itself and so leaves out where it is cut short or one of those writes
/// fails: the user's model settings, the untitled mark, and the worktree the
/// thread was to work in. It runs before the retry returns the thread or
/// queues or advances a first message, so no message runs on another model
/// or in the checkout the worktree was to spare. Each is done only where the
/// thread shows it was never done, and nothing is done for a thread that
/// holds an item: it has been used as it is, and stays as the user has it.
async fn finish_cut_short_creation(
    core: &Core,
    thread: &crate::model::Thread,
    input: &Value,
    agent: bool,
) -> Result<()> {
    let state = &core.state;
    let id = thread.id.as_str();
    {
        let store = state.store.lock();
        if !store.owns(thread) || store.has_items(id)? {
            return Ok(());
        }
    }
    // Creation stamps `userModelAt` with the settings of a thread the user
    // starts, so a thread without it never took them.
    if !agent && input["humanCreated"] == true && thread.user_model_at.is_none() {
        let mut settings = model_settings(state, id, input).await?;
        state
            .store
            .lock()
            .with_journal_actor(JournalActor::Human, |store| {
                settings["userModelAt"] = json!(store.now()?);
                store.patch(settings)
            })?;
    }
    // Only a title nobody changed since: a name the user gave stays.
    if input["untitled"] == true && !thread.untitled && input["title"] == thread.title.as_str() {
        state
            .store
            .lock()
            .patch(json!({"id": id, "untitled": true}))?;
    }
    // A worktree asked for is recorded as the thread's setup until the
    // thread moves into it: a thread with no setup that still works where it
    // was created never had it recorded.
    if input["newWorktree"] == true
        && thread.setup.is_none()
        && state.store.lock().created_cwd(id)?.as_deref() == Some(thread.cwd.as_str())
    {
        let project = crate::project::root(&Machine, &thread.cwd).await?;
        let (branch, destination) =
            resolve_worktree(state, &project.root, &thread.title, input).await?;
        begin_worktree(core, id, &project.root, &branch, &destination)?;
    }
    Ok(())
}

/// The thread whose project a new thread in `warp` starts in when it names
/// no folder (`create`'s `warpProject`): the warp's most recently used thread
/// this host owns whose folder is still there.
pub(crate) fn warp_project(core: &Core, warp: &str) -> Result<Option<String>> {
    // Each candidate's folder, newest first, read under the lock; whether
    // the folder is still there is checked after it is released.
    let candidates: Vec<(String, String)> = {
        let store = core.state.store.lock();
        let mut threads: Vec<_> = store
            .threads()?
            .into_iter()
            .filter(|thread| {
                thread.warp.as_deref() == Some(warp)
                    && thread.remote.is_none()
                    && thread.worktree_removed.is_none()
                    && store.owns(thread)
            })
            .collect();
        threads.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at));
        threads
            .into_iter()
            .filter_map(|thread| {
                let workspace = quick_workspace(&store, &thread.id, Some(warp)).ok()?;
                Some((thread.id, workspace.cwd))
            })
            .collect()
    };
    Ok(candidates
        .into_iter()
        .find(|(_, cwd)| Path::new(cwd).is_dir())
        .map(|(thread, _)| thread))
}

pub(crate) fn quick_workspace(
    store: &crate::store::Store,
    parent: &str,
    warp: Option<&str>,
) -> Result<Workspace> {
    let thread = store.thread(parent)?;
    if let Some(remote) = &thread.remote {
        bail!(
            "Thread {parent} ran on {remote} over ssh in an earlier River Pilot; change its workspace to a folder on this machine before starting threads from it"
        );
    }
    if !store.owns(&thread) {
        bail!(
            "Thread {parent} runs on another host; its folder is a path there, not here. Start the new thread on that host, or from a thread on this one"
        );
    }
    let mut workspace: Workspace = serde_json::from_value(
        crate::store::rows(
            &store.conn,
            "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
            [parent],
        )?
        .pop()
        .with_context(|| format!("No saved workspace for thread {parent}"))?,
    )?;
    if warp.is_some() && thread.warp.as_deref() == warp {
        return Ok(workspace);
    }
    let root = workspace
        .repository
        .as_deref()
        .and_then(crate::project::primary_checkout)
        .unwrap_or_else(|| workspace.cwd.clone());
    if root == workspace.cwd {
        return Ok(workspace);
    }
    if let Some(saved) = saved_workspace(store, &root)? {
        return Ok(saved);
    }
    workspace.cwd = root;
    workspace.branch = None;
    workspace.head = None;
    workspace.dirty = false;
    workspace.observed_at.clear();
    Ok(workspace)
}

/// The newest workspace any thread recorded at `cwd`.
pub(crate) fn saved_workspace(store: &crate::store::Store, cwd: &str) -> Result<Option<Workspace>> {
    crate::store::rows(&store.conn, SAVED_WORKSPACE, rusqlite::params![cwd])?
        .pop()
        .map(serde_json::from_value)
        .transpose()
        .context("Decoding a saved workspace")
}

/// Rows a build with per-thread ssh remotes saved carry `remote`; they
/// describe another machine's checkout and never satisfy a local lookup.
pub(crate) const SAVED_WORKSPACE: &str = "SELECT body FROM workspaces WHERE json_extract(body,'$.cwd')=?1 AND json_extract(body,'$.remote') IS NULL ORDER BY id DESC LIMIT 1";

/// Test-only pause in `refresh_created_workspace` right after `inspect_workspace`
/// returns and before the store lock is re-acquired, keyed by thread ID so tests
/// remain isolated under single-process `cargo test`.
#[cfg(test)]
pub(crate) mod refresh_pause {
    use std::collections::HashMap;
    use std::sync::LazyLock;

    use parking_lot::Mutex;
    use tokio::sync::oneshot;

    type Gate = (oneshot::Sender<()>, oneshot::Receiver<()>);

    static GATES: LazyLock<Mutex<HashMap<String, Gate>>> = LazyLock::new(Default::default);

    pub(crate) fn arm(id: &str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (arrived_tx, arrived_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        GATES.lock().insert(id.to_owned(), (arrived_tx, release_rx));
        (arrived_rx, release_tx)
    }

    pub(crate) async fn at(id: &str) {
        let gate = GATES.lock().remove(id);
        if let Some((arrived, release)) = gate {
            let _ = arrived.send(());
            let _ = release.await;
        }
    }
}

pub(crate) async fn refresh_created_workspace(core: &Core, id: &str, cwd: &str) -> Result<()> {
    if core
        .state
        .store
        .lock()
        .find_thread(id)?
        .is_none_or(|thread| thread.deleted)
    {
        debug!(%id, "discarding workspace refresh for deleted thread");
        return Ok(());
    }
    let path = Machine.directory(cwd).await?;
    if Path::new(&path).parent().is_none() {
        bail!("Choose a working folder, not the filesystem root");
    }
    let check =
        crate::team_sharing::load_sandboxed_git_check(&core.state.root, &core.state.store).await;
    if let Some(reason) =
        crate::git::checkout_risky_git_config_reason(Path::new(&path), false).await
    {
        debug!(%id, %cwd, %reason, "skipping automatic workspace refresh for risky git checkout");
        return Ok(());
    }
    if let Err(reason) = crate::git::kernel_no_exec_supported()
        && check.matches_async(Some(id), &path, None).await
    {
        debug!(%id, %cwd, %reason, "skipping automatic workspace refresh for shared git checkout without kernel no-exec");
        return Ok(());
    }
    let mut workspace =
        inspect_workspace_in_mode(&Machine, &Operation::new(), &path, Some((&check, Some(id))))
            .await?;
    #[cfg(test)]
    refresh_pause::at(id).await;
    {
        let state = &core.state;
        let store = state.store.lock();
        let Some(thread) = store.find_thread(id)?.filter(|thread| !thread.deleted) else {
            debug!(%id, "discarding workspace refresh for deleted thread");
            return Ok(());
        };
        if thread.cwd != cwd {
            return Ok(());
        }
        workspace.observed_at = store.now()?;
        store.conn.execute(
            "UPDATE workspaces SET body=?2 WHERE id=(SELECT MAX(id) FROM workspaces WHERE thread_id=?1)",
            rusqlite::params![id, serde_json::to_string(&workspace)?],
        )?;
    }
    core.state.workspace_cache.invalidate(cwd);
    core.emit("river-pilot-changed", id)?;
    crate::git::observe_head(core, id).await;
    Ok(())
}

const WORKSPACE_CACHE_CAPACITY: usize = 64;
const WORKSPACE_CACHE_TTL: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkspaceStamp {
    barrier_generation: u64,
    paths: Vec<(PathBuf, crate::session::PathStamp)>,
    head_content: Option<Vec<u8>>,
    ref_contents: Vec<(PathBuf, Option<Vec<u8>>)>,
}

fn read_small_file(path: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(limit).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn resolve_git_dirs(repo_root: &Path, dot_git: &Path) -> Option<(PathBuf, PathBuf)> {
    if std::fs::metadata(dot_git).is_ok_and(|meta| meta.is_dir()) {
        return Some((dot_git.to_path_buf(), dot_git.to_path_buf()));
    }
    let raw = read_small_file(dot_git, 4096)?;
    let text = std::str::from_utf8(&raw).ok()?;
    let target = text.lines().next()?.trim().strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let target_path = Path::new(target);
    let git_dir = if target_path.is_absolute() {
        target_path.to_path_buf()
    } else {
        repo_root.join(target_path)
    };
    let common_dir = read_small_file(&git_dir.join("commondir"), 4096)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(|rel| {
            let rel_path = Path::new(&rel);
            if rel_path.is_absolute() {
                rel_path.to_path_buf()
            } else {
                git_dir.join(rel_path)
            }
        })
        .unwrap_or_else(|| git_dir.clone());
    Some((git_dir, common_dir))
}

impl WorkspaceStamp {
    fn capture(root: &Path, cwd: &Path) -> Self {
        let barrier_generation = crate::team_sharing::barrier_generation_for_root(root);
        let mut path_set = std::collections::BTreeSet::new();
        path_set.insert(cwd.to_path_buf());
        let start = std::fs::canonicalize(cwd)
            .map(river_pilot_installer::ipc::strip_windows_verbatim)
            .unwrap_or_else(|_| cwd.to_path_buf());
        let mut found_git = None;
        for dir in start.ancestors() {
            if dir.parent().is_none() {
                break;
            }
            let dot_git = dir.join(".git");
            path_set.insert(dot_git.clone());
            if std::fs::symlink_metadata(&dot_git).is_ok() {
                found_git = Some((dir.to_path_buf(), dot_git));
                break;
            }
        }

        let mut head_content = None;
        let mut ref_contents = Vec::new();
        if let Some((repo_root, dot_git)) = found_git
            && let Some((git_dir, common_dir)) = resolve_git_dirs(&repo_root, &dot_git)
        {
            let head_path = git_dir.join("HEAD");
            path_set.insert(head_path.clone());
            path_set.insert(git_dir.join("index"));
            path_set.insert(git_dir.join("commondir"));
            path_set.insert(git_dir.join("MERGE_HEAD"));
            path_set.insert(git_dir.join("REBASE_HEAD"));
            path_set.insert(git_dir.join("CHERRY_PICK_HEAD"));
            path_set.insert(common_dir.join("packed-refs"));

            head_content = read_small_file(&head_path, 4096);
            if let Some(ref bytes) = head_content
                && let Ok(text) = std::str::from_utf8(bytes)
                && let Some(ref_name) = text.trim().strip_prefix("ref:").map(str::trim)
                && !ref_name.is_empty()
                && !ref_name.contains("..")
                && !Path::new(ref_name).is_absolute()
            {
                let mut ref_paths = vec![git_dir.join(ref_name)];
                let common_ref = common_dir.join(ref_name);
                if common_ref != ref_paths[0] {
                    ref_paths.push(common_ref);
                }
                for ref_path in ref_paths {
                    path_set.insert(ref_path.clone());
                    let content = read_small_file(&ref_path, 4096);
                    ref_contents.push((ref_path, content));
                }
            }
        }

        let paths = path_set
            .into_iter()
            .map(|path| {
                let stamp = crate::session::stat_path(&path);
                (path, stamp)
            })
            .collect();
        Self {
            barrier_generation,
            paths,
            head_content,
            ref_contents,
        }
    }
}

struct CachedWorkspace {
    workspace: Workspace,
    stamp: WorkspaceStamp,
    cached_at: std::time::Instant,
}

/// Per-`cwd` cache of `workflow("workspace")` `git status --porcelain=v2`
/// probes, validated immediately against `.git/HEAD`, the current branch ref,
/// `.git/index`, `packed-refs`, and `team_sharing` barrier generation, with a
/// short TTL for unstaged working-tree edits.
#[derive(Default)]
pub(crate) struct WorkspaceCache {
    entries: parking_lot::Mutex<std::collections::HashMap<String, CachedWorkspace>>,
}

impl WorkspaceCache {
    pub(crate) fn invalidate(&self, cwd: &str) {
        let mut entries = self.entries.lock();
        entries.retain(|key, entry| key != cwd && entry.workspace.cwd != cwd);
    }

    pub(crate) async fn inspect_with<F, Fut>(
        &self,
        root: &Path,
        cwd: &str,
        force: bool,
        ttl: Duration,
        load: F,
    ) -> Result<Workspace>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Workspace>>,
    {
        let root_owned = root.to_path_buf();
        let cwd_owned = cwd.to_owned();
        let candidate = if force {
            None
        } else {
            let entries = self.entries.lock();
            entries.get(cwd).and_then(|entry| {
                (entry.cached_at.elapsed() < ttl)
                    .then(|| (entry.stamp.clone(), entry.workspace.clone()))
            })
        };

        let stamp_before = tokio::task::spawn_blocking(move || {
            WorkspaceStamp::capture(&root_owned, Path::new(&cwd_owned))
        })
        .await
        .context("Joining workspace cache stamp capture")?;

        if let Some((cached_stamp, cached_workspace)) = candidate
            && cached_stamp == stamp_before
        {
            return Ok(cached_workspace);
        }

        let workspace = load().await?;
        let root_after = root.to_path_buf();
        let cwd_after = cwd.to_owned();
        let stamp_after = tokio::task::spawn_blocking(move || {
            WorkspaceStamp::capture(&root_after, Path::new(&cwd_after))
        })
        .await
        .context("Joining workspace cache post-probe stamp capture")?;

        // Capture the post-probe stamp when refs and sharing policy stayed
        // stable during `load()` so `.git/index` stat-cache refreshes written
        // by `git status` itself do not trigger a false miss on the next call.
        if stamp_after.barrier_generation == stamp_before.barrier_generation
            && stamp_after.head_content == stamp_before.head_content
            && stamp_after.ref_contents == stamp_before.ref_contents
        {
            let mut entries = self.entries.lock();
            if !entries.contains_key(cwd)
                && entries.len() >= WORKSPACE_CACHE_CAPACITY
                && let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.cached_at)
                    .map(|(k, _)| k.clone())
            {
                entries.remove(&oldest);
            }
            entries.insert(
                cwd.to_owned(),
                CachedWorkspace {
                    workspace: workspace.clone(),
                    stamp: stamp_after,
                    cached_at: std::time::Instant::now(),
                },
            );
        }
        Ok(workspace)
    }
}

fn workspace_state_matches(previous: &Value, workspace: &Workspace) -> bool {
    previous["cwd"].as_str() == Some(workspace.cwd.as_str())
        && previous["repository"] == json!(workspace.repository)
        && previous["branch"] == json!(workspace.branch)
        && previous["head"] == json!(workspace.head)
        && previous["dirty"].as_bool() == Some(workspace.dirty)
        && previous.get("remote").and_then(Value::as_str) == workspace.remote.as_deref()
}

async fn inspect_workspace_cached(
    core: &Core,
    thread_id: &str,
    cwd: &str,
    force: bool,
) -> Result<Workspace> {
    let state = &core.state;
    state
        .workspace_cache
        .inspect_with(&state.root, cwd, force, WORKSPACE_CACHE_TTL, || async {
            let check =
                crate::team_sharing::load_sandboxed_git_check(&state.root, &state.store).await;
            inspect_workspace_in_mode(
                &Machine,
                &Operation::new(),
                cwd,
                Some((&check, Some(thread_id))),
            )
            .await
        })
        .await
}

#[cfg(test)]
pub(crate) async fn inspect_workspace(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
) -> Result<Workspace> {
    inspect_workspace_in_mode(machine, operation, cwd, None).await
}

pub(crate) async fn inspect_workspace_in_mode(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
    check: Option<(&crate::team_sharing::SandboxedGitCheck, Option<&str>)>,
) -> Result<Workspace> {
    let path = machine.directory(cwd).await?;
    if Path::new(&path).parent().is_none() {
        bail!("Choose a working folder, not the filesystem root");
    }
    crate::git::ensure_no_exec_for_shared_probe(&path, check).await?;
    let output = crate::git::run_inspect(
        machine,
        operation,
        &path,
        &["rev-parse", "--is-inside-work-tree"],
    )
    .await;
    if let Err(error) = output {
        if !command_says(&error, |said| said.contains("not a git repository")) {
            return Err(error);
        }
        return Ok(Workspace {
            cwd: path,
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        });
    }
    let repository = crate::git::run_inspect(
        machine,
        operation,
        &path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    let guard = match check {
        Some((policy, tid)) => {
            policy
                .enter_unsandboxed_async(tid, &[&path], Some(&repository))
                .await
        }
        None => None,
    };
    let sandboxed = (check.is_some() && guard.is_none())
        || crate::git::checkout_risky_git_config_reason(Path::new(&path), false)
            .await
            .is_some();
    let status = if sandboxed {
        crate::git::run_sandboxed_within(
            operation,
            Duration::from_secs(30),
            &path,
            &path,
            &[
                "status",
                "--porcelain=v2",
                "--branch",
                "--ignore-submodules=dirty",
            ],
        )
        .await?
    } else {
        crate::git::run_inspect(
            machine,
            operation,
            &path,
            &["status", "--porcelain=v2", "--branch"],
        )
        .await?
    };
    drop(guard);
    let head = status
        .lines()
        .find_map(|line| line.strip_prefix("# branch.oid "))
        .filter(|value| *value != "(initial)")
        .map(str::to_owned);
    let branch = status
        .lines()
        .find_map(|line| line.strip_prefix("# branch.head "))
        .filter(|value| *value != "(detached)")
        .map(str::to_owned);
    let dirty = status.lines().any(|line| !line.starts_with('#'));
    Ok(Workspace {
        cwd: path,
        repository: Some(repository),
        branch,
        head,
        dirty,
        observed_at: String::new(),
        remote: None,
    })
}

/// A new branch at `destination`, based on the freshly fetched default branch
/// of `origin`. Fails if the branch or the folder already exists.
#[cfg(test)]
pub(crate) async fn create_worktree(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
    destination: &str,
    branch: &str,
    limit: Duration,
) -> Result<Workspace> {
    create_worktree_with(machine, operation, cwd, destination, branch, limit, None).await
}

async fn create_worktree_with(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
    destination: &str,
    branch: &str,
    limit: Duration,
    check: Option<(&crate::team_sharing::SandboxedGitCheck, Option<&str>)>,
) -> Result<Workspace> {
    if branch.starts_with('-') || !Path::new(destination).is_absolute() {
        bail!("Use a valid branch name and an absolute worktree destination");
    }
    let (unsandboxed_guard, sandboxed) =
        enter_worktree_git_mode(check, &[cwd, destination]).await?;
    crate::git::run_inspect(
        machine,
        operation,
        cwd,
        &["check-ref-format", "--branch", branch],
    )
    .await?;
    if machine.stat(destination).await?.exists {
        bail!("{} already exists", machine.label(destination));
    }
    if let Some(parent) = Path::new(destination).parent() {
        machine.create_dir_all(&parent.to_string_lossy()).await?;
    }
    let run_remote = async |args: &[&str]| {
        run_recreate_git(machine, operation, limit, sandboxed, cwd, args, true).await
    };
    let refs = run_recreate_git(
        machine,
        operation,
        Duration::from_secs(30),
        sandboxed,
        cwd,
        &["ls-remote", "--symref", "origin", "HEAD"],
        true,
    )
    .await
    .context("Reading origin's default branch failed; no worktree created")?;
    let default = refs
        .lines()
        .find_map(|line| {
            line.strip_prefix("ref: refs/heads/")
                .and_then(|s| s.strip_suffix("\tHEAD"))
        })
        .context("Remote did not identify its default branch")?;
    let refspec = format!("+refs/heads/{default}:refs/remotes/origin/{default}");
    run_remote(&["fetch", "--no-recurse-submodules", "origin", &refspec])
        .await
        .context("Fetching fresh default branch failed; no worktree created")?;
    let base = crate::git::run_inspect(
        machine,
        operation,
        cwd,
        &["rev-parse", &format!("refs/remotes/origin/{default}")],
    )
    .await?;
    worktree_add_checked(
        machine,
        operation,
        limit,
        sandboxed,
        cwd,
        destination,
        Some(branch),
        &["-b", branch, "--", destination, &base],
    )
    .await
    .with_context(|| {
        format!(
            "Creating worktree {}; any created files were retained",
            machine.label(destination)
        )
    })?;
    drop(unsandboxed_guard);
    inspect_workspace_in_mode(machine, operation, destination, check).await
}

pub async fn gh(operation: &Operation, cwd: &str, args: &[&str]) -> Result<String> {
    gh_at(operation, None, cwd, args).await
}

/// `gh` against `host` (`GH_HOST`), so every subcommand, including those
/// without a `--hostname` flag, reaches the same account. A failure is a
/// `CommandFailure` the caller can read apart from the command line.
pub async fn gh_at(
    operation: &Operation,
    host: Option<&str>,
    cwd: &str,
    args: &[&str],
) -> Result<String> {
    gh_at_env(
        operation,
        Duration::from_secs(30),
        host,
        cwd,
        args,
        &[],
        None,
    )
    .await
}

#[cfg(test)]
type TestGhHandler = std::sync::Arc<dyn Fn(&[&str]) -> Result<String> + Send + Sync>;

#[cfg(test)]
static TEST_GH_BY_CWD: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, TestGhHandler>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_test_gh_for_cwd(cwd: &str, handler: Option<TestGhHandler>) {
    let mut map = TEST_GH_BY_CWD.lock();
    match handler {
        Some(h) => {
            map.insert(cwd.to_owned(), h);
        }
        None => {
            map.remove(cwd);
        }
    }
}

/// `gh_at` with an explicit timeout, extra environment variables (such as a
/// pinned `GH_TOKEN`), and optional stdin bytes streamed over a pipe.
pub(crate) fn gh_at_env<'a>(
    operation: &'a Operation,
    limit: Duration,
    host: Option<&'a str>,
    cwd: &'a str,
    args: &'a [&'a str],
    extra_envs: &'a [(&'a str, &'a str)],
    stdin: Option<&'a [u8]>,
) -> river_pilot_harness::tools::BoxFuture<'a, Result<String>> {
    Box::pin(async move {
        if let Some(reason) =
            crate::git::checkout_risky_git_config_reason(Path::new(cwd), false).await
        {
            bail!("{reason}");
        }
        #[cfg(test)]
        if let Some(handler) = TEST_GH_BY_CWD.lock().get(cwd).cloned() {
            return handler(args).map(|s| s.trim().into());
        }
        let mut envs: Vec<(&str, &str)> = host.map(|h| ("GH_HOST", h)).into_iter().collect();
        envs.extend_from_slice(extra_envs);
        #[cfg(feature = "desktop-test")]
        if let Ok(program) = std::env::var("RIVER_PILOT_TEST_GH") {
            return run_raw_with_stdin(operation, limit, &program, cwd, args, &envs, stdin)
                .await
                .map(|s| s.trim().into());
        }
        run_raw_with_stdin(operation, limit, "gh", cwd, args, &envs, stdin)
            .await
            .map(|s| s.trim().into())
    })
}

/// `git` with bytes on its standard input, which hears only `envs` of the
/// variables that tell it what to do, and none this process was started with.
pub(crate) async fn git_with_stdin(
    operation: &Operation,
    limit: Duration,
    cwd: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&[u8]>,
) -> Result<String> {
    let run = run_raw_with_stdin(operation, limit, "git", cwd, args, envs, stdin);
    ONLY_GIVEN_GIT_ENV.scope((), run).await
}

/// `gh_at` without trimming the output: file contents as they are.
pub async fn gh_raw(
    operation: &Operation,
    host: Option<&str>,
    cwd: &str,
    args: &[&str],
) -> Result<String> {
    if let Some(reason) = crate::git::checkout_risky_git_config_reason(Path::new(cwd), false).await
    {
        bail!("{reason}");
    }
    #[cfg(test)]
    if let Some(handler) = TEST_GH_BY_CWD.lock().get(cwd).cloned() {
        return handler(args);
    }
    let envs: Vec<(&str, &str)> = host.map(|h| ("GH_HOST", h)).into_iter().collect();
    #[cfg(feature = "desktop-test")]
    if let Ok(program) = std::env::var("RIVER_PILOT_TEST_GH") {
        return run_raw(
            operation,
            Duration::from_secs(30),
            &program,
            cwd,
            args,
            &envs,
        )
        .await;
    }
    run_raw(operation, Duration::from_secs(30), "gh", cwd, args, &envs).await
}

/// Why a command run by `run_within_env` failed, kept apart from the
/// command line so a caller can show the failure without the arguments.
pub struct CommandFailure {
    /// The program's stderr as words that may leave this process
    /// (`crate::credentials::stderr`): withheld where they could hold a
    /// credential. Empty for a timeout.
    pub stderr: String,
    /// What the program itself said on stderr, which may hold what `stderr`
    /// withholds: only ever tested (`command_says`), never shown.
    said: String,
    /// What the program itself wrote to stdout before failing (scrubbed of
    /// environment secrets, bounded in size), such as `gh api -i`'s HTTP
    /// status, headers, and JSON error body: only ever tested
    /// (`command_output`), never shown.
    stdout: String,
    /// The command ran past its limit; whether it did its work is unknown.
    pub timed_out: bool,
}

impl CommandFailure {
    /// A program that failed saying `said`, of which `stderr` may leave
    /// this process.
    pub fn failed(stderr: String, said: String) -> Self {
        Self::failed_with_stdout(stderr, said, String::new())
    }

    /// A program that failed saying `said` on stderr and printing `stdout`
    /// (such as an HTTP error body), of which only `stderr` may leave this
    /// process.
    pub fn failed_with_stdout(stderr: String, said: String, stdout: String) -> Self {
        Self {
            stderr,
            said,
            stdout,
            timed_out: false,
        }
    }

    /// A program that ran past its limit.
    pub fn timeout() -> Self {
        Self {
            stderr: String::new(),
            said: String::new(),
            stdout: String::new(),
            timed_out: true,
        }
    }
}

impl std::fmt::Debug for CommandFailure {
    // Without `said` or `stdout`, which may not leave this process.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandFailure")
            .field("stderr", &self.stderr)
            .field("timed_out", &self.timed_out)
            .finish_non_exhaustive()
    }
}

/// Whether `error` failed in a command whose own words pass `test`, or, if
/// it did not come from a command, whether its message does: how a caller
/// tells failures apart (not a repository, a merge queue, a rate limit)
/// even where the command's words are withheld from its message.
pub(crate) fn command_says(error: &anyhow::Error, test: impl Fn(&str) -> bool) -> bool {
    match error
        .chain()
        .find_map(|cause| cause.downcast_ref::<CommandFailure>())
    {
        Some(failure) => test(&failure.said),
        None => test(&format!("{error:#}")),
    }
}

/// Tests a failed command's scrubbed stdout (when non-empty) alongside its
/// raw stderr (`said`), or the formatted error text when the error did not
/// come from `CommandFailure`. Neither stream leaves this process.
pub(crate) fn command_output(
    error: &anyhow::Error,
    test: impl FnOnce(Option<&str>, &str) -> bool,
) -> bool {
    match error
        .chain()
        .find_map(|cause| cause.downcast_ref::<CommandFailure>())
    {
        Some(failure) => {
            let stdout = (!failure.stdout.is_empty()).then_some(failure.stdout.as_str());
            test(stdout, &failure.said)
        }
        None => test(None, &format!("{error:#}")),
    }
}

impl std::fmt::Display for CommandFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.timed_out {
            f.write_str("timed out; inspect state before retrying")
        } else {
            f.write_str(self.stderr.trim())
        }
    }
}

impl std::error::Error for CommandFailure {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MergeOutcome {
    Merged,
    Queued,
    Armed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MergeStep {
    /// Already queued or armed; nothing to do.
    Report(MergeOutcome),
    /// Ready now: merge, or add to the merge queue.
    Merge,
    /// Waiting on required checks or reviews: arm GitHub auto-merge.
    Arm,
}

/// Formats the human- and agent-readable summary returned by `merge_pr`.
/// For `MergeOutcome::Armed`, surfaces `reviewDecision` and the current review
/// verdict immediately so callers notice when a blocking review already holds.
pub(crate) fn merge_summary(outcome: MergeOutcome, merged: &crate::pr::Snapshot) -> String {
    let note = match outcome {
        MergeOutcome::Merged => None,
        MergeOutcome::Queued => Some(
            "Queued on the merge queue; GitHub merges it and deletes the branch once the queue's checks pass. Call watch_pr with until closed, check_failed, review_changed, and new_comments, and act on each result until it closes."
                .to_owned(),
        ),
        MergeOutcome::Armed => {
            let review_decision = if merged.review_decision.is_empty() {
                "none"
            } else {
                merged.review_decision.as_str()
            };
            let verdict = merged.current_review_verdict_label();
            let mut text = format!(
                "Auto-merge armed (reviewDecision: {review_decision}; review verdict: {verdict}): GitHub merges it, or adds it to the merge queue, once its required checks and reviews pass, and later pushes keep it armed. It no longer awaits the user's merge."
            );
            if merged.has_blocking_review_on_head() {
                text.push_str(
                    " Note: the current head already carries a blocking review/verdict; inspect and address it before waiting on merge.",
                );
            }
            text.push_str(
                " Call watch_pr with until closed, check_failed, review_changed, and new_comments, and act on each result until it closes.",
            );
            Some(text)
        }
    };
    match note {
        Some(note) => format!("{note}\n{}", merged.summary(None)),
        None => merged.summary(None),
    }
}

/// What `merge_pr` does with the PR in `snapshot`. GitHub's rules decide
/// when an armed PR merges; a failed required check is refused here so an
/// authorized merge never waits armed on a broken PR.
pub(crate) fn merge_step(snapshot: &crate::pr::Snapshot) -> Result<MergeStep> {
    if snapshot.state != "OPEN" {
        bail!("PR #{} is {}, not open", snapshot.number, snapshot.state);
    }
    if matches!(
        snapshot.merge_queue,
        Some(crate::pr::MergeQueue::Queued { .. })
    ) {
        return Ok(MergeStep::Report(MergeOutcome::Queued));
    }
    if snapshot.draft {
        bail!(
            "PR #{} is a draft; mark it ready for review before merging",
            snapshot.number
        );
    }
    if let Some(reason) = &snapshot.required_checks_error {
        bail!(
            "PR #{} cannot be merged here because River Pilot could not determine which checks are required ({reason}); review its status and merge it on GitHub instead",
            snapshot.number
        );
    }
    let failed: Vec<&str> = snapshot
        .failed_required_checks()
        .map(|check| check.name.as_str())
        .collect();
    if !failed.is_empty() {
        bail!(
            "PR #{} has failed required checks: {}; fix or rerun them before merging",
            snapshot.number,
            failed.join(", ")
        );
    }
    if snapshot.auto_merge.is_some() {
        return Ok(MergeStep::Report(MergeOutcome::Armed));
    }
    Ok(match snapshot.merge_state.as_str() {
        "BLOCKED" | "BEHIND" => MergeStep::Arm,
        _ => MergeStep::Merge,
    })
}

/// What a PR still waits on before it can merge or join its merge queue,
/// as far as its snapshot tells, each as a phrase.
fn waiting_on(snapshot: &crate::pr::Snapshot) -> Vec<String> {
    let mut waiting = Vec::new();
    let pending = snapshot.pending_required_checks();
    if !pending.is_empty() {
        waiting.push(format!(
            "required checks still running: {}",
            pending.join(", ")
        ));
    }
    match snapshot.review_decision.as_str() {
        "REVIEW_REQUIRED" => waiting.push("a required review".to_owned()),
        "CHANGES_REQUESTED" => waiting.push("a review that requested changes".to_owned()),
        _ => {}
    }
    if snapshot.mergeable == "CONFLICTING" {
        waiting.push("a merge conflict with its base branch".to_owned());
    }
    waiting
}

/// The outcome `merge_pr` reports from the PR's state after `gh pr merge`,
/// `before` it as read first. `queued` is whether the PR took the
/// merge-queue path, for a queue entry GitHub has not reported yet; a PR
/// closed since, or removed from the queue since, is no queued one.
/// Computes the provisional outcome after `merge_with` succeeds. Honors `queued == true` for
/// both `MergeStep::Merge` and `MergeStep::Arm` (when auto-merge is disabled and
/// `enqueuePullRequest` succeeds).
pub(crate) fn provisional_merge_outcome(step: MergeStep, queued: bool) -> MergeOutcome {
    match step {
        MergeStep::Merge | MergeStep::Arm if queued => MergeOutcome::Queued,
        MergeStep::Merge => MergeOutcome::Merged,
        MergeStep::Arm => MergeOutcome::Armed,
        MergeStep::Report(outcome) => outcome,
    }
}

/// Validates the post-merge PR snapshot and synchronizes `committed_mutation`: updates it to
/// the GitHub-confirmed outcome on success, and clears any provisional receipt on verified
/// failure (closed without merging or ejected from the merge queue) so the error surfaces.
pub(crate) fn confirm_merge_outcome(
    before: &crate::pr::Snapshot,
    after: &crate::pr::Snapshot,
    queued: bool,
    committed_mutation: Option<&mut Option<Value>>,
) -> Result<MergeOutcome> {
    match merge_outcome(before, after, queued) {
        Ok(outcome) => {
            if let Some(slot) = committed_mutation {
                *slot = Some(json!({ "outcome": outcome }));
            }
            Ok(outcome)
        }
        Err(err) => {
            if let Some(slot) = committed_mutation {
                *slot = None;
            }
            Err(err)
        }
    }
}

pub(crate) fn merge_outcome(
    before: &crate::pr::Snapshot,
    after: &crate::pr::Snapshot,
    queued: bool,
) -> Result<MergeOutcome> {
    if after.state == "MERGED" {
        return Ok(MergeOutcome::Merged);
    }
    if after.state == "CLOSED" {
        bail!("PR #{} was closed without merging", after.number);
    }
    if matches!(
        after.merge_queue,
        Some(crate::pr::MergeQueue::Queued { .. })
    ) {
        return Ok(MergeOutcome::Queued);
    }
    if let Some(crate::pr::MergeQueue::Ejected { reason, at }) = &after.merge_queue
        && before.merge_queue != after.merge_queue
    {
        bail!(
            "the merge queue removed PR #{} without merging it at {at}: {reason}",
            after.number
        );
    }
    if after.auto_merge.is_some() {
        return Ok(MergeOutcome::Armed);
    }
    if queued {
        return Ok(MergeOutcome::Queued);
    }
    bail!(
        "gh pr merge returned but PR #{} is {}, not merged, queued, or armed for auto-merge",
        after.number,
        after.state
    )
}

/// Merges or arms the PR in `snapshot` with `gh`, as `step` says:
/// `gh pr merge <url> <method> --auto` to arm, otherwise
/// `gh pr merge <url> <method> --delete-branch`, run again without the flag
/// when GitHub rejects it because the branch has a merge queue (the queue
/// deletes the branch itself). Returns whether the PR took the merge-queue
/// path.
///
/// `gh pr merge` adds a PR to a merge queue, and arms one, through GitHub's
/// auto-merge, which a repository can turn off. When GitHub refuses it for
/// that, a PR whose base branch has a merge queue is added to it directly
/// with `enqueuePullRequest`; one GitHub will not queue either, or with no
/// queue to join, fails with what it waits on and GitHub's reason.
pub(crate) async fn merge_with<F, Fut>(
    gh: F,
    snapshot: &crate::pr::Snapshot,
    method: &str,
    step: MergeStep,
) -> Result<bool>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let url = snapshot.url.as_str();
    let args = |flag: Option<&str>| {
        let mut args = vec!["pr", "merge", url, method];
        args.extend(flag);
        args.into_iter().map(str::to_owned).collect()
    };
    let (attempt, queued) = match step {
        MergeStep::Report(_) => return Ok(false),
        MergeStep::Arm => (gh(args(Some("--auto"))).await, false),
        MergeStep::Merge => match gh(args(Some("--delete-branch"))).await {
            Ok(_) => return Ok(false),
            Err(error) if command_says(&error, |said| said.contains("merge queue")) => {
                debug!(%url, "merge queue rejected --delete-branch; queuing without it");
                (gh(args(None)).await, true)
            }
            Err(error) => return Err(error),
        },
    };
    let refused = match attempt {
        Ok(_) => return Ok(queued),
        Err(error) if auto_merge_refused(&error) => error,
        Err(error) => return Err(error),
    };
    if !snapshot.merge_queue_enabled && !queued {
        return Err(auto_merge_off(snapshot));
    }
    debug!(%url, %refused, "auto-merge is turned off; adding the PR to the merge queue directly");
    let Err(failed) = enqueue(&gh, snapshot).await else {
        return Ok(true);
    };
    // Whatever the error says, GitHub may have queued the PR before it, so
    // what GitHub shows now decides.
    let failure = command_text(&failed);
    let number = snapshot.number;
    match read_back(&gh, snapshot).await {
        Ok(now) if now.queued => Ok(true),
        Ok(now) => {
            let repository = crate::pr::parse_url(url)
                .map(|repo| format!("{}/{}", repo.owner, repo.name))
                .unwrap_or_else(|_| "its repository".to_owned());
            bail!(
                "PR #{number} is not in the merge queue; GitHub's merge state for it is {}. {repository} has auto-merge turned off, so merge_pr asked GitHub to add it to the queue directly, and that failed: {failure}",
                now.merge_state
            )
        }
        Err(read) => bail!(
            "PR #{number} may or may not be in the merge queue: asking GitHub to add it failed ({failure}), and reading it back failed too ({}). Check the PR with pr_status before calling merge_pr again.",
            command_text(&read)
        ),
    }
}

/// The text of a failed `gh` call: what `gh` printed, without the command
/// line it ran, which for a GraphQL call holds the whole query.
pub(crate) fn command_text(error: &anyhow::Error) -> String {
    match error
        .chain()
        .find_map(|cause| cause.downcast_ref::<CommandFailure>())
    {
        Some(failure) if failure.timed_out => "gh timed out".to_owned(),
        Some(failure) if !failure.stderr.trim().is_empty() => failure.stderr.trim().to_owned(),
        Some(_) => "gh failed with no error output".to_owned(),
        None => format!("{error:#}"),
    }
}

/// The mutation that adds a pull request to its base branch's merge queue,
/// at its current head only.
const ENQUEUE: &str = "mutation($id:ID!,$head:GitObjectID){enqueuePullRequest(input:{pullRequestId:$id,expectedHeadOid:$head}){mergeQueueEntry{state position}}}";

/// Adds the PR in `snapshot` to its merge queue with `enqueuePullRequest`,
/// at the head it was read at. Succeeds only when GitHub returns the queue
/// entry; any other answer, or none, is an error that says nothing about
/// whether GitHub queued it.
async fn enqueue<F, Fut>(gh: &F, snapshot: &crate::pr::Snapshot) -> Result<()>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    if snapshot.node_id.is_empty() {
        bail!("GitHub gave no node id for the PR to queue it by");
    }
    let answer = gh(vec![
        "api".to_owned(),
        "graphql".to_owned(),
        "-f".to_owned(),
        format!("query={ENQUEUE}"),
        "-f".to_owned(),
        format!("id={}", snapshot.node_id),
        "-f".to_owned(),
        format!("head={}", snapshot.head),
    ])
    .await?;
    let answer: Value = serde_json::from_str(&answer)
        .with_context(|| format!("GitHub's answer was not JSON: {answer}"))?;
    if let Some(errors) = answer["errors"]
        .as_array()
        .filter(|errors| !errors.is_empty())
    {
        let messages: Vec<&str> = errors
            .iter()
            .filter_map(|error| error["message"].as_str())
            .collect();
        bail!("{}", messages.join("; "));
    }
    if answer["data"]["enqueuePullRequest"]["mergeQueueEntry"].is_object() {
        return Ok(());
    }
    bail!("GitHub answered without a merge queue entry: {answer}")
}

/// What one read of a PR shows of its merge-queue state.
struct QueueState {
    /// In the merge queue, or merged already.
    queued: bool,
    /// GitHub's `mergeStateStatus`.
    merge_state: String,
}

/// The read of a PR's queue entry and merge state after a failed
/// `enqueuePullRequest`.
const READ_BACK: &str = "query($id:ID!){node(id:$id){... on PullRequest{state mergeStateStatus mergeQueueEntry{state position}}}}";

/// Reads whether the PR in `snapshot` is in its merge queue now, with one
/// GraphQL read; an error when GitHub does not say.
async fn read_back<F, Fut>(gh: &F, snapshot: &crate::pr::Snapshot) -> Result<QueueState>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let answer = gh(vec![
        "api".to_owned(),
        "graphql".to_owned(),
        "-f".to_owned(),
        format!("query={READ_BACK}"),
        "-f".to_owned(),
        format!("id={}", snapshot.node_id),
    ])
    .await?;
    let answer: Value = serde_json::from_str(&answer)
        .with_context(|| format!("GitHub's answer was not JSON: {answer}"))?;
    let pr = &answer["data"]["node"];
    let Some(merge_state) = pr["mergeStateStatus"].as_str() else {
        bail!("GitHub's answer did not show the PR: {answer}");
    };
    Ok(QueueState {
        queued: pr["mergeQueueEntry"].is_object() || pr["state"] == "MERGED",
        merge_state: merge_state.to_owned(),
    })
}

/// Whether `error` is GitHub refusing auto-merge because the repository
/// has it turned off. `gh pr merge` prints GitHub's error as `GraphQL:
/// <message> (<path>)` and leaves out its type, which for this refusal is
/// the generic `UNPROCESSABLE` anyway, so the message and the mutation's
/// path are what tell it apart.
fn auto_merge_refused(error: &anyhow::Error) -> bool {
    // What gh said, which its message may withhold (`command_says`).
    command_says(error, |said| {
        let text = said.to_ascii_lowercase();
        text.contains("auto merge is not allowed") && text.contains("enablepullrequestautomerge")
    })
}

/// The error for a PR its repository's turned-off auto-merge kept from
/// arming, with no merge queue to add it to: what it waits on, as far as
/// its snapshot tells, and when to call `merge_pr` again.
fn auto_merge_off(snapshot: &crate::pr::Snapshot) -> anyhow::Error {
    let repository = crate::pr::parse_url(&snapshot.url)
        .map(|repo| format!("{}/{}", repo.owner, repo.name))
        .unwrap_or_else(|_| "its repository".to_owned());
    let waiting = waiting_on(snapshot);
    let state = if waiting.is_empty() {
        format!(
            "PR #{} is not ready to merge (GitHub's merge state for it is {})",
            snapshot.number, snapshot.merge_state
        )
    } else {
        format!(
            "PR #{} is not ready to merge yet: it waits on {}",
            snapshot.number,
            waiting.join("; ")
        )
    };
    anyhow::anyhow!(
        "{state}. {repository} has auto-merge turned off, so River Pilot cannot arm it to merge once it is ready. Call merge_pr again when it is: watch_pr with until required_checks_settled and review_changed says when."
    )
}

pub async fn gh_on(
    _machine: &Machine,
    operation: &Operation,
    cwd: &str,
    args: &[&str],
) -> Result<String> {
    gh(operation, cwd, args).await
}

/// Where a thread's `gh` calls run: the data directory.
pub(crate) async fn gh_place(core: &Core, id: &str) -> Result<(Machine, String)> {
    let state = &core.state;
    state.store.lock().thread(id)?;
    Ok((Machine, state.root.to_string_lossy().into_owned()))
}

/// How stale a shared poll may be for `pr_status` and `pr_check_log`.
const PR_STATUS_MAX_AGE: Duration = Duration::from_secs(5);

/// How stale a shared poll may be for the regular background PR refresh.
const PR_REFRESH_MAX_AGE: Duration = Duration::from_secs(30);

async fn read_pr(cwd: &str, url: &str, max_age: Duration) -> Result<Value> {
    Ok(crate::pr_poller::pollers()
        .fresh(cwd, url, max_age)
        .await?
        .record())
}

async fn resolve_pr(
    core: &Core,
    id: &str,
    input: &Value,
    peer_policy: Option<(&crate::action::Actor, &crate::session::CallPolicy)>,
) -> Result<String> {
    let state = &core.state;
    if let Some(url) = input["url"].as_str().filter(|url| !url.trim().is_empty()) {
        crate::pr::parse_url(url)?;
        if let Some((pa, pp)) = peer_policy {
            let reader = state.reader.lock();
            let (withheld, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
            if reader.pr_url_is_withheld(url, &withheld)? {
                bail!("Peer does not support all flags on this pull request");
            }
        }
        return Ok(url.to_owned());
    }
    // Resolve implicit attachment and check ownership inside one SQLite snapshot so a concurrent
    // `detach_pr` cannot bypass peer authorization.
    if let Some((pa, pp)) = peer_policy {
        let reader = state.reader.lock();
        let snapshot = read_snapshot(&reader.conn)?;
        let (withheld, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
        if let Some(url) = reader.attached_pr(id)? {
            if reader.pr_url_is_withheld(&url, &withheld)? {
                bail!("Peer does not support all flags on this pull request");
            }
            return Ok(url);
        }
        drop(snapshot);
        drop(reader);
    } else if let Some(url) = state.store.lock().attached_pr(id)? {
        return Ok(url);
    }
    let discovered = discover_prs(core, id).await?;
    let url = discovered[0]["url"]
        .as_str()
        .context(
            "No PR is attached to this thread and none is open for its branch; pass the PR URL",
        )?
        .to_owned();
    if let Some((pa, pp)) = peer_policy {
        let reader = state.reader.lock();
        let (withheld, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
        if reader.pr_url_is_withheld(&url, &withheld)? {
            bail!("Peer does not support all flags on this pull request");
        }
    }
    Ok(url)
}

async fn discover_prs(core: &Core, id: &str) -> Result<Value> {
    // One operation: its git commands share one reading
    // (`crate::credentials::Operation`).
    let operation = Operation::new();
    let state = &core.state;
    let thread = state.store.lock().thread(id)?;
    if let Some(remote) = &thread.remote {
        bail!(
            "Thread {id} ran on {remote} over ssh in an earlier River Pilot; its branch is on that machine, so change its workspace to a folder here before looking for pull requests"
        );
    }
    let machine = Machine;
    let check = crate::team_sharing::load_sandboxed_git_check(&state.root, &state.store).await;
    let cwd = thread.cwd;
    let workspace =
        inspect_workspace_in_mode(&machine, &operation, &cwd, Some((&check, Some(id)))).await?;
    let branch = workspace.branch.context("No branch is checked out")?;
    let output = gh_on(
        &machine,
        &operation,
        &cwd,
        &[
            "pr",
            "list",
            "--head",
            &branch,
            "--state",
            "open",
            "--json",
            "url,title,number,headRefName,headRepositoryOwner",
        ],
    )
    .await
    .inspect_err(|_| crate::github_cli::blocked(core))?;
    serde_json::from_str::<Value>(&output).context("decoding discovered PRs")
}

/// Runs `program` in `cwd` within 30 seconds; fails with its stderr on a
/// nonzero exit.
pub async fn run(operation: &Operation, program: &str, cwd: &str, args: &[&str]) -> Result<String> {
    run_within(operation, Duration::from_secs(30), program, cwd, args).await
}

/// The thread a command runs for, and the fence its processes start in.
/// The command is marked as the thread's tool, as a shell tool's processes
/// are, so Kill thread and tools and a daemon's stop find what it started (a
/// Git hook's children, say) even outside its process group.
#[derive(Clone)]
pub(crate) struct ToolOwner {
    pub(crate) thread: String,
    /// Where the thread's mark file is (`river_pilot_harness::ops::mark_tool`).
    pub(crate) dir: std::path::PathBuf,
    pub(crate) spawns: std::sync::Arc<river_pilot_harness::ops::SpawnFence>,
}

impl ToolOwner {
    /// The owner of what is run for thread `thread_id`. The thread is one a
    /// daemon's stop sweeps from now on.
    pub(crate) fn of(core: &Core, thread_id: &str) -> Self {
        core.state.agent.sweep_at_shutdown(thread_id);
        Self {
            thread: thread_id.to_owned(),
            dir: core.state.root.join("captures").join(thread_id),
            spawns: core.state.agent.host_spawns(),
        }
    }
}

tokio::task_local! {
    /// Who the commands this task runs are for: set around each host tool
    /// call (`RiverPilotHost::call`) and given to work it hands to another task
    /// (`spawn_owned`), since a task-local does not follow a spawn.
    pub(crate) static TOOL_OWNER: ToolOwner;

    /// Set around a `git` that must not hear what this process was started with.
    static ONLY_GIVEN_GIT_ENV: ();
}

/// Whether `name` is a variable that tells Git, or a helper it starts, what to
/// do: a folder, a setting, a program to run, a file to trace to. Not one that
/// only says which certificates to trust.
fn steers_git(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_uppercase();
    let steers = ["GIT_", "GCM_", "SSH_ASKPASS"]
        .iter()
        .any(|start| name.starts_with(start));
    steers && !matches!(&*name, "GIT_SSL_CAINFO" | "GIT_SSL_CAPATH")
}

/// Whether the command being run is one of [`git_with_stdin`] and does not get
/// `name` from this process.
pub(crate) fn is_kept_from_git(name: &std::ffi::OsStr) -> bool {
    ONLY_GIVEN_GIT_ENV.try_with(|()| ()).is_ok() && steers_git(name)
}

/// Takes from `command` what [`is_kept_from_git`].
pub(crate) fn drop_outer_git_env(command: &mut river_pilot_harness::environment::Grouped) {
    for (name, _) in std::env::vars_os().filter(|(name, _)| is_kept_from_git(name)) {
        command.env_remove(name);
    }
}

/// Runs `task` on its own, for thread `thread_id`: the owner is taken here,
/// where the work is handed off, so every command the task runs is the
/// thread's, whoever asked for it.
pub(crate) fn spawn_owned(
    core: &Core,
    thread_id: &str,
    task: impl std::future::Future<Output = ()> + Send + 'static,
) {
    let owner = ToolOwner::of(core, thread_id);
    core.runtime().spawn(TOOL_OWNER.scope(owner, task));
}

#[cfg(test)]
thread_local! {
    /// Each command `run_within` started on this thread, with its limit.
    pub(crate) static STARTED: std::cell::RefCell<Vec<(String, Duration)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) async fn run_within(
    operation: &Operation,
    limit: Duration,
    program: &str,
    cwd: &str,
    args: &[&str],
) -> Result<String> {
    run_within_env(operation, limit, program, cwd, args, &[]).await
}

pub(crate) async fn run_within_env(
    operation: &Operation,
    limit: Duration,
    program: &str,
    cwd: &str,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Result<String> {
    run_raw(operation, limit, program, cwd, args, envs)
        .await
        .map(|s| s.trim().into())
}

/// `run_within_env` with the output exactly as the program wrote it.
pub(crate) fn run_raw<'a>(
    operation: &'a Operation,
    limit: Duration,
    program: &'a str,
    cwd: &'a str,
    args: &'a [&'a str],
    envs: &'a [(&'a str, &'a str)],
) -> river_pilot_harness::tools::BoxFuture<'a, Result<String>> {
    Box::pin(run_raw_with_stdin(
        operation, limit, program, cwd, args, envs, None,
    ))
}

/// Outcome of [`run_raw_bounded`] when a command fails or overflows its output
/// budget while streaming.
pub(crate) enum BoundedOutputError {
    /// Stdout exceeded the caller's byte or NUL-record budget; the child group
    /// was terminated before buffering the rest of the stream.
    Budget(anyhow::Error),
    /// The command could not start, timed out, or exited non-zero.
    Failed(anyhow::Error),
}

/// Runs `program` in `cwd` with `envs`, streaming stdout up to
/// `max_stdout_bytes` and `max_nul_records` NUL delimiters. If either limit is
/// exceeded while reading, the pipes and child group are dropped immediately
/// (killing and reaping the process) without buffering the rest of stdout.
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper mirroring run_raw with explicit byte and record bounds"
)]
pub(crate) async fn run_raw_bounded(
    operation: &Operation,
    limit: Duration,
    program: &str,
    cwd: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    max_stdout_bytes: usize,
    max_nul_records: usize,
) -> std::result::Result<Vec<u8>, BoundedOutputError> {
    use tokio::io::AsyncReadExt as _;

    const MAX_STDERR_BYTES: usize = 64 * 1024;
    #[cfg(test)]
    STARTED.with(|started| {
        started
            .borrow_mut()
            .push((format!("{program} {}", args.join(" ")), limit));
    });
    let (before, mut child) = spawn_run_command(operation, program, cwd, args, envs, false)
        .await
        .map_err(BoundedOutputError::Failed)?;
    let stdout_pipe = child.take_stdout();
    let stderr_pipe = child.take_stderr();
    let read_result = timeout(limit, async {
        let read_stdout = async move {
            let mut out = Vec::new();
            let mut nuls = 0usize;
            if let Some(mut pipe) = stdout_pipe {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = pipe
                        .read(&mut buf)
                        .await
                        .with_context(|| format!("reading stdout of {program} in {cwd}"))
                        .map_err(BoundedOutputError::Failed)?;
                    if n == 0 {
                        break;
                    }
                    nuls = nuls.saturating_add(buf[..n].iter().filter(|&&b| b == 0).count());
                    if nuls > max_nul_records {
                        return Err(BoundedOutputError::Budget(anyhow::anyhow!(
                            "Workspace file scan exceeded {max_nul_records} raw entries: {cwd}"
                        )));
                    }
                    if out.len().saturating_add(n) > max_stdout_bytes {
                        return Err(BoundedOutputError::Budget(anyhow::anyhow!(
                            "Workspace file scan output exceeded {max_stdout_bytes} bytes: {cwd}"
                        )));
                    }
                    out.extend_from_slice(&buf[..n]);
                }
            }
            Ok::<Vec<u8>, BoundedOutputError>(out)
        };
        let read_stderr = async move {
            let mut err = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                let mut buf = vec![0u8; 4096];
                loop {
                    match pipe.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let room = MAX_STDERR_BYTES.saturating_sub(err.len());
                            if room > 0 {
                                err.extend_from_slice(&buf[..n.min(room)]);
                            }
                        }
                    }
                }
            }
            Ok::<Vec<u8>, BoundedOutputError>(err)
        };
        let wait_child = async {
            child
                .wait()
                .await
                .with_context(|| format!("running {program} in {cwd}"))
                .map_err(BoundedOutputError::Failed)
        };
        tokio::try_join!(read_stdout, read_stderr, wait_child)
    })
    .await;

    let (stdout, mut stderr, status) = match read_result {
        Ok(Ok(parts)) => parts,
        Ok(Err(err)) => {
            drop(child);
            return Err(err);
        }
        Err(_) => {
            drop(child);
            return Err(BoundedOutputError::Failed(
                anyhow::Error::new(CommandFailure::timeout()).context(format!(
                    "{program} {} timed out after {}s in {cwd}; inspect state before retrying",
                    crate::credentials::scrub(&args.join(" ")),
                    limit.as_secs()
                )),
            ));
        }
    };
    before.scrub(&mut stderr);
    if !status.success() {
        let said = String::from_utf8_lossy(&stderr).into_owned();
        let mut scrubbed = before.stderr(program, cwd, &said, envs).await;
        if scrubbed.starts_with(crate::credentials::WITHHELD) && crate::pr::rate_limited(&said) {
            scrubbed = format!("GitHub's rate limit refused it. {scrubbed}");
        }
        let line = crate::credentials::scrub(&args.join(" "));
        return Err(BoundedOutputError::Failed(
            anyhow::Error::new(CommandFailure::failed(scrubbed.clone(), said))
                .context(format!("{program} {line} failed in {cwd}: {scrubbed}")),
        ));
    }
    Ok(stdout)
}

async fn spawn_run_command<'a>(
    operation: &'a Operation,
    program: &str,
    cwd: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    has_stdin: bool,
) -> Result<(
    crate::credentials::Before<'a>,
    river_pilot_harness::environment::GroupChild,
)> {
    // The configuration is read before the command starts, once for the
    // operation: what its words are checked against if it fails
    // (`crate::credentials::Operation`).
    let before = operation.before(program, args, cwd, envs).await;
    let mut command = river_pilot_harness::environment::grouped(program).await?;
    let cwd_dir = river_pilot_installer::ipc::strip_windows_verbatim(std::path::PathBuf::from(cwd));
    drop_outer_git_env(&mut command);
    command
        .args(args)
        .envs(envs.iter().copied())
        .current_dir(&cwd_dir)
        .stdin(if has_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // `GIT_CONFIG` applies ONLY to `git config` (not `git diff`/`git fetch`),
    // so an inherited `GIT_CONFIG=/dev/null` would blind helper discovery and
    // admission probes while leaving repo helpers active in subsequent Git
    // commands. Strip it on every `git` invocation.
    if Path::new(program)
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("git"))
    {
        command.as_std_mut().env_remove("GIT_CONFIG");
    }
    // A command given up on, by its timeout or by the daemon stopping under
    // it, takes what it started with it: a Git hook's children, say.
    let owner = TOOL_OWNER.try_with(ToolOwner::clone).ok();
    if let Some(owner) = &owner {
        river_pilot_harness::ops::mark_tool(command.as_std_mut(), &owner.thread, &owner.dir)?;
    }
    let mut spawn = || command.spawn(river_pilot_harness::environment::Leftovers::Keep);
    let child = match &owner {
        Some(owner) => owner.spawns.spawn(spawn),
        None => spawn(),
    }
    .map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound
            && cwd_dir.is_dir()
            && std::path::Path::new(program)
                .file_stem()
                .is_some_and(|name| name.eq_ignore_ascii_case("gh"))
        {
            anyhow::Error::new(error).context(
                "GitHub CLI (gh) is not installed; install it from https://cli.github.com and run `gh auth login` to use GitHub features",
            )
        } else {
            anyhow::Error::new(error).context(format!("starting {program} in {cwd}"))
        }
    })?;
    Ok((before, child))
}

async fn run_raw_with_stdin(
    operation: &Operation,
    limit: Duration,
    program: &str,
    cwd: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&[u8]>,
) -> Result<String> {
    #[cfg(test)]
    STARTED.with(|started| {
        started
            .borrow_mut()
            .push((format!("{program} {}", args.join(" ")), limit));
    });
    let (before, mut child) =
        spawn_run_command(operation, program, cwd, args, envs, stdin.is_some()).await?;
    let stdin_pipe = child.take_stdin();
    let mut output = match timeout(limit, async {
        let write_stdin = async move {
            if let (Some(mut pipe), Some(bytes)) = (stdin_pipe, stdin) {
                use tokio::io::AsyncWriteExt as _;
                if let Err(err) = pipe.write_all(bytes).await
                    && err.kind() != std::io::ErrorKind::BrokenPipe
                {
                    return Err(err);
                }
                let _ = pipe.shutdown().await;
            }
            Ok::<(), std::io::Error>(())
        };
        let (write_res, out_res) = tokio::join!(write_stdin, child.output());
        let output = out_res.with_context(|| format!("running {program} in {cwd}"))?;
        if output.status.success() {
            write_res.with_context(|| format!("writing stdin to {program} in {cwd}"))?;
        }
        Ok::<std::process::Output, anyhow::Error>(output)
    })
    .await
    {
        Ok(res) => res?,
        Err(_) => {
            return Err(
                anyhow::Error::new(CommandFailure::timeout()).context(format!(
                    "{program} {} timed out after {}s in {cwd}; inspect state before retrying",
                    crate::credentials::scrub(&args.join(" ")),
                    limit.as_secs()
                )),
            );
        }
    };
    // No credential in its environment survives in its words
    // (`credentials::Before::scrub`); stdout is data, read as printed.
    before.scrub(&mut output.stderr);
    if !output.status.success() {
        const MAX_FAILED_STDOUT_BYTES: usize = 64 * 1024;
        // Scrub before truncating so a secret straddling the cap cannot survive
        // partially unredacted; `stdout` stays private on `CommandFailure`.
        before.scrub(&mut output.stdout);
        // A failure's words can be stored or sent on, and git's can quote a
        // remote's credentials: whether they go is decided here, where the
        // message is made (`crate::credentials`).
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        let stdout_cap = output.stdout.len().min(MAX_FAILED_STDOUT_BYTES);
        let stdout = String::from_utf8_lossy(&output.stdout[..stdout_cap]).into_owned();
        let mut stderr = before.stderr(program, cwd, &said, envs).await;
        // Where gh's words are withheld, a rate limit is still named, in
        // River Pilot's words: every caller that stores the message or reads it
        // back (`pr_poller`, `status_board`) knows a rate limit by them.
        if stderr.starts_with(crate::credentials::WITHHELD) && crate::pr::rate_limited(&said) {
            stderr = format!("GitHub's rate limit refused it. {stderr}");
        }
        let line = crate::credentials::scrub(&args.join(" "));
        return Err(anyhow::Error::new(CommandFailure::failed_with_stdout(
            stderr.clone(),
            said,
            stdout,
        ))
        .context(format!("{program} {line} failed in {cwd}: {stderr}")));
    }
    String::from_utf8(output.stdout).context("command returned invalid UTF-8")
}

pub(crate) fn record_pr_status(
    core: &Core,
    caller: &str,
    url: &str,
    current: &crate::pr_poller::Current,
) -> Result<()> {
    if let Some(note) = &current.note {
        record_pr_failure(core, caller, url, note);
        Ok(())
    } else {
        record_pr(core, caller, current.snapshot.record())
    }
}

/// Keep the last observed PR but stop presenting it as fresh. Failure to save
/// the observation must not replace the original GitHub error.
pub(crate) fn record_pr_failure(core: &Core, caller: &str, url: &str, error: &str) {
    crate::github_cli::blocked(core);
    let result = {
        let mut store = core.state.store.lock();
        // An approval may have no attachment, and a cached reply with a note
        // still returns success to the decision refresh loop.
        if let Some(normalized) = crate::needs_human::pr_url(url)
            && let Err(err) = store.record_decision_pr_error(&normalized, error)
        {
            warn!(%err, "recording a failed decision PR poll");
        }
        store
            .pr_error(caller, url, error)
            .and_then(|()| store.pr_owner(caller))
    };
    match result {
        Ok(owner) => {
            let _ = core.emit("river-pilot-changed", &owner);
            let _ = crate::needs_human::emit(core);
        }
        Err(error) => warn!(%error, "recording a failed PR poll"),
    }
}

/// Saves a fresh PR snapshot on the owner resolved from `caller` and tells
/// the owner's watchers when the PR left the open state.
pub(crate) fn record_pr(core: &Core, caller: &str, pr: Value) -> Result<()> {
    let state = &core.state;
    let (owner, digests) = {
        let mut store = state.store.lock();
        store.observe_needs_pr(&pr)?;
        let owner = store.pr_owner(caller)?;
        let was_open = crate::store::rows(
            &store.conn,
            "SELECT json_quote(json_extract(body,'$.state')) FROM prs WHERE id=?1 AND thread_id=?2",
            rusqlite::params![required(&pr, "id")?, owner],
        )?
        .pop()
        .is_some_and(|state| state == "OPEN");
        if !store.refresh_pr(&owner, pr.clone())? {
            drop(store);
            return crate::needs_human::emit(core);
        }
        let digests = if was_open && pr["state"] != "OPEN" {
            store.watch_pr(&owner, &pr)?
        } else {
            Vec::new()
        };
        (owner, digests)
    };
    crate::needs_human::emit(core)?;
    crate::delegation::deliver_watches(core, digests);
    if owner != caller {
        core.emit("river-pilot-changed", &owner)?;
    }
    let driver: String = state.store.lock().conn.query_row(
        "SELECT coalesce(json_extract(body,'$.via'),thread_id) FROM prs WHERE id=?1",
        [required(&pr, "id")?],
        |row| row.get(0),
    )?;
    let refreshed = state.store.lock().refresh_open_task(&driver)?;
    if let Some((thread, recipients)) = refreshed {
        crate::warps::emit_thread(core, &thread)?;
        if !recipients.is_empty() {
            state.agent.wake_recipients(core, &driver)?;
        }
    }
    let threads = state.store.lock().pr_threads(required(&pr, "id")?)?;
    crate::waiting::refresh(core, &threads)
}

/// A click on Refresh must not reuse a snapshot from before the click.
pub(crate) fn pr_refresh_max_age(automatic: bool, interval: chrono::TimeDelta) -> Duration {
    if !automatic {
        Duration::ZERO
    } else if interval < crate::needs_human::REFRESH_INTERVAL {
        PR_STATUS_MAX_AGE
    } else {
        PR_REFRESH_MAX_AGE
    }
}

/// Reads thread `id`'s attached PRs from GitHub and records them: every
/// one, or with `automatic` only the open ones due a read
/// (`needs_human::refresh_interval`). Returns how many it read, or `None`
/// when a refresh of the thread is already under way.
async fn refresh_thread_prs(
    core: &Core,
    id: &str,
    automatic: bool,
    peer_policy: Option<(&crate::action::Actor, &crate::session::CallPolicy)>,
) -> Result<Option<usize>> {
    let state = &core.state;
    if !state.refreshing_prs.lock().insert(id.to_owned()) {
        return Ok(None);
    }
    let _refresh = PrRefresh { state, id };
    let prs = {
        let reader = state.reader.lock();
        let withheld = match peer_policy {
            Some((pa, pp)) => crate::session::peer_withheld_threads(&reader, pa, pp)?.0,
            None => std::collections::HashSet::new(),
        };
        reader
            .prs(id)?
            .into_iter()
            .filter(|pr| {
                withheld.is_empty()
                    || (pr["threadId"]
                        .as_str()
                        .is_none_or(|tid| !withheld.contains(tid))
                        && pr["via"].as_str().is_none_or(|tid| !withheld.contains(tid)))
            })
            .collect::<Vec<_>>()
    };
    let now = crate::store::utc_now();
    let (_, cwd) = gh_place(core, id).await?;
    let mut due = Vec::new();
    for pr in &prs {
        let interval = crate::needs_human::refresh_interval(pr);
        if automatic {
            let recent = pr["lastCheckedAt"]
                .as_str()
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .is_some_and(|at| chrono::Utc::now().signed_duration_since(at) < interval);
            if pr["state"] != "OPEN"
                || recent
                || pr["retryAt"].as_str().is_some_and(|at| at > now.as_str())
            {
                continue;
            }
        }
        let max_age = pr_refresh_max_age(automatic, interval);
        due.push((required(pr, "id")?, required(pr, "url")?, max_age));
    }
    let results = futures_util::future::join_all(due.into_iter().map(|(pr_id, url, max_age)| {
        let cwd = &cwd;
        async move {
            match read_pr(cwd, url, max_age).await {
                Ok(value) => record_pr(core, id, value),
                Err(error) => {
                    crate::github_cli::blocked(core);
                    state
                        .store
                        .lock()
                        .pr_error(id, pr_id, &format!("{error:#}"))
                }
            }
        }
    }))
    .await;
    let read = results.len();
    for result in results {
        result?;
    }
    Ok(Some(read))
}

/// The daemon's own periodic refresh of thread `id`'s open PRs. Unlike the
/// `refresh_prs` operation it answers no one, so it builds no `details`:
/// that reads every record of the thread on a shared reader, seconds for a
/// thread with years of requests and peer events, and the loop asks it of
/// every thread with an open PR every minute. A thread none of whose PRs
/// was due is left as it was, so it announces no change either.
pub(crate) async fn refresh_prs_in_background(core: &Core, id: &str) -> Result<()> {
    if refresh_thread_prs(core, id, true, None)
        .await?
        .is_none_or(|read| read == 0)
    {
        return Ok(());
    }
    announce_change(core, id, "refresh_prs")
}

struct PrRefresh<'a> {
    state: &'a State,
    id: &'a str,
}
impl Drop for PrRefresh<'_> {
    fn drop(&mut self) {
        self.state.refreshing_prs.lock().remove(self.id);
    }
}

/// Every active plan in a cross-host plan index, in the compact form
/// `read_activity` gives a thread acting for the user.
fn active_plans(index: &Value) -> Value {
    let titles: std::collections::HashMap<&str, &Value> = index["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|thread| Some((thread["id"].as_str()?, &thread["title"])))
        .collect();
    let plans: Vec<Value> = index["plans"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|plan| {
            plan["kind"] == "plan" && plan["state"] != "completed" && plan["trashed"] != true
        })
        .map(|plan| {
            let owner = plan["threadId"].as_str().unwrap_or_default();
            json!({
                "id": plan["id"],
                "title": plan["title"],
                "threadId": owner,
                "owner": titles.get(owner).copied().cloned().unwrap_or(Value::Null),
                "revision": plan["revision"],
                "builtRevision": plan["builtRevision"],
                "at": plan["at"],
            })
        })
        .collect();
    json!({"plans": plans, "unreachable": index["unreachable"]})
}

/// Marks `details` of a thread another host owns as read from this daemon's
/// replica, which holds none of the owner's events: its `stats`, such as
/// `skillsRead`, are not the thread's, so a window keeps the owner's last ones.
fn from_replica(core: &Core, id: &str, mut details: Value) -> Value {
    if matches!(crate::peers::owner(core, id), crate::peers::Owner::Peer(_)) {
        details["ownerOffline"] = json!(true);
    }
    details
}
