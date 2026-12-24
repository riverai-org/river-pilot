use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;

use crate::{
    app::Core,
    model::{Attachment, Placement, RuntimeEvent, Skill, Status},
    store::{Store, rows},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    #[default]
    Queue,
    QueueAfterTurn,
    Steer,
    Now,
}

/// That an action on thread `thread` has passed every check that could
/// still reject it, so it may lift a stopped queue's pause
/// (`Agent::release_queue`). Only this module makes one, and only after the
/// action's checks; the release takes it by value. So the compiler keeps a
/// release from running before a check that could still reject the action,
/// which would leave Stop All's pause lifted by an action that then failed.
#[must_use]
pub(crate) struct Checked {
    thread: String,
}

impl Checked {
    fn after_checks(thread: &str) -> Self {
        Self {
            thread: thread.to_owned(),
        }
    }

    pub(crate) fn thread(&self) -> &str {
        &self.thread
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum QueueState {
    Queued,
    Editing,
    Sending,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedMessage {
    pub id: String,
    pub thread_id: String,
    pub prompt: String,
    pub skills: Vec<Skill>,
    pub attachments: Vec<Attachment>,
    pub state: QueueState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_to: Option<String>,
    /// What the message is. `prompt` keeps its body for earlier builds; a
    /// row written before this field has only `prompt` and the flags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<crate::message::Message>,
    /// The thread that sent this message, when it came from another thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_at: Option<String>,
    /// Written by River Pilot's scheduler (a tick or reminder), not the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scheduled: bool,
    /// The user steered it: the thread's session takes it as soon as it can,
    /// and every accepted delivery carries it along (`Store::claim_steer`).
    /// A user message without it waits for the thread to go idle.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub steer: bool,
    /// Delivered into a turn under way, which it joins quietly
    /// (`action::mark_joining`): the store settles it as the session takes
    /// it, by this decision rather than the thread's state by then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub joins: bool,
}

/// Which waiting message a delivery hands to the session first.
enum Pick {
    /// The oldest message, once the thread is idle and its queue unpaused.
    Next,
    Request(String),
    /// A request River Pilot scheduled itself (`RequestOrigin::Scheduled`): as
    /// `Request`, unless a pause, a Stop or a memory hold holds the thread
    /// when the delivery claims it.
    Automatic(String),
    /// The oldest message the user sent (`Store::claim_steer`).
    Steer,
}

impl QueuedMessage {
    /// Replaces the message with what the user wrote, in the message and in
    /// `prompt`. An edited notice becomes the user's text, or a request from
    /// its caller thread.
    pub(crate) fn set_text(&mut self, text: String) {
        self.message = Some(match &self.from {
            Some(from) => crate::message::Message::Request {
                from: from.clone(),
                text: text.clone(),
            },
            None => crate::message::Message::Text {
                text: text.clone(),
                page: None,
            },
        });
        self.prompt = text;
    }
}

pub enum RequestOrigin {
    Send {
        request: Option<String>,
        from: Option<String>,
    },
    PageReply {
        request: Option<String>,
        page: crate::message::PageReply,
    },
    Resume {
        request: String,
    },
    /// Written by River Pilot's scheduler, as a tick is: a user-origin request
    /// the transcript folds. With a `request` id, repeats of the same
    /// ask (a retry whose answer was lost, two writers asking at once)
    /// are one request, found under the store's lock.
    Scheduled {
        notice: crate::message::Notice,
        request: Option<String>,
    },
    /// A request submitted by an extension module with an explicit caller.
    External {
        caller: crate::delegation::Caller,
    },
}

/// Queues a request on thread `id` and starts its delivery as `delivery`
/// asks. `epochs` are the thread's Stop and Kill counts (`Agent::epochs`)
/// as the caller decided to submit: for a user's action, read when the user
/// acted, before the action changed anything, so a Stop at any point after
/// it applies to this delivery. There is no default: every caller reads
/// them itself, at its own moment of decision.
#[allow(clippy::too_many_arguments)]
pub fn submit(
    core: &Core,
    id: &str,
    prompt: String,
    skills: Vec<Skill>,
    attachments: Vec<Attachment>,
    delivery: Delivery,
    origin: RequestOrigin,
    epochs: crate::agent::Epochs,
) -> Result<(String, tokio::task::JoinHandle<Result<()>>)> {
    submit_as(
        core,
        id,
        prompt,
        skills,
        attachments,
        delivery,
        origin,
        false,
        epochs,
    )
}

/// Fields written atomically into the initial `queued_messages`, `requests`,
/// `threads`, and `artifacts` rows inside `Store::enqueue_request_with` so
/// concurrent SQLite readers and crash recovery never observe a half-populated
/// logical record (for example, a user `Delivery::Steer` send committed with
/// `steer: false`, a reminder/nudge with `scheduled: false`, or a plan build
/// queued before `builtRevision` is recorded).
#[derive(Default)]
pub(crate) struct EnqueueFields {
    pub(crate) scheduled: bool,
    pub(crate) steer: bool,
    pub(crate) typed: bool,
    pub(crate) joined: bool,
    pub(crate) resume: bool,
    pub(crate) typed_to: bool,
    pub(crate) clear_reminder: bool,
    pub(crate) clear_quota_backoff: bool,
    pub(crate) nudge: Option<crate::model::Nudge>,
    pub(crate) build_plan: Option<(String, u64)>,
    pub(crate) interrupted_at: Option<String>,
    pub(crate) message: Option<crate::message::Message>,
}

/// As `submit`, from an action someone took: `by_user` when the user took
/// it themself (`Actor::for_user`), whose delivery carries along a steer
/// they are editing again (`claim_steer`). Any other request, `submit`'s,
/// is automatic and leaves it (`claim_unedited_steer`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn submit_as(
    core: &Core,
    id: &str,
    prompt: String,
    mut skills: Vec<Skill>,
    attachments: Vec<Attachment>,
    mut delivery: Delivery,
    origin: RequestOrigin,
    by_user: bool,
    epochs: crate::agent::Epochs,
) -> Result<(String, tokio::task::JoinHandle<Result<()>>)> {
    let state = &core.state;
    if delivery == Delivery::QueueAfterTurn {
        delivery = Delivery::Queue;
    }
    let from_user = matches!(
        origin,
        RequestOrigin::Send { from: None, .. } | RequestOrigin::PageReply { .. }
    );
    // River Pilot's own ask (a scheduled request with an id) is not the user's
    // hand on the thread: it never lifts a pause or a Stop; it waits.
    let automatic = matches!(
        origin,
        RequestOrigin::Scheduled {
            request: Some(_),
            ..
        }
    );
    // A restart notice (`Notice::Restart`) is also scheduled by River Pilot,
    // never the user's hand: it must respect holds (`queue_paused`,
    // `stopped_by_user`, `stopped_by_all`, `memory_hold`) and never clear them.
    let is_restart_notice = matches!(
        &origin,
        RequestOrigin::Scheduled {
            notice: crate::message::Notice::Restart { .. },
            ..
        }
    );
    let respects_hold = automatic || is_restart_notice;
    #[cfg(test)]
    BEFORE_RESERVING.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    if skills.is_empty()
        && matches!(&origin, RequestOrigin::Send { from: Some(_), .. })
        && !slash_mentions(&prompt).is_empty()
    {
        skills = mentioned_skills(&prompt, &peer_skills(core, id)?);
    }
    let mut reserved = None;
    // Before the store lock, which never holds the handles lock: a delivery
    // this submit reserves starts a turn, so a drain holds it; one held
    // waits for the drain's end as reserved, its message unclaimed.
    let mut admission = state.agent.admit_unless_draining(id);
    let mut deferred = false;
    let team_cfg = state.config.lock().team_sharing;
    let (message, dismissed_alerts, pick, held) = {
        let mut store = state.store.lock();
        store.writable(id)?;
        let status = store.thread(id)?.status;
        // Decided on the delivery the user chose: Send after turn asks for a
        // turn of its own even where a delegating thread takes it at once.
        let joins = from_user && delivery == Delivery::Steer && status.busy();
        if status == Status::Delegating && from_user {
            delivery = Delivery::Steer;
        }
        let steer = from_user && delivery == Delivery::Steer;
        let (message, mut dismissed_alerts) = match origin {
            RequestOrigin::Resume { request } => {
                let hosted_owner = crate::team_sharing::hosted_owner_check(core);
                if !crate::team_sharing::authorize_external_team_thread_resume_for_owner(
                    &state.root,
                    &team_cfg,
                    &mut store,
                    id,
                    hosted_owner.as_ref().map(Option::as_deref),
                )? {
                    bail!("External team request is no longer authorized to resume");
                }
                let (message, alerts) = store.enqueue_resume(id, request)?;
                // The recovery already recorded for this interruption and
                // on its way — being sent, or delivered — is acknowledged
                // as it is; one still waiting in the queue is driven below
                // like a new one, so a restart that left it queued does not
                // leave it there.
                let underway = message.state == QueueState::Sending
                    || store.queued_message(id, &message.id).is_err();
                if underway {
                    return Ok((message.id, core.runtime().spawn(async { Ok(()) })));
                }
                (message, alerts)
            }
            RequestOrigin::Scheduled { notice, request } => {
                // River Pilot's own ask or restart notice never reopens a thread
                // the user retired: checked under the lock the enqueue takes, so
                // a retirement a moment before does not race it.
                if (request.is_some() || is_restart_notice)
                    && store.thread(id)?.placement == Placement::Retired
                {
                    return Ok((String::new(), core.runtime().spawn(async { Ok(()) })));
                }
                if is_restart_notice && store.current_request_is_canceled_external_team(id)? {
                    return Ok((String::new(), core.runtime().spawn(async { Ok(()) })));
                }
                // One ask per request id, for good: queued, delivered, or
                // once queued and since removed or edited by the user.
                let repeat = match request.as_deref() {
                    Some(request) => store.request_known(id, request)?,
                    None => false,
                };
                if repeat {
                    return Ok((
                        request.unwrap_or_default(),
                        core.runtime().spawn(async { Ok(()) }),
                    ));
                }
                let scheduled_caller = store
                    .carried_external_team_caller(id)?
                    .unwrap_or(crate::delegation::Caller::User);
                store.enqueue_request_with(
                    id,
                    prompt,
                    skills,
                    attachments,
                    scheduled_caller,
                    request,
                    EnqueueFields {
                        scheduled: true,
                        message: Some(crate::message::Message::Notice { notice }),
                        ..Default::default()
                    },
                )?
            }
            RequestOrigin::PageReply { request, page } => {
                page.validate()?;
                let repeat = request
                    .as_deref()
                    .map(|request| store.queued_or_delivered(id, request))
                    .transpose()?
                    .flatten()
                    .is_some();
                let display = page.display_text();
                let (message, alerts) = store.enqueue_request_with(
                    id,
                    display.clone(),
                    skills,
                    attachments,
                    crate::delegation::Caller::User,
                    request,
                    EnqueueFields {
                        steer,
                        typed: true,
                        joined: joins,
                        typed_to: true,
                        message: Some(crate::message::Message::Text {
                            text: display,
                            page: Some(page),
                        }),
                        ..Default::default()
                    },
                )?;
                if repeat {
                    return Ok((message.id, core.runtime().spawn(async { Ok(()) })));
                }
                (message, alerts)
            }
            RequestOrigin::Send { request, from } => {
                let repeat = request
                    .as_deref()
                    .map(|request| store.queued_or_delivered(id, request))
                    .transpose()?
                    .flatten()
                    .is_some();
                let caller = match from {
                    Some(thread) => crate::delegation::Caller::Thread { thread },
                    None => crate::delegation::Caller::User,
                };
                let (message, alerts) = store.enqueue_request_with(
                    id,
                    prompt,
                    skills,
                    attachments,
                    caller,
                    request,
                    EnqueueFields {
                        steer,
                        typed: from_user,
                        joined: joins,
                        typed_to: from_user,
                        ..Default::default()
                    },
                )?;
                if repeat {
                    // The host already has this message: acknowledge it
                    // without touching delivery or the queue again.
                    return Ok((message.id, core.runtime().spawn(async { Ok(()) })));
                }
                (message, alerts)
            }
            RequestOrigin::External { caller } => {
                store.enqueue_request(id, prompt, skills, attachments, caller, None)?
            }
        };
        for item in &mut dismissed_alerts {
            store.set_item_seq(item)?;
        }
        if status == Status::Delegating && message.from.is_none() {
            delivery = Delivery::Steer;
        }
        let pick = match delivery {
            Delivery::Queue | Delivery::QueueAfterTurn => Pick::Next,
            Delivery::Steer if from_user => Pick::Steer,
            Delivery::Steer | Delivery::Now if respects_hold => Pick::Automatic(message.id.clone()),
            Delivery::Steer | Delivery::Now => Pick::Request(message.id.clone()),
        };
        let held = store.held(id)?;
        if (!respects_hold || !held)
            && (!status.busy() || (status == Status::Delegating && delivery != Delivery::Queue))
        {
            let guard = state.agent.try_lock_delivery(id);
            // A Stop since `epochs` was read applies to this message: it
            // stays queued, and the queue stays paused, instead of starting a
            // delivery that marks the thread Running after Stop left it idle.
            // Queued: nothing can reject this submission now.
            if state
                .agent
                .release_queue(&mut store, Checked::after_checks(id), epochs)?
            {
                match admission.take() {
                    Some(taken) => {
                        if let Some(guard) = guard
                            && let Some(next) = store.claim(id, &pick)?
                        {
                            reserved = Some((next, guard, taken, state.agent.admissions(id)));
                        }
                    }
                    None => deferred = true,
                }
            }
        }
        (message, dismissed_alerts, pick, held)
    };
    for item in dismissed_alerts {
        core.emit(
            "river-pilot-event",
            json!({"kind":"item","threadId":id,"item":item}),
        )?;
    }
    if reserved.is_some() {
        #[cfg(test)]
        BEFORE_RUNNING.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        // Running only while no Stop (or Stop All) has come since the
        // reservation: one in between leaves the thread as it left it, and
        // the gate then refuses this delivery, so no Running is left behind
        // with no turn to end it.
        crate::agent::emit_unless_stopped(
            core,
            id,
            epochs.stops,
            RuntimeEvent::Status {
                status: Status::Running,
                turn: true,
                failed_on: None,
            },
        );
    }
    emit(core, id)?;
    #[cfg(test)]
    AFTER_RESERVING.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    if respects_hold && held {
        return Ok((message.id, core.runtime().spawn(async { Ok(()) })));
    }
    let delivered = deliver(
        core, id, pick, delivery, reserved, deferred, by_user, epochs,
    );
    Ok((message.id, delivered))
}

fn persistent_thread_eligible_locked(
    store: &Store,
    agent: &crate::agent::Agent,
    id: &str,
    host: &str,
    epochs: crate::agent::Epochs,
) -> Result<Option<crate::model::Thread>> {
    let Some(current) = store.find_thread(id)? else {
        return Ok(None);
    };
    if !store.owns(&current)
        || current.deleted
        || current.moved_to.is_some()
        || current.host != host
        || current.placement == Placement::Retired
        || store.held(id)?
        || agent.stop_epoch(id) != epochs.stops
        || agent.kill_epoch(id) != epochs.kills
    {
        return Ok(None);
    }
    Ok(Some(current))
}

/// Checks under the store lock whether persistent thread `id` is still unheld
/// and unstopped (used when `resume_persistent` runs without a restart notice).
pub(crate) fn persistent_thread_eligible(
    core: &Core,
    id: &str,
    host: &str,
    epochs: crate::agent::Epochs,
) -> Result<bool> {
    let store = core.state.store.lock();
    Ok(persistent_thread_eligible_locked(&store, &core.state.agent, id, host, epochs)?.is_some())
}

/// Submits or rewrites a persistent thread's restart notice in a single store
/// critical section: re-reads the live thread, holds, and carried external
/// caller under the store lock; skips held, stopped, retired, or moved threads
/// without clearing holds or building an unfiltered owner notice; skips the
/// notice itself if the thread's current request is a canceled external-team
/// request (avoiding unfiltered owner fallback without permanently blocking
/// later owner `advance`/`wake_peer` once the user releases the hold); and
/// otherwise rewrites an unread restart notice or enqueues and reserves the
/// new one.
///
/// Returns `Ok(true)` when the thread remained eligible (so `resume_persistent`
/// may proceed with `advance` and `wake_peer`), or `Ok(false)` when skipped.
pub(crate) fn submit_restart_notice(
    core: &Core,
    id: &str,
    host: &str,
    restart_at: &str,
    should_send: impl FnOnce(&crate::model::Thread) -> bool,
    build_text: impl FnOnce(&Store, bool) -> Result<String>,
    epochs: crate::agent::Epochs,
) -> Result<bool> {
    let state = &core.state;
    let mut admission = state.agent.admit_unless_draining(id);
    let mut reserved = None;
    let mut deferred = false;
    let dismissed_alerts = {
        let mut store = state.store.lock();
        let Some(current) =
            persistent_thread_eligible_locked(&store, &state.agent, id, host, epochs)?
        else {
            return Ok(false);
        };
        if store.current_request_is_canceled_external_team(id)? {
            return Ok(true);
        }
        let unread = store.queued(Some(id))?.into_iter().find(|message| {
            message.state == QueueState::Queued
                && matches!(
                    message.message,
                    Some(crate::message::Message::Notice {
                        notice: crate::message::Notice::Restart { .. }
                    })
                )
        });
        if let Some(mut message) = unread {
            let is_external = store.carried_external_team_caller(id)?.is_some()
                || store
                    .external_team_caller_for_request(id, &message.id)?
                    .is_some();
            let text = build_text(&store, is_external)?;
            message.prompt = text.clone();
            message.message = Some(crate::message::Message::Notice {
                notice: crate::message::Notice::Restart { text },
            });
            store.atomically("rewrite_restart_notice", |store| {
                store.save_queued(&message)?;
                let mut woken = store.thread(id)?;
                if woken.armed_tick() {
                    woken.sleep = None;
                }
                woken.restart_notice_at = Some(restart_at.to_owned());
                store.save_thread(&woken)?;
                Ok(())
            })?;
            return Ok(true);
        }
        if !should_send(&current) {
            return Ok(true);
        }
        store.writable(id)?;
        let carried_external = store.carried_external_team_caller(id)?;
        let text = build_text(&store, carried_external.is_some())?;
        let (_, mut dismissed_alerts) = store.enqueue_request_with(
            id,
            text.clone(),
            Vec::new(),
            Vec::new(),
            carried_external.unwrap_or(crate::delegation::Caller::User),
            None,
            EnqueueFields {
                scheduled: true,
                message: Some(crate::message::Message::Notice {
                    notice: crate::message::Notice::Restart { text },
                }),
                ..Default::default()
            },
        )?;
        for item in &mut dismissed_alerts {
            store.set_item_seq(item)?;
        }
        let mut noticed = store.thread(id)?;
        noticed.restart_notice_at = Some(restart_at.to_owned());
        store.save_thread(&noticed)?;
        if !current.status.busy() {
            let guard = state.agent.try_lock_delivery(id);
            match admission.take() {
                Some(taken) => {
                    if let Some(guard) = guard
                        && let Some(next) = store.claim(id, &Pick::Next)?
                    {
                        reserved = Some((next, guard, taken, state.agent.admissions(id)));
                    }
                }
                None => deferred = true,
            }
        }
        dismissed_alerts
    };
    for item in dismissed_alerts {
        core.emit(
            "river-pilot-event",
            json!({"kind":"item","threadId":id,"item":item}),
        )?;
    }
    if reserved.is_some() {
        crate::agent::emit_unless_stopped(
            core,
            id,
            epochs.stops,
            RuntimeEvent::Status {
                status: Status::Running,
                turn: true,
                failed_on: None,
            },
        );
    }
    emit(core, id)?;
    drop(deliver(
        core,
        id,
        Pick::Next,
        Delivery::Queue,
        reserved,
        deferred,
        false,
        epochs,
    ));
    Ok(true)
}

/// The `/name` mentions in a peer request, resolved the way the composer
/// resolves them: against the recipient's skill list, unknown names ignored.
pub(crate) fn mentioned_skills(prompt: &str, listed: &[Skill]) -> Vec<Skill> {
    let mentions = slash_mentions(prompt);
    listed
        .iter()
        .filter(|skill| {
            mentions
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&skill.name))
        })
        .cloned()
        .collect()
}

/// Names written as `/name` between whitespace, as the composer reads them.
pub(crate) fn slash_mentions(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter_map(|token| token.strip_prefix('/'))
        .filter(|name| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        .map(str::to_owned)
        .collect()
}

/// The skills the recipient's next session would list, read on this
/// machine. A thread an earlier build ran over ssh has its skills on that
/// host; none are resolved here, so no local path is queued for it.
fn peer_skills(core: &Core, id: &str) -> Result<Vec<Skill>> {
    let state = &core.state;
    let thread = state.store.lock().thread(id)?;
    if thread.remote.is_some() {
        return Ok(Vec::new());
    }
    let optional = crate::tools::optional_skills(&state.config.lock());
    let executor = river_pilot_harness::ops::LocalExecutor::new(
        state.root.join("captures").join(id),
        crate::user_context::skill_roots(),
        Vec::new(),
    );
    let discovery = executor.discover_sync(std::path::Path::new(&thread.cwd))?;
    Ok(
        river_pilot_harness::skills::with_optional(discovery.skills, &optional)?
            .into_iter()
            .map(|skill| Skill {
                name: skill.name,
                path: skill.path,
                description: skill.description,
            })
            .collect(),
    )
}

/// Records an answer and wakes the thread to read it. The answer is never a
/// queued request: it reaches the model at the thread's next call, mid-turn
/// like a peer event, or in a turn this wake starts.
///
/// `epochs` are the thread's counts as the answer was given: a Stop since
/// leaves a queue it paused paused, so the wake waits for the user.
pub fn answer_question(
    core: &Core,
    id: &str,
    request: &str,
    answers: std::collections::BTreeMap<String, crate::questions::Answer>,
    from: Option<&str>,
    epochs: crate::agent::Epochs,
) -> Result<()> {
    answer_noted(core, id, request, answers, None, from, epochs)
}

/// `answer_question`, with the user's `note` for the whole form when the
/// question was asked as one (`Store::answer_noted`).
pub fn answer_noted(
    core: &Core,
    id: &str,
    request: &str,
    answers: std::collections::BTreeMap<String, crate::questions::Answer>,
    note: Option<String>,
    from: Option<&str>,
    epochs: crate::agent::Epochs,
) -> Result<()> {
    let state = &core.state;
    let answers = answer_attachments(core, answers, from)?;
    let item = {
        let mut store = state.store.lock();
        let thread = store.thread(id)?;
        store.require_lease(&thread)?;
        let retired = thread.placement == Placement::Retired;
        ensure!(
            !retired || from.is_none(),
            "Restore this thread before answering its question"
        );
        let (item, recorded) = store.answer_noted(id, request, answers, note, from)?;
        if recorded.is_some() {
            if retired {
                store.reopen_retired(id)?;
            }
            // Recorded: nothing can reject this answer now.
            if thread.queue_paused {
                state
                    .agent
                    .release_queue(&mut store, Checked::after_checks(id), epochs)?;
            }
        }
        let mut item = serde_json::to_value(item)?;
        store.set_item_seq(&mut item)?;
        store.touch_thread(id)?;
        item
    };
    core.emit(
        "river-pilot-event",
        json!({"kind":"item","threadId":id,"item":item}),
    )?;
    crate::needs_human::emit(core)?;
    crate::workflow::retry_failed_setup(core, id)?;
    if let Err(error) = state.agent.wake_peer(core, id)
        && !state.agent.shutting_down()
    {
        crate::errors::internal(
            core,
            Some(id),
            "Waking the thread to read an answer failed; the answer is saved and arrives with its next turn",
            &error,
        );
    }
    emit(core, id)
}

/// `answers` with each picture at the path this daemon saved it at, checked
/// before the store is locked: only the user's own answer may carry any,
/// each a picture saved in this daemon's attachments. An agent names no
/// file for another thread's model to be sent. The path is recorded as
/// `SaveAttachment` gives it, under the data directory as the daemon spells
/// it, which is how a thread moved to another host finds its files.
fn answer_attachments(
    core: &Core,
    mut answers: std::collections::BTreeMap<String, crate::questions::Answer>,
    from: Option<&str>,
) -> Result<std::collections::BTreeMap<String, crate::questions::Answer>> {
    if answers.values().all(|answer| answer.attachments.is_empty()) {
        return Ok(answers);
    }
    ensure!(
        from.is_none(),
        "Only the user's own answer can carry attachments"
    );
    let saved = core.state.root.join("attachments");
    let directory = fs_err::canonicalize(&saved).context("This host has no saved attachments")?;
    for attachment in answers
        .values_mut()
        .flat_map(|answer| &mut answer.attachments)
    {
        ensure!(
            attachment.media_type.starts_with("image/"),
            "An answer's attachments must be images: {} is {}",
            attachment.name,
            attachment.media_type
        );
        let path = fs_err::canonicalize(crate::snapshot::current_attachment_path(&attachment.path))
            .with_context(|| format!("Attachment {} is no longer available", attachment.name))?;
        let name = path
            .file_name()
            .filter(|_| path.parent() == Some(directory.as_path()) && path.is_file())
            .context("Only saved attachments can be added to an answer")?;
        attachment.path = saved.join(name).to_string_lossy().into_owned();
    }
    Ok(answers)
}

/// Resolves a question batch without answering it. Nothing reaches the
/// agent: a turn still in progress ends without a final answer, a thread
/// left waiting on the batch settles idle, requests a terminated turn kept
/// open for the batch complete as that turn's end would have completed
/// them, and queued messages and peer events are then delivered as usual,
/// with the thread's counts `epochs` read as the user dismissed it.
pub fn dismiss_question(
    core: &Core,
    id: &str,
    request: &str,
    epochs: crate::agent::Epochs,
) -> Result<()> {
    let state = &core.state;
    // Held so a delivery cannot mark the thread running while it settles.
    let guard = state
        .agent
        .try_lock_delivery(id)
        .context("This thread is accepting another request; try again")?;
    let (item, recipients) = {
        let mut store = state.store.lock();
        let thread = store.thread(id)?;
        store.require_lease(&thread)?;
        if thread.placement == Placement::Retired {
            bail!("Restore this thread before dismissing its question");
        }
        let item = store.dismiss_question(id, request)?;
        let mut item = serde_json::to_value(item)?;
        store.set_item_seq(&mut item)?;
        let thread = store.touch_thread(id)?;
        let recipients = if matches!(
            thread.status,
            Status::Failed | Status::Disconnected | Status::Killed
        ) && store.pending_question(id)?.is_none()
        {
            store.complete_requests(id, thread.status, None)?
        } else {
            store.release_held(id)?
        };
        (item, recipients)
    };
    core.emit(
        "river-pilot-event",
        json!({"kind":"item","threadId":id,"item":item}),
    )?;
    // Read after the dismissal: a turn that ends from here on finds no
    // pending question and settles the thread itself.
    state.agent.settle_dismissed(core, id, &guard)?;
    drop(guard);
    crate::needs_human::emit(core)?;
    emit(core, id)?;
    if !recipients.is_empty() {
        state.agent.wake_recipients(core, id)?;
    }
    if state.store.lock().queued(Some(id))?.is_empty() {
        state.agent.wake_peer(core, id)?;
    } else {
        advance(core, id, None, Delivery::Queue, epochs);
    }
    Ok(())
}

/// Builds `plan` at `revision` on thread `id`, with the thread's counts
/// `epochs` read as the user pressed Build; `by_user` when the user (or a
/// thread acting for them) pressed it, not an agent.
pub fn build_plan(
    core: &Core,
    id: &str,
    plan: &str,
    revision: u64,
    epochs: crate::agent::Epochs,
    by_user: bool,
) -> Result<()> {
    let state = &core.state;
    let guard = state
        .agent
        .try_lock_delivery(id)
        .context("This thread is accepting another request; try Build again")?;
    if state.agent.stop_epoch(id) != epochs.stops {
        bail!("This thread was just stopped; try Build again");
    }
    // A drain holds the build's turn: its request waits in the queue, as for
    // a busy thread, until the drain's end or the restart starts it.
    let admission = state.agent.admit_unless_draining(id);
    #[cfg(test)]
    BEFORE_BUILD_ENQUEUED.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    let (message, dismissed_alerts, released, admitted) = {
        let mut store = state.store.lock();
        // Whatever can reject this Build comes first, so a rejected Build
        // leaves the queue, and a Stop's or Stop All's pause and marks,
        // exactly as they were.
        let prompt = store.plan_build_prompt(id, plan, revision)?;
        // Under the store's lock, where a Stop raises the count: a Stop (or
        // Stop All) since the user pressed Build keeps its pause and marks,
        // and the build changes nothing.
        if state.agent.stop_epoch(id) != epochs.stops {
            bail!("This thread was just stopped; try Build again");
        }
        let (message, mut dismissed_alerts) = store.enqueue_request_with(
            id,
            prompt,
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
            EnqueueFields {
                build_plan: Some((plan.to_owned(), revision)),
                ..Default::default()
            },
        )?;
        for item in &mut dismissed_alerts {
            store.set_item_seq(item)?;
        }
        // Built: the user's Build now releases a stopped queue, in this same
        // hold of the lock. A Stop between the check above and here, which
        // raises the count without this lock, keeps its pause; the build
        // then waits in the queue for Resume.
        let released = state
            .agent
            .release_queue(&mut store, Checked::after_checks(id), epochs)?;
        let message = match admission {
            Some(_) if released => store
                .claim_queued(id, Some(&message.id))?
                .context("Plan request could not be claimed")?,
            _ => message,
        };
        (
            message,
            dismissed_alerts,
            released,
            state.agent.admissions(id),
        )
    };
    let admission = admission.filter(|_| released);
    for item in dismissed_alerts {
        core.emit(
            "river-pilot-event",
            json!({"kind":"item","threadId":id,"item":item}),
        )?;
    }
    let Some(admission) = admission else {
        drop(guard);
        emit(core, id)?;
        deliver(
            core,
            id,
            Pick::Request(message.id),
            Delivery::Queue,
            None,
            true,
            by_user,
            epochs,
        );
        return Ok(());
    };
    // As for a reserved message in `submit`: Running only while no Stop has
    // come since.
    crate::agent::emit_unless_stopped(
        core,
        id,
        epochs.stops,
        RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    emit(core, id)?;
    deliver(
        core,
        id,
        Pick::Next,
        Delivery::Queue,
        Some((message, guard, admission, admitted)),
        false,
        by_user,
        epochs,
    );
    Ok(())
}

fn reopen_threads(conn: &rusqlite::Connection, reopen: &[(String, Placement)]) -> Result<()> {
    for (id, placement) in reopen {
        crate::placement_undo::invalidate_conn(conn, id)?;
        conn.execute(
            "UPDATE threads SET body=json_set(body,'$.placement',?2,'$.retireOnIdle',json('false')) WHERE id=?1 AND json_extract(body,'$.deleted') IS NOT 1",
            params![id, serde_json::to_value(placement)?.as_str()],
        )?;
        // A reopened finished ancestor awaits review again: a new delivery.
        conn.execute("UPDATE threads SET body=json_remove(json_set(body,'$.delegation','result_ready','$.delivery',lower(hex(randomblob(16)))),'$.acknowledged') WHERE id=?1 AND json_extract(body,'$.delegation')='finished' AND json_extract(body,'$.deleted') IS NOT 1", [id])?;
    }
    Ok(())
}

pub fn emit(core: &Core, id: &str) -> Result<()> {
    emit_canceled(core, id, &[])
}

/// `emit`, naming the messages the user took off the queue since in
/// `canceled` (`link::REQUEST_OUTCOMES`): a window that delivered one
/// settles it on that, not on the queue row going missing, which a message
/// handed to the agent does too.
pub fn emit_canceled(core: &Core, id: &str, canceled: &[&str]) -> Result<()> {
    let state = &core.state;
    let store = state.store.lock();
    let mut event = json!({"kind":"queue","threadId":id,"queued":store.queued(Some(id))?,"outstandingRequests":store.outstanding_requests()?});
    if !canceled.is_empty() {
        event["canceled"] = json!(canceled);
    }
    core.emit("river-pilot-event", event)?;
    for thread in store.thread_lineage(id)? {
        core.emit(
            "river-pilot-event",
            crate::warps::thread_event(&store, &thread)?,
        )?;
    }
    Ok(())
}

/// Delivers thread `id`'s next queued message (or `request`), as `delivery`
/// asks: an automatic delivery (a turn's end, a drain's end, startup, a
/// queue the user changed), which leaves a steer the user is editing again
/// to them. `epochs` are the thread's Stop and Kill counts as the caller
/// decided to deliver: for a user's action, read when the user acted, before
/// the action changed anything, so a Stop at any point after it cancels the
/// delivery. There is no default: every caller reads them itself.
pub fn advance(
    core: &Core,
    id: &str,
    request: Option<String>,
    delivery: Delivery,
    epochs: crate::agent::Epochs,
) -> tokio::task::JoinHandle<Result<()>> {
    advance_as(core, id, request, delivery, false, epochs)
}

/// As `advance`, from an action someone took: `by_user` when the user took
/// it themself (`Actor::for_user`: sending a queued message, Resume), whose
/// delivery carries steers along as their own send does (`claim_steer`).
pub(crate) fn advance_as(
    core: &Core,
    id: &str,
    request: Option<String>,
    delivery: Delivery,
    by_user: bool,
    epochs: crate::agent::Epochs,
) -> tokio::task::JoinHandle<Result<()>> {
    let pick = request.map_or(Pick::Next, Pick::Request);
    deliver(core, id, pick, delivery, None, false, by_user, epochs)
}

#[cfg(test)]
thread_local! {
    /// Runs once in `submit`, after it reads the Stop count and before it
    /// reserves the delivery lock.
    pub(crate) static BEFORE_RESERVING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `submit`, after it reserves the delivery lock and before
    /// it schedules the delivery.
    /// Runs once in `build_plan`, after its first Stop check and before it
    /// takes the store's lock to queue the build.
    pub(crate) static BEFORE_BUILD_ENQUEUED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    pub(crate) static AFTER_RESERVING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `submit`, after it reserved a message and before it
    /// marks the thread Running.
    pub(crate) static BEFORE_RUNNING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// `epochs` are the thread's Stop and Kill counts (`Agent::epochs`) read
/// before the caller reserved the delivery lock or scheduled this delivery,
/// so a Stop or Kill that arrives in between still applies to it. A caller
/// holding a reservation checked the Stop count again under the lock before
/// claiming; `Agent::session` checks the Kill count as it registers.
///
/// Once the session accepts the picked message, every message the user
/// sent that is still waiting follows it, oldest first: on a busy session
/// each joins the turn at its next model call.
#[allow(clippy::too_many_arguments)]
fn deliver(
    core: &Core,
    id: &str,
    pick: Pick,
    delivery: Delivery,
    reserved: Option<(
        QueuedMessage,
        OwnedMutexGuard<()>,
        crate::agent::Admission,
        u64,
    )>,
    deferred: bool,
    by_user: bool,
    epochs: crate::agent::Epochs,
) -> tokio::task::JoinHandle<Result<()>> {
    let core = core.clone();
    let id = id.to_owned();
    core.runtime().spawn(async move {
        let state = &core.state;
        let result = async {
            let stopped =
                || state.agent.stop_epoch(&id) != epochs.stops || state.agent.shutting_down();
            let was_reserved = reserved.is_some();
            // A reserved delivery's message was claimed, and the turns the
            // gate had admitted on the thread counted, as it reserved.
            let mut reserved_at = reserved.as_ref().map(|reserved| reserved.3);
            let (mut message, guard, admission, held) = if let Some(reserved) = reserved {
                let (message, guard, admission, _) = reserved;
                (message, guard, admission, false)
            } else {
                // A drain holds a delivery that would start a turn: it waits
                // here, its message unclaimed in the queue as for a busy
                // thread, and goes on as it would have once the drain ends.
                // A shutdown meanwhile leaves the message for the restart.
                let Some((admission, waited)) = state.agent.admit_after_drains(&id).await else {
                    return Ok(());
                };
                // A drain held this delivery if it waited here, or if `submit`
                // deferred it for one that has ended before it ran.
                let held = waited || deferred;
                let guard = state.agent.lock_delivery(&id).await?;
                #[cfg(test)]
                crate::agent::gate_hook::run(&id, "delivery");
                // A Stop since this delivery was scheduled leaves its message
                // queued; claiming it now would mark the thread Running after
                // Stop left it idle. So does a shutdown.
                if stopped() {
                    return Ok(());
                }
                let mut store = state.store.lock();
                // One the user deleted before this delivery claimed it, as
                // while a drain held it, is gone, and one the user opened to
                // edit again is theirs again: nothing to deliver. So is one
                // another delivery claimed meanwhile, as a turn's end takes
                // the oldest message while this one waited for the lock: it
                // is on its way, as `submit` acknowledges one. That delivery
                // held this lock until its session took the message, which
                // the session's turn then records, or until it put the
                // message back in the queue, where this delivery finds it.
                // A session that took it and ended without recording it puts
                // it back too (`finish_session`, `end_unstopped`), as the
                // next start does after a shutdown (`Store::open`).
                if let Pick::Request(request) | Pick::Automatic(request) = &pick
                    && !store.awaits_claim(&id, request)?
                {
                    return Ok(());
                }
                // A request or the user's steer is an explicit action, as
                // Send is: it releases a stopped queue before it claims,
                // clearing that stop's marks, while no Stop has come since
                // the action read its counts (checked under this lock). Here
                // too for a thread `submit` found busy: a Stop All that
                // stopped it since leaves its marks for this to clear.
                if matches!(pick, Pick::Request(_) | Pick::Steer)
                    && store.thread(&id)?.queue_paused
                    && !state
                        .agent
                        .release_queue(&mut store, Checked::after_checks(&id), epochs)?
                {
                    return Ok(());
                }
                // Only a delivery the user made themself (`by_user`), and no
                // drain held, takes a steer they are editing again
                // (`claim_steer`); any other leaves it to them, as a message
                // picked by id is above.
                let claimed = match &pick {
                    Pick::Steer if held || !by_user => store.claim_unedited_steer(&id)?,
                    _ => store.claim(&id, &pick)?,
                };
                let Some(message) = claimed else {
                    return Ok(());
                };
                drop(store);
                (message, guard, admission, held)
            };
            // A delivery a drain held was reserved but for the drain.
            let mut stop_first = !was_reserved && !deferred && delivery == Delivery::Now;
            loop {
                match hand_over(&core, &message, stop_first, epochs).await? {
                    HandOver::Accepted => {}
                    HandOver::Refused => {
                        // A revoked external request was dropped (and on a
                        // persistent thread its queue was paused so the
                        // eventual Idle does not arm a Caller::User tick). If a
                        // reservation marked the thread Running before delivery
                        // and no turn ran, unwind Running -> Idle BEFORE
                        // claiming the next queued message (since
                        // `claim(Pick::Next)` skips busy threads).
                        if let Some(at) = reserved_at.take()
                            && state.agent.admissions(&id) == at
                        {
                            state.agent.unwind_reserved_running(
                                &core,
                                &id,
                                epochs.stops,
                                at,
                                &guard,
                            )?;
                        }
                        if stopped() {
                            break;
                        }
                        let next = state.store.lock().claim(&id, &Pick::Next)?;
                        let Some(next) = next else {
                            break;
                        };
                        message = next;
                        stop_first = false;
                        continue;
                    }
                    HandOver::Held => {
                        // A reserved delivery marked its thread Running before
                        // its turn started (`submit`, Build), so a Stop All that
                        // took the thread meanwhile counted a turn it cut short.
                        // The gate refused this one. When no turn at all was
                        // admitted on the thread since the reservation, none ran
                        // and nothing was interrupted: Resume All starts the
                        // message from the queue rather than recovering a turn. A
                        // turn admitted in between (a peer wake's) keeps the
                        // mark; it is that turn's. Under the store's lock, where
                        // the gate counts admissions.
                        if let Some(at) = reserved_at {
                            if state.agent.stop_epoch(&id) != epochs.stops {
                                let store = state.store.lock();
                                let mut thread = store.thread(&id)?;
                                if thread.interrupted_by_all && state.agent.admissions(&id) == at {
                                    thread.interrupted_by_all = false;
                                    store.save_thread(&thread)?;
                                }
                            } else if state.agent.admissions(&id) == at
                                && state
                                    .store
                                    .lock()
                                    .current_request_is_canceled_external_team(&id)?
                            {
                                // Concurrent revocation paused a persistent
                                // thread after reservation marked it Running:
                                // no Stop is coming to settle it, so unwind
                                // Running -> Idle.
                                state.agent.unwind_reserved_running(
                                    &core,
                                    &id,
                                    epochs.stops,
                                    at,
                                    &guard,
                                )?;
                            }
                        }
                        break;
                    }
                }
                reserved_at = None;
                #[cfg(test)]
                crate::agent::gate_hook::run(&id, "handed-over");
                if stopped() {
                    break;
                }
                // The steers it carries along: as for its first, a steer
                // the user is editing again goes only with the user's own
                // delivery. An automatic one (a turn's end, a drain's end,
                // startup, River Pilot's own or a peer's request) leaves it, so
                // no later delivery sends a draft the user has not finished.
                let next = if held || !by_user {
                    state.store.lock().claim_unedited_steer(&id)?
                } else {
                    state.store.lock().claim_steer(&id)?
                };
                let Some(next) = next else {
                    break;
                };
                message = next;
                stop_first = false;
            }
            drop(guard);
            drop(admission);
            Ok(())
        }
        .await;
        if let Err(error) = &result {
            crate::errors::report(
                &core,
                Some(&id),
                &format!("Delivering queued message for thread {id}: {error:#}"),
            );
        }
        result
    })
}

/// Outcome of attempting to hand one claimed message to the thread's session.
enum HandOver {
    Accepted,
    Held,
    Refused,
}

/// Hands one claimed message to the thread's session, returning `Accepted`
/// once the session took it, `Refused` when an external-team request was
/// dropped (pausing the queue on persistent threads), or `Held` after
/// returning the message to the queue and pausing it.
async fn hand_over(
    core: &Core,
    message: &QueuedMessage,
    stop_first: bool,
    epochs: crate::agent::Epochs,
) -> Result<HandOver> {
    let state = &core.state;
    let id = &message.thread_id;
    emit(core, id)?;
    let delivered = async {
        if stop_first && state.store.lock().thread(id)?.status.busy() {
            state.agent.stop(core, id).await?;
            // That stop paused the queue, as any stop of a turn does; the
            // delivery lifts its own pause, unless a Stop came since.
            let mut store = state.store.lock();
            state
                .agent
                .release_queue(&mut store, Checked::after_checks(id), epochs)?;
        }
        crate::action::send(core, message, epochs.kills, epochs.stops).await
    }
    .await;
    match delivered {
        Ok(crate::action::DeliveryOutcome::Accepted) => Ok(HandOver::Accepted),
        Ok(crate::action::DeliveryOutcome::Refused) => {
            emit(core, id)?;
            Ok(HandOver::Refused)
        }
        Ok(_) => {
            state.store.lock().release_queued(id, &message.id)?;
            emit(core, id)?;
            Ok(HandOver::Held)
        }
        Err(error) => {
            state.store.lock().release_queued(id, &message.id)?;
            emit(core, id)?;
            Err(error)
        }
    }
}

#[cfg(feature = "desktop-test")]
pub async fn test_delivery_acknowledgement(core: &Core, params: Value) -> Result<Value> {
    let action: crate::action::Action = serde_json::from_value(params)?;
    let (crate::action::Action::SendQueued { id, .. } | crate::action::Action::Send { id, .. }) =
        &action
    else {
        bail!("Delivery acknowledgement fixture requires send or send_queued");
    };
    let guard = core.state.agent.lock_delivery(id).await?;
    let dispatch = crate::action::dispatch(core, crate::action::Actor::User, action);
    tokio::pin!(dispatch);
    let early = tokio::time::timeout(std::time::Duration::from_millis(100), &mut dispatch).await;
    drop(guard);
    let completed_before_release = match early {
        Ok(result) => {
            result?;
            true
        }
        Err(_) => {
            tokio::time::timeout(std::time::Duration::from_secs(10), dispatch)
                .await
                .context("Waiting for queued delivery after releasing the fixture lock")??;
            false
        }
    };
    Ok(json!({"completedBeforeRelease": completed_before_release}))
}

pub(crate) fn resume_prompt(interrupted_at: &str, now: &str) -> Result<String> {
    let interrupted = chrono::DateTime::parse_from_rfc3339(interrupted_at)
        .context("Parsing interruption time")?;
    let now = chrono::DateTime::parse_from_rfc3339(now).context("Parsing recovery time")?;
    let seconds = (now - interrupted).num_seconds().max(0);
    Ok(format!(
        "Interrupted ~{seconds}s ago. Resume unfinished work; check state before repeating actions."
    ))
}

impl Store {
    pub fn queued(&self, id: Option<&str>) -> Result<Vec<QueuedMessage>> {
        rows(
            &self.conn,
            "SELECT body FROM queued_messages WHERE (?1 IS NULL OR thread_id=?1) AND json_extract(body,'$.answerTo') IS NULL ORDER BY rowid",
            [id],
        )?
        .into_iter()
        .map(|value| Ok(serde_json::from_value(value)?))
        .collect()
    }

    #[cfg(test)]
    pub fn enqueue(
        &mut self,
        id: &str,
        prompt: String,
        skills: Vec<Skill>,
        attachments: Vec<Attachment>,
    ) -> Result<QueuedMessage> {
        self.enqueue_request(
            id,
            prompt,
            skills,
            attachments,
            crate::delegation::Caller::User,
            None,
        )
        .map(|(message, _)| message)
    }

    /// Re-queues the request a restart or a model gateway outage
    /// interrupted, for its original caller, with a prompt that says what
    /// happened.
    /// Why `thread` cannot resume its interrupted work, whatever stopped
    /// it: retired, held, its delegation finished, or asleep until a
    /// reminder. Resume checks this before it releases anything, so one
    /// these reject leaves the thread as it was.
    pub fn resume_blocked(&self, thread: &crate::model::Thread) -> Result<()> {
        let id = &thread.id;
        let gateway = thread.status == Status::Failed && thread.failed_on.is_some();
        let quota = thread.status == Status::Failed
            && thread
                .persistent
                .as_ref()
                .is_some_and(|persistent| persistent.retry_after.is_some());
        let armed_tick = thread.sleep.as_ref().is_some_and(|sleep| sleep.tick);
        if thread.placement == Placement::Retired {
            bail!("Thread {id} is retired; restore it (set_placement active) before resuming it");
        }
        if !thread.hold.is_empty() {
            bail!(
                "Thread {id} is held ({}); clear the hold (set_hold with an empty hold) before resuming it",
                thread.hold
            );
        }
        if thread.delegation == Some(crate::model::Delegation::Finished) {
            bail!("Thread {id} finished its delegation; there is no interrupted work to resume");
        }
        if thread.sleep.is_some() && !((gateway || quota) && armed_tick) {
            bail!("Thread {id} is sleeping until its reminder; wake it instead of resuming it");
        }
        Ok(())
    }

    /// Whom `thread`'s resumed work answers: its interrupted request's
    /// caller, or the user's for a top-level thread with none. A thread whose
    /// interrupted request has no caller cannot resume.
    fn resume_caller(&self, thread: &crate::model::Thread) -> Result<crate::delegation::Caller> {
        let id = &thread.id;
        Ok(match self.current_caller(id)? {
            Some(caller) if crate::modules::preserve_resume_caller(&caller) => caller,
            Some(caller @ crate::delegation::Caller::ExternalTeam { .. }) => {
                if self.current_request_is_canceled_external_team(id)? {
                    bail!("Cannot resume thread {id}: its external team request was canceled");
                }
                caller
            }
            Some(crate::delegation::Caller::Team { .. }) => crate::delegation::Caller::User,
            Some(caller) => caller,
            None if thread.parent.is_none() && !thread.peer_only => crate::delegation::Caller::User,
            None => bail!("Cannot resume thread {id}: the interrupted request has no caller"),
        })
    }

    /// Resume's checks for `thread`, which Stop All stopped, before it
    /// releases anything: the thread is writable and, when Resume starts a
    /// recovery of a turn Stop All cut short (`recovers`), everything the
    /// recovery's enqueue would reject. So a Resume one of these rejects
    /// leaves Stop All's pause and marks as they were.
    pub(crate) fn check_resume(
        &self,
        thread: &crate::model::Thread,
        recovers: bool,
    ) -> Result<Checked> {
        self.writable(&thread.id)?;
        if recovers {
            self.resume_blocked(thread)?;
            // A turn peer events alone started has no caller to answer: it
            // resumes as it began (`peer_only_interruption`).
            if !self.peer_only_interruption(thread)? {
                self.resume_caller(thread)?;
            }
        }
        Ok(Checked::after_checks(&thread.id))
    }

    /// Whether `thread`'s interrupted turn was one its peer events alone
    /// started: no active request, so no caller its recovery could answer.
    /// A request the thread completed before still names its caller
    /// (`current_caller`), so the test is the one that made the turn peer
    /// only (`agent::mark_peer_wake`): no request is active. Resume starts
    /// such a turn again as the first one began, with one more peer event
    /// (`action::resume_stopped`): the events it was reading are in its
    /// history, recorded as they were handed over (`take_peers`).
    pub(crate) fn peer_only_interruption(&self, thread: &crate::model::Thread) -> Result<bool> {
        Ok(thread.peer_only
            && self
                .requests(&thread.id, crate::delegation::RequestState::Active)?
                .is_empty())
    }

    /// What River Pilot's note to a peer-only turn's thread needs (`post_peer`),
    /// checked before Resume releases anything, so one it would refuse
    /// leaves Stop All's pause and marks as they were: a thread not
    /// retired, whose lease this host holds.
    pub(crate) fn check_peer_resume(&self, thread: &crate::model::Thread) -> Result<()> {
        if thread.placement == Placement::Retired {
            bail!(
                "Thread {} is retired; restore it (set_placement active) before resuming it",
                thread.id
            );
        }
        if self.owns(thread) {
            self.require_lease(thread)?;
        }
        Ok(())
    }

    /// Send of queued message `request`: its edit, which rejects a message
    /// no longer queued or already being sent, then the release's check.
    pub(crate) fn edit_to_send(
        &mut self,
        id: &str,
        request: &str,
        prompt: Option<String>,
        attachments: Option<Vec<Attachment>>,
    ) -> Result<Checked> {
        self.edit_queued(id, request, prompt, attachments, false)?;
        Ok(Checked::after_checks(id))
    }

    /// Gateway recovery's check, under the store's lock: the pause is the
    /// outage's own, with the thread still failed on the gateway and not
    /// retired, and no Stop or Stop All the user chose since.
    pub(crate) fn check_outage_recovery(&self, id: &str) -> Result<Option<Checked>> {
        let thread = self.thread(id)?;
        let outage = thread.status == Status::Failed
            && matches!(
                thread.failed_on,
                Some(crate::model::FailedOn::Gateway { .. })
            )
            && thread.placement != Placement::Retired
            && !thread.stopped_by_user
            && !thread.stopped_by_all;
        Ok(outage.then(|| Checked::after_checks(id)))
    }

    pub fn enqueue_resume(
        &mut self,
        id: &str,
        request: String,
    ) -> Result<(QueuedMessage, Vec<Value>)> {
        self.writable(id)?;
        // A resume already recorded for this interruption — under this id
        // (startup, a setting change) or any other (the Resume button) —
        // is that resume, whatever its prompt's clock said: one recovery
        // per interruption, so a crash between its enqueue and the turn
        // does not leave two.
        // One that is underway — being sent, or delivered — is simply
        // acknowledged; one still waiting is reused only once the thread
        // is eligible to resume at all, checked below, so a hold or a
        // retirement is not bypassed by driving a stale row.
        if let Some(existing) = self.queued_or_delivered(id, &request)?.filter(|existing| {
            existing.state == QueueState::Sending || self.queued_message(id, &existing.id).is_err()
        }) {
            return Ok((existing, Vec::new()));
        }
        let thread = self.thread(id)?;
        let gateway = thread.status == Status::Failed && thread.failed_on.is_some();
        let quota = thread.status == Status::Failed
            && thread
                .persistent
                .as_ref()
                .is_some_and(|persistent| persistent.retry_after.is_some());
        let known_interrupted_at = if let Some(crate::model::FailedOn::Gateway { since, .. }) =
            thread
                .failed_on
                .as_ref()
                .filter(|_| thread.status == Status::Failed)
        {
            // An outage's resume is recorded under its start, below.
            Some(since.clone())
        } else if thread.status == Status::Failed {
            thread
                .persistent
                .as_ref()
                .and_then(|p| p.last_failure.as_ref())
                .map(|failure| failure.at.clone())
                .or_else(|| self.interrupted_at(id).ok())
        } else {
            self.interrupted_at(id).ok()
        };
        // ... under another id too: a resume for this interruption that is
        // already being sent is acknowledged, whatever the caller's id.
        if let Some(interrupted_at) = known_interrupted_at.as_deref()
            && let Some(sending) = self.queued(Some(id))?.into_iter().find(|queued| {
                queued.state == QueueState::Sending
                    && queued.interrupted_at.as_deref() == Some(interrupted_at)
            })
        {
            return Ok((sending, Vec::new()));
        }
        self.resume_blocked(&thread)?;
        // Eligible: a resume already waiting for this interruption (including a
        // deferred quota resume queued during a drain whose `retry_after` was
        // cleared on the first press), under this id or another's, is that
        // resume.
        if let Some(existing) = self.queued_or_delivered(id, &request)? {
            return Ok((existing, Vec::new()));
        }
        if let Some(interrupted_at) = known_interrupted_at.as_deref()
            && let Some(pending) = self
                .queued(Some(id))?
                .into_iter()
                .find(|queued| queued.interrupted_at.as_deref() == Some(interrupted_at))
        {
            return Ok((pending, Vec::new()));
        }
        if !(thread.status == Status::Disconnected || gateway || quota) {
            bail!(
                "Thread {id} was not interrupted (it is {:?}); there is nothing to resume",
                thread.status
            );
        }
        let caller = self.resume_caller(&thread)?;
        let now = self.now()?;
        let (interrupted_at, prompt) = match &thread.failed_on {
            Some(crate::model::FailedOn::Gateway { since, .. }) => {
                (since.clone(), crate::gateway::resume_prompt(since, &now)?)
            }
            None if quota => {
                let since = thread
                    .persistent
                    .as_ref()
                    .and_then(|p| p.last_failure.as_ref())
                    .map_or_else(|| now.clone(), |failure| failure.at.clone());
                let prompt = resume_prompt(&since, &now)?;
                (since, prompt)
            }
            None => {
                let interrupted_at = self.interrupted_at(id)?;
                let prompt = resume_prompt(&interrupted_at, &now)?;
                (interrupted_at, prompt)
            }
        };
        let carried = !self
            .requests(id, crate::delegation::RequestState::Active)?
            .is_empty();
        let (message, alerts) = self.enqueue_request_with(
            id,
            prompt,
            Vec::new(),
            Vec::new(),
            caller,
            Some(request),
            EnqueueFields {
                resume: carried,
                clear_quota_backoff: quota,
                interrupted_at: Some(interrupted_at.clone()),
                message: Some(crate::message::Message::Notice {
                    notice: crate::message::Notice::Interrupted {
                        since: interrupted_at,
                    },
                }),
                ..Default::default()
            },
        )?;
        Ok((message, alerts))
    }

    /// Records that a turn was cut short (by Stop All) the way a restart
    /// records it, so the ordinary recovery request applies: the thread
    /// reads as `disconnected` with the interruption timestamped at its
    /// last event. A thread already disconnected is left as it is.
    pub(crate) fn mark_interrupted_for_recovery(&mut self, id: &str) -> Result<()> {
        let thread = self.thread(id)?;
        if thread.status == Status::Disconnected {
            return Ok(());
        }
        let interrupted_at: Option<String> = self
            .conn
            .query_row(
                "SELECT at FROM events WHERE thread_id=?1 ORDER BY seq DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        self.event(&json!({"threadId":id,"kind":"status","status":"disconnected","interruptedAt":interrupted_at}))?;
        Ok(())
    }

    /// Whether this thread's latest disconnection followed a session-ended
    /// error: what an older build wrote both when it shut down mid-turn and
    /// when a Stop had to kill the session.
    pub(crate) fn ended_session_disconnected(&self, id: &str) -> Result<bool> {
        let disconnected_seq: Option<i64> = self
            .conn
            .query_row(
                "SELECT seq FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='status' AND json_extract(body,'$.status')='disconnected' ORDER BY seq DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(seq) = disconnected_seq else {
            return Ok(false);
        };
        let hot: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT seq, body FROM events WHERE thread_id=?1 AND seq<?2 AND json_extract(body,'$.kind') IN ('status','item') ORDER BY seq DESC LIMIT 1",
                params![id, seq],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        // An `item` row since may be archived (`crate::events_archive`).
        let after = hot.as_ref().map_or(0, |(hot, _)| hot + 1);
        let cold = crate::events_archive::newest(&self.conn, id, after..=seq - 1, |body| {
            body["kind"] == "item"
        })?;
        let previous = cold.map(|row| row.body).or(hot.map(|(_, body)| body));
        let Some(previous) = previous else {
            return Ok(false);
        };
        let item: Value = serde_json::from_str(&previous)?;
        Ok(item["item"]["kind"] == "error"
            && item["item"]["text"].as_str().is_some_and(|text| {
                text.starts_with("The agent session ended before finishing its turn")
            }))
    }

    /// When the latest disconnection interrupted this thread's turn.
    pub(crate) fn interrupted_at(&self, id: &str) -> Result<String> {
        self.conn
            .query_row(
                "SELECT coalesce(json_extract(body,'$.interruptedAt'),at) FROM events
             WHERE thread_id=?1 AND json_extract(body,'$.kind')='status'
               AND json_extract(body,'$.status')='disconnected' ORDER BY seq DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .with_context(|| format!("Reading interruption time for thread {id}"))
    }

    /// Queues a message sent to thread `id`: a request from thread `from`,
    /// or, without one, what the user typed there, recorded as `typed`.
    pub fn enqueue_sent(
        &mut self,
        id: &str,
        prompt: String,
        skills: Vec<Skill>,
        attachments: Vec<Attachment>,
        from: Option<String>,
        request: Option<String>,
    ) -> Result<(QueuedMessage, Vec<Value>)> {
        let typed = from.is_none();
        let caller = match from {
            Some(thread) => crate::delegation::Caller::Thread { thread },
            None => crate::delegation::Caller::User,
        };
        self.enqueue_request_with(
            id,
            prompt,
            skills,
            attachments,
            caller,
            request,
            EnqueueFields {
                typed,
                typed_to: typed,
                ..Default::default()
            },
        )
    }

    /// Records that request `request`, a message the user typed, was sent
    /// into the turn thread `id` is working on, peer-woken turns included:
    /// the agent's first `notify_user` after it answers it
    /// (`Store::address_answer`). A turn that ends before the message
    /// reaches the agent clears the mark.
    pub fn mark_joined(&mut self, id: &str, request: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE requests SET body=json_set(body,'$.joined',json('true')) WHERE id=?1 AND thread_id=?2",
            params![request, id],
        )?;
        Ok(())
    }

    pub fn enqueue_request(
        &mut self,
        id: &str,
        prompt: String,
        skills: Vec<Skill>,
        attachments: Vec<Attachment>,
        caller: crate::delegation::Caller,
        request: Option<String>,
    ) -> Result<(QueuedMessage, Vec<Value>)> {
        self.enqueue_request_with(
            id,
            prompt,
            skills,
            attachments,
            caller,
            request,
            EnqueueFields::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enqueue_request_with(
        &mut self,
        id: &str,
        prompt: String,
        skills: Vec<Skill>,
        attachments: Vec<Attachment>,
        caller: crate::delegation::Caller,
        request: Option<String>,
        fields: EnqueueFields,
    ) -> Result<(QueuedMessage, Vec<Value>)> {
        self.writable(id)?;
        let thread = self.thread(id)?;
        self.require_lease(&thread)?;
        let prompt = match &caller {
            crate::delegation::Caller::Thread { thread } => crate::mentions::with_linked_items(
                self,
                thread,
                Some(id),
                &prompt,
                crate::mentions::REFERENCED_BYTES,
            )?,
            _ => prompt,
        };
        let attachments: Vec<Attachment> = attachments
            .into_iter()
            .map(|attachment| Attachment {
                path: crate::snapshot::current_attachment_path(&attachment.path),
                ..attachment
            })
            .collect();
        // A send repeated with the same request id and the same content
        // (the client lost the reply to the first, over a dropped link) is
        // the same message and is answered with what was recorded. A
        // different message under a used id is still a collision.
        if let Some(request) = &request
            && let Some(existing) = self.queued_or_delivered(id, request)?
        {
            let same = existing.prompt == prompt
                && existing.attachments == attachments
                && existing.skills == skills;
            if same {
                // Repeat-send idempotency returns the existing row without
                // re-applying one-shot side-effect fields; callers that set
                // those fields either pass `request: None` or return earlier
                // (`enqueue_resume`).
                debug_assert!(
                    !fields.clear_reminder
                        && !fields.clear_quota_backoff
                        && fields.nudge.is_none()
                        && fields.build_plan.is_none(),
                    "repeat-send idempotency path must not be combined with one-shot enqueue side effects"
                );
                return Ok((existing, Vec::new()));
            }
        }
        if matches!(caller, crate::delegation::Caller::ExternalTeam { .. }) {
            crate::team_sharing::preflight_share_thread_with_store(self, &thread)?;
            if thread.delegate {
                bail!("Threads acting for the user are read-only for external team callers");
            }
            if fields.steer || fields.joined {
                bail!("External team requests must queue and cannot steer or join an active turn");
            }
            if !skills.is_empty() || !attachments.is_empty() {
                bail!("External team requests cannot supply local skill or attachment paths");
            }
        }
        let sender = match &caller {
            crate::delegation::Caller::Thread { thread } => Some(thread.as_str()),
            _ => None,
        };
        let may_reopen = match sender {
            Some(sender) => self.authority_over(sender, &thread)?.is_some(),
            None => false,
        };
        let mut reopen = Vec::new();
        if thread.placement == Placement::Retired
            && (matches!(caller, crate::delegation::Caller::User) || may_reopen)
        {
            reopen = self.retired_lineage(id)?;
        } else if thread.delegation == Some(crate::model::Delegation::Finished)
            && thread.parent.is_some()
        {
            let placement = self
                .thread_lineage(id)?
                .get(1)
                .map_or(Placement::Active, |parent| parent.placement);
            if placement == Placement::Retired {
                bail!("Restore the parent thread before sending a new delegated request");
            }
            reopen.push((id.to_owned(), placement));
        } else if thread.placement == Placement::Retired
            && matches!(thread.role, Some(crate::model::Role::Reviewer { .. }))
            && sender.is_some()
        {
            reopen.push((id.to_owned(), Placement::Active));
        } else if thread.placement == Placement::Retired {
            let Some(sender) = sender else {
                bail!("Restore this thread before sending a message");
            };
            bail!(
                "Thread {id} is retired. A request reopens it only from a thread acting for the user, its parent, or the thread it reports to, and {sender} is none of these; ask the user to restore it"
            );
        }
        if let crate::delegation::Caller::Thread { thread } = &caller
            && self.conn.query_row("WITH RECURSIVE waiting(id) AS (VALUES(?1) UNION SELECT r.thread_id FROM requests r JOIN waiting w ON json_extract(r.body,'$.caller.thread')=w.id WHERE json_extract(r.body,'$.state')!='completed') SELECT EXISTS(SELECT 1 FROM waiting WHERE id=?2)",rusqlite::params![id,thread],|row|row.get::<_,bool>(0))?
        {
            bail!("This work request would create a caller cycle; send a message or blocker event instead");
        }
        if prompt.trim().is_empty() && attachments.is_empty() {
            bail!("Message must not be empty");
        }
        let message = QueuedMessage {
            id: match request {
                Some(request) => {
                    uuid::Uuid::parse_str(&request).context("Invalid message request ID")?
                }
                None => uuid::Uuid::new_v4(),
            }
            .to_string(),
            thread_id: id.to_owned(),
            message: Some(fields.message.unwrap_or_else(|| match &caller {
                crate::delegation::Caller::User
                | crate::delegation::Caller::Team { .. }
                | crate::delegation::Caller::ExternalTeam { .. } => crate::message::Message::Text {
                    text: prompt.clone(),
                    page: None,
                },
                crate::delegation::Caller::Thread { thread } => crate::message::Message::Request {
                    from: thread.clone(),
                    text: prompt.clone(),
                },
            })),
            prompt,
            skills,
            attachments,
            state: QueueState::Queued,
            answer_to: None,
            interrupted_at: fields.interrupted_at,
            scheduled: fields.scheduled,
            steer: fields.steer,
            joins: false,
            from: match &caller {
                crate::delegation::Caller::User | crate::delegation::Caller::Team { .. } => None,
                crate::delegation::Caller::Thread { thread } => Some(thread.clone()),
                crate::delegation::Caller::ExternalTeam { peer_id, .. } => {
                    Some(format!("external:{peer_id}"))
                }
            },
        };
        let request = crate::delegation::WorkRequest {
            id: message.id.clone(),
            thread_id: id.to_owned(),
            caller,
            state: crate::delegation::RequestState::Queued,
            skills: message.skills.clone(),
            resume: fields.resume,
            typed: fields.typed,
            joined: fields.joined,
            external_team_caller: None,
        };
        let clear_reminder = fields.clear_reminder;
        let clear_quota_backoff = fields.clear_quota_backoff;
        let typed_to = fields.typed_to;
        let nudge = fields.nudge.map(|mut nudge| {
            nudge.request = Some(message.id.clone());
            nudge
        });
        let build_plan = fields.build_plan;
        let dismissed_alerts = self.atomically("enqueue_request", |store| {
            store.conn.execute(
                "INSERT INTO queued_messages VALUES(?1,?2,?3)",
                params![message.id, id, serde_json::to_string(&message)?],
            )?;
            store.conn.execute(
                "INSERT INTO requests VALUES(?1,?2,?3)",
                params![request.id, id, serde_json::to_string(&request)?],
            )?;
            if matches!(
                request.caller,
                crate::delegation::Caller::ExternalTeam { .. }
            ) {
                crate::store::ensure_flag_schema_version_conn(&store.conn, 6)?;
            }
            store.conn.execute(
                "UPDATE threads SET body=json_remove(json_set(body,'$.retireOnIdle',json('false')),'$.sleep','$.persistent.busyTick') WHERE id=?1",
                [id],
            )?;
            let mut dismissed_alerts = Vec::new();
            if message.from.is_none()
                && !matches!(
                    request.caller,
                    crate::delegation::Caller::ExternalTeam { .. }
                )
            {
                dismissed_alerts = rows(
                    &store.conn,
                    "UPDATE items INDEXED BY items_active_alerts SET body=json_set(body,'$.state','resolved') WHERE thread_id=?1 AND json_extract(body,'$.kind')='system' AND json_extract(body,'$.state')!='resolved' RETURNING body",
                    [id],
                )?;
                for item in &dismissed_alerts {
                    store.conn.execute(
                        "INSERT INTO events(at,thread_id,body) VALUES(strftime('%Y-%m-%dT%H:%M:%fZ','now'),?1,?2)",
                        params![id, json!({"kind":"item","threadId":id,"item":item}).to_string()],
                    )?;
                    store.conn.execute(
                        "INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'alert_dismissed','Dismissed system alert',?2)",
                        params![id, json!({"item":item["id"]}).to_string()],
                    )?;
                }
                store.conn.execute(
                    "UPDATE threads SET body=json_set(body,'$.lastUsedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now')) WHERE id=?1",
                    [id],
                )?;
            }
            if typed_to {
                store.conn.execute(
                    "UPDATE threads SET body=json_set(body,'$.userModelAt',strftime('%Y-%m-%dT%H:%M:%fZ','now')) WHERE id=?1 AND json_type(body,'$.userModelAt')='text'",
                    [id],
                )?;
            }
            if clear_reminder {
                store.conn.execute(
                    "UPDATE threads SET body=json_remove(body,'$.reminder') WHERE id=?1",
                    [id],
                )?;
            }
            if clear_quota_backoff {
                store.conn.execute(
                    "UPDATE threads SET body=json_remove(body,'$.persistent.failures','$.persistent.quietTicks','$.persistent.retryAfter') WHERE id=?1 AND json_type(body,'$.persistent')='object'",
                    [id],
                )?;
            }
            if let Some(nudge) = &nudge {
                store.conn.execute(
                    "UPDATE threads SET body=json_set(body,'$.nudge',json(?2)) WHERE id=?1",
                    params![id, serde_json::to_string(nudge)?],
                )?;
            }
            if let Some((plan_id, revision)) = &build_plan {
                store.mark_plan_built(plan_id, *revision, &message.id)?;
            }
            // New work supersedes a result awaiting review: the next result
            // is a new delivery, so the old delivery id goes with the flag.
            store.conn.execute("UPDATE threads SET body=json_remove(json_set(body,'$.delegation','working'),'$.delivery','$.acknowledged') WHERE id=?1 AND json_extract(body,'$.parent') IS NOT NULL AND json_extract(body,'$.published') IS NULL",[id])?;
            reopen_threads(&store.conn, &reopen)?;
            Ok(dismissed_alerts)
        })?;
        Ok((message, dismissed_alerts))
    }

    /// The retired threads from `id` up to its first unretired ancestor,
    /// each paired with that ancestor's placement.
    fn retired_lineage(&self, id: &str) -> Result<Vec<(String, Placement)>> {
        let lineage = self.thread_lineage(id)?;
        let placement = lineage
            .iter()
            .find(|ancestor| ancestor.placement != Placement::Retired)
            .map_or(Placement::Active, |ancestor| ancestor.placement);
        Ok(lineage
            .into_iter()
            .take_while(|ancestor| ancestor.placement == Placement::Retired)
            .map(|ancestor| (ancestor.id, placement))
            .collect())
    }

    /// Reopens a retired thread and its retired ancestors, as a user message would.
    pub(crate) fn reopen_retired(&mut self, id: &str) -> Result<()> {
        let reopen = self.retired_lineage(id)?;
        let tx = self.conn.transaction()?;
        reopen_threads(&tx, &reopen)?;
        tx.commit()?;
        Ok(())
    }

    /// Whether request `request` of thread `id` was ever recorded — queued,
    /// delivered, or queued once and since removed or edited — as opposed
    /// to `queued_or_delivered`, which hands back the message itself.
    pub(crate) fn request_known(&self, id: &str, request: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM requests WHERE thread_id=?1 AND id=?2 UNION SELECT 1 FROM queued_messages WHERE thread_id=?1 AND id=?2 LIMIT 1",
                params![id, request],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// A message with this request id, whether still queued or already
    /// handed to the agent (a `requests` row remains either way).
    pub(crate) fn queued_or_delivered(
        &self,
        id: &str,
        request: &str,
    ) -> Result<Option<QueuedMessage>> {
        let queued: Option<String> = self
            .conn
            .query_row(
                "SELECT body FROM queued_messages WHERE thread_id=?1 AND id=?2",
                params![id, request],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(body) = queued {
            return Ok(Some(
                serde_json::from_str(&body).context("decoding queued message")?,
            ));
        }
        // Delivered: the user item written at delivery carries the text.
        let delivered: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT items.body, requests.body FROM requests JOIN items ON items.thread_id=requests.thread_id AND items.id=requests.id
                 WHERE requests.thread_id=?1 AND requests.id=?2",
                params![id, request],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((body, request_body)) = delivered else {
            return Ok(None);
        };
        let item: Value = serde_json::from_str(&body).context("decoding delivered item")?;
        let recorded: crate::delegation::WorkRequest =
            serde_json::from_str(&request_body).context("decoding delivered request")?;
        Ok(Some(QueuedMessage {
            id: request.to_owned(),
            thread_id: id.to_owned(),
            prompt: item["text"].as_str().unwrap_or_default().to_owned(),
            skills: recorded.skills,
            attachments: serde_json::from_value(item["attachments"].clone()).unwrap_or_default(),
            state: QueueState::Sending,
            answer_to: None,
            message: serde_json::from_value(item["message"].clone()).unwrap_or_default(),
            interrupted_at: None,
            scheduled: false,
            steer: false,
            joins: false,
            from: None,
        }))
    }

    /// Where each of `requests`, messages sent to thread `id`, stands
    /// (`link::REQUEST_OUTCOMES`): `accepted` once its transcript item
    /// exists, `queued` while the queue holds it, `canceled` once the user
    /// took it off the queue, and `gone` otherwise. The item and the queue
    /// row change in one transaction, so a message is never both; each is
    /// read in one statement, so a message taken meanwhile is seen on one
    /// side, never on neither.
    pub fn request_outcomes(
        &self,
        id: &str,
        requests: &[String],
    ) -> Result<serde_json::Map<String, Value>> {
        let mut outcomes = serde_json::Map::new();
        let mut read = self.conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM items WHERE thread_id=?1 AND id=?2),
                EXISTS(SELECT 1 FROM queued_messages WHERE thread_id=?1 AND id=?2),
                (SELECT json_extract(body,'$.outcome') FROM requests WHERE thread_id=?1 AND id=?2)",
        )?;
        for request in requests {
            let (accepted, queued, outcome): (bool, bool, Option<String>) = read
                .query_row(params![id, request], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?;
            let stands = if accepted {
                "accepted"
            } else if queued {
                "queued"
            } else if outcome.as_deref() == Some("canceled") {
                "canceled"
            } else {
                "gone"
            };
            outcomes.insert(request.clone(), json!(stands));
        }
        Ok(outcomes)
    }

    pub fn queued_message(&self, id: &str, request: &str) -> Result<QueuedMessage> {
        let body: String = self
            .conn
            .query_row(
                "SELECT body FROM queued_messages WHERE thread_id=?1 AND id=?2 AND json_extract(body,'$.answerTo') IS NULL",
                params![id, request],
                |row| row.get(0),
            )
            .optional()?
            .context("This message is no longer queued")?;
        serde_json::from_str(&body).context("decoding queued message")
    }

    /// Whether queued message `request` of thread `id` waits for a delivery
    /// to claim it: in the queue, not opened to edit again, and not claimed
    /// by another delivery, which marks it sending (`claim_queued`). A
    /// failure to read is an error, not absence.
    pub(crate) fn awaits_claim(&self, id: &str, request: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM queued_messages WHERE thread_id=?1 AND id=?2 AND json_extract(body,'$.answerTo') IS NULL AND json_extract(body,'$.state') IS NOT 'editing' AND json_extract(body,'$.state') IS NOT 'sending')",
            params![id, request],
            |row| row.get(0),
        )?)
    }

    /// Whether queued message `request` of thread `id` is still in the queue:
    /// false once it was deleted. A failure to read is an error, not absence.
    #[cfg(test)]
    pub(crate) fn still_queued(&self, id: &str, request: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM queued_messages WHERE thread_id=?1 AND id=?2 AND json_extract(body,'$.answerTo') IS NULL AND json_extract(body,'$.state') IS NOT 'editing')",
            params![id, request],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn save_queued(&mut self, message: &QueuedMessage) -> Result<()> {
        self.writable(&message.thread_id)?;
        self.conn.execute(
            "UPDATE queued_messages SET body=?2 WHERE id=?1",
            params![message.id, serde_json::to_string(message)?],
        )?;
        Ok(())
    }

    pub fn edit_queued(
        &mut self,
        id: &str,
        request: &str,
        prompt: Option<String>,
        attachments: Option<Vec<Attachment>>,
        editing: bool,
    ) -> Result<()> {
        let mut message = self.queued_message(id, request)?;
        if message.state == QueueState::Sending {
            bail!("This message is already being sent");
        }
        if prompt
            .as_ref()
            .is_some_and(|prompt| prompt != &message.prompt)
        {
            message.interrupted_at = None;
        }
        let prompt = prompt.unwrap_or_else(|| message.prompt.clone());
        let attachments = attachments.unwrap_or_else(|| message.attachments.clone());
        if prompt.trim().is_empty() && attachments.is_empty() {
            bail!("Message must not be empty");
        }
        if prompt != message.prompt {
            message.set_text(prompt);
        }
        message.attachments = attachments;
        message.state = if editing {
            QueueState::Editing
        } else {
            QueueState::Queued
        };
        self.save_queued(&message)
    }

    pub fn delete_queued(&mut self, id: &str, request: &str) -> Result<()> {
        self.writable(id)?;
        if self.queued_message(id, request)?.state == QueueState::Sending {
            bail!("This message is already being sent");
        }
        let work = self
            .requests(id, crate::delegation::RequestState::Queued)?
            .into_iter()
            .find(|work| work.id == request);
        self.atomically("delete_queued", |store| {
            if let Some(crate::delegation::WorkRequest {
                caller: crate::delegation::Caller::Thread { ref thread },
                ..
            }) = work
            {
                store.post_peer(
                    thread,
                    id,
                    Some(request),
                    crate::delegation::PeerKind::Failure,
                    "The user canceled this queued request before it ran.",
                )?;
            }
            let is_external_team = matches!(
                work,
                Some(crate::delegation::WorkRequest {
                    caller: crate::delegation::Caller::ExternalTeam { .. },
                    ..
                })
            );
            store.conn.execute(
                "DELETE FROM queued_messages WHERE thread_id=?1 AND id=?2",
                params![id, request],
            )?;
            if is_external_team {
                crate::delegation::settle_external_team_row_conn(
                    &store.conn,
                    request,
                    "canceled",
                    None,
                    None,
                    false,
                )?;
                crate::store::sync_flag_schema_version_conn(&store.conn)?;
            } else {
                store.conn.execute("UPDATE requests SET body=json_set(body,'$.state','completed','$.outcome','canceled') WHERE thread_id=?1 AND id=?2", params![id,request])?;
            }
            let mut thread = store.thread(id)?;
            if thread.delegated()
                && !thread.status.busy()
                && store.queued(Some(id))?.is_empty()
                && store
                    .requests(id, crate::delegation::RequestState::Active)?
                    .is_empty()
                && !store.unresolved_children(id)?
            {
                // Cancelling the last queued request settles the child again:
                // a new delivery, since queuing superseded the previous one.
                thread.await_review();
                store.save_thread(&thread)?;
            }
            Ok(())
        })
    }

    // A caller can still undo its retirement. Leave its requests in place,
    // but do not start them or hold up other threads' work behind them.
    fn next_deliverable(
        &self,
        id: &str,
        steer: bool,
        editing: bool,
    ) -> Result<Option<QueuedMessage>> {
        let body = self.conn.query_row(
            "SELECT q.body FROM queued_messages q
             WHERE q.thread_id=?1 AND json_extract(q.body,'$.answerTo') IS NULL
               AND (NOT ?2 OR (json_extract(q.body,'$.steer') AND json_extract(q.body,'$.state')!='sending'
                    AND (?3 OR json_extract(q.body,'$.state')!='editing')))
               AND NOT EXISTS(SELECT 1 FROM deferred_retirements d JOIN threads t ON t.id=d.thread_id
                              WHERE d.thread_id=json_extract(q.body,'$.from') AND json_extract(t.body,'$.placement')='retired')
             ORDER BY q.rowid LIMIT 1",
            params![id, steer, editing], |row| row.get::<_, String>(0),
        ).optional()?;
        body.map(|body| Ok(serde_json::from_str(&body)?))
            .transpose()
    }

    pub fn claim_queued(
        &mut self,
        id: &str,
        request: Option<&str>,
    ) -> Result<Option<QueuedMessage>> {
        self.writable(id)?;
        let thread = self.thread(id)?;
        if thread.placement == Placement::Retired
            || thread.sleep.is_some()
            || thread.moved_to.is_some()
        {
            return Ok(None);
        }
        let mut message = if let Some(request) = request {
            let message = self.queued_message(id, request)?;
            if message.state == QueueState::Sending {
                bail!("This message is already being sent");
            }
            if let Some(caller) = &message.from
                && self.has_deferred_retirement(caller)?
                && self.thread(caller)?.placement == Placement::Retired
            {
                return Ok(None);
            }
            message
        } else {
            if thread.status.busy() || thread.queue_paused || thread.memory_hold {
                return Ok(None);
            }
            let Some(message) = self.next_deliverable(id, false, false)? else {
                return Ok(None);
            };
            if message.state != QueueState::Queued {
                return Ok(None);
            }
            message
        };
        if let Some(interrupted_at) = &message.interrupted_at {
            message.prompt = resume_prompt(interrupted_at, &self.now()?)?;
        }
        message.state = QueueState::Sending;
        // A claim never lifts a pause: only a release does, after the
        // action's checks (`Agent::release_queue`). A message claimed from a
        // paused queue is one the gate then refuses to start.
        self.conn.execute(
            "UPDATE queued_messages SET body=?2 WHERE id=?1",
            params![message.id, serde_json::to_string(&message)?],
        )?;
        Ok(Some(message))
    }

    /// Whether a pause, a Stop or a memory hold keeps River Pilot's own requests
    /// to thread `id` waiting.
    fn held(&self, id: &str) -> Result<bool> {
        let thread = self.thread(id)?;
        Ok(thread.queue_paused
            || thread.memory_hold
            || thread.stopped_by_user
            || thread.stopped_by_all)
    }

    fn claim(&mut self, id: &str, pick: &Pick) -> Result<Option<QueuedMessage>> {
        match pick {
            Pick::Next => self.claim_queued(id, None),
            Pick::Request(request) => self.claim_queued(id, Some(request)),
            Pick::Automatic(_) if self.held(id)? => Ok(None),
            Pick::Automatic(request) => self.claim_queued(id, Some(request)),
            Pick::Steer => self.claim_steer(id),
        }
    }

    /// Claims the oldest steer no session has taken yet, whatever the thread
    /// is doing. One a released client was editing counts as waiting.
    pub fn claim_steer(&mut self, id: &str) -> Result<Option<QueuedMessage>> {
        self.claim_oldest_steer(id, true)
    }

    /// As `claim_steer`, for any delivery but the user's own (an automatic
    /// one, or one a drain held): a steer the user opened to edit again is
    /// left to them.
    pub(crate) fn claim_unedited_steer(&mut self, id: &str) -> Result<Option<QueuedMessage>> {
        self.claim_oldest_steer(id, false)
    }

    fn claim_oldest_steer(&mut self, id: &str, editing: bool) -> Result<Option<QueuedMessage>> {
        let Some(message) = self.next_deliverable(id, true, editing)? else {
            return Ok(None);
        };
        self.claim_queued(id, Some(&message.id))
    }

    /// Returns a message the session deferred behind a pending question to
    /// the queue, unpaused, and points the thread back at its latest active
    /// request.
    pub fn defer_queued(&mut self, id: &str, request: &str) -> Result<()> {
        self.writable(id)?;
        let tx = self.conn.transaction()?;
        tx.execute("UPDATE queued_messages SET body=json_set(body,'$.state','queued') WHERE thread_id=?1 AND id=?2", params![id, request])?;
        tx.execute(
            "UPDATE threads SET body=json_set(body,'$.requestId',(SELECT id FROM requests WHERE thread_id=?1 AND json_extract(body,'$.state')='active' ORDER BY json_extract(body,'$.startedSeq') DESC LIMIT 1)) WHERE id=?1",
            [id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn release_queued(&mut self, id: &str, request: &str) -> Result<()> {
        self.atomically("release_queued", |store| {
            store.writable(id)?;
            store.conn.execute(
                "UPDATE queued_messages SET body=json_set(body,'$.state','queued') WHERE thread_id=?1 AND id=?2",
                params![id, request],
            )?;
            store.pause_queue(id)
        })
    }

    /// Returns every message handed to an agent session that never recorded
    /// it to the queue, paused, so nothing is lost or delivered twice.
    pub fn release_sending(&mut self, id: &str) -> Result<()> {
        self.atomically("release_sending", |store| {
            store.writable(id)?;
            let released = store.conn.execute(
                "UPDATE queued_messages SET body=json_set(body,'$.state','queued') WHERE thread_id=?1 AND json_extract(body,'$.state')='sending'",
                [id],
            )?;
            if released > 0 {
                store.pause_queue(id)?;
            }
            Ok(())
        })
    }

    /// Pauses thread `id`'s queue: nothing new starts until a release lifts
    /// it.
    pub fn pause_queue(&mut self, id: &str) -> Result<()> {
        let mut thread = self.thread(id)?;
        thread.queue_paused = true;
        thread.retire_on_idle = false;
        if thread
            .sleep
            .as_ref()
            .is_some_and(|sleep| sleep.pending || sleep.tick)
        {
            thread.sleep = None;
        }
        if let Some(persistent) = &mut thread.persistent {
            persistent.busy_tick = None;
        }
        self.save_thread(&thread)
    }

    /// Lifts the pause of `checked`'s thread, and whichever stop held it:
    /// only with `checked`, which an action makes only once nothing can
    /// reject it (see `Checked`). `Agent::release_queue` is its one caller.
    pub(crate) fn release_paused(&mut self, checked: &Checked) -> Result<()> {
        let mut thread = self.thread(checked.thread())?;
        thread.queue_paused = false;
        thread.stopped_by_all = false;
        thread.interrupted_by_all = false;
        thread.stopped_by_user = false;
        self.save_thread(&thread)
    }

    /// Test setup's way to lift a pause, which production code has only
    /// through `Agent::release_queue`.
    #[cfg(test)]
    pub(crate) fn unpause_queue(&mut self, id: &str) -> Result<()> {
        self.release_paused(&Checked::after_checks(id))
    }
}

#[test]
fn recovery_prompt_elapsed_time() -> Result<()> {
    for (interrupted, now, seconds) in [
        ("2026-10-05T12:00:00Z", "2026-10-05T12:02:00Z", 120),
        ("2026-10-05T12:00:00-07:00", "2026-10-07T19:00:00Z", 172_800),
        ("2026-10-05T12:00:01Z", "2026-10-05T12:00:00Z", 0),
    ] {
        let prompt = resume_prompt(interrupted, now)?;
        assert!(prompt.contains(&format!("~{seconds}s")));
        assert!(prompt.len() < 100);
    }
    assert!(resume_prompt("invalid", "2026-10-05T12:00:00Z").is_err());
    Ok(())
}
