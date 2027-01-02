use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tracing::warn;
use uuid::Uuid;

use crate::{
    app::Core,
    delegation::{Caller, RequestState, WorkRequest},
    message::{Message, Notice},
    model::{
        Delegation, Item, ItemKind, ItemState, Persistence, Placement, Status, Thread,
        ThreadReminder, ThreadSleep,
    },
    queue::QueuedMessage,
    store::{Store, rows},
};

pub const DEFAULT_TICK_SECS: u64 = 60 * 60;
/// Shortest cooldown after a quota-exhausted failure whose error names no
/// reset time (8 hours).
pub const MIN_QUOTA_COOLDOWN_SECS: u64 = 8 * 60 * 60;
/// Upper bound on a server-supplied `reset_at` / `retry_after_seconds`
/// cooldown (7 days) so a missing, corrupted, or absurd timestamp can never
/// stall a persistent thread indefinitely.
pub const MAX_QUOTA_COOLDOWN_SECS: u64 = 7 * 24 * 60 * 60;
const TICK_REMINDER: &str = "tick";
/// Most a tick waits past its interval (`tick_delay`).
const MAX_TICK_PHASE: Duration = Duration::from_secs(10 * 60);
/// Initial retry delay when waking a due reminder, sleep, or nudge fails.
pub(crate) const WAKE_FAILURE_BACKOFF_MIN_SECS: u64 = 30;
/// Maximum retry delay for repeated due wake failures (1 hour).
pub(crate) const WAKE_FAILURE_BACKOFF_MAX_SECS: u64 = 60 * 60;

/// Exponential capped backoff in seconds for repeated per-thread due-wake
/// failures (`30s`, `60s`, `120s`, …, capped at 1 hour).
pub(crate) fn wake_failure_backoff_secs(failures: u32) -> u64 {
    let shift = failures.saturating_sub(1).min(20);
    WAKE_FAILURE_BACKOFF_MIN_SECS
        .saturating_mul(1u64 << shift)
        .min(WAKE_FAILURE_BACKOFF_MAX_SECS)
}

/// Persistent threads whose reminder is due at `?1`, on host `?2`. Each
/// `DUE_` query searches a deadline index: `check_due` runs them after
/// every status change.
pub(crate) const DUE_REMINDERS: &str = "SELECT body FROM threads INDEXED BY threads_reminder_until WHERE json_extract(body,'$.reminder.until') IS NOT NULL AND json_extract(body,'$.reminder.until')<=?1 AND json_extract(body,'$.persistent') IS NOT NULL AND json_extract(body,'$.placement')!='retired' AND json_extract(body,'$.movedTo') IS NULL AND json_extract(body,'$.host')=?2 AND (json_extract(body,'$.status') IN ('idle','delegating','failed','killed') OR (json_extract(body,'$.status')='running' AND json_extract(body,'$.waitingOnTools')=1 AND json_extract(body,'$.memoryAgent') IS NOT 1 AND json_extract(body,'$.retireOnIdle') IS NOT 1 AND coalesce(json_extract(body,'$.hold'),'')=''))";

/// Threads whose sleep or tick is due at `?1`, on host `?2`.
pub(crate) const DUE_SLEEPS: &str = "SELECT body FROM threads INDEXED BY threads_sleep_until WHERE json_extract(body,'$.sleep.until') IS NOT NULL AND json_extract(body,'$.sleep.until')<=?1 AND json_extract(body,'$.sleep.pending')=0 AND json_extract(body,'$.movedTo') IS NULL AND json_extract(body,'$.host')=?2 AND (json_extract(body,'$.status')='idle' OR (json_extract(body,'$.persistent') IS NOT NULL AND json_extract(body,'$.status') IN ('failed','disconnected','killed') AND json_extract(body,'$.sleep.tick')=1))";

/// Persistent threads whose tick is due at `?1`, on host `?2`, while they
/// delegate or wait on running tools (`Persistence::busy_tick`), and that
/// nothing (a Stop, a hold, setup, retirement) keeps from starting.
pub(crate) const DUE_BUSY_TICKS: &str = "SELECT body FROM threads INDEXED BY threads_busy_tick WHERE json_extract(body,'$.persistent.busyTick') IS NOT NULL AND json_extract(body,'$.persistent.busyTick')<=?1 AND json_extract(body,'$.queuePaused') IS NOT 1 AND coalesce(json_extract(body,'$.hold'),'')='' AND json_extract(body,'$.setup') IS NULL AND json_extract(body,'$.placement')!='retired' AND json_extract(body,'$.retireOnIdle') IS NOT 1 AND json_extract(body,'$.deleted') IS NOT 1 AND json_extract(body,'$.movedTo') IS NULL AND json_extract(body,'$.host')=?2 AND (json_extract(body,'$.status')='delegating' OR (json_extract(body,'$.status')='running' AND json_extract(body,'$.waitingOnTools')=1))";

/// Idle non-persistent threads whose reminder is due at `?1`, on host `?2`.
pub(crate) const DUE_IDLE_REMINDERS: &str = "SELECT body FROM threads INDEXED BY thread_sleep_deadline WHERE json_extract(body,'$.sleep.pending')=0 AND json_extract(body,'$.status')='idle' AND json_extract(body,'$.persistent') IS NULL AND json_extract(body,'$.sleep.until')<=?1 AND json_extract(body,'$.movedTo') IS NULL AND json_extract(body,'$.host')=?2 AND json_extract(body,'$.deleted') IS NOT 1";

/// Whether thread `?1` has a pending approval or an active tool (other than
/// `sleep_thread` itself while `?2` arms a sleep). One `EXISTS` per partial
/// index: SQLite cannot use either index across an `OR` of their filters.
pub(crate) const SLEEP_BLOCKING_ITEMS: &str = "SELECT EXISTS(SELECT 1 FROM items INDEXED BY items_pending_approvals WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending')
    OR EXISTS(SELECT 1 FROM items INDEXED BY items_active_tools WHERE thread_id=?1 AND json_extract(body,'$.kind')='tool' AND json_extract(body,'$.state') IN ('pending','running') AND (?2=0 OR coalesce(json_extract(body,'$.tool.name'),'')!='sleep_thread'))";

/// What a launch found when it reopened the store.
#[derive(Clone, Debug)]
pub struct Restart {
    pub at: String,
    /// Seconds since the daemon last ran: since it stopped, or, when it was
    /// killed, since its last minute's mark that it ran (`Store::record_ran`,
    /// read by `store::LAST_ACTIVITY`), so at most a minute too long.
    pub down_secs: Option<i64>,
    pub interrupted: Vec<Interrupted>,
}

/// A thread whose turn the launch found busy and marked disconnected.
#[derive(Clone, Debug)]
pub struct Interrupted {
    pub id: String,
    pub title: String,
    pub requests: usize,
    /// River Pilot resumes it: its requests stay open, or as an unpaused persistent
    /// thread its restart notice starts its turn.
    pub resumed: bool,
}

/// Restarts closer together than this send each persistent thread one
/// notice.
pub const RESTART_NOTICE_COALESCE_SECS: i64 = 10 * 60;

/// The scheduled prompt every unpaused persistent thread gets after a
/// launch, in place of a tick or the generic interruption prompt. It reports
/// what River Pilot already did and asks for nothing.
pub fn restart_notice(restart: &Restart, persistent: &[Thread], recipient: &str) -> String {
    let downtime = restart
        .down_secs
        .map(|secs| format!(" (down ~{secs}s)"))
        .unwrap_or_default();
    let list = |resumed: bool| {
        let threads: Vec<String> = restart
            .interrupted
            .iter()
            .filter(|thread| thread.resumed == resumed)
            .map(|thread| {
                let count = if thread.requests > 1 {
                    format!(" × {}", thread.requests)
                } else {
                    String::new()
                };
                let own = if thread.id == recipient {
                    " (this thread)"
                } else {
                    ""
                };
                format!("{} ({}){count}{own}", thread.title, thread.id)
            })
            .collect();
        threads.join(", ")
    };
    let resumed = match list(true) {
        list if list.is_empty() => "No requests were interrupted.".to_owned(),
        list => format!("River Pilot resumed these interrupted threads: {list}."),
    };
    let settled = match list(false) {
        list if list.is_empty() => String::new(),
        list => format!(" Stopped, held, or paused threads stay as they were: {list}."),
    };
    let persistent = persistent
        .iter()
        .map(|thread| {
            format!(
                "{} ({}): {}",
                thread.title,
                thread.id,
                if thread.queue_paused {
                    "paused, stays paused"
                } else {
                    "resumed"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "River Pilot restarted at {}{downtime}. {resumed}{settled} Persistent threads: {persistent}. Nothing needs doing because of the restart.",
        DateTime::parse_from_rfc3339(&restart.at)
            .map(|at| at
                .with_timezone(&Local)
                .to_rfc3339_opts(SecondsFormat::Secs, false))
            .unwrap_or_else(|_| restart.at.clone())
    )
}

/// Whether a notice sent at `last` covers a restart at `at`.
fn recently_noticed(last: Option<&str>, at: &str) -> bool {
    let (Some(last), Ok(at)) = (
        last.and_then(|last| DateTime::parse_from_rfc3339(last).ok()),
        DateTime::parse_from_rfc3339(at),
    ) else {
        return false;
    };
    (at - last).num_seconds() < RESTART_NOTICE_COALESCE_SECS
}

pub fn local_time() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// Seconds until the next safety-net tick: `tick_secs` after an active turn,
/// doubling on consecutive zero-tool silent ticks up to the backoff cap
/// (`Persistence::tick_backoff_max_minutes`, else `backoff_max_minutes`; 0
/// keeps `tick_secs`, and a longer `tick_secs` is never shortened), or 1, 2,
/// 4… minutes (capped at `tick_secs`) after consecutive transient failures.
pub fn tick_interval(persistent: &Persistence, backoff_max_minutes: u64) -> u64 {
    match persistent.failures {
        0 => {
            let cap = persistent
                .tick_backoff_max_minutes
                .unwrap_or(backoff_max_minutes)
                .saturating_mul(60)
                .max(persistent.tick_secs);
            persistent
                .tick_secs
                .saturating_mul(1u64 << persistent.quiet_ticks.min(16))
                .min(cap)
        }
        failures => (60u64 << (failures - 1).min(20)).min(persistent.tick_secs),
    }
}

/// Whether `detail` is a provider quota-exhaustion error (`quota_code`).
pub(crate) fn is_quota_failure(detail: &str) -> bool {
    crate::providers::parse_limit_error_details(detail).is_some_and(|parsed| parsed.is_quota)
}

/// Earliest UTC timestamp a persistent thread should next attempt a safety-net
/// tick after failing with `detail`. Returns `None` for non-quota errors (and
/// for an explicit `reset_at` already in the past, where quota has renewed or
/// clocks slightly disagree) so normal short failure backoff applies.
pub(crate) fn quota_retry_after(
    detail: &str,
    tick_secs: u64,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let parsed = crate::providers::parse_limit_error_details(detail)?;
    if !parsed.is_quota {
        return None;
    }
    let max_at = now + chrono::Duration::seconds(MAX_QUOTA_COOLDOWN_SECS as i64);
    if let Some(at) = parsed.reset_at {
        return (at > now).then(|| at.min(max_at));
    }
    if let Some(secs) = parsed.retry_after_seconds {
        let clamped = secs.min(MAX_QUOTA_COOLDOWN_SECS);
        return Some(now + chrono::Duration::seconds(clamped as i64));
    }
    let cooldown = tick_secs.clamp(MIN_QUOTA_COOLDOWN_SECS, MAX_QUOTA_COOLDOWN_SECS);
    Some(now + chrono::Duration::seconds(cooldown as i64))
}

/// Whether `item` says something: a notification, or an assistant message
/// with text.
fn speaks(item: &Value) -> bool {
    item["notification"] == true
        || (item["kind"] == "assistant"
            && !item["text"].as_str().unwrap_or_default().trim().is_empty())
}

/// Whether `item` is work or a wake that keeps a turn from being a quiet
/// tick: anything but reasoning, compaction, a system notice, or an empty
/// assistant message.
fn breaks_quiet(item: &Value) -> bool {
    speaks(item)
        || !matches!(
            item["kind"].as_str(),
            Some("reasoning" | "compaction" | "system" | "assistant")
        )
}

fn item_notice(item: &Value) -> Option<Notice> {
    match serde_json::from_value::<Message>(item.get("message")?.clone()).ok()? {
        Message::Notice { notice } => Some(notice),
        _ => None,
    }
}

/// How long after thread `id` on `host` goes idle, or fails, its tick
/// fires: the interval, then a fixed `phase` under the interval and under
/// `MAX_TICK_PHASE`. Threads that go idle together, or fail on the same
/// outage, on one host or many, then tick apart, never before the interval.
pub fn tick_delay(
    host: &str,
    id: &str,
    persistent: &Persistence,
    backoff_max_minutes: u64,
) -> Duration {
    let interval = Duration::from_secs(tick_interval(persistent, backoff_max_minutes));
    interval + phase(host, id, interval.min(MAX_TICK_PHASE))
}

/// A fixed duration under `span` for `key` on `host`: the same on every
/// call and every build, and different across hosts and keys.
pub fn phase(host: &str, key: &str, span: Duration) -> Duration {
    let span = span.as_millis() as u64;
    if span == 0 {
        return Duration::ZERO;
    }
    let digest = Sha256::digest(format!("{host}\n{key}").as_bytes());
    let mut head = [0; 8];
    head.copy_from_slice(&digest[..8]);
    Duration::from_millis(u64::from_le_bytes(head) % span)
}

impl Store {
    pub fn sleep_thread(
        &mut self,
        id: &str,
        until: &str,
        reminder: &str,
        agent: bool,
    ) -> Result<Thread> {
        let until = DateTime::parse_from_rfc3339(until)
            .context("Sleep deadline must be an RFC3339 timestamp with a timezone offset")?
            .with_timezone(&Utc);
        if until <= Utc::now() {
            bail!(
                "Sleep deadline must be in the future; local time is {}",
                local_time()
            );
        }
        if reminder.trim().is_empty() {
            bail!("Sleep reminder must not be empty");
        }
        let mut thread = self.thread(id)?;
        if thread.persistent.is_some() {
            thread.reminder = Some(ThreadReminder {
                until: until.to_rfc3339_opts(SecondsFormat::Millis, true),
                text: reminder.trim().to_owned(),
                failures: 0,
            });
            self.save_thread(&thread)?;
            return Ok(thread);
        }
        let pending = agent && thread.status == Status::Running && thread.active_turn;
        if thread.status != Status::Idle && !pending {
            bail!("Finish or stop the active turn before putting this thread to sleep");
        }
        if agent && !pending {
            bail!("No active turn owns this sleep request");
        }
        if !self.sleep_ready(&thread, pending)? {
            bail!(
                "Resolve queued work, peer updates, delegated work, human prompts, tools, setup, hold, and retirement before sleeping this thread"
            );
        }
        thread.unread = false;
        thread.sleep = Some(ThreadSleep {
            until: until.to_rfc3339_opts(SecondsFormat::Millis, true),
            reminder: reminder.trim().to_owned(),
            pending,
            tick: false,
            failures: 0,
            interval_secs: None,
        });
        self.save_thread(&thread)?;
        Ok(thread)
    }

    pub(crate) fn sleep_ready(&self, thread: &Thread, arming: bool) -> Result<bool> {
        let id = thread.id.as_str();
        Ok(thread.placement != Placement::Retired
            && !thread.retire_on_idle
            && thread.setup.is_none()
            && thread.hold.is_empty()
            && (!thread.delegated()
                || thread.delegation == Some(Delegation::Finished)
                || (thread.persistent.is_some()
                    && thread.delegation == Some(Delegation::ResultReady)))
            && self.queued(Some(id))?.is_empty()
            && !self.has_pending_peers(id)?
            && !self.has_pending_answers(id)?
            && !self.unresolved_work(id)?
            && self.pending_question(id)?.is_none()
            && (arming
                || self
                    .requests(id, RequestState::Active)?
                    .iter()
                    .all(|request| matches!(request.caller, Caller::Thread { .. })))
            && !self
                .conn
                .query_row(SLEEP_BLOCKING_ITEMS, params![id, arming], |row| {
                    row.get::<_, bool>(0)
                })?)
    }

    /// Cancels the sleep and a persistent thread's reminder. An idle thread
    /// whose reminder would resume it resumes now: the reminder is queued as
    /// a scheduled request.
    pub fn wake_thread(&mut self, id: &str) -> Result<(Thread, Option<QueuedMessage>)> {
        let mut thread = self.thread(id)?;
        if let Some(sleep) = thread
            .sleep
            .as_ref()
            .filter(|sleep| !sleep.pending && !sleep.tick && thread.status == Status::Idle)
            && self.sleep_resumes(id)?
        {
            let message = self.enqueue_reminder(
                id,
                Notice::Reminder {
                    text: sleep.reminder.clone(),
                },
            )?;
            return Ok((self.thread(id)?, Some(message)));
        }
        thread.sleep = None;
        thread.reminder = None;
        self.atomically("wake_thread", |store| {
            store.cancel_suspended_sleep(id)?;
            store.save_thread(&thread)
        })?;
        Ok((thread, None))
    }

    /// Whether the reminder at this thread's deadline starts a turn: the
    /// thread holds a thread caller's request open or has an open-task
    /// signal (a ready PR with checks pending or failed, an in-progress plan
    /// task, an unfinished merge).
    pub(crate) fn sleep_resumes(&self, id: &str) -> Result<bool> {
        Ok(self
            .requests(id, RequestState::Active)?
            .iter()
            .any(|request| matches!(request.caller, Caller::Thread { .. }))
            || !self.open_task_signals(id)?.is_empty())
    }

    pub(crate) fn enqueue_reminder(&mut self, id: &str, notice: Notice) -> Result<QueuedMessage> {
        self.enqueue_reminder_with(id, notice, false)
    }

    fn enqueue_reminder_with(
        &mut self,
        id: &str,
        notice: Notice,
        clear_reminder: bool,
    ) -> Result<QueuedMessage> {
        let message = Message::Notice { notice };
        let prev = crate::team_sharing::carried_hosted_prev_req(self, id)?;
        let caller = self
            .carried_external_team_caller(id)?
            .unwrap_or(Caller::User);
        let is_external = matches!(caller, Caller::ExternalTeam { .. });
        let prompt = message.body_with_scope(self, id, &self.now()?, is_external)?;
        let interrupted_at = match &message {
            Message::Notice {
                notice: Notice::Interrupted { since },
            } => Some(since.clone()),
            _ => None,
        };
        let (queued, _) = crate::team_sharing::enqueue_hosted_followup(
            self,
            id,
            prev.as_deref(),
            prompt,
            Vec::new(),
            Vec::new(),
            caller,
            None,
            crate::queue::EnqueueFields {
                scheduled: true,
                clear_reminder,
                interrupted_at,
                message: Some(message),
                ..Default::default()
            },
        )?
        .context("External team request is no longer authorized")?;
        Ok(queued)
    }

    pub fn set_persistent(&mut self, id: &str, persistent: Option<Persistence>) -> Result<Thread> {
        let mut thread = self.thread(id)?;
        if persistent.is_some() && thread.placement == Placement::Retired {
            bail!("Restore this thread before making it persistent");
        }
        if persistent
            .as_ref()
            .is_some_and(|persistent| persistent.tick_secs == 0)
        {
            bail!("Persistence tick must be at least one second");
        }
        if thread.armed_tick() {
            thread.sleep = None;
        }
        if persistent.is_none() {
            thread.reminder = None;
        }
        let last_failure = thread.persistent.take().and_then(|old| old.last_failure);
        thread.persistent = persistent.map(|persistent| Persistence {
            failures: 0,
            quiet_ticks: 0,
            retry_after: None,
            last_failure,
            busy_tick: None,
            ..persistent
        });
        self.arm_tick(&mut thread)?;
        self.arm_tick_already_waiting(&mut thread)?;
        self.atomically("set_persistent", |store| {
            if thread.persistent.is_none() {
                store.cancel_suspended_persistence(id)?;
            }
            store.save_thread(&thread)
        })?;
        Ok(thread)
    }

    /// Peer events reset tick backoff but don't ask for a reply. A peer work
    /// request, unlike an event, joins the active requests checked here. A
    /// persistent thread's reminder takes its tick's place, so it may end as
    /// quietly as a tick. The memory agent's filing and dream asks only borrow the
    /// reminder notice and always need an answer.
    pub(crate) fn requests_allow_silence(&self, id: &str) -> Result<bool> {
        let active = self.requests(id, RequestState::Active)?;
        if active.is_empty() {
            return Ok(false);
        }
        let thread = self.thread(id)?;
        let quiet_reminders = thread.persistent.is_some() && !thread.memory_agent;
        // A peer wake can start a fresh session while a request stays open.
        // Its final reply survives the session, but accepting a new input
        // (including a question answer) clears completionReplyId.
        let mut input = self.conn.prepare(
            "SELECT i.id, i.seq, i.body, json_extract(r.body,'$.completionReplyId') IS NOT NULL
             FROM requests r JOIN items i ON i.thread_id=r.thread_id
               AND i.id=coalesce(json_extract(r.body,'$.inputId'),r.id)
             WHERE r.thread_id=?1 AND r.id=?2",
        )?;
        let mut first = i64::MAX;
        let mut inputs = HashSet::with_capacity(active.len());
        for request in &active {
            let mut rows = input.query(params![id, request.id])?;
            let Some(row) = rows.next()? else {
                return Ok(false);
            };
            let input_id: String = row.get(0)?;
            let answered: bool = row.get(3)?;
            if !answered {
                if !matches!(request.caller, Caller::User) || input_id != request.id {
                    return Ok(false);
                }
                let item = serde_json::from_str(&row.get::<_, String>(2)?)?;
                let silent = match item_notice(&item) {
                    Some(Notice::Tick { .. } | Notice::Restart { .. }) => true,
                    Some(Notice::Reminder { .. }) => quiet_reminders,
                    _ => false,
                };
                if !silent {
                    return Ok(false);
                }
            }
            first = first.min(row.get(1)?);
            inputs.insert(input_id);
        }
        // A later input that is still unanswered needs a reply; one whose
        // request has settled, as a peer's that came and went while an older
        // request stayed open on a delegating thread, does not.
        let mut stmt = self.conn.prepare(
            "SELECT id FROM items WHERE thread_id=?1 AND seq>?2 AND json_extract(body,'$.kind')='user'
             AND NOT EXISTS(SELECT 1 FROM requests r WHERE r.id=items.id AND r.thread_id=?1 AND json_extract(r.body,'$.state')='completed')",
        )?;
        let mut rows = stmt.query(params![id, first])?;
        while let Some(row) = rows.next()? {
            if !inputs.contains(&row.get::<_, String>(0)?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether the turn answering `requests` was a quiet safety-net tick:
    /// every request is a `Notice::Tick` with no replaced `inputId`, no
    /// non-tick user/peer/question/approval/error/notification item arrived
    /// during the turn, zero tool calls ran, and no visible assistant reply
    /// text was produced. Any tool call (including read-only pollers such as
    /// `pr_status`, `read_file`, or `web_search`) keeps the tick active so
    /// polling threads do not back off.
    pub(crate) fn quiet_tick_turn(&self, id: &str, requests: &[WorkRequest]) -> Result<bool> {
        if requests.is_empty()
            || requests
                .iter()
                .any(|request| !matches!(request.caller, Caller::User))
        {
            return Ok(false);
        }
        let mut min_seq: Option<i64> = None;
        let mut tick_ids = HashSet::with_capacity(requests.len());
        for request in requests {
            let input_id: Option<String> = self
                .conn
                .query_row(
                    "SELECT json_extract(body,'$.inputId') FROM requests WHERE thread_id=?1 AND id=?2",
                    params![id, request.id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if let Some(input_id) = input_id.as_deref()
                && input_id != request.id
            {
                return Ok(false);
            }
            let row: Option<(i64, String)> = self
                .conn
                .query_row(
                    "SELECT seq, body FROM items WHERE thread_id=?1 AND id=?2",
                    params![id, request.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((item_seq, body)) = row else {
                return Ok(false);
            };
            let item: Value = serde_json::from_str(&body)?;
            if !matches!(item_notice(&item), Some(Notice::Tick { .. })) {
                return Ok(false);
            }
            let started_seq: i64 = self
                .conn
                .query_row(
                    "SELECT coalesce(json_extract(body,'$.startedSeq'),0) FROM requests WHERE thread_id=?1 AND id=?2",
                    params![id, request.id],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let boundary = if started_seq > 0 {
                started_seq.min(item_seq)
            } else {
                item_seq
            };
            min_seq = Some(min_seq.map_or(boundary, |cur| cur.min(boundary)));
            tick_ids.insert(request.id.as_str());
        }
        let turn_start_seq = min_seq.unwrap_or(0);
        let mut stmt = self
            .conn
            .prepare("SELECT id, body FROM items WHERE thread_id=?1 AND seq>?2 ORDER BY seq")?;
        let mut rows = stmt.query(params![id, turn_start_seq])?;
        while let Some(row) = rows.next()? {
            let item_id: String = row.get(0)?;
            if tick_ids.contains(item_id.as_str()) {
                continue;
            }
            let body: String = row.get(1)?;
            if breaks_quiet(&serde_json::from_str(&body)?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether the turn's current request is a quiet safety-net tick
    /// (`quiet_tick_turn`). Requests an earlier turn left open, as a
    /// delegating thread's callers' are, are not the tick's.
    pub(crate) fn quiet_current_tick(&self, thread: &Thread) -> Result<bool> {
        let Some(current) = thread.request_id.as_deref() else {
            return Ok(false);
        };
        let mut active = self.requests(&thread.id, RequestState::Active)?;
        active.retain(|request| request.id == current);
        self.quiet_tick_turn(&thread.id, &active)
    }

    /// A running turn's tools changed, or it came to wait only on them.
    /// When it comes to wait, or its tools change while it waits, the model
    /// has handled what woke it: a joined tick's silent answer counts toward
    /// the backoff as a quiet tick turn does (`quiet_joined_tick`), and
    /// anything else (a tick still armed means something else woke the
    /// model, and a tool starting or finishing is work) restarts the interval
    /// at the base; then the next tick is armed. A tool that starts or
    /// finishes while the model works re-arms the tick from then, so the next
    /// wait does not take a joined tick for quiet.
    pub(crate) fn tick_on_tools(
        &self,
        thread: &mut Thread,
        was_waiting: bool,
        changed: bool,
    ) -> Result<()> {
        let waits = thread.waiting_on_tools && (!was_waiting || changed);
        if thread.status != Status::Running
            || thread.queue_paused
            || thread.sleep.is_some()
            || !(waits || changed)
        {
            return Ok(());
        }
        let Some(persistent) = &thread.persistent else {
            return Ok(());
        };
        let quiet = waits
            && !changed
            && persistent.busy_tick.is_none()
            && self.quiet_joined_tick(&thread.id)?;
        if let Some(persistent) = &mut thread.persistent {
            persistent.busy_tick = None;
            persistent.quiet_ticks = if quiet {
                persistent.quiet_ticks.saturating_add(1)
            } else {
                0
            };
        }
        if !waits || self.tick_ready(thread)? {
            self.set_tick(thread)?;
        }
        Ok(())
    }

    /// Arms the tick of a turn that already waits on tools when something
    /// other than its coming to wait calls for one: Persist turned on or
    /// changed, or an approval that lets the turn run again.
    pub(crate) fn arm_tick_already_waiting(&self, thread: &mut Thread) -> Result<()> {
        if thread.status == Status::Running
            && !thread.queue_paused
            && thread.sleep.is_none()
            && thread
                .persistent
                .as_ref()
                .is_some_and(|persistent| persistent.busy_tick.is_none())
            && self.tick_ready(thread)?
        {
            self.set_tick(thread)?;
        }
        Ok(())
    }

    /// A reply written while a running turn's tick is armed, as a
    /// heartbeat's can be with the turn still waiting on its tools, is work:
    /// it restarts the interval at the base.
    pub(crate) fn rearm_tick_on_reply(&self, thread: &mut Thread, item: &Value) -> Result<()> {
        if thread.status != Status::Running || !speaks(item) {
            return Ok(());
        }
        let Some(persistent) = &mut thread.persistent else {
            return Ok(());
        };
        if persistent.busy_tick.take().is_none() {
            return Ok(());
        }
        persistent.quiet_ticks = 0;
        self.arm_tick_already_waiting(thread)
    }

    /// Whether thread `id`'s latest input is a tick with no work or wake
    /// after it (`breaks_quiet`).
    fn quiet_joined_tick(&self, id: &str) -> Result<bool> {
        let input: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT seq, body FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='user' ORDER BY seq DESC LIMIT 1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((seq, body)) = input else {
            return Ok(false);
        };
        if !matches!(
            item_notice(&serde_json::from_str(&body)?),
            Some(Notice::Tick { .. })
        ) {
            return Ok(false);
        }
        let mut after = self
            .conn
            .prepare("SELECT body FROM items WHERE thread_id=?1 AND seq>?2")?;
        let mut rows = after.query(params![id, seq])?;
        while let Some(row) = rows.next()? {
            if breaks_quiet(&serde_json::from_str(&row.get::<_, String>(0)?)?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether persistent `thread` is quiet enough to arm its tick: idle,
    /// delegating, or in a turn that waits only on running tools. Open
    /// children, open requests, Needs-you questions, and running tools do not
    /// hold the tick back; queued work, unread peer events, and answers wake
    /// the thread sooner, a question that holds its requests (from an
    /// earlier build) waits for its answer, and retirement, setup, and a
    /// hold keep it from starting. An idle child that was delegated but
    /// never given work has nothing to tick for.
    fn tick_ready(&self, thread: &Thread) -> Result<bool> {
        let quiet = match thread.status {
            Status::Idle => !thread.delegated() || thread.delegation != Some(Delegation::Working),
            Status::Delegating => true,
            Status::Running => thread.waiting_on_tools && !thread.running_tools.is_empty(),
            _ => false,
        };
        let id = thread.id.as_str();
        Ok(quiet
            && thread.placement != Placement::Retired
            && !thread.retire_on_idle
            && thread.setup.is_none()
            && thread.hold.is_empty()
            && self.queued(Some(id))?.is_empty()
            && !self.has_pending_peers(id)?
            && !self.has_pending_answers(id)?
            && self.pending_question(id)?.is_none())
    }

    /// Arms the safety-net tick of a quiet persistent thread (`tick_ready`),
    /// or re-arms a failed, disconnected, or killed one with backoff. An idle
    /// or failed thread's tick is its `sleep`; a delegating thread's is
    /// `persistent.busy_tick`, and a turn waiting on tools arms its own
    /// (`tick_on_tools`). A paused queue (Stop), an agent-chosen
    /// `sleep_thread` deadline, and a tick already armed take precedence.
    pub(crate) fn arm_tick(&self, thread: &mut Thread) -> Result<()> {
        if thread.queue_paused || thread.sleep.is_some() {
            return Ok(());
        }
        let Some(persistent) = &thread.persistent else {
            return Ok(());
        };
        match thread.status {
            Status::Idle => {
                // A busy tick left by a path that set the thread idle
                // outside a status event is not an idle tick.
                if let Some(persistent) = &mut thread.persistent {
                    persistent.busy_tick = None;
                }
                if !self.tick_ready(thread)? {
                    return Ok(());
                }
            }
            Status::Delegating => {
                if persistent.busy_tick.is_some() || !self.tick_ready(thread)? {
                    return Ok(());
                }
            }
            Status::Failed | Status::Disconnected | Status::Killed if thread.hold.is_empty() => {
                if let Some(persistent) = &mut thread.persistent {
                    persistent.failures += 1;
                }
            }
            _ => return Ok(()),
        }
        self.set_tick(thread)
    }

    /// Sets `thread`'s next tick one interval (with backoff) from now, or at
    /// a quota-exhausted failure's retry time.
    fn set_tick(&self, thread: &mut Thread) -> Result<()> {
        let Some(persistent) = thread.persistent.as_mut() else {
            return Ok(());
        };
        let failed = matches!(
            thread.status,
            Status::Failed | Status::Disconnected | Status::Killed
        );
        if !failed {
            persistent.failures = 0;
            persistent.retry_after = None;
        }
        let now = Utc::now();
        let interval_secs = tick_interval(persistent, self.ticks.tick_backoff_max_minutes);
        let until = if thread.status == Status::Failed
            && let Some(retry_at) = persistent
                .retry_after
                .as_deref()
                .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
                .map(|at| at.with_timezone(&Utc))
        {
            let stagger = phase(&self.host, &thread.id, MAX_TICK_PHASE);
            retry_at.max(now)
                + chrono::Duration::from_std(stagger).context("Tick delay out of range")?
        } else {
            now + chrono::Duration::from_std(tick_delay(
                &self.host,
                &thread.id,
                persistent,
                self.ticks.tick_backoff_max_minutes,
            ))
            .context("Tick delay out of range")?
        };
        let until = until.to_rfc3339_opts(SecondsFormat::Millis, true);
        if matches!(thread.status, Status::Delegating | Status::Running) {
            persistent.busy_tick = Some(until);
            return Ok(());
        }
        thread.sleep = Some(ThreadSleep {
            until,
            reminder: TICK_REMINDER.to_owned(),
            pending: false,
            tick: true,
            failures: 0,
            interval_secs: Some(interval_secs),
        });
        Ok(())
    }

    /// Advances a failed due deadline (`reminder.until`, `sleep.until`, or
    /// `nudge.due`) with exponential capped backoff and increments its failure
    /// counter in a single transaction so one persistently failing thread never
    /// starves other threads on this host or tight-loops `check_due`.
    pub(crate) fn backoff_due_deadline(
        &mut self,
        id: &str,
        object_key: &str,
        deadline_field: &str,
        now: DateTime<Utc>,
    ) -> Result<(u32, String)> {
        let obj_path = format!("$.{object_key}");
        let deadline_path = format!("$.{object_key}.{deadline_field}");
        let failures_path = format!("$.{object_key}.failures");
        self.atomically("backoff_due_deadline", |store| {
            let current: u32 = store
                .conn
                .query_row(
                    "SELECT coalesce(json_extract(body,?2),0) FROM threads WHERE id=?1",
                    params![id, &failures_path],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let next_failures = current.saturating_add(1);
            let delay_secs = wake_failure_backoff_secs(next_failures);
            let next_deadline = (now + chrono::Duration::seconds(delay_secs as i64))
                .to_rfc3339_opts(SecondsFormat::Millis, true);
            store.conn.execute(
                "UPDATE threads SET body=json_set(body,?2,?3,?4,?5) WHERE id=?1 AND json_type(body,?6)='object'",
                params![
                    id,
                    &deadline_path,
                    &next_deadline,
                    &failures_path,
                    next_failures,
                    &obj_path
                ],
            )?;
            Ok((next_failures, next_deadline))
        })
    }

    /// Due deadlines that start a turn: a persistent thread's reminder or
    /// tick, and a non-persistent thread's reminder when the thread has an
    /// open task (`sleep_resumes`). Each gets a queued human-origin request
    /// instead of a system alert. A persistent thread's reminder fires
    /// whenever the thread is not mid-turn, including while it delegates or
    /// its turn waits on running tools, which it joins (`action::joins_quietly`);
    /// queuing it clears the armed tick, so the tick never fires alongside.
    /// A disconnected persistent thread's tick carries the restart recovery
    /// prompt and goes first; its reminder waits for the next idle.
    pub fn wake_requests_due(&mut self, now: &str) -> Result<Vec<(Thread, QueuedMessage)>> {
        let now_utc = DateTime::parse_from_rfc3339(now)
            .context("Invalid tick check timestamp")?
            .with_timezone(&Utc);
        let now = now_utc.to_rfc3339_opts(SecondsFormat::Millis, true);
        let mut woke = Vec::new();
        let reminders = rows(&self.conn, DUE_REMINDERS, [&now, &self.host])?;
        for value in reminders {
            let thread_id = value["id"].as_str().unwrap_or_default().to_owned();
            let step = (|| -> Result<(Thread, QueuedMessage)> {
                let mut thread: Thread = serde_json::from_value(value)?;
                let reminder = thread
                    .reminder
                    .take()
                    .context("Due thread has no reminder")?;
                let message = self.enqueue_reminder_with(
                    &thread.id,
                    Notice::Reminder {
                        text: reminder.text,
                    },
                    true,
                )?;
                Ok((self.thread(&thread.id)?, message))
            })();
            match step {
                Ok(entry) => woke.push(entry),
                Err(error) => {
                    let backed_off =
                        self.backoff_due_deadline(&thread_id, "reminder", "until", now_utc);
                    match backed_off {
                        Ok((failures, retry_at)) => warn!(
                            thread = %thread_id,
                            failures,
                            retry_at = %retry_at,
                            error = %format!("{error:#}"),
                            "waking due reminder failed; backing off and continuing"
                        ),
                        Err(backoff_error) => warn!(
                            thread = %thread_id,
                            error = %format!("{error:#}"),
                            backoff_error = %format!("{backoff_error:#}"),
                            "waking due reminder failed and backoff update also failed; skipping thread"
                        ),
                    }
                }
            }
        }
        for value in rows(&self.conn, DUE_BUSY_TICKS, [&now, &self.host])? {
            let thread: Thread = match serde_json::from_value(value) {
                Ok(thread) => thread,
                Err(error) => {
                    warn!(error = %error, "reading a thread with a due tick failed; skipping it");
                    continue;
                }
            };
            if self.warp_budget_spent_for_thread(&thread.id)?.is_some() {
                continue;
            }
            let minutes = thread.persistent.as_ref().map_or(0, |persistent| {
                tick_interval(persistent, self.ticks.tick_backoff_max_minutes).div_ceil(60)
            });
            match self.enqueue_reminder(&thread.id, Notice::Tick { minutes }) {
                Ok(message) => woke.push((self.thread(&thread.id)?, message)),
                Err(error) => {
                    let retry_at = (now_utc
                        + chrono::Duration::seconds(WAKE_FAILURE_BACKOFF_MAX_SECS as i64))
                    .to_rfc3339_opts(SecondsFormat::Millis, true);
                    warn!(
                        thread = %thread.id,
                        retry_at = %retry_at,
                        error = %format!("{error:#}"),
                        "waking a busy thread's due tick failed; retrying later"
                    );
                    self.conn.execute(
                        "UPDATE threads SET body=json_set(body,'$.persistent.busyTick',?2) WHERE id=?1 AND json_type(body,'$.persistent')='object'",
                        params![thread.id, retry_at],
                    )?;
                }
            }
        }
        let candidates = rows(&self.conn, DUE_SLEEPS, [&now, &self.host])?;
        for value in candidates {
            let thread_id = value["id"].as_str().unwrap_or_default().to_owned();
            let step = (|| -> Result<Option<(Thread, QueuedMessage)>> {
                let thread: Thread = serde_json::from_value(value)?;
                let sleep = thread
                    .sleep
                    .as_ref()
                    .context("Due thread has no deadline")?;
                if sleep.tick && self.warp_budget_spent_for_thread(&thread.id)?.is_some() {
                    return Ok(None);
                }
                let Some(persistent) = thread.persistent else {
                    if self.sleep_resumes(&thread.id)? {
                        let message = self.enqueue_reminder(
                            &thread.id,
                            Notice::Reminder {
                                text: sleep.reminder.clone(),
                            },
                        )?;
                        return Ok(Some((self.thread(&thread.id)?, message)));
                    }
                    return Ok(None);
                };
                let interrupted_at = (sleep.tick && thread.status == Status::Disconnected)
                    .then(|| self.interrupted_at(&thread.id))
                    .transpose()?;
                let notice = match interrupted_at {
                    Some(since) => Notice::Interrupted { since },
                    None if sleep.tick => Notice::Tick {
                        minutes: if persistent.retry_after.is_some() {
                            persistent
                                .last_failure
                                .as_ref()
                                .and_then(|failure| DateTime::parse_from_rfc3339(&failure.at).ok())
                                .map(|at| {
                                    let elapsed = now_utc
                                        .signed_duration_since(at.with_timezone(&Utc))
                                        .num_seconds();
                                    (elapsed.max(1) as u64).div_ceil(60)
                                })
                                .unwrap_or_else(|| persistent.tick_secs.div_ceil(60))
                        } else {
                            sleep
                                .interval_secs
                                .unwrap_or_else(|| {
                                    tick_interval(&persistent, self.ticks.tick_backoff_max_minutes)
                                })
                                .div_ceil(60)
                        },
                    },
                    None => Notice::Reminder {
                        text: sleep.reminder.clone(),
                    },
                };
                let message = self.enqueue_reminder(&thread.id, notice)?;
                Ok(Some((self.thread(&thread.id)?, message)))
            })();
            match step {
                Ok(Some(entry)) => woke.push(entry),
                Ok(None) => {}
                Err(error) => {
                    let backed_off =
                        self.backoff_due_deadline(&thread_id, "sleep", "until", now_utc);
                    match backed_off {
                        Ok((failures, retry_at)) => warn!(
                            thread = %thread_id,
                            failures,
                            retry_at = %retry_at,
                            error = %format!("{error:#}"),
                            "waking due sleep/tick failed; backing off and continuing"
                        ),
                        Err(backoff_error) => warn!(
                            thread = %thread_id,
                            error = %format!("{error:#}"),
                            backoff_error = %format!("{backoff_error:#}"),
                            "waking due sleep/tick failed and backoff update also failed; skipping thread"
                        ),
                    }
                }
            }
        }
        Ok(woke)
    }

    /// Due reminders on non-persistent threads with nothing open post a
    /// system item and mark the thread unread; no turn starts.
    pub fn wake_due(&mut self, now: &str) -> Result<Vec<(Thread, Item)>> {
        let now = DateTime::parse_from_rfc3339(now)
            .context("Invalid reminder check timestamp")?
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        let mut candidates = Vec::new();
        for value in rows(&self.conn, DUE_IDLE_REMINDERS, [&now, &self.host])? {
            let thread: Thread = serde_json::from_value(value)?;
            if !self.sleep_resumes(&thread.id)? {
                candidates.push(thread);
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut woke = Vec::new();
        for mut thread in candidates {
            let sleep = thread
                .sleep
                .take()
                .context("Due thread has no sleep deadline")?;
            thread.raise_unread();
            let item = Item {
                id: Uuid::new_v4().to_string(),
                thread_id: thread.id.clone(),
                kind: ItemKind::System,
                text: sleep.reminder,
                state: ItemState::Complete,
                request: None,
                tool: None,
                at: Some(now.clone()),
                done_at: Some(now.clone()),
                attachments: Vec::new(),
                answer_to: None,
                message: None,
                from: None,
                interrupted_at: None,
                display: Default::default(),
                notification: false,
                answers: None,
                needs: Vec::new(),
                reply: false,
                reply_to: None,
                unacked: None,
                scheduled: false,
                to: None,
                peer: None,
                awaits_read: false,
                read_at: None,
            };
            let event = json!({"kind":"item","threadId":thread.id,"item":item});
            tx.execute(
                "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
                params![now, thread.id, event.to_string()],
            )?;
            tx.execute(
                "INSERT INTO items VALUES(?1,?2,?3,?4)",
                params![
                    thread.id,
                    item.id,
                    serde_json::to_string(&item)?,
                    tx.last_insert_rowid()
                ],
            )?;
            tx.execute(
                "UPDATE threads SET body=?2 WHERE id=?1",
                params![thread.id, serde_json::to_string(&thread)?],
            )?;
            woke.push((thread, item));
        }
        tx.commit()?;
        Ok(woke)
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once in `check_due`, after the due ticks are chosen and before
    /// any is marked or delivered.
    pub(crate) static AFTER_TICKS_CHOSEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `resume_persistent`, after it read every thread's counts
    /// and before it resumes any.
    pub(crate) static AFTER_PERSISTENT_COUNTS: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `resume_persistent`, after the first thread it resumes.
    pub(crate) static AFTER_PERSISTENT_THREAD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

pub fn check_due(core: &Core) {
    // The memory agent's dreams, twice a day.
    if let Err(error) = crate::memory_agent::dream_if_due(core) {
        tracing::warn!(error = %format!("{error:#}"), "asking the memory agent to dream");
    }
    // A proposal awaiting the user has its card.
    if let Err(error) = crate::memory::card_waiting_proposals(core) {
        tracing::warn!(error = %format!("{error:#}"), "posting cards for waiting memory proposals");
    }
    if let Err(error) = crate::placement_undo::finalize_due(core) {
        crate::errors::internal(
            core,
            None,
            "Finalizing expired placement undo windows failed",
            &error,
        );
    }
    if let Err(error) = crate::waiting::end_unanswerable(core) {
        crate::errors::internal(
            core,
            None,
            "Ending waits for retired threads failed",
            &error,
        );
    }
    let result = (|| -> Result<()> {
        let state = &core.state;
        let (woke, ticked) = {
            let mut store = state.store.lock();
            let now = store.now()?;
            let mut ticked = store.wake_requests_due(&now)?;
            ticked.extend(store.wake_nudges_due(&now)?);
            // Each thread's counts as its tick is chosen, in the same hold of
            // the store's lock, where a Stop raises them: a Stop since leaves
            // the thread as the Stop left it.
            let ticked: Vec<_> = ticked
                .into_iter()
                .map(|(thread, message)| {
                    let epochs = state.agent.epochs(&thread.id);
                    (thread, message, epochs)
                })
                .collect();
            (store.wake_due(&now)?, ticked)
        };
        #[cfg(test)]
        AFTER_TICKS_CHOSEN.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        for (thread, message, epochs) in ticked {
            crate::queue::emit(core, &thread.id)?;
            if matches!(thread.status, Status::Delegating | Status::Running) {
                // The steer starts a turn on the delegating thread's idle
                // session, or joins the turn that waits on running tools at
                // its next model call, never a second turn. A delegating
                // thread's delivery marks it Running once the
                // gate admits that turn (`action::send`), not here: a drain
                // holds the delivery until it ends, and a thread marked
                // Running meanwhile would count as a running turn for heal
                // (`agent::running_turns`) with none to end it. A Stop since
                // its counts were read, or a paused queue (Stop All's), holds
                // the steer: a reminder is River Pilot's own and never lifts a
                // pause, so it waits for Resume.
                let held = {
                    let store = state.store.lock();
                    state.agent.stop_epoch(&thread.id) != epochs.stops
                        || store
                            .thread(&thread.id)
                            .map_or(true, |thread| thread.queue_paused)
                };
                if held {
                    continue;
                }
                crate::queue::advance(
                    core,
                    &thread.id,
                    Some(message.id),
                    crate::queue::Delivery::Steer,
                    epochs,
                );
            } else {
                crate::queue::advance(
                    core,
                    &thread.id,
                    None,
                    crate::queue::Delivery::Queue,
                    epochs,
                );
            }
        }
        for (thread, item) in woke {
            let mut value = serde_json::to_value(&item)?;
            state.store.lock().set_item_seq(&mut value)?;
            core.emit(
                "river-pilot-event",
                json!({"kind":"item","threadId":thread.id,"item":value}),
            )?;
            crate::warps::emit_thread(core, &thread)?;
            core.emit("river-pilot-changed", &thread.id)?;
            crate::notify::reminder(core, &thread.id, &item.text);
            crate::badge::refresh(core);
        }
        Ok(())
    })();
    if let Err(error) = result {
        crate::errors::internal(core, None, "Checking thread sleep deadlines failed", &error);
    }
}

/// Wakes every unheld persistent thread once after a launch: the restart
/// notice starts its turn, and the queued requests and peer events that
/// reached it before the restart ride along.
pub fn resume_persistent(core: &Core) -> Result<()> {
    let state = &core.state;
    let (restart, persistent, counts) = {
        let mut store = state.store.lock();
        let persistent = rows(
            &store.conn,
            "SELECT body FROM threads WHERE json_extract(body,'$.persistent') IS NOT NULL AND json_extract(body,'$.placement')!='retired' ORDER BY rowid",
            [],
        )?
        .into_iter()
        .map(|thread| serde_json::from_value::<Thread>(thread).context("Persistent thread"))
        .collect::<Result<Vec<_>>>()?;
        // Every thread's counts with the snapshot that decides which are
        // resumed, in this one hold of the store's lock, where a Stop raises
        // them, before any is resumed: a Stop on one while an earlier one
        // resumes applies to it.
        let counts: HashMap<String, crate::agent::Epochs> = persistent
            .iter()
            .map(|thread| (thread.id.clone(), state.agent.epochs(&thread.id)))
            .collect();
        (store.restart.take(), persistent, counts)
    };
    #[cfg(test)]
    AFTER_PERSISTENT_COUNTS.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    let host = state.host.clone();
    for thread in persistent
        .iter()
        .filter(|thread| !thread.queue_paused && thread.moved_to.is_none() && thread.host == host)
    {
        let id = &thread.id;
        let epochs = counts[id];
        let eligible = if let Some(restart) = &restart {
            crate::queue::submit_restart_notice(
                core,
                id,
                &host,
                &restart.at,
                |current| {
                    let mid_turn = restart.interrupted.iter().any(|item| &item.id == id);
                    mid_turn || !recently_noticed(current.restart_notice_at.as_deref(), &restart.at)
                },
                |store, is_external| {
                    if is_external {
                        // Filter BOTH restricted AND unrelated unshared threads
                        // out of external restart notices using the recipient's
                        // exact external read scope (`external_team_readable_threads`).
                        let allowed = store.external_team_readable_threads(id)?;
                        let visible_persistent: Vec<Thread> = persistent
                            .iter()
                            .filter(|t| allowed.contains(&t.id))
                            .cloned()
                            .collect();
                        let filtered_restart = Restart {
                            at: restart.at.clone(),
                            down_secs: restart.down_secs,
                            interrupted: restart
                                .interrupted
                                .iter()
                                .filter(|item| allowed.contains(&item.id))
                                .cloned()
                                .collect(),
                        };
                        Ok(restart_notice(&filtered_restart, &visible_persistent, id))
                    } else {
                        Ok(restart_notice(restart, &persistent, id))
                    }
                },
                epochs,
            )
            .with_context(|| format!("Sending persistent thread {id} the restart notice"))?
        } else {
            crate::queue::persistent_thread_eligible(core, id, &host, epochs)?
        };
        if eligible {
            crate::queue::advance(core, id, None, crate::queue::Delivery::Queue, epochs);
            state
                .agent
                .wake_peer(core, id)
                .with_context(|| format!("Waking persistent thread {id} after restart"))?;
        }
        #[cfg(test)]
        AFTER_PERSISTENT_THREAD.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
    }
    Ok(())
}

/// Wakes every thread holding answers recorded before a launch, so each
/// reaches its thread once even when the restart cut the first wake short.
pub fn deliver_pending_answers(core: &Core) -> Result<()> {
    let threads = crate::store::rows(
        &core.state.store.lock().conn,
        "SELECT DISTINCT json_quote(thread_id) FROM queued_messages WHERE json_extract(body,'$.answerTo') IS NOT NULL",
        [],
    )?;
    for thread in threads {
        let id = thread.as_str().context("Pending answer thread ID")?;
        core.state.agent.wake_peer(core, id).with_context(|| {
            format!("Waking thread {id} to read answers recorded before the restart")
        })?;
    }
    Ok(())
}

/// Starts what waits for idle thread `id`, as the end of its turn would:
/// its next queued message, where the queue would take it, or otherwise a
/// wake for its pending peer events, which `Agent::wake_peer` takes only
/// where it would have when they arrived. The restart's startup starts what
/// a drain held this way (`start_held`).
pub fn start_waiting(core: &Core, id: &str, epochs: crate::agent::Epochs) -> Result<()> {
    let queued = {
        let store = core.state.store.lock();
        let thread = store.thread(id)?;
        // The queue takes its oldest message, and only one no client is
        // editing.
        !thread.queue_paused
            && store
                .queued(Some(id))?
                .first()
                .is_some_and(|message| message.state == crate::queue::QueueState::Queued)
    };
    if queued {
        crate::queue::advance(core, id, None, crate::queue::Delivery::Queue, epochs);
        Ok(())
    } else {
        core.state.agent.wake_peer(core, id)
    }
}

/// Threads eligible to pick up held input at startup or on restoration.
pub(crate) fn can_start_held(thread: &Thread) -> bool {
    thread.placement != Placement::Retired
        && matches!(thread.status, Status::Idle | Status::Failed | Status::Killed)
        && !thread.deleted
        && !thread.queue_paused
        && !thread.stopped_by_user
        && !thread.stopped_by_all
        // Old ssh threads can never start a session (`Stored::read`).
        && thread.remote.is_none()
}

/// At startup, starts what a thread was left holding, as a drain leaves it
/// when the restart comes before its end: queued messages that started no
/// turn, and peer events whose wake did not run. Only a thread that is its
/// own, not mid-turn (Idle, or Failed or Killed, which a message would
/// start again), not persistent (`resume_persistent` takes those up), not
/// Stopped (its queue stays paused), and not one an earlier River Pilot ran over
/// ssh, whose session can never start. Its queue then delivers as it
/// would any message the user sent, where the queue would take it; and a
/// peer wake runs only where `wake_peer` would have started one when the
/// events arrived. Nothing else at startup starts such work: a message to
/// such a thread starts at once, so before drains none kept one across a
/// restart.
pub fn start_held(core: &Core) -> Result<()> {
    let threads: Vec<(String, crate::agent::Epochs)> = {
        let store = core.state.store.lock();
        store
            .threads()?
            .into_iter()
            .filter(|thread| {
                store.owns(thread) && can_start_held(thread) && thread.persistent.is_none()
            })
            // Each thread's counts as it is chosen, in this hold of the
            // store's lock, where a Stop raises them.
            .map(|thread| {
                let epochs = core.state.agent.epochs(&thread.id);
                (thread.id, epochs)
            })
            .collect()
    };
    // One thread's failure is its own: reported to it, while every other
    // thread still starts what it held. Startup runs this once, so a thread
    // skipped here would keep its messages until something else woke it.
    for (id, epochs) in threads {
        if let Err(error) = start_waiting(core, &id, epochs) {
            crate::errors::report(
                core,
                Some(&id),
                &format!("Starting what thread {id} held across the restart: {error:#}"),
            );
        }
    }
    Ok(())
}

/// A thread this launch found mid-turn and may resume on its own: not
/// stopped by Stop All, held, sleeping, retired, parked, moved, or
/// finished. (A thread the user stopped one at a time is idle, not
/// interrupted, so it never qualifies.)
pub fn interrupted(thread: &Thread) -> bool {
    thread.status == Status::Disconnected
        && thread.placement != Placement::Retired
        && !thread.stopped_by_all
        && !thread.stopped_by_user
        && thread.hold.is_empty()
        && thread.sleep.is_none()
        && thread.setup.is_none()
        && thread.moved_to.is_none()
        && thread.delegation != Some(crate::model::Delegation::Finished)
}

/// Resumes every thread the last shutdown interrupted mid-turn, most
/// recently used first. A restart is not a reason for work to stop: each
/// gets the same recovery request the Resume button sends. Threads a human
/// stopped, with Stop or Stop All, stay stopped.
///
/// An older build wrote the same session-ended error and no stop marker both
/// when it shut down mid-turn and when a Stop had to kill the session. Such
/// a thread may have been stopped on purpose, so it stays stopped until
/// someone resumes it; a shutdown in this build records nothing.
/// Sends thread `id` the recovery request the Resume button sends — or
/// reuses the one already recorded for this interruption (a resume whose
/// delivery a crash cut short, or that another path asked for first), so
/// one interruption is resumed once. Its id is derived from the moment of
/// interruption, so every caller derives the same one.
///
/// `epochs` are the thread's counts as the caller decided to resume it.
pub fn resume(core: &Core, id: &str, epochs: crate::agent::Epochs) -> Result<()> {
    let request = {
        let store = core.state.store.lock();
        let interrupted_at = store.interrupted_at(id)?;
        crate::store::derived_id(&format!("river-pilot resume\n{id}\n{interrupted_at}"))
    };
    crate::queue::submit(
        core,
        id,
        String::new(),
        Vec::new(),
        Vec::new(),
        crate::queue::Delivery::Now,
        crate::queue::RequestOrigin::Resume { request },
        epochs,
    )?;
    Ok(())
}

pub fn resume_interrupted(core: &Core) -> Result<()> {
    let memory_on = core.state.config.lock().memory.enabled;
    let mut threads: Vec<(Thread, crate::agent::Epochs)> = {
        let store = core.state.store.lock();
        store
            .threads()?
            .into_iter()
            .filter(|thread| {
                store.owns(thread) && thread.persistent.is_none() && interrupted(thread)
            })
            // The memory agent's turn is memory's: with memory off it
            // waits, its request kept, for memory to return.
            .filter(|thread| memory_on || !thread.memory_agent)
            .filter(|thread| !store.ended_session_disconnected(&thread.id).unwrap_or(true))
            // Each thread's counts as it is chosen, in this hold of the
            // store's lock, where a Stop raises them.
            .map(|thread| {
                let epochs = core.state.agent.epochs(&thread.id);
                (thread, epochs)
            })
            .collect()
    };
    threads.sort_by(|(a, _), (b, _)| b.last_used_at.cmp(&a.last_used_at));
    for (thread, epochs) in &threads {
        if core
            .state
            .store
            .lock()
            .peer_only_interruption(thread)
            .unwrap_or(false)
        {
            match crate::action::release_peer_only(core, &thread.id, *epochs) {
                Ok(Some(event)) => {
                    let _ = crate::action::wake_peer_only(core, &thread.id, &event);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        thread = %thread.id,
                        error = %format!("{error:#}"),
                        "resuming an interrupted peer-only thread at startup"
                    );
                }
            }
            continue;
        }
        if let Err(error) = resume(core, &thread.id, *epochs) {
            tracing::warn!(thread = %thread.id, error = %format!("{error:#}"), "resuming an interrupted thread at startup");
        }
    }
    if !threads.is_empty() {
        tracing::info!(
            resumed = threads.len(),
            "resumed interrupted threads at startup"
        );
    }
    Ok(())
}

/// Reopens the store the way a launch does and runs the persistent-thread
/// startup pass, so a desktop test can relaunch recovery without a new app.
///
/// `params.disconnected` names threads to leave `disconnected`, as a crash
/// mid-turn does. They are written under the store lock held across the
/// reopen, so no write from the running core can land in between.
#[cfg(feature = "desktop-test")]
pub fn test_restart(core: &Core, params: &serde_json::Value) -> Result<()> {
    let state = &core.state;
    {
        // Held across the reopen so no in-process write races the startup migrations.
        let mut store = state.store.lock();
        for id in params["disconnected"].as_array().into_iter().flatten() {
            let id = id.as_str().context("a disconnected thread id")?;
            store.conn.execute(
                "UPDATE threads SET body=json_set(body,'$.status','disconnected') WHERE id=?1",
                [id],
            )?;
            let status: String = store.conn.query_row(
                "SELECT json_extract(body,'$.status') FROM threads WHERE id=?1",
                [id],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                status == "disconnected",
                "thread {id} reads {status} before the restart"
            );
        }
        // The store's lock goes on with the store, as it does across a
        // launch: the process that holds it keeps it (`Store::open_locked`).
        let reopened = match store.lock() {
            Some(lock) => Store::open_locked(&state.root, lock),
            None => Store::open(&state.root),
        };
        *store = reopened.context("Reopening the store for a test restart")?;
    }
    crate::warp_budgets::reconcile_startup(core)?;
    crate::placement_undo::finalize_due(core)?;
    resume_persistent(core)?;
    resume_interrupted(core)?;
    deliver_pending_answers(core)?;
    start_held(core)
}

/// Applies `params.patch` to thread `params.id` as a JSON merge patch under
/// the store lock, so a desktop test sets up a thread's state without racing
/// the running core's own writes to the thread, such as the HEAD observation
/// that follows a create.
#[cfg(feature = "desktop-test")]
pub fn test_patch_thread(core: &Core, params: &serde_json::Value) -> Result<()> {
    let id = params["id"].as_str().context("a thread id")?;
    let patched = core.state.store.lock().conn.execute(
        "UPDATE threads SET body=json_patch(body,?2) WHERE id=?1",
        params![id, params["patch"].to_string()],
    )?;
    anyhow::ensure!(patched == 1, "thread {id} does not exist to patch");
    Ok(())
}

pub fn start(core: &Core) {
    let core = core.clone();
    core.runtime().spawn(async move {
        loop {
            check_due(&core);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}
