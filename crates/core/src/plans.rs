use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    delegation::{Caller, RequestState, WorkRequest},
    journal::JournalActor,
    model::{Delegation, Placement, Workspace},
    queue::{QueueState, QueuedMessage},
    records::required,
    store::{Store, rows},
    team_sharing::{WarpGate, WarpWriteTarget::Delegate, authorize_warp_write},
};

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct PlanTask {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub status: TaskStatus,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PlanState {
    #[default]
    Active,
    Completed,
}

#[derive(Deserialize, JsonSchema)]
pub struct CreatePlan {
    /// Plan name, ≤40 characters; put task details in overview or plan.
    #[serde(deserialize_with = "crate::tools::deserialize_title")]
    pub name: String,
    pub overview: String,
    pub plan: String,
    #[serde(default)]
    pub todos: Vec<PlanTask>,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdatePlan {
    pub id: String,
    pub revision: u64,
    /// Plan name, ≤40 characters; put task details in overview or plan.
    #[serde(default, deserialize_with = "crate::tools::deserialize_optional_title")]
    pub name: Option<String>,
    pub overview: Option<String>,
    pub plan: Option<String>,
    pub todos: Option<Vec<PlanTask>>,
    pub state: Option<PlanState>,
}

#[derive(Deserialize, JsonSchema)]
pub struct DelegatePlan {
    /// Plan owned by this thread. Read it before delegating.
    pub plan: String,
    pub revision: u64,
    /// The new thread's task and necessary context. Delegation does not grant implementation or other permissions.
    pub prompt: String,
    /// Thread name, ≤40 characters; put task details in prompt. Omit to use the plan's title.
    #[serde(default, deserialize_with = "crate::tools::deserialize_optional_title")]
    pub title: Option<String>,
    /// Tokens; one of the model's listed tiers (e.g. 1000000 for a 1m window); omit for the model's default.
    pub context_window: Option<u64>,
    #[serde(default)]
    pub relationship: DelegateRelationship,
}

#[derive(Clone, Copy, Default, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum DelegateRelationship {
    #[default]
    TopLevel,
    Child,
}

impl Store {
    /// The document a thread saves for `document`: a bare plan id is the
    /// plan, as `artifact:<id>`. A bare id that names no plan is refused.
    pub fn document_ref(&self, document: &str) -> Result<String> {
        if Uuid::parse_str(document).is_err() {
            return Ok(document.to_owned());
        }
        let known: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM artifacts WHERE id=?1)",
            [document],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            known,
            "No plan or document {document}: open a plan as artifact:<id>, or a file by its path"
        );
        Ok(format!("artifact:{document}"))
    }

    /// Rewrites documents saved as a bare plan id to `artifact:<id>`, and
    /// clears a bare id that names no plan, which the window would
    /// otherwise try to open as a file on every load.
    pub(crate) fn repair_bare_documents(&mut self) -> Result<()> {
        let rows: Vec<(String, String)> = {
            let mut statement = self.conn.prepare(
                "SELECT id, json_extract(body,'$.document') FROM threads WHERE length(json_extract(body,'$.document'))=36 AND id IN owned",
            )?;
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (id, document) in rows {
            if Uuid::parse_str(&document).is_err() {
                continue;
            }
            let repaired = self.document_ref(&document).unwrap_or_default();
            tracing::debug!(thread = %id, %document, %repaired, "repaired a document saved as a bare id");
            self.conn.execute(
                "UPDATE threads SET body=json_set(body,'$.document',?2) WHERE id=?1",
                params![id, repaired],
            )?;
        }
        Ok(())
    }

    pub(crate) fn delegate_plan_authorized(
        &mut self,
        id: &str,
        i: DelegatePlan,
        g: WarpGate<'_>,
    ) -> Result<Value> {
        self.with_journal_actor(JournalActor::Thread(id.to_owned()), |s| {
            s.delegate_plan_attributed(id, i, g)
        })
    }

    fn delegate_plan_attributed(
        &mut self,
        owner: &str,
        input: DelegatePlan,
        gate: WarpGate<'_>,
    ) -> Result<Value> {
        self.writable(owner)?;
        let source = self.thread(owner)?;
        if source.placement == Placement::Retired || source.setup.is_some() {
            bail!("Activate this thread and finish workspace setup before delegating a plan");
        }
        if input.prompt.trim().is_empty() {
            bail!("Delegate requires a nonempty task for the new thread");
        }
        let mut plan = self.reviewed_plan(owner, &input.plan, input.revision)?;
        if plan["trashed"] == true || plan["state"] == "completed" {
            bail!("Restore or reopen this plan before delegating it");
        }
        let workspace: Workspace = serde_json::from_value(
            rows(
                &self.conn,
                "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
                [owner],
            )?
            .pop()
            .context("Source thread has no saved workspace")?,
        )?;
        crate::legacy::require_local(&source, "Delegating a plan")?;
        if let Some(remote) = &workspace.remote {
            bail!(
                "Delegating a plan needs a workspace on this machine, but the source's workspace is on {remote} from an earlier River Pilot; change its workspace to a folder here first"
            );
        }
        let id = Uuid::new_v4().to_string();
        let title = input
            .title
            .as_deref()
            .unwrap_or(required(&plan, "title")?)
            .to_owned();
        crate::tools::validate_title(&title)?;
        // Called on the store lock, which worktree cleanup holds to read
        // who is bound to a worktree it fenced.
        crate::worktree_cleanup::admit(&workspace.cwd)?;
        let mut thread = self.new_thread(&id, &title, &workspace)?;
        thread.flags = crate::modules::inherited_thread_flags(&self.host, &source);
        thread.model = source.model.clone();
        thread.effort = source.effort.clone();
        thread.context_window = input.context_window;
        thread.document = format!("artifact:{}", input.plan);
        let new_warp = if source.warp.is_none() {
            Some(self.new_warp(&source.title)?)
        } else {
            None
        };
        thread.warp = source
            .warp
            .clone()
            .or_else(|| new_warp.as_ref().map(|warp| warp.id.clone()));
        if input.relationship == DelegateRelationship::Child {
            thread.parent = Some(owner.to_owned());
            thread.delegation = Some(Delegation::Working);
            thread.placement = source.placement;
        }
        let threads = self.threads()?;
        let family = self.family(owner)?;
        let lineage = self.thread_lineage(owner)?;
        let warp_family =
            self.family(&lineage.last().context("Source thread has no lineage")?.id)?;
        thread.position = threads
            .iter()
            .filter(|other| {
                other.placement == thread.placement
                    && if thread.parent.is_some() {
                        family.contains(&other.id)
                    } else {
                        other.warp == thread.warp
                            || (new_warp.is_some() && warp_family.contains(&other.id))
                    }
            })
            .map(|other| other.position)
            .max()
            .map_or(thread.position, |position| position + 1);
        let mut previous_owners: Vec<String> = serde_json::from_value(
            plan.get("previousOwners")
                .cloned()
                .unwrap_or_else(|| json!([])),
        )?;
        if !previous_owners.iter().any(|previous| previous == owner) {
            previous_owners.push(owner.to_owned());
        }
        let revision = plan["revision"]
            .as_i64()
            .and_then(|revision| revision.checked_add(1))
            .context("Plan revision exceeds SQLite's integer range")?;
        plan["previousOwners"] = json!(previous_owners);
        plan["threadId"] = json!(id);
        plan["revision"] = json!(revision);
        plan["at"] = json!(self.now()?);
        let prompt = format!(
            "You now own plan {} (revision {}), transferred from thread {owner}. Read it with read_thread and update the same plan, not a copy. The workspace is shared with the source thread. This handoff grants no new permissions; do not implement an unapproved plan.\n\n{}",
            input.plan, revision, input.prompt
        );
        let message = QueuedMessage {
            id: Uuid::new_v4().to_string(),
            thread_id: id.clone(),
            message: Some(crate::message::Message::Request {
                from: owner.to_owned(),
                text: prompt.clone(),
            }),
            prompt,
            skills: Vec::new(),
            attachments: Vec::new(),
            state: QueueState::Queued,
            answer_to: None,
            from: Some(owner.to_owned()),
            interrupted_at: None,
            scheduled: false,
            steer: false,
            joins: false,
        };
        let request = WorkRequest {
            id: message.id.clone(),
            thread_id: id.clone(),
            caller: Caller::Thread {
                thread: owner.to_owned(),
            },
            state: RequestState::Queued,
            skills: Vec::new(),
            resume: false,
            typed: false,
            joined: false,
            external_team_caller: None,
        };
        let warp_name = if let Some(warp) = &new_warp {
            Some(warp.name.clone())
        } else {
            thread
                .warp
                .as_deref()
                .map(|id| self.warp(id))
                .transpose()?
                .map(|warp| warp.name)
        };
        let transfer = json!({"plan":input.plan,"from":owner,"to":id,"revision":plan["revision"],"itemId":request.id,"warp":thread.warp,"warpName":warp_name});
        let tgt = Delegate(owner, new_warp.is_some());
        authorize_warp_write(self, gate, tgt, thread.warp.as_deref())?;
        let run_tx = |store: &mut Self| -> Result<usize> {
            let tx = store.conn.transaction()?;
            if let Some(warp) = &new_warp {
                tx.execute(
                    "INSERT INTO warps VALUES(?1,?2)",
                    params![warp.id, serde_json::to_string(warp)?],
                )?;
                for member in &warp_family {
                    tx.execute(
                        "UPDATE threads SET body=json_set(body,'$.warp',?2) WHERE id=?1",
                        params![member, warp.id],
                    )?;
                }
            }
            tx.execute("UPDATE threads SET body=json_set(body,'$.position',json_extract(body,'$.position')+1) WHERE json_extract(body,'$.placement')=?1 AND json_extract(body,'$.position')>=?2", params![serde_json::to_value(thread.placement)?.as_str(), thread.position])?;
            tx.execute(
                "INSERT INTO threads VALUES(?1,?2)",
                params![id, serde_json::to_string(&thread)?],
            )?;
            tx.execute(
                "INSERT INTO workspaces(thread_id,body) VALUES(?1,?2)",
                params![id, serde_json::to_string(&workspace)?],
            )?;
            tx.execute(
                "UPDATE artifacts SET thread_id=?2,body=?3 WHERE id=?1",
                params![input.plan, id, plan.to_string()],
            )?;
            let revoked_shares =
                crate::artifact_shares::on_plan_delegated_conn(&tx, &input.plan, &thread)?;
            tx.execute(
                "INSERT INTO artifact_revisions VALUES(?1,?2,?3)",
                params![input.plan, revision, plan.to_string()],
            )?;
            tx.execute("UPDATE threads SET body=json_set(body,'$.document','') WHERE id=?1 AND json_extract(body,'$.document')=?2", params![owner, thread.document])?;
            for participant in [owner, &id] {
                tx.execute(
                    "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'plan_delegated',?2,?3)",
                    params![participant, title, transfer.to_string()],
                )?;
            }
            tx.execute(
                "INSERT INTO queued_messages VALUES(?1,?2,?3)",
                params![message.id, id, serde_json::to_string(&message)?],
            )?;
            tx.execute(
                "INSERT INTO requests VALUES(?1,?2,?3)",
                params![request.id, id, serde_json::to_string(&request)?],
            )?;
            crate::store::sync_flag_schema_version_for_change(
                &tx,
                false,
                !thread.flags.is_empty(),
            )?;
            tx.commit()?;
            Ok(revoked_shares)
        };
        let revoked_shares = if self.conn.is_autocommit()
            && crate::artifact_shares::is_thread_blocked_for_sharing(&thread)
            && crate::artifact_shares::target_has_active_or_in_flight_shares_conn(
                &self.conn,
                "plan",
                &input.plan,
            )? {
            self.with_durable_commit(run_tx)?
        } else {
            run_tx(self)?
        };
        crate::store::record_flagged_thread(&self.host, &thread.id, &thread.flags);
        if revoked_shares > 0 {
            self.queue_share_revoke_notify(&thread.id);
        }
        Ok(json!({"thread":thread,"plan":plan,"requestId":request.id}))
    }

    pub fn create_plan(&mut self, owner: &str, input: Value) -> Result<Value> {
        let input: CreatePlan = serde_json::from_value(input).context("Invalid plan")?;
        validate_tasks(&input.todos)?;
        let plan = self.update_artifact(
            owner,
            &json!({
                "kind":"plan", "revision":0, "title":input.name, "summary":input.overview,
                "text":input.plan, "todos":input.todos,
            }),
        )?;
        self.patch(json!({"id":owner,"document":format!("artifact:{}", required(&plan, "id")?)}))?;
        Ok(plan)
    }

    pub fn update_plan(&mut self, owner: &str, input: Value) -> Result<Value> {
        let input: UpdatePlan = serde_json::from_value(input).context("Invalid plan update")?;
        let mut plan = self.reviewed_plan(owner, &input.id, input.revision)?;
        if plan["trashed"] == true {
            bail!("Restore this plan from Trash before changing it");
        }
        if plan["state"] == "completed" && input.state != Some(PlanState::Active) {
            bail!("Reopen this completed plan before changing it");
        }
        if let Some(name) = input.name {
            plan["title"] = json!(name);
        }
        if let Some(overview) = input.overview {
            plan["summary"] = json!(overview);
        }
        if let Some(text) = input.plan {
            plan["text"] = json!(text);
        }
        if let Some(todos) = input.todos {
            validate_tasks(&todos)?;
            plan["todos"] = json!(todos);
        }
        if let Some(state) = input.state {
            plan["state"] = json!(state);
            if state == PlanState::Completed {
                let mut tasks: Vec<PlanTask> = serde_json::from_value(
                    plan.get("todos")
                        .filter(|v| !v.is_null())
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                )?;
                for task in &mut tasks {
                    if !matches!(task.status, TaskStatus::Cancelled) {
                        task.status = TaskStatus::Completed;
                    }
                }
                plan["todos"] = json!(tasks);
            }
        }
        self.update_artifact(owner, &plan)
    }

    pub fn set_plan_trashed(
        &mut self,
        owner: &str,
        id: &str,
        revision: u64,
        trashed: bool,
    ) -> Result<Value> {
        if self.thread(owner)?.status.busy() {
            bail!("Wait for this thread to finish before moving its plan");
        }
        let mut plan = self.reviewed_plan(owner, id, revision)?;
        plan["trashed"] = json!(trashed);
        self.update_artifact(owner, &plan)
    }

    pub fn reviewed_plan(&self, owner: &str, id: &str, revision: u64) -> Result<Value> {
        let plan = rows(
            &self.conn,
            "SELECT body FROM artifacts WHERE id=?1 AND thread_id=?2",
            params![id, owner],
        )?
        .pop()
        .context("Plan not found in this thread")?;
        if plan["kind"] != "plan" {
            bail!("Only plans can be edited or built here");
        }
        if plan["revision"].as_u64() != Some(revision) {
            bail!(
                "This plan changed since you opened it. Review the latest version before saving or building."
            );
        }
        Ok(plan)
    }

    /// Records that Build started the owner on `revision` with `request`,
    /// without making a new revision of the plan.
    pub fn mark_plan_built(&mut self, id: &str, revision: u64, request: &str) -> Result<()> {
        let owner: Option<String> = self
            .conn
            .query_row("SELECT thread_id FROM artifacts WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        if let Some(owner) = owner {
            self.writable(&owner)?;
        }
        self.conn.execute(
            "UPDATE artifacts SET body=json_set(body,'$.builtRevision',?2,'$.buildRequest',?3) WHERE id=?1",
            params![id, i64::try_from(revision)?, request],
        )?;
        Ok(())
    }

    pub fn plan_build_prompt(&self, owner: &str, id: &str, revision: u64) -> Result<String> {
        let thread = self.thread(owner)?;
        if thread.status.busy() || !self.queued(Some(owner))?.is_empty() {
            bail!(
                "Wait for this thread and its queued requests to finish before building the plan"
            );
        }
        if thread.placement == Placement::Retired || thread.setup.is_some() {
            bail!("Activate this thread and finish workspace setup before building the plan");
        }
        let plan = self.reviewed_plan(owner, id, revision)?;
        if plan["trashed"] == true {
            bail!("Restore this plan from Trash before building it");
        }
        if plan["state"] == "completed" {
            bail!("Reopen this completed plan before building it");
        }
        let empty = json!([]);
        let todos = plan.get("todos").unwrap_or(&empty);
        Ok(format!(
            "Implement this reviewed plan. Keep its task statuses current with update_plan (plan ID {id}, reviewed revision {revision}). Read the latest revision before each update. Do not create a replacement plan.\n\n# {}\n\n{}\n\n{}\n\nTasks:\n\n{}",
            required(&plan, "title")?,
            required(&plan, "summary")?,
            required(&plan, "text")?,
            fenced_json(todos)?,
        ))
    }
}

fn longest_backtick_run(text: &str) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for byte in text.bytes() {
        if byte == b'`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest
}

fn fenced_json(value: &Value) -> Result<String> {
    let body = serde_json::to_string_pretty(value)?;
    let fence = "`".repeat(longest_backtick_run(&body).max(2) + 1);
    Ok(format!("{fence}json\n{body}\n{fence}"))
}

fn validate_tasks(tasks: &[PlanTask]) -> Result<()> {
    let mut ids = std::collections::HashSet::new();
    for task in tasks {
        if task.id.trim().is_empty() || task.content.trim().is_empty() {
            bail!("Every plan task needs a nonempty ID and description");
        }
        if !ids.insert(&task.id) {
            bail!("Duplicate plan task ID: {}", task.id);
        }
    }
    Ok(())
}

/// The longest `summary` a plan list carries; the list shows two lines of it.
const LISTED_SUMMARY_CHARS: usize = 120;

/// A plan or note as a plan list shows it: no `text`, `todos` counted as
/// `tasks`, and `summary` cut to `LISTED_SUMMARY_CHARS`. Idempotent, so a
/// summary from a newer peer passes through unchanged.
pub fn plan_summary(mut plan: Value) -> Value {
    let Some(fields) = plan.as_object_mut() else {
        return plan;
    };
    fields.remove("text");
    fields.remove("html");
    if let Some(todos) = fields.remove("todos") {
        let statuses = todos
            .as_array()
            .into_iter()
            .flatten()
            .map(|task| task["status"].as_str().unwrap_or("pending"));
        let (done, total) = statuses.fold((0, 0), |(done, total), status| match status {
            "cancelled" => (done, total),
            "completed" => (done + 1, total + 1),
            _ => (done, total + 1),
        });
        fields.insert("tasks".into(), json!({"done": done, "total": total}));
    }
    if let Some(Value::String(summary)) = fields.get_mut("summary")
        && let Some((cut, _)) = summary.char_indices().nth(LISTED_SUMMARY_CHARS)
    {
        summary.truncate(cut);
        summary.push('…');
    }
    plan
}

/// The fields of a thread a plan list reads: who owns a plan, where, in
/// which warp, and whether it is building.
const THREAD_SUMMARY_FIELDS: [&str; 7] = [
    "id",
    "title",
    "host",
    "warp",
    "status",
    "requestId",
    "peerOnly",
];

/// A thread as a plan list reads it: only `THREAD_SUMMARY_FIELDS`.
pub fn thread_summary(thread: &Value) -> Value {
    THREAD_SUMMARY_FIELDS
        .iter()
        .filter_map(|field| Some(((*field).to_owned(), thread.get(*field)?.clone())))
        .collect::<serde_json::Map<_, _>>()
        .into()
}
