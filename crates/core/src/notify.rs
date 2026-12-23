use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::timeout;
use tracing::warn;

use crate::{
    app::Core,
    model::{Item, ItemKind, ItemState, RuntimeEvent, Status, Thread},
    store::{Store, rows},
};

#[derive(Deserialize, JsonSchema)]
pub struct NotifyUser {
    pub message: String,
    /// fyi: transcript and unread badge only. normal (default): an alert unless the user's settings turn it off. urgent: a sounded alert and a time-sensitive push even when settings turn alerts off. Nothing alerts while the user is looking at this thread.
    #[serde(default)]
    pub priority: Priority,
    /// A decision requires question and blocked_on, and always give context (two or three plain sentences: the situation, the problem, and the fix you propose; link a document or a long list, never paste it); options, multiple, recommendation, and a decision's own priority (p0 to p3) are optional. Answers arrive as human messages without pausing this thread. A decision stays until the user answers or dismisses it or a newer declaration with the same question replaces it. Attach PRs for verified approval/merge chips.
    #[serde(default)]
    pub needs: Vec<crate::needs_human::DeclaredNeed>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Fyi,
    #[default]
    Normal,
    Urgent,
}

/// What a click on a notification opens: the thread it is about and, in
/// it, the item it names (the message, the reply, or the question or
/// approval that waits on the user), if any.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotificationTarget {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

/// Whether an alert shows, decided from the user's settings and the
/// priority the agent asked for. A thread the user is looking at never
/// alerts: they already see what changed.
pub(crate) fn alert(priority: Priority, enabled: bool, shown: bool) -> bool {
    !shown
        && match priority {
            Priority::Fyi => false,
            Priority::Normal => enabled,
            Priority::Urgent => true,
        }
}

impl NotifyUser {
    pub(crate) fn into_item(self, thread_id: &str) -> Result<Item> {
        ensure!(
            !self.message.trim().is_empty(),
            "Notification message must not be empty"
        );
        Ok(Item {
            id: uuid::Uuid::new_v4().to_string(),
            thread_id: thread_id.to_owned(),
            kind: ItemKind::Assistant,
            text: self.message,
            state: ItemState::Complete,
            request: None,
            tool: None,
            at: None,
            done_at: None,
            attachments: Vec::new(),
            answer_to: None,
            message: None,
            from: None,
            interrupted_at: None,
            display: Default::default(),
            notification: true,
            answers: None,
            needs: self.needs,
            reply: false,
            reply_to: None,
            unacked: None,
            scheduled: false,
            to: None,
            peer: None,
            awaits_read: false,
            read_at: None,
        })
    }
}

pub fn publish(
    core: &Core,
    thread_id: &str,
    input_id: Option<&str>,
    input: Value,
) -> Result<Value> {
    let mut input: NotifyUser = serde_json::from_value(input).context("Invalid notification")?;
    crate::hosted_search::strip_markers(&mut input.message);
    let needs = input.needs.clone();
    for need in &needs {
        crate::needs_human::ensure_declarable(need)?;
        need.validate()?;
    }
    let recipient = core.state.store.lock().notify_recipient(thread_id)?;
    if let Some(recipient) = recipient {
        return relay(core, thread_id, &recipient, &input);
    }
    let owner_alert = core.state.store.lock().owner_alert(thread_id)?;
    let input_id = match input_id {
        Some(input_id) => input_id,
        None if owner_alert => "",
        None => bail!("Notification has no originating user input"),
    };
    let priority = input.priority;
    let item = input.into_item(thread_id)?;
    let id = item.id.clone();
    crate::agent::try_emit(
        core,
        thread_id,
        RuntimeEvent::Notification {
            item: Box::new(item),
            input_id: input_id.to_owned(),
            priority,
        },
    )?;
    core.state
        .store
        .lock()
        .declare_needs(thread_id, Some(&id), &needs)?;
    let declared = rows(
        &core.state.store.lock().conn,
        "SELECT json_object('id',id,'questionId',json_extract(body,'$.questionId')) FROM human_decisions WHERE thread_id=?1 AND json_extract(body,'$.itemId')=?2 ORDER BY rowid",
        params![thread_id, id],
    )?;
    crate::needs_human::emit(core)?;
    crate::repo_urls::schedule(core, thread_id);
    Ok(
        json!({"id":id,"needs":declared,"status":"published","instruction":"Your message is now in the transcript. Alert delivery follows the user's notification settings and focus. Do not repeat it in a final reply. Continue unfinished work; if nothing else needs reporting, end silently. Background tools keep running."}),
    )
}

/// Delivers a notification to the thread `thread_id` answers to as a peer
/// event, with its needs as text, instead of alerting the user.
fn relay(core: &Core, thread_id: &str, recipient: &str, input: &NotifyUser) -> Result<Value> {
    crate::peers::reject_shared_thread(core, recipient, "relaying notifications to a shared host")?;
    let mut text = input.message.trim().to_owned();
    ensure!(!text.is_empty(), "Notification message must not be empty");
    if !input.needs.is_empty() {
        text.push_str("\n\nNeeds this thread asked to raise (not posted to the user):");
        for need in &input.needs {
            let kind = match need.kind {
                crate::needs_human::DeclaredKind::Decision => "decision",
                crate::needs_human::DeclaredKind::PrApproval => "pr_approval",
                crate::needs_human::DeclaredKind::Action => "action",
            };
            text.push_str(&format!("\n- {kind}: {} ({})", need.title, need.url));
            if let Some(due) = &need.due {
                text.push_str(&format!("; due: {due}"));
            }
            if let Some(body) = &need.body {
                text.push_str(&format!("; steps: {body}"));
            }
            if let Some(question) = &need.question {
                text.push_str(&format!("; question: {question}"));
            }
            if !need.options.is_empty() {
                text.push_str(&format!("; options: {}", need.options.join(" | ")));
            }
            if let Some(blocked_on) = &need.blocked_on {
                text.push_str(&format!("; blocked on: {blocked_on}"));
            }
            if let Some(context) = &need.context {
                text.push_str(&format!("; context: {context}"));
            }
            let recommendations = need.resolved_recommendations();
            if !recommendations.is_empty() {
                text.push_str(&format!("; recommended: {}", recommendations.join(", ")));
            }
        }
        // The needs become part of a message here, not Needs-you items.
        crate::hosted_search::strip_markers(&mut text);
    }
    let event = {
        let mut store = core.state.store.lock();
        let request = store
            .requests(thread_id, crate::delegation::RequestState::Active)?
            .into_iter()
            .rev()
            .find(|request| matches!(&request.caller, crate::delegation::Caller::Thread { thread } if thread == recipient))
            .map(|request| request.id);
        store.post_peer(
            recipient,
            thread_id,
            request.as_deref(),
            crate::delegation::PeerKind::Message,
            &text,
        )?
    };
    crate::delegation::emit_peers(core, recipient, std::slice::from_ref(&event));
    core.state.agent.wake_peer(core, recipient)?;
    Ok(json!({
        "status": "relayed",
        "to": recipient,
        "event": event.id,
        "instruction": format!("This thread answers to thread {recipient}, so your message went to it as a peer event, not to the user; needs were included as text, not posted to Needs you. That thread decides what reaches the user. Continue unfinished work."),
    }))
}

impl Store {
    /// The thread a `notify_user` from `thread_id` goes to instead of the
    /// user: the current active request's thread caller, else the thread it
    /// reports to. `None` for a thread acting for the user or a published thread
    /// alerting its owner, for a request the user typed in this thread, or
    /// when that thread is retired or moved, or a shared daemon's.
    pub fn notify_recipient(&self, thread_id: &str) -> Result<Option<String>> {
        let thread = self.thread(thread_id)?;
        if thread.delegate || self.owner_alert(thread_id)? {
            return Ok(None);
        }
        let active = self
            .requests(thread_id, crate::delegation::RequestState::Active)?
            .into_iter()
            .find(|request| thread.request_id.as_deref() == Some(request.id.as_str()));
        let recipient = match active {
            Some(request) => match request.caller {
                crate::delegation::Caller::Thread { thread } => Some(thread),
                // What the user typed here is answered to them, as its
                // final reply is; River Pilot's own requests (ticks, reminders,
                // nudges, Builds, recoveries) report as before.
                crate::delegation::Caller::User if request.typed => None,
                _ => thread.reports_to,
            },
            None => thread.reports_to,
        };
        // A thread of a shared daemon takes nothing from this one: the
        // notification goes to the user instead (`peers::reject_shared_thread`).
        Ok(recipient.filter(|recipient| {
            recipient != thread_id
                && self.thread(recipient).is_ok_and(|recipient| {
                    recipient.placement != crate::model::Placement::Retired
                        && recipient.moved_to.is_none()
                        && !self.remembered_shared(&recipient.host).unwrap_or(true)
                })
        }))
    }

    /// Marks a `notification` event's message as the answer to the message
    /// it follows (`item.answers`) when that message is one the user typed
    /// while the thread was working and this is the first notification
    /// since. A notification about the task the thread was started with
    /// stays unmarked.
    pub(crate) fn address_answer(&self, id: &str, event: &mut Value) -> Result<()> {
        let Some(input) = event["inputId"].as_str().filter(|input| !input.is_empty()) else {
            return Ok(());
        };
        let answers: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM requests WHERE id=?1 AND thread_id=?2 AND json_extract(body,'$.state')='active' AND json_extract(body,'$.typed') AND json_extract(body,'$.joined') AND json_extract(body,'$.notificationId') IS NULL)",
                params![input, id],
                |row| row.get(0),
            )
            .context("Reading the request a notification answers")?;
        if answers {
            event["item"]["answers"] = json!(input);
        }
        Ok(())
    }

    pub(crate) fn completion_reply(&self, thread: &Thread) -> Result<Option<Item>> {
        if !thread.active_turn
            || !thread.status.busy()
            || thread.queue_paused
            || thread.persistent.is_some()
            || thread.sleep.is_some()
            || !thread.running_tools.is_empty()
            || self.viewing.as_deref() == Some(&thread.id)
            || !self.human_recipient(&thread.id)?
        {
            return Ok(None);
        }
        let body: Option<String> = self.conn.query_row(
            "SELECT i.body FROM requests r JOIN items i ON i.thread_id=r.thread_id AND i.id=json_extract(r.body,'$.completionReplyId') WHERE r.id=?1 AND r.thread_id=?2 AND json_extract(r.body,'$.state')='active' AND json_extract(i.body,'$.completedSeq')>coalesce(json_extract(r.body,'$.readSeq'),0) AND json_extract(i.body,'$.completedSeq')>coalesce((SELECT seq FROM items WHERE thread_id=r.thread_id AND id=json_extract(r.body,'$.notificationId')),0)",
            params![thread.request_id, thread.id],
            |row| row.get(0),
        ).optional().context("Reading unread completion reply")?;
        body.map(|body| serde_json::from_str(&body).context("Decoding completion reply"))
            .transpose()
    }

    /// A published thread woken by its team conversations, a thread that
    /// acts for the user woken by peer events, or a persistent thread that
    /// answers to no other thread may alert the user with `notify_user` with
    /// no human request active: that is how it raises an urgent conversation
    /// or what its workers reported. A persistent thread's idle never
    /// alerts, so with no caller left `notify_user` is its only way out.
    pub fn owner_alert(&self, thread_id: &str) -> Result<bool> {
        let thread = self.thread(thread_id)?;
        let standing =
            thread.persistent.is_some() && thread.parent.is_none() && thread.reports_to.is_none();
        Ok(thread.active_turn
            && (thread.publication.is_some() || thread.delegate || standing)
            && self.answers_nobody(&thread)?)
    }

    /// Whether `thread`'s current turn answers no request: peer events alone
    /// started it, or the requests it had settled while its workers run.
    pub(crate) fn answers_nobody(&self, thread: &crate::model::Thread) -> Result<bool> {
        Ok(thread.peer_only
            || self
                .requests(&thread.id, crate::delegation::RequestState::Active)?
                .is_empty())
    }

    pub fn user_notified(&self, thread_id: &str) -> Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM requests WHERE id=(SELECT json_extract(body,'$.requestId') FROM threads WHERE id=?1) AND thread_id=?1 AND json_extract(body,'$.state')='active' AND json_extract(body,'$.notificationId') IS NOT NULL)",
            [thread_id],
            |row| row.get(0),
        ).context("Reading current request notification")
    }
}

pub fn runtime_event(
    core: &Core,
    thread_id: &str,
    event: &RuntimeEvent,
    completion: Option<&Item>,
) {
    let Some(status) = completion
        .map(|_| Status::Idle)
        .or_else(|| notification_status(event))
    else {
        return;
    };
    let (message, item, priority) = match event {
        RuntimeEvent::Notification { item, priority, .. } => {
            (Some(item.text.as_str()), Some(item.id.as_str()), *priority)
        }
        _ => (
            completion.map(|item| item.text.as_str()),
            completion.map(|item| item.id.as_str()),
            Priority::Normal,
        ),
    };
    notify(core, thread_id, status, message, item, priority);
}

fn notification_status(event: &RuntimeEvent) -> Option<Status> {
    match event {
        RuntimeEvent::Notification { .. } => Some(Status::Idle),
        RuntimeEvent::Status {
            status: status @ (Status::Waiting | Status::Failed | Status::Disconnected),
            ..
        } => Some(*status),
        _ => None,
    }
}

/// Alerts the user that a thread posted a pending question or outside-turn
/// approval to Needs you while not transitioning to `Status::Waiting`; a click
/// opens `item` when named.
pub(crate) fn input_needed(core: &Core, thread_id: &str, item: Option<&str>) {
    notify(
        core,
        thread_id,
        Status::Waiting,
        None,
        item,
        Priority::Normal,
    );
}

fn notify(
    core: &Core,
    thread_id: &str,
    status: Status,
    message: Option<&str>,
    item: Option<&str>,
    priority: Priority,
) {
    let state = &core.state;
    let attention = {
        let store = state.store.lock();
        if let Ok(thread) = store.thread(thread_id)
            && (thread.deleted || (message.is_none() && thread.sleep.is_some()))
        {
            return;
        }
        if message.is_some() {
            store.owner_alert(thread_id).and_then(|alert| {
                Ok(alert || store.human_recipient(thread_id)? || store.thread(thread_id)?.delegate)
            })
        } else {
            store.human_attention(thread_id, status)
        }
    };
    match attention {
        Ok(false) => return,
        Ok(true) => {}
        Err(error) => {
            warn!(%error, "reading notification caller");
        }
    }
    let (enabled, sound) = {
        let config = state.config.lock();
        let enabled = match status {
            Status::Idle => config.notifications.on_idle,
            Status::Waiting => config.notifications.on_waiting,
            Status::Failed | Status::Disconnected => config.notifications.on_failed,
            Status::Running | Status::Delegating | Status::Killed => false,
        };
        (enabled, config.notifications.sound.clone())
    };
    if !alert(priority, enabled, shown(core, thread_id)) {
        return;
    }
    crate::modules::on_user_alert(
        core,
        &crate::modules::UserAlert {
            thread_id,
            status,
            message,
            priority,
        },
    );
    if suppressed() {
        return;
    }
    let sound = if priority == Priority::Urgent && sound.is_empty() {
        URGENT_SOUND.to_owned()
    } else {
        sound
    };
    let body = match status {
        Status::Idle => message.unwrap_or("Agent notification"),
        Status::Waiting => "Needs your input",
        Status::Failed => "Turn failed",
        Status::Disconnected => "Agent disconnected",
        Status::Running | Status::Delegating | Status::Killed => return,
    };
    let (title, target) = {
        let store = state.store.lock();
        (
            notification_title(&store, thread_id),
            notification_target(&store, thread_id, status, item),
        )
    };
    let title = match title {
        Ok(Some(title)) => title,
        Ok(None) => return,
        Err(error) => {
            warn!(
                thread_id,
                error = format!("{error:#}"),
                "building notification title"
            );
            return;
        }
    };
    core.platform
        .show_notification(&title, body, &sound, Some(&target));
}

/// Where a click on a `status` notification goes: `item` when the
/// notification names one, else the newest question or approval a waiting
/// thread asks; a failure opens the thread itself.
fn notification_target(
    store: &Store,
    thread_id: &str,
    status: Status,
    item: Option<&str>,
) -> NotificationTarget {
    let item_id = match item {
        Some(item) => Some(item.to_owned()),
        None if status == Status::Waiting => store
            .conn
            .query_row(
                "SELECT id FROM (SELECT id,seq FROM items INDEXED BY items_pending_questions WHERE thread_id=?1 AND json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending' UNION ALL SELECT id,seq FROM items INDEXED BY items_pending_approvals WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending') ORDER BY seq DESC LIMIT 1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or_else(|error| {
                warn!(thread_id, %error, "reading the item a notification opens");
                None
            }),
        None => None,
    };
    NotificationTarget {
        thread_id: thread_id.to_owned(),
        item_id,
    }
}

const URGENT_SOUND: &str = "Glass";

/// A hands-off process shows no alerts. A desktop scenario still sends
/// them to its window, which records them instead of showing them.
fn suppressed() -> bool {
    crate::agent::hands_off() && !(cfg!(feature = "desktop-test") && crate::agent::test_mode())
}

/// Whether the focused window shows `thread_id`: this daemon's own
/// selection, or the thread a window attached through another daemon
/// reported showing, which that daemon names in its focus line and this
/// one never selects.
fn shown(core: &Core, thread_id: &str) -> bool {
    core.platform.window_focused()
        && core.platform.shows(thread_id)
        && core
            .state
            .view
            .lock()
            .selected
            .as_deref()
            .is_none_or(|selected| selected == thread_id)
}

pub fn reminder(core: &Core, thread_id: &str, body: &str) {
    let state = &core.state;
    let (enabled, sound) = {
        let config = state.config.lock();
        (
            config.notifications.on_idle,
            config.notifications.sound.clone(),
        )
    };
    if !enabled || suppressed() {
        return;
    }
    if shown(core, thread_id) {
        return;
    }
    match notification_title(&state.store.lock(), thread_id) {
        Ok(Some(title)) => core.platform.show_notification(
            &title,
            body,
            &sound,
            Some(&NotificationTarget {
                thread_id: thread_id.to_owned(),
                item_id: None,
            }),
        ),
        Ok(None) => {}
        Err(error) => warn!(
            error = format!("{error:#}"),
            "building reminder notification title"
        ),
    }
}

fn notification_title(store: &Store, thread_id: &str) -> Result<Option<String>> {
    let thread = store.thread(thread_id)?;
    if thread.deleted {
        return Ok(None);
    }
    Ok(Some(match thread.warp {
        Some(warp) => format!("{} · {}", store.warp(&warp)?.name, thread.title),
        None => thread.title,
    }))
}

/// Where the system alert sounds are and how they play: the system sounds
/// with `afplay` on macOS, the freedesktop sound theme with `paplay` (which
/// PulseAudio and PipeWire both provide) on Linux. A Linux notification
/// names its sound the same way, as the freedesktop `sound-name` hint.
struct SoundTheme {
    dir: &'static str,
    extension: &'static str,
    player: &'static str,
}

const SOUND_THEME: SoundTheme = if cfg!(target_os = "macos") {
    SoundTheme {
        dir: "/System/Library/Sounds",
        extension: "aiff",
        player: "/usr/bin/afplay",
    }
} else {
    SoundTheme {
        dir: "/usr/share/sounds/freedesktop/stereo",
        extension: "oga",
        player: "paplay",
    }
};

pub async fn preview(sound: &str) -> Result<()> {
    if sound.is_empty() {
        return Ok(());
    }
    ensure!(
        sounds().iter().any(|name| name == sound),
        "Unknown system alert sound: {sound:?}"
    );
    if crate::agent::hands_off() {
        return Ok(());
    }
    let SoundTheme {
        dir,
        extension,
        player,
    } = SOUND_THEME;
    let path = Path::new(dir).join(format!("{sound}.{extension}"));
    river_pilot_harness::environment::may_spawn();
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "run to completion: the system's sound player (afplay, paplay) within its 10 s limit, killed on drop; a sound server it may start is the desktop's, not its own"
    )]
    let output = timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(player)
            .arg(path)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .with_context(|| format!("Playing system alert sound {sound:?} timed out after 10s"))?
    .with_context(|| format!("Starting {player} for system alert sound {sound:?}"))?;
    ensure!(
        output.status.success(),
        "Playing system alert sound {sound:?} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// Names of the system alert sounds a notification can play.
pub fn sounds() -> Vec<String> {
    let SoundTheme { dir, extension, .. } = SOUND_THEME;
    let mut names: Vec<String> = fs_err::read_dir(Path::new(dir))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    (path.extension().is_some_and(|ext| ext == extension))
                        .then(|| path.file_stem()?.to_str().map(str::to_owned))
                        .flatten()
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use uuid::Uuid;

    use std::sync::Arc;

    use super::{
        NotificationTarget, NotifyUser, Priority, alert, input_needed, notification_status,
        notification_target, notification_title, preview, runtime_event,
    };
    use crate::{
        app::{Core, Install, State},
        config::Config,
        link::serve::Broadcast,
        model::{RuntimeEvent, Status, Workspace},
        store::Store,
    };
    use serde_json::{Value, json};

    #[test]
    fn plain_reply_and_idle_events_do_not_notify_without_a_completion() -> Result<()> {
        assert_eq!(
            notification_status(&RuntimeEvent::Reply {
                input_id: Some("input".into()),
                item_id: Some("reply".into())
            }),
            None
        );
        let notification = RuntimeEvent::Notification {
            input_id: "input".into(),
            priority: Priority::Normal,
            item: Box::new(
                NotifyUser {
                    message: "PR ready".into(),
                    priority: Priority::Normal,
                    needs: Vec::new(),
                }
                .into_item("thread")?,
            ),
        };
        assert_eq!(notification_status(&notification), Some(Status::Idle));
        assert!(
            NotifyUser {
                message: " \n".into(),
                priority: Priority::Normal,
                needs: Vec::new(),
            }
            .into_item("thread")
            .is_err()
        );
        for status in ["running", "delegating", "idle", "killed"] {
            let event =
                serde_json::from_value(serde_json::json!({"kind":"status", "status":status}))?;
            assert_eq!(notification_status(&event), None);
        }
        for status in [Status::Waiting, Status::Failed, Status::Disconnected] {
            let event =
                serde_json::from_value(serde_json::json!({"kind":"status", "status":status}))?;
            assert_eq!(notification_status(&event), Some(status));
        }
        for kind in ["assistant", "reasoning"] {
            let event = serde_json::from_value(
                serde_json::json!({"kind":"item", "item":{"id":"progress", "threadId":"thread", "state":"complete", "kind":kind, "text":"Working on it", "at":"now"}}),
            )?;
            assert_eq!(notification_status(&event), None);
        }
        Ok(())
    }

    fn reply(store: &mut Store, thread: &str, input: &str, item: &str) -> Result<()> {
        store.event(&json!({"kind":"item","threadId":thread,"item":{
            "id":item,"threadId":thread,"kind":"assistant","state":"complete","text":"Work ready"
        }}))?;
        store.event(&json!({"kind":"reply","threadId":thread,"inputId":input,"itemId":item}))?;
        Ok(())
    }

    #[test]
    fn human_replies_are_marked_on_the_item_and_peer_or_stale_replies_are_not() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (id, input) = active_request(&mut store)?;
        let item = |store: &Store, item: &str| -> Result<crate::model::Item> {
            let body: String = store.conn.query_row(
                "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
                rusqlite::params![id, item],
                |row| row.get(0),
            )?;
            Ok(serde_json::from_str(&body)?)
        };
        reply(&mut store, &id, &input, "progress")?;
        assert!(!item(&store, "progress")?.reply);
        assert_eq!(
            item(&store, "progress")?.display,
            crate::model::ItemDisplay::Reply
        );
        store.event(&json!({"kind":"item","threadId":id,"item":{
            "id":"final","threadId":id,"kind":"assistant","state":"complete","text":"Done",
            "display":"background"
        }}))?;
        let before = store.transcript_page(&id, None)?;
        store.event(
            &json!({"kind":"reply","threadId":id,"inputId":"stale","itemId":"final","human":true}),
        )?;
        assert!(!item(&store, "final")?.reply);
        assert_eq!(
            item(&store, "final")?.display,
            crate::model::ItemDisplay::Background
        );
        store.event(
            &json!({"kind":"reply","threadId":id,"inputId":input,"itemId":"final","human":true}),
        )?;
        assert!(item(&store, "final")?.reply);
        assert!(item(&store, "final")?.text == "Done");
        assert_eq!(
            item(&store, "final")?.display,
            crate::model::ItemDisplay::Reply
        );
        let after = store.transcript_page(&id, None)?;
        for (before, after) in before["items"]
            .as_array()
            .unwrap()
            .iter()
            .zip(after["items"].as_array().unwrap())
        {
            assert_eq!(before["id"], after["id"]);
            assert_eq!(before["seq"], after["seq"]);
        }
        reply(&mut store, &id, &input, "continued")?;
        assert_eq!(
            item(&store, "final")?.display,
            crate::model::ItemDisplay::Reply
        );
        assert_eq!(
            item(&store, "progress")?.display,
            crate::model::ItemDisplay::Reply
        );
        Ok(())
    }

    #[test]
    fn completion_alerts_once_without_adding_a_message() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (id, input) = active_request(&mut store)?;
        reply(&mut store, &id, &input, "final")?;
        assert!(!store.thread(&id)?.unread);
        let idle = json!({"kind":"status","threadId":id,"status":"idle"});
        let alert = store
            .event(&idle)?
            .expect("unread human completion must alert");
        assert_eq!(alert.id, "final");
        assert!(store.thread(&id)?.unread);
        let event: String = store.conn.query_row(
            "SELECT body FROM events WHERE thread_id=?1 ORDER BY seq DESC LIMIT 1",
            [&id],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<Value>(&event)?["completionReplyId"],
            "final"
        );
        store.set_unread(&id, false)?;
        assert!(store.event(&idle)?.is_none());
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
        assert!(
            store.event(&idle)?.is_none(),
            "a later wake must not repeat completed requests"
        );
        assert!(!store.thread(&id)?.unread);
        let count: i64 = store.conn.query_row("SELECT count(*) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='assistant'", [&id], |row| row.get(0))?;
        assert_eq!(count, 1);
        Ok(())
    }

    #[test]
    fn completion_read_watermark_tracks_full_messages_not_stream_starts() -> Result<()> {
        for read_at in ["streaming", "complete", "reply", "viewing"] {
            let root = tempfile::tempdir()?;
            let mut store = Store::open(root.path())?;
            let (id, input) = active_request(&mut store)?;
            let mut item = json!({"kind":"item","threadId":id,"item":{
                "id":"final","threadId":id,"kind":"assistant","state":"running","text":"Work"
            }});
            store.event(&item)?;
            if read_at == "streaming" {
                assert!(store.set_unread(&id, false)?.is_none());
            }
            if read_at == "viewing" {
                store.viewing = Some(id.clone());
            }
            item["item"]["state"] = json!("complete");
            item["item"]["text"] = json!("Work ready");
            store.event(&item)?;
            if read_at == "complete" {
                assert!(store.set_unread(&id, false)?.is_none());
            }
            store.viewing = None;
            store.event(&item)?;
            store.event(&json!({"kind":"reply","threadId":id,"inputId":input,"itemId":"final"}))?;
            if read_at == "reply" {
                assert!(store.set_unread(&id, false)?.is_none());
            }
            let alert = store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
            assert_eq!(alert.is_some(), read_at == "streaming", "{read_at}");
            assert_eq!(
                store.thread(&id)?.unread,
                read_at == "streaming",
                "{read_at}"
            );
        }
        Ok(())
    }

    #[test]
    fn explicit_notifications_cover_earlier_replies_but_not_later_outcomes() -> Result<()> {
        for order in [
            "notify_first",
            "notify_during_stream",
            "notify_before_reply",
            "notify_last",
        ] {
            let root = tempfile::tempdir()?;
            let mut store = Store::open(root.path())?;
            let (id, input) = active_request(&mut store)?;
            if order == "notify_first" {
                store.event(&notification(&id, &input)?)?;
            }
            store.event(&json!({"kind":"item","threadId":id,"item":{
                "id":"final","threadId":id,"kind":"assistant","state":"running","text":"Work"
            }}))?;
            if order == "notify_during_stream" {
                store.event(&notification(&id, &input)?)?;
            }
            store.event(&json!({"kind":"item","threadId":id,"item":{
                "id":"final","threadId":id,"kind":"assistant","state":"complete","text":"Work ready"
            }}))?;
            if order == "notify_before_reply" {
                store.event(&notification(&id, &input)?)?;
            }
            reply(&mut store, &id, &input, "final")?;
            if order == "notify_last" {
                store.event(&notification(&id, &input)?)?;
            }
            let alert = store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
            assert_eq!(
                alert.is_some(),
                matches!(order, "notify_first" | "notify_during_stream"),
                "{order}"
            );
        }
        Ok(())
    }

    #[test]
    fn completion_requires_a_current_persisted_reply_and_normal_idle() -> Result<()> {
        for scenario in [
            "no_reply",
            "stale",
            "new_input",
            "paused",
            "sleep",
            "tools",
            "failed",
            "disconnected",
            "killed",
            "peer_only",
            "persistent",
        ] {
            let root = tempfile::tempdir()?;
            let mut store = Store::open(root.path())?;
            let (id, input) = active_request(&mut store)?;
            if scenario != "no_reply" {
                reply(
                    &mut store,
                    &id,
                    if scenario == "stale" {
                        "old-input"
                    } else {
                        &input
                    },
                    "final",
                )?;
            }
            match scenario {
                "new_input" => {
                    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":"answer","role":"user","content":[]}}))?;
                }
                "paused" => store.pause_queue(&id)?,
                "sleep" => {
                    store.sleep_thread(&id, "2099-01-01T00:00:00Z", "Reminder", true)?;
                }
                "tools" => {
                    store.event(
                        &json!({"kind":"tools","threadId":id,"running":["watch"],"waiting":true}),
                    )?;
                }
                "peer_only" => {
                    let mut thread = store.thread(&id)?;
                    thread.peer_only = true;
                    store.save_thread(&thread)?;
                }
                "persistent" => {
                    store.set_persistent(&id, Some(crate::model::Persistence::new(60)))?;
                }
                _ => {}
            }
            let status = if matches!(scenario, "failed" | "disconnected" | "killed") {
                scenario
            } else {
                "idle"
            };
            assert!(
                store
                    .event(&json!({"kind":"status","threadId":id,"status":status}))?
                    .is_none(),
                "{scenario}"
            );
            if scenario == "persistent" {
                let thread = store.thread(&id)?;
                assert!(!thread.unread);
                assert!(thread.armed_tick());
            }
        }
        Ok(())
    }

    #[test]
    fn completion_waits_for_children_and_follows_each_requests_caller() -> Result<()> {
        for human_child in [false, true] {
            let root = tempfile::tempdir()?;
            let mut store = Store::open(root.path())?;
            let (parent, parent_input) = active_request(&mut store)?;
            let (child, mut child_input) = active_request(&mut store)?;
            if !human_child {
                store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
                let (request, _) = store.enqueue_request(
                    &child,
                    "Do work".into(),
                    vec![],
                    vec![],
                    crate::delegation::Caller::Thread {
                        thread: parent.clone(),
                    },
                    None,
                )?;
                child_input = request.id;
                store.event(&json!({"kind":"modelItem","threadId":child,"item":{"type":"message","id":child_input,"role":"user","content":[]}}))?;
                store.event(
                    &json!({"kind":"status","threadId":child,"status":"running","turn":true}),
                )?;
            }
            let warp = store.create_warp("Work")?;
            store.assign_warp(&parent, Some(&warp.id))?;
            store.assign_warp(&child, Some(&warp.id))?;
            store.delegate(&child, &parent)?;
            reply(&mut store, &parent, &parent_input, "parent-final")?;
            let idle = json!({"kind":"status","threadId":parent,"status":"idle"});
            assert!(store.event(&idle)?.is_none());
            assert_eq!(store.thread(&parent)?.status, Status::Delegating);
            assert!(!store.thread(&parent)?.unread);
            reply(&mut store, &child, &child_input, "child-final")?;
            let child_alert =
                store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
            assert_eq!(child_alert.is_some(), human_child);
            assert_eq!(store.thread(&child)?.unread, human_child);
            assert!(
                store.event(&idle)?.is_none(),
                "unaccepted child still blocks completion"
            );
            store.take_peers(&parent, None)?;
            store.finish_delegation(&child, Some(&parent))?;
            assert_eq!(
                store.event(&idle)?.expect("parent completion").id,
                "parent-final"
            );
        }
        Ok(())
    }

    #[test]
    fn notification_titles_use_the_current_warp_name() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let id = Uuid::new_v4().to_string();
        let thread = store.create(
            &id,
            "Fix resizing",
            Workspace {
                cwd: root.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        assert_eq!(notification_title(&store, &id)?, Some(thread.title.clone()));
        let warp = store.create_warp("Desktop polish")?;
        store.assign_warp(&id, Some(&warp.id))?;
        assert_eq!(
            notification_title(&store, &id)?,
            Some(format!("{} · {}", warp.name, thread.title))
        );
        let renamed = store.update_warp(&warp.id, Some("Interface fixes"), None)?;
        assert_eq!(
            notification_title(&store, &id)?,
            Some(format!("{} · {}", renamed.name, thread.title))
        );
        store.assign_warp(&id, None)?;
        assert_eq!(notification_title(&store, &id)?, Some(thread.title));
        store.mark_deleted(&id)?;
        assert_eq!(notification_title(&store, &id)?, None);
        Ok(())
    }

    #[test]
    fn a_click_opens_the_named_item_or_the_newest_open_question() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (id, _) = active_request(&mut store)?;
        let target = |store: &Store, status, item| notification_target(store, &id, status, item);
        let opens = |item: Option<&str>| NotificationTarget {
            thread_id: id.clone(),
            item_id: item.map(str::to_owned),
        };
        assert_eq!(target(&store, Status::Waiting, None), opens(None));
        for (item, kind, state) in [
            ("asked", "question", "pending"),
            ("approve", "approval", "pending"),
            ("answered", "question", "resolved"),
        ] {
            store.event(&json!({"kind":"item","threadId":id,"item":{
                "id":item,"threadId":id,"kind":kind,"state":state,"text":"Ship it?"
            }}))?;
        }
        assert_eq!(
            target(&store, Status::Waiting, None),
            opens(Some("approve"))
        );
        assert_eq!(
            target(&store, Status::Waiting, Some("asked")),
            opens(Some("asked"))
        );
        assert_eq!(
            target(&store, Status::Idle, Some("reply")),
            opens(Some("reply"))
        );
        assert_eq!(target(&store, Status::Failed, None), opens(None));
        assert_eq!(
            serde_json::to_value(opens(Some("asked")))?,
            json!({"threadId":id,"itemId":"asked"})
        );
        Ok(())
    }

    fn active_request(store: &mut Store) -> Result<(String, String)> {
        let id = Uuid::new_v4().to_string();
        store.create(
            &id,
            "Notify test",
            Workspace {
                cwd: "/tmp".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let request = store.enqueue(&id, "Do work".into(), vec![], vec![])?;
        store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":request.id,"role":"user","content":[]}}))?;
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
        Ok((id, request.id))
    }

    fn notification(thread: &str, input: &str) -> Result<Value> {
        let item = NotifyUser {
            message: "PR ready; watching CI".into(),
            priority: Priority::Normal,
            needs: Vec::new(),
        }
        .into_item(thread)?;
        let mut event = serde_json::to_value(RuntimeEvent::Notification {
            item: Box::new(item),
            input_id: input.into(),
            priority: Priority::Normal,
        })?;
        event["threadId"] = json!(thread);
        Ok(event)
    }

    #[test]
    fn notification_persistence_is_atomic_and_does_not_complete_work() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (id, input) = active_request(&mut store)?;
        let event = notification(&id, &input)?;
        store.conn.execute_batch("CREATE TRIGGER reject_notification BEFORE INSERT ON items WHEN json_extract(NEW.body,'$.kind')='assistant' BEGIN SELECT RAISE(ABORT,'injected notification persistence failure'); END;")?;
        assert!(store.event(&event).is_err());
        assert!(!store.user_notified(&id)?);
        assert!(!store.thread(&id)?.unread);
        let count = |store: &Store| -> Result<i64> {
            Ok(store.conn.query_row(
                "SELECT count(*) FROM events WHERE json_extract(body,'$.kind')='notification'",
                [],
                |row| row.get(0),
            )?)
        };
        assert_eq!(count(&store)?, 0);
        store
            .conn
            .execute_batch("DROP TRIGGER reject_notification")?;
        store.event(&event)?;
        assert!(store.user_notified(&id)?);
        assert!(store.thread(&id)?.unread);
        assert_eq!(store.thread(&id)?.status, Status::Running);
        assert!(store.thread(&id)?.active_turn);
        assert_eq!(
            store
                .requests(&id, crate::delegation::RequestState::Active)?
                .len(),
            1
        );
        assert_eq!(count(&store)?, 1);
        drop(store);
        let store = Store::open(root.path())?;
        assert!(store.thread(&id)?.unread);
        assert_eq!(count(&store)?, 1);
        assert_eq!(
            store.latest_text(&id, &["assistant"])?.as_deref(),
            event["item"]["text"].as_str()
        );
        Ok(())
    }

    #[test]
    fn notifications_are_scoped_to_accepted_inputs_including_question_answers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (id, input) = active_request(&mut store)?;
        store.event(&notification(&id, &input)?)?;
        assert!(store.user_notified(&id)?);
        let answer = Uuid::new_v4().to_string();
        store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":answer,"role":"user","content":[]}}))?;
        assert_eq!(
            store.thread(&id)?.request_id.as_deref(),
            Some(input.as_str())
        );
        assert!(!store.user_notified(&id)?);
        assert!(store.event(&notification(&id, &input)?).is_err());
        store.event(&notification(&id, &answer)?)?;
        assert!(store.user_notified(&id)?);
        let next = store.enqueue(&id, "New request".into(), vec![], vec![])?;
        let mut thread = store.thread(&id)?;
        thread.request_id = Some(next.id.clone());
        store.save_thread(&thread)?;
        assert!(!store.user_notified(&id)?);
        assert!(store.event(&notification(&id, &answer)?).is_err());
        assert!(store.event(&notification(&id, &next.id)?).is_err());
        store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":next.id,"role":"user","content":[]}}))?;
        assert!(store.event(&notification(&id, &answer)?).is_err());
        store.event(&notification(&id, &next.id)?)?;
        assert!(store.user_notified(&id)?);
        Ok(())
    }

    #[test]
    fn priority_decides_whether_an_alert_shows() {
        for enabled in [false, true] {
            assert!(!alert(Priority::Fyi, enabled, false));
            assert!(alert(Priority::Urgent, enabled, false));
            assert_eq!(alert(Priority::Normal, enabled, false), enabled);
            for priority in [Priority::Fyi, Priority::Normal, Priority::Urgent] {
                assert!(
                    !alert(priority, enabled, true),
                    "the thread on screen never alerts: {priority:?}"
                );
            }
        }
        let parsed: NotifyUser = serde_json::from_value(json!({"message":"Done"})).unwrap();
        assert_eq!(parsed.priority, Priority::Normal);
        let parsed: NotifyUser =
            serde_json::from_value(json!({"message":"Down","priority":"urgent"})).unwrap();
        assert_eq!(parsed.priority, Priority::Urgent);
    }

    /// A daemon whose window is attached through another, as a linked
    /// host's is, alerts for nothing in the thread that focused window
    /// shows: not a question, not a notification, not even an urgent one.
    /// Any other thread, or the same one once the window loses focus,
    /// alerts as before.
    #[tokio::test]
    async fn the_thread_on_screen_never_alerts() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (shown, other) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        for id in [&shown, &other] {
            store.create(
                id,
                "On screen",
                Workspace {
                    cwd: root.path().to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
        }
        let state = State::new(
            Install {
                root: root.path().to_path_buf(),
                resource_dir: root.path().to_path_buf(),
                system_config_dir: root.path().to_path_buf(),
                version: "test".into(),
            },
            store,
            Config::default(),
            None,
        )?;
        let window = Arc::new(Broadcast::default());
        let core = Core::new(Arc::new(state), window.clone(), window.clone());
        let mut frames = window.subscribe();
        let mut alerted = || {
            std::iter::from_fn(|| frames.try_recv().ok())
                .filter_map(|line| {
                    let frame: Value = serde_json::from_str(&line).ok()?;
                    (frame["platform"] == "notification")
                        .then(|| frame["target"]["threadId"].as_str().map(str::to_owned))
                        .flatten()
                })
                .collect::<Vec<_>>()
        };
        let urgent = |id: &str| -> Result<RuntimeEvent> {
            Ok(RuntimeEvent::Notification {
                item: Box::new(
                    NotifyUser {
                        message: "Production is down".into(),
                        priority: Priority::Urgent,
                        needs: Vec::new(),
                    }
                    .into_item(id)?,
                ),
                input_id: String::new(),
                priority: Priority::Urgent,
            })
        };
        let waiting = RuntimeEvent::Status {
            status: Status::Waiting,
            turn: false,
            failed_on: None,
        };
        // The focus line the hub sends names the thread its window shows.
        window.set_shown(true, Some(Some(shown.clone())));
        input_needed(&core, &shown, None);
        runtime_event(&core, &shown, &waiting, None);
        runtime_event(&core, &shown, &urgent(&shown)?, None);
        assert_eq!(alerted(), Vec::<String>::new());
        input_needed(&core, &other, None);
        runtime_event(&core, &other, &urgent(&other)?, None);
        assert_eq!(alerted(), [other.clone(), other]);
        window.set_shown(false, Some(Some(shown.clone())));
        input_needed(&core, &shown, None);
        assert_eq!(alerted(), [shown]);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn outside_turn_approval_notifies_when_unfocused_and_respects_focus_and_setting()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (shown, other) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        for id in [&shown, &other] {
            store.create(
                id,
                "Approval host",
                Workspace {
                    cwd: root.path().to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
        }
        let mut config = Config::default();
        config.notifications.on_waiting = true;
        let state = State::new(
            Install {
                root: root.path().to_path_buf(),
                resource_dir: root.path().to_path_buf(),
                system_config_dir: root.path().to_path_buf(),
                version: "test".into(),
            },
            store,
            config,
            None,
        )?;
        let window = Arc::new(Broadcast::default());
        let core = Core::new(Arc::new(state), window.clone(), window.clone());
        let mut frames = window.subscribe();
        let mut notifications = || {
            std::iter::from_fn(|| frames.try_recv().ok())
                .filter_map(|line| {
                    let frame: Value = serde_json::from_str(&line).ok()?;
                    (frame["platform"] == "notification").then_some((
                        frame["body"].as_str().unwrap_or_default().to_owned(),
                        frame["target"]["threadId"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        frame["target"]["itemId"].as_str().map(str::to_owned),
                    ))
                })
                .collect::<Vec<_>>()
        };

        // Helper: spawn an outside-turn approval, wait until persisted, then approve.
        async fn ask_and_approve(core: &Core, thread_id: &str, name: &str) -> Result<String> {
            let req = format!("{thread_id}:{name}");
            let c = core.clone();
            let tid = thread_id.to_owned();
            let n = name.to_owned();
            let waiter = tokio::spawn(crate::agent::with_external_workflow(async move {
                c.state
                    .agent
                    .approval(&c, &tid, &n, "Approve external op".into(), None)
                    .await
            }));
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            while core
                .state
                .store
                .lock()
                .pending_approval(thread_id)?
                .as_ref()
                .map(|item| item.id.as_str())
                != Some(req.as_str())
            {
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert_eq!(
                core.state.store.lock().thread(thread_id)?.status,
                Status::Idle
            );
            core.state.agent.approve_in(thread_id, &req, true)?;
            assert!(waiter.await?);
            Ok(req)
        }

        // 1. Focused window showing `shown`: no alert for `shown`, alert for `other`.
        window.set_shown(true, Some(Some(shown.clone())));
        ask_and_approve(&core, &shown, "focused-shown").await?;
        assert!(
            notifications().is_empty(),
            "focused thread on screen must not emit an outside-turn approval notification"
        );
        let other_req = ask_and_approve(&core, &other, "focused-other").await?;
        assert_eq!(
            notifications(),
            vec![(
                "Needs your input".to_owned(),
                other.clone(),
                Some(other_req),
            )]
        );

        // 2. Unfocused window: outside-turn approval on `shown` alerts with exact item target
        //    while retaining `Status::Idle`.
        window.set_shown(false, Some(Some(shown.clone())));
        let unfocused_req = ask_and_approve(&core, &shown, "unfocused-shown").await?;
        assert_eq!(
            notifications(),
            vec![(
                "Needs your input".to_owned(),
                shown.clone(),
                Some(unfocused_req),
            )]
        );

        // 3. Respects `notifications.on_waiting = false`.
        core.state.config.lock().notifications.on_waiting = false;
        ask_and_approve(&core, &shown, "waiting-disabled").await?;
        assert!(
            notifications().is_empty(),
            "outside-turn approval must respect notifications.on_waiting = false"
        );

        core.state.agent.shutdown();
        Ok(())
    }

    #[tokio::test]
    async fn deleted_threads_emit_no_notifications_or_reminders() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (deleted_id, live_id) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        for (id, title) in [(&deleted_id, "Deleted"), (&live_id, "Live")] {
            store.create(
                id,
                title,
                Workspace {
                    cwd: root.path().to_string_lossy().into_owned(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
        }
        store.mark_deleted(&deleted_id)?;
        let mut config = Config::default();
        config.notifications.on_idle = true;
        config.notifications.on_waiting = true;
        let state = State::new(
            Install {
                root: root.path().to_path_buf(),
                resource_dir: root.path().to_path_buf(),
                system_config_dir: root.path().to_path_buf(),
                version: "test".into(),
            },
            store,
            config,
            None,
        )?;
        let window = Arc::new(Broadcast::default());
        let core = Core::new(Arc::new(state), window.clone(), window.clone());
        let mut frames = window.subscribe();
        let mut alerted = || {
            std::iter::from_fn(|| frames.try_recv().ok())
                .filter_map(|line| {
                    let frame: Value = serde_json::from_str(&line).ok()?;
                    (frame["platform"] == "notification")
                        .then(|| frame["target"]["threadId"].as_str().map(str::to_owned))
                        .flatten()
                })
                .collect::<Vec<_>>()
        };
        let urgent = |id: &str| -> Result<RuntimeEvent> {
            Ok(RuntimeEvent::Notification {
                item: Box::new(
                    NotifyUser {
                        message: "Secret notification".into(),
                        priority: Priority::Urgent,
                        needs: Vec::new(),
                    }
                    .into_item(id)?,
                ),
                input_id: String::new(),
                priority: Priority::Urgent,
            })
        };
        let waiting = RuntimeEvent::Status {
            status: Status::Waiting,
            turn: false,
            failed_on: None,
        };
        input_needed(&core, &deleted_id, None);
        runtime_event(&core, &deleted_id, &waiting, None);
        runtime_event(&core, &deleted_id, &urgent(&deleted_id)?, None);
        super::reminder(&core, &deleted_id, "Secret reminder");
        assert_eq!(
            alerted(),
            Vec::<String>::new(),
            "deleted thread must emit zero desktop/broadcast notifications or reminders"
        );
        super::reminder(&core, &live_id, "Live reminder");
        assert_eq!(alerted(), vec![live_id]);
        Ok(())
    }

    #[tokio::test]
    async fn none_is_silent_and_unknown_sounds_are_rejected() {
        preview("").await.unwrap();
        for sound in ["../Glass", "/tmp/Glass", "not-a-system-alert-sound"] {
            assert!(preview(sound).await.is_err());
        }
    }
}
