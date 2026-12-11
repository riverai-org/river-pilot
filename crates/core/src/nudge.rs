use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::params;
use tracing::warn;

use crate::{
    app::Core,
    delegation::{Caller, PeerKind, RequestState},
    model::{Nudge, Placement, Status, Thread},
    queue::QueuedMessage,
    store::{Store, rows},
};

/// Consecutive nudges one request gets before the thread's callers hear a
/// blocker instead.
pub const MAX_NUDGES: u32 = 3;
const REQUEST_EXCERPT_CHARS: usize = 200;
const TASK_EXCERPT_CHARS: usize = 80;

pub fn nudge_prompt(task: &str) -> String {
    format!(
        "You went idle with an open task: {task}. Either finish it, wait on it explicitly (watch_pr, warp wait, sleep_thread, ask_question), or reply to the caller saying what blocks you. Do not end a turn with the task open."
    )
}

/// True when an idle open-task nudge came solely from attached PRs whose checks
/// failed (`PR #<n>: checks failed`), with no pending checks, in-progress plan
/// tasks, unfinished merges, or open thread-caller requests.
pub(crate) fn failed_pr_only(nudge: &Nudge) -> bool {
    !nudge.task.is_empty()
        && nudge.task.split(" / ").all(|part| {
            part.strip_prefix("PR #")
                .and_then(|rest| rest.strip_suffix(": checks failed"))
                .is_some_and(|number| {
                    !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                })
        })
}

pub(crate) fn configure(core: &Core, after_secs: u64) -> Result<()> {
    let changed = {
        let mut store = core.state.store.lock();
        store.set_nudge_after_secs(after_secs)?;
        if after_secs > 0 {
            return Ok(());
        }
        let candidates = rows(
            &store.conn,
            "SELECT json_quote(id) FROM threads WHERE json_extract(body,'$.status')='idle' AND coalesce(json_extract(body,'$.nudge.task'),'')!=''",
            [],
        )?;
        let mut changed = Vec::new();
        for id in candidates {
            let id = id.as_str().context("Nudge thread ID is not a string")?;
            if let Some(update) = store.refresh_open_task(id)? {
                changed.push(update);
            }
        }
        changed
    };
    for (thread, recipients) in changed {
        crate::warps::emit_thread(core, &thread)?;
        if !recipients.is_empty() {
            core.state.agent.wake_recipients(core, &thread.id)?;
        }
    }
    Ok(())
}

fn excerpt(text: &str, chars: usize) -> String {
    let trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match trimmed.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &trimmed[..end]),
        None => trimmed,
    }
}

/// Idle threads whose nudge is due at `?1`, on host `?2`, through the
/// `threads_nudge_due` index.
pub(crate) const DUE_NUDGES: &str = "SELECT body FROM threads INDEXED BY threads_nudge_due WHERE json_extract(body,'$.nudge.due') IS NOT NULL AND json_extract(body,'$.nudge.due')<=?1 AND json_extract(body,'$.status')='idle' AND json_extract(body,'$.persistent') IS NULL AND json_extract(body,'$.movedTo') IS NULL AND json_extract(body,'$.host')=?2";

impl Store {
    pub(crate) fn set_nudge_after_secs(&mut self, after_secs: u64) -> Result<()> {
        if after_secs == 0 {
            self.conn.execute(
                "UPDATE threads SET body=json_remove(body,'$.nudge.due') WHERE json_extract(body,'$.nudge.due') IS NOT NULL AND json_extract(body,'$.deleted') IS NOT 1",
                [],
            ).context("Clearing disabled nudge deadlines")?;
        }
        self.nudge_after_secs = after_secs;
        Ok(())
    }

    /// The nudge applies to a thread that idles on its own: not persistent
    /// (its tick covers it), not stopped, held, retiring, or sleeping on a
    /// `sleep_thread` deadline.
    pub(crate) fn nudge_applies(&self, thread: &Thread) -> bool {
        thread.persistent.is_none()
            && !thread.queue_paused
            && thread.placement != Placement::Retired
            && !thread.retire_on_idle
            && thread.hold.is_empty()
            && thread.setup.is_none()
            && thread.sleep.is_none()
    }

    /// What still has to happen on this thread, whatever its requests say:
    /// an attached open, ready PR it drives with checks pending or failed, an
    /// in-progress task on one of its active plans, or an unfinished merge
    /// in its local worktree.
    pub(crate) fn open_task_signals(&self, id: &str) -> Result<Vec<String>> {
        let mut signals = Vec::new();
        let thread = self.thread(id)?;
        let shared_with_parent = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM threads WHERE id=?1 AND json_extract(body,'$.placement')!='retired' AND json_extract(body,'$.cwd')=?2 AND json_extract(body,'$.remote') IS ?3)",
            params![thread.parent, thread.cwd, thread.remote],
            |row| row.get::<_, bool>(0),
        )?;
        if thread.remote.is_none()
            && !shared_with_parent
            && unfinished_merge(Path::new(&thread.cwd))
        {
            signals.push(format!("worktree {} has an unfinished merge", thread.cwd));
        }
        for pr in rows(
            &self.conn,
            "SELECT body FROM prs WHERE ((thread_id=?1 AND json_extract(body,'$.via') IS NULL) OR json_extract(body,'$.via')=?1) AND json_extract(body,'$.state')='OPEN' AND coalesce(json_extract(body,'$.isDraft'),0)=0 AND json_extract(body,'$.checks') IN ('pending','failed') ORDER BY rowid",
            [id],
        )? {
            signals.push(format!(
                "PR #{}: checks {}",
                pr["number"],
                pr["checks"].as_str().unwrap_or_default()
            ));
        }
        for plan in rows(
            &self.conn,
            "SELECT body FROM artifacts WHERE thread_id=?1 AND json_extract(body,'$.kind')='plan' AND coalesce(json_extract(body,'$.state'),'active')='active' AND coalesce(json_extract(body,'$.trashed'),0)=0 ORDER BY rowid",
            [id],
        )? {
            for task in plan["todos"].as_array().into_iter().flatten() {
                if task["status"] == "in_progress" {
                    signals.push(format!(
                        "plan task {:?} in_progress",
                        excerpt(
                            task["content"].as_str().unwrap_or_default(),
                            TASK_EXCERPT_CHARS
                        )
                    ));
                }
            }
        }
        Ok(signals)
    }

    /// The one-line open task: the active requests from thread callers,
    /// then the signals. `None` when nothing is open.
    pub(crate) fn open_task(&self, id: &str, signals: &[String]) -> Result<Option<String>> {
        if signals.is_empty() {
            return Ok(None);
        }
        let mut parts = Vec::new();
        for request in self.requests(id, RequestState::Active)? {
            let Caller::Thread { thread: caller } = &request.caller else {
                continue;
            };
            let title = self.thread(caller).map(|t| t.title).unwrap_or_default();
            let text: Option<String> = self
                .conn
                .query_row(
                    "SELECT coalesce((SELECT json_extract(body,'$.prompt') FROM queued_messages WHERE id=?1),(SELECT json_extract(body,'$.text') FROM items WHERE thread_id=?2 AND id=?1),'')",
                    params![request.id, id],
                    |row| row.get(0),
                )
                .context("Reading the open request's text")?;
            parts.push(format!(
                "request from {title} ({}): {}",
                request.id,
                excerpt(text.as_deref().unwrap_or_default(), REQUEST_EXCERPT_CHARS)
            ));
        }
        parts.extend(signals.iter().cloned());
        Ok(Some(parts.join(" / ")))
    }

    fn nudge_count(&self, thread: &Thread) -> u32 {
        match &thread.nudge {
            Some(nudge) if nudge.request == thread.request_id => nudge.count,
            _ => 0,
        }
    }

    /// Whether a turn that ends now leaves the thread's peer requests open:
    /// the task is open, nudging is on, and the nudges are not used up.
    pub(crate) fn holds_requests(&self, thread: &Thread, signals: &[String]) -> bool {
        !signals.is_empty()
            && self.nudge_after_secs > 0
            && self.nudge_applies(thread)
            && self.nudge_count(thread) < MAX_NUDGES
    }

    /// After the last allowed nudge, every thread caller with an active
    /// request hears a blocker before its result is delivered.
    pub(crate) fn post_open_task_blockers(&mut self, thread: &Thread, task: &str) -> Result<()> {
        let mut callers: Vec<String> = self
            .requests(&thread.id, RequestState::Active)?
            .into_iter()
            .filter_map(|request| match request.caller {
                Caller::Thread { thread } => Some(thread),
                Caller::User | Caller::Team { .. } => None,
            })
            .collect();
        callers.sort();
        callers.dedup();
        let text = format!(
            "{} ({}) idle with open task after {MAX_NUDGES} nudges: {task}",
            thread.title, thread.id
        );
        for caller in callers {
            self.post_peer(&caller, &thread.id, None, PeerKind::Blocker, &text)?;
        }
        Ok(())
    }

    /// Sets the thread's open task and arms the nudge when it goes idle
    /// with one; clears the task when it works or idles with nothing open.
    /// The count survives the nudge's own turn and resets with a new request.
    pub(crate) fn arm_nudge(&self, thread: &mut Thread, task: Option<String>) {
        let Some(task) = task.filter(|_| thread.status == Status::Idle) else {
            match &mut thread.nudge {
                Some(nudge) if nudge.count > 0 && thread.status.busy() => {
                    nudge.task.clear();
                    nudge.due = None;
                    nudge.failures = 0;
                }
                _ => thread.nudge = None,
            }
            return;
        };
        let mut nudge = thread.nudge.take().unwrap_or_default();
        if nudge.request != thread.request_id {
            nudge.count = 0;
            nudge.request = thread.request_id.clone();
        }
        nudge.task = task;
        nudge.failures = 0;
        nudge.due = (self.nudge_after_secs > 0 && nudge.count < MAX_NUDGES).then(|| {
            (Utc::now() + chrono::Duration::seconds(self.nudge_after_secs as i64))
                .to_rfc3339_opts(SecondsFormat::Millis, true)
        });
        thread.nudge = Some(nudge);
    }

    /// Re-reads an idle thread's open task after its PR record or nudge
    /// configuration changed. Requests complete when the task closes or
    /// nudging is disabled; the returned recipients need waking.
    pub fn refresh_open_task(&mut self, id: &str) -> Result<Option<(Thread, Vec<String>)>> {
        let mut thread = self.thread(id)?;
        if thread.status != Status::Idle
            || !thread
                .nudge
                .as_ref()
                .is_some_and(|nudge| !nudge.task.is_empty())
        {
            return Ok(None);
        }
        let signals = self.open_task_signals(id)?;
        let mut recipients = Vec::new();
        if (signals.is_empty() || (self.nudge_after_secs == 0 && self.nudge_applies(&thread)))
            && self.pending_question(id)?.is_none()
        {
            recipients = self.complete_requests(id, Status::Idle, None)?;
            thread = self.thread(id)?;
        }
        let task = self.open_task(id, &signals)?;
        if recipients.is_empty()
            && thread.nudge.as_ref().map(|nudge| nudge.task.as_str()) == task.as_deref()
        {
            return Ok(None);
        }
        self.arm_nudge(&mut thread, task);
        self.save_thread(&thread)?;
        Ok(Some((thread, recipients)))
    }

    /// Idle threads whose nudge is due start a turn with the nudge prompt,
    /// queued like a tick: a scheduled human-origin request.
    pub fn wake_nudges_due(&mut self, now: &str) -> Result<Vec<(Thread, QueuedMessage)>> {
        if self.nudge_after_secs == 0 {
            return Ok(Vec::new());
        }
        let now_utc = DateTime::parse_from_rfc3339(now)
            .context("Invalid nudge check timestamp")?
            .with_timezone(&Utc);
        let now = now_utc.to_rfc3339_opts(SecondsFormat::Millis, true);
        let candidates = rows(&self.conn, DUE_NUDGES, [&now, &self.host])?;
        let mut woke = Vec::new();
        for value in candidates {
            let thread_id = value["id"].as_str().unwrap_or_default().to_owned();
            let step = (|| -> Result<Option<(Thread, QueuedMessage)>> {
                let thread: Thread = serde_json::from_value(value)?;
                if !self.nudge_applies(&thread) || self.pending_question(&thread.id)?.is_some() {
                    return Ok(None);
                }
                let task = thread
                    .nudge
                    .as_ref()
                    .map(|nudge| nudge.task.clone())
                    .context("Due nudge has no task")?;
                let count = self.nudge_count(&thread) + 1;
                let nudge = Nudge {
                    task: task.clone(),
                    due: None,
                    count,
                    request: None,
                    failures: 0,
                };
                let (message, _) = self.enqueue_request_with(
                    &thread.id,
                    nudge_prompt(&task),
                    Vec::new(),
                    Vec::new(),
                    Caller::User,
                    None,
                    crate::queue::EnqueueFields {
                        scheduled: true,
                        nudge: Some(nudge),
                        ..Default::default()
                    },
                )?;
                let thread = self.thread(&thread.id)?;
                Ok(Some((thread, message)))
            })();
            match step {
                Ok(Some(entry)) => woke.push(entry),
                Ok(None) => {}
                Err(error) => {
                    let backed_off = self.backoff_due_deadline(&thread_id, "nudge", "due", now_utc);
                    match backed_off {
                        Ok((failures, retry_at)) => warn!(
                            thread = %thread_id,
                            failures,
                            retry_at = %retry_at,
                            error = %format!("{error:#}"),
                            "waking due nudge failed; backing off and continuing"
                        ),
                        Err(backoff_error) => warn!(
                            thread = %thread_id,
                            error = %format!("{error:#}"),
                            backoff_error = %format!("{backoff_error:#}"),
                            "waking due nudge failed and backoff update also failed; skipping thread"
                        ),
                    }
                }
            }
        }
        Ok(woke)
    }
}

/// Whether `cwd` has a merge in progress: `MERGE_HEAD` in its Git
/// directory. It runs no git: this is read under the store lock, and a git
/// can take any time to finish (an fsmonitor hook, say), which would hold
/// every other user of the lock, the daemon's stop included.
pub(crate) fn unfinished_merge(cwd: &Path) -> bool {
    git_dir(cwd).is_some_and(|git_dir| git_dir.join("MERGE_HEAD").is_file())
}

/// `cwd/.git` as a directory, or the `gitdir:` path a worktree's `.git`
/// file points at.
fn git_dir(cwd: &Path) -> Option<PathBuf> {
    let dot_git = cwd.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let pointer = fs_err::read_to_string(&dot_git).ok()?;
    let target = pointer.strip_prefix("gitdir:")?.trim();
    let target = Path::new(target);
    Some(if target.is_absolute() {
        target.to_path_buf()
    } else {
        cwd.join(target)
    })
}
