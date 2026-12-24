//! The window's composer drafts and outbox, kept by this process on this
//! machine and delivered through the hub on this machine, which answers
//! for its own threads and forwards to the owner of a replica. See
//! `river_pilot_core::compose`.

use std::{collections::BTreeMap, sync::Arc};

use river_pilot_core::{
    action::Action,
    compose::{Compose, Draft, Outgoing, OutgoingAnswer, Transport, Undelivered},
    model::{Attachment, Skill},
    questions::Answer,
    queue::Delivery,
    session::Request,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};
use tracing::error;

use crate::app::Hub;

/// Starts delivering the outbox and publishing its changes to the window.
pub fn start(app: &AppHandle, compose: Arc<Compose>) {
    let events = app.clone();
    compose.set_listener(move |event| {
        if let Err(error) = events.emit("river-pilot-compose", &event) {
            error!(%error, "publishing the outbox");
        }
    });
    tauri::async_runtime::spawn(compose.deliver(HubTransport(app.clone())));
}

/// The hub takes every message: a thread it owns it queues itself, a
/// replica's goes to the owner over the link, and a link that is down
/// answers with a link error, so the message waits unconfirmed.
struct HubTransport(AppHandle);

impl Transport for HubTransport {
    fn host(&self) -> Option<String> {
        self.0
            .try_state::<Hub>()
            .map(|hub| hub.0.daemon_host())
            .filter(|host| !host.is_empty())
    }

    async fn act(&self, action: Action) -> Result<Value, Undelivered> {
        #[cfg(feature = "desktop-test")]
        fixture::gate(&action).await.map_err(Undelivered::Refused)?;
        self.handle(Request::Act { action }).await
    }

    fn retries_answers(&self) -> Option<bool> {
        self.0
            .try_state::<Hub>()?
            .0
            .capability(river_pilot_core::link::ANSWER_RETRIES)
    }

    fn takes_answer_notes(&self) -> Option<bool> {
        self.0
            .try_state::<Hub>()?
            .0
            .capability(river_pilot_core::link::ANSWER_NOTE)
    }

    async fn workflow(
        &self,
        thread_id: String,
        operation: &'static str,
        input: Value,
    ) -> Result<Value, Undelivered> {
        self.handle(Request::Workflow {
            thread_id,
            operation: operation.to_owned(),
            input: Some(input),
        })
        .await
    }
}

impl HubTransport {
    async fn handle(&self, request: Request) -> Result<Value, Undelivered> {
        let hub = self
            .0
            .try_state::<Hub>()
            .ok_or_else(|| Undelivered::Refused("River Pilot was still starting".to_owned()))?;
        hub.0
            .request(request)
            .await
            .map_err(|error| undelivered(&error))
    }
}

/// What the hub's `error` makes of a message: unconfirmed when the link
/// lost the call or the host cannot tell whether it ran
/// (`link::REPLAY_UNKNOWN`), since the host may hold the message;
/// refused otherwise.
fn undelivered(error: &anyhow::Error) -> Undelivered {
    let error = format!("{error:#}");
    if error.contains(river_pilot_core::link::LINK_ERROR)
        || error.contains(river_pilot_core::link::REPLAY_UNKNOWN)
    {
        Undelivered::Unconfirmed(error)
    } else {
        Undelivered::Refused(error)
    }
}

/// The id of the host that owns `thread_id`, which the hub knows for its
/// own threads and its replicas alike.
async fn owner(app: &AppHandle, thread_id: &str) -> Result<String, String> {
    let hub = app
        .try_state::<Hub>()
        .ok_or("River Pilot is still starting; the message is still in the composer")?;
    let host = hub
        .0
        .request(Request::Backend {
            method: "thread_host".to_owned(),
            params: json!({"threadId": thread_id}),
        })
        .await
        .map_err(|error| format!("{error:#}"))?;
    host.as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("the hub named no host for thread {thread_id}"))
}

fn compose(app: &AppHandle) -> Result<Arc<Compose>, String> {
    app.try_state::<Arc<Compose>>()
        .map(|compose| compose.inner().clone())
        .ok_or_else(|| "The compose store is not open".to_owned())
}

async fn blocking<T: Send + 'static>(
    app: AppHandle,
    work: impl FnOnce(&Compose) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    let compose = compose(&app)?;
    tokio::task::spawn_blocking(move || work(&compose))
        .await
        .map_err(|error| format!("{error:#}"))?
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
pub async fn compose_load(app: AppHandle) -> Result<Value, String> {
    let compose = compose(&app)?;
    Ok(
        json!({"drafts": compose.drafts(), "pending": compose.pending(), "answers": compose.answers()}),
    )
}

#[tauri::command]
pub async fn compose_save_draft(app: AppHandle, draft: Draft) -> Result<bool, String> {
    blocking(app, move |compose| compose.save_draft(draft)).await
}

/// Deletes every draft, outbox message and answer this window keeps, as
/// deleting local history does, and takes new ones again.
#[tauri::command]
pub async fn compose_clear(app: AppHandle) -> Result<(), String> {
    let clear_app = app.clone();
    blocking(app, move |compose| {
        let preview_result = clear_app
            .try_state::<crate::page_preview::PagePreviews>()
            .map(|previews| previews.clear_storage())
            .transpose();
        let compose_result = compose.clear_all();
        preview_result?;
        compose_result
    })
    .await
}

/// Refuses new drafts, messages and answers while local history is being
/// deleted (`Compose::seal`).
#[tauri::command]
pub async fn compose_seal(app: AppHandle) -> Result<(), String> {
    blocking(app, |compose| {
        compose.seal();
        Ok(())
    })
    .await
}

/// Takes drafts, messages and answers again when deleting local history
/// could not be asked for.
#[tauri::command]
pub async fn compose_unseal(app: AppHandle) -> Result<(), String> {
    blocking(app, |compose| {
        compose.unseal();
        Ok(())
    })
    .await
}

/// Deletes a dismissed draft whose thread is gone.
#[tauri::command]
pub async fn compose_discard_draft(
    app: AppHandle,
    thread_id: String,
    rev: u64,
) -> Result<bool, String> {
    blocking(app, move |compose| compose.discard_draft(&thread_id, rev)).await
}

/// A sent message. Its thread is marked for the window's registry of
/// thread references (`river_pilot_core::thread_refs`).
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    id: String,
    #[schemars(transform = river_pilot_core::thread_refs::mark)]
    thread_id: String,
    prompt: String,
    #[serde(default)]
    skills: Vec<Skill>,
    #[serde(default)]
    attachments: Vec<Attachment>,
    #[serde(default)]
    delivery: Delivery,
    /// Carried over from an older build's failed sends, so they keep
    /// their request id and stay visible until retried.
    #[serde(default)]
    failed: Option<String>,
    /// Provenance and structured payload when sent from an interactive HTML
    /// preview (`link::PAGE_REPLY`).
    #[serde(default)]
    page: Option<river_pilot_core::message::PageReply>,
}

/// Puts a sent message in the outbox. Returns once it is on disk; the
/// deliverer takes it from there.
#[tauri::command]
pub async fn compose_send(
    app: AppHandle,
    message: Message,
    cleared_rev: Option<u64>,
) -> Result<(), String> {
    if let Some(page) = &message.page {
        page.validate().map_err(|error| format!("{error:#}"))?;
    }
    let host = owner(&app, &message.thread_id).await?;
    // A send carried over from an older build was counted when it was made.
    let sent = message
        .failed
        .is_none()
        .then(|| crate::usage::UsageEvent::MessageSent {
            attachments: message.attachments.len(),
            delivery: message.delivery.into(),
        });
    let usage = app.state::<crate::usage::Usage>().inner().clone();
    let prompt = match &message.page {
        Some(page) => page.display_text(),
        None => message.prompt,
    };
    let outgoing = Outgoing {
        id: message.id,
        host,
        thread_id: message.thread_id,
        prompt,
        skills: message.skills,
        attachments: message.attachments,
        delivery: message.delivery,
        steer: false,
        created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        cleared_rev: None,
        failed: message.failed,
        unconfirmed: false,
        page: message.page,
    };
    blocking(app, move |compose| compose.send(outgoing, cleared_rev)).await?;
    // Counted once it is in the outbox: one that failed is sent again.
    if let Some(sent) = sent {
        usage.track(sent);
    }
    Ok(())
}

/// An answer to a question. Its thread is marked for the window's registry
/// of thread references (`river_pilot_core::thread_refs`).
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AnswerMessage {
    id: String,
    #[schemars(transform = river_pilot_core::thread_refs::mark)]
    thread_id: String,
    question: String,
    answers: BTreeMap<String, Answer>,
    /// The note for the whole form, when the question was asked as one.
    #[serde(default)]
    note: Option<String>,
}

/// Puts an answer in the outbox. Returns once it is on disk; the
/// deliverer hands it to the host until the host answers.
#[tauri::command]
pub async fn compose_answer(app: AppHandle, answer: AnswerMessage) -> Result<(), String> {
    let host = owner(&app, &answer.thread_id).await?;
    let usage = app.state::<crate::usage::Usage>().inner().clone();
    let outgoing = OutgoingAnswer {
        id: answer.id,
        host,
        thread_id: answer.thread_id,
        question: answer.question,
        answers: answer.answers,
        note: answer
            .note
            .map(|note| note.trim().to_owned())
            .filter(|note| !note.is_empty()),
        created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        failed: None,
    };
    blocking(app, move |compose| compose.answer(outgoing)).await?;
    usage.track(crate::usage::UsageEvent::QuestionAnswered);
    Ok(())
}

#[tauri::command]
pub async fn compose_dismiss_answer(app: AppHandle, id: String) -> Result<(), String> {
    blocking(app, move |compose| compose.dismiss_answer(&id)).await
}

#[tauri::command]
pub async fn compose_retry(app: AppHandle, id: String) -> Result<(), String> {
    blocking(app, move |compose| compose.retry(&id)).await
}

#[tauri::command]
pub async fn compose_dismiss(app: AppHandle, id: String) -> Result<(), String> {
    blocking(app, move |compose| compose.dismiss(&id)).await
}

/// Holds or refuses outbox deliveries so desktop scenarios can observe a
/// message between Send and the host's acknowledgement.
#[cfg(feature = "desktop-test")]
pub mod fixture {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use parking_lot::Mutex;
    use river_pilot_core::action::Action;
    use serde_json::{Value, json};
    use tokio::sync::Notify;

    static HOLD: AtomicBool = AtomicBool::new(false);
    static WAITING: AtomicUsize = AtomicUsize::new(0);
    static REFUSE: Mutex<Option<String>> = Mutex::new(None);
    static RELEASED: Notify = Notify::const_new();

    /// `{"hold": bool, "refuse": "reason"}`, both optional; answers with
    /// how many deliveries are held.
    pub fn set(params: &Value) -> Value {
        if let Some(reason) = params["refuse"].as_str() {
            *REFUSE.lock() = Some(reason.to_owned());
        }
        if let Some(hold) = params["hold"].as_bool() {
            HOLD.store(hold, Ordering::SeqCst);
            if !hold {
                RELEASED.notify_waiters();
            }
        }
        json!({"held": WAITING.load(Ordering::SeqCst)})
    }

    pub async fn gate(action: &Action) -> Result<(), String> {
        if !matches!(action, Action::Send { .. }) {
            return Ok(());
        }
        WAITING.fetch_add(1, Ordering::SeqCst);
        loop {
            let released = RELEASED.notified();
            if !HOLD.load(Ordering::SeqCst) {
                break;
            }
            released.await;
        }
        WAITING.fetch_sub(1, Ordering::SeqCst);
        match REFUSE.lock().take() {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use river_pilot_core::link::{
        serve::{Uncertain, may_have_run},
        wire::Outcome,
    };

    use super::*;

    /// A send whose handler failed inside the host partway, as one that
    /// panicked does, may have queued the message: it waits unconfirmed,
    /// never marked not sent. The window parks such a call, so its host
    /// tells it so (`link::PARKS_MAY_HAVE_RUN`). A refusal stays a refusal.
    #[test]
    fn a_send_that_failed_inside_its_host_is_unconfirmed() {
        let Outcome::Refused(failed) = may_have_run("act", Uncertain::Failed, true) else {
            panic!("a refusal");
        };
        // As the hub's link settles a refused call (`link::client::settle`).
        let error = anyhow::anyhow!(failed.clone());
        assert!(
            matches!(undelivered(&error), Undelivered::Unconfirmed(ref said) if *said == failed),
            "{:?}",
            undelivered(&error)
        );
        let error = anyhow::anyhow!("Thread is archived");
        assert!(
            matches!(undelivered(&error), Undelivered::Refused(_)),
            "{:?}",
            undelivered(&error)
        );
    }
}
